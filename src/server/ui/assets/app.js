// Entry point: connection, session selection, event stream, and render loop.
import { ImageDrafts, attachmentPolicy } from './image-drafts.js';
import { TranscriptImages, renderImageDrafts } from './attachments.js';
import { Api, ApiError, requestId } from './api.js';
import { canRetryRun, canSendMessage, ConversationUpdates, nearConversationEnd, pendingFollowups, resizeMessageInput, RETRY_MESSAGE, retryTarget } from './chat.js';
import { readEvents } from './sse.js';
import { MissionView, agentsBusy, holdReason, rememberBrief, todayUsage } from './mission.js';
import { InboxState, InboxView, inboxEntries, needsInbox, pendingCount } from './inbox.js';
import { Notifier, listAlerts, sessionAlerts } from './notify.js';
import { fillModelSelect, parseChoice, sessionSelection } from './models.js';
import { Palette, buildCommands } from './palette.js';
import { ResponsivePanels } from './panels.js';
import { RewindDialog } from './rewind.js';
import { ReviewView, collectChanges, composeMessage } from './review.js';
import { PlanView, planIsEmpty, planToMarkdown, saveState } from './plan.js';
import { PlanLibraryView } from './plans.js';
import { SettingsView, loadDensity, loadTextSize, saveDensity, saveTextSize } from './settings.js';
import { ThemeController } from './theme.js';
import { isPlainKey, parseRoute, routePath, stepPrompt, stepSession } from './route.js';
import { applyEvent, applySnapshot, emptySession, isRunning, prependTranscript, recordAnswer } from './store.js';
import { answeredLine, captureToolDisclosures, el, formatCost, waitNotice, formatTokens, phoneSummary, renderContext, renderPending, renderTranscript, restoreToolDisclosures, sessionMeta, sessionTitle } from './view.js';

const $ = (id) => /** @type {HTMLElement} */ (document.getElementById(id));
const dom = {
  title: $('session-title'),
  detail: $('session-detail'),
  project: $('project-name'),
  needsYou: $('needs-you'),
  conn: $('conn'),
  linkBar: $('link-bar'),
  waitBar: $('wait-bar'),
  waitText: $('wait-text'),
  continueWorktree: $('continue-worktree'),
  rewindOpen: $('rewind-open'),
  rewindCheck: $('rewind-check'),
  usage: $('usage'),
  phoneSummary: $('phone-summary'),
  paletteOpen: $('palette-open'),
  settingsOpen: $('settings-open'),
  settings: $('settings'),
  library: $('plan-library'),
  notify: /** @type {HTMLButtonElement} */ ($('notify')),
  modeWrap: $('mode-wrap'),
  modelWrap: $('model-wrap'),
  model: /** @type {HTMLSelectElement} */ ($('model')),
  mode: /** @type {HTMLSelectElement} */ ($('mode')),
  filter: /** @type {HTMLInputElement} */ ($('filter')),
  newSession: $('new-session'),
  sessions: $('sessions'),
  transcript: $('transcript'),
  conversation: $('conversation'),
  jumpLatest: $('jump-latest'),
  pending: $('pending'),
  statusLine: $('status-line'),
  composer: /** @type {HTMLFormElement} */ ($('composer')),
  message: /** @type {HTMLTextAreaElement} */ ($('message')),
  hint: $('composer-hint'),
  attach: $('attach-image'),
  imageFiles: $('image-files'),
  imageDrafts: $('image-drafts'),
  attachmentNote: $('attachment-note'),
  stop: /** @type {HTMLButtonElement} */ ($('stop')),
  send: /** @type {HTMLButtonElement} */ ($('send')),
  goal: $('goal'),
  todoCount: $('todo-count'),
  todos: $('todos'),
  usageDetail: $('usage-detail'),
  exportRow: $('export-row'),
  plan: $('plan'),
  planSection: $('plan-section'),
  planSummary: $('plan-summary'),
  files: $('files'),
  shell: /** @type {HTMLElement} */ (document.querySelector('.shell')),
  review: $('review'),
  mission: $('mission'),
  goalEditor: /** @type {HTMLFormElement} */ ($('goal-editor')),
  goalObjective: /** @type {HTMLTextAreaElement} */ ($('goal-objective')),
  goalCancel: $('goal-cancel'),
  goalError: $('goal-error'),
  connect: /** @type {HTMLDialogElement} */ ($('connect')),
  confirm: /** @type {HTMLDialogElement} */ ($('confirm')),
  connectForm: /** @type {HTMLFormElement} */ ($('connect-form')),
  token: /** @type {HTMLInputElement} */ ($('token')),
  connectError: $('connect-error'),
};

const state = {
  /** @type {Api|null} */ api: null,
  /** Newest first: `GET /sessions` entries. @type {any[]} */ sessions: [],
  showOlder: false,
  /** @type {ReturnType<typeof emptySession>|null} */ session: null,
  readOnly: false,
  /** Drafts stay with their session and never enter browser storage. */
  drafts: new Map(),
  sending: new Set(),
  imageErrors: new Map(),
  retries: new Map(),
  retryButton: null,
  followTail: true,
  updates: new ConversationUpdates(),
  resetTranscript: false,
  toolDisclosures: null,
  /** Why the open session is read-only: the server's 409 code, or null. */
  waitCode: null,
  movingToWorktree: false,
  /** Opened from storage without a runtime; loaded on first use. */
  dormant: false,
  /** Bumped by every `select`, so a superseded one stops at its next await. */
  selectGeneration: 0,
  /** @type {AbortController|null} */ stream: null,
  /** @type {Map<string, {node: Element, version: number}>} */ cache: new Map(),
  /** Prompt ids drawn last; null forces a redraw. @type {string|null} */ pendingKey: null,
  sessionsKey: '',
  /** Bumped whenever `sessions` is replaced, so renders can key on it. */
  sessionsVersion: 0,
  contextKey: '',
  queuePreviewKey: '',
  scheduled: false,
  hintLocked: false,
  reviewing: false,
  /** The plan canvas is open (SPEC §5.4). */
  planning: false,
  settings: false,
  library: false,
  libraryOpenGeneration: 0,
  savedPlans: [],
  savedPlansError: '',
  savedPlansGeneration: 0,
  about: null,
  aboutLoading: false,
  aboutError: '',
  /** @type {ReturnType<typeof setInterval>|undefined} */ goalTimer: undefined,
  /** Set once the interrupt is accepted, cleared when the run ends. */
  stopping: false,
  /** 'live' | 'reconnecting' | 'updated' (SPEC §4.6). */
  link: 'live',
  loadingEarlier: false,
  /** @type {ReturnType<typeof setTimeout>|undefined} */ linkTimer: undefined,
  /** Last `GET /autonomy` answer. @type {any} */ autonomy: null,
  /** The selected session's independent approval policy. @type {any} */ sessionAutonomy: null,
  changingAutonomy: false,
  /** How many agents the server runs at once (from the session list). */ agentLimit: 1,
  /** `GET /models`: what may be picked. @type {import('./models.js').Models|null} */ models: null,
  modelKey: '',
  switchingModel: false,
  /** The address bar follows the view only once the opening route was applied. */
  routeReady: false,
  /** The open session as last checked for alerts. @type {any} */ alertSeen: null,
  /** Whether the session list has loaded once (the first load alerts nothing). */
  listLoaded: false,
  /** When `g` was pressed, for the `g m` chord. */
  leader: 0,
  /** Agents waiting for the execution slot, oldest first. */
  queue: [],
  inbox: new InboxState(),
  inboxStep: null,
  attentionKey: '',
  sessionsGeneration: 0,
};

const imageDrafts = new ImageDrafts(schedule);
const theme = new ThemeController(schedule);
const transcriptImages = new TranscriptImages(() => state.api, dom.conversation);
const panels = new ResponsivePanels({
  dialog: $('side-drawer'), title: $('drawer-title'), host: $('drawer-body'), close: $('drawer-close'),
  panels: { sessions: $('session-panel'), context: $('context-panel') },
  buttons: { sessions: $('sessions-open'), context: $('context-open') }, filter: dom.filter,
});

const rewind = new RewindDialog($('rewind'), {
  api: () => state.api,
  loadSession: async (id) => {
    if (state.session?.id !== id) throw new ApiError(409, 'checkpoint_changed');
    if (!(await ensureLive())) throw new ApiError(409, state.waitCode ?? 'resume_required');
  },
  changed: schedule,
  restored: (id, mode, active) => {
    refreshSessions().catch(() => {});
    if (state.session?.id !== id) return;
    state.followTail = true;
    if (active) focusConsole(() => dom.message.focus({ preventScroll: true }));
    flashHint(mode === 'conversation' ? 'Rewound conversation' : mode === 'code' ? 'Restored files' : 'Rewound files and conversation');
    schedule();
  },
});

function openRewind() {
  const s = state.session;
  if (!s) return;
  panels.close();
  rewind.open(s.id, sessionTitle(state.sessions.find(row => row.id === s.id) ?? { id: s.id }));
}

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
  const count = pendingCount(state.sessions, live);
  document.title = count ? `(${count}) bonsai` : 'bonsai';
  dom.needsYou.hidden = !count;
  dom.needsYou.firstElementChild.textContent = String(count);
}

function render() {
  const s = state.session;
  rewind.sync(state.settings || state.library ? null : s?.id);
  const rewindBlocked = rewind.flow.blocked(s?.id);
  dom.rewindOpen.hidden = !s;
  dom.rewindOpen.textContent = rewindBlocked ? 'Check rewind…' : 'Rewind…';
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
  panels.sync({ sessionId: s?.id ?? null,
    surface: !state.api ? 'connect' : state.library ? 'plans' : state.settings ? 'settings'
      : home ? 'home' : state.reviewing ? 'review' : state.planning ? 'plan' : 'console' });
  dom.library.hidden = !state.library;
  dom.settings.hidden = !state.settings;
  dom.settingsOpen.hidden = !state.api;
  if (state.settings) dom.settingsOpen.setAttribute('aria-current', 'page');
  else dom.settingsOpen.removeAttribute('aria-current');
  if (state.settings) settingsView.render({ about: state.about, loading: state.aboutLoading, error: state.aboutError,
    notifications: { supported: notifier.supported, enabled: notifier.enabled, blocked: notifier.blocked, kinds: notifier.kinds }, density: loadDensity(), theme: theme.preference });
  dom.mission.hidden = !home;
  showSessionAutonomy();
  if (home) {
    mission.setLimit(state.agentLimit);
    mission.render(state.sessions, state.queue, state.autonomy?.level ?? null);
    inbox.render(inboxEntries(state.sessions, state.inbox.waiting, state.inbox.seen), state.inbox.status(state.sessions));
    if (state.inboxStep && document.activeElement === inbox.root && inbox.cardNodes.length) {
      const step = state.inboxStep;
      state.inboxStep = null;
      stepPending(step);
    }
  }
  dom.usage.textContent = state.settings || state.library ? '' : s
    ? `${formatTokens(s.usage.prompt_tokens + s.usage.completion_tokens)} tok · ${formatCost(s.usage.cost_micros)}`
    : home
      ? todayLine(todayUsage(state.sessions))
      : '';
  if (state.resetTranscript) {
    dom.transcript.replaceChildren();
    state.cache.clear();
    state.resetTranscript = false;
  }
  if (queued && !s.items.length) {
    const key = JSON.stringify([queued.queue_id, queued.text, queued.goal]);
    if (key !== state.queuePreviewKey) {
      state.queuePreviewKey = key;
      state.cache.clear();
      const preview = el('section', 'queue-preview');
      preview.append(el('h2','label',queued.goal ? 'Queued goal' : 'Queued request'), el('p','',queued.text));
      if (queued.text_truncated) preview.append(el('p','meta','Preview shortened. The server keeps the complete request.'));
      dom.transcript.replaceChildren(preview);
    }
  } else if (s) {
    state.queuePreviewKey = '';
    const earlier = s.offset > 0
      ? [{ key: 'earlier', kind: 'earlier', version: `${s.offset}:${state.loadingEarlier}`, count: s.offset, loading: state.loadingEarlier }]
      : [];
    renderTranscript(dom.transcript, earlier.length ? [...earlier, ...s.items] : s.items, state.cache,
      (id) => state.api.inspection(s.id, id), (node, images) => transcriptImages.mount(node, s.id, images));
    if (state.toolDisclosures) {
      const saved = state.toolDisclosures;
      state.toolDisclosures = null;
      if (saved.id === s.id && saved.runId === s.runId) restoreToolDisclosures(s.items, state.cache, saved.rows);
    }
  } else {
    state.queuePreviewKey = '';
    state.cache.clear();
    dom.transcript.replaceChildren(el('div', 'empty', 'Pick a session or start a new one.'));
  }
  const pending = s?.pending ?? [];
  renderRecovery(s);
  const unread = state.updates.observe(s?.items ?? [], pending, state.followTail);
  dom.jumpLatest.hidden = !s || state.followTail;
  dom.jumpLatest.textContent = unread ? `${unread} new · Jump to latest ↓` : 'Jump to latest ↓';
  dom.jumpLatest.setAttribute('aria-label', unread
    ? `Jump to latest, ${unread} new update${unread === 1 ? '' : 's'}` : 'Jump to latest');
  const pendingKey = pending.map((p) => p.request_id).join(',');
  if (pendingKey !== state.pendingKey) {
    state.pendingKey = pendingKey;
    renderPending(dom.pending, state.readOnly ? [] : pending, answer);
  }
  dom.statusLine.textContent = s?.status ?? '';
  const running = isRunning(s);
  dom.phoneSummary.textContent = !state.settings && !state.library && s ? phoneSummary(s) : '';
  dom.message.placeholder = mission.phone.matches
    ? running ? s?.goal?.state === 'active' ? 'Steer…' : 'Draft…' : 'Message…'
    : running && s?.goal?.state === 'active' ? 'Steer this run…' : 'Reply to bonsai…';
  if (!running) state.stopping = false;
  const offline = state.link === 'reconnecting';
  dom.linkBar.hidden = state.link === 'live';
  dom.linkBar.className = `link-bar ${state.link}`;
  dom.linkBar.textContent = state.link === 'reconnecting' ? 'Reconnecting…' : 'Updated from server';
  const wait = rewindBlocked ? { text: rewind.flow.notice(s.id), canMove: false }
    : queued ? {text: `${queued.state === 'held' ? holdReason(queued.reason) : 'Queued on the server. It starts when a slot is free.'} Manage this start from Mission control.`, canMove:false}
    : s && state.readOnly ? waitNotice(state.waitCode) : null;
  dom.waitBar.hidden = !wait;
  dom.rewindCheck.hidden = !rewindBlocked;
  if (wait) {
    dom.waitText.textContent = wait.text;
    dom.continueWorktree.hidden = !wait.canMove;
    dom.continueWorktree.disabled = state.movingToWorktree;
    dom.continueWorktree.textContent = state.movingToWorktree ? 'Moving…' : 'Continue in a worktree';
  }
  dom.pending.inert = offline;
  dom.stop.hidden = !running || state.readOnly;
  dom.stop.disabled = state.stopping || offline;
  dom.stop.textContent = state.stopping ? 'Stopping…' : 'Stop';
  transcriptImages.sweep();
  const images = imageDrafts.list(s?.id);
  const imagePolicy = attachmentPolicy(images, s?.supportsImages);
  renderImageDrafts(dom.imageDrafts, images, key => {
    imageDrafts.remove(s.id, [key]); state.imageErrors.delete(s.id);
  });
  const imageNote = state.imageErrors.get(s?.id) || imagePolicy;
  dom.attachmentNote.hidden = !imageNote;
  if (dom.attachmentNote.textContent !== imageNote) dom.attachmentNote.textContent = imageNote || '';
  dom.attach.disabled = !s || state.readOnly;
  dom.send.disabled = !canSendMessage({ selected: !!s, text: dom.message.value,
    images: images.length, imagesReady: !imagePolicy,
    running, goalActive: s?.goal?.state === 'active', readOnly: state.readOnly || rewindBlocked,
    offline, sending: state.sending.has(s?.id), stopping: state.stopping });
  dom.send.textContent = state.sending.has(s?.id) ? 'Sending…' : 'Send';
  dom.message.disabled = !s || state.readOnly;
  resizeMessageInput(dom.message);
  if (!state.hintLocked) {
    dom.hint.textContent = !running || state.stopping
      ? ''
      : s.goal && s.goal.state === 'active'
        ? pendingFollowups(s) ? `Running — ${pendingFollowups(s)} follow-up${pendingFollowups(s) === 1 ? '' : 's'} queued` : 'Running — messages queue for the goal run'
        : mission.phone.matches ? 'Stop or wait to send a reply' : 'Working — draft a reply, or stop the run to send it';
  }
  updateAttention();
  renderNotifyToggle();
  renderModelPicker(s, summary, running);
  // Rebuild the side panels only when what they show changed, so streaming
  // does not churn their DOM (and screen readers) on every frame.
  const contextKey = s
    ? JSON.stringify([s.id, s.state, s.goal, s.goalElapsedMs, s.todos, s.usage, [...s.files], !!summary?.worktree])
    : '';
  if (contextKey !== state.contextKey) {
    state.contextKey = contextKey;
    renderContext(dom, s, { goal: goalAction, editGoal, startWorking, review: openReview }, { worktree: !!summary?.worktree });
  }
  syncGoalTimer(s);
  // Prompt cards and the status line shrink the transcript too: re-pin
  // after every layout change, not only when items were added.
  if (s && state.followTail && dom.conversation.clientHeight) {
    dom.conversation.scrollTop = dom.conversation.scrollHeight;
  }
  dom.review.hidden = !(state.reviewing && s && !state.settings && !state.library);
  dom.plan.hidden = !(state.planning && s && !state.settings && !state.library);
  renderPlanLink(s);
  syncUrl();
  if (state.reviewing && s && !state.settings && !state.library) review.render(s, sessionTitle(summary ?? { id: s.id }), summary, { locked: rewindBlocked });
  if (state.planning && s && !state.settings && !state.library) {
    planView.render(s, sessionTitle(summary ?? { id: s.id }), { mode: s.mode, running, readOnly: state.readOnly || rewindBlocked, drafting: s.drafting, savedPlans: state.savedPlans, libraryError: state.savedPlansError });
  }
}

/** The console's Plan section: shown once the session has a plan or plans. */
function renderPlanLink(s) {
  const show = !!s && (s.mode === 'planning' || !planIsEmpty(s.plan));
  const key = show ? JSON.stringify([s.id, s.mode, s.plan?.title, s.plan?.revision]) : '';
  if (key === state.planLinkKey) return;
  state.planLinkKey = key;
  dom.planSection.hidden = !show;
  if (!show) return;
  const tasks = (s.plan?.phases ?? []).reduce((n, p) => n + p.tasks.length, 0) || (s.plan?.tasks?.length ?? 0);
  const line = el('div', 'meta', planIsEmpty(s.plan)
    ? 'The plan agent has not written anything yet.'
    : `${s.plan.title?.trim() || 'Untitled plan'}${tasks ? ` · ${tasks} task${tasks === 1 ? '' : 's'}` : ''}`);
  const open = el('button', 'link-button', 'Open plan');
  open.type = 'button';
  open.addEventListener('click', openPlan);
  dom.planSummary.replaceChildren(line, open);
}

/** "today: 3 agents · $1.20" for Mission control's top bar. */
function todayLine(today) {
  if (!today.agents) return '';
  const cost = today.cost_micros == null ? 'cost unknown' : formatCost(today.cost_micros);
  const partial = today.cost_micros != null && today.unpriced ? ` + ${today.unpriced} unpriced` : '';
  return `today: ${today.agents} agent${today.agents === 1 ? '' : 's'} · ${cost}${partial}`;
}

const review = new ReviewView(dom.review, {
  send: async (text) => {
    const s = state.session;
    if (!s || state.readOnly || rewind.flow.blocked(s.id)) throw new Error('read_only');
    await state.api.message(s.id, text);
  },
  // A fresh agent on the same model; it starts now or waits its turn on
  // Mission control like any other new agent.
  handoff: async (comments) => {
    const s = state.session;
    if (!s) return false;
    const summary = state.sessions.find((x) => x.id === s.id);
    const title = sessionTitle(summary ?? { id: s.id });
    const selection = sessionSelection(summary);
    await spawn(composeMessage(comments, { id: s.id, title }), false, selection);
    if (state.session?.id === s.id) flashHint('Queued on Mission control');
    return true;
  },
  preview: (id) => state.api.worktree(id),
  land: (id, action) => landWorktree(id, action),
  close: () => closeReview(),
  rewind: openRewind,
  rerender: () => schedule(),
});

let reviewOrigin = null;
function openReview(path, origin = null) {
  if (!state.session) return;
  reviewOrigin = { node: origin ?? document.activeElement, sessionId: state.session.id };
  review.open(state.session.id, path);
  state.reviewing = true;
  state.planning = false;
  schedule();
}

const planView = new PlanView(dom.plan, {
  comment: async (id, comment) => {
    if (state.session?.id !== id) throw new Error('selection_changed');
    if (!(await ensureLive()) || state.session?.id !== id) throw new Error('selection_changed');
    await state.api.commentPlan(id, comment);
    if (state.session?.id === id) state.session.mode = 'planning';
    schedule();
  },
  save: saveCurrentPlan,
  library: openPlans,
  start: (phase, id) => startPlan(phase, id),
  send: (text, id) => sendPlanner(text, id),
  toggle: async (request, id) => {
    if (state.session?.id !== id) throw new Error('selection_changed');
    if (!(await ensureLive()) || state.session?.id !== id) throw new Error('selection_changed');
    const s = state.session;
    if (s) await state.api.setPlanTask(s.id, request);
  },
  close: () => closePlan(),
  rerender: () => schedule(),
  exportPlan: () => {
    const s = state.session;
    if (!s || planIsEmpty(s.plan)) return;
    download(new Blob([planToMarkdown(s.plan)], { type: 'text/markdown' }), `bonsai-plan-${s.id}.md`);
  },
});

function openPlan() {
  if (!state.session) return;
  state.planning = true;
  state.reviewing = false;
  refreshSavedPlans();
  schedule();
}

function closePlan() {
  state.planning = false;
  schedule();
  dom.message.focus();
}

/**
 * Switch the open session between the coding and plan agents.
 * @param {'coding'|'planning'} mode
 */
async function setMode(mode, id = state.session?.id) {
  if (state.session?.id !== id) throw new Error('selection_changed');
  if (!(await ensureLive())) throw new Error('read_only');
  if (state.session?.id !== id) throw new Error('selection_changed');
  const s = state.session;
  if (!s) return;
  if (s.mode !== mode) {
    await state.api.setMode(s.id, mode);
    if (state.session?.id === id) state.session.mode = mode;
  }
  schedule();
}

/** The canvas composer talks to the plan agent, switching to it first. */
async function sendPlanner(text, id = state.session?.id) {
  await setMode('planning', id);
  if (state.session?.id !== id) throw new Error('selection_changed');
  const s = state.session;
  if (!s) throw new Error('no_session');
  await state.api.message(s.id, text);
}

/**
 * "Start coding →": the server hands the plan to the coding agent and runs
 * it; the console then shows the run.
 * @param {number|null} phase
 */
async function startPlan(phase, id = state.session?.id) {
  if (state.session?.id !== id) throw new Error('selection_changed');
  if (!(await ensureLive())) throw new Error('read_only');
  if (state.session?.id !== id) throw new Error('selection_changed');
  const s = state.session;
  if (!s) return;
  const generation = state.selectGeneration;
  await state.api.startPlan(s.id, phase);
  if (state.selectGeneration === generation && state.session?.id === id) {
    state.session.mode = 'coding';
    closePlan();
  }
}

/** Save a blob through the browser's download. */
function download(blob, name) {
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function closeReview() {
  state.reviewing = false;
  schedule();
  const origin = reviewOrigin;
  reviewOrigin = null;
  requestAnimationFrame(() => {
    if (state.reviewing || state.session?.id !== origin?.sessionId) return;
    (origin.node?.isConnected ? origin.node : dom.message).focus({ preventScroll: true });
  });
}

/** Polls the goal clock while a goal run is live; events only mark state changes. */
function syncGoalTimer(s) {
  const want = !!s && s.goal?.state === 'active' && isRunning(s) && !state.readOnly;
  if (want && !state.goalTimer) {
    const id = s.id;
    state.goalTimer = setInterval(async () => {
      if (document.hidden || state.session?.id !== id) return;
      try {
        const current = await state.api.goalStatus(id);
        if (state.session?.id === id) {
          state.session.goalElapsedMs = current.elapsed_ms ?? null;
          schedule();
        }
      } catch {
        // The next tick retries; the clock is informational.
      }
    }, 5000);
  } else if (!want && state.goalTimer) {
    clearInterval(state.goalTimer);
    state.goalTimer = undefined;
  }
}

function focusConsole(action) {
  if (!state.session || state.settings || state.library) return;
  const id = state.session.id;
  state.reviewing = false;
  state.planning = false;
  schedule();
  requestAnimationFrame(() => {
    if (state.session?.id === id && !state.settings && !state.library && !state.reviewing && !state.planning) action();
  });
}

function editGoal() {
  focusConsole(() => {
    dom.goalEditor.hidden = false;
    dom.goalError.textContent = '';
    dom.goalObjective.value = state.session?.goal?.objective ?? '';
    panels.open('context');
    dom.goalObjective.focus();
  });
}

function finishGoalEditing() {
  const ownedFocus = dom.goalEditor.contains(document.activeElement);
  dom.goalEditor.hidden = true;
  if (!ownedFocus) return;
  if (panels.isOpen) panels.focus();
  else dom.goal.querySelector('button')?.focus({ preventScroll: true });
}

async function saveGoal() {
  const s = state.session;
  const objective = dom.goalObjective.value.trim();
  if (!s || !objective) return;
  dom.goalError.textContent = '';
  try {
    if (!(await ensureLive())) return;
    await state.api.goal(s.id, 'set', objective);
    if (state.session?.id === s.id) finishGoalEditing();
  } catch (e) {
    dom.goalError.textContent = `Goal not set: ${e.code ?? e.message}`;
  }
}

async function startWorking() {
  const s = state.session;
  if (!s?.goal || state.readOnly) return;
  try {
    if (!(await ensureLive())) return;
    await state.api.message(s.id, 'Start working on the current goal.');
  } catch (e) {
    flashHint(e.code === 'message_conflict' ? 'Agent is busy — stop it or wait' : `Not started: ${e.code ?? e.message}`);
  }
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
  all.sort((a, b) => (b.updated_at_ms ?? 0) - (a.updated_at_ms ?? 0) || b.id - a.id);
  notifier.fire(listAlerts(state.listLoaded ? state.sessions : null, all, liveSession()?.id));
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
    ensureLive().catch(() => {});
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

/**
 * Opens a session.
 *
 * A session the server has loaded (running, waiting on you, or just used)
 * is resumed and streamed. An idle session that is not loaded opens from its
 * stored transcript instead, without a runtime: loading one costs a runtime
 * build and can unload whichever session holds the checkout, which made
 * browsing sessions slow and knocked other views into reconnecting. It is
 * loaded the moment it is needed (`ensureLive`): a message, a goal change.
 *
 * Every await re-checks that this is still the selection, so clicking
 * through sessions quickly never leaves a stale stream behind.
 * @param {number} id
 * @param {{live?: boolean}} [options] live: load it now (new agents, reattach)
 */
async function select(id, { live = false } = {}) {
  switchDraft(id);
  state.settings = false;
  state.library = false;
  state.libraryOpenGeneration += 1;
  const generation = ++state.selectGeneration;
  state.stream?.abort();
  state.stream = null;
  state.session = emptySession(id);
  state.followTail = true;
  state.updates.reset();
  state.resetTranscript = false;
  state.sessionAutonomy = null;
  refreshAutonomy();
  state.readOnly = false;
  state.waitCode = null;
  state.dormant = false;
  state.reviewing = false;
  state.planning = false;
  dom.goalEditor.hidden = true;
  state.pendingKey = null;
  state.cache.clear();
  state.queuePreviewKey = '';
  dom.transcript.replaceChildren();
  schedule();
  const summary = state.sessions.find((x) => x.id === id);
  const queued = state.queue.some(entry => entry.id === id);
  const needsRuntime = !queued && (live || !summary || summary.loaded || summary.working || summary.pending_interactions > 0);
  if (!needsRuntime) {
    const tail = await state.api.sessionTail(id);
    if (generation !== state.selectGeneration) return;
    state.session = applySnapshot(state.session, tail);
    state.dormant = true;
    if (queued) { state.readOnly = true; state.waitCode = 'start_queued'; }
    schedule();
    return;
  }
  await attach(id, generation);
}

/** True while `generation` is still the open selection. */
function current(generation) {
  return generation === state.selectGeneration;
}

/** Resumes `id` and streams it; read-only when the server has no room. */
async function attach(id, generation) {
  try {
    await state.api.resume(id);
  } catch (e) {
    if (!current(generation)) return;
    if (!(e instanceof ApiError) || e.status !== 409) throw e;
    const tail = await state.api.sessionTail(id);
    if (!current(generation)) return;
    state.readOnly = true;
    state.waitCode = e.code;
    state.dormant = false;
    state.session = applySnapshot(state.session ?? emptySession(id), tail);
    schedule();
    return;
  }
  if (!current(generation)) return;
  state.readOnly = false;
  state.waitCode = null;
  state.dormant = false;
  stream(id);
}

/**
 * Moves the open session, which waits for the busy checkout, into its own
 * worktree: a snapshot of the checkout as it is now. Only on the user's
 * click; a session is never moved silently (BACKLOG #1).
 */
async function continueInWorktree() {
  const s = state.session;
  if (!s || state.waitCode !== 'slot_busy' || state.movingToWorktree) return;
  const generation = state.selectGeneration;
  state.movingToWorktree = true;
  schedule();
  try {
    await state.api.resume(s.id, { isolation: 'worktree' });
    if (!current(generation)) return;
    state.readOnly = false;
    state.waitCode = null;
    state.dormant = false;
    setConn('');
    stream(s.id);
    await refreshSessions();
    dom.message.focus();
  } catch (e) {
    if (!current(generation)) return;
    const why = {
      worktree_unavailable: 'this workspace cannot make a worktree (not a trusted Git repository?)',
      agents_busy: 'every agent slot is working',
    };
    setConn(`Not moved — ${why[e.code] ?? e.code ?? e.message}`);
  } finally {
    state.movingToWorktree = false;
    schedule();
  }
}

/**
 * Loads the open session if it was opened from storage. Returns false when
 * it could not be loaded (the server has no room: it is then read-only).
 */
async function ensureLive() {
  const s = state.session;
  if (rewind.flow.blocked(s?.id)) return false;
  if (s && state.queue.some(entry => entry.id === s.id)) return false;
  if (!s || !state.dormant) return !!s && !state.readOnly;
  await attach(s.id, state.selectGeneration);
  return state.session?.id === s.id && !state.dormant && !state.readOnly;
}

/** Pages the next 100 older transcript entries in, keeping the reader's place. */
async function loadEarlier() {
  const s = state.session;
  if (!s || s.offset <= 0 || state.loadingEarlier) return;
  state.loadingEarlier = true;
  schedule();
  try {
    const limit = Math.min(100, s.offset);
    const start = s.offset - limit;
    const page = await state.api.session(s.id, start, limit);
    if (state.session !== s) return;
    const height = dom.conversation.scrollHeight;
    const top = dom.conversation.scrollTop;
    state.followTail = false;
    const known = new Set(s.items.map((item) => item.key));
    prependTranscript(s, page.transcript ?? [], start);
    state.updates.remember(s.items.filter((item) => !known.has(item.key)));
    state.loadingEarlier = false;
    render();
    dom.conversation.scrollTop = top + (dom.conversation.scrollHeight - height);
  } catch (e) {
    setConn(`Could not load earlier messages: ${e.code ?? e.message}`);
  } finally {
    state.loadingEarlier = false;
    schedule();
  }
}

async function stream(id) {
  const controller = new AbortController();
  state.stream = controller;
  let lastEventId = null;
  let delay = 500;
  let snapshots = 0;
  while (!controller.signal.aborted) {
    try {
      const body = await state.api.events(id, { lastEventId, signal: controller.signal });
      setConn('');
      if (state.link === 'reconnecting') setLink('live');
      delay = 500;
      for await (const message of readEvents(body)) {
        if (controller.signal.aborted || state.session?.id !== id) return;
        if (message.id) lastEventId = message.id;
        const data = JSON.parse(message.data);
        if (message.event === 'snapshot') {
          const scroll = dom.conversation.scrollTop;
          const previous = state.session;
          state.toolDisclosures = previous ? {id:previous.id,runId:previous.runId,
            rows:captureToolDisclosures(previous.items,state.cache)} : null;
          state.session = applySnapshot(state.session ?? emptySession(id), data);
          state.updates.reset(state.session.items, state.session.pending);
          state.resetTranscript = true;
          state.pendingKey = null;
          // A second snapshot on one stream is a resync: say so briefly and
          // keep the reader where they were.
          if (snapshots++ > 0) {
            setLink('updated');
            const snapshot = state.session;
            requestAnimationFrame(() => {
              // A deferred resync must not move a different session, or pull
              // a reader who was following back to the snapshot's old height.
              if (state.session !== snapshot || !dom.conversation.clientHeight) return;
              dom.conversation.scrollTop = state.followTail ? dom.conversation.scrollHeight : scroll;
            });
          }
        } else if (message.event === 'event') {
          applyEvent(state.session, data);
          if (data.kind === 'lifecycle' || data.kind === 'completion') refreshSessions().catch(() => {});
        } else if (message.event === 'reset') {
          // The cursor cannot continue: reconnect without it for a fresh snapshot.
          lastEventId = null;
          if (data.resync_required) break;
        }
        schedule();
      }
    } catch (e) {
      if (controller.signal.aborted) return;
      if (e instanceof ApiError && (e.status === 401 || e.status === 403)) {
        setConn('Token rejected or expired — reload to reconnect');
        return;
      }
      if (e instanceof ApiError && e.code === 'resume_required') {
        try {
          await state.api.resume(id);
        } catch {
          // The next attempt reports the failure.
        }
      }
    }
    if (controller.signal.aborted) return;
    setLink('reconnecting');
    await new Promise((resolve) => setTimeout(resolve, delay));
    delay = Math.min(delay * 2, 5000);
  }
}

function setConn(text) {
  dom.conn.textContent = text;
}

/** @param {'live'|'reconnecting'|'updated'} link */
function setLink(link) {
  clearTimeout(state.linkTimer);
  state.link = link;
  if (link === 'updated') {
    state.linkTimer = setTimeout(() => setLink('live'), 2000);
  }
  schedule();
}

async function answer(request, value) {
  const s = state.session;
  if (!s?.runId) throw new Error('no_active_run');
  await state.api.answer(s.id, request.request_id, s.runId, value);
  if (state.session === s) {
    recordAnswer(s, request.request_id, answeredLine(request, value));
    schedule();
  }
}

async function stop() {
  const s = state.session;
  if (!s || !isRunning(s) || state.stopping || state.readOnly) return;
  state.stopping = true;
  schedule();
  try {
    await state.api.interrupt(s.id);
  } catch (e) {
    state.stopping = false;
    flashHint(`Stop failed: ${e.code ?? e.message}`);
  }
}

/** Shows a composer message that the render loop leaves alone for a while. */
/** A passing confirmation: in the composer when a session is open, else in the top bar. */
function notice(text) {
  if (state.session) {
    flashHint(text);
    return;
  }
  setConn(text);
  setTimeout(() => {
    if (dom.conn.textContent === text) setConn('');
  }, 6000);
}
function flashHint(text) {
  state.hintLocked = true;
  dom.hint.textContent = text;
  setTimeout(() => {
    state.hintLocked = false;
    schedule();
  }, 4000);
}

async function goalAction(action) {
  if (!state.session) return;
  try {
    if (!(await ensureLive())) return;
    await state.api.goal(state.session.id, action);
  } catch (e) {
    setConn(`Goal ${action} failed: ${e.code ?? e.message}`);
  }
}

async function send() {
  const s = state.session;
  const draft = dom.message.value;
  const text = draft.trim();
  const images = [...imageDrafts.list(s?.id)];
  if (!canSendMessage({ selected: !!s, text, images: images.length,
    imagesReady: !attachmentPolicy(images, s?.supportsImages), running: isRunning(s),
    goalActive: s?.goal?.state === 'active', readOnly: state.readOnly || rewind.flow.blocked(s?.id),
    offline: state.link === 'reconnecting', sending: state.sending.has(s?.id), stopping: state.stopping })) return;
  state.drafts.set(s.id, draft);
  state.sending.add(s.id);
  dom.send.disabled = true;
  schedule();
  try {
    if (!(await ensureLive())) return;
    const receipt = await state.api.message(s.id, text, null, images);
    if (receipt?.state === 'interrupted') {
      if (state.session?.id === s.id) flashHint('Not delivered — the run ended. Your draft is kept.');
      return;
    }
    imageDrafts.remove(s.id, images.map(image => image.key));
    state.imageErrors.delete(s.id);
    if (state.drafts.get(s.id) === draft) state.drafts.delete(s.id);
    if (state.session?.id === s.id && dom.message.value === draft) {
      dom.message.value = '';
      resizeMessageInput(dom.message);
      state.followTail = true;
    }
  } catch (e) {
    if (state.session?.id === s.id) {
      flashHint(e.code === 'message_conflict' ? 'Agent is busy — stop it or wait' : `Not sent: ${["invalid_images", "image_model_unsupported", "image_queue_full"].includes(e.code) ? e.detail ?? e.code : e.code ?? e.message}`);
    } else {
      setConn(`Message to session ${s.id} not sent: ${e.code ?? e.message}`);
    }
  } finally {
    state.sending.delete(s.id);
    schedule();
  }
}

function retryPolicy(s, target) {
  const attempt = state.retries.get(s?.id);
  return { target, running: isRunning(s), pending: s?.pending.length ?? 0,
    readOnly: state.readOnly || rewind.flow.blocked(s?.id), offline: state.link === 'reconnecting',
    sending: state.sending.has(s?.id), stopping: state.stopping,
    accepted: attempt?.token === target?.token && attempt.accepted };
}

/** Recovery lives on the latest error; historical errors have no actions. */
function renderRecovery(s) {
  const target = retryTarget(s);
  const card = target && state.cache.get(target.key)?.node;
  const button = card?.querySelector('.retry-run');
  if (state.retryButton && state.retryButton !== button) {
    state.retryButton.hidden = true;
    state.retryButton.closest('.run-error')?.querySelector('.retry-note')?.setAttribute('hidden', '');
  }
  state.retryButton = button ?? null;
  if (!button) return;
  const saved = state.retries.get(s.id);
  const attempt = saved?.token === target.token ? saved : null;
  button.hidden = false;
  button.disabled = !canRetryRun(retryPolicy(s, target));
  const label = attempt?.accepted ? 'Retry requested' : state.sending.has(s.id) ? 'Retrying…' : 'Retry';
  if (button.textContent !== label) button.textContent = label;
  const note = card.querySelector('.retry-note');
  note.hidden = false;
  const message = attempt?.message || (state.readOnly ? 'This session is read-only.' : 'Completed work is kept.');
  if (note.textContent !== message) note.textContent = message;
}

async function retryFailedRun() {
  const s = state.session;
  const target = retryTarget(s);
  if (!canRetryRun(retryPolicy(s, target))) return;
  const saved = state.retries.get(s.id);
  const attempt = saved?.token === target.token ? saved : { token: target.token, request: requestId(), accepted: false, message: '' };
  state.retries.set(s.id, attempt);
  state.sending.add(s.id);
  attempt.message = '';
  schedule();
  try {
    if (!(await ensureLive())) return;
    const current = retryTarget(state.session);
    if (state.session?.id !== s.id || current?.token !== target.token
      || !canRetryRun({ ...retryPolicy(state.session, current), sending: false })) {
      attempt.message = 'The session changed. Check its latest state before retrying.';
      return;
    }
    const receipt = await state.api.retry(s.id, RETRY_MESSAGE, attempt.request, current.runId);
    attempt.accepted = true;
    attempt.message = receipt.state === 'interrupted' ? 'The retry was interrupted. Check the latest session state.' : 'Retry requested. Completed work is kept.';
    if (state.session?.id === s.id) {
      state.followTail = true;
      dom.message.focus({ preventScroll: true });
    }
  } catch (e) {
    attempt.message = e.code === 'message_conflict'
      ? 'The session changed or is busy. Check its latest state before retrying.'
      : `Retry not confirmed: ${e.code ?? e.message}. Try again to check the same request.`;
  } finally {
    state.sending.delete(s.id);
    schedule();
  }
}

/** Keep an unsent message attached to the session where it was written. */
function switchDraft(id) {
  if (state.session) state.drafts.set(state.session.id, dom.message.value);
  dom.message.value = state.drafts.get(id) ?? '';
  state.hintLocked = false;
  resizeMessageInput(dom.message);
}

// ------------------------------------------------------------ models

async function refreshModels() {
  try {
    state.models = await state.api.models();
  } catch {
    state.models = null;
  }
  mission.setModels(state.models);
  state.modelKey = '';
  schedule();
}

/** The open session's model; switching needs it idle and owned here. */
function renderModelPicker(s, summary, running) {
  const show = !!s && !!state.models && !!summary?.model;
  const locked = !show || running || state.readOnly || rewind.flow.blocked(s?.id) || state.stopping || state.switchingModel || state.link !== 'live';
  const key = JSON.stringify([show, locked, s?.id, summary?.provider_id, summary?.model, summary?.model_choice, !!state.models]);
  if (key === state.modelKey) return;
  state.modelKey = key;
  dom.modelWrap.hidden = !show;
  if (!show) return;
  fillModelSelect(dom.model, state.models, sessionSelection(summary));
  dom.model.disabled = locked;
  dom.model.title = `${summary.provider_id} · ${summary.model}`;
  dom.modelWrap.title = state.queue.some(entry => entry.id === s.id)
    ? 'Remove this start from the queue before changing its model'
    : state.readOnly
    ? 'Read-only here: the model is changed where the session runs'
    : running || state.stopping
      ? 'Switch after the run finishes'
      : `${summary.model} · switching reloads the session on the new model`;
}

async function switchModel(providerId, model) {
  const s = state.session;
  if (!s || state.readOnly || rewind.flow.blocked(s.id) || isRunning(s) || state.switchingModel) return;
  state.switchingModel = true;
  state.modelKey = '';
  schedule();
  const detached = detachStream(s.id);
  try {
    await state.api.setModel(s.id, providerId, model);
    await refreshSessions();
    // The session was reloaded: reattach to its new runtime.
    if (state.session?.id === s.id) await select(s.id, { live: true });
    flashHint(`Now on ${model}`);
  } catch (e) {
    if (detached && state.session?.id === s.id && !state.stream) stream(s.id);
    const why = { session_busy: 'Wait for the run to finish', slot_busy: 'Another agent is busy', unknown_model: 'That model is not offered here', model_switch_failed: 'Could not load that model; still on the old one' };
    flashHint(`Model not changed: ${why[e.code] ?? e.code ?? e.message}`);
  } finally {
    state.switchingModel = false;
    state.modelKey = '';
    schedule();
  }
}

// ------------------------------------------------------- notifications

const notifier = new Notifier({
  open: (id) => {
    if (state.session?.id !== id) {
      select(id).catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`));
      return;
    }
    state.settings = state.library = false;
    focusConsole(() => {
      const card = dom.pending.firstElementChild;
      if (card) focusPrompt(card);
      else dom.conversation.scrollTop = dom.conversation.scrollHeight;
    });
  },
  title: (id) => sessionTitle(state.sessions.find((x) => x.id === id) ?? { id }),
});

const settingsView = new SettingsView(dom.settings, {
  home: goHome,
  refresh: refreshSettings,
  changed: schedule,
  toggleNotifications: () => notifier.toggle(),
  setNotificationKind: (kind, enabled) => notifier.setKind(kind, enabled),
  setDensity: (value) => { document.documentElement.dataset.density = saveDensity(value); },
  setTextSize: (value) => { document.documentElement.dataset.textSize = saveTextSize(value); },
  setTheme: (value) => theme.set(value),
});

const libraryView = new PlanLibraryView(dom.library, {
  list: (offset) => state.api.savedPlans(offset),
  read: (id) => state.api.savedPlan(id),
  open: openSavedPlan,
  home: goHome,
  changed: schedule,
  export: (plan, id) => download(new Blob([planToMarkdown(plan)], { type: 'text/markdown' }), `bonsai-saved-plan-${id}.md`),
  selected: () => { state.libraryOpenGeneration += 1; schedule(); },
});

function openPlans(id = null) {
  if (!state.api) return;
  state.libraryOpenGeneration += 1;
  state.library = true;
  state.settings = false;
  dom.goalEditor.hidden = true;
  libraryView.open(id);
  schedule();
  requestAnimationFrame(() => libraryView.focus());
}

async function refreshSavedPlans() {
  if (!state.api) return;
  const generation = ++state.savedPlansGeneration;
  try {
    const page = await state.api.savedPlans(0, 5);
    if (generation !== state.savedPlansGeneration) return;
    state.savedPlans = page.plans;
    state.savedPlansError = '';
  } catch (e) {
    if (generation !== state.savedPlansGeneration) return;
    state.savedPlansError = e.code ?? 'connection_error';
  }
  schedule();
}

async function saveCurrentPlan(id, revision) {
  if (state.session?.id !== id || state.readOnly) throw new Error('selection_changed');
  if (!(await ensureLive()) || state.session?.id !== id) throw new Error('selection_changed');
  const saved = await state.api.savePlan(id, revision);
  refreshSavedPlans();
  return saved;
}

async function openSavedPlan(id) {
  const generation = ++state.libraryOpenGeneration;
  const opened = await state.api.openSavedPlan(id);
  if (generation !== state.libraryOpenGeneration) return;
  await refreshSessions();
  if (generation !== state.libraryOpenGeneration) return;
  await select(opened.session_id);
  if (state.session?.id === opened.session_id) openPlan();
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
  const now = { id: s.id, pending: s.pending, running: isRunning(s), outcome: s.outcome };
  notifier.fire(sessionAlerts(state.alertSeen, now));
  state.alertSeen = { id: now.id, pending: now.pending.map((p) => p.request_id), running: now.running };
}

function renderNotifyToggle() {
  dom.notify.hidden = !notifier.supported || !state.api;
  const on = notifier.enabled;
  dom.notify.setAttribute('aria-label', on ? 'Alerts on' : 'Alerts off');
  dom.notify.setAttribute('aria-pressed', String(on));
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
    savedPlan: state.library ? libraryView.selectedId : null,
  });
  if (path !== window.location.pathname) history.pushState(null, '', path);
}

/** Shows what an address names: on load, and on back/forward. */
async function applyRoute(route) {
  if (route.settings) { openSettings(); return; }
  if (route.library) { openPlans(route.savedPlan); return; }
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
  if (route.review && !state.reviewing) openReview(null);
  if (!route.review && state.reviewing) {
    state.reviewing = false;
    schedule();
  }
  if (route.plan && !state.planning) openPlan();
  if (!route.plan && state.planning) {
    state.planning = false;
    schedule();
  }
}

function goHome() {
  state.inboxStep = null;
  switchDraft(null);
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
    else notice('Nothing is waiting for you');
    return;
  }
  focusPrompt(cards[index]);
}

// ------------------------------------------------------------ palette

const MAC = /Mac|iPhone|iPad/.test(navigator.platform);
const palette = new Palette(
  /** @type {HTMLDialogElement} */ ($('palette')),
  /** @type {HTMLInputElement} */ ($('palette-input')),
  $('palette-list'),
);

// ------------------------------------------------------- mission control

const START_GOAL = 'Start working on the current goal.';

const mission = new MissionView(dom.mission, {
  spawn,
  open: (id) => select(id).catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`)),
  unqueue: (id) => queueAction(id, false),
  release: (id) => queueAction(id, true),
  land: (id, action) => landWorktree(id, action),
  // The worktree's diff and merge status before landing it.
  review: (id) =>
    select(id)
      .then(() => state.session?.id === id && openReview(null))
      .catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`)),
  rerender: () => schedule(),
  mac: MAC,
});

/**
 * Asks in the page, not a browser dialog: Cancel has focus, Esc cancels.
 * @param {string} title @param {string} text @param {string} ok label of the risky choice
 * @returns {Promise<boolean>}
 */
function confirmInPage(title, text, ok) {
  const dialog = dom.confirm;
  if (dialog.open) return Promise.resolve(false);
  $('confirm-title').textContent = title;
  $('confirm-text').textContent = text;
  $('confirm-ok').textContent = ok;
  dialog.returnValue = '';
  dialog.showModal();
  return new Promise((resolve) => {
    dialog.addEventListener('close', () => resolve(dialog.returnValue === 'ok'), { once: true });
  });
}

/** Merges, keeps or discards a finished worktree agent's changes. */
async function landWorktree(id, action) {
  const summary = state.sessions.find((x) => x.id === id);
  const name = sessionTitle(summary ?? { id });
  if (action === 'discard' && !(await confirmInPage('Discard worktree?', `The changes ${name} made in its worktree are deleted with it. This cannot be undone.`, 'Discard'))) return;
  const detached = detachStream(id);
  let landed = false;
  try {
    const result = await state.api.landWorktree(id, action);
    landed = true;
    setConn('');
    notice(result.message);
  } catch (e) {
    const why = {
      session_busy: 'it is still running',
      slot_busy: 'an agent is working in the checkout; merge when it is idle',
      no_worktree: 'it has no worktree',
    };
    setConn(`${name}: not ${action === 'keep' ? 'kept' : `${action}d`} — ${e.detail ?? why[e.code] ?? e.code ?? e.message}`);
  } finally {
    await refreshSessions();
    if (state.session?.id === id && !state.readOnly) {
      if (landed) {
        // Landing unloaded the session; reattach so the console stays live.
        await select(id, { live: true }).catch(() => {});
      } else if (detached && !state.stream) {
        // Nothing was unloaded: pick the same stream up again, in place.
        stream(id);
      }
    }
  }
}

/**
 * Ends the open session's stream on purpose before an action that unloads
 * it (landing, a model switch), so the server closing it is not mistaken
 * for a lost connection and "Reconnecting…" never shows (BACKLOG #9).
 * @returns {boolean} true when it was the open, idle session's stream
 */
function detachStream(id) {
  if (state.session?.id !== id || !state.stream || isRunning(state.session)) return false;
  state.stream.abort();
  state.stream = null;
  return true;
}

const inbox = new InboxView(mission.inboxRoot, {
  answer: answerFromInbox,
  open: (id) => select(id, { live: true }).catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`)),
  retry: () => { refreshSessions().catch(() => {}); },
});

/** "+", ⌘K → New agent, and g m: Mission control with the composer ready. */
function newAgent() {
  goHome();
  requestAnimationFrame(() => mission.focus());
}

/** Keep a created session across a lost queue response so retry cannot duplicate work. */
let pendingSpawn = null;
async function spawn(text, goal, selection, isolation = 'auto', mode = 'code', autonomy = 'ask') {
  if (autonomy === 'yolo' && !(await confirmInPage('Start this agent in yolo?', 'Yolo removes every guardrail for this agent: no prompts, no project confinement, no destructive-command floor.', 'Use yolo'))) return false;
  const key = JSON.stringify([text, goal, selection, isolation, mode, autonomy]);
  const waiting = agentsBusy(state.sessions, state.agentLimit) || state.queue.length > 0;
  if (pendingSpawn?.key !== key) pendingSpawn = {key, id: null};
  const pending = pendingSpawn;
  if (!pending.id) pending.id = (await state.api.createSession(selection, autonomy)).session_id;
  const id = pending.id;
  await state.api.queueStart(id, {text, goal, mode: mode === 'plan' ? 'planning' : 'coding', isolation, max_autonomy: autonomy});
  pendingSpawn = null;
  rememberBrief(id, text);
  await refreshSessions();
  if (!waiting) await select(id);
  if (!waiting && mode === 'plan' && state.session?.id === id) openPlan();
}

async function queueAction(id, release) {
  const entry = state.queue.find(entry => entry.id === id);
  if (!entry) return;
  const level = state.sessions.find(session => session.id === id)?.autonomy;
  if (release && level === 'yolo' && !(await confirmInPage('Start this agent in yolo?', 'Yolo removes every guardrail for this agent.', 'Use yolo'))) return;
  try {
    if (release) await state.api.releaseStart(id, entry.queue_id, level);
    else await state.api.cancelStart(id, entry.queue_id);
    await refreshSessions();
  } catch (e) {
    setConn(`Could not ${release ? 'start' : 'remove'} queued agent: ${e.code ?? e.message}`);
    refreshSessions().catch(() => {});
  }
}

async function newSession() {
  newAgent();
}

function openPalette() {
  if (!state.api) return;
  panels.close({ restoreFocus: false });
  const s = state.settings || state.library ? null : state.session;
  const commands = buildCommands(
    {
      session: s && {
        id: s.id,
        running: isRunning(s),
        readOnly: state.readOnly || rewind.flow.blocked(s.id),
        stopping: state.stopping,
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
      autonomy: s && !state.readOnly && !rewind.flow.blocked(s.id) && state.sessionAutonomy && {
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
      mac: MAC,
    },
    {
      stop,
      review: () => openReview(null),
      rewind: openRewind,
      newSession,
      focusMessage: () => focusConsole(() => dom.message.focus()),
      editGoal,
      goal: goalAction,
      autonomy: setAutonomyLevel,
      select: (id) => select(id).catch((e) => setConn(`Could not open session: ${e.code ?? e.message}`)),
      home: goHome,
      settings: openSettings,
      library: openPlans,
      savePlan: () => {
        if (!s) return;
        saveCurrentPlan(s.id, s.plan.revision).then((saved) => flashHint(`Saved “${saved.saved_plan.title}”.`))
          .catch((e) => setConn(e.code === 'plan_changed' ? 'The plan changed. Save its current revision again.' : `Not saved: ${e.code ?? e.message}`));
      },
      model: switchModel,
      land: (action) => state.session && landWorktree(state.session.id, action),
      continueInWorktree,
      exportSession,
      openPlan,
      setMode: (mode) => setMode(mode).catch((e) => setConn(`Could not switch: ${e.code ?? e.message}`)),
      startPlan: (phase) => startPlan(phase).catch((e) => setConn(`Could not start: ${e.code ?? e.message}`)),
    },
  );
  palette.open(commands);
}

/**
 * Download the open session's whole transcript.
 * @param {'markdown'|'json'} format
 */
async function exportSession(format) {
  const s = state.session;
  if (!state.api || !s) return;
  try {
    const { blob, name } = await state.api.exportSession(s.id, format);
    download(blob, name);
  } catch (e) {
    setConn(`Could not export: ${e.code ?? e.message}`);
  }
}

// -------------------------------------------------------------- bootstrap

const SESSIONS_POLL_MS = 15000;
const HOME_POLL_MS = 4000;

const MODE_LABELS = { ask: 'Ask', conservative: 'Conservative', balanced: 'Balanced', 'auto-accept': 'Auto-accept', yolo: 'Yolo' };

/** Shows the server's approval level; levels above the operator's saved
 * one are never offered (the server refuses them too). */
function renderAutonomy(info) {
  state.autonomy = info;
  mission.setAutonomy(info);
  showSessionAutonomy();
  schedule();
}

/** The header's knob always belongs to the selected agent. */
function showSessionAutonomy() {
  const info = state.sessionAutonomy;
  if (!info || state.session?.id !== info.session_id || state.settings || state.library) {
    dom.modeWrap.hidden = true;
    return;
  }
  const key = JSON.stringify(info);
  if (dom.modeWrap.dataset.policyKey !== key) {
    dom.modeWrap.dataset.policyKey = key;
    const options = info.levels.map((level) => {
      const option = document.createElement('option');
      option.value = level.id;
      option.textContent = MODE_LABELS[level.id] ?? level.id;
      option.title = level.summary;
      return option;
    });
    dom.mode.replaceChildren(...options);
    dom.mode.value = info.level;
    const current = info.levels.find((level) => level.id === info.level);
    dom.modeWrap.title = info.levels.length < 2
      ? 'Only Ask is allowed here. Raise the level in bonsai (/mode) to offer more.'
      : `${current?.summary ?? ''} · this agent only · up to ${MODE_LABELS[info.ceiling] ?? info.ceiling}, the level saved in bonsai`;
    dom.modeWrap.dataset.level = info.level;
  }
  dom.mode.disabled = info.levels.length < 2 || state.readOnly || rewind.flow.blocked(state.session?.id) || state.changingAutonomy;
  dom.modeWrap.hidden = false;
}

async function refreshAutonomy() {
  if (!state.api) return;
  const selected = state.session?.id;
  const generation = state.selectGeneration;
  try {
    renderAutonomy(await state.api.autonomy());
  } catch {
    // Unknown level: queued agents hold until it is known again.
    renderAutonomy(null);
  }
  if (selected == null) return;
  try {
    const info = await state.api.autonomy(selected);
    if (state.session?.id !== selected || generation !== state.selectGeneration) return;
    state.sessionAutonomy = info;
  } catch {
    if (state.session?.id !== selected || generation !== state.selectGeneration) return;
    state.sessionAutonomy = null;
  }
  showSessionAutonomy();
}

function changeAutonomy() {
  return setAutonomyLevel(dom.mode.value);
}

/** @param {string} wanted */
async function setAutonomyLevel(wanted) {
  const selected = state.session?.id;
  if (!selected || !state.sessionAutonomy) return;
  const previous = dom.modeWrap.dataset.level ?? 'ask';
  if (wanted === previous) return;
  if (wanted === 'yolo' && !(await confirmInPage('Switch to yolo?', 'Yolo removes every guardrail: no prompts, no project confinement, no destructive-command floor.', 'Use yolo'))) {
    dom.mode.value = previous;
    return;
  }
  if (state.session?.id !== selected) return;
  state.changingAutonomy = true;
  showSessionAutonomy();
  try {
    if (!(await ensureLive()) || state.session?.id !== selected) return;
    const info = await state.api.setAutonomy(wanted, selected);
    if (state.session?.id === selected) state.sessionAutonomy = info;
    refreshSessions().catch(() => {});
  } catch (e) {
    if (state.session?.id === selected) setConn(e.code === 'above_operator_level' ? 'That level is above the one saved in bonsai' : `Mode not changed: ${e.code ?? e.message}`);
  } finally {
    state.changingAutonomy = false;
    if (state.session?.id === selected) dom.mode.value = state.sessionAutonomy?.level ?? previous;
    showSessionAutonomy();
  }
}

async function connect(token) {
  const api = new Api(token);
  await api.listSessions();
  state.api = api;
  refreshSettings(); // Read the workspace name without delaying the first session.
  await Promise.all([refreshSessions(), refreshAutonomy(), refreshModels()]);
  state.routeReady = true;
  await applyRoute(parseRoute(window.location.pathname));
  // Keep the tab count and opt-in alerts current for other agents too.
  // Only list metadata in the background. Never starve a slow list read.
  let polling = false;
  async function poll() {
    if (polling) return;
    polling = true;
    try { await refreshSessions(); }
    catch { /* The inbox shows read failures and offers Retry. */ }
    finally { polling = false; }
  }
  setInterval(() => { if (!document.hidden) poll(); }, HOME_POLL_MS);
  setInterval(() => {
    if (document.hidden) poll();
    else refreshAutonomy();
  }, SESSIONS_POLL_MS);
  document.addEventListener('visibilitychange', () => { if (!document.hidden) poll(); });
}

function wire() {
  dom.message.addEventListener('input', () => {
    if (state.session) state.drafts.set(state.session.id, dom.message.value);
    resizeMessageInput(dom.message);
    schedule();
  });
  const trackReadingPosition = () => {
    if (!dom.conversation.clientHeight) return;
    const following = nearConversationEnd(dom.conversation);
    if (following !== state.followTail) {
      state.followTail = following;
      schedule();
    }
  };
  dom.conversation.addEventListener('scroll', trackReadingPosition, { passive: true });
  // Only a reader's activation changes follow mode. Restoring an open card
  // during streaming is not a reading action. Measure after lazy output loads.
  dom.transcript.addEventListener('click', (event) => {
    const summary = event.target instanceof Element ? event.target.closest('summary') : null;
    const details = summary?.parentElement;
    if (details instanceof HTMLDetailsElement) {
      details.addEventListener('toggle', () => queueMicrotask(trackReadingPosition), { once: true });
    }
  });
  dom.jumpLatest.addEventListener('click', () => {
    state.followTail = true;
    dom.conversation.focus({ preventScroll: true });
    schedule();
  });
  window.addEventListener('resize', () => {
    resizeMessageInput(dom.message);
    schedule();
  });
  dom.composer.addEventListener('submit', (e) => {
    e.preventDefault();
    send();
  });
  dom.message.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey) && !e.isComposing) {
      e.preventDefault();
      send();
    }
  });
  dom.stop.addEventListener('click', stop);
  dom.continueWorktree.addEventListener('click', continueInWorktree);
  dom.rewindOpen.addEventListener('click', openRewind);
  dom.rewindCheck.addEventListener('click', openRewind);
  dom.exportRow.addEventListener('click', (e) => {
    const format = /** @type {HTMLElement} */ (e.target).closest('button')?.dataset.format;
    if (format === 'markdown' || format === 'json') exportSession(format);
  });
  dom.mode.addEventListener('change', changeAutonomy);
  dom.model.addEventListener('change', () => {
    const choice = parseChoice(dom.model.value);
    if (choice) switchModel(choice.provider_id, choice.model);
  });
  dom.goalEditor.addEventListener('submit', (e) => {
    e.preventDefault();
    saveGoal();
  });
  dom.goalCancel.addEventListener('click', finishGoalEditing);
  dom.goalObjective.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      saveGoal();
    }
    if (e.key === 'Escape' && !panels.isOpen) finishGoalEditing();
  });
  dom.transcript.addEventListener('click', (e) => {
    if (/** @type {Element} */ (e.target).closest('.retry-run')) retryFailedRun();
    const button = /** @type {Element} */ (e.target).closest('.open-review');
    if (button) openReview(button.dataset.reviewPath ?? null, button);
    if (/** @type {Element} */ (e.target).closest('.load-earlier')) loadEarlier();
  });
  dom.message.title = dom.send.title = MAC ? '⌘ Enter to send' : 'Ctrl+Enter to send';
  dom.paletteOpen.textContent = MAC ? '⌘K' : 'Ctrl K';
  dom.paletteOpen.addEventListener('click', openPalette);
  dom.needsYou.addEventListener('click', () => openInbox(1));
  dom.settingsOpen.addEventListener('click', (e) => {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
    e.preventDefault();
    openSettings();
  });
  dom.notify.addEventListener('click', async () => {
    try { await notifier.toggle(); }
    catch { setConn('Could not save notification preferences in this browser'); }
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
    if (state.api && !state.reviewing && !state.planning && !state.settings && !state.library && isPlainKey(e)) {
      const step = { j: 1, k: -1 }[e.key];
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
      const prompt = { ']': 1, '[': -1 }[e.key];
      if (prompt) {
        e.preventDefault();
        stepPending(prompt);
        return;
      }
    }
    if (e.key === '.' && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey) {
      e.preventDefault();
      stop();
    }
    // Esc leaves the message box and filter, so single-key shortcuts work.
    if (e.key === 'Escape' && (e.target === dom.message || e.target === dom.filter)) {
      /** @type {HTMLElement} */ (e.target).blur();
      return;
    }
    if (e.key === 'Escape' && state.reviewing && !(/** @type {Element} */ (e.target).closest('textarea, input'))) {
      closeReview();
    }
    if (e.key === 'Escape' && state.planning && !(/** @type {Element} */ (e.target).closest('textarea, input'))) {
      closePlan();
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
  dom.connectForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    dom.connectError.textContent = '';
    try {
      await connect(dom.token.value.trim());
      dom.token.value = '';
      dom.connect.close();
    } catch (err) {
      dom.connectError.textContent = err instanceof ApiError && err.status === 401 ? 'Token not accepted.' : `Could not connect: ${err.code ?? err.message}`;
    }
  });
}

/**
 * `bonsai web` opens the page on `/#launch=<code>`. Strip the code from the
 * address bar first, then trade it once for the token.
 * @returns {Promise<string | null>}
 */
async function redeemLaunchCode() {
  const match = /^#launch=([A-Za-z0-9_-]{43})$/.exec(window.location.hash);
  if (!match) return null;
  history.replaceState(null, '', window.location.pathname);
  try {
    const response = await fetch('/ui/launch', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ code: match[1] }),
      credentials: 'omit',
      redirect: 'error',
      cache: 'no-store',
    });
    if (!response.ok) return null;
    const body = await response.json();
    return typeof body.token === 'string' ? body.token : null;
  } catch {
    return null;
  }
}

async function main() {
  document.documentElement.dataset.density = loadDensity();
  wire();
  schedule();
  // A desktop shell may hand the token over before the page loads; consume it
  // once and drop the global so later scripts cannot read it.
  const shell = /** @type {any} */ (window).__BONSAI_SHELL_TOKEN__;
  delete (/** @type {any} */ (window).__BONSAI_SHELL_TOKEN__);
  const handed = typeof shell === 'string' ? shell : await redeemLaunchCode();
  if (typeof handed === 'string' && handed.length === 43) {
    try {
      await connect(handed);
      return;
    } catch {
      // Fall back to asking for a token.
    }
  }
  dom.connect.showModal();
}

main();


// Clipboard, file picker and drop share the same bounded, per-session drafts.
async function addImages(files) {
  const session = state.session;
  if (!session || state.readOnly || !files.length) return;
  state.imageErrors.delete(session.id);
  const error = await imageDrafts.add(session.id, files);
  if (error) state.imageErrors.set(session.id, error);
  schedule();
}
dom.attach.addEventListener('click', () => dom.imageFiles.click());
dom.imageFiles.addEventListener('change', () => {
  const files = [...dom.imageFiles.files];
  dom.imageFiles.value = '';
  void addImages(files);
});
dom.message.addEventListener('paste', event => {
  const files = [...(event.clipboardData?.items ?? [])]
    .filter(item => item.kind === 'file' && item.type.startsWith('image/'))
    .map(item => item.getAsFile()).filter(Boolean);
  if (files.length) { event.preventDefault(); void addImages(files); }
});
dom.composer.addEventListener('dragover', event => {
  if (event.dataTransfer?.types.includes('Files') && state.session && !state.readOnly) {
    event.preventDefault(); event.dataTransfer.dropEffect = 'copy';
    dom.composer.classList.add('image-drop');
  }
});
dom.composer.addEventListener('dragleave', event => {
  if (!dom.composer.contains(event.relatedTarget)) dom.composer.classList.remove('image-drop');
});
dom.composer.addEventListener('drop', event => {
  dom.composer.classList.remove('image-drop');
  if (event.dataTransfer?.files.length) {
    event.preventDefault(); void addImages([...event.dataTransfer.files]);
  }
});
