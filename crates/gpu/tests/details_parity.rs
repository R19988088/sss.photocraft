//! GPU vs CPU parity for C3's `details` adjustment (sharpness, clarity, dehaze, structure,
//! center). Runs as a standalone test binary because the shared `tests/it` harness currently has
//! unrelated compile errors in this workspace.

use photocraft_color::{ColorMode, PixelFormat, SampleType};
use photocraft_doc::{Adjustment, Document, Layer, LayerContent};
use photocraft_geom::{Rect, Size};
use photocraft_gpu::Compositor;

static GPU_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

const TOL: f32 = 1.0 / 255.0 + 4.0 * f32::EPSILON;

fn worst_diff(cpu: &[[f32; 4]], gpu: &[[f32; 4]]) -> (f32, usize) {
    let mut worst = (0.0f32, 0usize);
    for (i, (c, o)) in cpu.iter().zip(gpu).enumerate() {
        let pc = [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]];
        let po = [o[0] * o[3], o[1] * o[3], o[2] * o[3], o[3]];
        for k in 0..4 {
            let d = (pc[k] - po[k]).abs();
            if d.is_nan() || d > worst.0 {
                worst = (if d.is_nan() { 9.0 } else { d }, i);
            }
        }
    }
    worst
}

#[test]
fn details_adjustment_matches_cpu() {
    let _lock = GPU_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let required = std::env::var_os("WGPU_BACKEND").is_some();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let Some(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok() else {
        assert!(!required, "WGPU_BACKEND is set but has no adapter");
        eprintln!("skipping: no adapter");
        return;
    };
    let info = adapter.get_info();
    eprintln!("backend: {:?} ({}, {:?})", info.backend, info.name, info.device_type);
    if Compositor::preferred_acc_format(&adapter) != wgpu::TextureFormat::Rgba32Float {
        assert!(!required, "WGPU_BACKEND is set but {} can't render Rgba32Float", info.name);
        eprintln!("skipping: no Rgba32Float");
        return;
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        .unwrap_or_else(|e| panic!("no device: {e}"));
    let mut comp = Compositor::try_new_with_format(&device, wgpu::TextureFormat::Rgba32Float).expect("whole compositor");
    // Paged compositor with a smaller texture limit: forces chunks/pages inside the 320x200 canvas.
    let mut paged = comp.sibling();
    paged.set_texture_limit(128);

    // Width 1100 crosses the 1024 px CHUNK boundary; height 140 does not.
    let (w, h) = (1100u32, 140u32);
    let mut doc = Document::new("details", Size::new(w, h), ColorMode::Rgb, SampleType::U8);
    let mut art = Layer::raster("art", PixelFormat::RGBA8);
    let mut px: Vec<f32> = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let mut rgb = if (x / 13 + y / 11) % 2 == 0 {
                [0.18 + fx * 0.4, 0.12 + fy * 0.3, 0.35]
            } else {
                [0.82 - fy * 0.35, 0.66 + fx * 0.22, 0.22 + fy * 0.45]
            };
            let mut a = 1.0;
            if x < 28 && y < 28 {
                a = 0.0;
                rgb = [0.0, 0.0, 0.0];
            } else if x >= w - 40 && y >= h - 40 {
                a = 0.5;
            }
            let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() / 255.0;
            px.extend_from_slice(&[q(rgb[0]), q(rgb[1]), q(rgb[2]), a]);
        }
    }
    art.surface_mut().unwrap().write_region(Rect::new(0, 0, w as i32, h as i32), &px);
    for adj in [
        Adjustment::Details { sharpness: 0.0, clarity: 15.0, dehaze: 0.0, structure: 10.0, center: 0.0 },
        Adjustment::Details { sharpness: 70.0, clarity: 55.0, dehaze: 40.0, structure: 65.0, center: 60.0 },
        Adjustment::Details { sharpness: -80.0, clarity: -60.0, dehaze: 0.0, structure: 0.0, center: 0.0 },
        Adjustment::Details { sharpness: 30.0, clarity: 0.0, dehaze: 80.0, structure: -50.0, center: -70.0 },
    ] {
        doc.layers = vec![art.clone(), Layer::new("details", LayerContent::Adjustment(adj.clone()))];
        let rect = doc.bounds();
        let cpu = photocraft_compose::render(&doc, rect);
        for (label, c) in [("", &mut comp), (" (paged)", &mut paged)] {
            let (out, stats) = photocraft_gpu::render_to_vec_stats(c, &device, &queue, &doc, rect)
                .unwrap_or_else(|e| panic!("{adj:?}{label}: {e}"));
            if label.is_empty() {
                assert_eq!(stats.fields_built, 1, "the first render builds the details field");
                assert_eq!(stats.fields_cpu, 0, "the details field ran on the GPU");
            }
            let worst = worst_diff(&cpu.px, &out);
            let w = rect.width() as usize;
            let (x, y) = (rect.x0 + (worst.1 % w) as i32, rect.y0 + (worst.1 / w) as i32);
            assert!(
                worst.0 <= TOL,
                "{adj:?}{label}: max diff {:.2}/255 at ({x},{y}): cpu {:?} gpu {:?}",
                worst.0 * 255.0,
                cpu.px[worst.1],
                out[worst.1]
            );
        }
    }
}