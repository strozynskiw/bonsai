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
    assert.equal(await wrap.getAttribute('aria-pressed'), 'true');
    assert.ok(await code.evaluate(n => n.scrollWidth <= n.clientWidth + 1));
    await wrap.press('Enter');
    const source = await code.textContent();
    assert.match(source, /\n    return subprocess/);
    // A wide, restored chat used to lose the scrollbar height in WebKit.
    // Measure the visible gap from the scroller rather than its parent.
    await page.setViewportSize({width:1280, height:840});
    assert.equal(await wrap.getAttribute('aria-pressed'), 'false');
    await page.reload();
    await page.locator('.snippet:not(.incomplete)').nth(1).waitFor();
    assert.equal(await wrap.getAttribute('aria-pressed'), 'true');
    assert.equal(await code.textContent(), source);
    assert.ok(await code.evaluate(n => n.scrollWidth <= n.clientWidth + 1));
    await wrap.press('Enter');
    assert.ok(await code.evaluate(pre => {
      const next = pre.closest('.snippet').nextElementSibling;
      pre.scrollLeft = pre.scrollWidth;
      return pre.scrollLeft > 0 && pre.scrollHeight <= pre.clientHeight + 1 &&
        next.getBoundingClientRect().top - pre.getBoundingClientRect().bottom >= 10;
    }), 'Show the whole scrolling area above the next paragraph');
    const size = () => page.locator('.assistant .body').first().evaluate(n => parseFloat(getComputedStyle(n).fontSize));
    const fits = () => page.evaluate(() => document.documentElement.scrollWidth <= innerWidth);
    for (const width of [320,360,390,430,600,768,1024,1280,1440]) {
      await page.setViewportSize({width,height:750});
      assert.ok(await wrap.isVisible(), 'Keep the code wrapping control available at ' + width);
      assert.ok(await fits());
      assert.equal(await size(), width <= 600 ? 16 : 15);
      if (width <= 600) {
        // Exercise the non-idle header synchronously, without racing a short mock run.
        const header = await page.evaluate(() => {
          const state = document.getElementById('run-state');
          const detail = document.getElementById('run-progress');
          const title = document.getElementById('session-title');
          const saved = [state.dataset.state, state.textContent, detail.textContent];
          const layouts = [];
          for (const [status, progress] of [['running', ''], ['goal active 2m 15s', '12/18 tasks']]) {
            state.dataset.state = 'running';
            state.textContent = status;
            detail.textContent = progress;
            layouts.push({
              fits: document.documentElement.scrollWidth <= innerWidth,
              title: title.clientWidth,
              status: state.clientWidth,
            });
          }
          [state.dataset.state, state.textContent, detail.textContent] = saved;
          return layouts;
        });
        for (const layout of header) {
          assert.ok(layout.fits, 'Keep the active header inside ' + width);
          assert.ok(layout.title >= 48 && layout.status > 0, 'Leave room for the title and status at ' + width);
        }
        // Measure the idle space reserved for the dock, independent of
        // scroll position and any transient Jump to latest button.
        const { gap, insets } = await page.evaluate(() => {
          const chat = getComputedStyle(document.getElementById('transcript'));
          const status = document.getElementById('status-line');
          const composer = getComputedStyle(document.getElementById('composer'));
          return {
            gap: parseFloat(chat.paddingBottom) + status.offsetHeight + parseFloat(composer.marginTop),
            insets: parseFloat(chat.paddingLeft) + parseFloat(chat.paddingRight),
          };
        });
        assert.ok(gap >= 8 && gap <= 12, 'Idle chat gap at ' + width + ' was ' + gap);
        assert.ok(insets <= 24, 'Make room for long lines at ' + width);
        // Resizing restores the scroll anchor asynchronously. Sample a
        // whole row in one frame, never two positions from different frames.
        const rows = await page.locator('.assistant').evaluateAll(items => items.map(item => ({
          heading: item.querySelector('.who').getBoundingClientRect().toJSON(),
          buttons: [...item.querySelectorAll('.reply-actions button')].map(b => b.getBoundingClientRect().toJSON()),
        })));
        assert.ok(rows.length);
        for (const {heading, buttons} of rows) {
          assert.equal(buttons.length, 2);
          for (const box of buttons) {
            assert.ok(box.width >= 44 && box.height >= 44);
            assert.ok(box.left >= heading.right && box.top <= heading.bottom && box.bottom >= heading.top);
          }
        }
        assert.ok(await code.evaluate(n => parseFloat(getComputedStyle(n).fontSize) >= 14));
      }
      if (width < 600) {
        assert.ok(await code.evaluate(n => n.scrollWidth > n.clientWidth));
        const bounds = await wrap.boundingBox();
        assert.ok(bounds && bounds.height >= 44 && bounds.x + bounds.width <= width);
      }
      await wrap.press('Enter');
      assert.ok(await code.evaluate(n => n.scrollWidth <= n.clientWidth + 1));
      // A flag split at its hyphen still passes an overflow check.
      for (const scale of ['larger', 'default']) {
        await page.evaluate(value => { document.documentElement.dataset.textSize = value; }, scale);
        const flags = await code.locator('.short').evaluateAll(nodes => nodes
          .filter(n => /^'-[msv]'$/.test(n.textContent)).map(n => n.getClientRects().length));
        assert.deepEqual(flags, [1,1,1], 'Broken Python option at ' + width + ' ' + scale);
        assert.ok(await code.evaluate(n => n.scrollWidth <= n.clientWidth + 1));
      }
      await page.getByRole('button', {name:'Copy code'}).first().press('Enter');
      assert.equal(await page.evaluate(() => window.copied), source);
      assert.ok(await fits());
      await wrap.press('Enter');
      await page.evaluate(() => { document.documentElement.dataset.textSize = 'larger'; });
      assert.equal(await size(), width <= 600 ? 20 : 18.75);
      assert.ok(await fits());
      await page.evaluate(() => { delete document.documentElement.dataset.textSize; });
    }
    // Reply quotes use the actual Markdown, even while the code toolbar
    // displays clipboard feedback. Keep a draft and ignore outside selection.
    const quote = page.locator('.assistant .quote-reply').first();
    const draft = 'Explain this part.';
    await page.locator('.assistant .reply-actions').first().getByRole('button', {name:'Copy', exact:true}).press('Enter');
    const reply = await page.evaluate(() => window.copied);
    assert.ok(reply.includes('```python') && reply.includes('| Platform |'));
    await page.fill('#message', draft);
    await page.locator('.user .body').first().evaluate(n => getSelection().selectAllChildren(n));
    await quote.press('Enter');
    assert.equal(await page.inputValue('#message'), reply.split('\n').map(line => '> ' + line).join('\n') + '\n\n' + draft);
    assert.equal(await page.evaluate(() => document.activeElement.id), 'message');
    await page.fill('#message', '');
    await code.evaluate(pre => {
      // The indentation and the highlighted keyword are separate nodes.
      const keyword = [...pre.querySelectorAll('.keyword')].find(n => n.textContent === 'return');
      const indent = keyword.previousSibling;
      getSelection().setBaseAndExtent(indent, indent.length - 4, keyword.firstChild, 6);
    });
    await quote.click();
    assert.equal(await page.inputValue('#message'), '>     return\n\n');
    // A project with no build command needs to show the full setting,
    // even beside a persistent sidebar and at larger text sizes.
    await page.setViewportSize({width:768, height:750});
    assert.ok(await page.locator('#palette-open').isHidden());
    await page.click('#chat-menu-open');
    await page.click('#chat-commands');
    await page.fill('#palette-input', 'Run build');
    await page.locator('#palette-list').getByText('Run build', {exact:true}).waitFor();
    await page.press('#palette-input', 'Enter');
    const hint = page.locator('#composer-hint').filter({hasText:'[verification].build'});
    await hint.waitFor();
    assert.match(await hint.textContent(), /\.bonsai\/config\.toml/);
    for (const scale of ['default', 'larger']) {
      await page.evaluate(value => { document.documentElement.dataset.textSize = value; }, scale);
      assert.ok(await hint.evaluate(n => n.scrollWidth <= n.clientWidth + 1 &&
        n.scrollHeight <= n.clientHeight + 1), 'Show the full build setting at ' + scale);
    }
    await page.evaluate(() => { delete document.documentElement.dataset.textSize; });
    await page.fill('#message', 'write example.txt');
    await page.press('#message', 'Enter');
    await page.locator('#pending').getByRole('button', {name:'Allow once', exact:true}).press('Enter');
    const card = page.locator('.completion:visible').last();
    const review = card.getByRole('button', {name:'Review changes'});
    const checks = card.getByRole('button', {name:'Run checks'});
    await checks.waitFor();
    for (const width of [480,520,600,768,430,360,320,390]) {
      await page.setViewportSize({width,height:568});
      for (const scale of ['default', 'larger']) {
        await page.evaluate(value => { document.documentElement.dataset.textSize = value; }, scale);
        // Keep both identities and positions from one frame even as the chat
        // restores its scroll anchor after a resize.
        const actions = await review.or(checks).evaluateAll(buttons => buttons.map(button =>
          [button.textContent.trim(), button.getBoundingClientRect().toJSON()]));
        assert.deepEqual(actions.map(([label]) => label), ['Review changes', 'Run checks']);
        const [[, a], [, b]] = actions;
        assert.ok(Math.abs(a.y - b.y) < 1, 'Completion actions split at ' + width + ' ' + scale);
        if (width <= 600) assert.ok(a.height >= 44 && b.height >= 44);
        assert.ok(a.x + a.width < b.x && b.x + b.width <= width);
        assert.ok(await card.evaluate(n => n.scrollWidth <= n.clientWidth + 1));
      }
    }
    await page.evaluate(() => { delete document.documentElement.dataset.textSize; });
    await page.fill('#message', 'Keep this draft');
    await page.press('#ctx-meter', 'Enter');
    await page.locator('#side-drawer[open] #run-context').waitFor();
    await page.locator('#run-tabs').getByRole('button', {name:'Changes'}).press('Enter');
    await page.locator('#run-files').waitFor();
    await page.keyboard.press('Escape');
    await page.press('#sessions-open', 'Enter');
    await page.locator('#side-drawer[open] #all-sessions').waitFor();
    await page.keyboard.press('Escape');
    await review.press('Enter');
    await page.locator('.review-hunks').waitFor();
    const line = page.locator('.review-hunks .diff-row .code').filter({ hasText: 'written by the mock model' }).first();
    // The short word fits on its own line. Leave only two cells for it
    // on the first row to catch arbitrary breaks inside identifiers.
    const fragments = await line.evaluate(node => {
      const start = node.textContent.indexOf('mock');
      const range = document.createRange();
      range.setStart(node.firstChild, start);
      range.setEnd(node.firstChild, start + 4);
      node.style.width = 'calc(' + (start + 2) + 'ch + ' + getComputedStyle(node).paddingRight + ')';
      const lines = range.getClientRects().length;
      node.style.removeProperty('width');
      return lines;
    });
    assert.equal(fragments, 1, 'Keep a short word together in a wrapped review line');
    // A long session label belongs in the top bar. The return action
    // and three tabs should leave room for the diff in a short window.
    await page.setViewportSize({width:320, height:320});
    await page.evaluate(() => { document.documentElement.dataset.textSize = 'larger'; });
    const header = page.locator('.review-head');
    const back = header.getByRole('button', {name:'← Back', exact:true});
    await back.waitFor();
    assert.ok(await back.evaluate(n => n.scrollWidth <= n.clientWidth && n.clientHeight >= 44));
    assert.equal(await header.locator('[data-pane-name]').count(), 3);
    assert.ok(await header.evaluate(n => n.scrollWidth <= n.clientWidth && n.scrollHeight <= 52));
    await page.evaluate(() => { delete document.documentElement.dataset.textSize; });

    await page.keyboard.press('Escape');
    await page.locator('#conversation').waitFor();
    assert.equal(await page.inputValue('#message'), 'Keep this draft');
    // A long script and its wrapped risk explanation must leave both
    // decisions in reach, even with the chat search open.
    await page.setViewportSize({width:320,height:680});
    await page.evaluate(() => { document.documentElement.dataset.textSize = 'larger'; });
    await page.fill('#message', 'showcase resync log');
    await page.press('#message', 'Enter');
    const approval = page.locator('#approval');
    await approval.locator('.question').waitFor();
    for (const find of [false, true]) {
      if (find) {
        await page.press('#chat-menu-open', 'Enter');
        await page.press('#chat-search', 'Enter');
        await page.locator('#chat-find').waitFor();
      }
      assert.ok(await approval.evaluate(panel => {
        const preview = panel.querySelector('pre.target');
        const buttons = panel.querySelectorAll('.actions > button');
        return preview.clientHeight >= 44 && preview.scrollHeight > preview.clientHeight &&
          buttons.length === 3 && ['Allow once', 'Deny', 'Deny and explain…'].every(label =>
            [...buttons].some(button => button.textContent.trim() === label)) && [...buttons].every(button => {
            const box = button.getBoundingClientRect();
            return box.height >= 44 && box.bottom <= panel.getBoundingClientRect().bottom;
          });
      }), 'Keep the command and every decision visible at Larger text with Find ' + (find ? 'open' : 'closed'));
    }
    await approval.getByRole('button', {name:'Deny', exact:true}).press('Enter');
    await approval.waitFor({state:'hidden'});
    console.log('PASS chat typography, code copy, change summary, run details, review and draft');
  } finally { await browser.close(); }
}

check().catch(error => {
  console.error(error.message.replace(/#launch=\S+/g, '[redacted]'));
  process.exitCode = 1;
});
