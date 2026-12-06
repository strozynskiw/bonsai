// DOM rendering. Every text from the server goes through textContent or the
// safe markdown renderer; nothing is assigned as HTML.
import { renderMarkdown } from './markdown.js';

const DIFF_PREVIEW_LINES = 12;

/** @param {string} tag @param {string} [className] @param {string} [text] */
export function el(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

/** Keeps the transcript container in sync with `items`, rebuilding only
 * items whose version changed. Returns true when it appended or replaced. */
export function renderTranscript(container, items, cache) {
  if (!items.length) {
    if (!container.querySelector('.empty')) {
      container.replaceChildren(el('div', 'empty', 'No messages yet. Send one to start the run.'));
    }
    cache.clear();
    return false;
  }
  container.querySelector('.empty')?.remove();
  const keep = new Set(items.map((item) => item.key));
  for (const [key, entry] of cache) {
    if (!keep.has(key)) {
      entry.node.remove();
      cache.delete(key);
    }
  }
  let changed = false;
  let previous = null;
  for (const item of items) {
    let entry = cache.get(item.key);
    if (!entry || entry.version !== item.version) {
      const node = renderItem(item);
      if (entry) entry.node.replaceWith(node);
      entry = { node, version: item.version };
      cache.set(item.key, entry);
      changed = true;
    }
    const expected = previous ? previous.nextSibling : container.firstChild;
    if (expected !== entry.node) {
      container.insertBefore(entry.node, expected);
      changed = true;
    }
    previous = entry.node;
  }
  return changed;
}

function renderItem(item) {
  switch (item.kind) {
    case 'user':
      return speaker('user', 'You', el('div', 'body', item.text + (item.queued ? ` · ${item.queued}` : '')));
    case 'assistant': {
      const body = el('div', `body md${item.streaming ? ' streaming' : ''}`);
      body.append(renderMarkdown(item.text));
      return speaker('assistant', 'bonsai', body);
    }
    case 'reasoning': {
      const details = el('details', 'item reasoning');
      details.append(el('summary', '', item.streaming ? 'Thinking…' : 'Thought'), el('div', 'body', item.text));
      return details;
    }
    case 'tool':
      return renderTool(item);
    case 'completion':
      return renderCompletion(item.report);
    case 'error':
      return el('div', 'item error', item.text);
    default:
      return el('div', 'item notice', item.text ?? '');
  }
}

function speaker(kind, who, body) {
  const node = el('div', `item ${kind}`);
  node.append(el('div', 'who', who), body);
  return node;
}

function renderTool(item) {
  if (item.diff) return renderEdit(item);
  const failed = item.status === 'failed' || item.status === 'interrupted';
  const details = el('details', `item tool${failed ? ' failed' : ''}`);
  const summary = el('summary');
  summary.append('▸ ', el('span', 'name', item.name), ` ${summarizeArgs(item.args)}`);
  if (item.status !== 'succeeded') summary.append(el('span', 'meta', ` · ${item.status}`));
  details.append(summary);
  const content = item.content;
  if (content?.type === 'command') {
    const text = [content.stdout, content.stderr].filter(Boolean).join('\n');
    const notes = [];
    if (content.timed_out) notes.push('timed out');
    if (content.truncation) notes.push('output truncated');
    const status = content.exit_code === null || content.exit_code === undefined ? '?' : content.exit_code;
    const tail = `exit ${status}${notes.length ? ` · ${notes.join(' · ')}` : ''}`;
    details.append(el('pre', '', `$ ${content.rendered ?? ''}\n${text}\n${tail}`));
  } else if (item.output || item.preview) {
    details.append(el('pre', '', item.output || item.preview));
  }
  return details;
}

function summarizeArgs(raw) {
  try {
    const args = JSON.parse(raw ?? '{}');
    const value = args.path ?? args.file_path ?? args.pattern ?? args.command ?? args.query ?? args.url;
    if (typeof value === 'string') return value.length > 80 ? `${value.slice(0, 80)}…` : value;
  } catch {
    // Arguments are a raw JSON string and may be partial; fall through.
  }
  return '';
}

function renderEdit(item) {
  const card = el('div', 'item edit-card');
  const head = el('div', 'edit-head');
  head.append(el('span', 'path', item.diff.path), counts(item.diff.added_lines, item.diff.removed_lines));
  const extra = item.diff.additional_files?.length;
  if (extra) head.append(el('span', 'meta', `+${extra} more file${extra > 1 ? 's' : ''}`));
  card.append(head);
  const diff = el('div', 'diff');
  let shown = 0;
  let total = 0;
  for (const hunk of item.diff.hunks ?? []) {
    for (const line of hunk.lines ?? []) {
      total += 1;
      if (shown >= DIFF_PREVIEW_LINES) continue;
      const sign = line.kind === 'added' ? '+' : line.kind === 'removed' ? '−' : ' ';
      diff.append(el('div', line.kind, `${sign} ${line.content}`));
      shown += 1;
    }
  }
  if (total > shown) diff.append(el('div', 'more', `${total - shown} more lines`));
  if (item.diff.truncated) diff.append(el('div', 'more', 'Diff truncated by the server'));
  card.append(diff);
  return card;
}

function counts(added, removed) {
  const node = el('span', 'mono');
  node.append(el('span', 'plus', `+${added ?? 0}`), ' ', el('span', 'minus', `−${removed ?? 0}`));
  return node;
}

function renderCompletion(report) {
  const node = el('div', 'item completion');
  node.append(el('h3', '', `Completion report · ${report?.status ?? 'unknown'}`));
  const list = el('ul');
  const files = report?.changed_files?.length ?? 0;
  list.append(el('li', '', `${files} changed file${files === 1 ? '' : 's'}`));
  list.append(el('li', '', report?.verification ? 'Verification ran' : 'No verification recorded'));
  for (const caveat of report?.caveats ?? []) list.append(el('li', '', caveat));
  node.append(list);
  return node;
}

/** Interaction cards with only the advertised decisions. */
export function renderPending(container, pending, onAnswer) {
  container.replaceChildren(...pending.map((request) => renderPrompt(request, onAnswer)));
}

const DECISION_LABELS = {
  allow_once: 'Allow once',
  allow_matching: 'Allow matching',
  allow_for_project: 'Allow for project',
  allow_for_session: 'Allow for session',
  deny_for_project: 'Deny for project',
  deny: 'Deny',
};

function renderPrompt(request, onAnswer) {
  const card = el('div', 'prompt');
  const error = el('div', 'error');
  error.setAttribute('role', 'alert');
  const actions = el('div', 'actions');
  const buttons = [];
  const answer = async (value) => {
    for (const b of buttons) b.disabled = true;
    error.textContent = '';
    try {
      await onAnswer(request, value);
    } catch (e) {
      error.textContent = `Not answered: ${e.code ?? e.message}`;
      for (const b of buttons) b.disabled = false;
    }
  };
  const add = (label, value, primary) => {
    const button = el('button', `button${primary ? ' primary' : ''}`, label);
    button.type = 'button';
    button.addEventListener('click', () => answer(value));
    buttons.push(button);
    actions.append(button);
  };
  if (request.kind === 'question') {
    card.append(el('div', 'title', request.header || 'Question'), el('div', '', request.prompt ?? ''));
    (request.options ?? []).forEach((option, index) => add(option.label, { kind: 'question', choices: [index] }, index === 0));
    add('Dismiss', { kind: 'question', choices: null }, false);
  } else {
    const kind = request.kind === 'sandbox' ? 'sandbox' : 'permission';
    card.append(el('div', 'title', promptTitle(request)), el('div', 'detail', promptDetail(request)));
    (request.decisions ?? []).forEach((decision, index) =>
      add(DECISION_LABELS[decision] ?? decision, { kind, decision }, index === 0),
    );
  }
  card.append(actions, error);
  return card;
}

function promptTitle(request) {
  switch (request.kind) {
    case 'sandbox':
      return 'Run outside the sandbox?';
    case 'web_domain':
      return `Fetch from ${request.host}?`;
    case 'extension':
      return `Use ${request.server} tool?`;
    case 'hook_trust':
      return `Trust hook ${request.name}?`;
    default:
      return 'Permission needed';
  }
}

function promptDetail(request) {
  return request.command ?? request.url ?? request.args_preview ?? request.action_preview ?? '';
}

/** Goal, todos, usage and changed files in the context panel. */
export function renderContext(dom, session, actions) {
  const goal = session?.goal;
  if (!goal) {
    dom.goal.replaceChildren(el('div', 'meta', 'No goal set.'));
  } else {
    const box = el('div');
    box.append(el('div', 'objective', goal.objective));
    box.append(el('div', 'meta', `${goal.state}${session.goalElapsedMs != null ? ` · ${formatDuration(session.goalElapsedMs)}` : ''}`));
    const row = el('div', 'actions');
    const controls = goal.state === 'active' ? ['pause', 'clear'] : goal.state === 'paused' ? ['resume', 'clear'] : ['clear'];
    for (const action of controls) {
      const b = el('button', '', action[0].toUpperCase() + action.slice(1));
      b.type = 'button';
      b.addEventListener('click', () => actions.goal(action));
      row.append(b);
    }
    box.append(row);
    dom.goal.replaceChildren(box);
  }
  const todos = session?.todos ?? [];
  const done = todos.filter((t) => t.status === 'completed').length;
  dom.todoCount.textContent = todos.length ? `${done} of ${todos.length}` : '';
  dom.todos.replaceChildren(
    ...(todos.length
      ? todos.map((t) => {
          const li = el('li', t.status);
          li.append(el('span', 'mark'), el('span', '', t.content));
          return li;
        })
      : [el('li', 'meta', 'No todos.')]),
  );
  const usage = session?.usage;
  dom.usageDetail.textContent = usage
    ? `${formatTokens(usage.prompt_tokens + usage.completion_tokens)} tokens · ${formatCost(usage.cost_micros)}`
    : '';
  const files = [...(session?.files ?? new Map())];
  dom.files.replaceChildren(
    ...(files.length
      ? files.map(([path, c]) => {
          const li = el('li');
          li.append(el('span', '', path), el('span', 'counts', `+${c.added} −${c.removed}`));
          return li;
        })
      : [el('li', 'meta', 'No changes yet.')]),
  );
}

export function formatCost(micros) {
  return micros == null ? 'cost unknown' : `$${(micros / 1e6).toFixed(2)}`;
}

export function formatTokens(n) {
  return n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n ?? 0);
}

function formatDuration(ms) {
  const s = Math.floor(ms / 1000);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}
