//! 调试用：解析一个 DXF，打印场景里的文本与填充记录（验收对照用）。
//!
//! `cargo run -p dxf-rs --example dump -- <file.dxf> [--texts] [--fills] [--segs]`

use dxf_rs::{build_scene, parse_file, SceneOptions};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: dump <file.dxf> [--texts|--fills|--segs]");
    let mut show = std::collections::BTreeSet::new();
    for arg in args {
        show.insert(arg.trim_start_matches('-').to_string());
    }
    if show.is_empty() {
        show.insert("texts".into());
        show.insert("fills".into());
    }
    let doc = parse_file(&path).expect("parse");
    let scene = build_scene(&doc, &SceneOptions::default());
    println!(
        "stats: segs={} texts={} fills={} bbox={:?}",
        scene.segments.len(),
        scene.texts.len(),
        scene.fills.len(),
        scene.bounds()
    );
    if show.contains("texts") {
        for (i, t) in scene.texts.iter().enumerate() {
            println!(
                "text[{i}] x={:.4} y={:.4} h={:.3} w={:.3} rot={:.3} anchor={} color=0x{:08x} {:?}",
                t.x, t.y, t.h, t.w, t.rot, t.anchor, t.color, t.text
            );
        }
    }
    if show.contains("fills") {
        for (i, f) in scene.fills.iter().enumerate() {
            let rings: Vec<String> = f
                .rings
                .iter()
                .map(|ring| {
                    let pts: Vec<String> = ring
                        .iter()
                        .map(|p| format!("({:.3},{:.3})", p[0], p[1]))
                        .collect();
                    format!("[{}]", pts.join(" "))
                })
                .collect();
            println!(
                "fill[{i}] rings={} n={} color=0x{:08x} alpha={} angle={:.4} spacing={:.4} {}",
                f.ring_count(),
                f.total_points(),
                f.color,
                f.alpha,
                f.angle,
                f.spacing,
                rings.join(" ")
            );
        }
    }
    if show.contains("segs") {
        for (i, s) in scene.segments.iter().take(20).enumerate() {
            println!(
                "seg[{i}] ({:.3},{:.3})->({:.3},{:.3}) color=0x{:08x} w={}",
                s.x0, s.y0, s.x1, s.y1, s.color, s.width
            );
        }
        println!("segs total = {}", scene.segments.len());
    }
}
