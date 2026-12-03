//! 阶段六：INSERT/块实例展开的黄金断言（集成测试）。
//!
//! 覆盖单层插入、嵌套组合、缩放→旋转→平移语义、防环、预算截断、深度上限、
//! 缺块统计与非均匀缩放下 ARC/CIRCLE 的细分数量；另有一个用真实样图的
//! `#[ignore]` 黄金统计。构造的 `SceneData` 不依赖 DWG 字节流。

use std::f64::consts::FRAC_PI_2;

use dwg_rs::entities::{EntityColor, EntityGeom, EntityKind, Geometry, InsertGeom, SceneData};
use dwg_rs::scene::{BlockTable, ExpandOptions, ExpandedScene, Scene};

fn line(handle: u64, owner: u64, space: u8, start: [f64; 2], end: [f64; 2]) -> EntityGeom {
    let geometry = Geometry::Line {
        start: [start[0], start[1], 0.0],
        end: [end[0], end[1], 0.0],
    };
    EntityGeom {
        handle,
        owner,
        kind: EntityKind::Line,
        space,
        layer: 0,
            ltype: 0,
            ltype_scale: 1.0,
            lineweight: 0,
        color: EntityColor {
            aci: 256,
            true_color: None,
        },
        extrusion: [0.0, 0.0, 1.0],
        thickness: 0.0,
        geometry: geometry.clone(),
        raw_geometry: geometry,
    }
}

fn circle(handle: u64, owner: u64, space: u8, center: [f64; 2], radius: f64) -> EntityGeom {
    let geometry = Geometry::Circle {
        center: [center[0], center[1], 0.0],
        radius,
    };
    EntityGeom {
        handle,
        owner,
        kind: EntityKind::Circle,
        space,
        layer: 0,
            ltype: 0,
            ltype_scale: 1.0,
            lineweight: 0,
        color: EntityColor {
            aci: 256,
            true_color: None,
        },
        extrusion: [0.0, 0.0, 1.0],
        thickness: 0.0,
        geometry: geometry.clone(),
        raw_geometry: geometry,
    }
}

fn insert(
    handle: u64,
    owner: u64,
    space: u8,
    block_header: u64,
    position: [f64; 2],
    scale: [f64; 2],
    rotation: f64,
) -> InsertGeom {
    InsertGeom {
        handle,
        owner,
        space,
        layer: 0,
            ltype: 0,
            ltype_scale: 1.0,
            lineweight: 0,
        color: EntityColor {
            aci: 256,
            true_color: None,
        },
        position: [position[0], position[1], 0.0],
        scale: [scale[0], scale[1], 1.0],
        rotation,
        extrusion: [0.0, 0.0, 1.0],
        block_header,
        attribs: Vec::new(),
    }
}

fn scene(entities: Vec<EntityGeom>, inserts: Vec<InsertGeom>) -> Scene {
    let data = SceneData {
        entities,
        inserts,
        layers: Default::default(),
        texts: Default::default(),
        dimensions: Vec::new(),
        fills: Vec::new(),
        viewports: Vec::new(),
        stats: Default::default(),
    };
    let blocks = BlockTable::build(&data);
    Scene { data, blocks, linetypes: Default::default() }
}

fn assert_close(actual: f64, expected: f64, what: &str) {
    assert!(
        (actual - expected).abs() < 1e-6,
        "{what}: actual {actual} != expected {expected}"
    );
}

fn single_segment(expanded: &ExpandedScene) -> ([f64; 2], [f64; 2]) {
    assert_eq!(expanded.segments.len(), 1, "应只有一条线段");
    let s = &expanded.segments[0];
    (
        [f64::from(s.x0), f64::from(s.y0)],
        [f64::from(s.x1), f64::from(s.y1)],
    )
}

/// 单层插入：块内 (0,0)-(10,0) 平移到 (100,200)。
#[test]
fn single_insert_translates_coordinates() {
    let scene = scene(
        vec![line(10, 100, 0, [0.0, 0.0], [10.0, 0.0])],
        vec![insert(1, 0, 2, 100, [100.0, 200.0], [1.0, 1.0], 0.0)],
    );
    let expanded = scene.expand(ExpandOptions::default());
    let (a, b) = single_segment(&expanded);
    assert_close(a[0], 100.0, "a.x");
    assert_close(a[1], 200.0, "a.y");
    assert_close(b[0], 110.0, "b.x");
    assert_close(b[1], 200.0, "b.y");
    assert_eq!(expanded.stats.model_inserts, 1);
    assert_eq!(expanded.stats.expanded_entities, 1);
    assert_eq!(expanded.stats.segments, 1);
    assert_eq!(expanded.stats.max_depth, 1);
}

/// 变换顺序：先缩放、再旋转、最后平移。
/// 线段 (1,0)-(2,0)，缩放 (2,3)，旋转 90°，平移 (5,7) → (5,9)-(5,11)。
#[test]
fn insert_applies_scale_then_rotation_then_translation() {
    let scene = scene(
        vec![line(10, 100, 0, [1.0, 0.0], [2.0, 0.0])],
        vec![insert(1, 0, 2, 100, [5.0, 7.0], [2.0, 3.0], FRAC_PI_2)],
    );
    let expanded = scene.expand(ExpandOptions::default());
    let (a, b) = single_segment(&expanded);
    assert_close(a[0], 5.0, "a.x");
    assert_close(a[1], 9.0, "a.y");
    assert_close(b[0], 5.0, "b.x");
    assert_close(b[1], 11.0, "b.y");
}

/// 嵌套：模型 INSERT → 块 100（其中 INSERT (10,0)）→ 块 200 的线段。
#[test]
fn nested_inserts_compose() {
    let scene = scene(
        vec![line(10, 200, 0, [0.0, 1.0], [0.0, 2.0])],
        vec![
            insert(1, 100, 0, 200, [10.0, 0.0], [1.0, 1.0], 0.0),
            insert(2, 0, 2, 100, [0.0, 0.0], [1.0, 1.0], 0.0),
        ],
    );
    let expanded = scene.expand(ExpandOptions::default());
    let (a, b) = single_segment(&expanded);
    assert_close(a[0], 10.0, "a.x");
    assert_close(a[1], 1.0, "a.y");
    assert_close(b[0], 10.0, "b.x");
    assert_close(b[1], 2.0, "b.y");
    assert_eq!(expanded.stats.max_depth, 2);
    assert_eq!(expanded.stats.depth_histogram[2], 1);
    assert_eq!(expanded.stats.expanded_entities, 1);
    assert_eq!(expanded.stats.cycles, 0);
}

/// 多个模型空间 INSERT 引用同一块：各自独立变换，实体计数累加。
#[test]
fn two_model_inserts_of_same_block() {
    let scene = scene(
        vec![line(10, 100, 0, [0.0, 0.0], [1.0, 0.0])],
        vec![
            insert(1, 0, 2, 100, [0.0, 0.0], [1.0, 1.0], 0.0),
            insert(2, 0, 2, 100, [0.0, 10.0], [1.0, 1.0], 0.0),
        ],
    );
    let expanded = scene.expand(ExpandOptions::default());
    assert_eq!(expanded.segments.len(), 2);
    assert_eq!(expanded.stats.expanded_entities, 2);
    let mut ys: Vec<f64> = expanded
        .segments
        .iter()
        .map(|s| f64::from(s.y0))
        .collect();
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap());
    assert_close(ys[0], 0.0, "seg0.y");
    assert_close(ys[1], 10.0, "seg1.y");
}

/// 自引用块：路径中出现同一块头即短路，不无限递归。
#[test]
fn cyclic_block_reference_is_broken() {
    let scene = scene(
        Vec::new(),
        vec![
            insert(1, 300, 0, 300, [0.0, 0.0], [1.0, 1.0], 0.0),
            insert(2, 0, 2, 300, [0.0, 0.0], [1.0, 1.0], 0.0),
        ],
    );
    let expanded = scene.expand(ExpandOptions::default());
    assert_eq!(expanded.segments.len(), 0);
    assert!(expanded.stats.cycles > 0, "应检测到自引用环");
    assert!(!expanded.stats.truncated);
}

/// 互引用块 A→B→A 同样被环检测截断。
#[test]
fn mutually_cyclic_blocks_are_broken() {
    let scene = scene(
        Vec::new(),
        vec![
            insert(1, 100, 0, 200, [0.0, 0.0], [1.0, 1.0], 0.0),
            insert(2, 200, 0, 100, [0.0, 0.0], [1.0, 1.0], 0.0),
            insert(3, 0, 2, 100, [0.0, 0.0], [1.0, 1.0], 0.0),
        ],
    );
    let expanded = scene.expand(ExpandOptions::default());
    assert_eq!(expanded.segments.len(), 0);
    assert!(expanded.stats.cycles > 0);
}

/// 预算截断：budget=3，顶层 INSERT 占 1，块内 3 条线段只展开 2 条。
#[test]
fn budget_truncates_expansion() {
    let scene = scene(
        vec![
            line(10, 400, 0, [0.0, 0.0], [1.0, 0.0]),
            line(11, 400, 0, [0.0, 1.0], [1.0, 1.0]),
            line(12, 400, 0, [0.0, 2.0], [1.0, 2.0]),
        ],
        vec![insert(1, 0, 2, 400, [0.0, 0.0], [1.0, 1.0], 0.0)],
    );
    let mut options = ExpandOptions::default();
    options.budget = 3;
    let expanded = scene.expand(options);
    assert!(expanded.stats.truncated, "应标记截断");
    assert_eq!(expanded.stats.expanded_entities, 2);
    assert_eq!(expanded.segments.len(), 2);
}

/// 深度上限：三层块链在 max_depth=2 时截断。
#[test]
fn depth_limit_truncates_chain() {
    let scene = scene(
        vec![line(10, 300, 0, [0.0, 0.0], [1.0, 0.0])],
        vec![
            insert(1, 200, 0, 300, [0.0, 0.0], [1.0, 1.0], 0.0),
            insert(2, 100, 0, 200, [0.0, 0.0], [1.0, 1.0], 0.0),
            insert(3, 0, 2, 100, [0.0, 0.0], [1.0, 1.0], 0.0),
        ],
    );
    let mut options = ExpandOptions::default();
    options.max_depth = 2;
    let expanded = scene.expand(options);
    assert!(expanded.stats.truncated, "应因深度上限截断");
    assert_eq!(expanded.segments.len(), 0);
    assert_eq!(expanded.stats.expanded_entities, 0);
}

/// 引用不存在的块头：计入 missing_blocks，不产生几何。
#[test]
fn missing_block_is_reported() {
    let scene = scene(
        Vec::new(),
        vec![insert(1, 0, 2, 999, [0.0, 0.0], [1.0, 1.0], 0.0)],
    );
    let expanded = scene.expand(ExpandOptions::default());
    assert_eq!(expanded.segments.len(), 0);
    assert_eq!(expanded.stats.missing_blocks, 1);
}

/// 模型空间实体不参与变换，坐标保持原样。
#[test]
fn model_space_entities_are_not_transformed() {
    let scene = scene(vec![line(10, 0, 2, [-3.0, 4.0], [5.0, -6.0])], Vec::new());
    let expanded = scene.expand(ExpandOptions::default());
    let (a, b) = single_segment(&expanded);
    assert_close(a[0], -3.0, "a.x");
    assert_close(a[1], 4.0, "a.y");
    assert_close(b[0], 5.0, "b.x");
    assert_close(b[1], -6.0, "b.y");
    assert_eq!(expanded.stats.model_entities, 1);
}

/// ARC/CIRCLE 在块内按块坐标细分，再整体仿射到模型空间：非均匀缩放得到椭圆，
/// 段数保持块内细分结果（默认 CIRCLE 72 段），端点落在缩放后的椭圆上。
#[test]
fn circle_under_nonuniform_scale_stays_ellipse() {
    let scene = scene(
        vec![circle(10, 100, 0, [0.0, 0.0], 1.0)],
        vec![insert(1, 0, 2, 100, [100.0, 0.0], [2.0, 3.0], 0.0)],
    );
    let expanded = scene.expand(ExpandOptions::default());
    assert!(expanded.segments.len() >= 8, "圆细分段数过少：{}", expanded.segments.len());
    for s in &expanded.segments {
        let dx = f64::from(s.x0) - 100.0;
        let dy = f64::from(s.y0);
        // 椭圆判别式：((x-100)/2)^2 + (y/3)^2 = 1
        let e = (dx / 2.0).powi(2) + (dy / 3.0).powi(2);
        assert!((e - 1.0).abs() < 1e-4, "端点 {dx},{dy} 不在椭圆上：{e}");
    }
    assert_eq!(expanded.stats.segments_by_kind[2], expanded.segments.len());
}

/// 真实样图黄金统计（默认正确小弧几何）。样图缺失时跳过。
#[test]
#[ignore = "依赖本机样图 AC-02-D_t8.dwg，手动运行"]
fn ac02d_default_expansion_golden() {
    let dir = std::env::var_os("DWG_SAMPLES_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("示例文件"));
    let path = dir.join("AC-02-D_t8.dwg");
    if !path.exists() {
        eprintln!("跳过：未找到样图 {}", path.display());
        return;
    }
    let data = std::fs::read(&path).expect("读取样图");
    let scene = Scene::decode(&data).expect("解码样图");
    let expanded = scene.expand(ExpandOptions::default());
    let stats = &expanded.stats;
    assert_eq!(stats.model_inserts, 50, "模型空间 INSERT 数");
    assert_eq!(stats.model_entities, 220, "模型空间四类实体数");
    assert_eq!(stats.expanded_entities, 164_940, "展开实体数");
    assert_eq!(stats.segments, 1_186_807, "展开段数（默认小弧）");
    assert_eq!(stats.segments_by_kind[0], 123_531, "LINE 段");
    assert_eq!(stats.segments_by_kind[1], 388_774, "ARC 段");
    assert_eq!(stats.segments_by_kind[2], 203_688, "CIRCLE 段");
    assert_eq!(stats.segments_by_kind[3], 470_814, "LWPOLYLINE 段");
    assert_eq!(stats.max_depth, 6, "最大嵌套深度");
    assert_eq!(stats.cycles, 0, "无环");
    assert!(!stats.truncated, "未截断");
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    for s in &expanded.segments {
        for (x, y) in [(s.x0, s.y0), (s.x1, s.y1)] {
            let (x, y) = (f64::from(x), f64::from(y));
            min[0] = min[0].min(x);
            min[1] = min[1].min(y);
            max[0] = max[0].max(x);
            max[1] = max[1].max(y);
        }
    }
    let close = |a: f64, b: f64| (a - b).abs() < 1.0;
    assert!(
        close(min[0], -343_559.5) && close(min[1], -239_982.1),
        "bbox 下界 {min:?}"
    );
    assert!(
        close(max[0], 139_276.0) && close(max[1], 297_951.9),
        "bbox 上界 {max:?}"
    );
}
