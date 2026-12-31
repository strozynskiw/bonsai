// Device preferences are separate from server policy and session state.
import { effortLabel, isOffered, pickerLabel } from './models.js';
import { ISOLATIONS, MODES, LEVEL_LABELS } from './mission.js';
import { WORK_MODES } from './work-mode.js';

export const AGENT_FIELDS = [
  ['model', 'Model'], ['mode', 'Agent', MODES], ['autonomy', 'Approvals'],
  // The field heading already identifies the workspace in both columns.
  ['isolation', 'Workspace', ISOLATIONS.map(([id, label, help]) => [id, id === 'auto' ? 'Automatic' : label, help])],
  ['work_mode', 'Work mode', [[null, 'Same as terminal', 'The mode last chosen in the terminal'], ...WORK_MODES]],
  ['goal', 'Keep working', [[false, 'Off'], [true, 'Until done']]],
];

export function approvalChoices(info) {
  return (info?.levels ?? []).filter(({id}) => id !== 'yolo' && Object.hasOwn(LEVEL_LABELS, id))
    .map(({id, summary}) => [id, LEVEL_LABELS[id], summary]);
}

export function agentDefaults(saved, info) {
  const values = { ...saved.app, ...saved.project };
  const pick = values.model;
  const settings = { model: typeof pick?.provider_id === 'string' && typeof pick.model === 'string'
    ? {provider_id: pick.provider_id, model: pick.model, ...(typeof pick.reasoning === 'string' ? {reasoning: pick.reasoning} : {})} : null };
  for (const [key, , list] of AGENT_FIELDS.slice(1)) {
    const choices = list ?? approvalChoices(info);
    settings[key] = choices.find(([id]) => id === values[key])?.[0] ?? (list ? list[0][0] : 'ask');
  }
  return settings;
}

export function modelName(pick, models) {
  if (!pick) return 'Server default';
  const group = models?.groups.find(g => g.provider_id === pick.provider_id);
  const name = pickerLabel(pick.provider_id, pick.model, new Set(group?.models));
  const effort = effortLabel(pick.reasoning);
  return (group?.label ?? pick.provider_id) + ' · ' + name + (effort ? ' · ' + effort : '') +
    (models && !isOffered(models, pick.provider_id, pick.model) ? ' (unavailable)' : '');
}

export function localDefaults(path, change, storage = localStorage) {
  const read = project => {
    const key = project ? 'bonsai.defaults:' + path : 'bonsai.defaults';
    const values = JSON.parse(storage.getItem(key) || '{}');
    if (!values || typeof values !== 'object' || Array.isArray(values)) throw new Error('Invalid preferences');
    if (change?.project === project) {
      const limit = {reviewed:1000, favorites:100, recentModels:8}[change.key];
      if (limit) {
        const {id, remove} = change.value;
        const list = (values[change.key] ?? []).filter(entry => entry !== id);
        if (!remove) list.unshift(id);
        values[change.key] = list.slice(0, limit);
      } else if (change.value == null) delete values[change.key];
      else values[change.key] = change.value;
      storage.setItem(key, JSON.stringify(values));
    }
    return values;
  };
  if (change?.project && !path) throw 'Wait for project details before saving.';
  return {app:read(false), project:path ? read(true) : {}};
}
