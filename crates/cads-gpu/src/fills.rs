// cads-gpu 填充层：把 .cads 的 fills 区（HATCH / SOLID / TRACE）转成 GPU 三角形与斜线。
//
// 渲染口径参考实现：solid 直接三角化；图案填充按 45° 平行线裁剪到多边形内（角度/间距取
// fill 记录里的值，间距按当前相机换算为像素，太密时夹到最小 2px）。颜色暂为写入端给的
// 0xAARRGGBB（当前白色占位），alpha 取自 fill.alpha（0 视为不透明）。
//
// v3 起一条 fill 可带多环（`rings[0]` 外环，其余为孔）：所有环作为一组按 even-odd
// 规则填充/裁剪——嵌套边界自然挖孔，多个互不相交的外环各自成块。多环语义的算法本体
// 在 `cads::fillgeom`（与 wasm 端共用同一份，避免两端实现漂移）；这里只负责视口剔除、
// 颜色/线宽等渲染参数。
use crate::Tri;

pub struct HatchLine {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub color: u32,
    pub width: f32,
}

#[derive(Default)]
pub struct FillGeom {
    pub tris: Vec<Tri>,
    pub lines: Vec<HatchLine>,
    pub records: usize,
    pub solids: usize,
    pub patterns: usize,
    pub skipped: usize,
    pub pattern_lines: usize,
}

/// 可见世界范围：屏幕中心 world center、scale 像素/世界单位。
fn viewport(center: [f32; 2], scale: f32, w: u32, h: u32) -> [f32; 4] {
    let hw = w as f32 * 0.5 / scale;
    let hh = h as f32 * 0.5 / scale;
    [center[0] - hw, center[1] - hh, center[0] + hw, center[1] + hh]
}

fn fill_color(color: u32, alpha: u8) -> u32 {
    let a = if alpha == 0 { 0xFF } else { u32::from(alpha) };
    (a << 24) | (color & 0x00FF_FFFF)
}

/// 构建填充几何。`scale` 为像素/世界单位，`center` 为屏幕中心的世界坐标。
pub fn build(
    data: &cads::Cads,
    scale: f32,
    center: [f32; 2],
    w: u32,
    h: u32,
) -> FillGeom {
    let mut out = FillGeom::default();
    let vp = viewport(center, scale, w, h);
    for i in 0..data.chunks.len() {
        for fill in data.fills(i) {
            out.records += 1;
            let rings: Vec<Vec<[f32; 2]>> = fill
                .rings
                .iter()
                .filter_map(|r| cads::fillgeom::clean_ring(r))
                .collect();
            if rings.is_empty() {
                out.skipped += 1;
                continue;
            }
            // 视口剔除：所有环的包围盒与画面相交（留 32px 余量）。
            let (mut minx, mut miny, mut maxx, mut maxy) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
            for ring in &rings {
                for p in ring {
                    minx = minx.min(p[0]);
                    miny = miny.min(p[1]);
                    maxx = maxx.max(p[0]);
                    maxy = maxy.max(p[1]);
                }
            }
            let pad = 32.0 / scale;
            if maxx < vp[0] - pad || minx > vp[2] + pad || maxy < vp[1] - pad || miny > vp[3] + pad {
                out.skipped += 1;
                continue;
            }
            let color = fill_color(fill.color, fill.alpha);
            let pattern = fill.spacing.abs() > 0.0 && fill.alpha != 0;
            if pattern {
                out.patterns += 1;
                let angle = if fill.angle.is_finite() { fill.angle } else { 0.0 } + std::f32::consts::FRAC_PI_4;
                // 概览视图下世界间距会小于 1px，按参考实现取 6px 像素间距；放大后按真实间距。
                let world_spacing = fill.spacing.abs();
                let px_spacing = world_spacing * scale;
                let step_px = if px_spacing >= 2.0 { px_spacing } else { 6.0 };
                let step = (step_px / scale).max(2.0 / scale);
                pattern_lines(&rings, angle, step, color, &mut out);
            } else {
                out.solids += 1;
                triangulate_evenodd(&rings, color, &mut out.tris);
            }
        }
    }
    out
}

pub fn summary(g: &FillGeom) -> String {
    format!(
        "fills: records={} solids={} patterns={} tris={} pattern_lines={} skipped={}",
        g.records,
        g.solids,
        g.patterns,
        g.tris.len(),
        g.pattern_lines,
        g.skipped
    )
}

/// 45° 家族平行线裁剪到「所有环按 even-odd 围出的区域」内部，输出线段。
/// 算法本体在 `cads::fillgeom::pattern_lines`。
fn pattern_lines(rings: &[Vec<[f32; 2]>], angle: f32, step: f32, color: u32, out: &mut FillGeom) {
    let mut lines: Vec<cads::fillgeom::Line> = Vec::new();
    let n = cads::fillgeom::pattern_lines(rings, angle, step, &mut lines);
    out.pattern_lines += n;
    for l in lines {
        out.lines.push(HatchLine { a: l.a, b: l.b, color, width: 1.0 });
    }
}

/// 多环 even-odd 填充：算法本体在 `cads::fillgeom::triangulate_region`（单环耳切，
/// 多环水平带梯形分解），这里只把通用三角形加上填充颜色。
fn triangulate_evenodd(rings: &[Vec<[f32; 2]>], color: u32, out: &mut Vec<Tri>) {
    let mut tris: Vec<cads::fillgeom::Tri> = Vec::new();
    cads::fillgeom::triangulate_region(rings, &mut tris);
    for t in tris {
        out.push(Tri { a: t.a, b: t.b, c: t.c, color, _pad: 0 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tri_area(t: &Tri) -> f32 {
        ((t.b[0] - t.a[0]) * (t.c[1] - t.a[1]) - (t.b[1] - t.a[1]) * (t.c[0] - t.a[0])) * 0.5
    }

    fn centroid(t: &Tri) -> [f32; 2] {
        [
            (t.a[0] + t.b[0] + t.c[0]) / 3.0,
            (t.a[1] + t.b[1] + t.c[1]) / 3.0,
        ]
    }

    #[test]
    fn squares_triangulate_into_two_triangles() {
        let mut tris = Vec::new();
        triangulate_evenodd(
            &[vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]],
            0xFFFFFFFF,
            &mut tris,
        );
        assert_eq!(tris.len(), 2);
        let area: f32 = tris.iter().map(|t| tri_area(t).abs()).sum();
        assert!((area - 100.0).abs() < 1e-3);
    }

    #[test]
    fn concave_polygon_triangulates() {
        let poly = [
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 10.0],
            [5.0, 4.0],
            [0.0, 10.0],
        ];
        let mut tris = Vec::new();
        triangulate_evenodd(&[poly.to_vec()], 0xFFFFFFFF, &mut tris);
        assert_eq!(tris.len(), 3);
    }

    #[test]
    fn nested_rings_leave_a_hole() {
        // 外框 0..10，内孔 3..7：三角化后总面积 = 100 - 16，且没有三角形落在孔内。
        let outer = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        let inner = vec![[3.0, 3.0], [7.0, 3.0], [7.0, 7.0], [3.0, 7.0]];
        let mut tris = Vec::new();
        triangulate_evenodd(&[outer, inner], 0xFFFFFFFF, &mut tris);
        assert!(!tris.is_empty());
        let area: f32 = tris.iter().map(|t| tri_area(t).abs()).sum();
        assert!((area - 84.0).abs() < 1e-3, "area={area}");
        for t in &tris {
            let c = centroid(t);
            let inside_hole = c[0] > 3.0001 && c[0] < 6.9999 && c[1] > 3.0001 && c[1] < 6.9999;
            assert!(!inside_hole, "孔内不应有三角形：centroid={c:?}");
        }
    }

    #[test]
    fn nested_rings_with_slanted_opening_keep_their_area() {
        // 回归：孔是斜边形状（五边形）时，梯形分解必须用带底线/带顶线，不能拿带中线
        // 近似，否则斜边会被画成台阶，孔会鼓成「加号」形，面积也随之偏大。
        let outer = vec![
            [163.41663, 36.124878],
            [145.9905, 36.124878],
            [145.9905, 19.802198],
            [163.41663, 19.802198],
        ];
        let inner = vec![
            [149.77878, 30.824213],
            [156.42934, 32.759377],
            [161.14365, 26.785612],
            [156.34515, 22.831148],
            [149.77878, 24.345625],
        ];
        let mut tris = Vec::new();
        triangulate_evenodd(&[outer, inner], 0xFFFFFFFF, &mut tris);
        let area: f32 = tris.iter().map(|t| tri_area(t).abs()).sum();
        assert!((area - 206.5842).abs() < 0.5, "area={area}");
    }

    #[test]
    fn disjoint_islands_are_all_filled() {
        let a = vec![[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]];
        let b = vec![[10.0, 0.0], [12.0, 0.0], [12.0, 2.0], [10.0, 2.0]];
        let mut tris = Vec::new();
        triangulate_evenodd(&[a, b], 0xFFFFFFFF, &mut tris);
        let area: f32 = tris.iter().map(|t| tri_area(t).abs()).sum();
        assert!((area - 8.0).abs() < 1e-3, "area={area}");
    }

    #[test]
    fn pattern_lines_fill_square() {
        let mut g = FillGeom::default();
        pattern_lines(
            &[vec![[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]]],
            std::f32::consts::FRAC_PI_4,
            4.0,
            0xFFFFFFFF,
            &mut g,
        );
        assert!(g.pattern_lines >= 6);
    }

    #[test]
    fn pattern_lines_skip_hole() {
        // 图案线经过内孔时被 even-odd 切断：任何线段的中心都不应落在孔内。
        let outer = vec![[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]];
        let inner = vec![[8.0, 8.0], [12.0, 8.0], [12.0, 12.0], [8.0, 12.0]];
        let mut g = FillGeom::default();
        pattern_lines(&[outer, inner], std::f32::consts::FRAC_PI_4, 2.0, 0xFFFFFFFF, &mut g);
        assert!(g.pattern_lines > 0);
        for line in &g.lines {
            let mid = [(line.a[0] + line.b[0]) * 0.5, (line.a[1] + line.b[1]) * 0.5];
            let inside_hole = mid[0] > 8.001 && mid[0] < 11.999 && mid[1] > 8.001 && mid[1] < 11.999;
            assert!(!inside_hole, "图案线段穿过孔洞：mid={mid:?}");
        }
    }
}
