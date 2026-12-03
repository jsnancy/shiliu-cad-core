//! 调试探针：把 `Scene::expand` 的自适应两趟拆开，分别报告每一趟的段数与峰值内存。
//!
//! 用法：cargo run --release -p dwg-rs --example expand_probe -- <file.dwg>
//!
//! 只用于测量，不参与产物；`expand` 的真实行为由 `scene::ExpandOptions` 决定。

use std::time::Instant;

use dwg_rs::scene::{ExpandOptions, Scene};
use dwg_rs::tess::TessOptions;

fn rss_kb() -> u64 {
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok();
    out.and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

fn bbox(segments: &[cads::Segment]) -> Option<(f64, f64, f64, f64)> {
    if segments.is_empty() {
        return None;
    }
    let (mut a, mut b, mut c, mut d) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for s in segments {
        a = a.min(f64::from(s.x0)).min(f64::from(s.x1));
        b = b.min(f64::from(s.y0)).min(f64::from(s.y1));
        c = c.max(f64::from(s.x0)).max(f64::from(s.x1));
        d = d.max(f64::from(s.y0)).max(f64::from(s.y1));
    }
    Some((a, b, c, d))
}

fn main() {
    let path = std::env::args().nth(1).expect("用法: expand_probe <file.dwg>");
    let data = std::fs::read(&path).expect("读取失败");
    println!("文件 {} {}B rss={}MB", path, data.len(), rss_kb() / 1024);

    let t = Instant::now();
    let scene = Scene::decode(&data).expect("decode");
    println!(
        "decode {:.1}ms rss={}MB entities={} inserts={} texts={}",
        t.elapsed().as_secs_f64() * 1000.0,
        rss_kb() / 1024,
        scene.data.entities.len(),
        scene.data.inserts.len(),
        scene.data.texts.len()
    );

    // 第一趟：默认弦高 0.5、dash_scale 1.0（与 expand() 的第一趟完全一致）。
    let t = Instant::now();
    let pass1 = scene.expand(ExpandOptions {
        tess: TessOptions { adaptive: false, ..TessOptions::default() },
        ..ExpandOptions::default()
    });
    let p1_ms = t.elapsed().as_secs_f64() * 1000.0;
    println!(
        "pass1 segs={} bytes={}MB time={:.1}ms rss={}MB",
        pass1.segments.len(),
        pass1.segments.len() * std::mem::size_of::<cads::Segment>() / 1_000_000,
        p1_ms,
        rss_kb() / 1024
    );

    let Some((min_x, min_y, max_x, max_y)) = bbox(&pass1.segments) else {
        println!("pass1 无段");
        return;
    };
    let diag = ((max_x - min_x).powi(2) + (max_y - min_y).powi(2)).sqrt();
    let tol = (diag / 2000.0).max(1e-6);
    let dash = (diag / 2000.0).max(1.0);
    println!("bbox=({min_x:.1},{min_y:.1},{max_x:.1},{max_y:.1}) diag={diag:.1} tol={tol:.4} dash_scale={dash:.4}");
    let reuse = tol <= 0.5 * 1.01;
    println!("second_pass={} (tol<=0.505: {reuse})", !reuse);

    let p1_count = pass1.segments.len();
    drop(pass1);
    println!("drop pass1 rss={}MB", rss_kb() / 1024);

    if !reuse {
        let t = Instant::now();
        let pass2 = scene.expand(ExpandOptions {
            tess: TessOptions {
                adaptive: false,
                chord_tolerance: tol,
                dash_scale: dash,
                ..TessOptions::default()
            },
            ..ExpandOptions::default()
        });
        println!(
            "pass2 segs={} bytes={}MB time={:.1}ms rss={}MB (pass1 {})",
            pass2.segments.len(),
            pass2.segments.len() * std::mem::size_of::<cads::Segment>() / 1_000_000,
            t.elapsed().as_secs_f64() * 1000.0,
            rss_kb() / 1024,
            p1_count
        );
    }
}
