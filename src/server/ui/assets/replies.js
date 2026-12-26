import { requestId } from './api.js';
import { button, el } from './dom.js';
import { followupKey, isRunning } from './store.js';

export function moveReply(queue, item, to) {
  const from = queue.items.indexOf(item);
  if (from < 0 || to < 0 || to >= queue.items.length || queue.busy || queue.editing) return false;
  queue.items.splice(from, 1);
  queue.items.splice(to, 0, item);
  return true;
}

// The editor pauses the whole queue. Its text belongs to this item, never to
// the main composer or to whichever session happens to be visible next.
export function replyQueue({ state, list, drafts, blocked, schedule, confirm, refresh, hint }) {
  const { replies } = drafts;
  function remove(id, q, item) {
    const index = q.items.indexOf(item);
    if (replies.get(id) !== q || index < 0) return;
    q.items.splice(index, 1);
    if (!q.items.length && !q.joined?.length) replies.delete(id);
    drafts.update();
    schedule();
  }

  async function deliver(id, q, item, after) {
    q.busy = item;
    q.paused = false;
    state.sending.add(id);
    schedule();
    try {
      // If the server admitted the turn but its response was lost, replay
      // the original receipt even if that turn has since finished.
      item.delivery ??= {after, request:requestId()};
      const receipt = await state.api.message(id, item.text, null, item.images, item.delivery);
      item.delivery = null;
      if (!receipt.run_id || receipt.state === 'interrupted') { q.paused = true; return; }
      q.run = receipt.run_id;
      remove(id, q, item);
    } catch (e) {
      q.paused = true;
      if (e.status >= 400 && e.status < 500) item.delivery = null;
      if (state.session?.id === id) hint((item.delivery ? 'Delivery unconfirmed' : 'Not sent') + ' · ' + (e.code || e.message));
    } finally {
      state.sending.delete(id);
      q.busy = null;
      schedule();
    }
  }

  // The running turn reads it at its next step. It stays in `joined` until the
  // server says so, because a turn can still end first.
  async function join(id, q, item, run) {
    q.busy = item;
    schedule();
    try {
      item.delivery ??= {into:run, request:requestId()};
      const receipt = await state.api.message(id, item.text, null, item.images, item.delivery);
      if (receipt.state === 'interrupted') { item.delivery = null; return; }
      if (receipt.state !== 'finished') (q.joined ??= []).push(item);
      q.run = item.delivery.into;
      q.paused = false;
      remove(id, q, item);
    } catch (e) {
      const refused = e.status >= 400 && e.status < 500;
      if (refused) item.delivery = null;
      if (state.session?.id === id) {
        hint(e.code === 'message_conflict' ? 'This turn takes no more messages · still queued'
          : (refused ? 'Not sent' : 'Delivery unconfirmed') + ' · ' + (e.code || e.message));
      }
    } finally {
      q.busy = null;
      schedule();
    }
  }

  // The turn ended. Its receipts say which replies it never read; those go
  // first in the queue again, behind a reply the user stopped the turn for.
  async function settle(id, q) {
    const joined = q.joined, missed = [], unsettled = [];
    q.busy = joined[0];
    for (const item of joined) {
      const {into, request} = item.delivery;
      const seen = state.session?.id === id && state.session.followups.get(followupKey(into, request))?.queued;
      if (seen === 'delivered') continue;
      try {
        const receipt = await state.api.message(id, item.text, null, item.images, item.delivery);
        if (receipt.state === 'interrupted') { item.delivery = null; missed.push(item); }
        else if (receipt.state !== 'finished') unsettled.push(item);
      } catch (e) {
        if (e.status >= 400 && e.status < 500) { q.paused = true; missed.push(item); }
        else unsettled.push(item);
      }
    }
    q.joined = unsettled;
    q.items.splice(q.interrupt ? 1 : 0, 0, ...missed);
    q.busy = null;
    if (!q.items.length && !unsettled.length && replies.get(id) === q) replies.delete(id);
    drafts.update();
    schedule();
  }

  function flush(all) {
    for (const [id, q] of replies) {
      const row = all.find(x => x.id === id);
      if (row && q.joined?.length && !q.busy && !q.editing && !blocked(id)
          && (!row.working || row.last_finished?.run_id === q.joined[0].delivery.into)) settle(id, q);
      if (q.joined?.length || !q.items.length) continue;
      if (!row || q.busy || q.editing || q.paused || state.sending.has(id) || row.working || row.pending_interactions || blocked(id)) continue;
      const end = row.last_finished;
      if (q.items[0].delivery || !q.run || end?.run_id !== q.run || row.goal_state === 'active' ||
          // A finished answer without passing checks still ends the turn.
          !['completed', 'unverified', 'blocked', q.interrupt && 'interrupted'].includes(end.status)) {
        q.paused = true;
        q.interrupt = false;
        continue;
      }
      q.interrupt = false;
      deliver(id, q, q.items[0], q.run);
    }
  }

  function allowed(id) {
    const s = state.session;
    return s?.id === id && s.runId && !s.pending.length && !s.stopping && s.goal?.state !== 'active'
      && !state.sending.has(id) && !state.readOnly && state.link !== 'reconnecting' && !blocked(id);
  }

  async function sendNow(id, q, item) {
    if (!allowed(id) || q.busy || q.editing || q.interrupt) return;
    const run = state.session.runId;
    if (item.delivery ? item.delivery.into : isRunning(state.session)) return join(id, q, item, run);
    return deliver(id, q, item, run);
  }

  async function stopAndSend(id, q, item) {
    if (!allowed(id) || q.busy || q.editing || q.interrupt || item.delivery || !isRunning(state.session)) return;
    const run = state.session.runId;
    q.busy = item;
    schedule();
    try {
      if (!await confirm('Stop and send this reply?', 'Changes already made will stay. Other replies will wait for this turn to finish.', 'Stop and send')) return;
      if (!allowed(id) || state.session.runId !== run || !isRunning(state.session) || replies.get(id) !== q) return;
      await state.api.interrupt(id, run);
      // Do not dispatch until a poll confirms that exact run ended.
      q.busy = null;
      moveReply(q, item, 0);
      q.run = run;
      q.interrupt = true;
      q.paused = false;
      refresh();
    } catch (e) {
      q.paused = true;
      hint('Stop not confirmed · ' + (e.code || e.message));
    } finally {
      q.busy = null;
      schedule();
    }
  }

  function controls(id, q, item) {
    const node = el('div', 'composer-actions');
    const status = el('span', 'meta');
    const name = el('span', 'title');
    const input = el('textarea');
    input.rows = 2;
    input.setAttribute('aria-label', 'Edit queued message');
    function finish(save) {
      if (save && !input.value.trim() && !item.images.length) return input.focus();
      if (save) item.text = input.value.trim();
      q.editing = null;
      render(id);
      edit.focus();
      refresh();
    }
    const edit = button('Edit', () => {
      q.editing = item;
      input.value = item.text;
      render(id);
      input.focus();
    }, 'link-button');
    const save = button('Save', () => finish(true));
    const cancel = button('Cancel', () => finish(false), 'link-button');
    input.onkeydown = e => {
      if (e.isComposing || (e.key !== 'Escape' && (e.key !== 'Enter' || e.shiftKey))) return;
      e.preventDefault();
      e.stopPropagation();
      finish(e.key === 'Enter');
    };
    function arrow(delta) {
      const b = button(delta < 0 ? '↑' : '↓', () => {
        if (!moveReply(q, item, q.items.indexOf(item) + delta)) return;
        render(id);
        (b.disabled ? edit : b).focus();
      }, 'link-button');
      b.title = delta < 0 ? 'Move up' : 'Move down';
      return b;
    }
    const up = arrow(-1), down = arrow(1);
    const send = button('Send now', () => sendNow(id, q, item), 'link-button');
    const stop = button('Stop & send', () => stopAndSend(id, q, item), 'link-button');
    const discard = button('Remove', () => remove(id, q, item), 'link-button');
    node.append(status, name, input, save, cancel, up, down, edit, discard, stop, send);
    item.node = node;
    item.sync = i => {
      const editing = item === q.editing;
      const locked = !!(q.busy || q.editing || q.interrupt);
      const text = item.text + (item.images.length ? ' · ' + item.images.length + ' attached' : '');
      const label = editing ? 'Editing' : q.interrupt ? 'Stopping…' : q.busy === item ? 'Pending…' : q.paused ? 'Paused' : 'Queued ' + (i + 1);
      if (status.textContent !== label) status.textContent = label;
      if (name.textContent !== text) name.textContent = name.title = text;
      input.hidden = save.hidden = cancel.hidden = !editing;
      name.hidden = edit.hidden = send.hidden = discard.hidden = editing;
      up.hidden = down.hidden = editing || q.items.length < 2;
      discard.disabled = locked;
      edit.disabled = locked || !!item.delivery;
      up.disabled = locked || !i;
      down.disabled = locked || i === q.items.length - 1;
      send.disabled = stop.disabled = locked || !allowed(id);
      const running = isRunning(state.session);
      stop.hidden = editing || !running || !!item.delivery;
      const action = item.delivery && !q.busy ? 'Check delivery' : 'Send now';
      if (send.textContent !== action) send.textContent = action;
      send.title = running && !item.delivery ? 'The agent reads it at its next step' : '';
      for (const b of [up,down,edit,discard,stop,send]) {
        b.setAttribute('aria-label', (b === up || b === down ? b.title : b.textContent) + ' · reply ' + (i + 1));
      }
    };
  }

  function render(id) {
    const q = replies.get(id);
    const rows = q?.items ?? [];
    for (const [i, item] of rows.entries()) {
      if (!item.node) controls(id, q, item);
      item.sync(i);
      if (list.children[i] !== item.node) list.insertBefore(item.node, list.children[i] ?? null);
    }
    while (list.children.length > rows.length) list.lastChild.remove();
  }
  return { render, flush };
}
