// Composer policy and scroll geometry shared by desktop and phone layouts.
import { leaveGuard } from './dom.js';

const inputSizes = new WeakMap();

/** A retry continues from completed work, instead of replaying tool calls.
 * `src/task_intent.rs` recognises this wording; change both together. */
export const RETRY_MESSAGE = 'Continue my last request after the failed run. Keep the existing conversation and completed work. Check the current workspace before repeating any action.';

/** Count input awaiting this run's safe delivery point, not server start jobs. */
export function pendingFollowups(session) {
  return session?.queuedFollowups?.size ?? 0;
}

/** Only the newest failed or interrupted turn can offer recovery. */
export function retryTarget(session) {
  if (!session || session.state === 'running' || session.state === 'failed') return null;
  const start = session.items.findLastIndex(item => item.kind === 'user');
  if (start < 0 || (session.items[start].queued && session.items[start].queued !== 'delivered')) return null;
  const tail = session.items.slice(start + 1);
  const report = tail.findLast(item => item.kind === 'completion')?.report;
  const request = session.items[start].text ?? '';
  const next = session.todos?.find(t => t.status === 'in_progress') ?? session.todos?.find(t => t.status === 'pending');
  const remaining = next?.content && 'Next · ' + next.content.replaceAll('`','').trim().replace(/\s+/g,' ').slice(0,100);
  if (report?.status === 'interrupted') {
    const runId = session.runId ?? null;
    const task = request.trim().replace(/\s+/g, ' ') || 'Attached image';
    const files = report.changed_files?.length || 0;
    const progress = (session.todos ?? []).filter(t => t.status === 'completed').length;
    const summary = [task.length > 100 ? task.slice(0, 99) + '…' : task,
      files && files + (files === 1 ? ' file changed' : ' files changed'),
      progress && progress + ' tasks done', remaining].filter(Boolean).join(' · ');
    return { interrupted: true, runId, summary, token: JSON.stringify([runId, request, 'interrupted']) };
  }
  if (report?.status !== 'failed') return null;
  const error = tail.findLast(item => item.kind === 'error');
  // The run itself worked. Its result offers Fix and Run again instead.
  if (!error && report.verification?.status === 'failed') return null;
  const runId = session.runId ?? null;
  const summary = [failureHint(error?.text) || 'Retry continues from the current workspace', remaining].filter(Boolean).join(' · ');
  return { key: error?.key, generic: !error && !remaining, summary, runId, token: JSON.stringify([runId, request]) };
}

export function failureHint(message) {
  const text = (message ?? '').toLowerCase();
  if (/401|invalid.api.key|unauthori|authentication/.test(text)) return 'Check the provider login or reconnect.';
  if (/403|forbidden/.test(text)) return 'Check access to this model or switch models.';
  if (/402|quota|billing/.test(text)) return 'Check the account quota or switch providers.';
  if (/429|rate.limit/.test(text)) return 'Rate limited. Wait before retrying or switch models.';
  if (/timeout|timed out|connection|transport/.test(text)) return 'Check the connection and retry.';
  if (/50[0234]|overloaded/.test(text)) return 'Provider unavailable. Retry later or switch models.';
  return '';
}

/** Recovery starts a new run; it must never become goal steering. */
export function canRetryRun({ target, running = false, pending = 0, readOnly = false,
  offline = false, sending = false, stopping = false, accepted = false }) {
  return !!target && !running && !pending && !readOnly && !offline && !sending && !stopping && !accepted;
}

/** Busy chats accept follow-ups. Goals use server-side steering. */
export function canSendMessage({ selected, text, images = 0, imagesReady = true,
  readOnly = false, offline = false, sending = false, stopping = false }) {
  return !!selected && (!!text.trim() || images > 0) && imagesReady && !readOnly && !offline && !sending && !stopping;
}

/** Hidden conversations retain the reader's previous follow state. */
export function nearConversationEnd({ scrollHeight, scrollTop, clientHeight }, margin = 48) {
  return clientHeight > 0 && scrollHeight - scrollTop - clientHeight < margin;
}

/** Count changed conversation items once, rather than counting streamed tokens. */
export class ConversationUpdates {
  #seen = new Map();
  #unread = new Set();

  reset(items = [], pending = []) {
    this.observe(items, pending, true);
  }

  /** Paging older history is not a new update. Preserve any unread live work. */
  remember(items) {
    for (const item of items) this.#seen.set(item.key, item.report ?? item.version);
  }

  observe(items, pending, following, tailOnly = false) {
    const next = tailOnly ? this.#seen : new Map();
    if (following) this.#unread.clear();
    const track = (key, version) => {
      if (!following && this.#seen.get(key) !== version) this.#unread.add(key);
      next.set(key, version);
    };
    // Paging can reveal an output link on an unchanged completion report.
    for (const item of tailOnly ? items.slice(-1) : items) track(item.key, item.report ?? item.version);
    if (!tailOnly) {
      for (const prompt of pending) track(`prompt:${prompt.request_id}`, 0);
      // Discarded attempts and answered prompts must not leave phantom updates.
      for (const key of this.#unread) if (!next.has(key)) this.#unread.delete(key);
    }
    this.#seen = next;
    return this.#unread.size;
  }
}

/** Keep unsent chat content in memory. Only session IDs leave the composer. */
export class ChatDrafts {
  #text = new Map();
  #guard = leaveGuard();
  #restore;
  ids = new Set();
  replies = new Map();

  constructor(input, images) {
    this.input = input;
    this.images = images;
  }

  update() {
    const ids = new Set([...this.images.ids(), ...this.replies.keys()]);
    for (const [id, draft] of this.#text) if (draft.text.trim()) ids.add(id);
    this.#guard(ids.size);
    this.ids = ids;
  }

  forget(ids) {
    for (const id of ids) {
      this.replies.delete(id);
      this.#text.delete(id);
      this.images.remove(id, this.images.list(id).map(image => image.key));
    }
    this.update();
  }

  capture(id) {
    const text = this.input.value;
    if (!text) this.#text.delete(id);
    else if (this.#text.get(id)?.text !== text) this.#text.set(id, { text });
    this.update();
    return this.#text.get(id);
  }

  /** Suggest text for a session's message. Anything already written stays. */
  offer(id, text, current) {
    if (!text || (id === current ? this.input.value : this.#text.get(id)?.text)) return;
    this.#text.set(id, { text });
    if (id === current) this.input.value = text;
    this.update();
  }

  switchTo(from, to) {
    const input = this.input;
    const previous = from != null && this.capture(from);
    if (previous && input.clientWidth) {
      previous.range = [input.selectionStart, input.selectionEnd, input.selectionDirection];
      previous.top = input.scrollTop;
    }
    const next = this.#text.get(to);
    input.value = next?.text ?? '';
    if (next?.range) input.setSelectionRange(...next.range);
    this.#restore = next;
  }

  // The composer may be hidden until the first render after navigation.
  restoreScroll() {
    if (!this.#restore || !this.input.clientWidth) return;
    this.input.scrollTop = this.#restore.top ?? 0;
    this.#restore = null;
  }

  sent(id, submitted, current) {
    // A replacement draft can have identical text to the one in flight.
    if (this.#text.get(id) !== submitted) return false;
    this.#text.delete(id);
    this.update();
    if (id !== current || this.input.value !== (submitted?.text ?? '')) return false;
    this.input.value = '';
    this.#restore = null;
    return true;
  }
}

/** Grow a draft without letting it displace the conversation off screen. */
export function resizeMessageInput(input) {
  if (!input.clientWidth) return;
  const style = getComputedStyle(input);
  if (style.fieldSizing === 'content') return;
  const minimum = Number.parseFloat(style.minHeight) || 44;
  const maximum = Number.parseFloat(style.maxHeight) || 180;
  const previous = inputSizes.get(input);
  // An empty textarea also measures its placeholder, which changes at the
  // phone breakpoint and when the agent starts or stops working.
  const placeholder = input.value ? '' : input.placeholder;
  if (previous?.value === input.value && previous.placeholder === placeholder && previous.width === input.clientWidth
    && previous.minimum === minimum && previous.maximum === maximum && previous.fontSize === style.fontSize) return;
  input.style.height = '0px';
  const border = (Number.parseFloat(style.borderTopWidth) || 0) + (Number.parseFloat(style.borderBottomWidth) || 0);
  input.style.height = `${Math.max(minimum, Math.min(maximum, input.scrollHeight + border))}px`;
  inputSizes.set(input, { value: input.value, placeholder, width: input.clientWidth, minimum, maximum, fontSize: style.fontSize });
}
