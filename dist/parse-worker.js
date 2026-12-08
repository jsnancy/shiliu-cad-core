/*
 * parse-worker.js —— DWG「解码 + 展开 + 分块」的 module worker（十六 CAD 插件核）
 *
 * 主线程把原始 DWG 字节 transfer 过来，这里加载同一份 cads_web wasm，按
 * decode → expand → texts → fills → chunks → pack 分阶段调用（每步回报进度），
 * 最后把分块包（CADP，自定义的按块连续布局）transfer 回主线程；主线程只做
 * 「一次 write_buffer 上传 GPU + 文字/填充解码」，不再跑 DWG 解析，所以大图
 * 打开时主线程不再出现 ~1s 的长任务。
 *
 * 协议（与 mount.js 的 parseDwgInWorker 配对）：
 *   ← { type: "parse", dwg: ArrayBuffer, wasmUrl: string }
 *   → { type: "progress", phase, pct, ms }
 *   → { type: "done", pack: ArrayBuffer, meta: {...} }
 *   → { type: "error", code, message }
 *
 * 错误码：WASM_INIT（worker 内 wasm 初始化失败）/ DECODE / EXPAND / CHUNKS / PARSE。
 */
import initCadsWasm, * as wasm from "./cads_web.js";

/** 每阶段结束时的进度百分比（按 D/ES 实测耗时权重给个粗口径，只用于加载态）。 */
const PHASE_PCT = {
  decode: 12,
  expand: 55,
  texts: 64,
  fills: 70,
  chunks: 82,
  pack: 94,
};

let initPromise = null;

function ensureWasm(wasmUrl) {
  if (!initPromise) {
    // wasm-bindgen 0.2.130：推荐传对象形式（旧的位置参数会打印弃用警告）。
    initPromise = initCadsWasm({ module_or_path: wasmUrl });
  }
  return initPromise;
}

function post(msg, transfer) {
  if (transfer && transfer.length) self.postMessage(msg, transfer);
  else self.postMessage(msg);
}

function phaseErrorCode(message) {
  if (/解码失败/.test(message)) return "DECODE";
  if (/可渲染的几何/.test(message)) return "EXPAND";
  if (/分块/.test(message)) return "CHUNKS";
  return "PARSE";
}

// 放大后按新的屏幕缩放重新展开：复用已解码的场景，只重跑
// expand → texts → fills → chunks → pack，比重新解压 DWG 便宜一个数量级。
async function doReexpand(msg) {
  const scale = typeof msg.scale === "number" && msg.scale > 0 ? msg.scale : undefined;
  try {
    wasm.parse_dwg_expand(scale);
    wasm.parse_dwg_texts();
    wasm.parse_dwg_fills();
    wasm.parse_dwg_chunks();
    const { pack, meta } = wasm.parse_dwg_pack();
    post({ type: "repack", pack: pack.buffer, meta, scale }, [pack.buffer]);
  } catch (err) {
    post({ type: "error", code: "REEXPAND", message: `重新展开失败：${(err && err.message) || err}` });
  }
}

self.onmessage = async (event) => {
  const msg = event.data || {};
  if (msg.type === "reexpand") {
    await doReexpand(msg);
    return;
  }
  if (msg.type !== "parse") return;
  const { dwg, wasmUrl } = msg;
  // 视口尺寸（设备像素）：首帧据此按「整图适配视口」算屏幕空间容差。
  const vp = Array.isArray(msg.viewport) && msg.viewport.length >= 2 ? msg.viewport : null;
  const vw = vp && typeof vp[0] === "number" && vp[0] > 0 ? vp[0] : undefined;
  const vh = vp && typeof vp[1] === "number" && vp[1] > 0 ? vp[1] : undefined;

  try {
    await ensureWasm(wasmUrl);
  } catch (err) {
    post({
      type: "error",
      code: "WASM_INIT",
      message: `worker wasm 初始化失败：${(err && err.message) || err}`,
    });
    return;
  }

  const startedAt = performance.now();
  let phase = "decode";
  try {
    // 1. 解码：main 侧原始字节已经 transfer 过来，这里拷进 wasm 堆后即释放 JS 侧。
    let t = performance.now();
    wasm.parse_dwg_begin(new Uint8Array(dwg));
    post({ type: "progress", phase: "decode", pct: PHASE_PCT.decode, ms: performance.now() - t });

    // 2. 展开成段：带视口缩放时按屏幕空间容差细分（放大后曲线才够细）。
    phase = "expand";
    t = performance.now();
    wasm.parse_dwg_expand(undefined, vw, vh);
    post({ type: "progress", phase: "expand", pct: PHASE_PCT.expand, ms: performance.now() - t });

    // 3. 文字层 / 4. 填充层
    phase = "texts";
    t = performance.now();
    wasm.parse_dwg_texts();
    post({ type: "progress", phase: "texts", pct: PHASE_PCT.texts, ms: performance.now() - t });

    phase = "fills";
    t = performance.now();
    wasm.parse_dwg_fills();
    post({ type: "progress", phase: "fills", pct: PHASE_PCT.fills, ms: performance.now() - t });

    // 5. 分块 + 头部（core 分位窗口也在这里算，主线程不再做 6.8M 值排序）
    phase = "chunks";
    t = performance.now();
    wasm.parse_dwg_chunks();
    post({ type: "progress", phase: "chunks", pct: PHASE_PCT.chunks, ms: performance.now() - t });

    // 6. 打包：段/文字/填充按块连续拼成一份可转移字节
    phase = "pack";
    t = performance.now();
    const { pack, meta } = wasm.parse_dwg_pack();
    post({ type: "progress", phase: "pack", pct: PHASE_PCT.pack, ms: performance.now() - t });

    if (!meta) throw new Error("worker 分块包缺少元数据");
    meta.workerMs = performance.now() - startedAt;
    post(
      { type: "done", pack: pack.buffer, meta },
      [pack.buffer],
    );
  } catch (err) {
    const message = String((err && err.message) || err);
    post({ type: "error", code: phaseErrorCode(message), phase, message });
  }
};
