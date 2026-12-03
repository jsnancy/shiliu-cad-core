//! 真实样例回归：用 testdata/dxf 下 5 个 ezdxf 示例 DXF 验证解析、场景构建与 `.cads` 写入。

use std::path::{Path, PathBuf};

use dxf_rs::{
    build_scene, parse_bytes, Geom, SceneOptions, DEFAULT_MAX_DEPTH,
};

fn sample(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../testdata/dxf")
        .join(name)
}

fn load(name: &str) -> dxf_rs::Doc {
    let path = sample(name);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("read {path:?}: {e}"));
    parse_bytes(&bytes).unwrap_or_else(|e| panic!("parse {path:?}: {e}"))
}

fn scene(doc: &dxf_rs::Doc) -> dxf_rs::BuiltScene {
    build_scene(
        doc,
        &SceneOptions {
            max_depth: DEFAULT_MAX_DEPTH,
            ..SceneOptions::default()
        },
    )
}

/// 写到临时目录并读回，返回 (stats, 解析后的 Cads)。
fn roundtrip(scene: &dxf_rs::BuiltScene, tag: &str) -> (cads::WriteStats, cads::Cads) {
    let dir = std::env::temp_dir().join(format!("dxf-rs-tests-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{tag}.cads"));
    let stats = scene.write_cads(&path).expect("write_cads");
    let cads = cads::Cads::open(&path).expect("open cads");
    (stats, cads)
}

fn colors_of(scene: &dxf_rs::BuiltScene) -> std::collections::BTreeSet<u32> {
    let mut set: std::collections::BTreeSet<u32> = scene.segments.iter().map(|s| s.color).collect();
    set.extend(scene.texts.iter().map(|t| t.color));
    set
}

#[test]
fn minimal_dxf_is_empty_scene() {
    let doc = load("Minimal_DXF_AC1009.dxf");
    assert_eq!(doc.stats.sections, vec!["ENTITIES".to_string()]);
    assert!(doc.entities.is_empty(), "Minimal 只有 ENTITIES 结构，无实体");
    let scene = scene(&doc);
    assert!(scene.is_empty());
    assert!(scene.bounds().is_none());
    // 空场景也写合法 .cads：64B 头 + 0 个 chunk。
    let (stats, cads) = roundtrip(&scene, "minimal");
    assert_eq!(stats.chunks, 0);
    assert_eq!(stats.bytes, 64);
    assert_eq!(cads.total_segs(), 0u64);
    assert_eq!(cads.total_texts(), 0u64);
}

#[test]
fn colors_uses_aci_and_true_color() {
    let doc = load("colors.dxf");
    assert_eq!(doc.version.as_deref(), Some("AC1032"));
    assert_eq!(doc.insunits, 1);
    assert_eq!(doc.entities.len(), 28);
    assert_eq!(doc.blocks.len(), 6);

    let scene = scene(&doc);
    // 4 个 INSERT（BLOCK2 内 3 条实体）展开后段数远大于实体数。
    assert!(scene.segments.len() > 6000, "segs={}", scene.segments.len());
    assert_eq!(scene.texts.len(), 30);

    let colors = colors_of(&scene);
    // ACI 170 = BLUE 图层，ACI 10 = RED 图层，ACI 2 = INSERT 的 62=2（黄色）。
    assert!(colors.contains(&0xFF00_00FF), "BLUE(ACI 170) 缺失: {colors:?}");
    assert!(colors.contains(&0xFFFF_0000), "RED(ACI 10) 缺失: {colors:?}");
    assert!(colors.contains(&0xFFFF_FF00), "62=2 覆盖 BYBLOCK 的黄色缺失");
    // 420=15886114 → 0xF27922 真彩（BYOBJECT 圆）。
    assert!(
        colors.contains(&(0xFF00_0000 | 15_886_114)),
        "420=15886114 的真彩缺失: {colors:?}"
    );
    // 图层 BYLAYER 解析：BLUE 层上的圆取 170，而不是默认白（白只来自 BYBLOCK/默认实体）。
    assert!(colors.contains(&0xFFFF_FFFF));

    let (stats, cads) = roundtrip(&scene, "colors");
    assert!(stats.chunks > 0);
    assert_eq!(cads.total_segs(), scene.segments.len() as u64);
    assert_eq!(cads.total_texts() as usize, scene.texts.len());
    assert!(cads.header.min_x.is_finite() && cads.header.max_x >= cads.header.min_x);
}

#[test]
fn text_alignment_anchors_and_rotations() {
    let doc = load("text_alignments.dxf");
    assert_eq!(doc.version.as_deref(), Some("AC1018"));
    let scene = scene(&doc);
    assert_eq!(scene.texts.len(), 16);
    assert!(scene.fills.is_empty());

    let find = |needle: &str| -> &cads::TextRecord {
        scene
            .texts
            .iter()
            .find(|t| t.text.starts_with(needle))
            .unwrap_or_else(|| panic!("文本 {needle} 缺失"))
    };

    // 顶部三行：y=10、h=0.2，anchor 0/1/2。
    let left = find("TOP_LEFT");
    assert_eq!(left.anchor, 0);
    assert!((left.x - 0.0).abs() < 1e-4);
    // 73=3(TOP)：基线 = 锚点 y - 字高。
    assert!((left.y - 9.8).abs() < 1e-4, "y={}", left.y);
    assert!((left.h - 0.2).abs() < 1e-5);

    let center = find("TOP_CENTER");
    assert_eq!(center.anchor, 1);
    assert!((center.x - 5.0).abs() < 1e-4);

    let right = find("TOP_RIGHT");
    assert_eq!(right.anchor, 2);
    assert!((right.x - 10.0).abs() < 1e-4);

    // 73=2(MIDDLE)：基线 = 锚点 - h/2。
    let mid = find("MIDDLE_LEFT");
    assert!((mid.y - 4.9).abs() < 1e-4, "y={}", mid.y);

    // 72=4：水平+垂直都居中。
    let middle = scene
        .texts
        .iter()
        .find(|t| t.text == "MIDDLE")
        .expect("MIDDLE 文本缺失");
    assert_eq!(middle.anchor, 1);
    assert!((middle.x - 15.0).abs() < 0.5, "x={}", middle.x);
    assert!((middle.y - 13.75).abs() < 0.5, "y={}", middle.y);

    // ALIGNED/FITTED：按 10/11 两点求旋转角。
    let aligned = find("ALIGNED-TEXT");
    assert_eq!(aligned.anchor, 0);
    let deg = aligned.rot.to_degrees();
    assert!((deg - 14.036).abs() < 1.0, "aligned rot={deg}");
    assert!((aligned.x - 15.0).abs() < 0.5 && (aligned.y - 0.0).abs() < 0.5);

    let fitted = find("FITTED-TEXT");
    let deg = fitted.rot.to_degrees();
    assert!((deg + 14.036).abs() < 1.0, "fitted rot={deg}");
}

#[test]
fn hatches_emit_one_multi_ring_fill_per_hatch() {
    let doc = load("hatches_1.dxf");
    assert_eq!(doc.version.as_deref(), Some("AC1032"));
    let scene = scene(&doc);
    assert_eq!(scene.segments.len(), 582);
    // 10 个 HATCH 对象，共 19 条边界路径；现在每个 HATCH 出一条多环记录。
    assert_eq!(scene.fills.len(), 10, "一条 HATCH 一条填充记录");
    assert_eq!(scene.stats.hatch_fills, 10);
    let rings: usize = scene.fills.iter().map(|f| f.ring_count()).sum();
    assert_eq!(rings, 19, "10 个 HATCH 共 19 条边界路径（环）");
    assert!(
        scene.fills.iter().filter(|f| f.ring_count() > 1).count() >= 5,
        "多数 HATCH 含嵌套边界"
    );

    for fill in &scene.fills {
        assert_eq!(fill.alpha, 0, "样例全是 solid 填充");
        assert!((fill.spacing - 0.0).abs() < 1e-9);
        for ring in &fill.rings {
            assert!(ring.len() >= 3, "环至少 3 点");
            let n = ring.len();
            let first = ring[0];
            let last = ring[n - 1];
            assert!(
                (first[0] - last[0]).abs() > 1e-9 || (first[1] - last[1]).abs() > 1e-9,
                "首尾不应重复"
            );
        }
    }
    // 有带圆弧的边界路径（bulge 展开后 260+ 点）。
    assert!(scene.fills.iter().any(|f| f.total_points() > 200));

    let (_, cads) = roundtrip(&scene, "hatches");
    assert_eq!(cads.total_fills(), 10u64);
    assert_eq!(cads.total_segs(), 582u64);
    // 往返后多环结构保持不变。
    let back: Vec<_> = (0..cads.chunks.len()).flat_map(|i| cads.fills(i)).collect();
    assert_eq!(back.len(), 10);
    assert_eq!(back.iter().map(|f| f.ring_count()).sum::<usize>(), 19);
    assert!(back.iter().any(|f| f.ring_count() == 4));
}

#[test]
fn columns_parse_blocks_texts_and_polylines() {
    let doc = load("columns_R2007.dxf");
    assert_eq!(doc.version.as_deref(), Some("AC1021"));
    assert_eq!(doc.insunits, 4);
    assert_eq!(doc.blocks.len(), 6);
    assert_eq!(doc.layers.len(), 1);
    assert_eq!(doc.ltypes.len(), 3);
    // ENTITIES 段里 30 条 LWPOLYLINE + 39 条 MTEXT。
    assert_eq!(doc.entities.len(), 69);

    let scene = scene(&doc);
    assert_eq!(scene.segments.len(), 120);
    assert_eq!(scene.texts.len(), 38, "39 条 MTEXT 中 1 条为空白被跳过");
    assert!(scene.fills.is_empty());
    assert!(scene.stats.inserts == 0);

    // 多行 MTEXT：`\P` 已转换成换行，且按 41 宽度折行后不出现超长行。
    assert!(scene.texts.iter().any(|t| t.text.contains('\n')));
    assert!(scene.texts.iter().all(|t| t.text.lines().count() <= 8));

    let (stats, cads) = roundtrip(&scene, "columns");
    assert!(stats.chunks > 0);
    assert_eq!(cads.total_segs(), scene.segments.len() as u64);
    assert_eq!(cads.total_texts() as usize, scene.texts.len());
}

#[test]
fn minimal_unsupported_entity_still_parses() {
    // 最小文件 + 一个未知实体（SPLINE 暂不支持）不应报错，只计入 stats.unknown。
    let src = "0\nSECTION\n2\nENTITIES\n0\nSPLINE\n8\n0\n10\n0\n20\n0\n0\nLINE\n8\n0\n10\n0\n20\n0\n11\n10\n21\n10\n0\nENDSEC\n0\nEOF\n";
    let doc = dxf_rs::parse_str(src).expect("parse");
    assert_eq!(doc.entities.len(), 1);
    assert_eq!(doc.entities[0].geom.kind(), "LINE");
    assert_eq!(doc.stats.unknown.get("SPLINE"), Some(&1));
    let scene = build_scene(&doc, &SceneOptions::default());
    assert_eq!(scene.segments.len(), 1);
}

#[test]
fn minsert_expands_grid_and_repeats_attribs() {
    // 额外样例（ezdxf examples_dxf）：5x5 MINSERT + 3 个 ATTRIB + 块内 1 圆 1 多段线。
    let doc = load("multi_insert_with_attribs.dxf");
    assert_eq!(doc.entities.len(), 1);
    assert!(matches!(doc.entities[0].geom, Geom::Insert(_)));
    assert_eq!(doc.blocks.len(), 3);

    let scene = scene(&doc);
    assert_eq!(scene.stats.inserts, 1);
    assert!(scene.segments.len() > 9000, "segs={}", scene.segments.len());
    // 每个阵列单元重复 3 条属性文本。
    assert_eq!(scene.texts.len(), 75);
    assert!(scene.texts.iter().all(|t| t.h > 0.0 && !t.text.is_empty()));

    let (_, cads) = roundtrip(&scene, "minsert");
    assert_eq!(cads.total_texts() as usize, scene.texts.len());
}

#[test]
fn byblock_inside_insert_takes_insert_color() {
    // INSERT 62=2（黄），块内实体 62=0(BYBLOCK) → 黄色。
    let src = "\
0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n2\nBLK\n8\n0\n10\n0\n20\n0\n0\nLINE\n8\n0\n62\n0\n10\n0\n20\n0\n11\n1\n21\n0\n0\nENDBLK\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n0\nINSERT\n2\nBLK\n8\n0\n62\n2\n10\n5\n20\n5\n0\nENDSEC\n0\nEOF\n";
    let doc = dxf_rs::parse_str(src).expect("parse");
    assert_eq!(doc.entities.len(), 1);
    assert!(matches!(doc.entities[0].geom, Geom::Insert(_)));
    let scene = scene(&doc);
    assert_eq!(scene.segments.len(), 1);
    assert_eq!(scene.segments[0].color, 0xFFFF_FF00);
    // 坐标：块内 (0,0)-(1,0) + INSERT 位置 (5,5)。
    let s = &scene.segments[0];
    assert!((s.x0 - 5.0).abs() < 1e-5 && (s.y0 - 5.0).abs() < 1e-5);
    assert!((s.x1 - 6.0).abs() < 1e-5);
}
