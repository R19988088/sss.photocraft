//! GPU vs CPU parity for 细节 (`details`: sharpness, clarity, dehaze, structure, center).
//! Runs as a standalone test binary because the shared `tests/it` harness currently has
//! unrelated compile errors in this workspace.
//!
//! Also pins the performance contract of the shared field: it stores parameter-independent luma
//! blurs, so dragging any of the five sliders reuses the cached texture (`fields_built == 0`),
//! while an edit to a layer below still rebuilds it (`fields_built == 1`).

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

fn assert_close(label: &str, cpu: &[[f32; 4]], out: &[[f32; 4]], rect: Rect) {
    let worst = worst_diff(cpu, out);
    let w = rect.width() as usize;
    let (x, y) = (rect.x0 + (worst.1 % w) as i32, rect.y0 + (worst.1 / w) as i32);
    assert!(
        worst.0 <= TOL,
        "{label}: max diff {:.2}/255 at ({x},{y}): cpu {:?} gpu {:?}",
        worst.0 * 255.0,
        cpu[worst.1],
        out[worst.1]
    );
}

#[test]
fn details_adjustment_matches_cpu_and_reuses_luma_field_across_sliders() {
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
    // Paged compositor with a smaller texture limit: forces chunks/pages inside the canvas.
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
    let rect = doc.bounds();
    doc.layers = vec![art.clone(), Layer::new("details", LayerContent::Adjustment(Adjustment::Details {
        sharpness: 0.0, clarity: 15.0, dehaze: 0.0, structure: 10.0, center: 0.0, emboss: 0.0,
    }))];

    // First render builds the shared luma field once.
    let (first_gpu, first_stats) = photocraft_gpu::render_to_vec_stats(&mut comp, &device, &queue, &doc, rect).expect("first render");
    assert_eq!(first_stats.fields_built, 1, "the first render builds the details field");
    assert_eq!(first_stats.fields_cpu, 0, "the details field ran on the GPU");
    let first_cpu = photocraft_compose::render(&doc, rect);
    assert_close("first render", &first_cpu.px, &first_gpu, rect);
    // Also warm the paged compositor.
    let (_, paged_first_stats) = photocraft_gpu::render_to_vec_stats(&mut paged, &device, &queue, &doc, rect).expect("paged first");
    assert_eq!(paged_first_stats.fields_built, 1, "paged first render builds the details field");

    // Slider drags: change each parameter (and combinations) without touching layers below.
    let cases = [
        (70.0, 15.0, 0.0, 10.0, 0.0, 0.0),
        (70.0, 55.0, 0.0, 10.0, 0.0, 0.0),
        (70.0, 55.0, 40.0, 10.0, 0.0, 0.0),
        (70.0, 55.0, 40.0, 65.0, 0.0, 0.0),
        (70.0, 55.0, 40.0, 65.0, 60.0, 0.0),
        (70.0, 55.0, 40.0, 65.0, -80.0, 0.0),
        (-80.0, -60.0, 0.0, 0.0, 0.0, 0.0),
        (30.0, 0.0, 80.0, -50.0, -70.0, 0.0),
        (100.0, 100.0, 100.0, 100.0, 100.0, 0.0),
        (-100.0, -100.0, -100.0, -100.0, -100.0, 0.0),
        (0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
        (40.0, 20.0, -10.0, 35.0, 15.0, 0.0),
        // 浮雕: positive (raised), negative (engraved), full strength, and on its own.
        (0.0, 0.0, 0.0, 0.0, 0.0, 100.0),
        (0.0, 0.0, 0.0, 0.0, 0.0, -100.0),
        (0.0, 0.0, 0.0, 0.0, 0.0, 55.0),
        (0.0, 0.0, 0.0, 0.0, 0.0, -35.0),
        (60.0, 30.0, 10.0, 25.0, 20.0, 80.0),
        (60.0, 30.0, 10.0, 25.0, 20.0, -80.0),
    ];
    let mut cached_slider_ms = 0.0f64;
    for (s, c, d, st, ce, em) in cases {
        let adj = Adjustment::Details { sharpness: s, clarity: c, dehaze: d, structure: st, center: ce, emboss: em };
        doc.layers[1].content = LayerContent::Adjustment(adj.clone());
        let cpu = photocraft_compose::render(&doc, rect);
        let t0 = std::time::Instant::now();
        let (out, stats) = photocraft_gpu::render_to_vec_stats(&mut comp, &device, &queue, &doc, rect)
            .unwrap_or_else(|e| panic!("{adj:?}: {e}"));
        cached_slider_ms += t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(stats.fields_built, 0, "{adj:?}: slider change must reuse the luma field, not rebuild it");
        assert_close(&format!("{adj:?}"), &cpu.px, &out, rect);
        for (label, g) in [(" (paged)", &mut paged)] {
            let (out, stats) = photocraft_gpu::render_to_vec_stats(g, &device, &queue, &doc, rect)
                .unwrap_or_else(|e| panic!("{adj:?}{label}: {e}"));
            assert_eq!(stats.fields_built, 0, "{adj:?}{label}: slider change must reuse the luma field, not rebuild it");
            assert_close(&format!("{adj:?}{label}"), &cpu.px, &out, rect);
        }
    }

    // An edit to a layer below the adjustment changes the backdrop: the field must rebuild.
    doc.layers[0].surface_mut().unwrap().write_region(Rect::from_xywh(300, 40, 24, 24), &vec![0.95; 24 * 24 * 4]);
    let cpu = photocraft_compose::render(&doc, rect);
    let t_rebuild = std::time::Instant::now();
    let (out, stats) = photocraft_gpu::render_to_vec_stats(&mut comp, &device, &queue, &doc, rect).expect("after backdrop edit");
    let rebuild_ms = t_rebuild.elapsed().as_secs_f64() * 1000.0;
    eprintln!(
        "details timing on {}: cached slider render avg {:.2} ms ({} renders), backdrop-change rebuild {:.2} ms",
        info.name,
        cached_slider_ms / cases.len() as f64,
        cases.len(),
        rebuild_ms
    );
    assert_eq!(stats.fields_built, 1, "a change below the details layer rebuilds the field");
    assert_eq!(stats.fields_cpu, 0, "the rebuilt field ran on the GPU");
    assert_close("after backdrop edit", &cpu.px, &out, rect);

}
