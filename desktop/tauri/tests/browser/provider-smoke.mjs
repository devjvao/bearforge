// Run with node desktop/tauri/tests/browser/provider-smoke.mjs [path-to-Chromium] [viewport-width,viewport-height].
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { createServer } from 'node:http';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { resolve, join, extname, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { setTimeout as wait } from 'node:timers/promises';

const root = fileURLToPath(new URL('../../frontend/',import.meta.url));
const edge = process.argv[2] || (process.platform === 'win32'
  ? join(process.env['ProgramFiles(x86)'], 'Microsoft','Edge','Application','msedge.exe') : 'chromium');
const viewportSize = process.argv[3] || '495,780';
const [width, height] = viewportSize.split(',').map(Number);
if (![width,height].every(value => Number.isInteger(value) && value > 0)) throw Error('Expected a positive viewport width,height.');
// Browser chrome and minimum native window sizes differ across platforms.
// Keep the fixture's CSS viewport exact, including at the desktop app's minimum size.
const frame = `<!doctype html><html lang="en"><title>Bearforge renderer test</title><style>body{margin:0}iframe{border:0;display:block}</style><iframe title="Bearforge" src="/index.html" width="${width}" height="${height}"></iframe></html>`;
const profile = await mkdtemp(join(tmpdir(),'bearforge-provider-ui-'));
const types = {'.html':'text/html','.css':'text/css','.js':'text/javascript','.mjs':'text/javascript','.svg':'image/svg+xml'};
let finish;
const result = new Promise(resolve => {finish = resolve;});
const keyCodes = {Enter:13, Tab:9, End:35};

async function pressKey(key) {
  const code = keyCodes[key];
  if (!Number.isInteger(code)) throw Error('Unknown fixture key.');
  const [port] = (await readFile(join(profile,'DevToolsActivePort'),'utf8')).split('\n');
  const response = await fetch('http://127.0.0.1:' + port + '/json/list');
  const target = (await response.json()).find(page => page.type === 'page' && page.url === url + '/');
  if (!target) throw Error('Could not find the renderer fixture tab.');
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  await once(socket,'open');
  try {
    for (const [index,type] of ['keyDown','keyUp'].entries()) {
      const id = index + 1;
      const reply = new Promise((resolve,reject) => {
        function receive({data}) {
          const message = JSON.parse(data);
          if (message.id !== id) return;
          socket.removeEventListener('message', receive);
          if (message.error) reject(Error(message.error.message));
          else resolve();
        }
        socket.addEventListener('message', receive);
      });
      const params = {type,key,code:key,windowsVirtualKeyCode:code};
      if (key === 'Enter' && type === 'keyDown') params.text = '\r';
      socket.send(JSON.stringify({id,method:'Input.dispatchKeyEvent',params}));
      await reply;
    }
  } finally {
    socket.close();
  }
}

const server = createServer(async (req,res) => {
  const pathname = new URL(req.url,'http://localhost').pathname;
  if (pathname === '/report' && req.method === 'POST') {
    let body = '';
    for await (const part of req) body += part;
    res.end();
    finish(body);
    return;
  }
  if (pathname === '/fixture-key' && req.method === 'POST') {
    let key = '';
    for await (const part of req) key += part;
    try {
      await pressKey(key);
      res.end();
    } catch (error) {
      res.writeHead(500).end(error.message);
    }
    return;
  }
  if (pathname === '/') {
    res.setHeader('content-type','text/html');
    res.end(frame);
    return;
  }
  try {
    let data;
    const name = pathname;
    if (name === '/fixture.mjs') data = await readFile(new URL('provider-fixture.mjs',import.meta.url));
    else if (name === '/layout-checks.mjs') data = await readFile(new URL('layout-checks.mjs',import.meta.url));
    else {
      const path = resolve(root,'.' + decodeURIComponent(name));
      if (!path.startsWith(resolve(root) + sep)) {res.writeHead(403).end();return;}
      data = await readFile(path);
      if (name === '/index.html') {
        data = data.toString().replace('<head>','<head><script type="module" src="/fixture.mjs"></script>');
      }
    }
    res.setHeader('content-type',types[extname(name)] || 'application/octet-stream');
    res.end(data);
  } catch {res.writeHead(404).end();}
});
server.listen(0,'127.0.0.1');
await once(server,'listening');
const url = 'http://127.0.0.1:' + server.address().port;
const browser = spawn(edge,['--headless','--disable-gpu','--disable-background-networking','--disable-extensions','--no-first-run',
  '--remote-debugging-port=0','--window-size=' + (width + 100) + ',' + (height + 150),
  '--user-data-dir=' + profile,url],{windowsHide:true,stdio:'ignore'});
let timeout;
try {
  const response = await Promise.race([
    result,
    new Promise((_,reject) => {timeout=setTimeout(()=>reject(new Error('Rendered workflow timed out.')),30000);}),
    once(browser,'exit').then(([code])=>{throw new Error('Browser exited early with code ' + code);}),
  ]);
  if (response !== 'passed') throw new Error(response);
  console.log('Rendered desktop workflows passed at ' + viewportSize + ' CSS pixels.');
} finally {
  clearTimeout(timeout);
  const closed = browser.exitCode !== null || browser.signalCode !== null ? Promise.resolve() : once(browser,'exit').catch(()=>{});
  browser.kill();
  await Promise.race([closed,wait(1500)]);
  server.closeAllConnections();
  server.close();
  await rm(profile,{recursive:true,force:true,maxRetries:5,retryDelay:250}).catch(()=>{});
}
