import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const source = fileURLToPath(new URL('../../../../src/server/ui/assets/', import.meta.url));
const dir = process.argv[2] ?? source;
const { shellElements } = await import(`${dir}/dom.js`);
const html = readFileSync(`${dir}/index.html`, 'utf8');
const nodes = [...html.matchAll(/\sid="([^"]+)"/g)].map(([,id]) => ({id}));
const shell = {};
const dom = shellElements({
  querySelectorAll(selector) {
    assert.equal(selector, '[id]');
    return nodes;
  },
  querySelector(selector) {
    assert.equal(selector, '.shell');
    assert.match(html, /class="shell"/);
    return shell;
  },
});
assert.equal(dom.shell, shell);
for (const node of nodes) {
  assert.ok(Object.values(dom).includes(node), `Missing or colliding shell ID: ${node.id}`);
}
for (const [name, id] of Object.entries({
  title:'session-title', detail:'session-detail', project:'project-name', library:'plan-library',
  hint:'composer-hint', attach:'attach-image', jumpLatest:'jump-latest', message:'message',
})) assert.equal(dom[name].id, id);

// Check the code that consumes the shell even when testing minified output.
for (const file of readdirSync(source).filter(name => name.endsWith('.js'))) {
  const js = readFileSync(source + file, 'utf8');
  for (const [, name] of js.matchAll(/(?<!\/)\bdom\.(\w+)/g)) {
    assert.ok(Object.hasOwn(dom, name) && dom[name], `${file} references missing dom.${name}`);
  }
}
