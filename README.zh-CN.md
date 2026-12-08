# shiliu-cad-core

可嵌入的 **DWG / DXF 看图组件**：解析与渲染都由 Rust 编写并编译成 WebAssembly，全部在
页面内完成——不需要 CAD 服务端，不需要桌面安装，也不依赖任何原生运行时。

[English](README.md) · 简体中文 · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [العربية](README.ar.md)

## 截图

| 深色 | 浅色 |
| --- | --- |
| ![CAD 看图组件，深色主题](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![CAD 看图组件，浅色主题](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

两张截图都是包内自带的示例图纸 `AC-02-D_t8.dwg`：343.1 万段 · 1,902 段文字 · 2,261 处
填充，由组件本体在 1200×760 视口里打开。

![放大到户型平面，一段被选中并叠加 Alt 测量](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/detail.png)

放大到户型平面：单击选中的那一段被高亮，`Alt`/`Option` 单击两次后标出距离与方位角，
`Esc` 一并清除。

## 能力

- **浏览器里的 Rust 解析器**——DWG（R2004 / R2010 容器）与 ASCII DXF，实体、图层色、
  线型、线宽、文字都在页面内解码
- **GPU 渲染**——wgpu（WebGPU 为主，WebGL2 兜底），24 字节实例化线段、解析式图案填充、
  Canvas2D 文字层
- **Worker 解析**——解码 / 展开 / 分块在 module worker 里完成，主线程只做上传与渲染，
  大图打开期间页面保持可交互
- **分块场景**——`.cads` v3 把图纸切成 64×64 的块，平移缩放只做逐块剔除，不再整页重画
- **拾取与测量**——单击选中线段并高亮（Shift/Cmd 累加，最多 64 段）；`Alt`/`Option`
  单击两次读出距离与方位角；`Esc` 清空
- **小体积**——wasm 约 3.6 MB（gzip 约 1.1 MB）；Apple M5 上 35 万段的图纸
  1440×940 一帧约 2.3 ms（细分按视口精度出图，不再有固定角下限）
- **极简 API**——`mountCAD(el, options?)` 挂载，`probe(base?)` 读取 dist 清单

## 性能（M5 / Metal，1440×940，真实图纸）

| 图纸 | 段 | 文字 | 填充 | 帧时间 | wasm 堆峰值 |
| --- | --- | --- | --- | --- | --- |
| AC-02-D_t8.dwg（6.2 MB） | 3,431,058 | 1,902 | 2,261 | 9.6 ms | 98 MB |
| AC-02-ES_t8.dwg（1.3 MB） | 5,009,197 | 6,531 | 790 | 14.3 ms | 124 MB |

帧时间是该视口下单帧渲染耗时。打开 AC-02-D 时约 30 ms 花在 worker 里的解码上，主线程
不承担整段加载，场景稳定在约 98 MB 的 wasm 堆。

## 用法

```js
import { mountCAD } from "shiliu-cad-core";

const handle = await mountCAD(document.getElementById("cad"), {
  // 可选：指向 CDN 或提供 dist 的子路径
  // base: "/static/shiliu-cad/",
});
handle.dispose?.();
```

组件铺满宿主元素，接管滚轮缩放到光标、拖拽平移、双击 fit、触摸双指缩放；颜色来自
图纸自身的图层色，主题只切换背景色。

### 打开自己的图纸

```js
// 图纸字节：name 用作标题，data 是 Uint8Array / ArrayBuffer
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// 初始外观："dark" 或 "light"；不设时组件默认深色
globalThis.__shiliuCadTheme = "light";

// 直接用底层入口：自己取清单再调 mount()。
// 上面 mountCAD() 也认这两个全局，二选一即可。
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("manifest.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

解析就在这台机器上完成，字节不会离开页面。不提供 `__shiliuCadDWG` 时，组件打开包内
自带的示例；`config.sample` / `config.src` 可以指向别处的图纸（`config` 覆盖
`manifest.json` 的字段）。

## API

| 导出 | 说明 |
| --- | --- |
| `mountCAD(el, options?)` | 把组件挂到 `el`。`options.base` 是 dist 目录（默认用包内 `dist/`）；`options.config` 覆盖 `manifest.json`。解析为 `{ dispose? }`。 |
| `probe(base?)` | 取回 dist 清单（`version`、`wasm`、`wasmSize`、`sample` 等）；取不到 `manifest.json` 时抛错。 |

## dist

`dist/` 是完整的静态构建：

| 文件 | 作用 |
| --- | --- |
| `manifest.json` | 清单（loader、wasm、glue、worker、sample） |
| `mount.js` | 入口：`mount(host, base, { config, doc })` |
| `cads_web.js` + `cads_web_bg.wasm` | wasm-bindgen glue 与 Rust 核 |
| `parse-worker.js` | 解码 / 展开 / 分块的 module worker |
| `sample.dwg` | 内置示例图纸（6.2 MB），没有图纸字节时打开它 |

部署到任意静态站点即可，`mountCAD` 只需要 dist 的 URL。解包后约 10 MB（wasm 3.6 MB、
示例 6.2 MB、JS 约 180 KB）；自建部署如果每次挂载都自带字节，可以把 `sample.dwg` 去掉。

## 源码结构

npm 包里带的是预构建的 `dist/`，渲染器本身就在这个仓库的 Rust 工作区里：

| 路径 | 作用 |
| --- | --- |
| `crates/cads` | 场景模型与 `.cads` v3 分块格式（64×64 块、分块剔除） |
| `crates/cads-gpu` | wgpu 渲染器：实例化线段、填充、Canvas2D 文字层 |
| `crates/dwg-rs` | DWG 解析（R2004 / R2010）与 `dwg-rs` 导出命令行 |
| `crates/dxf-rs` | ASCII DXF 解析 |
| `crates/cads-web` | wasm-bindgen 内核、`mount.js`、`parse-worker.js`、`tools/pack-dist.sh` |
| `crates/cads-cli` | 只看 `.cads` 文件信息的小工具 |
| `dist/` | 发布到 npm 的预构建产物 |
| `index.js` | npm 入口（`mountCAD`、`probe`） |

重新构建需要 wasm 目标与对应版本的 bindgen：

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130
CADS_WEB_SAMPLE_DWG=/path/to/drawing.dwg ./crates/cads-web/tools/pack-dist.sh
```

`--no-build` 复用现有 `pkg/`，只重新组装 `dist/`。

## 限制

- DWG 覆盖 R2004 与 R2010 容器族（AC1018 / AC1024）。
- DXF 的 SPLINE、3DFACE、IMAGE/外部参照、独立 ELLIPSE、SHX 字体暂不绘制；图案填充按
  45° 解析式绘制。
- DWG 里引用外部光栅文件的 `Image` 实体不绘制（位图数据不在 DWG 内）。
- 单场景受 wasm32 地址空间约束；细分按视口精度出图后，实测 7 张真图里段数最多的
  ES 为 76.6 万段（wasm 堆峰值 60.9 MB）。

## 许可

Apache-2.0。
