// Shared settings library and quick drawer. Server policy stays read-only.
import { button, el } from './dom.js';
import { formatCost } from './view.js';
import { NOTIFICATION_KINDS, desktop } from './notify.js';
import { agentDefaults, approvalChoices, modelName, AGENT_FIELDS } from './defaults.js';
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
  if (code === 'scope_denied') return 'Use a workspace-wide read token.';
  if (code === 'unauthorized') return 'Connection expired. Reload.';
  return 'Could not load workspace details. Try Refresh.';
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

    const back = button('← Back', hooks.home, 'link-button settings-back');
    this.status = el('p', 'meta settings-status');
    this.status.setAttribute('role', 'status');
    this.error = el('p', 'error');
    this.error.setAttribute('role', 'alert');
    const workspace = section('Workspace', 'Connected project and trust');
    const providers = section('Providers', 'Available connections');
    providers.body.append(button('+ Connect provider', () => hooks.authorize(), 'button primary'), el('p', 'meta', 'Use an API key, your Codex CLI login or a custom endpoint.'));
    const limits = section('Limits', 'Set by the server operator');
    const notifications = section('Notifications', desktop ? 'Background sessions in this workspace' : 'While this tab is hidden');
    const shortcuts = section('Keyboard shortcuts', 'Navigation keys work outside text fields');
    const mac = /Mac|iPhone|iPad/.test(navigator.platform);
    const mod = mac ? '⌘' : 'Ctrl+';
    const keys = [
      ['Settings', mod + ','], ['Command palette', mod + 'K'], ['Browse palette results', 'Page Up / Page Down'],
      ['Chat commands', '/ at message start'], ['Mention a file', '@ then filename'], ['Send message', 'Enter'], ['New line', 'Shift+Enter'],
      ['Stop run', mod + '.'], ['Focus mode in chat', mod + '\\'], ['Mission control', 'G then M'],
      ['Find sessions or agents', 'G then S'], ['Browse session results', '↑ / ↓ then Enter'],
      ['Inbox', mod + 'I'], ['Move between inbox items', 'J / K'], ['Open focused item', 'Enter'],
      ['Focus first action', 'A'], ['Review changes', 'G then R'], ['Choose model', mod + 'Shift+M'],
      ['Previous / next session', 'K / J'], ['Previous / next request', '[ / ]'],
    ];
    if (desktop) {
      keys.unshift(['Show Bonsai from any app', desktop.shortcut ? (mac ? '⌥⌘B' : 'Ctrl+Alt+B') : 'Unavailable']);
      keys.push(['Open waiting session', mod + (mac ? '⇧J' : 'Shift+J')], ['Open folder', mod + 'O']);
    }
    shortcuts.body.append(rows(keys));

    const about = section('About', 'Bonsai server');
    this.workspace = workspace.body;
    this.limits = limits.body;
    this.about = about.body;
    const master = checkbox('Desktop alerts', desktop ? 'Click an alert to open its chat' : 'Allow this browser to notify you');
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
    const toggleAlerts = async () => {
      this.toggling = true;
      this.master.disabled = this.quickAlerts.disabled = true;
      await this.#change(() => hooks.toggleNotifications(), this.alertError);
      this.toggling = false;
      hooks.changed();
    };
    this.master.addEventListener('change', toggleAlerts);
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
    const appearance = section('Appearance', desktop ? 'Application' : 'This browser');
    const choices = el('div', 'theme-choices');
    this.themes = new Map();
    for (const [id, label] of THEMES) {
      const tile = button('', () => this.#save('theme', id), 'theme-choice');
      const scene = el('span', 'theme-scene ' + id);
      scene.setAttribute('aria-hidden', 'true');
      for (const color of id === 'system' ? ['light', 'dark'] : [id]) {
        const sample = el('span', color);
        sample.append(el('i'), el('i'), el('i'), el('i'));
        scene.append(sample);
      }
      tile.append(scene, el('span', '', label));
      choices.append(tile);
      this.themes.set(id, tile);
    }
    const segment = (name, key, values) => {
      const row = el('div', 'settings-choice');
      const group = el('div', 'pref-group');
      group.setAttribute('role', 'group');
      group.setAttribute('aria-label', name);
      row.append(el('span', '', name), group);
      for (const [id, label] of values) group.append(button(label, () => this.#save(key, id), 'quiet'));
      appearance.body.append(row);
      return value => values.forEach(([id], i) => group.children[i].setAttribute('aria-pressed', String(id === value)));
    };
    appearance.body.append(choices);
    this.showSize = segment('Text size', 'size', TEXT_SIZES);
    this.showDensity = segment('Density', 'density', DENSITIES);
    const motion = checkbox('Reduce motion', 'Limit animation and smooth scrolling throughout Bonsai.');
    this.motion = motion.input;
    motion.input.addEventListener('change', () => this.#save('motion', motion.input.checked));
    const preview = el('div', 'pref-preview');
    preview.append(el('strong', '', 'Bonsai'), el('span', 'meta', '2 files changed'),
      el('p', '', 'Fixed session restore. All 12 tests passed.'));
    appearance.body.append(motion.row, el('p', 'meta', 'Chat preview'), preview);

    this.preferenceError = el('p', 'error');
    this.preferenceError.setAttribute('role', 'alert');
    this.providerList = el('div');
    providers.body.append(this.providerList);
    const defaults = section('Agent defaults', 'Applies to new chats only');
    this.grid = defaults.body;
    this.project = el('strong', 'settings-folder');
    const menu = el('nav', 'settings-nav');
    menu.setAttribute('aria-label', 'Settings');
    const content = el('div', 'settings-content');
    const library = el('div', 'settings-library');
    const page = el('div', 'settings-page');
    head.append(title);
    menu.append(head, el('span', 'meta', 'Application'));
    const pages = [
      ['Appearance', 'M12 3a9 9 0 1 0 .1 0M12 3v18M15 5v14M18 7v10', appearance],
      ['Providers', 'M9 2v6m6-6v6M4 8h16M6 8v4a6 6 0 1 0 12 0V8M12 18v4', providers],
      ['Shortcuts', 'M2 5h20v14H2zM6 10h1m4 0h1m4 0h1M8 15h8', shortcuts],
      ['Agent defaults', 'M3 6h4m4 0h10M3 18h10m4 0h4M7 6a2 2 0 1 0 4 0 2 2 0 1 0-4 0M13 18a2 2 0 1 0 4 0 2 2 0 1 0-4 0', defaults],
      ['Notifications', 'M5 10a7 7 0 1 1 14 0c0 4 2 6 2 7H3c0-1 2-3 2-7Zm5 10q2 2 4 0', notifications],
      ['Project', 'M2 4h7l3 3h10v13H2z', workspace, limits, about],
    ];
    this.tabs = new Map();
    this.show = name => {
      const sections = pages.find(([label]) => label === name).slice(2);
      for (const [label, tab] of this.tabs) tab.setAttribute('aria-pressed', String(label === name));
      this.category.value = name;
      content.replaceChildren(...sections.map(section => section.node));
      page.scrollTop = 0;
    };
    for (const [label, path] of pages) {
      if (label === 'Agent defaults') menu.append(this.project);
      const tab = button('', () => this.show(label), 'quiet');
      const ns = 'http://www.w3.org/2000/svg';
      const svg = document.createElementNS(ns, 'svg');
      svg.setAttribute('viewBox','0 0 24 24');
      svg.setAttribute('aria-hidden','true');
      const line = document.createElementNS(ns, 'path');
      line.setAttribute('d', path);
      svg.append(line);
      tab.append(svg, el('span', '', label));
      this.tabs.set(label, tab);
      menu.append(tab);
    }
    const category = preferenceSelect('Settings', pages.map(([label]) => [label, label]), name => this.show(name));
    this.category = category.input;
    const mobile = el('div', 'settings-mobile');
    mobile.append(category.row, button('Back', hooks.home, 'quiet'));
    menu.append(back);
    workspace.node.append(this.refresh, this.status, this.error);
    page.append(this.preferenceError, content);
    library.append(mobile, menu, page);
    root.replaceChildren(library);
    this.title = title;
    this.show('Appearance');

    const quick = this.quick = el('dialog', 'quick-settings');
    quick.setAttribute('aria-label', 'Quick settings');
    const top = el('div', 'settings-head');
    const close = button('×', () => quick.close(), 'quiet');
    close.setAttribute('aria-label', 'Close quick settings');
    top.append(el('h2', '', 'Quick settings'), close);
    const jump = name => {
      quick.close();
      hooks.open(name);
    };
    this.quickFields = el('div', 'quick-fields');
    this.quickTitle = el('h3');
    const theme = preferenceSelect('Theme', THEMES, v => this.#save('theme', v));
    const size = preferenceSelect('Text size', TEXT_SIZES, v => this.#save('size', v));
    this.theme = theme.input;
    this.size = size.input;
    const alerts = checkbox('Desktop alerts');
    this.quickAlerts = alerts.input;
    alerts.input.addEventListener('change', toggleAlerts);
    this.quickError = el('div', 'error');
    this.quickError.setAttribute('role', 'alert');
    const more = el('div', 'quick-links');
    const connect = button('+ Connect provider', () => hooks.authorize(), 'link-button');
    for (const name of ['Agent defaults','Providers','Notifications','Shortcuts']) {
      const link = button(name, () => jump(name), 'quiet');
      more.append(link);
    }
    quick.append(top, this.quickTitle, this.quickFields, connect, alerts.row,
      el('h3', '', 'Appearance'), theme.row, size.row, this.quickError, more,
      button('All settings', () => jump('Appearance'), 'button'));
    document.body.append(quick);
    quick.addEventListener('click', e => {
      if (e.target === quick && e.clientX < quick.getBoundingClientRect().left) quick.close();
    });
  }

  #save(key, value, project = false) {
    return this.#change(() => this.hooks.save({key, value, project}));
  }

  #agents(saved, models, autonomy, workspace) {
    const groups = models?.groups ?? [];
    const approvals = approvalChoices(autonomy);
    const signature = JSON.stringify([saved, models?.default, approvals, workspace?.path]);
    if (signature === this.agentKey && this.groups === models?.groups) return;
    this.groups = models?.groups;
    this.agentKey = signature;
    const current = this.quick.open ? this.quickFields : this.grid;
    const buttons = () => [...current.querySelectorAll('button,select')];
    const focus = buttons().includes(document.activeElement) && document.activeElement.dataset.field;
    const name = workspace?.name || 'This project';
    this.project.textContent = name;
    this.quickTitle.textContent = name;
    const connections = groups.map(g => {
      const row = el('div', 'provider-connection');
      const info = el('div', '', g.label);
      const count = g.models.length;
      const manage = button('Manage', () => this.hooks.authorize(g.provider_id), 'link-button');
      manage.setAttribute('aria-label', 'Manage ' + g.label);
      info.append(el('div', 'meta', count + (count === 1 ? ' model' : ' models') +
        (models.default?.provider_id === g.provider_id ? ' · Default provider' : '')));
      const status = el('div', 'meta');
      status.setAttribute('role','status');
      info.append(status);
      const test = button('Test connection', () => this.hooks.testProvider(g.provider_id, test, status), 'link-button');
      test.setAttribute('aria-label', 'Test connection to ' + g.label);
      row.append(info, test, manage);
      return row;
    });
    this.providerList.replaceChildren(...(connections.length ? connections :
      [el('p', 'meta', models ? 'No providers connected yet.' : 'Models unavailable.')]));
    this.quickFields.replaceChildren();
    const header = el('div', 'pref-line pref-heading meta');
    header.append(el('span', '', 'Setting'), el('span', '', 'All projects'), el('span', '', name));
    this.grid.replaceChildren(header);
    const app = agentDefaults({app:saved.app}, autonomy);
    const effective = agentDefaults(saved, autonomy);
    for (const [key, label, options] of AGENT_FIELDS) {
      const inherited = !Object.hasOwn(saved.project, key);
      const list = options ?? approvals;
      const field = (project, quick = false) => {
        const scope = project ? name : 'All projects';
        const value = (project ? effective : app)[key];
        const node = el('div', 'pref-field' + (project && !inherited ? ' overridden' : ''));
        const title = el('span', 'meta', quick ? (key === 'model' ? 'New chat model' : 'New chat approvals') : scope);
        const save = v => this.#save(key, v, project);
        let control;
        if (key === 'model') {
          const caption = modelName(value ?? models?.default, models);
          control = button(caption, () => this.hooks.pick(value ?? models?.default, save), 'button');
          if (!groups.length) control.textContent = 'Connect provider';
          control.title = control.textContent;
          control.setAttribute('aria-haspopup','dialog');
        } else {
          control = el('select');
          for (const [id, text, help] of list) {
            const item = el('option', '', text);
            item.value = String(id);
            if (help) item.title = help;
            control.append(item);
          }
          control.value = String(value);
          control.disabled = !list.length;
          control.addEventListener('change', () => save(list[control.selectedIndex][0]));
        }
        control.dataset.field = (project ? 'project-' : 'app-') + key;
        control.disabled ||= project && !workspace?.path;
        const description = (quick ? title.textContent : label) + ' · ' + scope;
        control.setAttribute('aria-label', key === 'model' ? description + ' · ' + control.textContent : description);
        node.append(title, control);
        if (project && inherited) node.append(el('span', 'meta', 'Uses default'));
        else if (project || key === 'model' && value) {
          const reset = button(project ? 'Use default' : 'Use server default', () => save(null), 'link-button');
          reset.setAttribute('aria-label', reset.textContent + ' for ' + label);
          reset.dataset.field = control.dataset.field;
          node.append(reset);
        }
        return node;
      };
      const line = el('div', 'pref-line');
      line.append(el('strong', '', label), field(false), field(true));
      this.grid.append(line);
      if (key === 'model' || key === 'autonomy') this.quickFields.append(field(true, true));
    }
    const summary = approvals.find(([id]) => id === effective.autonomy)?.[2];
    const restricted = (saved.project.autonomy ?? saved.app.autonomy ?? 'ask') !== effective.autonomy;
    const info = restricted ? 'The saved approval level is unavailable here. New agents will ask first.'
      : summary ? 'Approvals in ' + name + ' · ' + summary : 'Waiting for approval levels…';
    this.grid.append(el('p', 'meta', info));
    if (focus) buttons().find(b => b.dataset.field === focus)?.focus({preventScroll:true});
  }

  focus() { (this.category.offsetWidth ? this.category : this.title).focus(); }

  async #change(action, message = this.preferenceError) {
    message.textContent = '';
    try { await action(); }
    catch (error) { message.textContent = typeof error === 'string' ? error : 'Could not save. Check browser storage.'; }
    this.hooks.changed();
  }

  alertStatus({ busy, supported, blocked, enabled, kinds }) {
    if (this.testing) return 'Sending test alert…';
    if (busy) return 'Waiting for notification permission. Check your system prompt.';
    if (!supported) return 'Desktop notifications are unavailable in this browser.';
    if (blocked) return 'Notifications blocked. Allow in browser settings.';
    if (!enabled) return this.test.hidden ? 'Alerts are off.' : 'Turn on alerts to send a test. Your event choices are saved.';
    const help = this.tested ? 'Test sent. No banner? Check system notifications and Do Not Disturb. ' : '';
    return help + (Object.values(kinds).some(Boolean)
      ? 'Choose which events can notify you.'
      : 'All events are off. Select events to receive alerts.');
  }

  render({ about, loading, error, notifications, density, theme, size, motion, saved, models, autonomy }) {
    if (saved) this.#agents(saved, models, autonomy, about?.workspace);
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
        this.workspace.append(name, el('code', 'settings-path', w.path), rows([['Sessions', String(w.session_count)], ['Last activity', activity]]));
        if (desktop?.reviewTrust) {
          this.workspace.append(button('Manage workspace trust…', async () => {
            try { await desktop.reviewTrust(); }
            catch { this.error.textContent = 'Could not open workspace trust. Reopen this folder and try again.'; }
          }));
        } else {
          this.workspace.append(el('p', 'meta', 'To change trust, open this folder in Bonsai Desktop or the terminal app.'));
        }
        this.limits.append(rows(limitRows(about.limits)), el('p', 'meta', 'Set the limit with bonsai web --agents N.'));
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
    this.quickAlerts.checked = this.master.checked;
    this.quickAlerts.disabled = this.master.disabled;
    this.quickError.textContent = this.preferenceError.textContent || this.alertError.textContent ||
      (this.master.disabled ? this.notice.textContent : '');
    this.showDensity(density);
    this.showSize(size);
    for (const [id, tile] of this.themes) tile.setAttribute('aria-pressed', String(id === theme));
    this.motion.checked = motion;
    this.size.value = size;
    this.theme.value = theme;
  }
}
