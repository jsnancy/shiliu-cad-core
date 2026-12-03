//! R2007（AC1021）容器层解析。
//!
//! R2007 与 R2004+ 结构不同：0x80 起是 0x3D8 字节 RS 编码的第二头部，
//! 页表/段表放在 RS(239) 编码的系统页里（R21 压缩），数据页则是 RS(251)
//! 编码、本阶段不解密/不解压。
//!
//! 本模块的能力边界：
//! - 第二头部：RS 去交织 + R21 解压 → 页表/段表的位置与尺寸；
//! - 页表：系统页去交织 + R21 解压 → 每个页 id 与物理地址；
//! - 段表：系统页去交织 + R21 解压 → 段名/大小/每页偏移与压缩尺寸；
//! - 数据页：**不读取**（若文件声明加密，还需要 AES，本阶段不实现）。
//!
//! 说明：当前样图集中没有 AC1021 文件，R2007 路径只用 参考实现生成的
//! R21/RS 测试向量验证了基础原语，尚未在真实 R2007 文件上端到端跑通。

use crate::container::ContainerRead;
use crate::version::DwgVersion;
use crate::{DwgError, Layout, Result, SectionInfo, SectionPageInfo};

/// R2007 数据流起始偏移。
pub const STREAM_BASE_OFFSET: u64 = 0x480;
const SECOND_HEADER_OFFSET: usize = 0x80;
const SECOND_HEADER_RS_SIZE: usize = 0x3D8;
const SECOND_HEADER_PAYLOAD: usize = 0x20;
const SECOND_HEADER_BODY_SIZE: usize = 0x110;
const SYS_PAGE_RS_DATA_SIZE: u64 = 239;
const SYS_PAGE_RS_CODEWORD: u64 = 255;
const SYS_PAGE_CRC_BLOCK: u64 = 8;
const SYS_PAGE_ALIGN: u64 = 0x20;
const SECTION_ENTRY_SIZE: usize = 8 * 8;
const SECTION_PAGE_SIZE: usize = 7 * 8;

/// 第二头部解析出的字段（槽位见 `decode_header`）。
#[derive(Debug, Clone, Default)]
pub struct Header {
    pub pages_map_offset: u64,
    pub pages_map_size_compressed: u64,
    pub pages_map_size_uncompressed: u64,
    pub pages_map_correction_factor: u64,
    pub sections_map_id: u64,
    pub sections_map_size_compressed: u64,
    pub sections_map_size_uncompressed: u64,
    pub sections_map_correction_factor: u64,
    pub sections_amount: u64,
}

#[derive(Debug, Clone)]
struct PageSlot {
    id: i64,
    size: u64,
    address: u64,
}

#[derive(Debug, Clone)]
struct PageInfo {
    offset: u64,
    id: u64,
    size_uncompressed: u64,
    size_compressed: u64,
}

#[derive(Debug, Clone)]
struct SectionEntry {
    size: u64,
    encoded: u64,
    name: String,
    pages: Vec<PageInfo>,
}

/// R2007 段装配接口：当前只保留签名并返回明确的「未支持」错误。
///
/// 数据页需要先按 RS(251/255) 去交织、再用 R21 解压；段表里声明加密的页
/// 还需要 AES 解密。本阶段（容器层）不实现这些，避免在没有 AC1021 实样
/// 的情况下写出无法验证的解密路径。
pub fn load_named_section(_data: &[u8], _name: &str) -> Result<Vec<u8>> {
    Err(DwgError::new(
        "R2007（AC1021）段数据解压尚未实现：数据页需要 RS(251/255) 去交织 + R21 解压，\
         加密页还需要 AES；当前只支持索引解析",
    ))
}

/// 读取 R2007 文件的页表与段表（不读取数据页载荷）。
pub fn read(data: &[u8], _version: DwgVersion) -> Result<ContainerRead> {
    let header = decode_header(data)?;
    let pages = parse_page_map(data, &header)?;
    let entries = parse_section_map(data, &header, &pages)?;

    let sections: Vec<SectionInfo> = entries
        .into_iter()
        .map(|entry| SectionInfo {
            name: entry.name,
            size: entry.size,
            // R2007 段表没有 R2004 的 maxDecompressedSz 字段。
            max_decompressed_size: 0,
            // R2004 语义的 codec 不适用；用 encoded 字段承载原始标志。
            compressed: 0,
            section_id: 0,
            encrypted: 0,
            encoded: Some(entry.encoded),
            pages: entry
                .pages
                .into_iter()
                .map(|page| SectionPageInfo {
                    page_id: page.id,
                    data_size: page.size_uncompressed,
                    offset: page.offset,
                    packed_size: None,
                    compressed_size: Some(page.size_compressed),
                })
                .collect(),
        })
        .collect();

    let mut notes = vec![
        "R2007 页表/段表路径：RS(239) 去交织 + 系统页 R21 解压（仅索引页）".to_string(),
        "数据页未解密/未解压：R2007 数据页为 RS 编码，若段表声明加密还需 AES，本阶段不实现".to_string(),
    ];
    if header.sections_amount > 0 {
        notes.push(format!(
            "第二头部 sectionsAmount={}，按 参考实现口径最多解析 {} 段",
            header.sections_amount,
            header.sections_amount.saturating_sub(1)
        ));
    }
    let covered: u64 = pages.iter().map(|page| page.size).sum();
    notes.push(format!(
        "R2007 页表 {} 项，物理覆盖 {covered} 字节（含 RS 冗余）",
        pages.len()
    ));

    Ok(ContainerRead {
        header: None,
        layout: Layout::R2007 {
            page_map_file_offset: STREAM_BASE_OFFSET.saturating_add(header.pages_map_offset),
            page_count: pages.len(),
            sections_amount: header.sections_amount,
        },
        sections,
        notes,
    })
}

/// 解析第二头部：0x80 起 0x3D8 字节按 RS(239, blockCount=3, method 4) 去
/// 交织，前 0x20 字节为五槽头，随后按 compressedSize 取压缩体（负值为
/// store），再按槽位读取字段。
fn decode_header(data: &[u8]) -> Result<Header> {
    let Some(encoded) = data.get(
        SECOND_HEADER_OFFSET..SECOND_HEADER_OFFSET.saturating_add(SECOND_HEADER_RS_SIZE),
    ) else {
        return Err(DwgError::new("文件过小，缺少 R2007 第二头部"));
    };
    let decoded = deinterleave(encoded, 239, 3, 4)?;
    if decoded.len() < SECOND_HEADER_PAYLOAD {
        return Err(DwgError::new("R2007 第二头部去交织结果截断"));
    }
    // 0x18（24）为 compressedSize：负值为 store，正值为 R21 压缩体长度。
    let compressed_size =
        i32::from_le_bytes(decoded[24..28].try_into().expect("长度已检查")) as i64;
    let body = match compressed_size {
        size if size < 0 => {
            let store_size = size.unsigned_abs() as usize;
            let Some(end) = SECOND_HEADER_PAYLOAD.checked_add(store_size) else {
                return Err(DwgError::new("R2007 第二头部体长度溢出"));
            };
            decoded
                .get(SECOND_HEADER_PAYLOAD..end)
                .ok_or_else(|| DwgError::new("R2007 第二头部 store 体越界"))?
                .to_vec()
        }
        size if size > 0 => {
            let compressed = size as usize;
            let Some(end) = SECOND_HEADER_PAYLOAD.checked_add(compressed) else {
                return Err(DwgError::new("R2007 第二头部压缩体长度溢出"));
            };
            let packed = decoded
                .get(SECOND_HEADER_PAYLOAD..end)
                .ok_or_else(|| DwgError::new("R2007 第二头部压缩体越界"))?;
            crate::r21::decompress(packed, SECOND_HEADER_BODY_SIZE)?
        }
        _ => return Err(DwgError::new("R2007 第二头部 compressedSize 为 0")),
    };
    if body.len() < SECOND_HEADER_BODY_SIZE {
        return Err(DwgError::new(format!(
            "R2007 第二头部体截断：{} < {}",
            body.len(),
            SECOND_HEADER_BODY_SIZE
        )));
    }
    let field = |slot: usize| -> u64 {
        u64::from_le_bytes(
            body[slot * 8..slot * 8 + 8]
                .try_into()
                .expect("槽位已检查"),
        )
    };
    Ok(Header {
        pages_map_offset: field(7),
        pages_map_size_compressed: field(10),
        pages_map_size_uncompressed: field(11),
        pages_map_correction_factor: field(3),
        sections_map_id: field(24),
        sections_map_size_compressed: field(22),
        sections_map_size_uncompressed: field(25),
        sections_map_correction_factor: field(27),
        sections_amount: field(20),
    })
}

/// 解析页表：0x480 + PagesMapOffset 起为系统页；条目为 16 字节
/// `size u64 + id u64`，地址从 0x480 起按 size 累加，(0,0) 结束。
fn parse_page_map(data: &[u8], header: &Header) -> Result<Vec<PageSlot>> {
    let address = STREAM_BASE_OFFSET
        .checked_add(header.pages_map_offset)
        .ok_or_else(|| DwgError::new("R2007 页表地址溢出"))?;
    let decoded = read_system_page(
        data,
        address,
        header.pages_map_size_compressed,
        header.pages_map_size_uncompressed,
        header.pages_map_correction_factor,
    )?;
    let mut slots = Vec::new();
    let mut current = STREAM_BASE_OFFSET;
    for chunk in decoded.chunks_exact(16) {
        let size = u64::from_le_bytes(chunk[0..8].try_into().expect("长度已检查"));
        let id = u64::from_le_bytes(chunk[8..16].try_into().expect("长度已检查"));
        if size == 0 && id == 0 {
            break;
        }
        if size == 0 || size >= 1 << 63 {
            return Err(DwgError::new(format!("R2007 页表条目 size 非法：{size}")));
        }
        slots.push(PageSlot {
            id: id as i64,
            size,
            address: current,
        });
        current = current
            .checked_add(size)
            .ok_or_else(|| DwgError::new("R2007 页表地址累加溢出"))?;
    }
    if slots.is_empty() {
        return Err(DwgError::new("R2007 页表为空"));
    }
    Ok(slots)
}

/// 解析段表：64 字节段条目头 + UTF-16LE 段名 + 每页 56 字节页信息。
fn parse_section_map(
    data: &[u8],
    header: &Header,
    pages: &[PageSlot],
) -> Result<Vec<SectionEntry>> {
    let map_page = pages
        .iter()
        .find(|page| page.id == header.sections_map_id as i64)
        .ok_or_else(|| {
            DwgError::new(format!(
                "R2007 段表页不存在（id={}）",
                header.sections_map_id
            ))
        })?;
    let decoded = read_system_page(
        data,
        map_page.address,
        header.sections_map_size_compressed,
        header.sections_map_size_uncompressed,
        header.sections_map_correction_factor,
    )?;

    let max_sections = if header.sections_amount > 0 {
        usize::try_from(header.sections_amount - 1).unwrap_or(usize::MAX)
    } else {
        usize::MAX
    };
    let mut sections = Vec::new();
    let mut rest = decoded.as_slice();
    while rest.len() >= SECTION_ENTRY_SIZE && sections.len() < max_sections {
        let head = &rest[..SECTION_ENTRY_SIZE];
        rest = &rest[SECTION_ENTRY_SIZE..];
        let size = u64::from_le_bytes(head[0..8].try_into().expect("长度已检查"));
        let name_length = u64::from_le_bytes(head[32..40].try_into().expect("长度已检查"));
        let encoded = u64::from_le_bytes(head[48..56].try_into().expect("长度已检查"));
        let page_count = u64::from_le_bytes(head[56..64].try_into().expect("长度已检查"));
        if size == 0 && page_count == 0 && name_length == 0 {
            break;
        }
        let name_length = usize::try_from(name_length)
            .map_err(|_| DwgError::new("R2007 段名长度超界"))?;
        if name_length > rest.len() {
            return Err(DwgError::new(format!(
                "R2007 段名截断：需要 {name_length} 字节，剩余 {} 字节",
                rest.len()
            )));
        }
        let name = decode_utf16le(&rest[..name_length]);
        let name = name.split('\0').next().unwrap_or_default().to_string();
        rest = &rest[name_length..];

        let page_count =
            usize::try_from(page_count).map_err(|_| DwgError::new("R2007 段页数超界"))?;
        if page_count > rest.len() / SECTION_PAGE_SIZE {
            return Err(DwgError::new("R2007 段页信息截断"));
        }
        let mut page_infos = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            let page = &rest[..SECTION_PAGE_SIZE];
            rest = &rest[SECTION_PAGE_SIZE..];
            page_infos.push(PageInfo {
                offset: u64::from_le_bytes(page[0..8].try_into().expect("长度已检查")),
                id: u64::from_le_bytes(page[16..24].try_into().expect("长度已检查")),
                size_uncompressed: u64::from_le_bytes(page[24..32].try_into().expect("长度已检查")),
                size_compressed: u64::from_le_bytes(page[32..40].try_into().expect("长度已检查")),
            });
        }
        sections.push(SectionEntry {
            size,
            encoded,
            name,
            pages: page_infos,
        });
    }
    if sections.is_empty() {
        return Err(DwgError::new("R2007 段表为空"));
    }
    Ok(sections)
}

/// 读取系统页：按校正因子推导 RS 编码占位，去交织后按压缩标记取载荷。
fn read_system_page(
    data: &[u8],
    address: u64,
    size_compressed: u64,
    size_uncompressed: u64,
    correction_factor: u64,
) -> Result<Vec<u8>> {
    let compressed_padded = align_up(size_compressed, SYS_PAGE_CRC_BLOCK)?;
    let rs_pre_encoded = compressed_padded
        .checked_mul(correction_factor)
        .ok_or_else(|| DwgError::new("R2007 系统页尺寸溢出"))?;
    let block_count = div_ceil(rs_pre_encoded, SYS_PAGE_RS_DATA_SIZE);
    let page_size = align_up(
        block_count
            .checked_mul(SYS_PAGE_RS_CODEWORD)
            .ok_or_else(|| DwgError::new("R2007 系统页尺寸溢出"))?,
        SYS_PAGE_ALIGN,
    )?;
    let start = usize::try_from(address)
        .map_err(|_| DwgError::new(format!("R2007 系统页地址非法 0x{address:X}")))?;
    let page_size_usize = usize::try_from(page_size)
        .map_err(|_| DwgError::new("R2007 系统页长度超出平台范围"))?;
    let Some(end) = start.checked_add(page_size_usize) else {
        return Err(DwgError::new("R2007 系统页地址溢出"));
    };
    if end > data.len() {
        return Err(DwgError::new(format!(
            "R2007 系统页越界（addr=0x{address:X}，size={page_size}，文件 {} 字节）",
            data.len()
        )));
    }
    let block_count_usize = usize::try_from(block_count)
        .map_err(|_| DwgError::new("R2007 RS 块数超出平台范围"))?;
    let decoded = deinterleave(
        &data[start..end],
        SYS_PAGE_RS_DATA_SIZE as usize,
        block_count_usize,
        4,
    )?;
    take_payload(decoded, size_compressed, size_uncompressed)
}

fn take_payload(
    decoded: Vec<u8>,
    size_compressed: u64,
    size_uncompressed: u64,
) -> Result<Vec<u8>> {
    if size_compressed < size_uncompressed {
        if size_compressed > decoded.len() as u64 {
            return Err(DwgError::new("R2007 系统页压缩数据越界"));
        }
        crate::r21::decompress(
            &decoded[..size_compressed as usize],
            usize::try_from(size_uncompressed)
                .map_err(|_| DwgError::new("R2007 系统页解压尺寸超出平台范围"))?,
        )
    } else {
        if size_uncompressed > decoded.len() as u64 {
            return Err(DwgError::new("R2007 系统页数据越界"));
        }
        Ok(decoded[..size_uncompressed as usize].to_vec())
    }
}

/// R2007 RS 去交织：method 4 为转置读取，输出第 p 字节取自源
/// `(p % k) * block_count + p / k`；method 1 为恒等拷贝。
fn deinterleave(src: &[u8], k: usize, block_count: usize, method: u8) -> Result<Vec<u8>> {
    let out_size = k
        .checked_mul(block_count)
        .ok_or_else(|| DwgError::new("R2007 RS 输出尺寸溢出"))?;
    if src.len() < out_size {
        return Err(DwgError::new(format!(
            "R2007 RS 输入不足：{} < {out_size}",
            src.len()
        )));
    }
    match method {
        1 => Ok(src[..out_size].to_vec()),
        4 => {
            let mut out = vec![0u8; out_size];
            for (position, byte) in out.iter_mut().enumerate() {
                *byte = src[(position % k) * block_count + position / k];
            }
            Ok(out)
        }
        other => Err(DwgError::new(format!(
            "不支持的 R2007 RS 去交织方法 {other}"
        ))),
    }
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn align_up(value: u64, align: u64) -> Result<u64> {
    debug_assert!(align.is_power_of_two());
    value
        .checked_add(align - 1)
        .map(|sum| sum & !(align - 1))
        .ok_or_else(|| DwgError::new("R2007 尺寸对齐溢出"))
}

fn div_ceil(value: u64, divisor: u64) -> u64 {
    if value % divisor == 0 {
        value / divisor
    } else {
        value / divisor + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deinterleave_identity() {
        let src: Vec<u8> = (0..30).collect();
        assert_eq!(deinterleave(&src, 10, 3, 1).unwrap(), src[..30].to_vec());
    }

    #[test]
    fn deinterleave_method4_is_bijective() {
        let k = 7;
        let block_count = 4;
        let src: Vec<u8> = (0..(k * block_count) as u8).collect();
        let out = deinterleave(&src, k, block_count, 4).unwrap();
        let mut sorted = out.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, src);
    }

    #[test]
    fn unsupported_method_is_error() {
        assert!(deinterleave(&[0u8; 16], 4, 4, 2).is_err());
    }

    #[test]
    fn header_store_path_parses_slots() {
        // 构造第二头部：store 模式（compressedSize 为负），体 0x110 字节。
        const DECODED_SIZE: usize = 239 * 3;
        let mut decoded = vec![0u8; DECODED_SIZE];
        decoded[24..28].copy_from_slice(&(-(SECOND_HEADER_BODY_SIZE as i32)).to_le_bytes());
        let mut body = vec![0u8; SECOND_HEADER_BODY_SIZE];
        let mut put = |slot: usize, value: u64| {
            body[slot * 8..slot * 8 + 8].copy_from_slice(&value.to_le_bytes());
        };
        put(3, 9); // correction factor
        put(7, 0x1234); // pages map offset
        put(10, 100);
        put(11, 200);
        put(20, 5); // sections amount
        put(22, 300);
        put(24, 4); // sections map id
        put(25, 400);
        put(27, 2);
        decoded[SECOND_HEADER_PAYLOAD..SECOND_HEADER_PAYLOAD + SECOND_HEADER_BODY_SIZE]
            .copy_from_slice(&body);

        // 逆去交织：encoded[(p%k)*block_count + p/k] = decoded[p]。
        let k = 239;
        let block_count = 3;
        let mut encoded = vec![0u8; SECOND_HEADER_RS_SIZE];
        for (position, &byte) in decoded.iter().enumerate() {
            encoded[(position % k) * block_count + position / k] = byte;
        }
        let mut data = vec![0u8; SECOND_HEADER_OFFSET + SECOND_HEADER_RS_SIZE];
        data[SECOND_HEADER_OFFSET..].copy_from_slice(&encoded);

        let header = decode_header(&data).unwrap();
        assert_eq!(header.pages_map_offset, 0x1234);
        assert_eq!(header.sections_map_id, 4);
        assert_eq!(header.sections_amount, 5);
        assert_eq!(header.sections_map_correction_factor, 2);
        assert_eq!(header.sections_map_size_uncompressed, 400);
    }
}
