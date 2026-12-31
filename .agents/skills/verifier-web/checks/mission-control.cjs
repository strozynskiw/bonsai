// Run on a fresh verifier workspace with two slots and a trusted scratch repository.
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
  const page = await browser.newPage({viewport:{width:1250,height:800}, reducedMotion:'reduce'});
  page.setDefaultTimeout(15000);
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  const mode = name => page.getByRole('button', {name, exact:true}).click();
  const send = async text => {
    await page.fill('#spawn-text', text);
    await page.press('#spawn-text', 'Enter');
    await page.waitForSelector('#conversation');
  };
  try {
    await page.goto(url.href);
    await page.waitForSelector('#spawn-text');
    assert.equal(await page.locator('#sessions .session').count(), 0);
    await send('ask checks');
    await page.waitForSelector('.pending .option');
    await page.click('#new-session');
    const file = 'exchange_rates_'.repeat(7) + 'example.txt';
    await send('write ' + file);
    await page.waitForSelector('.pending .button.primary');
    assert.equal(await page.locator('#pending .title').textContent(), 'Write new ' + file + ' · +1 -0');
    const waiting = page.locator('#conversation .tool.running .tool-state').last();
    await waiting.waitFor();
    assert.equal(await waiting.innerText(), 'Awaiting approval');
    assert.doesNotMatch(await page.locator('.chat-dock').innerText(), /Waiting for you|Paused until you answer/);
    // A phone keyboard can leave just 320 px for the entire app. Visibility
    // alone misses an action whose lower half is clipped by the scroll panel.
    for (const [width, height] of [[390,320], [320,320], [600,350], [844,390]]) {
      await page.setViewportSize({width, height});
      for (const size of ['default', 'larger']) {
        await page.evaluate(value => { document.documentElement.dataset.textSize = value; }, size);
        // Exercise the post-input composer height. A stale one-line
        // placeholder can make the changed line appear to fit until render.
        await page.fill('#message', 'Draft');
        await page.fill('#message', '');
        await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
        for (const selector of ['#inbox-open','.topbar .brand']) {
          if (width > 760 && selector.includes('brand')) continue;
          const link = await page.locator(selector).boundingBox();
          assert.ok(link && link.x >= 0 && link.x + link.width <= width && link.height >= (width > 760 ? 32 : 44));
        }
        const panel = page.locator('#approval');
        const bounds = await panel.boundingBox();
        assert.ok(bounds && bounds.y >= 0 && bounds.y + bounds.height <= height);
        for (const name of ['Allow once', 'Deny']) {
          const box = await panel.getByRole('button', {name, exact:true}).boundingBox();
          assert.ok(box && box.x >= bounds.x && box.x + box.width <= bounds.x + bounds.width
            && box.y >= bounds.y && box.y + box.height <= bounds.y + bounds.height,
            name + ' clipped at ' + width + '×' + height + ' (' + size + ')');
        }
        const target = await panel.locator('.target').boundingBox();
        assert.ok(target && target.height >= 44 && target.y >= bounds.y,
          'Keep the file preview readable at ' + width + '×' + height);
        const line = await panel.locator('.target .added').first().boundingBox();
        const actions = await panel.locator('.target ~ .actions').boundingBox();
        assert.ok(line && actions && line.y >= target.y && line.y + line.height <= Math.min(target.y + target.height, actions.y),
          'The approval buttons covered the changed line at ' + width + '×' + height + ' (' + size + ')');
        // A long, unbreakable name must scroll independently of the decisions.
        const path = panel.locator('.title .path');
        assert.ok(await path.evaluate(n => n.scrollWidth > n.clientWidth && n.clientWidth > 0));
        assert.ok(await panel.evaluate(n => n.scrollWidth <= n.clientWidth));
        const stop = await page.locator('#stop').boundingBox();
        assert.ok(stop && stop.y >= bounds.y + bounds.height && stop.y + stop.height <= height);
      }
    }
    // When the keyboard is up, two follow-ups must leave enough room
    // above Allow and Deny to read the diff, even at the largest text size.
    await page.setViewportSize({width:320,height:320});
    const pathLabel = page.locator('#approval .title .path');
    await pathLabel.evaluate(n => { n.scrollLeft = n.scrollWidth; });
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.ok(await pathLabel.evaluate(n => n.scrollLeft > 0 && getComputedStyle(n).textOverflow === 'clip'),
      'An ellipsis must not hide the rest of the path after horizontal scrolling');
    await pathLabel.evaluate(n => { n.scrollLeft = 0; });
    const queue = page.locator('#replies');
    for (const text of ['First', 'Second']) {
      await page.fill('#message', text);
      await page.press('#message', 'Enter');
      await page.waitForFunction(() => !document.querySelector('#message').value);
    }
    await page.fill('#message', 'Keep drafting');
    await queue.getByRole('button', {name:'Edit · reply 2'}).waitFor();
    const reachable = await page.locator('#approval').evaluate(panel => {
      // Read one frame after both replies render, even during polling.
      panel.scrollTop = panel.scrollHeight;
      const line = panel.querySelector('.target .added').getBoundingClientRect();
      const buttons = panel.querySelector('.target ~ .actions').getBoundingClientRect();
      return line.y >= panel.getBoundingClientRect().y && line.bottom <= buttons.y;
    });
    assert.ok(reachable, 'The changed line must be reachable with two replies queued');
    const move = queue.getByRole('button', {name:'Move up · reply 2'});
    await move.press('Enter');
    await queue.getByRole('button', {name:'Edit · reply 2'}).press('Enter');
    assert.equal(await queue.locator('textarea:visible').inputValue(), 'First');
    const save = await queue.getByRole('button', {name:'Save', exact:true}).boundingBox();
    const area = await queue.boundingBox();
    assert.ok(save && save.y >= area.y && save.y + save.height <= area.y + area.height);
    await page.keyboard.press('Escape');
    for (const i of [2,1]) {
      await queue.getByRole('button', {name:'Remove · reply ' + i}).press('Enter');
    }
    assert.equal(await page.inputValue('#message'), 'Keep drafting');
    await page.fill('#message', '');
    await page.locator('#replies > div').first().waitFor({state:'detached'});
    await page.locator('#stop').waitFor();
    await page.locator('#approval').evaluate(node => { node.scrollTop = 0; });
    await page.evaluate(() => { delete document.documentElement.dataset.textSize; });
    for (const [width, height] of [[355,700], [390,430], [320,410], [320,568], [390,844]]) {
      await page.setViewportSize({width, height});
      const message = await page.locator('#message').boundingBox();
      const model = await page.locator('#model-wrap').boundingBox();
      const stop = await page.locator('#stop').boundingBox();
      const attach = await page.locator('#attach-image').boundingBox();
      assert.ok(stop && stop.y + stop.height <= height, 'The approval must leave Stop fully visible');
      assert.ok(attach && Math.abs(attach.y - stop.y) < 3, 'Attach and Stop share one row');
      assert.ok(message && message.x >= attach.x + attach.width && message.x + message.width <= stop.x,
        'The draft has its own row between Attach and Stop');
      assert.ok(model && model.y >= message.y + message.height && model.width >= 120,
        'The model and effort have room below the draft at ' + width);
      assert.ok(await page.evaluate(() => document.body.scrollWidth <= innerWidth));
      const box = await page.locator('#approval').boundingBox();
      for (const name of ['Allow once', 'Deny']) {
        const button = await page.locator('#pending').getByRole('button', {name, exact:true}).boundingBox();
        assert.ok(box && button && button.y >= box.y && button.y + button.height <= box.y + box.height,
          name + ' should fit without scrolling at ' + width + '×' + height);
      }
      if (height >= 568) {
        const panel = page.locator('#approval');
        assert.ok(await panel.evaluate(n => n.scrollHeight <= n.clientHeight + 1),
          'A short file change and its choices should fit at ' + width);
        assert.equal(await panel.locator('.actions > button:visible').count(), 3);
        assert.ok(await page.locator('#conversation').evaluate(n => n.clientHeight >= 80));
        assert.ok(await panel.locator('.target .added').first().isVisible());
        const options = panel.locator('summary');
        const more = await options.boundingBox();
        const deny = panel.getByRole('button', {name:'Deny', exact:true});
        const refusal = await deny.boundingBox();
        assert.ok(more && refusal && more.height >= 44 && more.width >= 44 &&
          more.y >= refusal.y + refusal.height && more.y + more.height <= box.y + box.height,
          'Keep More options in a second row inside the card so a long diff cannot clip it');
        assert.ok(await panel.locator('.actions > button, summary').evaluateAll(nodes => nodes.every(node => {
          const range = document.createRange();
          range.selectNodeContents(node);
          return new Set([...range.getClientRects()].map(rect => Math.round(rect.top))).size === 1;
        })), 'No choice may break its label at ' + width);
        await deny.focus();
        await page.keyboard.press('Tab');
        const explain = panel.getByRole('button', { name: 'Deny and explain…', exact: true });
        assert.ok(await explain.evaluate(node => node === document.activeElement));
        const bounds = await explain.boundingBox();
        assert.ok(bounds && bounds.width >= 44 && bounds.height >= 44 &&
          Math.abs(bounds.y - more.y) < 2 && bounds.x + bounds.width <= more.x);
        await page.keyboard.press('Enter');
        const field = panel.getByRole('textbox');
        assert.ok(await field.evaluate(node => node === document.activeElement));
        await field.fill('Show me a patch first');
        await page.keyboard.press('Escape');
        assert.ok(await explain.evaluate(node => node === document.activeElement));
        await page.keyboard.press('Tab');
        assert.ok(await options.evaluate(node => node === document.activeElement),
          'Tab from Deny and explain must reach More options');
        await page.keyboard.press('Enter');
        for (const name of ['Allow in this session', 'Always in this project', 'Never in this project']) {
          const choice = panel.getByRole('button', {name, exact:true});
          await page.keyboard.press('Tab');
          assert.ok(await choice.evaluate(node => node === document.activeElement),
            'Tab from More options must reach ' + name);
        }
        await options.press('Enter');
        await panel.getByRole('button', {name:'Allow once'}).focus();
      }
    }
    await page.setViewportSize({width:320,height:568});
    // A second pending request must not shrink the diff when its list is hidden.
    const queuedDiffFits = await page.locator('#approval').evaluate(panel => {
      const queue = panel.querySelector('.queue'), diff = panel.querySelector('.target');
      const hidden = queue.hidden;
      queue.hidden = false;
      const fits = diff.scrollHeight <= diff.clientHeight + 1;
      queue.hidden = hidden;
      return fits;
    });
    assert.ok(queuedDiffFits, 'The changed line stays visible with another request waiting');
    await page.evaluate(() => { document.documentElement.dataset.textSize = 'larger'; });
    const panel = page.locator('#approval');
    for (const name of ['Allow once', 'Deny']) {
      const choice = panel.getByRole('button', {name, exact:true});
      const box = await choice.boundingBox(), bounds = await panel.boundingBox();
      assert.ok(box && box.height >= 44 && box.y + box.height <= bounds.y + bounds.height, name);
    }
    await page.evaluate(() => { delete document.documentElement.dataset.textSize; });
    await page.setViewportSize({width:390,height:844});
    await page.press('#chat-menu-open', 'Enter');
    const menu = page.locator('#chat-menu-list');
    for (const name of ['Find in chat', 'Command palette', 'Settings']) {
      assert.ok(await menu.getByRole('button', {name}).isVisible(), name);
    }
    await menu.getByRole('button', {name:'Find in chat'}).press('Enter');
    await page.waitForSelector('#chat-find');
    await page.keyboard.press('Escape');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'chat-menu-open');
    await page.setViewportSize({width:1250,height:800});
    await page.waitForFunction(() => document.querySelector('#inbox-count').textContent === '2');
    await page.click('#new-session');
    await send('Queued task');
    await page.click('#all-sessions');
    await page.waitForSelector('.queued .mission-pick');
    await page.waitForFunction(() => document.querySelectorAll('.needs .mission-pick').length === 2);
    await page.locator('.needs .mission-pick').filter({hasText:'ask checks'}).click();
    const option = page.locator('.inbox-card .option').first();
    await option.click();
    await mode('Board');
    await page.waitForFunction(() => document.querySelectorAll('.inbox-card:not([hidden])').length === 2);
    assert.ok(await page.getByRole('button', {name:'Timeline',exact:true}).isHidden());
    await mode('List');
    await mode('Timeline');
    assert.equal(await page.locator('.mission-modes [aria-pressed=true]').innerText(), 'List');
    assert.equal(await option.getAttribute('aria-pressed'), 'true');
    await page.selectOption('.mission-tools select:visible', '120');
    await page.waitForSelector('.run-track .queued');
    await page.locator('.queued .mission-pick').click();
    await mode('Remove from queue');
    await page.waitForSelector('.queued .mission-pick', {state:'detached'});
    await mode('Timeline');
    await page.keyboard.press(']');
    await page.waitForSelector('.inbox-card:focus');
    await page.keyboard.press(']');
    await page.waitForSelector('.inbox-card:focus');
    await page.locator('.needs .mission-pick').filter({hasText:'ask checks'}).click();
    assert.equal(await option.getAttribute('aria-pressed'), 'true');
    await mode('Answer');
    await page.waitForSelector('.inbox-card:visible .target');
    await mode('Deny');
    await page.waitForSelector('.inbox-card', {state:'detached'});
    await mode('Timeline');
    await page.waitForSelector('.run-track .done');
    // The short phone board should show the three recent titles, including
    // the queued chat, without shrinking or obscuring the review action.
    await page.setViewportSize({width:320,height:568});
    await mode('Board');
    await mode('List');
    await page.waitForSelector('.run-track .done');
    assert.equal(await page.locator('[aria-label="Timeline window"]').inputValue(), '120');
    await mode('Board');
    const recent = page.locator('.mission .recent');
    const review = recent.getByRole('button', {name:'Review changes'});
    await review.waitFor();
    await recent.locator('.card-title').nth(2).waitFor();
    const target = await review.boundingBox();
    assert.ok(target && target.width >= 44 && target.height >= 44);
    const visible = await recent.locator('.card-title').evaluateAll(titles =>
      titles.every(title => title.getBoundingClientRect().bottom <= innerHeight));
    assert.ok(visible, 'All three recent titles should fit before scrolling');
    await page.evaluate(() => { document.documentElement.dataset.textSize = 'larger'; });
    const fits = await page.locator('.mission-modes button').evaluateAll(buttons =>
      buttons.every(button => {
        const bounds = button.getBoundingClientRect();
        const text = document.createRange();
        text.selectNodeContents(button);
        const label = text.getBoundingClientRect();
        return bounds.height >= 44 && label.top >= bounds.top && label.bottom <= bounds.bottom;
      }));
    assert.ok(fits, 'Larger labels should stay inside their Mission tabs');
    assert.deepEqual(errors, []);
    console.log('PASS concurrent question and approval, preserved answer, queue removal, prompt stepping and recorded task timing');
  } catch (error) {
    await page.screenshot({path:path.join(run,'mission-error.png')});
    throw error;
  } finally { await browser.close(); }
}

check().catch(error => {
  console.error(error.message.replace(/#launch=\S+/g, '[redacted]'));
  process.exitCode = 1;
});
