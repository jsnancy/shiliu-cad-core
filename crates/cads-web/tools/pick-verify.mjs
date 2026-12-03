// 点击选择（pick + 高亮）的端到端验证驱动（headless Chrome + CDP，不依赖 DSH/Playwright）：
//   1. 打开 /shiliu-cad/view?src=user:<dwg>&theme=dark（等价插件视图页的最小接线）
//   2. 在画面上按网格探测「鼠标下有真实线段」的位置（api.pick，纯查询）
//   3. CDP 单击 → 校验选中/高亮/pick 回调/stats；Shift 累加；Esc 清空；双击仍只 fit；拖拽不误选；触摸点选
//   4. 100 次 pick 的耗时分布（wasm 侧 pickMs 与 JS 侧总耗时）、60 帧交互帧时间（有/无高亮对比）
//
// 用法: node tools/pick-verify.mjs [url] [outDir] [tag]
// 默认: http://127.0.0.1:8099/shiliu-cad/view?src=user:AC-02-D_t8.dwg&theme=dark  /tmp/pick  D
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
const OUT = process.argv[3] || '/tmp/pick';
const TAG = process.argv[4] || 'D';
const VIEW_W = 1440;
const VIEW_H = 940;
// 历史验证过的图例表相机（同一台机器、同一张 AC-02-D_t8、1440×940）
const LEGEND = { cx: -35500, cy: 228000, scale: 0.36 };
const IS_LEGEND = /AC-02-D_t8/i.test(decodeURIComponent(PAGE));

fs.mkdirSync(OUT, { recursive: true });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const PORT = 9800 + (process.pid % 300);
const userDir = `/tmp/chrome-pick-${process.pid}`;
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
      expression, returnByValue: true, awaitPromise: !!opts.awaitPromise, timeout: 120000,
    });
    if (r.exceptionDetails) {
      const d = r.exceptionDetails;
      throw new Error(d.exception?.description || d.text || 'evaluate 异常');
    }
    return r.result?.value;
  }

  async function shot(name) {
    const file = path.join(OUT, `${TAG}-${name}.png`);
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

  const getStats = () => evaluate('window.__shiliuCad.stats()');
  const getCam = () => evaluate('window.__shiliuCad.getCamera()');

  async function click(x, y, opts = {}) {
    const modifiers = opts.shift ? 8 : 0; // CDP: Alt=1 Ctrl=2 Meta=4 Shift=8
    const clickCount = opts.clickCount || 1;
    await cdp('Input.dispatchMouseEvent', {
      type: 'mousePressed', x, y, button: 'left', buttons: 1, clickCount, modifiers,
    });
    await sleep(opts.holdMs || 15);
    await cdp('Input.dispatchMouseEvent', {
      type: 'mouseReleased', x, y, button: 'left', buttons: 0, clickCount, modifiers,
    });
    await sleep(opts.settleMs || 350);
  }

  const result = { tag: TAG, url: PAGE, screenshots: {}, checks };

  // ---------- A. 打开 + 相机 ----------
  console.log(`\n[${TAG}] 打开 view 并等待就绪`);
  await cdp('Page.navigate', { url: PAGE });
  await waitReady();
  await sleep(600);
  if (IS_LEGEND) {
    await evaluate(`window.__shiliuCad.setCamera(${LEGEND.cx}, ${LEGEND.cy}, ${LEGEND.scale})`);
    await sleep(400);
  }
  const stats0 = await getStats();
  const cam0 = await getCam();
  const W = stats0.viewport.width;
  const H = stats0.viewport.height;
  console.log('  初始:', JSON.stringify({
    segs: stats0.segs, chunks: stats0.chunks, backend: stats0.backend,
    pickSrc: stats0.pickSrc, hlBytes: stats0.hlBytes, camera: cam0,
  }));
  check('渲染器已就绪', !!stats0.backend && stats0.segs > 0, stats0.backend);
  check('pick 源已保留（零拷贝：worker 分块包）', stats0.pickSrc === 'pack', stats0.pickSrc);
  check('高亮缓冲 64 段容量（3KB）', stats0.hlBytes === 3072, stats0.hlBytes);
  check('初始无选中', stats0.selected === 0, stats0.selected);
  result.initial = {
    backend: stats0.backend, segs: stats0.segs, chunks: stats0.chunks,
    pickSrc: stats0.pickSrc, hlBytes: stats0.hlBytes, camera: cam0,
    loadMs: stats0.loadMs, load: stats0.load,
  };
  result.screenshots.initial = await shot('initial');

  // ---------- B. 网格探测：找鼠标下有真实线段的位置 ----------
  console.log(`\n[${TAG}] 网格探测可点击位置`);
  const probe = await evaluate(`(() => {
    const api = window.__shiliuCad;
    const rect = api.canvas.getBoundingClientRect();
    const hits = [];
    const step = ${IS_LEGEND ? 4 : 6};
    const pad = 30;
    for (let y = rect.top + pad; y < rect.top + rect.height - pad; y += step) {
      for (let x = rect.left + pad; x < rect.left + rect.width - pad; x += step) {
        const h = api.pick(x, y);
        // 保留 wasm 回传的全部字段（含段端点 a/b），像素级校验要按段投影回屏幕取证。
        if (h && h.distPx <= 2.5) hits.push({ x, y, ...h });
      }
    }
    return { count: hits.length, hits: hits.slice(0, 800) };
  })()`, { awaitPromise: false });
  console.log(`  命中网格点: ${probe.count}`);
  check('画面上能找到可点击的真实线段', probe.count > 0, probe.count);
  if (probe.count === 0) throw new Error('探测不到可点击线段（pick 可能没生效）');
  const hits = probe.hits;
  // 第一点取「离屏幕中心最近」的命中点（截图里高亮最直观）；第二点取离它最远的
  const h1 = hits.reduce((best, h) => {
    const d = Math.hypot(h.x - W / 2, h.y - H / 2);
    return !best || d < best.d ? { h, d } : best;
  }, null).h;
  const h2 =
    hits
      .filter((h) => Math.hypot(h.x - h1.x, h.y - h1.y) > 150)
      .sort((a, b) =>
        Math.hypot(b.x - h1.x, b.y - h1.y) - Math.hypot(a.x - h1.x, a.y - h1.y))[0]
    || hits[hits.length - 1];
  result.probe = { count: probe.count, h1, h2 };

  // ---------- C. 纯查询：world 坐标与屏幕位置互逆 ----------
  const roundtrip = await evaluate(`(() => {
    const api = window.__shiliuCad;
    const hit = api.pick(${h1.x}, ${h1.y});
    const cam = api.getCamera();
    const k = api.canvas.width / api.canvas.getBoundingClientRect().width;
    const rect = api.canvas.getBoundingClientRect();
    const mx = (${h1.x} - rect.left) * k, my = (${h1.y} - rect.top) * k;
    const sx = (hit.world[0] - cam.center[0]) * cam.scale + api.canvas.width / 2;
    const sy = api.canvas.height / 2 - (hit.world[1] - cam.center[1]) * cam.scale;
    return { hit, sx, sy, mx, my, scale: cam.scale, k };
  })()`);
  console.log('  pick(纯查询):', JSON.stringify(roundtrip.hit));
  check('pick 返回段句柄 + world 坐标',
    roundtrip.hit && Number.isFinite(roundtrip.hit.block) && Array.isArray(roundtrip.hit.world),
    roundtrip.hit);
  check('world → 屏幕 与点击位置一致（误差<1.5px）',
    Math.abs(roundtrip.sx - roundtrip.mx) < 1.5 && Math.abs(roundtrip.sy - roundtrip.my) < 1.5,
    { back: [roundtrip.sx, roundtrip.sy], click: [roundtrip.mx, roundtrip.my] });

  // ---------- D. 单击选择 + 高亮 ----------
  console.log(`\n[${TAG}] 单击选择（${h1.x.toFixed(0)},${h1.y.toFixed(0)}）`);
  const builds0 = (await getStats()).hlBuilds;
  await click(h1.x, h1.y, { settleMs: 400 });
  const s1 = await getStats();
  console.log('  stats.selected =', s1.selected, 'pickMs =', s1.pickMs, 'hlBuilds =', s1.hlBuilds);
  check('单击选中 1 段', s1.selected === 1, s1.selected);
  check('选中段与 pick 结果一致',
    s1.selection.items.length === 1 && s1.selection.items[0].block === roundtrip.hit.block
      && s1.selection.items[0].seg === roundtrip.hit.seg,
    { want: roundtrip.hit, got: s1.selection.items });
  check('pickMs 已记录（0 ≤ pickMs < 5ms；稀疏块可能低于计时精度）',
    Number.isFinite(s1.pickMs) && s1.pickMs >= 0 && s1.pickMs < 5, s1.pickMs);
  check('高亮缓冲只重建了 1 次', s1.hlBuilds === builds0 + 1, { before: builds0, after: s1.hlBuilds });
  check('渲染路径记录了选中状态（visibleSegs 正常）', s1.visibleSegs > 0, s1.visibleSegs);
  result.screenshots.single = await shot('pick-single');
  result.pick = { hit: roundtrip.hit, selected: s1.selected, pickMs: s1.pickMs, hlBuilds: s1.hlBuilds };

  // ---------- E. Shift 累加 ----------
  console.log(`\n[${TAG}] Shift+点击累加（${h2.x.toFixed(0)},${h2.y.toFixed(0)}）`);
  await click(h2.x, h2.y, { shift: true, settleMs: 400 });
  const s2 = await getStats();
  check('Shift 点击累加到 2 段', s2.selected === 2, s2.selected);
  result.screenshots.multi = await shot('pick-multi');

  // ---------- F. Esc 清空 ----------
  console.log(`\n[${TAG}] Esc 清空`);
  await cdp('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
  await cdp('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 });
  await sleep(350);
  const s3 = await getStats();
  check('Esc 清空选择', s3.selected === 0, s3.selected);
  check('清空后高亮缓冲再次重建', s3.hlBuilds > s2.hlBuilds, { before: s2.hlBuilds, after: s3.hlBuilds });

  // ---------- G. 双击仍然只 fit，且不改选择 ----------
  console.log(`\n[${TAG}] 双击 fit（不改选择）`);
  const camBeforeDbl = await getCam();
  await click(h1.x, h1.y, { clickCount: 1, settleMs: 60 });
  await click(h1.x, h1.y, { clickCount: 2, settleMs: 500 });
  const s4 = await getStats();
  const camAfterDbl = await getCam();
  const fitCam = await evaluate('(() => { window.__shiliuCad.fit(); return window.__shiliuCad.getCamera(); })()');
  check('双击回到 fit 全览（与 fit() 结果一致）',
    Math.abs(camAfterDbl.scale - fitCam.scale) < fitCam.scale * 1e-6
      && Math.abs(camAfterDbl.center[0] - fitCam.center[0]) < 1e-6,
    { after: camAfterDbl, fit: fitCam, before: camBeforeDbl });
  check('双击没有留下选择（第二下回滚）', s4.selected === 0, s4.selected);
  result.screenshots.fit = await shot('pick-fit');

  // ---------- H. 拖拽不误选 ----------
  console.log(`\n[${TAG}] 拖拽不误选`);
  if (IS_LEGEND) {
    await evaluate(`window.__shiliuCad.setCamera(${LEGEND.cx}, ${LEGEND.cy}, ${LEGEND.scale})`);
    await sleep(300);
  } else {
    await evaluate('window.__shiliuCad.fit()');
    await sleep(300);
  }
  await cdp('Input.dispatchMouseEvent', { type: 'mousePressed', x: W / 2, y: H / 2, button: 'left', buttons: 1, clickCount: 1 });
  for (let j = 1; j <= 8; j++) {
    await cdp('Input.dispatchMouseEvent', { type: 'mouseMoved', x: W / 2 + 20 * j, y: H / 2 + 8 * j, button: 'left', buttons: 1 });
    await sleep(20);
  }
  await cdp('Input.dispatchMouseEvent', { type: 'mouseReleased', x: W / 2 + 160, y: H / 2 + 64, button: 'left', buttons: 0, clickCount: 1 });
  await sleep(350);
  const s5 = await getStats();
  check('拖拽结束不产生选择', s5.selected === 0, s5.selected);

  // ---------- I. 触摸单指点选 ----------
  console.log(`\n[${TAG}] 触摸单指点选`);
  // 触摸前必须把相机恢复到探测时那一帧（上面拖拽已经平移过相机）
  if (IS_LEGEND) {
    await evaluate(`window.__shiliuCad.setCamera(${LEGEND.cx}, ${LEGEND.cy}, ${LEGEND.scale})`);
  } else {
    await evaluate('window.__shiliuCad.fit()');
  }
  await sleep(300);
  await cdp('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
  await sleep(200);
  await cdp('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: h1.x, y: h1.y, id: 1 }] });
  await sleep(40);
  await cdp('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  await sleep(500);
  let s6 = await getStats();
  let touchMode = 'cdp';
  if (s6.selected !== 1) {
    touchMode = 'synthetic';
    await evaluate(`(() => {
      const c = window.__shiliuCad.canvas;
      const fire = (type, x, y, id) => c.dispatchEvent(new PointerEvent(type, {
        bubbles: true, cancelable: true, pointerId: id, pointerType: 'touch',
        clientX: x, clientY: y, isPrimary: true,
      }));
      fire('pointerdown', ${h1.x}, ${h1.y}, 7);
      fire('pointerup', ${h1.x}, ${h1.y}, 7);
    })()`);
    await sleep(400);
    s6 = await getStats();
  }
  check(`触摸单指点选选中 1 段（${touchMode}）`, s6.selected === 1, s6.selected);
  result.screenshots.touch = await shot('pick-touch');

  // 双指捏合不产生选择
  await evaluate('window.__shiliuCad.clearSelection()');
  await sleep(200);
  await cdp('Input.dispatchTouchEvent', {
    type: 'touchStart',
    touchPoints: [{ x: W / 2 - 100, y: H / 2, id: 11 }, { x: W / 2 + 100, y: H / 2, id: 12 }],
  });
  for (let j = 1; j <= 6; j++) {
    const half = 100 + (60 * j) / 6;
    await cdp('Input.dispatchTouchEvent', {
      type: 'touchMove',
      touchPoints: [{ x: W / 2 - half, y: H / 2, id: 11 }, { x: W / 2 + half, y: H / 2, id: 12 }],
    });
    await sleep(30);
  }
  await cdp('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
  await sleep(400);
  const s7 = await getStats();
  check('双指捏合不产生选择', s7.selected === 0, s7.selected);

  // ---------- J. 100 次 pick 耗时 ----------
  console.log(`\n[${TAG}] 100 次 pick 耗时`);
  // 把相机切回「探测时的那一帧」：探测点下的段必须还在，才能验证 pick 的确定性与耗时
  if (IS_LEGEND) {
    await evaluate(`window.__shiliuCad.setCamera(${LEGEND.cx}, ${LEGEND.cy}, ${LEGEND.scale})`);
  } else {
    await evaluate('window.__shiliuCad.fit()');
  }
  await sleep(400);
  const bench = await evaluate(`(() => {
    const api = window.__shiliuCad;
    const W = api.canvas.width, H = api.canvas.height;
    const rect = api.canvas.getBoundingClientRect();
    const k = W / rect.width;
    const toCss = (x, y) => [x / k + rect.left, y / k + rect.top];
    const q = (a, p) => { const s = a.slice().sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor(s.length * p))]; };
    const mean = (a) => a.reduce((x, y) => x + y, 0) / a.length;
    const pack = (rows) => ({
      n: rows.length,
      jsP50: q(rows.map((r) => r.js), 0.5), jsP95: q(rows.map((r) => r.js), 0.95), jsMax: Math.max(...rows.map((r) => r.js)),
      wasmP50: q(rows.map((r) => r.ms), 0.5), wasmP95: q(rows.map((r) => r.ms), 0.95), wasmMax: Math.max(...rows.map((r) => r.ms)),
      scannedP50: q(rows.map((r) => r.scanned), 0.5), scannedMax: Math.max(...rows.map((r) => r.scanned)),
    });
    const once = (cx, cy) => {
      const t0 = performance.now();
      const hit = api.pick(cx, cy);
      const js = performance.now() - t0;
      if (!hit) return null;
      const st = api.stats();
      return { x: cx, y: cy, js, ms: st.pickMs, scanned: st.pickScanned, hit };
    };
    // 阶段 0：探测点重放，验证同一相机下 pick 的确定性
    const probePts = ${JSON.stringify(hits.slice(0, 400).map((h) => [h.x, h.y]))};
    let replayMisses = 0, replay = 0;
    const replayRows = [];
    for (let i = 0; i < probePts.length; i += 4) {
      const r = once(probePts[i][0], probePts[i][1]);
      replay += 1;
      if (!r) { replayMisses += 1; continue; }
      replayRows.push(r);
    }
    // 阶段 1：沿屏幕中线横扫，覆盖整张图的疏密分布（找最密的可点区域）
    const scanRows = [];
    for (let x = 40; x < W - 40; x += 4) {
      const r = once(...toCss(x, H / 2));
      if (r) scanRows.push(r);
    }
    for (let y = 40; y < H - 40; y += 4) {
      const r = once(...toCss(W / 2, y));
      if (r) scanRows.push(r);
    }
    // 阶段 2：在最密的 20 个点上重复点击，量最坏情况
    const dense = scanRows.slice().sort((a, b) => b.scanned - a.scanned).slice(0, 20);
    const hot = [];
    for (let i = 0; i < 100 && dense.length > 0; i++) {
      const t = dense[i % dense.length];
      const r = once(t.x, t.y);
      if (!r) continue;
      hot.push(r);
    }
    const st = api.stats();
    return {
      replay: { n: replay, misses: replayMisses, ...pack(replayRows) },
      scan: pack(scanRows),
      dense: pack(hot),
      pickCalls: st.pickCalls, pickBlocks: st.pickBlocks, pickSrc: st.pickSrc,
    };
  })()`);
  console.log('  pick bench:', JSON.stringify(bench));
  result.pickBench = bench;
  const pickBudget = TAG === 'D' || TAG === 'ES' ? 5 : 2;
  check('pick 重放探测点全部命中（确定性）',
    bench.replay.misses === 0 && bench.replay.n === bench.replay.n,
    { misses: bench.replay.misses, n: bench.replay.n });
  check(`pick 中线扫描 wasm p95 < ${pickBudget}ms（${bench.scan.n} 次点击）`,
    bench.scan.wasmP95 < pickBudget, bench.scan.wasmP95);
  check(`pick 最密块 wasm p95 < ${pickBudget}ms（扫过 ${bench.scan.scannedMax} 段）`,
    bench.dense.n > 0 && bench.dense.wasmP95 < pickBudget,
    { p95: bench.dense.wasmP95, n: bench.dense.n });
  check(`pick JS p95 < ${pickBudget * 2}ms（含 unproject/JSON 序列化）`,
    Math.max(bench.scan.jsP95, bench.dense.jsP95) < pickBudget * 2, bench.scan.jsP95);

  // ---------- K. 60 帧交互帧时间（有无高亮对比） ----------
  console.log(`\n[${TAG}] 60 帧交互帧时间`);

  /** 在指定缩放档位摆相机（legend 固定相机；其余按 fit 中心 × zoom）。 */
  async function setFrameCamera(zoom) {
    await evaluate(`(() => {
      const api = window.__shiliuCad;
      api.clearSelection();
      ${IS_LEGEND
        ? `api.setCamera(${LEGEND.cx}, ${LEGEND.cy}, ${LEGEND.scale});`
        : `api.fit(); const c = api.getCamera(); api.setCamera(c.center[0], c.center[1], c.scale * ${zoom});`}
      return true;
    })()`);
    await sleep(350);
  }
  /** 在当前相机下扫全屏找若干不同段的命中点（屏幕 CSS 坐标）。 */
  async function probeFramePoints(limit = 5) {
    return evaluate(`(() => {
      const api = window.__shiliuCad;
      const W = api.canvas.width, H = api.canvas.height;
      const rect = api.canvas.getBoundingClientRect();
      const k = W / rect.width;
      const out = [], seen = new Set();
      for (let y = H * 0.1; y < H * 0.9 && out.length < ${limit}; y += 6) {
        for (let x = W * 0.1; x < W * 0.9 && out.length < ${limit}; x += 6) {
          const cx = x / k + rect.left, cy = y / k + rect.top;
          const h = api.pick(cx, cy);
          if (!h || h.distPx > 2.5) continue;
          const key = h.block + ':' + h.seg;
          if (seen.has(key)) continue;
          seen.add(key);
          out.push([cx, cy]);
        }
      }
      return out;
    })()`);
  }
  // 60 帧 bench 的相机：非 legend 图先挑一个「屏幕上真有线段」的缩放档（小图 12× 可能全空白）
  let frameZoom = null;
  if (IS_LEGEND) {
    await setFrameCamera(0);
    frameZoom = 0;
  } else {
    for (const z of [12, 6, 3, 1.5, 1]) {
      await setFrameCamera(z);
      const found = await probeFramePoints(1);
      if (found.length) { frameZoom = z; break; }
    }
    if (frameZoom === null) frameZoom = 1;
  }
  console.log(`  帧时间 bench 相机档位: ${frameZoom === 0 ? 'legend' : `fit×${frameZoom}`}`);

  /** 同一相机下：清空选择 → （可选）用 selectAt 选中几段 → 60 帧平移 bench。 */
  async function frameBench(withSelection) {
    await setFrameCamera(frameZoom);
    let picked = 0;
    let changed = 0;
    let selected = 0;
    if (withSelection) {
      const pts = await probeFramePoints(5);
      for (let i = 0; i < pts.length; i++) {
        const res = await evaluate(
          `(() => window.__shiliuCad.selectAt(${pts[i][0]}, ${pts[i][1]}, ${i > 0}))()`,
        );
        picked += 1;
        if (res && res.changed) changed += 1;
      }
      await sleep(250);
      selected = (await getStats()).selected;
    }
    const statsAtStart = await getStats();
    const out = await evaluate(`(async () => {
      const api = window.__shiliuCad;
      const cam = api.getCamera();
      const cx = cam.center[0], cy = cam.center[1], scale = cam.scale;
      const raf = [], cpu = [];
      await new Promise((resolve) => {
        let n = 0, last = 0;
        const step = 8 / scale;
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
      const st = api.stats();
      return {
        selected: st.selected, hlBuilds: st.hlBuilds, renderCpuMs: st.renderCpuMs, visibleSegs: st.visibleSegs,
        rafP50: q(raf, 0.5), rafP95: q(raf, 0.95), rafMax: Math.max(...raf),
        cpuP50: q(cpu, 0.5), cpuP95: q(cpu, 0.95), cpuMax: Math.max(...cpu), cpuMean: mean(cpu),
      };
    })()`, { awaitPromise: true });
    out.clicked = picked;
    out.changed = changed;
    out.selectedBeforeBench = selected;
    out.hlBuildsAtStart = statsAtStart.hlBuilds;
    return out;
  }
  const benchOff = await frameBench(false);
  const benchOn = await frameBench(true);
  console.log('  无选中:', JSON.stringify(benchOff));
  console.log('  有高亮:', JSON.stringify(benchOn));
  result.frameBench = { off: benchOff, on: benchOn };
  check('高亮下选中段数=实际改动的段数（≥1）',
    benchOn.selected >= 1 && benchOn.selected === benchOn.changed,
    { selected: benchOn.selected, changed: benchOn.changed, picked: benchOn.clicked });
  check('60 帧交互（rAF p95 < 25ms）', benchOn.rafP95 < 25, benchOn.rafP95);
  check('每帧 CPU 提交 p95 < 8ms', benchOn.cpuP95 < 8, benchOn.cpuP95);
  check('高亮不拖慢帧时间（p95 差值 <1ms）',
    Math.abs(benchOn.cpuP95 - benchOff.cpuP95) < 1,
    { off: benchOff.cpuP95, on: benchOn.cpuP95 });
  check('60 帧平移期间高亮缓冲只在选择变化时重建',
    benchOn.hlBuilds === benchOn.hlBuildsAtStart
      && benchOn.hlBuilds - benchOff.hlBuilds === benchOn.changed,
    { offStart: benchOff.hlBuildsAtStart, off: benchOff.hlBuilds,
      onStart: benchOn.hlBuildsAtStart, on: benchOn.hlBuilds, changed: benchOn.changed });

  // 相机变化不重建高亮缓冲
  const buildsBeforePan = (await getStats()).hlBuilds;
  await evaluate('(() => { const c = window.__shiliuCad.getCamera(); window.__shiliuCad.setCamera(c.center[0] + 500, c.center[1], c.scale * 1.2); return true; })()');
  await sleep(300);
  const buildsAfterPan = (await getStats()).hlBuilds;
  check('平移/缩放不重建高亮缓冲（线宽按屏幕像素）',
    buildsAfterPan === buildsBeforePan, { before: buildsBeforePan, after: buildsAfterPan });

  // ---------- 汇总 ----------
  const exceptions = client.exceptions;
  check('页面无未捕获异常', exceptions.length === 0, exceptions.slice(0, 5));
  const failed = checks.filter((c) => !c.ok);
  result.ok = failed.length === 0;
  result.failed = failed.map((c) => c.name);
  result.finalStats = await getStats();
  result.consoleErrors = client.consoleLines.filter((l) => l.type === 'error').map((l) => l.text).slice(0, 10);
  fs.writeFileSync(path.join(OUT, `${TAG}-pick-result.json`), JSON.stringify(result, null, 2));
  console.log('\n结果:', JSON.stringify({
    ok: result.ok, failed: result.failed,
    pickMs: bench.wasmPickMs, pickJsP95: bench.jsP95,
    frameOffP95: benchOff.cpuP95, frameOnP95: benchOn.cpuP95,
    screenshots: result.screenshots,
  }, null, 2));

  try { await client.send('Browser.close'); } catch { /* ignore */ }
  client.ws.close();
  chrome.kill('SIGKILL');
  await sleep(300);
  fs.rmSync(userDir, { recursive: true, force: true });
  process.exit(result.ok ? 0 : 1);
}

main().catch(async (e) => {
  console.error('pick-verify 失败:', e);
  chrome.kill('SIGKILL');
  await sleep(300);
  fs.rmSync(userDir, { recursive: true, force: true });
  process.exit(1);
});
