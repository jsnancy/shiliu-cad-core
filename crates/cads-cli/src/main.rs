use std::io::Write;

fn main() {
    let path = std::env::args().nth(1).expect("usage: cads-cli file.cads");
    let t0 = std::time::Instant::now();
    let c = cads::Cads::open(&path).expect("open");
    let t_open = t0.elapsed();
    let h = &c.header;
    println!(
        "cads v{} bbox=({:.2},{:.2})-({:.2},{:.2}) cell={:.2} chunks={} open={:?}",
        h.version, h.min_x, h.min_y, h.max_x, h.max_y, h.cell, h.chunk_count, t_open
    );
    println!(
        "segs={} texts={} fills={} bytes={}",
        c.total_segs(),
        c.total_texts(),
        c.total_fills(),
        std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
    );
    // 逐块校验字节范围，并累计校验和（验证数据通路）。
    let mut sum: u64 = 0;
    let mut checked = 0usize;
    for i in 0..c.chunks.len() {
        let s = c.segs(i);
        checked += s.len();
        for b in s.chunks_exact(24) {
            sum = sum.wrapping_add(b[0..4].iter().fold(0u64, |a, x| a.wrapping_mul(31).wrapping_add(*x as u64)));
        }
    }
    println!("checked_seg_bytes={} checksum={:x}", checked, sum);
    // 第一块前 3 段样例
    if c.chunks.first().map(|x| x.segs).unwrap_or(0) >= 3 {
        let s = c.segs(0);
        for k in 0..3 {
            let o = k * 24;
            let f = |p: usize| f32::from_bits(u32::from_le_bytes([s[p], s[p + 1], s[p + 2], s[p + 3]]));
            println!(
                "seg[{}] ({:.3},{:.3})-({:.3},{:.3}) color={:08x} width={:.3}",
                k, f(o), f(o + 4), f(o + 8), f(o + 12),
                u32::from_le_bytes([s[o + 16], s[o + 17], s[o + 18], s[o + 19]]),
                f(o + 20)
            );
        }
    }
    std::io::stdout().flush().ok();
}
