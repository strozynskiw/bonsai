// Run with a fresh verifier workspace. Use the local planning mock.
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
    await page.goto(url.href);
    await page.selectOption('.spawn-mode', 'plan');
    await page.fill('#spawn-text:enabled', 'Draft a plan for the transport');
    await page.press('#spawn-text', 'Enter');
    const head = page.locator('#plan .plan-head');
    await head.locator('.button.primary:enabled').waitFor();
    for (const width of [320, 390, 600, 768, 1024, 1280, 1440]) {
      await page.setViewportSize({width, height:width === 320 ? 568 : 844});
      for (const size of ['default', 'larger']) {
        await page.evaluate(size => { document.documentElement.dataset.textSize = size; }, size);
        const box = await head.boundingBox();
        if (width < 760) assert.ok(box.y + box.height <= 64, 'Keep a single phone toolbar');
        assert.ok(box.height <= 64, `Plan toolbar at ${width}px (${size}) takes ${box.height}px`);
        assert.ok(await page.locator('#plan').evaluate(n => n.scrollWidth <= n.clientWidth));
        const first = await page.locator('#plan .plan-body').first().boundingBox();
        assert.ok(first.y + first.height <= 460, 'Show the goal on the first screen');
        if (width <= 760) {
          assert.ok(await page.evaluate(() => ['.topbar .brand','#inbox-open','.plan-head .back-button','.plan-picker','.plan-options','.plan-head .primary'].every(selector => {
            const item = document.querySelector(selector);
            const {left, top, width, height} = item.getBoundingClientRect();
            const target = document.elementFromPoint(left + width / 2, top + height / 2);
            return width >= 44 && height >= 44 && item.contains(target);
          })), 'Inbox and Mission Control share the phone toolbar without covering its actions');
          assert.ok(await head.evaluate(n => [...n.querySelectorAll('button,select')].every(b => {
            const rect = b.getBoundingClientRect();
            return !rect.width || (rect.width >= 44 && rect.height >= 44 && rect.x >= 0 && rect.right <= innerWidth);
          })), 'Keep the toolbar reachable by touch');
          assert.ok(await page.locator('.plan-doc').evaluate(n => n.scrollHeight <= n.clientHeight + 1),
            'Read the whole document without a second vertical scroll area');
        }
      }
      await page.evaluate(() => { delete document.documentElement.dataset.textSize; });
    }
    await head.getByRole('tab', {name:'Document'}).press('ArrowRight');
    await page.locator('.plan-board').waitFor();
    await page.waitForFunction(() => document.activeElement.id === 'plan-view-board');
    const draft = page.getByRole('textbox', {name:'Message the planner'});
    await draft.fill('Keep this draft');
    const beforeFold = (await page.locator('#plan .plan-doc').boundingBox()).width;
    const toggle = async label => {
      const options = head.getByRole('button', {name:'Plan options'});
      await options.press('ArrowDown');
      await head.getByRole('button', {name:label + ' planner chat'}).press('Enter');
      assert.ok(await options.evaluate(n => n === document.activeElement));
    };
    await toggle('Hide');
    assert.ok(!await draft.isVisible());
    const folded = (await page.locator('#plan .plan-doc').boundingBox()).width;
    assert.ok(folded > beforeFold + 250 && folded >= 920, 'A folded Board should fit three phases');
    await toggle('Show');
    assert.equal(await draft.inputValue(), 'Keep this draft');
    await draft.fill('');
    // Switch and immediately open the menu before the next paint.
    // A deferred focus callback must not dismiss a newer interaction.
    const options = head.getByRole('button', {name:'Plan options'});
    const menu = head.locator('.menu');
    async function changeAndOpen(control, key) {
      await control.evaluate((field, key) => {
        field.focus();
        const arrow = key => new KeyboardEvent('keydown', {key, bubbles:true, cancelable:true});
        if (key) field.dispatchEvent(arrow(key));
        else {
          field.value = 'document';
          field.dispatchEvent(new Event('change', {bubbles:true}));
        }
        const trigger = document.querySelector('.plan-options');
        trigger.focus();
        trigger.dispatchEvent(arrow('ArrowDown'));
      }, key);
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      assert.ok(await menu.evaluate(n => !n.hidden && n.contains(document.activeElement)),
        'Keep keyboard focus inside a newly opened menu through a view change');
      await page.keyboard.press('Escape');
      assert.ok(await options.evaluate(n => n === document.activeElement));
    }
    await changeAndOpen(head.getByRole('tab', {name:'Board'}), 'ArrowLeft');
    await page.setViewportSize({width:320,height:568});
    const picker = head.getByRole('combobox', {name:'Plan view'});
    await picker.focus();
    await picker.selectOption('graph');
    await page.locator('.plan-graph').waitFor();
    assert.ok(await picker.evaluate(n => n === document.activeElement));
    await changeAndOpen(picker, null);
    await picker.selectOption('graph');
    await page.locator('.plan-graph').waitFor();
    await picker.evaluate(field => {
      field.focus();
      field.value = 'document';
      field.dispatchEvent(new Event('change', {bubbles:true}));
      document.querySelector('.plan-composer textarea').focus();
    });
    await page.locator('.plan-doc h1').waitFor();
    assert.ok(await page.locator('.plan-composer textarea').evaluate(n => {
      const box = n.getBoundingClientRect();
      return n === document.activeElement && box.top >= 0 && box.bottom <= innerHeight;
    }), 'Keep the focused planner input visible when changing views');
    await options.press('ArrowDown');
    await menu.waitFor();
    assert.ok(await menu.getByRole('button', {name:'Run in parallel'}).isEnabled());
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('Escape');
    assert.ok(await options.evaluate(n => n === document.activeElement));
    await options.click();
    await menu.getByRole('button', {name:'Save', exact:true}).click();
    await page.locator('.plan-note').filter({hasText:'Saved revision'}).waitFor();
    await page.getByRole('button', {name:'Comment on Goal'}).click();
    await page.locator('.plan-comment textarea:focus').waitFor();
    await page.locator('.plan-comment').getByRole('button', {name:'Dismiss'}).click();
    await options.click();
    const [download] = await Promise.all([
      page.waitForEvent('download'),
      menu.getByRole('button', {name:'Export'}).click(),
    ]);
    assert.ok(download.suggestedFilename().endsWith('.md'));
    await options.click();
    await menu.getByRole('button', {name:'Saved plans'}).press('Enter');
    await page.locator('#plan-library').waitFor();
    const library = page.getByRole('main', {name:'Saved plans'});
    const goBack = library.getByRole('button', {name:'← Back', exact:true});
    const reload = library.getByRole('button', {name:'Refresh'});
    const search = library.getByRole('searchbox', {name:'Filter saved plans'});
    await library.locator('.library-row').first().waitFor();
    assert.equal(await page.getByRole('heading', {name:'Saved plans', exact:true, level:1}).count(), 1,
      'Use the phone header as the only Saved plans heading');
    assert.ok(await goBack.evaluate(n => n === document.activeElement), 'Enter the phone library at Back');
    for (const control of [reload, search]) {
      await page.keyboard.press('Tab');
      assert.ok(await control.evaluate(n => n === document.activeElement), 'Tab from Back to Refresh to filter');
    }
    for (const width of [320, 390, 600]) {
      await page.setViewportSize({width, height:568});
      for (const size of ['default', 'larger']) {
        await page.evaluate(size => { document.documentElement.dataset.textSize = size; }, size);
        const header = await library.locator('.library-head').boundingBox();
        assert.ok(header.height <= 64, 'Keep Back and Refresh on one row');
        for (const control of [goBack, reload, search]) {
          const box = await control.boundingBox();
          assert.ok(box.width >= 44 && box.height >= 44 && box.x >= 0 && box.x + box.width <= width);
        }
      }
    }
    console.log('PASS plan toolbar, document, views, keyboard options, save, comment, export and library');
  } finally { await browser.close(); }
}

check().catch(error => {
  console.error(error.message.replace(/#launch=\S+/g, '[redacted]'));
  process.exitCode = 1;
});
