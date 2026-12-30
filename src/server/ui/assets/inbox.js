import { liveRegion } from './dom.js';
// Approvals inbox (SPEC §5.1): every prompt waiting across agents, oldest
// first, answerable from Mission control. Each answer is bound to the run
// that asked and goes through the same endpoint as the console's cards;
// there is no approve-all.

import { el, renderPrompt, sessionTitle, toolAction } from './view.js';
import { entryKey } from './responses.js';
export { entryKey };

export { InboxState, pendingCount, needsInbox } from './inbox-state.js';

/**
 * @typedef {{ runId: string|null, pending: any[] }} Waiting prompts of one loaded session
 * @typedef {{ key: string, sessionId: number, title: string, runId: string|null, request: any, seenAt: number }} Entry
 */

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
    this.status = liveRegion('status', 'div', 'inbox-status');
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
    this.count.textContent = String(entries.length || '');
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
