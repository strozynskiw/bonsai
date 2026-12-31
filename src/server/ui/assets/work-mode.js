// How much bonsai sends along with each request. Every chat has its own mode.
import { button, el } from './dom.js';
import { isRunning } from './store.js';

/** Id, name and what the mode includes, largest first. */
export const WORK_MODES = [
  ['full', 'Full', 'All tools and project context'],
  ['smol', 'SMOL', '7 tools and a short prompt'],
  ['tiny', 'Tiny', '4 tools and a few sentences'],
  ['pure', 'Pure', 'No tools, chat only'],
];

const REFUSALS = { session_busy: 'Wait for the run to finish' };

/** The choice in the chat menu, and the name in the header when it is not Full. */
export function createWorkMode({ $, state, refresh, hint, blocked }) {
  const row = $('work-mode-row');
  const badge = $('work-mode');
  const choices = el('div', 'segmented');
  let changing = false;

  async function choose(id) {
    const session = state.session?.id;
    const summary = state.sessions.find(entry => entry.id === session);
    if (!summary || changing || summary.work_mode === id) return;
    changing = true;
    render();
    try {
      const { work_mode } = await state.api.setWorkMode(session, id);
      state.sessions = state.sessions.map(entry => entry.id === session ? { ...entry, work_mode } : entry);
      const [, label, help] = WORK_MODES.find(([mode]) => mode === work_mode);
      hint(`${label} mode · ${help}`);
      refresh().catch(() => {});
    } catch (e) {
      hint(`Work mode not changed: ${REFUSALS[e.code] ?? e.code ?? e.message}`);
    } finally {
      changing = false;
      render();
    }
  }

  const buttons = new Map(WORK_MODES.map(([id, label, help]) => {
    const node = button(label, () => choose(id), '');
    node.title = help;
    return [id, node];
  }));
  choices.append(...buttons.values());
  row.replaceChildren(el('span', 'meta', 'Work mode'), choices);
  badge.onclick = () => $('chat-menu-open').click();

  function render() {
    const session = state.session;
    const active = state.sessions.find(entry => entry.id === session?.id)?.work_mode;
    const shown = !!active && !state.settings && !state.library;
    row.hidden = !shown;
    badge.hidden = !shown || active === 'full';
    if (!shown) return;
    const [, label, help] = WORK_MODES.find(([id]) => id === active) ?? [active, active, ''];
    badge.textContent = label;
    badge.title = `${label} mode · ${help}. Change it in Chat options.`;
    badge.setAttribute('aria-label', `Work mode: ${label}. Open chat options`);
    const fixed = state.readOnly || changing || isRunning(session) || blocked(session.id);
    for (const [id, node] of buttons) {
      node.setAttribute('aria-pressed', String(id === active));
      node.disabled = fixed;
    }
  }

  return { render };
}
