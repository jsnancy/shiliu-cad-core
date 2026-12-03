//! HATCH / SOLID / TRACE 填充解码（阶段八第 2 步）。
//!
//! HATCH 是 R2000+ 固定类型码 0x4E（R13/R14 走类名表），SOLID/TRACE 为
//! 0x1F/0x20。边界路径按参考实现口径展开：边集路径的直线/圆弧/椭圆弧/样条
//! 逐段细分成点列，多段线路径按 bulge 展开；每条路径最后闭合成填充多边形。
//! 渐变标志只记录不渲染（与参考实现一致：渐变色数组会被读掉但不绘制）。
//!
//! 展开（INSERT 变换）在 [`crate::fills`] 里完成，本模块只负责单对象解码。

use std::io;

use crate::bitstream::{invalid, BitReader};
use crate::objects::ObjectEntry;
use crate::DwgVersion;

use super::text::{decode_legacy_text, read_legacy_tv, read_string_area};
use super::{layouts_for, parse_head, parse_record, EntityColor, HeadLayout, ObjectRecord};

/// HATCH 的固定类型码（R2000+）。
pub const HATCH_TYPE: u16 = 0x4E;
/// SOLID 类型码。
pub const SOLID_TYPE: u16 = 0x1F;
/// TRACE 类型码。
pub const TRACE_TYPE: u16 = 0x20;

/// 填充图元种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillKind {
    Hatch,
    Solid,
    Trace,
}

impl FillKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hatch => "HATCH",
            Self::Solid => "SOLID",
            Self::Trace => "TRACE",
        }
    }
}

/// 一个填充对象（解码结果，未展开）：一条 HATCH 可含多条边界路径。
#[derive(Debug, Clone)]
pub struct FillGeom {
    pub handle: u64,
    /// 所有者句柄：块内填充为 BLOCK_HEADER 句柄，模型空间为 0。
    pub owner: u64,
    /// 0=块内，2=模型空间（entmode）。
    pub space: u8,
    pub layer: u64,
    pub color: EntityColor,
    pub kind: FillKind,
    /// 实体填充（无图案线）标志。
    pub solid: bool,
    /// 渐变填充标志（仅记录，不渲染）。
    pub gradient: bool,
    /// 图案名（如 ANSI31、SOLID）。
    pub pattern: String,
    /// 图案角度（弧度；参考实现画面时统一按 45° 处理）。
    pub angle: f64,
    /// 图案间距（世界单位；<=0 表示实心）。
    pub spacing: f64,
    /// 边界路径（每条为闭合点列 x,y）。
    pub paths: Vec<Vec<[f64; 2]>>,
}

/// 解码一个 HATCH 对象。
pub fn decode_hatch_entry(
    objects_data: &[u8],
    entry: &ObjectEntry,
    r2010_plus: bool,
    version: DwgVersion,
) -> io::Result<FillGeom> {
    let record = parse_record(objects_data, entry, r2010_plus)
        .ok_or_else(|| invalid(format!("对象记录越界（handle {}）", entry.handle)))?;
    let mut last_error = invalid(format!("没有匹配的 HATCH 头布局（handle {}）", entry.handle));
    for layout in layouts_for(version) {
        match try_hatch_layout(&record, entry, version, layout) {
            Ok(fill) => return Ok(fill),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// 解码一个 SOLID / TRACE 对象（四角点按参考口径连成闭合多边形）。
pub fn decode_solid_entry(
    objects_data: &[u8],
    entry: &ObjectEntry,
    r2010_plus: bool,
    version: DwgVersion,
    kind: FillKind,
) -> io::Result<FillGeom> {
    let record = parse_record(objects_data, entry, r2010_plus)
        .ok_or_else(|| invalid(format!("对象记录越界（handle {}）", entry.handle)))?;
    let mut last_error = invalid(format!("没有匹配的 {} 头布局", kind.as_str()));
    for layout in layouts_for(version) {
        match try_solid_layout(&record, entry, version, layout, kind) {
            Ok(fill) => return Ok(fill),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn try_hatch_layout(
    record: &ObjectRecord,
    entry: &ObjectEntry,
    version: DwgVersion,
    layout: HeadLayout,
) -> io::Result<FillGeom> {
    let mut reader = BitReader::at_bit(record.body, record.data_start)?;
    let mut head = parse_head(&mut reader, record.data_start, record.data_end, layout)?;
    if head.handle == 0 {
        head.handle = entry.handle;
    }
    if head.handle != entry.handle {
        return Err(invalid(format!(
            "HATCH 布局 {} 句柄 {} != 记录句柄 {}",
            layout.tag, head.handle, entry.handle
        )));
    }
    let r2007_plus = is_r2007_plus(version);
    let r2004_plus = is_r2004_plus(version);
    // R2010+ 图案名/渐变名在对象数据区末尾的字符串区，主位流里是空串占位。
    let stream_names = r2007_plus;
    let area_strings = if r2007_plus {
        read_string_area(record, 2).unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut gradient = false;
    if r2004_plus {
        gradient = read_gradient(&mut reader, stream_names)?;
    }
    let _elevation = reader.read_bd()?;
    // 参考实现 HATCH 的 extrusion 是裸 3BD（不带 BE 位标志）。
    let _extrusion = [reader.read_bd()?, reader.read_bd()?, reader.read_bd()?];
    let mut pattern = String::new();
    if !stream_names {
        let bytes = read_legacy_tv(&mut reader)?;
        pattern = decode_legacy_text(&bytes);
    }
    let solid = reader.read_bit()? != 0;
    let _associative = reader.read_bit()? != 0;
    let (paths, has_derived) = decode_hatch_paths(&mut reader, is_r2010_plus(version))?;
    let _style = reader.read_bs()?;
    let _pattern_type = reader.read_bs()?;
    let (angle, spacing) = if solid {
        (0.0, 0.0)
    } else {
        let angle = reader.read_bd()?;
        let spacing = reader.read_bd()?;
        let _double = reader.read_bit()?;
        skip_def_lines(&mut reader)?;
        (angle, spacing.abs())
    };
    if has_derived {
        let _pixel_size = reader.read_bd()?;
    }
    let num_seeds = reader.read_bl()?;
    if num_seeds > 100_000 {
        return Err(invalid(format!("HATCH 种子点数异常 {num_seeds}")));
    }
    for _ in 0..num_seeds {
        let _x = reader.read_rd()?;
        let _y = reader.read_rd()?;
    }
    if stream_names {
        pattern = area_strings.first().cloned().unwrap_or_default();
    }
    let (owner, layer, _ltype) = super::read_common_handles(&mut reader, &head, head.handle)?;
    Ok(FillGeom {
        handle: head.handle,
        owner,
        space: head.entity_mode.min(255) as u8,
        layer,
        color: head.color,
        kind: FillKind::Hatch,
        solid,
        gradient,
        pattern,
        angle,
        spacing,
        paths,
    })
}

fn try_solid_layout(
    record: &ObjectRecord,
    entry: &ObjectEntry,
    version: DwgVersion,
    layout: HeadLayout,
    kind: FillKind,
) -> io::Result<FillGeom> {
    let _ = version;
    let mut reader = BitReader::at_bit(record.body, record.data_start)?;
    let mut head = parse_head(&mut reader, record.data_start, record.data_end, layout)?;
    if head.handle == 0 {
        head.handle = entry.handle;
    }
    if head.handle != entry.handle {
        return Err(invalid(format!(
            "{} 布局 {} 句柄不一致",
            kind.as_str(),
            layout.tag
        )));
    }
    let _thickness = reader.read_bt(false)?;
    let _elevation = reader.read_bd()?;
    let mut pts = Vec::with_capacity(5);
    for _ in 0..4 {
        let x = reader.read_rd()?;
        let y = reader.read_rd()?;
        pts.push([x, y]);
    }
    let _extrusion = reader.read_be(false)?;
    if let Some(first) = pts.first().copied() {
        pts.push(first);
    }
    let (owner, layer, _ltype) = super::read_common_handles(&mut reader, &head, head.handle)?;
    Ok(FillGeom {
        handle: head.handle,
        owner,
        space: head.entity_mode.min(255) as u8,
        layer,
        color: head.color,
        kind,
        solid: true,
        gradient: false,
        pattern: "SOLID".to_string(),
        angle: 0.0,
        spacing: 0.0,
        paths: vec![pts],
    })
}

/// 读 R2004+ 渐变段（渐变色数组读完丢弃；名称按模式处理）。
fn read_gradient(reader: &mut BitReader, stream_name: bool) -> io::Result<bool> {
    let is_gradient = reader.read_bl()? != 0;
    let _reserved = reader.read_bl()?;
    let _angle = reader.read_bd()?;
    let _shift = reader.read_bd()?;
    let _single = reader.read_bl()?;
    let _tint = reader.read_bd()?;
    let colors = reader.read_bl()?;
    if colors > 1000 {
        return Err(invalid(format!("HATCH 渐变色数异常 {colors}")));
    }
    for _ in 0..colors {
        let _shift = reader.read_bd()?;
        let _index = reader.read_bs()?;
        let _rgb = reader.read_bl()?;
        let flag = reader.read_rc()?;
        if flag < 4 {
            if flag & 1 != 0 {
                let _ = reader.read_tu()?;
            }
            if flag & 2 != 0 {
                let _ = reader.read_tu()?;
            }
        }
    }
    if !stream_name {
        let bytes = read_legacy_tv(reader)?;
        let _name = decode_legacy_text(&bytes);
    }
    Ok(is_gradient)
}

/// 图案定义线数组：计数 + 逐条角度/原点/偏移/划线表，本步不参与绘制。
fn skip_def_lines(reader: &mut BitReader) -> io::Result<()> {
    let count = reader.read_bs()?;
    if u32::from(count) > 100_000 {
        return Err(invalid(format!("HATCH 定义线数异常 {count}")));
    }
    for _ in 0..count {
        let _angle = reader.read_bd()?;
        let _p0x = reader.read_bd()?;
        let _p0y = reader.read_bd()?;
        let _ox = reader.read_bd()?;
        let _oy = reader.read_bd()?;
        let dashes = reader.read_bs()?;
        if u32::from(dashes) > 100_000 {
            return Err(invalid(format!("HATCH 划线数异常 {dashes}")));
        }
        for _ in 0..dashes {
            let _ = reader.read_bd()?;
        }
    }
    Ok(())
}

/// 边界路径数组，返回各路径点列与 has_derived（flag bit2）。
fn decode_hatch_paths(
    reader: &mut BitReader,
    spline_fit_points: bool,
) -> io::Result<(Vec<Vec<[f64; 2]>>, bool)> {
    let num_paths = reader.read_bl()?;
    if num_paths > 100_000 {
        return Err(invalid(format!("HATCH 路径数异常 {num_paths}")));
    }
    let mut paths = Vec::new();
    let mut has_derived = false;
    for _ in 0..num_paths {
        let flag = reader.read_bl()?;
        if flag & 0x04 != 0 {
            has_derived = true;
        }
        let mut pts: Vec<[f64; 2]> = Vec::new();
        if flag & 0x02 == 0 {
            let num_segs = reader.read_bl()?;
            if num_segs > 100_000 {
                return Err(invalid(format!("HATCH 边数异常 {num_segs}")));
            }
            for _ in 0..num_segs {
                let seg_type = reader.read_rc()?;
                match seg_type {
                    1 => {
                        let x1 = reader.read_rd()?;
                        let y1 = reader.read_rd()?;
                        let x2 = reader.read_rd()?;
                        let y2 = reader.read_rd()?;
                        pts.push([x1, y1]);
                        pts.push([x2, y2]);
                    }
                    2 => {
                        let cx = reader.read_rd()?;
                        let cy = reader.read_rd()?;
                        let radius = reader.read_bd()?;
                        let a0 = reader.read_bd()?;
                        let a1 = reader.read_bd()?;
                        let ccw = reader.read_bit()? != 0;
                        append_arc(&mut pts, cx, cy, radius, radius, a0, a1, ccw, 64);
                    }
                    3 => {
                        let cx = reader.read_rd()?;
                        let cy = reader.read_rd()?;
                        let ex = reader.read_rd()?;
                        let ey = reader.read_rd()?;
                        let ratio = reader.read_bd()?;
                        let a0 = reader.read_bd()?;
                        let a1 = reader.read_bd()?;
                        let ccw = reader.read_bit()? != 0;
                        append_arc(&mut pts, cx, cy, ex, ey * ratio, a0, a1, ccw, 96);
                    }
                    4 => decode_spline_edge(reader, spline_fit_points, &mut pts)?,
                    other => {
                        return Err(invalid(format!("不支持的 HATCH 边类型 {other}")));
                    }
                }
            }
            let _boundary_handles = reader.read_bl()?;
            close_path(&mut pts);
        } else {
            let bulges_present = reader.read_bit()? != 0;
            let closed = reader.read_bit()? != 0;
            let num_verts = reader.read_bl()?;
            if num_verts > 100_000 {
                return Err(invalid(format!("HATCH 顶点数异常 {num_verts}")));
            }
            let mut verts = Vec::with_capacity(num_verts as usize);
            let mut bulges = Vec::with_capacity(num_verts as usize);
            for _ in 0..num_verts {
                let x = reader.read_rd()?;
                let y = reader.read_rd()?;
                let bulge = if bulges_present {
                    reader.read_bd()?
                } else {
                    0.0
                };
                verts.push([x, y]);
                bulges.push(bulge);
            }
            let _boundary_handles = reader.read_bl()?;
            pts = polyline_with_bulges(&verts, &bulges, closed, 64);
            if closed {
                close_path(&mut pts);
            }
        }
        paths.push(pts);
    }
    Ok((paths, has_derived))
}

/// HATCH 样条边：degree/rational/periodic/节点/控制点(+权重)/R2010+ 拟合点。
fn decode_spline_edge(
    reader: &mut BitReader,
    fit_points: bool,
    out: &mut Vec<[f64; 2]>,
) -> io::Result<()> {
    let degree = reader.read_bl()?;
    if degree > 25 {
        return Err(invalid(format!("HATCH 样条度数异常 {degree}")));
    }
    let rational = reader.read_bit()? != 0;
    let _periodic = reader.read_bit()?;
    let num_knots = reader.read_bl()?;
    if num_knots > 1_000_000 {
        return Err(invalid(format!("HATCH 样条节点数异常 {num_knots}")));
    }
    let num_control = reader.read_bl()?;
    if num_control > 1_000_000 {
        return Err(invalid(format!("HATCH 样条控制点数异常 {num_control}")));
    }
    let mut knots = Vec::with_capacity(num_knots as usize);
    for _ in 0..num_knots {
        knots.push(reader.read_bd()?);
    }
    let mut control = Vec::with_capacity(num_control as usize);
    let mut weights = Vec::with_capacity(num_control as usize);
    for _ in 0..num_control {
        let x = reader.read_rd()?;
        let y = reader.read_rd()?;
        control.push([x, y]);
        weights.push(if rational { reader.read_bd()? } else { 1.0 });
    }
    let mut fit_pts = Vec::new();
    if fit_points {
        let num_fit = reader.read_bl()?;
        if num_fit > 1_000_000 {
            return Err(invalid(format!("HATCH 拟合点数异常 {num_fit}")));
        }
        if num_fit > 0 {
            for _ in 0..num_fit {
                let x = reader.read_rd()?;
                let y = reader.read_rd()?;
                fit_pts.push([x, y]);
            }
            // 首末切线各两点（参考实现读完不使用）。
            for _ in 0..4 {
                let _ = reader.read_rd()?;
            }
        }
    }
    // 优先 B 样条插值，退化用拟合点/控制点（与参考实现一致）。
    let deg = degree as usize;
    if control.len() >= 2 && deg > 0 && deg < control.len() && knots.len() >= control.len() + deg + 1 {
        let span_count = control.len() - deg;
        for i in 0..span_count {
            let t0 = knots[i + deg];
            let t1 = knots[i + deg + 1];
            if t1 <= t0 {
                continue;
            }
            for s in 0..8 {
                let u = t0 + (t1 - t0) * (s as f64) / 8.0;
                out.push(de_boor(&control, &weights, &knots, deg, i + deg, u));
            }
        }
        out.push(*control.last().unwrap());
    } else if fit_pts.len() >= 2 {
        out.extend(fit_pts);
    } else {
        out.extend(control);
    }
    Ok(())
}

/// De Boor 递推（有理权重退化为普通 B 样条）。
fn de_boor(
    control: &[[f64; 2]],
    weights: &[f64],
    knots: &[f64],
    degree: usize,
    span: usize,
    u: f64,
) -> [f64; 2] {
    let mut points = Vec::with_capacity(degree + 1);
    let rational = weights.iter().any(|w| (*w - 1.0).abs() > 1e-12);
    for j in 0..=degree {
        let index = span.saturating_sub(degree) + j;
        let p = control.get(index).copied().unwrap_or([0.0, 0.0]);
        if rational {
            let w = weights.get(index).copied().unwrap_or(1.0);
            points.push([p[0] * w, p[1] * w, w]);
        } else {
            points.push([p[0], p[1], 1.0]);
        }
    }
    for r in 1..=degree {
        for j in (r..=degree).rev() {
            let index = span.saturating_sub(degree) + j;
            let denom = knots.get(index + degree + 1 - r).copied().unwrap_or(0.0)
                - knots.get(index).copied().unwrap_or(0.0);
            let alpha = if denom.abs() < 1e-12 {
                0.0
            } else {
                (u - knots[index]) / denom
            };
            let a = points[j - 1];
            let b = points[j];
            points[j] = [
                a[0] * (1.0 - alpha) + b[0] * alpha,
                a[1] * (1.0 - alpha) + b[1] * alpha,
                a[2] * (1.0 - alpha) + b[2] * alpha,
            ];
        }
    }
    let p = points[degree];
    if rational && p[2].abs() > 1e-12 {
        [p[0] / p[2], p[1] / p[2]]
    } else {
        [p[0], p[1]]
    }
}

/// 圆弧/椭圆弧采样：与参考实现 appendArcPoints 同口径（含首末点）。
#[allow(clippy::too_many_arguments)]
fn append_arc(
    pts: &mut Vec<[f64; 2]>,
    cx: f64,
    cy: f64,
    ax: f64,
    ay: f64,
    mut a0: f64,
    mut a1: f64,
    ccw: bool,
    segs: usize,
) {
    let segs = segs.max(2);
    if !ccw && a1 < a0 {
        a1 += 2.0 * std::f64::consts::PI;
    }
    if ccw && a1 > a0 {
        // 与参考实现 `a0, a1 = a1, a0+2π` 的同步赋值语义一致（右侧取旧值）。
        let old_a0 = a0;
        a0 = a1;
        a1 = old_a0 + 2.0 * std::f64::consts::PI;
    }
    for i in 0..=segs {
        let a = a0 + (a1 - a0) * (i as f64) / (segs as f64);
        pts.push([cx + ax * a.cos(), cy + ay * a.sin()]);
    }
}

/// 首尾不重合时追加首点闭合路径。
fn close_path(pts: &mut Vec<[f64; 2]>) {
    if pts.len() < 2 {
        return;
    }
    let first = pts[0];
    let last = *pts.last().unwrap();
    if (first[0] - last[0]).abs() > 1e-9 || (first[1] - last[1]).abs() > 1e-9 {
        pts.push(first);
    }
}

/// 带凸度的多段线展开（每段最多 64 点，与参考实现 PolylineWithBulges 一致）。
fn polyline_with_bulges(
    verts: &[[f64; 2]],
    bulges: &[f64],
    closed: bool,
    segs: usize,
) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    let n = verts.len();
    if n == 0 {
        return out;
    }
    let seg_count = if closed { n } else { n - 1 };
    for i in 0..seg_count {
        let a = verts[i];
        let b = verts[(i + 1) % n];
        let bulge = bulges.get(i).copied().unwrap_or(0.0);
        if bulge == 0.0 {
            out.push(a);
            continue;
        }
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let chord = (dx * dx + dy * dy).sqrt();
        if chord < 1e-12 {
            out.push(a);
            continue;
        }
        let theta = 4.0 * bulge.atan();
        let radius = chord / (2.0 * (theta / 2.0).sin());
        let h = radius * (theta / 2.0).cos();
        let (mut nx, mut ny) = (-dy / chord, dx / chord);
        if bulge < 0.0 {
            nx = -nx;
            ny = -ny;
        }
        let cx = a[0] + dx / 2.0 + nx * h;
        let cy = a[1] + dy / 2.0 + ny * h;
        let start = (a[1] - cy).atan2(a[0] - cx);
        let mut end = (b[1] - cy).atan2(b[0] - cx);
        if bulge > 0.0 && end < start {
            end += 2.0 * std::f64::consts::PI;
        }
        if bulge < 0.0 && end > start {
            end -= 2.0 * std::f64::consts::PI;
        }
        let count = segs.max(2);
        for k in 0..count {
            let ang = start + (end - start) * (k as f64) / (count as f64);
            out.push([cx + radius * ang.cos(), cy + radius * ang.sin()]);
        }
    }
    if let Some(last) = verts.last() {
        out.push(*last);
    }
    if closed {
        out.push(verts[0]);
    }
    out
}

fn is_r2007_plus(version: DwgVersion) -> bool {
    matches!(
        version,
        DwgVersion::R2007 | DwgVersion::R2010 | DwgVersion::R2013 | DwgVersion::R2018
    )
}

fn is_r2010_plus(version: DwgVersion) -> bool {
    matches!(
        version,
        DwgVersion::R2010 | DwgVersion::R2013 | DwgVersion::R2018
    )
}

fn is_r2004_plus(version: DwgVersion) -> bool {
    !matches!(version, DwgVersion::R13 | DwgVersion::R14 | DwgVersion::R2000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_path_appends_first_point() {
        let mut pts = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]];
        close_path(&mut pts);
        assert_eq!(pts.len(), 4);
        assert_eq!(pts[3], [0.0, 0.0]);
        let mut closed = pts.clone();
        close_path(&mut closed);
        assert_eq!(closed.len(), 4);
    }

    #[test]
    fn arc_sampling_matches_reference() {
        // 参考 appendArcPoints：ccw 且 a1 > a0 时按 `a0, a1 = a1, a0+2π` 反转采样，
        // 于是起点落在 90°（(0,1)），终点扫满一圈回到 0°（(1,0)）。
        let mut pts = Vec::new();
        append_arc(&mut pts, 0.0, 0.0, 1.0, 1.0, 0.0, std::f64::consts::FRAC_PI_2, true, 4);
        assert_eq!(pts.len(), 5);
        assert!(pts[0][0].abs() < 1e-9 && (pts[0][1] - 1.0).abs() < 1e-9);
        assert!((pts[4][0] - 1.0).abs() < 1e-9 && pts[4][1].abs() < 1e-9);
    }

    #[test]
    fn bulge_quarter_circle_ends_on_second_vertex() {
        // 参考 PolylineWithBulges：每个凸度段只采样 Segs 个点（不含终点），
        // 最后统一追加末顶点（闭合时再追加首顶点）。
        let verts = [[0.0, 0.0], [2.0, 0.0]];
        let bulges = [1.0];
        let pts = polyline_with_bulges(&verts, &bulges, false, 8);
        assert_eq!(pts.len(), 9);
        assert!(pts[0][0].abs() < 1e-9 && pts[0][1].abs() < 1e-9);
        // bulge=1 为 180°，参考实现从起点逆时针扫到下弦（y<=0）。
        for p in &pts[..8] {
            assert!(p[1] <= 1e-9, "凸度弧应位于弦下方：{p:?}");
        }
        assert!((pts[8][0] - 2.0).abs() < 1e-9 && pts[8][1].abs() < 1e-9);
    }

    #[test]
    fn de_boor_linear_bspline_reproduces_segment() {
        let control = [[0.0, 0.0], [1.0, 0.0], [2.0, 0.0]];
        let knots = [0.0, 0.0, 1.0, 2.0, 2.0];
        let weights = [1.0, 1.0, 1.0];
        let p = de_boor(&control, &weights, &knots, 1, 1, 0.5);
        assert!((p[0] - 0.5).abs() < 1e-9 && p[1].abs() < 1e-9);
    }
}
