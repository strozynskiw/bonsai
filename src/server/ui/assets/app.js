// Boot the workspace and hold its in-memory state.
import { Api, ApiError } from './api.js';
import { ConversationUpdates } from './chat.js';
import { shellElements } from './dom.js';
import { InboxState } from './inbox-state.js';
import { PromptResponses } from './responses.js';
import { loadDensity } from './settings.js';
import { parseRoute } from './route.js';
import { emptySession } from './store.js';
import { offerWhatsNew } from './whats-new.js';
import { createWorkspace } from './workspace.js';

const $ = (id) => /** @type {HTMLElement} */ (document.getElementById(id));
const dom = shellElements(document);

const state = {
  /** @type {Api|null} */ api: null,
  /** Newest first: `GET /sessions` entries. @type {any[]} */ sessions: [],
  /** @type {ReturnType<typeof emptySession>|null} */ session: null,
  readOnly: false,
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
  /** The model change in flight: `{id, selection}`. */
  switchingModel: null,
  /** The address bar follows the view only once the opening route was applied. */
  routeReady: false,
  /** The open session as last checked for alerts. @type {any} */ alertSeen: null,
  /** Whether the session list has loaded once (the first load alerts nothing). */
  listLoaded: false,
  /** When the navigation chord began. */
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

async function connect(token, launch = false) {
  const api = new Api(token);
  const page = await api.listSessions();
  state.api = api;
  refreshSettings(); // Read the workspace name without delaying the first session.
  await Promise.all([refreshSessions(page), refreshAutonomy(), refreshModels()]);
  if (location.pathname === '/' && !(/** @type {any} */ (window).__BONSAI_DESKTOP__)) {
    const recent = state.sessions[0];
    if (!recent || launch) history.replaceState(null, '', recent ? '/s/' + recent.id : '/new');
  }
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

/** The highlights are optional; Settings can reopen them. */
function announce() {
  offerWhatsNew(state.api).catch(() => {});
}

function wireConnection() {
  dom.connectForm.addEventListener('submit', async (e) => {
    e.preventDefault();
    dom.connectError.textContent = '';
    try {
      const token = dom.token.value.trim();
      await connect(token);
      dom.token.value = '';
      keepSignedIn(token);
      dom.connect.close();
      announce();
    } catch (err) {
      dom.connectError.textContent = err instanceof ApiError && err.status === 401 ? 'Token not accepted.' : `Could not connect: ${err.code ?? err.message}`;
    }
  });
}

const RELOAD_CODE = 'bonsai.reload-code';

/**
 * @param {Record<string, string>} headers
 * @param {string} [body]
 * @returns {Promise<any>} The answer, or null when the server refused.
 */
async function postLaunch(headers, body) {
  try {
    const response = await fetch('/ui/launch', {
      method: 'POST', headers, body, credentials: 'omit', redirect: 'error', cache: 'no-store',
    });
    return response.ok ? await response.json() : null;
  } catch {
    return null;
  }
}

/**
 * Trades a one-time code for the token. The code comes from the sign-in link
 * (`/#launch=<code>`, stripped from the address bar first) or was kept by this
 * tab for its reload.
 * @returns {Promise<{ token: string | null, launch: boolean }>}
 */
async function redeemCode() {
  const link = /^#launch=([A-Za-z0-9_-]{43})$/.exec(window.location.hash);
  if (link) history.replaceState(null, '', window.location.pathname);
  let code = link?.[1] ?? null;
  try {
    code ??= sessionStorage.getItem(RELOAD_CODE);
    sessionStorage.removeItem(RELOAD_CODE);
  } catch { /* Without storage, a reload asks for the token. */ }
  const body = code && await postLaunch({ 'content-type': 'application/json' }, JSON.stringify({ code }));
  return { token: typeof body?.token === 'string' ? body.token : null, launch: !!link };
}

/**
 * Lets this tab sign in again after a reload. Only a one-time code is stored,
 * never the token.
 * @param {string} token
 */
async function keepSignedIn(token) {
  const body = await postLaunch({ authorization: `Bearer ${token}` });
  try {
    if (typeof body?.code === 'string') sessionStorage.setItem(RELOAD_CODE, body.code);
  } catch { /* As above. */ }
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
  const { token: handed, launch } = typeof shell === 'string'
    ? { token: shell, launch: false }
    : await redeemCode();
  if (typeof handed === 'string' && handed.length === 43) {
    if (!shell) keepSignedIn(handed);
    try {
      await connect(handed, launch);
      announce();
      return;
    } catch {
      // Fall back to asking for a token.
    }
  }
  dom.connect.showModal();
}

main();
