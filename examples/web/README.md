# Web 示例

`index.html` 是一个单文件示例，演示 `shiliu-cad-core` 的浏览器集成：

选择或拖入图纸 → 本机 WASM 解码 → GPU 渲染，带进度、主题切换（深色 / 浅色）、
文件信息与错误提示。不引入构建工具，直接打开源码即可阅读和修改。

## 运行

在**仓库根**起一个静态服务（不要用 `file://` 打开，ES 模块和 wasm 需要 HTTP）：

```bash
python3 -m http.server 8000
# 浏览器打开 http://127.0.0.1:8000/examples/web/
```

页面按下面的顺序找核心：

1. 仓库根的 `index.js`（它默认指向同级的 `dist/`）——同源加载，解析 worker 可用；
2. 回退 npm CDN：jsdelivr → unpkg（版本见页面脚本顶部的 `VERSION`）。

可选参数：`?base=/path/to/dist/` 指定别的 `dist` 目录（与 `mountCAD` 的 `base` 同义）。

## 和 dist 的关系

示例不打包、不构建，直接用仓库里的 `dist/`（`mount.js`、`cads_web_bg.wasm`、
`parse-worker.js`）。改完 Rust 后按根 README 的 “Rebuilding the bundle” 重新生成
`dist/`，刷新页面即可。

## 限制

- 当前 `dist/` 的格式嗅探只认 DWG（AC1018 / AC1024）与 `.cads` 字节，DXF 字节解析尚未启用；
  选 `.dxf` 会得到明确的错误提示。
- 跨域 CDN 下浏览器会拦截 module worker，自动回退主线程解析（文件卡会显示
  `WASM · 主线程`）。同源部署时 worker 正常启用。
- 0.2.6 的 `auto` 后端在 WebGPU 无适配器时不会自动回落，示例页在页面层捕获后
  改用 `{ backend: "webgl2" }` 重试。
