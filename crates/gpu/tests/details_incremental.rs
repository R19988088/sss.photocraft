//! Incremental 细节 field behaviour on partial refreshes: a refresh after a small edit only
//! rebuilds the field around the damage (its `fields_px` stays small), rendering other regions
//! of the same document reuses the persistent field, and the refreshed pixels match the full CPU
//! composite. Also exercises growth of the persistent field across disjoint first renders.

use photocraft_color::{ColorMode, PixelFormat, SampleType};
use photocraft_doc::{Adjustment, Document, Layer, LayerContent};
use photocraft_geom::{Rect, Size};
use photocraft_gpu::{Compositor, Stats};

const TOL: f32 = 1.0 / 255.0 + 4.0 * f32::EPSILON;

fn make_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
    if Compositor::preferred_acc_format(&adapter) != wgpu::TextureFormat::Rgba32Float {
        return None;
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()?;
    Some((device, queue))
}

fn render_region(comp: &mut Compositor, device: &wgpu::Device, queue: &wgpu::Queue, doc: &Document, region: Rect, damage: Option<Rect>) -> (Vec<[f32; 4]>, Stats) {
    let rect = region.intersect(&doc.bounds());
    let mut staging: Vec<(Rect, wgpu::Buffer, u32)> = Vec::new();
    let stats = comp
        .render_dirty(device, queue, doc, rect, damage, |enc, out| {
            if out.write.is_empty() {
                return;
            }
            let w = out.write;
            let row = (w.width() * 16).div_ceil(256) * 256;
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pc_readback"),
                size: (row * w.height()) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: out.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: (w.x0 - out.rect.x0) as u32, y: (w.y0 - out.rect.y0) as u32, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buf,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(w.height()) },
                },
                wgpu::Extent3d { width: w.width(), height: w.height(), depth_or_array_layers: 1 },
            );
            staging.push((w, buf, row));
        })
        .expect("gpu render");
    for (_, b, _) in &staging {
        b.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    }
    match comp.health() {
        Some(h) if !h.wait(device, None) => panic!("GPU device lost"),
        Some(_) => {}
        None => {
            let _ = device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
        }
    }
    let w = rect.width() as usize;
    let mut out = vec![[0.0f32; 4]; w * rect.height() as usize];
    for (r, b, row) in &staging {
        let data = b.slice(..).get_mapped_range().expect("map");
        for y in 0..r.height() as usize {
            for x in 0..r.width() as usize {
                let o = y * *row as usize + x * 16;
                let px: [f32; 4] = std::array::from_fn(|i| f32::from_le_bytes([data[o + i * 4], data[o + i * 4 + 1], data[o + i * 4 + 2], data[o + i * 4 + 3]]));
                let (dx, dy) = ((r.x0 - rect.x0) as usize + x, (r.y0 - rect.y0) as usize + y);
                out[dy * w + dx] = px;
            }
        }
    }
    (out, stats)
}

fn assert_crop_matches_cpu(label: &str, doc: &Document, region: Rect, out: &[[f32; 4]]) {
    let full_rect = doc.bounds();
    let cpu = photocraft_compose::render(doc, full_rect);
    let fw = full_rect.width() as usize;
    let w = region.width() as usize;
    let mut worst = (0.0f32, 0usize);
    for (i, o) in out.iter().enumerate() {
        let x = region.x0 + (i % w) as i32;
        let y = region.y0 + (i / w) as i32;
        let c = cpu.px[(y - full_rect.y0) as usize * fw + (x - full_rect.x0) as usize];
        for k in 0..4 {
            let a = if k == 3 { c[k] } else { c[k] * c[3] };
            let b = if k == 3 { o[k] } else { o[k] * o[3] };
            let d = (a - b).abs();
            if d.is_nan() || d > worst.0 {
                worst = (if d.is_nan() { 9.0 } else { d }, i);
            }
        }
    }
    let (x, y) = (region.x0 + (worst.1 % w) as i32, region.y0 + (worst.1 / w) as i32);
    if worst.0 > TOL {
        let o = out[worst.1];
        let c = cpu.px[(y - full_rect.y0) as usize * fw + (x - full_rect.x0) as usize];
        panic!("{label}: max diff {:.2}/255 at ({x},{y}): cpu {c:?} gpu {o:?}", worst.0 * 255.0);
    }
}

fn build_doc(w: u32, h: u32) -> Document {
    let mut doc = Document::new("details-inc", Size::new(w, h), ColorMode::Rgb, SampleType::U8);
    let mut art = Layer::raster("art", PixelFormat::RGBA8);
    let mut px: Vec<f32> = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            let rgb = if (x / 17 + y / 13) % 2 == 0 { [0.2 + fx * 0.35, 0.15 + fy * 0.3, 0.4] } else { [0.8 - fy * 0.3, 0.6 + fx * 0.2, 0.25 + fy * 0.4] };
            px.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 1.0]);
        }
    }
    art.surface_mut().unwrap().write_region(Rect::new(0, 0, w as i32, h as i32), &px);
    doc.layers = vec![
        art,
        Layer::new(
            "details",
            LayerContent::Adjustment(Adjustment::Details { sharpness: 45.0, clarity: 60.0, dehaze: 20.0, structure: 50.0, center: 25.0, emboss: 40.0 }),
        ),
    ];
    doc
}

#[test]
fn details_field_refreshes_only_damage_and_matches_full_composite() {
    let Some((device, queue)) = make_device() else {
        eprintln!("skipping: no Rgba32Float adapter");
        return;
    };
    let mut comp = Compositor::try_new_with_format(&device, wgpu::TextureFormat::Rgba32Float).expect("compositor");
    let (w, h) = (300u32, 200u32);
    let mut doc = build_doc(w, h);
    let bounds = doc.bounds();
    let (first, stats) = render_region(&mut comp, &device, &queue, &doc, bounds, None);
    assert_eq!((stats.fields_built, stats.fields_cpu), (1, 0));
    assert_eq!(stats.fields_px, u64::from(w) * u64::from(h));
    assert_crop_matches_cpu("initial", &doc, bounds, &first);

    // Small edit below the adjustment: refresh only its region, hinting the real damage.
    let r1 = Rect::new(60, 50, 84, 70);
    doc.layers[0].surface_mut().unwrap().write_region(r1, &vec![0.9, 0.1, 0.7, 1.0].repeat((r1.width() * r1.height()) as usize));
    let (out, stats) = render_region(&mut comp, &device, &queue, &doc, r1, Some(r1));
    assert_eq!((stats.fields_built, stats.fields_cpu), (1, 0), "small edit rebuilds the field once");
    let full_px = u64::from(w) * u64::from(h);
    assert!(stats.fields_px > 0 && stats.fields_px < full_px / 8, "only the damage neighbourhood rebuilt, got {} px", stats.fields_px);
    assert_crop_matches_cpu("after small edit", &doc, r1, &out);

    // Rendering another region of the untouched rest of the doc reuses the persistent field.
    let r2 = Rect::new(180, 110, 240, 160);
    let (out, stats) = render_region(&mut comp, &device, &queue, &doc, r2, None);
    assert_eq!((stats.fields_built, stats.fields_px), (0, 0), "other region reuses the field");
    assert_crop_matches_cpu("other region", &doc, r2, &out);

    // An edit whose effect is read across the previous damage boundary still matches CPU.
    let r3 = Rect::new(70, 55, 100, 85);
    doc.layers[0].surface_mut().unwrap().write_region(r3, &vec![0.05, 0.85, 0.2, 1.0].repeat((r3.width() * r3.height()) as usize));
    let (out, stats) = render_region(&mut comp, &device, &queue, &doc, r3, Some(r3));
    assert_eq!(stats.fields_built, 1);
    assert!(stats.fields_px < full_px / 8, "second edit stays small, got {} px", stats.fields_px);
    assert_crop_matches_cpu("second edit", &doc, r3, &out);
}

#[test]
fn details_field_grows_across_disjoint_first_renders() {
    let Some((device, queue)) = make_device() else {
        eprintln!("skipping: no Rgba32Float adapter");
        return;
    };
    let mut comp = Compositor::try_new_with_format(&device, wgpu::TextureFormat::Rgba32Float).expect("compositor");
    let (w, h) = (260u32, 180u32);
    let doc = build_doc(w, h);
    // First render covers only a small region: the field is created for that region.
    let a = Rect::new(30, 30, 70, 60);
    let (out, stats) = render_region(&mut comp, &device, &queue, &doc, a, Some(a));
    assert_eq!(stats.fields_built, 1);
    assert_crop_matches_cpu("first region", &doc, a, &out);
    // A disjoint region grows the persistent field (new texels become dirty and are computed).
    let b = Rect::new(150, 90, 220, 140);
    let (out, stats) = render_region(&mut comp, &device, &queue, &doc, b, None);
    assert_eq!(stats.fields_built, 1, "growth builds the new texels");
    assert_crop_matches_cpu("grown region", &doc, b, &out);
    // A region covering the rest of the grown field fills the leftover dirty strips once.
    let c = Rect::new(20, 20, 240, 160);
    let (out, stats) = render_region(&mut comp, &device, &queue, &doc, c, None);
    assert_eq!(stats.fields_built, 1, "leftover dirty strips are filled on demand");
    assert_crop_matches_cpu("combined region", &doc, c, &out);
    // Afterwards the whole covered rect reuses the field.
    let (out, stats) = render_region(&mut comp, &device, &queue, &doc, c, None);
    assert_eq!((stats.fields_built, stats.fields_px), (0, 0), "covered rect reuses the field");
    assert_crop_matches_cpu("covered rect reuse", &doc, c, &out);
}
