// Running the project's own checks from a result, and asking for a fix.
import { button as actionButton, el } from './dom.js';
import { verificationSummary } from './view.js';

const FAILED = new Set(['failed', 'timed_out']);

/** What the latest result can offer. Nothing when there is nothing to check. */
export function checkOffer(report) {
  if (!report) return null;
  const checks = report.verification?.checks ?? [];
  if (!checks.length && !report.changed_files?.length) return null;
  const evidence = verificationSummary({ status: report.verification?.status,
    freshness: report.verification_evidence?.freshness,
    passed: checks.filter(check => check.status === 'passed').length, total: checks.length });
  if (evidence.tone === 'verified') return null;
  // Rerunning a build after a build: the evidence says which lane it was.
  return { kind: report.verification?.kind ?? null, again: checks.length > 0,
    failed: checks.filter(check => FAILED.has(check.status)) };
}

/** The latest result, unless something was asked after it. */
export function latestResult(session) {
  const items = session?.items ?? [];
  const at = items.findLastIndex(item => item.kind === 'completion');
  return at < 0 || items.slice(at + 1).some(item => item.kind === 'user') ? null : items[at];
}

export function canRunChecks(session, { readOnly = false, offline = false, busy = false } = {}) {
  return !!session && !readOnly && !offline && !busy && session.mode !== 'planning' &&
    !session.pending?.length && session.goal?.state !== 'active';
}

/** An ordinary request: the chat already holds each command and its output. */
export function fixMessage(failed) {
  return 'Fix what makes these checks fail, then run them again:\n' + failed.map(check =>
    `- \`${check.command || check.name}\` (${check.status === 'timed_out' ? 'timed out' :
      check.exit_code == null ? 'failed' : 'exit code ' + check.exit_code})`).join('\n');
}

export function checksError(e) {
  return ({
    checks_unavailable: 'No test or build command found. Add [verification].test to .bonsai/config.toml',
    checks_need_coding_agent: 'Switch to the coding agent to run checks',
    session_busy: 'Checks can run after the agent finishes',
    workspace_untrusted: 'Trust this workspace to run its commands',
  })[e.code] ?? `Checks not started: ${e.code ?? e.message}`;
}

/** The buttons for an offer. */
export function checkButtons(offer, { run, fix }) {
  const node = el('span', 'check-actions');
  if (offer.failed.length) {
    const button = actionButton('Fix', () => fix(offer.failed), 'button primary');
    button.title = 'Ask the agent to fix the failing checks';
    node.append(button);
  }
  const button = actionButton(offer.again ? 'Run again' : 'Run checks', () => run(offer.kind), 'button');
  button.title = 'Run the project’s own test or build command. Nothing is edited';
  node.append(button);
  return node;
}
