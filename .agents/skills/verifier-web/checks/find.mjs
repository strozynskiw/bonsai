import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { chatFind, findMatches } = await import(`${dir}/find.js`);
const { conversationHistory } = await import(`${dir}/console.js`);
const { buildCommands } = await import(`${dir}/palette.js`);

const a = { textContent: 'Use add(a, b) twice. ADD(a, b)' };
const b = { textContent: '🪴 add(a, b) and [x].*' };
const hits = query => findMatches([a, b], query);
assert.deepEqual(hits(''), []);
assert.deepEqual(hits('add(a, b)').map(hit => [hit.block,hit.start,hit.end]), [[a,4,13],[a,21,30],[b,3,12]]);
assert.deepEqual(hits('[x].*'), [{block:b,start:17,end:22}]);
assert.equal(hits('ADD').length, 3);
assert.deepEqual(hits('a.*b'), []);
assert.equal(findMatches([{textContent:'a'.repeat(100000)}], 'a').length, 5001);
let opened = 0;
const find = session => buildCommands({session, sessions:[], mac:true}, {find:()=>opened++}).find(c => c.id === 'find-chat');
assert.equal(find(null), undefined);
assert.equal(find({readOnly:true}).detail, '⌘F');
find({running:true}).run();
assert.equal(opened, 1);

// Model two matches in a long conversation. The browser only measures
// the tall replies above a search result after scrolling it into view.
let resize;
globalThis.ResizeObserver = class {
  constructor(callback) { resize = callback; }
  observe() {}
};
let mutate;
globalThis.MutationObserver = class {
  constructor(callback) { mutate = callback; }
  observe() {}
  disconnect() {}
};
globalThis.NodeFilter = { SHOW_TEXT: 4 };
globalThis.document = {
  createTreeWalker: block => ({ nextNode: () => block }),
  createRange: () => ({
    setStart(node) { this.node = node; }, setEnd() {},
    getBoundingClientRect() { return { top: this.node.getBoundingClientRect().top + this.node.offset, height: 20 }; },
  }),
};
const controls = new Map();
function $(id) {
  if (!controls.has(id)) controls.set(id, Object.assign(new EventTarget(), {
    hidden: true, value: '', focus() {}, select() {}, setAttribute() {},
  }));
  return controls.get(id);
}
const conversation = { focus() {}, scrollTop: 0, scrollHeight: 50000, clientHeight: 320, getBoundingClientRect: () => ({ top: 0 }) };
const transcript = {
  closest: () => null,
  isConnected: true,
  parentElement: conversation, getBoundingClientRect: () => ({ top: 0 }),
  querySelectorAll: selector => selector.includes('.user') ? blocks : [],
};
const blocks = [1000, 4000].map(y => ({
  y, offset: 0, length: 6, textContent: 'result', isConnected: true, parentElement: transcript,
  closest: () => null,
  classList: { add() {}, remove() {} },
  scrollIntoView() { conversation.scrollTop = this.y - 150; },
  getBoundingClientRect() { return { top: this.y - conversation.scrollTop }; },
}));
const state = { session: { id: 1 }, followTail: true, reviewing: false };
const dom = { transcript, conversation, jumpLatest: {} };
const schedule = () => {};
const { pin, trackReadingPosition, reflow } = conversationHistory(state, dom, schedule, schedule);
const search = chatFind({ $, state, dom, pin, schedule });
search.sync();
search.open();
$('find-text').value = 'result';
$('find-text').dispatchEvent(new Event('input'));
assert.equal($('find-count').textContent, '2 of 2');
assert.equal(state.followTail, false);
blocks[1].y += 19000;
resize();
assert.equal(blocks[1].getBoundingClientRect().top, 150, 'a deferred layout keeps the match in view');
// The code block stays in place, but the match inside it moves as its
// long lines wrap and the viewport gets shorter.
transcript.children = blocks;
reflow();
blocks[1].offset = 1200;
conversation.clientHeight = 160;
resize();
assert.equal(blocks[1].getBoundingClientRect().top + blocks[1].offset, 70);
// Unwrapping can shorten the transcript enough that the browser clamps
// scrollTop before the resize callback. This is not a manual scroll.
conversation.scrollHeight = 6000;
conversation.scrollTop = conversation.scrollHeight - conversation.clientHeight;
blocks[1].y = 4000;
blocks[1].offset = 120;
trackReadingPosition();
resize();
assert.equal(blocks[1].getBoundingClientRect().top + blocks[1].offset, 70);
conversation.scrollTop -= 60;
const manual = conversation.scrollTop;
trackReadingPosition();
blocks[1].y += 500;
resize();
assert.equal(conversation.scrollTop, manual, 'the reader can scroll away from a match');
$('find-tools').checked = true;
$('find-tools').dispatchEvent(new Event('change'));
$('find-prev').dispatchEvent(new Event('click'));
state.reviewing = true;
search.sync();
assert.equal($('find-open').hidden, true);
state.reviewing = false;
search.sync();
assert.equal($('find-open').hidden, false);
assert.equal($('chat-find').hidden, false);
assert.equal($('find-text').value, 'result');
assert.equal($('find-tools').checked, true);
assert.equal($('find-count').textContent, '1 of 2');
// A streaming tool rebuilds its card when new lines arrive. Keep the
// first result selected, including through a resize and a manual scroll.
function appendResult() {
  const block = blocks[0];
  const textContent = block.textContent + ' result';
  block.isConnected = false;
  blocks[0] = { ...block, isConnected: true, offset: block.offset + 80, textContent, length: textContent.length };
  mutate();
  resize();
}
appendResult();
assert.equal($('find-count').textContent, '1 of 3');
assert.equal(blocks[0].getBoundingClientRect().top + blocks[0].offset, 70);
conversation.scrollTop = 500;
trackReadingPosition();
appendResult();
assert.equal(conversation.scrollTop, 500);
$('find-next').dispatchEvent(new Event('click'));
assert.equal($('find-count').textContent, '2 of 4');
state.session = { id: 2 };
search.sync();
assert.equal($('chat-find').hidden, true);
assert.equal($('find-text').value, '');
assert.equal($('find-tools').checked, false);

// Outcome text is opt-in. The match can sit inside a nested disclosure.
const group = {parentElement:transcript};
const card = {parentElement:{closest: () => group}};
const summary = {closest: () => card, parentElement:transcript, getBoundingClientRect: () => ({top:0})};
const failed = {...blocks[0], parentElement:summary, textContent:'Failed', length:6};
transcript.querySelectorAll = selector => selector.includes('.tool-state') ? [failed] : [];
search.open();
$('find-text').value = 'failed';
$('find-text').dispatchEvent(new Event('input'));
assert.equal($('find-count').textContent, 'No matches');
$('find-tools').checked = true;
$('find-tools').dispatchEvent(new Event('change'));
assert.equal($('find-count').textContent, '1 of 1');
assert.ok(card.open && group.open);

// A result from the chat list loads back to its message, then shows it. The
// rows can reach the page after the chat itself is open.
{
  $('find-close').dispatchEvent(new Event('click'));
  const pages = [];
  const chat = { id: 9, offset: 230 };
  const later = { session: chat, followTail: true, reviewing: false };
  let rows = [];
  const page = { ...transcript, querySelectorAll: selector => selector.includes('.user') ? rows : [] };
  const block = { ...blocks[1], parentElement: page, textContent: 'the lifetime of it', length: 18, scrolled: 0, scrollIntoView() { this.scrolled++; } };
  const jump = chatFind({ $, state: later, dom: { ...dom, transcript: page }, pin, schedule,
    loadEarlier: async () => { pages.push(chat.offset); chat.offset = Math.max(0, chat.offset - 100); } });
  await jump.openAt(8, { match: 'lifetime', position: 0 });
  assert.equal($('chat-find').hidden, true, 'another chat was opened meanwhile');
  // A chat that is still loading says later how much of it is missing.
  chat.offset = 0;
  await jump.openAt(9, { match: '**lifetime** of', position: 60 });
  assert.deepEqual(pages, []);
  chat.offset = 230;
  mutate();
  await new Promise(resolve => setTimeout(resolve, 200));
  assert.deepEqual(pages, [230, 130], 'load only as far back as the message');
  assert.equal($('find-text').value, 'lifetime', 'search what the page shows, without Markdown');
  assert.equal($('find-count').textContent, 'No matches');
  rows = [block];
  mutate();
  await new Promise(resolve => setTimeout(resolve, 200));
  assert.equal($('find-count').textContent, '1 of 1');
  assert.equal(block.scrolled, 1, 'the message comes into view once it exists');
  mutate();
  await new Promise(resolve => setTimeout(resolve, 200));
  assert.equal(block.scrolled, 1, 'later updates leave the reader alone');
}
