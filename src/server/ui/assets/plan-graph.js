// Document, Board and Graph project the same plan. Dependency IDs never come
// from labels or array positions; old checklists simply have no edges.
import { el } from './view.js';
import { renderMarkdown } from './markdown.js';

export const taskState = (task) => task.status === 'in_progress' ? 'in_progress' : task.done || task.status === 'done' ? 'done' : 'todo';
export const STATE_LABEL = { todo: 'To do', in_progress: 'In progress', done: 'Done' };

export function planTasks(plan) {
  const rows = [];
  const add = (tasks, phase, group) => (tasks ?? []).forEach((task, index) => rows.push({
    ...task, phase, index, group, state: taskState(task), number: rows.length + 1,
    key: task.id ? `id:${task.id}` : `legacy:${phase ?? 'flat'}:${index}`,
  }));
  add(plan?.tasks, null, 'Tasks');
  (plan?.phases ?? []).forEach((phase, index) => add(phase.tasks, index, phase.name));
  return rows;
}

export function taskDetails(task, rows) {
  const byId = new Map(rows.filter(t => t.id).map(t => [t.id, t]));
  const dependencies = (task.depends_on ?? []).map(id => byId.get(id));
  return { files: task.files ?? [], after: dependencies.map(t => t ? `#${t.number}` : '?'),
    blocked: task.state !== 'done' && dependencies.some(t => !t || t.state !== 'done') };
}

/** Topological columns with phase bands; malformed input is bounded and shown. */
export function graphLayout(rows, suppliedGroups = null) {
  const byId = new Map(rows.filter(t => t.id).map(t => [t.id, t]));
  const incoming = new Map(rows.map(t => [t.key, 0]));
  const outgoing = new Map(rows.map(t => [t.key, []]));
  const depths = new Map(rows.map(t => [t.key, 0]));
  const edges = [];
  let invalid = false;
  for (const task of rows) for (const id of new Set(task.depends_on ?? [])) {
    const from = byId.get(id);
    if (!from || from.key === task.key) { invalid = true; continue; }
    incoming.set(task.key, incoming.get(task.key) + 1);
    outgoing.get(from.key).push(task.key);
    edges.push({ from: from.key, to: task.key });
  }
  const ready = rows.filter(t => incoming.get(t.key) === 0).map(t => t.key);
  let visited = 0;
  for (let cursor = 0; cursor < ready.length; cursor += 1) {
    const key = ready[cursor]; visited += 1;
    for (const next of outgoing.get(key)) {
      depths.set(next, Math.max(depths.get(next), depths.get(key) + 1));
      incoming.set(next, incoming.get(next) - 1);
      if (incoming.get(next) === 0) ready.push(next);
    }
  }
  invalid ||= visited !== rows.length;
  const groups = suppliedGroups ?? [];
  if (!suppliedGroups) for (const task of rows) {
    let group = groups.find(g => g.phase === task.phase);
    if (!group) { group = { phase: task.phase, name: task.group, tasks: [] }; groups.push(group); }
    group.tasks.push(task);
  }
  const nodes = [];
  let top = 0;
  let width = 300;
  for (const group of groups) {
    const counts = new Map();
    group.top = top;
    for (const task of group.tasks) {
      const depth = depths.get(task.key);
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
  const groups = [];
  if (plan?.tasks?.length || !plan?.phases?.length) groups.push({phase:null,name:'Tasks',tasks:rows.filter(t=>t.phase==null)});
  (plan?.phases ?? []).forEach((phase,index)=>groups.push({phase:index,name:phase.name,tasks:rows.filter(t=>t.phase===index)}));
  return groups;
}

function detailsNode(task, rows) {
  const details = taskDetails(task, rows);
  const node = el('div', 'plan-task-details');
  if (details.files.length) node.append(el('div', 'mono', details.files.join(', ')));
  if (details.after.length) node.append(el('div', '', `After ${details.after.join(', ')}${details.blocked ? ' · waiting' : ''}`));
  return node;
}

function taskCard(task, rows, actions, graph = false) {
  const card = el('article', `plan-task-card ${task.state}`);
  card.setAttribute('aria-label', `Task ${task.number}: ${task.text}`);
  const head = el('div', 'plan-task-card-head');
  const mark = el('button', 'task-mark'); mark.type = 'button';
  mark.setAttribute('role', 'checkbox');
  mark.setAttribute('aria-label', task.text);
  mark.setAttribute('aria-checked', task.state === 'in_progress' ? 'mixed' : String(task.state === 'done'));
  mark.disabled = !actions.editable;
  mark.title = task.state === 'done' ? 'Mark to do' : 'Mark done';
  mark.addEventListener('click', () => actions.status(task, task.state === 'done' ? 'todo' : 'done'));
  head.append(mark, el('span', 'meta mono', `#${task.number}`));
  if (graph) head.append(el('span', 'meta', STATE_LABEL[task.state]));
  else {
    const state = el('select', 'plan-task-state'); state.setAttribute('aria-label', `Status of task ${task.number}`);
    for (const [value, label] of Object.entries(STATE_LABEL)) { const option = el('option', '', label); option.value = value; state.append(option); }
    state.value = task.state; state.disabled = !actions.editable;
    state.addEventListener('change', () => actions.status(task, state.value));
    head.append(state);
  }
  const open = el('button', 'plan-task-label'); open.type = 'button';
  const label = renderMarkdown(task.text);
  // A task label is one button; links remain readable without nested controls.
  for (const link of label.querySelectorAll('a')) link.replaceWith(...link.childNodes);
  open.append(label);
  open.title = 'Show this task in Document';
  open.addEventListener('click', () => actions.inspect(task));
  card.append(head, open, detailsNode(task, rows));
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
  wrap.append(el('p', 'meta', layout.invalid ? 'Some dependencies are missing or cyclic. Ask the planner to repair them.' : layout.edges.length ? 'Arrows lead from a prerequisite to the task that follows it.' : 'No dependencies recorded. Ask the planner to connect tasks where order matters.'));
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
