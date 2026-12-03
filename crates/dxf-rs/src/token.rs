//! 组码 tokenizer：DXF 的 ASCII 形式是「代码行 + 值行」两行一对。
//!
//! 细节：
//! - 代码行允许前后空格（真实文件里偶尔有缩进），值行 **不 trim**（TEXT/MTEXT
//!   的前后空格属于文本内容，`10`/`20` 等数值在取值时才 trim）；
//! - 容忍 UTF-8 BOM、CRLF、文件末尾换行/空行；
//! - 行号按 1 基计，报错时指向出问题的那一行（值行）。

use crate::error::{DxfError, Result};

/// 一个组码对（借用源文本）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pair<'a> {
    pub code: i32,
    /// 值行原文，未 trim。
    pub value: &'a str,
    /// 值行的 1 基行号。
    pub line: usize,
}

/// 一条以组码 0 开头的记录（实体/表项/块头），不含下一条记录。
#[derive(Debug, Clone, Default)]
pub struct Record<'a> {
    pub pairs: Vec<Pair<'a>>,
}

impl<'a> Record<'a> {
    /// 组码 0 的值，已 trim（"LINE"、"BLOCK"…）。
    pub fn code(&self) -> &'a str {
        self.pairs.first().map(|p| p.value.trim()).unwrap_or("")
    }

    pub fn line(&self) -> usize {
        self.pairs.first().map(|p| p.line).unwrap_or(0)
    }

    pub fn has(&self, code: i32) -> bool {
        self.pairs.iter().any(|p| p.code == code)
    }

    /// 第一个该组码的值原文（未 trim）。
    pub fn first(&self, code: i32) -> Option<&'a str> {
        self.pairs.iter().find(|p| p.code == code).map(|p| p.value)
    }

    /// 第一个该组码的 trim 值（用于名称/句柄）。
    pub fn name(&self, code: i32) -> Option<&'a str> {
        self.first(code).map(|v| v.trim())
    }

    /// 该组码的全部值原文，按出现顺序。
    pub fn all(&self, code: i32) -> impl Iterator<Item = &'a str> + '_ {
        self.pairs
            .iter()
            .filter(move |p| p.code == code)
            .map(|p| p.value)
    }

    pub fn f64(&self, code: i32) -> Option<f64> {
        self.name(code).and_then(parse_f64)
    }

    pub fn i64(&self, code: i32) -> Option<i64> {
        self.name(code).and_then(parse_i64)
    }

    pub fn i32(&self, code: i32) -> Option<i32> {
        self.i64(code).map(|v| v as i32)
    }
}

/// 容错的数值解析：trim 后按 f64 解析。
pub fn parse_f64(value: &str) -> Option<f64> {
    value.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// 容错的整数解析（DXF 偶尔写 `1.0` 这样的整数值）。
pub fn parse_i64(value: &str) -> Option<i64> {
    let t = value.trim();
    if let Ok(v) = t.parse::<i64>() {
        return Some(v);
    }
    t.parse::<f64>().ok().map(|v| v as i64)
}

/// 两行一对的 tokenizer。
#[derive(Debug, Clone)]
pub struct Tokenizer<'a> {
    pairs: Vec<Pair<'a>>,
    pos: usize,
}

impl<'a> Tokenizer<'a> {
    pub fn new(text: &'a str) -> Result<Self> {
        let mut body = text;
        if let Some(rest) = body.strip_prefix('\u{feff}') {
            body = rest;
        }
        let mut lines: Vec<&'a str> = body.split('\n').collect();
        for line in lines.iter_mut() {
            *line = line.strip_suffix('\r').unwrap_or(*line);
        }
        // 文件末尾的换行会多切出一个空串；只削掉一个，其余按内容对待。
        if lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        if lines.is_empty() {
            return Err(DxfError::new(1, "empty DXF (no group codes)"));
        }
        if lines.len() % 2 != 0 {
            return Err(DxfError::new(
                lines.len(),
                "odd number of lines: DXF needs (code, value) pairs",
            ));
        }
        let mut pairs = Vec::with_capacity(lines.len() / 2);
        for chunk in lines.chunks_exact(2) {
            let code_line = chunk[0];
            let code = code_line.trim().parse::<i32>().map_err(|_| {
                DxfError::new(
                    pairs.len() * 2 + 1,
                    format!("invalid group code line {:?}", code_line),
                )
            })?;
            pairs.push(Pair {
                code,
                value: chunk[1],
                line: pairs.len() * 2 + 2,
            });
        }
        Ok(Self { pairs, pos: 0 })
    }

    pub fn pair_count(&self) -> usize {
        self.pairs.len()
    }

    pub fn is_done(&self) -> bool {
        self.pos >= self.pairs.len()
    }

    pub fn peek(&self) -> Option<Pair<'a>> {
        self.pairs.get(self.pos).copied()
    }

    pub fn next_pair(&mut self) -> Option<Pair<'a>> {
        let p = self.pairs.get(self.pos).copied();
        if p.is_some() {
            self.pos += 1;
        }
        p
    }

    /// 读一条以组码 0 开头的记录；调用前必须保证下一条是 0。
    pub fn read_record(&mut self) -> Result<Record<'a>> {
        let first = self.next_pair().ok_or_else(|| {
            DxfError::new(0, "unexpected end of file (expected group code 0)")
        })?;
        if first.code != 0 {
            return Err(DxfError::new(
                first.line,
                format!("expected group code 0, found code {}", first.code),
            ));
        }
        let mut pairs = vec![first];
        while let Some(p) = self.peek() {
            if p.code == 0 {
                break;
            }
            self.pos += 1;
            pairs.push(p);
        }
        Ok(Record { pairs })
    }

    /// 把刚读到的若干对退回（用于实体边界探测）。
    pub fn unread(&mut self, count: usize) {
        self.pos = self.pos.saturating_sub(count);
    }

    /// 跳过当前段直到组码 0 的 `ENDSEC`（含）或 EOF；返回是否读到 ENDSEC。
    pub fn skip_to_endsec(&mut self) -> Result<bool> {
        while let Some(p) = self.peek() {
            if p.code == 0 {
                let v = p.value.trim();
                if v.eq_ignore_ascii_case("ENDSEC") {
                    self.pos += 1;
                    return Ok(true);
                }
                if v.eq_ignore_ascii_case("EOF") {
                    self.pos += 1;
                    return Ok(false);
                }
            }
            self.pos += 1;
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_pairs_preserving_spaces() {
        let text = "  0\nSECTION\n2\n  ENTITIES  \n0\nENDSEC\n0\nEOF\n";
        let mut t = Tokenizer::new(text).unwrap();
        assert_eq!(t.pair_count(), 4);
        let a = t.next_pair().unwrap();
        assert_eq!(a.code, 0);
        assert_eq!(a.value, "SECTION");
        let b = t.next_pair().unwrap();
        assert_eq!(b.code, 2);
        assert_eq!(b.value, "  ENTITIES  ");
        assert_eq!(b.value.trim(), "ENTITIES");
        assert_eq!(b.line, 4);
    }

    #[test]
    fn record_stops_at_next_zero() {
        let text = "0\nTEXT\n1\nhello\n10\n1.5\n0\nEND\n";
        let mut t = Tokenizer::new(text).unwrap();
        let r = t.read_record().unwrap();
        assert_eq!(r.code(), "TEXT");
        assert_eq!(r.first(1), Some("hello"));
        assert_eq!(r.f64(10), Some(1.5));
        assert_eq!(r.line(), 2); // 值行行号
        assert_eq!(t.next_pair().unwrap().value, "END");
    }

    #[test]
    fn crlf_and_eof_without_newline() {
        let text = "0\r\nSECTION\r\n2\r\nENTITIES\r\n0\r\nENDSEC\r\n0\r\nEOF";
        let mut t = Tokenizer::new(text).unwrap();
        assert_eq!(t.pair_count(), 4);
        let r = t.read_record().unwrap();
        assert_eq!(r.code(), "SECTION");
        assert_eq!(r.name(2), Some("ENTITIES"));
    }

    #[test]
    fn bom_is_skipped() {
        let mut text = String::from("\u{feff}");
        text.push_str("0\nEOF\n");
        let t = Tokenizer::new(&text).unwrap();
        assert_eq!(t.pair_count(), 1);
    }

    #[test]
    fn odd_lines_rejected() {
        let err = Tokenizer::new("").unwrap_err();
        assert_eq!(err.message, "empty DXF (no group codes)");
        let err = Tokenizer::new("0\nSECTION\n2\n").unwrap_err();
        assert!(err.message.contains("odd number of lines"));
    }

    #[test]
    fn invalid_code_rejected() {
        let err = Tokenizer::new("0\nA\nX\nB\n").unwrap_err();
        assert!(err.message.contains("invalid group code"));
    }
}
