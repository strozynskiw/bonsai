export function parse(format, text) {
  const lines = text.split(/\r?\n/).filter(Boolean);
  if (format === 'jsonl') return lines.map(line => JSON.parse(line));
  if (!lines.length) return [];
  const keys = lines.shift().split(',');
  return lines.map(line => Object.fromEntries(line.split(',').map((field, i) => [keys[i], field])));
}
