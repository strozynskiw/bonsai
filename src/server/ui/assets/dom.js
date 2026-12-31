import { desktop } from './notify.js';

// Signing in never grants trust. Direct the operator to the local decision.
export const TRUST_HINT = desktop?.reviewTrust
  ? 'Open Settings → Project → Manage workspace trust…'
  : 'In the project folder, run bonsai trust in a terminal, then retry.';

export function plural(n, noun) {
  return n + ' ' + (n === 1 ? noun : noun.replace(/y$/, 'ie') + 's');
}

/** Each draft owner can independently request the browser's leave warning. */
export function leaveGuard() {
  let active = false;
  const warn = event => {
    event.preventDefault();
    event.returnValue = true;
  };
  return count => {
    if (active === !!count) return;
    active = !!count;
    if (active) window.addEventListener('beforeunload', warn);
    else window.removeEventListener('beforeunload', warn);
  };
}

/** @param {string} tag @param {string} [className] @param {string} [text] */
export function el(tag, className, text) {
  const node = document.createElement(tag);
  // Only explicit submit controls should send a surrounding form.
  if (tag === 'button') node.type = 'button';
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

/** Preserve the caller's layout and announce later updates to this element.
 * @param {'status'|'alert'} role @param {string} tag
 * @param {string} className @param {string} [text] */
export function liveRegion(role, tag, className, text) {
  const node = el(tag, className, text);
  node.setAttribute('role', role);
  return node;
}

export function button(text, onClick, className = 'button') {
  const node = el('button', className, text);
  node.addEventListener('click', onClick);
  return node;
}

/** The one way out of a page: top left, the same everywhere. */
export function backButton(onClick, title = 'Back to chat') {
  const node = button('', onClick, 'back-button');
  node.append('←', el('span', '', ' Back'));
  node.title = title;
  return node;
}

/** A settings page starts with its name, its main action and one line about it. */
export function pageHead(title, about, action) {
  const head = el('div', 'settings-section-head');
  head.append(el('h2', '', title), ...(action ? [action] : []), el('p', 'meta', about));
  return head;
}

/** Display labels are separate from submitted values and optional help. */
export function selectField(choices, label, style) {
  const select = /** @type {HTMLSelectElement} */ (el('select', style));
  if (label) select.setAttribute('aria-label', label);
  for (const [value, text, help] of choices) {
    const option = /** @type {HTMLOptionElement} */ (el('option', '', text));
    option.value = String(value);
    if (help) option.title = help;
    select.append(option);
  }
  return select;
}

export function glyph(path) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('class', 'glyph');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('viewBox', '0 0 24 24');
  const line = document.createElementNS(ns, 'path');
  line.setAttribute('d', path);
  svg.append(line);
  return svg;
}

/** A row of choices with one pressed. The arrow keys move along it.
 * @param {[any, string, boolean?][]} choices value, text, and whether it is off */
export function segments(label, choices, value, changed) {
  const group = el('div', 'segmented');
  group.setAttribute('role', 'group');
  group.setAttribute('aria-label', label);
  for (const [id, text, disabled] of choices) {
    const pick = button(text, () => {
      for (const other of group.children) other.setAttribute('aria-pressed', String(other === pick));
      changed(id);
    }, '');
    pick.disabled = !!disabled;
    pick.setAttribute('aria-pressed', String(id === value));
    group.append(pick);
  }
  group.addEventListener('keydown', event => {
    const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
    if (!step) return;
    event.preventDefault();
    const next = group.children[[...group.children].indexOf(document.activeElement) + step];
    next?.focus();
    next?.click();
  });
  return group;
}

/** Local keyboard navigation leaves modifiers and text composition alone. */
export function navigationKey(event) {
  if (event.isComposing || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
  return event.key;
}

export function verticalStep(key) {
  return key === 'ArrowDown' ? 1 : key === 'ArrowUp' ? -1 : 0;
}

// The desktop bridge can add actions after startup. Resolve the visible
// buttons when moving focus so a hidden action is never a keyboard stop.
export function wireOptions(trigger, list) {
  function show(open) {
    list.hidden = !open;
    trigger.setAttribute('aria-expanded', String(open));
  }
  function move(step) {
    show(true);
    const items = [...list.querySelectorAll('button:enabled')].filter(b => b.getClientRects().length);
    const index = items.indexOf(document.activeElement);
    const next = index < 0 && step < 0 ? -1 : (index + step) % items.length;
    items.at(next)?.focus();
  }
  trigger.onkeydown = list.onkeydown = e => {
    if (e.defaultPrevented) return;
    const key = navigationKey(e);
    const step = verticalStep(key);
    if (key === 'Escape' && !list.hidden) {
      show(false);
      trigger.focus();
    } else if (step) move(step);
    else return;
    e.preventDefault();
  };
  trigger.onclick = () => list.hidden ? move(1) : show(false);
  list.onclick = e => { if (e.target.closest('button')) show(false); };
  function outside(e) {
    if (!list.hidden && !list.contains(e.target) && !trigger.contains(e.target)) show(false);
  }
  document.addEventListener('pointerdown', outside);
  document.addEventListener('focusin', outside);
}

/** @typedef {Record<string, HTMLElement> & {
  model: HTMLButtonElement, mode: HTMLSelectElement,
  filter: HTMLInputElement, composer: HTMLFormElement, message: HTMLTextAreaElement,
  stop: HTMLButtonElement, send: HTMLButtonElement, goalEditor: HTMLFormElement,
  goalObjective: HTMLTextAreaElement, connect: HTMLDialogElement, confirm: HTMLDialogElement,
  connectForm: HTMLFormElement, token: HTMLInputElement
}} ShellElements */

/**
 * Bind the static shell once, before rendering any session content.
 * Each hyphenated ID maps to camelCase (jump-latest becomes jumpLatest).
 * @param {Document} root
 */
export function shellElements(root) {
  const nodes = Object.fromEntries(Array.from(root.querySelectorAll('[id]'), node =>
    [node.id.replace(/-([a-z])/g, (_, c) => c.toUpperCase()), node]));
  // Only names that differ from the markup need an explicit binding.
  return /** @type {ShellElements} */ ({
    ...nodes,
    shell: root.querySelector('.shell'),
    title: nodes.sessionTitle,
    detail: nodes.sessionDetail,
    project: nodes.projectName,
    library: nodes.planLibrary,
    hint: nodes.composerHint,
    attach: nodes.attachImage,
  });
}
