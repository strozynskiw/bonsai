// A draft belongs to the exact request, never just the session or question
// number. Only this window's inbox and chat share it.
export function entryKey(sessionId, request, runId = null) {
  return `${sessionId}:${runId ?? ''}:${request.request_id}`;
}

export class PromptResponses {
  #entries = new Map();

  get(sessionId, request, runId) {
    if (!runId) return {};
    const key = entryKey(sessionId, request, runId);
    if (!this.#entries.has(key)) this.#entries.set(key, {});
    return this.#entries.get(key);
  }

  // Only retire entries that existed before this poll. The stream can
  // introduce a new question while the session list is still in flight.
  beforeRefresh() {
    const previous = [...this.#entries.keys()];
    return sessions => {
      if (!previous.length) return;
      const active = new Set();
      for (const session of sessions) {
        for (const ref of session.pending_requests ?? []) {
          active.add(entryKey(session.id, ref, ref.run_id));
        }
      }
      for (const key of previous) if (!active.has(key)) this.#entries.delete(key);
    };
  }
}
