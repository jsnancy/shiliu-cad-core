//! MULTILEADER（多重引线）文字解码。
//!
//! 参考实现把 MULTILEADER 的引线折线画成线段、把 CONTEXT_DATA 里的文字内容
//! 画成一个文本图元（宽度写 0、锚点 0、不旋转）。本阶段只接文字，引线折线与
//! 箭头属于几何展开，留待后续；因此这里只顺序解析到 `Txt.Height` 为止。
//!
//! 位流顺序（与参考实现 entities_mleader.go 一致）：公共实体头 →
//! （R2010+）class_version BS → 引线数组三层嵌套 REPEAT → CONTEXT_DATA 标量组
//! → content 联合（txt / blk 二选一）→ 文字字段。所有 FIELD_HANDLE 只占句柄流、
//! 不占数据位；R2007+ 的 T 字符串在记录尾字符串区。

use std::io;

use crate::bitstream::{invalid, BitReader};
use crate::objects::ObjectEntry;
use crate::DwgVersion;

use super::text::{decode_codepage_text, read_legacy_tv, read_string_area, strip_mtext_format};
use super::{layouts_for, parse_head, parse_record, read_common_handles, EntityColor};

/// 引线数组上限（防垃圾位流；参考实现同样限制 5000）。
const MAX_ITEMS: u32 = 5000;

/// R2007+ 的记录尾带字符串区（T 字符串不占数据位）。
const fn has_string_area(version: DwgVersion) -> bool {
    matches!(
        version,
        DwgVersion::R2007 | DwgVersion::R2010 | DwgVersion::R2013 | DwgVersion::R2018
    )
}

/// MULTILEADER 的文字内容（展开成文本图元所需的最少信息）。
#[derive(Debug, Clone)]
pub struct MLeaderText {
    /// 文字插入点（世界坐标，未变换）。
    pub position: [f64; 2],
    /// 字高：`Txt.Height` → `Ctx.TextHeight` → `ScaleFactor*2.5`。
    pub height: f64,
    /// 去掉 MTEXT 格式码后的文本。
    pub text: String,
    /// 实体空间（entmode；2=模型空间）。
    pub space: u8,
    /// 所有者句柄（块内实体的块头）。
    pub owner: u64,
    /// 图层句柄。
    pub layer: u64,
    /// 实体颜色。
    pub color: EntityColor,
}

fn read_3bd(reader: &mut BitReader) -> io::Result<[f64; 3]> {
    reader.read_3bd()
}

/// 颜色字段（CMC）：R2004+ 为 BS index + BL rgb + RC flag；更早版本只有 BS。
fn skip_cmc(reader: &mut BitReader, version: DwgVersion) -> io::Result<()> {
    reader.read_bs()?;
    if version.is_r2010_plus()
        || matches!(version, DwgVersion::R2004 | DwgVersion::R2007)
    {
        reader.read_bl()?;
        reader.read_rc()?;
    }
    Ok(())
}

/// 引线数组：leaders → lines → points/breaks 三层嵌套 REPEAT。
fn skip_leaders(reader: &mut BitReader, version: DwgVersion, r2010: bool) -> io::Result<()> {
    let count = reader.read_bl()?;
    if count > MAX_ITEMS {
        return Err(invalid("MULTILEADER 引线数异常"));
    }
    for _ in 0..count {
        let has_last = reader.read_bit()? == 1;
        let has_dogleg = reader.read_bit()? == 1;
        if has_last {
            read_3bd(reader)?;
        }
        if has_dogleg {
            read_3bd(reader)?;
        }
        let breaks = reader.read_bl()?;
        if breaks > MAX_ITEMS {
            return Err(invalid("MULTILEADER 断点数异常"));
        }
        for _ in 0..breaks {
            read_3bd(reader)?;
            read_3bd(reader)?;
        }
        reader.read_bl()?; // branch index
        reader.read_bd()?; // dogleg length
        let lines = reader.read_bl()?;
        if lines > MAX_ITEMS {
            return Err(invalid("MULTILEADER 折线数异常"));
        }
        for _ in 0..lines {
            let points = reader.read_bl()?;
            if points > MAX_ITEMS {
                return Err(invalid("MULTILEADER 折点数异常"));
            }
            for _ in 0..points {
                read_3bd(reader)?;
            }
            let line_breaks = reader.read_bl()?;
            if line_breaks > MAX_ITEMS {
                return Err(invalid("MULTILEADER 折线断点异常"));
            }
            for _ in 0..line_breaks {
                read_3bd(reader)?;
                read_3bd(reader)?;
            }
            reader.read_bl()?; // line index
            if r2010 {
                reader.read_bs()?; // mleader type
                skip_cmc(reader, version)?;
                reader.read_bl()?; // line weight
                reader.read_bd()?; // arrow size
                reader.read_bl()?; // flags
            }
        }
        if r2010 {
            reader.read_bs()?; // attach direction
        }
    }
    Ok(())
}

/// CONTEXT_DATA：读到 txt 内容的高度即返回（后续 base 三点等内容与文字无关）。
fn decode_context(
    reader: &mut BitReader,
    version: DwgVersion,
    strings: &[String],
    codepage: u16,
) -> io::Result<Option<(String, [f64; 3], f64)>> {
    let scale_factor = reader.read_bd()?;
    read_3bd(reader)?; // content base
    let text_height = reader.read_bd()?;
    reader.read_bd()?; // arrow size
    reader.read_bd()?; // landing gap
    reader.read_bs()?; // text left
    reader.read_bs()?; // text right
    reader.read_bs()?; // text angle type
    reader.read_bs()?; // text alignment
    let has_txt = reader.read_bit()? == 1;
    if !has_txt {
        return Ok(None);
    }
    let default_text = if has_string_area(version) {
        strings.first().cloned().unwrap_or_default()
    } else {
        decode_codepage_text(&read_legacy_tv(reader)?, codepage)
    };
    read_3bd(reader)?; // normal
    let location = read_3bd(reader)?;
    read_3bd(reader)?; // direction
    reader.read_bd()?; // rotation
    reader.read_bd()?; // width
    let height = reader.read_bd()?;
    let effective = if height > 0.0 {
        height
    } else if text_height > 0.0 {
        text_height
    } else {
        scale_factor * 2.5
    };
    Ok(Some((default_text, location, effective)))
}

/// 解码一条 MULTILEADER：返回文字内容；没有文字内容时返回 `None`。
pub fn decode_text_entry(
    objects_data: &[u8],
    entry: &ObjectEntry,
    r2010_plus: bool,
    version: DwgVersion,
    codepage: u16,
) -> io::Result<Option<MLeaderText>> {
    let record = parse_record(objects_data, entry, r2010_plus)
        .ok_or_else(|| invalid(format!("MULTILEADER 记录越界（handle {}）", entry.handle)))?;
    let mut last_error = invalid(format!("没有匹配的 MULTILEADER 头布局（handle {}）", entry.handle));
    for layout in layouts_for(version) {
        let mut reader = BitReader::at_bit(record.body, record.data_start)?;
        let mut head = match parse_head(&mut reader, record.data_start, record.data_end, layout) {
            Ok(head) => head,
            Err(error) => {
                last_error = error;
                continue;
            }
        };
        if head.handle == 0 {
            head.handle = entry.handle;
        }
        if head.handle != entry.handle {
            last_error = invalid("MULTILEADER 句柄不匹配");
            continue;
        }
        let r2010 = version.is_r2010_plus();
        if r2010 {
            let class_version = reader.read_bs()?;
            if class_version > 10 {
                last_error = invalid("MULTILEADER class_version 越界");
                continue;
            }
        }
        let strings = if has_string_area(version) {
            read_string_area(&record, 4).unwrap_or_default()
        } else {
            Vec::new()
        };
        if let Err(error) = skip_leaders(&mut reader, version, r2010) {
            last_error = error;
            continue;
        }
        let context = match decode_context(&mut reader, version, &strings, codepage) {
            Ok(value) => value,
            Err(error) => {
                last_error = error;
                continue;
            }
        };
        // 文字字段之后不再需要数据位；句柄流单独回溯取归属/图层。
        let (owner, layer, _ltype) = read_common_handles(&mut reader, &head, head.handle)
            .unwrap_or((0, 0, 0));
        return Ok(context.map(|(default_text, location, height)| MLeaderText {
            position: [location[0], location[1]],
            height,
            text: strip_mtext_format(&default_text),
            space: head.entity_mode.min(255) as u8,
            owner,
            layer,
            color: head.color,
        }));
    }
    Err(last_error)
}
