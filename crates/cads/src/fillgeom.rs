//! 填充几何：多环 even-odd 的三角化与图案线裁剪（纯算法，不依赖任何图形 API）。
//!
//! native 渲染器（`crates/cads-gpu/src/fills.rs`）与 wasm 渲染器
//! （`crates/cads-web/src/wasm.rs`）共用这一份实现，避免两端各写一套后算法漂移。
//!
//! 语义（v3 记录）：`rings[0]` 是外环，其余环按 even-odd 与它一起围出填充区域——
//! 嵌套环自然挖孔，互不相交的环各自成块，边界在一点自接触时由环的奇偶性决定。
//!
//! 两条路径：
//! - 单环：去共线 → 按捏合点拆成简单环 → 耳切；覆盖面积不足时退到宽松耳切；
//! - 多环：水平带梯形分解——所有环顶点的 y 排序成带，带底/带顶取真实交点，
//!   排序后按 even-odd 成对连成梯形（每段拆两个三角形）。
//!
//! 图案线同样按「所有环的 even-odd 交点排序成对」裁剪，孔洞只是交点配对的自然结果。

/// 三角形（世界坐标；颜色等由调用端按填充记录附加）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tri {
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub c: [f32; 2],
}

/// 图案填充线（一对端点；颜色/线宽由调用端附加）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub a: [f32; 2],
    pub b: [f32; 2],
}

/// 环预处理：丢掉非有限点与连续重复点、去尾点回环、迭代删除共线点。
///
/// 填充边界常把直线段采样成密集点列（一条边几十上百个点），共线点对 even-odd
/// 语义没有贡献，却会让耳切/扫描线按点数平方变慢；这里先压成拐点。
/// 不足 3 个有效点视为退化环，返回 `None`（调用端跳过）。
pub fn clean_ring(ring: &[[f32; 2]]) -> Option<Vec<[f32; 2]>> {
    let mut pts: Vec<[f32; 2]> = Vec::with_capacity(ring.len());
    for p in ring {
        if !(p[0].is_finite() && p[1].is_finite()) {
            continue;
        }
        if pts.last() != Some(p) {
            pts.push(*p);
        }
    }
    while pts.len() > 1 && pts[0] == pts[pts.len() - 1] {
        pts.pop();
    }
    // 共线剔除：每轮把「到前后邻点连线距离≈0」的点去掉；成排的共线点一轮就能压完，
    // 之后每轮处理新暴露出来的点，最多 32 轮（异常数据也不至于卡住）。
    //
    // 自接触点（边界在同一点捏合，环里出现两次）不能当共线噪声删掉：删了会把两个
    // 叶瓣并成一个更小的环，even-odd 面积就变了。这类点一律保留。
    let mut seen: std::collections::HashMap<(u32, u32), u32> = std::collections::HashMap::new();
    for p in &pts {
        *seen.entry((p[0].to_bits(), p[1].to_bits())).or_insert(0) += 1;
    }
    let mut guard = 0;
    loop {
        guard += 1;
        let n = pts.len();
        if n < 4 || guard > 32 {
            break;
        }
        let mut out: Vec<[f32; 2]> = Vec::with_capacity(n);
        let mut removed = false;
        for i in 0..n {
            let a = pts[(i + n - 1) % n];
            let b = pts[i];
            let c = pts[(i + 1) % n];
            if seen.get(&(b[0].to_bits(), b[1].to_bits())).copied().unwrap_or(0) > 1 {
                out.push(b);
                continue;
            }
            let scale = ((b[0] - a[0]).abs()
                + (b[1] - a[1]).abs()
                + (c[0] - b[0]).abs()
                + (c[1] - b[1]).abs())
            .max(1.0);
            if cross(a, b, c).abs() <= 1e-4 * scale {
                removed = true;
            } else {
                out.push(b);
            }
        }
        if !removed || out.len() < 3 {
            break;
        }
        pts = out;
    }
    if pts.len() < 3 {
        None
    } else {
        Some(pts)
    }
}

/// 三角化一组环（even-odd）：单环走耳切，多环走水平带梯形分解。
///
/// `rings` 应已经过 [`clean_ring`]；为稳妥这里对每个环再做一次廉价的有效性检查。
pub fn triangulate_region(rings: &[Vec<[f32; 2]>], out: &mut Vec<Tri>) {
    let valid: Vec<&[[f32; 2]]> = rings
        .iter()
        .filter(|r| r.len() >= 3)
        .map(|r| r.as_slice())
        .collect();
    match valid.as_slice() {
        [] => {}
        [one] => triangulate_single(one, out),
        many => triangulate_bands(many, out),
    }
}

/// 45° 家族平行线裁剪到「所有环按 even-odd 围出的区域」内部，输出线段。
///
/// 返回写入 `out` 的线段数。`step` 是平行线在法向上的世界间距（调用端按相机换算）。
pub fn pattern_lines(rings: &[Vec<[f32; 2]>], angle: f32, step: f32, out: &mut Vec<Line>) -> usize {
    if !(step.is_finite() && step > 0.0) {
        return 0;
    }
    let (dx, dy) = (angle.cos(), angle.sin());
    let (nx, ny) = (-dy, dx);
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for ring in rings {
        for p in ring {
            let t = p[0] * nx + p[1] * ny;
            lo = lo.min(t);
            hi = hi.max(t);
        }
    }
    if !lo.is_finite() || !hi.is_finite() || hi - lo > step * 200_000.0 {
        return 0;
    }
    let start = (lo / step).floor() * step;
    let mut t = start;
    // 上限避免异常数据刷爆内存。
    let mut guard = 0u32;
    let mut hits: Vec<f32> = Vec::new();
    let mut count = 0usize;
    while t <= hi + step && guard < 200_000 {
        guard += 1;
        hits.clear();
        for ring in rings {
            if ring.len() < 3 {
                continue;
            }
            let n = ring.len();
            for i in 0..n {
                let a = ring[i];
                let b = ring[(i + 1) % n];
                let da = a[0] * nx + a[1] * ny - t;
                let db = b[0] * nx + b[1] * ny - t;
                if (da <= 0.0 && db > 0.0) || (da > 0.0 && db <= 0.0) {
                    let f = da / (da - db);
                    let x = a[0] + (b[0] - a[0]) * f;
                    let y = a[1] + (b[1] - a[1]) * f;
                    hits.push(x * dx + y * dy);
                }
            }
        }
        hits.sort_by(|p, q| p.partial_cmp(q).unwrap_or(std::cmp::Ordering::Equal));
        let mut k = 0;
        while k + 1 < hits.len() {
            let (s0, s1) = (hits[k], hits[k + 1]);
            let (x0, y0) = (t * nx + s0 * dx, t * ny + s0 * dy);
            let (x1, y1) = (t * nx + s1 * dx, t * ny + s1 * dy);
            out.push(Line {
                a: [x0, y0],
                b: [x1, y1],
            });
            count += 1;
            k += 2;
        }
        t += step;
    }
    count
}

fn cross(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn point_in_tri(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let d0 = cross(a, b, p);
    let d1 = cross(b, c, p);
    let d2 = cross(c, a, p);
    (d0 >= 0.0 && d1 >= 0.0 && d2 >= 0.0) || (d0 <= 0.0 && d1 <= 0.0 && d2 <= 0.0)
}

/// 多边形面积（有符号，`0.5·Σ(x_i·y_{i+1} - x_{i+1}·y_i)`）。
fn poly_area(pts: &[[f32; 2]]) -> f32 {
    let mut area = 0.0f32;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        area += a[0] * b[1] - b[0] * a[1];
    }
    area * 0.5
}

fn tris_area(pts: &[[f32; 2]], idx: &[[usize; 3]]) -> f32 {
    let mut area = 0.0f32;
    for t in idx {
        area += cross(pts[t[0]], pts[t[1]], pts[t[2]]).abs() * 0.5;
    }
    area
}

/// 单环：自接触的边界按捏合点拆成简单环，每个环耳切。
fn triangulate_single(ring: &[[f32; 2]], out: &mut Vec<Tri>) {
    let mut idx: Vec<[usize; 3]> = Vec::new();
    for lp in split_loops(ring) {
        let mut ring = lp;
        while ring.len() > 1 && ring[0] == ring[ring.len() - 1] {
            ring.pop();
        }
        if ring.len() < 3 {
            continue;
        }
        idx.clear();
        triangulate(&ring, &mut idx);
        // 严格耳切在自交/捏合环上可能提前收手：覆盖面积明显不足时用宽松耳切兜底。
        let area = poly_area(&ring).abs();
        if area > 1e-6 && tris_area(&ring, &idx) < area * 0.9 {
            idx.clear();
            triangulate_relaxed(&ring, &mut idx);
        }
        for t in &idx {
            out.push(Tri {
                a: ring[t[0]],
                b: ring[t[1]],
                c: ring[t[2]],
            });
        }
    }
}

/// 多环：水平带梯形分解。
///
/// 每个水平带内部没有顶点，所以跨带的边必然从带底贯穿到带顶、各产生一个交点；
/// 带底、带顶两排交点分别排序后按 even-odd 成对，就是该带的梯形。上下边取真实
/// 交点而不是带中线采样，斜边孔洞不会被近似成台阶。
fn triangulate_bands(rings: &[&[[f32; 2]]], out: &mut Vec<Tri>) {
    // 所有环的顶点 y 作为水平带边界（边不会在带内拐弯）。
    let mut ys: Vec<f32> = Vec::with_capacity(rings.iter().map(|r| r.len()).sum());
    for ring in rings {
        for p in *ring {
            ys.push(p[1]);
        }
    }
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    ys.dedup_by(|a, b| *a == *b);
    if ys.len() < 2 {
        return;
    }
    struct Edge {
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        ymin: f32,
        ymax: f32,
    }
    let mut edges: Vec<Edge> = Vec::new();
    for ring in rings {
        let n = ring.len();
        for i in 0..n {
            let a = ring[i];
            let b = ring[(i + 1) % n];
            let (ymin, ymax) = if a[1] <= b[1] { (a[1], b[1]) } else { (b[1], a[1]) };
            if ymin == ymax {
                continue; // 水平边不参与交点计算
            }
            edges.push(Edge {
                ax: a[0],
                ay: a[1],
                bx: b[0],
                by: b[1],
                ymin,
                ymax,
            });
        }
    }
    if edges.is_empty() {
        return;
    }
    edges.sort_by(|e, f| e.ymin.partial_cmp(&f.ymin).unwrap_or(std::cmp::Ordering::Equal));
    let mut hits0: Vec<f32> = Vec::new();
    let mut hits1: Vec<f32> = Vec::new();
    // 带按 y 升序扫，用活动边表代替「每个带都把全部边扫一遍」。密集采样的填充边界
    // （单环上万点）下，全扫是 O(带数 × 边数)，是 station-out 这类图纸主线程 160ms+
    // 的主因；活动边表只留贯穿当前带的边。输出与全扫逐位一致：同一批边、同样的相对
    // 顺序、同样的交点公式，只是少了注定被 `continue` 掉的边。
    let mut active: Vec<usize> = Vec::new();
    let mut next = 0usize;
    for band in ys.windows(2) {
        let (y0, y1) = (band[0], band[1]);
        if !(y1 > y0) {
            continue;
        }
        // 新进入的边：ymin <= y0（ymin 已升序，游标只前进）。
        while next < edges.len() && edges[next].ymin <= y0 {
            active.push(next);
            next += 1;
        }
        // 贯穿不到本带上沿的边，对后续带（y0 单调增大）也不会再贡献交点，直接淘汰。
        active.retain(|&i| edges[i].ymax >= y1);
        let eps = (y1 - y0) * 1e-4;
        let (ya, yb) = (y0 + eps, y1 - eps);
        hits0.clear();
        hits1.clear();
        for &i in &active {
            let e = &edges[i];
            let fa = (ya - e.ay) / (e.by - e.ay);
            let fb = (yb - e.ay) / (e.by - e.ay);
            hits0.push(e.ax + (e.bx - e.ax) * fa);
            hits1.push(e.ax + (e.bx - e.ax) * fb);
        }
        if hits0.len() != hits1.len() {
            continue; // 带内点数不等说明数据异常，跳过该带而不是画出错误面积。
        }
        hits0.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        hits1.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mut k = 0;
        while k + 1 < hits0.len() {
            let (x0b, x1b) = (hits0[k], hits0[k + 1]);
            let (x0t, x1t) = (hits1[k], hits1[k + 1]);
            if x1b > x0b || x1t > x0t {
                out.push(Tri {
                    a: [x0b, y0],
                    b: [x1b, y0],
                    c: [x1t, y1],
                });
                out.push(Tri {
                    a: [x0b, y0],
                    b: [x1t, y1],
                    c: [x0t, y1],
                });
            }
            k += 2;
        }
    }
}

/// 宽松耳切：不检查切出的三角形里是否还夹着别的顶点，用于严格耳切卡住的
/// 自交/带孔环，保证覆盖率，代价是局部重叠（alpha 混合下会略亮）。
fn triangulate_relaxed(pts: &[[f32; 2]], out: &mut Vec<[usize; 3]>) {
    let mut v: Vec<usize> = (0..pts.len()).collect();
    let mut area = 0.0f32;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        area += a[0] * b[1] - b[0] * a[1];
    }
    if area < 0.0 {
        v.reverse();
    }
    let mut guard = 0;
    while v.len() > 3 && guard < 20_000 {
        guard += 1;
        let n = v.len();
        let mut cut = false;
        for i in 0..n {
            let ia = v[(i + n - 1) % n];
            let ib = v[i];
            let ic = v[(i + 1) % n];
            if cross(pts[ia], pts[ib], pts[ic]) <= 0.0 {
                continue;
            }
            out.push([ia, ib, ic]);
            v.remove(i);
            cut = true;
            break;
        }
        if !cut {
            break;
        }
    }
    if v.len() == 3 {
        out.push([v[0], v[1], v[2]]);
    }
}

/// 按重复顶点（捏合点）把自接触的边界点列拆成若干简单环。
/// 返回的每个环都是闭合的（首点 == 末点）。
fn split_loops(pts: &[[f32; 2]]) -> Vec<Vec<[f32; 2]>> {
    let mut loops: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut stack: Vec<[f32; 2]> = Vec::new();
    let mut pos: std::collections::HashMap<(u32, u32), usize> = std::collections::HashMap::new();
    for p in pts {
        let k = (p[0].to_bits(), p[1].to_bits());
        if let Some(&j) = pos.get(&k) {
            let mut lp: Vec<[f32; 2]> = stack.split_off(j);
            for q in lp.iter() {
                pos.remove(&(q[0].to_bits(), q[1].to_bits()));
            }
            pos.insert(k, stack.len());
            stack.push(*p);
            lp.push(*p);
            if lp.len() >= 3 {
                loops.push(lp);
            }
        } else {
            pos.insert(k, stack.len());
            stack.push(*p);
        }
    }
    if stack.len() >= 3 {
        loops.push(stack);
    }
    loops
}

/// 简单耳切三角化（支持凹多边形），输出三角形索引。
fn triangulate(pts: &[[f32; 2]], out: &mut Vec<[usize; 3]>) {
    let mut v: Vec<usize> = (0..pts.len()).collect();
    // 统一成 CCW。
    let mut area = 0.0f32;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        area += a[0] * b[1] - b[0] * a[1];
    }
    if area < 0.0 {
        v.reverse();
    }
    let mut guard = 0;
    while v.len() > 3 && guard < 10_000 {
        guard += 1;
        let n = v.len();
        let mut cut = false;
        for i in 0..n {
            let ia = v[(i + n - 1) % n];
            let ib = v[i];
            let ic = v[(i + 1) % n];
            let (a, b, c) = (pts[ia], pts[ib], pts[ic]);
            if cross(a, b, c) <= 0.0 {
                continue;
            }
            let mut inside = false;
            for &j in &v {
                if j == ia || j == ib || j == ic {
                    continue;
                }
                if point_in_tri(pts[j], a, b, c) {
                    inside = true;
                    break;
                }
            }
            if inside {
                continue;
            }
            out.push([ia, ib, ic]);
            v.remove(i);
            cut = true;
            break;
        }
        if !cut {
            break;
        }
    }
    if v.len() == 3 {
        out.push([v[0], v[1], v[2]]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tri_area(t: &Tri) -> f32 {
        ((t.b[0] - t.a[0]) * (t.c[1] - t.a[1]) - (t.b[1] - t.a[1]) * (t.c[0] - t.a[0])) * 0.5
    }

    fn total_area(tris: &[Tri]) -> f32 {
        tris.iter().map(|t| tri_area(t).abs()).sum()
    }

    fn centroid(t: &Tri) -> [f32; 2] {
        [
            (t.a[0] + t.b[0] + t.c[0]) / 3.0,
            (t.a[1] + t.b[1] + t.c[1]) / 3.0,
        ]
    }

    fn ring(p: &[[f32; 2]]) -> Vec<[f32; 2]> {
        clean_ring(p).expect("ring")
    }

    #[test]
    fn square_triangulates_into_two_triangles() {
        let mut tris = Vec::new();
        triangulate_region(
            &[ring(&[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]])],
            &mut tris,
        );
        assert_eq!(tris.len(), 2);
        assert!((total_area(&tris) - 100.0).abs() < 1e-3);
    }

    #[test]
    fn concave_polygon_triangulates() {
        let poly = ring(&[
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 10.0],
            [5.0, 4.0],
            [0.0, 10.0],
        ]);
        let mut tris = Vec::new();
        triangulate_region(&[poly], &mut tris);
        assert_eq!(tris.len(), 3);
    }

    #[test]
    fn nested_rings_leave_a_hole() {
        // 外框 0..10，内孔 3..7：总面积 = 100 - 16，且没有三角形落在孔内。
        let outer = ring(&[[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]);
        let inner = ring(&[[3.0, 3.0], [7.0, 3.0], [7.0, 7.0], [3.0, 7.0]]);
        let mut tris = Vec::new();
        triangulate_region(&[outer, inner], &mut tris);
        assert!(!tris.is_empty());
        assert!((total_area(&tris) - 84.0).abs() < 1e-3, "area={}", total_area(&tris));
        for t in &tris {
            let c = centroid(t);
            let inside_hole = c[0] > 3.0001 && c[0] < 6.9999 && c[1] > 3.0001 && c[1] < 6.9999;
            assert!(!inside_hole, "孔内不应有三角形：centroid={c:?}");
        }
    }

    #[test]
    fn nested_rings_with_slanted_opening_keep_their_area() {
        // 回归：孔是斜边形状（五边形）时，梯形分解必须用带底/带顶的真实交点，
        // 否则斜边会被画成台阶，面积偏大。
        let outer = ring(&[
            [163.41663, 36.124878],
            [145.9905, 36.124878],
            [145.9905, 19.802198],
            [163.41663, 19.802198],
        ]);
        let inner = ring(&[
            [149.77878, 30.824213],
            [156.42934, 32.759377],
            [161.14365, 26.785612],
            [156.34515, 22.831148],
            [149.77878, 24.345625],
        ]);
        let mut tris = Vec::new();
        triangulate_region(&[outer, inner], &mut tris);
        let area = total_area(&tris);
        assert!((area - 206.5842).abs() < 0.5, "area={area}");
    }

    #[test]
    fn disjoint_islands_are_all_filled() {
        let a = ring(&[[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]]);
        let b = ring(&[[10.0, 0.0], [12.0, 0.0], [12.0, 2.0], [10.0, 2.0]]);
        let mut tris = Vec::new();
        triangulate_region(&[a, b], &mut tris);
        assert!((total_area(&tris) - 8.0).abs() < 1e-3, "area={}", total_area(&tris));
    }

    #[test]
    fn self_touching_ring_fills_both_lobes() {
        // 8 字形边界（在原点自接触）：even-odd 下两块都应被填充。
        let ring = ring(&[
            [0.0, 0.0],
            [-4.0, -4.0],
            [-4.0, 4.0],
            [0.0, 0.0],
            [4.0, -4.0],
            [4.0, 4.0],
        ]);
        let mut tris = Vec::new();
        triangulate_region(&[ring], &mut tris);
        let area = total_area(&tris);
        assert!((area - 32.0).abs() < 1e-2, "area={area}");
    }

    #[test]
    fn dense_collinear_ring_is_compressed_before_triangulation() {
        // 一条边采样成 500 个共线点：clean_ring 应把它压回拐点，三角化仍然正确。
        let mut pts = Vec::new();
        for i in 0..=500 {
            pts.push([i as f32, 0.0]);
        }
        for i in 0..=500 {
            pts.push([500.0, i as f32]);
        }
        for i in (0..=500).rev() {
            pts.push([i as f32, 500.0]);
        }
        for i in (0..=500).rev() {
            pts.push([0.0, i as f32]);
        }
        let cleaned = clean_ring(&pts).expect("cleaned");
        assert!(cleaned.len() <= 8, "cleaned={}", cleaned.len());
        let mut tris = Vec::new();
        triangulate_region(&[cleaned], &mut tris);
        assert!((total_area(&tris) - 250_000.0).abs() < 1.0, "area={}", total_area(&tris));
    }

    #[test]
    fn pattern_lines_fill_square() {
        let mut lines = Vec::new();
        let n = pattern_lines(
            &[ring(&[[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]])],
            std::f32::consts::FRAC_PI_4,
            4.0,
            &mut lines,
        );
        assert_eq!(n, lines.len());
        assert!(n >= 6);
    }

    #[test]
    fn pattern_lines_skip_hole() {
        // 图案线经过内孔时被 even-odd 切断：任何线段的中心都不应落在孔内。
        let outer = ring(&[[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]]);
        let inner = ring(&[[8.0, 8.0], [12.0, 8.0], [12.0, 12.0], [8.0, 12.0]]);
        let mut lines = Vec::new();
        let n = pattern_lines(
            &[outer, inner],
            std::f32::consts::FRAC_PI_4,
            2.0,
            &mut lines,
        );
        assert!(n > 0);
        for line in &lines {
            let mid = [(line.a[0] + line.b[0]) * 0.5, (line.a[1] + line.b[1]) * 0.5];
            let inside_hole = mid[0] > 8.001 && mid[0] < 11.999 && mid[1] > 8.001 && mid[1] < 11.999;
            assert!(!inside_hole, "图案线段穿过孔洞：mid={mid:?}");
        }
    }

    #[test]
    fn empty_and_degenerate_input_is_ignored() {
        assert!(clean_ring(&[]).is_none());
        assert!(clean_ring(&[[0.0, 0.0], [1.0, 1.0]]).is_none());
        let mut tris = Vec::new();
        triangulate_region(&[], &mut tris);
        let mut lines = Vec::new();
        assert_eq!(pattern_lines(&[], 0.7, 1.0, &mut lines), 0);
        assert!(tris.is_empty() && lines.is_empty());
    }
}
