#!/usr/bin/env node
// Run only on a fresh verifier workspace. No saved user sessions are involved.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { chromium } = require(process.env.BONSAI_PLAYWRIGHT_MODULE || 'playwright-core');

// Use the production desktop tree with a simulated native project list.
// Record navigation requests without opening any real folders or webviews.
function desktopFixture() {
  const projects = Array.from({length: 20}, (_, i) => ({
    label: 'project-' + i,
    name: ['orchard-client-management-frontend · Work', 'orchard-client-management-frontend · Archive'][i] || 'Folder ' + i,
    path: i < 2 ? '~/projects/' + (i ? 'Archive' : 'Work') + '/orchard-client-management-frontend' : undefined,
    loading: i === 18,
    current: i === 0,
    saved: i > 1,
    agents: Array.from({length: i === 1 ? 100 : 1}, (_, id) => ({
      id: id + 1, title: 'Update reference ' + id, working: i === 1 && (id === 0 || id === 3), pending_interactions: i === 1 && id === 1 ? 1 : 0,
      queued: i === 1 && id === 2, run_started_at_ms: id === 0 || id === 3 ? Date.now() - 60000 : undefined,
    })),
  }));
  window.switches = [];
  let revision = 1;
  window.__BONSAI_DESKTOP__ = {send: async () => ({})};
  window.__TAURI_INTERNALS__ = {invoke: async (_, {event}) => {
    if (event.type === 'list' && event.revision !== revision) return [revision, structuredClone(projects)];
    if (event.type === 'pin') {
      projects.find(p => p.label === event.label).pinned = event.pinned;
      revision++;
    }
    if (event.type === 'switch') window.switches.push(event);
  }};
}

async function checkProjects(page) {
  const picker = page.getByRole('button', {name:'Switch project · orchard-client-management-frontend · Work'});
  await picker.waitFor();
  assert.equal(await page.locator('#project-choices button').count(), 0, 'only local sessions are mounted by default');
  assert.match(await page.innerText('#inbox-count'), /1/);
  await page.click('#inbox-open');
  const inbox = page.locator('#unified-inbox');
  assert.match(await inbox.innerText(), /approval.*orchard-client-management-frontend · Archive/s);
  await inbox.getByText('Respond').click();
  assert.deepEqual(await page.evaluate(() => window.switches.pop()), {type:'switch', label:'project-1', destination:{inbox:2}});
  await page.click('#palette-open');
  await page.fill('#palette-input', 'archive reference #98');
  await page.press('#palette-input', 'Enter');
  assert.deepEqual(await page.evaluate(() => window.switches.pop()), {type:'switch', label:'project-1', destination:{chat:98}});
  assert.equal(await page.locator('#activity-open,#activity-list').count(), 0);
  assert.equal(await page.innerText('#running-count'), '2 running');
  await page.click('#all-sessions');
  const mission = page.locator('#mission');
  const selected = () => page.evaluate(() => document.activeElement.parentElement.dataset.sessionId);
  await mission.locator('.running time[data-start]').nth(1).waitFor();
  assert.equal(await mission.locator('.running time[data-start]').count(), 2);
  assert.match(await mission.locator('.needs .mission-pick').innerText(), /Update reference 1.*Archive › orchard-client-management-frontend/s);
  await mission.locator('.mission-tools input').press('ArrowDown');
  assert.equal(await selected(), 'project-1:2');
  await page.keyboard.press('ArrowDown');
  assert.equal(await selected(), 'project-1:1');
  await page.keyboard.press('ArrowDown');
  assert.equal(await selected(), 'project-1:4');
  await page.keyboard.press('ArrowDown');
  assert.equal(await selected(), 'project-1:3');
  await page.keyboard.press('Enter');
  assert.equal(await mission.getByRole('button', {name:'Remove from queue'}).count(), 0, 'peer queue belongs to the peer');
  await mission.getByRole('button', {name:'Board',exact:true}).click();
  assert.equal(await mission.locator('.needs .card').count(), 1);
  assert.equal(await mission.locator('.queued .card').count(), 1);
  await mission.getByRole('button', {name:'List',exact:true}).click();
  const group = mission.getByLabel('Group by');
  const timing = mission.getByRole('button', {name:'Timeline',exact:true});
  await group.selectOption('project');
  await timing.click();
  const heading = mission.locator('.column.project > .label');
  assert.ok(await heading.isVisible(), 'project name stays visible with timing');
  assert.match(await heading.innerText(), /Archive/);
  await timing.click();
  await group.selectOption('status');
  await mission.locator('.needs .mission-pick').click();
  await mission.locator('.card-open').press('Enter');
  await page.click('#new-session');
  await picker.click();
  const tree = page.locator('.project-list');
  const focus = () => page.evaluate(() => document.activeElement.dataset.key || document.activeElement.id);
  const filter = page.locator('#filter');
  assert.equal(await picker.locator('.where').innerText(), 'Work');
  assert.match(await filter.getAttribute('title'), /folder name or path/);
  await filter.fill('~/projects/');
  await filter.press('ArrowUp');
  assert.equal(await focus(), 'project-1');
  const folder = page.locator('.choice .session[data-key="project-1"]');
  assert.equal(await folder.locator('.where').innerText(), 'Archive');
  assert.equal(await folder.locator('.where').evaluate(n => n.scrollWidth <= n.clientWidth), true);
  await page.keyboard.press('ArrowDown');
  assert.equal(await focus(), 'project-1', 'down stops at the last project');
  await page.keyboard.press('Escape');
  assert.equal(await focus(), 'filter');
  assert.equal(await filter.inputValue(), '');
  await filter.press('ArrowUp');
  assert.equal(await focus(), 'project-19');
  await page.keyboard.press('ArrowUp');
  assert.equal(await focus(), 'project-17', 'skip the project still opening');
  await filter.fill('no matching folder');
  await filter.press('Enter');
  assert.equal(await focus(), 'filter');
  await filter.press('Escape');
  await filter.press('ArrowDown');
  assert.equal(await focus(), 'project-0');
  await page.keyboard.press('ArrowUp');
  assert.equal(await focus(), 'filter');
  const star = page.locator('[data-key="project-19:pin"]');
  await filter.press('ArrowUp');
  await page.keyboard.press('Tab');
  assert.equal(await focus(), 'project-19:pin');
  for (const pressed of [true, false]) {
    await page.keyboard.press('Enter');
    await page.locator(`[data-key="project-19:pin"][aria-pressed=${pressed}]`).waitFor({state:'attached'});
    assert.equal(await focus(), 'project-19:pin', 'keyboard focus follows the pin after reordering');
    assert.ok(await star.evaluate(n => {
      const port = n.closest('.project-list').getBoundingClientRect(), rect = n.getBoundingClientRect();
      return rect.top >= port.top && rect.bottom <= port.bottom;
    }), 'the moved pin stays in view');
  }
  const position = await tree.evaluate(node => { node.scrollTop = node.scrollHeight; return node.scrollTop; });
  assert.ok(position > 0);
  const search = await page.locator('#filter').boundingBox();
  assert.ok(search.y + search.height <= (await tree.boundingBox()).y);
  // The row shows its actions under the pointer.
  const point = () => page.locator('.choice .session[data-key="project-19"]').hover();
  await point();
  await star.click();
  // It moves up to the other pins, away from the pointer.
  await page.locator('[data-key="project-19:pin"][aria-pressed=true]').waitFor({state:'attached'});
  assert.equal(await page.locator('.choice .session').first().getAttribute('data-key'),'project-19');
  assert.ok(await tree.evaluate(node => node.scrollTop > 0), 'pointer pinning does not jump to the top');
  await page.click('#sidebar-back');
  await picker.click();
  assert.equal(await star.getAttribute('aria-pressed'),'true');
  await page.fill('#filter', 'folder 19');
  await page.press('#filter', 'Enter');
  await page.click('#palette-open');
  await page.fill('#palette-input', 'switch archive');
  await page.press('#palette-input', 'Enter');
  await page.click('#search-open');
  await page.fill('#filter', '#2');
  assert.deepEqual(await page.locator('#project-choices .session').evaluateAll(rows => rows.map(row => row.dataset.key)), ['project-1:2']);
  await page.press('#filter', 'ArrowDown');
  await page.keyboard.press('ArrowUp');
  assert.equal(await page.evaluate(() => document.activeElement.id), 'filter');
  await page.fill('#filter','orchard-client-management-frontend · archive');
  const peer = page.locator('[data-key="project-1"]');
  await peer.press('ArrowLeft');
  assert.equal(await peer.getAttribute('aria-expanded'), 'false');
  await peer.press('ArrowRight');
  await peer.press('ArrowRight');
  assert.equal(await page.evaluate(() => document.activeElement.dataset.key), 'project-1:1');
  await page.keyboard.press('ArrowLeft');
  assert.equal(await page.evaluate(() => document.activeElement.dataset.key), 'project-1');
  await page.fill('#filter', 'reference 97');
  await page.locator('[data-key="project-1:98"]').waitFor();
  await page.press('#filter', 'Enter');
  await picker.click();
  await point();
  await page.click('[data-key="project-19:new"]');
  await picker.click();
  await point();
  await page.click('[data-key="project-19:history"]');
  assert.deepEqual(await page.evaluate(() => window.switches), [
    {type:'switch', label:'project-1', destination:{chat:2}},
    {type:'switch', label:'project-19', destination:'resume'},
    {type:'switch', label:'project-1', destination:'resume'},
    {type:'switch', label:'project-1', destination:{chat:98}},
    {type:'switch', label:'project-19', destination:'new'},
    {type:'switch', label:'project-19', destination:'history'},
  ]);
  await tree.evaluate(node => { node.scrollTop = 0; });
}

// Standalone so the interrupted run and its edited file use a fresh project.
async function checkSupervision(page) {
  const inbox = page.locator('#unified-inbox');
  const action = name => inbox.getByRole('button', {name, exact:true});
  const key = value => page.keyboard.press(value);
  let recoveries = 0, messages = 0;
  page.on('request', request => {
    if (request.method() === 'POST' && request.url().endsWith('/messages')) {
      messages++;
      if (request.postDataJSON().retry) recoveries++;
    }
  });
  const send = async text => {
    await page.fill('#message', text);
    await page.press('#message', 'Enter');
    await page.waitForFunction(() => !document.querySelector('#message').value);
  };
  await page.fill('#spawn-text', 'ask format');
  await page.press('#spawn-text', 'Enter');
  await page.waitForSelector('#pending .option');
  await key('Control+i');
  await inbox.locator('.option').first().waitFor();
  await key('j');
  await key('a');
  await inbox.locator('.option:focus').waitFor();
  await key('Enter');
  await action('Summary').click();
  await inbox.getByText('Answer received.', {exact:true}).waitFor();
  await action('Mark reviewed').click();
  await action('Reviewed 1').click();
  await action('Restore').click();
  await key('Escape');

  // Answering in chat should leave an active search ready for its next match.
  await send('ask format');
  const choice = page.locator('#pending .option').first();
  await choice.waitFor();
  await page.click('#find-open');
  await page.fill('#find-text', 'ask format');
  await page.waitForFunction(() => document.querySelector('#find-count').textContent === '2 of 2');
  await page.waitForTimeout(500); // Let the request card settle before answering.
  await choice.click();
  await page.waitForSelector('#find-text:focus');
  await key('Enter');
  assert.equal(await page.innerText('#find-count'), '1 of 2');
  await key('Escape');
  await page.waitForSelector('#stop', {state:'hidden'});

  await send('progress showcase');
  await page.waitForSelector('#stop:visible');
  await page.click('#inbox-open');
  await inbox.locator('.result-facts').filter({hasText:/1\/4.*Update the interface/}).waitFor();
  await key('Escape');
  await page.click('#stop');
  await page.waitForSelector('#resume-turn');
  await page.click('#inbox-open');
  await action('Resume').click();
  await inbox.getByText(/Recovery requested/).waitFor();
  await action('Mark reviewed').waitFor();
  await key('Escape');
  await page.waitForFunction(() => document.querySelector('#stop').hidden &&
    [...document.querySelectorAll('.assistant')].some(n => n.textContent.includes('Three tasks completed')));
  assert.equal(recoveries, 1);

  await send('failure showcase');
  await page.waitForSelector('#pending button:not([hidden]),.retry-run:visible');
  const allow = page.getByText('Allow once', {exact:true}).first();
  if (await allow.isVisible()) {
    // Clicks on a card that just appeared are ignored for 0.4 seconds.
    await page.waitForTimeout(500);
    await allow.click();
  }
  await page.waitForSelector('.retry-run:visible');
  await page.fill('#message', 'Unsent draft');
  const before = messages;
  await page.click('.repair button:has-text("Test connection")');
  await page.getByText('Endpoint responded. Chats may still need a valid key.', {exact:true}).waitFor();
  await page.click('.repair button:has-text("Reconnect")');
  const dialog = page.locator('.provider-dialog');
  await dialog.locator('input[type=password]').fill('synthetic-only');
  await dialog.getByLabel('Credential storage').selectOption('session');
  await dialog.locator('[type=submit]').click();
  const change = () => page.waitForResponse(r => r.url().endsWith('/model') && r.request().method() === 'POST');
  const reload = change();
  await dialog.getByText('Apply to chat').click();
  assert.equal((await reload).status(), 200);
  await page.waitForSelector('.retry-run:visible');
  await page.click('.repair button:has-text("Switch model")');
  await page.fill('#palette-input', 'mock-text-model');
  const switched = change();
  await key('Enter');
  assert.equal((await switched).status(), 200);
  await page.waitForFunction(() => document.querySelector('#model').textContent.includes('mock-text-model'));
  assert.equal(messages, before);
  assert.equal(await page.inputValue('#message'), 'Unsent draft');

  const desktop = page.viewportSize();
  await page.setViewportSize({width:320, height:800});
  await page.focus('#chat-menu-open');
  await key('Enter');
  const menu = page.locator('#chat-menu-list');
  await menu.waitFor();
  await key('ArrowUp');
  assert.equal(await page.evaluate(() => document.activeElement.id), 'chat-delete');
  await key('ArrowUp');
  assert.equal(await page.evaluate(() => document.activeElement.dataset.format), 'json');
  await key('ArrowDown');
  await key('ArrowDown');
  assert.equal(await page.evaluate(() => document.activeElement.id), 'rename-open');
  const bounds = await menu.boundingBox();
  assert.ok(bounds.x >= 0 && bounds.x + bounds.width <= 320, 'Session actions fit on a narrow phone');
  await key('Escape');
  await menu.waitFor({state:'hidden'});
  assert.equal(await page.evaluate(() => document.activeElement.id), 'chat-menu-open');
  await page.setViewportSize(desktop);

  await page.click('#inbox-open');
  await action('Retry').waitFor();
  assert.equal(await action('Reconnect').count(), 0);
  assert.equal(await action('Switch model').count(), 0);
  await action('Summary').click();
  await inbox.getByText('recovery-proof.txt', {exact:true}).waitFor();
  await action('Reconnect').waitFor();
  await action('Switch model').waitFor();
  await page.setViewportSize({width:390, height:844});
  assert.ok(await inbox.evaluate(node => node.scrollWidth <= node.clientWidth));
  await action('Retry').click();
  await inbox.getByText(/Recovery requested/).waitFor();
  // The mock streams five chunks two seconds apart. Review is available
  // only after the completed result replaces the working row.
  await inbox.locator('.inbox-result[data-group="2"]').waitFor({timeout:25000});
  await action('Mark reviewed').waitFor();
  await action('Summary').click();
  await inbox.getByText(/No completed tool call was replayed/).waitFor();
  assert.equal(recoveries, 2);
  assert.equal(await page.inputValue('#message'), 'Unsent draft');

  // A text-only mock cannot satisfy these requests. Neither is a connection
  // error. Reviewing one result must not arm Retry on the next one.
  await key('Escape');
  await page.setViewportSize(desktop);
  for (const file of ['one.md', 'two.md']) {
    await page.click('#new-session');
    await page.fill('#spawn-text', 'Update the reference guide in ' + file);
    await page.press('#spawn-text', 'Enter');
    await page.locator('#resume-turn').waitFor();
  }
  await page.click('#inbox-open');
  await action('Issues 2').click();
  const issues = inbox.locator('.inbox-result');
  const first = issues.first();
  await first.getByRole('button', {name:'Summary'}).click();
  const notes = first.locator('.result-notes');
  await notes.getByText('Bonsai could not confirm the requested workspace change.').waitFor();
  assert.equal(await notes.getByText(/^Update the reference guide/).count(), 0);
  assert.equal(await action('Reconnect').count(), 0);
  assert.equal(await action('Switch model').count(), 0);
  await first.getByRole('button', {name:'Mark reviewed'}).press('Enter');
  await inbox.locator('.inbox-result:focus').waitFor();
  await key('Enter');
  await inbox.waitFor({state:'hidden'});
  await page.locator('#resume-turn').waitFor();
  assert.equal(recoveries, 2, 'opening the next issue must not retry it');

  // An accepted retry can have been interrupted before the user receives
  // its receipt. A lost response must not turn into a second request.
  await page.click('#new-session');
  await page.fill('#spawn-text', 'slow');
  await page.press('#spawn-text', 'Enter');
  await page.getByText('Slow reply', {exact:false}).first().waitFor();
  await page.click('#stop');
  const resume = page.locator('#resume-turn');
  await resume.waitFor();
  await page.fill('#message', 'Preserve this draft');
  const requests = [];
  await page.route('**/sessions/*/messages', async route => {
    const body = route.request().postDataJSON();
    requests.push(body);
    if (requests.length === 1) return route.abort();
    await route.fulfill({status:202, headers:{'bonsai-api-version':'experimental-v0'},
      json:{run_id:'earlier-attempt', state:'interrupted'}});
  });
  await resume.getByRole('button', {name:'Resume'}).click();
  await resume.getByText(/not confirmed/).waitFor();
  await page.click('#inbox-open');
  const feedback = inbox.locator('.inbox-feedback');
  for (let i = 0; i < 2; i++) {
    await action('Resume').click();
    await feedback.getByText(/interrupted/i).waitFor();
    assert.equal(requests.length, 2, 'never repeat an acknowledged retry');
  }
  assert.ok(requests[0].retry.after_run_id);
  assert.deepEqual(requests[1], requests[0]);
  await key('Escape');
  assert.match(await resume.innerText(), /interrupted/i);
  assert.ok(await resume.getByRole('button', {name:'Resume'}).isDisabled());
  assert.equal(await page.inputValue('#message'), 'Preserve this draft');
}

// Lose the HTTP response after the real server accepted the request. The
// context preference is saved on creation, before this failure occurs.
async function checkLostStart(page) {
  const sessions = [], admissions = [];
  // Lose the JSON body after creation, then the whole response after
  // queue admission. Both retries must target the original submission.
  await page.route('**/sessions', async route => {
    const request = route.request();
    if (request.method() !== 'POST') return route.continue();
    const { request_id, context_size } = request.postDataJSON();
    sessions.push([request_id, context_size]);
    if (sessions.length !== 1) return route.continue();
    const response = await route.fetch();
    assert.equal(response.status(), 201);
    await route.fulfill({response, body:'{"session_id":'});
  });
  await page.route('**/sessions/*/queue', async route => {
    const request = route.request();
    if (request.method() !== 'POST') return route.continue();
    admissions.push([new URL(request.url()).pathname, request.postDataJSON().request_id]);
    if (admissions.length !== 1) return route.continue();
    const response = await route.fetch();
    assert.equal(response.status(), 202);
    await route.abort('failed');
  });
  const draft = page.locator('#spawn-text');
  await draft.fill('Describe the fixture');
  await page.locator('.spawn-model').click();
  await page.getByLabel('Another size, in thousands of tokens').fill('64');
  await page.press('#palette-input', 'Enter');
  await page.locator('#spawn-text:focus').waitFor();
  const warning = page.locator('.spawn-error').filter({hasText:'Start unconfirmed'});
  await draft.press('Enter');
  await warning.waitFor();
  assert.equal(await draft.inputValue(), 'Describe the fixture');
  assert.equal(admissions.length, 0);
  await Promise.all([
    page.waitForEvent('requestfailed', req => req.url().endsWith('/queue') && req.method() === 'POST'),
    draft.press('Enter'),
  ]);
  await warning.waitFor();
  assert.equal(await draft.inputValue(), 'Describe the fixture');
  await draft.press('Enter');
  await page.locator('.assistant').first().waitFor();
  await page.locator('#sessions .session').first().waitFor();
  assert.equal(sessions.length, 2);
  assert.ok(sessions[0][0]);
  assert.equal(sessions[0][1], 64000);
  assert.deepEqual(sessions[1], sessions[0]);
  assert.equal(admissions.length, 2);
  assert.ok(admissions[0][1]);
  assert.deepEqual(admissions[1], admissions[0]);
  assert.equal(await page.locator('#sessions .session').count(), 1);
}

async function check() {
  const root = path.resolve(__dirname, '../../../../target/web-verification');
  const run = fs.realpathSync(path.join(root, 'current'));
  assert.ok(run.startsWith(root + path.sep) && fs.existsSync(path.join(run, 'mock-url')), 'Use web.sh start with a mock model');
  const launch = fs.readFileSync(path.join(run, 'url'), 'utf8').trim();
  const url = new URL(launch);
  assert.ok(url.protocol === 'http:' && ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname));
  const browser = await chromium.launch({channel: 'chrome'});
  const page = await browser.newPage({viewport: {width: 1250, height: 800}, reducedMotion: 'reduce'});
  try {
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', e => errors.push(e.message));
    const visible = selector => page.locator(selector).first().waitFor();
    const click = selector => page.locator(selector).first().click();
    const key = value => page.keyboard.press(value);
    const count = n => page.waitForFunction(n => document.querySelectorAll('#sessions .session').length === n, n);
    const openHistory = async query => {
      await click('#sidebar-more');
      await click('#manage-history');
      const dialog = page.getByRole('dialog', { name:'Delete chats' });
      const review = dialog.getByRole('button', { name:/Review/ });
      await dialog.waitFor();
      assert.equal(await dialog.locator(':checked').count(), 0);
      assert.ok(await review.isDisabled());
      await key('Enter');
      assert.ok(!await page.locator('#confirm').isVisible());
      if (query !== 'All project history') await dialog.getByRole('searchbox').fill(query);
      await dialog.getByRole('checkbox', {name:new RegExp(query)}).check();
      assert.match(await review.innerText(), /1 chat\b/);
      await review.click();
      await visible('#confirm');
      assert.equal(await page.evaluate(() => document.activeElement.value), 'cancel');
    };
    const desktop = process.argv.includes('--desktop');
    if (desktop) {
      const bridge = fs.readFileSync(path.resolve(__dirname, '../../../../desktop/src/projects.js'), 'utf8');
      await page.addInitScript({content: `(${desktopFixture})();\n${bridge}`});
    }
    await page.goto(launch);
    await visible('#new-chat .spawn-model');
    await visible('#sessions .empty-list');
    if (process.argv.includes('--lost-start')) {
      await checkLostStart(page);
      assert.deepEqual(errors, []);
      console.log('PASS one session and one queue admission after a lost response');
      return;
    }
    if (process.argv.includes('--supervision')) {
      await checkSupervision(page);
      assert.deepEqual(errors, []);
      console.log('PASS inbox, live progress, resume, reconnect, model switch and retry with draft');
      return;
    }
    if (desktop) await checkProjects(page);
    const panel = await page.locator('#session-panel').boundingBox();
    assert.ok(panel.y < 90 && panel.y + panel.height === 800, 'The tree fills the sidebar below the header');
    await page.focus('#divider');
    await key('ArrowRight');
    assert.equal(await page.getAttribute('#divider', 'aria-valuenow'), '280');
    await page.dblclick('#divider');
    assert.equal(await page.getAttribute('#divider', 'aria-valuenow'), '264');
    // Keep an unsent draft and its selection readable when the viewport
    // changes without another input event.
    const draftBox = page.locator('#spawn-text');
    const beforeResize = 'Preserve this draft while choosing execution settings';
    await draftBox.fill(beforeResize);
    await draftBox.press('Shift+ArrowLeft');
    const selection = await draftBox.evaluate(node => [node.selectionStart, node.selectionEnd]);
    const oldViewport = page.viewportSize();
    for (const viewport of [{ width: 320, height: 568 }, oldViewport]) {
      await page.setViewportSize(viewport);
      await page.evaluate(async () => {
        await document.fonts.ready;
        await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
      });
      const state = await draftBox.evaluate(node => ({
        visible: node.scrollHeight <= node.clientHeight + 1,
        value: node.value, selection: [node.selectionStart, node.selectionEnd],
        focused: document.activeElement === node,
      }));
      assert.deepEqual(state, { visible: true, value: beforeResize, selection, focused: true });
    }
    // A short label should fit in the picker at the largest text size.
    // On a wrapped row a short goal target could tap the workspace above it.
    await page.setViewportSize({width:320,height:568});
    await page.evaluate(() => { document.documentElement.dataset.textSize = 'larger'; });
    const goal = page.locator('.spawn-goal');
    const box = await goal.boundingBox();
    assert.ok(box.height >= 44, 'Give the goal label a full touch target');
    assert.ok(await page.locator('.spawn-model').evaluate(n => n.scrollWidth <= n.clientWidth),
      'Keep the short model name visible');
    const checkbox = page.locator('#spawn-goal');
    assert.equal(await checkbox.isChecked(), false);
    await goal.click({position:{x:10,y:5}});
    assert.equal(await checkbox.isChecked(), true);
    await checkbox.press('Space');
    assert.equal(await checkbox.isChecked(), false);
    await page.evaluate(() => { delete document.documentElement.dataset.textSize; });
    await draftBox.fill('More details\n'.repeat(20));
    await page.setViewportSize({width:320,height:320});
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    assert.ok(await draftBox.evaluate(node => {
      node.scrollTop = node.scrollHeight;
      return node.scrollTop > 0 && node.scrollTop + node.clientHeight >= node.scrollHeight - 1;
    }), 'Long drafts scroll inside the editor');
    for (const selector of ['.spawn .primary','.spawn-actions']) {
      const row = await page.locator(selector).boundingBox();
      assert.ok(row.y >= 0 && row.y + row.height <= 320, 'Keep new chat actions in view');
    }
    await page.setViewportSize(oldViewport);
    await page.fill('#spawn-text', 'First task');
    await click('#settings-open');
    await visible('#settings-title');
    for (const [label, choices] of [
      ['Theme', ['System', 'Light', 'Dark']],
      ['Text size', ['Standard', 'Large', 'Larger']],
      ['Density', ['Comfortable', 'Compact']],
    ]) {
      const row = page.getByRole('group', {name:label, exact:true});
      const selected = name => row.getByRole('button', {name, pressed:true, exact:true});
      await selected(choices[0]).focus();
      const navigate = async (direction, expected) => {
        await key(direction);
        await selected(expected).waitFor();
        assert.equal(await row.getByRole('button', {pressed:true}).count(), 1);
        assert.ok(await selected(expected).evaluate(node => document.activeElement === node),
          label + ' focus follows the selection');
        if (label === 'Theme' && expected !== 'System') {
          await visible('html[data-theme=' + expected.toLowerCase() + '] #settings');
        }
      };
      for (const value of choices.slice(1)) await navigate('ArrowRight', value);
      await navigate('ArrowRight', choices.at(-1));
      for (const value of choices.slice(0, -1).reverse()) await navigate('ArrowLeft', value);
      await navigate('ArrowLeft', choices[0]);
    }
    assert.equal(await page.inputValue('#spawn-text'), 'First task');
    await click('#settings .settings-choice input');
    await visible('html[data-motion=reduce] #settings');
    await click('#settings .settings-choice input');
    await visible('html[data-motion=system] #settings');
    for (const section of ['Appearance', 'Providers', 'Notifications', 'Shortcuts', 'Project', 'Agents', 'Skills', 'MCP servers', 'New chats']) {
      const tab = page.locator('#settings nav').getByRole('button', {name:section});
      await tab.click();
      assert.equal(await tab.getAttribute('aria-pressed'), 'true');
      if (section === 'Providers') {
        await page.locator('.provider-connection').getByText('Test connection').click();
        await page.getByText('Endpoint responded. Chats may still need a valid key.', {exact:true}).waitFor();
      }
    }
    const agentMode = scope => page.locator('#settings [data-field=' + scope + '-mode]').first();
    await agentMode('app').selectOption('plan');
    await page.waitForFunction(() => document.querySelector('.spawn-mode').value === 'plan');
    await agentMode('project').selectOption('code');
    await page.waitForFunction(() => document.querySelector('.spawn-mode').value === 'code');
    await page.getByRole('button', {name:'Use default for Agent'}).click();
    await page.waitForFunction(() => document.querySelector('.spawn-mode').value === 'plan');
    await agentMode('app').selectOption('code');
    await page.waitForFunction(() => document.querySelector('.spawn-mode').value === 'code');
    await click('#settings [data-field=project-model]');
    await page.fill('#palette-input', 'mock-text-model');
    await key('Enter');
    await page.waitForFunction(() => document.querySelector('.spawn-model').textContent === 'mock-text-model');
    await page.setViewportSize({width:355,height:794});
    const model = page.locator('#settings button[data-field=project-model]').first();
    const reset = page.getByRole('button', {name:'Use default for Model'});
    await reset.waitFor();
    await model.waitFor();
    // Stacked phone labels should not inherit the desktop row padding.
    const spacing = await model.evaluate(button => {
      const row = button.closest('.pref-line');
      const heading = row.closest('.settings-section').querySelector('.settings-section-head');
      return row.querySelector('strong').getBoundingClientRect().top - heading.getBoundingClientRect().bottom;
    });
    assert.ok(spacing <= 16, 'Keep the first setting near its heading');
    assert.ok(await page.locator('#settings [data-field]').evaluateAll(fields => fields.every(field => {
      const { width, height } = field.getBoundingClientRect();
      return width >= 44 && height >= 44;
    })), 'Give both project and app defaults full touch targets');
    // The Settings row already says Workspace. The standalone picker
    // needs the noun, but repeating it in the two columns clips on phones.
    const automatic = '#settings select[data-field$="-isolation"] option[value=auto]';
    assert.deepEqual(await page.locator(automatic).allTextContents(), ['Automatic', 'Automatic']);
    assert.equal(await page.locator('.spawn-isolation option[value=auto]').first().textContent(), 'Auto workspace');
    const bounds = await model.boundingBox();
    assert.ok(bounds.y + bounds.height <= (await reset.boundingBox()).y);
    assert.ok(await model.evaluate(node => node.scrollHeight <= node.clientHeight + 1));
    await reset.click();
    await page.waitForFunction(() => document.querySelector('.spawn-model').textContent === 'mock-model');
    await page.setViewportSize({width:1250,height:800});
    await click('.settings-nav .back-button');
    await visible('#spawn-text:focus');
    assert.equal(await page.inputValue('#spawn-text'), 'First task');
    await key('Shift+Enter');
    assert.equal(await page.inputValue('#spawn-text'), 'First task\n');
    await click('.spawn-model');
    assert.equal(await page.locator('#palette-list .group').count(), 1, 'One heading for the mock provider');
    const modelAction = name => page.locator('#model-tools').getByRole('button', {name, exact:true}).click();
    await modelAction('☆ Favorite');
    await visible('#model-tools .link-button[aria-pressed=true]');
    await modelAction('Compare');
    await key('ArrowDown');
    assert.match(await page.innerText('#model-spec'), /Attachments/);
    assert.equal(await page.locator('#model-spec > .model-facts').count(), 2);
    const sizes = page.locator('#model-spec [aria-label="Context size"]');
    assert.ok(await sizes.isVisible());
    assert.equal(await sizes.locator('[aria-pressed=true]').count(), 1);
    await modelAction('End comparison');
    await modelAction('Favorites');
    assert.equal(await page.locator('#palette-list [data-index]').count(), 1);
    await modelAction('All');
    await page.fill('#palette-input', 'does-not-exist');
    await visible('#palette-list .empty');
    await page.fill('#palette-input', 'mock-model');
    await key('Enter');
    await visible('#spawn-text:focus');
    await count(0);
    await click('#all-sessions');
    await click('#new-session');
    await visible('#spawn-text:focus');
    assert.equal(await page.inputValue('#spawn-text'), 'First task\n');
    await page.press('#spawn-text', 'Enter');
    await visible('.assistant');
    await count(1);
    await page.fill('#message', 'Preserve this draft');
    if (desktop) {
      // Session 1 exists both here and in the other projects. Arrow keys
      // browse chats only. Tab still reaches the project controls.
      const current = () => page.evaluate(() => document.activeElement.dataset.key ?? document.activeElement.dataset.id);
      await click('#search-open');
      await page.fill('#filter', '#1');
      assert.equal(await page.locator('#project-name .where').innerText(), 'Work');
      assert.equal(await page.locator('[data-key="project-1"] .where').innerText(), 'Archive');
      assert.equal(await page.locator('.project-list').evaluate(n => n.scrollWidth <= n.clientWidth), true,
        'the current project and peer headings fit without horizontal scrolling');
      await key('ArrowDown');
      assert.equal(await current(), '1');
      await key('ArrowDown');
      assert.equal(await current(), 'project-1:1');
      await key('ArrowUp');
      assert.equal(await current(), '1');
      await key('Escape');
      assert.equal(await page.inputValue('#filter'), '');
      assert.equal(await page.locator('#project-choices .session').count(), 0);
      await key('Escape');
      assert.equal(await page.inputValue('#message'), 'Preserve this draft');
    }
    await page.focus('#sidebar-more');
    await key('ArrowDown');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'saved-plans');
    await key('ArrowDown');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'manage-history');
    await key('Escape');
    assert.equal(await page.evaluate(() => document.activeElement.id), 'sidebar-more');
    await click('#sidebar-more');
    await page.focus('#message');
    assert.ok(await page.locator('#sidebar-options').isHidden());
    await click('#sidebar-more');
    await click('#saved-plans');
    await visible('#plan-library');
    await click('.library-head .back-button');
    await visible('#conversation');
    await click('#settings-open');
    await visible('#settings-title');
    await page.press('#inbox-open','Enter');
    await visible('#inbox-title:focus');
    await key('Escape');
    await visible('#inbox-open:focus');
    await visible('#settings-title');
    await key('Escape');
    await visible('#conversation');
    assert.equal(await page.inputValue('#message'), 'Preserve this draft');
    await click('#all-sessions');
    await visible('#mission .card-open');
    // A single finished chat opens directly in the detail pane.
    if (desktop) await page.locator('.mission-pick').filter({hasText:'First task'}).first().click();
    else {
      assert.equal(await page.locator('#mission [data-session-id]').count(), 1);
      assert.equal(await page.locator('#mission .column-empty').count(), 0);
      const title = page.locator('#mission .card-title');
      assert.ok(await title.isVisible(), 'The only chat still needs a visible heading');
      assert.match(await title.innerText(), /First task/);
    }
    await click('.card-open');
    await visible('#message');
    assert.equal(await page.inputValue('#message'), 'Preserve this draft');
    await click('#context-open');
    await visible('#side-drawer[open]');
    await key('Escape');
    await click('#new-session');
    await visible('#spawn-text:focus');
    await page.fill('#spawn-text', 'Second task');
    await click('.spawn button.primary');
    await visible('.assistant');
    await count(2);
    if (process.argv.includes('--queue')) {
      const sent = [];
      page.on('request', request => {
        if (request.url().endsWith('/messages')) sent.push(request.postDataJSON().text);
      });
      const reply = async text => {
        await page.fill('#message', text);
        await visible('#send:enabled');
        await page.press('#message', 'Enter');
        await page.waitForFunction(() => !document.querySelector('#message').value);
      };
      await reply('slow');
      await visible('#stop');
      await reply('edit this');
      await reply('cancel me');
      await reply('last');
      await page.fill('#message', 'Still drafting');
      await page.getByRole('button', {name:'Remove · reply 2'}).click();
      await page.getByRole('button', {name:'Move up · reply 2'}).click();
      await page.getByRole('button', {name:'Edit · reply 2'}).click();
      await page.fill('#replies textarea:visible', 'next');
      await page.press('#replies textarea:visible', 'Enter');
      await page.getByRole('button', {name:'Move up · reply 2'}).click();
      assert.equal(await page.inputValue('#message'), 'Still drafting');
      await page.waitForFunction(() => document.querySelectorAll('#replies > div').length === 2);
      await click('#all-sessions');
      await page.waitForFunction(() => document.querySelectorAll('.mission-pick').length >= 2);
      await click('.mission-modes button:nth-child(2)');
      await page.waitForFunction(() => document.querySelectorAll('.card-open').length >= 2);
      await click('.mission-modes button:first-child');
      await click('.mission-tools [aria-pressed=false]');
      await visible('.run-track');
      await click('.mission-tools [aria-pressed=true]');
      await visible('.mission-info .card-open');
      await page.waitForRequest(r => r.url().endsWith('/messages') && r.postDataJSON().text === 'last', {timeout:30000});
      assert.deepEqual(sent, ['slow', 'next', 'last']);
      await page.locator('#sessions .session').filter({hasText:'Second task'}).first().click();
      await visible('#message');
      assert.equal(await page.inputValue('#message'), 'Still drafting');
      // The final POST can precede both SSE attachment and the response. A hidden
      // Stop button alone also matches that gap, before the queued run starts.
      await page.locator('.assistant').filter({hasText:'Mock reply: last'}).last().waitFor();
      await page.waitForFunction(() => !document.querySelector('#replies').childElementCount && document.querySelector('#stop').hidden);
      await reply('slow again');
      await visible('#stop');
      await reply('must not send');
      await click('#stop');
      await page.waitForFunction(() => document.querySelector('#replies').textContent.includes('Paused'));
      await page.getByRole('button', {name:'Remove · reply 1'}).click();
      assert.deepEqual(sent, ['slow', 'next', 'last', 'slow again']);
      await visible('#resume-turn');
      assert.match(await page.innerText('#resume-turn'), /slow again/);
      assert.doesNotMatch(await page.innerText('#resume-turn'), /interrupted/i);
      const stopped = page.locator('.completion[data-status=interrupted]').last();
      assert.equal((await stopped.innerText()).match(/interrupted/gi)?.length, 1);
      assert.match(await stopped.innerText(), /partial work may remain/i);
      const resume = page.waitForRequest(r => r.url().endsWith('/messages') && r.postDataJSON().retry);
      await click('#resume-turn button');
      assert.ok((await resume).postDataJSON().retry.after_run_id);
      // Resume sends a continuation, not another copy of the interrupted prompt.
      await page.locator('.assistant').filter({hasText:'Mock reply: Continue my last request after the interrupted run'}).waitFor();
      await page.waitForFunction(() => document.querySelector('#resume-turn').hidden && document.querySelector('#stop').hidden);
      // Send now joins the running turn: one run, no stop, no second copy.
      // A slow fixture takes 11 seconds including the finish and usage events.
      // Wait for this response's final chunk, not one from an earlier turn.
      const streams = page.locator('.assistant').filter({hasText:'Slow reply 20/20.'});
      const currentStream = streams.nth(await streams.count());
      await reply('slow');
      await visible('#stop');
      await reply('join this turn');
      const joining = page.waitForResponse(r => r.url().endsWith('/messages') && r.request().postDataJSON().into_run);
      await page.getByRole('button', {name:'Send now · reply 1'}).click();
      const joined = await joining;
      assert.equal(joined.status(), 202);
      assert.equal((await joined.json()).run_id, joined.request().postDataJSON().into_run);
      // The correction joins the next model call after the stream finishes.
      await currentStream.waitFor({timeout:20000});
      await page.locator('.assistant').filter({hasText:'Mock reply: join this turn'}).last().waitFor();
      await page.waitForFunction(() => !document.querySelector('#replies').childElementCount && document.querySelector('#stop').hidden);
      assert.equal(sent.filter(text => text === 'join this turn').length, 1);
      await reply('slow');
      await visible('#stop');
      await reply('Send this first');
      const attempts = [];
      await page.route('**/messages', async route => {
        attempts.push(route.request().postDataJSON());
        if (attempts.length > 1) return route.continue();
        const response = await route.fetch();
        assert.equal(response.status(), 202);
        await route.abort();
      });
      await page.getByRole('button', {name:'Stop & send · reply 1'}).click();
      await click('#confirm-ok');
      await page.getByRole('button', {name:'Check delivery · reply 1'}).click();
      await page.waitForFunction(() => !document.querySelector('#replies').childElementCount);
      assert.equal(attempts.length, 2);
      assert.deepEqual(attempts[1], attempts[0], 'check the original receipt instead of resending');
      assert.ok(attempts[0].queued_after);
    }
    await openHistory('First task');
    assert.match(await page.innerText('#confirm-title'), /1 chat\b/);
    assert.match(await page.innerText('#confirm-text'), /First task/);
    const previousSize = page.viewportSize();
    await page.setViewportSize({width:320,height:320});
    // Even an unbroken title should leave the count and Cancel in view.
    await page.locator('#confirm-text').evaluate(n => { n.textContent += 'x'.repeat(300); });
    assert.ok(await page.locator('#confirm').evaluate(n =>
      n.scrollWidth <= n.clientWidth && n.scrollHeight <= n.clientHeight &&
      n.querySelector('p').scrollHeight > n.querySelector('p').clientHeight));
    await key('Escape');
    await page.setViewportSize(previousSize);
    await count(2);
    await openHistory('First task');
    await click('#confirm-ok');
    await count(1);
    await page.setViewportSize({width: 390, height: 844});
    await click('#sessions-open');
    await click('#search-open');
    await page.fill('#filter', 'Second task');
    await click('#drawer-close');
    await click('#sessions-open');
    await visible('#filter:focus');
    assert.equal(await page.inputValue('#filter'), 'Second task');
    await click('#sidebar-back');
    await visible('#search-open:focus');
    await click('#drawer-close');
    await visible('#sessions-open:focus');
    await page.press('#inbox-open','Enter');
    await visible('#inbox-title:focus');
    await key('Escape');
    await visible('#inbox-open:focus');
    await click('#sessions-open');
    await openHistory('All project history');
    assert.match(await page.innerText('#confirm-title'), /1 chat\b/);
    assert.match(await page.innerText('#confirm-text'), /All project history/);
    await click('#confirm-ok');
    await visible('#new-chat');
    await count(0);

    // Use a session-only synthetic key after all chat requests are finished.
    // The operator endpoint should save it without attempting a paid request.
    await page.fill('#spawn-text', 'Keep this draft');
    await click('.spawn-model');
    await page.fill('#palette-input', 'does-not-exist');
    await click('#connect-provider');
    const dialog = page.locator('.provider-dialog');
    const search = dialog.getByRole('searchbox');
    await search.fill('claude');
    await search.press('Enter');
    const password = dialog.locator('input[type=password]');
    await password.fill('discard-me');
    await dialog.getByText('All providers').click();
    await search.fill('chatgpt');
    await search.press('Enter');
    await dialog.getByText('Import Codex login', {exact:true}).click();
    await visible('.provider-dialog .error');
    assert.match(await dialog.innerText(), /codex login/);
    await dialog.getByText('All providers').click();
    await search.fill('openai api');
    await search.press('ArrowDown');
    await key('Enter');
    assert.equal(await password.inputValue(), '');
    await password.fill('synthetic-only');
    await dialog.getByLabel('Credential storage').selectOption('session');
    await click('.provider-dialog [type=submit]');
    await dialog.getByText('Choose model').click();
    assert.deepEqual(await page.locator('#palette-list .group').allTextContents(), ['OpenAI API']);
    await key('Enter');
    await visible('#spawn-text:focus');
    assert.equal(await page.inputValue('#spawn-text'), 'Keep this draft');
    assert.match(await page.locator('.spawn-model').getAttribute('title'), /^openai · /);
    await count(0);
    assert.deepEqual(errors, []);
    console.log('PASS new chat, provider setup, model search, Mission Control, drafts, panels and confirmed history deletion');
  } catch (error) {
    await page.screenshot({path: path.join(run, 'workspace-error.png')});
    throw error;
  } finally { await browser.close(); }
}

check().catch(error => {
  console.error(error.message.replace(/#launch=[A-Za-z0-9_-]+/g, '#launch=<redacted>'));
  process.exitCode = 1;
});
