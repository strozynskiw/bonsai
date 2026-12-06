// Entry point: connection, session selection, event stream, and render loop.
import { Api, ApiError } from './api.js';
import { readEvents } from './sse.js';
import { applyEvent, applySnapshot, emptySession, isRunning } from './store.js';
import { el, formatCost, formatTokens, renderContext, renderPending, renderTranscript } from './view.js';

const $ = (id) => /** @type {HTMLElement} */ (document.getElementById(id));
const dom = {
  title: $('session-title'),
  conn: $('conn'),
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
  scheduled: false,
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
  dom.stop.hidden = !running || state.readOnly;
  dom.send.disabled = !s || state.readOnly;
  dom.message.disabled = !s || state.readOnly;
  dom.hint.textContent = !running ? '' : s.goal && s.goal.state === 'active' ? 'Running — messages queue for the goal run' : 'Running — Stop to interrupt';
  document.title = pending.length ? `(${pending.length}) bonsai` : 'bonsai';
  renderContext(dom, s, { goal: goalAction });
}

function renderSessions() {
  const query = dom.filter.value.trim().toLowerCase();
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
  while (!controller.signal.aborted) {
    try {
      const body = await state.api.events(id, { lastEventId, signal: controller.signal });
      setConn('');
      delay = 500;
      for await (const message of readEvents(body)) {
        if (controller.signal.aborted) return;
        if (message.id) lastEventId = message.id;
        const data = JSON.parse(message.data);
        if (message.event === 'snapshot') {
          state.session = applySnapshot(state.session ?? emptySession(id), data);
          state.cache.clear();
          dom.transcript.replaceChildren();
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
    setConn('Reconnecting…');
    await new Promise((resolve) => setTimeout(resolve, delay));
    delay = Math.min(delay * 2, 5000);
  }
}

function setConn(text) {
  dom.conn.textContent = text;
}

async function answer(request, value) {
  const s = state.session;
  if (!s?.runId) throw new Error('no_active_run');
  await state.api.answer(s.id, request.request_id, s.runId, value);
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
    dom.hint.textContent = '';
  } catch (e) {
    dom.hint.textContent = e.code === 'message_conflict' ? 'Agent is busy — stop it or wait' : `Not sent: ${e.code ?? e.message}`;
  } finally {
    dom.send.disabled = false;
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
  dom.stop.addEventListener('click', async () => {
    if (!state.session) return;
    dom.stop.disabled = true;
    try {
      await state.api.interrupt(state.session.id);
      dom.hint.textContent = 'Stopping…';
    } catch (e) {
      dom.hint.textContent = `Stop failed: ${e.code ?? e.message}`;
    } finally {
      dom.stop.disabled = false;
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
