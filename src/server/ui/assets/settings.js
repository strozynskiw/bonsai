// Workspace settings (SPEC §5.7). Server policy is read-only; notification
// choices and density are local to this browser and never grant authority.
import { button, el } from './dom.js';
import { formatCost } from './view.js';
import { NOTIFICATION_KINDS, desktop } from './notify.js';
import { THEMES } from './theme.js';

const DENSITY_KEY = 'bonsai.density';
const SIZE_KEY = 'bonsai.textSize';
const TEXT_SIZES = [['standard', 'Standard'], ['large', 'Large'], ['larger', 'Larger']];
export const DENSITIES = [['comfortable', 'Comfortable'], ['compact', 'Compact']];

function textSize(value) {
  return TEXT_SIZES.some(([id]) => id === value) ? value : 'standard';
}

export function loadTextSize(storage) {
  try { return textSize((storage ?? localStorage).getItem(SIZE_KEY)); }
  catch { return 'standard'; }
}

export function saveTextSize(value, storage = localStorage) {
  const size = textSize(value);
  storage.setItem(SIZE_KEY, size);
  return size;
}

export function normalizeDensity(value) {
  return value === 'compact' ? 'compact' : 'comfortable';
}

export function loadDensity(storage) {
  try { return normalizeDensity((storage ?? localStorage).getItem(DENSITY_KEY)); }
  catch { return 'comfortable'; }
}

export function saveDensity(value, storage = localStorage) {
  const density = normalizeDensity(value);
  storage.setItem(DENSITY_KEY, density);
  return density;
}

/** Unknown or missing trust must never look like a grant. */
export function trustLabel(trust) {
  return trust === 'trusted' ? 'Trusted' : trust === 'restricted' ? 'Restricted' : 'Unknown';
}

export function settingsError(code) {
  if (code === 'scope_denied') return 'Workspace details need a workspace-wide read token. Your session access is unchanged.';
  if (code === 'unauthorized') return 'Your connection expired. Reload and connect again to read workspace details.';
  return 'Could not load workspace details. Check the connection and try Refresh.';
}

/** The page shows only policies the connected server actually reports. */
export function limitRows(limits = {}) {
  const agents = Number.isInteger(limits.agents) && limits.agents > 0 ? String(limits.agents) : 'Not reported';
  const loaded = Number.isInteger(limits.loaded) && limits.loaded >= 0 ? String(limits.loaded) : 'Not reported';
  return [
    ['Concurrent agents', agents], ['Loaded agents', loaded],
    ['Daily cost cap', limits.daily_cost_micros === null ? 'No global cap' : typeof limits.daily_cost_micros === 'number' && limits.daily_cost_micros >= 0 ? formatCost(limits.daily_cost_micros) : 'Not reported'],
    ['Idle agents', limits.idle_policy === 'on_demand' ? 'Released when a slot is needed' : 'Not reported'],
  ];
}

function section(title, description) {
  const node = el('section', 'settings-section');
  const head = el('div', 'settings-section-head');
  head.append(el('h2', '', title), el('p', 'meta', description));
  const body = el('div', 'settings-section-body');
  node.append(head, body);
  return { node, body };
}

function rows(values) {
  const list = el('dl', 'settings-values');
  for (const [label, value] of values) list.append(el('dt', '', label), el('dd', '', value));
  return list;
}

function checkbox(label, detail) {
  const row = el('label', 'settings-choice');
  const copy = el('span', 'settings-choice-copy');
  copy.append(el('span', '', label));
  if (detail) copy.append(el('span', 'meta', detail));
  const input = /** @type {HTMLInputElement} */ (el('input'));
  input.type = 'checkbox';
  row.append(copy, input);
  return { row, input };
}

function preferenceSelect(label, choices, changed) {
  const row = el('label', 'settings-select');
  row.append(el('span', '', label));
  const input = /** @type {HTMLSelectElement} */ (el('select'));
  for (const [id, text] of choices) {
    const option = /** @type {HTMLOptionElement} */ (el('option', '', text));
    option.value = id;
    input.append(option);
  }
  input.addEventListener('change', () => changed(input.value));
  row.append(input);
  return { row, input };
}

export class SettingsView {
  constructor(root, hooks) {
    this.hooks = hooks;
    this.summaryKey = '';
    this.toggling = false;
    const head = el('div', 'settings-head');
    const title = el('h1', '', 'Settings');
    title.id = 'settings-title';
    title.tabIndex = -1;
    this.refresh = button('Refresh', hooks.refresh);
    head.append(title, this.refresh);
    const back = button('← Mission control', hooks.home, 'link-button settings-back');
    this.status = el('p', 'meta settings-status');
    this.status.setAttribute('role', 'status');
    this.error = el('p', 'error');
    this.error.setAttribute('role', 'alert');
    const workspace = section('Workspace', 'Connected project and trust');
    const providers = section('Providers', 'Connect models for this and other projects');
    providers.body.append(button('Manage providers…', hooks.authorize), el('p', 'meta', 'Add an API key, import a Codex login, or configure a compatible endpoint.'));
    const limits = section('Limits', 'Set by the server operator');
    const notifications = section('Notifications', desktop ? 'Background sessions in this workspace' : 'Only while this tab is in the background');
    const shortcuts = section('Keyboard shortcuts', 'Navigation keys work outside text fields');
    const mac = /Mac|iPhone|iPad/.test(navigator.platform);
    const mod = mac ? '⌘' : 'Ctrl+';
    const keys = [
      ['Command palette', mod + 'K'], ['Browse palette results', 'Page Up / Page Down'],
      ['Chat commands', '/ at message start'], ['Mention a file', '@ then filename'], ['Send message', mod + 'Enter'],
      ['Stop run', mod + '.'], ['Focus mode in chat', mod + '\\'], ['Mission control', 'G then M'],
      ['Find sessions or agents', 'G then S'], ['Browse session results', '↑ / ↓ then Enter'],
      ['Previous / next session', 'K / J'], ['Previous / next request', '[ / ]'],
    ];
    if (desktop) {
      keys.unshift(['Show Bonsai from any app', desktop.shortcut ? (mac ? '⌥⌘B' : 'Ctrl+Alt+B') : 'Unavailable']);
      keys.push(['Open waiting session', mod + (mac ? '⇧J' : 'Shift+J')], ['Open folder', mod + 'O']);
    }
    shortcuts.body.append(rows(keys));
    const appearance = section('Appearance', 'Saved in this browser');
    const about = section('About', 'Connected Bonsai server');
    this.workspace = workspace.body;
    this.limits = limits.body;
    this.about = about.body;
    const master = checkbox('Desktop alerts', desktop ? 'Open the session by clicking its alert' : 'Allow this browser to notify you');
    this.master = master.input;
    this.notice = el('p', 'meta');
    this.notice.setAttribute('role', 'status');
    const kinds = el('fieldset', 'settings-kinds');
    kinds.append(el('legend', 'visually-hidden', 'Notification events'));
    this.kindInputs = new Map();
    for (const [id, label, detail] of NOTIFICATION_KINDS) {
      const choice = checkbox(label, detail);
      choice.input.addEventListener('change', () => this.#change(() => hooks.setNotificationKind(id, choice.input.checked), this.alertError));
      this.kindInputs.set(id, choice.input);
      kinds.append(choice.row);
    }
    this.master.addEventListener('change', async () => {
      this.toggling = true;
      this.master.disabled = true;
      await this.#change(() => hooks.toggleNotifications(), this.alertError);
      this.toggling = false;
      hooks.changed();
    });
    this.alertError = el('p', 'error');
    this.alertError.setAttribute('role', 'alert');
    this.testError = el('p', 'error');
    this.testError.setAttribute('role', 'alert');
    this.test = button('Send test alert', async () => {
      if (this.testing) return;
      this.testing = this.test.disabled = true;
      this.tested = false;
      hooks.changed();
      this.testError.textContent = '';
      try {
        await hooks.testAlert();
        this.tested = true;
      } catch (error) {
        this.testError.textContent = typeof error === 'string' ? error : 'Could not send the test alert. Try again.';
      } finally {
        this.testing = false;
        hooks.changed();
      }
    });
    notifications.body.append(master.row, this.notice, this.test, this.testError, this.alertError, kinds);
    const theme = preferenceSelect('Theme', THEMES, value => this.#change(() => hooks.setTheme(value)));
    const size = preferenceSelect('Text size', TEXT_SIZES, value => this.#change(() => hooks.setTextSize(value)));
    this.size = size.input;
    const density = preferenceSelect('Density', DENSITIES, value => this.#change(() => hooks.setDensity(value)));
    this.theme = theme.input;
    this.density = density.input;
    appearance.body.append(theme.row, size.row, density.row);
    this.preferenceError = el('p', 'error');
    this.preferenceError.setAttribute('role', 'alert');
    const inner = el('div', 'settings-inner');
    inner.append(back, head, this.status, this.error, workspace.node, providers.node, limits.node, notifications.node, appearance.node, shortcuts.node, about.node, this.preferenceError);
    root.replaceChildren(inner);
    this.title = title;
  }

  focus() { this.title.focus(); }

  async #change(action, message = this.preferenceError) {
    message.textContent = '';
    try { await action(); }
    catch (error) { message.textContent = typeof error === 'string' ? error : 'Could not save this preference. Check browser storage and try again.'; }
    this.hooks.changed();
  }

  alertStatus({ busy, supported, blocked, enabled, kinds }) {
    if (this.testing) return 'Sending test alert…';
    if (busy) return 'Waiting for notification permission. Check your system prompt.';
    if (!supported) return 'Desktop notifications are unavailable in this browser.';
    if (blocked) return 'Notifications are blocked. Allow them for this site in your browser settings.';
    if (!enabled) return this.test.hidden ? 'Alerts are off.' : 'Turn on alerts to send a test. Your event choices are saved.';
    const help = this.tested ? 'Test sent. No banner? Check system notifications and Do Not Disturb. ' : '';
    return help + (Object.values(kinds).some(Boolean)
      ? 'Choose which events can notify you.'
      : 'All events are off. Select at least one to receive session alerts.');
  }

  render({ about, loading, error, notifications, density, theme }) {
    this.refresh.disabled = loading;
    this.status.textContent = loading ? 'Reading workspace details…' : '';
    this.error.textContent = error ? settingsError(error) : '';
    const key = JSON.stringify(about);
    if (key !== this.summaryKey) {
      this.summaryKey = key;
      this.workspace.replaceChildren();
      this.limits.replaceChildren();
      this.about.replaceChildren();
      if (about) {
        const w = about.workspace;
        const name = el('div', 'settings-project-name');
        name.append(el('h3', '', w.name), el('span', `trust-badge ${w.trust === 'trusted' ? 'trusted' : 'restricted'}`, trustLabel(w.trust)));
        const activity = w.last_activity_ms != null ? new Date(w.last_activity_ms).toLocaleString() : 'No activity yet';
        this.workspace.append(name, el('code', 'settings-path', w.path), rows([['Sessions', String(w.session_count)], ['Last activity', activity]]),
          el('p', 'meta', 'Trust is managed in the TUI. Open bonsai in this folder to review or change its trust.'));
        this.limits.append(rows(limitRows(about.limits)), el('p', 'meta', 'These limits are read-only here. To change the agent limit, restart with bonsai web --agents N.'));
        this.about.append(rows([['Bonsai', about.version], ['API', about.api_version]]));
      }
    }
    if (!notifications.enabled) {
      this.tested = false;
      this.testError.textContent = '';
    }
    this.master.checked = notifications.enabled;
    this.test.hidden = !notifications.supported || notifications.blocked || (!!desktop && !desktop.testAlert);
    this.test.disabled = !notifications.enabled || notifications.busy || !!this.testing;
    this.master.disabled = !!this.testing || !notifications.supported || notifications.blocked || notifications.busy || this.toggling;
    this.notice.textContent = this.alertStatus(notifications);
    for (const [id, input] of this.kindInputs) { input.disabled = !!notifications.busy; input.checked = notifications.kinds[id]; }
    this.density.value = density;
    this.size.value = loadTextSize();
    this.theme.value = theme;
  }
}
