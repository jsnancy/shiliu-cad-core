//! .cads：分块、GPU-ready 的场景格式（v3）。
//! 布局：Header(64) + ChunkIndex(40×N) + ChunkData…
//! ChunkData 内：segments(24B) | texts(32B + 字符串池) | fills（v3 多环记录）
//!
//! 填充记录 v3（多环，even-odd 挖孔）：
//! - 记录头：color u32 / alpha u8 / mask u8 / 保留 u16 / angle f32 / spacing f32 /
//!   ringCount u16 / 保留 u16（固定 20B），随后是 ringCount 个 u32 环偏移（相对 chunk 起点）；
//! - 环点块：每个环 = u32 nPts + nPts×(f32 x, f32 y)。
//!
//! v1/v2 的填充记录固定 24B（nPts u32 + ptsOff u32，单环），读取时按单环兼容。

use std::io;
use std::path::Path;

pub mod fillgeom;

pub const HEADER_SIZE: usize = 64;
pub const CHUNK_INDEX_SIZE: usize = 40;
pub const SEG_SIZE: usize = 24;
pub const TEXT_SIZE: usize = 32;
/// v1/v2 单环填充记录大小；v3 下也是「单环记录头」的大小（20B 固定头 + 1 个环偏移）。
pub const FILL_SIZE: usize = 24;
/// v3 填充记录的固定头长度（不含 4B×ringCount 环偏移）。
pub const FILL_HEADER_BASE: usize = 20;

#[derive(Debug, Clone, Copy, Default)]
pub struct Header {
    pub version: u16,
    pub flags: u16,
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
    pub core_min_x: f32,
    pub core_min_y: f32,
    pub core_max_x: f32,
    pub core_max_y: f32,
    pub cell: f32,
    pub chunk_count: u32,
    pub chunk_index_off: u64,
    pub data_off: u64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ChunkIndex {
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
    pub segs: u32,
    pub texts: u32,
    pub fills: u32,
    pub length: u32,
    /// 相对数据区起点的偏移
    pub off: u64,
}

pub struct Cads {
    pub header: Header,
    pub chunks: Vec<ChunkIndex>,
    data: Vec<u8>,
}

fn rd_u16(b: &[u8], o: usize) -> u16 { u16::from_le_bytes([b[o], b[o + 1]]) }
fn rd_u32_at(data: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]])
}

fn rd_u32(b: &[u8], o: usize) -> u32 { u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) }
fn rd_u64(b: &[u8], o: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[o..o + 8]);
    u64::from_le_bytes(a)
}
fn rd_f32(b: &[u8], o: usize) -> f32 { f32::from_bits(rd_u32(b, o)) }

impl Cads {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::parse(std::fs::read(path)?)
    }

    pub fn parse(data: Vec<u8>) -> io::Result<Self> {
        if data.len() < HEADER_SIZE || &data[0..4] != b"CADS" {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a cads file"));
        }
        let header = Header {
            version: rd_u16(&data, 4),
            flags: rd_u16(&data, 6),
            min_x: rd_f32(&data, 8),
            min_y: rd_f32(&data, 12),
            max_x: rd_f32(&data, 16),
            max_y: rd_f32(&data, 20),
            core_min_x: rd_f32(&data, 24),
            core_min_y: rd_f32(&data, 28),
            core_max_x: rd_f32(&data, 32),
            core_max_y: rd_f32(&data, 36),
            cell: rd_f32(&data, 40),
            chunk_count: rd_u32(&data, 44),
            chunk_index_off: rd_u64(&data, 48),
            data_off: rd_u64(&data, 56),
        };
        if header.version < 1 || header.version > 3 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unsupported version"));
        }
        let n = header.chunk_count as usize;
        let base = header.chunk_index_off as usize;
        if base + n * CHUNK_INDEX_SIZE > data.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated chunk index"));
        }
        let mut chunks = Vec::with_capacity(n);
        for i in 0..n {
            let o = base + i * CHUNK_INDEX_SIZE;
            chunks.push(ChunkIndex {
                min_x: rd_f32(&data, o),
                min_y: rd_f32(&data, o + 4),
                max_x: rd_f32(&data, o + 8),
                max_y: rd_f32(&data, o + 12),
                segs: rd_u32(&data, o + 16),
                texts: rd_u32(&data, o + 20),
                fills: rd_u32(&data, o + 24),
                length: rd_u32(&data, o + 28),
                off: rd_u64(&data, o + 32),
            });
        }
        Ok(Self { header, chunks, data })
    }

    /// 第 i 块的原始字节。
    pub fn chunk_bytes(&self, i: usize) -> &[u8] {
        let c = &self.chunks[i];
        let start = self.header.data_off as usize + c.off as usize;
        &self.data[start..start + c.length as usize]
    }

    /// 第 i 块的线段视图：每段 24B。
    pub fn segs(&self, i: usize) -> &[u8] {
        let c = &self.chunks[i];
        &self.chunk_bytes(i)[..c.segs as usize * SEG_SIZE]
    }

    pub fn total_segs(&self) -> u64 { self.chunks.iter().map(|c| c.segs as u64).sum() }
    pub fn total_texts(&self) -> u64 { self.chunks.iter().map(|c| c.texts as u64).sum() }
    pub fn total_fills(&self) -> u64 { self.chunks.iter().map(|c| c.fills as u64).sum() }

    /// 第 i 块的填充区起点（相对 chunk 起点，即字符串池末尾）。
    ///
    /// 块内布局：segments（segs*24 起） | text 记录（segs*24 起） | 字符串池
    /// （segs*24 + texts*32 起） | fills（字符串池末尾起）。
    fn text_pool_end(bytes: &[u8], segs: usize, texts: usize) -> usize {
        let records_start = segs * SEG_SIZE;
        let pool_start = records_start + texts * TEXT_SIZE;
        let mut end = pool_start;
        for k in 0..texts {
            let rec_start = records_start + k * TEXT_SIZE;
            if rec_start + TEXT_SIZE > bytes.len() {
                break;
            }
            let rec = &bytes[rec_start..rec_start + TEXT_SIZE];
            let len = u32::from(rec[25]) | (u32::from(rec[26]) << 8) | (u32::from(rec[27]) << 16);
            let off = rd_u32_at(rec, 28);
            end = end.max(off as usize + len as usize);
        }
        end
    }

    /// 第 i 块的填充记录视图（v3 多环；v1/v2 旧记录按单环读）。
    pub fn fills(&self, i: usize) -> Vec<FillRecord> {
        let c = &self.chunks[i];
        let bytes = self.chunk_bytes(i);
        let base = Self::text_pool_end(bytes, c.segs as usize, c.texts as usize);
        if self.header.version >= 3 {
            Self::fills_v3(bytes, base, c.fills as usize)
        } else {
            Self::fills_v2(bytes, base, c.fills as usize)
        }
    }

    /// v1/v2 单环填充记录：24B 头（nPts + ptsOff）+ 点数组。
    fn fills_v2(bytes: &[u8], base: usize, count: usize) -> Vec<FillRecord> {
        let mut out = Vec::with_capacity(count);
        for k in 0..count {
            let head = base + k * FILL_SIZE;
            if head + FILL_SIZE > bytes.len() {
                break;
            }
            let color = rd_u32_at(bytes, head);
            let alpha = bytes[head + 4];
            let mask = bytes[head + 5];
            let angle = rd_f32(bytes, head + 8);
            let spacing = rd_f32(bytes, head + 12);
            let n_pts = rd_u32_at(bytes, head + 16) as usize;
            let pts_off = rd_u32_at(bytes, head + 20) as usize;
            let mut points = Vec::with_capacity(n_pts);
            for q in 0..n_pts {
                let o = pts_off + q * 8;
                if o + 8 > bytes.len() {
                    break;
                }
                points.push([rd_f32(bytes, o), rd_f32(bytes, o + 4)]);
            }
            out.push(FillRecord { color, alpha, mask, angle, spacing, rings: vec![points] });
        }
        out
    }

    /// v3 多环填充记录：20B 固定头 + 4B×ringCount 环偏移 + 环点块（u32 nPts + 点列）。
    fn fills_v3(bytes: &[u8], base: usize, count: usize) -> Vec<FillRecord> {
        let mut out = Vec::with_capacity(count);
        let mut head = base;
        'fills: for _ in 0..count {
            if head + FILL_HEADER_BASE > bytes.len() {
                break;
            }
            let ring_count = rd_u16(bytes, head + 16) as usize;
            let Some(head_size) = ring_count.checked_mul(4).and_then(|v| v.checked_add(FILL_HEADER_BASE))
            else {
                break;
            };
            if head + head_size > bytes.len() {
                break;
            }
            let color = rd_u32_at(bytes, head);
            let alpha = bytes[head + 4];
            let mask = bytes[head + 5];
            let angle = rd_f32(bytes, head + 8);
            let spacing = rd_f32(bytes, head + 12);
            let mut rings = Vec::with_capacity(ring_count);
            for r in 0..ring_count {
                let off = rd_u32_at(bytes, head + 20 + r * 4) as usize;
                if off + 4 > bytes.len() {
                    break 'fills;
                }
                let n_pts = rd_u32_at(bytes, off) as usize;
                let mut points = Vec::with_capacity(n_pts.min(bytes.len() / 8));
                for q in 0..n_pts {
                    let o = off + 4 + q * 8;
                    if o + 8 > bytes.len() {
                        break;
                    }
                    points.push([rd_f32(bytes, o), rd_f32(bytes, o + 4)]);
                }
                rings.push(points);
            }
            out.push(FillRecord { color, alpha, mask, angle, spacing, rings });
            head += head_size;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage() {
        assert!(Cads::parse(vec![0u8; 10]).is_err());
        let mut v = vec![0u8; HEADER_SIZE];
        v[0..4].copy_from_slice(b"CADS");
        v[4] = 1;
        let c = Cads::parse(v).unwrap();
        assert_eq!(c.chunks.len(), 0);
    }
}

// ---------------------------------------------------------------------------
// Writer：按 64×64 网格分块写出 v2 文件（Header 64B + ChunkIndex 40B×N + 数据）。
// 段记录 24B 与大端/小端约定与 reader 完全一致；chunk 内暂不写 text/fill。
// ---------------------------------------------------------------------------

/// 场景与分块的浮点包围盒。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Bounds {
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
}

impl Bounds {
    pub fn is_valid(self) -> bool {
        self.min_x.is_finite()
            && self.min_y.is_finite()
            && self.max_x.is_finite()
            && self.max_y.is_finite()
            && self.max_x >= self.min_x
            && self.max_y >= self.min_y
    }

    pub fn width(self) -> f32 {
        self.max_x - self.min_x
    }

    pub fn height(self) -> f32 {
        self.max_y - self.min_y
    }
}

/// 一条世界坐标线段（24B 记录的 f32 视图）。
///
/// `repr(C)` + `Pod`：内存布局与 .cads 里的 24B 记录逐字节一致，
/// 因此可以直接 `cast_slice` 上传 GPU（wasm 直读路径用它避免再复制一份）。
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Segment {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub color: u32,
    pub width: f32,
}

/// 一条世界坐标文本（32B 记录 + 字符串池）。
///
/// 字段口径与 preview 读取端一致：`x/y` 是锚点世界坐标，`h` 是世界字高，
/// `w` 是世界宽度（仅用于视口剔除，不做拉伸），`rot` 是逆时针弧度，
/// `color` 是 0xAARRGGBB，`anchor` 0=左对齐 / 1=居中 / 2=右对齐。
#[derive(Debug, Clone, PartialEq)]
pub struct TextRecord {
    pub x: f32,
    pub y: f32,
    pub h: f32,
    pub w: f32,
    pub rot: f32,
    pub color: u32,
    pub anchor: u8,
    pub text: String,
}

/// 填充多边形（fills 区单条记录，v3 多环：20B 固定头 + 环偏移 + 环点块）。
///
/// `rings[0]` 是外环，其余环按 even-odd 规则挖孔（同一环内也按 even-odd 填充）。
/// 写出时先连续写所有变长记录头（偏移相对 chunk 起点），再连续写环点块
/// （每环 `u32 nPts` + `f32×2` 点）。v2 旧文件读取时按单环还原。
#[derive(Debug, Clone, PartialEq)]
pub struct FillRecord {
    pub color: u32,
    /// 透明度：0=不透明，0xE6=图案填充按参考口径的半透明。
    pub alpha: u8,
    /// 掩码/图案标志（WIPEOUT 等，仅保留）。
    pub mask: u8,
    /// 图案线与 X 轴夹角（弧度）；<=0 时渲染端按 45° 处理。
    pub angle: f32,
    /// 图案线间距（世界单位）；<=0 表示实心填充。
    pub spacing: f32,
    /// 多环边界（世界坐标）：`rings[0]` 外环，其余为孔；环内首尾不重复。
    pub rings: Vec<Vec<[f32; 2]>>,
}

impl FillRecord {
    /// 单环记录的外环点列（v2 语义的便捷视图）；无环时返回空切片。
    pub fn points(&self) -> &[[f32; 2]] {
        self.rings.first().map_or(&[][..], Vec::as_slice)
    }

    /// 环数。
    pub fn ring_count(&self) -> usize {
        self.rings.len()
    }

    /// 所有环的总点数。
    pub fn total_points(&self) -> usize {
        self.rings.iter().map(Vec::len).sum()
    }
}

/// 网格边长（每轴格数），与外部导出一致。
pub const GRID_CELLS: usize = 64;

/// 一个分块：包围盒 + 段列表 + 文本列表 + 填充列表。
#[derive(Debug, Clone, Default)]
pub struct ChunkData {
    pub bounds: Bounds,
    pub segments: Vec<Segment>,
    pub texts: Vec<TextRecord>,
    pub fills: Vec<FillRecord>,
}

/// 写出统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct WriteStats {
    pub chunks: usize,
    pub segs: usize,
    pub texts: usize,
    pub fills: usize,
    pub bytes: u64,
    pub cell: f32,
    pub data_off: u64,
}

/// 把段按中点分配到 64×64 网格；返回按 (y,x) 升序排列的块。
pub fn build_chunks(segments: &[Segment], bounds: Bounds, cells: usize) -> Vec<ChunkData> {
    build_chunks_ext(segments, &[], &[], bounds, cells)
}

/// 空的块包围盒（尚无内容）。
const EMPTY_BOUNDS: Bounds = Bounds {
    min_x: f32::INFINITY,
    min_y: f32::INFINITY,
    max_x: f32::NEG_INFINITY,
    max_y: f32::NEG_INFINITY,
};

#[inline]
fn empty_chunk() -> ChunkData {
    ChunkData {
        bounds: EMPTY_BOUNDS,
        segments: Vec::new(),
        texts: Vec::new(),
        fills: Vec::new(),
    }
}

/// 网格直址分块的上限边长：再大就退回哈希表，避免 `side²` 的块表本身失控。
const GRID_SIDE_LIMIT: i32 = 256;

/// 按 64×64 网格同时分配段与文本（同一格的数据同块），返回按 (y,x) 升序排列的块。
///
/// 常规 `cells=64` 时用 `cells²` 的网格直址：段中点只做一次除法 + 一次数组访存，
/// 取代原先每段一次 `HashMap::entry`（大图 500 万次哈希）。越界单元仍走一个小
/// 哈希表兜底；最终输出按 (y,x) 排序，与旧实现的块顺序逐位一致。
pub fn build_chunks_ext(
    segments: &[Segment],
    texts: &[TextRecord],
    fills: &[FillRecord],
    bounds: Bounds,
    cells: usize,
) -> Vec<ChunkData> {
    let cells = cells.max(1) as f32;
    if segments.is_empty() && texts.is_empty() && fills.is_empty() {
        return Vec::new();
    }
    let w = bounds.width();
    let h = bounds.height();
    let cell = (w.max(h) / cells).max(f32::MIN_POSITIVE);
    let side = if cells as i32 <= GRID_SIDE_LIMIT {
        cells as i32
    } else {
        0
    };
    let mut grid: Vec<ChunkData> = if side > 0 {
        (0..(side as usize) * (side as usize)).map(|_| empty_chunk()).collect()
    } else {
        Vec::new()
    };
    let mut spill: std::collections::HashMap<i64, ChunkData> = std::collections::HashMap::new();
    let cell_of = |x: f64, y: f64| -> (i32, i32) {
        let cx = ((x - bounds.min_x as f64) / cell as f64).floor() as i32;
        let cy = ((y - bounds.min_y as f64) / cell as f64).floor() as i32;
        (cx, cy)
    };
    /// 取 (cx,cy) 对应的块；网格内直址，越界落 spill。
    macro_rules! chunk_at {
        ($cx:expr, $cy:expr) => {{
            let (cx, cy) = ($cx, $cy);
            if cx >= 0 && cy >= 0 && cx < side && cy < side {
                &mut grid[(cy as usize) * (side as usize) + (cx as usize)]
            } else {
                spill
                    .entry(((cy as i64) << 32) | (cx as u32 as i64))
                    .or_insert_with(empty_chunk)
            }
        }};
    }
    for s in segments {
        let mx = (s.x0 as f64 + s.x1 as f64) * 0.5;
        let my = (s.y0 as f64 + s.y1 as f64) * 0.5;
        let (cx, cy) = cell_of(mx, my);
        let chunk = chunk_at!(cx, cy);
        chunk.bounds.min_x = chunk.bounds.min_x.min(s.x0).min(s.x1);
        chunk.bounds.min_y = chunk.bounds.min_y.min(s.y0).min(s.y1);
        chunk.bounds.max_x = chunk.bounds.max_x.max(s.x0).max(s.x1);
        chunk.bounds.max_y = chunk.bounds.max_y.max(s.y0).max(s.y1);
        chunk.segments.push(*s);
    }
    for t in texts {
        let (cx, cy) = cell_of(t.x as f64, t.y as f64);
        let chunk = chunk_at!(cx, cy);
        chunk.bounds.min_x = chunk.bounds.min_x.min(t.x);
        chunk.bounds.min_y = chunk.bounds.min_y.min(t.y);
        chunk.bounds.max_x = chunk.bounds.max_x.max(t.x);
        chunk.bounds.max_y = chunk.bounds.max_y.max(t.y);
        chunk.texts.push(t.clone());
    }
    for f in fills {
        let mut has_point = false;
        let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
        let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
        for ring in &f.rings {
            for p in ring {
                has_point = true;
                min_x = min_x.min(p[0]);
                min_y = min_y.min(p[1]);
                max_x = max_x.max(p[0]);
                max_y = max_y.max(p[1]);
            }
        }
        if !has_point {
            continue;
        }
        let cx = ((min_x as f64 + max_x as f64) * 0.5) as f64;
        let cy = ((min_y as f64 + max_y as f64) * 0.5) as f64;
        let (cx, cy) = cell_of(cx, cy);
        let chunk = chunk_at!(cx, cy);
        chunk.bounds.min_x = chunk.bounds.min_x.min(min_x);
        chunk.bounds.min_y = chunk.bounds.min_y.min(min_y);
        chunk.bounds.max_x = chunk.bounds.max_x.max(max_x);
        chunk.bounds.max_y = chunk.bounds.max_y.max(max_y);
        chunk.fills.push(f.clone());
    }
    let non_empty = |c: &ChunkData| {
        !c.segments.is_empty() || !c.texts.is_empty() || !c.fills.is_empty()
    };
    let mut items: Vec<(i32, i32, ChunkData)> = Vec::new();
    if side > 0 {
        for cy in 0..side {
            for cx in 0..side {
                let index = (cy as usize) * (side as usize) + (cx as usize);
                if non_empty(&grid[index]) {
                    items.push((cy, cx, std::mem::replace(&mut grid[index], empty_chunk())));
                }
            }
        }
    }
    for (key, chunk) in spill {
        if non_empty(&chunk) {
            items.push(((key >> 32) as i32, key as i32, chunk));
        }
    }
    items.sort_by_key(|(y, x, _)| (*y, *x));
    items.into_iter().map(|(_, _, chunk)| chunk).collect()
}

/// 核心窗口直方图的桶数。桶宽 = 轴跨度 / 65536；D 图（x 跨度 48 万）约 7.4 世界单位，
/// 在 1440px 视口下不到 0.05 像素，远低于任何可察觉的取景差异。
const CORE_BINS: usize = 1 << 16;

/// 把一个坐标映射到 `[0, CORE_BINS)` 的桶号。
///
/// `bounds` 已知覆盖全部端点，因此负值只会出现在浮点边界上；`as usize` 对负值饱和到 0，
/// 尾部用 `min` 夹紧，两者合起来保证桶号合法。
#[inline]
fn core_bin(value: f32, min: f64, width: f64) -> usize {
    let slot = ((f64::from(value) - min) / width) as usize;
    slot.min(CORE_BINS - 1)
}

/// 在直方图上找「含 90% 端点的最窄窗口」，返回窗口左右边界的世界坐标。
///
/// 双指针滑窗：`hi` 只增不减，因此整体是 O(CORE_BINS)。窗口边界取桶边界，
/// 相对精确算法的外扩量不超过一个桶宽。
fn hist_window(hist: &[u32], min: f64, width: f64, want: usize) -> (f32, f32) {
    let mut best = (0.0f32, 0.0f32);
    let mut best_span = f64::INFINITY;
    let mut hi = 0usize;
    let mut acc = 0usize;
    for lo in 0..hist.len() {
        while hi < hist.len() && acc < want {
            acc += hist[hi] as usize;
            hi += 1;
        }
        if acc < want {
            break;
        }
        let low = min + lo as f64 * width;
        let high = min + hi as f64 * width;
        let span = high - low;
        if span < best_span {
            best_span = span;
            best = (low as f32, high as f32);
        }
        acc -= hist[lo] as usize;
    }
    best
}

/// 2%–98% 分位核心窗口（含 90% 端点的最窄区间）。
///
/// 旧实现把 x、y 各 6.9M 个坐标值编码成整数全排序再滑窗，D 图要 ~370ms。
/// 这里改成一次桶计数 + 双指针：不排序、不分配 2N 缓冲，单次遍历完成，
/// 代价是窗口边界落在桶边界上（误差 < 一个桶宽，见 [`CORE_BINS`]）。
fn scene_core(chunks: &[ChunkData], bounds: Bounds) -> (f32, f32, f32, f32) {
    let total: usize = chunks.iter().map(|c| c.segments.len() * 2).sum();
    if total == 0 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let min_x = f64::from(bounds.min_x);
    let min_y = f64::from(bounds.min_y);
    let width_x = (f64::from(bounds.max_x) - min_x) / CORE_BINS as f64;
    let width_y = (f64::from(bounds.max_y) - min_y) / CORE_BINS as f64;
    let mut hist_x = vec![0u32; CORE_BINS];
    let mut hist_y = vec![0u32; CORE_BINS];
    for c in chunks {
        for s in &c.segments {
            hist_x[core_bin(s.x0, min_x, width_x)] += 1;
            hist_x[core_bin(s.x1, min_x, width_x)] += 1;
            hist_y[core_bin(s.y0, min_y, width_y)] += 1;
            hist_y[core_bin(s.y1, min_y, width_y)] += 1;
        }
    }
    let want = if total >= 10 { total * 9 / 10 } else { total };
    // 轴跨度为 0（全部端点重合）时直方图没有意义，直接返回该轴的全范围（宽度为 0）。
    let (x0, x1) = if width_x > 0.0 {
        hist_window(&hist_x, min_x, width_x, want)
    } else {
        (bounds.min_x, bounds.max_x)
    };
    let (y0, y1) = if width_y > 0.0 {
        hist_window(&hist_y, min_y, width_y, want)
    } else {
        (bounds.min_y, bounds.max_y)
    };
    (x0, y0, x1, y1)
}

/// 与 .cads 文件头完全一致的 [`Header`]（含 9/10 分位核心窗口与网格 cell）。
///
/// wasm 直读路径不生成 .cads 字节，但仍要用这份 header —— 相机取景（core bbox）
/// 与 `.cads` 路径必须逐位一致，否则同一张图两条路径的初始视角会不同。
pub fn header_for(chunks: &[ChunkData], bounds: Bounds) -> Header {
    let cell = (bounds.width().max(bounds.height()) / GRID_CELLS as f32).max(f32::MIN_POSITIVE);
    let (core_min_x, core_min_y, core_max_x, core_max_y) = scene_core(chunks, bounds);
    Header {
        version: 3,
        flags: 0,
        min_x: bounds.min_x,
        min_y: bounds.min_y,
        max_x: bounds.max_x,
        max_y: bounds.max_y,
        core_min_x,
        core_min_y,
        core_max_x,
        core_max_y,
        cell,
        chunk_count: chunks.len() as u32,
        chunk_index_off: HEADER_SIZE as u64,
        data_off: HEADER_SIZE as u64 + chunks.len() as u64 * CHUNK_INDEX_SIZE as u64,
    }
}

/// 写 .cads（v2）。`bounds` 是 header 的 min/max；core 由段端点自动计算。
///
/// 文件内容由 [`write_cads_bytes`] 生成；wasm（无 std::fs）直接用内存版。
pub fn write_cads(
    path: impl AsRef<Path>,
    chunks: &[ChunkData],
    bounds: Bounds,
) -> io::Result<WriteStats> {
    let (out, stats) = write_cads_bytes(chunks, bounds)?;
    std::fs::write(path, &out)?;
    Ok(stats)
}

/// 内存版 .cads（v2）：返回完整字节 + 写出统计，与 [`write_cads`] 逐字节一致。
///
/// 供 wasm 这类没有文件系统的目标用：`dwg-rs` 展开后先拼成 .cads，再交给
/// `cads::Cads::parse`，从而与 native `--tocads` 走同一条分块/序列化路径。
pub fn write_cads_bytes(
    chunks: &[ChunkData],
    bounds: Bounds,
) -> io::Result<(Vec<u8>, WriteStats)> {
    if chunks.len() > u32::MAX as usize {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "too many chunks"));
    }
    if !bounds.is_valid() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid bounds"));
    }
    let hdr = header_for(chunks, bounds);
    let cell = hdr.cell;
    let n = chunks.len();
    let data_off = hdr.data_off;
    let total_segs: usize = chunks.iter().map(|c| c.segments.len()).sum();
    let total_texts: usize = chunks.iter().map(|c| c.texts.len()).sum();
    let total_fills: usize = chunks.iter().map(|c| c.fills.len()).sum();
    let total_text_bytes: usize = chunks.iter().flat_map(|c| c.texts.iter()).map(|t| t.text.len()).sum();
    let mut data = Vec::with_capacity(total_segs * SEG_SIZE + total_texts * TEXT_SIZE + total_text_bytes);
    let mut index = Vec::with_capacity(n);
    let mut off = 0u64;
    for c in chunks {
        let start = off;
        for s in &c.segments {
            data.extend_from_slice(&s.x0.to_le_bytes());
            data.extend_from_slice(&s.y0.to_le_bytes());
            data.extend_from_slice(&s.x1.to_le_bytes());
            data.extend_from_slice(&s.y1.to_le_bytes());
            data.extend_from_slice(&s.color.to_le_bytes());
            data.extend_from_slice(&s.width.to_le_bytes());
            off += SEG_SIZE as u64;
        }
        // 文本记录按 32B 连续写入，随后紧跟字符串池；strOff 相对 chunk 起点。
        let records_start = c.segments.len() * SEG_SIZE + c.texts.len() * TEXT_SIZE;
        let mut pool = Vec::new();
        for t in &c.texts {
            let str_off = (records_start + pool.len()) as u32;
            let len = t.text.len().min(0x00FF_FFFF);
            data.extend_from_slice(&t.x.to_le_bytes());
            data.extend_from_slice(&t.y.to_le_bytes());
            data.extend_from_slice(&t.h.to_le_bytes());
            data.extend_from_slice(&t.w.to_le_bytes());
            data.extend_from_slice(&t.rot.to_le_bytes());
            data.extend_from_slice(&t.color.to_le_bytes());
            data.push(t.anchor);
            let l = len as u32;
            data.push((l & 0xFF) as u8);
            data.push(((l >> 8) & 0xFF) as u8);
            data.push(((l >> 16) & 0xFF) as u8);
            data.extend_from_slice(&str_off.to_le_bytes());
            if len < t.text.len() {
                pool.extend_from_slice(&t.text.as_bytes()[..len]);
            } else {
                pool.extend_from_slice(t.text.as_bytes());
            }
            off += TEXT_SIZE as u64;
        }
        data.extend_from_slice(&pool);
        off += pool.len() as u64;
        // 填充区（v3 多环）：先连续写变长记录头（20B 固定头 + 4B×ringCount 环偏移，
        // 偏移相对 chunk 起点），再连续写环点块（每环 u32 nPts + f32×2 点）。
        let fills_off = off - start;
        let header_bytes: usize = c
            .fills
            .iter()
            .map(|f| FILL_HEADER_BASE + 4 * f.rings.len())
            .sum();
        let mut next_ring = (fills_off as usize + header_bytes) as u32;
        let mut points = Vec::new();
        for f in &c.fills {
            data.extend_from_slice(&f.color.to_le_bytes());
            data.push(f.alpha);
            data.push(f.mask);
            data.extend_from_slice(&[0u8, 0u8]);
            data.extend_from_slice(&f.angle.to_le_bytes());
            data.extend_from_slice(&f.spacing.to_le_bytes());
            data.extend_from_slice(&(f.rings.len() as u16).to_le_bytes());
            data.extend_from_slice(&[0u8, 0u8]);
            for ring in &f.rings {
                data.extend_from_slice(&next_ring.to_le_bytes());
                next_ring += 4 + (ring.len() * 8) as u32;
            }
            for ring in &f.rings {
                points.extend_from_slice(&(ring.len() as u32).to_le_bytes());
                for p in ring {
                    points.extend_from_slice(&p[0].to_le_bytes());
                    points.extend_from_slice(&p[1].to_le_bytes());
                }
            }
        }
        data.extend_from_slice(&points);
        off += (header_bytes + points.len()) as u64;
        index.push((c, start, off - start));
    }
    let mut out = Vec::with_capacity(data_off as usize + data.len());
    out.extend_from_slice(b"CADS");
    out.extend_from_slice(&hdr.version.to_le_bytes());
    out.extend_from_slice(&hdr.flags.to_le_bytes());
    for v in [
        hdr.min_x,
        hdr.min_y,
        hdr.max_x,
        hdr.max_y,
        hdr.core_min_x,
        hdr.core_min_y,
        hdr.core_max_x,
        hdr.core_max_y,
        hdr.cell,
    ] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&hdr.chunk_count.to_le_bytes());
    out.extend_from_slice(&hdr.chunk_index_off.to_le_bytes());
    out.extend_from_slice(&hdr.data_off.to_le_bytes());
    for (c, start, len) in &index {
        for v in [c.bounds.min_x, c.bounds.min_y, c.bounds.max_x, c.bounds.max_y] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&(c.segments.len() as u32).to_le_bytes());
        out.extend_from_slice(&(c.texts.len() as u32).to_le_bytes());
        out.extend_from_slice(&(c.fills.len() as u32).to_le_bytes());
        out.extend_from_slice(&(*len as u32).to_le_bytes());
        out.extend_from_slice(&start.to_le_bytes());
    }
    out.extend_from_slice(&data);
    let stats = WriteStats {
        chunks: n,
        segs: total_segs,
        texts: total_texts,
        fills: total_fills,
        bytes: out.len() as u64,
        cell,
        data_off,
    };
    Ok((out, stats))
}

/// 便捷入口：直接从段列表构建分块并写出。
pub fn write_segments(
    path: impl AsRef<Path>,
    segments: &[Segment],
    bounds: Bounds,
) -> io::Result<WriteStats> {
    let chunks = build_chunks(segments, bounds, GRID_CELLS);
    write_cads(path, &chunks, bounds)
}

#[cfg(test)]
mod writer_tests {
    use super::*;

    fn seg(x0: f32, y0: f32, x1: f32, y1: f32) -> Segment {
        Segment { x0, y0, x1, y1, color: 0xFFFFFFFF, width: 0.0 }
    }

    #[test]
    fn writes_and_parses_back() {
        let segs = vec![
            seg(0.0, 0.0, 10.0, 0.0),
            seg(10.0, 0.0, 10.0, 10.0),
            seg(-5.0, 5.0, 5.0, 5.0),
        ];
        let bounds = Bounds { min_x: -5.0, min_y: 0.0, max_x: 10.0, max_y: 10.0 };
        let path = std::env::temp_dir().join("cads_writer_test.cads");
        let stats = write_segments(&path, &segs, bounds).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let cads = Cads::parse(bytes).unwrap();
        assert_eq!(cads.header.version, 3);
        assert_eq!(cads.header.chunk_count as usize, cads.chunks.len());
        assert_eq!(cads.total_segs(), segs.len() as u64);
        assert_eq!(stats.segs, segs.len());
        assert_eq!(stats.bytes, std::fs::metadata(&path).unwrap().len());
        assert_eq!(cads.header.min_x, bounds.min_x);
        assert_eq!(cads.header.max_x, bounds.max_x);
        let mut count = 0usize;
        for i in 0..cads.chunks.len() {
            let b = cads.segs(i);
            assert_eq!(b.len() % SEG_SIZE, 0);
            assert_eq!(b.len(), cads.chunks[i].segs as usize * SEG_SIZE);
            count += b.len() / SEG_SIZE;
        }
        assert_eq!(count, segs.len());
        assert!(cads.chunks.len() >= 2);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn empty_scene_is_valid() {
        let path = std::env::temp_dir().join("cads_writer_empty.cads");
        let bounds = Bounds { min_x: 0.0, min_y: 0.0, max_x: 1.0, max_y: 1.0 };
        let stats = write_segments(&path, &[], bounds).unwrap();
        assert_eq!(stats.chunks, 0);
        assert_eq!(stats.segs, 0);
        let cads = Cads::parse(std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(cads.chunks.len(), 0);
        assert_eq!(cads.header.data_off, HEADER_SIZE as u64);
        let _ = std::fs::remove_file(&path);
    }

    /// 内存版必须与写文件版逐字节一致（wasm 直解依赖这一点）。
    #[test]
    fn write_cads_bytes_matches_file() {
        let segs = vec![seg(0.0, 0.0, 10.0, 0.0), seg(10.0, 0.0, 10.0, 10.0)];
        let texts = vec![txt(2.0, 3.0, "内存版")];
        let bounds = Bounds { min_x: 0.0, min_y: 0.0, max_x: 10.0, max_y: 10.0 };
        let chunks = build_chunks_ext(&segs, &texts, &[], bounds, GRID_CELLS);
        let (mem, mem_stats) = write_cads_bytes(&chunks, bounds).unwrap();
        let path = std::env::temp_dir().join("cads_writer_bytes.cads");
        let file_stats = write_cads(&path, &chunks, bounds).unwrap();
        let file = std::fs::read(&path).unwrap();
        assert_eq!(mem, file);
        assert_eq!(mem_stats.bytes, file_stats.bytes);
        assert_eq!(mem_stats.segs, file_stats.segs);
        assert!(Cads::parse(mem).is_ok());
        let _ = std::fs::remove_file(&path);
    }

    fn txt(x: f32, y: f32, s: &str) -> TextRecord {
        TextRecord {
            x,
            y,
            h: 2.5,
            w: 10.0,
            rot: 0.5,
            color: 0xFFFFFFFF,
            anchor: 1,
            text: s.to_string(),
        }
    }

    #[test]
    fn texts_roundtrip_matches_preview_layout() {
        let segs = vec![seg(0.0, 0.0, 1.0, 0.0), seg(100.0, 100.0, 101.0, 100.0)];
        let texts = vec![
            txt(0.5, 0.0, "标题栏"),
            txt(100.0, 100.0, "房间 A101\n面积 45.2"),
            txt(-2.0, 3.0, "by"),
        ];
        let bounds = Bounds { min_x: -5.0, min_y: -5.0, max_x: 110.0, max_y: 110.0 };
        let chunks = build_chunks_ext(&segs, &texts, &[], bounds, GRID_CELLS);
        assert!(chunks.iter().any(|c| !c.texts.is_empty()));
        let path = std::env::temp_dir().join("cads_writer_texts.cads");
        let stats = write_cads(&path, &chunks, bounds).unwrap();
        assert_eq!(stats.texts, texts.len());
        let cads = Cads::parse(std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(cads.total_texts(), texts.len() as u64);
        let mut seen = Vec::new();
        for i in 0..cads.chunks.len() {
            let c = cads.chunks[i];
            let bytes = cads.chunk_bytes(i);
            assert_eq!(bytes.len(), c.length as usize);
            let base = c.segs as usize * SEG_SIZE;
            let end = base + c.texts as usize * TEXT_SIZE;
            assert!(end <= bytes.len(), "文本记录越界");
            for k in 0..c.texts as usize {
                let o = base + k * TEXT_SIZE;
                let x = rd_f32(bytes, o);
                let y = rd_f32(bytes, o + 4);
                let h = rd_f32(bytes, o + 8);
                let w = rd_f32(bytes, o + 12);
                let rot = rd_f32(bytes, o + 16);
                let color = rd_u32(bytes, o + 20);
                let anchor = bytes[o + 24];
                let len = bytes[o + 25] as usize | (bytes[o + 26] as usize) << 8 | (bytes[o + 27] as usize) << 16;
                let str_off = rd_u32(bytes, o + 28) as usize;
                assert!(str_off + len <= bytes.len(), "字符串越界");
                let text = String::from_utf8(bytes[str_off..str_off + len].to_vec()).unwrap();
                seen.push((x, y, h, w, rot, color, anchor, text));
            }
        }
        assert_eq!(seen.len(), texts.len());
        assert!(seen.iter().any(|(_, _, h, _, rot, color, anchor, t)| {
            *h == 2.5 && *rot == 0.5 && *color == 0xFFFFFFFF && *anchor == 1 && t == "标题栏"
        }));
        assert!(seen.iter().any(|(_, _, _, _, _, _, _, t)| t == "房间 A101\n面积 45.2"));
        // 文本位置必须进入块包围盒，否则 preview 会剔除文字块。
        let chunk_with_text = chunks.iter().find(|c| c.texts.iter().any(|t| t.text == "标题栏")).unwrap();
        assert!(chunk_with_text.bounds.min_x <= 0.5 && chunk_with_text.bounds.min_y <= 0.0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fills_roundtrip_matches_reader() {
        let segs = vec![seg(0.0, 0.0, 1.0, 0.0)];
        let texts = vec![txt(0.5, 0.0, "填充")];
        let fills = vec![
            FillRecord {
                color: 0xFFFFFFFF,
                alpha: 0xE6,
                mask: 0,
                angle: 0.0,
                spacing: 4.0,
                rings: vec![
                    vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 0.0]],
                    vec![[2.0, 2.0], [2.0, 4.0], [4.0, 4.0], [4.0, 2.0]],
                ],
            },
            FillRecord {
                color: 0xFF00FF00,
                alpha: 0,
                mask: 0,
                angle: 0.0,
                spacing: 0.0,
                rings: vec![vec![[1.0, 1.0], [2.0, 1.0], [2.0, 2.0]]],
            },
            // 空环（写成 nPts=0）也要能原样往返，读取端不丢记录。
            FillRecord {
                color: 0xFF0000FF,
                alpha: 0,
                mask: 0,
                angle: 0.0,
                spacing: 0.0,
                rings: vec![Vec::new(), vec![[5.0, 5.0], [6.0, 5.0], [6.0, 6.0]]],
            },
        ];
        let bounds = Bounds { min_x: -5.0, min_y: -5.0, max_x: 12.0, max_y: 12.0 };
        let chunks = build_chunks_ext(&segs, &texts, &fills, bounds, GRID_CELLS);
        let total: usize = chunks.iter().map(|c| c.fills.len()).sum();
        assert_eq!(total, fills.len());
        let path = std::env::temp_dir().join("cads_writer_fills.cads");
        let stats = write_cads(&path, &chunks, bounds).unwrap();
        assert_eq!(stats.fills, fills.len());
        let cads = Cads::parse(std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(cads.header.version, 3);
        assert_eq!(cads.total_fills(), fills.len() as u64);
        let mut got: Vec<(u32, u8, f32, Vec<Vec<[f32; 2]>>)> = Vec::new();
        for i in 0..cads.chunks.len() {
            for f in cads.fills(i) {
                got.push((f.color, f.alpha, f.spacing, f.rings));
            }
        }
        assert_eq!(got.len(), fills.len());
        assert!(got.iter().any(|(color, alpha, spacing, rings)| {
            *color == 0xFFFFFFFF
                && *alpha == 0xE6
                && *spacing == 4.0
                && rings.len() == 2
                && rings[0].len() == 4
                && rings[1] == vec![[2.0, 2.0], [2.0, 4.0], [4.0, 4.0], [4.0, 2.0]]
        }));
        assert!(got.iter().any(|(color, alpha, _, rings)| {
            *color == 0xFF00FF00
                && *alpha == 0
                && rings == &vec![vec![[1.0, 1.0], [2.0, 1.0], [2.0, 2.0]]]
        }));
        assert!(got.iter().any(|(color, _, _, rings)| {
            *color == 0xFF0000FF && rings.len() == 2 && rings[0].is_empty() && rings[1].len() == 3
        }));
        let _ = std::fs::remove_file(&path);
    }

    /// v2 旧文件（单环 24B 记录）必须仍按单环读出来。
    #[test]
    fn reads_legacy_v2_single_ring_fill() {
        let points = vec![[1.0f32, 2.0], [11.0, 2.0], [11.0, 12.0], [1.0, 2.0]];
        let mut bytes = vec![0u8; HEADER_SIZE + CHUNK_INDEX_SIZE];
        bytes[0..4].copy_from_slice(b"CADS");
        bytes[4..6].copy_from_slice(&2u16.to_le_bytes());
        bytes[8..12].copy_from_slice(&0f32.to_le_bytes());
        bytes[12..16].copy_from_slice(&0f32.to_le_bytes());
        bytes[16..20].copy_from_slice(&12f32.to_le_bytes());
        bytes[20..24].copy_from_slice(&12f32.to_le_bytes());
        bytes[40..44].copy_from_slice(&1f32.to_le_bytes());
        bytes[44..48].copy_from_slice(&1u32.to_le_bytes());
        bytes[48..56].copy_from_slice(&(HEADER_SIZE as u64).to_le_bytes());
        bytes[56..64].copy_from_slice(&((HEADER_SIZE + CHUNK_INDEX_SIZE) as u64).to_le_bytes());
        let ci = HEADER_SIZE;
        bytes[ci..ci + 4].copy_from_slice(&1f32.to_le_bytes());
        bytes[ci + 4..ci + 8].copy_from_slice(&2f32.to_le_bytes());
        bytes[ci + 8..ci + 12].copy_from_slice(&11f32.to_le_bytes());
        bytes[ci + 12..ci + 16].copy_from_slice(&12f32.to_le_bytes());
        bytes[ci + 24..ci + 28].copy_from_slice(&1u32.to_le_bytes()); // fills
        let chunk_len = FILL_SIZE + points.len() * 8;
        bytes[ci + 28..ci + 32].copy_from_slice(&(chunk_len as u32).to_le_bytes());
        let mut rec = Vec::new();
        rec.extend_from_slice(&0xFF00FF00u32.to_le_bytes());
        rec.push(0xE6);
        rec.push(0);
        rec.extend_from_slice(&[0u8, 0u8]);
        rec.extend_from_slice(&0f32.to_le_bytes());
        rec.extend_from_slice(&3f32.to_le_bytes());
        rec.extend_from_slice(&(points.len() as u32).to_le_bytes());
        rec.extend_from_slice(&(FILL_SIZE as u32).to_le_bytes());
        for p in &points {
            rec.extend_from_slice(&p[0].to_le_bytes());
            rec.extend_from_slice(&p[1].to_le_bytes());
        }
        bytes.extend_from_slice(&rec);
        let cads = Cads::parse(bytes).unwrap();
        assert_eq!(cads.header.version, 2);
        let fills = cads.fills(0);
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].ring_count(), 1);
        assert_eq!(fills[0].points(), points.as_slice());
        assert!((fills[0].spacing - 3.0).abs() < 1e-6);
        assert_eq!(fills[0].alpha, 0xE6);
    }
}
