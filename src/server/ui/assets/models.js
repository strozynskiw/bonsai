import { el, button } from './dom.js';

// Model choices from `GET /models`: every model of every authorized
// connection. Shared by both composers and the command palette.

/**
 * @typedef {{ provider_id: string, model: string }} Selection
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
 */
export function modelChoices(models, current, choose) {
  return models.groups.flatMap(({provider_id, label, models, capabilities}) => {
    const offered = new Set(models);
    return models.map(model => ({
      id: provider_id + '/' + model,
      group: label,
      label: pickerLabel(provider_id, model, offered),
      spec: capabilities?.[model],
      keywords: [provider_id, model, ...capabilityLabels(capabilities?.[model])].join(' '),
      detail: current?.provider_id === provider_id && current.model === model ? 'current' : '',
      run: () => choose({ provider_id, model }),
    }));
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
export function browseModels({palette, $, groups, current, choose, preferences, save, notice, scope}) {
  const tools = $('model-tools'), preview = $('model-spec');
  const remember = (key, id, remove = false) => save({key, value:{id, remove}, project:false});
  const all = modelChoices({groups}, current, pick => {
    choose(pick);
    remember('recentModels', pick.provider_id + '/' + pick.model).catch(() => notice('Could not save recent models.'));
  });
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
    star.hidden = !item;
    compare.hidden = !anchor && !item;
    compare.textContent = anchor ? 'End comparison' : 'Compare';
    const on = !!item && favorites().includes(item.id);
    star.textContent = on ? '★ Saved' : '☆ Favorite';
    star.setAttribute('aria-pressed', String(on));
    preview.replaceChildren();
    for (const row of new Set([anchor, item])) if (row) {
      const line = el('div');
      line.append(el('strong', '', row.group + ' · ' + row.label), el('div', 'meta', modelFacts(row.spec)));
      preview.append(line);
    }
    if (anchor && anchor === item) preview.append(el('span', 'meta', 'Move to another model to compare.'));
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
  palette.open(all, scope, true);
  update();
}
