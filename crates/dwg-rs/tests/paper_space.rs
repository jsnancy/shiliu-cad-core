//! 图纸空间（Layout）展开的集成测试。
//!
//! station-out.dwg 是唯一带“当前活动布局”的样图：布局1 的视口（handle 1092）
//! 把模型空间内容映射到图纸空间，图纸空间自身另有图框/标题栏/文字。
//! 其余 7 个样图没有 entmode=1 的实体或视口，`--paper` 必须回退模型空间。

use std::path::PathBuf;

use dwg_rs::scene::Scene;
use dwg_rs::{expand_paper, PaperOptions};

fn samples_dir() -> PathBuf {
    std::env::var_os("DWG_SAMPLES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("示例文件"))
}

fn scene(name: &str) -> Scene {
    let path = samples_dir().join(name);
    let data = std::fs::read(&path).expect("读取样图");
    Scene::decode(&data).expect("解码样图")
}

#[test]
fn station_layout_expands_viewport_content() {
    let scene = scene("station-out.dwg");
    assert_eq!(scene.data.viewports.len(), 5, "VIEWPORT 对象数");
    let out = expand_paper(&scene, PaperOptions::default());
    assert!(out.has_layout(), "车站图应有图纸空间内容");
    // 图纸空间根实体 197 条、INSERT 9 个；3 个 entmode=1 视口里只有 1 个是模型视口。
    assert_eq!(out.stats.paper_entities, 197);
    assert_eq!(out.stats.viewports, 3);
    assert_eq!(out.stats.viewports_used, 1);
    assert_eq!(out.stats.viewports_skipped, 2);
    // 该视口的 VIEWCTR 指向不可解码的天正代理内容，走“按模型内容自适应”回退。
    assert_eq!(out.stats.viewports_fallback, 1);
    // 模型空间标准实体 34 条 → 214 段，全部经视口映射后保留。
    assert_eq!(out.stats.model_segments, 214);
    assert_eq!(out.stats.paper_segments, 0, "视口边框被识别并跳过、选址线落在打印区域外");
    assert_eq!(out.stats.segments, 214);

    // 图幅（启发式）：图纸空间最大闭合矩形 = 打印窗口。
    let page = out.stats.page_rect.expect("图幅");
    assert!((page[0] + 0.000).abs() < 1e-3);
    assert!((page[1] - 477.801).abs() < 1e-3);
    assert!((page[2] - 1338.0).abs() < 1e-3);
    assert!((page[3] - 897.801).abs() < 1e-3);

    // 输出 bbox 落在图幅内，且是横向布局（宽 > 高 3 倍）。
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for segment in &out.segments {
        for (x, y) in [
            (f64::from(segment.x0), f64::from(segment.y0)),
            (f64::from(segment.x1), f64::from(segment.y1)),
        ] {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    assert!(min_x >= page[0] - 1e-3 && max_x <= page[2] + 1e-3);
    assert!(min_y >= page[1] - 1e-3 && max_y <= page[3] + 1e-3);
    assert!(
        (max_x - min_x) > 3.0 * (max_y - min_y),
        "布局内容应为横向（span {} x {}）",
        max_x - min_x,
        max_y - min_y
    );
}

#[test]
fn other_samples_have_no_active_layout() {
    for name in [
        "AC-02-D_t8.dwg",
        "AC-02-ES_t8.dwg",
        "AC-02-M_t8.dwg",
        "AC-02-N_t8.dwg",
        "DG9洞门加固4种布桩.dwg",
        "cityD-ics.dwg",
        "cityC-plan.dwg",
    ] {
        let scene = scene(name);
        let out = expand_paper(&scene, PaperOptions::default());
        assert!(
            !out.has_layout(),
            "{name} 不应有活动图纸空间内容（实体 {}、INSERT {}、视口 {}）",
            out.stats.paper_entities,
            out.stats.paper_inserts,
            out.stats.viewports
        );
        assert!(out.segments.is_empty(), "{name} 回退前不应产生段");
    }
}
