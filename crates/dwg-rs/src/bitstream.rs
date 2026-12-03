//! DWG 位流读取原语（std only）。
//!
//! DWG 的字段大多按位打包：`BS`/`BL`/`MS`/`UMC`/`OT` 等都有可变宽度前缀，
//! 对象记录体还可能从字节中间开始。这里保留 参考实现里 `BitStream`
//! 的关键语义（MSB-first 位序、小端字读取、二维前缀编码），只实现对象图
//! 第一阶段需要的子集。

use std::io;

/// 原始句柄（H）读取结果：高 4 位 code，低 4 位字节数，数值大端。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandleRef {
    pub code: u8,
    pub value: u64,
}

/// 位读取错误。
pub fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// 一个按 MSB-first 读取的位流游标。
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    /// 当前字节下标。
    pos: usize,
    /// 当前字节内已消费的位数（0..=7）。
    sub: u8,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            sub: 0,
        }
    }

    /// 从绝对位偏移创建（用于类段字符串流等按位定位的场景）。
    pub fn at_bit(data: &'a [u8], bit: u64) -> io::Result<Self> {
        let byte = usize::try_from(bit / 8).map_err(|_| invalid("位偏移超出 usize"))?;
        if byte > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "位偏移超出数据长度",
            ));
        }
        Ok(Self {
            data,
            pos: byte,
            sub: (bit % 8) as u8,
        })
    }

    pub fn data(&self) -> &'a [u8] {
        self.data
    }

    pub fn bit_pos(&self) -> u64 {
        self.pos as u64 * 8 + self.sub as u64
    }

    pub fn byte_pos(&self) -> usize {
        self.pos
    }

    pub fn sub(&self) -> u8 {
        self.sub
    }

    pub fn set_bit_pos(&mut self, bit: u64) -> io::Result<()> {
        let reader = Self::at_bit(self.data, bit)?;
        self.pos = reader.pos;
        self.sub = reader.sub;
        Ok(())
    }

    /// 跳过 n 个位（越界报意外结束）。
    pub fn skip_bits(&mut self, n: u64) -> io::Result<()> {
        let target = self.bit_pos().saturating_add(n);
        if target > (self.data.len() as u64) * 8 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "位流意外结束",
            ));
        }
        self.set_bit_pos(target)
    }

    pub fn align_byte(&mut self) {
        if self.sub != 0 {
            self.sub = 0;
            self.pos += 1;
        }
    }

    /// 当前位流剩余位数（字节长度换算成位，勿与字节数混用）。
    pub fn remaining_bits(&self) -> u64 {
        (self.data.len() as u64)
            .saturating_mul(8)
            .saturating_sub(self.bit_pos())
    }

    /// 读取单个原始位。
    pub fn read_bit(&mut self) -> io::Result<u8> {
        if self.pos >= self.data.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "位流意外结束",
            ));
        }
        let value = (self.data[self.pos] & (0x80 >> self.sub)) >> (7 - self.sub);
        if self.sub == 7 {
            self.sub = 0;
            self.pos += 1;
        } else {
            self.sub += 1;
        }
        Ok(value)
    }

    /// 读取 n（≤64）个位，按 MSB-first 组装。
    pub fn read_bits_msb(&mut self, n: u8) -> io::Result<u64> {
        if n > 64 {
            return Err(invalid(format!("位读取宽度超限 {n}")));
        }
        let mut value = 0u64;
        let mut remaining = n as usize;
        if self.sub != 0 && remaining > 0 {
            if self.pos >= self.data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "位流意外结束",
                ));
            }
            let avail = 8 - self.sub as usize;
            let take = avail.min(remaining);
            let seg = ((self.data[self.pos] >> (avail - take)) as u64) & ((1u64 << take) - 1);
            value = (value << take) | seg;
            remaining -= take;
            self.sub += take as u8;
            if self.sub == 8 {
                self.sub = 0;
                self.pos += 1;
            }
        }
        while remaining >= 8 {
            if self.pos >= self.data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "位流意外结束",
                ));
            }
            value = (value << 8) | self.data[self.pos] as u64;
            self.pos += 1;
            remaining -= 8;
        }
        while remaining > 0 {
            if self.pos >= self.data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "位流意外结束",
                ));
            }
            value = (value << 1) | ((self.data[self.pos] >> (7 - self.sub)) & 1) as u64;
            if self.sub == 7 {
                self.sub = 0;
                self.pos += 1;
            } else {
                self.sub += 1;
            }
            remaining -= 1;
        }
        Ok(value)
    }

    /// 读取一个原始字节；跨字节边界时按位拼合。
    pub fn read_rc(&mut self) -> io::Result<u8> {
        if self.sub == 0 {
            if self.pos >= self.data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "位流意外结束",
                ));
            }
            let b = self.data[self.pos];
            self.pos += 1;
            return Ok(b);
        }
        if self.pos >= self.data.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "位流意外结束",
            ));
        }
        let mut joined = (self.data[self.pos] as u16) << self.sub;
        if self.pos + 1 < self.data.len() {
            joined |= (self.data[self.pos + 1] as u16) >> (8 - self.sub);
        }
        self.pos += 1;
        Ok((joined & 0xFF) as u8)
    }

    /// 连续读取 n 个原始字节。
    /// 读取 2 位（BB）。
    pub fn read_bb(&mut self) -> io::Result<u8> {
        Ok(self.read_bits_msb(2)? as u8)
    }

    /// 读取 8 字节小端 IEEE 双精度（RD）。
    pub fn read_rd(&mut self) -> io::Result<f64> {
        let raw = self.read_rcs(8)?;
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&raw);
        Ok(f64::from_le_bytes(bytes))
    }

    /// 位压缩双精度（BD）：0→RD，1→1.0，2→0.0，3→0.0。
    pub fn read_bd(&mut self) -> io::Result<f64> {
        match self.read_bb()? {
            0 => self.read_rd(),
            1 => Ok(1.0),
            _ => Ok(0.0),
        }
    }

    /// 三维点（3BD）。
    pub fn read_3bd(&mut self) -> io::Result<[f64; 3]> {
        Ok([self.read_bd()?, self.read_bd()?, self.read_bd()?])
    }

    /// 与默认值相关的差分双精度（DD）。
    pub fn read_dd(&mut self, default: f64) -> io::Result<f64> {
        match self.read_bb()? {
            0 => Ok(default),
            3 => self.read_rd(),
            1 => {
                let mut bytes = default.to_le_bytes();
                for byte in bytes.iter_mut().take(4) {
                    *byte = self.read_rc()?;
                }
                Ok(f64::from_le_bytes(bytes))
            }
            2 => {
                let mut bytes = default.to_le_bytes();
                for index in 4..6 {
                    bytes[index] = self.read_rc()?;
                }
                for byte in bytes.iter_mut().take(4) {
                    *byte = self.read_rc()?;
                }
                Ok(f64::from_le_bytes(bytes))
            }
            _ => Ok(default),
        }
    }

    /// 位厚度（BT）：R2000+ 先读 1 位 mode（1→0.0），R13/R14 直接 BD。
    pub fn read_bt(&mut self, legacy: bool) -> io::Result<f64> {
        if legacy {
            return self.read_bd();
        }
        if self.read_bit()? == 1 {
            Ok(0.0)
        } else {
            self.read_bd()
        }
    }

    /// 挤出方向（BE）：R2000+ 1 位 flag（1→(0,0,1)），R13/R14 直接 3BD。
    pub fn read_be(&mut self, legacy: bool) -> io::Result<[f64; 3]> {
        if legacy {
            return self.read_3bd();
        }
        if self.read_bit()? == 1 {
            Ok([0.0, 0.0, 1.0])
        } else {
            self.read_3bd()
        }
    }

    /// 位压缩超长整型（BLL）：3 位长度码。
    pub fn read_bll(&mut self) -> io::Result<u64> {
        let length = self.read_bits_msb(3)? as u8;
        Ok(match length {
            0 => 0,
            1 => self.read_rc()? as u64,
            2 => self.read_rs()? as u64,
            4 => self.read_rl()? as u64,
            other => {
                let mut value = 0u64;
                for _ in 0..other {
                    value = (value << 8) | self.read_rc()? as u64;
                }
                value
            }
        })
    }

    /// 句柄原语（H）：RC 高 4 位 code、低 4 位字节数，随后大端组装。
    pub fn read_h(&mut self) -> io::Result<HandleRef> {
        let first = self.read_rc()?;
        let code = first >> 4;
        let counter = first & 0x0F;
        if counter > 4 {
            return Err(invalid(format!("非法句柄字节数 {counter}")));
        }
        let mut value = 0u64;
        for _ in 0..counter {
            value = (value << 8) | self.read_rc()? as u64;
        }
        Ok(HandleRef { code, value })
    }

    pub fn read_rcs(&mut self, n: usize) -> io::Result<Vec<u8>> {
        if self.sub == 0 {
            if self.pos + n > self.data.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "位流意外结束",
                ));
            }
            let out = self.data[self.pos..self.pos + n].to_vec();
            self.pos += n;
            return Ok(out);
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.read_rc()?);
        }
        Ok(out)
    }

    /// 16 位小端字。
    pub fn read_rs(&mut self) -> io::Result<u16> {
        let lo = self.read_rc()? as u16;
        let hi = self.read_rc()? as u16;
        Ok((hi << 8) | lo)
    }

    /// 32 位小端长字。
    pub fn read_rl(&mut self) -> io::Result<u32> {
        let lo = self.read_rs()? as u32;
        let hi = self.read_rs()? as u32;
        Ok((hi << 16) | lo)
    }

    /// 位压缩短整数：2 位前缀区分 RS / RC / 0 / 256。
    pub fn read_bs(&mut self) -> io::Result<u16> {
        let prefix = self.read_bits_msb(2)?;
        match prefix {
            0 => self.read_rs(),
            1 => Ok(self.read_rc()? as u16),
            3 => Ok(256),
            _ => Ok(0),
        }
    }

    /// 位压缩长整数。
    pub fn read_bl(&mut self) -> io::Result<u32> {
        let prefix = self.read_bits_msb(2)?;
        match prefix {
            0 => self.read_rl(),
            1 => Ok(self.read_rc()? as u32),
            3 => Ok(256),
            _ => Ok(0),
        }
    }

    /// 模块化短整数（对象记录 size）：每组 15 位，最高位为续组标志。
    pub fn read_ms(&mut self) -> io::Result<u32> {
        let first = self.read_rs()?;
        let mut value = (first & 0x7FFF) as u32;
        if first & 0x8000 == 0 {
            return Ok(value);
        }
        let second = self.read_rs()?;
        value |= ((second & 0x7FFF) as u32) << 15;
        Ok(value)
    }

    /// 无符号模块化字符（最多 5 组，覆盖 35 位）。
    pub fn read_umc(&mut self) -> io::Result<u32> {
        let mut value = 0u32;
        let mut shift = 0u32;
        loop {
            let b = self.read_rc()?;
            value |= ((b & 0x7F) as u32) << shift;
            if b & 0x80 == 0 {
                return Ok(value);
            }
            if shift >= 28 {
                return Ok(value);
            }
            shift += 7;
        }
    }

    /// R2010+ 对象类型码：BB 0→RC、1→RC+0x1F0、2/3→RS。
    pub fn read_ot(&mut self) -> io::Result<u16> {
        let opcode = self.read_bits_msb(2)?;
        match opcode {
            0 => Ok(self.read_rc()? as u16),
            1 => Ok(self.read_rc()? as u16 + 0x01F0),
            _ => self.read_rs(),
        }
    }

    /// 文本（TV）：BS 长度 + 字节流，过滤内嵌 NUL。
    pub fn read_tv(&mut self) -> io::Result<String> {
        let length = self.read_bs()? as usize;
        if length > 0x4000 {
            return Err(invalid(format!("TV 文本长度异常 {length}")));
        }
        let raw = self.read_rcs(length)?;
        let filtered: Vec<u8> = raw.into_iter().filter(|b| *b != 0).collect();
        Ok(String::from_utf8_lossy(&filtered).into_owned())
    }

    /// UTF-16LE 文本（TU）：BS 长度 + 长度个 16 位单元。
    pub fn read_tu(&mut self) -> io::Result<String> {
        let length = self.read_bs()? as usize;
        if length > 0x4000 {
            return Err(invalid(format!("TU 文本长度异常 {length}")));
        }
        let raw = self.read_rcs(length * 2)?;
        let mut units = Vec::with_capacity(length);
        for i in 0..length {
            units.push(u16::from_le_bytes([raw[2 * i], raw[2 * i + 1]]));
        }
        Ok(String::from_utf16_lossy(&units))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ms_roundtrip_small_and_large() {
        // 小值：15 位内单组，小端 RS。
        let data = [0x34, 0x12];
        assert_eq!(BitReader::new(&data).read_ms().unwrap(), 0x1234);
        // 大值：首组最高位置 1，第二组左移 15。
        let data = [0x02, 0x80, 0x01, 0x00];
        assert_eq!(BitReader::new(&data).read_ms().unwrap(), 0x0000_8002);
    }

    #[test]
    fn bs_prefixes() {
        // 前缀 00 → RS 0x1234（位流不按字节对齐：00|00110100|00010010）。
        assert_eq!(BitReader::new(&[0x0D, 0x04, 0x80]).read_bs().unwrap(), 0x1234);
        // 前缀 01 → RC 0x7F（01|01111111）。
        assert_eq!(BitReader::new(&[0x5F, 0xC0]).read_bs().unwrap(), 0x7F);
        // 前缀 11 → 256。
        assert_eq!(BitReader::new(&[0xC0]).read_bs().unwrap(), 256);
        // 前缀 10 → 0。
        assert_eq!(BitReader::new(&[0x80]).read_bs().unwrap(), 0);
    }

    #[test]
    fn ot_prefixes() {
        // 00|00010011。
        assert_eq!(BitReader::new(&[0x04, 0xC0]).read_ot().unwrap(), 0x13);
        // 01|00000101。
        assert_eq!(BitReader::new(&[0x41, 0x40]).read_ot().unwrap(), 0x1F5);
        // 10|00110100|00010010。
        assert_eq!(BitReader::new(&[0x8D, 0x04, 0x80]).read_ot().unwrap(), 0x1234);
    }

    #[test]
    fn umc_handles_continuation() {
        let data = [0x81, 0x02];
        assert_eq!(BitReader::new(&data).read_umc().unwrap(), 0x101);
    }
}
