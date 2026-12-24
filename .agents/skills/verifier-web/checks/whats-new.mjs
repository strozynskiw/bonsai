import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { offerWhatsNew, showWhatsNew, whatsNewTitle } = await import(`${dir}/whats-new.js`);

class Element extends EventTarget {
  children = [];
  open = false;
  constructor(tag) { super(); this.tag = tag; }
  append(...nodes) { this.children.push(...nodes); }
  setAttribute(name, value) { this[name] = value; }
  showModal() { this.open = true; }
  close() { this.open = false; this.dispatchEvent(new Event('close')); }
  remove() { document.body.children = document.body.children.filter(node => node !== this); }
  all(tag) { return this.children.flatMap(node => [...(node.tag === tag ? [node] : []), ...node.all(tag)]); }
}
const page = new EventTarget();
globalThis.document = Object.assign(page, {
  hidden: false, body: new Element('body'), createElement: tag => new Element(tag),
  querySelector: () => page.body.children.find(node => node.open) ?? null,
});
const text = (node, tag) => node.all(tag).map(item => item.textContent);
const release = version => ({ version, date: '2026-12-24', highlights: [{ title: `Find in ${version}`, detail: '<b>Plain</b> text' }] });

assert.equal(whatsNewTitle([release('0.10.0')]), "What's new in 0.10.0");
assert.equal(whatsNewTitle([release('0.11.0'), release('0.10.0')]), "What's new");

// One release is named by the title; its text is never treated as markup.
showWhatsNew([release('0.10.0')]);
let [dialog] = document.body.children;
assert.ok(dialog.open);
assert.deepEqual(text(dialog, 'h2'), ["What's new in 0.10.0"]);
assert.deepEqual(text(dialog, 'h3'), []);
assert.deepEqual(text(dialog, 'dt'), ['Find in 0.10.0']);
assert.deepEqual(text(dialog, 'dd'), ['<b>Plain</b> text']);
const [close] = dialog.all('button');
assert.ok(close.autofocus);
close.dispatchEvent(new Event('click'));
assert.equal(document.body.children.length, 0);

showWhatsNew([release('0.11.0'), release('0.10.0')]);
[dialog] = document.body.children;
assert.deepEqual(text(dialog, 'h3'), ['Bonsai 0.11.0', 'Bonsai 0.10.0']);

// An open dialog keeps the notes for the next start.
let claims = 0, notes = [release('0.12.0')];
const api = { async takeWhatsNew() { claims++; const releases = notes; notes = []; return { releases }; } };
await offerWhatsNew(api);
assert.equal(claims, 0);
dialog.close();

// So does a window nobody is looking at, until it comes to the front.
document.hidden = true;
const waiting = offerWhatsNew(api);
await Promise.resolve();
assert.equal(claims, 0);
document.hidden = false;
document.dispatchEvent(new Event('visibilitychange'));
await waiting;
assert.equal(claims, 1);
assert.deepEqual(text(document.body, 'h2'), ["What's new in 0.12.0"]);
document.body.children[0].close();

// Nothing new, nothing shown.
await offerWhatsNew(api);
assert.equal(document.body.children.length, 0);
console.log('whats-new checks passed');
