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
