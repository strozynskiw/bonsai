// Saved plan library: inspect frozen snapshots and open one in a fresh,
// idle planning session. Execution remains an explicit Start coding action.
import { el } from './view.js';
import { renderMarkdown } from './markdown.js';
import { findingWhere, orderFindings } from './plan.js';
import { planTasks, taskState, taskDetailsNode, STATE_LABEL } from './plan-graph.js';

export function planLabel(summary) { return summary?.title?.trim() || 'Untitled plan'; }

export function filterPlans(plans, query) {
  const words = query.toLowerCase().trim().split(/\s+/).filter(Boolean);
  return plans.filter((plan) => words.every((word) => `${planLabel(plan)} ${plan.branch ?? ''} ${plan.status ?? ''}`.toLowerCase().includes(word)));
}

export function planCounts(summary) {
  const sections = summary.section_count ?? 0;
  const tasks = summary.task_count ?? 0;
  return `${sections} section${sections === 1 ? '' : 's'} · ${tasks} task${tasks === 1 ? '' : 's'}`;
}

/** Deduplicate pages when a re-save moves an entry while the list is open. */
export function appendPlans(current, incoming) {
  const byId = new Map(current.map((plan) => [plan.id, plan]));
  for (const plan of incoming) byId.set(plan.id, plan);
  return [...byId.values()];
}

export function libraryError(code, action = 'read') {
  if (code === 'scope_denied') return `Saved plans need workspace-wide ${action === 'open' ? 'control' : 'read'} access.`;
  if (code === 'not_found') return 'This saved plan is no longer available. Refresh the library.';
  if (code === 'request_conflict') return 'That open request already has a different result. Refresh before trying again.';
  if (code === 'interrupted_acceptance') return 'The previous open was interrupted after acceptance. Check Mission control for the created session before opening another copy.';
  return action === 'open' ? 'Could not open this plan. Check the connection and try again.' : 'Could not read saved plans. Check the connection and try Refresh.';
}

function button(text, onClick, className = 'button') {
  const node = el('button', className, text);
  node.type = 'button';
  node.addEventListener('click', onClick);
  return node;
}

export class PlanLibraryView {
  /** @param {HTMLElement} root @param {{list:(offset:number)=>Promise<any>, read:(id:number)=>Promise<any>, open:(id:number)=>Promise<void>, home:()=>void, changed:()=>void, selected:()=>void, export:(plan:any,id:number)=>void}} actions */
  constructor(root, actions) {
    this.root = root;
    this.actions = actions;
    this.selectedId = null;
    this.plans = [];
    this.nextOffset = null;
    this.generation = 0;
    this.selection = 0;
    this.loading = false;
    const header = el('header', 'library-head');
    const title = el('h1', '', 'Saved plans');
    title.tabIndex = -1;
    this.title = title;
    this.refresh = button('Refresh', () => this.open(this.selectedId));
    header.append(button('← Mission control', actions.home, 'link-button'), title, this.refresh);
    const rail = el('nav', 'library-list');
    rail.setAttribute('aria-label', 'Saved plans');
    this.filter = /** @type {HTMLInputElement} */ (el('input'));
    this.filter.type = 'search';
    this.filter.placeholder = 'Filter saved plans';
    this.filter.setAttribute('aria-label', 'Filter saved plans');
    this.filter.addEventListener('input', () => this.renderList());
    this.list = el('ul');
    this.more = button('Load more plans', () => this.loadMore());
    this.more.hidden = true;
    rail.append(this.filter, this.list, this.more);
    this.preview = el('article', 'library-preview');
    this.preview.setAttribute('aria-label', 'Saved plan preview');
    this.backToList = button('← All saved plans', () => this.clearSelection(), 'link-button library-back');
    this.error = el('p', 'error library-error');
    this.error.setAttribute('role', 'alert');
    root.replaceChildren(header, this.error, rail, this.preview);
  }

  focus() { this.title.focus(); }

  previewMessage(message, className = 'meta') { this.preview.replaceChildren(this.backToList, el('p', className, message)); }

  clearSelection() {
    this.selectedId = null;
    this.selection += 1;
    this.root.classList.remove('has-selection');
    this.previewMessage('Choose a saved plan to preview it. Opening it creates a fresh planning session.');
    this.markSelection();
    this.actions.selected();
    this.filter.focus();
  }

  async open(id = null) {
    const generation = ++this.generation;
    this.plans = [];
    this.nextOffset = null;
    this.selectedId = id;
    this.root.classList.toggle('has-selection', id != null);
    this.error.textContent = '';
    this.previewMessage(id ? 'Reading the saved snapshot…' : 'Choose a saved plan to preview it. Opening it creates a fresh planning session.');
    this.actions.changed();
    if (id) this.select(id);
    await this.loadMore(generation, 0);
  }

  async loadMore(generation = this.generation, offset = this.nextOffset) {
    if (offset == null || (this.loading && offset !== 0)) return;
    this.loading = true;
    this.refresh.disabled = true;
    this.more.disabled = true;
    if (offset === 0) this.list.replaceChildren(el('li', 'meta', 'Reading saved plans…'));
    try {
      const page = await this.actions.list(offset);
      if (generation !== this.generation) return;
      this.plans = appendPlans(this.plans, page.plans ?? []);
      this.nextOffset = page.next_offset ?? null;
      this.renderList();
    } catch (e) {
      if (generation === this.generation) {
        this.error.textContent = libraryError(e.code);
        if (offset === 0) this.list.replaceChildren(el('li', 'meta', 'Saved plans could not be loaded.'));
      }
    } finally {
      if (generation === this.generation) {
        this.loading = false;
        this.refresh.disabled = false;
        this.more.disabled = false;
        this.more.hidden = this.nextOffset == null;
      }
    }
  }

  renderList() {
    const plans = filterPlans(this.plans, this.filter.value);
    const nodes = plans.map((plan) => {
      const row = el('li');
      const go = button('', () => this.select(plan.id), 'library-row');
      go.dataset.id = String(plan.id);
      go.setAttribute('aria-current', String(plan.id === this.selectedId));
      const marker = el('span', 'marker', plan.id === this.selectedId ? '>' : '');
      marker.setAttribute('aria-hidden', 'true');
      go.append(marker, el('span', 'library-title', planLabel(plan)), el('span', 'meta library-state', plan.status === 'started' ? 'started' : plan.status === 'draft' ? 'draft' : 'saved'),
        el('span', 'meta library-meta', `${planCounts(plan)}${plan.branch ? ` · ${plan.branch}` : ''}`));
      row.append(go);
      return row;
    });
    if (!nodes.length) nodes.push(el('li', 'meta library-empty', this.filter.value.trim() ? 'No matching plans in the loaded entries.' : 'No saved plans yet. Save a plan from its canvas to keep a snapshot here.'));
    this.list.replaceChildren(...nodes);
  }

  markSelection() {
    for (const row of this.list.querySelectorAll('.library-row')) {
      const current = Number(row.dataset.id) === this.selectedId;
      row.setAttribute('aria-current', String(current));
      row.querySelector('.marker').textContent = current ? '>' : '';
    }
  }

  async select(id) {
    this.selectedId = id;
    this.root.classList.add('has-selection');
    const selection = ++this.selection;
    const generation = this.generation;
    this.previewMessage('Reading the saved snapshot…');
    this.error.textContent = '';
    this.markSelection();
    this.actions.selected();
    try {
      const saved = await this.actions.read(id);
      if (selection !== this.selection || generation !== this.generation) return;
      this.renderPreview(saved);
    } catch (e) {
      if (selection !== this.selection || generation !== this.generation) return;
      this.previewMessage(libraryError(e.code), 'error');
    }
  }

  renderPreview(saved) {
    const { summary, plan } = saved;
    const head = el('div', 'library-preview-head');
    const copy = el('div');
    const title = el('h2', '', planLabel(summary));
    title.tabIndex = -1;
    copy.append(title, el('p', 'meta', `Saved ${new Date(summary.saved_at_ms).toLocaleString()} · ${planCounts(summary)}`));
    const actions = el('div', 'library-actions');
    const open = button('Open as new plan', async () => {
      if (open.disabled) return;
      open.disabled = true;
      open.textContent = 'Opening…';
      const selection = this.selection;
      try { await this.actions.open(summary.id); }
      catch (e) { if (selection === this.selection) this.error.textContent = libraryError(e.code, 'open'); }
      finally { open.disabled = false; open.textContent = 'Open as new plan'; }
    }, 'button primary');
    actions.append(button('Export', () => this.actions.export(plan, summary.id), 'button quiet'), open);
    head.append(copy, actions);
    const body = el('div', 'library-document');
    for (const section of plan.sections ?? []) {
      body.append(el('h3', '', section.heading), renderMarkdown(section.body ?? ''));
    }
    const projected = planTasks(plan);
    const tasks = (heading, items, phase = null) => {
      body.append(el('h3', '', heading));
      const list = el('ul', 'library-tasks');
      for (const [index, task] of items.entries()) {
        const row = el('li', task.done ? 'done' : '');
        const mark = el('span', 'library-task-mark', task.done ? '✓' : taskState(task) === 'in_progress' ? '−' : '○');
        mark.setAttribute('aria-label', STATE_LABEL[taskState(task)]);
        const text = el('div');
        text.append(renderMarkdown(task.text));
        text.append(taskDetailsNode(projected.find(t=>t.phase===phase && t.index===index),projected));
        row.append(mark, text);
        list.append(row);
      }
      body.append(list);
    };
    (plan.phases ?? []).forEach((phase, index) => tasks(`Phase ${index + 1} · ${phase.name}`, phase.tasks, index));
    if (!plan.phases?.length && plan.tasks?.length) tasks('Tasks', plan.tasks);
    if (plan.questions?.length) {
      const list = el('ul');
      for (const question of plan.questions) list.append(el('li', '', question));
      body.append(el('h3', '', 'Open questions'), list);
    }
    if (plan.findings?.length) {
      const list = el('ul');
      for (const finding of orderFindings(plan.findings)) {
        const where = findingWhere(finding);
        list.append(el('li', '', `${finding.resolved ? 'Resolved' : finding.severity} · ${finding.issue}${where ? ` (${where})` : ''}`));
      }
      body.append(el('h3', '', 'Findings'), list);
    }
    this.preview.replaceChildren(this.backToList, head, el('p', 'meta', 'This saved snapshot stays separate from live edits. Opening it starts a new planning conversation; Start coding begins execution.'), body);
    this.preview.scrollTop = 0;
    title.focus();
  }
}
