// Settings pages for what a project can use: agents, skills and MCP servers.
// The server owns the files; every change answers with the refreshed list.
import { button, el, leaveGuard } from './dom.js';
import { modelLabel } from './mission.js';
import { effortLabel } from './models.js';

const WHY = {
  scope_denied: 'Open this page in the app or with the link from bonsai web.',
  unauthorized: 'Your connection expired. Reload the page.',
  project_not_trusted: 'This project is not trusted, so nothing can be added to it. Use All projects instead.',
  library_name_taken: 'That name is already used. Choose another one.',
  library_not_saved: 'Could not save. Check that the settings folder can be written.',
  agent_not_found: 'This agent no longer exists.',
  agent_not_editable: 'This agent is too long to edit here. Change its file instead.',
  invalid_agent: 'Fill in the name, what it is for, and the instructions.',
  unknown_model: 'That model is not available any more. Choose another one.',
  unknown_effort: 'That model does not have this effort. Choose the model again.',
  skill_disabled_globally: 'It is turned off for all projects. Turn it on in ~/.bonsai first.',
  server_not_switchable: 'It is turned off in its settings file.',
  server_list_unreadable: 'The list of turned off servers cannot be read. Fix ~/.bonsai/mcp.disabled.',
  config_not_editable: 'The settings file cannot be extended here. Add the server to it by hand.',
};

export function libraryError(error) {
  // These two come with the exact reason.
  if (error.detail && ['invalid_skill', 'invalid_server'].includes(error.code)) return error.detail;
  return WHY[error.code] ?? `It did not work: ${error.code ?? error.message}`;
}

/** Agents name a model as `connection:model`; the picker uses both parts. */
export function splitModel(selector, effort) {
  if (!selector) return null;
  const at = selector.indexOf(':');
  return { provider_id: selector.slice(0, at), model: selector.slice(at + 1), reasoning: effort ?? 'default' };
}

export function joinModel(choice) {
  return choice ? [choice.provider_id + ':' + choice.model, choice.reasoning && choice.reasoning !== 'default' ? choice.reasoning : null] : [null, null];
}

export function agentModel(selector, effort, none = 'Same as chat') {
  const choice = splitModel(selector, effort);
  return choice ? [modelLabel(choice.model), effortLabel(choice.reasoning)].filter(Boolean).join(' · ') : none;
}

const READ = ['project_info', 'read', 'read_region', 'read_symbol', 'glob', 'grep', 'symbol_search', 'git'];
export const ABILITIES = [['write', 'Change files', ['write', 'edit']], ['run', 'Run commands', ['bash', 'terminal']]];

/** Turns one ability on or off and leaves every other tool alone. */
export function withAbility(tools, names, on) {
  const rest = (tools ?? [...READ, 'skill']).filter(tool => !names.includes(tool));
  return on ? [...rest, ...names] : rest;
}

function toggle(label, on, changed) {
  const hit = el('label', 'hit');
  const input = el('input', 'switch');
  input.type = 'checkbox';
  input.setAttribute('role', 'switch');
  input.setAttribute('aria-label', label);
  input.checked = on;
  input.addEventListener('change', () => changed(input.checked));
  hit.append(input);
  return hit;
}

function field(label, control, help) {
  const row = el(control.matches('input,textarea,select') ? 'label' : 'div', 'field');
  row.append(el('span', '', label), control);
  if (help) row.append(el('span', 'meta', help));
  return row;
}

function input(value = '', attributes = {}) {
  const node = el('input');
  node.type = 'text';
  node.autocomplete = 'off';
  node.spellcheck = false;
  Object.assign(node, attributes);
  node.value = value;
  return node;
}

function segments(label, choices, value, changed) {
  const group = el('div', 'segmented');
  group.setAttribute('role', 'group');
  group.setAttribute('aria-label', label);
  for (const [id, text, disabled] of choices) {
    const pick = button(text, () => {
      for (const other of group.children) other.setAttribute('aria-pressed', String(other === pick));
      changed(id);
    }, '');
    pick.disabled = !!disabled;
    pick.setAttribute('aria-pressed', String(id === value));
    group.append(pick);
  }
  return group;
}

function facts(rows) {
  const list = el('dl', 'facts');
  for (const [label, value, mono] of rows) if (value) list.append(el('dt', '', label), el('dd', mono ? 'mono' : '', value));
  return list;
}

const ORIGINS = { builtin: 'Built in', global: 'All projects', env: 'From the environment' };

/** One page: heading, note, list, and what a failed read or change looks like. */
class LibraryPage {
  constructor(hooks, { title, note, add }) {
    this.hooks = hooks;
    this.node = el('section', 'settings-section library');
    this.head = el('div', 'lib-head');
    this.add = button(add, () => this.create(), 'button primary');
    this.head.append(el('h2', '', title), this.add);
    this.note = el('p', 'meta lib-note', note);
    this.error = el('p', 'error');
    this.error.setAttribute('role', 'alert');
    this.list = el('div');
    this.node.append(this.head, this.note, this.error, this.list);
    this.open = null;
  }

  get api() { return this.hooks.api(); }
  get project() { return this.hooks.project() || 'This project'; }

  /** Read again on every visit: files change outside this page too. */
  async show() {
    // An unsaved edit is still there after a look at another page.
    if (this.dirty) return;
    this.leave?.();
    if (!this.data) this.list.replaceChildren(el('p', 'meta', 'Loading…'));
    try { this.take(await this.read()); }
    catch (error) { this.fail(error); }
  }

  fail(error) {
    this.error.textContent = libraryError(error);
    if (this.data) return;
    this.add.disabled = true;
    this.list.replaceChildren(button('Try again', () => this.show()));
  }

  take(data) {
    this.data = data;
    this.error.textContent = '';
    this.add.disabled = false;
    this.draw();
  }

  /** Runs a change; the old list stays on screen when it fails. */
  async change(request) {
    this.error.textContent = '';
    try {
      this.take(await request);
      return true;
    } catch (error) {
      this.error.textContent = libraryError(error);
      this.draw();
      return false;
    }
  }

  draw() {
    const focused = this.list.contains(document.activeElement) && document.activeElement.getAttribute('aria-label');
    const nodes = [];
    if (!this.data.trusted) {
      nodes.push(el('p', 'warn-note', `${this.project} is not trusted, so what it brings itself is not used or shown here.`));
    }
    const rows = this.rows(this.data);
    for (const origin of ['project', 'global', 'env', 'builtin']) {
      const group = rows.filter(row => row.origin === origin);
      if (!group.length) continue;
      nodes.push(el('h3', 'lib-group', origin === 'project' ? this.project : ORIGINS[origin]));
      for (const row of group) nodes.push(...this.row(row));
    }
    if (!rows.length) nodes.push(el('p', 'meta', this.empty));
    this.list.replaceChildren(...nodes);
    if (focused) [...this.list.querySelectorAll('[aria-label]')].find(node => node.getAttribute('aria-label') === focused)?.focus({ preventScroll: true });
  }

  /** Name and description, one fact, one switch. */
  line({ name, about, middle, enabled, switchable = true, pick, expands }) {
    const row = el('div', 'lib-row');
    row.dataset.off = String(!enabled);
    const title = button('', pick, 'lib-name');
    title.setAttribute('aria-label', name);
    if (expands) title.setAttribute('aria-expanded', String(this.open === name));
    title.append(el('strong', '', name), el('span', 'meta', about));
    title.title = about;
    const mid = el('div', 'mid');
    mid.append(...[middle].flat().filter(Boolean));
    const flip = toggle(name + ' on', enabled, on => this.enable(name, on));
    flip.firstChild.disabled = !switchable;
    if (!switchable) flip.title = 'Turned off or fixed in its own file';
    row.append(title, mid, flip);
    if (this.open === name) row.classList.add('opened');
    return row;
  }

  remove(entry, text, change) {
    const label = 'Remove ' + entry.name;
    const control = button('Remove…', async () => {
      if (!await this.hooks.confirm(label + '?', text, 'Remove')) return;
      if (await this.change(change())) this.add.focus({ preventScroll: true });
    }, 'button quiet danger');
    control.setAttribute('aria-label', label);
    return control;
  }

  expand(name) {
    this.open = this.open === name ? null : name;
    this.draw();
  }

  scope(changed) {
    const trusted = this.data.trusted;
    const start = trusted ? 'project' : 'global';
    changed(start);
    return field('Use it in', segments('Use it in', [['project', this.project, !trusted], ['global', 'All projects']], start, changed));
  }

  /** `steps(dialog)` fills it; the returned element closes with Esc. */
  dialog(title) {
    const node = el('dialog', 'connect lib-dialog');
    const head = el('header');
    const heading = el('h2', '', title);
    const close = button('Close', () => node.close(), 'button quiet');
    head.append(heading, close);
    const body = el('div', 'in');
    const error = el('p', 'error');
    error.setAttribute('role', 'alert');
    const foot = el('footer');
    const form = el('form');
    form.append(head, body, error, foot);
    node.append(form);
    node.setAttribute('aria-label', title);
    document.body.append(node);
    node.addEventListener('close', () => node.remove(), { once: true });
    node.showModal();
    /** Shows one step. `go` runs on Enter and on the main button. */
    const step = (name, parts, label, go, back) => {
      heading.textContent = name;
      node.setAttribute('aria-label', name);
      error.textContent = '';
      body.replaceChildren(...parts);
      const main = el('button', 'button primary', label);
      main.type = 'submit';
      foot.replaceChildren(...(back ? [button('Back', back), main] : [main]));
      form.onsubmit = async event => {
        event.preventDefault();
        if (main.disabled) return;
        main.disabled = true;
        error.textContent = '';
        try { await go(); }
        catch (e) { error.textContent = libraryError(e); }
        finally { main.disabled = false; }
      };
      (body.querySelector('input:not([type=file]),textarea') ?? main).focus();
      return main;
    };
    return { node, step, close: () => node.close() };
  }
}

export class AgentsPage extends LibraryPage {
  constructor(hooks) {
    super(hooks, { title: 'Agents', add: 'New agent', note: 'Bonsai hands work to these agents while you chat. Changes apply to new chats.' });
    this.editor = el('div');
    this.editor.hidden = true;
    this.node.append(this.editor);
    this.empty = 'No agents yet.';
    this.guard = leaveGuard();
  }

  read() { return this.api.agents(); }
  rows({ agents }) { return agents; }
  enable(name, on) { return this.change(this.api.changeAgent({ action: 'enable', name, on })); }

  row(agent) {
    const { models } = agent;
    const text = agentModel(models.model, models.effort);
    const pick = button(text, () => this.hooks.pick(splitModel(models.model, models.effort), choice => {
      const [model, effort] = joinModel(choice);
      this.change(this.api.changeAgent({ action: 'assign', name: agent.name, models: { ...models, model, effort } }));
    }), 'button pick');
    pick.setAttribute('aria-label', `Model for ${agent.name}, ${text}`);
    pick.title = models.model ?? 'Uses the model of the chat';
    return [this.line({ name: agent.name, about: agent.description, middle: pick, enabled: agent.enabled,
      pick: () => this.edit(agent) })];
  }

  create() { this.edit(null); }

  leave() {
    this.editor.hidden = true;
    this.editor.replaceChildren();
    for (const node of [this.head, this.note, this.list]) node.hidden = false;
    this.dirty = false;
    this.guard(0);
  }

  edit(agent) {
    const own = !agent || agent.origin !== 'builtin';
    for (const node of [this.head, this.note, this.list]) node.hidden = true;
    this.error.textContent = '';
    const draft = { models: { model: null, effort: null, fallback_model: null, fallback_effort: null, ...agent?.models }, tools: agent?.tools ?? null, scope: null };
    const back = button('← Agents', async () => {
      if (this.dirty && !await this.hooks.confirm('Leave without saving?', 'Your changes to this agent are not saved.', 'Leave')) return;
      this.leave();
      this.draw();
    }, 'link-button');
    const head = el('div', 'lib-head');
    head.append(el('h2', '', agent?.name ?? 'New agent'));
    const place = el('p', 'meta lib-note', agent ? agent.place ?? agent.description : 'Bonsai decides when to use it from what you write under "What it is for".');
    if (agent?.place) place.classList.add('mono');
    const parts = [];
    const name = input('', { placeholder: 'api-explorer', maxLength: 60 });
    const about = input(agent?.description, { placeholder: 'Finds route handlers and reports file and line', spellcheck: true });
    const body = el('textarea');
    body.rows = 9;
    body.value = agent?.instructions ?? '';
    body.placeholder = 'You are a read-only API explorer. Find …';
    if (!agent) parts.push(field('Name', name), this.scope(scope => { draft.scope = scope; }));
    if (own) parts.push(field('What it is for', about));

    const save = el('button', 'button primary', agent ? 'Save' : 'Create agent');
    save.type = 'submit';
    const status = el('span', 'meta');
    status.setAttribute('role', 'status');
    const touched = () => {
      this.dirty = true;
      this.guard(1);
      save.disabled = own && (!about.value.trim() || !body.value.trim() || (!agent && !name.value.trim()));
      status.textContent = agent ? 'Not saved yet' : '';
    };
    const models = el('div', 'field');
    const drawModels = () => {
      const m = draft.models;
      const line = (key, effort, none) => {
        const text = agentModel(m[key], m[effort], none);
        const pick = button(text, () => this.hooks.pick(splitModel(m[key], m[effort]), choice => {
          [m[key], m[effort]] = joinModel(choice);
          drawModels();
          touched();
        }, none), 'button pick');
        pick.setAttribute('aria-label', (key === 'model' ? 'Model, ' : 'Backup model, ') + text);
        return pick;
      };
      const two = el('div', 'two');
      two.append(line('model', 'effort', 'Same as chat'), line('fallback_model', 'fallback_effort', 'No backup model'));
      models.replaceChildren(el('span', '', 'Model and backup'), two, el('span', 'meta', 'The backup is used when the first model fails.'));
    };
    drawModels();
    parts.push(models);
    if (own) {
      const checks = el('div', 'checks');
      const check = (label, on, changed) => {
        const row = el('label');
        const box = el('input');
        box.type = 'checkbox';
        box.checked = on;
        box.disabled = !changed;
        if (changed) box.addEventListener('change', () => { changed(box.checked); touched(); });
        row.append(box, label);
        checks.append(row);
      };
      check('Read and search the project', true, null);
      for (const [, label, names] of ABILITIES) {
        check(label, names.some(tool => draft.tools?.includes(tool)), on => { draft.tools = withAbility(draft.tools, names, on); });
      }
      parts.push(field('Allowed to', checks, 'Your approval settings still apply.'), field('Instructions', body));
    }
    const foot = el('div', 'edit-foot');
    const cancel = button('Cancel', () => { this.leave(); this.draw(); });
    foot.append(save, cancel, status);
    if (agent && own) {
      const remove = button('Delete…', async () => {
        if (!await this.hooks.confirm(`Delete ${agent.name}?`, `${agent.place} is deleted. Chats that used it stay.`, 'Delete')) return;
        if (await this.change(this.api.changeAgent({ action: 'delete', name: agent.name }))) this.leave();
      }, 'button danger');
      foot.append(remove);
    }
    const form = el('form');
    form.append(back, head, place, ...parts, foot);
    form.addEventListener('input', touched);
    form.addEventListener('submit', async event => {
      event.preventDefault();
      save.disabled = true;
      status.textContent = 'Saving…';
      const saved = await this.change(this.api.changeAgent(own
        ? { action: 'save', name: agent?.name ?? name.value.trim(), ...(agent ? {} : { scope: draft.scope }),
          description: about.value.trim(), instructions: body.value.trim(), ...(draft.tools ? { tools: draft.tools } : {}), models: draft.models }
        : { action: 'assign', name: agent.name, models: draft.models }));
      save.disabled = false;
      status.textContent = '';
      if (saved) this.leave();
      else this.error.scrollIntoView({ block: 'nearest' });
    });
    if (agent?.editable === false) {
      for (const node of form.querySelectorAll('input,textarea')) node.disabled = true;
      save.hidden = true;
      place.textContent += ' · too long to edit here, change the file instead';
    }
    this.editor.replaceChildren(form);
    this.editor.hidden = false;
    save.disabled = true;
    (agent ? back : name).focus({ preventScroll: true });
  }
}

export class SkillsPage extends LibraryPage {
  constructor(hooks) {
    super(hooks, { title: 'Skills', add: 'Add skill', note: 'Instructions bonsai opens when a task needs them. Changes apply to new chats.' });
    this.texts = new Map();
    this.empty = 'No skills yet.';
  }

  read() {
    this.texts.clear();
    return this.api.skills();
  }
  rows({ skills }) { return skills; }
  enable(name, on) { return this.change(this.api.changeSkill({ action: 'enable', name, on })); }

  row(skill) {
    const line = this.line({ name: skill.name, about: skill.description, enabled: skill.enabled, expands: true,
      middle: skill.enabled && !skill.active && skill.hint ? el('span', 'from', skill.hint) : null, pick: () => this.look(skill.name) });
    if (this.open !== skill.name) return [line];
    const more = el('div', 'lib-more');
    const text = this.texts.get(skill.name);
    if (skill.place) more.append(el('span', 'meta mono', skill.place));
    more.append(el('pre', '', text ?? 'Loading…'));
    if (skill.place) {
      const actions = el('div', 'actions');
      actions.append(this.remove(skill, `${skill.place} is deleted.`, () => this.api.changeSkill({ action: 'delete', name: skill.name })));
      more.append(actions);
    }
    return [line, more];
  }

  async look(name) {
    this.expand(name);
    if (this.open !== name || this.texts.has(name)) return;
    try {
      const skill = await this.api.skill(name);
      this.texts.set(name, skill.body.trim() + (skill.truncated ? '\n\n… The rest is cut here.' : ''));
    } catch (error) { this.texts.set(name, libraryError(error)); }
    if (this.open === name) this.draw();
  }

  create() {
    const dialog = this.dialog('Add skill');
    let scope;
    const use = this.scope(value => { scope = value; });
    const text = el('textarea');
    text.rows = 9;
    text.spellcheck = false;
    text.className = 'mono';
    text.placeholder = '---\nname: release\ndescription: Build, check and publish this project\n---\n\nFollow the release checklist…';
    const file = el('input');
    file.type = 'file';
    file.accept = '.md,text/markdown,text/plain';
    file.hidden = true;
    file.addEventListener('change', async () => {
      if (file.files[0]) text.value = await file.files[0].text();
      text.focus();
    });
    const choose = button('Choose a file…', () => file.click(), 'button');
    const source = el('div', 'field');
    const top = el('div', 'field-head');
    top.append(el('span', '', 'SKILL.md'), choose, file);
    text.setAttribute('aria-label', 'Contents of SKILL.md');
    source.append(top, text, el('span', 'meta', 'Choose the file or paste its contents.'));
    const write = () => dialog.step('Add skill', [source, use], 'Review', async () => {
      const skill = await this.api.changeSkill({ action: 'review', content: text.value });
      if (skill.taken) throw { code: 'library_name_taken' };
      const where = scope === 'project' ? this.project : 'All projects';
      dialog.step('Read it before adding', [
        facts([['Name', skill.name], ['Used for', skill.description], ['Used in', where + (skill.conditional ? ', only when its condition fits' : '')]]),
        el('pre', '', skill.body.trim() + (skill.truncated ? '\n\n… The rest is cut here.' : '')),
        el('p', 'warn-note', 'Bonsai follows these instructions as if you wrote them. Add only what you have read.'),
      ], 'Add skill', async () => {
        this.take(await this.api.changeSkill({ action: 'add', scope, content: text.value }));
        dialog.close();
      }, write);
    });
    write();
  }
}

/** Splits a command line the way a shell would, without running one. */
export function commandWords(text) {
  const words = [];
  let word = '', open = '', started = false;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (open) {
      if (c === open) open = '';
      else if (c === '\\' && open === '"' && '"\\'.includes(text[i + 1])) word += text[++i];
      else word += c;
    } else if (c === '"' || c === "'") { open = c; started = true; }
    else if (c === '\\' && i + 1 < text.length) { word += text[++i]; started = true; }
    else if (/\s/.test(c)) {
      if (started || word) words.push(word);
      word = '';
      started = false;
    } else word += c;
  }
  if (open) return null;
  if (started || word) words.push(word);
  return words;
}

export class McpPage extends LibraryPage {
  constructor(hooks) {
    super(hooks, { title: 'MCP servers', add: 'Add server', note: 'Extra tools for bonsai. They follow your approval settings. Changes apply to new chats.' });
    this.checks = new Map();
    this.empty = 'No servers yet.';
  }

  read() { return this.api.mcp(); }
  rows({ servers }) { return servers; }
  enable(name, on) {
    this.checks.delete(name);
    return this.change(this.api.changeMcp({ action: 'enable', name, on }));
  }

  draw() {
    super.draw();
    for (const problem of this.data.problems) {
      this.list.prepend(el('p', 'warn-note', `${problem.place}: ${problem.message}`));
    }
  }

  row(server) {
    const check = this.checks.get(server.name);
    const stdio = server.transport === 'stdio';
    const state = !server.enabled ? 'Off' : check === 'busy' ? 'Connecting…'
      : check?.status === 'connected' ? `Connected · ${check.tools.length} ${check.tools.length === 1 ? 'tool' : 'tools'}`
      : check ? 'Did not connect' : 'On';
    const line = this.line({ name: server.name, about: stdio ? 'Runs on this computer' : 'Web address', enabled: server.enabled,
      switchable: server.switchable, expands: true, pick: () => this.expand(server.name),
      middle: el('span', 'from' + (server.enabled && check?.status === 'failed' ? ' bad' : ''), state) });
    if (this.open !== server.name) return [line];
    const more = el('div', 'lib-more');
    more.append(facts([[stdio ? 'Command' : 'Address', server.target, true],
      [stdio ? 'Gets from your environment' : 'Headers', server.secrets.join(', '), true],
      ['Tools', check?.tools?.map(tool => tool.name ?? tool).join(', ')],
      ['Allowed tools', server.allow_tools?.length ? server.allow_tools.join(', ') : ''],
      ['Problem', check?.status === 'failed' ? check.message : '']]));
    const actions = el('div', 'actions');
    const test = button(check?.status === 'failed' ? 'Try again' : stdio ? 'Start and check' : 'Check connection', () => this.check(server.name));
    test.disabled = check === 'busy' || !server.enabled;
    test.setAttribute('aria-label', 'Check ' + server.name);
    actions.append(test);
    if (stdio) actions.append(el('span', 'meta', 'Checking starts the program once.'));
    if (server.origin !== 'env') {
      actions.append(this.remove(server, `It is taken out of the settings of ${server.origin === 'project' ? this.project : 'all projects'}. You can add it again later.`,
        () => this.api.changeMcp({ action: 'delete', name: server.name })));
    }
    more.append(actions);
    return [line, more];
  }

  async check(name) {
    this.checks.set(name, 'busy');
    this.draw();
    let result;
    try { result = await this.api.changeMcp({ action: 'check', name }); }
    catch (error) { result = { status: 'failed', message: libraryError(error) }; }
    this.checks.set(name, result);
    this.draw();
  }

  create() {
    const dialog = this.dialog('Add MCP server');
    let scope, kind = 'http';
    const use = this.scope(value => { scope = value; });
    const name = input('', { placeholder: 'context7', maxLength: 60 });
    const target = input('', { placeholder: 'https://mcp.example.com/mcp', className: 'mono' });
    const secret = input('', { placeholder: 'EXAMPLE_TOKEN', className: 'mono' });
    const targetField = field('Address', target);
    const secretField = field('Key, if it needs one', secret, '');
    const help = el('span', 'meta');
    secretField.append(help);
    const words = () => {
      const http = kind === 'http';
      targetField.firstChild.textContent = http ? 'Address' : 'Command';
      target.placeholder = http ? 'https://mcp.example.com/mcp' : 'npx -y @modelcontextprotocol/server-filesystem ./docs';
      help.textContent = http ? 'The name of the environment variable that holds it. Never paste the key itself.'
        : 'Names of environment variables to pass on, separated by spaces. Never paste the key itself.';
    };
    const where = field('Where it runs', segments('Where it runs', [['http', 'Web address'], ['stdio', 'On this computer']], kind, id => { kind = id; words(); target.focus(); }));
    words();
    const finish = async server => {
      this.take(await this.api.changeMcp({ action: 'add', scope, name: name.value.trim(), server, ...(server.transport === 'stdio' ? { confirmed: true } : {}) }));
      dialog.close();
      this.open = name.value.trim();
      this.check(this.open);
    };
    const write = () => dialog.step('Add MCP server', [where, field('Name', name), targetField, secretField, use], 'Continue', async () => {
      if (!name.value.trim() || !target.value.trim()) throw { code: 'invalid_server', detail: `Fill in the name and the ${kind === 'http' ? 'address' : 'command'}.` };
      if (kind === 'http') return finish({ transport: 'http', url: target.value.trim(), ...(secret.value.trim() ? { token_env: secret.value.trim() } : {}) });
      const parts = commandWords(target.value);
      if (!parts?.length) throw { code: 'invalid_server', detail: 'The command has a quote that is not closed.' };
      const [command, ...args] = parts;
      const env = secret.value.split(/[\s,]+/).filter(Boolean);
      dialog.step('Start this program?', [
        el('p', '', 'Bonsai will start this program now and with every new chat:'),
        el('pre', '', parts.map(part => /^[\w@%+=:,./-]+$/.test(part) ? part : JSON.stringify(part)).join('\n  ')),
        facts([['Used in', scope === 'project' ? this.project : 'All projects'], ['Gets', env.join(', '), true]]),
        el('p', 'warn-note', 'It runs with your user account. Continue only if you trust it.'),
      ], 'Add and start', () => finish({ transport: 'stdio', command, args, env }), write);
    });
    write();
  }
}
