//! DWG 版本识别：文件头前 6 字节的 "AC10xx" 魔术串 → 版本枚举。
//!
//! 容器家族（决定后续解析路径）分三支：
//! - `LegacyR13R2000`：AC1012/AC1014/AC1015，文件头 0x15 处为 9 字节段目录；
//! - `R2004Plus`：AC1018/AC1024/AC1027/AC1032，0x80 起加密头 + SectionInfo 页表；
//! - `R2007`：AC1021，第二头部（RS 去交织）+ R21 压缩系统页，独立路径。

/// DWG 版本（按容器/编码路径分组，不覆盖 pre-R13 家族）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DwgVersion {
    /// AC1012
    R13,
    /// AC1014
    R14,
    /// AC1015
    R2000,
    /// AC1018
    R2004,
    /// AC1021
    R2007,
    /// AC1024
    R2010,
    /// AC1027
    R2013,
    /// AC1032
    R2018,
}

/// 容器解析路径（与 [DwgVersion] 一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerFamily {
    /// R13/R14/R2000：0x15 段目录。
    LegacyR13R2000,
    /// R2004/R2010/R2013/R2018：0x80 加密头 + 页表/SectionInfo。
    R2004Plus,
    /// R2007：第二头部 + RS 去交织 + R21。
    R2007,
}

impl DwgVersion {
    /// 由文件头 6 字节魔术串识别版本；未登记返回 `None`。
    pub fn from_magic(magic: &[u8]) -> Option<Self> {
        match magic {
            b"AC1012" => Some(Self::R13),
            b"AC1014" => Some(Self::R14),
            b"AC1015" => Some(Self::R2000),
            b"AC1018" => Some(Self::R2004),
            b"AC1021" => Some(Self::R2007),
            b"AC1024" => Some(Self::R2010),
            b"AC1027" => Some(Self::R2013),
            b"AC1032" => Some(Self::R2018),
            _ => None,
        }
    }

    /// 该版本写回文件头的魔术串。
    pub const fn magic(self) -> &'static str {
        match self {
            Self::R13 => "AC1012",
            Self::R14 => "AC1014",
            Self::R2000 => "AC1015",
            Self::R2004 => "AC1018",
            Self::R2007 => "AC1021",
            Self::R2010 => "AC1024",
            Self::R2013 => "AC1027",
            Self::R2018 => "AC1032",
        }
    }

    /// 行业通称（R13/R14/R2000/R2004/R2007/R2010/R2013/R2018）。
    pub const fn name(self) -> &'static str {
        match self {
            Self::R13 => "R13",
            Self::R14 => "R14",
            Self::R2000 => "R2000",
            Self::R2004 => "R2004",
            Self::R2007 => "R2007",
            Self::R2010 => "R2010",
            Self::R2013 => "R2013",
            Self::R2018 => "R2018",
        }
    }

    /// 容器解析路径。
    pub const fn container_family(self) -> ContainerFamily {
        match self {
            Self::R13 | Self::R14 | Self::R2000 => ContainerFamily::LegacyR13R2000,
            Self::R2007 => ContainerFamily::R2007,
            Self::R2004 | Self::R2010 | Self::R2013 | Self::R2018 => {
                ContainerFamily::R2004Plus
            }
        }
    }

    /// 是否 R2010 及以上（对象记录带 UMC/OT 前缀，下一阶段对象图要用）。
    pub const fn is_r2010_plus(self) -> bool {
        matches!(self, Self::R2010 | Self::R2013 | Self::R2018)
    }
}

impl std::fmt::Display for DwgVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}（{}）", self.magic(), self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_required_magics() {
        assert_eq!(DwgVersion::from_magic(b"AC1015"), Some(DwgVersion::R2000));
        assert_eq!(DwgVersion::from_magic(b"AC1018"), Some(DwgVersion::R2004));
        assert_eq!(DwgVersion::from_magic(b"AC1021"), Some(DwgVersion::R2007));
        assert_eq!(DwgVersion::from_magic(b"AC1024"), Some(DwgVersion::R2010));
        assert_eq!(DwgVersion::from_magic(b"AC1032"), Some(DwgVersion::R2018));
        assert_eq!(DwgVersion::from_magic(b"AC1009"), None);
        assert_eq!(DwgVersion::from_magic(b"AC"), None);
    }

    #[test]
    fn container_families() {
        assert_eq!(
            DwgVersion::R2000.container_family(),
            ContainerFamily::LegacyR13R2000
        );
        assert_eq!(DwgVersion::R2004.container_family(), ContainerFamily::R2004Plus);
        assert_eq!(DwgVersion::R2010.container_family(), ContainerFamily::R2004Plus);
        assert_eq!(DwgVersion::R2018.container_family(), ContainerFamily::R2004Plus);
        assert_eq!(DwgVersion::R2007.container_family(), ContainerFamily::R2007);
        assert!(DwgVersion::R2010.is_r2010_plus());
        assert!(!DwgVersion::R2004.is_r2010_plus());
    }

    #[test]
    fn magic_roundtrip() {
        for version in [
            DwgVersion::R13,
            DwgVersion::R14,
            DwgVersion::R2000,
            DwgVersion::R2004,
            DwgVersion::R2007,
            DwgVersion::R2010,
            DwgVersion::R2013,
            DwgVersion::R2018,
        ] {
            assert_eq!(DwgVersion::from_magic(version.magic().as_bytes()), Some(version));
        }
    }
}
