import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const {emptySession,applyEvent,applySnapshot,prependTranscript} = await import(`${dir}/store.js`);
const entry = (type,text) => ({type,data:{text}});
const event = (session,kind,text) => applyEvent(session,{kind,text});
const texts = session => session.items.filter(item => ['user','assistant','reasoning'].includes(item.kind)).map(item => item.text);

const reconnected = applySnapshot(emptySession(1),{offset:40,attempt_start:42,transcript:[
  entry('user_message','Previous request'),entry('assistant_message','Previous answer'),
  entry('reasoning_summary','Discarded reasoning'),entry('assistant_message','Discarded answer'),
]});
event(reconnected,'attempt_discarded');
assert.deepEqual(texts(reconnected),['Previous request','Previous answer'],'a mid-attempt snapshot must not turn old history into discardable output');
assert.equal(reconnected.items.at(-1).kind,'retried');
assert.equal(reconnected.items.at(-1).count,1);
event(reconnected,'attempt_discarded');
assert.equal(reconnected.items.filter(item=>item.kind==='retried').length,1,'a repeated discard has no new visible output');
event(reconnected,'attempt_started');
event(reconnected,'assistant_delta','Second partial answer');
event(reconnected,'attempt_discarded');
assert.equal(reconnected.items.at(-1).count,2,'consecutive discarded responses share one quiet notice');
event(reconnected,'attempt_started');
event(reconnected,'assistant_delta','Final answer');
event(reconnected,'completion');
event(reconnected,'attempt_discarded');
assert.equal(texts(reconnected).at(-1),'Final answer','terminal output cannot be withdrawn by a stale discard');

const paged = emptySession(2);
event(paged,'user_message','Current request');
event(paged,'attempt_started');
event(paged,'assistant_delta','Transient answer');
applyEvent(paged,{kind:'tool_started',id:'read',name:'read',arguments:'{}'});
applyEvent(paged,{kind:'followup_message',message:{run_id:'run',request_id:'next',text:'Keep this follow-up',state:'queued'}});
prependTranscript(paged,[entry('assistant_message','Earlier saved answer')],0);
event(paged,'attempt_discarded');
assert.deepEqual(texts(paged),['Earlier saved answer','Current request','Keep this follow-up'],'paging cannot shift an attempt boundary onto older text');
assert.equal(paged.tools.get('read').status,'running','tool evidence survives a discarded response');
assert.equal(paged.queuedFollowups.size,1);
assert.equal(paged.open.length,0);

const grouped = applySnapshot(emptySession(3),{offset:100,attempt_start:101,transcript:[
  {type:'execution_group',data:{tools:[{id:'a',name:'read',status:'succeeded'},{id:'b',name:'grep',status:'succeeded'}]}},
  entry('assistant_message','Withdraw this'),
]});
event(grouped,'attempt_discarded');
assert.equal(grouped.items.filter(item=>item.kind==='tool').length,2,'absolute entries are mapped before groups expand into view rows');
assert.deepEqual(texts(grouped),[]);

for (const floor of [90,100]) {
  const tail = applySnapshot(emptySession(4),{offset:100,attempt_start:floor,transcript:[entry('assistant_message','Partial tail')]});
  event(tail,'attempt_discarded');
  assert.deepEqual(texts(tail),[],'an attempt that starts before the page owns its visible text');
}
for (const floor of [null,undefined,-1,NaN,'0',Number.MAX_SAFE_INTEGER+1]) {
  const legacy = applySnapshot(emptySession(5),{attempt_start:floor,transcript:[entry('assistant_message','Saved history')]});
  event(legacy,'assistant_delta','New transient output');
  event(legacy,'attempt_discarded');
  assert.deepEqual(texts(legacy),['Saved history'],'absent or invalid metadata never authorizes deleting snapshot history');
}
const silent = emptySession(6);
event(silent,'attempt_started');
event(silent,'assistant_delta','  \n');
event(silent,'attempt_discarded');
assert.equal(silent.items.length,0,'empty retries do not add a notice');
console.log('provider attempt boundary checks passed');
