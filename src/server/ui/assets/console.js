// Selected session, live events, transcript and composer.
import { createRename } from './rename.js';
import { openSideQuestion, sideQuestion } from './side-question.js';
import { createWorkMode } from './work-mode.js';
import { ApiError, requestId } from './api.js';
import { ApprovalDeck } from './approvals.js';
import { TranscriptImages, openOutput, renderImageDrafts } from './attachments.js';
import { canRetryRun, canSendMessage, ChatDrafts, nearConversationEnd, pendingFollowups, resizeMessageInput, RETRY_MESSAGE, retryTarget } from './chat.js';
import { ContextView } from './context.js';
import { button, wireOptions } from './dom.js';
import { chatFind } from './find.js';
import { ImageDrafts, attachmentPolicy, wireImageInputs } from './image-drafts.js';
import { quotedReply } from './markdown.js';
import { approvalOption, holdReason, LEVEL_LABELS, modelLabel, sendKey } from './mission.js';
import { effortLabel, sessionSelection } from './models.js';
import { strayCommand } from './palette.js';
import { testConnection } from './providers.js';
import { replyQueue } from './replies.js';
import { RewindDialog } from './rewind.js';
import { readEvents } from './sse.js';
import { applyEvent, applySnapshot, emptySession, hasRuntime, isCompacting, isRunning, prependTranscript, recordAnswer } from './store.js';
import { canRunChecks, checkButtons, checkOffer, checksError, fixMessage, latestResult } from './checks.js';
import { activityText, lastChecks, historicalChecks, earlierButton, plural, recordedDiff, runClock, completionLinks, editFiles, renderTool, reportTools, verificationPanel, FILE_TOOLS, answeredLine, captureToolDisclosures, el, waitNotice, combinedNotice, runSummary, renderContext, renderTranscript, restoreToolDisclosures, sessionTitle } from './view.js';

export const MODE_LABELS = LEVEL_LABELS;

export function createConsole({
  state, dom, $, schedule, renderWorkspace, setConn, panels, mission, MAC,
  refreshSessions, confirmInPage, reconnect, pickModel, openReview, commands,
}) {
  const imageDrafts = new ImageDrafts(() => { drafts.update(); schedule(); });
  const drafts = new ChatDrafts(dom.message, imageDrafts);
  const transcriptImages = new TranscriptImages(() => state.api, dom.conversation);
  // Command cards also appear in run details and Review.
  document.addEventListener('click', event => {
    const name = event.target.closest?.('[data-output]')?.dataset.output;
    if (name && state.session) openOutput(() => state.api.savedOutput(state.session.id, name));
  });

  // The files link pins a specific turn. The toolbar follows the latest one.
  const tabs = $('run-tabs'), details = $('run-details');
  const inContext = () => panels.active?.name === 'context';
  const SECTIONS = { Changes: [dom.runFiles, details], Activity: [dom.runActivity, details], Checks: [details], Context: [dom.runContext] };
  let section = 'Activity', pinned, previous;
  function showSection(name, result = pinned, saved = null) {
    section = name;
    pinned = result;
    for (const tab of tabs.children) tab.setAttribute('aria-pressed', String(tab.textContent === name));
    for (const part of new Set(Object.values(SECTIONS).flat())) part.hidden = !SECTIONS[name].includes(part);
    panels.host.scrollTop = 0;
    previous = saved;
    renderDetails(state.session);
    schedule();
  }

  // Review temporarily takes the whole screen. Back should restore the
  // originating turn, expanded tools and keyboard position at either width.
  function reviewFromPanel(path, button) {
    const { origin } = panels.active;
    const tab = section, turn = pinned, top = panels.host.scrollTop, saved = previous;
    openReview(path, button, () => {
      if (panels.active) return;
      panels.open('context', origin);
      // Reuse the turn's rows only while the same history is loaded.
      showSection(tab, turn, saved?.items === state.session.items ? { rows: saved.rows } : null);
      panels.host.scrollTop = top;
      if (button.isConnected) {
        button.focus({ preventScroll: true });
        button.scrollIntoView({ block: 'nearest' });
      }
    });
  }

  /** The meter opens its own tab, and closes it again. */
  function toggleContext() {
    if (inContext() && section === 'Context') return panels.close();
    panels.open('context', dom.ctxMeter);
    showSection('Context', null);
  }

  const deck = new ApprovalDeck({ box: dom.approval, cards: dom.pending, list: dom.pendingQueue,
    leave: () => (state.finding ? $('find-text') : dom.conversation).focus({ preventScroll: true }) });
  const context = new ContextView({ root: dom.runContext, meter: dom.ctxMeter, label: dom.ctxShare,
    api: () => state.api, live: () => ensureLive(), changed: schedule,
    resize(size) {
      const row = state.sessions.find(row => row.id === state.session?.id), pick = sessionSelection(row);
      if (pick) switchModel(pick.provider_id, pick.model, false, row.reasoning, size);
    } });

  function renderDetails(s) {
    if (!s || !inContext() || details.hidden) return;
    if (previous?.items === s.items && previous.length === s.items.length &&
        previous.version === s.historyVersion && previous.paging === s.paging) return;
    if (pinned && !s.items.includes(pinned)) {
      panels.close();
      return;
    }
    const last = pinned ?? s.items.findLast(item => ['user', 'retried', 'completion'].includes(item.kind));
    const report = last?.report;
    const tools = [...reportTools(report, s.items)].reverse();
    const label = pinned ? 'Selected turn' : 'Latest turn';
    const rows = new Map();
    const saved = previous?.id === s.id && captureToolDisclosures(previous.tools, previous.rows);
    const add = (key, make) => {
      const id = key.key ?? key;
      const row = previous?.rows.get(id);
      const node = row && row.version === key.version ? row.node : make();
      const position = details.children[rows.size];
      if (node !== position) details.insertBefore(node, position ?? null);
      rows.set(id, {node, version:key.version});
    };
    const meta = text => add(text, () => el('div', 'meta', text));
    if (section === 'Checks') {
      const checks = lastChecks(s.items, pinned);
      const show = result => {
        const evidence = historicalChecks(s.items, result);
        if (evidence.note) meta((last === result ? label : 'Last checks') + ' · ' + evidence.note);
        add({key:result, version:result.version + (evidence.note ?? '')}, () =>
          Object.assign(verificationPanel(evidence), { open: true }));
      };
      if (!checks || checks !== last) {
        meta('None in this turn.');
        if (report?.verification || report?.verification_evidence?.reason) show(last);
      }
      if (checks) show(checks);
      else if (!pinned && s.offset) add(s.paging ?? '', () => earlierButton(s));
    } else {
      if (section === 'Activity' && s.sandbox) meta(s.sandbox);
      meta(label);
      const headerRows = rows.size;
      const changes = section === 'Changes';
      const paths = new Set();
      for (const tool of tools) {
        if (changes && !recordedDiff(tool)) continue;
        if (changes) for (const file of editFiles(recordedDiff(tool))) paths.add(file.path);
        add(tool, () => renderTool(tool, id => state.api.inspection(s.id, id), changes));
      }
      if (changes) for (const file of report?.changed_files ?? []) {
        if (!paths.has(file.path)) {
          add(file, () => el('div', 'mono', file.path + ' · No inline diff'));
        }
      }
      if (rows.size === headerRows) meta('No ' + section.toLowerCase() + ' recorded for this turn.');
    }
    while (details.children.length > rows.size) details.lastChild.remove();
    if (saved) restoreToolDisclosures(tools, rows, saved);
    previous = {id:s.id, items:s.items, length:s.items.length, version:s.historyVersion, paging:s.paging, rows, tools};
  }
  tabs.addEventListener('click', event => {
    if (event.target.matches('button')) showSection(event.target.textContent);
  });
  $('context-open').addEventListener('click', () => showSection(section, null));
  dom.ctxMeter.addEventListener('click', toggleContext);
  panels.dialog.addEventListener('close', () => {
    if (inContext()) return;
    previous = pinned = null;
    details.replaceChildren();
  });

  const rewind = new RewindDialog($('rewind'), {
    api: () => state.api,
    loadSession: async (id) => {
      if (state.session?.id !== id) throw new ApiError(409, 'checkpoint_changed');
      if (!(await ensureLive())) throw new ApiError(409, state.waitCode ?? 'resume_required');
    },
    changed: schedule,
    restored: async (id, mode, active, child, prompt) => {
      drafts.offer(child ?? id, prompt, state.session?.id);
      resizeMessageInput(dom.message);
      if (mode === 'fork') {
        const generation = state.selectGeneration;
        await refreshSessions().catch(() => {});
        if (active && state.session?.id === id && generation === state.selectGeneration && !state.settings && !state.library) {
          select(child).catch(() => setConn(`Fork created. Open session ${child} from All sessions.`));
          focusConsole(() => dom.message.focus({ preventScroll: true }));
        }
        return;
      }
      refreshSessions().catch(() => {});
      if (state.session?.id !== id) return;
      state.followTail = true;
      if (active) focusConsole(() => dom.message.focus({ preventScroll: true }));
      flashHint(mode === 'conversation' ? 'Rewound conversation' : mode === 'code' ? 'Restored files' : 'Rewound files and conversation');
      schedule();
    },
  });

  function openCheckpoint(mode) {
    const s = state.session;
    if (!s) return;
    panels.close();
    rewind.open(s.id, sessionTitle(state.sessions.find(row => row.id === s.id) ?? { id: s.id }), mode);
  }

  const openRewind = () => openCheckpoint('conversation');
  const openFork = () => openCheckpoint('fork');

  const replies = drafts.replies;
  const queuedReplies = replyQueue({
    state, list: $('replies'), drafts, blocked: id => rewind.flow.blocked(id), schedule,
    confirm: confirmInPage, refresh: () => refreshSessions().catch(() => {}), hint: flashHint,
  });

  const workMode = createWorkMode({
    $, state, refresh: refreshSessions, hint: flashHint, blocked: id => rewind.flow.blocked(id),
  });
  const rename = createRename({ $, state, refresh: refreshSessions, hint: flashHint, schedule });
  let lastSubmission = null;
  function renderConsole(s, summary, queued, requests) {
    find.sync();
    rewind.sync(state.settings || state.library ? null : s?.id);
    const rewindBlocked = rewind.flow.blocked(s?.id);
    const checkingFork = rewindBlocked && rewind.flow.state(s.id).mode === 'fork';
    dom.chatMenu.hidden = !s || state.settings || state.library;
    dom.exportRow.hidden = !s;
    dom.forkOpen.hidden = !s || (rewindBlocked && !checkingFork);
    dom.forkOpen.textContent = checkingFork ? 'Check fork…' : 'Fork…';
    dom.rewindOpen.hidden = !s || checkingFork;
    dom.rewindOpen.textContent = rewindBlocked ? 'Check rewind…' : 'Rewind…';
    dom.rewindCheck.textContent = checkingFork ? 'Check fork' : 'Check rewind';
    const parent = summary?.forked_from;
    dom.forkParent.hidden = !parent;
    if (parent) dom.forkParent.textContent = `Open parent · ${parent}`;
    showSessionAutonomy();
    workMode.render();
    rename.render();
    if (state.resetTranscript) {
      dom.transcript.replaceChildren();
      state.cache.clear();
      state.resetTranscript = false;
    }
    let tailOnly = false;
    if (queued && !s.items.length) {
      const key = JSON.stringify([queued.queue_id, queued.text, queued.goal]);
      if (key !== state.queuePreviewKey) {
        state.queuePreviewKey = key;
        state.cache.clear();
        const preview = el('section', 'queue-preview');
        preview.append(el('h2','label',queued.goal ? 'Queued goal' : 'Queued request'), el('p','',queued.text));
        if (queued.text_truncated) preview.append(el('p','meta','Preview shortened. The server keeps the complete request.'));
        dom.transcript.replaceChildren(preview);
      }
    } else if (s) {
      state.queuePreviewKey = '';
      tailOnly = renderTranscript(dom.transcript, s, state.cache,
        (id) => state.api.inspection(s.id, id), (node, images) => transcriptImages.mount(node, s.id, images), requests, !state.planning);
      if (state.toolDisclosures) {
        const saved = state.toolDisclosures;
        state.toolDisclosures = null;
        if (saved.id === s.id && saved.runId === s.runId) restoreToolDisclosures(s.items, state.cache, saved.rows);
      }
    } else {
      state.queuePreviewKey = '';
      state.cache.clear();
      dom.transcript.replaceChildren(el('div', 'empty', 'Pick a session or start a new one.'));
    }
    const pending = s?.pending ?? [];
    renderChecks(s);
    const unread = state.updates.observe(s?.items ?? [], pending, state.followTail, tailOnly);
    dom.jumpLatest.hidden = !s || state.followTail;
    dom.jumpLatest.textContent = unread ? `${unread} new · Jump to latest ↓` : 'Jump to latest ↓';
    dom.jumpLatest.setAttribute('aria-label', unread ? 'Jump to latest, ' + plural(unread, 'new update') : 'Jump to latest');
    const pendingKey = JSON.stringify([s?.id, s?.runId, state.readOnly, pending.map(p => p.request_id)]);
    if (pendingKey !== state.pendingKey) {
      state.pendingKey = pendingKey;
      deck.render(state.readOnly ? [] : pending, answer, s?.id, s?.runId, state.responses);
    }
    const running = isRunning(s);
    const compacting = isCompacting(s);
    const busy = running || compacting;
    // The open card conveys the question. Observers have no card to read.
    const task = compacting ? 'Compacting the conversation' : !running ? ''
      : !pending.length ? activityText(summary, s) : state.readOnly ? 'Waiting for a response' : '';
    const start = running && summary?.working && summary.run_started_at_ms;
    const activityKey = JSON.stringify([start, task]);
    if (state.activityKey !== activityKey) {
      state.activityKey = activityKey;
      dom.statusLine.replaceChildren();
      if (start) dom.statusLine.append(runClock(start));
      if (task) dom.statusLine.append(el('span', '', task));
      dom.statusLine.title = task;
    }
    dom.runSummary.hidden = !s || state.settings || state.library;
    if (!dom.runSummary.hidden) {
      const { status, detail } = runSummary(s, state, queued);
      dom.runState.textContent = status;
      dom.runState.dataset.state = s.goal?.state ?? s.state;
      dom.runProgress.textContent = detail;
      dom.runSummary.title = [status, detail].filter(Boolean).join(' · ');
    }
    dom.message.placeholder = running ? 'Queue a reply…' : compacting ? 'Wait until the conversation is compacted…'
      : s?.mode === 'planning' ? 'Plan, @file, /command' : 'Reply, @file, /command';
    if (state.confirmStop && (state.confirmStop !== s?.runId || !running || state.settings ||
        state.library || state.link === 'reconnecting')) dom.confirm.close();
    const offline = state.link === 'reconnecting';
    dom.linkBar.hidden = state.link === 'live' || !state.linkShown;
    dom.linkBar.className = `link-bar ${state.link}`;
    dom.linkBar.textContent = state.link === 'reconnecting' ? 'Reconnecting…' : 'Updated from server';
    const wait = rewindBlocked ? { text: rewind.flow.notice(s.id), canMove: false }
      : queued ? {text: `${queued.state === 'held' ? holdReason(queued.reason) : 'Queued on the server. It starts when a slot is free.'} Manage this start from Mission control.`, canMove:false}
      : s && state.readOnly ? waitNotice(state.waitCode)
      : s && !running && summary?.worktree?.combined ? combinedNotice(summary.worktree.checks) : null;
    dom.waitBar.hidden = !wait;
    dom.rewindCheck.hidden = !rewindBlocked;
    if (wait) {
      dom.waitText.textContent = wait.text;
      dom.reviewCombined.hidden = !wait.combined;
      dom.continueWorktree.hidden = !wait.canMove;
      dom.continueWorktree.disabled = state.movingToWorktree;
      dom.continueWorktree.textContent = state.movingToWorktree ? 'Moving…' : 'Continue in a worktree';
    }
    renderRecovery(s, wait?.combined);
    dom.approval.inert = offline;
    dom.stop.hidden = !running || state.readOnly;
    dom.stop.disabled = s?.stopping || offline;
    const stopLabel = s?.stopping ? 'Stopping…' : 'Stop';
    if (dom.stop.textContent !== stopLabel) dom.stop.textContent = stopLabel;
    transcriptImages.sweep();
    const images = imageDrafts.list(s?.id);
    const imagePolicy = attachmentPolicy(images, s?.supportsImages);
    renderImageDrafts(dom.imageDrafts, images, key => {
      imageDrafts.remove(s.id, [key]); state.imageErrors.delete(s.id);
    });
    const imageNote = state.imageErrors.get(s?.id) || imagePolicy;
    dom.attachmentNote.hidden = !imageNote;
    if (dom.attachmentNote.textContent !== imageNote) dom.attachmentNote.textContent = imageNote || '';
    dom.attach.disabled = !s || state.readOnly;
    queuedReplies.render(s?.id);
    dom.send.disabled = !canSendMessage({ selected: !!s, text: dom.message.value,
      images: images.length, imagesReady: !imagePolicy,
      readOnly: state.readOnly || rewindBlocked || compacting,
      offline, sending: state.sending.has(s?.id), stopping: s?.stopping });
    const sending = state.sending.has(s?.id);
    const cooling = !!lastSubmission && lastSubmission.id === s?.id && Date.now() - lastSubmission.at < 650;
    const interrupted = busy && (dom.send.disabled || s?.stopping) && !sending;
    dom.send.hidden = interrupted && !state.readOnly;
    dom.stop.hidden = !interrupted || state.readOnly;
    dom.send.disabled ||= cooling && !running;
    // The arrow never changes size; its name says what it does right now.
    const sendLabel = sending ? 'Sending…' : running ? 'Queue' : cooling ? lastSubmission.label : 'Send';
    if (dom.send.textContent !== sendLabel) {
      dom.send.textContent = sendLabel;
      dom.send.title = running ? 'Queue for the next turn (Enter)' : 'Enter to send · Shift+Enter for a new line';
    }
    dom.message.disabled = !s || state.readOnly;
    resizeMessageInput(dom.message);
    drafts.restoreScroll();
    if (!state.hintLocked) {
      const waiting = running && !s.stopping && s.goal?.state === 'active' ? pendingFollowups(s) : 0;
      const hint = waiting ? `${waiting} queued` : '';
      if (dom.hint.textContent !== hint) dom.hint.textContent = dom.hint.title = hint;
    }
    renderModelPicker(s, summary, busy);
    // Rebuild the side panels only when what they show changed, so streaming
    // does not churn their DOM (and screen readers) on every frame.
    const contextKey = s
      ? JSON.stringify([s.id, s.state, s.goal, s.goalElapsedMs, s.todos, [...s.files], !!s.offset, !!summary?.worktree])
      : '';
    if (contextKey !== state.contextKey) {
      state.contextKey = contextKey;
      renderContext(dom, s, { goal: goalAction, editGoal, startWorking, review: reviewFromPanel }, { worktree: !!summary?.worktree });
    }
    renderDetails(s);
    const shown = inContext() && section === 'Context';
    context.renderMeter(panels.state.context ? s : null, shown, summary, state.models?.groups);
    context.render(s, { visible: shown, readOnly: state.readOnly || rewindBlocked || offline });
    syncGoalTimer(s);
    // Prompt cards shrink the transcript too: re-pin
    // after every layout change, not only when items were added.
    if (s && state.followTail && dom.conversation.clientHeight) {
      dom.conversation.scrollTop = dom.conversation.scrollHeight;
    }
    return rewindBlocked;
  }

  /** Polls the goal clock while a goal run is live; events only mark state changes. */
  function syncGoalTimer(s) {
    const want = !!s && s.goal?.state === 'active' && isRunning(s) && !state.readOnly;
    if (want && !state.goalTimer) {
      const id = s.id;
      state.goalTimer = setInterval(async () => {
        if (document.hidden || state.session?.id !== id) return;
        try {
          const current = await state.api.goalStatus(id);
          if (state.session?.id === id) {
            state.session.goalElapsedMs = current.elapsed_ms ?? null;
            schedule();
          }
        } catch {
          // The next tick retries; the clock is informational.
        }
      }, 5000);
    } else if (!want && state.goalTimer) {
      clearInterval(state.goalTimer);
      state.goalTimer = undefined;
    }
  }

  function focusConsole(action) {
    if (!state.session || state.settings || state.library) return;
    const id = state.session.id;
    state.reviewing = false;
    state.planning = false;
    schedule();
    requestAnimationFrame(() => {
      if (state.session?.id === id && !state.settings && !state.library && !state.reviewing && !state.planning) action();
    });
  }

  function editGoal() {
    focusConsole(() => {
      dom.goalEditor.hidden = false;
      dom.goalError.textContent = '';
      dom.goalObjective.value = state.session?.goal?.objective ?? '';
      panels.open('context');
      showSection('Activity', null);
      dom.goalObjective.focus();
    });
  }

  function finishGoalEditing() {
    const ownedFocus = dom.goalEditor.contains(document.activeElement);
    dom.goalEditor.hidden = true;
    if (!ownedFocus) return;
    if (panels.isOpen) panels.focus();
    else dom.goal.querySelector('button')?.focus({ preventScroll: true });
  }

  async function saveGoal() {
    const s = state.session;
    const objective = dom.goalObjective.value.trim();
    if (!s || !objective) return;
    dom.goalError.textContent = '';
    try {
      if (!(await ensureLive())) return;
      await state.api.goal(s.id, 'set', objective);
      if (state.session?.id === s.id) finishGoalEditing();
    } catch (e) {
      dom.goalError.textContent = `Goal not set: ${e.code ?? e.message}`;
    }
  }

  async function startWorking() {
    const s = state.session;
    if (!s?.goal || state.readOnly) return;
    try {
      if (!(await ensureLive())) return;
      await state.api.message(s.id, 'Start working on the current goal.');
    } catch (e) {
      flashHint(e.code === 'message_conflict' ? 'Agent is busy — stop it or wait' : `Not started: ${e.code ?? e.message}`);
    }
  }

  /**
   * Opens a session.
   *
   * A session the server has loaded (running, waiting on you, or just used)
   * is resumed and streamed. An idle session that is not loaded opens from its
   * stored transcript instead, without a runtime: loading one costs a runtime
   * build and can unload whichever session holds the checkout, which made
   * browsing sessions slow and knocked other views into reconnecting. It is
   * loaded the moment it is needed (`ensureLive`): a message, a goal change.
   *
   * Every await re-checks that this is still the selection, so clicking
   * through sessions quickly never leaves a stale stream behind.
   * @param {number} id
   * @param {{live?: boolean}} [options] live: load it now (new agents, reattach)
   */
  async function select(id, { live = false, starting = false } = {}) {
    switchDraft(id);
    state.settings = false;
    state.library = false;
    state.libraryOpenGeneration += 1;
    const generation = ++state.selectGeneration;
    state.stream?.abort();
    state.stream = null;
    state.session = emptySession(id);
    state.followTail = true;
    state.updates.reset();
    state.resetTranscript = false;
    state.sessionAutonomy = null;
    if (!starting) refreshAutonomy();
    state.readOnly = starting;
    state.waitCode = null;
    state.dormant = false;
    state.reviewing = false;
    state.planning = false;
    dom.goalEditor.hidden = true;
    state.pendingKey = null;
    state.cache.clear();
    state.queuePreviewKey = '';
    dom.transcript.replaceChildren();
    schedule();
    if (starting) return;
    const summary = state.sessions.find((x) => x.id === id);
    const queued = state.queue.some(entry => entry.id === id);
    if (!queued && (live || !summary || hasRuntime(summary))) return attach(id, generation);

    const tail = await state.api.sessionTail(id);
    if (!current(generation)) return;
    state.session = applySnapshot(state.session, tail);
    state.dormant = true;
    if (queued) { state.readOnly = true; state.waitCode = 'start_queued'; }
    schedule();
  }

  /** True while `generation` is still the open selection. */
  function current(generation) {
    return generation === state.selectGeneration;
  }

  /** Resumes `id` and streams it; read-only when the server has no room. */
  async function attach(id, generation) {
    try {
      await state.api.resume(id);
    } catch (e) {
      if (!current(generation)) return;
      if (!(e instanceof ApiError) || e.status !== 409) throw e;
      const tail = await state.api.sessionTail(id);
      if (!current(generation)) return;
      state.readOnly = true;
      state.waitCode = e.code;
      state.dormant = false;
      state.session = applySnapshot(state.session ?? emptySession(id), tail);
      schedule();
      return;
    }
    if (!current(generation)) return;
    state.readOnly = false;
    state.waitCode = null;
    state.dormant = false;
    stream(id);
  }

  /**
   * Moves the open session, which waits for the busy checkout, into its own
   * worktree: a snapshot of the checkout as it is now. Only on the user's
   * click; a session is never moved silently (BACKLOG #1).
   */
  async function continueInWorktree() {
    const s = state.session;
    if (!s || state.waitCode !== 'slot_busy' || state.movingToWorktree) return;
    const generation = state.selectGeneration;
    state.movingToWorktree = true;
    schedule();
    try {
      await state.api.resume(s.id, { isolation: 'worktree' });
      if (!current(generation)) return;
      state.readOnly = false;
      state.waitCode = null;
      state.dormant = false;
      setConn('');
      stream(s.id);
      await refreshSessions();
      dom.message.focus();
    } catch (e) {
      if (!current(generation)) return;
      const why = {
        worktree_unavailable: 'this workspace cannot make a worktree (not a trusted Git repository?)',
        agents_busy: 'every agent slot is working',
      };
      setConn(`Not moved — ${why[e.code] ?? e.code ?? e.message}`);
    } finally {
      state.movingToWorktree = false;
      schedule();
    }
  }

  /**
   * Loads the open session if it was opened from storage. Returns false when
   * it could not be loaded (the server has no room: it is then read-only).
   */
  async function ensureLive() {
    const s = state.session;
    if (rewind.flow.blocked(s?.id)) return false;
    if (s && state.queue.some(entry => entry.id === s.id)) return false;
    if (!s || !state.dormant) return !!s && !state.readOnly;
    await attach(s.id, state.selectGeneration);
    return state.session?.id === s.id && !state.dormant && !state.readOnly;
  }

  async function stream(id) {
    // Two actions can load a stored chat at the same time. Following it twice
    // would show every event twice.
    state.stream?.abort();
    const controller = new AbortController();
    state.stream = controller;
    let lastEventId = null;
    let delay = 500;
    let snapshots = 0;
    while (!controller.signal.aborted) {
      try {
        const body = await state.api.events(id, { lastEventId, signal: controller.signal });
        setConn('');
        if (state.link === 'reconnecting') setLink('live');
        delay = 500;
        for await (const message of readEvents(body)) {
          if (controller.signal.aborted || state.session?.id !== id) return;
          if (message.id) lastEventId = message.id;
          const data = JSON.parse(message.data);
          if (message.event === 'snapshot') {
            const scroll = dom.conversation.scrollTop;
            const previous = state.session;
            state.toolDisclosures = previous ? {id:previous.id,runId:previous.runId,
              rows:captureToolDisclosures(previous.items,state.cache)} : null;
            state.session = applySnapshot(state.session ?? emptySession(id), data);
            state.updates.reset(state.session.items, state.session.pending);
            state.resetTranscript = true;
            state.pendingKey = null;
            // A second snapshot on one stream is a resync: say so briefly and
            // keep the reader where they were.
            if (snapshots++ > 0) {
              setLink('updated');
              const snapshot = state.session;
              requestAnimationFrame(() => {
                // A deferred resync must not move a different session, or pull
                // a reader who was following back to the snapshot's old height.
                if (state.session !== snapshot || !dom.conversation.clientHeight) return;
                dom.conversation.scrollTop = state.followTail ? dom.conversation.scrollHeight : scroll;
              });
            }
          } else if (message.event === 'event') {
            applyEvent(state.session, data);
            if (state.session.needsSnapshot) {
              lastEventId = null;
              break;
            }
            if (data.kind === 'lifecycle') refreshSessions().catch(() => {});
          } else if (message.event === 'reset') {
            // The cursor cannot continue: reconnect without it for a fresh snapshot.
            lastEventId = null;
            if (data.resync_required) break;
          }
          schedule();
        }
      } catch (e) {
        if (controller.signal.aborted) return;
        if (e instanceof ApiError && (e.status === 401 || e.status === 403)) {
          // After sleep the server may need a moment to renew the sign-in.
          setConn('Signed out. Retrying…');
        }
        if (e instanceof ApiError && e.code === 'resume_required') {
          // Another agent took the checkout, so the server put this idle chat
          // away. Keep it readable; the next message loads it again.
          const tail = await state.api.sessionTail(id).catch(() => null);
          if (controller.signal.aborted) return;
          if (tail) {
            state.session = applySnapshot(state.session, tail);
            state.updates.reset(state.session.items, state.session.pending);
            state.resetTranscript = true;
            state.pendingKey = null;
            state.dormant = true;
            state.stream = null;
            setLink('live');
            return;
          }
        }
      }
      if (controller.signal.aborted) return;
      setLink('reconnecting');
      await new Promise((resolve) => setTimeout(resolve, delay));
      delay = Math.min(delay * 2, 5000);
    }
  }

  /** @param {'live'|'reconnecting'|'updated'} link */
  function setLink(link) {
    if (link !== 'reconnecting' || state.link !== 'reconnecting') clearTimeout(state.linkTimer);
    if (link === 'reconnecting' && state.link !== 'reconnecting') {
      // Most reconnects take a moment. Only a longer one is worth a notice.
      state.linkShown = false;
      state.linkTimer = setTimeout(() => { state.linkShown = true; schedule(); }, 800);
    }
    if (link === 'updated' && !state.linkShown) link = 'live';
    state.link = link;
    if (link === 'updated') {
      state.linkTimer = setTimeout(() => setLink('live'), 2000);
    }
    schedule();
  }

  async function answer(request, value, id, run) {
    const s = state.session;
    if (!run || s?.id !== id || s.runId !== run || state.readOnly ||
        !s.pending.some(p => p.request_id === request.request_id)) throw new Error('Request expired');
    await state.api.answer(id, request.request_id, run, value);
    if (state.session === s && s.runId === run) {
      recordAnswer(s, request.request_id, answeredLine(request, value), value.decision);
      schedule();
    }
  }

  function stop(run) {
    const s = state.session;
    if (!isCompacting(s)) return stopRun(state, confirmInPage, schedule, flashHint, run);
    return state.api.stopCompacting(s.id).catch(e => flashHint(`Stop failed: ${e.code ?? e.message}`));
  }

  /** A passing confirmation: in the composer when a session is open, else in the top bar. */
  function notice(text) {
    if (state.session) {
      flashHint(text);
      return;
    }
    setConn(text);
    setTimeout(() => {
      if (dom.conn.textContent === text) setConn('');
    }, 6000);
  }
  let hintTimer;
  /** Shows a composer message that the render loop leaves alone for a while. */
  function flashHint(text) {
    clearTimeout(hintTimer);
    state.hintLocked = true;
    dom.hint.textContent = dom.hint.title = text;
    dom.hint.classList.add('flash');
    hintTimer = setTimeout(() => {
      state.hintLocked = false;
      dom.hint.classList.remove('flash');
      schedule();
    }, 4000);
  }

  /** Compacting needs the loaded chat; how it went shows in the chat. */
  async function compactChat() {
    const s = state.session;
    if (!s) return;
    try {
      if (await ensureLive()) await state.api.editContext(s.id, 'compact');
    } catch (e) {
      flashHint(e.code === 'session_busy' ? 'Compact after the run finishes' : `Not compacted: ${e.code ?? e.message}`);
    }
  }

  async function goalAction(action) {
    if (!state.session) return;
    try {
      if (!(await ensureLive())) return;
      await state.api.goal(state.session.id, action);
    } catch (e) {
      setConn(`Goal ${action} failed: ${e.code ?? e.message}`);
    }
  }

  function askAside(question = '') {
    const id = state.session?.id;
    if (!id || state.readOnly) return;
    openSideQuestion({
      question,
      ask: async (text, signal) => {
        if (!(await ensureLive())) throw new ApiError(409, state.waitCode ?? 'session_not_loaded');
        return state.api.askAside(id, text, signal);
      },
      returnTo: () => dom.message.focus(),
    });
  }

  // A mistyped command would reach the model as a paid message.
  let heldCommand = null;

  async function send() {
    const s = state.session;
    const text = dom.message.value.trim();
    const images = [...imageDrafts.list(s?.id)];
    const aside = s && !state.readOnly && !images.length ? sideQuestion(text) : null;
    if (aside !== null) {
      drafts.sent(s.id, drafts.capture(s.id), s.id);
      resizeMessageInput(dom.message);
      return askAside(aside);
    }
    if (!canSendMessage({ selected: !!s, text, images: images.length,
      imagesReady: !attachmentPolicy(images, s?.supportsImages), readOnly: state.readOnly || rewind.flow.blocked(s?.id),
      offline: state.link === 'reconnecting', sending: state.sending.has(s?.id), stopping: s?.stopping })) return;
    const stray = images.length ? null : strayCommand(text, commands());
    if (stray && heldCommand !== s.id + text) {
      heldCommand = s.id + text;
      return flashHint(stray);
    }
    heldCommand = null;
    const submitted = drafts.capture(s.id);
    state.sending.add(s.id);
    dom.send.disabled = true;
    schedule();
    try {
      let receipt;
      if ((isRunning(s) || replies.has(s.id)) && s.goal?.state !== 'active') {
        const q = replies.get(s.id) ?? {run:s.runId, items:[]};
        if (q.paused) return flashHint('Send or remove paused replies first');
        if (q.items.length >= 10) return flashHint('Queue full');
        q.items.push({text, images});
        replies.set(s.id, q);
        receipt = {state:'queued'};
      } else {
        if (!(await ensureLive())) return;
        receipt = await state.api.message(s.id, text, null, images);
      }
      if (receipt?.state === 'interrupted') {
        if (state.session?.id === s.id) flashHint('Not delivered — the run ended. Your draft is kept.');
        return;
      }
      lastSubmission = { id: s.id, at: Date.now(), label: receipt?.state === 'queued' ? 'Queued' : 'Sent' };
      setTimeout(schedule, 650);
      imageDrafts.remove(s.id, images.map(image => image.key));
      state.imageErrors.delete(s.id);
      if (drafts.sent(s.id, submitted, state.session?.id)) {
        resizeMessageInput(dom.message);
        state.followTail = true;
      }
    } catch (e) {
      if (state.session?.id === s.id) {
        flashHint(e.code === 'message_conflict' ? 'Agent is busy — stop it or wait' : `Not sent: ${["invalid_images", "image_model_unsupported", "image_queue_full"].includes(e.code) ? e.detail ?? e.code : e.code ?? e.message}`);
      } else {
        setConn(`Message to session ${s.id} not sent: ${e.code ?? e.message}`);
      }
    } finally {
      state.sending.delete(s.id);
      schedule();
    }
  }

  function retryPolicy(s, target) {
    const attempt = state.retries.get(s?.id);
    return { target, running: isRunning(s), pending: s?.pending.length ?? 0,
      readOnly: state.readOnly || rewind.flow.blocked(s?.id), offline: state.link === 'reconnecting',
      sending: state.sending.has(s?.id) || !!replies.get(s?.id)?.interrupt, stopping: s?.stopping,
      accepted: !!attempt && attempt.token === target?.token && attempt.accepted };
  }

  const resume = el('div', 'wait-bar');
  resume.id = 'resume-turn';
  const recap = el('span');
  const again = button('Resume', retryFailedRun);
  resume.append(recap, again);
  resume.hidden = true;
  dom.waitBar.before(resume);

  /** Recovery lives on the latest turn; historical errors have no actions. */
  function renderRecovery(s, combined) {
    const target = retryTarget(s);
    resume.hidden = !target || !!target.key || !!replies.get(s?.id)?.interrupt;
    const saved = target && state.retries.get(s.id);
    const attempt = saved && saved.token === target.token ? saved : null;
    if (!resume.hidden) {
      again.textContent = target.interrupted ? 'Resume' : 'Retry';
      const text = attempt?.message || (target.interrupted
        ? 'Stopped before it finished. Resume goes on with: ' + target.summary.replace(/^Next · /, '') : target.summary);
      // A repeated request can be long. Never shorten a recovery error.
      recap.classList.toggle('excerpt', target.interrupted && !attempt?.message);
      if (recap.textContent !== text) recap.textContent = text;
      again.disabled = !canRetryRun(retryPolicy(s, target));
    }
    // A generic retry can sit beside review. Keep instructions, next
    // steps, recovery failures and interrupted requests in their own row.
    const share = combined && !resume.hidden && target.generic && !attempt?.message;
    const parent = share ? dom.waitBar : resume;
    if (again.parentNode !== parent) parent.append(again);
    if (share) resume.hidden = true;
    const card = target?.key ? state.cache.get(target.key)?.node : null;
    const button = card?.querySelector('.retry-run');
    if (state.retryButton && state.retryButton !== button) {
      state.retryButton.hidden = true;
      state.retryButton.parentNode?.querySelector('.repair')?.remove();
      state.retryButton.closest('.run-error')?.querySelector('.retry-note')?.setAttribute('hidden', '');
    }
    state.retryButton = button ?? null;
    if (!button) return;
    button.hidden = false;
    const sessionRow = () => state.sessions.find(row => row.id === s.id);
    let repair = button.parentNode.querySelector('.repair');
    if (!repair && sessionRow()?.provider_id) {
      repair = el('span','repair');
      const connect = el('button','link-button','Reconnect');
      connect.onclick = () => reconnect(sessionRow());
      const change = el('button','link-button','Switch model');
      change.onclick = pickModel;
      const test = el('button','link-button','Test connection');
      const status = el('span','meta');
      status.setAttribute('role','status');
      test.onclick = () => testConnection(state.api, sessionRow()?.provider_id, test, status);
      repair.append(test, connect, change, status);
      button.before(repair);
    }
    if (repair) repair.hidden = state.readOnly || !!state.switchingModel || isRunning(s);
    button.disabled = !canRetryRun(retryPolicy(s, target));
    const label = attempt?.accepted ? 'Retry requested' : state.sending.has(s.id) ? 'Retrying…' : 'Retry';
    if (button.textContent !== label) button.textContent = label;
    const note = card.querySelector('.retry-note');
    note.hidden = false;
    const message = attempt?.message || (state.readOnly ? 'This session is read-only.' : target.summary || 'Completed work is kept.');
    if (note.textContent !== message) note.textContent = message;
  }

  function checksReady(s) {
    return canRunChecks(s, { readOnly: state.readOnly || rewind.flow.blocked(s?.id), offline: state.link === 'reconnecting',
      busy: isRunning(s) || isCompacting(s) || state.sending.has(s?.id) || replies.has(s?.id) });
  }

  /** Buttons for one result, when it is the latest and the chat is free. */
  function checkActions(result) {
    const s = state.session;
    const offer = result && result === latestResult(s) && checksReady(s) && checkOffer(result.report);
    return offer ? checkButtons(offer, { run: runChecks, fix: fixChecks }) : null;
  }

  /** Only the latest result has actions; older cards stay a record. */
  function renderChecks(s) {
    const result = latestResult(s);
    const card = result && state.cache.get(result.key)?.node;
    // A reply may include its own review links. Target only the
    // persistent action row, never those links or the dynamic span.
    const shown = card && !card.hidden && checksReady(s) ? card.querySelector('div.check-actions') ?? card : null;
    if (state.checkActions?.parentNode && state.checkActions.parentNode === shown) return;
    state.checkActions?.remove();
    state.checkActions = shown && checkActions(result);
    if (state.checkActions) shown.append(state.checkActions);
  }

  async function runChecks(kind) {
    await startFromResult(id => state.api.runChecks(id, kind), e => checksError(e, kind));
  }

  async function fixChecks(failed) {
    if (await startFromResult(id => state.api.message(id, fixMessage(failed)),
      e => e.code === 'message_conflict' ? 'Agent is busy — stop it or wait' : `Not sent: ${e.code ?? e.message}`)) {
      focusConsole(() => dom.conversation.focus({ preventScroll: true }));
    }
  }

  /** Starts a run without touching the message the user is writing. */
  async function startFromResult(start, explain) {
    const s = state.session;
    if (!checksReady(s)) return false;
    state.sending.add(s.id);
    schedule();
    try {
      if (!(await ensureLive()) || state.session?.id !== s.id) return false;
      await start(s.id);
      if (state.session?.id === s.id) state.followTail = true;
      return true;
    } catch (e) {
      // Review covers the message box, where hints normally show.
      if (state.session?.id === s.id && !state.reviewing) flashHint(explain(e));
      else setConn(explain(e));
      return false;
    } finally {
      state.sending.delete(s.id);
      schedule();
    }
  }

  // Inbox and chat can check the same request after a lost response.
  // An interrupted receipt still acknowledges it. Never send it again.
  function recoveryAttempt(id, target) {
    const saved = state.retries.get(id);
    if (saved?.token === target.token) return saved;
    const attempt = { token: target.token, request: requestId(), accepted: false };
    state.retries.set(id, attempt);
    return attempt;
  }

  async function submitRecovery(id, target, attempt) {
    if (!attempt.accepted) {
      const text = target.interrupted ? RETRY_MESSAGE.replace('failed run', 'interrupted run') : RETRY_MESSAGE;
      const receipt = await state.api.retry(id, text, attempt.request, target.runId);
      attempt.accepted = true;
      attempt.message = receipt.state === 'interrupted'
        ? 'Retry interrupted. Review the chat before continuing.'
        : 'Recovery requested. Completed work is kept.';
    }
    return attempt.message;
  }

  // The inbox may be looking at a different chat. Use its own snapshot and
  // request identity, without selecting the chat or replacing its draft.
  async function recoverRow(row) {
    const id = row.id;
    const api = state.api;
    const stale = 'This run changed. Open the chat to check its latest state.';
    if (state.sending.has(id) || rewind.flow.blocked(id) || replies.get(id)?.interrupt) return 'This chat is busy.';
    state.sending.add(id);
    schedule();
    try {
      await refreshSessions();
      const latest = state.sessions.find(s => s.id === id);
      if (state.api !== api || !latest || latest.working || latest.pending_interactions ||
          latest.completion_status !== row.completion_status || latest.task_ended_at_ms !== row.task_ended_at_ms ||
          latest.last_finished?.run_id !== row.last_finished?.run_id || state.queue.some(q => q.id === id)) return stale;
      if (!latest.loaded) await api.resume(id);
      const session = applySnapshot(emptySession(id), await api.sessionTail(id));
      const target = retryTarget(session);
      if (!target || target.runId !== (row.last_finished?.run_id ?? null) ||
          session.pending.length || !!target.interrupted !== (row.completion_status === 'interrupted') ||
          state.api !== api || rewind.flow.blocked(id)) return stale;
      return await submitRecovery(id, target, recoveryAttempt(id, target));
    } catch (e) {
      if (e.code === 'message_conflict') return stale;
      if (e.status === 409) return 'This workspace is busy. Open the chat for options.';
      return 'Recovery not confirmed. Retry to check the same request.';
    } finally {
      state.sending.delete(id);
      schedule();
    }
  }

  async function retryFailedRun() {
    const s = state.session;
    const target = retryTarget(s);
    if (!canRetryRun(retryPolicy(s, target))) return;
    const attempt = recoveryAttempt(s.id, target);
    state.sending.add(s.id);
    attempt.message = '';
    schedule();
    try {
      if (!(await ensureLive())) return;
      const current = retryTarget(state.session);
      if (state.session?.id !== s.id || current?.token !== target.token
        || !canRetryRun({ ...retryPolicy(state.session, current), sending: false })) {
        attempt.message = 'The session changed. Check its latest state before retrying.';
        return;
      }
      await submitRecovery(s.id, current, attempt);
      if (state.session?.id === s.id) {
        state.followTail = true;
        dom.message.focus({ preventScroll: true });
      }
    } catch (e) {
      attempt.message = e.code === 'message_conflict'
        ? 'The session changed or is busy. Check its latest state before retrying.'
        : `Retry not confirmed: ${e.code ?? e.message}. Try again to check the same request.`;
    } finally {
      state.sending.delete(s.id);
      schedule();
    }
  }

  /** Keep an unsent message attached to the session where it was written. */
  function switchDraft(id) {
    if (id !== state.session?.id) dom.finished.open = false;
    drafts.switchTo(state.session?.id, id);
    state.hintLocked = false;
    dom.hint.classList.remove('flash');
    resizeMessageInput(dom.message);
  }

  // ------------------------------------------------------------ models

  async function refreshModels() {
    try {
      state.models = await state.api.models();
    } catch {
      state.models = null;
    }
    dom.newHeading.textContent = state.models?.groups.length === 0
      ? 'Connect a provider to start chatting' : 'What are we working on?';
    mission.setModels(state.models);
    state.modelKey = '';
    schedule();
  }

  /** The open session's model; switching needs it idle and owned here. */
  function renderModelPicker(s, summary, busy) {
    // The choice shows at once; a refusal puts the saved model back.
    if (summary && state.switchingModel?.id === s?.id) summary = { ...summary, ...state.switchingModel.selection, model_choice: null };
    const show = !!s && !!state.models && !!summary?.model;
    const locked = !show || busy || state.readOnly || rewind.flow.blocked(s?.id) || s?.stopping || state.switchingModel || state.link !== 'live';
    const key = JSON.stringify([show, locked, s?.id, summary?.provider_id, summary?.model, summary?.model_choice, summary?.reasoning, !!state.models]);
    if (key === state.modelKey) return;
    state.modelKey = key;
    dom.modelWrap.hidden = !show;
    if (!show) return;
    dom.model.classList.toggle('needs-provider', !state.models.groups.length);
    dom.model.textContent = state.models.groups.length
      ? [modelLabel(sessionSelection(summary)?.model ?? summary.model), effortLabel(summary.reasoning)].filter(Boolean).join(' · ')
      : 'Connect provider';
    dom.model.disabled = locked;
    dom.model.setAttribute('aria-label', 'Model · ' + dom.model.textContent);
    dom.model.title = `${summary.provider_id} · ${summary.model}`;
    dom.modelWrap.title = state.queue.some(entry => entry.id === s.id)
      ? 'Remove this start from the queue before changing its model'
      : state.readOnly
      ? 'Read-only here: the model is changed where the session runs'
      : busy || s?.stopping
        ? 'Switch after the run finishes'
        : summary.model;
  }

  const switchModel = (providerId, model, reload = false, reasoning = null, size) => changeModel(state, {
    refresh: refreshSessions, select, ensureLive, detachStream, schedule, hint: flashHint, reopen: stream,
    blocked: id => rewind.flow.blocked(id),
  }, { provider_id: providerId, model, ...(reasoning ? { reasoning } : {}), ...(size == null ? {} : { context_size: size }) }, reload)
    .then(() => { if (size != null) return refreshModels(); });

  /**
   * Ends the open session's stream on purpose before an action that unloads
   * it (landing, new credentials), so the server closing it is not mistaken
   * for a lost connection and "Reconnecting…" never shows (BACKLOG #9).
   * @returns {boolean} true when it was the open, idle session's stream
   */
  function detachStream(id) {
    if (state.session?.id !== id || !state.stream || isRunning(state.session)) return false;
    state.stream.abort();
    state.stream = null;
    return true;
  }

  /** Shows the server's approval level; levels above the operator's saved
   * one are never offered (the server refuses them too). */
  function renderAutonomy(info) {
    state.autonomy = info;
    mission.setAutonomy(info);
    showSessionAutonomy();
    schedule();
  }

  /** The header's knob always belongs to the selected agent. */
  function showSessionAutonomy() {
    const info = state.sessionAutonomy;
    if (!info || state.session?.id !== info.session_id || state.settings || state.library) {
      dom.modeWrap.hidden = true;
      return;
    }
    const key = JSON.stringify(info);
    if (dom.modeWrap.dataset.policyKey !== key) {
      dom.modeWrap.dataset.policyKey = key;
      dom.mode.replaceChildren(...info.levels.map(approvalOption));
      dom.mode.value = info.level;
      const current = info.levels.find((level) => level.id === info.level);
      dom.modeWrap.title = info.levels.length < 2
        ? 'Only Ask is allowed. Raise it with /mode in the terminal.'
        : `${current?.summary ?? ''} · this agent only · up to ${MODE_LABELS[info.ceiling] ?? info.ceiling}, the level saved in bonsai`;
      dom.modeWrap.dataset.level = info.level;
    }
    dom.mode.disabled = info.levels.length < 2 || state.readOnly || rewind.flow.blocked(state.session?.id) || state.changingAutonomy;
    dom.modeWrap.hidden = false;
  }

  async function refreshAutonomy() {
    if (!state.api) return;
    const selected = state.session?.id;
    const generation = state.selectGeneration;
    try {
      renderAutonomy(await state.api.autonomy());
    } catch {
      // Unknown level: queued agents hold until it is known again.
      renderAutonomy(null);
    }
    if (selected == null) return;
    try {
      const info = await state.api.autonomy(selected);
      if (state.session?.id !== selected || !current(generation)) return;
      state.sessionAutonomy = info;
    } catch {
      if (state.session?.id !== selected || !current(generation)) return;
      state.sessionAutonomy = null;
    }
    showSessionAutonomy();
  }

  function changeAutonomy() {
    return setAutonomyLevel(dom.mode.value);
  }

  /** @param {string} wanted */
  async function setAutonomyLevel(wanted) {
    const selected = state.session?.id;
    if (!selected || !state.sessionAutonomy) return;
    const previous = dom.modeWrap.dataset.level ?? 'ask';
    if (wanted === previous) return;
    if (wanted === 'yolo' && !(await confirmInPage('Switch to yolo?', 'Yolo removes every guardrail: no prompts, no project confinement, no destructive-command floor.', 'Use yolo'))) {
      dom.mode.value = previous;
      return;
    }
    if (state.session?.id !== selected) return;
    state.changingAutonomy = true;
    showSessionAutonomy();
    try {
      if (!(await ensureLive()) || state.session?.id !== selected) return;
      const info = await state.api.setAutonomy(wanted, selected);
      if (state.session?.id === selected) state.sessionAutonomy = info;
      refreshSessions().catch(() => {});
    } catch (e) {
      if (state.session?.id === selected) setConn(e.code === 'above_operator_level' ? 'That level is above the one saved in bonsai' : `Mode not changed: ${e.code ?? e.message}`);
    } finally {
      state.changingAutonomy = false;
      if (state.session?.id === selected) dom.mode.value = state.sessionAutonomy?.level ?? previous;
      showSessionAutonomy();
    }
  }

  // Clipboard, file picker and drop share the same bounded, per-session drafts.
  async function addImages(files) {
    const session = state.session;
    if (!session || state.readOnly || !files.length) return;
    state.imageErrors.delete(session.id);
    const error = await imageDrafts.add(session.id, files);
    if (error) state.imageErrors.set(session.id, error);
    schedule();
  }

  const { trackReadingPosition, loadEarlier, reflow, revealItem, pin } = conversationHistory(state, dom, schedule, renderWorkspace);
  const find = chatFind({ $, state, dom, schedule, loadEarlier, pin });
  $('find-open').title = MAC ? 'Find in chat (⌘F)' : 'Find in chat (Ctrl+F)';

  function wire(exportSession) {
    dom.message.addEventListener('input', () => {
      if (state.session) drafts.capture(state.session.id);
      resizeMessageInput(dom.message);
      schedule();
    });
    dom.conversation.addEventListener('scroll', trackReadingPosition, { passive: true });
    // Measure disclosures before ResizeObserver follows the new bottom.
    // The toggle task can run after paint, when lazy output also arrives.
    dom.transcript.addEventListener('click', ({target}) => {
      if (!(target instanceof Element)) return;
      if (target.closest('.retry-run')) return retryFailedRun();
      if (target.closest('.quote-reply')) {
        const body = target.closest('.assistant').querySelector('.body');
        dom.message.value = quotedReply(body).split('\n').map(line => '> ' + line).join('\n') + '\n\n' + dom.message.value;
        dom.message.dispatchEvent(new Event('input'));
        dom.message.focus();
        dom.message.setSelectionRange(dom.message.value.length, dom.message.value.length);
        return;
      }
      const details = target.closest('summary')?.parentElement;
      if (target.matches('.snippet-bar [aria-pressed]')) trackReadingPosition();
      else if (details) {
        // On open keep even short results in place. On close allow for
        // the mobile Jump to latest button and its margins (52px).
        const measure = () => trackReadingPosition(null, details.open ? 1 : 56);
        requestAnimationFrame(measure);
        details.addEventListener('toggle', measure, { once: true });
      }
    });
    dom.jumpLatest.addEventListener('click', () => {
      state.followTail = true;
      dom.conversation.focus({ preventScroll: true });
      schedule();
    });
    window.addEventListener('resize', () => {
      resizeMessageInput(dom.message);
      schedule();
    });
    dom.composer.addEventListener('submit', (e) => {
      e.preventDefault();
      send();
    });
    dom.message.addEventListener('keydown', (e) => {
      if (sendKey(e)) {
        e.preventDefault();
        send();
      }
    });
    dom.stop.addEventListener('click', () => stop());
    dom.continueWorktree.addEventListener('click', continueInWorktree);
    dom.forkOpen.addEventListener('click', openFork);
    dom.forkParent.addEventListener('click', () => {
      const parent = state.sessions.find(row => row.id === state.session?.id)?.forked_from;
      if (parent) select(parent).catch(() => setConn('Could not open the parent session.'));
    });
    dom.rewindOpen.addEventListener('click', openRewind);
    dom.rewindCheck.addEventListener('click', openRewind);
    dom.reviewCombined.addEventListener('click', () => openReview(null, dom.reviewCombined));
    dom.exportRow.addEventListener('click', (e) => {
      const format = /** @type {HTMLElement} */ (e.target).closest('button')?.dataset.format;
      if (format === 'markdown' || format === 'json') exportSession(format);
    });
    dom.mode.addEventListener('change', changeAutonomy);
    dom.goalEditor.addEventListener('submit', (e) => {
      e.preventDefault();
      saveGoal();
    });
    dom.goalCancel.addEventListener('click', finishGoalEditing);
    dom.goalObjective.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        saveGoal();
      }
      if (e.key === 'Escape' && !panels.isOpen) finishGoalEditing();
    });
    for (const root of [dom.transcript, dom.review, details]) root.addEventListener('click', event => {
      if (event.target.closest('.load-earlier')) {
        if (root === dom.transcript) dom.conversation.focus({ preventScroll: true });
        return loadEarlier();
      }
      const changes = event.target.closest('button.file-count');
      if (changes) {
        panels.open('context', changes);
        showSection('Changes', completionLinks.get(changes));
        return;
      }
      const review = event.target.closest('.open-review');
      if (review && root !== dom.review) (root === details ? reviewFromPanel : openReview)(review.dataset.reviewPath ?? null, review);
      const key = event.target.dataset.checkTarget;
      if (!key) return;
      const node = state.cache.get(key)?.node;
      if (!node?.matches('details.command')) return;
      if (panels.isOpen) panels.close();
      state.followTail = false;
      focusConsole(() => {
        if (state.cache.get(key)?.node !== node) return;
        const group = state.cache.get(key).group;
        if (group) group.open = true;
        node.open = true;
        node.firstChild.focus({ preventScroll: true });
        revealItem(node.firstChild, 'start');
      });
    });
    dom.message.title = dom.send.title = 'Enter to send · Shift+Enter for a new line';
    wireOptions(dom.chatMenuOpen, dom.chatMenuList);
    // On phones the menu owns focus when search or the palette closes.
    for (const [shortcut, action] of [
      ['chat-search', 'find-open'], ['chat-commands', 'palette-open'], ['chat-settings', 'settings-open'],
    ]) {
      $(shortcut).onclick = () => {
        dom.chatMenuOpen.focus();
        $(action).click();
      };
    }

    wireImageInputs(dom, () => state.session && !state.readOnly, addImages);
  }

  return {
    recoverable: () => canRetryRun(retryPolicy(state.session, retryTarget(state.session))),
    recover: retryFailedRun, recoverRow,
    flush: queuedReplies.flush, forget: ids => drafts.forget(ids),
    get draftIds() { return drafts.ids; },
    render: renderConsole, wire, reflow, revealItem, select, ensureLive, switchDraft, stop, focusConsole, find: find.open, findAt: find.openAt,
    refreshAutonomy, refreshModels, setAutonomyLevel, switchModel, editGoal, goalAction,
    continueInWorktree, detachStream, stream, notice, flashHint, openRewind, openFork, openRename: rename.start, askAside,
    checkActions, runChecks,
    toggleContext, compact: () => compactChat(), showPrompt: card => deck.show(card),
    rewindBlocked: (id) => rewind.flow.blocked(id),
  };
}

/** Own pending requests on each snapshot so switching chats never blocks history. */
export function conversationHistory(state, dom, schedule, renderWorkspace) {
  const box = dom.conversation;
  const boxSize = () => `${box.clientWidth}x${box.clientHeight}`;
  let previousTop = Infinity;
  let pinned = null;
  let size = boxSize();

  function pin(anchor, align, y = anchor?.getBoundingClientRect().top) {
    pinned = anchor?.isConnected ? {
      session: state.session, top: box.scrollTop, anchor,
      align: align || (() => { box.scrollTop += anchor.getBoundingClientRect().top - y; }),
    } : null;
  }

  // A shorter transcript can clamp scrollTop before ResizeObserver runs.
  function releaseOnScroll() {
    if (pinned && box.scrollTop !== Math.min(pinned.top, box.scrollHeight - box.clientHeight)) pinned = null;
  }

  // Browsers replace estimated row heights as off-screen messages come into
  // view. Follow those changes only until the reader scrolls elsewhere.
  const layout = new ResizeObserver(() => {
    size = boxSize();
    releaseOnScroll();
    if (pinned && (state.session !== pinned.session || state.followTail || !box.clientHeight ||
        !pinned.anchor.isConnected)) pinned = null;
    if (state.followTail && box.clientHeight) box.scrollTop = box.scrollHeight;
    else if (pinned) {
      pinned.align();
      pinned.top = box.scrollTop;
    }
  });
  layout.observe(dom.transcript);
  // Search and the composer also change the available reading area without
  // resizing a single transcript row.
  layout.observe(box);

  function trackReadingPosition(event, margin) {
    if (!box.clientHeight) return;
    // Resizing the window moves the text and reports a scroll before the
    // observer runs. The reader has not left the end; let it follow.
    if (event && state.followTail && size !== boxSize()) return;
    releaseOnScroll();
    // Finding a match at either edge must not silently page or follow a stream.
    if (state.finding && !state.followTail) {
      previousTop = box.scrollTop;
      return;
    }
    const following = nearConversationEnd(box, margin);
    if (following !== state.followTail) {
      state.followTail = following;
      schedule();
    }
    const top = box.scrollTop;
    if (event && !following && top < previousTop && top < 160 && !state.session?.paging) loadEarlier();
    previousTop = top;
  }

  async function loadEarlier() {
    const s = state.session;
    if (!s?.offset || s.needsSnapshot || s.paging === 'loading') return;
    const version = s.pageVersion;
    const reviewing = state.reviewing;
    if (!reviewing) state.followTail = false;
    s.paging = 'loading';
    schedule();
    const end = s.offset;
    const limit = Math.min(100, end);
    const start = end - limit;
    let page;
    try {
      page = await state.api.session(s.id, start, limit);
    } catch {
      // The inline retry control handles both failed and incomplete pages.
    }
    s.paging = '';
    if (state.session !== s || s.needsSnapshot) return;
    if (reviewing ? !state.reviewing : state.followTail || !box.clientHeight) return schedule();
    // A tool outside the viewport finished while this older page was in
    // flight. Read the updated durable entry before settling running rows.
    if (s.pageVersion !== version) return loadEarlier();
    if (page?.session_id !== s.id || page.offset !== start || !Array.isArray(page.transcript)
        || page.transcript.length !== limit) {
      s.paging = 'failed';
      return schedule();
    }
    // The first row can merge with older tool reads. Prefer its next sibling.
    // Measuring a retained row excludes simultaneous growth at the live end.
    const rows = dom.transcript.children;
    const anchor = rows[2] ?? rows[1];
    state.updates.remember(prependTranscript(s, page.transcript, start));
    if (reviewing) schedule();
    else reflow(anchor);
  }

  // Keep the first visible turn in place as focus mode changes line wrapping.
  function reflow(anchor) {
    // When toggling focus, let the observer follow the actual match instead
    // of replacing it with the top edge of the first visible turn.
    if (!anchor && state.finding && pinned) return renderWorkspace();
    if (!anchor && !state.followTail && box.clientHeight) {
      const edge = box.getBoundingClientRect().top;
      anchor = Array.from(dom.transcript.children).find(row => row.getBoundingClientRect().bottom > edge);
    }
    const y = anchor?.getBoundingClientRect().top;
    const height = box.scrollHeight;
    renderWorkspace();
    if (state.followTail || !box.clientHeight) return;
    box.scrollTop += anchor?.isConnected ? anchor.getBoundingClientRect().top - y : box.scrollHeight - height;
    pin(anchor, null, y);
  }

  // Returning from Review can unhide a transcript at a different width.
  // Keep the link visible while earlier rows replace their height estimates.
  function revealItem(anchor, block = 'nearest') {
    const session = state.session;
    anchor.scrollIntoView({ block });
    // Widening the window can clamp scrollTop to a new, shorter transcript
    // after the first layout. Measure again once the focused row is visible.
    requestAnimationFrame(() => {
      if (state.session !== session || document.activeElement !== anchor || !box.clientHeight) return;
      anchor.scrollIntoView({ block });
      trackReadingPosition();
      if (!state.followTail) pin(anchor);
    });
  }

  return { trackReadingPosition, loadEarlier, reflow, revealItem, pin };
}

const MODEL_REFUSALS = {
  session_busy: 'Wait for the run to finish', slot_busy: 'Another agent is busy',
  context_size_out_of_range: 'This model cannot use that size',
  unknown_model: 'That model is not offered here', model_switch_failed: 'Could not load that model; still on the old one',
};

/**
 * Moves the open session to another model. The server changes a loaded
 * session in place, so the transcript and the stream stay as they are.
 * `reload` rebuilds the session instead, to pick up new credentials.
 */
export async function changeModel(state, ui, selection, reload = false) {
  const s = state.session;
  if (!s || state.readOnly || ui.blocked(s.id) || isRunning(s) || state.switchingModel) return;
  const open = () => state.session?.id === s.id;
  state.switchingModel = { id: s.id, selection };
  state.modelKey = '';
  ui.schedule();
  const detached = reload && ui.detachStream(s.id);
  try {
    const changed = await state.api.setModel(s.id, selection.provider_id, selection.model, reload, selection.reasoning, selection.context_size);
    if (open()) state.session.supportsImages = changed?.supports_images ?? null;
    // Correct here even when the list cannot be read again right now.
    state.sessions = state.sessions.map(row => row.id === s.id
      ? { ...row, ...selection, reasoning: changed?.reasoning ?? selection.reasoning ?? row.reasoning, model_choice: null } : row);
    await ui.refresh().catch(() => {});
    if (open() && reload) await ui.select(s.id, { live: true });
    else if (open()) await ui.ensureLive();
    ui.hint(selection.context_size != null ? 'Context size changed' : ['Now on ' + selection.model, effortLabel(changed?.reasoning)].filter(Boolean).join(' · '));
  } catch (e) {
    if (detached && open() && !state.stream) ui.reopen(s.id);
    ui.hint(`Model not changed: ${MODEL_REFUSALS[e.code] ?? e.code ?? e.message}`);
  } finally {
    state.switchingModel = null;
    state.modelKey = '';
    ui.schedule();
  }
}

/** The palette can stay open across run changes. Recheck after confirmation,
 * then let the server compare the same run ID under its admission lock. */
export async function stopRun(state, confirm, schedule, hint, run = state.session?.runId) {
  const id = state.session?.id;
  // A resync may replace the session object while the dialog is open.
  const current = () => run && state.session?.id === id && state.session?.runId === run && isRunning(state.session);
  const active = () => current() && !state.session.stopping && !state.readOnly
    && !state.settings && !state.library && state.link !== 'reconnecting';
  if (!active() || state.confirmStop) return;
  if ([...state.session.running].some(tool => FILE_TOOLS.has(tool.name))) {
    state.confirmStop = run;
    try {
      if (!await confirm('Stop this run?', 'A file change is in progress. Stopping won’t undo changes already made.', 'Stop run')) return;
    } finally {
      state.confirmStop = null;
    }
    if (!active()) return;
  }
  state.session.stopping = true;
  schedule();
  try {
    await state.api.interrupt(id, run);
  } catch (e) {
    if (!current()) return;
    state.session.stopping = false;
    hint(e.code === 'interrupt_conflict' ? 'This run has ended.' : `Stop failed: ${e.code ?? e.message}`);
    schedule();
  }
}
