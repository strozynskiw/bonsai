import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { emptySession, applyEvent, applySnapshot, prependTranscript } = await import(`${dir}/store.js`);
const { commandDuration } = await import(`${dir}/view.js`);
const commandDetails = item => ({
  content: item.content, args: item.args, duration: commandDuration(item.timing),
});

// The live sink emits replacement previews, including its rolling head/tail.
const live = emptySession(4);
applyEvent(live, { kind: 'tool_started', id: 'terminal', name: 'bash', arguments: '{}' });
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: '[authorization] allow · low' });
assert.equal(live.items[0].output ?? '', '', 'an audit line is not output');
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: 'one\n' });
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: 'one\ntwo\n' });
assert.equal(live.items[0].output, 'one\ntwo\n');
const version = live.items[0].version;
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: 'one\ntwo\n' });
assert.equal(live.items[0].version, version, 'unchanged output is not an unread update');
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: 'a'.repeat(70 * 1024) });
assert.equal(live.items[0].output.length, 64 * 1024);
applyEvent(live, { kind: 'tool_output', id: 'terminal', text: 'head\n[middle omitted]\nnew tail\n' });
assert.equal(live.items[0].output, 'head\n[middle omitted]\nnew tail\n', 'the tail still updates after the size cap');
applyEvent(live, { kind: 'tool_output', id: 'missing', text: 'unmatched' });
assert.equal(live.items.length, 1);

const timing = {started_at_ms:1700000000000,finished_at_ms:1700000001250,legacy_duration_ms:1250};
const result = {status:'succeeded',content:{type:'command',stdout:'passed',stderr:'',exit_code:0}};
applyEvent(live, {kind:'tool_result',id:'terminal',result,timing});
const transcript = [{type:'execution_group',data:{tools:[{id:'terminal',name:'bash',arguments:'{}',status:'succeeded',tool_result:result,timing}]}}];
const saved = applySnapshot(emptySession(4), {transcript});
assert.deepEqual(commandDetails(live.items[0]), commandDetails(saved.items[0]), 'live and reconnected commands show the same duration');
assert.equal(commandDetails(saved.items[0]).duration, '1.3 s');
const paged = emptySession(4);
prependTranscript(paged, transcript, 0);
assert.deepEqual(commandDetails(paged.items[0]), commandDetails(saved.items[0]), 'older pages preserve command chronology');
applyEvent(live, {kind:'tool_started',id:'terminal',name:'bash',arguments:'{}'});
assert.equal(live.items[1].timing, null, 'a reused provider call id cannot inherit the prior duration');
applyEvent(live, {kind:'tool_result',id:'terminal',result});
assert.equal(commandDetails(live.items[1]).duration, null, 'older live servers do not fabricate elapsed time');
// A command that rewrote files keeps its output and carries their diffs.
const changes = {path:'a.py',status:'modified',added_lines:2,removed_lines:1,hunks:[],
  additional_files:[{path:'b.py',status:'created',added_lines:3,removed_lines:0,hunks:[]}]};
const { collectChanges } = await import(`${dir}/review.js`);
const wrote = {...result, status:'failed', changes};
applyEvent(live, {kind:'tool_started',id:'script',name:'bash',arguments:'{}'});
applyEvent(live, {kind:'tool_result',id:'script',result:wrote,timing});
const reloaded = applySnapshot(emptySession(4), {transcript:[
  {type:'tool_activity',data:{id:'script',name:'bash',arguments:'{}',status:'failed',tool_result:wrote,timing}}]});
for (const session of [live, reloaded]) {
  assert.equal(session.items.at(-1).diff ?? null, null, 'a command is not shown as an edit');
  assert.deepEqual([...session.files], [['a.py',{added:2,removed:1}],['b.py',{added:3,removed:0}]]);
  assert.deepEqual([...collectChanges(session.items).keys()], ['a.py','b.py']);
}
console.log('replacement tool output checks passed');
