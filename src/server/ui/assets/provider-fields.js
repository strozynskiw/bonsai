// Shared verbatim with the local desktop setup window through initialization_script.
// This widget knows field types, not providers or authorization methods.
globalThis.BonsaiProviderFields = (root, schema) => {
  const inputs = new Map();
  root.replaceChildren();
  for (const field of schema.fields) {
    const row = document.createElement('label');
    row.textContent = field.label;
    const input = document.createElement(field.kind === 'select' ? 'select' : 'input');
    input.setAttribute('aria-label', field.label);
    input.required = field.required;
    if (field.kind === 'select') {
      for (const option of field.options) input.append(new Option(option.label, option.id));
    } else {
      // Endpoint normalization accepts bare hosts too; validation lives in Rust.
      input.type = field.kind === 'url' ? 'text' : field.kind;
      if (field.kind === 'url') input.inputMode = 'url';
      input.setAttribute('autocapitalize', 'none');
      input.autocomplete = 'off';
      input.spellcheck = false;
      if (field.min != null) input.min = String(field.min);
      if (field.max != null) input.max = String(field.max);
    }
    input.value = field.value;
    row.append(input);
    root.append(row);
    inputs.set(field.id, input);
  }
  return {
    inputs,
    values: () => Object.fromEntries(schema.fields.map(field => {
      const value = inputs.get(field.id).value;
      return [field.id, field.kind === 'number' ? (value ? Number(value) : null) : value];
    })),
    clearSecrets: values => {
      for (const field of schema.fields) if (field.kind === 'password') {
        inputs.get(field.id).value = '';
        if (values) values[field.id] = '';
      }
    },
  };
};

// Both first launch and the workspace use the operator's catalog. Search only
// public labels and connection methods, never field values or credentials.
globalThis.BonsaiProviderPicker = (root, providers, select, startup = false) => {
  const make = (tag, text) => {
    const node = document.createElement(tag);
    if (text) node.textContent = text;
    return node;
  };
  const search = make('input');
  search.type = 'search';
  search.placeholder = 'Search providers';
  search.setAttribute('aria-label', search.placeholder);
  search.autocomplete = 'off';
  search.spellcheck = false;
  const list = make('div');
  list.className = 'provider-options';
  const empty = make('p', 'No providers found. Try a different name.');
  empty.setAttribute('role', 'status');
  root.replaceChildren(search, list);
  const methods = {codex:'Codex CLI login', key:'API key', endpoint:'Custom endpoint', endpoint_key:'Endpoint + API key'};
  const aliases = {codex:'openai chatgpt', anthropic:'claude', openai:'gpt', 'openai-compatible':'local ollama lm studio'};
  const entries = [];
  for (const ready of startup ? [true, false] : [false, true]) {
    const group = make('section');
    group.append(make('h3', ready ? 'Connected' : 'Available providers'));
    const matches = providers.filter(p => (p.method === 'ready') === ready);
    for (const p of matches.sort((a,b) => a.label.localeCompare(b.label))) {
      const row = make('button');
      row.type = 'button';
      const method = methods[p.setup_method ?? p.settings.method] || 'API key';
      const label = make('span', p.label);
      label.append(make('small', method));
      row.append(label, make('span', ready ? startup ? 'Use' : 'Manage' : 'Connect'));
      row.onclick = () => select(p);
      group.append(row);
      entries.push({row, text:[p.id, p.label, aliases[p.id], method].join(' ').toLowerCase()});
    }
    if (matches.length) list.append(group);
  }
  const sections = [...list.children];
  list.append(empty);
  const visible = () => entries.filter(item => !item.row.hidden);
  search.oninput = () => {
    const words = search.value.toLowerCase().trim().split(/\s+/);
    for (const item of entries) item.row.hidden = !words.every(w => item.text.includes(w));
    for (const group of sections) group.hidden = !group.querySelector('button:not([hidden])');
    empty.hidden = !!visible().length;
    list.scrollTop = 0;
  };
  search.oninput();
  root.onkeydown = e => {
    if (e.isComposing || e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.key === 'Enter' && e.target === search) {
      e.preventDefault();
      if (!e.repeat) visible()[0]?.row.click();
    }
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    e.preventDefault();
    const nodes = [search, ...visible().map(item => item.row)];
    nodes[nodes.indexOf(e.target) + (e.key === 'ArrowDown' ? 1 : -1)]?.focus();
  };
  return search;
};

globalThis.BonsaiProviderHint = p => {
  const setup = p.settings.method === 'key'
    ? 'Paste a key from your ' + p.label + ' account. The first request checks the key.'
    : p.settings.instruction;
  const warning = p.method === 'ready' && p.setup_method === 'endpoint'
    ? ' Leaving the key blank removes the saved key.' : '';
  return setup + warning + ' This becomes the default for new chats unless a model is pinned.';
};
