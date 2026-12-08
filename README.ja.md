# shiliu-cad-core

[English](README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · 日本語 · [한국어](README.ko.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [العربية](README.ar.md)

Rust で書かれ WebAssembly にコンパイルされたパーサーとレンダラーを備えた、埋め込み可能な **DWG / DXF ビューア**です。すべてがページ内で動作するため、CAD サーバーもデスクトップへのインストールもネイティブランタイムも不要です。

## スクリーンショット

| ダーク | ライト |
| --- | --- |
| ![CAD ビューア（ダークテーマ）](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![CAD ビューア（ライトテーマ）](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

どちらの画像も、同梱のサンプル `AC-02-D_t8.dwg` を 1200×760 でビューア本体が開いたものです：3,431,058 セグメント · 1,902 テキスト · 2,261 塗りつぶし。

![選択したセグメントと Alt クリックによる計測を含む、拡大した平面図](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/detail.png)

平面図を拡大したものです。選択した 1 つのセグメントがハイライトされ、`Alt`/`Option` を押しながら 2 点をクリックすると、計測した距離と方位角が表示されます。`Esc` を押すと両方とも消去されます。

## 機能

- **ブラウザ内の Rust パーサー** — DWG（R2004 / R2010 コンテナファミリー）と ASCII DXF に対応し、エンティティ、レイヤ色、線種、線幅、テキストをページ内でデコードします
- **GPU レンダリング** — wgpu（WebGPU。WebGL2 フォールバック）、24 バイトのインスタンス化セグメント、解析的なハッチ塗りつぶし、Canvas2D テキストレイヤ
- **Worker による解析** — デコード / 展開 / チャンク化は module worker で実行され、メインスレッドはアップロードと描画のみを行うため、大きな図面の読み込み中もページは操作可能なままです
- **チャンク化されたシーン** — `.cads` v3 形式は図面を 64×64 のチャンクに分割するため、パン／ズームはページ全体を再ラスタライズせず、チャンク単位のカリングによる再描画だけになります
- **選択と計測** — セグメントをクリックするとハイライトされます（Shift/Cmd で追加、最大 64 個）。`Alt`/`Option` を押しながら 2 点をクリックすると距離と方位角を読み取れます。`Esc` で消去されます
- **小さな dist** — wasm バイナリは約 3.6 MB（gzip で約 1.1 MB）です。35 万セグメントの図面は Apple M5 上で 1440×940 なら約 2.3 ms でレンダリングされます（セグメントはビューポート精度で生成され、固定の角度下限はありません）
- **最小限の API** — `mountCAD(el, options?)` がビューアをマウントし、`probe(base?)` が dist のマニフェストを読み取ります

## パフォーマンス（M5 / Metal、1440×940、実図面）

| 図面 | セグメント | テキスト | 塗りつぶし | フレーム | wasm ヒープピーク |
| --- | --- | --- | --- | --- | --- |
| AC-02-D_t8.dwg（6.2 MB） | 3,431,058 | 1,902 | 2,261 | 9.6 ms | 98 MB |
| AC-02-ES_t8.dwg（1.3 MB） | 5,009,197 | 6,531 | 790 | 14.3 ms | 124 MB |

フレーム時間はそのビューポートでの単一フレームのレンダリング時間です。AC-02-D を開くと、最初のアップロード前に約 30 ms が worker 内のデコードに費やされるため、メインスレッドが読み込み全体にわたってビジーになることはなく、シーンは約 98 MB の wasm ヒープで落ち着きます。

## 使い方

```js
import { mountCAD } from "shiliu-cad-core";

const handle = await mountCAD(document.getElementById("cad"), {
  // 任意: dist/ を配信する CDN またはサブパスを指定します
  // base: "/static/shiliu-cad/",
});
handle.dispose?.();
```

ビューアはホスト要素いっぱいに表示され、カーソルを基準にしたホイールズーム、ドラッグによるパン、ダブルクリックによる fit、タッチのピンチ操作を処理します。色は図面自体のレイヤ色に由来し、テーマは背景のみを切り替えます。

### 自分の図面を使う

```js
// 図面のバイト列: name はラベルに使われ、data は Uint8Array / ArrayBuffer です
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// 初期表示: "dark" または "light"。未設定の場合、ビューアはダークになります
globalThis.__shiliuCadTheme = "light";

// 低レベルな方法: マニフェストを自分で読み込み、mount() を直接呼び出します。
// mountCAD() はこれを代行し、同じグローバル変数がそのまま使えます。
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("manifest.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

解析はこのマシン上で行われ、バイト列がページの外に出ることはありません。`__shiliuCadDWG` がない場合、ビューアは同梱のサンプル、または `config.sample` / `config.src` が指す図面を開きます（`config` は `manifest.json` のフィールドを上書きします）。

## API

| エクスポート | 説明 |
| --- | --- |
| `mountCAD(el, options?)` | ビューアを `el` にマウントします。`options.base` は dist ディレクトリの URL（既定は同梱の `dist/`）で、`options.config` は `manifest.json` を上書きします。`{ dispose? }` に解決されます。 |
| `probe(base?)` | dist のマニフェストを取得して解決します（`version`、`wasm`、`wasmSize`、`sample` など）。`manifest.json` がない場合は例外をスローします。 |

## dist

`dist/` は完全な静的ビルドです：

| ファイル | 役割 |
| --- | --- |
| `manifest.json` | マニフェスト（loader、wasm、glue、worker、sample） |
| `mount.js` | エントリ: `mount(host, base, { config, doc })` |
| `cads_web.js` + `cads_web_bg.wasm` | wasm-bindgen の glue と Rust カーネル |
| `parse-worker.js` | デコード / 展開 / チャンク化を行う module worker |
| `sample.dwg` | 組み込みのサンプル図面（6.2 MB）。バイト列が注入されていないときに開かれます |

任意の静的ホストから配信できます。`mountCAD` に必要なのは dist の URL だけです。展開後の dist は約 10 MB（wasm 3.6 MB、サンプル 6.2 MB、JS 約 180 KB）です。すべてのマウントが独自のバイト列を注入する場合、セルフホストしたコピーから `sample.dwg` を削除できます。

## ソース構成

公開パッケージに入っているのはビルド済みの `dist/` で、レンダラ本体はこのリポジトリの Rust ワークスペースにあります。

| パス | 役割 |
| --- | --- |
| `crates/cads` | シーンモデルと `.cads` v3 ブロック形式（64×64 ブロック、ブロック単位のカリング） |
| `crates/cads-gpu` | wgpu レンダラ：インスタンス化した線分、ハッチの塗り、Canvas2D テキスト層 |
| `crates/dwg-rs` | DWG 解析（R2004 / R2010）と `dwg-rs` 書き出し CLI |
| `crates/dxf-rs` | ASCII DXF 解析 |
| `crates/cads-web` | wasm-bindgen カーネル、`mount.js`、`parse-worker.js`、`tools/pack-dist.sh` |
| `crates/cads-cli` | `.cads` ファイルの情報を表示する小さなツール |
| `dist/` | npm に公開するビルド済みバンドル |
| `index.js` | npm のエントリポイント（`mountCAD`、`probe`） |

再ビルドには wasm ターゲットと対応する bindgen CLI が必要です。

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130
CADS_WEB_SAMPLE_DWG=/path/to/drawing.dwg ./crates/cads-web/tools/pack-dist.sh
```

`--no-build` は既存の `pkg/` を再利用し、`dist/` だけを組み直します。

## 制限

- DWG は R2004 と R2010 のコンテナファミリー（AC1018 / AC1024）を対象としています。
- DXF の SPLINE、3DFACE、IMAGE/xref、単独エンティティとしての ELLIPSE、SHX フォントはまだ描画されません。ハッチパターンの塗りつぶしは 45° で解析的に描画されます。
- DWG ファイル内で外部ラスタファイルを参照する `Image` エンティティは描画されません（ビットマップデータは DWG の外部にあります）。
- 1 つのシーンは wasm32 のアドレス空間によって制限されます。セグメントはビューポート精度で生成されるため、実測した実図面 7 枚では最大の ES でも 76.6 万セグメント（wasm ヒープピーク 60.9 MB）です。

## ライセンス

Apache-2.0.
