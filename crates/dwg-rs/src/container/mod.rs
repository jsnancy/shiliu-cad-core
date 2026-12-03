//! DWG 容器层（第一阶段范围）。
//!
//! 三条解析路径与 [`crate::version::ContainerFamily`] 一一对应：
//! - [`r2000`]：R13/R14/R2000，0x15 处的 9 字节段目录；
//! - [`r2004`]：R2004/R2010/R2013/R2018，0x80 加密头 + 页表/SectionInfo；
//! - [`r2007`]：R2007，RS(239) 去交织 + R21 压缩的系统页。
//!
//! 本阶段只读取容器索引，不装配任何业务段（实体/对象），R2007 也不碰
//! 数据页载荷。

pub mod r2000;
pub mod r2004;
pub mod r2007;

use crate::{Layout, SectionInfo};

/// 一次容器读取的结果（版本识别之后、对象解析之前）。
#[derive(Debug, Clone)]
pub struct ContainerRead {
    /// 仅 R2004+ 路径有加密头字段。
    pub header: Option<r2004::Header>,
    /// 容器布局描述，供 CLI 打印。
    pub layout: Layout,
    /// 段表（含占位条目）；R2007 的 `pages` 来自段表而非解密后的页头。
    pub sections: Vec<SectionInfo>,
    /// 解析过程中的提示信息（不视为错误）。
    pub notes: Vec<String>,
}
