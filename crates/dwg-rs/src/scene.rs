//! 块实例展开（阶段六）：模型空间实体 + INSERT 递归展开为可细分实体。
//!
//! 变换语义与参考实现一致：块内坐标先缩放、再旋转、最后平移到插入点；
//! 不处理 INSERT 的 OCS（参考实现同样只在 DXF 导出时使用 extrusion）。
//! 环检测按块头句柄路径，自引用/互引用块直接短路；深度上限 12，
//! 展开实体预算 2,000,000，超限截断并报告。

use std::collections::{HashMap, HashSet};
use std::io;

use cads::Segment;

use crate::entities::{self, EntityColor, EntityGeom, InsertGeom, SceneData};
use crate::linetypes::Linetype;
use crate::tess::{self, TessOptions, TessStats};

/// 「整图适配视口」时四周留的边距比例，与前端 `OVERVIEW_MARGIN` 一致。
pub const OVERVIEW_MARGIN: f64 = 0.92;

/// 展开参数。
#[derive(Debug, Clone, Copy)]
pub struct ExpandOptions {
    pub max_depth: usize,
    pub budget: usize,
    pub tess: TessOptions,
    /// 视口像素尺寸 `[宽, 高]`。与 `tess.scale` 二选一：给了视口就按「整图
    /// 适配视口」的缩放算屏幕空间容差，缺省时退回「对角线 / 2000」。
    pub viewport: Option<[f64; 2]>,
}

impl Default for ExpandOptions {
    fn default() -> Self {
        Self {
            max_depth: 12,
            budget: 2_000_000,
            tess: TessOptions::default(),
            viewport: None,
        }
    }
}

/// 展开统计。
#[derive(Debug, Clone, Default)]
pub struct ExpandStats {
    pub block_count: usize,
    pub model_entities: usize,
    pub model_inserts: usize,
    /// 实际参与细分的实体数（不含被跳过/截断）。
    pub expanded_entities: usize,
    pub segments: usize,
    pub entities_by_kind: [usize; 4],
    pub segments_by_kind: [usize; 4],
    pub max_depth: usize,
    pub cycles: usize,
    pub missing_blocks: usize,
    pub truncated: bool,
    /// 深度直方图（下标=深度，值=展开实体数）。
    pub depth_histogram: Vec<usize>,
    /// 成功展开匿名块的 DIMENSION 数。
    pub dimensions: usize,
    /// DIMENSION 匿名块贡献的段数。
    pub dimension_segments: usize,
    /// 匿名块已由 INSERT 展开而跳过的 DIMENSION 数（避免重复画）。
    pub dimension_skipped: usize,
    /// 匿名块句柄为 0 或在实体表里找不到内容的 DIMENSION 数。
    pub dimension_missing: usize,
    /// 匿名块几何写在父空间坐标系里、改用父变换展开的 DIMENSION 数
    /// （见 `DimensionGeom::parent_space`）。
    pub dimension_parent_space: usize,
}

/// 展开结果。
#[derive(Debug, Clone, Default)]
pub struct ExpandedScene {
    pub segments: Vec<Segment>,
    pub stats: ExpandStats,
}

/// 第一趟（只求整体包围盒）的累加器。
///
/// 它只保存与 `ExpandedScene.segments` 逐点等价的 min/max 与计数，不保留任何
/// 段数据；大图（如 ES：6,453 万段）第一趟因此不再需要 1.5GB 的段缓冲。
#[derive(Debug, Clone, Copy)]
pub struct SceneBounds {
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
    pub count: usize,
}

impl Default for SceneBounds {
    fn default() -> Self {
        Self {
            min_x: f32::INFINITY,
            min_y: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            max_y: f32::NEG_INFINITY,
            count: 0,
        }
    }
}

impl SceneBounds {
    #[inline]
    fn add(&mut self, s: &Segment) {
        self.min_x = self.min_x.min(s.x0).min(s.x1);
        self.min_y = self.min_y.min(s.y0).min(s.y1);
        self.max_x = self.max_x.max(s.x0).max(s.x1);
        self.max_y = self.max_y.max(s.y0).max(s.y1);
        self.count += 1;
    }

    #[inline]
    fn add_xy(&mut self, x: f64, y: f64) {
        let (x, y) = (x as f32, y as f32);
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        self.min_x = self.min_x.min(x);
        self.min_y = self.min_y.min(y);
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
    }

    /// 累加一条实体在 WCS 下的解析包围盒（按块变换取四角的像）。
    ///
    /// 与逐段累加等价：仿射变换把 AABB 映射成平行四边形，四角即其 AABB。
    fn add_aabb(&mut self, bounds: [f64; 4], xform: &Xform, transformed: bool) {
        if transformed {
            for (x, y) in [
                (bounds[0], bounds[1]),
                (bounds[2], bounds[1]),
                (bounds[0], bounds[3]),
                (bounds[2], bounds[3]),
            ] {
                let (px, py) = xform.apply(x, y);
                self.add_xy(px, py);
            }
        } else {
            self.add_xy(bounds[0], bounds[1]);
            self.add_xy(bounds[2], bounds[3]);
        }
        self.count += 1;
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// 对角线长度（f64，与旧实现遍历 f32 段时逐点提升的结果一致）。
    pub fn diagonal(&self) -> f64 {
        let dx = f64::from(self.max_x) - f64::from(self.min_x);
        let dy = f64::from(self.max_y) - f64::from(self.min_y);
        (dx * dx + dy * dy).sqrt()
    }
}

/// 2D 仿射变换：缩放 → 旋转 → 平移。
#[derive(Debug, Clone, Copy)]
pub struct Xform {
    pub sx: f64,
    pub sy: f64,
    pub cos: f64,
    pub sin: f64,
    pub tx: f64,
    pub ty: f64,
}

impl Xform {
    pub fn identity() -> Self {
        Self {
            sx: 1.0,
            sy: 1.0,
            cos: 1.0,
            sin: 0.0,
            tx: 0.0,
            ty: 0.0,
        }
    }

    pub fn apply(&self, x: f64, y: f64) -> (f64, f64) {
        (
            x * self.sx * self.cos - y * self.sy * self.sin + self.tx,
            x * self.sx * self.sin + y * self.sy * self.cos + self.ty,
        )
    }

    /// 结果 = self ∘ child：先应用 child，再应用 self。
    pub fn compose(&self, child: &Xform) -> Xform {
        Xform {
            sx: self.sx * child.sx,
            sy: self.sy * child.sy,
            cos: self.cos * child.cos - self.sin * child.sin,
            sin: self.sin * child.cos + self.cos * child.sin,
            tx: self.tx + self.cos * self.sx * child.tx - self.sin * self.sy * child.ty,
            ty: self.ty + self.sin * self.sx * child.tx + self.cos * self.sy * child.ty,
        }
    }

    pub fn insert(insert: &InsertGeom) -> Xform {
        Xform {
            sx: insert.scale[0],
            sy: insert.scale[1],
            cos: insert.rotation.cos(),
            sin: insert.rotation.sin(),
            tx: insert.position[0],
            ty: insert.position[1],
        }
    }

    pub fn length_scale(&self) -> f64 {
        self.sx.abs()
    }
}

/// 按 owner 分组的块定义。
#[derive(Debug, Default)]
pub struct BlockTable {
    pub entities: HashMap<u64, Vec<usize>>,
    pub inserts: HashMap<u64, Vec<usize>>,
    /// 块内 DIMENSION（owner=块头）：块被 INSERT 展开时随之展开匿名块。
    pub dimensions: HashMap<u64, Vec<usize>>,
}

impl BlockTable {
    pub fn build(scene: &SceneData) -> Self {
        let mut table = Self::default();
        for (index, entity) in scene.entities.iter().enumerate() {
            if entity.space == 0 && entity.owner != 0 {
                table.entities.entry(entity.owner).or_default().push(index);
            }
        }
        for (index, insert) in scene.inserts.iter().enumerate() {
            if insert.space == 0 && insert.owner != 0 {
                table.inserts.entry(insert.owner).or_default().push(index);
            }
        }
        for (index, dimension) in scene.dimensions.iter().enumerate() {
            if dimension.space == 0 && dimension.owner != 0 {
                table.dimensions.entry(dimension.owner).or_default().push(index);
            }
        }
        table
    }

    pub fn block_count(&self) -> usize {
        let mut keys: Vec<u64> = self
            .entities
            .keys()
            .chain(self.inserts.keys())
            .chain(self.dimensions.keys())
            .copied()
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys.len()
    }
}

/// 解压后的场景（实体 + INSERT + 块表）。
pub struct Scene {
    pub data: SceneData,
    pub blocks: BlockTable,
    pub linetypes: HashMap<u64, Linetype>,
}

impl Scene {
    pub fn decode(dwg: &[u8]) -> io::Result<Self> {
        // 复用解码阶段已经解压的对象段与已扫描的对象头：线型表就在同一批
        // 记录里，不再把 `AcDb:AcDbObjects` 解压 + 扫描第二遍。
        let (data, objects, entries) = entities::decode_scene_parts(dwg)?;
        let blocks = BlockTable::build(&data);
        let linetypes = crate::linetypes::parse_linetypes(&objects, &entries);
        Ok(Self { data, blocks, linetypes })
    }

    /// 模型空间展开：只从 entmode=2 的实体/INSERT 出发。
    ///
    /// 自适应容差开启时先求整体 bbox，再按 bbox 对角线 / 2000 重展开。
    pub fn expand(&self, options: ExpandOptions) -> ExpandedScene {
        if !options.tess.adaptive {
            return self.expand_pass(options, true, false).0;
        }
        // 第一趟只求整体 bbox，用解析包围盒、不细分。旧实现按默认容差真实
        // 细分一遍再丢弃：段数被放大 5.5×(D)/12.9×(ES)，占展开时间的 76–88%。
        let (first, bounds) = self.expand_pass(options, false, true);
        if bounds.is_empty() {
            // 没有可画几何（空图或几何全部退化）：结果必然为空。
            return first;
        }
        let diag = bounds.diagonal();
        // 容差的三个来源，优先级从高到低：
        //   1. 调用方直接给屏幕缩放（放大到某个比例后重新展开）；
        //   2. 调用方给视口像素尺寸：按「整图适配视口」算缩放，首帧即精确；
        //   3. 都没有时退回「整图对角线 / 2000」的历史估计。
        let scale = if options.tess.scale > 0.0 {
            options.tess.scale
        } else if let Some([vw, vh]) = options.viewport {
            let (ww, wh) = (
                f64::from(bounds.max_x) - f64::from(bounds.min_x),
                f64::from(bounds.max_y) - f64::from(bounds.min_y),
            );
            if (vw > 0.0) && (vh > 0.0) && (ww > 0.0) && (wh > 0.0) {
                (vw / ww).min(vh / wh) * OVERVIEW_MARGIN
            } else {
                0.0
            }
        } else {
            0.0
        };
        let tol = if scale > 0.0 {
            (crate::tess::SCREEN_TOLERANCE_PX / scale).max(1e-6)
        } else {
            (diag / 2000.0).max(1e-6)
        };
        // 参考图纸的 LTSCALE 往往远大于 1；按整体尺度把图案放大到全图约
        // 500 个周期，避免 1e5 级长线被 0.5 单位的图案切成几十万段。
        let dash_scale = (diag / 2000.0).max(1.0);
        if tol <= options.tess.chord_tolerance * 1.01
            && (dash_scale - options.tess.dash_scale).abs() <= options.tess.dash_scale * 0.01
        {
            // 给出的容差与图案尺度都不比默认值更细：直接用原参数。
            return self.expand_pass(options, true, false).0;
        }
        let mut adaptive = options;
        adaptive.tess.chord_tolerance = tol;
        adaptive.tess.dash_scale = dash_scale;
        self.expand_pass(adaptive, true, false).0
    }

    /// 一趟展开。
    ///
    /// `store` 为假时不保留段；`bbox_only` 为真时只用解析包围盒、完全跳过
    /// 细分（段数为 0），供自适应展开的第一趟使用。
    fn expand_pass(
        &self,
        options: ExpandOptions,
        store: bool,
        bbox_only: bool,
    ) -> (ExpandedScene, SceneBounds) {
        debug_assert!(!(store && bbox_only), "保留段的展开不能同时跳过细分");
        let mut out = ExpandedScene::default();
        out.stats.block_count = self.blocks.block_count();
        out.stats.model_entities = self.data.entities.iter().filter(|e| e.space == 2).count();
        out.stats.model_inserts = self.data.inserts.iter().filter(|i| i.space == 2).count();
        out.stats.depth_histogram = vec![0; options.max_depth + 1];

        // 去重集合：任何 INSERT 引用过的块。DIMENSION 的匿名块若同时被
        // INSERT 展开，就不再按标注展开一遍（真实图纸里 0 例，保底用）。
        let insert_blocks: HashSet<u64> = self
            .data
            .inserts
            .iter()
            .map(|insert| insert.block_header)
            .filter(|handle| *handle != 0)
            .collect();
        let (expanded_entities, entities_by_kind, segments_by_kind, segments, bounds) = {
            let mut state = ExpandState {
                out: &mut out,
                scene: &self.data,
                blocks: &self.blocks,
                linetypes: &self.linetypes,
                options,
                budget: options.budget,
                path: Vec::new(),
                tess: TessStats::default(),
                insert_blocks: &insert_blocks,
                store,
                bbox_only,
                segments: 0,
                bounds: SceneBounds::default(),
            };
            let identity = Xform::identity();
            for (index, entity) in self.data.entities.iter().enumerate() {
                if entity.space == 2 {
                    state.entity(index, &identity, 0, false, None);
                }
            }
            for (index, insert) in self.data.inserts.iter().enumerate() {
                if insert.space == 2 {
                    state.insert(index, &identity, 0, None);
                }
            }
            // DIMENSION：展开匿名块。模型空间维度按恒等变换，块内维度在
            // `insert` 递归里随所属块变换展开。
            for (index, dimension) in self.data.dimensions.iter().enumerate() {
                if is_model_root(dimension.space, dimension.owner) {
                    state.dimension(index, &identity, None, 0, None);
                }
            }
            (
                state.tess.entities,
                state.tess.entities_by_kind,
                state.tess.segments_by_kind,
                state.segments,
                state.bounds,
            )
        };
        out.stats.segments = segments;
        out.stats.expanded_entities = expanded_entities;
        out.stats.entities_by_kind = entities_by_kind;
        out.stats.segments_by_kind = segments_by_kind;
        if !store {
            out.segments = Vec::new();
        }
        (out, bounds)
    }
}

struct ExpandState<'a> {
    out: &'a mut ExpandedScene,
    scene: &'a SceneData,
    blocks: &'a BlockTable,
    linetypes: &'a HashMap<u64, Linetype>,
    options: ExpandOptions,
    budget: usize,
    path: Vec<u64>,
    tess: TessStats,
    /// INSERT 引用过的块句柄（DIMENSION 匿名块去重）。
    insert_blocks: &'a HashSet<u64>,
    /// 是否保留段数据；为假时只累加 `bounds`。
    store: bool,
    /// 只用解析包围盒、跳过细分（自适应展开第一趟）。
    bbox_only: bool,
    segments: usize,
    bounds: SceneBounds,
}

impl ExpandState<'_> {
    fn entity(
        &mut self,
        index: usize,
        xform: &Xform,
        depth: usize,
        transformed: bool,
        inherited: Option<EntityColor>,
    ) {
        if depth > self.options.max_depth || self.budget == 0 {
            self.out.stats.truncated = true;
            return;
        }
        self.budget -= 1;
        if self.bbox_only {
            let kind = self.scene.entities[index].kind;
            if let Some(bounds) = tess::entity_bounds(&self.scene.entities[index]) {
                self.bounds.add_aabb(bounds, xform, transformed);
            }
            self.tess.entities += 1;
            self.tess.entities_by_kind[kind_index(kind)] += 1;
            self.note_depth(depth);
            return;
        }
        let entity = &self.scene.entities[index];
        let mut resolved = entity.clone();
        resolved.color = self.resolve_color(entity.color, entity.layer, inherited);
        let segments = tess::tessellate(std::slice::from_ref(&resolved), self.options.tess);
        let scale = if transformed { xform.length_scale() } else { 1.0 };
        let width = self.resolve_width(entity);
        let dash = self.resolve_dash(entity);
        for mut segment in segments {
            if segment.width == 0.0 && width > 0.0 {
                segment.width = width as f32;
            }
            if transformed {
                let (x0, y0) = xform.apply(f64::from(segment.x0), f64::from(segment.y0));
                let (x1, y1) = xform.apply(f64::from(segment.x1), f64::from(segment.y1));
                segment.x0 = x0 as f32;
                segment.y0 = y0 as f32;
                segment.x1 = x1 as f32;
                segment.y1 = y1 as f32;
                segment.width *= scale as f32;
            }
            let before = self.segments;
            match &dash {
                Some(pattern) if !pattern.is_empty() && std::env::var_os("DWGRS_NO_DASH").is_none() => {
                    let mut buf = Vec::new();
                    split_dashes(segment, pattern, scale.max(1e-9), &mut buf);
                    for s in &buf {
                        self.emit(s);
                    }
                }
                _ => self.emit(&segment),
            }
            let added = self.segments - before;
            self.tess.segments_by_kind[kind_index(entity.kind)] += added;
        }
        self.tess.entities += 1;
        self.tess.entities_by_kind[kind_index(entity.kind)] += 1;
        self.note_depth(depth);
    }

    /// 展开一条 DIMENSION：把它引用的匿名块按父变换展开。
    ///
    /// 匿名块里是 CAD 保存时算好的完整标注图形（尺寸线、尺寸界线、箭头、
    /// 文字），几何已是世界坐标；模型空间维度父变换为恒等，块内维度继承块
    /// 的 INSERT 变换。与参考实现一致：不做 DIMENSION 自己的插入点/旋转二次
    /// 变换，也不解析实体主体的测量点（R2004/R2010 变体靠启发式，易读错）。
    fn dimension(
        &mut self,
        index: usize,
        xform: &Xform,
        fallback: Option<&Xform>,
        depth: usize,
        inherited: Option<EntityColor>,
    ) {
        if depth >= self.options.max_depth || self.budget == 0 {
            self.out.stats.truncated = true;
            return;
        }
        let dimension = &self.scene.dimensions[index];
        let block = dimension.block_header;
        if block == 0 {
            self.out.stats.dimension_missing += 1;
            return;
        }
        // 匿名块坐标系：正常文件是所属块的局部坐标，展开时叠加该块的 INSERT
        // 变换（`fallback` 传的就是父变换）；少数文件（如 AC-02-M）把匿名块
        // 写成了父空间坐标，此时改用父变换，否则会整体多平移一个插入点。
        let frame = match (dimension.parent_space, fallback) {
            (true, Some(parent)) => {
                self.out.stats.dimension_parent_space += 1;
                parent
            }
            _ => xform,
        };
        let color = self.resolve_color(dimension.color, dimension.layer, inherited);
        if self.insert_blocks.contains(&block) {
            self.out.stats.dimension_skipped += 1;
            return;
        }
        if self.path.contains(&block) {
            self.out.stats.cycles += 1;
            return;
        }
        self.budget -= 1;
        let before = self.segments;
        self.path.push(block);
        let mut found = false;
        if let Some(indices) = self.blocks.entities.get(&block) {
            found = true;
            for &child_index in indices {
                self.entity(child_index, frame, depth + 1, true, Some(color));
            }
        }
        if let Some(indices) = self.blocks.inserts.get(&block) {
            found = true;
            for &child_index in indices {
                self.insert(child_index, frame, depth + 1, Some(color));
            }
        }
        if let Some(indices) = self.blocks.dimensions.get(&block) {
            found = true;
            for &child_index in indices {
                self.dimension(child_index, frame, None, depth + 1, Some(color));
            }
        }
        self.path.pop();
        if found {
            self.out.stats.dimensions += 1;
            self.out.stats.dimension_segments += self.segments - before;
        } else {
            self.out.stats.dimension_missing += 1;
        }
    }

    /// 记一段：始终累加包围盒与计数，只有 `store` 时才真正写入 Vec。
    #[inline]
    fn emit(&mut self, s: &Segment) {
        self.bounds.add(s);
        self.segments += 1;
        if self.store {
            self.out.segments.push(*s);
        }
    }

    fn insert(
        &mut self,
        index: usize,
        parent: &Xform,
        depth: usize,
        inherited: Option<EntityColor>,
    ) {
        if depth >= self.options.max_depth || self.budget == 0 {
            self.out.stats.truncated = true;
            return;
        }
        let insert = &self.scene.inserts[index];
        let block_color = self.resolve_color(insert.color, insert.layer, inherited);
        // 环检测：同一块头已在展开路径上则跳过。
        if self.path.contains(&insert.block_header) {
            self.out.stats.cycles += 1;
            return;
        }
        self.budget -= 1;
        let child = parent.compose(&Xform::insert(insert));
        self.path.push(insert.block_header);
        let mut found = false;
        if let Some(indices) = self.blocks.entities.get(&insert.block_header) {
            found = true;
            for &child_index in indices {
                self.entity(child_index, &child, depth + 1, true, Some(block_color));
            }
        }
        if let Some(indices) = self.blocks.inserts.get(&insert.block_header) {
            found = true;
            for &child_index in indices {
                self.insert(child_index, &child, depth + 1, Some(block_color));
            }
        }
        // 块内维度：随该块的 INSERT 变换展开其匿名块（若匿名块几何已是父
        // 空间坐标，则退回父变换展开）。
        if let Some(indices) = self.blocks.dimensions.get(&insert.block_header) {
            found = true;
            for &child_index in indices {
                self.dimension(child_index, &child, Some(parent), depth + 1, Some(block_color));
            }
        }
        if !found {
            self.out.stats.missing_blocks += 1;
        }
        self.path.pop();
    }

    /// BYLAYER 查图层表；BYBLOCK 继承父块颜色；其余原样。
    fn resolve_color(
        &self,
        color: EntityColor,
        layer: u64,
        inherited: Option<EntityColor>,
    ) -> EntityColor {
        if let Some(raw) = color.true_color {
            let (aci, true_color) = crate::color::color_to_aci_or_rgb(raw);
            return EntityColor { aci, true_color };
        }
        match color.aci {
            256 => {
                if let Some(lc) = self.scene.layers.get(&layer) {
                    if let Some(tc) = lc.true_color {
                        let (aci, tc) = crate::color::color_to_aci_or_rgb(tc);
                        return EntityColor { aci, true_color: tc };
                    }
                    if lc.index != 0 && lc.index != 256 && lc.index != 257 {
                        return EntityColor { aci: lc.index, true_color: None };
                    }
                }
                EntityColor { aci: 7, true_color: None }
            }
            0 => inherited.unwrap_or(EntityColor { aci: 7, true_color: None }),
            _ => color,
        }
    }

    fn resolve_width(&self, entity: &EntityGeom) -> f64 {
        let idx = if entity.lineweight == 29 {
            self.scene.layers.get(&entity.layer).map(|l| l.lineweight).unwrap_or(0)
        } else {
            entity.lineweight
        };
        lineweight_width(idx)
    }

    fn resolve_dash(&self, entity: &EntityGeom) -> Option<Vec<f64>> {
        let mut handle = entity.ltype;
        if handle == 0 {
            handle = self.scene.layers.get(&entity.layer).map(|l| l.ltype).unwrap_or(0);
        }
        let ltype = self.linetypes.get(&handle)?;
        let mut pattern = ltype.pattern.clone()?;
        let scale = entity.ltype_scale.abs().max(1e-6) * self.options.tess.dash_scale;
        for v in &mut pattern {
            *v *= scale;
        }
        Some(pattern)
    }

    fn note_depth(&mut self, depth: usize) {
        if depth >= self.out.stats.depth_histogram.len() {
            self.out.stats.depth_histogram.resize(depth + 1, 0);
        }
        self.out.stats.depth_histogram[depth] += 1;
        self.out.stats.max_depth = self.out.stats.max_depth.max(depth);
    }
}

/// DWG 线宽枚举（0..31）→ 世界单位（mm）。29=BYLAYER，30=BYBLOCK，31=DEFAULT。
pub fn lineweight_width(index: u16) -> f64 {
    const TABLE: [f64; 24] = [
        0.00, 0.05, 0.09, 0.13, 0.15, 0.18, 0.20, 0.25, 0.30, 0.35, 0.40, 0.50,
        0.53, 0.60, 0.70, 0.80, 0.90, 1.00, 1.06, 1.20, 1.40, 1.58, 2.00, 2.11,
    ];
    match index {
        0..=23 => TABLE[index as usize],
        29 => 0.0,
        30 => 0.0,
        _ => 0.25,
    }
}

/// 把一条线段按虚线图案切成短实段。`scale` 是块展开的缩放。
fn split_dashes(segment: cads::Segment, pattern: &[f64], scale: f64, out: &mut Vec<cads::Segment>) {
    let dx = f64::from(segment.x1) - f64::from(segment.x0);
    let dy = f64::from(segment.y1) - f64::from(segment.y0);
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 0.0 || !len.is_finite() {
        out.push(segment);
        return;
    }
    let (ux, uy) = (dx / len, dy / len);
    // 图案长度按世界单位（含展开缩放）；点（0）用极短段表示。
    let cycle: f64 = pattern.iter().map(|v| v.abs() * scale).sum();
    if cycle <= 1e-12 {
        out.push(segment);
        return;
    }
    let mut pos = 0.0f64;
    let mut idx = 0usize;
    while pos < len {
        let slot = pattern[idx % pattern.len()] * scale;
        let seg_len = slot.abs().min(len - pos);
        if slot >= 0.0 && seg_len > 0.0 {
            let t0 = pos / len;
            let t1 = (pos + seg_len) / len;
            let mut s = segment;
            s.x0 = (f64::from(segment.x0) + ux * pos) as f32;
            s.y0 = (f64::from(segment.y0) + uy * pos) as f32;
            s.x1 = (f64::from(segment.x0) + ux * (pos + seg_len)) as f32;
            s.y1 = (f64::from(segment.y0) + uy * (pos + seg_len)) as f32;
            let _ = (t0, t1);
            out.push(s);
        } else if slot == 0.0 {
            // 点：画一个极短段，保证可见。
            let d = (cycle * 0.02).min(len * 0.01).max(1e-4 * scale);
            if pos + d <= len {
                let mut s = segment;
                s.x0 = (f64::from(segment.x0) + ux * pos) as f32;
                s.y0 = (f64::from(segment.y0) + uy * pos) as f32;
                s.x1 = (f64::from(segment.x0) + ux * (pos + d)) as f32;
                s.y1 = (f64::from(segment.y0) + uy * (pos + d)) as f32;
                out.push(s);
            }
        }
        pos += slot.abs();
        idx += 1;
    }
}

fn kind_index(kind: entities::EntityKind) -> usize {
    match kind {
        entities::EntityKind::Line => 0,
        entities::EntityKind::Arc => 1,
        entities::EntityKind::Circle => 2,
        entities::EntityKind::LwPolyline => 3,
    }
}

/// 模型空间根判定（与文本/填充展开一致）：entmode 2/3 属于模型空间；
/// entmode 0 且 owner==0 的对象也并入模型空间。
fn is_model_root(space: u8, owner: u64) -> bool {
    space == 2 || space == 3 || (space == 0 && owner == 0)
}

/// 直接展开（便捷入口）。
pub fn expand(dwg: &[u8], options: ExpandOptions) -> io::Result<ExpandedScene> {
    let scene = Scene::decode(dwg)?;
    Ok(scene.expand(options))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::{EntityColor, EntityGeom, EntityKind, Geometry, InsertGeom, SceneData};

    fn line(handle: u64, owner: u64, space: u8, start: [f64; 2], end: [f64; 2]) -> EntityGeom {
        let geometry = Geometry::Line {
            start: [start[0], start[1], 0.0],
            end: [end[0], end[1], 0.0],
        };
        EntityGeom {
            handle,
            owner,
            kind: EntityKind::Line,
            space,
            layer: 0,
            ltype: 0,
            ltype_scale: 1.0,
            lineweight: 0,
            color: EntityColor { aci: 256, true_color: None },
            extrusion: [0.0, 0.0, 1.0],
            thickness: 0.0,
            geometry: geometry.clone(),
            raw_geometry: geometry,
        }
    }

    fn insert(
        handle: u64,
        owner: u64,
        space: u8,
        block_header: u64,
        position: [f64; 2],
        scale: [f64; 2],
        rotation: f64,
    ) -> InsertGeom {
        InsertGeom {
            handle,
            owner,
            space,
            layer: 0,
            ltype: 0,
            ltype_scale: 1.0,
            lineweight: 0,
            color: EntityColor { aci: 256, true_color: None },
            position: [position[0], position[1], 0.0],
            scale: [scale[0], scale[1], 1.0],
            rotation,
            extrusion: [0.0, 0.0, 1.0],
            block_header,
            attribs: Vec::new(),
        }
    }

    fn scene(entities: Vec<EntityGeom>, inserts: Vec<InsertGeom>) -> Scene {
        let data = SceneData {
            entities,
            inserts,
            layers: HashMap::new(),
            texts: Vec::new(),
            dimensions: Vec::new(),
            fills: Vec::new(),
            viewports: Vec::new(),
            stats: Default::default(),
        };
        let blocks = BlockTable::build(&data);
        Scene { data, blocks, linetypes: Default::default() }
    }

    fn endpoints(segments: &[Segment]) -> ([f64; 2], [f64; 2]) {
        assert_eq!(segments.len(), 1);
        let s = &segments[0];
        ([s.x0 as f64, s.y0 as f64], [s.x1 as f64, s.y1 as f64])
    }

    #[test]
    fn insert_applies_scale_then_rotation_then_translation() {
        let scene = scene(
            vec![line(10, 100, 0, [0.0, 0.0], [1.0, 0.0])],
            vec![insert(1, 0, 2, 100, [5.0, 3.0], [2.0, 1.0], std::f64::consts::FRAC_PI_2)],
        );
        let expanded = scene.expand(ExpandOptions::default());
        let (a, b) = endpoints(&expanded.segments);
        assert!((a[0] - 5.0).abs() < 1e-9 && (a[1] - 3.0).abs() < 1e-9);
        assert!((b[0] - 5.0).abs() < 1e-9 && (b[1] - 5.0).abs() < 1e-9);
    }

    #[test]
    fn nested_inserts_compose() {
        let scene = scene(
            vec![line(10, 100, 0, [0.0, 1.0], [0.0, 2.0])],
            vec![
                insert(1, 200, 0, 100, [10.0, 0.0], [1.0, 1.0], 0.0),
                insert(2, 0, 2, 200, [0.0, 0.0], [1.0, 1.0], 0.0),
            ],
        );
        let expanded = scene.expand(ExpandOptions::default());
        let (a, b) = endpoints(&expanded.segments);
        assert!((a[0] - 10.0).abs() < 1e-9 && (a[1] - 1.0).abs() < 1e-9);
        assert!((b[0] - 10.0).abs() < 1e-9 && (b[1] - 2.0).abs() < 1e-9);
    }

    #[test]
    fn cyclic_block_reference_is_broken() {
        let scene = scene(
            Vec::new(),
            vec![
                insert(1, 300, 0, 300, [0.0, 0.0], [1.0, 1.0], 0.0),
                insert(2, 0, 2, 300, [0.0, 0.0], [1.0, 1.0], 0.0),
            ],
        );
        let expanded = scene.expand(ExpandOptions::default());
        assert_eq!(expanded.segments.len(), 0);
        assert!(expanded.stats.cycles > 0);
    }

    #[test]
    fn budget_truncates_expansion() {
        let scene = scene(
            vec![
                line(10, 400, 0, [0.0, 0.0], [1.0, 0.0]),
                line(11, 400, 0, [0.0, 1.0], [1.0, 1.0]),
                line(12, 400, 0, [0.0, 2.0], [1.0, 2.0]),
            ],
            vec![insert(1, 0, 2, 400, [0.0, 0.0], [1.0, 1.0], 0.0)],
        );
        let mut options = ExpandOptions::default();
        options.budget = 3;
        let expanded = scene.expand(options);
        assert!(expanded.stats.truncated);
        assert_eq!(expanded.stats.expanded_entities, 2);
    }

    fn colored_line(handle: u64, space: u8, layer: u64, color: EntityColor) -> EntityGeom {
        let mut entity = line(handle, 0, space, [0.0, 0.0], [1.0, 0.0]);
        entity.layer = layer;
        entity.color = color;
        entity
    }

    #[test]
    fn bylayer_uses_layer_aci_and_truecolor() {
        let mut scene = scene(
            vec![
                colored_line(10, 2, 5, EntityColor { aci: 256, true_color: None }),
                colored_line(11, 2, 6, EntityColor { aci: 256, true_color: None }),
            ],
            Vec::new(),
        );
        scene.data.layers.insert(
            5,
            crate::layers::LayerColor { ltype: 0, lineweight: 0, index: 2, true_color: None, off: false },
        );
        scene.data.layers.insert(
            6,
            crate::layers::LayerColor {
                ltype: 0,
                lineweight: 0,
                index: 0,
                true_color: Some(0xC2FF_0000),
                off: false,
            },
        );
        let expanded = scene.expand(ExpandOptions::default());
        assert_eq!(expanded.segments[0].color, 0xFFFF_FF00, "BYLAYER ACI 2 → 黄");
        assert_eq!(expanded.segments[1].color, 0xFFFF_0000, "BYLAYER 真彩 → 红");
    }

    #[test]
    fn byblock_inherits_insert_color() {
        let mut child = colored_line(10, 0, 0, EntityColor { aci: 0, true_color: None });
        child.owner = 100;
        let scene = scene(
            vec![child],
            vec![InsertGeom {
                handle: 1,
                owner: 0,
                space: 2,
                layer: 0,
            ltype: 0,
            ltype_scale: 1.0,
            lineweight: 0,
                color: EntityColor { aci: 1, true_color: None },
                position: [0.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                rotation: 0.0,
                extrusion: [0.0, 0.0, 1.0],
                block_header: 100,
            attribs: Vec::new(),
            }],
        );
        let expanded = scene.expand(ExpandOptions::default());
        assert_eq!(expanded.segments[0].color, 0xFFFF_0000, "BYBLOCK 继承插入色");
    }

    #[test]
    fn true_color_is_preserved() {
        let scene = scene(
            vec![colored_line(
                10,
                2,
                0,
                EntityColor { aci: 0, true_color: Some(0xC212_3456) },
            )],
            Vec::new(),
        );
        let expanded = scene.expand(ExpandOptions::default());
        assert_eq!(expanded.segments[0].color, 0xFF12_3456);
    }
}

#[cfg(test)]
mod style_tests {
    use super::*;

    #[test]
    fn lineweight_enums_map_to_millimetres() {
        assert_eq!(lineweight_width(3), 0.13);
        assert_eq!(lineweight_width(23), 2.11);
        assert_eq!(lineweight_width(31), 0.25);
        assert_eq!(lineweight_width(29), 0.0);
        assert_eq!(lineweight_width(30), 0.0);
    }

    #[test]
    fn dash_pattern_splits_line_into_runs() {
        let seg = cads::Segment { x0: 0.0, y0: 0.0, x1: 10.0, y1: 0.0, color: 0xffff_ffff, width: 0.0 };
        let mut out = Vec::new();
        split_dashes(seg, &[2.0, -1.0], 1.0, &mut out);
        assert_eq!(out.len(), 4, "2 实 1 空，10 长应得到 4 段实线");
        assert_eq!((out[0].x0, out[0].x1), (0.0, 2.0));
        assert_eq!((out[3].x0, out[3].x1), (9.0, 10.0));
    }
}
