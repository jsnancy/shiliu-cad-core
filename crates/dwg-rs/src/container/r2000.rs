//! R13/R14/R2000（AC1012/AC1014/AC1015）容器层解析。
//!
//! 这一代文件没有压缩段表：0x15 处是 u32 条目数，0x19 起每条 9 字节
//! `record_no(u8) + offset(u32) + size(u32)`，段数据在文件中原样存放。
//! 本模块只列目录，不读取段内容。

use crate::container::ContainerRead;
use crate::version::DwgVersion;
use crate::{DwgError, Layout, Result, SectionInfo, SectionPageInfo};

/// 段目录条目数所在偏移。
pub const DIRECTORY_OFFSET: usize = 0x15;
/// 第一条段目录记录的偏移。
pub const FIRST_ENTRY_OFFSET: usize = 0x19;
/// 每条目录记录的长度。
pub const ENTRY_SIZE: usize = 9;
/// 目录条目数上限（超过视为文件损坏）。
pub const MAX_ENTRIES: usize = 64;

/// R2000 段目录记录。
#[derive(Debug, Clone, Copy)]
pub struct SectionDirEntry {
    pub record_no: u8,
    pub offset: u32,
    pub size: u32,
}

/// 段号语义（与 参考实现 `SectionKind` 一致）。
pub fn section_name(record_no: u8) -> String {
    match record_no {
        0 => "HeaderVars".to_string(),
        1 => "Classes".to_string(),
        2 => "ObjectMap".to_string(),
        3 => "Unknown3".to_string(),
        4 => "Measurement".to_string(),
        other => format!("Section{other}"),
    }
}

/// 解析 0x15 处的段目录。
pub fn parse_directory(data: &[u8]) -> Result<Vec<SectionDirEntry>> {
    if data.len() < DIRECTORY_OFFSET + 4 {
        return Err(DwgError::new("文件过小，缺少 R2000 段目录条目数"));
    }
    let count = u32::from_le_bytes(
        data[DIRECTORY_OFFSET..DIRECTORY_OFFSET + 4]
            .try_into()
            .expect("长度已检查"),
    ) as usize;
    if count > MAX_ENTRIES {
        return Err(DwgError::new(format!(
            "R2000 段目录条目数异常：{count}（上限 {MAX_ENTRIES}）"
        )));
    }
    let needed = count
        .checked_mul(ENTRY_SIZE)
        .and_then(|n| n.checked_add(FIRST_ENTRY_OFFSET))
        .ok_or_else(|| DwgError::new("R2000 段目录长度溢出"))?;
    if needed > data.len() {
        return Err(DwgError::new(format!(
            "R2000 段目录截断：需要 {needed} 字节，文件只有 {} 字节",
            data.len()
        )));
    }
    let mut entries = Vec::with_capacity(count);
    let mut offset = FIRST_ENTRY_OFFSET;
    for _ in 0..count {
        entries.push(SectionDirEntry {
            record_no: data[offset],
            offset: u32::from_le_bytes(
                data[offset + 1..offset + 5]
                    .try_into()
                    .expect("长度已检查"),
            ),
            size: u32::from_le_bytes(
                data[offset + 5..offset + 9]
                    .try_into()
                    .expect("长度已检查"),
            ),
        });
        offset += ENTRY_SIZE;
    }
    Ok(entries)
}

/// 读取 R2000 文件容器目录。
pub fn read(data: &[u8], _version: DwgVersion) -> Result<ContainerRead> {
    let entries = parse_directory(data)?;
    let mut notes = Vec::new();
    let mut sections = Vec::with_capacity(entries.len());
    for entry in &entries {
        let end = u64::from(entry.offset) + u64::from(entry.size);
        if end > data.len() as u64 {
            notes.push(format!(
                "段 {}（{}）越界：offset=0x{:X} size={}，文件仅 {} 字节；仅打印目录不做读取",
                entry.record_no,
                section_name(entry.record_no),
                entry.offset,
                entry.size,
                data.len()
            ));
        }
        sections.push(SectionInfo {
            name: section_name(entry.record_no),
            size: u64::from(entry.size),
            max_decompressed_size: 0,
            // R2000 段不压缩；用 0 与 R2004+ 的 codec 字段区分。
            compressed: 0,
            section_id: u32::from(entry.record_no),
            encrypted: 0,
            encoded: None,
            pages: vec![SectionPageInfo {
                page_id: u64::from(entry.record_no),
                data_size: u64::from(entry.size),
                offset: u64::from(entry.offset),
                packed_size: Some(u64::from(entry.size)),
                compressed_size: None,
            }],
        });
    }
    if entries.is_empty() {
        notes.push("R2000 段目录为空".to_string());
    }
    Ok(ContainerRead {
        header: None,
        layout: Layout::R2000 {
            descriptor_offset: DIRECTORY_OFFSET as u64,
            section_count: entries.len(),
        },
        sections,
        notes,
    })
}

/// 按名字读取一个 R13/R14/R2000 段（这一代段数据不压缩，直接切片）。
///
/// 段号语义固定为 0=HeaderVars、1=Classes、2=ObjectMap、3=Unknown3、
/// 4=Measurement；`AcDb:` 前缀会被忽略，`Header` 视作 `HeaderVars` 的别名。
pub fn load_named_section(data: &[u8], name: &str) -> Result<Vec<u8>> {
    let entries = parse_directory(data)?;
    let record_no = record_no_for_name(name).ok_or_else(|| {
        DwgError::new(format!(
            "R2000 没有名为 {name:?} 的段（可用：HeaderVars/Classes/ObjectMap/Unknown3/Measurement）"
        ))
    })?;
    let entry = entries
        .iter()
        .find(|entry| entry.record_no == record_no)
        .ok_or_else(|| {
            DwgError::new(format!(
                "R2000 段目录中没有 record_no={record_no}（{name:?}）"
            ))
        })?;
    let start = usize::try_from(entry.offset)
        .map_err(|_| DwgError::new(format!("R2000 段偏移超界：{}", entry.offset)))?;
    let end = start
        .checked_add(entry.size as usize)
        .ok_or_else(|| DwgError::new("R2000 段长度溢出"))?;
    let bytes = data.get(start..end).ok_or_else(|| {
        DwgError::new(format!(
            "R2000 段 {} 越界：offset=0x{:X} size={}，文件 {} 字节",
            entry.record_no,
            entry.offset,
            entry.size,
            data.len()
        ))
    })?;
    Ok(bytes.to_vec())
}

fn record_no_for_name(name: &str) -> Option<u8> {
    let bare = name.strip_prefix("AcDb:").unwrap_or(name);
    match bare {
        "HeaderVars" | "Header" => Some(0),
        "Classes" => Some(1),
        "ObjectMap" => Some(2),
        "Unknown3" => Some(3),
        "Measurement" => Some(4),
        other => other
            .strip_prefix("Section")
            .and_then(|value| value.parse::<u8>().ok()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_two_entries() {
        let mut data = vec![0u8; 0x19 + ENTRY_SIZE * 2];
        data[0x15..0x19].copy_from_slice(&2u32.to_le_bytes());
        data[0x19] = 0; // HeaderVars
        data[0x1A..0x1E].copy_from_slice(&0x100u32.to_le_bytes());
        data[0x1E..0x22].copy_from_slice(&0x40u32.to_le_bytes());
        data[0x22] = 1; // Classes
        data[0x23..0x27].copy_from_slice(&0x200u32.to_le_bytes());
        data[0x27..0x2B].copy_from_slice(&0x80u32.to_le_bytes());

        let entries = parse_directory(&data).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].record_no, 0);
        assert_eq!(entries[0].offset, 0x100);
        assert_eq!(entries[1].record_no, 1);
        assert_eq!(entries[1].size, 0x80);
        assert_eq!(section_name(2), "ObjectMap");
    }

    #[test]
    fn rejects_absurd_count() {
        let mut data = vec![0u8; 0x19];
        data[0x15..0x19].copy_from_slice(&65u32.to_le_bytes());
        assert!(parse_directory(&data).is_err());
    }
}
