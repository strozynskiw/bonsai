import './provider-fields.js';
// Credentials stay in the form until submission, then only in the request.
import { button, el } from './dom.js';

export function providerError(error) {
  if (error.code === 'scope_denied') return 'This connection cannot manage providers. Open Bonsai from the desktop app or bonsai web with an operator token.';
  if (error.code === 'unauthorized') return 'Your connection expired. Reload and connect again.';
  if (error.code === 'provider_setup_failed') return error.detail;
  return 'Could not load or save providers. Check the connection and try again.';
}

/** The same dialog serves Settings and /authorize, without changing chat drafts. */
export async function authorizeProvider(api, changed) {
  if (document.querySelector('[data-provider-dialog]')) return;
  const previous = document.activeElement;
  const dialog = el('dialog', 'connect provider-dialog');
  dialog.dataset.providerDialog = '';
  dialog.setAttribute('aria-label', 'Provider authorization');
  const form = el('form');
  const title = el('h2', '', 'Connect a provider');
  const hint = el('p', 'meta', 'Loading providers…');
  const error = el('p', 'error');
  error.setAttribute('role', 'alert');
  hint.setAttribute('role', 'status');
  const fields = el('fieldset');
  const providerRow = el('label', '', 'Provider');
  const provider = el('select');
  provider.setAttribute('aria-label', 'Provider');
  providerRow.append(provider);
  const body = el('div');
  fields.append(providerRow, body);
  let editor;
  const cancel = button('Cancel', () => dialog.close());
  const submit = button('Connect', () => {});
  submit.type = 'submit';
  const actions = el('div', 'confirm-actions');
  actions.append(cancel, submit);
  form.append(title, hint, fields, error, actions);
  dialog.append(form);
  document.body.append(dialog);
  let busy = false;
  let metadata;
  let choice;
  fields.hidden = fields.disabled = submit.disabled = true;
  dialog.addEventListener('cancel', event => { if (busy) event.preventDefault(); });
  dialog.addEventListener('close', () => {
    editor?.clearSecrets();
    dialog.remove();
    if (previous?.isConnected) previous.focus();
  }, { once: true });
  function selectProvider() {
    editor?.clearSecrets();
    error.textContent = '';
    choice = metadata.providers.find(p => p.id === provider.value);
    editor = globalThis.BonsaiProviderFields(body, choice?.settings ?? { fields: [] });
    submit.disabled = !choice;
    submit.textContent = choice?.method === 'ready' ? 'Update connection' : choice?.settings.action ?? 'Connect';
    hint.textContent = choice?.settings.instruction ?? '';
  }

  provider.addEventListener('change', selectProvider);
  form.addEventListener('submit', async event => {
    event.preventDefault();
    if (busy || !choice) return;
    const input = { id: choice.id, replace: true, ...editor.values() };
    editor.clearSecrets();
    busy = fields.disabled = submit.disabled = cancel.disabled = true;
    error.textContent = '';
    try {
      await api.authorizeProvider(input);
      dialog.close();
      changed();
    } catch (e) {
      error.textContent = providerError(e);
    } finally {
      editor.clearSecrets(input);
      busy = fields.disabled = submit.disabled = cancel.disabled = false;
    }
  });
  dialog.showModal();
  cancel.focus();
  try {
    metadata = await api.providers();
    if (!dialog.isConnected) return;
    for (const p of metadata.providers) {
      const option = el('option', '', `${p.label}${p.method === 'ready' ? ' · Connected' : ''}`);
      option.value = p.id;
      provider.append(option);
    }
    provider.value = metadata.current;
    if (!provider.value) provider.selectedIndex = 0;
    fields.hidden = fields.disabled = false;
    selectProvider();
    provider.focus();
  } catch (e) { if (dialog.isConnected) { hint.textContent = ''; error.textContent = providerError(e); } }
}
