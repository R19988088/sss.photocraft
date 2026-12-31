//! 8-bit RGB/RGBA fast path for the point adjustments: evaluate the same formulas as
//! [`super::apply_in`] directly on the tile's bytes, with no float RGBA copy of the image and
//! with a byte-domain encode for the expensive tone curves.

use super::color::{

    VIBRANCE_BOOST, VIBRANCE_GREY, bayer4, black_white_gray, colorize_saturation, gradient, hue_range_tables, hue_saturation_in, lut3d_sample_fast, photo_filter_matrix,
    range_lightness, rgb_to_hsl, selective_color_weights, vibrance_skin,
};
use super::tone::lut;
use super::{Adjustment, ColorMode, SampleType, Transfer, mat3_mul};
use std::sync::OnceLock;

/// An 8-bit RGB/RGBA region inside a tile buffer: `data` has `stride` pixels per row and `bpp`
/// bytes per pixel; the region to adjust starts at pixel `(x0, y0)` in the buffer and is `w × h`
/// pixels; `doc_x`, `doc_y` are the document coordinates of the region's top-left pixel.
pub struct U8Region<'a> {
    pub data: &'a mut [u8],
    pub stride: usize,
    pub bpp: usize,
    pub x0: usize,
    pub y0: usize,
    pub w: usize,
    pub h: usize,
    pub doc_x: i32,
    pub doc_y: i32,
}

#[inline]
pub(super) fn decode_table() -> &'static [f32; 256] {
    static T: OnceLock<[f32; 256]> = OnceLock::new();
    T.get_or_init(|| std::array::from_fn(|i| i as f32 / 255.0))
}

/// Engine byte encoding of a normalised value: same as `write_sample` for U8.
#[inline]
pub(super) fn q8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

// ---------------------------------------------------------------------------------------------
// Fast scalar pow/exp in f32 (~1e-7 relative; a handful of cycles) for the heavy kernels.

#[inline(always)]
fn exp2_f32(x: f32) -> f32 {
    if x < -126.0 {
        return 0.0;
    }
    let x = x.min(127.0);
    let n = (x + 0.5).floor();
    let f = x - n;
    let p = 1.0
        + f * (0.693_147_18
            + f * (0.240_226_5
                + f * (0.055_504_11
                    + f * (0.009_618_129
                        + f * (0.001_333_355_8
                            + f * (0.000_154_035_3 + f * (1.525_273_4e-5 + f * 1.321_548_7e-6)))))));
    let scale = f32::from_bits((((n as i32) + 127) << 23) as u32);
    p * scale
}

#[inline(always)]
fn log2_f32(x: f32) -> f32 {
    let bits = x.to_bits();
    let mut e = (((bits >> 23) & 0xff) as i32 - 127) as f32;
    let mut m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    if m > 1.414_213_5 {
        m *= 0.5;
        e += 1.0;
    }
    let z = (m - 1.0) / (m + 1.0);
    let z2 = z * z;
    let s = z * (1.0 + z2 * (0.333_333_34 + z2 * (0.2 + z2 * (0.142_857_14 + z2 * 0.111_111_11))));
    e + s * 2.885_390_1
}

/// `x.powf(p)` for `x >= 0`, fast f32 approximation.
#[inline(always)]
fn fast_pow_f32(x: f32, p: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if p == 1.0 {
        return x;
    }
    if x == 1.0 {
        return 1.0;
    }
    exp2_f32(log2_f32(x) * p)
}

/// `x.exp()`, fast f32 approximation for a moderate range.
#[inline(always)]
fn fast_exp_f32(x: f32) -> f32 {
    if x < -87.0 {
        return 0.0;
    }
    if x > 88.7 {
        return f32::INFINITY;
    }
    exp2_f32(x * 1.442_695)
}

// ---------------------------------------------------------------------------------------------
// sRGB encode byte thresholds: byte `k` comes out when `linear_to_srgb(lin)` rounds to `k`,
// i.e. `lin` lies between the inverse-sRGB images of (k ± 0.5) / 255.

struct SrgbThresholds {
    /// `t[k]` = linear value where the encoded output crosses (k - 0.5) / 255, k = 1..=255.
    /// `t[0]` = -inf, `t[256]` = +inf.
    t: [f32; 257],
}

fn srgb_thresholds() -> &'static SrgbThresholds {
    static T: OnceLock<SrgbThresholds> = OnceLock::new();
    T.get_or_init(|| {
        let inv = |e: f64| -> f64 {
            if e <= 0.04045 {
                e / 12.92
            } else {
                ((e + 0.055) / 1.055).powf(2.4)
            }
        };
        let mut t = [0.0f32; 257];
        t[0] = f32::NEG_INFINITY;
        for (k, slot) in t.iter_mut().enumerate().take(256).skip(1) {
            let e = (k as f64 - 0.5) / 255.0;
            *slot = inv(e) as f32;
        }
        t[256] = f32::INFINITY;
        SrgbThresholds { t }
    })
}

/// Encodes linear `lin >= 0` to its 8-bit sRGB byte, resolving the rare pixel near a rounding
/// boundary with the exact `linear_to_srgb` so the result is always byte-identical to
/// `q8(Transfer::Srgb.encode(lin))`.
#[inline]
fn srgb_byte_fast(lin: f32, transfer: Transfer, margin: f32) -> Option<u8> {
    if !lin.is_finite() {
        return Some(q8(transfer.encode(lin)));
    }
    if lin <= 0.0 {
        return Some(0);
    }
    if lin >= 1.0 {
        return Some(255);
    }
    if transfer != Transfer::Srgb {
        return Some(q8(transfer.encode(lin)));
    }
    let t = &srgb_thresholds().t;
    let (mut lo, mut hi) = (0usize, 256usize);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if t[mid] <= lin {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let k = lo;
    let m = margin.max(1e-8);
    let safe = (k == 0 || lin - t[k] > m) && (k == 255 || t[k + 1] - lin > m);
    safe.then_some(k as u8)
}

#[inline]
fn encode_srgb_byte(lin: f32, transfer: Transfer) -> u8 {
    match srgb_byte_fast(lin, transfer, 1e-8) {
        Some(k) => k,
        None => q8(transfer.encode(lin)),
    }
}

/// Fast encode of linear `lin` back to the encoded f32 domain for use inside a kernel chain.
#[inline]
fn encode_srgb_f32_fast(lin: f32) -> f32 {
    let lin = lin.max(0.0);
    if lin <= 0.003_130_8 {
        return lin * 12.92;
    }
    let p = fast_pow_f32(lin, 1.0 / 2.4);
    1.055 * p - 0.055
}

#[inline]
fn near_byte_edge(v: f32) -> bool {
    let x = v.clamp(0.0, 1.0) * 255.0 + 0.5;
    let f = x - x.floor();
    f < 2e-4 || f > 1.0 - 2e-4
}

// ---------------------------------------------------------------------------------------------

#[inline(always)]
fn trilinear_chan(lut: &[f32], base: usize, sg: usize, sb: usize, k: usize, fr: f32, fg: f32, fb: f32) -> f32 {
    let v000 = lut[base + k];
    let v100 = lut[base + 3 + k];
    let v010 = lut[base + sg + k];
    let v110 = lut[base + sg + 3 + k];
    let v001 = lut[base + sb + k];
    let v101 = lut[base + sb + 3 + k];
    let v011 = lut[base + sg + sb + k];
    let v111 = lut[base + sg + sb + 3 + k];
    let c00 = v000 + (v100 - v000) * fr;
    let c10 = v010 + (v110 - v010) * fr;
    let c01 = v001 + (v101 - v001) * fr;
    let c11 = v011 + (v111 - v011) * fr;
    let x0 = c00 + (c10 - c00) * fg;
    let x1 = c01 + (c11 - c01) * fg;
    x0 + (x1 - x0) * fb
}

#[inline(always)]#[inline(always)]
fn lum_local(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

#[inline(always)]
fn set_lum_local(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum_local(c);
    let c = [c[0] + d, c[1] + d, c[2] + d];
    let l = lum_local(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    let mut out = c;
    if n < 0.0 {
        let d = l - n;
        for v in &mut out {
            *v = if l > 0.0 && d > 0.0 { l + (*v - l) * l / d } else { l };
        }
    }
    if x > 1.0 {
        let d = x - l;
        for v in &mut out {
            *v = if l < 1.0 && d > 0.0 { l + (*v - l) * (1.0 - l) / d } else { l };
        }
    }
    out
}
/// Applies `adj` in place to the region's RGB bytes (alpha untouched) where `adj` has an 8-bit
/// RGB fast path; returns false (leaving the bytes untouched) for anything else.
pub fn apply_u8(adj: &Adjustment, reg: &mut U8Region<'_>, transfer: Transfer, depth: Option<SampleType>, mode: ColorMode) -> bool {
    if mode != ColorMode::Rgb || !matches!(reg.bpp, 3 | 4) || depth == Some(SampleType::F32) {
        return false;
    }
    let dec = decode_table();
    let bpp = reg.bpp;
    let stride = reg.stride;
    let (rx0, ry0, w, h) = (reg.x0, reg.y0, reg.w, reg.h);
    let (doc_x, doc_y) = (reg.doc_x, reg.doc_y);

    // Hot loops are expanded for 3- and 4-byte pixels so the row loop has no per-pixel alpha
    // branch or slice-length checks. Opaque 3-byte rows process four pixels per iteration so the
    // independent scalar chains overlap instead of serialising on latency.
    macro_rules! for_rows {
        (|$p:ident| $body:block) => {
            if bpp == 4 {
                for ry in 0..h {
                    let start = ((ry0 + ry) * stride + rx0) * 4;
                    let row = &mut reg.data[start..start + w * 4];
                    for $p in row.as_chunks_mut::<4>().0 {
                        if $p[3] == 0 {
                            continue;
                        }
                        $body
                    }
                }
            } else {
                for ry in 0..h {
                    let start = ((ry0 + ry) * stride + rx0) * 3;
                    let row = &mut reg.data[start..start + w * 3];
                    for $p in row.as_chunks_mut::<3>().0 {
                        $body
                    }
                }
            }
        };
    }
    macro_rules! for_rows4 {
        (|$p:ident| $body:block) => {
            if bpp == 4 {
                for ry in 0..h {
                    let start = ((ry0 + ry) * stride + rx0) * 4;
                    let row = &mut reg.data[start..start + w * 4];
                    for $p in row.as_chunks_mut::<4>().0 {
                        if $p[3] == 0 {
                            continue;
                        }
                        $body
                    }
                }
            } else {
                for ry in 0..h {
                    let start = ((ry0 + ry) * stride + rx0) * 3;
                    let row = &mut reg.data[start..start + w * 3];
                    let chunks = row.as_chunks_mut::<3>().0;
                    let n4 = chunks.len() / 4;
                    for g in chunks[..n4 * 4].chunks_exact_mut(4) {
                        let (a, rest) = g.split_at_mut(1);
                        let (b, rest) = rest.split_at_mut(1);
                        let (c, d) = rest.split_at_mut(1);
                        { let $p = &mut a[0]; $body }
                        { let $p = &mut b[0]; $body }
                        { let $p = &mut c[0]; $body }
                        { let $p = &mut d[0]; $body }
                    }
                    for $p in &mut chunks[n4 * 4..] {
                        $body
                    }
                }
            }
        };
    }

    // Per-tile cache for pure colour→colour steps: repeated RGB values reuse the computed
    // result byte-for-byte (flat colours, UI graphics, screenshots, repeated texture pixels).
    macro_rules! cached_rows {
        (|$p:ident| $body:block) => {{
            const CACH: usize = 4096;
            let mut keys = [u32::MAX; CACH];
            let mut vals = [[0u8; 3]; CACH];
            for ry in 0..h {
                let start = ((ry0 + ry) * stride + rx0) * bpp;
                let row = &mut reg.data[start..start + w * bpp];
                if bpp == 4 {
                    for p in row.as_chunks_mut::<4>().0 {
                        if p[3] == 0 {
                            continue;
                        }
                        let key = (p[0] as u32) | ((p[1] as u32) << 8) | ((p[2] as u32) << 16);
                        let ci = (key.wrapping_mul(0x9E37_79B1) >> 20) as usize & (CACH - 1);
                        if keys[ci] == key {
                            let v = vals[ci];
                            p[0] = v[0];
                            p[1] = v[1];
                            p[2] = v[2];
                        } else {
                            let mut tmp = [p[0], p[1], p[2]];
                            {
                                let $p = &mut tmp;
                                $body
                            }
                            keys[ci] = key;
                            vals[ci] = tmp;
                            p[0] = tmp[0];
                            p[1] = tmp[1];
                            p[2] = tmp[2];
                        }
                    }
                } else {
                    for p in row.as_chunks_mut::<3>().0 {
                        let key = (p[0] as u32) | ((p[1] as u32) << 8) | ((p[2] as u32) << 16);
                        let ci = (key.wrapping_mul(0x9E37_79B1) >> 20) as usize & (CACH - 1);
                        if keys[ci] == key {
                            let v = vals[ci];
                            p[0] = v[0];
                            p[1] = v[1];
                            p[2] = v[2];
                        } else {
                            let mut tmp = [p[0], p[1], p[2]];
                            {
                                let $p = &mut tmp;
                                $body
                            }
                            keys[ci] = key;
                            vals[ci] = tmp;
                            p[0] = tmp[0];
                            p[1] = tmp[1];
                            p[2] = tmp[2];
                        }
                    }
                }
            }
        }};
    }
    match adj {
        Adjustment::Threshold { level } => {
            let t = (level * 255.0).round();
            let rhs = 100.0 * t - 50.0;
            let lvl: [u32; 256] = std::array::from_fn(|b| (dec[b].clamp(0.0, 1.0) * 255.0).round() as u32);
            for_rows!(|p| {
                let s = 30 * lvl[p[0] as usize] + 59 * lvl[p[1] as usize] + 11 * lvl[p[2] as usize];
                let v = if s as f32 > rhs { 255 } else { 0 };
                p[0] = v;
                p[1] = v;
                p[2] = v;
            });
        }
        Adjustment::ChannelMixer { matrix, monochrome } => {
            let m = *matrix;
            let [r00, r01, r02, r03] = m[0];
            let [r10, r11, r12, r13] = m[1];
            let [r20, r21, r22, r23] = m[2];
            if *monochrome {
                cached_rows!(|p| {
                    let c0 = dec[p[0] as usize];
                    let c1 = dec[p[1] as usize];
                    let c2 = dec[p[2] as usize];
                    let v = q8(((r00 * c0 + r01 * c1) + r02 * c2) + r03);
                    p[0] = v;
                    p[1] = v;
                    p[2] = v;
                });
            } else {
                cached_rows!(|p| {
                    let c0 = dec[p[0] as usize];
                    let c1 = dec[p[1] as usize];
                    let c2 = dec[p[2] as usize];
                    p[0] = q8(((r00 * c0 + r01 * c1) + r02 * c2) + r03);
                    p[1] = q8(((r10 * c0 + r11 * c1) + r12 * c2) + r13);
                    p[2] = q8(((r20 * c0 + r21 * c1) + r22 * c2) + r23);
                });
            }
        }
        Adjustment::HueSaturation { hue, saturation, lightness, colorize, ranges } => {
            let table = (!*colorize && ranges.iter().any(|r| !r.is_neutral())).then(|| hue_range_tables(ranges));
            let (hue, colorize) = (*hue, *colorize);
            let sat_base = *saturation / 100.0;
            let light_base = *lightness / 100.0;
            let light_clamped = light_base.clamp(-1.0, 1.0);
            if !colorize && table.is_none() {
                let sat = sat_base.clamp(-1.0, 1.0);
                cached_rows!(|p| {
                    let c = [dec[p[0] as usize], dec[p[1] as usize], dec[p[2] as usize]];
                    let out = hue_sat_px_fast(c, hue, sat, light_clamped);
                    if near_byte_edge(out[0]) || near_byte_edge(out[1]) || near_byte_edge(out[2]) {
                        let exact = hue_saturation_in(c, hue, sat, light_clamped, false, None);
                        p[0] = q8(exact[0]);
                        p[1] = q8(exact[1]);
                        p[2] = q8(exact[2]);
                    } else {
                        p[0] = q8(out[0]);
                        p[1] = q8(out[1]);
                        p[2] = q8(out[2]);
                    }
                });
            } else {
                for_rows!(|p| {
                    let c = [dec[p[0] as usize], dec[p[1] as usize], dec[p[2] as usize]];
                    let (dh, ds, dl) = match &table {
                        Some(t) => {
                            let h0 = rgb_to_hsl(c).0;
                            (lut(&t[0], h0), lut(&t[1], h0), lut(&t[2], h0))
                        }
                        None => (0.0, 0.0, 0.0),
                    };
                    let sat = colorize_saturation((sat_base + ds).clamp(-1.0, 1.0), light_base, colorize, None);
                    let out = hue_saturation_in(c, hue + dh, sat, light_clamped, colorize, None);
                    let out = range_lightness(out, dl);
                    p[0] = q8(out[0]);
                    p[1] = q8(out[1]);
                    p[2] = q8(out[2]);
                });
            }
        }
        Adjustment::Vibrance { vibrance, saturation } => {
            let (v, s) = (*vibrance / 100.0, *saturation / 100.0);
            let vp = if v > 0.0 { v.powf(1.6) } else { 0.0 };
            let lin: [f32; 256] = std::array::from_fn(|b| transfer.decode(dec[b]));
            let srgb = transfer == Transfer::Srgb;
            if srgb {
                cached_rows!(|p| {
                    let c_lin = [lin[p[0] as usize], lin[p[1] as usize], lin[p[2] as usize]];
                    let mut l = c_lin;
                    if v != 0.0 {
                        l = vibrance_lin_fast(l, v, vp);
                    }
                    if s != 0.0 {
                        let g = VIBRANCE_GREY[0] * l[0] + VIBRANCE_GREY[1] * l[1];
                        l = l.map(|x| (g + (1.0 + s) * (x - g)).clamp(0.0, 1.0));
                    }
                    let enc = l.map(encode_srgb_f32_fast);
                    if near_byte_edge(enc[0]) || near_byte_edge(enc[1]) || near_byte_edge(enc[2]) {
                        let mut le = c_lin;
                        if v != 0.0 {
                            le = super::color::vibrance_lin_v(le, v, vp);
                        }
                        if s != 0.0 {
                            let g = VIBRANCE_GREY[0] * le[0] + VIBRANCE_GREY[1] * le[1];
                            le = le.map(|x| (g + (1.0 + s) * (x - g)).clamp(0.0, 1.0));
                        }
                        p[0] = q8(transfer.encode(le[0].clamp(0.0, 1.0)));
                        p[1] = q8(transfer.encode(le[1].clamp(0.0, 1.0)));
                        p[2] = q8(transfer.encode(le[2].clamp(0.0, 1.0)));
                    } else {
                        p[0] = q8(enc[0]);
                        p[1] = q8(enc[1]);
                        p[2] = q8(enc[2]);
                    }
                });
            } else {
                for_rows!(|p| {
                    let mut l = [lin[p[0] as usize], lin[p[1] as usize], lin[p[2] as usize]];
                    if v != 0.0 {
                        l = super::color::vibrance_lin_v(l, v, vp);
                    }
                    if s != 0.0 {
                        let g = VIBRANCE_GREY[0] * l[0] + VIBRANCE_GREY[1] * l[1];
                        l = l.map(|x| (g + (1.0 + s) * (x - g)).clamp(0.0, 1.0));
                    }
                    p[0] = q8(transfer.encode(l[0].clamp(0.0, 1.0)));
                    p[1] = q8(transfer.encode(l[1].clamp(0.0, 1.0)));
                    p[2] = q8(transfer.encode(l[2].clamp(0.0, 1.0)));
                });
            }
        }        Adjustment::PhotoFilter { color, density, preserve_luminosity } => {
            let m = photo_filter_matrix(*color, *density, false);
            let set_lum = *preserve_luminosity;
            let lin: [f32; 256] = std::array::from_fn(|b| transfer.decode(dec[b]));
            let srgb = transfer == Transfer::Srgb;
            if srgb {
                cached_rows!(|p| {
                    let c = [dec[p[0] as usize], dec[p[1] as usize], dec[p[2] as usize]];
                    let lc = [lin[p[0] as usize], lin[p[1] as usize], lin[p[2] as usize]];
                    let fl = mat3_mul(&m, lc);
                    let f = fl.map(encode_srgb_f32_fast);
                    let f = if set_lum { set_lum_local(f, lum_local(c)) } else { f };
                    if near_byte_edge(f[0]) || near_byte_edge(f[1]) || near_byte_edge(f[2]) {
                        let f = fl.map(|v| transfer.encode(v));
                        let f = if set_lum { photocraft_color::blend::set_lum(f, lum_local(c)) } else { f };
                        let f = f.map(|v| v.clamp(0.0, 1.0));
                        p[0] = q8(f[0]);
                        p[1] = q8(f[1]);
                        p[2] = q8(f[2]);
                    } else {
                        let f = f.map(|v| v.clamp(0.0, 1.0));
                        p[0] = q8(f[0]);
                        p[1] = q8(f[1]);
                        p[2] = q8(f[2]);
                    }
                });
            } else {
                for_rows!(|p| {
                    let c = [dec[p[0] as usize], dec[p[1] as usize], dec[p[2] as usize]];
                    let lc = [lin[p[0] as usize], lin[p[1] as usize], lin[p[2] as usize]];
                    let f = mat3_mul(&m, lc).map(|v| transfer.encode(v));
                    let f = if set_lum { set_lum_local(f, lum_local(c)) } else { f };
                    let f = f.map(|v| v.clamp(0.0, 1.0));
                    p[0] = q8(f[0]);
                    p[1] = q8(f[1]);
                    p[2] = q8(f[2]);
                });
            }
        }        Adjustment::BlackWhite { weights, tint } => {
            let weights = *weights;
            let tint = *tint;
            match tint {
                None => {
                    let w = weights.map(|x| x / 100.0);
                    cached_rows!(|p| {
                        let r = dec[p[0] as usize];
                        let g = dec[p[1] as usize];
                        let b = dec[p[2] as usize];
                        let max = r.max(g).max(b);
                        let min = r.min(g).min(b);
                        let mid = r + g + b - max - min;
                        let wp = if r >= g && r >= b {
                            w[0]
                        } else if g >= b {
                            w[2]
                        } else {
                            w[4]
                        };
                        let ws = if b <= r && b <= g {
                            w[1]
                        } else if r <= g {
                            w[3]
                        } else {
                            w[5]
                        };
                        let mut gv: f32 = (min + (mid - min) * ws + (max - mid) * wp).clamp(0.0, 1.0);
                        if near_byte_edge(gv) {
                                gv = black_white_gray([r, g, b], &weights).clamp(0.0, 1.0);
                        }
                        let v = q8(gv);
                        p[0] = v;
                        p[1] = v;
                        p[2] = v;
                    });
                }
                Some(t) => {
                    for_rows!(|p| {
                        let c = [dec[p[0] as usize], dec[p[1] as usize], dec[p[2] as usize]];
                        let g = black_white_gray(c, &weights).clamp(0.0, 1.0);
                        let out = photocraft_color::blend::set_lum(t, g).map(|v| v.clamp(0.0, 1.0));
                        p[0] = q8(out[0]);
                        p[1] = q8(out[1]);
                        p[2] = q8(out[2]);
                    });
                }
            }
        }
        Adjustment::GradientMap { stops, reverse, dither } => {
            let (reverse, dither) = (*reverse, *dither);
            let lr: [f32; 256] = std::array::from_fn(|b| 0.3 * dec[b]);
            let lg: [f32; 256] = std::array::from_fn(|b| 0.59 * dec[b]);
            let lb: [f32; 256] = std::array::from_fn(|b| 0.11 * dec[b]);
            let dither_tab: [f32; 16] = std::array::from_fn(|i| {
                let x = (i & 3) as i32;
                let y = (i >> 2) as i32;
                bayer4(x, y) / 255.0
            });
            let stops = stops.as_slice();
            let seg3 = if stops.len() == 3 {
                let (x0, c0) = stops[0];
                let (x1, c1) = stops[1];
                let (x2, c2) = stops[2];
                Some((x0, c0, x1, c1, if x1 > x0 { 1.0 / (x1 - x0) } else { 0.0 }, x2, c2, if x2 > x1 { 1.0 / (x2 - x1) } else { 0.0 }))
            } else {
                None
            };
            let grad_compute = |p: &[u8]| -> [f32; 3] {
                let mut t = lr[p[0] as usize] + lg[p[1] as usize] + lb[p[2] as usize];
                if reverse {
                    t = 1.0 - t;
                }
                if let Some((x0, c0, x1, c1, inv01, x2, c2, inv12)) = seg3 {
                    if t <= x0 {
                        c0
                    } else if t <= x1 {
                        let k = (t - x0) * inv01;
                        [c0[0] + (c1[0] - c0[0]) * k, c0[1] + (c1[1] - c0[1]) * k, c0[2] + (c1[2] - c0[2]) * k]
                    } else if t <= x2 {
                        let k = (t - x1) * inv12;
                        [c1[0] + (c2[0] - c1[0]) * k, c1[1] + (c2[1] - c1[1]) * k, c1[2] + (c2[2] - c1[2]) * k]
                    } else {
                        c2
                    }
                } else {
                    gradient_inline(stops, t)
                }
            };
            const GC: usize = 1024;
            // Cache each colour's 16 pre-quantised Bayer-phase results (3 bytes each, phase =
            // (y&3)<<2 | (x&3)), so the pixel loop is a hash lookup and a 3-byte copy: no float
            // math or bit unpacking per pixel.
            let mut keys = [u32::MAX; GC];
            let mut vals = [[0u8; 48]; GC];
            macro_rules! grad_body {
                ($y:expr, $row:expr, $bpp:literal) => {{
                    let y = $y;
                    let row: &mut [u8] = $row;
                    for (rx, p) in row.as_chunks_mut::<$bpp>().0.iter_mut().enumerate() {
                        if $bpp == 4 && p[3] == 0 {
                            continue;
                        }
                        let key = (p[0] as u32) | ((p[1] as u32) << 8) | ((p[2] as u32) << 16);
                        let ci = (key.wrapping_mul(0x9E37_79B1) >> 22) as usize & (GC - 1);
                        if keys[ci] != key {
                            let v = grad_compute(&[p[0], p[1], p[2]]);
                            let slot = &mut vals[ci];
                            if dither {
                                for (i, &d) in dither_tab.iter().enumerate() {
                                    let o = [(v[0] + d).clamp(0.0, 1.0), (v[1] + d).clamp(0.0, 1.0), (v[2] + d).clamp(0.0, 1.0)];
                                    slot[i * 3] = q8(o[0]);
                                    slot[i * 3 + 1] = q8(o[1]);
                                    slot[i * 3 + 2] = q8(o[2]);
                                }
                            } else {
                                let b = [q8(v[0]), q8(v[1]), q8(v[2])];
                                for i in 0..16 {
                                    slot[i * 3..i * 3 + 3].copy_from_slice(&b);
                                }
                            }
                            keys[ci] = key;
                        }
                        let o = if dither {
                            let x = doc_x + rx as i32;
                            ((((y & 3) << 2) | (x & 3)) as usize) * 3
                        } else {
                            0
                        };
                        let v = &vals[ci];
                        p[0] = v[o];
                        p[1] = v[o + 1];
                        p[2] = v[o + 2];
                    }
                }};
            }            if bpp == 4 {
                for ry in 0..h {
                    let start = ((ry0 + ry) * stride + rx0) * 4;
                    grad_body!(doc_y + ry as i32, &mut reg.data[start..start + w * 4], 4);
                }
            } else {
                for ry in 0..h {
                    let start = ((ry0 + ry) * stride + rx0) * 3;
                    grad_body!(doc_y + ry as i32, &mut reg.data[start..start + w * 3], 3);
                }
            }
        }
        Adjustment::SelectiveColor { relative, adjustments } => {
            let relative = *relative;
            let mut tables = [[[0.0f32; 256]; 3]; 9];
            let mut active: Vec<usize> = Vec::with_capacity(9);
            let ink_table: [f32; 256] = std::array::from_fn(|b| 1.0 - dec[b]);
            for r in 0..9 {
                if adjustments[r].iter().all(|&v| v == 0.0) {
                    continue;
                }
                active.push(r);
                let a = adjustments[r].map(|v| v / 100.0);
                for ch in 0..3 {
                    let d0 = a[ch] + a[3];
                    let tab = &mut tables[r][ch];
                    for (b, slot) in tab.iter_mut().enumerate() {
                        let ink = ink_table[b];
                        *slot = if relative {
                            d0 * ink
                        } else if d0 > 0.0 {
                            d0 * (2.0 * (1.0 - ink)).min(1.0)
                        } else {
                            d0 * (2.0 * ink).min(1.0)
                        };
                    }
                }
            }
            if active.len() == 1 && active[0] == 0 {
                let t = &tables[0];
                cached_rows!(|p| {
                    let i0 = p[0] as usize;
                    let i1 = p[1] as usize;
                    let i2 = p[2] as usize;
                    let c = [dec[i0], dec[i1], dec[i2]];
                    let (r, g, b) = (c[0], c[1], c[2]);
                    let max = r.max(g).max(b);
                    let min = r.min(g).min(b);
                    let mid = r + g + b - max - min;
                    let wr = if r >= max { max - mid } else { 0.0 };
                    p[0] = q8((c[0] - t[0][i0] * wr).clamp(0.0, 1.0));
                    p[1] = q8((c[1] - t[1][i1] * wr).clamp(0.0, 1.0));
                    p[2] = q8((c[2] - t[2][i2] * wr).clamp(0.0, 1.0));
                });
            } else {
            for_rows!(|p| {
                let idx = [p[0] as usize, p[1] as usize, p[2] as usize];
                let c = [dec[idx[0]], dec[idx[1]], dec[idx[2]]];
                let (r, g, b) = (c[0], c[1], c[2]);
                let max = r.max(g).max(b);
                let min = r.min(g).min(b);
                let mid = r + g + b - max - min;
                let mut delta = [0.0f32; 3];
                for &ri in &active {
                    let wr = match ri {
                        0 => {
                            if r >= max {
                                max - mid
                            } else {
                                0.0
                            }
                        }
                        1 => {
                            if b <= min {
                                mid - min
                            } else {
                                0.0
                            }
                        }
                        2 => {
                            if g >= max {
                                max - mid
                            } else {
                                0.0
                            }
                        }
                        3 => {
                            if r <= min {
                                mid - min
                            } else {
                                0.0
                            }
                        }
                        4 => {
                            if b >= max {
                                max - mid
                            } else {
                                0.0
                            }
                        }
                        5 => {
                            if g <= min {
                                mid - min
                            } else {
                                0.0
                            }
                        }
                        6 => ((min - 0.5) * 2.0).max(0.0),
                        7 => (1.0 - (max - 0.5).abs() - (min - 0.5).abs()).clamp(0.0, 1.0),
                        _ => ((0.5 - max) * 2.0).max(0.0),
                    };
                    if wr <= 0.0 {
                        continue;
                    }
                    delta[0] += tables[ri][0][idx[0]] * wr;
                    delta[1] += tables[ri][1][idx[1]] * wr;
                    delta[2] += tables[ri][2][idx[2]] * wr;
                }
                p[0] = q8((c[0] - delta[0]).clamp(0.0, 1.0));
                p[1] = q8((c[1] - delta[1]).clamp(0.0, 1.0));
                p[2] = q8((c[2] - delta[2]).clamp(0.0, 1.0));
            });
            }
        }
        Adjustment::ColorLookup { lut: Some(table), size, tetrahedral, dither, .. }
            if super::lut3d_len(*size).is_some_and(|len| table.len() >= len) =>
        {
            let n = *size as usize;
            let (tetra, dither) = (*tetrahedral, *dither);
            if !tetra {
                let m = (n - 1) as f32;
                let grid_i: [usize; 256] = std::array::from_fn(|b| ((dec[b].clamp(0.0, 1.0) * m).floor() as usize).min(n - 2));
                let grid_f: [f32; 256] = std::array::from_fn(|b| {
                    let pos = dec[b].clamp(0.0, 1.0) * m;
                    let i0 = ((pos.floor() as usize).min(n - 2)) as f32;
                    pos - i0
                });
                let dither_tab: [f32; 16] = std::array::from_fn(|i| {
                    let x = (i & 3) as i32;
                    let y = (i >> 2) as i32;
                    bayer4(x, y) / 255.0
                });
                let sg = n * 3;
                let sb = n * n * 3;
                let lut: &[f32] = table.as_slice();
                macro_rules! lookup_body {
                    ($y:expr, $row:expr, $bpp:literal) => {{
                        let y = $y;
                        let row: &mut [u8] = $row;
                        for (rx, p) in row.as_chunks_mut::<$bpp>().0.iter_mut().enumerate() {
                            if $bpp == 4 && p[3] == 0 {
                                continue;
                            }
                            let ir = grid_i[p[0] as usize];
                            let ig = grid_i[p[1] as usize];
                            let ib = grid_i[p[2] as usize];
                            let fr = grid_f[p[0] as usize];
                            let fg = grid_f[p[1] as usize];
                            let fb = grid_f[p[2] as usize];
                            let base = ((ib * n + ig) * n + ir) * 3;
                            let mut o = [
                                trilinear_chan(lut, base, sg, sb, 0, fr, fg, fb),
                                trilinear_chan(lut, base, sg, sb, 1, fr, fg, fb),
                                trilinear_chan(lut, base, sg, sb, 2, fr, fg, fb),
                            ];
                            if dither {
                                let x = doc_x + rx as i32;
                                let d = dither_tab[((y & 3) << 2 | (x & 3)) as usize];
                                o = o.map(|v| (v + d).clamp(0.0, 1.0));
                            }
                            p[0] = q8(o[0]);
                            p[1] = q8(o[1]);
                            p[2] = q8(o[2]);
                        }
                    }};
                }
                if !dither {
                    cached_rows!(|p| {
                        let ir = grid_i[p[0] as usize];
                        let ig = grid_i[p[1] as usize];
                        let ib = grid_i[p[2] as usize];
                        let fr = grid_f[p[0] as usize];
                        let fg = grid_f[p[1] as usize];
                        let fb = grid_f[p[2] as usize];
                        let base = ((ib * n + ig) * n + ir) * 3;
                        let o = [
                            trilinear_chan(lut, base, sg, sb, 0, fr, fg, fb),
                            trilinear_chan(lut, base, sg, sb, 1, fr, fg, fb),
                            trilinear_chan(lut, base, sg, sb, 2, fr, fg, fb),
                        ];
                        p[0] = q8(o[0]);
                        p[1] = q8(o[1]);
                        p[2] = q8(o[2]);
                    });
                } else if bpp == 4 {
                    for ry in 0..h {
                        let start = ((ry0 + ry) * stride + rx0) * 4;
                        lookup_body!(doc_y + ry as i32, &mut reg.data[start..start + w * 4], 4);
                    }
                } else {
                    for ry in 0..h {
                        let start = ((ry0 + ry) * stride + rx0) * 3;
                        lookup_body!(doc_y + ry as i32, &mut reg.data[start..start + w * 3], 3);
                    }
                }
            } else {
                for ry in 0..h {
                    let y = doc_y + ry as i32;
                    let start = ((ry0 + ry) * stride + rx0) * bpp;
                    let row = &mut reg.data[start..start + w * bpp];
                    if bpp == 4 {
                        for (rx, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                            if p[3] == 0 {
                                continue;
                            }
                            let c = [dec[p[0] as usize], dec[p[1] as usize], dec[p[2] as usize]];
                            let mut o = lut3d_sample_fast(table, n, c, true);
                            if dither {
                                let x = doc_x + rx as i32;
                                let d = bayer4(x, y) / 255.0;
                                o = o.map(|v| (v + d).clamp(0.0, 1.0));
                            }
                            p[0] = q8(o[0]);
                            p[1] = q8(o[1]);
                            p[2] = q8(o[2]);
                        }
                    } else {
                        for (rx, p) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                            let c = [dec[p[0] as usize], dec[p[1] as usize], dec[p[2] as usize]];
                            let mut o = lut3d_sample_fast(table, n, c, true);
                            if dither {
                                let x = doc_x + rx as i32;
                                let d = bayer4(x, y) / 255.0;
                                o = o.map(|v| (v + d).clamp(0.0, 1.0));
                            }
                            p[0] = q8(o[0]);
                            p[1] = q8(o[1]);
                            p[2] = q8(o[2]);
                        }
                    }
                }
            }
        }
        Adjustment::Halftone { size, angle, density, contrast, brightness, jitter, shape, color, preserve_white, white, black } => {
            let screen = super::halftone::HalftoneScreen::new(*size, *angle, *density, *contrast, *brightness, *jitter, *shape, *color, *preserve_white, *white, *black);
            super::halftone::apply_u8(reg, &screen);
        }
        Adjustment::CmykScreenPrint { dot_size, angle, cyan, magenta, yellow, black } => {
            super::cmyk_screen::apply_u8(reg, *dot_size, *angle, [*cyan, *magenta, *yellow, *black]);
        }
        Adjustment::ChromaticAberration { strength, edge_sharpen, angle, corner_boost, dynamic_blur } => {
            let params = super::chromatic_aberration::Params {
                strength: *strength,
                edge_sharpen: *edge_sharpen,
                angle: *angle,
                corner_boost: *corner_boost,
                dynamic_blur: *dynamic_blur,
            };
            super::chromatic_aberration::apply_u8(reg, &params);
        }
        Adjustment::Details { sharpness, clarity, dehaze, structure, center, emboss } => {
            let params = super::details::Params {
                sharpness: *sharpness,
                clarity: *clarity,
                dehaze: *dehaze,
                structure: *structure,
                center: *center,
                emboss: *emboss,
            };
            super::details::apply_u8(reg, &params);
        }
        Adjustment::LineArt { intensity, sharpness, thickness, shadows, midtones, highlights, color, blend } => {
            let params = super::line_art::LineArtParams {
                intensity: *intensity,
                sharpness: *sharpness,
                thickness: *thickness,
                shadows: *shadows,
                midtones: *midtones,
                highlights: *highlights,
                color: *color,
                blend: *blend,
            };
            super::line_art::apply_u8(reg, &params);
        }
        _ => return false,
    }
    true

}


#[inline(always)]
fn hue_sat_px_fast(c: [f32; 3], hue_deg: f32, s: f32, l: f32) -> [f32; 3] {
    let lc = if l > 0.0 { [c[0] + (1.0 - c[0]) * l, c[1] + (1.0 - c[1]) * l, c[2] + (1.0 - c[2]) * l] } else { [c[0] * (1.0 + l), c[1] * (1.0 + l), c[2] * (1.0 + l)] };
    let r = lc[0];
    let g = lc[1];
    let b = lc[2];
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let ll = (max + min) / 2.0;
    let d = max - min;
    let (mut hh, mut ss) = if d.abs() < 1e-7 {
        (0.0, 0.0)
    } else {
        let ss = if ll > 0.5 {
            let inv = 1.0 / (2.0 - max - min);
            d * inv
        } else {
            let inv = 1.0 / (max + min);
            d * inv
        };
        let inv_d = 1.0 / d;
        let h = if max == r {
            let x = (g - b) * inv_d;
            if x < 0.0 { x + 6.0 } else { x }
        } else if max == g {
            (b - r) * inv_d + 2.0
        } else {
            (r - g) * inv_d + 4.0
        };
        (h / 6.0, ss)
    };
    hh += hue_deg / 360.0;
    if hh < 0.0 {
        hh += 1.0;
    } else if hh >= 1.0 {
        hh -= 1.0;
    }
    if hh < 0.0 || hh >= 1.0 {
        hh = hh.rem_euclid(1.0);
    }
    ss = if s > 0.0 { ss * (1.0 / (1.0 - s).max(1.0 / 512.0)) } else { ss * (1.0 + s) }.clamp(0.0, 1.0);
    if ss <= 0.0 {
        return [ll; 3];
    }
    let q = if ll < 0.5 { ll * (1.0 + ss) } else { ll + ss - ll * ss };
    let p = 2.0 * ll - q;
    let f = |mut t: f32| -> f32 {
        if t < 0.0 {
            t += 1.0;
        } else if t >= 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [f(hh + 1.0 / 3.0), f(hh), f(hh - 1.0 / 3.0)]
}

#[inline(always)]
fn gradient_inline(stops: &[(f32, [f32; 3])], t: f32) -> [f32; 3] {
    match stops {
        [] => [t; 3],
        [s] => s.1,
        _ => {
            if t <= stops[0].0 {
                return stops[0].1;
            }
            for w in stops.windows(2) {
                if t <= w[1].0 {
                    let k = if w[1].0 > w[0].0 { (t - w[0].0) / (w[1].0 - w[0].0) } else { 0.0 };
                    return [w[0].1[0] + (w[1].1[0] - w[0].1[0]) * k, w[0].1[1] + (w[1].1[1] - w[0].1[1]) * k, w[0].1[2] + (w[1].1[2] - w[0].1[2]) * k];
                }
            }
            stops[stops.len() - 1].1
        }
    }
}

/// [`super::color::vibrance_lin`] with the powers/exp done with the fast scalar math (the final
/// byte is still resolved through the exact encode).
#[inline(always)]
fn vibrance_lin_fast(c: [f32; 3], v: f32, vp: f32) -> [f32; 3] {
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    if mx <= 0.0 || mx - mn <= 1e-9 {
        return c;
    }
    let t = 1.0 - mn / mx;
    let shape = t * (1.0 - t) * (2.0 - t + t * t) * mx * (1.0 - mx).max(0.0);
    let (t2, v2) = if v < 0.0 {
        let a = -v;
        (t * (1.0 - a / 4.0) * (1.0 - a + a * t * (1.0 + t) / 2.0), mx - a * shape)
    } else {
        let [c0, c1, p, q, r0, ra, rt] = VIBRANCE_BOOST;
        let w = vibrance_skin(hsv_hue(c, mx, mn));
        let a = v * (1.0 - w) + 0.64 * vp * w;
        let tp = fast_pow_f32(t, p);
        let oq = fast_pow_f32(1.0 - t, q);
        let ex = fast_exp_f32((r0 + ra * a + rt * (1.0 - t)) * (1.0 - mx).max(0.0));
        let boost = (c0 * a + c1 * a * a) * tp * oq * ex;
        ((t * (1.0 + boost)).min(1.0), mx + v / 4.0 * shape)
    };
    let m2 = v2 * (1.0 - t2);
    let k = (v2 - m2) / (mx - mn);
    c.map(|x| m2 + (x - mn) * k)
}

#[inline]
fn hsv_hue(c: [f32; 3], mx: f32, mn: f32) -> f32 {
    let d = mx - mn;
    let h = if mx == c[0] {
        let x = (c[1] - c[2]) / d;
        if x < 0.0 { x + 6.0 } else { x }
    } else if mx == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    };
    h * 60.0
}