import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
// Desktop may have no CLI installed. Only an explicit click opens native review.
let reviews = 0;
globalThis.__BONSAI_DESKTOP__ = { reviewTrust() { reviews++; } };
const { finishError } = await import(`${dir}/finish.js`);
const { checksError } = await import(`${dir}/checks.js`);
const { rewindReason } = await import(`${dir}/rewind.js`);
const { SettingsView } = await import(`${dir}/settings.js`);
const hint = finishError({ code: 'workspace_untrusted' });
assert.match(hint, /Settings → Project → Manage workspace trust/);
assert.doesNotMatch(hint, /bonsai trust|terminal/i);
assert.equal(checksError({ code: 'workspace_untrusted' }), hint);
assert.equal(rewindReason('workspace_untrusted'), hint);

class Element extends EventTarget {
  children = [];
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(name, value) { this[name] = value; }
}
globalThis.document = { createElement: () => new Element(), createElementNS: () => new Element() };
const settings = new SettingsView(new Element(), { home() {}, refresh() {} });
const workspace = { name: 'project', path: '/tmp/project', session_count: 0, trust: 'restricted' };
settings.render({ about: { workspace, limits: {} }, notifications: { enabled: false, kinds: {} } });
const action = settings.workspace.children.find(node => node.type === 'button');
assert.ok(hint.includes(action.textContent));
assert.equal(reviews, 0);
action.dispatchEvent(new Event('click'));
assert.equal(reviews, 1);
assert.equal(settings.workspace.children[0].children[1].textContent, 'Restricted');
