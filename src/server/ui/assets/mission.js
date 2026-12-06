// Mission control (SPEC §5.1): spawn agents and see every one of them.
//
// This server runs one agent at a time (single-workspace mode), so a new
// agent started while the slot is busy is queued in this browser and started
// by the page when the slot frees up.

import { el, formatCost, sessionMeta, sessionTitle } from './view.js';

const DONE_WINDOW_MS = 24 * 60 * 60 * 1000;
const PAUSED = new Set(['paused', 'blocked', 'usage-limited', 'budget-limited']);
const QUEUE_KEY = 'bonsai.queue';
const BRIEFS_KEY = 'bonsai.briefs';
const BRIEFS_KEPT = 100;

/**
 * @typedef {{ id: number, text: string, goal: boolean, queued_at_ms: number }} QueuedAgent
 * @typedef {{ summary: any, column: 'running'|'needs'|'paused'|'done', queued: boolean, brief: string }} Card
 */

/**
 * Sorts sessions into the board's columns. Pending prompts beat everything
 * (Needs you), then a live run or a queued start (Running), then a stopped
 * goal (Paused · blocked); the rest is Done, newest first, and older than a
 * day only on request.
 * @param {any[]} sessions newest first
 * @param {QueuedAgent[]} queue
 * @param {Record<string, string>} briefs first messages by session id
 * @param {{ now?: number, showOlder?: boolean }} [options]
 */
export function boardColumns(sessions, queue, briefs, { now = Date.now(), showOlder = false } = {}) {
  const queued = new Map(queue.map((entry) => [entry.id, entry]));
  /** @type {Record<Card['column'], Card[]>} */
  const columns = { running: [], needs: [], paused: [], done: [] };
  let olderDone = 0;
  for (const summary of sessions) {
    const entry = queued.get(summary.id);
    const brief = entry?.text ?? briefs[summary.id] ?? '';
    /** @type {Card['column']} */
    let column;
    if (summary.pending_interactions > 0) column = 'needs';
    else if (summary.working || entry) column = 'running';
    else if (PAUSED.has(summary.goal_state)) column = 'paused';
    else column = 'done';
    if (column === 'done' && !showOlder && now - (summary.updated_at_ms ?? 0) > DONE_WINDOW_MS) {
      olderDone += 1;
      continue;
    }
    columns[column].push({ summary, column, queued: !!entry && !summary.working, brief });
  }
  // Live runs first, then queued in the order they will start.
  columns.running.sort((a, b) => Number(a.queued) - Number(b.queued) || (queued.get(a.summary.id)?.queued_at_ms ?? 0) - (queued.get(b.summary.id)?.queued_at_ms ?? 0));
  return { columns, olderDone };
}

/** The slot is busy while any session runs or waits on a prompt. */
export function slotBusy(sessions) {
  return sessions.some((summary) => summary.working || summary.pending_interactions > 0);
}

/** The queued agent to start next, or null while the slot is busy. */
export function nextToStart(sessions, queue) {
  if (!queue.length || slotBusy(sessions)) return null;
  return queue.reduce((first, entry) => (entry.queued_at_ms < first.queued_at_ms ? entry : first));
}

/** Drops queue entries whose session no longer exists or already ran. */
export function pruneQueue(queue, sessions) {
  const known = new Map(sessions.map((summary) => [summary.id, summary]));
  return queue.filter((entry) => {
    const summary = known.get(entry.id);
    return summary && !summary.working && summary.cost_micros === 0;
  });
}

// ------------------------------------------------------------ persistence

function readJson(key, fallback) {
  try {
    const value = JSON.parse(localStorage.getItem(key) ?? '');
    return value ?? fallback;
  } catch {
    return fallback;
  }
}

/** @returns {QueuedAgent[]} */
export function loadQueue() {
  const value = readJson(QUEUE_KEY, []);
  return Array.isArray(value) ? value.filter((entry) => Number.isInteger(entry?.id) && typeof entry.text === 'string') : [];
}

/** @param {QueuedAgent[]} queue */
export function saveQueue(queue) {
  localStorage.setItem(QUEUE_KEY, JSON.stringify(queue));
}

/** @returns {Record<string, string>} */
export function loadBriefs() {
  const value = readJson(BRIEFS_KEY, {});
  return value && typeof value === 'object' && !Array.isArray(value) ? value : {};
}

/** Remembers what an agent was asked to do, for its card. */
export function rememberBrief(id, text) {
  const briefs = loadBriefs();
  briefs[id] = text;
  const ids = Object.keys(briefs).map(Number).sort((a, b) => b - a);
  for (const old of ids.slice(BRIEFS_KEPT)) delete briefs[old];
  localStorage.setItem(BRIEFS_KEY, JSON.stringify(briefs));
}

// ------------------------------------------------------------------- view

const COLUMN_TITLES = { running: 'Running', needs: 'Needs you', paused: 'Paused · blocked', done: 'Done' };
const COLUMN_EMPTY = { running: 'Nothing running.', needs: 'Nothing needs you.', paused: 'Nothing paused.', done: 'Nothing finished today.' };

export class MissionView {
  /**
   * @param {HTMLElement} root
   * @param {{ spawn: (text: string, goal: boolean) => Promise<void>, open: (id: number) => void, unqueue: (id: number) => void, rerender: () => void, mac: boolean }} hooks
   */
  constructor(root, hooks) {
    this.root = root;
    this.hooks = hooks;
    this.showOlder = false;
    this.busy = false;
    this.key = '';
    this.#build();
  }

  #build() {
    const form = el('form', 'spawn');
    form.setAttribute('aria-label', 'New agent');
    const heading = el('h1', 'spawn-title', 'New agent');
    const text = /** @type {HTMLTextAreaElement} */ (el('textarea'));
    text.id = 'spawn-text';
    text.rows = 3;
    text.placeholder = 'What should the agent work on?';
    text.setAttribute('aria-label', 'What should the agent work on?');
    const goalLabel = el('label', 'spawn-goal');
    const goal = /** @type {HTMLInputElement} */ (el('input'));
    goal.type = 'checkbox';
    goal.id = 'spawn-goal';
    goalLabel.append(goal, el('span', '', 'Keep working until done'));
    goalLabel.title = 'Sets this as the session goal: the agent keeps going across runs until it is complete, blocked or out of budget.';
    const note = el('span', 'meta spawn-note');
    const error = el('span', 'spawn-error');
    error.setAttribute('role', 'alert');
    const start = /** @type {HTMLButtonElement} */ (el('button', 'button primary', 'Start'));
    start.type = 'submit';
    const actions = el('div', 'spawn-actions');
    actions.append(goalLabel, note, error, start);
    form.append(heading, text, actions);
    const submit = async () => {
      const value = text.value.trim();
      if (!value || start.disabled) return;
      start.disabled = true;
      error.textContent = '';
      try {
        await this.hooks.spawn(value, goal.checked);
        text.value = '';
      } catch (e) {
        error.textContent = `Not started: ${e.code ?? e.message}`;
      } finally {
        start.disabled = false;
        this.hooks.rerender();
      }
    };
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      submit();
    });
    text.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        submit();
      }
    });
    this.board = el('div', 'board');
    this.root.replaceChildren(form, this.board);
    this.text = text;
    this.start = start;
    this.note = note;
  }

  focus() {
    this.text.focus();
  }

  /**
   * @param {any[]} sessions
   * @param {QueuedAgent[]} queue
   * @param {number} [now]
   */
  render(sessions, queue, now = Date.now()) {
    const busy = slotBusy(sessions);
    const mod = this.hooks.mac ? '⌘' : 'Ctrl+';
    this.start.textContent = busy ? 'Queue' : 'Start';
    this.note.textContent = busy
      ? 'Another agent is running. This one starts when it finishes, while this page stays open.'
      : `${mod}↵ to start · opens the agent`;
    const briefs = loadBriefs();
    const key = JSON.stringify([sessions, queue, briefs, this.showOlder, Math.floor(now / 60000)]);
    if (key === this.key) return;
    this.key = key;
    const { columns, olderDone } = boardColumns(sessions, queue, briefs, { now, showOlder: this.showOlder });
    const nodes = ['running', 'needs', 'paused', 'done'].map((name) => {
      const column = el('section', `column ${name}`);
      column.setAttribute('aria-label', COLUMN_TITLES[name]);
      const cards = columns[name];
      column.append(el('h2', 'label', `${COLUMN_TITLES[name]}${cards.length ? ` · ${cards.length}` : ''}`));
      if (!cards.length) column.append(el('p', 'meta column-empty', COLUMN_EMPTY[name]));
      for (const card of cards) column.append(this.#card(card, now));
      if (name === 'done' && olderDone > 0) {
        const more = el('button', 'show-older', `Show ${olderDone} older`);
        more.type = 'button';
        more.addEventListener('click', () => {
          this.showOlder = true;
          this.hooks.rerender();
        });
        column.append(more);
      }
      return column;
    });
    this.board.replaceChildren(...nodes);
  }

  /** @param {Card} card */
  #card(card, now) {
    const { summary } = card;
    const node = el('article', `card${card.column === 'needs' ? ' attention' : ''}`);
    const open = el('button', 'card-open');
    open.type = 'button';
    const meta = card.queued ? { dot: '', tone: '', text: 'Queued' } : sessionMeta(summary, null, now);
    const head = el('div', 'card-head');
    head.append(el('span', `dot${meta.dot ? ` ${meta.dot}` : ''}`), el('span', 'card-title', sessionTitle(summary)), el('span', `meta-field${meta.tone ? ` ${meta.tone}` : ''}`, meta.text));
    open.append(head);
    if (card.brief) open.append(el('p', 'card-brief', card.brief));
    const foot = el('div', 'card-foot meta');
    const state = card.column === 'paused' ? summary.goal_state : card.column === 'needs' ? `${summary.pending_interactions} waiting` : summary.goal_state === 'complete' ? 'goal complete' : '';
    foot.append(el('span', '', state), el('span', 'mono', formatCost(summary.cost_micros ?? 0)));
    open.append(foot);
    open.addEventListener('click', () => this.hooks.open(summary.id));
    node.append(open);
    if (card.queued) {
      const cancel = el('button', 'card-cancel', 'Remove from queue');
      cancel.type = 'button';
      cancel.addEventListener('click', () => this.hooks.unqueue(summary.id));
      node.append(cancel);
    }
    return node;
  }
}
