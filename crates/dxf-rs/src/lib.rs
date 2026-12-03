//! `dxf-rs`：ASCII DXF（AC1009…AC1032）解析 + `.cads` 分块场景装配。
//!
//! 分三层：
//! 1. [`token`]：两行一对的组码 tokenizer（`code\nvalue`），容忍 BOM、CRLF 与
//!    值行首尾空格；
//! 2. [`parse`]：HEADER（$ACADVER/$INSUNITS/$EXTMIN/$EXTMAX/$LTSCALE）、TABLES
//!    （LAYER/LTYPE）、BLOCKS、ENTITIES，实体进 [`model::Geom`]；
//! 3. [`scene`]：颜色链（真彩 420 > 62 > 图层 62 > 7）、BYLAYER/BYBLOCK、块实例
//!    展开（含 ATTRIB）、线型图案、弦高细分、TEXT/MTEXT 对齐、HATCH 边界离散，
//!    输出与 `cads` v2 一致的段/文本/填充记录，交给 [`cads::build_chunks_ext`]。
//!
//! 线型名、线宽表与弦高/弧步长规则复用 `dwg-rs`，ACI 颜色表在 [`aci`] 内嵌
//! 官方 1..=255 精确值（`dwg-rs` 的 10..249 是近似表）。
//!
//! 快速入口：[`parse_file`] → [`build_scene`] → [`scene::BuiltScene::write_cads`]；
//! 命令行：`dxf2cads -in x.dxf -out x.cads`。

pub mod aci;
pub mod error;
pub mod model;
pub mod mtext;
pub mod parse;
pub mod scene;
pub mod token;

mod aci_table;

pub use aci::{aci_argb, aci_rgb};
pub use error::{DxfError, Result};
pub use model::{
    Block, ColorSpec, Common, Doc, Entity, Geom, HatchEdge, HatchEnt, HatchPath, InsertEnt,
    Layer, Linetype, MTextEnt, TextEnt, Vertex,
};
pub use parse::{parse_bytes, parse_file, parse_str};
pub use scene::{
    build_scene, BuiltScene, SceneOptions, SceneStats, DEFAULT_BUDGET, DEFAULT_MAX_DEPTH,
};
pub use token::{Pair, Record, Tokenizer};
