// The desktop publishes summaries only. Resolve a request inside its owning
// project, with that project's token and a freshly checked request identity.
import { el, button, liveRegion } from './dom.js';
import { InboxView, inboxEntries, ageLabel } from './inbox.js';
import { resultFacts, resultDetails } from './outcomes.js';
import { sessionTitle, promptFocus, activityText, runClock } from './view.js';

const outcomes = {
  completed: 'Completed', failed: 'Failed', interrupted: 'Interrupted', unsaved: 'Result unsaved',
  blocked: 'Blocked', unverified: 'Unverified', budget_exhausted: 'Budget exhausted',
};

export function inboxRows(sessions, peers, queue) {
  const rows = [];
  const queued = new Set(queue.map(q => q.id));
  function add(row, peer) {
    const waiting = !peer?.saved && row.pending_interactions;
    // A previous report cannot offer recovery for a later unsaved attempt.
    const status = row.unsaved_result ? 'unsaved' : row.completion_status;
    const working = row.working && !peer?.saved;
    if (!waiting && ((peer ? row.queued : queued.has(row.id)) || (!working && !Object.hasOwn(outcomes, status)) || (peer?.saved && row.working))) return;
    const time = working ? row.run_started_at_ms : row.task_ended_at_ms || row.updated_at_ms || 0;
    const questions = row.pending_questions || 0;
    const approvals = waiting - questions;
    const label = waiting ? [approvals && approvals + (approvals === 1 ? ' approval' : ' approvals'),
      questions && questions + (questions === 1 ? ' question' : ' questions')].filter(Boolean).join(' · ') : working ? 'Working' : outcomes[status];
    const failedCheck = row.checks_failed || row.completion_verification?.status === 'failed';
    const group = waiting ? 0 : working ? 3 : status === 'completed' && !failedCheck ? 2 : 1;
    const key = [row.id, status, time].join(':');
    // Only a saved result has evidence and review actions.
    const reviewId = !waiting && !working && !row.unsaved_result && key;
    rows.push({ row, peer, time, group, label, reviewId, key: [peer?.label, key].join(':') });
  }
  for (const row of sessions) add(row, null);
  for (const peer of peers ?? []) {
    if (!peer.current && !peer.loading) for (const row of peer.agents ?? []) add(row, peer);
  }
  return rows.sort((a,b) => a.group - b.group || b.time - a.time);
}

export function createInbox({ state, projects, $, answer, open, refresh, review, invalidate, preferences, save, recover, reconnect, switchModel, fix }) {
  const dialog = $('unified-inbox');
  const badge = $('inbox-count');
  const body = el('div', 'rewind-body');
  const filters = el('div', 'segmented');
  const prompts = new InboxView(el('div', 'inbox'), {
    answer, retry: refresh, open(id, target) { dialog.close(); open(id, target); },
  }, state.responses);
  const title = el('h2', '', 'Inbox');
  title.id = 'inbox-title';
  title.tabIndex = -1;
  const head = el('div', 'rewind-head');
  const scope = el('select');
  scope.setAttribute('aria-label', 'Filter inbox by project');
  scope.onchange = resetList;
  head.append(title, scope, button('Close', () => dialog.close(), 'link-button'));
  const list = el('div');
  const coverage = liveRegion('status', 'div', 'meta');
  const empty = el('p', 'meta');
  const more = button('Show more', () => { limit += 20; draw(); });
  const reviewed = item => item.reviewId && (preferences().reviewed ?? []).includes(item.reviewId);
  const expanded = new Map(), pending = new Set();
  const status = el('div', 'meta inbox-feedback');
  status.setAttribute('role','status');
  const labels = ['All', 'Requests', 'Issues', 'Done', 'Working', 'Reviewed'];
  let prefs;
  let filter = 0, limit = 20, target, rows = [], sessions, peers, queue, last, snapshot, scopeKey;
  function resetList() {
    limit = 20;
    body.scrollTop = 0;
    draw();
  }
  labels.forEach((text, i) => filters.append(button(text, () => {
    filter = i;
    resetList();
  }, '')));
  body.append(coverage, prompts.root, list, more, empty);
  const keys = el('div','meta inbox-keys','J / K Move · Enter Open · A Focus actions · Esc Close');
  dialog.append(head, filters, status, body, keys);
  dialog.addEventListener('keydown', event => {
    if (event.isComposing || event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey ||
        event.target.closest('input,textarea,select,[contenteditable]')) return;
    const items = [...dialog.querySelectorAll('.inbox-card,.inbox-result')].filter(n => n.getClientRects().length);
    if (!items.length) return;
    const item = event.target.closest('.inbox-card,.inbox-result');
    const key = event.key.toLowerCase();
    if (key === 'j' || key === 'k') {
      event.preventDefault();
      const index = item ? items.indexOf(item) + (key === 'j' ? 1 : -1) : key === 'j' ? 0 : -1;
      items[(index + items.length) % items.length].focus();
    } else if (item && event.target === item && ['enter','a'].includes(key)) {
      event.preventDefault();
      if (key === 'enter' && !event.repeat) item.querySelector('.inbox-session,.open-result')?.click();
      if (key === 'a') item.querySelector('button:not(.inbox-session):enabled:not([hidden]),input,textarea')?.focus();
    }
  });
  dialog.onclose = () => { expanded.clear(); last = null; prompts.leave(); target = null; invalidate(); };

  function result(item, local) {
    const {row, group, key, time, peer, label, facts} = item;
    const line = el('article','inbox-result');
    line.dataset.result = key;
    line.tabIndex = -1;
    line.dataset.group = group;
    const info = el('div');
    const name = sessionTitle(row);
    const project = peer?.name || local;
    const meta = el('div','meta');
    const age = Date.now() - time;
    const when = age < 86400000 ? ageLabel(age) : new Date(time).toLocaleDateString();
    meta.append(el('strong', group < 2 ? 'attention' : '', label), ' · ' + project);
    if (time && group) meta.append(' · ', group === 3 ? runClock(time) : when);
    info.append(meta, el('strong','result-name',name));
    if (facts) info.append(el('div','result-facts',facts));
    line.setAttribute('aria-label',[project, name, label, facts].filter(Boolean).join(' · '));
    const actions = el('div','actions');
    const go = button(group ? 'Open' : 'Respond', () => {
      dialog.close();
      if (!peer) open(row.id);
      else if (!group && projects.openInbox) projects.openInbox(peer, row.id);
      else projects.openChat(peer, row.id);
    }, 'link-button open-result');
    line.append(info, actions);
    if (item.reviewId) {
      if (!peer) {
        const link = (text, action) => button(text, () => { dialog.close(); action(row); }, 'link-button');
        const failed = row.completion_status === 'failed';
        const failedChecks = row.completion_verification?.status === 'failed';
        if (failedChecks) actions.append(link('Ask to fix', fix));
        if (failed || row.completion_status === 'interrupted') {
          const run = button(failed ? 'Retry' : 'Resume', async () => {
            if (pending.has(key)) return;
            pending.add(key);
            run.disabled = true;
            status.textContent = 'Checking the latest run…';
            try { status.textContent = await recover(row); }
            catch { status.textContent = 'Recovery unconfirmed. Open the chat to check.'; }
            finally { pending.delete(key); run.disabled = false; refresh(); }
          });
          run.disabled = pending.has(key);
          actions.append(run);
        }
        if (row.worktree || row.changed_files) actions.append(link('Review', review));
        const details = button('Summary', async () => {
          if (expanded.has(key)) expanded.delete(key);
          else {
            const loading = { lines: ['Loading summary…'] };
            expanded.set(key, loading);
            redraw();
            let summary;
            try { summary = resultDetails(await state.api.sessionTail(row.id, 16), row.completion_status, name); }
            catch { summary = { lines: ['Summary unavailable. Reopen to retry.'] }; }
            if (expanded.get(key) !== loading) return;
            expanded.set(key, summary);
          }
          redraw();
        }, 'link-button');
        const summary = expanded.get(key);
        details.setAttribute('aria-expanded', !!summary);
        actions.append(details);
        if (summary) {
          const notes = el('div','result-notes');
          for (const text of summary.lines) notes.append(el('div','',text));
          // A failed completion alone is not evidence of an execution error.
          if (summary.error && row.provider_id && failed && !failedChecks) {
            const repair = el('div','actions');
            repair.append(link('Reconnect', reconnect), link('Switch model', switchModel));
            notes.append(repair);
          }
          line.append(notes);
        }
      }
      actions.append(go);
      const mark = button(reviewed(item) ? 'Restore' : 'Mark reviewed', async () => {
        const index = [...list.children].indexOf(line);
        mark.disabled = true;
        try {
          await save({key:'reviewed', project:false, value:{id:item.reviewId, remove:reviewed(item)}});
          draw();
          // Never move a repeated Enter press onto Retry or Resume.
          (list.children[index] ?? filters.children[filter]).focus();
        } catch { status.textContent = 'Could not save review status.'; mark.disabled = false; }
      }, 'link-button');
      actions.append(mark);
    } else actions.append(go);
    return line;
  }

  function redraw() { last = null; draw(); }

  function draw() {
    const unseen = r => !reviewed(r);
    const count = items => items.reduce((sum, item) => sum + (item.group ? 1 : item.row.pending_interactions), 0);
    const urgent = count(rows.filter(r => r.group < 2 && unseen(r)));
    badge.textContent = urgent || '';
    if (!dialog.open) return;
    const missing = peers?.filter(p => !p.current && (p.loading || !p.agents)) ?? [];
    coverage.hidden = !missing.length;
    coverage.textContent = missing.length ? 'Waiting for updates from ' + missing.map(p => p.name).join(', ') : '';
    const local = projects?.name || state.about?.workspace?.name || 'This project';
    const choices = new Map([['', 'All projects'], ['local', local]]);
    for (const {peer} of rows) if (peer) choices.set(peer.label, peer.name);
    const key = JSON.stringify([...choices]);
    if (key !== scopeKey) {
      scopeKey = key;
      const previous = scope.value;
      scope.replaceChildren(...[...choices].map(([value, name]) => new Option(name, value)));
      scope.value = choices.has(previous) ? previous : '';
      scope.hidden = choices.size < 3;
    }
    const scoped = scope.value ? rows.filter(r => (r.peer?.label ?? 'local') === scope.value) : rows;
    const active = scoped.filter(unseen);
    const counts = [count(active), ...[0,1,2,3].map(n => count(active.filter(r => r.group === n))), scoped.length - active.length];
    for (const [i, tab] of [...filters.children].entries()) {
      tab.setAttribute('aria-pressed', i === filter);
      tab.textContent = labels[i] + (counts[i] ? ' ' + counts[i] : '');
    }
    const show = filter === 5 ? scoped.filter(reviewed)
      : active.filter(r => !filter || r.group === filter - 1);
    const results = show.filter(r => r.group || r.peer);
    const visible = results.slice(0, limit).map(item => ({
      ...item, facts: item.group === 3 ? activityText(item.row) : item.reviewId ? resultFacts(item.row) : '',
    }));
    const signature = JSON.stringify([filter, local, Math.floor(Date.now()/60000),
      visible.map(r => [r.key, r.label, r.group, r.row.title, r.peer?.name, !!r.row.worktree, r.facts])]);
    if (signature !== last) {
      last = signature;
      const active = document.activeElement;
      const line = active?.closest('.inbox-result');
      const index = line && [...line.querySelectorAll('button')].indexOf(active);
      const key = line?.dataset.result;
      list.replaceChildren(...visible.map(item => result(item, local)));
      if (key) {
        const row = [...list.children].find(r => r.dataset.result === key);
        (row?.querySelectorAll('button')[index] ?? row ?? title).focus({preventScroll:true});
      }
    }
    more.hidden = limit >= results.length;
    const restore = promptFocus(prompts.list, title);
    const entries = inboxEntries(state.sessions, state.inbox.waiting, state.inbox.seen);
    for (const entry of entries) entry.title = local + ' · ' + entry.title;
    prompts.render(entries, state.inbox.status(state.sessions));
    if ((!entries.length && !state.inbox.listFailed && !state.sessions.some(row => row.pending_interactions)) || filter > 1 || (scope.value && scope.value !== 'local')) prompts.root.hidden = true;
    prompts.count.textContent = entries.length ? entries.length + ' in ' + local : '';
    empty.hidden = !!show.length || !prompts.root.hidden || !coverage.hidden;
    empty.textContent = filter ? 'No results in ' + labels[filter] + '.' : 'You’re all caught up.';
    restore?.();
    if (target) {
      const card = prompts.cardNodes.find(node => node.dataset.sessionId === String(target));
      if (card) { target = null; card.focus(); }
    }
  }

  return {
    get visible() { return dialog.open; },
    show(id) {
      target = id;
      status.textContent = '';
      scope.value = '';
      filter = id ? 1 : 0;
      state.inbox.checkList();
      dialog.showModal();
      title.focus();
      resetList();
      refresh();
    },
    render() {
      if (prefs !== preferences().reviewed || sessions !== state.sessions || peers !== projects?.peers || queue !== state.queue) {
        prefs = preferences().reviewed;
        sessions = state.sessions;
        peers = projects?.peers;
        queue = state.queue;
        rows = inboxRows(sessions, peers, queue);
      } else if (!dialog.open) return;
      else if (snapshot === state.inbox.generation && !state.inbox.listFailed && !state.inbox.loading) return;
      snapshot = state.inbox.loading ? null : state.inbox.generation;
      draw();
    },
  };
}
