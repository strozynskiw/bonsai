import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { activityDetails } = await import(`${dir}/view.js`);
const { emptySession, applyEvent, applySnapshot } = await import(`${dir}/store.js`);

const sandbox = 'commands offline · web tools blocked · Bonsai can handle eligible localhost and selected HTTPS reads';
const live = applySnapshot(emptySession(7), { session_id: 7, sandbox });
assert.equal(live.sandbox, sandbox);
assert.ok(!applySnapshot(live, { session_id: 7, state: 'unloaded' }).sandbox);

const context = activityDetails({ name: 'web_fetch', content: { type: 'context', provenance: { type: 'untrusted', source: '<script>external</script>' }, content: '<b>inert</b>' } });
assert.equal(context.state, 'Done', 'the status says whether the step finished');
assert.equal(context.untrusted, true);
assert.equal(context.text, '<b>inert</b>');
assert.equal(context.subject, '<script>external</script>');
assert.equal(activityDetails({ content: { type: 'context', provenance: { type: 'trusted' } } }).untrusted, false);
const wait = message => activityDetails({ content: { type: 'wait', message } }).text;
assert.equal(wait('Waiting for bg-1 after version 44.'), 'Waiting for background task bg-1.');
assert.equal(wait('Waiting for term-2 from semantic version 3.'), 'Waiting for terminal term-2.');
assert.equal(wait('Waiting for bg-1 after version 44. More'), 'Waiting for bg-1 after version 44. More');
assert.equal(activityDetails({ content: { type: 'wait', message: 'Waiting for work' } }).text, 'Waiting for work');
assert.equal(activityDetails({ name: 'agent', preview: 'sub-1: started' }), null, 'never parse human text into references');
assert.equal(activityDetails({ content: { type: 'subagent', subtask_id: 'sub-1' } }).state, 'Recorded', 'a tool launch result alone does not prove a live child');
assert.equal(activityDetails({ args: '{partial', inspection: { kind: 'subagent', task_id: 'sub-1', state: 'failed' } }).state, 'Failed');
for (const args of ['null', '[]', '1', '"text"']) assert.equal(activityDetails({ args, inspection: { kind: 'subagent' } }).subject, 'Delegated work');

const s = emptySession(4);
for (const id of ['first', 'second']) {
  applyEvent(s, { kind: 'tool_started', id: 'reused', name: 'bash', arguments: '{"command":"make"}' });
  applyEvent(s, { kind: 'tool_result', id: 'reused', result: { status: 'started', content: { type: 'background_task', task_id: 'bg-1' }, inspection: { id, kind: 'background_task', task_id: 'bg-1', state: 'running' } } });
}
applyEvent(s, { kind: 'inspection', inspection: { id: 'first', kind: 'background_task', task_id: 'bg-1', state: 'succeeded' } });
assert.equal(s.items[0].inspection.state, 'succeeded');
assert.equal(s.items[1].inspection.state, 'running');
applyEvent(s, { kind: 'tool_result', id: 'reused', result: { status: 'succeeded', content: { type: 'content', parts: [] } } });
assert.equal(s.items[1].inspection.id, 'second', 'legacy completion keeps the typed reference');
const versions = s.items.map(item => item.version);
applyEvent(s, { kind: 'inspection', inspection: { id: 'unknown', state: 'failed' } });
assert.deepEqual(s.items.map(item => item.version), versions);
const saved = applySnapshot(emptySession(4), { session_id: 4, transcript: [{ type: 'tool_activity', data: { id: 't', name: 'agent', tool_result: { inspection: { id: 'saved', kind: 'subagent', state: 'succeeded' } } } }] });
assert.equal(saved.items[0].inspection.id, 'saved');
console.log('typed activity and inspection identity checks passed');
