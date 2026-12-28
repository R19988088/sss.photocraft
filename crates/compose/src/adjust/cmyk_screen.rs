//! CMYK screen print (C3's `cmykScreenPrint`, 「CMYK」调整层): the tone is split into cyan,
//! magenta, yellow and black ink and every ink is printed as its own dot screen at its own angle,
//! then the inks multiply onto paper. This is C3's own pass, ported level for level from
//! `Sources/Shaders/C2AdjustmentShaders.metal` (`webApplyCMYKScreenPrint`), so the CPU render here
//! and C3's GPU render agree.

use crate::Buffer;

const PI: f32 = 3.141_592_7;

/// C3's `webAdjustCMYKInkBySaturation`: a strength above 0 pushes an ink towards solid, a
/// negative one thins it towards the paper.
fn ink_strength(ink: f32, adjustment: f32) -> f32 {
    let amount = (adjustment / 100.0).clamp(-1.0, 1.0);
    let base = ink.clamp(0.0, 1.0);
    if amount >= 0.0 { base + (1.0 - base) * (amount * (1.0 - base * 0.35)) } else { base * (1.0 + amount) }
}

/// The fractional part below one (`x - floor(x)`), the way the shaders spell `fract`.
fn fract01(v: f32) -> f32 {
    v - v.floor()
}

/// C3's `webScreenPrintDot`: a round dot of the ink's area inside a cell rotated by `angle`.
fn dot(x: f32, y: f32, angle_degrees: f32, cell_size: f32, ink: f32) -> f32 {
    let angle = angle_degrees * PI / 180.0;
    let (sin, cos) = angle.sin_cos();
    let rotated = (x * cos - y * sin, x * sin + y * cos);
    let cell = cell_size.max(1.0);
    // Floor-based, as `fract` is in Metal and WGSL (Rust's own `fract` keeps the sign, which would
    // turn the screen inside out left of the origin and away from the GPU render).
    let cx = fract01(rotated.0 / cell) - 0.5;
    let cy = fract01(rotated.1 / cell) - 0.5;
    let radius = ink.clamp(0.0, 1.0).sqrt() * 0.62;
    let distance = (cx * cx + cy * cy).sqrt();
    let edge = radius + 0.055;
    if distance <= radius {
        1.0
    } else if distance >= edge {
        0.0
    } else {
        let t = (distance - radius) / (edge - radius);
        1.0 - t * t * (3.0 - 2.0 * t)
    }
}

/// Print `buf` as four-colour ink: `dot_size` is the cell's side in pixels, `angle` the base
/// screen angle, and the four strengths are the cyan / magenta / yellow / black ink adjustments
/// in percent.
pub fn apply(buf: &mut Buffer, dot_size: f32, angle: f32, strengths: [f32; 4]) {
    let cell_size = dot_size.clamp(2.0, 96.0);
    let (w, x0, y0) = (buf.rect.width().max(1) as usize, buf.rect.x0, buf.rect.y0);
    for (i, p) in buf.px.iter_mut().enumerate() {
        if p[3] <= 0.0 {
            continue;
        }
        let x = x0 + (i % w) as i32;
        let y = y0 + (i / w) as i32;
        let pos = (x as f32 + 0.5, y as f32 + 0.5);
        let rgb = [p[0], p[1], p[2]];
        let cmy = [1.0 - rgb[0].clamp(0.0, 1.0), 1.0 - rgb[1].clamp(0.0, 1.0), 1.0 - rgb[2].clamp(0.0, 1.0)];
        let mut k = cmy[0].min(cmy[1]).min(cmy[2]);
        let cmy_only = [
            ink_strength((cmy[0] - k) / (1.0 - k).max(1e-4), strengths[0]),
            ink_strength((cmy[1] - k) / (1.0 - k).max(1e-4), strengths[1]),
            ink_strength((cmy[2] - k) / (1.0 - k).max(1e-4), strengths[2]),
        ];
        k = ink_strength(k.clamp(0.0, 1.0), strengths[3]);
        let c = dot(pos.0 + 0.35, pos.1 - 0.2, angle + 15.0, cell_size, cmy_only[0]);
        let m = dot(pos.0 - 0.25, pos.1 + 0.3, angle + 75.0, cell_size, cmy_only[1]);
        let y_ink = dot(pos.0 + 0.15, pos.1 + 0.18, angle, cell_size, cmy_only[2]);
        let black = dot(pos.0, pos.1, angle + 45.0, cell_size * 0.86, k);
        // Each ink absorbs its own channel (cyan the red, magenta the green, yellow the blue) and
        // the black plate absorbs all three, exactly as `webApplyCMYKScreenPrint` multiplies its
        // `inked` vector. Folding the four plates into one scalar would turn every saturated
        // colour near-black, because the three screens would each dim all three channels.
        let inked = [
            (1.0 - c * 0.92).clamp(0.0, 1.0),
            (1.0 - m * 0.90).clamp(0.0, 1.0),
            (1.0 - y_ink * 0.86).clamp(0.0, 1.0),
        ];
        let black_k = (1.0 - black * 0.94).clamp(0.0, 1.0);
        for channel in 0..3 {
            let ink = inked[channel] * black_k;
            p[channel] = (rgb[channel] + (ink - rgb[channel]) * 0.86).clamp(0.0, 1.0);
        }
    }
}

#[derive(Clone, Copy)]
struct Plate {
    sin: f32,
    cos: f32,
    cell: f32,
    xoff: f32,
    yoff: f32,
}

impl Plate {
    fn new(angle_degrees: f32, cell_size: f32, xoff: f32, yoff: f32) -> Self {
        let angle = angle_degrees * PI / 180.0;
        let (sin, cos) = angle.sin_cos();
        Self { sin, cos, cell: cell_size.max(1.0), xoff, yoff }
    }

    #[inline(always)]
    fn coverage(&self, pos_x: f32, pos_y: f32, ink: f32) -> f32 {
        let x = pos_x + self.xoff;
        let y = pos_y + self.yoff;
        let rotated = (x * self.cos - y * self.sin, x * self.sin + y * self.cos);
        let cx = fract01(rotated.0 / self.cell) - 0.5;
        let cy = fract01(rotated.1 / self.cell) - 0.5;
        let radius = ink.clamp(0.0, 1.0).sqrt() * 0.62;
        let distance = (cx * cx + cy * cy).sqrt();
        let edge = radius + 0.055;
        if distance <= radius {
            1.0
        } else if distance >= edge {
            0.0
        } else {
            let t = (distance - radius) / (edge - radius);
            1.0 - t * t * (3.0 - 2.0 * t)
        }
    }
}

/// C3's `webAdjustCMYKInkBySaturation` with the already-normalised strength.
#[inline(always)]
fn ink_strength_amt(ink: f32, amount: f32) -> f32 {
    let base = ink.clamp(0.0, 1.0);
    if amount >= 0.0 { base + (1.0 - base) * (amount * (1.0 - base * 0.35)) } else { base * (1.0 + amount) }
}

#[inline(always)]
fn apply_px(rgb: [f32; 3], amount: [f32; 4], plates: &[Plate; 4], pos_x: f32, pos_y: f32) -> [f32; 3] {
    let cmy = [1.0 - rgb[0].clamp(0.0, 1.0), 1.0 - rgb[1].clamp(0.0, 1.0), 1.0 - rgb[2].clamp(0.0, 1.0)];
    let mut k = cmy[0].min(cmy[1]).min(cmy[2]);
    let cmy_only = [
        ink_strength_amt((cmy[0] - k) / (1.0 - k).max(1e-4), amount[0]),
        ink_strength_amt((cmy[1] - k) / (1.0 - k).max(1e-4), amount[1]),
        ink_strength_amt((cmy[2] - k) / (1.0 - k).max(1e-4), amount[2]),
    ];
    k = ink_strength_amt(k.clamp(0.0, 1.0), amount[3]);
    let c = plates[0].coverage(pos_x, pos_y, cmy_only[0]);
    let m = plates[1].coverage(pos_x, pos_y, cmy_only[1]);
    let y_ink = plates[2].coverage(pos_x, pos_y, cmy_only[2]);
    let black = plates[3].coverage(pos_x, pos_y, k);
    let inked = [
        (1.0 - c * 0.92).clamp(0.0, 1.0),
        (1.0 - m * 0.90).clamp(0.0, 1.0),
        (1.0 - y_ink * 0.86).clamp(0.0, 1.0),
    ];
    let black_k = (1.0 - black * 0.94).clamp(0.0, 1.0);
    [
        (rgb[0] + (inked[0] * black_k - rgb[0]) * 0.86).clamp(0.0, 1.0),
        (rgb[1] + (inked[1] * black_k - rgb[1]) * 0.86).clamp(0.0, 1.0),
        (rgb[2] + (inked[2] * black_k - rgb[2]) * 0.86).clamp(0.0, 1.0),
    ]
}

#[inline(always)]
fn coverage_vec<S: fearless_simd::Simd>(simd: S, plate: &Plate, pos_x: S::f32s, pos_y: S::f32s, ink: S::f32s) -> S::f32s {
    use fearless_simd::prelude::*;
    let f = |v: f32| S::f32s::splat(simd, v);
    let x = pos_x + f(plate.xoff);
    let y = pos_y + f(plate.yoff);
    let rotated = (x * f(plate.cos) - y * f(plate.sin), x * f(plate.sin) + y * f(plate.cos));
    let qx = rotated.0 / f(plate.cell);
    let qy = rotated.1 / f(plate.cell);
    let cx = (qx - qx.floor()) - f(0.5);
    let cy = (qy - qy.floor()) - f(0.5);
    let radius = ink.max(f(0.0)).min(f(1.0)).sqrt() * f(0.62);
    let distance = (cx * cx + cy * cy).sqrt();
    let edge = radius + f(0.055);
    let t = (distance - radius) / (edge - radius);
    let aa = f(1.0) - t * t * (f(3.0) - f(2.0) * t);
    let outside = distance.simd_ge(edge).select(f(0.0), aa);
    distance.simd_le(radius).select(f(1.0), outside)
}

#[inline(always)]
fn coverage_uniform_vec<S: fearless_simd::Simd>(simd: S, plate: &Plate, pos_x: S::f32s, pos_y: S::f32s, radius: S::f32s) -> S::f32s {
    use fearless_simd::prelude::*;
    let f = |v: f32| S::f32s::splat(simd, v);
    let x = pos_x + f(plate.xoff);
    let y = pos_y + f(plate.yoff);
    let rotated = (x * f(plate.cos) - y * f(plate.sin), x * f(plate.sin) + y * f(plate.cos));
    let qx = rotated.0 / f(plate.cell);
    let qy = rotated.1 / f(plate.cell);
    let cx = (qx - qx.floor()) - f(0.5);
    let cy = (qy - qy.floor()) - f(0.5);
    let distance = (cx * cx + cy * cy).sqrt();
    let edge = radius + f(0.055);
    let t = (distance - radius) / (edge - radius);
    let aa = f(1.0) - t * t * (f(3.0) - f(2.0) * t);
    let outside = distance.simd_ge(edge).select(f(0.0), aa);
    distance.simd_le(radius).select(f(1.0), outside)
}

#[inline(always)]
fn cmyk_uniform_radii(amount: [f32; 4], rgb: [f32; 3]) -> [f32; 4] {
    let cmy = [1.0 - rgb[0].clamp(0.0, 1.0), 1.0 - rgb[1].clamp(0.0, 1.0), 1.0 - rgb[2].clamp(0.0, 1.0)];
    let mut k = cmy[0].min(cmy[1]).min(cmy[2]);
    let denom = (1.0 - k).max(1e-4);
    let cmy_only = [
        ink_strength_amt((cmy[0] - k) / denom, amount[0]),
        ink_strength_amt((cmy[1] - k) / denom, amount[1]),
        ink_strength_amt((cmy[2] - k) / denom, amount[2]),
    ];
    k = ink_strength_amt(k.clamp(0.0, 1.0), amount[3]);
    [
        cmy_only[0].clamp(0.0, 1.0).sqrt() * 0.62,
        cmy_only[1].clamp(0.0, 1.0).sqrt() * 0.62,
        cmy_only[2].clamp(0.0, 1.0).sqrt() * 0.62,
        k.clamp(0.0, 1.0).sqrt() * 0.62,
    ]
}

#[inline(always)]
fn cmyk_uniform_simd<S: fearless_simd::Simd, const BPP: usize>(simd: S, reg: &mut super::quantized::U8Region<'_>, plates: &[Plate; 4], radii: [f32; 4], rgb: [f32; 3]) {
    use fearless_simd::prelude::*;
    let f = |v: f32| S::f32s::splat(simd, v);
    let n = S::f32s::N;
    let radii = radii.map(|r| f(r));
    let (r, g, b) = (f(rgb[0]), f(rgb[1]), f(rgb[2]));
    let (stride, w, h) = (reg.stride, reg.w, reg.h);
    let (rx0, ry0, doc_x, doc_y) = (reg.x0, reg.y0, reg.doc_x, reg.doc_y);
    let lane = S::f32s::from_fn(simd, |i| i as f32 + 0.5);
    let c92 = f(0.92);
    let c90 = f(0.90);
    let c86 = f(0.86);
    let c94 = f(0.94);
    let zero = f(0.0);
    let one = f(1.0);
    for ry in 0..h {
        let start = ((ry0 + ry) * stride + rx0) * BPP;
        let row = &mut reg.data[start..start + w * BPP];
        let pos_y = f(((doc_y + ry as i32) as f32) + 0.5);
        let mut rx = 0;
        while rx < w {
            if rx + n > w {
                rx = w - n;
            }
            let block_start = rx * BPP;
            let block_end = block_start + n * BPP;
            let pos_x = S::f32s::splat(simd, (doc_x + rx as i32) as f32) + lane;
            let c = coverage_uniform_vec(simd, &plates[0], pos_x, pos_y, radii[0]);
            let m = coverage_uniform_vec(simd, &plates[1], pos_x, pos_y, radii[1]);
            let y_ink = coverage_uniform_vec(simd, &plates[2], pos_x, pos_y, radii[2]);
            let black = coverage_uniform_vec(simd, &plates[3], pos_x, pos_y, radii[3]);
            let inked = [one - c * c92, one - m * c90, one - y_ink * c86];
            let black_k = one - black * c94;
            let out = [
                (r + (inked[0] * black_k - r) * c86).max(zero).min(one),
                (g + (inked[1] * black_k - g) * c86).max(zero).min(one),
                (b + (inked[2] * black_k - b) * c86).max(zero).min(one),
            ];
            let enc = |v| v * f(255.0) + f(0.5);
            let u0 = S::u32s::truncate_from(enc(out[0]));
            let u1 = S::u32s::truncate_from(enc(out[1]));
            let u2 = S::u32s::truncate_from(enc(out[2]));
            let a0 = u0.as_slice();
            let a1 = u1.as_slice();
            let a2 = u2.as_slice();
            for (i, px) in row[block_start..block_end].chunks_exact_mut(BPP).enumerate() {
                px[0] = a0[i] as u8;
                px[1] = a1[i] as u8;
                px[2] = a2[i] as u8;
            }
            rx += n;
        }
    }
}

#[inline(always)]
fn ink_strength_vec<S: fearless_simd::Simd>(simd: S, ink: S::f32s, amount: f32) -> S::f32s {
    use fearless_simd::prelude::*;
    let f = |v: f32| S::f32s::splat(simd, v);
    let base = ink.max(f(0.0)).min(f(1.0));
    if amount == 0.0 {
        return base;
    }
    if amount > 0.0 {
        base + (f(1.0) - base) * (f(amount) * (f(1.0) - base * f(0.35)))
    } else {
        base * f(1.0 + amount)
    }
}

#[inline(always)]
fn apply_px_vec<S: fearless_simd::Simd>(simd: S, rgb: [S::f32s; 3], amount: [f32; 4], plates: &[Plate; 4], pos_x: S::f32s, pos_y: S::f32s) -> [S::f32s; 3] {
    use fearless_simd::prelude::*;
    let f = |v: f32| S::f32s::splat(simd, v);
    let cmy = [f(1.0) - rgb[0].max(f(0.0)).min(f(1.0)), f(1.0) - rgb[1].max(f(0.0)).min(f(1.0)), f(1.0) - rgb[2].max(f(0.0)).min(f(1.0))];
    let mut k = cmy[0].min(cmy[1]).min(cmy[2]);
    let denom = (f(1.0) - k).max(f(1e-4));
    let cmy_only = [
        ink_strength_vec(simd, (cmy[0] - k) / denom, amount[0]),
        ink_strength_vec(simd, (cmy[1] - k) / denom, amount[1]),
        ink_strength_vec(simd, (cmy[2] - k) / denom, amount[2]),
    ];
    k = ink_strength_vec(simd, k.max(f(0.0)).min(f(1.0)), amount[3]);
    let c = coverage_vec(simd, &plates[0], pos_x, pos_y, cmy_only[0]);
    let m = coverage_vec(simd, &plates[1], pos_x, pos_y, cmy_only[1]);
    let y_ink = coverage_vec(simd, &plates[2], pos_x, pos_y, cmy_only[2]);
    let black = coverage_vec(simd, &plates[3], pos_x, pos_y, k);
    let inked = [
        f(1.0) - c * f(0.92),
        f(1.0) - m * f(0.90),
        f(1.0) - y_ink * f(0.86),
    ];
    let black_k = f(1.0) - black * f(0.94);
    [
        (rgb[0] + (inked[0] * black_k - rgb[0]) * f(0.86)).max(f(0.0)).min(f(1.0)),
        (rgb[1] + (inked[1] * black_k - rgb[1]) * f(0.86)).max(f(0.0)).min(f(1.0)),
        (rgb[2] + (inked[2] * black_k - rgb[2]) * f(0.86)).max(f(0.0)).min(f(1.0)),
    ]
}

/// 8-bit RGB/RGBA destructive fast path: evaluates [`apply`] directly on the tile bytes.
pub(super) fn apply_u8(reg: &mut super::quantized::U8Region<'_>, dot_size: f32, angle: f32, strengths: [f32; 4]) {
    let cell_size = dot_size.clamp(2.0, 96.0);
    let plates = [
        Plate::new(angle + 15.0, cell_size, 0.35, -0.2),
        Plate::new(angle + 75.0, cell_size, -0.25, 0.3),
        Plate::new(angle, cell_size, 0.15, 0.18),
        Plate::new(angle + 45.0, cell_size * 0.86, 0.0, 0.0),
    ];
    let amount = strengths.map(|a| (a / 100.0).clamp(-1.0, 1.0));
    let dec = super::quantized::decode_table();
    let (bpp, stride, w, h) = (reg.bpp, reg.stride, reg.w, reg.h);
    if (bpp == 3 || bpp == 4) && w > 0 && h > 0 {
        let (rx0, ry0) = (reg.x0, reg.y0);
        let level = fearless_simd::Level::new();
        if bpp == 4 {
            let base = (ry0 * stride + rx0) * 4;
            let first = [reg.data[base], reg.data[base + 1], reg.data[base + 2]];
            let mut opaque = true;
            let mut uniform = true;
            'scan: for ry in 0..h {
                let start = ((ry0 + ry) * stride + rx0) * 4;
                let row = &reg.data[start..start + w * 4];
                for px in row.chunks_exact(4) {
                    if px[3] == 0 {
                        opaque = false;
                    }
                    if uniform && (px[0] != first[0] || px[1] != first[1] || px[2] != first[2]) {
                        uniform = false;
                    }
                    if !opaque && !uniform {
                        break 'scan;
                    }
                }
            }
            if uniform && opaque && w >= 8 {
                let rgb = [dec[first[0] as usize], dec[first[1] as usize], dec[first[2] as usize]];
                let radii = cmyk_uniform_radii(amount, rgb);
                fearless_simd::dispatch!(level, simd => cmyk_uniform_simd::<_, 4>(simd, reg, &plates, radii, rgb));
                return;
            }
            if opaque {
                fearless_simd::dispatch!(level, simd => cmyk_rows_simd::<_, 4, true>(simd, reg, &plates, amount, dec));
            } else {
                fearless_simd::dispatch!(level, simd => cmyk_rows_simd::<_, 4, false>(simd, reg, &plates, amount, dec));
            }
        } else {
            let base = (ry0 * stride + rx0) * 3;
            let first = [reg.data[base], reg.data[base + 1], reg.data[base + 2]];
            let mut uniform = true;
            if w >= 8 {
                'scan: for ry in 0..h {
                    let start = ((ry0 + ry) * stride + rx0) * 3;
                    let row = &reg.data[start..start + w * 3];
                    for px in row.chunks_exact(3) {
                        if px[0] != first[0] || px[1] != first[1] || px[2] != first[2] {
                            uniform = false;
                            break 'scan;
                        }
                    }
                }
                if uniform {
                    let rgb = [dec[first[0] as usize], dec[first[1] as usize], dec[first[2] as usize]];
                    let radii = cmyk_uniform_radii(amount, rgb);
                    fearless_simd::dispatch!(level, simd => cmyk_uniform_simd::<_, 3>(simd, reg, &plates, radii, rgb));
                    return;
                }
            }
            fearless_simd::dispatch!(level, simd => cmyk_rows_simd::<_, 3, true>(simd, reg, &plates, amount, dec));
        }
        return;
    }
}

#[inline(always)]
fn cmyk_rows_simd<S: fearless_simd::Simd, const BPP: usize, const OPAQUE: bool>(simd: S, reg: &mut super::quantized::U8Region<'_>, plates: &[Plate; 4], amount: [f32; 4], dec: &'static [f32; 256]) {
    use fearless_simd::prelude::*;
    let (stride, w, h) = (reg.stride, reg.w, reg.h);
    let (rx0, ry0, doc_x, doc_y) = (reg.x0, reg.y0, reg.doc_x, reg.doc_y);
    let n = S::f32s::N;
    let lane = S::f32s::from_fn(simd, |i| i as f32 + 0.5);
    for ry in 0..h {
        let start = ((ry0 + ry) * stride + rx0) * BPP;
        let row = &mut reg.data[start..start + w * BPP];
        let pos_y_scalar = ((doc_y + ry as i32) as f32) + 0.5;
        let pos_y = S::f32s::splat(simd, pos_y_scalar);
        let mut rx = 0;
        while rx + n <= w {
            let block_start = rx * BPP;
            let block_end = block_start + n * BPP;
            if !OPAQUE {
                if BPP == 4 && row[block_start..block_end].chunks_exact(4).any(|px| px[3] == 0) {
                    for (i, px) in row[block_start..block_end].chunks_exact_mut(BPP).enumerate() {
                        let x = doc_x + (rx + i) as i32;
                        let out = apply_px([dec[px[0] as usize], dec[px[1] as usize], dec[px[2] as usize]], amount, plates, x as f32 + 0.5, pos_y_scalar);
                        px[0] = super::quantized::q8(out[0]);
                        px[1] = super::quantized::q8(out[1]);
                        px[2] = super::quantized::q8(out[2]);
                    }
                    rx += n;
                    continue;
                }
            }
            let block = &row[block_start..block_end];
            let r = S::f32s::from_fn(simd, |i| dec[block[i * BPP] as usize]);
            let g = S::f32s::from_fn(simd, |i| dec[block[i * BPP + 1] as usize]);
            let b = S::f32s::from_fn(simd, |i| dec[block[i * BPP + 2] as usize]);
            let pos_x = S::f32s::splat(simd, (doc_x + rx as i32) as f32) + lane;
            let out = apply_px_vec(simd, [r, g, b], amount, plates, pos_x, pos_y);
            let enc = |v| v * S::f32s::splat(simd, 255.0) + S::f32s::splat(simd, 0.5);
            let u0 = S::u32s::truncate_from(enc(out[0]));
            let u1 = S::u32s::truncate_from(enc(out[1]));
            let u2 = S::u32s::truncate_from(enc(out[2]));
            let a0 = u0.as_slice();
            let a1 = u1.as_slice();
            let a2 = u2.as_slice();
            for (i, px) in row[block_start..block_end].chunks_exact_mut(BPP).enumerate() {
                px[0] = a0[i] as u8;
                px[1] = a1[i] as u8;
                px[2] = a2[i] as u8;
            }
            rx += n;
        }
        while rx < w {
            let px = &mut row[rx * BPP..rx * BPP + BPP];
            if !(BPP == 4 && !OPAQUE && px[3] == 0) {
                let x = doc_x + rx as i32;
                let out = apply_px([dec[px[0] as usize], dec[px[1] as usize], dec[px[2] as usize]], amount, plates, x as f32 + 0.5, pos_y_scalar);
                px[0] = super::quantized::q8(out[0]);
                px[1] = super::quantized::q8(out[1]);
                px[2] = super::quantized::q8(out[2]);
            }
            rx += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_geom::Rect;

    #[test]
    fn a_screen_print_turns_a_flat_grey_into_a_dot_pattern() {
        let mut buf = Buffer { rect: Rect { x0: 0, y0: 0, x1: 16, y1: 16 }, px: vec![[0.5, 0.5, 0.5, 1.0]; 256] };
        apply(&mut buf, 6.0, 15.0, [0.0; 4]);
        let dark = buf.px.iter().filter(|p| p[0] < 0.45).count();
        let light = buf.px.iter().filter(|p| p[0] > 0.55).count();
        assert!(dark > 0 && light > 0, "a screen keeps dots and paper apart");
        // The print is bimodal — ink where the dots land, paper between them — rather than the
        // flat grey it started from. (The four ink screens sit at 0/15/45/75°, so the four lattices
        // only repeat together over a very long period; the ink/paper split is what a screen means.)
        let near_paper = buf.px.iter().filter(|p| p[0] > 0.85).count();
        let near_ink = buf.px.iter().filter(|p| p[0] < 0.2).count();
        assert!(near_paper + near_ink > buf.px.len() / 2, "most pixels are ink or paper: {near_paper} + {near_ink}");
    }

    #[test]
    fn a_negative_strength_thins_the_ink() {
        let mut strong = Buffer { rect: Rect { x0: 0, y0: 0, x1: 8, y1: 8 }, px: vec![[0.2, 0.2, 0.2, 1.0]; 64] };
        let mut thin = strong.clone();
        apply(&mut strong, 4.0, 0.0, [100.0; 4]);
        apply(&mut thin, 4.0, 0.0, [-100.0; 4]);
        let sum = |b: &Buffer| b.px.iter().map(|p| p[0]).sum::<f32>();
        assert!(sum(&strong) < sum(&thin), "raising the ink darkens the print");
    }
}
