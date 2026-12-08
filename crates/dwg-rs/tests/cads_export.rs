//! 阶段五：DWG → 几何 → .cads 直出的集成测试。
//!
//! 依赖 ~/示例文件 下的 8 个样图（可用 DWG_SAMPLES_DIR 覆盖）。

use std::path::PathBuf;

use dwg_rs::scene::{ExpandOptions, Scene};
use dwg_rs::{decode_entities, inspect_path, tess, EntityKind, Geometry};

fn samples_dir() -> PathBuf {
    std::env::var_os("DWG_SAMPLES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("示例文件"))
}

fn sample(name: &str) -> PathBuf {
    samples_dir().join(name)
}

/// 8 个样图的黄金统计：(文件名, 实体数, LINE, ARC, CIRCLE, LWPOLYLINE, 段数)。
///
/// 段数由 `TessOptions::default()` 的弦高容差（0.5 世界单位）唯一决定。此前实现另有
/// 1°/3° 离散角上限，会覆盖容差、让每个圆恒为 360 段；该上限已移除（见 tess.rs），
/// 因此下列段数比旧值小 3–54 倍。实体数与各类型计数未变。
const GOLDEN: &[(&str, usize, usize, usize, usize, usize, usize)] = &[
    ("AC-02-D_t8.dwg", 67_998, 50_709, 4_233, 874, 12_182, 169_232),
    ("AC-02-ES_t8.dwg", 11_983, 7_524, 96, 20, 4_343, 22_420),
    ("AC-02-M_t8.dwg", 7_973, 5_035, 196, 65, 2_677, 32_429),
    ("AC-02-N_t8.dwg", 790, 557, 41, 19, 173, 2_312),
    ("DG9洞门加固4种布桩.dwg", 497, 235, 5, 154, 103, 1_119),
    (
        "cityD-ics.dwg",
        10_093,
        9_158,
        391,
        46,
        498,
        66_795,
    ),
    (
        "cityC-plan.dwg",
        573,
        398,
        36,
        1,
        138,
        9_402,
    ),
    ("station-out.dwg", 1_770, 1_335, 270, 17, 148, 12_406),
];

#[test]
fn eight_samples_tessellate_to_golden_counts() {
    for &(name, entities, line, arc, circle, lwp, segments) in GOLDEN {
        let path = sample(name);
        if !path.exists() {
            eprintln!("跳过不存在的样图：{}", path.display());
            continue;
        }
        let info = inspect_path(&path).expect("inspect");
        let data = std::fs::read(&path).expect("read");
        let geom = decode_entities(&data).expect("decode entities");
        assert_eq!(geom.len(), entities, "{name} 实体数");
        let (strokes, stats) = tess::tessellate_with_stats(&geom, tess::TessOptions::default());
        assert_eq!(stats.entities_by_kind, [line, arc, circle, lwp], "{name} 各类型实体数");
        assert_eq!(strokes.len(), segments, "{name} 段数");
        assert_eq!(stats.segments, segments, "{name} stats.segments");
        let bounds = tess::bounds_of(&strokes).expect("bounds");
        assert!(bounds.max_x >= bounds.min_x && bounds.max_y >= bounds.min_y);
        assert!(info.sections.iter().any(|s| !s.name.is_empty()));
    }
}

#[test]
fn ac1024_direct_cads_header_chunks_and_segments() {
    let path = sample("AC-02-D_t8.dwg");
    if !path.exists() {
        eprintln!("跳过不存在的样图：{}", path.display());
        return;
    }
    let data = std::fs::read(&path).expect("read");
    let scene = Scene::decode(&data).expect("decode scene");
    let expanded = scene.expand(ExpandOptions::default());
    let strokes = expanded.segments.clone();
    let bounds = tess::bounds_of(&strokes).expect("bounds");
    assert_eq!(strokes.len(), 353_266);

    let out = std::env::temp_dir().join("dwg_rs_ac02d_export.cads");
    let stats = cads::write_segments(&out, &strokes, bounds).expect("write cads");
    assert_eq!(stats.chunks, 252);
    assert_eq!(stats.segs, 353_266);
    assert_eq!(stats.bytes, 8_488_528);

    let cads = cads::Cads::open(&out).expect("open cads");
    assert_eq!(cads.header.version, 3);
    assert_eq!(cads.header.chunk_count, 252);
    assert_eq!(cads.header.data_off, 64 + 40 * 252);
    let total: u32 = cads.chunks.iter().map(|c| c.segs).sum();
    assert_eq!(total, 353_266);
    // 每个 chunk 的段偏移必须连续且不越界。
    let mut cursor = 0u64;
    for c in &cads.chunks {
        assert_eq!(c.off, cursor);
        cursor += u64::from(c.length);
    }
    assert!(cads.header.data_off + cursor <= stats.bytes);

    let _ = std::fs::remove_file(out);
}

#[test]
fn line_coordinates_and_arc_radius_are_preserved() {
    let path = sample("AC-02-D_t8.dwg");
    if !path.exists() {
        eprintln!("跳过不存在的样图：{}", path.display());
        return;
    }
    let data = std::fs::read(&path).expect("read");
    let geom = decode_entities(&data).expect("decode");

    // 首条 LINE（handle 58）：坐标与图层/颜色必须按位流原值保留。
    let line = geom
        .iter()
        .find(|e| e.kind == EntityKind::Line && e.handle == 58)
        .expect("handle 58 LINE");
    assert_eq!(line.layer, 6);
    assert_eq!(line.color.aci, 256);
    match &line.raw_geometry {
        Geometry::Line { start, end } => {
            assert!((start[0] + 84_694.403_453_158_7).abs() < 1e-9);
            assert!((start[1] - 73_034.231_241_414_48).abs() < 1e-9);
            assert!((end[0] + 59_943.095_545_853_11).abs() < 1e-9);
            assert!((end[1] - 73_034.231_241_414_48).abs() < 1e-9);
        }
        other => panic!("handle 58 不是 LINE: {other:?}"),
    }

    // 首条 ARC（handle 2730）的半径/角度必须原样保留，细分点落在该圆上。
    let arc = geom
        .iter()
        .find(|e| e.kind == EntityKind::Arc && e.handle == 2730)
        .expect("handle 2730 ARC");
    let (center, radius) = match &arc.raw_geometry {
        Geometry::Arc { center, radius, .. } => (*center, *radius),
        other => panic!("handle 2730 不是 ARC: {other:?}"),
    };
    assert!((radius - 50.0).abs() < 1e-9, "半径 {radius}");
    let (strokes, stats) = tess::tessellate_with_stats(
        std::slice::from_ref(arc),
        tess::TessOptions::default(),
    );
    assert!(!strokes.is_empty() && stats.segments == strokes.len());
    for s in &strokes {
        for p in [[s.x0 as f64, s.y0 as f64], [s.x1 as f64, s.y1 as f64]] {
            let d = ((p[0] - center[0]).powi(2) + (p[1] - center[1]).powi(2)).sqrt();
            assert!((d - radius).abs() < 1e-6 * radius.max(1.0), "点不在圆上: {p:?} d={d}");
        }
    }

    // OCS 挤出方向为默认 (0,0,1) 的实体，WCS 与原始坐标一致。
    assert_eq!(arc.extrusion, [0.0, 0.0, 1.0]);
}

/// 8 个样图模型空间展开后的黄金统计：(文件名, 展开实体数, LINE, ARC, CIRCLE, LWPOLYLINE, 段数)。
///
/// `expand` 走自适应路径：容差 = bbox 对角线 / 2000（等效「总览 1px」）。此前实现有
/// 1° 离散角上限把容差完全盖住，每个圆恒为 360 段；移除后段数由容差决定，
/// 曲线密集的图段数显著下降（D 9.7×、ES 6.5×、M 5.7×、DG9 41×），纯直线图（N）不变。
/// 展开实体数与各类型计数未变。
const GOLDEN_EXPANDED: &[(&str, usize, usize, usize, usize, usize, usize)] = &[
    ("AC-02-D_t8.dwg", 165_474, 123_866, 14_205, 2_829, 24_574, 353_266),
    ("AC-02-ES_t8.dwg", 407_375, 231_455, 22_851, 9, 153_060, 765_520),
    ("AC-02-M_t8.dwg", 13_977, 9_085, 680, 284, 3_928, 56_093),
    ("AC-02-N_t8.dwg", 210, 151, 0, 0, 59, 331),
    ("DG9洞门加固4种布桩.dwg", 844, 524, 30, 154, 136, 1_560),
    (
        "cityD-ics.dwg",
        10_726,
        10_065,
        273,
        35,
        353,
        64_601,
    ),
    (
        "cityC-plan.dwg",
        542,
        372,
        36,
        0,
        134,
        9_012,
    ),
    ("station-out.dwg", 34, 8, 0, 0, 26, 214),
];

#[test]
fn eight_samples_expand_to_golden_counts() {
    for &(name, entities, line, arc, circle, lwp, segments) in GOLDEN_EXPANDED {
        let path = sample(name);
        if !path.exists() {
            eprintln!("跳过不存在的样图：{}", path.display());
            continue;
        }
        let data = std::fs::read(&path).expect("read");
        let scene = Scene::decode(&data).expect("scene");
        let expanded = scene.expand(ExpandOptions::default());
        assert_eq!(expanded.stats.expanded_entities, entities, "{name} 展开实体数");
        assert_eq!(
            expanded.stats.entities_by_kind,
            [line, arc, circle, lwp],
            "{name} 各类型实体数"
        );
        assert_eq!(expanded.segments.len(), segments, "{name} 段数");
        assert_eq!(expanded.stats.segments, segments, "{name} stats.segments");
        assert!(expanded.stats.cycles == 0);
        assert!(!expanded.stats.truncated);
        assert!(expanded.stats.max_depth <= 12);
    }
}
