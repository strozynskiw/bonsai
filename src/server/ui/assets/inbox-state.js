// The polling cache and live-session counts are independent of prompt rendering.
import { plural } from './dom.js';

/** The live stream replaces, rather than adds to, its last polled count.
 * Until the first snapshot, or while disconnected, keep using the list. */
export function pendingCount(sessions, live = null) {
  let total = live?.pending.length ?? 0;
  for (const row of sessions) {
    if (row.id !== live?.id) total += row.pending_interactions ?? 0;
  }
  return total;
}

/** In chat, step into the shared inbox when another agent needs attention. */
export function needsInbox(total, local, readOnly) {
  return total > 0 && (readOnly || total > local);
}

/** Prompt fetches and answers can finish in either order. Only the current
 * refresh may publish, and a successful answer invalidates older snapshots. */
export class InboxState {
  constructor() {
    this.waiting = new Map();
    this.seen = new Map();
    this.generation = 0;
    this.initialized = false;
    this.loading = false;
    this.failed = 0;
    this.listFailed = false;
  }

  checkList() {
    this.generation += 1;
    // Cards from before leaving the board may already have been answered.
    this.waiting.clear();
    this.initialized = false;
    this.loading = false;
  }

  failList() {
    this.listFailed = true;
  }

  begin(sessions) {
    const pending = sessions.filter(session => session.pending_interactions > 0);
    const ids = pending.map(session => session.id);
    const requestKey = JSON.stringify(pending
      .map(session => [session.id, session.pending_requests ?? session.pending_interactions]).sort((a, b) => a[0] - b[0]));
    // Polling must not continually supersede a slow, still-useful fetch.
    if (this.loading && this.requestKey === requestKey) return null;
    this.requestKey = requestKey;
    const keep = new Set(ids);
    for (const id of this.waiting.keys()) if (!keep.has(id)) this.waiting.delete(id);
    // Retire resolved cards immediately, even if the next snapshot is slow
    // and a different prompt has taken its place in the count.
    for (const session of pending) {
      const row = this.waiting.get(session.id);
      if (!row || !session.pending_requests) continue;
      row.pending = row.pending.filter(request => session.pending_requests.some(ref =>
        ref.run_id === row.runId && ref.request_id === request.request_id));
      if (!row.pending.length) this.waiting.delete(session.id);
    }
    this.initialized = true;
    this.loading = ids.length > 0;
    this.listFailed = false;
    if (!ids.length) this.failed = 0;
    return { generation: ++this.generation, ids };
  }

  finish(generation, results) {
    if (generation !== this.generation) return false;
    const waiting = new Map();
    let failed = 0;
    for (const [id, snapshot] of results) {
      if (!snapshot || (snapshot.pending?.length && !snapshot.run_id)) { failed += 1; continue; }
      if (snapshot.pending?.length) waiting.set(id, { runId: snapshot.run_id, pending: snapshot.pending });
    }
    this.waiting = waiting;
    this.failed = failed;
    this.loading = false;
    return true;
  }

  answered(entry) {
    this.generation += 1;
    this.loading = false;
    const waiting = this.waiting.get(entry.sessionId);
    if (waiting?.runId !== entry.runId) return;
    const pending = waiting.pending.filter(request => request.request_id !== entry.request.request_id);
    if (pending.length) this.waiting.set(entry.sessionId, { ...waiting, pending });
    else this.waiting.delete(entry.sessionId);
  }

  status(sessions) {
    if (this.listFailed) return { text: 'Could not check agents for waiting prompts.', retry: true, busy: this.loading };
    if (this.failed) return { text: `Could not load prompts from ${plural(this.failed, 'agent')}.`, retry: true, busy: this.loading };
    const expected = pendingCount(sessions);
    const loaded = [...this.waiting.values()].reduce((count, session) => count + session.pending.length, 0);
    return { text: !this.initialized || expected > loaded ? 'Checking for waiting prompts…' : '', retry: false, busy: this.loading };
  }
}
