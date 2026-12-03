// 定点单击取证：给定视口坐标逐点 CDP 单击 → pick 结果 + 截图 + 高亮像素统计。
// 用法: node out/pick-click.mjs <url> <tag> <outDir> <x,y[:shift]> [x,y ...]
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
const PAGE = process.argv[2];
const TAG = process.argv[3] || 'CLICK';
const OUT = process.argv[4] || '/tmp/pick';
const POINTS = process.argv.slice(5).map((s) => {
  const [xy, mode] = s.split(':');
  const [x, y] = xy.split(',').map(Number);
  return { x, y, shift: mode === 'shift' };
});
const VIEW_W = 1440;
const VIEW_H = 940;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

fs.mkdirSync(OUT, { recursive: true });
const PORT = 9800 + (process.pid % 300);
const userDir = `/tmp/chrome-pick-${process.pid}`;
const chrome = spawn(CHROME, [
  '--headless=new', `--remote-debugging-port=${PORT}`, `--user-data-dir=${userDir}`,
  '--no-first-run', '--no-default-browser-check', '--disable-extensions', '--disable-sync',
  '--enable-unsafe-webgpu', '--enable-precise-memory-info',
  '--disable-background-timer-throttling', '--disable-renderer-backgrounding',
  '--disable-backgrounding-occluded-windows',
  `--window-size=${VIEW_W},${VIEW_H}`, '--hide-scrollbars', '--force-device-scale-factor=1',
  '--mute-audio', 'about:blank',
], { stdio: ['ignore', 'pipe', 'pipe'] });

async function waitForDevtools() {
  for (let i = 0; i < 150; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${PORT}/json/version`);
      if (r.ok) return await r.json();
    } catch { /* not up yet */ }
    await sleep(200);
  }
  throw new Error('devtools endpoint 未就绪');
}

function cdpClient(wsUrl) {
  const ws = new WebSocket(wsUrl, { perMessageDeflate: false, maxPayload: 256 * 1024 * 1024 });
  let nextId = 0;
  const pending = new Map();
  ws.on('message', (raw) => {
    let m;
    try { m = JSON.parse(raw.toString()); } catch { return; }
    if (m.id === undefined) return;
    const p = pending.get(m.id);
    if (!p) return;
    pending.delete(m.id);
    if (m.error) p.reject(new Error(JSON.stringify(m.error)));
    else p.resolve(m.result);
  });
  const ready = new Promise((res, rej) => { ws.on('open', res); ws.on('error', rej); });
  function send(method, params = {}, sessionId) {
    return new Promise((resolve, reject) => {
      const id = ++nextId;
      pending.set(id, { resolve, reject });
      ws.send(JSON.stringify(sessionId ? { id, method, params, sessionId } : { id, method, params }));
    });
  }
  return { ready, send };
}

const version = await waitForDevtools();
const client = cdpClient(version.webSocketDebuggerUrl);
await client.ready;
const { targetId } = await client.send('Target.createTarget', { url: 'about:blank' });
const { sessionId } = await client.send('Target.attachToTarget', { targetId, flatten: true });
const cdp = (m, p = {}) => client.send(m, p, sessionId);
await cdp('Page.enable');
await cdp('Runtime.enable');
await cdp('Emulation.setDeviceMetricsOverride',
  { width: VIEW_W, height: VIEW_H, deviceScaleFactor: 1, mobile: false });

async function evaluate(expression) {
  const r = await cdp('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true, timeout: 120000 });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
  return r.result?.value;
}

async function shot(name) {
  const file = path.join(OUT, `${TAG}-${name}.png`);
  const { data } = await cdp('Page.captureScreenshot', { format: 'png', fromSurface: true });
  fs.writeFileSync(file, Buffer.from(data, 'base64'));
  return file;
}

async function waitReady() {
  for (let i = 0; i < 600; i++) {
    const err = await evaluate('window.__shiliuCadError || null');
    if (err) throw new Error(String(err));
    if (await evaluate('typeof window.__shiliuCad === "object" && !!window.__shiliuCad')) return;
    await sleep(300);
  }
  throw new Error('等待 window.__shiliuCad 超时');
}

await cdp('Page.navigate', { url: PAGE });
await waitReady();
await sleep(600);
if (/AC-02-D_t8/i.test(decodeURIComponent(PAGE))) {
  await evaluate('window.__shiliuCad.setCamera(-35500, 228000, 0.36)');
  await sleep(400);
}

// 不给坐标时自动网格探测一个「鼠标下有真实线段」的点（避开空白处）
if (!POINTS.length) {
  const probe = await evaluate(`(() => {
    const api = window.__shiliuCad;
    const rect = api.canvas.getBoundingClientRect();
    for (let y = rect.top + 40; y < rect.top + rect.height - 40; y += 6) {
      for (let x = rect.left + 40; x < rect.left + rect.width - 40; x += 6) {
        const h = api.pick(x, y);
        if (h && h.distPx <= 2) return { x, y };
      }
    }
    return null;
  })()`);
  if (!probe) throw new Error('自动探测不到可点击线段');
  console.log(`[${TAG}] 自动探测命中点 (${probe.x},${probe.y})`);
  POINTS.push({ x: probe.x, y: probe.y, shift: false });
}

const out = { tag: TAG, url: PAGE, clicks: [] };
for (const p of POINTS) {
  const pick = await evaluate(`window.__shiliuCad.pick(${p.x}, ${p.y})`);
  const sel = await evaluate(`window.__shiliuCad.selection()`);
  const modifiers = p.shift ? 8 : 0;
  await cdp('Input.dispatchMouseEvent', { type: 'mousePressed', x: p.x, y: p.y, button: 'left', buttons: 1, clickCount: 1, modifiers });
  await sleep(15);
  await cdp('Input.dispatchMouseEvent', { type: 'mouseReleased', x: p.x, y: p.y, button: 'left', buttons: 0, clickCount: 1, modifiers });
  await sleep(400);
  const after = await evaluate(`window.__shiliuCad.selection()`);
  const stats = await evaluate('window.__shiliuCad.stats()');
  const backend = stats.backend;
  const name = `click-${p.x}-${p.y}${p.shift ? '-shift' : ''}`;
  const file = await shot(name);
  out.clicks.push({
    at: [p.x, p.y], shift: !!p.shift,
    pick, selectionBefore: sel, selectionAfter: after,
    backend, selected: stats.selected, pickMs: stats.pickMs, hlBuilds: stats.hlBuilds,
    screenshot: file,
  });
  console.log(`[${TAG}] [${backend}] 点击 (${p.x},${p.y})${p.shift ? ' +Shift' : ''} → ${pick ? `block ${pick.block} seg ${pick.seg} world [${pick.world}] distPx ${pick.distPx}` : '无命中'}；已选 ${stats.selected} 段`);
}

fs.writeFileSync(path.join(OUT, `${TAG}-clicks.json`), JSON.stringify(out, null, 2));
chrome.kill('SIGTERM');
await sleep(300);
