# shiliu-cad-core

An embeddable **DWG preview & editing** component. DWG parsing and raster rendering are
compiled to WebAssembly with [NSGo](https://github.com/nsgo-dev/nsgo), so any page can
mount a real CAD view — no CAD server, no desktop install.

English · [简体中文](README_zh.md)

- **DWG in the browser** — pure-Go parser for R9–R2018 (zero cgo), running in the page
- **Own rasterizer** — anti-aliasing, solid fills, dashed linetypes, real line weights
- **Interaction ready** — wheel zoom, drag pan, click-to-pick, delete / undo, fit, PNG export
- **Fast** — the bundled 1.5M-segment drawing rasterizes in ~26 ms at a 1440×940 viewport
- **Tiny API** — `mountCAD(el, options?)` mounts the viewer; `probe(base?)` checks the dist
- **Self-contained dist** — `dist/` is a complete NSGo web build, servable from any static host
- **Your own drawings** — hand the component bytes at startup, no rebuild needed

## Screenshots

| Dark theme | Light theme |
| --- | --- |
| ![CAD viewer, dark theme](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![CAD viewer, light theme](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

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

The host element needs a definite width and height; the component follows the container
size and redraws when the window resizes.

### API

| Export | Description |
| --- | --- |
| `mountCAD(el, options?)` | Mounts the viewer into `el`. `options.base` is the URL of the dist directory (defaults to the packaged `dist/`); `options.config` overrides `nsgo.json`. Resolves to `{ dispose? }`. |
| `probe(base?)` | Read-only check of the dist directory. Resolves to `{ ok, version, wasm, wasmSize }` (or `{ ok: false, status/error }`). |

### Load your own drawing

The component reads two globals on the host page when it starts. It runs in a
same-origin iframe, so it falls back to `parent` when the value is not on its own window.

```js
// Drawing bytes: name is used as the toolbar title, data is a Uint8Array / ArrayBuffer
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// Initial appearance: 'dark' or 'light'; defaults to light when unset
globalThis.__shiliuCadTheme = "dark";

const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

Parsing happens on this machine; the bytes never leave the page.

### Serving `dist/` yourself

`dist/` is the complete NSGo web build. Copy the folder to a static directory and mount
it manually:

```js
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("nsgo.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

`dist/index.html` is a ready-made demo page when the folder is served over HTTP.

## Build from source

The component is the `cad/` NSGo project that produces this `dist/`. It needs Go 1.27+
and the `nsgo` tool:

```bash
go tool nsgo build -target web   # writes dist/CAD-*-web/
```

Copy `dist/CAD-*-web/` over this package's `dist/` to update the published bundle.

## Limits

- Web (WebAssembly) is the only verified target; NSGo also targets macOS / Windows /
  Linux / iOS / Android, but those builds are not verified yet.
- The demo embeds one 6.2 MB sample DWG, so the wasm is ~27 MB (11 MB gzip / 8 MB
  brotli). External drawings are injected at runtime, so no rebuild is needed for them.
- Editing covers pick + delete + undo; move / copy / rotate and drawing APIs come later.

## License

Apache-2.0. DWG parsing is based on [go-cad](https://github.com/unitedrhino/go-cad)
(Apache-2.0); the UI engine is [NSGo](https://github.com/nsgo-dev/nsgo) (Apache-2.0).

## Version history

- `0.1.5` — drawings can be loaded at runtime (`__shiliuCadDWG`); initial theme from the host (`__shiliuCadTheme`); toolbar and status bar restyled to the Guizang Swiss look
- `0.1.4` — Chinese docs moved to `README_zh.md` so npm shows the English README
- `0.1.3` — bilingual README with screenshots; docs refreshed against the build
- `0.1.2` — the demo embeds a single public sample drawing; dist rebuilt from source
- `0.1.1` — `?doc=N` picks the default drawing; line weights follow the background
- `0.1.0` — first release: parsing, rendering, zoom / pan, pick, delete / undo, themes, PNG export
