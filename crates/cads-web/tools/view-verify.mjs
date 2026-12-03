// 插件 view 契约的端到端验证驱动（headless Chrome + CDP，不依赖 DSH/Playwright）：
//   1. 打开 /shiliu-cad/view?src=user:<dwg>&theme=dark（等价插件视图页的最小接线）
//   2. 截图：初始 fit → 滚轮放大 → 拖拽把图例表移到屏幕中心 → 双击 fit → 触摸 → 亮色主题
//   3. 校验：相机数学（滚轮/拖拽/双击/双指）、静止不重绘、60 帧交互帧时间、nsgo.json 契约
//
// 用法: node tools/view-verify.mjs [url] [outDir] [timeoutSec]
// 默认: http://127.0.0.1:8099/shiliu-cad/view?src=user:AC-02-D_t8.dwg&theme=dark  /tmp/preview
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
const PAGE = process.argv[2] || 'http://127.0.0.1:8099/shiliu-cad/view?src=user:AC-02-D_t8.dwg&theme=dark';
const OUT = process.argv[3] || '/tmp/preview';
const TIMEOUT_SEC = Number(process.argv[4] || 240);
const VIEW_W = 1440;
const VIEW_H = 940;
// 历史验证过的图例表相机（同一台机器、同一张 AC-02-D_t8、1440×940）
const LEGEND = { cx: -35500, cy: 228000, scale: 0.36 };

fs.mkdirSync(OUT, { recursive: true });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const PORT = 9400 + (process.pid % 400);
const userDir = `/tmp/chrome-cadview-${process.pid}`;
const chrome = spawn(CHROME, [
  '--headless=new',
  `--remote-debugging-port=${PORT}`,
  `--user-data-dir=${userDir}`,
  '--no-first-run', '--no-default-browser-check', '--disable-extensions', '--disable-sync',
  '--enable-unsafe-webgpu', '--enable-precise-memory-info',
  '--disable-background-timer-throttling', '--disable-renderer-backgrounding',
  '--disable-backgrounding-occluded-windows',
  `--window-size=${VIEW_W},${VIEW_H}`, '--hide-scrollbars', '--force-device-scale-factor=1',
  '--mute-audio',
  'about:blank',
], { stdio: ['ignore', 'pipe', 'pipe'] });

let chromeStderr = '';
chrome.stderr.on('data', (d) => { chromeStderr += d.toString(); });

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
    if (m.method === 'Runtime.consoleAPICalled') {
      const text = (m.params.args || []).map((a) => a.value ?? a.description ?? '').join(' ');
      consoleLines.push({ type: m.params.type, text });
    } else if (m.method === 'Runtime.exceptionThrown') {
      const d = m.params.exceptionDetails;
      exceptions.push(d.exception?.description || d.text || 'exception');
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
  return { ws, ready, send, consoleLines, exceptions };
}

const checks = [];
function check(name, ok, detail) {
  checks.push({ name, ok: !!ok, detail });
  if (!ok) console.error(`  ✗ ${name}`, detail === undefined ? '' : JSON.stringify(detail));
  else console.log(`  ✓ ${name}`);
}

async function main() {
  const version = await waitForDevtools();
  const client = cdpClient(version.webSocketDebuggerUrl);
  await client.ready;
  const { targetId } = await client.send('Target.createTarget', { url: 'about:blank' });
  const { sessionId } = await client.send('Target.attachToTarget', { targetId, flatten: true });
  const S = sessionId;
  const cdp = (method, params = {}) => client.send(method, params, S);

  await cdp('Page.enable');
  await cdp('Runtime.enable');
  await cdp('Log.enable');
  await cdp('Emulation.setDeviceMetricsOverride',
    { width: VIEW_W, height: VIEW_H, deviceScaleFactor: 1, mobile: false });

  async function evaluate(expression, opts = {}) {
    const r = await cdp('Runtime.evaluate', {
      expression, returnByValue: true, awaitPromise: !!opts.awaitPromise, timeout: 60000,
    });
    if (r.exceptionDetails) {
      const d = r.exceptionDetails;
      throw new Error(d.exception?.description || d.text || 'evaluate 异常');
    }
    return r.result?.value;
  }

  async function shot(name) {
    const file = path.join(OUT, `${name}.png`);
    const { data } = await cdp('Page.captureScreenshot', { format: 'png', fromSurface: true });
    fs.writeFileSync(file, Buffer.from(data, 'base64'));
    console.log('  截图:', file);
    return file;
  }

  async function waitReady(timeoutMs = 180000) {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      const err = await evaluate('window.__shiliuCadError || null');
      if (err) throw new Error(`页面 mount 失败：${String(err).slice(0, 2000)}`);
      const ready = await evaluate('typeof window.__shiliuCad === "object" && window.__shiliuCad !== null');
      if (ready) return;
      await sleep(300);
    }
    throw new Error('等待 window.__shiliuCad 超时');
  }

  const screenshots = {};
  const timings = {};
  const tStart = Date.now();

  // ---------- A. 暗色 + 真实 DWG ----------
  console.log('\n[A] 暗色主题 + 真实 DWG（插件 view 契约）');
  await cdp('Page.navigate', { url: PAGE });
  await waitReady();
  await sleep(800);
  screenshots.initial = await shot('view-dark-initial');

  const nsgo = await evaluate(`fetch('/shiliu-cad/dist/nsgo.json', { cache: 'no-store' }).then(r => r.json())`, { awaitPromise: true });
  check('nsgo.json 契约字段', nsgo && nsgo.loader === 'mount.js' && nsgo.wasm === 'cads_web_bg.wasm'
    && typeof nsgo.version === 'string' && nsgo.release === true && !('exec' in nsgo), nsgo);

  const stats0 = await evaluate('window.__shiliuCad.stats()');
  const cam0 = await evaluate('window.__shiliuCad.getCamera()');
  timings.firstFrameMs = Date.now() - tStart;
  console.log('  stats0:', JSON.stringify({
    backend: stats0.backend, segs: stats0.segs, texts: stats0.texts, fills: stats0.fills,
    loadMs: stats0.loadMs, viewport: stats0.viewport, camera: stats0.camera,
    loaded: stats0.loaded && { kind: stats0.loaded.kind, bytes: stats0.loaded.bytes },
  }));
  check('后端已就绪', !!stats0.backend, stats0.backend);
  check('DWG 直解出几何（段>1e6）', stats0.segs > 1e6, stats0.segs);
  check('文字层有内容', stats0.texts > 0, stats0.texts);
  check('填充层有内容', stats0.fills > 0, stats0.fills);
  check('图纸来源是 __shiliuCadDWG（真实 DWG）',
    stats0.loaded?.origin === 'globalThis.__shiliuCadDWG' && stats0.loaded?.kind === 'dwg',
    stats0.loaded);
  check('首帧相机=fit 全览', cam0.scale > 0 && cam0.fitScale > 0 && Math.abs(cam0.scale - cam0.fitScale) < 1e-12, cam0);
  check('画布 = 视口 1440×940', cam0.viewport[0] === VIEW_W && cam0.viewport[1] === VIEW_H, cam0.viewport);

  const W = cam0.viewport[0];
  const H = cam0.viewport[1];
  const rectW = await evaluate('window.__shiliuCad.canvas.getBoundingClientRect().width');
  const k = W / rectW; // 设备像素 / CSS 像素
  check('DPR 换算因子=1（headless dsf=1）', Math.abs(k - 1) < 1e-6, k);

  // ---------- B. 滚轮缩放（以光标为不动点） ----------
  console.log('\n[B] 滚轮缩放');
  const targetScale = Math.min(LEGEND.scale, cam0.fitScale * 512); // 内核有缩放上限
  const totalFactor = targetScale / cam0.scale;
  const totalDeltaY = -Math.log(totalFactor) / 0.0015;
  const wheelSteps = 6;
  // 瞄准图例表在 fit 视图里的屏幕位置滚轮放大（不动点就落在这张表上，中间截图也有意义）
  const legendAtFit = [
    (LEGEND.cx - cam0.center[0]) * cam0.scale + W / 2,
    H / 2 - (LEGEND.cy - cam0.center[1]) * cam0.scale,
  ];
  // CDP 的 mouseWheel 会把坐标取整后投递给页面（实测事件 clientX/clientY 为整数），
  // 不动点断言必须用同样的整数坐标，否则误差 ≈ 小数部分 / scale。
  const anchor = {
    x: Math.round(Math.min(Math.max(legendAtFit[0], 40), W - 40)),
    y: Math.round(Math.min(Math.max(legendAtFit[1], 40), H - 40)),
  };
  const anchorClamped = Math.abs(anchor.x - legendAtFit[0]) > 1e-6 || Math.abs(anchor.y - legendAtFit[1]) > 1e-6;
  const wheelT0 = Date.now();
  for (let i = 0; i < wheelSteps; i++) {
    await cdp('Input.dispatchMouseEvent', {
      type: 'mouseWheel', x: anchor.x, y: anchor.y, deltaX: 0,
      deltaY: totalDeltaY / wheelSteps, modifiers: 0, pointerType: 'mouse',
    });
  }
  await sleep(600);
  timings.wheelMs = Date.now() - wheelT0;
  const cam1 = await evaluate('window.__shiliuCad.getCamera()');
  const zoomRatio = cam1.scale / cam0.scale;
  check(`滚轮放大到 ~${targetScale.toFixed(4)}`, Math.abs(zoomRatio / totalFactor - 1) < 0.05,
    { from: cam0.scale, to: cam1.scale, ratio: zoomRatio, expected: totalFactor });
  // 不动点：光标处的世界点缩放前后屏幕位置不变
  const anchorWorld = {
    wx: cam0.center[0] + (anchor.x - W / 2) / cam0.scale,
    wy: cam0.center[1] + (H / 2 - anchor.y) / cam0.scale,
  };
  const anchorScreen = [
    (anchorWorld.wx - cam1.center[0]) * cam1.scale + W / 2,
    H / 2 - (anchorWorld.wy - cam1.center[1]) * cam1.scale,
  ];
  check(`滚轮不动点（误差<2px${anchorClamped ? '，坐标取整/钳制' : '，锚在图例表'}）`,
    Math.abs(anchorScreen[0] - anchor.x) < 2 && Math.abs(anchorScreen[1] - anchor.y) < 2,
    { want: anchor, got: anchorScreen, legendAtFit, anchorClamped });
  screenshots.zoom = await shot('view-dark-zoom');

  // ---------- C. 拖拽平移，把图例表拖到屏幕中心 ----------
  console.log('\n[C] 拖拽平移 → 图例表居中');
  // 目标：相机中心 = 图例世界中心；拖拽方向与大小按 dv = (目标 - 当前) * scale 反推
  const panCss = {
    dx: (cam1.center[0] - LEGEND.cx) * cam1.scale / k, // 手指向右拖 → 相机中心左移
    dy: (LEGEND.cy - cam1.center[1]) * cam1.scale / k, // 手指向下拖 → 相机中心上移
  };
  const dragT0 = Date.now();
  const chunk = 380; // 单次拖拽位移上限（起点固定在屏幕中心，终点仍在视口内）
  const steps = Math.max(1, Math.ceil(Math.max(Math.abs(panCss.dx), Math.abs(panCss.dy)) / chunk));
  for (let i = 0; i < steps; i++) {
    const sx = W / 2;
    const sy = H / 2;
    const ex = sx + panCss.dx / steps;
    const ey = sy + panCss.dy / steps;
    await cdp('Input.dispatchMouseEvent', { type: 'mousePressed', x: sx, y: sy, button: 'left', buttons: 1, clickCount: 1 });
    for (let j = 1; j <= 6; j++) {
      await cdp('Input.dispatchMouseEvent', {
        type: 'mouseMoved', button: 'left', buttons: 1,
        x: sx + ((ex - sx) * j) / 6, y: sy + ((ey - sy) * j) / 6,
      });
    }
    await cdp('Input.dispatchMouseEvent', { type: 'mouseReleased', x: ex, y: ey, button: 'left', buttons: 0, clickCount: 1 });
    await sleep(120);
  }
  await sleep(500);
  timings.dragMs = Date.now() - dragT0;
  const cam2 = await evaluate('window.__shiliuCad.getCamera()');
  check('拖拽后相机中心=图例中心（误差<1 世界单位）',
    Math.abs(cam2.center[0] - LEGEND.cx) < 1 && Math.abs(cam2.center[1] - LEGEND.cy) < 1,
    { want: [LEGEND.cx, LEGEND.cy], got: cam2.center });
  check('拖拽不改变缩放', Math.abs(cam2.scale - cam1.scale) < 1e-9, { before: cam1.scale, after: cam2.scale });
  const legendScreen = [
    (LEGEND.cx - cam2.center[0]) * cam2.scale + W / 2,
    H / 2 - (LEGEND.cy - cam2.center[1]) * cam2.scale,
  ];
  check('图例世界点在屏幕中心（误差<2px）',
    Math.abs(legendScreen[0] - W / 2) < 2 && Math.abs(legendScreen[1] - H / 2) < 2, legendScreen);
  screenshots.legend = await shot('view-dark-legend');
  const statsLegend = await evaluate('window.__shiliuCad.stats()');
  check('图例视角仍有文字绘制', statsLegend.textsDrawn > 0, statsLegend.textsDrawn);
  check('图例视角有可见段（剔除生效）', statsLegend.visibleSegs > 0 && statsLegend.visibleSegs < statsLegend.segs,
    { visible: statsLegend.visibleSegs, all: statsLegend.segs });

  // ---------- D. 双击 fit ----------
  console.log('\n[D] 双击 fit');
  for (const clickCount of [1, 2]) {
    await cdp('Input.dispatchMouseEvent', { type: 'mousePressed', x: W / 2, y: H / 2, button: 'left', buttons: 1, clickCount });
    await cdp('Input.dispatchMouseEvent', { type: 'mouseReleased', x: W / 2, y: H / 2, button: 'left', buttons: 0, clickCount });
  }
  await sleep(600);
  const cam3 = await evaluate('window.__shiliuCad.getCamera()');
  check('双击回到 fit 全览',
    Math.abs(cam3.scale - cam0.scale) < cam0.scale * 1e-6
    && Math.abs(cam3.center[0] - cam0.center[0]) < 1e-6
    && Math.abs(cam3.center[1] - cam0.center[1]) < 1e-6,
    { before: cam2.center, after: cam3.center, scaleBefore: cam2.scale, scaleAfter: cam3.scale, fit: cam0 });
  screenshots.fit = await shot('view-dark-fit');

  // ---------- E. 触摸：单指拖动 + 双指捏合 ----------
  console.log('\n[E] 触摸手势');
  await cdp('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  const camT0 = await evaluate('window.__shiliuCad.getCamera()');
  // 单指拖动：向右 120、向下 60（CSS px）
  await cdp('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: W / 2, y: H / 2, id: 1 }] });
  for (let j = 1; j <= 6; j++) {
    await cdp('Input.dispatchTouchEvent', {
      type: 'touchMove',
      touchPoints: [{ x: W / 2 + (120 * j) / 6, y: H / 2 + (60 * j) / 6, id: 1 }],
    });
    await sleep(30);
  }
  await cdp('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  await sleep(400);
  const camT1 = await evaluate('window.__shiliuCad.getCamera()');
  let touchMode = 'cdp';
  let touchDragOk = Math.abs(camT1.center[0] - (camT0.center[0] - 120 / camT0.scale)) < (120 / camT0.scale) * 0.03
    && Math.abs(camT1.center[1] - (camT0.center[1] + 60 / camT0.scale)) < (60 / camT0.scale) * 0.03;
  if (!touchDragOk) {
    // 兜底：CDP 触摸到 pointer 事件的合成在 headless 下不一定生效，用合成 PointerEvent 验证处理逻辑
    touchMode = 'synthetic';
    await evaluate(`(() => {
      const c = window.__shiliuCad.canvas;
      const fire = (type, x, y, id) => c.dispatchEvent(new PointerEvent(type, {
        bubbles: true, cancelable: true, pointerId: id, pointerType: 'touch',
        clientX: x, clientY: y, isPrimary: true,
      }));
      fire('pointerdown', ${W / 2}, ${H / 2}, 7);
      for (let i = 1; i <= 6; i++) fire('pointermove', ${W / 2} + 20 * i, ${H / 2} + 10 * i, 7);
      fire('pointerup', ${W / 2} + 120, ${H / 2} + 60, 7);
    })()`);
    await sleep(300);
    const camS = await evaluate('window.__shiliuCad.getCamera()');
    touchDragOk = Math.abs(camS.center[0] - (camT0.center[0] - 120 / camT0.scale)) < (120 / camT0.scale) * 0.03;
  }
  check(`触摸单指拖动（${touchMode}）`,
    Math.abs(camT1.center[0] - (camT0.center[0] - 120 / camT0.scale)) < (120 / camT0.scale) * 0.06
    || (touchMode === 'synthetic' && touchDragOk), { before: camT0.center, after: camT1.center });

  // 双指捏合：两指距离 200 → 400，期望 scale ×2
  const pinchBefore = await evaluate('window.__shiliuCad.getCamera()');
  await cdp('Input.dispatchTouchEvent', {
    type: 'touchStart',
    touchPoints: [{ x: W / 2 - 100, y: H / 2, id: 11 }, { x: W / 2 + 100, y: H / 2, id: 12 }],
  });
  for (let j = 1; j <= 8; j++) {
    const half = 100 + (100 * j) / 8;
    await cdp('Input.dispatchTouchEvent', {
      type: 'touchMove',
      touchPoints: [{ x: W / 2 - half, y: H / 2, id: 11 }, { x: W / 2 + half, y: H / 2, id: 12 }],
    });
    await sleep(30);
  }
  await cdp('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  await sleep(400);
  const pinchAfter = await evaluate('window.__shiliuCad.getCamera()');
  const pinchRatio = pinchAfter.scale / pinchBefore.scale;
  let pinchMode = 'cdp';
  let pinchOk = Math.abs(pinchRatio - 2) < 0.25;
  if (!pinchOk) {
    pinchMode = 'synthetic';
    await evaluate(`(() => {
      const c = window.__shiliuCad.canvas;
      const fire = (type, x, y, id) => c.dispatchEvent(new PointerEvent(type, {
        bubbles: true, cancelable: true, pointerId: id, pointerType: 'touch',
        clientX: x, clientY: y, isPrimary: id === 21,
      }));
      fire('pointerdown', ${W / 2 - 100}, ${H / 2}, 21);
      fire('pointerdown', ${W / 2 + 100}, ${H / 2}, 22);
      for (let i = 1; i <= 8; i++) {
        const half = 100 + 12.5 * i;
        fire('pointermove', ${W / 2} - half, ${H / 2}, 21);
        fire('pointermove', ${W / 2} + half, ${H / 2}, 22);
      }
      fire('pointerup', ${W / 2} - 200, ${H / 2}, 21);
      fire('pointerup', ${W / 2} + 200, ${H / 2}, 22);
    })()`);
    await sleep(300);
    const ps = await evaluate('window.__shiliuCad.getCamera()');
    pinchOk = Math.abs(ps.scale / pinchBefore.scale - 2) < 0.25;
  }
  check(`触摸双指捏合 ×2（${pinchMode}）`, pinchOk, { before: pinchBefore.scale, after: pinchAfter.scale, ratio: pinchRatio });
  screenshots.touch = await shot('view-dark-touch');

  // ---------- F. 静止不烧 GPU ----------
  console.log('\n[F] 静止时零重绘');
  await sleep(800);
  const idle0 = await evaluate('window.__shiliuCad.stats().renders');
  await sleep(1200);
  const idle1 = await evaluate('window.__shiliuCad.stats().renders');
  check('静止 1.2s 无新帧', idle0 === idle1, { renders0: idle0, renders1: idle1 });

  // ---------- G. 交互 60 帧 ----------
  console.log('\n[G] 交互 60 帧帧时间（fit 全览，最坏可见量）');
  await evaluate('window.__shiliuCad.fit()');
  await sleep(400);
  const bench = await evaluate(`(async () => {
    const api = window.__shiliuCad;
    const cam = api.getCamera();
    const cx = cam.center[0], cy = cam.center[1], scale = cam.scale;
    const raf = [], cpu = [];
    await new Promise((resolve) => {
      let n = 0, last = 0;
      const step = 8 / scale; // 每帧平移 8 屏幕像素
      const tick = (t) => {
        if (last) raf.push(t - last);
        last = t;
        const t0 = performance.now();
        api.setCamera(cx + n * step, cy, scale);
        cpu.push(performance.now() - t0);
        n += 1;
        if (n < 61) requestAnimationFrame(tick); else resolve();
      };
      requestAnimationFrame(tick);
    });
    const q = (a, p) => { const s = a.slice().sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor(s.length * p))]; };
    const mean = (a) => a.reduce((x, y) => x + y, 0) / a.length;
    return {
      frames: raf.length,
      rafP50: q(raf, 0.5), rafP95: q(raf, 0.95), rafMax: Math.max(...raf), rafMean: mean(raf),
      cpuP50: q(cpu, 0.5), cpuP95: q(cpu, 0.95), cpuMax: Math.max(...cpu), cpuMean: mean(cpu),
    };
  })()`, { awaitPromise: true });
  console.log('  bench:', JSON.stringify(bench));
  check('交互 60 帧（rAF 帧率 ~60Hz）', bench.frames >= 60 && bench.rafP95 < 25, bench);
  check('每帧 CPU 提交 <8ms（p95）', bench.cpuP95 < 8, bench);
  const statsAfterBench = await evaluate('window.__shiliuCad.stats()');
  console.log('  bench 后:', JSON.stringify({
    segs: statsAfterBench.segs, visible: statsAfterBench.visibleSegs,
    renderCpuMs: statsAfterBench.renderCpuMs, textsDrawn: statsAfterBench.textsDrawn,
  }));

  // ---------- H. 亮色主题 ----------
  console.log('\n[H] 亮色主题');
  const lightUrl = PAGE.replace('theme=dark', 'theme=light');
  await cdp('Page.navigate', { url: lightUrl });
  await waitReady();
  await sleep(800);
  const light = await evaluate(`(() => ({
    theme: window.__shiliuCad.stats().theme,
    stats: window.__shiliuCad.stats(),
    hostBg: getComputedStyle(document.getElementById('host')).backgroundColor,
    canvasBg: window.__shiliuCad.canvas.style.background,
    role: document.documentElement.dataset.theme,
  }))()`);
  check('亮色主题生效', light.theme === 'light' && light.role === 'light', light.theme);
  check('亮色底 #fafaf8', /^rgb\(250, 250, 248\)$/.test(light.hostBg) && light.canvasBg === 'rgb(250, 250, 248)',
    { hostBg: light.hostBg, canvasBg: light.canvasBg });
  check('亮色下仍出图', light.stats.segs > 1e6 && light.stats.texts > 0,
    { segs: light.stats.segs, texts: light.stats.texts });
  screenshots.light = await shot('view-light-initial');

  // ---------- 汇总 ----------
  const exceptions = client.exceptions;
  check('页面无未捕获异常', exceptions.length === 0, exceptions.slice(0, 5));
  const failed = checks.filter((c) => !c.ok);
  const summary = {
    url: PAGE,
    ok: failed.length === 0,
    failed: failed.map((c) => c.name),
    checks,
    timings,
    initial: {
      camera: cam0,
      stats: {
        backend: stats0.backend, segs: stats0.segs, texts: stats0.texts, fills: stats0.fills,
        loadMs: stats0.loadMs, heapMB: Math.round((stats0.wasmHeapBytes || 0) / 1048576),
        loaded: stats0.loaded,
      },
    },
    legend: { camera: cam2, textsDrawn: statsLegend.textsDrawn, visibleSegs: statsLegend.visibleSegs },
    bench,
    screenshots,
    consoleErrors: client.consoleLines.filter((l) => l.type === 'error').map((l) => l.text).slice(0, 10),
  };
  fs.writeFileSync(path.join(OUT, 'view-result.json'), JSON.stringify(summary, null, 2));
  console.log('\n结果:', JSON.stringify({
    ok: summary.ok, failed: summary.failed, bench: summary.bench,
    screenshots: Object.values(screenshots),
  }, null, 2));

  try { await client.send('Browser.close'); } catch { /* ignore */ }
  client.ws.close();
  chrome.kill('SIGKILL');
  await sleep(300);
  fs.rmSync(userDir, { recursive: true, force: true });
  process.exit(summary.ok ? 0 : 1);
}

main().catch(async (e) => {
  console.error('view-verify 失败:', e);
  chrome.kill('SIGKILL');
  await sleep(300);
  fs.rmSync(userDir, { recursive: true, force: true });
  process.exit(1);
});
