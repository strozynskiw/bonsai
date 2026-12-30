// Display only recorded evidence. A successful turn alone says nothing about checks.
import { plural as count, verificationSummary } from './view.js';
import { failureHint } from './chat.js';

const compact = value => String(value ?? '').replace(/\s+/g,' ').trim().slice(0,200);

export function resultFacts(row) {
  const evidence = row.completion_verification;
  const seen = evidence ? verificationSummary(evidence) : row.checks_failed ? verificationSummary({status:'failed'}) : null;
  const total = evidence?.total ?? row.checks_total;
  const passed = evidence?.passed ?? row.checks_passed;
  const checks = seen?.tone === 'verified' || (row.verified && total && passed === total)
    ? count(passed, 'check') + ' passed'
    : total ? [seen?.label ?? 'Unconfirmed', passed + '/' + total + ' passed'].join(' · ')
    : seen?.label ?? null;
  const done = row.todos?.completed ?? row.progress_done;
  const tasks = row.todos?.total ?? row.progress_total;
  const left = tasks - done - (row.todos?.cancelled ?? row.progress_cancelled ?? 0);
  return [row.changed_files > 0 && count(row.changed_files,'file') + ' changed', checks,
    tasks && done + '/' + tasks + ' tasks done', left > 0 && left + ' remaining',
    row.caveats && count(row.caveats, 'caveat')].filter(Boolean).join(' · ');
}

/** The latest turn once it has finished, or null while newer work is under way.
 * Do not mix the previous turn's output with a failure that occurred before a reply. */
export function lastResult(snapshot) {
  const items = snapshot.transcript ?? [];
  const end = items.findLastIndex(i => i.type === 'completion_report');
  const report = items[end]?.data;
  if (!report || snapshot.state === 'running' || items.slice(end + 1).some(i => i.type.startsWith('user_'))) return null;
  const turn = items.slice(0,end);
  const start = turn.findLastIndex(i => i.type === 'completion_report' || i.type.startsWith('user_'));
  const work = turn.slice(start + 1);
  return {
    report,
    request: turn[start]?.type.startsWith('user_') ? turn[start].data?.text : null,
    error: work.findLast(i => i.type === 'error')?.data?.error,
    answer: work.findLast(i => i.type === 'assistant_message')?.data?.text,
    files: report.changed_files ?? [],
    todo: snapshot.todos?.find(t => t.status === 'in_progress') ?? snapshot.todos?.find(t => t.status === 'pending'),
  };
}

const errorText = error => error && (failureHint(error.detail) || compact(error.detail || error.title));

/** What is left to do after a turn, most urgent first. */
export function nextSteps({ report, error, todo }) {
  const checks = (report.verification?.checks ?? []).filter(c => c.status !== 'passed').slice(0,3);
  return [
    errorText(error),
    ...checks.map(c => compact(c.name || c.command || 'Check') + ' · ' + c.status),
    ...(report.caveats ?? []).slice(0,3).map(compact),
    todo && 'Next task · ' + compact(todo.content),
  ].filter(Boolean);
}

// Fetch excerpts only when expanded, only in the owning workspace.
export function resultDetails(snapshot, expected, title) {
  const result = lastResult(snapshot);
  if (result?.report.status !== expected) return { lines: ['Result changed. Open chat for details.'] };
  const { report, error, answer, todo, files } = result;
  const request = expected !== 'completed' && compact(result.request);
  const lines = [
    errorText(error),
    ...(report.caveats ?? []).slice(0,3).map(compact),
    request !== title && request,
    compact(answer),
    files.length && files.slice(0,4).map(f => compact(f.path)).join(', ') + (files.length > 4 ? ' +' + (files.length - 4) : ''),
    ...(report.verification?.checks ?? []).slice(0,5).map(c => compact(c.name || c.command || 'Check') + ' · ' + c.status),
    todo && 'Next · ' + compact(todo.content),
  ].filter(Boolean);
  if (!lines.length) lines.push('No details recorded.');
  return { lines, error: !!error };
}
