import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
// The assets under test; defaults to this repository's embedded UI.
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { summarizeReads, answeredLine } = await import(`${dir}/view.js`);
const { verificationSummary } = await import(`${dir}/view.js`);
assert.equal(verificationSummary(null).label,'Not verified');
assert.equal(verificationSummary({status:'passed',freshness:'fresh',passed:2,total:2}).label,'Verified');
assert.equal(verificationSummary({status:'passed',passed:2,total:2}).label,'Partially verified');
assert.equal(verificationSummary({status:'passed',freshness:'stale',passed:2,total:2}).label,'Verification stale');
assert.equal(verificationSummary({status:'passed',freshness:'fresh',passed:0,total:0}).label,'Not verified');
assert.equal(verificationSummary({status:'unstable',freshness:'fresh',passed:1,total:2}).label,'Partially verified');
assert.equal(verificationSummary({status:'failed',freshness:'blocked',passed:1,total:2}).label,'Verification failed');
assert.equal(verificationSummary({status:'blocked',passed:0,total:2}).label,'Verification blocked');
const { emptySession, applyEvent, recordAnswer } = await import(`${dir}/store.js`);

const t = (name, status = 'succeeded') => ({ kind: 'tool', name, status });
assert.equal(summarizeReads([t('read'), t('read'), t('grep'), t('glob')]), 'Read 2 files, searched 2 patterns');
assert.equal(summarizeReads([t('grep'), t('read', 'running')]), 'Searching 1 pattern, reading 1 file…');
assert.equal(summarizeReads([t('symbol_search'), t('symbol_search')]), 'Searched 2 symbol queries');

const at = new Date(2026, 11, 6, 12, 4);
const perm = { kind: 'permission', request_id: 7, command: 'cargo test -p auth', decisions: ['allow_once', 'deny'] };
assert.match(answeredLine(perm, { kind: 'permission', decision: 'allow_once' }, at), /^Allowed once · 12:04( PM)? · cargo test -p auth$/);
const q = { kind: 'question', request_id: 8, header: 'Pick', options: [{ label: 'A' }, { label: 'B' }] };
assert.match(answeredLine(q, { kind: 'question', choices: [1] }, at), /^Answered B · 12:04( PM)?$/);

// Resolution before and after the HTTP answer both end in one line.
for (const order of ['event-first', 'answer-first']) {
  const s = emptySession(1);
  applyEvent(s, { kind: 'interaction', request: perm });
  const steps = [
    () => applyEvent(s, { kind: 'interaction_resolved', request_id: 7 }),
    () => recordAnswer(s, 7, 'Allowed once · 12:04'),
  ];
  if (order === 'answer-first') steps.reverse();
  steps.forEach((f) => f());
  const lines = s.items.filter((i) => i.kind === 'answered');
  assert.equal(lines.length, 1, order);
  assert.equal(lines[0].text, 'Allowed once · 12:04', order);
  assert.equal(s.pending.length, 0);
}
console.log('view checks passed');

const { commandDetails } = await import(`${dir}/view.js`);
const { commandOutputPreview } = await import(`${dir}/view.js`);
assert.deepEqual(commandOutputPreview(''), { preview: '', remaining: '', lines: 0 });
assert.deepEqual(commandOutputPreview('one\ntwo\n'), { preview: 'one\ntwo', remaining: '', lines: 2 });
const output = Array.from({ length: 25 }, (_, i) => `line ${i + 1}`);
const folded = commandOutputPreview(output.join('\n') + '\n');
assert.equal(folded.preview.split('\n').length, 20);
assert.equal(folded.remaining, output.slice(20).join('\n'));
assert.equal(folded.lines, 25);
assert.deepEqual(commandOutputPreview(output.slice(0, 20).join('\n')), { preview: output.slice(0, 20).join('\n'), remaining: '', lines: 20 });
assert.deepEqual(commandDetails({ args: '{"command":"git status --short"}', content: {
  rendered: ' M calc.py\nexit 0', stdout: ' M calc.py', stderr: '', exit_code: 0,
} }), { command: 'git status --short', output: ' M calc.py', meta: 'exit 0' });
assert.deepEqual(commandDetails({ args: '{partial', content: {
  rendered: 'untrusted output', stdout: '<script>inert</script>', stderr: 'error',
  exit_code: null, timed_out: true, truncation: { original_bytes: 100 },
} }), { command: '', output: '<script>inert</script>\nerror', meta: 'exit ? · timed out · output truncated' });

const { formatCost } = await import(`${dir}/view.js`);
assert.equal(formatCost(-1), 'cost unknown');
assert.equal(formatCost(null), 'cost unknown');
assert.equal(formatCost(410000), '$0.41');

{
  const { waitNotice } = await import(`${dir}/view.js`);
  // Only a session waiting for the checkout may move; full slots just wait.
  assert.equal(waitNotice('slot_busy').canMove, true);
  assert.match(waitNotice('slot_busy').text, /worktree/);
  assert.equal(waitNotice('agents_busy').canMove, false);
  assert.equal(waitNotice(null).canMove, false);
  console.log('wait notice ok');
}
