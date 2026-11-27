# shiliu-cad-core（十六 CAD 核心）

一个可以直接嵌进任意 Web 页面的 **DWG 预览与编辑组件**。DWG 解析与光栅渲染用 [NSGo](https://github.com/nsgo-dev/nsgo) 编译成 WebAssembly，页面里就能挂起真正的 CAD 视图——不需要 CAD 服务端，也不需要装桌面软件。

[English](https://github.com/jsnancy/shiliu-cad-core/blob/main/README.md) · 简体中文

- **纯浏览器解析 DWG** —— 纯 Go 实现的 R9–R2018 解析器（零 cgo），整个解析过程都在页面里完成
- **自研软件光栅器** —— 抗锯齿、实心填充、虚线、真实线宽，深色 / 浅色两套主题
- **交互开箱即用** —— 滚轮缩放、拖动平移、单击拾取、删除 / 撤销、适应窗口、导出 PNG
- **快** —— 内置示例（151 万线段）在 WebAssembly 下按 1440×940 视口光栅约 26 ms
- **API 很小** —— `mountCAD(el, options?)` 挂载并返回句柄；`probe(base?)` 探测 dist 是否就位
- **产物自包含** —— `dist/` 是一份完整的 NSGo Web 构建（`nsgo.json`、wasm、loader、样式），放到任意静态服务器即可运行
- **平台** —— 当前 Web（WebAssembly）已实现并验证；NSGo 本身还支持 macOS / Windows / Linux / iOS / Android

## 界面

| 深色主题 | 浅色主题 |
| --- | --- |
| ![CAD 视图，深色主题](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![CAD 视图，浅色主题](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

| 拾取线段（橙色高亮环） | 放大细节（线宽、填充、抗锯齿） |
| --- | --- |
| ![图纸中选中的线段](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/pick-dark.png) | ![放大的 CAD 细节](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/zoom-dark.png) |

截图来自内置示例（`AC-02-D_t8.dwg`：2,983 实体 · 1,514,724 线段 · 1,354 图层）。

## 安装

```bash
npm i shiliu-cad-core
```

## 用法

```html
<div id="cad" style="width:100%;height:560px"></div>
<script type="module">
  import { mountCAD } from "shiliu-cad-core";

  const handle = await mountCAD(document.getElementById("cad"), {
    // 可选：把 dist 部署到 CDN 或子路径时指定
    // base: "/static/shiliu-cad/",
  });
</script>
```

宿主容器必须有确定的宽高（组件按容器尺寸自适应，并跟随窗口缩放重绘）。

### API

| 导出 | 说明 |
| --- | --- |
| `mountCAD(el, options?)` | 挂载组件。`options.base` 指定 dist 目录 URL（默认用包内 `dist/`）；`options.config` 覆盖 `nsgo.json` 字段。返回 `{ dispose? }`。 |
| `probe(base?)` | 只读探测 dist 是否就位，返回 `{ ok, version, wasm, wasmSize }`（失败时返回 `{ ok: false, status/error }`）。 |

### 直接引用产物

`dist/` 是完整的 NSGo Web 产物。不想走 npm 解析时，把整个目录拷到静态目录，按 `mount(el, baseURL, { config })` 的方式手动加载：

```js
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("nsgo.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

`dist/index.html` 是一份现成的演示页，目录起静态服务后直接打开即可。

### 加载自己的图纸（运行时）

组件启动时会读取宿主页面上的两个全局变量（应用跑在同源 iframe 里，读不到自己的全局时会回退到 `parent`）：

```js
// 图纸字节：name 用于工具栏标题，data 是 Uint8Array / ArrayBuffer / Buffer
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// 初始外观：'dark' 或 'light'，不设则按浅色启动
globalThis.__shiliuCadTheme = "dark";

const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

图纸解析全部在本机完成，字节不会离开这个页面。

## 平台支持

| 平台 | 状态 |
| --- | --- |
| Web（WebAssembly） | ✅ 已实现并验证 |
| macOS / Windows / Linux | ⏳ NSGo 支持这些 target，本组件只用 `Canvas` / `ImageSource` / 指针事件等跨平台 API，但尚未逐一构建验证 |
| iOS / Android / HarmonyOS | ⏳ 同上，需要各自工具链与真机验证 |

## 构建（从源码）

组件源码是产生这份 `dist/` 的 `cad/` NSGo 工程（随十六 CAD 项目维护，只有构建产物发布到本包）。需要 Go 1.27+ 与 `nsgo` 工具：

```bash
go tool nsgo build -target web   # 产出 dist/CAD-*-web/
```

把 `dist/CAD-*-web/` 同步进本包的 `dist/`，即可更新发布产物。

## 限制

- 当前版本只保证 **Web** 可嵌入。
- 演示构建内嵌一张 6.2 MB 的示例 DWG，因此 wasm 约 27 MB（gzip 11 MB / brotli 8 MB）；外部图纸通过上面的全局变量在运行时注入，不再需要重新编译。
- 编辑能力目前是「选中断线 + 删除 + 撤销」；移动 / 复制 / 旋转、自定义图形与文字等 API 在后续版本提供。

## 许可

Apache-2.0。DWG 解析基于 [go-cad](https://github.com/unitedrhino/go-cad)（Apache-2.0），UI 引擎为 [NSGo](https://github.com/nsgo-dev/nsgo)（Apache-2.0）。

## 本地开发

```bash
git clone https://github.com/jsnancy/shiliu-cad-core.git && cd shiliu-cad-core
npm pack --dry-run      # 看包内容
npm publish --access public
```

## 版本

- `0.1.5` — 支持运行时加载外部图纸（`__shiliuCadDWG`）、初始外观由宿主指定（`__shiliuCadTheme`）；工具栏与状态栏改为嵌入面板同款的歸藏 Swiss 风
- `0.1.4` — 中文文档改名为 `README_zh.md`，让 npm 页面默认显示英文主文档
- `0.1.3` — README 改为中英双语并加入截图；文档按当前构建更新
- `0.1.2` — 内置示例改为单一的公开示例图纸；dist 由源码重新构建
- `0.1.1` — 支持 URL 参数 `?doc=N` 指定默认图纸；线宽按背景分档；浅色主题细线
- `0.1.0` — 首个可用版本：DWG 解析、光栅渲染、缩放平移、拾取、删除撤销、主题、导出
