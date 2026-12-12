// Mission control (SPEC §5.1): spawn agents and see every one of them.
//
// The server runs several agents at once, up to its limit (`--agents`); one
// works in the checkout and the others each in their own Git worktree, whose
// changes are merged, kept as a branch, or discarded from their card. A new
// agent started while every slot is busy waits in the durable server queue.
// Closing this page does not cancel a start.

import { fillModelSelect, parseChoice } from './models.js';
import { el, formatCost, sessionMeta, sessionTitle, verificationSummary } from './view.js';

const DONE_WINDOW_MS = 24 * 60 * 60 * 1000;
const PAUSED = new Set(['paused', 'blocked', 'usage-limited', 'budget-limited']);
const BRIEFS_KEY = 'bonsai.briefs';
const BRIEFS_KEPT = 100;
const LEVELS = ['ask', 'conservative', 'balanced', 'auto-accept', 'yolo'];
const LEVEL_LABELS = {ask:'Ask',conservative:'Conservative',balanced:'Balanced','auto-accept':'Auto-accept',yolo:'Yolo'};

/** Match the same session details on the board and in the console sidebar. */
export function matchesSession(summary, brief, filter) {
  if (!filter) return true;
  if (/^#\d+$/.test(filter)) return filter === `#${summary.id}`;
  return [sessionTitle(summary), brief, summary.model]
    .some(value => String(value ?? '').toLowerCase().includes(filter));
}

/**
 * @typedef {{ id: number, queue_id: string, text: string, goal: boolean, queued_at_ms: number, state: 'queued'|'starting'|'held', reason: string|null, autonomy: string }} QueuedAgent
 * @typedef {{ summary: any, column: 'running'|'needs'|'paused'|'done', queued: boolean, held: boolean, heldLevel?: string|null, reason?: string|null, brief: string }} Card
 */

/**
 * Sorts sessions into the board's columns. Pending prompts beat everything
 * (Needs you), then a live run or a queued start (Running), then a stopped
 * goal or unsuccessful run (Paused · blocked). Finished cards older
 * than a day fold under "Show older", as do landed worktrees. Keep work
 * that still needs a landing decision visible. Filtering includes history.
 * @param {any[]} sessions newest first
 * @param {QueuedAgent[]} queue
 * @param {Record<string, string>} briefs first messages by session id
 * @param {{ now?: number, showOlder?: boolean, query?: string }} [options]
 */
export function boardColumns(sessions, queue, briefs, { now = Date.now(), showOlder = false, query = '' } = {}) {
  const filter = query.trim().toLowerCase();
  const queued = new Map(queue.map((entry) => [entry.id, entry]));
  /** @type {Record<Card['column'], Card[]>} */
  const columns = { running: [], needs: [], paused: [], done: [] };
  let olderDone = 0;
  for (const summary of sessions) {
    const entry = queued.get(summary.id);
    const brief = entry?.text ?? summary.goal_objective ?? briefs[summary.id] ?? '';
    if (!matchesSession(summary, brief, filter)) continue;
    /** @type {Card['column']} */
    let column;
    if (summary.pending_interactions > 0) column = 'needs';
    else if (summary.working || entry) column = 'running';
    else if (PAUSED.has(summary.goal_state) || summary.goal_state === 'active') column = 'paused';
    else column = 'done';
    if (column === 'done' && !filter && !landable(summary) &&
        (summary.landed || now - (summary.updated_at_ms ?? 0) > DONE_WINDOW_MS)) {
      olderDone += 1;
      if (!showOlder) continue;
    }
    // A failed attempt can stop without a goal. It still ages into history.
    if (column === 'done' && !summary.landed &&
        ['failed', 'blocked', 'interrupted', 'budget_exhausted'].includes(summary.completion_status)) column = 'paused';
    const queuedCard = !!entry && !summary.working;
    columns[column].push({ summary, column, queued: queuedCard, held: queuedCard && isHeld(entry), heldLevel: summary.autonomy, reason: entry?.reason, brief });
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

/** Queue state is authoritative even when this tab has stale policy metadata. */
export function isHeld(entry) { return entry.state === 'held'; }
export function holdReason(reason) {
  return ({server_restarted: 'The server restarted. Confirm this start to continue.',
    authorization_changed: 'The original authorization expired or was revoked. Confirm to use your current access.',
    autonomy_changed: 'This agent’s approval level increased after it was queued.',
    session_changed: 'This session changed after it was queued. Remove this start and review the session.',
    start_failed: 'The server could not start this agent. Review its session and retry when ready.'})[reason]
    ?? 'This start needs your confirmation.';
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

// ------------------------------------------------------------ persistence

function readJson(key, fallback) {
  try {
    const value = JSON.parse(localStorage.getItem(key) ?? '');
    return value ?? fallback;
  } catch {
    return fallback;
  }
}

/** @returns {Record<string, string>} */
export function loadBriefs() {
  const value = readJson(BRIEFS_KEY, {});
  return value && typeof value === 'object' && !Array.isArray(value) ? value : {};
}

/** Remembers what an agent was asked to do, for its card. */
export function rememberBrief(id, text) {
  const briefs = loadBriefs();
  briefs[id] = text.slice(0, 2048);
  const ids = Object.keys(briefs).map(Number).sort((a, b) => b - a);
  for (const old of ids.slice(BRIEFS_KEPT)) delete briefs[old];
  try { localStorage.setItem(BRIEFS_KEY, JSON.stringify(briefs)); } catch { /* Start is already admitted; storage availability cannot undo it. */ }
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
    case 'needs':
      // The card header already names the kind and count of requests.
      return '';
    case 'running':
      return summary.activity?.trim() || '▸ working';
    case 'paused':
      if (summary.goal_state === 'active') return 'Ready to start';
      if (PAUSED.has(summary.goal_state)) return summary.goal_state === 'paused' ? 'paused by you' : summary.goal_state;
      // Fall through to the run outcome when there is no paused goal.
    default:
      if (summary.completion_status && summary.completion_status !== 'completed') return ({
        failed: 'Run failed', interrupted: 'Run interrupted', blocked: 'Run blocked',
        unverified: 'Verification not confirmed', budget_exhausted: 'Budget exhausted',
      })[summary.completion_status] ?? 'Run ended';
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

/** Phone supervision puts prompts first and keeps stopped agents in Recent. */
export function missionSections(columns, phone = false) {
  if (!phone) return ['running', 'needs', 'paused', 'done'].map((name) => ({
    name, title: COLUMN_TITLES[name], empty: COLUMN_EMPTY[name], cards: columns[name],
  }));
  return [
    { name: 'needs', title: 'Needs you', empty: COLUMN_EMPTY.needs, cards: columns.needs },
    { name: 'running', title: 'Running', empty: COLUMN_EMPTY.running, cards: columns.running },
    { name: 'recent', title: 'Recent', empty: 'No recent agents.', cards: [...columns.paused, ...columns.done].sort((a, b) => (b.summary.updated_at_ms ?? 0) - (a.summary.updated_at_ms ?? 0)) },
  ];
}

export class MissionView {
  /**
   * @param {HTMLElement} root
   * @param {{ spawn: (text: string, goal: boolean, selection: {provider_id: string, model: string}|null, isolation: string, mode: string, autonomy: string) => Promise<void|boolean>, open: (id: number) => void, unqueue: (id: number) => void, release: (id: number) => void, rerender: () => void, mac: boolean }} hooks
   */
  constructor(root, hooks) {
    this.root = root;
    this.hooks = hooks;
    this.showOlder = false;
    this.limit = 1;
    /** Sessions whose worktree is being landed. @type {Set<number>} */
    this.landing = new Set();
    this.key = '';
    this.phone = window.matchMedia('(max-width: 600px)');
    this.#build();
    this.phone.addEventListener('change', () => {
      // Keep a draft visible when moving between desktop and phone.
      if (this.text.value.trim()) this.spawnPanel.open = true;
      this.hooks.rerender();
    });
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
    const autonomy = el('select', 'spawn-autonomy');
    autonomy.setAttribute('aria-label','New agent autonomy');
    autonomy.disabled = true;
    autonomy.title = 'Approval level for this agent only; defaults to Ask';
    const note = el('span', 'meta spawn-note');
    const error = el('span', 'spawn-error');
    error.setAttribute('role', 'alert');
    const start = /** @type {HTMLButtonElement} */ (el('button', 'button primary', 'Start'));
    start.type = 'submit';
    const updateStart = () => {
      start.disabled = !text.value.trim() || !autonomy.value || !!this.starting;
    };
    text.addEventListener('input', updateStart);
    this.updateStart = updateStart;
    const actions = el('div', 'spawn-actions');
    actions.append(goalLabel, mode, isolation, model, autonomy, note, error, start);
    form.append(heading, text, actions);
    const submit = async () => {
      const value = text.value.trim();
      if (!value || start.disabled || !autonomy.value) return;
      start.disabled = true;
      this.starting = true;
      error.textContent = '';
      try {
        const started = await this.hooks.spawn(value, goal.checked, parseChoice(model.value), isolation.value, mode.value, autonomy.value);
        if (started !== false) {
          this.filter.value = '';
          if (text.value.trim() === value) {
            text.value = '';
            autonomy.value = 'ask';
            this.spawnPanel.open = false;
          }
        }
      } catch (e) {
        error.textContent = e.code === 'worktree_unavailable'
          ? 'Not started: this workspace cannot make a worktree (it must be a trusted Git repository)'
          : `Not started: ${e.code ?? e.message}`;
      } finally {
        this.starting = false;
        updateStart();
        this.hooks.rerender();
      }
    };
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      submit();
    });
    text.addEventListener('keydown', (e) => {
      if (!e.isComposing && e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        submit();
      }
    });
    this.board = el('div', 'board');
    this.cards = [];
    this.tools = el('div', 'mission-tools');
    this.capacity = el('span', 'meta');
    this.filter = /** @type {HTMLInputElement} */ (el('input'));
    this.filter.type = 'search';
    this.filter.placeholder = 'Filter agents';
    this.filter.setAttribute('aria-label', 'Filter agents by name, task, model or #number, including older sessions');
    this.clearFilter = () => {
      this.filter.value = '';
      this.filter.focus();
      this.refilter();
    };
    this.filter.addEventListener('keydown', e => this.navigate(e));
    this.filter.addEventListener('input', () => this.refilter());
    this.clear = el('button', 'button', 'Clear filter');
    this.clear.addEventListener('click', this.clearFilter);
    this.tools.append(this.filter, this.capacity);
    // Left rail: the approvals inbox (filled by InboxView); right: new agent and the board.
    this.inboxRoot = el('aside', 'inbox');
    this.inboxRoot.setAttribute('aria-label', 'Needs you');
    const content = el('div', 'mission-main');
    const panel = /** @type {HTMLDetailsElement} */ (el('details', 'spawn-panel'));
    panel.open = false;
    panel.append(el('summary', '', 'New agent'), form);
    content.append(panel, this.tools, this.board);
    this.root.replaceChildren(this.inboxRoot, content);
    this.text = text;
    this.start = start;
    this.model = model;
    this.autonomy = autonomy;
    this.note = note;
    this.spawnPanel = panel;
  }

  /** Only the card openers participate, never a queue or landing action. */
  navigate(e) {
    if (e.isComposing || e.defaultPrevented || e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return;
    const input = e.target === this.filter;
    if (e.key === 'Escape') {
      e.preventDefault();
      if (!input) this.filter.focus();
      else if (this.filter.value) this.clearFilter();
      else this.filter.blur();
    } else if (input && e.key === 'Enter' && this.filter.value.trim()) {
      e.preventDefault();
      if (!e.repeat) this.cards[0]?.click();
    } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const down = e.key === 'ArrowDown';
      const index = input ? (down ? 0 : this.cards.length - 1) : this.cards.indexOf(e.target) + (down ? 1 : -1);
      if (index < 0) this.filter.focus();
      else this.cards[index]?.focus();
    }
  }

  /** Refresh the allowed levels without resetting a deliberate selection. */
  setAutonomy(info) {
    const offered = (info?.levels ?? []).filter(level => LEVELS.includes(level.id));
    const key = JSON.stringify(offered);
    if (key === this.autonomyKey) return;
    this.autonomyKey = key;
    const keep = this.autonomy.value || 'ask';
    this.autonomy.replaceChildren(...offered.map(level => {
      const option = el('option','',LEVEL_LABELS[level.id]); option.value=level.id; option.title=level.summary; return option;
    }));
    this.autonomy.value = offered.some(level => level.id === keep) ? keep : 'ask';
    this.autonomy.disabled = !offered.length;
  }

  focus() {
    this.spawnPanel.open = true;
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
   * @param {number} [now]
   */
  render(sessions, queue, now = Date.now()) {
    // A new agent queues while every slot works or others wait ahead of it.
    const busy = agentsBusy(sessions, this.limit);
    const waiting = queue.length > 0;
    const used = sessions.filter(summary => summary.working || summary.pending_interactions > 0).length;
    this.capacity.textContent = `${used} of ${this.limit} agent slots in use${queue.length ? ` · ${queue.length} queued` : ''}`;
    this.tools.hidden = !sessions.length && !queue.length;
    const mod = this.hooks.mac ? '⌘' : 'Ctrl+';
    this.start.textContent = busy || waiting ? 'Queue' : 'Start';
    this.updateStart();
    this.note.textContent = busy
      ? this.limit > 1
        ? `All ${this.limit} agents are working. This one starts when one finishes.`
        : 'Another agent is running. This one starts when it finishes.'
      : waiting
        ? 'Queued agents go first. This one starts after them.'
        : `${mod}↵ to start · opens the agent`;
    if (!this.autonomy.value) this.note.textContent = 'Approval levels are unavailable. Waiting to reconnect.';
    const briefs = loadBriefs();
    const query = this.filter.value.trim();
    const key = JSON.stringify([sessions, queue, query, briefs, this.showOlder, this.limit, [...this.landing], this.phone.matches, Math.floor(now / 60000)]);
    if (key === this.key) return;
    this.key = key;
    // Keep result activation in sync even when typing and pressing Enter
    // within the same animation frame.
    this.refilter = () => this.render(sessions, queue);
    this.cards = [];
    const focused = document.activeElement?.closest?.('[data-session-id]');
    const focusId = focused?.dataset.sessionId;
    const focusAction = document.activeElement?.dataset.cardAction;
    const { columns, olderDone } = boardColumns(sessions, queue, briefs, { now, showOlder: this.showOlder, query });
    const noMatches = query && !Object.values(columns).some(cards => cards.length);
    this.board.classList.toggle('is-empty', this.tools.hidden || !!noMatches);
    if (this.tools.hidden) {
      const welcome = el('section', 'mission-empty');
      welcome.append(el('h1', '', 'Start your first agent'),
        el('p', '', 'Describe a task, choose a model, and follow its work here. Approvals appear in Needs you.'));
      const create = el('button', 'button primary', 'New agent');
      create.type = 'button';
      create.addEventListener('click', () => this.focus());
      welcome.append(create);
      this.board.replaceChildren(welcome);
      return;
    }
    if (noMatches) {
      const message = el('p', 'meta', 'No matching agents.');
      message.setAttribute('role', 'status');
      this.board.replaceChildren(message, this.clear);
      return;
    }
    const focusedOlder = this.more && document.activeElement === this.more;
    const sections = missionSections(columns, this.phone.matches);
    const nodes = sections.filter(section => !query || section.cards.length).map(({ name, title, empty, cards }) => {
      const column = el('section', `column ${name}`);
      column.setAttribute('aria-label', title);
      const heading = el('h2', 'label', title);
      heading.append(el('span', 'column-count', String(cards.length)));
      column.append(heading);
      if (!cards.length) column.append(el('p', 'meta column-empty', empty));
      for (const card of cards) column.append(this.#card(card, now));
      if ((name === 'done' || name === 'recent') && olderDone > 0) {
        const more = el('button', 'show-older', this.showOlder ? 'Hide older' : `Show ${olderDone} older`);
        more.setAttribute('aria-expanded', String(this.showOlder));
        more.type = 'button';
        more.addEventListener('click', () => {
          this.showOlder = !this.showOlder;
          this.hooks.rerender();
        });
        this.more = more;
        column.append(more);
      }
      return column;
    });
    this.board.replaceChildren(...nodes);
    if (focusedOlder) this.more.focus();
    if (focusId && focusAction) {
      const card = [...this.board.querySelectorAll('[data-session-id]')].find(node => node.dataset.sessionId === focusId);
      const action = [...(card?.querySelectorAll('[data-card-action]') ?? [])].find(node => node.dataset.cardAction === focusAction && !node.disabled);
      (action ?? card?.querySelector('.card-open'))?.focus({preventScroll:true});
    }
  }

  /** Merge / Keep / Discard for a finished worktree agent. */
  #landing(id) {
    const row = el('div', 'card-land');
    const pending = this.landing.has(id);
    const review = el('button', 'card-cancel', 'Review');
    review.type = 'button';
    review.dataset.cardAction = 'review';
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
      button.dataset.cardAction = action;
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
    node.dataset.sessionId = String(summary.id);
    const open = el('button', 'card-open');
    this.cards.push(open);
    open.addEventListener('keydown', e => this.navigate(e));
    open.type = 'button';
    open.dataset.cardAction = 'open';
    const meta = card.held ? { dot: '', tone: 'attention', text: 'Held' } : card.queued ? { dot: '', tone: '', text: 'Queued' } : sessionMeta(summary, null, now);
    const head = el('div', 'card-head');
    head.append(el('span', `dot${meta.dot ? ` ${meta.dot}` : ''}`), el('span', 'card-title', sessionTitle(summary)), el('span', `meta-field${meta.tone ? ` ${meta.tone}` : ''}`, meta.text));
    open.append(head);
    if (card.brief) open.append(el('p', 'card-brief', card.brief));
    const progress = todoProgress(summary.todos);
    if (progress) {
      const wrapper = el('div', 'card-progress');
      const bar = el('progress');
      bar.max = progress.total;
      bar.value = progress.completed;
      bar.setAttribute('aria-label', progress.label);
      wrapper.append(bar, el('span', 'meta', progress.label));
      open.append(wrapper);
    }
    if (summary.worktree) open.append(el('p', 'card-worktree', landable(summary) ? 'Worktree ready for review' : 'In its own worktree'));
    else if (landedLabel(summary.landed)) open.append(el('p', `card-landed ${summary.landed.outcome}`, landedLabel(summary.landed)));
    const activity = cardActivity(card);
    if (activity) open.append(el('p', `card-activity mono${card.column === 'needs' ? ' attention' : ''}`, activity));
    if (card.column === 'done' && summary.completion_status) {
      const evidence = verificationSummary(summary.completion_verification);
      const badge = el('p', `card-verification ${evidence.tone}`, evidence.label);
      badge.title = evidence.detail;
      open.append(badge);
    }
    const foot = el('div', 'card-foot meta');
    foot.append(el('span', 'card-model mono', modelLabel(summary.model)), el('span', 'mono', formatCost(summary.cost_micros)));
    open.append(foot);
    open.addEventListener('click', () => this.hooks.open(summary.id));
    node.append(open);
    if (card.held) {
      node.classList.add('attention');
      node.append(el('p', 'card-held', holdReason(card.reason)));
      const release = el('button', 'card-cancel strong', `Start at ${card.heldLevel ?? 'unknown level'}`);
      release.disabled = !LEVELS.includes(card.heldLevel) || card.reason === 'session_changed';
      release.type = 'button';
      release.dataset.cardAction = 'release';
      release.addEventListener('click', () => this.hooks.release(summary.id));
      node.append(release);
    }
    if (landable(summary) && !card.queued) node.append(this.#landing(summary.id));
    if (card.queued) {
      const cancel = el('button', 'card-cancel', 'Remove from queue');
      cancel.type = 'button';
      cancel.dataset.cardAction = 'unqueue';
      cancel.addEventListener('click', () => this.hooks.unqueue(summary.id));
      node.append(cancel);
    }
    return node;
  }
}

/** Cancelled todos stay explicit instead of counting as completed work. */
export function todoProgress(todos) {
  if (!Number.isSafeInteger(todos?.total) || todos.total <= 0) return null;
  const total = todos.total;
  const completed = Math.min(total, Math.max(0, Number.isSafeInteger(todos.completed) ? todos.completed : 0));
  const cancelled = Math.min(total - completed, Math.max(0, Number.isSafeInteger(todos.cancelled) ? todos.cancelled : 0));
  return { total, completed, label: `${completed} of ${total} todos completed${cancelled ? ` · ${cancelled} cancelled` : ''}` };
}
