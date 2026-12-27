//! Byte-domain Replace Color for 8-bit RGB tiles: the same HSL shift and colour-range mask as
//! `algo::tone::replace_color_masked` / `algo::selection::color_range(_samples)`, evaluated on
//! tile bytes, caching the per-colour result for repeated colours.

use photocraft_compose::adjust::U8Region;

#[inline(always)]
fn hue(c: [f32; 3], mx: f32, d: f32) -> f32 {
    if d <= 0.0 {
        return 0.0;
    }
    let h = if mx == c[0] {
        ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if mx == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    };
    h / 6.0
}

#[inline(always)]
fn rgb_to_hsl(c: [f32; 3]) -> [f32; 3] {
    let (mx, mn) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
    let d = mx - mn;
    let l = (mx + mn) / 2.0;
    let s = if d <= 0.0 { 0.0 } else { d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-7) };
    [hue(c, mx, d), s.clamp(0.0, 1.0), l]
}

#[inline(always)]
fn from_hcm(h: f32, chroma: f32, m: f32) -> [f32; 3] {
    let hp = h.rem_euclid(1.0) * 6.0;
    let x = chroma * (1.0 - (hp.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match hp as i32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    [r + m, g + m, b + m]
}

#[inline(always)]
fn hsl_to_rgb(c: [f32; 3]) -> [f32; 3] {
    let chroma = (1.0 - (2.0 * c[2] - 1.0).abs()) * c[1];
    from_hcm(c[0], chroma, c[2] - chroma / 2.0)
}

#[inline(always)]
fn enc(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

const CACHE: usize = 2048;

#[derive(Clone, Copy)]
struct Ent {
    key: u32,
    mask: f32,
    o: [f32; 3],
}

#[inline(always)]
fn slot(key: u32) -> usize {
    (key.wrapping_mul(0x9E37_79B1) >> 21) as usize & (CACHE - 1)
}

#[inline(always)]
fn lookup_or_compute(cache: &mut [Ent; CACHE], key: u32, compute: impl FnOnce() -> (f32, [f32; 3])) -> (f32, [f32; 3]) {
    let mut idx = slot(key);
    loop {
        let e = &cache[idx];
        if e.key == key {
            return (e.mask, e.o);
        }
        if e.key == u32::MAX {
            let (mask, o) = compute();
            cache[idx] = Ent { key, mask, o };
            return (mask, o);
        }
        idx = (idx + 1) & (CACHE - 1);
    }
}

fn shifted(c: [f32; 3], hue: f32, saturation: f32, lightness: f32) -> [f32; 3] {
    let [hh, ss, ll] = rgb_to_hsl(c);
    let s = if saturation >= 0.0 { ss + (1.0 - ss) * saturation / 100.0 } else { ss * (1.0 + saturation / 100.0) };
    let l = if lightness >= 0.0 { ll + (1.0 - ll) * lightness / 100.0 } else { ll * (1.0 + lightness / 100.0) };
    hsl_to_rgb([(hh + hue / 360.0).rem_euclid(1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0)])
}

/// Single-colour Replace Color (no localization).
pub fn single(reg: &mut U8Region, color: [f32; 3], fuzz: f32, hue: f32, saturation: f32, lightness: f32) {
    let f = fuzz.max(0.0) + 1.0;
    let bpp = reg.bpp;
    let stride = reg.stride * bpp;
    let mut cache = [Ent { key: u32::MAX, mask: 0.0, o: [0.0; 3] }; CACHE];
    for ry in 0..reg.h {
        let row_start = (reg.y0 + ry) * stride + reg.x0 * bpp;
        let row = &mut reg.data[row_start..row_start + reg.w * bpp];
        for p in row.chunks_exact_mut(bpp) {
            if bpp == 4 && p[3] == 0 {
                continue;
            }
            let (r, g, b) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
            let key = (p[0] as u32) | ((p[1] as u32) << 8) | ((p[2] as u32) << 16);
            let (k, o) = lookup_or_compute(&mut cache, key, || {
                let d = ((r - color[0]).abs() * 255.0).max((g - color[1]).abs() * 255.0).max((b - color[2]).abs() * 255.0);
                let k = (1.0 - d / f).clamp(0.0, 1.0);
                let o = if k > 0.0 { shifted([r, g, b], hue, saturation, lightness) } else { [r, g, b] };
                (k, o)
            });
            if k > 0.0 {
                p[0] = enc(r + (o[0] - r) * k);
                p[1] = enc(g + (o[1] - g) * k);
                p[2] = enc(b + (o[2] - b) * k);
            }
        }
    }
}

/// Localized Replace Color: one colour, fading with distance from the eyedropper points.
pub fn localized(
    reg: &mut U8Region,
    color: [f32; 3],
    fuzz: f32,
    hue: f32,
    saturation: f32,
    lightness: f32,
    radius: f32,
    origin: [f32; 2],
    points: &[(f32, f32)],
) {
    let f = fuzz.max(0.0) + 1.0;
    let bpp = reg.bpp;
    let stride = reg.stride * bpp;
    let rmax = radius.max(1.0);
    let mut cache = [Ent { key: u32::MAX, mask: 0.0, o: [0.0; 3] }; CACHE];
    for ry in 0..reg.h {
        let y = (reg.doc_y + ry as i32) as f32 - origin[1];
        let row_start = (reg.y0 + ry) * stride + reg.x0 * bpp;
        let row = &mut reg.data[row_start..row_start + reg.w * bpp];
        for (x, p) in row.chunks_exact_mut(bpp).enumerate() {
            if bpp == 4 && p[3] == 0 {
                continue;
            }
            let (r, g, b) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
            let key = (p[0] as u32) | ((p[1] as u32) << 8) | ((p[2] as u32) << 16);
            let (base, o) = lookup_or_compute(&mut cache, key, || {
                let d = ((r - color[0]).abs() * 255.0).max((g - color[1]).abs() * 255.0).max((b - color[2]).abs() * 255.0);
                let k = (1.0 - d / f).clamp(0.0, 1.0);
                let o = if k > 0.0 { shifted([r, g, b], hue, saturation, lightness) } else { [r, g, b] };
                (k, o)
            });
            if base <= 0.0 {
                continue;
            }
            let xf = (reg.doc_x + x as i32) as f32 - origin[0];
            let mut near = 0.0f32;
            for &(sx, sy) in points {
                let dist = ((xf - sx).powi(2) + (y - sy).powi(2)).sqrt();
                near = near.max((1.0 - dist / rmax).clamp(0.0, 1.0));
            }
            let k = base * near;
            if k > 0.0 {
                p[0] = enc(r + (o[0] - r) * k);
                p[1] = enc(g + (o[1] - g) * k);
                p[2] = enc(b + (o[2] - b) * k);
            }
        }
    }
}
/// Replace Color shift weighted by a precomputed coverage mask (one value per tile pixel, row-major).
pub fn masked(reg: &mut U8Region, mask: &[f32], hue: f32, saturation: f32, lightness: f32) {
    let bpp = reg.bpp;
    let stride = reg.stride * bpp;
    let mut cache = [Ent { key: u32::MAX, mask: 0.0, o: [0.0; 3] }; CACHE];
    for ry in 0..reg.h {
        let row_start = (reg.y0 + ry) * stride + reg.x0 * bpp;
        let row = &mut reg.data[row_start..row_start + reg.w * bpp];
        for (x, p) in row.chunks_exact_mut(bpp).enumerate() {
            let k = mask[ry * reg.w + x];
            if k <= 0.0 {
                continue;
            }
            let (r, g, b) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
            let key = (p[0] as u32) | ((p[1] as u32) << 8) | ((p[2] as u32) << 16);
            let (_, o) = lookup_or_compute(&mut cache, key, || (1.0, shifted([r, g, b], hue, saturation, lightness)));
            p[0] = enc(r + (o[0] - r) * k);
            p[1] = enc(g + (o[1] - g) * k);
            p[2] = enc(b + (o[2] - b) * k);
        }
    }
}