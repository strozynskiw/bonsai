// Run via web.sh ten. Two independent servers share only the scratch database.
// Relay the desktop's real summary messages between WebKit pages. No prompts,
// tokens, decisions or transcript data pass through the simulated native bridge.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {execFileSync} = require('node:child_process');
const {webkit} = require(process.env.BONSAI_PLAYWRIGHT_MODULE || 'playwright-core');

const root = path.resolve(__dirname, '../../../../target/web-verification');
const runs = process.argv.slice(2).map(p => fs.realpathSync(p));
assert.equal(runs.length, 2);
const read = (run, name) => fs.readFileSync(path.join(run, name), 'utf8').trim();
const urls = runs.map(run => {
  assert.ok(run.startsWith(root + '/ten-') && fs.existsSync(path.join(run, 'mock-url')));
  const url = new URL(read(run, 'url'));
  assert.ok(url.protocol === 'http:' && ['localhost','127.0.0.1','[::1]'].includes(url.hostname));
  return url.href;
});
const pids = runs.map(run => Number(read(run, 'web.pid')));
const rss = () => execFileSync('ps', ['-o', 'rss=', '-p', pids.join(',')], {encoding:'utf8'})
  .trim().split(/\s+/).reduce((sum, n) => sum + Number(n), 0) / 1024;
const desktop = fs.readFileSync(path.resolve(__dirname, '../../../../desktop/src/projects.js'), 'utf8');
const projects = ['Orchard','Grove'].map(name => ({label:name, name, agents:[]}));
let revision = 1;
const inbox = '#unified-inbox';
const local = inbox + ' .inbox-card';
const peer = inbox + ' .inbox-result[data-group="0"]';
const rows = inbox + ' .inbox-result';
const waitCount = (p,selector,count) => p.waitForFunction(([s,n]) =>
  document.querySelectorAll(s).length === n, [selector,count]);
function median(values) {
  const sorted = [...values].sort((a,b) => a-b);
  const mid = Math.floor(values.length/2);
  return sorted.length % 2 ? sorted[mid] : (sorted[mid-1]+sorted[mid])/2;
}
const stats = values => ({samples:values.length,median:median(values),max:Math.max(...values)});

async function check() {
  const browser = await webkit.launch();
  const errors = [], starts = [], draws = [], loads = [], switches = [], memory = {};
  const pages = [];
  let peak = 0, timer;
  try {
    for (const [i,url] of urls.entries()) {
      const p = await browser.newPage({viewport:{width:1250,height:800},reducedMotion:'reduce'});
      pages.push(p);
      p.setDefaultTimeout(25000);
      p.on('pageerror', e => errors.push(e.message));
      await p.exposeFunction('projectEvent', event => {
        if (event.type === 'list' && event.revision !== revision)
          return [revision,projects.map((proj,j) => ({...proj,current:i===j}))];
        if (event.type === 'publish') {
          projects[i].agents = event.agents ?? [];
          revision++;
        }
        if (event.type === 'switch') switches.push(event);
      });
      await p.addInitScript({content:
        'window.__BONSAI_DESKTOP__={send:async()=>({})};' +
        'window.__TAURI_INTERNALS__={invoke:(_, {event})=>window.projectEvent(event)};\n' + desktop});
      await p.goto(url);
      await p.waitForSelector('#spawn-text:focus');
      assert.equal(await p.locator('#sessions .session').count(),0);
    }
    const both = fn => Promise.all(pages.map(fn));
    memory.idle = rss();
    timer = setInterval(() => { peak = Math.max(peak,rss()); },500);
    const open = async p => {
      const ms = await p.evaluate(async () => {
        const start = performance.now();
        document.querySelector('#inbox-open').click();
        while (!document.querySelector('#unified-inbox[open] .rewind-body')?.getClientRects().length) {
          if (performance.now()-start>5000) throw new Error('Inbox failed to open');
          await new Promise(requestAnimationFrame);
        }
        await new Promise(requestAnimationFrame);
        return performance.now()-start;
      });
      draws.push(Math.round(ms));
    };
    // Hold five questions and five writes until all ten are accounted for.
    await both(async (p,i) => {
      for (let j=0;j<5;j++) {
        if (j) await p.click('#new-session');
        await p.fill('#spawn-text', (i+j)%2 ? 'ask format' : 'write proof'+j+'.txt');
        await p.waitForSelector('.spawn button.primary:enabled');
        const t = performance.now();
        await p.press('#spawn-text','Enter');
        await p.waitForSelector('#conversation:visible');
        starts.push(Math.round(performance.now()-t));
        await p.waitForSelector('#pending .option:visible,#pending .button.primary:visible');
        loads.push(Math.round(performance.now()-t));
      }
      await open(p);
      await waitCount(p,local,5);
    });
    const first = pages[0];
    await first.bringToFront();
    await waitCount(first,peer,5);
    assert.equal(new Set(projects.flatMap(p => p.agents.map(s => s.id))).size,10);
    assert.equal(projects.flatMap(p=>p.agents).filter(s=>s.pending_questions).length,5);
    assert.equal(await first.innerText('#inbox-count'),'10');
    memory.waiting = rss();
    console.log('10 requests across two projects', {composerToChatMs:stats(starts),composerToRequestMs:stats(loads)});
    await first.locator(peer+' .open-result').first().click();
    assert.equal(switches[0].label,'Grove');
    assert.ok(projects[1].agents.some(a=>a.id===switches[0].destination.inbox));
    await open(first);
    await both(async p => {
      await waitCount(p,local,5);
      const ids = await p.locator(local).evaluateAll(cards => cards.map(c=>c.dataset.sessionId));
      assert.equal(new Set(ids).size,5);
      for (const id of ids) {
        const card = p.locator(local+'[data-session-id="'+id+'"]');
        if (await card.locator('.option').count()) await card.locator('.option').first().click();
        else await card.getByRole('button',{name:'Allow once',exact:true}).click();
        await card.waitFor({state:'detached'});
      }
      await waitCount(p,local,0);
    });
    await first.bringToFront();
    await waitCount(first,peer,0);
    await waitCount(first,rows+'[data-group="2"]',10);
    assert.equal(await first.textContent('#inbox-count'),'');
    console.log('All 10 requests resolved');
    await both(async (p,i) => {
      await p.keyboard.press('Escape');
      for (const agent of projects[i].agents.slice()) {
        const selector = '#sessions .session[data-id="'+agent.id+'"]';
        if (!await p.locator(selector).count()) await p.click('#sessions .show-older[aria-expanded=false]');
        await p.click(selector);
        await p.waitForSelector(selector+'[aria-current="true"]');
        // The sidebar selects immediately, before the session snapshot arrives.
        // A clean answer with no file changes hides its completion card.
        // Require the finished record and the actual visible mock reply.
        await p.locator('#transcript .completion[data-status="completed"], #transcript .completion[data-status="unverified"]').waitFor({state:'attached'});
        await p.locator('#transcript .assistant .body').getByText(/^(Answer received\.|Done\.)$/).waitFor();
        await p.fill('#message','progress showcase');
        await p.click('#send:enabled');
        await p.waitForSelector('#stop:visible');
      }
      await open(p);
    });
    await first.bringToFront();
    await waitCount(first,rows+'[data-group="3"]',10);
    assert.equal(projects.flatMap(p=>p.agents).filter(s=>s.working && !s.pending_interactions).length,10);
    memory.streaming = rss();
    console.log('10 actively working, no pending requests');
    for (let i=0;i<8;i++) {
      await first.keyboard.press('Escape');
      await open(first);
      assert.equal(await first.locator(rows).count(),10);
    }
    await first.keyboard.press('Escape');
    await first.click('#stop');
    await first.waitForSelector('#resume-turn');
    await open(first);
    const resume = first.locator(inbox).getByRole('button',{name:'Resume',exact:true});
    await resume.waitFor();
    const t = performance.now();
    await resume.click();
    await first.locator('.inbox-feedback').getByText(/Recovery requested/).waitFor();
    const resumeAckMs = Math.round(performance.now()-t);
    await waitCount(first,rows+'[data-group="2"]',10);
    await waitCount(first,rows,10);
    assert.deepEqual(errors,[]);
    memory.finished = rss();
    memory.peak = Math.max(peak,...Object.values(memory));
    for (const key of Object.keys(memory)) memory[key] = Math.round(memory[key]*10)/10;
    console.log({inboxMs:stats(draws),resumeAckMs,serverRssMiB:memory});
    console.log('PASS 10 completed after one interruption and resume');
  } catch (e) {
    for (const [i,p] of pages.entries()) {
      console.log(i,await p.locator(inbox+'[open] .segmented').allTextContents());
      await p.screenshot({path:path.join(runs[i],'stress-error.png')}).catch(()=>{});
    }
    throw e;
  } finally { clearInterval(timer); await browser.close(); }
}

check().catch(error => {
  console.error(error.stack.replace(/#launch=\S+/g,'[redacted]'));
  process.exitCode = 1;
});
