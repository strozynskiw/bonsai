// Command palette (SPEC §4.3): one input over a filtered list. The selected
// row is marked with a leading `>` (no background highlight, per the picker
// rule) and details sit in their own right-aligned column.

/**
 * @typedef {{ id: string, group: string, label: string, sessionId?: number, detail?: string, keywords?: string, run: () => void }} Command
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
  if (ctx.pending != null && act.inbox) {
    commands.push({ id: 'inbox', group: 'Go to', label: 'Open inbox', detail: ctx.pending ? `${ctx.pending} waiting` : 'Requests and results',
      keywords: 'needs you pending requests approvals questions', run: act.inbox });
  }
  if (s && !s.readOnly) {
    if (s.running && !s.stopping) commands.push({ id: 'stop', group: 'Run', label: 'Stop the run', detail: `${mod}.`, keywords: 'interrupt cancel halt', run: act.stop });
    if (s.hasChanges || s.worktree) commands.push({ id: 'review', group: 'Run', label: 'Open review', detail: 'changed files', keywords: 'diff changes comments', run: act.review });
    commands.push({ id: 'focus', group: 'Run', label: 'Write a message', detail: `${mod}↵ sends`, keywords: 'composer focus prompt', run: act.focusMessage });
    const goal = s.goalState;
    commands.push({ id: 'goal-edit', group: 'Goal', label: goal ? 'Edit goal' : 'Set a goal', detail: goal ?? '', keywords: 'objective new', run: act.editGoal });
    if (goal === 'active') commands.push({ id: 'goal-pause', group: 'Goal', label: 'Pause goal', run: () => act.goal('pause') });
    if (goal === 'paused') commands.push({ id: 'goal-resume', group: 'Goal', label: 'Resume goal', run: () => act.goal('resume') });
    if (goal) commands.push({ id: 'goal-clear', group: 'Goal', label: 'Clear goal', keywords: 'remove delete', run: () => act.goal('clear') });
  }
  if (s && ctx.focused != null && act.toggleFocus) {
    commands.push({ id: 'focus-mode', group: 'View', label: ctx.focused ? 'Exit focus mode' : 'Enter focus mode',
      detail: mod + '\\', keywords: 'layout sidebar panels', run: act.toggleFocus });
  }
  // Waiting for the busy checkout: move to a worktree, on the user's word only.
  if (s?.readOnly && s.canMoveToWorktree && act.continueInWorktree) {
    commands.push({ id: 'worktree-continue', group: 'Worktree', label: 'Continue in a worktree', detail: 'stop waiting for the checkout', keywords: 'isolate move busy checkout parallel', run: act.continueInWorktree });
  }
  if (s && act.find) commands.push({ id: 'find-chat', group: 'View', label: 'Find in chat',
    detail: mod + 'F', keywords: 'search messages code logs', run: act.find });
  if (s && !s.running && act.fork) commands.push({ id: 'fork', group: 'Run', label: 'Fork session…', detail: 'copy chat into a new worktree', keywords: 'branch copy history', run: act.fork });
  if (s && act.rewind) commands.push({ id: 'rewind', group: 'Run', label: 'Rewind to a checkpoint…', detail: 'conversation, files or both', keywords: 'undo restore history recovery', run: act.rewind });
  if (s && act.context) commands.push({ id: 'context', group: 'View', label: 'Show context', detail: 'what the next message sends', keywords: 'ctx tokens window size pin usage', run: act.context });
  if (s && !s.readOnly && !s.running && act.compact) {
    commands.push({ id: 'compact', group: 'Run', label: 'Compact now', detail: 'shorten older messages', keywords: 'context ctx summarize shrink tokens', run: act.compact });
  }
  if (s && !s.readOnly && !s.running && s.mode !== 'planning' && act.checks) {
    commands.push(
      { id: 'test', group: 'Run', label: 'Run tests', detail: '/test', keywords: 'checks verify test suite', run: () => act.checks('test') },
      { id: 'build', group: 'Run', label: 'Run build', detail: '/build', keywords: 'checks verify compile', run: () => act.checks('build') },
    );
  }
  // The commit form in Review, never a message to the model.
  if (s && !s.running && act.finish) {
    commands.push({ id: 'finish', group: 'Run', label: 'Commit changes…', detail: '/commit', keywords: 'finish git commit branch save ship', run: act.finish });
  }
  // A finished worktree agent's changes: offered only once it is idle.
  if (s && !s.readOnly && !s.running && s.worktree && act.land) {
    commands.push(
      { id: 'worktree-merge', group: 'Worktree', label: 'Merge worktree into the checkout', detail: 'apply its changes', keywords: 'land apply worktree changes', run: () => act.land('merge') },
      { id: 'worktree-keep', group: 'Worktree', label: 'Keep worktree as a branch', detail: 'save as Git branch', keywords: 'land branch worktree changes', run: () => act.land('keep') },
      { id: 'worktree-discard', group: 'Worktree', label: 'Discard worktree', detail: 'delete its changes', keywords: 'land drop delete worktree changes', run: () => act.land('discard') },
    );
  }
  // The plan canvas (SPEC §5.4): open it any time; switching agents and
  // starting from the plan only while the session is idle and writable.
  if (s && act.openPlan) {
    commands.push({ id: 'plan-open', group: 'Plan', label: 'Open plan canvas', detail: s.hasPlan ? '' : 'no plan yet', keywords: 'plan document outline', run: act.openPlan });
    if (s.canSavePlan && act.savePlan) commands.push({ id: 'plan-save', group: 'Plan', label: 'Save plan', detail: 'freeze this revision', keywords: 'library snapshot keep', run: act.savePlan });
    if (!s.readOnly && !s.running && act.setMode) {
      if (s.mode === 'planning') {
        commands.push({ id: 'mode-coding', group: 'Plan', label: 'Switch to the coding agent', detail: 'keeps the conversation', keywords: 'code mode persona', run: () => act.setMode('coding') });
      } else {
        commands.push({ id: 'mode-planning', group: 'Plan', label: 'Switch to the plan agent', detail: 'read-only', keywords: 'plan mode persona think', run: () => act.setMode('planning') });
      }
      if (s.hasPlan && act.startPlan) {
        commands.push({ id: 'plan-start', group: 'Plan', label: 'Start coding from the plan', detail: '/start', keywords: 'implement handoff build', run: () => act.startPlan(null) });
      }
    }
  }
  // Export is a read: offered for any open session, read-only included.
  if (s && act.exportSession) {
    commands.push(
      { id: 'export-markdown', group: 'Session', label: 'Export transcript as Markdown', detail: '.md', keywords: 'download save share file md', run: () => act.exportSession('markdown') },
      { id: 'export-json', group: 'Session', label: 'Export transcript as JSON', detail: '.json', keywords: 'download save share file', run: () => act.exportSession('json') },
    );
  }
  commands.push({ id: 'new', group: 'Session', label: 'New agent', keywords: 'chat session create start spawn', run: act.newSession });
  if (act.authorize) commands.push({ id: 'authorize', group: 'Settings', label: 'Connect a provider…', detail: '/authorize', keywords: 'add new authorize credentials api key login models', run: act.authorize });
  if (act.settings) commands.push({ id: 'settings', group: 'Go to', label: 'Settings', detail: 'workspace and preferences', keywords: 'shortcuts keyboard notifications appearance density trust limits versions', run: act.settings });
  if (act.library) commands.push({ id: 'plans', group: 'Go to', label: 'Saved plans', detail: 'plan library', keywords: 'plans saved load snapshot', run: act.library });
  if (s || ctx.canGoHome) commands.push({ id: 'home', group: 'Go to', label: 'Mission control', detail: 'g m', keywords: 'home board agents', run: act.home });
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
  for (const other of ctx.sessions) {
    const here = other.id === s?.id;
    commands.push({ id: `session-${other.id}`, group: 'Go to', label: other.title,
      detail: [`#${other.id}`, here ? 'current' : other.meta].filter(Boolean).join(' · '),
      keywords: `session agent chat #${other.id} ${other.meta} ${other.project ?? ''}`, run: here ? act.currentSession : () => act.select(other.id) });
  }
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
  const scored = [];
  commands.forEach((command, index) => {
    if (number && command.id !== 'session-' + number.slice(1) && String(command.sessionId) !== number.slice(1)) return;
    const label = command.label.toLowerCase();
    const haystack = `${label} ${command.group.toLowerCase()} ${(command.keywords ?? '').toLowerCase()}`;
    if (!words.every((word) => word === number || haystack.includes(word))) return;
    const rank = label === exact || command.group.toLowerCase() + ' ' + label === exact ? -1 : label.startsWith(first) ? 0 : startsWord.test(label) ? 1 : 2;
    scored.push({ command, rank, index });
  });
  if (!grouped) scored.sort((a, b) => a.rank - b.rank || a.index - b.index);
  return scored.map((entry) => entry.command);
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
        : total === 1 ? '1 result' : `${total} results`;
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
    this.keys.textContent = `↑ ↓ Move · ${commands.some(item => item.spec?.efforts?.length) ? 'Tab Effort · ' : ''}Enter Choose · Esc Close`;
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
      const row = document.createElement('li');
      row.id = `${this.list.id}-${index}`;
      row.setAttribute('role', 'option');
      row.setAttribute('aria-posinset', String(index + 1));
      row.setAttribute('aria-setsize', String(total));
      row.dataset.index = String(index);
      row.title = [command.label, command.detail].filter(Boolean).join(' · ');
      const marker = document.createElement('span');
      marker.className = 'marker';
      marker.setAttribute('aria-hidden', 'true');
      const group = document.createElement('span');
      group.className = this.grouped && offset && this.#shown[index - 1].group === command.group
        ? 'visually-hidden' : 'group';
      group.textContent = command.group;
      const label = document.createElement('span');
      label.className = 'label';
      label.textContent = command.label;
      const detail = document.createElement('span');
      detail.className = 'detail';
      detail.textContent = command.detail ?? '';
      detail.classList.toggle('warn', !!command.tight);
      const size = document.createElement('span');
      size.className = 'size';
      size.textContent = command.size ?? '';
      if (this.grouped) row.append(group, marker, label, size, detail);
      else row.append(marker, group, label, detail);
      return row;
    });
    if (!rows.length) {
      const empty = document.createElement('li');
      empty.className = 'empty';
      empty.textContent = message;
      rows.push(empty);
    }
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
      if (on) row.scrollIntoView({ block: 'nearest' });
    }
    this.preview?.(this.#shown[this.#selected]);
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
  const names = shortcuts.map(([name]) => name).filter(name => slashCommands('/' + name, commands, () => {}).some(row => row.id === name));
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
        ? 'File suggestions need a trusted workspace' : 'File suggestions unavailable');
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
  });
}
