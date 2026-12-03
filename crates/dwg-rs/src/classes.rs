//! `AcDb:Classes` 动态类名表解析。
//!
//! R2004 及更早版本的类名以 3 个内联文本（app/cpp/dxf）跟在数值字段后；
//! R2007+ 的数值区连续，类名集中放在段尾的 UTF-16 字符串流里，流起点由
//! 段尾 16 字节长度字段推算。段头布局在版本间存在抖动，这里沿用参考实现
//! 的「候选布局探测」：R2010+（RL hsize + RL bitsize + BS max）、R2007
//! （RL bitsize + BS max）、R2004（BS max），选中后读取公共尾部。
//!
//! 类表解析失败不影响对象总数统计：固定类型码（<500）不依赖该表。

use std::io;

use crate::bitstream::{invalid, BitReader};
use crate::DwgVersion;

const SENTINEL_CLASSES_BEFORE: [u8; 16] = [
    0x8D, 0xA1, 0xC4, 0xB8, 0xC4, 0xA9, 0xF8, 0xC5, 0xC0, 0xDC, 0xF4, 0x5F, 0xE7, 0xCF, 0xB6,
    0x8A,
];

const STRING_STREAM_META_BITS: u64 = 16 * 8;

/// 类表条目。
#[derive(Debug, Clone)]
pub struct ClassInfo {
    pub class_number: u16,
    pub item_class_id: u16,
    /// 类名（DXF 名）；仅当解析出非空字符串时为 `Some`。
    pub name: Option<String>,
}

/// 解析类段，返回按出现顺序排列的条目。
pub fn parse_classes(data: &[u8], version: DwgVersion) -> io::Result<Vec<ClassInfo>> {
    let mut reader = BitReader::new(data);
    let before = reader.read_rcs(SENTINEL_CLASSES_BEFORE.len())?;
    if before != SENTINEL_CLASSES_BEFORE {
        return Err(invalid("类段前哨兵不匹配"));
    }
    let _size = reader.read_rl()?;
    let max_class_number = locate_class_header(&mut reader)?;
    // 公共尾部：RC zero1 + B flag。
    let _zero = reader.read_rc()?;
    let _flag = reader.read_bit()?;

    let inline_names = !matches!(
        version,
        DwgVersion::R2007 | DwgVersion::R2010 | DwgVersion::R2013 | DwgVersion::R2018
    );

    let mut classes = Vec::new();
    for _ in 0..100_000 {
        if reader.bit_pos() > (data.len() as u64) * 8 {
            return Err(invalid("类段条目截断"));
        }
        let entry = read_class_entry(&mut reader, inline_names)?;
        let done = entry.class_number == max_class_number;
        classes.push(entry);
        if done {
            break;
        }
    }

    if !inline_names {
        fill_class_names_from_stream(data, &reader, &mut classes);
    }
    Ok(classes)
}

fn locate_class_header(reader: &mut BitReader<'_>) -> io::Result<u16> {
    // 候选顺序与参考实现一致：新布局在前，失败即回滚到探测前位置。
    let probes: [fn(&mut BitReader<'_>) -> Option<u16>; 3] = [
        |r| {
            r.read_rl().ok()?;
            r.read_rl().ok()?;
            read_class_max(r)
        },
        |r| {
            r.read_rl().ok()?;
            read_class_max(r)
        },
        read_class_max,
    ];
    for probe in probes {
        let mut trial = reader.clone();
        if let Some(max) = probe(&mut trial) {
            *reader = trial;
            return Ok(max);
        }
    }
    Err(invalid("类段头解析失败（max_num 异常）"))
}

fn read_class_max(reader: &mut BitReader<'_>) -> Option<u16> {
    let max = reader.read_bs().ok()?;
    if max < 100 {
        return None;
    }
    let zero = reader.read_rc().ok()?;
    if zero != 0 {
        return None;
    }
    Some(max)
}

fn read_class_entry(reader: &mut BitReader<'_>, inline_names: bool) -> io::Result<ClassInfo> {
    let class_number = reader.read_bs()?;
    let _proxy_flags = reader.read_bs()?;
    let mut dxf_name = None;
    if inline_names {
        for index in 0..3 {
            let name = reader.read_tv()?;
            if index == 2 {
                dxf_name = Some(name);
            }
        }
    }
    let _zombie = reader.read_bit()?;
    let item_class_id = reader.read_bs()?;
    for index in 0..5 {
        match index {
            1 | 2 => {
                reader.read_bs()?;
            }
            _ => {
                reader.read_bl()?;
            }
        }
    }
    Ok(ClassInfo {
        class_number,
        item_class_id,
        name: dxf_name.filter(|name| !name.is_empty()),
    })
}

fn fill_class_names_from_stream(
    data: &[u8],
    reader: &BitReader<'_>,
    classes: &mut [ClassInfo],
) {
    if classes.is_empty() {
        return;
    }
    let mut candidates = vec![reader.bit_pos()];
    if let Some(base) = string_stream_base(data) {
        candidates.push(base);
    }
    let mut best_score = i32::MIN;
    let mut best_names: Vec<String> = Vec::new();
    for start in candidates {
        let Some(names) = read_class_names_at(data, start, classes.len()) else {
            continue;
        };
        let score: i32 = names.iter().map(|name| class_name_score(name)).sum();
        if score > best_score {
            best_score = score;
            best_names = names;
        }
    }
    for (entry, name) in classes.iter_mut().zip(best_names) {
        if !name.is_empty() {
            entry.name = Some(name);
        }
    }
}

fn read_class_names_at(data: &[u8], start_bit: u64, count: usize) -> Option<Vec<String>> {
    let mut reader = BitReader::at_bit(data, start_bit).ok()?;
    let mut names = Vec::with_capacity(count);
    for _ in 0..count {
        let mut name = String::new();
        for index in 0..3 {
            let value = reader.read_tu().ok()?;
            if index == 2 {
                name = value;
            }
        }
        names.push(name);
    }
    Some(names)
}

/// 从段尾 16 字节长度字段推算字符串流起点（位偏移）。
fn string_stream_base(data: &[u8]) -> Option<u64> {
    let total_bits = (data.len() as u64) * 8;
    if total_bits <= STRING_STREAM_META_BITS + 1 {
        return None;
    }
    let present = BitReader::at_bit(data, total_bits - 1).ok()?.read_bit().ok()?;
    if present == 0 {
        return None;
    }
    let mut size_field_start = total_bits - STRING_STREAM_META_BITS;
    let low = BitReader::at_bit(data, size_field_start)
        .ok()?
        .read_rs()
        .ok()?;
    let mut stream_size_bits = low as u64;
    if low & 0x8000 != 0 {
        if size_field_start < STRING_STREAM_META_BITS {
            return None;
        }
        size_field_start -= STRING_STREAM_META_BITS;
        let high = BitReader::at_bit(data, size_field_start)
            .ok()?
            .read_rs()
            .ok()?;
        stream_size_bits = (low & 0x7FFF) as u64 | (high as u64) << 15;
    }
    if size_field_start < stream_size_bits {
        return None;
    }
    Some(size_field_start - stream_size_bits)
}

fn class_name_score(name: &str) -> i32 {
    if name.is_empty() {
        return -16;
    }
    let mut score = 0;
    for ch in name.chars() {
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            score += 4;
        } else if matches!(ch, '_' | '$' | '*') {
            score += 2;
        } else if ch.is_ascii_lowercase() {
            score += 1;
        } else if (ch as u32) < 0x20 {
            score -= 12;
        } else {
            score -= 4;
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_name_score_prefers_identifier() {
        assert!(class_name_score("TCH_TEXT") > class_name_score("tch_text"));
        assert!(class_name_score("LINE") > class_name_score("\u{1}\u{2}"));
        assert_eq!(class_name_score(""), -16);
    }

    #[test]
    fn rejects_bad_sentinel() {
        assert!(parse_classes(&[0u8; 32], DwgVersion::R2010).is_err());
    }
}
