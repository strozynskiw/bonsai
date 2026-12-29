// Review, planning and saved plans share the selected session and its edit guards.
import { downloadText } from './api.js';
import { sessionSelection } from './models.js';
import { desktop } from './notify.js';
import { ReviewView, composeMessage } from './review.js';
import { PullRequests, pullRequestText } from './finish.js';
import { PlanView, planIsEmpty, planToMarkdown } from './plan.js';
import { PlanLibraryView } from './plans.js';
import { isRunning } from './store.js';
import { completionLinks, el, previewComment, sessionTitle } from './view.js';

export function createSessionViews({ state, dom, schedule, setConn, refreshSessions, goHome, chat, spawn, landWorktree, commitWorktree, settleConflicts, openWaiting }) {
  const { rewindBlocked, openRewind, select, ensureLive, flashHint } = chat;

  function render(s, summary, locked) {
    if (!state.reviewing) reviewOrigin = null;
    renderPullRequest(s, summary);
    dom.review.hidden = !(state.reviewing && s && !state.settings && !state.library);
    if (dom.review.hidden) dom.review.querySelector('.review-batch')?.close();
    dom.plan.hidden = !(state.planning && s && !state.settings && !state.library);
    renderPlanLink(s);
    if (state.reviewing && s && !state.settings && !state.library) review.render(s, sessionTitle(summary ?? { id: s.id }), summary, { locked: locked || state.readOnly });
    if (state.planning && s && !state.settings && !state.library) {
      planView.render(s, sessionTitle(summary ?? { id: s.id }), { mode: s.mode, running: isRunning(s), readOnly: state.readOnly || locked, drafting: s.drafting, savedPlans: state.savedPlans, libraryError: state.savedPlansError });
    }
  }

  /** The console's Plan section: shown once the session has a plan or plans. */
  function renderPlanLink(s) {
    const show = !!s && (s.mode === 'planning' || !planIsEmpty(s.plan));
    const key = show ? JSON.stringify([s.id, s.mode, s.plan?.title, s.plan?.revision]) : '';
    if (key === state.planLinkKey) return;
    state.planLinkKey = key;
    dom.planSection.hidden = !show;
    if (!show) return;
    const tasks = (s.plan?.phases ?? []).reduce((n, p) => n + p.tasks.length, 0) || (s.plan?.tasks?.length ?? 0);
    const line = el('div', 'meta', planIsEmpty(s.plan)
      ? 'The plan agent has not written anything yet.'
      : `${s.plan.title?.trim() || 'Untitled plan'}${tasks ? ` · ${tasks} task${tasks === 1 ? '' : 's'}` : ''}`);
    const open = el('button', 'link-button', 'Open plan');
    open.addEventListener('click', openPlan);
    dom.planSummary.replaceChildren(line, open);
  }

  const pullRequests = new PullRequests({
    load: (id) => state.api.pullRequest(id),
    watching: (id) => state.session?.id === id && !document.hidden,
    rerender: schedule,
  });

  /** The chat's pull request and its checks, in the header. */
  function renderPullRequest(s, summary) {
    if (s && state.api && summary && !summary.working) pullRequests.sync(s.id, summary.updated_at_ms ?? '');
    const pr = s && !state.settings && !state.library ? pullRequests.get(s.id) : null;
    const link = dom.pullRequest;
    link.hidden = !pr;
    if (!pr) return;
    link.textContent = pullRequestText(pr);
    link.href = pr.url;
    link.title = [pr.title, ...pr.checks.failures.map(name => `Failed: ${name}`)].join('\n');
    link.classList.toggle('warn', pr.checks.failed > 0);
  }

  const review = new ReviewView(dom.review, {
    flashHint,
    openWaiting,
    commentLine(button) {
      if (!state.reviewing || state.session?.id !== review.sessionId || !dom.review.contains(button)) return;
      const source = previewComment(button, state.session.items);
      if (!source || source.path !== review.path) return;
      review.startComment(source.path, source.anchor, source.lines);
      schedule();
    },
    chat: (key, commentId) => {
      state.followTail = false;
      chat.focusConsole(() => {
        const node = state.cache.get(key)?.node;
        const link = !commentId ? node : [...(node?.querySelectorAll('[data-review-target]') ?? [])]
          .find(button => button.dataset.reviewTarget === 'comment:' + commentId);
        if (!link) {
          dom.conversation.focus({ preventScroll: true });
          flashHint('Outside the loaded chat.');
          return;
        }
        if (!commentId) link.tabIndex = -1;
        link.focus({ preventScroll: true });
        chat.revealItem(link, 'center');
      });
    },
    send: async (id, request) => {
      if (state.session?.id !== id) throw new Error('Session changed');
      const origin = reviewOrigin;
      const path = review.path;
      if (!(await ensureLive())) throw new Error('Open the session in chat to resume it');
      if (state.session?.id !== id || rewindBlocked(id)) throw new Error('Session changed');
      const receipt = 'questions' in request
        ? await state.api.askReview(id, request.questions)
        : await state.api.fixReview(id, request.comments);
      // The response can arrive after the reviewer has switched away,
      // reopened Review or started writing another comment.
      if (state.session?.id !== id || !state.reviewing || state.settings || state.library ||
          reviewOrigin !== origin || review.path !== path || document.activeElement instanceof HTMLTextAreaElement) return receipt;
      state.followTail = true;
      chat.focusConsole(() => dom.message.focus({ preventScroll: true }));
      return receipt;
    },
    // A fresh agent on the same model; it starts now or waits its turn on
    // Mission control like any other new agent.
    handoff: async (comments, id) => {
      const s = state.session;
      if (!s || s.id !== id || state.readOnly || rewindBlocked(s.id)) return false;
      const summary = state.sessions.find((x) => x.id === s.id);
      const title = sessionTitle(summary ?? { id: s.id });
      const selection = sessionSelection(summary);
      await spawn(composeMessage(comments, { id: s.id, title }), false, selection);
      if (state.session?.id === s.id) flashHint('Queued on Mission control');
      return true;
    },
    checks: result => chat.checkActions(result),
    preview: (id) => state.api.worktree(id),
    land: (id, action) => landWorktree(id, action),
    conflicts: {
      load: (id) => state.api.conflicts(id),
      settle: async (id, request) => {
        let settled = null;
        try {
          settled = await settleConflicts(id, request);
        } finally {
          if (state.session?.id === id && !state.reviewing && !settled?.request) openFinish();
        }
        if (!settled.request || state.session?.id !== id) return;
        try {
          if (!(await ensureLive())) throw new Error('resume_required');
          await state.api.message(id, settled.request);
        } catch {
          // The files are settled already, so only the request is left to send.
          if (!dom.message.value.trim()) {
            dom.message.value = settled.request;
            dom.message.dispatchEvent(new Event('input'));
          }
          flashHint('Not sent. Ask the agent to settle the conflict markers.');
        }
        state.followTail = true;
        chat.focusConsole(() => dom.message.focus({ preventScroll: true }));
      },
    },
    finish: { load: (id) => state.api.finish(id), commit: commitWork, pullRequests,
      destination: (id) => state.api.destination(id), publish: (id, request) => state.api.publish(id, request) },
    close: () => closeReview(),
    rewind: openRewind,
    fork: chat.openFork,
    rerender: () => schedule(),
  });

  let reviewOrigin = null;
  function openReview(path, origin = null, resume = null) {
    if (!state.session) return;
    reviewOrigin = { resume, node: origin ?? document.activeElement, sessionId: state.session.id };
    const source = previewComment(origin, state.session.items);
    review.open(state.session.id, path, origin?.dataset?.reviewTarget, completionLinks.get(origin));
    if (source) review.startComment(source.path, source.anchor, source.lines,
      origin?.dataset?.reviewIntent === 'ask' ? 'ask' : 'fix');
    state.reviewing = true;
    state.planning = false;
    schedule();
  }

  /** One commit, with the form back in view if a reload closed it. */
  async function commitWork(id, request) {
    if (!state.sessions.find(x => x.id === id)?.worktree) return state.api.commit(id, request);
    try {
      return await commitWorktree(id, request);
    } finally {
      if (state.session?.id === id && !state.reviewing) openFinish();
    }
  }

  /** Review with the commit form in view, on phones too. */
  function openFinish() {
    openReview(null);
    review.showFinish();
  }

  const planView = new PlanView(dom.plan, {
    comment: async (id, comment) => {
      await liveSession(id);
      await state.api.commentPlan(id, comment);
      if (state.session?.id === id) state.session.mode = 'planning';
      schedule();
    },
    save: saveCurrentPlan,
    library: openPlans,
    start: (phase, id) => startPlan(phase, id),
    send: (text, id) => sendPlanner(text, id),
    split: async (goal, id) => {
      const s = await liveSession(id);
      if (!s) throw new Error('no_session');
      await state.api.splitGoal(s.id, goal);
      if (state.session?.id === id) state.session.mode = 'planning';
      schedule();
    },
    toggle: async (request, id) => {
      const s = await liveSession(id);
      if (s) await state.api.setPlanTask(s.id, request);
    },
    close: () => closePlan(),
    rerender: () => schedule(),
    exportPlan: () => {
      const s = state.session;
      if (!s || planIsEmpty(s.plan)) return;
      download(new Blob([planToMarkdown(s.plan)], { type: 'text/markdown' }), `bonsai-plan-${s.id}.md`);
    },
  });

  function openPlan() {
    if (!state.session) return;
    state.planning = true;
    state.reviewing = false;
    refreshSavedPlans();
    schedule();
  }

  function closePlan() {
    state.planning = false;
    schedule();
    dom.message.focus();
  }

  /** The open session once it accepts work, if the user stayed on it. */
  async function liveSession(id) {
    if (state.session?.id !== id) throw new Error('selection_changed');
    if (!(await ensureLive())) throw new Error('read_only');
    if (state.session?.id !== id) throw new Error('selection_changed');
    return state.session;
  }

  /**
   * Switch the open session between the coding and plan agents.
   * @param {'coding'|'planning'} mode
   */
  async function setMode(mode, id = state.session?.id) {
    const s = await liveSession(id);
    if (!s) return;
    if (s.mode !== mode) {
      await state.api.setMode(s.id, mode);
      if (state.session?.id === id) state.session.mode = mode;
    }
    schedule();
  }

  /** The canvas composer talks to the plan agent, switching to it first. */
  async function sendPlanner(text, id = state.session?.id) {
    await setMode('planning', id);
    if (state.session?.id !== id) throw new Error('selection_changed');
    const s = state.session;
    if (!s) throw new Error('no_session');
    await state.api.message(s.id, text);
  }

  /**
   * "Start coding →": the server hands the plan to the coding agent and runs
   * it; the console then shows the run.
   * @param {number|'parallel'|null} phase
   */
  async function startPlan(phase, id = state.session?.id) {
    const s = await liveSession(id);
    if (!s) return;
    const generation = state.selectGeneration;
    await state.api.startPlan(s.id, phase);
    if (state.selectGeneration === generation && state.session?.id === id) {
      state.session.mode = 'coding';
      closePlan();
    }
  }

  /** Save a blob through the browser's download. */
  function download(blob, name) {
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = name;
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  // A browser lists its own downloads. The desktop webview shows nothing, so
  // its shell reports each result. The top bar stays visible over every view.
  if (desktop) desktop.downloaded = (path, saved) => {
    const text = downloadText(path, saved);
    setConn(text);
    if (saved) setTimeout(() => { if (dom.conn.textContent === text) setConn(''); }, 8000);
  };

  function closeReview() {
    const origin = reviewOrigin;
    reviewOrigin = null;
    chat.focusConsole(() => {
      if (!origin || state.session.id !== origin.sessionId) return;
      if (origin.resume) return origin.resume();
      const target = origin.node?.isConnected ? origin.node : dom.message;
      target.focus({ preventScroll: true });
      // The chat may have reflowed or grown while Review covered it.
      if (dom.transcript.contains(target)) chat.revealItem(target);
    });
  }

  const libraryView = new PlanLibraryView(dom.library, {
    list: (offset) => state.api.savedPlans(offset),
    read: (id) => state.api.savedPlan(id),
    open: openSavedPlan,
    home: goHome,
    changed: schedule,
    export: (plan, id) => download(new Blob([planToMarkdown(plan)], { type: 'text/markdown' }), `bonsai-saved-plan-${id}.md`),
    selected: () => { state.libraryOpenGeneration += 1; schedule(); },
  });

  function openPlans(id = null) {
    if (!state.api) return;
    state.libraryOpenGeneration += 1;
    state.library = true;
    state.settings = false;
    dom.goalEditor.hidden = true;
    libraryView.open(id);
    schedule();
    requestAnimationFrame(() => libraryView.focus());
  }

  async function refreshSavedPlans() {
    if (!state.api) return;
    const generation = ++state.savedPlansGeneration;
    try {
      const page = await state.api.savedPlans(0, 5);
      if (generation !== state.savedPlansGeneration) return;
      state.savedPlans = page.plans;
      state.savedPlansError = '';
    } catch (e) {
      if (generation !== state.savedPlansGeneration) return;
      state.savedPlansError = e.code ?? 'connection_error';
    }
    schedule();
  }

  async function saveCurrentPlan(id, revision) {
    if (state.readOnly) throw new Error('read_only');
    await liveSession(id);
    try {
      return await state.api.savePlan(id, revision);
    } finally {
      // The write may have committed even if the receipt was lost.
      refreshSavedPlans();
    }
  }

  async function openSavedPlan(id) {
    const generation = ++state.libraryOpenGeneration;
    const opened = await state.api.openSavedPlan(id);
    if (generation !== state.libraryOpenGeneration) return;
    await refreshSessions();
    if (generation !== state.libraryOpenGeneration) return;
    await select(opened.session_id);
    if (state.session?.id === opened.session_id) openPlan();
  }

  /**
   * Download the open session's whole transcript.
   * @param {'markdown'|'json'} format
   */
  async function exportSession(format) {
    const s = state.session;
    if (!state.api || !s) return;
    try {
      const { blob, name } = await state.api.exportSession(s.id, format);
      download(blob, name);
    } catch (e) {
      setConn(`Could not export: ${e.code ?? e.message}`);
    }
  }

  return {
    reviewRequests: (id, isolated) => review.requests(id, isolated, state.session),
    stepRequest: direction => review.stepRequest(direction),
    stepFile: direction => review.stepFile(direction),
    render, openReview, openFinish, closeReview, openPlan, closePlan, openPlans, saveCurrentPlan,
    setMode, startPlan, exportSession, get selectedPlanId() { return libraryView.selectedId; },
  };
}
