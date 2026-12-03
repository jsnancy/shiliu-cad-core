//! `dwg-rs`：DWG 容器层读取 + 段数据装配。
//!
//! 这是一个面向 DWG 文件解析的独立 Rust 实现。当前分两步：
//! 1. 容器索引（阶段一）：识别版本 → 定位页表/段表 → 列出 section 的名字、
//!    压缩/解压尺寸与页偏移（[`inspect_bytes`] / [`inspect_path`]）；
//! 2. 段装配（阶段二）：按页表把每个数据页 LZ77 解压到单页上限、拼接、按
//!    段声明尺寸截断，得到段字节（[`load_section`]）。R2004/R2010 已完整
//!    支持；R2000 直接按段目录切片；R2007 数据页（RS+R21/AES）暂未实现。
//!
//! 对象图第一阶段新增了 `AcDb:Handles` 索引、`AcDb:Classes` 类表与
//! `AcDb:AcDbObjects` 对象记录头扫描（[`objectmap`] / [`classes`] /
//! [`objects`]），只做分类统计，不进入实体字段。R2007 的索引页需要
//! R21 + RS 才能读，因此本 crate 额外实现了这两条最小原语；R2004+ 的页表
//! system section 是 LZ77 压缩的，所以也实现了 LZ77。
//!
//! 入口：[`inspect_bytes`] / [`inspect_path`] / [`load_section`]。

pub mod bitstream;
pub mod classes;
pub mod color;
pub mod container;
pub mod crc;
pub mod entities;
pub mod fills;
pub mod paper;
pub mod scene;
pub mod layers;
pub mod linetypes;
pub mod lz77;
pub mod objectmap;
pub mod objects;
pub mod r21;
pub mod section;
pub mod tess;
pub mod version;

pub use entities::{
    decode_entities, decode_entities_with_stats, DecodeStats, EntityColor, EntityGeom, EntityKind,
    Geometry, ViewportGeom,
};
pub use paper::{expand_paper, PaperOptions, PaperRect, PaperScene, PaperStats};
pub use layers::LayerColor;
pub use section::{load_section, OBJECTS_SECTION};

use std::fmt;
use std::path::Path;

pub use version::{ContainerFamily, DwgVersion};

/// crate 统一错误类型（std only，不引入 thiserror/anyhow）。
#[derive(Debug, Clone)]
pub struct DwgError {
    message: String,
}

impl DwgError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for DwgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for DwgError {}

/// crate 统一 `Result` 别名。
pub type Result<T> = std::result::Result<T, DwgError>;

/// 段内一页的容器级信息。
#[derive(Debug, Clone)]
pub struct SectionPageInfo {
    /// R2004+ 为页表 id；R2007 为段表里的页 id；R2000 用段号占位。
    pub page_id: u64,
    /// 页数据的声明大小：R2004+ 为页描述里的 data_size，R2007 为解压尺寸。
    pub data_size: u64,
    /// 页在文件中的物理偏移。
    pub offset: u64,
    /// 页头里读出的真实压缩字节数（仅 R2004+，且只读页头、不读载荷）。
    pub packed_size: Option<u64>,
    /// R2007 段表给出的压缩尺寸（未解密，仅索引信息）。
    pub compressed_size: Option<u64>,
}

/// 一个逻辑 section（DWG 的段表条目）。
#[derive(Debug, Clone)]
pub struct SectionInfo {
    /// 段名，例如 `AcDb:AcDbObjects`；R2000 为 `HeaderVars` 等固定名。
    pub name: String,
    /// 段声明大小（解压后字节数）。
    pub size: u64,
    /// 单页最大解压尺寸（R2004+ 才有，R2000/R2007 为 0）。
    pub max_decompressed_size: u32,
    /// R2004+ 的压缩方式：0=不压缩、1=store、2=LZ77；R2000/R2007 不适用。
    pub compressed: u32,
    /// R2004+ 的段 id（段表条目字段）。
    pub section_id: u32,
    /// R2004+ 的加密标志（本阶段不处理加密段）。
    pub encrypted: u32,
    /// R2007 段表原始 `encoded` 标志，R2004+/R2000 为 None。
    pub encoded: Option<u64>,
    /// 页列表；R2000 用单页占位表示段在文件中的区间。
    pub pages: Vec<SectionPageInfo>,
}

impl SectionInfo {
    /// 是否为段表里的全零占位条目（不是有效段）。
    pub fn is_empty_placeholder(&self) -> bool {
        self.name.is_empty() && self.size == 0 && self.pages.is_empty()
    }

    /// 所有页的压缩字节数之和；没有页的段记为 0（与 参考实现一致）；
    /// 只要有一页没读到页头就返回 None。
    pub fn packed_bytes(&self) -> Option<u64> {
        if self.pages.is_empty() {
            return Some(0);
        }
        let mut total = 0u64;
        for page in &self.pages {
            total = total.checked_add(page.packed_size?)?;
        }
        Some(total)
    }

    /// 依次列出页偏移。
    pub fn page_offsets(&self) -> impl Iterator<Item = u64> + '_ {
        self.pages.iter().map(|page| page.offset)
    }
}

/// 容器布局：决定索引是怎么来的。
#[derive(Debug, Clone)]
pub enum Layout {
    /// R13/R14/R2000：0x15 段的段目录。
    R2000 {
        descriptor_offset: u64,
        section_count: usize,
    },
    /// R2004+：0x80 加密头 + 页表/SectionInfo。
    PageMapped {
        page_map_addr: u64,
        section_map_id: u32,
        page_count: usize,
    },
    /// R2007：第二头部 + RS(239)/R21 系统页。
    R2007 {
        page_map_file_offset: u64,
        page_count: usize,
        sections_amount: u64,
    },
}

/// 一个 DWG 文件的容器层信息。
#[derive(Debug, Clone)]
pub struct DwgInfo {
    pub version: DwgVersion,
    pub file_len: usize,
    /// 仅 R2004+ 有解密后的头字段。
    pub header: Option<container::r2004::Header>,
    pub layout: Layout,
    pub sections: Vec<SectionInfo>,
    pub notes: Vec<String>,
}

/// 读取并解析一个 DWG 文件的容器索引。
pub fn inspect_path(path: &Path) -> Result<DwgInfo> {
    let data = std::fs::read(path)
        .map_err(|error| DwgError::new(format!("读取文件失败：{error}")))?;
    inspect_bytes(&data)
}

/// 从内存字节读取并解析一个 DWG 文件的容器索引。
pub fn inspect_bytes(data: &[u8]) -> Result<DwgInfo> {
    let magic = data
        .get(..6)
        .ok_or_else(|| DwgError::new("文件过小，不是合法 DWG（不足 6 字节）"))?;
    let version = DwgVersion::from_magic(magic).ok_or_else(|| {
        DwgError::new(format!(
            "不支持的 DWG 版本标识 {:?}（本 crate 支持 AC1012/AC1014/AC1015/AC1018/AC1021/AC1024/AC1027/AC1032）",
            String::from_utf8_lossy(magic)
        ))
    })?;
    let container = match version.container_family() {
        ContainerFamily::LegacyR13R2000 => container::r2000::read(data, version)?,
        ContainerFamily::R2004Plus => container::r2004::read(data, version)?,
        ContainerFamily::R2007 => container::r2007::read(data, version)?,
    };
    Ok(DwgInfo {
        version,
        file_len: data.len(),
        header: container.header,
        layout: container.layout,
        sections: container.sections,
        notes: container.notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_magic() {
        assert!(inspect_bytes(b"AC1009rest").is_err());
    }

    #[test]
    fn rejects_short_file() {
        assert!(inspect_bytes(b"AC10").is_err());
    }

    #[test]
    fn identifies_each_supported_magic() {
        for (magic, expected) in [
            (b"AC1015", DwgVersion::R2000),
            (b"AC1018", DwgVersion::R2004),
            (b"AC1021", DwgVersion::R2007),
            (b"AC1024", DwgVersion::R2010),
            (b"AC1032", DwgVersion::R2018),
        ] {
            assert_eq!(DwgVersion::from_magic(magic), Some(expected));
            // 内容不足时解析可能失败，这是允许的；但只要成功，版本必须一致。
            let mut data = magic.to_vec();
            data.resize(0x80, 0);
            if let Ok(info) = inspect_bytes(&data) {
                assert_eq!(info.version, expected, "{magic:?} 版本识别错误");
            }
        }
    }
}
