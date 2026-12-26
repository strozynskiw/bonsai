// Finish: turn a session's work into one commit, from Review: chosen files in
// the checkout, or a worktree's whole change.
// bonsai runs Git itself; nothing here sends a message to the model.
import { button as actionButton, el } from './dom.js';

/** @typedef {{path: string, added: number, removed: number, kind: 'added'|'modified'|'deleted', owned: boolean}} FinishFile */
/** @typedef {{source: 'checkout'|'worktree', builds_on: string[], revision: string, branch: string|null, files: FinishFile[], message: string, suggested_branch: string, blocked: string|null}} FinishPreview */
/** @typedef {{commit: string, branch: string, files: number}} Receipt */
/** @typedef {{number: number, url: string, title: string, state: string, draft: boolean, checks: {passed: number, failed: number, pending: number, cancelled: number, failures: string[]}}} PullRequest */
/** @typedef {{revision: string, branch: string, remote: string, url: string, repository: string, base: string, commits: string[], commit_count: number, pull_request: PullRequest|null, title: string, body: string, blocked: string|null}} Destination */
/**
 * What the user decided, kept while the list underneath refreshes. A file
 * they never touched follows its default: the agent's files in, theirs out.
 * @typedef {{choices: Map<string, boolean>, message: string|null, branch: string|null, onCurrent: boolean}} FinishDraft
 */

/** @returns {FinishDraft} */
export function newDraft() {
  return { choices: new Map(), message: null, branch: null, onCurrent: false };
}

/** @param {FinishPreview} preview @param {FinishDraft} draft */
export function chosenFiles(preview, draft) {
  // The worktree is removed afterwards, so nothing in it may be left out.
  const all = preview.source === 'worktree';
  return preview.files.filter(file => all || (draft.choices.get(file.path) ?? file.owned)).map(file => file.path);
}

export function draftText(preview, draft) {
  return draft.message ?? preview.message;
}

export function draftBranch(preview, draft) {
  return draft.branch ?? preview.suggested_branch;
}

/**
 * Why the commit button is off, or '' when it can be pressed.
 * @param {FinishPreview} preview @param {FinishDraft} draft
 * @param {{idle: boolean, busy: boolean}} state
 */
export function commitBlocked(preview, draft, { idle, busy }) {
  if (busy) return 'Committing…';
  if (!idle) return 'Wait for the agent to finish';
  if (preview.blocked) return preview.blocked;
  if (!chosenFiles(preview, draft).length) return 'Choose at least one file';
  if (!draftText(preview, draft).trim()) return 'Write a commit message';
  if (!draft.onCurrent && !draftBranch(preview, draft).trim()) return 'Name the new branch';
  if (draft.onCurrent && !preview.branch) return 'No branch is checked out';
  return '';
}

/** The request body for exactly what is on screen. */
export function commitRequest(preview, draft) {
  return {
    revision: preview.revision,
    files: chosenFiles(preview, draft),
    message: draftText(preview, draft).trim(),
    ...(draft.onCurrent ? {} : { branch: draftBranch(preview, draft).trim() }),
  };
}

export function receiptText({ commit, branch, files }) {
  return `Committed ${files} file${files === 1 ? '' : 's'} to ${branch} · ${commit.slice(0, 8)}`;
}

const REASONS = {
  session_busy: 'Wait for the agent to finish.',
  workspace_untrusted: 'To commit from here, open this project in the bonsai terminal app and trust it.',
  slot_busy: 'An agent is working in the checkout. Commit when it is idle.',
  changes_moved: 'The files or branch changed since you looked. Check the list, then commit again.',
  interrupted_acceptance: 'The last attempt was interrupted. Check the branch before trying again.',
};

/** A pull request in a few words. @param {PullRequest} pr */
export function pullRequestText({ number, state, draft, checks: { passed, failed, pending, cancelled } }) {
  const status = state !== 'open' ? state
    : failed ? `${failed} check${failed === 1 ? '' : 's'} failed`
    : pending ? 'checks running'
    : cancelled ? `${cancelled} check${cancelled === 1 ? '' : 's'} cancelled`
    : passed ? 'checks passed' : draft ? 'draft' : 'open';
  return `PR #${number} · ${status}`;
}

/** The request for exactly the destination on screen. @param {Destination} to */
export function publishRequest(to, title) {
  return { revision: to.revision, branch: to.branch, title: title.trim(), body: to.body };
}

/** Pull requests of the sessions looked at, read again while checks run. */
export class PullRequests {
  #known = new Map();

  /** @param {{load: (id: number) => Promise<{pull_request: PullRequest|null}>, rerender: () => void, watching: (id: number) => boolean, wait?: (run: () => void) => void}} actions */
  constructor(actions) {
    this.actions = actions;
  }

  /** @returns {PullRequest|null} */
  get(id) {
    return this.#known.get(id)?.pr ?? null;
  }

  /** Reads once per `sig`, such as each time a run ends. */
  sync(id, sig) {
    if (this.#known.get(id)?.sig !== sig) this.refresh(id, sig);
  }

  async refresh(id, sig = this.#known.get(id)?.sig) {
    const entry = { sig, pr: this.get(id) };
    this.#known.set(id, entry);
    // Offline, untrusted or without gh: keep what was known.
    try {
      entry.pr = (await this.actions.load(id)).pull_request;
    } catch { /* The push form gives the reason. */ }
    if (this.#known.get(id) !== entry) return;
    this.actions.rerender();
    if (entry.pr?.state === 'open' && entry.pr.checks.pending) {
      (this.actions.wait ?? (run => setTimeout(run, 60_000)))(() => {
        if (this.#known.get(id) !== entry) return;
        // Look again when the chat is next opened, not in the background.
        if (this.actions.watching(id)) this.refresh(id);
        else entry.sig = null;
      });
    }
  }
}

export function finishError(e) {
  return REASONS[e.code] ?? e.detail ?? e.code ?? e.message;
}

/** What a worktree's commit holds, and what it leaves out. */
function worktreeFiles({ files, builds_on: shared, blocked }) {
  const count = files.length === 1 ? 'the 1 file' : `all ${files.length} files`;
  const nodes = [el('p', 'meta', `Includes ${count} changed in the worktree.`)];
  if (shared.length && !blocked) {
    nodes.push(el('p', 'land-status warn', `You had uncommitted edits in ${shared.join(', ')} when the agent started. They stay out of this commit.`));
  }
  return nodes;
}

/** Owns the Finish section of the session on screen. */
export class FinishPanel {
  #sessions = new Map();

  /** @param {{load: (id: number) => Promise<FinishPreview>, commit: (id: number, request: object) => Promise<Receipt>, destination?: (id: number) => Promise<Destination>, publish?: (id: number, request: object) => Promise<{url: string, created: boolean}>, pullRequests?: PullRequests, rerender: () => void}} actions */
  constructor(actions) {
    this.actions = actions;
  }

  #entry(id) {
    if (!this.#sessions.has(id)) {
      this.#sessions.set(id, { draft: newDraft(), preview: null, error: '', receipt: null, sig: null, loading: null, busy: false, push: null });
    }
    return this.#sessions.get(id);
  }

  /** Reads the checkout again on the next render. */
  refresh(id) {
    this.#entry(id).sig = null;
  }

  /** True until the first list or error arrives. */
  loading(id) {
    const { preview, error } = this.#entry(id);
    return !preview && !error;
  }

  /** True when a commit is not possible for a reason the user must act on. */
  stuck(id) {
    const { preview, error } = this.#entry(id);
    return !!(error || preview?.blocked);
  }

  /** What a re-render depends on. */
  key(id) {
    const { preview, error, receipt, busy, push } = this.#entry(id);
    return [preview?.revision, preview?.blocked, error, receipt?.commit, busy,
      push && [push.to?.revision, push.error, push.busy, push.done], this.actions.pullRequests?.get(id)];
  }

  /**
   * Loads the list when the agent's state or edits changed since last time.
   * The previous list stays on screen meanwhile.
   */
  sync(id, sig) {
    const entry = this.#entry(id);
    if (entry.sig === sig || entry.busy) return;
    entry.sig = sig;
    this.#load(id, entry);
  }

  async #load(id, entry) {
    const request = entry.loading = {};
    let preview = null, error = '';
    try {
      preview = await this.actions.load(id);
    } catch (e) {
      error = finishError(e);
    }
    if (entry.loading !== request) return;
    entry.loading = null;
    entry.preview = preview;
    // Keep Git's reason for a refused commit until the next attempt.
    if (error || !entry.refused) entry.error = error;
    this.actions.rerender();
  }

  async #commit(id, entry, thenPush = false) {
    if (entry.busy || !entry.preview) return;
    entry.busy = true;
    entry.error = '';
    entry.refused = false;
    entry.receipt = null;
    this.actions.rerender();
    try {
      entry.receipt = await this.actions.commit(id, commitRequest(entry.preview, entry.draft));
      entry.draft = newDraft();
      entry.push = null;
    } catch (e) {
      entry.error = finishError(e);
      entry.refused = true;
    } finally {
      entry.busy = false;
      await this.#load(id, entry);
    }
    if (thenPush && entry.receipt) await this.#askToPush(id, entry);
  }

  /** Shows where the branch would go. Sends nothing. */
  async #askToPush(id, entry) {
    const push = entry.push = { to: null, title: '', error: '', busy: 'Checking where to push…', done: '' };
    this.actions.rerender();
    await this.#readDestination(id, push);
    this.actions.rerender();
  }

  async #readDestination(id, push) {
    try {
      push.to = await this.actions.destination(id);
      push.title ||= push.to.title;
    } catch (e) {
      push.to = null;
      push.error = finishError(e);
    }
    push.busy = '';
  }

  async #push(id, entry) {
    const push = entry.push;
    if (push.busy || !push.to) return;
    push.busy = 'Pushing…';
    push.error = '';
    this.actions.rerender();
    try {
      const { created } = await this.actions.publish(id, publishRequest(push.to, push.title));
      push.done = created ? 'Pushed and opened a draft pull request.' : 'Pushed to the pull request.';
      push.busy = '';
      this.actions.pullRequests?.refresh(id);
    } catch (e) {
      push.error = e.code === 'changes_moved' ? 'The branch or destination changed. Check it again.' : finishError(e);
      push.busy = '';
      if (e.code === 'changes_moved') {
        const { error } = push;
        await this.#readDestination(id, push);
        push.error ||= error;
      }
    }
    this.actions.rerender();
  }

  /** The destination, and the only button that sends anything. */
  #pushForm(id, entry) {
    const { push } = entry;
    const box = el('div', 'finish-push');
    if (push.error) {
      const why = el('p', 'review-error', push.error);
      why.setAttribute('role', 'alert');
      box.append(why);
    }
    if (push.done || !push.to) {
      const status = el('p', 'land-status' + (push.done ? ' ok' : ''), push.done || push.busy);
      status.setAttribute('role', 'status');
      box.append(status);
      return box;
    }
    const { to } = push;
    const facts = el('dl', 'finish-to');
    const fact = (name, value) => facts.append(el('dt', 'meta', name), el('dd', 'path', value));
    fact('Push', `${to.branch} to ${to.remote}`);
    fact('Address', to.url);
    if (to.pull_request) fact('Updates', `#${to.pull_request.number} ${to.pull_request.title}`);
    else {
      fact('Opens', `Draft pull request in ${to.repository}, into ${to.base}`);
      if (to.body) fact('Text', to.body);
    }
    fact('Commits', `${to.commit_count}: ${to.commits.join('; ')}`);
    box.append(facts);
    const yes = actionButton(push.busy || (to.pull_request ? 'Push' : 'Push and open draft PR'), () => this.#push(id, entry), 'button primary');
    yes.dataset.reviewFocus = 'finish:push';
    const update = () => {
      const why = to.blocked || (push.title.trim() ? '' : 'Write a title');
      yes.disabled = !!push.busy || !!why;
      hint.textContent = why || (push.busy ? '' : 'Nothing is sent until you press this.');
    };
    const hint = el('span', 'meta');
    if (!to.pull_request) {
      const field = el('label', 'finish-field');
      const title = el('input');
      title.type = 'text';
      title.value = push.title;
      title.disabled = !!push.busy;
      title.dataset.reviewFocus = 'finish:title';
      title.addEventListener('input', () => {
        push.title = title.value;
        update();
      });
      field.append(el('span', 'meta', 'Title'), title);
      box.append(field);
    }
    const cancel = actionButton('Not now', () => {
      entry.push = null;
      this.actions.rerender();
    });
    cancel.disabled = !!push.busy;
    const row = el('div', 'land-actions');
    row.append(yes, cancel, hint);
    box.append(row);
    update();
    return box;
  }

  /** The open pull request, or the way to one after a commit. */
  #pullRequest(id, entry, idle) {
    const pr = this.actions.pullRequests?.get(id);
    const nodes = [];
    if (pr) {
      const line = el('p', 'land-status' + (pr.checks.failed ? ' warn' : ''));
      const link = el('a', '', pullRequestText(pr));
      link.href = pr.url;
      link.target = '_blank';
      link.rel = 'noopener';
      line.append(link, actionButton('Refresh', () => this.actions.pullRequests.refresh(id), 'link-button'));
      nodes.push(line);
      if (pr.checks.failures.length) nodes.push(el('p', 'meta', `Failed: ${pr.checks.failures.join(', ')}`));
    }
    if (entry.push) nodes.push(this.#pushForm(id, entry));
    else if (this.actions.destination && (entry.receipt || pr?.state === 'open')) {
      const ask = actionButton(pr?.state === 'open' ? 'Push new commits…' : 'Open pull request…', () => this.#askToPush(id, entry));
      ask.disabled = !idle || entry.busy;
      ask.dataset.reviewFocus = 'finish:ask';
      nodes.push(ask);
    }
    return nodes;
  }

  /** The checkout's files, to pick from. */
  #files(preview, draft, busy, update) {
    const files = el('fieldset', 'finish-files');
    files.disabled = busy;
    files.append(el('legend', 'meta', 'Include'));
    for (const file of preview.files) {
      const row = el('label', 'finish-file');
      const check = el('input');
      check.type = 'checkbox';
      check.checked = draft.choices.get(file.path) ?? file.owned;
      check.dataset.reviewFocus = 'finish:file:' + file.path;
      check.addEventListener('change', () => {
        draft.choices.set(file.path, check.checked);
        update();
      });
      const name = el('span', 'path', file.path);
      name.title = file.path;
      const note = [file.kind === 'modified' ? '' : file.kind, file.owned ? '' : 'your edit'].filter(Boolean).join(' · ');
      row.append(check, name, el('span', 'count', note || `+${file.added} −${file.removed}`));
      files.append(row);
    }
    return files;
  }

  /**
   * @param {number} id @param {{idle: boolean}} state
   * @returns {HTMLElement}
   */
  render(id, { idle }) {
    const entry = this.#entry(id);
    const { preview, draft, error, receipt, busy } = entry;
    const section = el('section', 'review-landing review-finish');
    section.append(el('h2', 'label', 'Finish'));
    if (receipt) {
      const done = el('p', 'land-status ok', receiptText(receipt));
      done.setAttribute('role', 'status');
      section.append(done);
    }
    if (error) {
      const why = el('p', 'review-error', error);
      why.setAttribute('role', 'alert');
      section.append(why);
    }
    section.append(...this.#pullRequest(id, entry, idle));
    if (!preview) {
      if (!error) section.append(el('p', 'meta', 'Checking for uncommitted files…'));
      return section;
    }
    if (!preview.files.length) {
      if (!receipt && !entry.push) section.append(el('p', 'meta', 'Nothing to commit.'));
      return section;
    }

    const commit = actionButton('Commit', () => this.#commit(id, entry), 'button primary');
    commit.dataset.reviewFocus = 'finish:commit';
    const both = this.actions.destination && actionButton('Commit and open PR…', () => this.#commit(id, entry, true));
    if (both) both.dataset.reviewFocus = 'finish:both';
    const update = () => {
      const why = commitBlocked(preview, draft, { idle, busy });
      commit.disabled = !!why;
      commit.title = why;
      commit.textContent = busy ? 'Committing…' : 'Commit';
      if (both) both.disabled = !!why;
      hint.textContent = busy ? 'Commit hooks may take a while.' : why;
    };
    const hint = el('span', 'meta');

    const field = el('label', 'finish-field');
    const message = el('textarea');
    message.rows = 3;
    message.value = draftText(preview, draft);
    message.disabled = busy;
    message.dataset.reviewFocus = 'finish:message';
    message.addEventListener('input', () => {
      draft.message = message.value;
      update();
    });
    field.append(el('span', 'meta', 'Message'), message);
    section.append(field);

    if (preview.source === 'worktree') section.append(...worktreeFiles(preview));
    else section.append(this.#files(preview, draft, busy, update));

    const target = el('fieldset', 'finish-target');
    target.disabled = busy;
    target.append(el('legend', 'meta', 'Save to'));
    const branch = el('input');
    branch.type = 'text';
    branch.value = draftBranch(preview, draft);
    branch.spellcheck = false;
    branch.setAttribute('aria-label', 'New branch name');
    branch.dataset.reviewFocus = 'finish:branch';
    branch.addEventListener('input', () => {
      draft.branch = branch.value;
      update();
    });
    for (const [onCurrent, text] of /** @type {const} */ ([[false, 'New branch'], [true, 'Current branch']])) {
      if (onCurrent && !preview.branch) continue;
      const row = el('label', 'finish-file');
      const radio = el('input');
      radio.type = 'radio';
      radio.name = 'finish-target';
      radio.checked = draft.onCurrent === onCurrent;
      radio.dataset.reviewFocus = 'finish:target:' + onCurrent;
      radio.addEventListener('change', () => {
        draft.onCurrent = onCurrent;
        update();
      });
      row.append(radio, el('span', '', text));
      if (onCurrent) row.append(el('span', 'path', preview.branch ?? ''));
      target.append(row);
      if (!onCurrent) target.append(branch);
    }
    section.append(target);

    const row = el('div', 'land-actions');
    row.append(commit, ...(both ? [both] : []), hint);
    section.append(row);
    update();
    return section;
  }
}
