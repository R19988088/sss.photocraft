//! Brush engine benchmark: a 500-point stroke with a 200 px textured, scattered brush on a
//! 6016×6016 RGBA8 layer, fed in 16-point chunks (as interactive painting would), compositing the
//! dirty tiles after each chunk.
//!
//! `cargo run --release -p photocraft-paint --example bench_brush`

use std::time::Instant;

use photocraft_color::{PixelFormat, SampleType};
use photocraft_geom::Rect;
use photocraft_paint::*;
use photocraft_raster::Surface;

fn run(fmt: PixelFormat, label: &str, brush: &BrushSettings) {
    let n = 6016;
    let mut s = Surface::with_default(fmt, &photocraft_raster::from_rgba(&fmt, [1.0; 4]));
    // Materialise the layer like a real photo layer.
    s.fill_rect(Rect::new(0, 0, n, n), &photocraft_raster::from_rgba(&fmt, [0.8, 0.7, 0.6, 1.0]));
    let pts: Vec<StrokePoint> = (0..500)
        .map(|i| {
            let t = i as f64 / 499.0;
            StrokePoint {
                time: i as f64 * 8.0,
                ..StrokePoint::new(300.0 + t * 5400.0, 3000.0 + (t * 12.0).sin() * 2000.0, 0.6 + 0.4 * (t * 30.0).sin().abs() as f32)
            }
        })
        .collect();
    let pre = s.clone();
    let start = Instant::now();
    let mut r = StrokeRenderer::on_surface(brush, &pre, 1.0);
    let mut worst = 0.0f64;
    let mut chunks = 0;
    let (mut t_push, mut t_comp) = (0.0f64, 0.0f64);
    for ch in pts.chunks(16) {
        let t = Instant::now();
        r.push(ch);
        let tp = t.elapsed().as_secs_f64() * 1000.0;
        r.composite(&pre, &mut s, None, false, false);
        let tt = t.elapsed().as_secs_f64() * 1000.0;
        t_push += tp;
        t_comp += tt - tp;
        worst = worst.max(tt);
        chunks += 1;
    }
    r.finish();
    r.composite(&pre, &mut s, None, false, false);
    let total = start.elapsed().as_secs_f64() * 1000.0;
    if std::env::var_os("PC_PROF").is_some() {
        let (ms, cnt) = r.prof_take();
        println!(
            "   prof: on_surf {:.1} push {:.1} | batch {:.1} single_acc {:.1} simple_acc {:.1} loop {:.1} (transport {:.1}) tail_tr {:.1} | comp {:.1} tiles_loop {:.1} pre {:.1} proc {:.1} write {:.1} mixread {:.1} keys {} px {}",
            ms[0], ms[1], ms[2], ms[3], ms[4], ms[5], ms[14], ms[6], ms[7], ms[9], ms[10], ms[11], ms[12], ms[13], cnt[0], cnt[1]
        );
        println!(
            "   ext: dab[read {:.1} smudge {:.1} deposit {:.1} write {:.1}] pending[read {:.1} smudge {:.1} deposit {:.1} write {:.1}]",
            ms[16], ms[17], ms[18], ms[19], ms[20], ms[21], ms[22], ms[23]
        );
    }
    println!(
        "{label:<34} dabs {:>5}  total {total:>7.1} ms (dabs {t_push:>6.1}, composite {t_comp:>6.1})  mean/chunk {:>6.2} ms  worst/chunk {worst:>6.2} ms",
        r.dab_count(),
        total / chunks as f64
    );
}

fn main() {
    if std::env::args().any(|v| v == "--pattern" || v == "--blurstroke") {
        let n = 256u32;
        let mut pixels = Vec::with_capacity((n * n) as usize);
        for y in 0..n {
            for x in 0..n {
                let cell = ((x / 6) + (y / 6)) % 2;
                let v = if cell == 0 { 0.18 } else { 0.72 };
                let grain = ((x * 7 + y * 13) % 5) as f32 / 40.0;
                pixels.push([v + grain, (v * 0.55 + 0.2) + grain, 1.0 - v, 1.0]);
            }
        }
        let base = BrushSettings { size: 320.0, hardness: 0.5, flow: 0.35, spacing: 0.25, pressure_size: false, ..Default::default() };
        if std::env::args().any(|v| v == "--pattern") {
            run(PixelFormat::RGBA8, "RGBA8 solid 320px", &base);
            run(
                PixelFormat::RGBA8,
                "RGBA8 pattern 320px",
                &BrushSettings {
                    pattern_enabled: true,
                    sampled_pattern: Some(photocraft_paint::brush::ColorPattern { width: n, height: n, pixels: pixels.into() }),
                    ..base.clone()
                },
            );
        } else {
            use photocraft_paint::pigment_material::SignedCurve;
            use photocraft_paint::transport::{BrushMixSettings, MixAlgorithm};
            // The blur curve's tick is the blur switch (a mouse gives flat 1.0 strength).
            let mut blur_curve = SignedCurve::line();
            blur_curve.enabled = true;
            let mut mix_curve = SignedCurve::line();
            mix_curve.enabled = true;
            for size in [320.0, 80.0] {
                let small = BrushSettings {
                    size,
                    hardness: 0.5,
                    flow: 0.35,
                    spacing: 0.25,
                    pressure_size: false,
                    ..Default::default()
                };
                run(PixelFormat::RGBA8, &format!("RGBA8 plain {size}px"), &small);
                run(
                    PixelFormat::RGBA8,
                    &format!("RGBA8 mix {size}px"),
                    &BrushSettings {
                        mix_settings: BrushMixSettings {
                            enabled: true,
                            strength: 0.9,
                            length: 0.8,
                            algorithm: MixAlgorithm::V1,
                            mix_pressure_curve: Some(mix_curve.clone()),
                            ..Default::default()
                        },
                        ..small.clone()
                    },
                );
                run(
                    PixelFormat::RGBA8,
                    &format!("RGBA8 blur {size}px"),
                    &BrushSettings {
                        mix_settings: BrushMixSettings {
                            enabled: true,
                            blur_enabled: true,
                            blur_strength: 1.0,
                            algorithm: MixAlgorithm::V1,
                            blur_pressure_curve: Some(blur_curve.clone()),
                            ..Default::default()
                        },
                        ..small.clone()
                    },
                );
                run(
                    PixelFormat::RGBA8,
                    &format!("RGBA8 mix+blur {size}px"),
                    &BrushSettings {
                        mix_settings: BrushMixSettings {
                            enabled: true,
                            strength: 0.9,
                            length: 0.8,
                            blur_enabled: true,
                            blur_strength: 1.0,
                            algorithm: MixAlgorithm::V1,
                            mix_pressure_curve: Some(mix_curve.clone()),
                            blur_pressure_curve: Some(blur_curve.clone()),
                            ..Default::default()
                        },
                        ..small.clone()
                    },
                );
            }
        }
        return;
    }
    if std::env::args().any(|v| v == "--mixblur" || v == "--mixblur2") {
        use photocraft_paint::retouch::{footprint, Region};
        use photocraft_paint::transport::{BrushMixSettings, MixAlgorithm, Transport};
        let big = std::env::args().any(|v| v == "--mixblur2");
        for algorithm in [MixAlgorithm::V1, MixAlgorithm::V2, MixAlgorithm::V3] {
            let brush = BrushSettings {
                size: 320.0,
                hardness: 0.5,
                flow: 0.35,
                pressure_size: false,
                mix_settings: BrushMixSettings { enabled: true, strength: 0.0, blur_strength: 1.0, algorithm, ..Default::default() },
                ..Default::default()
            };
            let mut dab = Dab::round(photocraft_geom::Point::new(160.0, 160.0), 160.0, 0.35);
            dab.mix_strength = 0.0;
            dab.blur_strength = 1.0;
            let fp = footprint(&dab, 0, 0.5);
            let mut work = Region::new(if big { fp.rect.inflate(160) } else { Rect::new(-16, -16, 336, 336) }, 4);
            for (i, v) in work.data.iter_mut().enumerate() {
                *v = ((i * 37 % 251) as f32) / 251.0;
            }
            let mut transport = Transport::new(&brush, Some(3));
            let n = 10;
            let start = Instant::now();
            for _ in 0..n {
                transport.dab(&mut work, &fp);
            }
            println!("{algorithm:?} blur{} 320px {:.2} ms/dab", if big { "2" } else { "" }, start.elapsed().as_secs_f64() * 1000.0 / n as f64);
        }
        return;
    }
    if std::env::args().any(|v| v == "--mixmicro") {
        use photocraft_paint::retouch::{footprint, Region};
        use photocraft_paint::transport::{BrushMixSettings, MixAlgorithm, Transport};
        for algorithm in [MixAlgorithm::V1, MixAlgorithm::V2, MixAlgorithm::V3] {
            let brush = BrushSettings {
                size: 320.0,
                hardness: 0.5,
                flow: 0.35,
                pressure_size: false,
                mix_settings: BrushMixSettings { enabled: true, strength: 0.9, length: 0.8, algorithm, ..Default::default() },
                ..Default::default()
            };
            let mut dab = Dab::round(photocraft_geom::Point::new(160.0, 160.0), 160.0, 0.35);
            dab.mix_strength = 0.9;
            dab.mix_length = 0.8;
            let fp = footprint(&dab, 0, 0.5);
            let mut work = Region::new(Rect::new(-16, -16, 336, 336), 4);
            for (i, v) in work.data.iter_mut().enumerate() {
                *v = ((i * 37 % 251) as f32) / 251.0;
            }
            let mut transport = Transport::new(&brush, Some(3));
            let n = 20;
            let start = Instant::now();
            for _ in 0..n {
                transport.dab(&mut work, &fp);
            }
            println!("{algorithm:?} 320px {:.2} ms/dab", start.elapsed().as_secs_f64() * 1000.0 / n as f64);
        }
        return;
    }
    if std::env::args().any(|v| v == "--mix") {
        use photocraft_paint::transport::{BrushMixSettings, MixAlgorithm};
        let base = BrushSettings { size: 320.0, hardness: 0.5, flow: 0.35, spacing: 0.25, pressure_size: false, ..Default::default() };
        run(PixelFormat::RGBA8, "RGBA8 mix none 320px", &base);
        for algorithm in [MixAlgorithm::V1, MixAlgorithm::V2, MixAlgorithm::V3] {
            run(
                PixelFormat::RGBA8,
                &format!("RGBA8 mix {algorithm:?} 320px"),
                &BrushSettings {
                    mix_settings: BrushMixSettings { enabled: true, strength: 0.9, length: 0.8, algorithm, ..Default::default() },
                    ..base.clone()
                },
            );
        }
        return;
    }
    if std::env::args().any(|v| v == "--materials") {
        use photocraft_paint::material::*;
        let base = BrushSettings { size: 80.0, hardness: 0.5, flow: 0.35, pressure_size: false, ..Default::default() };
        run(PixelFormat::RGBA8, "RGBA8 baseline 80px", &base);
        run(
            PixelFormat::RGBA8,
            "RGBA8 grain 80px",
            &BrushSettings {
                noise: true,
                grain: Some(GrainSettings { density: 0.8, size: 40.0, size_jitter: 0.4, density_jitter: 0.5, ..Default::default() }),
                ..base.clone()
            },
        );
        for style in [WetStyle::Photoshop, WetStyle::Watercolor, WetStyle::Watercolor2] {
            for outline in [WetOutline::Stroke, WetOutline::Single] {
                run(
                    PixelFormat::RGBA8,
                    &format!("RGBA8 {style:?}/{outline:?} 80px"),
                    &BrushSettings {
                        wet_edges: true,
                        wet_edge: Some(WetEdgeSettings { style, outline, color_mode: WetColorMode::Hsl, width: 2.0, ..Default::default() }),
                        ..base.clone()
                    },
                );
            }
        }
        return;
    }
    let brush = BrushSettings {
        size: 200.0,
        hardness: 0.5,
        spacing: 0.25,
        pressure_size: false,
        seed: 1,
        shape_dynamics: ShapeDynamics { enabled: true, size: Dynamic::jitter(0.3), angle: Dynamic::jitter(1.0), ..Default::default() },
        scattering: Scattering { enabled: true, scatter: Dynamic::jitter(1.0), both_axes: true, count: 2, ..Default::default() },
        texture: Texture { enabled: true, depth: 0.7, ..Default::default() },
        ..Default::default()
    };
    let rgba8 = PixelFormat::RGBA8;
    run(rgba8, "RGBA8 textured+scattered 200px", &brush);
    run(rgba8, "RGBA8 per-tip texture", &BrushSettings { texture: Texture { each_tip: true, ..brush.texture.clone() }, ..brush.clone() });
    let chalk = presets::find(&presets::builtin(), "Chalk").unwrap().brush.clone();
    run(rgba8, "RGBA8 Chalk (sampled) 200px", &BrushSettings { size: 200.0, ..chalk });
    run(rgba8.with_sample(SampleType::U16), "RGBA16 textured+scattered", &brush);
    run(PixelFormat::RGBA32F, "RGBA32F textured+scattered", &brush);
    run(PixelFormat::CMYKA8, "CMYKA8 textured+scattered", &brush);
}
