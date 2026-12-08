# shiliu-cad-core

[English](README.md) · [简体中文](README.zh-CN.md) · 繁體中文 · [日本語](README.ja.md) · [한국어](README.ko.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [العربية](README.ar.md)

可嵌入的 **DWG / DXF 檢視器**：解析器與渲染器以 Rust 撰寫並編譯為 WebAssembly，全部在頁面內執行——不需要 CAD 伺服器、不需要桌面安裝，也不依賴任何原生執行環境。

## 截圖

| 深色 | 淺色 |
| --- | --- |
| ![CAD 檢視器，深色主題](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![CAD 檢視器，淺色主題](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

兩張截圖都是套件內附的範例圖面 `AC-02-D_t8.dwg`，由檢視器本體在 1200×760 開啟：3,431,058 個線段 · 1,902 段文字 · 2,261 處填滿。

![放大後的平面圖，其中一個線段被選取，並以 Alt 點擊進行量測](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/detail.png)

放大到平面圖：被選取的線段會高亮，以 `Alt`/`Option` 點擊兩次會標出量測的距離與方位角，`Esc` 可一併清除。

## 功能

- **瀏覽器內的 Rust 解析器**——DWG（R2004 / R2010 容器家族）與 ASCII DXF，實體、圖層顏色、線型、線寬與文字都在頁面內解碼
- **GPU 渲染**——wgpu（WebGPU；WebGL2 備援）、24 位元組的實例化線段、解析式剖面線填滿、Canvas2D 文字層
- **Worker 解析**——解碼 / 展開 / 分塊在 module worker 中執行；主執行緒只負責上傳與渲染，因此大型圖面載入期間頁面仍保持可互動
- **分塊場景**——`.cads` v3 格式把圖面切成 64×64 個分塊，平移／縮放只以逐塊剔除的方式重繪，不必把整頁重新點陣化
- **選取與量測**——點擊線段即可高亮（Shift/Cmd 可累加，最多 64 個）；以 `Alt`/`Option` 點擊兩個點可讀出距離與方位角；`Esc` 清除
- **精簡的 dist**——wasm 二進位檔約 3.6 MB（gzip 後約 1.1 MB）；35 萬段的圖面在 Apple M5 上以 1440×940 渲染約需 2.3 ms（細分按視口精度出圖，已無固定角下限）
- **極簡 API**——`mountCAD(el, options?)` 掛載檢視器；`probe(base?)` 讀取 dist 清單

## 效能（M5 / Metal，1440×940，真實圖面）

| 圖面 | 線段 | 文字 | 填滿 | 幀時間 | wasm 堆積峰值 |
| --- | --- | --- | --- | --- | --- |
| AC-02-D_t8.dwg（6.2 MB） | 3,431,058 | 1,902 | 2,261 | 9.6 ms | 98 MB |
| AC-02-ES_t8.dwg（1.3 MB） | 5,009,197 | 6,531 | 790 | 14.3 ms | 124 MB |

幀時間是該視埠下的單幀渲染時間。開啟 AC-02-D 時，首次上傳前約有 30 ms 花在 worker 內解碼，因此主執行緒不會在整段載入期間忙碌，場景最後穩定在約 98 MB 的 wasm 堆積。

## 用法

```js
import { mountCAD } from "shiliu-cad-core";

const handle = await mountCAD(document.getElementById("cad"), {
  // 選填：指向提供 dist/ 服務的 CDN 或子路徑
  // base: "/static/shiliu-cad/",
});
handle.dispose?.();
```

檢視器會填滿其宿主元素，並處理以游標為錨點的滾輪縮放、拖曳平移、雙擊 fit 與觸控雙指縮放。顏色來自圖面本身的圖層顏色；主題只切換背景。

### 自己的圖面

```js
// 圖面位元組：name 用作標籤，data 是 Uint8Array / ArrayBuffer
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// 初始外觀："dark" 或 "light"；未設定時檢視器預設為深色
globalThis.__shiliuCadTheme = "light";

// 低階路徑：自行載入清單並直接呼叫 mount()。
// mountCAD() 會代為完成這些步驟，並讓相同的全域變數繼續運作。
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("manifest.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

解析在這台機器上完成；位元組不會離開頁面。未提供 `__shiliuCadDWG` 時，檢視器會開啟套件內附的範例，或 `config.sample` / `config.src` 所指的圖面（`config` 會覆寫 `manifest.json` 的欄位）。

## API

| 匯出 | 說明 |
| --- | --- |
| `mountCAD(el, options?)` | 將檢視器掛載到 `el`。`options.base` 是 dist 目錄的 URL（預設為套件內附的 `dist/`）；`options.config` 會覆寫 `manifest.json`。解析為 `{ dispose? }`。 |
| `probe(base?)` | 取回 dist 清單並解析（`version`、`wasm`、`wasmSize`、`sample` 等）；`manifest.json` 不存在時會拋出錯誤。 |

## dist

`dist/` 是完整的靜態建置：

| 檔案 | 作用 |
| --- | --- |
| `manifest.json` | 清單（loader、wasm、glue、worker、sample） |
| `mount.js` | 進入點：`mount(host, base, { config, doc })` |
| `cads_web.js` + `cads_web_bg.wasm` | wasm-bindgen glue 與 Rust 核心 |
| `parse-worker.js` | 負責解碼 / 展開 / 分塊的 module worker |
| `sample.dwg` | 內建範例圖面（6.2 MB），未注入任何位元組時開啟 |

從任何靜態主機提供即可；`mountCAD` 只需要 dist 的 URL。解開後的 dist 約 10 MB（wasm 3.6 MB、範例 6.2 MB、JS 約 180 KB）；若每次掛載都會注入自己的位元組，自架副本可以移除 `sample.dwg`。

## 原始碼結構

npm 套件裡帶的是預先建置的 `dist/`，渲染器本身就在這個儲存庫的 Rust 工作區裡：

| 路徑 | 作用 |
| --- | --- |
| `crates/cads` | 場景模型與 `.cads` v3 分塊格式（64×64 塊、分塊剔除） |
| `crates/cads-gpu` | wgpu 渲染器：實例化線段、填充、Canvas2D 文字層 |
| `crates/dwg-rs` | DWG 解析（R2004 / R2010）與 `dwg-rs` 匯出命令列 |
| `crates/dxf-rs` | ASCII DXF 解析 |
| `crates/cads-web` | wasm-bindgen 內核、`mount.js`、`parse-worker.js`、`tools/pack-dist.sh` |
| `crates/cads-cli` | 只看 `.cads` 檔案資訊的小工具 |
| `dist/` | 發佈到 npm 的預先建置產物 |
| `index.js` | npm 入口（`mountCAD`、`probe`） |

重新建置需要 wasm 目標與對應版本的 bindgen：

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130
CADS_WEB_SAMPLE_DWG=/path/to/drawing.dwg ./crates/cads-web/tools/pack-dist.sh
```

`--no-build` 重用現有 `pkg/`，只重新組裝 `dist/`。

## 限制

- DWG 涵蓋 R2004 與 R2010 容器家族（AC1018 / AC1024）。
- DXF 的 SPLINE、3DFACE、IMAGE/外部參考、獨立實體 ELLIPSE 與 SHX 字型尚未繪製；剖面線圖案填滿以 45° 解析式繪製。
- DWG 檔案中參照外部光柵檔案的 `Image` 實體不會繪製（點陣圖資料位於 DWG 之外）。
- 單一場景受 wasm32 位址空間限制；細分按視口精度出圖後，實測 7 張真圖裡段數最多的 ES 為 76.6 萬段（wasm 堆峰值 60.9 MB）。

## 授權

Apache-2.0.
