// Run on a fresh verifier workspace. Use the same browser and machine for comparisons.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const playwright = require(process.env.BONSAI_PLAYWRIGHT_MODULE || 'playwright-core');

async function measure() {
  const root = path.resolve(__dirname, '../../../../target/web-verification');
  const run = fs.realpathSync(path.join(root, 'current'));
  assert.ok(run.startsWith(root + path.sep) && fs.existsSync(path.join(run, 'mock-url')));
  const url = new URL(fs.readFileSync(path.join(run, 'url'), 'utf8').trim());
  assert.equal(url.protocol, 'http:');
  assert.ok(['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname));
  const browser = process.argv.includes('--webkit')
    ? await playwright.webkit.launch() : await playwright.chromium.launch({channel:'chrome'});
  try {
    const page = await browser.newPage({viewport:{width:1250,height:800}, reducedMotion:'reduce'});
    page.setDefaultTimeout(15000);
    await page.goto(url.href);
    await page.waitForSelector('#spawn-text:focus');
    assert.equal(await page.locator('#sessions .session').count(), 0, 'Use a fresh mock workspace');
    const timings = [];
    // Measure within the page, excluding automation round trips. Capture the
    // first animation frame with visible content, not just a changed route.
    for (let i = 0; i < 5; i++) {
      await page.fill('#spawn-text', 'Timing sample ' + i);
      await page.waitForSelector('.spawn button.primary:enabled');
      timings.push(await page.evaluate(async () => {
        const sample = {};
        let start;
        function click(selector) {
          start = performance.now();
          document.querySelector(selector).click();
        }
        async function visible(selector, name) {
          do {
            await new Promise(requestAnimationFrame);
            if (performance.now() - start > 15000) throw new Error('Timed out waiting for ' + selector);
          } while (!document.querySelector(selector)?.getClientRects().length);
          sample[name] = Math.round(performance.now() - start);
        }
        click('.spawn button.primary');
        await visible('#conversation', 'conversation');
        await visible('.assistant', 'mockReply');
        await visible('.completion', 'completion');
        click('#settings-open');
        await visible('.quick-settings[open] .pref-field', 'quick');
        click('.quick-settings > .button');
        await visible('#settings-title', 'settings');
        click('.settings-back');
        await visible('#message', 'back');
        click('#all-sessions');
        await visible('.card-open', 'board');
        click('.mission-main > button');
        await visible('#spawn-text:focus', 'composer');
        return sample;
      }));
    }
    const median = Object.fromEntries(Object.keys(timings[0]).map(key =>
      [key, timings.map(sample => sample[key]).sort((a,b) => a - b)[2]]));
    console.table(timings);
    console.log('Median milliseconds', median);
  } finally { await browser.close(); }
}

measure().catch(error => {
  console.error(error.message.replace(/#launch=\S+/g, '[redacted]'));
  process.exitCode = 1;
});
