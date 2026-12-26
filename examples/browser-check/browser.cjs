// Serve just the demo page on the MCP server's loopback interface.
const { spawn } = require('node:child_process');
const fs = require('node:fs');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const host = '127.0.0.1';
const port = 4173;
const origin = 'http://' + host + ':' + port;
const cli = path.join(path.dirname(require.resolve('playwright-core/package.json')), 'cli.js');

const app = http.createServer((req, res) => {
  if (req.method !== 'GET' || req.headers.host !== host + ':' + port || req.url !== '/orchard.html') {
    res.writeHead(404).end();
    return;
  }
  res.setHeader('Content-Type', 'text/html');
  res.end(fs.readFileSync(path.join(__dirname, 'orchard.html')));
});

app.listen(port, host, () => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), 'orchard-mcp-'));
  const config = path.join(home, 'playwright.json');
  fs.writeFileSync(config, JSON.stringify({
    browser: { contextOptions: { acceptDownloads: false, serviceWorkers: 'block' } },
    network: { allowedOrigins: [origin] },
  }));
  const child = spawn(process.execPath, [cli, 'mcp', '--headless', '--browser', 'chrome',
    '--isolated', '--config', config, '--output-dir', path.join(__dirname, 'screenshots')], {
    stdio: 'inherit',
    env: { HOME: home, XDG_CONFIG_HOME: home, XDG_CACHE_HOME: home, PATH: process.env.PATH },
  });
  child.on('exit', code => {
    app.close();
    fs.rmSync(home, { recursive: true, force: true });
    process.exitCode = code ?? 1;
  });
});
