//! ASCII DXF 解析：HEADER / TABLES / BLOCKS / ENTITIES。
//!
//! 解析策略是「按段读记录」：每条组码 0 记录收集到下一个 0 之前的所有对，
//! 再按实体类型取字段。未知段（CLASSES/OBJECTS/ACDSDATA）整体跳过；未知
//! 实体只计数（[`DocStats::unknown`]），不影响其他实体。
//!
//! 容错点：末尾换行、BOM、CRLF、`ENDTAB` 缺失、`ENDBLK` 缺失、文件截断在
//! ENTITIES 中间（遇到 EOF 直接收尾）。数值解析用 [`crate::token::parse_f64`]，
//! 非法值按缺失处理。

use std::path::Path;

use crate::error::{DxfError, Result};
use crate::model::*;
use crate::token::{parse_f64, parse_i64, Record, Tokenizer};

/// 解析内存中的整份 DXF 文本。
pub fn parse_str(text: &str) -> Result<Doc> {
    let mut tok = Tokenizer::new(text)?;
    let mut doc = Doc::default();
    doc.stats.pairs = tok.pair_count();
    parse_sections(&mut tok, &mut doc)?;
    Ok(doc)
}

/// 解析字节（非 UTF-8 字节按替换字符处理，ASCII DXF 正常不受影响）。
pub fn parse_bytes(bytes: &[u8]) -> Result<Doc> {
    let text = String::from_utf8_lossy(bytes);
    parse_str(&text)
}

/// 读取并解析文件。
pub fn parse_file(path: impl AsRef<Path>) -> Result<Doc> {
    let path = path.as_ref();
    let bytes = std::fs::read(path)
        .map_err(|e| DxfError::io(format!("reading {}: {e}", path.display())))?;
    parse_bytes(&bytes)
}

fn parse_sections(tok: &mut Tokenizer<'_>, doc: &mut Doc) -> Result<()> {
    loop {
        if tok.is_done() {
            return Ok(());
        }
        let pair = tok.next_pair().expect("checked is_done");
        if pair.code != 0 {
            // ENTITIES/BLOCKS 段内漏掉 ENDSEC 时可能出现游离对，跳过即可。
            continue;
        }
        let keyword = pair.value.trim().to_ascii_uppercase();
        match keyword.as_str() {
            "SECTION" => {
                let Some(name_pair) = tok.next_pair() else {
                    return Ok(());
                };
                if name_pair.code != 2 {
                    return Err(DxfError::new(
                        name_pair.line,
                        format!(
                            "expected section name (group code 2), found code {}",
                            name_pair.code
                        ),
                    ));
                }
                let name = name_pair.value.trim().to_ascii_uppercase();
                doc.stats.sections.push(name.clone());
                match name.as_str() {
                    "HEADER" => parse_header(tok, doc)?,
                    "TABLES" => parse_tables(tok, doc)?,
                    "BLOCKS" => parse_blocks(tok, doc)?,
                    "ENTITIES" => {
                        let entities =
                            parse_entities_until(tok, &["ENDSEC"], &mut doc.stats)?;
                        doc.entities = entities;
                    }
                    _ => {
                        tok.skip_to_endsec()?;
                    }
                }
            }
            "EOF" => return Ok(()),
            _ => {}
        }
    }
}

fn parse_header(tok: &mut Tokenizer<'_>, doc: &mut Doc) -> Result<()> {
    // HEADER 段不是「0 开头的记录」结构：9 $VAR 后面直接跟值对，
    // 直到遇到组码 0 的 ENDSEC。
    loop {
        let Some(peek) = tok.peek() else { return Ok(()) };
        if peek.code == 0 {
            let _ = tok.read_record()?;
            return Ok(());
        }
        let Some(var_pair) = tok.next_pair() else { return Ok(()) };
        if var_pair.code != 9 {
            continue;
        }
        let var = var_pair.value.trim().to_ascii_uppercase();
        let mut values = Vec::new();
        while let Some(next) = tok.peek() {
            if next.code == 9 || next.code == 0 {
                break;
            }
            values.push(tok.next_pair().expect("peeked"));
        }
        match var.as_str() {
            "$ACADVER" => {
                if let Some(v) = find_str(&values, 1) {
                    doc.version = Some(v.to_string());
                }
            }
            "$INSUNITS" => {
                if let Some(v) = find_i64(&values, 70) {
                    doc.insunits = v as i32;
                }
            }
            "$LTSCALE" => {
                if let Some(v) = find_f64(&values, 40) {
                    if v > 0.0 {
                        doc.ltscale = Some(v);
                    }
                }
            }
            "$EXTMIN" => {
                if let Some(p) = point_slice(&values, 10, 20) {
                    doc.extmin = Some(p);
                }
            }
            "$EXTMAX" => {
                if let Some(p) = point_slice(&values, 10, 20) {
                    doc.extmax = Some(p);
                }
            }
            _ => {}
        }
    }
}

fn parse_tables(tok: &mut Tokenizer<'_>, doc: &mut Doc) -> Result<()> {
    let mut table = String::new();
    loop {
        if tok.is_done() {
            return Ok(());
        }
        let rec = tok.read_record()?;
        let keyword = rec.code().to_ascii_uppercase();
        match keyword.as_str() {
            "ENDSEC" | "EOF" => return Ok(()),
            "TABLE" => {
                table = rec.name(2).unwrap_or("").to_ascii_uppercase();
            }
            "ENDTAB" => table.clear(),
            "LAYER" if table == "LAYER" => {
                let Some(name) = rec.name(2) else { continue };
                if name.is_empty() {
                    continue;
                }
                let layer = Layer {
                    name: name.to_string(),
                    color: rec.i32(62).unwrap_or(7),
                    linetype: rec
                        .name(6)
                        .unwrap_or("CONTINUOUS")
                        .to_ascii_uppercase(),
                    true_color: nonzero_u32(rec.i64(420).map(|v| v as u32)),
                    lineweight: rec.i32(370),
                    flags: rec.i32(70).unwrap_or(0),
                };
                doc.layers.insert(name.to_ascii_uppercase(), layer);
            }
            "LTYPE" if table == "LTYPE" => {
                let Some(name) = rec.name(2) else { continue };
                if name.is_empty() {
                    continue;
                }
                let pattern: Vec<f64> = rec
                    .all(49)
                    .filter_map(parse_f64)
                    .collect();
                let ltype = Linetype {
                    name: name.to_string(),
                    description: rec.name(3).unwrap_or("").to_string(),
                    pattern,
                };
                doc.ltypes.insert(name.to_ascii_uppercase(), ltype);
            }
            _ => {}
        }
    }
}

fn parse_blocks(tok: &mut Tokenizer<'_>, doc: &mut Doc) -> Result<()> {
    loop {
        if tok.is_done() {
            return Ok(());
        }
        let rec = tok.read_record()?;
        let keyword = rec.code().to_ascii_uppercase();
        match keyword.as_str() {
            "ENDSEC" | "EOF" => return Ok(()),
            "BLOCK" => {
                let Some(name) = rec.name(2) else { continue };
                let base = point(&rec, 10, 20).unwrap_or([0.0, 0.0]);
                let flags = rec.i32(70).unwrap_or(0);
                let layer = rec.name(8).unwrap_or("0").to_string();
                // 匿名块 "*U" 或布局块 *Model_Space 都保留原名，场景层按引用查找。
                let entities = parse_entities_until(tok, &["ENDBLK"], &mut doc.stats)?;
                let block = Block {
                    name: name.to_string(),
                    base,
                    flags,
                    layer,
                    entities,
                };
                doc.blocks.insert(name.to_ascii_uppercase(), block);
                doc.stats.blocks += 1;
            }
            _ => {}
        }
    }
}

/// 读实体记录，直到遇到 `stops` 里的关键字（消费该记录）或 EOF。
fn parse_entities_until(
    tok: &mut Tokenizer<'_>,
    stops: &[&str],
    stats: &mut DocStats,
) -> Result<Vec<Entity>> {
    let mut out = Vec::new();
    loop {
        if tok.is_done() {
            return Ok(out);
        }
        let rec = tok.read_record()?;
        let keyword = rec.code().to_ascii_uppercase();
        if stops.iter().any(|s| keyword == *s) || keyword == "EOF" {
            return Ok(out);
        }
        match keyword.as_str() {
            "" | "SEQEND" => {}
            "POLYLINE" => {
                if let Some(entity) = polyline(tok, &rec, stats)? {
                    push_entity(&mut out, entity, stats);
                }
            }
            "INSERT" => {
                let attribs = parse_attribs(tok, &rec)?;
                let mut insert = insert_from(&rec);
                insert.attribs = attribs;
                push_entity(
                    &mut out,
                    Entity {
                        common: common_of(&rec),
                        geom: Geom::Insert(insert),
                    },
                    stats,
                );
            }
            _ => {
                if let Some(geom) = geom_from(&rec, stats) {
                    push_entity(
                        &mut out,
                        Entity {
                            common: common_of(&rec),
                            geom,
                        },
                        stats,
                    );
                }
            }
        }
    }
}

fn push_entity(out: &mut Vec<Entity>, entity: Entity, stats: &mut DocStats) {
    stats.entities += 1;
    out.push(entity);
}

/// 公共属性：句柄、图层、颜色（420 > 62）、线型、线宽、不可见。
fn common_of(rec: &Record<'_>) -> Common {
    let true_color = nonzero_u32(rec.i64(420).map(|v| v as u32));
    let color = match true_color {
        Some(rgb) => ColorSpec::True(rgb),
        None => rec
            .i32(62)
            .map(ColorSpec::from_aci)
            .unwrap_or(ColorSpec::ByLayer),
    };
    Common {
        handle: rec.name(5).map(|s| s.to_string()),
        layer: rec.name(8).unwrap_or("0").trim().to_string(),
        linetype: rec.name(6).unwrap_or("").trim().to_ascii_uppercase(),
        color,
        ltscale: rec.f64(48),
        lineweight: rec.i32(370),
        invisible: rec.i32(60).is_some_and(|v| v & 1 != 0),
    }
}

fn insert_from(rec: &Record<'_>) -> InsertEnt {
    let mut insert = InsertEnt {
        name: rec.name(2).unwrap_or("").to_string(),
        pos: point(rec, 10, 20).unwrap_or([0.0, 0.0]),
        scale: [
            rec.f64(41).unwrap_or(1.0),
            rec.f64(42).unwrap_or(1.0),
            rec.f64(43).unwrap_or(1.0),
        ],
        rotation_deg: rec.f64(50).unwrap_or(0.0),
        ..InsertEnt::default()
    };
    if let (Some(cols), Some(rows)) = (rec.i32(70), rec.i32(71)) {
        if cols > 1 || rows > 1 {
            insert.columns = cols.max(1);
            insert.rows = rows.max(1);
            insert.column_spacing = rec.f64(44).unwrap_or(0.0);
            insert.row_spacing = rec.f64(45).unwrap_or(0.0);
        }
    }
    insert
}

/// 消费 INSERT 后面的 ATTRIB 记录（以 SEQEND 结束）。
fn parse_attribs(tok: &mut Tokenizer<'_>, _insert_rec: &Record<'_>) -> Result<Vec<Entity>> {
    let mut attribs = Vec::new();
    loop {
        let Some(peek) = tok.peek() else { break };
        if peek.code != 0 {
            break;
        }
        let keyword = peek.value.trim().to_ascii_uppercase();
        match keyword.as_str() {
            "ATTRIB" => {
                let rec = tok.read_record()?;
                attribs.push(Entity {
                    common: common_of(&rec),
                    geom: Geom::Text(text_like(&rec, 74)),
                });
            }
            "SEQEND" => {
                let _ = tok.read_record();
                break;
            }
            _ => break,
        }
    }
    Ok(attribs)
}

/// POLYLINE + 后续 VERTEX 记录；返回 `(common, Geom::Polyline)`。
fn polyline(
    tok: &mut Tokenizer<'_>,
    rec: &Record<'_>,
    stats: &mut DocStats,
) -> Result<Option<Entity>> {
    let flags = rec.i32(70).unwrap_or(0);
    let mut vertices = Vec::new();
    loop {
        if tok.is_done() {
            break;
        }
        let vrec = tok.read_record()?;
        let keyword = vrec.code().to_ascii_uppercase();
        match keyword.as_str() {
            "VERTEX" => {
                if let Some(p) = point(&vrec, 10, 20) {
                    vertices.push(Vertex {
                        p,
                        bulge: vrec.f64(42).unwrap_or(0.0),
                    });
                }
            }
            "SEQEND" | "EOF" => break,
            _ => {
                // 不是 VERTEX：把记录退回，交给上层实体循环。
                tok.unread(vrec.pairs.len());
                break;
            }
        }
    }
    // 3D 网格/多面网格（bit4/bit5/bit6）不是可渲染的折线，跳过。
    if flags & (16 | 32 | 64) != 0 {
        *stats.unknown.entry("POLYLINE(mesh)".into()).or_default() += 1;
        return Ok(None);
    }
    if vertices.len() < 2 {
        return Ok(None);
    }
    Ok(Some(Entity {
        common: common_of(rec),
        geom: Geom::Polyline {
            vertices,
            closed: flags & 1 != 0,
            is_3d: flags & 8 != 0,
        },
    }))
}

/// 从一条记录解析几何；未知类型只记统计。
fn geom_from(rec: &Record<'_>, stats: &mut DocStats) -> Option<Geom> {
    let keyword = rec.code().to_ascii_uppercase();
    let geom = match keyword.as_str() {
        "LINE" => {
            let p0 = point(rec, 10, 20)?;
            let p1 = point(rec, 11, 21)?;
            Geom::Line { p0, p1 }
        }
        "CIRCLE" => {
            let center = point(rec, 10, 20)?;
            let radius = rec.f64(40)?;
            if radius <= 0.0 {
                return None;
            }
            Geom::Circle { center, radius }
        }
        "ARC" => {
            let center = point(rec, 10, 20)?;
            let radius = rec.f64(40)?;
            if radius <= 0.0 {
                return None;
            }
            Geom::Arc {
                center,
                radius,
                start_deg: rec.f64(50).unwrap_or(0.0),
                end_deg: rec.f64(51).unwrap_or(360.0),
            }
        }
        "LWPOLYLINE" => lwpolyline(rec)?,
        "TEXT" => Geom::Text(text_like(rec, 73)),
        "ATTDEF" => Geom::Text(text_like(rec, 74)),
        "MTEXT" => Geom::MText(mtext_from(rec)?),
        "HATCH" => Geom::Hatch(hatch_from(rec)?),
        "POINT" => Geom::Point {
            p: point(rec, 10, 20)?,
        },
        "SOLID" | "TRACE" => {
            let mut points = Vec::new();
            for (cx, cy) in [(10, 20), (11, 21), (13, 23), (12, 22)] {
                if let Some(p) = point(rec, cx, cy) {
                    points.push(p);
                }
            }
            if points.len() < 3 {
                return None;
            }
            Geom::Solid { points }
        }
        _ => {
            *stats.unknown.entry(keyword).or_default() += 1;
            return None;
        }
    };
    Some(geom)
}

fn lwpolyline(rec: &Record<'_>) -> Option<Geom> {
    let mut vertices: Vec<Vertex> = Vec::new();
    let mut cur: Option<Vertex> = None;
    let mut closed = false;
    for pair in &rec.pairs {
        match pair.code {
            70 => {
                if let Some(v) = parse_i64(pair.value) {
                    closed = v & 1 != 0;
                }
            }
            10 => {
                if let Some(v) = cur.take() {
                    vertices.push(v);
                }
                if let Some(x) = parse_f64(pair.value) {
                    cur = Some(Vertex {
                        p: [x, 0.0],
                        bulge: 0.0,
                    });
                }
            }
            20 => {
                if let (Some(v), Some(y)) = (cur.as_mut(), parse_f64(pair.value)) {
                    v.p[1] = y;
                }
            }
            42 => {
                if let (Some(v), Some(b)) = (cur.as_mut(), parse_f64(pair.value)) {
                    v.bulge = b;
                }
            }
            _ => {}
        }
    }
    if let Some(v) = cur.take() {
        vertices.push(v);
    }
    if vertices.len() < 2 {
        return None;
    }
    Some(Geom::LwPolyline {
        vertices,
        closed,
        elevation: rec.f64(38).unwrap_or(0.0),
        const_width: rec.f64(43).unwrap_or(0.0).max(0.0),
    })
}

fn text_like(rec: &Record<'_>, v_align_code: i32) -> TextEnt {
    let text = rec.first(1).unwrap_or("").to_string();
    let pos = point(rec, 10, 20).unwrap_or([0.0, 0.0]);
    let align_pos = point(rec, 11, 21);
    TextEnt {
        text,
        pos,
        height: rec.f64(40).unwrap_or(0.0),
        width_factor: rec.f64(41).unwrap_or(1.0),
        rotation_deg: rec.f64(50).unwrap_or(0.0),
        h_align: rec.i32(72).unwrap_or(0),
        v_align: rec.i32(v_align_code).unwrap_or(0),
        align_pos,
        style: rec.name(7).unwrap_or("").to_string(),
    }
}

fn mtext_from(rec: &Record<'_>) -> Option<MTextEnt> {
    // 组码 3 是 >250 字符的分片（先出现），组码 1 是最后一片。
    let mut raw = String::new();
    for pair in &rec.pairs {
        if pair.code == 3 {
            raw.push_str(pair.value);
        }
    }
    if let Some(last) = rec.first(1) {
        raw.push_str(last);
    }
    if raw.is_empty() {
        return None;
    }
    Some(MTextEnt {
        text: raw,
        pos: point(rec, 10, 20).unwrap_or([0.0, 0.0]),
        height: rec.f64(40).unwrap_or(0.0),
        width: rec.f64(41).unwrap_or(0.0),
        rotation_deg: rec.f64(50).unwrap_or(0.0),
        attachment: rec.i32(71).unwrap_or(1),
        direction: rec.i32(72).unwrap_or(1),
        line_spacing_factor: rec.f64(44).unwrap_or(1.0),
        style: rec.name(7).unwrap_or("").to_string(),
    })
}

/// HATCH：先按 92 切开边界路径，再解析图案定义（78 起的线定义）。
fn hatch_from(rec: &Record<'_>) -> Option<HatchEnt> {
    let solid = rec.i32(70).unwrap_or(0) & 1 != 0;
    let path_count = rec.i32(91).and_then(|n| usize::try_from(n).ok());
    let mut paths = Vec::new();
    let pairs = &rec.pairs;
    let mut i = 0usize;
    while i < pairs.len() {
        if pairs[i].code != 92 {
            i += 1;
            continue;
        }
        let Some(flags) = parse_i64(pairs[i].value) else {
            i += 1;
            continue;
        };
        let start = i + 1;
        let mut end = start;
        while end < pairs.len() && pairs[end].code != 92 {
            // 91 是路径总数，出现在第一条路径前；遇到它继续扫。
            // 98/97 是边界路径之后的种子点/源对象，不能当作路径数据。
            if paths.len() + 1 == path_count.unwrap_or(usize::MAX)
                && matches!(pairs[end].code, 97 | 98 | 75 | 76 | 78 | 450)
            {
                break;
            }
            end += 1;
        }
        let slice = &pairs[start..end];
        let path = if flags & 2 != 0 {
            hatch_polyline_path(slice)
        } else {
            hatch_edge_path(slice)
        };
        if let Some(p) = path {
            paths.push(p);
        }
        i = end;
    }

    // 图案：53 角度；45/46 定义线偏移；41 缩放。
    let pattern_angle_deg = rec.f64(53).unwrap_or(0.0);
    let mut pattern_spacing = None;
    if let (Some(dx), Some(dy)) = (rec.f64(45), rec.f64(46)) {
        let dist = (dx * dx + dy * dy).sqrt();
        if dist > 0.0 {
            pattern_spacing = Some(dist);
        }
    }
    let pattern_scale = rec.f64(41).unwrap_or(1.0);
    Some(HatchEnt {
        solid,
        pattern_name: rec.name(2).unwrap_or("").to_string(),
        pattern_angle_deg,
        pattern_scale: if pattern_scale > 0.0 { pattern_scale } else { 1.0 },
        pattern_spacing,
        paths,
    })
}

fn hatch_polyline_path(pairs: &[crate::token::Pair<'_>]) -> Option<HatchPath> {
    let want = first_i64(pairs, 93).and_then(|n| usize::try_from(n).ok());
    let mut vertices = Vec::new();
    let mut cur: Option<Vertex> = None;
    let mut closed = false;
    for pair in pairs {
        if let Some(want) = want {
            if vertices.len() >= want {
                break;
            }
        }
        match pair.code {
            73 => {
                if let Some(v) = parse_i64(pair.value) {
                    closed = v != 0;
                }
            }
            10 => {
                if let Some(v) = cur.take() {
                    vertices.push(v);
                }
                if let Some(x) = parse_f64(pair.value) {
                    cur = Some(Vertex {
                        p: [x, 0.0],
                        bulge: 0.0,
                    });
                }
            }
            20 => {
                if let (Some(v), Some(y)) = (cur.as_mut(), parse_f64(pair.value)) {
                    v.p[1] = y;
                }
            }
            42 => {
                if let (Some(v), Some(b)) = (cur.as_mut(), parse_f64(pair.value)) {
                    v.bulge = b;
                }
            }
            _ => {}
        }
    }
    if let Some(v) = cur.take() {
        vertices.push(v);
    }
    if vertices.is_empty() {
        return None;
    }
    Some(HatchPath {
        is_polyline: true,
        vertices,
        closed,
        edges: Vec::new(),
    })
}

fn hatch_edge_path(pairs: &[crate::token::Pair<'_>]) -> Option<HatchPath> {
    let want = first_i64(pairs, 93).and_then(|n| usize::try_from(n).ok());
    let mut edges = Vec::new();
    // 按 72（边类型）切块；每块只含本边的参数。
    let mut i = 0usize;
    while i < pairs.len() {
        if let Some(want) = want {
            if edges.len() >= want {
                break;
            }
        }
        if pairs[i].code != 72 {
            i += 1;
            continue;
        }
        let Some(edge_type) = parse_i64(pairs[i].value) else {
            i += 1;
            continue;
        };
        let start = i + 1;
        let mut end = start;
        while end < pairs.len() && pairs[end].code != 72 {
            end += 1;
        }
        let chunk = &pairs[start..end];
        let edge = match edge_type {
            1 => {
                let a = point_slice(chunk, 10, 20);
                let b = point_slice(chunk, 11, 21);
                match (a, b) {
                    (Some(a), Some(b)) => Some(HatchEdge::Line { a, b }),
                    _ => None,
                }
            }
            2 => {
                let center = point_slice(chunk, 10, 20)?;
                let radius = find_f64(chunk, 40)?;
                let ccw = find_i64(chunk, 73).unwrap_or(1) != 0;
                Some(HatchEdge::Arc {
                    center,
                    radius,
                    start_deg: find_f64(chunk, 50).unwrap_or(0.0),
                    end_deg: find_f64(chunk, 51).unwrap_or(360.0),
                    ccw,
                })
            }
            3 => {
                let center = point_slice(chunk, 10, 20)?;
                let major = point_slice(chunk, 11, 21)?;
                let ccw = find_i64(chunk, 73).unwrap_or(1) != 0;
                Some(HatchEdge::Ellipse {
                    center,
                    major,
                    ratio: find_f64(chunk, 40).unwrap_or(1.0).max(1e-9),
                    start_deg: find_f64(chunk, 50).unwrap_or(0.0),
                    end_deg: find_f64(chunk, 51).unwrap_or(360.0),
                    ccw,
                })
            }
            4 => {
                let mut control = Vec::new();
                let mut fit = Vec::new();
                collect_points(chunk, 10, 20, &mut control);
                collect_points(chunk, 11, 21, &mut fit);
                Some(HatchEdge::Spline { control, fit })
            }
            _ => None,
        };
        if let Some(edge) = edge {
            edges.push(edge);
        }
        i = end;
    }
    if edges.is_empty() {
        return None;
    }
    Some(HatchPath {
        is_polyline: false,
        vertices: Vec::new(),
        closed: true,
        edges,
    })
}

/// 41/42 等保留字段里的 0 视为「未设置」。
fn nonzero_u32(v: Option<u32>) -> Option<u32> {
    v.filter(|v| *v != 0)
}

fn point(rec: &Record<'_>, cx: i32, cy: i32) -> Option<[f64; 2]> {
    Some([rec.f64(cx)?, rec.f64(cy)?])
}

fn point_slice(pairs: &[crate::token::Pair<'_>], cx: i32, cy: i32) -> Option<[f64; 2]> {
    Some([find_f64(pairs, cx)?, find_f64(pairs, cy)?])
}

fn find_str<'a>(pairs: &[crate::token::Pair<'a>], code: i32) -> Option<&'a str> {
    pairs.iter().find(|p| p.code == code).map(|p| p.value.trim())
}

fn find_f64(pairs: &[crate::token::Pair<'_>], code: i32) -> Option<f64> {
    pairs.iter().find(|p| p.code == code).and_then(|p| parse_f64(p.value))
}

fn find_i64(pairs: &[crate::token::Pair<'_>], code: i32) -> Option<i64> {
    pairs.iter().find(|p| p.code == code).and_then(|p| parse_i64(p.value))
}

fn first_i64(pairs: &[crate::token::Pair<'_>], code: i32) -> Option<i64> {
    find_i64(pairs, code)
}

fn collect_points(
    pairs: &[crate::token::Pair<'_>],
    cx: i32,
    cy: i32,
    out: &mut Vec<[f64; 2]>,
) {
    let mut x: Option<f64> = None;
    for pair in pairs {
        if pair.code == cx {
            if let Some(v) = parse_f64(pair.value) {
                x = Some(v);
            }
        } else if pair.code == cy {
            if let (Some(xv), Some(yv)) = (x.take(), parse_f64(pair.value)) {
                out.push([xv, yv]);
            }
        }
    }
    // 控制点/拟合点也可能只给了 x 没有 y；忽略半对。
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = "0\nSECTION\n2\nENTITIES\n0\nENDSEC\n0\nEOF\n";

    #[test]
    fn minimal_structure() {
        let doc = parse_str(MINIMAL).unwrap();
        assert!(doc.entities.is_empty());
        assert_eq!(doc.stats.sections, vec!["ENTITIES"]);
        assert_eq!(doc.stats.blocks, 0);
    }

    #[test]
    fn header_and_entities() {
        let text = "\
0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1032\n9\n$INSUNITS\n70\n4\n\
9\n$EXTMIN\n10\n0.0\n20\n0.0\n9\n$EXTMAX\n10\n100.0\n20\n50.0\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nLINE\n8\nWALLS\n62\n30\n10\n1.5\n20\n2.5\n11\n3.5\n21\n4.5\n\
0\nTEXT\n1\nhello  world\n10\n0\n20\n0\n40\n2.5\n72\n1\n73\n2\n\
0\nENDSEC\n0\nEOF\n";
        let doc = parse_str(text).unwrap();
        assert_eq!(doc.version.as_deref(), Some("AC1032"));
        assert_eq!(doc.insunits, 4);
        assert_eq!(doc.header_bounds(), Some(([0.0, 0.0], [100.0, 50.0])));
        assert_eq!(doc.entities.len(), 2);
        match &doc.entities[0].geom {
            Geom::Line { p0, p1 } => {
                assert_eq!(*p0, [1.5, 2.5]);
                assert_eq!(*p1, [3.5, 4.5]);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(doc.entities[0].common.layer, "WALLS");
        assert_eq!(doc.entities[0].common.color, ColorSpec::Aci(30));
        match &doc.entities[1].geom {
            Geom::Text(t) => {
                assert_eq!(t.text, "hello  world");
                assert_eq!((t.h_align, t.v_align), (1, 2));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn tables_layers_and_ltypes() {
        let text = "\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n\
0\nLAYER\n2\nBLUE\n70\n0\n62\n170\n6\nCONTINUOUS\n\
0\nLAYER\n2\nRED\n70\n0\n62\n10\n6\nDASHED\n\
0\nENDTAB\n0\nTABLE\n2\nLTYPE\n\
0\nLTYPE\n2\nDASHED\n3\nDashed __ __\n72\n65\n73\n2\n40\n0.75\n49\n0.5\n49\n-0.25\n\
0\nENDTAB\n0\nENDSEC\n0\nEOF\n";
        let doc = parse_str(text).unwrap();
        assert_eq!(doc.layers.len(), 2);
        let blue = doc.layer("blue").unwrap();
        assert_eq!(blue.color, 170);
        let dashed = doc.linetype("dashed").unwrap();
        assert_eq!(dashed.pattern, vec![0.5, -0.25]);
    }

    #[test]
    fn blocks_with_polyline_and_insert() {
        let text = "\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n8\n0\n2\nB1\n70\n0\n10\n0\n20\n0\n\
0\nLWPOLYLINE\n8\n0\n90\n2\n70\n1\n10\n0\n20\n0\n10\n1\n20\n1\n\
0\nENDBLK\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nINSERT\n2\nB1\n10\n5\n20\n6\n41\n2\n42\n2\n50\n90\n\
0\nATTRIB\n1\nTAGVAL\n2\nTAG\n10\n7\n20\n8\n40\n1\n\
0\nSEQEND\n\
0\nENDSEC\n0\nEOF\n";
        let doc = parse_str(text).unwrap();
        let block = doc.block("b1").unwrap();
        assert_eq!(block.entities.len(), 1);
        assert_eq!(doc.entities.len(), 1);
        match &doc.entities[0].geom {
            Geom::Insert(ins) => {
                assert_eq!(ins.name, "B1");
                assert_eq!(ins.pos, [5.0, 6.0]);
                assert_eq!(ins.scale, [2.0, 2.0, 1.0]);
                assert_eq!(ins.rotation_deg, 90.0);
                assert_eq!(ins.attribs.len(), 1);
                match &ins.attribs[0].geom {
                    Geom::Text(t) => assert_eq!(t.text, "TAGVAL"),
                    other => panic!("expected text attrib, got {other:?}"),
                }
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn hatch_solid_polyline_path() {
        let text = "\
0\nSECTION\n2\nENTITIES\n\
0\nHATCH\n100\nAcDbEntity\n8\n0\n100\nAcDbHatch\n10\n0\n20\n0\n30\n0\n\
210\n0\n220\n0\n230\n1\n2\nSOLID\n70\n1\n71\n1\n91\n1\n92\n7\n\
72\n1\n73\n1\n93\n4\n10\n0\n20\n0\n10\n10\n20\n0\n10\n10\n20\n10\n10\n0\n20\n10\n\
75\n0\n76\n1\n98\n0\n\
0\nENDSEC\n0\nEOF\n";
        let doc = parse_str(text).unwrap();
        match &doc.entities[0].geom {
            Geom::Hatch(h) => {
                assert!(h.solid);
                assert_eq!(h.pattern_name, "SOLID");
                assert_eq!(h.paths.len(), 1);
                assert_eq!(h.paths[0].vertices.len(), 4);
                assert!(h.paths[0].closed);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn mtext_chunks_and_attachment() {
        let text = "\
0\nSECTION\n2\nENTITIES\n\
0\nMTEXT\n10\n1\n20\n2\n40\n2.5\n71\n5\n72\n1\n\
3\npart one\n3\npart two\n1\nlast\\Pline\n\
0\nENDSEC\n0\nEOF\n";
        let doc = parse_str(text).unwrap();
        match &doc.entities[0].geom {
            Geom::MText(m) => {
                assert_eq!(m.text, "part one" .to_string() + "part two" + "last\\Pline");
                assert_eq!(m.attachment, 5);
                assert_eq!(m.height, 2.5);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn unknown_entity_counted_and_skipped() {
        let text = "\
0\nSECTION\n2\nENTITIES\n\
0\nSPLINE\n8\n0\n\
0\nLINE\n10\n0\n20\n0\n11\n1\n21\n1\n\
0\nDIMENSION\n8\n0\n\
0\nENDSEC\n0\nEOF\n";
        let doc = parse_str(text).unwrap();
        assert_eq!(doc.entities.len(), 1);
        assert_eq!(doc.stats.unknown.get("SPLINE"), Some(&1));
        assert_eq!(doc.stats.unknown.get("DIMENSION"), Some(&1));
    }

    #[test]
    fn truncated_entities_tolerated() {
        let text = "0\nSECTION\n2\nENTITIES\n0\nLINE\n10\n0\n20\n0\n11\n1\n21\n1\n";
        let doc = parse_str(text).unwrap();
        assert_eq!(doc.entities.len(), 1);
    }

    #[test]
    fn nonzero_truecolor_wins() {
        let text = "\
0\nSECTION\n2\nENTITIES\n\
0\nCIRCLE\n10\n0\n20\n0\n40\n1\n62\n30\n420\n15886114\n\
0\nCIRCLE\n10\n0\n20\n0\n40\n1\n62\n30\n420\n0\n\
0\nENDSEC\n0\nEOF\n";
        let doc = parse_str(text).unwrap();
        assert_eq!(doc.entities[0].common.color, ColorSpec::True(15886114));
        assert_eq!(doc.entities[1].common.color, ColorSpec::Aci(30));
    }
}
