//! A large dab into an arbitrarily large page, at the tile granularity the live page uses:
//! `cargo run --release -p photocraft-gpu --example paint_tiles_bench [page] [brush]`.
//!
//! Prints the tiles the dab allocated, their bytes, and the submit-to-done time of each stamp. The
//! first stamp includes allocation and pipeline creation; the rest are the frame cost.

use std::time::Instant;

use photocraft_geom::Point;
use photocraft_gpu::{DabStamp, PaintTiles};
use photocraft_paint::{BrushContext, BrushSettings, Dab};

fn main() {
    let page_spec: i32 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(3000);
    let brush: f32 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(3000.0);
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) {
        Ok(a) => a,
        Err(e) => {
            println!("no adapter: {e}");
            return;
        }
    };
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).expect("device");
    let b = BrushSettings { size: brush, hardness: 0.0, pressure_size: false, ..Default::default() };
    let ctx = BrushContext::new(&b);
    let center = Point::new(f64::from(page_spec) / 2.0, f64::from(page_spec) / 2.0);
    let d = Dab::round(center, brush / 2.0, 1.0);
    let rect = ctx.dab_rect(&d, false);
    let job = ctx.stamp_job(&d, true).expect("stamp job");
    let stamp = DabStamp::of(&job, rect);
    let mut page = PaintTiles::new(page_spec, page_spec);
    page.set_ceiling(&queue, 1.0);

    let t = Instant::now();
    page.stamp(&device, &queue, &[stamp]).expect("stamp");
    device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).expect("poll");
    let first = t.elapsed().as_secs_f64() * 1e3;
    let (mut max_w, mut max_h) = (0, 0);
    for (_, tile) in page.tiles() {
        let (w, h) = tile.size();
        max_w = max_w.max(w);
        max_h = max_h.max(h);
    }
    let bytes = page.gpu_bytes();
    let mut times = Vec::new();
    for _ in 0..7 {
        let t = Instant::now();
        page.stamp(&device, &queue, &[stamp]).expect("stamp");
        device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).expect("poll");
        times.push(t.elapsed().as_secs_f64() * 1e3);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{} — page {page_spec}², brush {brush} px, tile {} px",
        adapter.get_info().name,
        page.side()
    );
    println!(
        "  first stamp (alloc + pipeline + draw): {first:.2} ms; {} tiles, largest {max_w}×{max_h}, {:.1} MB",
        page.tile_count(),
        bytes as f64 / (1024.0 * 1024.0)
    );
    println!("  stamp p50 {:.2} ms, min {:.2}, max {:.2}", times[3], times[0], times[6]);

    // Composite every tile the stamps touched into one tile-sized target: the per-frame cost of
    // turning the page into the layer's pixels. All passes share one submit.
    let side = page.side();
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
    let pre = texture("pc_tiles_bench_pre", wgpu::TextureFormat::Rgba32Float);
    let out = texture("pc_tiles_bench_out", wgpu::TextureFormat::Rgba16Float);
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
    let keys = page.take_dirty();
    let mut comp_times = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pc_tiles_bench_composite") });
        for key in &keys {
            page.encode_composite(&device, &mut enc, *key, &pre_view, &out_view, 0.8, 1.0).expect("composite");
        }
        queue.submit([enc.finish()]);
        device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).expect("poll");
        comp_times.push(t.elapsed().as_secs_f64() * 1e3);
    }
    comp_times.sort_by(f64::total_cmp);
    println!("  composite all {} dirty tiles: p50 {:.2} ms", keys.len(), comp_times[1]);

    // The reuse the app's page cache performs between two strokes of the same size: clearing every
    // tile of the kept page against allocating the page from nothing. Both end with every tile
    // stamped, so the difference is what the cache saves (or costs).
    let mut reuse = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        page.clear(&device, &queue);
        page.stamp(&device, &queue, &[stamp]).expect("restamp");
        device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).expect("poll");
        reuse.push(t.elapsed().as_secs_f64() * 1e3);
    }
    reuse.sort_by(f64::total_cmp);
    let mut fresh = Vec::new();
    for _ in 0..5 {
        let t = Instant::now();
        let mut p = PaintTiles::new(page_spec, page_spec);
        p.set_ceiling(&queue, 1.0);
        p.stamp(&device, &queue, &[stamp]).expect("stamp");
        device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).expect("poll");
        fresh.push(t.elapsed().as_secs_f64() * 1e3);
    }
    fresh.sort_by(f64::total_cmp);
    println!(
        "  second stroke on the kept page (clear {} tiles + stamp): p50 {:.2} ms; page from nothing: p50 {:.2} ms",
        page.tile_count(),
        reuse[2],
        fresh[2]
    );

    // Lifting the pen: the commit reads the page's coverage and paint once instead of rendering the
    // stroke again on the CPU. This is what that readback costs, and how much it moves.
    for (label, with_paint) in [("with the paint lane", true), ("coverage only (one colour)", false)] {
        let mut read = Vec::new();
        let mut floats = 0u64;
        let mut moved = 0u64;
        for _ in 0..3 {
            let t = Instant::now();
            let tiles = page.read_tiles(&device, &queue, with_paint).expect("read");
            device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None }).expect("poll");
            read.push(t.elapsed().as_secs_f64() * 1e3);
            floats = tiles.iter().map(|p| (p.cov.len() * 4 + p.paint.len() * 4 + p.packed.len()) as u64).sum();
            let per_px = if with_paint { 8 } else { 2 };
            moved = tiles.iter().map(|p| u64::from(p.rect.width()) * u64::from(p.rect.height()) * per_px).sum();
        }
        read.sort_by(f64::total_cmp);
        println!(
            "  pen-up page readback {label} ({} tiles, {:.1} MB over the bus, {:.1} MB held): p50 {:.2} ms, min {:.2}",
            page.tile_count(),
            moved as f64 / (1024.0 * 1024.0),
            floats as f64 / (1024.0 * 1024.0),
            read[1],
            read[0]
        );
    }
}
