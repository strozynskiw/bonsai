// Settles what conflicts between an agent's worktree and the project, one
// choice at a time. Nothing changes until the choices are sent.
import { button, el } from './dom.js';
import { plural } from './view.js';

/** @typedef {'project'|'agent'|'both'|{text: string}} Choice */

/** The conflicts in one file: each stretch both sides changed, or the file itself. */
export const questions = (conflict) => conflict.kind === 'lines' ? conflict.parts.filter(part => !part.same) : [conflict];

/**
 * Choices as the server takes them. Whatever is missing stays open.
 * @param {any[]} conflicts @param {Map<string, (Choice|undefined)[]>} made
 */
export function answers(conflicts, made) {
  return Object.fromEntries(conflicts.map(conflict => [conflict.path,
    questions(conflict).map((_, i) => made.get(conflict.path)?.[i] ?? 'open')]));
}

/** Keeps what was decided about conflicts that are still the same. */
export function carryOver(before, after, made) {
  const kept = new Map();
  for (const conflict of after) {
    const old = before.find(one => one.path === conflict.path);
    if (old && JSON.stringify(old) === JSON.stringify(conflict) && made.has(conflict.path)) kept.set(conflict.path, made.get(conflict.path));
  }
  return kept;
}

const size = (bytes) => bytes < 1024 ? plural(bytes, 'byte') : `${Math.round(bytes / 1024)} KB`;

function side(name, label, content, chosen) {
  const box = el('div', 'conflict-side');
  box.dataset.side = name;
  box.dataset.chosen = String(chosen);
  box.append(el('div', 'meta', label), content);
  return box;
}

const code = (text, empty) => text ? el('pre', '', text) : el('p', 'meta', empty);

function files(versions) {
  const list = el('div');
  if (!versions.length) list.append(el('p', 'meta', 'Deleted'));
  for (const file of versions) {
    list.append(el('div', 'path', file.path), code(file.text, file.text === null ? `No preview · ${size(file.bytes)}` : 'Empty file'));
  }
  return list;
}

/**
 * Stays open while the session behind it reloads, so no choice is lost.
 * @param {{revision: string, conflicts: any[], agent: boolean}} set
 * @param {{load: () => Promise<any>, settle: (request: {revision: string, choices: object}) => Promise<void>, closed: () => void}} actions
 */
export function openConflicts(set, actions) {
  let { revision, conflicts } = set;
  /** @type {Map<string, (Choice|undefined)[]>} */
  let made = new Map();
  let busy = false;
  const dialog = el('dialog', 'rewind-dialog review-batch conflict-dialog');
  dialog.setAttribute('aria-label', 'Resolve conflicts');
  const head = el('div', 'rewind-head');
  head.append(el('h2', '', 'Resolve conflicts'), button('Cancel', () => dialog.close(), 'link-button'));
  const body = el('div', 'rewind-body');
  const status = el('div', 'meta');
  status.setAttribute('role', 'status');
  const ask = button('', () => send());
  ask.hidden = !set.agent;
  const apply = button('Apply to worktree', () => send(), 'button primary');
  const foot = el('div', 'rewind-actions');
  foot.append(status, ask, apply);

  const update = (error = '') => {
    const total = conflicts.reduce((n, conflict) => n + questions(conflict).length, 0);
    const done = Object.values(answers(conflicts, made)).flat().filter(choice => choice !== 'open').length;
    status.textContent = error || (busy ? 'Applying…' : `${done} of ${total} decided. The project changes only when you merge or commit.`);
    status.className = error ? 'review-error' : 'meta';
    ask.textContent = done ? 'Ask agent for the rest' : 'Ask agent to resolve';
    ask.disabled = busy || done === total;
    apply.disabled = busy || done < total;
  };

  const send = async () => {
    busy = true;
    update();
    try {
      await actions.settle({ revision, choices: answers(conflicts, made) });
      dialog.close();
    } catch (e) {
      busy = false;
      if (e.code !== 'changes_moved') return update(e.detail ?? e.code ?? e.message);
      // Show what is there now, and keep what is still true.
      try {
        const now = await actions.load();
        made = carryOver(conflicts, now.conflicts, made);
        ({ revision, conflicts } = now);
        draw();
        update('The files changed. Look again.');
      } catch (again) {
        update(again.detail ?? again.code ?? again.message);
      }
    }
  };

  const question = (conflict, part, index, count) => {
    const box = el('section', 'conflict');
    const pick = () => made.get(conflict.path)?.[index];
    const choose = (choice) => {
      const picks = made.get(conflict.path) ?? [];
      picks[index] = choice;
      made.set(conflict.path, picks);
      show();
      update();
    };
    const lines = conflict.kind === 'lines';
    const controls = el('div', 'segmented');
    controls.setAttribute('role', 'group');
    controls.setAttribute('aria-label', `Keep for ${conflict.path}${count > 1 ? `, conflict ${index + 1} of ${count}` : ''}`);
    const joined = () => [part.project, part.agent].filter(Boolean).map((text, i, all) => i < all.length - 1 && !text.endsWith('\n') ? text + '\n' : text).join('');
    const options = [['project', 'Project'], ['agent', 'Agent'], ...(lines ? [['both', 'Both'], ['edit', 'Edit']] : [])]
      .map(([name, label]) => {
        const option = button(label, () => {
          if (name !== 'edit') return choose(name);
          const current = pick();
          choose({ text: current?.text ?? (current === 'both' || !current ? joined() : part[current]) });
          box.querySelector('textarea')?.focus();
        }, '');
        option.dataset.choice = name;
        if (name === 'edit' && part.masked) {
          option.disabled = true;
          option.title = 'It holds a secret. Edit the file in the worktree.';
        }
        controls.append(option);
        return option;
      });
    const sides = el('div', 'conflict-sides');
    const editor = el('textarea', 'conflict-editor');
    editor.setAttribute('aria-label', `Your text for ${conflict.path}`);
    editor.addEventListener('input', () => { made.get(conflict.path)[index] = { text: editor.value }; });
    const show = () => {
      const now = pick();
      const name = typeof now === 'object' ? 'edit' : now;
      for (const option of options) option.setAttribute('aria-pressed', String(option.dataset.choice === name));
      editor.hidden = name !== 'edit';
      if (name === 'edit' && editor.value !== now.text) editor.value = now.text;
      editor.rows = Math.min(16, Math.max(3, (now?.text ?? '').split('\n').length));
      sides.replaceChildren(...[['project', 'Project'], ['agent', 'Agent']].map(([key, label]) => side(key, label,
        lines ? code(part[key], 'Lines removed') : files(part[key]), name === key || name === 'both')));
    };
    show();
    box.append(controls, sides, editor);
    if (lines && part.base) {
      const base = el('details');
      base.append(el('summary', '', 'Before'), el('pre', '', part.base));
      box.append(base);
    }
    return box;
  };

  const draw = () => {
    body.replaceChildren(...conflicts.map(conflict => {
      const file = el('section', 'conflict-file');
      const list = questions(conflict);
      file.append(el('h3', 'path', conflict.path));
      if (conflict.kind !== 'lines') return file.append(question(conflict, conflict, 0, 1)), file;
      for (const part of conflict.parts) {
        if (!part.same) {
          file.append(question(conflict, part, list.indexOf(part), list.length));
          continue;
        }
        const { start, left_out: left, end } = part.same;
        if (start) file.append(el('pre', 'conflict-same', start));
        if (left) file.append(el('div', 'meta conflict-gap', `⋯ ${plural(left, 'line')}`));
        if (end) file.append(el('pre', 'conflict-same', end));
      }
      return file;
    }));
  };

  // Going back in the browser leaves the page this belongs to.
  const leave = () => dialog.close();
  window.addEventListener('popstate', leave);
  dialog.addEventListener('close', () => {
    window.removeEventListener('popstate', leave);
    dialog.remove();
    actions.closed();
  });
  dialog.addEventListener('cancel', e => { if (busy) e.preventDefault(); });
  draw();
  update();
  dialog.append(head, body, foot);
  document.body.append(dialog);
  dialog.showModal();
}
