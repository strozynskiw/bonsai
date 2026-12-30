import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { Api } = await import(`${dir}/api.js`);
const bodies = [];
globalThis.fetch = async (url, options) => {
  assert.ok(url.endsWith('/sessions'));
  assert.equal(options.method, 'DELETE');
  const {request_id, ...body} = JSON.parse(options.body);
  assert.ok(request_id);
  bodies.push(body);
  return new Response('{}', {headers:{'Bonsai-API-Version':'experimental-v0'}});
};
const api = new Api('test-only');
await api.deleteHistory([7], false);
await api.deleteHistory([7, 73], false);
await api.deleteHistory([7, 73], true);
assert.deepEqual(bodies, [
  {sessions:[7],project:false},
  {sessions:[7,73],project:false,selected_count:2},
  {sessions:[7,73],project:true},
]);

class Element extends EventTarget {
  children = [];
  value = '';
  constructor(tag) { super(); this.tag = tag; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(name, value) { this[name] = value; }
  showModal() { this.open = true; }
  close() { this.open = false; this.dispatchEvent(new Event('close')); }
  remove() {}
  all(tag) { return this.children.flatMap(n => [...(n.tag === tag ? [n] : []), ...n.all(tag)]); }
}
globalThis.document = {body:new Element('body'),createElement: tag => new Element(tag)};
const { showHistory } = await import(`${dir}/history.js`);
const rows = [7,73,4].map(id => ({id, title:'Same title', model:'mock', updated_at_ms:1750000000000}));
const reviews = [];
showHistory(rows, (selected, all) => reviews.push([selected.map(s => s.id), all]));
const [dialog] = document.body.children;
const controls = () => dialog.all('input').filter(i => i.type === 'checkbox');
const search = dialog.all('input').find(i => i.type === 'search');
const review = dialog.all('button').find(b => b.textContent.startsWith('Review'));
assert.ok(dialog.open && review.disabled && controls().every(c => !c.checked));
assert.match(dialog.all('div').map(n => n.textContent).join(' '), /2025/);
const filter = query => { search.value = query; search.oninput(); };
const check = input => { input.checked = true; input.onchange(); };
filter('#7 mock');
assert.equal(controls().length,1);
check(controls()[0]);
assert.match(review.textContent,/1 chat\b/);
filter('#73');
check(controls()[0]);
filter('not present');
assert.equal(controls().length,0);
assert.match(review.textContent,/2 chats/);
filter('');
assert.equal(controls().filter(c => c.checked).length,2);
assert.deepEqual(reviews,[]);
review.dispatchEvent(new Event('click'));
assert.deepEqual(reviews,[[[7,73],false]]);
console.log('History selection and exact request scope passed');

// Ticking an individual chat must not implicitly clear a whole project,
// even if it happens to contain only that chat.
showHistory(rows.slice(0,1), (selected, all) => reviews.push([selected.map(s => s.id), all]));
const single = document.body.children.at(-1);
check(single.all('input').find(i => i.type === 'checkbox'));
single.all('button').find(b => b.textContent.startsWith('Review')).dispatchEvent(new Event('click'));
assert.deepEqual(reviews.at(-1),[[7],false]);
