import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { wireFileDrops } = await import(`${dir}/image-drafts.js`);

const page = new EventTarget(), composer = new EventTarget(), classes = new Set();
composer.classList = { add: name => classes.add(name), remove: name => classes.delete(name) };
composer.contains = node => node === 'inside';
let ready = true;
const added = [];
wireFileDrops(page, composer, () => ready, files => added.push(...files));

// Dispatch on the target, then on the page, as a bubbling event would.
const fire = (type, types, { on, files = [], relatedTarget } = {}) => {
  const event = Object.assign(new Event(type, { cancelable: true }), {
    dataTransfer: { types, files, dropEffect: 'unset' }, relatedTarget,
  });
  on?.dispatchEvent(event);
  page.dispatchEvent(event);
  return event;
};
const image = { name: 'shot.png' };

let event = fire('dragover', ['Files'], { on: composer });
assert.ok(event.defaultPrevented, 'the composer accepts files');
assert.equal(event.dataTransfer.dropEffect, 'copy', 'the page must not refuse what the composer took');
assert.ok(classes.has('image-drop'));
fire('dragleave', ['Files'], { on: composer, relatedTarget: 'inside' });
assert.ok(classes.has('image-drop'), 'moving between the composer controls keeps the outline');
fire('dragleave', ['Files'], { on: composer, relatedTarget: null });
assert.ok(!classes.has('image-drop'));
fire('dragover', ['Files'], { on: composer });
event = fire('drop', ['Files'], { on: composer, files: [image] });
assert.ok(event.defaultPrevented);
assert.deepEqual(added, [image], 'a dropped image is attached once');
assert.ok(!classes.has('image-drop'));

for (const type of ['dragover', 'drop']) {
  event = fire(type, ['Files'], { files: [image] });
  assert.ok(event.defaultPrevented, `a stray file ${type} never opens the file`);
  assert.equal(event.dataTransfer.dropEffect, 'none');
}
assert.equal(added.length, 1, 'a file dropped elsewhere is not attached');

ready = false;
event = fire('dragover', ['Files'], { on: composer });
assert.equal(event.dataTransfer.dropEffect, 'none', 'a read-only chat refuses files');
assert.ok(event.defaultPrevented && !classes.has('image-drop'));
ready = true;

for (const type of ['dragover', 'drop']) for (const on of [composer, undefined]) {
  assert.ok(!fire(type, ['text/plain'], { on }).defaultPrevented, `text ${type} keeps the browser's behavior`);
}
console.log('composer drops, refused stray files and untouched text drags passed');
