// Safe markdown subset rendered straight to DOM nodes. Model and tool text is
// untrusted: nothing here ever assigns innerHTML, so markup in the input stays
// text. Supported: paragraphs, fenced code, inline code, bold, italic,
// bullet and numbered lists, and links shown as text plus their domain.
//
// Text is cut into blocks at blank lines outside code fences. Appending text
// only ever changes the last block, so a streaming reply re-renders its tail
// and leaves finished blocks alone (SPEC §7.1).

// An info string never holds a backtick, so ```x``` on one line is inline.
const FENCE_OPEN = /^\s{0,3}`{3,}[^`]*$/;
const FENCE_CLOSE = /^\s{0,3}`{3,}\s*$/;
const LIST_ITEM = /^\s*([-*]|\d+\.)\s+/;

/**
 * Splits markdown into independently renderable block sources.
 * @param {string} source
 * @returns {string[]}
 */
export function markdownBlocks(source) {
  const lines = source.replace(/\r\n?/g, '\n').split('\n');
  const blocks = [];
  let current = [];
  let fenced = false;
  for (const line of lines) {
    if (fenced) {
      current.push(line);
      if (FENCE_CLOSE.test(line)) fenced = false;
      continue;
    }
    if (line.trim() === '') {
      if (current.length) blocks.push(current.join('\n'));
      current = [];
      continue;
    }
    if (FENCE_OPEN.test(line)) fenced = true;
    current.push(line);
  }
  if (current.length) blocks.push(current.join('\n'));
  return blocks;
}

/**
 * @param {string} source
 * @returns {DocumentFragment}
 */
export function renderMarkdown(source) {
  const out = document.createDocumentFragment();
  for (const block of markdownBlocks(source)) out.append(renderBlock(block));
  return out;
}

/**
 * Brings `container` in line with `source`, rebuilding only the blocks that
 * changed since the last call on the same container.
 * @param {HTMLElement} container
 * @param {string} source
 */
export function patchMarkdown(container, source) {
  /** @type {{src: string, nodes: ChildNode[]}[]} */
  const old = /** @type {any} */ (container).mdBlocks ?? [];
  const blocks = markdownBlocks(source);
  let same = 0;
  while (same < old.length && same < blocks.length && old[same].src === blocks[same]) same += 1;
  for (const stale of old.slice(same)) for (const node of stale.nodes) node.remove();
  const next = old.slice(0, same);
  for (const src of blocks.slice(same)) {
    const fragment = renderBlock(src);
    const nodes = [...fragment.childNodes];
    container.append(fragment);
    next.push({ src, nodes });
  }
  /** @type {any} */ (container).mdBlocks = next;
}

/** Renders one block (which may still hold several paragraphs or lists). */
function renderBlock(source) {
  const out = document.createDocumentFragment();
  const lines = source.split('\n');
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (FENCE_OPEN.test(line)) {
      const code = [];
      i += 1;
      while (i < lines.length && !FENCE_CLOSE.test(lines[i])) code.push(lines[i++]);
      i += 1;
      const pre = document.createElement('pre');
      const el = document.createElement('code');
      el.textContent = code.join('\n');
      pre.append(el);
      out.append(pre);
      continue;
    }
    if (LIST_ITEM.test(line)) {
      const ordered = /\d/.test(LIST_ITEM.exec(line)?.[1] ?? '');
      const el = document.createElement(ordered ? 'ol' : 'ul');
      while (i < lines.length && LIST_ITEM.test(lines[i])) {
        const li = document.createElement('li');
        li.append(inline(lines[i].replace(LIST_ITEM, '')));
        el.append(li);
        i += 1;
      }
      out.append(el);
      continue;
    }
    if (line.trim() === '') {
      i += 1;
      continue;
    }
    // A paragraph runs to the next fence or list item; it always takes at
    // least its first line, so every pass makes progress.
    const para = [lines[i++]];
    while (i < lines.length && lines[i].trim() !== '' && !FENCE_OPEN.test(lines[i]) && !LIST_ITEM.test(lines[i])) {
      para.push(lines[i++]);
    }
    const p = document.createElement('p');
    p.append(inline(para.join('\n')));
    out.append(p);
  }
  return out;
}

const INLINE = /(`[^`\n]+`)|(\*\*[^*\n]+\*\*)|(\*[^*\n]+\*)|(\[[^\]\n]+\]\([^)\s]+\))/;

/** @param {string} text */
function inline(text) {
  const out = document.createDocumentFragment();
  let rest = text;
  for (;;) {
    const match = INLINE.exec(rest);
    if (!match) break;
    if (match.index > 0) out.append(rest.slice(0, match.index));
    const token = match[0];
    if (match[1]) {
      const code = document.createElement('code');
      code.textContent = token.slice(1, -1);
      out.append(code);
    } else if (match[2]) {
      const strong = document.createElement('strong');
      strong.textContent = token.slice(2, -2);
      out.append(strong);
    } else if (match[3]) {
      const em = document.createElement('em');
      em.textContent = token.slice(1, -1);
      out.append(em);
    } else {
      out.append(link(token));
    }
    rest = rest.slice(match.index + token.length);
  }
  if (rest) out.append(rest);
  return out;
}

/** Links render as their label plus the destination domain, never as anchors
 * that a hostile transcript could disguise. @param {string} token */
function link(token) {
  const [, label, href] = /^\[([^\]]+)\]\(([^)\s]+)\)$/.exec(token) ?? [];
  const span = document.createElement('span');
  span.textContent = label;
  let host = '';
  try {
    host = new URL(href).host;
  } catch {
    host = href;
  }
  const meta = document.createElement('span');
  meta.className = 'meta';
  meta.textContent = ` (${host})`;
  span.append(meta);
  return span;
}
