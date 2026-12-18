import './provider-fields.js';
import { button, el } from './dom.js';

export function providerError(error) {
  if (error.code === 'scope_denied') return 'Manage providers in the app or bonsai web with an operator token.';
  if (error.code === 'unauthorized') return 'Your connection expired. Reload and connect again.';
  if (error.code === 'provider_setup_failed') return error.detail;
  return 'Could not load or save providers. Check the connection and try again.';
}

/** Keep drafts and model selection intact until the user chooses a model. */
export async function authorizeProvider(api, refresh, { id, choose, apply } = {}) {
  if (document.querySelector('[data-provider-dialog]')) return;
  const previous = document.activeElement;
  const dialog = el('dialog', 'connect provider-dialog');
  dialog.dataset.providerDialog = '';
  dialog.setAttribute('aria-labelledby', 'provider-title');
  const form = el('form');
  const title = el('h2', '', 'Connect a provider');
  title.id = 'provider-title';
  const hint = el('p', 'meta');
  hint.setAttribute('role', 'status');
  const error = el('p', 'error');
  error.setAttribute('role', 'alert');
  const picker = el('div');
  const fields = el('fieldset');
  const back = button('‹ All providers', showList, 'link-button');
  const cancel = button('Cancel', () => dialog.close());
  const submit = el('button', 'button primary', 'Connect');
  submit.type = 'submit';
  const retry = button('Try again', () => saved ? showModels() : load());
  const actions = el('div', 'confirm-actions');
  actions.append(cancel, retry, submit);
  form.append(back, title, hint, picker, fields, error, actions);
  dialog.append(form);
  document.body.append(dialog);

  let busy = false, editor, choice, search, saved;
  dialog.addEventListener('cancel', event => { if (busy) event.preventDefault(); });
  dialog.addEventListener('close', () => {
    editor?.clearSecrets();
    dialog.remove();
    // A model may already have been chosen before this queued event fires.
    if (previous?.isConnected && document.activeElement === document.body) previous.focus();
  }, { once: true });

  function showList() {
    editor?.clearSecrets();
    editor = choice = null;
    fields.replaceChildren();
    title.textContent = 'Connect a provider';
    hint.textContent = 'Choose a service to add its models to Bonsai.';
    error.textContent = '';
    picker.hidden = false;
    fields.hidden = submit.hidden = back.hidden = true;
    search.focus();
  }

  function edit(p) {
    choice = p;
    picker.hidden = true;
    fields.hidden = submit.hidden = back.hidden = false;
    const ready = p.method === 'ready';
    title.textContent = (ready ? 'Update ' : 'Connect ') + p.label;
    submit.textContent = ready ? 'Update connection' : p.settings.action;
    hint.textContent = globalThis.BonsaiProviderHint(p);
    error.textContent = '';
    editor = globalThis.BonsaiProviderFields(fields, p.settings);
    (fields.querySelector('input:invalid') ?? fields.querySelector('input') ?? submit).focus();
  }

  async function load() {
    retry.hidden = fields.hidden = picker.hidden = submit.hidden = back.hidden = true;
    error.textContent = '';
    hint.textContent = 'Loading providers…';
    try {
      const {providers} = await api.providers();
      if (!dialog.open) return;
      search = globalThis.BonsaiProviderPicker(picker, providers, edit);
      const target = id && providers.find(p => p.id === id);
      if (target) edit(target);
      else showList();
    } catch (e) {
      if (!dialog.open) return;
      hint.textContent = '';
      error.textContent = providerError(e);
      retry.hidden = false;
      retry.focus();
    }
  }

  form.onsubmit = async event => {
    event.preventDefault();
    if (busy || !choice) return;
    const input = { id: choice.id, replace: true, ...editor.values() };
    editor.clearSecrets();
    busy = fields.disabled = submit.disabled = cancel.disabled = back.disabled = true;
    error.textContent = '';
    const action = submit.textContent;
    submit.textContent = 'Connecting…';
    try {
      await api.authorizeProvider(input);
    } catch (e) {
      error.textContent = providerError(e);
      submit.textContent = action;
      busy = fields.disabled = submit.disabled = cancel.disabled = back.disabled = false;
      (fields.querySelector('input:invalid') ?? fields.querySelector('input') ?? submit).focus();
      return;
    } finally {
      editor.clearSecrets(input);
    }
    saved = choice;
    choice = null;
    fields.replaceChildren();
    back.hidden = fields.hidden = submit.hidden = true;
    title.textContent = saved.label + ' saved';
    busy = cancel.disabled = false;
    cancel.textContent = 'Done';
    await showModels();
  };

  async function showModels() {
    retry.hidden = true;
    hint.textContent = 'Refreshing models…';
    cancel.focus();
    const models = await refresh();
    if (!dialog.open) return;
    if (!models) {
      hint.textContent = 'Your connection was saved, but the model list could not load.';
      retry.hidden = false;
      retry.focus();
      return;
    }
    const group = models.groups.find(g => g.provider_id === saved.id);
    const count = group?.models.length;
    hint.textContent = count
      ? count + (count === 1 ? ' model available.' : ' models available.') + ' Existing chats keep their model until you switch.'
      : 'No models available yet. Check the connection in Settings → Providers.';
    if (apply && count && saved.id === id) {
      const reload = button('Apply to chat', () => { dialog.close(); apply(); }, 'button primary');
      actions.append(reload);
      reload.focus();
    } else if (choose && count) {
      const pick = button('Choose model', () => { dialog.close(); choose(group); }, 'button primary');
      actions.append(pick);
      pick.focus();
    }
  }
  dialog.showModal();
  cancel.focus();
  await load();
}

// A model listing may be public. Never equate reachability with chat access.
export async function testConnection(api, id, control, status) {
  if (control.disabled) return;
  control.disabled = true;
  status.textContent = 'Checking the model endpoint…';
  const labels = {
    reachable:'Model endpoint responded. Chat access may still require a valid key.',
    unauthorized:'Login rejected. Update your credentials under Manage.',
    forbidden:'Access denied. Check account permissions or the service endpoint.',
    unsupported:'No model listing available. Check access with a chat.',
    rate_limited:'Rate limited. Try again later.',
    quota:'Check your account quota or billing.',
    timeout:'Timed out. Check the service address and network.',
    unavailable:'Could not list models. Check the endpoint and credentials.',
  };
  try {
    const result = await api.testProvider(id);
    status.textContent = labels[result.status] ?? labels.unavailable;
  } catch (e) {
    status.textContent = e.code === 'scope_denied' ? providerError(e) : 'Test unavailable. Refresh providers and try again.';
  } finally { control.disabled = false; }
}
