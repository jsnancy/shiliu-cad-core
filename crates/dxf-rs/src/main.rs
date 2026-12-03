//! `dxf2cads`：ASCII DXF → `.cads`（分块场景）。
//!
//! 用法：
//! ```text
//! dxf2cads -in drawing.dxf -out drawing.cads [--tolerance 0.5] [--cells 64]
//!           [--no-dash] [--cells N] [--quiet]
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use dxf_rs::{build_scene, parse_file, SceneOptions};

struct Args {
    input: PathBuf,
    output: PathBuf,
    options: SceneOptions,
    quiet: bool,
    json: bool,
}

fn usage() -> &'static str {
    "usage: dxf2cads -in <input.dxf> -out <output.cads>\n\
     \x20  [--tolerance <world-units>]  弦高容差（缺省按图纸对角线自适应）\n\
     \x20  [--cells <n>]                .cads 分块网格（每轴格数，默认 64）\n\
     \x20  [--no-dash]                 关闭 LTYPE 虚线\n\
     \x20  [--max-depth <n>]           块嵌套上限\n\
     \x20  [--quiet]                   只打印汇总\n\
     \x20  [--json]                    机器可读的汇总"
}

fn parse_args() -> Result<Args, String> {
    let mut input = None;
    let mut output = None;
    let mut options = SceneOptions::default();
    let mut quiet = false;
    let mut json = false;
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{}", usage());
                std::process::exit(0);
            }
            "-in" | "--in" | "--input" => {
                input = Some(PathBuf::from(iter.next().ok_or("-in 缺少路径")?));
            }
            "-out" | "--out" | "--output" => {
                output = Some(PathBuf::from(iter.next().ok_or("-out 缺少路径")?));
            }
            "--tolerance" | "-tol" => {
                let value = iter.next().ok_or("--tolerance 缺少数值")?;
                options.tolerance = Some(
                    value
                        .parse()
                        .map_err(|_| format!("无效的容差: {value}"))?,
                );
            }
            "--cells" => {
                let value = iter.next().ok_or("--cells 缺少数值")?;
                options.cells = value.parse().map_err(|_| format!("无效的格数: {value}"))?;
            }
            "--max-depth" => {
                let value = iter.next().ok_or("--max-depth 缺少数值")?;
                options.max_depth = value.parse().map_err(|_| format!("无效层数: {value}"))?;
            }
            "--no-dash" => options.dash = false,
            "--hatch-alpha" => {
                let value = iter.next().ok_or("--hatch-alpha 缺少数值")?;
                options.hatch_alpha = value.parse().map_err(|_| format!("无效 alpha: {value}"))?;
            }
            "--quiet" | "-q" => quiet = true,
            "--json" => json = true,
            other if input.is_none() && !other.starts_with('-') => {
                input = Some(PathBuf::from(other));
            }
            other if output.is_none() && !other.starts_with('-') => {
                output = Some(PathBuf::from(other));
            }
            other => return Err(format!("未知参数: {other}")),
        }
    }
    let input = input.ok_or("缺少 -in <input.dxf>")?;
    let output = output
        .unwrap_or_else(|| input.with_extension("cads"));
    Ok(Args {
        input,
        output,
        options,
        quiet,
        json,
    })
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("dxf2cads: {message}\n\n{}", usage());
            return ExitCode::from(2);
        }
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("dxf2cads: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
    let started = Instant::now();
    let doc = parse_file(&args.input).map_err(|e| e.to_string())?;
    let parsed = started.elapsed();
    let scene = build_scene(&doc, &args.options);
    let built = started.elapsed();
    let stats = scene.write_cads(&args.output).map_err(|e| {
        format!("写入 {} 失败: {e}", args.output.display())
    })?;
    let total = started.elapsed();
    let bounds = scene.bounds();
    let title = args
        .input
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| args.input.display().to_string());

    if args.json {
        println!(
            "{{\"input\":{},\"output\":{},\"version\":{},\"entities\":{},\"segments\":{},\
             \"texts\":{},\"fills\":{},\"chunks\":{},\"bytes\":{},\"bounds\":[{}],\
             \"parse_ms\":{},\"build_ms\":{},\"write_ms\":{}}}",
            json_str(&title),
            json_str(&args.output.display().to_string()),
            json_str(doc.version.as_deref().unwrap_or("")),
            doc.entities.len(),
            scene.segments.len(),
            scene.texts.len(),
            scene.fills.len(),
            stats.chunks,
            stats.bytes,
            bounds
                .map(|b| format!(
                    "{:.4},{:.4},{:.4},{:.4}",
                    b.min_x, b.min_y, b.max_x, b.max_y
                ))
                .unwrap_or_else(|| "null".into()),
            parsed.as_secs_f64() * 1000.0,
            (built - parsed).as_secs_f64() * 1000.0,
            (total - built).as_secs_f64() * 1000.0,
        );
        return Ok(());
    }

    println!("== dxf2cads ==");
    println!("input       : {}", args.input.display());
    println!("version     : {}", doc.version.as_deref().unwrap_or("?"));
    println!("insunits    : {}", doc.insunits);
    println!(
        "sections    : pairs={} blocks={} entities={}",
        doc.stats.pairs, doc.stats.blocks, doc.entities.len()
    );
    println!(
        "header bbox : {}",
        doc.header_bounds()
            .map(|(a, b)| format!("({:.3},{:.3})-({:.3},{:.3})", a[0], a[1], b[0], b[1]))
            .unwrap_or_else(|| "n/a".into())
    );
    println!("scope bbox  : {}", fmt_bounds(bounds));
    println!(
        "scene       : segs={} texts={} fills={} (hatch paths={})",
        scene.segments.len(),
        scene.texts.len(),
        scene.fills.len(),
        scene.stats.hatch_fills
    );
    if !args.quiet {
        let mut kinds: Vec<(&String, &usize)> = scene.stats.kinds.iter().collect();
        kinds.sort_by_key(|(kind, _)| kind.as_str());
        let catalog = kinds
            .iter()
            .map(|(kind, count)| format!("{kind}×{count}"))
            .collect::<Vec<_>>()
            .join(", ");
        println!("expanded    : {} ({})", scene.stats.expanded_entities, catalog);
        println!(
            "inserts     : {} (missing={} cycles={} depth-limited={})",
            scene.stats.inserts,
            scene.stats.insert_missing,
            scene.stats.insert_cycles,
            scene.stats.depth_limited
        );
        println!(
            "layers      : {}   ltypes={}   blocks={}",
            doc.layers.len(),
            doc.ltypes.len(),
            doc.blocks.len()
        );
        if !doc.stats.unknown.is_empty() {
            let unknown = fmt_unknown(&doc.stats.unknown);
            println!("unsupported : {unknown}");
        }
        if scene.stats.skipped > 0 {
            println!("skipped     : {}", scene.stats.skipped);
        }
        if scene.stats.truncated {
            println!("WARNING     : budget exhausted, scene truncated");
        }
    }
    println!(
        "chunks      : {} cells/chunk={} chunk_index={}B",
        stats.chunks,
        scene.cells * scene.cells,
        cads::CHUNK_INDEX_SIZE
    );
    println!("output      : {} ({} bytes)", args.output.display(), stats.bytes);
    println!(
        "timing      : parse={:.1}ms build={:.1}ms write={:.1}ms total={:.1}ms",
        parsed.as_secs_f64() * 1000.0,
        (built - parsed).as_secs_f64() * 1000.0,
        (total - built).as_secs_f64() * 1000.0,
        total.as_secs_f64() * 1000.0
    );
    Ok(())
}

fn fmt_bounds(bounds: Option<cads::Bounds>) -> String {
    match bounds {
        Some(b) => format!(
            "({:.3},{:.3})-({:.3},{:.3}) size={:.3}x{:.3}",
            b.min_x,
            b.min_y,
            b.max_x,
            b.max_y,
            b.width(),
            b.height()
        ),
        None => "empty".into(),
    }
}

fn fmt_unknown(unknown: &BTreeMap<String, usize>) -> String {
    unknown
        .iter()
        .map(|(name, count)| format!("{name}×{count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn json_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
