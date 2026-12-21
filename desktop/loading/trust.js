const byId = id => document.getElementById(id);
const invoke = decision => window.__TAURI_INTERNALS__.invoke('workspace_trust', { decision });
const cancel = byId('cancel');
const grant = byId('grant');
const restrict = byId('restrict');
const error = byId('error');

function fail(reason) {
  error.textContent = typeof reason === 'string' ? reason : 'Close this window and try again.';
  cancel.disabled = false;
  cancel.focus();
}

async function choose(decision) {
  grant.disabled = restrict.disabled = cancel.disabled = true;
  try { await invoke(decision); }
  catch (reason) { fail(reason); }
}

cancel.onclick = () => window.__TAURI_INTERNALS__.invoke('plugin:window|close').catch(fail);
grant.onclick = () => choose('trusted');
restrict.onclick = () => choose('restricted');
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && !event.isComposing) cancel.click();
});
byId('trust').onsubmit = event => event.preventDefault();

invoke(null).then(({ folder, current, busy }) => {
  byId('root').textContent = folder;
  if (current === null) {
    grant.disabled = restrict.disabled = false;
    restrict.focus();
    return;
  }
  const trusted = current === 'trusted';
  byId('heading').textContent = trusted ? 'This folder is trusted' : 'This folder is restricted';
  if (trusted) {
    byId('hint').textContent = 'Restricting this folder turns off project settings and instructions. You can still chat, edit files and review changes.';
  }
  byId('notice').textContent = busy
    ? 'Finish running tasks and pending approvals, then open this window again.'
    : 'Changing trust reopens this project. Save unsent drafts first. Other open projects stay connected.';
  grant.hidden = trusted;
  restrict.hidden = !trusted;
  const change = trusted ? restrict : grant;
  change.textContent = trusted ? 'Restrict and reopen' : 'Trust and reopen';
  change.disabled = busy;
  cancel.focus();
}).catch(fail);
