//! DXF 文档模型：只保留渲染需要的字段（WCS 2D + 少量 3D/OCS 线索）。
//!
//! 所有坐标是 DXF 的 WCS 双精度浮点；`Line`/`Circle`/`Arc` 等忽略 210 拉伸
//! 方向（真实图纸里平面图几乎总是 +Z，样例中仅 HATCH 带 210=(0,0,1)）。
//! 名称（图层/线型/块）按大小写不敏感保存：表键统一大写，属性保留原文。

use std::collections::BTreeMap;

/// 实体颜色：BYLAYER/BYBLOCK/ACI/真彩，对应组码 62/420。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpec {
    #[default]
    ByLayer,
    ByBlock,
    Aci(u16),
    /// 组码 420 的 24 位真彩（0xRRGGBB）。
    True(u32),
}

impl ColorSpec {
    pub fn from_aci(aci: i32) -> Self {
        match aci {
            0 => ColorSpec::ByBlock,
            256 => ColorSpec::ByLayer,
            1..=255 => ColorSpec::Aci(aci as u16),
            _ => ColorSpec::ByLayer,
        }
    }

    pub fn is_by_layer(self) -> bool {
        matches!(self, ColorSpec::ByLayer)
    }
}

/// 实体的公共属性（8 图层、62 颜色、6 线型、48 线型比例、370 线宽、5 句柄）。
#[derive(Debug, Clone, Default)]
pub struct Common {
    pub handle: Option<String>,
    pub layer: String,
    pub linetype: String,
    pub color: ColorSpec,
    pub ltscale: Option<f64>,
    pub lineweight: Option<i32>,
    pub invisible: bool,
}

impl Common {
    pub fn new(layer: &str) -> Self {
        Self {
            layer: layer.to_string(),
            ..Self::default()
        }
    }
}

/// 折线顶点：`p` 是 WCS 平面坐标，`bulge = tan(θ/4)`（0 表示直线段）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vertex {
    pub p: [f64; 2],
    pub bulge: f64,
}

/// TEXT 实体的渲染字段。
#[derive(Debug, Clone)]
pub struct TextEnt {
    pub text: String,
    pub pos: [f64; 2],
    pub height: f64,
    /// 组码 41 宽度因子。
    pub width_factor: f64,
    pub rotation_deg: f64,
    /// 组码 72：0 左 / 1 中 / 2 右 / 3 对齐 / 4 中间 / 5 布满。
    pub h_align: i32,
    /// 组码 73：0 基线 / 1 底 / 2 中 / 3 顶。
    pub v_align: i32,
    /// 11/21 第二对齐点（ALIGNED/FITTED 的终点，其他对齐的插入点）。
    pub align_pos: Option<[f64; 2]>,
    pub style: String,
}

impl Default for TextEnt {
    fn default() -> Self {
        Self {
            text: String::new(),
            pos: [0.0, 0.0],
            height: 0.0,
            width_factor: 1.0,
            rotation_deg: 0.0,
            h_align: 0,
            v_align: 0,
            align_pos: None,
            style: String::new(),
        }
    }
}

impl TextEnt {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        text: impl Into<String>,
        pos: [f64; 2],
        height: f64,
        rotation_deg: f64,
        h_align: i32,
        v_align: i32,
    ) -> Self {
        Self {
            text: text.into(),
            pos,
            height,
            rotation_deg,
            h_align,
            v_align,
            ..Self::default()
        }
    }
}

/// MTEXT 实体的渲染字段（文本仍是原始格式串，交给 [`crate::mtext`] 解码）。
#[derive(Debug, Clone)]
pub struct MTextEnt {
    pub text: String,
    pub pos: [f64; 2],
    pub height: f64,
    /// 组码 41 参考矩形宽度（0 或缺失表示不自动换行）。
    pub width: f64,
    pub rotation_deg: f64,
    /// 组码 71 附着点：1..3 上 / 4..6 中 / 7..9 下；列 1 左 / 2 中 / 3 右。
    pub attachment: i32,
    /// 组码 72 绘制方向（1 从左到右）。
    pub direction: i32,
    /// 组码 44 行距因子（1.0 = 单倍）。
    pub line_spacing_factor: f64,
    pub style: String,
}

impl Default for MTextEnt {
    fn default() -> Self {
        Self {
            text: String::new(),
            pos: [0.0, 0.0],
            height: 0.0,
            width: 0.0,
            rotation_deg: 0.0,
            attachment: 1,
            direction: 1,
            line_spacing_factor: 1.0,
            style: String::new(),
        }
    }
}

/// HATCH 的边界路径。
#[derive(Debug, Clone, Default)]
pub struct HatchPath {
    /// true：顶点+bump 的折线边界（组码 72/73/93/10/20/42）。
    pub is_polyline: bool,
    pub vertices: Vec<Vertex>,
    pub closed: bool,
    /// false：边表边界（组码 72 边类型 + 10/11/40/50/51/73）。
    pub edges: Vec<HatchEdge>,
}

/// HATCH 边表里的一条边。
#[derive(Debug, Clone, PartialEq)]
pub enum HatchEdge {
    Line {
        a: [f64; 2],
        b: [f64; 2],
    },
    Arc {
        center: [f64; 2],
        radius: f64,
        start_deg: f64,
        end_deg: f64,
        ccw: bool,
    },
    Ellipse {
        center: [f64; 2],
        major: [f64; 2],
        ratio: f64,
        start_deg: f64,
        end_deg: f64,
        ccw: bool,
    },
    Spline {
        control: Vec<[f64; 2]>,
        fit: Vec<[f64; 2]>,
    },
}

/// HATCH 实体。
#[derive(Debug, Clone, Default)]
pub struct HatchEnt {
    /// 70 bit0：1 实心 / 0 图案。
    pub solid: bool,
    pub pattern_name: String,
    /// 组码 53 图案线角度（度）。
    pub pattern_angle_deg: f64,
    /// 组码 41 图案缩放。
    pub pattern_scale: f64,
    /// 图案线间距：定义线 45/46 偏移量的模长（世界单位，未乘缩放）。
    pub pattern_spacing: Option<f64>,
    pub paths: Vec<HatchPath>,
}

/// INSERT（块引用）。
#[derive(Debug, Clone)]
pub struct InsertEnt {
    pub name: String,
    pub pos: [f64; 2],
    pub scale: [f64; 3],
    pub rotation_deg: f64,
    /// MINSERT 阵列（组码 70 列数 / 71 行数 / 44 列距 / 45 行距）。
    pub columns: i32,
    pub rows: i32,
    pub column_spacing: f64,
    pub row_spacing: f64,
    /// 66=1 时随 INSERT 出现的 ATTRIB 实体（坐标已是 WCS）。
    pub attribs: Vec<Entity>,
}

impl Default for InsertEnt {
    fn default() -> Self {
        Self {
            name: String::new(),
            pos: [0.0, 0.0],
            scale: [1.0, 1.0, 1.0],
            rotation_deg: 0.0,
            columns: 1,
            rows: 1,
            column_spacing: 0.0,
            row_spacing: 0.0,
            attribs: Vec::new(),
        }
    }
}

/// 实体几何（只建模渲染用得到的类型）。
#[derive(Debug, Clone)]
pub enum Geom {
    Line {
        p0: [f64; 2],
        p1: [f64; 2],
    },
    Circle {
        center: [f64; 2],
        radius: f64,
    },
    Arc {
        center: [f64; 2],
        radius: f64,
        start_deg: f64,
        end_deg: f64,
    },
    LwPolyline {
        vertices: Vec<Vertex>,
        closed: bool,
        elevation: f64,
        /// 组码 43 恒定线宽（世界单位）。
        const_width: f64,
    },
    Polyline {
        vertices: Vec<Vertex>,
        closed: bool,
        is_3d: bool,
    },
    Text(TextEnt),
    MText(MTextEnt),
    Hatch(HatchEnt),
    Insert(InsertEnt),
    Point {
        p: [f64; 2],
    },
    /// SOLID/TRACE 的四个角点，已按 DXF 的 10/11/13/12 顺序整理。
    Solid {
        points: Vec<[f64; 2]>,
    },
}

impl Geom {
    /// 统计用的类型名。
    pub fn kind(&self) -> &'static str {
        match self {
            Geom::Line { .. } => "LINE",
            Geom::Circle { .. } => "CIRCLE",
            Geom::Arc { .. } => "ARC",
            Geom::LwPolyline { .. } => "LWPOLYLINE",
            Geom::Polyline { .. } => "POLYLINE",
            Geom::Text(_) => "TEXT",
            Geom::MText(_) => "MTEXT",
            Geom::Hatch(_) => "HATCH",
            Geom::Insert(_) => "INSERT",
            Geom::Point { .. } => "POINT",
            Geom::Solid { .. } => "SOLID",
        }
    }
}

/// 一条实体（公共属性 + 几何）。
#[derive(Debug, Clone)]
pub struct Entity {
    pub common: Common,
    pub geom: Geom,
}

/// LAYER 表项。
#[derive(Debug, Clone, Default)]
pub struct Layer {
    pub name: String,
    /// 组码 62；负数表示图层关闭。
    pub color: i32,
    pub linetype: String,
    /// 组码 420 真彩（若有则优先于 62）。
    pub true_color: Option<u32>,
    pub lineweight: Option<i32>,
    pub flags: i32,
}

/// LTYPE 表项。
#[derive(Debug, Clone, Default)]
pub struct Linetype {
    pub name: String,
    pub description: String,
    /// 组码 49 的图案元素（正=实线、负=间隙、0=点），已按出现顺序。
    pub pattern: Vec<f64>,
}

/// BLOCK 定义。
#[derive(Debug, Clone, Default)]
pub struct Block {
    pub name: String,
    pub base: [f64; 2],
    pub flags: i32,
    pub layer: String,
    pub entities: Vec<Entity>,
}

/// 解析期的统计（组码对数量、未知实体分布等）。
#[derive(Debug, Clone, Default)]
pub struct DocStats {
    pub sections: Vec<String>,
    pub pairs: usize,
    pub blocks: usize,
    pub entities: usize,
    /// 未支持/忽略的实体类型计数（DIMENSION、SPLINE、3DFACE…）。
    pub unknown: BTreeMap<String, usize>,
}

/// 整份 DXF 文档。
#[derive(Debug, Clone, Default)]
pub struct Doc {
    /// $ACADVER，如 "AC1032"。
    pub version: Option<String>,
    /// $INSUNITS（0 = 未指定，6 = 米，4 = 毫米…）。
    pub insunits: i32,
    /// $LTSCALE 全局线型比例。
    pub ltscale: Option<f64>,
    /// $EXTMIN（部分导出器写成 ±1e20，解析时过滤）。
    pub extmin: Option<[f64; 2]>,
    pub extmax: Option<[f64; 2]>,
    /// 键为大写名称。
    pub layers: BTreeMap<String, Layer>,
    /// 键为大写名称。
    pub ltypes: BTreeMap<String, Linetype>,
    /// 键为大写名称。
    pub blocks: BTreeMap<String, Block>,
    /// ENTITIES 段的模型空间实体。
    pub entities: Vec<Entity>,
    pub stats: DocStats,
}

impl Doc {
    pub fn layer(&self, name: &str) -> Option<&Layer> {
        self.layers.get(&name.trim().to_ascii_uppercase())
    }

    pub fn linetype(&self, name: &str) -> Option<&Linetype> {
        self.ltypes.get(&name.trim().to_ascii_uppercase())
    }

    pub fn block(&self, name: &str) -> Option<&Block> {
        self.blocks.get(&name.trim().to_ascii_uppercase())
    }

    /// $EXTMIN/$EXTMAX 是否可用（有限且非 ±1e20 哨兵）。
    pub fn header_bounds(&self) -> Option<([f64; 2], [f64; 2])> {
        let (min, max) = (self.extmin?, self.extmax?);
        for p in [min, max] {
            for v in p {
                if !v.is_finite() || v.abs() > 1e18 {
                    return None;
                }
            }
        }
        if max[0] < min[0] || max[1] < min[1] {
            return None;
        }
        Some((min, max))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_spec_maps_aci() {
        assert_eq!(ColorSpec::from_aci(0), ColorSpec::ByBlock);
        assert_eq!(ColorSpec::from_aci(256), ColorSpec::ByLayer);
        assert_eq!(ColorSpec::from_aci(30), ColorSpec::Aci(30));
        assert_eq!(ColorSpec::from_aci(-3), ColorSpec::ByLayer);
    }

    #[test]
    fn names_are_case_insensitive() {
        let mut doc = Doc::default();
        doc.layers.insert(
            "BLUE".into(),
            Layer {
                name: "Blue".into(),
                color: 170,
                ..Layer::default()
            },
        );
        assert_eq!(doc.layer(" blue ").unwrap().color, 170);
        assert!(doc.layer("red").is_none());
    }

    #[test]
    fn header_bounds_rejects_sentinel() {
        let mut doc = Doc::default();
        doc.extmin = Some([-1e20, -1e20]);
        doc.extmax = Some([1e20, 1e20]);
        assert!(doc.header_bounds().is_none());
        doc.extmin = Some([0.0, 0.0]);
        doc.extmax = Some([10.0, 5.0]);
        assert_eq!(doc.header_bounds(), Some(([0.0, 0.0], [10.0, 5.0])));
    }
}
