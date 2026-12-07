// Source mapping keeps comments bound to the exact Markdown the user saw,
// including ranges crossing inline formatting. The API checks it again.
import { renderMarkdown } from './markdown.js';
import { el } from './view.js';

const sourceOffsets = new WeakMap();
export const normalizePlanText = (text) => text.replace(/\r\n?/g, '\n');

export function selectionLabel(target) {
  if (target.kind === 'title') return 'Plan title';
  if (target.kind === 'section_body' || target.kind === 'section_heading') return `Section ${target.index + 1}`;
  if (target.kind === 'phase_name') return `Phase ${target.phase + 1}`;
  if (target.kind === 'question') return `Question ${target.index + 1}`;
  return `${target.phase == null ? '' : `Phase ${target.phase + 1} · `}Task ${target.index + 1}`;
}

export function selectionError(code) {
  if (code === 'plan_changed') return 'The plan changed. Select the current text before sending this comment.';
  if (code === 'invalid_plan_selection') return 'This selection no longer matches the plan. Select the text again.';
  if (code === 'session_busy') return 'Wait for the planner to finish, then send this comment.';
  if (code === 'scope_denied') return 'Commenting needs control access to this session.';
  return 'The comment was not accepted. Check the connection and try again.';
}

export function sourceSelection(revision, target, source, start, end) {
  const normalized = normalizePlanText(source);
  if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start < 0 || start >= end || end > normalized.length || end - start > 4096) return null;
  // Do not admit half of a surrogate pair at either boundary.
  if ((start && /[\uDC00-\uDFFF]/.test(normalized[start])) || /[\uD800-\uDBFF]/.test(normalized[end - 1])) return null;
  const quote = normalized.slice(start, end);
  if (!quote.trim()) return null;
  return { revision, target, start, end, quote };
}

/** Render a single addressable plan field and retain its text-node mapping. */
export function renderPlanText(node, source, target, markdown = false) {
  source = normalizePlanText(source);
  node.dataset.planTarget = JSON.stringify(target);
  node.planSource = source;
  const map = (text, offset) => sourceOffsets.set(text, offset);
  if (markdown) node.append(renderMarkdown(source, map));
  else {
    const text = document.createTextNode(source);
    map(text, 0);
    node.append(text);
  }
  return node;
}

function textPoint(node, offset, end) {
  if (node.nodeType === 3) {
    const start = sourceOffsets.get(node);
    return start == null ? null : start + offset;
  }
  const children = [...node.childNodes];
  let child = children[end ? offset - 1 : offset];
  if (!child) return null;
  while (child.nodeType !== 3) {
    child = end ? child.lastChild : child.firstChild;
    if (!child) return null;
  }
  return textPoint(child, end ? child.textContent.length : 0, end);
}

/** Return a range only when both endpoints belong to one plan field. */
export function selectionFromRange(range, revision, root) {
  if (range.collapsed) return null;
  const field = (node) => (node.nodeType === 1 ? node : node.parentElement)?.closest('[data-plan-target]');
  const start = field(range.startContainer);
  if (!start || !root.contains(start) || start !== field(range.endContainer)) return null;
  const a = textPoint(range.startContainer, range.startOffset, false);
  const b = textPoint(range.endContainer, range.endOffset, true);
  return a == null || b == null ? null : sourceSelection(revision, JSON.parse(start.dataset.planTarget), start.planSource, a, b);
}

/** A pending comment stays with its session, even while the user switches. */
export class PlanCommentView {
  constructor(send) {
    this.send = send;
    this.drafts = new Map();
    this.sessionId = null;
    this.busy = false;
    this.root = el('section', 'plan-comment');
    this.root.setAttribute('aria-label', 'Selection comment');
    this.heading = el('h2', 'label', 'Selection comment');
    this.empty = el('p', 'meta', 'Select plan text to comment, or use a section’s Comment button.');
    this.form = el('form');
    this.where = el('p', 'meta');
    this.quote = el('blockquote');
    this.input = el('textarea');
    this.input.rows = 3;
    this.input.placeholder = 'What should change?';
    this.input.setAttribute('aria-label', 'Comment on selected plan text');
    this.intent = el('select');
    this.intent.setAttribute('aria-label', 'Comment action');
    for (const [value, label] of [['revise', 'Revise section'], ['finding', 'Add as finding']]) {
      const option = el('option', '', label); option.value = value; this.intent.append(option);
    }
    this.input.addEventListener('input', () => { const draft = this.drafts.get(this.sessionId); if (draft) draft.text = this.input.value; this.render(); });
    this.intent.addEventListener('change', () => { const draft = this.drafts.get(this.sessionId); if (draft) draft.intent = this.intent.value; });
    this.status = el('p', 'meta');
    this.status.setAttribute('role', 'status');
    this.submit = el('button', 'button primary', 'Send to planner');
    this.submit.type = 'submit';
    const clear = el('button', 'link-button', 'Dismiss'); clear.type = 'button';
    clear.addEventListener('click', () => { this.drafts.delete(this.sessionId); this.render(); });
    this.clear = clear;
    const actions = el('div', 'plan-comment-actions'); actions.append(clear, this.submit);
    this.form.append(this.where, this.quote, this.input, this.intent, this.status, actions);
    this.form.addEventListener('submit', (event) => { event.preventDefault(); this.submitComment(); });
    this.root.append(this.heading, this.empty, this.form);
  }

  update(id, revision, readOnly, running) {
    if (this.sessionId !== id) {
      this.sessionId = id;
      const draft = this.drafts.get(id);
      this.input.value = draft?.text ?? '';
      this.intent.value = draft?.intent ?? 'revise';
    }
    this.revision = revision;
    this.readOnly = readOnly;
    this.running = running;
    this.render();
  }

  select(selection, focus = false) {
    if (this.readOnly || this.busy) return;
    const previous = this.drafts.get(this.sessionId);
    if (JSON.stringify(previous?.selection) === JSON.stringify(selection)) return;
    this.drafts.set(this.sessionId, { selection, text: previous?.text ?? '', intent: previous?.intent ?? 'revise', error: '' });
    this.input.value = previous?.text ?? '';
    this.intent.value = previous?.intent ?? 'revise';
    this.render();
    if (focus) { this.root.scrollIntoView({ block: 'nearest' }); this.input.focus(); }
  }

  render() {
    const draft = this.drafts.get(this.sessionId);
    this.empty.hidden = !!draft;
    this.form.hidden = !draft;
    if (!draft) return;
    const stale = draft.selection.revision !== this.revision;
    this.where.textContent = `${selectionLabel(draft.selection.target)} · revision ${draft.selection.revision}`;
    this.quote.textContent = draft.selection.quote;
    this.status.textContent = draft.error || (stale ? selectionError('plan_changed') : this.running ? 'Wait for the planner to finish.' : 'The planner will receive your comment and this exact selection.');
    this.status.classList.toggle('error', !!draft.error || stale);
    this.input.disabled = this.readOnly || this.busy;
    this.intent.disabled = this.readOnly || this.busy;
    this.clear.disabled = this.busy;
    this.submit.disabled = this.readOnly || this.busy || this.running || stale || !draft.text.trim() || draft.text.length > 4096;
    this.submit.textContent = this.busy ? 'Sending…' : 'Send to planner';
  }

  async submitComment() {
    if (this.submit.disabled) return;
    const id = this.sessionId;
    const draft = this.drafts.get(id);
    if (!draft || this.busy) return;
    this.busy = true;
    draft.error = '';
    this.render();
    try {
      await this.send(id, { selection: draft.selection, intent: draft.intent, text: draft.text });
      if (this.drafts.get(id) === draft) this.drafts.delete(id);
    } catch (e) { draft.error = selectionError(e.code); }
    finally { this.busy = false; this.render(); }
  }
}
