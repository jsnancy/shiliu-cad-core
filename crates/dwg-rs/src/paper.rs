//! 图纸空间（Layout / paper space）展开。
//!
//! 模型空间展开（[`crate::scene::Scene::expand`]）只处理 entmode=2 的实体；
//! 布局里的内容由两部分组成：
//!
//! 1. **图纸空间自身的实体**（entmode=1：图框、标题栏、表格、文字、填充，
//!    以及 VIEWPORT 实体本身），按恒等变换直接展开；
//! 2. **视口里的模型空间内容**：每个 VIEWPORT 记录了视口在图纸上的位置/大小
//!    （`center`/`width`/`height`）和它在模型空间里的视图（`view_center`/
//!    `view_size`/`view_twist`）。把模型空间实体按
//!    `paper = center + s·R(twist)·(model − view_center)`（`s = height/view_size`）
//!    映射到图纸坐标，并裁剪到视口矩形；视口之外的内容不画。
//!
//! 自动化边界（参考实现没有对应逻辑，属于本模块的启发式，见 README/汇报）：
//! - 打印区域/图幅取「图纸空间里面积最大的 4 顶点闭合 LWPOLYLINE」当作页面
//!   矩形，纸张空间实体与视口内容都裁到它（车站图的图框 1096 恰为打印窗口）；
//! - 部分查看器（如 CAD 快速看图）在视口记录的 `view_center` 远离模型内容时
//!   会按内容自适应显示；这里在 `view_center` 与模型 bbox 中心距离超过
//!   `fallback_view_distance × view_size` 时，改用模型 bbox 中心并对视口做
//!   等比自适应（不改变可见比例之外的语义）。这**不是** AutoCAD 语义，若不
//!   想做回退可把 `fallback_view_distance` 设为 0。
//!
//! 多布局：这里只展开“当前活动图纸空间”的内容（entmode=1 的实体与视口，
//! 车站图即「布局1」）。其它布局（如布局2）的视口在文件里是普通块内实体
//! （owner=*Paper_Space 块头、entmode=0），需要解 LAYOUT 对象才能区分，暂不展开。

use std::collections::HashMap;

use cads::{FillRecord, Segment, TextRecord};

use crate::entities::{self, EntityColor, EntityGeom, Geometry, TextGeom};
use crate::linetypes::Linetype;
use crate::scene::{BlockTable, ExpandOptions, Scene, Xform};
use crate::tess::{self, TessOptions};

/// 图纸空间展开参数。
#[derive(Debug, Clone, Copy)]
pub struct PaperOptions {
    /// 细分/预算/深度参数（与模型空间展开共用一套口径）。
    pub expand: ExpandOptions,
    /// 是否用“最大闭合矩形”当图幅/打印区域裁剪（默认开）。
    pub page_clip: bool,
    /// 视图中心失效判定的倍数：`|view_center − 模型中心| > k·view_size` 时按
    /// 模型内容自适应。设 0 关闭回退（严格 AutoCAD 语义）。
    pub fallback_view_distance: f64,
}

impl Default for PaperOptions {
    fn default() -> Self {
        Self {
            expand: ExpandOptions::default(),
            page_clip: true,
            fallback_view_distance: 4.0,
        }
    }
}

/// 图纸空间的轴对齐矩形（世界坐标，f64）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaperRect {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl PaperRect {
    pub fn new(min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    pub fn from_points(points: &[[f64; 2]]) -> Option<Self> {
        let first = points.first()?;
        let mut rect = Self::new(first[0], first[1], first[0], first[1]);
        for point in points {
            rect.min_x = rect.min_x.min(point[0]);
            rect.min_y = rect.min_y.min(point[1]);
            rect.max_x = rect.max_x.max(point[0]);
            rect.max_y = rect.max_y.max(point[1]);
        }
        Some(rect)
    }

    pub fn width(&self) -> f64 {
        self.max_x - self.min_x
    }

    pub fn height(&self) -> f64 {
        self.max_y - self.min_y
    }

    pub fn area(&self) -> f64 {
        self.width() * self.height()
    }

    pub fn center(&self) -> [f64; 2] {
        [
            (self.min_x + self.max_x) * 0.5,
            (self.min_y + self.max_y) * 0.5,
        ]
    }

    pub fn intersection(&self, other: &PaperRect) -> Option<PaperRect> {
        let rect = PaperRect::new(
            self.min_x.max(other.min_x),
            self.min_y.max(other.min_y),
            self.max_x.min(other.max_x),
            self.max_y.min(other.max_y),
        );
        (rect.width() > 0.0 && rect.height() > 0.0).then_some(rect)
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.min_x && x <= self.max_x && y >= self.min_y && y <= self.max_y
    }

    pub fn as_array(&self) -> [f64; 4] {
        [self.min_x, self.min_y, self.max_x, self.max_y]
    }
}

/// 图纸空间展开统计。
#[derive(Debug, Clone, Default)]
pub struct PaperStats {
    /// 图纸空间根实体数（entmode=1）。
    pub paper_entities: usize,
    /// 图纸空间根 INSERT 数。
    pub paper_inserts: usize,
    /// 图纸空间根文本数。
    pub paper_texts: usize,
    /// 图纸空间根填充数。
    pub paper_fills: usize,
    /// 图纸空间实体展开出的段数。
    pub paper_segments: usize,
    /// 视口总数（entmode=1）。
    pub viewports: usize,
    /// 实际用于映射模型内容的视口数。
    pub viewports_used: usize,
    /// 跳过的视口数（图纸自身视图/落在图幅外/不含模型内容）。
    pub viewports_skipped: usize,
    /// 其中走了“视图中心失效→按模型内容自适应”回退的视口数。
    pub viewports_fallback: usize,
    /// 模型空间内容经视口映射出的段数。
    pub model_segments: usize,
    /// 当前活动布局里 INSERT 展开的数量。
    pub expanded_inserts: usize,
    /// 被识别为视口边框并跳过的图纸空间实体数。
    pub viewport_frames: usize,
    /// 视口生成的图纸坐标矩形。
    pub viewport_rects: Vec<[f64; 4]>,
    /// 判定的图幅/打印区域（图纸坐标）。
    pub page_rect: Option<[f64; 4]>,
    /// 段/文本/填充总数（写 .cads 用）。
    pub segments: usize,
    pub texts: usize,
    pub fills: usize,
    /// 因预算/深度截断。
    pub truncated: bool,
    /// 缺块或成环的引用数。
    pub missing_blocks: usize,
    pub cycles: usize,
}

/// 图纸空间展开结果：可直接喂 `cads::build_chunks_ext`。
#[derive(Debug, Clone, Default)]
pub struct PaperScene {
    pub segments: Vec<Segment>,
    pub texts: Vec<TextRecord>,
    pub fills: Vec<FillRecord>,
    pub stats: PaperStats,
}

impl PaperScene {
    /// 是否真的展开到了图纸空间内容（否则调用方应回退到模型空间展开）。
    pub fn has_layout(&self) -> bool {
        self.stats.paper_entities > 0
            || self.stats.paper_inserts > 0
            || self.stats.viewports_used > 0
    }
}

/// 展开当前活动图纸空间。
pub fn expand_paper(scene: &Scene, options: PaperOptions) -> PaperScene {
    let mut out = PaperScene::default();
    let data = &scene.data;
    let page = if options.page_clip {
        detect_page_rect(data)
    } else {
        None
    };
    out.stats.page_rect = page.map(|rect| rect.as_array());

    let model_rect = model_bounds(scene, options.expand.tess);
    let viewports: Vec<usize> = data
        .viewports
        .iter()
        .enumerate()
        .filter(|(_, viewport)| viewport.space == 1)
        .map(|(index, _)| index)
        .collect();
    out.stats.viewports = viewports.len();

    // 块内文本/填充/标注按 owner 分组（与 text.rs / fills.rs 的口径一致）。
    let mut texts_by_owner: HashMap<u64, Vec<usize>> = HashMap::new();
    for (index, text) in data.texts.iter().enumerate() {
        if text.space == 0 && text.owner != 0 {
            texts_by_owner.entry(text.owner).or_default().push(index);
        }
    }
    let mut fills_by_owner: HashMap<u64, Vec<usize>> = HashMap::new();
    for (index, fill) in data.fills.iter().enumerate() {
        if fill.space == 0 && fill.owner != 0 {
            fills_by_owner.entry(fill.owner).or_default().push(index);
        }
    }
    let dash_scale = options.expand.tess.dash_scale;

    // 先规划视口：既用于模型内容映射，也用于识别“视口边框”图纸实体（查看器
    // 通常不画视口边框，参考截图里也确实没有）。
    let mut frame_rects: Vec<PaperRect> = Vec::new();
    let mut skipped = 0usize;
    let mut fallback_count = 0usize;
    let mut planned: Vec<ViewportPlan> = Vec::new();
    match model_rect {
        Some(model_rect) => {
            for &viewport_index in &viewports {
                match plan_viewport(&data.viewports[viewport_index], model_rect, page, options) {
                    Some(plan) => {
                        if plan.fallback {
                            fallback_count += 1;
                        }
                        frame_rects.push(plan.rect);
                        planned.push(plan);
                    }
                    None => skipped += 1,
                }
            }
        }
        None => skipped = viewports.len(),
    }
    out.stats.viewports_skipped = skipped;
    out.stats.viewports_fallback = fallback_count;
    out.stats.viewport_rects = planned.iter().map(|plan| plan.rect.as_array()).collect();

    // —— 1. 图纸空间自身的实体、INSERT、标注、文字、填充 ——
    let paper_entity_indices: Vec<usize> = data
        .entities
        .iter()
        .enumerate()
        .filter(|(_, entity)| entity.space == 1)
        .map(|(index, _)| index)
        .collect();
    let paper_insert_indices: Vec<usize> = data
        .inserts
        .iter()
        .enumerate()
        .filter(|(_, insert)| insert.space == 1)
        .map(|(index, _)| index)
        .collect();
    let paper_dimension_indices: Vec<usize> = data
        .dimensions
        .iter()
        .enumerate()
        .filter(|(_, dimension)| dimension.space == 1)
        .map(|(index, _)| index)
        .collect();
    let paper_text_indices: Vec<usize> = data
        .texts
        .iter()
        .enumerate()
        .filter(|(_, text)| text.space == 1)
        .map(|(index, _)| index)
        .collect();
    let paper_fill_indices: Vec<usize> = data
        .fills
        .iter()
        .enumerate()
        .filter(|(_, fill)| fill.space == 1)
        .map(|(index, _)| index)
        .collect();
    out.stats.paper_entities = paper_entity_indices.len();
    out.stats.paper_inserts = paper_insert_indices.len();
    out.stats.paper_texts = paper_text_indices.len();
    out.stats.paper_fills = paper_fill_indices.len();
    {
        let mut state = PaperState {
            scene,
            blocks: &scene.blocks,
            linetypes: &scene.linetypes,
            texts_by_owner: &texts_by_owner,
            fills_by_owner: &fills_by_owner,
            frame_rects: &frame_rects,
            out: &mut out,
            clip: page,
            tess: options.expand.tess,
            dash_scale,
            max_depth: options.expand.max_depth,
            budget: options.expand.budget,
            path: Vec::new(),
            truncated: false,
            blocks_missing: 0,
            cycles: 0,
            viewport_frames: 0,
        };
        let identity = Xform::identity();
        for &index in &paper_entity_indices {
            state.entity(index, &identity, 0, false, None);
        }
        for &index in &paper_insert_indices {
            state.insert(index, &identity, 0, None);
        }
        for &index in &paper_dimension_indices {
            state.dimension(index, &identity, 0, None);
        }
        for &index in &paper_text_indices {
            state.text(index, &identity, 0, false);
        }
        for &index in &paper_fill_indices {
            state.fill(index, &identity, 0, false);
        }
        let truncated = state.truncated;
        let missing = state.blocks_missing;
        let cycles = state.cycles;
        let frames = state.viewport_frames;
        out.stats.paper_segments = out.segments.len();
        out.stats.truncated |= truncated;
        out.stats.missing_blocks += missing;
        out.stats.cycles += cycles;
        out.stats.viewport_frames += frames;
    }

    // —— 2. 视口里的模型空间内容 ——
    {
        for plan in planned {
            let before = out.segments.len();
            {
                let mut state = PaperState {
                    scene,
                    blocks: &scene.blocks,
                    linetypes: &scene.linetypes,
                    texts_by_owner: &texts_by_owner,
                    fills_by_owner: &fills_by_owner,
                    frame_rects: &[],
                    out: &mut out,
                    clip: Some(plan.rect),
                    tess: options.expand.tess,
                    dash_scale,
                    max_depth: options.expand.max_depth,
                    budget: options.expand.budget,
                    path: Vec::new(),
                    truncated: false,
                    blocks_missing: 0,
                    cycles: 0,
                    viewport_frames: 0,
                };
                let identity = Xform::identity();
                for (index, entity) in data.entities.iter().enumerate() {
                    if entity.space == 2 {
                        state.entity(index, &plan.xform, 0, true, None);
                    }
                }
                for (index, insert) in data.inserts.iter().enumerate() {
                    if insert.space == 2 {
                        state.insert(index, &plan.xform, 0, None);
                    }
                }
                for (index, dimension) in data.dimensions.iter().enumerate() {
                    if is_model_root(dimension.space, dimension.owner) {
                        state.dimension(index, &plan.xform, 0, None);
                    }
                }
                for (index, text) in data.texts.iter().enumerate() {
                    if text.attrib || is_model_root(text.space, text.owner) {
                        state.text(index, &plan.xform, 0, true);
                    }
                }
                for (index, fill) in data.fills.iter().enumerate() {
                    if fill.kind == entities::FillKind::Hatch
                        || is_model_root(fill.space, fill.owner)
                    {
                        state.fill(index, &plan.xform, 0, true);
                    }
                }
                let _ = identity;
                let truncated = state.truncated;
                let missing = state.blocks_missing;
                let cycles = state.cycles;
                out.stats.truncated |= truncated;
                out.stats.missing_blocks += missing;
                out.stats.cycles += cycles;
            }
            out.stats.viewports_used += 1;
            out.stats.model_segments += out.segments.len() - before;
        }
    }

    out.stats.segments = out.segments.len();
    out.stats.texts = out.texts.len();
    out.stats.fills = out.fills.len();
    out
}

/// 打印区域/图幅启发式：图纸空间里面积最大的 4 顶点闭合 LWPOLYLINE 的包围盒。
fn detect_page_rect(data: &entities::SceneData) -> Option<PaperRect> {
    let mut best: Option<PaperRect> = None;
    for entity in &data.entities {
        if entity.space != 1 {
            continue;
        }
        let Geometry::LwPolyline {
            vertices, closed, ..
        } = &entity.geometry
        else {
            continue;
        };
        if !*closed || vertices.len() != 4 {
            continue;
        }
        let Some(rect) = PaperRect::from_points(vertices) else {
            continue;
        };
        if rect.area() <= 0.0 {
            continue;
        }
        if best.map_or(true, |current| rect.area() > current.area()) {
            best = Some(rect);
        }
    }
    best
}

/// 模型空间内容的包围盒（只用 space==2 的标准实体估计）。
fn model_bounds(scene: &Scene, tess_options: TessOptions) -> Option<PaperRect> {
    let data = &scene.data;
    let mut rect: Option<PaperRect> = None;
    for entity in &data.entities {
        if entity.space != 2 {
            continue;
        }
        let segments = tess::tessellate(std::slice::from_ref(entity), tess_options);
        for segment in segments {
            let point = [f64::from(segment.x0), f64::from(segment.y0)];
            rect = Some(match rect {
                Some(mut current) => {
                    current.min_x = current.min_x.min(point[0]);
                    current.min_y = current.min_y.min(point[1]);
                    current.max_x = current.max_x.max(point[0]);
                    current.max_y = current.max_y.max(point[1]);
                    current
                }
                None => PaperRect::new(point[0], point[1], point[0], point[1]),
            });
            let point = [f64::from(segment.x1), f64::from(segment.y1)];
            if let Some(current) = rect.as_mut() {
                current.min_x = current.min_x.min(point[0]);
                current.min_y = current.min_y.min(point[1]);
                current.max_x = current.max_x.max(point[0]);
                current.max_y = current.max_y.max(point[1]);
            }
        }
    }
    rect
}

struct ViewportPlan {
    xform: Xform,
    rect: PaperRect,
    fallback: bool,
}

/// 按视口参数构造“模型 → 图纸”的变换与裁剪矩形。
fn plan_viewport(
    viewport: &entities::ViewportGeom,
    model_rect: PaperRect,
    page: Option<PaperRect>,
    options: PaperOptions,
) -> Option<ViewportPlan> {
    if !(viewport.width > 0.0 && viewport.height > 0.0 && viewport.view_size > 0.0) {
        return None;
    }
    // 图纸空间自身的视图（视口记录的 view_size 与视口高一致、视图中心等于
    // 视口中心）：它不是模型空间视口，跳过。
    let same_center = (viewport.center[0] - viewport.view_center[0]).abs()
        <= 1e-6 * viewport.width.abs().max(1.0)
        && (viewport.center[1] - viewport.view_center[1]).abs()
            <= 1e-6 * viewport.height.abs().max(1.0);
    let same_size = (viewport.height - viewport.view_size).abs()
        <= 1e-6 * viewport.height.abs().max(1.0);
    if same_center && same_size {
        return None;
    }

    let center = viewport.center;
    let mut view_center = viewport.view_center;
    let mut scale = viewport.height / viewport.view_size;
    let cos = viewport.view_twist.cos();
    let sin = viewport.view_twist.sin();
    let model_center = model_rect.center();
    let dx = viewport.view_center[0] - model_center[0];
    let dy = viewport.view_center[1] - model_center[1];
    let distance = (dx * dx + dy * dy).sqrt();
    let mut fallback = false;
    if options.fallback_view_distance > 0.0
        && distance > options.fallback_view_distance * viewport.view_size
    {
        // 视图中心指向的内容不在可解码的模型实体内：按模型内容居中自适应。
        view_center = model_center;
        let (bw, bh) = rotated_extent(&model_rect, cos, sin);
        if bw > 0.0 && bh > 0.0 {
            let sx = viewport.width / bw;
            let sy = viewport.height / bh;
            let fit = sx.min(sy) * 0.98;
            if fit > 0.0 && fit.is_finite() {
                scale = fit;
            }
        }
        fallback = true;
    }

    let xform = Xform {
        sx: scale,
        sy: scale,
        cos,
        sin,
        tx: center[0] - scale * (view_center[0] * cos - view_center[1] * sin),
        ty: center[1] - scale * (view_center[0] * sin + view_center[1] * cos),
    };
    let rect = PaperRect::new(
        viewport.center[0] - viewport.width * 0.5,
        viewport.center[1] - viewport.height * 0.5,
        viewport.center[0] + viewport.width * 0.5,
        viewport.center[1] + viewport.height * 0.5,
    );
    let rect = match page {
        Some(page) => rect.intersection(&page)?,
        None => rect,
    };
    Some(ViewportPlan {
        xform,
        rect,
        fallback,
    })
}

/// 矩形按 `R(angle)` 旋转后的轴对齐尺寸。
fn rotated_extent(rect: &PaperRect, cos: f64, sin: f64) -> (f64, f64) {
    let dx = rect.width();
    let dy = rect.height();
    (dx * cos.abs() + dy * sin.abs(), dx * sin.abs() + dy * cos.abs())
}

struct PaperState<'a> {
    scene: &'a Scene,
    blocks: &'a BlockTable,
    linetypes: &'a HashMap<u64, Linetype>,
    texts_by_owner: &'a HashMap<u64, Vec<usize>>,
    fills_by_owner: &'a HashMap<u64, Vec<usize>>,
    /// 视口边框矩形：与它们重合的图纸空间闭合矩形不画（查看器语义）。
    frame_rects: &'a [PaperRect],
    out: &'a mut PaperScene,
    clip: Option<PaperRect>,
    tess: TessOptions,
    dash_scale: f64,
    max_depth: usize,
    budget: usize,
    path: Vec<u64>,
    truncated: bool,
    blocks_missing: usize,
    cycles: usize,
    viewport_frames: usize,
}

impl PaperState<'_> {
    fn entity(
        &mut self,
        index: usize,
        xform: &Xform,
        depth: usize,
        transformed: bool,
        inherited: Option<EntityColor>,
    ) {
        if depth > self.max_depth || self.budget == 0 {
            self.truncated = true;
            return;
        }
        self.budget -= 1;
        let entity = &self.scene.data.entities[index];
        if !transformed && depth == 0 && self.is_viewport_frame(entity) {
            self.viewport_frames += 1;
            return;
        }
        let mut resolved: EntityGeom = entity.clone();
        resolved.color = self.resolve_color(entity.color, entity.layer, inherited);
        let width = self.resolve_width(entity);
        let dash = self.resolve_dash(entity);
        let scale = if transformed { xform.length_scale() } else { 1.0 };
        let segments = tess::tessellate(std::slice::from_ref(&resolved), self.tess);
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
            match &dash {
                Some(pattern) if !pattern.is_empty() => {
                    let mut buf = Vec::new();
                    split_dashes(segment, pattern, scale.max(1e-9), &mut buf);
                    for piece in &buf {
                        self.emit_segment(piece);
                    }
                }
                _ => self.emit_segment(&segment),
            }
        }
    }

    /// 判断图纸空间实体是否是某个视口的边框（4 顶点闭合矩形且与视口矩形重合）。
    fn is_viewport_frame(&self, entity: &EntityGeom) -> bool {
        let Geometry::LwPolyline {
            vertices, closed, ..
        } = &entity.geometry
        else {
            return false;
        };
        if !*closed || vertices.len() != 4 {
            return false;
        }
        let Some(rect) = PaperRect::from_points(vertices) else {
            return false;
        };
        self.frame_rects.iter().any(|frame| {
            let tolerance = 1e-3 * frame.width().abs().max(frame.height().abs()).max(1.0);
            (rect.min_x - frame.min_x).abs() <= tolerance
                && (rect.min_y - frame.min_y).abs() <= tolerance
                && (rect.max_x - frame.max_x).abs() <= tolerance
                && (rect.max_y - frame.max_y).abs() <= tolerance
        })
    }

    fn insert(
        &mut self,
        index: usize,
        parent: &Xform,
        depth: usize,
        inherited: Option<EntityColor>,
    ) {
        if depth >= self.max_depth || self.budget == 0 {
            self.truncated = true;
            return;
        }
        let insert = &self.scene.data.inserts[index];
        let block = insert.block_header;
        if self.path.contains(&block) {
            self.cycles += 1;
            return;
        }
        self.budget -= 1;
        let child = parent.compose(&Xform::insert(insert));
        let block_color = self.resolve_color(insert.color, insert.layer, inherited);
        self.path.push(block);
        let mut found = false;
        if let Some(indices) = self.blocks.entities.get(&block) {
            found = true;
            for &child_index in indices {
                self.entity(child_index, &child, depth + 1, true, Some(block_color));
            }
        }
        if let Some(indices) = self.blocks.inserts.get(&block) {
            found = true;
            for &child_index in indices {
                self.insert(child_index, &child, depth + 1, Some(block_color));
            }
        }
        if let Some(indices) = self.blocks.dimensions.get(&block) {
            found = true;
            for &child_index in indices {
                // 与 scene.rs 的口径一致：匿名块几何已含父 INSERT 平移的标注
                // （mark_dimension_frames 判定 parent_space）直接用父变换展开，
                // 否则会叠加一次块变换导致整体平移。
                let frame = if self.scene.data.dimensions[child_index].parent_space {
                    parent
                } else {
                    &child
                };
                self.dimension(child_index, frame, depth + 1, Some(block_color));
            }
        }
        if let Some(indices) = self.texts_by_owner.get(&block) {
            found = true;
            for &child_index in indices {
                self.text(child_index, &child, depth + 1, true);
            }
        }
        if let Some(indices) = self.fills_by_owner.get(&block) {
            found = true;
            for &child_index in indices {
                self.fill(child_index, &child, depth + 1, true);
            }
        }
        self.path.pop();
        self.out.stats.expanded_inserts += 1;
        if !found {
            self.blocks_missing += 1;
        }
    }

    fn dimension(
        &mut self,
        index: usize,
        parent: &Xform,
        depth: usize,
        inherited: Option<EntityColor>,
    ) {
        if depth >= self.max_depth || self.budget == 0 {
            self.truncated = true;
            return;
        }
        let dimension = &self.scene.data.dimensions[index];
        let block = dimension.block_header;
        if block == 0 {
            self.blocks_missing += 1;
            return;
        }
        if self.path.contains(&block) {
            self.cycles += 1;
            return;
        }
        self.budget -= 1;
        let color = self.resolve_color(dimension.color, dimension.layer, inherited);
        self.path.push(block);
        let mut found = false;
        if let Some(indices) = self.blocks.entities.get(&block) {
            found = true;
            for &child_index in indices {
                self.entity(child_index, parent, depth + 1, true, Some(color));
            }
        }
        if let Some(indices) = self.blocks.inserts.get(&block) {
            found = true;
            for &child_index in indices {
                self.insert(child_index, parent, depth + 1, Some(color));
            }
        }
        if let Some(indices) = self.blocks.dimensions.get(&block) {
            found = true;
            for &child_index in indices {
                self.dimension(child_index, parent, depth + 1, Some(color));
            }
        }
        if let Some(indices) = self.texts_by_owner.get(&block) {
            found = true;
            for &child_index in indices {
                self.text(child_index, parent, depth + 1, true);
            }
        }
        self.path.pop();
        let _ = found;
    }

    fn text(&mut self, index: usize, xform: &Xform, depth: usize, transformed: bool) {
        if depth > self.max_depth || self.budget == 0 {
            self.truncated = true;
            return;
        }
        let text = &self.scene.data.texts[index];
        if text.text.is_empty() {
            return;
        }
        self.budget -= 1;
        let height_local = text.height.abs().max(1e-9);
        let width_local = estimate_text_width(text, height_local);
        let (x, y) = xform.apply(text.position[0], text.position[1]);
        let (h_local, w_local, rot_local) = if transformed {
            let (px, py) = (
                text.position[0] + width_local * text.rotation.cos(),
                text.position[1] + width_local * text.rotation.sin(),
            );
            let (tx, ty) = xform.apply(px, py);
            let width = tx - x;
            let height = ty - y;
            let length = (width * width + height * height).sqrt();
            let w = length * xform.length_scale().max(1e-9);
            let rot = height.atan2(width);
            (height_local * xform.length_scale(), w, rot)
        } else {
            (height_local, width_local, text.rotation)
        };
        if w_local <= 0.0 || h_local <= 0.0 {
            return;
        }
        if let Some(clip) = self.clip {
            let margin_x = w_local * 0.5;
            let margin_y = h_local;
            let inside = x >= clip.min_x - margin_x
                && x <= clip.max_x + margin_x
                && y >= clip.min_y - margin_y
                && y <= clip.max_y + margin_y;
            if !inside {
                return;
            }
        }
        self.out.texts.push(TextRecord {
            x: x as f32,
            y: y as f32,
            h: h_local as f32,
            w: w_local as f32,
            rot: rot_local as f32,
            color: 0xFFFF_FFFF,
            anchor: text_anchor(text),
            text: text.text.clone(),
        });
    }

    fn fill(&mut self, index: usize, xform: &Xform, depth: usize, transformed: bool) {
        if depth > self.max_depth || self.budget == 0 {
            self.truncated = true;
            return;
        }
        let fill = &self.scene.data.fills[index];
        let mut rings: Vec<Vec<[f32; 2]>> = Vec::new();
        let mut bbox: Option<PaperRect> = None;
        for path in &fill.paths {
            if path.len() < 3 {
                continue;
            }
            let mut ring = Vec::with_capacity(path.len());
            for point in path {
                let (x, y) = if transformed {
                    xform.apply(point[0], point[1])
                } else {
                    (point[0], point[1])
                };
                if !x.is_finite() || !y.is_finite() {
                    continue;
                }
                ring.push([x as f32, y as f32]);
                if let Some(current) = bbox.as_mut() {
                    current.min_x = current.min_x.min(x);
                    current.min_y = current.min_y.min(y);
                    current.max_x = current.max_x.max(x);
                    current.max_y = current.max_y.max(y);
                } else {
                    bbox = Some(PaperRect::new(x, y, x, y));
                }
            }
            if ring.len() >= 3 {
                rings.push(ring);
            }
        }
        if rings.is_empty() {
            return;
        }
        if let (Some(clip), Some(box_)) = (self.clip, bbox) {
            if clip.intersection(&box_).is_none() {
                return;
            }
        }
        self.budget -= 1;
        let spacing = if fill.spacing > 0.0 {
            fill.spacing * if transformed { xform.length_scale() } else { 1.0 }
        } else {
            0.0
        };
        self.out.fills.push(FillRecord {
            color: 0xFFFF_FFFF,
            alpha: if fill.solid { 0 } else { 0xE6 },
            mask: 0,
            angle: fill.angle as f32,
            spacing: spacing as f32,
            rings,
        });
        let _ = self.scene;
    }

    fn emit_segment(&mut self, segment: &Segment) {
        let Some(clip) = self.clip else {
            self.out.segments.push(*segment);
            return;
        };
        let mut x0 = f64::from(segment.x0);
        let mut y0 = f64::from(segment.y0);
        let mut x1 = f64::from(segment.x1);
        let mut y1 = f64::from(segment.y1);
        if clip_segment(&clip, &mut x0, &mut y0, &mut x1, &mut y1) {
            let mut out = *segment;
            out.x0 = x0 as f32;
            out.y0 = y0 as f32;
            out.x1 = x1 as f32;
            out.y1 = y1 as f32;
            self.out.segments.push(out);
        }
    }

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
                if let Some(lc) = self.scene.data.layers.get(&layer) {
                    if let Some(tc) = lc.true_color {
                        let (aci, tc) = crate::color::color_to_aci_or_rgb(tc);
                        return EntityColor { aci, true_color: tc };
                    }
                    if lc.index != 0 && lc.index != 256 && lc.index != 257 {
                        return EntityColor {
                            aci: lc.index,
                            true_color: None,
                        };
                    }
                }
                EntityColor {
                    aci: 7,
                    true_color: None,
                }
            }
            0 => inherited.unwrap_or(EntityColor {
                aci: 7,
                true_color: None,
            }),
            _ => color,
        }
    }

    fn resolve_width(&self, entity: &EntityGeom) -> f64 {
        let idx = if entity.lineweight == 29 {
            self.scene
                .data
                .layers
                .get(&entity.layer)
                .map(|l| l.lineweight)
                .unwrap_or(0)
        } else {
            entity.lineweight
        };
        crate::scene::lineweight_width(idx)
    }

    fn resolve_dash(&self, entity: &EntityGeom) -> Option<Vec<f64>> {
        let mut handle = entity.ltype;
        if handle == 0 {
            handle = self
                .scene
                .data
                .layers
                .get(&entity.layer)
                .map(|l| l.ltype)
                .unwrap_or(0);
        }
        let linetype = self.linetypes.get(&handle)?;
        let mut pattern = linetype.pattern.clone()?;
        let scale = entity.ltype_scale.abs().max(1e-6) * self.dash_scale;
        for value in &mut pattern {
            *value *= scale;
        }
        Some(pattern)
    }
}

/// 与 scene.rs / text.rs / fills.rs 同一口径的“模型空间根”判定。
fn is_model_root(space: u8, owner: u64) -> bool {
    space == 2 || space == 3 || (space == 0 && owner == 0)
}

/// 文本宽度估计：参考实现按字高与字符数估算，这里取每字 0.6 字高。
fn estimate_text_width(text: &TextGeom, height: f64) -> f64 {
    if text.kind == entities::TextKind::MText && text.rect_width > 0.0 {
        return text.rect_width;
    }
    let chars = text.text.chars().count().max(1) as f64;
    let width = chars * height * 0.6;
    if text.kind == entities::TextKind::Text {
        width * text.width_factor.max(1e-6)
    } else {
        width
    }
}

fn text_anchor(text: &TextGeom) -> u8 {
    if text.kind == entities::TextKind::MText {
        match text.attachment {
            2..=4 => 1,
            5..=7 => 2,
            _ => 0,
        }
    } else {
        match text.h_align {
            1 | 4 => 1,
            2 => 2,
            _ => 0,
        }
    }
}

/// Liang–Barsky 线段裁剪：完全在外的段返回 false。
fn clip_segment(rect: &PaperRect, x0: &mut f64, y0: &mut f64, x1: &mut f64, y1: &mut f64) -> bool {
    let dx = *x1 - *x0;
    let dy = *y1 - *y0;
    let p = [-dx, dx, -dy, dy];
    let q = [
        *x0 - rect.min_x,
        rect.max_x - *x0,
        *y0 - rect.min_y,
        rect.max_y - *y0,
    ];
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    for k in 0..4 {
        if p[k].abs() < 1e-12 {
            if q[k] < 0.0 {
                return false;
            }
            continue;
        }
        let r = q[k] / p[k];
        if p[k] < 0.0 {
            if r > t1 {
                return false;
            }
            if r > t0 {
                t0 = r;
            }
        } else {
            if r < t0 {
                return false;
            }
            if r < t1 {
                t1 = r;
            }
        }
    }
    let (sx, sy) = (*x0, *y0);
    *x0 = sx + t0 * dx;
    *y0 = sy + t0 * dy;
    *x1 = sx + t1 * dx;
    *y1 = sy + t1 * dy;
    true
}

/// 把一条线段按虚线图案切成短实段（与 scene.rs 的模型空间实现同口径）。
fn split_dashes(segment: Segment, pattern: &[f64], scale: f64, out: &mut Vec<Segment>) {
    let dx = f64::from(segment.x1) - f64::from(segment.x0);
    let dy = f64::from(segment.y1) - f64::from(segment.y0);
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 0.0 || !len.is_finite() {
        out.push(segment);
        return;
    }
    let (ux, uy) = (dx / len, dy / len);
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
        if slot > 0.0 && seg_len > 0.0 {
            let mut piece = segment;
            piece.x0 = (f64::from(segment.x0) + ux * pos) as f32;
            piece.y0 = (f64::from(segment.y0) + uy * pos) as f32;
            piece.x1 = (f64::from(segment.x0) + ux * (pos + seg_len)) as f32;
            piece.y1 = (f64::from(segment.y0) + uy * (pos + seg_len)) as f32;
            out.push(piece);
        } else if slot == 0.0 {
            let d = (cycle * 0.02).min(len * 0.01).max(1e-4 * scale);
            if pos + d <= len {
                let mut piece = segment;
                piece.x0 = (f64::from(segment.x0) + ux * pos) as f32;
                piece.y0 = (f64::from(segment.y0) + uy * pos) as f32;
                piece.x1 = (f64::from(segment.x0) + ux * (pos + d)) as f32;
                piece.y1 = (f64::from(segment.y0) + uy * (pos + d)) as f32;
                out.push(piece);
            }
        }
        pos += slot.abs();
        idx += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::{
        EntityColor, EntityGeom, EntityKind, SceneData, ViewportGeom,
    };
    use crate::scene::BlockTable;
    use std::collections::HashMap;

    fn line(handle: u64, owner: u64, space: u8, start: [f64; 2], end: [f64; 2]) -> EntityGeom {
        EntityGeom {
            handle,
            owner,
            kind: EntityKind::Line,
            space,
            layer: 0,
            ltype: 0,
            ltype_scale: 1.0,
            lineweight: 0,
            color: EntityColor {
                aci: 7,
                true_color: None,
            },
            extrusion: [0.0, 0.0, 1.0],
            thickness: 0.0,
            geometry: Geometry::Line {
                start: [start[0], start[1], 0.0],
                end: [end[0], end[1], 0.0],
            },
            raw_geometry: Geometry::Line {
                start: [start[0], start[1], 0.0],
                end: [end[0], end[1], 0.0],
            },
        }
    }

    fn viewport(center: [f64; 2], width: f64, height: f64, view_center: [f64; 2], view_size: f64, twist: f64) -> ViewportGeom {
        ViewportGeom {
            handle: 900,
            owner: 0,
            space: 1,
            layer: 0,
            ltype: 0,
            ltype_scale: 1.0,
            lineweight: 0,
            color: EntityColor { aci: 7, true_color: None },
            center,
            width,
            height,
            view_target: [0.0; 3],
            view_direction: [0.0, 0.0, 1.0],
            view_twist: twist,
            view_size,
            lens_length: 50.0,
            front_z: 0.0,
            back_z: 0.0,
            snap_angle: 0.0,
            view_center,
            snap_base: [0.0; 2],
            circle_zoom: 1000,
            status_flag: 0,
            render_mode: 0,
            ucs_origin: [0.0; 3],
            ucs_xdir: [1.0, 0.0, 0.0],
            ucs_ydir: [0.0, 1.0, 0.0],
            ucs_elevation: 0.0,
            ucs_ortho_view: 0,
            shade_plot: 0,
        }
    }

    fn scene(entities: Vec<EntityGeom>, viewports: Vec<ViewportGeom>) -> Scene {
        let data = SceneData {
            entities,
            inserts: Vec::new(),
            layers: HashMap::new(),
            texts: Vec::new(),
            dimensions: Vec::new(),
            fills: Vec::new(),
            viewports,
            stats: Default::default(),
        };
        let blocks = BlockTable::build(&data);
        Scene { data, blocks, linetypes: HashMap::new() }
    }

    fn paper_options() -> PaperOptions {
        PaperOptions {
            page_clip: false,
            expand: ExpandOptions::default(),
            fallback_view_distance: 0.0,
        }
    }

    #[test]
    fn paper_space_entity_is_not_in_model_expansion() {
        let scene = scene(
            vec![line(1, 0, 2, [0.0, 0.0], [10.0, 0.0]), line(2, 0, 1, [0.0, 0.0], [5.0, 5.0])],
            Vec::new(),
        );
        let out = expand_paper(&scene, paper_options());
        assert_eq!(out.stats.paper_entities, 1);
        assert_eq!(out.stats.segments, 1);
        assert_eq!(out.segments[0].x1, 5.0);
    }

    #[test]
    fn viewport_maps_and_clips_model_content() {
        let scene = scene(
            vec![
                line(1, 0, 2, [0.0, 0.0], [10.0, 0.0]),
                // 视口外的模型内容：x=100 处，映射后落在视口矩形之外。
                line(2, 0, 2, [100.0, 0.0], [110.0, 0.0]),
            ],
            vec![viewport([50.0, 50.0], 20.0, 20.0, [5.0, 0.0], 10.0, 0.0)],
        );
        let out = expand_paper(&scene, paper_options());
        assert_eq!(out.stats.viewports_used, 1);
        // 视口中心 (50,50)、s=2：模型 (0,0)->(40,50)，(10,0)->(60,50)。
        assert_eq!(out.stats.model_segments, 1);
        let segment = out.segments.iter().find(|s| s.x0 >= 40.0 && s.x0 <= 60.0).expect("模型映射段");
        assert!((segment.x0 - 40.0).abs() < 1e-3, "x0={}", segment.x0);
        assert!((segment.x1 - 60.0).abs() < 1e-3, "x1={}", segment.x1);
        assert!((segment.y0 - 50.0).abs() < 1e-3);
    }

    #[test]
    fn viewport_rotation_twists_model_content() {
        let scene = scene(
            vec![line(1, 0, 2, [0.0, 0.0], [10.0, 0.0])],
            vec![viewport([0.0, 0.0], 100.0, 100.0, [5.0, 0.0], 50.0, std::f64::consts::FRAC_PI_2)],
        );
        let out = expand_paper(&scene, paper_options());
        assert_eq!(out.stats.model_segments, 1);
        let segment = out.segments.iter().find(|s| (s.y0 - s.y1).abs() > 0.0).expect("旋转后的竖向段");
        // 旋转 90°：模型 X 轴变成图纸 Y 轴，长度 scale×10=20。
        assert!(segment.x0.abs() < 1e-3 && segment.x1.abs() < 1e-3);
        assert!((segment.y1 - segment.y0).abs() - 20.0 < 1e-3);
    }

    #[test]
    fn fallback_fits_model_when_view_center_is_far() {
        let options = PaperOptions {
            page_clip: false,
            expand: ExpandOptions::default(),
            fallback_view_distance: 4.0,
        };
        let scene = scene(
            vec![line(1, 0, 2, [0.0, 0.0], [10.0, 0.0])],
            vec![viewport([50.0, 50.0], 20.0, 20.0, [1.0e7, -4.0e7], 10.0, 0.0)],
        );
        let out = expand_paper(&scene, options);
        assert_eq!(out.stats.viewports_fallback, 1);
        assert_eq!(out.stats.model_segments, 1);
        // 模型内容按 0.98 余量填满 20×20 视口：跨度 19.6。
        let segment = &out.segments[0];
        assert!((f64::from(segment.x1) - f64::from(segment.x0)).abs() > 19.0);
    }

    #[test]
    fn linetype_pattern_splits_paper_segments() {
        let mut scene = scene(
            vec![line(1, 0, 1, [0.0, 0.0], [100.0, 0.0])],
            Vec::new(),
        );
        scene.linetypes.insert(
            7,
            crate::linetypes::Linetype {
                name: "DASH".to_string(),
                pattern: Some(vec![5.0, -5.0]),
            },
        );
        scene.data.entities[0].ltype = 7;
        scene.data.entities[0].ltype_scale = 1.0;
        let out = expand_paper(&scene, paper_options());
        // 100 长、5 实 5 空 → 10 段。
        assert_eq!(out.stats.segments, 10);
    }

    #[test]
    fn page_rect_clips_paper_content() {
        let mut big = line(10, 0, 1, [0.0, 0.0], [0.0, 100.0]);
        big.kind = EntityKind::LwPolyline;
        big.geometry = Geometry::LwPolyline {
            vertices: vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]],
            bulges: vec![0.0; 4],
            closed: true,
            const_width: 0.0,
            widths: Vec::new(),
            elevation: 0.0,
        };
        let outside = line(11, 0, 1, [200.0, 200.0], [300.0, 300.0]);
        let scene = scene(vec![big, outside], Vec::new());
        let options = PaperOptions {
            page_clip: true,
            ..paper_options()
        };
        let out = expand_paper(&scene, options);
        assert!(out.stats.page_rect.is_some());
        // 框本身保留（在边界上），框外线段被裁掉。
        for segment in &out.segments {
            assert!(segment.x0 <= 100.001 && segment.y0 <= 100.001);
        }
    }
}
