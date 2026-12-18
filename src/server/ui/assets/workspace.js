import { authorizeProvider, testConnection } from './providers.js';
// Coordinate Mission control, navigation, notifications and the shared render loop.
import { ApiError } from './api.js';
import { MissionView, forgetBriefs, loadBriefs, missionFocus, todayUsage } from './mission.js';
import { createInbox } from './triage.js';
import { InboxView, inboxEntries, needsInbox, pendingCount } from './inbox.js';
import { Notifier, listAlerts, promptIndex, sessionAlerts } from './notify.js';
import { browseModels, sessionSelection } from './models.js';
import { Palette, buildCommands, wireCompletions } from './palette.js';
import { ResponsivePanels, wireDivider } from './panels.js';
import { collectChanges } from './review.js';
import { planIsEmpty, saveState } from './plan.js';
import { SettingsView, loadDensity, loadTextSize, saveDensity, saveTextSize } from './settings.js';
import { agentDefaults, localDefaults } from './defaults.js';
import { ThemeController } from './theme.js';
import { SessionSidebar, matchesSessionScope } from './sidebar.js';
import { isPlainKey, parseRoute, routePath, stepPrompt } from './route.js';
import { isRunning } from './store.js';
import { el, updateClocks, formatCost, waitNotice, formatTokens, promptFocus, sessionMeta, sessionTitle } from './view.js';
import { createConsole, MODE_LABELS } from './console.js';
import { createSessionViews } from './session-views.js';
import { createLanding, createConfirmation } from './landing.js';
import { createSpawn } from './spawn.js';

export function createWorkspace({ state, dom, $ }) {
  // Theme setup can schedule an immediate attention update when a restored
  // project starts hidden, before the first animation frame.
  const notifier = new Notifier({ open: openWaiting });
  const theme = new ThemeController(schedule);
  let focused = false;
  const panels = new ResponsivePanels({
    shell: dom.shell, layout: $('focus-mode'),
    dialog: $('side-drawer'), title: $('drawer-title'), host: $('drawer-body'), close: $('drawer-close'),
    panels: { sessions: $('session-panel'), context: $('context-panel') },
    buttons: { sessions: $('sessions-open'), context: $('context-open') }, filter: dom.searchOpen,
  });

  const MAC = /Mac|iPhone|iPad/.test(navigator.platform);
  const palette = new Palette(
    /** @type {HTMLDialogElement} */ ($('palette')),
    /** @type {HTMLInputElement} */ ($('palette-input')),
    $('palette-list'),
  );

  let focusWaiting = null;
  function focusRequest(session, target) {
    const card = dom.pending.children[promptIndex(session, target)];
    if (card) focusPrompt(card);
    else if (target) {
      dom.conversation.focus({ preventScroll: true });
      chat.notice('This request is no longer waiting');
    }
    else dom.conversation.scrollTop = dom.conversation.scrollHeight;
  }

  async function openWaiting(id, target) {
    if (!state.api || (state.session?.id !== id && !state.sessions.some(s => s.id === id))) return;
    if (quick.open) quick.close();
    if (palette.isOpen) palette.close();
    panels.close({ restoreFocus: false });
    if (state.session?.id !== id || (target && state.dormant)) {
      // The first snapshot may arrive after select() resolves.
      focusWaiting = { id, target, generation: state.selectGeneration + 1 };
      try { await select(id, { live: !!target }); }
      catch (e) { setConn(`Could not open session: ${e.code ?? e.message}`); }
      return;
    }
    state.settings = state.library = false;
    chat.focusConsole(() => focusRequest(state.session, target));
  }

  let saved = {app:{}, project:{}};
  let revision = 0;
  let saving = Promise.resolve();
  const nativePrefs = notifier.native?.preferences;
  function applyPreferences(next) {
    saved = next;
    const {app} = saved;
    const root = document.documentElement.dataset;
    root.density = app.density ?? loadDensity();
    root.textSize = app.size ?? loadTextSize();
    root.motion = app.motion ? 'reduce' : 'system';
    if (app.theme && theme.preference !== app.theme) {
      theme.preference = app.theme;
      theme.apply();
    }
    mission.applyDefaults(agentDefaults(saved, state.autonomy), state.models);
    schedule();
  }

  async function readPreferences() {
    const generation = ++revision;
    try {
      await saving;
      const next = nativePrefs ? await nativePrefs() : localDefaults(state.about?.workspace?.path);
      if (generation === revision) applyPreferences(next);
    } catch {
      settingsView.preferenceError.textContent = 'Could not load preferences. Check storage and reopen Settings.';
      schedule();
    }
  }

  async function savePreference(change) {
    const {key, value, project} = change;
    if (key === 'autonomy' && value !== 'ask') {
      const level = value ?? saved.app.autonomy ?? 'ask';
      const choice = state.autonomy?.levels.find(l => l.id === level);
      if (level !== 'ask' && choice && !await confirmInPage('Use ' + MODE_LABELS[level] +
          ' for new chats' + (project ? ' in this project?' : ' by default?'), choice.summary, 'Apply')) {
        settingsView.agentKey = '';
        return;
      }
    }
    revision++;
    const write = async () => {
      if (nativePrefs) return applyPreferences(await nativePrefs(change));
      if (key === 'size') document.documentElement.dataset.textSize = saveTextSize(value);
      else if (key === 'density') document.documentElement.dataset.density = saveDensity(value);
      else if (key === 'theme') theme.set(value);
      else applyPreferences(localDefaults(state.about?.workspace?.path, change));
    };
    const task = saving.then(write);
    saving = task.catch(() => { settingsView.agentKey = ''; });
    return task;
  }

  const settingsView = new SettingsView(dom.settings, {
    home: backToWork,
    authorize: openAuthorization,
    testProvider: (...args) => testConnection(state.api, ...args),
    refresh: refreshSettings,
    changed: schedule,
    toggleNotifications,
    testAlert: () => notifier.test(),
    setNotificationKind: (kind, enabled) => notifier.setKind(kind, enabled),
    save: savePreference,
    open: openSettings,
    pick: showModels,
  });

  // Actions run after construction, once the console and session views are wired.
  let fresh = false;
  const mission = new MissionView(dom.mission, {
    newAgent,
    tail: id => state.api.sessionTail(id, 8),
    control: async (summary, action) => {
      const id = summary.id;
      try {
        if (action === 'stop') {
          const { run_id: run } = await state.api.sessionTail(id, 1);
          if (!run || state.sessions.find(s => s.id === id)?.run_started_at_ms !== summary.run_started_at_ms) {
            setConn('That run has ended.');
            return;
          }
          if (!await confirmInPage('Stop this run?', sessionTitle(summary) + ' · Changes already made will stay.', 'Stop run')) return;
          await state.api.interrupt(id, run);
        } else await state.api.goal(id, action);
      } catch (e) { setConn('Could not ' + action + ': ' + (e.code ?? e.message)); }
      finally { refreshSessions().catch(() => {}); }
    },
    spawn: (...args) => spawn(...args),
    open: (id) => select(id).catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`)),
    unqueue: (id) => queueAction(id, false),
    release: (id) => queueAction(id, true),
    land: (id, action) => landWorktree(id, action),
    // The worktree's diff and merge status before landing it.
    review: (id) =>
      select(id)
        .then(() => state.session?.id === id && views.openReview(null))
        .catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`)),
    rerender: () => schedule(),
    mac: MAC,
  });

  dom.newChat.append(mission.form);
  let approvalPolicy;
  const quick = settingsView.quick;
  if (nativePrefs) {
    readPreferences();
    window.addEventListener('focus', readPreferences);
  }
  const brand = document.querySelector('.brand').cloneNode(true);
  brand.querySelector('span').remove();
  dom.projectSwitch.before(brand);
  const projects = notifier.native?.projects?.(goHome, matchesSessionScope, newAgent, manageHistory, schedule, palette);
  const inbox = new InboxView(mission.inboxRoot, {
    answer: answerFromInbox,
    open: openWaiting,
    retry: () => { refreshSessions().catch(() => {}); },
  }, state.responses);

  mission.inbox = inbox;
  const unified = createInbox({
    state, projects, $, answer: answerFromInbox, open: openWaiting,
    preferences: () => saved.app, save: savePreference,
    recover: row => chat.recoverRow(row), reconnect,
    switchModel: async row => {
      await openWaiting(row.id);
      if (state.session?.id === row.id) pickModel(false);
    },
    fix: async row => {
      await openWaiting(row.id);
      if (state.session?.id !== row.id) return;
      chat.focusConsole(() => {
        if (!dom.message.value) {
          dom.message.value = 'Investigate the failed checks from the last run, fix the cause and rerun those checks.';
          dom.message.dispatchEvent(new Event('input'));
        } else chat.notice('Your draft is still here. Send or clear it before drafting a fix request.');
        dom.message.focus();
      });
    },
    refresh: () => refreshSessions().catch(() => {}),
    invalidate: () => {
      // Chat and Mission Control retain their own DOM for the same draft.
      // Rebuild it on return, including multiple-choice selections.
      state.pendingKey = null;
      inbox.leave();
      schedule();
    },
    review: id => select(id).then(() => state.session?.id === id && views.openReview(null))
      .catch(e => setConn(e.code ?? e.message)),
  });
  function showInbox(id) {
    if (!state.api) return;
    if (quick.open) quick.close();
    if (palette.isOpen) palette.close();
    panels.close({ restoreFocus: false });
    unified.show(id);
  }
  if (notifier.native) notifier.native.inbox = showInbox;
  $('inbox-open').onclick = () => showInbox();
  const confirmInPage = createConfirmation(dom, $);
  const chat = createConsole({
    state, dom, $, schedule, renderWorkspace: render, setConn, panels, mission, MAC,
    refreshSessions, confirmInPage, reconnect, pickModel: () => pickModel(false), openReview: (...args) => views.openReview(...args),
  });
  const { select, refreshModels, refreshAutonomy } = chat;
  const { landWorktree } = createLanding({ state, confirmInPage, refreshSessions, setConn, chat });
  const { spawn, queueAction } = createSpawn({
    state, confirmInPage, refreshSessions, select, openPlan: () => views.openPlan(), setConn,
  });
  const views = createSessionViews({
    state, dom, schedule, setConn, refreshSessions, goHome: backToWork, chat, spawn, landWorktree, openWaiting,
  });

  // ---------------------------------------------------------------- render loop

  function schedule() {
    // Hidden tabs get no animation frames: check for alerts here, not in render.
    checkOpenAlerts();
    if (document.hidden) updateAttention();
    if (state.scheduled) return;
    state.scheduled = true;
    requestAnimationFrame(() => {
      state.scheduled = false;
      render();
    });
  }

  function liveSession() {
    const s = state.session;
    return state.stream && state.link !== 'reconnecting' && s?.state !== 'unloaded' ? s : null;
  }

  function updateAttention() {
    const live = liveSession();
    const key = `${state.sessionsVersion}:${live?.id}:${live?.pending.length}`;
    if (key === state.attentionKey) return;
    state.attentionKey = key;
    notifier.waiting(state.sessions, live);
    const count = pendingCount(state.sessions, live);
    document.title = count ? `(${count}) bonsai` : 'bonsai';
    dom.needsYou.hidden = !count;
    dom.needsYou.firstElementChild.textContent = String(count);
  }

  function toggleFocus() {
    if (!panels.state.canFocus || panels.isOpen) return;
    const active = document.activeElement;
    const lost = Object.values(panels.panels).some(panel => panel.contains(active)) ||
      Object.values(panels.buttons).includes(active);
    focused = !focused;
    chat.reflow();
    if (lost) panels.layout.focus({ preventScroll: true });
  }

  function render() {
    const s = state.session;
    const live = liveSession();
    const workspace = state.about?.workspace;
    if (approvalPolicy !== state.autonomy) {
      approvalPolicy = state.autonomy;
      mission.applyDefaults(agentDefaults(saved, state.autonomy), state.models);
    }
    unified.render();
    sidebar.render(state.sessions, state.queue, projects?.name ? {...workspace, name:projects.name} : workspace, s?.id,
      live && { pending: live.pending, status: live.status, todos: live.todos, running: isRunning(live), goal: live.goal?.state }, Date.now(), chat.draftIds);
    const summary = s && state.sessions.find((x) => x.id === s.id);
    const queued = s && state.queue.find(entry => entry.id === s.id);
    if (s) fresh = false;
    const home = !s && !!state.api && !state.settings && !state.library && !fresh;
    const brandName = home ? projects?.name || workspace?.name || 'bonsai' : 'bonsai';
    const brandLink = dom.shell.querySelector('.topbar .brand');
    if (brandLink.querySelector('span').textContent !== brandName) {
      brandLink.querySelector('span').textContent = brandName;
      brandLink.setAttribute('aria-label', brandName + ' · Mission Control');
    }
    dom.newChat.hidden = !fresh || state.settings || state.library;
    dom.savedPlans.setAttribute('aria-current', state.library ? 'page' : 'false');
    dom.shell.classList.toggle('fresh', fresh);
    dom.manageHistory.disabled = !state.sessions.length;
    dom.allSessions.setAttribute('aria-current', home ? 'page' : 'false');
    dom.title.textContent = state.library ? 'Saved plans' : state.settings ? 'Settings'
      : s ? sessionTitle(summary ?? { id: s.id }) : home ? 'Mission Control'
      : fresh ? (panels.media.sessions.matches || !projects) && workspace ? 'New chat · ' + (projects?.name || workspace.name) : 'New chat' : '';
    const isolation = summary?.worktree ? 'worktree' : '';
    const phase = queued ? queued.state === 'held' ? 'held' : 'queued' : state.readOnly ? 'read-only' : '';
    dom.detail.textContent = s && !state.settings && !state.library ? [isolation, phase].filter(Boolean).join(' · ') : '';
    dom.title.title = [dom.title.textContent, dom.detail.textContent].filter(Boolean).join(' · ');
    dom.detail.title = isolation ? 'Separate Git worktree. Merge, keep or discard changes in Mission Control.' : '';
    dom.shell.classList.toggle('home', home);
    dom.shell.classList.toggle('configuring', state.settings);
    dom.shell.classList.toggle('browsing-plans', state.library);
    dom.shell.classList.toggle('reviewing', state.reviewing && !!s);
    dom.shell.classList.toggle('planning', state.planning && !!s);
    panels.sync({ focused, sessionId: s?.id ?? null,
      surface: !state.api ? 'connect' : state.library ? 'plans' : state.settings ? 'settings'
        : home ? 'home' : state.reviewing ? 'review' : state.planning ? 'plan' : 'console' });
    dom.library.hidden = !state.library;
    dom.settings.hidden = !state.settings;
    dom.settingsOpen.hidden = !state.api;
    if (state.settings || quick.open) settingsView.render({
      saved, models: state.models, autonomy: state.autonomy,
      about: state.about, loading: state.aboutLoading, error: state.aboutError,
      notifications: { busy: notifier.busy, supported: notifier.supported, enabled: notifier.enabled,
        blocked: notifier.blocked, kinds: notifier.kinds },
      density: document.documentElement.dataset.density,
      size: document.documentElement.dataset.textSize ?? 'standard',
      motion: saved.app.motion, theme: theme.preference,
    });
    dom.mission.hidden = !home;
    const restorePrompt = home ? promptFocus(inbox.list, dom.mission) : promptFocus(dom.pending, dom.conversation);
    const restoreCard = home ? missionFocus(dom.mission, mission.filter) : null;
    if (home) {
      const entries = inboxEntries(state.sessions, state.inbox.waiting, state.inbox.seen);
      mission.waits = new Map(entries.slice().reverse().map(e => [e.sessionId, e.seenAt]));
      inbox.render(entries, state.inbox.status(state.sessions));
    }
    if (home || fresh) {
      mission.setLimit(state.agentLimit);
      mission.render(state.sessions, state.queue);
    }
    if (home) {
      mission.filterPrompts();
      if (state.inboxStep && document.activeElement === inbox.root && inbox.cardNodes.length) {
        const step = state.inboxStep;
        state.inboxStep = null;
        stepPending(step);
      }
    } else inbox.leave();
    dom.usage.textContent = state.settings || state.library ? '' : s
      ? `${formatTokens(s.usage.prompt_tokens + s.usage.completion_tokens)} tok · ${formatCost(s.usage.cost_micros)}`
      : home
        ? todayLine(todayUsage(state.sessions))
        : '';
    const rewindBlocked = chat.render(s, summary, queued, views.reviewRequests(s?.id, !!summary?.worktree));
    restorePrompt?.();
    restoreCard?.();
    if (focusWaiting) {
      if (focusWaiting.id !== s?.id || focusWaiting.generation !== state.selectGeneration ||
          state.settings || state.library || state.planning || state.reviewing || state.readOnly || state.dormant) {
        focusWaiting = null;
      } else if (dom.pending.firstElementChild || s.state !== 'unloaded') {
        const { target } = focusWaiting;
        focusWaiting = null;
        focusRequest(s, target);
      }
    }
    updateAttention();
    renderNotifyToggle();
    syncUrl();
    if (s) projects?.selected(s.id);
    views.render(s, summary, rewindBlocked);
  }

  /** "today: 3 agents · $1.20" for Mission control's top bar. */
  function todayLine(today) {
    if (!today.agents) return '';
    const cost = today.cost_micros == null ? 'cost unknown' : formatCost(today.cost_micros);
    const partial = today.cost_micros != null && today.unpriced ? ` + ${today.unpriced} unpriced` : '';
    return `today: ${today.agents} agent${today.agents === 1 ? '' : 's'} · ${cost}${partial}`;
  }

  const sidebar = new SessionSidebar({
    ...dom, projects, scopesEnabled: !notifier.native || typeof projects?.scope === 'function',
  }, id => {
    if (sidebar.mode) sidebar.show();
    panels.close({ restoreFocus: false });
    if (state.session?.id !== id || state.settings || state.library) {
      select(id).catch(e => setConn(`Could not open session: ${e.code ?? e.message}`));
    }
    chat.focusConsole(() => dom.conversation.focus({ preventScroll: true }));
  }, scope => projects?.scope(scope));

  // ----------------------------------------------------------------- actions

  async function refreshSessions(first) {
    const generation = ++state.sessionsGeneration;
    const retainResponses = state.responses.beforeRefresh();
    const retainAlerts = notifier.beforeRefresh();
    const all = [];
    const queue = [];
    let after = 0;
    try {
      for (;;) {
        const page = !after && first || await state.api.listSessions(after);
        if (generation !== state.sessionsGeneration) return;
        if (page.agents?.limit) state.agentLimit = page.agents.limit;
        all.push(...page.sessions);
        queue.push(...(page.queue ?? []));
        if (!page.next_after || page.sessions.length < 100) break;
        after = page.next_after;
      }
    } catch (error) {
      if (generation === state.sessionsGeneration) {
        projects?.publish(null);
        state.inbox.failList();
        schedule();
      }
      throw error;
    }
    if (generation !== state.sessionsGeneration) return;
    for (const row of all) {
      row.quiet_minutes = Math.floor((row.quiet_ms ?? 0) / 60000);
      delete row.quiet_ms;
    }
    projects?.publish(all, queue);
    // Keep prompt excerpts local. Only published titles cross the desktop bridge.
    const briefs = loadBriefs();
    for (const row of all) {
      if (!row.title?.trim() && !row.forked_from && typeof briefs[row.id] === 'string') {
        row.title = briefs[row.id].trim().split('\n')[0].slice(0, 100);
      }
    }
    chat.flush(all);
    retainResponses(all);
    all.sort((a, b) => (b.updated_at_ms ?? 0) - (a.updated_at_ms ?? 0) || b.id - a.id);
    retainAlerts(all, liveSession());
    notifier.fire(listAlerts(state.listLoaded ? state.sessions : null, all, liveSession()?.id), !!state.session || state.settings || state.library);
    state.listLoaded = true;
    if (JSON.stringify(all) !== JSON.stringify(state.sessions)) {
      state.sessions = all;
      state.sessionsVersion += 1;
    }
    const wasQueued = state.session && state.queue.some(entry => entry.id === state.session.id);
    if (JSON.stringify(queue) !== JSON.stringify(state.queue)) state.queue = queue;
    if (wasQueued && !queue.some(entry => entry.id === state.session?.id)) {
      select(state.session.id).catch(e => setConn(`Could not open started agent: ${e.code ?? e.message}`));
    }
    const open = state.dormant && state.session && all.find((x) => x.id === state.session?.id);
    if (!document.hidden && open && (open.working || open.pending_interactions > 0)) {
      chat.ensureLive().catch(() => {});
    }
    schedule();
    if (((!state.session && !state.library && !state.settings && !fresh) || unified.visible) && !document.hidden) {
      refreshInbox().catch(() => {});
    }
  }

  /** Reads the prompts of every session the list says is waiting on you. */
  async function refreshInbox() {
    // A request is immutable for a given session, run and request id.
    // Reuse matching bodies while polling. Never infer identity from a count.
    const request = state.inbox.begin(state.sessions);
    if (!request) return;
    const { generation, ids } = request;
    schedule();
    const results = await Promise.all(
      ids.map((id) => {
        const cached = state.inbox.waiting.get(id);
        const row = state.sessions.find(s => s.id === id);
        if (cached && row.pending_requests?.length === cached.pending.length &&
            row.pending_interactions === cached.pending.length) {
          return [id, {run_id:cached.runId, pending:cached.pending}];
        }
        return state.api
          .sessionTail(id, 1)
          .then((snap) => [id, snap])
          .catch(() => [id, null]);
      }),
    );
    if (!state.inbox.finish(generation, results)) return;
    schedule();
  }

  /** Answers a prompt from the inbox, bound to the run that asked. */
  async function answerFromInbox(entry, value) {
    if (!entry.runId) throw new Error('no_active_run');
    try {
      await state.api.answer(entry.sessionId, entry.request.request_id, entry.runId, value);
    } catch (error) {
      refreshSessions().catch(() => {});
      throw error;
    }
    state.inbox.answered(entry);
    if (mission.current === entry.sessionId) mission.selected = state.inbox.waiting.keys().next().value;
    schedule();
    refreshSessions().catch(() => {});
  }

  function setConn(text) {
    dom.conn.textContent = text;
  }

  function openAuthorization(id, choose, apply) {
    const api = state.api;
    if (api) authorizeProvider(api, async () => {
      if (state.api !== api) return;
      await refreshModels();
      return state.models;
    }, { id, choose, apply });
  }

  function showModels(current, choose, group) {
    const connect = () => openAuthorization(null, added => showModels(current, choose, added));
    const groups = group ? [group] : state.models?.groups;
    if (!groups?.length) return connect();
    $('connect-provider').onclick = () => { palette.close(); connect(); };
    browseModels({palette, $, groups, current, choose, preferences: () => saved.app, save: savePreference,
      notice:setConn, scope:group ? 'Choose a model from ' + group.label : 'Filter models by name, provider or capability'});
  }

  function backToWork() {
    state.settings = state.library = false;
    state.libraryOpenGeneration++;
    schedule();
    requestAnimationFrame(() => (fresh ? mission.text : state.session ? dom.conversation : dom.mission).focus({preventScroll:true}));
  }

  function openSettings(page = 'Appearance') {
    if (!state.api) return;
    if (quick.open) quick.close();
    panels.close({ restoreFocus: false });
    settingsView.show(page);
    state.settings = true;
    state.library = false;
    state.libraryOpenGeneration += 1;
    dom.goalEditor.hidden = true;
    schedule();
    refreshSettings();
    requestAnimationFrame(() => settingsView.focus());
  }

  async function refreshSettings() {
    if (!state.api || state.aboutLoading) return;
    state.aboutLoading = true;
    state.aboutError = '';
    schedule();
    try {
      state.about = await state.api.about();
      if (!nativePrefs) await readPreferences();
    }
    catch (e) { state.aboutError = e.code ?? 'connection_error'; }
    finally { state.aboutLoading = false; schedule(); }
  }

  /** Compares the open session with what was last seen and notifies. */
  function checkOpenAlerts() {
    const s = state.session;
    if (!s || state.readOnly || s.state === 'unloaded') {
      state.alertSeen = null;
      return;
    }
    if (liveSession()) notifier.reconcileLive(s);
    const now = { id: s.id, runId: s.runId, pending: s.pending, running: isRunning(s), outcome: s.state === 'failed' ? 'failed' : s.outcome };
    notifier.fire(sessionAlerts(state.alertSeen, now), state.settings || state.library || state.reviewing || state.planning);
    state.alertSeen = { id: now.id, runId: now.runId, pending: now.pending.map((p) => p.request_id), running: now.running };
  }

  function toggleNotifications() {
    const result = notifier.toggle();
    schedule();
    return result;
  }

  function renderNotifyToggle() {
    dom.notify.hidden = !notifier.supported || !state.api;
    dom.notify.disabled = !!notifier.busy;
    const on = notifier.enabled;
    const muted = on && !Object.values(notifier.kinds).some(Boolean);
    dom.notify.setAttribute('aria-label', muted ? 'All alert events off' : on ? 'Alerts on' : 'Alerts off');
    dom.notify.setAttribute('aria-pressed', String(on));
    if (on && settingsView.testError.textContent) {
      dom.notify.setAttribute('aria-label', 'Last alert test failed');
      dom.notify.title = 'Last alert test failed. Retry in Settings → Notifications.';
      return;
    }
    if (muted) {
      dom.notify.title = 'Choose events in Settings → Notifications to receive alerts';
      return;
    }
    if (notifier.native) {
      dom.notify.title = on ? 'Turn off background alerts for this workspace' : 'Get native alerts for background sessions in this workspace';
      return;
    }
    dom.notify.title = notifier.blocked
      ? 'Notifications are blocked for this page in the browser settings'
      : on
        ? 'Notifying when an agent needs you or finishes while this tab is in the background. Click to turn off.'
        : 'Notify me when an agent needs approval, asks a question or finishes while this tab is in the background';
  }

  // ------------------------------------------------------------- routes

  /** Pushes the address of what is on screen; history entries per view. */
  function syncUrl() {
    if (!state.routeReady) return;
    const path = fresh && !state.settings && !state.library ? '/new' : routePath({
      session: state.session?.id ?? null,
      review: state.reviewing && !!state.session,
      plan: state.planning && !!state.session,
      settings: state.settings,
      library: state.library,
      savedPlan: state.library ? views.selectedPlanId : null,
    });
    if (path !== window.location.pathname) history.pushState(null, '', path);
  }

  /** Shows what an address names: on load, and on back/forward. */
  async function applyRoute(route) {
    if (quick.open) quick.close();
    if (palette.isOpen) palette.close();
    if (route.fresh) { newAgent(); return; }
    if (route.settings) { openSettings(); return; }
    if (route.library) { views.openPlans(route.savedPlan); return; }
    state.settings = false;
    state.library = false;
    schedule();
    if (route.session == null) {
      goHome();
      // A cold desktop project must finish startup before opening a dialog.
      if (projects && location.search === '?manage') {
        history.replaceState(null, '', '/');
        manageHistory();
      }
      return;
    }
    if (state.session?.id !== route.session) {
      try {
        await select(route.session);
      } catch (e) {
        setConn(e instanceof ApiError && e.status === 404 ? `Session ${route.session} not found` : `Could not open session: ${e.code ?? e.message}`);
        state.session = null;
        history.replaceState(null, '', '/');
        schedule();
        return;
      }
    }
    if (route.review && !state.reviewing) views.openReview(null);
    if (!route.review && state.reviewing) {
      state.reviewing = false;
      schedule();
    }
    if (route.plan && !state.planning) views.openPlan();
    if (!route.plan && state.planning) {
      state.planning = false;
      schedule();
    }
  }

  function goHome(refresh = true) {
    fresh = false;
    setConn('');
    state.inboxStep = null;
    chat.switchDraft(null);
    state.settings = false;
    state.library = false;
    state.libraryOpenGeneration += 1;
    state.selectGeneration += 1;
    state.dormant = false;
    state.stream?.abort();
    state.stream = null;
    state.session = null;
    state.sessionAutonomy = null;
    state.readOnly = false;
    state.reviewing = false;
    state.planning = false;
    state.pendingKey = null;
    dom.goalEditor.hidden = true;
    state.inbox.checkList();
    if (refresh && state.api) refreshSessions().catch(() => {});
    schedule();
  }

  /** Focus the group itself. Enter after navigation must never grant access. */
  function focusPrompt(card) {
    if (!dom.mission.hidden) mission.revealPrompt(card);
    card.focus({ preventScroll: true });
    card.scrollIntoView({ block: 'nearest' });
  }

  function openInbox(delta) {
    if (!dom.mission.hidden) {
      if (inbox.cardNodes.length) focusPrompt(inbox.cardNodes[0]);
      else focusPrompt(inbox.root);
      return;
    }
    goHome();
    requestAnimationFrame(() => {
      if (dom.mission.hidden) return;
      if (inbox.cardNodes.length) stepPending(delta);
      else {
        focusPrompt(inbox.root);
        state.inboxStep = delta;
      }
    });
  }

  function stepPending(delta) {
    if (state.session && needsInbox(pendingCount(state.sessions, liveSession()), dom.pending.children.length, state.readOnly)) {
      openInbox(delta);
      return;
    }
    const cards = state.session ? [...dom.pending.children] : inbox.cardNodes;
    const current = cards.findIndex((card) => card.contains(document.activeElement));
    const index = stepPrompt(cards.length, current, delta);
    if (index < 0) {
      if (!state.session && state.inbox.status(state.sessions).text) focusPrompt(inbox.root);
      else chat.notice('Nothing is waiting for you');
      return;
    }
    focusPrompt(cards[index]);
  }

  function newAgent() {
    sidebar.show();
    panels.close({ restoreFocus: false });
    goHome(false);
    fresh = true;
    requestAnimationFrame(() => mission.focus());
  }

  function reconnect(row) {
    if (!row?.provider_id) return;
    const choice = sessionSelection(row);
    openAuthorization(row.provider_id, null, async () => {
      if (state.session?.id !== row.id) await openWaiting(row.id);
      if (state.session?.id === row.id) await chat.switchModel(choice.provider_id, choice.model, true);
    });
  }

  function pickModel(draft) {
    const id = state.session?.id;
    const current = draft ? mission.selection ?? state.models?.default : sessionSelection(state.sessions.find(s => s.id === id));
    showModels(current, choice => {
      if (draft) {
        mission.edited.add('model');
        mission.selection = choice;
        mission.setModels(state.models);
        mission.focus();
      } else if (state.session?.id === id && !dom.model.disabled &&
          (current?.provider_id !== choice.provider_id || current.model !== choice.model)) {
        chat.switchModel(choice.provider_id, choice.model);
      }
    });
  }

  function manageHistory() {
    panels.close({ restoreFocus: false });
    const all = state.sessions;
    if (!all.length) return;
    const path = state.about?.workspace?.path || projects?.name || dom.project.title;
    async function remove(rows, project, name) {
      const ids = rows.map(s => s.id);
      if (!await confirmInPage('Delete ' + name + '?', path + ' · Permanently delete ' + ids.length + (ids.length === 1 ? ' session' : ' sessions') + ', including transcripts and drafts. Project files and saved plans stay.', 'Delete')) return;
      try {
        await state.api.deleteHistory(ids, project);
        if (ids.includes(state.session?.id)) newAgent();
        chat.forget(ids);
        forgetBriefs(ids);
        await refreshSessions();
        setConn('History deleted');
        if (project && !mission.text.value) projects?.cleared?.();
      } catch (e) {
        setConn(({unfinished_worktree:'Resolve worktrees first', start_queued:'Remove queued starts first', session_busy:'Stop running agents first', history_changed:'Session live or list changed. Review again.'})[e.code] ?? e.code ?? e.message);
      }
    }
    const items = all.map(s => ({
      id: 'session-' + s.id, group: 'Delete', label: sessionTitle(s), keywords: s.model,
      detail: '#' + s.id + ' · ' + sessionMeta(s, null).text,
      run: () => remove([s], false, '#' + s.id + ' ' + sessionTitle(s))
    }));
    items.unshift({ id:'project', group:'Delete', label:'All project history', detail:String(all.length), keywords:'project', run: () => remove(all, true, 'all project history') });
    palette.open(items, 'Delete a session or all project history');
  }

  function commands() {
    if (!state.api) return [];
    const s = state.settings || state.library ? null : state.session;
    const run = s?.runId;
    return buildCommands(
      {
        session: s && {
          id: s.id,
          running: isRunning(s),
          readOnly: state.readOnly || chat.rewindBlocked(s.id),
          stopping: s.stopping || state.link === 'reconnecting',
          goalState: s.goal?.state ?? null,
          hasChanges: !!s.offset || collectChanges(s.items).size > 0,
          worktree: !!state.sessions.find((x) => x.id === s.id)?.worktree,
          canMoveToWorktree: state.readOnly && waitNotice(state.waitCode).canMove,
          mode: s.mode,
          hasPlan: !planIsEmpty(s.plan),
          canSavePlan: saveState({ plan: s.plan, readOnly: state.readOnly }).ok,
        },
        sessions: state.sessions.map((summary) => ({
          id: summary.id,
          title: sessionTitle(summary),
          project: projects?.name || state.about?.workspace?.name,
          meta: [chat.draftIds.has(summary.id) && 'Draft', sessionMeta(summary, null).text].filter(Boolean).join(' · '),
        })),
        autonomy: s && !state.readOnly && !chat.rewindBlocked(s.id) && state.sessionAutonomy && {
          level: state.sessionAutonomy.level,
          levels: state.sessionAutonomy.levels.map((level) => ({ id: level.id, label: MODE_LABELS[level.id] ?? level.id, summary: level.summary })),
        },
        models: state.models && {
          current: (() => {
            const summary = s && state.sessions.find((x) => x.id === s.id);
            return sessionSelection(summary);
          })(),
          choices: state.models.groups.flatMap((g) => g.models.map((model) => ({ provider_id: g.provider_id, label: g.label, model }))),
        },
        mac: MAC, focused: panels.state.canFocus ? focused : undefined,
        pending: pendingCount(state.sessions, liveSession()),
        canGoHome: fresh || state.settings || state.library,
      },
      {
        toggleFocus, find: () => chat.focusConsole(chat.find), stop: () => chat.stop(run), inbox: () => showInbox(),
        review: () => views.openReview(null),
        rewind: chat.openRewind,
        fork: chat.openFork,
        newSession: newAgent,
        focusMessage: () => chat.focusConsole(() => dom.message.focus()),
        currentSession: () => chat.focusConsole(() => dom.conversation.focus({ preventScroll: true })),
        editGoal: chat.editGoal,
        goal: chat.goalAction,
        autonomy: chat.setAutonomyLevel,
        select: (id) => select(id).catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`)),
        home: goHome,
        settings: openSettings,
        authorize: () => openAuthorization(),
        library: views.openPlans,
        savePlan: () => {
          if (!s) return;
          views.saveCurrentPlan(s.id, s.plan.revision).then((saved) => chat.flashHint(`Saved “${saved.saved_plan.title}”.`))
            .catch((e) => setConn(e.code === 'plan_changed' ? 'The plan changed. Save its current revision again.' : `Not saved: ${e.code ?? e.message}`));
        },
        model: chat.switchModel,
        land: (action) => state.session && landWorktree(state.session.id, action),
        continueInWorktree: chat.continueInWorktree,
        exportSession: views.exportSession,
        openPlan: views.openPlan,
        setMode: (mode) => views.setMode(mode).catch((e) => setConn(`Could not switch: ${e.code ?? e.message}`)),
        startPlan: (phase) => views.startPlan(phase).catch((e) => setConn(`Could not start: ${e.code ?? e.message}`)),
      },
    );
  }

  function openPalette() {
    if (!state.api) return;
    panels.close({ restoreFocus: false });
    const shortcuts = [
      {id:'activity', group:'Go to', label:'Agent activity', keywords:'progress running queue blockers', run:() => {
        if (panels.state.sessions) panels.open('sessions');
        sidebar.show('activity');
      }},
    ];
    if (state.sessions.length) shortcuts.push({id:'history', group:'Go to', label:'Manage history', keywords:'delete remove project agent sessions', run:manageHistory});
    const project = projects?.name || state.about?.workspace?.name;
    if (project) shortcuts.push({id:'project', group:'Project', label:project, keywords:'current folder', run:() => goHome()});
    const terms = {
      Appearance: 'theme light dark density font text size motion',
      Providers: 'models connections authorize keys',
      Shortcuts: 'keyboard keys commands',
      'Agent defaults': 'model permission autonomy isolation worktree',
      Notifications: 'alerts background sounds',
      Project: 'workspace trust limits versions about',
    };
    for (const label of settingsView.tabs.keys()) {
      shortcuts.push({id:'settings-' + label, group:'Settings', label, keywords:terms[label], run:() => openSettings(label)});
    }
    if (!state.settings && !state.library && chat.recoverable()) {
      shortcuts.push({id:'recover', group:'Run', label:'Continue last request', keywords:'retry resume interrupted failed', run:chat.recover});
    }
    palette.open([...shortcuts, ...commands(), ...projects?.commands?.(true) ?? []]);
  }

  function wire() {
    wireDivider(dom.shell, dom.divider);
    wireCompletions(dom.message, $('slash'), {
      commands, open: (items, scope) => scope === 'Switch model' ? pickModel(false) : palette.open(items, scope),
      generation: () => state.selectGeneration,
      search: (query, signal) => state.api.mentions(state.session.id, query, signal),
    });
    chat.wire(views.exportSession);
    window.addEventListener('focus', schedule);
    setInterval(() => {
      if (!document.hidden && (isRunning(state.session) || unified.visible || !dom.activityList.hidden)) updateClocks();
    }, 1000);
    notifier.ready?.then(schedule, () => setConn('Desktop alerts are unavailable. Reopen this workspace to retry.'));
    dom.paletteOpen.textContent = MAC ? '⌘K' : 'Ctrl K';
    dom.paletteOpen.setAttribute('aria-label', 'Command palette · ' + dom.paletteOpen.textContent);
    panels.layout.setAttribute('aria-keyshortcuts', MAC ? 'Meta+\\' : 'Control+\\');
    panels.layout.addEventListener('click', toggleFocus);
    dom.paletteOpen.addEventListener('click', openPalette);
    dom.needsYou.addEventListener('click', () => showInbox());
    dom.settingsOpen.addEventListener('click', (e) => {
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
      e.preventDefault();
      quick.showModal();
      quick.scrollTop = 0;
      schedule();
    });
    dom.notify.addEventListener('click', async () => {
      try { await toggleNotifications(); }
      catch (error) { setConn(typeof error === 'string' ? error : 'Could not save notification preferences'); }
      if (notifier.blocked) setConn('Notifications are blocked for this page in the browser settings');
      schedule();
    });
    document.addEventListener('keydown', (e) => {
      const leader = Date.now() - state.leader < 1000;
      state.leader = 0;
      if (e.isComposing || e.defaultPrevented || document.querySelector('dialog[open]:not(#palette):not(#side-drawer)')) return;
      if (e.key.toLowerCase() === 'k' && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        if (palette.isOpen) palette.close();
        else openPalette();
        return;
      }
      if (palette.isOpen || dom.confirm.open || panels.isOpen) return;
      if (state.api && (e.metaKey || e.ctrlKey) && !e.altKey) {
        const key = e.key.toLowerCase();
        if (!e.shiftKey && key === 'i') {
          e.preventDefault();
          if (!e.repeat) showInbox();
          return;
        }
        if (e.shiftKey && key === 'm' && (fresh || (state.session && !dom.model.disabled)) && !state.settings && !state.library) {
          e.preventDefault();
          if (!e.repeat) pickModel(fresh);
          return;
        }
      }
      if ((e.metaKey || e.ctrlKey) && e.key === ',' && !e.shiftKey && !e.altKey) {
        e.preventDefault();
        openSettings();
        return;
      }
      if (state.session && !state.reviewing && !state.planning && !state.library && !state.settings &&
          (e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'f') {
        e.preventDefault();
        chat.find();
        return;
      }
      if (panels.state.canFocus && e.key === '\\' && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        if (!e.repeat) toggleFocus();
        return;
      }
      if (state.api && isPlainKey(e)) {
        const otherView = state.reviewing || state.planning || state.settings || state.library;
        if (state.reviewing && !state.settings && !state.library && (e.key === 'n' || e.key === 'p')) {
          if (views.stepRequest(e.key === 'n' ? 1 : -1)) e.preventDefault();
          return;
        }
        const prompt = { ']': 1, '[': -1 }[e.key];
        if (prompt) {
          e.preventDefault();
          if (!otherView) stepPending(prompt);
          else if (pendingCount(state.sessions, liveSession())) openInbox(prompt);
          return;
        }
        const step = { j: 1, k: -1 }[e.key];
        if (step && state.reviewing && !state.settings && !state.library) {
          if (views.stepFile(step)) e.preventDefault();
          return;
        }
        if (step && !otherView) {
          e.preventDefault();
          if (state.session || fresh) sidebar.step(state.session?.id, step);
          else mission.step(step);
          return;
        }
        if (e.key === 'g') {
          state.leader = Date.now();
          return;
        }
        if (leader && e.key === 's' && !otherView) {
          e.preventDefault();
          if (!state.session && !fresh) {
            if (!mission.tools.hidden) mission.filter.focus();
          } else {
            if (panels.state.sessions) panels.open('sessions');
            sidebar.show('search');
          }
          return;
        }
        if (leader && e.key === 'r' && state.session && !otherView) {
          e.preventDefault();
          views.openReview(null);
          return;
        }
        if (leader && e.key === 'm') {
          e.preventDefault();
          goHome();
          return;
        }
      }
      if (e.key === '.' && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        chat.stop();
      }
      // Esc leaves the message box and filter, so single-key shortcuts work.
      if (e.key === 'Escape' && (e.target === dom.message || e.target === mission.text || e.target === dom.filter)) {
        /** @type {HTMLElement} */ (e.target).blur();
        return;
      }
      if (e.key === 'Escape' && (state.settings || state.library)) return backToWork();
      if (e.key === 'Escape' && state.reviewing && !(/** @type {Element} */ (e.target).closest('textarea, input'))) {
        views.closeReview();
      }
      if (e.key === 'Escape' && state.planning && !(/** @type {Element} */ (e.target).closest('textarea, input'))) {
        views.closePlan();
      }
    });
    dom.chatMode.addEventListener('change', () => {
      views.setMode(dom.chatMode.value).catch(e => {
        setConn(`Could not switch: ${e.code ?? e.message}`);
        schedule();
      });
    });
    dom.savedPlans.onclick = () => {
      sidebar.options(false);
      panels.close({restoreFocus:false});
      views.openPlans();
    };
    dom.newSession.addEventListener('click', newAgent);
    dom.manageHistory.addEventListener('click', () => { sidebar.options(false); manageHistory(); });
    dom.model.addEventListener('click', () => pickModel(false));
    mission.model.addEventListener('click', () => pickModel(true));
    window.addEventListener('popstate', () => {
      if (state.api) applyRoute(parseRoute(window.location.pathname));
    });
    window.addEventListener('storage', event => {
      notifier.reconcilePreferences();
      if (!nativePrefs && (!event.key || /^bonsai[.](defaults|textSize|density)/.test(event.key))) readPreferences();
      schedule();
    });
    for (const link of document.querySelectorAll('.brand, #all-sessions')) link.addEventListener('click', (e) => {
      // A reload would drop the in-memory token; stay in the page.
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
      e.preventDefault();
      panels.close({ restoreFocus: false });
      goHome();
    });
  }

  return { wire, schedule, refreshSessions, refreshSettings, refreshAutonomy, refreshModels, applyRoute };
}
