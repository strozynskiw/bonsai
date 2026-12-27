// Run with a fresh verifier workspace. Keep clipboard writes in the test page.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const playwright = require(process.env.BONSAI_PLAYWRIGHT_MODULE || 'playwright-core');

async function check() {
  const root = path.resolve(__dirname, '../../../../target/web-verification');
  const run = fs.realpathSync(path.join(root, 'current'));
  assert.ok(run.startsWith(root + path.sep) && fs.existsSync(path.join(run, 'mock-url')));
  const url = new URL(fs.readFileSync(path.join(run, 'url'), 'utf8').trim());
  assert.equal(url.protocol, 'http:');
  assert.ok(['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname));
  const browser = process.argv.includes('--webkit')
    ? await playwright.webkit.launch() : await playwright.chromium.launch({channel:'chrome'});
  try {
    const page = await browser.newPage({viewport:{width:390,height:844}, reducedMotion:'reduce'});
    page.setDefaultTimeout(15000);
    await page.addInitScript(() => {
      Object.defineProperty(navigator, 'clipboard', {value:{async writeText(text) { window.copied = text; }}});
    });
    await page.goto(url.href);
    await page.fill('#spawn-text:enabled', 'markdown sample');
    await page.press('#spawn-text', 'Enter');
    await page.locator('.snippet:not(.incomplete)').nth(1).waitFor();
    await page.locator('#stop').waitFor({state:'hidden'});
    const code = page.locator('.snippet pre').first();
    const wrap = page.getByRole('button', {name:'Wrap lines'}).first();
    const source = await code.textContent();
    assert.match(source, /\n    return subprocess/);
    const size = () => page.locator('.assistant .body').first().evaluate(n => parseFloat(getComputedStyle(n).fontSize));
    const fits = () => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);
    for (const width of [390,320,1280]) {
      await page.setViewportSize({width,height:750});
      assert.ok(await wrap.isVisible(), 'Keep the code wrapping control available at ' + width);
      assert.ok(await fits());
      assert.equal(await size(), width < 600 ? 14 : 15);
      if (width < 600) {
        assert.ok(await code.evaluate(n => n.scrollWidth > n.clientWidth));
        const bounds = await wrap.boundingBox();
        assert.ok(bounds && bounds.height >= 44 && bounds.x + bounds.width <= width);
      }
      await wrap.press('Enter');
      assert.ok(await code.evaluate(n => n.scrollWidth <= n.clientWidth + 1));
      await page.getByRole('button', {name:'Copy code'}).first().press('Enter');
      assert.equal(await page.evaluate(() => window.copied), source);
      assert.ok(await fits());
      await wrap.press('Enter');
      await page.evaluate(() => { document.documentElement.dataset.textSize = 'larger'; });
      assert.equal(await size(), width < 600 ? 17.5 : 18.75);
      assert.ok(await fits());
      await page.evaluate(() => { delete document.documentElement.dataset.textSize; });
    }
    console.log('PASS chat typography, larger text, keyboard wrap and exact copy');
  } finally { await browser.close(); }
}

check().catch(error => {
  console.error(error.message.replace(/#launch=\S+/g, '[redacted]'));
  process.exitCode = 1;
});
