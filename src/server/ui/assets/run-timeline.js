import { el } from './dom.js';

const clock = ms => new Date(ms).toLocaleTimeString([], { hour:'2-digit', minute:'2-digit' });

/** Project one latest task onto the same wall clock as its peers. Never infer
 * a duration from a session update, or backdate an observed approval wait. */
export function interval(card, now, span, seen) {
  const s = card.summary;
  const live = s.working || s.pending_interactions > 0;
  const start = card.queued ? card.queuedAt : live ? s.run_started_at_ms : s.task_started_at_ms;
  const end = live || card.queued ? now : s.task_ended_at_ms;
  if (!Number.isFinite(start) || !Number.isFinite(end) || start > end) return null;
  const position = value => Math.max(0, Math.min(100, 100 * (1 - (now - value) / span)));
  const wait = s.pending_interactions && Number.isFinite(seen) ? Math.min(end, Math.max(start, seen)) : end;
  return { start, end, wait, left:position(start), right:position(end), split:position(wait), earlier:end < now - span };
}

export function axis(now, span) {
  const head = el('div', 'run-axis');
  const scale = el('div', 'run-scale');
  for (let i = 4; i >= 0; i--) scale.append(el('span', '', i ? clock(now - span * i / 4) : 'Now'));
  head.append(el('span', '', 'Agent'), scale, el('span', '', 'Status'));
  return head;
}

export function track(card, now, span, seen) {
  const bar = el('span', 'run-track');
  const bounds = interval(card, now, span, seen);
  if (!bounds || bounds.earlier) {
    bar.textContent = bounds ? 'Before window' : 'Timing unavailable';
    return bar;
  }
  const {start, end, wait, left, right, split} = bounds;
  const segment = (kind, from, to) => {
    const node = el('span', kind);
    node.style.left = from + '%';
    node.style.width = (to - from) + '%';
    bar.append(node);
  };
  segment(card.queued ? 'queued' : card.column, left, split);
  if (wait < end) segment('waiting', split, right);
  const seconds = Math.round((end - start) / 1000);
  const duration = seconds < 60 ? seconds + 's' : Math.floor(seconds/60) + 'm ' + seconds%60 + 's';
  bar.title = clock(start) + ' – ' + clock(end) + ' · ' + duration + (wait < end ? ' · Waiting observed at ' + clock(wait) : '');
  bar.setAttribute('role', 'img');
  bar.setAttribute('aria-label', bar.title);
  return bar;
}
