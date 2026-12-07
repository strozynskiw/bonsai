// Approvals inbox (SPEC §5.1): every prompt waiting across agents, oldest
// first, answerable from Mission control. Each answer is bound to the run
// that asked and goes through the same endpoint as the console's cards;
// there is no approve-all.

import { el, renderPrompt, sessionTitle, toolAction } from './view.js';

/**
 * @typedef {{ runId: string|null, pending: any[] }} Waiting prompts of one loaded session
 * @typedef {{ key: string, sessionId: number, title: string, runId: string|null, request: any, seenAt: number }} Entry
 */

/** Stable identity of one prompt across refreshes. */
export function entryKey(sessionId, request) {
  return `${sessionId}:${request.request_id}`;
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
      const key = entryKey(sessionId, request);
      if (!seen.has(key)) seen.set(key, now);
      entries.push({ key, sessionId, title: titles.get(sessionId) ?? sessionTitle({ id: sessionId }), runId, request, seenAt: seen.get(key) ?? now });
    }
  }
  // Forget prompts that are gone, so the map does not grow without bound.
  const live = new Set(entries.map((e) => e.key));
  for (const key of seen.keys()) if (!live.has(key)) seen.delete(key);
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
   * @param {{ answer: (entry: Entry, value: any) => Promise<void>, open: (id: number) => void }} hooks
   */
  constructor(root, hooks) {
    this.root = root;
    this.hooks = hooks;
    const head = el('h2', 'label');
    this.count = el('span', 'inbox-count');
    head.append(el('span', '', 'Needs you'), this.count);
    this.list = el('div', 'inbox-list');
    this.list.setAttribute('aria-live', 'polite');
    this.empty = el('p', 'meta inbox-empty', 'Nothing needs you.');
    const foot = el('p', 'meta inbox-foot', 'No approve-all. Each answer is bound to its run and consumed once.');
    root.replaceChildren(head, this.empty, this.list, foot);
    /** Cards by entry key, kept across renders so focus and state survive. @type {Map<string, {node: HTMLElement, age: HTMLElement}>} */
    this.cards = new Map();
  }

  /** The cards, in order, for [ and ] focus stepping. */
  get cardNodes() {
    return [...this.list.children];
  }

  /** @param {Entry[]} entries @param {number} [now] */
  render(entries, now = Date.now()) {
    this.count.textContent = entries.length ? `${entries.length} pending` : '';
    this.empty.hidden = entries.length > 0;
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
      card.age.textContent = ageLabel(now - entry.seenAt);
      const expected = previous ? previous.nextSibling : this.list.firstChild;
      if (expected !== card.node) this.list.insertBefore(card.node, expected);
      previous = card.node;
    }
  }

  /** @param {Entry} entry */
  #card(entry) {
    const node = renderPrompt(entry.request, (_request, value) => this.hooks.answer(entry, value));
    node.classList.add('inbox-card');
    const source = el('div', 'inbox-source');
    const open = el('button', 'inbox-session', `${entry.title} · ${promptKind(entry.request)}`);
    open.type = 'button';
    open.title = `Open ${entry.title}`;
    open.addEventListener('click', () => this.hooks.open(entry.sessionId));
    const age = el('span', 'meta mono');
    source.append(open, age);
    node.prepend(source);
    return { node, age };
  }
}
