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

export function button(text, onClick, className = 'button') {
  const node = el('button', className, text);
  node.addEventListener('click', onClick);
  return node;
}

/** @typedef {Record<string, HTMLElement> & {
  notify: HTMLButtonElement, model: HTMLSelectElement, mode: HTMLSelectElement,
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
