import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';

const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { canSendMessage, nearConversationEnd } = await import(`${dir}/chat.js`);

const ready = { selected: true, text: 'Follow up' };
assert.equal(canSendMessage(ready), true);
for (const blocked of [
  { selected: false }, { text: '' }, { text: ' \n\t' },
  { readOnly: true }, { offline: true }, { sending: true }, { stopping: true },
  { running: true },
]) {
  assert.equal(canSendMessage({ ...ready, ...blocked }), false, JSON.stringify(blocked));
}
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
