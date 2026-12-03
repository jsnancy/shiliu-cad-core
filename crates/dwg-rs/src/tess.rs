//! 最小细分器：把 4 类实体几何离散成 .cads 的 24B 线段。
//!
//! 圆弧/圆按弦高容差细分（`chord_tolerance`，世界单位），并设离散角上限
//! （圆弧/凸度弧 3°、圆 5°）保证大半径曲线不因容差过松而出现明显折线；
//! 两个条件取更细者。LWPOLYLINE 的 bulge 段（bulge=tan(θ/4)）单独展开。
//!
//! 坐标：在 OCS 平面内离散，再逐点用 arbitrary-axis 变换到 WCS（XY 投影）。
//! 颜色：真彩色优先；BYLAYER/BYBLOCK 暂用白色（图层表取色不在本阶段）。

use std::f64::consts::{PI, TAU};

use crate::entities::{EntityColor, EntityGeom, EntityKind, Geometry};

/// 默认弦高容差（世界单位）。样例图纸坐标量级 1e4–1e5，0.5 在总览下不可见。
pub const DEFAULT_CHORD_TOLERANCE: f64 = 0.5;
/// 单条曲线（圆/弧/凸度弧）的段数上限，防止异常半径导致巨量段。
pub const MAX_SEGMENTS_PER_CURVE: usize = 4096;
/// 圆弧/凸度弧的离散角上限（3°，与参考实现密度一致）。
const ARC_STEP_LIMIT: f64 = 1.0 * PI / 180.0;
/// 圆的离散角上限（5°；参考实现固定 72 段 = 5°）。
const CIRCLE_STEP_LIMIT: f64 = 1.0 * PI / 180.0;

/// 细分参数。
#[derive(Debug, Clone, Copy)]
pub struct TessOptions {
    pub chord_tolerance: f64,
    pub max_segments: usize,
    /// 复现参考实现对负 bulge 的大弧行为（仅用于与外部导出对照，默认关闭）。
    pub reference_bulge: bool,
    /// 按整体 bbox 自适应弦高（默认开启；关闭后使用固定 chord_tolerance）。
    pub adaptive: bool,
    /// 虚线图案的世界单位缩放（自适应阶段按 bbox/500 估计 LTSCALE）。
    pub dash_scale: f64,
}

impl Default for TessOptions {
    fn default() -> Self {
        Self {
            chord_tolerance: DEFAULT_CHORD_TOLERANCE,
            max_segments: MAX_SEGMENTS_PER_CURVE,
            reference_bulge: false,
            adaptive: true,
            dash_scale: 1.0,
        }
    }
}

/// 细分统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct TessStats {
    /// 参与细分的实体数。
    pub entities: usize,
    /// 产出的线段总数。
    pub segments: usize,
    /// 各实体类型的实体数（LINE/ARC/CIRCLE/LWPOLYLINE）。
    pub entities_by_kind: [usize; 4],
    /// 各实体类型产出的线段数。
    pub segments_by_kind: [usize; 4],
}

/// 细分一段曲线时的角度步长。
fn step_angle(radius: f64, tolerance: f64, limit: f64) -> f64 {
    let chord_step = if radius > 0.0 && tolerance > 0.0 {
        let ratio = (1.0 - tolerance / radius).clamp(-1.0, 1.0);
        2.0 * ratio.acos()
    } else {
        limit
    };
    chord_step.min(limit).max(1e-9)
}

fn segment_count(span: f64, radius: f64, tolerance: f64, limit: f64, max_segments: usize) -> usize {
    if !span.is_finite() || span <= 0.0 || !radius.is_finite() || radius <= 0.0 {
        return 1;
    }
    let step = step_angle(radius, tolerance, limit);
    let count = (span / step).ceil();
    if !count.is_finite() {
        return 1;
    }
    (count as usize).clamp(1, max_segments.max(1))
}

/// ACI 简化调色板：常见 1–9 色 + 250–255 灰阶，其余暂用白色。
fn aci_color(aci: u16) -> u32 {
    match crate::color::aci_rgb(aci) {
        Some((r, g, b)) => 0xFF00_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
        None => 0xFFFF_FFFF,
    }
}

/// 实体颜色 → .cads 的 0xAARRGGBB。
pub fn color_argb(color: EntityColor) -> u32 {
    if let Some(raw) = color.true_color {
        let low = raw & 0x00FF_FFFF;
        if low <= 0xFF {
            return aci_color(low as u16);
        }
        return 0xFF00_0000 | low;
    }
    if color.aci == 0 || color.aci == 256 {
        // 展开阶段应已解析为具体颜色；未解析时回退白色。
        return 0xFFFF_FFFF;
    }
    aci_color(color.aci)
}

fn kind_index(kind: EntityKind) -> usize {
    match kind {
        EntityKind::Line => 0,
        EntityKind::Arc => 1,
        EntityKind::Circle => 2,
        EntityKind::LwPolyline => 3,
    }
}

fn wcs_xy(raw: [f64; 3], normal: [f64; 3]) -> [f64; 2] {
    let p = crate::entities::ocs_to_wcs(raw, normal);
    [p[0], p[1]]
}

fn push_segment(
    out: &mut Vec<cads::Segment>,
    stats: &mut TessStats,
    kind: EntityKind,
    a: [f64; 2],
    b: [f64; 2],
    color: u32,
    width: f32,
) {
    if !a[0].is_finite() || !a[1].is_finite() || !b[0].is_finite() || !b[1].is_finite() {
        return;
    }
    let (x0, y0, x1, y1) = (a[0] as f32, a[1] as f32, b[0] as f32, b[1] as f32);
    // f32 溢出或明显异常的坐标（损坏/块定义中的垃圾记录）不写进场景，
    // 否则一个 1e30 级坐标会把 bbox 与分块网格整体拉坏。
    if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return;
    }
    if x0.abs() > 1e9 || y0.abs() > 1e9 || x1.abs() > 1e9 || y1.abs() > 1e9 {
        return;
    }
    out.push(cads::Segment { x0, y0, x1, y1, color, width });
    stats.segments += 1;
    stats.segments_by_kind[kind_index(kind)] += 1;
}

/// 在半圆/圆弧上按 `count` 段离散，输出 WCS 点列（含首尾）。
fn arc_points(
    center: [f64; 3],
    radius: f64,
    start: f64,
    span: f64,
    count: usize,
    normal: [f64; 3],
) -> Vec<[f64; 2]> {
    let mut pts = Vec::with_capacity(count + 1);
    for i in 0..=count {
        let angle = start + span * (i as f64) / (count as f64);
        let raw = [center[0] + radius * angle.cos(), center[1] + radius * angle.sin(), center[2]];
        pts.push(wcs_xy(raw, normal));
    }
    pts
}

/// 把一条 bulge 弧展开成线段（bulge = tan(θ/4)）。
#[allow(clippy::too_many_arguments)]
fn bulge_arc(
    p1: [f64; 2],
    p2: [f64; 2],
    bulge: f64,
    elevation: f64,
    normal: [f64; 3],
    options: TessOptions,
    color: u32,
    width: f32,
    out: &mut Vec<cads::Segment>,
    stats: &mut TessStats,
) {
    let theta = 4.0 * bulge.atan();
    let chord = ((p2[0] - p1[0]).powi(2) + (p2[1] - p1[1]).powi(2)).sqrt();
    if chord < 1e-12 || theta.abs() < 1e-12 || !theta.is_finite() {
        push_segment(out, stats, EntityKind::LwPolyline, p1, p2, color, width);
        return;
    }
    let half = (theta.abs() / 2.0).sin();
    if half.abs() < 1e-12 {
        push_segment(out, stats, EntityKind::LwPolyline, p1, p2, color, width);
        return;
    }
    let radius = chord / (2.0 * half);
    let mid = [(p1[0] + p2[0]) * 0.5, (p1[1] + p2[1]) * 0.5];
    let dist = (radius * radius - chord * chord / 4.0).max(0.0).sqrt();
    let (mut nx, mut ny) = (-(p2[1] - p1[1]) / chord, (p2[0] - p1[0]) / chord);
    if bulge < 0.0 {
        nx = -nx;
        ny = -ny;
    }
    let center = [mid[0] + nx * dist, mid[1] + ny * dist];
    let a0 = (p1[1] - center[1]).atan2(p1[0] - center[0]);
    // 默认按数学上的小弧处理；`reference_bulge` 仅用于复现参考实现的负
    // bulge 大弧行为，方便与外部导出做逐段对照，不用于正常直出。
    let sweep = if options.reference_bulge && theta < 0.0 {
        -(TAU + theta)
    } else {
        theta
    };
    let count = segment_count(sweep.abs(), radius, options.chord_tolerance, ARC_STEP_LIMIT, options.max_segments);
    let mut prev = wcs_xy([p1[0], p1[1], elevation], normal);
    for i in 1..=count {
        let angle = a0 + sweep * (i as f64) / (count as f64);
        let raw = [center[0] + radius * angle.cos(), center[1] + radius * angle.sin(), elevation];
        let cur = wcs_xy(raw, normal);
        // 末段强制落在 p2，消除浮点闭合误差。
        let cur = if i == count { wcs_xy([p2[0], p2[1], elevation], normal) } else { cur };
        push_segment(out, stats, EntityKind::LwPolyline, prev, cur, color, width);
        prev = cur;
    }
}

/// 细分全部实体。
pub fn tessellate_with_stats(entities: &[EntityGeom], options: TessOptions) -> (Vec<cads::Segment>, TessStats) {
    let mut out = Vec::new();
    let mut stats = TessStats { entities: entities.len(), ..TessStats::default() };
    let max_segments = options.max_segments.max(1);
    for entity in entities {
        let color = color_argb(entity.color);
        let kind = entity.kind;
        stats.entities_by_kind[kind_index(kind)] += 1;
        let normal = entity.extrusion;
        match &entity.raw_geometry {
            Geometry::Line { start, end } => {
                let a = wcs_xy(*start, normal);
                let b = wcs_xy(*end, normal);
                push_segment(&mut out, &mut stats, kind, a, b, color, 0.0);
            }
            Geometry::Circle { center, radius } => {
                if *radius <= 0.0 || !radius.is_finite() {
                    continue;
                }
                let count = segment_count(TAU, *radius, options.chord_tolerance, CIRCLE_STEP_LIMIT, max_segments);
                let pts = arc_points(*center, *radius, 0.0, TAU, count, normal);
                for w in pts.windows(2) {
                    push_segment(&mut out, &mut stats, kind, w[0], w[1], color, 0.0);
                }
            }
            Geometry::Arc { center, radius, start_angle, end_angle } => {
                if *radius <= 0.0 || !radius.is_finite() {
                    continue;
                }
                let mut span = (end_angle - start_angle) % TAU;
                if span < 0.0 {
                    span += TAU;
                }
                if !span.is_finite() || span <= 1e-12 {
                    // 退化圆弧：按 1 段处理，避免空几何。
                    let a = wcs_xy([center[0] + radius * start_angle.cos(), center[1] + radius * start_angle.sin(), center[2]], normal);
                    push_segment(&mut out, &mut stats, kind, a, a, color, 0.0);
                    continue;
                }
                let count = segment_count(span, *radius, options.chord_tolerance, ARC_STEP_LIMIT, max_segments);
                let pts = arc_points(*center, *radius, *start_angle, span, count, normal);
                for w in pts.windows(2) {
                    push_segment(&mut out, &mut stats, kind, w[0], w[1], color, 0.0);
                }
            }
            Geometry::LwPolyline { vertices, bulges, closed, const_width, elevation, .. } => {
                let n = vertices.len();
                if n == 0 {
                    continue;
                }
                let width = (*const_width).abs() as f32;
                let segs = if *closed { n } else { n.saturating_sub(1) };
                for i in 0..segs {
                    let p1 = vertices[i];
                    let p2 = vertices[(i + 1) % n];
                    if p1 == p2 {
                        continue;
                    }
                    let bulge = bulges.get(i).copied().unwrap_or(0.0);
                    if bulge.abs() > 1e-12 {
                        bulge_arc(p1, p2, bulge, *elevation, normal, options, color, width, &mut out, &mut stats);
                    } else {
                        let a = wcs_xy([p1[0], p1[1], *elevation], normal);
                        let b = wcs_xy([p2[0], p2[1], *elevation], normal);
                        push_segment(&mut out, &mut stats, kind, a, b, color, width);
                    }
                }
            }
        }
    }
    (out, stats)
}

/// 细分全部实体（只要线段）。
pub fn tessellate(entities: &[EntityGeom], options: TessOptions) -> Vec<cads::Segment> {
    tessellate_with_stats(entities, options).0
}

/// 段集合的包围盒。
pub fn bounds_of(segments: &[cads::Segment]) -> Option<cads::Bounds> {
    let first = segments.first()?;
    let mut b = cads::Bounds {
        min_x: first.x0.min(first.x1),
        min_y: first.y0.min(first.y1),
        max_x: first.x0.max(first.x1),
        max_y: first.y0.max(first.y1),
    };
    for s in &segments[1..] {
        b.min_x = b.min_x.min(s.x0).min(s.x1);
        b.min_y = b.min_y.min(s.y0).min(s.y1);
        b.max_x = b.max_x.max(s.x0).max(s.x1);
        b.max_y = b.max_y.max(s.y0).max(s.y1);
    }
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entity(kind: EntityKind, geometry: Geometry, raw: Geometry) -> EntityGeom {
        EntityGeom {
            handle: 1,
            owner: 0,
            kind,
            space: 2,
            layer: 0,
            ltype: 0,
            ltype_scale: 1.0,
            lineweight: 0,
            color: EntityColor { aci: 7, true_color: None },
            extrusion: [0.0, 0.0, 1.0],
            thickness: 0.0,
            geometry,
            raw_geometry: raw,
        }
    }

    #[test]
    fn line_is_one_exact_segment() {
        let g = Geometry::Line { start: [1.0, 2.0, 0.0], end: [3.0, 4.0, 0.0] };
        let (segs, stats) = tessellate_with_stats(&[entity(EntityKind::Line, g.clone(), g)], TessOptions::default());
        assert_eq!(segs.len(), 1);
        assert_eq!(stats.entities_by_kind[0], 1);
        let s = segs[0];
        assert_eq!((s.x0, s.y0, s.x1, s.y1), (1.0, 2.0, 3.0, 4.0));
    }

    #[test]
    fn circle_stays_on_radius_and_meets_chord_tolerance() {
        let g = Geometry::Circle { center: [0.0, 0.0, 0.0], radius: 10.0 };
        let opts = TessOptions { chord_tolerance: 0.5, max_segments: 4096, reference_bulge: false, adaptive: false, dash_scale: 1.0 };
        let segs = tessellate(&[entity(EntityKind::Circle, g.clone(), g)], opts);
        // 圆：1° 上限 → 360 段。
        assert_eq!(segs.len(), 360);
        for s in &segs {
            for p in [[s.x0, s.y0], [s.x1, s.y1]] {
                let r = ((p[0] as f64).powi(2) + (p[1] as f64).powi(2)).sqrt();
                assert!((r - 10.0).abs() < 1e-4, "r={r}");
            }
        }
        // 弦高误差 <= tolerance：r - sqrt(r²-(chord/2)²)。
        let s = segs[0];
        let chord = ((s.x1 - s.x0).powi(2) + (s.y1 - s.y0).powi(2)).sqrt() as f64;
        let sagitta = 10.0 - (100.0 - chord * chord / 4.0).sqrt();
        assert!(sagitta <= 0.5 + 1e-9, "sagitta={sagitta}");
    }

    #[test]
    fn quarter_arc_spans_expected_angles() {
        let g = Geometry::Arc { center: [0.0, 0.0, 0.0], radius: 10.0, start_angle: 0.0, end_angle: PI / 2.0 };
        let segs = tessellate(&[entity(EntityKind::Arc, g.clone(), g)], TessOptions::default());
        // 90° / 1° = 90 段。
        assert_eq!(segs.len(), 90);
        let first = segs.first().unwrap();
        let last = segs.last().unwrap();
        assert!((first.x0 - 10.0).abs() < 1e-4 && first.y0.abs() < 1e-4);
        assert!(last.x1.abs() < 1e-4 && (last.y1 - 10.0).abs() < 1e-3);
    }

    #[test]
    fn bulge_semicircle_and_closed_square() {
        let g = Geometry::LwPolyline {
            vertices: vec![[0.0, 0.0], [10.0, 0.0]],
            bulges: vec![1.0],
            closed: false,
            const_width: 0.0,
            widths: Vec::new(),
            elevation: 0.0,
        };
        let segs = tessellate(&[entity(EntityKind::LwPolyline, g.clone(), g)], TessOptions::default());
        assert!(!segs.is_empty());
        // bulge 为正 = 逆时针：从左到右的弦，弧在弦下方。
        let min_y = segs.iter().map(|s| s.y0.min(s.y1)).fold(f64::MAX, |a, b| a.min(b as f64));
        assert!((min_y + 5.0).abs() < 0.05, "min_y={min_y}");
        // 负 bulge 对称地在弦上方。
        let neg = Geometry::LwPolyline {
            vertices: vec![[0.0, 0.0], [10.0, 0.0]],
            bulges: vec![-1.0],
            closed: false,
            const_width: 0.0,
            widths: Vec::new(),
            elevation: 0.0,
        };
        let segs = tessellate(&[entity(EntityKind::LwPolyline, neg.clone(), neg)], TessOptions::default());
        let max_y = segs.iter().map(|s| s.y0.max(s.y1)).fold(f64::MIN, |a, b| a.max(b as f64));
        assert!((max_y - 5.0).abs() < 0.05, "max_y={max_y}");
        assert!((segs[0].x0 - 0.0).abs() < 1e-6 && (segs[0].y0 - 0.0).abs() < 1e-6);
        assert!((segs.last().unwrap().x1 - 10.0).abs() < 1e-3);

        let square = Geometry::LwPolyline {
            vertices: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
            bulges: vec![],
            closed: true,
            const_width: 0.5,
            widths: Vec::new(),
            elevation: 0.0,
        };
        let segs = tessellate(&[entity(EntityKind::LwPolyline, square.clone(), square)], TessOptions::default());
        assert_eq!(segs.len(), 4);
        assert!((segs.last().unwrap().x1 - 0.0).abs() < 1e-6);
        assert!((segs.last().unwrap().y1 - 0.0).abs() < 1e-6);
        assert!((segs[0].width - 0.5).abs() < 1e-6);
    }

    #[test]
    fn ocs_mirror_normal_is_applied() {
        let raw = Geometry::Line { start: [1.0, 2.0, 0.0], end: [3.0, 4.0, 0.0] };
        let mut e = entity(EntityKind::Line, raw.clone(), raw);
        e.extrusion = [0.0, 0.0, -1.0];
        let segs = tessellate(&[e], TessOptions::default());
        let s = segs[0];
        // 法向 -Z：x → -x，y/z 保持。
        assert!((s.x0 + 1.0).abs() < 1e-6 && (s.y0 - 2.0).abs() < 1e-6);
        assert!((s.x1 + 3.0).abs() < 1e-6 && (s.y1 - 4.0).abs() < 1e-6);
    }
}
