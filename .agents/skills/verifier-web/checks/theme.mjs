import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { Script } from 'node:vm';
const dir = process.argv[2] ?? fileURLToPath(new URL('../../../../src/server/ui/assets', import.meta.url));
const { normalizeTheme, resolveTheme, loadTheme, saveTheme, THEME_KEY } = await import(`${dir}/theme.js`);
const values = new Map();
const storage = { getItem: key => values.get(key) ?? null, setItem: (key, value) => values.set(key, value) };
assert.equal(loadTheme(storage), 'system');
for (const value of ['light', 'dark', 'system']) {
  assert.equal(saveTheme(value, storage), value);
  assert.equal(loadTheme(storage), value);
}
for (const value of [null, '', 'sepia', '<script>', {}]) assert.equal(normalizeTheme(value), 'system');
assert.equal(saveTheme('invalid', storage), 'system');
assert.equal(values.get(THEME_KEY), 'system');
assert.equal(loadTheme({ getItem() { throw new Error('blocked'); } }), 'system');
assert.throws(() => saveTheme('light', { setItem() { throw new Error('blocked'); } }));
assert.equal(resolveTheme('system', true), 'dark');
assert.equal(resolveTheme('system', false), 'light');
assert.equal(resolveTheme('invalid', false), 'light');
assert.equal(resolveTheme('light', true), 'light', 'a manual choice overrides the system');
assert.equal(resolveTheme('dark', false), 'dark');
const css = await readFile(`${dir}/style.css`, 'utf8');
// Private property names can be shorter in the built CSS. The theme
// declarations retain their order. Check every shipped value against the
// source and require one consistent, distinct name per role in both themes.
const source = await readFile(new URL('../../../../src/server/ui/assets/style.css', import.meta.url), 'utf8');
const aliases = new Map();
const readTokens = selector => {
  const tokens = sheet => {
    const block = sheet.match(selector)?.[1];
    assert.ok(block, `missing theme tokens: ${selector}`);
    return Array.from(block.matchAll(/--([\w-]+):\s*(#[\da-f]{6})(?:;|$)/g), ([,name,value]) => [name,value]);
  };
  const expected = tokens(source);
  const shipped = tokens(css);
  assert.equal(shipped.length, expected.length);
  const colors = {};
  for (const [index, [role, color]] of expected.entries()) {
    const [alias, actual] = shipped[index];
    assert.equal(actual, color, role);
    if (aliases.has(role)) assert.equal(alias, aliases.get(role), role);
    aliases.set(role, alias);
    colors[role] = actual;
  }
  assert.equal(new Set(aliases.values()).size, aliases.size, 'two colors share a name');
  return colors;
};
const dark = readTokens(/:root\s*{([^}]*)}/);
const light = readTokens(/:root\[data-theme="?light"?\]\s*{([^}]*)}/);
function luminance(hex) {
  const rgb = hex.slice(1).match(/../g).map(value => parseInt(value, 16) / 255)
    .map(value => value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4);
  return rgb[0] * .2126 + rgb[1] * .7152 + rgb[2] * .0722;
}
function contrast(a, b) {
  const values = [luminance(a), luminance(b)].sort((a,b) => a-b);
  return (values[1] + .05) / (values[0] + .05);
}
for (const [scheme, colors] of [['dark', dark], ['light', light]]) {
  for (const foreground of ['text','text-2','muted','meta','accent','attention','link','terminal','error']) {
    for (const background of ['bg','surface','surface-active']) {
      const ratio = contrast(colors[foreground], colors[background]);
      assert.ok(ratio >= 4.5, `${scheme}: ${foreground} on ${background}: ${ratio.toFixed(2)}`);
    }
  }
  for (const [foreground, background] of [['added','added-bg'],['removed','removed-bg'],['meta','added-bg'],['meta','removed-bg'],['on-accent','accent'],['on-accent','attention']]) {
    assert.ok(contrast(colors[foreground], colors[background]) >= 4.5, `${scheme}: ${foreground} on ${background}`);
  }
  for (const background of ['bg','surface']) assert.ok(contrast(colors['control-border'], colors[background]) >= 3, `${scheme}: control on ${background}`);
}
const html = await readFile(`${dir}/index.html`, 'utf8');
const startup = html.indexOf('src="/ui/theme-init.js"');
assert.ok(startup >= 0 && startup < html.indexOf('href="/ui/style.css"'), 'theme startup precedes the render-blocking stylesheet');
assert.doesNotMatch(html, /<script[^>]*>\s*[^<\s]/, 'startup keeps the no-inline-script policy');
const startupScript = new Script(await readFile(`${dir}/theme-init.js`, 'utf8'), { filename: 'theme-init.js' });
for (const size of ['large', 'larger', 'standard', 'invalid']) {
  const dataset = {};
  startupScript.runInNewContext({
    document: { documentElement: { dataset } }, matchMedia: () => ({ matches: true }),
    localStorage: { getItem: key => key === 'bonsai.textSize' ? size : 'light' },
  });
  assert.equal(dataset.theme, 'light');
  assert.equal(dataset.textSize ?? 'standard', size === 'invalid' ? 'standard' : size);
}
assert.doesNotMatch(css, /font(?:-size)?:\s*\d+(?:\.\d+)?px/, 'fixed pixels defeat text size choices');
console.log('theme preferences and contrast checks passed');
