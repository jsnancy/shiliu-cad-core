# cads-gpu

`.cads` 文件的 wgpu headless 渲染器：M0 画线段，M1 叠加真实字形文字层。
读入 `.cads`，一次性把全部段实例化绘制到 1440×940 的 `Rgba8Unorm` 纹理，文字用
cosmic-text 排版 + swash 栅格化进字形图集，再以纹理四边形叠加在同一张图上，最后读回写 PNG。

## 快速开始

```bash
# 整图总览（默认相机 = header 的 core bbox 适配，与 M0 完全一致）
cargo run -p cads-gpu --release -- /tmp/cadsbatch/AC-02-D_t8.cads /tmp/text.png

# 看表格/标题栏里的文字：给出相机中心与世界→像素比例
cargo run -p cads-gpu --release -- /tmp/cadsbatch/AC-02-D_t8.cads /tmp/text_table.png \
    --center -35500,228000 --scale 0.36

# 只画线（性能对比 / 回归）
cargo run -p cads-gpu --release -- in.cads out.png --no-text
```

`cargo run -p cads-gpu` 默认跑 `cads-gpu` 这个 bin（`Cargo.toml` 里设了
`default-run = "cads-gpu"`；同目录另有 `src/bin/preview.rs` 的 `preview` bin）。

### 为什么整图总览里看不到文字

默认相机按 header 的 core bbox 适配：

* `AC-02-D_t8.cads` 的 core bbox 约 187984 × 434180 世界单位；
* `scale = min(1440/187984, 940/434180) * 0.92 ≈ 0.001992 px/世界单位`；
* 表内正文字高 `h ≈ 44.6` 世界单位 → 屏幕字号 `h * scale ≈ 0.089 px`。

0.089 px 的字在 1440×940 的整图里数学上不可能可读，所以文字层在
`h * scale < 0.75px` 时直接跳过（与 Go 参考渲染器 `minTextPx = 0.75` 同口径），
总览据此一行提示会打印“当前相机下没有可绘制文字…”。要看字必须放大，
典型参数：图例表 `--center -35500,228000 --scale 0.36`（`h=74` 的字 ≈ 26.6px），
标题栏左列 `--center -39000,228300 --scale 0.5`。

## 相机 / 命令行

`screen(p) = (p - center) * vec2(scale, -scale) + vec2(w*0.5, h*0.5)`

| 参数 | 说明 |
| --- | --- |
| `<file.cads>` | 输入（位置参数） |
| `[out.png]` | 输出（位置参数，默认 `/tmp/gpu.png`） |
| `--center x,y` | 相机中心（世界坐标），默认 core bbox 中心 |
| `--scale s` | 像素/世界单位，直接指定 |
| `--zoom k` | 在 fit 比例上放大 k 倍（`scale = fit_scale * k`） |
| `--no-text` | 不建文字层（帧时间 A/B、M0 回归） |
| `-h/--help` | 帮助 |

## 文字层实现（`src/text.rs` + `src/main.rs`）

### 1. 数据解析

`.cads` 每个 chunk 的 texts 区每条 32B（相对 chunk 数据起点）：

| 偏移 | 类型 | 含义 |
| --- | --- | --- |
| 0 | f32 ×5 | `x, y, h, w, rot`（世界坐标；`h` 字高，`w` 导出器估算宽度，`rot` 为 CCW 弧度） |
| 20 | u32 | 颜色，ARGB |
| 24 | u8 | 水平锚点：0=start / 1=middle / 2=end |
| 25 | u8 ×3 | UTF-8 字节长度（小端 24 位） |
| 28 | u32 | 字符串池偏移，相对该 chunk 数据区起点 |

字符串池从 `chunk_start + segs*24 + texts*32` 开始，无终止符，UTF-8（可能是 MTEXT，
含 `\n`）。`cads` crate 没有暴露 text 访问器，所以本 crate 直接取
`Cads::chunk_bytes(i)` 自行解析；坏 chunk 跳过、不 panic。

### 2. 排版与字形

* 字体：`cosmic-text` 0.19 负责字体发现/回退、整形（高级 shaping）、MTEXT 换行；
  `SwashCache` 负责把字形栅格化成 1 字节/像素的覆盖率图集。
* 字号：`em_px = h * scale`。小于 `MIN_EM_PX = 0.75px` 跳过；量化到整数像素
  `px = round(em_px).clamp(1, 192)`，排版字号用 `px`，再以 `world_per_px = h / px`
  换回世界尺寸（保证屏幕字号始终等于 `h * scale`，字形也能跨相机复用）。
* 行距：`Metrics::new(px, px * 1.2)`；`.cads` 不存 MTEXT linespace factor，
  统一按 1.2 倍字高（README 限制一节）。
* 锚点：只按水平锚点偏移（`0 → 0`，`1 → -line_w/2`，`2 → -line_w`，`line_w` 是真实排版宽度）；
  `y` 当作首行基线。旋转：世界方向 `u = (cos, sin)` 为字向、`down = (sin, -cos)` 为行向，
  任意 `rot` 都可正确显示（90°/180°/斜向均验证过）。
* 每个字形写一个 64B 实例（`GlyphInstance`）：世界左上角 `origin`、每排版像素的
  `u`/`down` 向量、`size`（位图像素宽高）、`uv0`/`uv1`、ARGB 颜色。顶点着色器用 6 个
  程序化顶点展开成四边形，片元 `coverage = textureSample(atlas, uv).r`，输出
  `vec4(rgb, a * coverage)`，与线段共用一个 render pass（文字在线段之后画，压在上面）。
* 图集：2048×4096 的 `R8Unorm`（固定 8.4MB），shelf 分配；字形四周留 1px 边并复制
  边像素，避免线性采样串色；按 `(font_id, glyph_id, size, weight)` 缓存。彩色 emoji /
  位图字体本阶段不支持；图集满时该帧丢弃（计入 `skip(atlas=…)`）。
* 重复记录：同一张图纸被重复导出时会出现完全相同的 text 记录（本文件 35 组），
  按 `(x,y,h,w,rot,color,anchor,string)` 去重，避免同位置画两遍导致抗锯齿边变重。

### 3. 字体探测

按顺序取第一个存在且能加载的字体；可用环境变量 `CADS_FONT=/path/to/font.ttc` 强制覆盖：

1. `$CADS_FONT`
2. `/System/Library/Fonts/PingFang.ttc`（本机不存在）
3. `/System/Library/AssetsV2/com_apple_MobileAsset_Font*/*/AssetData/PingFang.ttc`
   （本机 PingFang 实际位置）
4. `/System/Library/Fonts/Hiragino Sans GB.ttc`
5. `/System/Library/Fonts/STHeiti Medium.ttc`
6. `/System/Library/Fonts/Supplemental/Songti.ttc`
7. `/System/Library/Fonts/Supplemental/Arial Unicode.ttf`（符号兜底，作为后备字体一起加载）
8. Linux：`NotoSansCJK-Regular.ttc` / `wqy-zenhei.ttc` / `wqy-microhei.ttc`
9. Windows：`msyh.ttc` / `simsun.ttc`

用 `FontSystem::new_with_fonts` 只加载选中的字体（不扫全系统字体库，启动快且结果确定），
族名按 `PingFang SC → PingFang → Hiragino Sans GB → Songti → STHeiti → Noto Sans CJK →
Microsoft YaHei → Arial Unicode` 选择。本机实测：`PingFang.ttc + Arial Unicode.ttf`，
family = `PingFang SC`。中文字形回退由 cosmic-text 的 fallback 链在已加载字体里完成。

wasm 阶段：把嵌入字体字节放进 `fontdb::Source::Binary`，走同一个
`FontSystem::new_with_fonts`，文件探测部分用 `#[cfg(not(target_arch = "wasm32"))]` 关掉即可。

## M1 管线（`preview`）的文字层接入

`src/bin/preview.rs`（块级 draw 剔除 + 零拷贝段数据）复用同一份 `src/text.rs`：
`#[path = "../text.rs"] mod text;`。文字层的 GPU 资源也放在 `text.rs`
（`TEXT_SHADER`、`TextGpu`、`text::create_gpu`），两个渲染器只传入各自的 camera uniform
buffer 与目标格式（`main.rs` 是 `Rgba8Unorm`，`preview.rs` 是它原有的
`Rgba8UnormSrgb`）。`main.rs` 与 `preview.rs` 的相机参数、`screen()` 约定完全一致。

preview 的用法与离线渲染器相同：

```bash
# 整图（默认相机，M0 等价；文字 <0.75px 时 glyph=0）
cargo run -p cads-gpu --release --bin preview -- /tmp/cadsbatch/AC-02-D_t8.cads /tmp/m1text/AC-02-D_t8.png

# 放大到图例表，验证文字可读
cargo run -p cads-gpu --release --bin preview -- /tmp/cadsbatch/AC-02-D_t8.cads /tmp/m1text/AC-02-D_legend.png \
    --center -35500,228000 --scale 0.36
```

* 默认相机仍是 header core bbox 适配，不改变 M0 回归口径；`--center/--scale/--zoom/--no-text` 与离线渲染器同义。
* 文字在 CPU 侧按最终相机一次性构建；60 帧平移基准只写 camera uniform，文字实例 world 锚定、不重建。
  视口剔除额外留出平移半跨度（`build(..., cull_pad)`），平移过程中靠近边缘的文字不会被提前剔掉。
* 绘制顺序：块级剔除后的线段 → `TextGpu::draw`（同一 render pass），文字在线段之上。
* preview 输出行：`text:` 摘要（items/drawn/glyphs/build/font）、`PREVIEW ... text_glyphs=N`、
  `DRAW ... pan_mean/p95`。
* preview 沿用原有的 `Rgba8UnormSrgb` 目标和 clear 色，PNG 的背景/线条比 M0 的
  `Rgba8Unorm` 参考图亮（preview 既有行为，不是文字层引入的）；文字与线段在同一个
  目标格式里混合，颜色关系一致。

8 图验收（默认相机，60 帧平移，text 与 `--no-text` 交错 3 对取中位；release）：

| 图 | segs | glyphs | 文字 build | pan（段+文字） | pan（仅段） | Δ |
| --- | --- | --- | --- | --- | --- | --- |
| AC-02-D_t8 | 1,514,724 | 0 | 15.1 ms | 5.09 ms | 5.10 ms | −0.01 ms |
| AC-02-ES_t8 | 2,663,291 | 0 | 17.1 ms | 7.41 ms | 7.48 ms | −0.07 ms |
| AC-02-M_t8 | 109,359 | 405 | 22.2 ms | 1.31 ms | 1.31 ms | +0.00 ms |
| AC-02-N_t8 | 304 | 1,626 | 31.1 ms | 1.32 ms | 1.30 ms | +0.02 ms |
| DG9洞门加固4种布桩 | 13,397 | 2,276 | 25.0 ms | 1.32 ms | 1.29 ms | +0.03 ms |
| cityD-ICS-001 | 30,785 | 594 | 27.7 ms | 1.28 ms | 1.28 ms | +0.00 ms |
| cityC-plan | 29,035 | 0 | 9.0 ms | 1.41 ms | 1.41 ms | +0.00 ms |
| station-out | 210 | 38 | 20.2 ms | 1.32 ms | 1.30 ms | +0.02 ms |

所有图 Δ ≤ +0.03 ms（远低于 +0.5 ms 预算）。AC-02-D / AC-02-ES / cityC 在总览缩放下
文字为亚像素（glyph=0，PNG 与 `--no-text` 逐字节相同）；AC-02-M / N / DG9 / cityD / 车站
本身的字号在整图缩放下就 ≥0.75px，因此总览会画出文字（与离线渲染器一致，属正确行为）。

## 性能

测试环境：Apple M5（Metal），`/tmp/cadsbatch/AC-02-D_t8.cads`（90 chunks / 1,514,724 段 /
1,987 条文字），release。帧时间是 `encode_frame` 的提交+等待（不含 PNG 读回）；每档
3 帧热身 + 15 帧均值，pan 为 60 帧只改 uniform 的连续平移。

| 场景 | 文字（glyphs） | frame mean（有文字） | 同相机 `--no-text` | 说明 |
| --- | --- | --- | --- | --- |
| 整图总览（验收命令） | 0（全部 <0.75px） | 5.33~5.38 ms | 5.27~5.38 ms | 与 M0 基线 5.42~5.79 ms 同量级 |
| 图例表 `--center -35500,228000 --scale 0.36` | 127 | 5.41~5.76 ms | 5.23~5.75 ms | 波动即噪声 |
| `--center -35000,233000 --scale 0.09` | 1,438 | 5.49 ms | 5.41 ms | 5 次均值 5.408 vs 5.48（±0.2 ms） |
| `--center -35000,230000 --scale 0.15` | 1,079 | 5.73 ms（5 次均值） | 5.61 ms（5 次均值） | 本文件最密文字视口，Δ≈0.1 ms |

帧时间在同一台机器上会随系统负载漂移（同一条命令 4.6~7.5 ms 都出现过），所以做过
交错 A/B（同一相机 `--center -35000,230000 --scale 0.15`，1,079 字形，text/`--no-text`
交替 8 对）：中位 6.36 vs 6.31 ms（**Δ +0.05 ms**），均值 +0.08 ms。文字层 GPU 增量
≤0.1 ms（本文件单帧文字四边形最多约 1,100 个，相对 151 万段可以忽略）。主要成本是
**一次性的 CPU 构建**
`build = 21~43 ms`（含字体加载约 15 ms、解析/整形/栅格化；整图总览因为没有字形落到图集
通常 16~26 ms）。文字实例内存 = `glyphs * 64B`（1,438 字形 ≈ 0.09 MB）；字形图集有字形时才分配，
整块固定 8.4 MB（无字形时 `atlas=0.0MB`，见“已知限制”）。

`text:` 统计行示例：

```
text: items=1987 drawn=32 glyphs=127 rot=0 skip(small=0 culled=1920 dupes=35 empty=0 blank=0 atlas=0) \
      atlas_used_h=47/4096 build=28.8ms font=.../PingFang.ttc + .../Arial Unicode.ttf [family: PingFang SC]
```

字段：`items` 解析条数、`drawn` 实际画出的文字条数、`glyphs` 四边形数、`rot` 非零旋转条数、
`skip(small=亚像素 | culled=视口外 | dupes=重复记录 | empty=无可画字形 | blank=空白/缺字 | atlas=图集满)` 跳过原因、`atlas_used_h` 图集占用行数。

## 验收 / 证据

```bash
# 1) 验收命令本身：能跑通，输出整图（此缩放下文字 <0.75px，按设计跳过）
cargo run -p cads-gpu --release -- /tmp/cadsbatch/AC-02-D_t8.cads /tmp/text_overview.png

# 2) 图例表（“规格/名称/扶手管/立柱/…/备注”和“32X32X1.2mm镀锌方管”等）可读
cargo run -p cads-gpu --release -- /tmp/cadsbatch/AC-02-D_t8.cads /tmp/text.png \
    --center -35500,228000 --scale 0.36

# 3) 标题栏（设计号/图别/图名/日期/地址…）+ 竖排“纬衡条码识别”（rot=1.57）
cargo run -p cads-gpu --release -- /tmp/cadsbatch/AC-02-D_t8.cads /tmp/text_title.png \
    --center -39000,228300 --scale 0.5
```

对应产物：

* `/tmp/text.png`：图例表放大图，中文/英文/数字清晰可读；
* `/tmp/text_overview.png`：默认相机整图（M0 等价，与参考 PNG 逐字节一致）；
* `/tmp/text_table_full.png`：`--center -33860,228000 --scale 0.22`，整张图例表+注释行；
* `/tmp/text_title.png`：标题栏；
* `/tmp/text_rot.png`：`--center -38320,227300 --scale 1.2`，竖排条码说明与绿色注记；
* `/tmp/text_mtext.png`：`--center -39600,227850 --scale 1.5`，h=15 的双行 MTEXT 公司名。

## 改动清单

* `crates/cads-gpu/Cargo.toml`：新增依赖 `cosmic-text = "0.19"`；加
  `default-run = "cads-gpu"`（crate 内有第二个 bin `preview`，保证 `cargo run -p cads-gpu`
  仍默认跑离线渲染器）。
* `crates/cads-gpu/src/text.rs`（新增）：text 解析、字体探测、cosmic-text 排版、
  swash 字形图集、`GlyphInstance` 生成与统计；另有 `TEXT_SHADER` / `TextGpu` /
  `text::create_gpu`（`main.rs` 与 `bin/preview.rs` 共用）。
* `crates/cads-gpu/src/main.rs`：`mod text`；CLI（`--center/--scale/--zoom/--no-text`）；
  按相机构建文字层，在同一个 render pass 里调用 `text::create_gpu` / `TextGpu::draw`；
  内存/统计输出。
* `crates/cads-gpu/src/bin/preview.rs`：`#[path = "../text.rs"] mod text;`；补 `--center/
  --scale/--zoom/--no-text`；按最终相机构建文字层（`cull_pad` 覆盖平移跨度），在线段之后
  追加文字 draw；输出 `text_glyphs` 与文字摘要。

没有改 `crates/cads`、`crates/cads-cli`。

## 已知限制 / 未支持项

1. **MTEXT 垂直附着点**：`.cads` 只存水平锚点（0/1/2）和插入点 `y`，不存 MTEXT
   attachment（1-9）和 vAlign。当前 `y` 一律按首行基线处理，多行 MTEXT 逐行按 1.2 倍
   字高下移。源图中 attachment 不是 top-left 的 MTEXT 会有半行以内的上下偏移。
2. **MTEXT 行内控制码**：导出器把 `\P` 换成了 `\n`，但 `\f`/`\H` 一类的残留前缀仍在
   字符串里（本文件 9 条 h=15 的公司名以 `i0.07945;`、`i0;` 开头），当前原样渲染。
   这属于 `.cads` 数据清洗，参考 Go 渲染器同样原样输出，本阶段未吞掉。
3. **MTEXT 片段重叠**：导出器把 MTEXT 拆成多条绝对坐标记录，片段位置按它的宽度估算
   落位；真实字形宽度与估算不一致时会出现局部重叠（如“中间使用立柱”和“19×19方管”），
   这是数据侧问题，渲染端无法从 `.cads` 恢复原始排版。
4. **宽度因子 / 斜切 / 镜像 / 生成标志**不在 `.cads` 里（导出器只写 rot 与估算 w），
   因此只支持刚性旋转 + 均匀缩放；`w` 只用于视口剔除，不用于拉伸。
5. 旋转：任意 `rot` 都支持（不是只支持 0°）；法向、行向都随 rot 旋转，锚点偏移也沿
   字向生效。没有专门的文字 LOD（只按 0.75px 阈值跳过）。
6. 颜色只按 ARGB 解包并乘覆盖率，没有做线性/sRGB 转换；彩色 emoji、位图字体、
   字形图集 eviction（图集满后该帧丢弃）未支持。
7. 图集固定 2048×4096（8.4 MB）：无字形时不分配，但只要有一个字形就会整块常驻；
   尚未按 `atlas_used_h` 建纹理或做 eviction。
8. 大字号量化上限 192px，超过按 192 栅格化后线性放大（极大标题会略软）。
9. 未做文本与线段的 z-order/避让，文字统一在线段之后绘制（CAD 语义上一般在最上层）。
10. wasm 端尚未接嵌入字体（当前走 macOS 系统字体路径）；接口已按
    `FontSystem::new_with_fonts` 设计，换 `Source::Binary` 即可。
