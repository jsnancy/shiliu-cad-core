//! 临时调试：打印 .cads 每块的 bbox/段数/段坐标（验证分块写入）。
extern crate cads;

fn main() {
    let path = std::env::args().nth(1).expect("usage: cads_inspect <file.cads>");
    let c = cads::Cads::open(&path).expect("open");
    println!("bbox=({},{})-({},{}) cell={} chunks={}", c.header.min_x, c.header.min_y, c.header.max_x, c.header.max_y, c.header.cell, c.chunks.len());
    for i in 0..c.chunks.len() {
        let ch = &c.chunks[i];
        let s = c.segs(i);
        if s.is_empty() { continue; }
        print!("chunk[{i}] bbox=({:.3},{:.3})-({:.3},{:.3}) segs={} ::", ch.min_x, ch.min_y, ch.max_x, ch.max_y, ch.segs);
        for b in s.chunks_exact(24) {
            let f = |o: usize| f32::from_bits(u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]));
            let col = u32::from_le_bytes([b[16], b[17], b[18], b[19]]);
            let w = f(20);
            print!(" ({:.3},{:.3})->({:.3},{:.3}) c={:08x} w={}", f(0), f(4), f(8), f(12), col, w);
        }
        println!();
    }
}
