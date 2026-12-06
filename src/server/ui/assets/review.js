// Review (ui-design/SPEC.md §5.3): the session's change set, inline comments
// with an intent, and the completion report. Comments are drafts in this
// browser until sent; sending turns them into one follow-up message.
import { el } from './view.js';

/** @typedef {'ask'|'fix'|'note'} Intent */
/** @typedef {{id: string, path: string, anchor: string, line: number|null, code: string, text: string, intent: Intent, state: 'draft'|'sent'|'note', at: number}} Comment */

const INTENTS = /** @type {const} */ (['ask', 'fix', 'note']);
const INTENT_LABEL = { ask: 'Ask', fix: 'Fix', note: 'Note' };
const STATE_LABEL = { draft: 'draft', sent: 'sent', note: 'note to self' };

/**
 * Files this session changed, in first-touched order, with every edit's
 * diff (several edits to one file stay separate, oldest first).
 * @returns {Map<string, {path: string, added: number, removed: number, edits: {key: string, diff: any}[]}>}
 */
export function collectChanges(items) {
  const files = new Map();
  for (const item of items) {
    if (item.kind !== 'tool' || !item.diff) continue;
    [item.diff, ...(item.diff.additional_files ?? [])].forEach((diff, index) => {
      if (!diff?.path) return;
      const file = files.get(diff.path) ?? { path: diff.path, added: 0, removed: 0, edits: [] };
      file.added += diff.added_lines ?? 0;
      file.removed += diff.removed_lines ?? 0;
      file.edits.push({ key: `${item.key}:${index}`, diff });
      files.set(diff.path, file);
    });
  }
  return files;
}

/**
 * The message that carries the given comments to an agent: a follow-up in
 * this session, or (with `from`) the brief of a new agent that never saw
 * the work, so it is told where the changes came from.
 * @param {Comment[]} comments
 * @param {{ id: number, title: string } | null} [from]
 */
export function composeMessage(comments, from = null) {
  const lines = [
    from
      ? `Review comments on changes another agent made in session ${from.id} (${from.title}); they are in the working tree now. Read each file before you change it. Handle each one:`
      : 'Review comments on the changes in this session. Handle each one:',
    '- Ask: answer the question; do not edit files for it.',
    '- Fix: make the change, editing only the file named.',
    '',
  ];
  comments.forEach((comment, index) => {
    const where = comment.line ? `${comment.path}:${comment.line}` : comment.path;
    lines.push(`${index + 1}. ${INTENT_LABEL[comment.intent]} — ${where}`);
    if (comment.code.trim()) lines.push(`   Line: \`${comment.code.trim()}\``);
    for (const [i, text] of comment.text.trim().split('\n').entries()) {
      lines.push(`${i === 0 ? '   Comment: ' : '   '}${text}`);
    }
  });
  return lines.join('\n');
}

function storageKey(sessionId) {
  return `bonsai.review.${sessionId}`;
}

/** @returns {Comment[]} */
export function loadComments(sessionId) {
  try {
    const value = JSON.parse(localStorage.getItem(storageKey(sessionId)) ?? '[]');
    return Array.isArray(value) ? value : [];
  } catch {
    return [];
  }
}

function saveComments(sessionId, comments) {
  try {
    localStorage.setItem(storageKey(sessionId), JSON.stringify(comments));
  } catch {
    // Storage full or disabled: comments stay in memory for this page.
  }
}

/**
 * Owns the Review section. `send(text)` posts one follow-up message and
 * rejects with the API error when the agent cannot take it.
 */
export class ReviewView {
  /** @param {HTMLElement} root @param {{send: (text: string) => Promise<void>, handoff: (comments: Comment[]) => Promise<boolean>, close: () => void, rerender: () => void}} actions */
  constructor(root, actions) {
    this.root = root;
    this.actions = actions;
    this.sessionId = null;
    /** @type {Comment[]} */ this.comments = [];
    this.path = null;
    /** @type {{anchor: string, path: string, line: number|null, code: string, text: string, intent: Intent}|null} */
    this.composing = null;
    this.error = '';
    this.busy = false;
    this.key = '';
  }

  open(sessionId, path = null) {
    if (this.sessionId !== sessionId) {
      this.sessionId = sessionId;
      this.comments = loadComments(sessionId);
      this.composing = null;
    }
    this.path = path;
    this.error = '';
    this.key = '';
  }

  /** Re-renders only when the change set or the review state changed. */
  render(session, title) {
    const files = collectChanges(session.items);
    if (!this.path || !files.has(this.path)) this.path = files.keys().next().value ?? null;
    const report = [...session.items].reverse().find((item) => item.kind === 'completion')?.report ?? null;
    const key = JSON.stringify([
      title,
      [...files.values()].map((f) => [f.path, f.edits.map((e) => e.key)]),
      report,
      this.comments,
      this.path,
      this.composing && [this.composing.anchor, this.composing.intent],
      this.error,
      this.busy,
    ]);
    if (key === this.key) return;
    this.key = key;
    this.root.replaceChildren(this.header(title), this.fileList(files), this.diffPane(files), this.side(report));
    this.root.querySelector('.composer-box textarea')?.focus();
  }

  invalidate() {
    this.key = '';
  }

  persist() {
    saveComments(this.sessionId, this.comments);
    this.invalidate();
  }

  openComments() {
    return this.comments.filter((c) => c.state === 'draft');
  }

  header(title) {
    const head = el('header', 'review-head');
    const back = el('button', 'link-button', `← ${title}`);
    back.type = 'button';
    back.addEventListener('click', () => this.actions.close());
    const counts = { draft: 0, sent: 0, note: 0 };
    for (const c of this.comments) counts[c.state] += 1;
    const summary = [
      `${this.comments.length} comment${this.comments.length === 1 ? '' : 's'}`,
      counts.sent && `${counts.sent} sent`,
      counts.draft && `${counts.draft} draft${counts.draft === 1 ? '' : 's'}`,
      counts.note && `${counts.note} note${counts.note === 1 ? '' : 's'}`,
    ].filter(Boolean);
    head.append(back, el('h1', '', 'Review'), el('span', 'meta', summary.join(' · ')), el('span', 'spacer'));
    if (this.error) {
      const error = el('span', 'review-error', this.error);
      error.setAttribute('role', 'alert');
      head.append(error);
    }
    const pending = this.openComments();
    const send = el('button', 'button primary', pending.length ? `Send ${pending.length} open comment${pending.length === 1 ? '' : 's'}` : 'No open comments');
    send.type = 'button';
    send.disabled = !pending.length || this.busy;
    send.addEventListener('click', () => this.send(pending));
    const handoff = el('button', 'button', 'New agent');
    handoff.type = 'button';
    handoff.title = 'Hand the open comments to a new agent instead of this one';
    handoff.disabled = !pending.length || this.busy;
    handoff.addEventListener('click', () => this.send(pending, true));
    head.append(handoff, send);
    return head;
  }

  fileList(files) {
    const nav = el('nav', 'review-files');
    nav.setAttribute('aria-label', 'Changed files');
    nav.append(el('h2', 'label', 'Changed files'));
    if (!files.size) nav.append(el('p', 'meta', 'This session has not changed any files yet.'));
    const list = el('ul');
    for (const file of files.values()) {
      const li = el('li');
      const button = el('button', 'review-file');
      button.type = 'button';
      button.setAttribute('aria-current', String(file.path === this.path));
      const open = this.comments.filter((c) => c.path === file.path && c.state !== 'sent').length;
      button.append(el('span', 'path', file.path), el('span', 'count', open ? String(open) : ''));
      button.title = `${file.path} · +${file.added} −${file.removed}`;
      button.addEventListener('click', () => {
        this.path = file.path;
        this.composing = null;
        this.invalidate();
        this.actions.rerender();
      });
      li.append(button);
      list.append(li);
    }
    nav.append(list);
    return nav;
  }

  diffPane(files) {
    const pane = el('section', 'review-diff');
    const file = this.path ? files.get(this.path) : null;
    if (!file) {
      pane.append(el('div', 'empty', 'Nothing to review yet.'));
      return pane;
    }
    const head = el('div', 'review-file-head');
    const counts = el('span', 'mono');
    counts.append(el('span', 'plus', `+${file.added}`), ' ', el('span', 'minus', `−${file.removed}`));
    head.append(el('span', 'path', file.path), counts);
    pane.append(head);
    file.edits.forEach((edit, editIndex) => {
      if (file.edits.length > 1) pane.append(el('div', 'edit-label', `Edit ${editIndex + 1} of ${file.edits.length}`));
      const block = el('div', 'review-hunks');
      if (!edit.diff.hunks?.length) block.append(el('div', 'more', edit.diff.status === 'deleted' ? 'File deleted' : 'No line changes'));
      (edit.diff.hunks ?? []).forEach((hunk, hunkIndex) => {
        if (hunkIndex > 0) block.append(el('div', 'hunk-gap', '⋯'));
        (hunk.lines ?? []).forEach((line, lineIndex) => {
          const anchor = `${edit.key}:${hunkIndex}:${lineIndex}`;
          block.append(this.lineRow(file.path, anchor, line));
          for (const comment of this.comments.filter((c) => c.anchor === anchor)) block.append(this.thread(comment));
          if (this.composing?.anchor === anchor) block.append(this.composer());
        });
      });
      if (edit.diff.truncated) block.append(el('div', 'more', 'Diff truncated by the server'));
      pane.append(block);
    });
    return pane;
  }

  lineRow(path, anchor, line) {
    const row = el('button', `diff-row ${line.kind}`);
    row.type = 'button';
    const number = line.new_line ?? line.old_line ?? null;
    row.title = 'Comment on this line';
    const sign = line.kind === 'added' ? '+' : line.kind === 'removed' ? '−' : ' ';
    row.append(
      el('span', 'ln', line.old_line == null ? '' : String(line.old_line)),
      el('span', 'ln', line.new_line == null ? '' : String(line.new_line)),
      el('span', 'code', `${sign} ${line.content}`),
    );
    row.addEventListener('click', () => {
      this.composing = { anchor, path, line: number, code: line.content, text: this.composing?.text ?? '', intent: this.composing?.intent ?? 'fix' };
      this.invalidate();
      this.actions.rerender();
    });
    return row;
  }

  thread(comment) {
    const box = el('div', `thread ${comment.state}`);
    box.id = `comment-${comment.id}`;
    const head = el('div', 'thread-head');
    head.append(el('span', '', 'You'), el('span', 'chip', INTENT_LABEL[comment.intent].toLowerCase()), el('span', 'spacer'), el('span', `state ${comment.state}`, STATE_LABEL[comment.state]));
    box.append(head, el('div', 'thread-body', comment.text));
    const actions = el('div', 'thread-actions');
    if (comment.state === 'draft') {
      actions.append(this.textButton('Send now', () => this.send([comment])));
    }
    if (comment.state !== 'sent') {
      actions.append(
        this.textButton('Delete', () => {
          this.comments = this.comments.filter((c) => c.id !== comment.id);
          this.persist();
          this.actions.rerender();
        }),
      );
    }
    if (actions.childElementCount) box.append(actions);
    return box;
  }

  composer() {
    const draft = /** @type {NonNullable<ReviewView['composing']>} */ (this.composing);
    const box = el('div', 'composer-box');
    box.append(el('div', 'meta', `New comment${draft.line ? ` · line ${draft.line}` : ''}`));
    const text = /** @type {HTMLTextAreaElement} */ (el('textarea'));
    text.rows = 3;
    text.placeholder = 'What should change, or what do you want to know?';
    text.setAttribute('aria-label', 'Comment');
    text.value = draft.text;
    text.addEventListener('input', () => {
      draft.text = text.value;
      add.disabled = now.disabled = !text.value.trim();
      now.disabled = now.disabled || draft.intent === 'note';
    });
    const row = el('div', 'composer-row');
    const intents = el('div', 'segmented');
    intents.setAttribute('role', 'radiogroup');
    intents.setAttribute('aria-label', 'Intent');
    for (const intent of INTENTS) {
      const option = el('button', '', INTENT_LABEL[intent]);
      option.type = 'button';
      option.setAttribute('role', 'radio');
      option.setAttribute('aria-checked', String(draft.intent === intent));
      option.addEventListener('click', () => {
        draft.intent = intent;
        this.invalidate();
        this.actions.rerender();
      });
      intents.append(option);
    }
    const cancel = this.textButton('Cancel', () => {
      this.composing = null;
      this.invalidate();
      this.actions.rerender();
    });
    const add = el('button', 'button', draft.intent === 'note' ? 'Save note' : 'Add to review');
    add.type = 'button';
    add.addEventListener('click', () => this.addComment(draft, false));
    const now = el('button', 'button primary', 'Send now');
    now.type = 'button';
    now.addEventListener('click', () => this.addComment(draft, true));
    add.disabled = !draft.text.trim();
    now.disabled = !draft.text.trim() || draft.intent === 'note' || this.busy;
    row.append(intents, el('span', 'spacer'), cancel, add, now);
    box.append(text, row);
    text.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') cancel.click();
      if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) add.click();
    });
    return box;
  }

  addComment(draft, sendNow) {
    if (!draft.text.trim()) return;
    /** @type {Comment} */
    const comment = {
      id: `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`,
      path: draft.path,
      anchor: draft.anchor,
      line: draft.line,
      code: draft.code,
      text: draft.text.trim(),
      intent: draft.intent,
      state: draft.intent === 'note' ? 'note' : 'draft',
      at: Date.now(),
    };
    this.comments = [...this.comments, comment];
    this.composing = null;
    this.persist();
    if (sendNow && comment.state === 'draft') this.send([comment]);
    else this.actions.rerender();
  }

  /** @param {Comment[]} comments @param {boolean} [handoff] to a new agent */
  async send(comments, handoff = false) {
    if (!comments.length || this.busy) return;
    this.busy = true;
    this.error = '';
    this.invalidate();
    this.actions.rerender();
    // Mark them sent before a hand-off navigates away from this review.
    const sessionId = this.sessionId;
    const ids = new Set(comments.map((c) => c.id));
    const sent = () => {
      const next = this.comments.map((c) => (ids.has(c.id) ? { ...c, state: 'sent' } : c));
      saveComments(sessionId, next);
      if (this.sessionId === sessionId) this.comments = next;
    };
    try {
      if (handoff) {
        if (await this.actions.handoff(comments)) sent();
      } else {
        await this.actions.send(composeMessage(comments));
        sent();
      }
    } catch (e) {
      this.error = e.code === 'message_conflict' ? 'Agent is busy — wait for the run to end, then send' : `Not sent: ${e.code ?? e.message}`;
    } finally {
      this.busy = false;
      this.invalidate();
      this.actions.rerender();
    }
  }

  side(report) {
    const aside = el('aside', 'review-side');
    const comments = el('section');
    comments.append(el('h2', 'label', 'Comments'));
    if (!this.comments.length) comments.append(el('p', 'meta', 'Click a line in the diff to comment on it.'));
    const list = el('ul', 'comment-list');
    for (const comment of this.comments) {
      const li = el('li');
      const button = el('button', 'comment-row');
      button.type = 'button';
      const where = `${comment.path.split('/').pop()}${comment.line ? `:${comment.line}` : ''} · ${comment.intent}`;
      const text = el('span', 'comment-text');
      text.append(el('span', '', comment.text.split('\n')[0]), el('span', 'where', where));
      button.append(el('span', `dot ${comment.state}`), text, el('span', 'state', STATE_LABEL[comment.state]));
      button.addEventListener('click', () => {
        this.path = comment.path;
        this.invalidate();
        this.actions.rerender();
        requestAnimationFrame(() => document.getElementById(`comment-${comment.id}`)?.scrollIntoView({ block: 'center' }));
      });
      li.append(button);
      list.append(li);
    }
    comments.append(list);
    const note = el('p', 'meta fine', 'Open comments go to the agent as one follow-up in this session, or to a new agent. Notes stay here.');
    aside.append(comments, note, this.reportPanel(report));
    return aside;
  }

  reportPanel(report) {
    const section = el('section', 'report');
    section.append(el('h2', 'label', 'Completion report'));
    if (!report) {
      section.append(el('p', 'meta', 'No run has finished yet.'));
      return section;
    }
    const list = el('ul', 'report-list');
    const add = (label, value, tone = '') => {
      const li = el('li');
      li.append(el('span', 'k', label), el('span', `v ${tone}`, value));
      list.append(li);
    };
    add('Run', report.status ?? 'unknown', report.status === 'completed' ? 'ok' : 'warn');
    const verification = report.verification;
    if (verification) {
      const freshness = report.verification_evidence?.freshness;
      add('Verification', `${verification.status}${freshness && freshness !== 'fresh' ? ` · ${freshness}` : ''}`, verification.status === 'passed' && freshness === 'fresh' ? 'ok' : 'warn');
      for (const check of verification.checks ?? []) {
        add(`  ${check.name}`, `${check.status}${check.exit_code != null ? ` · exit ${check.exit_code}` : ''}`, check.status === 'passed' ? 'ok' : 'warn');
      }
    } else {
      add('Verification', 'not run', 'warn');
    }
    if (report.review) add('Self-review', report.review.status ?? 'recorded');
    const auth = report.authorization;
    if (auth?.decisions) {
      add('Permissions', `${auth.allowed} allowed · ${auth.denied} denied${auth.user_approved ? ` · ${auth.user_approved} by you` : ''}`);
    }
    add('Changed files', String(report.changed_files?.length ?? 0));
    section.append(list);
    for (const caveat of report.caveats ?? []) section.append(el('p', 'caveat', caveat));
    section.append(el('p', 'meta fine', "Built from bonsai's ledgers, not from the model's summary."));
    return section;
  }

  textButton(label, onClick) {
    const button = el('button', 'link-button', label);
    button.type = 'button';
    button.addEventListener('click', onClick);
    return button;
  }
}
