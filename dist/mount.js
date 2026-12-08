/*
 * mount.js —— 十六 CAD 预览插件核的模块入口（dist/manifest.json 契约）
 *
 * 契约（与旧核 dist/mount.*.js 的调用形态一致，插件 view 页零改动）：
 *   const { mount } = await import(new URL(config.loader, base).href);
 *   await mount(document.getElementById("host"), base.href, { config, doc });
 *
 * 图纸来源（优先级）：
 *   1. globalThis.__shiliuCadDWG = { name, data: Uint8Array|ArrayBuffer }  ← 插件视图页灌入的用户图纸
 *   2. config.src（相对 base 解析；"user:" 前缀走 /shiliu-cad/file?src=）
 *   3. config.sample（相对 base 解析，dist 里默认带一份 sample.dwg = AC-02-D_t8 示例图）
 *   4. 都没有 → 只铺背景，fit() 返回 false
 *
 * 主题：globalThis.__shiliuCadTheme ?? documentElement.dataset.theme ?? "dark"
 *   dark #0c0c0e / light #fafaf8（与插件 view 页 html/body 底色一致）
 *   线与文字颜色来自图纸本身的图层色（渲染管线既有行为），主题只切背景。
 *
 * 交互：滚轮以光标为不动点缩放、左键拖拽平移、双击 fit、双指捏合缩放 + 单指拖动。
 *   选择：单击（非拖拽、非捏合）在 wasm 里 pick 最近的段并高亮；Shift/Cmd+点击累加（最多 64 段）、
 *   点已选中的段取消它、Esc 或点空白处清空。`options.onSelect(hit, meta)` 在结果变化时回调：
 *   hit = { block, seg, world:[x,y], dist, distPx, color, width } | null，meta = { items, selected, pickMs, additive }。
 *   测量（不新增按钮）：按住 Alt（macOS Option）单击落第一个点并显示提示层，再 Alt+单击落第二个点，
 *   显示世界距离（2 位小数）与两点方位角（度）；第三次 Alt+单击开始新一条。Esc 清空全部测量并退出。
 *   测量线是独立 GPU 缓冲（洋红、2 设备像素宽，shader 里按 9px 周期画虚线），叠在段层与选择高亮之上；
 *   数值标签是 DOM 绝对定位、随相机跟随，点位十字画在 Canvas2D 文字层；Alt 点击不会触发选择。
 * 渲染：按需 rAF（脏标记）；只有相机/尺寸变化才 set_camera + render，静止时零提交。
 *   高亮是一条独立的 GPU 缓冲（选中段本体 + 青色光晕），只在 pick 结果变化时重写 1 段；
 *   线宽在 shader 里按屏幕像素算，所以平移/缩放不需要重建高亮。
 *
 * DWG 解析：默认在 module worker（parse-worker.js）里做「解码 → 展开 → 分块 → 打包」，
 *   主线程只收分块包并一次上传 GPU，打开大图时页面保持可交互；worker 不可用时
 *   回退主线程同步解析（`wasm.load_dwg`，加载态里会标 fallbackReason）。
 * 调试：window.__shiliuCad = { fit, setCamera, getCamera, stats, setTheme,
 *                               pick, selectAt, clearSelection, selection,
 *                               measureBegin, measureAdd, measureCancel, measureList, dispose }
 *
 * 注意：内核是 thread_local 单例（wasm 侧），dispose 只回收 DOM/监听，不释放渲染器；
 *       重新 mount 会由 init_backend 重新初始化。
 */

import initCadsWasm, * as wasm from "./cads_web.js";

const VERSION = "0.2.0";

const THEMES = {
  dark: { rgb: [12, 12, 14], css: "#0c0c0e", fg: "rgba(207, 211, 216, 0.72)" },
  light: { rgb: [250, 250, 248], css: "#fafaf8", fg: "rgba(60, 62, 66, 0.62)" },
};

const OVERVIEW_MARGIN = 0.92;

// 精细化几何的状态（模块级：parseDwgInWorker 与 mount 闭包共用）。
//   detailWorker  复用了解码场景的 worker，放大时让它按新缩放重新展开
//   detailScale   当前几何对应的相机缩放；相机超过它 2 倍就请求更细的一档
let detailWorker = null;
let detailScale = 0;
let detailTimer = 0;
let detailBusy = false;
let detailRepackHandler = null;

// 最近一次装载的分块包（剔除了首帧视野外的块）。相机移出首帧视野时用它整包补齐，
// 否则平移/缩放出去会看到「空白」。sent=true 表示已经整包补齐过。
let packKeep = null;

// ---- 解析结果缓存（OPFS）----
// 二次打开同一张图时直接装载上次的分块包，跳过 fetch→decode→expand→chunks→pack
// 整条流水线；数据格式变了就 bump PACK_CACHE_VER 让旧缓存自然失效。
const PACK_CACHE_VER = "v1";
let packDirPromise = null;

/** 内容采样哈希：同图重复打开 key 稳定，改图后 key 变化。 */
function packCacheKey(bytes) {
  let h = 0x811c9dc5;
  const n = bytes.length;
  const stride = Math.max(1, Math.floor(n / 4096));
  for (let i = 0; i < n; i += stride) {
    h ^= bytes[i];
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return `cads-pack-${PACK_CACHE_VER}-${h.toString(36)}-${n}`;
}

async function packDir() {
  if (!packDirPromise) {
    packDirPromise = (async () => {
      const root = navigator.storage && navigator.storage.getDirectory
        ? navigator.storage.getDirectory()
        : null;
      if (!root) return null;
      try {
        return await (await root).getDirectoryHandle("shiliu-cad-pack", { create: true });
      } catch {
        return null; // 隐私模式 / 权限拒绝：静默降级成「每次都重新解析」
      }
    })();
  }
  return packDirPromise;
}

async function readPackCache(key) {
  const dir = await packDir();
  if (!dir) return null;
  try {
    const fh = await dir.getFileHandle(key);
    const buf = new Uint8Array(await (await fh.getFile()).arrayBuffer());
    if (buf.length < 8) return null;
    const metaLen = new DataView(buf.buffer, buf.byteOffset, 4).getUint32(0, true);
    if (4 + metaLen > buf.length) return null;
    const meta = JSON.parse(new TextDecoder().decode(buf.subarray(4, 4 + metaLen)));
    return { meta, pack: buf.subarray(4 + metaLen) };
  } catch {
    return null;
  }
}

async function writePackCache(key, pack, meta) {
  const dir = await packDir();
  if (!dir) return;
  try {
    const metaBytes = new TextEncoder().encode(JSON.stringify(meta));
    const out = new Uint8Array(4 + metaBytes.length + pack.length);
    new DataView(out.buffer).setUint32(0, metaBytes.length, true);
    out.set(metaBytes, 4);
    out.set(pack, 4 + metaBytes.length);
    const fh = await dir.getFileHandle(key, { create: true });
    const w = await fh.createWritable();
    await w.write(out);
    await w.close();
  } catch {
    // 配额或并发写入失败：不影响本次打开
  }
}
const WHEEL_ZOOM_SPEED = 0.0015;
const ZOOM_MIN_DIVISOR = 64;
const ZOOM_MAX_MULTIPLIER = 512;
const MAX_DPR = 2;
/** 点击判定：按下到抬起的位移不超过 TAP_SLOP_PX（CSS 像素）且时长不超过 TAP_MAX_MS 才算点击。 */
const TAP_SLOP_PX = 4;
const TAP_MAX_MS = 500;
/** 两次点击的间隔小于这个值且位置邻近 ⇒ 第二下是双击的第二下（只负责 fit，不改选择）。 */
const DOUBLE_CLICK_MS = 320;
/** 测量标签：两点在屏幕上的长度小于该值（设备像素）就不显示数值，避免缩小时叠字。 */
const MEASURE_MIN_PX = 2;
/** 完成一条测量后提示层的停留时间。 */
const MEASURE_TIP_MS = 2600;
/** 距离格式：千分位 + 固定 2 位小数（例如 12,345.67）。 */
const DIST_FMT = new Intl.NumberFormat("en-US", {
  minimumFractionDigits: 2,
  maximumFractionDigits: 2,
});

function formatDistance(v) {
  return Number.isFinite(v) ? DIST_FMT.format(v) : "—";
}

function formatAngle(v) {
  return Number.isFinite(v) ? `∠ ${v.toFixed(1)}°` : "∠ —";
}

let mountSeq = 0;

/** 每阶段加载态文案（worker 进度与回退路径共用）。 */
const PHASE_LABEL = {
  start: "准备",
  decode: "解码 DWG",
  expand: "展开几何",
  texts: "解析文字",
  fills: "解析填充",
  chunks: "分块",
  pack: "打包",
  upload: "上传 GPU",
  sync: "同步解析",
  done: "完成",
};

/** 一次 worker 解析失败后，本次页面后续的图纸都走同步路径（避免反复踩同一个坑）。 */
let workerUnavailable = false;
/** 当前在跑的解析 worker（dispose 时终止）。 */
let activeWorker = null;

function round1(n) {
  return Math.round(n * 10) / 10;
}

/**
 * 在 module worker 里解析 DWG：postMessage 原始字节（transfer）→ 分阶段进度 →
 * 分块包（transfer）。resolve `{ pack, meta, workerMs }`；reject 的错误带 code/phase。
 */
function parseDwgInWorker(bytes, wasmUrl, onProgress, viewport) {
  const worker = new Worker(new URL("./parse-worker.js", import.meta.url), { type: "module" });
  const t0 = performance.now();
  activeWorker = worker;
  return new Promise((resolve, reject) => {
    let settled = false;
    const settle = (fn, value, keepAlive) => {
      if (settled) return;
      settled = true;
      if (keepAlive) {
        // 保留 worker：放大时用它复用已解码的场景重新展开。
        activeWorker = null;
      } else {
        if (activeWorker === worker) activeWorker = null;
        worker.terminate();
      }
      fn(value);
    };
    worker.onerror = (ev) => {
      try {
        ev.preventDefault();
      } catch (_) { /* ignore */ }
      const err = new Error(`worker 启动失败：${(ev && ev.message) || "unknown"}`);
      err.code = "WORKER_BOOT";
      settle(reject, err);
    };
    worker.onmessage = (ev) => {
      const msg = ev.data || {};
      if (msg.type === "progress") {
        try {
          onProgress({ phase: msg.phase, pct: msg.pct, elapsedMs: performance.now() - t0 });
        } catch (_) { /* 回调异常不影响解析 */ }
        return;
      }
      if (msg.type === "done") {
        worker.onmessage = (ev2) => {
          const m2 = ev2.data || {};
          if (m2.type === "repack") {
            const h = detailRepackHandler;
            detailRepackHandler = null;
            if (h) h(m2);
          } else if (m2.type === "error") {
            console.warn("cads-mount: 重新展开失败", m2.message);
            detailBusy = false;
            detailRepackHandler = null;
          }
        };
        settle(
          resolve,
          {
            pack: new Uint8Array(msg.pack),
            meta: msg.meta || {},
            workerMs: performance.now() - t0,
            worker,
          },
          true,
        );
        return;
      }
      if (msg.type === "error") {
        const err = new Error(msg.message || "worker 解析失败");
        err.code = msg.code || "WORKER";
        err.phase = msg.phase || "";
        settle(reject, err);
      }
    };
    // 转移给 worker 的是「一份拷贝」而不是调用方的 buffer：worker 构造/解析失败时要能在主线程
    // 同步回退（同一份字节，不再依赖能否重新 fetch）。D 图 6.4 MB 的拷贝约 1–2 ms，相对 ~900 ms
    // 的解析可忽略；拷贝后主线程这一份在 worker 工作中也能安全保留。
    const buffer =
      bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength
        ? bytes.buffer.slice(0)
        : bytes.slice().buffer;
    worker.postMessage({ type: "parse", dwg: buffer, wasmUrl, viewport }, [buffer]);
  });
}

function resolveThemeName() {
  const injected = globalThis.__shiliuCadTheme;
  if (injected === "dark" || injected === "light") return injected;
  const doc = document.documentElement?.dataset?.theme;
  if (doc === "dark" || doc === "light") return doc;
  return "dark";
}

function toBytes(value) {
  if (value instanceof Uint8Array) return value;
  if (value instanceof ArrayBuffer) return new Uint8Array(value);
  if (ArrayBuffer.isView(value)) return new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
  if (Array.isArray(value)) return new Uint8Array(value);
  return null;
}

/** 按魔数判断容器：DWG（AC10xx）/ .cads（CADS 或 zstd 0x28B5）。 */
function sniffKind(bytes) {
  if (bytes.length >= 6) {
    const head = String.fromCharCode(bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5]);
    if (/^AC10\d\d$/.test(head)) return "dwg";
  }
  if (bytes.length >= 4 && bytes[0] === 0x43 && bytes[1] === 0x41 && bytes[2] === 0x44 && bytes[3] === 0x53) return "cads";
  if (bytes.length >= 2 && bytes[0] === 0x28 && bytes[1] === 0xb5) return "cads";
  return "unknown";
}

function formatBytes(n) {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / 1024 / 1024).toFixed(2)} MB`;
}

function parseBounds(raw) {
  if (!raw) return null;
  const n = String(raw).split(",").map(Number);
  if (n.length < 4 || n.some((v) => !Number.isFinite(v))) return null;
  const all = [n[0], n[1], n[2], n[3]];
  const core = n.length >= 8 ? [n[4], n[5], n[6], n[7]] : null;
  const pick = core && core[2] > core[0] && core[3] > core[1] ? core : all;
  if (!(pick[2] > pick[0]) || !(pick[3] > pick[1])) return null;
  return {
    minX: pick[0], minY: pick[1], maxX: pick[2], maxY: pick[3],
    all: { minX: all[0], minY: all[1], maxX: all[2], maxY: all[3] },
    core: core ? { minX: core[0], minY: core[1], maxX: core[2], maxY: core[3] } : null,
  };
}

function fetchBytes(url) {
  return fetch(url, { cache: "no-store" }).then(async (res) => {
    if (!res.ok) throw new Error(`读取图纸失败：${url}（HTTP ${res.status}）`);
    return new Uint8Array(await res.arrayBuffer());
  });
}

/**
 * @param {HTMLElement|null} host       插件 #host；为空时退回 document.body
 * @param {string|null} base            view 页 base（dist 目录 URL）
 * @param {{config?: object, doc?: any}} [options]
 */
export async function mount(host, base, options = {}) {
  const { config = {}, doc } = options || {};
  void doc; // 契约字段，当前版本只用于未来 builtin 图纸选择

  const root = host || document.body;
  if (!root) throw new Error("mount(host): host 为空");

  if (!globalThis.__shiliuCadGestureGuard) {
    globalThis.__shiliuCadGestureGuard = true;
    // Safari 页面级捏合缩放会抢走画布手势
    document.addEventListener("gesturestart", (ev) => ev.preventDefault());
  }

  const id = `shiliu-cad-canvas-${++mountSeq}`;
  const themeName0 = resolveThemeName();
  let theme = THEMES[themeName0];

  const rootStyleBefore = {
    position: root.style.position,
    overflow: root.style.overflow,
    background: root.style.background,
    userSelect: root.style.userSelect,
  };
  const position = getComputedStyle(root).position;
  if (!position || position === "static") root.style.position = "relative";
  root.style.overflow = "hidden";
  root.style.background = theme.css;
  root.style.userSelect = "none";
  root.setAttribute("data-kernel", "cads-rs+wasm");
  root.setAttribute("data-theme", themeName0);
  const preexisting = new Set(Array.from(root.children));

  const canvas = document.createElement("canvas");
  canvas.id = id;
  canvas.style.cssText =
    "position:absolute;inset:0;display:block;width:100%;height:100%;" +
    "touch-action:none;cursor:grab;outline:none;";
  canvas.style.background = theme.css;
  canvas.tabIndex = 0;
  root.appendChild(canvas);

  const status = document.createElement("div");
  status.textContent = "十六 CAD · 加载图纸…";
  status.style.cssText =
    "position:absolute;left:50%;top:50%;transform:translate(-50%,-50%);" +
    `font:13px/1.5 -apple-system,"PingFang SC","Microsoft YaHei",sans-serif;` +
    `color:${theme.fg};pointer-events:none;z-index:5;letter-spacing:.02em;user-select:none;`;
  root.appendChild(status);

  // 测量数值层：DOM 绝对定位，位置由 applyCamera 按当前相机换算，缩放/平移都跟随。
  const measureLayer = document.createElement("div");
  measureLayer.className = "shiliu-measure-layer";
  measureLayer.style.cssText =
    "position:absolute;inset:0;pointer-events:none;z-index:3;overflow:hidden;";
  root.appendChild(measureLayer);

  // 测量提示层：Alt 落第一点后常驻，完成一条后短暂显示结果；同时用于触摸端提示。
  const measureTip = document.createElement("div");
  measureTip.className = "shiliu-measure-tip";
  measureTip.style.cssText =
    "position:absolute;left:50%;bottom:14px;transform:translateX(-50%);" +
    "max-width:92%;padding:5px 10px;border-radius:5px;box-sizing:border-box;" +
    "background:rgba(14,14,18,.88);border:1px solid rgba(255,58,217,.55);color:#ff9bea;" +
    'font:12px/1.5 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;' +
    "letter-spacing:.02em;text-align:center;white-space:normal;overflow-wrap:break-word;display:none;" +
    "z-index:4;user-select:none;pointer-events:none;";
  root.appendChild(measureTip);

  const cam = { cx: 0, cy: 0, scale: 1, fitScale: 0, fitCenter: [0, 0] };
  const pointers = new Map();
  /** 每次按下的起点/时刻/是否已拖动：pointerup 时据此区分「点击」与「拖拽」。 */
  const downs = new Map();
  const gesture = { mode: "none", last: { x: 0, y: 0 }, pinch: null, tapSuppressed: false };
  /** 最近一次 pick 的结果（选择集与耗时，stats/onSelect 共用）。 */
  const selection = { items: [], last: null, ms: 0 };
  /** 上一次点击的时刻/位置：用来识别双击的第二下（浏览器给 pointer 事件的 detail 不可靠）。 */
  const lastTap = { t: 0, x: 0, y: 0 };
  /** 测量镜像：wasm 是唯一事实来源（记录/虚线缓冲都在 wasm），这里只缓存模式与标签节点。 */
  const measureState = { mode: false, pending: false, count: 0, labels: [] };
  let measureLastAt = 0;
  let measureTipTimer = 0;
  /** 触摸设备没有 Alt 键：只做提示，不假装支持（外接键盘仍可用 Alt）。 */
  const coarsePointer = (() => {
    try {
      return !!(globalThis.matchMedia && globalThis.matchMedia("(pointer: coarse)").matches);
    } catch (_) {
      return false;
    }
  })();
  let selectHandler = typeof options.onSelect === "function" ? options.onSelect : null;
  let glued = false; // wasm 模块已初始化
  let ready = false; // 图纸已装载、首帧已出
  let wasmModuleUrl = null; // worker 复用同一份 wasm（绝对 URL，跨 base 也能解析）
  let sceneReady = false; // 图纸已装好（worker 解析期间不提前 ready）
  let dirty = false;
  let raf = 0;
  let disposed = false;
  let renders = 0;
  let loadInfo = { loaded: false, kind: null, bytes: 0, name: "", origin: "" };
  let lastOverlayNote = "";

  const api = {
    version: VERSION,
    host: root,
    canvas,
    fit: () => fit(),
    setCamera: (cx, cy, scale) => setCamera(cx, cy, scale),
    getCamera: () => getCamera(),
    stats: () => stats(),
    setTheme: (name) => setTheme(name),
    /** 纯查询：CSS 坐标 → 命中段（不影响选择）。 */
    pick: (clientX, clientY) => pickAt(clientX, clientY),
    /** 以编程方式选中（与单击同语义）。 */
    selectAt: (clientX, clientY, additive) => runPick(clientX, clientY, !!additive, 1),
    clearSelection: () => clearSelection(),
    selection: () => ({ count: selection.items.length, items: selection.items.map((it) => ({ ...it })), pickMs: selection.ms }),
    /** 测量：编程入口与 Alt 点击等价（x/y 为 CSS client 坐标）。 */
    measureBegin: () => measureBegin(),
    measureAdd: (clientX, clientY) => measureAt(clientX, clientY),
    measureCancel: () => cancelMeasure(),
    measureList: () => listMeasures(),
    /** 选择回调可在 mount 后替换。 */
    set onSelect(fn) { selectHandler = typeof fn === "function" ? fn : null; },
    get onSelect() { return selectHandler; },
    dispose: () => dispose(),
  };

  // ---- 尺寸 / 相机 -------------------------------------------------------

  function viewSize() {
    const rect = canvas.getBoundingClientRect();
    const cssW = Math.max(1, rect.width || window.innerWidth || 1);
    const cssH = Math.max(1, rect.height || window.innerHeight || 1);
    const dpr = Math.min(Math.max(globalThis.devicePixelRatio || 1, 1), MAX_DPR);
    return { cssW, cssH, dpr, w: Math.max(1, Math.round(cssW * dpr)), h: Math.max(1, Math.round(cssH * dpr)) };
  }

  /** 画布像素尺寸与展示尺寸对齐；返回是否变化（变化会触发 set_camera 内部重新配置 surface）。 */
  function refreshCanvasSize() {
    const s = viewSize();
    if (canvas.width === s.w && canvas.height === s.h) return false;
    canvas.width = s.w;
    canvas.height = s.h;
    return true;
  }

  function clampScale(scale) {
    if (!Number.isFinite(scale) || scale <= 0) return cam.scale;
    if (!cam.fitScale) return scale;
    const lo = cam.fitScale / ZOOM_MIN_DIVISOR;
    const hi = cam.fitScale * ZOOM_MAX_MULTIPLIER;
    return Math.min(Math.max(scale, lo), hi);
  }

  function deviceFactor() {
    const rect = canvas.getBoundingClientRect();
    return rect.width > 0 ? canvas.width / rect.width : (globalThis.devicePixelRatio || 1);
  }

  /** 屏幕点（CSS 相对 canvas）→ 世界坐标。 */
  function unproject(clientX, clientY) {
    const rect = canvas.getBoundingClientRect();
    const k = deviceFactor();
    const mx = (clientX - rect.left) * k;
    const my = (clientY - rect.top) * k;
    const W = canvas.width;
    const H = canvas.height;
    return { wx: cam.cx + (mx - W / 2) / cam.scale, wy: cam.cy + (H / 2 - my) / cam.scale, mx, my, W, H };
  }

  function zoomAt(clientX, clientY, factor) {
    if (!Number.isFinite(factor) || factor <= 0) return;
    const { wx, wy, mx, my, W, H } = unproject(clientX, clientY);
    const next = clampScale(cam.scale * factor);
    if (!(next > 0) || next === cam.scale) return;
    cam.scale = next;
    cam.cx = wx - (mx - W / 2) / next;
    cam.cy = wy + (my - H / 2) / next;
    invalidate();
    ensureCoverage();
    scheduleDetail();
  }

  /** 记住整包与它的首帧视野，供相机移出后整包补齐。 */
  function keepPack(pack, meta) {
    // 目前整包一次上传（load_pack 内部不做视口剔除），所以不需要补齐逻辑。
    // 等段格式压缩、按块上传真正划算了，再把 core 填进来启用 ensureCoverage。
    packKeep = { pack, meta, core: null, sent: true };
  }

  /** 当前相机的世界可视矩形。 */
  function viewportWorldRect() {
    const halfW = canvas.width / (2 * cam.scale);
    const halfH = canvas.height / (2 * cam.scale);
    return [cam.cx - halfW, cam.cy - halfH, cam.cx + halfW, cam.cy + halfH];
  }

  /**
   * 首帧只上传了与 core 窗口相交的块（通常是一小部分）。相机一旦移出那个范围，
   * 就整包补一次；之后不再重复。几何总量不变，只是把传输推迟到真正需要时。
   */
  function ensureCoverage() {
    if (!packKeep || packKeep.sent || !packKeep.core) return;
    const [cx0, cy0, cx1, cy1] = packKeep.core;
    if (!(cx1 > cx0 && cy1 > cy0)) return;
    const [x0, y0, x1, y1] = viewportWorldRect();
    if (x0 >= cx0 && x1 <= cx1 && y0 >= cy0 && y1 <= cy1) return;
    packKeep.sent = true;
    try {
      wasm.load_pack_full(packKeep.pack, packKeep.meta);
      invalidate();
    } catch (err) {
      console.warn("cads-mount: 补齐几何失败", err);
    }
  }

  /**
   * 放大到当前几何精度不够时，让 worker 按新的屏幕缩放重新展开（复用已解码的
   * 场景，只重跑 expand→chunks→pack）。260ms 防抖，避免滚轮连续缩放时反复重算。
   */
  function scheduleDetail() {
    if (!detailWorker || detailBusy || !detailScale) return;
    if (cam.scale <= detailScale * 2.0) return;
    clearTimeout(detailTimer);
    detailTimer = setTimeout(() => requestDetail(cam.scale), 260);
  }

  function requestDetail(scale) {
    if (!detailWorker || detailBusy) return;
    detailBusy = true;
    const t0 = performance.now();
    console.info(`cads-mount: 重新展开 detail scale=${scale.toFixed(5)}（初值 ${detailScale.toFixed(5)}）`);
    detailRepackHandler = (m2) => {
      detailRepackHandler = null;
      detailBusy = false;
      if (!m2) return;
      try {
        wasm.load_pack(new Uint8Array(m2.pack), m2.meta);
        keepPack(new Uint8Array(m2.pack), m2.meta);
        detailScale = m2.scale || scale;
        console.info(`cads-mount: 精细化几何就绪 ${(performance.now() - t0).toFixed(0)}ms，包 ${(m2.pack.byteLength / 1048576).toFixed(1)}MB`);
        invalidate();
      } catch (err) {
        console.warn("cads-mount: 装载精细化几何失败", err);
      }
    };
    detailWorker.postMessage({ type: "reexpand", scale });
  }

  /** 屏幕像素位移 → 平移（内容跟手）。 */
  function panByCss(dxCss, dyCss) {
    if (!dxCss && !dyCss) return;
    const k = deviceFactor();
    cam.cx -= (dxCss * k) / cam.scale;
    cam.cy += (dyCss * k) / cam.scale;
    invalidate();
    ensureCoverage();
  }

  function applyCamera() {
    if (!glued || disposed) return false;
    refreshCanvasSize();
    wasm.set_camera(cam.cx, cam.cy, cam.scale, canvas.width, canvas.height);
    wasm.render();
    renders += 1;
    // 标签按同一份相机换算，跟随平移/缩放（测量线/十字由 wasm 在 render 里画）。
    if (measureState.labels.length) syncMeasureLabels();
    return true;
  }

  function invalidate() {
    dirty = true;
    if (!raf) raf = requestAnimationFrame(tick);
  }

  /** 首帧已出：收尾（隐藏占位、注册调试句柄、派发 ready）。 */
  function markReady() {
    // 图纸还没装好时（worker 解析阶段）任何输入都会走到 tick/fit，不能把「空场景的首帧」
    // 当成 ready 提前上报，否则加载态会被提前撤掉、外部就绪信号也会说谎。
    if (!sceneReady || ready || disposed) return;
    ready = true;
    status.remove();
    // 新图载入时 wasm 已清空测量：同步移除上一张图残留的标签。
    rebuildMeasureLabels();
    if (coarsePointer) {
      showMeasureTip(
        "触摸端没有 Alt/Option 键：接键盘后按住 Alt 点击两点测距（双指缩放仍可用）。",
        9000
      );
    }
    globalThis.__shiliuCad = api;
    globalThis.__shiliuCadLoad = {
      ...(globalThis.__shiliuCadLoad || {}),
      phase: "ready",
      pct: 100,
    };
    lastOverlayNote = loadInfo.loaded
      ? `${String(loadInfo.kind || "").toUpperCase()} · ${formatBytes(loadInfo.bytes || 0)}`
      : "未装载图纸（等待 __shiliuCadDWG）";
    root.dispatchEvent(new CustomEvent("shiliu-cad-ready", { detail: { ...loadInfo } }));
    try {
      document.dispatchEvent(new CustomEvent("shiliu-cad-ready", { detail: { ...loadInfo } }));
    } catch (_) { /* 非浏览器环境 */ }
  }

  function tick() {
    raf = 0;
    if (disposed || !dirty) return;
    dirty = false;
    applyCamera();
    markReady();
  }

  function fit() {
    const b = parseBounds(wasm.bounds && wasm.bounds());
    if (!b) return false;
    const w = b.maxX - b.minX;
    const h = b.maxY - b.minY;
    if (!(w > 0) || !(h > 0)) return false;
    refreshCanvasSize();
    const scale = Math.min(canvas.width / w, canvas.height / h) * OVERVIEW_MARGIN;
    cam.scale = scale;
    cam.cx = (b.minX + b.maxX) / 2;
    cam.cy = (b.minY + b.maxY) / 2;
    cam.fitScale = scale;
    cam.fitCenter = [cam.cx, cam.cy];
    // 首帧几何就是按这个缩放展开的；放大超过它 2 倍时再要更细的一档。
    if (!detailScale) detailScale = scale;
    if (glued) {
      applyCamera();
      markReady(); // 首帧：applyCamera 已画，这里补 ready 收尾
    } else {
      dirty = true;
    }
    return true;
  }

  function setCamera(cx, cy, scale) {
    if (![cx, cy, scale].every((v) => Number.isFinite(v)) || scale <= 0) return false;
    cam.cx = cx;
    cam.cy = cy;
    cam.scale = clampScale(scale);
    if (glued) {
      applyCamera();
      markReady();
    } else {
      dirty = true;
    }
    return true;
  }

  function getCamera() {
    return {
      center: [cam.cx, cam.cy],
      scale: cam.scale,
      fitScale: cam.fitScale,
      fitCenter: [cam.fitCenter[0], cam.fitCenter[1]],
      viewport: [canvas.width, canvas.height],
    };
  }

  function stats() {
    let base = {};
    if (glued) {
      try {
        base = JSON.parse(wasm.stats() || "{}");
      } catch (_) { /* 保持空对象 */ }
    }
    return {
      ...base,
      version: VERSION,
      theme: themeName0,
      ready,
      loaded: { ...loadInfo },
      load: { ...loadInfo },
      camera: { center: [cam.cx, cam.cy], scale: cam.scale, fitScale: cam.fitScale },
      viewport: { width: canvas.width, height: canvas.height, dpr: viewSize().dpr },
      renders,
      selected: selection.items.length,
      // wasm 的 pickMs 是「最近一次 pick/pick_select」的耗时，纯查询也更新；selection.pickMs 是变化当时的快照
      pickMs: typeof base.pickMs === "number" ? base.pickMs : (selection.ms || 0),
      selection: {
        count: selection.items.length,
        items: selection.items.map((it) => ({ ...it })),
        last: selection.last ? { ...selection.last } : null,
        pickMs: selection.ms,
      },
      note: lastOverlayNote,
    };
  }

  function setTheme(name) {
    if (!THEMES[name]) return false;
    theme = THEMES[name];
    root.style.background = theme.css;
    canvas.style.background = theme.css;
    root.setAttribute("data-theme", name);
    if (glued) {
      wasm.set_background(theme.rgb[0], theme.rgb[1], theme.rgb[2]);
    }
    if (glued && ready) applyCamera();
    return true;
  }

  // ---- 选择（pick + 高亮） ------------------------------------------------

  /** CSS 坐标 → wasm 设备像素坐标后做一次纯查询；不改变选择、不重绘。 */
  function pickAt(clientX, clientY) {
    if (!glued) return null;
    const { mx, my } = unproject(clientX, clientY);
    let raw = "";
    try {
      raw = wasm.pick(mx, my);
    } catch (err) {
      console.warn("cads-mount: pick 失败", err);
      return null;
    }
    if (!raw) return null;
    try {
      return JSON.parse(raw);
    } catch (_) {
      return null;
    }
  }

  /** 把 wasm 侧的选择集与本次 pick 耗时同步到 JS 镜像（stats/onSelect 用）。 */
  function syncSelection(res) {
    let items = [];
    try {
      const parsed = JSON.parse(wasm.selection() || "[]");
      if (Array.isArray(parsed)) items = parsed;
    } catch (_) { /* 保持空集 */ }
    selection.items = items;
    if (res && typeof res.pickMs === "number" && Number.isFinite(res.pickMs)) {
      selection.ms = res.pickMs;
    }
    if (res && res.hit) selection.last = { ...res.hit, pickMs: selection.ms };
  }

  function emitSelect(res, additive) {
    if (typeof selectHandler !== "function") return;
    const hit = res && res.hit ? { ...res.hit } : null;
    try {
      selectHandler(hit, {
        items: selection.items.map((it) => ({ ...it })),
        selected: selection.items.length,
        pickMs: res && typeof res.pickMs === "number" ? res.pickMs : selection.ms,
        additive: !!additive,
      });
    } catch (_) { /* 宿主回调异常不影响交互 */ }
  }

  /**
   * 单击选择主流程：pick → 更新选择 → 高亮重绘（下一帧）→ onSelect。
   * `detail>=2` 是双击的第二下：只回滚第一下造成的选择变化，不重新 pick（双击仍然只 fit）。
   */
  function runPick(clientX, clientY, additive, detail) {
    if (!glued || !ready || disposed) return null;
    if ((detail || 0) >= 2) {
      try {
        wasm.restore_selection();
      } catch (_) { /* ignore */ }
      syncSelection(null);
      invalidate();
      return null;
    }
    const { mx, my } = unproject(clientX, clientY);
    try {
      wasm.snapshot_selection();
    } catch (_) { /* ignore */ }
    let res = null;
    try {
      const raw = wasm.pick_select(mx, my, !!additive);
      res = raw ? JSON.parse(raw) : null;
    } catch (err) {
      console.warn("cads-mount: pick_select 失败", err);
      return null;
    }
    syncSelection(res);
    if (res && res.changed) {
      invalidate();
      emitSelect(res, additive);
    }
    return res;
  }

  function clearSelection() {
    if (!glued) return 0;
    let had = 0;
    try {
      had = wasm.clear_selection();
    } catch (_) { /* ignore */ }
    syncSelection(null);
    if (had) {
      invalidate();
      emitSelect(null, false);
    }
    return had;
  }

  // ---- 测量（Alt 点击；记录/虚线在 wasm，标签/提示在 DOM） ------------------

  function listMeasures() {
    if (!glued) return [];
    try {
      const parsed = JSON.parse(wasm.measure_list() || "[]");
      return Array.isArray(parsed) ? parsed : [];
    } catch (_) {
      return [];
    }
  }

  function hideMeasureTip() {
    if (measureTipTimer) {
      clearTimeout(measureTipTimer);
      measureTipTimer = 0;
    }
    measureTip.style.display = "none";
  }

  function showMeasureTip(text, holdMs) {
    measureTip.textContent = text;
    measureTip.style.display = "block";
    if (measureTipTimer) {
      clearTimeout(measureTipTimer);
      measureTipTimer = 0;
    }
    if (holdMs > 0) {
      measureTipTimer = setTimeout(() => {
        measureTipTimer = 0;
        measureTip.style.display = "none";
      }, holdMs);
    }
  }

  /** 建/复用/删除数值标签节点；位置统一由 syncMeasureLabels 更新。 */
  function rebuildMeasureLabels() {
    const list = listMeasures();
    measureState.count = list.length;
    while (measureState.labels.length > list.length) {
      const item = measureState.labels.pop();
      item.el.remove();
    }
    while (measureState.labels.length < list.length) {
      const el = document.createElement("div");
      el.className = "shiliu-measure-label";
      el.style.cssText =
        "position:absolute;left:0;top:0;display:none;pointer-events:none;white-space:nowrap;" +
        "padding:1px 5px;border-radius:3px;border:1px solid rgba(255,58,217,.55);" +
        "background:rgba(12,12,14,.8);color:#ff6be0;transform:translate(-50%,-130%);" +
        'font:11px/1.35 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;' +
        "letter-spacing:.01em;will-change:transform;";
      const dist = document.createElement("span");
      dist.className = "dist";
      const ang = document.createElement("span");
      ang.className = "ang";
      ang.style.cssText = "margin-left:6px;opacity:.9;";
      el.append(dist, ang);
      measureLayer.appendChild(el);
      measureState.labels.push({ el, dist, ang });
    }
    for (let i = 0; i < list.length; i++) {
      measureState.labels[i].dist.textContent = formatDistance(list[i].dist);
      measureState.labels[i].ang.textContent = formatAngle(list[i].angle);
    }
    syncMeasureLabels(list);
    return list;
  }

  /** 世界坐标 → 设备像素后用 CSS px 定位；屏幕长度 <2 设备像素或出屏则隐藏。 */
  function syncMeasureLabels(list) {
    if (!measureState.labels.length) return;
    const items = list || listMeasures();
    const W = canvas.width;
    const H = canvas.height;
    const k = deviceFactor();
    const scale = cam.scale;
    if (!(scale > 0) || !Number.isFinite(scale)) {
      for (const item of measureState.labels) item.el.style.display = "none";
      return;
    }
    for (let i = 0; i < measureState.labels.length; i++) {
      const item = measureState.labels[i];
      const m = items[i];
      if (!m) {
        item.el.style.display = "none";
        continue;
      }
      const lenDev = Math.hypot((m.b[0] - m.a[0]) * scale, (m.b[1] - m.a[1]) * scale);
      if (!(lenDev >= MEASURE_MIN_PX)) {
        item.el.style.display = "none";
        continue;
      }
      const adx = (m.a[0] - cam.cx) * scale + W / 2;
      const ady = -(m.a[1] - cam.cy) * scale + H / 2;
      const bdx = (m.b[0] - cam.cx) * scale + W / 2;
      const bdy = -(m.b[1] - cam.cy) * scale + H / 2;
      const midX = (adx + bdx) / 2;
      const midY = (ady + bdy) / 2;
      if (midX < -120 || midX > W + 120 || midY < -60 || midY > H + 60) {
        item.el.style.display = "none";
        continue;
      }
      item.el.style.display = "block";
      item.el.style.left = `${midX / k}px`;
      item.el.style.top = `${midY / k}px`;
    }
  }

  /** 把 wasm 的测量返回同步到镜像/标签/提示层。 */
  function applyMeasureResult(res) {
    if (!res || res.error) return;
    measureState.mode = !!res.mode;
    measureState.pending = !!res.pending;
    measureState.count = Number(res.count) || 0;
    measureLastAt = performance.now();
    rebuildMeasureLabels();
    if (res.last) {
      showMeasureTip(
        `测量 ${formatDistance(res.last.dist)} · ${formatAngle(res.last.angle)} · 再 Alt 点击开始下一条 · Esc 清除`,
        MEASURE_TIP_MS
      );
    } else if (res.pending) {
      showMeasureTip("第 1 点已落 · 再按住 Alt 点击第 2 点测距 · Esc 取消", 0);
    }
    invalidate();
  }

  function measureBegin() {
    if (!glued || !ready || disposed) return null;
    try {
      const res = JSON.parse(wasm.measure_begin() || "{}");
      measureState.mode = !!res.mode;
      invalidate();
      return res;
    } catch (err) {
      console.warn("cads-mount: measure_begin 失败", err);
      return null;
    }
  }

  /** Alt 点击落点：第一次落 A、第二次落 B 并完成一条、第三次开始新的一条。 */
  function measureAt(clientX, clientY) {
    if (!glued || !ready || disposed) return null;
    const { mx, my } = unproject(clientX, clientY);
    try {
      if (!measureState.mode) wasm.measure_begin();
      const res = JSON.parse(wasm.measure_add(mx, my) || "{}");
      if (res && res.error) {
        console.warn("cads-mount: measure_add 失败", res.error);
        return null;
      }
      applyMeasureResult(res);
      return res;
    } catch (err) {
      console.warn("cads-mount: measure_add 失败", err);
      return null;
    }
  }

  /** Esc：清空全部测量并退出测量模式；返回是否真的有东西被清掉。 */
  function cancelMeasure() {
    if (!glued || disposed) return false;
    const had = measureState.count > 0 || measureState.pending || measureState.mode;
    try {
      wasm.measure_cancel();
    } catch (_) { /* ignore */ }
    measureState.mode = false;
    measureState.pending = false;
    measureState.count = 0;
    hideMeasureTip();
    if (measureState.labels.length) rebuildMeasureLabels();
    if (had) invalidate();
    return had;
  }

  // ---- 交互 --------------------------------------------------------------

  function pinchState(a, b) {
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    return { dist: Math.hypot(dx, dy), cx: (a.x + b.x) / 2, cy: (a.y + b.y) / 2 };
  }

  function onPointerDown(ev) {
    if (disposed) return;
    if (ev.pointerType === "mouse" && ev.button !== 0) return;
    try {
      canvas.setPointerCapture(ev.pointerId);
    } catch (_) { /* 某些合成事件没有可捕获的指针 */ }
    pointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
    downs.set(ev.pointerId, {
      x: ev.clientX,
      y: ev.clientY,
      t: performance.now(),
      moved: false,
      detail: ev.detail || 0,
      // pointerup 的 altKey 在部分浏览器里不稳定，按下时先记一份。
      alt: !!ev.altKey,
    });
    if (pointers.size === 1) {
      gesture.mode = "drag";
      gesture.tapSuppressed = false; // 单指新手势：允许点击
      gesture.last = { x: ev.clientX, y: ev.clientY };
      canvas.style.cursor = "grabbing";
    } else if (pointers.size === 2) {
      const [a, b] = [...pointers.values()];
      gesture.mode = "pinch";
      gesture.pinch = pinchState(a, b);
      gesture.tapSuppressed = true; // 捏合/双指拖动不产生点击
    }
  }

  function onPointerMove(ev) {
    if (!pointers.has(ev.pointerId)) return;
    pointers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY });
    const down = downs.get(ev.pointerId);
    if (down && !down.moved && Math.hypot(ev.clientX - down.x, ev.clientY - down.y) > TAP_SLOP_PX) {
      down.moved = true;
    }
    if (gesture.mode === "drag" && pointers.size === 1) {
      panByCss(ev.clientX - gesture.last.x, ev.clientY - gesture.last.y);
      gesture.last = { x: ev.clientX, y: ev.clientY };
    } else if (gesture.mode === "pinch" && pointers.size === 2 && gesture.pinch) {
      const [a, b] = [...pointers.values()];
      const now = pinchState(a, b);
      const prev = gesture.pinch;
      if (prev.dist > 0 && now.dist > 0) {
        const { wx, wy, W, H } = unproject(prev.cx, prev.cy);
        const next = clampScale(cam.scale * (now.dist / prev.dist));
        const k = deviceFactor();
        const mx = (now.cx - canvas.getBoundingClientRect().left) * k;
        const my = (now.cy - canvas.getBoundingClientRect().top) * k;
        cam.scale = next;
        cam.cx = wx - (mx - W / 2) / next;
        cam.cy = wy + (my - H / 2) / next;
        invalidate();
      }
      gesture.pinch = now;
    }
  }

  function endPointer(ev) {
    if (!pointers.has(ev.pointerId)) return;
    const down = downs.get(ev.pointerId);
    downs.delete(ev.pointerId);
    // 点击 = 单指/单键按下后未拖动、未参与捏合、且时长够短
    const isTap =
      !!down &&
      !down.moved &&
      !gesture.tapSuppressed &&
      pointers.size === 1 &&
      performance.now() - down.t <= TAP_MAX_MS;
    pointers.delete(ev.pointerId);
    if (pointers.size === 1) {
      const [only] = [...pointers.values()];
      gesture.mode = "drag";
      gesture.last = { x: only.x, y: only.y };
      gesture.pinch = null;
    } else if (pointers.size === 0) {
      gesture.mode = "none";
      gesture.pinch = null;
      gesture.tapSuppressed = false;
      canvas.style.cursor = "grab";
    }
    if (isTap) {
      const now = performance.now();
      // Alt/Option+点击是测量手势：不进入 pick，避免测量时误改选择高亮。
      if (ev.altKey || down.alt) {
        lastTap.t = 0; // 不参与双击判定，也不让随后的 dblclick 触发 fit
        measureAt(down.x, down.y);
        return;
      }
      const isSecond =
        now - lastTap.t <= DOUBLE_CLICK_MS &&
        Math.hypot(down.x - lastTap.x, down.y - lastTap.y) <= TAP_SLOP_PX * 2;
      lastTap.t = now;
      lastTap.x = down.x;
      lastTap.y = down.y;
      const detail = Math.max(down.detail || 0, ev.detail || 0, isSecond ? 2 : 1);
      runPick(down.x, down.y, !!(ev.shiftKey || ev.metaKey), detail);
    }
  }

  function onWheel(ev) {
    ev.preventDefault();
    let dy = ev.deltaY;
    if (ev.deltaMode === 1) dy *= 16;
    else if (ev.deltaMode === 2) dy *= canvas.height;
    zoomAt(ev.clientX, ev.clientY, Math.exp(-dy * WHEEL_ZOOM_SPEED));
  }

  function onDblClick(ev) {
    ev.preventDefault();
    // 测量手势两下 Alt+点击可能合成 dblclick：只吞掉，不 fit（否则刚测完就跳相机）。
    if (ev.altKey || performance.now() - measureLastAt < 500) return;
    // 双击只负责 fit；第二下点击造成的选择变化已在 runPick 里回滚
    fit();
  }

  function onKeyDown(ev) {
    if (disposed || !ready) return;
    if (ev.key === "Alt") {
      canvas.style.cursor = "crosshair";
      return;
    }
    if (ev.key !== "Escape" && ev.key !== "Esc") return;
    const hadSelection = clearSelection() > 0;
    const hadMeasure = cancelMeasure();
    if (hadSelection || hadMeasure) ev.preventDefault();
  }

  function onKeyUp(ev) {
    if (ev.key !== "Alt" || disposed) return;
    canvas.style.cursor = gesture.mode === "drag" ? "grabbing" : "grab";
  }

  function onContextMenu(ev) {
    ev.preventDefault();
  }

  const listeners = [
    [canvas, "pointerdown", onPointerDown, { passive: true }],
    [canvas, "pointermove", onPointerMove, { passive: true }],
    [canvas, "pointerup", endPointer, { passive: true }],
    [canvas, "pointercancel", endPointer, { passive: true }],
    [canvas, "wheel", onWheel, { passive: false }],
    [canvas, "dblclick", onDblClick, { passive: false }],
    [canvas, "contextmenu", onContextMenu, { passive: false }],
    [window, "keydown", onKeyDown, { passive: false }],
    [window, "keyup", onKeyUp, { passive: true }],
  ];
  for (const [target, type, fn, opt] of listeners) target.addEventListener(type, fn, opt);

  let ro = null;
  if (typeof ResizeObserver === "function") {
    ro = new ResizeObserver(() => {
      if (refreshCanvasSize()) invalidate();
    });
    ro.observe(root);
  }
  const onWindowResize = () => {
    if (refreshCanvasSize()) invalidate();
  };
  window.addEventListener("resize", onWindowResize);

  // ---- 装载 --------------------------------------------------------------

  /** 更新加载态文案 + 全局进度（同时回调宿主传入的 onProgress）。 */
  function setLoadProgress(phase, pct, elapsedMs) {
    const label = PHASE_LABEL[phase] || phase || "";
    if (label) {
      status.textContent =
        typeof pct === "number" && pct >= 100
          ? `十六 CAD · ${label}`
          : `十六 CAD · ${label}${typeof pct === "number" && pct > 0 ? ` ${Math.round(pct)}%` : "…"}`;
    }
    globalThis.__shiliuCadLoad = {
      phase: phase || "",
      pct: typeof pct === "number" ? pct : 0,
      elapsedMs: Math.round(elapsedMs || 0),
      worker: !workerUnavailable,
    };
    if (typeof options.onProgress === "function") {
      try {
        options.onProgress({ phase, pct, elapsedMs });
      } catch (_) { /* 宿主回调异常不影响加载 */ }
    }
  }

  function resolveSamples() {
    // 优先 config.src；"user:" 走插件文件接口（视图页正常会先灌 __shiliuCadDWG，这里只是兜底）
    // 都没给就退回 dist 自带的内置示例 sample.dwg（与 manifest.json 的 sample 字段一致）。
    const src = config.src || config.sample || "sample.dwg";
    if (typeof src !== "string" || !src) return null;
    if (src.startsWith("user:")) {
      return { url: `/shiliu-cad/file?src=${encodeURIComponent(src)}`, label: src };
    }
    return { url: new URL(src, new URL(".", new URL(base || location.href, location.href))).href, label: src };
  }

  /**
   * 缓存命中后，后台把 worker 场景补起来：首帧已经用缓存里的几何显示了，
   * 这里只是让后续放大能按新缩放重算。失败不影响已经显示的图。
   */
  function scheduleRebuild(bytes, info) {
    if (!bytes || !bytes.byteLength) return;
    const copy = bytes.slice();
    setTimeout(() => {
      refreshCanvasSize();
      parseDwgInWorker(copy, wasmModuleUrl, () => {}, [canvas.width, canvas.height])
        .then((parsed) => {
          detailWorker = parsed.worker || null;
          detailScale = cam.scale;
        })
        .catch(() => {});
    }, 1200);
  }

  /**
   * DWG 走 worker：解码/展开/分块/打包全在 worker，主线程只收分块包并上传 GPU。
   * worker 不可用（老内核/CSP/初始化失败）时回退主线程同步解析，并记 fallbackReason。
   */
  async function loadDwgBytes(bytes, info) {
    const t0 = performance.now();
    if (!workerUnavailable) {
      const tKey = performance.now();
      const cacheKey = packCacheKey(bytes);
      const keyMs = performance.now() - tKey;
      // 命中缓存：整条解析流水线都不用跑，直接把上次的分块包装进 GPU。
      const tRead = performance.now();
      const cached = await readPackCache(cacheKey);
      const readMs = performance.now() - tRead;
      if (cached) {
        setLoadProgress("upload", 90, performance.now() - t0);
        const tc = performance.now();
        wasm.load_pack(cached.pack, cached.meta);
        keepPack(cached.pack, cached.meta);
        const cachedUploadMs = performance.now() - tc;
        console.info(
          `cads-mount: 命中解析缓存，装载 ${(cached.pack.length / 1048576).toFixed(1)}MB 用时 ${cachedUploadMs.toFixed(0)}ms`
            + `（key ${keyMs.toFixed(1)}ms / 读盘 ${readMs.toFixed(0)}ms）`,
        );
        setLoadProgress("done", 100, performance.now() - t0);
        // 缓存里只有一档精度；放大超过它时仍需 worker 重算，所以后台把场景补起来。
        detailWorker = null;
        detailScale = 0;
        scheduleRebuild(bytes, info);
        return {
          ...info,
          worker: true,
          cached: true,
          packBytes: cached.pack.length,
          parse: cached.meta,
          uploadMs: round1(cachedUploadMs),
        };
      }
      try {
        setLoadProgress("start", 1, 0);
        // 视口像素尺寸：worker 用它按「整图适配视口」算曲线细分容差，
        // 首帧的弦高误差就能压到 ~0.35px，而不是按全图对角线粗估。
        refreshCanvasSize();
        const viewport = [canvas.width, canvas.height];
        const parsed = await parseDwgInWorker(
          bytes,
          wasmModuleUrl,
          (p) => setLoadProgress(p.phase, p.pct, p.elapsedMs),
          viewport,
        );
        const tUpload = performance.now();
        setLoadProgress("upload", 97, performance.now() - t0);
        wasm.load_pack(parsed.pack, parsed.meta);
        keepPack(parsed.pack, parsed.meta);
        const uploadMs = performance.now() - tUpload;
        setLoadProgress("done", 100, performance.now() - t0);
        detailWorker = parsed.worker || null;
        detailScale = 0; // 由随后的 fit() 填成实际首帧缩放
        // 写缓存不阻塞首帧：失败（配额/并发）只影响下次是否还要重新解析。
        writePackCache(cacheKey, parsed.pack, parsed.meta).catch(() => {});
        return {
          ...info,
          worker: true,
          workerMs: round1(parsed.meta.workerMs || parsed.workerMs),
          parse: parsed.meta,
          uploadMs: round1(uploadMs),
        };
      } catch (err) {
        workerUnavailable = true;
        console.warn("cads-mount: worker 解析失败，回退主线程同步解析", err);
        // 主线程这份字节没被转移（parseDwgInWorker 发的是拷贝），直接用它走同步路径；
        // 只有字节确实空了才退回重新 fetch（正常不会走到）。
        if (!bytes || bytes.byteLength === 0) {
          const src = resolveSamples();
          if (!src) throw err;
          bytes = await fetchBytes(src.url);
        }
      }
    }
    const tSync = performance.now();
    setLoadProgress("sync", 0, 0);
    wasm.load_dwg(bytes);
    const syncMs = round1(performance.now() - tSync);
    setLoadProgress("done", 100, syncMs);
    return {
      ...info,
      worker: false,
      fallbackReason: workerUnavailable ? "worker-unavailable" : "",
      uploadMs: syncMs,
    };
  }

  async function loadDrawing() {
    const startedAt = performance.now();
    let bytes = null;
    let name = "";
    let origin = "";
    const injected = globalThis.__shiliuCadDWG;
    if (injected && injected.data != null) {
      bytes = toBytes(injected.data);
      if (!bytes || bytes.length === 0) bytes = null;
      name = injected.name || "";
      origin = "globalThis.__shiliuCadDWG";
    }
    if (!bytes) {
      const src = resolveSamples();
      if (!src) return { loaded: false, reason: "no-source" };
      bytes = await fetchBytes(src.url);
      name = src.label;
      origin = src.url;
    }
    const fetchMs = round1(performance.now() - startedAt);
    const kind = sniffKind(bytes);
    if (kind === "dwg") {
      const done = await loadDwgBytes(bytes, {
        loaded: true,
        kind,
        bytes: bytes.length,
        name,
        origin,
        fetchMs,
      });
      done.totalMs = round1(performance.now() - startedAt);
      return done;
    }
    if (kind === "cads") {
      const t = performance.now();
      wasm.load(bytes);
      setLoadProgress("done", 100, performance.now() - t);
      return {
        loaded: true,
        kind,
        bytes: bytes.length,
        name,
        origin,
        fetchMs,
        worker: false,
        uploadMs: round1(performance.now() - t),
        totalMs: round1(performance.now() - startedAt),
      };
    }
    throw new Error(
      `无法识别的图纸格式（${name || origin}，${bytes.length} 字节；支持 DWG/AC10xx 与 .cads）`,
    );
  }

  try {
    const wasmUrl = new URL(config.wasm || "cads_web_bg.wasm", import.meta.url);
    wasmModuleUrl = wasmUrl.href;
    console.log("cads-mount: wasm init start");
    await initCadsWasm({ module_or_path: wasmUrl });
    console.log("cads-mount: wasm ready");
    refreshCanvasSize();
    // 调试/验收：?shiliu-cad-backend=webgl 强制回退后端（正式视图不带该参数，走 manifest.json 的 auto）。
    let forcedBackend = null;
    try {
      forcedBackend = new URLSearchParams(globalThis.location?.search || "").get("shiliu-cad-backend");
    } catch (_) { /* 非浏览器环境 */ }
    const backend = forcedBackend || (typeof config.backend === "string" ? config.backend : "auto");
    // init_backend 才创建 renderer；set_background/load/set_camera 都必须在其后
    console.log("cads-mount: init_backend start");
    await wasm.init_backend(id, backend);
    console.log("cads-mount: init_backend done");
    wasm.set_background(theme.rgb[0], theme.rgb[1], theme.rgb[2]);
    glued = true;

    loadInfo = await loadDrawing();
    sceneReady = true;
    if (loadInfo.loaded) {
      if (!fit()) {
        // 图纸没有有效 bounds：至少按 1:1 出一帧，方便排查
        cam.cx = 0;
        cam.cy = 0;
        cam.scale = 1;
        applyCamera();
      }
    } else {
      cam.cx = 0;
      cam.cy = 0;
      cam.scale = 1;
      applyCamera();
    }
    markReady();
    return api;
  } catch (err) {
    globalThis.__shiliuCadError = String(err && err.stack ? err.stack : err);
    try {
      dispose();
    } catch (_) { /* 清理失败不掩盖原始错误 */ }
    throw err;
  }

  // ---- 销毁 --------------------------------------------------------------

  function dispose() {
    if (disposed) return;
    disposed = true;
    if (activeWorker) {
      try {
        activeWorker.terminate();
      } catch (_) { /* ignore */ }
      activeWorker = null;
    }
    if (raf) cancelAnimationFrame(raf);
    raf = 0;
    if (measureTipTimer) {
      clearTimeout(measureTipTimer);
      measureTipTimer = 0;
    }
    for (const [target, type, fn, opt] of listeners) {
      try {
        target.removeEventListener(type, fn, opt);
      } catch (_) { /* ignore */ }
    }
    if (ro) ro.disconnect();
    window.removeEventListener("resize", onWindowResize);
    for (const child of Array.from(root.children)) {
      if (!preexisting.has(child)) child.remove();
    }
    root.style.position = rootStyleBefore.position;
    root.style.overflow = rootStyleBefore.overflow;
    root.style.background = rootStyleBefore.background;
    root.style.userSelect = rootStyleBefore.userSelect;
    if (globalThis.__shiliuCad === api) delete globalThis.__shiliuCad;
  }
}
