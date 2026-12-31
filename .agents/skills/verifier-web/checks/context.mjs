// The context meter and the live answer that replaces itself.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { tokens, share, ContextSizes } = await import(`${dir}/context.js`);
const { applyEvent, applySnapshot, emptySession } = await import(`${dir}/store.js`);

assert.deepEqual([undefined, 0, 999, 1000, 1240, 48_600, 999_999, 1_250_000].map(tokens), ['0', '0', '999', '1k', '1.2k', '49k', '1000k', '1.3M']);
assert.deepEqual([[0, 100], [1, 1000], [500, 1000], [2000, 1000], [5, 0]].map(([used, limit]) => share({ used, limit })), [0, 1, 50, 100, 0]);

const kept = new Map();
const storage = { getItem: key => kept.get(key) ?? null, setItem: (key, value) => kept.set(key, value) };
const sizes = new ContextSizes(storage);
sizes.set(7, { used: 10, limit: 100 });
assert.deepEqual(new ContextSizes(storage).get(7), { used: 10, limit: 100 }, 'survives a reload');
assert.equal(sizes.get(8), null);
for (let id = 100; id < 320; id++) sizes.set(id, { used: 1, limit: 2 });
assert.equal(sizes.get(7), null, 'old chats make room');
assert.equal(new ContextSizes({ getItem: () => '{', setItem() {} }).get(7), null);
assert.doesNotThrow(() => new ContextSizes({ getItem: () => null, setItem() { throw new Error('full'); } }).set(1, { used: 1, limit: 2 }));

// Drafted text shows at once. The checked answer takes its place on the same
// row, so nothing jumps, and a withdrawn draft leaves nothing behind.
const session = applySnapshot(emptySession(1), { state: 'running', run_id: 'r1', transcript: [], draft: 'Hel',
  usage: { context_tokens: 5, context_limit: 10 } });
assert.deepEqual(session.context, { used: 5, limit: 10 });
const send = (type, text) => applyEvent(session, { kind: type, text });
assert.equal(session.draft.text, 'Hel', 'a reconnect keeps the text on screen');
const row = session.draft;
send('assistant_draft', 'lo');
assert.equal(session.draft.text, 'Hello');
send('assistant_delta', 'Hello.');
assert.equal(session.draft, null);
assert.equal(session.items.length, 1);
assert.equal(session.items.at(-1), row, 'the same row carries the final text');
assert.equal(row.text, 'Hello.');
send('assistant_draft', 'and then');
send('assistant_draft_withdrawn');
assert.equal(session.draft, null);
assert.ok(!session.items.some(item => item.text === 'and then'));
console.log('context checks passed');

// A dormant chat knows the configured window before usage is measured.
// This must not resume a runtime or pretend cumulative input tokens are usage.
{
  const { ContextView } = await import(`${dir}/context.js`);
  const meter = {dataset:{},querySelector:() => ({style:{}}),setAttribute(name,value) { this[name] = value; }};
  const label = {};
  const view = new ContextView({meter,label,sizes,root:{addEventListener(){}}});
  const stored = applySnapshot(emptySession(472), {state:'unloaded', usage:{prompt_tokens:120000}});
  const model = {provider_id:'one',model:'alias',model_choice:'real'};
  const groups = [{provider_id:'other',capabilities:{real:{context:64000}}},
    {provider_id:'one',capabilities:{real:{context:128000,sizes:{window:32000}}}}];
  view.renderMeter(stored, false, model, groups);
  assert.equal(label.textContent,'','a window size must not stand where usage is expected');
  assert.match(meter['aria-label'],/usage not known yet · 32k token window/);
  assert.equal(stored.context,null);
  applyEvent(stored,{kind:'usage',context_limit:32000,context_tokens:8000});
  view.renderMeter(stored,false,model,groups);
  assert.equal(label.textContent,'25%');
  view.renderMeter(emptySession(473),false,model,[]);
  assert.equal(label.textContent,'');
  assert.doesNotMatch(meter['aria-label'],/32k/);
}

// A cached percentage from a different window must not override this model.
{
  const { ContextView } = await import(`${dir}/context.js`);
  const meter = {dataset:{},querySelector:() => ({style:{}}),setAttribute(){}};
  const label = {};
  const view = new ContextView({meter,label,sizes,root:{addEventListener(){}}});
  const model = {provider_id:'one',model:'new'};
  const groups = [{provider_id:'one',capabilities:{new:{context:64000}}}];
  sizes.set(474, {used:16000,limit:32000});
  view.renderMeter(emptySession(474),false,model,groups);
  assert.equal(label.textContent,'');
}

// A server can list the selected model without supplying its capabilities.
// A cached percentage belongs to a provider and model even in that case.
{
  const { ContextView } = await import(`${dir}/context.js`);
  const meter = {dataset:{},querySelector:() => ({style:{}}),setAttribute(name,value) { this[name] = value; }};
  const label = {};
  const makeView = () => new ContextView({meter,label,sizes:new ContextSizes(storage),root:{addEventListener(){}}});
  const selected = {provider_id:'one',model:'alias',model_choice:'canonical'};
  const same = {provider_id:'one',model:'canonical'};
  const measured = applySnapshot(emptySession(475), {usage:{context_tokens:8000,context_limit:32000}});
  makeView().renderMeter(measured,false,selected,[]);
  assert.equal(label.textContent,'25%');
  const dormant = emptySession(475), view = makeView();
  view.renderMeter(dormant,false,same,undefined);
  assert.equal(label.textContent,'25%', 'the same canonical model keeps its cached usage without capabilities');
  view.renderMeter(dormant,false,{provider_id:'one',model:'different'},[]);
  assert.equal(label.textContent,'', 'a different model with no capabilities cannot borrow a previous reading');
  assert.doesNotMatch(meter['aria-label'],/25%|32k/);
  view.renderMeter(dormant,false,{provider_id:'other',model:'canonical'},[]);
  assert.equal(label.textContent,'', 'another provider can offer the same model name');
  const groups = [{provider_id:'one',capabilities:{canonical:{context:128000,sizes:{window:64000}}}}];
  view.renderMeter(dormant,false,same,groups);
  assert.equal(label.textContent,'', 'a configured window beats a stale cached percentage');
  view.renderMeter(measured,false,same,groups);
  assert.equal(label.textContent,'25%', 'an actual context measurement takes precedence over catalog metadata');
}

// Older entries contain only two numbers and cannot prove which model was measured.
{
  const { ContextView } = await import(`${dir}/context.js`);
  const meter = {dataset:{},querySelector:() => ({style:{}}),setAttribute(){}};
  const label = {};
  const legacy = new ContextSizes({getItem: () => '[[476,[16000,32000]]]'});
  const view = new ContextView({meter,label,sizes:legacy,root:{addEventListener(){}}});
  view.renderMeter(emptySession(476),false,{provider_id:'one',model:'unknown'},[]);
  assert.equal(label.textContent,'');
}

// A Context tab request can return after the selected model has changed.
{
  const { ContextView } = await import(`${dir}/context.js`);
  globalThis.document = {createElement: () => ({})};
  const meter = {dataset:{},querySelector:() => ({style:{}}),setAttribute(){}};
  const label = {}, root = {addEventListener(){},contains(){return false;},replaceChildren(){}};
  const view = new ContextView({meter,label,sizes,root,live:async () => true,changed(){},api:() => api});
  const dormant = emptySession(477);
  const old = {provider_id:'one',model:'old'}, selected = {provider_id:'one',model:'unknown'};
  let resolvePrevious;
  const previous = new Promise(resolve => { resolvePrevious = resolve; });
  const report = {context:{used:8000,limit:32000,categories:[]}};
  const api = {context:() => previous};
  view.renderMeter(dormant,true,old,[]);
  view.render(dormant,{visible:true,readOnly:false});
  const loading = view.loading;
  view.renderMeter(dormant,true,selected,[]);
  resolvePrevious(report);
  await loading;
  view.renderMeter(dormant,true,selected,[]);
  assert.equal(label.textContent,'', 'a response for the old model cannot populate the new cache');
  assert.equal(view.view,null);

  api.context = async () => ({context:{used:2000,limit:10000,categories:[]}});
  view.render(dormant,{visible:true,readOnly:false});
  await view.loading;
  view.renderMeter(dormant,true,selected,[]);
  assert.equal(label.textContent,'20%', 'a fresh context report populates the new model cache');
}
