# shiliu-cad-core

[English](README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · 한국어 · [Deutsch](README.de.md) · [Français](README.fr.md) · [العربية](README.ar.md)

Rust로 작성되고 WebAssembly로 컴파일된 파서와 렌더러를 갖춘 임베드 가능한 **DWG / DXF 뷰어**입니다. 모든 것이 페이지 안에서 실행되므로 CAD 서버도, 데스크톱 설치도, 네이티브 런타임도 필요하지 않습니다.

## 스크린샷

| 다크 | 라이트 |
| --- | --- |
| ![CAD 뷰어, 다크 테마](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![CAD 뷰어, 라이트 테마](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

두 스크린샷 모두 패키지에 포함된 샘플 `AC-02-D_t8.dwg`를 1200×760에서 뷰어 자체로 연 화면입니다: 3,431,058 세그먼트 · 1,902 텍스트 · 2,261 채우기.

![선택된 세그먼트와 Alt 클릭 측정이 있는 확대된 평면도](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/detail.png)

평면도를 확대한 화면입니다. 선택한 세그먼트 하나가 강조되고, `Alt`/`Option` 클릭 두 번으로 측정한 거리와 방위각이 출력됩니다. `Esc`를 누르면 둘 다 지워집니다.

## 주요 기능

- **브라우저 안의 Rust 파서** — DWG(R2004 / R2010 컨테이너 계열)와 ASCII DXF를 지원하며, 엔티티, 레이어 색상, 선종류, 선가중치, 텍스트를 페이지 안에서 디코딩합니다
- **GPU 렌더링** — wgpu(WebGPU, WebGL2 폴백), 24바이트 인스턴싱 세그먼트, 해석적 해치 채우기, Canvas2D 텍스트 레이어
- **Worker 파싱** — 디코딩 / 확장 / 청킹이 module worker에서 실행되고, 메인 스레드는 업로드와 렌더링만 담당하므로 큰 도면을 불러오는 동안에도 페이지가 계속 반응합니다
- **블록 장면** — `.cads` v3 포맷은 도면을 64×64 청크로 나누므로, 이동/확대 시 페이지 전체를 다시 래스터화하지 않고 청크 단위 컬링으로만 다시 그립니다
- **선택과 측정** — 세그먼트를 클릭하면 강조됩니다(Shift/Cmd로 추가, 최대 64개). `Alt`/`Option`을 누른 채 두 점을 클릭하면 거리와 방위각을 읽을 수 있습니다. `Esc`로 지웁니다
- **작은 dist** — wasm 바이너리는 약 3.6 MB(gzip 기준 약 1.1 MB)이고, 35만 세그먼트 도면은 Apple M5에서 1440×940 기준 약 2.3 ms에 렌더링됩니다(세그먼트는 뷰포트 정밀도로 생성되며 고정 각도 하한이 없습니다)
- **최소 API** — `mountCAD(el, options?)`로 뷰어를 마운트하고 `probe(base?)`로 dist 매니페스트를 읽습니다

## 성능 (M5 / Metal, 1440×940, 실제 도면)

| 도면 | 세그먼트 | 텍스트 | 채우기 | 프레임 | wasm 힙 최고치 |
| --- | --- | --- | --- | --- | --- |
| AC-02-D_t8.dwg (6.2 MB) | 3,431,058 | 1,902 | 2,261 | 9.6 ms | 98 MB |
| AC-02-ES_t8.dwg (1.3 MB) | 5,009,197 | 6,531 | 790 | 14.3 ms | 124 MB |

프레임 시간은 해당 뷰포트에서의 단일 프레임 렌더링 시간입니다. AC-02-D를 열면 첫 업로드 전에 약 30 ms가 worker 내부 디코딩에 소요되므로, 메인 스레드가 전체 로딩 동안 바쁘지 않으며 장면은 약 98 MB의 wasm 힙에서 안정됩니다.

## 사용법

```js
import { mountCAD } from "shiliu-cad-core";

const handle = await mountCAD(document.getElementById("cad"), {
  // 선택 사항: dist/를 제공하는 CDN 또는 하위 경로를 지정합니다
  // base: "/static/shiliu-cad/",
});
handle.dispose?.();
```

뷰어는 호스트 요소를 가득 채우고, 커서를 기준으로 하는 휠 확대/축소, 드래그 이동, 더블클릭 fit, 터치 핀치를 처리합니다. 색상은 도면 자체의 레이어 색상에서 오고, 테마는 배경만 전환합니다.

### 내 도면 사용하기

```js
// 도면 바이트: name은 라벨에 사용되고, data는 Uint8Array / ArrayBuffer입니다
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// 초기 모양: "dark" 또는 "light". 설정하지 않으면 뷰어는 다크가 기본입니다
globalThis.__shiliuCadTheme = "light";

// 저수준 경로: 매니페스트를 직접 불러와 mount()를 바로 호출합니다.
// mountCAD()가 이 과정을 대신하며, 같은 전역 변수가 그대로 동작합니다.
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("manifest.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

파싱은 이 머신에서 이루어지며 바이트는 페이지를 벗어나지 않습니다. `__shiliuCadDWG`가 없으면 뷰어는 패키지에 포함된 샘플을 열거나 `config.sample` / `config.src`가 가리키는 도면을 엽니다(`config`는 `manifest.json`의 필드를 덮어씁니다).

## API

| 내보내기 | 설명 |
| --- | --- |
| `mountCAD(el, options?)` | 뷰어를 `el`에 마운트합니다. `options.base`는 dist 디렉터리의 URL(기본값은 패키지에 포함된 `dist/`)이고, `options.config`는 `manifest.json`을 덮어씁니다. `{ dispose? }`로 해석됩니다. |
| `probe(base?)` | dist 매니페스트를 가져와 해석합니다(`version`, `wasm`, `wasmSize`, `sample` 등). `manifest.json`이 없으면 예외를 던집니다. |

## dist

`dist/`는 완전한 정적 빌드입니다:

| 파일 | 역할 |
| --- | --- |
| `manifest.json` | 매니페스트(loader, wasm, glue, worker, sample) |
| `mount.js` | 진입점: `mount(host, base, { config, doc })` |
| `cads_web.js` + `cads_web_bg.wasm` | wasm-bindgen glue와 Rust 커널 |
| `parse-worker.js` | 디코딩 / 확장 / 청킹을 수행하는 module worker |
| `sample.dwg` | 내장 샘플 도면(6.2 MB). 바이트가 주입되지 않았을 때 열립니다 |

어떤 정적 호스트에서든 제공하면 되고, `mountCAD`에는 dist URL만 필요합니다. 압축을 푼 dist는 약 10 MB(wasm 3.6 MB, 샘플 6.2 MB, JS 약 180 KB)입니다. 모든 마운트가 자체 바이트를 주입한다면 셀프 호스팅 사본에서 `sample.dwg`를 제거할 수 있습니다.

## 소스 구성

배포 패키지에는 미리 빌드한 `dist/`가 들어 있고, 렌더러 자체는 이 저장소의 Rust 워크스페이스에 있습니다.

| 경로 | 역할 |
| --- | --- |
| `crates/cads` | 씬 모델과 `.cads` v3 블록 형식(64×64 블록, 블록 단위 컬링) |
| `crates/cads-gpu` | wgpu 렌더러: 인스턴스 세그먼트, 해치 채움, Canvas2D 텍스트 레이어 |
| `crates/dwg-rs` | DWG 파서(R2004 / R2010)와 `dwg-rs` 내보내기 CLI |
| `crates/dxf-rs` | ASCII DXF 파서 |
| `crates/cads-web` | wasm-bindgen 커널, `mount.js`, `parse-worker.js`, `tools/pack-dist.sh` |
| `crates/cads-cli` | `.cads` 파일 정보를 보는 작은 도구 |
| `dist/` | npm에 배포하는 미리 빌드한 번들 |
| `index.js` | npm 진입점(`mountCAD`, `probe`) |

다시 빌드하려면 wasm 타깃과 같은 버전의 bindgen CLI가 필요합니다.

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130
CADS_WEB_SAMPLE_DWG=/path/to/drawing.dwg ./crates/cads-web/tools/pack-dist.sh
```

`--no-build`는 기존 `pkg/`를 재사용해 `dist/`만 다시 조립합니다.

## 제한 사항

- DWG는 R2004와 R2010 컨테이너 계열(AC1018 / AC1024)을 지원합니다.
- DXF의 SPLINE, 3DFACE, IMAGE/xref, 독립 엔티티로서의 ELLIPSE, SHX 폰트는 아직 그려지지 않습니다. 해치 패턴 채우기는 45°에서 해석적으로 그려집니다.
- DWG 파일 안에서 외부 래스터 파일을 참조하는 `Image` 엔티티는 그려지지 않습니다(비트맵 데이터가 DWG 외부에 있습니다).
- 장면 하나는 wasm32 주소 공간에 의해 제한됩니다. 세그먼트는 뷰포트 정밀도로 생성되므로, 실측한 실제 도면 7장 중 가장 많은 ES도 76.6만 세그먼트(wasm 힙 피크 60.9 MB)입니다.

## 라이선스

Apache-2.0.
