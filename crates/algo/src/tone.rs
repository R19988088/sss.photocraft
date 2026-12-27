//! Destructive tone and colour adjustments that need more than a per-pixel formula:
//! Shadows/Highlights, Replace Color, Match Color and HDR Toning (Image › Adjustments).
//!
//! All work on straight (non-premultiplied) RGBA buffers in 0..=1, row-major `w × h`, so callers
//! convert any colour model / bit depth to RGBA first (as `Image › Adjustments` does for the
//! per-pixel adjustments). Formulas are documented approximations of Photoshop's behaviour,
//! derived from its manual and observation, not from its implementation; Shadows/Highlights is
//! measured on Photoshop (see [`shadows_highlights`]).

use photocraft_color::convert::{D50, SRGB_TO_XYZ_D50, XYZ_D50_TO_SRGB, mat3_mul};
use serde::{Deserialize, Serialize};

use crate::fxutil::gauss_blur_n;
use crate::other2::{hsl_to_rgb, rgb_to_hsl};
use crate::photo_util::{par_map, par_rows};

// ---- fast scalar math (~1e-14 relative accuracy in f64) used by the heavy Lab tone kernels ----

#[inline]
fn exp2_f64(x: f64) -> f64 {
    if x <= -1074.0 {
        return 0.0;
    }
    let xi = x.floor();
    let f = x - xi;
    let p = 1.0
        + f * (0.693_147_180_559_945_3
            + f * (0.240_226_506_959_100_7
                + f * (0.055_504_108_664_821_58
                    + f * (0.009_618_129_107_628_477
                        + f * (0.001_333_355_814_642_844_3
                            + f * (0.000_154_035_303_933_816_08
                                + f * (1.525_273_380_405_984e-5
                                    + f * (1.321_548_679_014_430_9e-6
                                        + f * (1.017_808_600_923_969_9e-7
                                            + f * (7.054_911_620_801_235e-9 + f * (4.445_538_271_870_882e-10 + f * 2.567_843_599_348_819_7e-11)))))))))));
    let n = xi as i32;
    if n >= -1022 && n <= 1023 {
        p * f64::from_bits(((n + 1023) as u64) << 52)
    } else {
        p * 2f64.powi(n)
    }
}

#[inline]
fn log2_f64(x: f64) -> f64 {
    if x <= 0.0 {
        return f64::NEG_INFINITY;
    }
    let bits = x.to_bits();
    let mut e = ((bits >> 52) & 0x7ff) as i32 - 1023;
    let mut m = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | 0x3ff0_0000_0000_0000);
    if m > std::f64::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let y = (m - 1.0) / (m + 1.0);
    let y2 = y * y;
    let series = y
        * (1.0
            + y2 * (1.0 / 3.0
                + y2 * (1.0 / 5.0
                    + y2 * (1.0 / 7.0 + y2 * (1.0 / 9.0 + y2 * (1.0 / 11.0 + y2 * (1.0 / 13.0 + y2 * (1.0 / 15.0))))))));
    e as f64 + series * (2.0 / std::f64::consts::LN_2)
}

#[inline]
fn pow_f64(x: f64, p: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    exp2_f64(log2_f64(x) * p)
}

#[inline]
fn fast_exp_f32(x: f32) -> f32 {
    exp2_f64((x as f64) * std::f64::consts::LOG2_E) as f32
}

#[inline]
fn fast_pow_f32(x: f32, p: f32) -> f32 {
    if x <= 0.0 {
        0.0
    } else {
        pow_f64(x as f64, p as f64) as f32
    }
}

#[inline]
fn srgb_to_linear_fast(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        pow_f64(((v as f64) + 0.055) / 1.055, 2.4) as f32
    }
}

#[inline]
fn linear_to_srgb_fast(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        let p = pow_f64(v.clamp(0.0, 1.0) as f64, (1.0f32 / 2.4f32) as f64) as f32;
        1.055 * p - 0.055
    }
}

#[inline]
fn cbrt_fast(t: f32) -> f32 {
    exp2_f64(log2_f64(t as f64) / 3.0) as f32
}

/// [`srgb_to_lab`] with the fast scalar math above.
#[inline]
fn srgb_to_lab_fast(rgb: [f32; 3]) -> [f32; 3] {
    let lin = rgb.map(srgb_to_linear_fast);
    let xyz = mat3_mul(&SRGB_TO_XYZ_D50, lin);
    let f = |t: f32| if t > (6.0f32 / 29.0).powi(3) { cbrt_fast(t) } else { t / (3.0 * (6.0f32 / 29.0).powi(2)) + 4.0 / 29.0 };
    let (fx, fy, fz) = (f(xyz[0] / D50[0]), f(xyz[1] / D50[1]), f(xyz[2] / D50[2]));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// [`lab_to_srgb`] with the fast scalar math above.
#[inline]
fn lab_to_srgb_fast(lab: [f32; 3]) -> [f32; 3] {
    let [l, a, b] = lab;
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let finv = |t: f32| if t > 6.0 / 29.0 { t * t * t } else { 3.0 * (6.0f32 / 29.0).powi(2) * (t - 4.0 / 29.0) };
    let xyz = [finv(fx) * D50[0], finv(fy) * D50[1], finv(fz) * D50[2]];
    mat3_mul(&XYZ_D50_TO_SRGB, xyz).map(|lin| linear_to_srgb_fast(lin.clamp(0.0, 1.0)))
}

fn luma(c: [f32; 3]) -> f32 {
    0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]
}

/// Image › Adjustments › Shadows/Highlights parameters (Photoshop's dialog, percentages as 0..=100).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShadowsHighlights {
    pub shadow_amount: f32,
    pub shadow_tone: f32,
    pub shadow_radius: f32,
    pub highlight_amount: f32,
    pub highlight_tone: f32,
    pub highlight_radius: f32,
    /// Colour (saturation) correction in -100..=100, applied where tones were changed.
    pub color: f32,
    /// Midtone contrast in -100..=100.
    pub midtone: f32,
    /// Percent of pixels clipped to black / white (0..=50).
    pub black_clip: f32,
    pub white_clip: f32,
}

impl Default for ShadowsHighlights {
    fn default() -> Self {
        ShadowsHighlights {
            shadow_amount: 35.0,
            shadow_tone: 50.0,
            shadow_radius: 30.0,
            highlight_amount: 0.0,
            highlight_tone: 50.0,
            highlight_radius: 30.0,
            color: 20.0,
            midtone: 0.0,
            black_clip: 0.01,
            white_clip: 0.01,
        }
    }
}

mod shadows_highlights;
pub use shadows_highlights::shadows_highlights;

/// Image › Adjustments › Replace Color: Color Range-style selection (fuzziness in 0..=200 levels)
/// around `color`, then a hue (±180°), saturation and lightness (±100) shift weighted by it.
/// Returns the selection mask (what the dialog previews).
pub fn replace_color(px: &mut [[f32; 4]], color: [f32; 3], fuzziness: f32, hue: f32, saturation: f32, lightness: f32) -> Vec<f32> {
    let mask = crate::selection::color_range(px, color, fuzziness);
    replace_color_masked(px, &mask, hue, saturation, lightness);
    mask
}

/// Replace Color's Result swatch: `color` after the hue (±180°), saturation and lightness (±100)
/// shift, as a fully matched pixel of that colour becomes.
pub fn replace_color_result(color: [f32; 3], hue: f32, saturation: f32, lightness: f32) -> [f32; 3] {
    let mut px = [[color[0], color[1], color[2], 1.0]];
    replace_color_masked(&mut px, &[1.0], hue, saturation, lightness);
    [px[0][0], px[0][1], px[0][2]]
}

/// The hue (±180°), saturation and lightness (±100) shift that turns `from` into `to`, as
/// Photoshop's Result Color Picker sets the sliders. A shift the sliders can't reach (a grey has
/// no hue to turn, black or white no saturation to give) goes as far as they do.
pub fn replace_color_shift(from: [f32; 3], to: [f32; 3]) -> (f32, f32, f32) {
    let [fh, fs, fl] = rgb_to_hsl(from);
    let [th, ts, tl] = rgb_to_hsl(to);
    // Hue turns the short way round; a grey target keeps the hue where it is.
    let hue = if ts <= 0.0 { 0.0 } else { ((th - fh + 0.5).rem_euclid(1.0) - 0.5) * 360.0 };
    // Inverse of the shift in `replace_color_masked`: up moves toward 1, down toward 0.
    let amount = |from: f32, to: f32| {
        if to >= from {
            if from >= 1.0 { 0.0 } else { (to - from) / (1.0 - from) * 100.0 }
        } else if from <= 0.0 {
            0.0
        } else {
            (to / from - 1.0) * 100.0
        }
    };
    (hue.clamp(-180.0, 180.0), amount(fs, ts).clamp(-100.0, 100.0), amount(fl, tl).clamp(-100.0, 100.0))
}

/// Replace Color's hue, saturation and lightness shift, applied to each pixel as far as `mask`
/// (`0..=1`, one per pixel: the colour match, localized or not) covers it.
pub fn replace_color_masked(px: &mut [[f32; 4]], mask: &[f32], hue: f32, saturation: f32, lightness: f32) {
    let shift = |q: &mut [f32; 4], k: f32| {
        if k <= 0.0 {
            return;
        }
        let c = [q[0], q[1], q[2]];
        let [hh, ss, ll] = rgb_to_hsl(c);
        let s = if saturation >= 0.0 { ss + (1.0 - ss) * saturation / 100.0 } else { ss * (1.0 + saturation / 100.0) };
        let l = if lightness >= 0.0 { ll + (1.0 - ll) * lightness / 100.0 } else { ll * (1.0 + lightness / 100.0) };
        let o = hsl_to_rgb([(hh + hue / 360.0).rem_euclid(1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0)]);
        for i in 0..3 {
            q[i] = (c[i] + (o[i] - c[i]) * k).clamp(0.0, 1.0);
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        if px.len() >= 4096 {
            use rayon::prelude::*;
            px.par_chunks_mut(4096)
                .zip(mask.par_chunks(4096))
                .for_each(|(ps, ms)| {
                    for (q, &k) in ps.iter_mut().zip(ms) {
                        shift(q, k);
                    }
                });
        } else {
            for (q, &k) in px.iter_mut().zip(mask) {
                shift(q, k);
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    for (q, &k) in px.iter_mut().zip(mask) {
        shift(q, k);
    }
}

/// Lab mean and standard deviation of the opaque pixels, `[L, a, b]` each.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LabStats {
    pub mean: [f32; 3],
    pub std: [f32; 3],
}

/// Statistics for Match Color (pixels weighted by alpha × optional mask).
pub fn lab_stats(px: &[[f32; 4]], mask: Option<&[f32]>) -> Option<LabStats> {
    const CH: usize = 16384;
    let partial = |ps: &[[f32; 4]], ms: Option<&[f32]>| -> ([f64; 3], [f64; 3], f64) {
        let mut sum = [0.0f64; 3];
        let mut sq = [0.0f64; 3];
        let mut wsum = 0.0f64;
        for (i, q) in ps.iter().enumerate() {
            let w = f64::from(q[3] * ms.map_or(1.0, |m| m.get(i).copied().unwrap_or(0.0)));
            if w <= 0.0 {
                continue;
            }
            let lab = srgb_to_lab_fast([q[0], q[1], q[2]]);
            for k in 0..3 {
                sum[k] += w * f64::from(lab[k]);
                sq[k] += w * f64::from(lab[k]) * f64::from(lab[k]);
            }
            wsum += w;
        }
        (sum, sq, wsum)
    };
    let parts: Vec<([f64; 3], [f64; 3], f64)>;
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        parts = match mask {
            Some(m) => px.par_chunks(CH).zip(m.par_chunks(CH)).map(|(ps, ms)| partial(ps, Some(ms))).collect(),
            None => px.par_chunks(CH).map(|ps| partial(ps, None)).collect(),
        };
    }
    #[cfg(target_arch = "wasm32")]
    {
        parts = px.chunks(CH).enumerate().map(|(c, ps)| partial(ps, mask.map(|m| &m[c * CH..(c * CH + ps.len()).min(m.len())]))).collect();
    }
    let (mut sum, mut sq, mut wsum) = ([0.0f64; 3], [0.0f64; 3], 0.0f64);
    for (s, q, w) in parts {
        for k in 0..3 {
            sum[k] += s[k];
            sq[k] += q[k];
        }
        wsum += w;
    }
    if wsum <= 0.0 {
        return None;
    }
    let mean: [f32; 3] = std::array::from_fn(|k| (sum[k] / wsum) as f32);
    let std = std::array::from_fn(|k| ((sq[k] / wsum - (sum[k] / wsum).powi(2)).max(0.0).sqrt()) as f32);
    Some(LabStats { mean, std })
}

/// Image › Adjustments › Match Color options (Photoshop ranges).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MatchColor {
    /// 1..=200 (100 = matched luminance).
    pub luminance: f32,
    /// Color intensity 1..=200 (100 = matched chroma; 1 ≈ gray).
    pub intensity: f32,
    /// 0..=100: blend back toward the original.
    pub fade: f32,
    /// Remove the colour cast (target a/b means → 0).
    pub neutralize: bool,
}

impl Default for MatchColor {
    fn default() -> Self {
        MatchColor { luminance: 100.0, intensity: 100.0, fade: 0.0, neutralize: false }
    }
}

/// Reinhard-style colour transfer in Lab: shift and scale each channel of `px` (statistics
/// `target`) toward `source`'s statistics; with no source only Neutralize / intensity / luminance
/// act on the image's own statistics.
pub fn match_color(px: &mut [[f32; 4]], target: &LabStats, source: Option<&LabStats>, o: &MatchColor) {
    let src = source.copied().unwrap_or(*target);
    let lum = o.luminance / 100.0;
    let inten = o.intensity / 100.0;
    let fade = (o.fade / 100.0).clamp(0.0, 1.0);
    let scale = |k: usize| if target.std[k] > 1e-4 { src.std[k] / target.std[k] } else { 1.0 };
    let (s0, s1, s2) = (scale(0), scale(1), scale(2));
    let mut dst_mean = src.mean;
    if o.neutralize {
        dst_mean[1] = 0.0;
        dst_mean[2] = 0.0;
    }
    let (tm, dm) = (target.mean, dst_mean);
    let one = |q: &mut [f32; 4]| {
        if q[3] <= 0.0 {
            return;
        }
        let c = [q[0], q[1], q[2]];
        let lab = srgb_to_lab_fast(c);
        let l = ((lab[0] - tm[0]) * s0 + dm[0]) * lum;
        let a = ((lab[1] - tm[1]) * s1 + dm[1]) * inten;
        let b = ((lab[2] - tm[2]) * s2 + dm[2]) * inten;
        let o = lab_to_srgb_fast([l.clamp(0.0, 100.0), a, b]);
        for i in 0..3 {
            q[i] = (o[i] + (c[i] - o[i]) * fade).clamp(0.0, 1.0);
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        px.par_chunks_mut(4096).for_each(|ps| {
            for q in ps.iter_mut() {
                one(q);
            }
        });
    }
    #[cfg(target_arch = "wasm32")]
    for q in px.iter_mut() {
        one(q);
    }
}

/// Target statistics plus the transfer of [`match_color`] in one pass: each pixel is converted
/// to Lab once (the second conversion would otherwise repeat the expensive sRGB→Lab work).
/// Returns the target statistics, or `None` (leaving `px` untouched) when no pixel is opaque.
pub fn match_color_with_stats(px: &mut [[f32; 4]], mask: Option<&[f32]>, source: Option<&LabStats>, o: &MatchColor) -> Option<LabStats> {
    const CH: usize = 16384;
    let mut labs: Vec<[f32; 3]> = vec![[0.0; 3]; px.len()];
    let partial = |ps: &[[f32; 4]], ls: &mut [[f32; 3]], ms: Option<&[f32]>| -> ([f64; 3], [f64; 3], f64) {
        let mut sum = [0.0f64; 3];
        let mut sq = [0.0f64; 3];
        let mut wsum = 0.0f64;
        for (i, q) in ps.iter().enumerate() {
            if q[3] <= 0.0 {
                continue;
            }
            let lab = srgb_to_lab_fast([q[0], q[1], q[2]]);
            ls[i] = lab;
            let w = f64::from(q[3] * ms.map_or(1.0, |m| m.get(i).copied().unwrap_or(0.0)));
            if w <= 0.0 {
                continue;
            }
            for k in 0..3 {
                sum[k] += w * f64::from(lab[k]);
                sq[k] += w * f64::from(lab[k]) * f64::from(lab[k]);
            }
            wsum += w;
        }
        (sum, sq, wsum)
    };
    let parts: Vec<([f64; 3], [f64; 3], f64)>;
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        parts = match mask {
            Some(m) => px.par_chunks_mut(CH).zip(labs.par_chunks_mut(CH)).zip(m.par_chunks(CH)).map(|((ps, ls), ms)| partial(ps, ls, Some(ms))).collect(),
            None => px.par_chunks_mut(CH).zip(labs.par_chunks_mut(CH)).map(|(ps, ls)| partial(ps, ls, None)).collect(),
        };
    }
    #[cfg(target_arch = "wasm32")]
    {
        parts = px.chunks_mut(CH).zip(labs.chunks_mut(CH)).enumerate().map(|(c, (ps, ls))| partial(ps, ls, mask.map(|m| &m[c * CH..(c * CH + ps.len()).min(m.len())]))).collect();
    }
    let (mut sum, mut sq, mut wsum) = ([0.0f64; 3], [0.0f64; 3], 0.0f64);
    for (s, q, w) in parts {
        for k in 0..3 {
            sum[k] += s[k];
            sq[k] += q[k];
        }
        wsum += w;
    }
    if wsum <= 0.0 {
        return None;
    }
    let mean: [f32; 3] = std::array::from_fn(|k| (sum[k] / wsum) as f32);
    let std_arr = std::array::from_fn(|k| ((sq[k] / wsum - (sum[k] / wsum).powi(2)).max(0.0).sqrt()) as f32);
    let target = LabStats { mean, std: std_arr };
    let src = source.copied().unwrap_or(target);
    let lum = o.luminance / 100.0;
    let inten = o.intensity / 100.0;
    let fade = (o.fade / 100.0).clamp(0.0, 1.0);
    let scale = |k: usize| if target.std[k] > 1e-4 { src.std[k] / target.std[k] } else { 1.0 };
    let (s0, s1, s2) = (scale(0), scale(1), scale(2));
    let mut dst_mean = src.mean;
    if o.neutralize {
        dst_mean[1] = 0.0;
        dst_mean[2] = 0.0;
    }
    let (tm, dm) = (target.mean, dst_mean);
    let one = |q: &mut [f32; 4], lab: [f32; 3]| {
        if q[3] <= 0.0 {
            return;
        }
        let c = [q[0], q[1], q[2]];
        let l = ((lab[0] - tm[0]) * s0 + dm[0]) * lum;
        let a = ((lab[1] - tm[1]) * s1 + dm[1]) * inten;
        let b = ((lab[2] - tm[2]) * s2 + dm[2]) * inten;
        let out = lab_to_srgb_fast([l.clamp(0.0, 100.0), a, b]);
        for i in 0..3 {
            q[i] = (out[i] + (c[i] - out[i]) * fade).clamp(0.0, 1.0);
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        px.par_chunks_mut(4096).zip(labs.par_chunks(4096)).for_each(|(ps, ls)| {
            for (q, &lab) in ps.iter_mut().zip(ls) {
                one(q, lab);
            }
        });
    }
    #[cfg(target_arch = "wasm32")]
    for (q, &lab) in px.iter_mut().zip(&labs) {
        one(q, lab);
    }
    Some(target)
}

/// Image › Adjustments › HDR Toning ("Local Adaptation" method) parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HdrToning {
    /// Edge glow radius in px (1..=500).
    pub radius: f32,
    /// Edge glow strength 0.1..=4.
    pub strength: f32,
    /// 0.1..=2 (1 = neutral; lower = more contrast).
    pub gamma: f32,
    /// -5..=5 stops.
    pub exposure: f32,
    /// -100..=300 %.
    pub detail: f32,
    pub shadow: f32,
    pub highlight: f32,
    /// -100..=100.
    pub vibrance: f32,
    pub saturation: f32,
    /// Toning curve on luminance, (input, output) in 0..=1; empty = identity.
    pub curve: Vec<(f32, f32)>,
}

impl Default for HdrToning {
    fn default() -> Self {
        HdrToning {
            radius: 30.0,
            strength: 0.5,
            gamma: 1.0,
            exposure: 0.0,
            detail: 30.0,
            shadow: 0.0,
            highlight: 0.0,
            vibrance: 0.0,
            saturation: 20.0,
            curve: Vec::new(),
        }
    }
}

fn curve_eval(pts: &[(f32, f32)], x: f32) -> f32 {
    if pts.len() < 2 {
        return x;
    }
    if x <= pts[0].0 {
        return pts[0].1;
    }
    for w in pts.windows(2) {
        if x <= w[1].0 {
            let span = (w[1].0 - w[0].0).max(1e-6);
            return w[0].1 + (w[1].1 - w[0].1) * (x - w[0].0) / span;
        }
    }
    pts[pts.len() - 1].1
}

/// Local adaptation tone mapping (Durand–Dorsey style base/detail split in log luminance): the
/// blurred log luminance (radius) is the base layer, compressed toward its mean by `strength`;
/// detail is boosted; then exposure, gamma, shadow/highlight lift, the toning curve, and
/// vibrance/saturation. Like Photoshop the result is a flattened, low-dynamic-range image.
pub fn hdr_toning(px: &mut [[f32; 4]], w: usize, h: usize, p: &HdrToning) {
    hdr_toning_inner(px, w, h, p, false);
}

/// [`hdr_toning`] for 8-bit documents: evaluates exp/pow with fast f32 approximations and
/// recomputes any pixel whose result lands near an 8-bit rounding boundary with the exact
/// f64 series, so the encoded bytes stay identical.
pub fn hdr_toning_fast(px: &mut [[f32; 4]], w: usize, h: usize, p: &HdrToning) {
    hdr_toning_inner(px, w, h, p, true);
}

#[inline(always)]
fn fast_exp2_32(x: f32) -> f32 {
    if x < -126.0 {
        return 0.0;
    }
    let x = x.min(127.0);
    let n = (x + 0.5).floor();
    let f = x - n;
    let p = 1.0 + f * (0.693_147_18 + f * (0.240_226_5 + f * (0.055_504_11 + f * (0.009_618_129 + f * (0.001_333_355_8 + f * (0.000_154_035_3 + f * 1.525_273_4e-5))))));
    let scale = f32::from_bits((((n as i32) + 127) << 23) as u32);
    p * scale
}

#[inline(always)]
fn fast_log2_32(x: f32) -> f32 {
    let bits = x.to_bits();
    let mut e = (((bits >> 23) & 0xff) as i32 - 127) as f32;
    let mut m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    if m > 1.414_213_5 {
        m *= 0.5;
        e += 1.0;
    }
    let z = (m - 1.0) / (m + 1.0);
    let z2 = z * z;
    let s = z * (1.0 + z2 * (0.333_333_34 + z2 * (0.2 + z2 * (0.142_857_14 + z2 * (0.111_111_11 + z2 * 0.090_909_09)))));
    e + s * 2.885_390_1
}

#[inline(always)]
fn fast_pow_32(x: f32, p: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    if p == 1.0 {
        return x;
    }
    if x == 1.0 {
        return 1.0;
    }
    fast_exp2_32(fast_log2_32(x) * p)
}

#[inline(always)]
fn fast_exp_32(x: f32) -> f32 {
    if x < -87.0 {
        return 0.0;
    }
    if x > 88.7 {
        return f32::INFINITY;
    }
    fast_exp2_32(x * 1.442_695)
}

#[inline(always)]
fn hdr_near_byte_edge(v: f32) -> bool {
    let x = v.clamp(0.0, 1.0) * 255.0 + 0.5;
    let f = x - x.floor();
    f < 2e-4 || f > 1.0 - 2e-4
}

fn hdr_toning_inner(px: &mut [[f32; 4]], w: usize, h: usize, p: &HdrToning, fast: bool) {
    if px.is_empty() {
        return;
    }
    const EPS: f32 = 1e-4;
    let log_of = |q: &[f32; 4]| -> f32 { (luma([q[0], q[1], q[2]]).max(0.0) + EPS).ln() };
    let mut logl = vec![0.0f32; px.len()];
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        const LC: usize = 512;
        const CHROWS: usize = 64;
        let chunk = (w * CHROWS).max(1);
        let src: &[[f32; 4]] = px;
        logl.par_chunks_mut(chunk).enumerate().for_each(|(ci, out)| {
            let start = ci * chunk;
            let part = &src[start..start + out.len()];
            let mut keys = [[u32::MAX; 3]; LC];
            let mut vals = [0.0f32; LC];
            for (k, q) in part.iter().enumerate() {
                let key = [q[0].to_bits(), q[1].to_bits(), q[2].to_bits()];
                let hsh = key[0].wrapping_mul(0x9E37_79B1) ^ key[1].rotate_left(7) ^ key[2].wrapping_mul(0x85EB_CA6B);
                let slot = (hsh as usize) & (LC - 1);
                let v = if keys[slot] == key {
                    vals[slot]
                } else {
                    let v = log_of(q);
                    keys[slot] = key;
                    vals[slot] = v;
                    v
                };
                out[k] = v;
            }
        });
    }
    #[cfg(target_arch = "wasm32")]
    for (slot, q) in logl.iter_mut().zip(px.iter()) {
        *slot = log_of(q);
    }
    let mut base = logl.clone();
    gauss_blur_n(&mut base, w, h, 1, p.radius.max(1.0) / 2.0);
    let mut _cnt = 0u64;
    let mut _sum = 0.0f32;
    for (&b, q) in base.iter().zip(px.iter()) {
        if q[3] > 0.0 {
            _cnt += 1;
            _sum += b;
        }
    }
    let n = _cnt.max(1) as f32;
    let mean = _sum / n;    let compress = 1.0 / (1.0 + p.strength.max(0.0));
    let detail = 1.0 + p.detail / 100.0;
    let exposure = 2f32.powf(p.exposure);
    let gamma = p.gamma.clamp(0.1, 4.0);
    let inv_gamma = 1.0 / gamma;
    let mut sorted = p.curve.clone();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let tone_rgb = |c: [f32; 3], base_i: f32, logl_i: f32, is_fast: bool| -> [f32; 3] {
        let l0 = luma(c).max(0.0) + EPS;
        let new_log = mean + (base_i - mean) * compress + (logl_i - base_i) * detail;
        let mut l1 = if is_fast {
            fast_pow_32((fast_exp_32(new_log) * exposure).max(0.0), inv_gamma)
        } else {
            fast_pow_f32((fast_exp_f32(new_log) * exposure).max(0.0), inv_gamma)
        };
        l1 += p.shadow / 100.0 * (1.0 - l1).powi(3) * 0.5 - p.highlight / 100.0 * l1.powi(3) * 0.5;
        l1 = curve_eval(&sorted, l1.clamp(0.0, 1.0));
        let ratio = l1 / l0;
        let mut out = c.map(|v| v * ratio);
        let ll = luma(out);
        let sat_now = {
            let (mx, mn) = (out[0].max(out[1]).max(out[2]), out[0].min(out[1]).min(out[2]));
            if mx > 0.0 { (mx - mn) / mx } else { 0.0 }
        };
        let s = 1.0 + p.saturation / 100.0 + p.vibrance / 100.0 * (1.0 - sat_now);
        out = out.map(|v| ll + (v - ll) * s.max(0.0));
        let out = [out[0].clamp(0.0, 1.0), out[1].clamp(0.0, 1.0), out[2].clamp(0.0, 1.0)];
        if is_fast && (hdr_near_byte_edge(out[0]) || hdr_near_byte_edge(out[1]) || hdr_near_byte_edge(out[2])) {
            // Recompute this pixel with the exact f64 series.
            let mut l1 = fast_pow_f32((fast_exp_f32(new_log) * exposure).max(0.0), inv_gamma);
            l1 += p.shadow / 100.0 * (1.0 - l1).powi(3) * 0.5 - p.highlight / 100.0 * l1.powi(3) * 0.5;
            l1 = curve_eval(&sorted, l1.clamp(0.0, 1.0));
            let ratio = l1 / l0;
            let mut out = c.map(|v| v * ratio);
            let ll = luma(out);
            let sat_now = {
                let (mx, mn) = (out[0].max(out[1]).max(out[2]), out[0].min(out[1]).min(out[2]));
                if mx > 0.0 { (mx - mn) / mx } else { 0.0 }
            };
            let s = 1.0 + p.saturation / 100.0 + p.vibrance / 100.0 * (1.0 - sat_now);
            out = out.map(|v| ll + (v - ll) * s.max(0.0));
            [out[0].clamp(0.0, 1.0), out[1].clamp(0.0, 1.0), out[2].clamp(0.0, 1.0)]
        } else {
            out
        }
    };
    if fast {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use rayon::prelude::*;
            const MC: usize = 512;
            const CHROWS: usize = 64;
            let chunk = (w * CHROWS).max(1);
            let base_ref = &base;
            let logl_ref = &logl;
            px.par_chunks_mut(chunk).enumerate().for_each(|(ci, part)| {
                let start = ci * chunk;
                let mut keys = [[u32::MAX; 5]; MC];
                let mut vals = [[0.0f32; 3]; MC];
                for (off, q) in part.iter_mut().enumerate() {
                    if q[3] <= 0.0 {
                        continue;
                    }
                    let i = start + off;
                    let key = [q[0].to_bits(), q[1].to_bits(), q[2].to_bits(), base_ref[i].to_bits(), logl_ref[i].to_bits()];
                    let hsh = key[0].wrapping_mul(0x9E37_79B1)
                        ^ key[1].rotate_left(7)
                        ^ key[2].wrapping_mul(0x85EB_CA6B)
                        ^ key[3].rotate_left(13)
                        ^ key[4].wrapping_mul(0xC2B2_AE35);
                    let slot = (hsh as usize) & (MC - 1);
                    let o = if keys[slot] == key {
                        vals[slot]
                    } else {
                        let o = tone_rgb([q[0], q[1], q[2]], base_ref[i], logl_ref[i], true);
                        keys[slot] = key;
                        vals[slot] = o;
                        o
                    };
                    q[0] = o[0];
                    q[1] = o[1];
                    q[2] = o[2];
                }
            });
        }
        #[cfg(target_arch = "wasm32")]
        par_rows(px, w, 1, |y, row| {
            let base_i = y * w;
            for (x, q) in row.iter_mut().enumerate() {
                let i = base_i + x;
                if q[3] > 0.0 {
                    let o = tone_rgb([q[0], q[1], q[2]], base[i], logl[i], true);
                    q[0] = o[0];
                    q[1] = o[1];
                    q[2] = o[2];
                }
            }
        });
    } else {
        par_rows(px, w, 1, |y, row| {
            let base_i = y * w;
            for (x, q) in row.iter_mut().enumerate() {
                let i = base_i + x;
                if q[3] > 0.0 {
                    let o = tone_rgb([q[0], q[1], q[2]], base[i], logl[i], false);
                    q[0] = o[0];
                    q[1] = o[1];
                    q[2] = o[2];
                }
            }
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// #6278: the Result swatch is the sampled colour after the shift, and a picked Result sets
    /// the sliders that give it.
    #[test]
    fn replace_color_result_and_shift_round_trip() {
        let from = [0.8, 0.2, 0.2];
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 2e-3);
        assert!(near(replace_color_result(from, 0.0, 0.0, 0.0), from), "no shift, no change");
        for to in [[0.2, 0.3, 0.9], [0.9, 0.85, 0.1], [0.4, 0.1, 0.1], [0.95, 0.6, 0.6], [0.1, 0.6, 0.3]] {
            let (h, s, l) = replace_color_shift(from, to);
            assert!((-180.0..=180.0).contains(&h) && (-100.0..=100.0).contains(&s) && (-100.0..=100.0).contains(&l));
            assert!(near(replace_color_result(from, h, s, l), to), "{to:?}: ({h}, {s}, {l}) gives {:?}", replace_color_result(from, h, s, l));
        }
        // Red to blue turns the short way (−120°, not +240°).
        assert!((replace_color_shift([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]).0 + 120.0).abs() < 0.5);
        // A grey target: saturation all the way down, the hue left alone.
        let (h, s, _) = replace_color_shift(from, [0.5, 0.5, 0.5]);
        assert_eq!((h, s), (0.0, -100.0));
        // Black has no saturation to raise: the slider stays put rather than dividing by zero.
        let (h, s, l) = replace_color_shift([0.0, 0.0, 0.0], [0.2, 0.6, 0.3]);
        assert!(h.is_finite() && s.is_finite() && l > 0.0);
    }

    fn ramp(w: usize, h: usize) -> Vec<[f32; 4]> {
        (0..w * h)
            .map(|i| {
                let x = (i % w) as f32 / (w - 1) as f32;
                [x, x * 0.8, x * 0.6 + 0.1, 1.0]
            })
            .collect()
    }

    #[test]
    fn replace_color_only_touches_matching_pixels() {
        let mut px = vec![[1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]];
        let m = replace_color(&mut px, [1.0, 0.0, 0.0], 40.0, 120.0, 0.0, 0.0);
        assert_eq!(m[1], 0.0);
        assert!(px[0][1] > 0.9 && px[0][0] < 0.1, "{:?}", px[0]);
        assert_eq!(px[1], [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn match_color_moves_statistics_toward_source() {
        let src: Vec<[f32; 4]> = (0..64).map(|i| [0.8, 0.4 + (i % 8) as f32 * 0.02, 0.2, 1.0]).collect();
        let mut tgt: Vec<[f32; 4]> = (0..64).map(|i| [0.2, 0.3, 0.6 + (i % 8) as f32 * 0.03, 1.0]).collect();
        let s = lab_stats(&src, None).unwrap();
        let t = lab_stats(&tgt, None).unwrap();
        match_color(&mut tgt, &t, Some(&s), &MatchColor::default());
        let after = lab_stats(&tgt, None).unwrap();
        for k in 0..3 {
            assert!((after.mean[k] - s.mean[k]).abs() < (t.mean[k] - s.mean[k]).abs() * 0.2 + 1.0, "{k}: {after:?} vs {s:?}");
        }
        // Neutralize with no source: the mean colour goes gray.
        let mut tint: Vec<[f32; 4]> = (0..16).map(|i| [0.7, 0.5, 0.3 + i as f32 * 0.01, 1.0]).collect();
        let t = lab_stats(&tint, None).unwrap();
        match_color(&mut tint, &t, None, &MatchColor { neutralize: true, ..Default::default() });
        let n = lab_stats(&tint, None).unwrap();
        assert!(n.mean[1].abs() < 2.0 && n.mean[2].abs() < 2.0, "{n:?}");
    }

    #[test]
    fn hdr_toning_compresses_range_and_keeps_bounds() {
        let mut px = ramp(40, 10);
        hdr_toning(&mut px, 40, 10, &HdrToning { strength: 2.0, detail: 0.0, saturation: 0.0, ..Default::default() });
        let l0 = luma([px[2][0], px[2][1], px[2][2]]);
        let l1 = luma([px[38][0], px[38][1], px[38][2]]);
        assert!(l1 > l0);
        assert!(px.iter().all(|q| q[..3].iter().all(|v| (0.0..=1.0).contains(v))));
        // A toning curve that inverts luminance flips the order.
        let mut px = ramp(40, 10);
        hdr_toning(&mut px, 40, 10, &HdrToning { strength: 0.0, detail: 0.0, saturation: 0.0, curve: vec![(0.0, 1.0), (1.0, 0.0)], ..Default::default() });
        assert!(luma([px[2][0], px[2][1], px[2][2]]) > luma([px[38][0], px[38][1], px[38][2]]));
    }
}
