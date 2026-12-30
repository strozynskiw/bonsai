// Review (ui-design/SPEC.md §5.3): the session's change set, inline comments
// with an intent, and the completion report. Comments are drafts in this
// browser until sent; sending turns them into one follow-up message.
import { acceptFix, historicalChecks, compareEdits, completedReviewTurns, diffCounts, earlierButton, editAnchors, editFiles, el, lineNavigation, plural, renderCompletion, recordedDiff, renderEditPreview, reportTools, reportVerification, reviewActions, reviewTarget, uniqueReviewRequests, verificationPanel, verificationSummary } from './view.js';
import { renderMarkdown } from './markdown.js';
import { button as actionButton, selectField, leaveGuard, liveRegion, navigationKey, verticalStep } from './dom.js';
import { netCount } from './store.js';
import { FinishPanel } from './finish.js';
import { openConflicts } from './conflicts.js';

/** @typedef {'ask'|'fix'|'note'} Intent */
/** @typedef {{id: string, path: string, anchor: string, line: number|null, end?: number, removed?: boolean, code: string, text: string, intent: Intent, state: 'draft'|'sent'|'note', at: number, batch?: string, runId?: string, readOnly?: boolean, scoped?: boolean, resolved?: boolean, accepted?: boolean, replyTo?: string}} Comment */
/** @typedef {{location: string, code: string, text: string}} ReviewQuestion */

const LAYOUT = 'bonsai.review.layout';
const UNSAVED = 'Review not saved. Keep this window open.';

// Pair changes only within one uninterrupted run. Keep source indices for
// anchors so changing layouts never moves a draft onto the opposite line.
export function diffRows(lines, split) {
  const rows = [];
  let left = 0, right = 0;
  lines.forEach((line, index) => {
    if (!split || line.kind === 'context') {
      rows.push([index]);
      left = right = rows.length;
    } else {
      const row = line.kind === 'removed' ? left++ : right++;
      (rows[row] ??= []).push(index);
    }
  });
  return rows;
}

// Highlight one changed span only when paired lines share meaningful context.
// Source strings and comment anchors remain unchanged.
export function changedSpan(text, other) {
  const tokens = value => value.match(/[A-Za-z0-9_]+|>=|<=|==|!=|\s+|./gu) ?? [];
  const a = tokens(text), b = tokens(other);
  let first = 0, tail = 0;
  const length = Math.min(a.length, b.length);
  while (first < length && a[first] === b[first]) first++;
  while (tail < length - first && a.at(-1 - tail) === b.at(-1 - tail)) tail++;
  if (first + tail < 2) return null;
  const middle = a.slice(first, a.length - tail).join('');
  return middle.trim() ? [a.slice(0, first).join(''), middle, a.slice(a.length - tail).join('')] : null;
}

// The same hunk coordinates can be reused after a refresh. Match the entire
// excerpt on its original side both when rendering and when resuming a draft.
function matchingRange(entry, lines) {
  const line = lines[0];
  if (!line || entry.line !== (line.new_line ?? line.old_line ?? null)) return;
  const side = line.new_line == null ? 'old_line' : 'new_line';
  if (entry.removed != null && entry.removed !== (side === 'old_line')) return;
  const range = lines.filter(l => l[side] != null);
  const length = (entry.end ?? entry.line) - entry.line + 1;
  const excerpt = range.slice(0, length);
  if (excerpt.length && excerpt.length === length && entry.code === excerpt.map(l => l.content).join('\n')) {
    return { range, excerpt };
  }
}

// Keep the anchor at the start and place the editor below the last line.
function anchorComments(lines, prefix, pending, drafts) {
  const selected = new Set();
  const after = new Map();
  for (const entry of pending) {
    if (!entry.anchor?.startsWith(prefix)) continue;
    const index = Number(entry.anchor.slice(prefix.length));
    if (!lines[index]) continue;
    const match = matchingRange(entry, lines.slice(index));
    if (!match) continue;
    const { range, excerpt } = match;
    if (drafts.has(entry)) {
      for (const l of excerpt) selected.add(l);
    }
    const last = excerpt.at(-1);
    if (!after.has(last)) after.set(last, []);
    after.get(last).push({ entry, range });
  }
  return { selected, after };
}

function locationOf(comment) {
  return comment.line + (comment.end > comment.line ? '-' + comment.end : '') + (comment.removed ? ' (old)' : '');
}

function selectionOf(field) {
  return [field.selectionStart, field.selectionEnd, field.selectionDirection];
}

function commentTitle(comment) {
  return comment.text.trim().split('\n', 1)[0] || 'Continue editing';
}

function textButton(label, onClick) {
  return actionButton(label, onClick, 'link-button');
}

function navButton(text, label, key, onClick) {
  const button = textButton(text, onClick);
  button.title = label + ' (' + key.toUpperCase() + ')';
  button.setAttribute('aria-label', label);
  button.setAttribute('aria-keyshortcuts', key);
  return button;
}

function reviewLocation(c) {
  return c.line ? c.path + ':' + locationOf(c) : c.path;
}

const INTENTS = /** @type {const} */ (['ask', 'fix', 'note']);
const INTENT_LABEL = { ask: 'Ask', fix: 'Fix', note: 'Note' };
const STATE_LABEL = {
  note: 'note to self', waiting: 'needs you', empty: 'no reply',
};
const INCOMPLETE = new Map([
  ['failed', 'failed'], ['interrupted', 'stopped'], ['budget_exhausted', 'budget reached'],
  ['blocked', 'blocked'], ['unverified', 'unverified'],
]);

/**
 * Files this session changed, in first-touched order, with every edit's
 * diff (several edits to one file stay separate, oldest first).
 * @returns {Map<string, {path: string, added: number|null, removed: number|null, edits: {key: string, anchor: string, diff: any}[]}>}
 */
export function collectChanges(items) {
  const files = new Map();
  const anchors = editAnchors(items);
  for (const item of items) {
    if (item.kind !== 'tool') continue;
    editFiles(recordedDiff(item)).forEach((diff, index) => {
      const file = files.get(diff.path) ?? { path: diff.path, edits: [] };
      Object.assign(file, netCount(diff, file.edits.length));
      file.edits.push({ key: `${item.key}:${index}`, anchor: `${anchors.get(item.key) ?? item.key}:${index}`, diff });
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
  // Local notes never belong in the message, even in a mixed selection.
  comments = comments.filter(c => c.intent === 'ask' || c.intent === 'fix');
  if (!comments.length) return '';
  // Older reviews and new-agent handoffs used an ordinary text message.
  if (!from && comments.every(c => c.scoped)) {
    const paths = [...new Set(comments.filter(c => c.intent === 'fix').map(c => c.path))];
    return 'Review fixes for ' + JSON.stringify(paths) + comments.map((c, i) =>
      `\n\n${i + 1}. ${INTENT_LABEL[c.intent]} — ${reviewLocation(c)}\n${c.text}\n${c.code}`).join('');
  }
  const lines = [
    from
      ? `Review comments on changes another agent made in session ${from.id} (${from.title}); they are in the working tree now. Read each file before you change it. Handle each one:`
      : 'Review comments on the changes in this session. Handle each one:',
    '- Ask: answer the question; do not edit files for it.',
    '- Fix: make the change, editing only the file named.',
    '',
  ];
  comments.forEach((comment, index) => {
    const where = reviewLocation(comment);
    lines.push(`${index + 1}. ${INTENT_LABEL[comment.intent]} — ${where}`);
    if (comment.replyTo) lines.push('   Follow-up on the earlier review of this excerpt. Check the current file before relying on these lines.');
    if (comment.end) lines.push('   Lines:', ...comment.code.split('\n').map(line => '    ' + line));
    else if (comment.code.trim()) lines.push(`   Line: \`${comment.code.trim()}\``);
    for (const [i, text] of comment.text.trim().split('\n').entries()) {
      lines.push(`${i === 0 ? '   Comment: ' : '   '}${text}`);
    }
  });
  return lines.join('\n');
}

// Only send coordinates for the specific requests in this batch.
function source({ id, path, anchor, line, end, removed, replyTo }) {
  return { id, path, anchor, line, end, removed, replyTo };
}

function questionFor(c) {
  return { location: reviewLocation(c), code: c.code, text: c.text, source: source(c) };
}

// Match the author-facing transcript, not the model's untrusted-data frame.
function questionDisplay(questions) {
  return 'Read-only review questions\n\n' + questions.map((q, i) =>
    `${i + 1}. ${q.location}\n${q.text}\n${q.code}`).join('\n\n');
}

// A presentation index only. Never infer delivery, authorship or run status
// from transcript text. Require a complete locally sent batch, retain the
// original message, and fall back to plain text for ambiguous matches.
export function reviewRequests(comments, toggle, isolated = false) {
  const batches = new Map(), requests = new Map();
  for (const c of comments) {
    if (!c?.batch || c.state !== 'sent' || !['ask','fix'].includes(c.intent) ||
        ![c.id, c.path, c.code, c.text].every(v => typeof v === 'string')) continue;
    if (!batches.has(c.batch)) batches.set(c.batch, []);
    batches.get(c.batch).push(c);
  }
  for (const batch of batches.values()) {
    const readOnly = batch.every(c => c.readOnly && c.intent === 'ask');
    const scoped = batch.every(c => c.scoped);
    const text = readOnly ? questionDisplay(batch.map(questionFor)) : composeMessage(batch);
    requests.set(text, requests.has(text) ? null : batch.map(c => ({
      id: c.id, path: c.path, text: c.text, intent: INTENT_LABEL[c.intent],
      readOnly, scoped, isolated,
      location: reviewLocation(c), code: c.code,
      get resolved() { return !!c.resolved; },
      get accepted() { return c.accepted; },
      toggle: toggle && (accept => toggle(c, accept === true)),
    })));
  }
  return requests;
}

export function reviewExchanges(items, requests) {
  const exchanges = new Map();
  const turns = completedReviewTurns(items, uniqueReviewRequests(items, requests), (item, batch) => {
    for (const c of batch) exchanges.set(c.id, { key: item.key });
  }, (item, batch) => {
    const outcome = INCOMPLETE.get(item.report?.status);
    if (outcome) for (const c of batch) {
      Object.assign(exchanges.get(c.id), { outcome, resultKey: item.key });
    }
  });
  for (const [item, turn] of turns) {
    const verification = reportVerification(item.report, items);
    for (const c of turn.batch) {
      Object.assign(exchanges.get(c.id), {
        shared: turn.batch.length > 1, reply: turn.reply, verification,
        newer: turn.newer.has(c.path),
        edits: c.intent === 'Fix' ? turn.edits.get(c.path) : undefined,
      });
    }
  }
  return exchanges;
}

/**
 * A worktree preview's files in the shape `collectChanges` returns: one
 * edit per file, the whole change against the run's baseline.
 * @param {{files?: any[]}|null} preview
 */
export function previewChanges(preview) {
  const files = new Map();
  for (const diff of preview?.files ?? []) {
    if (!diff?.path) continue;
    const key = `worktree:${diff.path}`;
    files.set(diff.path, { path: diff.path, added: diff.added_lines ?? 0, removed: diff.removed_lines ?? 0, edits: [{ key, anchor: key, diff }] });
  }
  return files;
}

/** Files the runs changed that have no diff in the chat: too large, binary,
 * a credential file, or from an older version. A review has to name them. */
export function changedWithoutDiff(items, files) {
  const paths = new Set(items.flatMap(item => item.kind === 'completion' ? item.report?.changed_files ?? [] : []).map(file => file.path));
  return [...paths].filter(path => !files.has(path)).map(path => ({ path, byCommand: true }));
}

/** Explicit file links survive an empty/loading preview and missing files. */
export function selectReviewPath(files, path, explicit) {
  if (path && (explicit || files.has(path))) return path;
  return files.keys().next().value ?? null;
}

// Only the hunks displayed for this path count. The first file of a
// multi-file tool result also carries the other files in additional_files.
function sameRevision(previous, file) {
  return previous?.length === file.edits.length && previous.every(({ anchor, diff }, i) => {
    const edit = file.edits[i];
    return anchor === edit.anchor && (diff === edit.diff ||
      (diff.added_lines === edit.diff.added_lines && diff.removed_lines === edit.diff.removed_lines &&
       diff.status === edit.diff.status && diff.truncated === edit.diff.truncated &&
       JSON.stringify(diff.hunks) === JSON.stringify(edit.diff.hunks)));
  });
}

function fileName(path, conflict) {
  const name = el('span', 'path');
  const start = path.lastIndexOf('/') + 1;
  name.append(el('span', '', path.slice(start)));
  if (start) name.append(el('span', 'meta', path.slice(0, start)));
  if (conflict) name.append(el('span', 'count', 'Conflict'));
  return name;
}

const MERGE_STATUS = {
  clean: ['Merges cleanly into the checkout', 'ok'],
  three_way: ['Clean three-way merge', 'ok'],
  applied: ['Already in the checkout', 'ok'],
  conflicts: ['Conflicts with the checkout', 'warn'],
  open: ['Conflict markers left', 'warn'],
};

/**
 * What the landing buttons say and allow, from the latest preview. Merge is
 * off while the preview is missing or names conflicted files (it would apply
 * nothing); every button is off while the agent works or a landing runs.
 * @param {{preview: any, error: string, checking?: boolean}|null} worktree
 * @param {{idle: boolean, busy: boolean}} state
 */
export function landingState(worktree, { idle, busy }) {
  const merge = !worktree?.checking && worktree?.preview?.merge;
  const conflicts = merge?.conflicts ?? [];
  let status;
  if (merge) {
    const [text, tone] = MERGE_STATUS[merge.status] ?? [`Merge status: ${merge.status}`, 'warn'];
    status = { text: conflicts.length ? `${text} in ${plural(conflicts.length, 'file')}` : text, tone };
  } else if (worktree?.error) {
    status = { text: `Could not check the merge: ${worktree.error}`, tone: 'warn' };
  } else {
    status = { text: 'Checking merge…', tone: '' };
  }
  const blocked = worktree?.checking ? status.text : busy ? 'Landing…' : idle ? '' : 'Wait for the agent to finish';
  const mergeWhy = !merge
    ? 'Wait for the merge check'
    : merge.status === 'open' ? 'Ask the agent to finish these files first'
    : merge.status === 'conflicts' ? 'Resolve the conflicts first'
      : 'Merge into the checkout';
  return {
    status,
    conflicts,
    merge: { disabled: !!blocked || !merge || !Object.hasOwn(MERGE_STATUS, merge.status) || ['conflicts', 'open'].includes(merge.status), title: blocked || mergeWhy },
    resolve: merge?.status === 'conflicts' && { disabled: !!blocked, title: blocked || 'Choose what to keep from each side' },
    keep: { disabled: !!blocked, title: blocked || 'Save as a Git branch' },
    discard: { disabled: !!blocked, title: blocked || 'Delete its worktree and changes' },
  };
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

/**
 * Owns the Review section. A successful send returns the run receipt.
 */
export class ReviewView {
  #guard = leaveGuard();
  #unsaved = new Set();
  #position;
  #selectedRun;
  #toFinish = false;
  #report;

  /**
   * @param {HTMLElement} root
   * @param {{flashHint?: (text:string) => void, send: (id: number, request: {questions: ReviewQuestion[]} | {comments: {path:string, range:string, code:string, text:string, intent:Intent}[]}) => Promise<{run_id:string}>, commentLine?: (button: HTMLButtonElement) => void, openWaiting?: (id:number, target:{run_id:string, request_id:number}) => void, chat?: (key:string, commentId?:string) => void, handoff: (comments: Comment[], id: number) => Promise<boolean>, preview: (id: number) => Promise<any>, land: (id: number, action: 'merge'|'keep'|'discard') => Promise<void>, conflicts?: {load: (id: number) => Promise<any>, settle: (id: number, request: object) => Promise<void>}, finish?: {load: (id: number) => Promise<any>, commit: (id: number, request: object) => Promise<any>, destination?: (id: number) => Promise<any>, publish?: (id: number, request: object) => Promise<any>, pullRequests?: import('./finish.js').PullRequests}, close: () => void, rerender: () => void}} actions
   */
  constructor(root, actions) {
    this.root = root;
    this.actions = actions;
    this.sessionId = null;
    // Pending sends and unsaved editors belong to the session that opened
    // them, even if the user switches sessions before a response arrives.
    this.reviews = new Map();
    this.wide = globalThis.matchMedia?.('(min-width: 1140px), (min-width: 700px) and (max-width: 960px)');
    this.wide?.addEventListener('change', () => this.actions.rerender());
    this.split = false;
    try { this.split = localStorage.getItem(LAYOUT) === 'split'; } catch { /* use unified */ }
    /** @type {{sig: string, preview: any, error: string, checking: boolean}|null} */
    this.worktree = null;
    this.landing = false;
    /** Whether More is open, once the user chose. @type {boolean|null} */
    this.showMore = null;
    this.finish = actions.finish && new FinishPanel({ ...actions.finish, rerender: () => this.actions.rerender() });
  }

  // Chat decisions and Review share one in-memory copy, including when
  // storage is full and a session switch would otherwise lose the decision.
  #review(sessionId) {
    if (!this.reviews.has(sessionId)) this.reviews.set(sessionId, {
      comments: loadComments(sessionId), drafts: new Set(), positions: new Map(), busy: false, error: '',
    });
    return this.reviews.get(sessionId);
  }

  requests(sessionId, isolated = false, session) {
    if (sessionId == null) return;
    const review = this.#review(sessionId);
    // Consume each page once. Keep local decisions and in-flight drafts.
    if (session?.id === sessionId && session.receipts?.length) {
      const known = new Set(review.comments.map(c => c.id));
      review.comments = review.comments.concat(session.receipts.splice(0).filter(c => !known.has(c.id) && known.add(c.id)));
    }
    const { comments } = review;
    if (this.index?.comments !== comments || this.index.isolated !== isolated) {
      const requests = reviewRequests(comments, (comment, accept) => {
        // A chat card can outlive its session or a newer send.
        if (this.index?.requests !== requests || comment.state !== 'sent' || (accept && isolated)) return;
        this.#toggleResolved(sessionId, comment, accept);
      }, isolated);
      this.index = { comments, requests, isolated };
    }
    return this.index.requests;
  }

  open(sessionId, path = null, target = null, run = null) {
    this.root.querySelector('.review-batch')?.close();
    if (this.sessionId !== sessionId) {
      this.showResolved = false;
      this.sessionId = sessionId;
      this.current = this.#review(sessionId);
      this.worktree = null;
    }
    this.path = path;
    this.filter = '';
    this.matches = [];
    this.#position = null;
    this.explicitPath = !!path;
    this.focusTarget = target ?? 'heading';
    this.#selectedRun = run;
    this.rangeDraft = null;
    this.existingDraft = null;
    if (target?.startsWith('reply:')) {
      const comment = this.current.comments.find(c => c.id === target.slice(6) && c.path === path && c.state === 'sent');
      this.focusTarget = 'heading';
      if (comment && !comment.resolved) this.#startReply(comment);
    }
    this.selectedId = null;
    this.lastRequest = null;
    this.pane = 'diff';
    this.#toFinish = false;
    this.showMore = null;
    this.comparisons = new WeakMap();
    this.key = '';
    // Fetch again on open: the checkout may have moved since the last look.
    if (this.worktree) this.worktree.sig = '';
    this.finish?.refresh(sessionId);
  }

  /** Moves to the commit form once its files are listed. */
  showFinish() {
    this.pane = 'side';
    this.#toFinish = true;
  }

  /**
   * Re-renders only when the change set or the review state changed. A
   * session with unlanded worktree work reviews the worktree's whole change
   * against its baseline, with the landing buttons.
   * @param {any} session @param {string} title @param {any} [summary] its list entry
   * @param {{locked?: boolean}} [options] awaiting an uncertain rewind result
   */
  render(session, title, summary = null, { locked = false } = {}) {
    this.locked = locked;
    const edits = collectChanges(session.items);
    const inWorktree = !!summary?.worktree;
    if (inWorktree) this.#syncWorktree(summary, edits);
    else this.worktree = null;
    const files = inWorktree ? previewChanges(this.worktree?.preview) : edits;
    const omitted = inWorktree ? this.worktree?.preview?.omitted ?? [] 
      // An unloaded earlier message may still hold the diff.
      : session.offset ? [] : changedWithoutDiff(session.items, edits);
    const { positions } = this.current;
    // Both the check mark and the scroll offset belong to a specific diff.
    // An empty preview while fetching the worktree isn't a revision.
    if (!inWorktree || this.worktree?.preview) {
      for (const [path, position] of positions) {
        const file = files.get(path);
        // A shorter snapshot may temporarily omit a file. Count it again
        // only after loading the same revision from the older page.
        if (!file && !inWorktree && session.offset) continue;
        if (file && sameRevision(position.edits, file)) position.edits = file.edits;
        else positions.delete(path);
      }
    }
    const previous = this.exchanges;
    this.exchanges = reviewExchanges(session.items, this.requests(session.id, inWorktree));
    // Live activity must belong to the run acknowledged for this batch.
    // A later chat turn or a different agent cannot make it look active.
    this.running = session.state === 'running';
    this.activeRun = this.running ? session.runId : null;
    this.prompt = this.activeRun && !session.stopping ? session.pending?.[0] : null;
    this.progress = session.stopping ? 'stopping' : this.prompt ? 'waiting' : 'working';
    // Keep a selected completion through paging, never across replacement
    // snapshots where the same row number can identify a different run.
    if (this.#selectedRun && !session.items.includes(this.#selectedRun)) this.#selectedRun = null;
    if (this.#selectedRun && !this.path) {
      // Wait for earlier messages rather than opening another run's diff.
      const changed = new Set((this.#selectedRun.report.changed_files ?? []).map(file => file.path));
      if (inWorktree) this.path = [...files.keys()].find(path => changed.has(path));
      else {
        // Start with the run's first file in the list, at its newest edit.
        const newest = new Map();
        for (const tool of reportTools(this.#selectedRun.report, session.items)) {
          editFiles(recordedDiff(tool)).forEach(({path}, index) => {
            if (changed.has(path) && !newest.has(path)) newest.set(path, tool.key + ':' + index);
          });
        }
        const path = [...files.keys()].find(path => newest.has(path)) ?? newest.keys().next().value;
        if (path) {
          this.path = path;
          if (this.focusTarget !== 'run') this.focusTarget = 'edit:' + newest.get(path);
        }
      }
      this.explicitPath = !!this.path;
    } else this.path = selectReviewPath(files, this.path ?? this.current.path, this.explicitPath);
    const runs = session.items.filter(item => item.kind === 'completion' && item.report).reverse();
    const result = this.#selectedRun ?? runs[0];
    const evidence = result && historicalChecks(session.items, result);
    const note = evidence?.note;
    // Keep expanded paths and checks when files or comments change. Paging
    // bumps the completion version if a check can gain a link to its output.
    if (result !== this.#report?.result || result?.version !== this.#report?.version || note !== this.#report?.note) {
      this.#report = result && {
        result, note, version: result.version,
        node: renderCompletion(result, evidence, true),
      };
      this.key = '';
    }
    this.idle = !!summary && !summary.working && !(summary.pending_interactions > 0) && !this.running;
    this.finishing = !!this.finish && !!summary;
    this.combined = summary?.worktree?.combined ? summary.worktree : null;
    if (this.#toFinish && this.finishing && !this.finish.loading(session.id)) {
      this.#toFinish = false;
      this.focusTarget = 'finish:';
    }
    if (this.finishing) this.finish.sync(session.id, JSON.stringify([this.idle, summary.worktree?.id, [...edits.values()].map(f => f.edits.length)]));
    const key = JSON.stringify([
      title, runs.length, this.combined, this.split, this.wide?.matches, session.offset, session.paging,
      [...files.values()].map((f) => [f.path, f.edits.map((e) => e.key), f.added, f.removed]),
      omitted.map((f) => f.path),
      this.current.comments,
      [...this.exchanges].map(([id, e]) => [id, e.key, e.reply, e.edits?.map(edit => edit.key), e.verification, e.outcome, e.resultKey, e.newer]),
      this.running, this.activeRun, this.progress, this.prompt?.kind, this.prompt?.request_id,
      this.path,
      this.current.error,
      this.current.busy,
      this.locked,
      inWorktree && [this.worktree.checking, this.worktree.preview?.merge, this.worktree.error, this.idle, this.landing],
      this.finishing && [this.idle, ...this.finish.key(session.id)],
    ]);
    // A snapshot can reuse keys and line counts with new line objects.
    const selected = files.get(this.path);
    // Keep an open comparison through a failed worktree check and retry.
    const position = (selected || inWorktree) && positions.get(this.path);
    if (position === this.#position && key === this.key && ![...this.exchanges].some(([id, exchange]) =>
      exchange.edits?.some((edit, i) => previous?.get(id)?.edits?.[i]?.file !== edit.file))) return;
    this.key = key;
    const active = this.root.contains(document.activeElement) ? document.activeElement : null;
    const reveal = this.focusTarget;
    if (reveal) {
      this.selectedId = reveal.startsWith('comment:') ? reveal.slice('comment:'.length) : null;
      if (this.current.comments.some(c => c.id === this.selectedId && c.state === 'sent')) this.lastRequest = this.selectedId;
    }
    const revisions = selected?.edits;
    const jump = reveal === 'latest' || (reveal?.startsWith('edit:') &&
      (inWorktree || (revisions?.length === 1 && reveal === 'edit:' + revisions[0].key)));
    const focusKey = reveal ?? active?.dataset.reviewFocus;
    const scroll = [...this.root.children].map(node => node.scrollTop);
    this.#rememberPosition();
    // Keep comparisons open across merge checks, even if a toggle event
    // hasn't fired yet. Drop the old file's controls when navigating.
    if (position !== this.#position) this.comparisons = new WeakMap();
    this.#position = position;
    if (selected) {
      this.current.path = this.path;
      this.#position ??= { edits: selected.edits, top: 0 };
      positions.set(this.path, this.#position);
    }
    const selection = active instanceof HTMLTextAreaElement || active?.dataset.reviewFocus === 'filter'
      ? selectionOf(active) : null;
    this.focusTarget = null;
    const panels = [
      this.#header(title, inWorktree),
      this.#fileList(files, inWorktree, omitted, session),
      this.#diffPane(files, inWorktree, session.offset, omitted),
      this.#side(inWorktree ? landingState(this.worktree, { idle: this.idle, busy: this.landing }) : null, runs, session.offset),
    ];
    // Keep an open dialog mounted through layout changes and live updates.
    const batch = this.root.querySelector('.review-batch');
    if (batch?.open) {
      panels.forEach((panel, i) => this.root.children[i].replaceWith(panel));
      batch.dispatchEvent(new Event('change'));
    } else this.root.replaceChildren(...panels);
    this.#showPane(this.pane);
    [...this.root.children].forEach((node, i) => {
      node.scrollTop = scroll[i] ?? 0;
    });
    this.diffBody.scrollTop = this.#position?.top ?? 0;
    const targets = [...this.root.querySelectorAll('[data-review-focus]')];
    if (reveal && this.path) targets.find(node => node.dataset.reviewFocus === 'file:' + this.path)
      ?.scrollIntoView({ block: 'nearest' });
    if (jump) return this.#jumpToEdit(this.editLabels.at(-1));
    // Finish may have no message field. On entry or after a button disappears,
    // find its first available control, including the saved commit action.
    const target = targets.find(node => node.dataset.reviewFocus === focusKey && node.getClientRects().length)
      ?? (focusKey?.startsWith('finish:') ? targets.find(node =>
        node.dataset.reviewFocus.startsWith('finish:') && !node.disabled && node.getClientRects().length) : null)
      ?? (reveal ? targets.find(node => node.dataset.reviewFocus === 'heading') : null);
    target?.focus({ preventScroll: true });
    if (!reveal && selection) target?.setSelectionRange?.(...selection);
    if (reveal && target) target.scrollIntoView({ block: /^(edit|comment):/.test(reveal) ? 'start'
      : reveal.startsWith('composer:') ? 'center' : 'nearest' });
    else if (selection && target instanceof HTMLTextAreaElement) target.scrollIntoView({ block: 'nearest' });
    if (reveal && this.selectedId) this.root.querySelector?.('.comment-row[aria-current="true"]')?.scrollIntoView({ block: 'nearest' });
  }

  /**
   * Fetches the preview again when the worktree, the agent's state or its
   * edits changed since the last fetch; the old preview stays on screen.
   */
  #syncWorktree(summary, edits) {
    const sig = JSON.stringify([summary.id, summary.worktree?.id, summary.worktree?.state, !!summary.working, [...edits.values()].map((f) => f.edits.length)]);
    if (this.worktree?.sig !== sig) this.#checkMerge(sig);
  }

  #conflict(path) {
    return this.worktree?.preview?.merge?.conflicts?.includes(path);
  }

  // The checkout can move independently of the session. Recheck at the
  // point of acceptance, and discard results from a replaced preview.
  async #checkMerge(sig, comment) {
    const request = { sig, preview: this.worktree?.preview ?? null, error: '', checking: true };
    this.worktree = request;
    this.finish?.refresh(this.sessionId);
    try {
      request.preview = await this.actions.preview(this.sessionId);
    } catch (e) {
      request.preview = null;
      request.error = e.code ?? e.message;
    }
    if (this.worktree !== request) return;
    request.checking = false;
    this.key = '';
    if (comment && !comment.resolved && !this.#blocked(comment.path) &&
        this.exchanges.get(comment.id)?.newer === false) return this.#decide(comment, true);
    this.actions.rerender();
  }

  #blocked(path) {
    const merge = this.worktree?.preview?.merge;
    return this.worktree && (this.worktree.checking || this.landing || !this.idle ||
      !merge || !Object.hasOwn(MERGE_STATUS, merge.status) ||
      (['conflicts', 'open'].includes(merge.status) && (!merge.conflicts?.length || this.#conflict(path))));
  }

  async #resolve() {
    const id = this.sessionId;
    if (this.locked || this.landing || id == null) return;
    this.landing = true;
    this.#refresh();
    const { load, settle } = this.actions.conflicts;
    const closed = () => {
      this.landing = false;
      if (this.worktree) this.worktree.sig = '';
      this.#refresh('conflicts');
    };
    try {
      const set = await load(id);
      if (this.sessionId !== id || this.root.hidden) return closed();
      // The merge check is older than this look at both sides.
      if (!set.conflicts.length) return closed();
      openConflicts(set, { load: () => load(id), settle: request => settle(id, request), closed });
    } catch (e) {
      this.actions.flashHint?.(`Could not read the conflicts: ${e.detail ?? e.code ?? e.message}`);
      closed();
    }
  }

  /** @param {'merge'|'keep'|'discard'} action */
  async #land(action) {
    if (this.locked || this.landing || this.sessionId == null) return;
    this.landing = true;
    this.#refresh();
    try {
      await this.actions.land(this.sessionId, action);
    } finally {
      this.landing = false;
      if (this.worktree) this.worktree.sig = '';
      this.#refresh();
    }
  }

  #refresh(focus = this.focusTarget) {
    this.focusTarget = focus;
    this.key = '';
    this.actions.rerender();
  }

  #protect(key, dirty) {
    if (dirty) this.#unsaved.add(key);
    else this.#unsaved.delete(key);
    this.#guard(this.#unsaved.size);
  }

  #persist(id = this.sessionId) {
    const review = this.#review(id);
    try {
      localStorage.setItem(storageKey(id), JSON.stringify(review.comments));
      this.#protect(review, false);
    } catch {
      this.#protect(review, true);
      this.actions.flashHint?.(`Session ${id} · ${UNSAVED}`);
    }
    this.key = '';
  }

  #toggleResolved(sessionId, comment, accept = false) {
    comment.resolved = !comment.resolved;
    comment.accepted = comment.resolved && accept;
    this.#persist(sessionId);
    this.actions.rerender();
  }

  openComments() {
    return this.#savedComments().filter(c => c.state === 'draft' && c.intent !== 'note');
  }

  #rememberPosition() {
    if (this.#position && this.diffBody.clientHeight) this.#position.top = this.diffBody.scrollTop;
  }

  #showPane(name) {
    const switching = this.pane !== name;
    if (switching && this.pane === 'diff') this.#rememberPosition();
    this.pane = name;
    this.root.dataset.pane = name;
    if (switching && name === 'diff') this.diffBody.scrollTop = this.#position?.top ?? 0;
    for (const button of this.root.querySelectorAll('[data-pane-name]')) {
      button.setAttribute('aria-pressed', String(button.dataset.paneName === name));
    }
  }

  #historyButtons() {
    const group = el('div', 'review-history');
    for (const [action, label] of [['fork', 'Fork…'], ['rewind', 'Rewind…']]) {
      if (!this.actions[action]) continue;
      const button = actionButton(label, () => this.actions[action]());
      button.setAttribute('aria-haspopup', 'dialog');
      button.dataset.reviewFocus = action;
      group.append(button);
    }
    return group;
  }

  #commentState(comment) {
    if (this.current.drafts.has(comment)) return 'unsaved';
    if (comment.state !== 'sent') return comment.state;
    if (comment.resolved) return 'resolved';
    const exchange = this.exchanges.get(comment.id);
    if (exchange?.outcome) return 'incomplete';
    if (exchange?.verification) return exchange.reply || exchange.edits ? 'replied' : 'empty';
    return this.activeRun && this.activeRun === comment.runId ? this.progress : 'sent';
  }

  #stateLabel(comment, state) {
    if (state === 'resolved' && comment.accepted) return 'accepted';
    if (state === 'incomplete') return this.exchanges.get(comment.id).outcome;
    if (state === 'working') return comment.intent === 'fix' ? 'fixing…' : 'answering…';
    return STATE_LABEL[state] ?? state;
  }

  showComment(comment) {
    this.filter = '';
    this.selectFile(comment.path, this.current.drafts.has(comment)
      ? 'composer:' + comment.slot : 'comment:' + comment.id);
  }

  selectFile(path, focus = 'diff-body') {
    this.path = path;
    this.rangeDraft = null;
    this.explicitPath = true;
    this.pane = 'diff';
    this.#refresh(focus);
  }

  stepFile(direction) {
    const paths = this.matches;
    const count = paths.length;
    const index = paths.indexOf(this.path);
    if (!count || (count === 1 && index === 0)) return false;
    const start = index < 0 && direction < 0 ? 0 : index;
    this.selectFile(paths[(start + direction + count) % count]);
    return true;
  }

  stepRequest(direction) {
    // Keep the cursor in creation order even if the last request was just
    // resolved. Private notes and unsent drafts are separate work.
    const all = this.current.comments;
    const start = all.findIndex(c => c.id === this.lastRequest);
    let i = start < 0 && direction < 0 ? 0 : start;
    for (let n = 0; n < all.length; n++) {
      i = (i + direction + all.length) % all.length;
      if (all[i].state === 'sent' && !all[i].resolved) {
        this.showComment(all[i]);
        return true;
      }
    }
    return false;
  }

  #navigation(requests = null) {
    const nav = el('nav', 'request-nav');
    nav.setAttribute('aria-label', requests ? 'Unresolved review requests' : 'Changed files with previews');
    const button = (text, label, key, step) => navButton(text, label + (requests ? ' unresolved request' : ' file'),
      key, () => requests ? this.stepRequest(step) : this.stepFile(step));
    if (requests) {
      const index = requests.findIndex(c => c.id === this.selectedId);
      const count = requests.length + ' unresolved';
      if (requests.length === 1) nav.append(navButton(count, '1 unresolved request', 'n', () => this.stepRequest(1)));
      else nav.append(button('‹', 'Previous', 'p', -1),
        el('span', '', index < 0 ? count : `${index + 1} of ${count}`),
        button('›', 'Next', 'n', 1));
    } else {
      const prev = button('‹', 'Previous', 'K', -1);
      const next = button('›', 'Next', 'J', 1);
      const label = el('span');
      this.updateFileNav = () => {
        const paths = this.matches;
        const i = paths.indexOf(this.path);
        label.textContent = i < 0 ? paths.length + (paths.length === 1 ? ' match' : ' matches') : `${i + 1} of ${paths.length}`;
        prev.disabled = next.disabled = paths.length === 0 || (paths.length === 1 && i === 0);
      };
      this.updateFileNav();
      nav.append(prev, label, next);
    }
    return nav;
  }

  #header(title, inWorktree) {
    const head = el('header', 'review-head');
    const back = textButton('← Back', () => this.actions.close());
    back.title = title;
    const comments = this.entries();
    const counts = {};
    for (const comment of comments) {
      const state = comment.accepted && comment.resolved ? 'accepted' : this.#commentState(comment);
      counts[state] = (counts[state] ?? 0) + 1;
    }
    const summary = comments.length ? [plural(comments.length, 'comment')] : [];
    const labels = {
      working: 'in progress', empty: 'without a reply',
      replied: counts.replied === 1 ? 'with a reply' : 'with replies',
    };
    for (const [state, count] of Object.entries(counts)) {
      const plural = count > 1 && (state === 'draft' || state === 'note');
      summary.push(count + ' ' + (labels[state] ?? state) + (plural ? 's' : ''));
    }
    const heading = el('h1', '', 'Review');
    heading.tabIndex = -1;
    heading.dataset.reviewFocus = 'heading';
    back.dataset.reviewFocus = 'back';
    head.append(back, heading, el('span', 'meta', summary.join(' · ')), el('span', 'spacer'));
    if (this.current.deleted) {
      const undo = textButton('Undo delete', () => {
        const { comment, index } = this.current.deleted;
        this.current.deleted = null;
        this.current.comments = this.current.comments.slice();
        this.current.comments.splice(index, 0, comment);
        this.#persist();
        this.showComment(comment);
      });
      undo.dataset.reviewFocus = 'undo';
      head.append(undo);
    }
    if (this.prompt && this.actions.openWaiting && !this.locked) {
      const target = { run_id: this.activeRun, request_id: this.prompt.request_id };
      const id = this.sessionId;
      const label = this.prompt.kind === 'question' ? 'View question' : 'View approval';
      const button = textButton(label, () => this.actions.openWaiting(id, target));
      button.className = 'button review-waiting';
      button.dataset.reviewFocus = 'waiting';
      head.append(button);
    }
    const requests = this.current.comments.filter(c => c.state === 'sent' && !c.resolved);
    if (requests.length) head.append(this.#navigation(requests));
    const unsaved = this.#unsaved.has(this.current);
    if (this.current.error || unsaved) {
      const error = liveRegion('alert', 'span', 'review-error', this.current.error);
      if (unsaved) error.append(' ' + UNSAVED + ' ', textButton('Retry save', () => {
        this.#persist();
        this.actions.rerender();
      }));
      head.append(error);
    }
    const pending = this.openComments();
    if (pending.length) {
      const review = actionButton(`Review & send (${pending.length})`, () => this.#sendDialog(pending), 'button primary');
      review.setAttribute('aria-haspopup', 'dialog');
      review.dataset.reviewFocus = 'batch';
      review.disabled = this.current.busy || this.locked;
      head.append(review);
    }
    const panels = el('div', 'review-panels');
    for (const [name, label] of [['files', 'Files'], ['diff', 'Diff'], ['side', this.finishing ? 'Comments & finish' : inWorktree ? 'Comments & merge' : 'Comments & report']]) {
      const button = textButton(label, () => this.#showPane(name));
      button.dataset.paneName = name;
      button.dataset.reviewFocus = name;
      panels.append(button);
    }
    head.append(panels);
    return head;
  }

  #sendDialog(pending) {
    const dialog = el('dialog', 'rewind-dialog review-batch');
    dialog.setAttribute('aria-label', 'Send review');
    const header = el('div', 'rewind-head');
    const close = () => dialog.close();
    header.append(el('h2', '', 'Send review'), textButton('Cancel', close));
    const body = el('div', 'rewind-body');
    const handoff = el('input');
    handoff.type = 'checkbox';
    const target = el('label', 'batch-target');
    target.append(handoff, 'Send to a new coding agent');
    const hint = liveRegion('status', 'div', 'meta');
    const footer = el('div', 'rewind-actions');
    const send = actionButton('', () => {
      const comments = selected();
      close();
      this.send(comments, handoff.checked);
    }, 'button primary');
    const checks = pending.map(c => {
      const row = el('label', 'batch-item');
      const check = el('input');
      check.type = 'checkbox';
      check.checked = true;
      const text = el('span');
      text.append(el('span', 'meta', INTENT_LABEL[c.intent] + ' · ' + reviewLocation(c)), c.text);
      row.append(check, text);
      body.append(row);
      return check;
    });
    const selected = () => pending.filter((_, i) => checks[i].checked);
    const update = () => {
      const comments = selected();
      const fix = comments.some(c => c.intent === 'fix');
      const waiting = !handoff.checked && this.running;
      hint.textContent = !comments.length ? 'Select at least one comment.'
        : handoff.checked ? 'Normal permissions. The new agent can edit other files.'
        : waiting ? 'Send when the agent is idle.'
        : fix ? 'Edits limited to files marked Fix.' : 'Read-only. No files will change.';
      send.textContent = (handoff.checked ? 'Start agent' : fix ? 'Send review' : 'Ask read-only') + ' (' + comments.length + ')';
      send.disabled = !comments.length || waiting || this.locked || this.current.busy;
    };
    if (pending.length > 1) {
      const shortcuts = el('div', 'thread-actions');
      const mixed = pending.some(c => c.intent !== pending[0].intent);
      const choose = (label, include) => textButton(label, () => {
        checks.forEach((check, i) => { check.checked = include(pending[i]); });
        update();
      });
      shortcuts.append(choose('Select all', () => true), choose('Clear', () => false));
      if (mixed) shortcuts.append(choose('Questions only', c => c.intent === 'ask'), choose('Fixes only', c => c.intent === 'fix'));
      body.prepend(shortcuts);
    }
    dialog.addEventListener('change', update);
    dialog.addEventListener('close', () => {
      dialog.remove();
      if (document.activeElement === document.body && !this.root.hidden) {
        this.root.querySelector('[data-review-focus="batch"]')?.focus();
      }
    });
    update();
    footer.append(target, hint, send);
    dialog.append(header, body, footer);
    this.root.append(dialog);
    dialog.showModal();
  }

  #fileList(files, inWorktree, omitted, session) {
    this.updateFileNav = null;
    this.matches = [...files.keys()];
    const nav = el('nav', 'review-files');
    nav.setAttribute('aria-label', 'Changed files');
    nav.append(el('h2', 'label', inWorktree ? 'Worktree changes' : 'Recorded edits'));
    if (inWorktree && !this.worktree?.preview && !this.worktree?.error) nav.append(el('p', 'meta', 'Loading worktree changes…'));
    else if (!files.size && !omitted.length) nav.append(el('p', 'meta', inWorktree ? 'No worktree changes.' : session.offset ? 'No changes in loaded messages.' : 'No diffs recorded.'));
    const viewed = path => this.current.positions.get(path)?.viewed;
    const nextPath = () => {
      const paths = this.matches;
      const start = paths.indexOf(this.path);
      return paths.slice(start + 1).concat(paths.slice(0, Math.max(start, 0))).find(path => !viewed(path));
    };
    const next = textButton('Next unviewed →', () => {
      const target = nextPath();
      if (target) this.selectFile(target);
    });
    next.disabled = !nextPath();
    if (files.size) {
      const totalViewed = this.matches.filter(viewed).length;
      const progress = el('div', 'meta review-progress', `${totalViewed} of ${files.size} viewed`);
      const bar = el('progress');
      bar.setAttribute('aria-label', 'Files viewed');
      bar.max = files.size;
      bar.value = totalViewed;
      progress.append(next, bar);
      nav.append(progress);
    }
    const earlier = session.offset ? earlierButton(session) : null;
    if (earlier) nav.append(earlier);
    // Keep keyboard focus here while loading and when the last page arrives.
    nav.tabIndex = -1;
    (earlier && !earlier.disabled ? earlier : nav).dataset.reviewFocus = 'earlier';
    const list = el('ul');
    const rows = [];
    const comments = this.entries();
    const append = (file, node, preview = true) => {
      const li = el('li');
      node.title = file.byCommand ? `${file.path} · changed by a command, no diff recorded`
        : file.added === null ? file.path + ' · Net unavailable'
        : `${file.path} · +${file.added} −${file.removed}` + (preview ? '' : ' · binary or too large');
      rows.push({ li, path: file.path, button: preview ? node : null });
      li.append(node);
      list.append(li);
    };
    for (const file of files.values()) {
      const { path, added, removed } = file;
      const button = actionButton(undefined, () => this.selectFile(path), 'review-file');
      button.dataset.reviewFocus = `file:${path}`;
      button.setAttribute('aria-current', String(path === this.path));
      const open = comments.filter((c) => c.path === path && !c.resolved).length;
      const conflict = this.#conflict(path) && MERGE_STATUS.conflicts[0];
      button.append(fileName(path, conflict));
      if (added) button.append(el('span', 'plus', '+' + added));
      if (removed) button.append(el('span', 'minus', '−' + removed));
      if (open) button.append(el('span', 'count', '● ' + open));
      const seen = viewed(path);
      if (seen) button.append(el('span', 'plus', '✓'));
      button.setAttribute('aria-description', [path, conflict, open && plural(open, 'open comment'),
        seen && 'viewed'].filter(Boolean).join(', '));
      append(file, button);
    }
    // Binary, too large, past the server's file cap, or changed by a command:
    // named, not shown.
    for (const file of omitted) {
      const row = el('div', 'review-file omitted');
      row.append(fileName(file.path, this.#conflict(file.path)), el('span', 'count', file.byCommand ? 'by command' : file.kind === 'deleted' ? 'deleted' : 'no preview'));
      append(file, row, false);
    }
    if (rows.length > 1) {
      const search = el('input', 'review-filter');
      search.type = 'search';
      search.placeholder = 'Filter files';
      search.setAttribute('aria-label', 'Filter changed files by path');
      search.dataset.reviewFocus = 'filter';
      search.value = this.filter;
      const empty = liveRegion('status', 'p', 'meta', 'No matching files.');
      // One filtered order for arrows, Enter, J/K and Next unviewed.
      // Omitted files are searchable but have no diff to open.
      let buttons;
      const filter = () => {
        this.filter = search.value;
        const query = this.filter.trim().toLowerCase();
        buttons = [search];
        this.matches = [];
        empty.hidden = false;
        for (const { li, path, button } of rows) {
          li.hidden = !path.toLowerCase().includes(query);
          if (li.hidden) continue;
          empty.hidden = true;
          if (button) {
            buttons.push(button);
            this.matches.push(path);
          }
        }
        this.updateFileNav?.();
        next.disabled = !nextPath();
      };
      search.addEventListener('input', filter);
      const navigate = e => {
        const key = navigationKey(e);
        const step = verticalStep(key);
        if (step) {
          e.preventDefault();
          return buttons.at(buttons.indexOf(e.target) + step)?.focus();
        }
        if (e.target !== search) return;
        if (key === 'Enter') {
          e.preventDefault();
          buttons[1]?.click();
        } else if (key === 'Escape') {
          e.preventDefault();
          search.value = '';
          filter();
        }
      };
      search.addEventListener('keydown', navigate);
      list.addEventListener('keydown', navigate);
      filter();
      nav.append(search, empty);
    }
    nav.append(list);
    return nav;
  }

  #jumpToEdit(label) {
    // A worktree preview and a single change have no separate edit labels.
    if (!label) this.diffBody.scrollTop = 0;
    const target = label ?? this.diffBody;
    target.focus({ preventScroll: true });
    target.scrollIntoView({ block: 'start' });
  }

  #editPicker(file) {
    const picker = el('select', 'edit-picker');
    picker.dataset.reviewFocus = 'edit-picker';
    picker.setAttribute('aria-label', 'Jump to edit in ' + file.path);
    picker.title = 'Jump to a recorded edit';
    const prompt = el('option', '', file.edits.length + ' edits');
    prompt.disabled = true;
    prompt.selected = true;
    picker.append(prompt);
    file.edits.forEach(({ diff }, i) => {
      const last = i === file.edits.length - 1;
      const choice = el('option', '', `Edit ${i + 1}${last ? ' (latest)' : ''} · +${diff.added_lines ?? 0} −${diff.removed_lines ?? 0}`);
      picker.append(choice);
    });
    picker.addEventListener('change', () => {
      const label = this.editLabels[picker.selectedIndex - 1];
      picker.selectedIndex = 0;
      if (label) this.#jumpToEdit(label);
    });
    return picker;
  }

  #diffPane(files, inWorktree, offset, omitted) {
    const column = el('div', 'review-diff');
    const pane = el('section', 'review-body');
    this.diffBody = pane;
    pane.addEventListener('scroll', () => this.#rememberPosition());
    this.editLabels = [];
    pane.dataset.reviewFocus = 'diff-body';
    pane.tabIndex = 0;
    pane.setAttribute('aria-label', this.path ?? 'Diff');
    const file = this.path ? files.get(this.path) : null;
    // A worktree preview can move beneath an open editor. Keep the original
    // snippet visible instead of attributing the comment to an unrelated line.
    const pending = new Set(this.entries().filter(entry => entry.path === this.path));
    const appendEntry = (node, entry, lines = []) => {
      node.append(this.current.drafts.has(entry) ? this.#composer(entry, lines) : this.#thread(entry));
      pending.delete(entry);
    };
    const finish = () => {
      for (const entry of pending) {
        pane.append(el('div', 'edit-label', 'Earlier diff · line ' + (entry.line ? locationOf(entry) : '—')), el('code', 'thread-body', entry.code));
        appendEntry(pane, entry);
      }
      column.append(pane);
      return column;
    };
    if (!file) {
      if (this.path) pane.append(el('div', 'review-file-head path', this.path));
      const loading = inWorktree && !this.worktree?.preview && !this.worktree?.error;
      pane.append(el('div', 'empty', loading ? 'Loading worktree changes…'
        : this.path ? 'No text diff for this file.'
        : !files.size && omitted.some(f => f.byCommand) ? 'A command changed these files and no diff was recorded. Use git diff to see them.'
        : offset && !inWorktree ? 'See Files for earlier messages.' : this.#selectedRun ? 'No diff for this run.' : 'Nothing to review yet.'));
      return finish();
    }
    const head = el('div', 'review-file-head');
    head.tabIndex = -1;
    head.dataset.reviewFocus = 'file-heading';
    const title = el('div', 'review-file-title');
    title.append(el('span', 'path', file.path), diffCounts(file.added, file.removed));
    if (file.edits.length > 1) title.append(this.#editPicker(file));
    head.append(title);
    const controls = el('div', 'review-file-controls');
    const position = this.#position;
    const mark = textButton('Viewed', () => {
      position.viewed = !position.viewed;
      this.#refresh();
    });
    mark.dataset.reviewFocus = 'viewed';
    mark.setAttribute('aria-label', 'Viewed');
    mark.setAttribute('aria-pressed', String(!!position.viewed));
    mark.title = 'New edits clear this mark.';
    controls.append(mark);
    if (files.size > 1) controls.append(this.#navigation());
    const split = this.wide?.matches && this.split;
    if (this.wide?.matches) {
      const layout = el('div', 'segmented');
      for (const name of ['Unified', 'Split']) {
        const button = textButton(name, () => {
          this.split = name === 'Split';
          try { localStorage.setItem(LAYOUT, name.toLowerCase()); } catch { /* page only */ }
          this.actions.rerender();
        });
        button.dataset.reviewFocus = name;
        button.setAttribute('aria-pressed', String(split === (name === 'Split')));
        layout.append(button);
      }
      controls.append(layout);
    }
    head.append(controls);
    column.append(head);
    file.edits.forEach((edit, editIndex) => {
      if (file.edits.length > 1) {
        const label = el('div', 'edit-label', `Edit ${editIndex + 1} of ${file.edits.length}`);
        label.tabIndex = -1;
        label.dataset.reviewFocus = 'edit:' + edit.key;
        this.editLabels.push(label);
        pane.append(label);
      }
      const block = el('div', 'review-hunks');
      const navigate = lineNavigation();
      if (!edit.diff.hunks?.length) block.append(el('div', 'more', edit.diff.status === 'deleted' ? 'File deleted' : 'No line changes'));
      (edit.diff.hunks ?? []).forEach((hunk, hunkIndex) => {
        if (hunkIndex > 0) block.append(el('div', 'hunk-gap', '⋯'));
        const lines = hunk.lines ?? [];
        const prefix = edit.anchor + ':' + hunkIndex + ':';
        const target = reviewTarget(lines);
        if (target >= 0) {
          const actions = reviewActions(lines[target], (label, intent) => {
            const button = textButton(label, () => {
              this.startComment(file.path, prefix + target, lines.slice(target), intent);
              this.actions.rerender();
            });
            button.dataset.reviewFocus = intent + ':' + prefix + target;
            return button;
          });
          block.append(actions);
        }
        const { selected, after } = anchorComments(lines, prefix, pending, this.current.drafts);
        const counterparts = new Map();
        for (const pair of diffRows(lines, true)) if (pair.length === 2) {
          counterparts.set(pair[0], lines[pair[1]].content);
          counterparts.set(pair[1], lines[pair[0]].content);
        }
        for (const indices of diffRows(lines, split)) {
          const pair = split ? el('div', 'diff-pair') : block;
          if (split) block.append(pair);
          for (const index of indices) {
            const line = lines[index];
            const row = this.#lineRow(file.path, prefix, lines, index, split, counterparts.get(index));
            navigate(row, index !== indices[0]);
            pair.append(row);
            if (selected.has(line)) row.dataset.marked = 'true';
            for (const { entry, range } of after.get(line) ?? []) appendEntry(block, entry, range);
          }
        }
      });
      if (edit.diff.truncated) block.append(el('div', 'more', 'Diff truncated by the server'));
      pane.append(block);
    });
    return finish();
  }

  // Hide originals while editing, including from the batch-send action.
  #savedComments() {
    const { comments, drafts } = this.current;
    const editing = new Set([...drafts].map(d => d.id));
    return comments.filter(c => !editing.has(c.id));
  }

  entries() {
    return [...this.#savedComments(), ...this.current.drafts];
  }

  #draftFor(comment) {
    return [...this.current.drafts].find(d => d.path === comment.path && d.anchor === comment.anchor &&
      d.line === comment.line && !!d.removed === !!comment.removed && d.code === comment.code);
  }

  // Focus and cancel each editor independently, even when two revisions
  // occupy the same position. The slot is local and never sent or persisted.
  #focusDraft(draft) {
    const drafts = this.current.drafts;
    if (!drafts.has(draft)) {
      const slots = new Set([...drafts].map(d => d.slot));
      draft.slot = draft.anchor;
      while (slots.has(draft.slot)) draft.slot += ':';
      drafts.add(draft);
    }
    this.rangeDraft = draft;
    this.focusTarget = 'composer:' + draft.slot;
    this.key = '';
  }

  startComment(path, anchor, lines, intent = 'fix') {
    const line = lines[0];
    const existing = [...this.current.drafts].find(d => d.anchor === anchor && d.path === path && matchingRange(d, lines));
    this.#focusDraft(existing ?? { anchor, path, line: line.new_line ?? line.old_line ?? null,
      removed: line.kind === 'removed', code: line.content, text: '', intent });
  }

  #lineRow(path, prefix, lines, index, split, other) {
    const anchor = prefix + index;
    const line = lines[index];
    const row = el('button', `diff-row ${line.kind === 'context' ? 'unchanged' : line.kind}`);
    row.dataset.reviewFocus = `line:${anchor}`;
    row.title = 'Comment · Shift-click to extend · ↑ ↓ move';
    const sign = line.kind === 'added' ? '+' : line.kind === 'removed' ? '−' : ' ';
    const codeNode = () => {
      const code = el('span', 'code');
      const span = other == null ? null : changedSpan(line.content, other);
      if (span) code.append(sign + ' ' + span[0], el('mark', 'edited-token', span[1]), span[2]);
      else code.textContent = sign + ' ' + line.content;
      return code;
    };
    for (const n of [line.old_line, line.new_line]) {
      if (split && n == null) continue;
      row.append(el('span', 'ln', n == null ? '' : String(n)));
      if (split) {
        const code = codeNode();
        if (row.childElementCount > 1) code.setAttribute('aria-hidden', 'true');
        row.append(code);
      }
    }
    if (!split) row.append(codeNode());
    row.addEventListener('click', event => {
      const draft = this.rangeDraft;
      if (event.shiftKey && this.current.drafts.has(draft)) {
        if (draft.path !== path || draft.replyTo || !draft.anchor.startsWith(prefix)) return;
        const start = Number(draft.anchor.slice(prefix.length));
        const range = matchingRange(draft, lines.slice(start))?.range;
        const end = range?.indexOf(line) ?? -1;
        if (end < 0) return;
        this.#setRange(draft, range, end);
        this.#focusDraft(draft);
      } else this.startComment(path, anchor, lines.slice(index));
      this.actions.rerender();
    });
    return row;
  }

  #exchangePanel(exchange, comment) {
    const panel = el('div', 'thread-reply');
    panel.append(el('div', 'meta', exchange.shared ? 'bonsai · shared reply' : 'bonsai'));
    if (exchange.reply) {
      const body = el('div', 'md');
      body.tabIndex = 0;
      body.append(renderMarkdown(exchange.reply));
      panel.append(body);
    }
    if (exchange.edits) {
      const last = exchange.edits.at(-1);
      const commentLine = this.actions.commentLine;
      const diff = renderEditPreview(last.file, last.itemKey, last.fileIndex, commentLine);
      diff.tabIndex = 0;
      diff.setAttribute('aria-label', 'Last edit in this reply');
      const location = reviewLocation(comment);
      const accept = !exchange.newer && acceptFix(location, exchange.edits, () => {
        if (!this.worktree) return this.#decide(comment, true);
        if (this.#blocked(comment.path)) return;
        this.explicitPath = true;
        this.focusTarget = 'comment:' + comment.id;
        this.#checkMerge(this.worktree.sig, comment);
        this.actions.rerender();
      });
      if (accept) accept.disabled = !!this.#blocked(comment.path);
      const comparison = compareEdits(location, comment.code, exchange.edits, commentLine, accept,
        this.comparisons.get(comment)?.open);
      this.comparisons.set(comment, comparison);
      panel.append(comparison, diff, verificationPanel(exchange.verification));
    }
    return panel;
  }

  #decide(comment, accept = false) {
    this.comparisons.delete(comment);
    this.focusTarget = 'comment:' + comment.id;
    this.#toggleResolved(this.sessionId, comment, accept);
  }

  #startReply(comment) {
    const { path, anchor, line, end, removed, code } = comment;
    const draft = this.#draftFor(comment);
    if (draft && draft.replyTo !== comment.id) this.existingDraft = draft;
    this.#focusDraft(draft ?? { path, anchor, line, end, removed, code,
      replyTo: comment.id, text: '', intent: 'ask' });
  }

  #thread(comment) {
    const state = this.#commentState(comment);
    const box = el('div', `thread ${state}`);
    box.tabIndex = -1;
    box.dataset.reviewFocus = `comment:${comment.id}`;
    if (this.selectedId === comment.id) box.dataset.selected = 'true';
    const head = el('div', 'thread-head');
    head.append(el('span', '', comment.replyTo ? 'You · Reply' : 'You'), el('span', 'chip', INTENT_LABEL[comment.intent].toLowerCase()), el('span', 'spacer'), el('span', `state ${state}`, this.#stateLabel(comment, state)));
    if (comment.end || comment.removed) head.append(el('span', '', locationOf(comment)));
    box.append(head, el('div', 'thread-body', comment.text));
    if (this.#conflict(comment.path) || this.worktree?.error) {
      const warning = liveRegion('status', 'div', 'review-error', this.worktree.error ? 'Could not check the merge' : MERGE_STATUS.conflicts[0]);
      box.append(warning, this.#recheck(comment));
    }
    const actions = el('div', 'thread-actions');
    if (comment.state === 'sent') {
      const exchange = this.exchanges.get(comment.id);
      if (state === 'replied') box.append(this.#exchangePanel(exchange, comment));
      if (state === 'replied' && comment.intent === 'fix' && !exchange.edits) {
        box.append(el('div', 'meta', 'No diff recorded for this file in the reply.'));
      }
      if (exchange?.newer) {
        actions.append(textButton('Edited again · View latest', () => this.#jumpToEdit(this.editLabels.at(-1))));
      }
      if (state === 'incomplete' && this.actions.chat) {
        actions.append(textButton('View run result', () => this.actions.chat(exchange.resultKey)));
      }
      if (exchange && this.actions.chat) {
        actions.append(textButton('View in chat', () => this.actions.chat(exchange.key, comment.id)));
      }
      if (!comment.resolved && !this.#draftFor(comment)) {
        actions.append(textButton('Reply', () => {
          this.#startReply(comment);
          this.actions.rerender();
        }));
      }
      const toggle = textButton(comment.resolved ? 'Reopen' : 'Resolve', () => this.#decide(comment));
      toggle.title = 'Local review status only. Files stay unchanged.';
      actions.append(toggle);
    }
    if (comment.state === 'draft' && comment.intent !== 'note') {
      const send = textButton(comment.intent === 'ask' ? 'Ask read-only' : 'Send now', () => this.send([comment]));
      send.disabled = this.current.busy || this.locked || this.running;
      actions.append(send);
    }
    if (comment.state !== 'sent' && !this.current.busy) {
      if (!this.#draftFor(comment)) {
        actions.append(textButton('Edit', () => {
          this.#focusDraft({ ...comment });
          this.actions.rerender();
        }));
      }
      actions.append(
        textButton('Delete', () => {
          this.focusTarget = 'undo';
          this.current.deleted = { comment, index: this.current.comments.indexOf(comment) };
          this.current.comments = this.current.comments.filter((c) => c.id !== comment.id);
          this.#persist();
          this.actions.rerender();
        }),
      );
    }
    if (actions.childElementCount) box.append(actions);
    return box;
  }

  #setRange(draft, lines, end) {
    draft.end = end ? draft.line + end : undefined;
    draft.code = lines.slice(0, end + 1).map(l => l.content).join('\n');
  }

  #composer(draft, lines) {
    const box = el('div', 'composer-box');
    const note = draft.intent === 'note';
    const label = el('div', 'meta', (draft.id ? 'Edit' : 'New') + (draft.removed ? ' comment · old line ' : ' comment · line ') + (draft.line ?? '—'));
    if (draft.replyTo) {
      label.textContent = 'Reply · line ' + locationOf(draft);
    } else if (lines.length > 1) {
      const end = el('select');
      end.setAttribute('aria-label', 'Last line');
      end.dataset.reviewFocus = 'end:' + draft.slot;
      lines.forEach((_, i) => end.append(el('option', '', String(draft.line + i))));
      end.value = String(draft.end ?? draft.line);
      end.addEventListener('change', () => {
        this.#setRange(draft, lines, end.selectedIndex);
        this.#refresh(end.dataset.reviewFocus);
      });
      label.append(' through ', end);
    }
    box.append(label);
    if (this.existingDraft === draft) {
      box.append(el('div', 'review-hint', 'Finish or cancel the existing draft on these lines before replying.'));
    }
    const text = /** @type {HTMLTextAreaElement} */ (el('textarea'));
    text.rows = 3;
    text.placeholder = { ask: 'Ask about this code…', fix: 'Describe the fix…', note: 'Add a note…' }[draft.intent];
    text.addEventListener('focus', () => { this.rangeDraft = draft; });
    text.setAttribute('aria-label', 'Comment');
    text.dataset.reviewFocus = `composer:${draft.slot}`;
    text.value = draft.text;
    // Keep selections on the unsaved draft only. Escape rebuilds the row
    // before blur fires, while clicking an intent blurs the field first.
    if (draft.selection) text.setSelectionRange(...draft.selection);
    const remember = () => { draft.selection = selectionOf(text); };
    text.addEventListener('blur', remember);
    const original = draft.id && this.current.comments.find(c => c.id === draft.id);
    const update = () => {
      draft.text = text.value;
      this.#protect(draft, original ? ['text', 'intent', 'end'].some(key => draft[key] !== original[key]) : draft.text.trim());
      const label = this.draftLabels?.get(draft);
      if (label) label.textContent = commentTitle(draft);
      add.disabled = !draft.text.trim();
      now.disabled = add.disabled || note || this.current.busy || this.locked || this.running;
    };
    text.addEventListener('input', update);
    const row = el('div', 'composer-row');
    const intents = el('div', 'segmented');
    intents.setAttribute('role', 'radiogroup');
    intents.setAttribute('aria-label', 'Intent');
    const intentKey = intent => `intent:${draft.slot}:${intent}`;
    for (const intent of INTENTS) {
      const option = actionButton(INTENT_LABEL[intent], () => {
        draft.intent = intent;
        this.#refresh(text.dataset.reviewFocus);
      }, '');
      option.dataset.reviewFocus = intentKey(intent);
      option.setAttribute('role', 'radio');
      option.setAttribute('aria-checked', String(draft.intent === intent));
      option.tabIndex = draft.intent === intent ? 0 : -1;
      option.addEventListener('keydown', e => {
        const step = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[e.key];
        if (!step || e.isComposing) return;
        e.preventDefault();
        draft.intent = INTENTS[(INTENTS.indexOf(intent) + step + INTENTS.length) % INTENTS.length];
        this.#refresh(intentKey(draft.intent));
      });
      intents.append(option);
    }
    const leave = () => this.#refresh(draft.replyTo ? 'comment:' + draft.replyTo : 'line:' + draft.anchor);
    const cancel = textButton('Cancel', () => {
      this.current.drafts.delete(draft);
      this.#protect(draft, false);
      leave();
    });
    const add = actionButton(note ? 'Save note' : draft.id ? 'Save changes' : 'Add to review',
      () => this.#addComment(draft, false), 'button primary');
    add.setAttribute('aria-keyshortcuts', 'Meta+Enter Control+Enter');
    add.title = '⌘ / Ctrl + Enter';
    const now = actionButton(draft.intent === 'ask' ? 'Ask read-only' : 'Send now',
      () => this.#addComment(draft, true));
    update();
    const top = el('div', 'composer-row');
    top.append(intents, el('span', 'meta', {
      fix: 'Edits limited to this file.', ask: 'Ask alone for a read-only reply.', note: 'Private · never sent to the agent.',
    }[draft.intent]));
    row.append(cancel, el('span', 'spacer'));
    if (!note) row.append(now);
    row.append(add);
    box.append(top, text, row);
    if (this.running && !note) box.append(el('div', 'meta fine', 'Send when the agent is idle.'));
    text.addEventListener('keydown', (e) => {
      if (e.isComposing) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        if (!this.#unsaved.has(draft)) return cancel.click();
        remember();
        leave();
      } else if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        add.click();
      }
    });
    return box;
  }

  #addComment(draft, sendNow) {
    if (!draft.text.trim()) return;
    /** @type {Comment} */
    const comment = {
      id: draft.id ?? crypto.randomUUID(),
      path: draft.path,
      anchor: draft.anchor,
      line: draft.line, end: draft.end, removed: draft.removed,
      replyTo: draft.replyTo,
      code: draft.code,
      text: draft.text.trim(),
      intent: draft.intent,
      state: draft.intent === 'note' ? 'note' : 'draft',
      at: Date.now(),
    };
    const review = this.current;
    if (draft.id) review.comments = review.comments.map(c => c.id === draft.id ? comment : c);
    else review.comments.push(comment);
    review.drafts.delete(draft);
    this.#protect(draft, false);
    this.focusTarget = `comment:${comment.id}`;
    this.#persist();
    if (sendNow && comment.state === 'draft') this.send([comment]);
    else this.actions.rerender();
  }

  /** @param {Comment[]} comments @param {boolean} [handoff] to a new agent */
  async send(comments, handoff = false) {
    const review = this.current;
    const open = new Set(this.openComments());
    if (!comments.length || this.locked || review.busy || (!handoff && this.running) || !comments.every(c => open.has(c))) return;
    review.busy = true;
    review.error = '';
    this.#refresh();
    // Mark them sent before a hand-off navigates away from this review.
    const sessionId = this.sessionId;
    const ids = new Set(comments.map((c) => c.id));
    const questions = !handoff && comments.every(c => c.intent === 'ask') ? comments.map(questionFor) : undefined;
    const sent = (receipt = undefined) => {
      const runId = typeof receipt?.run_id === 'string' ? receipt.run_id : undefined;
      review.comments = review.comments.map(c => ids.has(c.id)
        ? { ...c, state: 'sent', runId, readOnly: !!questions, scoped: !handoff && !questions, batch: handoff ? undefined : comments[0].id } : c);
      this.#persist(sessionId);
    };
    try {
      if (handoff) {
        if (await this.actions.handoff(comments, sessionId)) sent();
      } else {
        const receipt = await this.actions.send(sessionId, questions ? { questions } : {
          comments: comments.map(c => ({
            path: c.path, range: c.line ? locationOf(c) : '', intent: c.intent, code: c.code, text: c.text, source: source(c),
          })),
        });
        sent(receipt);
      }
    } catch (e) {
      review.error = e.code === 'message_conflict'
        ? questions ? 'Ask again when the agent is idle.'
          : 'Fixes need an idle coding session and files in its workspace.'
        : `Not sent: ${e.code ?? e.message}`;
    } finally {
      review.busy = false;
      this.#refresh();
    }
  }

  #recheck(comment) {
    const check = actionButton('Recheck merge', () => {
      if (comment) this.focusTarget = 'comment:' + comment.id;
      this.#checkMerge(this.worktree.sig);
      this.actions.rerender();
    });
    check.title = 'Refresh merge preview only';
    check.disabled = this.worktree.checking || this.landing;
    return check;
  }

  /** Worktree status and the ways to land it without a commit (SPEC §5.3, G13). */
  #landingPanel(state, combined) {
    const section = el('section', 'review-landing');
    section.append(el('h2', 'label', 'Worktree'));
    const status = liveRegion('status', 'p', `land-status ${state.status.tone}`, state.status.text);
    const refresh = this.#recheck();
    refresh.className = 'link-button merge-refresh';
    status.append(refresh);
    section.append(status);
    if (state.conflicts.length) {
      const list = el('ul', 'conflict-list');
      list.setAttribute('aria-label', 'Conflicting files');
      for (const path of state.conflicts) list.append(el('li', 'path', path));
      section.append(list);
    }
    if (combined) section.append(combined);
    const row = el('div', 'land-actions');
    for (const [action, label] of /** @type {const} */ ([['merge', 'Apply without commit'], ['keep', 'Keep branch'], ['discard', 'Discard']])) {
      const button = actionButton(label, () => this.#land(action), action === 'merge' && !this.finishing ? 'button primary' : 'button');
      button.disabled = this.locked || state[action].disabled;
      button.title = this.locked ? 'Changes unavailable in this session' : state[action].title;
      row.append(button);
    }
    section.append(row);
    return section;
  }

  #resolveButton(state, main) {
    const resolve = actionButton('Resolve conflicts…', () => this.#resolve(), `button resolve-conflicts${main ? ' primary' : ''}`);
    resolve.dataset.reviewFocus = 'conflicts';
    resolve.setAttribute('aria-haspopup', 'dialog');
    resolve.disabled = this.locked || state.disabled;
    resolve.title = state.title;
    return resolve;
  }

  #side(landing, runs, offset) {
    const aside = el('aside', 'review-side');
    // Combined checks belong to the worktree. Keep the saved turn's
    // verification, disclosures and output links with that turn instead.
    const idle = this.idle && !this.locked;
    const combined = this.combined && el('div', 'merge-verification');
    if (combined) combined.append(el('span', 'meta', 'Combined result'),
      verificationPanel({ ...verificationSummary(this.combined.checks), checks: [] }));
    const worktree = landing && this.#landingPanel(landing, !this.finishing && combined);
    if (this.finishing) aside.append(this.finish.render(this.sessionId, { idle, combined }));
    else if (worktree) aside.append(worktree);
    if (landing?.resolve && this.actions.conflicts) {
      // Your uncommitted edits can block applying the change, but not a commit.
      const main = !this.finishing || this.finish.stuck(this.sessionId);
      const resolve = this.#resolveButton(landing.resolve, main);
      if (main) aside.append(resolve);
      else worktree.insertBefore(resolve, worktree.querySelector('.land-actions'));
    }
    if (worktree && this.finishing) {
      const more = el('details', 'finish-more');
      more.open = this.showMore ?? this.finish.stuck(this.sessionId);
      const summary = el('summary', '', 'More');
      summary.addEventListener('click', () => { this.showMore = !more.open; });
      more.append(summary, worktree);
      aside.append(more);
    }
    const comments = el('section');
    comments.append(el('h2', 'label', 'Comments'));
    const entries = this.entries();
    if (!entries.length) comments.append(el('p', 'meta', 'Select a line to comment. Shift-click to extend.'));
    const list = el('ul', 'comment-list');
    const resolved = el('ul', 'comment-list');
    this.draftLabels = new Map();
    // Keep active work first. Resolved requests remain reachable for reopening.
    for (const comment of entries) {
      const editing = this.current.drafts.has(comment);
      const li = el('li');
      const button = actionButton(undefined, () => this.showComment(comment), 'comment-row');
      const where = `${comment.path.split('/').pop()}${comment.line ? ':' + locationOf(comment) : ''} · ${comment.intent}`;
      const text = el('span', 'comment-text');
      const title = el('span', '', commentTitle(comment));
      if (editing) this.draftLabels.set(comment, title);
      button.title = reviewLocation(comment);
      text.append(title, el('span', 'where', where));
      const state = this.#commentState(comment);
      button.append(el('span', `dot ${state}`), text, el('span', 'state', this.#stateLabel(comment, state)));
      if (this.selectedId && this.selectedId === comment.id) button.setAttribute('aria-current', 'true');
      li.append(button);
      (comment.resolved ? resolved : list).append(li);
    }
    comments.append(list);
    if (resolved.childElementCount) {
      const group = el('details', 'resolved-group');
      group.open = this.showResolved || entries.some(c => c.resolved && c.id === this.selectedId);
      group.addEventListener('toggle', () => { this.showResolved = group.open; });
      group.append(el('summary', '', 'Resolved (' + resolved.childElementCount + ')'), resolved);
      comments.append(group);
    }
    const section = el('section', 'merge-verification');
    section.append(el('h2', 'label', this.#selectedRun ? 'Selected run' : 'Last finished run'));
    if (this.#report) {
      const { result, node, note } = this.#report;
      if (runs.length > 1) {
        const select = selectField(runs.map(({ report }, i) => [i,
          'Run ' + (runs.length - i) + ' · ' + (report.verification?.status ?? report.status)
        ]), 'Finished runs', 'review-filter');
        select.dataset.reviewFocus = 'run';
        select.selectedIndex = runs.indexOf(result);
        select.addEventListener('change', () => {
          this.#selectedRun = select.selectedIndex ? runs[select.selectedIndex] : null;
          this.path = null;
          this.#refresh('run');
        });
        section.append(select);
      }
      if (note) section.append(el('div', 'meta', note));
      section.append(node);
      const checks = !combined && idle && this.actions.checks?.(result);
      if (checks) section.append(checks);
      if (this.actions.chat) section.append(textButton('View in chat', () => this.actions.chat(result.key)));
    } else section.append(el('p', 'meta', offset ? 'Open Files to load earlier runs.' : 'No finished runs.'));
    aside.append(comments, section, this.#historyButtons());
    return aside;
  }
}
