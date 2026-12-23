import { el, button } from './dom.js';
import { tokens as short } from './context.js';

// Model choices from `GET /models`: every model of every authorized
// connection. Shared by both composers and the command palette.

/**
 * @typedef {{ provider_id: string, model: string, reasoning?: string }} Selection
 * @typedef {{ default: Selection, groups: { provider_id: string, label: string, models: string[] }[] }} Models
 */

/** Use the catalog-backed choice without rewriting the session's saved id.
 * Older servers and unavailable models retain the original selection.
 * @returns {Selection|null} */
export function sessionSelection(summary) {
  if (typeof summary?.provider_id !== 'string' || typeof summary?.model !== 'string') return null;
  const model = typeof summary.model_choice === 'string' && summary.model_choice
    ? summary.model_choice : summary.model;
  return { provider_id: summary.provider_id, model };
}

const EFFORTS = { default: 'Default', off: 'Off', on: 'On', xhigh: 'Very high' };

/** What to add after a model's name: nothing for its default effort. */
export function effortLabel(id) {
  return !id || id === 'default' ? '' : effortName(id);
}

function effortName(id) {
  return EFFORTS[id] ?? id[0].toUpperCase() + id.slice(1);
}

/** @param {Models|null} models @param {string} providerId @param {string} model */
export function isOffered(models, providerId, model) {
  return !!models?.groups.some((g) => g.provider_id === providerId && g.models.includes(model));
}

/** The connection already appears in the option group. Only drop its
 * exact prefix when doing so still gives the user a unique choice. */
export function pickerLabel(provider, model, offered) {
  const prefix = provider + '/';
  if (!model.startsWith(prefix)) return model;
  const short = model.slice(prefix.length);
  return short && !offered.has(short) ? short : model;
}

/** Preserve provider order and exact IDs even when display names coincide.
 * @param {Models} models
 * @param {Selection|null} current
 * @param {(choice: Selection) => void} choose
 * @param {number} [used] tokens the open chat holds; a smaller model has to compact it first
 */
export function modelChoices(models, current, choose, used = 0) {
  return models.groups.flatMap(({provider_id, label, models, capabilities}) => {
    const offered = new Set(models);
    return models.map(model => {
      const spec = capabilities?.[model];
      const chosen = current?.provider_id === provider_id && current.model === model;
      const tight = !chosen && spec?.context > 0 && spec.context < used;
      return {
      id: provider_id + '/' + model,
      group: label,
      label: pickerLabel(provider_id, model, offered),
      spec, tight,
      choice: { provider_id, model },
      size: spec?.context ? short(spec.context) : '',
      keywords: [provider_id, model, ...capabilityLabels(spec)].join(' '),
      detail: chosen ? 'current' : tight ? 'compacts this chat' : '',
      run: () => choose({ provider_id, model }),
      };
    });
  });
}

export function capabilityLabels(spec) {
  if (!spec) return [];
  const labels = {'tool-call':'Tools', attachment:'Attachments', reasoning:'Reasoning',
    'structured-output':'Structured output', temperature:'Temperature'};
  return (spec.features ?? []).map(f => labels[f] || f);
}

export function modelFacts(spec) {
  const tokens = n => n.toLocaleString('en-US');
  const facts = [spec?.context && tokens(spec.context) + ' context', spec?.output && tokens(spec.output) + ' output',
    ...capabilityLabels(spec), spec?.unverified && 'Unverified'].filter(Boolean);
  return facts.join(' · ') || 'No capability data';
}

// Keep the comparison visible across filters without duplicating picker rows.
/**
 * The one model picker: chats, new chats, defaults and agents all use it.
 * `none` adds a first row that stands for having no model of its own.
 */
export function browseModels({palette, $, groups, current, choose, preferences, save, notice, scope, used = 0, none = ''}) {
  const tools = $('model-tools'), preview = $('model-spec');
  const remember = (key, id, remove = false) => save({key, value:{id, remove}, project:false});
  // One effort for the whole visit: moving to another model keeps it when
  // that model has it too.
  let effort = current?.reasoning ?? 'default';
  const offered = item => item?.spec?.efforts ?? [];
  const all = modelChoices({groups}, current, pick => {
    const levels = offered({ spec: groups.find(group => group.provider_id === pick.provider_id)?.capabilities?.[pick.model] });
    choose(levels.length ? { ...pick, reasoning: levels.includes(effort) ? effort : 'default' } : pick);
    remember('recentModels', pick.provider_id + '/' + pick.model).catch(() => notice('Could not save recent models.'));
  }, used);
  const adjustable = all.some(item => offered(item).length);
  if (none) all.unshift({ id: '', group: 'Default', label: none, keywords: 'none inherit', detail: current ? '' : 'current', run: () => choose(null) });
  const tabs = el('div', 'segmented');
  let filter = 0, selected, anchor;
  const star = button('Favorite', async () => {
    if (!selected || star.disabled) return;
    const id = selected.id;
    star.disabled = true;
    try {
      await remember('favorites', id, favorites().includes(id));
      if (tools.contains(star) && palette.choices.preview === show) {
        if (filter === 1) update();
        else {
          decorate();
          palette.choices.refreshDetails();
          show(selected);
        }
      }
    } catch { preview.textContent = 'Could not save favorites.'; }
    finally { star.disabled = false; }
  }, 'link-button');
  star.title = 'Keep this model under Favorites';
  const compare = button('Compare', () => {
    anchor = anchor ? null : selected;
    show(selected);
    palette.input.focus();
  }, 'link-button');
  const favorites = () => preferences().favorites ?? [];
  const decorate = () => {
    const ids = new Set(favorites());
    for (const item of all) {
      item.current ??= item.detail;
      item.detail = [ids.has(item.id) && '★', item.current].filter(Boolean).join(' ');
    }
  };
  function show(item) {
    selected = item;
    star.hidden = !item?.id;
    compare.hidden = !anchor && !item?.id;
    compare.textContent = anchor ? 'End comparison' : 'Compare';
    const on = !!item && favorites().includes(item.id);
    star.textContent = on ? '★ Saved' : '☆ Favorite';
    star.setAttribute('aria-pressed', String(on));
    preview.replaceChildren();
    for (const row of new Set([anchor, item])) if (row?.id) {
      const line = el('div', 'model-facts');
      line.append(el('strong', '', row.group + ' · ' + row.label), el('div', 'meta', modelFacts(row.spec)));
      preview.append(line);
    }
    // The row stays for models without a choice, so the list does not jump.
    if (item?.id && adjustable) preview.append(effortPicker(item));
    if (anchor && anchor === item) preview.append(el('span', 'meta', 'Move to another model to compare.'));
  }
  function effortPicker(item) {
    const levels = offered(item);
    const row = el('div', 'effort');
    if (!levels.length) {
      row.append(el('span', 'meta', 'No effort setting'));
      return row;
    }
    const group = el('div', 'segmented');
    group.setAttribute('role', 'group');
    group.setAttribute('aria-label', 'Effort');
    const on = levels.includes(effort) ? effort : 'default';
    for (const id of ['default', ...levels]) {
      const pick = button(effortName(id), () => {
        effort = id;
        for (const other of group.children) other.setAttribute('aria-pressed', String(other === pick));
      }, '');
      pick.setAttribute('aria-pressed', String(id === on));
      group.append(pick);
    }
    group.addEventListener('keydown', event => {
      const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
      if (event.key === 'Enter') {
        // Enter always means "use this model", wherever the focus is.
        event.preventDefault();
        document.activeElement.click();
        palette.close();
        item.run();
      } else if (step) {
        event.preventDefault();
        const next = group.children[[...group.children].indexOf(document.activeElement) + step];
        next?.focus();
        next?.click();
      }
    });
    row.append(el('span', 'meta', 'Effort'), group);
    return row;
  }
  function update() {
    decorate();
    const ids = filter === 1 ? favorites() : preferences().recentModels ?? [];
    const lookup = new Map(all.map(c => [c.id, c]));
    const items = filter ? ids.map(id => lookup.get(id)).filter(Boolean) : all;
    [...tabs.children].forEach((tab,i) => tab.setAttribute('aria-pressed', String(i === filter)));
    palette.replaceModels(items, items.length ? '' : filter === 1 ? 'Favorite a model in All to see it here.' : 'No recent models available.');
  }
  for (const [i, label] of ['All', 'Favorites', 'Recent'].entries()) {
    tabs.append(button(label, () => { filter = i; update(); palette.input.focus(); }, ''));
  }
  tools.replaceChildren(tabs, star, compare);
  palette.choices.preview = show;
  palette.choices.onTab = () => {
    const level = preview.querySelector('.effort [aria-pressed="true"]');
    level?.focus();
    return !!level;
  };
  palette.open(all, scope, true);
  update();
}
