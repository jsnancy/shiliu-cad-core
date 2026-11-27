# shiliu-cad-core

十六 CAD 核心：一个基于 [NSGo](https://github.com/nsgo-dev/nsgo)（Go + WebAssembly）的 **DWG 预览与编辑组件**，可以直接嵌进任意 Web 页面。

- 纯 Go 解析 DWG（R9–R2018，零 cgo），不依赖任何 CAD 服务端
- 自研软件光栅器：抗锯齿、填充、虚线、线宽、深浅主题
- 交互：滚轮缩放、拖动平移、单击拾取、删除/撤销、适配窗口、导出 PNG
- 性能：267 万线段的复杂图纸全图光栅约 13ms（原生）/ 40ms（wasm）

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
|---|---|
| `mountCAD(el, options?)` | 挂载组件。`options.base` 指定 dist 目录 URL；`options.config` 覆盖 nsgo.json 字段。返回 `{ dispose? }`。 |
| `probe(base?)` | 只读探测 dist 是否就位，返回 `{ ok, version, wasm, wasmSize }`。 |

### 直接引用产物

`shiliu-cad-core/dist/` 是完整的 NSGo Web 产物（`nsgo.json`、wasm、loader、样式）。不想走 npm 时，把整个 `dist/` 拷到静态目录，按 `mount(el, baseURL, { config })` 的方式手动加载：

```js
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("nsgo.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

## 平台支持

| 平台 | 状态 |
|---|---|
| Web（wasm） | ✅ 已实现并验证 |
| macOS / Windows / Linux | ⏳ NSGo 支持这些 target，本组件只用 `Canvas`/`ImageSource`/指针事件等跨平台 API，但尚未逐一构建验证 |
| iOS / Android / HarmonyOS | ⏳ 同上，需要各自工具链与真机验证 |

## 构建（从源码）

组件源码在 [十六 CAD 仓库](https://github.com/jsnancy/shiliu-cad-core) 的 `cad/` 目录，需要 Go 1.27+ 与 `nsgo` 工具：

```bash
cd cad
go tool nsgo build -target web   # 产出 dist/CAD-*-web/
```

## 限制

- 当前版本只保证 **Web** 可嵌入；其他平台待验证。
- 内嵌了 5 个演示 DWG（约 9MB），因此 wasm 体积偏大；后续会改成运行时加载外部文件。
- 编辑能力目前是「选中断线 + 删除 + 撤销」；移动/复制/旋转、自定义图形与文字等 API 在后续版本提供。

## 许可

Apache-2.0。DWG 解析基于 [go-cad](https://github.com/unitedrhino/go-cad)（Apache-2.0），UI 引擎为 [NSGo](https://github.com/nsgo-dev/nsgo)（Apache-2.0）。

## 本地开发

```bash
git clone <repo> && cd shiliu-cad-core
npm pack --dry-run     # 看包内容
npm publish --access public
```

组件源码在 `../cad`（NSGo 工程）：改完 `go tool nsgo build -target web`，
把 `dist/CAD-*-web/` 同步进本包的 `dist/` 即可。

## 版本

- `0.1.1` — 支持 URL 参数 `?doc=N` 指定默认图纸；线宽按背景分档；浅色主题细线
- `0.1.0` — 首个可用版本：DWG 解析、光栅渲染、缩放平移、拾取、删除撤销、主题、导出
