const byId = id => document.getElementById(id);
const invoke = reply => window.__TAURI_INTERNALS__.invoke('provider_setup', { reply });
const form = byId('setup');
const provider = byId('provider');
const key = byId('key');
const submit = byId('submit');
const error = byId('error');
let prompt;

function showChoice() {
  const choice = prompt.providers.find(p => p.id === provider.value);
  const endpoint = choice.method === 'endpoint' || choice.method === 'endpoint_key';
  key.value = '';
  byId('keyField').hidden = !endpoint && choice.method !== 'key';
  byId('keyLabel').textContent = choice.method === 'endpoint' ? 'API key (optional)' : 'API key';
  key.required = choice.method === 'key' || choice.method === 'endpoint_key';
  byId('endpointFields').hidden = !endpoint;
  for (const id of ['endpoint', 'model']) {
    const input = byId(id);
    input.value = '';
    input.disabled = !endpoint;
    input.required = endpoint;
  }
  error.textContent = '';
  byId('cancel').disabled = false;
  provider.disabled = false;
  submit.disabled = false;
  submit.textContent = 'Connect and open';
  const hint = byId('hint');
  if (choice.method === 'ready') {
    submit.textContent = 'Open folder';
    hint.textContent = 'Use this connection for this project. Your default provider stays the same.';
  } else if (choice.method === 'codex') {
    hint.textContent = 'Use your local Codex CLI sign-in and make Codex your default provider.';
  } else {
    const storage = {
      keyring: 'Bonsai saves your key in the system keyring.',
      file: 'Bonsai saves your key in a protected file in your Bonsai home.',
      session: 'Your key is available until you close this project.',
    };
    const destination = !endpoint && choice.origin ? choice.origin + ' · ' : '';
    hint.textContent = destination + storage[prompt.persistence] + ' This becomes your default provider.';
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
    byId('folder').textContent = data.folder;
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
  key.value = '';
  window.__TAURI_INTERNALS__.invoke('plugin:window|close').catch(showError);
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && !form.hidden) byId('cancel').click();
});
provider.addEventListener('change', showChoice);
form.addEventListener('submit', async event => {
  event.preventDefault();
  if (submit.disabled) return;
  if (key.required && !key.value.trim()) {
    error.textContent = 'Enter an API key.';
    key.focus();
    return;
  }
  byId('cancel').disabled = true;
  provider.disabled = true;
  submit.disabled = true;
  submit.textContent = 'Opening…';
  error.textContent = '';
  const sending = invoke({
    id: provider.value,
    key: key.value,
    endpoint: byId('endpoint').value,
    model: byId('model').value,
  });
  key.value = '';
  try {
    await sending;
  } catch {
    showError();
  }
});
window.refreshSetup();
