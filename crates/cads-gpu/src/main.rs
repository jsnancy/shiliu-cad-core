// cads-gpu：wgpu headless 渲染（M0 线段 / M1 文字层 / M2 填充层）。
// 读 .cads，先画 fills（solid 三角化 + 图案斜线），再画线段，文字由 `text` 模块排版成图集四边形叠加。
use std::time::Instant;
use wgpu::util::DeviceExt;

mod fills;
mod text;

const W: u32 = 1440;
const H: u32 = 940;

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

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Seg {
    a: [f32; 2],
    b: [f32; 2],
    color: u32,
    width: f32,
}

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
    let n = vec2<f32>(-dir.y, dir.x) * (max(s.w, 0.75) * 0.5);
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

struct Args {
    path: String,
    out: String,
    center: Option<[f32; 2]>,
    scale: Option<f32>,
    zoom: Option<f32>,
    no_text: bool,
}

fn parse_args() -> Args {
    let mut path = None;
    let mut out = None;
    let mut center = None;
    let mut scale = None;
    let mut zoom = None;
    let mut no_text = false;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--center" => {
                let v = it.next().unwrap_or_default();
                let p: Vec<f32> = v.split(',').filter_map(|s| s.trim().parse().ok()).collect();
                if p.len() == 2 {
                    center = Some([p[0], p[1]]);
                } else {
                    eprintln!("cads-gpu: --center 需要 x,y（例如 --center -35500,228000）");
                }
            }
            "--scale" => match it.next().and_then(|v| v.parse::<f32>().ok()) {
                Some(v) if v.is_finite() && v > 0.0 => scale = Some(v),
                _ => eprintln!("cads-gpu: --scale 需要一个正数（像素/世界单位）"),
            },
            "--zoom" => match it.next().and_then(|v| v.parse::<f32>().ok()) {
                Some(v) if v.is_finite() && v > 0.0 => zoom = Some(v),
                _ => eprintln!("cads-gpu: --zoom 需要一个正数"),
            },
            "--no-text" => no_text = true,
            "-h" | "--help" => {
                println!(
                    "用法: cads-gpu <file.cads> [out.png] [--center x,y] [--scale px/world] \
                     [--zoom k] [--no-text]\n\
                     默认相机按 header 的 core bbox 适配整图；--zoom 在适配比例上放大，\
                     --scale 直接指定像素/世界单位。"
                );
                std::process::exit(0);
            }
            other => {
                if path.is_none() {
                    path = Some(other.to_string());
                } else if out.is_none() {
                    out = Some(other.to_string());
                } else {
                    eprintln!("cads-gpu: 忽略多余参数 {other}");
                }
            }
        }
    }
    Args {
        path: path.unwrap_or_else(|| "/tmp/owner.cads".into()),
        out: out.unwrap_or_else(|| "/tmp/gpu.png".into()),
        center,
        scale,
        zoom,
        no_text,
    }
}

fn main() {
    let args = parse_args();
    let path = args.path;
    let out = args.out;

    let t0 = Instant::now();
    let cads = cads::Cads::open(&path).expect("open cads");
    let hdr = cads.header;

    // 相机：默认适配 header 的 core bbox；--scale / --zoom / --center 可覆盖。
    let ww = hdr.core_max_x - hdr.core_min_x;
    let wh = hdr.core_max_y - hdr.core_min_y;
    let fit_scale = (W as f32 / ww).min(H as f32 / wh) * 0.92;
    let scale = args.scale.unwrap_or(fit_scale * args.zoom.unwrap_or(1.0));
    let cam = Cam {
        scale,
        w: W as f32,
        h: H as f32,
        _pad: 0.0,
        center: args
            .center
            .unwrap_or([(hdr.core_min_x + hdr.core_max_x) * 0.5, (hdr.core_min_y + hdr.core_max_y) * 0.5]),
        _pan: [0.0, 0.0],
    };
    if args.center.is_some() || args.scale.is_some() || args.zoom.is_some() {
        println!(
            "camera: center=({:.1},{:.1}) scale={:.6} ({:.1}px per 44.6 world text height)",
            cam.center[0], cam.center[1], cam.scale, cam.scale * 44.6
        );
    }

    let mut segs: Vec<Seg> = Vec::with_capacity(cads.total_segs() as usize);
    for i in 0..cads.chunks.len() {
        for c in cads.segs(i).chunks_exact(24) {
            segs.push(Seg {
                a: [
                    f32::from_le_bytes(c[0..4].try_into().unwrap()),
                    f32::from_le_bytes(c[4..8].try_into().unwrap()),
                ],
                b: [
                    f32::from_le_bytes(c[8..12].try_into().unwrap()),
                    f32::from_le_bytes(c[12..16].try_into().unwrap()),
                ],
                color: u32::from_le_bytes(c[16..20].try_into().unwrap()),
                width: f32::from_le_bytes(c[20..24].try_into().unwrap()),
            });
        }
    }
    let n_segs = segs.len();

    // 填充层：solid 三角化、图案斜线并入线段实例（先于线段绘制）。
    let fill_geom = fills::build(&cads, cam.scale, cam.center, W, H);
    println!("{}", fills::summary(&fill_geom));
    for l in &fill_geom.lines {
        segs.push(Seg { a: l.a, b: l.b, color: l.color, width: l.width });
    }
    let n = segs.len();
    let tri_count = fill_geom.tris.len();
    let load_ms = t0.elapsed().as_secs_f64() * 1e3;
    println!(
        "cads: chunks={} segs={} (+{} 填充斜线) load={:.1}ms",
        cads.chunks.len(),
        n_segs,
        n - n_segs,
        load_ms
    );

    // 文字层在 CPU 侧一次性构建：解析 text 记录 → 排版 → 字形图集 → 四边形实例。
    let scene = if args.no_text {
        None
    } else {
        let s = text::build(&cads, cam.scale, cam.center, W, H, 0.0);
        println!("{}", text::summary(&s));
        if s.instances.is_empty() {
            println!(
                "text: 当前相机下没有可绘制文字（最小字号 {:.1}px）。整图总览属正常；\
                 看表内文字请放大，例如 --center -35500,228000 --scale 0.36",
                text::MIN_EM_PX
            );
        }
        Some(s)
    };

    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL | wgpu::Backends::VULKAN,
        ..Default::default()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))
    .expect("adapter");
    let info = adapter.get_info();
    println!("adapter: {} ({:?})", info.name, info.backend);

    let t1 = Instant::now();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("cads"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        ..Default::default()
    }))
    .expect("device");
    let dev_ms = t1.elapsed().as_secs_f64() * 1e3;

    let seg_bytes: &[u8] = bytemuck::cast_slice(&segs);
    // 空场景（例如只有 SECTION/ENTITIES 的空 DXF）没有线段：wgpu 的 storage
    // binding 不接受零字节缓冲，这里补一个空实例占位，绘制数量仍为 0。
    let seg_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("segs"),
        size: seg_bytes.len().max(4) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    if !seg_bytes.is_empty() {
        queue.write_buffer(&seg_buf, 0, seg_bytes);
    }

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

    let cam_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("cam"),
        contents: bytemuck::bytes_of(&cam),
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    });

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("lines"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[&bgl],
        push_constant_ranges: &[],
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("lines"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    });
    let tri_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("fills"),
        source: wgpu::ShaderSource::Wgsl(TRI_SHADER.into()),
    });
    let tri_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("fills"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &tri_shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &tri_shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview: None,
        cache: None,
    });
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: seg_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: cam_buf.as_entire_binding() },
        ],
    });

    let tri_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("fill_tris"),
        layout: &bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: tri_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: cam_buf.as_entire_binding() },
        ],
    });

    let text_gpu = scene.as_ref().and_then(|s| {
        text::create_gpu(&device, &queue, &cam_buf, s, wgpu::TextureFormat::Rgba8Unorm)
    });

    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("frame"),
        size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let tex_view = tex.create_view(&Default::default());

    let bpr = ((W * 4 + 255) / 256) * 256;
    let read_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: (bpr * H) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let encode_frame = |readback: bool| -> f64 {
        let t = Instant::now();
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &tex_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 12.0 / 255.0, g: 12.0 / 255.0, b: 14.0 / 255.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if tri_count > 0 {
                pass.set_pipeline(&tri_pipeline);
                pass.set_bind_group(0, &tri_bind, &[]);
                pass.draw(0..3, 0..(tri_count as u32));
            }
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..6, 0..(n as u32));
            if let Some(tg) = &text_gpu {
                tg.draw(&mut pass);
            }
        }
        if readback {
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &read_buf,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(bpr),
                        rows_per_image: Some(H),
                    },
                },
                wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
            );
        }
        queue.submit(Some(enc.finish()));
        device.poll(wgpu::PollType::wait()).ok();
        t.elapsed().as_secs_f64() * 1e3
    };

    encode_frame(true);
    let slice = read_buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| { let _ = tx.send(r); });
    device.poll(wgpu::PollType::wait()).ok();
    rx.recv().unwrap().unwrap();
    let data = slice.get_mapped_range();
    let mut pixels = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H as usize {
        let row = &data[y * bpr as usize..y * bpr as usize + (W * 4) as usize];
        pixels.extend_from_slice(row);
    }
    drop(data);

    {
        let file = std::fs::File::create(&out).expect("png");
        let mut w = std::io::BufWriter::new(file);
        let mut enc = png::Encoder::new(&mut w, W, H);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(&pixels).unwrap();
    }

    // 帧时间：warmup 3 帧，再测 15 帧（不含 readback）。
    for _ in 0..3 {
        encode_frame(false);
    }
    let mut times = Vec::new();
    for _ in 0..15 {
        times.push(encode_frame(false));
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    println!(
        "frame: mean={:.2}ms min={:.2}ms max={:.2}ms (n={} instances)",
        mean, times[0], times[times.len() - 1], n
    );
    // 交互基准：连续平移 60 帧，只改 uniform，不动 buffer（视口剔除下一阶段）。
    let mut pan_times = Vec::new();
    for i in 0..60 {
        let mut c = cam;
        c._pan[0] = i as f32 * 4.0;
        queue.write_buffer(&cam_buf, 0, bytemuck::bytes_of(&c));
        pan_times.push(encode_frame(false));
    }
    pan_times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pmean = pan_times.iter().sum::<f64>() / pan_times.len() as f64;
    let p95 = pan_times[(pan_times.len() as f64 * 0.95) as usize];
    println!("pan: mean={:.2}ms p95={:.2}ms best={:.2}ms (60 frames)", pmean, p95, pan_times[0]);
    // GPU 完成时间：同样的平移 20 帧，但每帧提交后等 GPU 结束，口径对应 wasm 端 probe 回读；
    // 上面的 pan 只测 CPU 提交，两者不要混用。enc 是 CPU 编码+提交，wait 是提交后等 GPU。
    let (mut enc_sum, mut wait_sum) = (0.0f64, 0.0f64);
    let mut gpu_times = Vec::new();
    for i in 0..20 {
        let mut c = cam;
        c._pan[0] = i as f32 * 4.0;
        queue.write_buffer(&cam_buf, 0, bytemuck::bytes_of(&c));
        let t = Instant::now();
        encode_frame(false);
        let enc_ms = t.elapsed().as_secs_f64() * 1e3;
        let tw = Instant::now();
        device.poll(wgpu::PollType::wait()).ok();
        let wait_ms = tw.elapsed().as_secs_f64() * 1e3;
        enc_sum += enc_ms;
        wait_sum += wait_ms;
        gpu_times.push(enc_ms + wait_ms);
    }
    gpu_times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let gmean = gpu_times.iter().sum::<f64>() / gpu_times.len() as f64;
    let gp95 = gpu_times[(gpu_times.len() as f64 * 0.95) as usize];
    println!(
        "gpu: mean={:.2}ms p95={:.2}ms best={:.2}ms (20 frames, submit+wait; enc_avg={:.2}ms wait_avg={:.2}ms)",
        gmean,
        gp95,
        gpu_times[0],
        enc_sum / 20.0,
        wait_sum / 20.0
    );
    println!(
        "mem: segs={:.1}MB tris={:.1}MB glyphs={:.1}MB atlas={:.1}MB device_init={:.1}ms -> {}",
        seg_bytes.len() as f64 / 1e6,
        tri_bytes.len() as f64 / 1e6,
        text_gpu.as_ref().map_or(0.0, |t| t.count as f64 * 64.0) / 1e6,
        scene.as_ref().map_or(0.0, |s| s.atlas.len() as f64 / 1e6),
        dev_ms,
        out
    );
}
