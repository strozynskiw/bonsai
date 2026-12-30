// Pick a snapshot of chats. Filtering never checks a box or widens the target.
import { button, el, plural } from './dom.js';
import { filterCommands } from './palette.js';
import { sessionTitle } from './view.js';

export function showHistory(rows, review) {
  const title = 'Delete chats';
  const dialog = el('dialog', 'connect lib-dialog history');
  dialog.setAttribute('aria-label', title);
  const form = el('form');
  form.onsubmit = event => event.preventDefault();
  const head = el('header');
  head.append(el('h2', '', title));
  const search = el('input');
  search.type = 'search';
  search.placeholder = 'Title, model or #ID';
  search.setAttribute('aria-label', search.placeholder);
  const list = el('div', 'checks');
  const body = el('div', 'in');
  body.append(search, list);

  const all = el('input');
  all.type = 'checkbox';
  const project = el('label');
  project.append(all, el('strong', '', 'All project history'));
  const next = button('', () => {
    const chosen = chats.filter(chat => chat.box.checked);
    if (!chosen.length) return;
    dialog.close();
    review(chosen.map(chat => chat.row), all.checked);
  }, 'button primary');
  next.setAttribute('aria-live', 'polite');
  function update() {
    const count = chats.filter(chat => chat.box.checked).length;
    all.indeterminate = count > 0 && !all.checked;
    next.disabled = !count;
    next.textContent = 'Review ' + plural(count, 'chat');
  }
  const chats = rows.map(row => {
    const label = sessionTitle(row);
    const field = el('label');
    const box = el('input');
    box.type = 'checkbox';
    box.onchange = () => {
      // Even if this was the last chat, only the project control can
      // request a project-wide deletion.
      all.checked = false;
      update();
    };
    const text = el('span', '', label);
    const date = row.updated_at_ms && new Date(row.updated_at_ms).toLocaleDateString();
    text.append(el('div', 'meta', '#' + row.id + (date ? ' · ' + date : '')));
    field.append(box, text);
    return {row, box, field, id:'session-' + row.id, group:'', label, keywords:row.model};
  });
  function filter() {
    const labels = filterCommands(chats, search.value).map(chat => chat.field);
    if (!search.value.trim()) labels.push(project);
    list.replaceChildren(...(labels.length ? labels : [el('p', '', 'No matches')]));
  }
  all.onchange = () => {
    for (const chat of chats) chat.box.checked = all.checked;
    update();
  };
  update();
  search.oninput = filter;
  filter();
  const foot = el('footer');
  foot.append(button('Cancel', () => dialog.close()), next);
  form.append(head, body, foot);
  dialog.append(form);
  dialog.addEventListener('close', () => dialog.remove(), {once:true});
  document.body.append(dialog);
  dialog.showModal();
}
