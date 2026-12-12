// Safe markdown subset rendered straight to DOM nodes. Model and tool text is
// untrusted: nothing here ever assigns innerHTML, so markup in the input stays
// text. Supported: headings, paragraphs, fenced code, inline code, bold, italic,
// lists, pipe tables, and links shown as text plus their domain.
//
// Blocks end at blank lines outside code or the end of a fence. Appending text
// only ever changes the last block, so a streaming reply re-renders its tail
// and leaves finished blocks alone (SPEC §7.1).

// An info string never holds a backtick, so ```x``` on one line is inline.
const FENCE_OPEN = /^ {0,3}(`{3,}|~{3,})(.*)$/;
function opening(line) {
  const match = FENCE_OPEN.exec(line);
  if (!match || (match[1][0] === '`' && match[2].includes('`'))) return null;
  return match[1];
}

function closes(line, fence) {
  const marker = /^ {0,3}(`+|~+)[ \t]*$/.exec(line)?.[1];
  return marker?.[0] === fence[0] && marker.length >= fence.length;
}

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
  let fence = null;
  for (const line of lines) {
    if (fence) {
      current.push(line);
      if (closes(line, fence)) {
        blocks.push(current.join('\n'));
        current = [];
        fence = null;
      }
      continue;
    }
    if (line.trim() === '') {
      if (current.length) blocks.push(current.join('\n'));
      current = [];
      continue;
    }
    fence = opening(line);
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
    const fragment = renderBlock(src, 0, null, true);
    const nodes = [...fragment.childNodes];
    container.append(fragment);
    next.push({ src, nodes });
  }
  /** @type {any} */ (container).mdBlocks = next;
}

/** Renders one block (which may still hold several paragraphs or lists). */
function renderBlock(source, origin = 0, mapText = null, chat = false) {
  const out = document.createDocumentFragment();
  const lines = source.split('\n');
  const offsets = [];
  let offset = origin;
  for (const line of lines) { offsets.push(offset); offset += line.length + 1; }
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const fence = opening(line);
    if (fence) {
      const code = [];
      i += 1;
      const start = offsets[i] ?? origin + source.length;
      while (i < lines.length && !closes(lines[i], fence)) code.push(lines[i++]);
      const closed = i < lines.length;
      i += 1;
      const pre = document.createElement('pre');
      const el = document.createElement('code');
      el.append(mappedText(code.join('\n'), start, mapText));
      pre.append(el);
      // Plan fields can be nested in buttons and use exact text offsets.
      out.append(chat && el.textContent ? snippet(pre, line.trimStart().slice(fence.length), closed) : pre);
      continue;
    }
    const columns = tableAt(lines, i);
    if (columns) {
      const wrap = document.createElement('div');
      wrap.className = 'md-table';
      if (chat) wrap.tabIndex = 0;
      const table = document.createElement('table');
      const head = document.createElement('thead');
      const body = document.createElement('tbody');
      head.append(tableRow(columns.header, offsets[i], columns.align, 'th', mapText));
      i += 2;
      while (i < lines.length && !opening(lines[i])) {
        const cells = tableCells(lines[i]);
        if (!cells || cells.length > columns.header.length) break;
        body.append(tableRow(cells, offsets[i], columns.align, 'td', mapText));
        i += 1;
      }
      table.append(head, body);
      wrap.append(table);
      out.append(wrap);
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
    while (i < lines.length && lines[i].trim() !== '' && !opening(lines[i]) && !HEADING.test(lines[i]) && !LIST_ITEM.test(lines[i]) && !tableAt(lines, i)) {
      para.push(lines[i++]);
    }
    const p = document.createElement('p');
    p.append(inline(para.join('\n'), start, mapText));
    out.append(p);
  }
  return out;
}

// Keep the toolbar outside the scrolling pre and out of the copied text.
function snippet(pre, info, closed) {
  const box = document.createElement('div');
  box.className = closed ? 'snippet' : 'snippet incomplete';
  const bar = document.createElement('div');
  bar.className = 'snippet-bar';
  const language = document.createElement('span');
  const token = info.trim().split(/\s+/, 1)[0];
  language.textContent = /^[a-z0-9][a-z0-9+#._-]{0,23}$/i.test(token) ? token : 'Code';
  const status = document.createElement('span');
  status.setAttribute('role', 'status');
  const copy = document.createElement('button');
  copy.type = 'button';
  copy.className = 'button quiet';
  copy.textContent = 'Copy code';
  let reset;
  copy.addEventListener('click', async () => {
    clearTimeout(reset);
    try {
      await navigator.clipboard.writeText(pre.textContent);
      status.textContent = 'Copied';
    } catch {
      // Some webviews have no clipboard API. Leave the text ready for
      // the platform Copy command without changing another chat's selection.
      if (!pre.isConnected) return;
      window.getSelection()?.selectAllChildren(pre);
      status.textContent = 'Use the system Copy command';
    }
    reset = setTimeout(() => { status.textContent = ''; }, 3500);
  });
  bar.append(language, status, copy);
  pre.tabIndex = 0;
  box.append(bar, pre);
  return box;
}

// Keep source offsets for selections in Plan. Pipes inside inline code and
// escaped pipes are content. Limit columns and never expand ragged input
// into a rectangle of synthetic cells.
function tableCells(line) {
  if (!line.includes('|')) return null;
  const cells = [];
  let start = 0;
  function push(end) {
    const raw = line.slice(start, end);
    const text = raw.trim();
    cells.push({ text, offset: start + raw.indexOf(text) });
  }
  for (const match of line.matchAll(/\\.|`[^`]*`|\|/g)) {
    if (match[0] !== '|') continue;
    if (start || line.slice(0, match.index).trim()) push(match.index);
    if (cells.length > 32) return null;
    start = match.index + 1;
  }
  if (!start) return null;
  if (line.slice(start).trim()) push(line.length);
  return cells.length && cells.length <= 32 ? cells : null;
}

function tableAt(lines, i) {
  const rule = lines[i + 1];
  if (!rule?.includes('|') || !/^[ \t:|-]+$/.test(rule)) return null;
  const cells = tableCells(rule);
  if (!cells?.every(cell => /^:?-+:?$/.test(cell.text))) return null;
  const header = tableCells(lines[i]);
  if (header?.length !== cells.length) return null;
  const align = cells.map(({text}) => !text.endsWith(':') ? '' : text.startsWith(':') ? 'center' : 'right');
  return { header, align };
}

function tableRow(cells, start, align, tag, mapText) {
  const row = document.createElement('tr');
  for (const [index, {text, offset}] of cells.entries()) {
    const cell = document.createElement(tag);
    if (tag === 'th') cell.scope = 'col';
    cell.className = align[index];
    cell.append(inline(text, start + offset, mapText, true));
    row.append(cell);
  }
  return row;
}

const INLINE = /(`[^`\n]+`)|(\*\*[^*\n]+\*\*)|(\*[^*\n]+\*)|(\[[^\]\n]+\]\([^)\s]+\))|(\\\|)/;

function mappedText(text, offset, mapText) {
  if (!mapText) return text;
  const node = document.createTextNode(text);
  mapText(node, offset);
  return node;
}

/** @param {string} text */
function inline(text, origin = 0, mapText = null, inTable = false) {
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
    } else if (match[5]) {
      const skip = inTable ? 1 : 0;
      out.append(mappedText(token.slice(skip), origin + match.index + skip, mapText));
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
