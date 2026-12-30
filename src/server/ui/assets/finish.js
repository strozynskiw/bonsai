// Finish: turn a session's work into one commit, from Review: chosen files in
// the checkout, or a worktree's whole change.
// bonsai runs Git itself; nothing here sends a message to the model.
import { TRUST_HINT, button as actionButton, el, liveRegion } from './dom.js';
import { plural } from './view.js';

/** @typedef {{path: string, added: number, removed: number, kind: 'added'|'modified'|'deleted', owned: boolean}} FinishFile */
/** @typedef {{message: string, suggested_branch: string}} Suggestion */
/** @typedef {{alternatives?: {files: Suggestion[], mixed: Suggestion}, source: 'checkout'|'worktree', builds_on: string[], revision: string, branch: string|null, files: FinishFile[], message: string, suggested_branch: string, check_summary?: string, replay_differs?: boolean, blocked: string|null, last_commit?: {branch: string, commit: string, tip: string|null}}} FinishPreview */
/** @typedef {{commit: string, branch: string, files: number}} Receipt */
/** @typedef {{number: number, url: string, title: string, state: string, draft: boolean, checks: {passed: number, failed: number, pending: number, cancelled: number, failures: string[]}}} PullRequest */
/** @typedef {{revision: string, commit: string, branch: string, remote: string, url: string, repository: string, base: string, commits: string[], commit_count: number, pull_request: PullRequest|null, title: string, body: string, blocked: string|null}} Destination */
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

// Use the original pair for the default selection. Other selections
// either share one subject or need a neutral draft.
function suggestion(preview, draft) {
  const options = preview.alternatives;
  if (!options || !draft.choices.size) return preview;
  let changed = false, picked;
  preview.files.forEach(({path, owned}, i) => {
    const include = draft.choices.get(path) ?? owned;
    if (include !== owned) changed = true;
    if (include) {
      const file = options.files[i];
      picked = picked && picked.message !== file.message ? options.mixed : file;
    }
  });
  return changed && picked || preview;
}

/**
 * Why the commit button is off, or '' when it can be pressed.
 * @param {FinishPreview} preview @param {ReturnType<typeof commitRequest>} request
 * @param {{idle: boolean, busy: boolean}} state
 */
export function commitBlocked(preview, { files, message, branch }, { idle, busy }) {
  if (busy) return 'Committing…';
  if (!idle) return REASONS.session_busy;
  if (preview.blocked) return preview.blocked;
  if (!files.length) return 'Choose a file';
  if (!message) return 'Write a commit message';
  if (branch === '') return 'Name the new branch';
  if (branch === undefined && !preview.branch) return 'No branch checked out';
  return '';
}

/** The request body for exactly what is on screen. */
export function commitRequest(preview, draft, pair = suggestion(preview, draft)) {
  return {
    revision: preview.revision,
    files: chosenFiles(preview, draft),
    message: (draft.message ?? pair.message).trim(),
    ...(draft.onCurrent ? {} : { branch: (draft.branch ?? pair.suggested_branch).trim() }),
  };
}

export function receiptText({ commit, branch, files }) {
  const action = files ? `Committed ${plural(files, 'file')} to` : 'Saved';
  return `${action} ${branch} · ${commit.slice(0, 8)}`;
}

const REASONS = {
  session_busy: 'Wait for the agent to finish.',
  workspace_untrusted: TRUST_HINT,
  slot_busy: 'Checkout busy. Try again later.',
  changes_moved: 'Files, branch or destination changed since preview. Review again.',
  interrupted_acceptance: 'Interrupted. Check the branch before retrying.',
};

/** A pull request in a few words. @param {PullRequest} pr */
export function pullRequestText({ number, state, draft, checks: { passed, failed, pending, cancelled } }) {
  const status = state !== 'open' ? state
    : failed ? `${plural(failed, 'check')} failed`
    : pending ? 'checks running'
    : cancelled ? `${plural(cancelled, 'check')} cancelled`
    : passed ? 'checks passed' : (draft ? 'draft' : 'open') + ' · no checks yet';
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

  async refresh(id, sig = this.#known.get(id)?.sig, retries = 3) {
    const previous = this.#known.get(id);
    const entry = { sig, pr: null };
    this.#known.set(id, entry);
    // An old success cannot verify the new commit when the forge is offline.
    try {
      entry.pr = (await this.actions.load(id)).pull_request;
    } catch {
      // Keep the manual refresh on the same session revision, without old checks.
      if (previous?.pr && previous.sig === sig) {
        entry.pr = { ...previous.pr, state: 'unavailable', checks: { failures: [] } };
      }
    }
    if (this.#known.get(id) !== entry) return;
    this.actions.rerender();
    if (entry.pr?.state === 'open') {
      // Allow time for the forge to catch up with the push and start CI.
      const {pending, failed, passed, cancelled} = entry.pr.checks;
      if (!pending && (failed || passed || cancelled || !retries)) return;
      (this.actions.wait ?? (run => setTimeout(run, 60_000)))(() => {
        if (this.#known.get(id) !== entry) return;
        // Look again when the chat is next opened, not in the background.
        if (this.actions.watching(id)) this.refresh(id, sig, pending ? retries : retries - 1);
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
  const count = (files.length === 1 ? '' : 'all ') + plural(files.length, 'file');
  const nodes = [el('p', 'meta', `Includes ${count} from the worktree.`)];
  if (shared.length && !blocked) {
    nodes.push(el('p', 'land-status warn', `Your uncommitted edits in ${shared.join(', ')} at launch stay out.`));
  }
  return nodes;
}

/** A checkout or cached PR alone cannot identify the session's commit. */
function matchesTip(saved, other) {
  return saved?.commit && saved.tip === saved.commit && saved.commit === other?.commit && saved.branch === other.branch;
}

function control(key, input, disabled) {
  input.dataset.reviewFocus = 'finish:' + key;
  input.disabled = !!disabled;
  return input;
}

function field(key, owner, value, busy, update) {
  const input = control(key, el(key === 'message' ? 'textarea' : 'input'), busy);
  if (key === 'message') input.rows = 3;
  else input.type = 'text';
  input.value = value;
  input.addEventListener('input', () => {
    owner[key] = input.value;
    update();
  });
  return input;
}

function labeled(label, input) {
  const box = el('label', 'finish-field');
  box.append(el('span', 'meta', label), input);
  return box;
}

/** Owns the Finish section of the session on screen. */
export class FinishPanel {
  #sessions = new Map();

  /** @param {{load: (id: number) => Promise<FinishPreview>, commit: (id: number, request: object) => Promise<Receipt>, destination?: (id: number) => Promise<Destination>, publish?: (id: number, request: object) => Promise<{url: string, created: boolean, linked: boolean}>, pullRequests?: PullRequests, rerender: () => void}} actions */
  constructor(actions) {
    this.actions = actions;
  }

  #entry(id) {
    let entry = this.#sessions.get(id);
    if (!entry) this.#sessions.set(id, entry = { draft: newDraft(), busy: false });
    return entry;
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
    const { preview, error, receipt, busy, push, loading } = this.#entry(id);
    return [preview?.revision, preview?.last_commit, preview?.blocked, preview?.check_summary, preview?.replay_differs, loading, error, receipt, busy,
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
    let preview, error;
    try {
      preview = await this.actions.load(id);
    } catch (e) {
      error = finishError(e);
    }
    if (entry.loading !== request) return;
    entry.loading = null;
    // Keep an in-flight publication's receipt even if the branch moves.
    const { push } = entry;
    if (push && !push.done && !(push.busy && push.to) && !matchesTip(preview?.last_commit, entry.preview?.last_commit)) entry.push = null;
    entry.preview = preview;
    // Keep Git's reason for a refused commit until the next attempt.
    entry.error = error || entry.refusal;
    this.actions.rerender();
  }

  async #commit(id, entry, thenPush = false) {
    if (entry.busy || !entry.preview) return;
    entry.busy = true;
    entry.error = entry.refusal = '';
    entry.receipt = null;
    this.actions.rerender();
    try {
      entry.receipt = await this.actions.commit(id, commitRequest(entry.preview, entry.draft));
      this.actions.pullRequests?.refresh(id, null);
      entry.draft = newDraft();
      entry.push = null;
    } catch (e) {
      entry.refusal = finishError(e);
    }
    entry.busy = false;
    await this.#load(id, entry);
    if (thenPush && matchesTip(entry.preview?.last_commit, entry.receipt)) return this.#askToPush(id, entry);
  }

  /** Shows where the branch would go. Sends nothing. */
  async #askToPush(id, entry, previous) {
    // Replacing or dismissing this object detaches any late destination reply.
    const push = entry.push = { busy: 'Checking destination…' };
    this.actions.rerender();
    try {
      const to = await this.actions.destination(id);
      if (matchesTip(entry.preview?.last_commit, to)) {
        push.to = to;
        push.title = previous?.title || to.title;
      }
      if (!push.to || previous) push.error = REASONS.changes_moved;
    } catch (e) {
      push.error = finishError(e);
    }
    push.busy = '';
    this.actions.rerender();
  }

  async #push(id, entry) {
    const push = entry.push;
    if (!push?.to || push.busy || push.done) return;
    push.busy = 'Pushing…';
    push.error = '';
    this.actions.rerender();
    try {
      const { created, linked, url } = await this.actions.publish(id, publishRequest(push.to, push.title));
      push.done = 'Pushed ' + push.to.commit.slice(0, 8) + (created ? '. Draft PR opened.' : '.');
      if (linked === false) push.done += ` Session link not saved. ${url}`;
      else this.actions.pullRequests?.refresh(id);
    } catch (e) {
      if (!matchesTip(entry.preview?.last_commit, push.to)) push.to = null;
      else if (e.code === 'changes_moved') return this.#askToPush(id, entry, push);
      push.error = finishError(e);
    }
    push.busy = '';
    this.actions.rerender();
  }

  /** The destination, and the only button that sends anything. */
  #pushForm(id, entry) {
    const push = entry.push;
    const { to, busy, done, error } = push;
    if (done) return liveRegion('status', 'p', 'land-status ok md', done);
    const box = el('div', 'finish-push');
    const cancel = control('cancel', actionButton('Not now', () => {
      entry.push = null;
      this.actions.rerender();
    }), to && busy);
    if (error) box.append(liveRegion('alert', 'p', 'review-error', error));
    if (!to) {
      if (busy) box.append(liveRegion('status', 'p', 'land-status', busy));
      box.append(cancel);
      return box;
    }
    const facts = el('dl', 'finish-to');
    const fact = (name, value) => facts.append(el('dt', 'meta', name), el('dd', 'path', value));
    fact('Push', `${to.branch} to ${to.remote}`);
    fact('Address', to.url);
    const pr = to.pull_request;
    if (pr) {
      fact('Updates', `${to.repository}#${pr.number} into ${to.base}`);
      fact('Title', pr.title);
    } else {
      fact('Opens', `Draft pull request in ${to.repository}, into ${to.base}`);
      if (to.body) fact('Text', to.body);
    }
    fact('Commits', `${to.commit_count}: ${to.commits.join('; ')}`);
    box.append(facts);
    const yes = control('push', actionButton(busy || (pr ? 'Push' : 'Push and open draft PR'), () => this.#push(id, entry), 'button primary'));
    const update = () => {
      const why = to.blocked || (push.title.trim() ? '' : 'Write a title');
      yes.disabled = !!(busy || why);
      hint.textContent = why || (busy ? '' : 'Review before pushing.');
    };
    const hint = el('span', 'meta');
    if (!pr) box.append(labeled('Title', field('title', push, push.title, busy, update)));
    const row = el('div', 'land-actions');
    row.append(yes, cancel, hint);
    box.append(row);
    update();
    return box;
  }

  /** The open pull request, or the way to one after a commit. */
  #pullRequest(id, entry, idle, section) {
    const saved = entry.preview?.last_commit;
    const pr = saved && this.actions.pullRequests?.get(id);
    if (pr) {
      const line = el('p', 'land-status' + (pr.checks.failed ? ' warn' : ''));
      const link = el('a', '', pullRequestText(pr));
      link.href = pr.url;
      link.target = '_blank';
      link.rel = 'noopener';
      line.append(link, actionButton('Refresh', () => this.actions.pullRequests.refresh(id), 'link-button'));
      section.append(line);
      if (pr.checks.failures.length) section.append(el('p', 'meta', `Failed: ${pr.checks.failures.join(', ')}`));
    }
    // Publishing the last saved commit only requires its own branch tip to match.
    const eligible = matchesTip(saved, saved);
    if (saved && !matchesTip(saved, entry.receipt)) {
      section.append(el('p', eligible ? 'land-status md' : 'review-error',
        receiptText(saved) + (eligible ? '' : saved.tip ? '. Branch changed.' : '. Branch unavailable.')));
    }
    const { push } = entry;
    if (push) {
      section.append(this.#pushForm(id, entry));
      if (!push.done || matchesTip(saved, push.to)) return;
    }
    if (eligible && this.actions.destination) {
      const label = pr?.state === 'open' ? 'Push new commits…' : 'Open pull request…';
      section.append(control('ask', actionButton(label, () => this.#askToPush(id, entry)), !idle || entry.busy));
    }
  }

  /** The checkout's files, to pick from. */
  #files(preview, draft, busy, update) {
    const files = el('fieldset', 'finish-files');
    files.disabled = busy;
    files.append(el('legend', 'meta', 'Include'));
    for (const file of preview.files) {
      const row = el('label', 'finish-file');
      const check = control('file:' + file.path, el('input'));
      check.type = 'checkbox';
      check.checked = draft.choices.get(file.path) ?? file.owned;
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
   * @param {number} id @param {{idle: boolean, combined?: HTMLElement|null}} state
   * @returns {HTMLElement}
   */
  render(id, { idle, combined }) {
    const entry = this.#entry(id);
    const { preview, draft, error, receipt, busy } = entry;
    const section = el('section', 'review-landing review-finish');
    section.append(el('h2', 'label', 'Finish'));
    if (combined) {
      section.append(combined);
      // A combined worktree has its own checks, independent of the parent.
      if (preview?.replay_differs) section.append(liveRegion('status', 'p', 'land-status warn', 'Commit unverified · Checks cover the worktree only.'));
    }
    if (receipt) section.append(liveRegion('status', 'p', 'land-status ok md', receiptText(receipt)));
    if (error) section.append(liveRegion('alert', 'p', 'review-error', error));
    this.#pullRequest(id, entry, idle, section);
    if (!preview?.files.length) {
      if (!(receipt || error || preview?.last_commit)) section.append(el('p', 'meta', preview ? 'Nothing to commit.' : 'Checking files…'));
      return section;
    }

    // The preview checks the entire checkout. A partial selection has no
    // separate result and an in-flight refresh can replace the verdict.
    const current = idle && !busy && !combined && !entry.loading && preview.check_summary &&
      liveRegion('status', 'p', 'land-status');
    const commit = control('commit', actionButton(busy ? 'Committing…' : 'Commit', () => this.#commit(id, entry), 'button primary'));
    const both = this.actions.destination && control('both', actionButton('Commit and open PR…', () => this.#commit(id, entry, true)));
    const update = () => {
      const pair = suggestion(preview, draft);
      if (draft.message === null) message.value = pair.message;
      if (draft.branch === null) branch.value = pair.suggested_branch;
      const request = commitRequest(preview, draft, pair);
      const why = commitBlocked(preview, request, { idle, busy });
      if (current) {
        current.textContent = !request.files.length ? ''
          : preview.source === 'worktree' ? preview.check_summary
          : request.files.length === preview.files.length ? 'Current files · ' + preview.check_summary
          : 'Selected files · checks unverified';
        current.hidden = !current.textContent;
      }
      commit.title = why;
      commit.disabled = !!why;
      if (both) both.disabled = !!why;
      hint.textContent = busy ? 'Commit hooks may take a while.' : why;
    };
    const hint = el('span', 'meta');

    const message = field('message', draft, draft.message ?? '', busy, update);
    section.append(labeled('Message', message));
    if (preview.source === 'worktree') section.append(...worktreeFiles(preview));
    else section.append(this.#files(preview, draft, busy, update));

    const target = el('fieldset', 'finish-target');
    target.disabled = busy;
    target.append(el('legend', 'meta', 'Save to'));
    const branch = field('branch', draft, draft.branch ?? '', busy, update);
    branch.spellcheck = false;
    branch.setAttribute('aria-label', 'New branch name');
    for (const [onCurrent, text] of /** @type {const} */ ([[false, 'New branch'], [true, 'Current branch']])) {
      if (onCurrent && !preview.branch) continue;
      const row = el('label', 'finish-file');
      const radio = control('target:' + onCurrent, el('input'));
      radio.type = 'radio';
      radio.name = 'finish-target';
      radio.checked = draft.onCurrent === onCurrent;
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
    if (current) section.append(current);

    const row = el('div', 'land-actions');
    row.append(commit, ...(both ? [both] : []), hint);
    section.append(row);
    update();
    return section;
  }
}
