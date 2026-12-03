//! R2004+（AC1018/AC1024/AC1027/AC1032）容器层解析。
//!
//! 流程与参考实现对齐：
//! 1. 0x80 起 0x6C 字节用 LCG 密钥流异或解密，取页表地址与段表页 id；
//! 2. 页表 system section 用 LZ77 解出 `(id i32, size u32)` 序列，物理地址
//!    从 0x100 起累加；
//! 3. 段表 system section 解出 20 字节头 + 每条 96 字节的段描述 + 每页
//!    16 字节的页描述；
//! 4. 只对每个数据页做 32 字节页头异或解密以读取真实压缩字节数，**不**
//!    解压页内容（阶段一不装配业务段）。
//!
//! 注：页表/段表本身位于 codec=2 的 system section，必须做 LZ77 解压才能
//! 得到段表；这是「读取容器索引」的最小代价，README 中有说明。

use crate::container::ContainerRead;
use crate::version::DwgVersion;
use crate::{DwgError, Layout, Result, SectionInfo, SectionPageInfo};

/// R2004+ 加密头在文件中的偏移。
pub const HEADER_OFFSET: usize = 0x80;
/// 加密头长度（与 LCG 密钥流长度一致）。
pub const HEADER_SIZE: usize = 0x6C;
/// 页表 system section 签名。
pub const SECTION_PAGE_MAP_MAGIC: u32 = 0x4163_0E3B;
/// 段表 system section 签名。
pub const SECTION_MAP_MAGIC: u32 = 0x4163_003B;
/// 数据页（页头解密后的）签名。
pub const DATA_SECTION_MAGIC: u32 = 0x4163_043B;
/// 数据页页头异或掩码的基值（与 `DATA_SECTION_MAGIC` 不是同一个常量）。
pub const PAGE_HEADER_MASK: u32 = 0x4164_536B;
/// system section 头：签名/解压尺寸/压缩尺寸/压缩方式/CRC。
pub const SYSTEM_SECTION_HEADER_SIZE: usize = 0x14;
/// 页表第一页的物理起始地址。
pub const PAGE_MAP_START: u64 = 0x100;

/// 解密后的 R2004+ 文件头关键字段。
#[derive(Debug, Clone)]
pub struct Header {
    /// 解密后的 0x6C 字节原始头，保留给后续阶段取其他字段。
    pub plain: Vec<u8>,
    /// 0x54：页表 system section 所在地址（页表实际内容在 +0x100）。
    pub page_map_addr: u64,
    /// 0x5C：段表页在页表中的 id。
    pub section_map_id: u32,
    /// 0x0C：维护版本号（仅展示用）。
    pub app_version: u32,
    /// 0x13：codepage 编号（仅展示用）。
    pub codepage: u16,
}

/// 页表条目：id 为负表示空洞，地址为逻辑累加值（含 0x100 基址）。
#[derive(Debug, Clone, Copy)]
pub struct PageSlot {
    pub id: i32,
    pub address: u64,
}

/// 读取并解析一个 R2004+ 文件的容器索引。
pub fn read(data: &[u8], version: DwgVersion) -> Result<ContainerRead> {
    let header = decrypt_header(data, version)?;
    let page_map = parse_page_map(data, &header)?;
    let sections = parse_section_map(data, &header, &page_map)?;

    let mut notes = Vec::new();
    let placeholders = sections.iter().filter(|s| s.is_empty_placeholder()).count();
    if placeholders > 0 {
        notes.push(format!(
            "段表含 {placeholders} 个全零占位条目（DWG 惯例的 0 号段，不是有效 section）"
        ));
    }
    let page_count = page_map.len();
    let gaps = page_map.iter().filter(|slot| slot.id < 0).count();
    if gaps > 0 {
        notes.push(format!(
            "页表共 {page_count} 条，其中 {gaps} 条为空洞（id<0，其物理区间已跳过）"
        ));
    }

    Ok(ContainerRead {
        header: Some(header.clone()),
        layout: Layout::PageMapped {
            page_map_addr: header.page_map_addr,
            section_map_id: header.section_map_id,
            page_count,
        },
        sections,
        notes,
    })
}

/// 解密 0x80 起的 0x6C 字节头。LCG：seed=1，x*=0x343FD，x+=0x269EC3，取
/// `seed >> 16` 的低字节作为密钥流。
///
/// 注意：解密后的前 6 字节不是 "AC10xx"（样图实测为 `AcFssF`），R2004+
/// 头的版本标识只出现在文件最前面的明文魔术串里，所以这里不做版本校验。
pub fn decrypt_header(data: &[u8], _version: DwgVersion) -> Result<Header> {
    if data.len() < HEADER_OFFSET + HEADER_SIZE {
        return Err(DwgError::new(format!(
            "文件过小（{} 字节），缺少 R2004+ 加密头",
            data.len()
        )));
    }
    let mut plain = vec![0u8; HEADER_SIZE];
    let mut seed: u32 = 1;
    for (i, byte) in plain.iter_mut().enumerate() {
        seed = seed.wrapping_mul(0x343FD).wrapping_add(0x269EC3);
        *byte = data[HEADER_OFFSET + i] ^ (seed >> 16) as u8;
    }
    Ok(Header {
        page_map_addr: read_u64(&plain, 0x54)?,
        section_map_id: read_u32(&plain, 0x5C)?,
        app_version: read_u32(&plain, 0x0C)?,
        codepage: read_u16(&plain, 0x13)?,
        plain,
    })
}

/// 解析页表：条目为 8 字节 `(id i32, size u32)`；地址从 0x100 起按 size
/// 累加，id<0 的条目后跟 16 字节空洞描述一并跳过。
pub fn parse_page_map(data: &[u8], header: &Header) -> Result<Vec<PageSlot>> {
    let address = header
        .page_map_addr
        .checked_add(PAGE_MAP_START)
        .ok_or_else(|| DwgError::new("页表地址溢出"))?;
    let blob = inflate_system_section(data, address, SECTION_PAGE_MAP_MAGIC)?;

    let mut slots = Vec::new();
    let mut page_address = PAGE_MAP_START;
    let mut rest = blob.as_slice();
    while rest.len() >= 8 {
        let id = i32::from_le_bytes(rest[0..4].try_into().expect("长度已检查"));
        let size = u32::from_le_bytes(rest[4..8].try_into().expect("长度已检查"));
        rest = &rest[8..];
        slots.push(PageSlot {
            id,
            address: page_address,
        });
        page_address = page_address
            .checked_add(u64::from(size))
            .ok_or_else(|| DwgError::new("页表物理地址累加溢出"))?;
        if id < 0 {
            if rest.len() < 16 {
                return Err(DwgError::new("页表空洞条目截断"));
            }
            rest = &rest[16..];
        }
    }
    Ok(slots)
}

/// 解析段表：条目 96 字节，后跟 `page_count` 个 16 字节页描述。
pub fn parse_section_map(
    data: &[u8],
    header: &Header,
    pages: &[PageSlot],
) -> Result<Vec<SectionInfo>> {
    let section_map_id = i32::try_from(header.section_map_id)
        .map_err(|_| DwgError::new(format!("段表页 id 超界：{}", header.section_map_id)))?;
    let map_page = pages
        .iter()
        .find(|page| page.id == section_map_id)
        .ok_or_else(|| {
            DwgError::new(format!(
                "页表中找不到段表页 id={}",
                header.section_map_id
            ))
        })?;
    let blob = inflate_system_section(data, map_page.address, SECTION_MAP_MAGIC)?;
    if blob.len() < 20 {
        return Err(DwgError::new("段表头不足 20 字节"));
    }
    let entry_count = read_u32(&blob, 0)? as usize;
    if entry_count > 1_000_000 {
        return Err(DwgError::new(format!("段表条目数异常：{entry_count}")));
    }

    let mut sections = Vec::with_capacity(entry_count.min(4096));
    let mut rest = &blob[20..];
    for index in 0..entry_count {
        if rest.len() < 96 {
            return Err(DwgError::new(format!(
                "段表第 {index} 条截断（剩余 {} 字节）",
                rest.len()
            )));
        }
        let desc = &rest[..96];
        rest = &rest[96..];

        let size = read_u64(desc, 0)?;
        let page_count = read_u32(desc, 8)? as usize;
        let max_decompressed_size = read_u32(desc, 12)?;
        let compressed = read_u32(desc, 20)?;
        let section_id = read_u32(desc, 24)?;
        let encrypted = read_u32(desc, 28)?;
        let name = read_cstring(&desc[32..96]);

        let mut page_infos = Vec::with_capacity(page_count.min(4096));
        for page_index in 0..page_count {
            if rest.len() < 16 {
                return Err(DwgError::new(format!(
                    "段 {index} 的第 {page_index} 个页描述截断"
                )));
            }
            let page_id = read_u32(rest, 0)?;
            let data_size = read_u32(rest, 4)?;
            let descriptor_offset = read_u64(rest, 8)?;
            rest = &rest[16..];
            // 页的真实物理地址来自页表（按 id 查 slot），段页描述里的
            // start_offset 在样图中恒为 0，不能直接用。
            let offset = pages
                .iter()
                .find(|slot| slot.id > 0 && u64::from(slot.id as u32) == u64::from(page_id))
                .map(|slot| slot.address)
                .unwrap_or(descriptor_offset);
            page_infos.push(SectionPageInfo {
                page_id: u64::from(page_id),
                data_size: u64::from(data_size),
                offset,
                packed_size: None,
                compressed_size: None,
            });
        }

        let mut section = SectionInfo {
            name,
            size,
            max_decompressed_size,
            compressed,
            section_id,
            encrypted,
            encoded: None,
            pages: page_infos,
        };
        annotate_packed_sizes(data, &mut section);
        sections.push(section);
    }
    Ok(sections)
}

/// 逐页读取未解密的 32 字节页头，补上真实压缩字节数（不触碰页载荷）。
fn annotate_packed_sizes(data: &[u8], section: &mut SectionInfo) {
    for page in &mut section.pages {
        page.packed_size = read_page_packed_size(data, page.offset);
    }
}

/// 解密并校验数据页 32 字节页头；失败返回 `None`（阶段一只读页头）。
pub fn read_page_packed_size(data: &[u8], address: u64) -> Option<u64> {
    let header = unmask_page_header(data, address).ok()?;
    Some(u64::from(read_u32(&header, 8).ok()?))
}

/// 解密并校验一个数据页的 32 字节页头。掩码为
/// `0x4164536B ^ (页地址 as u32)`，按 4 字节分块异或。
pub fn unmask_page_header(data: &[u8], address: u64) -> Result<[u8; 32]> {
    let offset = usize::try_from(address)
        .map_err(|_| DwgError::new(format!("数据页地址非法 0x{address:X}")))?;
    let end = offset
        .checked_add(32)
        .ok_or_else(|| DwgError::new("数据页头地址溢出"))?;
    let raw = data.get(offset..end).ok_or_else(|| {
        DwgError::new(format!(
            "数据页头越界（addr=0x{address:X}，文件 {} 字节）",
            data.len()
        ))
    })?;
    let mut header = [0u8; 32];
    header.copy_from_slice(raw);
    let mask = PAGE_HEADER_MASK ^ (address as u32);
    for chunk in header.chunks_exact_mut(4) {
        let value = u32::from_le_bytes(chunk.try_into().expect("长度已检查")) ^ mask;
        chunk.copy_from_slice(&value.to_le_bytes());
    }
    let signature = read_u32(&header, 0)?;
    if signature != DATA_SECTION_MAGIC {
        return Err(DwgError::new(format!(
            "数据页签名不匹配：0x{signature:08X}（addr=0x{address:X}）"
        )));
    }
    Ok(header)
}

/// 读取一个数据页的压缩载荷（页头已解密校验，载荷本身原样返回）。
pub fn read_page_payload<'a>(data: &'a [u8], address: u64) -> Result<&'a [u8]> {
    let header = unmask_page_header(data, address)?;
    let packed_size = read_u32(&header, 8)? as usize;
    let offset = usize::try_from(address)
        .map_err(|_| DwgError::new(format!("数据页地址非法 0x{address:X}")))?;
    let start = offset
        .checked_add(32)
        .ok_or_else(|| DwgError::new("数据页载荷地址溢出"))?;
    let end = start
        .checked_add(packed_size)
        .ok_or_else(|| DwgError::new("数据页载荷长度溢出"))?;
    data.get(start..end).ok_or_else(|| {
        DwgError::new(format!(
            "数据页载荷越界（addr=0x{address:X}，packed={packed_size}）"
        ))
    })
}

/// 按段名装配完整段数据（阶段二入口）。
///
/// 名字查找支持 `AcDb:Objects` / `Objects` 作为 `AcDb:AcDbObjects` 的别名。
pub fn load_named_section(data: &[u8], version: DwgVersion, name: &str) -> Result<Vec<u8>> {
    let header = decrypt_header(data, version)?;
    let page_map = parse_page_map(data, &header)?;
    let sections = parse_section_map(data, &header, &page_map)?;

    let wanted = canonical_section_name(name);
    let section = sections
        .iter()
        .find(|section| section.name == wanted)
        .ok_or_else(|| {
            let mut available: Vec<&str> = sections
                .iter()
                .filter(|section| !section.is_empty_placeholder())
                .map(|section| section.name.as_str())
                .collect();
            available.sort_unstable();
            DwgError::new(format!(
                "段 {name:?} 不存在；可用段：{}",
                available.join(", ")
            ))
        })?;
    assemble_section(data, &page_map, section)
}

/// 段名别名归一：`AcDb:Objects` / `Objects` → `AcDb:AcDbObjects`。
fn canonical_section_name(name: &str) -> &str {
    match name {
        "AcDb:Objects" | "Objects" => crate::section::OBJECTS_SECTION,
        other => other,
    }
}

/// 按页表装配一个段：逐页解密页头、解压、拼接，最后按段声明尺寸截断。
///
/// 与 参考实现 `assembleSection` 的行为一致：
/// - 加密段（`encrypted == 1`）直接报错；
/// - 无页段返回空 `Vec`；
/// - 先按 `maxDecompressedSz × 页数` 封顶，再按段声明 `size` 截断；
/// - 声明尺寸大于实际装配长度时报错（参考实现会静默放过，这里更严格，便于尽早
///   发现页表/解压问题）。
pub fn assemble_section(
    data: &[u8],
    pages: &[PageSlot],
    section: &SectionInfo,
) -> Result<Vec<u8>> {
    if section.encrypted == 1 {
        return Err(DwgError::new(format!(
            "段 {:?} 声明加密（encrypted=1），阶段二尚未实现加密数据页",
            section.name
        )));
    }
    if section.pages.is_empty() {
        return Ok(Vec::new());
    }
    let page_size = section.max_decompressed_size as usize;
    let capacity = page_size
        .checked_mul(section.pages.len())
        .ok_or_else(|| DwgError::new("段容量溢出"))?;
    if capacity > 1024 * 1024 * 1024 {
        return Err(DwgError::new(format!(
            "段 {:?} 声明容量异常（{capacity} 字节）",
            section.name
        )));
    }

    let mut out = Vec::with_capacity(capacity);
    for page in &section.pages {
        let page_id = u32::try_from(page.page_id)
            .map_err(|_| DwgError::new(format!("页 id 超界：{}", page.page_id)))?;
        let slot = pages
            .iter()
            .find(|slot| slot.id > 0 && slot.id as u32 == page_id)
            .ok_or_else(|| {
                DwgError::new(format!(
                    "页表中找不到页 id={page_id}（段 {:?}）",
                    section.name
                ))
            })?;
        let packed = read_page_payload(data, slot.address)?;
        let chunk = match section.compressed {
            2 => crate::lz77::decompress(packed, page_size)?,
            0 | 1 => packed.to_vec(),
            other => {
                return Err(DwgError::new(format!(
                    "段 {:?} 使用不支持的压缩方式 0x{other:X}",
                    section.name
                )))
            }
        };
        out.extend_from_slice(&chunk);
    }

    if out.len() > capacity {
        out.truncate(capacity);
    }
    if section.size > 0 {
        let declared = usize::try_from(section.size)
            .map_err(|_| DwgError::new(format!("段尺寸超界：{}", section.size)))?;
        if declared <= out.len() {
            out.truncate(declared);
        } else {
            return Err(DwgError::new(format!(
                "段 {:?} 装配长度不足：声明 {} 字节，实际只有 {} 字节",
                section.name,
                declared,
                out.len()
            )));
        }
    }
    Ok(out)
}

/// 读取并解压一个 system section：校验签名后按 codec 分流（1=store，
/// 2=LZ77）。
pub fn inflate_system_section(
    data: &[u8],
    address: u64,
    expected_signature: u32,
) -> Result<Vec<u8>> {
    let offset = usize::try_from(address)
        .map_err(|_| DwgError::new(format!("system section 地址非法 0x{address:X}")))?;
    let Some(header_end) = offset.checked_add(SYSTEM_SECTION_HEADER_SIZE) else {
        return Err(DwgError::new("system section 头地址溢出"));
    };
    if header_end > data.len() {
        return Err(DwgError::new(format!(
            "system section 头越界（addr=0x{address:X}，文件 {} 字节）",
            data.len()
        )));
    }
    let signature = read_u32(data, offset)?;
    let plain_size = read_u32(data, offset + 4)?;
    let packed_size = read_u32(data, offset + 8)?;
    let codec = read_u32(data, offset + 12)?;
    if signature != expected_signature {
        return Err(DwgError::new(format!(
            "system section 签名不匹配：0x{signature:08X}（期望 0x{expected_signature:08X}）"
        )));
    }
    if packed_size == 0 {
        return Ok(Vec::new());
    }
    let start = offset + SYSTEM_SECTION_HEADER_SIZE;
    let Some(end) = start.checked_add(packed_size as usize) else {
        return Err(DwgError::new("system section 长度溢出"));
    };
    if end > data.len() {
        return Err(DwgError::new(format!(
            "system section 载荷越界（end={end}，文件 {} 字节）",
            data.len()
        )));
    }
    let packed = &data[start..end];
    match codec {
        0x01 => {
            if plain_size as usize > packed.len() {
                return Err(DwgError::new("system section store 长度不足"));
            }
            Ok(packed[..plain_size as usize].to_vec())
        }
        0x02 => crate::lz77::decompress(packed, plain_size as usize),
        other => Err(DwgError::new(format!(
            "不支持的 system section 压缩方式 0x{other:X}"
        ))),
    }
}

fn read_cstring(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16> {
    let bytes = data
        .get(offset..offset + 2)
        .ok_or_else(|| DwgError::new(format!("读取 u16 越界（offset={offset}）")))?;
    Ok(u16::from_le_bytes(bytes.try_into().expect("长度已检查")))
}

pub(crate) fn read_u32(data: &[u8], offset: usize) -> Result<u32> {
    let bytes = data
        .get(offset..offset + 4)
        .ok_or_else(|| DwgError::new(format!("读取 u32 越界（offset={offset}）")))?;
    Ok(u32::from_le_bytes(bytes.try_into().expect("长度已检查")))
}

pub(crate) fn read_u64(data: &[u8], offset: usize) -> Result<u64> {
    let bytes = data
        .get(offset..offset + 8)
        .ok_or_else(|| DwgError::new(format!("读取 u64 越界（offset={offset}）")))?;
    Ok(u64::from_le_bytes(bytes.try_into().expect("长度已检查")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lcg_known_vector() {
        // seed=1 的第一个密钥字节（参考实现的 LcgKeyStream 同源）。
        let mut seed: u32 = 1;
        seed = seed.wrapping_mul(0x343FD).wrapping_add(0x269EC3);
        assert_eq!((seed >> 16) as u8, 0x29);
    }

    #[test]
    fn too_small_header_is_error() {
        let data = vec![0u8; 0x80 + 0x6C - 1];
        assert!(decrypt_header(&data, DwgVersion::R2010).is_err());
    }
}
