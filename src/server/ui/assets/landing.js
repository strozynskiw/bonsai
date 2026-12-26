// Confirm risky actions and restore the active session after landing.
import { sessionTitle } from './view.js';

export function createConfirmation(dom, $) {
  /**
   * Asks in the page, not a browser dialog: Cancel has focus, Esc cancels.
   * @param {string} title @param {string} text @param {string} ok label of the risky choice
   * @returns {Promise<boolean>}
   */
  function confirmInPage(title, text, ok) {
    const dialog = dom.confirm;
    if (dialog.open) return Promise.resolve(false);
    $('confirm-title').textContent = title;
    $('confirm-text').textContent = text;
    $('confirm-ok').textContent = ok;
    dialog.returnValue = '';
    dialog.showModal();
    return new Promise((resolve) => {
      dialog.addEventListener('close', () => resolve(dialog.returnValue === 'ok'), { once: true });
    });
  }
  return confirmInPage;
}

export function createLanding({ state, confirmInPage, refreshSessions, setConn, chat }) {
  const { detachStream, notice, select, stream } = chat;

  /**
   * Runs `land` with the session's stream closed, then opens it again.
   * @param {boolean} [unloads] even a refusal unloads the session
   */
  async function reattaching(id, land, unloads = false) {
    const detached = detachStream(id);
    let landed = false;
    try {
      const result = await land();
      landed = true;
      return result;
    } finally {
      await refreshSessions();
      if (state.session?.id === id && !state.readOnly) {
        if (landed || unloads) {
          // Landing unloaded the session; reattach so the console stays live.
          await select(id, { live: true }).catch(() => {});
        } else if (detached && !state.stream) {
          // Nothing was unloaded: pick the same stream up again, in place.
          stream(id);
        }
      }
    }
  }

  /** Merges, keeps or discards a finished worktree agent's changes. */
  async function landWorktree(id, action) {
    const summary = state.sessions.find((x) => x.id === id);
    const name = sessionTitle(summary ?? { id });
    if (action === 'discard' && !(await confirmInPage('Discard worktree?', `The changes ${name} made in its worktree are deleted with it. This cannot be undone.`, 'Discard'))) return;
    await reattaching(id, async () => {
      try {
        const result = await state.api.landWorktree(id, action);
        setConn('');
        notice(result.message);
      } catch (e) {
        const why = {
          session_busy: 'it is still running',
          slot_busy: 'an agent is working in the checkout; merge when it is idle',
          no_worktree: 'it has no worktree',
        };
        setConn(`${name}: not ${action === 'keep' ? 'kept' : `${action}d`} — ${e.detail ?? why[e.code] ?? e.code ?? e.message}`);
        throw e;
      }
    }).catch(() => {});
  }

  /** Commits a worktree's change. Resolves with the receipt, or rejects as the API does. */
  function commitWorktree(id, request) {
    return reattaching(id, () => state.api.commit(id, request), true);
  }

  /** Settles conflicts in the worktree. Resolves with what is still open. */
  function settleConflicts(id, request) {
    return reattaching(id, () => state.api.settleConflicts(id, request), true);
  }

  return { landWorktree, commitWorktree, settleConflicts };
}
