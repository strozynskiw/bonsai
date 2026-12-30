// Optional cold-start comparison for two compiled UI directories.
// Usage: node startup.cjs <bonsai-binary> <control-ui> <candidate-ui> [pairs]
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const {join, resolve, sep} = require('node:path');
const {spawnSync} = require('node:child_process');
const {gunzipSync} = require('node:zlib');

const reply = 'Finished inspecting the scratch project.';
const profiles = [
  {name:'desktop', width:1440, height:900, cpu:1},
  {name:'phone', width:390, height:740, cpu:1},
  {name:'phone-cpu4', width:390, height:740, cpu:4},
];
const media = {html:'text/html', js:'text/javascript', css:'text/css', svg:'image/svg+xml'};

function bundle(directory) {
  const assets = new Map();
  for (const name of fs.readdirSync(directory).filter(name => name.endsWith('.gz'))) {
    const file = name.slice(0, -3);
    const type = media[file.split('.').at(-1)];
    assert(type, 'Unknown embedded asset type: ' + file);
    const gzip = fs.readFileSync(join(directory, name));
    const identity = fs.readFileSync(join(directory, file));
    assert(gunzipSync(gzip).equals(identity), 'Gzip differs from identity: ' + file);
    assets.set(file, {gzip, identity:identity.length, type});
  }
  for (const name of ['index.html', 'app.js', 'style.css']) assert(assets.has(name), 'Missing packed ' + name);
  return assets;
}

async function startRelay(upstream, pickAssets) {
  // Use the fixture server's actual page policy with both compiled bundles.
  const page = await fetch(upstream, {redirect:'error'});
  const csp = page.headers.get('content-security-policy');
  await page.body?.cancel();
  assert(csp, 'Expected a Bonsai UI Content-Security-Policy');
  let origin;
  const server = http.createServer((request, response) => {
    const url = new URL(request.url, origin);
    if (url.origin !== origin) return response.writeHead(403).end();
    const path = url.pathname;
    const chatRoute = path === '/' || path === '/new' || /^\/s\/\d+$/.test(path);
    const asset = pickAssets().get(chatRoute ? 'index.html' : path.slice(4));
    if (request.method === 'GET' && asset && (chatRoute || path.startsWith('/ui/'))) {
      if (!request.headers['accept-encoding']?.includes('gzip')) return response.writeHead(406).end();
      return response.writeHead(200, {
        'content-type':asset.type, 'content-encoding':'gzip', 'content-length':asset.gzip.length,
        'content-security-policy':csp, 'cache-control':'no-store', vary:'Accept-Encoding',
      }).end(asset.gzip);
    }
    const api = /^\/api\/experimental\/v0\//.test(path);
    const fixtureWrite = /\/(?:whats-new|sessions(?:\/\d+\/(?:resume|queue))?)$/.test(path);
    if (!api || !(request.method === 'GET' || (request.method === 'POST' && fixtureWrite))) {
      return response.writeHead(404).end();
    }
    const headers = {...request.headers, host:new URL(upstream).host};
    if (headers.origin === origin) headers.origin = upstream;
    const forwarded = http.request(upstream + path + url.search, {method:request.method, headers, agent:false}, result => {
      response.writeHead(result.statusCode, result.headers);
      result.pipe(response);
    });
    response.on('close', () => forwarded.destroy());
    forwarded.on('error', () => response.destroy());
    request.pipe(forwarded);
  });
  await new Promise((complete, fail) => server.once('error',fail).listen(0,'127.0.0.1',complete));
  origin = 'http://127.0.0.1:' + server.address().port;
  return {server, origin};
}

async function openPage(browser, origin, token, profile) {
  const context = await browser.newContext({
    viewport:{width:profile.width, height:profile.height}, reducedMotion:'reduce',
  });
  try {
    await context.route('**/*', route =>
      new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
    await context.addInitScript(({token, reply}) => {
      // The app already consumes this ephemeral token for the desktop shell.
      window.__BONSAI_SHELL_TOKEN__ = token;
      const observer = new MutationObserver(() => {
        if (document.querySelector('#message')?.disabled !== false ||
            !document.querySelector('#transcript')?.textContent.includes(reply)) return;
        observer.disconnect();
        const readyMs = performance.now();
        requestAnimationFrame(() => requestAnimationFrame(frameMs => {
          window.startupTiming = {readyMs, frameMs};
        }));
      });
      observer.observe(document, {subtree:true, childList:true, characterData:true, attributes:true, attributeFilter:['disabled']});
    }, {token, reply});
    const page = await context.newPage();
    const cdp = await context.newCDPSession(page);
    await cdp.send('Network.setCacheDisabled', {cacheDisabled:true});
    await cdp.send('Emulation.setCPUThrottlingRate', {rate:profile.cpu});
    await cdp.send('Performance.enable');
    return {context, page, cdp};
  } catch (error) {
    await context.close();
    throw error;
  }
}

async function scriptDuration(cdp) {
  const {metrics} = await cdp.send('Performance.getMetrics');
  return metrics.find(metric => metric.name === 'ScriptDuration').value * 1000;
}

async function sample(browser, origin, token, session, profile, app) {
  const {context, page, cdp} = await openPage(browser, origin, token, profile);
  const errors = [];
  page.on('pageerror', error => errors.push(error.name));
  page.on('response', response => {
    const path = new URL(response.url()).pathname;
    // The untrusted fixture is expected to reject pull request metadata.
    if (response.status() === 403 && /\/sessions\/\d+\/pull-request$/.test(path)) return;
    if (response.status() >= 400 && path !== '/favicon.ico') errors.push(response.status() + ' ' + path);
  });
  try {
    const start = await scriptDuration(cdp);
    await page.goto(origin + session, {waitUntil:'domcontentloaded'});
    await page.waitForFunction(() => window.startupTiming, undefined, {timeout:15_000});
    const result = await page.evaluate(() => {
      const script = performance.getEntriesByName(location.origin + '/ui/app.js')[0];
      return {...window.startupTiming, gzipBytes:script.encodedBodySize,
        identityBytes:script.decodedBodySize, transferBytes:script.transferSize};
    });
    assert.equal(result.gzipBytes, app.gzip.length);
    assert.equal(result.identityBytes, app.identity);
    assert(result.transferBytes >= result.gzipBytes, 'Expected a cold app.js transfer');
    assert.deepEqual(errors, [], 'Browser or fixture API failed');
    return {...result, scriptMs:await scriptDuration(cdp) - start};
  } finally {
    await context.close();
  }
}

function median(values) {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

async function main() {
  const [binary, control, candidate, pairCount = '8'] = process.argv.slice(2);
  const pairs = Number(pairCount);
  if (!binary || !control || !candidate || !Number.isInteger(pairs) || pairs < 1 || pairs > 30) {
    throw new Error('Usage: node startup.cjs <bonsai-binary> <control-ui> <candidate-ui> [pairs: 1–30]');
  }
  fs.accessSync(binary, fs.constants.X_OK);
  const assets = {control:bundle(control), candidate:bundle(candidate)};
  const {chromium} = require(process.env.BONSAI_PLAYWRIGHT_MODULE || 'playwright-core');
  const scratch = fs.mkdtempSync(join(os.tmpdir(), 'bonsai-web-startup-'));
  const verifier = join(scratch, '.agents', 'skills', 'verifier-web');
  const env = {PATH:process.env.PATH || '/usr/bin:/bin', USER:process.env.USER || 'verifier',
    LANG:process.env.LANG || 'en_US.UTF-8', HOME:join(scratch,'home'), BONSAI_HOME:join(scratch,'bonsai'),
    XDG_CONFIG_HOME:join(scratch,'config'), XDG_CACHE_HOME:join(scratch,'cache'),
    XDG_STATE_HOME:join(scratch,'state'), XDG_DATA_HOME:join(scratch,'data'),
    XDG_RUNTIME_DIR:join(scratch,'runtime'), GIT_CONFIG_NOSYSTEM:'1'};
  const driver = (...args) => spawnSync('bash', [join(verifier,'web.sh'), ...args],
    {cwd:scratch, env, timeout:45_000});
  let browser, relay, run;
  try {
    fs.mkdirSync(verifier, {recursive:true});
    fs.mkdirSync(join(scratch,'target','debug'), {recursive:true});
    for (const key of ['HOME','BONSAI_HOME','XDG_CONFIG_HOME','XDG_CACHE_HOME','XDG_STATE_HOME','XDG_DATA_HOME','XDG_RUNTIME_DIR']) {
      fs.mkdirSync(env[key], {mode:0o700});
    }
    for (const file of ['web.sh', 'mock_model.py']) fs.copyFileSync(join(__dirname,'..',file), join(verifier,file));
    fs.symlinkSync(resolve(binary), join(scratch,'target','debug','bonsai'));
    const started = driver('start','--no-build','--agents','1','--untrusted');
    assert.equal(started.status, 0, 'Could not start the isolated verifier');
    run = fs.realpathSync(join(scratch,'target','web-verification','current'));
    assert(run.startsWith(join(fs.realpathSync(scratch),'target','web-verification') + sep));
    const from = file => fs.readFileSync(join(run,file),'utf8').trim();
    const url = new URL(from('url'));
    const mock = new URL(from('mock-url'));
    for (const address of [url,mock]) {
      assert(address.protocol === 'http:' && address.hostname === '127.0.0.1', 'Expected a loopback verifier');
    }
    const tokenPath = from('web.log').split('\n').find(line => line.includes('Experimental server'))?.match(/ in (.*)$/)?.[1];
    if (!tokenPath || !resolve(tokenPath).startsWith(run + sep)) throw new Error('Expected a verifier token file');
    const token = fs.readFileSync(tokenPath,'utf8').trim();
    if (!/^[A-Za-z0-9_-]{43}$/.test(token)) throw new Error('Expected a verifier token');

    let variant = 'control';
    relay = await startRelay(url.origin, () => assets[variant]);
    const {origin} = relay;
    browser = await chromium.launch({channel:'chrome', env, args:[
      '--disable-background-networking', '--disable-sync', '--disable-component-update',
      '--use-mock-keychain', '--password-store=basic', '--no-first-run', '--no-default-browser-check',
      '--proxy-server=http://127.0.0.1:9', '--proxy-bypass-list=127.0.0.1',
      '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
    ]});
    const seed = await openPage(browser, origin, token, profiles[0]);
    let session;
    try {
      await seed.page.goto(origin + '/new');
      await seed.page.fill('#spawn-text:enabled', 'inspect files');
      await seed.page.press('#spawn-text', 'Enter');
      await seed.page.locator('#transcript').getByText(reply, {exact:true}).waitFor();
      await seed.page.locator('#stop').waitFor({state:'hidden'});
      await seed.page.waitForURL(/\/s\/\d+$/);
      session = new URL(seed.page.url()).pathname;
    } finally {
      await seed.context.close();
    }

    const rows = [];
    for (let pair = 1; pair <= pairs; pair++) {
      const order = pair % 2 ? ['control','candidate'] : ['candidate','control'];
      for (const profile of profiles) for (const name of order) {
        variant = name;
        rows.push({profile:profile.name, pair, variant,
          ...await sample(browser, origin, token, session, profile, assets[variant].get('app.js'))});
      }
    }
    const sizes = Object.fromEntries(Object.entries(assets).map(([name, files]) => [name,
      Object.fromEntries([...files].map(([file, asset]) => [file, {gzip:asset.gzip.length, identity:asset.identity}]))]));
    const summary = Object.fromEntries(profiles.map(profile => {
      const samples = rows.filter(row => row.profile === profile.name);
      const control = samples.filter(row => row.variant === 'control');
      const candidate = samples.filter(row => row.variant === 'candidate');
      return [profile.name, {
        controlFrameMs:median(control.map(row => row.frameMs)),
        candidateFrameMs:median(candidate.map(row => row.frameMs)),
        pairedFrameDeltaMs:median(candidate.map((row, i) => row.frameMs - control[i].frameMs)),
      }];
    }));
    console.log(JSON.stringify({
      chrome:browser.version(), arch:os.arch(), cpu:os.cpus()[0].model, profiles, sizes, summary, rows,
    }, null, 2));
  } finally {
    try {
      if (browser) await browser.close();
    } finally {
      const closing = relay && new Promise(resolve => relay.server.close(resolve));
      relay?.server.closeAllConnections();
      await closing;
      const stopped = driver('stop');
      if (run && stopped.status !== 0) throw new Error('Could not stop the verifier in ' + scratch);
      fs.rmSync(scratch, {recursive:true, force:true});
    }
  }
}

main().catch(error => {
  console.error(error.message);
  process.exitCode = 1;
});
