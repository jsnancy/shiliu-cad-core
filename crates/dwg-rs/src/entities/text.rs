//! TEXT / MTEXT 解码与文本展开（阶段七第 1 步）。
//!
//! 位流顺序与参考实现一致：先按版本候选布局解析公共实体头，再读文本几何，
//! 文本字符串位于对象数据区末尾的字符串区（has_strings 标志 + 位长回读），
//! 与实体主位流互不覆盖。显示层口径（每行去 MText 控制码、`%%` 转义、
//! 宽度估计、锚点/旋转/宽高的变换）也按参考实现复刻，见 [`expand_texts`]。
//!
//! 本模块是 `entities` 的子模块，直接复用父模块的对象记录解析与头布局候选。

use std::collections::{HashMap, HashSet};
use std::io;

use crate::bitstream::{invalid, BitReader};
use crate::objects::ObjectEntry;
use crate::scene::{ExpandOptions, Scene, Xform};
use crate::DwgVersion;

use super::{layouts_for, parse_head, parse_record, EntityColor, HeadLayout, ObjectRecord};

/// TEXT 对象类型码。
pub const TEXT_TYPE: u16 = 0x01;
/// MTEXT 对象类型码。
pub const MTEXT_TYPE: u16 = 0x2C;
/// ATTRIB 对象类型码（字段布局与 TEXT 同构，后接标签串）。
pub const ATTRIB_TYPE: u16 = 0x02;

/// 文本图元种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Text,
    MText,
}

impl TextKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "TEXT",
            Self::MText => "MTEXT",
        }
    }
}

/// 一条文本图元（解码结果，未展开）。
#[derive(Debug, Clone)]
pub struct TextGeom {
    pub handle: u64,
    /// 所有者句柄：块内文本为 BLOCK_HEADER 句柄，模型空间文本为模型空间块头。
    pub owner: u64,
    /// 文本空间：0=块内，2=模型空间（entmode）。
    pub space: u8,
    pub layer: u64,
    pub color: EntityColor,
    pub kind: TextKind,
    /// 插入点（模型空间/块定义坐标系）。
    pub position: [f64; 2],
    /// 字高。
    pub height: f64,
    /// 旋转角（弧度）；MTEXT 取 x 轴方向角。
    pub rotation: f64,
    /// MTEXT 的矩形宽度（原始值，0 表示未设置）。
    pub rect_width: f64,
    /// 对齐点（TEXT 的 align point，已按 flags 读取）。
    pub align_point: Option<[f64; 2]>,
    /// TEXT 的水平/垂直对齐码（0 = 默认）。
    pub h_align: u16,
    pub v_align: u16,
    /// MTEXT 的附着点（1..9）。
    pub attachment: u16,
    /// TEXT 的宽度因子（已限制在 (0, 10]）。
    pub width_factor: f64,
    /// 去掉控制码并展开 `%%` 转义后的文本（MTEXT 多行用 `\n` 连接）。
    pub text: String,
    /// 原始文本（未清洗，便于对比参考实现）。
    pub raw_text: String,
    /// ATTRIB（INSERT 属性）标记：属性文本既作为模型空间直属文本发射一次，
    /// 又在 INSERT 展开时按插入变换重发一次（与参考实现一致）。
    pub attrib: bool,
}

/// 解码统计中的文本部分。
#[derive(Debug, Clone, Default)]
pub struct TextStats {
    /// 模型空间文本数。
    pub model_texts: usize,
    /// 块定义内文本数。
    pub block_texts: usize,
    /// 展开后写出的文本数。
    pub expanded_texts: usize,
    /// 展开时找不到块定义的 INSERT 数。
    pub missing_blocks: usize,
    /// 展开遇到的最大深度。
    pub max_depth: usize,
    /// 因块引用成环而短路的分支数。
    pub cycles: usize,
    /// 预算/深度截断的文本数。
    pub truncated: usize,
    /// DIMENSION 匿名块展开个数。
    pub dimension_blocks: usize,
    /// DIMENSION 匿名块内发射的文本数。
    pub dimension_texts: usize,
    /// 因空字符串而未写出的文本数（参考实现同样跳过）。
    pub empty_texts: usize,
}

/// 展开后的文本记录（可直接写入 .cads）。
#[derive(Debug, Clone, Default)]
pub struct ExpandedTexts {
    pub records: Vec<cads::TextRecord>,
    pub stats: TextStats,
}

/// 按对象记录头解码一个 TEXT / MTEXT。
pub fn decode_text_entry(
    objects_data: &[u8],
    entry: &ObjectEntry,
    r2010_plus: bool,
    version: DwgVersion,
    kind: TextKind,
    codepage: u16,
) -> io::Result<TextGeom> {
    let record = parse_record(objects_data, entry, r2010_plus)
        .ok_or_else(|| invalid(format!("对象记录越界（handle {}）", entry.handle)))?;
    let mut last_error = invalid(format!(
        "没有匹配的 {} 头布局（handle {}）",
        kind.as_str(),
        entry.handle
    ));
    for layout in layouts_for(version) {
        match try_text_layout(&record, entry, version, layout, kind, codepage) {
            Ok(text) => return Ok(text),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn try_text_layout(
    record: &ObjectRecord,
    entry: &ObjectEntry,
    version: DwgVersion,
    layout: HeadLayout,
    kind: TextKind,
    codepage: u16,
) -> io::Result<TextGeom> {
    let mut reader = BitReader::at_bit(record.body, record.data_start)?;
    let mut head = parse_head(&mut reader, record.data_start, record.data_end, layout)?;
    if head.handle == 0 {
        head.handle = entry.handle;
    }
    if head.handle != entry.handle {
        return Err(invalid(format!(
            "{} 布局 {} 句柄 {} != 记录句柄 {}",
            layout.tag,
            kind.as_str(),
            head.handle,
            entry.handle
        )));
    }
    // R2007+ 文本在字符串区（TU）；R2004 及更早的内联在实体位流里。
    let r2007_plus = matches!(
        version,
        DwgVersion::R2007 | DwgVersion::R2010 | DwgVersion::R2013 | DwgVersion::R2018
    );
    let raw_text = if r2007_plus {
        read_string_area(record, 1)
            .and_then(|strings| strings.into_iter().next())
            .ok_or_else(|| {
                invalid(format!(
                    "{} 字符串区缺失（handle {}）",
                    kind.as_str(),
                    entry.handle
                ))
            })?
    } else {
        String::new()
    };
    let common = TextCommon {
        head: &head,
        raw_text,
        version,
        kind,
        codepage,
    };
    let mut geom = match kind {
        TextKind::Text => decode_text_fields(&mut reader, &common, r2007_plus)?,
        TextKind::MText => decode_mtext_fields(&mut reader, &common, r2007_plus)?,
    };
    // 块内文本要按 owner 分组，必须从 handle 流取所有者/图层句柄。
    let (owner, layer, _ltype) = super::read_common_handles(&mut reader, &head, head.handle)?;
    geom.owner = owner;
    geom.layer = layer;
    geom.attrib = entry.type_code == ATTRIB_TYPE;
    Ok(geom)
}

/// 读 TV 原始字节（BS 长度 + 字节流，过滤内嵌 NUL 留给调用方）。
pub(super) fn read_legacy_tv(reader: &mut BitReader) -> io::Result<Vec<u8>> {
    let length = reader.read_bs()? as usize;
    if length > 0x8000 {
        return Err(invalid(format!("TV 文本长度异常 {length}")));
    }
    let mut out = Vec::with_capacity(length);
    for _ in 0..length {
        out.push(reader.read_rc()?);
    }
    Ok(out)
}

/// R2000/R2004 文本的启发式解码（无码页上下文时的兜底）：合法 UTF-8
/// 直接用，否则尝试 GBK。注意 GBK 字节串可能恰好是合法 UTF-8，带码页的
/// 路径应使用 [`decode_codepage_text`]。
pub(super) fn decode_legacy_text(bytes: &[u8]) -> String {
    let filtered: Vec<u8> = bytes.iter().copied().filter(|b| *b != 0).collect();
    if let Ok(text) = std::str::from_utf8(&filtered) {
        return text.to_string();
    }
    gbk_to_utf8(&filtered).unwrap_or_else(|| String::from_utf8_lossy(&filtered).into_owned())
}

/// R2000/R2004 内联 TV 按图纸码页解码（参考实现口径：码页 31/39 → GBK，
/// 30/2/11/12 → ISO-8859-1，0/1 → 原样字节）。**不能先试 UTF-8**：GBK 字节串
/// 有可能恰好是合法 UTF-8（如「泰山路站」= CC A9 C9 BD … 会被解成
/// `̩ɽ·վ`）。R2007+ 字符串区是 TU，不走这里。
pub fn decode_codepage_text(bytes: &[u8], codepage: u16) -> String {
    let filtered: Vec<u8> = bytes.iter().copied().filter(|b| *b != 0).collect();
    match codepage {
        // 0/1：码页未知，按原样字节（UTF-8 容错），再退 GBK 猜测。
        0 | 1 => std::str::from_utf8(&filtered)
            .map(|text| text.to_string())
            .unwrap_or_else(|_| {
                gbk_to_utf8(&filtered).unwrap_or_else(|| String::from_utf8_lossy(&filtered).into_owned())
            }),
        2 | 11 | 12 | 30 => filtered.iter().map(|&b| b as char).collect(),
        31 | 39 => gbk_to_utf8(&filtered)
            .unwrap_or_else(|| String::from_utf8_lossy(&filtered).into_owned()),
        _ => std::str::from_utf8(&filtered)
            .map(|text| text.to_string())
            .unwrap_or_else(|_| {
                gbk_to_utf8(&filtered).unwrap_or_else(|| String::from_utf8_lossy(&filtered).into_owned())
            }),
    }
}

// 系统 iconv：GBK → UTF-8（macOS 需链接 libiconv；Linux glibc 自带）。
#[cfg(target_os = "macos")]
#[link(name = "iconv")]
extern "C" {
    fn iconv_open(tocode: *const std::os::raw::c_char, fromcode: *const std::os::raw::c_char) -> *mut std::os::raw::c_void;
    fn iconv(
        cd: *mut std::os::raw::c_void,
        inbuf: *mut *mut std::os::raw::c_char,
        inbytesleft: *mut usize,
        outbuf: *mut *mut std::os::raw::c_char,
        outbytesleft: *mut usize,
    ) -> usize;
    fn iconv_close(cd: *mut std::os::raw::c_void) -> std::os::raw::c_int;
}

#[cfg(not(target_os = "macos"))]
extern "C" {
    fn iconv_open(tocode: *const std::os::raw::c_char, fromcode: *const std::os::raw::c_char) -> *mut std::os::raw::c_void;
    fn iconv(
        cd: *mut std::os::raw::c_void,
        inbuf: *mut *mut std::os::raw::c_char,
        inbytesleft: *mut usize,
        outbuf: *mut *mut std::os::raw::c_char,
        outbytesleft: *mut usize,
    ) -> usize;
    fn iconv_close(cd: *mut std::os::raw::c_void) -> std::os::raw::c_int;
}

fn gbk_to_utf8(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    use std::os::raw::c_char;
    unsafe {
        let cd = iconv_open(
            b"UTF-8\0".as_ptr() as *const c_char,
            b"GBK\0".as_ptr() as *const c_char,
        );
        if cd as isize == -1 {
            return None;
        }
        let mut input = bytes.to_vec();
        let mut in_ptr = input.as_mut_ptr() as *mut c_char;
        let mut in_left = input.len();
        let mut out = vec![0u8; input.len() * 4 + 16];
        let mut out_ptr = out.as_mut_ptr() as *mut c_char;
        let mut out_left = out.len();
        let _ = iconv(cd, &mut in_ptr, &mut in_left, &mut out_ptr, &mut out_left);
        iconv_close(cd);
        let produced = out.len() - out_left;
        Some(String::from_utf8_lossy(&out[..produced]).into_owned())
    }
}

struct TextCommon<'a> {
    head: &'a super::Head,
    raw_text: String,
    version: DwgVersion,
    kind: TextKind,
    /// 图纸码页编号（文件头 0x13）：R2000/R2004 的内联 TV 按它解码。
    codepage: u16,
}

fn base_geom(common: &TextCommon<'_>, position: [f64; 2], height: f64, rotation: f64) -> TextGeom {
    let head = common.head;
    TextGeom {
        handle: head.handle,
        owner: 0,
        space: (head.entity_mode.min(255)) as u8,
        layer: 0,
        color: head.color,
        kind: common.kind,
        position,
        height,
        rotation,
        rect_width: 0.0,
        align_point: None,
        h_align: 0,
        v_align: 0,
        attachment: 0,
        width_factor: 1.0,
        text: String::new(),
        raw_text: common.raw_text.clone(),
        attrib: false,
    }
}

/// TEXT 标量段（R2004+）：dataFlags 及按位跳读的字段，读到宽度因子为止。
struct TextScalars {
    flags: u8,
    position: [f64; 2],
    align_point: Option<[f64; 2]>,
    height: f64,
    rotation: f64,
    width_factor: f64,
    elevation: f64,
}

fn read_text_scalars(reader: &mut BitReader) -> io::Result<TextScalars> {
    let flags = reader.read_rc()?;
    let elevation = if flags & 0x01 == 0 {
        reader.read_rd()?
    } else {
        0.0
    };
    let ix = reader.read_rd()?;
    let iy = reader.read_rd()?;
    let mut align_point = None;
    if flags & 0x02 == 0 {
        let ax = reader.read_dd(ix)?;
        let ay = reader.read_dd(iy)?;
        align_point = Some([ax, ay]);
    }
    let _extrusion = reader.read_be(false)?;
    let _thickness = reader.read_bt(false)?;
    if flags & 0x04 == 0 {
        reader.read_rd()?; // oblique angle
    }
    let rotation = if flags & 0x08 == 0 {
        reader.read_rd()?
    } else {
        0.0
    };
    let height = reader.read_rd()?;
    let width_factor = if flags & 0x10 == 0 {
        reader.read_rd()?
    } else {
        1.0
    };
    Ok(TextScalars {
        flags,
        position: [ix, iy],
        align_point,
        height,
        rotation,
        width_factor,
        elevation,
    })
}

/// TEXT 尾：gen/hAlign/vAlign 三个 BS（按 dataFlags 缺省位跳过）。
fn read_text_tail(reader: &mut BitReader, flags: u8) -> io::Result<(u16, u16, u16)> {
    let mut gen = 0;
    if flags & 0x20 == 0 {
        gen = reader.read_bs()?;
    }
    let mut h_align = 0;
    if flags & 0x40 == 0 {
        h_align = reader.read_bs()?;
    }
    let mut v_align = 0;
    if flags & 0x80 == 0 {
        v_align = reader.read_bs()?;
    }
    Ok((gen, h_align, v_align))
}

fn text_position(scalars: &TextScalars, h_align: u16, v_align: u16) -> [f64; 2] {
    if (h_align != 0 || v_align != 0) && scalars.align_point.is_some() {
        scalars.align_point.expect("已判空")
    } else {
        scalars.position
    }
}

/// 解码 TEXT：R2007+ 用字符串区 TU；R2000/R2004 用主位流内联 TV。
fn decode_text_fields(
    reader: &mut BitReader,
    common: &TextCommon<'_>,
    unicode_text: bool,
) -> io::Result<TextGeom> {
    if !matches!(
        common.version,
        DwgVersion::R2000
            | DwgVersion::R2004
            | DwgVersion::R2007
            | DwgVersion::R2010
            | DwgVersion::R2013
            | DwgVersion::R2018
    ) {
        return Err(invalid("TEXT 仅支持 R2000+ 位流"));
    }
    let scalars = read_text_scalars(reader)?;
    let raw_text = if unicode_text {
        common.raw_text.clone()
    } else {
        decode_codepage_text(&read_legacy_tv(reader)?, common.codepage)
    };
    let (_gen, h_align, v_align) = read_text_tail(reader, scalars.flags)?;
    let position = text_position(&scalars, h_align, v_align);
    let mut geom = base_geom(common, position, scalars.height, scalars.rotation);
    geom.align_point = scalars.align_point;
    geom.h_align = h_align;
    geom.v_align = v_align;
    geom.width_factor = text_width_factor(scalars.width_factor);
    geom.text = expand_percent_codes(&raw_text);
    geom.raw_text = raw_text;
    let _ = scalars.elevation;
    Ok(geom)
}

/// 解码 MTEXT：R2007+ 有 RectHeight 且文本来自字符串区；R2004 无 RectHeight、
/// 文本内联 TV。
fn decode_mtext_fields(
    reader: &mut BitReader,
    common: &TextCommon<'_>,
    r2007_plus: bool,
) -> io::Result<TextGeom> {
    if !matches!(
        common.version,
        DwgVersion::R2004
            | DwgVersion::R2007
            | DwgVersion::R2010
            | DwgVersion::R2013
            | DwgVersion::R2018
    ) {
        return Err(invalid("MTEXT 仅支持 R2004+ 位流"));
    }
    let insertion = reader.read_3bd()?;
    let _extrusion = reader.read_3bd()?;
    let x_axis = reader.read_3bd()?;
    let rect_width = reader.read_bd()?;
    if r2007_plus {
        let _rect_height = reader.read_bd()?;
    }
    let text_height = reader.read_bd()?;
    let attachment = reader.read_bs()?;
    let _flow_dir = reader.read_bs()?;
    let _extents_height = reader.read_bd()?;
    let _extents_width = reader.read_bd()?;
    let raw_text = if r2007_plus {
        common.raw_text.clone()
    } else {
        decode_codepage_text(&read_legacy_tv(reader)?, common.codepage)
    };
    let rotation = x_axis[1].atan2(x_axis[0]);
    let mut geom = base_geom(common, [insertion[0], insertion[1]], text_height, rotation);
    geom.rect_width = rect_width;
    geom.attachment = attachment;
    let lines: Vec<String> = strip_mtext_format(&raw_text)
        .split('\n')
        .map(expand_percent_codes)
        .collect();
    geom.text = lines.join("\n");
    geom.raw_text = raw_text;
    Ok(geom)
}

/// 读对象末尾字符串区：`has_strings` 位 + 位长回读，返回最多 `max` 个 TU 字符串。
pub(crate) fn read_string_area(record: &ObjectRecord, max: usize) -> Option<Vec<String>> {
    let data_end = record.data_end;
    if data_end < 34 {
        return None;
    }
    let mut probe = BitReader::at_bit(record.body, data_end - 1).ok()?;
    if probe.read_bit().ok()? != 1 {
        return None;
    }
    let mut probe = BitReader::at_bit(record.body, data_end - 17).ok()?;
    let mut size = probe.read_rs().ok()? as u32;
    if size & 0x8000 != 0 {
        let mut hi = BitReader::at_bit(record.body, data_end - 33).ok()?;
        let high = hi.read_rs().ok()? as u32;
        size = (size & 0x7FFF) | (high << 15);
    }
    let start = data_end.checked_sub(17)?.checked_sub(size as u64)?;
    let mut reader = BitReader::at_bit(record.body, start).ok()?;
    let mut out = Vec::with_capacity(max);
    for _ in 0..max {
        match reader.read_tu() {
            Ok(value) => out.push(value),
            Err(_) => break,
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// TEXT 宽度因子：非正取 1，超过 10 截到 10（参考实现口径）。
pub fn text_width_factor(value: f64) -> f64 {
    if value <= 0.0 {
        1.0
    } else if value > 10.0 {
        10.0
    } else {
        value
    }
}

/// TEXT 水平对齐码 → 文本锚点（0 左 / 1 中 / 2 右）。
pub fn text_anchor_h_align(h_align: u16) -> u8 {
    match h_align {
        1 | 4 => 1,
        2 => 2,
        _ => 0,
    }
}

/// MTEXT 附着点（1..9）→ 文本锚点（0 左 / 1 中 / 2 右）。
pub fn text_anchor_attachment(attachment: u16) -> u8 {
    if attachment == 0 {
        return 0;
    }
    match (attachment - 1) % 3 {
        1 => 1,
        2 => 2,
        _ => 0,
    }
}

/// 展开 `%%` 转义：`%%c/%%d/%%p/%%%%`、`%%u/%%o` 下划线开关。
pub fn expand_percent_codes(input: &str) -> String {
    if !input.contains("%%") {
        return input.to_string();
    }
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() && chars[i + 1] == '%' {
            if i + 2 >= chars.len() {
                out.push('%');
                break;
            }
            let code = chars[i + 2];
            match code {
                'c' | 'C' => {
                    out.push('φ');
                    i += 3;
                    continue;
                }
                'd' | 'D' => {
                    out.push('°');
                    i += 3;
                    continue;
                }
                'p' | 'P' => {
                    out.push('±');
                    i += 3;
                    continue;
                }
                '%' => {
                    out.push('%');
                    i += 3;
                    continue;
                }
                'u' | 'U' | 'o' | 'O' => {
                    i += 3;
                    continue;
                }
                _ => {
                    // 未知控制码：保留双百分号，本码字符后续按普通文本输出。
                    out.push('%');
                    out.push('%');
                    i += 2;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// 去掉 MTEXT 控制码：`\P`→换行、`\~`/`\X`→空格、带参数码跳到 `;`、`{}` 丢弃。
pub fn strip_mtext_format(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let parameter_codes = ['A', 'C', 'c', 'F', 'f', 'H', 'L', 'l', 'O', 'o', 'Q', 'S', 'T', 'W'];
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '{' | '}' => {
                i += 1;
            }
            '\\' => {
                if i + 1 >= chars.len() {
                    break;
                }
                let next = chars[i + 1];
                match next {
                    'P' => {
                        out.push('\n');
                        i += 2;
                    }
                    '~' | 'X' => {
                        out.push(' ');
                        i += 2;
                    }
                    '\\' => {
                        out.push('\\');
                        i += 2;
                    }
                    other if parameter_codes.contains(&other) => {
                        i += 2;
                        while i < chars.len() {
                            let ch = chars[i];
                            i += 1;
                            if ch == ';' {
                                break;
                            }
                        }
                    }
                    _ => {
                        // 未知控制码：反斜杠与字符一起丢弃（参考实现口径）。
                        i += 2;
                    }
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// 字符串的字符数（按 Unicode 标量计，参考实现用 Go rune）。
fn char_count(text: &str) -> usize {
    text.chars().count()
}

/// 展开后的文本：记录 + 统计。
pub fn expand_texts(scene: &Scene, options: ExpandOptions) -> ExpandedTexts {
    let mut out = ExpandedTexts::default();
    out.stats.model_texts = scene
        .data
        .texts
        .iter()
        .filter(|t| is_model_root(t.space, t.owner))
        .count();
    out.stats.block_texts = scene.data.texts.len() - out.stats.model_texts;
    let mut by_owner: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut by_handle: HashMap<u64, usize> = HashMap::new();
    for (index, text) in scene.data.texts.iter().enumerate() {
        by_handle.insert(text.handle, index);
        if text.space == 0 && text.owner != 0 {
            by_owner.entry(text.owner).or_default().push(index);
        }
    }
    // 块内维度（owner=块头）：随所属块的 INSERT 变换展开各自的匿名块。
    let mut dims_by_owner: HashMap<u64, Vec<usize>> = HashMap::new();
    for (index, dimension) in scene.data.dimensions.iter().enumerate() {
        if dimension.space == 0 && dimension.owner != 0 {
            dims_by_owner.entry(dimension.owner).or_default().push(index);
        }
    }
    // 去重集合：被 INSERT 引用过的块。DIMENSION 匿名块若已随 INSERT 展开，
    // 不再按标注展开一遍。
    let insert_blocks: HashSet<u64> = scene
        .data
        .inserts
        .iter()
        .map(|insert| insert.block_header)
        .filter(|handle| *handle != 0)
        .collect();
    let max_depth = options.max_depth;
    let mut state = ExpandState {
        out: &mut out,
        scene,
        by_owner: &by_owner,
        by_handle: &by_handle,
        dims_by_owner: &dims_by_owner,
        insert_blocks: &insert_blocks,
        max_depth,
        budget: options.budget,
        path: Vec::new(),
    };
    let identity = Xform::identity();
    for text in scene.data.texts.iter() {
        // ATTRIB 在参考实现里归属模型空间（owner=0），既作为直属文本发射一次，
        // 又在所属 INSERT 展开时按插入变换重发；块定义内的 TEXT 只随块展开。
        if text.attrib || is_model_root(text.space, text.owner) {
            state.emit(text, &identity, 0);
        }
    }
    for insert in scene.data.inserts.iter() {
        if is_model_root(insert.space, insert.owner) {
            state.insert(insert, &identity, 0);
        }
    }
    // DIMENSION 匿名块（*D*）：模型空间维度按恒等变换展开（块内几何已是
    // 世界坐标），块内维度在 block 展开时随 INSERT 变换处理。只取文字。
    for (index, dimension) in scene.data.dimensions.iter().enumerate() {
        if !is_model_root(dimension.space, dimension.owner) {
            continue;
        }
        state.dimension_block(index, &identity, None, 0);
    }
    out
}

/// 模型空间根判定（与参考 Classify 一致）：mode 2/3 直接属于模型空间；
/// mode 0 且 owner==0 的内容也并入模型空间（参考实现的最大块启发式）。
fn is_model_root(space: u8, owner: u64) -> bool {
    space == 2 || space == 3 || (space == 0 && owner == 0)
}

struct ExpandState<'a> {
    out: &'a mut ExpandedTexts,
    scene: &'a Scene,
    by_owner: &'a HashMap<u64, Vec<usize>>,
    by_handle: &'a HashMap<u64, usize>,
    dims_by_owner: &'a HashMap<u64, Vec<usize>>,
    insert_blocks: &'a HashSet<u64>,
    max_depth: usize,
    budget: usize,
    path: Vec<u64>,
}

impl<'a> ExpandState<'a> {
    fn insert(&mut self, insert: &crate::entities::InsertGeom, parent: &Xform, depth: usize) {
        if depth >= self.max_depth || self.budget == 0 {
            return;
        }
        let block = insert.block_header;
        if self.path.contains(&block) {
            self.out.stats.cycles += 1;
            return;
        }
        let child = parent.compose(&Xform::insert(insert));
        self.out.stats.max_depth = self.out.stats.max_depth.max(depth + 1);
        for &attrib in &insert.attribs {
            if let Some(&index) = self.by_handle.get(&attrib) {
                let text = &self.scene.data.texts[index];
                self.emit(text, &child, depth + 1);
            }
        }
        let has_any = self.by_owner.contains_key(&block)
            || self.scene.blocks.entities.contains_key(&block)
            || self.scene.blocks.inserts.contains_key(&block);
        if !has_any {
            self.out.stats.missing_blocks += 1;
            return;
        }
        self.expand_block(block, &child, Some(parent), depth + 1);
    }

    /// 展开一个块定义（不含 INSERT 变换本身的属性）。
    fn expand_block(
        &mut self,
        block: u64,
        xform: &Xform,
        parent: Option<&Xform>,
        depth: usize,
    ) {
        if self.path.contains(&block) {
            self.out.stats.cycles += 1;
            return;
        }
        self.path.push(block);
        if let Some(indices) = self.by_owner.get(&block) {
            for &index in indices {
                let text = &self.scene.data.texts[index];
                self.emit(text, xform, depth);
            }
        }
        if let Some(indices) = self.scene.blocks.inserts.get(&block) {
            for &index in indices {
                let nested = &self.scene.data.inserts[index];
                self.insert(nested, xform, depth);
            }
        }
        // 块内维度：用该块当前的复合变换展开匿名块。
        if let Some(indices) = self.dims_by_owner.get(&block) {
            let indices = indices.clone();
            for index in indices {
                self.dimension_block(index, xform, parent, depth + 1);
            }
        }
        self.path.pop();
    }

    /// 展开一条 DIMENSION 引用的匿名块（只发射文字）。
    ///
    /// 模型空间维度传恒等变换；块内维度由 [`Self::expand_block`] 传所属块的
    /// 复合变换。匿名块若已由 INSERT 展开过则跳过，避免文字画两遍。
    fn dimension_block(
        &mut self,
        index: usize,
        xform: &Xform,
        parent: Option<&Xform>,
        depth: usize,
    ) {
        if depth >= self.max_depth || self.budget == 0 {
            return;
        }
        let dimension = &self.scene.data.dimensions[index];
        let block = dimension.block_header;
        if block == 0 || self.insert_blocks.contains(&block) {
            return;
        }
        // 匿名块几何已是父空间坐标时用父变换，见 `DimensionGeom::parent_space`。
        let frame = match (dimension.parent_space, parent) {
            (true, Some(parent)) => parent,
            _ => xform,
        };
        let before = self.out.stats.expanded_texts;
        self.expand_block(block, frame, None, depth);
        let gained = self.out.stats.expanded_texts - before;
        if gained > 0 {
            self.out.stats.dimension_blocks += 1;
            self.out.stats.dimension_texts += gained;
        }
    }

    fn emit(&mut self, text: &TextGeom, xform: &Xform, depth: usize) {
        // 参考实现导出端跳过空字符串文本（D 图 11 条空 ATTRIB）。
        if text.text.is_empty() {
            self.out.stats.empty_texts += 1;
            return;
        }
        if self.budget == 0 {
            self.out.stats.truncated += 1;
            return;
        }
        let (x, y) = xform.apply(text.position[0], text.position[1]);
        let (w_local, h_local, _) = text_extent(text);
        let (px, py) = (
            text.position[0] + w_local * text.rotation.cos(),
            text.position[1] + w_local * text.rotation.sin(),
        );
        let (tx, ty) = xform.apply(px, py);
        let mut width = (tx - x) as f32;
        let height = (h_local * xform.length_scale()) as f32;
        let rotation = (ty - y).atan2(tx - x) as f32;
        if text.kind == TextKind::Text {
            width *= text.width_factor as f32;
        } else if text.rect_width > 0.0 {
            // 参考实现：MTEXT 的矩形宽度是原始世界宽度，覆盖估计值。
            width = text.rect_width as f32;
        }
        let anchor = match text.kind {
            TextKind::Text => text_anchor_h_align(text.h_align),
            TextKind::MText => text_anchor_attachment(text.attachment),
        };
        self.out.records.push(cads::TextRecord {
            x: x as f32,
            y: y as f32,
            h: height,
            w: width,
            rot: rotation,
            color: 0xFFFF_FFFF,
            anchor,
            text: text.text.clone(),
        });
        self.out.stats.expanded_texts += 1;
        self.budget = self.budget.saturating_sub(1);
        let _ = depth;
    }
}

/// 文本的局部宽度/高度与旋转：TEXT 用宽度因子估计，MTEXT 优先矩形宽度。
fn text_extent(text: &TextGeom) -> (f64, f64, f64) {
    let n = char_count(&text.text).max(1) as f64;
    let mut width = n * text.height * 0.8;
    if width > text.height * 80.0 {
        width = text.height * 80.0;
    }
    (width, text.height, text.rotation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_codes_match_reference() {
        assert_eq!(expand_percent_codes("100%%d"), "100°");
        assert_eq!(expand_percent_codes("%%c25"), "φ25");
        assert_eq!(expand_percent_codes("±0.00%%p"), "±0.00±");
        assert_eq!(expand_percent_codes("%%%"), "%");
        assert_eq!(expand_percent_codes("%%u下划线%%U"), "下划线");
        assert_eq!(expand_percent_codes("%%z"), "%%z");
        assert_eq!(expand_percent_codes("box%%"), "box%");
        assert_eq!(expand_percent_codes("普通文本"), "普通文本");
    }

    #[test]
    fn mtext_strip_matches_reference() {
        assert_eq!(strip_mtext_format("a\\Pb"), "a\nb");
        assert_eq!(strip_mtext_format("a\\~b"), "a b");
        assert_eq!(strip_mtext_format("{\\H2.5;高}"), "高");
        assert_eq!(strip_mtext_format("\\i0.07945;斜体"), "0.07945;斜体");
        assert_eq!(strip_mtext_format("\\S+0.02^-0.01;"), "");
        assert_eq!(strip_mtext_format("正常\\P第二行"), "正常\n第二行");
    }

    #[test]
    fn anchors_follow_alignment() {
        assert_eq!(text_anchor_h_align(0), 0);
        assert_eq!(text_anchor_h_align(1), 1);
        assert_eq!(text_anchor_h_align(4), 1);
        assert_eq!(text_anchor_h_align(2), 2);
        assert_eq!(text_anchor_h_align(3), 0);
        assert_eq!(text_anchor_attachment(1), 0);
        assert_eq!(text_anchor_attachment(2), 1);
        assert_eq!(text_anchor_attachment(3), 2);
        assert_eq!(text_anchor_attachment(4), 0);
        assert_eq!(text_anchor_attachment(9), 2);
    }

    #[test]
    fn gbk_bytes_decode_to_chinese() {
        // 原始 GBK 码页（码页号 39）的 TEXT 内联字符串，参考实现按 GBK 解码。
        assert_eq!(gbk_to_utf8(&[0xD6, 0xD0, 0xB9, 0xFA]).as_deref(), Some("中国"));
        assert_eq!(gbk_to_utf8(b"ABC").as_deref(), Some("ABC"));
        assert_eq!(gbk_to_utf8(&[]).as_deref(), Some(""));
        // UTF-16 字符串区（R2007+）不经过码页转换，这里只覆盖 R2000/R2004 内联路径。
        assert_eq!(gbk_to_utf8(&[0x41]).as_deref(), Some("A"));
    }

    #[test]
    fn codepage_text_decodes_gbk_even_when_bytes_look_like_utf8() {
        // 「泰山路站」的 GBK 字节 CC A9 C9 BD C2 B7 D5 BE 恰好是合法 UTF-8，
        // 若先试 UTF-8 会解成 `̩ɽ·վ`；有码页（39 = GBK）时必须按 GBK 解。
        let bytes = [0xCC, 0xA9, 0xC9, 0xBD, 0xC2, 0xB7, 0xD5, 0xBE];
        assert_eq!(decode_codepage_text(&bytes, 39), "泰山路站");
        assert_eq!(decode_codepage_text(&bytes, 31), "泰山路站");
        // 码页 30 = ANSI_1252：按单字节原样映射。
        assert_eq!(decode_codepage_text(&[0x41, 0x42], 30), "AB");
        // 无码页上下文时退回启发式解码（GBK 字节串会被误当 UTF-8）。
        assert_ne!(decode_legacy_text(&bytes), "泰山路站");
    }

    #[test]
    fn width_factor_is_clamped() {
        assert_eq!(text_width_factor(0.0), 1.0);
        assert_eq!(text_width_factor(-2.0), 1.0);
        assert_eq!(text_width_factor(0.5), 0.5);
        assert_eq!(text_width_factor(12.0), 10.0);
    }
}
