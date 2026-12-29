import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { inboxRows } = await import(dir + '/triage.js');
const { moveReply, replyQueue } = await import(dir + '/replies.js');
const { activityText } = await import(dir + '/view.js');
const { filterCommands } = await import(dir + '/palette.js');

const waiting = {id: 1, working: true, pending_interactions: 2, pending_questions: 1, completion_status: 'failed'};
const peers = [
  {label:'self', current:true, agents:[waiting]},
  {label:'loading', loading:true, agents:[waiting]},
  {label:'live', agents:[waiting, {id:2, completion_status:'failed'}]},
  {label:'closed', saved:true, agents:[waiting, {id:3, completion_status:'completed'}]},
];
const rows = inboxRows([waiting, {id:2, completion_status:'interrupted', task_ended_at_ms:11},
  {id:3, completion_status:'failed'}, {id:4, working:true, completion_status:'completed'}], peers, [{id:3}]);
assert.deepEqual(rows.map(r => r.label), ['1 approval · 1 question','1 approval · 1 question','Interrupted','Failed','Completed','Working']);
assert.equal(new Set(rows.map(r => r.key)).size, rows.length);
// A failed save needs attention even without a previous completion. It
// has no result to review, verify or replay from the current attempt.
for (const status of ['interrupted', 'failed', 'completed', null]) {
  const prior = {id: 5, completion_status: status, task_ended_at_ms: 20};
  const stale = {...prior, unsaved_result: true, checks_failed: true, changed_files: 3};
  const [notice] = inboxRows([stale], [], []);
  assert.equal(notice?.label, 'Result unsaved');
  assert.equal(notice.group, 1);
  assert.equal(notice.time, 20);
  assert.ok(!notice.reviewId, 'no actions or evidence for a previous report');
  assert.equal(inboxRows([stale], [], [{id: 5}]).length, 0);
  assert.equal(inboxRows([{...stale,working:true}], [], [])[0].label, 'Working');
  assert.equal(inboxRows([{...stale,...waiting}], [], [{id: 1}])[0].label, '1 approval · 1 question');
  if (status) {
    const [saved] = inboxRows([{...prior,unsaved_result:false}], [], []);
    assert.equal(saved.row.completion_status, status);
    assert.ok(saved.reviewId);
    assert.notEqual(saved.key, notice.key);
  }
}
assert.equal(activityText(waiting), 'Waiting for 2 requests');
assert.equal(activityText({progress_done:1,progress_total:3}), '1/3 · Working');
const calling = open => activityText({}, {pending:[], status:'Calling model', open});
assert.deepEqual([[], [{kind:'reasoning'}], [{kind:'assistant'}]].map(calling), ['Calling model', 'Thinking', 'Writing']);
assert.equal(activityText({}, {pending:[],todos:[{content:'Index',status:'completed'},{content:'Test',status:'in_progress'}]}), '1/2 · Test');
const peer = {id:'peer-project-7', sessionId:7, group:'Agent', label:'Build', keywords:'Peach'};
assert.deepEqual(filterCommands([peer], 'peach #7'), [peer]);
assert.deepEqual(filterCommands([peer], '#71'), []);

const a = {text:'A',images:[{key:'one'}]}, b = {text:'B',images:[]};
const queue = {items:[a,b], run:'start'};
assert.ok(moveReply(queue, b, 0));
assert.equal(moveReply(queue, {}, 1), false);
assert.deepEqual(queue.items, [b,a]);
const drafts = {replies:new Map([[1,queue]]), update(){}};
const sent = [];
const state = {sending:new Set(), api:{async message(...args) { sent.push(args); return {run_id:'next'}; }}};
const { flush } = replyQueue({state, drafts, blocked:()=>false, schedule(){}});
const row = {id:1,last_finished:{run_id:'start',status:'completed'}};
queue.editing = a;
flush([row]);
assert.equal(sent.length,0);
queue.editing = null;
flush([{...row,pending_interactions:1}]);
assert.equal(sent.length,0);
flush([row]); flush([row]);
assert.equal(moveReply(queue,a,0),false);
await Promise.resolve();
assert.equal(sent.length,1);
// Like any message, a reply runs at the chat's level when it goes out.
assert.deepEqual(sent[0].slice(0,4), [1,'B',null,[]]);
assert.equal(sent[0][4].after, 'start');
assert.ok(sent[0][4].request);
assert.deepEqual(queue.items,[a]);
const stopped = {id:1,last_finished:{run_id:'next',status:'interrupted'}};
flush([stopped]);
assert.ok(queue.paused);
queue.paused = false;
queue.interrupt = true;
flush([stopped]);
await Promise.resolve();
assert.deepEqual(sent[1].slice(0,4),[1,'A',null,a.images]);
assert.equal(sent[1][4].after, 'next');
assert.notEqual(sent[0][4].request, sent[1][4].request);
assert.equal(drafts.replies.size,0);
// A finished run without passing checks still lets the next reply go out. Only
// a failure or a stop holds it, and a chat missing from one poll just waits.
for (const [status, goes] of [['completed',1],['unverified',1],['blocked',1],['failed',0],['interrupted',0],['budget_exhausted',0]]) {
  const next = {items:[{text:status,images:[]}], run:'start'};
  drafts.replies.set(1, next);
  const before = sent.length;
  flush([]);
  assert.ok(!next.paused);
  flush([{id:1,last_finished:{run_id:'start',status}}]);
  await Promise.resolve();
  assert.equal(sent.length - before, goes, status);
  assert.equal(!!next.paused, !goes, status);
  drafts.replies.clear();
  state.sending.clear();
}
// A reply that joined a turn goes out again only when the turn never read it,
// and by itself only after a normal end. A lost answer never sends it twice.
for (const [status, answer, turns, paused] of [
  ['completed','finished',0,undefined], ['completed','interrupted',1,false], ['failed','interrupted',0,true]]) {
  const calls = [];
  const item = {text:'Use tabs',images:[],delivery:{into:'start',request:'join'}};
  const later = {text:'Later',images:[]};
  const joined = {items:[later], joined:[item], run:'start', paused:false};
  drafts.replies.set(1, joined);
  const settling = {session:null, sending:new Set(), api:{async message(...args) {
    calls.push(args);
    return args[4].into ? {run_id:'start',state:answer} : {run_id:'after',state:'accepted'};
  }}};
  const queueOf = replyQueue({state:settling, drafts, blocked:()=>false, schedule(){}});
  const live = {id:1,working:true,last_finished:null}, over = {id:1,last_finished:{run_id:'start',status}};
  queueOf.flush([live]);
  assert.equal(calls.length, 0, 'the running turn still owns the reply');
  queueOf.flush([over]); queueOf.flush([over]);
  await new Promise(setImmediate);
  assert.equal(calls.length, 1, 'one receipt check');
  assert.equal(calls[0][4].request, 'join');
  assert.deepEqual(joined.items.map(i => i.text), answer === 'finished' ? ['Later'] : ['Use tabs','Later'], 'order is kept');
  if (status === 'failed' || turns) {
    queueOf.flush([over]);
    await new Promise(setImmediate);
    assert.equal(calls.length - 1, turns, status + ' ' + answer);
    assert.equal(!!joined.paused, paused);
    if (turns) assert.deepEqual([calls[1][1], calls[1][4].after, calls[1][4].into], ['Use tabs','start',undefined]);
  }
  drafts.replies.clear();
}
console.log('Inbox scope, activity, peer search and reply delivery checks passed');

const { resultFacts, resultDetails } = await import(dir + '/outcomes.js');
const { localDefaults } = await import(dir + '/defaults.js');
const { modelFacts, modelChoices } = await import(dir + '/models.js');
const { testConnection } = await import(dir + '/providers.js');
const { failureHint } = await import(dir + '/chat.js');

const stored = new Map();
const storage = { getItem:k => stored.get(k), setItem:(k,v) => stored.set(k,v) };
const save = (key,id,remove=false) => localDefaults('one',{project:false,key,value:{id,remove}},storage).app;
const first = {id: 42, task_ended_at_ms:11, completion_status:'failed'};
const key = (row, peer=false) => inboxRows(peer ? [] : [row], peer ? [{label:'other',agents:[row]}] : [], [])[0].reviewId;
save('reviewed', key(first));
assert.deepEqual(localDefaults('two',null,storage).app.reviewed, [key(first,true)]);
assert.notEqual(key({...first,task_ended_at_ms:12}), key(first));
assert.deepEqual(save('reviewed',key(first),true).reviewed, []);
for (let i=0;i<10;i++) save('recentModels','provider/'+i);
assert.deepEqual(save('recentModels','provider/4').recentModels, [4,9,8,7,6,5,3,2].map(n=>'provider/'+n));
save('favorites','provider/same');
assert.deepEqual(save('favorites','other/same').favorites,['other/same','provider/same']);
const spec = {context:64000,features:['attachment','tool-call']};
assert.match(modelFacts(spec), /64,000 context.*Attachments.*Tools/);
assert.match(modelFacts(undefined), /No capability/);
const options = modelChoices({groups:[{provider_id:'a',label:'A',models:['chat','text'],capabilities:{chat:spec}}]},null,()=>{});
assert.deepEqual(filterCommands(options,'tools attachments',true).map(o=>o.id),['a/chat']);
const proof = {status:'passed',freshness:'fresh',total:3,passed:3};
assert.equal(resultFacts({changed_files:1,completion_verification:proof}),'1 file changed · 3 checks passed');
assert.match(resultFacts({completion_verification:{...proof,freshness:'stale'}}),/stale/);
assert.match(resultFacts({todos:{total:5,completed:2,cancelled:1}}),/2 remaining/);
const remote = {id:8, completion_status:'completed', checks_failed:true, checks_total:2, checks_passed:1,
  progress_total:4, progress_done:1, progress_cancelled:1};
assert.equal(inboxRows([], [{label:'peer',agents:[remote]}], [])[0].group, 1);
assert.match(resultFacts(remote),/Verification failed.*1[/]2 passed.*2 remaining/);
assert.match(activityText({quiet_minutes:4}),/No new events for 4 min/);
assert.doesNotMatch(activityText({quiet_minutes:1}),/No new events/);
const transcript = [{type:'assistant_message',data:{text:'another turn'}},
  {type:'user_message',data:{text:'fix the bug'}},
  {type:'completion_report',data:{status:'interrupted',changed_files:[{path:'app.js'}]}}];
assert.deepEqual(resultDetails({transcript,todos:[{status:'pending',content:'Verify'}]},'interrupted'),
  {lines:['fix the bug','app.js','Next · Verify'], error:false});
assert.match(resultDetails({transcript},'completed').lines[0],/changed/);
const missing = {type:'completion_report',data:{status:'failed',caveats:['Missing edit']}};
const failed = {type:'error',data:{error:{detail:'HTTP 401'}}};
const request = transcript[1];
const reply = {type:'assistant_message',data:{text:'I will check.'}};
assert.deepEqual(resultDetails({transcript:[failed,request,reply,missing]},'failed','fix the bug'),
  {lines:['Missing edit','I will check.'],error:false}, 'an earlier error cannot offer provider repair');
const repair = resultDetails({transcript:[request,failed,missing]},'failed');
assert.equal(repair.error,true);
assert.match(repair.lines[0],/reconnect/);
assert.ok(!resultDetails({transcript:[request,failed,missing,request]},'failed').error);
assert.match(failureHint('HTTP 401'),/reconnect/);
assert.match(failureHint('HTTP 429'),/Wait/);
const probe = {}, status = {};
await testConnection({testProvider:async () => ({status:'unauthorized'})},'a',probe,status);
assert.match(status.textContent,/Login rejected/);
await testConnection({testProvider:async () => { throw new Error('secret'); }},'a',probe,status);
assert.doesNotMatch(status.textContent,/secret/);
assert.equal(probe.disabled,false);
