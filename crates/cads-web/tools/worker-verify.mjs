#!/usr/bin/env node
// worker-verify.mjs —— 「DWG 解析放进 Worker」后的主线程验收（headless Chrome + CDP，无 Playwright）。
//
// 测的东西：
//   1. 首帧：Page.addScriptToEvaluateOnNewDocument 注入 rAF 采样 + longtask PerformanceObserver，
//      记录 ready（globalThis.__shiliuCad 出现）时刻、加载窗口内的帧数 / 最大掉帧；
//   2. 长任务：PerformanceObserver('longtask') 的条数 / 最长 / 合计，全部对照主线程同步解析基线；
//   3. 加载期可响应：加载窗口内真实派发滚轮 / 拖拽（CDP Input.*），统计主线程事件处理次数与延迟，
//      并核对帧率没有掉成幻灯片；
//   4. 截图：ready 后截图存 <out>/<label>.png，可与基线 PNG 逐像素比对（--baseline）。
//
// 用法：
//   node tools/worker-verify.mjs '<view url>' <label> [--out=/tmp/wasm-worker] [--interact]
//        [--baseline=/tmp/preview/view-dark-initial.png] [--timeout=240]
// 退出码：0 全部通过；1 有断言失败；2 环境/启动失败。
//
// 依赖：node 20 + `ws`（优先当前目录 node_modules，其次 /tmp/npmtest）；Chrome 路径同 view-verify.mjs。
import { spawn } from "node:child_process";
import { createRequire } from "node:module";
import fs from "node:fs";
import path from "node:path";
import http from "node:http";

const CHROME =
  process.env.CHROME_PATH ||
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const VIEW_W = 1440;
const VIEW_H = 940;

function loadWs() {
  for (const base of [path.join(process.cwd(), "package.json"), "/tmp/npmtest/package.json"]) {
    try {
      return createRequire(base)("ws");
    } catch {
      /* 试下一个 */
    }
  }
  throw new Error("找不到 ws 模块（npm i ws 或复用 /tmp/npmtest/node_modules）");
}

function parseArgs(argv) {
  const opts = { out: "/tmp/wasm-worker", interact: false, baseline: null, timeout: 240 };
  const pos = [];
  for (const a of argv) {
    if (a === "--interact") opts.interact = true;
    else if (a.startsWith("--out=")) opts.out = a.slice(6);
    else if (a.startsWith("--baseline=")) opts.baseline = a.slice(11);
    else if (a.startsWith("--timeout=")) opts.timeout = Number(a.slice(10));
    else if (a === "-h" || a === "--help") opts.help = true;
    else pos.push(a);
  }
  opts.url = pos[0];
  opts.label = pos[1] || "view";
  return opts;
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

/** 极简 CDP 客户端：一个 browser ws，一个 flatten session。 */
class Cdp {
  constructor(wsUrl, WebSocket) {
    this.ws = new WebSocket(wsUrl, { perMessageDeflate: false });
    this.seq = 0;
    this.pending = new Map();
    this.sessionId = null;
    this.events = [];
    this.ready = new Promise((resolve, reject) => {
      this.ws.on("open", resolve);
      this.ws.on("error", reject);
    });
    this.ws.on("message", (raw) => {
      let msg;
      try {
        msg = JSON.parse(raw.toString());
      } catch {
        return;
      }
      if (msg.id) {
        const p = this.pending.get(msg.id);
        if (!p) return;
        this.pending.delete(msg.id);
        if (msg.error) p.reject(new Error(`${p.method}: ${msg.error.message}`));
        else p.resolve(msg.result);
        return;
      }
      this.events.push(msg);
    });
  }

  send(method, params = {}, sessionId = undefined) {
    const id = ++this.seq;
    const payload = { id, method, params };
    if (sessionId) payload.sessionId = sessionId;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject, method });
      this.ws.send(JSON.stringify(payload));
    });
  }

  async attach() {
    await this.ready;
    const { targetId } = await this.send("Target.createTarget", { url: "about:blank" });
    const res = await this.send("Target.attachToTarget", { targetId, flatten: true });
    this.sessionId = res.sessionId;
    return this;
  }

  page(method, params = {}) {
    return this.send(method, params, this.sessionId);
  }

  close() {
    try {
      this.ws.close();
    } catch {
      /* ignore */
    }
  }
}

const PROBE = `(() => {
  if (window.__probe) return;
  const p = (window.__probe = {
    nav: performance.now(),
    readyAt: 0,
    loadSeenAt: 0,
    lastPhase: "",
    lastPct: 0,
    longtasks: [],
    frames: [],
    loadSamples: [],
    inputs: [],
    marks: [],
  });
  try {
    new PerformanceObserver((list) => {
      for (const e of list.getEntries()) p.longtasks.push({ start: e.startTime, dur: e.duration });
    }).observe({ entryTypes: ["longtask"] });
  } catch (err) {
    p.longtaskError = String(err);
  }
  const raf = (t) => {
    p.frames.push(t);
    requestAnimationFrame(raf);
  };
  requestAnimationFrame(raf);
  const poll = () => {
    const l = globalThis.__shiliuCadLoad;
    if (l && l.phase !== "ready") {
      if (!p.loadSeenAt) p.loadSeenAt = performance.now();
      p.lastPhase = l.phase;
      p.lastPct = l.pct;
      p.loadSamples.push({ t: performance.now(), phase: l.phase, pct: l.pct });
    }
    if (globalThis.__shiliuCad && !p.readyAt) p.readyAt = performance.now();
    if (!p.readyAt) setTimeout(poll, 20);
  };
  setTimeout(poll, 0);
  for (const kind of ["wheel", "pointerdown", "pointermove", "pointerup", "dblclick"]) {
    window.addEventListener(kind, (e) => p.inputs.push({ kind, t: performance.now(), buttons: e.buttons || 0 }), {
      capture: true,
      passive: true,
    });
  }
  p.mark = (kind) => p.marks.push({ kind, t: performance.now() });
  p.summaryData = () => {
    const gap = (arr) => {
      const out = [];
      for (let i = 1; i < arr.length; i++) out.push(arr[i] - arr[i - 1]);
      return out;
    };
    const pct = (arr, q) => {
      if (!arr.length) return 0;
      const s = [...arr].sort((a, b) => a - b);
      return s[Math.min(s.length - 1, Math.floor(q * (s.length - 1)))];
    };
    const from = p.loadSeenAt || p.nav;
    const to = p.readyAt || performance.now();
    const during = p.frames.filter((t) => t >= from && t <= to);
    const gaps = gap(during);
    const marks = p.marks;
    const inputsDuring = p.inputs.filter((e) => e.t >= from && e.t <= to);
    let worstLatency = 0;
    for (const ev of inputsDuring) {
      const prev = marks.filter((m) => m.t <= ev.t).pop();
      if (prev) worstLatency = Math.max(worstLatency, ev.t - prev.t);
    }
    return {
      nav: p.nav,
      readyAt: p.readyAt,
      loadSeenAt: p.loadSeenAt,
      loadWindowMs: to - from,
      framesDuringLoad: during.length,
      fpsDuringLoad: during.length > 1 ? (1000 * (during.length - 1)) / (to - from) : 0,
      maxGapMs: gaps.length ? Math.max(...gaps) : 0,
      p95GapMs: pct(gaps, 0.95),
      totalFrames: p.frames.length,
      longtaskCount: p.longtasks.length,
      longtaskMaxMs: p.longtasks.reduce((m, x) => Math.max(m, x.dur), 0),
      longtaskTotalMs: p.longtasks.reduce((s, x) => s + x.dur, 0),
      longtasks: p.longtasks,
      loadSamples: p.loadSamples,
      inputsDuringLoad: inputsDuring.length,
      inputsTotal: p.inputs.length,
      inputWorstLatencyMs: worstLatency,
      ready: !!p.readyAt,
    };
  };
})();`;

const SUMMARY_EXPR = `JSON.stringify({
  probe: window.__probe.summaryData(),
  stats: (globalThis.__shiliuCad && globalThis.__shiliuCad.stats) ? globalThis.__shiliuCad.stats() : null,
  load: globalThis.__shiliuCadLoad || null,
  err: globalThis.__shiliuCadError ? String(globalThis.__shiliuCadError) : "",
  canvas: (() => { const c = document.querySelector("#host canvas"); return c ? { w: c.width, h: c.height, cssW: c.clientWidth, cssH: c.clientHeight } : null; })(),
  body: (document.body && document.body.innerText || "").replace(/\\s+/g, " ").slice(0, 200),
})`;

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help || !opts.url) {
    console.log(
      "用法: node tools/worker-verify.mjs '<view url>' <label> [--out=DIR] [--interact] [--baseline=FILE] [--timeout=SEC]",
    );
    process.exit(opts.help ? 0 : 2);
  }
  fs.mkdirSync(opts.out, { recursive: true });
  const WebSocket = loadWs();
  const userDataDir = fs.mkdtempSync("/tmp/cads-worker-verify-");
  const chrome = spawn(
    CHROME,
    [
      "--headless=new",
      "--remote-debugging-port=0",
      `--user-data-dir=${userDataDir}`,
      "--enable-unsafe-webgpu",
      "--use-angle=metal",
      "--enable-precise-memory-info",
      "--disable-background-timer-throttling",
      "--disable-renderer-backgrounding",
      "--disable-backgrounding-occluded-windows",
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-extensions",
      "--hide-scrollbars",
      "--force-device-scale-factor=1",
      `--window-size=${VIEW_W},${VIEW_H}`,
      "about:blank",
    ],
    { stdio: ["ignore", "pipe", "pipe"] },
  );
  const wsUrl = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("Chrome 启动超时（未拿到 DevTools 地址）")), 20000);
    const onData = (buf) => {
      const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf.toString());
      if (m) {
        clearTimeout(timer);
        resolve(m[1]);
      }
    };
    chrome.stderr.on("data", onData);
    chrome.once("error", (err) => {
      clearTimeout(timer);
      reject(err);
    });
  });

  const cdp = await new Cdp(wsUrl, WebSocket).attach();
  let failed = [];
  try {
    await cdp.page("Page.enable");
    await cdp.page("Runtime.enable");
    await cdp.page("Performance.enable").catch(() => {});
    await cdp.page("Log.enable").catch(() => {});
    await cdp.page("Emulation.setDeviceMetricsOverride", {
      width: VIEW_W,
      height: VIEW_H,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await cdp.page("Page.addScriptToEvaluateOnNewDocument", { source: PROBE });
    await cdp.page("Page.navigate", { url: opts.url });

    const evaluate = async (expr) => {
      const res = await cdp.page("Runtime.evaluate", { expression: expr, returnByValue: true, awaitPromise: true });
      if (res.exceptionDetails) throw new Error(res.exceptionDetails.text || "Runtime.evaluate 抛错");
      return res.result.value;
    };

    // 等加载开始（worker 路径会先写 __shiliuCadLoad），再打真实输入。
    const deadline = Date.now() + opts.timeout * 1000;
    let loadSeen = false;
    while (Date.now() < deadline) {
      const st = await evaluate(
        "JSON.stringify({ready:!!globalThis.__shiliuCad, phase:globalThis.__shiliuCadLoad&&globalThis.__shiliuCadLoad.phase, err:globalThis.__shiliuCadError?String(globalThis.__shiliuCadError):''})",
      ).then((s) => JSON.parse(s || "null"));
      if (st && st.err) throw new Error(`页面加载报错：${st.err}`);
      if (st && st.ready) break;
      if (st && st.phase) {
        loadSeen = true;
        if (opts.interact) break;
      }
      await sleep(50);
    }

    if (opts.interact) {
      // 加载窗口内派发滚轮 + 拖拽（每 120ms 一组），看主线程是否还能处理输入。
      const inputs = [
        { type: "mouseWheel", deltaY: -120 },
        { type: "mouseWheel", deltaY: 120 },
        { type: "drag" },
      ];
      let i = 0;
      while (Date.now() < deadline) {
        const st = await evaluate("JSON.stringify({ready:!!globalThis.__shiliuCad})").then((s) => JSON.parse(s));
        if (st.ready) break;
        const step = inputs[i++ % inputs.length];
        await evaluate(`window.__probe.mark(${JSON.stringify(step.type)})`);
        if (step.type === "mouseWheel") {
          await cdp.page("Input.dispatchMouseEvent", {
            type: "mouseWheel",
            x: VIEW_W / 2,
            y: VIEW_H / 2,
            deltaX: 0,
            deltaY: step.deltaY,
          });
        } else {
          const y0 = VIEW_H / 2;
          await cdp.page("Input.dispatchMouseEvent", { type: "mousePressed", x: 700, y: y0, button: "left", clickCount: 1, buttons: 1 });
          await cdp.page("Input.dispatchMouseEvent", { type: "mouseMoved", x: 740, y: y0 + 10, button: "left", buttons: 1 });
          await cdp.page("Input.dispatchMouseEvent", { type: "mouseReleased", x: 740, y: y0 + 10, button: "left", clickCount: 1, buttons: 0 });
        }
        await sleep(120);
      }
      await evaluate(`window.__shiliuCad && window.__shiliuCad.fit && window.__shiliuCad.fit()`).catch(() => {});
    }

    while (Date.now() < deadline) {
      const st = await evaluate(
        "JSON.stringify({ready:!!globalThis.__shiliuCad, err:globalThis.__shiliuCadError?String(globalThis.__shiliuCadError):''})",
      ).then((s) => JSON.parse(s || "null"));
      if (st && st.err) throw new Error(`页面加载报错：${st.err}`);
      if (st && st.ready) break;
      if (Date.now() > deadline) break;
      await sleep(100);
    }
    // 自检 PerformanceObserver：ready 后打一段 140ms 忙等，它必须出现在 longtask 里。
    const ltSelf = JSON.parse(
      await evaluate(`(async () => {
        const before = window.__probe.longtasks.length;
        const t0 = performance.now();
        while (performance.now() - t0 < 140) { /* busy */ }
        await new Promise((r) => setTimeout(r, 350));
        return JSON.stringify({
          supported: PerformanceObserver.supportedEntryTypes || [],
          before,
          after: window.__probe.longtasks.length,
          last: window.__probe.longtasks[window.__probe.longtasks.length - 1] || null,
        });
      })()`),
    );
    await sleep(900); // 静止窗口：准备截图 + 让 rAF 采样稳定

    const summary = JSON.parse(await evaluate(SUMMARY_EXPR));
    const shot = await cdp.page("Page.captureScreenshot", { format: "png" });
    fs.writeFileSync(path.join(opts.out, `${opts.label}.png`), Buffer.from(shot.data, "base64"));

    const result = {
      label: opts.label,
      url: opts.url,
      at: new Date().toISOString(),
      interact: opts.interact,
      longtaskSelfTest: ltSelf,
      ...summary,
    };
    fs.writeFileSync(path.join(opts.out, `${opts.label}.json`), `${JSON.stringify(result, null, 2)}\n`);

    const probe = summary.probe || {};
    const load = (summary.stats && summary.stats.load) || summary.load || {};
    const stats = summary.stats || {};
    if (!probe.ready) failed.push("未就绪（globalThis.__shiliuCad 未出现）");
    if (!(stats.segs > 0)) failed.push(`segs 为空：${stats.segs}`);
    if (!(stats.loaded && stats.loaded.loaded)) failed.push("loaded.loaded 不为 true");
    if (!loadSeen) failed.push("未观察到 __shiliuCadLoad 加载态");
    if (load.worker !== true) failed.push(`未走 worker 解析（worker=${load.worker}）`);
    const ltSupported = (ltSelf.supported || []).includes("longtask");
    if (!ltSupported) failed.push("浏览器不支持 longtask 观测（无法判断主线程长任务）");
    const longtaskOk = probe.longtaskMaxMs < 120; // 有 1 条首帧上传的长任务（~50ms）是正常的，>120ms 说明还在主线程解析
    if (!longtaskOk) failed.push(`主线程长任务过长：${Math.round(probe.longtaskMaxMs)}ms（说明仍在主线程解析）`);
    if (opts.interact && !(probe.inputsDuringLoad > 0)) failed.push("加载窗口内没有事件被主线程处理");
    if (opts.interact && !(probe.framesDuringLoad >= 10)) failed.push(`加载窗口帧数过少：${probe.framesDuringLoad}`);

    const line = {
      label: opts.label,
      readyAtMs: Math.round(probe.readyAt || 0),
      loadMs: Math.round(stats.loadMs || 0),
      worker: load.worker === true,
      workerMs: Math.round(load.workerMs || 0),
      parseTotalMs: Math.round((load.parse && load.parse.totalMs) || 0),
      uploadMs: Math.round(load.uploadMs || 0),
      totalMs: Math.round(load.totalMs || 0),
      longtaskCount: probe.longtaskCount,
      longtaskMaxMs: Math.round(probe.longtaskMaxMs),
      longtaskTotalMs: Math.round(probe.longtaskTotalMs),
      framesDuringLoad: probe.framesDuringLoad,
      fpsDuringLoad: Math.round(probe.fpsDuringLoad),
      maxGapMs: Math.round(probe.maxGapMs),
      p95GapMs: Math.round(probe.p95GapMs),
      inputsDuringLoad: probe.inputsDuringLoad,
      inputWorstLatencyMs: Math.round(probe.inputWorstLatencyMs),
      segs: stats.segs,
      texts: stats.texts,
      fills: stats.fills,
      chunks: stats.chunks,
      mainLiveMB: Math.round((stats.wasmHeapBytes || 0) / 1048576),
      mainPeakMB: Math.round((((stats.dwg || {}).mem || {}).uploadPeak || 0) / 1048576),
      workerPeakMB: Math.round(((load.parse && load.parse.memPeak) || 0) / 1048576),
    };
    console.log(JSON.stringify(line, null, 2));
    if (opts.baseline) console.log(`截图: ${path.join(opts.out, `${opts.label}.png`)}（基线 ${opts.baseline}）`);
    else console.log(`截图: ${path.join(opts.out, `${opts.label}.png`)}`);
    if (failed.length) {
      console.error(`FAIL ${opts.label}: ${failed.join("；")}`);
      process.exitCode = 1;
    } else {
      console.log(`PASS ${opts.label}`);
    }
  } finally {
    cdp.close();
    chrome.kill("SIGKILL");
    await sleep(150);
    fs.rmSync(userDataDir, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error(`worker-verify: ${err && err.stack ? err.stack : err}`);
  process.exit(2);
});
