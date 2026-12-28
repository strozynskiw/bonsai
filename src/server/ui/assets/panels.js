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
  return { key, chat, canFocus, focused, sessions, context,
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

export function createPanels({ dialog, title, host, close: dismiss, panels, buttons, entry, shell, layout }) {
  let state, view, active = null, backdrop = false;
  const narrow = window.matchMedia('(max-width: 760px)');
  const wide = window.matchMedia('(min-width: 1160px)');
  wide.addEventListener('change', () => {
    if (active?.name === 'context' && state.chat && active.docked !== wide.matches) close();
  });
  document.addEventListener('keydown', event => {
    if (event.key === 'Escape' && active?.docked && !event.defaultPrevented &&
        !document.querySelector('dialog:modal')) close();
  });
  for (const [name, button] of Object.entries(buttons)) button.addEventListener('click', () => open(name));
  narrow.addEventListener('change', () => sync(view));
  dismiss.addEventListener('click', () => close());
  dialog.addEventListener('cancel', (event) => { event.preventDefault(); close(); });
  dialog.addEventListener('close', () => { if (!dialog.open) close(); });
  dialog.addEventListener('keydown', containFocus);
  // Dragging a selection out of the panel must not dismiss it.
  dialog.addEventListener('pointerdown', (event) => { backdrop = outside(event); });
  dialog.addEventListener('click', (event) => {
    if (backdrop && outside(event)) close();
    backdrop = false;
  });

  function sync(nextView) {
    view = nextView;
    const next = panelState(state, view, { sessions: narrow.matches });
    shell.classList.toggle('focused', next.focused);
    layout.hidden = !next.canFocus;
    layout.setAttribute('aria-pressed', String(next.focused));
    layout.title = next.focused ? 'Exit focus mode' : 'Enter focus mode';
    buttons.sessions.hidden = !next.sessions;
    buttons.context.hidden = !next.chat;
    if (active && next.active !== active.name) {
      close(state.key === next.key);
    }
    state = next;
  }

  function open(name, origin = buttons[name]) {
    if (state[name] !== true) return;
    if (active?.name === name) { focus(); return; }
    close(false);
    const panel = panels[name];
    const marker = document.createComment(name);
    panel.before(marker);
    // Review and Plan already use the full width. Their meter opens a
    // modal so inspecting context never displaces a diff or plan draft.
    const docked = name === 'context' && state.chat && wide.matches;
    active = { name, panel, marker, docked, origin };
    state.active = name;
    title.textContent = name === 'sessions' ? 'Sessions' : 'Run details';
    dialog.dataset.panel = name;
    buttons[name].setAttribute('aria-expanded', 'true');
    host.append(panel);
    host.scrollTop = 0;
    if (docked) {
      shell.classList.add('docked');
      dialog.show();
    } else dialog.showModal();
    focus();
  }

  function focus() {
    if (!active) return;
    (active.name === 'sessions' ? entry() : title).focus({ preventScroll: true });
  }

  function close(restoreFocus = true) {
    if (!active) return;
    const { name, marker, panel, origin } = active;
    active = null;
    state.active = null;
    dialog.close();
    shell.classList.remove('docked');
    marker.replaceWith(panel);
    buttons[name].setAttribute('aria-expanded', 'false');
    if (restoreFocus) {
      const target = origin.getClientRects().length ? origin : buttons[name];
      target.focus({ preventScroll: true });
    }
  }

  function outside(event) {
    if (event.target !== dialog) return false;
    const box = dialog.getBoundingClientRect();
    return event.clientX < box.left || event.clientX > box.right || event.clientY < box.top || event.clientY > box.bottom;
  }

  function containFocus(event) {
    if (active?.docked || event.key !== 'Tab' || event.altKey || event.ctrlKey || event.metaKey) return;
    // Closed details can retain client rects for buttons that cannot take focus.
    const controls = [...dialog.querySelectorAll('a[href], button, input, textarea, select, summary, [tabindex]')]
      .filter(node => node.tabIndex >= 0 && !node.disabled && (node.checkVisibility?.() ?? node.getClientRects().length));
    const first = controls[0], last = controls.at(-1);
    const target = document.activeElement;
    if (first && (event.shiftKey ? target === first || target === title : target === last)) {
      event.preventDefault();
      (event.shiftKey ? last : first).focus();
    }
  }

  sync({ surface: 'connect', sessionId: null });
  return {
    dialog, host, layout, narrow, sync, open, close, focus,
    contains: node => [...Object.values(buttons), ...Object.values(panels)].some(el => el.contains(node)),
    get active() { return active; },
    get state() { return state; },
    get isOpen() { return !!active && !active.docked; },
  };
}
