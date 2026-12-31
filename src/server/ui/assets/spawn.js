import { modelSupportsImages } from './models.js';
// Launch and manage queued agents. Retry state belongs to this workspace.
import { agentsBusy, rememberBrief } from './mission.js';

export function createSpawn({ state, workMode = () => null, confirmInPage, refreshSessions, select, openPlan, setConn, refreshModels }) {
  /** Keep a created session across a lost queue response so retry cannot duplicate work. */
  let pendingSpawn = null;
  async function spawn(text, goal, selection, isolation = 'auto', mode = 'code', autonomy = 'ask', images = []) {
    if (images.length && modelSupportsImages(state.models, selection) === false)
      throw Object.assign(new Error('Choose a vision model or remove images.'), {code:'image_model_unsupported'});
    if (autonomy === 'yolo' && !(await confirmInPage('Start this agent in yolo?', 'Yolo removes every guardrail for this agent: no prompts, no project confinement, no destructive-command floor.', 'Use yolo'))) return false;
    const draft = () => JSON.stringify([text, goal, selection, isolation, mode, autonomy, images.map(i => i.key)]);
    const key = draft();
    const waiting = agentsBusy(state.sessions, state.agentLimit) || state.queue.length > 0;
    if (pendingSpawn?.key !== key) pendingSpawn = {key, id: null};
    const pending = pendingSpawn;
    if (!pending.id) pending.id = (await state.api.createSession(selection, autonomy, workMode())).session_id;
    // The size is saved for the model now; the next chat must not set it again.
    if (selection?.context_size != null) {
      delete selection.context_size;
      // A retry now sees the saved size, not the one-off picker override.
      pending.key = draft();
      refreshModels();
    }
    const id = pending.id;
    try {
      const entry = await state.api.queueStart(id, {text, goal, mode: mode === 'plan' ? 'planning' : 'coding', isolation, max_autonomy: autonomy}, images);
      pendingSpawn = null;
      rememberBrief(id, text);
      if (!waiting || !state.session) {
        state.queue = [...state.queue.filter(q => q.id !== id), entry];
        await select(id, { starting: true });
      }
    } finally {
      // The server can accept the task even if its response never arrives.
      await refreshSessions().catch(() => {});
    }
    if (!waiting && mode === 'plan' && state.session?.id === id) openPlan();
  }

  async function queueAction(id, release) {
    const entry = state.queue.find(entry => entry.id === id);
    if (!entry) return;
    const level = state.sessions.find(session => session.id === id)?.autonomy;
    if (release && level === 'yolo' && !(await confirmInPage('Start this agent in yolo?', 'Yolo removes every guardrail for this agent.', 'Use yolo'))) return;
    try {
      if (release) await state.api.releaseStart(id, entry.queue_id, level);
      else await state.api.cancelStart(id, entry.queue_id);
      await refreshSessions();
    } catch (e) {
      setConn(`Could not ${release ? 'start' : 'remove'} queued agent: ${e.code ?? e.message}`);
      refreshSessions().catch(() => {});
    }
  }

  return { spawn, queueAction };
}
