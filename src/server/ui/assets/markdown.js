// Safe markdown subset rendered straight to DOM nodes. Model and tool text is
// untrusted: nothing here ever assigns innerHTML, so markup in the input stays
// text. Supported: headings, paragraphs, fenced code, inline code, bold, italic,
// lists, quotes, rules, pipe tables, and links shown as text plus their domain.
//
// Blank lines outside lists and fenced code separate blocks. Appending text
// only ever changes the last block, so a streaming reply re-renders its tail
// and leaves finished blocks alone (SPEC §7.1).

import { button, el as element } from './dom.js';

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

const LIST_ITEM = /^([ \t]*)(?:[-+*]|(\d{1,9})[.)])[ \t]+(?:\[([ xX])\](?:[ \t]+|$))?/;
const QUOTE = /^ {0,3}>[ \t]?/;
const RULE = /^ {0,3}(?:-{3,}|_{3,}|\*{3,})[ \t]*$/;
const HEADING = /^ {0,3}(#{1,6})(?:[ \t]+(.*)|$)/;

// A fence is its own block even when it immediately follows a paragraph.
// Until its first newline the apparent opener can still become inline code.
export function* markdownBlocks(source, start = 0) {
  const lines = source.slice(start).split('\n');
  for (let i = 0; i < lines.length;) {
    const line = lines[i];
    if (!line.trim()) {
      start += line.length + 1;
      i++;
      continue;
    }
    const first = i++;
    const fence = i < lines.length && opening(line);
    const block = { start };
    if (fence) {
      while (i < lines.length && !closes(lines[i], fence)) i++;
      block.info = line.trimStart().slice(fence.length);
      block.code = lines.slice(first + 1, i).join('\n');
      block.closed = i < lines.length;
      if (block.closed) i++;
    } else {
      while (i < lines.length && (i === lines.length - 1 || !opening(lines[i]))) {
        if (!lines[i].trim()) {
          // A loose list stays one block. A trailing "2." can still
          // become a list item when its first space arrives.
          const next = lines[i + 1];
          const partial = i + 2 === lines.length && /^[ \t]*(?:[-+*]|\d{1,9}[.)]?)$/.test(next);
          if (!LIST_ITEM.test(lines[i - 1]) || !(partial || LIST_ITEM.test(next))) break;
        }
        i++;
      }
    }
    block.src = lines.slice(first, i).join('\n');
    yield block;
    start += block.src.length + 1;
  }
}

function normalize(source) {
  return source.replace(/\r\n?/g, '\n');
}

/**
 * @param {string} source
 * @param {((node: Text, offset: number) => void)|null} [mapText] Optional
 * mapping from visible text nodes to normalized Markdown source offsets.
 * @returns {DocumentFragment}
 */
export function renderMarkdown(source, mapText = null) {
  const out = document.createDocumentFragment();
  for (const block of markdownBlocks(normalize(source))) out.append(renderBlock(block, mapText));
  return out;
}

// Only the last block can change on append. A snapshot or retry can also
// replace earlier text, in which case no part of the tail is safe to reuse.
const tails = new WeakMap();
// Prefer the selected text. Otherwise quote the original Markdown,
// never the rendered toolbar or its temporary clipboard status.
export function quotedReply(body) {
  const selection = getSelection();
  const own = selection?.rangeCount && body.contains(selection.anchorNode) && body.contains(selection.focusNode);
  const text = own && selection.toString() || tails.get(body)?.source || '';
  selection?.removeAllRanges();
  return text;
}

export function patchMarkdown(container, source) {
  source = normalize(source);
  let tail = tails.get(container);
  if (tail && !source.startsWith(tail.source)) {
    container.replaceChildren();
    tails.delete(container);
    tail = null;
  }
  for (const block of markdownBlocks(source, tail?.start)) {
    if (tail?.src === block.src || (tail?.code && block.code)) {
      block.nodes = tail.nodes;
      block.text = tail.text;
      // Only a partial closing marker can make the displayed text shrink.
      // Edit the suffix so the selection, focus and scroll position survive.
      if (block.code && tail.src !== block.src) {
        const {code, text} = block;
        // Appending a non-space to a closing marker reopens the fence.
        if (tail.closed && !block.closed) {
          const content = block.nodes[0].lastChild.firstChild;
          content.replaceChildren();
          content.append(text);
        }
        if (!tail.closed || !block.closed) {
          if (code.length < text.length) text.deleteData(code.length, text.length);
          else if (code.length > text.length) text.appendData(code.slice(text.length));
        }
        block.nodes[0].className = snippetClass(block);
      }
    } else {
      for (const node of tail?.nodes ?? []) node.remove();
      const fragment = renderBlock(block, null, true);
      block.nodes = [...fragment.childNodes];
      container.append(fragment);
    }
    if (block.closed && block.code && !tail?.closed) colorCode(block);
    block.source = source;
    tails.set(container, block);
    tail = null;
  }
}

/** Renders one block (which may still hold several paragraphs or lists). */
function renderBlock(block, mapText, chat = false) {
  const out = document.createDocumentFragment();
  const {src:source, start:origin, code} = block;
  if (code !== undefined) {
    const pre = element('pre');
    const content = element('code');
    content.append(mappedText(code, origin + source.indexOf('\n') + 1, mapText));
    block.text = content.firstChild;
    pre.append(content);
    // Plan fields can be nested in buttons and use exact text offsets.
    out.append(chat && code ? snippet(pre, block) : pre);
    return out;
  }
  const lines = source.split('\n');
  const offsets = [];
  let offset = origin;
  for (const line of lines) { offsets.push(offset); offset += line.length + 1; }
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const columns = tableAt(lines, i);
    if (columns) {
      const wrap = element('div', 'md-table');
      if (chat) wrap.tabIndex = 0;
      const table = element('table');
      const head = element('thead');
      const body = element('tbody');
      head.append(tableRow(columns.header, offsets[i], columns.align, 'th', mapText));
      i += 2;
      while (i < lines.length) {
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
      const node = element(`h${heading[1].length}`);
      node.append(inline(text, offsets[i] + line.length - raw.length, mapText));
      out.append(node);
      i += 1;
      continue;
    }
    if (RULE.test(line)) {
      out.append(element('hr'));
      i++;
      continue;
    }
    if (QUOTE.test(line)) {
      const quote = element('blockquote');
      while (i < lines.length && QUOTE.test(lines[i])) {
        if (quote.firstChild) quote.append(element('br'));
        const value = lines[i].replace(QUOTE, '');
        quote.append(inline(value, offsets[i] + lines[i].length - value.length, mapText));
        i++;
      }
      out.append(quote);
      continue;
    }
    if (LIST_ITEM.test(line)) {
      i = renderList(out, lines, offsets, i, mapText);
      continue;
    }
    // A paragraph always takes at least its first line.
    const start = offsets[i];
    const para = [lines[i++]];
    while (i < lines.length && !HEADING.test(lines[i]) && !LIST_ITEM.test(lines[i])
        && !QUOTE.test(lines[i]) && !RULE.test(lines[i]) && !tableAt(lines, i)) {
      para.push(lines[i++]);
    }
    const p = element('p');
    p.append(inline(para.join('\n'), start, mapText));
    out.append(p);
  }
  return out;
}

// Keep each open list and its last item. A change of marker type starts
// a sibling list. Bound indentation on narrow displays and deep replies.
function renderList(out, lines, offsets, i, mapText) {
  const levels = [];
  while (i < lines.length && !RULE.test(lines[i])) {
    if (!lines[i].trim()) {
      i++;
      continue;
    }
    const match = LIST_ITEM.exec(lines[i]);
    if (!match) break;
    const [prefix, space, number, check] = match;
    const indent = space.replaceAll('\t', '    ').length;
    const kind = number ? 'ol' : 'ul';
    while (levels.length && levels.at(-1).indent > indent) levels.pop();
    let level = levels.at(-1);
    if (level?.indent === indent && level.kind !== kind) {
      levels.pop();
      level = levels.at(-1);
    }
    if (level?.indent !== indent && levels.length < 6) {
      const list = element(kind);
      if (number) list.start = Number(number);
      (level?.list.lastChild ?? out).append(list);
      level = { list, indent, kind };
      levels.push(level);
    }
    const item = element('li');
    // Repeated "1." is Markdown's automatic numbering convention.
    if (number && number !== '1') item.value = Number(number);
    if (check) {
      // A task in a reply is read-only, even inside a Plan button.
      item.className = 'md-task';
      const mark = element('span', '', check === ' ' ? '☐' : '☑');
      mark.setAttribute('role', 'img');
      mark.setAttribute('aria-label', check === ' ' ? 'Incomplete' : 'Completed');
      item.append(mark);
    }
    item.append(inline(lines[i].slice(prefix.length), offsets[i] + prefix.length, mapText));
    level.list.append(item);
    i++;
  }
  return i;
}

// A small set of cues for familiar code, without parsing live chunks or
// turning model output into markup. Keep selection and large replies intact.
function colorCode({code, info, text, nodes}) {
  if (code.length > 16384 || !/^(?:bash|sh|shell|zsh|py|python|rust|rs|go|js|ts|jsx|tsx|javascript|typescript|json)(?:\s|$)/i.test(info.trim()) ||
      globalThis.getSelection?.()?.containsNode(text, true)) return;
  const tokens = /"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*'|\B--?[a-zA-Z][\w-]{0,9}(?![\w-])|\b(?:as|async|await|class|const|def|else|export|fn|for|from|func|function|if|import|in|let|mut|pub|return|use|var|while)\b/g;
  const parts = [];
  let end = 0;
  for (const match of code.matchAll(tokens)) {
    if (parts.length >= 1024) return;
    const value = match[0];
    const role = value.startsWith('-') ? 'short' :
      /^['"]/.test(value) ? (/^['"][\w-]{1,12}['"]$/.test(value) ? 'literal short' : 'literal') : 'keyword';
    parts.push(code.slice(end, match.index), element('span', role, value));
    end = match.index + value.length;
  }
  if (end) {
    // Retain the original leading text node when a streamed fence closes.
    text.deleteData(parts.shift().length, code.length);
    nodes[0].lastChild.firstChild.append(...parts, code.slice(end));
  }
}

function snippetClass(block) {
  return block.closed ? 'snippet' : 'snippet incomplete';
}

// Keep the toolbar outside the scrolling pre and out of the copied text.
function snippet(pre, block) {
  const box = element('div', snippetClass(block));
  const bar = element('div', 'snippet-bar');
  const language = element('span');
  const token = block.info.trim().split(/\s+/, 1)[0];
  language.textContent = /^[a-z0-9][a-z0-9+#._-]{0,23}$/i.test(token) ? token : 'Code';
  const status = element('span');
  status.setAttribute('role', 'status');
  const wrap = button('Wrap lines', () => {
    wrap.ariaPressed = String(wrap.ariaPressed !== 'true');
  }, 'button quiet');
  // Choose only on creation. Keep an explicit toggle when more code
  // streams into the same block or the viewport changes.
  wrap.ariaPressed = 'true';
  let reset;
  const copy = button('Copy code', async () => {
    clearTimeout(reset);
    try {
      const message = box.className === 'snippet' ? 'Copied' : 'Copied so far';
      await navigator.clipboard.writeText(pre.textContent);
      status.textContent = message;
    } catch {
      // Some webviews have no clipboard API. Leave the text ready for
      // the platform Copy command without changing another chat's selection.
      if (!pre.isConnected) return;
      window.getSelection()?.selectAllChildren(pre);
      status.textContent = 'Use the system Copy command';
    }
    reset = setTimeout(() => { status.textContent = ''; }, 3500);
  }, 'button quiet');
  bar.append(language, status, wrap, copy);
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
  const row = element('tr');
  for (const [index, {text, offset}] of cells.entries()) {
    const cell = element(tag);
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
      const code = element('code');
      code.append(mappedText(token.slice(1, -1), origin + match.index + 1, mapText));
      out.append(code);
    } else if (match[2]) {
      const strong = element('strong');
      strong.append(inline(token.slice(2, -2), origin + match.index + 2, mapText, inTable));
      out.append(strong);
    } else if (match[3]) {
      const em = element('em');
      em.append(inline(token.slice(1, -1), origin + match.index + 1, mapText, inTable));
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
  const span = element('span');
  span.append(mappedText(label, origin + 1, mapText));
  let host = '';
  try {
    host = new URL(href).host;
  } catch {
    host = href;
  }
  const meta = element('span', 'meta');
  meta.textContent = ` (${host})`;
  span.append(meta);
  return span;
}
