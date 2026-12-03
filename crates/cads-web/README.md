# cads-web — .cads / DWG 直解渲染进浏览器（wasm + wgpu）

把 `crates/cads-gpu` 的渲染内核（WGSL、相机公式、24B `Seg` 记录）搬进 wasm，用 wgpu 的
WebGPU 后端渲染，WebGL2 兜底。输入层有两种：`.cads` 字节直读，或 **DWG 原始字节在 wasm 里
直接解析**（`dwg-rs` 编译进 wasm，不经宿主机转码）。DWG 的**解码 / 展开 / 分块在 module worker 里跑**
（`parse-worker.js`），主线程只收一份按块排好的字节包、做一次 GPU 上传，所以打开大图不再冻结页面；
同步版 `load_dwg` 保留给 `test.html` 与 worker 不可用时的回退。现已覆盖**段层 + 填充层 +
文字层 + 视口剔除**：

- **段层**：24B `Seg` 记录直传 storage buffer，`draw(6 顶点, N 实例)`；线宽 `max(width*scale, 0.75)`。
- **填充层**：实心填充走 CPU 耳切三角化（去重/去共线/拆捏合环，见下），图案填充走
  **GPU 解析式 45° 线**（每个 fill 只出三角形，片元里按世界锚定的相位算覆盖），不再逐帧生成
  CPU 图案线（native 视口剔除后仍需 4.7–5.9 ms/帧、全量 10.3 ms/153k 线，wasm 会直接破 16.7 ms 预算）。
- **文字层**：叠加一层同尺寸 `<canvas>`（`pointer-events:none`），用 Canvas2D 按同一相机变换
  写文字（`ctx.font` 走系统字体 PingFang/微软雅黑/Noto）。wasm 读不到字体文件，故不搬 cosmic-text。
- **视口剔除**：CPU 按块 aabb 求可见块，把连通块合并成 run，用 `draw(0..6, start..end)` 的
  instance 区间提交（WebGPU 支持非零 firstInstance；WebGL2 走全量兜底）。

## API（wasm-bindgen，`pkg/cads_web.js`）

| 导出 | 说明 |
| --- | --- |
| `init(canvas_id)` | 建 surface（WebGPU 优先，`navigator.gpu` 不存在时 WebGL2）、管线、绑定组；async |
| `init_backend(canvas_id, "webgpu"\|"webgl2")` | 强制后端（调试/联调用） |
| `load(bytes)` | 解析 .cads，按块 `write_buffer` 上传段 storage buffer（0 拷贝，24B 记录直传） |
| `load_dwg(bytes)` | **同步参考实现**：直接吃 DWG 原始字节，wasm 内 `dwg-rs` 解码 + 展开 + 分块 + 上传，一条链在主线程跑完（`test.html`、worker 不可用时回退） |
| `parse_dwg_begin(bytes)` | worker 分阶段解析第 1 步：解码 DWG，返回 `{dwgBytes, decodeMs, decodeLive, decodePeak}` |
| `parse_dwg_expand()` | 第 2 步：展开成段（`ExpandOptions::default()`），返回 `{expandMs, entities, segments, …峰值}` |
| `parse_dwg_texts()` / `parse_dwg_fills()` | 第 3/4 步：文字层 / 填充层 |
| `parse_dwg_chunks()` | 第 5 步：`build_chunks_ext` + `header_for`（core 分位窗口也在 worker 算） |
| `parse_dwg_pack()` | 第 6 步：把段/文字/填充按块拼成一份可 transfer 的字节包（CADP），返回 `{pack, meta}` 并清掉 worker 侧状态 |
| `load_pack(pack, meta)` | 主线程收包后的一条链：解 CADP → **一次 `write_buffer` 上传全部段** → 文字/填充解码 → 首个可渲染帧（不跑 DWG 解析） |
| `bounds()` | `"minx,miny,maxx,maxy,core_minx,core_miny,core_maxx,core_maxy"` |
| `set_camera(cx, cy, scale, w, h)` | 只改 camera uniform；画布尺寸变化时重配 surface |
| `render()` | 提交一帧，返回 CPU 提交耗时 ms |
| `render_sync()` | 提交 + 1×1 probe copy 回读等 GPU 完成，返回该帧 GPU 完成耗时 ms（仅 WebGPU） |
| `set_cull(bool)` | 开关视口剔除（默认开；WebGL2 无 firstInstance，等同全量） |
| `set_background(r,g,b)` | 清屏色 0..255（暗色 12,12,14 / 浅色 250,250,248），下一帧生效 |
| `pick(x, y)` | 屏幕**设备像素** → 世界坐标，在块 aabb 命中的块内逐段求点到线段距离，取最近且 ≤6px 的段；返回 `{block,seg,world,dist,distPx,color,width}` 的 JSON（未命中空串）。段字节零拷贝直读，同时记录 `pickMs` |
| `pick_select(x, y, additive)` | pick + 改选择：`additive` 累加（点已选中段则取消），上限 64 段；返回 `{hit,selected,changed,pickMs,items}`，`changed` 时只重建高亮缓冲 |
| `selection()` / `clear_selection()` | 读当前选择 JSON / 清空（返回清掉的段数） |
| `snapshot_selection()` / `restore_selection()` | 双击 fit 前快照、第二下恢复，避免双击顺手改掉选择 |
| `stats()` | JSON：后端/段数/文字/填充/剔除/加载耗时/渲染耗时/wasm heap 等 |

`stats()` 选择相关字段：`selected`（选中段数）、`pickMs`（最近一次 pick 的 wasm 耗时）、
`pickCalls`、`pickScanned`（最近一次 pick 扫过的段数）、`pickBlocks`、`pickSrc`
（`cads` / `pack` / `chunks`）、`hlBytes`（高亮缓冲字节）、`hlBuilds`（高亮缓冲重建次数）。

`stats()` 新增字段：`texts`（去重后条数）、`textsDrawn`（本帧实际绘制）、`textMs`、
`fills`（fill 记录数）、`fillTris`（三角数）、`hatchVerts`、`solidVerts`、`cull`、
`visibleSegs`（本帧提交的段数）、`runs`（draw 次数）。

`stats()` 里与输入源有关的字段：`format`（`"cads"` / `"dwg"`）与 `dwg`（仅 DWG 直解时非 null，
给出 `dwgBytes`/`cadsBytes`/`decodeMs`/`expandMs`/`textsMs`/`fillsMs`/`chunksMs`/`writeMs`/`totalMs`/
`segments`/`texts`/`fills`，`totalMs` 是整条链的墙钟）。

`stats().load`（worker 化后新增）：`{loaded, kind, bytes, name, origin, fetchMs, worker, workerMs, parse,
uploadMs, totalMs, fallbackReason?}`。`worker:true` 表示解析在 worker；`parse` 是 worker 各阶段明细
（`decodeMs/expandMs/textsMs/fillsMs/chunksMs/packMs/totalMs` + 各阶段 wasm 内存 live/peak）；
`uploadMs` 是主线程 `load_pack` 的耗时；`totalMs` 是「worker 解析 + 主线程上传」的端到端耗时。

## 构建 / 运行

```bash
export PATH="$HOME/.cargo/bin:$PATH"          # wasm-bindgen 0.2.130 与 Cargo.lock 匹配
./crates/cads-web/build.sh                    # cargo build --release --target wasm32-unknown-unknown -p cads-web
                                              # + wasm-bindgen --target web --out-dir pkg
python3 crates/cads-web/tools/serve.py 8099   # 静态服务（.wasm = application/wasm）
# 浏览器打开 http://127.0.0.1:8099/test.html?file=D&auto=1
# DWG 直解：test.html?file=DWG_D&auto=1（serve.py 的 /shiliu-cad/file?src=<文件名> 端点
# 把 ~/示例文件 暴露成与插件一致的 URL，可用 CADS_WEB_DWG_DIR 覆盖目录）
```

headless 基准 / 截图：

```bash
node crates/cads-web/tools/bench.mjs 'http://127.0.0.1:8099/test.html?file=ES&auto=1' /tmp/wasm/ES 420
# -> /tmp/wasm/ES-initial.png（适配整图）、ES-final.png（60 帧平移后）、ES-result.json
```

`bench.mjs` 只用 CDP（依赖 `ws`），启动 `--headless=new --enable-unsafe-webgpu` 的 Chrome 158，
拍首帧后才放行页面的 60 帧基准（页面用 `window.__START_BENCH` 等信号）。

## 实测（Chrome 158 headless / Apple M5 / 1440×940 / WebGPU）

产物：`cads_web_bg.wasm` 3,561,098 B（gzip 1,096,768 B）+ `cads_web.js` 120,949 B（含 DWG 解析与 GBK 码表）。

| 图 | 段数 | 文件 | GPU 缓冲 | load(rust/js) | wasm heap | CPU 提交 mean/p95 | GPU 完成 mean/p95 | rAF 间隔 mean/p95 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| one.cads | 2 | 152 B | 48 B | 0.3/0.4 ms | 1.4 MB | 0.013/0.10 ms | 0.82/3.10 ms | 16.67/16.70 ms |
| M | 319,465 | 7.8 MB | 7.7 MB | 4.0/4.8 ms | 9.3 MB | 0.015/0.10 ms | 1.39/1.50 ms | 16.67/16.80 ms |
| mid（D 前 215 块） | 1,754,035 | 42.8 MB | 42.1 MB | 23.1/28.2 ms | 44.3 MB | 0.030/0.10 ms | 4.62/4.80 ms | 16.67/16.80 ms |
| D | 3,430,510 | 83.2 MB | 82.3 MB | 33.5/40.2 ms | 84.7 MB | 0.007/0.10 ms | 9.79/10.90 ms | 16.67/16.70 ms |
| ES | 5,009,197 | 120.7 MB | 120.2 MB | 49.8/58.6 ms | 122.2 MB | 0.015/0.10 ms | 13.71/14.30 ms | 16.67/16.80 ms |

- GPU 完成时间 = probe 回读（含整帧渲染）；表中已剔除首帧（首帧 58–766 ms，是管线/着色器首次编译）。
- rAF 恒 16.67 ms ⇒ 段数到 5.0M 仍是 60 fps（ES 单帧 13.7 ms 余量已很薄）。
- wasm heap ≈ 文件字节 + 1.5 MB（按块上传，不重建 `Vec<Seg>`；峰值 = 当前值）。
- JS heap used ≈ 1.6 MB（文件字节在 wasm 线性内存里，不计入 JS heap）。
- WebGL2 兜底：one/M 正常；D 能渲染但 rAF mean 25.0 ms（p95 16.8 ms，首帧 283 ms 尖峰），
  wasm heap 167 MB（需要展开成 vertex buffer），只作兜底。

## 与 native 对比（cads-gpu，Apple M5 Metal，`--no-text`）

| | D（3.43M 段） | ES（5.0M 段） |
| --- | ---: | ---: |
| native pan（CPU 提交）mean/p95 | 9.55/10.15 ms | 14.12/15.36 ms |
| native gpu(enc+wait) | 9.58 ms（wait 恒 0） | 14.24 ms（wait 恒 0） |
| wasm CPU 提交 mean | 0.007 ms | 0.015 ms |
| wasm GPU 完成 mean/p95 | 9.79/10.90 ms | 13.71/14.30 ms |
| native 加载 | 18.2 ms | 25.2 ms |
| wasm 加载（rust+JS） | 40.2 ms | 58.6 ms |

- 逐帧墙钟：native 9.6/14.1 ms vs wasm 9.8/13.7 ms ⇒ **基本 1:1（0.98× / 1.03×）**。
- 但瓶颈不同：native 的 9.6/14.1 ms 全在 CPU（wgpu-core 对 3.4M/5.0M 实例做校验，`wait_avg=0`
  说明 GPU 早就在编码期间画完了）；wasm 里 `render()` 只花 0.007–0.03 ms，编码在浏览器进程，
  墙钟由 GPU 决定。⇒ 想再快，两边都要减实例数（视口剔除/合批），而不是换后端。


## 阶段二实测（文字层 / 填充层 / 视口剔除）

`tools/bench.mjs` 的 60 帧平移 + 40 帧 `render_sync`，数字为 GPU 完成耗时（probe 回读），
`cull=0` 关剔除做对照。D=3.43M 段、ES=5.01M 段、M=319K 段。

| 相机 | 剔除 | 本帧段数 | draw 次数 | GPU p50/p95 (ms) |
| --- | --- | ---: | ---: | ---: |
| ES 全览（fit） | 开 | 2,793,196 / 5,009,197 | 21 | **8.50 / 10.50** |
| ES 全览（fit） | 关 | 5,009,197 | 1 | 13.80 / 14.60 |
| D 全览（fit） | 开 | 1,790,214 / 3,430,510 | 10 | **7.90 / 12.10** |
| D 全览（fit） | 关 | 3,430,510 | 1 | 10.00 / 10.90 |
| D 放大到详图（scale 2.0） | 开 | 3 / 3,430,510 | 1 | **0.70 / 1.80** |
| D 放大到详图（scale 2.0） | 关 | 3,430,510 | 1 | 9.50 / 11.10 |
| M 全览 | 开 | 138,040 / 319,465 | — | **1.50 / 3.10** |
| M 全览 | 关 | 319,465 | 1 | 1.80 / 3.70 |

- 剔除收益与「可见段占比」强相关：全览 43–56% 可见 ⇒ GPU 时间 −17~−38%；放大到局部（可见率 ~0%）
  从 9.5 ms 降到 0.7 ms（**13.6×**）。rAF 两种都恒 16.7 ms（vsync 上限），收益体现为余量。
- 填充/文字不改变 draw call 数量级：填充固定 2 次 draw（实心 + 图案），与 fill 记录数无关。
- 文字层稳态成本 0.1–0.2 ms/帧（D 全览 253 条可见、图例相机 27–32 条）；**首帧**因字体解析
  约 5 ms，之后走同一 `CanvasRenderingContext2D` 不再重复。
- 视觉对照：`/tmp/wasm2/cmp-text-legend.png`（D 图例表，上 wasm 下 native，位置/字号基本重合）、
  `/tmp/wasm2/cmp-fill-D6.png`（D 详图 45° 填充）、`/tmp/wasm2/cmp-M-zoom.png`、`/tmp/wasm2/cmp-ES-fit.png`。

### 填充层的两处工程处理

1. **多边形预处理**：`.cads` 的图案填充点列常把相邻两点成对写出（`a b b c ...`），直接耳切
   会因退化三元组一个三角形都切不出来（D 图 2491 个图案填充里 2487 个如此）。现先做
   「连续重复点去重 + 去尾点回环 + 迭代去共线点」，再按重复顶点（捏合点）把自接触的边界
   拆成若干简单环，逐环耳切；仍失败的环退到「不检查包含关系」的宽松切口。
   ES/M 的缺失面积 0.005%/0.000%，D 因少量自交边界约 6%（会略空，视觉上仍连续）。
2. **相位锚定**：图案线必须锚在世界原点（native 的 `start = floor(lo/step)*step`），否则每个
   fill 各自相位、相邻填充的斜线错开，放大后就是一片碎短线 + 摩尔纹。wasm 侧把「相对投影
   pv」与「世界锚点 lo」分开传，片元里用 `lo*scale mod step_px` 补相位，既对齐又避开大坐标
   的浮点精度问题。

## DWG 直解：worker 解析 + 主线程上传

同一个 wasm 模块在两个线程里各有一份实例：worker 侧只做「解码 → 展开 → 文字/填充 → 分块 → 打包」，
主线程侧只做「收包 → 段缓冲一次写满 → 文字/填充解码 → 首帧」。两条路径共用 `dwg-rs` 与
`cads` 的分块/头部代码，顺序、块 aabb、块内段顺序完全一致（所以截图逐像素相同）。

```
主线程: DWG 字节（拷贝一份，便于失败回退）──transfer──▶ worker.parse-worker.js
worker: Scene::decode → scene.expand → expand_texts/expand_fills → tess::bounds_of
        → cads::build_chunks_ext(…, GRID_CELLS=64) → header_for（core 窗口）
        → build_pack（CADP：块表 + 段区 + 文字区 + 填充区，按块连续）
        ──transfer(pack)──▶ 主线程 load_pack → 一次 write_buffer 上传段缓冲
                                     → 文字/填充解码 → 首帧
```

`load_dwg(bytes)` 保留为**同步参考实现**（上面整条链在一个调用里跑完，`test.html` 与回退路径用）：

```
DWG 字节 → decode → expand（段）→ expand_texts / expand_fills → bounds_of
        → build_chunks_ext → 主线程逐块 write_buffer 上传 → 首帧
```

CADP 包（`build_pack`）：92B 头（`magic "CADP"`、版本、块数/文字数/填充数、图纸 bounds、core 窗口、
`cell`、段字节数、文字区/填充区偏移、总长）+ 24B/块的分块表（aabb、段区起点、段数）+ 段区（24B/段，
块顺序连续）+ 文字区（32B 记录 + UTF-8 池）+ 填充区（24B 记录 + 点坐标）。段区就是
`bytemuck::cast_slice` 的连续拷贝，主线程拿到后**一次** `write_buffer` 就能建好段缓冲，省掉旧路径在
主线程上对整个 chunks 的两次大拷贝和逐块提交。

展开参数与 native `dwg-rs <file> --tocads`（不带 `--tolerance`）一致：`ExpandOptions::default()`
（模型空间、INSERT 递归展开、1° 弧上限、弦高 diag/2000）。GBK 文本复用 dwg-rs 的 GBK 解码表：
`src/iconv.rs` + `src/gbk.bin` 导出同名 `iconv_open/iconv/iconv_close`（只实现 GBK→UTF-8），
dwg-rs 本身未改。先落 .cads 再复用 `load()` 是刻意为之：段/文字/填充/剔除/timing 与 .cads 输入
走同一条代码，唯一差别只是前面多了解析。

### 载入耗时：主线程同步 vs worker（1440×940 / WebGPU / Apple M5）

主线程同步路径（本次实测，`load_dwg` 一条链全在主线程）：

| 图 | 段/文本/填充 | decode | expand | 分块+core | 合计 `loadMs` | 最长长任务 | 加载期 rAF 帧数 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| D | 3,430,510 / 1,952 / 2,612 | 115 ms | 327 ms | 84 ms + 其余 | **906 ms** | **911 ms** | 5 |
| ES | 5,009,197 / 6,531 / 1,094 | 29 ms | 770 ms | 122 ms + 其余 | **1,361 ms** | **1,365 ms** | 6 |

worker 路径（同一 dist，只换了解析线程；`loadMs` 是主线程 `load_pack` 的阻塞时间）：

| 图 | worker 解析 | 其中 decode/expand/texts/fills/chunks/pack | 主线程 loadMs | 装包+上传 uploadMs | 端到端 totalMs | 首帧 readyAt | 最长长任务 | 加载期 rAF 帧数 |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| D | 865 ms | 119/329/1/1/391/3 ms | **28 ms** | 38 ms | 912 ms | 966 ms | **0–1 条，≤54 ms**（一次上传尖峰） | **54** |
| ES | 1,316 ms | 30/722/3/2/500/4 ms | **26 ms** | 39 ms | 1,374 ms | 1,426 ms | **0–1 条，≤54 ms** | **81** |

- 主线程长任务从 ~0.9–1.4 s 降到 0–1 条 ≤54 ms（`load_pack` 的解包 + 上传 + 首帧提交；多数运行连 50 ms
  阈值都碰不到），加载期 rAF 基本满帧
  （maxGap 17–33 ms，对比同步路径的 900–1350 ms 单帧）。
- 端到端 `totalMs` 与同步路径基本持平（D 912 vs 906 ms，ES 1,374 vs 1,361 ms）：省下来的只是「主线程被占住」
  这件事，解析总量不变；`chunks` 阶段含 `header_for` 的 core 分位窗口（D ~300 ms，原先也在主线程上，只是
  记在别的阶段里），现在一并挪到 worker。
- 加载中派发真实滚轮/拖拽：D 10 个事件、ES 16 个事件被主线程立刻处理（最坏处理延迟 28 ms / 66 ms，
  含 CDP 往返，worker 解析期间页面照常响应）；加载态文案显示 `解码 DWG / 展开几何 / 分块 / 打包 / 上传 GPU + 百分比`，
  `globalThis.__shiliuCadLoad = {phase, pct, elapsedMs, worker}` 供外部观察，图层就绪后才撤掉。

### 帧时间（同一相机，.cads 输入 vs DWG 直解）

| 图 | 相机 | 剔除 | 本帧段数 | draw | .cads GPU p50/p95 | DWG GPU p50/p95 |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| D | 全览 fit | 开 | 1,790,214 / 3,430,510 | 10 | 7.70 / 8.80 ms | 7.70 / 10.30 ms |
| D | 全览 fit | 关 | 3,430,510 | 1 | 9.80 / 10.80 ms | 10.10 / 10.70 ms |
| D | 图例区 scale 2 | 开 | 178,878 | 2 | 1.00 / 1.30 ms | 1.00 / 1.40 ms |
| D | 图例区 scale 2 | 关 | 3,430,510 | 1 | 10.00 / 10.80 ms | 10.00 / 10.90 ms |
| ES | 全览 fit | 开 | 2,793,196 / 5,009,197 | 21 | 8.50 / 9.00 ms | 8.60 / 9.40 ms |
| ES | 全览 fit | 关 | 5,009,197 | 1 | 13.60 / 14.80 ms | 14.20 / 15.10 ms |
| ES | 放大 scale 2 | 开 | 1,739 | 1 | 0.70 / 2.20 ms | 0.70 / 3.80 ms |
| ES | 放大 scale 2 | 关 | 5,009,197 | 1 | 13.30 / 14.30 ms | 13.60 / 14.70 ms |

- 两列重合（≤0.6 ms，噪声内）：DWG 直解没有每帧开销，上传后的 GPU 缓冲、剔除块表、文字/填充层完全相同。
- 剔除收益不变（D 图例区 10×、ES 放大 19×），rAF 全部 16.67 ms（60 fps），每帧 CPU 提交 0.03 ms。

### 文字 / 填充 / 几何一致性

- 同一张 D 图，DWG 直解与 .cads 的段/填充/三角/hatch/solid 完全相同（3,430,510 / 2,612 / 53,248 /
  155,193 / 4,551），全览截图逐像素布局一致：`/tmp/wasm3/dwg-d-initial.png` vs `/tmp/wasm3/cads-d-initial.png`。
- 中文（GBK）正确：`/tmp/wasm3/text-dwg-d-legend-initial.png`（「扶手管 / 立柱 / 下横杆 / 竖杆」、
  「注：1、当护窗栏杆长度达到 5 米及以上时…」）；ES 的「项目负责人 / 建筑 / 结构 / 给排水 / 电气…」
  见 `/tmp/wasm3/text-dwg-es2-initial.png`；整图 `/tmp/wasm3/dwg-es-initial.png`。
- ES 全览文字绘制数 0 是阈值行为（`h*scale < 1.5px` 跳过，与 .cads 路径一致），放大即出现。
- 文本条数 `.cads` 1939 vs DWG 直解 1952（去重后）：`data/AC-02-D_t8.cads` 是早一版 dwg-rs 生成的
  （小 725 B、文本 1939 条），当前 dwg-rs（native 与 wasm 同码）展开 1987 条、浏览器去重 1952 条；
  差异来自 .cads 数据版本，不是内核路径。
- 嵌入契约验证（`mountCAD`，非 test.html）：`/tmp/wasm3/demo-dwg-d-initial.png`，HUD 显示
  `mountCAD ok · webgpu · segs 3430510 · texts 1952 · fills 2612 · load 1195ms · heap 919MB`。

### 内存

- worker 路径（`stats().load.parse.memPeak` 是 worker 侧峰值，主线程峰值在 `stats().dwg.mem.uploadPeak`）：
  D worker 267 MB / 主线程 89 MB，ES worker 316 MB / 主线程 117 MB。峰值出现在「分块 + 包」短暂共存时
  （包 83/120 MB）；没有任何 `.cads` 字节，也没有主线程的第二份 chunks。
- 同步路径（旧口径，`expand → .cads 字节 → Cads` 三份共存）：D 峰值 963 MB，ES 3654 MB（wasm32 4 GB 的 91%）。
  worker 路径把这两份大内存挪出了主线程、且省掉了 `.cads` 序列化，是这次改造的附带收益。
- wasm 线性内存只增不缩，worker 结束后随 `terminate()` 一起释放；主线程那份实例仍常驻（~90–120 MB）。

### 自动验收

```bash
# 帧时间基准（test.html 同步路径 / 嵌入契约页）
node crates/cads-web/tools/bench.mjs 'http://127.0.0.1:8099/test.html?file=DWG_D&auto=1' /tmp/wasm3/DWG_D 300
node crates/cads-web/tools/bench.mjs 'http://127.0.0.1:8099/demo/index.html?file=DWG_D&cx=-35500&cy=228000&scale=0.36' /tmp/wasm3/demo-dwg

# worker 验收：首帧 / longtask / 加载期帧率 / 加载中交互 / 截图
node crates/cads-web/tools/worker-verify.mjs \
  'http://127.0.0.1:8099/shiliu-cad/view?src=user:AC-02-D_t8.dwg&theme=dark' wv-D \
  --out=/tmp/wasm-worker --interact
node crates/cads-web/tools/worker-verify.mjs \
  'http://127.0.0.1:8099/shiliu-cad/view?src=user:AC-02-ES_t8.dwg&theme=dark' wv-ES \
  --out=/tmp/wasm-worker --interact

# 8 图整表验收（每张截图 + JSON + summary.json）
crates/cads-web/tools/worker-batch.sh          # 或 tools/worker-batch.sh [BASE_URL] [OUT_DIR]
```

`worker-verify.mjs` 的判据：`globalThis.__shiliuCad` 出现即 ready；`stats().load.worker === true`；
主线程最长长任务 < 120 ms（超过说明解析还在主线程）；加载窗口内 rAF ≥ 10 帧、真实输入事件 ≥ 1 个被处理。
D 图首帧截图为 `/tmp/wasm-worker/D.png`，与旧基线 `/tmp/preview/view-dark-initial.png` 逐像素相同
（1440×940，max channel diff = 0）。逐像素比可用仓库内的脚本：

```bash
crates/cads-web/tools/shot-diff.py /tmp/wasm-worker/D.png /tmp/preview/view-dark-initial.png
# 尺寸 (1440, 940)  阈值>8 的差异像素 0.0000%  平均差 0.000  最大差 0
```

`?file=DWG_D|DWG_ES` 走 serve.py 的 `/shiliu-cad/file?src=…`；`test.html` 按魔数（`CADS` / `AC10xx`）
自动选 `load` / `load_dwg`。

## 嵌入契约（demo/dist/index.js）

`demo/dist/index.js` 导出 `mountCAD(el, { src, theme, lang, onReady })`，供 `/shiliu-cad/view`
的 iframe 使用（不改 DSH 插件）。`src` 就是 `/shiliu-cad/file?src=...` 返回的**图纸原始字节**的 URL：

```js
const cad = await mountCAD(document.getElementById('host'), {
  src: '/shiliu-cad/file?src=user:AC-02-D_t8.dwg',
  theme: 'dark',                    // dark | light（只切清屏色）
  lang: 'zh',
  onReady: ({ ok, stats, error }) => {},
});
cad.fit(); cad.setCamera(cx, cy, scale); cad.stats(); cad.dispose();
```

现状：`src` 吃 `.cads` 或 DWG 原始字节——按魔数自动分派（`CADS` → `load`，`AC10xx` → `load_dwg`），
DWG 不再需要宿主预转码，`E_DWG_UNSUPPORTED` 只在 DXF（以及宿主注入的 `decode()` 主动拒绝）时抛出。
`options.decode` 可以是函数（外部转码，仍优先于内置直解）或字符串 `"dwg"`（显式声明走内置直解）。
`demo/index.html` 是契约验证页（`?file=DWG_D` 即用 DWG 直解走完整 mountCAD 链路；
`node tools/bench.mjs 'http://127.0.0.1:8099/demo/index.html?file=D&cx=-35500&cy=228000&scale=0.36' /tmp/wasm2/demo-D`）。

## 插件内核 dist（`tools/pack-dist.sh` → `dist/`）

「十六 CAD 预览」插件的内核契约是**平铺的 dist 目录** + `manifest.json` 的 `loader` 指向一个导出
`mount(host, base, { config, doc })` 的 ESM。本 crate 按这个契约打了一份新核：

```bash
crates/cads-web/tools/pack-dist.sh              # 先 build.sh（cargo + wasm-bindgen）再打包
crates/cads-web/tools/pack-dist.sh --no-build   # 复用 pkg/，只重新组装 dist
```

产物（都在 `dist/` 一级；插件只注册一层文件，**不能有子目录**）：

| 文件 | 大小 | 作用 |
| --- | --- | --- |
| `manifest.json` | 311 B | `{"version":"0.2.0","release":true,"wasm":"cads_web_bg.wasm","wasmSize":3638504,"loader":"mount.js","worker":"parse-worker.js",...}`，无 `exec` |
| `mount.js` | 45.4 KB | 实现 `mount(host, base, {config, doc})`：全屏 canvas + 交互 + 主题 + worker 编排/加载态（含测量层） |
| `parse-worker.js` | 4.1 KB | module worker：`new Worker(new URL('./parse-worker.js', import.meta.url), {type:'module'})`，DWG 解析/展开/分块只在 worker 里跑 |
| `cads_web.js` | 121 KB | wasm-bindgen glue（`target=web`） |
| `cads_web_bg.wasm` | 3.6 MB | 渲染核（DWG 直解 + 分阶段 worker 接口 + wgpu + 文字/填充层） |
| `sample.cads` | 152 B | 没有 `__shiliuCadDWG` / `config.src` 时的兜底示例 |

`mount.js` 与插件 view 页的全局变量对齐：

- 图纸来源：`globalThis.__shiliuCadDWG?.data`（插件先 `fetch("/shiliu-cad/file?src=user:…")` 灌进去；
  真实 DWG 魔数 `AC10xx` → `load_dwg`，`.cads` → `load`），没有时退 `config.src`、`config.sample`；
- 主题：`globalThis.__shiliuCadTheme`（`dark` 底 `#0c0c0e`、`light` 底 `#fafaf8`），线/填充颜色仍取图纸色；
- 交互：滚轮以光标为不动点缩放、拖拽平移、双击 `fit()`、触摸单指拖 / 双指捏合；`rAF` 只在相机/尺寸
  变化时 `set_camera + render`（静止零帧）；
- 调试口：`window.__shiliuCad = { fit, setCamera, getCamera, stats, setTheme, dispose, ... }`。

本地端到端（不碰 DSH 插件）：`tools/serve.py` 的 `/shiliu-cad/view?src=&theme=` 就是照插件那 40 行写的
模拟页（`/shiliu-cad/dist/*`、`/shiliu-cad/file?src=` 与插件同款），然后

```bash
python3 crates/cads-web/tools/serve.py 8099
node crates/cads-web/tools/view-verify.mjs \
  'http://127.0.0.1:8099/shiliu-cad/view?src=user:AC-02-D_t8.dwg&theme=dark' /tmp/preview 240
```

实测（Chrome headless / WebGPU / 1440×940，worker 路径）：`ok: true`，segs 3,430,510 / texts 1,952 /
fills 2,612，worker 解析 865 ms，主线程 `loadMs` **28 ms**，首帧 ready 966 ms；滚轮 6 段落到 scale 0.36 且
不动点误差 <2 px，拖拽把图例表移到屏幕中心（相机误差 <1 世界单位），双击回 fit，触摸单/双指通过，
静止 1.2 s 零重绘；60 帧交互基准 rAF p50 16.7 ms、p95 16.8 ms，CPU 提交 p50 0.4 ms / p95 0.7 ms。
截图：`/tmp/preview/view-dark-{initial,zoom,legend,fit,touch}.png`、`/tmp/preview/view-light-initial.png`
（图例表中文可读），结果 JSON `/tmp/preview/view-result.json`。

### 8 图验收（worker 路径，`tools/worker-batch.sh`）

8 张 `~/示例文件/*.dwg` 逐张过 `/shiliu-cad/view?theme=dark&src=user:<文件名>`，全部
`worker:true` 出图不崩；截图与明细在 `/tmp/wasm-worker/<label>.{png,json}`，汇总 `/tmp/wasm-worker/summary.json`。

| 图 | 文件 | 首帧 ms | loadMs（主线程） | worker 解析 ms | 上传 ms | 长任务 | 加载期帧数 | 段数 | 文字 | 填充 | 主线程峰值 MB | worker 峰值 MB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| D | AC-02-D_t8 | 973 | 26 | 853 | 35 | 0 | 53 | 3,430,510 | 1,952 | 2,612 | 89 | 267 |
| ES | AC-02-ES_t8 | 1,425 | 22 | 1,304 | 34 | 1×52 ms | 80 | 5,009,197 | 6,531 | 1,094 | 117 | 316 |
| M | AC-02-M_t8 | 237 | 4 | 160 | 5 | 0 | 10 | 319,465 | 1,458 | 309 | 8 | 26 |
| N | AC-02-N_t8 | 91 | 1 | 10 | 1 | 0 | 1 | 331 | 312 | 8 | 0 | 1 |
| DG9 | DG9洞门加固4种布桩 | 92 | 2 | 20 | 2 | 0 | 2 | 64,162 | 290 | 37 | 2 | 5 |
| cityD | cityD-…综合监控系统构成图 | 155 | 19 | 68 | 20 | 0 | 6 | 64,601 | 199 | 272 | 3 | 10 |
| CZ | cityC-plan.dwg | 90 | 1 | 17 | 2 | 0 | 3 | 9,012 | 96 | 23 | 0 | 3 |
| ST | station-out | 161 | 66 | 23 | 66 | 1×70 ms | 3 | 214 | 6 | 158 | 4 | 10 |

（`长任务` 列：ES 是首帧上传+文字绘制的一次尖峰；ST 的 70 ms 来自 158 个图案填充的三角化，
都在 120 ms 判据内。小图 readyAt 波动主要来自 wasm 实例化与首帧管线创建，不是解析。）

### 接入 DSH（插件零改动）

插件的 `resolveCoreDist(ctx)` 认 `ctx.get('shiliu-cad-preview').distDir`，否则读 env `SHILIU_CAD_DIST`，
要求该目录里有 `manifest.json`，并把目录内**一级文件**逐个注册成 `/shiliu-cad/dist/<文件>`（MIME 表含 `.wasm`）。
接入只要一步：

```bash
export SHILIU_CAD_DIST=$PWD/crates/cads-web/dist
# 或在 profile 里给 shiliu-cad-preview 插件配 distDir 指向同一路径
```

重启 `dsh web` 后打开面板即用新核；旧核（npm `shiliu-cad-core`）不受影响，改回去删掉该环境变量即可。

## 点击选择（pick + 高亮）

**粒度**：选中的是「段」（`block` + 块内段索引）。DWG 实体在 `dwg-rs` 展开成段时没有留下
entity handle，所以同一实体拆出来的多段目前是各自独立的可选中对象——这是当前实现的已知限制，
要做到实体级选择需要在展开阶段回填 `entity_id`（属于 `dwg-rs` 的改动面，本次未动）。

**pick 的数据来源（零拷贝，不整份复制段）**：上传 GPU 之后 CPU 侧仍保留「段字节的原始来源」，
`Renderer.pick_src` 三选一：

| 载入路径 | 保留物 | 段字节视图 |
| --- | --- | --- |
| `load(bytes)`（.cads） | `PickSrc::Cads(Cads)`（内部就是文件字节） | `Cads::segs(chunk)` → `&data[..]` |
| `load_pack(pack)`（worker 包） | `PickSrc::Pack { bytes, seg_off }` | `bytes[seg_off + start*24 ..]` |
| `load_dwg(bytes)`（同步路径） | `SavedScene.chunks[i].segments`（本来就常驻） | `bytemuck::cast_slice` |

统一走 `chunk_seg_bytes(r, block)` 拿到该块的 `&[u8]`，单段用 `bytemuck::pod_read_unaligned::<Segment>`
读 24B（`.cads` 的段区起点不保证 4 字节对齐，不能直接 `cast_slice`）。代价是多留一份源字节
（worker 包 D 83 MB / ES 120 MB），换来的是**点击时不分配、不拷贝**。

**算法**：屏幕设备像素 → 世界坐标用与三段 shader 完全相同的公式反解
（`wx = cx + (mx - W/2)/scale`，`wy = cy + (H/2 - my)/scale`，W/H 是 canvas 设备像素）。
然后只遍历 aabb 与「点击点按 `6px/scale` 外扩后的方块」相交的块，块内逐段算点到线段距离
（投影参数 `t` 钳到 `[0,1]`），阈值 `6px 对应的世界距离 + 段半宽`，取距离最小者。
剔除（`set_cull`）只影响绘制，pick 不受影响。

**高亮管线**：独立 pipeline（`vs_hl` + 共用 `fs_main`，相机 uniform 与段管线同一套布局），
高亮 buffer 预分配 `64 段 × 2 条记录 × 24B = 3KB`。每条选中段写两条记录：青色光晕
（`0x44E6FFFF`，9px）+ 亮黄本体（`0xFFFFD400`，3px），在段层之后、**同一个 render pass** 里
一次 `draw(0..6, 0..n)`（透明混合，先光晕后本体）。关键设计：高亮记录里的 `w` 直接是
**屏幕像素宽度**（不同于段记录的图纸单位宽度），所以**缩放/平移都不需要重建高亮 buffer**，
`pick` 结果变化时才 `write_buffer` 这 3 KB（`stats().hlBuilds` 可验证）。
另外两端各沿切向外延半个线宽（方形端帽）：CAD 里的点/记号常常是零长度或亚像素短段，
不补端帽的话 quad 在屏幕上窄于 1px，采样不到任何像素中心，高亮会「选中了却看不见」
（`CZ` 图上实测踩到过，见下表 `pick-pixels.py` 列）。

**JS 接线（mount.js）**：

- 单击（非拖拽 `>4px`、非捏合、按下到抬起 `≤500ms`）→ pick + 高亮 + `options.onSelect(hit, meta)`；
- Shift / Cmd + 单击累加（最多 64 段，点已选中的段则取消）；Esc 或单击空白处清空；
- 双击仍然是 `fit()`（第一下照常选中，第二下 `restore_selection()` 回滚，双击不会顺手改选择）；
- 触摸单指点选同单击、双指捏合不产生选择；`dispose()` 会移除 `keydown` 监听；
- `window.__shiliuCad` 追加 `pick / selectAt / clearSelection / selection`，`stats()` 追加
  `selected / pickMs / selection`。

**验收脚本**（都在 `tools/`，CDP 驱动，headless Chrome + WebGPU）：

```bash
# 单图：点击 / Shift 累加 / Esc / 双击 / 拖拽 / 触摸 + 中点扫描 & 最密块 pick 耗时 + 60 帧交互
node crates/cads-web/tools/pick-verify.mjs \
  'http://127.0.0.1:8099/shiliu-cad/view?src=user:AC-02-D_t8.dwg&theme=dark' /tmp/pick D
# 8 图批量（截图 + summary.json + 表格）
crates/cads-web/tools/pick-batch.sh http://127.0.0.1:8099/shiliu-cad/view /tmp/pick
# 截图级校验：把命中段端点投影回屏幕，数该段附近的黄芯(255,212,0)/青晕像素，必须从 0 变成 >0
crates/cads-web/tools/pick-pixels.py /tmp/pick
# 指定坐标定点单击取证（args: url tag outDir x,y[:shift] ...），例如点 AC-02-D_t8 图例表的边框
node crates/cads-web/tools/pick-click.mjs \
  'http://127.0.0.1:8099/shiliu-cad/view?src=user:AC-02-D_t8.dwg&theme=dark' LEGEND /tmp/picktable \
  718,425 718,524:shift
```

图例表边框定点取证（`AC-02-D_t8`、图例相机 `(-35500, 228000, 0.36)`、1440×940）：
点 `(718,425)` 选中表头横线 `block 168 / seg 7087`（world `[-37360.3, 228123.2] → [-33441.6, 228123.2]`），
Shift 点 `(718,524)` 追加列分隔竖线 `seg 7081`；截图像素统计里**恰好这两条**从 0 变黄
（横线两行各 1320 个黄芯像素、竖线 x=717~719 每行 3 个），其余位置 0——即高亮只画了被选中的段。

**8 图实测**（1440×940、headless Chrome + WebGPU、`pickSrc=pack` 即 worker 分块包；
`pickMs` 是 wasm 侧 `performance.now()` 包围的纯 pick 耗时，`dense` = 全图最密块重复 100 次，
`scan` = 屏幕横竖中线每 4px 扫一遍；帧时间是 60 帧平移采样）：

| 图 | DWG | 段数 | 最密块扫描段数 | pick dense p50/p95 | scan p95 | JS 总耗时 p95 | 帧 CPU p95 无/有高亮 | rAF p95 | 高亮像素校验 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| D | AC-02-D_t8.dwg | 3,431,058 | 178,963 | 0.3 / 0.4 ms | 0.4 ms | 0.4 ms | 1.4 / 0.8 ms | 16.8 ms | ✓ 3723 芯 |
| ES | AC-02-ES_t8.dwg | 5,009,197 | 123,034 | 0.4 / 0.5 ms | 0.7 ms | 0.7 ms | 1.1 / 0.8 ms | 16.8 ms | ✓ 15 芯 |
| M | AC-02-M_t8.dwg | 319,516 | 5 | 0 / 0 ms | 0 ms | 0.1 ms | 0.4 / 0.6 ms | 16.8 ms | ✓ 432 芯 |
| N | AC-02-N_t8.dwg | 331 | 27 | 0 / 0 ms | 0 ms | 0.1 ms | 0.4 / 0.4 ms | 16.7 ms | ✓ 474 芯 |
| DG9 | DG9洞门加固4种布桩.dwg | 64,896 | 13,380 | 0.1 / 0.2 ms | 0.2 ms | 0.2 ms | 0.9 / 1.1 ms | 16.7 ms | ✓ 100 芯 |
| cityD | cityD-ics.dwg | 64,601 | 50 | 0 / 0 ms | 0 ms | 0.1 ms | 0.5 / 0.5 ms | 16.8 ms | ✓ 21 芯 |
| CZ | cityC-plan.dwg | 9,012 | 128 | 0 / 0.1 ms | 0 ms | 0.1 ms | 0.6 / 0.6 ms | 16.8 ms | ✓ 12 芯 |
| ST | station-out.dwg | 214 | 14 | 0 / 0 ms | 0 ms | 0.1 ms | 0.5 / 0.5 ms | 16.7 ms | ✓ 63 芯 |

后端覆盖：8 张都是 `webgpu` 主路径；WebGL2 回退（`SHADER_HL_VERTEX` + 24B instance 顶点缓冲）
另用一张临时页强制 `config.backend="webgl"` 验过（`DG9` 上一段选中 1 段、点击邻域 120 个黄芯像素，
`/out/pick/gl2/`），两条高亮管线都要把端帽算进去，改 shader 时别只改一份。

结论：全部 8 张 `<2 ms`（D/ES 的预算 <5 ms，实测最坏 0.5 ms），点击是 2 ns/段级别的纯内存扫描
（17.9 万段 0.3 ms）；60 帧平移期间 rAF p95 稳定在 16.7~16.8 ms，有无高亮无差异
（高亮只在选择变化时重建 3 KB，平移/缩放不动它）。截图与逐项判据在 `/tmp/pick/`
（`<标签>-pick-result.json` / `-pick-single.png` / `-pick-multi.png` / `summary.json` / `pixels.json`）。

## 测量（Alt/Option 两点测距）

按住 **Alt（macOS 为 Option）** 点击第一点 → 提示层出现；再 Alt+点击第二点 → 生成一条测量，
显示两点**图纸世界单位**距离（千分位、2 位小数）与方位角（0–360°，+X 为 0°、+Y 为 90°，
屏幕向下为负角）。第三次 Alt+点击开始新一条；测量**保留多条**（最多 32 条，超出丢最旧），
方便同图对比多段距离。`Esc` 清空全部测量并退出测量模式（同时清选择，与既有 Esc 行为一致）。

- 测量中普通点击仍可正常选择；Alt 点击**不会**改变选择（`stats().selected` 不变）。
- 双击在 Alt 按下或刚完成测量后 500 ms 内不会触发 `fit()`。
- 测量线是独立 pipeline（复用 `vs_hl` + `fs_dash`），洋红 `0xFFFF3AD9`、屏幕宽 2px、
  虚线周期 9 设备像素（缩放时虚线密度不变），绘制在段层与选择高亮之后，与选择高亮 buffer 分开；
  只在测量变化时 `write_buffer`（`stats().measureBuilds` 可验证），平移/缩放不重建。
- 端点十字标记画在 Canvas2D 文字叠加层里，随相机每帧跟手；数值浮层是 DOM 标签
  （`pointer-events:none`、等宽字体），在 `applyCamera()` 里按世界中点同步位置，屏幕长度
  `< 2` 设备像素时隐藏（相机 `clampScale` 下限可能让线仍大于 2px，此时可见是正确行为）。
- 触摸端没有 Alt：page ready 后底部提示「接键盘后按住 Alt 点击两点测距」。
  触摸单指点选、双指缩放/拖动不受影响。

wasm 导出（坐标与 `pick` 同口径，均为**画布设备像素**）：

| 导出 | 说明 |
| --- | --- |
| `measure_begin()` | 进入测量模式（不清旧测量），返回状态 JSON |
| `measure_add(x, y)` | 落点：无 pending 则落 A；有 pending 则完成一条并重建测量 buffer |
| `measure_cancel()` | 清空测量、退出模式，返回清掉的条数 |
| `measure_list()` | `[{"a":[x,y],"b":[x,y],"dist":n,"angle":n}]` |

`stats()` 追加 `measure`（已完成条数）、`measureMode`、`measurePending`、`measureMs`、
`measureBuilds`。`window.__shiliuCad` 追加 `measureBegin / measureAdd / measureCancel / measureList`
（`measureAdd` 直接收 client 坐标，内部转设备像素），便于验收脚本编程调用。

验收脚本：`node crates/cads-web/tools/measure-verify.mjs`（单图 D，28 项）或
`node crates/cads-web/tools/measure-verify.mjs --all`（8 图，169 项）；截图与 summary 在
`/tmp/measure/`。D 图用图例表两角实测：`3,614.95`、`∠ 353.1°`，与两点 `hit.world` 反算值
差 <0.001；8 图 `measureMs ≤0.3 ms`、rAF p95 16.7–16.8 ms。WebGL2 回退可用
`?shiliu-cad-backend=webgl` 强制验证（dist 里已有 `fs_dash` 两条路径）。

已知限制：距离单位就是图纸单位（DWG 未做单位换算，`$INSUNITS` 未参与）；距离按 f32 世界
坐标计算，超大坐标/极长线的末位精度约在 1e-4 相对量级；角度是数学逆时针角，不是测量方位角
（若按「北为 0°」需再换算）；标签只显示距离与角度，不显示 ΔX/ΔY；测量是屏幕落点吸附到
最近段（6px pick 半径），不捕捉端点/圆心/交点。

## 已知缺口

1. 输入层：DWG 已直解；DXF 还没有（`mountCAD` 仍留 `E_DWG_UNSUPPORTED` 兜底 + `options.decode` 注入位）。
2. 文字层走 Canvas2D 系统字体，没有字形图集：极端缩放下与 native（cosmic-text 图集）会有一两像素差异；
   字体缺失时退到 sans-serif。小字阈值比 native 高（wasm `h*scale < 1.5px` 跳过，native `0.75px`），
   所以同一相机下 wasm 画的条数更少（例：D 图 `-94663,232519,0.05` 相机 134 vs 302 条），
   换来的是全览时不会出现糊成一团的 1px 字形。
3. 填充层对自交/带孔的边界只能近似（宽松耳切），D 图约 6% 图案面积会偏空；彻底解决要按
   native 的「边扫描 + 奇偶规则」或做屏幕空间模板缓冲。
4. WebGL2 没有 GPU 完成计时（无 probe 回读路径），只有 rAF 节奏。
5. headless Chrome 的 WebGPU `adapter.get_info().name` 为空串（WebGL2 能拿到 ANGLE/M5），
   报告里后端名以 `backend` 字段为准。
6. 剔除只在 WebGPU 生效（WebGL2 没有 `baseInstance`，仍是整帧全量实例）。
7. 颜色空间与 native 不一致：native preview 输出到 sRGB 表面（清屏值 0.047 实际落成 61,61,66），
   wasm 选的是非 sRGB 表面（清屏 12,12,14）。逐像素比对照图时 wasm 整体偏暗、颜色更饱和属预期，
   要严格对像素需先把两边统一到同一色彩空间。
8. 首帧 0.6–0.8 s 的编译尖峰没有预热策略（页面首帧后会被基准自动跳过）。
9. `cads-web` 只在 `wasm32-unknown-unknown` 下编译实体实现（宿主上是空壳），保证 workspace
   `cargo build --release` 与 `cargo test -p cads -p cads-gpu` 不受影响。
10. 内存：worker 路径峰值（D 267 MB / ES 316 MB，worker 侧）比同步路径低一个量级，但「分块 + 包」仍会
    短暂共存（包 83/120 MB）。wasm32 4 GB 上限仍在 worker 侧生效，更大的图（>8M 段）需要按块流式 pak。
11. 解析量没变：worker 路径仍是单线程 wasm（无 SIMD），D 860 ms / ES 1.29 s 比 native 慢约 2×，
    只是不再占主线程；端到端 readyAt 与同步路径基本持平。
12. worker 路径下 `export_cads()` 不可用（`load_pack` 只建段/文字/填充层，不留 `SavedScene`；
    同步 `load_dwg` / `load` 仍可导出）。需要导出时走同步路径。
13. worker 依赖 ESM module worker + worker 内 wasm 可用（worker 会再拉一次 `cads_web_bg.wasm`，真实插件
    走浏览器 HTTP 缓存；`tools/serve.py` 是 `no-store`，所以本地会看到两次下载）。构造失败、`WASM_INIT` 失败或任意解析错误都会
    回退主线程同步 `load_dwg`（`stats().load.worker=false` + `fallbackReason:"worker-unavailable"`），
    所以老浏览器/受限 CSP 下功能不丢，只是回到会卡主线程的老行为。
14. `stats().loadMs` 的语义在 worker 路径变成「主线程 load_pack 阻塞时间」（28 ms），端到端耗时看
    `stats().load.totalMs` / `load.workerMs`；`stats().dwg.totalMs` 是整条链（含 worker）的墙钟。
    WebGL2 兜底路径没有在 worker 化后逐项复测（帧时间/文字层数据与 WebGPU 相同，只是上传量一致）。
15. 新 `dist` 内核的 light 主题只切清屏色：线色不随主题反相，白色线条在 `#fafaf8` 上对比度偏低
    （与旧核取舍一致；按主题改色需要在渲染管线里做颜色映射）。
16. `mount.js` 复用内核的 thread_local 单实例：同一页面同时只支持一个 CAD 面板（与 `demo/dist/index.js` 同限制）。
17. `dist` 必须平铺：插件只注册 `distDir` 一层文件，子目录不会被路由（`pack-dist.sh` 已自检）。
