#!/usr/bin/env node
// Compare accepted CSS with the served stylesheet on the same live DOM.
// Optional browser tooling stays outside the production dependency graph.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { execFileSync } = require('node:child_process');
const assert = require('node:assert/strict');
const writeReport = require('./visual-report.cjs');

const root = path.resolve(__dirname, '../../../..');
const args = process.argv.slice(2);
const option = name => { const i = args.indexOf(name); return i < 0 ? null : args[i + 1]; };
if (args.includes('--help')) {
  console.log('BONSAI_PLAYWRIGHT_MODULE=/path/to/playwright-core node checks/visual.cjs --baseline-ref <accepted-commit> [--run <isolated-run>] [--output <directory>] [--quick]\nUse --baseline-css <file> instead of --baseline-ref for a captured stylesheet. Requires an isolated mock run from web.sh start and local Chrome.');
  process.exit(0);
}
const ref = option('--baseline-ref'), cssFile = option('--baseline-css');
if (!!ref === !!cssFile) throw new Error('Provide exactly one accepted --baseline-ref or --baseline-css; baselines are never updated automatically.');
const baseline = cssFile ? fs.readFileSync(cssFile, 'utf8')
  : execFileSync('git', ['show', `${ref}:src/server/ui/assets/style.css`], { cwd: root, encoding: 'utf8' });
const run = fs.realpathSync(option('--run') ?? path.join(root, 'target/web-verification/current'));
assert.ok(run.startsWith(path.join(root, 'target/web-verification/')) && fs.existsSync(path.join(run, 'mock-url')), 'Use a verifier-owned isolated mock run');
const launch = fs.readFileSync(path.join(run, 'url'), 'utf8').trim();
const url = new URL(launch);
assert.ok(url.protocol === 'http:' && ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname), 'The verifier must use loopback');
const output = path.resolve(option('--output') ?? path.join(run, 'visual'));
fs.mkdirSync(output, { recursive: true });
const { chromium } = require(process.env.BONSAI_PLAYWRIGHT_MODULE || 'playwright-core');
const hash = text => crypto.createHash('sha256').update(text).digest('hex');
const report = { baseline: ref ?? path.resolve(cssFile), baselineSha256: hash(baseline), comparisons: [], errors: [] };
const sizes = args.includes('--quick') ? [[390,844],[1440,900]]
  : [[320,568],[390,844],[768,900],[1024,768],[1440,900],[844,390],[390,320]];
const themes = args.includes('--quick') ? ['dark'] : ['dark', 'light'];
const densities = args.includes('--quick') ? ['comfortable'] : ['comfortable', 'compact'];
const clean = value => String(value).replace(/#launch=[A-Za-z0-9_-]+/g, '#launch=<redacted>');

(async () => {
  const browser = await chromium.launch({ channel: 'chrome' });
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, colorScheme: 'dark', reducedMotion: 'reduce' });
  page.setDefaultTimeout(20000);
  page.on('pageerror', error => report.errors.push(clean(error.message)));
  let current, sheet, activeCSS, revision = 0;
  const freeze = '\n*,*::before,*::after { animation: none !important; transition: none !important; caret-color: transparent !important; }';
  await page.route('**/__visual__/sheet.css?*', route => route.fulfill({ contentType: 'text/css', body: activeCSS + freeze }));
  try {
    await page.goto(launch);
    await page.locator('#new-chat').waitFor({ state: 'visible' });
    await page.waitForFunction(() => document.querySelector('.spawn-model')?.textContent.includes('mock-model'));
    await page.waitForLoadState('networkidle');
    current = await page.locator('link[rel=stylesheet]').evaluate(async link => (await fetch(link.href)).text());
    report.currentSha256 = hash(current);
    report.browser = browser.version();
    activeCSS = current;
    // Serve CSS through an intercepted same-origin URL, preserving production CSP.
    sheet = await page.addStyleTag({ url: new URL('/__visual__/sheet.css?init', url.origin).href });
    await page.locator('link[rel=stylesheet]').first().evaluate(link => { link.disabled = true; });
    const apply = async css => {
      activeCSS = css;
      await sheet.evaluate((node, href) => new Promise((resolve, reject) => {
        node.onload = () => resolve(); node.onerror = () => reject(new Error('Comparison stylesheet did not load')); node.href = href;
      }), new URL('/__visual__/sheet.css?revision=' + revision++, url.origin).href);
      await page.evaluate(async () => { await document.fonts.ready; document.body.getBoundingClientRect(); });
    };
    const screenshot = () => page.screenshot({ animations: 'disabled', caret: 'hide' });
    async function difference(left, right) {
      if (left.equals(right)) return { same: true, pixels: 0 };
      return page.evaluate(async ({left,right}) => {
        const decode = async text => createImageBitmap(new Blob([Uint8Array.from(atob(text), c => c.charCodeAt(0))], {type:'image/png'}));
        const a = await decode(left), b = await decode(right);
        if (a.width !== b.width || a.height !== b.height) return {same:false, dimensions:true};
        const canvas = new OffscreenCanvas(a.width,a.height), ctx = canvas.getContext('2d', {willReadFrequently:true});
        ctx.drawImage(a,0,0); const x = ctx.getImageData(0,0,a.width,a.height).data;
        ctx.clearRect(0,0,a.width,a.height); ctx.drawImage(b,0,0); const y = ctx.getImageData(0,0,b.width,b.height).data;
        let pixels=0, minX=a.width, minY=a.height, maxX=0, maxY=0;
        for (let i=0;i<x.length;i+=4) if (x[i]!==y[i] || x[i+1]!==y[i+1] || x[i+2]!==y[i+2] || x[i+3]!==y[i+3]) {
          pixels++; const px=(i/4)%a.width, py=Math.floor(i/4/a.width);
          minX=Math.min(minX,px); minY=Math.min(minY,py); maxX=Math.max(maxX,px); maxY=Math.max(maxY,py);
        }
        a.close(); b.close();
        return {same:pixels===0,pixels,bounds:pixels?[minX,minY,maxX,maxY]:null};
      }, {left:left.toString('base64'),right:right.toString('base64')});
    }
    // Prove the detector can fail before trusting a zero-difference result.
    await apply(baseline); const control = await screenshot();
    await apply(baseline + '\n.shell { opacity: .5 !important; }');
    assert.ok(!(await difference(control, await screenshot())).same, 'The visual detector must notice a deliberate change');
    report.negativeControl = true;
    await apply(current);
    async function fingerprint() {
      return hash(JSON.stringify(await page.evaluate(() => {
        const props = ['display','visibility','position','color','backgroundColor','borderTopWidth','borderTopColor','borderTopStyle','borderRightWidth','borderRightColor','borderBottomWidth','borderBottomColor','borderLeftWidth','borderLeftColor','borderRadius','padding','margin','fontFamily','fontSize','fontWeight','lineHeight','letterSpacing','boxShadow','opacity','textDecoration','overflowX','overflowY','gap','alignItems','justifyContent','content'];
        const style = (node, pseudo) => {
          const css = getComputedStyle(node, pseudo);
          // Chrome can resolve an open modal's auto margin as either zero
          // or the space left by the viewport after a stylesheet swap.
          // Compare its four computed margins, including auto, and keep
          // checking the actual position and size in the box below.
          const modal = !pseudo && node.matches('dialog:modal') && node.computedStyleMap();
          return props.map(key => modal && key === 'margin'
            ? ['top', 'right', 'bottom', 'left'].map(side => String(modal.get('margin-' + side)))
            : css[key]);
        };
        return [...document.querySelectorAll('body *')].filter(n => n.getClientRects().length).map(n => {
          const box=n.getBoundingClientRect();
          return [[box.x,box.y,box.width,box.height],style(n),style(n,'::before'),style(n,'::after'),n.childElementCount?null:n.textContent,n.value??null];
        });
      })));
    }
    async function compare(name) {
      await page.mouse.move(0, 0);
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      // Element handles cannot be serialized. Preserve scroll positions in this page only.
      await page.evaluate(() => { window.__visualScroll = [...document.querySelectorAll('*')].filter(n => n.scrollTop || n.scrollLeft).map(n => [n, n.scrollTop, n.scrollLeft]); });
      const restoreScroll = () => page.evaluate(() => window.__visualScroll.forEach(([n,y,x]) => { n.scrollTop = y; n.scrollLeft = x; }));
      await apply(baseline); await restoreScroll(); const beforeStyle = await fingerprint(); const before = await screenshot();
      await apply(current); await restoreScroll(); const afterStyle = await fingerprint(); const after = await screenshot();
      await apply(baseline); await restoreScroll(); const stableStyle = await fingerprint(); const stable = await screenshot();
      await apply(current); await restoreScroll();
      const delta = await difference(before, after), stability = await difference(before, stable);
      // Native rounded controls can rasterize a handful of edge pixels differently.
      // Permit at most 32 pixels only when every visible box, text, control value
      // and drawn style (including pseudo-elements) is identical. Never bless a layout/style change.
      const unchanged = delta.same || (beforeStyle === afterStyle && delta.pixels <= 32);
      const deterministic = stability.same || (beforeStyle === stableStyle && stability.pixels <= 32);
      fs.writeFileSync(path.join(output, name + '-before.png'), before);
      fs.writeFileSync(path.join(output, name + '-after.png'), after);
      if (!deterministic) fs.writeFileSync(path.join(output, name + '-stability.png'), stable);
      report.comparisons.push({ name, unchanged, deterministic, styleMatch: beforeStyle === afterStyle, delta, stability });
      assert.ok(deterministic, `Unstable scene ${name}; do not accept it as a CSS comparison`);
      assert.ok(unchanged, `Appearance changed in ${name}; inspect the before/after images`);
      assert.equal(await page.evaluate(() => document.body.scrollWidth <= innerWidth), true, `Horizontal overflow in ${name}`);
    }
    async function matrix(scene, prepare) {
      for (const theme of themes) for (const density of densities) for (const [width,height] of sizes) {
        await page.setViewportSize({ width, height });
        await page.evaluate(({theme,density}) => { document.documentElement.dataset.theme = theme; document.documentElement.dataset.density = density; }, {theme,density});
        await prepare?.(width);
        await compare(`${scene}-${theme}-${density}-${width}x${height}`);
      }
    }
    await matrix('empty');
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.locator('#all-sessions').click();
    await page.locator('#new-session').click();
    await page.fill('#spawn-text', 'Preserve this draft while choosing execution settings');
    await matrix('launch', async () => {
      assert.equal(await page.inputValue('#spawn-text'), 'Preserve this draft while choosing execution settings');
      const button = await page.locator('form.spawn button.primary').boundingBox();
      assert.ok(button && button.y + button.height <= page.viewportSize().height, 'Start stays visible');
    });
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.locator('#settings-open').click();
    await page.locator('#settings').waitFor({ state: 'visible' });
    await matrix('settings', async () => page.locator('.settings-page').evaluate(n => { n.scrollTop = 0; }));
    await page.locator('#settings').getByRole('button', { name: /^(← )?Back$/ }).click();
    await page.locator('#new-chat').waitFor({ state: 'visible' });
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.selectOption('.spawn-isolation', 'worktree');
    await page.fill('#spawn-text', 'edit showcase');
    await page.locator('form.spawn button.primary').click();
    await page.locator('#conversation').waitFor({ state: 'visible' });
    // Keep real time while the approval deck waits for each new card to
    // settle. Only the visible request in this isolated mock run can advance.
    const complete = page.locator('.completion');
    const allow = page.locator('#pending .prompt:visible').getByRole('button', {name:'Allow once', exact:true, disabled:false});
    for (let i = 0; i < 5; i++) {
      await allow.or(complete).first().waitFor();
      if (await complete.isVisible()) break;
      await page.waitForTimeout(500);
      await allow.click();
    }
    await complete.waitFor();
    // Session refreshes use the browser's frozen instant for timeline bars.
    const now = Date.now();
    await page.clock.setFixedTime(now);
    await matrix('chat', async () => page.locator('#conversation').evaluate(n => { n.scrollTop = 0; }));
    async function openDetails(section) {
      // The media change can arrive after the next frame. Never reuse a
      // drawer still waiting to close as it crosses the docking breakpoint.
      await page.waitForFunction(() => {
        const drawer = document.querySelector('#side-drawer');
        return !drawer.open || drawer.matches(':modal') !== matchMedia('(min-width: 1160px)').matches;
      });
      if (!await page.locator('#side-drawer').evaluate(n => n.open)) {
        const details = page.locator('#context-open');
        if (await details.isVisible()) await details.click();
        else await page.locator('#ctx-meter').click();
      }
      await page.locator('#side-drawer[open] #context-panel').waitFor();
      const tab = page.locator('#run-tabs').getByRole('button', { name: section, exact: true });
      if (await tab.getAttribute('aria-pressed') !== 'true') await tab.click();
      assert.equal(await tab.getAttribute('aria-pressed'), 'true');
    }
    await matrix('context', async () => {
      await openDetails('Context');
      assert.ok(await page.locator('#run-context').isVisible(), 'The context scene must show token usage');
      await page.locator('#run-context .ctx-line strong').waitFor();
    });
    await matrix('activity', async () => {
      await openDetails('Activity');
      await page.locator('#run-activity').waitFor();
      if (!report.marginControl) {
        // At this width a fixed margin can give exactly the same geometry
        // as auto. The fingerprint must still distinguish the two styles.
        const drawer = page.locator('#side-drawer:modal');
        await apply(baseline);
        const box = await drawer.boundingBox();
        const automatic = await fingerprint();
        await apply(baseline + `\n#side-drawer:modal { margin-left: ${box.x}px !important; }`);
        assert.deepEqual(await drawer.boundingBox(), box);
        assert.notEqual(await fingerprint(), automatic, 'A fixed margin must differ from auto');
        report.marginControl = true;
        await apply(current);
      }
    });
    await page.setViewportSize({ width: 390, height: 844 });
    await openDetails('Activity');
    const closeDrawer = page.locator('#drawer-close');
    await closeDrawer.press('Shift+Tab');
    await page.locator('#run-details summary:focus').waitFor();
    await page.keyboard.press('Tab');
    assert.ok(await closeDrawer.evaluate(node => node === document.activeElement));
    await closeDrawer.click();
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.locator('.reads > summary').first().click();
    await page.locator('.reads-list .edit-primary').first().waitFor();
    await page.locator('.completion button.file-count').click();
    await page.locator('.docked #run-details .edit-primary[open]').first().waitFor();
    await page.locator('#message').fill('Keep this draft');
    const editLink = page.locator('#run-details .edit-card .open-review').first();
    await editLink.press('Enter');
    await page.locator('#review [data-review-focus=back]').waitFor();
    await page.keyboard.press('Escape');
    await page.locator('.docked #run-details .open-review:focus').waitFor();
    assert.ok(await editLink.evaluate(node => node === document.activeElement));
    assert.equal(await page.locator('#run-details > .meta').first().textContent(), 'Selected turn');
    assert.equal(await page.inputValue('#message'), 'Keep this draft');
    for (const section of ['Activity', 'Checks', 'Changes']) {
      const tab = page.locator('#run-tabs').getByRole('button', { name: section });
      await tab.click();
      assert.equal(await tab.getAttribute('aria-pressed'), 'true');
    }
    await page.keyboard.press('Escape');
    await page.locator('#side-drawer').waitFor({state:'hidden'});
    assert.equal(await page.inputValue('#message'), 'Keep this draft');
    await page.locator('.completion .open-review').click();
    await page.locator('.review-hunks').waitFor();
    await matrix('review');
    // Keep the diff mounted while either panel borrows the drawer.
    for (const width of [1440, 390]) {
      await page.setViewportSize({ width, height: 844 });
      await page.locator('#ctx-meter').click();
      await page.locator('#side-drawer:modal #run-context .ctx-bar.big').waitFor();
      await page.keyboard.press('Escape');
      await page.locator('#side-drawer').waitFor({state:'hidden'});
      assert.equal(await page.evaluate(() => document.activeElement.id), 'ctx-meter');
    }
    // Tick, leave out and undo by keyboard, then hold the model to a size.
    await page.setViewportSize({ width: 1440, height: 844 });
    await page.locator('#ctx-meter').click();
    const panel = page.locator('#run-context');
    await panel.locator('[data-focus="group:messages"]').press('Enter');
    const item = panel.locator('.ctx-row[role=checkbox]').first();
    await item.press('Space');
    await panel.locator('[aria-checked=true]').waitFor();
    assert.match(await panel.locator('[role=status]').innerText(), /^1 selected/);
    await item.press('d');
    await panel.locator('[data-out=true]').waitFor();
    await panel.locator('[data-focus=undo]').press('Enter');
    await panel.locator('[data-out=true]').waitFor({ state: 'detached' });
    const size = panel.locator('[data-focus=size]'), automatic = await size.innerText();
    for (const [next, shown] of [['64', /^64k/], ['', /^Automatic/]]) {
      await size.press('Enter');
      if (next) await panel.locator('.ctx-size input').fill(next);
      else await panel.locator('.ctx-size [aria-pressed]').first().click();
      await panel.locator('[data-focus=resize]').click();
      await page.waitForFunction(source => new RegExp(source).test(document.querySelector('#run-context [data-focus=size]')?.innerText), shown.source);
    }
    assert.equal((await size.innerText()).slice(0, -1), automatic.slice(0, -1));
    await page.keyboard.press('Escape');
    await page.locator('#side-drawer').waitFor({state:'hidden'});
    await page.setViewportSize({ width: 390, height: 844 });
    await page.locator('#sessions-open').click();
    await page.locator('#side-drawer:modal #session-panel #search-open').waitFor();
    await page.keyboard.press('Escape');
    await page.locator('#side-drawer').waitFor({state:'hidden'});
    assert.ok(await page.locator('#review').isVisible());
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.getByRole('button', { name: 'Split', exact: true }).click();
    await matrix('review-split');
    await page.locator('.review-head [data-review-focus=back]').click();
    // Controlled snapshots cover a busy board without executing synthetic tasks.
    await page.route('**/api/experimental/v0/sessions?*', async route => {
      if (route.request().method() !== 'GET') return route.continue();
      const response = await route.fetch(), data = await response.json();
      const base = data.sessions[0];
      const row = (id,title,extra={}) => ({...base,id,title,working:false,pending_interactions:0,pending_questions:0,pending_requests:[],goal_state:null,goal_objective:null,landed:null,worktree:null,completion_status:null,completion_verification:null,todos:null,updated_at_ms:now,...extra});
      await route.fulfill({ response, json: {...data, next_after:null, agents:{limit:2}, queue:[{id:9005,queue_id:'visual-queue',text:'Document the result',state:'queued',queued_at_ms:now,autonomy:'ask'}], sessions:[
        row(9001,'Update API examples and check compatibility',{working:true,run_started_at_ms:now-600000}),
        row(9002,'Review authentication boundary tests',{task_started_at_ms:now-1200000,task_ended_at_ms:now-240000,worktree:{id:'visual-review',state:'ready'},completion_status:'completed',completion_verification:{status:'passed',freshness:'fresh',total:2,passed:2}}),
        row(9003,'Investigate an interrupted task',{completion_status:'interrupted'}),
        row(9004,'Review the pending permission',{working:true,run_started_at_ms:now-300000,pending_interactions:1,pending_requests:[{run_id:'visual-run',request_id:77}]}),
        row(9005,'Document the result'),
      ]}});
    });
    await page.route('**/api/experimental/v0/sessions/9004?*', route => route.fulfill({ headers:{'bonsai-api-version':'experimental-v0'},json:{run_id:'visual-run',pending:[{kind:'permission',request_id:77,command:'cargo test --locked',decisions:['allow_once','deny']}]}}));
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.locator('#all-sessions').click();
    await page.locator('.inbox-card').waitFor();
    await matrix('busy');
    await page.getByRole('button', {name:'Board', exact:true}).click();
    await matrix('board');
    await page.getByRole('button', {name:'List', exact:true}).click();
    await page.getByRole('button', {name:'Timeline', exact:true}).click();
    await matrix('timeline');
    assert.deepEqual(report.errors, []);
    console.log(`PASS ${report.comparisons.length} CSS appearance comparisons; detector sensitivity verified. Images and report: ${output}`);
  } catch (error) {
    report.failure = clean(error.message);
    console.error(clean(error.message));
    process.exitCode = 1;
  } finally {
    fs.writeFileSync(path.join(output, 'report.json'), JSON.stringify(report,null,2)+'\n');
    writeReport(output, report);
    await browser.close();
  }
})().catch(error => { console.error(clean(error.message)); process.exitCode=1; });
