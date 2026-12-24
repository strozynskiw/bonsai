// What an update changed. The notes ship with the server, and it hands them
// out once per update, so only one window shows them.
import { button, el } from './dom.js';

/** @param {{version: string, date: string, highlights: {title: string, detail: string}[]}[]} releases */
export function whatsNewTitle(releases) {
  return releases.length === 1 ? `What's new in ${releases[0].version}` : "What's new";
}

export function showWhatsNew(releases) {
  const node = el('dialog', 'connect lib-dialog whats-new');
  const form = el('form');
  form.method = 'dialog';
  const head = el('header');
  head.append(el('h2', '', whatsNewTitle(releases)));
  const body = el('div', 'in');
  if (!releases.length) body.append(el('p', '', 'This build has no release notes.'));
  for (const { version, highlights } of releases) {
    if (releases.length > 1) body.append(el('h3', '', `Bonsai ${version}`));
    const list = el('dl');
    for (const { title, detail } of highlights) list.append(el('dt', '', title), el('dd', '', detail));
    body.append(list);
  }
  const close = button('Got it', () => node.close(), 'button primary');
  close.autofocus = true;
  const foot = el('footer');
  foot.append(close);
  form.append(head, body, foot);
  node.append(form);
  node.setAttribute('aria-label', whatsNewTitle(releases));
  node.addEventListener('close', () => node.remove(), { once: true });
  document.body.append(node);
  node.showModal();
}

/** Claims the notes only when this window can show them. */
export async function offerWhatsNew(api) {
  if (document.hidden) await new Promise(seen => document.addEventListener('visibilitychange', seen, { once: true }));
  // Something already needs an answer. The next start offers them again.
  if (document.querySelector('dialog[open]')) return;
  const { releases } = await api.takeWhatsNew();
  if (releases.length) showWhatsNew(releases);
}
