// cads-web 的 headless Chrome 驱动：加载 test.html（auto=1），等渲染/基准完成，
// 截图 + 收集 console 报错 + 导出 __RESULT JSON。
//
// 用法: node tools/bench.mjs <url> <outPrefix> [timeoutSec]
// 例:   node tools/bench.mjs 'http://127.0.0.1:8099/test.html?file=D&auto=1' /tmp/wasm/D 240
//
// 依赖 ws（本机 /tmp/npmtest 安装）；只用 CDP，不依赖 playwright。
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
let WebSocket;
try {
  WebSocket = require('ws');
} catch {
  WebSocket = createRequire('/tmp/npmtest/package.json')('ws');
}

const CHROME = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const [url, outPrefix = '/tmp/wasm/run', timeoutSec = '240'] = process.argv.slice(2);
if (!url) {
  console.error('用法: node tools/bench.mjs <url> <outPrefix> [timeoutSec]');
  process.exit(2);
}
fs.mkdirSync(path.dirname(outPrefix), { recursive: true });

const PORT = 9333 + (process.pid % 400);
const userDir = `/tmp/chrome-cadsweb-${process.pid}`;
const chrome = spawn(CHROME, [
  '--headless=new',
  `--remote-debugging-port=${PORT}`,
  `--user-data-dir=${userDir}`,
  '--no-first-run', '--no-default-browser-check', '--disable-extensions', '--disable-sync',
  '--enable-unsafe-webgpu', '--enable-precise-memory-info',
  '--disable-background-timer-throttling', '--disable-renderer-backgrounding',
  '--disable-backgrounding-occluded-windows',
  '--window-size=1440,940', '--hide-scrollbars', '--force-device-scale-factor=1',
  '--mute-audio',
  'about:blank',
], { stdio: ['ignore', 'pipe', 'pipe'] });

let chromeStderr = '';
chrome.stderr.on('data', (d) => { chromeStderr += d.toString(); });
chrome.on('exit', (code) => {
  if (code && code !== 0) console.error(`chrome exit code=${code}\n${chromeStderr.slice(-3000)}`);
});

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function waitForDevtools() {
  for (let i = 0; i < 150; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${PORT}/json/version`);
      if (r.ok) return await r.json();
    } catch { /* not up yet */ }
    await sleep(200);
  }
  throw new Error('devtools endpoint 未就绪\n' + chromeStderr.slice(-3000));
}

function cdpClient(wsUrl) {
  const ws = new WebSocket(wsUrl, { perMessageDeflate: false, maxPayload: 512 * 1024 * 1024 });
  let nextId = 0;
  const pending = new Map();
  const consoleLines = [];
  const exceptions = [];
  const logs = [];
  const events = [];

  ws.on('message', (raw) => {
    let m;
    try { m = JSON.parse(raw.toString()); } catch { return; }
    if (m.id !== undefined) {
      const p = pending.get(m.id);
      if (!p) return;
      pending.delete(m.id);
      if (m.error) p.reject(new Error(JSON.stringify(m.error)));
      else p.resolve(m.result);
      return;
    }
    events.push(m);
    if (m.method === 'Runtime.consoleAPICalled') {
      const text = (m.params.args || []).map((a) => a.value ?? a.description ?? a.unserializableValue ?? '').join(' ');
      consoleLines.push({ type: m.params.type, text });
      if (m.params.type === 'error') console.error('[page console.error]', text);
    } else if (m.method === 'Runtime.exceptionThrown') {
      const d = m.params.exceptionDetails;
      const text = d.exception?.description || d.text || 'exception';
      exceptions.push(text);
      console.error('[page exception]', text);
    } else if (m.method === 'Log.entryAdded') {
      const e = m.params.entry;
      logs.push(e);
      if (e.level === 'error') console.error('[page log.error]', e.text);
    }
  });

  const ready = new Promise((resolve, reject) => {
    ws.on('open', resolve);
    ws.on('error', reject);
  });

  function send(method, params = {}, sessionId) {
    return new Promise((resolve, reject) => {
      const id = ++nextId;
      pending.set(id, { resolve, reject });
      ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
    });
  }

  return { ws, ready, send, consoleLines, exceptions, logs, events };
}

async function main() {
  const version = await waitForDevtools();
  const client = cdpClient(version.webSocketDebuggerUrl);
  await client.ready;

  const { targetId } = await client.send('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await client.send('Target.attachToTarget', { targetId, flatten: true });
  const S = sessionId;

  await client.send('Page.enable', {}, S);
  await client.send('Runtime.enable', {}, S);
  await client.send('Log.enable', {}, S);
  await client.send('Emulation.setDeviceMetricsOverride',
    { width: 1440, height: 940, deviceScaleFactor: 1, mobile: false }, S);
  await client.send('Page.navigate', { url }, S);

  const evaluate = async (expression) => {
    const r = await client.send('Runtime.evaluate',
      { expression, returnByValue: true, awaitPromise: false, timeout: 30000 }, S);
    if (r.exceptionDetails) {
      const d = r.exceptionDetails;
      throw new Error(d.exception?.description || d.text || 'evaluate 异常');
    }
    return r.result?.value;
  };

  const deadline = Date.now() + Number(timeoutSec) * 1000;
  let state = '';
  let shotInitial = false;
  let result = null;
  let pageError = null;

  while (Date.now() < deadline) {
    state = await evaluate('window.__STATE');
    if (state === 'rendered' && !shotInitial) {
      await sleep(600);
      const { data } = await client.send('Page.captureScreenshot', { format: 'png', fromSurface: true }, S);
      fs.writeFileSync(`${outPrefix}-initial.png`, Buffer.from(data, 'base64'));
      shotInitial = true;
      console.log('screenshot:', `${outPrefix}-initial.png`);
      // 首帧截图完成，放行页面的 60 帧基准。
      await evaluate('window.__START_BENCH = true');
    }
    if (state === 'done' && !shotInitial) {
      await sleep(300);
      const { data } = await client.send('Page.captureScreenshot', { format: 'png', fromSurface: true }, S);
      fs.writeFileSync(`${outPrefix}-initial.png`, Buffer.from(data, 'base64'));
      shotInitial = true;
      console.log('screenshot:', `${outPrefix}-initial.png`);
    }
    if (state === 'done') {
      await sleep(300);
      const { data } = await client.send('Page.captureScreenshot', { format: 'png', fromSurface: true }, S);
      fs.writeFileSync(`${outPrefix}-final.png`, Buffer.from(data, 'base64'));
      console.log('screenshot:', `${outPrefix}-final.png`);
      result = await evaluate('JSON.stringify(window.__RESULT)');
      break;
    }
    if (state === 'error') {
      pageError = await evaluate('window.__ERROR');
      try {
        const { data } = await client.send('Page.captureScreenshot', { format: 'png', fromSurface: true }, S);
        fs.writeFileSync(`${outPrefix}-error.png`, Buffer.from(data, 'base64'));
      } catch { /* ignore */ }
      break;
    }
    await sleep(300);
  }

  const out = {
    url,
    ok: state === 'done' && !pageError,
    state,
    pageError,
    exceptions: client.exceptions,
    consoleErrors: client.consoleLines.filter((l) => l.type === 'error'),
    logs: client.logs.filter((l) => l.level === 'error' || l.level === 'warning').slice(0, 20),
    result: result ? JSON.parse(result) : null,
  };
  fs.writeFileSync(`${outPrefix}-result.json`, JSON.stringify(out, null, 2));
  console.log(JSON.stringify({
    ok: out.ok, state: out.state, pageError: out.pageError,
    exceptions: out.exceptions.length,
    consoleErrors: out.consoleErrors.map((e) => e.text).slice(0, 5),
    file: out.result?.file, backend: out.result?.backend, segs: out.result?.segs,
    cpuSubmit: out.result?.cpuSubmit, gpuComplete: out.result?.gpuComplete,
    rafInterval: out.result?.rafInterval, memory: out.result?.memory,
  }, null, 2));

  try { await client.send('Browser.close'); } catch { /* ignore */ }
  client.ws.close();
  chrome.kill('SIGKILL');
  await sleep(300);
  fs.rmSync(userDir, { recursive: true, force: true });
  process.exit(out.ok ? 0 : 1);
}

main().catch((e) => {
  console.error('bench 失败:', e);
  chrome.kill('SIGKILL');
  process.exit(1);
});
