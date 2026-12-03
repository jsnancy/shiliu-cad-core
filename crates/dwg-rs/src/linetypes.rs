//! LINETYPE 表：从 LTYPE 对象（类型码 0x39）解析名称并匹配常见图案。
//!
//! R2007+ 的名称/描述存放在对象字符串区，位流布局随版本变化较大；这里
//! 用记录内的 UTF-16 字符串恢复名称，再按名称归类到常见的虚线图案。
//! 未识别的名称按连续线处理。图案长度单位与世界单位一致（LTSCALE=1）。

use std::collections::HashMap;

use crate::objects::ObjectEntry;

/// 一种线型：名称 + 图案（正=实段、负=间隔、0=点），`None` 表示连续线。
#[derive(Debug, Clone, PartialEq)]
pub struct Linetype {
    pub name: String,
    pub pattern: Option<Vec<f64>>,
}

impl Linetype {
    pub fn is_solid(&self) -> bool {
        self.pattern.as_ref().map(|p| p.is_empty()).unwrap_or(true)
    }
}

/// 解析对象段中的全部 LTYPE 记录。
pub fn parse_linetypes(objects_data: &[u8], entries: &[ObjectEntry]) -> HashMap<u64, Linetype> {
    let mut map = HashMap::new();
    for entry in entries {
        if entry.type_code != 0x39 {
            continue;
        }
        let Some(body) = record_body(objects_data, entry) else {
            continue;
        };
        let (name, pattern) = match parse_ltype_exact(objects_data, entry) {
            Some((name, pattern)) => (name, pattern),
            None => {
                let area = crate::entities::parse_record(objects_data, entry, true)
                    .and_then(|record| crate::entities::text::read_string_area(&record, 1))
                    .and_then(|mut names| names.drain(..).next())
                    .unwrap_or_default();
                let name = if area.is_empty() { first_name(body).unwrap_or_default() } else { area };
                let keyword = keyword_name(body);
                let pattern = match scan_ltype_pattern(body) {
                    Some(p) => p,
                    None => pattern_for_name(&keyword).or_else(|| pattern_for_name(&name)),
                };
                (name, pattern)
            }
        };
        if !name.is_empty() || pattern.is_some() {
            map.insert(entry.handle, Linetype { pattern, name });
        }
    }
    map
}


fn scan_ltype_pattern(body: &[u8]) -> Option<Option<Vec<f64>>> {
    let limit = (body.len() * 8).min(4000);
    for bit in 0..limit {
        let Ok(mut r) = crate::bitstream::BitReader::at_bit(body, bit as u64) else { continue };
        let Ok(pl) = r.read_bd() else { continue };
        if !(0.0..10_000.0).contains(&pl) {
            continue;
        }
        let Ok(align) = r.read_rc() else { continue };
        if align != 65 {
            continue;
        }
        let Ok(n) = r.read_rc() else { continue };
        if n > 12 {
            continue;
        }
        let mut dashes = Vec::with_capacity(n as usize);
        let mut sum = 0.0;
        let mut ok = true;
        for _ in 0..n {
            let len = match r.read_bd() {
                Ok(v) if v.is_finite() && v.abs() < 100_000.0 => v,
                _ => { ok = false; break; }
            };
            if r.read_bs().is_err() || r.read_h().is_err() || r.read_rd().is_err()
                || r.read_rd().is_err() || r.read_bd().is_err()
                || r.read_bd().is_err() || r.read_bs().is_err()
            {
                ok = false;
                break;
            }
            dashes.push(len);
            sum += len.abs();
        }
        if ok && n > 0 && (sum - pl).abs() <= 1e-3 {
            return Some(if n == 0 { None } else { Some(dashes) });
        }
    }
    None
}


/// 在记录的字符串里找含线型关键词的最长 UTF-16 片段（名称常被截断/夹杂
/// 垃圾，但字符串区里通常仍能匹配到 HIDDEN/CENTER/DASH 等后缀）。
fn keyword_name(body: &[u8]) -> String {
    let limit = body.len() * 8;
    let mut best = String::new();
    for p in 0..limit {
        if let Some((s, _)) = utf16_at_bit(body, p) {
            let upper = s.to_ascii_uppercase();
            if ["HIDDEN", "CENTER", "DASHDOT", "DASH", "PHANTOM", "DOT", "ISO"]
                .iter()
                .any(|t| upper.contains(t))
                && s.len() > best.len()
            {
                best = s;
            }
        }
    }
    best
}

/// 按 LibreDWG dwg.spec 的 LTYPE 布局精确解析 R2004+ 记录：
/// UMC/OT/H/EED + T name(TU 16 位) + BS xref_resolved + H xref +
/// T description(TU 16 位) + BD pattern_len + RC alignment + RC numdashes +
/// 每段 BD length / BS complex / H style / RD x/y / BD scale/rotation /
/// BS shape_flag。名称/描述是字符串区偏移，不内联。
fn parse_ltype_exact(
    objects_data: &[u8],
    entry: &ObjectEntry,
) -> Option<(String, Option<Vec<f64>>)> {
    let record = crate::entities::parse_record(objects_data, entry, true)?;
    let strings = crate::entities::text::read_string_area(&record, 8).unwrap_or_default();
    let body = record.body;
    let mut r = crate::bitstream::BitReader::at_bit(body, record.data_start).ok()?;
    r.read_umc().ok()?;
    r.read_ot().ok()?;
    r.read_h().ok()?;
    skip_eet(&mut r).ok()?;
    let skip_tu = |r: &mut crate::bitstream::BitReader<'_>| -> Option<String> {
        let code = r.read_bits_msb(16).ok()?;
        Some(if code == 0 { String::new() } else { String::new() })
    };
    let _name_len = skip_tu(&mut r)?;
    let name = strings.first().cloned().unwrap_or_default();
    r.read_bs().ok()?;
    r.read_h().ok()?;
    let _desc_len = skip_tu(&mut r)?;
    let pattern_len = r.read_bd().ok()?;
    let _alignment = r.read_rc().ok()?;
    let n = r.read_rc().ok()? as usize;
    if n > 12 || !(0.0..100_000.0).contains(&pattern_len) {
        return None;
    }
    let mut dashes = Vec::with_capacity(n);
    for _ in 0..n {
        let len = r.read_bd().ok()?;
        r.read_bs().ok()?;
        r.read_h().ok()?;
        r.read_rd().ok()?;
        r.read_rd().ok()?;
        r.read_bd().ok()?;
        r.read_bd().ok()?;
        r.read_bs().ok()?;
        if !len.is_finite() || len.abs() > 100_000.0 {
            return None;
        }
        dashes.push(len);
    }
    let pattern = if n == 0 { None } else { Some(dashes) };
    Some((name, pattern))
}

fn skip_eet(r: &mut crate::bitstream::BitReader<'_>) -> std::io::Result<()> {
    for _ in 0..16 {
        let size = r.read_bs()?;
        if size == 0 {
            return Ok(());
        }
        r.read_h()?;
        r.read_rcs(size as usize)?;
    }
    Err(crate::bitstream::invalid("LTYPE EED 链过长"))
}

fn record_body<'a>(objects_data: &'a [u8], entry: &ObjectEntry) -> Option<&'a [u8]> {
    let data = objects_data.get(entry.offset as usize..)?;
    let mut r = crate::bitstream::BitReader::new(data);
    let size = r.read_ms().ok()? as usize;
    let start = r.byte_pos();
    let end = start.saturating_add(size).min(data.len());
    data.get(start..end)
}

/// 从记录位流里找第一个像线型名的 UTF-16 字符串（字符串不一定字节对齐）。
fn first_name(body: &[u8]) -> Option<String> {
    let total = body.len() * 8;
    let limit = total;
    let mut best: Option<(u64, String)> = None;
    for p in 0..limit {
        if let Some((s, _)) = utf16_at_bit(body, p) {
            if !plausible_name(&s) {
                continue;
            }
            let score = name_score(&s);
            if best.as_ref().map(|(b, _)| score > *b).unwrap_or(true) {
                best = Some((score, s));
            }
        }
    }
    best.map(|(_, s)| s)
}

fn name_score(name: &str) -> u64 {
    let upper = name.to_ascii_uppercase();
    let mut score = name.len() as u64;
    for (i, token) in ["PHANTOM", "HIDDEN", "CENTER", "DASHDOT", "DASH", "DOT", "ISO"]
        .iter()
        .enumerate()
    {
        if upper.contains(token) {
            score += 10_000 - i as u64 * 100;
            break;
        }
    }
    score
}

fn utf16_at_bit(body: &[u8], start: usize) -> Option<(String, usize)> {
    let mut out = Vec::new();
    let mut p = start;
    loop {
        if p + 16 > body.len() * 8 {
            break;
        }
        let mut u = 0u16;
        for i in 0..16 {
            let bit = (body[(p + i) / 8] >> ((p + i) % 8)) & 1;
            u |= u16::from(bit) << i;
        }
        if u == 0 {
            break;
        }
        if !(0x20..0x7F).contains(&u) {
            break;
        }
        out.push(u as u8);
        p += 16;
    }
    if out.len() < 2 {
        return None;
    }
    Some((String::from_utf8_lossy(&out).into_owned(), p))
}

fn plausible_name(s: &str) -> bool {
    if s.len() < 2 || s.len() > 40 {
        return false;
    }
    let letters = s.chars().filter(|c| c.is_ascii_alphabetic()).count();
    let printable = s.chars().all(|c| c.is_ascii_graphic() || c == '_' || c == '$')
        && !s.contains('\\')
        && !s.contains('@')
        && !s.contains('"')
        && !s.contains('/');
    letters >= 2 && printable
}

/// 按名称匹配常见 CAD 线型图案（长度单位：世界单位）。
pub fn pattern_for_name(name: &str) -> Option<Vec<f64>> {
    let upper = name.to_ascii_uppercase();
    if upper.contains("PHANTOM") {
        Some(vec![8.0, -2.0, 0.0, -2.0, 8.0, -2.0, 0.0, -2.0])
    } else if upper.contains("DASHDOT") {
        Some(vec![0.5, -0.25, 0.0, -0.25])
    } else if upper.contains("CENTER2") {
        Some(vec![0.75, -0.125, 0.125, -0.125])
    } else if upper.contains("CENTER") || upper.contains("CENTE") {
        Some(vec![1.25, -0.25, 0.25, -0.25])
    } else if upper.contains("HIDDEN") || upper.contains("HIDDE") {
        Some(vec![6.35, -3.175])
    } else if upper.contains("DOT") {
        Some(vec![2.0, -0.2, 0.02, -0.2])
    } else if upper.contains("DASH") {
        Some(vec![0.25, -0.1])
    } else if upper.contains("ISO") {
        Some(vec![12.0, -3.0])
    } else {
        None
    }
}


#[cfg(test)]
mod tests {
    #[test]
    fn common_names_map_to_patterns() {
        assert!(super::pattern_for_name("CENTER").is_some());
        assert!(super::pattern_for_name("CENTE").is_some());
        assert!(super::pattern_for_name("DASHDOT").is_some());
        assert!(super::pattern_for_name("CONTINUOUS").is_none());
        assert!(super::pattern_for_name("BYLAYER").is_none());
        assert!(super::pattern_for_name("").is_none());
    }
}
