// Explicit checkpoint recovery. Uncertain requests survive closing the dialog
// in this tab, and keep their original receipt and exact restore selection.
import { requestId } from './api.js';

export const REWIND_MODES = [
  { id: 'conversation', title: 'Conversation', action: 'Rewind conversation', detail: 'Remove the selected message and later conversation. Keep files as they are.' },
  { id: 'code', title: 'Files', action: 'Restore files', detail: 'Restore observed file changes from this point. Keep the conversation.' },
  { id: 'both', title: 'Files and conversation', action: 'Rewind both', detail: 'Restore observed file changes and remove the selected message and later conversation.' },
];

export function rewindReason(code) {
  return {
    resume_required: 'Load this session before choosing a checkpoint. No message will be sent.',
    session_busy: 'Stop the run and its background work before rewinding, then refresh checkpoints.',
    start_queued: 'Remove this start from the queue before rewinding.',
    checkpoint_changed: 'The session changed. Refresh checkpoints and review your selection.',
    checkpoint_not_found: 'This checkpoint is no longer available. Refresh checkpoints and choose another.',
    rewind_conflict: 'Files changed since this checkpoint, or its file history is unavailable. Reconcile the files locally, or refresh and choose conversation only.',
    workspace_untrusted: 'File restoration requires workspace trust saved in bonsai. You can refresh and choose conversation only.',
    recovery_required: 'Stop the server and reconcile files and saved state through local recovery before resuming. Restarting alone does not reconcile the failed rewind.',
    interrupted_acceptance: 'The server cannot confirm this rewind. Stop the server and inspect the files and saved state through local recovery before resuming.',
    request_conflict: 'This rewind request could not be reconciled. Check the session and local recovery before resuming.',
    slot_busy: 'Another agent holds the checkout. Wait for it to finish, then load this session.',
    agents_busy: 'Every agent slot is busy. Wait for one to finish, then load this session.',
    scope_denied: 'This connection does not have permission. Reconnect with a token that can control this session.',
    unauthorized: 'The connection expired. Reconnect before trying again.',
    not_found: 'Checkpoint rewind is not available on this server.',
  }[code] ?? 'Could not load checkpoints. Check the connection and try again.';
}

export function fileRewindReason(checkpoint) {
  return {
    resume_required: 'Load this session to check file restoration.',
    pending_journal: 'File history is incomplete at this point. Conversation can still be rewound.',
    different_worktree: 'This point includes files from another worktree. Conversation can still be rewound.',
  }[checkpoint?.code_state] ?? (checkpoint?.code_state === 'check_on_restore' ? '' : 'File restoration is unavailable at this point.');
}

export function canRewind(row) {
  const checkpoint = row.listing?.checkpoints.find(point => point.id === row.checkpoint);
  return row.phase === 'ready' && row.listing?.ready === true && !!row.listing.revision
    && !!checkpoint && REWIND_MODES.some(mode => mode.id === row.mode)
    && (row.mode === 'conversation' || !fileRewindReason(checkpoint));
}

/** Async state is per session, so navigation cannot retarget an old restore. */
export class CheckpointRecovery {
  #rows = new Map();
  constructor({ api, loadSession, changed = () => {}, restored = () => {}, newId = requestId }) {
    Object.assign(this, { api, loadSession, changed, restored, newId });
  }
  state(id) {
    if (!this.#rows.has(id)) this.#rows.set(id, {
      phase: 'initial', listing: null, checkpoint: null, mode: 'conversation',
      request: null, error: '', generation: 0,
    });
    return this.#rows.get(id);
  }
  blocked(id) { return id != null && !!this.#rows.get(id)?.request; }
  notice(id) {
    const row = this.#rows.get(id);
    return row?.phase === 'recovery' ? rewindReason(row.error)
      : row?.phase === 'working' ? 'Rewind is in progress. Your draft is kept.'
      : 'Confirm the rewind result before continuing. Your draft is kept.';
  }
  async load(id, resume = false) {
    const row = this.state(id);
    if (row.request) return;
    const generation = ++row.generation;
    row.phase = 'loading'; row.error = ''; row.listing = null; row.checkpoint = null;
    this.changed();
    try {
      if (resume) await this.loadSession(id);
      const listing = await this.api().checkpoints(id);
      if (generation !== row.generation) return;
      if (listing?.session_id !== id || !Array.isArray(listing.checkpoints)) throw new Error('invalid_listing');
      row.listing = listing; row.phase = 'ready';
    } catch (error) {
      if (generation !== row.generation) return;
      row.phase = 'load_error'; row.error = error.code ?? 'load_failed';
    }
    this.changed();
  }
  choose(id, checkpoint, mode) {
    const row = this.state(id);
    if (row.phase !== 'ready' || row.request) return;
    row.checkpoint = checkpoint; row.mode = mode;
    this.changed();
  }
  async submit(id) {
    const row = this.state(id);
    if (row.phase === 'working' || row.phase === 'recovery') return;
    const checking = !!row.request;
    if (!row.request) {
      if (!canRewind(row)) return;
      row.request = Object.freeze({ request_id: this.newId(), checkpoint_id: row.checkpoint,
        revision: row.listing.revision, mode: row.mode });
    } else if (row.phase !== 'uncertain') return;
    const request = row.request;
    row.phase = 'working'; row.error = ''; this.changed();
    try {
      const result = await this.api().rewind(id, request);
      if (result?.state !== 'rewound' || result.session_id !== id
        || result.checkpoint_id !== request.checkpoint_id || result.mode !== request.mode) throw new Error('invalid_result');
    } catch (error) {
      if (['recovery_required', 'interrupted_acceptance', 'request_conflict'].includes(error.code)) {
        row.phase = 'recovery'; row.error = error.code;
      } else if (!checking && error.status >= 400 && error.status < 500 && error.code !== 'api_version_mismatch') {
        // A known refusal needs a fresh listing and a reviewed, new request.
        row.phase = 'refused'; row.error = error.code; row.request = null;
      } else {
        row.phase = 'uncertain';
        // Refusing a receipt check says nothing about the original attempt.
        row.error = checking && [401, 403].includes(error.status)
          ? 'This connection cannot confirm the original rewind. Restore access and check the same request, or reconcile it through local recovery.'
          : 'Could not confirm whether rewind finished. Check the result using the same request.';
      }
      this.changed();
      return;
    }
    row.request = null; row.phase = 'done'; row.listing = null;
    this.changed();
    this.restored(id, request.mode);
  }
}

function node(tag, className = '', text) {
  const value = document.createElement(tag); value.className = className;
  if (text !== undefined) value.textContent = text;
  return value;
}

/** Native modal with stable controls; streaming never replaces its inputs. */
export class RewindDialog {
  constructor(dialog, actions) {
    this.dialog = dialog; this.id = null; this.listing = null;
    this.flow = new CheckpointRecovery({ ...actions, changed: () => { this.render(); actions.changed(); },
      restored: (id, mode) => {
        const active = this.id === id && dialog.open;
        if (active) dialog.close();
        actions.restored(id, mode, active);
      },
    });
    const head = node('header', 'rewind-head');
    this.heading = node('h2', '', 'Rewind'); this.heading.id = 'rewind-title'; this.heading.tabIndex = -1;
    const close = node('button', 'button quiet', 'Close'); close.type = 'button';
    close.addEventListener('click', () => dialog.close());
    head.append(this.heading, close);
    const body = node('div', 'rewind-body');
    this.target = node('p', 'rewind-target');
    this.status = node('p', 'meta'); this.status.setAttribute('role', 'status');
    this.error = node('p', 'rewind-error'); this.error.setAttribute('role', 'alert');
    const label = node('label', 'rewind-label', 'Before message'); label.htmlFor = 'rewind-point';
    this.points = node('select'); this.points.id = 'rewind-point';
    this.points.addEventListener('change', () => this.flow.choose(this.id, Number(this.points.value) || null, this.flow.state(this.id).mode));
    const modes = node('fieldset', 'rewind-modes');
    modes.append(node('legend', 'rewind-label', 'What to restore'));
    this.modes = REWIND_MODES.map(mode => {
      const label = node('label', 'rewind-mode');
      const input = node('input'); input.type = 'radio'; input.name = 'rewind-mode'; input.value = mode.id;
      input.addEventListener('change', () => this.flow.choose(this.id, this.flow.state(this.id).checkpoint, mode.id));
      const description = node('span'); description.append(node('strong', '', mode.title), node('span', '', mode.detail));
      label.append(input, description); modes.append(label);
      return input;
    });
    this.fileNote = node('p', 'meta');
    body.append(this.target, this.status, this.error, label, this.points, modes, this.fileNote,
      node('p', 'rewind-footnote', 'Usage, goals, plans and todos stay unchanged. File restoration checks for conflicts and keeps unrelated edits. External effects cannot be undone.'));
    const foot = node('footer', 'rewind-actions');
    this.refresh = node('button', 'button', 'Refresh checkpoints'); this.refresh.type = 'button';
    this.refresh.addEventListener('click', () => this.flow.load(this.id));
    this.resume = node('button', 'button', 'Load session'); this.resume.type = 'button';
    this.resume.addEventListener('click', () => this.flow.load(this.id, true));
    this.submit = node('button', 'button danger', 'Rewind conversation'); this.submit.type = 'button';
    this.submit.addEventListener('click', () => this.flow.submit(this.id));
    foot.append(this.refresh, this.resume, this.submit);
    dialog.append(head, body, foot);
    dialog.addEventListener('close', () => { if (!dialog.open) this.id = null; });
    dialog.addEventListener('keydown', event => {
      if (event.key !== 'Tab' || event.altKey || event.ctrlKey || event.metaKey) return;
      const controls = [...dialog.querySelectorAll('button, input, select')]
        .filter(control => !control.disabled && control.getClientRects().length);
      const first = controls[0], last = controls.at(-1), active = document.activeElement;
      if (event.shiftKey && (active === first || active === this.heading || !dialog.contains(active))) {
        event.preventDefault(); last?.focus();
      } else if (!event.shiftKey && (active === last || !dialog.contains(active))) {
        event.preventDefault(); first?.focus();
      }
    });
  }
  open(id, title) {
    this.id = id; this.target.textContent = title;
    this.render();
    if (!this.dialog.open) this.dialog.showModal();
    this.heading.focus();
    const row = this.flow.state(id);
    if (!row.request) void this.flow.load(id);
  }
  sync(id) { if (this.dialog.open && id !== this.id) this.dialog.close(); }
  render() {
    if (this.id == null) return;
    const row = this.flow.state(this.id);
    const phaseChanged = this.phase !== row.phase;
    this.phase = row.phase;
    const loading = row.phase === 'initial' || row.phase === 'loading';
    this.dialog.setAttribute('aria-busy', String(loading || row.phase === 'working'));
    this.status.textContent = loading ? 'Loading checkpoints…'
      : row.phase === 'working' ? 'Rewinding…'
      : row.listing && !row.listing.ready ? rewindReason(row.listing.reason)
      : row.listing && !row.listing.checkpoints.length ? 'No checkpoints yet. They are saved before messages sent in this session.' : '';
    this.status.hidden = !this.status.textContent;
    this.error.textContent = row.phase === 'uncertain' ? row.error : row.error ? rewindReason(row.error) : '';
    this.error.hidden = !this.error.textContent;
    if (this.listing !== row.listing) {
      this.listing = row.listing;
      const options = [node('option', '', 'Choose a saved message…')]; options[0].value = '';
      for (const point of row.listing?.checkpoints ?? []) {
        const option = node('option', '', point.prompt || 'Image message'); option.value = String(point.id); options.push(option);
      }
      this.points.replaceChildren(...options);
    }
    this.points.value = row.checkpoint == null ? '' : String(row.checkpoint);
    this.points.disabled = row.phase !== 'ready' || !row.listing?.checkpoints.length;
    const checkpoint = row.listing?.checkpoints.find(point => point.id === row.checkpoint);
    const fileNote = checkpoint ? fileRewindReason(checkpoint) : '';
    this.fileNote.textContent = fileNote; this.fileNote.hidden = !fileNote;
    for (const input of this.modes) {
      input.checked = input.value === row.mode;
      input.disabled = row.phase !== 'ready' || (input.value !== 'conversation' && !!fileNote);
    }
    this.refresh.hidden = !!row.request;
    this.refresh.disabled = loading;
    this.resume.hidden = !!row.request || row.listing?.reason !== 'resume_required';
    this.submit.textContent = row.phase === 'uncertain' ? 'Check rewind result'
      : row.phase === 'working' ? 'Rewinding…' : REWIND_MODES.find(mode => mode.id === row.mode)?.action;
    this.submit.disabled = row.phase !== 'uncertain' && !canRewind(row);
    // Disabling an in-flight button can leave focus on the document. Return
    // it to the next useful control, without interrupting a reader elsewhere.
    if (phaseChanged && this.dialog.open && document.activeElement === document.body && !loading && row.phase !== 'working') {
      const target = row.phase === 'uncertain' ? this.submit
        : ['refused', 'load_error'].includes(row.phase) ? this.refresh
        : !this.resume.hidden ? this.resume : !this.points.disabled ? this.points : this.heading;
      target.focus();
    }
  }
}
