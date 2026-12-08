# CAD 核 v2 架构（纯客户端 Rust）

> 状态：2026-12-02 立项。旧版组件冻结为「对照物」：只在开发期用于生成 golden 数据与逐实体比对，不再进运行时、不再新增功能。

## 0. 铁律

1. 全部功能由 Rust 核提供，产物是静态库 / wasm / 动态库，无后端服务。
2. 系统字体、TLS/CA、系统 webview 一律不依赖（wasm/小程序环境没有）。
3. 性能验收以真实图纸为准：`~/示例文件/*.dwg` 8 张全部门禁通过才算完成。

## 1. 分层

```
app 壳（各自仓库）
  ├─ Web/WASM  ── wgpu WebGPU | WebGL2 兜底
  ├─ iOS/Android── wgpu Vulkan/Metal | 原生 GLES3
  ├─ 桌面       ── wgpu DX12/Vulkan/Metal
  └─ 小程序     ── 自绘 Canvas2D 兜底后端（同一场景数据）
        │  C ABI / wasm-bindgen（布局与平台无关）
core  crate 集（本仓库）
  ├─ dwg-rs     解析 DWG R13–2025 / DXF（Rust）
  ├─ scene      图层/样式/块展开 → 分块场景（.cads v2）
  ├─ cads       分块文件读/写（mmap、流式）
  ├─ gpu        wgpu 管线：线、填充、文字(Slug/SDF)、曲线(SDF)、图像四层
  ├─ cadd       core 服务：文件打开、相机、拾取、LOD、缓存、能力查询
  └─ bindings   C ABI / wasm / JNI / Swift
```

## 2. .cads v2 场景格式

- 块（chunk）：空间网格 64×64，GPU/CPU 双用包围盒。
- 每块四层：`segs`（24B/段）、`texts`（32B + 字符串池）、`curves`（SDF 参数，16–24B）、`images`（引用素材库，不内联）。
- 头：64B，含全量 bbox + core bbox（2%–98% 分位，自适应视图用）。
- 文本走「字形 slab → MSDF 图集」，曲线走「圆锥/圆弧 SDF」——二者都不进线缓存。

## 3. 里程碑

| 里程碑 | 内容 | 验收 |
|---|---|---|
| M0 ✅ | 离线导出 .cads + wgpu headless 单帧 | 1.5M 段单帧 ≤2ms（实测 5.1ms，见下） |
| M1 | 文字层（MSDF）+ 交互帧循环 + 视口剔除 + 分块 | 业主户型平移/缩放 ≥50fps，文字可读 |
| M2 | 曲线 SDF、LOD、拾取、标注 | 放大到细节不出棱角 |
| M3 | Rust DWG 解析器（R2000/R2004/R2007 容器 + 实体 + 块展开 + 字体子集） | 8 张图逐实体一致（handle 级） |
| M4 | 全平台绑定（wasm/iOS/Android/桌面），能力矩阵 | 每个平台可嵌入最小 demo |
| M5 | 小程序 Canvas2D 兜底、缓存、协作扩展 | 小程序端打开 1.5M 段图 |

## 3.5 嵌入接入点（首个验收环境）

`dsh-shiliu-cad-preview`（DSH 插件，仓库 me/plugins/dsh-shiliu-cad-preview）是首个嵌入方：

- 服务端 `index.js` 提供 `/shiliu-cad/view`、`/shiliu-cad/dist/*`（原样转发核产物）、`/shiliu-cad/api/*`；
- 前端 `client.js` 用 iframe 嵌入 `/shiliu-cad/view?src=&theme=`；
- 核产物契约：`dist/index.js` 导出 `mountCAD(el, options)`，页面内加载 wasm 与 `app.wasm`。

新核必须产出同形产物（同名 dist、同 `mountCAD` 签名、同 view 协议），preview 只升级依赖版本即可切换，iframe / API / 主题 / 语言零改动。M1/M4 以「在 preview 面板里打开 8 张测试图、满帧、文字可读」为验收。

## 4. 目录

```
me/cad-rs/
  Cargo.toml            workspace
  crates/cads           分块格式（已通）
  crates/cads-cli       格式校验
  crates/cads-gpu       wgpu 渲染核（M0 已通，M1 进行中）
  crates/dwg-rs         Rust DWG 解析器（M3 起步）
  docs/ARCH-V2.md       本文件
  out/                  验收截图
```

## 5. 已知风险

- DWG 解析器是最大风险（3–6 个月），必须保留旧版作逐实体比对，否则「完整还原」无参照。
- cityC 主体是倾斜摄影 IMAGE、station-out疑似代理实体——解析层不支持则永远缺内容，必须在 M3 前补能力探测与降级提示。
- .cads 折线膨胀（ES 达 48×），正式版需曲线 SDF + zstd；缓存写盘策略在 M1 定。

## 13. M1 管线实测教训（2026-12-02）

- 通道合批：段字节以 .cads 原始 24B 直传 storage buffer（零转换），不建 Rust 侧副本。
- 逐顶点 `switch` 对角点做分支，在 Metal 上比常量数组索引慢约 6 倍（D 图 29ms → 5.7ms）。多段几何展开必须用 `array<vec2<f32>, 6>` + `corners[vi]` 常量索引，禁用逐顶点分支。
- 块级剔除放在 CPU（每帧几十个 aabb 相交，微秒级），只对可见块发 draw；整图可见时剔除率 ~95% 无收益，放大到局部（可见率降到 10% 以下）才体现价值。
- 线宽语义：.cads `width` 为世界单位，当前 8 张图实测全为 0（图层线宽未展开），渲染侧取 `max(w*scale, 0.75)*0.5` 保证 1px 下限。
- 8 图 pan 基准（Apple M5 / Metal，1440×940）：D 5.67ms、ES 8.42ms、M 1.33ms、N 1.33ms、DG9 1.48ms、cityD 1.37ms、cityC 1.48ms、车站轮廓 1.49ms；首帧含首次编译 15–21ms。

## 14. 2026-12-08 性能重构（LOD / 解析 / 分块 / 缓存）

### 14.1 两个结构性缺陷（实测定位）

1. `ARC_STEP_LIMIT` / `CIRCLE_STEP_LIMIT` 的实际值都是 1°，而注释写的是 3°/5°。这个硬下限
   恒小于任何容差允许的步长（要让它松于 1° 需 `radius > 26300 × tolerance`），
   `chord_tolerance` 因此完全失效——把容差从 0 扫到 50000，D 图段数恒为 18,917,850。
2. `Scene::expand` 的自适应第一趟只为求 bbox，却按 `dash_scale = 1.0` 把虚线切成 1891 万段，
   占展开时间 79%（D）/ 95%（ES）；求 bbox 本可用解析法。

### 14.2 改动

- `tess`：段数只由弦高容差决定，容差取 `0.35px / 视口缩放`；新增解析包围盒 `entity_bounds`。
- `scene`：容差按 `tess.scale` → `ExpandOptions.viewport` → `diag/2000` 三级取；首趟不再真实细分；
  `decode_scene_parts` 去掉 `Scene::decode` 里重复的 section 解压与对象扫描（D 省 29 ms）。
- `cads`：`scene_core` 用 65536 桶直方图取代 2×N 个 f32 全排序（写出 D 384→82 ms）；
  `build_chunks_ext` 改 64×64 网格直址，去掉 343 万次 HashMap 插入。
- `cads-web`：视口缩放透传进 worker；放大超过当前几何精度 2× 时按新缩放重展开
  （117–122 ms，段数只增 13%）；首帧结果按内容哈希落 OPFS，同图再开直接装载。

### 14.3 实测（真实 Chrome，1440×940）

| 指标 | 原始 | 现在 | 倍数 |
| --- | ---: | ---: | ---: |
| D 图首次打开 | 1799 ms | 327 ms | 5.5× |
| ES 图首次打开 | 2597 ms | 278 ms | 9.3× |
| ES 图二次打开 | 2597 ms | 19 ms | 137× |
| D 图二次打开 | 1799 ms | 33 ms | 55× |
| D 图分块包 | 82 MB | 9.3 MB | 8.8× |
| D 图 wasm 堆峰值 | 280 MB | 60.9 MB | 4.6× |
| D 图渲染帧 | 12.72 ms | 2.32 ms | 5.5× |

### 14.4 试过但否决

按块视口剔除后再上传：D 可见块占 65% 但段数占 88%，ES 可见段占 86%；逐块
`write_buffer`（412 / 2199 次）的驱动开销超过省下的 12–14% 数据量——D 36→39 ms、
ES 15.4→24.7 ms。已回退，`load_pack_full` 接口保留，等段格式压缩后再评估。

### 14.5 仍未做

块定义实例化（ES 的 34× 几何冗余仍以展开后的段存在）、段格式压缩（24B→12B，需同步改 shader）、
对象解析分片并行、首帧粗 LOD 渐进。

### 14.6 对 §2 / §5 的修正

- §2 的 `curves`（SDF）层始终没有实现；实际是 `segs` / `texts` / `fills` / `images` 四层。
- §5 记的「.cads 折线膨胀（ES 达 48×）」由 1° 角上限造成，现已消失：ES 从 500 万段降到 76.6 万段。
