// Find reads the rendered chat only. Do not fetch inspections, images, or
// additional history just because the user typed a query.
import { prepareSearch, revealWork } from './view.js';

const CHAT = '.user .body, .review-request .open-review, .assistant .md :is(p,li,h1,h2,h3,h4,h5,h6,pre,td,th), .edit-head .path, .edit-preview-row, .run-error-message';
// Only local outcomes. Opening a background task or agent would request an inspection.
const WITH_TOOLS = CHAT
  + ', .tool:is(.failed,.skipped,.context-result) > summary .tool-state'
  + ', .tool .todos li, .tool > pre, .command-overflow pre'
  + ', .tool:not(.background_task, .subagent, :has(> .command-line, > .todos)) > summary .subject';
const LIMIT = 5000;

// Keep offsets in the original UTF-16 text for DOM ranges. Treat the query
// literally, including punctuation in identifiers, paths and regexes.
export function findMatches(blocks, query) {
  const hits = [];
  if (!query) return hits;
  const pattern = new RegExp(query.replace(/[.*+?^\${}()|[\]\\]/g, '\\$&'), 'giu');
  for (const block of blocks) {
    for (const match of block.textContent.matchAll(pattern)) {
      hits.push({ block, start: match.index, end: match.index + match[0].length });
      if (hits.length > LIMIT) return hits;
    }
  }
  return hits;
}

function matchRange({ block, start, end }) {
  const walker = document.createTreeWalker(block, NodeFilter.SHOW_TEXT);
  const range = document.createRange();
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (start >= 0 && start < node.length) range.setStart(node, start);
    if (end <= node.length) {
      range.setEnd(node, end);
      return range;
    }
    start -= node.length;
    end -= node.length;
  }
}

export function chatFind({ $, state, dom, schedule, loadEarlier, pin }) {
  const bar = $('chat-find');
  const field = $('find-text');
  const tools = $('find-tools');
  const count = $('find-count');
  const prev = $('find-prev');
  const next = $('find-next');
  const earlier = $('find-earlier');
  const trigger = $('find-open');
  const highlights = globalThis.CSS?.highlights;
  let session, origin, timer, range, hits = [], index = -1, landing = null;
  const observer = new MutationObserver(() => {
    // A replacement discards the highlight. Rebind it before the next paint.
    if (hits[index]?.block.isConnected === false) refresh(false);
    else if (!timer && field.value) timer = setTimeout(() => {
      timer = null;
      if (landing) land();
      else refresh(false);
    }, 150);
  });

  function show(position, scroll, matches = hits) {
    hits[index]?.block.classList.remove('find-active');
    highlights?.delete('chat-match');
    hits = matches;
    index = position;
    const hit = hits[index];
    count.textContent = !field.value ? '' : hits.length > LIMIT ? 'Too many matches. Keep typing.' : hit ? `${index + 1} of ${hits.length}` : 'No matches';
    prev.disabled = next.disabled = !hit;
    if (!hit) return scroll && pin(null);
    const { block } = hit;
    range = matchRange(hit);
    if (range && highlights && globalThis.Highlight) {
      highlights.set('chat-match', new Highlight(range));
    } else block.classList.add('find-active');
    if (!scroll) return;
    state.followTail = false;
    // Reserve the return row before centering the match.
    dom.jumpLatest.hidden = false;
    revealWork(block);
    for (let node = block.parentElement?.closest('details'); node; node = node.parentElement?.closest('details')) {
      node.open = true;
    }
    block.scrollIntoView({ block: 'center', inline: 'nearest' });
    align();
    // Pin the stable parent. align reads the latest range even when the
    // selected card is replaced, until a manual scroll releases the pin.
    pin(dom.transcript, align);
    schedule();
  }

  // A match can move within a long log as its lines wrap.
  function align() {
    for (let node = hits[index]?.block; node && range; node = node.parentElement) {
      const area = node.getBoundingClientRect();
      const rect = range.getBoundingClientRect();
      if (!rect.height) return;
      if (node === dom.conversation || rect.top < area.top || rect.bottom > area.bottom)
        node.scrollTop += rect.top - area.top - (node.clientHeight - rect.height) / 2;
      if (node === dom.conversation) break;
      if (rect.left < area.left || rect.right > area.right)
        node.scrollLeft += rect.left - area.left - node.clientWidth / 2;
    }
  }

  function refresh(scroll, previousFirst = null) {
    clearTimeout(timer);
    timer = null;
    const active = hits[index];
    if (field.value) prepareSearch(dom.transcript, tools.checked);
    const matches = findMatches(dom.transcript.querySelectorAll(tools.checked ? WITH_TOOLS : CHAT), field.value);
    if (matches.length) landing = null;
    const locate = target => target ? matches.findIndex(hit => hit.block === target.block && hit.start === target.start) : -1;
    // Appending output rebuilds the command card but keeps earlier offsets.
    const same = active?.block.isConnected === false && matches[index]?.start === active.start ? index : locate(active);
    const first = locate(previousFirst);
    const position = first > 0 ? first - 1 : same >= 0 && !scroll ? same : matches.length - 1;
    show(matches.length > LIMIT ? -1 : position, scroll || first > 0, matches);
  }

  function move(step) {
    if (timer) refresh(false);
    if (index >= 0) show((index + step + hits.length) % hits.length, true);
  }

  function close(restore = true) {
    observer.disconnect();
    clearTimeout(timer);
    timer = null;
    field.value = '';
    landing = null;
    show(-1, false, []);
    bar.hidden = true;
    state.finding = false;
    trigger.setAttribute('aria-expanded', 'false');
    tools.checked = false;
    if (restore) (origin?.isConnected ? origin : dom.conversation).focus({preventScroll:true});
    origin = session = range = null;
  }

  function sync() {
    // Review covers the chat. Keep its search when returning to the same session.
    const current = state.settings || state.library || state.planning ? null : state.session;
    trigger.hidden = !current || state.reviewing;
    if (bar.hidden) return;
    if (!current || current.id !== session) return close(false);
    earlier.hidden = !current.offset;
    earlier.disabled = current.paging === 'loading';
    earlier.textContent = earlier.disabled ? 'Loading…' : current.paging === 'failed' ? 'Retry earlier' : `Load earlier (${current.offset})`;
  }

  function open() {
    if (!state.session || trigger.hidden) return;
    if (bar.hidden) {
      session = state.session.id;
      origin = document.activeElement;
      bar.hidden = false;
      state.finding = true;
      trigger.setAttribute('aria-expanded', 'true');
      sync();
      show(-1, false);
      observer.observe(dom.transcript, { childList: true, subtree: true, characterData: true });
    }
    field.focus({preventScroll:true});
    field.select();
  }

  /** Open the chat at a message found by the sidebar's search. */
  async function openAt(id, { match, position }) {
    if (state.session?.id !== id) return;
    sync();
    open();
    if (bar.hidden) return;
    // The message holds Markdown; the chat shows it without the markers.
    field.value = match.split(/\*\*|`/).reduce((a, b) => b.length > a.length ? b : a).trim();
    landing = { position };
    await land();
  }

  // The chat may still be loading. Until the message is on the page, every
  // change to the transcript tries again.
  async function land() {
    const target = landing;
    if (target.loading) return;
    target.loading = true;
    while (landing === target && state.session.offset > target.position) {
      const before = state.session.offset;
      await loadEarlier();
      if (landing === target && state.session.offset >= before) break;
    }
    target.loading = false;
    if (landing !== target) return;
    if (state.session.paging === 'failed') landing = null;
    refresh(true);
  }

  trigger.addEventListener('click', () => bar.hidden ? open() : close());
  $('find-close').addEventListener('click', () => close());
  prev.addEventListener('click', () => move(-1));
  next.addEventListener('click', () => move(1));
  earlier.addEventListener('click', async () => {
    const before = state.session;
    const offset = before.offset;
    const first = hits[0];
    const query = field.value;
    const includeTools = tools.checked;
    await loadEarlier();
    if (!bar.hidden && before === state.session && before.offset < offset &&
        field.value === query && tools.checked === includeTools) {
      refresh(!first, first);
      if (earlier.hidden) field.focus();
    }
  });
  field.addEventListener('input', () => { landing = null; refresh(true); });
  tools.addEventListener('change', () => refresh(true));
  bar.addEventListener('keydown', event => {
    if (event.isComposing) return;
    if (event.key === 'Escape') close();
    else if (event.target === field && event.key === 'Enter') move(event.shiftKey ? -1 : 1);
    else return;
    event.preventDefault();
  });
  return { open, openAt, sync };
}
