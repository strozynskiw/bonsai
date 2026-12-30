// Session state: one reducer for snapshot transcript items and live events.
// Each transcript item carries a stable key and a version; the view rebuilds
// only items whose version changed, so finished blocks are never re-rendered.

import { draftingKey } from './plan-parts.js';

const OUTPUT_LIMIT = 64 * 1024;

/** @typedef {{key: string, kind: string, version: number, [k: string]: any}} Item */

/** Another client can load a chat and finish a turn between list polls. */
export function hasRuntime(row) {
  return row.loaded || row.working || row.pending_interactions > 0;
}

export function emptySession(id) {
  return {
    id,
    runId: /** @type {string|null} */ (null),
    state: 'unloaded',
    stopping: false,
    supportsImages: null,
    /** @type {Item[]} */ items: [],
    /** @type {any[]} */ pending: [],
    /** @type {any[]} */ todos: [],
    goal: null,
    goalElapsedMs: null,
    /** The plan document (SPEC §5.4). @type {any} */ plan: null,
    /** 'coding' or 'planning' while loaded; null when not loaded. @type {string|null} */ mode: null,
    /** The plan part the agent last changed. @type {string|null} */ drafting: null,
    usage: { prompt_tokens: 0, completion_tokens: 0, cost_micros: null },
    /** How full the context window is: `{used, limit}`, or null while unknown. */
    context: null,
    /** The unfinished answer on screen. Only final text joins the record. @type {Item|null} */ draft: null,
    status: '',
    /** @type {Map<string, {added: number|null, removed: number|null}>} */ files: new Map(),
    seq: 0,
    receipts: [],
    // Text deltas only advance the last item's version. Changing an
    // existing row in any other way invalidates the transcript as a whole.
    historyVersion: 0,
    /** Text owned by this attempt; older pages never shift this boundary. */
    attemptItems: new Set(),
    /** Absolute entry boundary in the snapshot, independent of row expansion. */
    attemptStart: /** @type {number|null} */ (null),
    // A later run cannot inherit unfinished tools from an older history page.
    historySettled: false,
    // Index of the first durable transcript entry shown. Long sessions
    // arrive as their newest entries; older ones are paged in on request.
    offset: 0,
    paging: '',
    // Removing text from an unseen prefix can shift surviving non-text rows.
    needsSnapshot: false,
    pageVersion: 0,
    // Indexes that keep per-event work independent of transcript length.
    /** Tool items by call id. @type {Map<string, Item>} */ tools: new Map(),
    /** Invocation-owned evidence; provider call ids can be reused. */ inspections: new Map(),
    /** Follow-up rows indexed by run and request, never by message text. */ followups: new Map(),
    /** Bounded current-run queue, including rows outside the history page. */ queuedFollowups: new Set(),
    /** Items still streaming. @type {Item[]} */ open: [],
    /** Tool items still running. @type {Set<Item>} */ running: new Set(),
    /** Status of the newest completion report, if any. @type {string|null} */ outcome: null,
  };
}

/** Replaces session state from a snapshot (GET or SSE `snapshot`). */
export function applySnapshot(session, snap) {
  const next = emptySession(session.id);
  next.runId = snap.run_id ?? null;
  next.state = snap.state ?? 'unloaded';
  next.stopping = session.stopping && isRunning(next) && next.runId === session.runId;
  next.pending = snap.pending ?? [];
  next.sandbox = snap.sandbox;
  next.todos = snap.todos ?? [];
  next.goal = snap.goal ?? null;
  next.goalElapsedMs = snap.goal_elapsed_ms ?? null;
  next.plan = snap.plan ?? null;
  next.mode = snap.mode ?? null;
  next.supportsImages = typeof snap.supports_images === 'boolean' ? snap.supports_images : null;
  next.drafting = session.drafting ?? null;
  next.usage = snap.usage ?? next.usage;
  next.context = contextSize(snap.usage) ?? session.context;
  next.status = next.state === 'running' && typeof snap.status === 'string' ? snap.status : '';
  next.offset = snap.offset ?? 0;
  next.attemptStart = Number.isSafeInteger(snap.attempt_start) && snap.attempt_start >= 0 ? snap.attempt_start : null;
  next.historySettled = snap.state != null && !isRunning(next);
  indexEntries(next, snap.transcript ?? [], next.offset, next.attemptStart);
  // This tail row has no durable transcript entry. Keep it independent
  // of earlier status messages, even after prepending older pages.
  if (snap.unsaved_result) next.unsaved = next.items.at(-1);
  if (next.historySettled) settleTools(next);
  if (Array.isArray(snap.queued_followups)) next.queuedFollowups = new Set(snap.queued_followups.map(request => followupKey(next.runId, request)));
  if (typeof snap.draft === 'string' && isRunning(next)) addDraft(next, snap.draft);
  if (snap.failure || next.state === 'failed') ensureExecutionError(next);
  return next;
}

/** `null` until the server has measured the open conversation once. */
function contextSize(usage) {
  return usage?.context_limit > 0 ? { used: usage.context_tokens, limit: usage.context_limit } : null;
}

/** Shows more of an answer that is still being written. */
function addDraft(session, text) {
  if (!session.draft) {
    session.draft = streaming(session, 'assistant');
    session.draft.provisional = true;
  }
  session.draft.text += text;
  if (session.items.at(-1) === session.draft) session.draft.version++;
  else touch(session, session.draft);
}

/** Withdraw a provisional answer or an expired restore notice. */
function dropTransient(session, key = 'draft') {
  const row = session[key];
  if (!row) return;
  session[key] = null;
  session.items = session.items.filter(item => item !== row);
  session.open = session.open.filter(item => item !== row);
  session.attemptItems.delete(row);
  session.historyVersion++;
}

// A durable entry can produce zero, one or several rows. Mark ownership
// before moving on to the next absolute entry, including on earlier pages.
function indexEntries(target, entries, offset, attemptStart) {
  for (const [index,entry] of entries.entries()) {
    const start = target.items.length;
    fromTranscript(target, entry);
    if (attemptStart === null || offset + index < attemptStart) continue;
    for (let row = start; row < target.items.length; row++) {
      const item = target.items[row];
      if (item.kind === 'assistant' || item.kind === 'reasoning') target.attemptItems.add(item);
    }
  }
}

/**
 * Puts an older page of the durable transcript in front of what is shown.
 * @param {ReturnType<typeof emptySession>} session
 * @param {any[]} entries the page, oldest first
 * @param {number} offset index of the page's first entry
 */
export function prependTranscript(session, entries, offset) {
  const older = emptySession(session.id);
  older.seq = session.seq;
  indexEntries(older, entries, offset, session.attemptStart);
  if (session.historySettled) settleTools(older);
  for (const item of older.running) session.running.add(item);
  for (const item of older.attemptItems) session.attemptItems.add(item);
  const added = older.items.filter(item => !item.requestId || !session.followups.has(followupKey(item.runId, item.requestId)));
  // Only the turn spanning the page boundary can gain a check link or worker evidence.
  const first = session.items.find(item => ['user', 'completion', 'retried'].includes(item.kind));
  if (first?.report) touch(session, first);
  session.items = added.concat(session.items);
  session.receipts.push(...older.receipts);
  session.seq = older.seq;
  for (const [id, tool] of older.tools) if (!session.tools.has(id)) session.tools.set(id, tool);
  for (const [id, tool] of older.inspections) if (!session.inspections.has(id)) session.inspections.set(id, tool);
  for (const [id, item] of older.followups) if (!session.followups.has(id)) session.followups.set(id, item);
  for (const id of older.queuedFollowups) {
    const item = older.followups.get(id);
    if (!item || session.followups.get(id) !== item) continue;
    if (session.historySettled) item.queued = 'unknown';
    else session.queuedFollowups.add(id);
  }
  if (session.outcome === null) session.outcome = older.outcome;
  // Every projected total already accounts for older pages. Preserve the
  // latest receipt for each path, including an explicit unavailable total.
  session.files.clear();
  for (const item of session.items) recordFiles(session, item.diff ?? item.changes);
  session.offset = offset;
  return added;
}

function push(session, kind, data) {
  // Review falls back to the row key when tool timing is missing or ambiguous.
  // Reusing a row number after a snapshot could move a comment to another call.
  const key = kind === 'tool' ? crypto.randomUUID() : `${kind}-${session.seq++}`;
  const item = { key, kind, version: 0, ...data };
  session.items.push(item);
  if (item.streaming) session.open.push(item);
  if (kind === 'completion') session.outcome = item.report?.status ?? 'unknown';
  return item;
}

function touch(session, item) {
  session.historyVersion++;
  item.version += 1;
}

/** Maps one durable `TranscriptItem` ({type, data}) into view items. */
function fromTranscript(session, entry) {
  const data = entry.data;
  switch (entry.type) {
    case 'user_message':
    case 'user_image_message':
      if (data.review) session.receipts.push(...data.review);
      push(session, 'user', { text: data.text, images: data.images ?? [] });
      break;
    case 'followup_message':
      recordFollowup(session, data);
      break;
    case 'queued_user_message':
      push(session, 'user', { text: data.text, queued: data.delivery });
      break;
    case 'assistant_message':
      push(session, 'assistant', { text: data.text, streaming: false });
      break;
    case 'reasoning_summary':
      push(session, 'reasoning', { text: data.text, streaming: false });
      break;
    case 'tool_activity':
      toolFromActivity(session, data);
      break;
    case 'execution_group':
      for (const tool of data.tools ?? []) toolFromActivity(session, tool);
      break;
    case 'completion_report':
      push(session, 'completion', { report: data });
      break;
    case 'error':
      push(session, 'error', { code: data.error?.title ?? 'execution_failed', text: data.error?.detail ?? '' });
      break;
    case 'command_output':
      if (data.kind === 'error') {
        push(session, 'error', { code: 'execution_failed', text: data.text });
        break;
      }
      // falls through
    case 'edit':
    case 'todo_update':
    case 'work_log':
      push(session, 'notice', { text: data.text });
      break;
    case 'peer_message':
      push(session, 'notice', { text: `${data.outgoing ? 'To' : 'From'} session ${data.session_id}: ${data.text}` });
      break;
    default:
      break;
  }
}

function startTool(session, { id, name, arguments: args, timing }, status) {
  const item = push(session, 'tool', {
    id, name, args, status,
    output: '',
    preview: '',
    content: null,
    timing: timing ?? null,
    inspection: null,
    diff: null,
  });
  if (id != null) session.tools.set(id, item);
  if (status === 'running') session.running.add(item);
  return item;
}

function toolFromActivity(session, activity) {
  const item = startTool(session, activity, activity.status);
  setToolResult(session, item, activity.tool_result, activity);
}

function setToolResult(session, item, result, activity) {
  item.preview = result?.preview ?? activity?.result ?? '';
  item.content = result?.content ?? null;
  item.execution = result?.execution;
  const denial = result?.denied_request_id;
  item.denied = item.status === 'failed' && result?.status === 'failed' && Number.isSafeInteger(denial) && denial > 0;
  item.inspection = result?.inspection ?? item.inspection;
  if (item.inspection?.id) session.inspections.set(item.inspection.id, item);
  // A saved activity may already carry the same command changes as its diff.
  const diff = activity?.diff ?? (item.content?.type === 'edit' ? item.content.diff : null);
  if (diff) item.diff = diff;
  recordFiles(session, diff);
  item.changes = result?.changes ?? null;
  if (!activity || !diff) recordFiles(session, item.changes);
}

function recordFiles(session, diff) {
  if (!diff) return;
  for (const file of [diff, ...(diff.additional_files ?? [])]) {
    if (!file?.path) continue;
    session.files.set(file.path, netCount(file, session.files.has(file.path)));
  }
}

// A first edit is its own net change. Without cumulative evidence, an
// older server's repeated edits cannot safely be added together.
export function netCount(file, repeated) {
  return file.net ?? (repeated || file.net === null
    ? { added: null, removed: null }
    : { added: file.added_lines ?? 0, removed: file.removed_lines ?? 0 });
}

export function followupKey(run, request) { return JSON.stringify([run, request]); }

function recordFollowup(session, message) {
  const key = followupKey(message.run_id, message.request_id);
  const existing = session.followups.get(key);
  if (existing) {
    if (existing.queued === 'queued' || message.state !== 'queued') {
      if (existing.queued !== message.state || existing.text !== message.text) {
        existing.queued = message.state;
        existing.text = message.text;
        existing.images = message.images ?? [];
        if (message.state === 'queued') session.queuedFollowups.add(key);
        else session.queuedFollowups.delete(key);
        touch(session, existing);
      }
    }
    return;
  }
  const item = push(session, 'user', {text:message.text,runId:message.run_id,requestId:message.request_id,queued:message.state,images:message.images ?? []});
  session.followups.set(key, item);
  if (message.state === 'queued') session.queuedFollowups.add(key);
  else session.queuedFollowups.delete(key);
}

function streaming(session, kind) {
  const last = session.items[session.items.length - 1];
  if (last && last.kind === kind && last.streaming) return last;
  const item = push(session, kind, { text: '', streaming: true });
  session.attemptItems.add(item);
  return item;
}

function finishStreaming(session) {
  for (const item of session.open) {
    if (item.streaming) {
      item.streaming = false;
      touch(session, item);
    }
  }
  session.open = [];
}

/**
 * A run that ended (finished, failed or was stopped) has no tool still
 * executing; one that never reported a result was cut off with the run.
 */
function settleTools(session) {
  for (const item of session.running) {
    if (item.status === 'running') {
      item.status = 'interrupted';
      touch(session, item);
    }
  }
  session.running.clear();
}

function closeHistory(session) {
  finishStreaming(session);
  session.attemptStart = null;
  session.attemptItems.clear();
  session.historySettled = true;
  settleTools(session);
}

/** Applies one live event (docs/server.md event table). Mutates `session`. */
export function applyEvent(session, ev) {
  switch (ev.kind) {
    case 'user_message':
      if (ev.review) session.receipts.push(...ev.review);
      finishStreaming(session);
      if (typeof ev.run_id === 'string' && typeof ev.request_id === 'string') {
        recordFollowup(session, {run_id:ev.run_id,request_id:ev.request_id,text:ev.text,images:ev.images ?? [],state:ev.delivery ?? 'delivered'});
      } else push(session, 'user', { text: ev.text, images: ev.images ?? [] });
      break;
    case 'followup_message':
      finishStreaming(session);
      recordFollowup(session, ev.message);
      break;
    case 'assistant_draft':
      addDraft(session, ev.text ?? '');
      break;
    case 'assistant_draft_withdrawn':
      dropTransient(session);
      break;
    case 'assistant_delta':
      if (session.draft) {
        // The final text starts from the beginning: the row on screen stays
        // and its text is replaced, normally by the same words.
        const item = session.draft;
        session.draft = null;
        item.provisional = false;
        if (item.text !== ev.text) {
          if (session.items.at(-1) === item) item.version++;
          else touch(session, item);
        }
        item.text = ev.text;
        break;
      }
    // falls through
    case 'reasoning_delta': {
      const item = streaming(session, ev.kind === 'assistant_delta' ? 'assistant' : 'reasoning');
      item.text += ev.text;
      item.version++;
      break;
    }
    case 'assistant_done':
      finishStreaming(session);
      break;
    case 'attempt_started':
      session.attemptStart = null;
      finishStreaming(session);
      session.attemptItems.clear();
      break;
    case 'attempt_discarded': {
      // Output of a discarded attempt must be dropped, not shown as final.
      // The server retains interleaved follow-ups and tools. If any part
      // of the attempt is unseen we cannot derive the new offset locally.
      if (session.attemptStart !== null && session.attemptStart < session.offset) {
        session.needsSnapshot = true;
      }
      session.draft = null;
      session.attemptStart = null;
      const visible = [...session.attemptItems].some(item => item.text?.trim());
      session.items = session.items.filter(item => !session.attemptItems.has(item));
      session.open = session.open.filter(item => !session.attemptItems.has(item));
      session.attemptItems.clear();
      if (visible) {
        const last = session.items.at(-1);
        if (last?.kind === 'retried') { last.count += 1; touch(session, last); }
        else push(session, 'retried', {count:1});
      }
      break;
    }
    case 'tool_started':
      finishStreaming(session);
      startTool(session, ev, 'running');
      break;
    case 'tool_output': {
      const item = session.tools.get(ev.id);
      // The sink publishes the current bounded preview, including its rolling
      // head/tail window. It is a replacement, not another stdout delta.
      const output = ev.text.slice(0, OUTPUT_LIMIT);
      // Audit lines say why a call was allowed. They are not its output.
      if (item && item.output !== output && !output.startsWith('[auth')) {
        item.output = output;
        touch(session, item);
      }
      break;
    }
    case 'tool_result': {
      const item = session.tools.get(ev.id);
      if (!item) {
        session.pageVersion++;
        break;
      }
      item.status = ev.result?.status ?? item.status;
      if (item.status !== 'running') session.running.delete(item);
      item.timing = ev.timing ?? item.timing;
      setToolResult(session, item, ev.result);
      touch(session, item);
      break;
    }
    case 'inspection': {
      const inspection = ev.inspection;
      const item = session.inspections.get(inspection?.id);
      if (item) {
        item.inspection = inspection;
        touch(session, item);
      } else session.pageVersion++;
      break;
    }
    case 'usage':
      session.usage = { prompt_tokens: ev.prompt_tokens, completion_tokens: ev.completion_tokens, cost_micros: ev.cost_micros };
      session.context = contextSize(ev) ?? session.context;
      break;
    case 'todos':
      session.todos = ev.todos ?? [];
      break;
    case 'goal':
      session.goal = ev.goal ?? null;
      break;
    case 'plan':
      session.drafting = draftingKey(session.plan, ev.plan) ?? session.drafting;
      session.plan = ev.plan ?? null;
      break;
    case 'completion':
      closeHistory(session);
      push(session, 'completion', { report: ev.report });
      break;
    case 'status':
      session.status = ev.text ?? '';
      break;
    case 'notice':
      push(session, 'notice', {text:ev.text ?? ''});
      break;
    case 'error':
      push(session, 'error', { code: ev.code ?? 'execution_failed', text: ev.message });
      break;
    case 'interaction':
      if (!session.pending.some((p) => p.request_id === ev.request.request_id)) {
        session.pending = [...session.pending, ev.request];
      }
      break;
    case 'interaction_resolved':
      // A stop dismisses the whole deck. Don't print a placeholder for
      // each closed prompt. Actual answers still go through recordAnswer.
      if (!session.stopping && session.pending.some(p => p.request_id === ev.request_id) && !findAnswered(session, ev.request_id)) {
        const time = new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
        push(session, 'answered', { requestId: ev.request_id, text: `Prompt closed · ${time}` });
      }
      session.pending = session.pending.filter((p) => p.request_id !== ev.request_id);
      break;
    case 'lifecycle':
      if (ev.state === 'running' && session.runId && ev.run_id && ev.run_id !== session.runId) closeHistory(session);
      if (ev.state !== 'running' || (ev.run_id && ev.run_id !== session.runId)) session.stopping = false;
      if (ev.run_id) session.runId = ev.run_id;
      // A new run drafts afresh: an earlier change (a task toggle, the last
      // run's edits) is not what the agent is writing now.
      if (ev.state === 'running' && session.state !== 'running') {
        dropTransient(session, 'unsaved');
        session.drafting = null;
      }
      session.state = ev.state;
      if (ev.state === 'failed') ensureExecutionError(session);
      if (ev.state !== 'running') {
        dropTransient(session);
        closeHistory(session);
        session.status = '';
        for (const key of session.queuedFollowups) {
          const item = session.followups.get(key);
          if (item?.queued === 'queued') { item.queued = 'unknown'; touch(session, item); }
        }
        session.queuedFollowups.clear();
      }
      break;
    case 'message_delivery': {
      const key = followupKey(ev.run_id, ev.request_id);
      const item = session.followups.get(key);
      const knownQueued = session.queuedFollowups.delete(key);
      if (item) {
        if (item.queued !== ev.state) { item.queued = ev.state; touch(session, item); }
      } else if (!knownQueued) {
        // Older servers omit follow-up identities on their user-message event.
        push(session, 'notice', { text: `Follow-up ${ev.state === 'delivered' ? 'delivered' : 'not delivered (run ended)'}` });
      }
      break;
    }
    default:
      break;
  }
  return session;
}

function ensureExecutionError(session) {
  for (let index = session.items.length - 1; index >= 0; index--) {
    if (session.items[index].kind === 'error') return;
    if (session.items[index].kind === 'user') break;
  }
  push(session, 'error', { code: 'execution_failed', text: 'Execution failed; inspect local diagnostics' });
}

function findAnswered(session, requestId) {
  return session.items.find((item) => item.kind === 'answered' && item.requestId === requestId) ?? null;
}

/**
 * Collapses an answered prompt into one transcript line. The resolution
 * event may arrive before or after the answer's HTTP response; whichever
 * comes second updates the same line.
 */
export function recordAnswer(session, requestId, text, decision) {
  session.pending = session.pending.filter((p) => p.request_id !== requestId);
  const existing = findAnswered(session, requestId);
  if (existing) {
    existing.text = text;
    existing.decision = decision;
    touch(session, existing);
  } else {
    push(session, 'answered', { requestId, text, decision });
  }
}

/** Compacting is work the server does between runs, on request. */
export function isCompacting(session) {
  return session?.state === 'compacting';
}

/** True while a run is executing and can be interrupted. */
export function isRunning(session) {
  return session?.state === 'running';
}
