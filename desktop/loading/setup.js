const byId = id => document.getElementById(id);
const invoke = reply => window.__TAURI_INTERNALS__.invoke('provider_setup', { reply });
const form = byId('setup');
const provider = byId('provider');
let editor;
const submit = byId('submit');
const error = byId('error');
let prompt;

function showChoice() {
  const choice = prompt.providers.find(p => p.id === provider.value);
  editor?.clearSecrets();
  editor = globalThis.BonsaiProviderFields(byId('fields'), choice.method === 'ready' ? { fields: [] } : choice.settings);
  error.textContent = '';
  byId('cancel').disabled = false;
  provider.disabled = false;
  submit.disabled = false;
  submit.textContent = 'Connect and open';
  const hint = byId('hint');
  if (choice.method === 'ready') {
    submit.textContent = 'Open folder';
    hint.textContent = 'Use this connection for this project. Your default provider stays the same.';
  } else {
    hint.textContent = choice.settings.instruction + ' This becomes your default provider.';
  }
}

function showError() {
  byId('loading').hidden = true;
  form.hidden = false;
  byId('cancel').disabled = false;
  submit.disabled = true;
  error.textContent = 'Could not reach Bonsai. Close this project and reopen the folder.';
}

window.refreshSetup = async () => {
  try {
    const data = await invoke(null);
    if (!data) return;
    prompt = data;
    byId('folder').textContent = byId('folder').title = data.folder;
    const current = data.providers.find(p => p.id === data.current);
    byId('reason').textContent = current && current.method !== 'ready'
      ? 'Bonsai needs access to ' + current.label + '. Connect it or choose another provider.'
      : 'Choose a connection to open this folder.';
    provider.replaceChildren();
    for (const ready of [true, false]) {
      const group = document.createElement('optgroup');
      group.label = ready ? 'Connected' : 'Set up a provider';
      for (const item of data.providers) {
        if ((item.method === 'ready') === ready) group.append(new Option(item.label, item.id));
      }
      if (group.children.length) provider.append(group);
    }
    if (current) provider.value = current.id;
    showChoice();
    error.textContent = data.error || '';
    byId('loading').hidden = true;
    form.hidden = false;
    provider.focus();
  } catch {
    showError();
  }
};

byId('cancel').addEventListener('click', () => {
  editor?.clearSecrets();
  window.__TAURI_INTERNALS__.invoke('plugin:window|close').catch(showError);
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && !event.isComposing && !form.hidden) byId('cancel').click();
});
provider.addEventListener('change', showChoice);
form.addEventListener('submit', async event => {
  event.preventDefault();
  if (submit.disabled) return;
  byId('cancel').disabled = true;
  provider.disabled = true;
  submit.disabled = true;
  submit.textContent = 'Opening…';
  error.textContent = '';
  const values = { id: provider.value, ...editor.values() };
  const sending = invoke(values);
  editor.clearSecrets();
  try {
    await sending;
  } catch {
    showError();
  } finally {
    editor.clearSecrets(values);
  }
});
window.refreshSetup();
