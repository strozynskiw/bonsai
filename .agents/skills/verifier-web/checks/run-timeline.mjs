import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { interval } = await import(`${dir}/run-timeline.js`);
const { boardColumns, controlSections } = await import(`${dir}/mission.js`);

const now = 2000, span = 1000;
const live = {id:1, working:true, run_started_at_ms:500, pending_interactions:1};
const recorded = {id:2, task_started_at_ms:1100, task_ended_at_ms:1500, updated_at_ms:1999};
const task = (summary, seen) => interval({summary}, now, span, seen);
assert.deepEqual(task(live, 1800), {start:500, end:2000, wait:1800, left:0, right:100, split:80, earlier:false});
assert.equal(task(live).split, 100, 'an unobserved wait has no invented start');
assert.equal(task(recorded).right, 50, 'later edits do not extend the run');
assert.equal(task({updated_at_ms:1700}), null);
assert.equal(task({...recorded,task_ended_at_ms:1000}), null);
assert.equal(task({...recorded,task_started_at_ms:100,task_ended_at_ms:600}).earlier, true);
assert.equal(task({...recorded,working:true}), null, 'a previous task cannot stand in for the live run');

const queue = [{id:3,queued_at_ms:1900},{id:4,queued_at_ms:1600}];
const {columns} = boardColumns([live,recorded,{id:3},{id:4}],queue,{}, {now});
const sections = controlSections(columns,false,false);
assert.deepEqual(sections.map(s=>s.name), ['needs','queued','done']);
assert.deepEqual(sections[1].cards.map(c=>c.summary.id), [4,3]);
assert.equal(interval(sections[1].cards[0],now,span).left, 60);
assert.deepEqual(controlSections(columns,false,true).map(s=>s.name), ['queued','done']);
