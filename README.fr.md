# shiliu-cad-core

Un **visualiseur DWG / DXF** intégrable dont l'analyseur et le moteur de rendu sont écrits en
Rust et compilés en WebAssembly. Tout s'exécute dans la page : pas de serveur CAO, pas
d'installation sur poste, aucune exécution native.

[English](README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · [Deutsch](README.de.md) · Français · [العربية](README.ar.md)

## Captures d'écran

| Sombre | Clair |
| --- | --- |
| ![Visualiseur CAO, thème sombre](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![Visualiseur CAO, thème clair](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

Les deux captures montrent l'exemple fourni `AC-02-D_t8.dwg` : 3,431,058 segments · 1,902
textes · 2,261 remplissages, ouvert par le visualiseur seul dans un viewport de 1200×760.

![Plan d'étage agrandi avec un segment sélectionné et une mesure par Alt-clic](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/detail.png)

Zoom sur un plan d'étage : un segment sélectionné est mis en évidence, et deux clics
`Alt`/`Option` affichent la distance et le gisement mesurés. `Esc` efface les deux.

## Fonctionnalités

- **Analyseur Rust, dans le navigateur** — DWG (familles de conteneurs R2004 / R2010) et DXF
  ASCII, avec entités, couleurs de calque, types de ligne, épaisseurs de ligne et textes
  décodés dans la page
- **Rendu GPU** — wgpu (WebGPU ; repli sur WebGL2), segments instanciés de 24 octets,
  remplissages de hachures analytiques, couche de texte Canvas2D
- **Analyse en Worker** — le décodage / l'expansion / le découpage en chunks s'exécutent dans
  un module worker ; le thread principal ne fait que téléverser et rendre, ce qui garde la page
  interactive pendant le chargement des grands dessins
- **Scène découpée en chunks** — le format `.cads` v3 découpe un dessin en chunks de 64×64, de
  sorte que le panoramique/zoom ne redessine que par élimination chunk par chunk au lieu de
  re-rasteriser la page
- **Sélection et mesure** — cliquez sur un segment pour le mettre en évidence (Shift/Cmd
  complète la sélection, jusqu'à 64) ; un clic `Alt`/`Option` sur deux points lit la distance
  et le gisement ; `Esc` efface la sélection
- **dist compact** — le binaire wasm fait ~3.6 MB (≈1.1 MB gzip) ; un dessin de 350 K segments se
  rend en ~2,3 ms en 1440×940 sur un Apple M5
- **API minuscule** — `mountCAD(el, options?)` monte le visualiseur ; `probe(base?)` lit le
  manifeste du dist

## Performances (M5 / Metal, 1440×940, dessins réels)

| fixture | segments | textes | remplissages | frame | pic du tas wasm |
| --- | --- | --- | --- | --- | --- |
| AC-02-D_t8.dwg (6.2 MB) | 3,431,058 | 1,902 | 2,261 | 9.6 ms | 98 MB |
| AC-02-ES_t8.dwg (1.3 MB) | 5,009,197 | 6,531 | 790 | 14.3 ms | 124 MB |

Les temps de frame sont des temps de rendu d'une seule frame à ce viewport. L'ouverture
d'AC-02-D passe environ 30 ms à décoder dans le worker avant le premier téléversement, si bien
que le thread principal n'est jamais occupé pendant toute la durée du chargement, et la scène
se stabilise à ~98 MB de tas wasm.

## Utilisation

```js
import { mountCAD } from "shiliu-cad-core";

const handle = await mountCAD(document.getElementById("cad"), {
  // Facultatif : pointer vers un CDN ou un sous-chemin qui sert dist/
  // base: "/static/shiliu-cad/",
});
handle.dispose?.();
```

Le visualiseur remplit son élément hôte et gère le zoom molette (ancré sur le curseur), le
panoramique par glisser, l'ajustement par double-clic et le pincement tactile. Les couleurs
viennent des couleurs de calque du dessin lui-même ; le thème ne change que l'arrière-plan.

### Votre propre dessin

```js
// Octets du dessin : name sert de libellé, data est un Uint8Array / ArrayBuffer
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// Apparence initiale : "dark" ou "light" ; le visualiseur est sombre par défaut
globalThis.__shiliuCadTheme = "light";

// Voie bas niveau : chargez le manifeste vous-même et appelez mount() directement.
// mountCAD() le fait pour vous et conserve les mêmes globales.
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("manifest.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

L'analyse se fait sur cette machine ; les octets ne quittent jamais la page. Sans
`__shiliuCadDWG`, le visualiseur ouvre l'exemple fourni, ou ce que pointent `config.sample` /
`config.src` (`config` remplace les champs de `manifest.json`).

## API

| export | description |
| --- | --- |
| `mountCAD(el, options?)` | Monte le visualiseur dans `el`. `options.base` est l'URL du répertoire dist (par défaut le `dist/` fourni) ; `options.config` remplace `manifest.json`. Se résout en `{ dispose? }`. |
| `probe(base?)` | Récupère le manifeste du dist et se résout dessus (`version`, `wasm`, `wasmSize`, `sample`, …) ; lève une erreur si `manifest.json` est absent. |

## dist

`dist/` est une build statique complète :

| fichier | rôle |
| --- | --- |
| `manifest.json` | manifeste (loader, wasm, glue, worker, sample) |
| `mount.js` | entrée : `mount(host, base, { config, doc })` |
| `cads_web.js` + `cads_web_bg.wasm` | glue wasm-bindgen et le noyau Rust |
| `parse-worker.js` | module worker pour le décodage / l'expansion / le découpage en chunks |
| `sample.dwg` | dessin d'exemple intégré (6.2 MB), ouvert quand aucun octet n'est injecté |

Servez-le depuis n'importe quel hôte statique ; `mountCAD` n'a besoin que de l'URL du dist. Le
dist décompressé fait environ 10 MB (3.6 MB de wasm, 6.2 MB d'exemple, ~180 KB de
JS) ; une copie auto-hébergée peut omettre `sample.dwg` quand chaque montage injecte ses propres
octets.

## Structure des sources

Le paquet publié contient un `dist/` déjà compilé ; le moteur de rendu, lui, est ce workspace Rust :

| chemin | rôle |
| --- | --- |
| `crates/cads` | modèle de scène et format `.cads` v3 par blocs (blocs 64×64, culling par bloc) |
| `crates/cads-gpu` | moteur wgpu : segments instanciés, remplissages de hachures, couche de texte Canvas2D |
| `crates/dwg-rs` | analyseur DWG (R2004 / R2010) et CLI d'export `dwg-rs` |
| `crates/dxf-rs` | analyseur DXF ASCII |
| `crates/cads-web` | noyau wasm-bindgen, `mount.js`, `parse-worker.js`, `tools/pack-dist.sh` |
| `crates/cads-cli` | petit outil d'inspection d'un fichier `.cads` |
| `dist/` | le bundle précompilé publié sur npm |
| `index.js` | point d'entrée npm (`mountCAD`, `probe`) |

La reconstruction demande la cible wasm et la CLI bindgen correspondante :

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130
CADS_WEB_SAMPLE_DWG=/path/to/drawing.dwg ./crates/cads-web/tools/pack-dist.sh
```

`--no-build` réassemble `dist/` depuis un `pkg/` existant.

## Limites

- La prise en charge DWG couvre les familles de conteneurs R2004 et R2010 (AC1018 / AC1024).
- DXF SPLINE, 3DFACE, IMAGE/xref, ELLIPSE en tant qu'entité autonome et les polices SHX ne sont
  pas encore dessinés ; les motifs de hachures sont dessinés de façon analytique à 45°.
- Les entités `Image` des fichiers DWG qui référencent des fichiers raster externes ne sont pas
  dessinées (les données bitmap vivent en dehors du DWG).
- Une scène unique est limitée par l'espace d'adressage wasm32. Les segments sont produits à la
  précision du viewport : sur les sept plans réels mesurés, le plus gros (ES) n'en produit que
  766 K, avec un pic de tas wasm de 60,9 Mo.

## Licence

Apache-2.0.
