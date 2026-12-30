import { el, selectField } from './dom.js';
// Document, Board and Graph project the same plan. Dependency IDs never come
// from labels or array positions; old checklists simply have no edges.
import { renderMarkdown } from './markdown.js';

export const taskState = (task) => task.status === 'in_progress' ? 'in_progress' : task.done || task.status === 'done' ? 'done' : 'todo';
export const STATE_LABEL = { todo: 'To do', in_progress: 'In progress', done: 'Done' };

export function planTasks(plan, parallel = false) {
  const rows = [];
  const add = (tasks, phase, group) => (tasks ?? []).forEach((task, index) => rows.push({
    ...task, phase, index, group, state: taskState(task), number: rows.length + 1,
    key: task.id ? `id:${task.id}` : `legacy:${phase ?? 'flat'}:${index}`,
  }));
  if (parallel || !plan?.phases?.length) add(plan?.tasks, null, 'Tasks');
  (plan?.phases ?? []).forEach((phase, index) => add(phase.tasks, index, phase.name));
  // Positions are local to this projection. Resolve stable IDs again on every revision.
  const numbers = new Map(rows.filter(t => t.id).map(t => [t.id, t.number]));
  for (const task of rows) task.after = (task.depends_on ?? []).map(id => numbers.get(id));
  return rows;
}

// Match full paths, including spaces and brackets, without matching
// a suffix of another path or a different extension.
function mentionsFile(text, file) {
  const edge = ch => !ch || /[\s`'"()[\]{},:;!?]/.test(ch);
  for (let i = 0; file && (i = text.indexOf(file, i)) >= 0; i += file.length) {
    const end = i + file.length;
    if (edge(text[i - 1]) && edge(text[text[end] === '.' ? end + 1 : end])) return true;
  }
  return false;
}

const blocked = (task, rows) => task.state !== 'done' && task.after.some(n => rows[n - 1]?.state !== 'done');

export function taskDetails(task, rows) {
  const files = (task.files ?? []).filter(file => !mentionsFile(task.text, file));
  return { files, after: task.after, blocked: blocked(task, rows) };
}

export function taskProgress(rows) {
  const ready = rows.filter(t => t.state !== 'done' && !blocked(t, rows));
  return { done: rows.filter(t => t.state === 'done').length,
    next: ready.find(t => t.state === 'in_progress') ?? ready[0] };
}

function taskLink(task, label) {
  const link = el('button', 'link-button', label);
  link.title = STATE_LABEL[task.state] + ' · ' + task.text;
  link.setAttribute('aria-label', label + ' · ' + link.title);
  link.addEventListener('click', () => {
    const target = link.closest('.plan-doc, .library-document')?.querySelector('[data-task-number="' + task.number + '"]');
    target?.focus({ preventScroll: true });
    target?.scrollIntoView({ block: 'center', inline: 'center' });
  });
  return link;
}

export function progressNode(rows) {
  const { done, next } = taskProgress(rows);
  const line = el('div', 'task-progress meta', done + ' of ' + rows.length + ' done');
  const bar = el('progress');
  bar.max = rows.length;
  bar.value = done;
  bar.setAttribute('aria-label', 'Tasks completed');
  line.append(bar);
  if (next) line.append(taskLink(next, (next.state === 'in_progress' ? 'In progress' : 'Next ready') + ' · #' + next.number));
  else if (done < rows.length) line.append('Waiting on dependencies');
  return line;
}

// Use the same revision-local task numbers as the document and board.
function dependencies(rows) {
  const nodes = rows.map(task => ({ task, incoming: 0, next: [], depth: 0 }));
  const edges = [];
  let invalid = false;
  for (const to of nodes) for (const n of new Set(to.task.after)) {
    const from = nodes[n - 1];
    if (!from || from === to) { invalid = true; continue; }
    to.incoming += 1;
    from.next.push(to);
    edges.push({ from: from.task.key, to: to.task.key });
  }
  const ready = nodes.filter(node => !node.incoming);
  for (const node of ready) {
    for (const next of node.next) {
      next.depth = Math.max(next.depth, node.depth + 1);
      if (--next.incoming === 0) ready.push(next);
    }
  }
  return { nodes, edges, invalid: invalid || ready.length !== nodes.length };
}

// Parallel work inherits the preceding open phase only for tasks without
// declared prerequisites. Change this projection alone, never the saved plan.
export function canSplit(plan) {
  const rows = planTasks(plan, true);
  let before = [], open = 0;
  for (const { tasks } of planGroups(null, rows)) {
    const here = [];
    for (const task of tasks) {
      if (task.state === 'done') { task.after = []; continue; }
      if (!task.id || ++open > 16) return false;
      if (!task.after.length) task.after = before;
      here.push(task.number);
    }
    if (here.length) before = here;
  }
  return open > 1 && !dependencies(rows).invalid;
}

/** Topological columns with phase bands; malformed input is bounded and shown. */
export function graphLayout(rows, groups = planGroups(null, rows)) {
  const { nodes: ordered, edges, invalid } = dependencies(rows);
  const nodes = [];
  let top = 0;
  let width = 300;
  for (const group of groups) {
    const counts = new Map();
    group.top = top;
    for (const task of group.tasks) {
      const { depth } = ordered[task.number - 1];
      const row = counts.get(depth) ?? 0; counts.set(depth, row + 1);
      const node = { ...task, x: 16 + depth * 292, y: top + 44 + row * 180 };
      nodes.push(node); width = Math.max(width, node.x + 280);
    }
    group.height = Math.max(1, ...counts.values()) * 180 + 52;
    top += group.height;
  }
  return { nodes, edges, groups, width, height: top, invalid };
}

export function planGroups(plan, rows = planTasks(plan)) {
  const groups = new Map();
  function group(phase, name) {
    if (!groups.has(phase)) groups.set(phase, { phase, name, tasks: [] });
    return groups.get(phase);
  }
  if (plan && !plan.phases?.length) group(null, 'Tasks');
  (plan?.phases ?? []).forEach((phase, index) => group(index, phase.name));
  for (const task of rows) group(task.phase, task.group).tasks.push(task);
  return [...groups.values()];
}

function detailsNode(task, rows, container) {
  container.tabIndex = -1;
  container.dataset.taskNumber = String(task.number);
  const details = taskDetails(task, rows);
  const node = el('div', 'plan-task-details');
  if (task.folder) node.append(el('div', 'mono', 'Repository: ' + task.folder));
  if (details.files.length) node.append(el('div', 'mono', details.files.join(', ')));
  if (details.after.length) {
    const links = el('div', '', details.blocked ? 'Waiting on ' : 'After ');
    details.after.forEach((n, i) => {
      if (i) links.append(', ');
      links.append(n ? taskLink(rows[n - 1], '#' + n) : 'missing task');
    });
    node.append(links);
  }
  return node;
}

// The document toggles the stored checkbox. Board and graph use the projected status.
export function taskMark(task, done, toggle) {
  const mark = el('button', 'task-mark');
  mark.setAttribute('role', 'checkbox');
  mark.setAttribute('aria-label', task.text);
  mark.setAttribute('aria-checked', task.state === 'in_progress' ? 'mixed' : String(done));
  mark.title = done ? 'Mark to do' : 'Mark done';
  mark.addEventListener('click', toggle);
  return mark;
}

function taskCard(task, rows, actions, graph = false) {
  const card = el('article', `plan-task-card ${task.state}`);
  card.setAttribute('aria-label', `Task ${task.number}: ${task.text}`);
  const head = el('div', 'plan-task-card-head');
  const done = task.state === 'done';
  const mark = taskMark(task, done, () => actions.status(task, done ? 'todo' : 'done'));
  mark.disabled = !actions.editable;
  head.append(mark, el('span', 'meta mono', `#${task.number}`));
  if (graph) head.append(el('span', 'meta', STATE_LABEL[task.state]));
  else {
    const state = selectField(Object.entries(STATE_LABEL), `Status of task ${task.number}`, 'plan-task-state');
    state.value = task.state; state.disabled = !actions.editable;
    state.addEventListener('change', () => actions.status(task, state.value));
    head.append(state);
  }
  const open = el('button', 'plan-task-label');
  const label = renderMarkdown(task.text);
  // A task label is one button; links remain readable without nested controls.
  for (const link of label.querySelectorAll('a')) link.replaceWith(...link.childNodes);
  open.append(label);
  open.title = 'Show this task in Document';
  open.addEventListener('click', () => actions.inspect(task));
  card.append(head, open, detailsNode(task, rows, card));
  return card;
}

export function renderBoard(plan, actions) {
  const rows = planTasks(plan);
  const board = el('div', 'plan-board'); board.setAttribute('aria-label', 'Plan phases');
  const groups = planGroups(plan, rows);
  for (const group of groups) {
    const column = el('section', 'plan-board-column');
    const done = group.tasks.filter(t => t.state === 'done').length;
    const title = el('h2', 'plan-board-heading'); title.append(el('span', '', group.name), el('span', 'meta', `${done}/${group.tasks.length}`));
    column.append(title);
    for (const task of group.tasks) column.append(taskCard(task, rows, actions));
    if (!group.tasks.length) column.append(el('p','meta','No tasks in this phase yet.'));
    board.append(column);
  }
  if (!rows.length) board.append(el('p', 'meta', 'No tasks yet. Ask the planner to add a checklist or phases.'));
  return board;
}

export function renderGraph(plan, actions) {
  const rows = planTasks(plan);
  const layout = graphLayout(rows, planGroups(plan, rows));
  const wrap = el('section', 'plan-graph'); wrap.setAttribute('aria-label', 'Task dependencies');
  if (!rows.length) { wrap.append(el('p', 'meta', 'No tasks yet. Ask the planner to add a checklist or phases.')); return wrap; }
  wrap.append(el('p', 'meta', layout.invalid ? 'Some dependencies are missing or circular. Ask the planner to fix them.' : layout.edges.length ? 'Arrows lead from a prerequisite to the task that follows it.' : 'No dependencies yet. Ask the planner to connect tasks.'));
  const canvas = el('div', 'plan-graph-canvas');
  canvas.style.width = `${layout.width}px`; canvas.style.height = `${layout.height}px`;
  const svgNode = (tag, attrs = {}) => { const n = document.createElementNS('http://www.w3.org/2000/svg', tag); for (const [k,v] of Object.entries(attrs)) n.setAttribute(k, String(v)); return n; };
  const svg = svgNode('svg', { width: layout.width, height: layout.height, 'aria-hidden': 'true' });
  const defs = svgNode('defs'); const marker = svgNode('marker', {id:'plan-edge-arrow',viewBox:'0 0 10 10',refX:9,refY:5,markerWidth:6,markerHeight:6,orient:'auto-start-reverse'});
  marker.append(svgNode('path',{d:'M 0 0 L 10 5 L 0 10 z',fill:'var(--muted)'})); defs.append(marker); svg.append(defs);
  const positions = new Map(layout.nodes.map(n => [n.key,n]));
  for (const edge of layout.edges) {
    const from=positions.get(edge.from), to=positions.get(edge.to);
    const x=from.x+260, y=from.y+76, endX=to.x-4, endY=to.y+76, middle=(x+endX)/2;
    svg.append(svgNode('path',{d:`M ${x} ${y} C ${middle} ${y}, ${middle} ${endY}, ${endX} ${endY}`,fill:'none',stroke:'var(--muted)','stroke-width':1.2,'marker-end':'url(#plan-edge-arrow)'}));
  }
  canvas.append(svg);
  for (const group of layout.groups) {
    const band = el('section', 'plan-graph-band'); band.style.top=`${group.top}px`; band.style.height=`${group.height}px`;
    band.append(el('h2','plan-board-heading',group.name)); canvas.append(band);
  }
  for (const node of layout.nodes) {
    const card=taskCard(node,rows,actions,true); card.style.left=`${node.x}px`; card.style.top=`${node.y}px`; canvas.append(card);
  }
  wrap.append(canvas);
  return wrap;
}

export { detailsNode as taskDetailsNode };
