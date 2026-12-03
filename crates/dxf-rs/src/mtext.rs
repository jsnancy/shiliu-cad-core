//! MTEXT 原始格式串 → 纯文本。
//!
//! 支持：
//! - 换行：`\P`（段落换行）、`\N`（列断，这里按换行处理；列信息来自 EED，
//!   没有在多列样例上按列还原）；
//! - 转义：`\\` `\{` `\}` `\~`（不换行空格）、`%%d` 度、`%%p` 正负、`%%c` 直径、
//!   `%%%` 百分号；
//! - 控制码：`\L`/`\l`（下划线）、`\O`/`\o`（上划线）、`\K`/`\k`（删除线）、
//!   `\S…;`（堆叠分式，`^`/`#` 换成 `/`）、`\A…;`/`\C…;`/`\c…;`/`\F…;`/
//!   `\f…;`/`\H…;`/`\h…;`/`\Q…;`/`\T…;`/`\W…;`/`\p…;` 与 `\a…` 参数化控制码；
//! - 花括号分组 `{\...}`：只做去壳，不跟踪字体/颜色切换。
//!
//! 不支持的：字段 `\A1;` 里的引用替换、`\px…;` 行距/斜度级联、嵌入式
//! 对象占位（会尽量跳过其参数）。

/// 去掉 MTEXT 控制码，返回可直接渲染的纯文本（保留 `\n`）。
pub fn unformat(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    let mut depth: usize = 0;
    // 刚关闭一个分组时，后面的 ';' 属于分组分隔符，丢弃。
    let mut just_closed_group = false;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '{' => {
                depth += 1;
                i += 1;
                just_closed_group = false;
            }
            '}' => {
                depth = depth.saturating_sub(1);
                just_closed_group = true;
                i += 1;
            }
            '\\' => {
                if i + 1 >= chars.len() {
                    i += 1;
                    continue;
                }
                let code = chars[i + 1];
                i += 2;
                match code {
                    'P' => out.push('\n'),
                    'N' => out.push('\n'),
                    '~' => out.push(' '),
                    '\\' => out.push('\\'),
                    '{' => out.push('{'),
                    '}' => out.push('}'),
                    'L' | 'l' | 'O' | 'o' | 'K' | 'k' => {}
                    'S' => {
                        // \S上/下; 或 \S上^下; —— 取全体，把堆叠符换成 /。
                        let start = i;
                        while i < chars.len() && chars[i] != ';' {
                            i += 1;
                        }
                        for ch in &chars[start..i] {
                            match ch {
                                '^' | '#' => out.push('/'),
                                _ => out.push(*ch),
                            }
                        }
                        if i < chars.len() {
                            i += 1;
                        }
                    }
                    'A' | 'a' => {
                        // \A1; 后的数字（. / 居中 / 对齐）是参数；\al 等是开关。
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            i += 1;
                        }
                        if i < chars.len() && chars[i] == ';' {
                            i += 1;
                        }
                    }
                    'C' | 'c' | 'F' | 'f' | 'H' | 'h' | 'Q' | 'T' | 'W' | 'p' => {
                        // 参数化控制码，丢弃到分号。参数通常不跨空白；
                        // 没有分号时视作单字符开关，后续字符保留为正文。
                        let mut j = i;
                        while j < chars.len() && chars[j] != ';' {
                            if chars[j].is_whitespace() || chars[j] == '\\' || chars[j] == '}' {
                                break;
                            }
                            j += 1;
                        }
                        if j < chars.len() && chars[j] == ';' {
                            i = j + 1;
                        }
                    }
                    _ => {
                        // 未知控制码：单字符开关，直接丢弃。
                    }
                }
                just_closed_group = false;
            }
            '%' => {
                let rest = &chars[i..];
                if rest.len() >= 3 && rest[1] == '%' {
                    match rest[2] {
                        'd' | 'D' => {
                            out.push('°');
                            i += 3;
                        }
                        'p' | 'P' => {
                            out.push('±');
                            i += 3;
                        }
                        'c' | 'C' => {
                            out.push('Ø');
                            i += 3;
                        }
                        '%' => {
                            out.push('%');
                            i += 3;
                        }
                        _ => {
                            out.push('%');
                            i += 1;
                        }
                    }
                } else if rest.len() >= 2 && rest[1] == '%' {
                    // 裸 "%%" 按 AutoCAD 语义输出一个百分号。
                    out.push('%');
                    i += 2;
                } else {
                    out.push('%');
                    i += 1;
                }
                just_closed_group = false;
            }
            ';' if just_closed_group => {
                just_closed_group = false;
                i += 1;
            }
            '\r' => {
                i += 1;
            }
            _ => {
                out.push(c);
                i += 1;
                just_closed_group = false;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::unformat;

    #[test]
    fn simple_paragraphs() {
        assert_eq!(unformat("BYLAYER"), "BYLAYER");
        assert_eq!(unformat("LAYER\\PBLUE"), "LAYER\nBLUE");
        assert_eq!(unformat("INSERTED\\PBLOCK"), "INSERTED\nBLOCK");
        assert_eq!(unformat("LINE 1\\NLINE 2"), "LINE 1\nLINE 2");
    }

    #[test]
    fn strips_font_and_color_switches() {
        assert_eq!(unformat("{\\fArial|b0|i0;Hello}"), "Hello");
        assert_eq!(unformat("\\C1;RED"), "RED");
        assert_eq!(unformat("{\\C1;RED}\\PBlack"), "RED\nBlack");
        assert_eq!(
            unformat("{\\H2.5x;\\W0.8;Big}\\Pnormal"),
            "Big\nnormal"
        );
    }

    #[test]
    fn handles_escapes_and_percent() {
        assert_eq!(unformat("100%%d"), "100°");
        assert_eq!(unformat("%%p0.5"), "±0.5");
        assert_eq!(unformat("%%c25"), "Ø25");
        assert_eq!(unformat("50%%"), "50%");
        assert_eq!(unformat("a\\~b"), "a b");
        assert_eq!(unformat("\\{x\\}"), "{x}");
    }

    #[test]
    fn stacked_fraction() {
        assert_eq!(unformat("\\S1/2;"), "1/2");
        assert_eq!(unformat("\\S1^2;"), "1/2");
        assert_eq!(unformat("R\\S1#2;"), "R1/2");
    }

    #[test]
    fn underscore_and_strike_toggles() {
        assert_eq!(unformat("\\Lunder\\l"), "under");
        assert_eq!(unformat("\\Oover\\o"), "over");
        assert_eq!(unformat("\\Kdel\\k"), "del");
    }
}
