// Boot the workspace and hold its in-memory state.
import { Api, ApiError } from './api.js';
import { ConversationUpdates } from './chat.js';
import { InboxState } from './inbox.js';
import { PromptResponses } from './responses.js';
import { loadDensity } from './settings.js';
import { parseRoute } from './route.js';
import { emptySession } from './store.js';
import { createWorkspace } from './workspace.js';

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
  forkOpen: $('fork-open'),
  forkParent: $('fork-parent'),
  rewindOpen: $('rewind-open'),
  rewindCheck: $('rewind-check'),
  usage: $('usage'),
  runSummary: $('run-summary'), runState: $('run-state'), runProgress: $('run-progress'),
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
  responses: new PromptResponses(),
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
  /** Run awaiting a file-change Stop confirmation. @type {string|null} */
  confirmStop: null,
  /** 'live' | 'reconnecting' | 'updated' (SPEC §4.6). */
  link: 'live',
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

const {
  wire, schedule, refreshSessions, refreshSettings, refreshAutonomy, refreshModels, applyRoute,
} = createWorkspace({ state, dom, $ });

const SESSIONS_POLL_MS = 15000;
const HOME_POLL_MS = 4000;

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

function wireConnection() {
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
  wireConnection();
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
