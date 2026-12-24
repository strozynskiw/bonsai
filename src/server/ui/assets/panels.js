// Responsive side panels (SPEC §5.2). The same live nodes move into a native
// modal on narrow screens and return to their original place when it closes.

/** A drawer cannot outlive its session/view or replace an inline panel. */
export function panelState(previous, view, narrow) {
  const key = `${view.surface}:${view.sessionId ?? ''}:${!!view.focused}`;
  const chat = view.surface === 'console' && view.sessionId != null;
  const canFocus = chat && !narrow.sessions;
  const focused = canFocus && !!view.focused;
  const sessions = focused || (narrow.sessions && view.surface !== 'connect');
  const context = view.sessionId != null && ['console', 'plan', 'review'].includes(view.surface);
  const available = { sessions, context };
  return { key, chat, canFocus, focused, ...available,
    active: previous?.key === key && available[previous.active] === true ? previous.active : null };
}

/** Resize the desktop sidebar without taking the chat out of the tab order. */
export function wireDivider(shell, handle) {
  const key = 'bonsai.sidebar.width';
  function resize(value) {
    const width = Math.min(400, Math.max(224, Math.round(value)));
    handle.setAttribute('aria-valuenow', String(width));
    shell.style.setProperty('--sidebar-width', width + 'px');
  }
  function save() {
    try { localStorage.setItem(key, handle.getAttribute('aria-valuenow')); } catch {}
  }
  try { resize(Number(localStorage.getItem(key)) || 264); } catch {}
  handle.onpointerdown = e => { if (!e.button) handle.setPointerCapture(e.pointerId); };
  handle.onpointermove = e => { if (handle.hasPointerCapture(e.pointerId)) resize(e.clientX); };
  handle.onlostpointercapture = save;
  handle.ondblclick = () => { resize(264); save(); };
  handle.onkeydown = e => {
    const step = {ArrowLeft:-16, ArrowRight:16, Home:-400, End:400}[e.key];
    if (!step) return;
    e.preventDefault();
    resize(Number(handle.getAttribute('aria-valuenow')) + step);
    save();
  };
}

export class ResponsivePanels {
  constructor({ dialog, title, host, close, panels, buttons, filter, shell, layout }) {
    Object.assign(this, { dialog, title, host, panels, buttons, filter, shell, layout });
    this.media = {
      sessions: window.matchMedia('(max-width: 760px)'),
    };
    this.wide = window.matchMedia('(min-width: 1160px)');
    this.wide.addEventListener('change', () => {
      if (this.active?.name === 'context' && this.state.chat) this.close();
    });
    document.addEventListener('keydown', event => {
      if (event.key === 'Escape' && this.active?.docked && !event.defaultPrevented &&
          !document.querySelector('dialog:modal')) this.close();
    });
    this.view = { surface: 'connect', sessionId: null };
    this.active = null;
    for (const [name, button] of Object.entries(buttons)) button.addEventListener('click', () => this.open(name));
    for (const query of Object.values(this.media)) query.addEventListener('change', () => this.sync(this.view));
    close.addEventListener('click', () => this.close());
    dialog.addEventListener('cancel', (event) => { event.preventDefault(); this.close(); });
    dialog.addEventListener('close', () => { if (!dialog.open) this.close(); });
    dialog.addEventListener('keydown', (event) => this.containFocus(event));
    // Dragging a selection out of the panel must not dismiss it.
    dialog.addEventListener('pointerdown', (event) => { this.backdrop = this.outside(event); });
    dialog.addEventListener('click', (event) => {
      if (this.backdrop && this.outside(event)) this.close();
      this.backdrop = false;
    });
    this.sync(this.view);
  }

  get isOpen() { return !!this.active && !this.active.docked; }

  sync(view) {
    this.view = view;
    const next = panelState(this.state, view, {
      sessions: this.media.sessions.matches,
    });
    this.shell.classList.toggle('focused', next.focused);
    this.layout.hidden = !next.canFocus;
    this.layout.setAttribute('aria-pressed', String(next.focused));
    this.layout.title = next.focused ? 'Exit focus mode' : 'Enter focus mode';
    this.buttons.sessions.hidden = !next.sessions;
    this.buttons.context.hidden = !next.chat;
    if (this.active && next.active !== this.active.name) {
      this.close({ restoreFocus: this.state.key === next.key });
    }
    this.state = next;
  }

  open(name, origin = this.buttons[name]) {
    if (this.state[name] !== true) return;
    if (this.active?.name === name) { this.focus(); return; }
    this.close({ restoreFocus: false });
    const panel = this.panels[name];
    const marker = document.createComment(`${name} panel`);
    panel.before(marker);
    // Review and Plan already use the full width. Their meter opens a
    // modal so inspecting context never displaces a diff or plan draft.
    const docked = name === 'context' && this.state.chat && this.wide.matches;
    this.active = { name, panel, marker, docked, origin };
    this.state.active = name;
    this.title.textContent = name === 'sessions' ? 'Sessions' : 'Run details';
    this.dialog.dataset.panel = name;
    this.buttons[name].setAttribute('aria-expanded', 'true');
    this.host.append(panel);
    this.host.scrollTop = 0;
    if (docked) {
      this.shell.classList.add('docked');
      this.dialog.show();
    } else this.dialog.showModal();
    this.focus();
  }

  focus() {
    if (!this.active) return;
    (this.active.name === 'sessions' ? this.filter : this.title).focus({ preventScroll: true });
  }

  close({ restoreFocus = true } = {}) {
    const active = this.active;
    if (!active) return;
    this.active = null;
    this.state.active = null;
    if (this.dialog.open) this.dialog.close();
    this.shell.classList.remove('docked');
    active.marker.replaceWith(active.panel);
    this.buttons[active.name].setAttribute('aria-expanded', 'false');
    if (restoreFocus) {
      const target = active.origin.getClientRects().length ? active.origin : this.buttons[active.name];
      target.focus({ preventScroll: true });
    }
  }

  outside(event) {
    if (event.target !== this.dialog) return false;
    const box = this.dialog.getBoundingClientRect();
    return event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom;
  }

  containFocus(event) {
    if (this.active?.docked || event.key !== 'Tab' || event.altKey || event.ctrlKey || event.metaKey) return;
    const controls = [...this.dialog.querySelectorAll('a[href], button, input, textarea, select, summary, [tabindex]')]
      .filter(node => node.tabIndex >= 0 && !node.disabled && node.getClientRects().length);
    const first = controls[0];
    const last = controls.at(-1);
    if (!first) return;
    const active = document.activeElement;
    if (event.shiftKey && (active === first || active === this.title)) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && active === last) {
      event.preventDefault();
      first.focus();
    }
  }
}
