//! 本机样图的集成验收测试。
//!
//! 默认读取 `~/示例文件`；可用环境变量 `DWG_SAMPLES_DIR` 覆盖。
//! 目录不存在时测试自动跳过（把仓库拿到别的机器上也能 `cargo test`）。

use std::path::PathBuf;

use dwg_rs::crc::{crc16_arc, DWG_CRC_SEED};
use dwg_rs::{load_section, DwgVersion, Layout};

fn samples_dir() -> PathBuf {
    std::env::var_os("DWG_SAMPLES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("示例文件"))
}

#[test]
fn all_sample_dwg_files_parse_without_panic() {
    let dir = samples_dir();
    if !dir.is_dir() {
        eprintln!("跳过：示例目录 {} 不存在", dir.display());
        return;
    }
    let mut count = 0usize;
    for entry in std::fs::read_dir(&dir).expect("读取示例目录失败") {
        let path = entry.expect("读取目录项失败").path();
        let is_dwg = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dwg"));
        if !is_dwg {
            continue;
        }
        count += 1;
        let info = dwg_rs::inspect_path(&path)
            .unwrap_or_else(|error| panic!("{} 解析失败：{error}", path.display()));
        assert!(
            info.file_len > 0,
            "{} 文件长度为 0",
            path.display()
        );
        assert!(
            !info.sections.is_empty(),
            "{} 没有解析出任何 section",
            path.display()
        );
        assert!(
            info.sections.len() >= 5,
            "{} 只解析出 {} 个 section，疑似段表损坏",
            path.display(),
            info.sections.len()
        );
        assert!(
            info.sections
                .iter()
                .any(|section| !section.is_empty_placeholder()),
            "{} 的段表全部是占位条目",
            path.display()
        );
    }
    assert!(count >= 8, "示例目录只有 {count} 个 dwg，少于 8 个");
}

#[test]
fn ac1024_is_r2010_and_page_mapped() {
    let path = samples_dir().join("AC-02-D_t8.dwg");
    if !path.is_file() {
        eprintln!("跳过：{} 不存在", path.display());
        return;
    }
    let info = dwg_rs::inspect_path(&path).expect("解析 AC-02-D_t8.dwg 失败");
    assert_eq!(info.version, DwgVersion::R2010, "AC1024 必须识别为 R2010");
    assert_eq!(info.sections.len(), 14, "黄金输出：14 个段表条目");
    assert!(
        matches!(
            info.layout,
            Layout::PageMapped {
                page_count: 487,
                section_map_id: 488,
                ..
            }
        ),
        "黄金输出：487 个有效页、段表页 id=488，实际 {:?}",
        info.layout
    );
    let objects = info
        .sections
        .iter()
        .find(|section| section.name == "AcDb:AcDbObjects")
        .expect("缺少 AcDb:AcDbObjects 段");
    assert_eq!(objects.size, 13_697_204);
    assert_eq!(objects.pages.len(), 462);
    assert_eq!(objects.max_decompressed_size, 29_696);
}

#[test]
fn ac1018_is_r2004_family() {
    let path = samples_dir().join("DG9洞门加固4种布桩.dwg");
    if !path.is_file() {
        eprintln!("跳过：{} 不存在", path.display());
        return;
    }
    let info = dwg_rs::inspect_path(&path).expect("解析 AC1018 样图失败");
    assert_eq!(info.version, DwgVersion::R2004);
    assert_eq!(info.sections.len(), 13);
    assert!(matches!(info.layout, Layout::PageMapped { .. }));
}


/// 8 个样图的 Objects 段解压结果必须与 参考实现一致：长度、CRC16 都
/// 以 参考侧 `assembleSection` 的输出为准（见 /tmp/ref_sections_manifest.txt）。
#[test]
fn every_sample_objects_section_matches_go_golden() {
    let dir = samples_dir();
    if !dir.is_dir() {
        eprintln!("跳过：示例目录 {} 不存在", dir.display());
        return;
    }
    let expected: [(&str, u64, u16); 8] = [
        ("AC-02-D_t8.dwg", 13_697_204, 0xB0C1),
        ("AC-02-ES_t8.dwg", 3_553_806, 0x2766),
        ("AC-02-M_t8.dwg", 2_603_936, 0xFC9B),
        ("AC-02-N_t8.dwg", 429_086, 0x80E0),
        ("DG9洞门加固4种布桩.dwg", 282_579, 0x4798),
        (
            "cityD-ics.dwg",
            1_754_987,
            0x18B4,
        ),
        (
            "cityC-plan.dwg",
            890_120,
            0x650F,
        ),
        ("station-out.dwg", 4_891_309, 0x8058),
    ];
    let mut checked = 0usize;
    for (file, size, crc) in expected {
        let path = dir.join(file);
        if !path.is_file() {
            eprintln!("跳过：{} 不存在", path.display());
            continue;
        }
        let data = std::fs::read(&path).expect("读取样图失败");
        let info = dwg_rs::inspect_bytes(&data).expect("解析容器失败");
        let objects = info
            .sections
            .iter()
            .find(|section| section.name == "AcDb:AcDbObjects")
            .expect("缺少 AcDb:AcDbObjects 段");
        assert_eq!(objects.size, size, "{} 的段声明尺寸不符", file);
        let bytes = load_section(&data, "AcDb:AcDbObjects")
            .unwrap_or_else(|error| panic!("{} Objects 解压失败：{error}", file));
        assert_eq!(bytes.len() as u64, size, "{} Objects 解压长度不符", file);
        assert_eq!(
            crc16_arc(DWG_CRC_SEED, &bytes),
            crc,
            "{} Objects CRC16 与 参考实现不一致",
            file
        );
        let alias = load_section(&data, "AcDb:Objects")
            .unwrap_or_else(|error| panic!("{} 的 AcDb:Objects 别名失败：{error}", file));
        assert_eq!(alias.len(), bytes.len(), "{} 别名结果长度不符", file);
        checked += 1;
    }
    assert!(checked >= 8, "只校验了 {checked} 个样图，少于 8 个");
}

/// AC-02-D_t8.dwg 的三个小段也与 参考实现逐字节一致（长度 + CRC16）。
#[test]
fn ac1024_key_sections_match_go_crc() {
    let path = samples_dir().join("AC-02-D_t8.dwg");
    if !path.is_file() {
        eprintln!("跳过：{} 不存在", path.display());
        return;
    }
    let data = std::fs::read(&path).expect("读取样图失败");
    for (name, size, crc) in [
        ("AcDb:Header", 922u64, 0x4992u16),
        ("AcDb:Classes", 15_082, 0x21E1),
        ("AcDb:Handles", 337_450, 0xAC6A),
        ("AcDb:AcDbObjects", 13_697_204, 0xB0C1),
    ] {
        let bytes = load_section(&data, name)
            .unwrap_or_else(|error| panic!("{name} 解压失败：{error}"));
        assert_eq!(bytes.len() as u64, size, "{name} 长度不符");
        assert_eq!(
            crc16_arc(DWG_CRC_SEED, &bytes),
            crc,
            "{name} CRC16 与 参考实现不一致"
        );
    }
    assert!(
        load_section(&data, "AcDb:Nope").is_err(),
        "不存在的段必须报错"
    );
}

/// 对象图第一阶段：8 个样图的对象总数、类号数与类表条目数必须与参考实现一致。
#[test]
fn objects_index_matches_reference_totals() {
    use dwg_rs::classes::parse_classes;
    use dwg_rs::objectmap::parse_object_map;
    use dwg_rs::objects::scan_objects;

    let dir = samples_dir();
    if !dir.is_dir() {
        eprintln!("跳过：示例目录 {} 不存在", dir.display());
        return;
    }
    // (文件, 对象总数, 对象里出现的类号数, 类表有名称条目数)
    let expected: [(&str, usize, usize, usize); 8] = [
        ("AC-02-D_t8.dwg", 115_238, 116, 99),
        ("AC-02-ES_t8.dwg", 33_678, 98, 86),
        ("AC-02-M_t8.dwg", 21_081, 108, 89),
        ("AC-02-N_t8.dwg", 2_728, 74, 83),
        ("DG9洞门加固4种布桩.dwg", 1_537, 51, 20),
        (
            "cityD-ics.dwg",
            16_320,
            52,
            26,
        ),
        (
            "cityC-plan.dwg",
            17_798,
            45,
            7,
        ),
        ("station-out.dwg", 21_818, 55, 58),
    ];
    let mut checked = 0usize;
    for (file, total, classes_in_objects, class_table_named) in expected {
        let path = dir.join(file);
        if !path.is_file() {
            eprintln!("跳过：{} 不存在", path.display());
            continue;
        }
        let data = std::fs::read(&path).expect("读取样图失败");
        let info = dwg_rs::inspect_bytes(&data).expect("解析容器失败");
        let handles = load_section(&data, "AcDb:Handles").expect("读取句柄索引失败");
        let refs = parse_object_map(&handles).expect("解析句柄索引失败");
        assert_eq!(refs.len(), total, "{file} 句柄索引条数不符");
        let objects_data = load_section(&data, "AcDb:AcDbObjects").expect("读取对象段失败");
        let scan = scan_objects(&objects_data, &refs, info.version.is_r2010_plus())
            .expect("扫描对象记录失败");
        assert_eq!(scan.parsed(), total, "{file} 对象总数不符");
        assert_eq!(scan.failed, 0, "{file} 存在解析失败的对象记录");
        assert_eq!(
            scan.class_counts().len(),
            classes_in_objects,
            "{file} 对象里出现的类号数不符"
        );

        let class_data = load_section(&data, "AcDb:Classes").expect("读取类表失败");
        let classes = parse_classes(&class_data, info.version).expect("解析类表失败");
        assert_eq!(
            classes.iter().filter(|entry| entry.name.is_some()).count(),
            class_table_named,
            "{file} 类表有名称条目数不符"
        );
        checked += 1;
    }
    assert!(checked >= 8, "只校验了 {checked} 个样图，少于 8 个");
}

/// AC-02-D_t8.dwg 的对象类型分布前几名做黄金断言。
#[test]
fn ac1024_object_top_classes_match_reference() {
    use dwg_rs::objectmap::parse_object_map;
    use dwg_rs::objects::scan_objects;

    let path = samples_dir().join("AC-02-D_t8.dwg");
    if !path.is_file() {
        eprintln!("跳过：{} 不存在", path.display());
        return;
    }
    let data = std::fs::read(&path).expect("读取样图失败");
    let info = dwg_rs::inspect_bytes(&data).expect("解析容器失败");
    let refs = parse_object_map(&load_section(&data, "AcDb:Handles").expect("句柄索引"))
        .expect("解析句柄索引");
    let objects_data = load_section(&data, "AcDb:AcDbObjects").expect("对象段");
    let scan = scan_objects(&objects_data, &refs, info.version.is_r2010_plus()).expect("扫描");
    let counts = scan.class_counts();
    assert_eq!(counts.get(&0x13), Some(&50_709), "LINE 数量不符");
    assert_eq!(counts.get(&0x4D), Some(&12_182), "LWPOLYLINE 数量不符");
    assert_eq!(counts.get(&0x4F), Some(&10_930), "XRECORD 数量不符");
    assert_eq!(counts.get(&0x2A), Some(&4_772), "DICTIONARY 数量不符");
}
