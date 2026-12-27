// Thin client for the experimental server API (docs/server.md).
// The token lives only in this object; it is never written to storage.

const PREFIX = '/api/experimental/v0';
const VERSION = 'experimental-v0';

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
  #planRequests = new Map();
  #messageRequests = new Map();

  /** @param {string} token */
  constructor(token) {
    this.#token = token;
  }

  /** @returns {Record<string, string>} */
  #headers(extra = {}) {
    return { Authorization: `Bearer ${this.#token}`, ...extra };
  }

  /**
   * @param {string} method
   * @param {string} path
   * @param {object} [body]
   */
  async #call(method, path, body, signal) {
    const response = await fetch(PREFIX + path, {
      method,
      headers: this.#headers(body ? { 'Content-Type': 'application/json' } : {}),
      body: body ? JSON.stringify(body) : undefined,
      cache: 'no-store',
      redirect: 'error',
      signal,
    });
    if (response.headers.get('bonsai-api-version') !== VERSION) {
      throw new ApiError(response.status, 'api_version_mismatch');
    }
    const data = await response.json().catch(() => null);
    if (!response.ok) {
      throw new ApiError(response.status, data?.error?.code ?? `http_${response.status}`, data?.error?.message);
    }
    return data;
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
  openSavedPlan(id) { return this.#planMutation(`open:${id}`, `/plans/${id}/open`, {}); }
  savePlan(id, revision) { return this.#planMutation(`save:${id}:${revision}`, `/sessions/${id}/plan/save`, { revision }); }
  splitGoal(id, goal) { return this.#planMutation(`split:${id}:${goal}`, `/sessions/${id}/plan/split`, { goal }); }
  commentPlan(id, comment) { return this.#planMutation(`comment:${id}:${JSON.stringify(comment)}`, `/sessions/${id}/plan/comments`, { comment }); }
  fixReview(id, comments) { return this.#planMutation(`fix:${id}:${JSON.stringify(comments)}`, `/sessions/${id}/review/fixes`, { comments }); }
  askReview(id, questions) { return this.#planMutation(`ask:${id}:${JSON.stringify(questions)}`, `/sessions/${id}/review/questions`, { questions }); }

  /**
   * A lost response retries the same admitted request, never a new copy.
   * @param {boolean} [refusable] a 409 is the answer, so trying again is a new request
   */
  async #planMutation(key, path, body, refusable = false) {
    const request = this.#planRequests.get(key) ?? requestId();
    this.#planRequests.set(key, request);
    try {
      const result = await this.#call('POST', path, { request_id: request, ...body });
      this.#planRequests.delete(key);
      return result;
    } catch (e) {
      if (e.status && e.status < 500 && (refusable || e.status !== 409)) this.#planRequests.delete(key);
      throw e;
    }
  }

  /** @param {number} id */
  session(id, offset = 0, limit = 100) {
    return this.#call('GET', `/sessions/${id}?offset=${offset}&limit=${limit}`);
  }

  inspection(session, id) {
    return this.#call('GET', `/sessions/${session}/inspections/${encodeURIComponent(id)}`);
  }

  /** Chats whose messages hold the text. @param {string} query */
  searchChats(query, signal) {
    return this.#call('GET', '/sessions/search?q=' + encodeURIComponent(query), null, signal);
  }

  mentions(id, query, signal) {
    return this.#call('GET', '/sessions/' + id + '/mentions?q=' + encodeURIComponent(query), null, signal);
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
  createSession(selection = null, autonomy = null) {
    return this.#planMutation(`create:${JSON.stringify([selection, autonomy])}`, '/sessions', { ...(selection ?? {}), ...(autonomy == null ? {} : { autonomy }) });
  }

  deleteHistory(sessions, project) {
    return this.#call('DELETE', '/sessions', { request_id: requestId(), sessions, project });
  }

  queueStart(id, spec) {
    return this.#planMutation(`queue:${id}:${JSON.stringify(spec)}`, `/sessions/${id}/queue`, spec);
  }
  releaseStart(id, queueId, maxAutonomy) {
    return this.#planMutation(`release:${queueId}:${maxAutonomy}`, `/sessions/${id}/queue/release`, {queue_id: queueId, max_autonomy: maxAutonomy});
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
    return this.#planMutation(`finish:${id}:${JSON.stringify(request)}`, `/sessions/${id}/finish`, request, true);
  }

  /**
   * Runs the project's own test or build commands once and reports them.
   * @param {number} id
   * @param {'test'|'build'|null} kind null: the tests, or the build without tests
   */
  runChecks(id, kind = null) {
    return this.#planMutation(`checks:${id}:${kind}`, `/sessions/${id}/checks`, kind ? { kind } : {}, true);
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
    return this.#planMutation(`publish:${id}:${JSON.stringify(request)}`, `/sessions/${id}/publish`, request, true);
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
    return this.#planMutation(`conflicts:${id}:${JSON.stringify(request)}`, `/sessions/${id}/worktree/conflicts`, request, true);
  }

  /**
   * The whole transcript as a file to download.
   * @param {number} id
   * @param {'markdown'|'json'} format
   * @returns {Promise<{blob: Blob, name: string}>}
   */
  async exportSession(id, format) {
    const response = await fetch(`${PREFIX}/sessions/${id}/export?format=${format}`, {
      headers: this.#headers(),
      cache: 'no-store',
      redirect: 'error',
    });
    if (!response.ok) {
      const data = await response.json().catch(() => null);
      throw new ApiError(response.status, data?.error?.code ?? `http_${response.status}`, data?.error?.message);
    }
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
        ...(images.length ? {images:images.map(image => ({name:image.name,mime_type:image.mimeType,data_base64:image.data}))} : {}),
        ...(maxAutonomy == null ? {} : {max_autonomy:maxAutonomy})});
      if (this.#messageRequests.get(id) === pending) this.#messageRequests.delete(id);
      return result;
    } catch (error) {
      if (error.status && error.status < 500 && error.status !== 409 && this.#messageRequests.get(id) === pending) this.#messageRequests.delete(id);
      throw error;
    }
  }

  /** Fetch image bytes without putting a bearer token in an image URL. */
  async image(session, id, original = false, signal) {
    if (!/^[a-f0-9]{64}$/.test(id)) throw new ApiError(400, 'invalid_image_id');
    const response = await fetch(PREFIX + `/sessions/${session}/images/${id}${original ? '?original=true' : ''}`, {
      headers: this.#headers(), cache: 'no-store', redirect: 'error', signal,
    });
    if (response.headers.get('bonsai-api-version') !== VERSION) throw new ApiError(response.status, 'api_version_mismatch');
    if (!response.ok) throw new ApiError(response.status, 'image_unavailable');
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
    const headers = this.#headers({ Accept: 'text/event-stream' });
    if (lastEventId) headers['Last-Event-ID'] = lastEventId;
    const response = await fetch(`${PREFIX}/sessions/${id}/events`, {
      headers,
      signal,
      cache: 'no-store',
      redirect: 'error',
    });
    if (!response.ok || !response.body) {
      const data = await response.json().catch(() => null);
      throw new ApiError(response.status, data?.error?.code ?? `http_${response.status}`, data?.error?.message);
    }
    return response.body;
  }
}
