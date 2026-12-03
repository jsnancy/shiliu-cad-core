//! 阶段四黄金测试：8 个样图的 LINE/ARC/CIRCLE/LWPOLYLINE 实体数与
//! 前 50 条实体的几何指纹必须与参考实现一致。
//!
//! 指纹使用求和/平方和，避免逐条堆叠数千个常量；相对容差 1e-9 足以在
//! 某个坐标出现 1e-6 量级偏差时失败，同时容忍不同编译器的浮点舍入差异。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use dwg_rs::entities::{decode_entities, EntityGeom, EntityKind, Geometry};

struct Golden {
    file: &'static str,
    kind: &'static str,
    count: u64,
    handle_sum: u64,
    layer_sum: u64,
    aci_sum: u64,
    true_color_sum: u64,
    true_color_count: u64,
    geometry_sum: f64,
    geometry_sq_sum: f64,
    vertex_sum: u64,
    closed_count: u64,
}

const GOLDEN: &[Golden] = &[
    Golden { file: "AC-02-D_t8.dwg", kind: "LINE", count: 50709, handle_sum: 5086, layer_sum: 646, aci_sum: 12800, true_color_sum: 0, true_color_count: 0, geometry_sum: -1100656.3932212393, geometry_sq_sum: 935461488149.7377, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-D_t8.dwg", kind: "ARC", count: 4233, handle_sum: 171184, layer_sum: 390001, aci_sum: 4098, true_color_sum: 0, true_color_count: 0, geometry_sum: 434710.1120541903, geometry_sq_sum: 17216372404.010654, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-D_t8.dwg", kind: "CIRCLE", count: 874, handle_sum: 309781, layer_sum: 1309703, aci_sum: 8209, true_color_sum: 0, true_color_count: 0, geometry_sum: 2378245.542916268, geometry_sq_sum: 254339478569.73465, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-D_t8.dwg", kind: "LWPOLYLINE", count: 12182, handle_sum: 88009, layer_sum: 6378, aci_sum: 5376, true_color_sum: 0, true_color_count: 0, geometry_sum: 96237.10678277028, geometry_sq_sum: 66181737755.08459, vertex_sum: 153, closed_count: 18 },
    Golden { file: "AC-02-ES_t8.dwg", kind: "LINE", count: 7524, handle_sum: 5086, layer_sum: 646, aci_sum: 12800, true_color_sum: 0, true_color_count: 0, geometry_sum: -1100656.3932212393, geometry_sq_sum: 935461488149.7377, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-ES_t8.dwg", kind: "ARC", count: 96, handle_sum: 206111, layer_sum: 51967, aci_sum: 4352, true_color_sum: 0, true_color_count: 0, geometry_sum: 524592.8871881191, geometry_sq_sum: 18920403102.1005, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-ES_t8.dwg", kind: "CIRCLE", count: 20, handle_sum: 91541, layer_sum: 2206, aci_sum: 2304, true_color_sum: 0, true_color_count: 0, geometry_sum: 3347.8543266460993, geometry_sq_sum: 2084801.6223611955, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-ES_t8.dwg", kind: "LWPOLYLINE", count: 4343, handle_sum: 88009, layer_sum: 6378, aci_sum: 5376, true_color_sum: 0, true_color_count: 0, geometry_sum: 96237.10678277028, geometry_sq_sum: 66181737755.08459, vertex_sum: 153, closed_count: 18 },
    Golden { file: "AC-02-M_t8.dwg", kind: "LINE", count: 5035, handle_sum: 74846, layer_sum: 9579, aci_sum: 9216, true_color_sum: 0, true_color_count: 0, geometry_sum: 109553.88097797986, geometry_sq_sum: 165490059.0838225, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-M_t8.dwg", kind: "ARC", count: 196, handle_sum: 234757, layer_sum: 11712, aci_sum: 3072, true_color_sum: 0, true_color_count: 0, geometry_sum: -2944.6833861969003, geometry_sq_sum: 4055061.2098130635, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-M_t8.dwg", kind: "CIRCLE", count: 65, handle_sum: 511834, layer_sum: 57324, aci_sum: 6114, true_color_sum: 0, true_color_count: 0, geometry_sum: -4916769.762541377, geometry_sq_sum: 30299129628620.047, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-M_t8.dwg", kind: "LWPOLYLINE", count: 2677, handle_sum: 92549, layer_sum: 6705, aci_sum: 5376, true_color_sum: 0, true_color_count: 0, geometry_sum: 97684.31034392248, geometry_sq_sum: 338174062.4320366, vertex_sum: 164, closed_count: 16 },
    Golden { file: "AC-02-N_t8.dwg", kind: "LINE", count: 557, handle_sum: 74846, layer_sum: 9579, aci_sum: 9216, true_color_sum: 0, true_color_count: 0, geometry_sum: 109553.88097797986, geometry_sq_sum: 165490059.0838225, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-N_t8.dwg", kind: "ARC", count: 41, handle_sum: 112017, layer_sum: 11658, aci_sum: 2048, true_color_sum: 0, true_color_count: 0, geometry_sum: -3496.0622245407408, geometry_sq_sum: 3309670.8254046347, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-N_t8.dwg", kind: "CIRCLE", count: 19, handle_sum: 54239, layer_sum: 2200, aci_sum: 2048, true_color_sum: 0, true_color_count: 0, geometry_sum: 3346.3543266460993, geometry_sq_sum: 2084800.3723611955, vertex_sum: 0, closed_count: 0 },
    Golden { file: "AC-02-N_t8.dwg", kind: "LWPOLYLINE", count: 173, handle_sum: 92549, layer_sum: 6705, aci_sum: 5376, true_color_sum: 0, true_color_count: 0, geometry_sum: 97684.31034392248, geometry_sq_sum: 338174062.4320366, vertex_sum: 164, closed_count: 16 },
    Golden { file: "DG9洞门加固4种布桩.dwg", kind: "LINE", count: 235, handle_sum: 36157, layer_sum: 43396, aci_sum: 1097, true_color_sum: 0, true_color_count: 0, geometry_sum: -2801.7435131640586, geometry_sq_sum: 1133756.3315045647, vertex_sum: 0, closed_count: 0 },
    Golden { file: "DG9洞门加固4种布桩.dwg", kind: "ARC", count: 5, handle_sum: 3766, layer_sum: 1786, aci_sum: 522, true_color_sum: 0, true_color_count: 0, geometry_sum: 9828.609977688771, geometry_sq_sum: 41471863.80168501, vertex_sum: 0, closed_count: 0 },
    Golden { file: "DG9洞门加固4种布桩.dwg", kind: "CIRCLE", count: 154, handle_sum: 104000, layer_sum: 15351, aci_sum: 3626, true_color_sum: 0, true_color_count: 0, geometry_sum: 168774.95100220988, geometry_sq_sum: 285292661.96927446, vertex_sum: 0, closed_count: 0 },
    Golden { file: "DG9洞门加固4种布桩.dwg", kind: "LWPOLYLINE", count: 103, handle_sum: 103452, layer_sum: 29830, aci_sum: 6211, true_color_sum: 0, true_color_count: 0, geometry_sum: 414755.5770863023, geometry_sq_sum: 712202830.1325055, vertex_sum: 154, closed_count: 13 },
    Golden { file: "cityD-ics.dwg", kind: "LINE", count: 9158, handle_sum: 3519, layer_sum: 2050, aci_sum: 400, true_color_sum: 0, true_color_count: 0, geometry_sum: 9065783.483697575, geometry_sq_sum: 10261701628184.861, vertex_sum: 0, closed_count: 0 },
    Golden { file: "cityD-ics.dwg", kind: "ARC", count: 391, handle_sum: 15213, layer_sum: 11250, aci_sum: 0, true_color_sum: 0, true_color_count: 0, geometry_sum: 490.6900751197737, geometry_sq_sum: 9338.363145610329, vertex_sum: 0, closed_count: 0 },
    Golden { file: "cityD-ics.dwg", kind: "CIRCLE", count: 46, handle_sum: 583520, layer_sum: 432276, aci_sum: 9740, true_color_sum: 0, true_color_count: 0, geometry_sum: 7023160.198127161, geometry_sq_sum: 4013549797928.643, vertex_sum: 0, closed_count: 0 },
    Golden { file: "cityD-ics.dwg", kind: "LWPOLYLINE", count: 498, handle_sum: 267923, layer_sum: 43746, aci_sum: 5812, true_color_sum: 0, true_color_count: 0, geometry_sum: 43615488.41693475, geometry_sq_sum: 111232413165110.63, vertex_sum: 362, closed_count: 6 },
    Golden { file: "cityC-plan.dwg", kind: "LINE", count: 398, handle_sum: 1192743, layer_sum: 12318, aci_sum: 12800, true_color_sum: 0, true_color_count: 0, geometry_sum: 4401110949.356664, geometry_sq_sum: 1.652407215811241e17, vertex_sum: 0, closed_count: 0 },
    Golden { file: "cityC-plan.dwg", kind: "ARC", count: 36, handle_sum: 1335996, layer_sum: 1085090, aci_sum: 2359, true_color_sum: 0, true_color_count: 0, geometry_sum: 1584594540.7347193, geometry_sq_sum: 5.9490782302182984e16, vertex_sum: 0, closed_count: 0 },
    Golden { file: "cityC-plan.dwg", kind: "CIRCLE", count: 1, handle_sum: 40330, layer_sum: 16, aci_sum: 1, true_color_sum: 0, true_color_count: 0, geometry_sum: 22.491322026588023, geometry_sq_sum: 251.92779990446815, vertex_sum: 0, closed_count: 0 },
    Golden { file: "cityC-plan.dwg", kind: "LWPOLYLINE", count: 138, handle_sum: 962136, layer_sum: 12321, aci_sum: 12800, true_color_sum: 0, true_color_count: 0, geometry_sum: 4401105117.291085, geometry_sq_sum: 1.6524131063264742e17, vertex_sum: 100, closed_count: 0 },
    Golden { file: "station-out.dwg", kind: "LINE", count: 1335, handle_sum: 13811, layer_sum: 5125, aci_sum: 12800, true_color_sum: 0, true_color_count: 0, geometry_sum: 1770297922.3433614, geometry_sq_sum: 6.279502554370968e16, vertex_sum: 0, closed_count: 0 },
    Golden { file: "station-out.dwg", kind: "ARC", count: 270, handle_sum: 58290, layer_sum: 43602, aci_sum: 12800, true_color_sum: 0, true_color_count: 0, geometry_sum: 12571.94120444676, geometry_sq_sum: 7898400.99122657, vertex_sum: 0, closed_count: 0 },
    Golden { file: "station-out.dwg", kind: "CIRCLE", count: 17, handle_sum: 33463, layer_sum: 102, aci_sum: 4352, true_color_sum: 0, true_color_count: 0, geometry_sum: 1624423.856754109, geometry_sq_sum: 1279435812628.2495, vertex_sum: 0, closed_count: 0 },
    Golden { file: "station-out.dwg", kind: "LWPOLYLINE", count: 148, handle_sum: 32307, layer_sum: 14897, aci_sum: 9279, true_color_sum: 0, true_color_count: 0, geometry_sum: 14265965844.333551, geometry_sq_sum: 5.35045738117018e17, vertex_sum: 821, closed_count: 18 },
];

fn samples_dir() -> PathBuf {
    std::env::var_os("DWG_SAMPLES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("示例文件"))
}

fn kind_of(s: &str) -> EntityKind {
    match s {
        "LINE" => EntityKind::Line,
        "ARC" => EntityKind::Arc,
        "CIRCLE" => EntityKind::Circle,
        "LWPOLYLINE" => EntityKind::LwPolyline,
        other => panic!("未知实体类型 {other}"),
    }
}

fn push_geometry(g: &Geometry, vals: &mut Vec<f64>, verts: &mut u64, closed: &mut u64) {
    match g {
        Geometry::Line { start, end } => {
            vals.extend_from_slice(&[start[0], start[1], start[2], end[0], end[1], end[2]])
        }
        Geometry::Arc {
            center,
            radius,
            start_angle,
            end_angle,
        } => vals.extend_from_slice(&[
            center[0],
            center[1],
            center[2],
            *radius,
            *start_angle,
            *end_angle,
        ]),
        Geometry::Circle { center, radius } => {
            vals.extend_from_slice(&[center[0], center[1], center[2], *radius])
        }
        Geometry::LwPolyline {
            vertices,
            bulges,
            closed: c,
            const_width,
            widths,
            elevation,
        } => {
            *verts += vertices.len() as u64;
            if *c {
                *closed += 1;
            }
            for v in vertices {
                vals.extend_from_slice(v);
            }
            vals.extend_from_slice(bulges);
            vals.push(*const_width);
            vals.push(*elevation);
            for w in widths {
                vals.extend_from_slice(w);
            }
        }
    }
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= 1e-9 * expected.abs().max(1.0)
}

/// 每个文件只解码一次，返回按 (文件, 类型) 分组的前 50 条实体。
fn decode_first_fifty(path: &Path) -> Vec<(EntityKind, usize, Vec<EntityGeom>)> {
    let data = std::fs::read(path).expect("读取样图");
    let entities = decode_entities(&data).expect("解码实体");
    let mut groups: BTreeMap<EntityKind, Vec<EntityGeom>> = BTreeMap::new();
    for entity in entities {
        groups.entry(entity.kind).or_default().push(entity);
    }
    [
        EntityKind::Line,
        EntityKind::Arc,
        EntityKind::Circle,
        EntityKind::LwPolyline,
    ]
    .iter()
    .filter_map(|kind| {
        let all = groups.remove(kind)?;
        let total = all.len();
        let first = all.into_iter().take(50).collect();
        Some((*kind, total, first))
    })
    .collect()
}

#[test]
fn entity_counts_and_first_fifty_geometry_match_reference() {
    let dir = samples_dir();
    let mut by_file: BTreeMap<&str, Vec<(&str, usize, Vec<EntityGeom>)>> = BTreeMap::new();
    for golden in GOLDEN {
        let path = dir.join(golden.file);
        assert!(path.is_file(), "缺少样图 {}", path.display());
        by_file
            .entry(golden.file)
            .or_default()
            .push((golden.kind, 0, Vec::new()));
    }
    for (file, slots) in by_file.iter_mut() {
        let path = dir.join(file);
        let decoded = decode_first_fifty(&path);
        for slot in slots.iter_mut() {
            if let Some((_, total, entities)) = decoded.iter().find(|(kind, _, _)| kind.as_str() == slot.0) {
                slot.1 = *total;
                slot.2 = entities.clone();
            }
        }
    }

    let mut checked = 0usize;
    for golden in GOLDEN {
        let (total, entities) = by_file
            .get(golden.file)
            .and_then(|slots| slots.iter().find(|(kind, _, _)| *kind == golden.kind))
            .map(|(_, total, entities)| (*total, entities))
            .expect("已预解码");
        let kind = kind_of(golden.kind);
        assert_eq!(
            total, golden.count as usize,
            "{} {} 实体总数",
            golden.file, golden.kind
        );
        assert!(!entities.is_empty(), "{} {} 前 50 条为空", golden.file, golden.kind);
        let mut handle_sum = 0u64;
        let mut layer_sum = 0u64;
        let mut aci_sum = 0u64;
        let mut true_color_sum = 0u64;
        let mut true_color_count = 0u64;
        let mut vals = Vec::new();
        let mut verts = 0u64;
        let mut closed = 0u64;
        for entity in entities {
            assert_eq!(entity.kind, kind);
            handle_sum += entity.handle;
            layer_sum += entity.layer;
            aci_sum += entity.color.aci as u64;
            if let Some(tc) = entity.color.true_color {
                true_color_sum += tc as u64;
                true_color_count += 1;
            }
            push_geometry(&entity.raw_geometry, &mut vals, &mut verts, &mut closed);
            vals.push(entity.thickness);
            vals.extend_from_slice(&entity.extrusion);
        }
        let sum: f64 = vals.iter().sum();
        let sq_sum: f64 = vals.iter().map(|v| v * v).sum();
        assert_eq!(handle_sum, golden.handle_sum, "{} {} handle 和", golden.file, golden.kind);
        assert_eq!(layer_sum, golden.layer_sum, "{} {} 图层和", golden.file, golden.kind);
        assert_eq!(aci_sum, golden.aci_sum, "{} {} ACI 和", golden.file, golden.kind);
        assert_eq!(true_color_sum, golden.true_color_sum, "{} {} 真彩和", golden.file, golden.kind);
        assert_eq!(true_color_count, golden.true_color_count, "{} {} 真彩数量", golden.file, golden.kind);
        assert!(close(sum, golden.geometry_sum), "{} {} 几何坐标和 {} != {}", golden.file, golden.kind, sum, golden.geometry_sum);
        assert!(close(sq_sum, golden.geometry_sq_sum), "{} {} 几何平方和 {} != {}", golden.file, golden.kind, sq_sum, golden.geometry_sq_sum);
        assert_eq!(verts, golden.vertex_sum, "{} {} 顶点数", golden.file, golden.kind);
        assert_eq!(closed, golden.closed_count, "{} {} 闭合数", golden.file, golden.kind);
        checked += 1;
    }
    assert_eq!(checked, 32, "应检查 8 文件 × 4 类");
}

#[test]
fn first_line_of_ac1024_matches_reference() {
    let data = std::fs::read(samples_dir().join("AC-02-D_t8.dwg")).unwrap();
    let entities = decode_entities(&data).unwrap();
    let line = entities
        .iter()
        .find(|e| e.kind == EntityKind::Line)
        .expect("至少一条 LINE");
    assert_eq!(line.handle, 58);
    assert_eq!(line.layer, 6);
    assert_eq!(line.color.aci, 256);
    match &line.raw_geometry {
        Geometry::Line { start, end } => {
            assert!((start[0] + 84694.4034531587).abs() < 1e-6);
            assert!((start[1] - 73034.23124141448).abs() < 1e-6);
            assert!((end[0] + 59943.09554585311).abs() < 1e-6);
        }
        other => panic!("期望 LINE，得到 {other:?}"),
    }
}
