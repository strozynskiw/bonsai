// Coordinate Mission control, navigation, notifications and the shared render loop.
import { ApiError } from './api.js';
import { MissionView, todayUsage } from './mission.js';
import { InboxView, inboxEntries, needsInbox, pendingCount } from './inbox.js';
import { Notifier, listAlerts, promptIndex, sessionAlerts } from './notify.js';
import { sessionSelection } from './models.js';
import { Palette, buildCommands, wireCompletions } from './palette.js';
import { ResponsivePanels } from './panels.js';
import { collectChanges } from './review.js';
import { planIsEmpty, saveState } from './plan.js';
import { SettingsView, loadDensity, loadTextSize, saveDensity, saveTextSize } from './settings.js';
import { ThemeController } from './theme.js';
import { isPlainKey, parseRoute, routePath, stepPrompt, stepSession } from './route.js';
import { isRunning } from './store.js';
import { el, formatCost, waitNotice, formatTokens, promptFocus, sessionMeta, sessionTitle } from './view.js';
import { createConsole, MODE_LABELS } from './console.js';
import { createSessionViews } from './session-views.js';
import { createLanding, createConfirmation } from './landing.js';
import { createSpawn } from './spawn.js';

export function createWorkspace({ state, dom, $ }) {
  const theme = new ThemeController(schedule);
  let focused = false;
  const panels = new ResponsivePanels({
    shell: dom.shell, layout: $('focus-mode'),
    dialog: $('side-drawer'), title: $('drawer-title'), host: $('drawer-body'), close: $('drawer-close'),
    panels: { sessions: $('session-panel'), context: $('context-panel') },
    buttons: { sessions: $('sessions-open'), context: $('context-open') }, filter: dom.filter,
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

  const notifier = new Notifier({
    open: openWaiting,
    title: (id) => sessionTitle(state.sessions.find((x) => x.id === id) ?? { id }),
  });

  const settingsView = new SettingsView(dom.settings, {
    home: goHome,
    refresh: refreshSettings,
    changed: schedule,
    toggleNotifications,
    testAlert: () => notifier.test(),
    setNotificationKind: (kind, enabled) => notifier.setKind(kind, enabled),
    setDensity: (value) => { document.documentElement.dataset.density = saveDensity(value); },
    setTextSize: (value) => { document.documentElement.dataset.textSize = saveTextSize(value); },
    setTheme: (value) => theme.set(value),
  });

  // Actions run after construction, once the console and session views are wired.
  const mission = new MissionView(dom.mission, {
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

  const inbox = new InboxView(mission.inboxRoot, {
    answer: answerFromInbox,
    open: openWaiting,
    retry: () => { refreshSessions().catch(() => {}); },
  }, state.responses);

  const confirmInPage = createConfirmation(dom, $);
  const chat = createConsole({
    state, dom, $, schedule, renderWorkspace: render, setConn, panels, mission, MAC,
    refreshSessions, confirmInPage, openReview: (...args) => views.openReview(...args),
  });
  const { select, refreshModels, refreshAutonomy } = chat;
  const { landWorktree } = createLanding({ state, confirmInPage, refreshSessions, setConn, chat });
  const { spawn, queueAction } = createSpawn({
    state, confirmInPage, refreshSessions, select, openPlan: () => views.openPlan(), setConn,
  });
  const views = createSessionViews({
    state, dom, schedule, setConn, refreshSessions, goHome, chat, spawn, landWorktree,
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
    renderSessions();
    const summary = s && state.sessions.find((x) => x.id === s.id);
    const queued = s && state.queue.find(entry => entry.id === s.id);
    const home = !s && !!state.api && !state.settings && !state.library;
    dom.project.textContent = state.about?.workspace?.name || 'This workspace';
    dom.title.textContent = state.library ? 'Saved plans' : state.settings ? 'Settings'
      : s ? sessionTitle(summary ?? { id: s.id }) : home ? 'Mission control' : '';
    const isolation = summary?.worktree ? 'worktree' : '';
    const phase = queued ? queued.state === 'held' ? 'held' : 'queued' : state.readOnly ? 'read-only' : '';
    dom.detail.textContent = s && !state.settings && !state.library ? [isolation, phase].filter(Boolean).join(' · ') : '';
    dom.title.title = [dom.title.textContent, dom.detail.textContent].filter(Boolean).join(' · ');
    dom.detail.title = isolation ? 'Runs in its own Git worktree. Merge, keep or discard its changes from the command palette or Mission control.' : '';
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
    if (state.settings) dom.settingsOpen.setAttribute('aria-current', 'page');
    else dom.settingsOpen.removeAttribute('aria-current');
    if (state.settings) settingsView.render({ about: state.about, loading: state.aboutLoading, error: state.aboutError,
      notifications: { busy: notifier.busy, supported: notifier.supported, enabled: notifier.enabled, blocked: notifier.blocked, kinds: notifier.kinds }, density: loadDensity(), theme: theme.preference });
    dom.mission.hidden = !home;
    const restorePrompt = home ? promptFocus(inbox.list, dom.mission) : promptFocus(dom.pending, dom.conversation);
    if (home) {
      mission.setLimit(state.agentLimit);
      mission.render(state.sessions, state.queue);
      inbox.render(inboxEntries(state.sessions, state.inbox.waiting, state.inbox.seen), state.inbox.status(state.sessions));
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
    const rewindBlocked = chat.render(s, summary, queued);
    restorePrompt?.();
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
    views.render(s, summary, rewindBlocked);
  }

  /** "today: 3 agents · $1.20" for Mission control's top bar. */
  function todayLine(today) {
    if (!today.agents) return '';
    const cost = today.cost_micros == null ? 'cost unknown' : formatCost(today.cost_micros);
    const partial = today.cost_micros != null && today.unpriced ? ` + ${today.unpriced} unpriced` : '';
    return `today: ${today.agents} agent${today.agents === 1 ? '' : 's'} · ${cost}${partial}`;
  }

  const RECENT_ROWS = 8;

  function renderSessions() {
    const query = dom.filter.value.trim().toLowerCase();
    const s = state.session;
    const now = Date.now();
    const live = liveSession() ? { pending: s.pending, running: isRunning(s), goal: s.goal?.state ?? null } : null;
    // Minute resolution is enough for the relative times in the meta column.
    const key = JSON.stringify([query, state.sessionsVersion, s?.id, live, state.showOlder, Math.floor(now / 60000)]);
    if (key === state.sessionsKey) return;
    state.sessionsKey = key;
    const matching = state.sessions.filter((summary) => !query || sessionTitle(summary).toLowerCase().includes(query));
    // The current session always stays visible, even when it is older.
    const visible = state.showOlder || query
      ? matching
      : matching.filter((summary, index) => index < RECENT_ROWS || summary.id === s?.id);
    const rows = visible.map((summary) => {
      const current = s?.id === summary.id;
      const meta = sessionMeta(summary, current ? live : null, now);
      const li = el('li');
      const button = el('button', 'session');
      button.type = 'button';
      button.setAttribute('aria-current', String(current));
      button.dataset.id = String(summary.id);
      button.title = `${sessionTitle(summary)} · session ${summary.id}`;
      button.append(el('span', `dot${meta.dot ? ` ${meta.dot}` : ''}`), el('span', 'title', sessionTitle(summary)));
      button.append(el('span', `meta-field${meta.tone ? ` ${meta.tone}` : ''}`, meta.text));
      button.addEventListener('click', () => select(summary.id).catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`)));
      li.append(button);
      return li;
    });
    const hidden = matching.length - visible.length;
    if (hidden > 0) {
      const li = el('li');
      const more = el('button', 'show-older', `Show ${hidden} older`);
      more.type = 'button';
      more.addEventListener('click', () => {
        state.showOlder = true;
        schedule();
      });
      li.append(more);
      rows.push(li);
    }
    if (!rows.length) rows.push(el('li', 'meta empty-list', query ? 'No matching sessions.' : 'No sessions yet.'));
    dom.sessions.replaceChildren(...rows);
  }

  // ----------------------------------------------------------------- actions

  async function refreshSessions() {
    const generation = ++state.sessionsGeneration;
    const retainResponses = state.responses.beforeRefresh();
    const all = [];
    const queue = [];
    let after = 0;
    try {
      for (;;) {
        const page = await state.api.listSessions(after);
        if (page.agents?.limit) state.agentLimit = page.agents.limit;
        all.push(...page.sessions);
        queue.push(...(page.queue ?? []));
        if (!page.next_after || page.sessions.length < 100) break;
        after = page.next_after;
      }
    } catch (error) {
      if (generation === state.sessionsGeneration) {
        state.inbox.failList();
        schedule();
      }
      throw error;
    }
    if (generation !== state.sessionsGeneration) return;
    retainResponses(all);
    all.sort((a, b) => (b.updated_at_ms ?? 0) - (a.updated_at_ms ?? 0) || b.id - a.id);
    notifier.fire(listAlerts(state.listLoaded ? state.sessions : null, all, liveSession()?.id), !!state.session || state.settings || state.library);
    state.listLoaded = true;
    if (JSON.stringify(all) !== JSON.stringify(state.sessions)) {
      state.sessions = all;
      state.sessionsVersion += 1;
    }
    const wasQueued = state.session && state.queue.some(entry => entry.id === state.session.id);
    state.queue = queue;
    if (wasQueued && !queue.some(entry => entry.id === state.session?.id)) {
      select(state.session.id).catch(e => setConn(`Could not open started agent: ${e.code ?? e.message}`));
    }
    const open = state.dormant && state.session && all.find((x) => x.id === state.session?.id);
    if (!document.hidden && open && (open.working || open.pending_interactions > 0)) {
      chat.ensureLive().catch(() => {});
    }
    schedule();
    if (!state.session && !document.hidden) {
      refreshInbox().catch(() => {});
    }
  }

  /** Reads the prompts of every session the list says is waiting on you. */
  async function refreshInbox() {
    const request = state.inbox.begin(state.sessions);
    if (!request) return;
    const { generation, ids } = request;
    schedule();
    const results = await Promise.all(
      ids.map((id) =>
        state.api
          .sessionTail(id, 1)
          .then((snap) => [id, snap])
          .catch(() => [id, null]),
      ),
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
    schedule();
    refreshSessions().catch(() => {});
  }

  function setConn(text) {
    dom.conn.textContent = text;
  }

  function openSettings() {
    if (!state.api) return;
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
    try { state.about = await state.api.about(); }
    catch (e) { state.aboutError = e.code ?? 'connection_error'; }
    finally { state.aboutLoading = false; schedule(); }
  }

  /** Compares the open session with what was last seen and notifies. */
  function checkOpenAlerts() {
    const s = state.session;
    if (!s || state.readOnly) {
      state.alertSeen = null;
      return;
    }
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
    const path = routePath({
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
    if (palette.isOpen) palette.close();
    if (route.settings) { openSettings(); return; }
    if (route.library) { views.openPlans(route.savedPlan); return; }
    state.settings = false;
    state.library = false;
    schedule();
    if (route.session == null) {
      goHome();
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

  function goHome() {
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
    if (state.api) refreshSessions().catch(() => {});
    schedule();
  }

  /** j / k: next / previous session in sidebar order. */
  function stepSidebar(delta) {
    const ids = [...dom.sessions.querySelectorAll('button.session')].map((b) => Number(/** @type {HTMLElement} */ (b).dataset.id));
    const id = stepSession(ids, state.session?.id, delta);
    if (id != null && id !== state.session?.id) select(id).catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`));
  }

  /** Focus the group itself. Enter after navigation must never grant access. */
  function focusPrompt(card) {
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

  /** "+", ⌘K → New agent, and g m: Mission control with the composer ready. */
  function newAgent() {
    goHome();
    requestAnimationFrame(() => mission.focus());
  }

  async function newSession() {
    newAgent();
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
          hasChanges: collectChanges(s.items).size > 0,
          worktree: !!state.sessions.find((x) => x.id === s.id)?.worktree,
          canMoveToWorktree: state.readOnly && waitNotice(state.waitCode).canMove,
          mode: s.mode,
          hasPlan: !planIsEmpty(s.plan),
          canSavePlan: saveState({ plan: s.plan, readOnly: state.readOnly }).ok,
        },
        sessions: state.sessions.map((summary) => ({
          id: summary.id,
          title: sessionTitle(summary),
          meta: sessionMeta(summary, null).text,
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
        canGoHome: state.settings || state.library,
      },
      {
        toggleFocus, stop: () => chat.stop(run), inbox: () => openInbox(1),
        review: () => views.openReview(null),
        rewind: chat.openRewind,
        fork: chat.openFork,
        newSession,
        focusMessage: () => chat.focusConsole(() => dom.message.focus()),
        currentSession: () => chat.focusConsole(() => dom.conversation.focus({ preventScroll: true })),
        editGoal: chat.editGoal,
        goal: chat.goalAction,
        autonomy: chat.setAutonomyLevel,
        select: (id) => select(id).catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`)),
        home: goHome,
        settings: openSettings,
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
    palette.open(commands());
  }

  function wire() {
    wireCompletions(dom.message, $('slash'), {
      commands, open: (items, scope) => palette.open(items, scope),
      generation: () => state.selectGeneration,
      search: (query, signal) => state.api.mentions(state.session.id, query, signal),
    });
    chat.wire(views.exportSession);
    window.addEventListener('focus', schedule);
    notifier.ready?.then(schedule, () => setConn('Desktop alerts are unavailable. Reopen this workspace to retry.'));
    dom.paletteOpen.textContent = MAC ? '⌘K' : 'Ctrl K';
    panels.layout.setAttribute('aria-keyshortcuts', MAC ? 'Meta+\\' : 'Control+\\');
    panels.layout.addEventListener('click', toggleFocus);
    dom.paletteOpen.addEventListener('click', openPalette);
    dom.needsYou.addEventListener('click', () => openInbox(1));
    dom.settingsOpen.addEventListener('click', (e) => {
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
      e.preventDefault();
      openSettings();
    });
    dom.notify.addEventListener('click', async () => {
      try { await toggleNotifications(); }
      catch (error) { setConn(typeof error === 'string' ? error : 'Could not save notification preferences'); }
      if (notifier.blocked) setConn('Notifications are blocked for this page in the browser settings');
      schedule();
    });
    document.addEventListener('keydown', (e) => {
      if (e.isComposing || e.defaultPrevented || document.querySelector('dialog[open]:not(#palette):not(#side-drawer)')) return;
      if (e.key.toLowerCase() === 'k' && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        if (palette.isOpen) palette.close();
        else openPalette();
        return;
      }
      if (palette.isOpen || dom.confirm.open || panels.isOpen) return;
      if (panels.state.canFocus && e.key === '\\' && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        if (!e.repeat) toggleFocus();
        return;
      }
      if (state.api && isPlainKey(e)) {
        const otherView = state.reviewing || state.planning || state.settings || state.library;
        const prompt = { ']': 1, '[': -1 }[e.key];
        if (prompt) {
          e.preventDefault();
          if (!otherView) stepPending(prompt);
          else if (pendingCount(state.sessions, liveSession())) openInbox(prompt);
          return;
        }
        const step = !otherView && { j: 1, k: -1 }[e.key];
        if (step) {
          e.preventDefault();
          stepSidebar(step);
          return;
        }
        if (e.key === 'g') {
          state.leader = Date.now();
          return;
        }
        if (e.key === 'm' && Date.now() - state.leader < 1000) {
          e.preventDefault();
          state.leader = 0;
          goHome();
          return;
        }
      }
      if (e.key === '.' && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey) {
        e.preventDefault();
        chat.stop();
      }
      // Esc leaves the message box and filter, so single-key shortcuts work.
      if (e.key === 'Escape' && (e.target === dom.message || e.target === dom.filter)) {
        /** @type {HTMLElement} */ (e.target).blur();
        return;
      }
      if (e.key === 'Escape' && state.reviewing && !(/** @type {Element} */ (e.target).closest('textarea, input'))) {
        views.closeReview();
      }
      if (e.key === 'Escape' && state.planning && !(/** @type {Element} */ (e.target).closest('textarea, input'))) {
        views.closePlan();
      }
    });
    dom.newSession.addEventListener('click', newSession);
    window.addEventListener('popstate', () => {
      if (state.api) applyRoute(parseRoute(window.location.pathname));
    });
    window.addEventListener('storage', () => {
      document.documentElement.dataset.density = loadDensity();
      document.documentElement.dataset.textSize = loadTextSize();
      schedule();
    });
    for (const link of document.querySelectorAll('.brand, .all-sessions')) link.addEventListener('click', (e) => {
      // A reload would drop the in-memory token; stay in the page.
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
      e.preventDefault();
      panels.close({ restoreFocus: false });
      goHome();
    });
    dom.filter.addEventListener('input', schedule);
  }

  return { wire, schedule, refreshSessions, refreshSettings, refreshAutonomy, refreshModels, applyRoute };
}
