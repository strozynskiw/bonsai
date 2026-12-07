// Composer policy and scroll geometry shared by desktop and phone layouts.
const inputSizes = new WeakMap();

/** A goal accepts steering while running; an ordinary turn accepts a draft. */
export function canSendMessage({ selected, text, running = false, goalActive = false,
  readOnly = false, offline = false, sending = false, stopping = false }) {
  return !!selected && !!text.trim() && !readOnly && !offline && !sending && !stopping
    && (!running || goalActive);
}

/** Hidden conversations retain the reader's previous follow state. */
export function nearConversationEnd({ scrollHeight, scrollTop, clientHeight }) {
  return clientHeight > 0 && scrollHeight - scrollTop - clientHeight < 48;
}

/** Count changed conversation items once, rather than counting streamed tokens. */
export class ConversationUpdates {
  #seen = new Map();
  #unread = new Set();

  reset(items = [], pending = []) {
    this.#seen = conversationVersions(items, pending);
    this.#unread.clear();
  }

  /** Paging older history is not a new update. Preserve any unread live work. */
  remember(items) {
    for (const item of items) this.#seen.set(`item:${item.key}`, item.version);
  }

  observe(items, pending, following) {
    const next = conversationVersions(items, pending);
    if (following) this.#unread.clear();
    else {
      for (const [key, version] of next) {
        if (!this.#seen.has(key) || this.#seen.get(key) !== version) this.#unread.add(key);
      }
    }
    // Discarded attempts and answered prompts must not leave phantom updates.
    for (const key of this.#unread) if (!next.has(key)) this.#unread.delete(key);
    this.#seen = next;
    return this.#unread.size;
  }
}

function conversationVersions(items, pending) {
  const versions = new Map(items.map((item) => [`item:${item.key}`, item.version]));
  for (const prompt of pending) versions.set(`prompt:${prompt.request_id}`, 0);
  return versions;
}

/** Grow a draft without letting it displace the conversation off screen. */
export function resizeMessageInput(input) {
  if (!input.clientWidth) return;
  const style = getComputedStyle(input);
  const minimum = Number.parseFloat(style.minHeight) || 44;
  const maximum = Number.parseFloat(style.maxHeight) || 180;
  const previous = inputSizes.get(input);
  if (previous?.value === input.value && previous.width === input.clientWidth
    && previous.minimum === minimum && previous.maximum === maximum) return;
  input.style.height = '0px';
  const border = (Number.parseFloat(style.borderTopWidth) || 0) + (Number.parseFloat(style.borderBottomWidth) || 0);
  input.style.height = `${Math.max(minimum, Math.min(maximum, input.scrollHeight + border))}px`;
  inputSizes.set(input, { value: input.value, width: input.clientWidth, minimum, maximum });
}
