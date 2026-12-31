// DOM rendering. Every text from the server goes through textContent or the
// safe markdown renderer; nothing is assigned as HTML.
import { button as actionButton, el, liveRegion, navigationKey, plural } from './dom.js';
import { netCount } from './store.js';
import { patchMarkdown } from './markdown.js';
import { entryKey } from './responses.js';

export { el, plural };

const DIFF_PREVIEW_LINES = 8;
const detailLoaders = new WeakMap();
const previewLines = new WeakMap();
export const completionLinks = new WeakMap();
const inspectionViews = new WeakMap();
const workGroups = new WeakMap();

export function revealWork(node) {
  const group = workGroups.get(node.closest('.item'));
  if (!group || group.open) return;
  group.open = true;
  group.ontoggle();
}

/** A recorded start distinguishes calls whose provider id was reused. */
export function toolDisclosureKey(item, forReview = false) {
  const start = item.timing?.started_at_ms;
  if (item.kind !== 'tool' || !item.id || typeof item.id !== 'string' || !Number.isSafeInteger(start)) return null;
  return JSON.stringify(forReview ? [item.id, item.name, start] : [item.id, item.name, item.args, start]);
}

function addUnique(map, key, value) {
  map.set(key, map.has(key) ? null : value);
}

function uniqueTools(items, forReview = false) {
  const candidates = new Map();
  for (const item of items) {
    if (forReview && !recordedDiff(item)) continue;
    const key = toolDisclosureKey(item, forReview);
    if (key) addUnique(candidates, key, item.key);
  }
  return candidates;
}

// Row numbers move when a snapshot drops earlier turns. Never persist tool
// arguments in a comment or guess which of two identical calls it belongs to.
export function editAnchors(items) {
  const anchors = new Map();
  for (const [identity, key] of uniqueTools(items, true)) {
    if (key) anchors.set(key, identity);
  }
  return anchors;
}

/** Ambiguous legacy identities must not transfer disclosure or keyboard focus. */
export function matchToolDisclosures(items, saved) {
  const candidates = uniqueTools(items), previous = new Map();
  for (const row of saved) addUnique(previous, row.identity, row);
  const matches = new Map();
  for (const [identity,row] of previous) {
    const key = candidates.get(identity);
    if (row && key) matches.set(key,row);
  }
  return matches;
}

function disclosure(node, focused = document.activeElement) {
  const output = node.querySelector('.command-overflow');
  return {open:node.open, outputOpen:output?.open,
    focus:focused === output?.firstChild ? 'output' : focused === node.firstChild ? 'summary' : null};
}

function restoreDisclosure(node, row) {
  node.open = row.open;
  const output = node.querySelector('.command-overflow');
  if (output && row.outputOpen && !output.open) {
    output.open = true;
    detailLoaders.get(output)?.();
  }
  if (row.focus === 'output') return output?.firstChild ?? node.firstChild;
  if (row.focus === 'summary') return node.firstChild;
}

export function captureToolDisclosures(items, cache) {
  const saved = [];
  let focusedGroup;
  for (const item of items) {
    const identity = toolDisclosureKey(item), {node, group} = cache.get(item.key) ?? {};
    if (!identity || !(node instanceof HTMLDetailsElement)) continue;
    const row = disclosure(node);
    if (group && focusedGroup !== group && document.activeElement === group.firstChild) {
      row.focus = 'group';
      focusedGroup = group;
    }
    saved.push({identity, groupOpen:group?.open, ...row});
  }
  return saved;
}

export function restoreToolDisclosures(items, cache, saved) {
  for (const [key,row] of matchToolDisclosures(items,saved)) {
    const {node, group} = cache.get(key) ?? {};
    if (!(node instanceof HTMLDetailsElement)) continue;
    if (group && (row.groupOpen ?? (row.open || row.focus))) {
      group.open = true;
      group.ontoggle?.();
    }
    const target = restoreDisclosure(node, row);
    (row.focus === 'group' ? (group ?? node).firstChild : target)?.focus({preventScroll:true});
  }
}

/** Chat and Review must agree on which requests have an unambiguous link. */
export function uniqueReviewRequests(items, requests) {
  const unique = new Map();
  if (requests?.size) {
    for (const item of items) {
      if (item.kind === 'user' && !item.images?.length && requests.has(item.text)) {
        addUnique(unique, item.text, requests.get(item.text));
      }
    }
  }
  return unique;
}

// Only link an uninterrupted, completed exchange. Queued steering
// messages can appear in another turn, and an edit is never acceptance.
export function completedReviewTurns(items, unique, onRequest, onIncomplete) {
  const turns = new Map();
  if (!unique.size) return turns;
  let turn = null;
  for (const item of items) {
    if (item.kind === 'user') {
      const batch = !item.images?.length && unique.get(item.text);
      if (batch) onRequest?.(item, batch);
      turn = batch && !item.queued && !item.requestId
        ? { batch, edits: new Map(), reply: null } : null;
    } else if (turn && item.kind === 'tool') {
      turn.reply = null;
      editFiles(recordedDiff(item)).forEach((file, i) => {
        if (!turn.edits.has(file.path)) turn.edits.set(file.path, []);
        turn.edits.get(file.path).push({ file, key: item.key + ':' + i, itemKey: item.key, fileIndex: i });
      });
    } else if (turn && item.kind === 'assistant') {
      turn.reply = item.streaming ? null : item.text?.length > 1200 ? item.text.slice(0, 1200) + '…' : item.text;
    } else if (turn && item.kind === 'error') {
      // The failure report may follow the error. Never publish partial text.
      turn.error = true;
    } else if (item.kind === 'retried') {
      turn = null;
    } else if (turn && item.kind === 'completion') {
      if (item.report?.status === 'completed') {
        if (!turn.error) turns.set(item, turn);
      } else onIncomplete?.(item, turn.batch);
      turn = null;
    }
  }
  // Only edits after the completion can date a reply. Include ordinary
  // chat turns and multi-file edits without adding them to the comparison.
  const later = new Set();
  let remaining = turns.size;
  for (let i = items.length - 1; i >= 0 && remaining; i--) {
    const item = items[i];
    if (item.kind === 'tool') {
      for (const file of editFiles(recordedDiff(item))) later.add(file.path);
    }
    const reply = turns.get(item);
    if (reply) {
      reply.newer = new Set(reply.batch.filter(c => later.has(c.path)).map(c => c.path));
      remaining--;
    }
  }
  return turns;
}

// A snapshot, older page or discarded attempt replaces the items array.
// Appends change the last cache entry. The reducer versions in-place changes.
const transcriptFrames = new WeakMap();

/** Returns true if only the tail needs checking for unread updates. */
export function renderTranscript(container, session, cache, inspect, images, requests, fold = true) {
  const { items, historyVersion, pending, offset, paging } = session;
  const tail = items.at(-1);
  if (!tail && !offset) {
    if (!container.querySelector('.empty')) {
      container.replaceChildren(el('div', 'empty', 'No messages yet. Send one to start the run.'));
    }
    cache.clear();
    return false;
  }
  const frame = transcriptFrames.get(items);
  const last = cache.get(tail?.key);
  if (last && last === frame?.last && frame.fold === fold && frame.historyVersion === historyVersion &&
      frame.pending === pending && frame.paging === paging && frame.requests === requests &&
      (last.version === tail.version || updateItem(last.node, tail))) {
    last.version = tail.version;
    // Resolve and Reopen are local decisions, independent of server events.
    for (const [item, turn] of frame.turns) cache.get(item.key).updateReview(turn);
    return true;
  }
  container.querySelector('.empty')?.remove();
  let focused = document.activeElement;
  const unique = uniqueReviewRequests(items, requests);
  const turns = completedReviewTurns(items, unique);
  // Keep the report positions too. Searching the whole history for
  // each completion would make long conversations quadratic.
  const keep = new Map(items.map((item, index) => [item.key, index]));
  const rows = groupActivity(items, fold);
  if (offset > 0) rows.unshift({ key: 'earlier', kind: 'earlier', version: `${offset}:${paging}`, offset, paging });
  const mergeFocus = new Map();
  for (const row of rows) {
    if (!keep.has(row.key)) keep.set(row.key, -1);
    for (const key of row.merged ?? []) {
      keep.delete(key);
      const old = cache.get(key)?.node;
      if (old?.open || old?.contains(focused)) {
        mergeFocus.set(row.key, mergeFocus.get(row.key) || old.contains(focused));
      }
    }
  }
  for (const [key, entry] of cache) {
    if (!keep.has(key)) {
      entry.node.remove();
      cache.delete(key);
    }
  }
  // Keep the actual calls cached even as a run grows, splits or joins older history.
  function place(item, parent, previous, latest, group = null) {
    let entry = cache.get(item.key);
    const oldGroup = entry?.group ?? null;
    const turn = turns.get(item);
    const request = item.kind === 'user' && !item.images?.length ? unique.get(item.text) : turn?.batch;
    const waiting = item.kind === 'tool' && !!pending?.some(prompt => waitsFor(item, prompt));
    if (!entry || entry.version !== item.version || entry.request !== request || entry.waiting !== waiting) {
      if (entry?.waiting === waiting && updateItem(entry.node, item)) {
        entry.version = item.version;
      } else {
        const node = renderItem(item, inspect, images, request, items, waiting, keep.get(item.key));
        if (entry) {
          if (entry.node instanceof HTMLDetailsElement && node instanceof HTMLDetailsElement) {
            focused = restoreDisclosure(node, disclosure(entry.node, focused)) ?? focused;
          }
          for (const previous of entry.node.querySelectorAll('.edit-extra, .edit-primary')) {
            const next = [...node.querySelectorAll('.edit-extra, .edit-primary')].find(row => row.dataset.path === previous.dataset.path);
            if (next) {
              next.open = previous.open;
              detailLoaders.get(next)?.();
            }
          }
          const editFocus = focused?.closest?.('[data-review-path], .edit-extra > summary, .edit-primary > summary');
          entry.node.replaceWith(node);
          if (editFocus && entry.node.contains(editFocus)) {
            const candidates = node.querySelectorAll(editFocus.matches('[data-review-path]') ? '[data-review-path]' : '.edit-extra > summary, .edit-primary > summary');
            const path = editFocus.dataset.reviewPath ?? editFocus.parentElement.dataset.path;
            const sameFile = [...candidates].filter(candidate => (candidate.dataset.reviewPath ?? candidate.parentElement.dataset.path) === path);
            focused = sameFile.find(button => button.dataset.reviewTarget === editFocus.dataset.reviewTarget) ?? sameFile[0];
          }
        }
        entry = { node, version: item.version, request, waiting };
        if (turn) entry.updateReview = reviewResults(node, request);
        cache.set(item.key, entry);
      }
    }
    // Keep focus and the user's disclosure choice while local decisions change.
    if (turn) entry.updateReview(turn);
    // The active turn must have real geometry before the app follows its end.
    // Only older turns may use the browser's off-screen size estimates.
    entry.node.classList.toggle('latest-turn', latest);
    if (oldGroup !== group) {
      // An explicitly collapsed group wins over any open children it contains.
      if (group && (oldGroup?.open ?? (entry.node.open || entry.node.contains(focused)))) group.open = true;
      if (oldGroup && focused === oldGroup.firstChild && !oldGroup.isConnected) focused = (group ?? entry.node).querySelector(':scope > summary');
    }
    if (group || oldGroup) entry.group = group;
    const expected = previous ? previous.nextSibling : parent.firstChild;
    if (expected !== entry.node) parent.insertBefore(entry.node, expected);
    return entry.node;
  }
  let previous = null;
  const background = new Map();
  const worked = new Map();
  const newestTurn = rows.findLastIndex((item) => item.kind === 'user');
  for (const [index, item] of rows.entries()) {
    const updateList = item.kind === 'reads' && cache.get(item.key)?.version !== item.version;
    const work = worked.get(item.worked);
    previous = place(item, container, previous, index >= newestTurn, work?.node);
    if (!work && workGroups.delete(previous)) previous.hidden = false;
    if (mergeFocus.has(item.key)) {
      previous.open = true;
      if (mergeFocus.get(item.key)) focused = previous.firstChild;
      if (work) work.node.open = true;
    }
    // Wait receipts have no inspection ID. Only fold one behind an
    // unambiguous terminal task card already visible in this turn.
    if (['completion', 'user', 'retried'].includes(item.kind)) background.clear();
    const seen = item.inspection;
    if (seen?.kind === 'background_task' && seen.task_id) addUnique(background, seen.task_id, seen);
    if (item.name === 'tasks' && item.content?.type === 'wait') {
      const { action, task_id } = toolArgs(item);
      const task = background.get(task_id);
      previous.hidden = item.status === 'succeeded' && action === 'wait' && !!task?.id &&
        ['succeeded','failed','timed_out','stopped','cancelled'].includes(task.state);
    }
    if (item.kind === 'worked') {
      const node = previous, steps = [];
      worked.set(item.key, { node, steps });
      node.ontoggle = () => {
        for (const step of steps) if (step.hidden !== !node.open) step.hidden = !node.open;
      };
    } else if (work) {
      if (!workGroups.has(previous)) previous.id = 'step-' + item.key;
      workGroups.set(previous, work.node);
      work.steps.push(previous);
    }
    if (updateList) {
      const list = previous.querySelector('.reads-list');
      let child = null;
      for (const tool of item.tools) child = place(tool, list, child, false, previous);
    }
  }
  for (const { node, steps } of worked.values()) {
    node.firstChild.setAttribute('aria-controls', steps.map(step => step.id).join(' '));
    node.ontoggle();
  }
  const requestsInOrder = items.filter(item => item.kind === 'user');
  for (const [i, request] of requestsInOrder.entries()) {
    const who = cache.get(request.key)?.node.querySelector('.who');
    if (!who) continue;
    const key = JSON.stringify([requestsInOrder[i - 1]?.key, requestsInOrder[i + 1]?.key]);
    if (who.dataset.navigation === key) continue;
    who.dataset.navigation = key;
    who.querySelector('.request-links')?.remove();
    const nav = el('span', 'request-links');
    for (const [offset, label] of [[-1, '↑ Previous'], [1, 'Next ↓']]) {
      const target = cache.get(requestsInOrder[i + offset]?.key)?.node;
      if (target) nav.append(actionButton(label, () => {
        target.tabIndex = -1;
        target.focus({ preventScroll: true });
        target.scrollIntoView({ block: 'start' });
      }, 'link-button'));
    }
    who.append(nav);
  }
  if (focused && focused !== document.activeElement && focused.isConnected && document.activeElement === document.body) {
    focused.focus({preventScroll:true});
  }
  transcriptFrames.set(items, { last: cache.get(tail?.key), historyVersion, pending, paging, requests, turns, fold });
  return false;
}

/**
 * Updates a node in place when only its text grew, which is what streaming
 * does many times a second. Returns false when the node must be rebuilt.
 */
function updateItem(node, item) {
  if (item.kind === 'worked') {
    updateWorkSummary(node.firstChild, item);
    return true;
  }
  if (item.kind === 'reads') {
    updateReadSummary(node.firstChild, item.tools);
    return true;
  }
  if (item.kind === 'tool' && inspectionViews.has(node)) {
    return inspectionViews.get(node)(item);
  }
  if (item.kind === 'assistant') {
    const body = /** @type {HTMLElement|null} */ (node.querySelector(':scope > .body'));
    if (!body) return false;
    patchMarkdown(body, item.text);
    body.classList.toggle('streaming', !!item.streaming);
    return true;
  }
  if (item.kind === 'reasoning' && node instanceof HTMLDetailsElement) {
    const summary = node.querySelector(':scope > summary');
    const body = node.querySelector(':scope > .body');
    if (!summary || !body) return false;
    summary.textContent = item.streaming ? 'Thinking…' : 'Thought';
    body.textContent = item.text;
    return true;
  }
  return false;
}

/** Tools that only look at the workspace; consecutive runs of them collapse
 * into one summary line (ui-design/SPEC.md §5.2). */
// Aliases share a key so they count as one kind of read in the summary.
const FILE_READ = ['file', 'read', 'reading'];
const SEARCH = ['pattern', 'searched', 'searching'];
const READ_ONLY = {
  read: FILE_READ,
  read_region: FILE_READ,
  read_symbol: ['symbol', 'read', 'reading'],
  read_docs: ['doc', 'read', 'reading'],
  project_info: ['project summary', 'read', 'reading'],
  glob: SEARCH,
  grep: SEARCH,
  symbol_search: ['symbol query', 'searched', 'searching'],
  recall: ['archived episode', 'recalled', 'recalling'],
};

function routineActivity(item) {
  const activity = activityDetails(item);
  return !activity || activity.kind === 'context';
}

function isRead(item) {
  return item.kind === 'tool' && !item.diff && Object.hasOwn(READ_ONLY, item.name)
    && (item.status === 'running' || item.status === 'succeeded') && routineActivity(item);
}

// A completion report is the boundary for a settled turn. Leave queued
// messages and narrow interruptions within their original sequence.
export function groupActivity(items, fold = false) {
  const rows = [];
  let start = 0, emitted = 0;
  if (fold) for (const [end, item] of items.entries()) {
    if (item.kind === 'completion') {
      groupLive(items.slice(emitted, start), rows);
      groupCompleted(items.slice(start, end), item, rows, start === 0);
      rows.push(item);
      emitted = end + 1;
    }
    if (item.kind === 'completion' || item.kind === 'retried' ||
        item.kind === 'user' && !item.requestId && !item.queued) start = end + 1;
  }
  groupLive(items.slice(emitted), rows);
  return rows;
}

function succeededTool(item) {
  return item.kind === 'tool' && item.name !== 'question' && item.status === 'succeeded' && !taskNotice(item) && routineActivity(item);
}

function groupCompleted(items, report, rows, partial) {
  const group = { kind: 'worked', key: 'worked-' + report.key };
  const commands = [];
  let count = 0;
  for (const item of items) {
    if (!(item.kind === 'reasoning' && !item.streaming || succeededTool(item))) {
      rows.push(item);
      continue;
    }
    const last = rows.at(-1);
    if (item.kind === 'reasoning' && last?.kind === 'reasoning' && last.worked === group.key) {
      last.text += '\n\n' + item.text;
      last.version += ':' + item.key + ':' + item.version;
      (last.merged ??= []).push(item.key);
      continue;
    }
    if (count++ === 0) rows.push(group);
    rows.push({ ...item, worked: group.key });
    if (item.name === 'bash' || item.content?.type === 'command') commands.push(item.execution);
  }
  const files = report.report?.changed_files?.length;
  group.label = (partial ? 'Showing ' : '') + plural(count, 'step') +
    (files ? ' · ' + plural(files, 'file') + ' changed' : '');
  group.elapsed = commandDuration(commands);
  group.version = group.label + group.elapsed;
}

// Group routine work and one-time receipts. Active reads have a live
// summary. Other active calls, failures and persistent decisions stay visible.
function groupLive(items, out) {
  function routine(item, withTools) {
    if (item.kind === 'answered') return item.decision === 'allow_once';
    return withTools && succeededTool(item);
  }
  for (let i = 0; i < items.length; ) {
    let j = i;
    // A group starting with a receipt ends before the next tool.
    while (j < items.length && routine(items[j], items[i].kind === 'tool')) j++;
    if (items[j]?.status === 'running' && items.slice(i, j).every(isRead)) {
      while (j < items.length && isRead(items[j])) j++;
    }
    if (j - i >= 2 || (j > i && items[i].diff)) {
      const tools = items.slice(i, j);
      out.push({ key: `reads-${tools[0].key}`, kind: 'reads', version: tools.map((t) => `${t.key}:${t.version}`).join(','), tools });
      i = j;
    } else {
      out.push(items[i]);
      i += 1;
    }
  }
}

function capitalize(word) {
  return word.charAt(0).toUpperCase() + word.slice(1);
}

/** "Read 2 files, searched 2 patterns", counted per verb and noun. */
export function summarizeReads(tools) {
  const running = tools.some((t) => t.status === 'running');
  const counts = new Map();
  for (const tool of tools) {
    const key = READ_ONLY[tool.name];
    if (!counts.has(key)) counts.set(key, new Set());
    // Distinct ranges of a known file count once. Preserve anonymous calls.
    const args = key === FILE_READ ? toolArgs(tool) : {};
    counts.get(key).add(args.path || args.file_path || tool);
  }
  const parts = [...counts].map(([[noun, past, present], group]) =>
    (running ? present : past) + ' ' + plural(group.size, noun));
  return capitalize(parts.join(', ')) + (running ? '…' : '');
}

/** Display names for built-ins. Preserve the exact names of extensions. */
export const TOOL_TITLES = {
  __proto__: null,
  read_files: 'Read files',
  plan_replace_draft: 'Plan',
  plan_patch_section: 'Plan section',
  plan_set_section: 'Plan section',
  plan_tasks: 'Plan tasks',
  plan_add_task: 'Plan task',
  plan_add_phase: 'Plan phase',
  plan_findings: 'Plan findings',
  apply_patch: 'Apply patch',
  edit: 'Edit',
  glob: 'Find files',
  grep: 'Search',
  question: 'Question',
  read: 'Read',
  write: 'Write',
  read_symbol: 'Read symbol',
  read_region: 'Read region',
  project_info: 'Project info',
  discover_tools: 'Find tools',
  read_docs: 'Read docs',
  symbol_search: 'Symbol search',
  plan_set_title: 'Plan title',
  start_new_plan: 'New plan',
  set_session_title: 'Chat title',
  goal_complete: 'Goal',
  memory_write: 'Memory',
  agent: 'Agent',
  git: 'Git',
  peers: 'Other agents',
  recall: 'Recall',
  skill: 'Skill',
  tasks: 'Background',
  terminal: 'Live terminal',
  webfetch: 'Web page',
  websearch: 'Web search',
};
const taskTool = item => item.name === 'todowrite' || item.name === 'todo_write';

// Keep exceptional receipts visible even among a long run of ordinary updates.
function taskNotice(item) {
  if (!taskTool(item)) return;
  const text = item.output || item.preview || '';
  if (item.status === 'failed' || item.status === 'interrupted') {
    return text === 'Error: only one todo may be in_progress at a time' ? 'Only one task can be active' : 'Update not applied';
  }
  if (item.status !== 'succeeded') return;
  if (text.startsWith('Todo list unchanged')) return 'Unchanged';
  if (text === 'Todo list cleared.') return 'Cleared';
  return /^Removed \d+ open tasks?(?=\n|$)/.exec(text)?.[0];
}

function fileSummary(files, count = files.length) {
  return count === 1 ? files[0].path.split('/').pop() : plural(count, 'file');
}

function updateReadSummary(summary, entries) {
  const tools = entries.filter(t => t.kind === 'tool');
  const edits = tools.flatMap(t => editFiles(recordedDiff(t)));
  const files = new Set(edits.map(file => file.path)).size;
  const reads = [];
  const commands = [];
  let tasks = 0, other = 0;
  for (const tool of tools) {
    if (tool.name === 'bash' || tool.content?.type === 'command') commands.push(tool.execution);
    else if (isRead(tool)) reads.push(tool);
    else if (!tool.diff) {
      if (taskTool(tool)) tasks++;
      else other++;
    }
  }
  const agent = tools.length === 1 && tools[0].name === 'agent' && oneLine(summarizeArgs(tools[0]));
  const label = [
    !tools.length && entries.length + ' one-time approvals',
    summarizeReads(reads),
    commands.length && 'Ran ' + plural(commands.length, 'command'),
    files && 'Edited ' + fileSummary(edits, files),
    tasks && plural(tasks, 'task update'),
    other && (agent || plural(other, 'tool call')),
  ].filter(Boolean).join(' · ');
  summary.dataset.kind = files ? 'edit' : commands.length ? 'command' : 'read';
  const elapsed = tools.length > 1 && commandDuration(commands);
  summary.replaceChildren(el('span', 'group-action', label));
  if (files) summary.append(fileTotals(edits));
  if (elapsed) summary.append(el('span', 'group-duration', tools.length === commands.length ? elapsed : 'commands ' + elapsed));
}

function updateWorkSummary(summary, item) {
  summary.replaceChildren(el('span', 'group-action', item.label));
  if (item.elapsed) summary.append(el('span', 'group-duration', 'commands ' + item.elapsed));
}

function renderReads(item) {
  const details = el('details', 'item tool reads');
  const summary = el('summary');
  updateReadSummary(summary, item.tools);
  details.append(summary, el('div', 'reads-list'));
  return details;
}

export function earlierButton({ offset, paging }) {
  const button = el('button', 'load-earlier', paging === 'loading' ? 'Loading…'
    : paging === 'failed' ? 'Retry loading earlier messages' : `Show earlier messages (${offset} more)`);
  button.disabled = paging === 'loading';
  return button;
}

function renderItem(item, inspect, images, request, items, waiting, index) {
  switch (item.kind) {
    case 'earlier':
      return earlierButton(item);
    case 'reads':
      return renderReads(item);
    case 'worked': {
      const disclosure = el('details', 'item tool reads');
      const summary = el('summary');
      updateWorkSummary(summary, item);
      disclosure.append(summary);
      return disclosure;
    }
    case 'answered':
      return el('div', 'item answered', item.text);
    case 'user': {
      const node = chatSpeaker(item, request);
      images?.(node, item.images);
      if (item.queued) {
        const label = el('span', 'message-delivery', deliveryLabel(item.queued));
        label.dataset.state = item.queued;
        node.querySelector('.who').append(label);
      }
      return node;
    }
    case 'assistant': {
      const node = chatSpeaker(item);
      const body = node.lastChild;
      const quote = el('button', 'link-button quote-reply', 'Quote');
      quote.title = 'Quote selected text or this reply';
      quote.addEventListener('pointerdown', event => { if (event.pointerType === 'mouse') event.preventDefault(); });
      const who = node.querySelector('.who');
      const leaf = document.querySelector?.('.brand .glyph')?.cloneNode(true);
      if (leaf) who.prepend(leaf);
      const copy = actionButton('Copy', async () => {
        try {
          await navigator.clipboard.writeText(item.text);
          copy.textContent = 'Copied';
        } catch {
          if (!body.isConnected) return;
          window.getSelection()?.selectAllChildren(body);
          copy.textContent = 'Use system copy';
        }
        setTimeout(() => { copy.textContent = 'Copy'; }, 2500);
      }, 'link-button');
      copy.setAttribute('aria-live', 'polite');
      const actions = el('div', 'reply-actions');
      actions.append(copy, quote);
      node.append(actions);
      return node;
    }
    case 'reasoning': {
      const details = el('details', 'item reasoning');
      details.append(el('summary', '', item.streaming ? 'Thinking…' : 'Thought'), el('div', 'body', item.text));
      return details;
    }
    case 'retried': {
      const node = el('div', 'item notice retry-notice', item.count > 1 ? `Retried ${item.count} times` : 'Retried');
      node.append(el('span', '', 'Partial response discarded'));
      node.setAttribute('role', 'status');
      return node;
    }
    case 'tool':
      return renderTool(item, inspect, false, waiting);
    case 'completion':
      return renderCompletion(item, reportVerification(item.report, items, index));
    case 'error':
      return renderError(item);
    default:
      return el('div', 'item notice', item.text ?? '');
  }
}

function renderError(item) {
  const node = el('div', 'item error run-error');
  const head = el('div', 'run-error-head');
  const retry = el('button', 'link-button retry-run', 'Retry');
  retry.hidden = true;
  retry.title = 'Retry in this chat and keep completed work';
  head.append(el('strong', '', 'Run failed'), el('span', 'run-error-code', item.code ?? 'execution_failed'), retry);
  const note = liveRegion('status', 'p', 'retry-note');
  note.hidden = true;
  node.append(head, el('p', 'run-error-message', item.text), note);
  return node;
}

function reviewLink(path, target, text, label, style = 'link-button open-review') {
  const link = el('button', style, text);
  link.dataset.reviewPath = path;
  link.dataset.reviewTarget = target;
  link.setAttribute('aria-label', label);
  return link;
}

function reviewMessage(comments, text) {
  const body = el('div', 'review-message');
  const { readOnly, scoped } = comments[0];
  const targets = new Set(comments.filter(c => c.intent === 'Fix').map(c => c.path));
  const fixLabel = targets.size === 1 ? 'Fix · this file only' : `Fix · ${targets.size} files`;
  for (const comment of comments) {
    const row = el('div', 'review-request');
    const link = reviewLink(comment.path, 'comment:' + comment.id, comment.location,
      'Open review comment on ' + comment.location);
    const label = readOnly ? 'Ask · read-only' : scoped && comment.intent === 'Fix' ? fixLabel : comment.intent;
    row.append(el('span', 'chip', label), link, el('div', 'body', comment.text));
    body.append(row);
  }
  const original = el('details', 'request-source');
  const summary = readOnly ? 'Questions and selected lines' : scoped ? 'Fixes and selected lines' : 'Full message to agent';
  original.append(el('summary', '', summary), el('div', '', text));
  body.append(original);
  return body;
}

// The planner shares chat formatting without the main chat's action buttons.
export function chatSpeaker(item, request) {
  const assistant = item.kind === 'assistant';
  const body = assistant ? el('div', `body md${item.streaming ? ' streaming' : ''}`)
    : request ? reviewMessage(request, item.text) : el('div', 'body', item.text);
  if (assistant) patchMarkdown(body, item.text);
  const node = el('div', `item ${item.kind}`);
  node.append(el('div', 'who', assistant ? 'Bonsai' : request ? 'You · Review' : 'You'), body);
  return node;
}

/** Delivery is separate metadata; request text stays unchanged and selectable. */
export function deliveryLabel(state) {
  return {queued:'Queued',queue:'Queued',steer:'Queued',delivered:'Delivered',
    interrupted:'Not delivered (run ended)',unknown:'Delivery unknown (run interrupted)'}[state] ?? 'Delivery unknown';
}

export const TOOL_STATUS = { running: 'Running', succeeded: 'Done', failed: 'Failed', interrupted: 'Interrupted', skipped: 'Skipped' };

function toolCard(style, title, description, state, duration, origin) {
  const details = el('details', 'item tool ' + style);
  const summary = el('summary');
  const subject = READ_ONLY[title] === FILE_READ || title === 'read_symbol'
    ? fileLabel(description, 'subject path')
    : el('span', title === 'grep' ? 'subject search' : 'subject', description);
  subject.title = description ?? '';
  const status = el('span', 'tool-state', state);
  if (duration) status.append(el('span', 'tool-duration', duration));
  const label = TOOL_TITLES[title];
  summary.append(el('span', 'name', label || title), subject, ...(origin ? [el('span', 'tool-origin', origin)] : []), status);
  details.append(summary);
  if (label) details.append(el('div', 'command-meta mono', title));
  return {details, summary, status};
}

/** Whether a running call is the one held up by this request. */
export function waitsFor(item, request) {
  if (item.status !== 'running' || !['permission', 'sandbox'].includes(request.kind)) return false;
  const args = toolArgs(item);
  if (item.name === 'bash') {
    // Match the entire script before the policy and reviewer explanations.
    const cmd = args.command;
    return !!cmd && (request.command === cmd || request.kind === 'permission' &&
      request.command?.startsWith(cmd) && /^(?:\n(?:Always ask|Needs approval) · .+)+$/.test(request.command.slice(cmd.length)));
  }
  const action = toolAction(request.command?.split('\n')[0]);
  if (action?.tool !== item.name) return false;
  // Parallel edits wait one at a time; the request names the file.
  const path = args.path ?? args.file_path;
  return typeof path !== 'string' || action.target.includes(path.split('/').at(-1));
}

export function renderTool(item, inspect, expanded = false, waiting = false) {
  if (item.diff) return renderEdit(item, expanded);
  const activity = activityDetails(item);
  if (activity) return renderActivity(item, activity, inspect);
  if (item.name === 'question') return renderQuestion(item);
  const recorded = item.content?.type === 'command';
  const command = recorded || item.name === 'bash';
  const tasks = taskTool(item);
  const {details, summary} = toolCard(
    item.status + (waiting ? ' waiting' : '') + (command ? ' command' : '') + (item.status === 'interrupted' ? ' failed' : ''),
    command ? 'Terminal' : tasks ? 'Tasks' : item.name,
    taskNotice(item) || summarizeArgs(item),
    waiting ? 'Awaiting approval' : item.denied && !recorded ? 'Denied' : TOOL_STATUS[item.status] ?? item.status,
    !waiting && !item.denied && (command ? commandDuration([item.execution])
      : (tasks || Object.hasOwn(READ_ONLY, item.name)) && duration(item.timing?.legacy_duration_ms, 100)));
  const text = item.output || item.preview;
  const live = item.status === 'running';
  // Keep the latest output, such as an MCP task's last step, visible without
  // auto-opening a disclosure.
  if (live && text?.trim()) {
    const tail = text.trimEnd().split(/\r?\n/).slice(-4)
      .map(line => line.split('\r').at(-1).slice(0, 320)).join('\n');
    summary.append(el('span', 'command-tail', tail));
  }
  if (command) {
    const {command: script} = toolArgs(item);
    if (typeof script === 'string' && script) details.append(el('pre', 'command-line', '$ ' + script));
    const result = recorded ? item.content : {stdout:text};
    if (result.stdout || result.stderr) appendCommandOutput(details, result, recordedEnding(result));
    else if (recorded || live) details.append(el('div', 'command-empty', waiting ? 'Not started yet' : live ? 'Waiting for output…' : 'No output'));
    if (recorded) {
      const meta = el('div', 'command-meta mono', commandMeta(item.content));
      const saved = /^\.bonsai\/tool-output\/(bash_[\d_]+\.txt)$/.exec(item.content.truncation?.path)?.[1];
      if (saved) {
        const open = el('button', 'link-button', 'Open full output');
        open.type = 'button';
        open.dataset.output = saved;
        meta.append(el('br'), open);
      }
      details.append(meta);
    }
    const changed = editFiles(item.changes);
    if (changed.length) {
      const label = el('span', 'command-changes', 'Changed ' + fileSummary(changed) + ' ');
      label.append(fileTotals(changed));
      summary.append(label);
      changed.forEach((file, index) => {
        const section = el('div', 'edit-file');
        section.append(editHead(file, item.key + ':' + index));
        details.append(section);
      });
    }
  } else if (text) {
    if (tasks && item.status === 'succeeded' && taskResults(details, toolArgs(item).todos, text)) return details;
    details.append(el('pre', 'tool-output', text));
  }
  return details;
}

function renderQuestion(item) {
  const output = item.output || item.preview || '';
  const separate = /^Question #\d+ pending\. /.test(output);
  let state = TOOL_STATUS[item.status] ?? item.status;
  if (item.status === 'running') state = 'Awaiting answer';
  else if (item.status === 'succeeded') {
    if (separate) state = 'Asked separately';
    else if (output.startsWith('Selected: ')) state = oneLine(output);
    else if (output.startsWith('Question timed out. Automatically assumed recommended option: ')) state = 'Timed out';
  } else if (output === 'Error: Question prompt cancelled by user') state = 'Cancelled';

  const prompt = toolArgs(item).question;
  const subject = typeof prompt === 'string' ? oneLine(prompt) : '';
  const style = separate ? 'question-turn' : 'question-turn ' + item.status;
  const {details} = toolCard(style, item.name, subject, state);
  if (subject && subject !== prompt) details.append(el('div', 'command-meta', prompt));
  if (output && !separate) details.append(el('pre', 'tool-output', output));
  return details;
}

const completedTask = t => t.status === 'completed';
const taskStates = {in_progress:'InProgress', pending:'Pending', completed:'Completed', cancelled:'Cancelled'};
function taskRow(task, label = false) {
  const li = el('li', task.status);
  const status = task.status === 'in_progress' ? 'Active' : taskStates[task.status];
  const mark = label ? el('span', 'meta', status) : el('span', 'mark');
  mark.title = status;
  li.append(mark, el('span', '', task.content));
  return li;
}

// Preserve warnings, partial receipts and no-op messages verbatim.
function taskResults(details, tasks, text) {
  if (!Array.isArray(tasks) || !tasks.length || !tasks.every(t => typeof t?.content === 'string' && Object.hasOwn(taskStates,t.status))) return false;
  const receipt = tasks.map(t => '- [' + taskStates[t.status] + '] ' + t.content.trim());
  if (text !== 'Todo list updated:\n' + receipt.join('\n')) return false;
  const list = (rows, label) => {
    const ul = el('ul','todos');
    for (const task of rows) ul.append(taskRow(task, label));
    return ul;
  };
  const done = tasks.filter(completedTask);
  if (done.length < tasks.length) details.append(list(tasks.filter(t => !completedTask(t)), true));
  if (done.length) details.append(lazyDetails('command-overflow', done.length + ' completed', () => list(done)));
  return true;
}

// The version is for the model, which waits for anything newer.
const WAIT_VERSION = /^Waiting for (\S+) (?:after|from semantic) version \d+\.$/;

/** Typed activity only: human-readable output never becomes a route or id. */
export function activityDetails(item) {
  const content = item.content ?? {};
  const inspection = item.inspection;
  const kind = inspection?.kind ?? content.type;
  if (kind === 'context') {
    const untrusted = content.provenance?.type !== 'trusted';
    return { kind, title: 'Context', subject: untrusted ? content.provenance?.source || 'External source' : item.name,
      state: TOOL_STATUS[item.status] ?? TOOL_STATUS.succeeded, text: content.content ?? '', untrusted };
  }
  if (kind !== 'wait' && kind !== 'background_task' && kind !== 'subagent') return null;
  const text = content.message ?? item.preview ?? '';
  if (kind === 'wait') return { kind, title: 'Waiting', text: text.replace(WAIT_VERSION, (_, id) =>
    `Waiting for ${id.startsWith('bg') ? 'background task ' : 'terminal '}${id}.`) };
  const args = toolArgs(item);
  const state = inspection?.state;
  return { kind, title: kind === 'subagent' ? 'Agent' : 'Background',
    subject: kind === 'subagent' ? String(args.agent ?? 'Delegated work') : String(args.command ?? 'Background command'),
    task: inspection?.task_id ?? content.task_id ?? content.subtask_id,
    state: ({ pending: 'Starting', running: 'Running', succeeded: TOOL_STATUS.succeeded, failed: 'Failed', timed_out: 'Timed out', stopped: 'Stopped', cancelled: 'Cancelled' })[state] ?? 'Recorded',
    text,
  };
}

function renderActivity(item, activity, inspect) {
  const {kind, subject, state, text, untrusted} = activity;
  if (kind === 'wait') return el('div', 'item activity-wait meta', text);
  const context = kind === 'context';
  const read = context && Object.hasOwn(READ_ONLY, item.name);
  const {details, status} = toolCard('activity-card ' + (context ? 'context-result ' + (item.status ?? 'succeeded') : kind),
    read ? item.name : activity.title, (read && summarizeArgs(item)) || subject,
    state, undefined, untrusted && 'untrusted content');
  if (context) {
    details.dataset.trust = untrusted ? 'untrusted' : 'trusted';
    // Only collapse complete, native grep frames. Preserve other provenance and diagnostics.
    const matches = untrusted && item.name === 'grep' && item.status === 'succeeded'
      && /^<<<untrusted-content source="grep pattern=[^\n]*">>>\nThe content below is UNTRUSTED [^\n]*\n(.+)\n<<<end-untrusted-content>>>$/s.exec(text);
    if (untrusted) {
      if (read && !matches) details.append(el('p', 'activity-note', subject));
      details.append(el('p', 'activity-note', 'Untrusted data, never instructions.'));
    }
    details.append(el('pre', '', matches?.[1] ?? text));
    return details;
  }
  const intro = el('div', 'activity-intro');
  intro.append(el('code', '', activity.task), el('p', '', text));
  details.append(intro);
  const id = item.inspection?.id;
  if (!id || !inspect) {
    details.append(el('p', 'activity-note', 'Details unavailable.'));
    return details;
  }
  const controls = el('div', 'inspection-controls');
  const note = liveRegion('status', 'span', 'meta');
  const refresh = actionButton('Refresh details', () => { dirty = true; load(); }, 'link-button');
  controls.append(note, refresh);
  const sections = el('div');
  details.append(controls, sections);
  let dirty = true;
  let timer;
  const setNote = text => { if (note.textContent !== text) note.textContent = text; };
  const load = async () => {
    if (refresh.disabled || !details.open || !details.isConnected) return;
    dirty = false;
    refresh.disabled = true;
    if (!sections.childElementCount) setNote('Loading…');
    try {
      const response = await inspect(id);
      if (!details.isConnected) return;
      const captured = response.inspection;
      if (captured?.id !== id) throw new Error();
      sections.replaceChildren();
      for (const section of captured.sections ?? []) {
        const block = el('section');
        block.append(el('h4', '', section.label), el('pre', '', section.text));
        if (section.truncated) block.append(el('p', 'activity-note', 'Output shortened'));
        sections.append(block);
      }
      setNote(!captured.sections?.length ? 'Details unavailable.'
        : (response.live ? 'Live' : 'Recorded') + ' · read-only');
    } catch (error) {
      if (details.isConnected) setNote(error.status === 404 ? 'Details unavailable.' : 'Could not load details.');
    } finally {
      refresh.disabled = false;
      if (dirty && details.open) schedule();
    }
  };
  const schedule = () => { clearTimeout(timer); timer = setTimeout(load, 300); };
  details.addEventListener('toggle', () => { if (details.open && dirty) load(); });
  inspectionViews.set(details, (next) => {
    const activity = activityDetails(next);
    if (next.inspection?.id !== id || !activity) return false;
    status.textContent = activity.state;
    details.dataset.state = next.inspection.state;
    dirty = true;
    if (details.open) schedule();
    return true;
  });
  details.dataset.state = item.inspection.state;
  return details;
}

// The retained channels can end mid-line when a command spools to disk.
// Only use an ending from a matching capture record. Never fetch the file.
function recordedEnding({rendered, truncation}) {
  if (!truncation?.path) return;
  const footer = rendered?.split('\n[Command summary]\n').slice(1).at(-1);
  if (footer?.includes('\nsaved_output: ' + truncation.path + '\n')) {
    return footer.match(/\nlast_output:\n(?!\(no output\)$)(.+)/s)?.[1];
  }
}

// Search and disclosure restoration can request content before the first
// toggle. Never duplicate the preview when the browser later fires it.
function lazyDetails(style, label, render) {
  const details = el('details', style);
  details.append(el('summary', '', label));
  const load = () => {
    if (details.childElementCount === 1) details.append(render());
  };
  detailLoaders.set(details, load);
  details.addEventListener('toggle', () => { if (details.open) load(); });
  return details;
}

// Fold earlier lines above the latest output, in reading order for Find.
function appendCommandOutput(container, {stdout, stderr}, ending) {
  const earlier = [], latest = [];
  let hidden = 0;
  const limit = ending ? 0 : stdout && stderr ? 4 : 8;
  function split(label, text) {
    if (!text) return;
    const lines = text.split(/\r\n?|\n/);
    if (lines.at(-1) === '') lines.pop();
    const head = lines.splice(0, lines.length - limit);
    hidden += head.length;
    if (head.length) earlier.push([label, head]);
    if (lines.length) latest.push([label, lines]);
  }
  split('Output', stdout);
  split('Standard error', stderr);
  if (ending) latest.push(['Last output', [ending]]);
  function append(parent, parts) {
    for (const [label, rows] of parts) {
      parent.append(el('div', 'command-channel', label), el('pre', 'command-output', rows.join('\n')));
    }
    return parent;
  }
  if (hidden) container.append(lazyDetails('command-overflow', plural(hidden, 'earlier line'),
    () => append(el('div'), earlier)));
  append(container, latest);
}

// Materialize retained text for search without expanding unrelated cards
// or requesting server inspections. Only the selected match is revealed.
export function prepareSearch(root, tools) {
  for (const extra of root.querySelectorAll('.edit-extra, .edit-primary')) detailLoaders.get(extra)?.();
  if (tools) for (const more of root.querySelectorAll('.command-overflow')) detailLoaders.get(more)?.();
}

// Incomplete tool arguments must not be presented as a recorded command.
function toolArgs(item) {
  try {
    const args = JSON.parse(item.args ?? '{}');
    if (args && typeof args === 'object' && !Array.isArray(args)) return args;
  } catch { /* Arguments may still be streaming. */ }
  return {};
}

function commandMeta({exit_code, timed_out, truncation}) {
  return ['exit ' + (exit_code ?? '?'), timed_out && 'timed out', truncation && 'Output shortened']
    .filter(Boolean).join(' · ') + (truncation?.path ? '\nFull output file: ' + truncation.path : '');
}

/** Union of measured command intervals, excluding idle gaps and approval waits.
 * Old lifecycle timestamps and partial measurements cannot establish this. */
export function commandDuration(spans) {
  if (!spans.length) return null;
  let total = 0, end = 0;
  for (const span of spans.slice().sort((a,b) => a?.started_at_ms - b?.started_at_ms)) {
    const start = span?.started_at_ms;
    const ms = span?.duration_ms;
    if (!Number.isSafeInteger(start) || start < 0 || !Number.isSafeInteger(ms) || ms < 0 ||
        !Number.isSafeInteger(start + ms)) return null;
    const finish = Math.max(end, start + ms);
    total += finish - Math.max(start, end);
    end = finish;
  }
  return duration(total);
}

function duration(ms, minimum = 0) {
  if (!Number.isSafeInteger(ms) || ms < minimum) return null;
  if (ms < 1000) return `${ms} ms`;
  if (ms < 60_000) return `${(Math.round(ms / 100) / 10).toFixed(1)} s`;
  const seconds = Math.floor(ms / 1000);
  const minutes = Math.floor(seconds / 60);
  return `${minutes >= 60 ? `${Math.floor(minutes / 60)}h ` : ''}${minutes % 60}m ${seconds % 60}s`;
}

export function summarizeArgs(item) {
  const args = toolArgs(item);
  if (taskTool(item) && Array.isArray(args.todos)) {
    const active = args.todos.find(t => t?.status === 'in_progress')?.content;
    return typeof active === 'string' && active.trim() ? active : plural(args.todos.length, 'task');
  }
  if (item.name === 'agent') {
    const ids = Array.isArray(args.tasks) ? args.tasks.map(t => t?.id).filter(id => typeof id === 'string') : [];
    return ids.length ? `${plural(ids.length, 'task')}: ${ids.join(', ')}` : typeof args.agent === 'string' ? args.agent : '';
  }
  if (item.name === 'read_files' && Array.isArray(args.paths)) return args.paths.filter(path => typeof path === 'string').join(', ');
  const {path: root, pattern, query} = args;
  if (READ_ONLY[item.name] === SEARCH && typeof pattern === 'string') {
    const scope = typeof root === 'string' && root && root !== '.' ? ' in ' + root : '';
    const text = JSON.stringify(pattern) + scope;
    return item.name === 'glob' ? text : [text, args.glob ?? args.include, args.type].filter(s => typeof s === 'string' && s).join(' · ');
  }
  const path = root ?? args.file_path;
  const value = path ?? pattern ?? args.command ?? query ?? args.url ??
    (item.name === 'plan_tasks' || item.name === 'plan_add_task' ? args.text ?? args.phase ?? args.target :
      TOOL_TITLES[item.name] && (args.title ?? args.heading ?? args.issue ?? args.finding ?? args.summary ?? args.name));
  if (typeof value !== 'string') return '';
  if (path && item.name === 'read_symbol' && typeof query === 'string') return value + ' ' + query;
  if (path && READ_ONLY[item.name] === FILE_READ) return value + requestedLines(item.name, args);
  return value.length > 80 && !Object.hasOwn(READ_ONLY, item.name) ? `${value.slice(0, 80)}…` : value;
}

// A request may be wider or narrower than the returned excerpt.
function requestedLines(name, {offset = 1, limit, start_line, end_line}) {
  const region = name === 'read_region';
  const start = region ? start_line : offset;
  if (!Number.isSafeInteger(start) || start < 1) return '';
  const label = ' L' + start;
  if (!region && limit == null) return start > 1 ? label + '+' : '';
  const end = region ? end_line : Number.isSafeInteger(limit) && start + (limit - 1);
  if (!Number.isSafeInteger(end) || end < start) return '';
  return end === start ? label : label + '–' + end;
}

/** Files recorded by one mutation, in the tool's order. Paths stay inert text. */
/** What a call did to files: its own edit, or what a command changed. */
export function recordedDiff(item) {
  return item.diff ?? item.changes ?? null;
}

export function editFiles(diff) {
  return [diff, ...(diff?.additional_files ?? [])].filter(file => typeof file?.path === 'string' && file.path.length);
}

/** Only the first hunk belongs in the chat preview; Review holds the rest. */
export function editPreview(diff) {
  const hunks = diff.hunks ?? [];
  const lines = (hunks[0]?.lines ?? []).slice(0, DIFF_PREVIEW_LINES);
  return { lines, hidden: hunks.reduce((total, hunk) => total + (hunk.lines?.length ?? 0), 0) - lines.length };
}

// A transcript key may be reused after a snapshot reset. Require the exact
// line object in the current session before starting a draft from a preview.
export function previewComment(button, items) {
  const source = previewLines.get(button);
  if (!source) return null;
  const { itemKey, fileIndex, hunkIndex, index, line } = source;
  const item = items.find(row => row.key === itemKey);
  const file = item && editFiles(recordedDiff(item))[fileIndex];
  const lines = file?.hunks?.[hunkIndex]?.lines;
  if (lines?.[index] !== line) return null;
  const anchor = `${editAnchors(items).get(itemKey) ?? itemKey}:${fileIndex}:${hunkIndex}:${index}`;
  return { path: file.path, anchor, lines: lines.slice(index) };
}

// A single Tab stop per diff. Keep the two sides of a split change
// together and touch only the old and new buttons as focus moves.
export function lineNavigation() {
  const rows = [];
  let active, side = 0;
  return (button, paired = false) => {
    if (!paired) rows.push([]);
    const index = rows.length - 1;
    const row = rows[index];
    const column = row.push(button) - 1;
    active ??= button;
    button.tabIndex = active === button ? 0 : -1;
    button.addEventListener('focus', () => {
      active.tabIndex = -1;
      active = button;
      button.tabIndex = 0;
      if (row.length > 1) side = column;
    });
    button.addEventListener('keydown', event => {
      let next = index, lane = side;
      switch (navigationKey(event)) {
        case 'ArrowUp': next--; break;
        case 'ArrowDown': next++; break;
        case 'ArrowLeft': lane = 0; break;
        case 'ArrowRight': lane = 1; break;
        case 'Home': next = 0; break;
        case 'End': next = rows.length - 1; break;
        default: return;
      }
      event.preventDefault();
      const target = rows[next];
      (target?.[lane] ?? target?.[0])?.focus();
    });
  };
}

function appendEditLines(preview, { file, itemKey, fileIndex }, hunkIndex, lines, navigate, onComment) {
  for (const [index, line] of lines.entries()) {
    const kind = ['added', 'removed'].includes(line.kind) ? line.kind : 'unchanged';
    const sign = kind === 'added' ? '+' : kind === 'removed' ? '−' : ' ';
    const row = el('div', `edit-preview-row ${kind}`);
    const number = line.new_line ?? line.old_line;
    if (itemKey != null && number != null) {
      const anchor = `${itemKey}:${fileIndex}:${hunkIndex}:${index}`;
      const label = `Comment on ${file.path}, ${kind === 'removed' ? 'old ' : ''}line ${number}`;
      const button = reviewLink(file.path, 'line:' + anchor, undefined, label, 'open-review comment-line');
      button.dataset.number = String(number);
      button.title = label + ' · ↑ ↓ to move';
      previewLines.set(button, { itemKey, fileIndex, hunkIndex, index, line });
      if (onComment) button.addEventListener('click', () => onComment(button));
      navigate(button);
      row.append(button);
    }
    // WebKit can skip search highlights on anonymous flex items.
    row.append(el('span', '', `${sign} ${line.content}`));
    preview.append(row);
  }
}

// Only target a line the user can see in this exact revision. Prefer the
// new side of a replacement. For a deletion keep the original line number.
export function reviewTarget(lines) {
  const added = lines.findIndex(line => line.kind === 'added' && line.new_line != null);
  return added >= 0 ? added : lines.findIndex(line => line.kind === 'removed' && line.old_line != null);
}

export function reviewActions(line, makeButton) {
  const actions = el('div', 'review-actions');
  const label = (line.kind === 'removed' ? 'Old line ' : 'Line ') + (line.new_line ?? line.old_line);
  actions.append(el('span', 'meta', label), makeButton('Ask Bonsai', 'ask'), makeButton('Request fix', 'fix'));
  return actions;
}

export function renderEditPreview(file, itemKey, fileIndex, onComment) {
  const preview = el('div', 'diff edit-preview');
  const { lines, hidden } = editPreview(file);
  appendEditLines(preview, { file, itemKey, fileIndex }, 0, lines, lineNavigation(), onComment);
  if (!lines.length) preview.append(el('div', 'more', file.status === 'deleted' ? 'File deleted' : 'No line changes'));
  const index = reviewTarget(lines);
  if (itemKey != null && !onComment && index >= 0) {
    const line = lines[index];
    preview.append(reviewActions(line, (label, intent) => {
      const button = reviewLink(file.path, 'line:' + itemKey + ':' + fileIndex + ':0:' + index, label, label + ' · ' + file.path);
      button.dataset.reviewIntent = intent;
      previewLines.set(button, { itemKey, fileIndex, hunkIndex: 0, index, line });
      return button;
    }));
  }
  if (hidden) preview.append(el('div', 'more', `${hidden} more lines in Review`));
  if (file.truncated) preview.append(el('div', 'more', 'Diff truncated by the server'));
  return preview;
}

function fileLabel(value, style = 'path') {
  const path = el('span', style);
  const split = value.lastIndexOf('/') + 1;
  path.append(el('span', '', value.slice(0, split)), value.slice(split));
  path.title = value;
  return path;
}

function editHead(file, key, card) {
  const head = el(card ? 'summary' : 'div', 'edit-head');
  const status = { added: 'Created', created: 'Created', deleted: 'Deleted', modified: 'Modified' }[file.status] ?? 'Changed';
  const review = reviewLink(file.path, 'edit:' + key, 'Open diff', `Open diff for ${file.path}`);
  head.append(fileLabel(file.path), el('span', 'edit-status', status), diffCounts(file.added_lines, file.removed_lines));
  (card ?? head).append(review);
  return head;
}

function renderEdit(item, expanded) {
  const card = el('div', 'item edit-card');
  card.dataset.status = item.status;
  for (const [index, file] of editFiles(item.diff).entries()) {
    if (!index) {
      const preview = el('details', 'edit-primary');
      preview.open = expanded || item.status !== 'succeeded';
      preview.dataset.path = file.path;
      preview.append(editHead(file, item.key + ':' + index, card), el('div', 'command-meta mono', item.name), renderEditPreview(file, item.key, index));
      card.append(preview);
      continue;
    }
    const section = el('div', 'edit-file');
    const details = lazyDetails('edit-extra', `Preview ${file.path}`, () => renderEditPreview(file, item.key, index));
    details.dataset.path = file.path;
    section.append(editHead(file, item.key + ':' + index), details);
    card.append(section);
  }
  return card;
}

function fileTotals(files) {
  const totals = new Map();
  for (const file of files) totals.set(file.path, netCount(file, totals.has(file.path)));
  let added = 0, removed = 0;
  for (const count of totals.values()) {
    if (count.added === null) return diffCounts(null, null);
    added += count.added;
    removed += count.removed;
  }
  return diffCounts(added, removed);
}

export function diffCounts(added, removed) {
  if (added === null) return el('span', 'meta', 'Net unavailable');
  const node = el('span', 'mono');
  node.append(el('span', 'plus', `+${added ?? 0}`), ' ', el('span', 'minus', `−${removed ?? 0}`));
  return node;
}

// A reply records edits per file. Only the reviewer can decide which
// requests they satisfy, even when several comments share the same diff.
export function acceptFix(location, edits, accept) {
  if (!accept || edits.some(e => e.file.truncated) ||
      !edits.some(e => e.file.hunks?.some(h => h.lines?.some(l => l.kind === 'added' || l.kind === 'removed')))) return;
  const button = actionButton('Accept fix', accept);
  button.setAttribute('aria-label', 'Accept fix for ' + location);
  button.title = 'Local review status only. Files stay unchanged.';
  return button;
}

export function compareEdits(location, code, edits, onComment, accept, restore = false) {
  const details = el('details', 'compare-edits');
  details.append(el('summary', '', `Compare ${edits.length === 1 ? 'edit' : edits.length + ' edits'} with original lines`));
  // Render potentially long diffs only on demand. A run can touch other
  // parts of this file, so don't imply that a specific line was fixed.
  function populate() {
    const body = el('div', 'diff');
    body.tabIndex = 0;
    body.setAttribute('aria-label', 'Original lines and edits to ' + location);
    body.append(el('div', 'more', 'Original selection · ' + location),
      el('div', 'original', code));
    const navigate = lineNavigation();
    edits.forEach((edit, i) => {
      const { file } = edit;
      body.append(el('div', 'more', `Edit ${i + 1} of ${edits.length} · ${file.path}`));
      if (!file.hunks?.length) body.append(el('div', 'more', file.status === 'deleted' ? 'File deleted' : 'No line changes'));
      for (const [hunkIndex, hunk] of (file.hunks ?? []).entries()) {
        if (hunkIndex) body.append(el('div', 'more', '⋯'));
        appendEditLines(body, edit, hunkIndex, hunk.lines ?? [], navigate, onComment);
      }
      if (file.truncated) body.append(el('div', 'more', 'Diff truncated by the server'));
    });
    details.append(body);
    if (accept) details.append(accept);
  }
  if (restore) {
    details.open = true;
    populate();
  }
  details.addEventListener('toggle', () => {
    // Restoring an expanded comparison must not scroll away from the thread.
    if (restore) { restore = false; return; }
    if (!details.open) return;
    if (details.childElementCount === 1) populate();
    details.scrollIntoView({ block: 'nearest' });
  });
  return details;
}

function reviewResults(node, batch) {
  node.hidden = false;
  const panel = el('details', 'review-results');
  panel.open = batch.length <= 3;
  const summary = el('summary');
  panel.append(summary);
  const updates = batch.map(c => {
    const row = el('div', 'review-result');
    const description = `${c.intent} on ${c.location} — ${c.text}`;
    const link = reviewLink(c.path, 'comment:' + c.id, undefined, 'Review ' + description);
    link.title = c.text;
    const evidence = el('span', 'meta');
    link.append(el('span', 'result-path', `${c.intent} · ${c.location}`), el('span', 'result-text', c.text));
    const actions = el('div', 'result-actions');
    const reply = reviewLink(c.path, 'reply:' + c.id, 'Reply', 'Reply to ' + description);
    const toggle = el('button', 'link-button');
    toggle.title = 'Local review status only. Files stay unchanged.';
    actions.append(reply);
    if (c.toggle) {
      toggle.addEventListener('click', c.toggle);
      actions.append(toggle);
    }
    row.append(link, evidence, actions);
    panel.append(row);
    let previous, comparison, latest, accept;
    return turn => {
      if (turn.newer.has(c.path) && !latest) {
        latest = reviewLink(c.path, 'latest', 'Edited again · View latest', `View latest diff for ${c.path}`);
        latest.className += ' newer-edit';
        row.insertBefore(latest, comparison ?? null);
      }
      if (latest) latest.hidden = !turn.newer.has(c.path);
      // Keep the open comparison while resolving a comment or streaming a
      // later turn. Replace stale evidence if history is reloaded.
      const edits = c.intent === 'Fix' ? turn.edits.get(c.path) : undefined;
      if (edits?.length !== previous?.length || edits?.some((edit, i) =>
        edit.key !== previous[i].key || edit.file !== previous[i].file)) {
        comparison?.remove();
        accept = edits && (c.isolated
          ? reviewLink(c.path, 'comment:' + c.id, 'Check in Review', 'Check in Review · ' + description)
          : acceptFix(c.location, edits, c.toggle && (() => {
            toggle.focus({ preventScroll: true });
            toggle.scrollIntoView({ block: 'center' });
            c.toggle(true);
          })));
        comparison = edits && compareEdits(c.location, c.code, edits, undefined, accept);
        if (comparison) row.append(comparison);
        previous = edits;
      }
      const state = c.intent === 'Fix' ? edits ? 'Diff recorded' : 'No diff recorded'
        : !turn.reply ? 'No reply text' : batch.length > 1 ? 'Shared reply' : 'Agent replied';
      if (accept) accept.hidden = c.resolved || turn.newer.has(c.path);
      const label = c.resolved ? c.accepted ? 'Accepted' : 'Resolved' : state;
      if (evidence.textContent === label) return;
      row.dataset.resolved = String(c.resolved);
      reply.hidden = c.resolved;
      evidence.textContent = label;
      toggle.textContent = c.resolved ? 'Reopen' : 'Resolve';
      toggle.setAttribute('aria-label', toggle.textContent + ' ' + description);
    };
  });
  node.append(panel);
  return turn => {
    const open = batch.filter(c => !c.resolved).length;
    const label = open ? `Review · ${open} open` : 'Review · all resolved';
    if (summary.textContent !== label) summary.textContent = label;
    for (const update of updates) update(turn);
  };
}

// Keep the warning with its turn. The session's current combined
// checkout may belong to a different run, so never infer a cause from it.
function delegationNote({status, authorization}, verification, caveats) {
  if (!verification.delegated || caveats?.[0] !== 'One tool call failed or was interrupted.') return '';
  if (status === 'blocked' && caveats.length === 1) return 'Blocked · One failed or interrupted call';
  if (status !== 'failed' || !verification.failedBatch) return '';
  const denied = authorization?.denied;
  if (!denied && caveats.length === 1) return 'Parallel run failed';
  const warning = denied === 1 ? 'One request was denied.' : `${denied} requests were denied.`;
  return Number.isSafeInteger(denied) && denied > 0 && caveats.length === 2 && caveats[1] === warning
    ? 'Parallel run failed · ' + plural(denied, 'request') + ' denied' : '';
}

export function renderCompletion(result, verification, review = false) {
  const report = result.report ?? {};
  const { status = 'unknown', changed_files, authorization, review: audit, verification: checks } = report;
  // Fold only the standard warning into the turn heading. Preserve the
  // original report for Review and keep any other diagnostics verbatim.
  const interrupted = !review && status === 'interrupted';
  const complete = status === 'completed';
  const incomplete = complete && checks?.status === 'incomplete';
  const failed = status === 'failed' && checks?.status === 'failed';
  const files = changed_files?.length;
  const caveats = review ? report.caveats : report.caveats?.filter(text =>
    !(interrupted && text === 'Run was interrupted; partial work may remain.') &&
    !((failed || incomplete && verification.label === 'Checks not finished') &&
      text === `Latest ${checks.kind} verification is ${checks.status}.`) &&
    !(incomplete && verification.onlyDenied && text === 'One tool call failed or was interrupted.' &&
      report.caveats.includes('One request was denied.')) &&
    !(files && verification.label === 'No checks recorded' && text === 'No verification run observed after file changes.'));
  const node = el('div', review ? 'report' : 'item completion');
  // Keep the turn boundary and any reply actions attached to a review.
  const simple = !review && !files && !checks && !report.verification_evidence;
  const brief = simple && !caveats?.length;
  const note = simple && delegationNote(report, verification, caveats);
  node.hidden = complete && brief;
  if (note || interrupted && brief) node.className += ' interruption-note';
  node.dataset.status = status;
  // The agent finished; it is the project's own check that did not pass.
  const heading = note || (interrupted ? 'Interrupted. Partial work may remain.'
    : incomplete ? verification.label : complete ? 'Run complete'
    : failed ? 'Checks failed' : `Run ${status}`);
  node.append(el('h3', !review && (files && complete || failed || incomplete) ? 'visually-hidden' : '', heading));
  const count = files ? plural(files, 'file') + ' changed' : 'No edits recorded';
  if (review && files) {
    const paths = el('details', 'reply-checks');
    paths.append(el('summary', '', count));
    for (const file of changed_files) paths.append(el('div', 'mono', file.path));
    node.append(paths);
  } else if (files) {
    const changes = el('button', 'link-button file-count', count);
    changes.title = 'Show changes in chat';
    // A file changed by a command has no counted lines, so a total would lie.
    if (changed_files.every(f => Number.isSafeInteger(f.added_lines) && Number.isSafeInteger(f.removed_lines) && f.added_lines + f.removed_lines > 0)) {
      changes.append(fileTotals(changed_files));
    }
    completionLinks.set(changes, result);
    node.append(changes);
  } else if (!verification.delegated && (review || !complete)) {
    // Only direct edits are counted. Workers can have their own results.
    node.append(el('span', '', count));
  }
  // Without edits there was nothing to verify.
  if (!simple) node.append(verificationPanel(verification));
  if (!note && caveats?.length) {
    const list = el('ul');
    for (const caveat of caveats) list.append(el('li', '', caveat));
    node.append(list);
  }
  if (review) {
    if (audit) {
      const status = (audit.status ?? 'recorded').replace(/^parent_/, '').replaceAll('_', ' ');
      if (!caveats?.includes('Self-review ' + status + '.')) node.append(el('div', '', 'Self-review · ' + status));
    }
    if (authorization?.decisions) node.append(el('div', '',
      `Permissions · ${authorization.allowed} allowed · ${authorization.denied} denied${authorization.user_approved ? ` · ${authorization.user_approved} by you` : ''}`));
  } else if (files) {
    const button = el('button', 'button open-review', 'Review changes');
    completionLinks.set(button, result);
    const actions = el('div', 'check-actions');
    actions.append(button);
    node.append(actions);
  }
  return node;
}

// A retry, new prompt or previous report ends the search even if the same
// file or tool id occurs on the other side of that boundary.
export function* reportTools(report, items, end = report ? items.findIndex(item => item.report === report) : items.length) {
  for (let i = end - 1; i >= 0; i--) {
    const item = items[i];
    if (['completion', 'user', 'retried'].includes(item.kind)) break;
    if (item.kind === 'tool') yield item;
  }
}

function hasResults(run) {
  return run?.checks?.some(check => check.status !== 'pending');
}

// A pinned turn never borrows a different run's evidence.
export function lastChecks(items, pinned) {
  return pinned ? (hasResults(pinned.report?.verification) ? pinned : undefined)
    : items.findLast(item => hasResults(item.report?.verification));
}

// A missing binding alone cannot prove files changed. Check only recorded
// edits and keep the original check results, including unsuccessful ones.
export function historicalChecks(items, result) {
  const { report } = result, run = report.verification;
  const index = items.indexOf(result);
  const evidence = reportVerification(report, items, index);
  if (!hasResults(run)) return evidence;
  const time = run.checks.reduce((last, check) => Math.max(last, check.completed_at_ms ?? 0), 0);
  const changed = run.workspace_changes_after_last_check?.length ||
    items.some((item, i) => i > index && (item.report?.changed_files?.length || recordedDiff(item)));
  if (changed && evidence.tone === 'verified') {
    evidence.label = 'Verification stale';
    evidence.tone = 'attention';
  }
  evidence.note = (time ? new Date(time).toLocaleString() : 'Time unknown') + ' · ' +
    (changed ? 'Files changed since' : report.verification_evidence?.freshness === 'fresh'
      ? 'No later edits recorded' : 'File state unknown');
  return evidence;
}

// The offer to rerun checks and the result in chat share one verdict.
export function reportCheckSummary(report, checks) {
  return verificationSummary({ status: report?.verification?.status,
    freshness: report?.verification_evidence?.freshness,
    passed: checks.filter(check => check.status === 'passed').length, total: checks.length });
}

export function reportVerification(report, items = [], index) {
  const checks = report?.verification?.checks ?? [];
  const summary = reportCheckSummary(report, checks);
  // Provider call IDs can repeat. Never link to another turn or guess by command.
  const tools = new Map();
  let agent, denied, calls = 0;
  for (const item of reportTools(report, items, index)) {
    calls++;
    denied = item.denied;
    if (item.name === 'agent') agent = item;
    if (checks.length && item.id) addUnique(tools, item.id, item);
  }
  // Only a single failed multi-task call identifies the failure
  // unambiguously, including after a reload without local answer rows.
  const tasks = calls === 1 && agent?.status === 'failed' && report?.status === 'failed'
    ? toolArgs(agent).tasks : null;
  const failedBatch = Array.isArray(tasks) && tasks.length > 1 && tasks.every(t => typeof t?.id === 'string' && t.id);
  return { ...summary, delegated: !!agent, failedBatch, onlyDenied: calls === 1 && denied,
    reason: report?.verification_evidence?.reason?.replaceAll('_', ' '),
    checks: checks.map(check => {
      const { name, command, status, exit_code, attempt_count, tool_call_id } = check;
      // Shared jobs may have run in a different process with the same call ID.
      const item = !report.verification.shared_job_key && !check.shared_job_key && tools.get(tool_call_id);
      const content = item?.content;
      const target = content?.type === 'command' && (content.stdout || content.stderr) &&
        command && toolArgs(item).command === command && content.exit_code === exit_code ? item.key : null;
      const label = status === 'pending'
        ? (exit_code != null || attempt_count && !check.terminal_reason_kind ? 'unconfirmed' : 'not run')
        : status?.replaceAll('_', ' ') || 'unknown';
      const result = [label,
        exit_code != null && (exit_code || status !== 'failed') && 'exit ' + exit_code, attempt_count > 1 && attempt_count + ' attempts',
        status !== 'passed' && check.terminal_reason_kind?.replaceAll('_', ' ')].filter(Boolean).join(' · ');
      return { command: command || name, result, target, passed: status === 'passed' };
    }) };
}

export function verificationPanel({ tone, label, detail, checks, reason }) {
  const title = el('span', `verification ${tone}`, label);
  title.title = detail;
  if (!checks.length && !reason) return title;
  const panel = el('details', 'reply-checks');
  const head = el('summary');
  head.append(title);
  if (checks.length) head.append(el('span', 'meta', ' · ' + checks.filter(check => check.passed).length + '/' + checks.length + ' passed'));
  panel.append(head);
  if (reason) panel.append(el('div', 'meta', 'Verification · ' + reason));
  const list = el('ul', 'report-list');
  for (const { command, result, target, passed } of checks) {
    const row = el('li');
    const value = el('span', passed ? 'v ok' : 'v warn', result);
    if (target) {
      const button = el('button', 'link-button', 'View output');
      button.dataset.checkTarget = target;
      button.setAttribute('aria-label', 'View output for ' + command);
      value.append(button);
    }
    row.append(el('code', 'k', command), value);
    list.append(row);
  }
  if (checks.length) panel.append(list);
  return panel;
}

/** A completed run alone never proves that its delivered work was verified. */
export function verificationSummary(evidence) {
  const { status, freshness, passed = 0, total = 0 } = evidence ?? {};
  const detail = total > 0 ? `${passed} of ${total} passed${freshness ? '' : ' · freshness unconfirmed'}` : 'No checks recorded';
  if (status === 'failed') return { label: 'Verification failed', tone: 'error', detail };
  if (freshness === 'stale' || status === 'stale') return { label: 'Verification stale', tone: 'attention', detail };
  if (status === 'blocked' || freshness === 'blocked') return { label: status === 'blocked' && total > 0 && passed === total ? 'Final files unverified' : 'Verification blocked', tone: 'attention', detail };
  if (status === 'passed' && freshness === 'fresh' && total > 0 && passed === total) return { label: 'Verified', tone: 'verified', detail };
  if (total > 0 && passed > 0 && ['passed', 'unstable', 'incomplete', 'interrupted'].includes(status)) return { label: 'Partially verified', tone: 'attention', detail };
  return { label: total > 0 ? 'Checks not finished' : 'No checks recorded', tone: 'muted', detail };
}

/** Preserve keyboard focus, expanded rules and multiple-choice selections
 * when another prompt arrives or closes. Never reuse a card across runs. */
export function renderPending(container, pending, onAnswer, sessionId, runId, responses) {
  const keys = pending.map(request => entryKey(sessionId, request, runId));
  const cards = new Map([...container.children].map(card => [card.dataset.prompt, card]));
  for (const [key, card] of cards) if (!keys.includes(key)) card.remove();
  pending.forEach((request, i) => {
    const key = keys[i];
    const card = cards.get(key) ?? renderPrompt(request, (prompt, value) => onAnswer(prompt, value, sessionId, runId),
      responses?.get(sessionId, request, runId));
    card.dataset.prompt = key;
    if (card !== container.children[i]) container.insertBefore(card, container.children[i] ?? null);
  });
}

// Bookmark the focused request before reconciliation. If it disappears,
// move to the next group, never to a decision inside it.
export function promptFocus(list, fallback) {
  const card = document.activeElement?.closest('.prompt');
  if (!card || card.parentElement !== list) return;
  const index = [...list.children].indexOf(card);
  return () => {
    if (card.isConnected || document.activeElement !== document.body) return;
    const next = list.children[index] ?? list.lastElementChild;
    (next ?? fallback).focus({ preventScroll: true });
    next?.scrollIntoView({ block: 'nearest' });
  };
}

const DECISION_LABELS = {
  allow_once: 'Allow once',
  allow_matching: 'Allow in this session',
  allow_similar: 'Allow similar this session',
  allow_for_project: 'Always in this project',
  allow_for_session: 'For this session',
  deny_for_project: 'Never in this project',
  ask_separately: 'Decide one by one',
  deny: 'Deny',
};

/** What the collapsed card says once the answer went through. */
const DECISION_DONE = {
  allow_once: 'Allowed once',
  allow_matching: 'Allowed in this session',
  allow_similar: 'Allowed similar commands this session',
  allow_for_project: 'Allowed in this project',
  allow_for_session: 'Allowed for this session',
  deny_for_project: 'Denied in this project',
  ask_separately: 'Deciding one by one',
  deny: 'Denied',
};

/** The one line that replaces an answered prompt card in the transcript. */
export function answeredLine(request, value, now = new Date()) {
  const time = now.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  if (value.kind === 'question') {
    if (value.text != null) return `Answered “${oneLine(value.text)}” · ${time}`;
    if (!value.choices) return `Dismissed “${oneLine(request.header || request.prompt || 'question')}” · ${time}`;
    const labels = value.choices.map((i) => request.options?.[i]?.label ?? `#${i + 1}`);
    return `Answered ${labels.join(', ')}${value.note ? ' · ' + oneLine(value.note) : ''} · ${time}`;
  }
  const target = promptTarget(request);
  const decision = value.kind === 'deny_and_explain' ? 'deny' : value.decision;
  return `${DECISION_DONE[decision] ?? decision} · ${time}${target ? ` · ${oneLine(target)}` : ''}`;
}

function oneLine(text) {
  const first = String(text).split('\n')[0];
  return first.length > 72 ? `${first.slice(0, 72)}…` : first;
}

/** One interaction card with only the advertised decisions. */
export function renderPrompt(request, onAnswer, response = {}) {
  const card = el('div', 'prompt');
  card.tabIndex = -1;
  card.setAttribute('role', 'group');
  const error = liveRegion('alert', 'div', 'error');
  const actions = el('div', 'actions');
  const status = liveRegion('status', 'span', 'response-status');
  /** @type {(HTMLButtonElement|HTMLInputElement)[]} */
  const buttons = [];
  let submit, field, explain;
  const sync = () => {
    const locked = !!response.sending || response.sent;
    for (const b of buttons) b.disabled = !!locked || (b === submit && !response.picked?.size && (request.allow_custom ? !field.value.trim() : !field));
    error.textContent = response.error ?? '';
    status.textContent = response.sending ? 'Sending…' : response.sent ? 'Sent'
      : submit && response.picked ? `${response.picked.size} selected` : '';
  };
  const answer = async value => {
    if (response.sending || response.sent) return;
    // Disabling a focused button otherwise moves focus to the document.
    if (card.contains(document.activeElement)) card.focus({ preventScroll: true });
    response.error = '';
    // Both surfaces lock immediately. A remounted card waits on the same
    // operation and can retry a failed reply with the same choices.
    response.sending = Promise.resolve().then(() => onAnswer(request, value)).then(
      () => { response.sent = true; },
      e => { response.error = `Not answered: ${e.code ?? e.message}`; },
    ).finally(() => { response.sending = null; });
    sync();
    await response.sending;
    sync();
  };
  const button = (label, style, onClick) => {
    const b = actionButton(label, onClick, `button ${style}`.trim());
    buttons.push(b);
    return b;
  };

  const validLine = () => {
    const text = field.value.trim();
    if (text && new Blob([text]).size <= 512 && !/[\p{Cc}\u2028\u2029]/u.test(field.value)) return true;
    error.textContent = 'Enter one line, up to 512 bytes.';
    return false;
  };
  const typed = (label, send) => {
    field = el('input');
    field.ariaLabel = label;
    field.value = response.text ?? '';
    field.oninput = () => { response.text = field.value; sync(); };
    field.onkeydown = e => { if (e.key === 'Enter' && !e.isComposing) return send(); };
    buttons.push(field);
    const row = el('div', 'field');
    row.append(field);
    return row;
  };

  const title = promptTitle(request);
  const head = el('div', 'head');
  head.append(el('span', 'title', title));
  const detail = promptDetail(request);
  if (detail) head.append(el('span', 'detail', detail));
  head.append(el('span', 'attention-label'));
  card.append(head);
  card.setAttribute('aria-label', title);

  if (request.kind === 'question') {
    if (request.header && request.prompt) card.append(el('div', 'question', request.prompt));
    const options = request.options ?? [];
    const list = el('div', 'options');
    const picked = request.multiple && options.length
      ? response.picked ??= new Set(options.flatMap((o, i) => o.preselected ? [i] : [])) : null;
    const send = (choices = picked?.size ? [...picked].sort((a, b) => a - b) : null) => {
      const text = field?.value.trim();
      if (request.allow_custom && (!choices || text) && !validLine()) return;
      if (!choices && !field) return;
      return answer({ kind:'question', ...(choices
        ? { choices, ...(text && { note:text }) } : { text }) });
    };
    if (options.length) {
      options.forEach((option, index) => {
        const row = button('', 'option', () => {
          if (!picked) return send([index]);
          if (picked.has(index)) picked.delete(index);
          else picked.add(index);
          row.setAttribute('aria-pressed', String(picked.has(index)));
          sync();
        });
        if (picked) row.setAttribute('aria-pressed', String(picked.has(index)));
        row.append(picked ? el('span', 'check') : el('span', 'index', String(index + 1)), optionText(option));
        list.append(row);
      });
      card.append(list);
    }
    if (!options.length || request.allow_custom) {
      const label = request.allow_custom ? 'Other… or type a note before choosing' : request.prompt || title;
      card.append(typed(label, send));
      if (request.allow_custom) field.placeholder = label;
      else field.maxLength = 512;
    }
    if (picked || field) {
      submit = button(request.allow_custom && !picked ? 'Send other answer' : 'Answer', 'primary', () => send());
      actions.append(submit);
    }
    actions.append(button('Dismiss', 'quiet', () => answer({ kind: 'question', choices: null })));
  } else {
    const target = promptTarget(request);
    // The reason follows the command. Keep it in sight below a long script.
    const [, shown, reason] = /^([^]*)\n((?:Always ask|Needs approval) · .+)$/.exec(target) ?? [, target];
    if (shown) card.append(renderTarget(shown, request.scope === 'files' && head.firstChild));
    if (reason) card.append(el('div', 'question', reason));
    const kind = request.kind === 'sandbox' ? 'sandbox' : 'permission';
    const decisions = request.decisions ?? [];
    // On file edits keep the immediate decision separate from lasting
    // grants. Leave the advertised choices and their scope intact.
    const extra = el('details', 'permission-options');
    const choices = el('div', 'permission-choices');
    const hasOnce = decisions.includes('allow_once');
    const similar = decisions.includes('allow_similar');
    const recommended = decisions.includes(request.recommended_decision)
      && ((request.recommended_decision === 'allow_matching' && request.scope === 'https_read')
        || (request.recommended_decision === 'allow_similar' && (request.scope === 'command_family'
          || (kind === 'sandbox' && ['network', 'outside'].includes(request.similar_access)))))
      ? request.recommended_decision : 'allow_once';
    const ordered = recommended === 'allow_once' ? decisions
      : [recommended, ...decisions.filter(d => d !== recommended)];
    for (const decision of ordered) {
      const once = decision === 'allow_once';
      const style = decision === recommended ? 'primary' : decision.startsWith('deny') ? 'quiet' : '';
      let label = DECISION_LABELS[decision];
      if (request.scope === 'group') label = { allow_once: `Allow all ${request.count} once`, deny: 'Deny all' }[decision] ?? label;
      if (decision === 'allow_matching' && similar) label = 'This exact command this session';
      if (kind === 'sandbox' && request.similar_access) {
        if (decision === 'allow_similar') label = request.similar_access === 'network'
          ? 'Network for similar commands this session' : 'Run similar outside this session';
        if (once) label = 'Run outside once';
        if (decision === 'allow_for_session') label = 'Run this exact command outside this session';
      }
      const choice = button(label ?? decision, style, () => answer({ kind, decision }));
      const fileRule = request.scope === 'files' && !once && decision !== 'deny';
      if (hasOnce && (fileRule || decision === 'deny_for_project' || (similar && ['allow_matching', 'allow_for_session'].includes(decision)))) choices.append(choice);
      else actions.append(choice);
    }
    if (decisions.includes('deny') && ['permission', 'sandbox', 'extension', 'web_domain'].includes(request.kind)) {
      const open = button('Deny and explain…', '', () => explain(true));
      actions.append(open);
      explain = focus => {
        const original = [...actions.children];
        const count = buttons.length;
        const send = () => {
          if (validLine()) return answer({ kind: 'deny_and_explain', text: field.value.trim() });
        };
        const row = typed('What should Bonsai do instead?', send);
        field.placeholder = field.ariaLabel;
        const cancel = () => {
          if (response.sending || response.sent) return;
          card.onkeydown = null;
          response.text = null;
          error.textContent = response.error = '';
          buttons.length = count;
          row.remove();
          actions.replaceChildren(...original);
          open.focus();
        };
        card.onkeydown = e => {
          if (e.key === 'Escape' && !e.isComposing) {
            e.stopPropagation();
            cancel();
          }
        };
        card.insertBefore(row, actions);
        actions.replaceChildren(button('Send denial', 'primary', send), button('Cancel', 'quiet', cancel), status);
        if (focus) field.focus();
      };
    }
    if (choices.childElementCount) {
      extra.append(el('summary', '', 'More options'), choices);
      extra.ontoggle = () => { if (extra.open) extra.scrollIntoView({ block: 'nearest' }); };
      actions.append(extra);
    }
  }
  actions.append(status);
  card.append(actions, error);
  if (response.text != null) explain?.(false);
  sync();
  response.sending?.then(sync);
  return card;
}

function optionText(option) {
  const text = el('span', 'option-text');
  text.append(el('span', 'option-label', option.label ?? ''));
  if (option.description) text.append(el('span', 'option-desc', option.description));
  return text;
}

const TEST_COMMAND = /(^|[\s;&|(])(cargo (nextest run|test)|pytest|python3? -m (pytest|unittest)|go test|jest|vitest|(npm|pnpm|yarn|bun) (run )?test|make test|rspec|mix test)\b/;

/**
 * Non-shell tools ask with `tool: target [scope]` (e.g. `write: a.py
 * [workspace-write]`); shell commands come through verbatim.
 */
const TOOL_ACTION = /^([a-z][a-z_]*): (.+?)(?: \[([a-z][a-z-]*)\])?$/s;
export const FILE_TOOLS = new Set(['write', 'edit', 'apply_patch', 'delete', 'move']);

/** One line for a request in a list: what it is about, and its kind. */
export function promptBrief(request) {
  const action = request.kind === 'permission' ? toolAction(request.command?.split('\n')[0]) : null;
  const file = FILE_TOOLS.has(action?.tool);
  const kind = request.kind === 'question' ? 'Question' : request.kind === 'web_domain' || request.scope === 'https_read' ? 'Web'
    : request.kind === 'extension' ? 'Tool' : request.kind === 'hook_trust' ? 'Hook'
    : request.scope === 'file_read' ? 'Read' : file || request.scope === 'files' ? 'Edit' : 'Command';
  const text = request.kind === 'question' ? request.header || request.prompt
    : file || request.scope === 'file_read' && action ? action.target.replace(/^"([^"]*)"$/, '$1') : promptTarget(request);
  return { kind, text: String(text || promptTitle(request)).split('\n')[0] };
}

export function toolAction(command) {
  const match = TOOL_ACTION.exec(command ?? '');
  if (!match || match[1] === 'bash') return null;
  return { tool: match[1], target: match[2], scope: match[3] ?? null };
}

function promptTitle(request) {
  if (request.scope === 'https_read') return 'Allow an anonymous HTTPS read?';
  if (request.scope === 'files') return 'Allow these file changes?';
  if (request.scope === 'file_read') return 'Show this credential file to the model?';
  if (request.scope === 'once') return 'Allow this action once?';
  if (request.scope === 'group') return `Allow these ${request.count} commands once?`;
  const action = request.kind === 'permission' ? toolAction(request.command) : null;
  if (action) {
    if (FILE_TOOLS.has(action.tool)) return `${action.tool === 'delete' ? 'Delete' : 'Change'} ${action.target.split('/').pop()}?`;
    return `Allow ${action.tool}?`;
  }
  switch (request.kind) {
    case 'sandbox':
      return request.similar_access === 'network' ? 'Allow network inside the sandbox?' : 'Run outside the sandbox?';
    case 'web_domain':
      return `Fetch from ${request.host}?`;
    case 'extension':
      return `Use the ${request.server} tool?`;
    case 'hook_trust':
      return `Trust the hook “${request.name}”?`;
    case 'question':
      return request.header || request.prompt || 'Question';
    default:
      return TEST_COMMAND.test(request.command ?? '') ? 'Run tests?' : 'Run this command?';
  }
}

/** The muted detail beside the title: who asks, and under what posture. */
function promptDetail(request) {
  const parts = [];
  if (request.origin) parts.push(`from ${request.origin}`);
  switch (request.kind) {
    case 'sandbox':
      if (request.similar_access) {
        parts.push(request.similar_access === 'network' ? 'Similar commands keep file limits' : 'Similar commands bypass file and network limits',
          'in this directory', request.family);
        break;
      }
      parts.push(request.command_and_sandbox ? 'needs approval and sandbox access' : 'the sandbox blocked it');
      break;
    case 'web_domain':
      if (request.redirected_from) parts.push(`redirected from ${request.redirected_from}`);
      break;
    case 'extension':
      parts.push(request.id);
      if (request.capabilities?.length) parts.push(request.capabilities.join(', '));
      break;
    case 'hook_trust':
      parts.push(`${request.event} · ${request.action_kind}`);
      break;
    case 'question':
      if (request.options.length) parts.push(request.multiple ? 'Select one or more, then Answer' : 'Choose one to reply');
      break;
    default: {
      if (request.scope === 'command_family') { parts.push('Similar in this directory', request.family); break; }
      if (request.scope === 'https_read') { parts.push('Session covers this resource only'); break; }
      if (request.scope === 'files') { parts.push('Only the listed targets and effects'); break; }
      if (request.scope === 'file_read') { parts.push('Only this file'); break; }
      if (request.scope === 'group') { parts.push('Only the listed commands, in this order'); break; }
      if (request.scope === 'once') {
        if (!/\nAlways ask · .+$/.test(request.command)) parts.push('Asks every time');
        break;
      }
      const action = toolAction(request.command);
      if (action) parts.push(action.tool, action.scope?.replace('-', ' '));
      else parts.push('shell command');
    }
  }
  return parts.filter(Boolean).join(' · ');
}

const FILE_CHANGE = {created: 'New file', deleted: 'Deleted file', modified: 'Changed file'};

/** Keep the request verbatim unless a single file header confirms the
 * exact workspace write. Every changed line stays. */
export function renderTarget(text, heading) {
  const at = text.indexOf('\n\n[Diff preview]');
  if (at < 0) return el('pre', 'target', text);
  const box = el('div', 'target');
  const [stats, ...lines] = text.slice(at + '\n\n[Diff preview]'.length).split('\n');
  const command = text.slice(0, at);
  box.append(el('div', '', command), el('div', 'stats', stats.trim()));
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const [, change, path] = /^diff --bonsai (created|deleted|modified) (.+)$/.exec(line) ?? [];
    if (path && lines[i + 1] === '--- ' + (change === 'created' ? '/dev/null' : path)
        && lines[i + 2] === '+++ ' + (change === 'deleted' ? '/dev/null' : path)) {
      const edit = change === 'modified' && command.startsWith('edit:');
      if (heading && i === 0 && change !== 'deleted' && command === `${edit ? 'edit' : 'write'}: "${path}" [workspace-write]`
          && !lines.some((s, j) => j && s.startsWith('diff --bonsai '))) {
        const file = el('span', 'path', path);
        file.title = path;
        file.tabIndex = 0;
        // An ellipsis can keep hiding the suffix even after scrolling.
        file.onscroll = () => { file.style.textOverflow = file.scrollLeft ? 'clip' : ''; };
        heading.replaceChildren(edit ? 'Edit ' : change === 'created' ? 'Write new ' : 'Write ',
          file, ' · ' + stats.trim());
        box.replaceChildren();
      } else {
        box.append(el('div', 'file', FILE_CHANGE[change] + ' · ' + path));
      }
      i += 2;
    } else if (line || i < lines.length - 1) {
      box.append(el('div', line[0] === '+' ? 'added' : line[0] === '-' ? 'removed' : '', line));
    }
  }
  return box;
}

function promptTarget(request) {
  if (request.scope) return request.command;
  const action = request.kind === 'permission' ? toolAction(request.command) : null;
  if (action) return action.target;
  return request.command ?? request.url ?? request.args_preview ?? request.action_preview ?? '';
}

/** Changed files, goal and todos in the run details panel. */
export function renderContext(dom, session, actions, { worktree = false } = {}) {
  const goal = session?.goal;
  const running = session?.state === 'running';
  if (!session) {
    dom.goal.replaceChildren();
  } else if (!goal) {
    const row = el('div', 'actions');
    row.append(actionButton('Set goal', actions.editGoal, ''));
    dom.goal.replaceChildren(row);
  } else {
    const box = el('div');
    box.append(el('div', 'objective', goal.objective));
    const elapsed = session.goalElapsedMs != null ? ` · ${formatDuration(session.goalElapsedMs)}` : '';
    box.append(el('div', 'meta', `${goal.state}${elapsed}${goal.reason ? ` · ${goal.reason}` : ''}`));
    const row = el('div', 'actions');
    // A goal never starts a run by itself (docs/server.md): offer the start.
    if (goal.state === 'active' && !running) row.append(actionButton('Start working', actions.startWorking, 'strong'));
    const controls = goal.state === 'active' ? ['pause', 'clear'] : goal.state === 'paused' ? ['resume', 'clear'] : ['clear'];
    for (const action of controls) row.append(actionButton(capitalize(action), () => actions.goal(action), ''));
    if (goal.state !== 'active' && goal.state !== 'paused') row.append(actionButton('New goal', actions.editGoal, ''));
    box.append(row);
    if (goal.state === 'active' && !running) box.append(el('div', 'meta fine', 'Setting a goal does not start a run.'));
    dom.goal.replaceChildren(box);
  }
  const todos = session?.todos ?? [];
  const completed = todos.filter(completedTask);
  const progress = completed.length + ' of ' + todos.length;
  dom.activeStepSection.hidden = !running;
  if (running) {
    const active = todos.filter(todo => todo.status === 'in_progress');
    dom.currentStep.replaceChildren(el('p', '', active.length ? active.map(todo => todo.content).join(' · ') : goal?.objective || 'Working on your request'),
      el('p', 'meta', todos.length ? `${progress} complete${active.length > 1 ? ` · ${active.length} in progress` : ''}` : ''));
  }
  dom.tasks.hidden = !todos.length;
  dom.todoCount.textContent = progress;
  // Keep the original order in short checklists. Long runs leave the next
  // open task and the latest turn within reach.
  dom.finished.hidden = completed.length <= 3;
  dom.todos.replaceChildren(...(dom.finished.hidden ? todos : todos.filter(t => !completedTask(t))).map(t => taskRow(t)));
  dom.completed.replaceChildren(...(dom.finished.hidden ? [] : completed.map(t => taskRow(t))));
  const files = [...(session?.files ?? new Map())];
  dom.files.replaceChildren(
    ...(files.length
      ? files.map(([path, c]) => {
          const li = el('li');
          const open = actionButton('', () => actions.review(path, open), 'file-link');
          open.title = `Review ${path}`;
          open.append(fileLabel(path), diffCounts(c.added, c.removed));
          li.append(open);
          return li;
        })
      : [el('li', 'meta', worktree ? 'See worktree changes.' : session?.offset ? 'No changes in loaded messages.' : 'No changes yet.')]),
  );
  if (files.length || worktree || session?.offset) {
    const li = el('li', 'review-link');
    const open = actionButton(worktree ? 'Review worktree' : 'Review changes', () => actions.review(null, open), '');
    li.append(open);
    dom.files.append(li);
  }
}

// A combined checkout has its own checks. A successful scoped check
// only proves that command passed, not that the whole project is verified.
export function combinedNotice(checks) {
  const { label, detail, tone } = verificationSummary(checks);
  return { text: (tone === 'verified' ? 'Combined · ' + detail : label) + '. Changes not applied.', combined: true };
}

/**
 * What the read-only bar says for the server's reason, and whether the
 * session may continue in its own worktree instead of waiting.
 * @param {string|null} code the 409 code from resume
 * @returns {{text: string, canMove: boolean}}
 */
export function waitNotice(code) {
  const canMove = code === 'slot_busy';
  const text = canMove ? 'Read-only while another agent uses this checkout. Wait or continue in a worktree.'
    : code === 'start_queued' ? 'Queued until a slot opens. Manage in Mission control.'
    : code === 'agents_busy' ? 'Read-only until an agent is free.'
    : 'Read-only. Session unavailable.';
  return { text, canMove };
}

export function formatCost(micros) {
  // A negative amount is the storage sentinel for unknown pricing.
  if (micros > 0 && micros < 10000) return '<$0.01';
  return (micros ?? -1) < 0 ? '' : `$${(micros / 1e6).toFixed(2)}`;
}

export function formatTokens(n) {
  return n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n ?? 0);
}

export function activityText(summary, live, planPart) {
  const count = live?.pending.length ?? summary?.pending_interactions ?? 0;
  if (count) return 'Waiting for ' + sessionMeta(summary, live).text.replace(/^question$/, 'an answer');
  if (planPart !== undefined) {
    if (live.running.size) return Array.from(live.running, t => [TOOL_TITLES[t.name] || t.name, summarizeArgs(t)].filter(Boolean).join(' · ')).join('\n');
    if (planPart) return 'Updated ' + planPart;
  }
  const current = live?.todos?.find(t => t.status === 'in_progress')?.content;
  const total = live?.todos?.length || summary?.todos?.total || summary?.progress_total;
  const done = live?.todos?.length ? live.todos.filter(t => t.status === 'completed').length
    : summary?.todos?.completed ?? summary?.progress_done ?? 0;
  // Text on the screen is the better status once the model answers.
  const open = live?.status === 'Calling model' && live.open?.at(-1)?.kind;
  const status = open === 'assistant' ? 'Writing' : open === 'reasoning' ? 'Thinking' : live?.status;
  const task = current || status || summary?.activity || summary?.goal_objective || 'Working';
  const quiet = summary?.quiet_minutes;
  return (total ? done + '/' + total + ' · ' : '') + task +
    (quiet >= 2 ? ' · No new events for ' + quiet + ' min' : '');
}

// Update only the clock nodes. Ticks never rebuild a list or transcript.
export function updateClocks(now = Date.now()) {
  for (const clock of document.querySelectorAll('time[data-start]')) {
    const text = formatDuration(Math.max(0, now - Number(clock.dataset.start)));
    if (clock.textContent !== text) clock.textContent = text;
  }
}

export function runClock(start) {
  const clock = el('time', 'mono', formatDuration(Math.max(0, Date.now() - start)));
  clock.title = 'Elapsed this run';
  clock.dataset.start = String(start);
  return clock;
}

function formatDuration(ms) {
  const s = Math.floor(ms / 1000);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

/** Shared progress line for focus mode and the phone header (SPEC §5.2, §5.5). */
export function runSummary(session, { dormant, readOnly } = {}, queued = null) {
  // Saved history is ready to read before the agent occupies a runtime slot.
  const state = session.goal ? 'goal ' + session.goal.state
    : session.state !== 'unloaded' ? session.state
    : queued?.state ?? (readOnly ? 'Read-only' : dormant ? 'Reply to resume' : 'Loading…');
  const elapsed = session.goalElapsedMs != null ? ` ${formatDuration(session.goalElapsedMs)}` : '';
  const todos = session.todos ?? [];
  return { status: state + elapsed,
    detail: todos.length ? `${todos.filter(completedTask).length}/${todos.length} tasks` : '' };
}

/** A session's sidebar title: its `set_session_title` text, else its number. */
export function sessionTitle(summary) {
  const title = summary?.title?.trim();
  if (!title && summary?.forked_from) return `Fork ${summary.id} · from ${summary.forked_from}`;
  return title || `Session ${summary?.id ?? ''}`.trim();
}

const GOAL_META = { paused: 'paused', blocked: 'blocked', 'budget-limited': 'budget', 'usage-limited': 'budget' };

/**
 * Status dot and meta text for one sidebar row (SPEC §4.2). `live` carries
 * the streamed state of the open session, which is fresher than the list.
 * Colour never stands alone: the text always names the state.
 */
export function sessionMeta(summary, live, now = Date.now()) {
  const count = live ? live.pending.length : summary.pending_interactions ?? 0;
  if (count) {
    const questions = live ? live.pending.filter(p => p.kind === 'question').length : summary.pending_questions ?? 0;
    const kind = !questions ? 'approval' : questions === count ? 'question' : 'request';
    const text = count === 1 ? kind : `${count} ${kind}${count > 1 ? 's' : ''}`;
    return { dot: 'attention', tone: 'attention', text };
  }
  const running = live ? live.running : summary.working;
  if (running) {
    const started = summary.run_started_at_ms;
    return { dot: 'running', tone: '', text: started ? relative(now - started) : 'running' };
  }
  const goal = live?.goal ?? summary.goal_state;
  if (goal && GOAL_META[goal]) return { dot: '', tone: '', text: GOAL_META[goal] };
  return { dot: '', tone: '', text: summary.updated_at_ms ? relative(now - summary.updated_at_ms) : '' };
}

/** "now", "3m", "2h", "4d", "6w": compact elapsed time. */
export function relative(ms) {
  const minutes = Math.floor(Math.max(0, ms) / 60000);
  if (minutes < 1) return 'now';
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  return days < 14 ? `${days}d` : `${Math.floor(days / 7)}w`;
}
