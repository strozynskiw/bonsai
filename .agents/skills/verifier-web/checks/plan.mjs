import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { planIsEmpty, planParts, draftingKey, planToMarkdown, findingWhere, orderFindings, startState, plannerChat } = await import(`${dir}/plan.js`);
const { applyEvent, applySnapshot, emptySession } = await import(`${dir}/store.js`);
const { MODES } = await import(`${dir}/mission.js`);

const plan = (extra = {}) => ({ title: '', sections: [], questions: [], tasks: [], phases: [], findings: [], revision: 0, ...extra });

// Empty means nothing a reader sees.
assert.equal(planIsEmpty(null), true);
assert.equal(planIsEmpty(plan()), true);
assert.equal(planIsEmpty(plan({ title: 'x' })), false);

// Parts in reading order; flat tasks only without phases.
const phased = plan({
  title: 'Gemini transport',
  sections: [{ heading: 'Goal', body: 'Add Gemini.' }, { heading: 'Approach', body: 'New `Protocol`.' }],
  phases: [{ name: 'Wire format', tasks: [{ text: 'DTOs', done: true }, { text: 'Translate', done: false }] }, { name: 'Streaming', tasks: [] }],
  tasks: [{ text: 'ignored when phased', done: false }],
  questions: ['Which models?'],
  revision: 3,
});
assert.deepEqual(planParts(phased).map((p) => [p.key, p.label]), [
  ['section-0', 'Goal'], ['section-1', 'Approach'], ['phase-0', 'Phase 1 · Wire format'], ['phase-1', 'Phase 2 · Streaming'], ['questions', 'Open questions'],
]);
assert.deepEqual(planParts(plan({ tasks: [{ text: 'a', done: false }] })).map((p) => p.key), ['tasks']);

// The drafting part is the last one that changed; same revision → none.
const next = structuredClone(phased);
next.revision = 4;
next.phases[1].tasks.push({ text: 'Parse chunks', done: false });
assert.equal(draftingKey(phased, next), 'phase-1');
assert.equal(draftingKey(phased, phased), null);
assert.equal(draftingKey(null, phased), 'questions');
next.sections[0].body = 'Add Gemini as a transport.';
assert.equal(draftingKey(phased, next), 'phase-1');

// Markdown export.
const md = planToMarkdown(phased);
assert.ok(md.startsWith('# Gemini transport\n\n## Goal\n\nAdd Gemini.\n\n## Approach'), md);
assert.ok(md.includes('## Phase 1 · Wire format\n\n- [x] DTOs\n- [ ] Translate'));
assert.ok(!md.includes('ignored when phased'));
assert.ok(md.includes('## Open questions\n\n- Which models?'));
assert.equal(planToMarkdown(plan()), '# Plan\n');

// Findings: open first by severity, then resolved; locations.
const findings = [
  { severity: 'nit', issue: 'a', resolved: false },
  { severity: 'blocker', issue: 'b', resolved: true },
  { severity: 'major', issue: 'c', resolved: false, file: 'src/x.rs', line: 4 },
];
assert.deepEqual(orderFindings(findings).map((f) => f.issue), ['c', 'a', 'b']);
assert.equal(findingWhere(findings[2]), 'src/x.rs:4');
assert.equal(findingWhere({ line: 2 }), 'line 2');
assert.equal(findingWhere({}), '');
assert.ok(planToMarkdown(plan({ findings })).includes('- ~~[blocker] b~~'));

// Start coding needs a plan, an idle session and the checkout.
assert.equal(startState({ plan: phased, running: false, readOnly: false }).ok, true);
assert.equal(startState({ plan: phased, running: true, readOnly: false }).ok, false);
assert.equal(startState({ plan: phased, running: false, readOnly: true }).ok, false);
assert.deepEqual(startState({ plan: plan(), running: false, readOnly: false }), { ok: false, why: 'No plan yet' });

// Running in parallel needs two open tasks that can be told apart.
{
  const { canSplit } = await import(`${dir}/plan.js`);
  const task = (id, done = false) => ({ id, text: 'x', done });
  assert.equal(canSplit(plan({ tasks: [task('a'), task('b')] })), true);
  assert.equal(canSplit(plan({ tasks: [task('a'), task('b', true)] })), false);
  assert.equal(canSplit(plan({ tasks: [task('a'), task(null)] })), false);
  assert.equal(canSplit(plan({ phases: [{ name: 'One', tasks: [task('a')] }, { name: 'Two', tasks: [task('b')] }] })), true);
  assert.equal(canSplit(null), false);

  // The saved graph is valid. Only parallel launch adds the phase barrier.
  const report = task('report');
  const draft = plan({ phases: [
    { name: 'Export', tasks: [{ ...task('export'), depends_on: ['report'] }] },
    { name: 'Spec', tasks: [task('spec', true)] },
    { name: 'Report', tasks: [report] },
  ] });
  const original = structuredClone(draft);
  assert.equal(canSplit(draft), false, 'a completed phase does not break the cycle');
  assert.deepEqual(draft, original);
  assert.equal(startState({ plan: draft, running: false, readOnly: false }).ok, true);
  report.depends_on = ['spec'];
  assert.equal(canSplit(draft), true, 'explicit prerequisites override phase order even when done');
  draft.phases[1].tasks[0].done = false;
  assert.equal(canSplit(draft), false, 'reopening a task can restore the cycle');
  assert.equal(canSplit(plan({ tasks: [task('a'), { ...task('b'), status: 'done' }] })), false);
  const many = Array.from({ length: 17 }, (_, i) => task(String(i)));
  assert.equal(canSplit(plan({ tasks: many })), false);
  many[0].done = true;
  assert.equal(canSplit(plan({ tasks: many })), true);
}

// The planner chat keeps messages only.
const items = [{ kind: 'user', key: 'u' }, { kind: 'tool', key: 't' }, { kind: 'assistant', key: 'a' }, { kind: 'reasoning', key: 'r' }];
assert.deepEqual(plannerChat(items).map((i) => i.key), ['u', 'a']);
assert.deepEqual(plannerChat(items, 1).map((i) => i.key), ['a']);

// The planner shows real tool subjects and changed parts without showing tool output.
{
  const { activityText } = await import(`${dir}/view.js`);
  const p = applySnapshot(emptySession(3), {state:'running', run_id:'r', mode:'planning', transcript:[]});
  applyEvent(p, {kind:'tool_started', id:'1', name:'read', arguments:'{"path":"src/main.py"}'});
  applyEvent(p, {kind:'tool_started', id:'2', name:'read_files', arguments:'{"paths":["tests/unit.go","ui.ts"]}'});
  applyEvent(p, {kind:'tool_output', id:'1', text:'This is tool output'});
  const activity = () => activityText(null, p, planParts(p.plan).find(part => part.key === p.drafting)?.label ?? '');
  for (const file of ['src/main.py', 'tests/unit.go', 'ui.ts']) assert.ok(activity().includes(file), file);
  assert.doesNotMatch(activity(), /tool output/);
  assert.doesNotMatch(activityText(null, p), /src\/main\.py/, 'Normal chat already shows the tool cards');
  applyEvent(p, {kind:'tool_result', id:'1', result:{status:'succeeded'}});
  assert.doesNotMatch(activity(), /src\/main\.py/);
  applyEvent(p, {kind:'tool_result', id:'2', result:{status:'succeeded'}});
  applyEvent(p, {kind:'tool_started', id:'3', name:'plan_patch_section', arguments:'{"heading":"Edge cases"}'});
  assert.match(activity(), /Plan section · Edge cases/);
  applyEvent(p, {kind:'tool_result', id:'3', result:{status:'succeeded'}});
  applyEvent(p, {kind:'plan', plan:phased});
  applyEvent(p, {kind:'plan', plan:next});
  assert.equal(activity(), 'Updated Phase 2 · Streaming');
  p.pending = [{ kind:'question' }];
  assert.match(activity(), /^Waiting/);
}

// The store keeps the plan, the mode and the part being drafted.
let s = applySnapshot(emptySession(1), { state: 'idle', mode: 'planning', plan: phased, transcript: [] });
assert.equal(s.mode, 'planning');
assert.equal(s.plan.title, 'Gemini transport');
applyEvent(s, { kind: 'plan', plan: next });
assert.equal(s.drafting, 'phase-1');
assert.equal(s.plan.revision, 4);
s = applySnapshot(s, { state: 'unloaded', transcript: [] });
assert.equal(s.mode, null);
assert.equal(s.plan, null);

// Task toggles (BACKLOG #15): by position, bound to the revision on screen.
{
  const { toggleRequest } = await import(`${dir}/plan.js`);
  assert.deepEqual(toggleRequest(phased, 0, 0), { revision: 3, phase: 0, index: 0, done: false });
  assert.deepEqual(toggleRequest(phased, 0, 1), { revision: 3, phase: 0, index: 1, done: true });
  assert.deepEqual(toggleRequest(plan({ tasks: [{ text: 'a', done: false }], revision: 9 }), null, 0), { revision: 9, phase: null, index: 0, done: true });
  assert.equal(toggleRequest(phased, 0, 9), null);
  assert.equal(toggleRequest(phased, 7, 0), null);
  assert.equal(toggleRequest(null, null, 0), null);
  // A new run forgets the last drafted part (a toggle is not drafting).
  const t = applySnapshot(emptySession(2), { state: 'idle', mode: 'planning', plan: phased, transcript: [] });
  applyEvent(t, { kind: 'plan', plan: next });
  assert.equal(t.drafting, 'phase-1');
  applyEvent(t, { kind: 'lifecycle', run_id: 'r', state: 'running' });
  assert.equal(t.drafting, null);
  console.log('toggle ok');
}

// The new agent form offers the plan agent.
assert.deepEqual(MODES.map(([value]) => value), ['code', 'plan']);
console.log('plan checks passed');

// A reply from a different plan must not unlock an unrelated pending
// action, change its error or discard a new draft.
{
  const { PlanView } = await import(`${dir}/plan.js`);
  for (const action of ['start', 'toggle', 'save', 'send']) {
    const pending = new Map();
    const view = Object.assign(Object.create(PlanView.prototype), {
      sessionId: 7, error: '', keys: {}, input: { value: 'Original' },
      drafts: new Map(), requests: new Set(),
      actions: {
        rerender() {},
        [action]: (first, last) => {
          const id = action === 'save' ? first : last;
          assert.equal(id, view.sessionId);
          assert.ok(!pending.has(id), 'duplicate submission');
          return new Promise((_, reject) => pending.set(id, reject));
        },
      },
    });
    const run = () => action === 'start' ? view.start(null)
      : action === 'toggle' ? view.toggle(phased, 0, 0)
      : action === 'save' ? view.save(1) : view.submit();
    const old = run();
    view.sessionId = 8;
    view.drafts.set(7, 'Later text');
    view.input.value = 'Newer request';
    const current = run();
    assert.ok(pending.has(8), 'another plan can still act');
    view.input.value = 'Newer draft';
    view.error = 'Newer error';
    pending.get(7)({ code: 'plan_changed' });
    await old;
    assert.equal(view.error, 'Newer error');
    assert.equal(view.drafts.get(7), 'Later text');
    assert.equal(view.input.value, 'Newer draft');
    await run();
    pending.get(8)({ code: 'plan_changed' });
    await current;
    assert.equal(view.error, 'Plan updated. Review the latest version.');
    assert.equal(view.input.value, 'Newer draft');
    assert.equal(view.requests.size,0);
  }
}
