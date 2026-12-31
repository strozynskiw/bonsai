// What the next message sends: the header meter and the Context tab.
import { button, el, segments, liveRegion, verticalStep } from './dom.js';
import { isCompacting, isRunning } from './store.js';
import { relative } from './view.js';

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

/** The last known size of each chat, so history has a meter before loading.
 * The usage and its model stay on this device. */
export class ContextSizes {
  constructor(storage = globalThis.localStorage) {
    this.storage = storage;
    try { this.known = new Map(JSON.parse(storage.getItem(SIZES)) ?? []); } catch { this.known = new Map(); }
  }

  get(id, model) {
    const [used, limit, measured] = this.known.get(id) ?? [];
    return limit > 0 && (measured ?? null) === (model ?? null) ? { used, limit } : null;
  }

  set(id, { used, limit }, model = null) {
    const known = this.known.get(id);
    if (known?.[0] === used && known[1] === limit && (known[2] ?? null) === model) return;
    this.known.delete(id);
    this.known.set(id, [used, limit, model]);
    while (this.known.size > 200) this.known.delete(this.known.keys().next().value);
    try { this.storage.setItem(SIZES, JSON.stringify([...this.known])); } catch { /* The meter works without it. */ }
  }
}

/** The sizes a model can be held to and what the picked one means.
 * `changed` gets tokens, 0 for automatic, or null while a typed size is not usable. */
export function sizePicker({ window, minimum, maximum, choices }, used, changed) {
  const note = el('span');
  const say = ({ note: text, caution, compact_at: fits }) => {
    const over = used >= fits;
    note.className = over || caution ? 'warn' : 'meta';
    note.textContent = over ? 'compacts this chat first' : text;
  };
  const now = choices.find(pick => pick.chosen);
  const group = segments('Context size', choices.map(pick => [pick, pick.label]), now, pick => {
    other.value = '';
    say(pick);
    changed(pick.tokens ?? 0);
  });
  const other = el('input');
  other.type = 'number';
  other.min = minimum / 1000;
  if (maximum) other.max = maximum / 1000;
  other.placeholder = 'Custom';
  other.setAttribute('aria-label', 'Another size, in thousands of tokens');
  other.oninput = () => {
    for (const pick of group.children) pick.setAttribute('aria-pressed', 'false');
    const size = other.value && other.checkValidity() ? other.value * 1000 : null;
    say({
      note: size ? '' : `${tokens(minimum)} ${maximum ? 'to ' + tokens(maximum) : 'or more'}`,
      // The same share of the window as the size in use.
      compact_at: size ? size * now.compact_at / window : NaN,
    });
    changed(size);
  };
  // The unit stays in view while a number is typed.
  const custom = el('label', 'custom-size');
  custom.append(other, 'k tokens');
  say(now);
  return [group, custom, note];
}

/** Action, the state it sets, what the row accepts, labels to set and clear
 * it, the tag on a row, the key, and what it does. */
const TOGGLES = [
  ['leave_out', 'left_out', 'can_leave_out', 'Leave out once', 'Send again', 'left out', 'd', 'Skipped in the next message only'],
  ['shorten', 'shortened', 'can_shorten', 'Shorten', 'Send in full', 'shortened', 's', 'Replaced by a short note from now on'],
  ['pin', 'pinned', 'can_pin', 'Keep', 'Stop keeping', 'kept', 'p', 'Stays when the chat is compacted'],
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
   *   api: () => any, live: () => Promise<boolean>, changed: () => void, resize: (size: number) => Promise<void> }} parts
   *   `live` loads the open chat when it was opened from history.
   */
  constructor({ root, meter, label, api, live, changed, resize, sizes = new ContextSizes() }) {
    Object.assign(this, { root, meter, label, api, live, changed, resize, sizes });
    this.reset(null);
    root.addEventListener('keydown', event => this.#keys(event));
  }

  reset(id) {
    this.id = id;
    this.view = null;
    this.open = new Set();
    this.ticked = new Set();
    this.past = [];
    this.error = '';
    this.loading = null;
    this.saving = false;
    this.seen = this.drawn = '';
  }

  /** @param {boolean} open whether the Context tab is on screen */
  renderMeter(session, open, summary, groups) {
    this.meter.hidden = !session;
    this.meter.setAttribute('aria-expanded', String(open));
    const provider = summary?.provider_id, model = summary?.model_choice || summary?.model;
    this.model = session && provider && model ? JSON.stringify([provider, model]) : null;
    if (!session) return;
    // A stored session has no runtime usage, and reading the meter must not
    // attach one. The word Context stands in for the unknown share.
    const spec = !session.context && this.model && groups?.find(g => g.provider_id === provider)
      ?.capabilities?.[model];
    const limit = spec?.sizes?.window ?? spec?.context;
    const cached = this.model ? this.sizes.get(session.id, this.model) : null;
    const size = session.context ?? (!limit || cached?.limit === limit ? cached : null);
    if (session.context && this.model) this.sizes.set(session.id, session.context, this.model);
    const percent = size ? share(size) : null;
    const text = size ? percent + '%' : '';
    if (this.label.textContent !== text) this.label.textContent = text;
    this.meter.querySelector('i').style.width = (percent ?? 0) + '%';
    this.meter.dataset.level = percent >= 90 ? 'full' : percent >= 75 ? 'high' : '';
    this.meter.title = size ? `${tokens(size.used)} of ${tokens(size.limit)} tokens used`
      : 'Usage not known yet' + (limit ? ` · ${tokens(limit)} token window` : '');
    this.meter.setAttribute('aria-label', `Context, ${size ? text + ' used' : this.meter.title.toLowerCase()}. Show details`);
  }

  /** Reads the list again when the tab is on screen and something changed. */
  render(session, { visible, readOnly }) {
    if (session?.id !== this.id) this.reset(session?.id ?? null);
    if (!session || !visible) return;
    const busy = isRunning(session) ? 'run' : isCompacting(session) ? 'compact' : '';
    const seen = JSON.stringify([session.runId, this.model, session.context?.used, session.context?.limit, busy]);
    if (!readOnly && !this.loading && !this.saving && seen !== this.seen) {
      this.seen = seen;
      this.#load(session);
    }
    this.#draw({ busy, readOnly });
  }

  #load(session) {
    const id = session.id, model = this.model;
    this.loading = this.live().then(ok => ok ? this.api().context(id) : null).then(answer => {
      if (this.id !== id) return;
      this.loading = null;
      if (model !== this.model) return;
      if (answer) this.#take(answer);
      else if (!this.view) this.error = 'This chat cannot be loaded right now.';
    }, error => {
      if (this.id !== id) return;
      this.loading = null;
      if (model === this.model && !this.view) this.error = REFUSED[error.code] ?? 'Could not read the context.';
    }).finally(() => this.changed());
  }

  get items() { return this.view?.categories.flatMap(group => group.items) ?? []; }

  #take(answer) {
    this.view = answer.context;
    if (this.model) this.sizes.set(this.id, this.view, this.model);
    this.error = '';
    const known = new Set(this.items.map(item => item.id));
    this.ticked = new Set([...this.ticked].filter(id => known.has(id)));
  }

  async #send(action, items, on, { undo = false } = {}) {
    if (this.locked || this.saving) return;
    const id = this.id, model = this.model;
    this.saving = true;
    this.error = '';
    this.changed();
    try {
      const answer = await this.api().editContext(id, action, items, on);
      if (this.id !== id || this.model !== model) return;
      const before = this.view.used;
      this.ticked.clear();
      this.#take(answer);
      if (undo) this.past.pop();
      else if (on == null) this.past = [];
      else if (answer.changed.length) {
        this.past.push({ action, items: answer.changed, on, freed: before - this.view.used });
      }
    } catch (error) {
      if (this.id !== id || this.model !== model) return;
      this.error = REFUSED[error.code] ?? 'Not changed. Try again.';
      this.seen = '';
    } finally {
      if (this.id === id) this.saving = false;
      this.changed();
    }
  }

  /** What a toggle would do to these rows: set it, or clear it when every row
   * that accepts it already has it. */
  #plan([action, field, can], items) {
    const open = items.filter(item => item[can]);
    const left = open.filter(item => !item[field]);
    return { action, on: left.length > 0, items: left.length ? left : open };
  }

  #keys(event) {
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const rows = [...this.root.querySelectorAll('.ctx-row')];
    const at = rows.indexOf(document.activeElement);
    if (at < 0) return;
    const step = verticalStep(event.key);
    const toggle = TOGGLES.find(entry => entry[6] === event.key.toLowerCase());
    if (!step && !toggle) return;
    if (step) {
      event.preventDefault();
      return rows[at + step]?.focus();
    }
    const items = this.items.filter(item => this.ticked.size ? this.ticked.has(item.id) : item.id === rows[at].dataset.item);
    const plan = this.#plan(toggle, items);
    if (!plan.items.length) return;
    event.preventDefault();
    event.stopPropagation();
    this.#send(plan.action, plan.items.map(item => item.id), plan.on);
  }

  #draw({ busy, readOnly }) {
    this.locked = !!busy || readOnly || this.saving;
    const key = JSON.stringify([this.view, [...this.open], [...this.ticked], this.past.length, this.error, this.locked, busy, readOnly, !!this.loading]);
    if (key === this.drawn) return;
    this.drawn = key;
    const focused = this.root.contains(document.activeElement) ? document.activeElement.dataset.focus : null;
    const { view } = this;
    if (!view) {
      this.root.replaceChildren(el('p', this.error ? 'error' : 'meta', this.error ||
        (readOnly ? 'Open this chat where it runs to see its context.' : 'Reading the context…')));
      return;
    }
    const act = (label, name, run, className) => {
      const node = button(label, run, className);
      node.dataset.focus = name;
      node.disabled = this.locked;
      return node;
    };
    const part = n => {
      const percent = n / view.limit * 100;
      return !view.limit ? '' : percent && percent < 1 ? '<1%' : Math.round(percent) + '%';
    };

    const total = el('section');
    const sum = el('div', 'ctx-line');
    sum.append(el('strong', '', `${share(view)}% used`), el('span', 'meta', `~${tokens(view.used)} of ${tokens(view.limit)} tokens`));
    const bar = el('span', 'ctx-bar big');
    for (const group of view.categories) {
      const fill = el('i');
      fill.dataset.cat = group.id;
      fill.style.flexGrow = group.tokens;
      bar.append(fill);
    }
    const free = Math.max(0, view.limit - view.used);
    const rest = el('i');
    rest.style.flexGrow = free;
    bar.append(rest);
    const room = view.compact_at - view.used;
    const ago = view.compacted_at_ms && relative(Date.now() - view.compacted_at_ms);
    const line = el('div', 'ctx-line meta');
    line.append(el('span', '', !view.compact_at ? 'Does not compact by itself'
      : room > 0 ? `${tokens(room)} left until automatic compaction` : 'Compacts before the next message'));
    if (ago) line.append(el('span', '', ago === 'now' ? 'Compacted just now' : `Compacted ${ago} ago`));
    total.append(sum, bar, line);
    if (view.sizes) {
      const open = this.open.has('size');
      const { label, tokens: size } = view.sizes.choices.find(pick => pick.chosen);
      const pick = act(`${label}${size ? '' : ', ' + tokens(view.sizes.window)} ${open ? '⌃' : '⌄'}`, 'size', () => {
        if (!this.open.delete('size')) this.open.add('size');
        this.changed();
      }, 'link-button');
      pick.setAttribute('aria-expanded', String(open));
      const row = el('div', 'ctx-line meta');
      row.append('Context size', pick);
      total.append(row);
      if (open) {
        let next = null;
        const use = act('Use this size', 'resize', () => { this.open.delete('size'); this.resize(next); });
        use.disabled = true;
        const box = el('div', 'ctx-size');
        box.append(...sizePicker(view.sizes, view.used, size => { next = size; use.disabled = this.locked || size == null; }), use);
        total.append(box);
      }
    }
    if (view.hint) {
      const hint = el('div', 'ctx-line ctx-hint');
      hint.append(el('span', '', view.hint.text));
      if (view.hint.items.length) {
        hint.append(act('Show them', 'hint', () => {
          for (const group of view.categories) {
            if (group.items.some(item => view.hint.items.includes(item.id))) this.open.add(group.id);
          }
          this.ticked = new Set(view.hint.items);
          this.changed();
        }, 'link-button'));
      }
      total.append(hint);
    }

    const list = el('ul', 'ctx-list');
    const row = (id, name, size, percent, inside) => {
      const li = el('li');
      const open = this.open.has(id);
      const head = el(inside ? 'button' : 'div', 'ctx-row');
      const mark = el('span', 'marker', inside ? open ? '⌄' : '›' : '');
      mark.setAttribute('aria-hidden', 'true');
      const dot = el('i', 'ctx-dot');
      dot.dataset.cat = id;
      head.append(mark, dot, el('span', 'ctx-name', name), el('span', 'size', size), el('span', 'size part', percent));
      li.append(head);
      if (inside) {
        head.dataset.focus = 'group:' + id;
        head.setAttribute('aria-expanded', String(open));
        head.onclick = () => { if (!this.open.delete(id)) this.open.add(id); this.changed(); };
        if (open) li.append(...inside());
      }
      list.append(li);
    };
    for (const group of view.categories) {
      row(group.id, group.label, tokens(group.tokens), part(group.tokens), () => {
        const items = el('ul', 'ctx-list');
        for (const item of group.items) items.append(this.#item(item));
        const { count, tokens: small } = group.smaller;
        if (count) {
          const li = el('li', 'ctx-row meta');
          li.append(el('span', 'ctx-name', `${count} smaller`), el('span', 'size', tokens(small)));
          items.append(li);
        }
        return [el('p', 'meta ctx-about', group.about), items];
      });
    }
    if (view.on_demand.length) {
      row('on_demand', `${view.on_demand.length} more tools, sent when needed`, '—', '',
        () => [el('p', 'meta ctx-about', view.on_demand.join(', '))]);
    }
    row('free', 'Free space', tokens(free), part(free));

    const details = el('details', 'ctx-details meta');
    details.open = this.open.has('details');
    details.ontoggle = () => details.open ? this.open.add('details') : this.open.delete('details');
    const summary = el('summary', '', 'Details');
    summary.dataset.focus = 'details';
    details.append(summary, ...view.details.map(text => el('p', '', text)));

    const foot = el('div', 'ctx-foot');
    const note = liveRegion('status', 'span');
    const actions = el('div', 'ctx-actions');
    foot.append(note, actions);
    const chosen = this.items.filter(item => this.ticked.has(item.id));
    if (chosen.length && !this.error && !busy) {
      const plans = TOGGLES.map(toggle => [toggle, this.#plan(toggle, chosen)]).filter(([, plan]) => plan.items.length);
      const saves = plans.filter(([, plan]) => plan.on && plan.action !== 'pin')
        .map(([, plan]) => plan.items.reduce((all, item) => all + item.tokens, 0));
      const freed = Math.max(0, ...saves);
      note.append(`${chosen.length} selected`);
      if (freed) note.append(`, frees up to ${tokens(freed)}`, el('br'),
        el('span', 'meta', `${share(view)}% becomes ${share({ used: view.used - freed, limit: view.limit })}%`));
      for (const [[action, , , set, clear, , letter, about], plan] of plans) {
        const node = act(plan.on ? set : clear, action, () => this.#send(action, plan.items.map(item => item.id), plan.on));
        node.title = `${about} (${letter.toUpperCase()})`;
        actions.append(node);
      }
      const back = chosen.filter(item => item.restorable);
      if (back.length) actions.append(act('Restore the originals', 'restore', () => this.#send('restore', back.map(item => item.id))));
    } else {
      const last = this.past.at(-1);
      note.className = this.error ? 'error' : 'meta';
      note.textContent = this.error || (busy === 'run' ? 'You can change this when the run finishes'
        : busy ? 'Compacting the conversation…'
        : last?.freed > 0 ? `Freed about ${tokens(last.freed)}` : last ? 'Changed' : 'Tick items to free space');
      if (last) actions.append(act('Undo', 'undo', () => this.#send(last.action, last.items, !last.on, { undo: true })));
      const compact = act(busy === 'compact' ? 'Compacting…' : 'Compact now', 'compact', () => this.#send('compact'), 'button primary');
      compact.title = 'Older messages become a short summary';
      actions.append(compact);
    }
    this.root.replaceChildren(total, list, details, foot);
    if (focused) {
      const again = [...this.root.querySelectorAll('[data-focus]')].filter(node => !node.disabled);
      (again.find(node => node.dataset.focus === focused) ?? again.find(node => node.dataset.focus === 'undo'))
        ?.focus({ preventScroll: true });
    }
  }

  #item(item) {
    const li = el('li');
    const usable = item.restorable || TOGGLES.some(([, , can]) => item[can]);
    const row = el(usable ? 'button' : 'div', 'ctx-row');
    if (usable) {
      const on = this.ticked.has(item.id);
      row.dataset.focus = 'item:' + item.id;
      row.dataset.item = item.id;
      row.setAttribute('role', 'checkbox');
      row.setAttribute('aria-checked', String(on));
      row.onclick = () => { if (!this.ticked.delete(item.id)) this.ticked.add(item.id); this.changed(); };
      row.append(el('i', 'ctx-tick', on ? '✓' : ''));
    }
    row.dataset.out = String(item.left_out);
    row.title = item.label;
    const name = el('span', 'ctx-name');
    if (item.kind && item.kind !== item.label) name.append(el('span', 'meta', item.kind + ' '));
    name.append(item.label);
    row.append(name, el('span', 'tag', TOGGLES.filter(entry => item[entry[1]]).map(entry => entry[5]).join(', ')),
      el('span', 'size', tokens(item.tokens)));
    li.append(row);
    return li;
  }
}
