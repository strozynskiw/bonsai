import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const {emptySession,applyEvent,applySnapshot} = await import(`${dir}/store.js`);
const session = emptySession(4);
applyEvent(session,{kind:'lifecycle',state:'running',run_id:'run'});
applyEvent(session,{kind:'status',text:'Calling model'});
applyEvent(session,{kind:'status',text:'Retrying connection'});
assert.equal(session.status,'Retrying connection');
assert.equal(session.items.length,0,'replaceable progress never appends chat rows');
applyEvent(session,{kind:'notice',text:'Verification skipped: no checks configured.'});
assert.equal(session.status,'Retrying connection','a durable notice does not replace active progress');
const snapshot = applySnapshot(emptySession(4),{state:'running',status:'Retrying connection',transcript:[
  {type:'command_output',data:{kind:'status',text:'Verification skipped: no checks configured.'}},
]});
assert.deepEqual(session.items,snapshot.items,'live and recorded notices render identically');
assert.equal(snapshot.status,session.status,'reconnect restores live progress without making it history');
applyEvent(snapshot,{kind:'lifecycle',state:'idle'});
assert.equal(snapshot.status,'');
assert.equal(snapshot.items.length,1,'terminal state retains intentional notices');
for (const state of ['idle','unloaded','failed']) {
  assert.equal(applySnapshot(emptySession(4),{state,status:'Old progress'}).status,'');
}
console.log('transient progress and durable notice checks passed');
