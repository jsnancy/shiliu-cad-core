//! ACI 调色板与颜色换算。
//!
//! 索引语义：1–9 固定标准色；10–249 为 24 色相 × 10 明暗带；250–255 线性
//! 灰阶；0/256/257 为随块/随层/未定义，不产生具体颜色。

/// ACI 索引 → RGB。`None` 表示该索引没有具体颜色（0/256/257 等）。
pub fn aci_rgb(index: u16) -> Option<(u8, u8, u8)> {
    let (r, g, b) = match index {
        7 => return Some((255, 255, 255)),
        1..=9 => {
            const TABLE: [(u8, u8, u8); 10] = [
                (0, 0, 0),
                (255, 0, 0),
                (255, 255, 0),
                (0, 255, 0),
                (0, 255, 255),
                (0, 0, 255),
                (255, 0, 255),
                (0, 0, 0),
                (128, 128, 128),
                (192, 192, 192),
            ];
            TABLE[index as usize]
        }
        10..=249 => {
            let slot = index - 10;
            let step = slot % 24;
            let band = slot / 24;
            let hue = f64::from(step) / 24.0;
            let sat = if band >= 5 { 0.7 } else { 1.0 };
            let val = (1.0 - f64::from(band) * 0.08_f64).max(0.28);
            hsv_tint(hue, sat, val)
        }
        250..=255 => {
            let gray = (255.0 * f64::from(index - 250) / 5.0) as u8;
            (gray, gray, gray)
        }
        _ => return None,
    };
    Some((r, g, b))
}

/// 0x00RRGGBB → .cads 的 0xAARRGGBB。
pub fn rgb_argb(rgb: u32) -> u32 {
    0xFF00_0000 | (rgb & 0x00FF_FFFF)
}

/// 颜色字段统一成「具体 ACI 或 24 位 RGB」：
/// - 低 24 位 ≤ 0xFF 视为 ACI 索引形（参考实现图层 CMC 的常态）；
/// - 否则视为 0xRRGGBB 真彩色。
pub fn normalize_color(value: u32) -> Option<u32> {
    let low = value & 0x00FF_FFFF;
    if low == 0 {
        None
    } else if low <= 0xFF {
        aci_rgb(low as u16).map(|(r, g, b)| u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b))
    } else {
        Some(low)
    }
}

/// `normalize_color` 的逆：把索引/真彩统一成 `EntityColor` 可承载的形式。
pub fn color_to_aci_or_rgb(value: u32) -> (u16, Option<u32>) {
    let low = value & 0x00FF_FFFF;
    if low != 0 && low <= 0xFF {
        (low as u16, None)
    } else {
        (0, Some(low))
    }
}

fn hsv_tint(h: f64, s: f64, v: f64) -> (u8, u8, u8) {
    let sector = ((h * 6.0) as i32) % 6;
    let frac = h * 6.0 - (h * 6.0).floor();
    let p = v * (1.0 - s);
    let q = v * (1.0 - frac * s);
    let t = v * (1.0 - (1.0 - frac) * s);
    let (r, g, b) = match sector {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    (
        (r * 255.0 + 0.5) as u8,
        (g * 255.0 + 0.5) as u8,
        (b * 255.0 + 0.5) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_aci_indexes() {
        assert_eq!(aci_rgb(1), Some((255, 0, 0)));
        assert_eq!(aci_rgb(2), Some((255, 255, 0)));
        assert_eq!(aci_rgb(7), Some((255, 255, 255)));
        assert_eq!(aci_rgb(8), Some((128, 128, 128)));
        assert_eq!(aci_rgb(250), Some((0, 0, 0)));
        assert_eq!(aci_rgb(255), Some((255, 255, 255)));
        assert_eq!(aci_rgb(0), None);
        assert_eq!(aci_rgb(256), None);
    }

    #[test]
    fn layer_cmc_index_form() {
        // 0xC3000002 = 方法字节 0xC3 + ACI 2（黄）
        assert_eq!(normalize_color(0xC300_0002), Some(0xFFFF00));
        // 0xC2FF0000 = 真彩红
        assert_eq!(normalize_color(0xC2FF_0000), Some(0xFF0000));
        assert_eq!(color_to_aci_or_rgb(0xC300_0002), (2, None));
        assert_eq!(color_to_aci_or_rgb(0xC2FF_0000), (0, Some(0xFF0000)));
    }
}
