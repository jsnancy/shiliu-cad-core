//! 独立验收测试：INSERT 块展开（阶段六）与参考实现基线对比。
//!
//! 基线来自参考实现的模型空间四类展开（2026-12-02 生成）。参考实现 ExpandAll
//! 对 LINE/ARC/CIRCLE/LWPOLYLINE 的离散结果：
//!
//! | 文件 | 模型空间四类段数 | LINE | ARC | CIRCLE | LWPOLYLINE |
//! |------|------------------|------|-----|--------|------------|
//! | AC-02-D_t8 | 1,401,851 | 124,185 | 388,816 | 203,688 | 685,162 |
//! | AC-02-ES_t8 | 2,663,005 | 231,455 | 930,865 | 648 | 1,500,037 |
//! | AC-02-M_t8 | 109,095 | 9,085 | 21,786 | 20,448 | 57,776 |
//! | AC-02-N_t8 | 300 | 151 | 0 | 0 | 149 |
//! | DG9洞门加固4种布桩 | 13,261 | 524 | 1,383 | 11,088 | 266 |
//! | cityD-ICS-001 | 18,373 | 10,289 | 719 | 2,520 | 4,845 |
//! | cityC | 12,850 | 385 | 304 | 0 | 12,161 |
//! | station-out | 210 | 8 | 0 | 0 | 202 |
//!
//! 注意：参考实现本身对部分 ARC/LWPOLYLINE 解码有误，若展开后条数/坐标与之
//! 不同，先记录差异再判断，不为了对齐而改错（见任务纪律）。

use std::path::PathBuf;

use dwg_rs::scene::{ExpandOptions, Scene, Xform};

fn samples_dir() -> PathBuf {
    std::env::var_os("DWG_SAMPLES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("示例文件"))
}

fn sample(name: &str) -> PathBuf {
    samples_dir().join(name)
}

/// 独立验证变换语义：块内点先缩放、再旋转、最后平移到插入点。
#[test]
fn xform_applies_scale_rotate_translate_in_order() {
    // 参考实现语义：p' = R(θ) · S · p + T（INSERT 自身变换）
    let insert = Xform {
        sx: 2.0,
        sy: 3.0,
        cos: 0.0,
        sin: 1.0, // 旋转 90°
        tx: 10.0,
        ty: 20.0,
    };
    // 块内点 (1,2)：缩放 (2,6)，旋转 90° → (-6,2)，平移 → (4,22)。
    let (x, y) = insert.apply(1.0, 2.0);
    assert!((x - 4.0).abs() < 1e-12, "x={x}");
    assert!((y - 22.0).abs() < 1e-12, "y={y}");

    // 父变换 = 平移 (100,0)；compose 后应先应用子变换再应用父变换。
    let parent = Xform {
        sx: 1.0,
        sy: 1.0,
        cos: 1.0,
        sin: 0.0,
        tx: 100.0,
        ty: 0.0,
    };
    let combined = parent.compose(&insert);
    let (cx, cy) = combined.apply(1.0, 2.0);
    assert!((cx - 104.0).abs() < 1e-12, "compose x={cx}");
    assert!((cy - 22.0).abs() < 1e-12, "compose y={cy}");
}

/// AC-02-D 模型空间展开与参考实现基线的对比（验收项）。
///
/// 基线（参考实现，2026-12-02）：
/// - model space 实体总数 2,983（含 INSERT）= 非 INSERT 实体 + 模型空间 INSERT
/// - 模型空间 INSERT 50
/// - 块定义 1,240（参考实现口径，含空块/不支持类型，故不作为断言）
/// - 四类展开段数 1,401,851，分类型 [LINE 124,185, ARC 388,816,
///   CIRCLE 203,688, LWPOLYLINE 685,162]
/// - 四类展开 bbox (-1,670,969.9, -935,962.44) - (662,905.94, 4,979,668.5)
#[test]
#[ignore = "依赖 agent-1 的 scene.rs 接口稳定后手动启用：cargo test -p dwg-rs --test expand_check -- --ignored --nocapture"]
fn ac02d_model_space_expansion_matches_reference() {
    let path = sample("AC-02-D_t8.dwg");
    if !path.exists() {
        eprintln!("跳过不存在的样图：{}", path.display());
        return;
    }
    let data = std::fs::read(&path).expect("read dwg");
    let scene = Scene::decode(&data).expect("decode scene");
    let mut options = ExpandOptions::default();
    // 用参考实现的负 bulge 大弧约定做段数对照；默认正确几何的差异已在 README 说明。
    options.tess.reference_bulge = true;
    let expanded = scene.expand(options);
    let stats = &expanded.stats;

    eprintln!(
        "AC-02-D: blocks={} model_entities={} model_inserts={} entities={} segments={}",
        stats.block_count,
        stats.model_entities,
        stats.model_inserts,
        stats.expanded_entities,
        stats.segments
    );
    eprintln!("by_kind entities={:?}", stats.entities_by_kind);
    eprintln!("by_kind segments={:?}", stats.segments_by_kind);
    eprintln!(
        "depth={} cycles={} missing_blocks={} truncated={}",
        stats.max_depth, stats.cycles, stats.missing_blocks, stats.truncated
    );
    if let Some(bounds) = dwg_rs::tess::bounds_of(&expanded.segments) {
        eprintln!(
            "bbox=({:.3}, {:.3}) - ({:.3}, {:.3})",
            bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y
        );
    }

    assert_eq!(stats.model_inserts, 50, "模型空间 INSERT 数");
    assert!(!stats.truncated, "展开不应触发预算截断");
    assert_eq!(stats.cycles, 0, "不应出现块引用环");
    // 参考实现的负 bulge 大弧约定下，段数应落在参考值 ±5% 内。
    let reference = 1_401_851.0_f64;
    let delta = (stats.segments as f64 - reference).abs() / reference;
    assert!(delta < 0.05, "参考 bulge 约定下段数偏差 {:.1}%", delta * 100.0);
}

/// 诊断探针：打印 AC-02-D 模型空间 INSERT 的块头映射，定位 bbox 差异来源。
#[test]
#[ignore = "诊断用：cargo test -p dwg-rs --test expand_check -- --ignored --nocapture probe_ac02d_inserts"]
fn probe_ac02d_inserts() {
    let path = sample("AC-02-D_t8.dwg");
    if !path.exists() {
        return;
    }
    let data = std::fs::read(&path).expect("read dwg");
    let scene = Scene::decode(&data).expect("decode scene");
    let mut model: Vec<usize> = scene
        .data
        .inserts
        .iter()
        .enumerate()
        .filter(|(_, ins)| ins.space == 2)
        .map(|(i, _)| i)
        .collect();
    model.sort_by_key(|&i| scene.data.inserts[i].handle);
    println!("模型空间 INSERT {} 条", model.len());
    for &i in &model {
        let ins = &scene.data.inserts[i];
        let ents = scene.blocks.entities.get(&ins.block_header).map(|v| v.len()).unwrap_or(0);
        let subs = scene.blocks.inserts.get(&ins.block_header).map(|v| v.len()).unwrap_or(0);
        println!(
            "  handle={} block_header={} pos=({:.3},{:.3},{:.3}) scale=({:.3},{:.3},{:.3}) rot={:.6} ents={} inserts={}",
            ins.handle,
            ins.block_header,
            ins.position[0],
            ins.position[1],
            ins.position[2],
            ins.scale[0],
            ins.scale[1],
            ins.scale[2],
            ins.rotation,
            ents,
            subs
        );
    }
    // 块 201506 的实体/嵌套插入明细（参考实现里由 INSERT 202372 引用）。
    println!("block 201506: ents={} inserts={}", 
        scene.blocks.entities.get(&201506).map(|v| v.len()).unwrap_or(0),
        scene.blocks.inserts.get(&201506).map(|v| v.len()).unwrap_or(0));
    for &i in scene.blocks.inserts.get(&201506).map(|v| v.as_slice()).unwrap_or(&[]) {
        let ins = &scene.data.inserts[i];
        println!(
            "  nested handle={} block_header={} pos=({:.3},{:.3},{:.3}) scale=({:.3},{:.3},{:.3}) rot={:.6}",
            ins.handle, ins.block_header, ins.position[0], ins.position[1], ins.position[2],
            ins.scale[0], ins.scale[1], ins.scale[2], ins.rotation
        );
    }
}
