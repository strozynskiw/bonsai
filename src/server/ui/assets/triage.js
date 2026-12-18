// The desktop publishes summaries only. Resolve a request inside its owning
// project, with that project's token and a freshly checked request identity.
import { el, button } from './dom.js';
import { InboxView, inboxEntries, ageLabel } from './inbox.js';
import { resultFacts, resultDetails } from './outcomes.js';
import { sessionTitle, promptFocus, activityText, runClock } from './view.js';

const outcomes = {
  completed: 'Completed', failed: 'Failed', interrupted: 'Interrupted',
  blocked: 'Blocked', unverified: 'Unverified', budget_exhausted: 'Budget exhausted',
};

export function inboxRows(sessions, peers, queue) {
  const rows = [];
  const queued = new Set(queue.map(q => q.id));
  function add(row, peer) {
    const waiting = !peer?.saved && row.pending_interactions;
    const status = row.completion_status;
    const working = row.working && !peer?.saved;
    if (!waiting && ((peer ? row.queued : queued.has(row.id)) || (!working && !Object.hasOwn(outcomes, status)) || (peer?.saved && row.working))) return;
    const time = working ? row.run_started_at_ms : row.task_ended_at_ms || row.updated_at_ms || 0;
    const questions = row.pending_questions || 0;
    const approvals = waiting - questions;
    const label = waiting ? [approvals && approvals + (approvals === 1 ? ' approval' : ' approvals'),
      questions && questions + (questions === 1 ? ' question' : ' questions')].filter(Boolean).join(' · ') : working ? 'Working' : outcomes[status];
    const failedCheck = row.checks_failed || row.completion_verification?.status === 'failed';
    const group = waiting ? 0 : working ? 3 : status === 'completed' && !failedCheck ? 2 : 1;
    rows.push({ row, peer, time, group, label, reviewId: [row.id, status, time].join(':'), key: [peer?.label, row.id, status, time].join(':') });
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
  scope.onchange = () => { limit = 20; body.scrollTop = 0; draw(); };
  head.append(title, scope, button('Close', () => dialog.close(), 'link-button'));
  const list = el('div');
  const coverage = el('div', 'meta');
  coverage.setAttribute('role', 'status');
  const empty = el('p', 'meta', 'You’re all caught up.');
  const more = button('Show more', () => { limit += 20; draw(); });
  const reviewed = item => (item.group === 1 || item.group === 2) && (preferences().reviewed ?? []).includes(item.reviewId);
  const expanded = new Map(), pending = new Set();
  const status = el('div', 'meta inbox-feedback');
  status.setAttribute('role','status');
  const labels = ['All', 'Requests', 'Issues', 'Done', 'Working', 'Reviewed'];
  let prefs;
  let filter = 0, limit = 20, target, rows = [], sessions, peers, queue, last, snapshot, scopeKey;
  labels.forEach((text, i) => filters.append(button(text, () => {
    filter = i;
    limit = 20;
    body.scrollTop = 0;
    draw();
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

  function result(item) {
    const {row, group, key, time, peer, label} = item;
    const line = el('article','inbox-result');
    line.tabIndex = -1;
    line.dataset.group = String(group);
    const info = el('div');
    const project = peer?.name || projects?.name || state.about?.workspace?.name || 'This project';
    const meta = el('div','meta');
    const age = Date.now() - time;
    const when = age < 86400000 ? ageLabel(age) : new Date(time).toLocaleDateString();
    meta.append(el('strong', group < 2 ? 'attention' : '', label), ' · ' + project);
    if (time && group) meta.append(' · ', group === 3 ? runClock(time) : when);
    info.append(meta, el('strong','result-name',sessionTitle(row)));
    const facts = group === 3 ? activityText(row) : group ? resultFacts(row) : '';
    if (facts) info.append(el('div','result-facts',facts));
    line.setAttribute('aria-label',[project, sessionTitle(row), label, facts].filter(Boolean).join(' · '));
    const actions = el('div','actions');
    const go = button(group ? 'Open' : 'Respond', () => {
      dialog.close();
      if (!peer) open(row.id);
      else if (!group && projects.openInbox) projects.openInbox(peer, row.id);
      else projects.openChat(peer, row.id);
    }, 'link-button open-result');
    line.append(info, actions);
    if (group === 1 || group === 2) {
      if (!peer) {
        const run = button(row.completion_status === 'interrupted' ? 'Resume' : 'Retry', async () => {
          if (pending.has(key)) return;
          pending.add(key);
          run.disabled = true;
          status.textContent = 'Checking the latest run…';
          try { status.textContent = await recover(row); }
          catch { status.textContent = 'Could not confirm recovery. Open the chat to check its status.'; }
          finally { pending.delete(key); run.disabled = false; refresh(); }
        });
        run.disabled = pending.has(key);
        if (['failed','interrupted'].includes(row.completion_status)) actions.append(run);
        if (row.completion_status === 'failed') {
          actions.append(button('Reconnect', () => { dialog.close(); reconnect(row); }, 'link-button'),
            button('Switch model', () => { dialog.close(); switchModel(row); }, 'link-button'));
        }
        if (row.completion_verification?.status === 'failed') {
          actions.append(button('Ask to fix', () => { dialog.close(); fix(row); }, 'link-button'));
        }
        if (row.worktree || row.changed_files) actions.append(button('Review', () => { dialog.close(); review(row.id); }, 'link-button'));
        const details = button('Summary', async () => {
          if (expanded.has(key)) expanded.delete(key);
          else {
            const loading = ['Loading summary…'];
            expanded.set(key, loading);
            redraw();
            let lines;
            try { lines = resultDetails(await state.api.sessionTail(row.id, 16), row.completion_status); }
            catch { lines = ['Could not load the summary. Close it and try again.']; }
            if (expanded.get(key) !== loading) return;
            expanded.set(key, lines);
          }
          redraw();
        }, 'link-button');
        details.setAttribute('aria-expanded', String(expanded.has(key)));
        actions.append(details);
        if (expanded.has(key)) {
          const notes = el('div','result-notes');
          for (const text of expanded.get(key)) notes.append(el('div','',text));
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
          (list.children[index]?.querySelector('button') ?? filters.children[filter]).focus();
        } catch { status.textContent = 'Could not save your review status.'; mark.disabled = false; }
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
    badge.textContent = urgent ? String(urgent) : '';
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
      tab.setAttribute('aria-pressed', String(i === filter));
      tab.textContent = labels[i] + (counts[i] ? ' ' + counts[i] : '');
    }
    const show = filter === 5 ? scoped.filter(reviewed)
      : active.filter(r => !filter || r.group === filter - 1);
    const results = show.filter(r => r.group || r.peer);
    const visible = results.slice(0, limit);
    const signature = JSON.stringify([filter, projects?.name, Math.floor(Date.now()/60000),
      visible.map(r => [r.key, r.label, r.group, r.row.title, r.peer?.name, !!r.row.worktree, r.group === 3 ? activityText(r.row) : resultFacts(r.row)])]);
    if (signature !== last) {
      last = signature;
      const active = document.activeElement;
      const line = active?.closest('.inbox-result');
      const index = line && [...line.querySelectorAll('button')].indexOf(active);
      const key = line?.dataset.result;
      list.replaceChildren(...visible.map(item => {
        const node = result(item);
        node.dataset.result = item.key;
        return node;
      }));
      if (key) ([...list.children].find(r => r.dataset.result === key)?.querySelectorAll('button')[index] ?? [...list.children].find(r => r.dataset.result === key) ?? title).focus({preventScroll:true});
    }
    more.hidden = limit >= results.length;
    const restore = promptFocus(prompts.list, title);
    const entries = inboxEntries(state.sessions, state.inbox.waiting, state.inbox.seen);
    for (const entry of entries) entry.title = local + ' · ' + entry.title;
    prompts.render(entries, state.inbox.status(state.sessions));
    if ((!entries.length && !state.inbox.listFailed && !state.sessions.some(row => row.pending_interactions)) || filter > 1 || (scope.value && scope.value !== 'local')) prompts.root.hidden = true;
    prompts.count.textContent = entries.length ? entries.length + ' in ' + local : '';
    empty.hidden = !!show.length || !prompts.root.hidden || !coverage.hidden;
    empty.textContent = ['You’re all caught up.', 'No requests waiting.', 'No issues to inspect.', 'No completed work yet.', 'No agents working.', 'No reviewed results yet.'][filter];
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
      limit = 20;
      state.inbox.checkList();
      dialog.showModal();
      title.focus();
      body.scrollTop = 0;
      draw();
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
