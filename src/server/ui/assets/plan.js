// Plan canvas (ui-design/SPEC.md §5.4): the plan agent's document, live from
// `plan` events, with its findings and a compact planner chat. "Start coding"
// hands the plan to the coding agent, as the TUI's /start does.
//
// Every view projects the same plan and its stable dependency IDs (G9).
// Comments use revision-bound source ranges checked by the server (G10).
import { button, el, glyph, wireOptions } from './dom.js';
import { renderMarkdown } from './markdown.js';
import { PlanCommentView, renderPlanText, selectionFromRange, sourceSelection } from './plan-selection.js';
import { planTasks, progressNode, taskState, taskDetailsNode, renderBoard, renderGraph } from './plan-graph.js';

/** @typedef {{heading: string, body: string}} Section */
/** @typedef {{text: string, done: boolean, status?: 'todo'|'in_progress'|'done', id?: string, folder?: string, files?: string[], depends_on?: string[]}} Task */
/** @typedef {{title: string, sections: Section[], questions: string[], tasks: Task[], phases: {name: string, tasks: Task[]}[], findings: any[], revision: number}} Plan */

/** True when the plan holds nothing a reader would see. @param {Plan|null|undefined} plan */
export function planIsEmpty(plan) {
  return !plan || (!plan.title && !plan.sections?.length && !plan.questions?.length && !plan.tasks?.length && !plan.phases?.length && !plan.findings?.length);
}

/**
 * Each part of the document with a stable key, in reading order, and a
 * signature of its content.
 * @param {Plan|null|undefined} plan
 * @returns {{key: string, label: string, sig: string}[]}
 */
export function planParts(plan) {
  if (!plan) return [];
  const parts = [];
  (plan.sections ?? []).forEach((s, i) => parts.push({ key: `section-${i}`, label: s.heading || `Section ${i + 1}`, sig: JSON.stringify(s) }));
  (plan.phases ?? []).forEach((p, i) => parts.push({ key: `phase-${i}`, label: `Phase ${i + 1} · ${p.name}`, sig: JSON.stringify(p) }));
  if (!plan.phases?.length && plan.tasks?.length) parts.push({ key: 'tasks', label: 'Tasks', sig: JSON.stringify(plan.tasks) });
  if (plan.questions?.length) parts.push({ key: 'questions', label: 'Open questions', sig: JSON.stringify(plan.questions) });
  return parts;
}

/**
 * The part the agent changed between two revisions: the last new or changed
 * one, since a writer works top to bottom. Null when nothing changed.
 * @param {Plan|null|undefined} prev @param {Plan|null|undefined} next
 */
export function draftingKey(prev, next) {
  if (!next || (prev && prev.revision === next.revision)) return null;
  const before = new Map(planParts(prev).map((p) => [p.key, p.sig]));
  let changed = null;
  for (const part of planParts(next)) if (before.get(part.key) !== part.sig) changed = part.key;
  return changed;
}

/** @param {Task[]} tasks */
function taskLines(tasks) {
  return tasks.map((t) => {
    const state = taskState(t);
    const lines = [`- [${state === 'in_progress' ? '-' : state === 'done' ? 'x' : ' '}] ${t.text}`];
    if (t.id) lines.push(`  - ID: ${t.id}`);
    if (t.folder) lines.push('  - Repository: ' + t.folder);
    if (t.files?.length) lines.push(`  - Files: ${t.files.join(', ')}`);
    if (t.depends_on?.length) lines.push(`  - After: ${t.depends_on.join(', ')}`);
    return lines.join('\n');
  }).join('\n');
}

/**
 * The plan as one Markdown file.
 * @param {Plan} plan
 */
export function planToMarkdown(plan) {
  const out = [`# ${plan.title?.trim() || 'Plan'}`];
  for (const s of plan.sections ?? []) out.push(`## ${s.heading}\n\n${s.body.trim()}`);
  (plan.phases ?? []).forEach((p, i) => out.push(`## Phase ${i + 1} · ${p.name}\n\n${taskLines(p.tasks)}`));
  if (!plan.phases?.length && plan.tasks?.length) out.push(`## Tasks\n\n${taskLines(plan.tasks)}`);
  if (plan.questions?.length) out.push(`## Open questions\n\n${plan.questions.map((q) => `- ${q}`).join('\n')}`);
  const findings = plan.findings ?? [];
  if (findings.length) {
    out.push(`## Findings\n\n${findings.map((f) => `- ${f.resolved ? '~~' : ''}[${f.severity}] ${f.issue}${f.resolved ? '~~' : ''}${findingWhere(f) ? ` (${findingWhere(f)})` : ''}`).join('\n')}`);
  }
  return `${out.join('\n\n')}\n`;
}

/** `file:line`, `file`, `line N`, or ''. @param {any} f */
export function findingWhere(f) {
  if (f.file && f.line != null) return `${f.file}:${f.line}`;
  if (f.file) return f.file;
  if (f.line != null) return `line ${f.line}`;
  return '';
}

/** Open findings first, most severe first; resolved ones after. @param {any[]} findings */
export function orderFindings(findings) {
  const rank = { blocker: 0, major: 1, minor: 2, nit: 3 };
  return [...(findings ?? [])].sort((a, b) => Number(a.resolved) - Number(b.resolved) || (rank[a.severity] ?? 4) - (rank[b.severity] ?? 4));
}

/**
 * What "Start coding" may do now, and why not when it may not.
 * @param {{plan: Plan|null, running: boolean, readOnly: boolean}} s
 * @returns {{ok: boolean, why: string}}
 */
export function startState({ plan, running, readOnly }) {
  if (readOnly) return { ok: false, why: 'Read-only while another agent works in this checkout' };
  if (running) return { ok: false, why: 'Waits for the planner to finish' };
  if (planIsEmpty(plan)) return { ok: false, why: 'No plan yet' };
  return { ok: true, why: 'Hand the plan to the coding agent' };
}

/** Whether each open task can go to an agent of its own. @param {Plan|null} plan */
export function canSplit(plan) {
  const open = [...(plan?.tasks ?? []), ...(plan?.phases ?? []).flatMap((p) => p.tasks)].filter((t) => !t.done);
  return open.length > 1 && open.length <= 16 && open.every((t) => t.id);
}

/** Saving freezes the revision on screen, including while drafting. */
export function saveState({ plan, readOnly }) {
  if (readOnly) return { ok: false, why: 'Read-only session' };
  if (!plan?.title?.trim()) return { ok: false, why: 'Add a plan title first' };
  if (!plan.sections?.length && !plan.tasks?.length && !plan.phases?.length && !plan.questions?.length && !plan.findings?.length) return { ok: false, why: 'Add plan content first' };
  return { ok: true, why: 'Freeze this revision in Saved plans' };
}

export function saveStatus(plan, savedRevision) {
  if (savedRevision == null) return '';
  return plan?.revision === savedRevision ? 'Saved' : 'Unsaved changes';
}

/**
 * The request that flips one task, bound to the revision on screen, or null
 * when there is no such task.
 * @param {Plan|null} plan @param {number|null} phase @param {number} index
 */
export function toggleRequest(plan, phase, index) {
  const tasks = phase == null ? plan?.tasks : plan?.phases?.[phase]?.tasks;
  const task = tasks?.[index];
  if (!task) return null;
  return { revision: plan.revision, phase, index, done: !task.done };
}

/** The planner's conversation: messages only, the newest last. */
export function plannerChat(items, limit = 40) {
  return items.filter((i) => i.kind === 'user' || i.kind === 'assistant').slice(-limit);
}

export class PlanView {
  /**
   * @param {HTMLElement} root
   * @param {{comment:(sessionId:number,comment:any)=>Promise<void>, start: (phase: number|'parallel'|null, sessionId:number) => Promise<void>, send: (text: string, sessionId:number) => Promise<void>, split: (goal: string, sessionId:number) => Promise<void>, toggle: (request: {revision: number, phase: number|null, index: number, done: boolean}, sessionId:number) => Promise<void>, save:(sessionId:number,revision:number)=>Promise<any>, library:(id?:number|null)=>void, close: () => void, exportPlan: () => void, rerender: () => void}} actions
   */
  constructor(root, actions) {
    this.root = root;
    this.actions = actions;
    this.head = el('header', 'plan-head');
    // The menu owns document listeners. Reuse it across streamed revisions.
    this.options = el('button', 'plan-options', '⋯');
    this.options.setAttribute('aria-label', 'Plan options');
    this.options.setAttribute('aria-expanded', 'false');
    this.menu = el('div', 'menu');
    this.menu.id = 'plan-options-list';
    this.menu.hidden = true;
    this.menu.setAttribute('role', 'group');
    this.options.setAttribute('aria-controls', this.menu.id);
    wireOptions(this.options, this.menu);
    this.outline = el('nav', 'plan-outline');
    this.outline.setAttribute('aria-label', 'Plan outline');
    this.doc = el('article', 'plan-doc');
    this.doc.id = 'plan-view-panel';
    this.doc.setAttribute('role', 'tabpanel');
    this.viewMode = 'document';
    this.views = new Map();
    this.side = el('aside', 'plan-side');
    this.findings = el('section', 'plan-findings');
    this.chat = el('section', 'plan-chat');
    this.chat.setAttribute('aria-label', 'Planner chat');
    this.form = el('form', 'plan-composer');
    this.input = /** @type {HTMLTextAreaElement} */ (el('textarea'));
    this.input.rows = 2;
    this.input.placeholder = 'Shape the plan…';
    this.input.setAttribute('aria-label', 'Message the planner');
    this.note = el('div', 'meta plan-note');
    this.send = /** @type {HTMLButtonElement} */ (el('button', 'button primary', 'Send'));
    this.send.type = 'submit';
    this.split = /** @type {HTMLButtonElement} */ (el('button', 'button', 'Split for agents'));
    this.split.type = 'button';
    this.split.title = 'Plan this goal as tasks for several agents at once (experimental)';
    this.split.addEventListener('click', () => this.submit(this.actions.split));
    const buttons = el('div', 'plan-actions');
    buttons.append(this.split, this.send);
    this.form.append(this.input, this.note, buttons);
    this.form.addEventListener('submit', (e) => {
      e.preventDefault();
      this.submit();
    });
    this.input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        this.submit();
      }
    });
    this.comment = new PlanCommentView((id, comment) => this.actions.comment(id, comment));
    document.addEventListener('selectionchange', () => {
      if (this.root.hidden || !this.currentPlan) return;
      const selected = window.getSelection();
      if (!selected?.rangeCount || selected.isCollapsed) return;
      const selection = selectionFromRange(selected.getRangeAt(0), this.currentPlan.revision, this.doc);
      if (selection) this.comment.select(selection);
    });
    this.side.append(this.findings, this.comment.root, this.chat, this.form);
    this.root.replaceChildren(this.head, this.outline, this.doc, this.side);
    this.keys = { head: '', outline: '', doc: '', findings: '', chat: '' };
    this.error = '';
    this.busy = false;
    this.toggling = false;
    this.saving = false;
    this.savedNotice = '';
    this.savedRevision = null;
    this.sessionId = null;
    this.drafts = new Map();
  }

  async submit(send = this.actions.send) {
    const text = this.input.value.trim();
    if (!text || this.busy) return;
    this.busy = true;
    const sessionId = this.sessionId;
    this.error = '';
    this.input.value = '';
    try {
      await send(text, sessionId);
    } catch (e) {
      // Give the text back so nothing typed is lost.
      if (this.sessionId === sessionId) {
        if (!this.input.value) this.input.value = text;
        this.error = `Not sent: ${e.code ?? e.message}`;
      } else this.drafts.set(sessionId, text);
    } finally {
      this.busy = false;
      this.keys.head = '';
      this.actions.rerender();
    }
  }

  async start(phase) {
    if (this.busy) return;
    this.busy = true;
    this.error = '';
    this.keys.head = '';
    this.actions.rerender();
    try {
      await this.actions.start(phase, this.sessionId);
    } catch (e) {
      this.error = `Could not start: ${e.code ?? e.message}`;
    } finally {
      this.busy = false;
      this.keys.head = '';
      this.keys.doc = '';
      this.actions.rerender();
    }
  }

  async save(revision) {
    if (this.saving) return;
    const sessionId = this.sessionId;
    this.saving = true;
    this.error = '';
    this.savedNotice = '';
    this.actions.rerender();
    try {
      const saved = await this.actions.save(sessionId, revision);
      if (this.sessionId === sessionId) {
        this.savedRevision = saved.revision;
        this.savedNotice = `Saved revision ${saved.revision} of “${saved.saved_plan.title}”.`;
      }
    } catch (e) {
      if (this.sessionId === sessionId) this.error = e.code === 'plan_changed'
        ? 'Plan changed. Save again.'
        : e.code === 'scope_denied' ? 'Saving plans needs workspace-wide control access.' : `Not saved: ${e.code ?? e.message}`;
    } finally { this.saving = false; this.actions.rerender(); }
  }

  /**
   * Rebuilds only the panes whose content changed, so streaming chat does
   * not reset the document's scroll or the composer's text.
   * @param {any} session
   * @param {string} title
   * @param {{mode: string|null, running: boolean, readOnly: boolean, drafting: string|null, savedPlans?:any[], libraryError?:string}} view
   */
  render(session, title, view) {
    if (session.id !== this.sessionId) {
      if (this.sessionId != null) this.views.set(this.sessionId, this.viewMode);
      this.viewMode = this.views.get(session.id) ?? 'document';
      if (this.sessionId != null) {
        if (this.input.value) this.drafts.set(this.sessionId, this.input.value);
        else this.drafts.delete(this.sessionId);
      }
      this.sessionId = session.id;
      this.doc.scrollTop = 0;
      this.doc.scrollLeft = 0;
      this.root.scrollTop = 0;
      this.menu.hidden = true;
      this.options.setAttribute('aria-expanded', 'false');
      this.pendingFocus = null;
      this.input.value = this.drafts.get(session.id) ?? '';
      this.error = '';
      this.savedNotice = '';
      this.savedRevision = null;
      this.keys = { head: '', outline: '', doc: '', findings: '', chat: '' };
    }
    const plan = session.plan ?? null;
    this.currentPlan = plan;
    this.comment.update(session.id, plan?.revision, view.readOnly, view.running);
    const drafting = view.running && view.mode === 'planning' ? view.drafting : null;
    const can = startState({ plan, running: view.running, readOnly: view.readOnly });
    const canSave = saveState({ plan, readOnly: view.readOnly });
    const head = JSON.stringify([session.id, title, view.mode, plan?.title, plan?.revision, can, canSave, this.busy, this.saving, this.error, this.savedNotice]);
    if (head !== this.keys.head) {
      this.keys.head = head;
      this.renderHead(title, view.mode, plan, can, canSave);
    }
    const outline = JSON.stringify([planParts(plan).map((p) => [p.key, p.label]), drafting, view.savedPlans, view.libraryError]);
    if (outline !== this.keys.outline) {
      this.keys.outline = outline;
      this.renderOutline(plan, drafting, view.savedPlans ?? [], view.libraryError);
    }
    const doc = JSON.stringify([plan, drafting, can.ok, view.mode, !view.readOnly, this.toggling]);
    if (doc !== this.keys.doc) {
      this.keys.doc = doc;
      // A view change must finish layout before focus can move to the
      // composer. Otherwise the new document can push it off screen.
      this.showView = () => {
        this.root.classList.toggle('projection-view', this.viewMode !== 'document');
        this.renderDoc(plan, drafting, can.ok, view.mode, !view.readOnly);
      };
      this.showView();
    }
    const findings = JSON.stringify(plan?.findings ?? []);
    if (findings !== this.keys.findings) {
      this.keys.findings = findings;
      this.renderFindings(plan?.findings ?? []);
    }
    const chatItems = plannerChat(session.items);
    const chat = JSON.stringify([chatItems.map((i) => [i.key, i.version]), view.running]);
    if (chat !== this.keys.chat) {
      this.keys.chat = chat;
      this.renderChat(chatItems, view.running);
    }
    this.input.disabled = view.readOnly;
    this.send.disabled = view.readOnly || this.busy;
    this.split.disabled = this.send.disabled || view.running;
    this.note.textContent = this.error || this.savedNotice || (view.mode === 'planning' ? 'The plan agent reads and writes only the plan.' : 'Sending switches this session to the plan agent.');
  }

  renderHead(title, mode, plan, can, canSave) {
    const back = button('', this.actions.close, 'plan-back');
    back.setAttribute('aria-label', 'Back to chat');
    back.append(glyph('M15 5l-7 7 7 7'), el('span', '', 'Chat'));
    back.title = title;
    const picker = el('select', 'plan-picker');
    picker.setAttribute('aria-label', 'Plan view');
    picker.addEventListener('change', () => this.selectView(picker.value));
    const tabs = el('div', 'plan-tabs');
    tabs.setAttribute('role', 'tablist');
    for (const label of ['Document', 'Board', 'Graph']) {
      const value = label.toLowerCase();
      const option = el('option', '', label);
      option.value = value;
      picker.append(option);
      const tab = button(label, () => this.selectView(value), '');
      tab.setAttribute('role', 'tab');
      tab.id = `plan-view-${value}`;
      tab.dataset.view = value;
      tab.setAttribute('aria-controls', this.doc.id);
      tab.addEventListener('keydown', (event) => {
        const values = ['document','board','graph'];
        const next = event.key === 'Home' ? 0 : event.key === 'End' ? 2 : event.key === 'ArrowRight' ? (values.indexOf(value)+1)%3 : event.key === 'ArrowLeft' ? (values.indexOf(value)+2)%3 : null;
        if (next == null) return;
        event.preventDefault(); this.selectView(values[next]);
        tabs.children[next].focus();
      });
      tabs.append(tab);
    }
    // Keep the controls mounted during view changes. A delayed focus
    // callback could otherwise dismiss a menu opened in the meantime.
    this.syncView = () => {
      picker.value = this.viewMode;
      for (const tab of tabs.children) {
        const on = tab.dataset.view === this.viewMode;
        tab.classList.toggle('active', on);
        tab.setAttribute('aria-selected', String(on));
        tab.tabIndex = on ? 0 : -1;
      }
    };
    this.syncView();
    const exportButton = button('Export', this.actions.exportPlan, '');
    exportButton.disabled = planIsEmpty(plan);
    const save = button(this.saving ? 'Saving…' : 'Save', () => this.save(plan.revision), '');
    save.disabled = !canSave.ok || this.saving;
    save.title = canSave.why;
    const savedStatus = el('span', 'meta plan-save-status', saveStatus(plan, this.savedRevision));
    savedStatus.setAttribute('role', 'status');
    const library = button('Saved plans', () => this.actions.library(), '');
    const start = button(this.busy ? 'Starting…' : 'Start', () => this.start(null), 'button primary');
    if (!this.busy) {
      start.append(el('span', '', ' coding'));
      start.setAttribute('aria-label', 'Start coding');
    }
    start.disabled = !can.ok || this.busy;
    start.title = can.why;
    const modeLabel = mode === 'planning' ? 'Plan mode · read-only' : 'Coding mode';
    const status = savedStatus.textContent;
    this.menu.replaceChildren(el('div', 'meta', can.ok ? modeLabel : can.why), save, library, exportButton);
    if (status) this.menu.prepend(el('div', 'meta', status));
    this.options.classList.toggle('saved', status === 'Saved');
    const actions = el('div', 'plan-actions');
    actions.append(savedStatus);
    if (canSplit(plan)) {
      const parallel = (className) => {
        const run = button('Run in parallel', () => this.start('parallel'), className);
        run.disabled = start.disabled;
        run.title = can.ok ? 'One agent per task, each in its own worktree (experimental)' : can.why;
        return run;
      };
      this.menu.append(parallel('plan-parallel'));
      actions.append(parallel('button plan-parallel'));
    }
    actions.append(this.options, this.menu, start);
    this.head.replaceChildren(back, tabs, picker, actions);
    if (this.error) {
      const notice = el('div', 'plan-error', this.error);
      notice.setAttribute('role', 'alert');
      this.head.append(notice);
    }
  }

  renderOutline(plan, drafting, savedPlans, libraryError) {
    const parts = planParts(plan);
    const list = el('ul');
    for (const part of parts) {
      const li = el('li');
      const go = button(part.label, () => this.showPart(`[data-part="${part.key}"]`), part.key === drafting ? 'drafting' : '');
      li.append(go);
      list.append(li);
    }
    this.outline.replaceChildren(el('h2', 'label', 'Outline'), parts.length ? list : el('div', 'meta', 'Empty'));
    this.outline.append(el('h2', 'label saved-plans-label', 'Saved plans'));
    for (const saved of savedPlans) {
      const open = el('button', 'saved-plan-link', saved.title?.trim() || 'Untitled plan');
      open.title = 'Preview this saved snapshot';
      open.addEventListener('click', () => this.actions.library(saved.id));
      this.outline.append(open);
    }
    if (libraryError) this.outline.append(el('p', 'meta', 'Saved plans are unavailable. Open the library to retry.'));
    else if (!savedPlans.length) this.outline.append(el('p', 'meta', 'No saved plans yet.'));
  }

  selectView(view) {
    if (view !== this.viewMode) {
      this.doc.scrollTop = 0;
      this.doc.scrollLeft = 0;
      this.root.scrollTop = 0;
    }
    this.viewMode = view;
    this.syncView();
    this.showView();
  }

  showPart(selector) {
    this.pendingFocus = selector;
    this.selectView('document');
  }

  renderDoc(plan, drafting, canStart, mode, editable) {
    this.doc.classList.toggle('projection', this.viewMode !== 'document');
    this.doc.setAttribute('aria-labelledby', `plan-view-${this.viewMode}`);
    if (this.viewMode !== 'document') {
      const actions = {
        editable: editable && !this.toggling,
        status: (task, status) => this.toggle(plan, task.phase, task.index, status),
        inspect: (task) => this.showPart(`[data-task-position="${task.phase ?? 'flat'}-${task.index}"]`),
      };
      this.doc.replaceChildren(this.viewMode === 'board' ? renderBoard(plan, actions) : renderGraph(plan, actions));
      return;
    }
    const inner = el('div', 'plan-doc-inner');
    if (planIsEmpty(plan)) {
      inner.append(
        el('h1', '', 'No plan yet'),
        el('p', 'meta', mode === 'planning'
          ? 'Describe the task in chat to draft a plan here.'
          : 'Send a chat message to start planning.'),
      );
      this.doc.replaceChildren(inner);
      return;
    }
    inner.append(plan.title ? renderPlanText(el('h1'), plan.title, { kind: 'title' }) : el('h1', '', 'Untitled plan'));
    const projected = planTasks(plan);
    if (projected.length) inner.append(progressNode(projected));
    const part = (key, ...children) => {
      const box = el('section', `plan-part${key === drafting ? ' drafting' : ''}`);
      box.dataset.part = key;
      box.tabIndex = -1;
      box.append(...children);
      if (key === drafting) box.append(el('div', 'drafting-note', 'bonsai is drafting…'));
      return box;
    };
    (plan.sections ?? []).forEach((s, i) => {
      const body = el('div', 'plan-body');
      renderPlanText(body, s.body ?? '', { kind: 'section_body', index: i }, true);
      const heading = el('div', 'plan-section-head');
      heading.append(renderPlanText(el('h2', 'plan-heading'), s.heading, { kind: 'section_heading', index: i }));
      const comment = el('button', 'plan-add-comment');
      comment.append(glyph('M6 4h12a3 3 0 0 1 3 3v8a3 3 0 0 1-3 3H9l-5 3v-4a3 3 0 0 1-1-2V7a3 3 0 0 1 3-3Z M9 11h6m-3-3v6'));
      comment.title = `Comment on ${s.heading}`;
      comment.setAttribute('aria-label', comment.title);
      comment.disabled = !editable;
      comment.addEventListener('click', () => {
        const selection = sourceSelection(plan.revision, { kind: 'section_heading', index: i }, s.heading, 0, s.heading.replace(/\r\n?/g, '\n').length);
        if (selection) this.comment.select(selection, true);
      });
      heading.append(comment);
      inner.append(part(`section-${i}`, heading, body));
    });
    (plan.phases ?? []).forEach((p, i) => {
      const head = el('h3', 'plan-phase');
      const name = el('span'); name.append(`Phase ${i + 1} · `, renderPlanText(el('span'), p.name, { kind: 'phase_name', phase: i }));
      head.append(name, el('span', 'meta', `${p.tasks.length} task${p.tasks.length === 1 ? '' : 's'}`));
      if (canStart && plan.phases.length > 1) {
        const go = button('Start phase', () => this.start(i), 'link-button');
        go.setAttribute('aria-label', `Start phase ${i + 1} · ${p.name}`);
        head.append(go);
      }
      inner.append(part(`phase-${i}`, head, this.taskList(plan, i, editable, projected)));
    });
    if (!plan.phases?.length && plan.tasks?.length) inner.append(part('tasks', el('h3', 'plan-phase', 'Tasks'), this.taskList(plan, null, editable, projected)));
    if (plan.questions?.length) {
      const list = el('ul', 'plan-questions');
      plan.questions.forEach((q, index) => list.append(renderPlanText(el('li'), q, { kind: 'question', index })));
      inner.append(part('questions', el('h2', 'plan-heading', 'Open questions'), list));
    }
    // Show a new plan from the top. Follow subsequent edits as they arrive.
    const follow = drafting && this.doc.querySelector('[data-part]');
    this.doc.replaceChildren(inner);
    if (this.pendingFocus) {
      const node = this.doc.querySelector(this.pendingFocus);
      node?.focus({ preventScroll: true }); node?.scrollIntoView({ block: 'center' });
      this.pendingFocus = null;
    } else if (follow) this.doc.querySelector(`[data-part="${drafting}"]`)?.scrollIntoView({ block: 'nearest' });
  }

  /**
   * A phase's (or the flat plan's) tasks, each with a status checkbox. The
   * text is the planner's to change; the status is the user's too.
   * @param {Plan} plan @param {number|null} phase @param {boolean} editable
   * @param {ReturnType<typeof planTasks>} projected
   */
  taskList(plan, phase, editable, projected) {
    const tasks = (phase == null ? plan.tasks : plan.phases[phase].tasks) ?? [];
    const list = el('ul', 'plan-tasks');
    tasks.forEach((task, index) => {
      const li = el('li', task.done ? 'done' : '');
      li.dataset.taskPosition = `${phase ?? 'flat'}-${index}`;
      li.tabIndex = -1;
      const mark = /** @type {HTMLButtonElement} */ (el('button', 'task-mark'));
      mark.setAttribute('role', 'checkbox');
      mark.setAttribute('aria-checked', taskState(task) === 'in_progress' ? 'mixed' : String(task.done));
      mark.setAttribute('aria-label', task.text);
      mark.disabled = !editable || this.toggling;
      mark.title = editable ? (task.done ? 'Mark to do' : 'Mark done') : 'Read-only';
      mark.addEventListener('click', () => this.toggle(plan, phase, index));
      const text = el('span', 'task-text');
      text.append(renderPlanText(el('span', 'task-label'), task.text, { kind: 'task', phase, index }, true));
      const row = projected.find(t => t.phase === phase && t.index === index);
      if (taskState(task) === 'in_progress') text.append(el('div', 'meta', 'In progress'));
      text.append(taskDetailsNode(row, projected, li));
      li.append(mark, el('span', 'meta mono', '#' + row.number), text);
      list.append(li);
    });
    return list;
  }

  /** Flip one task's status on the server; the plan event redraws it. */
  async toggle(plan, phase, index, status = null) {
    const request = status ? {revision: plan.revision, phase, index, status} : toggleRequest(plan, phase, index);
    if (!request || this.toggling) return;
    this.toggling = true;
    this.error = '';
    this.keys.doc = '';
    this.actions.rerender();
    try {
      await this.actions.toggle(request, this.sessionId);
    } catch (e) {
      this.error = e.code === 'plan_changed'
        ? 'Plan updated. Review the latest version.'
        : `Not changed: ${e.code ?? e.message}`;
    } finally {
      this.toggling = false;
      this.keys.doc = '';
      this.keys.head = '';
      this.actions.rerender();
    }
  }

  renderFindings(findings) {
    this.findings.hidden = !findings.length;
    const open = findings.filter((f) => !f.resolved).length;
    const head = el('h2', 'label');
    head.append(el('span', '', 'Findings'), el('span', '', findings.length ? `${open} open` : ''));
    const list = el('ul', 'plan-finding-list');
    for (const f of orderFindings(findings)) {
      const li = el('li', `${f.severity}${f.resolved ? ' resolved' : ''}`);
      const text = el('div', 'finding-text');
      const section = (this.currentPlan?.sections ?? []).findIndex((s) => s.heading === f.task);
      const issue = el(section >= 0 ? 'button' : 'span', `finding-issue${section >= 0 ? ' link-button' : ''}`, f.issue);
      if (section >= 0) {
        issue.title = 'Show associated section';
        issue.addEventListener('click', () => {
          this.showPart(`[data-part="section-${section}"]`);
        });
      }
      text.append(issue);
      const where = findingWhere(f);
      if (where) text.append(el('span', 'meta mono', where));
      li.append(el('span', 'finding-dot'), text, el('span', 'meta', f.resolved ? 'resolved' : f.severity));
      list.append(li);
    }
    this.findings.replaceChildren(head, list);
  }

  renderChat(items, running) {
    const list = el('div', 'plan-chat-list');
    for (const item of items) {
      const row = el('div', `chat-${item.kind}`);
      row.append(el('span', 'who', item.kind === 'user' ? 'You' : 'bonsai'));
      if (item.kind === 'assistant') {
        const body = el('span', 'chat-body');
        body.append(renderMarkdown(item.text ?? ''));
        row.append(body);
      } else {
        row.append(el('span', 'chat-body', item.text ?? ''));
      }
      list.append(row);
    }
    if (running) list.append(el('div', 'meta', 'Working…'));
    this.chat.replaceChildren(el('h2', 'label', 'Planner chat'), items.length || running ? list : el('div', 'meta', 'No messages yet.'));
    list.scrollTop = list.scrollHeight;
  }
}
