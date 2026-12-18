const byId = id => document.getElementById(id);
const invoke = reply => window.__TAURI_INTERNALS__.invoke('provider_setup', { reply });
const form = byId('setup');
const picker = byId('picker');
const fields = byId('fields');
const back = byId('back');
const cancel = byId('cancel');
const submit = byId('submit');
const error = byId('error');
let editor, choice;

function showChoice(provider) {
  choice = provider;
  const ready = provider.method === 'ready';
  picker.hidden = true;
  back.hidden = submit.hidden = false;
  fields.hidden = ready;
  byId('heading').textContent = (ready ? 'Use ' : 'Connect ') + provider.label;
  editor = globalThis.BonsaiProviderFields(fields, ready ? { fields: [] } : provider.settings);
  error.textContent = '';
  submit.textContent = ready ? 'Open folder' : 'Connect and open';
  byId('hint').textContent = ready
    ? 'Use this connection for this project. Your default provider stays the same.'
    : globalThis.BonsaiProviderHint(provider);
  (fields.querySelector('input:invalid') ?? fields.querySelector('input') ?? submit).focus();
}

function showError() {
  byId('loading').hidden = true;
  form.hidden = false;
  cancel.disabled = false;
  back.disabled = fields.disabled = submit.disabled = true;
  error.textContent = 'Could not reach Bonsai. Close this project and reopen the folder.';
}

window.refreshSetup = async () => {
  try {
    const data = await invoke(null);
    if (!data) return;
    byId('folder').textContent = byId('folder').title = data.folder;
    const current = data.providers.find(p => p.id === data.current);
    const search = globalThis.BonsaiProviderPicker(picker, data.providers, showChoice, true);
    function showList() {
      editor?.clearSecrets();
      editor = choice = null;
      fields.replaceChildren();
      fields.hidden = back.hidden = submit.hidden = true;
      picker.hidden = false;
      error.textContent = '';
      byId('heading').textContent = 'Choose a provider';
      byId('hint').textContent = data.providers.some(p => p.method === 'ready')
        ? 'Use a connected provider or add a new one.'
        : 'Connect a service to use its models in this folder.';
      search.focus();
    }
    back.onclick = showList;
    byId('loading').hidden = true;
    form.hidden = false;
    cancel.disabled = back.disabled = fields.disabled = submit.disabled = false;
    if (data.error && current) showChoice(current);
    else showList();
    error.textContent = data.error || '';
  } catch {
    showError();
  }
};

cancel.addEventListener('click', () => {
  editor?.clearSecrets();
  window.__TAURI_INTERNALS__.invoke('plugin:window|close').catch(showError);
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && !event.isComposing && !form.hidden) {
    event.preventDefault();
    (back.hidden ? cancel : back).click();
  }
});
form.addEventListener('submit', async event => {
  event.preventDefault();
  if (submit.disabled || !choice) return;
  cancel.disabled = back.disabled = fields.disabled = submit.disabled = true;
  submit.textContent = 'Opening…';
  error.textContent = '';
  const sending = editor;
  const values = { id: choice.id, ...sending.values() };
  sending.clearSecrets();
  try {
    await invoke(values);
  } catch {
    showError();
  } finally {
    sending.clearSecrets(values);
  }
});
window.refreshSetup();
