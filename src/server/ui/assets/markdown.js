// Safe markdown subset rendered straight to DOM nodes. Model and tool text is
// untrusted: nothing here ever assigns innerHTML, so markup in the input stays
// text. Supported: paragraphs, fenced code, inline code, bold, italic,
// bullet and numbered lists, and links shown as text plus their domain.

/**
 * @param {string} source
 * @returns {DocumentFragment}
 */
export function renderMarkdown(source) {
  const out = document.createDocumentFragment();
  const lines = source.replace(/\r\n?/g, '\n').split('\n');
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const fence = /^```\s*([\w+-]*)\s*$/.exec(line);
    if (fence) {
      const code = [];
      i += 1;
      while (i < lines.length && !/^```\s*$/.test(lines[i])) code.push(lines[i++]);
      i += 1;
      const pre = document.createElement('pre');
      const el = document.createElement('code');
      el.textContent = code.join('\n');
      pre.append(el);
      out.append(pre);
      continue;
    }
    const list = /^\s*([-*]|\d+\.)\s+/.exec(line);
    if (list) {
      const ordered = /\d/.test(list[1]);
      const el = document.createElement(ordered ? 'ol' : 'ul');
      while (i < lines.length && /^\s*([-*]|\d+\.)\s+/.test(lines[i])) {
        const li = document.createElement('li');
        li.append(inline(lines[i].replace(/^\s*([-*]|\d+\.)\s+/, '')));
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
    const para = [];
    while (i < lines.length && lines[i].trim() !== '' && !/^```/.test(lines[i]) && !/^\s*([-*]|\d+\.)\s+/.test(lines[i])) {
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
