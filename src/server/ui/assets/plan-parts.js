// The session reducer and the plan outline share revision identities.
// Keep these independent of the canvas and its DOM dependencies.
/** @typedef {import('./plan.js').Plan} Plan */

/**
 * Each part of the document with a stable key, in reading order, and a
 * signature of its content.
 * @param {Plan|null|undefined} plan
 * @returns {{key: string, label: string, sig: string}[]}
 */
export function planParts(plan) {
  if (!plan) return [];
  const parts = [];
  (plan.sections ?? []).forEach((s, i) => parts.push({ key: `section-${i}`, label: s.heading || `Section ${i + 1}`, sig: JSON.stringify(s) }));
  (plan.phases ?? []).forEach((p, i) => parts.push({ key: `phase-${i}`, label: `Phase ${i + 1} · ${p.name}`, sig: JSON.stringify(p) }));
  if (!plan.phases?.length && plan.tasks?.length) parts.push({ key: 'tasks', label: 'Tasks', sig: JSON.stringify(plan.tasks) });
  if (plan.questions?.length) parts.push({ key: 'questions', label: 'Open questions', sig: JSON.stringify(plan.questions) });
  return parts;
}

/**
 * The part the agent changed between two revisions: the last new or changed
 * one, since a writer works top to bottom. Null when nothing changed.
 * @param {Plan|null|undefined} prev @param {Plan|null|undefined} next
 */
export function draftingKey(prev, next) {
  if (!next || (prev && prev.revision === next.revision)) return null;
  const before = new Map(planParts(prev).map((p) => [p.key, p.sig]));
  let changed = null;
  for (const part of planParts(next)) if (before.get(part.key) !== part.sig) changed = part.key;
  return changed;
}
