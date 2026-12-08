# dwg-rs

用 Rust 实现 DWG 解析器，当前覆盖容器读取、段数据装配、对象图索引导航、
LINE / ARC / CIRCLE / LWPOLYLINE 四类实体的几何解码，以及把这些实体
细分后直接写出 `.cads`（v2）文件。

1. **容器层读取**：识别版本（AC1015=R2000、AC1018=R2004、AC1021=R2007、
   AC1024=R2010、AC1032=R2018），解析 R2004+ 的页表 / SectionInfo 段表、
   R2000 的段目录、R2007 的索引页；列出每个 section 的名字、声明大小、
   单页上限、压缩方式、页数、页偏移与压缩字节和。
2. **段数据装配**：按页表把每个数据页解压、拼接、截断，得到段的完整解压
   字节（`load_section`）。R2004/R2010 在 8 个本机样图上已逐字节交叉验证；
   R2000 直接按目录切片；R2007 数据页（RS251+R21/AES）只保留接口。
3. **对象图索引**：装配 `AcDb:Handles` 得到句柄→对象偏移索引，解析
   `AcDb:Classes` 得到类号→类名，扫描 `AcDb:AcDbObjects` 的对象记录头
   （长度、句柄、类型码），并做分类统计。
4. **实体几何**：从对象记录头继续按版本布局解码公共实体头（句柄、颜色、
   图层引用、线型、挤出方向等），再解码 LINE、ARC、CIRCLE、LWPOLYLINE
   的几何字段；提供 OCS→WCS 变换（默认挤出方向为恒等变换）。
5. **`.cads` 直出**：把四类实体按屏幕弦高容差细分成线段（LINE 1 段、圆/弧按
   `0.35px / 视口缩放`、LWPOLYLINE 展开 bulge 弧并处理闭合），按 64×64 网格分块，写出
   `.cads` v2（24 字节/段，header/chunk index 与 CADS 渲染器一致），不依赖
   外部导出工具。
6. **颜色层**：解析实体 ACI / 真彩 / BYLAYER / BYBLOCK，读取 LAYER 表颜色，
   用完整 256 色 ACI 调色板把每段写成 `0xAARRGGBB`。
7. **线型/线宽/细节**：解析实体 lineweight/LTYPE 引用，按 LAYER 线宽与
   LINETYPE 名称把虚线展开成短实段，细分弦高由视口缩放决定，TEXT 的
   插入点/字高/旋转随图元直出。

**仍未做**：LINETYPE 对象名称/图案的完整位流解析（当前用记录内 UTF-16
名称 + 常见名称图案表，LTSCALE 按 bbox/500 估计）、完整类 DSL、MINSERT
行列阵列、ATTRIB/SEQEND 属性、CRC 严格校验、R2007 数据页与 AES、
R2000 真实样本验证。

```bash
cargo run -p dwg-rs -- <file.dwg>                                  # 容器 section 表
cargo run -p dwg-rs -- <file.dwg> --section AcDb:AcDbObjects      # 装配一个段
cargo run -p dwg-rs -- <file.dwg> --sections                      # 装配所有有效段
cargo run -p dwg-rs -- <file.dwg> --objects                       # 句柄索引 + 类表 + 对象统计
cargo run -p dwg-rs -- <file.dwg> --entities                      # 四类实体数量 + 前 10 条样例
cargo run -p dwg-rs -- <file.dwg> --entities-json                 # 逐条实体 JSON（stdout）
cargo run -p dwg-rs -- <file.dwg> --tocads out.cads               # 模型空间展开 → 细分 → .cads v2
cargo run -p dwg-rs -- <file.dwg> --tocads out.cads --reference-bulge  # 对照参考实现的负 bulge 大弧行为
cargo run -p dwg-rs -- <file.dwg> --section AcDb:Header --out /tmp/header.bin
cargo run -p dwg-rs -- <file.dwg> --sections --out-dir /tmp/sections
cargo test -p dwg-rs
```

约定：不支持的版本、损坏文件、读不到文件、段装配/对象扫描失败都会打印
原因并**退出 0**，便于批量遍历目录；只有命令行用法错误退出 2。

## 输出示例

容器层：

```text
文件：~/示例文件/AC-02-D_t8.dwg
大小：6458048 字节
版本：AC1024（R2010）  容器：R2004+ 页表/SectionInfo
页表：pageMapAddress=0x627B60 sectionMapID=488 页表条目=487
容器头：appVersion=0 codepage=1024
段表：14 项（有效 13 项，另有 1 个全零占位条目）
[ 0] <全零占位条目>（size=0, pages=0，不是有效 section）
[ 1] AcDb:FileDepList         size=2894       max_decomp=2944       codec=1 encoded=- pages=1 packed=2944
...
[ 7] AcDb:AcDbObjects         size=13697204   max_decomp=29696      codec=2 encoded=- pages=462 packed=6275023
```

对象图：

```text
句柄索引：115238 条（前 20 条）
  [ 0] handle=1        offset=0x4
  [ 1] handle=2        offset=0x9AE1F4
  ...
类表：99 个条目，99 个有名称（前 30 个）
  [ 0]   500 -> ACDBDICTIONARYWDFLT
  [ 1]   501 -> ACDBPLACEHOLDER
  ...
对象：115238 个（索引 115238 条，解析失败 0 条），类号 116 个，总耗时 17.11 ms
对象类型 Top 20：
  0x013 LINE                        50709  (44.0%)
  0x04D LWPOLYLINE                  12182  (10.6%)
  0x04F XRECORD                     10930  (9.5%)
  0x02A DICTIONARY                   4772  (4.1%)
  0x011 ARC                          4233  (3.7%)
  ...
```

实体：

```text
实体：67998 条（目标 67998，失败 0），版本 R2010，总耗时 50.27 ms
  LINE         50709
  ARC           4233
  CIRCLE         874
  LWPOLYLINE   12182
LINE 前 10 条：
  handle=58       layer=6      color=BYLAYER    extrusion=[0.000,0.000,1.000] Line { start: [-84694.4034531587, 73034.23124141448, 0.0], end: [-59943.09554585311, 73034.23124141448, 0.0] }
  ...
```

## 数据结构

```rust
pub struct DwgInfo {
    pub version: DwgVersion,          // AC1015=R2000, AC1018=R2004, AC1021=R2007, AC1024=R2010...
    pub file_len: usize,
    pub header: Option<r2004::Header>, // 仅 R2004+：解密后的 0x6C 头字段
    pub layout: Layout,                // 索引来源
    pub sections: Vec<SectionInfo>,
    pub notes: Vec<String>,
}

pub enum Layout {
    R2000 { descriptor_offset: u64, section_count: usize },
    PageMapped { page_map_addr: u64, section_map_id: u32, page_count: usize },
    R2007 { page_map_file_offset: u64, page_count: usize, sections_amount: u64 },
}

pub struct SectionInfo {
    pub name: String,
    pub size: u64,                  // 解压后声明大小
    pub max_decompressed_size: u32, // R2004+ 单页最大解压尺寸
    pub compressed: u32,            // R2004+ codec：0=不压缩 1=store 2=LZ77
    pub section_id: u32,
    pub encrypted: u32,
    pub encoded: Option<u64>,       // 仅 R2007 段表
    pub pages: Vec<SectionPageInfo>,
}

pub struct SectionPageInfo {
    pub page_id: u64,
    pub data_size: u64,             // R2004+ 页描述里的 data_size；R2007 为解压尺寸
    pub offset: u64,                // 页的真实物理偏移
    pub packed_size: Option<u64>,   // R2004+ 从 32 字节页头读出
    pub compressed_size: Option<u64>, // R2007 段表的压缩尺寸（未解密）
}
```

对象图：

```rust
pub struct ObjectRef { pub handle: u64, pub offset: u32 }

pub struct ClassInfo {
    pub class_number: u16,
    pub item_class_id: u16,
    pub name: Option<String>,
}

pub struct ObjectEntry {
    pub handle: u64,
    pub offset: u32,      // 对象记录在 AcDb:AcDbObjects 段内的字节偏移
    pub type_code: u16,   // 类号（R2010+ 走 UMC+OT，旧版走 BS）
    pub size: u32,        // MS 声明的记录体字节数（不含 2 字节尾部 CRC）
}

pub struct ScanResult {
    pub references: usize,      // 句柄索引条数
    pub entries: Vec<ObjectEntry>,
    pub failed: usize,          // 偏移/位流非法的记录数（不 panic）
}
```

实体几何：

```rust
pub struct EntityGeom {
    pub handle: u64,
    pub kind: EntityKind,          // LINE / ARC / CIRCLE / LWPOLYLINE
    pub layer: u64,                // LAYER 对象句柄
    pub color: EntityColor,        // ACI 索引，或真彩色
    pub extrusion: [f64; 3],       // OCS 法向量
    pub thickness: f64,
    pub geometry: Geometry,        // WCS 几何（已做 OCS→WCS）
    pub raw_geometry: Geometry,    // OCS 原始值（用于与参考实现对比）
}

pub enum Geometry {
    Line { start: [f64; 3], end: [f64; 3] },
    Arc { center: [f64; 3], radius: f64, start_angle: f64, end_angle: f64 },
    Circle { center: [f64; 3], radius: f64 },
    LwPolyline {
        vertices: Vec<[f64; 2]>,
        bulges: Vec<f64>,
        closed: bool,
        const_width: f64,
        widths: Vec<[f64; 2]>,
        elevation: f64,
    },
}
```

API：

```rust
/// 按名字装配段；解析失败为 io::ErrorKind::InvalidData，
/// R2007 数据页为 io::ErrorKind::Unsupported。
pub fn load_section(data: &[u8], name: &str) -> std::io::Result<Vec<u8>>;

pub const OBJECTS_SECTION: &str = "AcDb:AcDbObjects";
// "AcDb:Objects" / "Objects" 会归一为上面的标准名。

pub fn parse_object_map(data: &[u8]) -> io::Result<Vec<ObjectRef>>;
pub fn parse_classes(data: &[u8], version: DwgVersion) -> io::Result<Vec<ClassInfo>>;
pub fn scan_objects(
    objects_data: &[u8],
    refs: &[ObjectRef],
    r2010_plus: bool,
) -> io::Result<ScanResult>;

pub fn decode_entities(data: &[u8]) -> io::Result<Vec<EntityGeom>>;
pub fn decode_entities_with_stats(data: &[u8]) -> io::Result<(Vec<EntityGeom>, DecodeStats)>;

pub fn crc16_arc(seed: u16, data: &[u8]) -> u16; // CRC-16/ARC（0xA001）

// 细分与 .cads 直出
pub fn tessellate(entities: &[EntityGeom], options: TessOptions) -> Vec<cads::Segment>;
pub fn tessellate_with_stats(entities: &[EntityGeom], options: TessOptions)
    -> (Vec<cads::Segment>, TessStats);
pub fn write_segments(path, segments, bounds) -> io::Result<cads::WriteStats>;
pub const DWG_CRC_SEED: u16 = 0xC0C1;
pub const R2000_OBJECT_CRC_SEED: u16 = 0x0000;
```

模块划分：

| 模块 | 职责 |
| --- | --- |
| `version.rs` | 魔术串 → `DwgVersion` → 容器家族（R13/R14/R2000、R2004+、R2007） |
| `container/r2004.rs` | LCG 头解密、页表、SectionInfo 段表、页头解密、system section LZ77、段装配 |
| `container/r2000.rs` | 0x15 段目录（record_no/offset/size，9 字节/条）与段切片 |
| `container/r2007.rs` | 第二头部 RS 去交织、R21 系统页、页表与段表；数据页装配留接口 |
| `crc.rs` | CRC-16/ARC（0xA001）表驱动实现 |
| `section.rs` | 版本路由 → 各容器的 `load_named_section` |
| `lz77.rs` | Autodesk LZ77 变体解压（用于索引页与业务数据页） |
| `bitstream.rs` | DWG 位流读取：MS/UMC/OT/BS/BL/RC/RS/RL/TV/TU |
| `objectmap.rs` | `AcDb:Handles` 差分块 → 句柄索引 |
| `classes.rs` | `AcDb:Classes` 头部探测、条目、类名字符串流 |
| `objects.rs` | 对象记录头扫描、类型名表、分类统计 |
| `entities.rs` | 公共实体头、四类图元字段、颜色/图层句柄、OCS→WCS |
| `tess.rs` | 四类实体最小细分器、OCS 平面离散、`.cads` 段与统计 |

### 对象记录头

`AcDb:Handles` 段是若干大端 u16 长度块，块负载为
`(handle 增量, offset 增量)` 的模块化字符对；块长度 2 表示终止块，块尾部
2 字节 CRC 不计入长度。每个块内增量从 0 累加。

对象记录：

1. MS 记录体长度（15 位组，续组位 0x8000）；
2. R2010+ 再读 UMC 句柄流长度；记录体位长 = `长度*8 + UMC 字段位数`；
3. R2010+ 对象类型 = `UMC`（句柄）+ `OT`（类型码）；旧版 = `BS`（类型码）；
4. 记录头之后进入公共实体头（见下）。

### 实体几何解码

四类图元共用同一套公共实体头，顺序为：

1. R2010+ 无流内 objSize；R2004 候选布局可能先读 RL objSize；
2. 主句柄 H；
3. EED 链（BS 长度，0 结束；每项 H + RCS）；
4. 可选的 picture 数据；
5. `BB` 实体模式、`BL` reactors、xdic 缺失位；
6. 颜色（BYLAYER / BYBLOCK / ACI / 真彩色）；
7. 线型比例 `BD`、线型/打印样式/材质标志；
8. 阴影标志、视觉样式、可见性 `BS`、线宽 `RC`；
9. 图元字段；
10. 末尾回溯句柄流读取图层引用（失败时回退为 0）。

图元字段：

| 类型 | 字段 |
| --- | --- |
| LINE | 起点 RD，终点 DD，z 非零时再读 z 起止；厚度 BT；挤出方向 BE |
| CIRCLE | 中心 3BD、半径 BD、厚度 BT、挤出方向 BE |
| ARC | 同 CIRCLE，再读起始角/终止角 BD（起始角异常时按参考实现的容错分支重试） |
| LWPOLYLINE | Flags（bit1=闭合）、常量宽/标高/厚度 BD、挤出方向 3BD、顶点数 BL、首点 RD/RD、后续 DD/DD、凸度表、宽度对、顶点 ID 跳过 |

坐标约定：Rust 的 `EntityGeom::raw_geometry` 保存 OCS 原始值，与参考实现
逐项一致；`EntityGeom::geometry` 额外应用 OCS→WCS 变换（默认法向量
`(0,0,1)` 时为恒等），供渲染使用。

## 验证

### 单元 / 集成测试

`cargo test -p dwg-rs`：**58 个测试全过**（46 单元 + 3 直出 + 2 实体黄金 + 7 集成），覆盖：

- 版本识别、LCG 已知向量、页表/段表/页头边界；
- LZ77 / R21 的已知向量往返与截断错误不 panic；
- CRC-16/ARC 标准校验值 `"123456789" → 0xBB3D`、链式计算；
- R2000 合成段目录装配、R2007 数据页明确返回 `Unsupported`；
- 位流 MS/BS/OT/UMC 与 BB/RD/BD/3BD/DD/BT/BE/BLL/H 的按位向量；
- 句柄索引的差分块、负偏移与坏块；
- 类表哨兵、类名评分与坏数据不 panic；
- 对象记录头解析、非法偏移计失败不 panic；
- OCS 默认恒等、绕 Z 轴 180° 的法向量变换；
- 8 个样图的 Objects 段长度 + CRC16 黄金断言；
- 8 个样图的对象总数、对象中类号数、类表命名数与类型 Top 黄金断言；
- 8 个样图四类实体的总数 + 前 50 条几何指纹（求和/平方和，相对容差
  1e-9）与 AC-02-D 首条 LINE 的精确坐标断言。

### 与交叉验证结果对齐

- 32/32 个关键段（8 文件 × Header/Classes/Handles/AcDbObjects）
  `cmp` **逐字节一致**；
- 8 个文件全部 **101/101 个非空段** 的 `len + CRC16` 一致；
- 8 个样图的 Objects 解压后总字节 **28,103,027**，全部等于段声明大小；
- 8 个文件的对象总数、对象中类号数、类表命名数、每类对象数量全部一致；
- 8 个文件的对象类型分布 Top 20 与交叉验证结果一致；
- 8 个文件的句柄索引前 50 条逐条一致；
- 8 个样图 **101,077 条** LINE/ARC/CIRCLE/LWPOLYLINE 实体（逐文件
  67,998 / 11,983 / 7,973 / 790 / 497 / 10,093 / 573 / 1,770）逐条比对
  handle、图层、颜色、挤出方向、厚度与几何参数，数值容差 1e-6 下
  **101,077/101,077 全部一致**（一致率 100%）。

OCS 说明：参考实现只保存挤出方向、不做 OCS→WCS，所以对比使用 Rust 的
`raw_geometry`。8 个样图中非默认挤出方向的实体数为 AC-02-D 340、
AC-02-ES 1、AC-02-M 3、AC-02-N 1，其余文件为 0；这些实体的原始坐标与
参考实现一致，Rust 的 WCS 结果是额外的渲染能力。

### 8 个样图实测（release 构建；单次测量，耗时存在波动）

对象扫描（`--objects`）：

| 文件 | 对象总数 | 对象类号数 | 类表命名数 | 耗时 |
| --- | ---: | ---: | ---: | ---: |
| AC-02-D_t8.dwg | 115,238 | 116 | 99 | 17.73 ms |
| AC-02-ES_t8.dwg | 33,678 | 98 | 86 | 4.20 ms |
| AC-02-M_t8.dwg | 21,081 | 108 | 89 | 3.60 ms |
| AC-02-N_t8.dwg | 2,728 | 74 | 83 | 0.63 ms |
| DG9洞门加固4种布桩.dwg | 1,537 | 51 | 20 | 0.32 ms |
| cityD-ICS-001_….dwg | 16,320 | 52 | 26 | 2.11 ms |
| cityC-plan.dwg | 17,798 | 45 | 7 | 1.13 ms |
| station-out.dwg | 21,818 | 55 | 58 | 3.59 ms |

四类实体（`--entities`）：

| 文件 | LINE | ARC | CIRCLE | LWPOLYLINE | 耗时 |
| --- | ---: | ---: | ---: | ---: | ---: |
| AC-02-D_t8.dwg | 50,709 | 4,233 | 874 | 12,182 | 50.27 ms |
| AC-02-ES_t8.dwg | 7,524 | 96 | 20 | 4,343 | 7.29 ms |
| AC-02-M_t8.dwg | 5,035 | 196 | 65 | 2,677 | 5.73 ms |
| AC-02-N_t8.dwg | 557 | 41 | 19 | 173 | 0.69 ms |
| DG9洞门加固4种布桩.dwg | 235 | 5 | 154 | 103 | 0.41 ms |
| cityD-ICS-001_….dwg | 9,158 | 391 | 46 | 498 | 4.56 ms |
| cityC-plan.dwg | 398 | 36 | 1 | 138 | 1.25 ms |
| station-out.dwg | 1,335 | 270 | 17 | 148 | 4.19 ms |

各文件 Top 5 类型：

| 文件 | Top 5（类号 名称 数量） |
| --- | --- |
| AC-02-D | 0x13 LINE 50709、0x4D LWPOLYLINE 12182、0x4F XRECORD 10930、0x2A DICTIONARY 4772、0x11 ARC 4233 |
| AC-02-ES | 0x13 LINE 7524、0x1F9 TCH_TEXT 4430、0x4D LWPOLYLINE 4343、0x07 INSERT 3577、0x4F XRECORD 2662 |
| AC-02-M | 0x13 LINE 5035、0x4D LWPOLYLINE 2677、0x43 APPID 1617、0x1C 3DFACE 1606、0x1F9 TCH_TEXT 1114 |
| AC-02-N | 0x13 LINE 557、0x01 TEXT 290、0x2A DICTIONARY 212、0x4F XRECORD 194、0x1C 3DFACE 177 |
| DG9洞门加固 | 0x01 TEXT 258、0x13 LINE 235、0x0A VERTEX_2D 160、0x12 CIRCLE 154、0x4D LWPOLYLINE 103 |
| cityD | 0x13 LINE 9158、0x0A VERTEX_2D 4471、0x4D LWPOLYLINE 498、0x11 ARC 391、0x07 INSERT 290 |
| cityC | 0x0A VERTEX_2D 16417、0x13 LINE 398、0x06 SEQEND 247、0x0F POLYLINE_2D 246、0x4D LWPOLYLINE 138 |
| station-out | 0x0A VERTEX_2D 19157、0x13 LINE 1335、0x11 ARC 270、0x4D LWPOLYLINE 148、0x01 TEXT 141 |

## 实现范围与偏差（重要）

1. **实体只覆盖四类图元**：LINE、ARC、CIRCLE、LWPOLYLINE 已解码；TEXT、
   INSERT、块表/层表/字典等对象仍只做记录头统计。字段布局按版本硬编码，
   尚未接入完整类 DSL；`ObjectEntry::size` 不含尾部 CRC。
2. **CRC 只计算、不阻断**：每段打印的 CRC16/ARC 是对**解压后字节**计算的
   诊断值（seed 0xC0C1），用于交叉验证，不是 DWG 内嵌校验。R13/R14/R2000
   的位流 CRC16 原语已就绪（seed 0xC0C1 / 对象图 0），但本机没有 R2000
   实样，未在真实位流上验证。
3. **R2004+ system section 的 u32 校验字段未校验**：8 个样图上尝试过
   CRC32 IEEE / Castagnoli / Koopman、Adler32、CRC16 多种 seed，均与
   system section 头 +16 的字段不匹配；读路径不校验，记录为
   「未校验、不阻断」。
4. **R2007 没有真实 AC1021 样图**：RS 去交织、R21、第二头部只有生成向量
   与单元测试；数据页装配（RS251 + R21，必要时 AES）与实体解码未实现，
   明确返回 `Unsupported`。
5. **R2000 没有真实样图**：8 个样图全是 R2004+；R2000 只有合成目录单元
   测试。AC1032（R2018）识别有单测，但同样没有样图。
6. 解密后的 0x80 头前 6 字节实测为 `AcFssF` 而非版本串，因此不做版本
   一致性校验；版本以文件最前面的明文魔术串为准。
7. `load_section` 对「声明尺寸大于实际装配长度」直接返回错误，便于尽早
   暴露页表/解压问题；本机 8 个样图全部命中声明尺寸。
8. **类表兼容 R2004/R2007/R2010+ 三种布局**：8 个样图（R2004/R2010）
   全部命中；R2007 布局只有单元测试，无实样。
9. **`--entities-json` 对 LWPOLYLINE 做参考口径归一化**：参考实现不导出
   LWPOLYLINE 的 extrusion/thickness，JSON 中这两项输出默认值
   `(0,0,1)`/`0` 并省略空 widths，便于逐项比对；Rust API 内保留真实
   位流值。
10. **OCS→WCS 是超出参考实现的能力**：参考实现不转换，Rust 默认法向量
    输出与原始坐标一致；非默认法向量时 `geometry` 为变换后坐标，
    `raw_geometry` 仍保留 OCS 值。

## 块实例展开与 `.cads` 直出（阶段六）

`--tocads` 现在按模型空间（entmode=2）展开 INSERT，再细分写出 `.cads` v2：

- 解码 INSERT：块头句柄、插入点、X/Y/Z 缩放、旋转、挤出方向、属性标志；
- 以 owner 建立块定义表（BLOCK_HEADER 句柄 → 实体/嵌套 INSERT）；
- 从模型空间实体和 INSERT 出发递归展开，深度上限 12、展开实体预算
  2,000,000，按块头路径做环检测；超预算截断并在输出中报告；
- 变换顺序为缩放 → 旋转 → 平移（与参考实现一致）；块内实体先细分，
  再逐点应用仿射变换；
- 负 bulge 默认按数学正确的小弧处理；`--reference-bulge` 可复现参考实现
  把负 bulge 当大弧的行为，仅用于和外部导出做段数/截图对照。

### 8 个样图展开后直出结果（2026-12-02 历史口径：1° 角上限）

> 下表记录的是细分还受 1° 硬角上限支配时的直出结果，保留作对比基线。
> 当前口径（弦高容差 0.35px / 视口缩放）见下文「细分改由屏幕容差驱动」。

| 文件 | 模型空间实体(展开) | 细分段数 | bbox | 总耗时 |
| --- | ---: | ---: | --- | ---: |
| AC-02-D_t8 | 164,940 | 1,186,807 | (-343559,-239982)-(139276,297952) | 139.7 ms |
| AC-02-ES_t8 | 407,375 | 2,080,676 | (-93919,-535059)-(1271039,75334) | 172.7 ms |
| AC-02-M_t8 | 13,926 | 101,379 | (-283449,-122651)-(315151,105413) | 17.2 ms |
| AC-02-N_t8 | 210 | 331 | (29692,26268)-(223192,85668) | 1.2 ms |
| DG9洞门加固 | 802 | 14,530 | (1663,1602)-(2143,1652) | 1.7 ms |
| cityD | 10,726 | 22,055 | (161189,-242199)-(682081,-97855) | 6.6 ms |
| cityC | 542 | 6,991 | (40494256,3502969)-(40502016,3525226) | 2.4 ms |
| station-out | 34 | 214 | (40485052,3507480)-(40485152,3507842) | 5.0 ms |

以上均为默认的小弧行为；`--reference-bulge` 下的段数见对比一节。

### 与外部导出的差异（阶段六验收边界）

参考实现的 `scene.Load` 先展开模型空间再导出四类实体，AC-02-D 得到
**1,401,851 段**；本实现默认（小弧）为 **1,186,807 段**（-15.3%），
`--reference-bulge`（复现参考的负 bulge 大弧）为 **1,438,146 段**
（+2.6%）。差异几乎全部在 LWPOLYLINE：LINE/CIRCLE 逐类精确一致，
ARC 相差 0.01%，LWPOLYLINE 的小弧/大弧约定不同。

具体依据：

- 参考 `TessLwPolyline` 对负 bulge 计算 `a1=a0+θ` 后再走 `TessArc`，
  `TessArc` 对跨度 `mod 2π` 归一，于是负 bulge 被画成 `2π-|θ|` 的**大弧**；
  本实现按 CAD 语义画 `|θ|` 的小弧。参考的约定在几何上是错的，但在它的
  所有导出里都一致，因此段数、截图会与本实现不同；`--reference-bulge`
  专门用来验证这一点。
- 参考 AC-02-D 的 4 类 bbox 出现 4.98M 量级的极值，来自块
  201506→246963→246922 中一个极端 bulge 的 LWP 被参考大弧公式放大；
  本实现正确几何的 bbox 到 29.8 万，属于合理范围。两者 bbox 不能逐值
  相等，但除这类病态记录外，块实例的位置、缩放、旋转逐项一致。
- 参考块表与本实现块表在 AC-02-D 上分别有 1,240 / 979 个键；抽查缺失
  块均为空块或只含 EntBlockLike，模型空间 INSERT 的变换参数（位置、
  缩放、旋转、块头）逐项一致。

### 截图对照

```bash
cargo run -p dwg-rs -- <file.dwg> --tocads /tmp/direct.cads --reference-bulge
cargo run -p cads-gpu --bin preview -- /tmp/direct.cads
```

对照时建议用 `--center/--scale/--zoom` 聚焦同一块区域；块实例的位置与
外形一致，负 bulge 的弧段在默认模式下会比参考短（这是有意的正确行为）。

## 颜色层（阶段七）

`.cads` 的 `color` 字段为 `0xAARRGGBB`，直出时按下面的链路解析：

1. 实体颜色：真彩色优先；否则 ACI；`BYLAYER(256)` 查 LAYER 表；
   `BYBLOCK(0)` 继承父 INSERT 的颜色，非块内实体回退白色。
2. 图层颜色：解析 `AcDb:AcDbLayers`（LAYER 类型 `0x33`）记录的 CMC 颜色。
   R2010+ 按确定布局读取；R2004/R2007 在记录前部扫描句柄，并按 8 种 CMC
   候选布局评分。CMC 的低 24 位 ≤0xFF 视为 ACI 索引形（例如
   `0xC3000007` 即 ACI 7），>0xFF 才是真彩 RGB。
3. ACI 调色板完整实现：1–9 标准色、10–249 的 24 色相×10 明暗带、
   250–255 灰阶；`ACI 7` 输出白色。

AC-02-D 的 1,354 条 LAYER 记录与参考实现逐条一致（索引/颜色/开关状态），
DG9 的 11 条也全部一致。8 图直出的主色统计（RGB 占比）：

| 文件 | 前 3 主色 |
| --- | --- |
| AC-02-D_t8 | #992E63 29.6%、#00FFFF 28.9%、#808080 12.1% |
| AC-02-ES_t8 | #992E63 52.2%、#00FFFF 8.2%、#808080 7.4% |
| AC-02-M_t8 | #992E63 31.2%、#FF00FF 22.6%、#FFFFFF 15.6% |
| AC-02-N_t8 | #00FF00 63.4%、#152247 18.4%、#FFFFFF 18.1% |
| DG9洞门加固 | #FFFFFF 54.3%、#FF0000 43.4%、#00FFFF 1.9% |
| cityD | #FFFFFF 98.6%、#808080 0.6%、#00FFFF 0.4% |
| cityC | #FFFF00 84.2%、#FF0000 9.4%、#FF4000 3.0% |
| station-out | #04300C 84.1%、#00FF00 6.5%、#000100 5.6% |

AC-02-D 的 `preview` 与 `/tmp/cadref/01.png` 对照：块图框为绿色、块内
文字/符号为洋红、尺寸标注为黄/红、部分线为白色，主色类别一致；差异在
渲染器背景（本实现预览为深色底、CAD 快速看图为白底）以及 TEXT/HATCH
等非四类图元不参与直出。

## 线型、线宽与细节精度（阶段八）

- **线型**：`linetypes.rs` 扫描 `AcDb:AcDbObjects` 中类型码 `0x39` 的记录，
  按位读取前 64 字节内的第一个合理 UTF-16 名称；名称常被截断，因此用前缀
  匹配常见图案（CENTER/PHANTOM/DASHDOT/HIDDEN/DOT/DASHED/ISO）。实体
  `ltype` 句柄优先，`BYLAYER` 取图层；导出时按图案正/负/零展开成实/空/点。
  参考图纸的 LTSCALE 通常远大于 1，直出时按整体 bbox/2000 缩放图案。
  限制：R2010 的 LTYPE 名称/图案在记录的字符串流里，当前启发式只能稳定
  命中一部分常见名称；BYLAYER 图层 ltype 句柄仍在定位（暂为 0），因此
  虚线展开是尽力而为，表格边框/中心线可能仍显示为实线。
- **线宽**：实体公共头 RC lineweight 映射到毫米表（0–23 → 0–2.11 mm，
  29=BYLAYER 取 LAYER flag0 位 5..9，30=0，31=默认 0.25 mm）；LWPOLYLINE
  常量宽度/逐段宽度写入 `Segment.width`（世界单位）。AC-02-D 绝大多数段
  宽度 0.25/0.75/1.0 mm，厚线 5/8 mm 来自 LWP 宽度。
- **精度**：段数由弦高容差唯一决定，容差取 `0.35px / 视口缩放`（`tess::SCREEN_TOLERANCE_PX`）。
  原先的 `ARC_STEP_LIMIT`/`CIRCLE_STEP_LIMIT`（实际是 1°，注释却写 3°/5°）已删除——
  这个硬下限让半径小于 `26300 × 容差` 的圆弧无法变粗，`chord_tolerance` 因此完全失效：
  实测把容差从 0 扫到 50000，D 图段数恒为 18,917,850。求包围盒也不再跑一趟真实细分，
  改用 `tess::entity_bounds` 解析求解（旧实现那一趟按 `dash_scale = 1.0` 把虚线切成
  1891 万段，只为算一个 bbox）。
- **TEXT**：`entities/text.rs` 解 TEXT/MTEXT 的插入点、字高、旋转、宽度
  因子与字符串区；直出只依赖渲染侧已有的 height/rotation 支持。

### 细分改由屏幕容差驱动（2026-12-08）

细分不再有角下限，只按屏幕弦高 `0.35px / scale` 出段；`Scene::expand` 的容差依次取
`tess.scale`、`ExpandOptions.viewport` 拟合缩放、`diag/2000` 三种口径。首趟求包围盒
改为解析计算，不再真实细分。解码侧 `decode_scene_parts` 把已解压的对象段与对象表
一并返回，`Scene::decode` 不再为 `parse_linetypes` 重做一遍解压与扫描。

7 张真图最终直出（默认小弧 + 屏幕容差 + 虚线缩放，单次测量）：

| 文件 | 展开实体 | 段数 | 文件大小 | 总耗时 |
| --- | ---: | ---: | ---: | ---: |
| AC-02-D_t8 | 165,474 | 353,266 | 9.3 MB | 213 ms |
| AC-02-ES_t8 | 407,375 | 765,520 | 18.9 MB | 164 ms |
| AC-02-M_t8 | 13,977 | 56,093 | 1.5 MB | 26 ms |
| AC-02-N_t8 | 210 | 331 | 30 KB | 3 ms |
| DG9洞门加固 | 844 | 1,560 | 60 KB | 5 ms |
| GD5-控制中心构成图 | 10,726 | 26,819 | 862 KB | 17 ms |
| 车站轮廓线 | 34 | 214 | 509 KB | 19 ms |

与上表（1° 角上限口径）相比，段数降到 1/5.8（D）到 1/10.1（ES）、1/5.7（M）；
`--tocads` 端到端 D 从 1350 ms 降到 213 ms、ES 从 2407 ms 降到 164 ms。
`cityD`/`cityC`/`station-out` 三张样图本机缺失，未纳入本表。

虚线展开相对关虚线（`DWGRS_NO_DASH=1`）的增量在 1° 口径下测得：AC-02-D +36,759 段
（+1.08%）、ES +72,298（+1.46%）、M +27,677（+9.49%）；LAYER 的 ltype 句柄已按句柄流末尾
精确解析（AC-02-D 1354/1354 与参考一致）；但本图绝大多数图层是
CONTINUOUS(21)，所以线段主体仍为实线；LTYPE 名称已从对象字符串区读出（201/201 条），图案字段覆盖 143 条
（DOT/DOTE/CENTER/HIDDEN/DASH 等；其余 58 条为 CONTINUOUS/BYLAYER/ByBlock
等无图案或零长度图案），HIDDEN/DASH 的精确 dash 数组已能命中。

## 下一阶段计划

### 阶段 7：更多实体与属性

1. MINSERT 的行列数/间距阵列展开，ATTRIB/SEQEND 属性挂接；
2. 以同样的「公共头 + 硬编码字段表」方式扩展 TEXT、MTEXT、POLYLINE/
   VERTEX、SPLINE、ELLIPSE、HATCH 等常用实体；
3. 实现块表/层表/字典等容器对象，把 owner/指针字段解成对象引用；
4. 每个类型都用样图逐对象比对，并把黄金结果固化成测试。

### 阶段 8：CRC 严格模式与 R2007

- R13/R14/R2000：按 CRC-16/ARC（0xA001，seed 0xC0C1）在位流记录边界
  校验；默认只告警，`--strict` 才阻断。
- R2004+：继续反推 system section 头 +16 / 页头 CRC 的覆盖范围与初值。
- R2007：实现数据页 RS251 去交织 + R21，声明加密的页走 AES；补真实
  AC1021 样本验证。

风险判断：

- **实体字段表仍会持续膨胀**：不同版本的公共头/图元字段有差异，建议按
  类型增量实现，每类都保留样图黄金结果。
- **块实例展开已覆盖几何**，但属性、动态块、MINSERT 阵列仍是后续工作；
  病态 bulge 记录需要保留「正确几何优先」的策略，不要为了对齐参考而改错。
- **R2007/AES 独立**：与 R2004/R2010 主路径解耦，可在实体与对象图稳定后
  再做。


### 阶段 6：INSERT 展开与更多实体

1. 解码 INSERT（块名、插入点、缩放、旋转、阵列），按块表把块定义实例化
   到模型空间；再做嵌套块与属性（ATTRIB）；
2. 以同样的「公共头 + 硬编码字段表」方式扩展 TEXT、MTEXT、POLYLINE/
   VERTEX、SPLINE、ELLIPSE、HATCH 等常用实体；
3. 实现块表/层表/字典等容器对象，把 owner/指针字段解成对象引用；
4. 每个类型都用样图逐对象比对，并把黄金结果固化成测试。

### 阶段 7：CRC 严格模式与 R2007

- R13/R14/R2000：按 CRC-16/ARC（0xA001，seed 0xC0C1）在位流记录边界
  校验；默认只告警，`--strict` 才阻断。
- R2004+：继续反推 system section 头 +16 / 页头 CRC 的覆盖范围与初值。
- R2007：实现数据页 RS251 去交织 + R21，声明加密的页走 AES；补真实
  AC1021 样本验证。

风险判断：

- **实体字段表仍会持续膨胀**：不同版本的公共头/图元字段有差异，建议按
  类型增量实现，每类都保留样图黄金结果。
- **对象图是下一块硬骨头**：句柄索引已就绪，难点在字段级引用语义、
  块表遍历顺序与循环对象图。
- **R2007/AES 独立**：与 R2004/R2010 主路径解耦，可在实体与对象图稳定后
  再做。
