// Thin client for the experimental server API (docs/server.md).
// The token lives only in this object; it is never written to storage.

const PREFIX = '/api/experimental/v0';
const VERSION = 'experimental-v0';

function uploads(images) {
  return images.length ? {images:images.map(({name,mimeType,data}) => ({name,mime_type:mimeType,data_base64:data}))} : {};
}

/** Error carrying the server's stable error code, never its diagnostic text. */
export class ApiError extends Error {
  /** @param {number} status @param {string} code @param {string} [detail] the server's explanation, when it gives more than the code */
  constructor(status, code, detail) {
    super(code);
    this.status = status;
    this.code = code;
    this.detail = detail && detail !== code ? detail : null;
  }
}

/** A fresh idempotency key for one logical mutation. */
export function requestId() {
  return crypto.randomUUID();
}

/**
 * The file name a Content-Disposition header names, kept to safe
 * characters; the fallback when it names none.
 * @param {string|null} header
 * @param {string} fallback
 */
export function downloadName(header, fallback) {
  const name = /filename="([^"]+)"/.exec(header ?? '')?.[1];
  return name && /^[\w.-]+$/.test(name) ? name : fallback;
}

/**
 * What to say once the desktop app has handled a download.
 * @param {string|null} path where the file belongs, when the webview says
 * @param {boolean} saved
 */
export function downloadText(path, saved) {
  if (saved) return path ? `Saved to ${path}` : 'Saved to your Downloads folder';
  return `Could not save ${path ?? 'the file'}. Check that Bonsai can write to your Downloads folder.`;
}

export class Api {
  #token;
  #submissions = new Map();
  #messageRequests = new Map();

  /** @param {string} token */
  constructor(token) {
    this.#token = token;
  }

  /** @param {{method?:string, headers?:Record<string,string>, body?:string, signal?:AbortSignal}} options */
  async #request(path, options = {}, failure = '') {
    const response = await fetch(PREFIX + path, {
      ...options,
      headers: { Authorization: `Bearer ${this.#token}`, ...options.headers },
      cache: 'no-store',
      redirect: 'error',
    });
    const status = response.status;
    if (response.headers.get('bonsai-api-version') !== VERSION) throw new ApiError(status, 'api_version_mismatch');
    if (!response.ok) {
      if (failure) throw new ApiError(status, failure);
      const data = await response.json().catch(() => null);
      throw new ApiError(status, data?.error?.code ?? `http_${status}`, data?.error?.message);
    }
    return response;
  }

  /**
   * @param {string} method
   * @param {string} path
   * @param {object} [body]
   */
  async #call(method, path, body, signal) {
    const response = await this.#request(path, {
      method, signal,
      headers: body ? { 'Content-Type': 'application/json' } : {},
      body: body ? JSON.stringify(body) : undefined,
    });
    // Success headers can arrive before the connection breaks. Only a
    // complete JSON response confirms admission and releases the retry ID.
    try {
      return await response.json();
    } catch (e) {
      if (signal?.aborted) throw e;
      throw new ApiError(response.status, 'incomplete_response');
    }
  }

  listSessions(after = 0) {
    return this.#call('GET', `/sessions?after=${after}&limit=100`);
  }

  testProvider(id) { return this.#call('POST', '/providers/test', {id}); }
  providers() { return this.#call('GET', '/providers'); }
  authorizeProvider(input) { return this.#call('POST', '/providers', input); }

  about() {
    return this.#call('GET', '/about');
  }

  whatsNew() { return this.#call('GET', '/whats-new'); }
  /** After an update, only the first window to ask gets its notes. */
  takeWhatsNew() { return this.#call('POST', '/whats-new', { request_id: requestId() }); }

  savedPlans(offset = 0, limit = 50) { return this.#call('GET', `/plans?offset=${offset}&limit=${limit}`); }
  savedPlan(id) { return this.#call('GET', `/plans/${id}`); }
  openSavedPlan(id) { return this.#submit(`/plans/${id}/open`, {}); }
  savePlan(id, revision) { return this.#submit(`/sessions/${id}/plan/save`, { revision }); }
  splitGoal(id, goal) { return this.#submit(`/sessions/${id}/plan/split`, { goal }); }
  commentPlan(id, comment) { return this.#submit(`/sessions/${id}/plan/comments`, { comment }); }
  fixReview(id, comments) { return this.#submit(`/sessions/${id}/review/fixes`, { comments }); }
  askReview(id, questions) { return this.#submit(`/sessions/${id}/review/questions`, { questions }); }

  /**
   * A lost response retries the same admitted request, never a new copy.
   * @param {boolean} [refusable] a 409 is the answer, so trying again is a new request
   */
  async #submit(path, body, refusable = false, identity = body) {
    const key = JSON.stringify([path, identity]);
    const request = this.#submissions.get(key) ?? requestId();
    this.#submissions.set(key, request);
    const forget = () => {
      // A late duplicate can arrive after a new submission to the same route.
      if (this.#submissions.get(key) === request) this.#submissions.delete(key);
    };
    try {
      const result = await this.#call('POST', path, { request_id: request, ...body });
      forget();
      return result;
    } catch (e) {
      // A save can commit before its receipt fails. Release the ID only
      // when the server confirms the library transaction rolled back.
      if (e.status >= 400 && e.status < 500 &&
          (refusable || e.status !== 409 || path.endsWith('/plan/save') && e.code === 'plan_not_saved')) forget();
      throw e;
    }
  }

  /** @param {number} id */
  session(id, offset = 0, limit = 100) {
    return this.#call('GET', `/sessions/${id}?offset=${offset}&limit=${limit}`);
  }

  /** Everything a command printed, when its result in the chat is shortened. */
  savedOutput(session, name) {
    return this.#call('GET', `/sessions/${session}/outputs/${encodeURIComponent(name)}`);
  }

  inspection(session, id) {
    return this.#call('GET', `/sessions/${session}/inspections/${encodeURIComponent(id)}`);
  }

  /** Chats whose messages hold the text. @param {string} query */
  searchChats(query, signal) {
    return this.#call('GET', '/sessions/search?q=' + encodeURIComponent(query), null, signal);
  }

  mentions(id, query, signal) {
    const base = id == null ? '' : '/sessions/' + id;
    return this.#call('GET', base + '/mentions?q=' + encodeURIComponent(query), null, signal);
  }

  checkpoints(id) { return this.#call('GET', `/sessions/${id}/checkpoints`); }

  rewind(id, request) { return this.#checkpointAction(id, 'rewind', request); }
  fork(id, { request_id, checkpoint_id, revision }) {
    return this.#checkpointAction(id, 'fork', { request_id, checkpoint_id, revision });
  }

  /** The caller keeps this exact request until its result is known. */
  async #checkpointAction(id, action, request) {
    const abort = new AbortController();
    const timer = setTimeout(() => abort.abort(), 30000);
    try { return await this.#call('POST', `/sessions/${id}/${action}`, request, abort.signal); }
    finally { clearTimeout(timer); }
  }

  /** The newest `limit` transcript entries. @param {number} id */
  sessionTail(id, limit = 100) {
    return this.#call('GET', `/sessions/${id}?tail=true&limit=${limit}`);
  }

  /** @param {{provider_id: string, model: string}|null} [selection] the server's default when omitted */
  createSession(selection = null, autonomy = null, work_mode = null) {
    return this.#submit('/sessions', { ...(selection ?? {}), ...(autonomy == null ? {} : { autonomy }), ...(work_mode == null ? {} : { work_mode }) });
  }

  deleteHistory(sessions, project) {
    const selected_count = !project && sessions.length > 1 ? sessions.length : undefined;
    return this.#call('DELETE', '/sessions', { request_id: requestId(), sessions, project, selected_count });
  }

  queueStart(id, spec, images = []) {
    // Keep only draft keys in the retry map, never the encoded bytes.
    return this.#submit(`/sessions/${id}/queue`, {...spec, ...uploads(images)}, false, [spec, images.map(i => i.key)]);
  }
  releaseStart(id, queueId, maxAutonomy) {
    return this.#submit(`/sessions/${id}/queue/release`, {queue_id: queueId, max_autonomy: maxAutonomy});
  }
  cancelStart(id, queueId) {
    return this.#call('DELETE', `/sessions/${id}/queue`, {request_id: requestId(), queue_id: queueId});
  }

  /** @returns {Promise<import('./models.js').Models>} */
  models() {
    return this.#call('GET', '/models');
  }

  /**
   * @param {number} id @param {string} providerId @param {string} model
   * @param {string|null} [reasoning] an effort the model offers, or `default`
   * @param {number} [size] the context size to keep for this model, 0 for automatic
   */
  setModel(id, providerId, model, reload = false, reasoning = null, size) {
    return this.#call('POST', `/sessions/${id}/model`, { request_id: requestId(), provider_id: providerId, model,
      ...(reload ? {reload} : {}), ...(reasoning ? {reasoning} : {}), context_size: size });
  }

  /** What the next message sends, largest first. Only a loaded chat knows. */
  context(id) { return this.#call('GET', `/sessions/${id}/context`); }

  /** @param {'pin'|'shorten'|'leave_out'|'restore'|'compact'} action */
  editContext(id, action, items = [], on) {
    return this.#call('POST', `/sessions/${id}/context`, { request_id: requestId(), action, items, on });
  }

  agents() { return this.#call('GET', '/agents'); }
  changeAgent(change) { return this.#call('POST', '/agents', change); }
  skills() { return this.#call('GET', '/skills'); }
  skill(name) { return this.#call('GET', `/skills/${encodeURIComponent(name)}`); }
  changeSkill(change) { return this.#call('POST', '/skills', change); }
  mcp() { return this.#call('GET', '/mcp'); }
  changeMcp(change) { return this.#call('POST', '/mcp', change); }

  /** @param {number} id */
  /**
   * Loads a session. `isolation: 'worktree'` moves one that waits for the
   * busy checkout into its own worktree (the user's explicit choice).
   * @param {number} id @param {{isolation?: 'worktree'}} [options]
   */
  resume(id, { isolation } = {}) {
    return this.#call('POST', `/sessions/${id}/resume`, { request_id: requestId(), ...(isolation ? { isolation } : {}) });
  }

  /**
   * Switches a loaded, idle session between the coding and plan agents.
   * @param {number} id @param {'coding'|'planning'} mode
   */
  setMode(id, mode) {
    return this.#call('POST', `/sessions/${id}/mode`, { request_id: requestId(), mode });
  }

  /**
   * Sets one plan task's status. `revision` is the plan on screen: a
   * newer plan answers 409 `plan_changed`.
   * @param {number} id
   * @param {{revision: number, phase: number|null, index: number, done?: boolean, status?: 'todo'|'in_progress'|'done'}} task
   */
  setPlanTask(id, { revision, phase, index, done, status }) {
    return this.#call('POST', `/sessions/${id}/plan/tasks`, {
      request_id: requestId(),
      revision,
      ...(phase == null ? {} : { phase }),
      index,
      ...(status === undefined ? { done } : { status }),
    });
  }

  /**
   * Hands the session's plan (or one phase of it) to the coding agent and
   * runs it, like the TUI's /start.
   * @param {number} id @param {number|'parallel'|null} [phase] zero-based, or every task by its own agent
   */
  startPlan(id, phase = null) {
    return this.#call('POST', `/sessions/${id}/start`, { request_id: requestId(), ...(phase == null ? {} : phase === 'parallel' ? { parallel: true } : { phase }) });
  }

  /**
   * Lands a finished worktree agent's changes.
   * @param {number} id @param {'merge'|'keep'|'discard'} action
   */
  landWorktree(id, action) {
    return this.#call('POST', `/sessions/${id}/worktree`, { request_id: requestId(), action });
  }

  /** The checkout's uncommitted files and a drafted commit. @param {number} id */
  finish(id) {
    return this.#call('GET', `/sessions/${id}/finish`);
  }

  /**
   * One commit of exactly the listed files. Never repeats a commit whose
   * response was lost: the same request returns its receipt.
   * @param {number} id
   * @param {{revision: string, files: string[], message: string, branch?: string}} request
   */
  commit(id, request) {
    return this.#submit(`/sessions/${id}/finish`, request, true);
  }

  /**
   * Runs the project's own test or build commands once and reports them.
   * @param {number} id
   * @param {'test'|'build'|null} kind null: the tests, or the build without tests
   */
  runChecks(id, kind = null) {
    return this.#submit(`/sessions/${id}/checks`, kind ? { kind } : {}, true);
  }

  /** Where the session's branch would be pushed. Sends nothing. @param {number} id */
  destination(id) {
    return this.#call('GET', `/sessions/${id}/publish`);
  }

  /**
   * Pushes, and opens a draft pull request. Only on the user's yes to `destination`.
   * @param {number} id
   * @param {{revision: string, branch: string, title: string, body: string}} request
   */
  publish(id, request) {
    return this.#submit(`/sessions/${id}/publish`, request, true);
  }

  /** @param {number} id */
  pullRequest(id) {
    return this.#call('GET', `/sessions/${id}/pull-request`);
  }

  /**
   * A worktree's change against its baseline and how a merge would go now.
   * @param {number} id
   * @returns {Promise<{session_id: number, merge: {status: 'clean'|'three_way'|'applied'|'conflicts'|'open', conflicts: string[]}, files: any[], omitted: {path: string, added: number, removed: number, kind: string}[]}>}
   */
  worktree(id) {
    return this.#call('GET', `/sessions/${id}/worktree`);
  }

  /** Both versions of everything that conflicts. @param {number} id */
  conflicts(id) {
    return this.#call('GET', `/sessions/${id}/worktree/conflicts`);
  }

  /**
   * Settles conflicts in the worktree; the checkout is not changed.
   * @param {number} id
   * @param {{revision: string, choices: Record<string, any[]>}} request
   * @returns {Promise<{open: string[], request: string|null}>}
   */
  settleConflicts(id, request) {
    return this.#submit(`/sessions/${id}/worktree/conflicts`, request, true);
  }

  /**
   * The whole transcript as a file to download.
   * @param {number} id
   * @param {'markdown'|'json'} format
   * @returns {Promise<{blob: Blob, name: string}>}
   */
  async exportSession(id, format) {
    const response = await this.#request(`/sessions/${id}/export?format=${format}`);
    const name = downloadName(response.headers.get('content-disposition'), `bonsai-session-${id}.${format === 'json' ? 'json' : 'md'}`);
    return { blob: await response.blob(), name };
  }

  /** @param {number} id @param {string} run_id */
  interrupt(id, run_id) {
    if (!run_id) throw new TypeError('Missing run ID');
    return this.#call('POST', `/sessions/${id}/interrupt`, { request_id: requestId(), run_id });
  }

  /** Compacting belongs to no run. */
  stopCompacting(id) {
    return this.#call('POST', `/sessions/${id}/interrupt`, { request_id: requestId() });
  }

  /** @param {number} id @param {string} text */
  async message(id, text, maxAutonomy = null, images = [], delivery = null) {
    const imageKey = JSON.stringify(images.map(image => image.key));
    let pending = delivery ?? this.#messageRequests.get(id);
    if (!delivery && (!pending || pending.text !== text || pending.maxAutonomy !== maxAutonomy || pending.imageKey !== imageKey)) {
      pending = {text,maxAutonomy,imageKey,request:requestId()};
      this.#messageRequests.set(id, pending);
    }
    try {
      const result = await this.#call('POST', `/sessions/${id}/messages`, {request_id:pending.request,text,
        ...(delivery?.into ? {into_run:delivery.into} : delivery ? {queued_after:delivery.after} : {}),
        ...uploads(images),
        ...(maxAutonomy == null ? {} : {max_autonomy:maxAutonomy})});
      if (this.#messageRequests.get(id) === pending) this.#messageRequests.delete(id);
      return result;
    } catch (error) {
      if (error.status >= 400 && error.status < 500 && error.status !== 409 && this.#messageRequests.get(id) === pending) this.#messageRequests.delete(id);
      throw error;
    }
  }

  /** Fetch image bytes without putting a bearer token in an image URL. */
  async image(session, id, original = false, signal) {
    if (!/^[a-f0-9]{64}$/.test(id)) throw new ApiError(400, 'invalid_image_id');
    const response = await this.#request(`/sessions/${session}/images/${id}${original ? '?original=true' : ''}`, {signal}, 'image_unavailable');
    const type = response.headers.get('content-type');
    if (!['image/png', 'image/jpeg', 'image/webp'].includes(type)) throw new ApiError(415, 'invalid_image_type');
    return response.blob();
  }

  /** One explicitly requested recovery, fenced to the failure the user saw. */
  retry(id, text, request, afterRun) {
    return this.#call('POST', `/sessions/${id}/messages`, {
      request_id: request, text, retry: { after_run_id: afterRun },
    });
  }

  /** @returns {Promise<{level: string, ceiling: string, levels: {id: string, summary: string}[]}>} */
  autonomy(id = null) {
    return this.#call('GET', id == null ? '/autonomy' : `/sessions/${id}/autonomy`);
  }

  /** Reads how long completed chats are kept, or saves a new choice. */
  historyCleanup(delete_after = null) {
    return this.#call(delete_after ? 'POST' : 'GET', '/history/cleanup', delete_after ? { request_id: requestId(), delete_after } : undefined);
  }

  /** @param {number} id @param {string} question @param {AbortSignal} signal */
  askAside(id, question, signal) {
    return this.#call('POST', `/sessions/${id}/ask`, { question }, signal);
  }

  /** @param {number} id @param {string} title */
  renameSession(id, title) {
    return this.#call('POST', `/sessions/${id}/title`, { request_id: requestId(), title });
  }

  /** @param {number} id @param {string} work_mode */
  setWorkMode(id, work_mode) {
    return this.#call('POST', `/sessions/${id}/work-mode`, { request_id: requestId(), work_mode });
  }

  /** @param {string} level */
  setAutonomy(level, id = null) {
    return this.#call('POST', id == null ? '/autonomy' : `/sessions/${id}/autonomy`, { request_id: requestId(), level });
  }

  /** @param {number} id @returns {Promise<{goal: any, elapsed_ms: number|null}>} */
  goalStatus(id) {
    return this.#call('GET', `/sessions/${id}/goal`);
  }

  /**
   * @param {number} id
   * @param {'pause'|'resume'|'clear'|'set'} action
   * @param {string} [objective]
   */
  goal(id, action, objective) {
    const body = { request_id: requestId(), action };
    if (action === 'set') body.objective = objective;
    return this.#call('POST', `/sessions/${id}/goal`, body);
  }

  /**
   * @param {number} id
   * @param {number} promptId
   * @param {string} runId
   * @param {object} answer
   */
  answer(id, promptId, runId, answer) {
    return this.#call('POST', `/sessions/${id}/interactions/${promptId}/responses`, {
      request_id: requestId(),
      run_id: runId,
      answer,
    });
  }

  /**
   * Opens the event stream. Fetch streaming, not EventSource, because the
   * stream needs the Authorization header.
   * @param {number} id
   * @param {{lastEventId?: string|null, signal?: AbortSignal}} options
   */
  async events(id, { lastEventId = null, signal } = {}) {
    const headers = { Accept: 'text/event-stream' };
    if (lastEventId) headers['Last-Event-ID'] = lastEventId;
    const response = await this.#request(`/sessions/${id}/events`, {headers, signal});
    if (!response.body) throw new ApiError(response.status, 'incomplete_response');
    return response.body;
  }
}
