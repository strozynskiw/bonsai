// Approvals inbox (SPEC §5.1): every prompt waiting across agents, oldest
// first, answerable from Mission control. Each answer is bound to the run
// that asked and goes through the same endpoint as the console's cards;
// there is no approve-all.

import { el, renderPrompt, sessionTitle, toolAction } from './view.js';
import { entryKey } from './responses.js';
export { entryKey };

/** The live stream replaces, rather than adds to, its last polled count.
 * Until the first snapshot, or while disconnected, keep using the list. */
export function pendingCount(sessions, live = null) {
  let total = live?.pending.length ?? 0;
  for (const row of sessions) {
    if (row.id !== live?.id) total += row.pending_interactions ?? 0;
  }
  return total;
}

/** In chat, step into the shared inbox when another agent needs attention. */
export function needsInbox(total, local, readOnly) {
  return total > 0 && (readOnly || total > local);
}

/**
 * @typedef {{ runId: string|null, pending: any[] }} Waiting prompts of one loaded session
 * @typedef {{ key: string, sessionId: number, title: string, runId: string|null, request: any, seenAt: number }} Entry
 */

/** Prompt fetches and answers can finish in either order. Only the current
 * refresh may publish, and a successful answer invalidates older snapshots. */
export class InboxState {
  constructor() {
    this.waiting = new Map();
    this.seen = new Map();
    this.generation = 0;
    this.initialized = false;
    this.loading = false;
    this.failed = 0;
    this.listFailed = false;
  }

  checkList() {
    this.generation += 1;
    // Cards from before leaving the board may already have been answered.
    this.waiting.clear();
    this.initialized = false;
    this.loading = false;
  }

  failList() {
    this.listFailed = true;
  }

  begin(sessions) {
    const ids = sessions.filter(session => session.pending_interactions > 0).map(session => session.id);
    const requestKey = JSON.stringify(sessions.filter(session => session.pending_interactions > 0)
      .map(session => [session.id, session.pending_requests ?? session.pending_interactions]).sort((a, b) => a[0] - b[0]));
    // Polling must not continually supersede a slow, still-useful fetch.
    if (this.loading && this.requestKey === requestKey) return null;
    this.requestKey = requestKey;
    const keep = new Set(ids);
    for (const id of this.waiting.keys()) if (!keep.has(id)) this.waiting.delete(id);
    // Retire resolved cards immediately, even if the next snapshot is slow
    // and a different prompt has taken its place in the count.
    for (const session of sessions) {
      const row = this.waiting.get(session.id);
      if (!row || !session.pending_requests) continue;
      row.pending = row.pending.filter(request => session.pending_requests.some(ref =>
        ref.run_id === row.runId && ref.request_id === request.request_id));
      if (!row.pending.length) this.waiting.delete(session.id);
    }
    this.initialized = true;
    this.loading = ids.length > 0;
    this.listFailed = false;
    if (!ids.length) this.failed = 0;
    return { generation: ++this.generation, ids };
  }

  finish(generation, results) {
    if (generation !== this.generation) return false;
    const waiting = new Map();
    let failed = 0;
    for (const [id, snapshot] of results) {
      if (!snapshot || (snapshot.pending?.length && !snapshot.run_id)) { failed += 1; continue; }
      if (snapshot.pending?.length) waiting.set(id, { runId: snapshot.run_id, pending: snapshot.pending });
    }
    this.waiting = waiting;
    this.failed = failed;
    this.loading = false;
    return true;
  }

  answered(entry) {
    this.generation += 1;
    this.loading = false;
    const waiting = this.waiting.get(entry.sessionId);
    if (waiting?.runId !== entry.runId) return;
    const pending = waiting.pending.filter(request => request.request_id !== entry.request.request_id);
    if (pending.length) this.waiting.set(entry.sessionId, { ...waiting, pending });
    else this.waiting.delete(entry.sessionId);
  }

  status(sessions) {
    if (this.listFailed) return { text: 'Could not check agents for waiting prompts.', retry: true, busy: this.loading };
    if (this.failed) return { text: `Could not load prompts from ${this.failed} agent${this.failed === 1 ? '' : 's'}.`, retry: true, busy: this.loading };
    const expected = pendingCount(sessions);
    const loaded = [...this.waiting.values()].reduce((count, session) => count + session.pending.length, 0);
    return { text: !this.initialized || expected > loaded ? 'Checking for waiting prompts…' : '', retry: false, busy: this.loading };
  }
}

/**
 * Flattens waiting prompts into inbox entries, oldest first. Prompts carry
 * no timestamp, so age is when this page first saw them (`seen`, which this
 * updates); ties keep session and prompt order.
 * @param {any[]} sessions the session list (for titles)
 * @param {Map<number, Waiting>} waiting prompts by session id
 * @param {Map<string, number>} seen first-seen time by entry key (updated)
 * @param {number} [now]
 * @returns {Entry[]}
 */
export function inboxEntries(sessions, waiting, seen, now = Date.now()) {
  const titles = new Map(sessions.map((s) => [s.id, sessionTitle(s)]));
  /** @type {Entry[]} */
  const entries = [];
  for (const [sessionId, { runId, pending }] of waiting) {
    for (const request of pending) {
      const key = entryKey(sessionId, request, runId);
      if (!seen.has(key)) seen.set(key, now);
      entries.push({ key, sessionId, title: titles.get(sessionId) ?? sessionTitle({ id: sessionId }), runId, request, seenAt: seen.get(key) ?? now });
    }
  }
  // A missing body is not evidence that a prompt closed. Keep its age while
  // the list still reports a waiting agent whose prompts we could not read.
  const live = new Set(entries.map((e) => e.key));
  const unavailable = new Set(sessions.filter(session => session.pending_interactions > 0 && !waiting.has(session.id)).map(session => session.id));
  for (const key of seen.keys()) if (!live.has(key) && !unavailable.has(Number(key.split(':')[0]))) seen.delete(key);
  return entries.sort((a, b) => a.seenAt - b.seenAt || a.sessionId - b.sessionId || Number(a.request.request_id) - Number(b.request.request_id));
}

/** The short kind shown after the session name: the tool, "question", … */
export function promptKind(request) {
  switch (request.kind) {
    case 'question':
      return 'question';
    case 'sandbox':
      return 'sandbox';
    case 'web_domain':
      return 'web';
    case 'extension':
      return request.server ?? 'extension';
    case 'hook_trust':
      return 'hook';
    default:
      return toolAction(request.command)?.tool ?? 'bash';
  }
}

/** "now", "12 s ago", "3 min ago", "2 h ago". */
export function ageLabel(ms) {
  const s = Math.floor(Math.max(0, ms) / 1000);
  if (s < 5) return 'now';
  if (s < 60) return `${s} s ago`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} min ago`;
  return `${Math.floor(m / 60)} h ago`;
}

export class InboxView {
  /**
   * @param {HTMLElement} root
   * @param {{ answer: (entry: Entry, value: any) => Promise<void>, open: (id: number, target: {run_id: string|null, request_id: number}) => void, retry: () => void }} hooks
   */
  constructor(root, hooks, responses) {
    this.root = root;
    this.responses = responses;
    root.tabIndex = -1;
    this.hooks = hooks;
    const head = el('h2', 'label');
    this.count = el('span', 'inbox-count');
    head.append(el('span', '', 'Needs you'), this.count);
    this.list = el('div', 'inbox-list');
    this.list.setAttribute('aria-live', 'polite');
    this.status = el('div', 'inbox-status');
    this.status.setAttribute('role', 'status');
    this.statusText = el('span', 'meta');
    this.retry = el('button', 'button', 'Retry');
    this.retry.setAttribute('aria-label', 'Retry loading waiting prompts');
    this.retry.addEventListener('click', hooks.retry);
    this.status.append(this.statusText, this.retry);
    root.replaceChildren(head, this.status, this.list);
    /** Cards by entry key, kept across renders so focus and state survive. @type {Map<string, {node: HTMLElement, age: HTMLElement, open: HTMLButtonElement}>} */
    this.cards = new Map();
  }

  /** The cards, in order, for [ and ] focus stepping. */
  get cardNodes() {
    return [...this.list.children];
  }

  showOnly(id) {
    let count = 0;
    for (const card of this.cardNodes) {
      card.hidden = id !== null && card.dataset.sessionId !== String(id);
      if (!card.hidden) count++;
    }
    this.root.hidden = !count && this.status.hidden;
  }

  /** Rebuild from the shared answers after reading a request in chat. */
  leave() {
    if (!this.cards.size) return;
    this.cards.clear();
    this.list.replaceChildren();
  }

  /** @param {Entry[]} entries @param {{text: string, retry: boolean, busy: boolean}} status @param {number} [now] */
  render(entries, status, now = Date.now()) {
    this.count.textContent = entries.length ? `${entries.length} pending` : '';
    this.statusText.textContent = status.text;
    this.status.hidden = !status.text;
    this.retry.hidden = !status.retry;
    this.retry.disabled = status.busy;
    // The board already shows the empty state. A failed or pending read
    // must keep its own visible status, even with no prompt cards.
    this.root.hidden = !entries.length && !status.text;
    const keep = new Set(entries.map((e) => e.key));
    for (const [key, card] of this.cards) {
      if (!keep.has(key)) {
        card.node.remove();
        this.cards.delete(key);
      }
    }
    let previous = null;
    for (const entry of entries) {
      let card = this.cards.get(entry.key);
      if (!card) {
        card = this.#card(entry);
        this.cards.set(entry.key, card);
      }
      card.open.textContent = `${entry.title} · ${promptKind(entry.request)}`;
      card.open.title = `Open ${entry.title}`;
      card.age.textContent = ageLabel(now - entry.seenAt);
      const expected = previous ? previous.nextSibling : this.list.firstChild;
      if (expected !== card.node) this.list.insertBefore(card.node, expected);
      previous = card.node;
    }
  }

  /** @param {Entry} entry */
  #card(entry) {
    const response = this.responses.get(entry.sessionId, entry.request, entry.runId);
    const node = renderPrompt(entry.request, (_request, value) => this.hooks.answer(entry, value), response);
    node.classList.add('inbox-card');
    node.dataset.sessionId = String(entry.sessionId);
    const source = el('div', 'inbox-source');
    const open = el('button', 'inbox-session', `${entry.title} · ${promptKind(entry.request)}`);
    open.title = `Open ${entry.title}`;
    open.addEventListener('click', () => this.hooks.open(entry.sessionId, { run_id: entry.runId, request_id: entry.request.request_id }));
    const age = el('span', 'meta mono');
    source.append(open, age);
    node.prepend(source);
    return { node, age, open };
  }
}
