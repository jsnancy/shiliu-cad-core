//! LAYER 表记录解析：句柄 → 颜色（BYLAYER 继承依据）。
//!
//! R2010+ 的记录字段布局是确定的；R2004/R2007 的字段间有版本差异，用
//! 「扫描 H==记录句柄 + 颜色候选评分」消解。只取颜色，不解析图层名。

use std::collections::HashMap;
use std::io;

use crate::bitstream::{self, BitReader};
use crate::color;
use crate::objects::ObjectEntry;
use crate::version::DwgVersion;

/// 图层颜色：`index` 为 ACI，`true_color` 的低 24 位 ≤0xFF 时也是 ACI 索引形。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerColor {
    pub index: u16,
    pub true_color: Option<u32>,
    pub off: bool,
    /// 图层线型句柄（BYLAYER 实体继承用）。
    pub ltype: u64,
    /// 图层线宽枚举（DWG 的 5 位索引；29=BYLAYER，30=BYBLOCK，31=DEFAULT）。
    pub lineweight: u16,
}

impl LayerColor {
    /// 渲染取色：真彩优先；索引形按 ACI 查表；都没有则回退 `index`。
    pub fn rgb(&self) -> Option<(u8, u8, u8)> {
        if let Some(tc) = self.true_color {
            let low = tc & 0x00FF_FFFF;
            if low <= 0xFF {
                if let Some(rgb) = color::aci_rgb(low as u16) {
                    return Some(rgb);
                }
            } else {
                return Some(((low >> 16) as u8, (low >> 8) as u8, low as u8));
            }
        }
        if self.index != 0 && self.index != 256 && self.index != 257 {
            return color::aci_rgb(self.index);
        }
        None
    }
}

/// 解析对象段中的全部 LAYER 记录。
pub fn parse_layers(
    objects_data: &[u8],
    entries: &[ObjectEntry],
    version: DwgVersion,
) -> HashMap<u64, LayerColor> {
    let r2010_plus = version.container_family() == crate::ContainerFamily::R2004Plus
        && version != DwgVersion::R2004;
    let mut layers = HashMap::new();
    for entry in entries {
        if entry.type_code != 0x33 {
            continue;
        }
        if let Ok(layer) = parse_layer(objects_data, entry, version, r2010_plus) {
            layers.insert(entry.handle, layer);
        }
    }
    layers
}

fn parse_layer(
    objects_data: &[u8],
    entry: &ObjectEntry,
    version: DwgVersion,
    r2010_plus: bool,
) -> io::Result<LayerColor> {
    if r2010_plus {
        if let Ok(layer) = parse_layer_r2010(objects_data, entry, version) {
            return Ok(layer);
        }
    }
    parse_layer_scanned(objects_data, entry)
}

fn record_reader<'a>(
    objects_data: &'a [u8],
    entry: &ObjectEntry,
    r2010_plus: bool,
    after_type_code: bool,
) -> io::Result<BitReader<'a>> {
    let data = objects_data
        .get(entry.offset as usize..)
        .ok_or_else(|| bitstream::invalid("LAYER 记录偏移越界"))?;
    let mut reader = BitReader::new(data);
    let size = reader.read_ms()?;
    if size == 0 {
        return Err(bitstream::invalid("LAYER 记录长度为 0"));
    }
    let body_start = reader.byte_pos();
    let body_bit = reader.sub();
    let mut body_bits = u64::from(size) * 8;
    if r2010_plus {
        let field_start = reader.bit_pos();
        reader.read_umc()?;
        body_bits += reader.bit_pos() - field_start;
    }
    let body_end = body_start + ((body_bits + 7) / 8) as usize;
    let body = data
        .get(body_start..body_end)
        .ok_or_else(|| bitstream::invalid("LAYER 记录体越界"))?;
    let mut body_reader = BitReader::at_bit(body, u64::from(body_bit))?;
    if after_type_code {
        if r2010_plus {
            body_reader.read_umc()?;
            body_reader.read_ot()?;
        } else {
            body_reader.read_bs()?;
        }
    }
    Ok(body_reader)
}


/// 定位 R2010+ 表记录的句柄流起点（`data_end`），并按 LAYER 句柄顺序取
/// ltype：owner → reactors →（xdic_missing=0 时 xdic）→ plotstyle →
/// material → ltype。
fn layer_handle_stream(
    objects_data: &[u8],
    entry: &ObjectEntry,
    reactors: u32,
    xdic_missing: bool,
) -> io::Result<u64> {
    let data = objects_data
        .get(entry.offset as usize..)
        .ok_or_else(|| bitstream::invalid("LAYER 记录偏移越界"))?;
    let mut header = BitReader::new(data);
    let size = header.read_ms()?;
    if size == 0 {
        return Err(bitstream::invalid("LAYER 记录长度为 0"));
    }
    let body_start = header.byte_pos();
    let body_bit = u64::from(header.sub());
    let field_start = header.bit_pos();
    let hss = u64::from(header.read_umc()?);
    let field_bits = header.bit_pos() - field_start;
    let body_bits = (size as u64) * 8 + field_bits;
    let body_end = body_start + ((body_bits + 7) / 8) as usize;
    let body = data
        .get(body_start..body_end)
        .ok_or_else(|| bitstream::invalid("LAYER 记录体越界"))?;
    let data_end = body_bit + field_bits + u64::from(size) * 8 - hss;
    let mut r = BitReader::at_bit(body, data_end)?;
    // 句柄流：owner → reactors* →（xdic）→ 1 个保留/零句柄 → plotstyle
    // → material → ltype。数量随 reactors/xdic 变化，按公式精确读取最后
    // 一个句柄（避免读进 CRC 或后续数据）。
    let count = reactors as usize + if xdic_missing { 5 } else { 6 };
    let mut last = 0u64;
    for _ in 0..count {
        match r.read_h() {
            Ok(h) => last = h.value,
            Err(_) => break,
        }
    }
    Ok(last)
}
fn skip_eet(reader: &mut BitReader<'_>) -> io::Result<()> {
    for _ in 0..16 {
        let size = reader.read_bs()?;
        if size == 0 {
            return Ok(());
        }
        reader.read_h()?;
        reader.read_rcs(size as usize)?;
    }
    Err(bitstream::invalid("LAYER EED 链过长"))
}

/// R2010+：类型码后直接是记录字段。
fn parse_layer_r2010(
    objects_data: &[u8],
    entry: &ObjectEntry,
    version: DwgVersion,
) -> io::Result<LayerColor> {
    let mut reader = record_reader(objects_data, entry, true, true)?;
    let handle = reader.read_h()?;
    if handle.value != entry.handle {
        return Err(bitstream::invalid("LAYER 记录句柄不匹配"));
    }
    skip_eet(&mut reader)?;
    let reactors = reader.read_bl()?; // reactors
    let xdic_missing = reader.read_bit()? != 0;
    if matches!(version, DwgVersion::R2013 | DwgVersion::R2018) {
        reader.read_bit()?; // has_ds_data
    }
    reader.read_bs()?; // is_xref_resolved
    let flag0 = reader.read_bs()?;
    let index = reader.read_bs()?;
    let rgb = reader.read_bl()?;
    let color_byte = reader.read_rc()?;
    if color_byte & 0x01 != 0 {
        reader.read_tv()?;
    }
    if color_byte & 0x02 != 0 {
        reader.read_tv()?;
    }
    let mut layer = make_layer(index, rgb);
    layer.lineweight = (flag0 & 0x03E0) >> 5;
    // LAYER 句柄流（R2010，bitsize 起）：owner、reactors、xdic、plotstyle、
    // material、ltype；最后一项即 BYLAYER 实体的线型句柄。
    layer.ltype = layer_handle_stream(objects_data, entry, reactors, xdic_missing)
        .unwrap_or_else(|_| last_handle(objects_data, entry).unwrap_or(0));
    Ok(layer)
}

/// R2004/R2007：在记录前部扫描记录句柄，再按 TV 名称后的 CMC 变体评分。
/// 对象记录最后一个句柄（R2010+ LAYER 的句柄流以 ltype 结尾）。
fn last_handle(data: &[u8], entry: &ObjectEntry) -> Option<u64> {
    let end = (entry.offset as usize + entry.size as usize).min(data.len()) * 8;
    for trim in 0..=64u64 {
        let end = end as u64 - trim;
        for size in 1..=8u64 {
            let bits = 4 * (1 + size);
            if end < bits {
                continue;
            }
            let start = end - bits;
            let Ok(mut r) = bitstream::BitReader::at_bit(data, start) else { continue };
            let Ok(h) = r.read_h() else { continue };
            if r.bit_pos() == end && h.value != 0 && h.value < 10_000_000 {
                return Some(h.value);
            }
        }
    }
    None
}

fn parse_layer_scanned(objects_data: &[u8], entry: &ObjectEntry) -> io::Result<LayerColor> {
    let mut best: Option<(u64, LayerColor)> = None;
    for delta in 0..160u64 {
        let mut reader = record_reader(objects_data, entry, false, false)?;
        if reader.set_bit_pos(delta).is_err() {
            break;
        }
        let Ok(handle) = reader.read_h() else {
            continue;
        };
        if handle.value != entry.handle {
            continue;
        }
        if skip_eet(&mut reader).is_err() {
            continue;
        }
        if reader.read_bl().is_err() || reader.read_bit().is_err() {
            continue;
        }
        if reader.read_tv().is_err() {
            continue;
        }
        if let Some(layer) = decode_cmc_best(&mut reader) {
            let score = layer_score(&layer);
            if best.as_ref().map(|(s, _)| score < *s).unwrap_or(true) {
                best = Some((score, layer));
            }
        }
    }
    best.map(|(_, mut layer)| {
        layer.ltype = last_handle(objects_data, entry).unwrap_or(0);
        layer
    })
    .ok_or_else(|| bitstream::invalid("LAYER 记录颜色解析失败"))
}

fn decode_cmc_best(reader: &mut BitReader<'_>) -> Option<LayerColor> {
    let mark = reader.bit_pos();
    let mut best: Option<(u64, LayerColor)> = None;
    for layout in [0u8, 1, 2, 4, 3, 5, 6, 7] {
        if reader.set_bit_pos(mark).is_err() {
            break;
        }
        let Ok(layer) = decode_cmc(reader, layout) else {
            continue;
        };
        let score = layer_score(&layer);
        if best.as_ref().map(|(s, _)| score < *s).unwrap_or(true) {
            best = Some((score, layer));
        }
    }
    let _ = reader.set_bit_pos(mark);
    best.map(|(_, layer)| layer)
}

fn decode_cmc(reader: &mut BitReader<'_>, layout: u8) -> io::Result<LayerColor> {
    if layout & 0x01 != 0 {
        reader.skip_bits(2)?;
    }
    let flag = reader.read_bit()?;
    if layout & 0x02 != 0 {
        reader.skip_bits(2)?;
    }
    reader.read_bs()?; // xref
    for _ in 0..5 {
        reader.read_bit()?;
    }
    if layout & 0x04 != 0 {
        reader.skip_bits(2)?;
    }
    reader.read_bs()?; // values
    let index = reader.read_bs()?;
    let rgb = reader.read_bl()?;
    let color_byte = reader.read_rc()?;
    if color_byte & 0x01 != 0 {
        reader.read_tv()?;
    }
    if color_byte & 0x02 != 0 {
        reader.read_tv()?;
    }
    let mut layer = make_layer(index, rgb);
    layer.off = flag == 1 || index & 0x8000 != 0;
    Ok(layer)
}

fn make_layer(index: u16, raw: u32) -> LayerColor {
    let low = raw & 0x00FF_FFFF;
    // 保留完整 32 位（含 CMC 方法字节），渲染时再取低 24 位。
    let true_color = if low == 0 { None } else { Some(raw) };
    LayerColor {
        index,
        true_color,
        off: index & 0x8000 != 0,
        ltype: 0,
        lineweight: 0,
    }
}

fn layer_score(layer: &LayerColor) -> u64 {
    let mut score = 0;
    if layer.index > 0x3FF {
        score += 100;
    }
    if let Some(raw) = layer.true_color {
        let low = raw & 0x00FF_FFFF;
        let method = (raw >> 24) & 0xFF;
        if low > 0xFF && !(0xC0..=0xC3).contains(&method) {
            score += 50;
        }
    } else if layer.index == 0 {
        score += 20;
    }
    score
}
