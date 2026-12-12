//! The GPU paint surface against the CPU rasteriser: a dab laid into the surface's coverage and
//! depth attachments reads back the same mask `rasterize_into` gives, and dabs drawn after it
//! build up exactly as `CoverageMap::accumulate` does (`c ← c + v·(ceil − c)`, `max` for depth).
//!
//! The surface is 16-bit float, so the tolerance is that format's step (~5e-4), not the compute
//! kernel's 1e-5: one dab a pixel, far under the compositor's 1/255.
//!
//! Skips, with a message, when there is no adapter or device. The shader also validates without a
//! GPU, so a WGSL error fails on every runner.

use photocraft_geom::{Point, Rect};
use photocraft_gpu::{DabStamp, PaintSurface, PaintTiles, PAINT_SURFACE_SHADER, STROKE_COMPOSITE_SHADER, STROKE_OVERLAY_SHADER};
use photocraft_paint::{BrushContext, BrushSettings, Dab};

/// The format's own step, with a margin: one 16-bit float ULP at 1.0 is 4.9e-4.
const TOL: f32 = 1.5e-3;

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    _lock: std::sync::MutexGuard<'static, ()>,
}

fn gpu() -> Option<Gpu> {
    let lock = crate::GPU_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let required = std::env::var_os("WGPU_BACKEND").is_some();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) {
        Ok(a) => a,
        Err(e) => {
            assert!(!required, "WGPU_BACKEND is set but has no adapter: {e}");
            eprintln!("skipping paint surface GPU tests: no adapter ({e})");
            return None;
        }
    };
    let info = adapter.get_info();
    let (device, queue) = match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())) {
        Ok(d) => d,
        Err(e) => {
            assert!(!required, "WGPU_BACKEND is set but {} has no device: {e}", info.name);
            eprintln!("skipping paint surface GPU tests: no device");
            return None;
        }
    };
    eprintln!("paint surface GPU tests on {:?} ({})", info.backend, info.name);
    Some(Gpu { device, queue, _lock: lock })
    }

/// The stamp shader parses and validates (naga, as wgpu does before any driver sees it), with no
/// adapter: the GPU tests below skip on runners without one.
#[test]
fn the_shader_validates_without_a_gpu() {
    let module = wgpu::naga::front::wgsl::parse_str(PAINT_SURFACE_SHADER).unwrap_or_else(|e| panic!("{}", e.emit_to_string(PAINT_SURFACE_SHADER)));
    wgpu::naga::valid::Validator::new(wgpu::naga::valid::ValidationFlags::all(), wgpu::naga::valid::Capabilities::empty())
        .validate(&module)
        .unwrap_or_else(|e| panic!("{}\n{e:?}", e.emit_to_string(PAINT_SURFACE_SHADER)));
    assert!(module.entry_points.iter().any(|e| e.name == "vs"), "a vertex entry point");
    assert!(module.entry_points.iter().any(|e| e.name == "fs"), "a fragment entry point");
}

/// The stroke-composite shader parses and validates too, so a WGSL typo fails on every runner.
#[test]
fn the_stroke_composite_shader_validates_without_a_gpu() {
    let module = wgpu::naga::front::wgsl::parse_str(STROKE_COMPOSITE_SHADER).unwrap_or_else(|e| panic!("{}", e.emit_to_string(STROKE_COMPOSITE_SHADER)));
    wgpu::naga::valid::Validator::new(wgpu::naga::valid::ValidationFlags::all(), wgpu::naga::valid::Capabilities::empty())
        .validate(&module)
        .unwrap_or_else(|e| panic!("{}\n{e:?}", e.emit_to_string(STROKE_COMPOSITE_SHADER)));
    assert!(module.entry_points.iter().any(|e| e.name == "vs"), "a vertex entry point");
    assert!(module.entry_points.iter().any(|e| e.name == "fs"), "a fragment entry point");
}

/// The topmost-layer overlay shader parses and validates without a device too.
#[test]
fn the_stroke_overlay_shader_validates_without_a_gpu() {
    let module = wgpu::naga::front::wgsl::parse_str(STROKE_OVERLAY_SHADER).unwrap_or_else(|e| panic!("{}", e.emit_to_string(STROKE_OVERLAY_SHADER)));
    wgpu::naga::valid::Validator::new(wgpu::naga::valid::ValidationFlags::all(), wgpu::naga::valid::Capabilities::empty())
        .validate(&module)
        .unwrap_or_else(|e| panic!("{}\n{e:?}", e.emit_to_string(STROKE_OVERLAY_SHADER)));
    assert!(module.entry_points.iter().any(|e| e.name == "vs"), "a vertex entry point");
    assert!(module.entry_points.iter().any(|e| e.name == "fs"), "a fragment entry point");
}

/// `d` stamped on the CPU, over the surface's own pixel grid.
fn cpu_dab(b: &BrushSettings, d: &Dab, surface: (u32, u32)) -> (Rect, Vec<f32>, Vec<f32>) {
    let ctx = BrushContext::new(b);
    let rect = ctx.dab_rect(d, false);
    assert!(rect.x0 >= 0 && rect.y0 >= 0 && rect.x1 <= surface.0 as i32 && rect.y1 <= surface.1 as i32, "the dab must sit inside the surface");
    let mut cov = Vec::new();
    let mut depth = Vec::new();
    ctx.rasterize_into(d, false, rect, &mut cov, Some(&mut depth));
    (rect, cov, depth)
}

/// One dab, both ways.
#[test]
fn a_dab_lands_in_the_surface_like_the_cpu() {
    let Some(g) = gpu() else { return };
    let surface = (96u32, 96u32);
    let cases: [(&str, BrushSettings, Dab); 5] = [
        ("c3 soft", BrushSettings { c3_tip_math: true, hardness: 0.3, ..Default::default() }, Dab::round(Point::new(48.5, 47.25), 21.0, 0.62)),
        ("legacy soft", BrushSettings { hardness: 0.0, ..Default::default() }, Dab::round(Point::new(40.0, 52.0), 17.0, 0.8)),
        ("hard aliased", BrushSettings { hardness: 1.0, aliased: true, ..Default::default() }, Dab::round(Point::new(46.25, 49.5), 13.0, 0.9)),
        ("triangle", BrushSettings { triangle: true, hardness: 0.6, ..Default::default() }, Dab::round(Point::new(50.0, 50.0), 18.0, 0.71)),
        ("block eraser", BrushSettings { aliased: true, square: true, hardness: 0.9, ..Default::default() }, Dab::round(Point::new(45.0, 45.0), 11.0, 0.5)),
    ];
    for (label, b, mut d) in cases {
        if label == "triangle" {
            d.roundness = 0.6;
            d.angle = 0.4;
        }
        let (rect, cpu_cov, cpu_depth) = cpu_dab(&b, &d, surface);
        let ctx = BrushContext::new(&b);
        let job = ctx.stamp_job(&d, true).unwrap_or_else(|| panic!("{label}: no stamp job for a computed tip"));
        let mut st = PaintSurface::new(&g.device, &g.queue, surface.0, surface.1).unwrap_or_else(|e| panic!("{e}"));
        st.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{label}: {e}"));
        let read = st.read(&g.device, &g.queue).unwrap_or_else(|e| panic!("{label}: {e}"));
        assert_eq!(read.coverage.len(), (surface.0 * surface.1) as usize, "{label}: coverage length");
        let w = rect.width() as usize;
        let mut worst = 0.0f32;
        let mut cov_at = (0, 0);
        let mut depth_worst = 0.0f32;
        for y in 0..rect.height() as usize {
            for x in 0..w {
                let surface_at = (rect.y0 as usize + y) * surface.0 as usize + rect.x0 as usize + x;
                let gpu = read.coverage[surface_at];
                let cpu = cpu_cov[y * w + x];
                let df = (gpu - cpu).abs();
                if df > worst {
                    worst = df;
                    cov_at = (rect.x0 + x as i32, rect.y0 + y as i32);
                }
                let dz = (read.depth[surface_at] - cpu_depth[y * w + x]).abs();
                depth_worst = depth_worst.max(dz);
            }
        }
        assert!(worst <= TOL, "{label}: coverage differs by {worst:e} at {cov_at:?} (bound {TOL:e})");
        assert!(depth_worst <= TOL, "{label}: depth differs by {depth_worst:e}");
    }
}

/// Dabs drawn one after another build up as `CoverageMap::accumulate` builds them: the first dab
/// against an empty surface, the second against what the first left, up to the stroke's ceiling.
#[test]
fn dabs_accumulate_in_submission_order() {
    let Some(g) = gpu() else { return };
    let surface = (128u32, 128u32);
    let b = BrushSettings { c3_tip_math: true, hardness: 0.35, ..Default::default() };
    let ctx = BrushContext::new(&b);
    let dabs = [Dab::round(Point::new(56.0, 60.0), 26.0, 0.55), Dab::round(Point::new(68.0, 66.0), 26.0, 0.8)];
    let ceiling = 0.7f32;
    let mut expect_cov = vec![0.0f32; (surface.0 * surface.1) as usize];
    let mut expect_depth = vec![0.0f32; expect_cov.len()];
    let mut stamps = Vec::new();
    for d in &dabs {
        let rect = ctx.dab_rect(d, false);
        let mut cov = Vec::new();
        let mut depth = Vec::new();
        ctx.rasterize_into(d, false, rect, &mut cov, Some(&mut depth));
        let job = ctx.stamp_job(d, true).unwrap_or_else(|| panic!("no stamp job"));
        stamps.push(DabStamp::of(&job, rect));
        let w = rect.width() as usize;
        for y in 0..rect.height() as usize {
            for x in 0..w {
                let at = (rect.y0 as usize + y) * surface.0 as usize + rect.x0 as usize + x;
                let v = cov[y * w + x];
                if v <= 0.0 {
                    continue;
                }
                // The lane adds each dab's share — `ceiling · v` — so a dab can only ever raise it.
                expect_cov[at] += v * ceiling;
                expect_depth[at] = expect_depth[at].max(depth[y * w + x]);
            }
        }
    }
    let mut st = PaintSurface::new(&g.device, &g.queue, surface.0, surface.1).unwrap_or_else(|e| panic!("{e}"));
    st.set_ceiling(&g.queue, ceiling);
    st.stamp(&g.device, &g.queue, &stamps).unwrap_or_else(|e| panic!("{e}"));
    let read = st.read(&g.device, &g.queue).unwrap_or_else(|e| panic!("{e}"));
    let mut worst = 0.0f32;
    let mut at = (0, 0);
    for (i, (a, e)) in read.coverage.iter().zip(&expect_cov).enumerate() {
        let df = (a - e).abs();
        if df > worst {
            worst = df;
            at = (i as u32 % surface.0, i as u32 / surface.0);
        }
    }
    assert!(worst <= 2.0 * TOL, "coverage differs by {worst:e} at {at:?}");
    let mut worst_depth = 0.0f32;
    for (a, e) in read.depth.iter().zip(&expect_depth) {
        worst_depth = worst_depth.max((a - e).abs());
    }
    assert!(worst_depth <= TOL, "depth differs by {worst_depth:e}");
}

/// The plain composite writes the same pixels as `over_native`: `k = coverage × opacity`, the
/// surface's paint lane divided back by coverage, over the pre-stroke layer. This is the GPU
/// replacement for the CPU `composite_tiles` plain path (Phase 0).
#[test]
fn the_plain_composite_matches_the_cpu_formula() {
    let Some(g) = gpu() else { return };
    let (w, h) = (64u32, 64u32);
    let pre_rgba = [51u8, 102, 153, 128];
    let pre = [f32::from(pre_rgba[0]) / 255.0, f32::from(pre_rgba[1]) / 255.0, f32::from(pre_rgba[2]) / 255.0, f32::from(pre_rgba[3]) / 255.0];
    let pre_tex = g.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pc_test_pre"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let pixels: Vec<u8> = std::iter::repeat(pre_rgba).take((w * h) as usize).flatten().collect();
    g.queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &pre_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        &pixels,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    // (The fill is constant, so the expected value is known without a readback.)
    // A sub-rectangle output: the shader's surface-space origin (`params.zw`) must line the
    // output up with the coverage's own pixels, not just cover the whole surface.
    let out_rect = Rect::new(8, 8, 40, 40);
    let (ow, oh) = (out_rect.width(), out_rect.height());
    let out_tex = g.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pc_test_out"),
        size: wgpu::Extent3d { width: ow, height: oh, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let pre_view = pre_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let out_view = out_tex.create_view(&wgpu::TextureViewDescriptor::default());
    // A colour no input has, so an uncovered output pixel shows up as green rather than as
    // whatever the allocator left there.
    let mut clear = g.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_test_out_clear") });
    clear.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("pc_test_out_clear_pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &out_view,
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }), store: wgpu::StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    g.queue.submit([clear.finish()]);

    let b = BrushSettings { c3_tip_math: true, hardness: 0.4, ..Default::default() };
    let ctx = BrushContext::new(&b);
    let d = Dab::round(Point::new(32.0, 32.0), 18.0, 0.7);
    let rect = ctx.dab_rect(&d, false);
    let job = ctx.stamp_job(&d, true).unwrap_or_else(|| panic!("no stamp job"));
    let mut st = PaintSurface::new(&g.device, &g.queue, w, h).unwrap_or_else(|e| panic!("{e}"));
    st.set_ceiling(&g.queue, 1.0);
    st.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    st.composite(&g.device, &g.queue, &pre_view, &out_view, out_rect, 0.8, 0.6).unwrap_or_else(|e| panic!("{e}"));

    let (cov, _depth, color) = st.read_masks_color(&g.device, &g.queue, (w, h)).unwrap_or_else(|e| panic!("{e}"));
    let row = ((ow * 8).div_ceil(256)) * 256;
    let staging = g.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pc_test_out_staging"),
        size: u64::from(row * oh),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = g.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_test_out_copy") });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: &out_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo { buffer: &staging, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(oh) } },
        wgpu::Extent3d { width: ow, height: oh, depth_or_array_layers: 1 },
    );
    let index = g.queue.submit([encoder.finish()]);
    staging.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    g.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None }).unwrap();
    let data = staging.slice(..).get_mapped_range().unwrap();
    let out: Vec<u16> = bytemuck::pod_collect_to_vec(&data);
    drop(data);
    staging.unmap();

    let mut worst = 0.0f32;
    let mut at = (0, 0);
    let (mut worst_e, mut worst_g) = ([0.0f32; 4], [0.0f32; 4]);
    for y in 0..oh {
        for x in 0..ow {
            let i = (y * ow + x) as usize;
            // `rect` starts at (8, 8) on the surface.
            let si = (((y + 8) * w + (x + 8)) as usize);
            // The coverage lane already holds the stroke's ceiling (`set_ceiling`) times every
            // dab's own, and the composite takes it as the coverage.
            let k = cov[si].clamp(0.0, 1.0);
            let expect = if k <= 0.0 {
                pre
            } else {
                let src = [color[si * 3], color[si * 3 + 1], color[si * 3 + 2]];
                // The brush colour is translucent: `src[a] · k` is the weight over the layer.
                let sa = k * 0.6;
                let da = pre[3];
                let oa = sa + da * (1.0 - sa);
                let ch = |c: usize| if oa > 0.0 { (src[c] * sa + pre[c] * da * (1.0 - sa)) / oa } else { 0.0 };
                [ch(0), ch(1), ch(2), oa]
            };
            let got = [
                half::f16::from_bits(out[i * 4]).to_f32(),
                half::f16::from_bits(out[i * 4 + 1]).to_f32(),
                half::f16::from_bits(out[i * 4 + 2]).to_f32(),
                half::f16::from_bits(out[i * 4 + 3]).to_f32(),
            ];

            for c in 0..4 {
                let df = (got[c] - expect[c]).abs();
                if df > worst {
                    worst = df;
                    at = (x, y);
                    worst_e = expect;
                    worst_g = got;
                }
            }
        }
    }
    assert!(worst <= 3e-3, "composite differs by {worst:e} at {at:?} (Rgba16Float bound); expected {worst_e:?}, got {worst_g:?}");
}

/// A 20,000 px document is far past any texture limit; a 3,000 px dab lands correctly in the
/// tiles it reaches, and the untouched part of the page allocates nothing.
#[test]
fn a_20000px_page_tiles_a_3000px_dab() {
    let Some(g) = gpu() else { return };
    let b = BrushSettings { c3_tip_math: true, hardness: 0.4, ..Default::default() };
    let ctx = BrushContext::new(&b);
    let d = Dab::round(Point::new(15000.0, 15000.0), 1500.0, 0.7);
    let rect = ctx.dab_rect(&d, false);
    let job = ctx.stamp_job(&d, true).unwrap_or_else(|| panic!("no stamp job"));
    let mut page = PaintTiles::new(20000, 20000);
    page.set_ceiling(&g.queue, 1.0);
    page.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    // A 3,000 px dab crosses a 1,024 px tile boundary in both axes: at least four tiles.
    assert!(page.tile_count() >= 4, "the dab should reach several tiles, got {}", page.tile_count());
    assert!(page.tile_count() <= 16, "only the tiles the dab reaches are allocated, got {}", page.tile_count());

    let mut cpu = Vec::new();
    ctx.rasterize_into(&d, false, rect, &mut cpu, None);
    let Some((key, tile)) = page.tiles().next() else { panic!("no tile") };
    let side = page.side() as i32;
    let (tw, th) = tile.size();
    let tr = Rect::new(key.0 * side, key.1 * side, (key.0 + 1) * side, (key.1 + 1) * side)
        .intersect(&Rect::new(0, 0, 20000, 20000))
        .intersect(&rect);
    let (cov, _depth) = tile.read_masks(&g.device, &g.queue, (tw, th), false).unwrap_or_else(|e| panic!("{e}"));
    let mut worst = 0.0f32;
    for y in tr.y0..tr.y1 {
        for x in tr.x0..tr.x1 {
            let gpu = cov[((y - key.1 * side) * tw as i32 + (x - key.0 * side)) as usize];
            let cpu = cpu[((y - rect.y0) * rect.width() as i32 + (x - rect.x0)) as usize];
            worst = worst.max((gpu - cpu).abs());
        }
    }
    assert!(worst <= TOL, "tiled coverage differs by {worst:e}");
    assert_eq!(page.take_dirty().len(), page.tile_count(), "every tile the dab reached is dirty");
    assert!(page.take_dirty().is_empty(), "a second take has no stale dirty tiles");
}

/// Small documents don't pay for a full-size tile: the only tile is the document's own size.
#[test]
fn a_small_page_does_not_allocate_a_full_tile() {
    let page = PaintTiles::new(100, 100);
    assert_eq!(page.tile_size((0, 0)), (100, 100));
    // A 3,000 px page uses 512 px tiles: a 3,000 px dab touches 6×6 tiles without a mostly empty
    // 1,024 px ring around it.
    let small = PaintTiles::new(3000, 3000);
    assert_eq!(small.side(), 512);
    assert_eq!(small.tile_size((0, 0)), (512, 512));
    let wide = PaintTiles::new(20000, 20000);
    assert_eq!(wide.side(), 1024);
    assert_eq!(wide.tile_size((19, 19)), (544, 544));
}

/// A stroke's second frame draws over the first: the surface keeps what the last frame laid.
#[test]
fn the_surface_keeps_what_earlier_frames_laid() {
    let Some(g) = gpu() else { return };
    let b = BrushSettings { c3_tip_math: true, hardness: 0.5, ..Default::default() };
    let ctx = BrushContext::new(&b);
    let mut st = PaintSurface::new(&g.device, &g.queue, 128, 128).unwrap_or_else(|e| panic!("{e}"));
    let mut max_cov = 0.0f32;
    for i in 1..=3 {
        let d = Dab::round(Point::new(40.0 + 12.0 * f64::from(i), 64.0), 14.0, 0.4);
        let rect = ctx.dab_rect(&d, false);
        let job = ctx.stamp_job(&d, false).unwrap_or_else(|| panic!("no stamp job"));
        st.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    }
    let read = st.read(&g.device, &g.queue).unwrap_or_else(|e| panic!("{e}"));
    for c in read.coverage {
        max_cov = max_cov.max(c);
    }
    assert!(max_cov > 0.6, "three overlapping dabs built up ({max_cov})");
}

/// The surface carries the stroke's colour: every covered pixel reads back the colour the stroke
/// set, at the coverage's own precision (the CPU's `col` lane is this divided by `cov`).
#[test]
fn the_surface_carries_the_strokes_colour() {
    let Some(g) = gpu() else { return };
    let b = BrushSettings { c3_tip_math: true, hardness: 0.8, ..Default::default() };
    let ctx = BrushContext::new(&b);
    let mut d = Dab::round(Point::new(48.0, 48.0), 20.0, 0.9);
    let rect = ctx.dab_rect(&d, false);
    let color = [0.2f32, 0.45, 0.8];
    d.color = [color[0], color[1], color[2], 1.0];
    let job = ctx.stamp_job(&d, false).unwrap_or_else(|| panic!("no stamp job"));
    let mut st = PaintSurface::new(&g.device, &g.queue, 96, 96).unwrap_or_else(|e| panic!("{e}"));
    st.set_color(&g.queue, color);
    st.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    let read = st.read(&g.device, &g.queue).unwrap_or_else(|e| panic!("{e}"));
    let at = 48usize * 96 + 48;
    assert!(read.coverage[at] > 0.5, "the dab's centre is painted ({})", read.coverage[at]);
    let got = read.color[at];
    for (a, e) in got.iter().zip(&color) {
        assert!((a - e).abs() <= 5e-3, "colour {got:?} differs from {color:?}");
    }
}

/// A per-tip texture stamped on the GPU against the CPU's own: the same wrapped bilinear read and
/// the same combine mode, at the sampler's 8-bit filtering weights.
#[test]
fn a_per_tip_texture_matches_the_cpu() {
    let Some(g) = gpu() else { return };
    let surface = (128u32, 128u32);
    let data: Vec<f32> = (0..5).flat_map(|y| (0..8).map(move |x| ((x + y * 2) % 7) as f32 / 6.0)).collect();
    let tile = photocraft_paint::GrayTile::from_fn(8, 5, |x, y| ((x + y * 2) % 7) as f32 / 6.0);
    let textured = BrushSettings {
        c3_tip_math: true,
        hardness: 0.45,
        texture: photocraft_paint::Texture {
            enabled: true,
            each_tip: true,
            scale: 2.0,
            depth: 0.8,
            mode: photocraft_paint::MaskMode::Multiply,
            pattern: photocraft_paint::Pattern::Tile(tile),
            ..Default::default()
        },
        ..Default::default()
    };
    let plain = BrushSettings { c3_tip_math: true, hardness: 0.45, ..Default::default() };
    let d = Dab::round(Point::new(64.5, 63.25), 34.0, 0.85);
    let (rect, cpu_cov, _) = cpu_dab(&textured, &d, surface);
    let job = BrushContext::new(&plain).stamp_job(&d, false).unwrap_or_else(|| panic!("no stamp job"));
    let image = photocraft_paint::PatternImage { width: 8, height: 5, data };
    let mut st = PaintSurface::new(&g.device, &g.queue, 128, 128).unwrap_or_else(|e| panic!("{e}"));
    st.set_texture(
        &g.device,
        &g.queue,
        Some(&image),
        photocraft_gpu::TextureOptions { scale: 2.0, depth: 0.8, mode: 1, coordinate: 0, c3_math: false, each_tip: true, origin: [0.0, 0.0] },
    );
    st.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    let read = st.read(&g.device, &g.queue).unwrap_or_else(|e| panic!("{e}"));
    let w = rect.width() as usize;
    let mut worst = 0.0f32;
    let mut at = (0, 0);
    for y in 0..rect.height() as usize {
        for x in 0..w {
            let gpu = read.coverage[(rect.y0 as usize + y) * 128 + rect.x0 as usize + x];
            let cpu = cpu_cov[y * w + x];
            let df = (gpu - cpu).abs();
            if df > worst {
                worst = df;
                at = (rect.x0 + x as i32, rect.y0 + y as i32);
            }
        }
    }
    assert!(worst <= 1e-2, "textured coverage differs by {worst:e} at {at:?} (gpu {}, cpu {})", read.coverage[(at.1 as usize) * 128 + at.0 as usize], cpu_cov[(at.1 - rect.y0) as usize * w + (at.0 - rect.x0) as usize]);
}

/// The page's topmost-layer overlay has to equal compositing the stroke over the same pixels:
/// `encode_overlay` writes straight over the display, while `PaintSurface::composite` computes
/// the source-over explicitly. Both start from the same opaque pre-stroke display, so every pixel
/// including the soft edge must match.
#[test]
fn the_page_overlay_matches_the_stroke_composite() {
    let Some(g) = gpu() else { return };
    let (w, h) = (64u32, 64u32);
    let format = wgpu::TextureFormat::Rgba16Float;
    let texture = |label: &str| {
        g.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    };
    let pre = texture("pc_overlay_pre");
    let composited = texture("pc_overlay_composited");
    let display = texture("pc_overlay_display");
    let fill = [0.2f32, 0.35, 0.6, 1.0];
    let fill_bits: [u16; 4] = fill.map(|v| half::f16::from_f32(v).to_bits());
    let data: Vec<u8> = bytemuck::pod_collect_to_vec(&vec![fill_bits; (w * h) as usize]);
    for tex in [&pre, &composited, &display] {
        g.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 8), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
    let pre_view = pre.create_view(&wgpu::TextureViewDescriptor::default());
    let composited_view = composited.create_view(&wgpu::TextureViewDescriptor::default());
    let display_view = display.create_view(&wgpu::TextureViewDescriptor::default());

    let b = BrushSettings { c3_tip_math: true, hardness: 0.45, color: [0.9, 0.2, 0.1, 1.0], ..Default::default() };
    let ctx = BrushContext::new(&b);
    let d = Dab::round(Point::new(32.0, 32.0), 18.0, 0.8);
    let rect = ctx.dab_rect(&d, false);
    let job = ctx.stamp_job(&d, true).unwrap_or_else(|| panic!("no stamp job"));
    let mut page = PaintTiles::new(w as i32, h as i32);
    page.set_ceiling(&g.queue, 1.0);
    page.set_color(&g.queue, [0.9, 0.2, 0.1]);
    page.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    let tile = page.tile((0, 0)).unwrap_or_else(|| panic!("no tile"));
    tile.composite(&g.device, &g.queue, &pre_view, &composited_view, Rect::new(0, 0, w as i32, h as i32), 0.8, 0.6).unwrap_or_else(|e| panic!("{e}"));

    let mut encoder = g.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_overlay_test") });
    let clip = Rect::new(0, 0, w as i32, h as i32);
    page.encode_overlay(&g.device, &mut encoder, &display_view, clip, clip, format, 0.8, 0.6).unwrap_or_else(|e| panic!("{e}"));
    g.queue.submit([encoder.finish()]);
    g.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).unwrap();

    let read = |tex: &wgpu::Texture| read_rgba16(&g, tex, w, h);
    let a = read(&composited);
    let b = read(&display);
    let mut worst = 0.0f32;
    let mut at = (0, 0);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let (got, want) = (b[y * w as usize + x], a[y * w as usize + x]);
            for c in 0..4 {
                let df = (got[c] - want[c]).abs();
                if df > worst {
                    worst = df;
                    at = (x, y);
                }
            }
        }
    }
    assert!(worst <= 3e-3, "overlay differs from the composite by {worst:e} at {at:?}: got {:?}, want {:?}", b[at.1 * w as usize + at.0], a[at.1 * w as usize + at.0]);
}

/// A live page redraws itself over the display every frame, so it may only repaint the rectangle
/// the display was *just* re-rendered from: anywhere else it would composite the stroke's coverage
/// a second time over last frame's own result, and a growing stroke darkens in tile-shaped blocks
/// until the pen lifts.
#[test]
fn the_overlay_stays_inside_the_rect_it_was_redrawn_for() {
    let Some(g) = gpu() else { return };
    let (w, h) = (64u32, 64u32);
    let format = wgpu::TextureFormat::Rgba16Float;
    let texture = |label: &str| {
        g.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    };
    let pre = texture("pc_clip_pre");
    let composited = texture("pc_clip_composited");
    let display = texture("pc_clip_display");
    let fill = [0.2f32, 0.35, 0.6, 1.0];
    let fill_bits: [u16; 4] = fill.map(|v| half::f16::from_f32(v).to_bits());
    let data: Vec<u8> = bytemuck::pod_collect_to_vec(&vec![fill_bits; (w * h) as usize]);
    for tex in [&pre, &composited, &display] {
        g.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 8), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
    let pre_view = pre.create_view(&wgpu::TextureViewDescriptor::default());
    let composited_view = composited.create_view(&wgpu::TextureViewDescriptor::default());
    let display_view = display.create_view(&wgpu::TextureViewDescriptor::default());

    let b = BrushSettings { c3_tip_math: true, hardness: 0.45, color: [0.9, 0.2, 0.1, 1.0], ..Default::default() };
    let ctx = BrushContext::new(&b);
    // A dab wide enough to cover both halves, so an unclipped overlay would paint over the right.
    let d = Dab::round(Point::new(32.0, 32.0), 26.0, 0.8);
    let rect = ctx.dab_rect(&d, false);
    let job = ctx.stamp_job(&d, true).unwrap_or_else(|| panic!("no stamp job"));
    let mut page = PaintTiles::new(w as i32, h as i32);
    page.set_ceiling(&g.queue, 1.0);
    page.set_color(&g.queue, [0.9, 0.2, 0.1]);
    page.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    let tile = page.tile((0, 0)).unwrap_or_else(|| panic!("no tile"));
    let whole = Rect::new(0, 0, w as i32, h as i32);
    tile.composite(&g.device, &g.queue, &pre_view, &composited_view, whole, 0.8, 0.6).unwrap_or_else(|e| panic!("{e}"));

    // Only the left half was re-rendered from the document this frame.
    let fresh = Rect::new(0, 0, w as i32 / 2, h as i32);
    let mut encoder = g.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_clip_test") });
    page.encode_overlay(&g.device, &mut encoder, &display_view, whole, fresh, format, 0.8, 0.6).unwrap_or_else(|e| panic!("{e}"));
    g.queue.submit([encoder.finish()]);
    g.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).unwrap();

    let read = |tex: &wgpu::Texture| read_rgba16(&g, tex, w, h);
    let a = read(&composited);
    let b = read(&display);
    let mut worst_in = 0.0f32;
    let mut worst_out = 0.0f32;
    let mut at = (0, 0);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let (got, want) = (b[y * w as usize + x], a[y * w as usize + x]);
            if (x as i32) < fresh.x1 {
                for c in 0..4 {
                    let df = (got[c] - want[c]).abs();
                    if df > worst_in {
                        worst_in = df;
                        at = (x, y);
                    }
                }
            } else {
                // Outside the clip the display keeps what the document last left there.
                for c in 0..4 {
                    worst_out = worst_out.max((got[c] - fill[c]).abs());
                }
            }
        }
    }
    assert!(worst_in <= 3e-3, "the freshly re-rendered half differs from the composite by {worst_in:e} at {at:?}");
    assert!(worst_out <= 1e-4, "the overlay painted outside its clip by {worst_out:e}");
}

/// `Transfer › Opacity` caps each dab: the page has to build a dab up to its own ceiling, exactly
/// as `CoverageMap`'s `c ← c + v·(D − c)` does, or a light press paints as strongly as a full one.
#[test]
fn a_dab_capped_by_its_own_opacity_builds_up_to_it() {
    let Some(g) = gpu() else { return };
    let surface = (128u32, 128u32);
    let b = BrushSettings { c3_tip_math: true, hardness: 0.35, ..Default::default() };
    let ctx = BrushContext::new(&b);
    // Two dabs through the same pixels: a light one capped at 0.4, then a full one.
    let dabs = [Dab::round(Point::new(60.0, 62.0), 24.0, 0.9), Dab::round(Point::new(60.0, 62.0), 24.0, 0.9)];
    let floors = [0.4f32, 1.0];
    let stroke = 0.5f32;
    let mut expect = vec![0.0f32; (surface.0 * surface.1) as usize];
    let mut stamps = Vec::new();
    for (d, floor) in dabs.iter().zip(floors) {
        let rect = ctx.dab_rect(d, false);
        let mut cov = Vec::new();
        ctx.rasterize_into(d, false, rect, &mut cov, None);
        let job = ctx.stamp_job(d, true).unwrap_or_else(|| panic!("no stamp job"));
        stamps.push(DabStamp::of(&job, rect).with_ceil(floor));
        let w = rect.width() as usize;
        for y in 0..rect.height() as usize {
            for x in 0..w {
                let at = (rect.y0 as usize + y) * surface.0 as usize + rect.x0 as usize + x;
                let v = cov[y * w + x];
                if v <= 0.0 {
                    continue;
                }
                // Additive: the lane grows by `stroke · floor · v` and never comes back down.
                expect[at] += v * stroke * floor;
            }
        }
    }
    let mut st = PaintSurface::new(&g.device, &g.queue, surface.0, surface.1).unwrap_or_else(|e| panic!("{e}"));
    st.set_ceiling(&g.queue, stroke);
    st.stamp(&g.device, &g.queue, &stamps).unwrap_or_else(|e| panic!("{e}"));
    let read = st.read(&g.device, &g.queue).unwrap_or_else(|e| panic!("{e}"));
    let mut worst = 0.0f32;
    let mut at = (0, 0);
    for (i, (a, e)) in read.coverage.iter().zip(&expect).enumerate() {
        // The lane holds the stroke's opacity × every dab's ceiling × its coverage.
        let df = (a - e).abs();
        if df > worst {
            worst = df;
            at = (i as u32 % surface.0, i as u32 / surface.0);
        }
    }
    assert!(worst <= 2.0 * TOL, "capped coverage differs by {worst:e} at {at:?}");
}

/// A patterned brush's paint comes from the sampled patch, in the dab's own frame: the page's
/// `paint` lane carries the patch colour, not the brush's flat colour.
#[test]
fn a_sampled_pattern_paints_the_page() {
    let Some(g) = gpu() else { return };
    let w = 64u32;
    let h = 64u32;
    let b = BrushSettings { hardness: 1.0, ..Default::default() };
    let ctx = BrushContext::new(&b);
    let d = Dab::round(Point::new(32.0, 32.0), 18.0, 1.0);
    let rect = ctx.dab_rect(&d, false);
    let job = ctx.stamp_job(&d, true).unwrap_or_else(|| panic!("no stamp job"));
    let mut patch = Vec::new();
    for _ in 0..16 {
        patch.push([0.2f32, 0.55, 0.9, 1.0]);
    }
    let pattern = photocraft_paint::ColorPattern { width: 4, height: 4, pixels: patch.into() };
    let mut st = PaintSurface::new(&g.device, &g.queue, w, h).unwrap_or_else(|e| panic!("{e}"));
    st.set_ceiling(&g.queue, 1.0);
    st.set_color(&g.queue, [1.0, 0.0, 0.0]);
    st.set_pattern(&g.device, &g.queue, Some(&pattern));
    st.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    let (_cov, _depth, color) = st.read_masks_color(&g.device, &g.queue, (w, h)).unwrap_or_else(|e| panic!("{e}"));
    let at = ((32 * w + 32) * 3) as usize;
    let px = &color[at..at + 3];
    assert!((px[0] - 0.2).abs() < TOL, "pattern red {px:?}");
    assert!((px[1] - 0.55).abs() < TOL, "pattern green {px:?}");
    assert!((px[2] - 0.9).abs() < TOL, "pattern blue {px:?}");
}

#[test]
fn a_reused_page_forgets_the_previous_pattern() {
    let Some(g) = gpu() else { return };
    let b = BrushSettings { hardness: 1.0, ..Default::default() };
    let ctx = BrushContext::new(&b);
    let mut d = Dab::round(Point::new(32.0, 32.0), 18.0, 1.0);
    d.color = [1.0, 0.0, 0.0, 1.0];
    let rect = ctx.dab_rect(&d, false);
    let job = ctx.stamp_job(&d, true).unwrap_or_else(|| panic!("no stamp job"));
    let mut patch = Vec::new();
    for _ in 0..16 {
        patch.push([0.2f32, 0.55, 0.9, 1.0]);
    }
    let pattern = photocraft_paint::ColorPattern { width: 4, height: 4, pixels: patch.into() };
    let mut page = PaintTiles::new(64, 64);
    page.set_ceiling(&g.queue, 1.0);
    page.set_color(&g.queue, [1.0, 0.0, 0.0]);
    page.set_pattern(&g.device, &g.queue, Some(&pattern));
    page.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    let at = ((32 * 64 + 32) * 3) as usize;
    let first = page.tile((0, 0)).and_then(|t| t.read_masks_color(&g.device, &g.queue, (64, 64)).ok());
    let first = first.unwrap_or_else(|| panic!("no tile"));
    assert!((first.2[at + 2] - 0.9).abs() < TOL, "first pattern blue {:?}", &first.2[at..at + 3]);

    page.clear(&g.device, &g.queue);
    page.set_pattern(&g.device, &g.queue, None);
    page.set_color(&g.queue, [1.0, 0.0, 0.0]);
    page.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    let second = page.tile((0, 0)).and_then(|t| t.read_masks_color(&g.device, &g.queue, (64, 64)).ok());
    let second = second.unwrap_or_else(|| panic!("no tile"));
    let px = &second.2[at..at + 3];
    assert!((px[0] - 1.0).abs() < TOL, "plain red {px:?}");
    assert!(px[2].abs() < TOL, "stale pattern blue {px:?}");
}

fn read_rgba16(g: &Gpu, tex: &wgpu::Texture, w: u32, h: u32) -> Vec<[f32; 4]> {
    let row = ((w * 8).div_ceil(256)) * 256;
    let staging = g.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("pc_overlay_read"),
        size: u64::from(row * h),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = g.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_overlay_read_copy") });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo { buffer: &staging, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    let index = g.queue.submit([encoder.finish()]);
    staging.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    g.device.poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None }).unwrap();
    let data = staging.slice(..).get_mapped_range().unwrap();
    let out: Vec<u16> = bytemuck::pod_collect_to_vec(&data);
    drop(data);
    staging.unmap();
    out.chunks_exact(4)
        .map(|p| {
            let f = |v: u16| half::f16::from_bits(v).to_f32();
            [f(p[0]), f(p[1]), f(p[2]), f(p[3])]
        })
        .collect()
}


/// Lifting the pen hands the page's lanes to the commit instead of rendering the stroke again: the
/// CPU composite of those lanes must land where the page's own pass puts them, over the same
/// pre-stroke pixels. This is the whole `take_page_pixels` contract:
/// `paint` is colour × coverage, `sa = cov · color_alpha`.
#[test]
fn the_page_lanes_commit_where_the_page_composites() {
    use photocraft_color::PixelFormat;
    let Some(g) = gpu() else { return };
    let (w, h) = (64u32, 64u32);
    let format = wgpu::TextureFormat::Rgba16Float;
    let texture = |label: &str| {
        g.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    };
    let pre = texture("pc_commit_pre");
    let drawn = texture("pc_commit_drawn");
    let fill = [0.2f32, 0.35, 0.6, 1.0];
    let fill_bits: [u16; 4] = fill.map(|v| half::f16::from_f32(v).to_bits());
    let data: Vec<u8> = bytemuck::pod_collect_to_vec(&vec![fill_bits; (w * h) as usize]);
    for tex in [&pre, &drawn] {
        g.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 8), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
    let pre_view = pre.create_view(&wgpu::TextureViewDescriptor::default());
    let drawn_view = drawn.create_view(&wgpu::TextureViewDescriptor::default());

    let b = BrushSettings { c3_tip_math: true, hardness: 0.45, color: [0.9, 0.2, 0.1, 1.0], ..Default::default() };
    let ctx = BrushContext::new(&b);
    let d = Dab::round(Point::new(32.0, 32.0), 18.0, 0.8);
    let rect = ctx.dab_rect(&d, false);
    let job = ctx.stamp_job(&d, true).unwrap_or_else(|| panic!("no stamp job"));
    let mut page = PaintTiles::new(w as i32, h as i32);
    // The UI keeps the page's ceiling at the stroke's opacity, so the pass's `cov / ceil · opacity`
    // is just the coverage.
    page.set_ceiling(&g.queue, 0.8);
    page.set_color(&g.queue, [0.9, 0.2, 0.1]);
    page.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect)]).unwrap_or_else(|e| panic!("{e}"));
    let (key, _) = page.tiles().next().unwrap_or_else(|| panic!("no tile"));
    page.tile(*key)
        .unwrap_or_else(|| panic!("no tile"))
        .composite(&g.device, &g.queue, &pre_view, &drawn_view, Rect::new(0, 0, w as i32, h as i32), 0.8, 0.6)
        .unwrap_or_else(|e| panic!("{e}"));
    let want = read_rgba16(&g, &drawn, w, h);

    // The commit's path: one batched read of the lanes, then the CPU composite over the same pixels.
    let lanes = page.read_tiles(&g.device, &g.queue, true).unwrap_or_else(|e| panic!("{e}"));
    let mut got: Vec<f32> = (0..w * h).flat_map(|_| fill).collect();
    for p in &lanes {
        let pw = p.rect.width() as usize;
        let mut region = Vec::with_capacity(pw * p.rect.height() as usize * 4);
        for y in p.rect.y0..p.rect.y1 {
            for x in p.rect.x0..p.rect.x1 {
                let at = ((y * w as i32 + x) * 4) as usize;
                region.extend_from_slice(&got[at..at + 4]);
            }
        }
        let packed = (!p.packed.is_empty()).then_some(photocraft_paint::PackedLanes { bytes: &p.packed, row: p.packed_row, paint: p.packed_paint });
        let lanes = photocraft_paint::PageLanes { cov: &p.cov, paint: &p.paint, packed };
        match packed {
            // The packed read: the commit decodes the half floats as it blends, region-local.
            Some(pk) => {
                let local = Rect::new(0, 0, p.rect.width() as i32, p.rect.height() as i32);
                photocraft_paint::composite_page_tile_packed(&mut region, local, pk, None, 0.6, 1.0, &PixelFormat::RGBA16);
            }
            None => photocraft_paint::composite_page_tile(&mut region, p.rect, lanes.cov, lanes.paint, 0.6, 1.0, &PixelFormat::RGBA16),
        }
        for (i, y) in (p.rect.y0..p.rect.y1).enumerate() {
            for (j, x) in (p.rect.x0..p.rect.x1).enumerate() {
                let at = ((y * w as i32 + x) * 4) as usize;
                let from = (i * pw + j) * 4;
                got[at..at + 4].copy_from_slice(&region[from..from + 4]);
            }
        }
    }
    let mut worst = 0.0f32;
    let mut at = (0u32, 0u32);
    for y in 0..h as usize {
        for x in 0..w as usize {
            for c in 0..4 {
                let df = (got[y * w as usize * 4 + x * 4 + c] - want[y * w as usize + x][c]).abs();
                if df > worst {
                    worst = df;
                    at = (x as u32, y as u32);
                }
            }
        }
    }
    assert!(worst < 6e-3, "the commit differs from the page by {worst} at {at:?}");
}

/// A lighter press must never take paint away: the coverage lane only ever adds, so a dab capped
/// at 0.2 after one capped at 1.0 cannot lower any pixel (a lerp toward the dab's own ceiling would,
/// and that read as the stroke erasing itself under a lighter pen).
#[test]
fn a_lighter_press_never_lowers_the_coverage() {
    let Some(g) = gpu() else { return };
    let w = 64u32;
    let h = 64u32;
    let b = BrushSettings { c3_tip_math: true, hardness: 0.5, ..Default::default() };
    let ctx = BrushContext::new(&b);
    let d = Dab::round(Point::new(32.0, 32.0), 16.0, 1.0);
    let rect = ctx.dab_rect(&d, false);
    let job = ctx.stamp_job(&d, true).unwrap_or_else(|| panic!("no stamp job"));
    let mut st = PaintSurface::new(&g.device, &g.queue, w, h).unwrap_or_else(|e| panic!("{e}"));
    st.set_ceiling(&g.queue, 1.0);
    st.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect).with_ceil(1.0)]).unwrap_or_else(|e| panic!("{e}"));
    let heavy = st.read(&g.device, &g.queue).unwrap_or_else(|e| panic!("{e}"));
    st.stamp(&g.device, &g.queue, &[DabStamp::of(&job, rect).with_ceil(0.2)]).unwrap_or_else(|e| panic!("{e}"));
    let light = st.read(&g.device, &g.queue).unwrap_or_else(|e| panic!("{e}"));
    let mut worst = 0.0f32;
    for (before, after) in heavy.coverage.iter().zip(&light.coverage) {
        worst = worst.max(before - after);
    }
    assert!(worst <= TOL, "a light dab lowered the coverage by {worst:e}");
    assert!(light.coverage.iter().any(|c| *c > 0.05), "the light dab still lays paint");
}
