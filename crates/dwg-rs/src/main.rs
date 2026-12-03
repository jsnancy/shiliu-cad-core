//! CLI：
//! - `dwg-rs <file.dwg>`：打印版本与容器 section 表（阶段一）；
//! - `dwg-rs <file.dwg> --section <NAME> [--out <FILE>]`：装配一个段并打印
//!   解压尺寸、CRC16 与耗时；
//! - `dwg-rs <file.dwg> --sections [--out-dir <DIR>]`：装配所有有效段，
//!   逐段打印尺寸/CRC/耗时（用于与参考实现逐段对比）；
//! - `dwg-rs <file.dwg> --objects`：对象图第一阶段，打印句柄索引、类表与
//!   对象记录头分类统计（不解析实体字段）。
//!
//! 约定：文件本身不可读/不受支持/段装配失败时打印原因并以 0 退出（方便
//! 批量验收脚本遍历混合目录）；只有命令行用法错误才返回 2。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use dwg_rs::{
    classes, entities, fills, objectmap, objects, scene, tess, ContainerFamily, DwgInfo, EntityKind,
    Layout,
    SectionInfo,
};

#[derive(Debug)]
struct Options {
    path: Option<PathBuf>,
    section: Option<String>,
    all_sections: bool,
    objects: bool,
    entities: bool,
    entities_json: bool,
    out: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    to_cads: Option<PathBuf>,
    tolerance: f64,
    reference_bulge: bool,
    /// 图纸空间（Layout）模式：展开 entmode=1 的图纸实体与视口内的模型内容。
    paper: bool,
    /// `--layout <n>`：只接受 1（当前活动布局），仅用于兼容写法。
    layout: Option<u32>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            path: None,
            section: None,
            all_sections: false,
            objects: false,
            entities: false,
            entities_json: false,
            out: None,
            out_dir: None,
            to_cads: None,
            tolerance: tess::DEFAULT_CHORD_TOLERANCE,
            reference_bulge: false,
            paper: false,
            layout: None,
        }
    }
}

fn main() -> ExitCode {
    let options = match parse_args() {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            print_usage();
            return ExitCode::from(2);
        }
    };
    let Some(path) = options.path.clone() else {
        print_usage();
        return ExitCode::from(2);
    };

    let started = Instant::now();
    let data = match fs::read(&path) {
        Ok(data) => data,
        Err(error) => {
            println!("文件：{}", path.display());
            println!("无法读取（按约定退出 0，不 panic）：{error}");
            return ExitCode::SUCCESS;
        }
    };
    let info = match dwg_rs::inspect_bytes(&data) {
        Ok(info) => info,
        Err(error) => {
            println!("文件：{}", path.display());
            println!("无法解析（按约定退出 0，不 panic）：{error}");
            return ExitCode::SUCCESS;
        }
    };

    let parse_ms = started.elapsed().as_secs_f64() * 1000.0;
    if let Some(out) = &options.to_cads {
        print_tocads(
            &path,
            &data,
            &info,
            out,
            options.tolerance,
            options.reference_bulge,
            options.paper,
            parse_ms,
            started,
        );
    } else if options.entities || options.entities_json {
        if !options.entities_json {
            print_compact_header(&path, &info);
        }
        print_entities(&data, &info, options.entities_json);
    } else if options.objects {
        print_compact_header(&path, &info);
        print_objects(&data, &info);
    } else if options.section.is_some() || options.all_sections {
        print_compact_header(&path, &info);
        if let Some(name) = &options.section {
            load_one(&data, &info, name, options.out.as_deref());
        } else {
            load_all(&data, &info, options.out_dir.as_deref());
        }
    } else {
        print_report(&path, &info);
    }
    ExitCode::SUCCESS
}

fn parse_args() -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = env::args_os().skip(1);
    while let Some(argument) = args.next() {
        let text = argument
            .to_str()
            .ok_or_else(|| format!("参数不是合法 UTF-8：{}", PathBuf::from(&argument).display()))?
            .to_string();
        let mut take_value = |name: &str| -> Result<String, String> {
            args.next()
                .map(|value| value.to_string_lossy().into_owned())
                .ok_or_else(|| format!("{name} 缺少参数值"))
        };
        match text.as_str() {
            "-h" | "--help" => {
                print_usage();
                std::process::exit(0);
            }
            "--sections" => options.all_sections = true,
            "--objects" => options.objects = true,
            "--entities" => options.entities = true,
            "--entities-json" => options.entities_json = true,
            "--tocads" => options.to_cads = Some(PathBuf::from(take_value("--tocads")?)),
            "--paper" => options.paper = true,
            "--layout" => {
                let value = take_value("--layout")?;
                options.layout = Some(
                    value
                        .parse::<u32>()
                        .ok()
                        .filter(|v| *v >= 1)
                        .ok_or_else(|| format!("--layout 需要 >= 1 的整数，收到：{value}"))?,
                );
                options.paper = true;
            }
            "--reference-bulge" => options.reference_bulge = true,
            "--tolerance" => {
                let value = take_value("--tolerance")?;
                options.tolerance = value
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .ok_or_else(|| format!("--tolerance 需要正数，收到：{value}"))?;
            }
            "--section" => options.section = Some(take_value("--section")?),
            "--out" => options.out = Some(PathBuf::from(take_value("--out")?)),
            "--out-dir" => options.out_dir = Some(PathBuf::from(take_value("--out-dir")?)),
            other if other.starts_with("--section=") => {
                options.section = Some(other["--section=".len()..].to_string());
            }
            other if other.starts_with("--out=") => {
                options.out = Some(PathBuf::from(&other["--out=".len()..]));
            }
            other if other.starts_with("--out-dir=") => {
                options.out_dir = Some(PathBuf::from(&other["--out-dir=".len()..]));
            }
            other if other.starts_with("--tocads=") => {
                options.to_cads = Some(PathBuf::from(&other["--tocads=".len()..]));
            }
            other if other.starts_with("--layout=") => {
                let value = &other["--layout=".len()..];
                options.layout = Some(
                    value
                        .parse::<u32>()
                        .ok()
                        .filter(|v| *v >= 1)
                        .ok_or_else(|| format!("--layout 需要 >= 1 的整数，收到：{value}"))?,
                );
                options.paper = true;
            }
            other if other.starts_with("--tolerance=") => {
                let value = &other["--tolerance=".len()..];
                options.tolerance = value
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .ok_or_else(|| format!("--tolerance 需要正数，收到：{value}"))?;
            }
            other if other.starts_with('-') => {
                return Err(format!("未知选项：{other}"));
            }
            _ => {
                if options.path.is_some() {
                    return Err(format!("只接受一个 .dwg 文件参数；多余参数：{text}"));
                }
                options.path = Some(PathBuf::from(&text));
            }
        }
    }
    if options.section.is_some() && options.all_sections {
        return Err("--section 与 --sections 不能同时使用".to_string());
    }
    if options.objects && (options.section.is_some() || options.all_sections) {
        return Err("--objects 与 --section/--sections 不能同时使用".to_string());
    }
    if options.entities && options.entities_json {
        return Err("--entities 与 --entities-json 只能选一个".to_string());
    }
    if (options.entities || options.entities_json)
        && (options.objects
            || options.section.is_some()
            || options.all_sections
            || options.out.is_some()
            || options.out_dir.is_some())
    {
        return Err("--entities/--entities-json 不能与其它输出模式或 --out 组合".to_string());
    }
    if options.objects && (options.out.is_some() || options.out_dir.is_some()) {
        return Err("--objects 不支持 --out/--out-dir".to_string());
    }
    if options.to_cads.is_some()
        && (options.objects
            || options.entities
            || options.entities_json
            || options.section.is_some()
            || options.all_sections
            || options.out.is_some()
            || options.out_dir.is_some())
    {
        return Err("--tocads 不能与其它输出模式或 --out/--out-dir 组合".to_string());
    }
    if options.tolerance != tess::DEFAULT_CHORD_TOLERANCE && options.to_cads.is_none() {
        return Err("--tolerance 只能与 --tocads 一起使用".to_string());
    }
    if options.reference_bulge && options.to_cads.is_none() {
        return Err("--reference-bulge 只能与 --tocads 一起使用".to_string());
    }
    if options.paper && options.to_cads.is_none() {
        return Err("--paper/--layout 只能与 --tocads 一起使用".to_string());
    }
    if let Some(layout) = options.layout {
        if layout != 1 {
            eprintln!("注意：--layout {layout} 暂不区分具体布局，只展开当前活动布局（通常为布局1）");
        }
    }
    if options.out.is_some() && options.section.is_none() {
        return Err("--out 只能与 --section 一起使用".to_string());
    }
    if options.out_dir.is_some() && !options.all_sections {
        return Err("--out-dir 只能与 --sections 一起使用".to_string());
    }
    Ok(options)
}

fn print_usage() {
    eprintln!("用法：");
    eprintln!("  dwg-rs <file.dwg>                                打印容器 section 表");
    eprintln!("  dwg-rs <file.dwg> --section <NAME> [--out <FILE>] 装配一个段");
    eprintln!("  dwg-rs <file.dwg> --sections [--out-dir <DIR>]   装配所有有效段");
    eprintln!("  dwg-rs <file.dwg> --objects                      对象图索引/类表/对象头统计");
    eprintln!("  dwg-rs <file.dwg> --entities                     4 类实体几何统计与前 10 条样例");
    eprintln!("  dwg-rs <file.dwg> --entities-json                4 类实体逐条 JSON（参考实现对比用）");
    eprintln!("  dwg-rs <file.dwg> --tocads <OUT.cads> [--tolerance <W>] [--reference-bulge]  展开模型空间并直出 .cads");
    eprintln!("  dwg-rs <file.dwg> --tocads <OUT.cads> --paper [--layout <n>]  展开图纸空间（布局）并直出 .cads");
    eprintln!("示例：dwg-rs a.dwg --section AcDb:AcDbObjects");
}

fn print_objects(data: &[u8], info: &DwgInfo) {
    let started = Instant::now();
    let handles_data = match dwg_rs::load_section(data, "AcDb:Handles") {
        Ok(bytes) => bytes,
        Err(error) => {
            println!("句柄索引读取失败（按约定退出 0）：{error}");
            return;
        }
    };
    let refs = match objectmap::parse_object_map(&handles_data) {
        Ok(refs) => refs,
        Err(error) => {
            println!("句柄索引解析失败（按约定退出 0）：{error}");
            return;
        }
    };
    println!("句柄索引：{} 条（前 20 条）", refs.len());
    for (index, reference) in refs.iter().take(20).enumerate() {
        println!(
            "  [{index:>2}] handle={:<8} offset=0x{:X}",
            reference.handle, reference.offset
        );
    }

    let classes = match dwg_rs::load_section(data, "AcDb:Classes") {
        Ok(class_data) => match classes::parse_classes(&class_data, info.version) {
            Ok(classes) => classes,
            Err(error) => {
                println!("类表解析失败（继续统计对象）：{error}");
                Vec::new()
            }
        },
        Err(error) => {
            println!("类表段读取失败（继续统计对象）：{error}");
            Vec::new()
        }
    };
    let named = classes.iter().filter(|entry| entry.name.is_some()).count();
    println!(
        "类表：{} 个条目，{} 个有名称（前 30 个）",
        classes.len(),
        named
    );
    for (index, entry) in classes.iter().take(30).enumerate() {
        let name = entry.name.as_deref().unwrap_or("(无名)");
        println!("  [{index:>2}] {:>5} -> {name}", entry.class_number);
    }

    let objects_data = match dwg_rs::load_section(data, dwg_rs::OBJECTS_SECTION) {
        Ok(bytes) => bytes,
        Err(error) => {
            println!("对象段读取失败（按约定退出 0）：{error}");
            return;
        }
    };
    let scan = match objects::scan_objects(&objects_data, &refs, info.version.is_r2010_plus()) {
        Ok(scan) => scan,
        Err(error) => {
            println!("对象记录扫描失败（按约定退出 0）：{error}");
            return;
        }
    };
    let counts = scan.class_counts();
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    println!(
        "对象：{} 个（索引 {} 条，解析失败 {} 条），类号 {} 个，总耗时 {:.2} ms",
        scan.parsed(),
        scan.references,
        scan.failed,
        counts.len(),
        elapsed_ms
    );

    let mut sorted: Vec<(u16, usize)> = counts.into_iter().collect();
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    println!("对象类型 Top 20：");
    for (code, count) in sorted.iter().take(20) {
        let name = objects::type_name(*code, &classes).unwrap_or("(未知类型)");
        let percent = if scan.parsed() == 0 {
            0.0
        } else {
            *count as f64 * 100.0 / scan.parsed() as f64
        };
        println!(
            "  0x{code:03X} {name:<24} {count:>8}  ({percent:.1}%)"
        );
    }
}

fn print_entities(data: &[u8], info: &DwgInfo, json: bool) {
    let started = Instant::now();
    let (entities, stats) = match entities::decode_entities_with_stats(data) {
        Ok(result) => result,
        Err(error) => {
            if json {
                eprintln!("实体解码失败（按约定退出 0）：{error}");
            } else {
                println!("实体解码失败（按约定退出 0）：{error}");
            }
            return;
        }
    };
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    if json {
        for entity in &entities {
            println!("{}", entity_json_line(entity));
        }
        let mut by_kind = std::collections::BTreeMap::new();
        for entity in &entities {
            *by_kind.entry(entity.kind).or_insert(0usize) += 1;
        }
        eprintln!("FILE\t{}\t{}\t{}", info.version.name(), entities.len(), stats.targets);
        for (kind, count) in &by_kind {
            eprintln!("STAT\t{}\t{}\tfail=0", kind.as_str(), count);
        }
        eprintln!("STATS\ttargets={}\tdecoded={}\tfailed={}\tms={:.2}", stats.targets, stats.decoded, stats.failed, elapsed_ms);
        return;
    }

    let mut by_kind = std::collections::BTreeMap::new();
    for entity in &entities {
        *by_kind.entry(entity.kind).or_insert(0usize) += 1;
    }
    println!(
        "实体：{} 条（目标 {}，失败 {}），版本 {}，总耗时 {:.2} ms",
        stats.decoded,
        stats.targets,
        stats.failed,
        info.version.name(),
        elapsed_ms
    );
    for kind in [
        EntityKind::Line,
        EntityKind::Arc,
        EntityKind::Circle,
        EntityKind::LwPolyline,
    ] {
        println!("  {:<10} {:>7}", kind.as_str(), by_kind.get(&kind).copied().unwrap_or(0));
    }
    for kind in [
        EntityKind::Line,
        EntityKind::Arc,
        EntityKind::Circle,
        EntityKind::LwPolyline,
    ] {
        println!("{} 前 10 条：", kind.as_str());
        for entity in entities.iter().filter(|entity| entity.kind == kind).take(10) {
            println!(
                "  handle={:<8} layer={:<6} color={:<10} extrusion=[{:.3},{:.3},{:.3}] {:?}",
                entity.handle,
                entity.layer,
                entity.color.label(),
                entity.extrusion[0],
                entity.extrusion[1],
                entity.extrusion[2],
                entity.raw_geometry
            );
        }
    }
}

fn entity_json_line(entity: &dwg_rs::EntityGeom) -> String {
    let color = match entity.color.true_color {
        Some(rgb) => format!(
            "{{\"index\":{},\"true_color\":{},\"has_true\":true}}",
            entity.color.aci, rgb
        ),
        None => format!(
            "{{\"index\":{},\"true_color\":0,\"has_true\":false}}",
            entity.color.aci
        ),
    };
    // 参考实现不保存 LWPOLYLINE 的 extrusion（位流里消费掉但 Extra 无该键），
    // JSON 对比按参考口径输出默认值；EntityGeom.extrusion 仍保留真实向量。
    let extrusion = if entity.kind == EntityKind::LwPolyline {
        [0.0, 0.0, 1.0]
    } else {
        entity.extrusion
    };
    let thickness = if entity.kind == EntityKind::LwPolyline {
        0.0
    } else {
        entity.thickness
    };
    let mut fields = format!(
        "\"kind\":\"{}\",\"handle\":{},\"space\":{},\"layer\":{},\"color\":{},\"extrusion\":[{:?},{:?},{:?}],\"thickness\":{:?}",
        entity.kind.as_str(),
        entity.handle,
        entity.space,
        entity.layer,
        color,
        extrusion[0],
        extrusion[1],
        extrusion[2],
        thickness
    );
    match &entity.raw_geometry {
        dwg_rs::Geometry::Line { start, end } => {
            fields.push_str(&format!(
                ",\"start\":[{:?},{:?},{:?}],\"end\":[{:?},{:?},{:?}]",
                start[0], start[1], start[2], end[0], end[1], end[2]
            ));
        }
        dwg_rs::Geometry::Arc {
            center,
            radius,
            start_angle,
            end_angle,
        } => {
            fields.push_str(&format!(
                ",\"center\":[{:?},{:?},{:?}],\"radius\":{radius:?},\"start_angle\":{start_angle:?},\"end_angle\":{end_angle:?}",
                center[0], center[1], center[2]
            ));
        }
        dwg_rs::Geometry::Circle { center, radius } => {
            fields.push_str(&format!(
                ",\"center\":[{:?},{:?},{:?}],\"radius\":{radius:?}",
                center[0], center[1], center[2]
            ));
        }
        dwg_rs::Geometry::LwPolyline {
            vertices,
            bulges,
            closed,
            const_width,
            widths,
            elevation,
        } => {
            let points: Vec<String> = vertices
                .iter()
                .map(|point| format!("[{:?},{:?}]", point[0], point[1]))
                .collect();
            let bulge_values: Vec<String> = bulges.iter().map(|value| format!("{value:?}")).collect();
            let width_values: Vec<String> = widths
                .iter()
                .map(|width| format!("[{:?},{:?}]", width[0], width[1]))
                .collect();
            let widths_field = if widths.is_empty() {
                String::new()
            } else {
                format!(",\"widths\":[{}]", width_values.join(","))
            };
            fields.push_str(&format!(
                ",\"vertices\":[{}],\"bulges\":[{}],\"closed\":{},\"const_width\":{const_width:?}{widths_field},\"elevation\":{elevation:?}",
                points.join(","),
                bulge_values.join(","),
                closed,
            ));
        }
    }
    format!("{{{fields}}}")
}

fn print_compact_header(path: &Path, info: &DwgInfo) {
    let family = match info.version.container_family() {
        ContainerFamily::LegacyR13R2000 => "R13/R14/R2000 段目录",
        ContainerFamily::R2004Plus => "R2004+ 页表/SectionInfo",
        ContainerFamily::R2007 => "R2007 RS/R21 系统页",
    };
    println!("文件：{}", path.display());
    println!(
        "大小：{} 字节  版本：{}  容器：{}",
        info.file_len, info.version, family
    );
}

fn load_one(data: &[u8], info: &DwgInfo, name: &str, out: Option<&Path>) {
    let declared = find_section(info, name).map(|section| (section.name.clone(), section.size));
    let actual_name = declared
        .as_ref()
        .map(|(actual, _)| actual.clone())
        .unwrap_or_else(|| name.to_string());
    println!("段：{actual_name}");

    let started = Instant::now();
    let result = dwg_rs::load_section(data, name);
    let elapsed = started.elapsed();
    match result {
        Ok(bytes) => {
            let crc = dwg_rs::crc::crc16_arc(dwg_rs::crc::DWG_CRC_SEED, &bytes);
            println!("  解压结果：{} 字节", bytes.len());
            if let Some((_, declared_size)) = &declared {
                if *declared_size > 0 {
                    let status = if bytes.len() as u64 == *declared_size {
                        "一致"
                    } else {
                        "不一致"
                    };
                    println!("  声明大小：{declared_size} 字节（{status}）");
                }
            }
            println!(
                "  CRC16(0xC0C1)：0x{crc:04X}  耗时：{:.2} ms",
                elapsed.as_secs_f64() * 1000.0
            );
            if let Some(path) = out {
                match fs::write(path, &bytes) {
                    Ok(()) => println!("  已写出：{}", path.display()),
                    Err(error) => println!("  写出失败：{error}"),
                }
            }
        }
        Err(error) => println!("  段装配失败（按约定退出 0）：{error}"),
    }
}

fn load_all(data: &[u8], info: &DwgInfo, out_dir: Option<&Path>) {
    if let Some(dir) = out_dir {
        if let Err(error) = fs::create_dir_all(dir) {
            println!("无法创建输出目录 {}：{error}", dir.display());
            return;
        }
    }
    println!("段装配清单（CRC16/ARC seed=0xC0C1，对解压后字节计算，非 DWG 内嵌校验）：");

    let mut total_bytes = 0usize;
    let mut total_time = 0.0f64;
    let mut loaded = 0usize;
    let mut failed = 0usize;
    let mut index = 0usize;
    for section in info
        .sections
        .iter()
        .filter(|section| !section.is_empty_placeholder())
    {
        let started = Instant::now();
        let result = dwg_rs::load_section(data, &section.name);
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        match result {
            Ok(bytes) => {
                loaded += 1;
                total_bytes += bytes.len();
                total_time += elapsed_ms;
                let crc = dwg_rs::crc::crc16_arc(dwg_rs::crc::DWG_CRC_SEED, &bytes);
                let size_status = if section.size == 0 || bytes.len() as u64 == section.size {
                    "ok"
                } else {
                    "size-mismatch"
                };
                println!(
                    "  {:<28} len={:<9} pages={:<4} crc16=0x{:04X}  time={:.2}ms  size={}",
                    section.name,
                    bytes.len(),
                    section.pages.len(),
                    crc,
                    elapsed_ms,
                    size_status
                );
                if let Some(dir) = out_dir {
                    let file_name = format!("{:02}_{}.bin", index, sanitize(&section.name));
                    let path = dir.join(file_name);
                    if let Err(error) = fs::write(&path, &bytes) {
                        println!("    写出失败：{error}");
                    }
                }
            }
            Err(error) => {
                failed += 1;
                println!("  {:<28} 装配失败：{error}", section.name);
            }
        }
        index += 1;
    }
    println!(
        "总计：成功 {loaded} 段，失败 {failed} 段，解压 {} 字节，累计耗时 {:.2} ms",
        total_bytes, total_time
    );
}

fn find_section<'a>(info: &'a DwgInfo, name: &str) -> Option<&'a SectionInfo> {
    let canonical = match name {
        "AcDb:Objects" | "Objects" => dwg_rs::OBJECTS_SECTION,
        other => other,
    };
    info.sections
        .iter()
        .find(|section| section.name == canonical)
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn print_report(path: &Path, info: &DwgInfo) {
    let family = match info.version.container_family() {
        ContainerFamily::LegacyR13R2000 => "R13/R14/R2000 段目录",
        ContainerFamily::R2004Plus => "R2004+ 页表/SectionInfo",
        ContainerFamily::R2007 => "R2007 RS/R21 系统页",
    };
    println!("文件：{}", path.display());
    println!("大小：{} 字节", info.file_len);
    println!("版本：{}  容器：{}", info.version, family);

    match &info.layout {
        Layout::R2000 {
            descriptor_offset,
            section_count,
        } => {
            println!(
                "段目录：offset=0x{descriptor_offset:X} entries={section_count}（段数据不压缩）"
            );
        }
        Layout::PageMapped {
            page_map_addr,
            section_map_id,
            page_count,
        } => {
            println!(
                "页表：pageMapAddress=0x{page_map_addr:X} sectionMapID={section_map_id} 页表条目={page_count}"
            );
            if let Some(header) = &info.header {
                println!(
                    "容器头：appVersion={} codepage={}",
                    header.app_version, header.codepage
                );
            }
        }
        Layout::R2007 {
            page_map_file_offset,
            page_count,
            sections_amount,
        } => {
            println!(
                "页表：pageMapFileOffset=0x{page_map_file_offset:X} 页数={page_count} sectionsAmount={sections_amount}"
            );
        }
    }

    let placeholders = info
        .sections
        .iter()
        .filter(|section| section.is_empty_placeholder())
        .count();
    let valid = info.sections.len() - placeholders;
    if placeholders > 0 {
        println!(
            "段表：{} 项（有效 {valid} 项，另有 {placeholders} 个全零占位条目）",
            info.sections.len()
        );
    } else {
        println!("段表：{} 项", info.sections.len());
    }

    for (index, section) in info.sections.iter().enumerate() {
        print_section(index, section, &info.layout);
    }

    for note in &info.notes {
        println!("说明：{note}");
    }
    match &info.layout {
        Layout::R2007 { .. } => println!(
            "说明：R2007 数据页仍为 RS 编码（如声明加密还需 AES），本阶段只解析索引，未读取段载荷。"
        ),
        Layout::R2000 { .. } => {
            println!("说明：本阶段只读段目录，未解析 HeaderVars/Classes/ObjectMap 内容。")
        }
        Layout::PageMapped { .. } => {
            println!("说明：本阶段只读容器索引；段数据可用 --section/--sections 装配。")
        }
    }
}

fn print_section(index: usize, section: &SectionInfo, layout: &Layout) {
    if section.is_empty_placeholder() {
        println!("[{index:>2}] <全零占位条目>（size=0, pages=0，不是有效 section）");
        return;
    }
    let packed = section
        .packed_bytes()
        .map(|bytes| bytes.to_string())
        .unwrap_or_else(|| "-".to_string());
    let encoded = section
        .encoded
        .map(|value| value.to_string())
        .unwrap_or_else(|| "-".to_string());
    println!(
        "[{index:>2}] {:<24} size={:<10} max_decomp={:<10} codec={} encoded={} pages={} packed={}",
        section.name,
        section.size,
        section.max_decompressed_size,
        section.compressed,
        encoded,
        section.pages.len(),
        packed
    );

    if section.pages.is_empty() {
        println!("     页偏移：-");
        return;
    }
    let offsets: Vec<String> = section
        .page_offsets()
        .map(|offset| format!("0x{offset:X}"))
        .collect();
    for (chunk_index, chunk) in offsets.chunks(10).enumerate() {
        let base = chunk_index * 10;
        println!(
            "     页偏移[{base:>3}..{:<3}]：{}",
            base + chunk.len() - 1,
            chunk.join(" ")
        );
    }
    if matches!(layout, Layout::R2007 { .. }) {
        let sizes: Vec<String> = section
            .pages
            .iter()
            .map(|page| {
                format!(
                    "{}B→{}B",
                    page.compressed_size.unwrap_or(0),
                    page.data_size
                )
            })
            .collect();
        println!("     页压缩→解压：{}", sizes.join(" "));
    }
}

fn print_tocads(
    path: &Path,
    data: &[u8],
    info: &DwgInfo,
    out_path: &Path,
    tolerance: f64,
    reference_bulge: bool,
    paper: bool,
    parse_ms: f64,
    started: Instant,
) {
    print_compact_header(path, info);
    let t_decode = Instant::now();
    let scene = match scene::Scene::decode(data) {
        Ok(value) => value,
        Err(error) => {
            println!("实体/块表解码失败（按约定退出 0）：{error}");
            return;
        }
    };
    let decode_ms = t_decode.elapsed().as_secs_f64() * 1000.0;
    let t_tess = Instant::now();
    let options = scene::ExpandOptions {
        tess: tess::TessOptions { chord_tolerance: tolerance, reference_bulge, ..tess::TessOptions::default() },
        ..scene::ExpandOptions::default()
    };
    if paper {
        let t_paper = Instant::now();
        let paper_options = dwg_rs::PaperOptions {
            expand: options,
            ..dwg_rs::PaperOptions::default()
        };
        let paper_scene = dwg_rs::expand_paper(&scene, paper_options);
        if paper_scene.has_layout() {
            let paper_ms = t_paper.elapsed().as_secs_f64() * 1000.0;
            let Some(bounds) = tess::bounds_of(&paper_scene.segments) else {
                println!("图纸空间没有可写出的几何");
                return;
            };
            let chunks = cads::build_chunks_ext(
                &paper_scene.segments,
                &paper_scene.texts,
                &paper_scene.fills,
                bounds,
                cads::GRID_CELLS,
            );
            let stats = match cads::write_cads(out_path, &chunks, bounds) {
                Ok(stats) => stats,
                Err(error) => {
                    println!("写出 .cads 失败（按约定退出 0）：{error}");
                    return;
                }
            };
            let ps = &paper_scene.stats;
            println!(
                "图纸空间：实体 {} 条、INSERT {} 个、文本 {} 条、填充 {} 条；视口 {} 个（使用 {}、跳过 {}、回退 {}）",
                ps.paper_entities,
                ps.paper_inserts,
                ps.paper_texts,
                ps.paper_fills,
                ps.viewports,
                ps.viewports_used,
                ps.viewports_skipped,
                ps.viewports_fallback,
            );
            if let Some(rect) = ps.page_rect {
                println!(
                    "图幅（启发式：最大闭合矩形）：({:.3}, {:.3}) - ({:.3}, {:.3})",
                    rect[0], rect[1], rect[2], rect[3]
                );
            }
            for rect in &ps.viewport_rects {
                println!(
                    "视口矩形：({:.3}, {:.3}) - ({:.3}, {:.3})",
                    rect[0], rect[1], rect[2], rect[3]
                );
            }
            if ps.viewports_fallback > 0 {
                println!("注意：有 {} 个视口的视图中心与模型内容不符，已按模型内容自适应（启发式，非 AutoCAD 语义）", ps.viewports_fallback);
            }
            println!(
                "展开：图纸段 {} + 视口模型段 {} = {}；INSERT {} 个、环 {}、缺块 {}、截断 {}",
                ps.paper_segments,
                ps.model_segments,
                ps.segments,
                ps.expanded_inserts,
                ps.cycles,
                ps.missing_blocks,
                ps.truncated,
            );
            println!(
                "bbox：({:.3}, {:.3}) - ({:.3}, {:.3})  span=({:.3}, {:.3})",
                bounds.min_x,
                bounds.min_y,
                bounds.max_x,
                bounds.max_y,
                bounds.max_x - bounds.min_x,
                bounds.max_y - bounds.min_y,
            );
            println!(
                "分块：{} 块，cell={:.6}，段记录 {:.3} MB",
                stats.chunks,
                stats.cell,
                stats.segs as f64 * cads::SEG_SIZE as f64 / 1e6
            );
            println!(
                "耗时：解析 {:.2} ms / 实体与块表解码 {:.2} ms / 图纸空间展开 {:.2} ms / 总计 {:.2} ms",
                parse_ms,
                decode_ms,
                paper_ms,
                started.elapsed().as_secs_f64() * 1000.0
            );
            println!(
                "已写出：{}（{} 字节，{} 段，{} 文本，{} 填充，{} 块）",
                out_path.display(),
                stats.bytes,
                stats.segs,
                stats.texts,
                stats.fills,
                stats.chunks
            );
            return;
        }
        println!("该图没有可展开的图纸空间内容（视口 {} 个），回退模型空间展开", paper_scene.stats.viewports);
    }
    let expanded = scene.expand(options);
    let segments = &expanded.segments;
    let tess_ms = t_tess.elapsed().as_secs_f64() * 1000.0;
    let t_text = Instant::now();
    let expanded_texts = entities::text::expand_texts(&scene, options);
    let texts_ms = t_text.elapsed().as_secs_f64() * 1000.0;
    let t_fill = Instant::now();
    let expanded_fills = fills::expand_fills(&scene, options);
    let fills_ms = t_fill.elapsed().as_secs_f64() * 1000.0;
    let Some(bounds) = tess::bounds_of(segments) else {
        println!("没有可写出的几何（展开实体数 {}）", expanded.stats.expanded_entities);
        return;
    };
    let chunks = cads::build_chunks_ext(
        segments,
        &expanded_texts.records,
        &expanded_fills.records,
        bounds,
        cads::GRID_CELLS,
    );
    let t_write = Instant::now();
    let stats = match cads::write_cads(out_path, &chunks, bounds) {
        Ok(stats) => stats,
        Err(error) => {
            println!("写出 .cads 失败（按约定退出 0）：{error}");
            return;
        }
    };
    let write_ms = t_write.elapsed().as_secs_f64() * 1000.0;
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;
    let ds = &scene.data.stats;
    let es = &expanded.stats;
    println!("对象图：引用 {} 条", ds.references);
    println!(
        "块表：{} 个块定义；模型空间实体 {} 条、INSERT {} 条",
        es.block_count, es.model_entities, es.model_inserts
    );
    println!(
        "展开实体：{}（LINE {}, ARC {}, CIRCLE {}, LWPOLYLINE {}），最大深度 {}，环 {}，缺块 {}，截断 {}",
        es.expanded_entities,
        es.entities_by_kind[0],
        es.entities_by_kind[1],
        es.entities_by_kind[2],
        es.entities_by_kind[3],
        es.max_depth,
        es.cycles,
        es.missing_blocks,
        es.truncated,
    );
    println!(
        "细分段数：{}（LINE {}, ARC {}, CIRCLE {}, LWPOLYLINE {}）",
        segments.len(),
        es.segments_by_kind[0],
        es.segments_by_kind[1],
        es.segments_by_kind[2],
        es.segments_by_kind[3],
    );
    println!(
        "文本：对象 {}（TEXT {} / MTEXT {} / ATTRIB {} / MULTILEADER {}，失败 {}），模型空间 {}、块内 {}，展开 {}（深度 {}，缺块 {}，截断 {}，空串跳过 {}）",
        scene.data.stats.texts,
        scene
            .data
            .texts
            .iter()
            .filter(|t| t.kind == entities::TextKind::Text && !t.attrib)
            .count(),
        scene
            .data
            .texts
            .iter()
            .filter(|t| t.kind == entities::TextKind::MText)
            .count(),
        scene.data.stats.attribs,
        scene.data.stats.mleaders,
        scene.data.stats.text_failed + scene.data.stats.mleader_failed,
        expanded_texts.stats.model_texts,
        expanded_texts.stats.block_texts,
        expanded_texts.stats.expanded_texts,
        expanded_texts.stats.max_depth,
        expanded_texts.stats.missing_blocks,
        expanded_texts.stats.truncated,
        expanded_texts.stats.empty_texts,
    );
    let mut dim_kinds = [0usize; entities::DimensionKind::COUNT];
    for dimension in &scene.data.dimensions {
        dim_kinds[dimension.kind.index()] += 1;
    }
    println!(
        "标注：DIMENSION 对象 {}（解出匿名块 {}，失败 {}），匿名块展开 {} 个、文字 {} 条（MULTILEADER 目标 {}，失败 {}）",
        scene.data.stats.dimension_targets,
        scene.data.stats.dimensions,
        scene.data.stats.dimension_failed,
        expanded_texts.stats.dimension_blocks,
        expanded_texts.stats.dimension_texts,
        scene.data.stats.mleader_targets,
        scene.data.stats.mleader_failed,
    );
    println!(
        "标注几何：展开 {} 条（{} 段，其中匿名块已是父空间坐标 {} 条），跳过（匿名块已由 INSERT 展开）{}，匿名块缺失 {}；类型 ORDINATE {} / LINEAR {} / ALIGNED {} / ANG3PT {} / ANG2LN {} / RADIUS {} / DIAMETER {}",
        expanded.stats.dimensions,
        expanded.stats.dimension_segments,
        expanded.stats.dimension_parent_space,
        expanded.stats.dimension_skipped,
        expanded.stats.dimension_missing,
        dim_kinds[0],
        dim_kinds[1],
        dim_kinds[2],
        dim_kinds[3],
        dim_kinds[4],
        dim_kinds[5],
        dim_kinds[6],
    );
    println!(
        "填充：对象 {}（HATCH {} / SOLID {} / TRACE {}，失败 {}），模型空间 {}、块内 {}，展开 {}（深度 {}，缺块 {}，截断 {}）",
        scene.data.stats.fills,
        scene.data.fills.iter().filter(|f| f.kind == entities::FillKind::Hatch).count(),
        scene.data.fills.iter().filter(|f| f.kind == entities::FillKind::Solid).count(),
        scene.data.fills.iter().filter(|f| f.kind == entities::FillKind::Trace).count(),
        scene.data.stats.fill_failed,
        expanded_fills.stats.model_fills,
        expanded_fills.stats.block_fills,
        expanded_fills.stats.expanded_fills,
        expanded_fills.stats.max_depth,
        expanded_fills.stats.missing_blocks,
        expanded_fills.stats.truncated,
    );
    println!(
        "bbox：({:.3}, {:.3}) - ({:.3}, {:.3})  span=({:.3}, {:.3})",
        bounds.min_x,
        bounds.min_y,
        bounds.max_x,
        bounds.max_y,
        bounds.max_x - bounds.min_x,
        bounds.max_y - bounds.min_y,
    );
    println!(
        "分块：{} 块，cell={:.6}，段记录 {:.3} MB",
        stats.chunks,
        stats.cell,
        stats.segs as f64 * cads::SEG_SIZE as f64 / 1e6
    );
    println!(
        "耗时：解析 {:.2} ms / 实体与块表解码 {:.2} ms / 展开+细分 {:.2} ms / 文本 {:.2} ms / 填充 {:.2} ms / 写出 {:.2} ms / 总计 {:.2} ms",
        parse_ms, decode_ms, tess_ms, texts_ms, fills_ms, write_ms, total_ms
    );
    println!(
        "已写出：{}（{} 字节，{} 段，{} 文本，{} 填充，{} 块）",
        out_path.display(),
        stats.bytes,
        stats.segs,
        stats.texts,
        stats.fills,
        stats.chunks
    );
}
