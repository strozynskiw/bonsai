// Safe markdown subset rendered straight to DOM nodes. Model and tool text is
// untrusted: nothing here ever assigns innerHTML, so markup in the input stays
// text. Supported: headings, paragraphs, fenced code, inline code, bold, italic,
// bullet and numbered lists, and links shown as text plus their domain.
//
// Text is cut into blocks at blank lines outside code fences. Appending text
// only ever changes the last block, so a streaming reply re-renders its tail
// and leaves finished blocks alone (SPEC §7.1).

// An info string never holds a backtick, so ```x``` on one line is inline.
const FENCE_OPEN = /^\s{0,3}`{3,}[^`]*$/;
const FENCE_CLOSE = /^\s{0,3}`{3,}\s*$/;
const LIST_ITEM = /^\s*([-*]|\d+\.)\s+/;
const HEADING = /^ {0,3}(#{1,6})(?:[ \t]+(.*)|$)/;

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
 * @param {((node: Text, offset: number) => void)|null} [mapText] Optional
 * mapping from visible text nodes to normalized Markdown source offsets.
 * @returns {DocumentFragment}
 */
export function renderMarkdown(source, mapText = null) {
  const out = document.createDocumentFragment();
  const normalized = source.replace(/\r\n?/g, '\n');
  let offset = 0;
  for (const block of markdownBlocks(normalized)) {
    const start = normalized.indexOf(block, offset);
    out.append(renderBlock(block, start, mapText));
    offset = start + block.length;
  }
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
function renderBlock(source, origin = 0, mapText = null) {
  const out = document.createDocumentFragment();
  const lines = source.split('\n');
  const offsets = [];
  let offset = origin;
  for (const line of lines) { offsets.push(offset); offset += line.length + 1; }
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (FENCE_OPEN.test(line)) {
      const code = [];
      i += 1;
      const start = offsets[i] ?? origin + source.length;
      while (i < lines.length && !FENCE_CLOSE.test(lines[i])) code.push(lines[i++]);
      i += 1;
      const pre = document.createElement('pre');
      const el = document.createElement('code');
      el.append(mappedText(code.join('\n'), start, mapText));
      pre.append(el);
      out.append(pre);
      continue;
    }
    const heading = HEADING.exec(line);
    if (heading) {
      const raw = heading[2] ?? '';
      const text = raw.replace(/[ \t]+#+[ \t]*$/, '');
      const node = document.createElement(`h${heading[1].length}`);
      node.append(inline(text, offsets[i] + line.length - raw.length, mapText));
      out.append(node);
      i += 1;
      continue;
    }
    if (LIST_ITEM.test(line)) {
      const ordered = /\d/.test(LIST_ITEM.exec(line)?.[1] ?? '');
      const el = document.createElement(ordered ? 'ol' : 'ul');
      while (i < lines.length && LIST_ITEM.test(lines[i])) {
        const li = document.createElement('li');
        const text = lines[i].replace(LIST_ITEM, '');
        li.append(inline(text, offsets[i] + lines[i].length - text.length, mapText));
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
    // A paragraph runs to the next fence, heading or list; it always takes at
    // least its first line, so every pass makes progress.
    const start = offsets[i];
    const para = [lines[i++]];
    while (i < lines.length && lines[i].trim() !== '' && !FENCE_OPEN.test(lines[i]) && !HEADING.test(lines[i]) && !LIST_ITEM.test(lines[i])) {
      para.push(lines[i++]);
    }
    const p = document.createElement('p');
    p.append(inline(para.join('\n'), start, mapText));
    out.append(p);
  }
  return out;
}

const INLINE = /(`[^`\n]+`)|(\*\*[^*\n]+\*\*)|(\*[^*\n]+\*)|(\[[^\]\n]+\]\([^)\s]+\))/;

function mappedText(text, offset, mapText) {
  if (!mapText) return text;
  const node = document.createTextNode(text);
  mapText(node, offset);
  return node;
}

/** @param {string} text */
function inline(text, origin = 0, mapText = null) {
  const out = document.createDocumentFragment();
  let rest = text;
  for (;;) {
    const match = INLINE.exec(rest);
    if (!match) break;
    if (match.index > 0) out.append(mappedText(rest.slice(0, match.index), origin, mapText));
    const token = match[0];
    if (match[1]) {
      const code = document.createElement('code');
      code.append(mappedText(token.slice(1, -1), origin + match.index + 1, mapText));
      out.append(code);
    } else if (match[2]) {
      const strong = document.createElement('strong');
      strong.append(mappedText(token.slice(2, -2), origin + match.index + 2, mapText));
      out.append(strong);
    } else if (match[3]) {
      const em = document.createElement('em');
      em.append(mappedText(token.slice(1, -1), origin + match.index + 1, mapText));
      out.append(em);
    } else {
      out.append(link(token, origin + match.index, mapText));
    }
    rest = rest.slice(match.index + token.length);
    origin += match.index + token.length;
  }
  if (rest) out.append(mappedText(rest, origin, mapText));
  return out;
}

/** Links render as their label plus the destination domain, never as anchors
 * that a hostile transcript could disguise. @param {string} token */
function link(token, origin = 0, mapText = null) {
  const [, label, href] = /^\[([^\]]+)\]\(([^)\s]+)\)$/.exec(token) ?? [];
  const span = document.createElement('span');
  span.append(mappedText(label, origin + 1, mapText));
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
