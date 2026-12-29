export function parse(format, text) {
  text = text.replace(/^\uFEFF/, '').replaceAll('\r\n', '\n');
  if (format === 'jsonl') {
    return text.split('\n').filter(line => /[^ \t]/.test(line)).map(line => {
      try {
        const value = JSON.parse(line);
        return value && typeof value === 'object' && !Array.isArray(value) ? value : null;
      } catch {
        return null;
      }
    });
  }
  const rows = [];
  let row = [], field = '', state = 'start';
  for (let i = 0; i <= text.length; i++) {
    const ch = text[i] ?? '\n';
    if (state === 'quoted') {
      if (ch === '"') state = 'closed';
      else field += ch;
      continue;
    }
    if (ch === ',' || ch === '\n') {
      if (ch === '\n' && state === 'start' && !row.length) continue;
      row.push(field);
      field = '';
      state = 'start';
      if (ch === '\n') {
        rows.push(row);
        row = [];
      }
    } else if (ch === '"' && (state === 'start' || state === 'closed')) {
      if (state === 'closed') field += '"';
      state = 'quoted';
    } else if (ch === '"' || state === 'closed') {
      throw new Error('bad_csv');
    } else {
      field += ch;
      state = 'plain';
    }
  }
  if (state === 'quoted') throw new Error('bad_csv');
  const keys = rows.shift() ?? [];
  if (keys.includes('') || keys.length !== new Set(keys).size ||
      !['id','title','priority','status','minutes'].every(key => keys.includes(key))) {
    throw new Error('bad_header');
  }
  return rows.map(fields => fields.length === keys.length
    ? Object.fromEntries(keys.map((key, i) => [key, fields[i]])) : null);
}
