//! The plain GPU stroke composite at a large brush size, submit-to-done (the readback a frame
//! would not need is excluded): `cargo run --release -p photocraft-gpu --example stroke_composite_bench [size]`.
//!
//! The CPU's `big_dab_bench` prints the same 3000 px `composite` stage, so the two numbers are the
//! GPU/CPU pair for Phase 0.

use std::time::Instant;

use photocraft_geom::{Point, Rect};
use photocraft_gpu::{DabStamp, PaintSurface};
use photocraft_paint::{BrushContext, BrushSettings, Dab};

fn main() {
    let size: f32 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(3000.0);
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) {
        Ok(a) => a,
        Err(e) => {
            println!("no adapter: {e}");
            return;
        }
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).expect("device");
    let side = (size.ceil() as u32 + 8).max(16);
    let texture = |label: &str, format| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: side, height: side, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    };
    let pre = texture("pc_bench_pre", wgpu::TextureFormat::Rgba32Float);
    let out = texture("pc_bench_out", wgpu::TextureFormat::Rgba16Float);
    let pre_view = pre.create_view(&wgpu::TextureViewDescriptor::default());
    let out_view = out.create_view(&wgpu::TextureViewDescriptor::default());
    let fill = [0.2f32, 0.35, 0.6, 1.0];
    let data: Vec<u8> = bytemuck::pod_collect_to_vec(&vec![fill; (side * side) as usize]);
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &pre, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        &data,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(side * 16), rows_per_image: Some(side) },
        wgpu::Extent3d { width: side, height: side, depth_or_array_layers: 1 },
    );

    let b = BrushSettings { size, hardness: 0.0, pressure_size: false, ..Default::default() };
    let ctx = BrushContext::new(&b);
    let d = Dab::round(Point::new(f64::from(side) / 2.0, f64::from(side) / 2.0), size / 2.0, 1.0);
    let rect = ctx.dab_rect(&d, false);
    let job = ctx.stamp_job(&d, true).expect("stamp job");
    let mut st = PaintSurface::new(&device, &queue, side, side).expect("surface");
    st.set_ceiling(&queue, 1.0);
    st.stamp(&device, &queue, &[DabStamp::of(&job, rect)]).expect("stamp");

    let full = Rect::new(0, 0, side as i32, side as i32);
    // Warm the pipeline and the submission path.
    st.composite(&device, &queue, &pre_view, &out_view, full, 0.8, 1.0).expect("composite");
    device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).expect("poll");

    let mut times = Vec::new();
    for _ in 0..10 {
        let t = Instant::now();
        st.composite(&device, &queue, &pre_view, &out_view, full, 0.8, 1.0).expect("composite");
        device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).expect("poll");
        times.push(t.elapsed().as_secs_f64() * 1e3);
    }
    times.sort_by(f64::total_cmp);
    println!("{} — {side}×{side}, GPU composite p50 {:.2} ms, min {:.2}, max {:.2}", adapter.get_info().name, times[5], times[0], times[9]);
}
