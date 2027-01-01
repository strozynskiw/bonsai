// The chat title, edited in place.
import { sessionTitle } from './view.js';

const REFUSALS = { invalid_title: 'Use 1 to 80 characters' };

/** Rename… in the chat menu turns the header title into a text field. */
export function createRename({ $, state, refresh, hint, schedule }) {
  const open = $('rename-open'), title = $('session-title'), field = $('session-rename');
  let editing = null;

  function close() {
    if (editing === null) return;
    editing = null;
    field.hidden = true;
    title.hidden = false;
  }

  function start() {
    const session = state.session;
    if (!session || open.disabled) return;
    editing = session.id;
    field.value = sessionTitle(state.sessions.find(entry => entry.id === editing) ?? { id: editing });
    title.hidden = true;
    field.hidden = false;
    field.focus();
    field.select();
  }

  async function save() {
    const id = editing;
    if (id === null) return;
    const wanted = field.value.trim().replace(/\s+/g, ' ');
    const before = sessionTitle(state.sessions.find(entry => entry.id === id) ?? { id });
    close();
    if (!wanted || wanted === before) return;
    try {
      const saved = await state.api.renameSession(id, wanted);
      state.sessions = state.sessions.map(entry => entry.id === id ? { ...entry, title: saved.title } : entry);
      hint('Chat renamed');
      refresh().catch(() => {});
    } catch (e) {
      hint(`Chat not renamed: ${REFUSALS[e.code] ?? e.code ?? e.message}`);
    }
    schedule();
  }

  field.onkeydown = event => {
    if (event.isComposing) return;
    if (event.key === 'Enter') {
      event.preventDefault();
      save();
    } else if (event.key === 'Escape') {
      event.stopPropagation();
      close();
      $('chat-menu-open').focus();
    }
  };
  field.onblur = save;
  open.onclick = start;

  function render() {
    const id = state.session?.id;
    open.disabled = state.readOnly;
    if (editing !== null && (editing !== id || state.settings || state.library)) close();
  }

  return { render, start };
}
