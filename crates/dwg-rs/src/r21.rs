//! R2007（AC1021）专用 R21 解压器。
//!
//! 阶段一只在 R2007 的 **system page**（页表 / 段表所在页）上使用：R2007
//! 的第二头部与系统页都是 R21 压缩的，不先解压就拿不到页表与段表。数据页
//! 不做解密/装配，符合「只读页表、不解密数据」的阶段目标。
//!
//! 算法要点（与参考实现对齐）：
//! 字节流 opcode 驱动；字面量块与回溯拷贝都要经过 2/3 字节反序、16 字节
//! 两半交换的「块重排」怪癖，由 [`chunk_permute`] 与 [`COPY_PLANS`] 描述。

use crate::{DwgError, Result};

/// 解压输出上限（防御损坏头造成的巨型分配）。
pub const MAX_OUTPUT: usize = 256 * 1024 * 1024;

struct Instr {
    next_op: usize,
    offset: usize,
    length: usize,
}

struct Decoder<'a> {
    src: &'a [u8],
    at: usize,
    dst: Vec<u8>,
    put: usize,
}

impl Decoder<'_> {
    fn take(&mut self) -> Result<usize> {
        let byte = self
            .src
            .get(self.at)
            .copied()
            .ok_or_else(|| DwgError::new("R2007 压缩流读取越界"))?;
        self.at += 1;
        Ok(byte as usize)
    }

    /// 字面量长度：opcode+8；0x0F（即长度 0x17）追加单字节，0xFF 再进
    /// 16 位小端累加链。
    fn literal_run(&mut self, opcode: usize) -> Result<usize> {
        let mut length = opcode + 8;
        if length != 0x17 {
            return Ok(length);
        }
        let n = self.take()?;
        length += n;
        if n != 0xFF {
            return Ok(length);
        }
        loop {
            if self.at + 2 > self.src.len() {
                return Err(DwgError::new("R2007 字面量扩展越界"));
            }
            let lo = self.src[self.at] as usize;
            let hi = self.src[self.at + 1] as usize;
            self.at += 2;
            let n = lo | (hi << 8);
            length += n;
            if n != 0xFFFF {
                return Ok(length);
            }
        }
    }

    /// 按高半字节解析回溯引用指令的四种形态。
    fn instr(&mut self, op: usize) -> Result<Instr> {
        match op >> 4 {
            0 => {
                let off0 = self.take()?;
                let b = self.take()?;
                Ok(Instr {
                    next_op: b,
                    length: (op & 0x0F) + 0x13 + ((b >> 3) & 0x10),
                    offset: ((b & 0x78) << 5) + 1 + off0,
                })
            }
            1 => {
                let off0 = self.take()?;
                let b = self.take()?;
                Ok(Instr {
                    next_op: b,
                    length: (op & 0x0F) + 0x03,
                    offset: ((b & 0xF8) << 5) + 1 + off0,
                })
            }
            2 => {
                let mut off = self.take()?;
                let b = self.take()?;
                off |= (b << 8) & 0xFF00;
                let mut length = op & 0x07;
                if op & 0x08 == 0 {
                    let tail = self.take()?;
                    length += tail & 0xF8;
                    return Ok(Instr {
                        next_op: tail,
                        offset: off,
                        length,
                    });
                }
                off += 1;
                let b = self.take()?;
                length += b << 3;
                let tail = self.take()?;
                Ok(Instr {
                    next_op: tail,
                    length: ((tail & 0xF8) << 8) + length + 0x100,
                    offset: off,
                })
            }
            _ => {
                let b = self.take()?;
                Ok(Instr {
                    next_op: b,
                    length: op >> 4,
                    offset: ((b & 0xF8) << 1) + (op & 0x0F) + 1,
                })
            }
        }
    }

    /// 从已解出的输出回溯拷贝（逐字节，支持重叠区域）。
    fn copy_run(&mut self, offset: usize, length: usize) -> Result<()> {
        let src_pos = self
            .put
            .checked_sub(offset)
            .ok_or_else(|| DwgError::new("R2007 回溯偏移超前缀"))?;
        if length > self.dst.len().saturating_sub(self.put) {
            return Err(DwgError::new("R2007 输出写入越界"));
        }
        for i in 0..length {
            if src_pos + i >= self.dst.len() {
                return Err(DwgError::new("R2007 回溯读取越界"));
            }
            let byte = self.dst[src_pos + i];
            self.dst[self.put + i] = byte;
        }
        self.put += length;
        Ok(())
    }

    /// 执行一条回溯引用链（连续多段复制），返回其后字面量状态：
    /// `(lit_pending, lit_opcode)`；`lit_pending==0` 时 `lit_opcode` 是下一
    /// 字面量长度 opcode（或链尾出现的高半字节 0 字节）。
    fn copy_runs(&mut self) -> Result<(usize, usize)> {
        let mut op = self.take()?;
        let mut ins = self.instr(op)?;
        loop {
            self.copy_run(ins.offset, ins.length)?;
            let lit_pending = ins.next_op & 0x07;
            if lit_pending != 0 || self.at >= self.src.len() {
                return Ok((lit_pending, op));
            }
            op = self.take()?;
            if op >> 4 == 0 {
                // 高半字节 0：该字节本身是下一字面量长度 opcode。
                return Ok((0, op));
            }
            if op >> 4 == 15 {
                op &= 0x0F;
            }
            ins = self.instr(op)?;
        }
    }

    fn emit_block(&mut self, src_at: usize, n: usize) -> Result<()> {
        for j in 0..n {
            let si = src_at
                .checked_add(chunk_permute(n, j))
                .ok_or_else(|| DwgError::new("R2007 拷贝偏移溢出"))?;
            let out_at = self.put + j;
            let byte = *self
                .src
                .get(si)
                .ok_or_else(|| DwgError::new("R2007 拷贝越界"))?;
            if out_at >= self.dst.len() {
                return Err(DwgError::new("R2007 拷贝越界"));
            }
            self.dst[out_at] = byte;
        }
        self.put += n;
        Ok(())
    }

    /// 拷贝 length 字节字面量块：≥32 按「半块交换」的 16 字节步进，
    /// 余数 1..=31 查 [`COPY_PLANS`] 执行。
    fn emit_chunk(&mut self, mut src_at: usize, mut length: usize) -> Result<()> {
        while length >= 32 {
            self.emit_block(src_at + 16, 16)?;
            self.emit_block(src_at, 16)?;
            src_at += 32;
            length -= 32;
        }
        for &(n, at) in COPY_PLANS[length] {
            self.emit_block(src_at + at as usize, n as usize)?;
        }
        Ok(())
    }
}

/// 块内第 j 字节对应的源字节偏移（2/3 字节块反序，16 字节块两半交换）。
fn chunk_permute(n: usize, j: usize) -> usize {
    match n {
        2 => 1 - j,
        3 => 2 - j,
        16 => {
            if j < 8 {
                j + 8
            } else {
                j - 8
            }
        }
        _ => j,
    }
}

/// 余数长度 1..=31 的拷贝组成 `(块大小, 流内偏移)`，按数组顺序执行。
const COPY_PLANS: [&[(u8, u8)]; 32] = [
    &[],
    &[(1, 0)],
    &[(2, 0)],
    &[(3, 0)],
    &[(4, 0)],
    &[(1, 4), (4, 0)],
    &[(1, 5), (4, 1), (1, 0)],
    &[(2, 5), (4, 1), (1, 0)],
    &[(4, 0), (4, 4)],
    &[(1, 8), (8, 0)],
    &[(1, 9), (8, 1), (1, 0)],
    &[(2, 9), (8, 1), (1, 0)],
    &[(4, 8), (8, 0)],
    &[(1, 12), (4, 8), (8, 0)],
    &[(1, 13), (4, 9), (8, 1), (1, 0)],
    &[(2, 13), (4, 9), (8, 1), (1, 0)],
    &[(16, 0)],
    &[(8, 9), (1, 8), (8, 0)],
    &[(1, 17), (16, 1), (1, 0)],
    &[(3, 16), (16, 0)],
    &[(4, 16), (16, 0)],
    &[(1, 20), (4, 16), (16, 0)],
    &[(2, 20), (4, 16), (16, 0)],
    &[(3, 20), (4, 16), (16, 0)],
    &[(8, 16), (16, 0)],
    &[(8, 17), (1, 16), (16, 0)],
    &[(1, 25), (8, 17), (1, 16), (16, 0)],
    &[(2, 25), (8, 17), (1, 16), (16, 0)],
    &[(4, 24), (8, 16), (16, 0)],
    &[(1, 28), (4, 24), (8, 16), (16, 0)],
    &[(2, 28), (4, 24), (8, 16), (16, 0)],
    &[(1, 30), (4, 26), (8, 18), (16, 2), (2, 0)],
];

/// 解压 R2007 R21 压缩流到 `dst_size` 字节（输出尾部未写满时保持零）。
pub fn decompress(src: &[u8], dst_size: usize) -> Result<Vec<u8>> {
    if dst_size == 0 {
        return Ok(Vec::new());
    }
    if dst_size > MAX_OUTPUT {
        return Err(DwgError::new(format!(
            "R21 声明解压尺寸过大（{dst_size} 字节，上限 {MAX_OUTPUT}）"
        )));
    }
    if src.is_empty() {
        return Err(DwgError::new("R2007 压缩流为空"));
    }
    let mut decoder = Decoder {
        src,
        at: 0,
        dst: vec![0u8; dst_size],
        put: 0,
    };

    let lead = decoder.take()?;
    let mut lit_opcode = lead;
    let mut lit_pending = 0usize;
    if lead & 0xF0 == 0x20 {
        // 0x20 引导：跳过 2 字节保留字段，第 4 字节低 3 位为首段字面量长度。
        decoder.at += 2;
        if decoder.at >= decoder.src.len() {
            return Err(DwgError::new("R2007 opcode 引导越界"));
        }
        lit_pending = (decoder.src[decoder.at] & 0x07) as usize;
        decoder.at += 1;
    }

    while decoder.at < decoder.src.len() {
        let mut length = lit_pending;
        if length == 0 {
            length = decoder.literal_run(lit_opcode)?;
        }
        if length > decoder.dst.len().saturating_sub(decoder.put) {
            break;
        }
        decoder.emit_chunk(decoder.at, length)?;
        decoder.at += length;
        if decoder.at >= decoder.src.len() {
            break;
        }
        let (pending, opcode) = decoder.copy_runs()?;
        lit_pending = pending;
        lit_opcode = opcode;
    }
    Ok(decoder.dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 测试向量由 参考实现的 CompressR21 生成（逐字节可逆）。
    const VEC_A_SRC: &[u8] = b"The quick brown fox jumps over the lazy dog. The quick brown fox jumps over the lazy dog. The quick brown fox jumps over the lazy dog. The quick brown fox jumps over the lazy dog. ";
    const VEC_A_COMP: &[u8] = &[
        0x0F, 0x16, 0x73, 0x20, 0x6F, 0x76, 0x65, 0x72, 0x20, 0x74, 0x66, 0x6F, 0x78, 0x20, 0x6A,
        0x75, 0x6D, 0x70, 0x6B, 0x20, 0x62, 0x72, 0x6F, 0x77, 0x6E, 0x20, 0x54, 0x68, 0x65, 0x20,
        0x71, 0x75, 0x69, 0x63, 0x7A, 0x79, 0x20, 0x64, 0x6F, 0x67, 0x2E, 0x20, 0x65, 0x20, 0x6C,
        0x61, 0x68, 0x27, 0x2D, 0x00, 0x80,
    ];

    const VEC_B_SRC: &[u8] = b"xyzxyzxyzR21 compression test!R21 compression test!R21 compression test!R21 compression test!R21 compression test!R21 compression test!R21 compression test!R21 compression test!R21 compression test!R21 compression test!R21 compression test!R21 compression test!";
    const VEC_B_COMP: &[u8] = &[
        0x20, 0x00, 0x00, 0x04, 0x78, 0x79, 0x7A, 0x78, 0x52, 0x00, 0x0D, 0x6F, 0x6E, 0x20, 0x74,
        0x65, 0x73, 0x74, 0x21, 0x6F, 0x6D, 0x70, 0x72, 0x65, 0x73, 0x73, 0x69, 0x32, 0x31, 0x20,
        0x63, 0x52, 0x27, 0x15, 0x00, 0xE0,
    ];

    const VEC_C_SRC: &[u8] = b"short";
    const VEC_C_COMP: &[u8] = &[
        0x20, 0x00, 0x00, 0x05, 0x68, 0x6F, 0x72, 0x74, 0x73,
    ];

    #[test]
    fn roundtrip_vectors() {
        assert_eq!(decompress(VEC_A_COMP, VEC_A_SRC.len()).unwrap(), VEC_A_SRC);
        assert_eq!(decompress(VEC_B_COMP, VEC_B_SRC.len()).unwrap(), VEC_B_SRC);
        assert_eq!(decompress(VEC_C_COMP, VEC_C_SRC.len()).unwrap(), VEC_C_SRC);
    }

    #[test]
    fn zero_and_empty() {
        assert_eq!(decompress(&[], 0).unwrap(), Vec::<u8>::new());
        assert!(decompress(&[], 16).is_err());
    }

    #[test]
    fn truncated_stream_returns_error_not_panic() {
        // 去掉向量尾部若干字节，解压应返回错误或保持不 panic。
        let cut = &VEC_A_COMP[..VEC_A_COMP.len() / 2];
        let _ = decompress(cut, VEC_A_SRC.len());
    }
}
