import { el, button, segments } from './dom.js';
import { sizePicker, tokens as short } from './context.js';

// Model choices from `GET /models`: every model of every authorized
// connection. Shared by both composers and the command palette.

/**
 * @typedef {{ provider_id: string, model: string, reasoning?: string, context_size?: number }} Selection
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

/** The server's runtime decision, or unknown on older servers. */
export function modelSupportsImages(models, selection) {
  const pick = selection ?? models?.default;
  return models?.groups.find(group => group.provider_id === pick?.provider_id)?.capabilities?.[pick?.model]?.supports_images;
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
      const window = spec?.sizes?.window ?? spec?.context;
      const tight = !chosen && window > 0 && window < used;
      return {
      id: provider_id + '/' + model,
      group: label,
      label: pickerLabel(provider_id, model, offered),
      spec, tight,
      choice: { provider_id, model },
      size: spec?.context ? short(window) : '',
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
 * `sized` also offers the context size, which belongs to the model, not the chat.
 */
export function browseModels({palette, $, groups, current, choose, preferences, save, notice, scope, used = 0, none = '', sized}) {
  const tools = $('model-tools'), preview = $('model-spec');
  const remember = (key, id, remove = false) => save({key, value:{id, remove}, project:false});
  // One effort for the whole visit: moving to another model keeps it when
  // that model has it too.
  let effort = current?.reasoning ?? 'default';
  // A size not saved yet, for the model on screen only.
  let size = null;
  const offered = item => item?.spec?.efforts ?? [];
  const all = modelChoices({groups}, current, pick => {
    const levels = offered({ spec: groups.find(group => group.provider_id === pick.provider_id)?.capabilities?.[pick.model] });
    if (levels.length) pick.reasoning = levels.includes(effort) ? effort : 'default';
    if (size != null) pick.context_size = size;
    choose(pick);
    remember('recentModels', pick.provider_id + '/' + pick.model).catch(() => notice('Could not save recent models.'));
  }, used);
  const adjustable = all.some(item => offered(item).length);
  if (none) all.unshift({ id: '', group: 'Default', label: none, keywords: 'none inherit', detail: current ? '' : 'current', run: () => choose(null) });
  const tabs = segments('Models', [[0, 'All'], [1, 'Favorites'], [2, 'Recent']], 0, i => {
    filter = i;
    update();
    palette.input.focus();
  });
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
    size = null;
    star.hidden = !item?.id;
    compare.hidden = !anchor && !item?.id;
    compare.textContent = anchor ? 'End comparison' : 'Compare';
    const on = !!item && favorites().includes(item.id);
    star.textContent = on ? '★ Saved' : '☆ Favorite';
    star.setAttribute('aria-pressed', String(on));
    palette.showKeys(offered(item).length > 0);
    preview.replaceChildren();
    for (const row of new Set([anchor, item])) if (row?.id) {
      const line = el('div', 'model-facts');
      line.append(el('strong', '', row.group + ' · ' + row.label), el('div', 'meta', modelFacts(row.spec)));
      preview.append(line);
    }
    // The row stays for models without a choice, so the list does not jump.
    if (item?.id && adjustable) preview.append(effortPicker(item));
    const sizes = sized && item?.spec?.sizes;
    if (sizes) preview.append(setting(item, 'Context', ...sizePicker(sizes, used, next => { size = next; })));
    if (anchor && anchor === item) preview.append(el('span', 'meta', 'Move to another model to compare.'));
  }
  /** A labelled row under the facts. Enter means "use this model" on it too. */
  function setting(item, label, ...parts) {
    const row = el('div', 'effort'), controls = el('div', 'effort-controls');
    controls.append(...parts);
    row.append(el('span', 'meta', label), controls);
    row.addEventListener('keydown', event => {
      if (event.key !== 'Enter') return;
      event.preventDefault();
      if (document.activeElement.localName === 'button') document.activeElement.click();
      palette.close();
      item.run();
    });
    return row;
  }
  function effortPicker(item) {
    const levels = offered(item);
    if (!levels.length) return setting(item, 'Effort', el('span', 'meta', 'No setting for this model'));
    return setting(item, 'Effort', segments('Effort', ['default', ...levels].map(id => [id, effortName(id)]),
      levels.includes(effort) ? effort : 'default', id => { effort = id; }));
  }
  function update() {
    decorate();
    const ids = filter === 1 ? favorites() : preferences().recentModels ?? [];
    const lookup = new Map(all.map(c => [c.id, c]));
    const items = filter ? ids.map(id => lookup.get(id)).filter(Boolean) : all;
    palette.replaceModels(items, items.length ? '' : filter === 1 ? 'Favorite a model in All to see it here.' : 'No recent models available.');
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
