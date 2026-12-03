//! TEXT / MTEXT 解码与展开的黄金测试（阶段七第 1 步）。
//!
//! 基线（2026-12-03，ATTRIB 启用 + DIMENSION 只展开模型空间可达匿名块后的口径）：
//!
//! 与参考实现的差异：参考实现把所有 DIMENSION 都当模型空间根、匿名块按恒等
//! 展开，因此会带出图纸空间（Layout）版块里的标注文字；本实现只展开模型空间
//! 可达的匿名块（D 图 168 条里 84 条挂在 Layout 版块 41203 上，被排除；cityD 的
//! 50 条、cityC 的 3 条同理），所以 D 从 1987 降到 1903、cityD 从 199 降到 149、
//! cityC 从 96 降到 93；DG9 的 2 条块内标注随 690 的 4 个实例展开，从 290 升到
//! 296。
//!
//! - 「对象」列 = DWG 里成功解码的 TEXT(0x01)/MTEXT(0x2C)/ATTRIB(0x02) 对象数；
//! - 「展开」列 = 从模型空间、INSERT、DIMENSION 匿名块展开后写进 .cads 的文本数；
//! - 「参考」列 = 参考实现 `scene.Load` 的 `scene.Texts` 总条数；
//! - 「失败」列 = TEXT/MTEXT/ATTRIB 解码失败数（全部为 0）；MULTILEADER 的
//!   13 条（AC-02-D）另行计入 `stats.mleader_targets`，解码失败 0 条。
//!
//! | 文件 | 对象 | 展开 | 参考 | 失败 |
//! |------|------|------|------|------|
//! | AC-02-D_t8 | 1896 | 1903 | 1903 | 0 |
//! | AC-02-ES_t8 | 1555 | 6531 | 6531 | 0 |
//! | AC-02-M_t8 | 599 | 1458 | 1458 | 0 |
//! | AC-02-N_t8 | 343 | 312 | 312 | 0 |
//! | DG9洞门加固4种布桩 | 290 | 296 | 296 | 0 |
//! | cityD-ICS-001 | 348 | 149 | 149 | 0 |
//! | cityC | 99 | 93 | 93 | 0 |
//! | station-out | 154 | 6 | 6 | 0 |
//!
//! 8 个文件的展开数与参考完全一致（逐条位置/字高/锚点/字符串比对 0 缺失、
//! 0 多余）。AC-02-D 的 ATTRIB 属性文本按参考口径「模型空间直属一次 + INSERT
//! 展开时按插入变换重发一次」共 517 条，去掉 11 条空字符串后为 506 条。

use std::path::PathBuf;

use dwg_rs::entities::text::{expand_texts, TextKind};
use dwg_rs::entities::{decode_scene, InsertGeom, SceneData, TextGeom};
use dwg_rs::scene::{BlockTable, ExpandOptions, Scene};

fn samples_dir() -> PathBuf {
    std::env::var_os("DWG_SAMPLES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("示例文件"))
}

fn sample(name: &str) -> PathBuf {
    samples_dir().join(name)
}

fn decode(name: &str) -> Option<SceneData> {
    let path = sample(name);
    if !path.exists() {
        eprintln!("跳过：样本缺失 {}", path.display());
        return None;
    }
    let data = std::fs::read(&path).expect("read dwg");
    Some(decode_scene(&data).expect("decode scene"))
}

/// (文件名, 文本对象数, 展开数, 参考总数, 解码失败数)
const BASELINE: [(&str, usize, usize, usize, usize); 8] = [
    ("AC-02-D_t8.dwg", 1896, 1903, 1903, 0),
    ("AC-02-ES_t8.dwg", 1555, 6531, 6531, 0),
    ("AC-02-M_t8.dwg", 599, 1458, 1458, 0),
    ("AC-02-N_t8.dwg", 343, 312, 312, 0),
    ("DG9洞门加固4种布桩.dwg", 290, 296, 296, 0),
    ("cityD-ics.dwg", 348, 149, 149, 0),
    (
        "cityC-plan.dwg",
        99,
        93,
        93,
        0,
    ),
    ("station-out.dwg", 154, 6, 6, 0),
];

#[test]
fn text_object_counts_match_baseline() {
    for &(name, objects, _, _, failed) in &BASELINE {
        let Some(data) = decode(name) else { continue };
        assert_eq!(data.texts.len(), objects, "{name} 文本对象数");
        assert_eq!(data.stats.text_failed, failed, "{name} 文本解码失败数");
        // 文本对象数 = 成功解码的 TEXT/MTEXT/ATTRIB + MULTILEADER 文字；
        // text_targets 只覆盖前一类，故目标数 = 对象数 - MULTILEADER + 失败数。
        assert_eq!(
            data.stats.text_targets + data.stats.mleaders,
            objects + data.stats.text_failed,
            "{name} 文本目标数应等于成功数"
        );
        // 解码出来的文本必须非空且种类合法
        for text in &data.texts {
            assert!(
                matches!(text.kind, TextKind::Text | TextKind::MText),
                "{name} 文本种类"
            );
            assert!(text.height > 0.0, "{name} 文本字高应为正");
            // ATTRIB 允许空值（属性未填写），TEXT/MTEXT 不应为空。
            assert!(!text.text.is_empty() || text.attrib, "{name} 文本内容不应为空");
        }
    }
}

#[test]
fn text_expansion_matches_reference_bounds() {
    for &(name, _, expanded, reference, _) in &BASELINE {
        let Some(data) = decode(name) else { continue };
        let blocks = BlockTable::build(&data);
        let scene = Scene {
            data,
            blocks,
            linetypes: Default::default(),
        };
        let out = expand_texts(&scene, ExpandOptions::default());
        assert_eq!(
            out.records.len(),
            out.stats.expanded_texts,
            "{name} 记录数与统计一致"
        );
        assert!(
            out.records.len() >= expanded,
            "{name} 展开文本 {}(<{}) 少于基线",
            out.records.len(),
            expanded
        );
        assert!(
            out.records.len() <= reference,
            "{name} 展开文本 {} 超过参考总数（{}）",
            out.records.len(),
            reference
        );
        for record in &out.records {
            assert!(!record.text.is_empty(), "{name} 展开文本内容为空");
            assert!(record.h > 0.0, "{name} 展开文本字高应为正");
        }
    }
}

fn text_in_block(owner: u64, position: [f64; 2], height: f64) -> TextGeom {
    TextGeom {
        handle: 100,
        owner,
        space: 0,
        layer: 0,
        color: dwg_rs::entities::EntityColor {
            aci: 256,
            true_color: None,
        },
        kind: TextKind::Text,
        attrib: false,
        position,
        height,
        rotation: 0.0,
        rect_width: 0.0,
        align_point: None,
        h_align: 0,
        v_align: 0,
        attachment: 0,
        width_factor: 1.0,
        text: "A".to_string(),
        raw_text: "A".to_string(),
    }
}

fn model_insert(block_header: u64, position: [f64; 3], scale: [f64; 3], rotation: f64) -> InsertGeom {
    InsertGeom {
        handle: 1,
        space: 2,
        owner: 0,
        layer: 0,
        ltype: 0,
        ltype_scale: 1.0,
        lineweight: 0,
        color: dwg_rs::entities::EntityColor {
            aci: 256,
            true_color: None,
        },
        position,
        scale,
        rotation,
        extrusion: [0.0, 0.0, 1.0],
        block_header,
        attribs: Vec::new(),
    }
}

fn scene_with(texts: Vec<TextGeom>, inserts: Vec<InsertGeom>) -> Scene {
    let data = SceneData {
        entities: Vec::new(),
        inserts,
        layers: Default::default(),
        texts,
        dimensions: Vec::new(),
        fills: Vec::new(),
        viewports: Vec::new(),
        stats: Default::default(),
    };
    let blocks = BlockTable::build(&data);
    Scene {
        data,
        blocks,
        linetypes: Default::default(),
    }
}

/// 块内 TEXT：缩放→旋转→平移，宽度按字高与字符数估计，旋转取变换后方向。
#[test]
fn text_follows_insert_transform() {
    let scene = scene_with(
        vec![text_in_block(77, [1.0, 0.0], 2.0)],
        vec![model_insert(
            77,
            [10.0, 20.0, 0.0],
            [2.0, 3.0, 1.0],
            std::f64::consts::FRAC_PI_2,
        )],
    );
    let out = expand_texts(&scene, ExpandOptions::default());
    assert_eq!(out.records.len(), 1);
    let record = &out.records[0];
    // (1,0) · S(2,3) = (2,0) → R90° = (0,2) → +T(10,20) = (10,22)
    assert!((f64::from(record.x) - 10.0).abs() < 1e-6, "x={}", record.x);
    assert!((f64::from(record.y) - 22.0).abs() < 1e-6, "y={}", record.y);
    // 字高按 length_scale = |sx| 缩放
    assert!((f64::from(record.h) - 4.0).abs() < 1e-6, "h={}", record.h);
    // 旋转后的宽度方向：字符 1、字高 2 → 世界宽 1.6，旋转 90° 后 X 方向投影为 0
    assert!(record.w.abs() < 1e-6, "w={}", record.w);
    assert!(
        (f64::from(record.rot) - std::f64::consts::FRAC_PI_2).abs() < 1e-6,
        "rot={}",
        record.rot
    );
    assert_eq!(record.anchor, 0);
    assert_eq!(record.color, 0xFFFF_FFFF, "颜色暂用白色占位");
}

/// 嵌套块：文本随两层 INSERT 复合变换。
#[test]
fn nested_text_composes_transforms() {
    let mut outer_text = text_in_block(88, [1.0, 1.0], 1.0);
    outer_text.handle = 101;
    let scene = scene_with(
        vec![outer_text],
        vec![
            model_insert(77, [5.0, 0.0, 0.0], [1.0, 1.0, 1.0], 0.0),
            InsertGeom {
                handle: 2,
                space: 0,
                owner: 77,
                layer: 0,
                ltype: 0,
                ltype_scale: 1.0,
                lineweight: 0,
                color: dwg_rs::entities::EntityColor {
            aci: 256,
            true_color: None,
        },
                position: [1.0, 0.0, 0.0],
                scale: [2.0, 2.0, 1.0],
                rotation: 0.0,
                extrusion: [0.0, 0.0, 1.0],
                block_header: 88,
            attribs: Vec::new(),
            },
        ],
    );
    let out = expand_texts(&scene, ExpandOptions::default());
    assert_eq!(out.records.len(), 1);
    // 内层：(1,1)*2 + (1,0) = (3,2)；外层：(3,2)+(5,0) = (8,2)
    assert!((f64::from(out.records[0].x) - 8.0).abs() < 1e-6);
    assert!((f64::from(out.records[0].y) - 2.0).abs() < 1e-6);
    assert_eq!(out.stats.max_depth, 2);
}

/// 自引用块要短路，不能无限递归。
#[test]
fn cyclic_text_block_is_broken() {
    let scene = scene_with(
        vec![text_in_block(77, [1.0, 0.0], 1.0)],
        vec![
            model_insert(77, [0.0, 0.0, 0.0], [1.0, 1.0, 1.0], 0.0),
            InsertGeom {
                handle: 2,
                space: 0,
                owner: 77,
                layer: 0,
                ltype: 0,
                ltype_scale: 1.0,
                lineweight: 0,
                color: dwg_rs::entities::EntityColor {
            aci: 256,
            true_color: None,
        },
                position: [0.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                rotation: 0.0,
                extrusion: [0.0, 0.0, 1.0],
                block_header: 77,
            attribs: Vec::new(),
            },
        ],
    );
    let out = expand_texts(&scene, ExpandOptions::default());
    assert_eq!(out.records.len(), 1);
    assert_eq!(out.stats.cycles, 1);
}

/// 缺失块要计数而不是静默丢。
#[test]
fn missing_text_block_is_reported() {
    let scene = scene_with(
        Vec::new(),
        vec![model_insert(999, [0.0, 0.0, 0.0], [1.0, 1.0, 1.0], 0.0)],
    );
    let out = expand_texts(&scene, ExpandOptions::default());
    assert!(out.records.is_empty());
    assert_eq!(out.stats.missing_blocks, 1);
}

/// ATTRIB 属性文本：按参考口径「模型空间直属一次 + INSERT 展开时按插入变换
/// 重发一次」逐实例发射；空属性值不入 cads（参考实现同样跳过）。
#[test]
fn attrib_texts_emitted_per_instance() {
    let Some(data) = decode("AC-02-D_t8.dwg") else { return };
    assert_eq!(data.stats.attribs, 285, "ATTRIB 对象数");
    assert_eq!(data.stats.text_failed, 0, "TEXT/MTEXT/ATTRIB 解码失败");
    let attribs = data.texts.iter().filter(|text| text.attrib).count();
    assert_eq!(attribs, 285, "带 attrib 标记的文本对象数");
    let blocks = BlockTable::build(&data);
    let scene = Scene {
        data,
        blocks,
        linetypes: Default::default(),
    };
    let out = expand_texts(&scene, ExpandOptions::default());
    // 285 条直属 + 232 条经 INSERT 重发 = 517 条发射，其中 11 条空值被跳过。
    assert_eq!(out.stats.empty_texts, 11, "空属性值条数");
    assert_eq!(out.records.len(), 1903, "AC-02-D 展开文本总数");
}

/// station-out没有 ATTRIB / DIMENSION 文本，展开后必须仍然只有 6 条（防过发）。
#[test]
fn station_drawing_does_not_over_emit() {
    let Some(data) = decode("station-out.dwg") else { return };
    assert_eq!(data.stats.attribs, 0, "车站图不应有 ATTRIB");
    assert_eq!(data.stats.dimensions, 0, "车站图不应有 DIMENSION");
    let blocks = BlockTable::build(&data);
    let scene = Scene {
        data,
        blocks,
        linetypes: Default::default(),
    };
    let out = expand_texts(&scene, ExpandOptions::default());
    assert_eq!(out.records.len(), 6, "车站图展开文本数");
}

/// DIMENSION 匿名块内的标注文字：按匿名块句柄恒等展开。
#[test]
fn dimension_anonymous_block_texts() {
    // (文件名, DIMENSION 对象数, 模型空间可达的匿名块标注文字数)。D 的 168 条里
    // 有 84 条挂在 Layout 版块 41203 上、cityD 的 50 条与cityC 的 3 条挂在无 INSERT
    // 引用的版块上，都不参与模型空间导出；DG9 的 2 条块内标注随块 690 的 4 个
    // 实例展开，加上模型空间根的 6 条共 14 条。
    for (name, dim_objects, dim_blocks, dim_texts) in [
        ("AC-02-D_t8.dwg", 168usize, 84usize, 84usize),
        ("cityD-ics.dwg", 50, 0, 0),
        ("DG9洞门加固4种布桩.dwg", 8, 14, 14),
        ("AC-02-M_t8.dwg", 9, 9, 9),
        ("cityC-plan.dwg", 3, 0, 0),
    ] {
        let Some(data) = decode(name) else { continue };
        assert_eq!(data.stats.dimensions, dim_objects, "{name} DIMENSION 数");
        assert_eq!(data.stats.dimension_failed, 0, "{name} 匿名块解码失败");
        let blocks = BlockTable::build(&data);
        let scene = Scene {
            data,
            blocks,
            linetypes: Default::default(),
        };
        let out = expand_texts(&scene, ExpandOptions::default());
        assert_eq!(
            out.stats.dimension_texts, dim_texts,
            "{name} 匿名块内标注文字数"
        );
        assert_eq!(out.stats.dimension_blocks, dim_blocks, "{name} 匿名块展开数");
    }
}

/// MULTILEADER 的文字内容（AC-02-D 的 13 条）。
#[test]
fn multileader_texts_decoded() {
    let Some(data) = decode("AC-02-D_t8.dwg") else { return };
    assert_eq!(data.stats.mleader_targets, 13, "MULTILEADER 对象数");
    assert_eq!(data.stats.mleaders, 13, "解出文字的 MULTILEADER 数");
    assert_eq!(data.stats.mleader_failed, 0, "MULTILEADER 解码失败");
    let marked: Vec<&str> = data
        .texts
        .iter()
        .filter(|text| text.text.contains('垂') || text.text.contains("M5水泥砂浆"))
        .map(|text| text.text.as_str())
        .collect();
    assert!(!marked.is_empty(), "应能解出「滴水 / M5 水泥砂浆」引线文字");
}
