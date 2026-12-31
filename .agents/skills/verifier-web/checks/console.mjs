import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { answeredLine, groupActivity, previewComment, promptFocus, renderEditPreview, renderPending, renderPrompt, renderTarget, renderTool, renderTranscript, waitsFor } = await import(`${dir}/view.js`);
const { PromptResponses, entryKey } = await import(`${dir}/responses.js`);
const { InboxView } = await import(`${dir}/inbox.js`);

// Exercise the real renderers, including the decision attached to each button.
class Element {
  constructor(tag) { this.tag = tag; }
  children = [];
  dataset = {};
  classList = { toggle() {}, add() {} };
  append(...nodes) { this.children.push(...nodes); }
  prepend(...nodes) { this.children.unshift(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  get firstChild() { return this.children[0] ?? null; }
  contains(child) { return child === this || this.children.some(n => n instanceof Element && n.contains(child)); }
  focus() { document.activeElement = this; this.onFocus?.(); }
  scrollIntoView() { this.scrolled = true; }
  closest(selector) { return selector === '.prompt' && this.className === 'prompt' ? this : null; }
  get childElementCount() { return this.children.length; }
  addEventListener(type, handler) { this[type === 'focus' ? 'onFocus' : type] = handler; }
  setAttribute(name, value) { this[name] = value; }
  querySelector(selector) { return this.children.find(n => n.className && selector === '.' + n.className) ?? null; }
  insertBefore(node, next) {
    node.remove?.();
    node.parentElement = this;
    this.children.splice(next ? this.children.indexOf(next) : this.children.length, 0, node);
    node.remove = () => this.children.splice(this.children.indexOf(node), 1);
  }
  all(tag) {
    return [...(this.tag === tag ? [this] : []), ...this.children.flatMap(n => n instanceof Element ? n.all(tag) : [])];
  }
}
globalThis.document = { createElement: tag => new Element(tag), body: new Element('body') };
const labels = nodes => nodes.map(n => n.textContent);
{
  const edit = path => ({ name: 'edit', status: 'running', args: JSON.stringify({ path }) });
  const prompt = { kind: 'permission', command: 'edit: src/a.rs [workspace-write]\n\n[Diff preview] +1 -0\n+src/b.rs' };
  assert.equal(waitsFor(edit('src/a.rs'), prompt), true);
  assert.equal(waitsFor(edit('src/b.rs'), prompt), false);
  assert.equal(waitsFor({ ...edit('src/a.rs'), status: 'succeeded' }, prompt), false);
  const bash = { name: 'bash', status: 'running', args: '{"command":"npm test"}' };
  assert.equal(waitsFor(bash, { kind: 'permission', command: 'npm test' }), true);
  assert.equal(waitsFor(bash, { kind: 'question', command: 'npm test' }), false);
  const command = "python3 - <<'PY'\nprint(1)\nPY";
  const script = { ...bash, args: JSON.stringify({ command }) };
  const ask = '\nAlways ask · segment 1 · interpreter';
  const review = '\nNeeds approval · approval reviewer · unsure';
  for (const reason of [ask, review, ask + review]) {
    const prompt = { kind: 'permission', command: command + reason };
    assert.equal(waitsFor(script, prompt), true);
    assert.equal(waitsFor({ ...script, status: 'failed' }, prompt), false);
    assert.equal(waitsFor(script, { ...prompt, kind: 'sandbox' }), false);
  }
  for (const suffix of [' && echo extra', '\necho extra' + ask, ask + '\necho extra']) {
    assert.equal(waitsFor(script, { kind: 'permission', command: command + suffix }), false);
  }
}
{
  // A denial belongs to this failed invocation, even after the prompt receipt is gone.
  const { emptySession, applyEvent, applySnapshot, prependTranscript, recordAnswer } = await import(`${dir}/store.js`);
  const label = item => renderTool(item).all('span').find(n => n.className === 'tool-state').textContent;
  const call = { id: 'reused', name: 'edit', arguments: '{"path":"notes.txt"}' };
  const failed = { status: 'failed', preview: 'Permission denied', content: { type: 'content', parts: [] } };
  const result = { ...failed, denied_request_id: 7 };
  const session = emptySession(4);
  applyEvent(session, { kind: 'tool_started', ...call });
  recordAnswer(session, 7, 'Denied · 12:00', 'deny');
  applyEvent(session, { kind: 'tool_result', id: call.id, result });
  const [edit, receipt] = session.items;
  assert.equal(edit.status, 'failed');
  assert.equal(label(edit), 'Denied');
  assert.equal(receipt.text, 'Denied · 12:00');
  const saved = { ...call, status: 'failed', tool_result: result };
  const restored = applySnapshot(emptySession(4), { transcript: [{ type: 'tool_activity', data: saved }] });
  assert.deepEqual(restored.items.map(label), ['Denied']);
  const earlier = emptySession(4);
  prependTranscript(earlier, [{ type: 'execution_group', data: { tools: [saved,
    { ...saved, status: 'interrupted' }, { ...saved, tool_result: { ...result, status: 'skipped' } },
    { ...saved, tool_result: null, result: failed.preview },
  ] } }], 0);
  assert.deepEqual(earlier.items.map(label), ['Denied', 'Interrupted', 'Failed', 'Failed']);
  assert.equal(earlier.items.at(-1).preview, failed.preview);

  // Neither command output nor a rejected retry can relabel a command that ran.
  const shell = { ...call, name: 'bash', arguments: '{"command":"make test"}' };
  applyEvent(session, { kind: 'tool_started', ...shell });
  const retry = session.items.at(-1);
  const settle = result => applyEvent(session, { kind: 'tool_result', id: call.id, result });
  assert.equal(label(retry), 'Running');
  settle({ ...result, content: { type: 'command', exit_code: 3, stderr: failed.preview } });
  assert.equal(label(retry), 'Failed');
  assert.ok(renderTool(retry).all('div').some(n => n.textContent === 'exit 3'));
  settle(result);
  assert.equal(label(retry), 'Denied');
  for (const id of [null, 0, -1, 1.5, '7', undefined]) {
    settle({ ...failed, denied_request_id: id });
    assert.equal(label(retry), 'Failed');
  }
  assert.equal(label(edit), 'Denied');
}
{
  // Use the plan subject in chat. Keep wire names available for inspection.
  const call = (name, args, status = 'succeeded') => renderTool({
    kind: 'tool', key: 'p', name, status, args: JSON.stringify(args),
  });
  const title = card => card.all('span').find(node => node.className === 'name');
  for (const [name, args, label, subject] of [
    ['plan_patch_section', { heading: 'Precedence', text: 'Avoid leaking the full chapter' }, 'Plan section', 'Precedence'],
    ['plan_tasks', { operation: 'insert', text: 'Parse parentheses' }, 'Plan tasks', 'Parse parentheses'],
    ['plan_findings', { operation: 'resolve', finding: 'Empty group' }, 'Plan findings', 'Empty group'],
    ['plan_findings', { operation: 'add', issue: 'Unary minus' }, 'Plan findings', 'Unary minus'],
    ['plan_replace_draft', { title: 'Calendar' }, 'Plan', 'Calendar'],
    ['plan_add_task', { text: 'Write tests', phase: 'Validation' }, 'Plan task', 'Write tests'],
    ['plan_add_phase', { name: 'Validation' }, 'Plan phase', 'Validation'],
    ['plan_tasks', { operation: 'move_phase', phase: 'Review', target: 'Design' }, 'Plan tasks', 'Review'],
    ['start_new_plan', { summary: 'Dialog' }, 'New plan', 'Dialog'],
    ['memory_write', { text: 'Private observation' }, 'Memory', ''],
    ['plan_patch_section', { text: 'Unspecified section' }, 'Plan section', ''],
    ['project_info', {}, 'Project info', ''],
    ['discover_tools', {}, 'Find tools', ''],
    ['apply_patch', {}, 'Apply patch', ''],
    ['read_docs', {}, 'Read docs', ''],
    ['symbol_search', {}, 'Symbol search', ''],
  ]) {
    const card = call(name, args, 'failed');
    assert.equal(title(card).textContent, label);
    assert.ok(card.children.slice(1).some(node => node.textContent === name));
    assert.equal(card.all('span').find(n => n.className === 'subject').textContent, subject);
    assert.equal(card.all('span').find(n => n.className === 'tool-state').textContent, 'Failed');
  }
  assert.equal(title(call('mcp__other__plan_tasks', { text: 'untrusted' })).textContent, 'mcp__other__plan_tasks');
}
{
  // A long MCP task shows the server's latest step until it ends.
  const step = tool => renderTool({ kind: 'tool', key: 't', args: '{}', ...tool }).all('span').find(n => n.className === 'command-tail')?.textContent;
  const build = { name: 'mcp__ci__build', status: 'running', output: 'Compiling 60%' };
  assert.equal(step(build), 'Compiling 60%');
  assert.equal(step({ ...build, status: 'succeeded' }), undefined);
}
const request = {
  kind: 'permission', command: 'cargo test', request_id: 7,
  decisions: ['allow_once', 'allow_matching', 'allow_for_project', 'deny_for_project', 'deny'],
};
const answers = [];
const card = renderPrompt(request, (prompt, value) => answers.push([prompt, value]));
const actions = card.children.find(n => n.className === 'actions');
assert.deepEqual(labels(actions.children.filter(n => n.tag === 'button')), ['Allow once', 'Allow in this session', 'Always in this project', 'Deny', 'Deny and explain…']);
const [more] = card.all('details');
assert.deepEqual(labels(more.all('button')), ['Never in this project']);
assert.equal(answers.length, 0);
await more.all('button')[0].click();
assert.deepEqual(answers, [[request, { kind: 'permission', decision: 'deny_for_project' }]]);
assert.ok(card.all('button').every(b => b.disabled));
for (const decisions of [['allow_once', 'deny'], ['deny'], ['allow_for_project', 'deny']]) {
  const prompt = renderPrompt({ ...request, decisions }, assert.fail);
  assert.equal(prompt.all('details').length, 0);
  assert.equal(prompt.all('button').length, decisions.length + 1);
  const primary = prompt.all('button').filter(b => b.className.includes('primary'));
  assert.deepEqual(labels(primary), decisions.includes('allow_once') ? ['Allow once'] : []);
}

{
  const variants = {
    ...request, scope: 'command_family', family: 'Same Cargo test targets, name filter and output may vary',
    decisions: ['allow_once', 'allow_matching', 'allow_similar', 'allow_for_project', 'deny_for_project', 'deny'],
  };
  const sent = [];
  const prompt = renderPrompt(variants, (req, value) => sent.push([req, value]));
  assert.ok(prompt.querySelector('.head').querySelector('.detail').textContent.includes(variants.family));
  const buttons = prompt.querySelector('.actions').children.filter(n => n.tag === 'button');
  assert.deepEqual(labels(buttons), ['Allow once', 'Allow similar this session', 'Always in this project', 'Deny', 'Deny and explain…']);
  assert.deepEqual(labels(prompt.all('details')[0].all('button')), ['This exact command this session', 'Never in this project']);
  await buttons[1].click();
  assert.deepEqual(sent, [[variants, { kind: 'permission', decision: 'allow_similar' }]]);
}

// The preferred button sends the displayed session scope. Once stays distinct.
for (const [kind, scope, access, recommended, expected] of [
  ['permission', 'command_family', null, 'allow_similar', 'Allow similar this session'],
  ['permission', 'https_read', null, 'allow_matching', 'Allow in this session'],
  ['sandbox', null, 'network', 'allow_similar', 'Network for similar commands this session'],
  ['sandbox', null, 'outside', 'allow_similar', 'Run similar outside this session'],
]) {
  const request = { kind, scope, command: 'test', family: 'Same target', similar_access: access,
    recommended_decision: recommended, decisions: ['allow_once', recommended, 'deny'] };
  const sent = [];
  const prompt = renderPrompt(request, (_, value) => sent.push(value));
  const buttons = prompt.all('button');
  assert.equal(buttons[0].textContent, expected);
  assert.ok(buttons[0].className.includes('primary'));
  assert.ok(!buttons[1].className.includes('primary'));
  if (access) assert.match(prompt.querySelector('.head').querySelector('.detail').textContent, /Same target/);
  await buttons[0].click();
  assert.deepEqual(sent, [{kind, decision: recommended}]);
}

// A scoped read grants the HTTP client access to a resource, never the shell.
{
  const read = {
    ...request, scope: 'https_read', command: 'GET https://docs.example.org/guide?page=1',
    decisions: ['allow_once', 'allow_matching', 'deny'],
  };
  const sent = [];
  const prompt = renderPrompt(read, (req, value) => sent.push([req, value]));
  assert.match(prompt['aria-label'], /anonymous HTTPS read/);
  assert.equal(prompt.querySelector('.target').textContent, read.command);
  assert.equal(prompt.all('details').length, 0);
  assert.deepEqual(labels(prompt.all('button')), ['Allow once', 'Allow in this session', 'Deny', 'Deny and explain…']);
  await prompt.all('button')[1].click();
  assert.deepEqual(sent, [[read, { kind: 'permission', decision: 'allow_matching' }]]);
}

{
  const command = 'edit: "file.txt" [workspace-write]\n\n[Diff preview] +1 -0\n+hello';
  const files = renderPrompt({ ...request, scope: 'files', command }, assert.fail);
  assert.match(files.querySelector('.head').querySelector('.detail').textContent, /listed targets and effects/);
  const shown = files.querySelector('.target').children;
  assert.deepEqual(labels(shown), ['edit: "file.txt" [workspace-write]', '+1 -0', '+hello']);
  assert.equal(shown[2].className, 'added');
  // Only a complete, matching file header is reworded.
  const header = (change, before, after) => labels(renderTarget(
    `write: a\n\n[Diff preview] +1 -0\ndiff --bonsai ${change} a\n--- ${before}\n+++ ${after}\n@@ -0 +1 @@\n+x\n`).children).slice(2);
  assert.deepEqual(header('created', '/dev/null', 'a'), ['New file · a', '@@ -0 +1 @@', '+x']);
  assert.equal(header('modified', 'a', 'other').length, 5);
  // The trusted file scope and exact, matching headers are both required.
  const write = 'write: "file.txt" [workspace-write]';
  const diff = '\n\n[Diff preview] +1 -0\ndiff --bonsai created file.txt\n--- /dev/null\n+++ file.txt\n@@ -0 +1 @@\n+hello';
  const preview = (command, scope = 'files') => labels(renderPrompt({ ...request, scope, command }, assert.fail)
    .querySelector('.target').children);
  const title = command => renderPrompt({ ...request, scope: 'files', command }, assert.fail)
    .querySelector('.head').querySelector('.title');
  const heading = command => title(command).children.map(n => n.textContent ?? n).join('');
  assert.equal(heading(write + diff), 'Write new file.txt · +1 -0');
  assert.deepEqual(preview(write + diff), ['@@ -0 +1 @@', '+hello']);
  const edit = 'edit: "src/money.py" [workspace-write]';
  const lines = '\n\n[Diff preview] +1 -1\ndiff --bonsai modified src/money.py\n--- src/money.py\n+++ src/money.py\n@@ -6 +6 @@\n-    return a - b\n+    return a + b';
  assert.equal(heading(edit + lines), 'Edit src/money.py · +1 -1');
  const long = 'src/' + 'exchange_rates_'.repeat(7) + 'money.py';
  const path = title((edit + lines).replaceAll('src/money.py', long)).querySelector('.path');
  assert.equal(path.textContent, long);
  assert.equal(path.title, long);
  assert.equal(path.tabIndex, 0);
  assert.deepEqual(preview(edit + lines), ['@@ -6 +6 @@', '-    return a - b', '+    return a + b']);
  assert.equal(heading(edit.replace('edit:', 'write:') + lines), 'Write src/money.py · +1 -1');
  assert.equal(preview(edit + lines.replace('+++ src/money.py', '+++ other.py'))[0], edit);
  assert.equal(preview(edit + lines + diff.slice(diff.indexOf('\ndiff --bonsai')))[0], edit);
  assert.equal(preview(edit + lines, 'once')[0], edit);
  const scope = edit + '\nNeeds approval · command rule';
  assert.equal(preview(scope + lines)[0], scope);
  assert.equal(preview(write.replace('write:', 'edit:') + diff)[0], write.replace('write:', 'edit:'));
  for (const other of [write.replace('file.txt', 'another.txt'), write.replace('workspace-write', 'outside-write'), 'echo test']) {
    assert.equal(preview(other + diff)[0], other);
  }
  assert.equal(preview(write + diff, 'once')[0], write);
  assert.equal(preview(write + diff.replace('+++ file.txt', '+++ other.txt'))[0], write);
  assert.equal(preview(write + diff + '\ndiff --bonsai created another.txt')[0], write);
  const once = renderPrompt({ ...request, scope: 'once', decisions: ['allow_once', 'deny'] }, assert.fail);
  assert.equal(once.querySelector('.head').querySelector('.detail').textContent, 'Asks every time');
  assert.deepEqual(labels(once.all('button')), ['Allow once', 'Deny', 'Deny and explain…']);
  const reasoned = renderPrompt({ ...request, scope: 'once', command: "python3 - <<'PY'\nprint(1)\nPY\nAlways ask · segment 1 · interpreter",
    decisions: ['allow_once', 'deny'] }, assert.fail);
  assert.equal(reasoned.querySelector('.target').textContent, "python3 - <<'PY'\nprint(1)\nPY");
  assert.equal(reasoned.querySelector('.question').textContent, 'Always ask · segment 1 · interpreter');
  assert.ok(!reasoned.querySelector('.head').querySelector('.detail'));
  assert.deepEqual(labels(reasoned.all('button')), ['Allow once', 'Deny', 'Deny and explain…']);
  const worker = renderPrompt({ ...request, scope: 'once', origin: 'tests',
    command: 'python3 -B -m unittest\nAlways ask · interpreter', decisions: ['allow_once', 'deny'] }, assert.fail);
  assert.equal(worker.querySelector('.head').querySelector('.detail').textContent, 'from tests');
  assert.equal(worker.querySelector('.target').textContent, 'python3 -B -m unittest');
  assert.equal(worker.querySelector('.question').textContent, 'Always ask · interpreter');
}

// Explaining is a separate one-shot refusal. Editing it must not arm a grant.
{
  const open = card => card.all('button').find(b => b.textContent === 'Deny and explain…');
  for (const kind of ['permission', 'sandbox', 'web_domain', 'extension']) {
    const sent = [], state = {};
    const prompt = renderPrompt({ ...request, kind }, (_, a) => sent.push(a), state);
    const trigger = open(prompt);
    trigger.click();
    assert.deepEqual(labels(prompt.all('button')), ['Send denial', 'Cancel']);
    const [input] = prompt.all('input');
    assert.equal(document.activeElement, input);
    assert.ok(input.ariaLabel);
    for (const text of [' ', 'á'.repeat(257), 'inside\tcontrol', 'two\u2028lines']) {
      input.value = text;
      input.oninput();
      await input.onkeydown({ key: 'Enter' });
      assert.match(prompt.querySelector('.error').textContent, /512/);
    }
    input.value = 'Show me a patch';
    input.oninput();
    await input.onkeydown({ key: 'Enter', isComposing: true });
    assert.equal(sent.length, 0);
    prompt.onkeydown({ key: 'Escape', stopPropagation() {}, preventDefault() {} });
    assert.equal(document.activeElement, trigger);
    assert.equal(sent.length, 0);
    trigger.click();
    const [blank] = prompt.all('input');
    assert.equal(blank.value, '');
    blank.value = '  Show me a patch  ';
    blank.oninput();
    await blank.onkeydown({ key: 'Enter' });
    assert.deepEqual(sent, [{ kind: 'deny_and_explain', text: 'Show me a patch' }]);
    assert.match(answeredLine(request, sent[0]), /^Denied · /);
    assert.ok(prompt.all('button').every(b => b.disabled));
  }
  for (const other of [{ ...request, kind: 'hook_trust' }, { ...request, decisions: ['allow_once'] }]) {
    assert.equal(open(renderPrompt(other, assert.fail)), undefined);
  }
  const state = new PromptResponses(), queue = new Element('div'), sent = [];
  const another = { ...request, request_id: 43 };
  const show = (items, run = 'current') => renderPending(queue, items, (req, answer) => {
    sent.push([req.request_id, answer]);
    if (sent.length === 1) throw new Error('offline');
  }, 4, run, state);
  show([request, another]);
  const [a, b] = queue.children;
  open(a).click();
  const [input] = a.all('input');
  input.value = 'á'.repeat(256);
  input.oninput();
  await a.all('button')[0].click();
  assert.match(a.querySelector('.error').textContent, /offline/);
  assert.equal(input.disabled, false);
  await b.all('button').find(n => n.textContent === 'Deny').click();
  assert.deepEqual(sent[1], [43, {kind: 'permission', decision: 'deny'}]);
  show([]);
  show([request]);
  const [retained] = queue.all('input');
  assert.equal(retained.value, input.value);
  const retry = queue.all('button')[0];
  await Promise.all([retry.click(), retry.click()]);
  assert.equal(sent.length, 3);
  assert.deepEqual(sent[2], [7, {kind: 'deny_and_explain', text: input.value}]);
  show([request], 'different');
  assert.ok(open(queue.children[0]));
  assert.equal(queue.all('input').length, 0);
}

// An unrelated prompt changing must not reset the question under review.
const container = new Element('div');
const question = { kind: 'question', request_id: 8, prompt: 'Pick', multiple: true, options: [{ label: 'A' }] };
// Agent questions opt into text. A trust or MCP picker must never do so.
{
  const fixed = renderPrompt(question, () => {});
  assert.equal(fixed.all('input').length, 0);
  for (const multiple of [false, true]) {
    const custom = { ...question, allow_custom: true, multiple, options: [{ label: 'A' }, { label: 'B' }] };
    const notes = [];
    const ask = state => renderPrompt(custom, (_, value) => notes.push(value), state);
    const state = {};
    let prompt = ask(state);
    const [field] = prompt.all('input');
    assert.match(field?.placeholder, /Other/);
    const type = text => { field.value = text; field.oninput(); };
    for (const text of [' ', 'abc\u2028def', 'é'.repeat(257)]) {
      type(text);
      await field.onkeydown({ key: 'Enter' });
    }
    type('  Try C  ');
    await field.onkeydown({key:'Enter', isComposing:true});
    assert.deepEqual(notes, []);
    prompt = ask(state);
    assert.equal(prompt.all('input')[0].value, '  Try C  ');
    await prompt.all('input')[0].onkeydown({key:'Enter'});
    assert.deepEqual(notes, [{kind:'question', text:'Try C'}]);

    prompt = ask({});
    const [input] = prompt.all('input');
    input.value = 'Use a fixture';
    input.oninput();
    await prompt.all('button')[1].click();
    if (multiple) {
      await prompt.all('button')[0].click();
      await input.onkeydown({key:'Enter'});
    }
    const choices = multiple ? [0,1] : [1];
    assert.deepEqual(notes[1], {kind:'question', choices, note:'Use a fixture'});
    assert.match(answeredLine(custom, notes[1]), /B.*Use a fixture/);
    assert.equal(notes.length, 2);
  }
}
const replies = [];
const reply = (...args) => replies.push(args);
renderPending(container, [request, question], reply, 5, 'first');
const second = container.children[1];
const [option, submit] = second.all('button');
option.click();
renderPending(container, [{ ...question }], reply, 5, 'first');
assert.equal(container.children[0], second);
assert.equal(option['aria-pressed'], 'true');
await submit.click();
assert.deepEqual(replies, [[question, { kind: 'question', choices: [0] }, 5, 'first']]);
renderPending(container, [question], reply, 5, 'next');
assert.notEqual(container.children[0], second);
assert.equal(container.all('button')[0]['aria-pressed'], 'false');
{
  // A question without options takes text, and a failed answer keeps it.
  const typed = { ...question, options: [], multiple: false };
  const response = {}, sent = [];
  let offline = true;
  const card = renderPrompt(typed, async (_, value) => { if (offline) throw new Error('offline'); sent.push(value); }, response);
  const [field] = card.all('input'), [answer] = card.all('button');
  field.value = ' main ';
  field.oninput();
  assert.equal(answer.disabled, false);
  await answer.click();
  assert.equal(field.disabled, false);
  const again = renderPrompt(typed, async (_, value) => { sent.push(value); }, response);
  assert.equal(again.all('input')[0].value, ' main ');
  offline = false;
  await answer.click();
  assert.deepEqual(sent, [{ kind: 'question', text: 'main' }]);
  assert.equal(field.disabled, true);
}
const retry = renderPrompt(question, async () => { throw new Error('offline'); });
const [, emptySubmit, dismiss] = retry.all('button');
await dismiss.click();
assert.equal(emptySubmit.disabled, true, 'a failed dismissal cannot enable an empty answer');
assert.equal(dismiss.disabled, false);

{
  const list = new Element('div');
  const fallback = new Element('section');
  renderPending(list, [question, request], reply, 5, 'first');
  const [first, next] = list.children;
  first.all('button').at(-1).focus();
  await first.all('button').at(-1).click();
  assert.equal(document.activeElement, first);
  const restore = promptFocus(list, fallback);
  renderPending(list, [request], reply, 5, 'first');
  document.body.focus();
  restore();
  assert.equal(document.activeElement, next);
  assert.ok(next.scrolled);
  const last = promptFocus(list, fallback);
  renderPending(list, [], reply, 5, 'first');
  const elsewhere = new Element('input');
  elsewhere.focus();
  last();
  assert.equal(document.activeElement, elsewhere);
  document.body.focus();
  last();
  assert.equal(document.activeElement, fallback);
}

// Drafts follow the request across inbox/chat remounts, including a failed
// submission. Only one response can be in flight, even across surfaces.
{
  const responses = new PromptResponses();
  const ask = { ...question, options: [{ label: 'A' }, { label: 'B' }, { label: 'C' }] };
  const entry = { sessionId: 5, runId: 'run', key: entryKey(5, ask, 'run'), request: ask, title: 'Checks', seenAt: 0 };
  const sent = [];
  let reject;
  const inbox = new InboxView(new Element('div'), {
    answer: (target, value) => {
      sent.push([target.key, value.choices]);
      return new Promise((_, fail) => { reject = fail; });
    },
  }, responses);
  const show = () => {
    inbox.render([entry], { text: '' });
    return inbox.cardNodes[0].all('button').slice(1);
  };
  const chat = new Element('div');
  const open = (id = 5, run = 'run') => {
    renderPending(chat, [ask], (request, value, session, runId) =>
      sent.push([entryKey(session, request, runId), value.choices]), id, run, responses);
    return chat.all('button');
  };
  const close = () => renderPending(chat, [], assert.fail, null, null, responses);
  const values = rows => rows.slice(0, 3).map(row => row['aria-pressed']);
  show()[2].click();
  inbox.leave();
  assert.deepEqual(values(open(6)), ['false', 'false', 'false']);
  assert.deepEqual(values(open(5, 'another')), ['false', 'false', 'false']);
  assert.deepEqual(values(open()), ['false', 'false', 'true']);
  open()[0].click();
  close();
  const retain = responses.beforeRefresh();
  const duringPoll = responses.get(9, ask, 'late');
  retain([{ id: 5, pending_requests: [{ run_id: 'run', request_id: 8 }] }]);
  assert.equal(responses.get(9, ask, 'late'), duringPoll);
  const rows = show();
  assert.deepEqual(values(rows), ['true', 'false', 'true']);
  assert.equal(sent.length, 0);
  const posting = rows[3].click();
  inbox.leave();
  const pending = open();
  assert.ok(pending.every(b => b.disabled));
  await pending[3].click();
  assert.deepEqual(sent, [['5:run:8', [0, 2]]]);
  reject(new Error('offline'));
  await posting;
  assert.equal(pending[3].disabled, false);
  assert.deepEqual(values(pending), ['true', 'false', 'true']);
  assert.ok(chat.all('div').some(node => node.textContent === 'Not answered: offline'));
  pending[0].click();
  await pending[3].click();
  close();
  assert.deepEqual(sent[1], ['5:run:8', [2]]);
  assert.ok(show().every(b => b.disabled), 'a stale snapshot cannot offer another answer');
  responses.beforeRefresh()([{ id: 5, pending_requests: [] }]);
  assert.deepEqual(values(open()), ['false', 'false', 'false']);
}

function render(item) {
  const transcript = new Element('div');
  renderTranscript(transcript, { items: [{ ...item, key: 'one', version: 1 }] }, new Map());
  return transcript.children[0];
}
const earlier = paging => {
  const transcript = new Element('div');
  renderTranscript(transcript, { items: [], offset: 15, paging }, new Map());
  return transcript.children[0];
};
assert.equal(earlier('').textContent, 'Show earlier messages (15 more)');
assert.equal(earlier('loading').disabled, true);
assert.equal(earlier('failed').disabled, false);
assert.match(earlier('failed').textContent, /Retry loading earlier/);
{
  const { renderContext } = await import(`${dir}/view.js`);
  const context = { goal: new Element(), activeStepSection: {}, tasks: {}, finished: {}, completed: new Element(), todoCount: {}, todos: new Element(), usageDetail: {}, files: new Element() };
  let opened;
  const actions = { review: path => { opened = path; } };
  renderContext(context, { offset: 15 }, actions);
  assert.equal(context.files.firstChild.textContent, 'No changes in loaded messages.');
  const [open] = context.files.all('button');
  assert.equal(open.textContent, 'Review changes');
  open.click();
  assert.equal(opened, null);
  renderContext(context, { offset: 0 }, actions);
  assert.equal(context.files.all('button').length, 0);
}
// Current step reflects stored todos, handles several active items and hides when idle.
{
  const { renderContext } = await import(`${dir}/view.js`);
  const context = { goal: new Element(), tasks: {}, finished: {}, completed: new Element(), todoCount: {}, todos: new Element(), usageDetail: {}, files: new Element(), currentStep: new Element(), activeStepSection: {} };
  const active = { state:'running', todos:[
    {content:'Finished',status:'completed'}, {content:'First active',status:'in_progress'},
    {content:'Second active',status:'in_progress'}, {content:'Skipped',status:'cancelled'},
  ] };
  renderContext(context, active, {});
  assert.equal(context.activeStepSection.hidden, false);
  assert.deepEqual(labels(context.currentStep.all('p')), ['First active · Second active', '1 of 4 complete · 2 in progress']);
  renderContext(context, {state:'running',goal:{objective:'Check the boundary',state:'active'}}, {});
  assert.equal(context.currentStep.firstChild.textContent,'Check the boundary');
  renderContext(context, {state:'idle'}, {});
  assert.equal(context.activeStepSection.hidden,true);
  assert.ok(context.tasks.hidden);
  const completed = Array.from({length: 4}, (_, i) => ({content: 'Step ' + i, status:'completed'}));
  renderContext(context, {todos:[...completed, ...active.todos]}, {});
  assert.equal(context.finished.hidden, false);
  assert.equal(context.todoCount.textContent, '5 of 8');
  assert.deepEqual(context.todos.children.map(li => li.children[1].textContent), ['First active', 'Second active', 'Skipped']);
  assert.equal(context.completed.children.length, 5);
  renderContext(context, active, {});
  assert.equal(context.finished.hidden, true);
  assert.equal(context.completed.children.length, 0);
  assert.equal(context.todos.children.length, 4);
  renderContext(context, null, {});
  assert.ok(context.tasks.hidden);
  assert.equal(context.activeStepSection.hidden,true);
}
const result = render({ kind: 'completion', report: { status: 'completed', changed_files: [] } });
assert.equal(result.hidden, true);
for (const extra of [
  { status: 'interrupted' }, { status: 'failed' }, { status: 'unverified' },
  { verification: { status: 'failed' } }, { verification_evidence: { reason: 'blocked' } },
  { caveats: ['One tool call failed or was interrupted.'] },
]) {
  const visible = render({ kind: 'completion', report: { status: 'completed', changed_files: [], ...extra } });
  assert.ok(!visible.hidden);
  // A finished answer only names what needs a look.
  assert.equal(labels(visible.all('span')).includes('No edits recorded'), 'status' in extra);
  assert.equal(labels(visible.all('span')).includes('No checks recorded'), 'verification_evidence' in extra);
}
// A recovered file edit can have other warnings. Only collapse the
// redundant no-check message, and only in chat with the matching status.
{
  const { renderCompletion, reportVerification } = await import(`${dir}/view.js`);
  const unchecked = 'No verification run observed after file changes.';
  const other = 'One tool call failed or was interrupted.';
  const report = {status:'completed',changed_files:[{path:'query.sql'}],caveats:[other,unchecked]};
  const panel = (review, data = report) => renderCompletion({report:data}, reportVerification(data), review);
  const card = panel(false);
  assert.deepEqual(labels(card.all('li')), [other]);
  assert.ok(labels(card.all('span')).includes('No checks recorded'));
  assert.deepEqual(labels(card.all('button')), ['1 file changed', 'Review changes']);
  assert.deepEqual(labels(panel(true).all('li')), [other, unchecked]);
  for (const kind of ['test', 'build']) {
    const stock = `Latest ${kind} verification is failed.`;
    const caveats = [stock, other, stock + ' Check the log.'];
    const failed = {status:'failed', verification:{kind, status:'failed'}, caveats};
    const chat = panel(false, failed);
    assert.deepEqual(labels(chat.all('li')), caveats.slice(1));
    assert.ok(labels(chat.all('span')).includes('Verification failed'));
    assert.equal(chat.all('h3')[0].className, 'visually-hidden');
    assert.deepEqual(labels(panel(true, failed).all('li')), caveats);
    assert.deepEqual(labels(panel(false, {...failed, verification:{kind, status:'pending'}}).all('li')), caveats);
  }
  const timedOut = {status:'timed_out'};
  const detail = panel(true, {...report, review:timedOut});
  assert.ok(labels(detail.all('div')).includes('Self-review · timed out'));
  assert.equal(timedOut.status, 'timed_out');
  for (const [status, message] of [
    ['timed_out','timed out'], ['parent_interrupted','interrupted'], ['failed','failed'],
    ['running','running'], ['cancelled','cancelled'],
  ]) {
    const caveats = [other, 'Self-review ' + message + '.'];
    const once = panel(true, {...report, review:{status}, caveats});
    assert.deepEqual(labels(once.all('li')), caveats);
    assert.ok(!labels(once.all('div')).some(text => text?.startsWith('Self-review · ')));
    const distinct = panel(true, {...report, review:{status}, caveats:[other]});
    assert.ok(labels(distinct.all('div')).includes('Self-review · ' + message));
  }
  for (const extra of [{changed_files:[]}, {verification:{status:'failed'}}]) {
    assert.deepEqual(labels(panel(false, {...report, ...extra}).all('li')), [other, unchecked]);
  }
}
// A blocked delegated turn can have its own check or a separate failure.
// Keep the one standard warning visible even without a combined review bar.
{
  const { renderCompletion, reportVerification } = await import(`${dir}/view.js`);
  const other = 'One tool call failed or was interrupted.';
  const report = { status:'blocked', changed_files:[], caveats:[other] };
  const agent = { kind:'tool', name:'agent', status:'failed' };
  const show = (data, items = [agent], review = false) =>
    renderCompletion({report:data}, reportVerification(data, items, items.length), review);
  const note = show(report);
  assert.ok(!note.hidden && note.className.includes('interruption-note'));
  assert.deepEqual(labels(note.all('h3')), ['Blocked · One failed or interrupted call']);
  assert.deepEqual(labels(note.all('li')), []);
  assert.deepEqual(labels(show(report, [agent], true).all('li')), [other]);
  for (const extra of [
    { changed_files:[{path:'app.js'}] }, { verification:{status:'failed'} },
    { verification_evidence:{reason:'blocked'} }, { status:'failed' },
    { caveats:[other, 'A separate check failed.'] }, { caveats:[other + ' See logs.'] },
  ]) {
    const data = {...report, ...extra};
    assert.deepEqual(labels(show(data).all('li')).slice(-data.caveats.length), data.caveats);
  }
  for (const kind of ['completion', 'user', 'retried']) {
    assert.deepEqual(labels(show(report, [agent, {kind}]).all('li')), [other]);
  }
}
// A failed batch has one call, even when some tasks left files for
// review. Keep a visible turn boundary and any denial count after reload.
{
  const { renderCompletion, reportVerification } = await import(`${dir}/view.js`);
  const failed = 'One tool call failed or was interrupted.';
  const report = { status:'failed', changed_files:[], caveats:[failed] };
  const batch = { kind:'tool', name:'agent', status:'failed', args:'{"tasks":[{"id":"parse"},{"id":"report"}]}' };
  const show = (data, items = [batch], review = false) =>
    renderCompletion({report:data}, reportVerification(data, items, items.length), review);
  for (const [denied, message, heading] of [
    [0, null, 'Parallel run failed'],
    [1, 'One request was denied.', 'Parallel run failed · 1 request denied'],
    [2, '2 requests were denied.', 'Parallel run failed · 2 requests denied'],
  ]) {
    const caveats = message ? [failed, message] : [failed];
    const data = {...report, caveats, authorization:{denied}};
    for (const items of [[batch, {kind:'answered'}, {kind:'assistant'}], [batch, {kind:'assistant'}]]) {
      const note = show(data, items);
      assert.ok(!note.hidden && note.className.includes('interruption-note'));
      assert.equal(note.dataset.status, 'failed');
      assert.deepEqual(labels(note.all('h3')), [heading]);
      assert.notEqual(note.all('h3')[0].className, 'visually-hidden');
      assert.deepEqual(labels(note.all('li')), []);
    }
    assert.deepEqual(labels(show(data, [batch], true).all('li')), caveats);
  }
  for (const extra of [
    { changed_files:[{path:'app.js'}] }, { verification:{status:'failed'} },
    { verification_evidence:{reason:'blocked'} }, { status:'completed' },
    { caveats:[failed, 'A separate check failed.'] }, { caveats:[failed + ' See logs.'] },
    { caveats:[failed, 'One request was denied.'], authorization:{denied:2} },
  ]) {
    const data = {...report, ...extra};
    assert.deepEqual(labels(show(data).all('li')).slice(-data.caveats.length), data.caveats);
  }
  for (const items of [
    [batch, {kind:'user'}], [batch, {kind:'retried'}], [batch, {kind:'completion'}],
    [{...batch, status:'succeeded'}], [{...batch, args:'{"tasks":'}], [{...batch, args:'{"tasks":[{}]}'}],
    [{...batch, args:'{"tasks":[{},{}]}'}], [batch, {kind:'tool', name:'bash', status:'failed'}],
  ]) assert.deepEqual(labels(show(report, items).all('li')), [failed]);
}
// A direct test turn may finish even though a permission decision
// stopped its only command. Keep the decision visible and specific.
{
  const { renderCompletion, reportVerification } = await import(`${dir}/view.js`);
  const failed = 'One tool call failed or was interrupted.';
  const skipped = 'Latest test verification is incomplete.';
  const denied = 'One request was denied.';
  const other = 'One tool call failed or was interrupted. Inspect the log.';
  const check = { command:'python -m pytest', status:'pending', terminal_reason_kind:'user_skipped' };
  const report = { status:'completed', authorization:{denied:1}, caveats:[failed,skipped,denied,other],
    verification:{kind:'test',status:'incomplete',checks:[check]} };
  const tool = {kind:'tool', name:'bash', status:'failed', denied:true};
  const show = (items, data = report, review = false) =>
    renderCompletion({report:data}, reportVerification(data,items,items.length),review);
  const warnings = node => labels(node.children.find(e => e.tag === 'ul')?.all('li') ?? []);
  for (const items of [[tool], [tool,{kind:'answered'},{kind:'assistant'}]]) {
    const card = show(items);
    assert.ok(!card.hidden);
    assert.ok(!labels(card.all('h3')).includes('Run complete'));
    assert.ok(labels(card.all('span')).includes('Checks not finished'));
    assert.ok(labels(card.all('span')).includes('not run · user skipped'));
    assert.deepEqual(labels(card.all('code')), ['python -m pytest']);
    assert.deepEqual(warnings(card), [denied,other]);
    assert.deepEqual(warnings(show(items,report,true)), report.caveats);
  }
  for (const items of [[], [tool,{kind:'user'}], [tool,tool], [{...tool,denied:false}]]) {
    assert.deepEqual(warnings(show(items)), [failed,denied,other]);
  }
  assert.deepEqual(warnings(show([tool],{...report,caveats:[failed,skipped]})), [failed]);
  assert.deepEqual(warnings(show([tool],{...report,status:'interrupted'})), report.caveats);
  const partial = { ...report.verification, checks:[check,{command:'lint',status:'passed'}] };
  const mixed = show([{...tool,denied:false}],{...report,verification:partial,caveats:[failed,skipped]});
  assert.ok(labels(mixed.all('span')).includes('Partially verified'));
  assert.deepEqual(warnings(mixed), [failed,skipped]);
  assert.ok(!labels(mixed.all('h3')).includes('Run complete'));
}
// A stopped turn has one warning. An edit, a check or an extra caveat
// must survive even when the ordinary interruption notice is condensed.
{
  const warning = 'Run was interrupted; partial work may remain.';
  const stopped = { status:'interrupted', changed_files:[], caveats:[warning] };
  const brief = render({kind:'completion', report:stopped});
  assert.deepEqual(labels(brief.all('h3')), ['Interrupted. Partial work may remain.']);
  assert.deepEqual(brief.all('li'), []);
  assert.ok(!brief.hidden && brief.className.includes('interruption-note'));
  const detail = render({kind:'completion', report:{...stopped,
    changed_files:[{path:'app.js'}], verification:{status:'failed'},
    caveats:[warning, 'Some checks failed.'],
  }});
  assert.deepEqual(labels(detail.all('li')), ['Some checks failed.']);
  assert.deepEqual(labels(detail.all('button')), ['1 file changed', 'Review changes']);
  assert.ok(labels(detail.all('span')).includes('Verification failed'));
  assert.ok(!detail.className.includes('interruption-note'));
}
const changed = render({ kind: 'completion', report: {
  status: 'completed', changed_files: [{path:'a'}], caveats: ['Check manually'], verification: { status: 'failed' },
} });
assert.deepEqual(labels(changed.all('span')), ['Verification failed']);
assert.deepEqual(labels(changed.all('li')), ['Check manually']);
assert.deepEqual(labels(changed.all('button')), ['1 file changed', 'Review changes']);
{
  const result = render({kind:'completion', report:{
    status:'completed', verification:{status:'blocked',checks:[
      {command:'cargo test',status:'passed',exit_code:0,terminal_reason_kind:'environment_blocked'},
    ]}, verification_evidence:{freshness:'blocked',reason:'environment_blocked'},
  }});
  const spans = labels(result.all('span'));
  assert.ok(spans.includes('Final files unverified'));
  assert.ok(spans.includes('passed · exit 0'));
  assert.ok(labels(result.all('div')).includes('Verification · environment blocked'));
}
{
  const result = render({kind:'completion', report:{
    status:'failed', verification:{status:'failed', checks:[
      {command:'pytest || true',status:'failed',exit_code:0},
      {command:'cargo test',status:'failed',exit_code:101},
    ]},
  }});
  const spans = labels(result.all('span'));
  assert.ok(spans.includes('failed') && spans.includes('failed · exit 101'), spans.join(', '));
  assert.ok(!spans.includes('failed · exit 0'));
}
for (const code of [0, 1]) {
  const result = render({kind:'completion', report:{
    status:'completed', verification:{status:'incomplete',checks:[
      {command:'node --test',status:'pending',exit_code:code},
    ]},
  }});
  const spans = labels(result.all('span'));
  assert.ok(spans.includes(`unconfirmed · exit ${code}`), spans.join(', '));
}
{
  const result = render({kind:'completion', report:{
    status:'failed', verification:{status:'incomplete',checks:[
      {command:'sh check.sh',status:'pending',attempt_count:1,exit_code:null},
      {command:'npm test',status:'pending',attempt_count:0,exit_code:null},
    ]},
  }});
  const spans = labels(result.all('span'));
  assert.ok(spans.includes('unconfirmed'), spans.join(', '));
  assert.equal(spans.filter(label => label === 'not run').length, 1);
}
const { completionLinks } = await import(`${dir}/view.js`);
for (const button of changed.all('button')) assert.equal(completionLinks.get(button).key, 'one');
{
  const tool = {kind:'tool', key:'recorded', name:'bash', status:'failed', id:'check',
    args: JSON.stringify({command:'cargo test'}), content:{type:'command',exit_code:101,stderr:'assertion failed'}};
  const report = {status:'failed',verification:{status:'failed', checks:[
    {command:'cargo test',tool_call_id:'check',status:'failed',exit_code:101,attempt_count:2},
    {command:'cargo build',status:'pending',attempt_count:1,terminal_reason_kind:'environment_blocked'},
    {command:'npm test',status:'timed_out'},
  ]}, verification_evidence:{freshness:'blocked',reason:'repair_budget_exhausted'}};
  const outcome = {kind:'completion',key:'result',report};
  const review = (...items) => {
    const root = new Element('div'), cache = new Map();
    renderTranscript(root, { items: [...items,outcome] },cache);
    return cache.get('result').node;
  };
  const node = review(tool);
  assert.ok(labels(node.all('span')).includes('Verification failed'));
  assert.ok(labels(node.all('span')).includes(' · 0/3 passed'));
  assert.ok(labels(node.all('span')).includes('failed · exit 101 · 2 attempts'));
  assert.ok(labels(node.all('span')).includes('not run · environment blocked'));
  assert.ok(labels(node.all('span')).includes('timed out'));
  assert.ok(labels(node.all('div')).some(t => t?.includes('repair budget exhausted')));
  assert.deepEqual(labels(node.all('code')), ['cargo test','cargo build','npm test']);
  assert.deepEqual(node.all('button').map(b => b.dataset.checkTarget), ['recorded']);
  for (const history of [
    [tool,{kind:'user',key:'another',text:'again'}],
    [tool,{kind:'completion',key:'older',report:{status:'completed'}}],
    [tool,{...tool,key:'duplicate'}],
    [{...tool,args:'{"command":"something else"}'}],
    [{...tool,content:{...tool.content,exit_code:0}}],
    [{...tool,content:null,preview:'cargo test'}],
    [{...tool,id:'unrelated'}],
  ]) assert.equal(review(...history).all('button').length, 0, 'only link unambiguous output from the same run');
}
{
  const update = {kind:'tool', name:'todowrite', status:'succeeded', args:JSON.stringify({todos:[
    {content:'Run tests', status:'completed'}, {content:'Review changes', status:'in_progress'},
  ]})};
  assert.deepEqual(labels(render(update).all('span')), ['Tasks', 'Review changes', 'Done']);
  assert.deepEqual(labels(render({...update, name:'todo_write', status:'failed', args:'{"todos":[null]}'}).all('span')), ['Tasks', 'Update not applied', 'Failed']);
  const output = 'Todo list updated:\n- [Completed] Run tests\n- [InProgress] Review changes';
  const unchanged = {...update, preview:'Todo list unchanged — identical', timing:{legacy_duration_ms:42}};
  assert.deepEqual(labels(render(unchanged).all('span')), ['Tasks', 'Unchanged', 'Done']);
  assert.ok(labels(render({...unchanged,timing:{legacy_duration_ms:100}}).all('span')).includes('100 ms'));
  const removed = {...update,output:'Removed 2 open tasks\nRun tests; Build\nTodo list cleared.'};
  assert.deepEqual(labels(render(removed).all('span')), ['Tasks', 'Removed 2 open tasks', 'Done']);
  assert.deepEqual(labels(render(removed).all('pre')), [removed.output]);
  assert.deepEqual(labels(render({...update,output:'Todo list cleared.'}).all('span')), ['Tasks', 'Cleared', 'Done']);
  assert.deepEqual(labels(render({...update,output:output+'\nRemoved 2 open tasks'}).all('span')), ['Tasks', 'Review changes', 'Done']);
  assert.deepEqual(labels(render({...update,status:'failed',output:'Error: only one todo may be in_progress at a time'}).all('span')),
    ['Tasks','Only one task can be active','Failed']);
  const mixed = new Element('div');
  renderTranscript(mixed, {items:[update, update, unchanged, removed, update]
    .map((item, key) => ({...item, key:String(key), version:1}))}, new Map());
  assert.equal(mixed.children.length, 4);
  assert.ok(labels(mixed.children[0].all('span')).includes('2 task updates'));
  assert.ok(labels(mixed.children[1].all('span')).includes('Unchanged'));
  assert.ok(labels(mixed.children[2].all('span')).includes('Removed 2 open tasks'));
  const recorded = render({...update, output});
  assert.deepEqual(labels(recorded.all('span')).slice(-2), ['Active','Review changes']);
  const history = recorded.querySelector('.command-overflow');
  assert.equal(history.firstChild.textContent, '1 completed');
  history.open = true;
  history.toggle();
  history.toggle();
  assert.equal(recorded.all('li').length, 2);
  assert.equal(labels(recorded.all('span')).at(-1), 'Run tests');
  for (const call of [
    {...update, output:output + '\n\nNote: dropped 1 unfinished item'},
    {...update, output:'Todo list unchanged'},
    {...update, output:output.slice(0,40)},
    {...update, output, status:'failed'},
    {...update, output, args:'{"todos":[null]}'},
    {...update, output, name:'other'},
  ]) assert.deepEqual(labels(render(call).all('pre')), [call.output]);
  const transcript = new Element('div');
  renderTranscript(transcript, { items: [update, {...update, name:'other'}, {...update, status:'failed'}]
    .map((item, key) => ({...item, key:String(key), version:1})) }, new Map());
  assert.equal(transcript.children.length, 2);
  assert.ok(labels(transcript.children[0].all('span')).includes('1 task update · 1 tool call'));
  assert.ok(labels(transcript.children[1].all('span')).includes('Failed'));
}

const readTiming = {kind:'tool', name:'read', args:'{"path":"src/a.rs"}', status:'failed'};
for (const ms of [0, 99, 100]) {
  const node = render({...readTiming, timing:{legacy_duration_ms:ms}});
  assert.equal(labels(node.all('span')).includes(ms + ' ms'), ms >= 100);
  assert.ok(labels(node.all('span')).includes('Failed'));
}
{
  const timing = {started_at_ms:1000,finished_at_ms:7500,legacy_duration_ms:6500};
  const command = (start, ms) => ({kind:'tool', key:String(start), name:'bash', status:'succeeded', timing,
    execution: {started_at_ms:start,duration_ms:ms}});
  const old = {kind:'tool', name:'bash', status:'succeeded', timing};
  const span = (node, name) => node.all('span').find(el => el.className === name)?.textContent;
  const time = item => span(render(item), 'tool-duration');
  assert.equal(time(old), undefined);
  assert.equal(time({...old, name:'write', denied:true, status:'failed'}), undefined);
  assert.equal(time(command(0,0)), '0 ms');
  const group = (...tools) => {
    const transcript = new Element('div');
    renderTranscript(transcript, {items:tools}, new Map());
    return span(transcript,'group-duration');
  };
  assert.equal(group(command(100,250), command(200,350)), '450 ms');
  assert.equal(group(command(100,250), old), undefined);
  assert.equal(group(command(100,250), {...old,name:'write',key:'file'}), 'commands 250 ms');
}

const fastShell = render({kind:'tool',name:'bash',status:'succeeded',execution:{started_at_ms:0,duration_ms:8},timing:{legacy_duration_ms:3808}});
assert.ok(labels(fastShell.all('span')).includes('8 ms'));

// A readable summary can still identify the exact tool in its detail.
for (const [name, title] of [['grep', 'Search'], ['edit', 'Edit'], ['discover_tools', 'Find tools'],
  ['skill', 'Skill'], ['webfetch', 'Web page'], ['websearch', 'Web search']]) {
  const card = render({kind:'tool', name, status:'succeeded'});
  assert.equal(card.firstChild.firstChild.textContent, title);
  assert.equal(card.children[1].textContent, name);
}
// A question is never replaced with an opaque count of routine tools.
{
  const args = JSON.stringify({question:'Which output format?'});
  const question = {key:'q', kind:'tool', name:'question', status:'succeeded', args, preview:'Selected: CSV'};
  const read = {key:'r', kind:'tool', name:'read', status:'succeeded'};
  assert.deepEqual(groupActivity([read, question]), [read, question]);
  assert.deepEqual(labels(render(question).firstChild.children), ['Question', 'Which output format?', 'Selected: CSV']);
  const deferred = render({...question,preview:'Question #3 pending. Continue only with work that does not depend on the answer; it is delivered automatically.'});
  assert.equal(deferred.firstChild.children[2].textContent, 'Asked separately');
  assert.doesNotMatch(deferred.className, /\bsucceeded\b/);
  assert.equal(deferred.all('pre').length, 0, 'model-only guidance stays out of the card');
  const cancelled = render({...question,status:'failed',preview:'Error: Question prompt cancelled by user'});
  assert.equal(cancelled.firstChild.children[2].textContent, 'Cancelled');
  const timedOut = render({...question,preview:'Question timed out. Automatically assumed recommended option: CSV. This was not a user response or permission approval; the user may correct it while work continues.'});
  assert.equal(timedOut.firstChild.children[2].textContent, 'Timed out');
  const running = render({...question,status:'running',preview:''});
  assert.equal(running.firstChild.children[2].textContent, 'Awaiting answer');
  const resumed = render({...question,preview:'Question #3 pending. Continue only with work that does not depend on the answer; it is delivered automatically.'});
  assert.ok(!labels(resumed.firstChild.children).some(label => label?.includes('delivered')));
}

const command = render({ kind: 'tool', name: 'bash', args: '{"command":"cargo test"}', status: 'succeeded' });
assert.deepEqual(labels(command.all('span')), ['Terminal', 'cargo test', 'Done']);

const mixed = render({kind:'tool', name:'bash', status:'failed', args:'{"command":"make"}',
  content:{type:'command',stdout:'building',stderr:'<script>inert</script>',exit_code:2}});
assert.deepEqual(labels(mixed.all('pre')), ['$ make','building','<script>inert</script>']);
assert.ok(labels(mixed.all('div')).includes('Standard error'));
const streaming = render({kind:'tool',name:'bash',status:'running',output:'begin\n1\n2\n3\n4\n'});
assert.ok(labels(streaming.all('span')).includes('1\n2\n3\n4'));
assert.deepEqual(labels(streaming.all('pre')), ['begin\n1\n2\n3\n4']);

// Expanding a terminal should keep the latest status in view. Find and
// selection should see each retained row exactly once, in reading order.
{
  const log = {kind:'tool', name:'bash', status:'running', args:'{"command":"git status --short"}'};
  const output = Array.from({length:25}, (_,i) => 'line ' + (i + 1));
  for (const n of [0, 2, 8, 9, 25]) {
    const rows = output.slice(0,n);
    const card = render({...log,output:rows.join('\r\n') + (n ? '\r\n' : '')});
    assert.equal(card.all('pre')[0].textContent, '$ git status --short');
    const more = card.querySelector('.command-overflow');
    assert.equal(!!more, n > 8);
    if (!n) assert.ok(labels(card.all('div')).includes('Waiting for output…'));
    else assert.equal(card.all('pre').at(-1).textContent, rows.slice(-8).join('\n'));
    if (more) {
      assert.equal(more.firstChild.textContent, n === 9 ? '1 earlier line' : '17 earlier lines');
      more.open = true;
      more.toggle();
      assert.equal(labels(card.all('pre')).slice(1).join('\n'), rows.join('\n'));
    }
  }
  const progress = render({...log,output:'building\rtesting\rdone\r\n'});
  assert.equal(progress.all('span').at(-1).textContent, 'done');
  assert.equal(progress.all('pre').at(-1).textContent, 'building\ntesting\ndone');
  const content = {type:'command',stdout:' M calc.py\n',stderr:'',exit_code:0,rendered:'ignored'};
  const done = render({...log,status:'succeeded',content});
  assert.deepEqual(labels(done.all('pre')), ['$ git status --short',' M calc.py']);
  assert.ok(labels(done.all('div')).includes('exit 0'));
  const failed = render({...log,status:'failed',args:'{partial',execution:{started_at_ms:12,duration_ms:1250},timing:{legacy_duration_ms:4350},
    content:{...content,stdout:'<script>inert</script>',stderr:'error',exit_code:null,timed_out:true,
      truncation:{original_bytes:100}}});
  assert.deepEqual(labels(failed.all('pre')), ['<script>inert</script>','error']);
  assert.ok(labels(failed.all('div')).includes('exit ? · timed out · Output shortened'));
  assert.ok(labels(failed.all('span')).includes('1.3 s'));
  const truncated = { ...content, truncation:{path:'log.txt'},
    rendered:'head\n[Command summary]\ncommand: test\nsaved_output: log.txt\nlast_output:\nAll checks finished' };
  const last = render({...log,status:'succeeded',content:truncated});
  assert.ok(labels(last.all('div')).includes('exit 0 · Output shortened\nFull output file: log.txt'));
  assert.equal(last.all('pre').at(-1).textContent, 'All checks finished');
  assert.equal(last.all('button').length, 0, 'only output Bonsai saved can be opened');
  const kept = render({...log,status:'succeeded',content:{...content,truncation:{path:'.bonsai/tool-output/bash_1_2_3.txt'}}});
  assert.deepEqual(kept.all('button').map(b => [b.textContent, b.dataset.output]), [['Open full output', 'bash_1_2_3.txt']]);
  const more = last.querySelector('.command-overflow');
  more.open = true;
  more.toggle();
  assert.deepEqual(labels(last.all('pre')).slice(1), [' M calc.py','All checks finished']);
  for (const truncation of [null,{path:'different.txt'}]) {
    const other = render({...log,status:'succeeded',content:{...truncated,truncation}});
    assert.deepEqual(labels(other.all('pre')).slice(1), [' M calc.py']);
  }
}

// A local batch decorates only the exact, unambiguous user message. The full
// prompt remains available. A private note can never turn into a chat link.
const { reviewRequests, composeMessage } = await import(`${dir}/review.js`);
const sentFix = {id:'f', batch:'f', state:'sent', path:'calc.py', line:2, end:3,
  code:'  result = a + b\n  return result', intent:'fix', text:'simplify return'};
const sentAsk = { ...sentFix, id:'a', intent:'ask', text:'Why?' };
const batch = [sentFix, sentAsk, {...sentFix, intent:'note', text:'private'}];
const requests = reviewRequests(batch);
const original = composeMessage(batch);
const requestItem = { kind:'user', text: original, key:'request', version:0 };
function reviewChat(items) {
  const transcript = new Element('div');
  renderTranscript(transcript, { items }, new Map(), null, null, requests);
  return transcript;
}
const requestChat = reviewChat([requestItem]);
assert.deepEqual(labels(requestChat.all('button')), ['calc.py:2-3','calc.py:2-3']);
assert.deepEqual(requestChat.all('button').map(b => b.dataset.reviewTarget), ['comment:f','comment:a']);
assert.ok(labels(requestChat.all('div')).includes(original));
assert.ok(!labels(requestChat.all('div')).includes('private'));
assert.equal(reviewChat([{...requestItem, text: original + '!'}]).all('button').length, 0);
assert.equal(reviewChat([requestItem,{...requestItem,key:'second'}]).all('button').filter(b => b.dataset.reviewTarget).length, 0);
assert.equal(reviewChat([{...requestItem,images:['image']}]).all('button').length, 0);
assert.equal(reviewRequests([{...sentFix,state:'draft'}]).size, 0);
assert.equal(reviewRequests([sentFix,{...sentFix,batch:'other'}]).get(composeMessage([sentFix])), null);
{
  const done = {kind:'completion',key:'end',report:{status:'completed'}};
  const tool = {kind:'tool', key:'write',name:'write',status:'succeeded',diff:{path:'other',hunks:[],additional_files:[
    {path:'calc.py',truncated:true,hunks:[{lines:[{kind:'removed',old_line:3,content:'  return result'}]}]},
  ]}};
  const next = {...tool,key:'again',diff:{path:'calc.py',hunks:[
    {lines:[{kind:'added',new_line:2,content:'  return a + b'}]},
    {lines:[{kind:'context',old_line:24,new_line:23,content:'  # later'}]},
  ]}};
  const decisions = [];
  const index = reviewRequests(batch, c => { c.resolved = !c.resolved; decisions.push(c.id); });
  const transcript = new Element('div'), cache = new Map();
  const session = { items: [requestItem, tool, next, done] };
  const redraw = () => renderTranscript(transcript, session, cache, null, null, index);
  redraw();
  const result = cache.get('end').node;
  assert.equal(result.hidden, false, 'keep review actions even on a reply without edits');
  const [panel] = result.all('details');
  assert.equal(panel.open, true);
  const summary = panel.children[0];
  assert.equal(summary.textContent, 'Review · 2 open');
  const [link, reply, resolve, ask, askReply, second] = panel.all('button');
  assert.equal(reply.dataset.reviewTarget, 'reply:f');
  assert.equal(reply.dataset.reviewPath, 'calc.py');
  assert.equal(askReply.dataset.reviewTarget, 'reply:a');
  assert.equal(askReply.hidden, false);
  const [, compare] = panel.all('details');
  assert.equal(panel.all('details').length, 2, 'only a Fix can claim a file diff');
  assert.equal(compare.childElementCount, 1, 'comparison is lazy');
  compare.open = true;
  compare.toggle();
  assert.ok(compare.scrolled);
  compare.open = false;
  compare.scrolled = false;
  compare.toggle();
  assert.equal(compare.scrolled, false);
  compare.open = true;
  compare.toggle();
  assert.ok(compare.scrolled);
  assert.equal(compare.childElementCount, 2);
  const diff = labels(compare.all('div'));
  assert.ok(diff.includes('Original selection · calc.py:2-3'));
  assert.ok(diff.includes(sentFix.code));
  assert.ok(diff.includes('Diff truncated by the server'));
  assert.ok(!labels(compare.all('button')).includes('Accept fix'), 'all edits must be available');
  assert.deepEqual(diff.filter(t => t?.startsWith('Edit ')), ['Edit 1 of 2 · calc.py','Edit 2 of 2 · calc.py']);
  const code = labels(compare.all('span'));
  assert.ok(code.includes('−   return result') && code.includes('+   return a + b'));
  const compared = compare.all('button');
  assert.deepEqual(compared.map(b => b.tabIndex), [0, -1, -1]);
  assert.equal(compared[0]['aria-label'], 'Comment on calc.py, old line 3');
  assert.equal(previewComment(compared[0], [tool, next]).anchor, 'write:1:0:0');
  compared[0].keydown({key:'ArrowDown', preventDefault() {}});
  assert.equal(document.activeElement, compared[1], 'cross edit boundaries with the arrow keys');
  compared[1].keydown({key:'ArrowDown', preventDefault() {}});
  assert.equal(document.activeElement, compared[2]);
  assert.deepEqual(previewComment(compared[2], [tool, next]), {
    path:'calc.py', anchor:'again:0:1:0', lines:next.diff.hunks[1].lines,
  });
  assert.equal(previewComment(compared[2], [tool, structuredClone(next)]), null);
  assert.equal(link.dataset.reviewTarget, 'comment:f');
  assert.equal(ask.dataset.reviewTarget, 'comment:a');
  assert.equal(link.dataset.reviewPath, 'calc.py');
  assert.ok(labels(panel.all('span')).includes('Diff recorded'));
  assert.ok(labels(panel.all('span')).includes('No reply text'));
  assert.equal(resolve.textContent, 'Resolve');
  assert.deepEqual(decisions, []);
  resolve.click();
  assert.equal(redraw(), true, 'a local decision updates the open comparison without rebuilding the chat');
  assert.equal(resolve.textContent, 'Reopen');
  assert.equal(summary.textContent, 'Review · 1 open');
  assert.equal(reply.hidden, true);
  assert.equal(panel.all('details')[1], compare);
  assert.equal(compare.open, true);
  second.click();
  panel.open = false;
  redraw();
  assert.equal(cache.get('end').node, result);
  assert.equal(panel.open, false);
  assert.equal(summary.textContent, 'Review · all resolved');
  resolve.click();
  second.click();
  redraw();
  assert.deepEqual(decisions, ['f','a','f','a']);
  assert.equal(summary.textContent, 'Review · 2 open');
  assert.equal(reply.hidden, false);
  const newer = () => panel.all('button').filter(b => b.dataset.reviewTarget === 'latest' && !b.hidden);
  assert.equal(newer().length, 0);
  const later = {...tool,key:'later'};
  session.items.push(later);
  assert.equal(redraw(), false);
  assert.deepEqual(newer().map(b => b.dataset.reviewPath), ['calc.py', 'calc.py']);
  assert.equal(panel.all('details')[1], compare);
  assert.equal(compare.open, true);
  session.items = session.items.slice(0, -1);
  redraw();
  assert.equal(newer().length, 0, 'a refreshed transcript drops the newer-edit link');
  let removed = false;
  compare.remove = () => { removed = true; };
  renderTranscript(transcript, { items: [requestItem, done] }, cache, null, null, index);
  assert.ok(removed, 'a refreshed transcript cannot retain obsolete edits');
  assert.ok(labels(panel.all('span')).includes('No diff recorded'));
  assert.ok(!reviewChat([requestItem,done]).all('details').some(n => n.className === 'compare-edits'));
  assert.ok(labels(reviewChat([requestItem,done]).all('span')).includes('No diff recorded'));
  for (const history of [
    [requestItem,{...done,report:{status:'failed'}}],
    [requestItem,{...requestItem,key:'again'},done],
    [{...requestItem,requestId:'queued'},done],
    [requestItem,{kind:'user',text:'unrelated',key:'later'},done],
  ]) assert.equal(reviewChat(history).all('details').some(node => node.className === 'review-results'), false);

  // Two requests can share the exact same file and recorded patch.
  const fixes = [{...sentFix}, {...sentFix, id:'other', line:3, text:'Check operands'}];
  const choices = reviewRequests(fixes, (c, accept) => {
    c.resolved = !c.resolved;
    c.accepted = c.resolved && accept;
  });
  const history = {items:[{...requestItem, text:composeMessage(fixes)}, next, done]};
  const chat = new Element('div'), cards = new Map();
  const draw = () => renderTranscript(chat, history, cards, null, null, choices);
  draw();
  const comparisons = chat.all('details').filter(n => n.className === 'compare-edits');
  const accepts = () => chat.all('button').filter(n => n.textContent === 'Accept fix' && !n.hidden);
  assert.equal(accepts().length, 0, 'inspect the comparison first');
  for (const details of comparisons) {
    details.open = true;
    details.toggle();
  }
  assert.equal(accepts().length, 2);
  accepts()[0].click();
  draw();
  assert.ok(labels(chat.all('span')).includes('Accepted'));
  assert.equal(accepts().length, 1);
  assert.ok(fixes[0].accepted && !fixes[1].resolved);
  assert.equal(document.activeElement.textContent, 'Reopen');
  assert.ok(document.activeElement.scrolled, 'return to the decision after a tall comparison');
  document.activeElement.click();
  draw();
  assert.equal(accepts().length, 2);
  assert.ok(!fixes[0].accepted);
  history.items.push(later);
  draw();
  assert.equal(accepts().length, 0, 'newer edits invalidate acceptance in both open comparisons');
  history.items = history.items.slice(0, -1);
  draw();
  assert.equal(accepts().length, 2);

  const isolated = new Element('div');
  renderTranscript(isolated, history, new Map(), null, null, reviewRequests(fixes, assert.fail, true));
  const comparison = isolated.all('details').find(n => n.className === 'compare-edits');
  comparison.open = true;
  comparison.toggle();
  const buttons = isolated.all('button');
  assert.equal(buttons.find(n => n.textContent === 'Check in Review').dataset.reviewTarget, 'comment:f');
  assert.ok(!buttons.some(n => n.textContent === 'Accept fix'));
}
// Compact edit cards may clip the folder. Preserve the filename, searchable
// path and exact review target, including when two edits share a basename.
for (const parent of ['', 'crates/client/src/settings/', 'crates/server/src/settings/']) {
  const file = parent + 'permissions.rs';
  const card = render({kind:'tool', name:'edit', status:'succeeded', diff:{path:file,hunks:[]}});
  const path = card.all('span').find(node => node.className === 'path');
  assert.equal(path.title, file);
  assert.equal(path.firstChild.textContent, parent);
  assert.equal(path.children.at(-1), 'permissions.rs');
  assert.equal(card.all('button')[0].dataset.reviewPath, file);
}

const edit = render({kind:'tool', name:'write', status:'succeeded', diff:{path:'calc.py',hunks:[],additional_files:[{path:'other',hunks:[]}]}});
assert.deepEqual(edit.all('button').map(b => b.dataset.reviewTarget), ['edit:one:0','edit:one:1']);
{
  const extra = edit.all('details').find(node => node.className === 'edit-extra');
  const log = render({kind:'tool', name:'bash', status:'succeeded', output:'line\n'.repeat(26)});
  const more = log.all('details').find(node => node.className === 'command-overflow');
  for (const details of [extra, more]) {
    assert.equal(details.childElementCount, 1);
    for (const open of [true, false, true]) {
      details.open = open;
      details.toggle();
      assert.equal(details.childElementCount, 2, 'reopening a preview never duplicates its contents');
    }
  }
  assert.equal(more.firstChild.textContent, '18 earlier lines');
  assert.equal(extra.firstChild.textContent, 'Preview other');
}

const removed = {kind:'removed', old_line:8, content:'before'};
const added = {kind:'added', new_line:8, content:'after'};
const source = {path:'a.py', hunks:[{lines:[removed, added]}]};
const item = {key:'one',kind:'tool',name:'edit',status:'succeeded',diff:source};
const [, oldLine, newLine, askLine, fixLine] = render(item).all('button');
assert.equal(askLine.dataset.reviewIntent, 'ask');
assert.equal(fixLine.dataset.reviewIntent, 'fix');
assert.deepEqual(previewComment(askLine, [item]), previewComment(newLine, [item]));
assert.equal(previewComment(fixLine, [structuredClone(item)]), null);
assert.equal(oldLine['aria-label'], 'Comment on a.py, old line 8');
assert.equal(newLine['aria-label'], 'Comment on a.py, line 8');
assert.deepEqual([oldLine.tabIndex, newLine.tabIndex], [0, -1]);
oldLine.keydown({key:'ArrowDown', preventDefault() {}});
assert.equal(document.activeElement, newLine);
assert.deepEqual([oldLine.tabIndex, newLine.tabIndex], [-1, 0]);
assert.deepEqual(previewComment(oldLine, [item]), {path:'a.py', anchor:'one:0:0:0', lines:[removed, added]});
assert.deepEqual(previewComment(newLine, [item]), {path:'a.py', anchor:'one:0:0:1', lines:[added]});
assert.equal(previewComment(newLine, [structuredClone(item)]), null, 'snapshot keys alone cannot select code');
assert.equal(renderEditPreview(source).all('button').length, 0, 'an excerpt without a recorded edit stays read-only');
const unchanged = {kind:'context', old_line:9, new_line:9, content:'same'};
const contextRow = renderEditPreview({hunks:[{lines:[unchanged]}]}, 'one', 0).children[0];
assert.equal(contextRow.className, 'edit-preview-row unchanged', 'never inherit the context panel layout or mobile hiding');
assert.equal(contextRow.all('button')[0].dataset.number, '9');
assert.equal(contextRow.children[1].tag, 'span', 'searchable code has its own element beside the line control');
assert.equal(contextRow.children[1].textContent, '  same');
const other = renderEditPreview(source, 'two', 1).all('button')[0];
assert.equal(previewComment(other, [{key:'two',diff:{path:'b.py',additional_files:[source]}}]).anchor, 'two:1:0:0');

// Worker changes can be held for review independently of the direct
// edits recorded by the parent run. An old delegation cannot affect a
// new run, or hide its non-empty direct file list.
{
  const { renderCompletion, reportVerification } = await import(`${dir}/view.js`);
  const agent = { kind:'tool', name:'agent', status:'failed' };
  const failed = { status:'failed', changed_files:[], caveats:['Keep this reason'] };
  for (const review of [false,true]) {
    const render = (items,report=failed) => renderCompletion({report},
      reportVerification(report,[...items,{kind:'completion',report}]), review);
    const delegated = render([agent]);
    assert.ok(!labels(delegated.all('span')).includes('No edits recorded'), 'a delegated run can leave changes for review');
    assert.ok(labels(delegated.all('li')).includes('Keep this reason'));
    for (const kind of ['user','retried','completion']) {
      assert.ok(labels(render([agent,{kind}]).all('span')).includes('No edits recorded'));
    }
    const changed = render([agent],{...failed,changed_files:[{path:'direct.rs'}]});
    assert.ok(labels(changed.all(review?'summary':'button')).includes('1 file changed'));
  }
}

// Project each task once, keeping the original phase and index for toggles.
{
  const { PlanView } = await import(`${dir}/plan.js`);
  let reads = 0;
  const task = { id: 'item', status: 'in_progress', done: false,
    get text() { reads++; return 'Update the parser'; } };
  const phases = [{ name: 'Done', tasks: [] }, { name: 'Code', tasks: [task] }];
  const plan = { title: 'Release', phases, revision: 3 };
  const doc = new Element('div');
  const toggles = [];
  const view = Object.assign(Object.create(PlanView.prototype), {
    doc, viewMode: 'document', pending: () => false,
    toggle: (source, phase, index) => toggles.push([source.revision, phase, index]),
  });
  document.createTextNode = textContent => ({ textContent });
  document.createDocumentFragment = () => new Element('fragment');
  view.renderDoc(plan, null, false, 'planning', true);
  const mark = doc.all('button').find(button => button.role === 'checkbox');
  assert.equal(mark['aria-label'], 'Update the parser');
  assert.equal(mark['aria-checked'], 'mixed');
  mark.click();
  assert.deepEqual(toggles, [[3, 1, 0]]);
  assert.equal(reads, 1, 'render the existing projection without rereading the raw tasks');
}
