//! wasm32 的 iconv 兼容层。
//!
//! `dwg-rs` 的 GBK 解码（`crates/dwg-rs/src/entities/text.rs`）直接以
//! `extern "C"` 调用系统 iconv：native 链接 macOS libiconv / Linux glibc，
//! 但 wasm32-unknown-unknown 没有这些符号，链接期会报
//! `undefined symbol: iconv_open / iconv / iconv_close`。约束不允许改动
//! `dwg-rs`，因此由本 crate 导出同名符号，只实现 dwg-rs 实际用到的
//! 「GBK → UTF-8」一条转换（内置码表、纯 Rust、无系统依赖）。
//!
//! 语义与 iconv 对齐：`iconv_open` 支持该组合返回非空句柄、否则返回
//! `(iconv_t)-1`；`iconv` 成功返回 0，输出缓冲不足返回 `(size_t)-1`；
//! `iconv_close` 返回 0（无状态，不需要释放）。

use std::os::raw::{c_char, c_int, c_void};

/// GBK 双字节码表：lead 0x81..=0xFE（126 行）× trail 0x40..=0x7E、0x80..=0xFE
/// （190 列），每项 u16 little-endian；0 表示该码位未映射。
///
/// 表由 Python `bytes.decode("gbk")` 生成（GBK 1.0，与 macOS libiconv 的 GBK 一致），
/// 覆盖 21,791 个双字节码位，全部落在 BMP 内。
static GBK_TABLE: &[u8; 23940 * 2] = include_bytes!("gbk.bin");

/// 合法句柄：无状态转换，用非空哨兵值（`iconv_t` 只会被本模块解读）。
const HANDLE: *mut c_void = 1 as *mut c_void;
/// iconv 失败返回值 `(iconv_t)-1` / `(size_t)-1`。
const FAILED: *mut c_void = usize::MAX as *mut c_void;

fn lookup(lead: u8, trail: u8) -> Option<char> {
    if !(0x81..=0xFE).contains(&lead) || !(0x40..=0xFE).contains(&trail) || trail == 0x7F {
        return None;
    }
    let index = (lead as usize - 0x81) * 190 + (trail as usize - 0x40)
        - usize::from(trail > 0x7F);
    let at = index * 2;
    let code = u16::from_le_bytes([GBK_TABLE[at], GBK_TABLE[at + 1]]);
    if code == 0 {
        None
    } else {
        char::from_u32(code as u32)
    }
}

/// GBK → UTF-8；非法字节按替换字符处理（iconv 会报 EILSEQ，但调用方
/// `dwg-rs::entities::text::gbk_to_utf8` 忽略返回值，只取已产出的字节）。
fn gbk_to_utf8(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len() * 3 / 2 + 4);
    let mut index = 0;
    while index < input.len() {
        let byte = input[index];
        if byte < 0x80 {
            out.push(byte as char);
            index += 1;
        } else if let Some(ch) = input.get(index + 1).and_then(|&trail| lookup(byte, trail)) {
            out.push(ch);
            index += 2;
        } else {
            out.push('\u{FFFD}');
            index += 1;
        }
    }
    out
}

unsafe fn name_at(ptr: *const c_char) -> Option<Vec<u8>> {
    if ptr.is_null() {
        return None;
    }
    Some(std::ffi::CStr::from_ptr(ptr).to_bytes().to_vec())
}

fn is_utf8(name: &[u8]) -> bool {
    name == b"UTF-8" || name == b"UTF8" || name.eq_ignore_ascii_case(b"utf-8")
}

fn is_gbk(name: &[u8]) -> bool {
    name == b"GBK" || name.eq_ignore_ascii_case(b"gbk") || name.eq_ignore_ascii_case(b"cp936")
}

#[no_mangle]
pub unsafe extern "C" fn iconv_open(tocode: *const c_char, fromcode: *const c_char) -> *mut c_void {
    let (Some(tocode), Some(fromcode)) = (name_at(tocode), name_at(fromcode)) else {
        return FAILED;
    };
    if is_utf8(&tocode) && is_gbk(&fromcode) {
        HANDLE
    } else {
        FAILED
    }
}

#[no_mangle]
pub unsafe extern "C" fn iconv(
    cd: *mut c_void,
    inbuf: *mut *mut c_char,
    inbytesleft: *mut usize,
    outbuf: *mut *mut c_char,
    outbytesleft: *mut usize,
) -> usize {
    if cd.is_null() || cd == FAILED || inbuf.is_null() || outbuf.is_null() {
        return usize::MAX;
    }
    let src = *inbuf as *const u8;
    let src_len = *inbytesleft;
    let dst = *outbuf as *mut u8;
    let dst_cap = *outbytesleft;
    if src.is_null() || dst.is_null() {
        return usize::MAX;
    }

    let decoded = gbk_to_utf8(std::slice::from_raw_parts(src, src_len));
    let bytes = decoded.as_bytes();
    let written = bytes.len().min(dst_cap);
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, written);

    *outbuf = dst.add(written) as *mut c_char;
    *outbytesleft = dst_cap - written;
    // 输入已整体消费（dwg-rs 一次转换一个字符串，不依赖部分消费语义）。
    *inbuf = (src as *mut c_char).add(src_len);
    *inbytesleft = 0;

    if written < bytes.len() {
        usize::MAX
    } else {
        0
    }
}

#[no_mangle]
pub extern "C" fn iconv_close(cd: *mut c_void) -> c_int {
    let _ = cd;
    0
}
