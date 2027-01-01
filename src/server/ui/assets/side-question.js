// /btw: one question beside the chat. Nothing is added to the conversation.
import { button, el } from './dom.js';
import { renderMarkdown } from './markdown.js';

const REASONS = {
  invalid_question: 'Use at most 4000 characters',
  question_busy: 'The last question is still being answered',
  question_not_ready: 'The agent is still starting. Ask again in a moment',
  budget_exhausted: 'This session has used its budget',
  answer_timeout: 'The model took too long',
  provider_error: 'Could not reach the model',
};

/** The question in a typed `/btw …`, an empty string for `/btw` alone, or null. */
export function sideQuestion(text) {
  const match = /^\/btw(?:\s+([\s\S]*))?$/i.exec(text.trim());
  return match && (match[1] ?? '').trim();
}

/** Open the dialog. With a question it is asked at once. */
export function openSideQuestion({ question = '', ask, returnTo }) {
  const dialog = el('dialog', 'rewind-dialog side-question');
  dialog.setAttribute('aria-labelledby', 'side-question-title');
  const head = el('header', 'rewind-head');
  const title = el('h2', '', 'Side question');
  title.id = 'side-question-title';
  head.append(title, button('Close', () => dialog.close()));
  const body = el('div', 'rewind-body');
  const form = el('form', 'field');
  const field = el('textarea');
  field.rows = 2;
  field.maxLength = 4000;
  field.setAttribute('aria-label', 'Your question');
  field.placeholder = 'Ask about this chat';
  field.value = question;
  const send = button('Ask', () => {}, 'button primary');
  send.type = 'submit';
  form.append(field, send);
  const status = el('p', 'meta', 'The question and answer stay out of the chat.');
  status.setAttribute('role', 'status');
  const answer = el('div', 'item assistant side-answer');
  const text = el('div', 'body');
  const copy = button('Copy answer', async () => {
    try {
      await navigator.clipboard.writeText(raw);
      copy.textContent = 'Copied';
    } catch {
      copy.textContent = 'Could not copy';
    }
  });
  answer.append(text, copy);
  answer.hidden = true;
  body.append(form, status, answer);
  dialog.append(head, body);
  let raw = '', pending = null;

  async function submit() {
    const asked = field.value.trim();
    if (!asked || pending) return;
    const mine = pending = new AbortController();
    send.disabled = true;
    answer.hidden = true;
    status.hidden = false;
    status.textContent = 'Waiting for the answer…';
    try {
      raw = (await ask(asked, mine.signal)).answer;
      text.replaceChildren(renderMarkdown(raw));
      copy.textContent = 'Copy answer';
      answer.hidden = false;
      status.hidden = true;
    } catch (e) {
      if (mine.signal.aborted) return;
      status.textContent = `No answer: ${REASONS[e.code] ?? e.code ?? e.message}`;
    } finally {
      pending = null;
      send.disabled = false;
    }
  }

  form.onsubmit = event => { event.preventDefault(); return submit(); };
  field.onkeydown = event => {
    if (event.key !== 'Enter' || event.shiftKey || event.isComposing) return;
    event.preventDefault();
    submit();
  };
  // Closing gives up on an answer that is still on its way.
  dialog.addEventListener('close', () => {
    pending?.abort();
    dialog.remove();
    returnTo?.();
  });
  document.body.append(dialog);
  dialog.showModal();
  field.focus();
  return question ? submit() : Promise.resolve();
}
