import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { groupActivity, reportTools } = await import(`${dir}/view.js`);

const read = {kind:'tool', key:'read', name:'read', status:'succeeded'};
const write = {...read, key:'edit', name:'edit', diff:{path:'one'}};
const command = {...read, key:'command', name:'bash'};
const receipt = {kind:'answered', key:'answer', decision:'allow_once'};
const run = [read, write, receipt, command];
const [timeline] = groupActivity(run);
assert.deepEqual(timeline.tools, run);
assert.notEqual(groupActivity([...run, {...command,key:'next'}])[0].version, timeline.version);

const another = {...receipt, key:'answer-2'};
assert.deepEqual(groupActivity([receipt, command]), [receipt, command]);
const [approvals, following] = groupActivity([receipt, another, command, read]);
assert.deepEqual(approvals.tools, [receipt, another]);
assert.deepEqual(following.tools, [command, read]);

// One-time grants may fold with a tool, but never swallow a prompt, an
// enduring permission change, failed command or background task.
for (const visible of [
  {...receipt, decision:'deny'}, {...receipt, decision:'allow_for_project'},
  {...receipt, decision:'allow_for_session'}, {...receipt, decision:'allow_similar'},
  {kind:'permission', decision:'allow_once'}, {kind:'status'}, {kind:'question'},
  {...receipt, decision:undefined}, {...command, status:'running'},
  {...command, status:'failed'}, {...command, status:'interrupted'},
  {...command, content:{type:'background_task'}}, {...command, content:{type:'subagent'}},
  {kind:'user'}, {kind:'error'}, {kind:'assistant'},
]) {
  const groups = groupActivity([read,write,visible,read,command]);
  assert.equal(groups.length, 3);
  assert.equal(groups[1], visible);
  assert.deepEqual(groupActivity([receipt, visible, another]), [receipt, visible, another]);
}

const result = {kind:'completion', report:{status:'completed'}};
const next = {kind:'completion', report:{status:'completed'}};
const history = [command, {kind:'user'}, read,write,result,command,{kind:'retried'},write,next,read];
assert.deepEqual([...reportTools(result.report, history)], [write, read]);
assert.deepEqual([...reportTools(next.report, history)], [write]);
assert.deepEqual([...reportTools(undefined, history)], [read]);
assert.deepEqual([...reportTools({...result.report}, history)], []);
