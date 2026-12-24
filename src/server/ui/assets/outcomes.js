// Display only recorded evidence. A successful turn alone says nothing about checks.
import { verificationSummary } from './view.js';
import { failureHint } from './chat.js';

const count = (n, name) => n + ' ' + name + (n === 1 ? '' : 's');
const compact = value => String(value ?? '').replace(/\s+/g,' ').trim().slice(0,200);

export function resultFacts(row) {
  const evidence = row.completion_verification;
  const seen = evidence ? verificationSummary(evidence) : row.checks_failed ? verificationSummary({status:'failed'}) : null;
  const total = evidence?.total ?? row.checks_total;
  const passed = evidence?.passed ?? row.checks_passed;
  const checks = seen?.tone === 'verified' || (row.verified && total && passed === total)
    ? count(passed, 'check') + ' passed'
    : total ? [seen?.label ?? 'Unconfirmed', passed + '/' + total + ' passed'].join(' · ')
    : seen?.label && seen.label !== 'Not verified' ? seen.label : evidence ? 'No checks recorded' : null;
  const done = row.todos?.completed ?? row.progress_done;
  const tasks = row.todos?.total ?? row.progress_total;
  const left = tasks - done - (row.todos?.cancelled ?? row.progress_cancelled ?? 0);
  return [row.changed_files > 0 && count(row.changed_files,'file') + ' changed', checks,
    tasks && done + '/' + tasks + ' tasks done', left > 0 && left + ' remaining',
    row.caveats && count(row.caveats, 'caveat')].filter(Boolean).join(' · ');
}

// Fetch excerpts only when expanded, only in the owning workspace. Do not mix
// the previous turn's output with a failure that occurred before a reply.
export function resultDetails(snapshot, expected, title) {
  const items = snapshot.transcript ?? [];
  const end = items.findLastIndex(i => i.type === 'completion_report');
  const report = items[end]?.data;
  if (!report || report.status !== expected || snapshot.state === 'running' ||
      items.slice(end + 1).some(i => i.type.startsWith('user_'))) return { lines: ['This result has changed. Open the chat for the latest update.'] };
  const turn = items.slice(0,end);
  const start = turn.findLastIndex(i => i.type === 'completion_report' || i.type.startsWith('user_'));
  const work = turn.slice(start + 1);
  const error = work.findLast(i => i.type === 'error')?.data?.error;
  const answer = work.findLast(i => i.type === 'assistant_message')?.data?.text;
  const todo = snapshot.todos?.find(t => t.status === 'in_progress') ?? snapshot.todos?.find(t => t.status === 'pending');
  const files = report.changed_files ?? [];
  const request = expected !== 'completed' && turn[start]?.type.startsWith('user_') && compact(turn[start].data?.text);
  const lines = [
    error && (failureHint(error.detail) || compact(error.detail || error.title)),
    ...(report.caveats ?? []).slice(0,3).map(compact),
    request !== title && request,
    compact(answer),
    files.length && files.slice(0,4).map(f => compact(f.path)).join(', ') + (files.length > 4 ? ' +' + (files.length - 4) : ''),
    ...(report.verification?.checks ?? []).slice(0,5).map(c => compact(c.name || c.command || 'Check') + ' · ' + c.status),
    todo && 'Next · ' + compact(todo.content),
  ].filter(Boolean);
  if (!lines.length) lines.push('No additional details recorded.');
  return { lines, error: !!error };
}
