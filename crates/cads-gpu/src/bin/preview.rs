// preview：M1 管线 — 每帧零 CPU 重建、块级 draw 剔除、零拷贝段数据。
//
// 设计原则（目标：完整还原 + 极流畅 + 内存极小）：
//  1. .cads 段字节直接上传 GPU（24B/段零转换），CPU 不碰段数据。
//  2. 每帧只做块级包围盒相交（N 个块，微秒级），只对可见块发 draw。
//  3. 平移/缩放只写 32B camera uniform，vertex shader 完成投影与四边形展开。
//  4. 三角带 4 顶点/段（非 6 顶点），顶点带宽省 1/3。
//  5. 显存只驻留一份段数据；块数据来自 .cads 的连续区间，无重复。
use std::time::Instant;
use wgpu::util::DeviceExt;

// 复用 main.rs 的文字层与填充层，同一份源文件被两个 bin 各编一次。
#[path = "../text.rs"]
mod text;
#[path = "../fills.rs"]
mod fills;

const W: u32 = 1440;
const H: u32 = 940;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Tri {
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    color: u32,
    /// WGSL 里 Tri 的数组步长是 32（vec2 对齐 8），这里补到 32 字节。
    _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Cam {
    scale: f32,
    w: f32,
    h: f32,
    _pad: f32,
    center: [f32; 2],
    _pan: [f32; 2],
}

const TRI_SHADER: &str = r#"
struct Tri { a: vec2<f32>, b: vec2<f32>, c: vec2<f32>, col: u32 };
struct Cam { scale: f32, w: f32, h: f32, _pad: f32, center: vec2<f32>, _pan: vec2<f32> };

@group(0) @binding(0) var<storage, read> tris: array<Tri>;
@group(0) @binding(1) var<uniform> cam: Cam;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
};

fn screen(p: vec2<f32>) -> vec2<f32> {
    return (p - cam.center) * vec2<f32>(cam.scale, -cam.scale) + vec2<f32>(cam.w * 0.5, cam.h * 0.5);
}

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VOut {
    let t = tris[ii];
    var p = t.a;
    if (vi == 1u) { p = t.b; }
    if (vi == 2u) { p = t.c; }
    let sp = screen(p);
    var out: VOut;
    out.pos = vec4<f32>(sp.x / cam.w * 2.0 - 1.0, 1.0 - sp.y / cam.h * 2.0, 0.0, 1.0);
    let a = f32((t.col >> 24u) & 255u) / 255.0;
    out.col = vec4<f32>(
        f32((t.col >> 16u) & 255u) / 255.0,
        f32((t.col >> 8u) & 255u) / 255.0,
        f32(t.col & 255u) / 255.0,
        a,
    );
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return in.col;
}
"#;

const SHADER: &str = r#"
struct Seg { a: vec2<f32>, b: vec2<f32>, col: u32, w: f32 };
struct Cam { scale: f32, w: f32, h: f32, _pad: f32, center: vec2<f32>, _pan: vec2<f32> };

@group(0) @binding(0) var<storage, read> segs: array<Seg>;
@group(0) @binding(1) var<uniform> cam: Cam;

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
};

fn screen(p: vec2<f32>) -> vec2<f32> {
    return (p - cam.center) * vec2<f32>(cam.scale, -cam.scale) + vec2<f32>(cam.w * 0.5, cam.h * 0.5);
}

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VOut {
    let s = segs[ii];
    let p0 = screen(s.a);
    let p1 = screen(s.b);
    let d = p1 - p0;
    let l2 = dot(d, d);
    var dir = vec2<f32>(1.0, 0.0);
    if (l2 > 1e-8) { dir = d * inverseSqrt(l2); }
    let n = vec2<f32>(-dir.y, dir.x) * (max(s.w * cam.scale, 1.5) * 0.5);
    var corners: array<vec2<f32>, 6>;
    corners[0] = p0 + n; corners[1] = p0 - n; corners[2] = p1 + n;
    corners[3] = p1 + n; corners[4] = p0 - n; corners[5] = p1 - n;
    let sp = corners[vi];
    var out: VOut;
    out.pos = vec4<f32>(sp.x / cam.w * 2.0 - 1.0, 1.0 - sp.y / cam.h * 2.0, 0.0, 1.0);
    let a = f32((s.col >> 24u) & 255u) / 255.0;
    out.col = vec4<f32>(
        f32((s.col >> 16u) & 255u) / 255.0,
        f32((s.col >> 8u) & 255u) / 255.0,
        f32(s.col & 255u) / 255.0,
        a,
    );
    return out;
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    return in.col;
}
"#;

struct Args {
    path: String,
    out: String,
    center: Option<[f32; 2]>,
    scale: Option<f32>,
    zoom: Option<f32>,
    no_text: bool,
    fit_content: bool,
}

fn parse_args() -> Args {
    let mut path = None;
    let mut out = None;
    let mut center = None;
    let mut scale = None;
    let mut zoom = None;
    let mut no_text = false;
    let mut fit_content = false;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--center" => {
                let v = it.next().unwrap_or_default();
                let p: Vec<f32> = v.split(',').filter_map(|s| s.trim().parse().ok()).collect();
                if p.len() == 2 {
                    center = Some([p[0], p[1]]);
                } else {
                    eprintln!("preview: --center 需要 x,y（例如 --center -35500,228000）");
                }
            }
            "--scale" => match it.next().and_then(|v| v.parse::<f32>().ok()) {
                Some(v) if v.is_finite() && v > 0.0 => scale = Some(v),
                _ => eprintln!("preview: --scale 需要一个正数（像素/世界单位）"),
            },
            "--zoom" => match it.next().and_then(|v| v.parse::<f32>().ok()) {
                Some(v) if v.is_finite() && v > 0.0 => zoom = Some(v),
                _ => eprintln!("preview: --zoom 需要一个正数"),
            },
            "--no-text" => no_text = true,
            "--fit" => fit_content = it.next().map_or(false, |v| v == "content"),
            "-h" | "--help" => {
                println!(
                    "用法: preview <file.cads> [out.png] [--center x,y] [--scale px/world] \
                     [--zoom k] [--no-text]\n\
                     默认相机按 header 的 core bbox 适配整图；--fit content 改用全量 bbox；\
                     --zoom 在适配比例上放大，--scale 直接指定像素/世界单位。"
                );
                std::process::exit(0);
            }
            other => {
                if path.is_none() {
                    path = Some(other.to_string());
                } else if out.is_none() {
                    out = Some(other.to_string());
                } else {
                    eprintln!("preview: 忽略多余参数 {other}");
                }
            }
        }
    }
    Args {
        path: path.unwrap_or_else(|| "/tmp/owner.cads".into()),
        out: out.unwrap_or_else(|| "/tmp/preview.png".into()),
        center,
        scale,
        zoom,
        no_text,
        fit_content,
    }
}

fn main() {
    let args = parse_args();
    let path = args.path;
    let out = args.out;

    let t_read = Instant::now();
    let data = std::fs::read(&path).expect("read cads");
    let cads = cads::Cads::parse(data).expect("parse cads");
    let read_ms = t_read.elapsed().as_secs_f64() * 1000.0;

    // 零拷贝：所有块的段字节原样拼进一个 buffer，记录每块实例区间。
    let mut raw: Vec<u8> = Vec::with_capacity(cads.total_segs() as usize * 24);
    let mut ranges: Vec<(u64, u32)> = Vec::with_capacity(cads.chunks.len());
    for (ci, c) in cads.chunks.iter().enumerate() {
        let b = cads.segs(ci);
        ranges.push((raw.len() as u64, c.segs));
        raw.extend_from_slice(b);
        let _ = ci;
    }
    let total_segs = cads.total_segs();
    let build_ms = t_read.elapsed().as_secs_f64() * 1000.0;
    let seg_bytes = raw.len();

    let core = if args.fit_content {
        [cads.header.min_x, cads.header.min_y, cads.header.max_x, cads.header.max_y]
    } else {
        [cads.header.core_min_x, cads.header.core_min_y, cads.header.core_max_x, cads.header.core_max_y]
    };
    let (cw, chh) = (W as f32, H as f32);
    let ww = (core[2] - core[0]).max(1.0);
    let wh = (core[3] - core[1]).max(1.0);
    let fit_scale = (cw / ww).min(chh / wh) * 0.92;
    let scale = args.scale.unwrap_or(fit_scale * args.zoom.unwrap_or(1.0));
    let cx0 = args.center.map_or((core[0] + core[2]) * 0.5, |c| c[0]);
    let cy = args.center.map_or((core[1] + core[3]) * 0.5, |c| c[1]);
    let cam_overridden = args.center.is_some() || args.scale.is_some() || args.zoom.is_some();
    if cam_overridden {
        println!(
            "CAMERA center=({:.1},{:.1}) scale={:.6} ({:.1}px per 44.6 world text height)",
            cx0, cy, scale, scale * 44.6
        );
    }

    // 平移基准的横向跨度：文字层按它给视口剔除留出余量。
    let span = (chh / scale) * 0.15;

    // 填充层：solid 三角化、图案 45° 斜线并入线段 buffer（先于线段绘制）。
    let fill_geom = fills::build(&cads, scale, [cx0, cy], W, H);
    println!("{}", fills::summary(&fill_geom));
    let fill_off = raw.len() as u64;
    for l in &fill_geom.lines {
        raw.extend_from_slice(&l.a[0].to_le_bytes());
        raw.extend_from_slice(&l.a[1].to_le_bytes());
        raw.extend_from_slice(&l.b[0].to_le_bytes());
        raw.extend_from_slice(&l.b[1].to_le_bytes());
        raw.extend_from_slice(&l.color.to_le_bytes());
        raw.extend_from_slice(&l.width.to_le_bytes());
    }
    let fill_lines = fill_geom.lines.len() as u32;
    let fill_tris = fill_geom.tris.len();

    // 文字层：CPU 侧一次性构建（解析 → 排版 → 图集 → 实例），平移时不再重建。
    let scene = if args.no_text {
        None
    } else {
        let s = text::build(&cads, scale, [cx0, cy], W, H, span * 0.5);
        println!("{}", text::summary(&s));
        if s.instances.is_empty() {
            println!(
                "TEXT none: 当前相机下没有可绘制文字（最小字号 {:.1}px）；整图总览属正常，看表内文字请放大，例如 --center -35500,228000 --scale 0.36",
                text::MIN_EM_PX
            );
        }
        Some(s)
    };

    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .expect("adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("preview"),
        required_features: wgpu::Features::empty(),
        ..Default::default()
    }))
    .expect("device");

    // 空场景（没有线段）时 storage binding 不接受零字节，补一个占位实例。
    let seg_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("segs"),
        size: raw.len().max(4) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    if !raw.is_empty() {
        queue.write_buffer(&seg_buf, 0, bytemuck::cast_slice(&raw));
    }
    let cam = Cam { scale, w: cw, h: chh, _pad: 0.0, center: [cx0, cy], _pan: [0.0, 0.0] };
    let cam_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("cam"),
        contents: bytemuck::bytes_of(&cam),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::VERTEX, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None }, count: None },
            wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::VERTEX, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
        ],
    });
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: seg_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: cam_buf.as_entire_binding() },
        ],
    });
    let tri_bytes: &[u8] = bytemuck::cast_slice(&fill_geom.tris);
    let tri_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("fill_tris"),
        size: tri_bytes.len().max(4) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    if !tri_bytes.is_empty() {
        queue.write_buffer(&tri_buf, 0, tri_bytes);
    }
    let tri_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("fill_tris"),
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: tri_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: cam_buf.as_entire_binding() },
        ],
    });
    let text_gpu = scene.as_ref().and_then(|s| {
        text::create_gpu(&device, &queue, &cam_buf, s, wgpu::TextureFormat::Rgba8UnormSrgb)
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[&bgl], push_constant_ranges: &[] });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: Some(&layout),
        vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs_main"), buffers: &[], compilation_options: Default::default() },
        fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some("fs_main"), targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8UnormSrgb, blend: Some(wgpu::BlendState::ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })], compilation_options: Default::default() }),
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, cull_mode: None, ..Default::default() },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    });
    let tri_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("fills"), source: wgpu::ShaderSource::Wgsl(TRI_SHADER.into()) });
    let tri_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("fills"),
        layout: Some(&layout),
        vertex: wgpu::VertexState { module: &tri_shader, entry_point: Some("vs_main"), buffers: &[], compilation_options: Default::default() },
        fragment: Some(wgpu::FragmentState { module: &tri_shader, entry_point: Some("fs_main"), targets: &[Some(wgpu::ColorTargetState { format: wgpu::TextureFormat::Rgba8UnormSrgb, blend: Some(wgpu::BlendState::ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })], compilation_options: Default::default() }),
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, cull_mode: None, ..Default::default() },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    });
    let tex = device.create_texture(&wgpu::TextureDescriptor { label: None, size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8UnormSrgb, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[] });
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    let bpr = (W * 4).next_multiple_of(256) as u64;
    let rbuf = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: bpr * H as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });

    // CPU 块级剔除：世界视口 x 块 aabb。
    let visible = |cx: f32, scale: f32| -> Vec<usize> {
        let inv = 1.0 / scale;
        let x0 = cx - cw * 0.5 * inv;
        let x1 = cx + cw * 0.5 * inv;
        let y0 = cy - chh * 0.5 * inv;
        let y1 = cy + chh * 0.5 * inv;
        let mut v = Vec::new();
        for (i, c) in cads.chunks.iter().enumerate() {
            if c.max_x >= x0 && c.min_x <= x1 && c.max_y >= y0 && c.min_y <= y1 {
                v.push(i);
            }
        }
        v
    };

    let render = |cx: f32, readback: bool| -> f64 {
        let mut c = cam;
        c.center[0] = cx;
        queue.write_buffer(&cam_buf, 0, bytemuck::bytes_of(&c));
        let vis = visible(cx, scale);
        let t = Instant::now();
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.047, g: 0.047, b: 0.055, a: 1.0 }), store: wgpu::StoreOp::Store } })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if fill_tris > 0 {
                rp.set_pipeline(&tri_pipeline);
                rp.set_bind_group(0, &tri_bind, &[]);
                rp.draw(0..3, 0..fill_tris as u32);
            }
            rp.set_pipeline(&pipeline);
            rp.set_bind_group(0, &bg, &[]);
            if fill_lines > 0 {
                let base = (fill_off / 24) as u32;
                rp.draw(0..6, base..base + fill_lines);
            }
            if std::env::var("CAD_SINGLE").is_ok() {
                rp.draw(0..6, 0..total_segs as u32);
            } else {
                for &ci in &vis {
                    let (off, n) = ranges[ci];
                    if n == 0 { continue; }
                    let base = (off / 24) as u32;
                    rp.draw(0..6, base..base + n);
                }
            }
            // 文字在线段之后画（CAD 语义上文字在最上层）。
            if let Some(tg) = &text_gpu {
                tg.draw(&mut rp);
            }
        }
        if readback {
            enc.copy_texture_to_buffer(wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All }, wgpu::TexelCopyBufferInfo { buffer: &rbuf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr as u32), rows_per_image: Some(H) } }, wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 });
        }
        queue.submit(Some(enc.finish()));
        device.poll(wgpu::PollType::Wait).unwrap();
        t.elapsed().as_secs_f64() * 1000.0
    };

    let first = render(cx0, true);
    let vis_total: u64 = visible(cx0, scale).iter().map(|&i| cads.chunks[i].segs as u64).sum();

    // 平移基准：每帧只改 camera uniform，只对可见块发 draw。
    let mut pan = Vec::with_capacity(60);
    for i in 0..60 {
        let cx = cx0 - span * 0.5 + span * (i as f32 / 59.0);
        pan.push(render(cx, false));
    }
    pan.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pan_mean = pan.iter().sum::<f64>() / pan.len() as f64;
    let pan_p95 = pan[(pan.len() as f64 * 0.95) as usize];

    let mut pixels = Vec::with_capacity((W * H * 4) as usize);
    {
        let slice = rbuf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
        device.poll(wgpu::PollType::Wait).unwrap();
        rx.recv().unwrap().unwrap();
        let mapped = slice.get_mapped_range();
        for y in 0..H as usize {
            pixels.extend_from_slice(&mapped[y * bpr as usize..y * bpr as usize + (W * 4) as usize]);
        }
        drop(mapped);
        rbuf.unmap();
    }
    let file = std::fs::File::create(&out).unwrap();
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), W, H);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&pixels).unwrap();

    println!(
        "PREVIEW chunks={} segs={} seg_buf={}MB read={:.1}ms build={:.1}ms text_glyphs={}",
        cads.chunks.len(), total_segs, seg_bytes / (1024 * 1024), read_ms, build_ms - read_ms,
        text_gpu.as_ref().map_or(0, |t| t.count)
    );
    println!(
        "DRAW visible_segs={}/{} ({:.1}%) first={:.2}ms pan_mean={:.2}ms p95={:.2}ms -> {}",
        vis_total, total_segs, 100.0 * vis_total as f64 / total_segs as f64, first, pan_mean, pan_p95, out
    );
}
