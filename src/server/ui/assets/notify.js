// Opt-in Web Notifications (SPEC §4.4).
//
// - Fire only while this tab is hidden: a visible page already shows it.
// - The text names the session, never the command or question: it may show
//   on a lock screen.
// - A click focuses the page and opens the agent; nothing is answered from a
//   notification.

const PREF_KEY = 'bonsai.notify';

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
    if (pending > (old.pending_interactions ?? 0)) {
      alerts.push({ id: s.id, kind: 'approval', key: `${s.id}:pending:${pending}:${s.updated_at_ms}` });
    } else if (old.working && !s.working && !pending) {
      const failed = s.goal_state === 'blocked' || s.goal_state === 'budget-limited' || s.goal_state === 'usage-limited';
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
    return this.supported && Notification.permission === 'granted' && localStorage.getItem(PREF_KEY) === 'on';
  }

  get blocked() {
    return this.supported && Notification.permission === 'denied';
  }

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
    for (const alert of alerts) {
      if (this.#sent.has(alert.key)) continue;
      this.#sent.add(alert.key);
      const notification = new Notification('bonsai', {
        body: alertText(alert, this.hooks.title(alert.id)),
        tag: `bonsai-${alert.id}`,
        silent: alert.kind === 'done',
      });
      notification.onclick = () => {
        window.focus();
        notification.close();
        this.hooks.open(alert.id);
      };
    }
  }
}
