# shiliu-cad-core

An embeddable **DWG preview & editing** component. DWG parsing and raster rendering are compiled to WebAssembly with [NSGo](https://github.com/nsgo-dev/nsgo), so any web page can mount a real CAD view — no CAD server, no desktop install.

English · [简体中文](https://github.com/jsnancy/shiliu-cad-core/blob/main/README_zh.md)

- **DWG in the browser** — pure-Go parser for R9–R2018 (zero cgo), running entirely in the page
- **Own software rasterizer** — anti-aliasing, solid fills, dashed linetypes, real line weights, dark and light themes
- **Interaction ready** — wheel zoom, drag pan, click-to-pick, delete / undo, fit to window, PNG export
- **Fast** — the bundled 1.5M-segment drawing rasterizes in ~26 ms in WebAssembly at a 1440×940 viewport
- **Tiny API** — `mountCAD(el, options?)` mounts the viewer and returns a handle; `probe(base?)` reports whether the dist is deployed
- **Self-contained dist** — `dist/` is a complete NSGo web build (`nsgo.json`, wasm, loader, CSS) and can be served from any static server
- **Platforms** — Web (WebAssembly) is verified today; NSGo also targets macOS / Windows / Linux / iOS / Android

## Screenshots

| Dark theme | Light theme |
| --- | --- |
| ![CAD viewer, dark theme](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![CAD viewer, light theme](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

| Pick a segment (orange highlight ring) | Zoomed detail (line weights, fills, anti-aliasing) |
| --- | --- |
| ![Segment picked in the drawing](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/pick-dark.png) | ![Zoomed CAD detail](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/zoom-dark.png) |

Screenshots use the bundled sample (`AC-02-D_t8.dwg`: 2,983 entities · 1,514,724 segments · 1,354 layers).

## Install

```bash
npm i shiliu-cad-core
```

## Usage

```html
<div id="cad" style="width:100%;height:560px"></div>
<script type="module">
  import { mountCAD } from "shiliu-cad-core";

  const handle = await mountCAD(document.getElementById("cad"), {
    // Optional: point at a CDN or a sub-path that serves dist/
    // base: "/static/shiliu-cad/",
  });
</script>
```

The host element needs a definite width and height; the component follows the container size and redraws when the window resizes.

### API

| Export | Description |
| --- | --- |
| `mountCAD(el, options?)` | Mounts the viewer into `el`. `options.base` is the URL of the dist directory (defaults to the packaged `dist/`); `options.config` overrides `nsgo.json` fields. Resolves to `{ dispose? }`. |
| `probe(base?)` | Read-only check of the dist directory. Resolves to `{ ok, version, wasm, wasmSize }` (or `{ ok: false, status/error }`). |

### Serving `dist/` yourself

`dist/` is the complete NSGo web build. If you don't want npm resolution, copy the whole folder to a static directory and mount it manually:

```js
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("nsgo.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

`dist/index.html` is a ready-made demo page when the folder is served over HTTP.

### Load your own drawing at runtime

The component reads two globals on the host page when it starts (it runs in a
same-origin iframe and falls back to `parent` when the value is not on its own window):

```js
// Drawing bytes: name is used as the toolbar title, data is a Uint8Array / ArrayBuffer
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// Initial appearance: 'dark' or 'light'; defaults to light when unset
globalThis.__shiliuCadTheme = "dark";

const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

Parsing happens on this machine; the bytes never leave the page.

## Platform support

| Platform | Status |
| --- | --- |
| Web (WebAssembly) | ✅ Implemented and verified |
| macOS / Windows / Linux | ⏳ NSGo supports these targets and the component uses only cross-platform APIs (`Canvas`, `ImageSource`, pointer events), but no per-platform build has been verified yet |
| iOS / Android / HarmonyOS | ⏳ Same as above; each target needs its own toolchain and on-device verification |

## Build from source

The component is the `cad/` NSGo project that produces this `dist/` (kept with the 十六 CAD project; only the built dist is published here). It needs Go 1.27+ and the `nsgo` tool:

```bash
go tool nsgo build -target web   # writes dist/CAD-*-web/
```

Copy `dist/CAD-*-web/` over this package's `dist/` to update the published bundle.

## Limits

- Only **Web** is verified in this release.
- The demo build embeds one 6.2 MB sample DWG, so the wasm bundle is ~27 MB (11 MB gzip / 8 MB brotli); external drawings are injected at runtime through the globals above, so no rebuild is needed.
- Editing currently covers pick + delete + undo. Move / copy / rotate, custom shapes and text APIs come in later versions.

## License

Apache-2.0. DWG parsing is based on [go-cad](https://github.com/unitedrhino/go-cad) (Apache-2.0); the UI engine is [NSGo](https://github.com/nsgo-dev/nsgo) (Apache-2.0).

## Development

```bash
git clone https://github.com/jsnancy/shiliu-cad-core.git && cd shiliu-cad-core
npm pack --dry-run      # inspect package contents
npm publish --access public
```

## Version history

- `0.1.5` — drawings can be loaded at runtime (`__shiliuCadDWG`); initial theme comes from the host (`__shiliuCadTheme`); toolbar and status bar restyled to match the Guizang Swiss look of the embedding panel
- `0.1.4` — Chinese guide renamed to `README_zh.md`, so the npm page shows the English README
- `0.1.3` — English + Chinese README with screenshots; docs refreshed against the current build
- `0.1.2` — the demo embeds a single public sample drawing; dist rebuilt from source
- `0.1.1` — `?doc=N` URL parameter picks the default drawing; line weights scale with the background; thinner lines on the light theme
- `0.1.0` — first release: DWG parsing, raster rendering, zoom / pan, pick, delete / undo, themes, PNG export
