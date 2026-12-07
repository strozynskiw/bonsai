// Plan canvas (ui-design/SPEC.md §5.4): the plan agent's document, live from
// `plan` events, with its findings and a compact planner chat. "Start coding"
// hands the plan to the coding agent, as the TUI's /start does.
//
// Board and Graph need task dependencies in the plan model (SPEC gap G9);
// selection comments need structured planner input (G10). Both stay out
// until the server has them.
import { el } from './view.js';
import { renderMarkdown } from './markdown.js';

/** @typedef {{heading: string, body: string}} Section */
/** @typedef {{text: string, done: boolean}} Task */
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
  return tasks.map((t) => `- [${t.done ? 'x' : ' '}] ${t.text}`).join('\n');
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
   * @param {{start: (phase: number|null) => Promise<void>, send: (text: string) => Promise<void>, toggle: (request: {revision: number, phase: number|null, index: number, done: boolean}) => Promise<void>, close: () => void, exportPlan: () => void, rerender: () => void}} actions
   */
  constructor(root, actions) {
    this.root = root;
    this.actions = actions;
    this.head = el('header', 'plan-head');
    this.outline = el('nav', 'plan-outline');
    this.outline.setAttribute('aria-label', 'Plan outline');
    this.doc = el('article', 'plan-doc');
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
    this.form.append(this.input, this.note);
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
    this.side.append(this.findings, this.chat, this.form);
    this.root.replaceChildren(this.head, this.outline, this.doc, this.side);
    this.keys = { head: '', outline: '', doc: '', findings: '', chat: '' };
    this.error = '';
    this.busy = false;
    this.toggling = false;
  }

  async submit() {
    const text = this.input.value.trim();
    if (!text || this.busy) return;
    this.busy = true;
    this.error = '';
    this.input.value = '';
    try {
      await this.actions.send(text);
    } catch (e) {
      // Give the text back so nothing typed is lost.
      if (!this.input.value) this.input.value = text;
      this.error = `Not sent: ${e.code ?? e.message}`;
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
      await this.actions.start(phase);
    } catch (e) {
      this.error = `Could not start: ${e.code ?? e.message}`;
    } finally {
      this.busy = false;
      this.keys.head = '';
      this.keys.doc = '';
      this.actions.rerender();
    }
  }

  /**
   * Rebuilds only the panes whose content changed, so streaming chat does
   * not reset the document's scroll or the composer's text.
   * @param {any} session
   * @param {string} title
   * @param {{mode: string|null, running: boolean, readOnly: boolean, drafting: string|null}} view
   */
  render(session, title, view) {
    const plan = session.plan ?? null;
    const drafting = view.running && view.mode === 'planning' ? view.drafting : null;
    const can = startState({ plan, running: view.running, readOnly: view.readOnly });
    const head = JSON.stringify([title, view.mode, plan?.title, can, this.busy, this.error]);
    if (head !== this.keys.head) {
      this.keys.head = head;
      this.renderHead(title, view.mode, plan, can);
    }
    const outline = JSON.stringify([planParts(plan).map((p) => [p.key, p.label]), drafting]);
    if (outline !== this.keys.outline) {
      this.keys.outline = outline;
      this.renderOutline(plan, drafting);
    }
    const doc = JSON.stringify([plan, drafting, can.ok, view.mode, !view.readOnly]);
    if (doc !== this.keys.doc) {
      this.keys.doc = doc;
      this.renderDoc(plan, drafting, can.ok, view.mode, !view.readOnly);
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
    this.note.textContent = this.error || (view.mode === 'planning' ? 'The plan agent reads and writes only the plan. ⌘↵ sends.' : 'Sending switches this session to the plan agent. ⌘↵ sends.');
    this.note.classList.toggle('error', !!this.error);
  }

  renderHead(title, mode, plan, can) {
    const back = el('button', 'plan-back', `← ${title}`);
    back.type = 'button';
    back.addEventListener('click', () => this.actions.close());
    const badge = el('span', `plan-badge ${mode === 'planning' ? 'planning' : ''}`, mode === 'planning' ? 'Plan mode · read-only' : 'Coding mode');
    const name = el('span', 'plan-title', plan?.title?.trim() || 'Untitled plan');
    const tabs = el('div', 'plan-tabs');
    tabs.setAttribute('role', 'tablist');
    for (const [label, on] of [['Document', true], ['Board', false], ['Graph', false]]) {
      const tab = el('button', on ? 'active' : '', label);
      tab.type = 'button';
      tab.setAttribute('role', 'tab');
      tab.setAttribute('aria-selected', String(on));
      if (!on) {
        tab.disabled = true;
        tab.title = 'Needs task dependencies in the plan model';
      }
      tabs.append(tab);
    }
    const exportButton = el('button', 'button quiet', 'Export');
    exportButton.type = 'button';
    exportButton.disabled = planIsEmpty(plan);
    exportButton.addEventListener('click', () => this.actions.exportPlan());
    const start = el('button', 'button primary', this.busy ? 'Starting…' : 'Start coding →');
    start.type = 'button';
    start.disabled = !can.ok || this.busy;
    start.title = can.why;
    start.addEventListener('click', () => this.start(null));
    this.head.replaceChildren(back, badge, name, tabs, el('span', 'spacer'), exportButton, start);
  }

  renderOutline(plan, drafting) {
    const parts = planParts(plan);
    const list = el('ul');
    for (const part of parts) {
      const li = el('li');
      const go = el('button', part.key === drafting ? 'drafting' : '', part.label);
      go.type = 'button';
      go.addEventListener('click', () => this.doc.querySelector(`[data-part="${part.key}"]`)?.scrollIntoView({ block: 'start', behavior: 'smooth' }));
      li.append(go);
      list.append(li);
    }
    this.outline.replaceChildren(el('h2', 'label', 'Outline'), parts.length ? list : el('div', 'meta', 'Empty'));
  }

  renderDoc(plan, drafting, canStart, mode, editable) {
    const inner = el('div', 'plan-doc-inner');
    if (planIsEmpty(plan)) {
      inner.append(
        el('h1', '', 'No plan yet'),
        el('p', 'meta', mode === 'planning'
          ? 'Tell the planner what to plan in the chat. It reads the code and writes the plan here as it goes.'
          : 'Send a message in the chat to switch this session to the plan agent; it writes the plan here.'),
      );
      this.doc.replaceChildren(inner);
      return;
    }
    inner.append(el('h1', '', plan.title?.trim() || 'Untitled plan'));
    const part = (key, ...children) => {
      const box = el('section', `plan-part${key === drafting ? ' drafting' : ''}`);
      box.dataset.part = key;
      box.append(...children);
      if (key === drafting) box.append(el('div', 'drafting-note', 'bonsai is drafting…'));
      return box;
    };
    (plan.sections ?? []).forEach((s, i) => {
      const body = el('div', 'plan-body');
      body.append(renderMarkdown(s.body ?? ''));
      inner.append(part(`section-${i}`, el('h2', 'plan-heading', s.heading), body));
    });
    (plan.phases ?? []).forEach((p, i) => {
      const head = el('h3', 'plan-phase');
      head.append(el('span', '', `Phase ${i + 1} · ${p.name}`), el('span', 'meta', `${p.tasks.length} task${p.tasks.length === 1 ? '' : 's'}`));
      if (canStart && plan.phases.length > 1) {
        const go = el('button', 'link-button', 'Start this phase');
        go.type = 'button';
        go.addEventListener('click', () => this.start(i));
        head.append(go);
      }
      inner.append(part(`phase-${i}`, head, this.taskList(plan, i, editable)));
    });
    if (!plan.phases?.length && plan.tasks?.length) inner.append(part('tasks', el('h3', 'plan-phase', 'Tasks'), this.taskList(plan, null, editable)));
    if (plan.questions?.length) {
      const list = el('ul', 'plan-questions');
      for (const q of plan.questions) list.append(el('li', '', q));
      inner.append(part('questions', el('h2', 'plan-heading', 'Open questions'), list));
    }
    this.doc.replaceChildren(inner);
    if (drafting) this.doc.querySelector(`[data-part="${drafting}"]`)?.scrollIntoView({ block: 'nearest' });
  }

  /**
   * A phase's (or the flat plan's) tasks, each with a status checkbox. The
   * text is the planner's to change; the status is the user's too.
   * @param {Plan} plan @param {number|null} phase @param {boolean} editable
   */
  taskList(plan, phase, editable) {
    const tasks = (phase == null ? plan.tasks : plan.phases[phase].tasks) ?? [];
    const list = el('ul', 'plan-tasks');
    tasks.forEach((task, index) => {
      const li = el('li', task.done ? 'done' : '');
      const mark = /** @type {HTMLButtonElement} */ (el('button', 'task-mark'));
      mark.type = 'button';
      mark.setAttribute('role', 'checkbox');
      mark.setAttribute('aria-checked', String(task.done));
      mark.setAttribute('aria-label', task.text);
      mark.disabled = !editable || this.toggling;
      mark.title = editable ? (task.done ? 'Mark to do' : 'Mark done') : 'Read-only';
      mark.addEventListener('click', () => this.toggle(plan, phase, index));
      const text = el('span', 'task-text');
      text.append(renderMarkdown(task.text));
      li.append(mark, text);
      list.append(li);
    });
    return list;
  }

  /** Flip one task's status on the server; the plan event redraws it. */
  async toggle(plan, phase, index) {
    const request = toggleRequest(plan, phase, index);
    if (!request || this.toggling) return;
    this.toggling = true;
    this.error = '';
    this.keys.doc = '';
    this.actions.rerender();
    try {
      await this.actions.toggle(request);
    } catch (e) {
      this.error = e.code === 'plan_changed'
        ? 'The plan changed before that click; it now shows the latest.'
        : `Not changed: ${e.code ?? e.message}`;
    } finally {
      this.toggling = false;
      this.keys.doc = '';
      this.keys.head = '';
      this.actions.rerender();
    }
  }

  renderFindings(findings) {
    const open = findings.filter((f) => !f.resolved).length;
    const head = el('h2', 'label');
    head.append(el('span', '', 'Findings'), el('span', '', findings.length ? `${open} open` : ''));
    const list = el('ul', 'plan-finding-list');
    for (const f of orderFindings(findings)) {
      const li = el('li', `${f.severity}${f.resolved ? ' resolved' : ''}`);
      const text = el('div', 'finding-text');
      text.append(el('span', 'finding-issue', f.issue));
      const where = findingWhere(f);
      if (where) text.append(el('span', 'meta mono', where));
      li.append(el('span', 'finding-dot'), text, el('span', 'meta', f.resolved ? 'resolved' : f.severity));
      list.append(li);
    }
    this.findings.replaceChildren(head, findings.length ? list : el('div', 'meta', 'No findings.'));
  }

  renderChat(items, running) {
    const list = el('div', 'plan-chat-list');
    for (const item of items) {
      const row = el('div', `chat-${item.kind}`);
      row.append(el('span', 'who', item.kind === 'user' ? 'You: ' : 'bonsai: '));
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
