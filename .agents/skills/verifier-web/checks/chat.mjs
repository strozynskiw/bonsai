import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';

const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { canSendMessage, ChatDrafts, ConversationUpdates, nearConversationEnd, resizeMessageInput } = await import(`${dir}/chat.js`);

// Simulate a switch via Mission control, where the textarea is initially hidden.
const listeners = new EventTarget();
globalThis.window = listeners;
const leave = () => {
  const event = new Event('beforeunload', { cancelable: true });
  // Node's generic Event lacks BeforeUnloadEvent's writable returnValue.
  Object.defineProperty(event, 'returnValue', { writable: true });
  return listeners.dispatchEvent(event);
};
const images = new Set();
const message = {
  value: '  ', clientWidth: 350, scrollTop: 54, selectionStart: 2, selectionEnd: 5, selectionDirection: 'backward',
  setSelectionRange(...range) { this.range = range; },
};
const drafts = new ChatDrafts(message, { ids: () => images.keys() });
drafts.capture(1);
assert.equal(leave(), true, 'whitespace alone needs no warning');
message.value = 'Ask me later';
drafts.offer(1, 'A restored message', 1);
assert.equal(message.value, 'Ask me later', 'a restored message never replaces typed text');
drafts.offer(8, 'Waits for its session', 1);
assert.equal(message.value, 'Ask me later');
drafts.capture(1);
drafts.switchTo(1, 8);
assert.equal(message.value, 'Waits for its session');
drafts.offer(8, 'Second', 8);
assert.equal(message.value, 'Waits for its session');
message.value = '';
drafts.switchTo(8, 1);
drafts.offer(9, undefined, 1);
const sent = drafts.capture(1);
assert.equal(leave(), false);
drafts.switchTo(1, null);
assert.equal(message.value, '');
message.clientWidth = 0;
message.scrollTop = 0;
drafts.switchTo(null, 1);
drafts.restoreScroll();
assert.equal(message.scrollTop, 0);
message.clientWidth = 350;
drafts.restoreScroll();
assert.equal(message.value, 'Ask me later');
assert.deepEqual(message.range, [2, 5, 'backward']);
assert.equal(message.scrollTop, 54);
message.scrollTop = 12;
drafts.restoreScroll();
assert.equal(message.scrollTop, 12, 'streaming renders leave the editor alone');
drafts.switchTo(1, 2);
message.value = 'Other draft';
drafts.capture(2);
assert.deepEqual([...drafts.ids], [1, 2]);
assert.equal(drafts.sent(1, sent, 2), false);
assert.equal(message.value, 'Other draft', 'a late receipt leaves the visible chat alone');
const previous = drafts.capture(2);
message.value = '';
drafts.capture(2);
assert.equal(leave(), true, 'the last draft was cleared');
message.value = 'Other draft';
const next = drafts.capture(2);
assert.equal(drafts.sent(2, previous, 2), false, 'retyping even identical text creates a new draft');
images.add(3);
drafts.update();
assert.equal(drafts.sent(2, next, 2), true);
assert.equal(message.value, '');
assert.deepEqual([...drafts.ids], [3]);
assert.equal(leave(), false, 'attachments alone need protection');
images.clear();
drafts.update();
assert.equal(leave(), true);
delete globalThis.window;

// Changing text size can reflow an unchanged draft without resizing its column.
const input = { clientWidth: 450, value: 'Keep my draft', style: {}, scrollHeight: 55 };
const computed = { fontSize: '15px', minHeight: '44px', maxHeight: '180px' };
const original = Object.getOwnPropertyDescriptor(globalThis, 'getComputedStyle');
try {
  Object.defineProperty(globalThis, 'getComputedStyle', { configurable: true, value: () => computed });
  resizeMessageInput(input);
  assert.equal(input.style.height, '55px');
  computed.fontSize = '18.75px';
  input.scrollHeight = 91;
  resizeMessageInput(input);
  assert.equal(input.style.height, '91px');
  input.value = '';
  input.placeholder = 'Reply to bonsai…';
  input.scrollHeight = 84;
  resizeMessageInput(input);
  assert.equal(input.style.height, '84px');
  input.placeholder = 'Draft…';
  input.scrollHeight = 52;
  resizeMessageInput(input);
  assert.equal(input.style.height, '52px', 'the shorter phone hint releases the extra line');
} finally {
  if (original) Object.defineProperty(globalThis, 'getComputedStyle', original);
  else delete globalThis.getComputedStyle;
}

const ready = { selected: true, text: 'Follow up' };
assert.equal(canSendMessage(ready), true);
for (const blocked of [
  { selected: false }, { text: '' }, { text: ' \n\t' },
  { readOnly: true }, { offline: true }, { sending: true }, { stopping: true },

]) {
  assert.equal(canSendMessage({ ...ready, ...blocked }), false, JSON.stringify(blocked));
}
assert.equal(canSendMessage({ ...ready, running: true }), true);
// Active goals accept steering, but never bypass connection or admission state.
assert.equal(canSendMessage({ ...ready, running: true, goalActive: true }), true);
for (const state of ['readOnly', 'offline', 'sending', 'stopping']) {
  assert.equal(canSendMessage({ ...ready, running: true, goalActive: true, [state]: true }), false, state);
}

assert.equal(nearConversationEnd({ scrollHeight: 1200, scrollTop: 600, clientHeight: 600 }), true);
assert.equal(nearConversationEnd({ scrollHeight: 1200, scrollTop: 560, clientHeight: 600 }), true);
assert.equal(nearConversationEnd({ scrollHeight: 1200, scrollTop: 400, clientHeight: 600 }), false);
// A hidden chat cannot change the remembered follow state on a route switch.
assert.equal(nearConversationEnd({ scrollHeight: 0, scrollTop: 0, clientHeight: 0 }), false);
assert.equal(nearConversationEnd({ scrollHeight: 200, scrollTop: 0, clientHeight: 600 }), true);
console.log('chat admission and scroll checks passed');

const updates = new ConversationUpdates();
const reply = { key: 'assistant-1', version: 1 };
updates.reset([reply]);
assert.equal(updates.observe([reply], [], false), 0, 'opening history is not new work');
for (let version = 2; version < 20; version++) {
  assert.equal(updates.observe([{ ...reply, version }], [], false), 1, 'streaming counts once per item');
}
const tool = { key: 'tool-2', version: 0 };
assert.equal(updates.observe([{ ...reply, version: 19 }, tool], [{ request_id: 7 }], false), 3);
const older = { key: 'user-50', version: 0 };
updates.remember([older]);
assert.equal(updates.observe([older, { ...reply, version: 19 }, tool], [{ request_id: 7 }], false), 3, 'paging preserves unread work');
assert.equal(updates.observe([older, tool], [], false), 1, 'discarded output and closed prompts stop counting');
assert.equal(updates.observe([older, tool], [], true), 0, 'jumping to latest clears the count');
assert.equal(updates.observe([older, tool], [], false), 0);
updates.reset([{ key: 'assistant-1', version: 0 }]);
assert.equal(updates.observe([{ key: 'assistant-1', version: 0 }], [], false), 0, 'resync establishes a fresh baseline');
updates.reset();
assert.equal(updates.observe([], [], true), 0, 'session changes discard the previous count');
console.log('unread conversation checks passed');
