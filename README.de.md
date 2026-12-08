# shiliu-cad-core

Ein einbettbarer **DWG-/DXF-Viewer**, dessen Parser und Renderer in Rust geschrieben und zu
WebAssembly kompiliert sind. Alles läuft innerhalb der Seite: kein CAD-Server, keine
Desktop-Installation, keine native Laufzeit.

[English](README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · Deutsch · [Français](README.fr.md) · [العربية](README.ar.md)

## Screenshots

| Dunkel | Hell |
| --- | --- |
| ![CAD-Viewer, dunkles Design](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![CAD-Viewer, helles Design](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

Beide Aufnahmen zeigen das mitgelieferte Beispiel `AC-02-D_t8.dwg`: 3,431,058 Segmente ·
1,902 Texte · 2,261 Füllungen, geöffnet vom reinen Viewer in einem 1200×760 großen Viewport.

![Vergrößerter Grundriss mit einem ausgewählten Segment und einer Messung per Alt-Klick](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/detail.png)

Hineingezoomt in einen Grundriss: Ein ausgewähltes Segment ist hervorgehoben, und zwei
`Alt`/`Option`-Klicks geben die gemessene Distanz und den Azimut aus. `Esc` hebt beides auf.

## Funktionen

- **Rust-Parser im Browser** — DWG (Container-Familien R2004 / R2010) und ASCII-DXF, mit
  Entitäten, Layerfarben, Linientypen, Linienstärken und Texten, die in der Seite dekodiert werden
- **GPU-Rendering** — wgpu (WebGPU; WebGL2 als Fallback), instanzierte 24-Byte-Segmente,
  analytische Schraffurfüllungen, Canvas2D-Textlayer
- **Parsing im Worker** — Dekodieren / Expandieren / Chunking laufen in einem Module-Worker;
  der Hauptthread lädt nur hoch und rendert, sodass große Zeichnungen die Seite während des
  Ladens bedienbar halten
- **Geblockte Szene** — das Format `.cads` v3 teilt eine Zeichnung in 64×64 Chunks, sodass
  Schwenken/Zoomen nur über Culling pro Chunk neu zeichnet, statt die Seite neu zu rastern
- **Auswählen und Messen** — klicken Sie auf ein Segment, um es hervorzuheben (Shift/Cmd
  ergänzt die Auswahl, bis zu 64); ein `Alt`/`Option`-Klick auf zwei Punkte liest Distanz und
  Azimut; `Esc` hebt die Auswahl auf
- **Kleines dist** — die wasm-Binary ist ~3.6 MB (≈1.1 MB gzip); eine Zeichnung mit 350K
  Segmenten rendert in ~2,3 ms bei 1440×940 auf einem Apple M5
- **Winzige API** — `mountCAD(el, options?)` bindet den Viewer ein; `probe(base?)` liest das
  dist-Manifest

## Performance (M5 / Metal, 1440×940, echte Zeichnungen)

| Fixture | Segmente | Texte | Füllungen | Frame | wasm-Heap-Spitze |
| --- | --- | --- | --- | --- | --- |
| AC-02-D_t8.dwg (6.2 MB) | 3,431,058 | 1,902 | 2,261 | 9.6 ms | 98 MB |
| AC-02-ES_t8.dwg (1.3 MB) | 5,009,197 | 6,531 | 790 | 14.3 ms | 124 MB |

Frame-Zeiten sind Einzelbild-Renderzeiten bei diesem Viewport. Das Öffnen von AC-02-D
verbringt etwa 30 ms mit Dekodieren im Worker vor dem ersten Upload, sodass der Hauptthread
während der gesamten Ladezeit nie beschäftigt ist; die Szene pendelt sich bei ~98 MB
wasm-Heap ein.

## Verwendung

```js
import { mountCAD } from "shiliu-cad-core";

const handle = await mountCAD(document.getElementById("cad"), {
  // Optional: auf ein CDN oder einen Unterpfad zeigen, der dist/ ausliefert
  // base: "/static/shiliu-cad/",
});
handle.dispose?.();
```

Der Viewer füllt sein Host-Element aus und übernimmt Rad-Zoom (am Cursor verankert),
Drag-Pan, Doppelklick-Fit und Touch-Pinch. Die Farben stammen aus den Layerfarben der
Zeichnung selbst; das Theme schaltet nur den Hintergrund um.

### Ihre eigene Zeichnung

```js
// Zeichnungsbytes: name dient als Beschriftung, data ist ein Uint8Array / ArrayBuffer
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// Anfangsdarstellung: "dark" oder "light"; ohne Angabe startet der Viewer dunkel
globalThis.__shiliuCadTheme = "light";

// Low-Level-Weg: das Manifest selbst laden und mount() direkt aufrufen.
// mountCAD() erledigt das für Sie und lässt dieselben Globals funktionieren.
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("manifest.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

Das Parsen geschieht auf diesem Rechner; die Bytes verlassen die Seite nie. Ohne
`__shiliuCadDWG` öffnet der Viewer das mitgelieferte Beispiel oder das, worauf
`config.sample` / `config.src` zeigt (`config` überschreibt die Felder von `manifest.json`).

## API

| Export | Beschreibung |
| --- | --- |
| `mountCAD(el, options?)` | Bindet den Viewer in `el` ein. `options.base` ist die URL des dist-Verzeichnisses (standardmäßig das mitgelieferte `dist/`); `options.config` überschreibt `manifest.json`. Löst zu `{ dispose? }` auf. |
| `probe(base?)` | Ruft das dist-Manifest ab und löst dazu auf (`version`, `wasm`, `wasmSize`, `sample`, …); wirft einen Fehler, wenn `manifest.json` fehlt. |

## dist

`dist/` ist ein vollständiger statischer Build:

| Datei | Rolle |
| --- | --- |
| `manifest.json` | Manifest (loader, wasm, glue, worker, sample) |
| `mount.js` | Einstieg: `mount(host, base, { config, doc })` |
| `cads_web.js` + `cads_web_bg.wasm` | wasm-bindgen-Glue und der Rust-Kernel |
| `parse-worker.js` | Module-Worker für Dekodieren / Expandieren / Chunking |
| `sample.dwg` | eingebaute Beispielzeichnung (6.2 MB), wird ohne injizierte Bytes geöffnet |

Sie können es von jedem statischen Host ausliefern; `mountCAD` benötigt nur die dist-URL. Der
entpackte dist umfasst etwa 10 MB (3.6 MB wasm, 6.2 MB Beispiel, ~180 KB JS);
eine selbst gehostete Kopie kann `sample.dwg` weglassen, wenn jeder Mount seine eigenen Bytes
injiziert.

## Quellstruktur

Das veröffentlichte Paket enthält ein vorgebautes `dist/`; der Renderer selbst liegt in diesem Rust-Workspace:

| Pfad | Rolle |
| --- | --- |
| `crates/cads` | Szenenmodell und das blockweise `.cads`-v3-Format (64×64-Blöcke, Culling pro Block) |
| `crates/cads-gpu` | wgpu-Renderer: instanzierte Segmente, Schraffurfüllungen, Canvas2D-Textlayer |
| `crates/dwg-rs` | DWG-Parser (R2004 / R2010) und die `dwg-rs`-Export-CLI |
| `crates/dxf-rs` | ASCII-DXF-Parser |
| `crates/cads-web` | wasm-bindgen-Kern, `mount.js`, `parse-worker.js`, `tools/pack-dist.sh` |
| `crates/cads-cli` | kleines Werkzeug für `.cads`-Dateien |
| `dist/` | das vorgebaute, auf npm veröffentlichte Bundle |
| `index.js` | npm-Einstiegspunkt (`mountCAD`, `probe`) |

Ein Neubau braucht das wasm-Ziel und die passende bindgen-CLI:

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130
CADS_WEB_SAMPLE_DWG=/path/to/drawing.dwg ./crates/cads-web/tools/pack-dist.sh
```

`--no-build` setzt `dist/` aus einem vorhandenen `pkg/` neu zusammen.

## Grenzen

- Die DWG-Unterstützung deckt die Container-Familien R2004 und R2010 ab (AC1018 / AC1024).
- DXF SPLINE, 3DFACE, IMAGE/xref, ELLIPSE als eigenständige Entität und SHX-Schriften werden
  noch nicht gezeichnet; Schraffurmuster werden analytisch unter 45° gezeichnet.
- `Image`-Entitäten in DWG-Dateien, die auf externe Rasterdateien verweisen, werden nicht
  gezeichnet (die Bitmap-Daten liegen außerhalb der DWG).
- Eine einzelne Szene ist durch den wasm32-Adressraum begrenzt. Segmente entstehen in
  Viewport-Präzision; bei den sieben echten Zeichnungen liefert selbst die größte (ES) nur
  766K Segmente bei 60,9 MB wasm-Heap-Spitze.

## Lizenz

Apache-2.0.
