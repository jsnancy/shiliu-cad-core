# shiliu-cad-core

An embeddable **DWG / DXF viewer** whose parser and renderer are written in Rust and
compiled to WebAssembly. Everything runs inside the page: no CAD server, no desktop
install, no native runtime.

English · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · [العربية](README.ar.md)

## Screenshots

| Dark | Light |
| --- | --- |
| ![CAD viewer, dark theme](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![CAD viewer, light theme](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

Both shots show the packaged sample `AC-02-D_t8.dwg`: 3,431,058 segments · 1,902 texts ·
2,261 fills, opened by the bare viewer at 1200×760.

![Zoomed floor plan with a picked segment and an alt-click measurement](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/detail.png)

Zoomed into a floor plan: one picked segment is highlighted, and two `Alt`/`Option`
clicks print the measured distance and bearing. `Esc` clears both.

## What it does

- **Rust parser, in the browser** — DWG (R2004 / R2010 container families) and ASCII DXF,
  with entities, layer colors, linetypes, lineweights and text decoded in the page
- **GPU rendering** — wgpu (WebGPU; WebGL2 fallback), instanced 24-byte segments,
  analytic hatch fills, Canvas2D text layer
- **Worker parsing** — decode / expand / chunk run in a module worker; the main thread only
  uploads and renders, so large drawings keep the page interactive while loading
- **Blocked scene** — the `.cads` v3 format splits a drawing into 64×64 chunks so
  pan/zoom only redraws through per-chunk culling instead of re-rasterizing the page
- **Pick and measure** — click a segment to highlight it (Shift/Cmd adds to the set, up
  to 64); `Alt`/`Option` click two points to read distance and bearing; `Esc` clears
- **Small dist** — the wasm binary is ~3.6 MB (≈1.1 MB gzip); a 350K-segment drawing
  renders in ~2.3 ms at 1440×940 on an Apple M5
- **Tiny API** — `mountCAD(el, options?)` mounts the viewer; `probe(base?)` reads the
  dist manifest

## Performance (M5 / Metal, 1440×940, real drawings)

| fixture | segments | texts | fills | frame | wasm heap peak |
| --- | --- | --- | --- | --- | --- |
| AC-02-D_t8.dwg (6.2 MB) | 3,431,058 | 1,902 | 2,261 | 9.6 ms | 98 MB |
| AC-02-ES_t8.dwg (1.3 MB) | 5,009,197 | 6,531 | 790 | 14.3 ms | 124 MB |

Frame times are single-frame render times at that viewport. Opening AC-02-D spends about
30 ms decoding inside the worker before the first upload, so the main thread is never
busy for the whole load, and the scene settles at ~98 MB of wasm heap.

## Usage

```js
import { mountCAD } from "shiliu-cad-core";

const handle = await mountCAD(document.getElementById("cad"), {
  // Optional: point at a CDN or a sub-path that serves dist/
  // base: "/static/shiliu-cad/",
});
handle.dispose?.();
```

The viewer fills its host element and handles wheel zoom (cursor-anchored), drag pan,
double-click fit and touch pinch. Colors come from the drawing's own layer colors; the
theme only switches the background.

### Your own drawing

```js
// Drawing bytes: name is used for the label, data is a Uint8Array / ArrayBuffer
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// Initial appearance: "dark" or "light"; the viewer defaults to dark when unset
globalThis.__shiliuCadTheme = "light";

// Low-level path: load the manifest yourself and call mount() directly.
// mountCAD() does this for you and keeps the same globals working.
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("manifest.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

Parsing happens on this machine; the bytes never leave the page. Without
`__shiliuCadDWG` the viewer opens the packaged sample, or whatever `config.sample` /
`config.src` points at (`config` overrides the fields of `manifest.json`).

## API

| export | description |
| --- | --- |
| `mountCAD(el, options?)` | Mounts the viewer into `el`. `options.base` is the URL of the dist directory (defaults to the packaged `dist/`); `options.config` overrides `manifest.json`. Resolves to `{ dispose? }`. |
| `probe(base?)` | Fetches the dist manifest and resolves to it (`version`, `wasm`, `wasmSize`, `sample`, …); throws when `manifest.json` is missing. |

## dist

`dist/` is a complete static build:

| file | role |
| --- | --- |
| `manifest.json` | manifest (loader, wasm, glue, worker, sample) |
| `mount.js` | entry: `mount(host, base, { config, doc })` |
| `cads_web.js` + `cads_web_bg.wasm` | wasm-bindgen glue and the Rust kernel |
| `parse-worker.js` | module worker for decode / expand / chunk |
| `sample.dwg` | built-in sample drawing (6.2 MB), opened when no bytes are injected |

Serve it from any static host; `mountCAD` only needs the dist URL. The unpacked dist is
about 10 MB (3.6 MB wasm, 6.2 MB sample, ~180 KB of JS); a self-hosted copy can drop
`sample.dwg` when every mount injects its own bytes.

## Source layout

The published package carries a prebuilt `dist/`; the renderer itself is this Rust workspace:

| path | role |
| --- | --- |
| `crates/cads` | scene model and the `.cads` v3 blocked format (64×64 chunks, per-chunk culling) |
| `crates/cads-gpu` | wgpu renderer: instanced segments, hatch fills, Canvas2D text layer |
| `crates/dwg-rs` | DWG parser (R2004 / R2010) and the `dwg-rs` exporter CLI |
| `crates/dxf-rs` | ASCII DXF parser |
| `crates/cads-web` | wasm-bindgen kernel, `mount.js`, `parse-worker.js`, `tools/pack-dist.sh` |
| `crates/cads-cli` | small inspector for a `.cads` file |
| `dist/` | the prebuilt bundle published to npm |
| `index.js` | the npm entry point (`mountCAD`, `probe`) |

Rebuilding the bundle needs the wasm target and the matching bindgen CLI:

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130
CADS_WEB_SAMPLE_DWG=/path/to/drawing.dwg ./crates/cads-web/tools/pack-dist.sh
```

`--no-build` re-assembles `dist/` from an existing `pkg/` without recompiling.

## Limits

- DWG support covers the R2004 and R2010 container families (AC1018 / AC1024).
- DXF SPLINE, 3DFACE, IMAGE/xref, ELLIPSE as standalone entity, and SHX fonts are not
  drawn yet; hatch pattern fills are drawn analytically at 45°.
- `Image` entities inside DWG files that reference external raster files are not drawn
  (the bitmap data lives outside the DWG).
- A single scene is bounded by the wasm32 address space. Segments are produced at viewport
  precision, so among the seven real drawings measured the largest (ES) yields 766K
  segments with a 60.9 MB wasm heap peak.

## License

Apache-2.0.
