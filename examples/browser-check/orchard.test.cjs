// Adapt the input, action and expected result to the UI under test.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const { chromium } = require('playwright-core');

test('Plant shows the typed tree on a phone', { timeout: 20000 }, async t => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'orchard-'));
  let browser;
  t.after(async () => {
    await browser?.close();
    fs.rmSync(home, { recursive: true, force: true });
  });
  browser = await chromium.launch({
    channel: 'chrome',
    env: { HOME: home, XDG_CONFIG_HOME: home, XDG_CACHE_HOME: home, PATH: process.env.PATH },
  });
  const page = await browser.newPage({
    viewport: { width: 355, height: 700 }, acceptDownloads: false, serviceWorkers: 'block',
  });
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on('console', message => { if (message.type() === 'error') errors.push('console error'); });
  page.on('pageerror', () => errors.push('page exception'));
  page.on('response', res => { if (res.status() >= 400) errors.push('HTTP ' + res.status()); });
  page.on('requestfailed', () => errors.push('request failed'));
  // Serve the current local file in memory. No live server or credentials.
  const url = 'http://127.0.0.1:4173/orchard.html';
  await page.context().route('**/*', route => route.request().url() === url
    ? route.fulfill({ path: path.join(__dirname, 'orchard.html'), contentType: 'text/html' })
    : route.abort());
  await page.goto(url);
  await page.getByLabel('Tree').fill('pear');
  await page.getByRole('button', { name: 'Plant' }).click();
  assert.equal(await page.locator('output').textContent(), 'Planted pear');
  assert.deepEqual(errors, []);
});
