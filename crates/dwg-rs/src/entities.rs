//! 实体几何解码（阶段四）：LINE / ARC / CIRCLE / LWPOLYLINE。
//!
//! 解码顺序与参考实现一致：先按版本候选布局解析公共实体头，再从当前位置
//! 读取图元字段，最后按记录头给出的 handle 流位置回溯图层句柄。只覆盖
//! 这 4 类图元；其他对象类型仍由 [`crate::objects`] 做分类统计。
//!
//! 坐标约定：[`EntityGeom::geometry`] 是 WCS（默认挤出方向 (0,0,1) 时为恒等
//! 变换），[`EntityGeom::raw_geometry`] 保留 OCS 原始值，便于与参考实现逐项
//! 对比。ARC/CIRCLE 的半径不受 OCS 变换影响，起止角保留在 OCS 平面内。

use std::io;

use crate::bitstream::{invalid, BitReader};
use crate::DwgVersion;
use crate::objectmap::ObjectRef;
use crate::objects::{self, ObjectEntry};
use crate::section::load_section;

pub mod hatch;
pub mod mleader;
pub mod text;

pub use hatch::{FillGeom, FillKind};
pub use text::{ExpandedTexts, TextGeom, TextKind, TextStats};

/// 支持的图元种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntityKind {
    Line,
    Arc,
    Circle,
    LwPolyline,
}

impl EntityKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Line => "LINE",
            Self::Arc => "ARC",
            Self::Circle => "CIRCLE",
            Self::LwPolyline => "LWPOLYLINE",
        }
    }

    fn from_type_code(code: u16) -> Option<Self> {
        match code {
            0x13 => Some(Self::Line),
            0x11 => Some(Self::Arc),
            0x12 => Some(Self::Circle),
            0x4D => Some(Self::LwPolyline),
            _ => None,
        }
    }
}

/// 实体颜色：ACI 索引，或（可同时存在的）真彩色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityColor {
    /// ACI 索引；256=BYLAYER，0=BYBLOCK。
    pub aci: u16,
    /// 真彩色（0xRRGGBB，可能带高位 alpha/flags）。
    pub true_color: Option<u32>,
}

impl EntityColor {
    pub fn is_by_layer(self) -> bool {
        self.true_color.is_none() && self.aci == 256
    }

    pub fn is_by_block(self) -> bool {
        self.true_color.is_none() && self.aci == 0
    }

    pub fn label(self) -> String {
        if self.is_by_layer() {
            "BYLAYER".to_string()
        } else if self.is_by_block() {
            "BYBLOCK".to_string()
        } else if let Some(rgb) = self.true_color {
            format!("#{:06X}", rgb & 0x00FF_FFFF)
        } else {
            format!("ACI {}", self.aci)
        }
    }
}

/// 图元几何。
#[derive(Debug, Clone, PartialEq)]
pub enum Geometry {
    Line {
        start: [f64; 3],
        end: [f64; 3],
    },
    Arc {
        center: [f64; 3],
        radius: f64,
        start_angle: f64,
        end_angle: f64,
    },
    Circle {
        center: [f64; 3],
        radius: f64,
    },
    LwPolyline {
        vertices: Vec<[f64; 2]>,
        bulges: Vec<f64>,
        closed: bool,
        const_width: f64,
        widths: Vec<[f64; 2]>,
        elevation: f64,
    },
}

/// 一条实体的几何结果。
#[derive(Debug, Clone)]
pub struct EntityGeom {
    pub handle: u64,
    /// 所有者句柄：块内实体为 BLOCK_HEADER 句柄，模型空间实体为模型空间块头。
    pub owner: u64,
    pub kind: EntityKind,
    /// 实体空间：0=块内，1=图纸空间，2=模型空间，3=其他（entmode）。
    pub space: u8,
    /// 图层引用（LAYER 对象的句柄）。
    pub layer: u64,
    /// 线型引用（LTYPE 对象的句柄；0=BYLAYER/BYBLOCK）。
    pub ltype: u64,
    /// 实体线型比例。
    pub ltype_scale: f64,
    /// 线宽枚举（0=BYLAYER，其余为 mm 枚举索引）。
    pub lineweight: u16,
    pub color: EntityColor,
    /// 挤出方向（OCS 的法向量）。
    pub extrusion: [f64; 3],
    pub thickness: f64,
    /// WCS 坐标。
    pub geometry: Geometry,
    /// OCS 原始坐标（用于和参考实现逐项对比）。
    pub raw_geometry: Geometry,
}

/// 块参照（INSERT）几何：块头句柄 + 插入变换参数。
#[derive(Debug, Clone)]
pub struct InsertGeom {
    pub handle: u64,
    /// 实体空间：0=块内，2=模型空间（entmode）。
    pub space: u8,
    /// 所有者句柄（块内 INSERT 为父块头）。
    pub owner: u64,
    pub layer: u64,
    pub ltype: u64,
    pub ltype_scale: f64,
    pub lineweight: u16,
    pub color: EntityColor,
    pub position: [f64; 3],
    pub scale: [f64; 3],
    pub rotation: f64,
    pub extrusion: [f64; 3],
    /// 被引用块定义的 BLOCK_HEADER 句柄。
    pub block_header: u64,
    /// INSERT 拥有的属性文字（ATTRIB 对象句柄，按位流顺序）。
    pub attribs: Vec<u64>,
}

/// 解码统计。
#[derive(Debug, Clone, Default)]
pub struct DecodeStats {
    /// 对象图条目总数。
    pub references: usize,
    /// 4 类目标对象数。
    pub targets: usize,
    /// 成功解码数。
    pub decoded: usize,
    /// 目标对象解码失败数。
    pub failed: usize,
    /// 成功解码的 INSERT 数。
    pub inserts: usize,
    /// TEXT/MTEXT 目标对象数。
    pub text_targets: usize,
    /// 成功解码的 TEXT/MTEXT 数。
    pub texts: usize,
    /// TEXT/MTEXT 解码失败数。
    pub text_failed: usize,
    /// HATCH/SOLID/TRACE 目标对象数。
    pub fill_targets: usize,
    /// 成功解码的填充对象数。
    pub fills: usize,
    /// 填充对象解码失败数。
    pub fill_failed: usize,
    /// ATTRIB 对象数。
    pub attribs: usize,
    /// DIMENSION 目标对象数。
    pub dimension_targets: usize,
    /// 成功解出匿名块的 DIMENSION 数。
    pub dimensions: usize,
    /// DIMENSION 匿名块解码失败数。
    pub dimension_failed: usize,
    /// MULTILEADER 目标对象数。
    pub mleader_targets: usize,
    /// 解出文字的 MULTILEADER 数。
    pub mleaders: usize,
    /// MULTILEADER 解码失败数。
    pub mleader_failed: usize,
    /// VIEWPORT 目标对象数。
    pub viewport_targets: usize,
    /// 成功解码的 VIEWPORT 数。
    pub viewports: usize,
    /// VIEWPORT 解码失败数。
    pub viewport_failed: usize,
}

/// 一次解码得到的实体与块参照。
#[derive(Debug, Clone, Default)]
pub struct SceneData {
    pub entities: Vec<EntityGeom>,
    pub inserts: Vec<InsertGeom>,
    pub layers: std::collections::HashMap<u64, crate::layers::LayerColor>,
    /// TEXT / MTEXT 文本对象（块内文本的 space 为 0，owner 为块头句柄）。
    pub texts: Vec<TextGeom>,
    /// DIMENSION 对象；标注几何（尺寸线/界线/箭头）在它引用的匿名块
    /// （`*D*`）里，展开阶段按父变换展开该块，见 [`DimensionGeom`]。
    pub dimensions: Vec<DimensionGeom>,
    /// HATCH / SOLID / TRACE 填充对象（块内填充 space 为 0）。
    pub fills: Vec<FillGeom>,
    /// 图纸空间视口（VIEWPORT 实体）：展开布局时按它把模型空间内容映射到图纸空间。
    pub viewports: Vec<ViewportGeom>,
    pub stats: DecodeStats,
}

/// 解码 DWG 中全部支持的实体。
pub fn decode_entities(data: &[u8]) -> io::Result<Vec<EntityGeom>> {
    Ok(decode_entities_with_stats(data)?.0)
}

/// 解码并返回统计（扫描目标数/失败数）。
pub fn decode_entities_with_stats(data: &[u8]) -> io::Result<(Vec<EntityGeom>, DecodeStats)> {
    let scene = decode_scene(data)?;
    Ok((scene.entities, scene.stats))
}

/// 图纸码页编号：文件头 0x13 处两字节小端（参考实现 container.ReadCodepage）。
/// 文件过短时按 30（ANSI_1252）兜底。
pub fn drawing_codepage(data: &[u8]) -> u16 {
    if data.len() < 0x15 {
        return 30;
    }
    u16::from_le_bytes([data[0x13], data[0x14]])
}

/// 解码全部 4 类实体与 INSERT 块参照（阶段六块展开用）。
pub fn decode_scene(data: &[u8]) -> io::Result<SceneData> {
    Ok(decode_scene_parts(data)?.0)
}

/// 同 [`decode_scene`]，但把解码过程中已装配好的对象表一并返回。
///
/// 对象段（`AcDb:AcDbObjects`）解压与对象头扫描是大图解码的主要开销之一
/// （D 图 27.8ms + 2.0ms）。`Scene::decode` 还需要同一张对象表解析线型，
/// 复用它可以避免把整段压缩数据解压、扫描第二遍。
pub fn decode_scene_parts(
    data: &[u8],
) -> io::Result<(SceneData, Vec<u8>, Vec<crate::objects::ObjectEntry>)> {
    let info = crate::inspect_bytes(data)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    let r2010_plus = info.version.is_r2010_plus();
    // 图纸码页（文件头 0x13 两字节，参考实现 container.ReadCodepage 同一位置）：
    // R2000/R2004 的内联 TV 文本按它解码（39/31 = GBK）。
    let codepage = drawing_codepage(data);
    let handles = load_section(data, "AcDb:Handles")?;
    let references: Vec<ObjectRef> = crate::objectmap::parse_object_map(&handles)?;
    let objects_data = load_section(data, crate::OBJECTS_SECTION)?;
    let scan = objects::scan_objects(&objects_data, &references, r2010_plus)?;
    let layers = crate::layers::parse_layers(&objects_data, &scan.entries, info.version);
    let class_names = load_class_names(data, info.version);

    let mut stats = DecodeStats {
        references: references.len(),
        ..DecodeStats::default()
    };
    let mut entities = Vec::new();
    let mut inserts = Vec::new();
    let mut texts = Vec::new();
    let mut dimensions = Vec::new();
    let mut fills = Vec::new();
    let mut viewports = Vec::new();
    for entry in &scan.entries {
        let fill_kind = match entry.type_code {
            hatch::HATCH_TYPE => Some(hatch::FillKind::Hatch),
            hatch::SOLID_TYPE => Some(hatch::FillKind::Solid),
            hatch::TRACE_TYPE => Some(hatch::FillKind::Trace),
            _ => None,
        };
        if let Some(kind) = fill_kind {
            stats.fill_targets += 1;
            let decoded = if kind == hatch::FillKind::Hatch {
                hatch::decode_hatch_entry(&objects_data, entry, r2010_plus, info.version)
            } else {
                hatch::decode_solid_entry(&objects_data, entry, r2010_plus, info.version, kind)
            };
            match decoded {
                Ok(fill) => {
                    fills.push(fill);
                    stats.fills += 1;
                }
                Err(_) => stats.fill_failed += 1,
            }
            continue;
        }
        if entry.type_code == text::TEXT_TYPE
            || entry.type_code == text::MTEXT_TYPE
            || entry.type_code == text::ATTRIB_TYPE
        {
            let kind = if entry.type_code == text::MTEXT_TYPE {
                text::TextKind::MText
            } else {
                text::TextKind::Text
            };
            stats.text_targets += 1;
            match text::decode_text_entry(
                &objects_data,
                entry,
                r2010_plus,
                info.version,
                kind,
                codepage,
            ) {
                Ok(geom) => {
                    if geom.attrib {
                        stats.attribs += 1;
                    }
                    texts.push(geom);
                    stats.texts += 1;
                }
                Err(_) => stats.text_failed += 1,
            }
            continue;
        }
        if is_multileader_type(entry.type_code, &class_names) {
            stats.mleader_targets += 1;
            match mleader::decode_text_entry(
                &objects_data,
                entry,
                r2010_plus,
                info.version,
                codepage,
            ) {
                Ok(Some(found)) => {
                    texts.push(TextGeom {
                        handle: entry.handle,
                        owner: found.owner,
                        space: found.space,
                        layer: found.layer,
                        color: found.color,
                        kind: text::TextKind::Text,
                        position: found.position,
                        height: found.height,
                        rotation: 0.0,
                        rect_width: 0.0,
                        align_point: None,
                        h_align: 0,
                        v_align: 0,
                        attachment: 0,
                        // 参考实现：MULTILEADER 文本宽度写 0，不做估算。
                        width_factor: 0.0,
                        text: found.text,
                        raw_text: String::new(),
                        attrib: false,
                    });
                    stats.texts += 1;
                    stats.mleaders += 1;
                }
                Ok(None) => {}
                Err(_) => stats.mleader_failed += 1,
            }
            continue;
        }
        // DIMENSION 的标注图形（尺寸线/界线/箭头/文字）存在匿名块（`*D*`）里；
        // 这里解出匿名块句柄与所属块/图层等公共字段，展开阶段再按父变换展开
        // 该块（与参考实现一致）。
        if is_dimension_type(entry.type_code) {
            stats.dimension_targets += 1;
            match decode_dimension_entry(&objects_data, entry, r2010_plus, info.version) {
                Ok(dimension) => {
                    dimensions.push(dimension);
                    stats.dimensions += 1;
                }
                Err(_) => stats.dimension_failed += 1,
            }
            continue;
        }
        if entry.type_code == VIEWPORT_TYPE {
            stats.viewport_targets += 1;
            match decode_viewport_entry(&objects_data, entry, r2010_plus, info.version) {
                Ok(viewport) => {
                    viewports.push(viewport);
                    stats.viewports += 1;
                }
                Err(_) => stats.viewport_failed += 1,
            }
            continue;
        }
        if entry.type_code == 0x07 {
            match decode_insert_entry(&objects_data, entry, r2010_plus, info.version) {
                Ok(insert) => {
                    inserts.push(insert);
                    stats.inserts += 1;
                }
                Err(_) => stats.failed += 1,
            }
            continue;
        }
        let Some(kind) = EntityKind::from_type_code(entry.type_code) else {
            continue;
        };
        stats.targets += 1;
        match decode_entry(&objects_data, entry, kind, r2010_plus, info.version) {
            Ok(entity) => {
                entities.push(entity);
                stats.decoded += 1;
            }
            Err(_) => stats.failed += 1,
        }
    }
    mark_dimension_frames(&mut dimensions, &entities, &inserts);
    let scene = SceneData { entities, inserts, layers, texts, dimensions, fills, viewports, stats };
    Ok((scene, objects_data, scan.entries))
}

/// 读 `AcDb:Classes` 类名表：动态类型码（>=500）的名称只能从这里取。
fn load_class_names(data: &[u8], version: DwgVersion) -> std::collections::HashMap<u16, String> {
    let mut names = std::collections::HashMap::new();
    let Ok(class_data) = load_section(data, "AcDb:Classes") else {
        return names;
    };
    let Ok(list) = crate::classes::parse_classes(&class_data, version) else {
        return names;
    };
    for entry in list {
        if let Some(name) = entry.name {
            names.insert(entry.class_number, name);
        }
    }
    names
}

/// MULTILEADER 是动态类（类名 MULTILEADER / ACDBMULTILEADER），没有固定类型码。
fn is_multileader_type(type_code: u16, class_names: &std::collections::HashMap<u16, String>) -> bool {
    if type_code < 500 {
        return false;
    }
    class_names
        .get(&type_code)
        .map(|name| {
            let name = name.to_ascii_uppercase();
            name == "MULTILEADER" || name == "ACDBMULTILEADER"
        })
        .unwrap_or(false)
}

/// 按对象记录头解码单个实体。
fn decode_entry(
    objects_data: &[u8],
    entry: &ObjectEntry,
    kind: EntityKind,
    r2010_plus: bool,
    version: DwgVersion,
) -> io::Result<EntityGeom> {
    let record = parse_record(objects_data, entry, r2010_plus)
        .ok_or_else(|| invalid(format!("对象记录越界（handle {}）", entry.handle)))?;
    let mut last_error = invalid(format!("没有匹配的实体头布局（handle {}）", entry.handle));
    for layout in layouts_for(version) {
        match try_layout(&record, entry, kind, layout) {
            Ok(entity) => return Ok(entity),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// 按对象记录头解码一个 INSERT（块参照）。
fn decode_insert_entry(
    objects_data: &[u8],
    entry: &ObjectEntry,
    r2010_plus: bool,
    version: DwgVersion,
) -> io::Result<InsertGeom> {
    let record = parse_record(objects_data, entry, r2010_plus)
        .ok_or_else(|| invalid(format!("INSERT 记录越界（handle {}）", entry.handle)))?;
    let mut last_error = invalid(format!("没有匹配的 INSERT 头布局（handle {}）", entry.handle));
    for layout in layouts_for(version) {
        match try_insert_layout(&record, entry, version, layout) {
            Ok(insert) => return Ok(insert),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// VIEWPORT 固定类型码。
pub const VIEWPORT_TYPE: u16 = 0x22;

/// 一个图纸空间视口（VIEWPORT 实体）的解码结果。
///
/// 字段顺序按参考实现（libredwg `dwg.spec` 的 `DWG_ENTITY (VIEWPORT)`，
/// R13 之后的非 DXF 分支）：
/// `center/width/height` → `view_target/view_direction/view_twist/view_size/
/// lens_length/front_z/back_z` →（R2004 及以前）`snap_angle/view_center/
/// snap_base`，（R2007 及以后）只有 `view_center` → `snap_unit/grid_unit/
/// circle_zoom` →（R2007+ 的 `grid_major`）→ R2000b 的 `num_frozen_layers/
/// status_flag/style_sheet/render_mode/UCS*` →（R2004+）`shade_plot`。
/// 之后直接跳到句柄流读公共句柄，R2007+ 多出来的灯光/背景字段不用读。
#[derive(Debug, Clone, Copy)]
pub struct ViewportGeom {
    pub handle: u64,
    pub owner: u64,
    /// 视口所在空间：0=块内，1=图纸空间，2=模型空间。
    pub space: u8,
    pub layer: u64,
    pub ltype: u64,
    pub ltype_scale: f64,
    pub lineweight: u16,
    pub color: EntityColor,
    /// 视口在图纸空间里的中心点。
    pub center: [f64; 2],
    pub width: f64,
    pub height: f64,
    pub view_target: [f64; 3],
    pub view_direction: [f64; 3],
    /// 视图扭转角（弧度）：图纸空间里内容相对模型空间逆时针转过的角度。
    pub view_twist: f64,
    /// 视口在模型空间里显示的竖向高度。
    pub view_size: f64,
    pub lens_length: f64,
    pub front_z: f64,
    pub back_z: f64,
    pub snap_angle: f64,
    /// 视口在模型空间里的视图中心（模型坐标）。
    pub view_center: [f64; 2],
    pub snap_base: [f64; 2],
    pub circle_zoom: u16,
    pub status_flag: u32,
    pub render_mode: u8,
    pub ucs_origin: [f64; 3],
    pub ucs_xdir: [f64; 3],
    pub ucs_ydir: [f64; 3],
    pub ucs_elevation: f64,
    pub ucs_ortho_view: u16,
    pub shade_plot: u16,
}

/// 按对象记录头解码一个 VIEWPORT（图纸空间视口）。
fn decode_viewport_entry(
    objects_data: &[u8],
    entry: &ObjectEntry,
    r2010_plus: bool,
    version: DwgVersion,
) -> io::Result<ViewportGeom> {
    let record = parse_record(objects_data, entry, r2010_plus)
        .ok_or_else(|| invalid(format!("VIEWPORT 记录越界（handle {}）", entry.handle)))?;
    let mut last_error = invalid(format!("没有匹配的 VIEWPORT 头布局（handle {}）", entry.handle));
    // R2004 及以前带 SNAPANG，R2007 及以后（AC1020 起）没有；参考实现用
    // `dwg_version != 0x1a` 区分。版本表把边界定在 R2007，另加一次反向尝试，
    // 以个别文件写坏版本位时仍能救回。
    let variants: &[bool] = match version {
        DwgVersion::R13 | DwgVersion::R14 | DwgVersion::R2000 | DwgVersion::R2004 => &[true],
        _ => &[false, true],
    };
    for layout in layouts_for(version) {
        for &snap_angle in variants {
            match try_viewport_layout(&record, entry, version, layout, snap_angle) {
                Ok(viewport) => return Ok(viewport),
                Err(error) => last_error = error,
            }
        }
    }
    Err(last_error)
}

fn try_viewport_layout(
    record: &ObjectRecord,
    entry: &ObjectEntry,
    version: DwgVersion,
    layout: HeadLayout,
    snap_angle: bool,
) -> io::Result<ViewportGeom> {
    let mut reader = BitReader::at_bit(record.body, record.data_start)?;
    let mut head = parse_head(&mut reader, record.data_start, record.data_end, layout)?;
    if head.handle == 0 {
        head.handle = entry.handle;
    }
    if head.handle != entry.handle {
        return Err(invalid(format!(
            "{} 布局 VIEWPORT 句柄 {} != 记录句柄 {}",
            layout.tag, head.handle, entry.handle
        )));
    }
    let pre_2000 = matches!(version, DwgVersion::R13 | DwgVersion::R14);
    let center = reader.read_3bd()?;
    let width = reader.read_bd()?;
    let height = reader.read_bd()?;
    let mut viewport = ViewportGeom {
        handle: head.handle,
        owner: 0,
        space: head.entity_mode.min(255) as u8,
        layer: 0,
        ltype: 0,
        ltype_scale: head.ltype_scale,
        lineweight: head.lineweight,
        color: head.color,
        center: [center[0], center[1]],
        width,
        height,
        view_target: [0.0; 3],
        view_direction: [0.0, 0.0, 1.0],
        view_twist: 0.0,
        view_size: 0.0,
        lens_length: 0.0,
        front_z: 0.0,
        back_z: 0.0,
        snap_angle: 0.0,
        view_center: [0.0; 2],
        snap_base: [0.0; 2],
        circle_zoom: 0,
        status_flag: 0,
        render_mode: 0,
        ucs_origin: [0.0; 3],
        ucs_xdir: [1.0, 0.0, 0.0],
        ucs_ydir: [0.0, 1.0, 0.0],
        ucs_elevation: 0.0,
        ucs_ortho_view: 0,
        shade_plot: 0,
    };
    if !pre_2000 {
        viewport.view_target = reader.read_3bd()?;
        viewport.view_direction = reader.read_3bd()?;
        viewport.view_twist = reader.read_bd()?;
        viewport.view_size = reader.read_bd()?;
        viewport.lens_length = reader.read_bd()?;
        viewport.front_z = reader.read_bd()?;
        viewport.back_z = reader.read_bd()?;
        if snap_angle {
            viewport.snap_angle = reader.read_bd()?;
            viewport.view_center = [reader.read_rd()?, reader.read_rd()?];
            viewport.snap_base = [reader.read_rd()?, reader.read_rd()?];
        } else {
            viewport.view_center = [reader.read_rd()?, reader.read_rd()?];
        }
        let _snap_unit = [reader.read_rd()?, reader.read_rd()?];
        let _grid_unit = [reader.read_rd()?, reader.read_rd()?];
        viewport.circle_zoom = reader.read_bs()?;
        if matches!(
            version,
            DwgVersion::R2007 | DwgVersion::R2010 | DwgVersion::R2013 | DwgVersion::R2018
        ) {
            let _grid_major = reader.read_bs()?;
        }
        let num_frozen = reader.read_bl()?;
        if num_frozen > 1 << 16 {
            return Err(invalid("VIEWPORT 冻结图层数异常"));
        }
        viewport.status_flag = reader.read_bl()?;
        let _style_sheet = reader.read_tv().unwrap_or_default();
        viewport.render_mode = reader.read_rc()?;
        let _ucs_at_origin = reader.read_bit()?;
        let _ucsvp = reader.read_bit()?;
        viewport.ucs_origin = reader.read_3bd()?;
        viewport.ucs_xdir = reader.read_3bd()?;
        viewport.ucs_ydir = reader.read_3bd()?;
        viewport.ucs_elevation = reader.read_bd()?;
        viewport.ucs_ortho_view = reader.read_bs()?;
        if !matches!(version, DwgVersion::R2000) {
            viewport.shade_plot = reader.read_bs()?;
        }
    }
    if !(viewport.width.is_finite()
        && viewport.height.is_finite()
        && viewport.view_size.is_finite()
        && viewport.width.abs() < 1e12
        && viewport.height.abs() < 1e12)
    {
        return Err(invalid("VIEWPORT 尺寸字段异常"));
    }
    let (owner, layer, ltype) = read_common_handles(&mut reader, &head, head.handle)?;
    viewport.owner = owner;
    viewport.layer = layer;
    viewport.ltype = ltype;
    Ok(viewport)
}


/// DIMENSION 固定类型码（0x14..=0x1A）。
///
/// 注意 0x0A 是 VERTEX_2D，不是 DIMENSION；早期按 0x0A 门控属于误判。
pub const DIMENSION_TYPES: [u16; 7] = [0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A];

/// 是否为 DIMENSION 类实体（动态类名以 DIMENSION 结尾的情况另行处理）。
pub fn is_dimension_type(type_code: u16) -> bool {
    DIMENSION_TYPES.contains(&type_code)
}

/// DIMENSION 的标注类型（固定类型码 0x14..=0x1A，与参考实现 typecode 表一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DimensionKind {
    /// 0x14 DIM_ORDINATE（坐标标注）
    Ordinate,
    /// 0x15 DIM_LINEAR（线性）
    Linear,
    /// 0x16 DIM_ALIGNED（对齐）
    Aligned,
    /// 0x17 DIM_ANG3PT（三点角度）
    Ang3Pt,
    /// 0x18 DIM_ANG2LN（两线角度）
    Ang2Ln,
    /// 0x19 DIM_RADIUS（半径）
    Radius,
    /// 0x1A DIM_DIAMETER（直径）
    Diameter,
}

impl DimensionKind {
    /// 类型数量（统计数组长度）。
    pub const COUNT: usize = 7;

    pub fn from_type_code(code: u16) -> Option<Self> {
        Some(match code {
            0x14 => Self::Ordinate,
            0x15 => Self::Linear,
            0x16 => Self::Aligned,
            0x17 => Self::Ang3Pt,
            0x18 => Self::Ang2Ln,
            0x19 => Self::Radius,
            0x1A => Self::Diameter,
            _ => return None,
        })
    }

    pub const fn index(self) -> usize {
        match self {
            Self::Ordinate => 0,
            Self::Linear => 1,
            Self::Aligned => 2,
            Self::Ang3Pt => 3,
            Self::Ang2Ln => 4,
            Self::Radius => 5,
            Self::Diameter => 6,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ordinate => "ORDINATE",
            Self::Linear => "LINEAR",
            Self::Aligned => "ALIGNED",
            Self::Ang3Pt => "ANG3PT",
            Self::Ang2Ln => "ANG2LN",
            Self::Radius => "RADIUS",
            Self::Diameter => "DIAMETER",
        }
    }
}

/// 一条 DIMENSION（解码结果，未展开）。
///
/// 标注图形本身不在 DIMENSION 记录里，而是由 CAD 保存时算好放在匿名块
/// （`*D*`）中：尺寸线、尺寸界线、箭头（INSERT 或 SOLID）、标注文字都在块内，
/// 且几何已是**世界坐标**。因此这里只解公共字段 + 匿名块句柄，展开阶段把该块
/// 当作普通块定义按父变换展开即可（模型空间恒等；块内维度随 INSERT 变换）。
#[derive(Debug, Clone)]
pub struct DimensionGeom {
    pub handle: u64,
    /// 所有者句柄：块内维度为 BLOCK_HEADER 句柄，模型空间维度为模型空间块头。
    pub owner: u64,
    /// 维度空间：0=块内，2=模型空间（entmode）。
    pub space: u8,
    pub layer: u64,
    pub ltype: u64,
    pub ltype_scale: f64,
    pub lineweight: u16,
    pub color: EntityColor,
    pub kind: DimensionKind,
    /// 匿名块（`*D*`）块头句柄；0 表示没有（罕见，展开时跳过）。
    pub block_header: u64,
    /// 匿名块几何是否已经写在**父空间**坐标系里（少数转换工具产物如此，
    /// 如 AC-02-M_t8.dwg：匿名块文字 = 主体文字中点 + 所属 INSERT 平移）。
    ///
    /// 正常 DWG 里块内维度的匿名块坐标是所属块的局部坐标，展开时叠加该块的
    /// INSERT 变换即可；为 `true` 时再叠加一次会整体多平移一个插入点，所以
    /// 展开时改用父变换（见 [`mark_dimension_frames`] 的判定口径）。
    pub parent_space: bool,
}

/// 判定每条块内维度的匿名块坐标系（见 [`DimensionGeom::parent_space`]）。
///
/// 判据只用两块包围盒的重叠面积：标注总是画在它所测量的图形附近，因此
/// 「匿名块 bbox 与所属块内容 bbox」在**局部系**下重叠更多 ⇒ 局部坐标；
/// 在**父系**下（把内容按所属块 INSERT 变换一次）重叠更多 ⇒ 父空间坐标。
/// 两者都不重叠时保持 DWG 语义（局部坐标），宁可不动也不误判。
fn mark_dimension_frames(
    dimensions: &mut [DimensionGeom],
    entities: &[EntityGeom],
    inserts: &[InsertGeom],
) {
    use std::collections::HashMap;

    if !dimensions
        .iter()
        .any(|dimension| dimension.owner != 0 && dimension.block_header != 0)
    {
        return;
    }
    let mut by_owner: HashMap<u64, Vec<usize>> = HashMap::new();
    for (index, entity) in entities.iter().enumerate() {
        by_owner.entry(entity.owner).or_default().push(index);
    }
    // 所属块在父空间里的放置：块内维度同一 owner 只会有一个实际被插入的位置
    // 参与判定（多实例时取第一个，各实例的 scale/rotation 相同）。
    let mut placement: HashMap<u64, [f64; 4]> = HashMap::new();
    let mut cache: HashMap<u64, [f64; 4]> = HashMap::new();
    for dimension in dimensions.iter_mut() {
        if dimension.owner == 0 || dimension.block_header == 0 {
            continue;
        }
        let Some(anon) = block_bounds(&by_owner, entities, dimension.block_header, &mut cache) else {
            continue;
        };
        let Some(content) = block_bounds(&by_owner, entities, dimension.owner, &mut cache) else {
            continue;
        };
        let parent_content = match placement.get(&dimension.owner) {
            Some(bounds) => *bounds,
            None => {
                let mut bounds = content;
                if let Some(insert) = inserts
                    .iter()
                    .find(|insert| insert.block_header == dimension.owner)
                {
                    bounds = transform_bounds(content, insert);
                }
                placement.insert(dimension.owner, bounds);
                bounds
            }
        };
        dimension.parent_space =
            overlap_area(anon, parent_content) > overlap_area(anon, content);
    }
}

/// 一组实体（同 owner）的包围盒：`(min_x, min_y, max_x, max_y)`。
fn block_bounds(
    by_owner: &std::collections::HashMap<u64, Vec<usize>>,
    entities: &[EntityGeom],
    block: u64,
    cache: &mut std::collections::HashMap<u64, [f64; 4]>,
) -> Option<[f64; 4]> {
    if let Some(bounds) = cache.get(&block) {
        return Some(*bounds);
    }
    let indices = by_owner.get(&block)?;
    let subset: Vec<EntityGeom> = indices.iter().map(|&index| entities[index].clone()).collect();
    let strokes = crate::tess::tessellate(&subset, crate::tess::TessOptions::default());
    let (mut min_x, mut min_y) = (f64::MAX, f64::MAX);
    let (mut max_x, mut max_y) = (f64::MIN, f64::MIN);
    for stroke in &strokes {
        let (x0, y0) = (f64::from(stroke.x0), f64::from(stroke.y0));
        let (x1, y1) = (f64::from(stroke.x1), f64::from(stroke.y1));
        min_x = min_x.min(x0).min(x1);
        min_y = min_y.min(y0).min(y1);
        max_x = max_x.max(x0).max(x1);
        max_y = max_y.max(y0).max(y1);
    }
    let bounds = [min_x, min_y, max_x, max_y];
    cache.insert(block, bounds);
    Some(bounds)
}

/// 把一个包围盒按 INSERT 的缩放/旋转/平移变换，再取轴对齐包围盒。
fn transform_bounds(bounds: [f64; 4], insert: &InsertGeom) -> [f64; 4] {
    let (cos, sin) = (insert.rotation.cos(), insert.rotation.sin());
    let (sx, sy) = (insert.scale[0], insert.scale[1]);
    let (tx, ty) = (insert.position[0], insert.position[1]);
    let (mut min_x, mut min_y) = (f64::MAX, f64::MAX);
    let (mut max_x, mut max_y) = (f64::MIN, f64::MIN);
    for (x, y) in [
        (bounds[0], bounds[1]),
        (bounds[2], bounds[1]),
        (bounds[0], bounds[3]),
        (bounds[2], bounds[3]),
    ] {
        let px = x * sx * cos - y * sy * sin + tx;
        let py = x * sx * sin + y * sy * cos + ty;
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    [min_x, min_y, max_x, max_y]
}

/// 两个轴对齐包围盒的重叠面积（不重叠为 0）。
fn overlap_area(a: [f64; 4], b: [f64; 4]) -> f64 {
    let width = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let height = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    width * height
}

/// DIMENSION 记录：`SetBitPos(ObjSizeBit)` → 公共句柄 → DIMSTYLE 句柄 →
/// 匿名块句柄（与参考实现 DecodeDimension 的句柄流顺序一致）。
///
/// 只读句柄流，不解析实体主体的几何字段：主体的类型专属布局（线性/角度/
/// 半径/直径…）在 R2004/R2010 下有 8~13 种候选，参考实现靠启发式评分选取。
/// 标注图形既然全在匿名块里，就不必冒误读变体的风险。
fn decode_dimension_entry(
    objects_data: &[u8],
    entry: &ObjectEntry,
    r2010_plus: bool,
    version: DwgVersion,
) -> io::Result<DimensionGeom> {
    let kind = DimensionKind::from_type_code(entry.type_code)
        .ok_or_else(|| invalid(format!("不是 DIMENSION 类型码 {}", entry.type_code)))?;
    let record = parse_record(objects_data, entry, r2010_plus)
        .ok_or_else(|| invalid(format!("DIMENSION 记录越界（handle {}）", entry.handle)))?;
    let mut last_error = invalid(format!("没有匹配的 DIMENSION 头布局（handle {}）", entry.handle));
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
            last_error = invalid("DIMENSION 句柄不匹配");
            continue;
        }
        let (owner, layer, ltype) = match read_common_handles(&mut reader, &head, head.handle) {
            Ok(handles) => handles,
            Err(error) => {
                last_error = error;
                continue;
            }
        };
        // 句柄流顺序：公共句柄 → DIMSTYLE → 匿名块。
        if read_handle_reference(&mut reader, head.handle).is_err() {
            last_error = invalid("DIMENSION dimstyle 句柄缺失");
            continue;
        }
        let block_header = match read_handle_reference(&mut reader, head.handle) {
            Ok(handle) => handle,
            Err(error) => {
                last_error = error;
                continue;
            }
        };
        return Ok(DimensionGeom {
            handle: head.handle,
            owner,
            space: head.entity_mode.min(u16::from(u8::MAX)) as u8,
            layer,
            ltype,
            ltype_scale: head.ltype_scale,
            lineweight: head.lineweight,
            color: head.color,
            kind,
            block_header,
            parent_space: false,
        });
    }
    Err(last_error)
}

fn try_insert_layout(
    record: &ObjectRecord,
    entry: &ObjectEntry,
    version: DwgVersion,
    layout: HeadLayout,
) -> io::Result<InsertGeom> {
    let mut reader = BitReader::at_bit(record.body, record.data_start)?;
    let mut head = parse_head(&mut reader, record.data_start, record.data_end, layout)?;
    if head.handle == 0 {
        head.handle = entry.handle;
    }
    if head.handle != entry.handle {
        return Err(invalid(format!(
            "{} 布局 INSERT 句柄 {} != 记录句柄 {}",
            layout.tag, head.handle, entry.handle
        )));
    }
    let r13r14 = matches!(version, DwgVersion::R13 | DwgVersion::R14);
    let position = reader.read_3bd()?;
    let (sx, sy, sz) = if r13r14 {
        (reader.read_bd()?, reader.read_bd()?, reader.read_bd()?)
    } else {
        let flags = reader.read_bb()?;
        match flags {
            0x03 => (1.0, 1.0, 1.0),
            0x01 => (1.0, reader.read_dd(1.0)?, reader.read_dd(1.0)?),
            0x02 => {
                let sx = reader.read_rd()?;
                (sx, sx, sx)
            }
            _ => {
                let sx = reader.read_rd()?;
                (sx, reader.read_dd(sx)?, reader.read_dd(sx)?)
            }
        }
    };
    let rotation = reader.read_bd()?;
    let extrusion = reader.read_3bd()?;
    let has_attribs = reader.read_bit()?;
    let owned = if has_attribs == 1 && !r13r14 && version != DwgVersion::R2000 {
        reader.read_bl()?
    } else {
        0
    };
    let (owner, layer, ltype, block_header, attribs) = decode_insert_handles(
        &mut reader,
        &head,
        head.handle,
        has_attribs == 1,
        owned,
        version,
    )?;
    Ok(InsertGeom {
        handle: head.handle,
        space: head.entity_mode.min(255) as u8,
        owner,
        layer,
        ltype,
        ltype_scale: head.ltype_scale,
        lineweight: head.lineweight,
        color: head.color,
        position,
        scale: [sx, sy, sz],
        rotation,
        extrusion,
        block_header,
        attribs,
    })
}

pub(crate) struct ObjectRecord<'a> {
    pub(crate) body: &'a [u8],
    pub(crate) data_start: u64,
    pub(crate) data_end: u64,
}

pub(crate) fn parse_record<'a>(
    objects_data: &'a [u8],
    entry: &ObjectEntry,
    r2010_plus: bool,
) -> Option<ObjectRecord<'a>> {
    let offset = entry.offset as usize;
    let data = objects_data.get(offset..)?;
    let mut reader = BitReader::new(data);
    let size = reader.read_ms().ok()?;
    if size == 0 {
        return None;
    }
    let body_start = reader.byte_pos();
    let body_bit = reader.sub() as u64;
    let mut field_bits = 0u64;
    if r2010_plus {
        let field_start = reader.bit_pos();
        let _ = reader.read_umc().ok()?;
        field_bits = reader.bit_pos() - field_start;
    }
    let body_bits = (size as u64) * 8 + field_bits;
    let body_end = body_start.checked_add(((body_bits + 7) / 8) as usize)?;
    let body = data.get(body_start..body_end)?;

    let mut body_reader = BitReader::at_bit(body, body_bit).ok()?;
    let hss = if r2010_plus {
        body_reader.read_umc().ok()? as u64
    } else {
        0
    };
    let type_code = if r2010_plus {
        let code = body_reader.read_ot().ok()?;
        if code == 0 {
            return None;
        }
        code
    } else {
        let code = body_reader.read_bs().ok()?;
        if code != 0 {
            code
        } else {
            let mut retry = BitReader::at_bit(body, body_bit).ok()?;
            retry.read_umc().ok()?;
            retry.read_ot().ok()?
        }
    };
    let _ = type_code;
    let data_start = body_reader.bit_pos();
    let data_end = body_bit
        .checked_add(field_bits)?
        .checked_add((size as u64) * 8)?
        .checked_sub(hss)?;
    Some(ObjectRecord {
        body,
        data_start,
        data_end,
    })
}

#[derive(Clone, Copy)]
struct HeadLayout {
    tag: &'static str,
    obj_size_in_stream: bool,
    picture_rl: bool,
    material_flags: bool,
    shadow_flags: bool,
    visual_styles: bool,
    ds_binary: bool,
    line_weight: bool,
    no_links_bit: bool,
}

fn layouts_for(version: DwgVersion) -> Vec<HeadLayout> {
    let with_lw = |tag, addr: i32| HeadLayout {
        tag,
        obj_size_in_stream: true,
        picture_rl: true,
        material_flags: false,
        shadow_flags: false,
        visual_styles: false,
        ds_binary: false,
        line_weight: addr >= 0,
        no_links_bit: false,
    };
    match version {
        DwgVersion::R2004 => vec![
            with_lw("R2004+LW", 1),
            with_lw("R2004-noObjSize+LW", 1),
            with_lw("R2004", 0),
        ],
        DwgVersion::R2000 | DwgVersion::R13 | DwgVersion::R14 => vec![
            HeadLayout {
                tag: "R2000+LW",
                obj_size_in_stream: true,
                picture_rl: true,
                material_flags: false,
                shadow_flags: false,
                visual_styles: false,
                ds_binary: false,
                line_weight: true,
                no_links_bit: true,
            },
            HeadLayout {
                tag: "R2000",
                obj_size_in_stream: true,
                picture_rl: true,
                material_flags: false,
                shadow_flags: false,
                visual_styles: false,
                ds_binary: false,
                line_weight: false,
                no_links_bit: true,
            },
        ],
        DwgVersion::R2007 => vec![HeadLayout {
            tag: "R2007",
            obj_size_in_stream: true,
            picture_rl: true,
            material_flags: true,
            shadow_flags: true,
            visual_styles: false,
            ds_binary: false,
            line_weight: true,
            no_links_bit: false,
        }],
        _ => vec![
            HeadLayout {
                tag: "R2010",
                obj_size_in_stream: false,
                picture_rl: false,
                material_flags: true,
                shadow_flags: true,
                visual_styles: true,
                ds_binary: false,
                line_weight: true,
                no_links_bit: false,
            },
            HeadLayout {
                tag: "R2013",
                obj_size_in_stream: false,
                picture_rl: false,
                material_flags: true,
                shadow_flags: true,
                visual_styles: true,
                ds_binary: true,
                line_weight: true,
                no_links_bit: false,
            },
        ],
    }
}

struct Head {
    handle: u64,
    color: EntityColor,
    entity_mode: u16,
    reactors: u32,
    xdic_missing: bool,
    handle_stream_bit: u64,
    ltype_scale: f64,
    ltype_flags: u16,
    lineweight: u16,
}

fn parse_head(
    reader: &mut BitReader,
    base: u64,
    data_end: u64,
    layout: HeadLayout,
) -> io::Result<Head> {
    let mut handle_stream_bit = data_end;
    if layout.obj_size_in_stream {
        let value = reader.read_rl()? as u64;
        if value > data_end.saturating_sub(base) {
            return Err(invalid(format!(
                "{} 布局的 objSize={value} 超出数据区",
                layout.tag
            )));
        }
        handle_stream_bit = value;
    }
    let mut handle = reader.read_h()?.value;
    if handle == 0 {
        handle = 0;
    }

    // EED 链：BS 长度，0 结束；每项 H + RCS(size 字节)。
    loop {
        let size = reader.read_bs()? as usize;
        if size == 0 {
            break;
        }
        reader.read_h()?;
        reader.read_rcs(size)?;
    }

    let picture = reader.read_bit()?;
    if picture == 1 {
        let size = if layout.picture_rl {
            reader.read_rl()? as u64
        } else {
            reader.read_bll()?
        };
        // 预览图形长度按「字节」计（参考实现的 RCS 语义）：占 size*8 位。
        // 该字段此前按位处理，带预览的多重引线（MULTILEADER）等实体会把
        // 预览字节误当头部字段，导致图元主体错位。
        let preview_bits = size.saturating_mul(8);
        if preview_bits > reader.remaining_bits() {
            return Err(invalid("图形图像大小异常"));
        }
        reader.skip_bits(preview_bits)?;
    }

    let entity_mode = reader.read_bb()? as u16;
    let reactors = reader.read_bl()?;
    if reactors > 1 << 20 {
        return Err(invalid("reactor 数量异常"));
    }
    let flag = reader.read_bit()?;
    let xdic_missing = if layout.no_links_bit {
        false
    } else {
        flag == 1
    };
    if layout.ds_binary {
        reader.read_bit()?;
    }
    let color = parse_color(reader)?;
    let ltype_scale = reader.read_bd()?;
    let ltype_flags = reader.read_bb()? as u16;
    reader.read_bb()?; // plotstyle flags
    if layout.material_flags {
        reader.read_bb()?;
    }
    if layout.shadow_flags {
        reader.read_rc()?;
    }
    if layout.visual_styles {
        reader.read_bit()?;
        reader.read_bit()?;
        reader.read_bit()?;
    }
    reader.read_bs()?; // invisibility
    let lineweight = if layout.line_weight {
        reader.read_rc()? as u16
    } else {
        0
    };

    Ok(Head {
        handle,
        color,
        entity_mode,
        reactors,
        xdic_missing,
        handle_stream_bit,
        ltype_scale,
        ltype_flags,
        lineweight,
    })
}

fn parse_color(reader: &mut BitReader) -> io::Result<EntityColor> {
    let no_links = reader.read_bit()?;
    if no_links != 0 {
        let second = reader.read_bit()?;
        return Ok(EntityColor {
            aci: if second == 1 { 256 } else { 0 },
            true_color: None,
        });
    }
    let mode = reader.read_bit()?;
    if mode == 1 {
        return Ok(EntityColor {
            aci: reader.read_rc()? as u16,
            true_color: None,
        });
    }
    let raw = reader.read_rs()?;
    let aci = raw & 0x01FF;
    if raw & 0x2000 != 0 {
        reader.read_bl()?; // alpha
    }
    let true_color = if raw & 0x4000 == 0 && raw & 0x8000 != 0 {
        Some(reader.read_bl()?)
    } else {
        None
    };
    Ok(EntityColor { aci, true_color })
}

fn read_handle_reference(reader: &mut BitReader, base: u64) -> io::Result<u64> {
    let handle = reader.read_h()?;
    Ok(match handle.code {
        0x06 => base.saturating_add(1),
        0x08 => base.saturating_sub(1).max(0),
        0x0A => base.saturating_add(handle.value),
        0x0C => base.saturating_sub(handle.value),
        _ => handle.value,
    })
}

fn read_common_handles(
    reader: &mut BitReader,
    head: &Head,
    base: u64,
) -> io::Result<(u64, u64, u64)> {
    reader.set_bit_pos(head.handle_stream_bit)?;
    let owner = if head.entity_mode == 0 {
        read_handle_reference(reader, base)?
    } else {
        0
    };
    for _ in 0..head.reactors {
        read_handle_reference(reader, base)?;
    }
    if !head.xdic_missing {
        read_handle_reference(reader, base)?;
    }
    let layer = read_handle_reference(reader, base)?;
    let ltype = if head.ltype_flags == 3 {
        read_handle_reference(reader, base)?
    } else {
        0
    };
    Ok((owner, layer, ltype))
}

fn decode_owner_layer(reader: &mut BitReader, head: &Head, base: u64) -> (u64, u64, u64) {
    let saved = reader.bit_pos();
    let result = read_common_handles(reader, head, base).unwrap_or((0, 0, 0));
    let _ = reader.set_bit_pos(saved);
    result
}

fn decode_insert_handles(
    reader: &mut BitReader,
    head: &Head,
    base: u64,
    has_attribs: bool,
    owned: u32,
    version: DwgVersion,
) -> io::Result<(u64, u64, u64, u64, Vec<u64>)> {
    let (owner, layer, ltype) = read_common_handles(reader, head, base)?;
    let block_header = read_handle_reference(reader, base)?;
    let mut attribs = Vec::new();
    if has_attribs {
        if matches!(version, DwgVersion::R13 | DwgVersion::R14 | DwgVersion::R2000) {
            if let Ok(first) = read_handle_reference(reader, base) {
                if let Ok(last) = read_handle_reference(reader, base) {
                    if first != 0 {
                        attribs.push(first);
                    }
                    if last != 0 && last != first {
                        attribs.push(last);
                    }
                }
            }
        } else {
            for _ in 0..owned.min(4096) {
                match read_handle_reference(reader, base) {
                    Ok(handle) if handle != 0 => attribs.push(handle),
                    _ => break,
                }
            }
        }
    }
    Ok((owner, layer, ltype, block_header, attribs))
}

fn try_layout(
    record: &ObjectRecord,
    entry: &ObjectEntry,
    kind: EntityKind,
    layout: HeadLayout,
) -> io::Result<EntityGeom> {
    let mut reader = BitReader::at_bit(record.body, record.data_start)?;
    let mut head = parse_head(&mut reader, record.data_start, record.data_end, layout)?;
    if head.handle == 0 {
        head.handle = entry.handle;
    }
    if head.handle != entry.handle {
        return Err(invalid(format!(
            "{} 布局句柄 {} != 记录句柄 {}",
            layout.tag, head.handle, entry.handle
        )));
    }
    let geometry_start = reader.bit_pos();
    let mut decoded = decode_geometry(&mut reader, kind, false)?;
    if matches!(kind, EntityKind::Arc) && !arc_angles_sane(&decoded.geometry) {
        reader.set_bit_pos(geometry_start)?;
        if let Ok(retry) = decode_geometry(&mut reader, kind, true) {
            if arc_angles_sane(&retry.geometry) {
                decoded = retry;
            }
        }
    }
    if !geometry_finite(&decoded.geometry) {
        return Err(invalid("几何字段不是有限值"));
    }
    let (owner, layer, ltype) = decode_owner_layer(&mut reader, &head, head.handle);
    let raw_geometry = decoded.geometry;
    let geometry = to_wcs_geometry(&raw_geometry, decoded.extrusion, decoded.thickness);
    Ok(EntityGeom {
        handle: head.handle,
        owner,
        kind,
        space: head.entity_mode.min(255) as u8,
        layer,
        ltype,
        ltype_scale: head.ltype_scale,
        lineweight: head.lineweight,
        color: head.color,
        extrusion: decoded.extrusion,
        thickness: decoded.thickness,
        geometry,
        raw_geometry,
    })
}

struct DecodedGeometry {
    geometry: Geometry,
    extrusion: [f64; 3],
    thickness: f64,
}

fn decode_geometry(
    reader: &mut BitReader,
    kind: EntityKind,
    legacy_bt: bool,
) -> io::Result<DecodedGeometry> {
    match kind {
        EntityKind::Line => {
            let z_is_zero = reader.read_bit()?;
            let x_start = reader.read_rd()?;
            let x_end = reader.read_dd(x_start)?;
            let y_start = reader.read_rd()?;
            let y_end = reader.read_dd(y_start)?;
            let (z_start, z_end) = if z_is_zero == 0 {
                let zs = reader.read_rd()?;
                let ze = reader.read_dd(zs)?;
                (zs, ze)
            } else {
                (0.0, 0.0)
            };
            let thickness = reader.read_bt(legacy_bt)?;
            let extrusion = reader.read_be(legacy_bt)?;
            Ok(DecodedGeometry {
                geometry: Geometry::Line {
                    start: [x_start, y_start, z_start],
                    end: [x_end, y_end, z_end],
                },
                extrusion,
                thickness,
            })
        }
        EntityKind::Circle => {
            let center = reader.read_3bd()?;
            let radius = reader.read_bd()?;
            let thickness = reader.read_bt(legacy_bt)?;
            let extrusion = reader.read_be(legacy_bt)?;
            Ok(DecodedGeometry {
                geometry: Geometry::Circle { center, radius },
                extrusion,
                thickness,
            })
        }
        EntityKind::Arc => {
            let center = reader.read_3bd()?;
            let radius = reader.read_bd()?;
            let thickness = reader.read_bt(legacy_bt)?;
            let extrusion = reader.read_be(legacy_bt)?;
            let start_angle = reader.read_bd()?;
            let end_angle = reader.read_bd()?;
            Ok(DecodedGeometry {
                geometry: Geometry::Arc {
                    center,
                    radius,
                    start_angle,
                    end_angle,
                },
                extrusion,
                thickness,
            })
        }
        EntityKind::LwPolyline => {
            let flags = reader.read_bs()?;
            let const_width = if flags & 0x04 != 0 {
                reader.read_bd()?
            } else {
                0.0
            };
            let elevation = if flags & 0x08 != 0 {
                reader.read_bd()?
            } else {
                0.0
            };
            let thickness = if flags & 0x02 != 0 {
                reader.read_bd()?
            } else {
                0.0
            };
            let extrusion = if flags & 0x01 != 0 {
                reader.read_3bd()?
            } else {
                [0.0, 0.0, 1.0]
            };
            let vertex_count = reader.read_bl()? as usize;
            if vertex_count > 1_000_000 {
                return Err(invalid(format!("LWPOLYLINE 顶点数异常 {vertex_count}")));
            }
            let bulge_count = if flags & 0x10 != 0 {
                read_count(reader)?
            } else {
                0
            };
            let vertex_id_count = if flags & 0x400 != 0 {
                read_count(reader)?
            } else {
                0
            };
            let width_count = if flags & 0x20 != 0 {
                read_count(reader)?
            } else {
                0
            };
            let mut vertices = Vec::with_capacity(vertex_count);
            if vertex_count > 0 {
                let first_x = reader.read_rd()?;
                let first_y = reader.read_rd()?;
                vertices.push([first_x, first_y]);
                for _ in 1..vertex_count {
                    let last = *vertices.last().expect("至少一个顶点");
                    let x = reader.read_dd(last[0])?;
                    let y = reader.read_dd(last[1])?;
                    vertices.push([x, y]);
                }
            }
            let mut bulges = vec![0.0; vertex_count];
            for bulge in bulges.iter_mut().take(bulge_count.min(vertex_count)) {
                *bulge = reader.read_bd()?;
            }
            for _ in 0..vertex_id_count {
                reader.read_bl()?;
            }
            let mut widths = Vec::with_capacity(width_count);
            for _ in 0..width_count {
                let start = reader.read_bd()?;
                let end = reader.read_bd()?;
                widths.push([start, end]);
            }
            Ok(DecodedGeometry {
                geometry: Geometry::LwPolyline {
                    vertices,
                    bulges,
                    closed: flags & 512 != 0,
                    const_width,
                    widths,
                    elevation,
                },
                extrusion,
                thickness,
            })
        }
    }
}

fn read_count(reader: &mut BitReader) -> io::Result<usize> {
    let value = reader.read_bl()? as usize;
    if value > 1_000_000 {
        return Err(invalid(format!("数量字段异常 {value}")));
    }
    Ok(value)
}

fn arc_angles_sane(geometry: &Geometry) -> bool {
    match geometry {
        Geometry::Arc {
            start_angle,
            end_angle,
            ..
        } => start_angle.is_finite()
            && end_angle.is_finite()
            && start_angle.abs() < 1e6
            && end_angle.abs() < 1e6,
        _ => true,
    }
}

fn geometry_finite(geometry: &Geometry) -> bool {
    let point_finite = |p: &[f64; 2]| p[0].is_finite() && p[1].is_finite();
    match geometry {
        Geometry::Line { start, end } => start.iter().all(|v| v.is_finite()) && end.iter().all(|v| v.is_finite()),
        Geometry::Arc {
            center,
            radius,
            start_angle,
            end_angle,
        } => {
            center.iter().all(|v| v.is_finite())
                && radius.is_finite()
                && start_angle.is_finite()
                && end_angle.is_finite()
        }
        Geometry::Circle { center, radius } => {
            center.iter().all(|v| v.is_finite()) && radius.is_finite()
        }
        Geometry::LwPolyline {
            vertices,
            bulges,
            widths,
            const_width,
            elevation,
            ..
        } => {
            vertices.iter().all(point_finite)
                && bulges.iter().all(|v| v.is_finite())
                && widths.iter().all(point_finite)
                && const_width.is_finite()
                && elevation.is_finite()
        }
    }
}

/// OCS → WCS 的任意轴算法（AutoCAD 规范）；默认法向量为恒等变换。
pub fn ocs_to_wcs(point: [f64; 3], normal: [f64; 3]) -> [f64; 3] {
    let length = (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
    if length == 0.0 || (normal[0] == 0.0 && normal[1] == 0.0 && normal[2] == 1.0) {
        return point;
    }
    let n = [normal[0] / length, normal[1] / length, normal[2] / length];
    let ax = if n[0].abs() < 1.0 / 64.0 && n[1].abs() < 1.0 / 64.0 {
        normalize(cross([0.0, 1.0, 0.0], n))
    } else {
        normalize(cross([0.0, 0.0, 1.0], n))
    };
    let ay = cross(n, ax);
    [
        ax[0] * point[0] + ay[0] * point[1] + n[0] * point[2],
        ax[1] * point[0] + ay[1] * point[1] + n[1] * point[2],
        ax[2] * point[0] + ay[2] * point[1] + n[2] * point[2],
    ]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(v: [f64; 3]) -> [f64; 3] {
    let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if length == 0.0 {
        v
    } else {
        [v[0] / length, v[1] / length, v[2] / length]
    }
}

fn to_wcs_geometry(raw: &Geometry, normal: [f64; 3], _thickness: f64) -> Geometry {
    match raw {
        Geometry::Line { start, end } => Geometry::Line {
            start: ocs_to_wcs(*start, normal),
            end: ocs_to_wcs(*end, normal),
        },
        Geometry::Arc {
            center,
            radius,
            start_angle,
            end_angle,
        } => Geometry::Arc {
            center: ocs_to_wcs(*center, normal),
            radius: *radius,
            start_angle: *start_angle,
            end_angle: *end_angle,
        },
        Geometry::Circle { center, radius } => Geometry::Circle {
            center: ocs_to_wcs(*center, normal),
            radius: *radius,
        },
        Geometry::LwPolyline {
            vertices,
            bulges,
            closed,
            const_width,
            widths,
            elevation,
        } => Geometry::LwPolyline {
            vertices: vertices
                .iter()
                .map(|v| {
                    let p = ocs_to_wcs([v[0], v[1], *elevation], normal);
                    [p[0], p[1]]
                })
                .collect(),
            bulges: bulges.clone(),
            closed: *closed,
            const_width: *const_width,
            widths: widths.clone(),
            elevation: *elevation,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocs_default_is_identity() {
        assert_eq!(ocs_to_wcs([1.0, 2.0, 3.0], [0.0, 0.0, 1.0]), [1.0, 2.0, 3.0]);
    }

    #[test]
    fn ocs_rotates_xy_for_flipped_normal() {
        let p = ocs_to_wcs([1.0, 0.0, 0.0], [0.0, 0.0, -1.0]);
        assert!((p[0] + 1.0).abs() < 1e-12);
        assert!(p[1].abs() < 1e-12);
    }
}
