//! cads-web：把 cads-gpu 的段渲染内核搬进浏览器（wasm + wgpu）。
//!
//! - 参考实现：crates/cads-gpu/src/main.rs 的 WGSL（分段实例化 quad）、相机公式与
//!   `Seg{ a,b,color,width }` 24B 布局；这里保持逐字节一致的 GPU 记录，直接按块上传，不再
//!   在 CPU 侧重建 `Vec<Seg>`。
//! - 后端：优先 WebGPU（wgpu 的 BrowserWebGpu 后端）；WebGL2 没有 vertex-stage storage
//!   buffer，回退时改用 24B instance 顶点缓冲（unorm8x4 颜色，通道序 b,g,r,a）。
//! - 文字层：wasm 读不到系统字体文件，改用 **Canvas2D 叠加层**（同尺寸绝对定位 canvas，
//!   pointer-events:none）。相机变换用 `setTransform` 复刻 GPU 的
//!   `(p-center)*vec2(scale,-scale)+vec2(w/2,h/2)`，字号 = 世界字高（transform 缩放），
//!   锚点 0/1/2 用 textAlign，MTEXT 换行按 1.2 倍行高。
//! - 填充层：solid 多边形在 CPU 做耳切三角化（与 cads-gpu/fills.rs 同算法）；图案填充的
//!   45° 平行线交给 fragment shader 用投影距离 `fract` 解析求值（只画三角形，线在片元里
//!   按间距/夹角/相位切开）——避免在 wasm 里每帧重建上万条 hatch 线。
//! - 视口剔除：按块 aabb 与当前世界视口求交，把可见块合并成连续 instance run，
//!   每 run 一次 `draw(0..6, start..end)`（Chrome 支持非零 firstInstance）。
//! - 帧时间：`render()` 返回 CPU 提交耗时；`render_sync()` 用 1×1 probe copy + mapAsync
//!   等 GPU 完成（仅 WebGPU，wgpu 25 的 web 后端未实现 on_submitted_work_done）。
//! - 导出 API：init / init_backend / load / bounds / set_camera / set_cull / render /
//!   render_sync / stats。

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::CanvasRenderingContext2d;
use wgpu::util::DeviceExt;

/// 文字最小可读字号（设备像素）；小于它就跳过（与 native 的 MIN_EM_PX=0.75 不同：
/// Canvas2D 在 <1.5px 时只会糊成噪声，D/ES 概览下少画一半字形，观感更接近参考截图）。
const TEXT_MIN_EM_PX: f64 = 1.5;

/// MTEXT 行高倍率（与 cads-gpu/text.rs 的 `px * 1.2` 同口径）。
const TEXT_LINE_HEIGHT: f64 = 1.2;

// ---------------------------------------------------------------------------
// 内存水位：包装默认分配器，记录「当前已分配 / 峰值已分配」
// ---------------------------------------------------------------------------
//
// `wasm_bindgen::memory().buffer.byteLength` 是线性内存的历史高水位（只增不缩），
// 看不出 `drop` 之后是否真的回落；载入期峰值主要靠这组计数来观测。正式运行时的
// 开销只是一次原子加/减（wasm32 单线程 ⇒ 退化为普通内存读写）。
struct TrackingAlloc;

static ALLOC_LIVE: AtomicUsize = AtomicUsize::new(0);
/// 载入期峰值（由 [`mem_reset_peak`] 在每个载入开始时重置）。
static ALLOC_PEAK: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn alloc_note(delta: isize) {
    let live = if delta >= 0 {
        ALLOC_LIVE.fetch_add(delta as usize, Ordering::Relaxed) + delta as usize
    } else {
        ALLOC_LIVE.fetch_sub((-delta) as usize, Ordering::Relaxed) - (-delta) as usize
    };
    ALLOC_PEAK.fetch_max(live, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for TrackingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            alloc_note(layout.size() as isize);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            alloc_note(layout.size() as isize);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        alloc_note(-(layout.size() as isize));
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            alloc_note(new_size as isize - layout.size() as isize);
        }
        p
    }
}

#[global_allocator]
static GLOBAL: TrackingAlloc = TrackingAlloc;

fn alloc_live() -> f64 {
    ALLOC_LIVE.load(Ordering::Relaxed) as f64
}

fn alloc_peak() -> f64 {
    ALLOC_PEAK.load(Ordering::Relaxed) as f64
}

/// 清零峰值并把当前 live 作为起点；返回当前 live。
fn mem_reset_peak() -> f64 {
    let live = ALLOC_LIVE.load(Ordering::Relaxed);
    ALLOC_PEAK.store(live, Ordering::Relaxed);
    live as f64
}

/// 阶段打点：返回 `(当前 live, 到目前为止的峰值)`。
fn mem_mark() -> (f64, f64) {
    (alloc_live(), alloc_peak())
}

/// 与 cads-gpu 相同的相机 uniform（32B）。
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Cam {
    scale: f32,
    w: f32,
    h: f32,
    _pad: f32,
    center: [f32; 2],
    _pan: [f32; 2],
}

/// WebGPU 路径的 shader：与 cads-gpu 参考实现逐行一致（storage buffer + 常量角点展开）。
const SHADER_STORAGE: &str = r#"
struct Seg { a: vec2<f32>, b: vec2<f32>, col: u32, w: f32 };
struct Cam { scale: f32, w: f32, h: f32, _pad: f32, center: vec2<f32>, _pan: vec2<f32> };

@group(0) @binding(0) var<storage, read> segs: array<Seg>;
@group(0) @binding(1) var<uniform> cam: Cam;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
};

fn screen(p: vec2<f32>) -> vec2<f32> {
    return (p - cam.center) * vec2<f32>(cam.scale, -cam.scale) + vec2<f32>(cam.w * 0.5, cam.h * 0.5);
}

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VOut {
    let s = segs[ii];
    let p0 = screen(s.a);
    let p1 = screen(s.b);
    let d = p1 - p0;
    let l2 = dot(d, d);
    var dir = vec2<f32>(1.0, 0.0);
    if (l2 > 1e-8) { dir = d * inverseSqrt(l2); }
    let n = vec2<f32>(-dir.y, dir.x) * (max(s.w * cam.scale, 0.75) * 0.5);
    var corners: array<vec2<f32>, 6>;
    corners[0] = p0 + n; corners[1] = p0 - n; corners[2] = p1 + n;
    corners[3] = p1 + n; corners[4] = p0 - n; corners[5] = p1 - n;
    let sp = corners[vi];
    var out: VOut;
    out.pos = vec4<f32>(sp.x / cam.w * 2.0 - 1.0, 1.0 - sp.y / cam.h * 2.0, 0.0, 1.0);
    let a = f32((s.col >> 24u) & 255u) / 255.0;
    out.col = vec4<f32>(
        f32((s.col >> 16u) & 255u) / 255.0,
        f32((s.col >> 8u) & 255u) / 255.0,
        f32(s.col & 255u) / 255.0,
        a,
    );
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return in.col;
}
"#;

/// WebGL2 回退路径：24B instance 顶点缓冲（a,b,color,width），无 storage buffer。
/// 颜色内存序为 b,g,r,a（0xAARRGGBB 的小端字节序），这里换回 rgba。
const SHADER_VERTEX: &str = r#"
struct Cam { scale: f32, w: f32, h: f32, _pad: f32, center: vec2<f32>, _pan: vec2<f32> };

@group(0) @binding(0) var<uniform> cam: Cam;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
};

fn screen(p: vec2<f32>) -> vec2<f32> {
    return (p - cam.center) * vec2<f32>(cam.scale, -cam.scale) + vec2<f32>(cam.w * 0.5, cam.h * 0.5);
}

@vertex
fn vs_main(
    @builtin(vertex_index) vi: u32,
    @location(0) a: vec2<f32>,
    @location(1) b: vec2<f32>,
    @location(2) col: vec4<f32>,
    @location(3) w: f32,
) -> VOut {
    let p0 = screen(a);
    let p1 = screen(b);
    let d = p1 - p0;
    let l2 = dot(d, d);
    var dir = vec2<f32>(1.0, 0.0);
    if (l2 > 1e-8) { dir = d * inverseSqrt(l2); }
    let n = vec2<f32>(-dir.y, dir.x) * (max(w * cam.scale, 0.75) * 0.5);
    var corners: array<vec2<f32>, 6>;
    corners[0] = p0 + n; corners[1] = p0 - n; corners[2] = p1 + n;
    corners[3] = p1 + n; corners[4] = p0 - n; corners[5] = p1 - n;
    let sp = corners[vi];
    var out: VOut;
    out.pos = vec4<f32>(sp.x / cam.w * 2.0 - 1.0, 1.0 - sp.y / cam.h * 2.0, 0.0, 1.0);
    out.col = vec4<f32>(col.z, col.y, col.x, col.w);
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return in.col;
}
"#;

/// 选中高亮（WebGPU）：同一 24B 段记录布局、同一相机，几何与颜色只随 pick 结果变化。
///
/// 与段 shader 的唯一差异是线宽口径：段记录里的 `w` 是世界单位，高亮记录里的 `w`
/// 直接是**屏幕像素宽度**，所以缩放/平移都不需要重建高亮缓冲。
const SHADER_HL_STORAGE: &str = r#"
struct Seg { a: vec2<f32>, b: vec2<f32>, col: u32, w: f32 };
struct Cam { scale: f32, w: f32, h: f32, _pad: f32, center: vec2<f32>, _pan: vec2<f32> };

@group(0) @binding(0) var<storage, read> segs: array<Seg>;
@group(0) @binding(1) var<uniform> cam: Cam;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
    // 屏幕空间上沿段方向的距离（设备像素）：测量线的虚线在片元里按它取模。
    @location(1) md: f32,
};

fn screen(p: vec2<f32>) -> vec2<f32> {
    return (p - cam.center) * vec2<f32>(cam.scale, -cam.scale) + vec2<f32>(cam.w * 0.5, cam.h * 0.5);
}

@vertex
fn vs_hl(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VOut {
    let s = segs[ii];
    let p0 = screen(s.a);
    let p1 = screen(s.b);
    let d = p1 - p0;
    let l2 = dot(d, d);
    // 记录里的 w = 屏幕像素宽度（钳到 1..32px），与相机 scale 无关。
    let half = clamp(s.w, 1.0, 32.0) * 0.5;
    var dir = vec2<f32>(1.0, 0.0);
    if (l2 > 1e-8) { dir = d * inverseSqrt(l2); }
    let n = vec2<f32>(-dir.y, dir.x) * half;
    // 两端各沿切向外延 half（方形端帽）：零长度段/亚像素短段也至少是 w×w 的方块，
    // 否则 quad 在屏幕上宽度不足 1px 时采样不到任何像素中心，高亮等于没画。
    let ext = dir * half;
    let q0 = p0 - ext;
    let q1 = p1 + ext;
    var corners: array<vec2<f32>, 6>;
    corners[0] = q0 + n; corners[1] = q0 - n; corners[2] = q1 + n;
    corners[3] = q1 + n; corners[4] = q0 - n; corners[5] = q1 - n;
    let sp = corners[vi];
    var out: VOut;
    out.md = dot(sp - q0, dir);
    out.pos = vec4<f32>(sp.x / cam.w * 2.0 - 1.0, 1.0 - sp.y / cam.h * 2.0, 0.0, 1.0);
    let a = f32((s.col >> 24u) & 255u) / 255.0;
    out.col = vec4<f32>(
        f32((s.col >> 16u) & 255u) / 255.0,
        f32((s.col >> 8u) & 255u) / 255.0,
        f32(s.col & 255u) / 255.0,
        a,
    );
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return in.col;
}

/// 测量线：洋红虚线。按屏幕方向距离以 9 设备像素为周期开窗，缩放时虚线密度保持
/// 屏幕恒定（与线宽同口径，不随图纸缩放变稀）。
@fragment
fn fs_dash(in: VOut) -> @location(0) vec4<f32> {
    let f = fract(max(in.md, 0.0) / 9.0);
    if (f > 0.55) { discard; }
    return in.col;
}
"#;

/// 选中高亮（WebGL2 回退）：24B instance 顶点缓冲，`w` 同样是屏幕像素宽度。
const SHADER_HL_VERTEX: &str = r#"
struct Cam { scale: f32, w: f32, h: f32, _pad: f32, center: vec2<f32>, _pan: vec2<f32> };

@group(0) @binding(0) var<uniform> cam: Cam;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
    // 屏幕空间上沿段方向的距离（设备像素）：测量线的虚线在片元里按它取模。
    @location(1) md: f32,
};

fn screen(p: vec2<f32>) -> vec2<f32> {
    return (p - cam.center) * vec2<f32>(cam.scale, -cam.scale) + vec2<f32>(cam.w * 0.5, cam.h * 0.5);
}

@vertex
fn vs_hl(
    @builtin(vertex_index) vi: u32,
    @location(0) a: vec2<f32>,
    @location(1) b: vec2<f32>,
    @location(2) col: vec4<f32>,
    @location(3) w: f32,
) -> VOut {
    let p0 = screen(a);
    let p1 = screen(b);
    let d = p1 - p0;
    let l2 = dot(d, d);
    let half = clamp(w, 1.0, 32.0) * 0.5;
    var dir = vec2<f32>(1.0, 0.0);
    if (l2 > 1e-8) { dir = d * inverseSqrt(l2); }
    let n = vec2<f32>(-dir.y, dir.x) * half;
    // 两端各沿切向外延 half（方形端帽）：零长度/亚像素短段也至少 w×w 可见。
    let ext = dir * half;
    let q0 = p0 - ext;
    let q1 = p1 + ext;
    var corners: array<vec2<f32>, 6>;
    corners[0] = q0 + n; corners[1] = q0 - n; corners[2] = q1 + n;
    corners[3] = q1 + n; corners[4] = q0 - n; corners[5] = q1 - n;
    let sp = corners[vi];
    var out: VOut;
    out.md = dot(sp - q0, dir);
    out.pos = vec4<f32>(sp.x / cam.w * 2.0 - 1.0, 1.0 - sp.y / cam.h * 2.0, 0.0, 1.0);
    out.col = vec4<f32>(col.z, col.y, col.x, col.w);
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return in.col;
}

/// 测量线：与 WebGPU 版同一条虚线规则（9 设备像素周期）。
@fragment
fn fs_dash(in: VOut) -> @location(0) vec4<f32> {
    let f = fract(max(in.md, 0.0) / 9.0);
    if (f > 0.55) { discard; }
    return in.col;
}
"#;

/// 24B instance 顶点属性（WebGL2 回退）：a、b、color(unorm8x4)、width。
const VERTEX_ATTRS: [wgpu::VertexAttribute; 4] =
    wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Unorm8x4, 3 => Float32];

/// 填充层 shader：solid 三角形直接上色；图案填充只画三角形，45° 平行线在片元里按
/// 「投影距离 / 像素间距」解析求值（等价于 fills.rs 的 pattern_lines，但无需 CPU 建线）。
const SHADER_FILL: &str = r#"
struct Cam { scale: f32, w: f32, h: f32, _pad: f32, center: vec2<f32>, _pan: vec2<f32> };

@group(0) @binding(0) var<uniform> cam: Cam;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
    @location(1) dpx: f32,
    @location(2) step_px: f32,
    @location(3) line_px: f32,
};

fn screen(p: vec2<f32>) -> vec2<f32> {
    return (p - cam.center) * vec2<f32>(cam.scale, -cam.scale) + vec2<f32>(cam.w * 0.5, cam.h * 0.5);
}

fn unpack(col: u32) -> vec4<f32> {
    return vec4<f32>(
        f32((col >> 16u) & 255u) / 255.0,
        f32((col >> 8u) & 255u) / 255.0,
        f32(col & 255u) / 255.0,
        f32((col >> 24u) & 255u) / 255.0,
    );
}

// pv：顶点到本填充第一条图案线的有符号世界投影距离；spacing：图案线世界间距。
@vertex
fn vs_hatch(
    @location(0) p: vec2<f32>,
    @location(1) pv: f32,
    @location(2) lo: f32,
    @location(3) spacing: f32,
    @location(4) col: u32,
) -> VOut {
    let sp = screen(p);
    var out: VOut;
    out.pos = vec4<f32>(sp.x / cam.w * 2.0 - 1.0, 1.0 - sp.y / cam.h * 2.0, 0.0, 1.0);
    // 与 fills.rs 同口径：像素间距 <2px 时退化成 6px 像素间距。
    let px = max(abs(spacing) * cam.scale, 0.0);
    out.step_px = select(6.0, px, px >= 2.0);
    // pv 是相对 lo 的小量，相位单独由 lo 的像素投影取模得到（等价于 native 的
    // `start = floor(lo / step) * step`）：既避开大坐标下的浮点精度问题，
    // 又保证相邻填充的图案线在世界空间里对齐，画面才是连续长线而不是碎短线。
    let base = lo * cam.scale;
    out.dpx = pv * cam.scale + (base - out.step_px * floor(base / out.step_px));
    out.line_px = max(cam.scale, 0.75);
    out.col = unpack(col);
    return out;
}

@fragment
fn fs_hatch(in: VOut) -> @location(0) vec4<f32> {
    let f = fract(in.dpx / in.step_px);
    let d = min(f, 1.0 - f) * in.step_px;
    let cov = clamp(in.line_px * 0.5 + 0.5 - d, 0.0, 1.0);
    return vec4<f32>(in.col.rgb, in.col.a * cov);
}

struct SOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
};

@vertex
fn vs_solid(@location(0) p: vec2<f32>, @location(1) col: u32) -> SOut {
    let sp = screen(p);
    var out: SOut;
    out.pos = vec4<f32>(sp.x / cam.w * 2.0 - 1.0, 1.0 - sp.y / cam.h * 2.0, 0.0, 1.0);
    out.col = unpack(col);
    return out;
}

@fragment
fn fs_solid(in: SOut) -> @location(0) vec4<f32> {
    return in.col;
}
"#;

/// 图案填充顶点（24B）：世界坐标、相对投影距离、世界锚点、图案间距、颜色。
const HATCH_ATTRS: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
    0 => Float32x2,
    1 => Float32,
    2 => Float32,
    3 => Float32,
    4 => Uint32
];

/// 实心填充顶点（16B）：世界坐标、颜色。
const SOLID_ATTRS: [wgpu::VertexAttribute; 2] =
    wgpu::vertex_attr_array![0 => Float32x2, 1 => Uint32];

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct HatchVert {
    p: [f32; 2],
    pv: f32,
    lo: f32,
    spacing: f32,
    col: u32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct SolidVert {
    p: [f32; 2],
    col: u32,
    _pad: u32,
}

/// 一条文字记录（解析自 .cads texts 区，UTF-8 已解码）。
struct TextRec {
    x: f32,
    y: f32,
    h: f32,
    w: f32,
    rot: f32,
    color: u32,
    anchor: u8,
    s: String,
}

/// 段在 GPU 缓冲里的连续区间 + 该块的 aabb（世界坐标）用于视口剔除。
#[derive(Clone, Copy)]
struct SegBlock {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    start: u32,
    count: u32,
    /// 源分块下标（pick 时用它定位段字节；`.cads` 走 `Cads::segs`，分块包走段区偏移）。
    chunk: u32,
}

/// 选择粒度：一条段（块下标 + 块内段下标）。
///
/// 当前没有 entity handle 映射（.cads / worker 分块包都不带实体号），所以 public API
/// 里"选中"的身份就是 (block, seg)：同一张图重载后位置稳定，但跨图无意义。
#[derive(Clone, Copy)]
struct SelSeg {
    block: u32,
    seg: u32,
    a: [f32; 2],
    b: [f32; 2],
    color: u32,
    width: f32,
}

/// pick 的命中结果。
#[derive(Clone, Copy)]
struct PickHit {
    block: u32,
    seg: u32,
    /// 点击处的世界坐标（屏幕坐标经相机公式反解）。
    world: [f32; 2],
    /// 点到段的最近距离（世界单位）。
    dist: f32,
    /// 点到段的最近距离（屏幕像素）。
    dist_px: f32,
    /// 段自身的颜色（0xAARRGGBB）与世界线宽。
    color: u32,
    width: f32,
    a: [f32; 2],
    b: [f32; 2],
}

/// 拾取半径（屏幕像素）：点击点与段的距离小于它即算命中。
const PICK_RADIUS_PX: f32 = 6.0;

/// 最多同时高亮的段数（Shift 累加）。高亮缓冲按此容量预分配。
const HIGHLIGHT_CAPACITY: usize = 64;
/// 选中段本体：亮黄（不透明）。
const HIGHLIGHT_COLOR: u32 = 0xFFFFD400;
/// 选中段外圈光晕：青（alpha 0x44，压在段层上但仍能透出底图）。
const HIGHLIGHT_HALO: u32 = 0x44E6FFFF;
const HIGHLIGHT_CORE_PX: f32 = 3.0;
const HIGHLIGHT_HALO_PX: f32 = 9.0;

/// 最多同时保留的测量条数：超出时丢最旧的一条（世界坐标每点 16B，可忽略）。
const MEASURE_CAPACITY: usize = 32;
/// 测量线：洋红（0xFFFF3AD9），与选中高亮的亮黄/青拉开色相。
const MEASURE_COLOR: u32 = 0xFFFF3AD9;
/// 测量线宽（屏幕像素），与虚线周期 9px 同口径：缩放时线密度不变。
const MEASURE_WIDTH_PX: f32 = 2.0;

/// 测量点位十字标记的半臂长（设备像素，画在 Canvas2D 叠加层）。
const MEASURE_CROSS_PX: f64 = 6.0;

/// 一条完成的测量：世界坐标两端 + 由两端算出的距离/方位角。
#[derive(Clone, Copy)]
struct Measurement {
    a: [f32; 2],
    b: [f32; 2],
    dist: f32,
    /// 方位角（度，0..360）：+X 轴为 0°，世界 +Y 轴为 90°（数学正方向）。
    angle: f32,
}

/// 高亮缓冲：每段两条记录（先光晕后本体），总量固定 2×64 条 24B。
struct HlData {
    buf: wgpu::Buffer,
    /// WebGPU 用独立的 (storage, cam) bind group；WebGL2 复用 cam_bind。
    bind: Option<wgpu::BindGroup>,
    capacity: u32,
    /// 本次实际要画的 instance 数（1 条段 = 6 顶点 quad）。
    n: u32,
}

/// pick 的 CPU 段数据来源。两条路径都**保留载入时的原始字节**，pick 时按块切片直读
/// （零拷贝）；只有单条 24B 记录会被 `pod_read_unaligned` 拷到栈上做距离判断。
enum PickSrc {
    /// `.cads`：`Cads` 内部 `data` 常驻，`Cads::segs(i)` 本身就是零拷贝视图。
    Cads(cads::Cads),
    /// worker 分块包：整包字节常驻，段区自 `seg_off` 起、按块连续排列。
    Pack { bytes: Vec<u8>, seg_off: usize },
}

/// 填充层的 GPU 几何（solid 与图案共享一次 load 构建，与相机无关）。
struct FillData {
    hatch: Option<(wgpu::Buffer, u32)>,
    solid: Option<(wgpu::Buffer, u32)>,
}

/// Canvas2D 文字叠加层（与主 canvas 同尺寸、绝对定位、不吃鼠标事件）。
struct Overlay {
    canvas: web_sys::HtmlCanvasElement,
    ctx: CanvasRenderingContext2d,
    w: u32,
    h: u32,
}

/// DWG 直解的耗时拆解（走 .cads 路径时为 None）。
///
/// 分段口径与 native `dwg-rs --tocads` 一致：decode → expand（段）→ texts → fills
/// → build_chunks → write .cads → 上传。`load_ms` 是整条链的总时长。
#[derive(Clone, Copy, Default)]
struct DwgTiming {
    dwg_bytes: u64,
    /// 直读路径不再生成 .cads 字节；保留字段给旧宿主（恒为 0）。
    cads_bytes: u64,
    decode_ms: f64,
    expand_ms: f64,
    texts_ms: f64,
    fills_ms: f64,
    chunks_ms: f64,
    write_ms: f64,
    total_ms: f64,
    segments: u64,
    texts: u64,
    fills: u64,
    /// 载入期内存水位（分配器口径，单位字节）：每个阶段结束时的 live 与该阶段峰值。
    m_decode_live: f64,
    m_decode_peak: f64,
    m_expand_live: f64,
    m_expand_peak: f64,
    m_chunks_live: f64,
    m_chunks_peak: f64,
    m_upload_live: f64,
    m_upload_peak: f64,
    /// load 全部完成后的 live（应接近保留的块数据大小）。
    m_end_live: f64,
    /// 整条链的分配器峰值。
    m_peak: f64,
}

/// DWG 直解后保留在 wasm 侧的场景数据，只为「显式保存」服务。
///
/// 渲染需要的段已经全部写进 GPU 缓冲；这里不再保留 `.cads` 字节、也不再构造
/// 常驻 `Cads` 副本，只留分块（每段 16B 量化记录，见 cads::QChunk）。
struct SavedScene {
    bounds: cads::Bounds,
    chunks: Vec<cads::ChunkData>,
}


enum SegData {
    /// WebGPU：storage buffer + (segs, cam) bind group。
    /// `buf` 由 bind group 持有引用，这里保留句柄便于后续扩容/重建，暂不读取。
    Storage {
        #[allow(dead_code)]
        buf: wgpu::Buffer,
        bind: wgpu::BindGroup,
        bytes: u64,
    },
    /// WebGL2：instance 顶点缓冲 + 只有 cam 的 bind group。
    Vertex {
        #[allow(dead_code)]
        buf: wgpu::Buffer,
        bytes: u64,
    },
}

struct Probe {
    tex: wgpu::Texture,
    buf: wgpu::Buffer,
}

struct Renderer {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    fill_bind: wgpu::BindGroup,
    hatch_pipeline: wgpu::RenderPipeline,
    solid_pipeline: wgpu::RenderPipeline,
    cam_buf: wgpu::Buffer,
    cam: Cam,
    /// 清屏色（0..1，alpha 恒为 1；由宿主按主题设置，默认 DSH 暗色 #0c0c0e）。
    bg: wgpu::Color,
    cam_bind: Option<wgpu::BindGroup>,
    seg: Option<SegData>,
    n_segs: u32,
    canvas: web_sys::HtmlCanvasElement,
    backend: &'static str,
    adapter_name: String,
    max_buf: u64,
    max_storage_binding: u64,
    probe: Option<Probe>,
    // 文字层 / 填充层 / 视口剔除
    overlay: Option<Overlay>,
    texts: Vec<TextRec>,
    seg_blocks: Vec<SegBlock>,
    fill: Option<FillData>,
    cull: bool,
    // 统计
    file_bytes: usize,
    chunks: u32,
    load_ms: f64,
    /// 输入源：`.cads` 为 None，DWG 直解为 Some（stats() 里输出拆解耗时）。
    dwg: Option<DwgTiming>,
    last_render_cpu_ms: f64,
    last_sync_ms: f64,
    last_text_ms: f64,
    last_visible_segs: u32,
    last_runs: u32,
    last_texts_drawn: u32,
    fill_records: u32,
    fill_tris: u32,
    hatch_verts: u32,
    solid_verts: u32,
    heap_peak: f64,
    /// 分配器口径的峰值（`heap_peak` 是线性内存高水位，口径不同，两者都保留）。
    alloc_peak: f64,
    /// DWG 直解保留的分块（只有走 `load_dwg` 时才有；`.cads` 路径为 None）。
    saved: Option<SavedScene>,
    // 选择 / pick（段粒度，见 SelSeg 的注释）
    hl: HlData,
    hl_pipeline: wgpu::RenderPipeline,
    /// pick 的段数据来源：`.cads` 的 `Cads` 或 worker 分块包字节；`load_dwg` 走 `saved`。
    pick_src: Option<PickSrc>,
    /// 当前选中的段（最多 HIGHLIGHT_CAPACITY 条）。
    sel: Vec<SelSeg>,
    /// 双击前的选中快照：双击是 fit 手势，不该顺手改掉选择。
    sel_undo: Vec<SelSeg>,
    pick_ms: f64,
    pick_calls: u32,
    /// 高亮缓冲共重建了几次（pick 结果变化才 +1，相机变化不动）。
    hl_builds: u32,
    /// 最近一次 pick 扫过的段数 / 做 aabb 判断的块数（性能自查用）。
    pick_scanned: u32,
    pick_blocks: u32,
    // 测量（独立 buffer + 独立 pipeline，与选择高亮互不覆盖）
    /// 洋红测量线：每条 1 条 24B 记录（w 为屏幕像素宽），只在测量变化时重建。
    measure: HlData,
    measure_pipeline: wgpu::RenderPipeline,
    /// 已完成的测量（按落点顺序；最多 MEASURE_CAPACITY 条）。
    measures: Vec<Measurement>,
    /// 已落第一个点、等待第二个点的世界坐标。
    measure_pending: Option<[f32; 2]>,
    /// 是否处于测量会话（Alt 点击进入，Esc 退出）。
    measure_mode: bool,
    /// 最近一次 measure_add 的 CPU 耗时（ms）。
    measure_ms: f64,
    /// 测量 buffer 重建次数（只有测量记录变化才 +1）。
    measure_builds: u32,
    hdr: cads::Header,
}

thread_local! {
    static STATE: RefCell<Option<Renderer>> = const { RefCell::new(None) };
}

fn now_ms() -> f64 {
    web_sys::window()
        .and_then(|w| w.performance())
        .map(|p| p.now())
        .unwrap_or_else(js_sys::Date::now)
}

fn js_err(e: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&e.to_string())
}

fn with_renderer<F, T>(f: F) -> Result<T, JsValue>
where
    F: FnOnce(&mut Renderer) -> Result<T, JsValue>,
{
    STATE.with(|s| match s.borrow_mut().as_mut() {
        Some(r) => f(r),
        None => Err(JsValue::from_str("renderer 未初始化：先调用 init(canvas_id)")),
    })
}

fn heap_bytes() -> f64 {
    let mem = wasm_bindgen::memory();
    if let Ok(buf) = js_sys::Reflect::get(&mem, &JsValue::from_str("buffer")) {
        if let Ok(ab) = buf.dyn_into::<js_sys::ArrayBuffer>() {
            return ab.byte_length() as f64;
        }
    }
    0.0
}

fn has_navigator_gpu() -> bool {
    let nav = match web_sys::window() {
        Some(w) => w.navigator(),
        None => return false,
    };
    match js_sys::Reflect::get(&nav, &JsValue::from_str("gpu")) {
        Ok(v) => !v.is_undefined() && !v.is_null(),
        Err(_) => false,
    }
}

// ---------------------------------------------------------------------------
// 文字层：Canvas2D 叠加层
// ---------------------------------------------------------------------------

/// 在 src 主画布后面插入一个同尺寸 canvas，绝对定位、不吃鼠标事件。
fn create_overlay(src: &web_sys::HtmlCanvasElement) -> Result<Overlay, JsValue> {
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("没有 window"))?;
    let document = window
        .document()
        .ok_or_else(|| JsValue::from_str("没有 document"))?;
    let parent = src
        .parent_node()
        .ok_or_else(|| js_err("主 canvas 没有父节点，无法挂叠加层"))?;
    let el = document.create_element("canvas")?;
    let canvas: web_sys::HtmlCanvasElement = el
        .dyn_into()
        .map_err(|_| js_err("create_element(canvas) 不是 HtmlCanvasElement"))?;
    let w = src.width().max(1);
    let h = src.height().max(1);
    canvas.set_width(w);
    canvas.set_height(h);
    {
        let style = canvas.style();
        style.set_property("position", "absolute")?;
        style.set_property("pointer-events", "none")?;
        style.set_property("z-index", "2")?;
        style.set_property("left", &format!("{}px", src.offset_left()))?;
        style.set_property("top", &format!("{}px", src.offset_top()))?;
        let dpr = window.device_pixel_ratio().max(1.0);
        let cw = if src.client_width() > 0 {
            src.client_width() as f64
        } else {
            w as f64 / dpr
        };
        let ch = if src.client_height() > 0 {
            src.client_height() as f64
        } else {
            h as f64 / dpr
        };
        style.set_property("width", &format!("{cw}px"))?;
        style.set_property("height", &format!("{ch}px"))?;
    }
    parent.append_child(canvas.as_ref())?;
    let ctx = canvas
        .get_context("2d")?
        .ok_or_else(|| js_err("叠加层拿不到 2d 上下文"))?
        .dyn_into::<CanvasRenderingContext2d>()
        .map_err(|_| js_err("get_context(2d) 不是 CanvasRenderingContext2d"))?;
    Ok(Overlay {
        canvas,
        ctx,
        w,
        h,
    })
}

/// 让叠加层跟上主画布：设备像素尺寸 + 位置 + CSS 盒尺寸。
fn sync_overlay(o: &mut Overlay, src: &web_sys::HtmlCanvasElement) -> Result<(), JsValue> {
    let w = src.width().max(1);
    let h = src.height().max(1);
    if w != o.w || h != o.h {
        o.canvas.set_width(w);
        o.canvas.set_height(h);
        o.w = w;
        o.h = h;
    }
    let style = o.canvas.style();
    style.set_property("left", &format!("{}px", src.offset_left()))?;
    style.set_property("top", &format!("{}px", src.offset_top()))?;
    let dpr = web_sys::window()
        .map(|w| w.device_pixel_ratio().max(1.0))
        .unwrap_or(1.0);
    let cw = if src.client_width() > 0 {
        src.client_width() as f64
    } else {
        w as f64 / dpr
    };
    let ch = if src.client_height() > 0 {
        src.client_height() as f64
    } else {
        h as f64 / dpr
    };
    style.set_property("width", &format!("{cw}px"))?;
    style.set_property("height", &format!("{ch}px"))?;
    Ok(())
}

/// 用与 GPU 完全相同的相机变换把文字画到叠加层上。
///
/// 相机：`screen(p) = (p - center)*vec2(scale,-scale) + vec2(w/2,h/2)`，w/h 是 device px。
/// 叠加层先用 `setTransform(scale, 0, 0, scale, sx, sy)` 把世界原点搬到锚点屏幕位置，
/// 再 `rotate(-rot)`，字号直接用世界字高 ⇒ 设备像素字号 = h*scale。
fn draw_text(r: &mut Renderer) -> Result<(), JsValue> {
    let t0 = now_ms();
    let cam = r.cam;
    let scale = cam.scale as f64;
    let cx = cam.center[0] as f64;
    let cy = cam.center[1] as f64;
    let sw = cam.w as f64;
    let sh = cam.h as f64;
    let mut drawn = 0u32;
    // 测量点位十字：每帧按当前相机重画，跟随平移/缩放；先克隆成局部坐标，
    // 避免与下面 `r.overlay.as_mut()` 的可变借用冲突。
    let mut marks: Vec<[f32; 2]> = Vec::with_capacity(r.measures.len() * 2 + 1);
    for m in &r.measures {
        marks.push(m.a);
        marks.push(m.b);
    }
    if let Some(p) = r.measure_pending {
        marks.push(p);
    }
    if let Some(o) = r.overlay.as_mut() {
        if o.w != r.config.width || o.h != r.config.height {
            sync_overlay(o, &r.canvas)?;
        }
        let ctx = &o.ctx;
        ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0)?;
        ctx.clear_rect(0.0, 0.0, o.w as f64, o.h as f64);
        if scale.is_finite() && scale > 0.0 {
            let family = "'PingFang SC','Microsoft YaHei','Noto Sans CJK SC',sans-serif";
            let mut font = String::new();
            let mut fill = String::new();
            let mut align = String::new();
            for t in &r.texts {
                if t.h <= 0.0 || !t.h.is_finite() || !t.x.is_finite() || !t.y.is_finite() {
                    continue;
                }
                let em = t.h as f64 * scale;
                if !(em >= TEXT_MIN_EM_PX) {
                    continue;
                }
                let sx = (t.x as f64 - cx) * scale + sw * 0.5;
                let sy = -(t.y as f64 - cy) * scale + sh * 0.5;
                let ext = (t.w as f64).abs() * scale + em * 2.5 + 8.0;
                if sx < -ext || sx > sw + ext || sy < -ext * 1.5 || sy > sh + ext * 1.5 {
                    continue;
                }
                let text = t.s.as_str();
                if text.trim().is_empty() {
                    continue;
                }
                let want = format!("{}px {}", t.h, family);
                if want != font {
                    ctx.set_font(&want);
                    font = want;
                }
                let c = t.color;
                let a = (c >> 24) & 0xFF;
                let cs = if a == 0xFF {
                    format!("#{:02x}{:02x}{:02x}", (c >> 16) & 0xFF, (c >> 8) & 0xFF, c & 0xFF)
                } else {
                    format!(
                        "rgba({},{},{},{:.3})",
                        (c >> 16) & 0xFF,
                        (c >> 8) & 0xFF,
                        c & 0xFF,
                        a as f64 / 255.0
                    )
                };
                if cs != fill {
                    ctx.set_fill_style_str(&cs);
                    fill = cs;
                }
                let al = match t.anchor {
                    1 => "center",
                    2 => "right",
                    _ => "left",
                };
                if al != align {
                    ctx.set_text_align(al);
                    align = al.to_string();
                }
                let rot = if t.rot.is_finite() { -(t.rot as f64) } else { 0.0 };
                ctx.set_transform(scale, 0.0, 0.0, scale, sx, sy)?;
                if rot != 0.0 {
                    ctx.rotate(rot)?;
                }
                let mut line_no = 0usize;
                for line in text.split('\n') {
                    let y = line_no as f64 * TEXT_LINE_HEIGHT * t.h as f64;
                    let _ = ctx.fill_text(line, 0.0, y);
                    line_no += 1;
                }
                drawn += 1;
            }
        }
        // 测量点位十字标记（与文字同相机、每帧重画；洋红与选中高亮区分）。
        if !marks.is_empty() && scale.is_finite() && scale > 0.0 {
            ctx.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0)?;
            ctx.set_stroke_style_str("#ff3ad9");
            ctx.set_line_width(1.5);
            ctx.begin_path();
            for p in &marks {
                let sx = (p[0] as f64 - cx) * scale + sw * 0.5;
                let sy = -(p[1] as f64 - cy) * scale + sh * 0.5;
                if sx < -8.0 || sx > sw + 8.0 || sy < -8.0 || sy > sh + 8.0 {
                    continue;
                }
                ctx.move_to(sx - MEASURE_CROSS_PX, sy);
                ctx.line_to(sx + MEASURE_CROSS_PX, sy);
                ctx.move_to(sx, sy - MEASURE_CROSS_PX);
                ctx.line_to(sx, sy + MEASURE_CROSS_PX);
            }
            ctx.stroke();
        }
    }
    r.last_texts_drawn = drawn;
    r.last_text_ms = now_ms() - t0;
    Ok(())
}

// ---------------------------------------------------------------------------
// 填充层：solid 耳切三角化（移植 fills.rs）+ 图案填充顶点
// ---------------------------------------------------------------------------

/// 与 cads-gpu/fills.rs 的 fill_color 同口径：alpha=0 视为不透明。
fn fill_color(color: u32, alpha: u8) -> u32 {
    let a = if alpha == 0 { 0xFF } else { u32::from(alpha) };
    (a << 24) | (color & 0x00FF_FFFF)
}

/// 文字去重键：位模式 + 锚点 + 内容（与 native 口径一致）。
type TextKey = (u32, u32, u32, u32, u32, u8, String);

/// 去重后追加一条文字（`.cads` 路径与 DWG 直解路径共用同一口径）。
#[allow(clippy::too_many_arguments)]
fn push_text(
    out: &mut Vec<TextRec>,
    seen: &mut std::collections::HashSet<TextKey>,
    dupes: &mut u32,
    x: f32,
    y: f32,
    h: f32,
    w: f32,
    rot: f32,
    color: u32,
    anchor: u8,
    s: String,
) {
    let key = (
        x.to_bits(),
        y.to_bits(),
        h.to_bits(),
        w.to_bits(),
        rot.to_bits(),
        anchor,
        s.clone(),
    );
    if !seen.insert(key) {
        *dupes += 1;
        return;
    }
    out.push(TextRec {
        x,
        y,
        h,
        w,
        rot,
        color,
        anchor,
        s,
    });
}

/// 从分块里的文字记录构建文字层（DWG 直解路径，顺序与 .cads 文件里一致）。
fn texts_from_records<'a>(records: impl Iterator<Item = &'a cads::TextRecord>) -> (Vec<TextRec>, u32) {
    let mut out: Vec<TextRec> = Vec::new();
    let mut seen: std::collections::HashSet<TextKey> = std::collections::HashSet::new();
    let mut dupes = 0u32;
    for t in records {
        push_text(
            &mut out,
            &mut seen,
            &mut dupes,
            t.x,
            t.y,
            t.h,
            t.w,
            t.rot,
            t.color,
            t.anchor,
            t.text.clone(),
        );
    }
    (out, dupes)
}

/// 解析 .cads 的 texts 区（32B 记录 + UTF-8 池），并做与 native 相同的去重。
fn parse_texts(data: &cads::Cads) -> (Vec<TextRec>, u32) {
    let mut out: Vec<TextRec> = Vec::with_capacity(data.total_texts() as usize);
    let mut seen: std::collections::HashSet<TextKey> = std::collections::HashSet::new();
    let mut dupes = 0u32;
    for i in 0..data.chunks.len() {
        let ch = data.chunks[i];
        if ch.texts == 0 {
            continue;
        }
        let bytes = data.chunk_bytes(i);
        let text_start = ch.segs as usize * cads::SEG_SIZE;
        let need = text_start + ch.texts as usize * cads::TEXT_SIZE;
        if bytes.len() < need {
            continue;
        }
        for j in 0..ch.texts as usize {
            let o = text_start + j * cads::TEXT_SIZE;
            let f = |k: usize| f32::from_le_bytes(bytes[o + k..o + k + 4].try_into().unwrap());
            let u = |k: usize| u32::from_le_bytes(bytes[o + k..o + k + 4].try_into().unwrap());
            let len = bytes[o + 25] as usize | (bytes[o + 26] as usize) << 8 | (bytes[o + 27] as usize) << 16;
            let str_off = u(28) as usize;
            let s = if str_off <= bytes.len() && str_off + len <= bytes.len() {
                String::from_utf8_lossy(&bytes[str_off..str_off + len]).into_owned()
            } else {
                String::new()
            };
            let (x, y, h, w, rot, color) = (f(0), f(4), f(8), f(12), f(16), u(20));
            let anchor = bytes[o + 24];
            push_text(&mut out, &mut seen, &mut dupes, x, y, h, w, rot, color, anchor, s);
        }
    }
    (out, dupes)
}

/// 构建填充几何：solid → 三角形顶点；图案 → 三角形顶点 + (投影距离, 间距)。
fn build_fill_geometry(data: &cads::Cads) -> (Vec<HatchVert>, Vec<SolidVert>, u32, u32) {
    build_fill_geometry_from((0..data.chunks.len()).flat_map(|i| data.fills(i)))
}

/// 填充几何的共用实现：`.cads` 与 DWG 直解两条路径用同一份三角化逻辑。
///
/// v3 起一条 fill 可带多环（`rings[0]` 外环、其余为孔），所有环作为一组按 even-odd
/// 解释：嵌套环挖孔、互不相交的环各自成块。几何本体走 `cads::fillgeom`（与 native
/// 渲染器 `cads-gpu/src/fills.rs` 共用同一份实现），这里只负责顶点打包与图案参数。
fn build_fill_geometry_from(
    fills: impl Iterator<Item = cads::FillRecord>,
) -> (Vec<HatchVert>, Vec<SolidVert>, u32, u32) {
    let mut hatch: Vec<HatchVert> = Vec::new();
    let mut solid: Vec<SolidVert> = Vec::new();
    let mut records = 0u32;
    let mut tris = 0u32;
    let mut rings: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut geo: Vec<cads::fillgeom::Tri> = Vec::new();
    for fill in fills {
        records += 1;
        rings.clear();
        for ring in &fill.rings {
            if let Some(cleaned) = cads::fillgeom::clean_ring(ring) {
                rings.push(cleaned);
            }
        }
        if rings.is_empty() {
            continue;
        }
        let color = fill_color(fill.color, fill.alpha);
        let pattern = fill.spacing.abs() > 0.0 && fill.alpha != 0;
        // 图案参数只与 fill 有关（相位锚定在本 fill 所有环点上的最小投影）。
        let mut nx = 0.0f32;
        let mut ny = 0.0f32;
        let mut lo = 0.0f32;
        if pattern {
            let angle = if fill.angle.is_finite() { fill.angle } else { 0.0 }
                + std::f32::consts::FRAC_PI_4;
            nx = -angle.sin();
            ny = angle.cos();
            let mut m = f32::INFINITY;
            for ring in &rings {
                for p in ring {
                    m = m.min(p[0] * nx + p[1] * ny);
                }
            }
            if !m.is_finite() {
                continue;
            }
            lo = m;
        }
        // 三角化：单环耳切（自接触边界先按捏合点拆环），多环 even-odd 水平带梯形分解。
        geo.clear();
        cads::fillgeom::triangulate_region(&rings, &mut geo);
        tris += geo.len() as u32;
        for t in &geo {
            for p in [t.a, t.b, t.c] {
                if pattern {
                    hatch.push(HatchVert {
                        p,
                        pv: p[0] * nx + p[1] * ny - lo,
                        lo,
                        spacing: fill.spacing.abs(),
                        col: color,
                    });
                } else {
                    solid.push(SolidVert { p, col: color, _pad: 0 });
                }
            }
        }
    }
    (hatch, solid, records, tris)
}

fn make_pipeline(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    vs: &str,
    fs: &str,
    format: wgpu::TextureFormat,
    vertex_buffers: &[wgpu::VertexBufferLayout<'static>],
) -> wgpu::RenderPipeline {
    let target = Some(wgpu::ColorTargetState {
        format,
        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
        write_mask: wgpu::ColorWrites::ALL,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vs),
            buffers: vertex_buffers,
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs),
            targets: &[target],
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
    })
}

async fn build_renderer(
    canvas: &web_sys::HtmlCanvasElement,
    backends: wgpu::Backends,
    w: u32,
    h: u32,
) -> Result<Renderer, String> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends,
        ..Default::default()
    });
    let surface = instance
        .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
        .map_err(|e| format!("create_surface: {e}"))?;
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        })
        .await
        .map_err(|e| format!("request_adapter: {e}"))?;
    let info = adapter.get_info();
    let limits = adapter.limits();
    let is_webgpu = info.backend == wgpu::Backend::BrowserWebGpu;
    let backend: &'static str = if is_webgpu { "webgpu" } else { "webgl2" };

    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("cads-web"),
            required_features: wgpu::Features::empty(),
            required_limits: limits.clone(),
            memory_hints: Default::default(),
            trace: wgpu::Trace::Off,
        })
        .await
        .map_err(|e| format!("request_device: {e}"))?;

    device.on_uncaptured_error(Box::new(|e| {
        web_sys::console::error_1(&JsValue::from_str(&format!("wgpu uncaptured: {e}")));
    }));

    let caps = surface.get_capabilities(&adapter);
    // 参考实现写 Rgba8Unorm（非 sRGB 字节直出），canvas 上也选非 sRGB 格式，颜色口径一致。
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|f| !f.is_srgb())
        .unwrap_or(wgpu::TextureFormat::Bgra8Unorm);
    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        width: w.max(1),
        height: h.max(1),
        present_mode: wgpu::PresentMode::Fifo,
        alpha_mode: caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or(wgpu::CompositeAlphaMode::Opaque),
        view_formats: vec![],
        desired_maximum_frame_latency: 2,
    };
    surface.configure(&device, &config);

    let cam = Cam {
        scale: 1.0,
        w: w as f32,
        h: h as f32,
        _pad: 0.0,
        center: [0.0, 0.0],
        _pan: [0.0, 0.0],
    };
    let cam_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("cam"),
        contents: bytemuck::bytes_of(&cam),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    });

    let uniform_entry = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    };
    let bgl = if is_webgpu {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("segs+cam"),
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
                uniform_entry(1),
            ],
        })
    } else {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("cam"),
            entries: &[uniform_entry(0)],
        })
    };
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("cads-web"),
        bind_group_layouts: &[&bgl],
        push_constant_ranges: &[],
    });

    let shader_src = if is_webgpu { SHADER_STORAGE } else { SHADER_VERTEX };
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("lines"),
        source: wgpu::ShaderSource::Wgsl(shader_src.into()),
    });
    let vbufs: [wgpu::VertexBufferLayout<'static>; 1] = [wgpu::VertexBufferLayout {
        array_stride: 24,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &VERTEX_ATTRS,
    }];
    let pipeline = if is_webgpu {
        make_pipeline(&device, "lines", &layout, &shader, "vs_main", "fs_main", format, &[])
    } else {
        make_pipeline(&device, "lines", &layout, &shader, "vs_main", "fs_main", format, &vbufs)
    };

    // 选中高亮：与段共用布局/绑定组（storage 或 vertex),只换 shader（线宽口径不同）。
    let hl_shader_src = if is_webgpu { SHADER_HL_STORAGE } else { SHADER_HL_VERTEX };
    let hl_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("highlight"),
        source: wgpu::ShaderSource::Wgsl(hl_shader_src.into()),
    });
    let hl_pipeline = if is_webgpu {
        make_pipeline(&device, "highlight", &layout, &hl_shader, "vs_hl", "fs_main", format, &[])
    } else {
        make_pipeline(&device, "highlight", &layout, &hl_shader, "vs_hl", "fs_main", format, &vbufs)
    };
    // 测量线：复用同一份段记录布局/相机绑定，只把片元入口换成分段虚线。
    let measure_pipeline = if is_webgpu {
        make_pipeline(&device, "measure", &layout, &hl_shader, "vs_hl", "fs_dash", format, &[])
    } else {
        make_pipeline(&device, "measure", &layout, &hl_shader, "vs_hl", "fs_dash", format, &vbufs)
    };
    // 高亮缓冲按容量预分配（2 条记录/段：光晕 + 本体），pick 变化时只 write_buffer 这 3KB。
    let hl_bytes = (HIGHLIGHT_CAPACITY * 2 * cads::SEG_SIZE) as u64;
    let hl_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("highlight"),
        size: hl_bytes,
        usage: if is_webgpu {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST
        } else {
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST
        },
        mapped_at_creation: false,
    });
    let hl_bind = if is_webgpu {
        Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("highlight"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: hl_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: cam_buf.as_entire_binding(),
                },
            ],
        }))
    } else {
        None
    };
    let hl = HlData {
        buf: hl_buf,
        bind: hl_bind,
        capacity: (HIGHLIGHT_CAPACITY * 2) as u32,
        n: 0,
    };

    // 测量缓冲：容量独立（不再乘 2），只装洋红虚线；与高亮缓冲互不覆盖。
    let measure_bytes = (MEASURE_CAPACITY * cads::SEG_SIZE) as u64;
    let measure_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("measure"),
        size: measure_bytes,
        usage: if is_webgpu {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST
        } else {
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST
        },
        mapped_at_creation: false,
    });
    let measure_bind = if is_webgpu {
        Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("measure"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: measure_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: cam_buf.as_entire_binding(),
                },
            ],
        }))
    } else {
        None
    };
    let measure = HlData {
        buf: measure_buf,
        bind: measure_bind,
        capacity: MEASURE_CAPACITY as u32,
        n: 0,
    };

    let cam_bind = if is_webgpu {
        None
    } else {
        Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cam"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: cam_buf.as_entire_binding(),
            }],
        }))
    };

    // 填充层：cam-only bind group + 两个管线（图案 hatch / 实心 solid）。
    let fill_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("fill-cam"),
        entries: &[uniform_entry(0)],
    });
    let fill_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("fills"),
        bind_group_layouts: &[&fill_bgl],
        push_constant_ranges: &[],
    });
    let fill_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("fill-cam"),
        layout: &fill_bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: cam_buf.as_entire_binding(),
        }],
    });
    let fill_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("fills"),
        source: wgpu::ShaderSource::Wgsl(SHADER_FILL.into()),
    });
    let hatch_vbufs: [wgpu::VertexBufferLayout<'static>; 1] = [wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<HatchVert>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &HATCH_ATTRS,
    }];
    let solid_vbufs: [wgpu::VertexBufferLayout<'static>; 1] = [wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<SolidVert>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &SOLID_ATTRS,
    }];
    let hatch_pipeline = make_pipeline(
        &device,
        "fill-hatch",
        &fill_layout,
        &fill_shader,
        "vs_hatch",
        "fs_hatch",
        format,
        &hatch_vbufs,
    );
    let solid_pipeline = make_pipeline(
        &device,
        "fill-solid",
        &fill_layout,
        &fill_shader,
        "vs_solid",
        "fs_solid",
        format,
        &solid_vbufs,
    );

    // 1×1 probe：给 render_sync 做「等 GPU 完成」的读回锚点（WebGPU 才有 MAP_READ）。
    let probe = if is_webgpu {
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("probe"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("probe_readback"),
            size: 256,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        Some(Probe { tex, buf })
    } else {
        None
    };

    web_sys::console::log_1(&JsValue::from_str(&format!(
        "cads-web: adapter={} backend={} format={:?} max_buf={}MB max_storage_binding={}MB",
        info.name,
        backend,
        format,
        limits.max_buffer_size / (1 << 20),
        limits.max_storage_buffer_binding_size / (1 << 20),
    )));

    Ok(Renderer {
        surface,
        device,
        queue,
        config,
        pipeline,
        fill_bind,
        hatch_pipeline,
        solid_pipeline,
        cam_buf,
        cam,
        bg: wgpu::Color {
            r: 12.0 / 255.0,
            g: 12.0 / 255.0,
            b: 14.0 / 255.0,
            a: 1.0,
        },
        cam_bind,
        seg: None,
        n_segs: 0,
        canvas: canvas.clone(),
        backend,
        adapter_name: info.name.clone(),
        max_buf: limits.max_buffer_size as u64,
        max_storage_binding: limits.max_storage_buffer_binding_size as u64,
        probe,
        overlay: None,
        texts: Vec::new(),
        seg_blocks: Vec::new(),
        fill: None,
        cull: true,
        file_bytes: 0,
        chunks: 0,
        load_ms: 0.0,
        dwg: None,
        last_render_cpu_ms: 0.0,
        last_sync_ms: 0.0,
        last_text_ms: 0.0,
        last_visible_segs: 0,
        last_runs: 0,
        last_texts_drawn: 0,
        fill_records: 0,
        fill_tris: 0,
        hatch_verts: 0,
        solid_verts: 0,
        heap_peak: heap_bytes(),
        alloc_peak: alloc_peak(),
        saved: None,
        hl,
        hl_pipeline,
        measure,
        measure_pipeline,
        measures: Vec::new(),
        measure_pending: None,
        measure_mode: false,
        measure_ms: 0.0,
        measure_builds: 0,
        pick_src: None,
        sel: Vec::new(),
        sel_undo: Vec::new(),
        pick_ms: 0.0,
        pick_calls: 0,
        hl_builds: 0,
        pick_scanned: 0,
        pick_blocks: 0,
        hdr: cads::Header::default(),
    })
}

async fn init_impl(canvas_id: String, forced: Option<String>) -> Result<(), JsValue> {
    console_error_panic_hook::set_once();
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("没有 window"))?;
    let document = window
        .document()
        .ok_or_else(|| JsValue::from_str("没有 document"))?;
    let el = document
        .get_element_by_id(&canvas_id)
        .ok_or_else(|| JsValue::from_str(&format!("找不到 canvas #{canvas_id}")))?;
    let canvas: web_sys::HtmlCanvasElement = el
        .dyn_into()
        .map_err(|_| JsValue::from_str("#canvas 不是 HtmlCanvasElement"))?;
    let w = canvas.width().max(1);
    let h = canvas.height().max(1);

    // canvas 上下文一旦创建就不能换后端；WebGPU 不可用时直接在没碰过的 canvas 上走 GL。
    let (backends, label) = match forced.as_deref() {
        Some("webgpu") => (wgpu::Backends::BROWSER_WEBGPU, "webgpu"),
        Some("webgl") | Some("webgl2") => (wgpu::Backends::GL, "webgl2"),
        _ => {
            if has_navigator_gpu() {
                (wgpu::Backends::BROWSER_WEBGPU, "auto→webgpu")
            } else {
                (wgpu::Backends::GL, "auto→webgl2")
            }
        }
    };
    web_sys::console::log_1(&JsValue::from_str(&format!("cads-web: init backend={label}")));

    let mut r = build_renderer(&canvas, backends, w, h)
        .await
        .map_err(|e| JsValue::from_str(&format!("init({label}) 失败: {e}")))?;
    // 文字叠加层：失败不致命（没有文字层也能看段层），只打日志。
    match create_overlay(&canvas) {
        Ok(o) => r.overlay = Some(o),
        Err(e) => web_sys::console::warn_1(&JsValue::from_str(&format!(
            "cads-web: 文字叠加层创建失败: {}",
            e.as_string().unwrap_or_default()
        ))),
    }
    STATE.with(|s| *s.borrow_mut() = Some(r));
    Ok(())
}

/// 创建 surface/管线/绑定组；WebGPU 优先，无 navigator.gpu 时回退 WebGL2。
#[wasm_bindgen]
pub async fn init(canvas_id: String) -> Result<(), JsValue> {
    init_impl(canvas_id, None).await
}

/// 强制后端：`webgpu` / `webgl2`（排障与回退验证用）。
#[wasm_bindgen]
pub async fn init_backend(canvas_id: String, backend: String) -> Result<(), JsValue> {
    init_impl(canvas_id, Some(backend)).await
}

// ---------------------------------------------------------------------------
// 段数据来源：`.cads` 解析结果（零拷贝切片）或 DWG 直解的分块
// ---------------------------------------------------------------------------

/// 段数据来源抽象：把「逐块写 GPU 缓冲」统一下来，`.cads` 与 DWG 直解两条路径
/// 共用同一段上传代码，段缓冲布局/剔除区间不会出现偏差。
trait SegSource {
    fn chunk_count(&self) -> usize;
    /// 第 i 块的世界坐标 aabb（供视口剔除）。
    fn chunk_aabb(&self, i: usize) -> (f32, f32, f32, f32);
    /// 把第 i 块的 24B 段记录写进缓冲的 `[off, off + 24 * count)`，返回段数。
    fn write_chunk(&self, r: &Renderer, i: usize, buf: &wgpu::Buffer, off: u64) -> usize;
    /// 第 i 块的段数（只有「整包一次写入」路径用到；逐块路径返回 0 即可）。
    fn chunk_segs(&self, _i: usize) -> u32 {
        0
    }
    /// 该块是否要上传（视口剔除）；默认全部上传。
    fn is_visible(&self, _i: usize) -> bool {
        true
    }
    /// 全部段按块连续排列的字节（worker 分块包）；`None` ⇒ 走逐块 `write_chunk`。
    fn bulk_bytes(&self) -> Option<&[u8]> {
        None
    }
}

impl SegSource for &cads::Cads {
    fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    fn chunk_aabb(&self, i: usize) -> (f32, f32, f32, f32) {
        let c = self.chunks[i];
        (c.min_x, c.min_y, c.max_x, c.max_y)
    }

    fn write_chunk(&self, r: &Renderer, i: usize, buf: &wgpu::Buffer, off: u64) -> usize {
        let slice = self.segs(i);
        if slice.is_empty() {
            return 0;
        }
        r.queue.write_buffer(buf, off, slice);
        slice.len() / cads::SEG_SIZE
    }
}

impl SegSource for &[cads::ChunkData] {
    fn chunk_count(&self) -> usize {
        self.len()
    }

    fn chunk_aabb(&self, i: usize) -> (f32, f32, f32, f32) {
        let b = self[i].bounds;
        (b.min_x, b.min_y, b.max_x, b.max_y)
    }

    fn write_chunk(&self, r: &Renderer, i: usize, buf: &wgpu::Buffer, off: u64) -> usize {
        let c = &self[i];
        if c.segments.is_empty() {
            return 0;
        }
        // Segment 是 repr(C) + Pod，与 .cads 的 24B 记录逐字节一致 ⇒ 直接 cast 上传，
        // 不再经过字节拼装（也不会多一份 24B/段的中间缓冲）。
        r.queue.write_buffer(buf, off, bytemuck::cast_slice(c.segments.as_slice()));
        c.segments.len()
    }
}

/// 一次载入的 GPU 上传输入。
struct UploadInputs {
    total_segs: u64,
    chunk_count: u32,
    texts: Vec<TextRec>,
    dupes: u32,
    hatch: Vec<HatchVert>,
    solid: Vec<SolidVert>,
    fill_records: u32,
    fill_tris: u32,
    hdr: cads::Header,
    file_bytes: usize,
    /// DWG 直解时要保留的分块（用于显式保存）；`.cads` 路径为 None。
    saved: Option<SavedScene>,
}

/// 把段/文字/填充上传 GPU 并更新统计；两条载入路径共用。
fn upload_scene<S: SegSource>(r: &mut Renderer, src: S, input: UploadInputs) -> Result<(), JsValue> {
    let t0 = now_ms();
    let UploadInputs {
        total_segs,
        chunk_count,
        texts,
        dupes,
        hatch,
        solid,
        fill_records,
        fill_tris,
        hdr,
        file_bytes,
        saved,
    } = input;
    let seg_bytes = total_segs * cads::SEG_SIZE as u64;
    let is_webgpu = r.backend == "webgpu";
    let limit = if is_webgpu {
        r.max_storage_binding.min(r.max_buf)
    } else {
        r.max_buf
    };
    if seg_bytes > limit {
        return Err(js_err(format!(
            "段缓冲 {:.1}MB 超过后端上限 {:.1}MB（{} 段 × 24B；需要分段/剔除）",
            seg_bytes as f64 / 1e6,
            limit as f64 / 1e6,
            total_segs
        )));
    }

    let mut seg_blocks: Vec<SegBlock> = Vec::new();
    let seg = if total_segs == 0 {
        None
    } else {
        let usage = if is_webgpu {
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST
        } else {
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST
        };
        let buf = r.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("segs"),
            size: seg_bytes,
            usage,
            mapped_at_creation: false,
        });
        seg_blocks.reserve(src.chunk_count());
        if let Some(bytes) = src.bulk_bytes() {
            // worker 分块包：段已按块连续打包，一次 write_buffer 写完整条缓冲
            // （省掉逐块 400~2200 次小拷贝的驱动开销），区间由每块段数推出。
            if bytes.len() as u64 != seg_bytes {
                return Err(js_err(format!(
                    "分块包段字节数不一致：{}，期望 {seg_bytes}",
                    bytes.len()
                )));
            }
            r.queue.write_buffer(&buf, 0, bytes);
            let mut off: u64 = 0;
            for i in 0..src.chunk_count() {
                let count = src.chunk_segs(i) as u64;
                if count == 0 {
                    continue;
                }
                let (min_x, min_y, max_x, max_y) = src.chunk_aabb(i);
                seg_blocks.push(SegBlock {
                    min_x,
                    min_y,
                    max_x,
                    max_y,
                    start: (off / cads::SEG_SIZE as u64) as u32,
                    count: count as u32,
                    chunk: i as u32,
                });
                off += count * cads::SEG_SIZE as u64;
            }
            if off != seg_bytes {
                return Err(js_err(format!(
                    "段字节数不一致：写入 {off}，期望 {seg_bytes}"
                )));
            }
        } else {
            // 按块直接写，避免再拼一份 80MB+ 的中间 Vec；顺带记下每块的 instance 区间
            // 与世界 aabb，供视口剔除合并 draw run。
            let mut off: u64 = 0;
            for i in 0..src.chunk_count() {
                if !src.is_visible(i) {
                    continue;
                }
                let count = src.write_chunk(r, i, &buf, off);
                if count == 0 {
                    continue;
                }
                let (min_x, min_y, max_x, max_y) = src.chunk_aabb(i);
                seg_blocks.push(SegBlock {
                    min_x,
                    min_y,
                    max_x,
                    max_y,
                    start: (off / cads::SEG_SIZE as u64) as u32,
                    count: count as u32,
                    chunk: i as u32,
                });
                off += count as u64 * cads::SEG_SIZE as u64;
            }
            if off != seg_bytes {
                return Err(js_err(format!(
                    "段字节数不一致：写入 {off}，期望 {seg_bytes}"
                )));
            }
        }
        if is_webgpu {
            let bind = r.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("segs"),
                layout: &r.pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: r.cam_buf.as_entire_binding(),
                    },
                ],
            });
            Some(SegData::Storage {
                buf,
                bind,
                bytes: seg_bytes,
            })
        } else {
            Some(SegData::Vertex { buf, bytes: seg_bytes })
        }
    };

    // 上传完段以后，来源里的 24B 段就已经不需要了（.cads 的 data / 直读的 chunks
    // 由调用方决定是否保留；这里只负责把 `seg_blocks` 交给 renderer）。
    let fill = if hatch.is_empty() && solid.is_empty() {
        None
    } else {
        let hatch_data = bytemuck::cast_slice(&hatch);
        let solid_data = bytemuck::cast_slice(&solid);
        Some(FillData {
            hatch: (!hatch_data.is_empty()).then(|| {
                let buf = create_vert_buf(&r.device, "fill-hatch", hatch_data);
                (buf, hatch.len() as u32)
            }),
            solid: (!solid_data.is_empty()).then(|| {
                let buf = create_vert_buf(&r.device, "fill-solid", solid_data);
                (buf, solid.len() as u32)
            }),
        })
    };

    r.seg = seg;
    r.n_segs = total_segs as u32;
    r.seg_blocks = seg_blocks;
    r.texts = texts;
    r.fill = fill;
    r.fill_records = fill_records;
    r.fill_tris = fill_tris;
    r.hatch_verts = hatch.len() as u32;
    r.solid_verts = solid.len() as u32;
    r.last_texts_drawn = 0;
    r.last_visible_segs = 0;
    r.last_runs = 0;
    r.hdr = hdr;
    r.dwg = None;
    // 新场景：上一张图的选择 / pick 来源全部作废（pick_src 由调用方按输入路径回填）。
    r.sel.clear();
    r.sel_undo.clear();
    r.hl.n = 0;
    r.pick_src = None;
    r.pick_ms = 0.0;
    r.pick_calls = 0;
    r.hl_builds = 0;
    r.pick_scanned = 0;
    r.pick_blocks = 0;
    // 新场景里的测量点也作废（旧图的世界坐标换到新图上没有意义）。
    r.measures.clear();
    r.measure_pending = None;
    r.measure_mode = false;
    r.measure_ms = 0.0;
    r.measure_builds = 0;
    r.measure.n = 0;
    r.file_bytes = file_bytes;
    r.chunks = chunk_count;
    r.saved = saved;
    r.load_ms = now_ms() - t0;
    r.heap_peak = r.heap_peak.max(heap_bytes());
    r.alloc_peak = r.alloc_peak.max(alloc_peak());
    web_sys::console::log_1(&JsValue::from_str(&format!(
        "cads-web: texts={} (dupes={}) fills={} tris={} hatch_verts={} solid_verts={}",
        r.texts.len(),
        dupes,
        fill_records,
        fill_tris,
        r.hatch_verts,
        r.solid_verts
    )));
    Ok(())
}

/// 解析 .cads 并上传三层数据：段（24B 记录按块连续）、文字（CPU 侧 Canvas2D 用）、
/// 填充（solid 三角 + 图案三角，线条由片元解析）。
#[wasm_bindgen]
pub fn load(bytes: Vec<u8>) -> Result<(), JsValue> {
    let t0 = now_ms();
    mem_reset_peak();
    let file_bytes = bytes.len();
    let cads = cads::Cads::parse(bytes).map_err(|e| js_err(format!("parse: {e}")))?;
    let hdr = cads.header;
    let total_segs = cads.total_segs();
    let chunk_count = cads.chunks.len() as u32;

    // ---- 文字层 / 填充层：纯 CPU 解析，先做掉，避免占着 renderer 的借用 ----
    let (texts, dupes) = parse_texts(&cads);
    let (hatch, solid, fill_records, fill_tris) = build_fill_geometry(&cads);

    with_renderer(|r| {
        upload_scene(
            r,
            &cads,
            UploadInputs {
                total_segs,
                chunk_count,
                texts,
                dupes,
                hatch,
                solid,
                fill_records,
                fill_tris,
                hdr,
                file_bytes,
                saved: None,
            },
        )?;
        r.load_ms = now_ms() - t0;
        Ok(())
    })?;
    // pick 要读段字节：保留解析结果。`Cads` 内部就是原始 `.cads` 字节，
    // `Cads::segs(i)` 是零拷贝视图 ⇒ 这里只是把「字节所有权」从 load 挪进 renderer，
    // 不复制段表（代价 = 文件大小常驻，见 README 的内存口径）。
    with_renderer(move |r| {
        r.pick_src = Some(PickSrc::Cads(cads));
        Ok(())
    })?;
    Ok(())
}

/// 直接加载 DWG 原始字节：`dwg-rs` 解码 + 展开 → 分块 → 直接上传 GPU。
///
/// 与旧实现（expand → 写内存 .cads → `load`）相比，这里**不再有中间 .cads 字节**，
/// 也**不再构造常驻 `Cads`**：展开产物按块直接 `write_buffer` 进 GPU，随后立即释放。
/// 渲染结果（段/文字/填充/剔除区间）与 .cads 路径逐字节一致；差别只在内存。
/// 分块会保留下来（`SavedScene`），供 [`export_cads`] 在用户显式保存时序列化。
///
/// 展开参数与 native `dwg-rs --tocads`（未传 `--tolerance`）完全一致。
#[wasm_bindgen]
pub fn load_dwg(bytes: Vec<u8>) -> Result<(), JsValue> {
    let t_all = now_ms();
    let dwg_bytes = bytes.len() as u64;
    mem_reset_peak();

    let t = now_ms();
    let scene = dwg_rs::scene::Scene::decode(&bytes)
        .map_err(|e| js_err(format!("DWG 解码失败: {e}")))?;
    let decode_ms = now_ms() - t;
    let (m_decode_live, m_decode_peak) = mem_mark();

    // 与 native CLI 的默认口径一致；需要别的弦高时改这里并与 --tolerance 对齐。
    let options = dwg_rs::scene::ExpandOptions::default();

    let t = now_ms();
    let mut expanded = scene.expand(options);
    // 展开的 Vec 是倍增扩容的：容量可能接近 2× 长度。分块阶段还要再驻留一份同样
    // 大小的 24B 段数据，先把容量收到长度（一次拷贝）能显著压低分块阶段的峰值。
    // 展开的 Vec 是倍增扩容的：容量可能接近 2× 长度。分块阶段还要再驻留一份同样
    // 大小的 24B 段数据，先把容量收到长度（一次拷贝）能显著压低分块阶段的峰值
    // （实测 ES 337→260MB、D 252→234MB；线性内存高水位不变或略降）。
    expanded.segments.shrink_to_fit();
    let expand_ms = now_ms() - t;
    let (m_expand_live, m_expand_peak) = mem_mark();

    let t = now_ms();
    let texts = dwg_rs::entities::text::expand_texts(&scene, options);
    let texts_ms = now_ms() - t;

    let t = now_ms();
    let fills = dwg_rs::fills::expand_fills(&scene, options);
    let fills_ms = now_ms() - t;

    let Some(bounds) = dwg_rs::tess::bounds_of(&expanded.segments) else {
        return Err(js_err(format!(
            "DWG 展开后没有可渲染的几何（展开实体数 {}）",
            expanded.stats.expanded_entities
        )));
    };

    let t = now_ms();
    let chunks = cads::build_chunks_ext(
        &expanded.segments,
        &texts.records,
        &fills.records,
        bounds,
        cads::GRID_CELLS,
    );
    let chunks_ms = now_ms() - t;
    let (m_chunks_live, m_chunks_peak) = mem_mark();

    // 段/文字/填充已经进块：展开产物、文本记录、填充记录和 DWG 原始字节全部在
    // 上传之前释放，上传阶段常驻只剩分块本身（不再有第二份 24B 段）。
    drop(expanded);
    drop(texts);
    drop(fills);
    drop(scene);
    drop(bytes);

    let total_segs: u64 = chunks.iter().map(|c| c.segments.len() as u64).sum();
    let total_texts: u64 = chunks.iter().map(|c| c.texts.len() as u64).sum();
    let chunk_count = chunks.len() as u32;
    let (texts_layer, dupes) = texts_from_records(chunks.iter().flat_map(|c| c.texts.iter()));
    let (hatch, solid, fill_records, fill_tris) =
        build_fill_geometry_from(chunks.iter().flat_map(|c| c.fills.iter().cloned()));

    let saved = SavedScene { bounds, chunks };
    // 头部与 .cads 路径逐位一致（含 core 分位窗口）：相机取景必须和 .cads 相同。
    let hdr = cads::header_for(&saved.chunks, saved.bounds);
    let res = with_renderer(|r| {
        upload_scene(
            r,
            &saved.chunks[..],
            UploadInputs {
                total_segs,
                chunk_count,
                texts: texts_layer,
                dupes,
                hatch,
                solid,
                fill_records,
                fill_tris,
                hdr,
                file_bytes: dwg_bytes as usize,
                saved: None,
            },
        )
    });
    res?;
    let (m_upload_live, m_upload_peak) = mem_mark();
    let m_peak = alloc_peak();

    with_renderer(move |r| {
        let load_ms = now_ms() - t_all;
        let timing = DwgTiming {
            dwg_bytes,
            cads_bytes: 0,
            decode_ms,
            expand_ms,
            texts_ms,
            fills_ms,
            chunks_ms,
            write_ms: 0.0,
            total_ms: load_ms,
            segments: total_segs,
            texts: total_texts,
            fills: fill_records as u64,
            m_decode_live,
            m_decode_peak,
            m_expand_live,
            m_expand_peak,
            m_chunks_live,
            m_chunks_peak,
            m_upload_live,
            m_upload_peak,
            m_end_live: m_upload_live,
            m_peak,
        };
        r.load_ms = load_ms;
        r.dwg = Some(timing);
        r.saved = Some(saved);
        r.alloc_peak = r.alloc_peak.max(m_peak);
        let live_gpu = r.n_segs as f64 * cads::SEG_SIZE as f64;
        web_sys::console::log_1(&JsValue::from_str(&format!(
            "cads-web: dwg {}B → segs={} texts={} fills={}  decode={:.1}ms expand={:.1}ms \
             texts={:.1}ms fills={:.1}ms chunks={:.1}ms total={:.1}ms | live={:.1}MB peak={:.1}MB \
             gpu={:.1}MB 各阶段峰值 decode={:.1} expand={:.1} chunks={:.1} upload={:.1}MB",
            dwg_bytes,
            total_segs,
            total_texts,
            fill_records,
            decode_ms,
            expand_ms,
            texts_ms,
            fills_ms,
            chunks_ms,
            load_ms,
            m_upload_live / 1e6,
            m_peak / 1e6,
            live_gpu / 1e6,
            m_decode_peak / 1e6,
            m_expand_peak / 1e6,
            m_chunks_peak / 1e6,
            m_upload_peak / 1e6,
        )));
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Worker 分块包（CADP）与分阶段解析导出
// ---------------------------------------------------------------------------
//
// 大图（D/ES）在主线程里 decode+expand+分块要 0.9~1.4s，期间整页卡死。这里把
// 「解码 → 展开 → 文字/填充 → 分块 → 打包」拆成几个导出函数，让 module worker
// 分阶段调用（顺带能报进度），最后用一份自定义分块包交给主线程：主线程只做
// 「一次 write_buffer 上传 + 文字/填充解码」，不再碰 DWG 解码与网格分块。
//
// 为什么不用现成的 .cads 字节：`write_cads_bytes` 是为落盘设计的，先逐字段 extend
// 拼 data、再整体拷一次 out（大图两次 80~120MB 拷贝、300ms 级）。这里按块连续
// memcpy 段记录，主线程一条 write_buffer 就能传完。

const PACK_MAGIC: [u8; 4] = *b"CADP";
/// 分块包格式版本：v2 起填充区按 .cads v3 的多环记录布局（20B 头 + 环偏移 + 环点块），
/// v1 是单环 24B 记录；worker 与主线程同源构建，版本不一致直接拒绝而不是错位解析。
const PACK_VERSION: u16 = 2;
/// 头部 92B：magic(4) version(2) flags(2) chunk_count(4) text_count(4) fill_count(4)
/// pad(4) bounds(4×f32) core(4×f32) cell(f32) seg_bytes/texts_off/fills_off/total_len(4×u64)
const PACK_HEADER_SIZE: usize = 92;
/// 分块表项 24B：aabb(4×f32) + 段区起点(4B) + 段数(4B)
const PACK_CHUNK_SIZE: usize = 24;

#[inline]
fn pack_wr_u16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn pack_wr_u32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn pack_wr_f32(b: &mut [u8], o: usize, v: f32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn pack_wr_u64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn pack_rd_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

#[inline]
fn pack_rd_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

#[inline]
fn pack_rd_f32(b: &[u8], o: usize) -> f32 {
    f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

#[inline]
fn pack_rd_u64(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}

/// 只放数字的小对象：worker 元数据/callback 参数用，不做 JSON 序列化。
fn js_num_map(pairs: &[(&str, f64)]) -> Result<JsValue, JsValue> {
    let o = js_sys::Object::new();
    for (k, v) in pairs {
        js_sys::Reflect::set(&o, &JsValue::from_str(k), &JsValue::from_f64(*v))?;
    }
    Ok(o.into())
}

fn meta_f64(meta: &JsValue, key: &str) -> f64 {
    js_sys::Reflect::get(meta, &JsValue::from_str(key))
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
}

/// 把分块打成一个可转移的 CADP 包：header | 分块表 | 段 | 文字 | 填充。
///
/// 渲染口径与 `load_dwg` 完全一致：块的顺序/aabb 来自 `build_chunks_ext`，头部（含
/// core 分位窗口）来自 `header_for`，段记录是 24B 原样拷贝 ⇒ 主线程上传后的 GPU
/// 数据、剔除区间、初始取景都与主线程直读路径逐字节相同。
fn build_pack(
    chunks: &[cads::ChunkData],
    bounds: cads::Bounds,
    hdr: &cads::Header,
) -> Result<Vec<u8>, JsValue> {
    let chunk_count = chunks.len();
    let total_segs: usize = chunks.iter().map(|c| c.segments.len()).sum();
    let text_count: usize = chunks.iter().map(|c| c.texts.len()).sum();
    let fill_count: usize = chunks.iter().map(|c| c.fills.len()).sum();
    let seg_bytes = total_segs
        .checked_mul(cads::SEG_SIZE)
        .ok_or_else(|| js_err("段字节数溢出"))?;
    let seg_off = PACK_HEADER_SIZE + chunk_count * PACK_CHUNK_SIZE;
    let texts_off = seg_off + seg_bytes;
    let mut text_bytes = 4usize + text_count * cads::TEXT_SIZE;
    for t in chunks.iter().flat_map(|c| c.texts.iter()) {
        if t.text.len() > 0x00FF_FFFF {
            return Err(js_err("文字长度超过 24 位上限（worker 分块包）"));
        }
        text_bytes += t.text.len();
    }
    let fills_off = texts_off + text_bytes;
    // v3 填充记录是变长的：20B 固定头 + ringCount×u32 环偏移 + 各环点块
    // （u32 点数 + 点数×8B），所以整段长度要按每条记录的环数/点数累加。
    let mut fill_bytes = 4usize;
    for f in chunks.iter().flat_map(|c| c.fills.iter()) {
        fill_bytes += cads::FILL_HEADER_BASE + 4 * f.ring_count(); // 固定头 + 环偏移
        fill_bytes += 4 * f.ring_count() + f.total_points() * 8; // 环点块
    }
    let total_len = fills_off + fill_bytes;
    // 一次分配整包（D 83MB / ES 120MB），不再有「逐字段 extend + 再整体拷一次」。
    let mut out = vec![0u8; total_len];
    out[0..4].copy_from_slice(&PACK_MAGIC);
    pack_wr_u16(&mut out, 4, PACK_VERSION);
    pack_wr_u16(&mut out, 6, 0);
    pack_wr_u32(&mut out, 8, chunk_count as u32);
    pack_wr_u32(&mut out, 12, text_count as u32);
    pack_wr_u32(&mut out, 16, fill_count as u32);
    pack_wr_u32(&mut out, 20, 0);
    pack_wr_f32(&mut out, 24, bounds.min_x);
    pack_wr_f32(&mut out, 28, bounds.min_y);
    pack_wr_f32(&mut out, 32, bounds.max_x);
    pack_wr_f32(&mut out, 36, bounds.max_y);
    pack_wr_f32(&mut out, 40, hdr.core_min_x);
    pack_wr_f32(&mut out, 44, hdr.core_min_y);
    pack_wr_f32(&mut out, 48, hdr.core_max_x);
    pack_wr_f32(&mut out, 52, hdr.core_max_y);
    pack_wr_f32(&mut out, 56, hdr.cell);
    pack_wr_u64(&mut out, 60, seg_bytes as u64);
    pack_wr_u64(&mut out, 68, texts_off as u64);
    pack_wr_u64(&mut out, 76, fills_off as u64);
    pack_wr_u64(&mut out, 84, total_len as u64);

    // 分块表 + 段：`Segment` 是 repr(C)+Pod 的 24B 记录，直接 cast 后按块 memcpy。
    let mut seg_cursor = seg_off;
    for (i, c) in chunks.iter().enumerate() {
        let e = PACK_HEADER_SIZE + i * PACK_CHUNK_SIZE;
        let b = c.bounds;
        pack_wr_f32(&mut out, e, b.min_x);
        pack_wr_f32(&mut out, e + 4, b.min_y);
        pack_wr_f32(&mut out, e + 8, b.max_x);
        pack_wr_f32(&mut out, e + 12, b.max_y);
        pack_wr_u32(&mut out, e + 16, seg_cursor as u32);
        pack_wr_u32(&mut out, e + 20, c.segments.len() as u32);
        if !c.segments.is_empty() {
            let bytes = bytemuck::cast_slice(c.segments.as_slice());
            out[seg_cursor..seg_cursor + bytes.len()].copy_from_slice(bytes);
            seg_cursor += bytes.len();
        }
    }
    if seg_cursor != texts_off {
        return Err(js_err("分块包段区长度不一致"));
    }

    // 文字：32B 记录 + UTF-8 池（str_off 相对池起点；主线程按与直读路径同一口径去重）。
    let mut o = texts_off;
    pack_wr_u32(&mut out, o, text_count as u32);
    o += 4;
    let pool_start = o + text_count * cads::TEXT_SIZE;
    let mut str_cursor = pool_start;
    for t in chunks.iter().flat_map(|c| c.texts.iter()) {
        pack_wr_f32(&mut out, o, t.x);
        pack_wr_f32(&mut out, o + 4, t.y);
        pack_wr_f32(&mut out, o + 8, t.h);
        pack_wr_f32(&mut out, o + 12, t.w);
        pack_wr_f32(&mut out, o + 16, t.rot);
        pack_wr_u32(&mut out, o + 20, t.color);
        out[o + 24] = t.anchor;
        let len = t.text.len();
        out[o + 25] = (len & 0xFF) as u8;
        out[o + 26] = ((len >> 8) & 0xFF) as u8;
        out[o + 27] = ((len >> 16) & 0xFF) as u8;
        pack_wr_u32(&mut out, o + 28, (str_cursor - pool_start) as u32);
        out[str_cursor..str_cursor + len].copy_from_slice(t.text.as_bytes());
        str_cursor += len;
        o += cads::TEXT_SIZE;
    }
    if str_cursor != fills_off {
        return Err(js_err("分块包文字池长度不一致"));
    }

    // 填充：v3 多环记录（20B 固定头 + ringCount×u32 环偏移 + 各环点块）。
    // 环偏移相对点区起点，点区紧跟在所有变长记录头之后——与 .cads 的块内口径一致。
    let mut o = fills_off;
    pack_wr_u32(&mut out, o, fill_count as u32);
    o += 4;
    let headers_len: usize = chunks
        .iter()
        .flat_map(|c| c.fills.iter())
        .map(|f| cads::FILL_HEADER_BASE + 4 * f.ring_count())
        .sum();
    let pts_start = o + headers_len;
    let mut p_cursor = pts_start;
    for f in chunks.iter().flat_map(|c| c.fills.iter()) {
        pack_wr_u32(&mut out, o, f.color);
        out[o + 4] = f.alpha;
        out[o + 5] = f.mask;
        out[o + 6] = 0;
        out[o + 7] = 0;
        pack_wr_f32(&mut out, o + 8, f.angle);
        pack_wr_f32(&mut out, o + 12, f.spacing);
        pack_wr_u16(&mut out, o + 16, f.ring_count() as u16);
        pack_wr_u16(&mut out, o + 18, 0);
        for r in 0..f.ring_count() {
            pack_wr_u32(
                &mut out,
                o + cads::FILL_HEADER_BASE + 4 * r,
                (p_cursor - pts_start) as u32,
            );
            p_cursor += 4 + f.rings[r].len() * 8;
        }
        o += cads::FILL_HEADER_BASE + 4 * f.ring_count();
    }
    if o != pts_start || p_cursor != total_len {
        return Err(js_err("分块包填充区长度不一致"));
    }
    let mut p = pts_start;
    for f in chunks.iter().flat_map(|c| c.fills.iter()) {
        for ring in &f.rings {
            pack_wr_u32(&mut out, p, ring.len() as u32);
            p += 4;
            for pt in ring {
                pack_wr_f32(&mut out, p, pt[0]);
                pack_wr_f32(&mut out, p + 4, pt[1]);
                p += 8;
            }
        }
    }
    if p != total_len {
        return Err(js_err("分块包填充区长度不一致"));
    }
    Ok(out)
}

/// 分块包在字节上的只读视图（主线程 `load_pack` 用，零拷贝解析分块表）。
struct PackSource<'a> {
    pack: &'a [u8],
    chunk_count: usize,
    seg_off: usize,
    /// 整包段区字节数（`bulk_bytes` 的切片上界）
    seg_bytes: usize,
    /// 上传哪些块；`None` = 全传（走整包一次写入）
    visible: Option<Vec<bool>>,
}

impl PackSource<'_> {
    /// (min_x, min_y, max_x, max_y, 段区起点, 段数)
    fn entry(&self, i: usize) -> (f32, f32, f32, f32, u32, u32) {
        let e = PACK_HEADER_SIZE + i * PACK_CHUNK_SIZE;
        let p = self.pack;
        (
            pack_rd_f32(p, e),
            pack_rd_f32(p, e + 4),
            pack_rd_f32(p, e + 8),
            pack_rd_f32(p, e + 12),
            pack_rd_u32(p, e + 16),
            pack_rd_u32(p, e + 20),
        )
    }
}

impl SegSource for &PackSource<'_> {
    fn chunk_count(&self) -> usize {
        self.chunk_count
    }

    fn chunk_aabb(&self, i: usize) -> (f32, f32, f32, f32) {
        let (a, b, c, d, _, _) = self.entry(i);
        (a, b, c, d)
    }

    fn write_chunk(&self, r: &Renderer, i: usize, buf: &wgpu::Buffer, off: u64) -> usize {
        // 有剔除时走逐块写：只把「要上传的块」拷贝进缓冲，省掉其余块的传输。
        let (_, _, _, _, seg_start, count) = self.entry(i);
        if count == 0 {
            return 0;
        }
        let start = self.seg_off + seg_start as usize;
        let end = start + count as usize * cads::SEG_SIZE;
        if end > self.pack.len() {
            return 0;
        }
        r.queue.write_buffer(buf, off, &self.pack[start..end]);
        count as usize
    }

    fn chunk_segs(&self, i: usize) -> u32 {
        self.entry(i).5
    }

    fn is_visible(&self, i: usize) -> bool {
        self.visible.as_ref().map_or(true, |v| v[i])
    }

    fn bulk_bytes(&self) -> Option<&[u8]> {
        // 有剔除时整包字节里夹着「不该上传的块」，不能一次写完，退回逐块路径。
        if self.visible.is_some() {
            return None;
        }
        Some(&self.pack[self.seg_off..self.seg_off + self.seg_bytes])
    }
}

/// 解析分块包里的文字区（与 `texts_from_records` 同口径：位模式 + 锚点 + 内容去重）。
fn decode_pack_texts(
    pack: &[u8],
    off: usize,
    count: usize,
) -> Result<(Vec<TextRec>, u32), JsValue> {
    if count == 0 {
        return Ok((Vec::new(), 0));
    }
    let pool_start = off + 4 + count * cads::TEXT_SIZE;
    if pool_start > pack.len() {
        return Err(js_err("分块包文字区越界"));
    }
    let mut out: Vec<TextRec> = Vec::with_capacity(count);
    let mut seen: std::collections::HashSet<TextKey> = std::collections::HashSet::new();
    let mut dupes = 0u32;
    for j in 0..count {
        let o = off + 4 + j * cads::TEXT_SIZE;
        let len = pack[o + 25] as usize | (pack[o + 26] as usize) << 8 | (pack[o + 27] as usize) << 16;
        let str_off = pool_start + pack_rd_u32(pack, o + 28) as usize;
        if str_off + len > pack.len() {
            return Err(js_err("分块包文字串越界"));
        }
        let s = String::from_utf8_lossy(&pack[str_off..str_off + len]).into_owned();
        push_text(
            &mut out,
            &mut seen,
            &mut dupes,
            pack_rd_f32(pack, o),
            pack_rd_f32(pack, o + 4),
            pack_rd_f32(pack, o + 8),
            pack_rd_f32(pack, o + 12),
            pack_rd_f32(pack, o + 16),
            pack_rd_u32(pack, o + 20),
            pack[o + 24],
            s,
        );
    }
    Ok((out, dupes))
}

/// 解析分块包里的填充区。
fn decode_pack_fills(
    pack: &[u8],
    off: usize,
    count: usize,
) -> Result<Vec<cads::FillRecord>, JsValue> {
    // v3：先扫一遍所有变长记录头（20B + 4B×环数）求点区起点，再按环偏移取各环点块。
    let head_start = off + 4;
    let mut pts_start = head_start;
    for _ in 0..count {
        if pts_start + cads::FILL_HEADER_BASE > pack.len() {
            return Err(js_err("分块包填充头越界"));
        }
        let ring_count = pack_rd_u16(pack, pts_start + 16) as usize;
        pts_start += cads::FILL_HEADER_BASE + 4 * ring_count;
    }
    if pts_start > pack.len() {
        return Err(js_err("分块包填充区越界"));
    }
    let mut out: Vec<cads::FillRecord> = Vec::with_capacity(count);
    let mut o = head_start;
    for _ in 0..count {
        if o + cads::FILL_HEADER_BASE > pack.len() {
            return Err(js_err("分块包填充头越界"));
        }
        let ring_count = pack_rd_u16(pack, o + 16) as usize;
        let mut rings: Vec<Vec<[f32; 2]>> = Vec::with_capacity(ring_count);
        for r in 0..ring_count {
            let ring_off = pts_start + pack_rd_u32(pack, o + cads::FILL_HEADER_BASE + 4 * r) as usize;
            if ring_off + 4 > pack.len() {
                return Err(js_err("分块包填充环越界"));
            }
            let n_pts = pack_rd_u32(pack, ring_off) as usize;
            let pts_off = ring_off + 4;
            if pts_off + n_pts * 8 > pack.len() {
                return Err(js_err("分块包填充点越界"));
            }
            let mut points: Vec<[f32; 2]> = Vec::with_capacity(n_pts);
            for k in 0..n_pts {
                let p = pts_off + k * 8;
                points.push([pack_rd_f32(pack, p), pack_rd_f32(pack, p + 4)]);
            }
            rings.push(points);
        }
        out.push(cads::FillRecord {
            color: pack_rd_u32(pack, o),
            alpha: pack[o + 4],
            mask: pack[o + 5],
            angle: pack_rd_f32(pack, o + 8),
            spacing: pack_rd_f32(pack, o + 12),
            rings,
        });
        o += cads::FILL_HEADER_BASE + 4 * ring_count;
    }
    Ok(out)
}

// ---- worker 侧分阶段解析（只在 Worker 线程里跑；主线程用 `load_pack` 收结果） ----

/// worker 解析的中间状态：每一步把产物挂进来，下一步取用；全部完成即清空。
struct WorkerParse {
    dwg_bytes: u64,
    scene: Option<dwg_rs::scene::Scene>,
    expanded: Option<dwg_rs::scene::ExpandedScene>,
    texts: Option<dwg_rs::entities::text::ExpandedTexts>,
    fills: Option<dwg_rs::fills::ExpandedFills>,
    chunks: Option<Vec<cads::ChunkData>>,
    bounds: cads::Bounds,
    hdr: Option<cads::Header>,
    total_segs: u64,
    total_texts: u64,
    fill_records: u32,
    decode_ms: f64,
    expand_ms: f64,
    texts_ms: f64,
    fills_ms: f64,
    chunks_ms: f64,
    m_decode_live: f64,
    m_decode_peak: f64,
    m_expand_live: f64,
    m_expand_peak: f64,
    m_chunks_live: f64,
    m_chunks_peak: f64,
}

thread_local! {
    static PARSE: RefCell<Option<WorkerParse>> = const { RefCell::new(None) };
}

fn with_parse<F, T>(f: F) -> Result<T, JsValue>
where
    F: FnOnce(&mut WorkerParse) -> Result<T, JsValue>,
{
    PARSE.with(|s| {
        let mut g = s.borrow_mut();
        let st = g
            .as_mut()
            .ok_or_else(|| js_err("worker 解析状态缺失：先调用 parse_dwg_begin"))?;
        f(st)
    })
}

/// Worker 第 1 步：解码 DWG（不做展开/分块）。返回 {dwgBytes, decodeMs, decodeLive/Peak}。
#[wasm_bindgen]
pub fn parse_dwg_begin(bytes: Vec<u8>) -> Result<JsValue, JsValue> {
    mem_reset_peak();
    let dwg_bytes = bytes.len() as u64;
    let t = now_ms();
    let scene =
        dwg_rs::scene::Scene::decode(&bytes).map_err(|e| js_err(format!("DWG 解码失败: {e}")))?;
    let decode_ms = now_ms() - t;
    drop(bytes);
    let (m_decode_live, m_decode_peak) = mem_mark();
    PARSE.with(|s| {
        *s.borrow_mut() = Some(WorkerParse {
            dwg_bytes,
            scene: Some(scene),
            expanded: None,
            texts: None,
            fills: None,
            chunks: None,
            bounds: cads::Bounds {
                min_x: 0.0,
                min_y: 0.0,
                max_x: 0.0,
                max_y: 0.0,
            },
            hdr: None,
            total_segs: 0,
            total_texts: 0,
            fill_records: 0,
            decode_ms,
            expand_ms: 0.0,
            texts_ms: 0.0,
            fills_ms: 0.0,
            chunks_ms: 0.0,
            m_decode_live,
            m_decode_peak,
            m_expand_live: 0.0,
            m_expand_peak: 0.0,
            m_chunks_live: 0.0,
            m_chunks_peak: 0.0,
        });
    });
    js_num_map(&[
        ("dwgBytes", dwg_bytes as f64),
        ("decodeMs", decode_ms),
        ("decodeLive", m_decode_live),
        ("decodePeak", m_decode_peak),
    ])
}

/// Worker 第 2 步：展开成段。
///
/// 容差来源按优先级：`scale`（设备像素/世界单位，放大后重新展开时给）>
/// `viewport`（`[宽, 高]` 像素，首帧按「整图适配视口」算缩放，最准确）>
/// 缺省时退回「整图对角线 / 2000」的历史估计。
#[wasm_bindgen]
pub fn parse_dwg_expand(
    scale: Option<f64>,
    viewport_w: Option<f64>,
    viewport_h: Option<f64>,
) -> Result<JsValue, JsValue> {
    with_parse(|st| {
        let mut options = dwg_rs::scene::ExpandOptions::default();
        if let Some(s) = scale {
            if s.is_finite() && s > 0.0 {
                options.tess.scale = s;
            }
        }
        if let (Some(w), Some(h)) = (viewport_w, viewport_h) {
            if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
                options.viewport = Some([w, h]);
            }
        }
        let t = now_ms();
        let mut expanded = {
            let scene = st
                .scene
                .as_ref()
                .ok_or_else(|| js_err("DWG 解码状态缺失：先调用 parse_dwg_begin"))?;
            scene.expand(options)
        };
        // 与主线程直读路径一致：先把倍增扩容的容量收到长度，压分块阶段的峰值。
        expanded.segments.shrink_to_fit();
        let expand_ms = now_ms() - t;
        let entities = expanded.stats.expanded_entities;
        let segs = expanded.segments.len() as u64;
        st.expanded = Some(expanded);
        st.expand_ms = expand_ms;
        let (live, peak) = mem_mark();
        st.m_expand_live = live;
        st.m_expand_peak = peak;
        js_num_map(&[
            ("expandMs", expand_ms),
            ("expandLive", live),
            ("expandPeak", peak),
            ("entities", entities as f64),
            ("segments", segs as f64),
        ])
    })
}

/// Worker 第 3 步：展开文字层。
#[wasm_bindgen]
pub fn parse_dwg_texts() -> Result<JsValue, JsValue> {
    with_parse(|st| {
        let options = dwg_rs::scene::ExpandOptions::default();
        let t = now_ms();
        let texts = {
            let scene = st
                .scene
                .as_ref()
                .ok_or_else(|| js_err("DWG 解码状态缺失：先调用 parse_dwg_begin"))?;
            dwg_rs::entities::text::expand_texts(scene, options)
        };
        let texts_ms = now_ms() - t;
        let count = texts.records.len() as u64;
        st.texts = Some(texts);
        st.texts_ms = texts_ms;
        js_num_map(&[("textsMs", texts_ms), ("texts", count as f64)])
    })
}

/// Worker 第 4 步：展开填充层。
#[wasm_bindgen]
pub fn parse_dwg_fills() -> Result<JsValue, JsValue> {
    with_parse(|st| {
        let options = dwg_rs::scene::ExpandOptions::default();
        let t = now_ms();
        let fills = {
            let scene = st
                .scene
                .as_ref()
                .ok_or_else(|| js_err("DWG 解码状态缺失：先调用 parse_dwg_begin"))?;
            dwg_rs::fills::expand_fills(scene, options)
        };
        let fills_ms = now_ms() - t;
        let count = fills.records.len() as u64;
        st.fills = Some(fills);
        st.fills_ms = fills_ms;
        js_num_map(&[("fillsMs", fills_ms), ("fills", count as f64)])
    })
}

/// Worker 第 5 步：分块 + 头部（core 分位窗口在主线程之外算掉）。
#[wasm_bindgen]
pub fn parse_dwg_chunks() -> Result<JsValue, JsValue> {
    with_parse(|st| {
        let t = now_ms();
        let (bounds, chunks, hdr, total_segs, total_texts, fill_records) = {
            let expanded = st
                .expanded
                .as_ref()
                .ok_or_else(|| js_err("展开状态缺失：先调用 parse_dwg_expand"))?;
            let texts = st
                .texts
                .as_ref()
                .ok_or_else(|| js_err("文字层缺失：先调用 parse_dwg_texts"))?;
            let fills = st
                .fills
                .as_ref()
                .ok_or_else(|| js_err("填充层缺失：先调用 parse_dwg_fills"))?;
            let Some(bounds) = dwg_rs::tess::bounds_of(&expanded.segments) else {
                return Err(js_err(format!(
                    "DWG 展开后没有可渲染的几何（展开实体数 {}）",
                    expanded.stats.expanded_entities
                )));
            };
            let chunks = cads::build_chunks_ext(
                &expanded.segments,
                &texts.records,
                &fills.records,
                bounds,
                cads::GRID_CELLS,
            );
            let hdr = cads::header_for(&chunks, bounds);
            let total_segs: u64 = chunks.iter().map(|c| c.segments.len() as u64).sum();
            let total_texts: u64 = chunks.iter().map(|c| c.texts.len() as u64).sum();
            (
                bounds,
                chunks,
                hdr,
                total_segs,
                total_texts,
                fills.records.len() as u32,
            )
        };
        let chunks_ms = now_ms() - t;
        // 分块已各自持有副本：展开/文字/填充记录立刻释放。场景（解析后的实体）
        // 保留下来：用户放大到超过当前细分精度时，worker 用它按新的屏幕缩放
        // 重新展开（见 parse-worker.js 的 reexpand 分支），比重新解压 DWG 便宜。
        st.expanded = None;
        st.texts = None;
        st.fills = None;
        st.bounds = bounds;
        st.hdr = Some(hdr);
        let chunk_count = chunks.len();
        st.chunks = Some(chunks);
        st.total_segs = total_segs;
        st.total_texts = total_texts;
        st.fill_records = fill_records;
        st.chunks_ms = chunks_ms;
        let (live, peak) = mem_mark();
        st.m_chunks_live = live;
        st.m_chunks_peak = peak;
        js_num_map(&[
            ("chunksMs", chunks_ms),
            ("chunksLive", live),
            ("chunksPeak", peak),
            ("chunks", chunk_count as f64),
            ("segments", total_segs as f64),
            ("texts", total_texts as f64),
            ("fills", fill_records as f64),
        ])
    })
}

/// Worker 第 6 步：打包并返回 { pack: Uint8Array, meta: {...} }；状态随之清空。
#[wasm_bindgen]
pub fn parse_dwg_pack() -> Result<JsValue, JsValue> {
    PARSE.with(|s| {
        // 不用 `take()`：状态要留着，放大时 worker 会回来按新缩放重新展开。
        let mut slot = s.borrow_mut();
        let st = slot
            .as_mut()
            .ok_or_else(|| js_err("worker 解析状态缺失：先完成分块"))?;
        let chunks = st
            .chunks
            .as_ref()
            .ok_or_else(|| js_err("分块缺失：先调用 parse_dwg_chunks"))?;
        let hdr = st
            .hdr
            .as_ref()
            .ok_or_else(|| js_err("分块头缺失：先调用 parse_dwg_chunks"))?;
        let t = now_ms();
        let pack = build_pack(chunks, st.bounds, hdr)?;
        let pack_ms = now_ms() - t;
        let (m_pack_live, m_pack_peak) = mem_mark();
        let total_ms = st.decode_ms
            + st.expand_ms
            + st.texts_ms
            + st.fills_ms
            + st.chunks_ms
            + pack_ms;
        let meta = js_num_map(&[
            // 首帧视野（= load_pack 的剔除范围）：相机移出它时需要整包补齐。
            ("coreMinX", hdr.core_min_x as f64),
            ("coreMinY", hdr.core_min_y as f64),
            ("coreMaxX", hdr.core_max_x as f64),
            ("coreMaxY", hdr.core_max_y as f64),
            ("dwgBytes", st.dwg_bytes as f64),
            ("decodeMs", st.decode_ms),
            ("expandMs", st.expand_ms),
            ("textsMs", st.texts_ms),
            ("fillsMs", st.fills_ms),
            ("chunksMs", st.chunks_ms),
            ("packMs", pack_ms),
            ("totalMs", total_ms),
            ("segments", st.total_segs as f64),
            ("texts", st.total_texts as f64),
            ("fills", st.fill_records as f64),
            ("chunks", chunks.len() as f64),
            ("decodeLive", st.m_decode_live),
            ("decodePeak", st.m_decode_peak),
            ("expandLive", st.m_expand_live),
            ("expandPeak", st.m_expand_peak),
            ("chunksLive", st.m_chunks_live),
            ("chunksPeak", st.m_chunks_peak),
            ("packLive", m_pack_live),
            ("packPeak", m_pack_peak),
            ("memPeak", m_pack_peak),
        ])?;
        // 分块先释放，再拷到 JS 侧：打包峰值只多一份包，不会「分块 + 包 + 拷贝」三份。
        drop(slot);
        let arr = js_sys::Uint8Array::from(&pack[..]);
        drop(pack);
        let out = js_sys::Object::new();
        js_sys::Reflect::set(&out, &JsValue::from_str("pack"), &arr)?;
        js_sys::Reflect::set(&out, &JsValue::from_str("meta"), &meta)?;
        Ok(out.into())
    })
}

/// 主线程装载 worker 分块包：只做段上传 + 文字/填充解码，不再跑 DWG 解析。
///
/// `meta` 是 worker 侧分阶段耗时/内存（`parse_dwg_pack` 返回的 meta）；这里把它
/// 合进 `stats().dwg`，并补上主线程自己的上传耗时与内存水位。
#[wasm_bindgen]
pub fn load_pack(pack: Vec<u8>, meta: JsValue) -> Result<(), JsValue> {
    // 默认整包一次写入。按块剔除实测没有收益：D 图可见块占 65% 但段数占 88%，
    // ES 图可见段占 86%，而逐块 write_buffer 的驱动开销（412/2199 次）比
    // 整包少传的那点数据更贵——D 39ms vs 36ms、ES 24.7ms vs 15.4ms。
    // 留着 load_pack_full 接口，等段格式压缩后再启用。
    load_pack_impl(pack, meta, false)
}

/// 整包上传（不按视口剔除）：相机移出首帧视野时用它补齐几何。
#[wasm_bindgen]
pub fn load_pack_full(pack: Vec<u8>, meta: JsValue) -> Result<(), JsValue> {
    load_pack_impl(pack, meta, false)
}

fn load_pack_impl(pack: Vec<u8>, meta: JsValue, cull: bool) -> Result<(), JsValue> {
    let t0 = now_ms();
    mem_reset_peak();
    let pack_bytes = pack.len();
    if pack_bytes < PACK_HEADER_SIZE || pack[0..4] != PACK_MAGIC {
        return Err(js_err("worker 分块包头无效（期望 CADP）"));
    }
    let version = pack_rd_u16(&pack, 4);
    if version != PACK_VERSION {
        return Err(js_err(format!(
            "worker 分块包版本不支持：{version}（期望 {PACK_VERSION}）"
        )));
    }
    let chunk_count = pack_rd_u32(&pack, 8) as usize;
    let text_count = pack_rd_u32(&pack, 12) as usize;
    let fill_count = pack_rd_u32(&pack, 16) as usize;
    let bounds = cads::Bounds {
        min_x: pack_rd_f32(&pack, 24),
        min_y: pack_rd_f32(&pack, 28),
        max_x: pack_rd_f32(&pack, 32),
        max_y: pack_rd_f32(&pack, 36),
    };
    let hdr = cads::Header {
        version: 2,
        flags: 0,
        min_x: bounds.min_x,
        min_y: bounds.min_y,
        max_x: bounds.max_x,
        max_y: bounds.max_y,
        core_min_x: pack_rd_f32(&pack, 40),
        core_min_y: pack_rd_f32(&pack, 44),
        core_max_x: pack_rd_f32(&pack, 48),
        core_max_y: pack_rd_f32(&pack, 52),
        cell: pack_rd_f32(&pack, 56),
        chunk_count: chunk_count as u32,
        chunk_index_off: 0,
        data_off: 0,
    };
    let seg_off = PACK_HEADER_SIZE + chunk_count * PACK_CHUNK_SIZE;
    let seg_bytes = pack_rd_u64(&pack, 60) as usize;
    let texts_off = pack_rd_u64(&pack, 68) as usize;
    let fills_off = pack_rd_u64(&pack, 76) as usize;
    let total_len = pack_rd_u64(&pack, 84) as usize;
    if total_len != pack_bytes || seg_off + seg_bytes != texts_off || fills_off > total_len {
        return Err(js_err(format!(
            "worker 分块包长度自相矛盾（{pack_bytes}B，块 {chunk_count}，段 {seg_bytes}B）"
        )));
    }
    // 视口剔除：只上传与首帧视野（header core 窗口）相交的块。默认打开时
    // 视口只占全图约 5%，D 图因此少传 ~85% 的段。相机移出该范围后，
    // 主线程会改调 load_pack_full 整包补齐（见 mount.js 的 ensureCoverage）。
    let visible: Option<Vec<bool>> = if cull && hdr.core_max_x > hdr.core_min_x && hdr.core_max_y > hdr.core_min_y {
        let mut v = vec![false; chunk_count];
        let mut n = 0usize;
        for i in 0..chunk_count {
            let e = PACK_HEADER_SIZE + i * PACK_CHUNK_SIZE;
            let cnt = pack_rd_u32(&pack, e + 20);
            if cnt == 0 {
                continue;
            }
            let (a, b, c, d) = (
                pack_rd_f32(&pack, e),
                pack_rd_f32(&pack, e + 4),
                pack_rd_f32(&pack, e + 8),
                pack_rd_f32(&pack, e + 12),
            );
            if c >= hdr.core_min_x && a <= hdr.core_max_x && d >= hdr.core_min_y && b <= hdr.core_max_y {
                v[i] = true;
                n += 1;
            }
        }
        // 只有「值得剔」时启用：可见块过半反而多付逐块写的驱动开销。
        if n * 3 < chunk_count * 2 {
            Some(v)
        } else {
            None
        }
    } else {
        None
    };
    let mut total_segs: u64 = 0;
    for i in 0..chunk_count {
        if visible.as_ref().map_or(true, |v| v[i]) {
            total_segs += pack_rd_u32(&pack, PACK_HEADER_SIZE + i * PACK_CHUNK_SIZE + 20) as u64;
        }
    }
    if total_segs * cads::SEG_SIZE as u64 > seg_bytes as u64 {
        return Err(js_err("worker 分块包段数与段字节数不一致"));
    }
    let (texts, dupes) = decode_pack_texts(&pack, texts_off, text_count)?;
    let fills = decode_pack_fills(&pack, fills_off, fill_count)?;
    let (hatch, solid, fill_records, fill_tris) = build_fill_geometry_from(fills.into_iter());
    let src = PackSource {
        pack: &pack,
        chunk_count,
        seg_off,
        seg_bytes,
        visible,
    };
    let dwg_bytes = meta_f64(&meta, "dwgBytes") as usize;
    with_renderer(|r| {
        upload_scene(
            r,
            &src,
            UploadInputs {
                total_segs,
                chunk_count: chunk_count as u32,
                texts,
                dupes,
                hatch,
                solid,
                fill_records,
                fill_tris,
                hdr,
                file_bytes: if dwg_bytes > 0 { dwg_bytes } else { pack_bytes },
                saved: None,
            },
        )
    })?;
    drop(src);
    let (m_upload_live, m_upload_peak) = mem_mark();
    let main_peak = alloc_peak();
    with_renderer(move |r| {
        let load_ms = now_ms() - t0;
        let timing = DwgTiming {
            dwg_bytes: dwg_bytes as u64,
            cads_bytes: 0,
            decode_ms: meta_f64(&meta, "decodeMs"),
            expand_ms: meta_f64(&meta, "expandMs"),
            texts_ms: meta_f64(&meta, "textsMs"),
            fills_ms: meta_f64(&meta, "fillsMs"),
            chunks_ms: meta_f64(&meta, "chunksMs"),
            write_ms: meta_f64(&meta, "packMs"),
            total_ms: meta_f64(&meta, "totalMs") + load_ms,
            segments: total_segs,
            texts: text_count as u64,
            fills: fill_records as u64,
            m_decode_live: meta_f64(&meta, "decodeLive"),
            m_decode_peak: meta_f64(&meta, "decodePeak"),
            m_expand_live: meta_f64(&meta, "expandLive"),
            m_expand_peak: meta_f64(&meta, "expandPeak"),
            m_chunks_live: meta_f64(&meta, "chunksLive"),
            m_chunks_peak: meta_f64(&meta, "chunksPeak"),
            m_upload_live,
            m_upload_peak,
            m_end_live: alloc_live(),
            m_peak: meta_f64(&meta, "memPeak").max(main_peak),
        };
        r.load_ms = load_ms;
        r.dwg = Some(timing);
        // 分块只留在 worker 侧：worker 包不重建 SavedScene，`export_cads` 在 worker 路径不可用。
        r.saved = None;
        // pick 需要段字节：保留 worker 分块包（段区就是原始 24B 记录，零拷贝切片读取）。
        r.pick_src = Some(PickSrc::Pack {
            bytes: pack,
            seg_off,
        });
        r.alloc_peak = r.alloc_peak.max(timing.m_peak);
        web_sys::console::log_1(&JsValue::from_str(&format!(
            "cads-web: worker pack {}B → segs={} texts={} fills={} | 主线程 上传+解码={:.1}ms \
             worker decode={:.1} expand={:.1} texts={:.1} fills={:.1} chunks={:.1} pack={:.1}ms \
             | 主线程 live={:.1}MB peak={:.1}MB",
            pack_bytes,
            total_segs,
            text_count,
            fill_records,
            load_ms,
            timing.decode_ms,
            timing.expand_ms,
            timing.texts_ms,
            timing.fills_ms,
            timing.chunks_ms,
            timing.write_ms,
            m_upload_live / 1e6,
            timing.m_peak / 1e6,
        )));
        Ok(())
    })
}

/// 显式保存：把 DWG 直解时保留的分块序列化成 .cads 字节（只有在用户要落盘时调用）。
///
/// `.cads` 输入路径没有可再序列化的分块（原文件字节在解析后即释放），调用会返回错误。
#[wasm_bindgen]
pub fn export_cads() -> Result<Vec<u8>, JsValue> {
    STATE.with(|s| match s.borrow().as_ref() {
        None => Err(JsValue::from_str("renderer 未初始化：先调用 init(canvas_id)")),
        Some(r) => match &r.saved {
            None => Err(JsValue::from_str(
                "当前场景不是 DWG 直解（.cads 输入本身已是序列化结果）",
            )),
            Some(saved) => {
                let t = now_ms();
                let (bytes, stats) = cads::write_cads_bytes(&saved.chunks, saved.bounds)
                    .map_err(|e| js_err(format!("序列化 .cads 失败: {e}")))?;
                web_sys::console::log_1(&JsValue::from_str(&format!(
                    "cads-web: export_cads {} 块 {} 段 → {:.1}MB，{:.1}ms",
                    stats.chunks,
                    stats.segs,
                    stats.bytes as f64 / 1e6,
                    now_ms() - t
                )));
                Ok(bytes)
            }
        },
    })
}


/// 建一个顶点缓冲并把字节拷进去。
fn create_vert_buf(device: &wgpu::Device, label: &str, data: &[u8]) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: data,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
    })
}

/// header 包围盒（相机适配用）：minx,miny,maxx,maxy,core_minx,core_miny,core_maxx,core_maxy。
#[wasm_bindgen]
pub fn bounds() -> String {
    STATE.with(|s| match s.borrow().as_ref() {
        Some(r) => {
            let h = r.hdr;
            format!(
                "{},{},{},{},{},{},{},{}",
                h.min_x, h.min_y, h.max_x, h.max_y, h.core_min_x, h.core_min_y, h.core_max_x, h.core_max_y
            )
        }
        None => String::new(),
    })
}

/// 设置清屏色（0..255 的 sRGB）。宿主按主题传入：暗色 `(12,12,14)`，浅色 `(250,250,248)`。
///
/// 需要下一帧 [render] 才生效。
#[wasm_bindgen]
pub fn set_background(r8: f64, g8: f64, b8: f64) -> Result<(), JsValue> {
    with_renderer(|r| {
        r.bg = wgpu::Color {
            r: (r8.clamp(0.0, 255.0) / 255.0),
            g: (g8.clamp(0.0, 255.0) / 255.0),
            b: (b8.clamp(0.0, 255.0) / 255.0),
            a: 1.0,
        };
        Ok(())
    })
}

/// 更新相机（世界坐标中心 + 像素/世界单位 scale + 画布像素尺寸）。
#[wasm_bindgen]
pub fn set_camera(cx: f64, cy: f64, scale: f64, w: f64, h: f64) -> Result<(), JsValue> {
    with_renderer(|r| {
        let (wu, hu) = (w.max(1.0).round() as u32, h.max(1.0).round() as u32);
        if wu != r.config.width || hu != r.config.height {
            r.config.width = wu;
            r.config.height = hu;
            r.canvas.set_width(wu);
            r.canvas.set_height(hu);
            r.surface.configure(&r.device, &r.config);
            // 叠加层跟着主画布改尺寸/位置（文字层与 GPU 层必须同相机、同像素网格）。
            if let Some(o) = r.overlay.as_mut() {
                if let Err(e) = sync_overlay(o, &r.canvas) {
                    web_sys::console::warn_1(&JsValue::from_str(&format!(
                        "cads-web: 叠加层同步失败: {}",
                        e.as_string().unwrap_or_default()
                    )));
                }
            }
        }
        r.cam = Cam {
            scale: scale as f32,
            w: wu as f32,
            h: hu as f32,
            _pad: 0.0,
            center: [cx as f32, cy as f32],
            _pan: [0.0, 0.0],
        };
        r.queue.write_buffer(&r.cam_buf, 0, bytemuck::bytes_of(&r.cam));
        Ok(())
    })
}

/// 当前相机下可见的段 instance 区间：按块 aabb 求交，相邻块合并成一个 run。
///
/// 返回 `(start, end)` 列表，配合 `draw(0..6, start..end)` 只画可见块；
/// `cull=false` 时退化成单个全量 run（对照用）。WebGL2 无 baseInstance，走全量。
fn visible_runs(r: &Renderer) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    let all = (0u32, r.n_segs);
    if !r.cull || r.seg_blocks.is_empty() || r.backend != "webgpu" {
        if r.n_segs > 0 {
            runs.push(all);
        }
        return runs;
    }
    let cam = r.cam;
    let scale = cam.scale;
    if !(scale.is_finite() && scale > 0.0) {
        runs.push(all);
        return runs;
    }
    let hw = cam.w as f32 * 0.5 / scale;
    let hh = cam.h as f32 * 0.5 / scale;
    // 线宽是屏幕 0.75px 起步、世界宽度可能很大，留 8px 余量避免边缘线闪。
    let pad = 8.0 / scale;
    let (x0, x1) = (cam.center[0] - hw - pad, cam.center[0] + hw + pad);
    let (y0, y1) = (cam.center[1] - hh - pad, cam.center[1] + hh + pad);
    let mut cur: Option<(u32, u32)> = None;
    for b in &r.seg_blocks {
        if b.count == 0 {
            continue;
        }
        let vis = b.max_x >= x0 && b.min_x <= x1 && b.max_y >= y0 && b.min_y <= y1;
        if !vis {
            if let Some(c) = cur.take() {
                runs.push(c);
            }
            continue;
        }
        match cur {
            Some((s, e)) if e == b.start => cur = Some((s, b.start + b.count)),
            Some(c) => {
                runs.push(c);
                cur = Some((b.start, b.start + b.count));
            }
            None => cur = Some((b.start, b.start + b.count)),
        }
    }
    if let Some(c) = cur {
        runs.push(c);
    }
    runs
}

/// 开关视口剔除（对照基准用）：false 时每帧全量提交所有块的段。
#[wasm_bindgen]
pub fn set_cull(enabled: bool) -> Result<(), JsValue> {
    with_renderer(|r| {
        r.cull = enabled;
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// 拾取（pick）：屏幕坐标 → 世界坐标 → 最近段
//
// 段几何始终留在载入时的原始字节里（`.cads` 的 `Cads.data` / worker 分块包的段区），
// pick 只按块 aabb 命中来找块、再切出该块的段字节**逐条读 24B 记录**：
// 不复制段表、不额外建索引，命中的单条记录也只是按值拷到栈上算距离。
// 代价是每次 pick 要扫「点击点所在块」的段（其余块被 aabb 直接跳过）。
// ---------------------------------------------------------------------------

/// 取第 `bi` 个段块（`seg_blocks` 下标）的段字节视图；返回的是原始字节切片，零拷贝。
fn chunk_seg_bytes<'a>(r: &'a Renderer, bi: usize) -> Option<&'a [u8]> {
    let blk = r.seg_blocks.get(bi)?;
    let count = blk.count as usize;
    if count == 0 {
        return None;
    }
    let chunk = blk.chunk as usize;
    match r.pick_src.as_ref() {
        // `.cads`：Cads::segs(i) 本身就是 `data` 的零拷贝视图
        Some(PickSrc::Cads(c)) => Some(c.segs(chunk)),
        // worker 分块包：段区在 seg_off 起、按块连续
        Some(PickSrc::Pack { bytes, seg_off }) => {
            let start = *seg_off + blk.start as usize * cads::SEG_SIZE;
            bytes.get(start..start + count * cads::SEG_SIZE)
        }
        // `load_dwg`：段已经在 SavedScene 的 ChunkData 里，cast 成字节视图（对齐的 Vec<Segment>）
        None => r
            .saved
            .as_ref()
            .and_then(|s| s.chunks.get(chunk))
            .map(|c| bytemuck::cast_slice::<cads::Segment, u8>(c.segments.as_slice())),
    }
}

/// 屏幕坐标（画布设备像素）→ 世界坐标（与 shader 的 `screen()` 互逆）。
fn screen_to_world(r: &Renderer, mx: f32, my: f32) -> [f32; 2] {
    let cam = &r.cam;
    let scale = if cam.scale.is_finite() && cam.scale > 0.0 { cam.scale } else { 1.0 };
    [
        cam.center[0] + (mx - cam.w * 0.5) / scale,
        cam.center[1] + (cam.h * 0.5 - my) / scale,
    ]
}

/// 在可见块（aabb 与「点击点 ± 拾取半径」相交的块）里找最近且距离小于阈值的段。
fn pick_segment(r: &Renderer, mx: f32, my: f32) -> (Option<PickHit>, u32, u32) {
    if !(mx.is_finite() && my.is_finite()) || r.seg_blocks.is_empty() {
        return (None, 0, 0);
    }
    let world = screen_to_world(r, mx, my);
    let scale = if r.cam.scale.is_finite() && r.cam.scale > 0.0 { r.cam.scale } else { 1.0 };
    let radius = PICK_RADIUS_PX / scale;
    let (wx, wy) = (world[0], world[1]);
    let mut best: Option<PickHit> = None;
    let mut best_d2 = f32::INFINITY;
    let mut scanned: u32 = 0;
    let mut blocks: u32 = 0;
    for bi in 0..r.seg_blocks.len() {
        let b = r.seg_blocks[bi];
        // 块 aabb（外扩拾取半径）不包含点击点 ⇒ 整块跳过（O(1) 剔除）
        if wx < b.min_x - radius || wx > b.max_x + radius
            || wy < b.min_y - radius || wy > b.max_y + radius
        {
            continue;
        }
        blocks += 1;
        let Some(bytes) = chunk_seg_bytes(r, bi) else { continue };
        let count = (b.count as usize).min(bytes.len() / cads::SEG_SIZE);
        scanned += count as u32;
        for i in 0..count {
            let off = i * cads::SEG_SIZE;
            // 单条 24B 记录按值读（段区起点不一定 4 字节对齐，不能 cast_slice）
            let s: cads::Segment =
                bytemuck::pod_read_unaligned(&bytes[off..off + cads::SEG_SIZE]);
            let dx = s.x1 - s.x0;
            let dy = s.y1 - s.y0;
            let l2 = dx * dx + dy * dy;
            let t = if l2 > 0.0 {
                (((wx - s.x0) * dx + (wy - s.y0) * dy) / l2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let ex = s.x0 + t * dx - wx;
            let ey = s.y0 + t * dy - wy;
            let d2 = ex * ex + ey * ey;
            // 线自身的一半宽度也算「在线上」
            let tol = radius + s.width.max(0.0) * 0.5;
            if d2 > tol * tol || d2 >= best_d2 {
                continue;
            }
            best_d2 = d2;
            let d = d2.sqrt();
            best = Some(PickHit {
                block: bi as u32,
                seg: i as u32,
                world,
                dist: d,
                dist_px: d * scale,
                color: s.color,
                width: s.width,
                a: [s.x0, s.y0],
                b: [s.x1, s.y1],
            });
        }
    }
    (best, scanned, blocks)
}

fn sel_of(h: &PickHit) -> SelSeg {
    SelSeg {
        block: h.block,
        seg: h.seg,
        a: h.a,
        b: h.b,
        color: h.color,
        width: h.width,
    }
}

/// 重建高亮缓冲：先全部光晕、再全部本体（同缓冲顺序即绘制顺序）。
///
/// 只有 pick 结果变化时才调用；相机变化不需要重建（高亮 shader 的线宽是屏幕像素，
/// 位置是世界坐标，两者都与 scale 无关）。
fn rebuild_highlight(r: &mut Renderer) {
    let n = r.sel.len().min(HIGHLIGHT_CAPACITY);
    let mut recs: Vec<cads::Segment> = Vec::with_capacity(n * 2);
    for s in &r.sel[..n] {
        recs.push(cads::Segment {
            x0: s.a[0],
            y0: s.a[1],
            x1: s.b[0],
            y1: s.b[1],
            color: HIGHLIGHT_HALO,
            width: HIGHLIGHT_HALO_PX,
        });
    }
    for s in &r.sel[..n] {
        recs.push(cads::Segment {
            x0: s.a[0],
            y0: s.a[1],
            x1: s.b[0],
            y1: s.b[1],
            color: HIGHLIGHT_COLOR,
            width: HIGHLIGHT_CORE_PX,
        });
    }
    r.hl_builds += 1;
    r.hl.n = recs.len() as u32;
    if !recs.is_empty() {
        r.queue
            .write_buffer(&r.hl.buf, 0, bytemuck::cast_slice(&recs));
    }
}

// ——— 测量（Alt 点击落点；与选择高亮完全独立的记录/缓冲/管线） ———

/// 方位角（度，0..360）：世界 +X 轴为 0°，+Y 轴为 90°（数学逆时针，非测量学方位）。
fn measure_angle(a: [f32; 2], b: [f32; 2]) -> f32 {
    let mut deg = (b[1] - a[1]).atan2(b[0] - a[0]).to_degrees();
    if deg < 0.0 {
        deg += 360.0;
    }
    if deg >= 360.0 {
        deg -= 360.0;
    }
    deg
}

/// 测量缓冲与 `measures` 一一对应（每条 1 条记录，屏幕像素线宽）。
/// 只有测量集合变化（落第二点 / Esc 清空）才 write_buffer；相机变化不重建。
fn rebuild_measures(r: &mut Renderer) {
    let n = r.measures.len().min(MEASURE_CAPACITY);
    let mut recs: Vec<cads::Segment> = Vec::with_capacity(n);
    for m in &r.measures[..n] {
        recs.push(cads::Segment {
            x0: m.a[0],
            y0: m.a[1],
            x1: m.b[0],
            y1: m.b[1],
            color: MEASURE_COLOR,
            width: MEASURE_WIDTH_PX,
        });
    }
    r.measure_builds += 1;
    r.measure.n = recs.len() as u32;
    if !recs.is_empty() {
        r.queue
            .write_buffer(&r.measure.buf, 0, bytemuck::cast_slice(&recs));
    }
}

fn measure_list_json(r: &Renderer) -> String {
    let items: Vec<String> = r
        .measures
        .iter()
        .map(|m| {
            format!(
                "{{\"a\":[{},{}],\"b\":[{},{}],\"dist\":{},\"angle\":{}}}",
                fmt_num(m.a[0]),
                fmt_num(m.a[1]),
                fmt_num(m.b[0]),
                fmt_num(m.b[1]),
                fmt_num(m.dist),
                fmt_num(m.angle)
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

/// measure_begin / measure_add 的统一返回：模式、待落点、条数、本次结果与耗时。
/// `last` 只在本次刚完成一条测量时非 null，供 JS 弹完成提示。
fn measure_state_json(r: &Renderer, last: Option<&Measurement>) -> String {
    let pending = match r.measure_pending {
        Some(p) => format!("[{},{}]", fmt_num(p[0]), fmt_num(p[1])),
        None => "null".to_string(),
    };
    let last = match last {
        Some(m) => format!(
            "{{\"a\":[{},{}],\"b\":[{},{}],\"dist\":{},\"angle\":{}}}",
            fmt_num(m.a[0]),
            fmt_num(m.a[1]),
            fmt_num(m.b[0]),
            fmt_num(m.b[1]),
            fmt_num(m.dist),
            fmt_num(m.angle)
        ),
        None => "null".to_string(),
    };
    let points = r.measures.len() * 2 + usize::from(r.measure_pending.is_some());
    format!(
        "{{\"mode\":{},\"pending\":{},\"count\":{},\"last\":{},\"measureMs\":{:.3},\"builds\":{},\"lines\":{},\"points\":{}}}",
        r.measure_mode,
        pending,
        r.measures.len(),
        last,
        r.measure_ms,
        r.measure_builds,
        r.measure.n,
        points
    )
}

/// 进入测量会话（JS 在 Alt 点击且当前不在模式时调用）。不落点。
#[wasm_bindgen]
pub fn measure_begin() -> String {
    with_renderer(|r| {
        r.measure_mode = true;
        Ok(measure_state_json(r, None))
    })
    .unwrap_or_else(|_| {
        "{\"mode\":false,\"pending\":null,\"count\":0,\"last\":null,\"measureMs\":0,\"builds\":0,\"lines\":0,\"points\":0}".to_string()
    })
}

/// 落一个测量点。`x,y` 是画布**设备像素**（与 pick 同口径，JS 端算好 mx/my 传入）：
/// 第一次落 A 点，第二次落 B 点并完成一条测量，第三次开始新的一条。
#[wasm_bindgen]
pub fn measure_add(x: f64, y: f64) -> String {
    let t0 = now_ms();
    with_renderer(|r| {
        if !(x.is_finite() && y.is_finite()) {
            return Err(JsValue::from_str("measure_add: 坐标必须是有限数"));
        }
        let p = screen_to_world(r, x as f32, y as f32);
        r.measure_mode = true;
        let mut last: Option<Measurement> = None;
        match r.measure_pending.take() {
            None => {
                r.measure_pending = Some(p);
            }
            Some(a) => {
                let dx = p[0] - a[0];
                let dy = p[1] - a[1];
                let m = Measurement {
                    a,
                    b: p,
                    dist: (dx * dx + dy * dy).sqrt(),
                    angle: measure_angle(a, p),
                };
                // 超出上限丢最旧一条，保证新测量一定可见。
                if r.measures.len() >= MEASURE_CAPACITY {
                    r.measures.remove(0);
                }
                r.measures.push(m);
                last = Some(m);
                rebuild_measures(r);
            }
        }
        r.measure_ms = now_ms() - t0;
        Ok(measure_state_json(r, last.as_ref()))
    })
    .unwrap_or_else(|e| {
        let msg = e.as_string().unwrap_or_else(|| "measure_add 失败".to_string());
        format!("{{\"error\":\"{}\"}}", msg.replace('"', "'"))
    })
}

/// 清空所有测量并退出测量模式；返回被清掉的条数（0 表示本来就没有）。
#[wasm_bindgen]
pub fn measure_cancel() -> u32 {
    with_renderer(|r| {
        let n = r.measures.len() as u32;
        r.measures.clear();
        r.measure_pending = None;
        r.measure_mode = false;
        r.measure.n = 0;
        r.measure_builds += 1;
        Ok(n)
    })
    .unwrap_or(0)
}

/// 当前全部完成的测量（JSON 数组；不含还没落第二点的 pending 点）。
#[wasm_bindgen]
pub fn measure_list() -> String {
    with_renderer(|r| Ok(measure_list_json(r))).unwrap_or_else(|_| "[]".to_string())
}

fn fmt_num(v: f32) -> String {
    if v.is_finite() {
        format!("{v:.6}")
    } else {
        "0".to_string()
    }
}

fn hit_json(h: &PickHit) -> String {
    format!(
        "{{\"block\":{},\"seg\":{},\"world\":[{},{}],\"dist\":{},\"distPx\":{},\
         \"color\":{},\"width\":{},\"a\":[{},{}],\"b\":[{},{}]}}",
        h.block,
        h.seg,
        fmt_num(h.world[0]),
        fmt_num(h.world[1]),
        fmt_num(h.dist),
        fmt_num(h.dist_px),
        h.color,
        fmt_num(h.width),
        fmt_num(h.a[0]),
        fmt_num(h.a[1]),
        fmt_num(h.b[0]),
        fmt_num(h.b[1]),
    )
}

fn selection_json(r: &Renderer) -> String {
    let items: Vec<String> = r
        .sel
        .iter()
        .map(|s| {
            format!(
                "{{\"block\":{},\"seg\":{},\"color\":{},\"width\":{}}}",
                s.block,
                s.seg,
                s.color,
                fmt_num(s.width)
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

fn same_sel(a: &[SelSeg], b: &[SelSeg]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.block == y.block && x.seg == y.seg)
}

/// 拾取（纯查询，不改选择）：`x,y` 是画布**设备像素**（canvas.width/height 坐标系）。
///
/// 命中返回 JSON `{block,seg,world:[x,y],dist,distPx,color,width}`，未命中返回空串。
/// `dist` 是点到段的世界距离，`distPx` 是同一条距离换算成屏幕像素。
#[wasm_bindgen]
pub fn pick(x: f64, y: f64) -> String {
    let t0 = now_ms();
    let out = with_renderer(|r| {
        let (hit, scanned, blocks) = pick_segment(r, x as f32, y as f32);
        r.pick_scanned = scanned;
        r.pick_blocks = blocks;
        r.pick_ms = now_ms() - t0;
        r.pick_calls += 1;
        Ok(hit.map(|h| hit_json(&h)).unwrap_or_default())
    });
    out.unwrap_or_default()
}

/// 拾取 + 更新选择（单击入口）：命中则选中，未命中则（非累加时）清空。
///
/// `additive=true`（Shift）时累加到选择集；点已选中的段则把它取消。
/// 返回 `{hit,selected,changed,pickMs,items}`；`selected` 是选中段数。
#[wasm_bindgen]
pub fn pick_select(x: f64, y: f64, additive: bool) -> String {
    let t0 = now_ms();
    let out = with_renderer(|r| {
        let (hit, scanned, blocks) = pick_segment(r, x as f32, y as f32);
        r.pick_scanned = scanned;
        r.pick_blocks = blocks;
        let mut changed = false;
        match hit {
            Some(h) => {
                if additive {
                    if let Some(pos) = r
                        .sel
                        .iter()
                        .position(|s| s.block == h.block && s.seg == h.seg)
                    {
                        r.sel.remove(pos);
                    } else if r.sel.len() < HIGHLIGHT_CAPACITY {
                        r.sel.push(sel_of(&h));
                    }
                } else {
                    r.sel.clear();
                    r.sel.push(sel_of(&h));
                }
                changed = true;
            }
            None => {
                if !additive && !r.sel.is_empty() {
                    r.sel.clear();
                    changed = true;
                }
            }
        }
        if changed {
            rebuild_highlight(r);
        }
        r.pick_ms = now_ms() - t0;
        r.pick_calls += 1;
        Ok(format!(
            "{{\"hit\":{},\"selected\":{},\"changed\":{},\"pickMs\":{:.3},\"items\":{}}}",
            hit.map(|h| hit_json(&h)).unwrap_or_else(|| "null".to_string()),
            r.sel.len(),
            changed,
            r.pick_ms,
            selection_json(r),
        ))
    });
    out.unwrap_or_else(|_| "{\"hit\":null,\"selected\":0,\"changed\":false,\"pickMs\":0,\"items\":[]}".to_string())
}

/// 清空选择（Esc / 空白处点击）；返回清空前的段数。
#[wasm_bindgen]
pub fn clear_selection() -> u32 {
    with_renderer(|r| {
        let had = r.sel.len() as u32;
        if had > 0 {
            r.sel.clear();
            rebuild_highlight(r);
        }
        Ok(had)
    })
    .unwrap_or(0)
}

/// 当前选择集 JSON：`[{"block":n,"seg":m}, …]`。
#[wasm_bindgen]
pub fn selection() -> String {
    STATE.with(|s| match s.borrow().as_ref() {
        Some(r) => selection_json(r),
        None => "[]".to_string(),
    })
}

/// 把当前选择存进撤销槽（双击 fit 前调用：双击不该顺手改选择）。
#[wasm_bindgen]
pub fn snapshot_selection() -> u32 {
    with_renderer(|r| {
        r.sel_undo = r.sel.clone();
        Ok(r.sel_undo.len() as u32)
    })
    .unwrap_or(0)
}

/// 恢复撤销槽里的选择（双击的第二下调用）；返回恢复后的段数。
#[wasm_bindgen]
pub fn restore_selection() -> u32 {
    with_renderer(|r| {
        let n = r.sel_undo.len() as u32;
        if !same_sel(&r.sel, &r.sel_undo) {
            r.sel = r.sel_undo.clone();
            rebuild_highlight(r);
        }
        Ok(n)
    })
    .unwrap_or(0)
}

/// 编码一帧；`sync=true` 时额外清 1×1 probe 并 copy 到读回缓冲，返回 map 回调的 receiver。
fn encode_frame(
    r: &mut Renderer,
    sync: bool,
) -> Result<Option<futures_channel::oneshot::Receiver<Result<(), wgpu::BufferAsyncError>>>, JsValue> {
    let frame = r
        .surface
        .get_current_texture()
        .map_err(|e| js_err(format!("get_current_texture: {e}")))?;
    let view = frame.texture.create_view(&Default::default());
    let probe_view = if sync {
        Some(
            r.probe
                .as_ref()
                .ok_or_else(|| js_err("probe 未创建"))?
                .tex
                .create_view(&Default::default()),
        )
    } else {
        None
    };
    let runs = visible_runs(r);
    r.last_runs = runs.len() as u32;
    r.last_visible_segs = runs.iter().map(|(s, e)| e - s).sum();
    let mut enc = r.device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("cads"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(r.bg),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        // 填充层（先画：solid 再图案线，都在段层下面，alpha 混合）
        if let Some(f) = r.fill.as_ref() {
            pass.set_bind_group(0, &r.fill_bind, &[]);
            if let Some((buf, n)) = f.solid.as_ref() {
                pass.set_pipeline(&r.solid_pipeline);
                pass.set_vertex_buffer(0, buf.slice(..));
                pass.draw(0..*n, 0..1);
            }
            if let Some((buf, n)) = f.hatch.as_ref() {
                pass.set_pipeline(&r.hatch_pipeline);
                pass.set_vertex_buffer(0, buf.slice(..));
                pass.draw(0..*n, 0..1);
            }
        }
        match &r.seg {
            Some(SegData::Storage { bind, .. }) => {
                pass.set_pipeline(&r.pipeline);
                pass.set_bind_group(0, bind, &[]);
                for (s0, e0) in &runs {
                    pass.draw(0..6, *s0..*e0);
                }
            }
            Some(SegData::Vertex { buf, .. }) => {
                pass.set_pipeline(&r.pipeline);
                pass.set_bind_group(0, r.cam_bind.as_ref().unwrap(), &[]);
                pass.set_vertex_buffer(0, buf.slice(..));
                for (s0, e0) in &runs {
                    pass.draw(0..6, *s0..*e0);
                }
            }
            None => {}
        }
        // 选中高亮：在段层之后画（同一 pass，alpha 混合），只画 pick 变化时重建的那几条。
        if r.hl.n > 0 {
            pass.set_pipeline(&r.hl_pipeline);
            match r.hl.bind.as_ref() {
                Some(bind) => pass.set_bind_group(0, bind, &[]),
                None => {
                    // WebGL2：cam-only bind group + instance 顶点缓冲
                    if let Some(cb) = r.cam_bind.as_ref() {
                        pass.set_bind_group(0, cb, &[]);
                        pass.set_vertex_buffer(0, r.hl.buf.slice(..));
                    }
                }
            }
            pass.draw(0..6, 0..r.hl.n);
        }
        // 测量线：独立 buffer/管线，叠在段层与选择高亮之上，互不覆盖。
        if r.measure.n > 0 {
            pass.set_pipeline(&r.measure_pipeline);
            match r.measure.bind.as_ref() {
                Some(bind) => pass.set_bind_group(0, bind, &[]),
                None => {
                    // WebGL2：cam-only bind group + instance 顶点缓冲
                    if let Some(cb) = r.cam_bind.as_ref() {
                        pass.set_bind_group(0, cb, &[]);
                        pass.set_vertex_buffer(0, r.measure.buf.slice(..));
                    }
                }
            }
            pass.draw(0..6, 0..r.measure.n);
        }
    }
    if let Some(pv) = probe_view.as_ref() {
        let _probe_pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("probe"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: pv,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
    }
    if sync {
        let probe = r.probe.as_ref().ok_or_else(|| js_err("probe 未创建"))?;
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &probe.tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &probe.buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(1),
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
    }
    r.queue.submit(Some(enc.finish()));
    frame.present();
    if sync {
        let probe = r.probe.as_ref().unwrap();
        let (tx, rx) = futures_channel::oneshot::channel::<Result<(), wgpu::BufferAsyncError>>();
        probe
            .buf
            .slice(0..256)
            .map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
        Ok(Some(rx))
    } else {
        Ok(None)
    }
}

/// 提交一帧（present 之后即返回）。返回本帧 CPU 侧耗时（ms）。
#[wasm_bindgen]
pub fn render() -> Result<f64, JsValue> {
    with_renderer(|r| {
        let t0 = now_ms();
        encode_frame(r, false)?;
        draw_text(r)?;
        let dt = now_ms() - t0;
        r.last_render_cpu_ms = dt;
        Ok(dt)
    })
}

/// 提交一帧并等 GPU 完成（1×1 probe copy + mapAsync），返回 GPU 包含的帧耗时（ms）。
/// 仅 WebGPU 后端可用；WebGL2 无 MAP_READ，请用 rAF 节奏测帧时间。
#[wasm_bindgen]
pub async fn render_sync() -> Result<f64, JsValue> {
    let (rx, t0) = with_renderer(|r| {
        if r.probe.is_none() {
            return Err(js_err("render_sync 仅支持 WebGPU 后端（WebGL2 无 buffer readback）"));
        }
        let t0 = now_ms();
        let rx = encode_frame(r, true)?.ok_or_else(|| js_err("readback 未建立"))?;
        Ok((rx, t0))
    })?;
    match rx.await {
        Ok(res) => res.map_err(|e| js_err(format!("map_async: {e}")))?,
        Err(_) => return Err(js_err("readback 通道关闭")),
    }
    with_renderer(|r| {
        if let Some(p) = &r.probe {
            p.buf.unmap();
        }
        draw_text(r)?;
        let dt = now_ms() - t0;
        r.last_sync_ms = dt;
        Ok(dt)
    })
}

/// 统计（JSON 字符串）：段数/块数/GPU 字节/加载耗时/帧耗时/wasm heap/相机。
#[wasm_bindgen]
pub fn stats() -> String {
    STATE.with(|s| match s.borrow().as_ref() {
        None => "{\"ready\":false}".to_string(),
        Some(r) => {
            let gpu_bytes = match &r.seg {
                Some(SegData::Storage { bytes, .. }) | Some(SegData::Vertex { bytes, .. }) => *bytes,
                None => 0,
            };
            let saved_segs: u64 = r
                .saved
                .as_ref()
                .map(|s| s.chunks.iter().map(|c| c.segments.len() as u64).sum())
                .unwrap_or(0);
            // 输入源：.cads 时 format=cads、dwg=null；直解 DWG 时给整条链的耗时拆解
            // 与每个阶段的分配器内存水位（live=阶段结束、peak=阶段内峰值）。
            let source = match r.dwg {
                None => "\"format\":\"cads\",\"dwg\":null".to_string(),
                Some(d) => format!(
                    "\"format\":\"dwg\",\"dwg\":{{\"dwgBytes\":{},\"cadsBytes\":{},\"decodeMs\":{:.3},\
                     \"expandMs\":{:.3},\"textsMs\":{:.3},\"fillsMs\":{:.3},\"chunksMs\":{:.3},\
                     \"writeMs\":{:.3},\"totalMs\":{:.3},\"segments\":{},\"texts\":{},\"fills\":{},\
                     \"mem\":{{\"decodeLive\":{:.0},\"decodePeak\":{:.0},\"expandLive\":{:.0},\
                     \"expandPeak\":{:.0},\"chunksLive\":{:.0},\"chunksPeak\":{:.0},\
                     \"uploadLive\":{:.0},\"uploadPeak\":{:.0},\"endLive\":{:.0},\"peak\":{:.0}}}}}",
                    d.dwg_bytes,
                    d.cads_bytes,
                    d.decode_ms,
                    d.expand_ms,
                    d.texts_ms,
                    d.fills_ms,
                    d.chunks_ms,
                    d.write_ms,
                    d.total_ms,
                    d.segments,
                    d.texts,
                    d.fills,
                    d.m_decode_live,
                    d.m_decode_peak,
                    d.m_expand_live,
                    d.m_expand_peak,
                    d.m_chunks_live,
                    d.m_chunks_peak,
                    d.m_upload_live,
                    d.m_upload_peak,
                    d.m_end_live,
                    d.m_peak,
                ),
            };
            format!(
                "{{\"ready\":true,\"backend\":\"{}\",\"adapter\":\"{}\",\"segs\":{},\"chunks\":{},\
                 \"gpuBytes\":{},\"fileBytes\":{},\"loadMs\":{:.3},\"renderCpuMs\":{:.3},\
                 \"syncMs\":{:.3},\"wasmHeapBytes\":{:.0},\"heapPeakBytes\":{:.0},\
                 \"liveBytes\":{:.0},\"allocPeakBytes\":{:.0},\"savedSegs\":{},\
                 \"canvasW\":{},\"canvasH\":{},\"scale\":{},\"centerX\":{},\"centerY\":{},\
                 \"maxBufMB\":{},\"maxStorageBindingMB\":{},\
                 \"texts\":{},\"textsDrawn\":{},\"textMs\":{:.3},\
                 \"fills\":{},\"fillTris\":{},\"hatchVerts\":{},\"solidVerts\":{},\
                 \"cull\":{},\"visibleSegs\":{},\"runs\":{},\"selected\":{},\"pickMs\":{:.3},\
                 \"pickCalls\":{},\"pickSrc\":\"{}\",\"hlBytes\":{},\"hlBuilds\":{},\
                 \"pickScanned\":{},\"pickBlocks\":{},\"measure\":{},\"measureMode\":{},\
                 \"measureMs\":{:.3},\"measureBuilds\":{},\"measurePending\":{},{}}}",
                r.backend,
                r.adapter_name.replace('"', "'"),
                r.n_segs,
                r.chunks,
                gpu_bytes,
                r.file_bytes,
                r.load_ms,
                r.last_render_cpu_ms,
                r.last_sync_ms,
                heap_bytes(),
                r.heap_peak,
                alloc_live(),
                r.alloc_peak.max(alloc_peak()),
                saved_segs,
                r.config.width,
                r.config.height,
                r.cam.scale,
                r.cam.center[0],
                r.cam.center[1],
                r.max_buf / (1 << 20),
                r.max_storage_binding / (1 << 20),
                r.texts.len(),
                r.last_texts_drawn,
                r.last_text_ms,
                r.fill_records,
                r.fill_tris,
                r.hatch_verts,
                r.solid_verts,
                r.cull,
                r.last_visible_segs,
                r.last_runs,
                r.sel.len(),
                r.pick_ms,
                r.pick_calls,
                match &r.pick_src {
                    Some(PickSrc::Cads(_)) => "cads",
                    Some(PickSrc::Pack { .. }) => "pack",
                    None => "chunks",
                },
                r.hl.capacity as u64 * cads::SEG_SIZE as u64,
                r.hl_builds,
                r.pick_scanned,
                r.pick_blocks,
                r.measures.len(),
                r.measure_mode,
                r.measure_ms,
                r.measure_builds,
                r.measure_pending.is_some(),
                source,
            )
        }
    })
}

/// 测试用：24B 段记录与 cads-gpu 的 `Seg` 布局一致（顶点缓冲/存储缓冲都按此 stride 解释）。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_reference() {
        assert_eq!(std::mem::size_of::<Cam>(), 32);
        assert_eq!(cads::SEG_SIZE, 24);
    }
}
