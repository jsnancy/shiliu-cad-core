//! DWG 使用的 CRC-16/ARC（反射多项式 0xA001）实现。
//!
//! 与参考实现的 CRC16 原语 `Crc16DWG`
//! 完全同源：文件头 / system section 的惯例初值为 `0xC0C1`，R2000 对象图
//! 块惯例为 `0x0000`。本阶段只计算、不阻断解析——R2004+ 的 system section
//! 头部虽然留有 32 位校验字段，但算法没有参考（参考实现也不校验），因此
//! 阶段二对每个装配出的段打印的是「解压后字节的 CRC16」，作为 两份实现
//! 输出逐字节一致性的诊断值，而不是 DWG 内嵌的校验和。

/// DWG 文件头 / system section 惯用的 CRC16 初值。
pub const DWG_CRC_SEED: u16 = 0xC0C1;
/// R2000 对象图块惯用的 CRC16 初值（本阶段未用到，留作下一阶段）。
pub const R2000_OBJECT_CRC_SEED: u16 = 0x0000;

const fn build_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u16;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xA001
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC16_TABLE: [u16; 256] = build_table();

/// 以 `seed` 为初值计算 CRC-16/ARC。
///
/// 支持链式分段：`crc16_arc(seed, a || b) == crc16_arc(crc16_arc(seed, a), b)`。
pub fn crc16_arc(seed: u16, data: &[u8]) -> u16 {
    let mut crc = seed;
    for &byte in data {
        crc = (crc >> 8) ^ CRC16_TABLE[((crc ^ u16::from(byte)) & 0xFF) as usize];
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_arc_check_value() {
        // CRC-16/ARC 的标准校验值：初值 0x0000，输入 "123456789"。
        assert_eq!(crc16_arc(0x0000, b"123456789"), 0xBB3D);
    }

    #[test]
    fn chaining_matches_single_pass() {
        let seed = DWG_CRC_SEED;
        let (a, b) = (b"AcDb:".as_slice(), b"AcDbObjects".as_slice());
        let mut whole = a.to_vec();
        whole.extend_from_slice(b);
        assert_eq!(
            crc16_arc(crc16_arc(seed, a), b),
            crc16_arc(seed, &whole)
        );
    }

    #[test]
    fn empty_input_returns_seed() {
        assert_eq!(crc16_arc(DWG_CRC_SEED, b""), DWG_CRC_SEED);
    }
}
