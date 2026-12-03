//! `AcDb:Handles` 对象图索引解析。
//!
//! 段数据是一串大端 u16 块长度：
//! - 长度为 2 的块是终止块；
//! - 普通块内容为若干 `(handle UMC 增量, offset MC 增量)` 对，块尾 2 字节
//!   CRC 不计入块长度；
//! - 句柄增量无符号（递增），偏移增量有符号（模块化字符的 0x40 为符号位）。
//!
//! 差分按块从 0 重新累计；损坏的差分项回滚并跳过，保持与参考实现一致的
//! 宽容行为。

use std::io;

use crate::bitstream::invalid;

/// 对象图条目：句柄与该对象记录在 `AcDb:AcDbObjects` 段内的字节偏移。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjectRef {
    pub handle: u64,
    pub offset: u32,
}

/// 解析对象图索引段。
pub fn parse_object_map(data: &[u8]) -> io::Result<Vec<ObjectRef>> {
    let mut objects = Vec::new();
    let mut pos = 0usize;
    loop {
        if data.len().saturating_sub(pos) < 2 {
            break;
        }
        let chunk_size = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if chunk_size == 2 {
            break;
        }
        if chunk_size < 2 || data.len().saturating_sub(pos) < chunk_size - 2 {
            return Err(invalid(format!(
                "对象图块大小非法 {chunk_size}（数据长度 {}，位置 {pos}）",
                data.len()
            )));
        }
        decode_chunk(&data[pos..pos + chunk_size - 2], &mut objects);
        pos += chunk_size - 2;
        if data.len().saturating_sub(pos) < 2 {
            break;
        }
        pos += 2; // 块 CRC
    }
    Ok(objects)
}

fn decode_chunk(chunk: &[u8], out: &mut Vec<ObjectRef>) {
    let mut last_handle: i64 = 0;
    let mut last_offset: i64 = 0;
    let mut pos = 0usize;
    while pos < chunk.len() {
        let (prev_handle, prev_offset) = (last_handle, last_offset);
        let delta_handle = match read_unsigned_modular_char(chunk, &mut pos) {
            Ok(value) => value,
            Err(_) => break,
        };
        let delta_offset = match read_modular_char(chunk, &mut pos) {
            Ok(value) => value,
            Err(_) => break,
        };
        last_handle += delta_handle;
        last_offset += delta_offset;
        if last_handle < 0 || last_offset < 0 || last_offset > 0xFFFF_FFFF {
            last_handle = prev_handle;
            last_offset = prev_offset;
            continue;
        }
        out.push(ObjectRef {
            handle: last_handle as u64,
            offset: last_offset as u32,
        });
    }
}

/// 无符号模块化字符：7 位一组小端累加，最高位为续组标志，至多 5 组。
fn read_unsigned_modular_char(data: &[u8], pos: &mut usize) -> io::Result<i64> {
    let mut value = 0i64;
    let mut shift = 0u32;
    loop {
        if *pos >= data.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "对象图句柄增量截断",
            ));
        }
        let b = data[*pos];
        *pos += 1;
        value |= ((b & 0x7F) as i64) << shift;
        if b & 0x80 == 0 {
            return Ok(value);
        }
        if shift >= 28 {
            return Ok(value);
        }
        shift += 7;
    }
}

/// 有符号模块化字符：终止字节的 0x40 位为符号，取值后按位取负。
fn read_modular_char(data: &[u8], pos: &mut usize) -> io::Result<i64> {
    let mut value = 0i64;
    let mut shift = 0u32;
    while shift < 28 {
        if *pos >= data.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "对象图偏移增量截断",
            ));
        }
        let mut b = data[*pos];
        *pos += 1;
        if b & 0x80 == 0 {
            let negative = b & 0x40 != 0;
            if negative {
                b &= 0xBF;
            }
            value |= (b as i64) << shift;
            return Ok(if negative { -value } else { value });
        }
        value |= ((b & 0x7F) as i64) << shift;
        shift += 7;
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_two_entries_and_stop_chunk() {
        // 块长 5：1 字节块长 + 4 字节负载（handle 0→5，offset 0→0x10），
        // 块尾 2 字节 CRC，随后是长度 2 的终止块。
        let data = [0x00, 0x04, 0x05, 0x10, 0xAA, 0xBB, 0x00, 0x02];
        let refs = parse_object_map(&data).unwrap();
        assert_eq!(
            refs,
            vec![ObjectRef {
                handle: 5,
                offset: 0x10
            }]
        );
    }

    #[test]
    fn decodes_negative_offset_delta() {
        // 两个条目：handle 5/offset 0x10，再 handle +1、offset -0x10。
        // -0x10 的模块化编码：0x40|0x10 = 0x50。
        let data = [0x00, 0x07, 0x05, 0x10, 0x01, 0x50, 0xAA, 0xBB, 0x00, 0x02];
        let refs = parse_object_map(&data).unwrap();
        assert_eq!(refs[1].handle, 6);
        assert_eq!(refs[1].offset, 0);
    }

    #[test]
    fn rejects_oversized_chunk() {
        assert!(parse_object_map(&[0x00, 0x20, 0x00]).is_err());
    }
}
