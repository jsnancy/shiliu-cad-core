//! 业务段装配（阶段二）：把容器索引指到的数据页解压、拼接成逻辑段。
//!
//! 当前完整支持 R2004+（AC1018/AC1024/AC1027/AC1032），包括 8 个本机样图
//! 的 `AcDb:AcDbObjects`；R2000 的段不压缩，直接按 0x15 段目录切片；R2007
//! 的数据页需要 RS(251/255) 去交织 + R21 解压（加密页还需要 AES），当前
//! 只保留接口并返回明确的「未支持」错误，不阻塞索引解析。
//!
//! 段装配顺序与 参考实现 `assembleSection` 一致：
//! 1. 按段表里的页 id 在页表中查物理地址；
//! 2. 解密并校验 32 字节页头，取 `packedSize`；
//! 3. codec=2 用 LZ77 解到段的 `maxDecompressedSz`，否则按 store 原样取；
//! 4. 逐页拼接后先按 `maxDecompressedSz × 页数` 封顶，再按段声明 size 截断。

use std::io;

use crate::container::{r2000, r2004};
use crate::version::{ContainerFamily, DwgVersion};

/// 对象图段的标准名字（DWG 里常写作 `AcDb:Objects` 的缩写）。
pub const OBJECTS_SECTION: &str = "AcDb:AcDbObjects";

/// 按名字装配一个段的完整解压数据。
///
/// 成功时返回段内容；段不存在、版本不支持或数据损坏时返回
/// [`io::Error`]（解析错误为 `InvalidData`，R2007 数据页为 `Unsupported`）。
/// R2004+ 的加密段（`encrypted=1`）当前同样返回 `InvalidData`。
pub fn load_section(data: &[u8], name: &str) -> io::Result<Vec<u8>> {
    let magic = data.get(..6).ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "文件过小，不是合法 DWG（不足 6 字节）")
    })?;
    let version = DwgVersion::from_magic(magic).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "不支持的 DWG 版本标识 {:?}",
                String::from_utf8_lossy(magic)
            ),
        )
    })?;
    match version.container_family() {
        ContainerFamily::LegacyR13R2000 => {
            r2000::load_named_section(data, name).map_err(invalid_data)
        }
        ContainerFamily::R2004Plus => {
            r2004::load_named_section(data, version, name).map_err(invalid_data)
        }
        ContainerFamily::R2007 => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "R2007（AC1021）段数据解压尚未实现：数据页需要 RS(251/255) 去交织 + R21 解压，\
             声明加密的页还需要 AES；本阶段只完成索引解析",
        )),
    }
}

fn invalid_data(error: crate::DwgError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r2007_section_load_is_unsupported_not_panic() {
        let mut data = b"AC1021".to_vec();
        data.resize(0x100, 0);
        let error = load_section(&data, "AcDb:Header").expect_err("R2007 数据页应返回未支持");
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn unknown_magic_is_invalid_data() {
        let error = load_section(b"AC1009rest", "x").expect_err("未知版本应报错");
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn r2000_synthetic_directory_loads() {
        // 极简 R2000：0x15 处 1 条目录（record_no=1 Classes，offset=0x100，size=4）。
        let mut data = vec![0u8; 0x110];
        data[..6].copy_from_slice(b"AC1015");
        data[0x15..0x19].copy_from_slice(&1u32.to_le_bytes());
        data[0x19] = 1;
        data[0x1A..0x1E].copy_from_slice(&0x100u32.to_le_bytes());
        data[0x1E..0x22].copy_from_slice(&4u32.to_le_bytes());
        data[0x100..0x104].copy_from_slice(b"ABCD");

        assert_eq!(load_section(&data, "Classes").unwrap(), b"ABCD");
        assert_eq!(load_section(&data, "AcDb:Classes").unwrap(), b"ABCD");
        // R2000 没有 AcDb:AcDbObjects，必须明确报错而不是读越界。
        assert!(load_section(&data, "AcDb:AcDbObjects").is_err());
    }
}
