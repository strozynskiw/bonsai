// Mission control (SPEC §5.1): spawn agents and see every one of them.
//
// The server runs several agents at once, up to its limit (`--agents`); one
// works in the checkout and the others each in their own Git worktree, whose
// changes are merged, kept as a branch, or discarded from their card. A new
// agent started while every slot is busy (or while the checkout is busy and
// cannot be isolated) is queued in this tab and started by the page when a
// slot frees up. The queue is tab-scoped (sessionStorage):
// a later server on the same port never inherits it, and nothing queued runs
// once its tab is gone. A queued agent never starts on its own at a higher
// autonomy level than the one it was queued at.

import { fillModelSelect, parseChoice } from './models.js';
import { el, formatCost, sessionMeta, sessionTitle } from './view.js';

const DONE_WINDOW_MS = 24 * 60 * 60 * 1000;
const PAUSED = new Set(['paused', 'blocked', 'usage-limited', 'budget-limited']);
const QUEUE_KEY = 'bonsai.queue';
const BRIEFS_KEY = 'bonsai.briefs';
const BRIEFS_KEPT = 100;
const LEVELS = ['ask', 'conservative', 'balanced', 'auto-accept', 'yolo'];

/**
 * @typedef {{ id: number, text: string, goal: boolean, queued_at_ms: number, level?: string }} QueuedAgent
 * @typedef {{ summary: any, column: 'running'|'needs'|'paused'|'done', queued: boolean, held: boolean, brief: string }} Card
 */

/**
 * Sorts sessions into the board's columns. Pending prompts beat everything
 * (Needs you), then a live run or a queued start (Running), then a stopped
 * goal (Paused · blocked); the rest is Done, newest first. Done cards older
 * than a day, and finished agents whose worktree was landed, fold under
 * "Show older" (BACKLOG #10).
 * @param {any[]} sessions newest first
 * @param {QueuedAgent[]} queue
 * @param {Record<string, string>} briefs first messages by session id
 * @param {{ now?: number, showOlder?: boolean, level?: string|null }} [options]
 */
export function boardColumns(sessions, queue, briefs, { now = Date.now(), showOlder = false, level = null } = {}) {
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
    if (column === 'done' && !showOlder && (summary.landed || now - (summary.updated_at_ms ?? 0) > DONE_WINDOW_MS)) {
      olderDone += 1;
      continue;
    }
    const queuedCard = !!entry && !summary.working;
    columns[column].push({ summary, column, queued: queuedCard, held: queuedCard && isHeld(entry, level), brief });
  }
  // Live runs first, then queued in the order they will start.
  columns.running.sort((a, b) => Number(a.queued) - Number(b.queued) || (queued.get(a.summary.id)?.queued_at_ms ?? 0) - (queued.get(b.summary.id)?.queued_at_ms ?? 0));
  return { columns, olderDone };
}

/**
 * True while every agent slot is taken by a session that runs or waits on
 * a prompt; idle loaded sessions make room on their own.
 * @param {any[]} sessions @param {number} [limit] the server's agent limit
 */
export function agentsBusy(sessions, limit = 1) {
  return sessions.filter((summary) => summary.working || summary.pending_interactions > 0).length >= limit;
}

/**
 * What became of a landed worktree, for its card.
 * @param {{outcome: string, branch?: string|null}|null|undefined} landed
 */
export function landedLabel(landed) {
  if (!landed) return '';
  if (landed.outcome === 'merged') return 'Merged into the checkout';
  if (landed.outcome === 'kept') return landed.branch ? `Kept as ${landed.branch}` : 'Kept as a branch';
  if (landed.outcome === 'discarded') return 'Worktree discarded';
  return '';
}

/** Unlanded work in a worktree that can be landed now (its agent is idle). */
export function landable(summary) {
  return !!summary.worktree && !summary.working && !(summary.pending_interactions > 0);
}

/**
 * True when autonomy was raised after the agent was queued: it then waits
 * for an explicit start instead of running unattended with more freedom
 * than the user saw. An unknown current level holds too.
 * @param {QueuedAgent} entry
 * @param {string|null|undefined} level
 */
export function isHeld(entry, level) {
  const now = LEVELS.indexOf(level ?? '');
  const then = LEVELS.indexOf(entry.level ?? 'ask');
  return now < 0 || then < 0 || now > then;
}

/**
 * The queued agent to start next, or null while the slot is busy or the
 * oldest entry is held. Order is kept: a held entry blocks the ones behind
 * it rather than letting them jump ahead.
 * @param {any[]} sessions
 * @param {QueuedAgent[]} queue
 * @param {string|null|undefined} level the server's current autonomy level
 */
export function nextToStart(sessions, queue, level, limit = 1) {
  if (!queue.length || agentsBusy(sessions, limit)) return null;
  const oldest = queue.reduce((first, entry) => (entry.queued_at_ms < first.queued_at_ms ? entry : first));
  return isHeld(oldest, level) ? null : oldest;
}

/**
 * Where a new agent runs (SPEC §5.6). `auto` is the server's default: the
 * checkout when it is free, its own worktree when another agent works there.
 */
export const ISOLATIONS = /** @type {const} */ ([
  ['auto', 'Auto', 'The checkout when it is free, otherwise its own worktree'],
  ['worktree', 'Own worktree', 'Always its own Git worktree; you merge, keep or discard its changes'],
  ['checkout', 'Checkout', 'Always the checkout; it waits while another agent works there'],
]);

/**
 * Which agent a new session starts with (SPEC §5.4): the coding agent, or
 * the read-only plan agent that drafts a plan on the canvas.
 */
export const MODES = /** @type {const} */ ([
  ['code', 'Code', 'The coding agent works on the task'],
  ['plan', 'Plan', 'A read-only plan agent drafts a plan on the canvas; you start coding from it'],
]);

/**
 * The resume options for an isolation choice; `auto` sends none.
 * @param {string|undefined} isolation
 * @returns {{isolation?: 'worktree'|'checkout'}}
 */
export function resumeOptions(isolation) {
  return isolation === 'worktree' || isolation === 'checkout' ? { isolation } : {};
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

function readJson(key, fallback, storage = localStorage) {
  try {
    const value = JSON.parse(storage.getItem(key) ?? '');
    return value ?? fallback;
  } catch {
    return fallback;
  }
}

/** @returns {QueuedAgent[]} */
export function loadQueue() {
  // Older builds kept the queue in localStorage; never resume those.
  localStorage.removeItem(QUEUE_KEY);
  const value = readJson(QUEUE_KEY, [], sessionStorage);
  return Array.isArray(value) ? value.filter((entry) => Number.isInteger(entry?.id) && typeof entry.text === 'string') : [];
}

/** @param {QueuedAgent[]} queue */
export function saveQueue(queue) {
  sessionStorage.setItem(QUEUE_KEY, JSON.stringify(queue));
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

/**
 * The card's state line (SPEC §5.1 "last activity"): what it waits on, why
 * it stopped, or how it ended. Empty when the column already says it.
 * @param {Card} card
 */
export function cardActivity(card) {
  const { summary } = card;
  if (card.held) return '';
  if (card.queued) return 'queued · starts when a slot frees';
  switch (card.column) {
    case 'needs': {
      const n = summary.pending_interactions;
      return `? waiting on you · ${n} prompt${n === 1 ? '' : 's'}`;
    }
    case 'paused':
      return summary.goal_state === 'paused' ? 'paused by you' : summary.goal_state;
    case 'running':
      return '▸ working';
    default:
      // The list only names unlanded worktrees.
      if (summary.worktree) return 'changes wait in its worktree';
      return summary.goal_state === 'complete' ? '✓ goal complete' : '';
  }
}

/** A model id without its provider path: `vendor/model` → `model`. */
export function modelLabel(model) {
  if (!model) return '';
  return String(model).split('/').pop() ?? '';
}

/**
 * Today's totals for the top bar: sessions active since local midnight and
 * what they cost. Unknown prices are counted, not summed.
 * @param {any[]} sessions @param {number} [now]
 */
export function todayUsage(sessions, now = Date.now()) {
  const midnight = new Date(now);
  midnight.setHours(0, 0, 0, 0);
  const today = sessions.filter((s) => (s.updated_at_ms ?? 0) >= midnight.getTime());
  const priced = today.filter((s) => typeof s.cost_micros === 'number' && s.cost_micros >= 0);
  const cost = priced.reduce((sum, s) => sum + s.cost_micros, 0);
  return { agents: today.length, cost_micros: priced.length || !today.length ? cost : null, unpriced: today.length - priced.length };
}

// ------------------------------------------------------------------- view

const COLUMN_TITLES = { running: 'Running', needs: 'Needs you', paused: 'Paused · blocked', done: 'Done' };
const COLUMN_EMPTY = { running: 'Nothing running.', needs: 'Nothing needs you.', paused: 'Nothing paused.', done: 'Nothing finished today.' };

export class MissionView {
  /**
   * @param {HTMLElement} root
   * @param {{ spawn: (text: string, goal: boolean, selection: {provider_id: string, model: string}|null) => Promise<void>, open: (id: number) => void, unqueue: (id: number) => void, release: (id: number) => void, rerender: () => void, mac: boolean }} hooks
   */
  constructor(root, hooks) {
    this.root = root;
    this.hooks = hooks;
    this.showOlder = false;
    this.busy = false;
    this.limit = 1;
    /** Sessions whose worktree is being landed. @type {Set<number>} */
    this.landing = new Set();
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
    const isolation = /** @type {HTMLSelectElement} */ (el('select', 'spawn-isolation'));
    isolation.setAttribute('aria-label', 'Where it runs');
    for (const [value, label, title] of ISOLATIONS) {
      const option = /** @type {HTMLOptionElement} */ (el('option', '', label));
      option.value = value;
      option.title = title;
      isolation.append(option);
    }
    const describe = () => {
      isolation.title = ISOLATIONS.find(([value]) => value === isolation.value)?.[2] ?? '';
    };
    isolation.addEventListener('change', describe);
    describe();
    const mode = /** @type {HTMLSelectElement} */ (el('select', 'spawn-mode'));
    mode.setAttribute('aria-label', 'Agent');
    for (const [value, label, title] of MODES) {
      const option = /** @type {HTMLOptionElement} */ (el('option', '', label));
      option.value = value;
      option.title = title;
      mode.append(option);
    }
    const describeMode = () => {
      mode.title = MODES.find(([value]) => value === mode.value)?.[2] ?? '';
    };
    mode.addEventListener('change', describeMode);
    describeMode();
    const model = /** @type {HTMLSelectElement} */ (el('select', 'spawn-model'));
    model.setAttribute('aria-label', 'Model');
    model.hidden = true;
    const note = el('span', 'meta spawn-note');
    const error = el('span', 'spawn-error');
    error.setAttribute('role', 'alert');
    const start = /** @type {HTMLButtonElement} */ (el('button', 'button primary', 'Start'));
    start.type = 'submit';
    const actions = el('div', 'spawn-actions');
    actions.append(goalLabel, mode, isolation, model, note, error, start);
    form.append(heading, text, actions);
    const submit = async () => {
      const value = text.value.trim();
      if (!value || start.disabled) return;
      start.disabled = true;
      error.textContent = '';
      try {
        await this.hooks.spawn(value, goal.checked, parseChoice(model.value), isolation.value, mode.value);
        text.value = '';
      } catch (e) {
        error.textContent = e.code === 'worktree_unavailable'
          ? 'Not started: this workspace cannot make a worktree (it must be a trusted Git repository)'
          : `Not started: ${e.code ?? e.message}`;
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
    // Left rail: the approvals inbox (filled by InboxView); right: new agent and the board.
    this.inboxRoot = el('aside', 'inbox');
    this.inboxRoot.setAttribute('aria-label', 'Needs you');
    const content = el('div', 'mission-main');
    content.append(form, this.board);
    this.root.replaceChildren(this.inboxRoot, content);
    this.text = text;
    this.start = start;
    this.model = model;
    this.note = note;
  }

  focus() {
    this.text.focus();
  }

  /** @param {number} limit how many agents the server runs at once */
  setLimit(limit) {
    if (limit === this.limit) return;
    this.limit = limit;
    this.key = '';
  }

  /** @param {import('./models.js').Models|null} models */
  setModels(models) {
    this.model.hidden = !models || !models.groups.length;
    if (!models) return;
    const keep = this.model.value;
    fillModelSelect(this.model, models, null, `Default · ${models.default.model}`);
    // Keep a pick across refreshes while it is still offered.
    if (keep && [...this.model.options].some((o) => o.value === keep)) this.model.value = keep;
  }

  /**
   * @param {any[]} sessions
   * @param {QueuedAgent[]} queue
   * @param {string|null} level the server's current autonomy level
   * @param {number} [now]
   */
  render(sessions, queue, level, now = Date.now()) {
    // A new agent queues while every slot works or others wait ahead of it.
    const busy = agentsBusy(sessions, this.limit);
    const waiting = queue.length > 0;
    const mod = this.hooks.mac ? '⌘' : 'Ctrl+';
    this.start.textContent = busy || waiting ? 'Queue' : 'Start';
    this.note.textContent = busy
      ? this.limit > 1
        ? `All ${this.limit} agents are working. This one starts when one finishes, while this tab stays open.`
        : 'Another agent is running. This one starts when it finishes, while this tab stays open.'
      : waiting
        ? 'Queued agents go first. This one starts after them, while this tab stays open.'
        : `${mod}↵ to start · opens the agent`;
    const briefs = loadBriefs();
    const key = JSON.stringify([sessions, queue, level, briefs, this.showOlder, this.limit, [...this.landing], Math.floor(now / 60000)]);
    if (key === this.key) return;
    this.key = key;
    const { columns, olderDone } = boardColumns(sessions, queue, briefs, { now, showOlder: this.showOlder, level });
    this.level = level;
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

  /** Merge / Keep / Discard for a finished worktree agent. */
  #landing(id) {
    const row = el('div', 'card-land');
    const pending = this.landing.has(id);
    const review = el('button', 'card-cancel', 'Review');
    review.type = 'button';
    review.title = 'See its changes and whether they merge cleanly';
    review.addEventListener('click', () => this.hooks.review(id));
    row.append(review);
    for (const [action, label, title] of [
      ['merge', 'Merge', 'Apply its changes to the checkout'],
      ['keep', 'Keep branch', 'Save its changes as a Git branch'],
      ['discard', 'Discard', 'Delete its worktree and changes'],
    ]) {
      const button = el('button', `card-cancel${action === 'merge' ? ' strong' : ''}`, label);
      button.type = 'button';
      button.title = title;
      button.disabled = pending;
      button.addEventListener('click', async () => {
        this.landing.add(id);
        this.key = '';
        this.hooks.rerender();
        try {
          await this.hooks.land(id, action);
        } finally {
          this.landing.delete(id);
          this.key = '';
          this.hooks.rerender();
        }
      });
      row.append(button);
    }
    return row;
  }

  /** @param {Card} card */
  #card(card, now) {
    const { summary } = card;
    const node = el('article', `card${card.column === 'needs' ? ' attention' : ''}`);
    const open = el('button', 'card-open');
    open.type = 'button';
    const meta = card.held ? { dot: '', tone: 'attention', text: 'Held' } : card.queued ? { dot: '', tone: '', text: 'Queued' } : sessionMeta(summary, null, now);
    const head = el('div', 'card-head');
    head.append(el('span', `dot${meta.dot ? ` ${meta.dot}` : ''}`), el('span', 'card-title', sessionTitle(summary)), el('span', `meta-field${meta.tone ? ` ${meta.tone}` : ''}`, meta.text));
    open.append(head);
    if (card.brief) open.append(el('p', 'card-brief', card.brief));
    if (summary.worktree) open.append(el('p', 'card-worktree', 'In its own worktree'));
    else if (landedLabel(summary.landed)) open.append(el('p', `card-landed ${summary.landed.outcome}`, landedLabel(summary.landed)));
    const activity = cardActivity(card);
    if (activity) open.append(el('p', `card-activity mono${card.column === 'needs' ? ' attention' : ''}`, activity));
    const foot = el('div', 'card-foot meta');
    foot.append(el('span', 'card-model mono', modelLabel(summary.model)), el('span', 'mono', formatCost(summary.cost_micros)));
    open.append(foot);
    open.addEventListener('click', () => this.hooks.open(summary.id));
    node.append(open);
    if (card.held) {
      node.classList.add('attention');
      node.append(el('p', 'card-held', `Autonomy was raised to ${this.level ?? 'an unknown level'} after this was queued, so it waits for you.`));
      const release = el('button', 'card-cancel strong', `Start at ${this.level}`);
      release.type = 'button';
      release.addEventListener('click', () => this.hooks.release(summary.id));
      node.append(release);
    }
    if (landable(summary) && !card.queued) node.append(this.#landing(summary.id));
    if (card.queued) {
      const cancel = el('button', 'card-cancel', 'Remove from queue');
      cancel.type = 'button';
      cancel.addEventListener('click', () => this.hooks.unqueue(summary.id));
      node.append(cancel);
    }
    return node;
  }
}
