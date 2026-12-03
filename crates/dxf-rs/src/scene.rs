//! DXF 文档 → `.cads` 场景（段 / 文本 / 填充）。
//!
//! 与 DWG 路径共享的渲染口径：
//! - 弧/圆的弦高容差取场景对角线 `/ 2000`（`SceneOptions::adaptive`），单段弧步长
//!   不超过 1°，与 `dwg-rs::tess` 一致；
//! - 线宽用 370（1/100 mm）或图层 370，缺省 0.25；虚线用 LTYPE 49 图案，
//!   比例乘实体的 48 或全局 `$LTSCALE`；
//! - 颜色链：420 真彩 > 62（0=BYBLOCK、256=BYLAYER）> 图层 420/62；ACI 用
//!   官方表；BYBLOCK 的块内实体继承 INSERT 解析后的颜色；
//! - BLOCK 实例按 INSERT 的 41/42/43 缩放 + 50 旋转 + 基点偏移展开，图层 "0"
//!   的块内实体继承 INSERT 所在图层（AutoCAD 语义），支持 MINSERT 阵列与
//!   ATTRIB；循环引用与超过 `max_depth` 的嵌套会被截断并计数。
//!
//! 输出与 `cads::build_chunks_ext` 直接对接：段 24B、文本 32B（`x/y` 是首行基线，
//! 与预览端一致）、填充 24B 头 + 点数组。

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use cads::{Bounds, ChunkData, FillRecord, Segment, TextRecord, GRID_CELLS};

use crate::aci;
use crate::model::*;
use crate::mtext;

/// 块嵌套的默认层数上限（与 `dwg-rs::scene::ExpandOptions` 同量级）。
pub const DEFAULT_MAX_DEPTH: usize = 16;
/// 段/文本/填充的默认总预算，防止病态文件撑爆内存。
pub const DEFAULT_BUDGET: usize = 2_000_000;

/// 场景构建选项。
#[derive(Debug, Clone)]
pub struct SceneOptions {
    /// 弦高容差（世界单位）；`None` 按自适应对角线/2000（非自适应时 0.5）。
    pub tolerance: Option<f64>,
    /// 自适应：容差与虚线比例随图纸对角线缩放。
    pub adaptive: bool,
    /// `.cads` 网格边长（每轴格数），默认 [`cads::GRID_CELLS`]。
    pub cells: usize,
    pub max_depth: usize,
    pub budget: usize,
    /// 是否应用 LTYPE 虚线图案。
    pub dash: bool,
    /// 图案 HATCH 的填充 alpha（0xE6，与 DWG 路径一致）。
    pub hatch_alpha: u8,
}

impl Default for SceneOptions {
    fn default() -> Self {
        Self {
            tolerance: None,
            adaptive: true,
            cells: GRID_CELLS,
            max_depth: DEFAULT_MAX_DEPTH,
            budget: DEFAULT_BUDGET,
            dash: true,
            hatch_alpha: 0xE6,
        }
    }
}

/// 场景统计（供 CLI / 验收打印）。
#[derive(Debug, Clone, Default)]
pub struct SceneStats {
    /// 实际进入渲染的实体数（含块实例内实体）。
    pub expanded_entities: usize,
    /// 按类型统计的展开实体数。
    pub kinds: BTreeMap<String, usize>,
    pub inserts: usize,
    /// INSERT 找不到块定义。
    pub insert_missing: usize,
    /// 块循环引用被截断。
    pub insert_cycles: usize,
    /// 超过 max_depth 被截断。
    pub depth_limited: usize,
    /// 段/文本/填充总数。
    pub segments: usize,
    pub texts: usize,
    pub fills: usize,
    /// HATCH 边界的填充记录数（含 solid）。
    pub hatch_fills: usize,
    /// 不可见、空文本、退化几何等被跳过。
    pub skipped: usize,
    /// 预算耗尽，后续实体不再展开。
    pub truncated: bool,
}

/// 构建完成的场景（尚未分块）。
#[derive(Debug, Clone, Default)]
pub struct BuiltScene {
    pub segments: Vec<Segment>,
    pub texts: Vec<TextRecord>,
    pub fills: Vec<FillRecord>,
    pub stats: SceneStats,
    pub cells: usize,
}

impl BuiltScene {
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty() && self.texts.is_empty() && self.fills.is_empty()
    }

    /// 真实几何包围盒（段端点、文本旋转框、填充点）。
    pub fn bounds(&self) -> Option<Bounds> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut add = |x: f64, y: f64| {
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        };
        for s in &self.segments {
            add(s.x0 as f64, s.y0 as f64);
            add(s.x1 as f64, s.y1 as f64);
        }
        for t in &self.texts {
            for (x, y) in text_corners(t) {
                add(x, y);
            }
        }
        for f in &self.fills {
            for ring in &f.rings {
                for p in ring {
                    add(p[0] as f64, p[1] as f64);
                }
            }
        }
        if !min_x.is_finite() {
            return None;
        }
        let bounds = Bounds {
            min_x: min_x as f32,
            min_y: min_y as f32,
            max_x: max_x as f32,
            max_y: max_y as f32,
        };
        bounds.is_valid().then_some(bounds)
    }

    /// 分块为 `.cads` chunk；空场景返回 `None`。
    pub fn to_cads(&self) -> Option<(Vec<ChunkData>, Bounds)> {
        let bounds = self.bounds()?;
        let chunks = cads::build_chunks_ext(
            &self.segments,
            &self.texts,
            &self.fills,
            bounds,
            self.cells,
        );
        Some((chunks, bounds))
    }

    /// 写 `.cads`；空场景仍写一个 0 chunk 的合法文件（bounds 0,0,1,1），
    /// 方便验证最小结构样例。
    pub fn write_cads(&self, path: impl AsRef<Path>) -> io::Result<cads::WriteStats> {
        let (chunks, bounds) = self.to_cads().unwrap_or_else(|| {
            (
                Vec::new(),
                Bounds {
                    min_x: 0.0,
                    min_y: 0.0,
                    max_x: 1.0,
                    max_y: 1.0,
                },
            )
        });
        cads::write_cads(path, &chunks, bounds)
    }
}

/// 从 DXF 文档构建场景（不写文件）。
pub fn build_scene(doc: &Doc, options: &SceneOptions) -> BuiltScene {
    let mut builder = Builder::new(doc, options);
    let root = Xform::IDENTITY;
    let ctx = Ctx {
        layer: "0".to_string(),
        insert_color: None,
    };
    for entity in &doc.entities {
        builder.emit(entity, &ctx, &root, 0);
        if builder.overflow {
            break;
        }
    }
    BuiltScene {
        segments: builder.segs,
        texts: builder.texts,
        fills: builder.fills,
        stats: builder.stats,
        cells: options.cells,
    }
}

/// 块内实体的图层上下文：块内 "0" 层继承 INSERT 的图层。
#[derive(Debug, Clone)]
struct Ctx {
    layer: String,
    insert_color: Option<u32>,
}

/// 2D 仿射变换（含非等比缩放，块嵌套时允许出现斜切）。
#[derive(Debug, Clone, Copy)]
struct Xform {
    m00: f64,
    m01: f64,
    m10: f64,
    m11: f64,
    tx: f64,
    ty: f64,
}

impl Xform {
    const IDENTITY: Self = Self {
        m00: 1.0,
        m01: 0.0,
        m10: 0.0,
        m11: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    fn apply(&self, p: [f64; 2]) -> [f64; 2] {
        [
            self.m00 * p[0] + self.m01 * p[1] + self.tx,
            self.m10 * p[0] + self.m11 * p[1] + self.ty,
        ]
    }

    /// 先 `child` 再 `self`（`self ∘ child`）。
    fn compose(&self, child: &Xform) -> Xform {
        let t = self.apply([child.tx, child.ty]);
        Xform {
            m00: self.m00 * child.m00 + self.m01 * child.m10,
            m01: self.m00 * child.m01 + self.m01 * child.m11,
            m10: self.m10 * child.m00 + self.m11 * child.m10,
            m11: self.m10 * child.m01 + self.m11 * child.m11,
            tx: t[0],
            ty: t[1],
        }
    }

    /// INSERT 的局部变换：`p - base`，再 41/42/43 缩放，再 50 旋转+平移。
    fn from_insert(insert: &InsertEnt, base: [f64; 2], col: i32, row: i32) -> Xform {
        let (sin, cos) = insert.rotation_deg.to_radians().sin_cos();
        let sx = insert.scale[0];
        let sy = insert.scale[1];
        let m00 = cos * sx;
        let m01 = -sin * sy;
        let m10 = sin * sx;
        let m11 = cos * sy;
        // MINSERT 阵列偏移沿 INSERT 旋转后的轴。
        let off_x = col as f64 * insert.column_spacing;
        let off_y = row as f64 * insert.row_spacing;
        let tx = insert.pos[0] + cos * off_x - sin * off_y;
        let ty = insert.pos[1] + sin * off_x + cos * off_y;
        Xform {
            m00,
            m01,
            m10,
            m11,
            tx: tx - (m00 * base[0] + m01 * base[1]),
            ty: ty - (m10 * base[0] + m11 * base[1]),
        }
    }

    /// 线性部分的平均缩放（文本字高/填充间距用）。
    fn scale(&self) -> f64 {
        let sx = (self.m00 * self.m00 + self.m10 * self.m10).sqrt();
        let sy = (self.m01 * self.m01 + self.m11 * self.m11).sqrt();
        ((sx * sy).sqrt()).max(1e-12)
    }
}

struct Builder<'a> {
    doc: &'a Doc,
    opt: &'a SceneOptions,
    tol: f64,
    dash_scale: f64,
    diag: f64,
    segs: Vec<Segment>,
    texts: Vec<TextRecord>,
    fills: Vec<FillRecord>,
    stats: SceneStats,
    active: Vec<String>,
    overflow: bool,
}

impl<'a> Builder<'a> {
    fn new(doc: &'a Doc, opt: &'a SceneOptions) -> Self {
        let diag = rough_diag(doc);
        let tol = opt.tolerance.unwrap_or_else(|| {
            if opt.adaptive {
                (diag / 2000.0).max(1e-6)
            } else {
                0.5
            }
        });
        let dash_scale = if opt.adaptive {
            (diag / 2000.0).max(1.0)
        } else {
            1.0
        };
        Self {
            doc,
            opt,
            tol,
            dash_scale,
            diag,
            segs: Vec::new(),
            texts: Vec::new(),
            fills: Vec::new(),
            stats: SceneStats::default(),
            active: Vec::new(),
            overflow: false,
        }
    }

    // ------------------------------------------------------------------
    // 颜色 / 线型 / 线宽
    // ------------------------------------------------------------------

    fn eff_layer<'e>(&self, entity: &'e Entity, ctx: &'e Ctx) -> &'e str {
        if entity.common.layer.eq_ignore_ascii_case("0") {
            &ctx.layer
        } else {
            &entity.common.layer
        }
    }

    fn layer_color(&self, name: &str) -> u32 {
        match self.doc.layer(name) {
            Some(layer) => {
                if let Some(rgb) = layer.true_color {
                    aci::true_color_argb(rgb)
                } else {
                    let index = layer.color.unsigned_abs().min(255) as u16;
                    aci::aci_argb(index).unwrap_or(aci::WHITE)
                }
            }
            None => aci::WHITE,
        }
    }

    fn entity_color(&self, entity: &Entity, ctx: &Ctx) -> u32 {
        match entity.common.color {
            ColorSpec::True(rgb) => aci::true_color_argb(rgb),
            ColorSpec::Aci(0) | ColorSpec::ByBlock => {
                ctx.insert_color.unwrap_or(aci::WHITE)
            }
            ColorSpec::Aci(n) => aci::aci_argb(n).unwrap_or(aci::WHITE),
            ColorSpec::ByLayer => self.layer_color(self.eff_layer(entity, ctx)),
        }
    }

    /// LTYPE 图案（已乘 48/$LTSCALE 与自适应比例）。
    fn pattern_for(&self, entity: &Entity, ctx: &Ctx) -> Option<Vec<f64>> {
        if !self.opt.dash {
            return None;
        }
        let name = match entity.common.linetype.trim().to_ascii_uppercase().as_str() {
            "" | "BYLAYER" => self
                .doc
                .layer(self.eff_layer(entity, ctx))
                .map(|l| l.linetype.to_ascii_uppercase())
                .unwrap_or_default(),
            "BYBLOCK" => return None,
            other => other.to_string(),
        };
        if name.is_empty() || name == "CONTINUOUS" {
            return None;
        }
        let mut pattern = match self.doc.linetype(&name) {
            Some(ltype) if !ltype.pattern.is_empty() => ltype.pattern.clone(),
            _ => dwg_rs::linetypes::pattern_for_name(&name)?,
        };
        if pattern.is_empty() || pattern.iter().all(|v| v.abs() < 1e-12) {
            return None;
        }
        let scale = entity
            .common
            .ltscale
            .or(self.doc.ltscale)
            .unwrap_or(1.0)
            * self.dash_scale;
        if !(scale > 0.0) {
            return None;
        }
        for v in &mut pattern {
            *v *= scale;
        }
        Some(pattern)
    }

    fn entity_width(&self, entity: &Entity, ctx: &Ctx) -> f32 {
        let mut lw = entity.common.lineweight.unwrap_or(-1);
        if lw == -1 {
            lw = self
                .doc
                .layer(self.eff_layer(entity, ctx))
                .and_then(|l| l.lineweight)
                .unwrap_or(-1);
        }
        match lw {
            v if v > 0 => (v as f64 / 100.0) as f32,
            -2 | -3 => 0.0,
            _ => 0.25,
        }
    }

    // ------------------------------------------------------------------
    // 实体分发
    // ------------------------------------------------------------------

    fn emit(&mut self, entity: &Entity, ctx: &Ctx, xf: &Xform, depth: usize) {
        if self.overflow {
            return;
        }
        if self.stats.segments + self.stats.texts + self.stats.fills >= self.opt.budget {
            self.overflow = true;
            self.stats.truncated = true;
            return;
        }
        if entity.common.invisible {
            self.stats.skipped += 1;
            return;
        }
        self.stats.expanded_entities += 1;
        *self
            .stats
            .kinds
            .entry(entity.geom.kind().to_string())
            .or_default() += 1;
        let color = self.entity_color(entity, ctx);
        let width = self.entity_width(entity, ctx);
        match &entity.geom {
            Geom::Line { p0, p1 } => {
                let pattern = self.pattern_for(entity, ctx);
                let a = xf.apply(*p0);
                let b = xf.apply(*p1);
                self.line(a, b, color, width, pattern.as_deref());
            }
            Geom::Circle { center, radius } => {
                let pattern = self.pattern_for(entity, ctx);
                self.arc(*center, *radius, 0.0, 360.0, color, width, xf, pattern.as_deref());
            }
            Geom::Arc {
                center,
                radius,
                start_deg,
                end_deg,
            } => {
                let pattern = self.pattern_for(entity, ctx);
                self.arc(
                    *center,
                    *radius,
                    *start_deg,
                    *end_deg,
                    color,
                    width,
                    xf,
                    pattern.as_deref(),
                );
            }
            Geom::LwPolyline {
                vertices,
                closed,
                elevation,
                const_width,
            } => {
                let pattern = self.pattern_for(entity, ctx);
                let w = if *const_width > 0.0 {
                    (*const_width * xf.scale()) as f32
                } else {
                    width
                };
                self.polyline(vertices, *closed, *elevation, color, w, xf, pattern.as_deref());
            }
            Geom::Polyline {
                vertices, closed, ..
            } => {
                let pattern = self.pattern_for(entity, ctx);
                self.polyline(vertices, *closed, 0.0, color, width, xf, pattern.as_deref());
            }
            Geom::Text(text) => {
                self.emit_text(text, color, xf);
            }
            Geom::MText(mtext_ent) => {
                self.emit_mtext(mtext_ent, color, xf);
            }
            Geom::Hatch(hatch) => {
                self.emit_hatch(hatch, color, xf);
            }
            Geom::Insert(insert) => {
                self.emit_insert(insert, entity, ctx, xf, depth);
            }
            Geom::Point { p } => {
                let center = xf.apply(*p);
                let half = (self.diag * 0.0025).max(self.tol * 2.0);
                self.line(
                    [center[0] - half, center[1]],
                    [center[0] + half, center[1]],
                    color,
                    width,
                    None,
                );
                self.line(
                    [center[0], center[1] - half],
                    [center[0], center[1] + half],
                    color,
                    width,
                    None,
                );
            }
            Geom::Solid { points } => {
                let pts: Vec<[f32; 2]> = points
                    .iter()
                    .map(|p| {
                        let q = xf.apply(*p);
                        [q[0] as f32, q[1] as f32]
                    })
                    .collect();
                self.push_fill(vec![pts], color, 0, 0.0, 0.0);
            }
        }
    }

    // ------------------------------------------------------------------
    // 段
    // ------------------------------------------------------------------

    fn push_seg(&mut self, a: [f64; 2], b: [f64; 2], color: u32, width: f32) {
        if self.overflow
            || !(a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite())
        {
            return;
        }
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        if dx * dx + dy * dy < 1e-20 {
            return;
        }
        self.segs.push(Segment {
            x0: a[0] as f32,
            y0: a[1] as f32,
            x1: b[0] as f32,
            y1: b[1] as f32,
            color,
            width,
        });
        self.stats.segments = self.segs.len();
    }

    fn line(
        &mut self,
        a: [f64; 2],
        b: [f64; 2],
        color: u32,
        width: f32,
        pattern: Option<&[f64]>,
    ) {
        match pattern {
            Some(pattern) if self.opt.dash => self.dashed(a, b, color, width, pattern),
            _ => self.push_seg(a, b, color, width),
        }
    }

    /// 按 LTYPE 图案切线段；偶数元素画、奇数元素空。
    fn dashed(&mut self, a: [f64; 2], b: [f64; 2], color: u32, width: f32, pattern: &[f64]) {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = (dx * dx + dy * dy).sqrt();
        if !len.is_finite() || len <= 1e-12 || pattern.is_empty() {
            return;
        }
        let ux = dx / len;
        let uy = dy / len;
        let mut t = 0.0f64;
        let mut index = 0usize;
        let mut guard = 0usize;
        while t < len && guard < 100_000 && !self.overflow {
            guard += 1;
            let elem = pattern[index % pattern.len()].abs();
            let draw = index % 2 == 0;
            if elem > 1e-12 {
                let end = (t + elem).min(len);
                if draw && end > t {
                    let p0 = [a[0] + ux * t, a[1] + uy * t];
                    let p1 = [a[0] + ux * end, a[1] + uy * end];
                    self.push_seg(p0, p1, color, width);
                }
                t = end;
            } else if draw {
                // 点（0 长度元素）：画一个极小段，保证 DOT 线型可见。
                let d = (len * 0.002).min(1e-3);
                let p0 = [a[0] + ux * t, a[1] + uy * t];
                let p1 = [a[0] + ux * (t + d).min(len), a[1] + uy * (t + d).min(len)];
                self.push_seg(p0, p1, color, width);
                t += d;
            }
            index += 1;
            // 所有元素都是 0 时避免死循环。
            if index > pattern.len() * 1_000_000 {
                break;
            }
        }
    }

    /// 圆弧/整圆细分：弦高容差 + 单步 ≤1° + 单曲线 ≤4096 段。
    #[allow(clippy::too_many_arguments)]
    fn arc(
        &mut self,
        center: [f64; 2],
        radius: f64,
        start_deg: f64,
        end_deg: f64,
        color: u32,
        width: f32,
        xf: &Xform,
        pattern: Option<&[f64]>,
    ) {
        if !(radius > 0.0) || !radius.is_finite() {
            return;
        }
        let mut sweep_deg = end_deg - start_deg;
        if sweep_deg <= 0.0 {
            sweep_deg += 360.0;
        }
        if sweep_deg.abs() < 1e-9 {
            sweep_deg = 360.0;
        }
        let step = angle_step_deg(radius, self.tol).min(1.0);
        let n = ((sweep_deg / step).ceil() as usize).clamp(2, 4096);
        let start = start_deg.to_radians();
        let step_rad = sweep_deg.to_radians() / n as f64;
        let mut prev = xf.apply([
            center[0] + radius * start.cos(),
            center[1] + radius * start.sin(),
        ]);
        for i in 1..=n {
            let ang = start + step_rad * i as f64;
            let p = xf.apply([center[0] + radius * ang.cos(), center[1] + radius * ang.sin()]);
            self.line(prev, p, color, width, pattern);
            prev = p;
        }
    }

    fn polyline(
        &mut self,
        vertices: &[Vertex],
        closed: bool,
        elevation: f64,
        color: u32,
        width: f32,
        xf: &Xform,
        pattern: Option<&[f64]>,
    ) {
        if vertices.len() < 2 {
            return;
        }
        let segments = if closed {
            vertices.len()
        } else {
            vertices.len() - 1
        };
        for i in 0..segments {
            if self.overflow {
                return;
            }
            let a = vertices[i];
            let b = vertices[(i + 1) % vertices.len()];
            let pa = [a.p[0], a.p[1] + elevation];
            let pb = [b.p[0], b.p[1] + elevation];
            if a.bulge.abs() < 1e-12 {
                let wa = xf.apply(pa);
                let wb = xf.apply(pb);
                self.line(wa, wb, color, width, pattern);
                continue;
            }
            let local = bulge_points(pa, pb, a.bulge, self.tol);
            if local.len() < 2 {
                continue;
            }
            let mut prev = xf.apply(local[0]);
            for p in &local[1..] {
                let cur = xf.apply(*p);
                self.line(prev, cur, color, width, pattern);
                prev = cur;
            }
        }
    }

    // ------------------------------------------------------------------
    // 文本
    // ------------------------------------------------------------------

    fn emit_text(&mut self, text: &TextEnt, color: u32, xf: &Xform) {
        if text.text.trim().is_empty() || !(text.height > 0.0) {
            self.stats.skipped += 1;
            return;
        }
        // 72=1/2 用第二对齐点；73≠0 也用第二点。ALIGNED/FITTED 的 10/11 是起止点。
        let h_align = text.h_align;
        let v_align = text.v_align;
        let mut angle_deg = text.rotation_deg;
        let anchor = match h_align {
            3 | 5 => text.pos,
            4 => text
                .align_pos
                .map(|p| [(p[0] + text.pos[0]) / 2.0, (p[1] + text.pos[1]) / 2.0])
                .unwrap_or(text.pos),
            _ => {
                if h_align != 0 && text.align_pos.is_some() {
                    text.align_pos.unwrap()
                } else if v_align != 0 && text.align_pos.is_some() {
                    text.align_pos.unwrap()
                } else {
                    text.pos
                }
            }
        };
        if matches!(h_align, 3 | 4 | 5) {
            if let Some(p2) = text.align_pos {
                let dx = p2[0] - text.pos[0];
                let dy = p2[1] - text.pos[1];
                if dx.hypot(dy) > 1e-12 {
                    angle_deg = dy.atan2(dx).to_degrees();
                }
            }
        }
        let char_w = estimate_width(&text.text, text.height, text.width_factor);
        let anchor_kind = match h_align {
            1 | 4 => 1u8,
            2 => 2u8,
            _ => 0u8,
        };
        // 水平对齐由 `.cads` 消费端按 anchor 处理（预览按实际排版的 line_w 居中/右对齐），
        // 这里只把 73 的垂直锚点换算到首行基线。

        // 72=4（MIDDLE）在垂直方向也居中（DXF 规定 73=0 时仍按中间对齐）。
        let y_off = match v_align {
            2 => -text.height / 2.0,
            3 => -text.height,
            _ if h_align == 4 => -text.height / 2.0,
            _ => 0.0,
        };
        let rot = angle_deg.to_radians();
        let (sin, cos) = rot.sin_cos();
        let base = [anchor[0] - y_off * sin, anchor[1] + y_off * cos];
        self.push_text(
            text.text.clone(),
            base,
            text.height,
            char_w,
            rot,
            anchor_kind,
            color,
            xf,
        );
    }

    fn emit_mtext(&mut self, mtext_ent: &MTextEnt, color: u32, xf: &Xform) {
        let raw = mtext::unformat(&mtext_ent.text);
        if raw.trim().is_empty() || !(mtext_ent.height > 0.0) {
            self.stats.skipped += 1;
            return;
        }
        let h = mtext_ent.height;
        // MTEXT 的 41 是参考宽度：按比例字宽粗略折行，避免长段落超出栏宽。
        let text = if mtext_ent.width > 0.0 {
            wrap_words(&raw, h, mtext_ent.width)
        } else {
            raw
        };
        let lines = text.lines().count().max(1) as f64;
        let row_h = h * 1.25 * mtext_ent.line_spacing_factor.max(0.1);
        let total_h = row_h * (lines - 1.0) + h;
        let attachment = if (1..=9).contains(&mtext_ent.attachment) {
            mtext_ent.attachment
        } else {
            1
        };
        let column = (attachment - 1) % 3;
        let row = (attachment - 1) / 3;
        // 水平对齐交给消费端的 anchor（预览按实际排版宽度处理）。
        // 首行基线相对附着点：top → -h；middle/bottom 由整块高度推。
        let y_off = match row {
            0 => -h,
            1 => total_h / 2.0 - h,
            _ => total_h - h,
        };
        let rot = mtext_ent.rotation_deg.to_radians();
        let (sin, cos) = rot.sin_cos();
        let base = [
            mtext_ent.pos[0] - y_off * sin,
            mtext_ent.pos[1] + y_off * cos,
        ];
        let anchor_kind = match column {
            1 => 1u8,
            2 => 2u8,
            _ => 0u8,
        };
        let width = estimate_width(&text, h, 1.0);
        self.push_text(text, base, h, width, rot, anchor_kind, color, xf);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_text(
        &mut self,
        text: String,
        local_pos: [f64; 2],
        height: f64,
        width: f64,
        local_rot: f64,
        anchor: u8,
        color: u32,
        xf: &Xform,
    ) {
        let world = xf.apply(local_pos);
        let dir = [
            local_pos[0] + local_rot.cos(),
            local_pos[1] + local_rot.sin(),
        ];
        let world_dir = xf.apply(dir);
        let rot = (world_dir[1] - world[1]).atan2(world_dir[0] - world[0]);
        let h = height * xf.scale();
        let w = width * xf.scale();
        if !(h > 0.0) || !h.is_finite() || !w.is_finite() {
            self.stats.skipped += 1;
            return;
        }
        self.texts.push(TextRecord {
            x: world[0] as f32,
            y: world[1] as f32,
            h: h as f32,
            w: w as f32,
            rot: rot as f32,
            color,
            anchor,
            text,
        });
        self.stats.texts = self.texts.len();
    }

    // ------------------------------------------------------------------
    // 填充（HATCH / SOLID）
    // ------------------------------------------------------------------

    fn push_fill(
        &mut self,
        rings: Vec<Vec<[f32; 2]>>,
        color: u32,
        alpha: u8,
        angle: f32,
        spacing: f32,
    ) {
        if self.overflow || rings.iter().all(|ring| ring.len() < 3) {
            return;
        }
        self.fills.push(FillRecord {
            color,
            alpha,
            mask: 0,
            angle,
            spacing,
            rings,
        });
        self.stats.fills = self.fills.len();
    }

    /// 一条 HATCH 输出一条多环记录：全部边界路径作为环，渲染端按 even-odd 判定
    /// 填充/挖孔（嵌套边界即孔，参考渲染同口径）。
    fn emit_hatch(&mut self, hatch: &HatchEnt, color: u32, xf: &Xform) {
        let alpha = if hatch.solid { 0 } else { self.opt.hatch_alpha };
        let angle = if hatch.solid {
            0.0
        } else {
            hatch.pattern_angle_deg.to_radians() as f32
        };
        let spacing = if hatch.solid {
            0.0
        } else {
            hatch
                .pattern_spacing
                .map(|s| (s * hatch.pattern_scale * xf.scale()) as f32)
                .unwrap_or(0.0)
        };
        let mut rings: Vec<Vec<[f32; 2]>> = Vec::with_capacity(hatch.paths.len());
        for path in &hatch.paths {
            if self.overflow {
                return;
            }
            let local = self.hatch_path_points(path);
            if local.len() < 3 {
                continue;
            }
            let mut pts: Vec<[f32; 2]> = Vec::with_capacity(local.len());
            for p in local {
                let q = xf.apply(p);
                if !(q[0].is_finite() && q[1].is_finite()) {
                    continue;
                }
                let qf = [q[0] as f32, q[1] as f32];
                if pts.last().is_none_or(|prev| {
                    (prev[0] - qf[0]).abs() > 1e-9 || (prev[1] - qf[1]).abs() > 1e-9
                }) {
                    pts.push(qf);
                }
            }
            if pts.len() > 1 && pts.first() == pts.last() {
                pts.pop();
            }
            if pts.len() < 3 {
                continue;
            }
            rings.push(pts);
        }
        if rings.is_empty() {
            return;
        }
        self.stats.hatch_fills += 1;
        self.push_fill(rings, color, alpha, angle, spacing);
    }

    /// HATCH 边界路径 → 本地坐标点列（弧/椭圆/样条已离散）。
    fn hatch_path_points(&self, path: &HatchPath) -> Vec<[f64; 2]> {
        let mut points = Vec::new();
        if path.is_polyline {
            let n = path.vertices.len();
            if n == 0 {
                return points;
            }
            points.push(path.vertices[0].p);
            let segments = if path.closed { n } else { n.saturating_sub(1) };
            for i in 0..segments {
                let a = path.vertices[i];
                let b = path.vertices[(i + 1) % n];
                if a.bulge.abs() < 1e-12 {
                    points.push(b.p);
                } else {
                    let arc = bulge_points(a.p, b.p, a.bulge, self.tol);
                    points.extend_from_slice(&arc[1..]);
                }
            }
            if path.closed {
                if let Some(last) = points.last() {
                    if (last[0] - points[0][0]).abs() < 1e-9
                        && (last[1] - points[0][1]).abs() < 1e-9
                    {
                        points.pop();
                    }
                }
            }
            return points;
        }
        for edge in &path.edges {
            match edge {
                HatchEdge::Line { a, b } => {
                    if points.is_empty() {
                        points.push(*a);
                    }
                    points.push(*b);
                }
                HatchEdge::Arc {
                    center,
                    radius,
                    start_deg,
                    end_deg,
                    ccw,
                } => {
                    if !(*radius > 0.0) {
                        continue;
                    }
                    let mut sweep = end_deg - start_deg;
                    if *ccw {
                        if sweep <= 0.0 {
                            sweep += 360.0;
                        }
                    } else if sweep >= 0.0 {
                        sweep -= 360.0;
                    }
                    let step = angle_step_deg(*radius, self.tol).abs().min(1.0);
                    let n = ((sweep.abs() / step).ceil() as usize).clamp(2, 4096);
                    let mut p = [center[0] + radius * start_deg.to_radians().cos(),
                                 center[1] + radius * start_deg.to_radians().sin()];
                    if points.is_empty() {
                        points.push(p);
                    }
                    for i in 1..=n {
                        let ang = (start_deg + sweep * i as f64 / n as f64).to_radians();
                        p = [center[0] + radius * ang.cos(), center[1] + radius * ang.sin()];
                        points.push(p);
                    }
                }
                HatchEdge::Ellipse {
                    center,
                    major,
                    ratio,
                    start_deg,
                    end_deg,
                    ccw,
                } => {
                    let vx = major[0];
                    let vy = major[1];
                    let minor = [-vy * ratio, vx * ratio];
                    let mut sweep = end_deg - start_deg;
                    if *ccw {
                        if sweep <= 0.0 {
                            sweep += 360.0;
                        }
                    } else if sweep >= 0.0 {
                        sweep -= 360.0;
                    }
                    let max_r = vx.hypot(vy).max(1e-9);
                    let step = angle_step_deg(max_r, self.tol).abs().min(1.0);
                    let n = ((sweep.abs() / step).ceil() as usize).clamp(2, 4096);
                    for i in 0..=n {
                        let ang = (start_deg + sweep * i as f64 / n as f64).to_radians();
                        let (s, c) = ang.sin_cos();
                        points.push([
                            center[0] + vx * c + minor[0] * s,
                            center[1] + vy * c + minor[1] * s,
                        ]);
                    }
                }
                HatchEdge::Spline { control, fit } => {
                    let source = if fit.len() >= 2 { fit } else { control };
                    if source.len() >= 2 {
                        if points.last() != source.first() {
                            points.push(source[0]);
                        }
                        points.extend_from_slice(&source[1..]);
                    }
                }
            }
        }
        points
    }

    // ------------------------------------------------------------------
    // 块实例
    // ------------------------------------------------------------------

    fn emit_insert(
        &mut self,
        insert: &InsertEnt,
        entity: &Entity,
        ctx: &Ctx,
        parent: &Xform,
        depth: usize,
    ) {
        self.stats.inserts += 1;
        let Some(block) = self.doc.block(&insert.name) else {
            self.stats.insert_missing += 1;
            return;
        };
        let key = block.name.to_ascii_uppercase();
        if depth >= self.opt.max_depth {
            self.stats.depth_limited += 1;
            return;
        }
        if self.active.iter().any(|a| a == &key) {
            self.stats.insert_cycles += 1;
            return;
        }
        let insert_color = self.entity_color(entity, ctx);
        let child_layer = if entity.common.layer.eq_ignore_ascii_case("0") {
            ctx.layer.clone()
        } else {
            entity.common.layer.clone()
        };
        let child_ctx = Ctx {
            layer: child_layer,
            insert_color: Some(insert_color),
        };
        self.active.push(key);
        let columns = insert.columns.max(1);
        let rows = insert.rows.max(1);
        let (sin, cos) = insert.rotation_deg.to_radians().sin_cos();
        let attrib_ctx = Ctx {
            layer: ctx.layer.clone(),
            insert_color: Some(insert_color),
        };
        'grid: for row in 0..rows {
            for col in 0..columns {
                if self.overflow {
                    break 'grid;
                }
                let local = Xform::from_insert(insert, block.base, col, row);
                let xf = parent.compose(&local);
                for child in &block.entities {
                    self.emit(child, &child_ctx, &xf, depth + 1);
                    if self.overflow {
                        break 'grid;
                    }
                }
                // ATTRIB 的 10/20 已是 WCS，只需叠加 MINSERT 的阵列偏移
                // （与参考实现一致：每个阵列单元重复一次属性文本）。
                if columns > 1 || rows > 1 {
                    let off_x = col as f64 * insert.column_spacing;
                    let off_y = row as f64 * insert.row_spacing;
                    let shift = Xform {
                        tx: cos * off_x - sin * off_y,
                        ty: sin * off_x + cos * off_y,
                        ..Xform::IDENTITY
                    };
                    let axf = parent.compose(&shift);
                    for attrib in &insert.attribs {
                        self.emit(attrib, &attrib_ctx, &axf, depth + 1);
                    }
                }
            }
        }
        self.active.pop();
        // 普通 INSERT（1x1）：ATTRIB 已按 WCS 定位，用父变换即可。
        if columns == 1 && rows == 1 {
            for attrib in &insert.attribs {
                self.emit(attrib, &attrib_ctx, parent, depth + 1);
            }
        }
    }
}

// ----------------------------------------------------------------------
// 几何小工具
// ----------------------------------------------------------------------

/// 弦高容差 → 单步角度（度）。`tol >= r` 时退化为 30°。
fn angle_step_deg(radius: f64, tol: f64) -> f64 {
    if !(radius > 0.0) || !radius.is_finite() {
        return 1.0;
    }
    if tol <= 0.0 {
        return 0.001;
    }
    if tol >= radius {
        return 30.0;
    }
    (2.0 * (1.0 - tol / radius).acos()).to_degrees().clamp(0.0001, 30.0)
}

/// 一条 bulge 段的离散点（含首尾），`b` 点可能与 `a` 重合（闭合段）。
fn bulge_points(a: [f64; 2], b: [f64; 2], bulge: f64, tol: f64) -> Vec<[f64; 2]> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let chord = dx.hypot(dy);
    if chord < 1e-12 || bulge.abs() < 1e-12 {
        return vec![a, b];
    }
    let theta = 4.0 * bulge.atan();
    let radius = chord / (2.0 * (theta / 2.0).sin().abs());
    let mid = [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0];
    // 单位法向（左侧）
    let ux = dx / chord;
    let uy = dy / chord;
    let perp = [-uy, ux];
    let d = (chord / 2.0) / (theta / 2.0).tan();
    let center = [mid[0] + perp[0] * d, mid[1] + perp[1] * d];
    let start = (a[1] - center[1]).atan2(a[0] - center[0]);
    let step = angle_step_deg(radius, tol).abs().to_radians().min(1.0f64.to_radians());
    let n = ((theta.abs() / step).ceil() as usize).clamp(2, 4096);
    let mut points = Vec::with_capacity(n + 1);
    for i in 0..=n {
        let ang = start + theta * i as f64 / n as f64;
        points.push([
            center[0] + radius * ang.cos(),
            center[1] + radius * ang.sin(),
        ]);
    }
    points
}

/// 按估算字宽贪心折行（保留已有的显式换行）。
fn wrap_words(text: &str, height: f64, max_width: f64) -> String {
    let per_char = (height * 0.6).max(1e-9);
    let max_chars = (max_width / per_char).floor().max(1.0) as usize;
    let mut out = String::with_capacity(text.len() + 8);
    for (pi, para) in text.split('\n').enumerate() {
        if pi > 0 {
            out.push('\n');
        }
        let mut line_chars = 0usize;
        let mut line_nonempty = false;
        for (wi, word) in para.split(' ').enumerate() {
            let wlen = word.chars().count();
            if wlen == 0 {
                if line_nonempty {
                    out.push(' ');
                    line_chars += 1;
                }
                continue;
            }
            let sep = usize::from(wi > 0 && line_nonempty);
            if line_nonempty && line_chars + sep + wlen > max_chars {
                out.push('\n');
                line_chars = 0;
            } else if sep == 1 {
                out.push(' ');
                line_chars += 1;
            }
            out.push_str(word);
            line_chars += wlen;
            line_nonempty = true;
        }
    }
    out
}

/// 文本的近似世界宽度（预览只把 `w` 用于视口剔除，不必精确）。
fn estimate_width(text: &str, height: f64, width_factor: f64) -> f64 {
    let longest = text
        .lines()
        .map(|line| line.chars().count())
        .max()
        .unwrap_or(1)
        .max(1) as f64;
    height * 0.6 * longest * width_factor.max(0.01)
}

/// 文本记录的四角（含多行向下的额外高度），用于算 bbox。
fn text_corners(t: &TextRecord) -> Vec<(f64, f64)> {
    let w = t.w as f64;
    let h = t.h as f64;
    let x0 = match t.anchor {
        1 => -w / 2.0,
        2 => -w,
        _ => 0.0,
    };
    let lines = t.text.lines().count().max(1) as f64;
    let bottom = -(lines - 1.0) * h * 1.25;
    let (sin, cos) = (t.rot as f64).sin_cos();
    let (px, py) = (t.x as f64, t.y as f64);
    [(x0, bottom), (x0 + w, bottom), (x0 + w, h), (x0, h)]
        .into_iter()
        .map(|(x, y)| (px + x * cos - y * sin, py + x * sin + y * cos))
        .collect()
}

/// 图纸大致对角线：优先 header 的 $EXTMIN/$EXTMAX（跳过滤 ±1e20 哨兵），
/// 否则扫一遍顶层实体坐标。
fn rough_diag(doc: &Doc) -> f64 {
    if let Some((min, max)) = doc.header_bounds() {
        let d = ((max[0] - min[0]).powi(2) + (max[1] - min[1]).powi(2)).sqrt();
        if d.is_finite() && d > 1e-9 {
            return d;
        }
    }
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    let mut add = |p: [f64; 2]| {
        if p[0].is_finite() && p[1].is_finite() {
            min[0] = min[0].min(p[0]);
            min[1] = min[1].min(p[1]);
            max[0] = max[0].max(p[0]);
            max[1] = max[1].max(p[1]);
        }
    };
    for e in &doc.entities {
        match &e.geom {
            Geom::Line { p0, p1 } => {
                add(*p0);
                add(*p1);
            }
            Geom::Circle { center, radius } | Geom::Arc { center, radius, .. } => {
                add(*center);
                add([center[0] + radius, center[1] + radius]);
            }
            Geom::LwPolyline { vertices, .. } | Geom::Polyline { vertices, .. } => {
                for v in vertices {
                    add(v.p);
                }
            }
            Geom::Text(t) => add(t.pos),
            Geom::MText(t) => add(t.pos),
            Geom::Insert(i) => add(i.pos),
            Geom::Point { p } => add(*p),
            Geom::Solid { points } => {
                for p in points {
                    add(*p);
                }
            }
            Geom::Hatch(h) => {
                for path in &h.paths {
                    for v in &path.vertices {
                        add(v.p);
                    }
                    for edge in &path.edges {
                        match edge {
                            HatchEdge::Line { a, b } => {
                                add(*a);
                                add(*b);
                            }
                            HatchEdge::Arc { center, radius, .. } => {
                                add(*center);
                                add([center[0] + radius, center[1] + radius]);
                            }
                            HatchEdge::Ellipse { center, major, .. } => {
                                add(*center);
                                add([center[0] + major[0], center[1] + major[1]]);
                            }
                            HatchEdge::Spline { control, fit } => {
                                for p in control.iter().chain(fit.iter()) {
                                    add(*p);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    if min[0].is_finite() && max[0].is_finite() {
        let d = ((max[0] - min[0]).powi(2) + (max[1] - min[1]).powi(2)).sqrt();
        if d.is_finite() && d > 1e-9 {
            return d;
        }
    }
    1.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Common, Geom, Layer, TextEnt, Vertex};

    fn doc_with(entities: Vec<Entity>) -> Doc {
        Doc {
            entities,
            ..Doc::default()
        }
    }

    fn line(p0: [f64; 2], p1: [f64; 2], color: ColorSpec, layer: &str) -> Entity {
        Entity {
            common: Common {
                layer: layer.into(),
                color,
                ..Common::default()
            },
            geom: Geom::Line { p0, p1 },
        }
    }

    fn scene(doc: &Doc) -> BuiltScene {
        build_scene(doc, &SceneOptions::default())
    }

    #[test]
    fn line_and_bounds() {
        let doc = doc_with(vec![line(
            [0.0, 0.0],
            [10.0, 5.0],
            ColorSpec::Aci(1),
            "0",
        )]);
        let s = scene(&doc);
        assert_eq!(s.segments.len(), 1);
        assert_eq!(s.segments[0].color, 0xffff_0000);
        let b = s.bounds().unwrap();
        assert_eq!((b.min_x, b.min_y, b.max_x, b.max_y), (0.0, 0.0, 10.0, 5.0));
    }

    #[test]
    fn bylayer_and_truecolor() {
        let mut doc = doc_with(vec![
            line([0.0, 0.0], [1.0, 0.0], ColorSpec::ByLayer, "BLUE"),
            line([0.0, 0.0], [1.0, 0.0], ColorSpec::True(0x12_3456), "0"),
        ]);
        doc.layers.insert(
            "BLUE".into(),
            Layer {
                name: "Blue".into(),
                color: 170,
                ..Layer::default()
            },
        );
        let s = scene(&doc);
        assert_eq!(s.segments[0].color, 0xff00_00ff);
        assert_eq!(s.segments[1].color, 0xff12_3456);
    }

    #[test]
    fn byblock_inherits_insert_color() {
        let mut doc = Doc::default();
        let mut block_entities = vec![line(
            [0.0, 0.0],
            [1.0, 0.0],
            ColorSpec::ByBlock,
            "0",
        )];
        block_entities.push(line([0.0, 0.0], [0.0, 1.0], ColorSpec::ByLayer, "0"));
        doc.blocks.insert(
            "B1".into(),
            Block {
                name: "B1".into(),
                entities: block_entities,
                ..Block::default()
            },
        );
        doc.entities.push(Entity {
            common: Common {
                layer: "RED".into(),
                color: ColorSpec::Aci(3),
                ..Common::default()
            },
            geom: Geom::Insert(InsertEnt {
                name: "B1".into(),
                pos: [5.0, 5.0],
                ..InsertEnt::default()
            }),
        });
        doc.layers.insert(
            "RED".into(),
            Layer {
                name: "RED".into(),
                color: 1,
                ..Layer::default()
            },
        );
        let s = scene(&doc);
        assert_eq!(s.segments.len(), 2);
        // BYBLOCK → INSERT 的 62=3（绿）
        assert_eq!(s.segments[0].color, 0xff00_ff00);
        // BYLAYER（块内 0 层）→ INSERT 的 RED 图层
        assert_eq!(s.segments[1].color, 0xffff_0000);
        assert_eq!(s.stats.inserts, 1);
        assert_eq!(s.stats.expanded_entities, 3);
    }

    #[test]
    fn insert_transform_scale_rotate() {
        let mut doc = Doc::default();
        doc.blocks.insert(
            "B".into(),
            Block {
                name: "B".into(),
                entities: vec![line([0.0, 0.0], [1.0, 0.0], ColorSpec::Aci(1), "0")],
                ..Block::default()
            },
        );
        doc.entities.push(Entity {
            common: Common::default(),
            geom: Geom::Insert(InsertEnt {
                name: "B".into(),
                pos: [10.0, 20.0],
                scale: [2.0, 3.0, 1.0],
                rotation_deg: 90.0,
                ..InsertEnt::default()
            }),
        });
        let s = scene(&doc);
        let seg = &s.segments[0];
        // 块内 (0,0)->(1,0)；缩放(2,3)后 (2,0)->(0,2)；旋转 90° 后 (0,2)->(-2,0)
        // 块内 (1,0) → 缩放 (2,0) → 旋转 90° (0,2) → 平移 (10,22)
        assert!((seg.x0 - 10.0).abs() < 1e-5);
        assert!((seg.y0 - 20.0).abs() < 1e-5);
        assert!((seg.x1 - 10.0).abs() < 1e-5);
        assert!((seg.y1 - 22.0).abs() < 1e-5);
    }

    #[test]
    fn insert_cycle_detected() {
        let mut doc = Doc::default();
        doc.blocks.insert(
            "A".into(),
            Block {
                name: "A".into(),
                entities: vec![Entity {
                    common: Common::default(),
                    geom: Geom::Insert(InsertEnt {
                        name: "A".into(),
                        ..InsertEnt::default()
                    }),
                }],
                ..Block::default()
            },
        );
        doc.entities.push(Entity {
            common: Common::default(),
            geom: Geom::Insert(InsertEnt {
                name: "A".into(),
                ..InsertEnt::default()
            }),
        });
        let s = scene(&doc);
        assert_eq!(s.stats.insert_cycles, 1);
        assert_eq!(s.segments.len(), 0);
    }

    #[test]
    fn circle_tessellation_respects_tolerance() {
        let doc = doc_with(vec![Entity {
            common: Common::default(),
            geom: Geom::Circle {
                center: [0.0, 0.0],
                radius: 10.0,
            },
        }]);
        let s = build_scene(
            &doc,
            &SceneOptions {
                tolerance: Some(0.01),
                ..SceneOptions::default()
            },
        );
        // 步长远小于 1°，段数应明显多于 360 的 1/4（这里验证 > 90）。
        assert!(s.segments.len() > 90, "segments = {}", s.segments.len());
        let b = s.bounds().unwrap();
        assert!((b.min_x + 10.0).abs() < 0.1);
        assert!((b.max_x - 10.0).abs() < 0.1);
    }

    #[test]
    fn closed_polyline_has_closing_segment() {
        let doc = doc_with(vec![Entity {
            common: Common::default(),
            geom: Geom::LwPolyline {
                vertices: vec![
                    Vertex {
                        p: [0.0, 0.0],
                        bulge: 0.0,
                    },
                    Vertex {
                        p: [10.0, 0.0],
                        bulge: 0.0,
                    },
                    Vertex {
                        p: [10.0, 10.0],
                        bulge: 0.0,
                    },
                ],
                closed: true,
                elevation: 0.0,
                const_width: 0.0,
            },
        }]);
        let s = scene(&doc);
        assert_eq!(s.segments.len(), 3);
    }

    #[test]
    fn bulge_quarter_circle() {
        // 从 (0,0) 到 (1,0)、bulge=tan(90°/4)，圆弧向左上鼓（参考实现同口径）。
        let pts = bulge_points([0.0, 0.0], [1.0, 0.0], (45.0f64).to_radians().tan(), 1e-3);
        assert!(pts.len() > 2);
        let max_y = pts.iter().fold(f64::NEG_INFINITY, |m, p| m.max(p[1]));
        let min_y = pts.iter().fold(f64::INFINITY, |m, p| m.min(p[1]));
        assert!(max_y > 0.2 || min_y < -0.2);
        assert!((pts[0][0]).abs() < 1e-9 && (pts[0][1]).abs() < 1e-9);
        let last = pts.last().unwrap();
        assert!((last[0] - 1.0).abs() < 1e-9 && (last[1]).abs() < 1e-9);
    }

    #[test]
    fn wrap_words_breaks_at_width() {
        let s = wrap_words("line 1 line 2 line 3", 2.5, 4.5);
        assert!(s.contains('\n'), "{s:?}");
    }

    #[test]
    fn wrap_words_keeps_explicit_newlines() {
        let s = wrap_words("a\nb", 2.5, 100.0);
        assert_eq!(s, "a\nb");
    }

    #[test]
    fn text_alignment_baseline() {
        let doc = doc_with(vec![Entity {
            common: Common::default(),
            geom: Geom::Text(TextEnt::new("HELLO", [10.0, 20.0], 2.0, 0.0, 1, 2)),
        }]);
        let s = scene(&doc);
        let t = &s.texts[0];
        assert!((t.x - 10.0).abs() < 1e-5);
        // 73=2（中间）→ 基线在锚点下方 1.0
        assert!((t.y - 19.0).abs() < 1e-5);
        assert_eq!(t.anchor, 1);
        assert!((t.h - 2.0).abs() < 1e-5);
    }

    #[test]
    fn mtext_paragraph_to_newline() {
        let doc = doc_with(vec![Entity {
            common: Common::default(),
            geom: Geom::MText(MTextEnt {
                text: "A\\PB".into(),
                pos: [0.0, 10.0],
                height: 2.0,
                attachment: 1,
                ..MTextEnt::default()
            }),
        }]);
        let s = scene(&doc);
        assert_eq!(s.texts[0].text, "A\nB");
        // 顶对齐：首行基线 = 10 - 2
        assert!((s.texts[0].y - 8.0).abs() < 1e-5);
    }

    #[test]
    fn solid_hatch_emits_opaque_fill() {
        let doc = doc_with(vec![Entity {
            common: Common::default(),
            geom: Geom::Hatch(HatchEnt {
                solid: true,
                pattern_name: "SOLID".into(),
                paths: vec![HatchPath {
                    is_polyline: true,
                    vertices: vec![
                        Vertex {
                            p: [0.0, 0.0],
                            bulge: 0.0,
                        },
                        Vertex {
                            p: [4.0, 0.0],
                            bulge: 0.0,
                        },
                        Vertex {
                            p: [4.0, 3.0],
                            bulge: 0.0,
                        },
                        Vertex {
                            p: [0.0, 3.0],
                            bulge: 0.0,
                        },
                    ],
                    closed: true,
                    edges: Vec::new(),
                }],
                ..HatchEnt::default()
            }),
        }]);
        let s = scene(&doc);
        assert_eq!(s.fills.len(), 1);
        assert_eq!(s.fills[0].alpha, 0);
        assert!((s.fills[0].spacing - 0.0).abs() < 1e-9);
        assert_eq!(s.fills[0].ring_count(), 1);
        assert_eq!(s.fills[0].points().len(), 4);
    }

    #[test]
    fn hatch_nested_boundaries_emit_one_multi_ring_fill() {
        // 外框 + 内框两条边界路径 → 一条记录两个环（内环由渲染端 even-odd 挖孔）。
        let ring = |x0: f64, y0: f64, x1: f64, y1: f64| HatchPath {
            is_polyline: true,
            vertices: vec![
                Vertex { p: [x0, y0], bulge: 0.0 },
                Vertex { p: [x1, y0], bulge: 0.0 },
                Vertex { p: [x1, y1], bulge: 0.0 },
                Vertex { p: [x0, y1], bulge: 0.0 },
            ],
            closed: true,
            edges: Vec::new(),
        };
        let doc = doc_with(vec![Entity {
            common: Common::default(),
            geom: Geom::Hatch(HatchEnt {
                solid: true,
                pattern_name: "SOLID".into(),
                paths: vec![ring(0.0, 0.0, 10.0, 10.0), ring(3.0, 3.0, 7.0, 7.0)],
                ..HatchEnt::default()
            }),
        }]);
        let s = scene(&doc);
        assert_eq!(s.fills.len(), 1, "一条 HATCH 一条记录");
        assert_eq!(s.stats.hatch_fills, 1, "统计按 HATCH 对象数");
        assert_eq!(s.fills[0].ring_count(), 2);
        assert_eq!(s.fills[0].rings[1][0], [3.0, 3.0]);
    }
}
