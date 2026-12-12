// Model choices from `GET /models`: every model of every authorized
// connection. Shared by the top-bar picker, the New agent box and ⌘K.

/**
 * @typedef {{ provider_id: string, model: string }} Selection
 * @typedef {{ default: Selection, groups: { provider_id: string, label: string, models: string[] }[] }} Models
 */

/** Option values carry both parts; model ids may contain `/` or `:`. */
export function choiceValue(providerId, model) {
  return JSON.stringify([providerId, model]);
}

/** @returns {Selection|null} */
export function parseChoice(value) {
  try {
    const parsed = JSON.parse(value);
    if (Array.isArray(parsed) && parsed.length === 2 && parsed.every((part) => typeof part === 'string')) {
      return { provider_id: parsed[0], model: parsed[1] };
    }
  } catch {
    // Not a model choice (the "default" option).
  }
  return null;
}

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

/** @param {Models|null} models @param {string} providerId */
export function providerLabel(models, providerId) {
  return models?.groups.find((g) => g.provider_id === providerId)?.label ?? providerId;
}

/** The connection already appears in the option group. Only drop its
 * exact prefix when doing so still gives the user a unique choice. */
export function pickerLabel(provider, model, offered) {
  const prefix = provider + '/';
  if (!model.startsWith(prefix)) return model;
  const short = model.slice(prefix.length);
  return short && !offered.has(short) ? short : model;
}

/**
 * Fills a <select> with one <optgroup> per connection. `current` that is no
 * longer offered stays visible, disabled, so the picker never lies about
 * what the session runs on. `defaultLabel` adds a leading "use the
 * server's default" option (value "").
 * @param {HTMLSelectElement} select
 * @param {Models} models
 * @param {Selection|null} current
 * @param {string} [defaultLabel]
 */
export function fillModelSelect(select, models, current, defaultLabel) {
  const nodes = [];
  if (defaultLabel) {
    const option = document.createElement('option');
    option.value = '';
    option.textContent = defaultLabel;
    nodes.push(option);
  }
  if (current && !isOffered(models, current.provider_id, current.model)) {
    const option = document.createElement('option');
    option.value = choiceValue(current.provider_id, current.model);
    option.textContent = `${current.model} (not available)`;
    option.disabled = true;
    nodes.push(option);
  }
  for (const group of models.groups) {
    const optgroup = document.createElement('optgroup');
    optgroup.label = group.label;
    const offered = new Set(group.models);
    for (const model of group.models) {
      const option = document.createElement('option');
      option.value = choiceValue(group.provider_id, model);
      option.textContent = pickerLabel(group.provider_id, model, offered);
      option.title = model;
      optgroup.append(option);
    }
    nodes.push(optgroup);
  }
  select.replaceChildren(...nodes);
  select.value = current ? choiceValue(current.provider_id, current.model) : '';
}
