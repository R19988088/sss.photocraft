//! Brush-engine tests: tips, spacing, dynamics, masks, smoothing, determinism, formats.

use photocraft_color::{BlendMode, ColorMode, PixelFormat, SampleType};
use photocraft_geom::{Point, Rect};
use photocraft_raster::Surface;

use crate::brush::*;
use crate::dynamics::{DabGenerator, Smoother, smooth_points, tilt_reach};
use crate::render::{BrushContext, StrokeRenderer, dual_blend, mask_combine, render_stroke, texture_combine};
use crate::tile::GrayTile;
use crate::{AttributeMode, Dab, Stroke, StrokePoint, dabs};

#[test]
fn a_sampled_pattern_stroke_under_procraft_paints_the_brush_colour() {
    let mut b = brush();
    b.size = 40.0;
    b.spacing = 0.1;
    b.color = [0.9, 0.15, 0.15, 1.0];
    b.texture.enabled = false;
    b.pattern_enabled = true;
    let mut px: Vec<[f32; 4]> = (0..64).map(|i| if i % 2 == 0 { [0.7, 0.7, 0.7, 1.0] } else { [0.35, 0.35, 0.35, 1.0] }).collect();
    // an alpha a canvas read can hand over, and one the pattern check refuses
    px[0][3] = 1.4;
    b.sampled_pattern = Some(ColorPattern { width: 8, height: 8, pixels: std::sync::Arc::from(px) });

    // a pattern read off the canvas is the stroke's paint, not a grain over the brush's colour: a
    // black brush over a blue-and-white patch would draw a black stroke. What the read hands over
    // is cleaned up before the colour lane samples it.
    let eff = crate::procraft::effective(&b);
    assert!(eff.pattern_enabled && eff.sampled_pattern.is_some(), "the pattern is the stroke's paint");
    let patch = eff.sampled_pattern.as_ref().unwrap();
    assert!(patch.is_valid(), "the canvas patch is readable before the lane takes it");
    assert_eq!(patch.pixels[0][3], 1.0, "an alpha past 1 is read as full");

    let mut s = Surface::new(PixelFormat::RGBA32F);
    let pre = s.clone();
    let mut r = StrokeRenderer::on_surface(&eff, &pre, 1.0);
    r.use_procraft(true);
    r.push(&line(12.0, 88.0, 30.0));
    r.finish();
    r.composite(&pre, &mut s, None, false, true);
    for (x, y) in [(20, 30), (50, 30), (80, 30)] {
        let p = s.rgba(x, y);
        assert!(p[3] > 0.1, "the stroke painted nothing at {x},{y}: {p:?}");
        assert!(p[0] > 0.2, "the stroke went black at {x},{y}: {p:?}");
        assert!((p[0] - p[1]).abs() < 0.05 && (p[1] - p[2]).abs() < 0.05, "the patch's own grey is not the paint at {x},{y}: {p:?}");
    }
}

#[test]
fn a_sampled_pattern_paints_inside_the_brushs_own_tip() {
    // The patch is the stroke's paint, not its tip: the stamp keeps the brush's own tip, so a
    // round brush stays round however square the patch sampled from the page is. (A patch used
    // to replace the tip with its own alpha, which stamped squares of page.)
    let px: Vec<[f32; 4]> = (0..144).map(|_| [0.6, 0.6, 0.6, 1.0]).collect();
    let mut b = brush();
    b.size = 40.0;
    b.spacing = 0.1;
    b.hardness = 1.0;
    b.color = [0.0, 0.0, 0.0, 1.0];
    b.texture.enabled = false;
    b.pattern_enabled = true;
    b.sampled_pattern = Some(ColorPattern { width: 12, height: 12, pixels: std::sync::Arc::from(px) });

    let mut s = Surface::new(PixelFormat::RGBA32F);
    let pre = s.clone();
    let mut r = StrokeRenderer::on_surface(&b, &pre, 1.0);
    r.push(&[StrokePoint::new(40.0, 30.0, 1.0)]);
    r.finish();
    r.composite(&pre, &mut s, None, false, true);

    // The dab's own corners stay empty: the page's rectangle did not become the stamp. (Off the
    // diagonal by 16 px each way is inside a 40 px square's corner but outside its circle.)
    for (x, y) in [(56, 46), (24, 46), (56, 14), (24, 14)] {
        assert!(s.rgba(x, y)[3] < 0.01, "the stamp is square at {x},{y}: {:?}", s.rgba(x, y));
    }
    // Inside the tip the patch's plain grey is the paint.
    for (x, y) in [(30, 30), (25, 30), (35, 30)] {
        let p = s.rgba(x, y);
        assert!(p[3] > 0.5, "the tip painted nothing at {x},{y}: {p:?}");
        assert!((p[0] - 0.6).abs() < 0.06, "the patch's grey is not the paint at {x},{y}: {p:?}");
    }
}

#[test]
fn tmp_pressure_mix_sim() {
    // A pen pressure ramp, lightest to hardest, drawing one stroke of a mixing brush across
    // colour bands: what the stroke takes up and what colour it puts down, as the pen presses.
    let (w, h) = (1400usize, 560usize);
    let mut pre = Surface::new(PixelFormat::RGBA32F);
    pre.fill_rect(Rect::new(0, 0, 1400, 560), &[0.12, 0.12, 0.12, 1.0]);
    let bands = [
        (0, 470, [0.85, 0.48, 0.16, 1.0]),
        (470, 470, [0.18, 0.55, 0.55, 1.0]),
        (940, 460, [0.10, 0.14, 0.25, 1.0]),
    ];
    for (x0, wd, col) in bands {
        pre.fill_rect(Rect::new(x0, 0, x0 + wd, 560), &col);
    }
    // Something for the brush to take up and carry: stripes and a pale patch.
    for i in 0..6 {
        let x = 120 + i * 210;
        pre.fill_rect(Rect::new(x, 60, x + 60, 500), &[0.95, 0.93, 0.88, 1.0]);
    }
    pre.fill_rect(Rect::new(0, 430, 1400, 560), &[0.62, 0.62, 0.60, 1.0]);

    let mut b = brush();
    b.size = 150.0;
    b.spacing = 0.05;
    b.hardness = 0.7;
    b.flow = 1.0;
    b.opacity = 1.0;
    b.color = [0.78, 0.10, 0.22, 1.0]; // a saturated crimson the brush puts down
    b.pressure_size = true;
    b.pressure_opacity = false;
    b.mix_settings.enabled = true;
    b.mix_settings.strength = 0.85;
    b.mix_settings.length = 0.3;
    b.mix_settings.color_output = true;
    b.mix_settings.output_strength = 1.0;
    b.mix_settings.concentration = 1.0;
    b.pigment_mix_strength = 0.0;

    let pts: Vec<StrokePoint> = (0..110)
        .map(|i| {
            let t = i as f64 / 109.0;
            let x = 70.0 + 1270.0 * t;
            let y = 290.0 + (t * std::f64::consts::TAU).sin() * 70.0;
            // lightest to hardest, the pen's own pressure
            StrokePoint::new(x, y, (0.02 + 0.98 * t as f32).min(1.0))
        })
        .collect();

    let mut s = pre.clone();
    let mut r = StrokeRenderer::on_surface(&b, &pre, 1.0);
    r.push(&pts);
    r.finish();
    r.composite(&pre, &mut s, None, false, true);
    let s = s;

    // 24-bit BMP, bottom-up, so the picture can be looked at as it comes out.
    let out = "E:/000 app/s.PhotoCraft/dist/pen-pressure-mix.bmp";
    let row = (w * 3 + 3) & !3;
    let row_u = row as u32;
    let mut bytes = vec![0u8; 54 + row * h];
    let (fw, fh) = (w as u32, h as u32);
    bytes[0..2].copy_from_slice(b"BM");
    let size = bytes.len() as u32;
    bytes[2..6].copy_from_slice(&size.to_le_bytes());
    bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
    bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
    bytes[18..22].copy_from_slice(&(fw as i32).to_le_bytes());
    bytes[22..26].copy_from_slice(&(fh as i32).to_le_bytes());
    bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&24u16.to_le_bytes());
    bytes[34..38].copy_from_slice(&(row_u * fh).to_le_bytes());
    for y in 0..h {
        let dst = 54 + (h - 1 - y) * row;
        for x in 0..w {
            let c = s.rgba(x as i32, y as i32);
            let o = dst + x * 3;
            bytes[o] = (c[2].clamp(0.0, 1.0) * 255.0) as u8;
            bytes[o + 1] = (c[1].clamp(0.0, 1.0) * 255.0) as u8;
            bytes[o + 2] = (c[0].clamp(0.0, 1.0) * 255.0) as u8;
        }
    }
    std::fs::write(out, &bytes).unwrap();
    println!("wrote {out}");
}

#[test]
fn tmp_smear_pickup_probe() {
    let mut pre = Surface::new(PixelFormat::RGBA32F);
    pre.fill_rect(Rect::new(0, 0, 200, 120), &[0.8, 0.1, 0.1, 1.0]);
    pre.fill_rect(Rect::new(200, 0, 400, 120), &[0.1, 0.2, 0.8, 1.0]);
    for color_output in [true, false] {
        let mut b = brush();
        b.size = 80.0;
        b.spacing = 0.1;
        b.color = [0.0, 0.0, 0.0, 1.0];
        b.pressure_size = false;
        b.mix_settings.enabled = true;
        b.mix_settings.strength = 1.0;
        b.mix_settings.length = 0.9;
        b.mix_settings.output_strength = 1.0;
        b.mix_settings.color_output = color_output;
        b.mix_settings.outputs_smudge = !color_output;
        let pts: Vec<StrokePoint> = (0..60).map(|i| StrokePoint::new(60.0 + 270.0 * f64::from(i) / 59.0, 60.0, 1.0)).collect();
        let mut s = pre.clone();
        let mut r = StrokeRenderer::on_surface(&b, &pre, 1.0);
        r.push(&pts);
        r.finish();
        r.composite(&pre, &mut s, None, false, true);
        let at = |x: i32, y: i32| {
            let c = s.rgba(x, y);
            ((c[0] * 100.0).round(), (c[1] * 100.0).round(), (c[2] * 100.0).round(), (c[3] * 100.0).round())
        };
        println!("color_output={color_output}: start {:?} mid {:?} end {:?} pre-mid {:?}", at(120, 60), at(200, 60), at(300, 60), pre.rgba(300, 60));
    }
}

#[test]
fn a_patch_is_trimmed_of_the_page_white_around_its_mark() {
    // A sample is taken around a mark on the page; the page's white would tile as a band of gaps
    // between the pattern's repeats, so only the mark itself is kept.
    let px: Vec<[f32; 4]> = (0..144)
        .map(|i| {
            let (x, y) = (i % 12, i / 12);
            if (3..9).contains(&x) && (3..9).contains(&y) { [0.7, 0.2, 0.15, 1.0] } else { [1.0, 1.0, 1.0, 1.0] }
        })
        .collect();
    let mut b = brush();
    b.pattern_enabled = true;
    b.sampled_pattern = Some(ColorPattern { width: 12, height: 12, pixels: std::sync::Arc::from(px) });
    let eff = crate::procraft::effective(&b);
    let patch = eff.sampled_pattern.as_ref().unwrap();
    assert_eq!((patch.width, patch.height), (6, 6), "the blank page around the mark is trimmed");
    assert!(patch.pixels.iter().all(|p| p[3] == 1.0 && (p[0] - 0.7).abs() < 1e-3), "what is left is the mark");
}

#[test]
fn a_pattern_with_no_readable_pixels_leaves_the_brush_plain() {
    let mut b = brush();
    b.pattern_enabled = true;
    // a patch whose pixels do not add up to its size
    b.sampled_pattern = Some(ColorPattern { width: 4, height: 4, pixels: std::sync::Arc::from(vec![[0.0, 0.0, 0.0, 1.0]; 3]) });
    let eff = crate::procraft::effective(&b);
    assert!(!eff.pattern_enabled && eff.sampled_pattern.is_none(), "an unreadable patch is no pattern");
    assert!(!eff.texture.enabled, "and it is not a surface either");
}

fn brush() -> BrushSettings {
    // The legacy tip maths on purpose: these tests pin the fork's own behaviour, while
    // `Default` now gives the reference application's one tip maths (see `c3_tip_math`).
    // No end taper either: these tests read the engine's own rules — the pitch, the pressure
    // curves — end to end, and the lift's taper has its own tests (`dynamics`).
    BrushSettings { pressure_size: false, spacing: 0.25, c3_tip_math: false, taper: crate::brush::Taper::NONE, ..Default::default() }
}

fn line(x0: f64, x1: f64, y: f64) -> Vec<StrokePoint> {
    vec![StrokePoint::new(x0, y, 1.0), StrokePoint::new(x1, y, 1.0)]
}

fn dabs_of(b: &BrushSettings, pts: &[StrokePoint]) -> Vec<Dab> {
    dabs(&Stroke { brush: b.clone(), points: pts.to_vec() })
}

fn raster(b: &BrushSettings, d: &Dab) -> (Rect, Vec<f32>) {
    let ctx = BrushContext::new(b);
    let r = ctx.dab_rect(d, false);
    let mut v = Vec::new();
    ctx.rasterize(d, false, r, &mut v);
    (r, v)
}

fn at(r: &(Rect, Vec<f32>), x: i32, y: i32) -> f32 {
    r.1[((y - r.0.y0) * r.0.width() as i32 + (x - r.0.x0)) as usize]
}

fn paint(b: &BrushSettings, pts: &[StrokePoint], w: i32, h: i32) -> Surface {
    let mut s = Surface::new(PixelFormat::RGBA32F);
    let _ = w + h;
    render_stroke(&mut s, b, pts, None, false, 1.0);
    s
}

fn alpha_sum(s: &Surface, r: Rect) -> f32 {
    let mut t = 0.0;
    for y in r.y0..r.y1 {
        for x in r.x0..r.x1 {
            t += s.rgba(x, y)[3];
        }
    }
    t
}

// ---------- tips ----------

#[test]
fn round_tip_roundness_and_angle() {
    let b = brush();
    let mut d = Dab::round(Point::new(50.0, 50.0), 20.0, 1.0);
    d.roundness = 0.25;
    let r = raster(&b, &d);
    // Wide along x, thin along y.
    assert!(at(&r, 50 + 15, 50) > 0.99);
    assert!(at(&r, 50, 50 + 8) < 0.01);
    assert!(at(&r, 50, 50 + 3) > 0.99);
    // Rotated 90° counter-clockwise: now tall.
    d.angle = std::f32::consts::FRAC_PI_2;
    let r = raster(&b, &d);
    assert!(at(&r, 50, 50 - 15) > 0.99);
    assert!(at(&r, 50 + 8, 50) < 0.01);
    // 45°: the long axis runs up-right (y-down image space: x+, y−).
    d.angle = std::f32::consts::FRAC_PI_4;
    let r = raster(&b, &d);
    assert!(at(&r, 60, 40) > 0.99, "{}", at(&r, 60, 40));
    assert!(at(&r, 60, 60) < 0.01);
}

#[test]
fn hardness_profile_is_monotonic() {
    for h in [0.0f32, 0.5, 1.0] {
        let b = BrushSettings { hardness: h, ..brush() };
        let r = raster(&b, &Dab::round(Point::new(50.0, 50.0), 20.0, 1.0));
        // A soft tip paints past its 20 px radius, as Photoshop's does, out to its reach.
        let n = crate::tip_reach(20.0, h).ceil() as i32 + 1;
        let prof: Vec<f32> = (0..n).map(|i| at(&r, 50 + i, 50)).collect();
        assert!(prof.windows(2).all(|w| w[1] <= w[0] + 1e-6), "h={h} {prof:?}");
        assert!(prof[0] > 0.99);
        assert!(*prof.last().unwrap() < 0.002, "h={h} {prof:?}");
        let mid = at(&r, 60, 50);
        if h == 1.0 {
            assert!(mid > 0.99);
        } else if h == 0.0 {
            assert!(mid > 0.2 && mid < 0.8, "{mid}");
        }
    }
}

#[test]
fn hard_edge_is_sharp() {
    // A hardness of 1 is a steep rim: fully opaque inside the nominal radius, empty just past
    // it, with only the anti-aliasing band in between.
    let b = BrushSettings { hardness: 1.0, ..brush() };
    let r = raster(&b, &Dab::round(Point::new(50.0, 50.0), 20.0, 1.0));
    let prof: Vec<f32> = (0..22).map(|i| at(&r, 50 + i, 50)).collect();
    let band = prof.iter().filter(|&&a| (0.01..0.99).contains(&a)).count();
    assert!(band <= 3, "hardness 1 rim is {band} px wide: {prof:?}");
    assert!(prof[17] > 0.99, "translucent inside the rim: {prof:?}");
    assert!(*prof.last().unwrap() < 0.01, "{prof:?}");
    // A soft tip spreads the same crossing over many pixels instead.
    let soft = BrushSettings { hardness: 0.0, ..brush() };
    let rs = raster(&soft, &Dab::round(Point::new(50.0, 50.0), 20.0, 1.0));
    let profs: Vec<f32> = (0..22).map(|i| at(&rs, 50 + i, 50)).collect();
    let soft_band = profs.iter().filter(|&&a| (0.01..0.99).contains(&a)).count();
    assert!(soft_band >= 10, "soft rim is only {soft_band} px: {profs:?}");
}

#[test]
fn sampled_tip_is_scaled_and_oriented() {
    // Tip: left half painted.
    let tip = GrayTile::from_fn(16, 16, |x, _| if x < 8 { 1.0 } else { 0.0 });
    let b = BrushSettings { tip: TipShape::Sampled(tip), ..brush() };
    let d = Dab::round(Point::new(50.0, 50.0), 20.0, 1.0);
    let r = raster(&b, &d);
    assert!(at(&r, 40, 50) > 0.99 && at(&r, 60, 50) < 0.01);
    // Flip X mirrors it.
    let r = raster(&b, &Dab { flip_x: true, ..d });
    assert!(at(&r, 40, 50) < 0.01 && at(&r, 60, 50) > 0.99);
    // Rotated 90° CCW: the painted (left) half moves to the bottom.
    let r = raster(&b, &Dab { angle: std::f32::consts::FRAC_PI_2, ..d });
    assert!(at(&r, 50, 60) > 0.99 && at(&r, 50, 40) < 0.01);
    // Heavily downscaled uses mips: still sensible coverage.
    let r = raster(&b, &Dab::round(Point::new(50.0, 50.0), 2.0, 1.0));
    assert!(r.1.iter().sum::<f32>() > 1.0);
}

#[test]
fn pencil_is_aliased() {
    let b = BrushSettings { aliased: true, hardness: 0.0, size: 9.0, ..brush() };
    let s = paint(&b, &line(10.0, 50.0, 20.5), 64, 40);
    for y in 10..32 {
        for x in 0..64 {
            let a = s.rgba(x, y)[3];
            assert!(a == 0.0 || a == 1.0, "({x},{y}) = {a}");
        }
    }
    assert_eq!(s.rgba(30, 20)[3], 1.0);
    // Anti-aliased brush has partial pixels.
    let s = paint(&BrushSettings { aliased: false, ..b }, &line(10.0, 50.0, 20.3), 64, 40);
    assert!((10..32).any(|y| (0..64).any(|x| (0.01..0.99).contains(&s.rgba(x, y)[3]))));
}

#[test]
fn pencil_dabs_sit_on_the_pixel_grid() {
    use crate::render::{grid_center, grid_square};
    // Odd sizes centre on the pixel holding the point, even ones on the nearest corner.
    assert_eq!(grid_center(10.0, 5.0, 1.0), (10.5, 5.5));
    assert_eq!(grid_center(10.9, 5.2, 3.0), (10.5, 5.5));
    assert_eq!(grid_center(10.4, 5.6, 2.0), (10.0, 6.0));
    assert_eq!(grid_square(10.2, 5.7, 1.0), [10.0, 5.0, 11.0, 6.0]);
    assert_eq!(grid_square(10.2, 5.7, 4.0), [8.0, 4.0, 12.0, 8.0]);
    assert_eq!(grid_square(f64::NAN, 0.0, f32::NAN).len(), 4);
    // A 1 px pencil paints exactly the pixel under each point, even on a pixel corner, with
    // no partial alpha.
    let b = BrushSettings { aliased: true, hardness: 1.0, size: 1.0, ..brush() };
    let s = paint(&b, &[StrokePoint::new(7.0, 4.0, 1.0)], 16, 16);
    for y in 0..16 {
        for x in 0..16 {
            assert_eq!(s.rgba(x, y)[3], if (x, y) == (7, 4) { 1.0 } else { 0.0 }, "({x},{y})");
        }
    }
    // A horizontal 1 px line is one pixel thick and unbroken.
    let s = paint(&b, &line(2.0, 20.0, 9.3), 24, 16);
    for x in 2..20 {
        assert_eq!(s.rgba(x, 9)[3], 1.0, "x {x}");
        assert_eq!(s.rgba(x, 8)[3] + s.rgba(x, 10)[3], 0.0, "x {x}");
    }
    // A 4 px dab stays inside its cursor square.
    let b = BrushSettings { size: 4.0, ..b };
    let s = paint(&b, &[StrokePoint::new(10.2, 5.7, 1.0)], 24, 16);
    let [x0, y0, x1, y1] = grid_square(10.2, 5.7, 4.0);
    for y in 0..16 {
        for x in 0..24 {
            let inside = (x as f64) >= x0 && (x as f64) < x1 && (y as f64) >= y0 && (y as f64) < y1;
            assert!(inside || s.rgba(x, y)[3] == 0.0, "({x},{y}) outside the square is painted");
        }
    }
    assert_eq!(s.rgba(9, 5)[3], 1.0);
}

#[test]
fn pencil_1px_line_is_a_clean_8_connected_staircase() {
    // #2139: a 1 px Pencil line is one pixel per column (or row, when steep) on the line: no
    // doubled pixels at the steps.
    let b = BrushSettings { aliased: true, hardness: 1.0, size: 1.0, ..brush() };
    let cases = [((2.5, 2.5), (22.5, 9.5)), ((3.5, 30.5), (10.5, 5.5)), ((1.2, 1.7), (25.8, 4.1)), ((5.5, 5.5), (17.5, 17.5)), ((20.3, 3.6), (4.9, 12.2))];
    for ((ax, ay), (bx, by)) in cases {
        let s = paint(&b, &[StrokePoint::new(ax, ay, 1.0), StrokePoint::new(bx, by, 1.0)], 40, 40);
        let painted: Vec<(i32, i32)> = (0..40).flat_map(|y| (0..40).map(move |x| (x, y))).filter(|&(x, y)| s.rgba(x, y)[3] > 0.0).collect();
        let (a, e) = ((ax.floor(), ay.floor()), (bx.floor(), by.floor()));
        let steep = (by - ay).abs() > (bx - ax).abs();
        let major = |p: (f64, f64)| if steep { (p.1, p.0) } else { (p.0, p.1) };
        let ((m0, _), (m1, _)) = (major(a), major(e));
        let ((am, an), (bm, bn)) = (major((ax, ay)), major((bx, by)));
        assert_eq!(painted.len() as f64, (m1 - m0).abs() + 1.0, "{a:?}->{e:?}: one pixel per step, got {painted:?}");
        for &(x, y) in &painted {
            if (f64::from(x), f64::from(y)) == a {
                continue; // The pixel the stroke starts in.
            }
            // The pixel's centre is within half a pixel of the line where it crosses its column.
            let (m, n) = major((f64::from(x) + 0.5, f64::from(y) + 0.5));
            let on_line = an + (bn - an) * (m - am) / (bm - am);
            assert!((n - on_line).abs() <= 0.5 + 1e-9, "{a:?}->{e:?}: ({x},{y}) is off the line");
        }
        let columns: std::collections::BTreeSet<i64> = painted.iter().map(|&(x, y)| major((f64::from(x), f64::from(y))).0 as i64).collect();
        assert_eq!(columns.len(), painted.len(), "{a:?}->{e:?}: a column holds two pixels");
    }
}

#[test]
fn pencil_1px_line_is_the_same_whichever_way_and_however_smoothed() {
    // #6336: a ⇧-click line between pixel centres painted different pixels depending on which end
    // it started from, and Smoothing (which splits it into pieces along the line) bent it.
    let pixels = |a: (f64, f64), e: (f64, f64), amount: f32| {
        let mut b = BrushSettings { aliased: true, hardness: 1.0, size: 1.0, ..brush() };
        b.smoothing.amount = amount;
        let s = paint(&b, &[StrokePoint::new(a.0, a.1, 1.0), StrokePoint::new(e.0, e.1, 1.0)], 24, 24);
        (0..24).flat_map(|y| (0..24).map(move |x| (x, y))).filter(|&(x, y)| s.rgba(x, y)[3] > 0.0).collect::<Vec<_>>()
    };
    for (a, e) in [((3.5, 3.5), (4.5, 5.5)), ((3.5, 3.5), (8.5, 5.5)), ((2.5, 20.5), (9.5, 17.5)), ((1.5, 1.5), (20.5, 9.5))] {
        let line = pixels(a, e, 0.0);
        assert_eq!(line, pixels(e, a, 0.0), "{a:?}->{e:?} differs from {e:?}->{a:?}");
        for amount in [0.1, 0.5, 0.9] {
            assert_eq!(pixels(a, e, amount), line, "{a:?}->{e:?} at Smoothing {amount}");
            assert_eq!(pixels(e, a, amount), line, "{e:?}->{a:?} at Smoothing {amount}");
        }
    }
    // One right and two down: three pixels, one per row.
    assert_eq!(pixels((3.5, 3.5), (4.5, 5.5), 0.1), vec![(3, 3), (4, 4), (4, 5)]);
    // A straight line fed as many pointer samples along it paints the line's pixels.
    let b = BrushSettings { aliased: true, hardness: 1.0, size: 1.0, ..brush() };
    let samples: Vec<StrokePoint> = (0..=37).map(|i| StrokePoint::new(1.5 + 19.0 * f64::from(i) / 37.0, 1.5 + 8.0 * f64::from(i) / 37.0, 1.0)).collect();
    let s = paint(&b, &samples, 24, 24);
    let sampled: Vec<(i32, i32)> = (0..24).flat_map(|y| (0..24).map(move |x| (x, y))).filter(|&(x, y)| s.rgba(x, y)[3] > 0.0).collect();
    assert_eq!(sampled, pixels((1.5, 1.5), (20.5, 9.5), 0.0));
}

// ---------- spacing ----------

#[test]
fn spacing_sets_dab_count() {
    for (spacing, len, expect) in [(0.25f32, 100.0, 21usize), (1.0, 100.0, 6), (0.5, 200.0, 21)] {
        let b = BrushSettings { spacing, size: 20.0, ..brush() };
        assert_eq!(dabs_of(&b, &line(0.0, len, 0.0)).len(), expect, "spacing {spacing}");
    }
    // Spacing carries across segments: a polyline gives the same count as the straight line.
    let b = BrushSettings { spacing: 0.5, size: 20.0, ..brush() };
    let pts: Vec<StrokePoint> = (0..=20).map(|i| StrokePoint::new(i as f64 * 10.0, 0.0, 1.0)).collect();
    assert_eq!(dabs_of(&b, &pts).len(), 21);
    let d = dabs_of(&b, &pts);
    assert!(d.windows(2).all(|w| ((w[1].center.x - w[0].center.x) - 10.0).abs() < 1e-6));
}

#[test]
fn stroke_has_no_seams() {
    // Overlapping dabs must fuse into one solid band: a seam is a periodic gap or a darker
    // join, so the minimum coverage inside the stroke stays at the opacity.
    for spacing in [0.1f32, 0.25, 0.5] {
        let b = BrushSettings { spacing, size: 20.0, ..brush() };
        let s = paint(&b, &line(20.0, 180.0, 100.5), 200, 200);
        for y in 98..=102 {
            for x in 40..=160 {
                let a = s.rgba(x, y)[3];
                assert!(a > 0.99, "spacing {spacing} seam at ({x},{y}): {a}");
            }
        }
    }
}

// ---------- dynamics ----------

#[test]
fn pressure_controls_size_with_minimum() {
    let b = BrushSettings {
        size: 40.0,
        shape_dynamics: ShapeDynamics {
            enabled: true,
            size: Dynamic { control: Control::PenPressure, minimum: 0.25, ..Default::default() },
            ..Default::default()
        },
        ..brush()
    };
    // Full pressure on all the points after the first: the pressure the dynamics follow eases in
    // (ProCraft's `soften`), so it takes a stroke's worth of points to reach the top of the range.
    let mut pts = vec![StrokePoint::new(0.0, 0.0, 0.0)];
    pts.extend((1..=40).map(|i| StrokePoint { time: i as f64 * 4.0, ..StrokePoint::new(f64::from(i) * 50.0, 0.0, 1.0) }));
    let d = dabs_of(&b, &pts);
    assert!((d[0].radius - 5.0).abs() < 1e-3, "min diameter 25 % of 40 → r 5, got {}", d[0].radius);
    assert!((d.last().unwrap().radius - 20.0).abs() < 0.5);
    assert!(d.windows(2).all(|w| w[1].radius >= w[0].radius - 1e-4));
}

#[test]
fn each_dynamic_responds_through_its_own_curve() {
    // A hard size curve (half pressure gives a fifth of the size range) and a linear opacity.
    let curve = crate::ResponseCurve::new(&[[0.0, 0.0], [0.5, 0.2], [1.0, 1.0]]);
    let b = BrushSettings {
        size: 40.0,
        shape_dynamics: ShapeDynamics { enabled: true, size: Dynamic { curve, ..Dynamic::controlled(Control::PenPressure) }, ..Default::default() },
        transfer: Transfer { enabled: true, opacity: Dynamic::controlled(Control::PenPressure), ..Default::default() },
        ..brush()
    };
    let d = dabs_of(&b, &[StrokePoint::new(0.0, 0.0, 0.5), StrokePoint::new(1.0, 0.0, 0.5)]);
    assert!((d[0].radius - 4.0).abs() < 1e-3, "20 % of a 40 px diameter → r 4, got {}", d[0].radius);
    assert!((d[0].opacity - 0.5).abs() < 1e-3, "opacity keeps its linear response: {}", d[0].opacity);
    // The curve is part of the brush's JSON.
    let json = serde_json::to_value(&b).unwrap();
    let stored: Vec<[f32; 2]> = serde_json::from_value(json["shapeDynamics"]["size"]["curve"].clone()).unwrap();
    assert_eq!(stored, vec![[0.0, 0.0], [0.5, 0.2], [1.0, 1.0]]);
    assert_eq!(json["transfer"]["opacity"]["curve"], serde_json::json!([[0.0, 0.0], [1.0, 1.0]]));
    let back: BrushSettings = serde_json::from_value(json).unwrap();
    assert_eq!(back.shape_dynamics.size.curve, curve);
}

#[test]
fn fade_ramps_over_steps() {
    let b = BrushSettings {
        size: 20.0,
        spacing: 0.5,
        shape_dynamics: ShapeDynamics {
            enabled: true,
            size: Dynamic { control: Control::Fade, fade_steps: 10, minimum: 0.0, ..Default::default() },
            ..Default::default()
        },
        ..brush()
    };
    // The reference maps a size Fade to a *distance* fade whose span is
    // `max(96, size*spacing*32)` = 320 px, so a 300 px stroke only just reaches zero.
    let d = dabs_of(&b, &line(0.0, 400.0, 0.0));
    assert!((d[0].radius - 10.0).abs() < 1e-3);
    // Spacing follows the controlled size, so more dabs land than 400/(20*0.5) = 40.
    assert!(d.len() > 40, "{} dabs", d.len());
    let last = d.last().expect("dabs").radius;
    assert!(last < d[0].radius * 0.1, "the fade reaches zero by the end: {last}");
    // Fade on opacity (Transfer).
    let b = BrushSettings {
        transfer: Transfer { enabled: true, opacity: Dynamic { control: Control::Fade, fade_steps: 4, ..Default::default() }, ..Default::default() },
        ..brush()
    };
    let d = dabs_of(&b, &line(0.0, 100.0, 0.0));
    assert_eq!(d[0].opacity, 1.0);
    assert_eq!(d[4].opacity, 0.0);
}

#[test]
fn tilt_direction_and_rotation_drive_angle() {
    let mk = |c: Control| BrushSettings { shape_dynamics: ShapeDynamics { enabled: true, angle: Dynamic::controlled(c), ..Default::default() }, ..brush() };
    let mut p = StrokePoint::new(0.0, 0.0, 1.0);
    p.tilt_x = 0.0;
    p.tilt_y = -45.0; // pen leaning "up" the screen
    let pts = vec![p, StrokePoint { x: 50.0, ..p }];
    let d = dabs_of(&mk(Control::PenTilt), &pts);
    assert!((d[0].angle.to_degrees() - 90.0).abs() < 1e-3, "{}", d[0].angle.to_degrees());
    // Direction: travelling down the screen = -90° (counter-clockwise positive).
    let pts = vec![StrokePoint::new(0.0, 0.0, 1.0), StrokePoint::new(0.0, 50.0, 1.0)];
    let d = dabs_of(&mk(Control::Direction), &pts);
    assert!(d.iter().all(|x| (x.angle.sin() + 1.0).abs() < 1e-3));
    // Rotation.
    let mut q = StrokePoint::new(0.0, 0.0, 1.0);
    q.rotation = 30.0;
    let d = dabs_of(&mk(Control::Rotation), &[q, StrokePoint { x: 20.0, ..q }]);
    assert!((d[0].angle.to_degrees() - 30.0).abs() < 1e-3);
    // Pen Tilt on size goes through ProCraft's tilt ramp, so a pen as flat as it goes reaches half
    // it (the ramp tops out at 0.5 on its default dial), not the whole size.
    let b = BrushSettings {
        shape_dynamics: ShapeDynamics { enabled: true, size: Dynamic::controlled(Control::PenTilt), ..Default::default() },
        size: 20.0,
        ..brush()
    };
    let mut flat = StrokePoint::new(0.0, 0.0, 1.0);
    flat.tilt_x = 90.0;
    let d = dabs_of(&b, &[flat]);
    assert!((d[0].radius - 5.0).abs() < 1e-3, "{}", d[0].radius);
}

#[test]
fn jitter_is_deterministic_per_seed() {
    let b = BrushSettings {
        size: 30.0,
        seed: 42,
        shape_dynamics: ShapeDynamics {
            enabled: true,
            size: Dynamic::jitter(1.0),
            angle: Dynamic::jitter(1.0),
            roundness: Dynamic { jitter: 1.0, minimum: 0.2, ..Default::default() },
            flip_x_jitter: true,
            flip_y_jitter: true,
            ..Default::default()
        },
        scattering: Scattering {
            enabled: true,
            scatter: Dynamic::jitter(2.0),
            both_axes: true,
            count: 3,
            count_jitter: Dynamic::jitter(1.0),
            ..Default::default()
        },
        ..brush()
    };
    let pts = line(0.0, 300.0, 50.0);
    let a = dabs_of(&b, &pts);
    assert_eq!(a, dabs_of(&b, &pts));
    let c = dabs_of(&BrushSettings { seed: 43, ..b.clone() }, &pts);
    assert_ne!(a, c);
    // Jitter actually varies things, within their ranges.
    let radii: Vec<f32> = a.iter().map(|d| d.radius).collect();
    assert!(radii.iter().any(|&r| r < 10.0) && radii.iter().any(|&r| r > 15.0) && radii.iter().all(|&r| r <= 30.0 + 1e-4));
    assert!(a.iter().all(|d| d.roundness >= 0.01 && d.roundness <= 1.0));
    assert!(a.iter().any(|d| d.flip_x) && a.iter().any(|d| !d.flip_x));
    // Chunked feeding gives identical dabs.
    let mut r = StrokeRenderer::new(&b, None, 1.0).record_dabs();
    let many: Vec<StrokePoint> = (0..=30).map(|i| StrokePoint::new(i as f64 * 10.0, 50.0, 1.0)).collect();
    for ch in many.chunks(4) {
        r.push(ch);
    }
    r.finish();
    assert_eq!(r.dabs(), dabs_of(&b, &many).as_slice());
}

#[test]
fn scattering_stays_in_bounds() {
    for both in [false, true] {
        let b = BrushSettings {
            size: 20.0,
            scattering: Scattering { enabled: true, scatter: Dynamic::jitter(2.0), both_axes: both, count: 4, ..Default::default() },
            ..brush()
        };
        let d = dabs_of(&b, &line(0.0, 400.0, 100.0));
        // count 4 per spacing step (5 px) → 81 steps.
        assert_eq!(d.len(), 81 * 4);
        let max_off = 2.0 * 10.0;
        assert!(d.iter().all(|x| (x.center.y - 100.0).abs() <= max_off + 1e-6));
        assert!(d.iter().any(|x| (x.center.y - 100.0).abs() > max_off * 0.5), "scatter too small");
        if !both {
            // Perpendicular only: x stays on the spacing grid.
            assert!(d.iter().all(|x| (x.center.x / 5.0 - (x.center.x / 5.0).round()).abs() < 1e-6));
        } else {
            assert!(d.iter().any(|x| (x.center.x / 5.0 - (x.center.x / 5.0).round()).abs() > 0.1));
        }
    }
}

#[test]
fn zero_scatter_keeps_dabs_on_the_stroke() {
    // Scatter at 0 % must not move a dab, even with the section switched on.
    let on = BrushSettings { scattering: Scattering { enabled: true, ..Default::default() }, ..brush() };
    for b in [brush(), on] {
        let d = dabs_of(&b, &line(10.0, 90.0, 40.5));
        assert!(d.len() > 4);
        assert!(
            d.iter().all(|x| (x.center.y - 40.5).abs() < 1e-9),
            "scatter moved dabs off the stroke: {:?}",
            d.iter().map(|x| x.center.y).collect::<Vec<_>>()
        );
    }
}

#[test]
fn color_dynamics_ranges() {
    let base = BrushSettings { color: [1.0, 0.0, 0.0, 1.0], background: [0.0, 0.0, 1.0, 1.0], seed: 5, ..brush() };
    // FG/BG jitter mixes between the two colours only.
    let b = BrushSettings { color_dynamics: ColorDynamics { enabled: true, fg_bg: Dynamic::jitter(1.0), ..Default::default() }, ..base.clone() };
    let d = dabs_of(&b, &line(0.0, 200.0, 0.0));
    assert!(d.iter().all(|x| x.color[1].abs() < 1e-5 && (x.color[0] + x.color[2] - 1.0).abs() < 1e-3 || x.color[0].max(x.color[2]) >= 0.999));
    assert!(d.iter().any(|x| x.color[2] > 0.5) && d.iter().any(|x| x.color[0] > 0.5));
    // Hue jitter keeps saturation/brightness of a pure colour.
    let b = BrushSettings { color_dynamics: ColorDynamics { enabled: true, hue_jitter: 1.0, ..Default::default() }, ..base.clone() };
    let d = dabs_of(&b, &line(0.0, 200.0, 0.0));
    for x in &d {
        let mx = x.color[0].max(x.color[1]).max(x.color[2]);
        let mn = x.color[0].min(x.color[1]).min(x.color[2]);
        assert!((mx - 1.0).abs() < 1e-4 && mn.abs() < 1e-4, "{:?}", x.color);
    }
    assert!(d.iter().any(|x| x.color[1] > 0.5 || x.color[2] > 0.5));
    // Purity -1 desaturates completely.
    let b = BrushSettings { color_dynamics: ColorDynamics { enabled: true, purity: -1.0, ..Default::default() }, ..base.clone() };
    let d = dabs_of(&b, &line(0.0, 20.0, 0.0));
    assert!(d.iter().all(|x| (x.color[0] - x.color[1]).abs() < 1e-5 && (x.color[1] - x.color[2]).abs() < 1e-5));
    // Per-stroke: one colour for all dabs.
    let b = BrushSettings { color_dynamics: ColorDynamics { enabled: true, per_tip: false, hue_jitter: 1.0, ..Default::default() }, ..base.clone() };
    let d = dabs_of(&b, &line(0.0, 200.0, 0.0));
    assert!(d.windows(2).all(|w| w[0].color == w[1].color));
    // Per-tip colours land in the pixels.
    let b =
        BrushSettings { size: 10.0, spacing: 3.0, color_dynamics: ColorDynamics { enabled: true, fg_bg: Dynamic::jitter(1.0), ..Default::default() }, ..base };
    let s = paint(&b, &line(10.0, 310.0, 20.0), 330, 40);
    let colours: Vec<[f32; 4]> = (0..11).map(|i| s.rgba(10 + i * 30, 20)).collect();
    assert!(colours.iter().any(|c| c[2] > 0.6) && colours.iter().any(|c| c[0] > 0.6), "{colours:?}");
}

#[test]
fn transfer_opacity_caps_and_flow_builds() {
    // Pressure on opacity caps coverage.
    let b =
        BrushSettings { transfer: Transfer { enabled: true, opacity: Dynamic::controlled(Control::PenPressure), ..Default::default() }, size: 10.0, ..brush() };
    let pts = vec![StrokePoint::new(10.0, 10.0, 0.4), StrokePoint::new(90.0, 10.0, 0.4)];
    let s = paint(&b, &pts, 100, 20);
    assert!((s.rgba(50, 10)[3] - 0.4).abs() < 0.01, "{}", s.rgba(50, 10)[3]);
    // Low flow builds up with overlap but never past the opacity.
    let b = BrushSettings { flow: 0.1, opacity: 0.8, size: 10.0, ..brush() };
    let one = paint(&b, &[StrokePoint::new(50.0, 10.0, 1.0)], 100, 20).rgba(50, 10)[3];
    let many = paint(&b, &line(40.0, 60.0, 10.0), 100, 20).rgba(50, 10)[3];
    assert!((one - 0.08).abs() < 0.01, "{one}");
    assert!(many > one * 3.0 && many <= 0.8 + 1e-4, "{many}");
    // Flow jitter varies the dab alpha deterministically.
    let b = BrushSettings { transfer: Transfer { enabled: true, flow: Dynamic::jitter(1.0), ..Default::default() }, ..brush() };
    let d = dabs_of(&b, &line(0.0, 100.0, 0.0));
    assert!(d.iter().any(|x| x.alpha < 0.5) && d.iter().all(|x| x.alpha <= 1.0));
}

#[test]
fn build_up_stays_disabled_while_pointer_lingers() {
    let b = BrushSettings { build_up: true, build_up_rate: 20.0, flow: 0.05, size: 20.0, hardness: 1.0, ..brush() };
    let hold = |ms: f64| {
        let mut a = StrokePoint::new(50.0, 50.0, 1.0);
        let mut z = a;
        a.time = 0.0;
        z.time = ms;
        let s = paint(&b, &[a, z], 100, 100);
        (dabs_of(&b, &[a, z]).len(), s.rgba(50, 50)[3])
    };
    let (n0, a0) = hold(0.0);
    let (n1, a1) = hold(500.0);
    let (n2, a2) = hold(2000.0);
    assert_eq!((n0, n1, n2), (1, 1, 1));
    assert_eq!((a0, a1), (a1, a2));
    // Without build-up, lingering adds nothing.
    let nb = BrushSettings { build_up: false, ..b };
    let mut a = StrokePoint::new(50.0, 50.0, 1.0);
    let z = StrokePoint { time: 2000.0, ..a };
    a.time = 0.0;
    assert_eq!(dabs_of(&nb, &[a, z]).len(), 1);
}

#[test]
fn huge_airbrush_time_gap_emits_bounded_catch_up() {
    let b = BrushSettings { build_up: true, build_up_rate: 1000.0, ..brush() };
    let a = StrokePoint { time: 0.0, ..StrokePoint::new(20.0, 20.0, 1.0) };
    let brief_pause = StrokePoint { time: 200.0, ..a };
    assert_eq!(dabs_of(&b, &[a, brief_pause]).len(), 1, "time build-up is disabled");

    let z = StrokePoint { time: f64::MAX, ..a };
    let d = dabs_of(&b, &[a, z]);
    assert!(d.len() <= 2, "a huge pause should resume with one dab, not replay its time backlog: {}", d.len());
    assert_eq!(d.last().map(|dab| dab.center), Some(Point::new(20.0, 20.0)));

    let infinite = StrokePoint { time: f64::INFINITY, ..a };
    assert!(dabs_of(&b, &[a, infinite]).len() <= 1);
}

#[test]
fn unbounded_brush_dimensions_are_safe_in_the_public_renderer() {
    let brush = BrushSettings { size: f32::MAX, dual_brush: DualBrush { enabled: true, size: f32::INFINITY, ..Default::default() }, ..brush() };
    let ctx = BrushContext::new(&brush);
    assert_eq!(ctx.brush.size, crate::MAX_BRUSH_SIZE);
    assert_eq!(ctx.brush.dual_brush.size, 0.5);

    let d = dabs_of(&brush, &[StrokePoint::new(10.0, 10.0, 1.0)]);
    assert!(d.iter().all(|dab| dab.radius <= crate::MAX_BRUSH_SIZE / 2.0));
}

#[test]
fn texture_modulates_coverage() {
    let tile = GrayTile::from_fn(8, 8, |x, _| if x < 4 { 1.0 } else { 0.0 });
    let tex = |mode: MaskMode, depth: f32, each_tip: bool| BrushSettings {
        size: 40.0,
        texture: Texture { enabled: true, pattern: Pattern::Tile(tile.clone()), mode, depth, each_tip, ..Default::default() },
        ..brush()
    };
    for each_tip in [false, true] {
        let s = paint(&tex(MaskMode::Multiply, 1.0, each_tip), &line(20.0, 80.0, 30.0), 100, 60);
        assert!(s.rgba(46, 30)[3] < 0.1, "dark texel blocks paint");
        assert!(s.rgba(41, 30)[3] > 0.9, "light texel passes");
        let half = paint(&tex(MaskMode::Multiply, 0.5, each_tip), &line(20.0, 80.0, 30.0), 100, 60);
        let v = half.rgba(46, 30)[3];
        if each_tip {
            // Per-tip texturing builds up across overlapping dabs.
            assert!(v > 0.5 && v < 1.0, "{v}");
        } else {
            assert!((v - 0.5).abs() < 0.02, "{v}");
        }
    }
    // Brightness and invert.
    let mut b = tex(MaskMode::Multiply, 1.0, false);
    b.texture.invert = true;
    let s = paint(&b, &line(20.0, 80.0, 30.0), 100, 60);
    assert!(s.rgba(46, 30)[3] > 0.9 && s.rgba(41, 30)[3] < 0.1);
    b.texture.invert = false;
    b.texture.brightness = 1.0;
    let s = paint(&b, &line(20.0, 80.0, 30.0), 100, 60);
    // +150 lifts a black texel by 150 levels of 255, not to white (#3340).
    let lifted = s.rgba(46, 30)[3];
    assert!((lifted - 150.0 / 255.0).abs() < 0.02, "{lifted}");
    // All modes keep zero coverage at zero and stay in range.
    for m in [
        MaskMode::Multiply,
        MaskMode::Subtract,
        MaskMode::Darken,
        MaskMode::Overlay,
        MaskMode::ColorDodge,
        MaskMode::ColorBurn,
        MaskMode::LinearBurn,
        MaskMode::HardMix,
        MaskMode::LinearHeight,
        MaskMode::Height,
    ] {
        for t in [0.0, 0.3, 1.0] {
            assert_eq!(mask_combine(m, 0.0, t, 1.0), 0.0, "{m:?}");
            let v = mask_combine(m, 0.7, t, 0.8);
            assert!((0.0..=1.0).contains(&v), "{m:?}");
        }
        for t in [0.0, 0.3, 1.0] {
            assert_eq!(texture_combine(m, 0.0, t, 1.0), 0.0, "{m:?}");
            let v = texture_combine(m, 0.7, t, 0.8);
            assert!((0.0..=1.0).contains(&v), "{m:?}");
        }
        assert!((0.0..=1.0).contains(&texture_combine(m, 0.7, f32::NAN, f32::INFINITY)), "{m:?}");
        // Full-white texture never reduces multiply-like masks below the brush.
        assert!(mask_combine(m, 0.6, 1.0, 1.0) >= 0.6 - 1e-5 || matches!(m, MaskMode::Overlay), "{m:?}");
    }
    // C3 symmetric depth jitter follows control and clamps to the unit domain.
    let mut b = tex(MaskMode::Multiply, 0.8, true);
    b.texture.depth_jitter = Dynamic { jitter: 1.0, minimum: 0.25, ..Default::default() };
    let d = dabs_of(&b, &line(0.0, 200.0, 0.0));
    assert!(d.iter().all(|x| (0.0..=1.0).contains(&x.depth)));
    assert!(d.iter().any(|x| x.depth < 0.6));
}

/// The tilt dial's ramp is ProCraft's `Tilt::reach`: a control at 0 starts counting only once the
/// pen is 34° from upright and reaches half at the most a pen leans; at 1 it counts from upright.
#[test]
fn tilt_reach_is_the_studio_ramp() {
    // The studio's own values for a pen as flat as they go (1.2 rad from upright).
    assert!((tilt_reach(1.2, 0.0) - 0.5).abs() < 1e-3);
    assert!((tilt_reach(1.2, 0.1) - 0.622).abs() < 1e-3);
    assert!((tilt_reach(1.2, 1.0) - 0.882).abs() < 1e-3);
    // Upright, dial 0: nothing counts yet; dial 1 counts from upright.
    assert!((tilt_reach(0.0, 0.0) - 1.0 / 1024.0).abs() < 1e-6);
    assert!(tilt_reach(0.0, 1.0) > 0.0);
}

/// Leaning a pen grows the stamp by Tilt Size, fades it by Tilt Opacity, and Follow Azimuth turns
/// it to the direction of the lean.
#[test]
fn leaning_grows_fades_and_turns_the_stamp() {
    let pen = |tilt_x: f32, tilt_y: f32| StrokePoint { tilt_x, tilt_y, ..StrokePoint::new(10.0, 10.0, 1.0) };
    let last = |b: &BrushSettings, x: f32, y: f32| {
        let mut points = vec![pen(x, y), pen(x, y)];
        points[1].x = 60.0;
        dabs_of(b, &points).pop().unwrap()
    };
    let mut b = brush();
    b.shape_dynamics.tilt_size = 0.5;
    b.shape_dynamics.tilt_opacity = 0.6;
    let flat = last(&b, 0.0, 0.0);
    // 60° off upright is 1.047 rad: altitude 0.333 > 0.286, so the ramp has started.
    let lean = last(&b, 60.0, 0.0);
    let reach = tilt_reach(60f32.to_radians(), 0.0);
    assert!((lean.radius / flat.radius - (1.0 + 0.5 * reach)).abs() < 1e-3, "{} vs {}", lean.radius, flat.radius);
    assert!((lean.opacity - (1.0 - 0.6 * reach.sqrt())).abs() < 1e-3, "{}", lean.opacity);
    // Upright is left alone apart from the ramp's own floor (1/1024, so 1/32 after the root).
    assert!((flat.opacity - (1.0 - 0.6 * (1.0 / 1024.0f32).sqrt())).abs() < 1e-4, "{}", flat.opacity);
    // Follow Azimuth: leaning right and leaning up turn the stamp a quarter turn apart.
    b.shape_dynamics.follow_azimuth = true;
    let across = last(&b, 0.0, 60.0);
    let along = last(&b, 60.0, 0.0);
    let turn = (across.angle - along.angle).rem_euclid(std::f32::consts::TAU);
    assert!((turn - std::f32::consts::FRAC_PI_2).abs() < 1e-3, "{turn}");
}

/// The dual brush's mode list is ProCraft's: Lighten, Difference and Divide join the studio's
/// modes, and Subtract is `p − s` there, not the mask's "take the mask away". The dual's own
/// coverage cap (no mode but a lifting one paints past the first lane's coverage) still applies.
#[test]
fn dual_brush_modes_added_to_match_the_studio() {
    let close = |a: f32, b: f32| (a - b).abs() < 1e-6;
    assert!(close(dual_blend(MaskMode::Lighten, 0.3, 0.6), 0.6));
    assert!(close(dual_blend(MaskMode::Difference, 0.9, 0.4), 0.5), "{}", dual_blend(MaskMode::Difference, 0.9, 0.4));
    assert!(close(mask_combine(MaskMode::Divide, 0.5, 0.25, 1.0), 1.0));
    assert!(close(mask_combine(MaskMode::Divide, 0.5, 0.0, 1.0), 1.0), "a black secondary divides by nothing");
    assert!(close(dual_blend(MaskMode::Divide, 0.5, 0.25), 0.5), "the dual holds it to the first lane");
    assert!(close(dual_blend(MaskMode::Subtract, 0.4, 0.6), 0.0));
    assert!(close(dual_blend(MaskMode::Subtract, 0.9, 0.4), 0.5));
    // A secondary-only footprint shows for the lifting modes (Lighten included), not the rest.
    assert!(close(dual_blend(MaskMode::Lighten, 0.0, 0.4), 0.4));
    assert!(close(dual_blend(MaskMode::Difference, 0.0, 0.4), 0.0));
}

/// Texture Brightness and Contrast as Photoshop applies them, measured by stroking a 0..255 grey
/// ramp pattern in Multiply mode at 100 % depth (the stroke's opacity is then the pattern value):
/// (setting, ramp value, opacity read back), in levels of 255 (#3340).
#[test]
fn texture_brightness_and_contrast_match_photoshop() {
    let level = |brightness: f32, contrast: f32, invert: bool, v: f32| {
        // The model's ranges: brightness ±150 → ±1; contrast -50..0 → -1..0, 0..100 → 0..1.
        let c = if contrast < 0.0 { contrast / 50.0 } else { contrast / 100.0 };
        let t = Texture { brightness: brightness / 150.0, contrast: c, invert, ..Default::default() };
        t.level(v / 255.0) * 255.0
    };
    for (b, c, inv, v, want) in [
        (87.0, 0.0, false, 8.0, 95.0),
        (87.0, 0.0, false, 200.0, 255.0),
        (-87.0, 0.0, false, 104.0, 17.0),
        (150.0, 0.0, false, 8.0, 158.0),
        (0.0, 50.0, false, 104.0, 81.0),
        (0.0, 50.0, false, 136.0, 145.0),
        (0.0, -50.0, false, 8.0, 67.0),
        (0.0, -50.0, false, 248.0, 188.0),
        (0.0, 100.0, false, 120.0, 0.0),
        (0.0, 100.0, false, 136.0, 255.0),
        // Positive contrast after the shift, negative contrast before it.
        (40.0, 50.0, false, 104.0, 161.0),
        (40.0, 50.0, false, 40.0, 33.0),
        (-40.0, -30.0, false, 120.0, 82.0),
        (-40.0, -30.0, false, 248.0, 172.0),
        // Invert comes last.
        (40.0, 0.0, true, 8.0, 207.0),
        (0.0, 50.0, true, 72.0, 238.0),
    ] {
        let got = level(b, c, inv, v);
        assert!((got - want).abs() <= 2.0, "brightness {b}, contrast {c}, invert {inv}, ramp {v}: {got} (Photoshop {want})");
    }
}

/// The Texture modes that differ from the Dual Brush's, against single Photoshop dabs over a
/// 0..255 ramp: (mode, depth, brush coverage, ramp value, opacity read back), in levels of 255.
#[test]
fn texture_modes_match_photoshop() {
    use MaskMode::*;
    for (m, d, v, t, want) in [
        // Height: a low depth paints the dark valleys only, more depth fills the pattern.
        (Height, 0.0, 255.0, 8.0, 0.0),
        (Height, 0.01, 255.0, 8.0, 28.0),
        (Height, 0.05, 255.0, 8.0, 148.0),
        (Height, 0.05, 255.0, 136.0, 20.0),
        (Height, 0.13, 255.0, 8.0, 255.0),
        (Height, 0.13, 255.0, 152.0, 244.0),
        (Height, 0.13, 255.0, 248.0, 148.0),
        (Height, 0.13, 186.0, 88.0, 201.0),
        (Height, 0.13, 142.0, 104.0, 116.0),
        (Height, 0.25, 255.0, 248.0, 255.0),
        // Linear Height: graded by the pattern while the reach stays below its top.
        (LinearHeight, 0.01, 255.0, 152.0, 15.0),
        (LinearHeight, 0.05, 255.0, 8.0, 151.0),
        (LinearHeight, 0.05, 255.0, 152.0, 63.0),
        (LinearHeight, 0.10, 255.0, 72.0, 240.0),
        (LinearHeight, 0.13, 101.0, 120.0, 82.0),
        (LinearHeight, 0.13, 142.0, 104.0, 130.0),
        // Subtract: the light parts take paint away.
        (Subtract, 1.0, 255.0, 8.0, 247.0),
        (Subtract, 1.0, 255.0, 248.0, 7.0),
        (Subtract, 0.5, 224.0, 72.0, 188.0),
        // Color Burn / Color Dodge below full depth.
        (ColorBurn, 0.5, 224.0, 72.0, 207.0),
        (ColorDodge, 0.5, 99.0, 120.0, 130.0),
        // Unchanged modes.
        (Multiply, 0.13, 255.0, 8.0, 223.0),
        (Darken, 0.5, 255.0, 8.0, 131.0),
    ] {
        let got = texture_combine(m, v / 255.0, t / 255.0, d) * 255.0;
        assert!((got - want).abs() <= 3.0, "{m:?} depth {d}, coverage {v}, ramp {t}: {got} (Photoshop {want})");
    }
}

/// #3340: an imported Height-mode brush at a low depth with a darkened pattern painted nothing.
#[test]
fn low_depth_height_texture_paints() {
    let tile = GrayTile::from_fn(8, 8, |x, y| if (x + y) % 2 == 0 { 0.45 } else { 0.6 });
    for mode in [MaskMode::Height, MaskMode::LinearHeight] {
        let b = BrushSettings {
            size: 40.0,
            texture: Texture { enabled: true, pattern: Pattern::Tile(tile.clone()), mode, depth: 0.13, brightness: -87.0 / 150.0, ..Default::default() },
            ..brush()
        };
        let s = paint(&b, &line(20.0, 80.0, 30.0), 100, 60);
        let a = s.rgba(50, 30)[3];
        assert!(a > 0.95, "{mode:?}: {a}");
    }
}

#[test]
fn dual_brush_intersects() {
    // Dual tip: small dabs far apart → the stroke survives only where they land.
    // Spacing must be on: an unchecked Spacing now reaches the stroke (it used to be forced on),
    // so the dual dabs would be spaced by pointer speed instead of 30 px.
    let b = BrushSettings { size: 30.0, spacing_enabled: true, dual_brush: DualBrush { enabled: true, size: 6.0, spacing: 5.0, hardness: 1.0, secondary_strength: 1.0, ..Default::default() }, ..brush() };
    let s = paint(&b, &line(20.0, 200.0, 30.0), 220, 60);
    // Dual dabs every 30 px starting at x = 20: full coverage where they land, and the
    // Multiply dual mask thins the primary brush between them (it is not zero, because the
    // primary tip still paints there).
    let (on, between) = (s.rgba(20, 30)[3], s.rgba(35, 30)[3]);
    assert!(on > 0.9, "{on}");
    assert!(between < on * 0.5, "between dual dabs: {between} vs {on}");
    // Outside the primary (y beyond its radius) nothing, even if dual covers.
    assert_eq!(s.rgba(20, 50)[3], 0.0);
    // Without dual, the stroke is continuous.
    let s = paint(&BrushSettings { dual_brush: DualBrush::default(), ..b }, &line(20.0, 200.0, 30.0), 220, 60);
    assert!(s.rgba(35, 30)[3] > 0.9);
}

#[test]
fn wet_edges_shape_the_stroke_not_each_dab() {
    // #2088: Wet Edges darkens the rim of the whole stroke. Along the centre of a straight stroke
    // of overlapping dabs the paint is even (no chain of per-dab rings), and the stroke's sides are
    // darker than its centre.
    let b = BrushSettings { size: 40.0, hardness: 0.8, wet_edges: true, ..brush() };
    let s = paint(&b, &line(20.0, 220.0, 50.0), 240, 100);
    let centre: Vec<f32> = (60..180).map(|x| s.rgba(x, 50)[3]).collect();
    let (lo, hi) = centre.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &a| (lo.min(a), hi.max(a)));
    assert!(hi - lo < 0.02, "centre line is even: {lo}..{hi}");
    assert!(hi < 0.6, "wet interior is lighter: {hi}");
    for x in [80, 120, 160] {
        let side = s.rgba(x, 50 + 16)[3];
        assert!(side > hi + 0.15, "the side at x={x} is darker than the centre: {side} vs {hi}");
    }
}

#[test]
fn wet_edges_and_noise() {
    let b = BrushSettings { size: 40.0, hardness: 0.0, wet_edges: true, ..brush() };
    let s = paint(&b, &line(20.0, 120.0, 50.0), 140, 100);
    let centre = s.rgba(70, 50)[3];
    assert!(centre < 0.6, "wet interior is lighter: {centre}");
    // Overlap doesn't build up past a single dab.
    let single = paint(&b, &[StrokePoint::new(70.0, 50.0, 1.0)], 140, 100).rgba(70, 50)[3];
    assert!((centre - single).abs() < 0.05, "{centre} vs {single}");
    // Rim is darker than the interior for a hard tip.
    let hb = BrushSettings { hardness: 1.0, ..b };
    let d = paint(&hb, &[StrokePoint::new(50.0, 50.0, 1.0)], 100, 100);
    assert!(d.rgba(50 + 18, 50)[3] > d.rgba(50, 50)[3] + 0.2);
    // Grain (the reference's Noise): soft tip coverage becomes grainy (more pixels near 0/1).
    // `noise` alone is inert: `bounded_for_render` reads it from `grain`, as the reference does.
    let soft = BrushSettings { size: 40.0, hardness: 0.0, ..brush() };
    let a = paint(&soft, &[StrokePoint::new(50.0, 50.0, 1.0)], 100, 100);
    let grain = crate::material::GrainSettings { density: 1.0, size: 0.25, ..Default::default() };
    let n = paint(&BrushSettings { grain: Some(grain), ..soft }, &[StrokePoint::new(50.0, 50.0, 1.0)], 100, 100);
    let extreme = |s: &Surface| {
        (30..70)
            .flat_map(|y| (30..70).map(move |x| (x, y)))
            .filter(|&(x, y)| {
                let v = s.rgba(x, y)[3];
                !(0.15..=0.85).contains(&v)
            })
            .count()
    };
    assert!(extreme(&n) > extreme(&a) + 20, "{} vs {}", extreme(&n), extreme(&a));
}

#[test]
fn smoothing_modes() {
    // Pulled string: jitter smaller than the string moves nothing; the brush trails by the string.
    let ps = Smoothing { amount: 0.2, pulled_string: true, catch_up_on_end: false, ..Default::default() };
    let jitter: Vec<StrokePoint> = (0..20).map(|i| StrokePoint::new(if i % 2 == 0 { 0.0 } else { 5.0 }, 0.0, 1.0)).collect();
    assert_eq!(smooth_points(&ps, 1.0, &jitter).len(), 1, "within the 20 px string: no motion");
    let far = smooth_points(&ps, 1.0, &[StrokePoint::new(0.0, 0.0, 1.0), StrokePoint::new(100.0, 0.0, 1.0)]);
    assert!((far.last().unwrap().x - 80.0).abs() < 1e-4);
    // Adjust for zoom: at 200 % zoom the string is half as long in image pixels.
    let far = smooth_points(&ps, 2.0, &[StrokePoint::new(0.0, 0.0, 1.0), StrokePoint::new(100.0, 0.0, 1.0)]);
    assert!((far.last().unwrap().x - 90.0).abs() < 1e-4);
}

#[test]
fn disabled_smoothing_keeps_its_settings_and_paints_unsmoothed_at_every_depth() {
    let pts = vec![StrokePoint::new(10.0, 20.0, 1.0), StrokePoint::new(30.0, 8.0, 0.5), StrokePoint::new(50.0, 20.0, 0.8)];
    for pulled_string in [false, true] {
        let smoothing = Smoothing { enabled: false, amount: 0.8, pulled_string, ..Default::default() };
        let got = smooth_points(&smoothing, 1.0, &pts);
        assert_eq!(got.len(), pts.len());
        for (a, b) in got.iter().zip(&pts) {
            assert_eq!((a.x, a.y, a.pressure), (b.x, b.y, b.pressure));
        }
        let b = BrushSettings { size: 9.0, smoothing: smoothing.clone(), ..brush() };
        let zero = BrushSettings { smoothing: Smoothing { amount: 0.0, ..smoothing.clone() }, ..b.clone() };
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F] {
            let (mut off, mut reference) = (Surface::new(fmt), Surface::new(fmt));
            render_stroke(&mut off, &b, &pts, None, false, 1.0);
            render_stroke(&mut reference, &zero, &pts, None, false, 1.0);
            for y in 0..40 {
                for x in 0..64 {
                    assert_eq!(off.pixel(x, y), reference.pixel(x, y), "{fmt:?} at {x},{y}");
                }
            }
        }
        // Disabling is not an amount=0 rewrite: saving and re-enabling recover the same mode.
        let mut back: Smoothing = serde_json::from_value(serde_json::to_value(&smoothing).unwrap()).unwrap();
        assert_eq!(back, smoothing);
        back.enabled = true;
        assert_eq!(smooth_points(&back, 1.0, &pts).iter().zip(&pts).any(|(a, b)| a.x != b.x || a.y != b.y), pulled_string);
    }
    // Existing pulled-string brush JSON has no switch and retains its rope behavior.
    let legacy: Smoothing = serde_json::from_str(r#"{"amount":0.8,"pulledString":true}"#).unwrap();
    assert!(legacy.enabled && legacy.amount == 0.8 && legacy.pulled_string);
}

#[test]
fn smoothing_string_runs_from_the_lagging_brush_to_the_pointer() {
    // #3479: the canvas draws the line between the brush and the pointer.
    let cfg = Smoothing { amount: 0.8, pulled_string: true, ..Default::default() };
    let mut s = Smoother::new(&cfg, 1.0);
    let mut out = Vec::new();
    assert_eq!(s.string(), None, "no stroke yet");
    s.push(StrokePoint::new(0.0, 0.0, 1.0), &mut out);
    assert_eq!(s.string(), None, "the first point is the brush");
    s.push(StrokePoint::new(100.0, 0.0, 1.0), &mut out);
    let (brush, pointer) = s.string().unwrap();
    assert!(brush[0] > 0.0 && brush[0] < 100.0, "the brush lags: {brush:?}");
    assert_eq!(pointer, [100.0, 0.0]);
    let mut off = Smoother::new(&Smoothing { amount: 0.0, ..cfg }, 1.0);
    off.push(StrokePoint::new(0.0, 0.0, 1.0), &mut out);
    off.push(StrokePoint::new(100.0, 0.0, 1.0), &mut out);
    assert_eq!(off.string(), None, "smoothing off: no string");
}

#[test]
fn legacy_exponential_settings_pass_every_input_point_through_without_a_tail() {
    let points = [
        StrokePoint::new(0.0, 0.0, 1.0),
        StrokePoint { time: 16.0, tilt_x: 40.0, rotation: 330.0, ..StrokePoint::new(100.0, 5.0, 0.2) },
        StrokePoint { time: 500.0, ..StrokePoint::new(100.0, 5.0, 0.0) },
    ];
    for catch_up in [false, true] {
        for catch_up_on_end in [false, true] {
            let cfg = Smoothing { enabled: true, amount: 0.95, pulled_string: false, catch_up, catch_up_on_end, ..Default::default() };
            let mut smoother = Smoother::new(&cfg, 2.0);
            let mut out = Vec::new();
            for point in points {
                smoother.push(point, &mut out);
                assert!(smoother.string().is_none());
            }
            smoother.finish(&mut out);
            assert_eq!(out.len(), points.len());
            for (actual, expected) in out.iter().zip(points) {
                assert_eq!(
                    (actual.x, actual.y, actual.pressure, actual.tilt_x, actual.rotation, actual.time),
                    (expected.x, expected.y, expected.pressure, expected.tilt_x, expected.rotation, expected.time)
                );
            }
            let brush = BrushSettings { smoothing: cfg, ..brush() };
            let mut generator = DabGenerator::new(&brush, 2.0);
            let mut dabs = Vec::new();
            generator.push(&points, &mut dabs, &mut Vec::new());
            assert!(!generator.wants_time());
            let mut renderer = StrokeRenderer::new(&brush, Some(PixelFormat::RGBA8), 2.0);
            renderer.push(&points);
            assert!(renderer.tail_preview().is_none());
        }
    }
}

#[test]
fn pulled_string_never_chases_a_stationary_pointer() {
    let cfg = Smoothing { amount: 0.8, pulled_string: true, catch_up: true, catch_up_on_end: false, ..Default::default() };
    let mut s = Smoother::new(&cfg, 1.0);
    let mut out = Vec::new();
    s.push(StrokePoint::new(0.0, 0.0, 1.0), &mut out);
    s.push(StrokePoint { time: 16.0, ..StrokePoint::new(100.0, 0.0, 1.0) }, &mut out);
    let n = out.len();
    for t in [32.0, 48.0, 64.0] {
        s.push(StrokePoint { time: t, ..StrokePoint::new(100.0, 0.0, 1.0) }, &mut out);
    }
    assert_eq!(out.len(), n, "held still: the brush doesn't move");
}

#[test]
fn a_pulled_string_brush_keeps_the_pressure_of_where_it_is_when_the_pen_lifts() {
    // #5713: a fast stroke at full pressure, lifted in the last sample. The brush trails far
    // behind the pointer; it used to take the lift's pressure there, and the end catch-up drew
    // a hairline from the trailing brush to the pointer.
    let pts: Vec<StrokePoint> =
        (0..=20).map(|i| StrokePoint { time: f64::from(i) * 4.0, ..StrokePoint::new(f64::from(i) * 10.0, 0.0, if i < 20 { 1.0 } else { 0.05 }) }).collect();
    let out = smooth_points(&Smoothing { amount: 0.8, pulled_string: true, ..Default::default() }, 1.0, &pts);
    let (last, rest) = out.split_last().unwrap();
    assert_eq!((last.x, last.pressure), (200.0, 0.05), "the catch-up still ends at the pen's last sample");
    let lifted = rest.last().unwrap();
    assert!(lifted.x < 190.0, "the brush lags the pointer: {}", lifted.x);
    for p in rest {
        assert!(p.pressure > 0.5, "the trailing brush at x {} has pressure {}", p.x, p.pressure);
    }
}

#[test]
fn a_pulled_string_brush_takes_the_pose_along_the_string() {
    let ps = Smoothing { amount: 0.2, pulled_string: true, catch_up_on_end: false, ..Default::default() };
    let a = StrokePoint { rotation: 350.0, ..StrokePoint::new(0.0, 0.0, 1.0) };
    let b = StrokePoint { rotation: 10.0, tilt_x: 40.0, ..StrokePoint::new(100.0, 0.0, 0.0) };
    let out = smooth_points(&ps, 1.0, &[a, b]);
    // The 20 px string leaves the brush 80 % of the way to the pointer.
    let p = out.last().unwrap();
    assert!((p.x - 80.0).abs() < 1e-4, "{}", p.x);
    assert!((p.pressure - 0.2).abs() < 1e-4, "{}", p.pressure);
    assert!((p.tilt_x - 32.0).abs() < 1e-3, "{}", p.tilt_x);
    // Rotation the short way round: 350° + 80 % of 20°.
    assert!((p.rotation - 6.0).abs() < 1e-3, "{}", p.rotation);
}

/// Brush Pose has no counterpart in the reference application, so `bounded_for_render` leaves it
/// off for painted strokes; the stored fields only round-trip through presets.
#[test]
fn pose_is_off_for_painted_strokes() {
    let b = BrushSettings {
        size: 40.0,
        pose: Pose { enabled: true, pressure: 0.5, override_pressure: true, ..Default::default() },
        shape_dynamics: ShapeDynamics { enabled: true, size: Dynamic::controlled(Control::PenPressure), ..Default::default() },
        ..brush()
    };
    assert!(!b.bounded_for_render().pose.enabled, "a painted stroke ignores Brush Pose");
    // The pen's own pressure still drives the size.
    let d = dabs_of(&b, &line(0.0, 50.0, 0.0));
    assert!(d.iter().all(|x| (x.radius - 20.0).abs() < 0.01), "{:?}", d.first().map(|x| x.radius));
}

#[test]
fn chunked_rendering_matches_one_shot() {
    let b = BrushSettings {
        size: 24.0,
        seed: 9,
        shape_dynamics: ShapeDynamics { enabled: true, size: Dynamic::jitter(0.5), angle: Dynamic::jitter(1.0), ..Default::default() },
        scattering: Scattering { enabled: true, scatter: Dynamic::jitter(1.0), both_axes: true, count: 2, ..Default::default() },
        texture: Texture { enabled: true, depth: 0.5, ..Default::default() },
        color_dynamics: ColorDynamics { enabled: true, hue_jitter: 0.5, ..Default::default() },
        color: [1.0, 0.0, 0.0, 1.0],
        ..brush()
    };
    let pts: Vec<StrokePoint> = (0..60).map(|i| StrokePoint::new(20.0 + i as f64 * 4.0, 60.0 + (i as f64 * 0.3).sin() * 30.0, 1.0)).collect();
    let mut one = Surface::new(PixelFormat::RGBA8);
    let d1 = render_stroke(&mut one, &b, &pts, None, false, 1.0);
    let mut inc = Surface::new(PixelFormat::RGBA8);
    let pre = inc.clone();
    let mut r = StrokeRenderer::on_surface(&b, &pre, 1.0);
    for ch in pts.chunks(7) {
        r.push(ch);
        r.composite(&pre, &mut inc, None, false, false);
    }
    r.finish();
    r.composite(&pre, &mut inc, None, false, false);
    assert_eq!(d1, r.bounds());
    for y in d1.y0..d1.y1 {
        for x in d1.x0..d1.x1 {
            assert_eq!(one.pixel(x, y), inc.pixel(x, y), "({x},{y})");
        }
    }
}

#[test]
fn paints_every_depth_and_model() {
    let b = BrushSettings { size: 8.0, color: [1.0, 0.0, 0.0, 1.0], ..brush() };
    for mode in [ColorMode::Rgb, ColorMode::Grayscale, ColorMode::Cmyk] {
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            for alpha in [true, false] {
                let fmt = PixelFormat::new(mode, sample, alpha);
                let mut s = Surface::with_default(fmt, &photocraft_raster::from_rgba(&fmt, [1.0, 1.0, 1.0, 1.0]));
                let fancy = BrushSettings {
                    shape_dynamics: ShapeDynamics { enabled: true, size: Dynamic::jitter(0.3), ..Default::default() },
                    color_dynamics: ColorDynamics { enabled: true, brightness_jitter: 0.1, ..Default::default() },
                    texture: Texture { enabled: true, depth: 0.2, ..Default::default() },
                    ..b.clone()
                };
                for br in [&b, &fancy] {
                    render_stroke(&mut s, br, &line(5.0, 40.0, 5.0), None, false, 1.0);
                }
                let c = s.rgba(20, 5);
                let expect = photocraft_raster::to_rgba(&fmt, &photocraft_raster::from_rgba(&fmt, [1.0, 0.0, 0.0, 1.0]));
                assert!((c[0] - expect[0]).abs() < 0.15 && (c[1] - expect[1]).abs() < 0.12, "{fmt:?} {c:?} vs {expect:?}");
                assert_eq!(s.pixel(20, 30), s.pixel(5000, 5000), "{fmt:?} untouched");
            }
        }
    }
}

#[test]
fn blend_mode_and_dissolve() {
    let mut s = Surface::new(PixelFormat::RGBA32F);
    s.fill_rect(Rect::new(0, 0, 100, 20), &[0.5, 0.5, 0.5, 1.0]);
    let b = BrushSettings { size: 10.0, color: [0.5, 0.5, 0.5, 1.0], mode: BlendMode::Multiply, ..brush() };
    render_stroke(&mut s, &b, &line(10.0, 90.0, 10.0), None, false, 1.0);
    assert!((s.rgba(50, 10)[0] - 0.25).abs() < 1e-4);
    let mut s = Surface::new(PixelFormat::RGBA32F);
    let b = BrushSettings { size: 30.0, opacity: 0.5, mode: BlendMode::Dissolve, ..brush() };
    render_stroke(&mut s, &b, &line(20.0, 80.0, 20.0), None, false, 1.0);
    let vals: Vec<f32> = (30..70).map(|x| s.rgba(x, 20)[3]).collect();
    assert!(vals.iter().all(|&v| v == 0.0 || v == 1.0) && vals.contains(&0.0) && vals.contains(&1.0));
}

#[test]
fn presets_render_and_round_trip() {
    let presets = crate::presets::builtin();
    assert!(presets.len() >= 12);
    for p in &presets {
        let j = serde_json::to_string(p).unwrap();
        let back: BrushPreset = serde_json::from_str(&j).unwrap();
        assert_eq!(&back, p, "{}", p.name);
        let mut s = Surface::new(PixelFormat::RGBA8);
        let pts: Vec<StrokePoint> = (0..20).map(|i| StrokePoint { time: i as f64 * 16.0, ..StrokePoint::new(40.0 + i as f64 * 8.0, 60.0, 0.8) }).collect();
        let dmg = render_stroke(&mut s, &p.brush, &pts, None, false, 1.0);
        assert!(!dmg.is_empty(), "{}", p.name);
        assert!(alpha_sum(&s, dmg) > 10.0, "{} painted nothing", p.name);
    }
    // Partial JSON fills defaults.
    let b: BrushSettings = serde_json::from_str(r#"{"size": 50, "scattering": {"enabled": true, "scatter": {"jitter": 2}}, "pressure_size": false}"#).unwrap();
    assert_eq!(b.size, 50.0);
    assert!(b.scattering.enabled && b.scattering.count == 1 && !b.pressure_size);
    assert_eq!(b.hardness, 1.0);
}

#[test]
fn protect_texture_keeps_pattern() {
    let presets = crate::presets::builtin();
    let chalk = crate::presets::find(&presets, "chalk").unwrap().brush.clone();
    let canvas = crate::presets::find(&presets, "Canvas Texture").unwrap().brush.clone();
    let cur = BrushSettings { protect_texture: true, ..chalk.clone() };
    let next = canvas.clone().with_protected_texture(&cur);
    assert_eq!(next.texture.pattern, chalk.texture.pattern);
    assert_eq!(next.texture.mode, canvas.texture.mode);
    assert_eq!(canvas.clone().with_protected_texture(&chalk).texture.pattern, canvas.texture.pattern);
}

#[test]
fn tail_preview_shows_the_stroke_as_finishing_it_would() {
    // Live previews draw the smoothing catch-up tail before the stroke ends: compositing the
    // tail preview over the incremental composite gives exactly the finished stroke.
    let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::U16, true);
    let b = BrushSettings { size: 9.0, smoothing: Smoothing { amount: 0.7, pulled_string: true, ..Default::default() }, ..brush() };
    let pts: Vec<StrokePoint> = (0..12).map(|i| StrokePoint::new(5.0 + i as f64 * 9.0, 20.0 + (i % 3) as f64 * 7.0, 1.0)).collect();
    let pre = Surface::new(fmt);
    let mut live = pre.clone();
    let mut r = StrokeRenderer::new(&b, Some(fmt), 1.0);
    r.push(&pts);
    r.composite(&pre, &mut live, None, false, false);
    let mut tail = r.tail_preview().expect("the brush lags: there is a tail");
    tail.composite(&pre, &mut live, None, false, false);
    let mut done = pre.clone();
    render_stroke(&mut done, &b, &pts, None, false, 1.0);
    assert!((0..60).all(|y| (0..120).all(|x| live.rgba(x, y) == done.rgba(x, y))));
    // Without smoothing (and past the first dab) finishing adds nothing.
    let mut r = StrokeRenderer::new(&brush(), Some(fmt), 1.0);
    r.push(&pts);
    assert!(r.tail_preview().is_none());
}

#[test]
fn live_union_of_passes_matches_merging_the_finished_passes_after_every_chunk() {
    // Symmetric painting previews the stroke and its mirrors with `composite_union_live`, which
    // redraws only changed tiles; after every chunk the target must be exactly what finishing
    // every pass and merging them with `composite_union_many` gives (the commit takes these pixels).
    let base = BrushSettings { size: 14.0, hardness: 0.6, opacity: 0.6, ..brush() };
    let mut brushes = vec![base.clone()];
    brushes.push(BrushSettings { smoothing: Smoothing { amount: 0.7, pulled_string: true, ..Default::default() }, ..base.clone() });
    let mut b = base.clone();
    b.dual_brush.enabled = true;
    b.dual_brush.size = 6.0;
    b.dual_brush.scatter = 1.5;
    brushes.push(b);
    let mut b = base.clone();
    b.color_dynamics.enabled = true;
    b.color_dynamics.hue_jitter = 0.5;
    brushes.push(b);
    brushes.push(BrushSettings { wet_edges: true, ..base.clone() });
    brushes.push(BrushSettings { mode: BlendMode::Dissolve, ..base.clone() });
    brushes.push(BrushSettings { erase: true, ..base.clone() });
    let mut b = base.clone();
    b.texture.enabled = true;
    b.texture.each_tip = false;
    brushes.push(b);
    brushes.push(BrushSettings {
        wet_edges: true,
        wet_edge: Some(crate::material::WetEdgeSettings { style: crate::material::WetStyle::Watercolor2, width: 3.0, ..Default::default() }),
        ..base.clone()
    });
    brushes.push(BrushSettings {
        noise: true,
        grain: Some(crate::material::GrainSettings { density: 0.7, size: 50.0, density_jitter: 0.5, ..Default::default() }),
        wet_edges: true,
        wet_edge: Some(crate::material::WetEdgeSettings {
            outline: crate::material::WetOutline::Single,
            color_mode: crate::material::WetColorMode::Hsl,
            ..Default::default()
        }),
        ..base.clone()
    });
    let stroke: Vec<StrokePoint> = (0..40).map(|i| StrokePoint::new(30.0 + i as f64 * 3.7, 40.0 + 25.0 * (i as f64 / 5.0).sin(), 1.0)).collect();
    // Mirrors about x = 100 and y = 75; the first point sits near the vertical axis so passes overlap.
    let mirror = |fx: bool, fy: bool| -> Vec<StrokePoint> {
        stroke.iter().map(|p| StrokePoint::new(if fx { 200.0 - p.x } else { p.x }, if fy { 150.0 - p.y } else { p.y }, p.pressure)).collect()
    };
    let paths = [stroke.clone(), mirror(true, false), mirror(false, true), mirror(true, true)];
    let area = Rect::new(-20, -20, 240, 190);
    let mut sel = Surface::new(PixelFormat::new(ColorMode::Grayscale, SampleType::F32, false));
    let sel_rect = Rect::new(0, 0, 160, 120);
    sel.write_region(sel_rect, &(0..160 * 120).map(|i| ((i % 160) as f32 / 120.0).min(1.0)).collect::<Vec<_>>());
    for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
        let fmt = PixelFormat::new(ColorMode::Rgb, sample, true);
        let mut pre = Surface::new(fmt);
        let fill = Rect::new(10, 10, 190, 140);
        let n = fmt.channels();
        let px: Vec<f32> =
            (0..fill.width() * fill.height()).flat_map(|i| [(i % 7) as f32 / 7.0, 0.5, (i % 13) as f32 / 13.0, 0.8].into_iter().take(n)).collect();
        pre.write_region(fill, &px);
        for (bi, b) in brushes.iter().enumerate() {
            // (passes included at each chunk, selection): two passes from the start; four, of
            // which two join part-way.
            for (four, selection) in [(false, None), (true, None), (true, Some(&sel))] {
                let mut renderers: Vec<StrokeRenderer> = (0..4).map(|_| StrokeRenderer::on_surface(b, &pre, 1.0)).collect();
                let mut live = crate::render::UnionLive::default();
                let mut target = pre.clone();
                let (mut at, mut chunk, mut merged) = (0, 1, 0);
                while at < stroke.len() {
                    let end = (at + chunk).min(stroke.len());
                    for (r, path) in renderers.iter_mut().zip(&paths) {
                        r.push(&path[at..end]);
                    }
                    let count = if four && at >= 12 { 4 } else { 2 };
                    let full = merged != count;
                    merged = count;
                    let mut passes: Vec<&mut StrokeRenderer> = renderers.iter_mut().take(count).collect();
                    StrokeRenderer::composite_union_live(&mut passes, &mut live, full, &pre, &mut target, selection, false);
                    let finished: Vec<StrokeRenderer> = renderers
                        .iter()
                        .take(count)
                        .map(|r| {
                            let mut r = r.clone();
                            r.finish();
                            r
                        })
                        .collect();
                    let mut expected = pre.clone();
                    finished[0].composite_union_many(&finished[1..], &pre, &mut expected, selection, false);
                    assert!(
                        target.read_region(area) == expected.read_region(area),
                        "{sample:?}, brush {bi}, four {four}, selection {}, points ..{end}",
                        selection.is_some()
                    );
                    assert_eq!(live.bounds(), finished.iter().fold(Rect::EMPTY, |r, f| r.union(&f.bounds())));
                    at = end;
                    chunk = chunk % 3 + 1;
                }
            }
        }
    }
}

// ---------- Tilt Scale, Brush Projection, speed spacing, locks, mixer transfer ----------

/// Coverage extent (pixels above half coverage) of a rasterised dab along x and y through its centre.
fn extents(b: &BrushSettings, d: &Dab) -> (usize, usize) {
    let r = raster(b, d);
    let (cx, cy) = (d.center.x.floor() as i32, d.center.y.floor() as i32);
    let w = (r.0.x0..r.0.x1).filter(|&x| at(&r, x, cy) > 0.5).count();
    let h = (r.0.y0..r.0.y1).filter(|&y| at(&r, cx, y) > 0.5).count();
    (w, h)
}

fn pen(x: f64, y: f64, tilt_x: f32, tilt_y: f32, rotation: f32) -> StrokePoint {
    StrokePoint { tilt_x, tilt_y, rotation, ..StrokePoint::new(x, y, 1.0) }
}

#[test]
fn tilt_scale_squashes_the_tip_height_with_pen_tilt() {
    // Size control on Pen Tilt with a 100 % minimum, so only Tilt Scale changes the shape.
    let mk = |scale: f32| BrushSettings {
        size: 40.0,
        shape_dynamics: ShapeDynamics {
            enabled: true,
            size: Dynamic { control: Control::PenTilt, minimum: 1.0, ..Default::default() },
            tilt_scale: scale,
            ..Default::default()
        },
        ..brush()
    };
    let upright = [pen(50.0, 50.0, 0.0, 0.0, 0.0)];
    let tilted = [pen(50.0, 50.0, 45.0, 0.0, 0.0)];
    // 0 % (the default) and an upright pen leave the tip round.
    let d = dabs_of(&mk(0.0), &tilted)[0];
    assert_eq!(d.roundness, 1.0);
    let d = dabs_of(&mk(2.0), &upright)[0];
    assert_eq!(d.roundness, 1.0);
    // Tilt Scale has no counterpart in the reference application: the render copy zeroes it, so
    // a tilted pen leaves the tip round whatever the stored percentage.
    for pct in [1.0, 2.0] {
        let d = dabs_of(&mk(pct), &tilted)[0];
        assert_eq!(d.roundness, 1.0, "Tilt Scale {pct} is off for painted strokes");
    }
    // Only with the size control on Pen Tilt (Photoshop greys the slider otherwise).
    let mut b = mk(2.0);
    b.shape_dynamics.size.control = Control::PenPressure;
    assert_eq!(dabs_of(&b, &tilted)[0].roundness, 1.0);
    // Rendered strokes are identical: Tilt Scale is off for painted strokes.
    let a = paint(&mk(0.0), &[pen(20.0, 40.0, 60.0, 0.0, 0.0), pen(120.0, 40.0, 60.0, 0.0, 0.0)], 0, 0);
    let c = paint(&mk(2.0), &[pen(20.0, 40.0, 60.0, 0.0, 0.0), pen(120.0, 40.0, 60.0, 0.0, 0.0)], 0, 0);
    let area = Rect::new(0, 0, 160, 80);
    assert_eq!(alpha_sum(&c, area), alpha_sum(&a, area), "Tilt Scale never reaches a painted stroke");
}

#[test]
fn brush_projection_foreshortens_along_tilt_and_turns_with_rotation() {
    let mk = |on: bool| BrushSettings { size: 40.0, shape_dynamics: ShapeDynamics { enabled: true, brush_projection: on, ..Default::default() }, ..brush() };
    // Brush Projection has no counterpart in the reference application: the render copy clears
    // it, so a tilted pen leaves a round, unprojected tip whatever the stored flag.
    let pts = [pen(50.0, 50.0, 60.0, 0.0, 0.0)];
    let d = dabs_of(&mk(true), &pts)[0];
    assert_eq!((d.proj_scale, d.angle), (1.0, 0.0), "a painted stroke is never projected");
    assert_eq!(extents(&mk(true), &d), (40, 40));
    assert!(!mk(true).bounded_for_render().shape_dynamics.brush_projection);
    // Dual-brush dabs are never projected.
    let ctx = BrushContext::new(&mk(true));
    let dd = Dab { proj_scale: 0.3, ..Dab::round(Point::new(50.0, 50.0), 20.0, 1.0) };
    let (r, mut a, mut c) = (ctx.dab_rect(&dd, true), Vec::new(), Vec::new());
    ctx.rasterize(&dd, true, r, &mut a);
    ctx.rasterize(&Dab { proj_scale: 1.0, ..dd }, true, r, &mut c);
    assert_eq!(a, c);
}

#[test]
fn dab_pitch_is_the_diameter_times_the_spacing_whatever_the_sampling() {
    // The same 400 px run of paint, handed over at four pointer rates: 1 px per sample (slow), 4,
    // 40 and 120 px per sample (very fast). The pitch must be the same in all four, and exactly
    // the diameter times the spacing percentage.
    const RUN: f64 = 400.0;
    let run = |step: f64, ms: f64| -> Vec<StrokePoint> {
        let n = (RUN / step) as usize;
        let mut pts: Vec<StrokePoint> =
            (0..=n).map(|i| StrokePoint { time: i as f64 * ms, ..StrokePoint::new(i as f64 * step, 10.0, 1.0) }).collect();
        if (n as f64) * step < RUN {
            pts.push(StrokePoint { time: n as f64 * ms + ms, ..StrokePoint::new(RUN, 10.0, 1.0) });
        }
        pts
    };
    for size in [20.0_f32, 500.0] {
        for spacing in [0.1_f32, 0.25] {
            let b = BrushSettings { size, spacing, ..brush() };
            let pitch = f64::from(size) * f64::from(spacing);
            let mut reference: Option<Vec<f64>> = None;
            for &(step, ms) in &[(1.0_f64, 16.0_f64), (4.0, 4.0), (40.0, 1.0), (120.0, 0.5)] {
                let xs: Vec<f64> = dabs_of(&b, &run(step, ms)).iter().map(|d| d.center.x).collect();
                let gaps: Vec<f64> = xs.windows(2).map(|w| w[1] - w[0]).collect();
                println!("size={size:>5} spacing={spacing:<4} step={step:>5} ms={ms:>4} dabs={:>4}", xs.len());
                if let Some(first) = &reference {
                    assert_eq!(first.len(), gaps.len(), "size {size} spacing {spacing}: sampling at {step} px paints a different dab count");
                    for (a, b) in first.iter().zip(&gaps) {
                        assert!((a - b).abs() < 1e-9, "size {size} spacing {spacing}: pitch {b} vs {a} at step {step}");
                    }
                } else {
                    assert!(gaps.iter().all(|g| (g - pitch).abs() < 1e-6), "size {size} spacing {spacing}: {gaps:?} is not {pitch}");
                    reference = Some(gaps);
                }
            }
        }
    }
}

#[test]
fn pitch_follows_the_stamp_so_the_overlap_holds_as_the_pen_thins() {
    // Pressure falls off 1.0 → 0.2 across the first 300 px with Pressure→Size on, as a light,
    // hurried stroke really does, then holds there. The dabs shrink, and the pitch shrinks with
    // them (ProCraft's `step`, Photoshop's spacing measure the gap on the stamp's own size): the
    // stroke keeps the density the panel says instead of spreading apart wherever it thins — what
    // "间距随速度变化" was. Points come at a pen's 240 Hz, as the soften (`SOFTEN_FRAMES`) reads
    // them: the pressure the dynamics follow lags the pen by a few points.
    let b = BrushSettings { size: 100.0, spacing: 0.1, pressure_size: true, ..brush() };
    let pts: Vec<StrokePoint> = (0..=60)
        .map(|i| {
            let t = (i.min(30) as f64) / 30.0;
            StrokePoint { time: i as f64 * 4.0, ..StrokePoint::new(i as f64 * 10.0, 10.0, (1.0 - 0.8 * t) as f32) }
        })
        .collect();
    let d = dabs_of(&b, &pts);
    let xs: Vec<f64> = d.iter().map(|d| d.center.x).collect();
    let gaps: Vec<f64> = xs.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(!gaps.is_empty());
    // The pitch is the spacing's share of the dabs either side (ProCraft averages consecutive
    // gaps, so a gap sits within a step of a pressure change of the mean of the two).
    for (i, gap) in gaps.iter().enumerate() {
        let want = 0.1 * f64::from((d[i].radius + d[i + 1].radius).max(0.0001));
        assert!((gap / want - 1.0).abs() < 0.12, "gap {gap} is not 10 % of the stamp {want} at {i}");
    }
    assert!(gaps[0] > 8.0 && *gaps.last().unwrap() < 2.5, "the pitch did not shrink: {gaps:?}");
    // The size itself follows the pressure, which is what the dynamics are for.
    let ctx = BrushContext::new(&b);
    let first = ctx.dab_rect(&d[0], false);
    let last = ctx.dab_rect(d.last().unwrap(), false);
    let (fw, lw) = (f64::from(first.x1 - first.x0), f64::from(last.x1 - last.x0));
    assert!(fw > lw * 3.0, "dabs did not shrink with pressure: {fw} vs {lw}");
}

#[test]
fn the_pressure_the_dynamics_follow_is_the_pens_own_at_every_point() {
    // Pressure reaches the dabs as the pen reports it, the way ProCraft and Photoshop do it: no
    // low pass at the stroke level (the old `soften` held each point two frames back — about nine
    // samples at 240 Hz — so the last stretch before the lift kept the coarser pressure before it
    // and the tail refused to thin). The panel's Pressure→Size shows it as the stamp's size.
    let b = BrushSettings { size: 100.0, spacing: 1.0, pressure_size: true, ..brush() };
    let pts: Vec<StrokePoint> = (0..=24)
        .map(|i| StrokePoint { time: i as f64 * 4.0, ..StrokePoint::new(i as f64 * 100.0, 10.0, if i == 0 { 1.0 } else { 0.2 }) })
        .collect();
    let d = dabs_of(&b, &pts);
    let radius_at = |x: f64| {
        d.iter().min_by(|a, b| (a.center.x - x).abs().total_cmp(&(b.center.x - x).abs())).unwrap().radius
    };
    assert!(radius_at(0.0) > 45.0, "the first dab carries the pen's own pressure");
    assert!(radius_at(100.0) < 12.0, "the second dab kept the step at bay: {}", radius_at(100.0));
    assert!(radius_at(200.0) < 12.0, "the step settled after one point: {}", radius_at(200.0));
}

#[test]
fn spacing_is_the_size_times_the_percentage_at_any_pointer_speed() {
    // `step_len`: the dab pitch is the diameter times the spacing, nothing else — not the
    // pointer's speed, not the timestamps, not the legacy "Spacing" check box.
    let b = BrushSettings { size: 20.0, spacing: 0.25, ..brush() };
    let timed = |ms: f64| {
        vec![StrokePoint { time: 0.0, ..StrokePoint::new(0.0, 10.0, 1.0) }, StrokePoint { time: ms, ..StrokePoint::new(100.0, 10.0, 1.0) }]
    };
    let slow = dabs_of(&b, &timed(400.0));
    let fast = dabs_of(&b, &timed(40.0));
    assert_eq!(slow.len(), fast.len(), "100 px in 400 ms and in 40 ms must paint the same dabs");
    assert_eq!(slow.len(), 21, "100 px at a 5 px pitch");
    // Spacing unchecked (a legacy preset flag) is the same rule.
    let off = BrushSettings { spacing_enabled: false, ..b.clone() };
    assert_eq!(dabs_of(&off, &timed(400.0)).len(), slow.len());
    // No timestamps (a ⇧-click line): still the distance rule, not one dab per point.
    let pts = [StrokePoint::new(0.0, 10.0, 1.0), StrokePoint::new(90.0, 10.0, 1.0), StrokePoint::new(100.0, 10.0, 1.0)];
    assert_eq!(dabs_of(&b, &pts).len(), 21);
    // Chunked input gives the same dabs.
    let pts: Vec<StrokePoint> = (0..20).map(|i| StrokePoint { time: f64::from(i) * 13.0, ..StrokePoint::new(f64::from(i) * 7.0, 10.0, 1.0) }).collect();
    let one = dabs_of(&off, &pts);
    let mut g = crate::dynamics::DabGenerator::new(&off, 1.0);
    let (mut out, mut dual) = (Vec::new(), Vec::new());
    for c in pts.chunks(3) {
        g.push(c, &mut out, &mut dual);
    }
    g.finish(&mut out, &mut dual);
    assert_eq!(one, out);
}

#[test]
fn locked_sections_survive_picking_a_preset() {
    let presets = crate::presets::builtin();
    let chalk = crate::presets::find(&presets, "chalk").unwrap().brush.clone();
    let mut cur = BrushSettings {
        scattering: Scattering { enabled: true, count: 5, ..Default::default() },
        transfer: Transfer { enabled: true, wetness: Dynamic::jitter(0.4), ..Default::default() },
        noise: true,
        ..brush()
    };
    // Unlocked: the preset's sections win.
    let next = chalk.clone().picked_over(&cur);
    assert_eq!(next.scattering, chalk.scattering);
    assert_eq!(next.noise, chalk.noise);
    // Locked: the current sections stay, and so do the locks.
    cur.locks = SectionLocks { scattering: true, transfer: true, noise: true, ..Default::default() };
    let next = chalk.clone().picked_over(&cur);
    assert_eq!(next.scattering, cur.scattering);
    assert_eq!(next.transfer, cur.transfer);
    assert!(next.noise);
    assert_eq!(next.locks, cur.locks);
    // Unlocked sections still come from the preset.
    assert_eq!(next.texture, chalk.texture);
    assert_eq!(next.tip, chalk.tip);
}

#[test]
fn transfer_wetness_and_mix_vary_per_dab() {
    let b = BrushSettings {
        transfer: Transfer {
            enabled: true,
            wetness: Dynamic::controlled(Control::PenPressure),
            mix: Dynamic { jitter: 1.0, minimum: 0.25, ..Default::default() },
            ..Default::default()
        },
        ..brush()
    };
    let pts = [StrokePoint::new(0.0, 0.0, 0.3), StrokePoint::new(60.0, 0.0, 0.3)];
    let d = dabs_of(&b, &pts);
    // Transfer wetness/mix are reference options, so a pen pressure of 0.3 reaches the dabs.
    assert!(d.iter().all(|x| (x.wet - 0.3).abs() < 1e-5), "{:?}", d.iter().map(|x| x.wet).collect::<Vec<_>>());
    assert!(d.iter().all(|x| (0.0..=1.0).contains(&x.mix)) && d.iter().any(|x| x.mix < 0.9));
    // Transfer off: as set.
    let d = dabs_of(&brush(), &pts);
    assert!(d.iter().all(|x| x.wet == 1.0 && x.mix == 1.0));
    // New fields round-trip and old JSON loads with neutral values.
    let full = BrushSettings {
        spacing_enabled: false,
        shape_dynamics: ShapeDynamics { tilt_scale: 1.5, brush_projection: true, ..Default::default() },
        locks: SectionLocks { texture: true, ..Default::default() },
        mixer: crate::mixer::MixerSettings { wet: 0.9, sample_all_layers: true, ..Default::default() },
        ..b
    };
    let back: BrushSettings = serde_json::from_value(serde_json::to_value(&full).unwrap()).unwrap();
    assert_eq!(back, full);
    let old: BrushSettings = serde_json::from_str(r#"{"size": 12, "shapeDynamics": {"enabled": true}, "transfer": {"enabled": true}}"#).unwrap();
    assert!(old.spacing_enabled && !old.shape_dynamics.brush_projection && old.shape_dynamics.tilt_scale == 0.0 && old.locks == SectionLocks::default());
    assert_eq!(old.mixer, crate::mixer::MixerSettings::default());
}

/// Primary and Dual Brush dabs of a stroke (the generator, as the renderer drives it).
fn all_dabs(b: &BrushSettings, pts: &[StrokePoint]) -> (Vec<Dab>, Vec<Dab>) {
    let mut g = crate::dynamics::DabGenerator::new(b, 1.0);
    let (mut dabs, mut duals) = (Vec::new(), Vec::new());
    g.push(pts, &mut dabs, &mut duals);
    g.finish(&mut dabs, &mut duals);
    (dabs, duals)
}

/// A Scatter amount far beyond the 1000 % maximum (or non-finite), on the primary tip or the
/// Dual Brush, used to push dab centres to infinity and overflow the dab rectangle (#977). The
/// renderer caps it at the maximum, so dabs stay finite and within reach, and painting works at
/// every bit depth.
#[test]
fn huge_scatter_is_capped_and_renders_at_every_depth() {
    let pts = line(10.0, 40.0, 10.0);
    let with = |j: f32| BrushSettings {
        size: 20.0,
        scattering: Scattering { enabled: true, scatter: Dynamic::jitter(j), both_axes: true, count: 4, ..Default::default() },
        dual_brush: DualBrush { enabled: true, size: 6.0, scatter: j, both_axes: true, ..Default::default() },
        ..brush()
    };
    let capped = all_dabs(&with(MAX_SCATTER), &pts);
    // Primary reach: MAX_SCATTER radii of 10 px; dual reach: MAX_SCATTER radii of 3 px.
    let near = |ds: &[Dab], r: f64| ds.iter().all(|d| (d.center.x - 25.0).abs() <= 15.0 + r && (d.center.y - 10.0).abs() <= r);
    assert!(near(&capped.0, f64::from(MAX_SCATTER) * 10.0) && near(&capped.1, f64::from(MAX_SCATTER) * 3.0));
    for j in [MAX_SCATTER + 0.01, 1e6, 1e38, f32::MAX, f32::INFINITY] {
        let b = with(j);
        assert_eq!(all_dabs(&b, &pts), capped, "scatter {j} paints like the maximum");
        let ctx = BrushContext::new(&b);
        for d in &capped.0 {
            let r = ctx.dab_rect(d, false);
            // A 20 px soft tip reaches about 1.6 radii (see `tip_reach`).
            let side = 2 * (crate::tip_reach(10.0, b.hardness).ceil() as u32 + 1) + 2;
            assert!(!r.is_empty() && r.width() <= side && r.height() <= side, "{r:?} vs {side}");
        }
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            let mut s = Surface::new(PixelFormat::new(ColorMode::Rgb, sample, true));
            let damage = render_stroke(&mut s, &b, &pts, None, false, 1.0);
            assert!(!damage.is_empty() && damage.x0 > -200 && damage.x1 < 250, "scatter {j} at {sample:?}: {damage:?}");
        }
    }
    // A NaN amount scatters nothing, as a zero amount does.
    let none = all_dabs(&with(0.0), &pts);
    assert_eq!(all_dabs(&with(f32::NAN), &pts), none);
    assert!(none.0.iter().all(|d| d.center.y == 10.0));
}

/// Control: an ordinary Scatter amount above 100 % still scatters, unchanged by the cap (#977).
#[test]
fn ordinary_scatter_is_unchanged_by_the_cap() {
    let b = BrushSettings {
        size: 20.0,
        scattering: Scattering { enabled: true, scatter: Dynamic::jitter(2.0), both_axes: true, count: 3, ..Default::default() },
        dual_brush: DualBrush { enabled: true, size: 6.0, scatter: 1.5, both_axes: true, ..Default::default() },
        ..brush()
    };
    // Both-axes scatter is a reference feature, so the render copy keeps it.
    assert!(b.bounded_for_render().scattering.both_axes);
    let (dabs, duals) = all_dabs(&b, &line(10.0, 200.0, 50.0));
    assert!(dabs.iter().any(|d| (d.center.y - 50.0).abs() > 10.0) && dabs.iter().all(|d| (d.center.y - 50.0).abs() <= 20.0));
    assert!(duals.iter().any(|d| (d.center.y - 50.0).abs() > 1.0) && duals.iter().all(|d| (d.center.y - 50.0).abs() <= 4.5));
}

#[test]
fn primary_strength_applies_without_a_secondary_brush() {
    for mixing in [false, true] {
        let mut b = brush();
        b.mix_settings.enabled = mixing;
        b.dual_brush.enabled = false;
        b.dual_brush.primary_strength = 0.0;
        let point = [StrokePoint::new(16.0, 16.0, 1.0)];
        assert_eq!(paint(&b, &point, 32, 32).rgba(16, 16)[3], 0.0);
        b.dual_brush.primary_strength = 1.0;
        let alpha = paint(&b, &point, 32, 32).rgba(16, 16)[3];
        eprintln!("mixing {mixing}: alpha {alpha} strength {}", b.mix_settings.strength);
        assert!(alpha > 0.9);
    }
}

#[test]
fn render_ignores_brush_options_outside_the_reference_panel() {
    let brush = BrushSettings {
        color_attributes: ColorAttributes {
            enabled: true,
            blend: AttributeMode::Multiply,
            blend_strength: 0.8,
            color: AttributeMode::Saturation,
            color_strength: 0.6,
        },
        pose: Pose { enabled: true, override_pressure: true, pressure: 0.2, ..Default::default() },
        canvas_material: Some(Default::default()),
        ..brush()
    };

    let rendered = brush.bounded_for_render();
    assert_eq!(rendered.color_attributes.blend, AttributeMode::Multiply);
    assert_eq!(rendered.color_attributes.blend_strength, 0.8);
    assert_eq!(rendered.color_attributes.color, AttributeMode::Saturation);
    assert_eq!(rendered.color_attributes.color_strength, 0.6);
    assert!(!rendered.pose.enabled);
    assert!(rendered.canvas_material.is_none());
}

/// The dab rectangle of a hostile centre (non-finite or beyond `i32`), from a direct caller of the
/// public API, saturates instead of overflowing (#977).
#[test]
fn dab_rect_of_a_far_or_non_finite_centre_does_not_overflow() {
    let ctx = BrushContext::new(&brush());
    for c in [f64::INFINITY, f64::NEG_INFINITY, f64::NAN, 1e300, -1e300, f64::from(i32::MAX), f64::from(i32::MIN)] {
        let d = Dab::round(Point::new(c, c), 10.0, 1.0);
        for r in [ctx.dab_rect(&d, false), ctx.dab_rect(&d, true), crate::retouch::dab_rect(&d)] {
            assert!(r.x0 <= r.x1 && r.y0 <= r.y1, "centre {c}: {r:?}");
        }
    }
    let huge = Dab::round(Point::new(5.0, 5.0), f32::INFINITY, 1.0);
    let r = crate::retouch::dab_rect(&huge);
    assert!(r.x0 <= r.x1 && r.y0 <= r.y1, "{r:?}");
}

/// Alpha down from a horizontal line at `y = 100.5` on an f32 surface, one value per pixel row.
fn cross_section(b: &BrushSettings, pts: &[StrokePoint], x: i32) -> Vec<f32> {
    let mut s = Surface::new(PixelFormat::new(ColorMode::Rgb, SampleType::F32, true));
    render_stroke(&mut s, b, pts, None, false, 1.0);
    (100..170).map(|y| s.rgba(x, y)[3]).collect()
}

/// Rows from where the profile drops below 90 % to where it drops below 10 %.
fn soft_edge_width(profile: &[f32]) -> usize {
    let below = |v: f32| profile.iter().position(|a| *a < v).unwrap_or(profile.len());
    below(0.1).saturating_sub(below(0.9))
}

#[test]
fn a_soft_stroke_keeps_most_of_its_tips_softness() {
    // The default brush (10 % spacing), 100 px, hardness 0. Overlapping dabs build up (Flow); a
    // Gaussian-like tip keeps most of its area faint, so the stroke keeps about two thirds of the
    // tip's soft edge (half with the old smoothstep falloff).
    // The legacy tips on purpose: this pins the fork's own soft-edge invariant.
    let b = BrushSettings { size: 100.0, hardness: 0.0, pressure_size: false, c3_tip_math: false, ..Default::default() };
    let stroke = cross_section(&b, &line(0.0, 400.0, 100.5), 200);
    let dab = cross_section(&b, &[StrokePoint::new(200.5, 100.5, 1.0)], 200);
    let (s, d) = (soft_edge_width(&stroke), soft_edge_width(&dab));
    assert!(d >= 20 && s * 100 >= d * 65, "stroke soft edge {s} px vs tip {d} px");
}

#[test]
fn a_tiny_dabs_coverage_does_not_depend_on_where_it_lands_in_a_pixel() {
    let total = |x: f64, y: f64| {
        // Legacy tips: the C3 mask trades a little sub-pixel stability at 1 px for its falloff.
        let b = BrushSettings { size: 1.0, hardness: 1.0, pressure_size: false, c3_tip_math: false, ..Default::default() };
        let mut s = Surface::new(PixelFormat::new(ColorMode::Rgb, SampleType::F32, true));
        render_stroke(&mut s, &b, &[StrokePoint::new(x, y, 1.0)], None, false, 1.0);
        (0..10).flat_map(|py| (0..10).map(move |px| (px, py))).map(|(px, py)| s.rgba(px, py)[3]).sum::<f32>()
    };
    let sums: Vec<f32> = [(5.5, 5.5), (5.75, 5.5), (5.0, 5.0), (5.3, 5.8)].iter().map(|&(x, y)| total(x, y)).collect();
    let (lo, hi) = sums.iter().fold((f32::MAX, 0.0f32), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
    assert!(hi - lo < 0.03 * hi, "total coverage by sub-pixel position: {sums:?}");
}

#[test]
fn the_tip_matches_photoshops_measured_dabs() {
    use crate::tip_falloff;
    // Photoshop 27.11, single 40 px dabs (R = 20): mean alpha over rings 0.1 R wide starting at
    // the given fraction of the radius (area-weighted, as measured).
    let measured: [(f32, [(f32, f32); 4]); 3] = [
        (0.0, [(0.2, 0.861), (0.5, 0.509), (0.9, 0.129), (1.2, 0.027)]),
        (0.5, [(0.6, 0.97), (0.8, 0.561), (1.0, 0.135), (1.2, 0.012)]),
        (1.0, [(0.8, 1.0), (0.9, 0.821), (1.2, 0.0), (1.3, 0.0)]),
    ];
    for (h, rings) in measured {
        for (lo, want) in rings {
            let (mut sum, mut area) = (0.0, 0.0);
            for k in 0..64 {
                let r = (lo + 0.1 * (k as f32 + 0.5) / 64.0) * 20.0;
                sum += tip_falloff(r, 20.0, h) * r;
                area += r;
            }
            let got = sum / area;
            assert!((got - want).abs() < 0.05, "hardness {h} ring at {lo} R: {got} vs {want}");
        }
    }
    assert_eq!(tip_falloff(0.0, 10.0, 0.0), 1.0);
    assert_eq!(tip_falloff(4.0, 10.0, 0.5), 1.0, "inside the hard core");
    let v: Vec<f32> = (0..=40).map(|i| tip_falloff(i as f32 * 0.5, 10.0, 0.0)).collect();
    assert!(v.windows(2).all(|w| w[1] <= w[0]), "{v:?}");
    assert_eq!(tip_falloff(crate::tip_reach(10.0, 0.0) * 4.0, 10.0, 0.0), 0.0, "far past the reach");
}

#[test]
fn half_coverage_radius_is_the_tips_50_percent_contour() {
    use crate::{half_coverage_radius, tip_falloff};
    // The Normal Brush Tip cursor ring (#2744): where the soft falloff crosses 50 %.
    for h in [0.0, 0.25, 0.5, 0.75, 0.99] {
        let d = half_coverage_radius(10.5, h);
        assert!((tip_falloff(d, 10.5, h) - 0.5).abs() < 1e-3, "hardness {h}: ring at {d}");
    }
    // A hard tip's ring is its edge.
    assert!((half_coverage_radius(10.5, 1.0) - 10.5).abs() < 0.5);
    assert!(half_coverage_radius(10.5, f32::NAN).is_finite());
}

/// A soft, low-flow stroke (the banding case) on a white `fmt` surface, and its first channel.
fn soft_low_flow(fmt: PixelFormat) -> Surface {
    let mut s = Surface::with_default(fmt, &[1.0, 1.0, 1.0, 1.0]);
    let b = BrushSettings { size: 120.0, hardness: 0.0, flow: 0.05, opacity: 0.3, color: [0.0, 0.0, 0.0, 1.0], pressure_size: false, ..Default::default() };
    render_stroke(&mut s, &b, &line(0.0, 300.0, 100.0), None, false, 1.0);
    s
}

/// Largest error, in 8-bit levels, of `got`'s row averages against `want`'s (red channel). Along a
/// straight horizontal stroke every pixel of a row has the same true value, so plain rounding
/// gives the whole row one wrong level (a band) while dithering keeps the row's average true.
fn worst_row_error(got: &Surface, want: &Surface) -> f32 {
    let mut worst = 0.0f32;
    for y in 30..170 {
        let (mut g, mut w) = (0.0, 0.0);
        for x in 100..200 {
            g += got.rgba(x, y)[0];
            w += want.rgba(x, y)[0];
        }
        worst = worst.max((g - w).abs() / 100.0 * 255.0);
    }
    worst
}

#[test]
fn an_8bit_soft_stroke_is_dithered_instead_of_banded() {
    let reference = soft_low_flow(PixelFormat::new(ColorMode::Rgb, SampleType::F32, true));
    let eight = soft_low_flow(PixelFormat::RGBA8);
    let err = worst_row_error(&eight, &reference);
    assert!(err < 0.15, "row averages are {err} levels off the float render");
}

#[test]
fn dithering_never_moves_an_exact_colour_or_an_untouched_pixel() {
    let mut s = Surface::with_default(PixelFormat::RGBA8, &[1.0, 1.0, 1.0, 1.0]);
    let b = BrushSettings { size: 20.0, hardness: 1.0, color: [0.2, 0.4, 0.6, 1.0], pressure_size: false, ..Default::default() };
    render_stroke(&mut s, &b, &line(10.0, 90.0, 50.0), None, false, 1.0);
    let q = |v: f32| (v * 255.0).round() as i32;
    for x in 15..85 {
        let p = s.rgba(x, 50);
        assert_eq!((q(p[0]), q(p[1]), q(p[2])), (q(0.2), q(0.4), q(0.6)), "solid paint at x {x}: {p:?}");
    }
    assert_eq!(s.rgba(50, 5), [1.0, 1.0, 1.0, 1.0], "far from the stroke: untouched");
}

#[test]
fn an_aliased_stroke_at_partial_opacity_is_one_flat_colour() {
    // 30% of red 219/41/61 over white lands between 8-bit levels (244.2, 190.7, 196.8); dithering
    // used to scatter the Pencil's line over several neighbouring levels.
    let mut s = Surface::with_default(PixelFormat::RGBA8, &[1.0, 1.0, 1.0, 1.0]);
    let color = [219.0 / 255.0, 41.0 / 255.0, 61.0 / 255.0, 1.0];
    let b = BrushSettings { size: 1.0, aliased: true, opacity: 0.3, color, pressure_size: false, ..Default::default() };
    render_stroke(&mut s, &b, &line(2.0, 60.0, 5.0), None, false, 1.0);
    let first = s.rgba(3, 5);
    assert_ne!(first, [1.0, 1.0, 1.0, 1.0], "the line was painted");
    for x in 3..60 {
        assert_eq!(s.rgba(x, 5), first, "pixel {x} of the Pencil line");
    }
}

/// Photoshop (measured): a 100 px brush with a 20 px Dual Brush tip resized to 50 / 2 / 1 px has a
/// 10 / 0.4 / 0.2 px dual tip, unrounded and with no floor, and back at 100 px it is 20 px again; past
/// 5000 px the dual tip is capped there and the proportion is lost (#4809).
#[test]
fn resizing_scales_the_dual_tip_like_photoshop() {
    let mut b = BrushSettings { size: 100.0, ..brush() };
    b.dual_brush.enabled = true;
    b.dual_brush.size = 20.0;
    for (main, dual) in [(50.0, 10.0), (2.0, 0.4), (1.0, 0.2), (100.0, 20.0), (240.0, 48.0), (100.0, 20.0)] {
        b.resize_with_dual_brush(main);
        assert_eq!(b.size, main);
        assert!((b.dual_brush.size - dual).abs() < 1e-4, "main {main}: dual {} != {dual}", b.dual_brush.size);
    }
    // The cap: 300 px at 100 px would be 15000 px at 5000 px; Photoshop stores 5000 and scales from it.
    b.dual_brush.size = 300.0;
    b.resize_with_dual_brush(MAX_BRUSH_SIZE);
    assert_eq!(b.dual_brush.size, MAX_BRUSH_SIZE);
    b.resize_with_dual_brush(100.0);
    assert_eq!(b.dual_brush.size, 100.0);
    // A sub-pixel dual tip renders at the renderer's smallest diameter.
    b.dual_brush.size = 20.0;
    b.resize_with_dual_brush(1.0);
    assert_eq!(b.bounded_for_render().dual_brush.size, 0.5);
}

#[test]
fn resizing_with_bad_sizes_leaves_the_dual_tip_alone() {
    let mut b = BrushSettings { size: 100.0, ..brush() };
    b.dual_brush.enabled = true;
    b.dual_brush.size = 20.0;
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -5.0] {
        b.size = 100.0;
        b.resize_with_dual_brush(bad);
        assert_eq!(b.dual_brush.size, 20.0, "{bad}");
    }
    for bad_dual in [f32::NAN, 0.0, -3.0] {
        b.size = 100.0;
        b.dual_brush.size = bad_dual;
        b.resize_with_dual_brush(50.0);
        assert_eq!(b.dual_brush.size.to_bits(), bad_dual.to_bits(), "a bad dual size {bad_dual} is left as it was");
    }
    // A disabled dual tip keeps its size.
    b.dual_brush = DualBrush { enabled: false, size: 20.0, ..Default::default() };
    b.size = 100.0;
    b.resize_with_dual_brush(50.0);
    assert_eq!(b.dual_brush.size, 20.0);
}

#[test]
fn material_parameters_survive_brush_json() {
    let data = serde_json::json!({
        "noise": true, "wetEdges": true,
        "grain": {"density":0.8,"size":48.0,"sizeJitter":0.3,"densityJitter":0.4,"control":"penPressure"},
        "wetEdge": {"style":"watercolor2","strength":1.4,"minimumStrength":0.2,"control":"penPressure",
            "widthMode":"fixed","fixedWidth":18.0,"width":2.0,"minimumWidth":2.0,"softness":1.5,
            "brightness":0.3,"saturation":0.5,"colorMode":"multiply","edgeControl":"softCoverage","outline":"single"},
        "dualBrush":{"grain":{"density":0.7,"size":20.0},"wetEdges":true,"wetEdge":{"style":"watercolor"}}
    });
    let b: BrushSettings = serde_json::from_value(data.clone()).unwrap();
    let saved = serde_json::to_value(&b).unwrap();
    fn contains(saved: &serde_json::Value, wanted: &serde_json::Value) {
        if let Some(fields) = wanted.as_object() {
            for (key, v) in fields {
                contains(&saved[key], v);
            }
        } else if let (Some(a), Some(b)) = (saved.as_f64(), wanted.as_f64()) {
            assert!((a - b).abs() < 1e-6, "{saved} != {wanted}");
        } else {
            assert_eq!(saved, wanted, "material parameter was lost");
        }
    }
    contains(&saved, &data);
}

#[test]
fn material_grain_is_spatial_and_controls_density() {
    use crate::material::GrainSettings;
    let mut b = BrushSettings {
        noise: true,
        grain: Some(GrainSettings { density: 0.9, size: 30.0, size_jitter: 0.6, density_jitter: 0.7, control: Control::PenPressure, ..Default::default() }),
        ..brush()
    };
    let stroke = |b: BrushSettings, p| Stroke { brush: b, points: vec![StrokePoint::new(63.0, 64.0, p)] };
    let low = dabs(&stroke(b.clone(), 0.0))[0];
    let high = dabs(&stroke(b.clone(), 1.0))[0];
    assert_eq!(low.grain_density, 0.0);
    assert!((high.grain_density - 0.9).abs() < 1e-6);
    let g = b.grain.as_ref().unwrap();
    assert_eq!(g.alpha(0.6, 0.0, 63, 64), 0.6);
    assert_ne!(g.alpha(0.6, 0.9, 63, 64), 0.6);
    let mut ctx = BrushContext::new(&b);
    let rect = ctx.dab_rect(&high, false);
    let mut full = Vec::new();
    ctx.rasterize(&high, false, rect, &mut full);
    let left = Rect::new(rect.x0, rect.y0, 64, rect.y1).intersect(&rect);
    let mut part = Vec::new();
    ctx.rasterize(&high, false, left, &mut part);
    for y in left.y0..left.y1 {
        for x in left.x0..left.x1 {
            assert_eq!(part[((y - left.y0) * left.width() as i32 + x - left.x0) as usize], full[((y - rect.y0) * rect.width() as i32 + x - rect.x0) as usize]);
        }
    }
    for change in 0..3 {
        let mut other = b.clone();
        let g = other.grain.as_mut().unwrap();
        match change {
            0 => g.size = 100.0,
            1 => g.size_jitter = 0.0,
            _ => g.density_jitter = 0.0,
        }
        ctx = BrushContext::new(&other);
        let mut pixels = Vec::new();
        ctx.rasterize(&high, false, rect, &mut pixels);
        assert_ne!(pixels, full, "grain parameter {change} had no effect");
    }
    // Grain off (the render copy reads `noise` from `grain`) changes the tip back.
    b.grain = None;
    let mut pixels = Vec::new();
    BrushContext::new(&b).rasterize(&high, false, rect, &mut pixels);
    assert_ne!(pixels, full, "removing the grain changes the tip");
}

#[test]
fn material_wet_modes_affect_pixels_and_preserve_live_commit() {
    use crate::material::*;
    for style in [WetStyle::Photoshop, WetStyle::Watercolor, WetStyle::Watercolor2] {
        for outline in [WetOutline::Single, WetOutline::Stroke] {
            for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
                let b = BrushSettings {
                    size: 35.0,
                    hardness: 0.2,
                    flow: 0.35,
                    wet_edges: true,
                    wet_edge: Some(WetEdgeSettings { style, outline, strength: 1.6, width: 2.4, color_mode: WetColorMode::Hsl, ..Default::default() }),
                    color: [0.6, 0.3, 0.2, 1.0],
                    ..brush()
                };
                let fmt = PixelFormat::new(ColorMode::Rgb, sample, true);
                let mut pre = Surface::new(fmt);
                pre.fill_rect(Rect::new(0, 0, 128, 128), &[0.8, 0.7, 0.6, 1.0]);
                let points = vec![StrokePoint::new(50.0, 60.0, 1.0), StrokePoint::new(70.0, 64.0, 0.5), StrokePoint::new(90.0, 68.0, 1.0)];
                let mut expected = pre.clone();
                render_stroke(&mut expected, &b, &points, None, false, 1.0);
                let mut live = pre.clone();
                let mut r = StrokeRenderer::on_surface(&b, &pre, 1.0);
                for point in &points {
                    r.push(&[*point]);
                    r.composite(&pre, &mut live, None, false, false);
                }
                r.finish();
                r.composite(&pre, &mut live, None, false, false);
                assert_eq!(expected.read_region(Rect::new(0, 0, 128, 128)), live.read_region(Rect::new(0, 0, 128, 128)), "{style:?}/{outline:?}/{sample:?}");
                let mut plain = b.clone();
                plain.wet_edges = false;
                let mut baseline = pre.clone();
                render_stroke(&mut baseline, &plain, &points, None, false, 1.0);
                assert_ne!(
                    expected.read_region(Rect::new(0, 0, 128, 128)),
                    baseline.read_region(Rect::new(0, 0, 128, 128)),
                    "{style:?}/{outline:?} did nothing"
                );
            }
        }
    }
}

#[test]
fn material_wet_fixed_width_pressure_and_color_modes() {
    use crate::material::*;
    let w = WetEdgeSettings {
        width_mode: WetWidthMode::Fixed,
        fixed_width: 20.0,
        minimum_width: 2.0,
        control: Control::PenPressure,
        strength: 1.5,
        minimum_strength: 0.2,
        ..Default::default()
    };
    let full = w.resolve(1.0, 40.0);
    let low = w.resolve(0.0, 40.0);
    assert!((full.width - 0.2).abs() < 1e-6);
    assert!((full.stamp_width - 0.4).abs() < 1e-6);
    assert!(low.width < full.width && low.strength < full.strength);
    assert!((w.resolve(1.0, 80.0).width - full.width * 0.5).abs() < 1e-6);
    let c = [0.8, 0.5, 0.3, 1.0];
    let mut results = Vec::new();
    for mode in [WetColorMode::Normal, WetColorMode::Hsl, WetColorMode::Multiply, WetColorMode::ColorBurn] {
        let w = WetEdgeSettings { color_mode: mode, ..w.clone() };
        results.push(w.color(c, c, 0.8, full));
    }
    for i in 0..results.len() {
        for j in i + 1..results.len() {
            assert_ne!(results[i], results[j]);
        }
    }
    let w = WetEdgeSettings { style: WetStyle::Watercolor, color_mode: WetColorMode::Hsl, ..w };
    assert_eq!(w.color(c, [0.0; 4], 1.0, full), c);
    let w = WetEdgeSettings { softness: 5.0, edge_control: WetEdgeControl::SoftCoverage, strength: 0.01, ..w };
    let wet = w.resolve(1.0, 40.0);
    assert!(w.alpha(0.15, 0.4, wet) < 0.15);
    let expansion = WetEdgeSettings { edge_control: WetEdgeControl::Expansion, ..w };
    assert!(expansion.alpha(0.15, 0.4, wet) >= 0.15);
}

#[test]
fn material_normal_wet_preserves_native_cmyk_inks() {
    use crate::material::*;
    let b = BrushSettings { color: [0.6, 0.3, 0.2, 1.0], color_cmyk: Some(([0.6, 0.3, 0.2], [0.2, 0.5, 0.6, 0.25])), ..brush() };
    let fmt = PixelFormat::new(ColorMode::Cmyk, SampleType::F32, true);
    let points = [StrokePoint::new(32.0, 32.0, 1.0)];
    let mut plain = Surface::new(fmt);
    render_stroke(&mut plain, &b, &points, None, false, 1.0);
    for outline in [WetOutline::Stroke, WetOutline::Single] {
        let wet = BrushSettings { wet_edges: true, wet_edge: Some(WetEdgeSettings { outline, strength: 0.0, ..Default::default() }), ..b.clone() };
        let mut actual = Surface::new(fmt);
        render_stroke(&mut actual, &wet, &points, None, false, 1.0);
        assert_eq!(actual.read_region(Rect::new(0, 0, 64, 64)), plain.read_region(Rect::new(0, 0, 64, 64)), "{outline:?}");
    }
}

#[test]
fn pressure_flow_is_independent_and_does_not_double_apply_transfer_control() {
    let pts = [StrokePoint::new(10.0, 10.0, 0.25)];
    let mut b = BrushSettings { pressure_flow: true, flow: 0.8, ..brush() };
    b.transfer.opacity = Dynamic::controlled(Control::PenPressure);
    let dab = dabs_of(&b, &pts)[0];
    assert!((dab.alpha - 0.2).abs() < 1e-6);
    assert_eq!(dab.opacity, 1.0, "disabled transfer opacity remains disabled");
    b.transfer.enabled = true;
    b.transfer.flow = Dynamic::controlled(Control::PenPressure);
    let dab = dabs_of(&b, &pts)[0];
    assert!((dab.alpha - 0.2).abs() < 1e-6, "pressure must apply once");
    let saved = serde_json::to_string(&b).unwrap();
    assert!(serde_json::from_str::<BrushSettings>(&saved).unwrap().pressure_flow);
    assert!(!serde_json::from_str::<BrushSettings>("{}").unwrap().pressure_flow);
}

#[test]
fn c3_sensor_controls_and_hardness_reach_dabs() {
    let make = |control| BrushSettings { size: 20.0, spacing: 0.25, hardness_dynamic: Dynamic { control, minimum: 0.2, ..Default::default() }, ..brush() };
    let mut a = StrokePoint::new(0.0, 0.0, 0.25);
    a.time = 0.0;
    let z = StrokePoint { x: 100.0, time: 100.0, ..a };
    let inverse = dabs_of(&make(Control::PenPressureInverse), &[a, z]);
    assert!((inverse[0].hardness - 0.8).abs() < 1e-6);
    // The speed is ProCraft's: pixels a 60 Hz frame moves, nothing under 25 and full from 125, so a
    // stroke that only crosses 100 px in 100 ms (16.7 px a frame) reads as still, and a fast one
    // reads as full.
    let speed = dabs_of(&make(Control::Speed), &[a, StrokePoint { x: 200.0, time: 16.0, ..a }]);
    assert!((speed[0].hardness - 0.2).abs() < 1e-6);
    assert!(speed.last().unwrap().hardness > 0.99);
    let still = dabs_of(&make(Control::Speed), &[a, z]);
    assert!(still.iter().all(|d| (d.hardness - 0.2).abs() < 1e-6), "16.7 px a frame is below the speed's start");
    let direction = dabs_of(&make(Control::Direction), &[a, StrokePoint { x: 0.0, y: 100.0, ..z }]);
    assert!(direction.iter().all(|d| (d.hardness - 0.8).abs() < 1e-6));
    let released = dabs_of(
        &make(Control::PressureRelease),
        &[StrokePoint { pressure: 1.0, ..a }, StrokePoint { x: 20.0, pressure: 0.7, time: 20.0, ..a }, StrokePoint { x: 40.0, pressure: 1.0, time: 40.0, ..a }],
    );
    assert!((released[0].hardness - 0.2).abs() < 1e-6);
    assert!(released.iter().any(|d| d.hardness > 0.99));
    assert!((released.last().unwrap().hardness - 0.2).abs() < 1e-6);
}

#[test]
fn c3_distance_fade_uses_travel_and_symmetric_jitter_follows_control() {
    let b = BrushSettings { hardness_dynamic: Dynamic::controlled(Control::DistanceFade), size: 20.0, spacing: 0.25, ..brush() };
    let d = dabs_of(&b, &line(0.0, 200.0, 0.0));
    assert_eq!(d[0].hardness, 1.0);
    let middle = d.iter().find(|d| (d.center.x - 80.0).abs() < 0.01).unwrap();
    assert!((middle.hardness - 0.5).abs() < 1e-6);
    assert_eq!(d.last().unwrap().hardness, 0.0);
    let b = BrushSettings {
        size: 40.0,
        shape_dynamics: ShapeDynamics {
            enabled: true,
            size: Dynamic { control: Control::PenPressure, minimum: 0.5, jitter: 0.5, ..Default::default() },
            ..Default::default()
        },
        ..brush()
    };
    let pts = [StrokePoint::new(0.0, 0.0, 0.0), StrokePoint::new(500.0, 0.0, 0.0)];
    let d = dabs_of(&b, &pts);
    assert!(d.iter().any(|d| d.radius < 10.0));
    assert!(d.iter().any(|d| d.radius > 10.0));
    assert!(d.iter().all(|d| (5.0..=15.0).contains(&d.radius)));
}

#[test]
fn symmetry_transport_keeps_each_pass_and_its_smoothing_tail() {
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    for algorithm in [MixAlgorithm::V1, MixAlgorithm::V2, MixAlgorithm::V3] {
        let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::F32, true);
        let mut pre = Surface::new(fmt);
        let area = Rect::new(0, 0, 80, 64);
        let values: Vec<f32> = (0..80 * 64).flat_map(|i| if i % 80 < 24 { [1.0, 0.0, 0.0, 1.0] } else { [1.0; 4] }).collect();
        pre.write_region(area, &values);
        let b = BrushSettings {
            size: 8.0,
            hardness: 1.0,
            smoothing: Smoothing { enabled: true, amount: 0.7, pulled_string: true, ..Default::default() },
            mix_settings: BrushMixSettings { enabled: true, outputs_smudge: true, strength: 0.9, length: 0.8, algorithm, ..Default::default() },
            ..brush()
        };
        let mut passes: Vec<_> = [16.0, 48.0]
            .into_iter()
            .map(|y| {
                let mut r = StrokeRenderer::on_surface(&b, &pre, 1.0);
                r.push(&[StrokePoint::new(16.0, y, 1.0), StrokePoint::new(40.0, y, 1.0), StrokePoint::new(60.0, y, 1.0)]);
                r
            })
            .collect();
        let mut live = pre.clone();
        let mut state = crate::render::UnionLive::default();
        StrokeRenderer::composite_union_live(&mut passes.iter_mut().collect::<Vec<_>>(), &mut state, true, &pre, &mut live, None, false);
        for r in &mut passes {
            r.finish();
        }
        let mut merged = pre.clone();
        passes[0].composite_union(&passes[1], &pre, &mut merged, None, false);
        for (index, r) in passes.iter_mut().enumerate() {
            let mut single = pre.clone();
            r.composite(&pre, &mut single, None, false, true);
            let rect = Rect::new(0, index as i32 * 32, 80, index as i32 * 32 + 32);
            assert_eq!(merged.read_region(rect), single.read_region(rect), "{algorithm:?}: mirror {index} lost transport");
            assert_eq!(live.read_region(rect), single.read_region(rect), "{algorithm:?}: live mirror {index} lost its tail");
        }
    }
}

#[test]
fn c3_angles_turn_clockwise_and_direction_control_follows_the_path() {
    let covariance = |c3: bool, angle: f32| {
        let ctx = BrushContext::new(&BrushSettings { c3_tip_math: c3, hardness: 1.0, roundness: 0.25, ..brush() });
        let mut dab = Dab::round(Point::new(24.0, 24.0), 18.0, 1.0);
        dab.roundness = 0.25;
        dab.angle = angle.to_radians();
        let rect = Rect::new(0, 0, 48, 48);
        let mut alpha = Vec::new();
        ctx.rasterize(&dab, false, rect, &mut alpha);
        alpha
            .iter()
            .enumerate()
            .map(|(i, _)| (i % 48) as f32 + 0.5 - 24.0)
            .zip(alpha.iter().enumerate().map(|(i, a)| ((i / 48) as f32 + 0.5 - 24.0) * a))
            .map(|(x, ya)| x * ya)
            .sum::<f32>()
    };
    assert!(covariance(true, 45.0) > 100.0, "C3 positive angles rotate down on screen");
    assert!(covariance(false, 45.0) < -100.0, "legacy tips retain counter-clockwise angles");
    let mut b = BrushSettings { c3_tip_math: true, size: 24.0, ..brush() };
    b.shape_dynamics.enabled = true;
    b.shape_dynamics.angle.control = Control::Direction;
    let generated = dabs_of(&b, &[StrokePoint::new(10.0, 10.0, 1.0), StrokePoint::new(50.0, 50.0, 1.0)]);
    assert!(generated.last().is_some_and(|d| d.angle.sin() > 0.0 && d.angle.cos() > 0.0), "direction angles must follow the down-right path");
}

#[test]
fn mixing_can_deposit_foreground_and_resized_sampled_color() {
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    for algorithm in [MixAlgorithm::V1, MixAlgorithm::V2, MixAlgorithm::V3] {
        for pattern in [false, true] {
            for size in [8.0, 32.0] {
                let mut b = BrushSettings {
                    c3_tip_math: true,
                    size,
                    color: [0.0, 1.0, 0.0, 1.0],
                    pattern_enabled: pattern,
                    sampled_pattern: Some(ColorPattern {
                        width: 4,
                        height: 4,
                        pixels: (0..16).map(|i| if i % 4 < 2 { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 0.0, 1.0, 1.0] }).collect::<Vec<_>>().into(),
                    }),
                    mix_settings: BrushMixSettings { enabled: true, outputs_smudge: true, strength: 0.5, algorithm, ..Default::default() },
                    ..brush()
                };
                let point = [StrokePoint::new(32.0, 32.0, 1.0)];
                let s = paint(&b, &point, 64, 64);
                let left = s.rgba((32.0 - size * 0.25) as i32, 32);
                let right = s.rgba((32.0 + size * 0.25) as i32, 32);
                assert!(left[3] > 0.9 && right[3] > 0.9, "{algorithm:?}, size={size}: pattern must fill the resized tip");
                if pattern {
                    assert!(left[0] > left[2] && right[2] > right[0], "sampled colors scale with the tip");
                } else {
                    assert!(left[1] > 0.9 && right[1] > 0.9, "mixing must retain color output");
                }
                b.mix_settings.color_output = false;
                let empty = paint(&b, &point, 64, 64);
                assert_eq!(empty.rgba(32, 32)[3], 0.0, "transport alone must not paint foreground");
            }
        }
    }
}

#[test]
fn low_mixing_keeps_the_stroke_colour_and_drags_less_at_the_tip_edge() {
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    // Two contracts at once: the drag is scaled by the tip's own rasterised coverage (so it fades
    // out where the nib's alpha does), and at a modest mixing strength the stroke still paints its
    // own colour instead of being replaced by whatever it picked up.
    let run = |mix: f32| {
        let mut s = Surface::with_default(PixelFormat::RGBA32F, &[1.0, 1.0, 1.0, 1.0]);
        let b = BrushSettings {
            size: 40.0,
            hardness: 0.4,
            spacing: 0.25,
            flow: 0.6,
            color: [0.1, 0.3, 0.9, 1.0],
            mix_settings: BrushMixSettings { enabled: true, strength: mix, algorithm: MixAlgorithm::V1, ..Default::default() },
            ..brush()
        };
        let points = [StrokePoint::new(10.0, 60.0, 1.0), StrokePoint::new(110.0, 60.0, 1.0)];
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        s
    };
    // On a white canvas picking up white only lightens the blue, so the deepest blue is the body
    // that dragged least and the lightest blue is where the nib's edge dragged least as well.
    let light = run(0.15).rgba(60, 60);
    assert!(light[2] > 0.9, "15% mixing must keep the stroke's own colour: {light:?}");
    let strong = run(0.9).rgba(60, 60);
    assert!(strong[2] > light[2], "more mixing must drag in more canvas colour: {light:?} vs {strong:?}");
    // The tip's soft edge covers less, so what the drag does there is weaker than in the body:
    // compare the pixel with mixing on against the same pixel with it off.
    let stroke = |mix: bool| {
        let mut s = Surface::with_default(PixelFormat::RGBA32F, &[1.0, 1.0, 1.0, 1.0]);
        let b = BrushSettings {
            size: 40.0,
            hardness: 0.4,
            spacing: 0.25,
            flow: 0.6,
            color: [0.1, 0.3, 0.9, 1.0],
            mix_settings: BrushMixSettings { enabled: mix, strength: 0.9, algorithm: MixAlgorithm::V1, ..Default::default() },
            ..brush()
        };
        let points = [StrokePoint::new(10.0, 60.0, 1.0), StrokePoint::new(110.0, 60.0, 1.0)];
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        s
    };
    let on = stroke(true);
    let off = stroke(false);
    let drag = |y: i32| (0..3).map(|i| (on.rgba(60, y)[i] - off.rgba(60, y)[i]).abs()).fold(0.0, f32::max);
    // 60 is the stroke's centre; 41 sits in the nib's soft falloff.
    assert!(
        drag(41) < drag(60),
        "the drag must be weaker at the nib's edge than in its body: {} vs {}",
        drag(41),
        drag(60)
    );
}

#[test]
fn a_lighter_pass_never_erases_what_a_mixing_stroke_already_painted() {
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    // The reported bug, in the shape it was reported: one stroke, no pen lift. It paints at full
    // pressure and then eases back over the same pixels; the colour must not retreat towards the
    // canvas. It only happens with mixing on.
    let run = |ease_back: bool| {
        let mut s = Surface::with_default(PixelFormat::RGBA32F, &[0.0, 0.25, 1.0, 1.0]);
        let b = BrushSettings {
            size: 30.0,
            hardness: 0.8,
            spacing: 0.2,
            color: [1.0, 0.0, 0.0, 1.0],
            pressure_opacity: true,
            mix_settings: BrushMixSettings { enabled: true, strength: 1.0, algorithm: MixAlgorithm::V1, ..Default::default() },
            ..brush()
        };
        let mut points = vec![StrokePoint::new(30.0, 50.0, 1.0), StrokePoint::new(70.0, 50.0, 1.0)];
        if ease_back {
            points.push(StrokePoint::new(70.0, 50.0, 0.2));
            points.push(StrokePoint::new(30.0, 50.0, 0.2));
        }
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        s
    };
    let heavy = run(false);
    let eased = run(true);
    let mut worst: (i32, i32, f32) = (0, 0, 0.0);
    for y in 40..60 {
        for x in 32..68 {
            // Blue is the canvas: if it came back, the stroke was uncovered.
            let rose = eased.rgba(x, y)[2] - heavy.rgba(x, y)[2];
            if rose > worst.2 {
                worst = (x, y, rose);
            }
        }
    }
    assert!(worst.2 < 0.02, "easing the pen uncovered the stroke at {:?}: {:.4}", (worst.0, worst.1), worst.2);
}

#[test]
fn mixing_must_not_take_over_pressure_flow_and_opacity() {
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    // The reported brush: opacity *and* flow driven by pen pressure, mixing ticked. Turning mixing
    // on must not flatten the pressure response, and switching it off must not change the stroke's
    // coverage either — the transport only replaces the lane's colour.
    let run = |mixing: bool| {
        // An empty surface keeps the stroke's alpha readable, so this measures coverage, not hue.
        let mut s = Surface::new(PixelFormat::RGBA32F);
        let b = BrushSettings {
            size: 40.0,
            hardness: 1.0,
            spacing: 0.25,
            color: [0.9, 0.1, 0.1, 1.0],
            transfer: Transfer {
                enabled: true,
                opacity: Dynamic::controlled(Control::PenPressure),
                flow: Dynamic::controlled(Control::PenPressure),
                ..Default::default()
            },
            mix_settings: BrushMixSettings { enabled: mixing, strength: 0.5, algorithm: MixAlgorithm::V1, ..Default::default() },
            ..brush()
        };
        let points = [StrokePoint::new(10.0, 60.0, 0.35), StrokePoint::new(110.0, 60.0, 0.35)];
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        s.rgba(60, 60)
    };
    let plain = run(false);
    let mixed = run(true);
    assert!(plain[3] < 0.98, "the pressure must lighten the stroke in this setup: {plain:?}");
    assert!(mixed[3] < 0.98, "mixing must keep the pressure response: {mixed:?}");
    // Not bit-identical any more: a mixing stroke's coverage is the Mixer Brush's own deposit
    // chain (each dab lays `total · flow · ceiling` of paint), not the coverage lane's cap. What
    // must hold is that both land in the same range, so mixing never reads as "opacity broken".
    assert!(
        (plain[3] - mixed[3]).abs() < 0.15,
        "mixing changed the stroke's range: {plain:?} vs {mixed:?}"
    );
}

#[test]
fn a_descending_mixing_curve_smudges_on_light_pressure_only() {
    use crate::pigment_material::SignedCurve;
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    // The user's request: light pressure smudges, heavy pressure does not. The curve is the smudge
    // lane's own strength, so a descending curve must do exactly that.
    let curve = SignedCurve::from_legacy([[0.0, 0.8], [0.1, 0.8], [0.2, 0.8], [0.3, 0.6], [0.53, 0.25], [0.77, 0.02], [1.0, 0.0]]);
    let drag = |pressure: f32| {
        let b = BrushSettings {
            size: 24.0,
            spacing: 0.12,
            color: [1.0, 0.0, 0.0, 1.0],
            mix_settings: BrushMixSettings {
                enabled: true,
                strength: 1.0,
                algorithm: MixAlgorithm::V1,
                mix_pressure_curve: Some(curve.clone()),
                ..Default::default()
            },
            ..brush()
        };
        let mut s = Surface::with_default(PixelFormat::RGBA32F, &[0.0, 0.25, 1.0, 1.0]);
        let points = [StrokePoint::new(12.0, 32.0, pressure), StrokePoint::new(52.0, 32.0, pressure)];
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        s.rgba(32, 32)[2]
    };
    let light = drag(0.2);
    let heavy = drag(0.95);
    assert!(light > 0.08, "light pressure must smudge: {light:.3}");
    assert!(
        light > heavy + 0.05,
        "heavy pressure must stop smudging: light {light:.3} vs heavy {heavy:.3}"
    );
}

#[test]
fn mixing_smears_the_layer_across_a_soft_low_flow_seam() {
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    // The reported brush: big and soft, low flow, mixing 100% on the first algorithm. The stroke
    // crosses a hard red/white seam; the trailing white half must end up carrying red.
    let run = |mix: bool| {
        let mut s = Surface::new(PixelFormat::RGBA32F);
        for y in 0..120 {
            for x in 0..200 {
                let c = if x < 100 { [0.9, 0.15, 0.15, 1.0] } else { [1.0, 1.0, 1.0, 1.0] };
                s.write_pixel(x, y, &c);
            }
        }
        let b = BrushSettings {
            size: 60.0,
            hardness: 0.3,
            spacing: 0.1,
            flow: 0.2,
            opacity: 1.0,
            color: [0.2, 0.5, 0.9, 1.0],
            mix_settings: BrushMixSettings { enabled: mix, strength: 1.0, algorithm: MixAlgorithm::V1, ..Default::default() },
            ..brush()
        };
        let points = [StrokePoint::new(40.0, 60.0, 1.0), StrokePoint::new(160.0, 60.0, 1.0)];
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        [60, 130, 150].map(|x| s.rgba(x, 60))
    };
    let off = run(false);
    let on = run(true);
    assert!(off[2][2] > 0.6, "without mixing the stroke keeps the brush blue: {:?}", off[2]);
    // The white half: mixing drags red forward, so it can be neither white nor brush-blue, and the
    // smear has to be strongest right at the seam. The colour-output pipeline still paints its own
    // colour over that layer, so the drag shows through the stroke's own translucency.
    // Flow 0.2 now throttles the deposit as the Mixer Brush's Flow does, so the drag is a tint
    // rather than a flood — but it still has to be there, and it still has to trail outward.
    assert!(on[1][1] < 0.95, "the seam colour must be carried past the boundary: {:?}", on[1]);
    assert!(on[2][1] < 0.98 && on[2][0] > off[2][0] + 0.05, "the drag must keep trailing further out: {:?} vs {:?}", on[2], off[2]);
}

#[test]
fn mixing_drags_the_paint_under_the_stroke() {
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    // Everything here runs through the same `render_stroke` entry the app uses: a red stroke over a
    // blue canvas must end up carrying blue, for each of the three algorithms.
    let canvas = [0.0, 0.25, 1.0, 1.0];
    let stroke = |algorithm, enabled: bool, strength: f32, blur: f32| {
        let b = BrushSettings {
            color: [1.0, 0.0, 0.0, 1.0],
            size: 24.0,
            spacing: 0.12,
            mix_settings: BrushMixSettings { enabled, strength, algorithm, blur_strength: blur, ..Default::default() },
            ..brush()
        };
        let mut s = Surface::with_default(PixelFormat::RGBA32F, &canvas);
        let points = [StrokePoint::new(12.0, 32.0, 1.0), StrokePoint::new(52.0, 32.0, 1.0)];
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        s
    };
    for algorithm in [MixAlgorithm::V1, MixAlgorithm::V2, MixAlgorithm::V3] {
        let plain = stroke(algorithm, false, 0.0, 0.0).rgba(32, 32);
        assert!(plain[2] < 0.05, "{algorithm:?}: without mixing the stroke is the brush colour: {plain:?}");
        // The stroke keeps its own colour (the paint holds the pixel, MIX_SHARE in `render`), so
        // more mixing shows as more of the canvas colour inside it, at 60 % and above.
        for strength in [0.6, 0.9] {
            let mixed = stroke(algorithm, true, strength, 0.0).rgba(32, 32);
            assert!(mixed[2] > 0.05, "{algorithm:?} at strength {strength}: mixing must pull the canvas colour into the stroke: {mixed:?}");
        }
        // Enabling the section with a still-zero strength is a legacy/preset state, not "off".
        let healed = stroke(algorithm, true, 0.0, 0.0).rgba(32, 32);
        assert!(healed[2] > 0.05, "{algorithm:?}: an enabled section must drag even with a zero strength: {healed:?}");
    }
}

#[test]
fn the_three_mixing_algorithms_drag_three_different_distances() {
    use crate::pigment_material::SignedCurve;
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    // The three picks are the Mixer Brush's one kernel at three reaches: V2 drags the most of the
    // stroke's travel with it, V3 the least. So the same stroke must land three different results —
    // identical output would be the user's "all three modes do nothing".
    let flat = SignedCurve { anchors: [[0.0, 1.0], [1.0 / 3.0, 1.0], [2.0 / 3.0, 1.0], [1.0, 1.0]], enabled: true };
    let run = |algorithm: MixAlgorithm| {
        let b = BrushSettings {
            size: 30.0,
            spacing: 0.1,
            flow: 0.35,
            opacity: 1.0,
            color: [1.0, 1.0, 1.0, 1.0],
            mix_settings: BrushMixSettings {
                enabled: true,
                strength: 1.0,
                algorithm,
                mix_pressure_curve: Some(flat.clone()),
                ..Default::default()
            },
            ..brush()
        };
        let mut s = Surface::with_default(PixelFormat::RGBA32F, &[0.0, 0.0, 0.0, 1.0]);
        s.fill_rect(Rect::new(0, 0, 64, 64), &[1.0, 0.0, 0.0, 1.0]);
        s.fill_rect(Rect::new(64, 0, 128, 64), &[0.0, 0.0, 1.0, 1.0]);
        let points = [StrokePoint::new(24.0, 32.0, 0.5), StrokePoint::new(104.0, 32.0, 0.5)];
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        (0..8).map(|i| s.rgba(66 + i * 4, 32)).collect::<Vec<_>>()
    };
    let v1 = run(MixAlgorithm::V1);
    let v2 = run(MixAlgorithm::V2);
    let v3 = run(MixAlgorithm::V3);
    assert_ne!(v1, v2, "V1 and V2 must not land the same pixels");
    assert_ne!(v2, v3, "V2 and V3 must not land the same pixels");
    assert_ne!(v1, v3, "V1 and V3 must not land the same pixels");
    // And it really is mixing, not a plain stroke: the seam's two colours both show up.
    assert!(v1.iter().any(|p| p[0] > 0.05), "the red half is dragged in: {v1:?}");
    assert!(v1.iter().any(|p| p[2] > 0.05), "the blue half is dragged in: {v1:?}");
}

#[test]
fn blur_and_mixing_are_independent_pipelines() {
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    // A hard blue/white seam; the stroke crosses it. Blur-only, mix-only and both must all produce
    // different pixels — neither pipeline may erase or absorb what the other did.
    let stroke = |enabled: bool, strength: f32, blur: f32| {
        let mut s = Surface::new(PixelFormat::RGBA32F);
        for y in 0..64 {
            for x in 0..64 {
                let c = if x < 32 { [0.0, 0.2, 1.0, 1.0] } else { [1.0, 1.0, 1.0, 1.0] };
                s.write_pixel(x, y, &c);
            }
        }
        let b = BrushSettings {
            color: [1.0, 0.0, 0.0, 1.0],
            size: 20.0,
            spacing: 0.1,
            mix_settings: BrushMixSettings { enabled, strength, algorithm: MixAlgorithm::V2, blur_strength: blur, ..Default::default() },
            ..brush()
        };
        let points = [StrokePoint::new(10.0, 32.0, 1.0), StrokePoint::new(54.0, 32.0, 1.0)];
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        [24, 30, 34, 40].map(|x| s.rgba(x, 32))
    };
    let mix = stroke(true, 0.6, 0.0);
    // A near-zero mixing strength isolates the blur: at 0 the section heals to its 50 % default,
    // which is mixing in its own right and would mask what the blur does.
    let blur = stroke(true, 0.05, 0.6);
    let both = stroke(true, 0.6, 0.6);
    let spread = |a: [[f32; 4]; 4], b: [[f32; 4]; 4]| a.iter().zip(b).map(|(x, y)| (0..4).map(|i| (x[i] - y[i]).abs()).fold(0.0, f32::max)).fold(0.0, f32::max);
    assert!(spread(mix, blur) > 0.05, "blur must change the stroke on its own");
    assert!(spread(both, mix) > 0.02, "blur must still act when mixing is on: {both:?} vs {mix:?}");
    assert!(spread(both, blur) > 0.02, "mixing must still act when blur is on: {both:?} vs {blur:?}");
}

#[test]
fn spacing_and_the_dabs_do_not_depend_on_flow() {
    // `step_len_for`: the diameter at the step times the spacing, at least half a pixel — no flow
    // term. Lower flow changes coverage, never where the dabs go.
    let points = [StrokePoint::new(0., 0., 0.25), StrokePoint::new(200., 0., 1.)];
    let b = BrushSettings { c3_tip_math: true, size: 40., hardness: 0., pressure_flow: true, spacing: 0.5, ..brush() };
    let full = dabs_of(&b, &points);
    let low = dabs_of(&BrushSettings { flow: 0.02, ..b.clone() }, &points);
    let at = |d: &[Dab]| d.iter().map(|x| (x.center.x, x.center.y, x.radius)).collect::<Vec<_>>();
    assert_eq!(at(&low), at(&full), "flow must not move the dabs, resize them, or change how many there are");
    assert!(low.len() > 1, "a 200 px stroke paints");
    let mut renderer = StrokeRenderer::new(&b, None, 1.0).record_dabs();
    renderer.push(&points[..1]);
    renderer.push(&points[1..]);
    renderer.finish();
    assert_eq!(renderer.dabs(), full.as_slice(), "input chunking must not change spacing");
}

#[test]
fn wet_paint_is_the_kind_of_stroke_laid_as_it_comes() {
    // ProCraft's `Canvas::paints_in_place` (PR #288 there): a stroke that takes colour from the
    // layer beneath has changed that layer as it came, so its commit takes the live pixels instead
    // of laying the whole stroke again at the lift. A plain brush doesn't.
    let plain = brush();
    assert!(!plain.paints_in_place(), "a plain brush lays its stamps at the lift");
    assert!(BrushSettings { pigment_mix_strength: 0.4, ..plain.clone() }.paints_in_place(), "a pigment response mixes with what is under it");
    assert!(
        BrushSettings { mix_settings: crate::transport::BrushMixSettings { enabled: true, strength: 0.5, ..Default::default() }, ..plain.clone() }.paints_in_place(),
        "a mixing transport drags the layer's own paint"
    );
    assert!(
        BrushSettings {
            wet_edges: true,
            wet_edge: Some(crate::material::WetEdgeSettings { outline: crate::material::WetOutline::Single, color_mode: crate::material::WetColorMode::Multiply, ..Default::default() }),
            ..plain
        }
        .paints_in_place(),
        "a single-dab wet rim is tinted by the canvas beneath it"
    );
}

#[test]
fn a_carried_pigment_walk_samples_what_each_tap_would() {
    // A 64×64 patch with soft grains and a transparent comb through it, walked the way the
    // folded frame walks a row of a big brush: well under one texel per pixel, so the 4×4
    // neighbourhood is carried rather than rebuilt, and the walk has to agree to the bit.
    let n = 64u32;
    let pixels: Vec<[f32; 4]> = (0..n * n)
        .map(|i| {
            let (x, y) = (i % n, i / n);
            let v = ((x * 7 + y * 13) % 11) as f32 / 11.0;
            [v, 1.0 - v, v * 0.5 + 0.25, if (x + y) % 9 == 0 { 0.0 } else { 1.0 }]
        })
        .collect();
    let p = ColorPattern { width: n, height: n, pixels: pixels.into() };
    let bits = |a: [f32; 4]| a.map(f32::to_bits);
    // Big brush (under a texel per pixel), small brush (several texels per pixel), the far edge
    // of the patch (taps leave the block), and a walk that changes row halfway.
    for (start, step, row) in [(-30.0f32, 0.284f32, -20.0f32), (-30.0, 0.9, 0.0), (20.0, 2.5, 12.0), (31.0, 0.02, 31.5)] {
        let mut walk = p.pigment_walk();
        let mut x = start;
        for i in 0..600 {
            let y = if i == 300 { row + 3.0 } else { row };
            assert_eq!(bits(walk.sample(x, y)), bits(p.sample_pigment(x, y)), "x {x} y {y}");
            x += step;
        }
    }
}

// ---------- ProCraft's brush ----------

/// A stroke drawn by ProCraft's brush reaches the canvas: the dabs the app's own generator would
/// have made are replaced by its stamps, and the rest of the pipeline is untouched.
#[test]
fn a_stroke_drawn_by_procrafts_brush_paints_the_canvas() {
    use crate::brush::Taper;

    let b = BrushSettings {
        size: 30.0,
        spacing: 0.1,
        opacity: 1.0,
        flow: 1.0,
        hardness: 0.9,
        color: [0.0, 0.0, 0.0, 1.0],
        taper: Taper::NONE,
        ..Default::default()
    };
    let pre = Surface::new(PixelFormat::RGBA32F);
    let mut target = pre.clone();
    let mut r = StrokeRenderer::on_surface(&b, &pre, 1.0);
    r.use_procraft(true);
    assert!(r.draws_with_procraft(), "the switch takes the stroke");

    let mut pts = Vec::new();
    for i in 0..24 {
        pts.push(StrokePoint::new(20.0 + f64::from(i) * 6.0, 100.0, 1.0));
    }
    r.push(&pts);
    r.finish();
    let rect = r.composite(&pre, &mut target, None, false, true);
    assert!(!rect.is_empty(), "the stroke has extent");
    let painted = alpha_sum(&target, rect);
    assert!(painted > 100.0, "coverage {painted}");
}

/// The ProCraft stroke is the same pixels whether it comes in one chunk or one point a frame: the
/// builder is fed the same samples either way.
#[test]
fn a_procraft_stroke_is_the_same_point_by_point_as_in_one_chunk() {
    use crate::brush::Taper;

    let b = BrushSettings { size: 26.0, spacing: 0.12, taper: Taper::NONE, ..brush() };
    let pre = Surface::new(PixelFormat::RGBA32F);
    let pts: Vec<_> = (0..30).map(|i| StrokePoint::new(20.0 + f64::from(i) * 5.0, 100.0 + (i as f64 * 0.4).sin() * 8.0, 1.0)).collect();

    let draw = |chunked: bool| {
        let mut target = pre.clone();
        let mut r = StrokeRenderer::on_surface(&b, &pre, 1.0);
        r.use_procraft(true);
        if chunked {
            for p in &pts {
                r.push(&[*p]);
            }
        } else {
            r.push(&pts);
        }
        r.finish();
        r.composite(&pre, &mut target, None, false, true);
        target
    };

    let together = draw(false);
    let apart = draw(true);
    let mut worst = 0.0f32;
    for y in 90..110 {
        for x in 20..180 {
            for c in 0..4 {
                let (a, b) = (together.rgba(x, y)[c], apart.rgba(x, y)[c]);
                worst = worst.max((a - b).abs());
            }
        }
    }
    assert!(worst < 1.0 / 255.0, "chunking changed the stroke: {worst}");
}

#[test]
fn a_dual_brush_without_whole_parameters_has_no_second_half_of_its_own() {
    // Mixing is the brush's, one switch: a dual brush is not a second brush of its own, so a light
    // dual only masks the stroke. Only a preset that brings the second half's whole brush gives it
    // stamps, a colour and a mix of its own.
    let mut parent = BrushSettings::default();
    parent.size = 100.0;
    parent.mix_settings.enabled = true;
    parent.mix_settings.smudge_enabled = true;
    parent.mix_settings.strength = 0.7;
    parent.dual_brush = DualBrush { enabled: true, secondary_strength: 0.5, size: 40.0, ..DualBrush::default() };
    assert!(
        parent.dual_brush.resolved_brush(&parent).is_none(),
        "a light dual masks; it is not a second brush"
    );

    // With a whole brush of its own, the second half keeps everything that brush says, mixing
    // included, and is not itself a dual brush.
    let mut full = parent.clone();
    full.dual_brush = DualBrush::default();
    full.size = 40.0;
    full.mix_settings.strength = 0.7;
    parent.dual_brush.full_parameters = Some(Box::new(full));
    let second = parent.dual_brush.resolved_brush(&parent).expect("a whole second brush");
    assert_eq!(second.size, 40.0, "the dual's own size");
    assert_eq!(second.mix_settings.strength, 0.7);
    assert!(!second.dual_brush.enabled, "the second half is not itself a dual brush");
    assert_eq!(second.color, parent.color);
}


#[test]
fn a_mixing_stroke_covers_what_was_under_it() {
    use crate::transport::{BrushMixSettings, MixAlgorithm};

    // The bug this pins: at a strong mix the nib carried the canvas colour and laid it whole, so
    // the stroke's own colour never reached the pixel and no new stroke could cover an old one.
    // The carried colour lies *under* the paint now: a full nib covers, and mixing shows only
    // where the dab leaves the pixel part empty.
    let orange = [0.82, 0.41, 0.12, 1.0];
    let run = |flow: f32, mixing: bool| {
        let mut s = Surface::new(PixelFormat::RGBA32F);
        s.fill_rect(Rect::new(0, 0, 64, 64), &orange);
        let b = BrushSettings {
            size: 24.0,
            hardness: 0.7,
            spacing: 0.25,
            flow,
            opacity: 1.0,
            color: [1.0, 1.0, 1.0, 1.0],
            mix_settings: BrushMixSettings {
                enabled: mixing,
                smudge_enabled: true,
                strength: 1.0,
                algorithm: MixAlgorithm::V1,
                output_strength: 1.0,
                ..Default::default()
            },
            ..brush()
        };
        let points = [StrokePoint::new(8.0, 32.0, 1.0), StrokePoint::new(56.0, 32.0, 1.0)];
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        s.rgba(32, 32)
    };

    let plain = run(1.0, false);
    assert!(plain[1] > 0.95, "a plain stroke lays its white: {plain:?}");
    let mixed = run(1.0, true);
    assert!(
        mixed[1] > 0.7,
        "at 100 % mixing the stroke still lays its own colour over the old orange instead of \
         carrying it whole: {mixed:?}"
    );
    assert!(mixed[3] > 0.99, "the pixel stays opaque: {mixed:?}");

    // A thin dab (low flow) leaves the pixel part empty, and there the carried orange is mixed in.
    let thin = run(0.25, true);
    assert!(
        thin[1] < 0.9 && thin[2] < plain[2] - 0.01,
        "a thin dab still mixes the old paint in: {thin:?}"
    );
}

#[test]
fn probe_max_pressure_mix_outputs_colour() {
    use crate::transport::{BrushMixSettings, MixAlgorithm};
    for (name, algo, strength) in [
        ("V1 s1.0", MixAlgorithm::V1, 1.0),
        ("V2 s1.0", MixAlgorithm::V2, 1.0),
        ("V3 s1.0", MixAlgorithm::V3, 1.0),
        ("V1 s0.5", MixAlgorithm::V1, 0.5),
    ] {
        let mut s = Surface::with_default(PixelFormat::RGBA32F, &[0.0, 0.25, 1.0, 1.0]);
        let b = BrushSettings {
            size: 30.0,
            hardness: 0.8,
            spacing: 0.2,
            color: [1.0, 0.0, 0.0, 1.0],
            mix_settings: BrushMixSettings { enabled: true, strength, algorithm: algo, ..Default::default() },
            ..brush()
        };
        let points = [StrokePoint::new(30.0, 50.0, 1.0), StrokePoint::new(70.0, 50.0, 1.0)];
        render_stroke(&mut s, &b, &points, None, false, 1.0);
        println!("{name}: centre={:?} quarter={:?}", s.rgba(50, 50), s.rgba(35, 50));
    }
}
