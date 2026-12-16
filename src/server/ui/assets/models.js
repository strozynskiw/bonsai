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
  return models.groups.flatMap(({provider_id, label, models}) => {
    const offered = new Set(models);
    return models.map(model => ({
      id: provider_id + '/' + model,
      group: label,
      label: pickerLabel(provider_id, model, offered),
      keywords: provider_id + ' ' + model,
      detail: current?.provider_id === provider_id && current.model === model ? 'current' : '',
      run: () => choose({ provider_id, model }),
    }));
  });
}
