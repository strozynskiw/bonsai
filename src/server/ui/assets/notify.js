// Opt-in Web Notifications (SPEC §4.4).
//
// - Fire only while this tab is hidden: a visible page already shows it.
// - The text names the session, never the command or question: it may show
//   on a lock screen.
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
 * @typedef {{ id: number, kind: 'approval'|'question'|'done'|'failed', key: string }} Alert
 */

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
    if (!old || s.id === skip) continue;
    const pending = s.pending_interactions ?? 0;
    const questions = Math.min(pending, s.pending_questions ?? 0);
    const oldQuestions = Math.min(old.pending_interactions ?? 0, old.pending_questions ?? 0);
    if (questions > oldQuestions) {
      alerts.push({ id: s.id, kind: 'question', key: `${s.id}:question:${questions}:${s.updated_at_ms}` });
    }
    if (pending - questions > (old.pending_interactions ?? 0) - oldQuestions) {
      alerts.push({ id: s.id, kind: 'approval', key: `${s.id}:approval:${pending - questions}:${s.updated_at_ms}` });
    }
    if (old.working && !s.working && !pending) {
      const failed = (s.completion_status != null && s.completion_status !== 'completed') || ['blocked', 'budget-limited', 'usage-limited'].includes(s.goal_state);
      alerts.push({ id: s.id, kind: failed ? 'failed' : 'done', key: `${s.id}:end:${s.updated_at_ms}` });
    }
  }
  return alerts;
}

/**
 * What changed in the open session between two renders: new pending
 * requests (by id), or the run ending.
 * `outcome` is the status of the newest completion report, if any.
 * @param {{ id: number, pending: string[], running: boolean }|null} prev
 * @param {{ id: number, pending: {request_id: string, kind: string}[], running: boolean, outcome: string|null }} next
 * @returns {Alert[]}
 */
export function sessionAlerts(prev, next) {
  if (!prev || prev.id !== next.id) return [];
  /** @type {Alert[]} */
  const alerts = [];
  for (const request of next.pending) {
    if (prev.pending.includes(request.request_id)) continue;
    alerts.push({ id: next.id, kind: request.kind === 'question' ? 'question' : 'approval', key: `${next.id}:${request.request_id}` });
  }
  if (prev.running && !next.running && !next.pending.length) {
    const failed = !!next.outcome && next.outcome !== 'completed';
    alerts.push({ id: next.id, kind: failed ? 'failed' : 'done', key: `${next.id}:end:${Date.now()}` });
  }
  return alerts;
}

const TEXT = {
  approval: 'needs your approval',
  question: 'has a question for you',
  done: 'finished',
  failed: 'stopped without finishing',
};

/** @param {Alert} alert @param {string} title */
export function alertText(alert, title) {
  return `${title} ${TEXT[alert.kind]}`;
}

export class Notifier {
  /** @type {Set<string>} */ #sent = new Set();

  /** @param {{ open: (id: number) => void, title: (id: number) => string }} hooks */
  constructor(hooks) {
    this.hooks = hooks;
  }

  get supported() {
    return typeof Notification !== 'undefined';
  }

  /** On only when the user opted in here and the browser allows it. */
  get enabled() {
    try { return this.supported && Notification.permission === 'granted' && localStorage.getItem(PREF_KEY) === 'on'; }
    catch { return false; }
  }

  get blocked() {
    return this.supported && Notification.permission === 'denied';
  }

  get kinds() { return readNotificationKinds(); }

  setKind(kind, enabled) { return saveNotificationKind(kind, enabled); }

  /** Must run from a click: browsers only ask in response to a gesture. */
  async toggle() {
    if (!this.supported) return false;
    if (this.enabled) {
      localStorage.removeItem(PREF_KEY);
      return false;
    }
    const permission = Notification.permission === 'default' ? await Notification.requestPermission() : Notification.permission;
    if (permission !== 'granted') return false;
    localStorage.setItem(PREF_KEY, 'on');
    return true;
  }

  /** @param {Alert[]} alerts */
  fire(alerts) {
    if (!alerts.length || !this.enabled || !document.hidden) return;
    const kinds = this.kinds;
    for (const alert of alerts) {
      if (!kinds[alert.kind]) continue;
      if (this.#sent.has(alert.key)) continue;
      // Some webviews expose Notification but reject its constructor.
      // A platform alert must never prevent session updates reaching chat.
      let notification;
      try {
        notification = new Notification('bonsai', {
          body: alertText(alert, this.hooks.title(alert.id)),
          tag: `bonsai-${alert.id}`,
          silent: alert.kind === 'done',
        });
      } catch { continue; }
      this.#sent.add(alert.key);
      notification.onclick = () => {
        window.focus();
        notification.close();
        this.hooks.open(alert.id);
      };
    }
  }
}
