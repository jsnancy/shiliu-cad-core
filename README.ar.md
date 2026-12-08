# shiliu-cad-core

عارض **DWG / DXF** قابل للتضمين، محلّله ومحرّك عرضه مكتوبان بلغة Rust ومُترجَمان إلى
WebAssembly. كل شيء يعمل داخل الصفحة: لا خادم CAD، ولا تثبيت على سطح المكتب، ولا أي
بيئة تشغيل أصلية.

[English](README.md) · [简体中文](README.zh-CN.md) · [繁體中文](README.zh-TW.md) · [日本語](README.ja.md) · [한국어](README.ko.md) · [Deutsch](README.de.md) · [Français](README.fr.md) · العربية

## لقطات الشاشة

| داكن | فاتح |
| --- | --- |
| ![عارض CAD، السمة الداكنة](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-dark.png) | ![عارض CAD، السمة الفاتحة](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/main-light.png) |

تُظهر اللقطتان النموذج المرفق `AC-02-D_t8.dwg`: 3,431,058 مقطع · 1,902 نص · 2,261 تعبئة،
مفتوحًا بالعارض وحده في منفذ عرض 1200×760.

![مخطط طابق مكبَّر مع مقطع مختار وقياس بنقرتين مع Alt](https://raw.githubusercontent.com/jsnancy/shiliu-cad-core/main/assets/shots/detail.png)

تكبير على مخطط طابق: مقطع مختار واحد مُبرَز، ونقرتان بـ `Alt`/`Option` تطبعان المسافة
والاتجاه المقيسين. `Esc` يمسح كليهما.

## الوظائف

- **محلّل Rust داخل المتصفح** — DWG (عائلتا الحاويات R2004 / R2010) وDXF بصيغة ASCII، مع
  فك ترميز الكيانات وألوان الطبقات وأنواع الخطوط وأوزان الخطوط والنصوص داخل الصفحة
- **عرض على GPU** — wgpu (WebGPU؛ وWebGL2 كبديل)، مقاطع بحجم 24 بايت بأسلوب instancing،
  تعبئات تظليل تحليلية، طبقة نص Canvas2D
- **تحليل في Worker** — فك الترميز / التوسيع / التقسيم إلى كتل يجري في module worker،
  والخيط الرئيسي يرفع ويعرض فقط، فتبقى الصفحة تفاعلية أثناء تحميل المخططات الكبيرة
- **مشهد مقسّم إلى كتل** — صيغة `.cads` v3 تقسم المخطط إلى كتل 64×64، بحيث لا يعيد
  التحريك/التكبير رسم سوى كتل مختارة (culling لكل كتلة) بدل إعادة تنقيط الصفحة كاملة
- **الاختيار والقياس** — انقر على مقطع لإبرازه (Shift/Cmd يضيف إلى المجموعة، حتى 64)؛
  ونقرة `Alt`/`Option` على نقطتين لقراءة المسافة والاتجاه؛ و`Esc` يمسح كل شيء
- **حجم dist صغير** — ملف wasm الثنائي نحو ~3.6 MB (≈1.1 MB بصيغة gzip)؛ ومخطط من 350K
  مقطع يُعرض في ~2.3 ms عند 1440×940 على Apple M5
- **واجهة API صغيرة** — `mountCAD(el, options?)` يثبّت العارض؛ و`probe(base?)` يقرأ بيان
  dist

## الأداء (M5 / Metal، 1440×940، مخططات حقيقية)

| العيّنة | المقاطع | النصوص | التعبئات | الإطار | ذروة كومة wasm |
| --- | --- | --- | --- | --- | --- |
| AC-02-D_t8.dwg (6.2 MB) | 3,431,058 | 1,902 | 2,261 | 9.6 ms | 98 MB |
| AC-02-ES_t8.dwg (1.3 MB) | 5,009,197 | 6,531 | 790 | 14.3 ms | 124 MB |

أزمنة الإطار هي أزمنة عرض إطار واحد عند منفذ العرض هذا. يستهلك فتح AC-02-D نحو 30 ms في
فك الترميز داخل الـ worker قبل أول رفع، لذا لا يكون الخيط الرئيسي مشغولًا طوال مدة
التحميل، ويستقر المشهد عند ~98 MB من كومة wasm.

## الاستخدام

```js
import { mountCAD } from "shiliu-cad-core";

const handle = await mountCAD(document.getElementById("cad"), {
  // اختياري: وجّه إلى CDN أو إلى مسار فرعي يقدّم dist/
  // base: "/static/shiliu-cad/",
});
handle.dispose?.();
```

يملأ العارض عنصر الاستضافة الخاص به ويتولى تكبير عجلة الفأرة (مثبَّتًا على المؤشر)،
والتحريك بالسحب، والملاءمة بالنقر المزدوج، والتكبير باللمس بإصبعين. تأتي الألوان من ألوان
طبقات المخطط نفسه؛ والسمة تبدّل الخلفية فقط.

### مخططك الخاص

```js
// بايتات المخطط: name يُستخدم للتسمية، وdata هو Uint8Array / ArrayBuffer
globalThis.__shiliuCadDWG = { name: "floor-plan.dwg", data: bytes };
// المظهر الابتدائي: "dark" أو "light"؛ والعارض داكن افتراضيًا عند عدم التعيين
globalThis.__shiliuCadTheme = "light";

// المسار منخفض المستوى: اجلب البيان بنفسك واستدعِ mount() مباشرة.
// mountCAD() يفعل ذلك عنك ويُبقي المتغيرات العامة نفسها صالحة.
const base = new URL("/static/shiliu-cad/", location.href);
const config = await (await fetch(new URL("manifest.json", base))).json();
const { mount } = await import(new URL(config.loader, base).href);
await mount(document.getElementById("cad"), base.href, { config });
```

يجري التحليل على هذا الجهاز؛ ولا تغادر البايتات الصفحة أبدًا. ومن دون `__shiliuCadDWG`
يفتح العارض النموذج المرفق، أو ما يشير إليه `config.sample` / `config.src` (حيث يتجاوز
`config` حقول `manifest.json`).

## API

| التصدير | الوصف |
| --- | --- |
| `mountCAD(el, options?)` | يثبّت العارض في `el`. `options.base` هو عنوان URL لمجلد dist (الافتراضي `dist/` المرفق)؛ و`options.config` يتجاوز `manifest.json`. يُحلّ إلى `{ dispose? }`. |
| `probe(base?)` | يجلب بيان dist ويُحلّ إليه (`version`، `wasm`، `wasmSize`، `sample`، …)؛ ويرفع خطأً عند غياب `manifest.json`. |

## dist

`dist/` بناء ثابت كامل:

| الملف | الدور |
| --- | --- |
| `manifest.json` | البيان (loader، wasm، glue، worker، sample) |
| `mount.js` | المدخل: `mount(host, base, { config, doc })` |
| `cads_web.js` + `cads_web_bg.wasm` | غراء wasm-bindgen ونواة Rust |
| `parse-worker.js` | module worker لفك الترميز / التوسيع / التقسيم إلى كتل |
| `sample.dwg` | مخطط نموذجي مدمج (6.2 MB)، يُفتح عند عدم حقن أي بايتات |

قدّمه من أي مضيف ثابت؛ فـ `mountCAD` لا يحتاج سوى عنوان URL الخاص بـ dist. حجم dist بعد فك
الضغط نحو 10 MB (3.6 MB لـ wasm، و6.2 MB للنموذج، و~180 KB من JS)؛ ويمكن لنسخة مستضافة
ذاتيًا أن تحذف `sample.dwg` إذا كانت كل عملية تثبيت تحقن بايتاتها الخاصة.

## بنية المصدر

تحتوي الحزمة المنشورة على `dist/` مبنيًّا مسبقًا، أما محرك العرض نفسه فهو مساحة عمل Rust هذه:

| المسار | الدور |
| --- | --- |
| `crates/cads` | نموذج المشهد وصيغة `.cads` v3 المقسّمة إلى كتل (كتل 64×64، واستبعاد الكتل غير الظاهرة) |
| `crates/cads-gpu` | عارض wgpu: مقاطع مُنمَّطة، وملء التظليل، وطبقة نصوص Canvas2D |
| `crates/dwg-rs` | محلّل DWG (R2004 / R2010) وأداة `dwg-rs` للسطر البرمجي |
| `crates/dxf-rs` | محلّل DXF بالنصّ العادي |
| `crates/cads-web` | نواة wasm-bindgen و`mount.js` و`parse-worker.js` و`tools/pack-dist.sh` |
| `crates/cads-cli` | أداة صغيرة لعرض معلومات ملف `.cads` |
| `dist/` | الحزمة المبنية مسبقًا المنشورة على npm |
| `index.js` | نقطة دخول npm (`mountCAD`، `probe`) |

إعادة البناء تحتاج هدف wasm وأداة bindgen المطابقة:

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130
CADS_WEB_SAMPLE_DWG=/path/to/drawing.dwg ./crates/cads-web/tools/pack-dist.sh
```

و`--no-build` يعيد تجميع `dist/` من `pkg/` موجود مسبقًا.

## الحدود

- يغطي دعم DWG عائلتي الحاويات R2004 وR2010 (AC1018 / AC1024).
- لا تُرسم بعد كيانات DXF التالية: SPLINE و3DFACE وIMAGE/xref وELLIPSE ككيان مستقل، ولا
  خطوط SHX؛ كما تُرسم تعبئات أنماط التظليل تحليليًا بزاوية 45°.
- كيانات `Image` داخل ملفات DWG التي تشير إلى ملفات نقطية خارجية لا تُرسم (فبيانات
  البتماب موجودة خارج ملف DWG).
- يُحدّ المشهد الواحد بمساحة عنونة wasm32. تُولَّد المقاطع بدقة منفذ العرض، ولذلك فحتى أكبر المخططات السبعة الحقيقية التي قيست (ES) ينتج 766K مقطعًا فقط بذروة كومة wasm مقدارها 60.9 MB.

## الترخيص

Apache-2.0.
