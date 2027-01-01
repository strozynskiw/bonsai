// Command palette (SPEC §4.3): one input over a filtered list. The selected
// row is marked with a leading `>` (no background highlight, per the picker
// rule) and details sit in their own right-aligned column.

import { TRUST_HINT, el, plural } from './dom.js';

/**
 * @typedef {{ id: string, group: string, label: string, home?: string, sessionId?: number, detail?: string, keywords?: string, run: () => void }} Command
 */

const PAGE_SIZE = 12;

/**
 * Builds the commands that make sense for the current state. Every entry maps
 * onto an action the server already exposes; nothing here is offered that
 * would be refused.
 *
 * @param {{
 *   session: null | { id: number, running: boolean, readOnly: boolean, stopping: boolean, goalState: string|null, hasChanges: boolean, worktree?: boolean, canMoveToWorktree?: boolean },
 *   sessions: { id: number, title: string, meta: string, project?: string }[],
 *   autonomy: null | { level: string, levels: { id: string, label: string, summary: string }[] },
 *   models?: null | { current: { provider_id: string, model: string } | null, choices: { provider_id: string, label: string, model: string }[] },
 *   mac: boolean, focused?: boolean, pending?: number, canGoHome?: boolean,
 * }} ctx
 * @param {{
 *   stop: () => void, review: () => void, newSession: () => void, focusMessage: () => void,
 *   editGoal: () => void, goal: (action: 'pause'|'resume'|'clear') => void,
 *   autonomy: (level: string) => void, select: (id: number) => void, home: () => void, currentSession: () => void,
 *   model?: (providerId: string, model: string) => void,
 *   land?: (action: 'merge'|'keep'|'discard') => void,
 *   continueInWorktree?: () => void,
 *   fork?: () => void, rewind?: () => void,
 *   exportSession?: (format: 'markdown'|'json') => void,
 *   openPlan?: () => void,
 *   setMode?: (mode: 'coding'|'planning') => void,
 *   context?: () => void, compact?: () => void, checks?: (kind: 'test'|'build') => void,
 *   startPlan?: (phase: number|null) => void,
 *   authorize?: () => void, settings?: () => void, toggleFocus?: () => void, find?: () => void, inbox?: () => void,
 *   library?: () => void, savePlan?: () => void,
 * }} act
 * @returns {Command[]}
 */
export function buildCommands(ctx, act) {
  /** @type {Command[]} */
  const commands = [];
  const mod = ctx.mac ? '⌘' : 'Ctrl+';
  const s = ctx.session;

  /** @param {string} id @param {string} group @param {string} label
   * @param {() => void} run @param {string} [detail] @param {string} [keywords] */
  function add(id, group, label, run, detail, keywords) {
    commands.push({ id, group, label, run, detail, keywords });
  }

  // Waiting for the busy checkout: move to a worktree, on the user's word only.
  if (s?.readOnly && s.canMoveToWorktree && act.continueInWorktree) {
    add('worktree-continue', 'Worktree', 'Continue in a worktree', act.continueInWorktree, 'stop waiting for the checkout', 'isolate move busy checkout parallel');
  }
  // The first row is preselected, so it must be safe to run by accident.
  if (s && !s.readOnly && (s.hasChanges || s.worktree)) add('review', 'Run', 'Open review', act.review, 'changed files', 'diff changes comments');
  if (s && !s.readOnly && !s.running && s.mode !== 'planning' && act.checks) {
    add('test', 'Run', 'Run tests', () => act.checks('test'), '/test', 'checks verify test suite');
    add('build', 'Run', 'Run build', () => act.checks('build'), '/build', 'checks verify compile');
  }
  // The commit form in Review, never a message to the model.
  if (s && !s.running && act.finish) {
    add('finish', 'Run', 'Commit changes…', act.finish, '/commit', 'finish git commit branch save ship');
  }
  if (s && !s.readOnly) {
    add('focus', 'Run', 'Write a message', act.focusMessage, `${mod}↵ sends`, 'composer focus prompt');
    if (s.running && !s.stopping) add('stop', 'Run', 'Stop the run', act.stop, `${mod}.`, 'interrupt cancel halt');
  }
  if (s && act.find) add('find-chat', 'View', 'Find in chat', act.find, mod + 'F', 'search messages code logs');
  if (s && act.context) add('context', 'View', 'Show context', act.context, 'what the next message sends', 'ctx tokens window size pin usage');
  if (s && !s.readOnly && !s.running && act.compact) {
    add('compact', 'Run', 'Compact now', act.compact, 'shorten older messages', 'context ctx summarize shrink tokens');
  }
  // The plan canvas (SPEC §5.4): open it any time; switching agents and
  // starting from the plan only while the session is idle and writable.
  if (s && act.openPlan) {
    add('plan-open', 'Plan', 'Open plan canvas', act.openPlan, s.hasPlan ? '' : 'no plan yet', 'plan document outline');
    if (s.canSavePlan && act.savePlan) add('plan-save', 'Plan', 'Save plan', act.savePlan, 'freeze this revision', 'library snapshot keep');
    if (!s.readOnly && !s.running && !s.stopping && act.setMode) {
      if (s.mode === 'planning') {
        add('mode-coding', 'Plan', 'Switch to the coding agent', () => act.setMode('coding'), 'keeps the conversation', 'code mode persona');
      } else {
        add('mode-planning', 'Plan', 'Switch to the plan agent', () => act.setMode('planning'), 'read-only', 'plan mode persona think');
      }
      if (s.hasPlan && act.startPlan) {
        add('plan-start', 'Plan', 'Start coding from the plan', () => act.startPlan(null), '/start', 'implement handoff build');
      }
    }
  }
  if (s && !s.readOnly) {
    const goal = s.goalState;
    add('goal-edit', 'Goal', goal ? 'Edit goal' : 'Set a goal', act.editGoal, goal ?? '', 'objective new');
    if (goal === 'active') add('goal-pause', 'Goal', 'Pause goal', () => act.goal('pause'));
    if (goal === 'paused') add('goal-resume', 'Goal', 'Resume goal', () => act.goal('resume'));
    if (goal) add('goal-clear', 'Goal', 'Clear goal', () => act.goal('clear'), undefined, 'remove delete');
  }
  // A finished worktree agent's changes: offered only once it is idle.
  if (s && !s.readOnly && !s.running && s.worktree && act.land) {
    add('worktree-merge', 'Worktree', 'Merge worktree into the checkout', () => act.land('merge'), 'apply its changes', 'land apply worktree changes');
    add('worktree-keep', 'Worktree', 'Keep worktree as a branch', () => act.land('keep'), 'save as Git branch', 'land branch worktree changes');
    add('worktree-discard', 'Worktree', 'Discard worktree', () => act.land('discard'), 'delete its changes', 'land drop delete worktree changes');
  }
  if (s && act.rewind) add('rewind', 'Run', 'Rewind to a checkpoint…', act.rewind, 'conversation, files or both', 'undo restore history recovery');
  if (s && !s.running && act.fork) add('fork', 'Run', 'Fork session…', act.fork, 'copy chat into a new worktree', 'branch copy history');
  if (s && !s.readOnly && act.aside) add('btw', 'Session', 'Ask a side question…', () => act.aside(), undefined, 'btw aside quick');
  if (s && !s.readOnly && act.rename) add('rename', 'Session', 'Rename chat…', act.rename, undefined, 'title name');
  // Export is a read: offered for any open session, read-only included.
  if (s && act.exportSession) {
    add('export-markdown', 'Session', 'Export transcript as Markdown', () => act.exportSession('markdown'), '.md', 'download save share file md');
    add('export-json', 'Session', 'Export transcript as JSON', () => act.exportSession('json'), '.json', 'download save share file');
  }
  if (s && ctx.focused != null && act.toggleFocus) {
    add('focus-mode', 'View', ctx.focused ? 'Exit focus mode' : 'Enter focus mode', act.toggleFocus, mod + '\\', 'layout sidebar panels');
  }
  add('new', 'Go to', 'New chat', act.newSession, undefined, 'agent session create start');
  if (ctx.pending != null && act.inbox) {
    add('inbox', 'Go to', 'Open inbox', act.inbox, ctx.pending ? `${ctx.pending} waiting` : 'Requests and results', 'needs you pending requests approvals questions');
  }
  if (s || ctx.canGoHome) add('home', 'Go to', 'Mission control', act.home, 'g m', 'home board agents activity running queue blockers');
  if (act.library) add('plans', 'Go to', 'Saved plans', act.library, 'plan library', 'plans saved load snapshot');
  if (act.settings) add('settings', 'Go to', 'Settings', act.settings, 'workspace and preferences', 'shortcuts keyboard notifications appearance density trust limits versions');
  for (const other of ctx.sessions) {
    const here = other.id === s?.id;
    commands.push({ id: `session-${other.id}`, group: 'Chat', label: other.title,
      detail: [`#${other.id}`, here ? 'current' : other.meta].filter(Boolean).join(' · '),
      keywords: `session agent #${other.id} ${other.meta} ${other.project ?? ''}`, run: here ? act.currentSession : () => act.select(other.id) });
  }
  if (ctx.autonomy && ctx.autonomy.levels.length > 1) {
    for (const level of ctx.autonomy.levels) {
      const current = level.id === ctx.autonomy.level;
      commands.push({
        id: `autonomy-${level.id}`,
        group: 'Autonomy',
        label: `Autonomy: ${level.label}`,
        detail: current ? 'current' : level.summary,
        keywords: `mode approval ${level.id}`,
        run: current ? () => {} : () => act.autonomy(level.id),
      });
    }
  }
  if (act.authorize) add('authorize', 'Settings', 'Connect a provider…', act.authorize, '/authorize', 'add new authorize credentials api key login models');
  // Keep the catalog after navigation. Switching reloads an idle session.
  if (s && !s.readOnly && !s.running && ctx.models && act.model) {
    const current = ctx.models.current;
    for (const choice of ctx.models.choices) {
      const here = current?.provider_id === choice.provider_id && current?.model === choice.model;
      commands.push({
        id: `model-${choice.provider_id}-${choice.model}`,
        group: 'Model',
        label: choice.model,
        detail: here ? `current · ${choice.label}` : choice.label,
        keywords: `switch ${choice.provider_id} ${choice.label}`,
        run: here ? () => {} : () => act.model(choice.provider_id, choice.model),
      });
    }
  }
  return commands;
}

// Groups after the current chat's own actions, which come first.
const LATER = ['Go to', 'Project', 'Chat', 'Autonomy', 'Settings', 'Model'];
const RECENT = 'bonsai.recentCommands';
// One Enter repeats the last command. Leave out what stops, removes or
// approves work, and chats and models, which have their own recent lists.
const REPEATABLE = /^(review|test|build|finish|focus|find-chat|context|plan-open|goal-edit|export-|focus-mode|new$|inbox|home|plans|settings|history)/;

/** The full palette: recently used, this chat, navigation, chats, settings.
 * @param {Command[]} commands @returns {Command[]} */
export function arrangeCommands(commands, storage = globalThis.localStorage) {
  let used = [];
  try {
    const saved = JSON.parse(storage.getItem(RECENT));
    if (Array.isArray(saved)) used = saved;
  } catch { /* nothing remembered */ }
  const items = commands.map(command => REPEATABLE.test(command.id) ? { ...command, run: () => {
    try { storage.setItem(RECENT, JSON.stringify([command.id, ...used.filter(id => id !== command.id)].slice(0, 9))); } catch { /* this page only */ }
    command.run();
  } } : command);
  const recent = used.map(id => items.find(item => item.id === id && REPEATABLE.test(id))).filter(Boolean).slice(0, 3);
  const rank = item => LATER.indexOf(item.group);
  return [
    ...recent.map(item => ({ ...item, group: 'Recent', home: item.group })),
    ...items.filter(item => !recent.includes(item)).sort((a, b) => rank(a) - rank(b)),
  ];
}

/**
 * Keeps commands whose text contains every query word, ranking label-prefix
 * matches first, then word-start matches; ties keep their original order.
 * @param {Command[]} commands
 * @param {string} query
 * @returns {Command[]}
 */
export function filterCommands(commands, query, grouped = false) {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return commands;
  // An explicit session number must never fall through to a longer number,
  // a similarly named chat or a model whose name includes the same digits.
  const number = words.find(word => /^#\d+$/.test(word));
  const first = words[0];
  const exact = words.join(' ');
  const startsWord = new RegExp(`(^|[\\s:#/._-])${escape(first)}`);
  // Stable buckets preserve catalog order for ties. Grouped model
  // results should retain provider order across all matches.
  const ranked = [[], [], [], []];
  for (const command of commands) {
    if (number && command.id !== 'session-' + number.slice(1) && String(command.sessionId) !== number.slice(1)) continue;
    const label = command.label.toLowerCase();
    // A recent command still answers to the group it came from.
    const group = (command.home ?? command.group).toLowerCase();
    const haystack = `${label} ${group} ${(command.keywords ?? '').toLowerCase()}`;
    if (!words.every(word => word === number || haystack.includes(word))) continue;
    const rank = grouped || label === exact || group + ' ' + label === exact ? 0
      : label.startsWith(first) ? 1 : startsWord.test(label) ? 2 : 3;
    ranked[rank].push(command);
  }
  return ranked.flat();
}

function escape(text) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

/** The palette dialog: arrows move, Enter runs, Esc closes. */
export class Palette {
  /** @type {Command[]} */ #all = [];
  /** @type {Element|null} */ #returnFocus = null;

  /**
   * @param {HTMLDialogElement} dialog
   * @param {HTMLInputElement} input
   * @param {HTMLElement} list
   */
  constructor(dialog, input, list) {
    this.dialog = dialog;
    this.input = input;
    this.placeholder = input.placeholder;
    const previous = dialog.querySelector('.previous');
    const next = dialog.querySelector('.next');
    const count = dialog.querySelector('output');
    this.keys = dialog.querySelector('.palette-keys');
    this.choices = new CommandList(input, list, command => {
      this.close();
      command.run();
    }, (start, end, total) => {
      count.textContent = total > PAGE_SIZE
        ? `${start + 1}–${end} of ${total}`
        : plural(total, 'result');
      previous.hidden = next.hidden = total <= PAGE_SIZE;
      previous.disabled = !start;
      next.disabled = end === total;
    });
    previous.addEventListener('click', () => this.choices.page(-1));
    next.addEventListener('click', () => this.choices.page(1));
    input.addEventListener('input', () => this.#filter());
    input.addEventListener('keydown', e => this.choices.key(e));
    dialog.addEventListener('close', () => {
      const target = this.#returnFocus;
      this.#returnFocus = null;
      // `close` fires after the command ran; keep any focus it moved.
      const active = document.activeElement;
      const untouched = !active || active === document.body || this.dialog.contains(active);
      if (untouched && target instanceof HTMLElement && target.isConnected) target.focus();
    });
    dialog.addEventListener('click', (e) => {
      if (e.target === dialog) dialog.close();
    });
  }

  get isOpen() {
    return this.dialog.open;
  }

  /** @param {Command[]} commands */
  open(commands, scope = '', grouped = false) {
    this.grouped = this.choices.grouped = grouped;
    this.modelEmpty = '';
    if (!grouped) this.choices.preview = this.choices.onTab = null;
    this.showKeys();
    this.dialog.setAttribute('aria-label', grouped ? 'Choose model' : 'Command palette');
    this.choices.list.setAttribute('aria-label', grouped ? 'Models' : 'Commands');
    this.dialog.classList.toggle('models', grouped);
    this.#all = commands;
    this.input.placeholder = scope || this.placeholder;
    this.input.setAttribute('aria-label', scope || this.placeholder);
    this.input.value = '';
    if (!this.dialog.open) {
      this.#returnFocus = document.activeElement;
      this.dialog.showModal();
    }
    this.#filter();
    this.input.focus();
  }

  /** Tab is only worth naming while the row on screen has an effort. */
  showKeys(effort = false) {
    this.keys.textContent = `↑ ↓ Move · ${effort ? 'Tab Effort · ' : ''}Enter Choose · Esc Close`;
  }

  replaceModels(commands, empty) {
    this.#all = commands;
    this.modelEmpty = empty;
    this.#filter();
  }

  close() {
    if (this.dialog.open) this.dialog.close();
  }

  #filter() {
    this.choices.show(filterCommands(this.#all, this.input.value, this.grouped), this.grouped ? (this.modelEmpty || 'No matching models') : 'No matches');
  }
}

/** Shared keyboard, touch and screen-reader selection for both pickers. */
class CommandList {
  /** @type {Command[]} */ #shown = [];
  #selected = 0;
  #start = 0;

  constructor(input, list, choose, onPage = null) {
    this.input = input;
    this.list = list;
    this.choose = choose;
    this.onPage = onPage;
    list.addEventListener('click', e => {
      const row = e.target.closest('[data-index]');
      if (row) this.#run(Number(row.dataset.index));
    });
  }

  show(commands, message = 'No matching commands') {
    this.#shown = commands;
    this.#render(0, message);
    this.#select(0);
  }

  // A preference write can finish after the selection or filter changes.
  refreshDetails() {
    for (const row of this.list.querySelectorAll('[data-index]')) {
      const command = this.#shown[Number(row.dataset.index)];
      row.querySelector('.detail').textContent = command.detail ?? '';
      row.title = [command.label, command.detail].filter(Boolean).join(' · ');
    }
  }

  // Keep the entire match set navigable, but only mount one page of a
  // potentially large catalog. Composer suggestions stay in a single list.
  #render(start, message) {
    this.#start = start;
    const total = this.#shown.length;
    const end = this.onPage ? Math.min(start + PAGE_SIZE, total) : total;
    const rows = this.#shown.slice(start, end).map((command, offset) => {
      const index = start + offset;
      const row = el('li');
      row.id = `${this.list.id}-${index}`;
      row.setAttribute('role', 'option');
      row.setAttribute('aria-posinset', String(index + 1));
      row.setAttribute('aria-setsize', String(total));
      row.dataset.index = String(index);
      row.title = [command.label, command.detail].filter(Boolean).join(' · ');
      const marker = el('span', 'marker');
      marker.setAttribute('aria-hidden', 'true');
      const repeat = this.grouped && offset && this.#shown[index - 1].group === command.group;
      const group = el('span', repeat ? 'visually-hidden' : 'group', command.group);
      const label = el('span', 'label', command.label);
      const detail = el('span', 'detail', command.detail ?? '');
      detail.classList.toggle('warn', !!command.tight);
      if (this.grouped) row.append(group, marker, label, el('span', 'size', command.size ?? ''), detail);
      else row.append(marker, group, label, detail);
      return row;
    });
    if (!rows.length) rows.push(el('li', 'empty', message));
    this.list.replaceChildren(...rows);
    this.list.scrollTop = 0;
    this.onPage?.(start, end, total);
  }

  page(delta) {
    const start = this.#start + delta * PAGE_SIZE;
    if (start < 0 || start >= this.#shown.length) return;
    this.input.focus({ preventScroll: true });
    this.#select(start);
  }

  #select(index) {
    if (!this.#shown.length) {
      this.preview?.(null);
      this.input.removeAttribute('aria-activedescendant');
      return;
    }
    this.#selected = (index + this.#shown.length) % this.#shown.length;
    const start = Math.floor(this.#selected / PAGE_SIZE) * PAGE_SIZE;
    if (this.onPage && start !== this.#start) this.#render(start);
    for (const row of this.list.querySelectorAll('[data-index]')) {
      const on = Number(row.getAttribute('data-index')) === this.#selected;
      row.setAttribute('aria-selected', String(on));
      /** @type {HTMLElement} */ (row.querySelector('.marker')).textContent = on ? '>' : '';
    }
    this.preview?.(this.#shown[this.#selected]);
    // Last, because a longer preview makes the list above it shorter.
    this.list.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' });
    this.input.setAttribute('aria-activedescendant', `${this.list.id}-${this.#selected}`);
  }

  #run(index) {
    const command = this.#shown[index];
    if (!command) return;
    this.choose(command);
  }

  /** @param {KeyboardEvent} e */
  key(e) {
    if (e.isComposing || e.defaultPrevented) return;
    if (this.onPage && (e.key === 'PageDown' || e.key === 'PageUp')) {
      e.preventDefault();
      this.page(e.key === 'PageDown' ? 1 : -1);
    } else if (e.key === 'ArrowDown' || (e.key === 'n' && e.ctrlKey)) {
      e.preventDefault();
      this.#select(this.#selected + 1);
    } else if (e.key === 'ArrowUp' || (e.key === 'p' && e.ctrlKey)) {
      e.preventDefault();
      this.#select(this.#selected - 1);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      this.#run(this.#selected);
    } else if (e.key === 'Tab' && !e.shiftKey && this.onTab?.()) e.preventDefault();
  }
}

// Navigation, editors and the project's own checks are available directly.
// Changes to a run, model or permission level still require an explicit
// palette choice.
const shortcuts = [
  ['commands', '', 'All commands'],
  ['btw', 'btw'],
  ['inbox', 'inbox'],
  ['model', 'model-', 'Switch model'],
  ['context', 'context'],
  ['compact', 'compact'],
  ['goal', 'goal-', 'Manage goal'],
  ['test', 'test'],
  ['build', 'build'],
  ['commit', 'finish'],
  ['finish', 'finish'],
  ['plan', 'plan-open'],
  ['review', 'review'],
  ['mode', 'mode-', 'Choose agent mode'],
  ['autonomy', 'autonomy-', 'Change approval level'],
  ['fork', 'fork'],
  ['rename', 'rename'],
  ['rewind', 'rewind'],
  ['export', 'export-', 'Export transcript'],
  ['session', 'session-', 'Switch session'],
  ['new', 'new'],
  ['plans', 'plans'],
  ['home', 'home'],
  ['settings', 'settings'],
  ['authorize', 'authorize'],
];

const slashToken = /^\/[a-z]*$/i;

export function slashCommands(value, commands, open) {
  if (!slashToken.test(value)) return [];
  const query = value.slice(1).toLowerCase();
  const matches = [];
  for (const [name, id, label] of shortcuts) {
    if (!name.startsWith(query)) continue;
    const items = label ? commands.filter(c => c.id.startsWith(id)) : commands.filter(c => c.id === id);
    if (!items.length) continue;
    const picker = label && !(name === 'goal' && items.length === 1);
    const row = { id: name, group: '', label: '/' + name, detail: picker ? label : items[0].label,
      run: picker ? () => open(items, name === 'commands' ? '' : label) : items[0].run };
    // /mode must win over the longer /model prefix.
    if (name === query) matches.unshift(row);
    else matches.push(row);
  }
  return matches;
}

function typoDistance(a, b) {
  let row = Array.from({ length: b.length + 1 }, (_, i) => i), above;
  for (let i = 1; i <= a.length; i++) {
    const next = [i];
    for (let j = 1; j <= b.length; j++) {
      next[j] = Math.min(row[j - 1] + Number(a[i - 1] !== b[j - 1]), row[j] + 1, next[j - 1] + 1);
      // Swapped neighbors are one slip.
      if (above && j > 1 && a[i - 1] === b[j - 2] && a[i - 2] === b[j - 1]) next[j] = Math.min(next[j], above[j - 2] + 1);
    }
    [above, row] = [row, next];
  }
  return row[b.length];
}

/** What to tell someone about to send a lone `/word` to the model as text.
 * Null when the message is not one. Without `commands`, no chat is open. */
export function strayCommand(text, commands) {
  const word = /^\/([a-z][a-z-]*)$/i.exec(text)?.[1].toLowerCase();
  if (!word) return null;
  const again = 'Press Send again to send it as text.';
  if (!commands) return `Commands work once a chat is open. ${again}`;
  const names = slashCommands('/', commands, () => {}).map(row => row.id);
  if (names.includes(word)) return `Choose /${word} from the list to run it. ${again}`;
  const [near] = names.map(name => [typoDistance(word, name), name])
    .filter(([distance]) => distance <= (word.length > 4 ? 2 : 1)).sort((a, b) => a[0] - b[0] || Math.abs(a[1].length - word.length) - Math.abs(b[1].length - word.length));
  return `No /${word} command here.${near ? ` Did you mean /${near[1]}?` : ''} ${again}`;
}

// Match the agent's word boundaries. Never search an email address, MCP
// reference or a partial selection in the middle of a path.
export function mentionAt(text, caret) {
  if (caret < text.length && !/[\s,;:!?)\]}>"'\x60]/.test(text[caret])) return null;
  const before = text.slice(Math.max(0, caret - 260), caret);
  const match = /(?:^|[\s([{<"'\x60])(@(?:\{([^}\n:]*)|([^\s,;:!?)\]}>"'\x60{]*)))$/.exec(before);
  if (!match) return null;
  const query = match[2] ?? match[3];
  if (query.length > 256 || query.startsWith('/') || query.startsWith('~') || query.split('/').includes('..')) return null;
  return { start: caret - match[1].length, query };
}

export function fileToken(path) {
  return /^[\p{L}\p{N}_./-]+$/u.test(path) ? '@' + path : '@{' + path.replace(/[\\}]/g, '\\$&') + '}';
}

export function wireCompletions(input, popup, { commands, open, generation, search }) {
  const list = popup.querySelector('ul');
  let session, draft, caret, timer, request;
  const current = () => session === generation() && input.value === draft &&
    input.selectionStart === caret && input.selectionEnd === caret;
  const close = () => {
    clearTimeout(timer);
    request?.abort();
    popup.hidden = true;
    input.removeAttribute('aria-activedescendant');
  };
  const choices = new CommandList(input, list, selected => {
    close();
    if (!current()) return;
    if (selected.path) {
      const token = mentionAt(draft, caret);
      if (!token) return;
      const end = caret + Number(draft.startsWith('@{', token.start) && draft[caret] === '}');
      const gap = end === draft.length ? ' ' : '';
      input.setRangeText(fileToken(selected.path) + gap, token.start, end, 'end');
      input.dispatchEvent(new Event('input'));
      // Mid-sentence insertion can itself look like an unfinished mention.
      clearTimeout(timer);
      return;
    }
    // The run may have changed since the user opened the list.
    const action = slashCommands(draft, commands(), open).find(c => c.id === selected.id);
    if (!action) return;
    input.value = '';
    input.dispatchEvent(new Event('input'));
    action.run();
  });
  const show = (rows, message) => {
    popup.hidden = false;
    choices.show(rows, message);
  };
  const lookup = async query => {
    if (!current()) return;
    request = new AbortController();
    const { signal } = request;
    try {
      const { files, partial } = await search(query, signal);
      if (signal.aborted || !current()) return;
      const rows = files.map(path => {
        const split = path.lastIndexOf('/') + 1;
        return { path, label: path.slice(split), detail: path.slice(0, split), group: '' };
      });
      show(rows, partial ? 'No match in indexed files' : 'No matching files');
    } catch (error) {
      if (!signal.aborted && current()) show([], error.code === 'workspace_untrusted'
        ? TRUST_HINT : 'File suggestions unavailable');
    }
  };
  input.addEventListener('input', e => {
    close();
    if (e.isComposing || e.inputType === 'insertFromPaste') return;
    draft = input.value;
    session = generation();
    caret = input.selectionStart;
    if (!current()) return;
    const token = mentionAt(draft, caret);
    popup.classList.toggle('files', !!token);
    if (token) timer = setTimeout(() => lookup(token.query), 120);
    else if (slashToken.test(draft) && caret === draft.length) {
      const rows = slashCommands(draft, commands(), open);
      if (rows.length) show(rows);
    }
  });
  input.addEventListener('blur', close);
  input.addEventListener('pointerdown', close);
  list.addEventListener('mousedown', e => e.preventDefault());
  input.addEventListener('keydown', e => {
    if (e.isComposing || e.defaultPrevented) return;
    if (e.key === 'Escape') {
      if (!popup.hidden) e.preventDefault();
      close();
    } else if (popup.hidden || ['Control', 'Meta', 'Shift', 'Alt'].includes(e.key)) {
      return;
    } else if (!current() || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || ['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(e.key)) {
      close();
    } else if (input.hasAttribute('aria-activedescendant')) choices.key(e);
  }, true); // Choose a completion before the form's Enter-to-send handler.
}
