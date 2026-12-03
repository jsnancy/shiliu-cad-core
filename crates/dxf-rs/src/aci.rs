//! ACI（AutoCAD Color Index）颜色：官方 1..=255 精确 RGB 表。
//!
//! 与 `dwg-rs::color` 的近似表不同，这里逐索引内嵌官方值（生成自参考实现的
//! `aci2rgb`），因为真实图纸大量使用 10..249 的索引色，近似表会偏色。
//! 索引 0（BYBLOCK）与 256（BYLAYER）不是颜色，交由场景层解析。

use crate::aci_table::PALETTE;

/// 白色（ACI 7）的 0xAARRGGBB。
pub const WHITE: u32 = 0xffff_ffff;
/// BYLAYER 的 ACI 索引。
pub const BY_LAYER: u16 = 256;
/// BYBLOCK 的 ACI 索引。
pub const BY_BLOCK: u16 = 0;

/// 把 ACI 索引换成 `(r, g, b)`；0 与 >255 返回 `None`。
pub fn aci_rgb(index: u16) -> Option<(u8, u8, u8)> {
    if !(1..=255).contains(&index) {
        return None;
    }
    let v = PALETTE[index as usize];
    Some((((v >> 16) & 0xff) as u8, ((v >> 8) & 0xff) as u8, (v & 0xff) as u8))
}

/// 把 ACI 索引换成 0xAARRGGBB；0 与 >255 返回 `None`。
pub fn aci_argb(index: u16) -> Option<u32> {
    aci_rgb(index).map(|(r, g, b)| rgb_argb(r, g, b))
}

/// 24 位 RGB → 0xAARRGGBB（完全不透明）。
pub fn rgb_argb(r: u8, g: u8, b: u8) -> u32 {
    0xff00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

/// 32 位真彩（0xRRGGBB 或 0xAARRGGBB）→ 0xAARRGGBB；忽略输入 alpha。
pub fn true_color_argb(rgb: u32) -> u32 {
    rgb_argb(
        ((rgb >> 16) & 0xff) as u8,
        ((rgb >> 8) & 0xff) as u8,
        (rgb & 0xff) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_table_spot_checks() {
        assert_eq!(aci_rgb(1), Some((255, 0, 0)));
        assert_eq!(aci_rgb(2), Some((255, 255, 0)));
        assert_eq!(aci_rgb(7), Some((255, 255, 255)));
        assert_eq!(aci_rgb(8), Some((128, 128, 128)));
        assert_eq!(aci_rgb(9), Some((192, 192, 192)));
        // 30 与 170 是 colors.dxf 用到的索引色，近似表会算错。
        assert_eq!(aci_rgb(30), Some((255, 127, 0)));
        assert_eq!(aci_rgb(170), Some((0, 0, 255)));
        assert_eq!(aci_rgb(251), Some((101, 101, 101)));
        assert_eq!(aci_rgb(255), Some((255, 255, 255)));
        assert_eq!(aci_rgb(0), None);
        assert_eq!(aci_rgb(256), None);
    }

    #[test]
    fn argb_is_opaque() {
        assert_eq!(aci_argb(1), Some(0xffff_0000));
        assert_eq!(true_color_argb(0x00_12_34_56), 0xff12_3456);
        assert_eq!(true_color_argb(0xff12_3456), 0xff12_3456);
    }
}
