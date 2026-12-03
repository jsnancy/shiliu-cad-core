//! CAD 文字层（M1）：`.cads` 的 text 记录 → cosmic-text 排版 → swash 栅格化到字形图集
//! → wgpu 纹理四边形实例。
//!
//! 这一层与 `cads` crate 解耦：只在 GPU 侧直接读 chunk 原始字节（不改 cads / cads-cli）。
//!
//! 坐标约定（与 main.rs / preview.rs 的 Cam 一致）：
//!   screen(p) = (p - cam.center) * vec2(scale, -scale) + vec2(W/2, H/2)
//! 文字 h 是世界单位字高，`em_px = h * scale` 是屏幕字号。旋转按 CAD 惯例：
//! rot 是世界坐标下逆时针弧度，advance 方向 = (cos rot, sin rot)。
//!
//! 每个字的四边形实例（64B）在 world 空间给出：
//!   origin = 字形位图左上角的世界坐标
//!   u      = 每个排版像素沿 advance 的世界增量
//!   v      = 每个排版像素沿“向下”的世界增量
//! 顶点着色器只做 origin + u*x + v*y，再套同上 screen()，于是任意 rot 只是两组基向量。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use wgpu::util::DeviceExt;

use cosmic_text::{
    fontdb, Attrs, Buffer, CacheKey, Family, FontSystem, Metrics, Shaping, SwashCache,
    SwashContent, Wrap,
};

/// h * scale 小于该字号的文字不画（与 Go 参考渲染器 minTextPx=0.75 对齐）。
pub const MIN_EM_PX: f32 = 0.75;
/// 单个字形栅格化上限，防止极端缩放下图集被单个字吃光。
pub const MAX_EM_PX: f32 = 192.0;
/// 字形图集固定尺寸（R8），按 shelf 分配。2048×4096 ≈ 8.4M 像素。
pub const ATLAS_W: u32 = 2048;
pub const ATLAS_H: u32 = 4096;
/// 字形四周留 1px 边缘，并用复制边像素填充，避免线性采样串色。
const PAD: u32 = 1;

/// 一条 `.cads` text 记录。
#[derive(Clone, Debug)]
pub struct TextItem {
    pub x: f32,
    pub y: f32,
    pub h: f32,
    /// 导出器估算的世界宽度（当前只用于视口剔除；不拿来拉伸宽度因子）。
    pub w: f32,
    /// 世界坐标下逆时针弧度（CAD 惯例）。
    pub rot: f32,
    /// ARGB。
    pub color: u32,
    /// 0=start, 1=middle, 2=end（水平锚点；.cads 不存垂直锚点）。
    pub anchor: u8,
    pub s: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TextStats {
    pub total: u32,
    pub drawn_texts: u32,
    pub glyphs: u32,
    pub skipped_small: u32,
    pub skipped_culled: u32,
    pub skipped_empty: u32,
    pub skipped_blank: u32,
    pub skipped_dupes: u32,
    pub skipped_atlas: u32,
    pub rotated_texts: u32,
    pub atlas_used_h: u32,
    pub build_ms: f64,
}

/// 与 WGSL `Glyph` 结构逐字段对应，64B。
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GlyphInstance {
    pub origin: [f32; 2],
    pub u: [f32; 2],
    pub v: [f32; 2],
    pub size: [f32; 2],
    pub uv0: [f32; 2],
    pub uv1: [f32; 2],
    pub color: u32,
    pub _pad: [u32; 3],
}

pub struct TextScene {
    pub instances: Vec<GlyphInstance>,
    /// 固定为 ATLAS_W×ATLAS_H 的 R8 覆盖率图集。
    pub atlas_w: u32,
    pub atlas_h: u32,
    pub atlas: Vec<u8>,
    pub stats: TextStats,
    pub font_desc: String,
}

#[derive(Clone, Copy)]
struct CachedGlyph {
    region: Region,
    left: i32,
    top: i32,
    w: u32,
    h: u32,
}

/// 一次字形查询的结果：正常字形 / 空白字形（空格等）/ 本帧丢弃（彩色、图集满）。
#[derive(Clone, Copy)]
enum GlyphHit {
    Glyph(CachedGlyph),
    Blank,
    Dropped,
}

#[derive(Clone, Copy)]
struct Region {
    px: u32,
    py: u32,
    w: u32,
    h: u32,
}

struct Shelf {
    y: u32,
    h: u32,
    x: u32,
}

struct Atlas {
    w: u32,
    max_h: u32,
    used_h: u32,
    data: Vec<u8>,
    shelves: Vec<Shelf>,
}

impl Atlas {
    fn new(w: u32, max_h: u32) -> Self {
        Self { w, max_h, used_h: 0, data: vec![0u8; (w * max_h) as usize], shelves: Vec::new() }
    }

    /// 为一个 w×h 的字形位图分配带 1px 边距的区域；图集满则返回 None。
    fn alloc(&mut self, gw: u32, gh: u32) -> Option<Region> {
        if gw == 0 || gh == 0 {
            return None;
        }
        let aw = gw + 2 * PAD;
        let ah = gh + 2 * PAD;
        if aw > self.w || ah > self.max_h {
            return None;
        }
        if let Some(sh) = self.shelves.last_mut() {
            if sh.x + aw <= self.w && ah <= sh.h {
                let px = sh.x;
                let py = sh.y;
                sh.x += aw;
                return Some(Region { px, py, w: gw, h: gh });
            }
        }
        let y = self.used_h;
        if y + ah > self.max_h {
            return None;
        }
        self.shelves.push(Shelf { y, h: ah, x: aw });
        self.used_h = y + ah;
        Some(Region { px: 0, py: y, w: gw, h: gh })
    }

    fn idx(&self, x: u32, y: u32) -> usize {
        (y * self.w + x) as usize
    }

    /// 拷入字形覆盖率，并把 1px 边距用边缘像素补齐。
    fn blit(&mut self, r: Region, src: &[u8]) {
        let x0 = r.px + PAD;
        let y0 = r.py + PAD;
        for y in 0..r.h {
            let dst = self.idx(x0, y0 + y) as usize;
            let s = (y * r.w) as usize;
            self.data[dst..dst + r.w as usize].copy_from_slice(&src[s..s + r.w as usize]);
        }
        // 左右边距
        for y in 0..r.h {
            let left = self.data[self.idx(x0, y0 + y) as usize];
            let right = self.data[self.idx(x0 + r.w - 1, y0 + y) as usize];
            let li = self.idx(x0 - 1, y0 + y) as usize;
            let ri = self.idx(x0 + r.w, y0 + y) as usize;
            self.data[li] = left;
            self.data[ri] = right;
        }
        // 上下边距（含左右边角）；底部可能正好贴着图集边缘，越过就不写。
        for x in (x0 - 1)..=(x0 + r.w) {
            let top = self.data[self.idx(x, y0) as usize];
            let ti = self.idx(x, y0 - 1) as usize;
            self.data[ti] = top;
            if y0 + r.h < self.max_h {
                let bottom = self.data[self.idx(x, y0 + r.h - 1) as usize];
                let bi = self.idx(x, y0 + r.h) as usize;
                self.data[bi] = bottom;
            }
        }
    }
}

/// 从 `.cads` 的 chunk 原始字节解码全部 text 记录。
///
/// 布局（见 crates/cads/src/lib.rs）：
///   chunk 起点 → segs*24B 线段 → texts*32B 文本 → fills → 字符串池
/// 文本 32B：x,y,h,w,rot f32 @0..20 | color u32 @20 | anchor u8 @24 |
///           len u8×3（小端 24 位）@25 | strOff u32 @28（相对 chunk 起点）|
pub fn parse_texts(cads: &cads::Cads) -> Vec<TextItem> {
    let mut out = Vec::with_capacity(cads.total_texts() as usize);
    for i in 0..cads.chunks.len() {
        let ch = cads.chunks[i];
        if ch.texts == 0 {
            continue;
        }
        let data = cads.chunk_bytes(i);
        let text_start = ch.segs as usize * 24;
        let need = text_start + ch.texts as usize * 32;
        if data.len() < need {
            // 损坏块：跳过而不是 panic，保持渲染器可用。
            continue;
        }
        for j in 0..ch.texts as usize {
            let o = text_start + j * 32;
            let f = |k: usize| f32::from_le_bytes(data[o + k..o + k + 4].try_into().unwrap());
            let u = |k: usize| u32::from_le_bytes(data[o + k..o + k + 4].try_into().unwrap());
            let len = data[o + 25] as usize | (data[o + 26] as usize) << 8 | (data[o + 27] as usize) << 16;
            let str_off = u(28) as usize;
            let s = if str_off <= data.len() && str_off + len <= data.len() {
                String::from_utf8_lossy(&data[str_off..str_off + len]).into_owned()
            } else {
                String::new()
            };
            out.push(TextItem {
                x: f(0),
                y: f(4),
                h: f(8),
                w: f(12),
                rot: f(16),
                color: u(20),
                anchor: data[o + 24],
                s,
            });
        }
    }
    out
}

/// 字体候选：优先 macOS 系统中文字体，其次 Linux/Windows/wasm 预留路径。
fn candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(p) = std::env::var("CADS_FONT") {
        if !p.is_empty() {
            v.push(PathBuf::from(p));
        }
    }
    v.push(PathBuf::from("/System/Library/Fonts/PingFang.ttc"));
    if let Some(p) = find_pingfang_asset() {
        v.push(p);
    }
    v.push(PathBuf::from("/System/Library/Fonts/Hiragino Sans GB.ttc"));
    v.push(PathBuf::from("/System/Library/Fonts/STHeiti Medium.ttc"));
    v.push(PathBuf::from("/System/Library/Fonts/Supplemental/Songti.ttc"));
    v.push(PathBuf::from("/System/Library/Fonts/Supplemental/Arial Unicode.ttf"));
    // 非 macOS 的兜底（本阶段只验证 macOS；wasm 端后续换嵌入字体）。
    v.push(PathBuf::from("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"));
    v.push(PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-microhei.ttc"));
    v.push(PathBuf::from("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"));
    v.push(PathBuf::from("C:\\Windows\\Fonts\\msyh.ttc"));
    v.push(PathBuf::from("C:\\Windows\\Fonts\\simsun.ttc"));
    v
}

/// macOS 新版把 PingFang 放在 AssetsV2 的哈希目录里；做有限的 2 层目录搜索。
fn find_pingfang_asset() -> Option<PathBuf> {
    let root = Path::new("/System/Library/AssetsV2");
    let entries = std::fs::read_dir(root).ok()?;
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("com_apple_MobileAsset_Font") {
            continue;
        }
        let sub = e.path();
        if let Ok(subs) = std::fs::read_dir(&sub) {
            for s in subs.flatten() {
                let p = s.path().join("AssetData/PingFang.ttc");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// 选择字体族：优先中文字体族名，避免选中 Arial 之类缺 CJK 的字体。
fn preferred_family(fs: &FontSystem) -> Option<String> {
    let prefer = [
        "PingFang SC",
        "PingFang",
        "Hiragino Sans GB",
        "Songti",
        "STHeiti",
        "Heiti",
        "Noto Sans CJK",
        "Noto Sans SC",
        "WenQuanYi",
        "Microsoft YaHei",
        "SimSun",
        "Arial Unicode",
    ];
    let faces: Vec<_> = fs.db().faces().collect();
    for needle in prefer {
        for f in &faces {
            for (name, _) in &f.families {
                if name.contains(needle) {
                    return Some(name.clone());
                }
            }
        }
    }
    faces.first().and_then(|f| f.families.first().map(|(n, _)| n.clone()))
}

struct FontSetup {
    fs: FontSystem,
    family: Option<String>,
    desc: String,
}

fn setup_font() -> FontSetup {
    let mut chosen: Option<PathBuf> = None;
    for p in candidates() {
        if p.is_file() {
            chosen = Some(p);
            break;
        }
    }
    let mut desc;
    let fs;
    if let Some(primary) = chosen {
        let mut sources = vec![fontdb::Source::File(primary.clone())];
        desc = primary.display().to_string();
        // 补一个符号兜底字体（PingFang 可能缺部分希腊/符号字形）。
        for extra in [
            "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
            "/System/Library/Fonts/Supplemental/Apple Symbols.ttf",
        ] {
            let p = PathBuf::from(extra);
            if p.is_file() && p != primary {
                sources.push(fontdb::Source::File(p.clone()));
                desc.push_str(&format!(" + {}", p.display()));
            }
        }
        fs = FontSystem::new_with_fonts(sources);
    } else {
        // 没有显式字体文件：退回系统扫描（启动更慢，但能保证有字）。
        fs = FontSystem::new();
        desc = "system fontdb scan".to_string();
    }
    let family = preferred_family(&fs);
    if let Some(f) = &family {
        desc.push_str(&format!(" [family: {f}]"));
    } else {
        desc.push_str(" [no font found]");
    }
    FontSetup { fs, family, desc }
}

/// 取字形图集区域；未命中时用 swash 栅格化并写入图集。
fn glyph_for(
    cache: &mut HashMap<CacheKey, GlyphHit>,
    atlas: &mut Atlas,
    fs: &mut FontSystem,
    swash: &mut SwashCache,
    key: CacheKey,
) -> GlyphHit {
    if let Some(v) = cache.get(&key) {
        return *v;
    }
    let val = match swash.get_image(fs, key).as_ref() {
        Some(img) if matches!(img.content, SwashContent::Mask) => {
            let w = img.placement.width;
            let h = img.placement.height;
            if w == 0 || h == 0 {
                GlyphHit::Blank
            } else {
                let n = (w * h) as usize;
                if img.data.len() < n {
                    GlyphHit::Dropped
                } else if let Some(region) = atlas.alloc(w, h) {
                    atlas.blit(region, &img.data[..n]);
                    GlyphHit::Glyph(CachedGlyph {
                        region,
                        left: img.placement.left,
                        top: img.placement.top,
                        w,
                        h,
                    })
                } else {
                    GlyphHit::Dropped
                }
            }
        }
        // 彩色 emoji / 位图字体本阶段不处理；缺字形的字体返回 None，按空白处理。
        Some(_) => GlyphHit::Dropped,
        None => GlyphHit::Blank,
    };
    cache.insert(key, val);
    val
}

/// 构建一帧的整层文字：解析、剔除、排版、栅格化、打包实例。
///
/// `scale` / `center` / `screen_w` / `screen_h` 与渲染器的相机完全一致；
/// `cull_pad` 是视口外额外保留的世界距离（preview 的平移基准会移动相机，用它
/// 把平移范围内可能进屏的文字一并保留）。
pub fn build(
    cads: &cads::Cads,
    scale: f32,
    center: [f32; 2],
    screen_w: u32,
    screen_h: u32,
    cull_pad: f32,
) -> TextScene {
    let t0 = Instant::now();
    let items = parse_texts(cads);
    let mut stats = TextStats { total: items.len() as u32, ..Default::default() };
    let FontSetup { mut fs, family, desc } = setup_font();
    let mut atlas = Atlas::new(ATLAS_W, ATLAS_H);
    let mut swash = SwashCache::new();
    let mut cache: HashMap<CacheKey, GlyphHit> = HashMap::new();
    let mut instances: Vec<GlyphInstance> = Vec::new();
    // 同一块图纸被重复导出时会出现完全相同的 text 记录（本文件 35 组），
    // 画两次只会让抗锯齿边更重，这里按 (几何, 颜色, 文本) 去重。
    let mut seen: HashSet<(u32, u32, u32, u32, u32, u8, &str)> = HashSet::new();
    let sw = screen_w as f32;
    let sh = screen_h as f32;

    if let Some(fam) = &family {
        let attrs = Attrs::new().family(Family::Name(fam.as_str()));
        for item in &items {
            if item.s.trim().is_empty() || !(item.h > 0.0) || !item.h.is_finite() {
                stats.skipped_empty += 1;
                continue;
            }
            let dedupe_key = (
                item.x.to_bits(),
                item.y.to_bits(),
                item.h.to_bits(),
                item.w.to_bits(),
                item.rot.to_bits(),
                item.anchor,
                item.s.as_str(),
            );
            if !seen.insert(dedupe_key) {
                stats.skipped_dupes += 1;
                continue;
            }
            let em_px = item.h * scale;
            // NaN / 过小字号（整图总览时绝大多数文字都属于这一类）直接跳过。
            if !(em_px >= MIN_EM_PX) || !em_px.is_finite() {
                stats.skipped_small += 1;
                continue;
            }
            let sx = (item.x - center[0]) * scale + sw * 0.5;
            let sy = -(item.y - center[1]) * scale + sh * 0.5;
            let ext = item.w.abs() * scale + item.h * scale * 2.5 + 32.0 + cull_pad * scale;
            if sx < -ext || sx > sw + ext || sy < -ext || sy > sh + ext {
                stats.skipped_culled += 1;
                continue;
            }

            // 字号量化到整数像素：字形可复用、布局也稳定；再用 h/px 换回世界尺寸。
            let px = em_px.round().clamp(1.0, MAX_EM_PX);
            let wpp = item.h / px;

            let (c, s) = (item.rot.cos(), item.rot.sin());
            // rot 略小于阈值时按 0 处理，避免坐标里出现 1e-7 的抖动。
            if item.rot.abs() > 1e-4 {
                stats.rotated_texts += 1;
            }
            let u = [c * wpp, s * wpp];
            // “向下”方向：world 里把 advance 顺时针转 90° = (sin, -cos)。
            let down = [s * wpp, -c * wpp];

            let mut buf = Buffer::new(&mut fs, Metrics::new(px, px * 1.2));
            buf.set_size(None, None);
            buf.set_wrap(Wrap::None);
            buf.set_text(&item.s, &attrs, Shaping::Advanced, None);
            buf.shape_until_scroll(&mut fs, false);

            let mut baseline0: Option<f32> = None;
            let mut drew = false;
            for run in buf.layout_runs() {
                let b0 = *baseline0.get_or_insert(run.line_y);
                let line_off = match item.anchor {
                    1 => -run.line_w * 0.5,
                    2 => -run.line_w,
                    _ => 0.0,
                };
                for g in run.glyphs {
                    let pg = g.physical((0.0, run.line_y), 1.0);
                    let cg = match glyph_for(&mut cache, &mut atlas, &mut fs, &mut swash, pg.cache_key)
                    {
                        GlyphHit::Glyph(v) => v,
                        GlyphHit::Blank => {
                            stats.skipped_blank += 1;
                            continue;
                        }
                        GlyphHit::Dropped => {
                            stats.skipped_atlas += 1;
                            continue;
                        }
                    };
                    // 排版坐标（px，y 向下）：字形位图左上角。
                    let lx = pg.x as f32 + line_off + cg.left as f32;
                    let ly = pg.y as f32 - b0 - cg.top as f32;
                    let origin = [
                        item.x + u[0] * lx + down[0] * ly,
                        item.y + u[1] * lx + down[1] * ly,
                    ];
                    let aw = ATLAS_W as f32;
                    let ah = ATLAS_H as f32;
                    instances.push(GlyphInstance {
                        origin,
                        u,
                        v: down,
                        size: [cg.w as f32, cg.h as f32],
                        uv0: [
                            (cg.region.px + PAD) as f32 / aw,
                            (cg.region.py + PAD) as f32 / ah,
                        ],
                        uv1: [
                            (cg.region.px + PAD + cg.w) as f32 / aw,
                            (cg.region.py + PAD + cg.h) as f32 / ah,
                        ],
                        color: item.color,
                        _pad: [0; 3],
                    });
                    drew = true;
                }
            }
            if drew {
                stats.drawn_texts += 1;
            } else {
                stats.skipped_empty += 1;
            }
        }
    }

    stats.glyphs = instances.len() as u32;
    stats.atlas_used_h = atlas.used_h;
    stats.build_ms = t0.elapsed().as_secs_f64() * 1e3;

    // 没有任何字形落到图集时不保留 8 MB 的空白页（整图总览属于这种）。
    let has_glyphs = !instances.is_empty();
    TextScene {
        instances,
        atlas_w: ATLAS_W,
        atlas_h: ATLAS_H,
        atlas: if has_glyphs { atlas.data } else { Vec::new() },
        stats,
        font_desc: desc,
    }
}

/// 供 main 打印的一行摘要。
pub fn summary(s: &TextScene) -> String {
    let st = &s.stats;
    format!(
        "text: items={} drawn={} glyphs={} rot={} skip(small={} culled={} dupes={} empty={} blank={} atlas={}) \
         atlas_used_h={}/{} build={:.1}ms font={}",
        st.total,
        st.drawn_texts,
        st.glyphs,
        st.rotated_texts,
        st.skipped_small,
        st.skipped_culled,
        st.skipped_dupes,
        st.skipped_empty,
        st.skipped_blank,
        st.skipped_atlas,
        st.atlas_used_h,
        s.atlas_h,
        st.build_ms,
        s.font_desc
    )
}


// ---------------------------------------------------------------------------
// GPU 侧：字形图集四边形实例（main.rs 离线渲染、preview.rs M1 管线共用）
// ---------------------------------------------------------------------------

/// 文字层：字形图集四边形。实例由 `build` 在 CPU 侧生成，每个实例 64B。
pub const TEXT_SHADER: &str = r#"
struct Glyph {
    origin: vec2<f32>,
    u: vec2<f32>,
    v: vec2<f32>,
    size: vec2<f32>,
    uv0: vec2<f32>,
    uv1: vec2<f32>,
    col: u32,
    _p0: u32,
    _p1: u32,
    _p2: u32,
};
struct Cam { scale: f32, w: f32, h: f32, _pad: f32, center: vec2<f32>, _pan: vec2<f32> };

@group(0) @binding(0) var<storage, read> glyphs: array<Glyph>;
@group(0) @binding(1) var<uniform> cam: Cam;
@group(0) @binding(2) var atlas: texture_2d<f32>;
@group(0) @binding(3) var samp: sampler;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) col: vec4<f32>,
};

fn screen(p: vec2<f32>) -> vec2<f32> {
    return (p - cam.center) * vec2<f32>(cam.scale, -cam.scale) + vec2<f32>(cam.w * 0.5, cam.h * 0.5);
}

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VOut {
    let g = glyphs[ii];
    var corners: array<vec2<f32>, 6> = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let c = corners[vi];
    let p = g.origin + g.u * (c.x * g.size.x) + g.v * (c.y * g.size.y);
    let sp = screen(p);
    var out: VOut;
    out.pos = vec4<f32>(sp.x / cam.w * 2.0 - 1.0, 1.0 - sp.y / cam.h * 2.0, 0.0, 1.0);
    out.uv = mix(g.uv0, g.uv1, c);
    out.col = vec4<f32>(
        f32((g.col >> 16u) & 255u) / 255.0,
        f32((g.col >> 8u) & 255u) / 255.0,
        f32(g.col & 255u) / 255.0,
        f32((g.col >> 24u) & 255u) / 255.0,
    );
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let coverage = textureSample(atlas, samp, in.uv).r;
    return vec4<f32>(in.col.rgb, in.col.a * coverage);
}
"#;

/// 文字层的 GPU 资源（管线 + 绑定组 + 实例数）。
pub struct TextGpu {
    pub pipeline: wgpu::RenderPipeline,
    pub bind: wgpu::BindGroup,
    pub count: u32,
}

impl TextGpu {
    /// 在线段之后追加文字 draw（调用方已保证在同一个 render pass 内）。
    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.draw(0..6, 0..self.count);
    }
}

/// 把一帧的 `TextScene` 上传成 GPU 资源；没有字形时返回 None。
pub fn create_gpu(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    cam_buf: &wgpu::Buffer,
    scene: &TextScene,
    format: wgpu::TextureFormat,
) -> Option<TextGpu> {
    if scene.instances.is_empty() {
        return None;
    }
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("text"),
        source: wgpu::ShaderSource::Wgsl(TEXT_SHADER.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("text"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("text"),
        bind_group_layouts: &[&bgl],
        push_constant_ranges: &[],
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("text"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    });

    let inst_bytes: &[u8] = bytemuck::cast_slice(&scene.instances);
    let inst_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("glyph-instances"),
        contents: inst_bytes,
        usage: wgpu::BufferUsages::STORAGE,
    });

    let atlas_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("glyph-atlas"),
        size: wgpu::Extent3d {
            width: scene.atlas_w,
            height: scene.atlas_h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &atlas_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &scene.atlas,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(scene.atlas_w),
            rows_per_image: Some(scene.atlas_h),
        },
        wgpu::Extent3d {
            width: scene.atlas_w,
            height: scene.atlas_h,
            depth_or_array_layers: 1,
        },
    );
    let atlas_view = atlas_tex.create_view(&Default::default());
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("glyph-sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });

    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("text"),
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: inst_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: cam_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&atlas_view) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&sampler) },
        ],
    });
    Some(TextGpu { pipeline, bind, count: scene.instances.len() as u32 })
}
