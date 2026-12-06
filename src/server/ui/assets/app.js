// Entry point: connection, session selection, event stream, and render loop.
import { Api, ApiError } from './api.js';
import { readEvents } from './sse.js';
import { applyEvent, applySnapshot, emptySession, isRunning, recordAnswer } from './store.js';
import { answeredLine, el, formatCost, formatTokens, renderContext, renderPending, renderTranscript } from './view.js';

const $ = (id) => /** @type {HTMLElement} */ (document.getElementById(id));
const dom = {
  title: $('session-title'),
  conn: $('conn'),
  linkBar: $('link-bar'),
  usage: $('usage'),
  filter: /** @type {HTMLInputElement} */ ($('filter')),
  newSession: $('new-session'),
  sessions: $('sessions'),
  transcript: $('transcript'),
  pending: $('pending'),
  statusLine: $('status-line'),
  composer: /** @type {HTMLFormElement} */ ($('composer')),
  message: /** @type {HTMLTextAreaElement} */ ($('message')),
  hint: $('composer-hint'),
  stop: /** @type {HTMLButtonElement} */ ($('stop')),
  send: /** @type {HTMLButtonElement} */ ($('send')),
  goal: $('goal'),
  todoCount: $('todo-count'),
  todos: $('todos'),
  usageDetail: $('usage-detail'),
  files: $('files'),
  connect: /** @type {HTMLDialogElement} */ ($('connect')),
  connectForm: /** @type {HTMLFormElement} */ ($('connect-form')),
  token: /** @type {HTMLInputElement} */ ($('token')),
  connectError: $('connect-error'),
};

const state = {
  /** @type {Api|null} */ api: null,
  /** @type {number[]} */ sessions: [],
  /** @type {ReturnType<typeof emptySession>|null} */ session: null,
  readOnly: false,
  /** @type {AbortController|null} */ stream: null,
  /** @type {Map<string, {node: Element, version: number}>} */ cache: new Map(),
  pendingKey: '',
  sessionsKey: '',
  contextKey: '',
  scheduled: false,
  hintLocked: false,
  /** Set once the interrupt is accepted, cleared when the run ends. */
  stopping: false,
  /** 'live' | 'reconnecting' | 'updated' (SPEC §4.6). */
  link: 'live',
  /** @type {ReturnType<typeof setTimeout>|undefined} */ linkTimer: undefined,
};

// ---------------------------------------------------------------- render loop

function schedule() {
  if (state.scheduled) return;
  state.scheduled = true;
  requestAnimationFrame(() => {
    state.scheduled = false;
    render();
  });
}

function render() {
  const s = state.session;
  renderSessions();
  dom.title.textContent = s ? `Session ${s.id}${state.readOnly ? ' · read-only' : ''}` : '';
  dom.usage.textContent = s ? `${formatTokens(s.usage.prompt_tokens + s.usage.completion_tokens)} tok · ${formatCost(s.usage.cost_micros)}` : '';
  const atBottom = dom.transcript.scrollHeight - dom.transcript.scrollTop - dom.transcript.clientHeight < 40;
  if (s) {
    if (renderTranscript(dom.transcript, s.items, state.cache) && atBottom) {
      dom.transcript.scrollTop = dom.transcript.scrollHeight;
    }
  } else {
    state.cache.clear();
    dom.transcript.replaceChildren(el('div', 'empty', 'Pick a session or start a new one.'));
  }
  const pending = s?.pending ?? [];
  const pendingKey = pending.map((p) => p.request_id).join(',');
  if (pendingKey !== state.pendingKey) {
    state.pendingKey = pendingKey;
    renderPending(dom.pending, state.readOnly ? [] : pending, answer);
  }
  dom.statusLine.textContent = s?.status ?? '';
  const running = isRunning(s);
  if (!running) state.stopping = false;
  const offline = state.link === 'reconnecting';
  dom.linkBar.hidden = state.link === 'live';
  dom.linkBar.className = `link-bar ${state.link}`;
  dom.linkBar.textContent = state.link === 'reconnecting' ? 'Reconnecting…' : 'Updated from server';
  dom.pending.inert = offline;
  dom.stop.hidden = !running || state.readOnly;
  dom.stop.disabled = state.stopping || offline;
  dom.stop.textContent = state.stopping ? 'Stopping…' : 'Stop';
  dom.send.disabled = !s || state.readOnly || offline;
  dom.message.disabled = !s || state.readOnly;
  if (!state.hintLocked) {
    dom.hint.textContent = !running || state.stopping
      ? ''
      : s.goal && s.goal.state === 'active'
        ? 'Running — messages queue for the goal run'
        : 'Running — ⌘. to stop';
  }
  document.title = pending.length ? `(${pending.length}) bonsai` : 'bonsai';
  // Rebuild the side panels only when what they show changed, so streaming
  // does not churn their DOM (and screen readers) on every frame.
  const contextKey = s
    ? JSON.stringify([s.id, s.goal, s.goalElapsedMs, s.todos, s.usage, [...s.files]])
    : '';
  if (contextKey !== state.contextKey) {
    state.contextKey = contextKey;
    renderContext(dom, s, { goal: goalAction });
  }
}

function renderSessions() {
  const query = dom.filter.value.trim().toLowerCase();
  const s = state.session;
  const key = JSON.stringify([query, state.sessions, s?.id, s?.pending.length ?? 0, isRunning(s)]);
  if (key === state.sessionsKey) return;
  state.sessionsKey = key;
  const rows = state.sessions
    .filter((id) => !query || `session ${id}`.includes(query))
    .map((id) => {
      const li = el('li');
      const button = el('button', 'session');
      button.type = 'button';
      const current = state.session?.id === id;
      button.setAttribute('aria-current', String(current));
      const dot = el('span', 'dot');
      if (current && state.session?.pending.length) dot.classList.add('attention');
      else if (current && isRunning(state.session)) dot.classList.add('running');
      button.append(dot, el('span', 'title', `Session ${id}`));
      button.addEventListener('click', () => select(id));
      li.append(button);
      return li;
    });
  dom.sessions.replaceChildren(...rows);
}

// ----------------------------------------------------------------- actions

async function refreshSessions() {
  const ids = [];
  let after = 0;
  for (;;) {
    const page = await state.api.listSessions(after);
    for (const s of page.sessions) ids.push(s.id);
    if (!page.next_after || page.sessions.length < 100) break;
    after = page.next_after;
  }
  state.sessions = ids.sort((a, b) => b - a);
  schedule();
}

/** Opens a session: resume (claims the runtime) and stream; falls back to a
 * read-only snapshot when another session holds the runtime. */
async function select(id) {
  state.stream?.abort();
  state.stream = null;
  state.session = emptySession(id);
  state.readOnly = false;
  state.pendingKey = '';
  state.cache.clear();
  dom.transcript.replaceChildren();
  schedule();
  try {
    await state.api.resume(id);
  } catch (e) {
    if (!(e instanceof ApiError) || e.status !== 409) throw e;
    state.readOnly = true;
    state.session = applySnapshot(state.session, await state.api.session(id, 0, 100));
    setConn('Another session holds the runtime; showing a read-only snapshot');
    schedule();
    return;
  }
  stream(id);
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
        if (controller.signal.aborted) return;
        if (message.id) lastEventId = message.id;
        const data = JSON.parse(message.data);
        if (message.event === 'snapshot') {
          const scroll = dom.transcript.scrollTop;
          state.session = applySnapshot(state.session ?? emptySession(id), data);
          state.cache.clear();
          state.pendingKey = '';
          dom.transcript.replaceChildren();
          // A second snapshot on one stream is a resync: say so briefly and
          // keep the reader where they were.
          if (snapshots++ > 0) {
            setLink('updated');
            requestAnimationFrame(() => {
              dom.transcript.scrollTop = scroll;
            });
          }
        } else if (message.event === 'event') {
          applyEvent(state.session, data);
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
    await state.api.goal(state.session.id, action);
  } catch (e) {
    setConn(`Goal ${action} failed: ${e.code ?? e.message}`);
  }
}

async function send() {
  const s = state.session;
  const text = dom.message.value.trim();
  if (!s || !text || state.readOnly) return;
  dom.send.disabled = true;
  try {
    await state.api.message(s.id, text);
    dom.message.value = '';
  } catch (e) {
    flashHint(e.code === 'message_conflict' ? 'Agent is busy — stop it or wait' : `Not sent: ${e.code ?? e.message}`);
  } finally {
    schedule();
  }
}

// -------------------------------------------------------------- bootstrap

async function connect(token) {
  const api = new Api(token);
  await api.listSessions();
  state.api = api;
  await refreshSessions();
}

function wire() {
  dom.composer.addEventListener('submit', (e) => {
    e.preventDefault();
    send();
  });
  dom.message.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      send();
    }
  });
  dom.stop.addEventListener('click', stop);
  document.addEventListener('keydown', (e) => {
    if (e.key === '.' && (e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey) {
      e.preventDefault();
      stop();
    }
  });
  dom.newSession.addEventListener('click', async () => {
    try {
      const created = await state.api.createSession();
      await refreshSessions();
      await select(created.session_id);
    } catch (e) {
      setConn(`New session failed: ${e.code ?? e.message}`);
    }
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
