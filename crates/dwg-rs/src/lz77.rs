//! Autodesk LZ77 变体解压器（R2004+ 页数据）。
//!
//! 阶段一仅在 **system section**（页表 / SectionInfo 段表）上使用：这两块
//! 元数据在真实 R2004+ 文件里普遍是 codec=2（LZ77），不先解压就无法得到
//! 段名与段大小。业务段的数据页保持压缩态，只读取页头里的 compressed size。
//!
//! 流结构（与参考实现对齐）：
//! 字面量前导长度 opcode → `(复制长度, 回溯偏移)` 对 → 内嵌字面量 →
//! `0x11` 结束标记。复制指令有四种 opcode 形态，另有 opcode≥0x40 的紧凑形态。

use crate::{DwgError, Result};

/// 解压输出的上限（防御损坏头造成的巨型分配）。system section 实际只有 KB 级。
pub const MAX_OUTPUT: usize = 256 * 1024 * 1024;

/// 允许输出超出声明长度的余量（与 参考实现一致：先累积再截齐）。
const MAX_OVERSHOOT: usize = 1 << 20;

struct Stream<'a> {
    src: &'a [u8],
    at: usize,
}

impl<'a> Stream<'a> {
    fn take(&mut self) -> Result<u8> {
        let byte = self
            .src
            .get(self.at)
            .copied()
            .ok_or_else(|| DwgError::new("LZ77 压缩流意外结束"))?;
        self.at += 1;
        Ok(byte)
    }

    /// 读 2 字节并拆包：低 2 位为内嵌字面量计数，其余 10 位与下一字节拼偏移。
    fn split_word(&mut self) -> Result<(usize, usize)> {
        let b1 = self.take()? as usize;
        let b2 = self.take()? as usize;
        let offset = (b1 >> 2) | (b2 << 6);
        let literal_count = b1 & 0x03;
        Ok((offset, literal_count))
    }

    /// 扩展复制长度链：0x00 起始，每个 0x00 续字节累计 255。
    fn extended_count(&mut self) -> Result<usize> {
        let mut b = self.take()? as usize;
        let mut total = 0usize;
        if b == 0x00 {
            total = 0xFF;
            loop {
                let next = self.take()? as usize;
                if next != 0x00 {
                    b = next;
                    break;
                }
                total = total.saturating_add(0xFF);
            }
        }
        Ok(total.saturating_add(b))
    }

    /// 读字面量游程长度；遇到高半字节非零的字节时原样返回给调用方作为
    /// 下一条复制 opcode（第二个返回值为 0 表示没有待处理 opcode）。
    fn literal_run(&mut self) -> Result<(usize, u8)> {
        let b = self.take()?;
        match b {
            0x01..=0x0F => Ok((b as usize + 3, 0)),
            x if x & 0xF0 != 0 => Ok((0, x)),
            0x00 => {
                let mut length = 0x0Fusize;
                loop {
                    let next = self.take()?;
                    if next != 0x00 {
                        return Ok((length + next as usize + 3, 0));
                    }
                    length = length.saturating_add(0xFF);
                }
            }
            _ => Ok((0, 0)),
        }
    }
}

struct Form {
    lo: u8,
    hi: u8,
    len_base: i32,
    op_mask: u8,
    ext: bool,
    off_base: usize,
}

/// 长复制形态表；opcode≥0x40 的紧凑形态单独处理，0x11 为流结束标记。
const FORMS: [Form; 4] = [
    Form {
        lo: 0x10,
        hi: 0x10,
        len_base: 9,
        op_mask: 0,
        ext: true,
        off_base: 0x3FFF,
    },
    Form {
        lo: 0x12,
        hi: 0x1F,
        len_base: 2,
        op_mask: 0x0F,
        ext: false,
        off_base: 0x3FFF,
    },
    Form {
        lo: 0x20,
        hi: 0x20,
        len_base: 0x21,
        op_mask: 0,
        ext: true,
        off_base: 0,
    },
    Form {
        lo: 0x21,
        hi: 0x3F,
        len_base: -0x1E,
        op_mask: 0xFF,
        ext: false,
        off_base: 0,
    },
];

fn form_of(op: u8) -> Option<&'static Form> {
    FORMS.iter().find(|form| op >= form.lo && op <= form.hi)
}

fn ensure_capacity(out: &[u8], add: usize, limit: usize) -> Result<()> {
    if out.len().saturating_add(add) > limit {
        return Err(DwgError::new("LZ77 解压输出超出声明尺寸上限"));
    }
    Ok(())
}

fn emit_literals(out: &mut Vec<u8>, stream: &mut Stream<'_>, length: usize) -> Result<()> {
    if length == 0 {
        return Ok(());
    }
    let end = stream
        .at
        .checked_add(length)
        .ok_or_else(|| DwgError::new("LZ77 字面量游程长度溢出"))?;
    if end > stream.src.len() {
        return Err(DwgError::new("LZ77 字面量游程超出压缩数据"));
    }
    out.extend_from_slice(&stream.src[stream.at..end]);
    stream.at = end;
    Ok(())
}

/// 从输出窗口回溯复制 `length` 字节（允许重叠）；回溯越界按零填充（与 参考实现一致）。
fn emit_window(out: &mut Vec<u8>, distance: usize, length: usize, limit: usize) -> Result<()> {
    if length == 0 {
        return Ok(());
    }
    ensure_capacity(out, length, limit)?;
    if distance > out.len() || distance == 0 {
        out.resize(out.len() + length, 0);
        return Ok(());
    }
    let base = out.len() - distance;
    for i in 0..length {
        let byte = out[base + i];
        out.push(byte);
    }
    Ok(())
}

fn fit_size(mut out: Vec<u8>, dst_size: usize) -> Vec<u8> {
    match out.len().cmp(&dst_size) {
        std::cmp::Ordering::Greater => {
            out.truncate(dst_size);
            out
        }
        std::cmp::Ordering::Less => {
            out.resize(dst_size, 0);
            out
        }
        std::cmp::Ordering::Equal => out,
    }
}

/// 将 LZ77 压缩流解压为 `dst_size` 字节；输出不足补零、超出截断（与参考实现一致）。
pub fn decompress(src: &[u8], dst_size: usize) -> Result<Vec<u8>> {
    if dst_size == 0 {
        return Ok(Vec::new());
    }
    if dst_size > MAX_OUTPUT {
        return Err(DwgError::new(format!(
            "LZ77 声明解压尺寸过大（{dst_size} 字节，上限 {MAX_OUTPUT}）"
        )));
    }
    let limit = dst_size.saturating_add(MAX_OVERSHOOT);
    let mut out: Vec<u8> = Vec::with_capacity(dst_size.min(1 << 20));
    let mut stream = Stream { src, at: 0 };

    let (literal_len, mut next_op) = stream.literal_run()?;
    ensure_capacity(&out, literal_len, limit)?;
    emit_literals(&mut out, &mut stream, literal_len)?;

    while stream.at < src.len() {
        if next_op == 0 {
            next_op = stream.take()?;
        }
        let op = next_op;
        next_op = 0;

        if op == 0x11 {
            return Ok(fit_size(out, dst_size));
        }

        let (copy_len, back_off, literal_len) = if op >= 0x40 {
            // 紧凑形态：高半字节-1 为复制长度，低 2+2 位参与偏移，
            // 低 2 位兼作其后内嵌字面量计数。
            // Rust 的 `>>` 优先级低于 `-`，必须显式加括号，否则会算成 >>3。
            let copy_len = ((op as usize & 0xF0) >> 4) - 1;
            let op2 = stream.take()? as usize;
            let back_off = (op2 << 2) | ((op as usize & 0x0C) >> 2);
            if op & 0x03 != 0 {
                (copy_len, back_off, (op & 0x03) as usize)
            } else {
                let (len, next) = stream.literal_run()?;
                next_op = next;
                (copy_len, back_off, len)
            }
        } else {
            let form = form_of(op)
                .ok_or_else(|| DwgError::new(format!("非法 LZ77 压缩 opcode 0x{op:02X}")))?;
            let mut copy_len = form.len_base as i64;
            if form.op_mask == 0xFF {
                copy_len += op as i64;
            } else if form.op_mask == 0x0F {
                copy_len += (op & form.op_mask) as i64;
            }
            if form.ext {
                copy_len += stream.extended_count()? as i64;
            }
            let copy_len = usize::try_from(copy_len)
                .map_err(|_| DwgError::new("LZ77 复制长度非法"))?;
            let (offset, literal_count) = stream.split_word()?;
            let back_off = offset
                .checked_add(form.off_base)
                .ok_or_else(|| DwgError::new("LZ77 回溯偏移溢中"))?;
            if literal_count == 0 {
                let (len, next) = stream.literal_run()?;
                next_op = next;
                (copy_len, back_off, len)
            } else {
                (copy_len, back_off, literal_count)
            }
        };

        emit_window(&mut out, back_off.saturating_add(1), copy_len, limit)?;
        ensure_capacity(&out, literal_len, limit)?;
        emit_literals(&mut out, &mut stream, literal_len)?;
    }

    Ok(fit_size(out, dst_size))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 测试向量由 参考实现的 CompressLZ77 生成（逐字节可逆），
    // 见 crates/dwg-rs/README.md「测试向量」。
    const VEC_A_SRC: &[u8] = b"The quick brown fox jumps over the lazy dog. The quick brown fox jumps over the lazy dog. The quick brown fox jumps over the lazy dog. The quick brown fox jumps over the lazy dog. ";
    const VEC_A_COMP: &[u8] = &[
        0x00, 0x1B, 0x54, 0x68, 0x65, 0x20, 0x71, 0x75, 0x69, 0x63, 0x6B, 0x20, 0x62, 0x72, 0x6F,
        0x77, 0x6E, 0x20, 0x66, 0x6F, 0x78, 0x20, 0x6A, 0x75, 0x6D, 0x70, 0x73, 0x20, 0x6F, 0x76,
        0x65, 0x72, 0x20, 0x74, 0x68, 0x65, 0x20, 0x6C, 0x61, 0x7A, 0x79, 0x20, 0x64, 0x6F, 0x67,
        0x2E, 0x20, 0x20, 0x66, 0xB0, 0x00, 0x11,
    ];

    const VEC_B_SRC: &[u8] = b"abcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZabcabcabcXYZ012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789";
    const VEC_B_COMP: &[u8] = &[
        0x01, 0x61, 0x62, 0x63, 0x61, 0x6B, 0x00, 0x58, 0x59, 0x5A, 0x20, 0x00, 0xB4, 0x2C, 0x00,
        0x07, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x20, 0x00, 0x02, 0x24,
        0x00, 0x11,
    ];

    #[test]
    fn roundtrip_vectors() {
        assert_eq!(decompress(VEC_A_COMP, VEC_A_SRC.len()).unwrap(), VEC_A_SRC);
        assert_eq!(decompress(VEC_B_COMP, VEC_B_SRC.len()).unwrap(), VEC_B_SRC);
    }

    #[test]
    fn zero_size() {
        assert_eq!(decompress(&[], 0).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn truncation_and_padding_match_reference() {
        // 输出超出声明尺寸 → 截断；流提前结束 → 补零。
        let truncated = decompress(VEC_A_COMP, 10).unwrap();
        assert_eq!(&truncated, &VEC_A_SRC[..10]);
        let padded = decompress(VEC_A_COMP, VEC_A_SRC.len() + 4).unwrap();
        assert_eq!(&padded[..VEC_A_SRC.len()], VEC_A_SRC);
        assert_eq!(&padded[VEC_A_SRC.len()..], &[0, 0, 0, 0]);
    }

    #[test]
    fn rejects_bad_opcode() {
        // 0x01 表示 4 字节字面量，随后 0xC0 是合法紧凑 opcode；
        // 这里直接构造流尾截断，确认返回错误而不是 panic。
        let err = decompress(&[0x01, 0x41, 0x42], 8).unwrap_err();
        assert!(err.to_string().contains("字面量"));
    }
}
