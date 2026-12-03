//! `AcDb:AcDbObjects` 对象记录头扫描。
//!
//! 本阶段只解析对象记录的最小前缀，不进入实体字段：
//! - MS 记录长度；
//! - R2010+：`UMC handle-stream-size` + `OT 类型码`；更早版本：`BS 类型码`；
//! - 对象图条目的句柄与段内偏移。
//!
//! 记录体可能从字节中间开始（MS 读取后 `body_bit` 非 0），因此所有对象头
//! 解析都走按位读取。

use std::collections::BTreeMap;
use std::io;

use crate::bitstream::BitReader;
use crate::classes::ClassInfo;
use crate::objectmap::ObjectRef;

/// 一个对象的记录头信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectEntry {
    pub handle: u64,
    /// 对象记录在 `AcDb:AcDbObjects` 段内的字节偏移。
    pub offset: u32,
    pub type_code: u16,
    /// MS 字段声明的数据大小（不含 CRC；R2010+ 也不含尾部句柄流尺寸字段）。
    pub size: u32,
}

/// 扫描结果。
#[derive(Debug, Clone)]
pub struct ScanResult {
    /// 对象图条目总数。
    pub references: usize,
    /// 成功解析出对象头的条目。
    pub entries: Vec<ObjectEntry>,
    /// 解析失败的条目数（坏偏移、长度为 0、类型码为 0、越界）。
    pub failed: usize,
}

impl ScanResult {
    /// 按类型码聚合的对象数。
    pub fn class_counts(&self) -> BTreeMap<u16, usize> {
        let mut counts = BTreeMap::new();
        for entry in &self.entries {
            *counts.entry(entry.type_code).or_insert(0) += 1;
        }
        counts
    }

    pub fn parsed(&self) -> usize {
        self.entries.len()
    }
}

/// 扫描对象段中所有对象图条目对应的记录头。
pub fn scan_objects(
    objects_data: &[u8],
    refs: &[ObjectRef],
    r2010_plus: bool,
) -> io::Result<ScanResult> {
    let mut entries = Vec::with_capacity(refs.len());
    let mut failed = 0;
    for reference in refs {
        match parse_object_header(objects_data, reference, r2010_plus) {
            Some(entry) => entries.push(entry),
            None => failed += 1,
        }
    }
    Ok(ScanResult {
        references: refs.len(),
        entries,
        failed,
    })
}

fn parse_object_header(
    objects_data: &[u8],
    reference: &ObjectRef,
    r2010_plus: bool,
) -> Option<ObjectEntry> {
    let offset = reference.offset as usize;
    let data = objects_data.get(offset..)?;
    let mut reader = BitReader::new(data);
    let size = reader.read_ms().ok()?;
    if size == 0 {
        return None;
    }

    // body 从 MS 之后的字节开始，但位流可能停在字节中间。
    let body_start = reader.byte_pos();
    let body_bit = reader.sub();
    let mut body_bits = (size as u64) * 8;
    if r2010_plus {
        let field_start = reader.bit_pos();
        reader.read_umc().ok()?;
        body_bits += reader.bit_pos() - field_start;
    }
    let body_end = body_start.checked_add(((body_bits + 7) / 8) as usize)?;
    let body = data.get(body_start..body_end)?;
    // 尾部还有 2 字节 CRC；保守要求它也在段内。
    data.get(body_start..body_end.checked_add(2)?)?;

    let mut body_reader = BitReader::at_bit(body, body_bit as u64).ok()?;
    let type_code = if r2010_plus {
        body_reader.read_umc().ok()?;
        let code = body_reader.read_ot().ok()?;
        (code != 0).then_some(code)?
    } else {
        let code = body_reader.read_bs().ok()?;
        if code != 0 {
            code
        } else {
            // 个别记录以 R2010+ 布局混存于早期版本，用 UMC+OT 重试。
            let mut retry = BitReader::at_bit(body, body_bit as u64).ok()?;
            retry.read_umc().ok()?;
            let code = retry.read_ot().ok()?;
            (code != 0).then_some(code)?
        }
    };

    Some(ObjectEntry {
        handle: reference.handle,
        offset: reference.offset,
        type_code,
        size,
    })
}

/// 固定类型码 → 名称（与参考实现的静态表一致；<0x1F3 的高位动态类走类表）。
pub fn static_type_name(code: u16) -> Option<&'static str> {
    Some(match code {
        0x01 => "TEXT",
        0x02 => "ATTRIB",
        0x03 => "ATTDEF",
        0x04 => "BLOCK",
        0x05 => "ENDBLK",
        0x06 => "SEQEND",
        0x07 => "INSERT",
        0x08 => "MINSERT",
        0x0A => "VERTEX_2D",
        0x0B => "VERTEX_3D",
        0x0C => "VERTEX_MESH",
        0x0D => "VERTEX_PFACE",
        0x0E => "VERTEX_PFACE_FACE",
        0x0F => "POLYLINE_2D",
        0x10 => "POLYLINE_3D",
        0x11 => "ARC",
        0x12 => "CIRCLE",
        0x13 => "LINE",
        0x14 => "DIM_ORDINATE",
        0x15 => "DIM_LINEAR",
        0x16 => "DIM_ALIGNED",
        0x17 => "DIM_ANG3PT",
        0x18 => "DIM_ANG2LN",
        0x19 => "DIM_RADIUS",
        0x1A => "DIM_DIAMETER",
        0x1B => "POINT",
        0x1C => "3DFACE",
        0x1D => "POLYLINE_PFACE",
        0x1E => "POLYLINE_MESH",
        0x1F => "SOLID",
        0x20 => "TRACE",
        0x21 => "SHAPE",
        0x22 => "VIEWPORT",
        0x23 => "ELLIPSE",
        0x24 => "SPLINE",
        0x28 => "RAY",
        0x29 => "XLINE",
        0x2A => "DICTIONARY",
        0x2C => "MTEXT",
        0x2D => "LEADER",
        0x2E => "TOLERANCE",
        0x2F => "MLINE",
        0x30 => "BLOCK_CONTROL",
        0x31 => "BLOCK_HEADER",
        0x32 => "LAYER_CONTROL",
        0x33 => "LAYER",
        0x34 => "STYLE_CONTROL",
        0x35 => "STYLE",
        0x38 => "LTYPE_CONTROL",
        0x39 => "LTYPE",
        0x3C => "VIEW_CONTROL",
        0x3D => "VIEW",
        0x3E => "UCS_CONTROL",
        0x3F => "UCS",
        0x40 => "VPORT_CONTROL",
        0x41 => "VPORT",
        0x42 => "APPID_CONTROL",
        0x43 => "APPID",
        0x44 => "DIMSTYLE_CONTROL",
        0x45 => "DIMSTYLE",
        0x46 => "VX_CONTROL",
        0x47 => "VX_TABLE_RECORD",
        0x48 => "GROUP",
        0x49 => "MLINESTYLE",
        0x4D => "LWPOLYLINE",
        0x4E => "HATCH",
        0x4F => "XRECORD",
        0x50 => "PLACEHOLDER",
        0x52 => "LAYOUT",
        0x1F3 => "PROXY_OBJECT",
        _ => return None,
    })
}

/// 类型码名称：先查固定表，再查动态类表。
pub fn type_name(code: u16, classes: &[ClassInfo]) -> Option<&str> {
    if let Some(name) = static_type_name(code) {
        return Some(name);
    }
    classes
        .iter()
        .find(|entry| entry.class_number == code)
        .and_then(|entry| entry.name.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_at(handle: u64, offset: u32) -> ObjectRef {
        ObjectRef { handle, offset }
    }

    #[test]
    fn parses_r2010_umc_ot_prefix() {
        // MS size=3；body 从字节 2 开始，长度 3+1（UMC 字段）=4 字节：
        // UMC handle-stream-size=1（0x01），OT opcode=00 + RC 0x13 → 类型 19。
        let objects = [0x03, 0x00, 0x01, 0x04, 0xC0, 0x00, 0xAA, 0xBB];
        let result = scan_objects(&objects, &[ref_at(7, 0)], true).unwrap();
        assert_eq!(result.parsed(), 1);
        assert_eq!(result.entries[0].type_code, 0x13);
        assert_eq!(result.entries[0].handle, 7);
    }

    #[test]
    fn parses_legacy_bs_prefix() {
        // MS size=2；body：BS 前缀 01 + RC 0x13（类型 19），后跟 2 字节 CRC。
        let objects = [0x02, 0x00, 0x44, 0xC0, 0xAA, 0xBB];
        let result = scan_objects(&objects, &[ref_at(9, 0)], false).unwrap();
        assert_eq!(result.entries[0].type_code, 0x13);
    }

    #[test]
    fn counts_failures_without_panicking() {
        let result = scan_objects(&[0u8; 4], &[ref_at(1, 99)], true).unwrap();
        assert_eq!(result.failed, 1);
        assert!(result.entries.is_empty());
    }
}
