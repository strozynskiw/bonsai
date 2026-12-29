import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { parseRoute, routePath } = await import(`${dir}/route.js`);
const { planLabel, filterPlans, appendPlans, planCounts, libraryError } = await import(`${dir}/plans.js`);
const { saveState, saveStatus } = await import(`${dir}/plan.js`);
const { Api } = await import(`${dir}/api.js`);

for (const savedPlan of [null, 7]) {
  const route = { session: null, review: false, plan: false, library: true, savedPlan };
  assert.deepEqual(parseRoute(routePath(route)), route);
}
for (const bad of ['/plans/', '/plans/0', '/plans/01', '/plans/nope', '/plans/7/edit', '/plans/9999999999999999']) assert.equal(parseRoute(bad).library, undefined);
const plans = [{ id: 1, title: 'Parser refactor', branch: 'main', status: 'draft' }, { id: 2, title: 'Memory work', branch: 'feature/memory', status: 'started' }];
assert.deepEqual(filterPlans(plans, 'parser main').map((p) => p.id), [1]);
assert.deepEqual(filterPlans(plans, 'started memory').map((p) => p.id), [2]);
assert.deepEqual(filterPlans(plans, 'missing'), []);
assert.equal(planLabel({ title: ' ' }), 'Untitled plan');
assert.equal(planCounts({ section_count: 1, task_count: 1 }), '1 section · 1 task');
assert.equal(planCounts({ section_count: 2, task_count: 0 }), '2 sections · 0 tasks');
assert.deepEqual(appendPlans(plans, [{ ...plans[0], title: 'Updated' }, { id: 3, title: 'Another' }]).map((p) => [p.id, p.title]), [[1, 'Updated'], [2, 'Memory work'], [3, 'Another']]);
assert.equal(saveState({ plan: null, readOnly: false }).ok, false);
assert.equal(saveState({ plan: { title: 'Title only' }, readOnly: false }).ok, false);
const plan = { title: 'Parser', tasks: [{ text: 'Implement', done: false }], revision: 3 };
assert.equal(saveState({ plan, readOnly: false }).ok, true);
assert.equal(saveState({ plan, readOnly: true }).ok, false);
assert.equal(saveStatus(plan, 3), 'Saved');
assert.equal(saveStatus({ ...plan, revision: 4 }, 3), 'Unsaved changes');
assert.equal(saveStatus(plan, null), '');
assert.match(libraryError('scope_denied', 'open'), /control/);
assert.match(libraryError('interrupted_acceptance', 'open'), /Check Mission control/);

// After a response is lost, retry the same accepted open/save request. A
// subsequent intentional open or a new revision gets its own request id.
const originalFetch = globalThis.fetch;
const requests = [];
let loseResponse = true;
try {
  globalThis.fetch = async (url, options) => {
    requests.push({ url, body: JSON.parse(options.body) });
    if (loseResponse) { loseResponse = false; throw new TypeError('connection lost'); }
    return new Response(JSON.stringify({ session_id: 7 }), { headers: { 'Bonsai-API-Version': 'experimental-v0' } });
  };
  const api = new Api('synthetic-token');
  await assert.rejects(api.openSavedPlan(1));
  await api.openSavedPlan(1);
  assert.equal(requests[0].body.request_id, requests[1].body.request_id);
  await api.openSavedPlan(1);
  assert.notEqual(requests[1].body.request_id, requests[2].body.request_id);
  loseResponse = true;
  await assert.rejects(api.savePlan(7, 3));
  await api.savePlan(7, 3);
  assert.equal(requests[3].body.request_id, requests[4].body.request_id);
  await api.savePlan(7, 4);
  assert.notEqual(requests[4].body.request_id, requests[5].body.request_id);
  const comment = { intent:'revise', text:'Explain the risk', selection:{revision:1,target:{kind:'title'},start:0,end:6,quote:'Parser'} };
  loseResponse = true;
  await assert.rejects(api.commentPlan(7, comment));
  await api.commentPlan(7, comment);
  assert.equal(requests[6].body.request_id, requests[7].body.request_id);
  assert.deepEqual(requests[7].body.comment, comment);
  await api.commentPlan(7, {...comment, text:'Different comment'});
  assert.notEqual(requests[7].body.request_id, requests[8].body.request_id);
  await api.setPlanTask(7, { revision: 4, phase: 0, index: 1, status: 'in_progress' });
  assert.equal(requests[9].body.status, 'in_progress');
  assert.equal('done' in requests[9].body, false);
  await api.setPlanTask(7, { revision: 5, phase: null, index: 0, done: true });
  assert.equal(requests[10].body.done, true);
  assert.equal('status' in requests[10].body, false);

  // Only an acknowledged rollback releases the save ID. Losing the receipt
  // can produce the same internal error after the library write committed.
  for (const [status, code, rolledBack] of [
    [409, 'plan_not_saved', true],
    [409, 'interrupted_acceptance', false],
    [409, 'request_conflict', false],
    [500, 'internal_error', false],
    [500, 'plan_not_saved', false],
  ]) {
    const ids = [];
    globalThis.fetch = async (_, options) => {
      ids.push(JSON.parse(options.body).request_id);
      const headers = { 'Bonsai-API-Version': 'experimental-v0' };
      return ids.length === 1
        ? Response.json({error:{code, message:'private diagnostic'}}, {status, headers})
        : Response.json({revision: 8}, {headers});
    };
    await assert.rejects(api.savePlan(7, 8), error => error.code === code);
    assert.equal(ids.length, 1, 'never retry without a new Save');
    await api.savePlan(7, 8);
    assert.equal(ids.length, 2);
    assert.equal(ids[0] !== ids[1], rolledBack, code);
  }
  const { planSaveError } = await import(dir + '/plan.js');
  assert.match(planSaveError('plan_not_saved'), /Save again/);
  assert.match(planSaveError('scope_denied'), /control/);
  assert.match(planSaveError('plan_changed'), /Review/);
  for (const code of ['internal_error', 'interrupted_acceptance', 'private diagnostic', undefined]) {
    const text = planSaveError(code);
    assert.match(text, /Check Saved plans/);
    assert.doesNotMatch(text, /Not saved|private|internal_error|interrupted_acceptance/i);
  }
} finally { globalThis.fetch = originalFetch; }
console.log('saved plan library checks passed');
