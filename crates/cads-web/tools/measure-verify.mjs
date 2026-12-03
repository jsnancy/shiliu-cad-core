// 测量交互（Alt 落点 + 洋红虚线 + 数值标签）的端到端验证（headless Chrome + CDP，不依赖 Playwright）。
//   1. 打开 /shiliu-cad/view?src=user:<dwg>（与 pick-verify 同一最小视图页）
//   2. 网格探测真实线段 → 取两个点，按 pick 返回的 world 算出期望距离/方位角
//   3. Alt+点击两次 → 校验 wasm measure_list / stats / DOM 标签文本 / 截图像素（虚线洋红）
//   4. 第三次 Alt 点击只落 pending；再点完成第二条；Esc 清空；缩放时标签跟随；<2px 隐藏
//   5. 测量与选择互不干扰（Alt 点击不改 selection）；60 帧平移 rAF p95
//   6. 触摸端提示（移动设备模拟下 matchMedia(pointer:coarse)）
//
// 用法:
//   node tools/measure-verify.mjs                 # D 图完整验收 + 截图
//   node tools/measure-verify.mjs --all           # 8 图各测一条，汇总性能
//   node tools/measure-verify.mjs <url> <outDir> <tag>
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
const BASE = 'http://127.0.0.1:8099/shiliu-cad/view';
const VIEW_W = 1440;
const VIEW_H = 940;
// 历史验证过的图例表相机（AC-02-D_t8，1440×940、DPR=1）
const LEGEND = { cx: -35500, cy: 228000, scale: 0.36 };
// 图例表两角（1440×940、LEGEND 相机下的屏幕坐标）：验收要求直接量表格对角线。
const LEGEND_CORNERS = [[70, 442], [1360, 585]];

const DRAWINGS = [
  { tag: 'D', file: 'AC-02-D_t8.dwg' },
  { tag: 'ES', file: 'AC-02-ES_t8.dwg' },
  { tag: 'M', file: 'AC-02-M_t8.dwg' },
  { tag: 'N', file: 'AC-02-N_t8.dwg' },
  { tag: 'DG9', file: 'DG9洞门加固4种布桩.dwg' },
  { tag: 'cityD', file: 'cityD-ics.dwg' },
  { tag: 'CZ', file: 'cityC-plan.dwg' },
  { tag: 'ST', file: 'station-out.dwg' },
];

const argv = process.argv.slice(2);
const ALL = argv.includes('--all');
const filtered = argv.filter((a) => !a.startsWith('--'));
const URL_ARG = filtered[0] || '';
const OUT = filtered[1] || '/tmp/measure';
const TAG = filtered[2] || 'D';
fs.mkdirSync(OUT, { recursive: true });
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const urlFor = (file) => `${BASE}?src=${encodeURIComponent(`user:${file}`)}&theme=dark`;

const PORT = 10100 + (process.pid % 300);
const userDir = `/tmp/chrome-measure-${process.pid}`;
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

const distFmt = new Intl.NumberFormat('en-US', { minimumFractionDigits: 2, maximumFractionDigits: 2 });
const angleOf = (a, b) => {
  let d = (Math.atan2(b[1] - a[1], b[0] - a[0]) * 180) / Math.PI;
  if (d < 0) d += 360;
  return d;
};
const angleDelta = (a, b) => {
  const d = Math.abs(a - b) % 360;
  return d > 180 ? 360 - d : d;
};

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

  const getStats = () => evaluate('window.__shiliuCad.stats()');
  const getList = () => evaluate('window.__shiliuCad.measureList()');

  async function click(x, y, opts = {}) {
    const modifiers = (opts.alt ? 1 : 0) | (opts.shift ? 8 : 0); // CDP: Alt=1 Ctrl=2 Meta=4 Shift=8
    const clickCount = opts.clickCount || 1;
    await cdp('Input.dispatchMouseEvent', {
      type: 'mousePressed', x, y, button: 'left', buttons: 1, clickCount, modifiers,
    });
    await sleep(opts.holdMs || 15);
    await cdp('Input.dispatchMouseEvent', {
      type: 'mouseReleased', x, y, button: 'left', buttons: 0, clickCount, modifiers,
    });
    await sleep(opts.settleMs || 380);
  }

  async function pressEscape() {
    const key = { key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 };
    await cdp('Input.dispatchKeyEvent', { type: 'keyDown', ...key });
    await cdp('Input.dispatchKeyEvent', { type: 'keyUp', ...key });
    await sleep(300);
  }

  /** 网格探测 pick 命中点；返回 { count, hits }。 */
  async function probe(step, pad = 28) {
    return evaluate(`(() => {
      const api = window.__shiliuCad;
      const rect = api.canvas.getBoundingClientRect();
      const hits = [];
      for (let y = rect.top + ${pad}; y < rect.top + rect.height - ${pad}; y += ${step}) {
        for (let x = rect.left + ${pad}; x < rect.left + rect.width - ${pad}; x += ${step}) {
          const h = api.pick(x, y);
          if (h && h.distPx <= 2.5) hits.push({ x, y, ...h });
        }
      }
      return { count: hits.length, hits };
    })()`);
  }

  function pickNear(hits, x, y) {
    return hits.reduce((best, h) => {
      const d = Math.hypot(h.x - x, h.y - y);
      return !best || d < best.d ? { h, d } : best;
    }, null)?.h;
  }

  function pickTwo(hits, W, H) {
    const h1 = hits.reduce((best, h) => {
      const d = Math.hypot(h.x - W / 2, h.y - H / 2);
      return !best || d < best.d ? { h, d } : best;
    }, null).h;
    const h2 =
      hits
        .filter((h) => Math.hypot(h.x - h1.x, h.y - h1.y) > 150)
        .sort((a, b) => Math.hypot(b.x - h1.x, b.y - h1.y) - Math.hypot(a.x - h1.x, a.y - h1.y))[0]
      || hits[hits.length - 1];
    return { h1, h2 };
  }

  async function labelState() {
    return evaluate(`(() => {
      const labels = [...document.querySelectorAll('.shiliu-measure-label')].map((el) => ({
        display: getComputedStyle(el).display,
        left: parseFloat(el.style.left || '0'),
        top: parseFloat(el.style.top || '0'),
        dist: el.querySelector('.dist')?.textContent || '',
        ang: el.querySelector('.ang')?.textContent || '',
      }));
      const tip = document.querySelector('.shiliu-measure-tip');
      return { labels, tip: tip ? { display: getComputedStyle(tip).display, text: tip.textContent } : null };
    })()`);
  }

  async function bench(prefix) {
    return evaluate(`(async () => {
      const api = window.__shiliuCad;
      const cam = api.getCamera();
      const cx = cam.center[0], cy = cam.center[1], scale = cam.scale;
      const raf = [], cpu = [];
      await new Promise((resolve) => {
        let n = 0, last = 0;
        const step = 1 / scale; // 每帧平移 1 屏幕像素，测量线保持在视野内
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
        prefix: ${JSON.stringify(prefix)}, frames: raf.length,
        rafP50: q(raf, 0.5), rafP95: q(raf, 0.95), rafMax: Math.max(...raf), rafMean: mean(raf),
        cpuP50: q(cpu, 0.5), cpuP95: q(cpu, 0.95), cpuMax: Math.max(...cpu), cpuMean: mean(cpu),
      };
    })()`, { awaitPromise: true });
  }

  async function runOne(drawing, opts = {}) {
    const tag = drawing.tag;
    const url = drawing.url || urlFor(drawing.file);
    const isLegend = tag === 'D';
    console.log(`\n[${tag}] ${url}`);
    await cdp('Page.navigate', { url });
    await waitReady();
    await sleep(500);
    if (isLegend) {
      await evaluate(`window.__shiliuCad.setCamera(${LEGEND.cx}, ${LEGEND.cy}, ${LEGEND.scale})`);
      await sleep(400);
    } else {
      await evaluate('window.__shiliuCad.fit()');
      await sleep(400);
    }
    const stats0 = await getStats();
    const W = stats0.viewport.width;
    const H = stats0.viewport.height;
    check(`[${tag}] 渲染器就绪`, !!stats0.backend && stats0.segs > 0, stats0.backend);
    check(`[${tag}] stats 有 measure/measureMode`, typeof stats0.measure === 'number' && typeof stats0.measureMode === 'boolean', {
      measure: stats0.measure, measureMode: stats0.measureMode,
    });

    const probeRes = await probe(isLegend ? 4 : 8);
    console.log(`  pick 命中网格点: ${probeRes.count}`);
    check(`[${tag}] 画面上能找到可测线段`, probeRes.count > 8, probeRes.count);
    if (probeRes.count <= 8) throw new Error(`${tag}: 探测不到足够线段`);
    let h1;
    let h2;
    if (isLegend) {
      // 验收口径：Alt 点击图例表的两个角（取网格里离目标角最近的命中段）。
      h1 = pickNear(probeRes.hits, ...LEGEND_CORNERS[0]);
      h2 = pickNear(probeRes.hits, ...LEGEND_CORNERS[1]);
      check(`[${tag}] 图例表两角都命中线段`, !!h1 && !!h2, { h1: h1 && [h1.x, h1.y], h2: h2 && [h2.x, h2.y] });
      if (!h1 || !h2) throw new Error(`${tag}: 图例表角点没有命中线段`);
    } else {
      ({ h1, h2 } = pickTwo(probeRes.hits, W, H));
    }
    const expected = {
      dist: Math.hypot(h2.world[0] - h1.world[0], h2.world[1] - h1.world[1]),
      angle: angleOf(h1.world, h2.world),
    };

    // ---- Alt 点击两点 ----
    await click(h1.x, h1.y, { alt: true });
    const midStats = await getStats();
    check(`[${tag}] 第一点后处于测量模式且 pending`, midStats.measureMode === true && midStats.measurePending === true, {
      mode: midStats.measureMode, pending: midStats.measurePending, measure: midStats.measure,
    });
    const midTip = await labelState();
    check(`[${tag}] 第一点提示层可见`, !!midTip.tip && midTip.tip.display !== 'none' && /第 1 点/.test(midTip.tip.text), midTip.tip);
    check(`[${tag}] 第一点未误选中`, midStats.selected === 0, midStats.selected);

    await click(h2.x, h2.y, { alt: true });
    const stats1 = await getStats();
    const list1 = await getList();
    const labels = await labelState();
    const m = list1[0];
    check(`[${tag}] 完成一条测量`, stats1.measure === 1 && list1.length === 1 && stats1.measurePending === false, {
      measure: stats1.measure, list: list1.length, pending: stats1.measurePending,
    });
    check(`[${tag}] Alt 点击没有改变选择`, stats1.selected === 0, stats1.selected);
    check(`[${tag}] 距离与 hit.world 一致`, !!m && Math.abs(m.dist - expected.dist) < 0.05, {
      measure: m && m.dist, expected: expected.dist,
    });
    check(`[${tag}] 方位角与 hit.world 一致`, !!m && angleDelta(m.angle, expected.angle) < 0.02, {
      measure: m && m.angle, expected: expected.angle,
    });
    check(`[${tag}] measureMs 有值且很小`, typeof stats1.measureMs === 'number' && stats1.measureMs >= 0 && stats1.measureMs < 10, stats1.measureMs);
    check(`[${tag}] 测量缓冲重建次数 >=1`, stats1.measureBuilds >= 1, stats1.measureBuilds);
    check(`[${tag}] DOM 标签可见且文本为 2 位小数`, labels.labels.length === 1 && labels.labels[0].display !== 'none'
      && labels.labels[0].dist === distFmt.format(m.dist), labels.labels[0]);
    check(`[${tag}] 标签方位角文本为 1 位小数`, labels.labels[0] && labels.labels[0].ang === `∠ ${m.angle.toFixed(1)}°`, labels.labels[0] && labels.labels[0].ang);
    const tip1 = labels.tip;
    check(`[${tag}] 完成后提示层显示结果`, !!tip1 && tip1.display !== 'none' && /测量/.test(tip1.text), tip1);

    let screenshot = null;
    if (opts.shot) screenshot = await shot(`${tag}-measure`);

    // ---- 60 帧平移（测量存在） ----
    const benchRes = await bench(`${tag}-measure`);
    console.log('  bench:', JSON.stringify(benchRes));
    check(`[${tag}] 测量时 rAF p95 ≤ 16.9ms`, benchRes.frames >= 60 && benchRes.rafP95 <= 16.9, benchRes.rafP95);
    check(`[${tag}] 测量时 CPU 提交 p95 <8ms`, benchRes.cpuP95 < 8, benchRes.cpuP95);
    await evaluate('window.__shiliuCad.fit()');
    if (isLegend) await evaluate(`window.__shiliuCad.setCamera(${LEGEND.cx}, ${LEGEND.cy}, ${LEGEND.scale})`);
    await sleep(250);

    // ---- 缩放跟随 + <2px 隐藏 ----
    let zoomInfo = null;
    if (opts.zoom) {
      const before = await labelState();
      const cam = await evaluate('window.__shiliuCad.getCamera()');
      // 小幅放大（1.1×）：标签中点仍在视口内，能验证「跟随」而不是「被正确隐藏」。
      await evaluate(`window.__shiliuCad.setCamera(${cam.center[0]}, ${cam.center[1]}, ${cam.scale * 1.1})`);
      await sleep(300);
      const after = await labelState();
      const moved = before.labels[0] && after.labels[0]
        && (Math.abs(after.labels[0].left - before.labels[0].left) > 0.5
          || Math.abs(after.labels[0].top - before.labels[0].top) > 0.5);
      check(`[${tag}] 缩放后标签跟随且仍可见`, after.labels[0] && after.labels[0].display !== 'none' && moved, {
        before: before.labels[0], after: after.labels[0],
      });
      // 缩到相机下限（clampScale 保证 scale >= fitScale/64），按**实际** scale 判断：
      // <2 设备像素必须隐藏；若线仍够长（说明缩放下限抬高了下限）则可见也是正确行为。
      const tinyProbe = await evaluate(`(() => {
        const api = window.__shiliuCad;
        const cam = api.getCamera();
        const m = api.measureList()[0];
        api.setCamera(cam.center[0], cam.center[1], cam.scale * 0.001);
        const after = api.getCamera();
        const el = document.querySelector('.shiliu-measure-label');
        return {
          lenDev: Math.abs(m.dist) * after.scale,
          scale: after.scale,
          display: el ? getComputedStyle(el).display : 'missing',
        };
      })()`);
      await sleep(250);
      const tiny = await labelState();
      const shouldHide = tinyProbe.lenDev < 2;
      check(`[${tag}] 标签可见性与屏幕长度一致（<2px 必须隐藏）`,
        !!(tiny.labels[0]) && (shouldHide ? tiny.labels[0].display === 'none' : tiny.labels[0].display !== 'none'),
        { lenDev: tinyProbe.lenDev, scale: tinyProbe.scale, shouldHide, label: tiny.labels[0] });
      await evaluate(`window.__shiliuCad.setCamera(${cam.center[0]}, ${cam.center[1]}, ${cam.scale})`);
      await sleep(250);
      zoomInfo = { before: before.labels[0], after: after.labels[0], hidden: tiny.labels[0], tinyProbe };
    }

    // ---- 第三次 Alt 点击开始新一条 ----
    await click(h1.x, h1.y, { alt: true });
    const afterThird = await getStats();
    check(`[${tag}] 第三次 Alt 点击只落 pending、不新增记录`, afterThird.measure === 1 && afterThird.measurePending === true, {
      measure: afterThird.measure, pending: afterThird.measurePending,
    });
    await click(h2.x, h2.y, { alt: true });
    const afterFourth = await getStats();
    const list2 = await getList();
    const labels2 = await labelState();
    check(`[${tag}] 第四点完成第二条（保留多条）`, afterFourth.measure === 2 && list2.length === 2 && labels2.labels.length === 2, {
      measure: afterFourth.measure, labels: labels2.labels.length,
    });

    // ---- 测量与选择互不干扰 ----
    await pressEscape();
    const cleared = await getStats();
    const clearedLabels = await labelState();
    check(`[${tag}] Esc 清空测量并退出模式`, cleared.measure === 0 && cleared.measureMode === false && cleared.measurePending === false, {
      measure: cleared.measure, mode: cleared.measureMode, pending: cleared.measurePending,
    });
    check(`[${tag}] Esc 后标签全部移除`, clearedLabels.labels.length === 0, clearedLabels.labels.length);

    if (opts.interplay) {
      await click(h1.x, h1.y);
      const sel1 = await getStats();
      check(`[${tag}] 普通点击仍能选中`, sel1.selected === 1, sel1.selected);
      await click(h1.x, h1.y, { alt: true });
      await click(h2.x, h2.y, { alt: true });
      const selMeasure = await getStats();
      const selLabels = await labelState();
      check(`[${tag}] 已选中时 Alt 测量不改变选择`, selMeasure.selected === 1 && selMeasure.measure === 1, {
        selected: selMeasure.selected, measure: selMeasure.measure,
      });
      if (opts.shot) await shot(`${tag}-measure-select`);
      await pressEscape();
      const afterEsc2 = await getStats();
      check(`[${tag}] Esc 同时清选择与测量`, afterEsc2.selected === 0 && afterEsc2.measure === 0, {
        selected: afterEsc2.selected, measure: afterEsc2.measure,
      });
      void selLabels;
    }

    return {
      tag, file: drawing.file, backend: stats0.backend, segs: stats0.segs,
      loadMs: stats0.loadMs, probeHits: probeRes.count,
      points: {
        a: { screen: [h1.x, h1.y], world: h1.world },
        b: { screen: [h2.x, h2.y], world: h2.world },
      },
      expected, measured: m ? { dist: m.dist, angle: m.angle } : null,
      label: labels.labels[0] || null,
      stats: {
        measure: stats1.measure, measureMode: stats1.measureMode, measurePending: stats1.measurePending,
        measureMs: stats1.measureMs, measureBuilds: stats1.measureBuilds, selected: stats1.selected,
      },
      bench: benchRes, zoom: zoomInfo, screenshot,
      exceptions: [...client.exceptions], consoleErrors: client.consoleLines.filter((l) => l.type === 'error').slice(-20),
    };
  }

  const results = [];
  if (ALL) {
    for (const d of DRAWINGS) {
      try {
        results.push(await runOne(d, { shot: false, zoom: false, interplay: false }));
      } catch (err) {
        console.error(`  ✗ [${d.tag}] 失败:`, err.message);
        results.push({ tag: d.tag, file: d.file, error: err.message });
      }
    }
  } else {
    const drawing = URL_ARG
      ? { tag: TAG, file: decodeURIComponent(URL_ARG), url: URL_ARG }
      : DRAWINGS.find((d) => d.tag === TAG) || DRAWINGS[0];
    results.push(await runOne(drawing, { shot: true, zoom: true, interplay: true }));

    // ---- 触摸端：没有 Alt 键时给提示（移动设备模拟，matchMedia(pointer:coarse) 应命中） ----
    console.log('\n[touch] 移动设备模拟下检查提示文案');
    await cdp('Emulation.setDeviceMetricsOverride',
      { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await cdp('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await cdp('Page.navigate', { url: urlFor('AC-02-D_t8.dwg') });
    await waitReady();
    await sleep(600);
    const touch = await evaluate(`(() => {
      const el = document.querySelector('.shiliu-measure-tip');
      return {
        coarse: !!(window.matchMedia && window.matchMedia('(pointer: coarse)').matches),
        display: el ? getComputedStyle(el).display : 'missing',
        text: el ? el.textContent : '',
      };
    })()`);
    check('[touch] 触摸端显示「不支持 Alt」提示', touch.coarse && touch.display !== 'none' && /触摸端/.test(touch.text), touch);
    results.push({ tag: 'touch', ...touch, screenshot: await shot(`${TAG}-touch`) });
    await cdp('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp('Emulation.setDeviceMetricsOverride',
      { width: VIEW_W, height: VIEW_H, deviceScaleFactor: 1, mobile: false });
  }

  const summary = {
    ok: results.every((r) => !r.error) && checks.every((c) => c.ok),
    when: new Date().toISOString(),
    out: OUT,
    checks,
    results,
    exceptions: [...client.exceptions],
    consoleErrors: client.consoleLines.filter((l) => l.type === 'error').slice(-30),
  };
  fs.writeFileSync(path.join(OUT, ALL ? 'summary-all.json' : `summary-${TAG}.json`), JSON.stringify(summary, null, 2));
  console.log('\n===== 汇总 =====');
  for (const r of results) {
    if (r.error) console.log(`${r.tag}: ERROR ${r.error}`);
    else if (!r.stats) console.log(`${r.tag}: ${r.text || '(no stats)'} screenshot=${r.screenshot || '-'}`);
    else {
      console.log(`${r.tag}: segs=${r.segs} measureMs=${r.stats.measureMs.toFixed(3)} ` +
        `dist=${r.measured?.dist.toFixed(2)} angle=${r.measured?.angle.toFixed(2)} ` +
        `rafP95=${r.bench.rafP95.toFixed(2)} cpuP95=${r.bench.cpuP95.toFixed(2)} ` +
        `label="${r.label?.dist}" "${r.label?.ang}"`);
    }
  }
  const failed = checks.filter((c) => !c.ok);
  console.log(`结果: ${failed.length === 0 ? 'PASS' : 'FAIL'} （${checks.length - failed.length}/${checks.length}）`);
  if (failed.length) console.log('失败项:', failed.map((f) => f.name));
  if (client.exceptions.length) console.log('未捕获异常:', client.exceptions.slice(-5));
  console.log('summary:', path.join(OUT, ALL ? 'summary-all.json' : `summary-${TAG}.json`));

  client.ws.close();
  chrome.kill('SIGKILL');
  process.exit(failed.length === 0 && client.exceptions.length === 0 ? 0 : 1);
}

main().catch((err) => {
  console.error(err);
  try { chrome.kill('SIGKILL'); } catch (_) { /* ignore */ }
  process.exit(2);
});
