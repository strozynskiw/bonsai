import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { emptySession, applySnapshot, prependTranscript, applyEvent } = await import(`${dir}/store.js`);

const user = (text) => ({ type: 'user_message', data: { text } });
const { ConversationUpdates } = await import(`${dir}/chat.js`);

// Loading a command from a prior page must refresh its cached result card.
{
  const { reportVerification } = await import(`${dir}/view.js`);
  const report = {verification:{status:'passed',checks:[
    {command:'cargo test',tool_call_id:'call',exit_code:0,status:'passed'},
  ]},verification_evidence:{freshness:'fresh'}};
  const session = applySnapshot(emptySession(8), {state:'idle',offset:2,total:3,
    transcript:[{type:'completion_report', data:report}]});
  const completion = session.items[0], before = completion.version;
  const updates = new ConversationUpdates();
  updates.reset(session.items);
  assert.equal(reportVerification(report, session.items).checks[0].target, null);
  updates.remember(prependTranscript(session, [user('test'), {type:'tool_activity',data:{
    id:'call',name:'bash',arguments:'{"command":"cargo test"}',status:'succeeded',
    tool_result:{content:{type:'command',stdout:'passed',exit_code:0}},
  }}], 0));
  assert.equal(updates.observe(session.items, [], false), 0, 'revealing a log is not a new message');
  assert.notEqual(completion.version, before);
  assert.equal(reportVerification(report, session.items).checks[0].target, session.items[1].key);
  for (const owner of [report.verification, report.verification.checks[0]]) {
    owner.shared_job_key = 'another-run';
    assert.equal(reportVerification(report, session.items).checks[0].target, null,
      'a shared check cannot claim local output with the same call ID and command');
    delete owner.shared_job_key;
  }
}

// A long session arrives as its newest entries, with where they start.
const tail = applySnapshot(emptySession(7), { state: 'idle', offset: 250, total: 252, transcript: [user('new 1'), user('new 2')] });
assert.equal(tail.offset, 250);
assert.deepEqual(tail.items.map((i) => i.text), ['new 1', 'new 2']);

// Older pages go in front, in order, with keys that never collide.
prependTranscript(tail, [user('old 1'), user('old 2')], 248);
assert.equal(tail.offset, 248);
assert.deepEqual(tail.items.map((i) => i.text), ['old 1', 'old 2', 'new 1', 'new 2']);
assert.equal(new Set(tail.items.map((i) => i.key)).size, 4);

// Live events still append after paging.
applyEvent(tail, { kind: 'user_message', text: 'live' });
assert.equal(tail.items.at(-1).text, 'live');
assert.equal(new Set(tail.items.map((i) => i.key)).size, 5);

// A short session starts at the beginning: nothing earlier to show.
assert.equal(applySnapshot(emptySession(8), { transcript: [user('only')] }).offset, 0);

const { conversationHistory } = await import(`${dir}/console.js`);
let resized;
const observed = new Set();
globalThis.ResizeObserver = class {
  constructor(callback) { resized = callback; }
  observe(element) { observed.add(element); }
};
const requests = [];
const state = {
  session: tail, followTail: true, updates: new ConversationUpdates(),
  api: { session: (id, offset, limit) => new Promise((resolve, reject) => {
    requests.push({ id, offset, limit, resolve, reject });
  }) },
};
state.updates.reset(tail.items);
const conversation = { scrollTop: 1400, scrollHeight: 2000, clientHeight: 600 };
let top = 36;
const anchor = { isConnected: true, getBoundingClientRect: () => ({ top }) };
const dom = { conversation, transcript: { children: [{}, {}, anchor] } };
let renders = 0;
const { trackReadingPosition, loadEarlier, reflow, revealItem } = conversationHistory(state, dom, () => {}, () => {
  renders++;
  top += 4500;
  conversation.scrollHeight += 4800; // 300px from a simultaneous live reply
});
assert.deepEqual(observed, new Set([dom.transcript, conversation]));
const scroll = y => { conversation.scrollTop = y; trackReadingPosition({ type: 'scroll' }); };
const page = (offset, length = 100) => ({
  session_id: 7, offset, transcript: Array.from({ length }, (_, i) => user(String(i + offset))),
});

// A growing composer or opening Find can shrink only the viewport.
// Follow the end until the reader opens a large log or wraps wide code.
conversation.clientHeight = 480;
resized();
assert.equal(conversation.scrollTop, conversation.scrollHeight);
for (const [growth, button] of [[44, 52], [180, 44]]) {
  scroll(1520);
  conversation.scrollHeight += growth;
  trackReadingPosition(null, 1);
  assert.equal(state.followTail, false);
  conversation.clientHeight -= button;
  resized();
  assert.equal(conversation.scrollTop, 1520, 'keep reading at the same line');
  conversation.scrollHeight -= growth;
  trackReadingPosition(null, 56);
  assert.equal(state.followTail, true, 'collapsing back to the end resumes following');
  conversation.clientHeight += button;
}
conversation.clientHeight = 600;
resized();

// Resizing the window reports a scroll before the observer runs.
scroll(conversation.scrollHeight - 600);
assert.equal(state.followTail, true);
const lines = conversation.scrollHeight;
conversation.clientHeight = 500;
conversation.scrollHeight += 300;
trackReadingPosition({ type: 'scroll' });
assert.equal(state.followTail, true, 'a smaller window is not the reader scrolling up');
resized();
assert.equal(conversation.scrollTop, conversation.scrollHeight, 'the end stays in view');
conversation.clientHeight = 600;
conversation.scrollHeight = lines;
resized();

// Only scrolling up near the top starts a request. Double clicks and
// additional scroll events during a request must not duplicate it.
scroll(1400);
scroll(200);
state.finding = true;
scroll(0);
assert.equal(requests.length, 0, 'revealing a match does not request history');
scroll(1400);
assert.equal(state.followTail, false, 'a match at the bottom stays put during streaming');
state.finding = false;
scroll(200);
conversation.scrollTop = 90;
trackReadingPosition(); // disclosure toggle
scroll(120);
assert.equal(requests.length, 0);
scroll(80);
scroll(30);
await loadEarlier();
assert.equal(requests.length, 1);
assert.deepEqual([requests[0].id, requests[0].offset, requests[0].limit], [7, 148, 100]);
applyEvent(tail, { kind: 'user_message', text: 'while reading' });
requests[0].resolve(page(148));
await Promise.resolve();
assert.equal(renders, 1);
assert.equal(conversation.scrollTop, 4530);
top = 36 - 54; // newly visible rows turned out shorter than the estimates
resized();
assert.equal(conversation.scrollTop, 4476);
top = 36 + 21;
resized();
assert.equal(conversation.scrollTop, 4497);
assert.equal(tail.offset, 148);
assert.equal(tail.items.at(-1).text, 'while reading');
assert.equal(state.updates.observe(tail.items, [], state.followTail), 1);

// Jumping to the end or hiding the chat while a request is pending wins.
for (const hidden of [false, true]) {
  const request = loadEarlier();
  if (hidden) conversation.clientHeight = 0;
  else state.followTail = true;
  requests.at(-1).resolve(page(48));
  await request;
  assert.equal(renders, 1);
  assert.equal(tail.paging, '');
  assert.equal(tail.offset, 148);
  conversation.clientHeight = 600;
}

// A failed or truncated page keeps the cursor. Only manual retry proceeds.
const failed = loadEarlier();
requests.at(-1).reject(new Error('offline'));
await failed;
assert.equal(tail.paging, 'failed');
scroll(10);
assert.equal(requests.length, 4);
for (const bad of [page(48, 99), page(49), { ...page(48), session_id: 8 }]) {
  const retry = loadEarlier();
  requests.at(-1).resolve(bad);
  await retry;
  assert.equal(tail.paging, 'failed');
  assert.equal(tail.offset, 148);
}
const retry = loadEarlier();
requests.at(-1).resolve(page(48));
await retry;
assert.equal(tail.offset, 48);
scroll(950);
resized();
assert.equal(conversation.scrollTop, 950);

// A new snapshot, even for the same session, owns a separate request.
const stale = loadEarlier();
const oldRequest = requests.at(-1);
state.session = applySnapshot(emptySession(7), { offset: 48, transcript: [user('fresh')] });
const current = loadEarlier();
oldRequest.reject(new Error('old network failure'));
await stale;
assert.equal(state.session.paging, 'loading');
assert.equal(requests.at(-1).limit, 48);
requests.at(-1).resolve(page(0, 48));
await current;
assert.equal(state.session.items[48].text, 'fresh');
assert.equal(state.session.offset, 0);
const count = requests.length;
await loadEarlier();
assert.equal(requests.length, count);

// Wrapping and changes to off-screen estimates should keep a new chat at the end.
state.followTail = true;
conversation.scrollHeight += 237;
resized();
assert.equal(conversation.scrollTop, conversation.scrollHeight);
scroll(900);
conversation.scrollHeight += 100;
resized();
assert.equal(conversation.scrollTop, 900);

// A layout toggle changes the width of all previous replies. Keep the
// first visible row steady through both the render and deferred wrapping.
conversation.getBoundingClientRect = () => ({ top: 50 });
top = 12;
dom.transcript.children = [
  { getBoundingClientRect: () => ({ bottom: 40 }) },
  { isConnected: true, getBoundingClientRect: () => ({ top, bottom: top + 90 }) },
];
reflow();
assert.equal(conversation.scrollTop, 5400);
top = 32;
resized();
assert.equal(conversation.scrollTop, 5420);
scroll(700);
resized();
assert.equal(conversation.scrollTop, 700);
// Review can cover the transcript while its width changes. An earlier
// message may grow or shrink after the review link receives focus.
anchor.scrollIntoView = ({block}) => {
  assert.equal(block, 'nearest');
  conversation.scrollTop = 1000;
  top = 300;
};
state.followTail = true;
let frame;
globalThis.requestAnimationFrame = fn => { frame = fn; };
globalThis.document = { activeElement: anchor };
revealItem(anchor);
conversation.scrollTop = 850;
frame();
assert.equal(conversation.scrollTop, 1000, 'correct for a clamped position after the first layout');
assert.equal(state.followTail, false);
top = 880;
resized();
assert.equal(conversation.scrollTop, 1580);
top = 70;
resized();
assert.equal(conversation.scrollTop, 1350);
scroll(900);
top = 800;
resized();
assert.equal(conversation.scrollTop, 900, 'a manual scroll wins');
revealItem(anchor);
document.activeElement = null;
conversation.scrollTop = 500;
frame();
assert.equal(conversation.scrollTop, 500, 'leaving the link cancels the second reveal');

// Review uses the same transcript pages while the chat is hidden. Loading
// history there must not move chat or make old messages count as new.
state.reviewing = true;
conversation.clientHeight = 0;
const beforeReview = renders;
for (const following of [false, true]) {
  state.followTail = following;
  const session = state.session = applySnapshot(emptySession(7), { offset: 2, transcript: [user('latest')] });
  state.updates.reset(session.items);
  const invalid = loadEarlier();
  requests.at(-1).resolve(page(0, 1));
  await invalid;
  assert.equal(session.paging, 'failed');
  const retry = loadEarlier();
  requests.at(-1).resolve(page(0, 2));
  await retry;
  assert.equal(session.offset, 0);
  assert.equal(session.paging, '');
  assert.deepEqual(session.items.map(item => item.text), ['0', '1', 'latest']);
  assert.equal(state.followTail, following);
  assert.equal(state.updates.observe(session.items, [], false), 0);
  assert.equal(renders, beforeReview);
}
state.session = applySnapshot(emptySession(7), { offset: 2, transcript: [user('latest')] });
const closing = loadEarlier();
state.reviewing = false;
conversation.clientHeight = 600;
requests.at(-1).resolve(page(0, 2));
await closing;
assert.equal(state.session.offset, 2, 'closing Review cancels its pending page');
assert.equal(state.session.paging, '');
// Compare logical rows rather than transient row keys. Absolute entry 1
// expands into two different running tools with the same provider call ID.
const activity = name => ({id:'reused', name, status:'running', arguments:'{}'});
const textEntry = (type, text) => ({type, data:{text}});
const followup = {type:'followup_message',data:{run_id:'r',request_id:'next',text:'next',state:'queued'}};
const history = [
  user('previous'),
  {type:'execution_group',data:{tools:[activity('read'),activity('grep')]}},
  followup,
  textEntry('reasoning_summary', 'withdrawn'),
  textEntry('assistant_message', 'partial'),
];
const snapshot = offset => applySnapshot(emptySession(7), {
  state:'running',run_id:'r',attempt_start:3,offset,transcript:history.slice(offset),
});
const rowsOf = s => s.items.map(({kind,text,status,name,queued}) => [kind,text,status,name,queued]);
{
  const full = snapshot(0);
  const paged = snapshot(4);
  prependTranscript(paged, history.slice(0,4), 0);
  for (const s of [full, paged]) {
    assert.equal(s.running.size, 2);
    assert.equal(s.tools.get('reused').name, 'grep');
    assert.equal(s.attemptItems.size, 2);
    assert.equal(s.followups.size, 1);
    applyEvent(s,{kind:'attempt_discarded'});
    applyEvent(s,{kind:'lifecycle',state:'idle'});
    assert.equal(s.attemptStart, null);
    assert.equal(s.running.size, 0);
    assert.deepEqual(s.items.filter(item => item.kind === 'tool').map(item => item.status), ['interrupted','interrupted']);
    assert.deepEqual(s.items.map(item => item.kind), ['user','tool','tool','user','retried']);
  }
  assert.deepEqual(rowsOf(full), rowsOf(paged));
}
{
  const s = snapshot(4);
  applyEvent(s,{kind:'followup_message',message:{...followup.data,state:'delivered'}});
  prependTranscript(s,history.slice(0,4),0);
  assert.equal(s.items.filter(item => item.requestId === 'next').length,1);
  assert.equal(s.queuedFollowups.size,0);
}

for (const transition of ['idle','new attempt','another session']) {
  state.followTail = false;
  const s = state.session = snapshot(3);
  state.updates.reset(s.items);
  const loading = loadEarlier();
  applyEvent(s,{kind:'attempt_discarded'});
  applyEvent(s,{kind:'lifecycle',state:'idle'});
  if (transition === 'new attempt') {
    applyEvent(s,{kind:'lifecycle',state:'running',run_id:'r2'});
    applyEvent(s,{kind:'attempt_started'});
    applyEvent(s,{kind:'assistant_delta',text:'new'});
  }
  if (transition === 'another session') state.session = emptySession(8);
  requests.at(-1).resolve({session_id:7,offset:0,transcript:history.slice(0,3)});
  await loading;
  if (transition === 'another session') {
    assert.deepEqual(state.session.items, []);
    assert.equal(s.offset, 3);
    continue;
  }
  assert.equal(s.offset, 0);
  assert.equal(s.items[0].text, 'previous');
  assert.equal(s.running.size, 0);
  assert.equal(s.items.some(item => item.text === 'withdrawn' || item.status === 'running'),false);
  assert.deepEqual([...s.attemptItems].map(item => item.text),transition === 'idle' ? [] : ['new']);
}
// Retraction across the page boundary preserves non-text entries at
// shifted indices. Only an authoritative snapshot knows their new offsets.
{
  state.followTail = false;
  const s = state.session = applySnapshot(emptySession(7), {
    state:'running',run_id:'r',attempt_start:1,offset:3,queued_followups:['next'],
    transcript:[textEntry('assistant_message','partial')],
  });
  const pending = loadEarlier();
  applyEvent(s,{kind:'attempt_discarded'});
  assert.equal(s.needsSnapshot,true);
  requests.at(-1).resolve({session_id:7,offset:0,transcript:[
    user('previous'),textEntry('reasoning_summary','withdrawn'),followup,
  ]});
  await pending;
  assert.equal(s.items.some(item => item.text === 'withdrawn'),false);
  assert.equal(s.offset,3);
  const next = state.session = applySnapshot(s, {
    state:'running',run_id:'r',offset:0,queued_followups:['next'],transcript:[user('previous'),followup],
  });
  assert.equal(next.needsSnapshot,false);
  assert.equal(next.followups.size,1);
  assert.equal(next.queuedFollowups.size,1);
}

// A result for an unseen row invalidates an in-flight page, even after idle.
{
  state.followTail = false;
  const s = state.session = applySnapshot(emptySession(7), {
    state:'running',run_id:'r',offset:1,transcript:[user('later')],
  });
  const pending = loadEarlier();
  const first = requests.at(-1);
  const tool = activity('read');
  applyEvent(s,{kind:'tool_result',id:tool.id,result:{status:'succeeded',preview:'done'}});
  applyEvent(s,{kind:'lifecycle',state:'idle'});
  first.resolve({session_id:7,offset:0,transcript:[{type:'tool_activity',data:tool}]});
  await Promise.resolve();
  assert.notEqual(requests.at(-1),first);
  requests.at(-1).resolve({session_id:7,offset:0,transcript:[{type:'tool_activity',
    data:{...tool,status:'succeeded',tool_result:{preview:'done'}}}]});
  await pending;
  assert.equal(s.items[0].status,'succeeded');
  assert.equal(s.items[0].preview,'done');
  assert.equal(s.running.size,0);
}
console.log('paging checks passed');

// A delegation may be on the previous page even without linked checks.
{
  const { reportVerification } = await import(`${dir}/view.js`);
  const report = { status:'failed', changed_files:[] };
  const session = applySnapshot(emptySession(7), {state:'idle', offset:2, total:3,
    transcript:[{type:'completion_report',data:report}]});
  const completion = session.items[0], before = completion.version;
  const older = [user('work'),{type:'tool_activity',data:{
    id:'batch',name:'agent',arguments:'{}',status:'failed',
  }}];
  prependTranscript(session, older, 0);
  assert.notEqual(completion.version, before, 'paging refreshes the parent receipt');
  assert.equal(reportVerification(report,session.items).delegated,true);
}
