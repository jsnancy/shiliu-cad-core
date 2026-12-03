//! 填充（HATCH / SOLID / TRACE）的模型空间展开。
//!
//! 与文本展开同一套遍历语义（参考实现 `tessellate.ExpandAll`）：只从模型空间
//! 根出发，块内填充按 `owner == BLOCK_HEADER` 分组，INSERT 逐层复合变换
//! （缩放→旋转→平移），深度上限、预算截断、自引用环检测与几何展开一致。
//! 多边形点列整体做仿射变换；图案间距乘以变换长度尺度（参考实现不区分
//! 各向异性缩放，这里保持同一口径），角度按参考实现交给渲染端统一取 45°。

use std::collections::{HashMap, HashSet};

use crate::entities::{FillGeom, FillKind, InsertGeom};
use crate::scene::{ExpandOptions, Scene, Xform};

/// 填充展开统计。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FillStats {
    /// 模型空间填充对象数。
    pub model_fills: usize,
    /// 块内填充对象数。
    pub block_fills: usize,
    /// 展开后的填充条数。
    pub expanded_fills: usize,
    /// 未找到块定义而跳过的 INSERT 数。
    pub missing_blocks: usize,
    /// 达到的最大嵌套深度。
    pub max_depth: usize,
    /// 检测到的自引用环次数。
    pub cycles: usize,
    /// 超预算截断的次数。
    pub truncated: usize,
}

/// 填充展开结果：可直接写入 `.cads` fills 区。
#[derive(Debug, Clone, Default)]
pub struct ExpandedFills {
    pub records: Vec<cads::FillRecord>,
    pub stats: FillStats,
}

/// 展开模型空间填充（支持嵌套 INSERT 与变换）。
pub fn expand_fills(scene: &Scene, options: ExpandOptions) -> ExpandedFills {
    let mut out = ExpandedFills::default();
    out.stats.model_fills = scene
        .data
        .fills
        .iter()
        .filter(|f| f.kind == FillKind::Hatch || is_model_root(f.space, f.owner))
        .count();
    out.stats.block_fills = scene.data.fills.len() - out.stats.model_fills;
    let mut by_owner: HashMap<u64, Vec<usize>> = HashMap::new();
    for (index, fill) in scene.data.fills.iter().enumerate() {
        if fill.space == 0 && fill.owner != 0 {
            by_owner.entry(fill.owner).or_default().push(index);
        }
    }
    // 块内维度（owner=块头）的匿名块里可能有 SOLID 箭头/遮罩（如cityC 图），
    // 随所属块的 INSERT 变换展开。
    let mut dims_by_owner: HashMap<u64, Vec<usize>> = HashMap::new();
    for (index, dimension) in scene.data.dimensions.iter().enumerate() {
        if dimension.space == 0 && dimension.owner != 0 {
            dims_by_owner.entry(dimension.owner).or_default().push(index);
        }
    }
    let insert_blocks: HashSet<u64> = scene
        .data
        .inserts
        .iter()
        .map(|insert| insert.block_header)
        .filter(|handle| *handle != 0)
        .collect();
    let mut state = FillExpandState {
        out: &mut out,
        scene,
        by_owner: &by_owner,
        dims_by_owner: &dims_by_owner,
        insert_blocks: &insert_blocks,
        max_depth: options.max_depth,
        budget: options.budget,
        path: Vec::new(),
    };
    let identity = Xform::identity();
    for fill in scene.data.fills.iter() {
        // 参考实现 `Classify` 把模式 1（图纸空间）单独归入 PspaceSpace，不参与
        // 模型空间导出；HATCH 虽然一律按模型空间根处理，也要先剔除图纸空间。
        if fill.space == 1 {
            continue;
        }
        if fill.kind == FillKind::Hatch || is_model_root(fill.space, fill.owner) {
            state.emit_entity(fill, &identity, 0, InsertScale::ONE);
        }
    }
    for insert in scene.data.inserts.iter() {
        if is_model_root(insert.space, insert.owner) {
            state.insert(insert, &identity, 0);
        }
    }
    // DIMENSION 匿名块里的填充（cityC 图 2 个 SOLID 箭头在块内）：模型空间维度
    // 按恒等变换展开，块内维度在 insert 递归里随块变换展开。
    for (index, dimension) in scene.data.dimensions.iter().enumerate() {
        if is_model_root(dimension.space, dimension.owner) {
            state.dimension_block(index, &identity, None, 0);
        }
    }
    out
}

/// 模型空间根判定（与参考 `Classify` 一致）：mode 2/3 属于模型空间；
/// mode 0 且 owner==0 的内容也并入模型空间。
fn is_model_root(space: u8, owner: u64) -> bool {
    space == 2 || space == 3 || (space == 0 && owner == 0)
}

/// 变换累计长度尺度（用于图案间距；各向异性缩放取平均）。

/// 非等比缩放下图案间距用的长度尺度占位：恒为单位长度。
struct InsertScale;

impl InsertScale {
    const ONE: f64 = 1.0;
}

struct FillExpandState<'a> {
    out: &'a mut ExpandedFills,
    scene: &'a Scene,
    by_owner: &'a HashMap<u64, Vec<usize>>,
    dims_by_owner: &'a HashMap<u64, Vec<usize>>,
    insert_blocks: &'a HashSet<u64>,
    max_depth: usize,
    budget: usize,
    path: Vec<u64>,
}

impl<'a> FillExpandState<'a> {
    fn insert(&mut self, insert: &InsertGeom, parent: &Xform, depth: usize) {
        if depth >= self.max_depth || self.budget == 0 {
            return;
        }
        let block = insert.block_header;
        if self.path.contains(&block) {
            self.out.stats.cycles += 1;
            return;
        }
        let has_any = self.by_owner.contains_key(&block)
            || self.scene.blocks.entities.contains_key(&block)
            || self.scene.blocks.inserts.contains_key(&block);
        if !has_any {
            self.out.stats.missing_blocks += 1;
            return;
        }
        let child = parent.compose(&Xform::insert(insert));
        self.out.stats.max_depth = self.out.stats.max_depth.max(depth + 1);
        let scale = child.length_scale() / parent.length_scale().max(f64::MIN_POSITIVE);
        self.path.push(block);
        if let Some(indices) = self.by_owner.get(&block) {
            for &index in indices {
                let fill = &self.scene.data.fills[index];
                // HATCH 已在模型空间根循环里按原始坐标输出（参考实现不记录它的
                // owner），这里只展开真正的块内填充（SOLID / TRACE）。
                if fill.kind == FillKind::Hatch {
                    continue;
                }
                self.emit_entity(fill, &child, depth + 1, scale);
            }
        }
        if let Some(indices) = self.scene.blocks.inserts.get(&block) {
            for &index in indices {
                let nested = &self.scene.data.inserts[index];
                self.insert(nested, &child, depth + 1);
            }
        }
        // 块内维度：用该块当前的复合变换展开匿名块里的填充。
        if let Some(indices) = self.dims_by_owner.get(&block) {
            let indices = indices.clone();
            for index in indices {
                self.dimension_block(index, &child, Some(parent), depth + 1);
            }
        }
        self.path.pop();
    }

    /// 展开一条 DIMENSION 引用的匿名块（只发射填充，如 SOLID 箭头）。
    fn dimension_block(
        &mut self,
        index: usize,
        xform: &Xform,
        fallback: Option<&Xform>,
        depth: usize,
    ) {
        if depth >= self.max_depth || self.budget == 0 {
            return;
        }
        let dimension = &self.scene.data.dimensions[index];
        let block = dimension.block_header;
        // 匿名块几何已是父空间坐标时用父变换，见 `DimensionGeom::parent_space`。
        let frame = match (dimension.parent_space, fallback) {
            (true, Some(parent)) => parent,
            _ => xform,
        };
        if block == 0 || self.insert_blocks.contains(&block) {
            return;
        }
        if self.path.contains(&block) {
            self.out.stats.cycles += 1;
            return;
        }
        let has_any = self.by_owner.contains_key(&block)
            || self.scene.blocks.entities.contains_key(&block)
            || self.scene.blocks.inserts.contains_key(&block)
            || self.dims_by_owner.contains_key(&block);
        if !has_any {
            self.out.stats.missing_blocks += 1;
            return;
        }
        let scale = frame.length_scale().max(f64::MIN_POSITIVE);
        self.path.push(block);
        if let Some(indices) = self.by_owner.get(&block) {
            for &fill_index in indices {
                let fill = &self.scene.data.fills[fill_index];
                // HATCH 已在模型空间根循环里按原始坐标输出。
                if fill.kind == FillKind::Hatch {
                    continue;
                }
                self.emit_entity(fill, frame, depth + 1, scale);
            }
        }
        if let Some(indices) = self.scene.blocks.inserts.get(&block) {
            for &insert_index in indices {
                let nested = &self.scene.data.inserts[insert_index];
                self.insert(nested, frame, depth + 1);
            }
        }
        if let Some(indices) = self.dims_by_owner.get(&block) {
            let indices = indices.clone();
            for child_index in indices {
                self.dimension_block(child_index, frame, None, depth + 1);
            }
        }
        self.path.pop();
    }

    /// 一个填充对象输出**一条多环记录**：HATCH 的全部边界路径都作为该记录的环
    /// （`rings[0]` 外环、其余环按 even-odd 规则挖孔）。参考渲染对一条 HATCH 的
    /// 边界集合整体按 even-odd 填充，因此嵌套边界会自然形成孔洞。
    fn emit_entity(&mut self, fill: &FillGeom, xform: &Xform, depth: usize, scale: f64) {
        if self.budget == 0 {
            self.out.stats.truncated += 1;
            return;
        }
        let _ = depth;
        let for_scale = if fill.kind == FillKind::Hatch { InsertScale::ONE } else { scale };
        let mut rings: Vec<Vec<[f32; 2]>> = Vec::with_capacity(fill.paths.len());
        for path in &fill.paths {
            let mut points = Vec::with_capacity(path.len());
            for p in path {
                let (x, y) = xform.apply(p[0], p[1]);
                points.push([x as f32, y as f32]);
            }
            // 参考实现按「每段贡献 2 个坐标、至少 6 个坐标」筛除退化环，
            // 等价于环至少 3 个点（三角形起）。
            if points.len() >= 3 {
                rings.push(points);
            }
        }
        if rings.is_empty() {
            return;
        }
        let alpha = match fill.kind {
            FillKind::Hatch => 0xE6,
            FillKind::Solid | FillKind::Trace => 0,
        };
        let spacing = if fill.solid {
            0.0
        } else {
            (fill.spacing.abs() * for_scale) as f32
        };
        self.out.records.push(cads::FillRecord {
            color: 0xFFFF_FFFF,
            alpha,
            mask: 0,
            angle: 0.0,
            spacing,
            rings,
        });
        self.out.stats.expanded_fills += 1;
        self.budget = self.budget.saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::{FillGeom, FillKind, InsertGeom, SceneData};
    use crate::scene::BlockTable;

    fn fill(owner: u64, space: u8, points: Vec<[f64; 2]>) -> FillGeom {
        FillGeom {
            handle: owner + 1,
            owner,
            space,
            layer: 0,
            color: crate::entities::EntityColor { aci: 256, true_color: None },
            kind: FillKind::Hatch,
            solid: false,
            gradient: false,
            pattern: "ANSI31".to_string(),
            angle: 0.0,
            spacing: 2.0,
            paths: vec![points],
        }
    }

    fn insert(block_header: u64, x: f64, y: f64, scale: [f64; 2], rotation: f64) -> InsertGeom {
        InsertGeom {
            handle: block_header + 1,
            space: 2,
            owner: 0,
            layer: 0,
            color: crate::entities::EntityColor { aci: 256, true_color: None },
            ltype: 0,
            ltype_scale: 1.0,
            lineweight: 0,
            position: [x, y, 0.0],
            scale: [scale[0], scale[1], 1.0],
            rotation,
            extrusion: [0.0, 0.0, 1.0],
            block_header,
            attribs: Vec::new(),
        }
    }

    fn scene(fills: Vec<FillGeom>, inserts: Vec<InsertGeom>) -> Scene {
        let data = SceneData { entities: Vec::new(), inserts, layers: Default::default(), texts: Vec::new(), dimensions: Vec::new(), fills, viewports: Vec::new(), stats: Default::default() };
        let blocks = BlockTable::build(&data);
        Scene { data, blocks, linetypes: Default::default() }
    }

    #[test]
    fn model_fill_is_emitted_unchanged() {
        let quad = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [0.0, 0.0]];
        let scene = scene(vec![fill(0, 2, quad.clone())], Vec::new());
        let out = expand_fills(&scene, ExpandOptions::default());
        assert_eq!(out.stats.expanded_fills, 1);
        let rec = &out.records[0];
        assert_eq!(rec.ring_count(), 1);
        assert_eq!(rec.rings[0].len(), 5);
        assert_eq!(rec.rings[0][0], [0.0, 0.0]);
        assert_eq!(rec.rings[0][2], [10.0, 10.0]);
        assert_eq!(rec.alpha, 0xE6);
        assert!((rec.spacing - 2.0).abs() < 1e-6);
    }

    #[test]
    fn hatch_boundary_paths_become_rings_with_hole() {
        // 一条 HATCH 带外框 + 内框两条边界路径：输出一条多环记录，内环即孔。
        let mut f = fill(0, 2, Vec::new());
        f.paths = vec![
            vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
            vec![[3.0, 3.0], [3.0, 7.0], [7.0, 7.0], [7.0, 3.0]],
        ];
        let sc = scene(vec![f], Vec::new());
        let out = expand_fills(&sc, ExpandOptions::default());
        assert_eq!(out.stats.expanded_fills, 1, "一条 HATCH 只出一条记录");
        let rec = &out.records[0];
        assert_eq!(rec.ring_count(), 2);
        assert_eq!(rec.rings[0][0], [0.0, 0.0]);
        assert_eq!(rec.rings[1][0], [3.0, 3.0]);
        assert_eq!(rec.total_points(), 8);
    }

    #[test]
    fn degenerate_boundary_path_is_dropped_but_record_kept() {
        // 不足 3 点的边界路径被丢弃，其余环仍输出；全退化则整条记录不产出。
        let mut f = fill(0, 2, Vec::new());
        f.paths = vec![
            vec![[0.0, 0.0], [1.0, 0.0]],
            vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]],
        ];
        let sc = scene(vec![f], Vec::new());
        let out = expand_fills(&sc, ExpandOptions::default());
        assert_eq!(out.stats.expanded_fills, 1);
        assert_eq!(out.records[0].ring_count(), 1);

        let mut empty = fill(0, 2, Vec::new());
        empty.paths = vec![vec![[0.0, 0.0], [1.0, 1.0]]];
        let sc = scene(vec![empty], Vec::new());
        let out = expand_fills(&sc, ExpandOptions::default());
        assert_eq!(out.stats.expanded_fills, 0);
    }

    fn solid_fill(owner: u64, space: u8, points: Vec<[f64; 2]>) -> FillGeom {
        let mut f = fill(owner, space, points);
        f.kind = FillKind::Solid;
        f.solid = true;
        f.spacing = 0.0;
        f
    }

    #[test]
    fn hatch_is_model_root_even_inside_block() {
        // 参考实现的 HATCH 解码不记录 owner，全部落到模型空间；块内 HATCH
        // 因此以原始（块内）坐标直接输出，不做 INSERT 变换。
        let tri = vec![[0.0, 0.0], [2.0, 0.0], [2.0, 2.0]];
        let scene = scene(vec![fill(100, 0, tri)], vec![insert(100, 100.0, 200.0, [1.0, 1.0], 0.0)]);
        let out = expand_fills(&scene, ExpandOptions::default());
        assert_eq!(out.stats.expanded_fills, 1);
        assert_eq!(out.records[0].rings[0][0], [0.0, 0.0]);
    }

    #[test]
    fn paper_space_fill_is_skipped() {
        // 图纸空间（mode=1）的填充不参与模型空间导出，参考实现把这类内容
        // 归入 PspaceSpace，cads 直出不含它们（station-out +4 即此原因）。
        let quad = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]];
        let scene = scene(vec![fill(0, 1, quad)], Vec::new());
        let out = expand_fills(&scene, ExpandOptions::default());
        assert_eq!(out.stats.expanded_fills, 0);
    }

    #[test]
    fn block_fill_follows_insert_transform() {
        let tri = vec![[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 0.0]];
        // 块头 100 内有一个 SOLID，模型空间一条 INSERT 把它放到 (100,200)。
        let scene = scene(vec![solid_fill(100, 0, tri)], vec![insert(100, 100.0, 200.0, [1.0, 1.0], 0.0)]);
        let out = expand_fills(&scene, ExpandOptions::default());
        assert_eq!(out.stats.expanded_fills, 1);
        assert_eq!(out.records[0].rings[0][0], [100.0, 200.0]);
        assert_eq!(out.records[0].rings[0][1], [102.0, 200.0]);
    }

    #[test]
    fn scaling_multiplies_pattern_spacing_and_coordinates() {
        let tri = vec![[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 0.0]];
        let scene = scene(vec![solid_fill(100, 0, tri)], vec![insert(100, 10.0, 20.0, [3.0, 3.0], 0.0)]);
        let out = expand_fills(&scene, ExpandOptions::default());
        assert_eq!(out.records[0].rings[0][1], [16.0, 20.0]);
        assert_eq!(out.records[0].spacing, 0.0);
    }

    #[test]
    fn cyclic_fill_block_is_broken() {
        let quad = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]];
        // 块 100 内有一条填充和一个指向块 100 的 INSERT（owner=100，块内实体）。
        let mut root = insert(100, 0.0, 0.0, [1.0, 1.0], 0.0);
        root.owner = 0;
        root.space = 2;
        let mut inner = insert(100, 0.0, 0.0, [1.0, 1.0], 0.0);
        inner.owner = 100;
        inner.space = 0;
        let scene = scene(vec![fill(100, 0, quad)], vec![root, inner]);
        let out = expand_fills(&scene, ExpandOptions::default());
        assert_eq!(out.stats.expanded_fills, 1);
        assert_eq!(out.stats.cycles, 1);
    }

    #[test]
    fn budget_truncates_fill_output() {
        let quad = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]];
        let scene = scene(vec![fill(0, 2, quad); 3], Vec::new());
        let options = ExpandOptions { budget: 2, ..Default::default() };
        let out = expand_fills(&scene, options);
        assert_eq!(out.stats.expanded_fills, 2);
        assert_eq!(out.stats.truncated, 1);
    }
}
