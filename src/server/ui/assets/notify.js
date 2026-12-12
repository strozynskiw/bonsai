// Opt-in browser and native desktop alerts (SPEC §4.4).
//
// - Browsers notify while hidden. Desktop also covers background sessions.
// - Use only the session number on the lock screen. Titles can include
//   workspace paths or text from a task.
// - A click focuses the page and opens the agent; nothing is answered from a
//   notification.

const PREF_KEY = 'bonsai.notify';
const KINDS_KEY = 'bonsai.notify.kinds';
export const NOTIFICATION_KINDS = [
  ['approval', 'Approvals', 'An agent needs permission to continue'],
  ['question', 'Questions', 'An agent asks you to choose'],
  ['done', 'Finished runs', 'A run finishes successfully'],
  ['failed', 'Stopped runs', 'A run fails, is blocked or is interrupted'],
];

/** Older opt-ins keep all four event kinds; unknown keys never become kinds. */
export function notificationKinds(value) {
  return Object.fromEntries(NOTIFICATION_KINDS.map(([kind]) => [kind, value?.[kind] !== false]));
}

export function readNotificationKinds(storage) {
  try { return notificationKinds(JSON.parse((storage ?? localStorage).getItem(KINDS_KEY) ?? 'null')); }
  catch { return notificationKinds(null); }
}

export function saveNotificationKind(kind, enabled, storage = localStorage) {
  if (!NOTIFICATION_KINDS.some(([id]) => id === kind) || typeof enabled !== 'boolean') throw new TypeError('Unknown notification choice');
  const kinds = readNotificationKinds(storage);
  kinds[kind] = enabled;
  storage.setItem(KINDS_KEY, JSON.stringify(kinds));
  return kinds;
}

/**
 * @typedef {{ run_id: string, request_id: number }} PromptTarget
 * @typedef {{ id: number, kind: 'approval'|'question'|'done'|'failed', key: string, target?: PromptTarget }} Alert
 */

// Use the same identity across polling, live events and notification clicks.
// Request numbers alone can be reused after a session is reloaded.
function promptAlert(id, run, request) {
  const kind = request.kind === 'question' ? 'question' : 'approval';
  return { id, kind, key: `${id}:${run}:${request.request_id}`,
    target: run ? { run_id: run, request_id: request.request_id } : undefined };
}

/** Use the same key for the stream and session list, even after switching chats.
 * @returns {Alert}
 */
function endAlert(id, run, status) {
  return { id, kind: status && status !== 'completed' ? 'failed' : 'done', key: `${id}:end:${run}` };
}

/** A stale alert must never select a different waiting request. */
export function promptIndex(session, target) {
  if (!target) return 0;
  if (target.run_id !== session.runId) return -1;
  return session.pending.findIndex(p => p.request_id === target.request_id);
}

/** Only the live session or a complete poll can confirm a request closed.
 * A legacy count alone cannot identify a particular pending request. */
function stillWaiting({id, target}, listed, live) {
  if (!target) return null;
  if (live?.id === id) return promptIndex(live, target) >= 0;
  if (!listed) return null;
  const row = listed.get(id);
  if (!row || row.pending_interactions === 0) return false;
  return row.pending_requests?.some(p => p.run_id === target.run_id && p.request_id === target.request_id) ?? null;
}

/**
 * What changed between two session-list polls that is worth a notification:
 * a session gained pending prompts, or stopped working. `skip` is the open
 * session, whose stream reports the same things sooner.
 * @param {any[]|null} prev
 * @param {any[]} next
 * @param {number|null|undefined} skip
 * @returns {Alert[]}
 */
export function listAlerts(prev, next, skip) {
  if (!prev) return [];
  const before = new Map(prev.map((s) => [s.id, s]));
  /** @type {Alert[]} */
  const alerts = [];
  for (const s of next) {
    const old = before.get(s.id);
    if (s.id === skip) continue;
    const pending = s.pending_interactions ?? 0;
    if (s.pending_requests) {
      for (const request of s.pending_requests) {
        if (!request.run_id || old?.pending_requests?.some(p =>
          p.request_id === request.request_id && p.run_id === request.run_id)) continue;
        alerts.push(promptAlert(s.id, request.run_id, request));
      }
    }
    // A turn may have started and finished between polls. The saved
    // completion status alone can also belong to a previous run.
    const end = s.last_finished;
    if (end && !pending && end.run_id !== old?.last_finished?.run_id) {
      alerts.push(endAlert(s.id, end.run_id, end.status));
    }
    if (!old) continue;
    // Older servers only publish aggregate prompt counts.
    const questions = Math.min(pending, s.pending_questions ?? 0);
    const oldQuestions = Math.min(old.pending_interactions ?? 0, old.pending_questions ?? 0);
    if (!s.pending_requests && questions > oldQuestions) {
      alerts.push({ id: s.id, kind: 'question', key: `${s.id}:question:${questions}:${s.updated_at_ms}` });
    }
    if (!s.pending_requests && pending - questions > (old.pending_interactions ?? 0) - oldQuestions) {
      alerts.push({ id: s.id, kind: 'approval', key: `${s.id}:approval:${pending - questions}:${s.updated_at_ms}` });
    }
    if ((!('last_finished' in s) || (!old.loaded && !s.loaded)) && old.working && !s.working && !pending) {
      const blocked = ['blocked', 'budget-limited', 'usage-limited'].includes(s.goal_state);
      alerts.push(endAlert(s.id, s.updated_at_ms, blocked ? 'blocked' : s.completion_status));
    }
  }
  return alerts;
}

/**
 * What changed in the open session between two renders: new pending
 * requests (by id), or the run ending.
 * `outcome` is the status of the newest completion report, if any.
 * @param {{ id: number, runId: string|null, pending: number[], running: boolean }|null} prev
 * @param {{ id: number, runId: string|null, pending: {request_id: number, kind: string}[], running: boolean, outcome: string|null }} next
 * @returns {Alert[]}
 */
export function sessionAlerts(prev, next) {
  if (!prev || prev.id !== next.id) return [];
  /** @type {Alert[]} */
  const alerts = [];
  for (const request of next.pending) {
    if (prev.runId === next.runId && prev.pending.includes(request.request_id)) continue;
    alerts.push(promptAlert(next.id, next.runId, request));
  }
  if (prev.running && !next.running && !next.pending.length) {
    alerts.push(endAlert(next.id, next.runId ?? Date.now(), next.outcome));
  }
  return alerts;
}

const TEXT = {
  approval: 'needs your approval',
  question: 'has a question for you',
  done: 'finished',
  failed: 'stopped without finishing',
};

/** @param {Alert} alert */
export function alertText(alert) {
  return `Session ${alert.id} ${TEXT[alert.kind]}`;
}

// Only the desktop shell injects this bridge, scoped to its own server origin.
export const desktop = /** @type {any} */ (globalThis).__BONSAI_DESKTOP__;

export class Notifier {
  /** @type {Set<string>} */ #sent = new Set();
  /** @type {Map<Notification, Alert>} */ #prompts = new Map();

  /** @param {{ open: (id: number, target?: PromptTarget) => void }} hooks */
  constructor(hooks, native = desktop) {
    this.hooks = hooks;
    this.native = native;
    if (native) {
      native.open = hooks.open;
      // Read on every navigation: the window may have been reloaded since
      // the previous preference change.
      this.ready = native.send({ type: 'load' }).then(prefs => { native.prefs = prefs; });
      this.ready.catch(() => {});
    }
  }

  // A poll cannot withdraw a banner created while that poll was in flight.
  beforeRefresh() {
    const previous = [...this.#prompts.keys()];
    return (sessions, live) => {
      if (!previous.length) return;
      const listed = new Map(sessions.map(s => [s.id, s]));
      for (const banner of previous) {
        const alert = this.#prompts.get(banner);
        if (alert && stillWaiting(alert, listed, live) === false) this.#dismiss(banner);
      }
    };
  }

  reconcileLive(live) {
    for (const [banner, alert] of this.#prompts) {
      if (stillWaiting(alert, null, live) === false) this.#dismiss(banner);
    }
  }

  reconcilePreferences() {
    if (!this.#prompts.size) return;
    const enabled = this.enabled, kinds = this.kinds;
    for (const [banner, alert] of this.#prompts) {
      if (!enabled || !kinds[alert.kind]) this.#dismiss(banner);
    }
  }

  #dismiss(banner) {
    this.#prompts.delete(banner);
    try { banner.close(); } catch { /* Some webviews only support showing alerts. */ }
  }

  // The tray counts sessions, while the in-app inbox counts prompts.
  // Live stream state wins over the last poll, including a cleared prompt.
  waiting(sessions, live) {
    if (!this.native) return;
    const ids = new Set();
    if (live?.pending.length) ids.add(live.id);
    for (const s of sessions) {
      if (s.id !== live?.id && s.pending_interactions > 0) ids.add(s.id);
    }
    const first = ids.values().next().value ?? null;
    const key = ids.size + ':' + first;
    if (key === this.lastWaiting) return;
    this.lastWaiting = key;
    this.native.send({ type: 'waiting', count: ids.size, first }).catch(() => { this.lastWaiting = ''; });
  }

  configure(update) {
    const save = this.ready.then(async () => {
      const prefs = { enabled: this.enabled, kinds: this.kinds };
      update(prefs);
      await this.native.send({ type: 'configure', prefs });
      this.native.prefs = prefs;
      return prefs.enabled;
    });
    this.ready = save.catch(() => {});
    return save;
  }

  get supported() {
    return !!this.native || typeof Notification !== 'undefined';
  }

  /** On only when the user opted in here and the browser allows it. */
  get enabled() {
    if (this.native) return !!this.native.prefs?.enabled;
    try { return this.supported && Notification.permission === 'granted' && localStorage.getItem(PREF_KEY) === 'on'; }
    catch { return false; }
  }

  get blocked() {
    return !this.native && this.supported && Notification.permission === 'denied';
  }

  get kinds() { return this.native ? notificationKinds(this.native.prefs?.kinds) : readNotificationKinds(); }

  setKind(kind, enabled) {
    if (this.native) return this.configure(prefs => { prefs.kinds[kind] = enabled; });
    const saved = saveNotificationKind(kind, enabled);
    this.reconcilePreferences();
    return saved;
  }

  /** A test needs an existing opt-in. It never navigates or asks for permission. */
  async test() {
    if (!this.enabled || this.busy) throw 'Turn on Desktop alerts first.';
    if (this.native) {
      if (!this.native.testAlert) throw 'Update the desktop app to test alerts.';
      return this.native.send({ type: 'test' });
    }
    return new Promise((resolve, reject) => {
      const fail = () => reject('Could not show a test alert. Check browser and system notifications.');
      try {
        const test = new Notification('Bonsai', { body: 'This is a test alert from Bonsai.', tag: 'bonsai-test' });
        const timer = setTimeout(fail, 8000);
        test.onshow = () => { clearTimeout(timer); resolve(); };
        test.onerror = () => { clearTimeout(timer); fail(); };
      } catch { fail(); }
    });
  }

  /** Must run from a click: browsers only ask in response to a gesture. */
  async toggle() {
    if (this.busy) return this.enabled;
    this.busy = true;
    try {
      if (this.native) return await this.configure(prefs => { prefs.enabled = !prefs.enabled; });
      if (!this.supported) return false;
      if (this.enabled) {
        localStorage.removeItem(PREF_KEY);
        this.reconcilePreferences();
        return false;
      }
      const permission = Notification.permission === 'default' ? await Notification.requestPermission() : Notification.permission;
      if (permission !== 'granted') return false;
      localStorage.setItem(PREF_KEY, 'on');
      return true;
    } finally { this.busy = false; }
  }

  /** @param {Alert[]} alerts */
  fire(alerts, backgroundSession = false) {
    if (!alerts.length || !this.enabled) return;
    const quiet = !document.hidden && !(this.native && (backgroundSession || !document.hasFocus()));
    const kinds = this.kinds;
    for (const alert of alerts) {
      if (!kinds[alert.kind]) continue;
      if (this.#sent.has(alert.key)) continue;
      if (this.#sent.size >= 512) this.#sent.delete(this.#sent.values().next().value);
      if (quiet) {
        // A delayed poll must not replay an event seen in the foreground.
        // Legacy aggregate counts lack a stable request identity.
        if (alert.target || alert.kind === 'done' || alert.kind === 'failed') this.#sent.add(alert.key);
        continue;
      }
      if (this.native) {
        this.#sent.add(alert.key);
        const event = { type: 'alert', id: alert.id, kind: alert.kind };
        if (this.native.promptTargets && alert.target) event.target = alert.target;
        this.native.send(event).catch(() => this.#sent.delete(alert.key));
        continue;
      }
      // Some webviews expose Notification but reject its constructor.
      // A platform alert must never prevent session updates reaching chat.
      let notification;
      try {
        notification = new Notification('bonsai', {
          body: alertText(alert),
          tag: `bonsai-${alert.target ? alert.key : alert.id}`,
          silent: alert.kind === 'done',
        });
      } catch { continue; }
      this.#sent.add(alert.key);
      if (alert.target) {
        this.#prompts.set(notification, alert);
        notification.onclose = notification.onerror = () => this.#prompts.delete(notification);
      }
      notification.onclick = () => {
        window.focus();
        this.#dismiss(notification);
        this.hooks.open(alert.id, alert.target);
      };
    }
  }
}
