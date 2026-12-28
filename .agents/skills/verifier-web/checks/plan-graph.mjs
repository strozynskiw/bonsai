import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
const dir=process.argv[2]??fileURLToPath(new URL('../../../../src/server/ui/assets',import.meta.url));
const {planTasks,planGroups,graphLayout,taskDetails,taskState,taskProgress}=await import(`${dir}/plan-graph.js`);
const {planToMarkdown}=await import(`${dir}/plan.js`);
const plan={phases:[{name:'Wire',tasks:[{id:'dto',text:'Build DTO',done:false,files:['src/parser.rs']},{id:'map',text:'Translate messages',status:'in_progress',depends_on:['dto']}]},{name:'Tests',tasks:[{id:'test',text:'Test streaming',depends_on:['map']}]},{name:'Empty',tasks:[]}]};
const rows=planTasks(plan), layout=graphLayout(rows,planGroups(plan,rows));
assert.equal(layout.invalid,false);
assert.equal(layout.groups.length,3,'empty phases remain visible');
assert.equal(layout.edges.length,2);
assert.ok(layout.nodes[1].x>layout.nodes[0].x);
assert.ok(layout.nodes[2].x>layout.nodes[1].x);
assert.ok(layout.nodes[2].y>layout.nodes[0].y,'phases form separate bands');
assert.deepEqual(taskDetails(rows[1],rows),{files:[],after:[1],blocked:true});
assert.equal(taskState({done:true}),'done');
assert.equal(taskState({done:false,status:'in_progress'}),'in_progress');
const changed=structuredClone(plan); changed.phases[0].tasks[0].text='Renamed'; changed.phases.reverse();
const next=graphLayout(planTasks(changed));
const edgeSet=edges=>edges.map(edge=>JSON.stringify(edge)).sort();
assert.deepEqual(edgeSet(next.edges),edgeSet(layout.edges),'identities survive relabeling and phase reordering');
const bad=structuredClone(plan); bad.phases[0].tasks[0].depends_on=['test'];
assert.equal(graphLayout(planTasks(bad)).invalid,true,'cycles terminate with an explicit invalid state');
bad.phases[0].tasks[0].depends_on=['absent'];
assert.equal(graphLayout(planTasks(bad)).invalid,true);
const legacy=planTasks({tasks:[{text:'A',done:false},{text:'B',done:true}]});
assert.equal(graphLayout(legacy).edges.length,0,'legacy labels never invent edges');
assert.equal(new Set(legacy.map(t=>t.key)).size,2);
const done=structuredClone(rows); done[0].state='done';
assert.equal(taskDetails(done[1],done).blocked,false);
const exported=planToMarkdown(plan);
assert.match(exported, /- \[-\] Translate messages/);
assert.match(exported, /ID: dto/);
assert.match(exported, /Files: src\/parser.rs/);
assert.match(exported, /After: map/);

// A task number belongs to the displayed revision, never to the saved dependency.
assert.equal(taskProgress(rows).next.number, 1, 'a blocked in-progress task must wait');
assert.equal(taskProgress(done).next.number, 2);
assert.equal(taskProgress(done).done, 1);
const reordered = planTasks(changed);
assert.equal(reordered[0].after[0], 3);
assert.equal(taskProgress(reordered).next.number, 2);
assert.equal(taskProgress(planTasks(bad)).next, undefined);
assert.equal(taskProgress(legacy).next.number, 1);
assert.deepEqual(taskProgress([]), { done: 0, next: undefined });
const flat = planTasks({tasks:[{text:'A'},{text:'B',status:'in_progress'}]});
assert.equal(taskProgress(flat).next.number, 2, 'resume work already in progress first');
assert.equal(taskProgress(flat.map(t => ({...t,state:'done'}))).next, undefined);
assert.equal(planTasks({...plan,tasks:[{text:'old'}]}).length, 3, 'match the phased document');

// A path in the task label is already visible. Keep other scope, ordering,
// the exact paths in the export and the same dependency links.
{
  const files = ['src/a.rs','a.rs','src/a.rs.bak','src/b.rs','src/c.rs'];
  for (const [text, expected] of [
    ['Edit src/a.rs', files.slice(1)],
    ["Edit `src/a.rs`, then\n(src/b.rs).", ['a.rs','src/a.rs.bak','src/c.rs']],
    ['Edit other/src/a.rs and src/b.rs.old', files],
    ['src/a.rs.bak.', ['src/a.rs','a.rs','src/b.rs','src/c.rs']],
    ['Review a.rs?', ['src/a.rs','src/a.rs.bak','src/b.rs','src/c.rs']],
    ['Edit src/a.rs:2 and src/c.rs', ['a.rs','src/a.rs.bak','src/b.rs']],
    ['Run', files],
  ]) {
    const source={tasks:[{id:'one',text:'Prepare'},{text,files:[...files],depends_on:['one']}]};
    const tasks=planTasks(source);
    assert.deepEqual(taskDetails(tasks[1],tasks), {files:expected,after:[1],blocked:true},text);
    assert.deepEqual(tasks[1].files,files);
    assert.ok(planToMarkdown(source).includes('Files: '+files.join(', ')));
  }
}
{
  const path = 'app/[slug]/New post.tsx';
  for (const [text, expected] of [
    ['Check `app/[slug]/New post.tsx`.', []],
    ['Edit app/[slug]/New post.tsx.old', [path]],
    ['Use "other/app/[slug]/New post.tsx"', [path]],
    ['Review app/[slug]/New post.tsx.old, then app/[slug]/New post.tsx.', []],
  ]) {
    const rows = planTasks({tasks:[{text, files:[path]}]});
    assert.deepEqual(taskDetails(rows[0],rows).files, expected, text);
  }
}
