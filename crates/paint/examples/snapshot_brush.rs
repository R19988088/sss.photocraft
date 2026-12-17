//! Pixel snapshots of Wet Edges / Mixing strokes for exactness checks across optimisations.
//!
//! `cargo run --release -p photocraft-paint --example snapshot_brush`
//! prints one `name hash` line per configuration; two builds with equal output render identical pixels.

use photocraft_color::PixelFormat;
use photocraft_geom::Rect;
use photocraft_paint::material::*;
use photocraft_paint::transport::{BrushMixSettings, MixAlgorithm};
use photocraft_paint::*;
use photocraft_raster::Surface;

const N: u32 = 320;

fn background() -> Surface {
    let mut s = Surface::new(PixelFormat::RGBA8);
    let mut px = vec![0.0f32; (N * N) as usize * 4];
    for y in 0..N {
        for x in 0..N {
            let i = ((y * N + x) as usize) * 4;
            let u = x as f32 / N as f32;
            let v = y as f32 / N as f32;
            px[i] = 0.15 + 0.7 * u;
            px[i + 1] = 0.2 + 0.5 * v;
            px[i + 2] = 0.35 + 0.3 * (u * v * 4.0).sin().abs();
            px[i + 3] = if (x > 40 && x < 80 && y > 40 && y < 80) || (x > 250 && y > 260) { 0.4 } else { 1.0 };
        }
    }
    s.write_region(Rect::new(0, 0, N as i32, N as i32), &px);
    s
}

fn points() -> Vec<StrokePoint> {
    (0..48)
        .map(|i| {
            let t = i as f64 / 47.0;
            StrokePoint {
                time: i as f64 * 8.0,
                ..StrokePoint::new(40.0 + t * 240.0, 160.0 + (t * 7.0).sin() * 70.0, 0.55 + 0.45 * (t * 17.0).sin().abs() as f32)
            }
        })
        .collect()
}

fn hash_pixels(s: &Surface) -> u64 {
    let mut px = vec![[0u8; 4]; (N * N) as usize];
    s.read_rgba8_into(Rect::new(0, 0, N as i32, N as i32), &mut px);
    let mut h: u64 = 0xcbf29ce484222325;
    for p in px {
        for b in p {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

fn run(name: &str, brush: &BrushSettings, chunk: usize) {
    let mut s = background();
    let pre = s.clone();
    let pts = points();
    let mut r = StrokeRenderer::on_surface(brush, &pre, 1.0);
    for ch in pts.chunks(chunk) {
        r.push(ch);
        r.composite(&pre, &mut s, None, false, false);
    }
    r.finish();
    r.composite(&pre, &mut s, None, false, false);
    println!("{name:<44} {:016x}", hash_pixels(&s));
}

fn main() {
    let base = BrushSettings {
        size: 26.0,
        hardness: 0.5,
        flow: 0.45,
        spacing: 0.18,
        pressure_size: false,
        color: [0.85, 0.3, 0.12, 1.0],
        ..Default::default()
    };
    for style in [WetStyle::Photoshop, WetStyle::Watercolor, WetStyle::Watercolor2] {
        for outline in [WetOutline::Stroke, WetOutline::Single] {
            for mode in [WetColorMode::Normal, WetColorMode::Multiply, WetColorMode::ColorBurn, WetColorMode::Hsl] {
                let brush = BrushSettings {
                    wet_edges: true,
                    wet_edge: Some(WetEdgeSettings { style, outline, color_mode: mode, width: 2.0, ..Default::default() }),
                    ..base.clone()
                };
                run(&format!("wet {style:?}/{outline:?}/{mode:?}"), &brush, 8);
            }
        }
    }
    // Softness / fixed width / saturation & brightness variants (no colour mode on Normal single,
    // colour modes on the rest).
    for style in [WetStyle::Photoshop, WetStyle::Watercolor, WetStyle::Watercolor2] {
        for outline in [WetOutline::Stroke, WetOutline::Single] {
            let brush = BrushSettings {
                wet_edges: true,
                wet_edge: Some(WetEdgeSettings {
                    style,
                    outline,
                    color_mode: WetColorMode::Multiply,
                    width: 1.2,
                    softness: 2.5,
                    saturation: 0.15,
                    brightness: -0.08,
                    edge_control: WetEdgeControl::SoftCoverage,
                    ..Default::default()
                }),
                ..base.clone()
            };
            run(&format!("wetsoft {style:?}/{outline:?}/Multiply"), &brush, 8);
        }
    }
    // Mixing: three algorithms; mix only, mix + blur, mix + pigment, colour output off, and a
    // couple of chunk sizes (the V1 window depends on the chunking).
    for algorithm in [MixAlgorithm::V1, MixAlgorithm::V2, MixAlgorithm::V3] {
        let mk = |ms: BrushMixSettings, pigment: f32| {
            let mut b = BrushSettings {
                mix_settings: BrushMixSettings { enabled: true, strength: 0.9, length: 0.8, algorithm, ..ms },
                ..base.clone()
            };
            b.pigment_mix_strength = pigment;
            b
        };
        let plain = BrushMixSettings { enabled: true, strength: 0.9, length: 0.8, algorithm, ..Default::default() };
        run(&format!("mix {algorithm:?}"), &mk(plain.clone(), 0.0), 8);
        run(&format!("mix {algorithm:?} chunk5"), &mk(plain.clone(), 0.0), 5);
        run(&format!("mix {algorithm:?} blur"), &mk(BrushMixSettings { blur_strength: 1.0, ..plain.clone() }, 0.0), 8);
        run(&format!("mix {algorithm:?} nodeposit"), &mk(BrushMixSettings { color_output: false, ..plain.clone() }, 0.0), 8);
        run(&format!("mix {algorithm:?} pigment"), &mk(plain.clone(), 0.6), 8);
        // Wet edges + mixing on the same stroke.
        let wet = BrushSettings {
            wet_edges: true,
            wet_edge: Some(WetEdgeSettings { style: WetStyle::Watercolor, outline: WetOutline::Single, color_mode: WetColorMode::Hsl, width: 2.0, ..Default::default() }),
            ..mk(plain.clone(), 0.0)
        };
        run(&format!("wetmix {algorithm:?}"), &wet, 8);
    }
}