// Mission control (SPEC §5.1): spawn agents and see every one of them.
//
// The server runs several agents at once, up to its limit (`--agents`); one
// works in the checkout and the others each in their own Git worktree, whose
// changes are merged, kept as a branch, or discarded from their card. A new
// agent started while every slot is busy waits in the durable server queue.
// Closing this page does not cancel a start.

import { axis, track } from './run-timeline.js';
import { button, leaveGuard, selectField, liveRegion, navigationKey, verticalStep } from './dom.js';
import { strayCommand, wireCompletions } from './palette.js';
import { ImageDrafts, attachmentPolicy, wireImageInputs } from './image-drafts.js';
import { renderImageDrafts } from './attachments.js';
import { resizeMessageInput } from './chat.js';
import { renderMarkdown } from './markdown.js';
import { effortLabel, isOffered, modelSupportsImages } from './models.js';
import { lastResult, nextSteps } from './outcomes.js';
import { diffCounts, el, formatCost, runClock, sessionMeta, sessionTitle, summarizeArgs, TOOL_STATUS, TOOL_TITLES, verificationSummary } from './view.js';

const DONE_WINDOW_MS = 24 * 60 * 60 * 1000;
const PAUSED = new Set(['paused', 'blocked', 'usage-limited', 'budget-limited']);
const BRIEFS_KEY = 'bonsai.briefs';
const BRIEFS_KEPT = 100;
const FILES_SHOWN = 8;
const VIEW_KEY = 'bonsai.mission';
export const LEVEL_LABELS = { ask: 'Ask', conservative: 'Conservative', balanced: 'Balanced', 'auto-accept': 'Auto-accept', yolo: 'Yolo' };
const LEVELS = Object.keys(LEVEL_LABELS);

/** Preserve the server's order and explanation in both approval pickers. */
export function approvalOption({ id, summary }) {
  const option = el('option', '', LEVEL_LABELS[id] ?? id);
  option.value = id;
  option.title = summary;
  return option;
}

/** Match the same session details on the board and in the console sidebar. */
export function matchesSession(summary, brief, filter) {
  if (!filter) return true;
  if (/^#\d+$/.test(filter)) return filter === '#' + (summary.peer?.id ?? summary.id);
  return [sessionTitle(summary), brief, summary.model]
    .some(value => String(value ?? '').toLowerCase().includes(filter));
}

/**
 * @typedef {{ id: number, queue_id: string, text: string, goal: boolean, queued_at_ms: number, state: 'queued'|'starting'|'held', reason: string|null, autonomy: string }} QueuedAgent
 * @typedef {{ summary: any, column: 'running'|'needs'|'paused'|'done', queued: boolean, queuedAt?: number, held: boolean, heldLevel?: string|null, reason?: string|null, brief: string }} Card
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
    columns[column].push({ summary, column, queued: queuedCard, queuedAt: entry?.queued_at_ms, held: queuedCard && isHeld(entry), heldLevel: summary.autonomy, reason: entry?.reason, brief });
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
    authorization_changed: 'Access expired or was revoked. Confirm again.',
    autonomy_changed: 'This agent’s approval level increased after it was queued.',
    session_changed: 'Session changed. Remove this start and review.',
    start_failed: 'Start failed. Review the session and retry.'})[reason]
    ?? 'This start needs your confirmation.';
}

/**
 * Where a new agent runs (SPEC §5.6). `auto` is the server's default: the
 * checkout when it is free, its own worktree when another agent works there.
 */
export const ISOLATIONS = /** @type {const} */ ([
  ['auto', 'Auto workspace', 'Use a worktree if the checkout is busy'],
  ['worktree', 'Own worktree', 'Use a separate Git worktree'],
  ['checkout', 'Checkout', 'Wait for the checkout'],
]);

/**
 * Which agent a new session starts with (SPEC §5.4): the coding agent, or
 * the read-only plan agent that drafts a plan on the canvas.
 */
export const MODES = /** @type {const} */ ([
  ['code', 'Code', 'The coding agent works on the task'],
  ['plan', 'Plan', 'Plan first in read-only mode'],
]);

/**
 * Chats of the other open projects, in the shape of this project's own. Their
 * ids only count inside their project, so the key carries the project too.
 * @param {any[]|undefined} projects what the desktop app knows about each one
 */
export function peerSessions(projects, now = Date.now()) {
  const sessions = [], queue = [];
  for (const project of projects ?? []) {
    if (project.current || project.loading || project.saved) continue;
    for (const agent of project.agents ?? []) {
      const id = project.label + ':' + agent.id;
      sessions.push({ ...agent, id, title: agent.title?.trim() || 'Session ' + agent.id, peer: { project, id: agent.id },
        completion_verification: agent.checks_failed ? { status: 'failed', passed: agent.checks_passed, total: agent.checks_total }
          : agent.verified ? { status: 'passed', freshness: 'fresh', passed: agent.checks_passed, total: agent.checks_total } : null,
        todos: { completed: agent.progress_done, total: agent.progress_total, cancelled: agent.progress_cancelled } });
      if (agent.queued) queue.push({ id, state: 'queued', queued_at_ms: agent.updated_at_ms ?? now });
    }
  }
  return { sessions, queue };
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

/** @returns {Record<string, string>} */
export function loadBriefs() {
  const value = readJson(BRIEFS_KEY, {});
  return value && typeof value === 'object' && !Array.isArray(value) ? value : {};
}

export function forgetBriefs(ids) {
  const briefs = loadBriefs();
  for (const id of ids) delete briefs[id];
  try { localStorage.setItem(BRIEFS_KEY, JSON.stringify(briefs)); } catch {}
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
      return (summary.activity?.trim() || '▸ working') +
        (summary.quiet_minutes >= 2 ? ' · No new events for ' + summary.quiet_minutes + ' min' : '');
    case 'paused':
      if (summary.goal_state === 'active') return 'Ready to start';
      if (PAUSED.has(summary.goal_state)) return summary.goal_state === 'paused' ? 'paused by you' : summary.goal_state;
      // Fall through to the run outcome when there is no paused goal.
    default:
      if (summary.completion_status && summary.completion_status !== 'completed') return ({
        failed: summary.completion_verification?.status === 'failed' ? 'Checks failed' : 'Run failed', interrupted: 'Run interrupted', blocked: 'Run blocked',
        unverified: 'Verification not confirmed', budget_exhausted: 'Budget exhausted',
      })[summary.completion_status] ?? 'Run ended';
      return summary.goal_state === 'complete' ? '✓ goal complete' : '';
  }
}

/** Completion and recorded verification are separate signals on the board. */
export function cardVerification(summary) {
  if (summary.working || !summary.completion_status) return null;
  // A combined result has checks of its own; the session ran none.
  const evidence = verificationSummary(summary.worktree?.combined ? summary.worktree.checks : summary.completion_verification);
  const label = evidence.tone === 'verified' ? 'Checks passed'
    : evidence.label;
  return { ...evidence, label };
}

/** Follow a disappearing card across the board/inbox without focusing a decision. */
export function missionFocus(root, fallback) {
  const active = document.activeElement;
  const card = active?.closest?.('[data-session-id]');
  const older = active?.classList?.contains('show-older');
  if ((!card && !older) || !root.contains(active)) return;
  const id = card?.dataset.sessionId;
  return () => {
    if (active.isConnected || document.activeElement !== document.body) return;
    const next = older ? root.querySelector('.show-older')
      : [...root.querySelectorAll('[data-session-id]')].find(node => node.dataset.sessionId === id);
    const target = older || next?.classList.contains('prompt') ? next : next?.querySelector('.card-open');
    (target ?? (fallback.closest('[hidden]') ? root : fallback)).focus({ preventScroll: true });
    target?.scrollIntoView({ block: 'nearest' });
  };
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
  return { agents: today.length, cost_micros: priced.length ? cost : null, unpriced: today.length - priced.length };
}

/** "today $1.20" for Mission control's top bar. It says when the sum leaves chats out. */
export function todayLine({ cost_micros, unpriced }) {
  const cost = formatCost(cost_micros);
  if (!cost || !unpriced) return cost && `today ${cost}`;
  return `today ${cost} · no known price for ${unpriced} chat${unpriced === 1 ? '' : 's'}`;
}

// ------------------------------------------------------------------- view

/** Phone supervision puts prompts first and keeps stopped agents in Recent. */
export function missionSections(columns, phone = false) {
  const review = [], done = [];
  for (const card of columns.done) {
    if (landable(card.summary) && card.summary.completion_status === 'completed') review.push(card);
    else done.push(card);
  }
  const sections = [];
  if (review.length) sections.push({ name: 'review', title: 'Review next', cards: review });
  if (columns.running.length) sections.push({ name: 'running', title: 'Running', cards: columns.running });
  // Keep the history section even when it only contains "Show older".
  if (phone) {
    const recent = [...columns.paused, ...done].sort((a, b) => (b.summary.updated_at_ms ?? 0) - (a.summary.updated_at_ms ?? 0));
    sections.push({ name: 'recent', title: 'Recent', cards: recent, empty: 'No recent agents.' });
  } else {
    if (columns.paused.length) sections.push({ name: 'paused', title: 'Paused · blocked', cards: columns.paused });
    sections.push({ name: 'done', title: 'Done', cards: done, empty: 'Nothing finished today.' });
  }
  return sections;
}

/** Use the same order for navigation and reading, with queued starts in FIFO order.
 * Board has a separate lane for local requests. Peer requests open in their own project. */
export function controlSections(columns, phone, board) {
  const running = columns.running.filter(c => !c.queued);
  const queued = columns.running.filter(c => c.queued);
  const sections = missionSections({...columns, running}, phone);
  const live = sections.find(s => s.name === 'running');
  const needs = board ? columns.needs.filter(c => c.summary.peer) : columns.needs;
  return [
    ...(needs.length ? [{name:'needs',title:'Needs you',cards:needs}] : []),
    ...(live ? [live] : []),
    ...(queued.length ? [{name:'queued',title:'Queued',cards:queued}] : []),
    ...sections.filter(s => s !== live),
  ];
}

/** The same cards grouped by project, most urgent first inside each one. */
export function projectSections(sections, projects) {
  const cards = sections.flatMap(section => section.cards);
  return projects.map(project => ({
    name: 'project', title: project.name,
    cards: cards.filter(({ summary }) => project.current ? !summary.peer : summary.peer?.project.label === project.label),
  })).filter(section => section.cards.length);
}

export class MissionView {
  /**
   * @param {HTMLElement} root
   * @param {{ newAgent: () => void, spawn: (text: string, goal: boolean, selection: {provider_id: string, model: string}|null, isolation: string, mode: string, autonomy: string, images: object[]) => Promise<void|boolean>, open: (id: number) => void, unqueue: (id: number) => void, release: (id: number) => void, rerender: () => void, mac: boolean }} hooks
   */
  constructor(root, hooks) {
    this.root = root;
    this.hooks = hooks;
    this.showOlder = false;
    this.limit = 1;
    this.key = '';
    this.mode = 'desk';
    this.span = 30 * 60000;
    this.waits = new Map();
    this.view = { scope: 'all', group: 'status', ...readJson(VIEW_KEY, {}) };
    this.phone = window.matchMedia('(max-width: 600px)');
    this.#build();
    this.phone.addEventListener('change', () => {
      this.hooks.rerender();
    });
  }

  #build() {
    const form = el('form', 'spawn');
    form.setAttribute('aria-label', 'New chat');

    const text = /** @type {HTMLTextAreaElement} */ (el('textarea'));
    text.id = 'spawn-text';
    text.rows = 2;
    text.placeholder = 'Describe a task or ask a question…';
    text.setAttribute('aria-label', 'What should the agent work on?');
    const goalLabel = el('label', 'spawn-goal');
    const goal = /** @type {HTMLInputElement} */ (el('input'));
    goal.type = 'checkbox';
    goal.id = 'spawn-goal';
    goalLabel.append(goal, el('span', '', 'Keep working until done'));
    goalLabel.title = 'Continue across runs until done, blocked or out of budget.';
    const isolation = selectField(ISOLATIONS, 'Where it runs', 'spawn-isolation');
    const mode = selectField(MODES, 'Agent', 'spawn-mode');
    const describe = () => {
      for (const field of [isolation, mode]) field.title = field.selectedOptions[0]?.title ?? '';
    };
    isolation.addEventListener('change', describe);
    mode.addEventListener('change', describe);
    describe();
    const model = el('button', 'spawn-model');
    model.hidden = true;
    const autonomy = el('select', 'spawn-autonomy');
    autonomy.setAttribute('aria-label','New chat autonomy');
    autonomy.disabled = true;
    autonomy.title = 'Approval level for this chat only';
    const note = el('span', 'meta spawn-note');
    const error = liveRegion('alert', 'span', 'spawn-error');
    const start = /** @type {HTMLButtonElement} */ (el('button', 'button primary', 'Start'));
    start.type = 'submit';
    const warn = leaveGuard();
    const updateStart = () => {
      const images = this.images.list(null);
      const content = text.value.trim();
      warn(content || images.length);
      const policy = attachmentPolicy(images, modelSupportsImages(this.models, this.selection)) || (goal.checked && !content && images.length ? 'Describe your goal.' : '');
      this.showImages?.(images, policy);
      start.disabled = (!content && !images.length) || !!policy || !autonomy.value || !!this.starting || !!this.unavailable;
    };
    text.addEventListener('input', () => { resizeMessageInput(text); updateStart(); });
    this.images = new ImageDrafts(updateStart);
    goal.addEventListener('change', updateStart);
    this.updateStart = updateStart;
    const actions = el('div', 'spawn-actions');
    const fields = el('div', 'spawn-fields');
    const pickers = el('div', 'composer-pickers');
    for (const [input, text] of [[mode, 'Agent'], [model, 'Model'], [autonomy, 'Approvals'], [isolation, 'Workspace']]) {
      const label = el('label', 'spawn-setting');
      label.hidden = input.hidden;
      label.append(el('span', 'meta', text), input);
      ([isolation, mode].includes(input) ? actions : pickers).append(label);
      if (input === model) this.modelLabel = label;
    }
    fields.append(pickers, start);
    actions.append(goalLabel, note, error);
    form.append(text, fields, actions);
    this.form = form;
    const inputs = {isolation, mode, goal, autonomy};
    this.inputs = inputs;
    this.edited = new Set();
    for (const [key, input] of Object.entries(inputs)) {
      input.addEventListener('change', () => this.edited.add(key));
    }
    // A one-off picker change belongs to this draft, even across a refresh.
    this.applyDefaults = (values, models) => {
      this.defaults = values;
      for (const [key, input] of Object.entries(inputs)) {
        if (this.edited.has(key)) continue;
        if (key === 'goal') goal.checked = values.goal;
        else if (key !== 'autonomy' || this.autonomy?.options.length) input.value = values[key];
      }
      describe();
      if (!this.edited.has('model')) this.selection = values.model;
      this.setModels(models);
    };
    let heldCommand = null;
    const submit = async () => {
      const value = text.value.trim();
      const images = this.images.list(null);
      if ((value || images.length) && this.models?.groups.length === 0) return model.click();
      if (start.disabled || !autonomy.value) return;
      const stray = images.length || heldCommand === value ? null : strayCommand(value, this.commands?.());
      heldCommand = stray && value;
      if (stray) {
        error.textContent = stray;
        return;
      }
      start.disabled = true;
      this.starting = true;
      error.textContent = '';
      try {
        const started = await this.hooks.spawn(value, goal.checked, this.selection ?? null, isolation.value, mode.value, autonomy.value, images);
        if (started !== false) {
          this.filter.value = '';
          if (images.length) this.images.remove(null, images.map(i => i.key));
          if (text.value.trim() === value) {
            text.value = '';
            resizeMessageInput(text);
            this.edited.clear();
            if (this.defaults) this.applyDefaults(this.defaults, this.models);
            else {
              autonomy.value = 'ask';
              goal.checked = false;
            }
          }
        }
      } catch (e) {
        error.textContent = ['invalid_images','image_model_unsupported'].includes(e.code) ? e.detail || 'Check the image or choose a vision model.'
          : e.code === 'worktree_unavailable'
          ? 'Worktrees require a trusted Git repository.'
          : e.status >= 400 && e.status < 500 ? `Not started: ${e.code ?? e.message}`
          : 'Start unconfirmed. Check your chats before retrying.';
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
      if (sendKey(e)) {
        e.preventDefault();
        submit();
      }
    });
    this.board = el('div', 'board');
    this.cards = [];
    this.tools = el('div', 'mission-tools');
    this.filter = /** @type {HTMLInputElement} */ (el('input'));
    this.filter.type = 'search';
    this.filter.placeholder = 'Filter';
    this.filter.setAttribute('aria-label', 'Filter by name, task, model or #number');
    this.clearFilter = () => {
      this.filter.value = '';
      this.filter.focus();
      this.refilter();
    };
    this.filter.addEventListener('keydown', e => this.navigate(e));
    this.filter.addEventListener('input', () => this.refilter());
    this.clear = el('button', 'button', 'Clear filter');
    this.clear.addEventListener('click', this.clearFilter);
    const modes = el('div', 'mission-modes');
    modes.setAttribute('role', 'group');
    modes.setAttribute('aria-label', 'Mission Control view');
    this.tabs = new Map();
    for (const [mode, title] of [['desk','List'], ['board','Board']]) {
      const tab = button(title, () => {
        this.mode = mode;
        this.refilter();
        this.scroll.scrollTop = 0;
      });
      this.tabs.set(mode, tab);
      modes.append(tab);
    }
    const save = () => {
      try { localStorage.setItem(VIEW_KEY, JSON.stringify(this.view)); } catch {}
      this.refilter();
    };
    this.timing = button('Timeline', () => {
      this.view.timing = !this.view.timing;
      save();
    });
    this.range = selectField([[30,'30 min'], [120,'2 hours'], [1440,'24 hours']], 'Timeline window');
    this.range.onchange = () => {
      this.span = Number(this.range.value) * 60000;
      this.refilter();
    };
    // Only useful, and only shown, while more than one project is open.
    this.choices = [['scope', 'Projects shown', [['all', 'All projects'], ['one', 'This project']]],
      ['group', 'Group by', [['status', 'By status'], ['project', 'By project']]]].map(([key, label, options]) => {
      const select = selectField(options, label);
      select.value = this.view[key];
      select.addEventListener('change', () => {
        this.view[key] = select.value;
        this.selected = this.current;
        save();
      });
      return select;
    });
    this.tools.append(...this.choices, this.timing, this.range, this.filter);
    this.inboxRoot = el('aside', 'inbox');
    this.inboxRoot.setAttribute('aria-label', 'Needs you');
    const content = el('div', 'mission-main');
    content.append(modes, this.tools);
    this.scroll = el('div', 'mission-scroll');
    this.inspect = el('div', 'mission-inspect');
    this.info = el('div', 'mission-info');
    this.log = el('div', 'mission-log');
    this.inspect.append(this.info, this.inboxRoot, this.log);
    this.scroll.append(this.board, this.inspect);
    this.root.replaceChildren(content, this.scroll);
    this.text = text;
    this.start = start;
    this.model = model;
    this.autonomy = autonomy;
    this.note = note;
  }

  /** Reuse the chat controls while keeping an unsent first message local. */
  wireDraft({ commands, open, search, generation }) {
    const {form, text:message, images, inputs:{mode, goal, autonomy}} = this;
    const clone = id => {
      const node = document.getElementById(id).cloneNode(true);
      node.id = 'new-' + id;
      return node;
    };
    const attach = clone('attach-image'), imageFiles = clone('image-files');
    const previews = clone('image-drafts'), note = clone('attachment-note'), popup = clone('slash');
    attach.disabled = false;
    popup.querySelector('ul').id = 'new-slash-list';
    message.setAttribute('aria-controls', 'new-slash-list');
    message.setAttribute('aria-autocomplete', 'list');
    form.prepend(previews, imageFiles, popup);
    message.after(note);
    form.querySelector('.spawn-fields').prepend(attach);
    let error = '';
    this.showImages = (list, policy) => {
      renderImageDrafts(previews, list, key => { error = ''; images.remove(null, [key]); });
      note.textContent = error || policy;
      note.hidden = !note.textContent;
    };
    wireImageInputs({attach, imageFiles, message, composer:form}, () => !form.parentElement.hidden, async files => {
      error = '';
      error = await images.add(null, files);
      this.updateStart();
    });
    const set = (field, value) => {
      field.value = value;
      field.dispatchEvent(new Event('change'));
      message.focus();
    };
    const options = (field, prefix) => [...field.options].map(o => ({
      group:'New chat', id: prefix + o.value, label: o.textContent, run: () => set(field, o.value),
    }));
    this.commands = () => [...commands(),
      {group:'New chat', id:'model-picker', label:'Switch model', run:() => this.model.click()},
      {group:'New chat', id:'plan-open', label:'Plan first', run:() => set(mode, 'plan')},
      {group:'New chat', id:'goal-toggle', label:goal.checked ? 'Turn off goal' : 'Keep working until done', run:() => goal.click()},
      ...options(mode, 'mode-'), ...options(autonomy, 'autonomy-')];
    wireCompletions(message, popup, { commands:this.commands, open, generation, search });
  }

  /** Only the card openers participate, never a queue or landing action. */
  navigate(e) {
    if (e.defaultPrevented) return;
    const key = navigationKey(e);
    const delta = verticalStep(key);
    const input = e.target === this.filter;
    if (key === 'Escape') {
      e.preventDefault();
      if (!input) this.filter.focus();
      else if (this.filter.value) this.clearFilter();
      else this.filter.blur();
    } else if (input && key === 'Enter' && this.filter.value.trim()) {
      e.preventDefault();
      const peer = this.firstPeer;
      if (!e.repeat && this.firstId != null) peer ? this.hooks.openPeer(peer) : this.hooks.open(this.firstId);
    } else if (delta) {
      e.preventDefault();
      const index = input ? (delta > 0 ? 0 : this.cards.length - 1) : this.cards.indexOf(e.target) + delta;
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
    this.autonomy.replaceChildren(...offered.map(approvalOption));
    this.autonomy.value = offered.some(level => level.id === keep) ? keep : offered.some(level => level.id === 'ask') ? 'ask' : '';
    this.autonomy.disabled = !offered.length;
    this.updateStart();
  }

  focus() {
    this.text.focus();
    resizeMessageInput(this.text);
  }

  /** @param {number} limit how many agents the server runs at once */
  setLimit(limit) {
    if (limit === this.limit) return;
    this.limit = limit;
    this.key = '';
  }

  /** @param {import('./models.js').Models|null} models */
  setModels(models) {
    this.models = models;
    const empty = models && !models.groups.length;
    this.model.hidden = !this.selection && !models;
    this.model.classList.toggle('needs-provider', !!empty);
    if (empty) {
      this.modelLabel.hidden = this.model.disabled = false;
      this.model.textContent = 'Connect provider';
      this.model.setAttribute('aria-label', this.model.textContent);
      this.model.title = 'Connect a provider to start a chat';
      this.unavailable = true;
      this.updateStart();
      return;
    }
    this.model.disabled = !models?.groups.length;
    this.modelLabel.hidden = this.model.hidden;
    const pick = this.selection;
    this.unavailable = pick && (!models || !isOffered(models, pick.provider_id, pick.model));
    this.updateStart();
    this.model.textContent = [modelLabel(pick?.model ?? models?.default.model ?? 'Default'), effortLabel(pick?.reasoning)].filter(Boolean).join(' · ')
      + (this.unavailable ? ' unavailable' : '');
    const pickLabel = this.selection ?? models?.default;
    this.model.setAttribute('aria-label', 'Model · ' + this.model.textContent);
    this.model.title = pickLabel ? pickLabel.provider_id + ' · ' + pickLabel.model : '';
  }

  /**
   * @param {any[]} sessions
   * @param {QueuedAgent[]} queue
   * @param {number} [now]
   */
  render(sessions, queue, now = Date.now()) {
    // Resizing the window or returning from Appearance can rewrap the
    // draft without an input event. Unchanged measurements are cached.
    resizeMessageInput(this.text);
    // A new agent queues while every slot works or others wait ahead of it.
    const busy = agentsBusy(sessions, this.limit);
    const waiting = queue.length > 0;
    const used = sessions.filter(summary => summary.working || summary.pending_interactions > 0).length;
    this.capacityLine = `${used} of ${this.limit} agent slots${queue.length ? ` · ${queue.length} queued` : ''}`;

    this.start.textContent = busy || waiting ? 'Queue' : 'Send';
    this.start.classList.toggle('arrow', !busy && !waiting);
    this.updateStart();
    this.note.textContent = busy ? 'Starts when an agent is free.' : waiting ? 'Queued agents go first.' : '';
    if (!this.autonomy.value) this.note.textContent = 'Reconnecting for approval levels…';

    const briefs = loadBriefs();
    const query = this.filter.value.trim();
    const projects = this.hooks.projects?.();
    const others = peerSessions(projects, now);
    const open = (projects ?? []).filter(project => !project.saved && !project.loading);
    const single = open.length < 2;
    this.here = single || this.view.scope === 'one' ? '' : open.find(project => project.current)?.name ?? 'This project';
    const own = { sessions, queue };
    if (this.here) {
      sessions = [...sessions, ...others.sessions].sort((a, b) => (b.updated_at_ms ?? 0) - (a.updated_at_ms ?? 0));
      queue = [...queue, ...others.queue];
    }
    const [scopeBy, groupBy] = this.choices;
    scopeBy.hidden = single;
    groupBy.hidden = !this.here;
    const byProject = this.here && this.view.group === 'project';
    this.tools.hidden = !sessions.length && !queue.length && single;
    const key = JSON.stringify([this.root.hidden, this.here, byProject, this.mode, this.view.timing, this.selected, this.span, ...this.waits, sessions, queue, query, briefs, this.showOlder, this.limit, this.phone.matches, Math.floor(now / 60000)]);
    if (key === this.key) return;
    this.key = key;
    // Keep result activation in sync even when typing and pressing Enter
    // within the same animation frame.
    this.refilter = () => this.render(own.sessions, own.queue);
    const board = this.mode === 'board';
    const timeline = !board && this.view.timing === true;
    this.root.dataset.view = timeline ? 'timeline' : this.mode;
    this.timing.hidden = board;
    this.timing.setAttribute('aria-pressed', String(timeline));
    this.range.hidden = !timeline;
    for (const [mode, tab] of this.tabs) tab.setAttribute('aria-pressed', String(mode === this.mode));
    this.cards = [];
    this.firstId = null;
    const focused = document.activeElement?.closest?.('[data-session-id]');
    const focusId = focused?.dataset.sessionId;
    const focusAction = document.activeElement?.dataset.cardAction;
    const { columns, olderDone } = boardColumns(sessions, queue, briefs, { now, showOlder: this.showOlder, query });
    const groups = controlSections(columns, this.phone.matches, board);
    const sections = byProject ? projectSections(groups, open) : groups;
    const list = sections.flatMap(section => section.cards);
    const chosen = list.find(c => c.summary.id === this.selected) ?? list[0];
    if (this.current !== chosen?.summary.id) this.inspect.scrollTop = 0;
    this.current = chosen?.summary.id;
    this.firstId = list[0]?.summary.id;
    this.firstPeer = list[0]?.summary.peer;
    // A single finished chat opens directly in its detail pane.
    this.board.hidden = !board && !timeline && !query && !olderDone &&
      list.length === 1 && chosen.column === 'done' && !landable(chosen.summary);
    this.info.hidden = this.log.hidden = board || !chosen;
    this.info.replaceChildren();
    this.filterPrompts();
    this.root.classList.toggle('no-selection', !chosen && !board);
    if (!chosen || board) this.logKey = '';
    if (!board && chosen) {
      this.info.append(this.#card(chosen, now, true));
      this.#activity(chosen);
    }
    const noMatches = query && !list.length && !columns.needs.length;
    const none = !sessions.length && !queue.length;
    this.board.classList.toggle('is-empty', none || !!noMatches);
    if (none) {
      const welcome = el('section', 'mission-empty');
      welcome.append(el('h1', '', 'No active chats'),
        el('p', '', 'Start a chat to follow progress and review requests here.'));
      this.board.replaceChildren(welcome);
      return;
    }
    if (noMatches) {
      const message = liveRegion('status', 'p', 'meta', 'No matching agents.');
      this.board.replaceChildren(message, this.clear);
      return;
    }
    const focusedOlder = this.more && document.activeElement === this.more;
    this.more = null;
    const active = [], finished = [];
    const older = name => name === 'done' || name === 'recent' || name === 'older';
    if (byProject && olderDone > 0) sections.push({ name: 'older', title: 'Older', cards: [], empty: '' });
    const nodes = this.board.hidden ? [] : sections.filter(section => section.cards.length || (older(section.name) && olderDone > 0)).map(({ name, title, empty, cards }) => {
      const column = el('section', `column ${name === 'review' ? 'review-next' : name}`);
      column.setAttribute('aria-label', title);
      const heading = el('h2', 'label', title);
      heading.append(el('span', 'column-count', String(cards.length)));
      column.append(heading);
      if (!cards.length) column.append(el('p', 'meta column-empty', empty));
      for (const card of cards) column.append(board ? this.#card(card, now) : this.#row(card, now));
      if (older(name) && olderDone > 0) {
        const more = el('button', 'show-older', this.showOlder ? 'Hide older' : `Show ${olderDone} older`);
        more.setAttribute('aria-expanded', String(this.showOlder));
        more.addEventListener('click', () => {
          this.showOlder = !this.showOlder;
          this.hooks.rerender();
        });
        this.more = more;
        column.append(more);
      }
      if (board && !byProject) (['running','queued','paused'].includes(name) ? active : finished).push(column);
      return column;
    });
    if (timeline && chosen) {
      nodes.unshift(axis(now, this.span));
      nodes.push(el('div', 'run-key meta', 'Latest task · Stripes: waiting · Dashes: queued'));
    }
    if (active.length && finished.length) {
      this.board.replaceChildren(...[active, finished].map(group => {
        const lane = el('div', 'mission-lane');
        lane.append(...group);
        return lane;
      }));
    } else this.board.replaceChildren(...nodes);
    if (focusedOlder) (this.more ?? this.filter).focus({preventScroll:true});
    if (focusId && focusAction) {
      const card = [...this.board.querySelectorAll('[data-session-id]')].find(node => node.dataset.sessionId === focusId);
      const action = [...this.root.querySelectorAll('[data-card-action]')].find(node =>
        node.closest('[data-session-id]')?.dataset.sessionId === focusId && node.dataset.cardAction === focusAction && !node.disabled);
      (action ?? card?.querySelector('button') ?? this.filter).focus({preventScroll:true});
    }
  }

  /** Keep response editors mounted across view switches and refreshes. */
  filterPrompts() {
    this.inbox?.showOnly(this.mode === 'board' ? null : this.current);
  }

  revealPrompt(node) {
    if (this.mode !== 'board' && node.dataset.sessionId) {
      this.filter.value = '';
      this.selected = Number(node.dataset.sessionId);
      this.refilter();
    }
  }

  step(delta) {
    const index = this.cards.findIndex(button => button.getAttribute('aria-pressed') === 'true');
    const next = index < 0 ? this.cards.at(delta > 0 ? 0 : -1) : this.cards[index + delta];
    if (this.board.hidden) return next?.focus();
    next?.click();
    this.board.querySelector('[aria-pressed=true]')?.focus();
  }

  choose(id) {
    this.selected = id;
    this.refilter();
    if (this.view.timing || this.root.clientWidth <= 640) this.inspect.scrollIntoView({block:'start'});
  }

  #row(card, now) {
    const {summary:s} = card;
    const timeline = this.view.timing === true;
    const node = el('div', 'mission-row');
    node.dataset.sessionId = String(s.id);
    const pick = button('', () => this.choose(s.id), 'mission-pick' + (card.column === 'needs' ? ' asks' : ''));
    pick.setAttribute('aria-pressed', String(this.current === s.id));
    pick.dataset.cardAction = 'select';
    pick.addEventListener('keydown', e => this.navigate(e));
    const title = sessionTitle(s);
    pick.title = '#' + (s.peer?.id ?? s.id) + ' · ' + title;
    const meta = sessionMeta(s, null, now).text;
    const status = card.held ? 'Held' : card.queued ? 'Queued' : card.column === 'needs' ? meta
      : s.working ? 'Running' : landable(s) ? 'Review' : card.column === 'paused' ? cardActivity(card) : 'Done';
    const name = el('span', 'mission-name', title);
    pick.append(name);
    const project = this.here && this.view.group !== 'project' ? s.peer?.project.name ?? this.here : '';
    if (timeline) {
      const bar = track(card, now, this.span, this.waits.get(s.id));
      if (bar.title) pick.title += ' · ' + bar.title;
      if (project) name.append(el('span', 'mission-sub', project));
      pick.append(bar, el('span', 'mission-state', status));
    } else {
      const sub = card.column === 'needs' ? status : card.queued ? (card.held ? 'Held' : 'Waiting for a slot')
        : cardVerification(s)?.label || cardActivity(card) || modelLabel(s.model);
      if (sub || project) name.append(el('span', 'mission-sub', [project, sub].filter(Boolean).join(' · ')));
      if ((s.working || s.pending_interactions) && s.run_started_at_ms) pick.append(runClock(s.run_started_at_ms));
      else if (!['needs','paused'].includes(card.column)) pick.append(el('span', 'meta', meta));
    }
    node.append(pick);
    this.cards.push(pick);
    return node;
  }

  #activity(card) {
    if (!this.hooks.tail || this.root.hidden) return;
    const {summary:s} = card;
    const key = JSON.stringify([s.id, s.updated_at_ms, s.activity, s.pending_requests, s.working, card.queued]);
    if (key === this.logKey) return;
    this.logKey = key;
    this.log.replaceChildren();
    clearTimeout(this.timer);
    if (card.queued || s.peer) return;
    // Coalesce keyboard travel. Never append late results to another agent.
    this.timer = setTimeout(async () => {
      if (this.root.hidden || this.mode === 'board') { this.logKey = ''; return; }
      try {
        const snap = await this.hooks.tail(s.id);
        if (key !== this.logKey) return;
        const result = !s.working && card.column !== 'needs' && lastResult(snap);
        if (result && this.#result(s, result)) return;
        const lines = [];
        for (const {type,data} of snap.transcript ?? []) {
          if (type === 'tool_activity' || type === 'execution_group') {
            for (const tool of type === 'tool_activity' ? [data] : data.tools ?? []) {
              const { name, status } = tool;
              if (name !== 'discover_tools') lines.push([(name === 'bash' ? '$' : TOOL_TITLES[name] || name) + ' ' + summarizeArgs({ name, args: tool.arguments }),
                status === 'succeeded' ? '' : TOOL_STATUS[status]]);
            }
          } else if (type === 'assistant_message' && data.text) lines.push([data.text.replace(/(^|[^`\\])`([^`\n]+)`(?!`)/g, '$1$2'), 'Bonsai']);
        }
        if (!lines.length) return;
        this.log.append(el('h2', '', 'Recent activity'));
        for (const [text, status] of lines.slice(-4)) {
          const row = el('div');
          row.append(el('span', '', text), el('span', 'meta', status));
          this.log.append(row);
        }
      } catch {
        if (key === this.logKey) this.logKey = '';
      }
    }, 140);
  }

  /** What the latest turn left behind: what needs attention, its answer
   * and its files. Says whether there was anything to show. */
  #result(summary, result) {
    this.changed = null;
    const section = title => {
      const node = el('section', 'mission-result');
      node.append(el('h2', '', title));
      this.log.append(node);
      return node;
    };
    const steps = nextSteps(result);
    if (steps.length) {
      const list = el('ul');
      list.append(...steps.map(step => el('li', '', step)));
      section('Needs attention').append(list);
    }
    if (result.answer) {
      const answer = el('div', 'mission-answer md');
      answer.append(renderMarkdown(result.answer));
      section('Last answer').append(answer);
    }
    const { files } = result;
    if (files.length) {
      const node = section('Changed files');
      const list = el('ul', 'mission-files');
      for (const file of files.slice(0, FILES_SHOWN)) {
        const row = el('li');
        row.append(el('span', 'mono', file.path));
        // A file changed by a command has no counted lines.
        if (file.added_lines + file.removed_lines > 0) row.append(diffCounts(file.added_lines, file.removed_lines));
        list.append(row);
      }
      if (files.length > FILES_SHOWN) list.append(el('li', 'meta', `+${files.length - FILES_SHOWN} more`));
      node.append(list);
      // Work in a worktree already has this button. The next update of the
      // card draws it again without asking for the result.
      this.changed = summary.id;
      if (!landable(summary)) this.info.querySelector('.card-actions')?.append(this.#reviewButton(summary));
    }
    return steps.length > 0 || !!result.answer || files.length > 0;
  }

  /** The board shows whole cards. Beside a list, the detail leaves out what the
   * selected row already says: the age, the state and the checks.
   * @param {Card} card */
  #card(card, now, detail = false) {
    const { summary } = card;
    const node = el('article', `card${card.column === 'needs' ? ' attention' : ''}`);
    node.dataset.sessionId = String(summary.id);
    const open = el('button', 'card-open');
    const standalone = !detail || this.board.hidden;
    if (standalone) {
      this.cards.push(open);
      open.addEventListener('keydown', e => this.navigate(e));
    }
    open.dataset.cardAction = 'open';
    const meta = card.held ? { dot: '', tone: 'attention', text: 'Held' } : card.queued ? { dot: '', tone: '', text: 'Queued' } : sessionMeta(summary, null, now);
    const head = el('div', 'card-head');
    if (!detail) head.append(el('span', `dot${meta.dot ? ` ${meta.dot}` : ''}`));
    // A shortened prompt and its brief otherwise use both preview rows
    // for the same words. Let the board wrap the full text once.
    const title = sessionTitle(summary);
    const heading = !detail && title.endsWith('…') && card.brief?.startsWith(title.slice(0, -1))
      ? card.brief : title;
    const label = el(detail ? 'h2' : 'span', 'card-title', heading);
    label.title = heading;
    head.append(label);
    if (standalone) head.append(el('span', `meta-field${meta.tone ? ` ${meta.tone}` : ''}`, meta.text));
    if (detail) {
      node.setAttribute('aria-label', title);
      open.textContent = 'Open chat';
      node.append(head);
    } else open.append(head);
    const body = detail ? node : open;
    const { peer } = summary;
    if (peer && detail && card.column === 'needs') {
      body.append(el('p', 'card-brief', `Open ${peer.project.name} to reply.`));
    } else if (this.here && (detail || this.view.group !== 'project')) {
      body.append(el('p', 'card-worktree', peer?.project.name ?? this.here));
    }
    if (card.brief && card.brief !== heading) body.append(el('p', 'card-brief', card.brief));
    const progress = todoProgress(summary.todos);
    if (progress) {
      const wrapper = el('div', 'card-progress');
      const bar = el('progress');
      bar.max = progress.total;
      bar.value = progress.completed;
      bar.setAttribute('aria-label', progress.label);
      wrapper.append(bar, el('span', 'meta', progress.label));
      body.append(wrapper);
    }
    if (summary.worktree) body.append(el('p', 'card-worktree', landable(summary) ? `${summary.worktree.combined ? 'Combined result' : 'Unmerged worktree'} · inspect changes` : 'In its own worktree'));
    else if (landedLabel(summary.landed)) body.append(el('p', `card-landed ${summary.landed.outcome}`, landedLabel(summary.landed)));
    const activity = !detail && cardActivity(card);
    if (activity) body.append(el('p', 'card-activity mono', activity));
    const evidence = standalone && !card.queued && cardVerification(summary);
    if (evidence) {
      const badge = el('p', `verification ${evidence.tone}`, evidence.label);
      badge.title = `Last run · ${evidence.detail}`;
      body.append(badge);
    }
    const foot = el('div', 'card-foot meta');
    foot.append(el('span', 'card-model mono', modelLabel(summary.model)), el('span', 'mono', formatCost(summary.cost_micros)));
    body.append(foot);
    open.addEventListener('click', () => peer ? this.hooks.openPeer(peer) : this.hooks.open(summary.id));
    // The detail keeps everything you can do with the chat in one row.
    const actions = detail ? el('div', 'card-actions') : node;
    actions.append(open);
    if (detail) node.append(actions);
    // A peer id only makes sense in the other project's window.
    if (peer) return node;
    if (summary.loaded && !card.queued && card.column !== 'needs') {
      const action = summary.goal_state === 'active' ? 'pause' : summary.goal_state === 'paused' ? 'resume' : summary.working ? 'stop' : null;
      if (action) {
        const control = button(({pause:'Pause goal', resume:'Resume goal', stop:'Stop run'})[action], () => this.hooks.control(summary, action), 'card-cancel');
        control.dataset.cardAction = action;
        actions.append(control);
      }
    }
    if (card.held) {
      node.classList.add('attention');
      if (detail) actions.before(el('p', 'card-held', holdReason(card.reason)));
      else node.append(el('p', 'card-held', holdReason(card.reason)));
      const release = el('button', 'card-cancel strong', `Start at ${card.heldLevel ?? 'unknown level'}`);
      release.disabled = !LEVELS.includes(card.heldLevel) || card.reason === 'session_changed';
      release.dataset.cardAction = 'release';
      release.addEventListener('click', () => this.hooks.release(summary.id));
      actions.append(release);
    }
    const changed = detail && this.changed === summary.id && !summary.working && card.column !== 'needs';
    if ((landable(summary) || changed) && !card.queued) actions.append(this.#reviewButton(summary));
    if (card.queued) {
      const cancel = el('button', 'card-cancel', 'Remove from queue');
      cancel.dataset.cardAction = 'unqueue';
      cancel.addEventListener('click', () => this.hooks.unqueue(summary.id));
      actions.append(cancel);
    }
    return node;
  }

  #reviewButton(summary) {
    const review = button('Review changes', () => this.hooks.review(summary.id), 'card-cancel');
    review.dataset.cardAction = 'review';
    return review;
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

/** Suggestions and IME confirmation consume Enter before either composer. */
export function sendKey(e) {
  return e.key === 'Enter' && !e.shiftKey && !e.altKey && !e.repeat && !e.defaultPrevented && !e.isComposing;
}
