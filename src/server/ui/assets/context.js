// What the next message sends: the header meter and the Context tab.
import { button, el } from './dom.js';
import { isCompacting, isRunning } from './store.js';

/** Whole thousands read faster than exact counts; small amounts stay exact. */
export function tokens(n) {
  if (!(n >= 1000)) return String(n ?? 0);
  if (n < 1e6) return (n < 10000 ? Math.round(n / 100) / 10 : Math.round(n / 1000)) + 'k';
  return Math.round(n / 1e5) / 10 + 'M';
}

/** Share of the window in use. Anything at all shows as at least 1%. */
export function share({ used, limit }) {
  return limit > 0 ? Math.min(100, used > 0 ? Math.max(1, Math.round(used / limit * 100)) : 0) : 0;
}

const SIZES = 'bonsai.context';

/** The last known size of each chat, so a chat opened from history has a
 * meter before it is loaded. Numbers only, on this device. */
export class ContextSizes {
  constructor(storage = globalThis.localStorage) {
    this.storage = storage;
    try { this.known = new Map(JSON.parse(storage.getItem(SIZES)) ?? []); } catch { this.known = new Map(); }
  }

  get(id) {
    const [used, limit] = this.known.get(id) ?? [];
    return limit > 0 ? { used, limit } : null;
  }

  set(id, { used, limit }) {
    const known = this.known.get(id);
    if (known?.[0] === used && known[1] === limit) return;
    this.known.delete(id);
    this.known.set(id, [used, limit]);
    while (this.known.size > 200) this.known.delete(this.known.keys().next().value);
    try { this.storage.setItem(SIZES, JSON.stringify([...this.known])); } catch { /* The meter works without it. */ }
  }
}

const TOGGLES = [
  ['pin', 'pinned', 'Pin', 'Keep this when the chat is compacted', 'p'],
  ['shorten', 'shortened', 'Shorten', 'Send a short version from now on', 's'],
  ['leave_out', 'left_out', 'Leave out once', 'Skip it in the next message only', 'd'],
];

const REFUSED = {
  session_busy: 'Wait for the run to finish.',
  session_not_loaded: 'This chat is not loaded. Open the tab again.',
  context_item_changed: 'The chat has moved on. The list is up to date now.',
  context_not_saved: 'Could not save the change.',
};

export class ContextView {
  /**
   * @param {{ root: HTMLElement, meter: HTMLElement, label: HTMLElement, sizes?: ContextSizes,
   *   api: () => any, live: () => Promise<boolean>, changed: () => void }} parts
   *   `live` loads the open chat when it was opened from history.
   */
  constructor({ root, meter, label, api, live, changed, sizes = new ContextSizes() }) {
    Object.assign(this, { root, meter, label, api, live, changed, sizes });
    this.reset(null);
    root.addEventListener('keydown', event => this.#keys(event));
  }

  reset(id) {
    this.id = id;
    this.view = null;
    this.open = null;
    this.all = false;
    this.past = [];
    this.error = '';
    this.loading = null;
    this.saving = false;
    this.seen = this.drawn = '';
  }

  /** @param {boolean} open whether the Context tab is on screen */
  renderMeter(session, open) {
    this.meter.hidden = !session;
    this.meter.setAttribute('aria-expanded', String(open));
    if (!session) return;
    if (session.context) this.sizes.set(session.id, session.context);
    const size = session.context ?? this.sizes.get(session.id);
    const percent = size ? share(size) : null;
    const text = percent == null ? '–' : percent + '%';
    if (this.label.textContent !== text) this.label.textContent = text;
    this.meter.querySelector('i').style.width = (percent ?? 0) + '%';
    this.meter.dataset.level = percent >= 90 ? 'full' : percent >= 75 ? 'high' : '';
    const title = size ? `${tokens(size.used)} of ${tokens(size.limit)} tokens used` : 'Shows after the first message';
    this.meter.title = title;
    this.meter.setAttribute('aria-label', `Context, ${size ? percent + '% used' : 'not measured yet'}. Show details`);
  }

  /** Reads the list again when the tab is on screen and something changed. */
  render(session, { visible, readOnly }) {
    if (session?.id !== this.id) this.reset(session?.id ?? null);
    if (!session || !visible) return;
    const busy = isRunning(session) ? 'run' : isCompacting(session) ? 'compact' : '';
    const seen = JSON.stringify([session.runId, session.context?.used, session.context?.limit, busy]);
    if (!readOnly && !this.loading && !this.saving && seen !== this.seen) {
      this.seen = seen;
      this.#load(session);
    }
    this.#draw({ busy, readOnly });
  }

  #load(session) {
    const id = session.id;
    this.loading = this.live().then(ok => ok ? this.api().context(id) : null).then(answer => {
      if (this.id !== id) return;
      this.loading = null;
      if (answer) this.#take(answer);
      else if (!this.view) this.error = 'This chat cannot be loaded right now.';
    }, error => {
      if (this.id !== id) return;
      this.loading = null;
      if (!this.view) this.error = REFUSED[error.code] ?? 'Could not read the context.';
    }).finally(() => this.changed());
  }

  #take(answer) {
    this.view = answer.context;
    this.error = '';
    if (!this.view.items.some(item => item.id === this.open)) this.open = null;
  }

  async #send(action, item, on, { undo = false } = {}) {
    if (this.saving) return;
    const id = this.id;
    this.saving = true;
    this.error = '';
    this.changed();
    try {
      const answer = await this.api().editContext(id, action, item, on);
      if (this.id !== id) return;
      this.#take(answer);
      if (action === 'compact') this.past = [];
      else if (action === 'restore') this.past = this.past.filter(change => change.item !== item);
      else if (undo) this.past.pop();
      else this.past.push({ action, item, on });
    } catch (error) {
      if (this.id !== id) return;
      this.error = REFUSED[error.code] ?? 'Not changed. Try again.';
      this.seen = '';
    } finally {
      if (this.id === id) this.saving = false;
      this.changed();
    }
  }

  #keys(event) {
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const rows = [...this.root.querySelectorAll('.ctx-row')];
    const at = rows.indexOf(document.activeElement);
    if (at < 0) return;
    const step = { ArrowDown: 1, ArrowUp: -1 }[event.key];
    if (step) {
      event.preventDefault();
      rows[at + step]?.focus();
      return;
    }
    const toggle = TOGGLES.find(([, , , , key]) => key === event.key.toLowerCase());
    const item = this.view?.items.find(entry => entry.id === rows[at].dataset.item);
    if (!toggle || !item || this.locked || (toggle[0] === 'shorten' && !item.can_shorten)) return;
    event.preventDefault();
    event.stopPropagation();
    this.#send(toggle[0], item.id, !item[toggle[1]]);
  }

  #draw({ busy, readOnly }) {
    this.locked = !!busy || readOnly || this.saving;
    const key = JSON.stringify([this.view, this.open, this.all, this.past.length, this.error, this.locked, busy, readOnly, !!this.loading]);
    if (key === this.drawn) return;
    this.drawn = key;
    const focused = this.root.contains(document.activeElement) ? document.activeElement.dataset.focus : null;
    const { view } = this;
    if (!view) {
      this.root.replaceChildren(el('p', this.error ? 'error' : 'meta', this.error ||
        (readOnly ? 'Open this chat where it runs to see its context.' : 'Reading the context…')));
      return;
    }
    const mark = (node, name) => { node.dataset.focus = name; return node; };
    const percent = share(view) + '%';
    const total = el('section');
    const sum = el('div', 'ctx-sum');
    sum.append(el('strong', '', tokens(view.used)), el('span', 'meta', `of ${tokens(view.limit)} tokens`), el('span', '', percent));
    const bar = el('span', 'ctx-bar big');
    const fill = el('i');
    fill.style.width = percent;
    bar.append(fill);
    const line = el('div', 'ctx-line');
    const compact = mark(button(busy === 'compact' ? 'Compacting…' : 'Compact now', () => this.#send('compact'), 'link-button'), 'compact');
    compact.disabled = this.locked;
    line.append(el('span', 'meta', view.compact_at && view.limit
      ? `Compacts by itself at ${Math.round(view.compact_at / view.limit * 100)}%` : 'Does not compact by itself'), compact);
    total.append(sum, bar, line);

    const chat = el('section');
    const list = el('ul', 'ctx-list');
    const rows = [...view.items];
    if (view.messages?.tokens) rows.push({ id: '', label: 'Messages and replies', tokens: view.messages.tokens, count: view.messages.count });
    rows.sort((a, b) => b.tokens - a.tokens);
    const some = this.all ? rows : rows.filter((item, i) => i < 8 || item.id === this.open || item.pinned || item.shortened || item.left_out);
    for (const item of some) list.append(this.#row(item, mark));
    const rest = rows.length - some.length;
    if (rest) {
      const more = el('li');
      more.append(mark(button(`Show ${rest} smaller`, () => { this.all = true; this.changed(); }, 'link-button'), 'all'));
      list.append(more);
    }
    chat.append(el('h2', 'label', 'In this chat'), rows.length ? list : el('p', 'meta', 'Nothing yet.'));

    const always = el('section');
    const fixed = el('ul', 'plain-list');
    for (const row of view.always) {
      const li = el('li');
      li.append(el('span', '', row.label), el('span', 'meta', tokens(row.tokens)));
      fixed.append(li);
    }
    always.append(el('h2', 'label', 'Always sent'), fixed);

    const foot = el('div', 'ctx-foot');
    foot.setAttribute('role', 'status');
    const note = this.error || (busy === 'run' ? 'You can change this when the run finishes'
      : busy === 'compact' ? 'Compacting the conversation…'
      : this.past.length ? `Next message sends ${tokens(view.used)}` : 'Changes apply to the next message');
    foot.append(el('span', this.error ? 'error' : '', note));
    if (this.past.length) {
      const undo = mark(button('Undo', () => {
        const last = this.past.at(-1);
        this.#send(last.action, last.item, !last.on, { undo: true });
      }, 'link-button'), 'undo');
      undo.disabled = this.locked;
      foot.append(undo);
    }
    this.root.replaceChildren(total, chat, always, foot);
    if (focused) [...this.root.querySelectorAll('[data-focus]')].find(node => node.dataset.focus === focused && !node.disabled)
      ?.focus({ preventScroll: true });
  }

  #row(item, mark) {
    const open = this.open === item.id;
    const li = el('li');
    li.dataset.open = String(open);
    li.dataset.out = String(!!item.left_out);
    const row = mark(button('', () => { this.open = open ? null : item.id; this.changed(); }, 'ctx-row'), 'row:' + item.id);
    row.dataset.item = item.id;
    row.setAttribute('aria-expanded', String(open));
    row.title = item.label;
    // Two rows can be about the same file, so the tool comes first.
    const name = el('span', 'ctx-name');
    if (item.id && item.kind !== 'message' && item.kind !== 'summary') name.append(el('span', 'meta', item.kind + ' '));
    name.append(item.label);
    const marker = el('span', 'marker', '>');
    marker.setAttribute('aria-hidden', 'true');
    row.append(marker, name,
      el('span', 'tag', item.left_out ? 'Left out once' : item.shortened ? 'Shortened' : item.pinned ? 'Pinned' : ''),
      el('span', 'size', tokens(item.tokens)));
    li.append(row);
    if (!open) return li;
    const more = el('div', 'ctx-more');
    if (!item.id) {
      more.append(el('span', 'meta', `${item.count} ${item.count === 1 ? 'message' : 'messages'}. Use Compact now to shorten them.`));
      li.append(more);
      return li;
    }
    more.append(el('span', 'meta', { message: 'A long message', summary: 'Stands in for older messages' }[item.kind] ?? 'Output of ' + item.kind));
    const actions = el('div', 'ctx-actions');
    for (const [action, field, label, title, key] of TOGGLES) {
      if (action === 'shorten' && !item.can_shorten) continue;
      const toggle = mark(button(label, () => this.#send(action, item.id, !item[field])), action + ':' + item.id);
      toggle.setAttribute('aria-pressed', String(!!item[field]));
      toggle.title = `${title} (${key.toUpperCase()} on the row)`;
      toggle.disabled = this.locked;
      actions.append(toggle);
    }
    if (item.restorable) {
      const restore = mark(button('Restore the originals', () => this.#send('restore', item.id)), 'restore:' + item.id);
      restore.disabled = this.locked;
      actions.append(restore);
    }
    more.append(actions);
    li.append(more);
    return li;
  }
}
