//! 细节 (`details`) adjustment — colour-preserving, luma-only rendering.
//!
//! Keeps C3's five parameters, radii and 17-tap sample positions, but normalises the blur weights
//! to sum to 1.0 (C3's 1.2 sum biased every flat area's detail to `-0.2Y`, darkening the whole
//! canvas). Sharpening is an unsharp mask on luma with soft coring and an overshoot cap — never on
//! RGB chroma differences — and every luma change is applied back to RGB by a single gain `k`, so
//! channel ratios (hue and relative saturation) are preserved.
//!
//! All blurs are of **luma**, and the shared [`Field`] is independent of the five slider values:
//! callers cache the blurs of the backdrop and only re-run the pointwise [`combine`] on a slider
//! change. Taps clamp to the document canvas, never to a tile, so results are tile independent.

use crate::{Buffer, Rect};

const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
const EPS: f32 = 1e-6;
/// Normalisation of C3's 17-tap weights (which sum to 1.2) to 1.0.
const NORM: f32 = 1.0 / 1.2;
/// Soft-coring threshold (in luma units) of the micro sharpen: noise below ~0.4% is suppressed.
pub const MICRO_CORE: f32 = 0.004;
/// Unsharp mask gain at `sharpness = 100`, and the maximum per-pixel luma lift it may add.
const SHARP_GAIN: f32 = 0.55;
const SHARP_CAP: f32 = 0.15;
/// Gain of the 浮雕 (emboss) term at `emboss = 100`.
pub const EMBOSS_GAIN: f32 = 0.55;
/// Scale of the micro-blurred luma height gradient into surface-normal slope.
pub const EMBOSS_SLOPE: f32 = 4.0;
/// Light comes from the top (shining down), tilted this much towards the viewer.
const EMBOSS_LIGHT_TILT: f32 = 0.8;
/// Soft-coring threshold of the normal-lighting term (flat areas stay exactly unchanged).
const EMBOSS_CORE: f32 = 0.002;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub sharpness: f32,
    pub clarity: f32,
    pub dehaze: f32,
    pub structure: f32,
    pub center: f32,
    /// 浮雕: height-normal lighting lit from the top (light shining down) in percent
    /// (-100..=100). 0 is the identity.
    pub emboss: f32,
}

impl Params {
    /// Default payload: clarity 15, structure 10.
    pub fn defaults() -> Self {
        Self { sharpness: 0.0, clarity: 15.0, dehaze: 0.0, structure: 10.0, center: 0.0, emboss: 0.0 }
    }

    /// True when the adjustment changes nothing.
    pub fn is_identity(&self) -> bool {
        [self.sharpness, self.clarity, self.dehaze, self.structure, self.center, self.emboss].iter().all(|v| v.abs() <= EPS)
    }

    pub fn needs_micro(&self) -> bool {
        self.sharpness.abs() > EPS
    }

    pub fn needs_clarity(&self) -> bool {
        self.clarity.abs() > EPS || self.dehaze.abs() > EPS || self.center.abs() > EPS
    }

    pub fn needs_structure(&self) -> bool {
        self.structure.abs() > EPS || self.dehaze.abs() > EPS
    }

    pub fn needs_emboss(&self) -> bool {
        self.emboss.abs() > EPS
    }
}

/// Blur radii (`clarity`, `structure`) derived from the shorter side of the document canvas.
pub fn radii(canvas: Rect) -> (i32, i32) {
    let side = canvas.width().max(1).min(canvas.height().max(1)) as f32;
    let clarity = (side / 512.0).round().max(1.0) as i32;
    let structure = (side / 160.0).round().max((clarity + 2) as f32) as i32;
    (clarity, structure)
}

/// Radius of the outer ring of the 17-tap kernel for `radius`.
pub fn far_radius(radius: i32) -> i32 {
    ((radius.max(1) as f32) * 1.5).round().max(1.0) as i32
}

/// Margin around the drawn region a cached luma field needs so its taps never cross a field edge.
/// Depends only on the canvas (not on the slider values), so slider changes reuse the field.
pub fn field_margin(canvas: Rect) -> i32 {
    let (clarity, structure) = radii(canvas);
    far_radius(clarity).max(far_radius(structure)).max(far_radius(1))
}

#[inline]
fn luma(c: [f32; 3]) -> f32 {
    c[0] * LUMA[0] + c[1] * LUMA[1] + c[2] * LUMA[2]
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Luma plane of straight-alpha pixels: transparent texels count as black (`a <= 1e-6` → 0).
pub fn luma_plane(px: &[[f32; 4]]) -> Vec<f32> {
    px.iter().map(|p| if p[3] <= EPS { 0.0 } else { luma([p[0], p[1], p[2]]) }).collect()
}

#[inline]
fn y_at(py: &[f32], rect: Rect, x: i32, y: i32) -> f32 {
    let cx = x.clamp(rect.x0, rect.x1 - 1);
    let cy = y.clamp(rect.y0, rect.y1 - 1);
    py[(cy - rect.y0) as usize * rect.width() as usize + (cx - rect.x0) as usize]
}

/// 3×3 separable binomial `[1,2,1]/4` blur of the luma plane (weights sum to 1.0).
pub fn micro_luma_at(py: &[f32], rect: Rect, x: i32, y: i32) -> f32 {
    let row = |dy: i32| y_at(py, rect, x - 1, y + dy) + 2.0 * y_at(py, rect, x, y + dy) + y_at(py, rect, x + 1, y + dy);
    (row(-1) + 2.0 * row(0) + row(1)) * 0.0625
}

/// Normalised C3 17-tap luma blur (same sample offsets as `webSampleBlurredRGB`, weights ÷ 1.2).
pub fn luma_blur_at(py: &[f32], rect: Rect, x: i32, y: i32, radius: i32) -> f32 {
    let near = radius.max(1);
    let far = far_radius(radius);
    let at = |dx: i32, dy: i32| y_at(py, rect, x + dx, y + dy);
    let mut s = at(0, 0) * 0.2;
    s = s + (at(near, 0) + at(-near, 0) + at(0, near) + at(0, -near)) * 0.1;
    s = s + (at(near, near) + at(near, -near) + at(-near, near) + at(-near, -near)) * 0.065;
    s = s + (at(far, 0) + at(-far, 0) + at(0, far) + at(0, -far)) * 0.055;
    s = s + (at(far, far) + at(far, -far) + at(-far, far) + at(-far, -far)) * 0.03;
    s * NORM
}

/// Soft threshold `sign(d) * max(|d| - tau, 0)` with a C1 quadratic knee inside `±tau`.
pub fn soft_coring(d: f32, tau: f32) -> f32 {
    let ad = d.abs();
    if ad <= tau { d * ad / (2.0 * tau) } else { d.signum() * (ad - 0.5 * tau) }
}

/// Height-based normal lighting for 浮雕: `h_left`, `h_right`, `h_top`, `h_bottom` are the
/// micro-blurred luma height at `(x±1, y)` and `(x, y±1)`. The height gradient gives a surface
/// normal; light shines from the top (down the canvas, tilted towards the viewer), so upward-facing
/// slopes are lit and downward-facing slopes are shaded. Flat (constant-height) areas are exactly 0.
#[inline]
pub fn emboss_lighting(h_left: f32, h_right: f32, h_top: f32, h_bottom: f32) -> f32 {
    let dx = (h_right - h_left) * EMBOSS_SLOPE;
    let dy = (h_bottom - h_top) * EMBOSS_SLOPE;
    let inv_len = 1.0 / (dx * dx + dy * dy + 1.0).sqrt();
    let light_len = (EMBOSS_LIGHT_TILT * EMBOSS_LIGHT_TILT + 1.0).sqrt();
    let dot = (dy * EMBOSS_LIGHT_TILT + 1.0) * inv_len / light_len;
    soft_coring(dot - 1.0 / light_len, EMBOSS_CORE)
}

/// Height lighting at `(x, y)` from a micro-blurred luma plane whose rect is `rect`; neighbour
/// coordinates clamp to the plane's rect like the blur taps do.
#[inline]
pub fn emboss_light_at(micro: &[f32], rect: Rect, x: i32, y: i32) -> f32 {
    let at = |dx: i32, dy: i32| {
        let cx = (x + dx).clamp(rect.x0, rect.x1 - 1);
        let cy = (y + dy).clamp(rect.y0, rect.y1 - 1);
        micro[(cy - rect.y0) as usize * rect.width() as usize + (cx - rect.x0) as usize]
    };
    emboss_lighting(at(-1, 0), at(1, 0), at(0, -1), at(0, 1))
}

/// The luma lift of the 浮雕 term for one lighting sample (`amount` is `emboss % / 100`, clamped by
/// the caller's sign convention; the cap matches the sharpener).
#[inline]
pub fn emboss_delta(lighting: f32, amount: f32) -> f32 {
    (amount * EMBOSS_GAIN * lighting).clamp(-SHARP_CAP, SHARP_CAP)
}

/// Maps a target luma back to RGB by a single gain so channel ratios (hue & saturation) survive.
/// Clamps the gain to the gamut boundary along the constant-chrominance ray (`max(R,G,B) == 1`)
/// rather than clipping channels, which would wash highlights towards white. Alpha is untouched.
pub fn restore_color(base: [f32; 3], base_luma: f32, target_luma: f32) -> [f32; 3] {
    let target = target_luma.clamp(0.0, 1.0);
    if base_luma <= 1e-4 {
        let d = target - base_luma;
        return [(base[0] + d).clamp(0.0, 1.0), (base[1] + d).clamp(0.0, 1.0), (base[2] + d).clamp(0.0, 1.0)];
    }
    let max_c = base[0].max(base[1]).max(base[2]);
    let k_max = if max_c > 1e-6 { 1.0 / max_c } else { 1e6 };
    let k = (target / base_luma).clamp(0.0, k_max);
    [base[0] * k, base[1] * k, base[2] * k]
}

/// Luma of one blurred neighbour set (`None` means that blur is not computed for this pass).
#[derive(Clone, Copy, Debug, Default)]
pub struct BlurSample {
    pub micro: Option<f32>,
    pub clarity: Option<f32>,
    pub structure: Option<f32>,
    /// 浮雕 height lighting (`emboss_light_at`), when `Params::needs_emboss`.
    pub emboss: Option<f32>,
}

/// Pointwise combination on luma, then applied back to RGB with a single colour-preserving gain
/// (no chroma sharpening and no `colorContrast` stretch). `blurs` may supply all three fields even
/// when a slider is zero — zero coefficients multiply that term out.
pub fn combine(base: [f32; 3], blurs: &BlurSample, p: &Params, canvas: Rect, x: i32, y: i32) -> [f32; 3] {
    let sharpness = p.sharpness.clamp(-100.0, 100.0) / 100.0;
    let clarity = p.clarity.clamp(-100.0, 100.0) / 100.0;
    let dehaze = p.dehaze.clamp(-100.0, 100.0) / 100.0;
    let structure = p.structure.clamp(-100.0, 100.0) / 100.0;
    let center_amount = p.center.clamp(-100.0, 100.0) / 100.0;
    let emboss_amount = p.emboss.clamp(-100.0, 100.0) / 100.0;

    let base_luma = luma(base);
    let sharp_delta = match blurs.micro {
        Some(mb) => (sharpness * SHARP_GAIN * soft_coring(base_luma - mb, MICRO_CORE)).clamp(-SHARP_CAP, SHARP_CAP),
        None => 0.0,
    };
    let clarity_detail = blurs.clarity.map_or(0.0, |b| base_luma - b);
    let structure_detail = blurs.structure.map_or(0.0, |b| base_luma - b);

    let w = canvas.width().max(1) as f32;
    let h = canvas.height().max(1) as f32;
    let center = [w * 0.5, h * 0.5];
    let rel_pos = [(x - canvas.x0) as f32 + 0.5, (y - canvas.y0) as f32 + 0.5];
    let dx = rel_pos[0] - center[0];
    let dy = rel_pos[1] - center[1];
    let dist = (dx * dx + dy * dy).sqrt();
    let max_dist = (center[0] * center[0] + center[1] * center[1]).sqrt().max(1.0);
    let center_dist = dist / max_dist;
    let center_mask = 1.0 - smoothstep(0.18, 1.0, center_dist);
    let center_strength = center_amount * (2.0 * center_mask - 1.0) * 0.9;
    let center_detail = clarity_detail * center_strength;

    let dehaze_lift = dehaze * (0.6 - base_luma) * 0.22;
    let luma_delta = clarity_detail * (clarity * 0.7 + dehaze * 0.18) + structure_detail * (structure * 0.95 + dehaze * 0.24);
    let emboss_lift = blurs.emboss.map_or(0.0, |r| emboss_delta(r, emboss_amount));
    let target_luma = (base_luma + sharp_delta + luma_delta + center_detail + dehaze_lift + emboss_lift).clamp(0.0, 1.0);
    restore_color(base, base_luma, target_luma)
}

fn plane_map(rect: Rect, f: impl Fn(i32, i32) -> f32) -> Vec<f32> {
    let w = rect.width() as usize;
    let mut out = vec![0.0f32; w * rect.height() as usize];
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            out[(y - rect.y0) as usize * w + (x - rect.x0) as usize] = f(x, y);
        }
    }
    out
}

/// Per-pixel `(micro, clarity, structure, 0)` luma blurs over `buf.rect`. Used by the GPU
/// compositor's CPU fallback for the shared details field texture; 浮雕 lighting is derived from
/// the micro channel's neighbours in the adjust pass.
pub fn blur_texels(buf: &Buffer) -> Vec<[f32; 4]> {
    let py = luma_plane(&buf.px);
    let rect = buf.rect;
    let (cr, sr) = radii(rect);
    let micro = plane_map(rect, |x, y| micro_luma_at(&py, rect, x, y));
    let clarity = plane_map(rect, |x, y| luma_blur_at(&py, rect, x, y, cr));
    let structure = plane_map(rect, |x, y| luma_blur_at(&py, rect, x, y, sr));
    (0..micro.len()).map(|i| [micro[i], clarity[i], structure[i], 0.0]).collect()
}

/// Applies `params` to `dst` using luma blurs read from `source` (whose `rect` must cover
/// `dst.rect` and its taps). Taps clamp to `source.rect`, never to `dst` tiles.
pub fn apply_from_source(source: &Buffer, dst: &mut Buffer, p: &Params, canvas: Rect) {
    if p.is_identity() {
        return;
    }
    let src_rect = source.rect;
    let py = luma_plane(&source.px);
    let (clarity_r, structure_r) = radii(canvas);
    let micro = (p.needs_micro() || p.needs_emboss()).then(|| plane_map(src_rect, |x, y| micro_luma_at(&py, src_rect, x, y)));
    let clarity = p.needs_clarity().then(|| plane_map(src_rect, |x, y| luma_blur_at(&py, src_rect, x, y, clarity_r)));
    let structure = p.needs_structure().then(|| plane_map(src_rect, |x, y| luma_blur_at(&py, src_rect, x, y, structure_r)));
    let emboss = p.needs_emboss().then(|| {
        let m = micro.as_ref().expect("emboss computes the micro height plane");
        plane_map(src_rect, |x, y| emboss_light_at(m, src_rect, x, y))
    });
    let sw = src_rect.width() as usize;
    let dw = dst.rect.width() as usize;
    for (i, px) in dst.px.iter_mut().enumerate() {
        if px[3] <= 0.0 {
            continue;
        }
        let x = dst.rect.x0 + (i % dw) as i32;
        let y = dst.rect.y0 + (i / dw) as i32;
        if !src_rect.contains(x, y) {
            continue;
        }
        let si = (y - src_rect.y0) as usize * sw + (x - src_rect.x0) as usize;
        let blurs = BlurSample {
            micro: micro.as_ref().map(|v| v[si]),
            clarity: clarity.as_ref().map(|v| v[si]),
            structure: structure.as_ref().map(|v| v[si]),
            emboss: emboss.as_ref().map(|v| v[si]),
        };
        let o = combine([px[0], px[1], px[2]], &blurs, p, canvas, x, y);
        px[..3].copy_from_slice(&o);
    }
}

/// Single-buffer path (whole canvas in `buf`, or a destructive adjustment): `canvas` names the
/// document canvas used for radii and the centre term. Neighbour taps clamp to `buf.rect`.
pub fn apply_in_canvas(buf: &mut Buffer, p: &Params, canvas: Rect) {
    let src = buf.clone();
    apply_from_source(&src, buf, p, canvas);
}

/// 8-bit RGB/RGBA destructive fast path: same luma blur kernels and color-preserving restore as
/// [`apply`], without materialising the float RGBA tile. Blur rows away from the clamped border
/// run eight pixels at a time with the exact same f32 operation order.
pub(super) fn apply_u8(reg: &mut super::quantized::U8Region<'_>, p: &Params) {
    if p.is_identity() {
        return;
    }
    let dec = super::quantized::decode_table();
    let (bpp, stride, w, h) = (reg.bpp, reg.stride, reg.w, reg.h);
    let (rx0, ry0, doc_x, doc_y) = (reg.x0, reg.y0, reg.doc_x, reg.doc_y);
    if w == 0 || h == 0 {
        return;
    }
    let canvas = Rect { x0: doc_x, y0: doc_y, x1: doc_x + w as i32, y1: doc_y + h as i32 };
    let (clarity_r, structure_r) = radii(canvas);

    // A tile of one flat colour has constant luma everywhere; every blur tap then evaluates the
    // same constant. Without the centre mask that makes the result the same transformed colour for
    // the whole tile, which we can compute once.
    let mut uniform = true;
    let first = {
        let start = (ry0 * stride + rx0) * bpp;
        let p0 = &reg.data[start..start + bpp];
        [p0[0], p0[1], p0[2]]
    };
    let mut alpha_mode = 0u8;
    'scan: for ry in 0..h {
        let start = ((ry0 + ry) * stride + rx0) * bpp;
        let row = &reg.data[start..start + w * bpp];
        if bpp == 4 {
            for px in row.chunks_exact(4) {
                if px[3] == 0 {
                    alpha_mode |= 1;
                } else {
                    alpha_mode |= 2;
                }
                if alpha_mode == 3 {
                    uniform = false;
                    break 'scan;
                }
            }
        }
        if bpp == 3 {
            for px in row.chunks_exact(3) {
                if px[0] != first[0] || px[1] != first[1] || px[2] != first[2] {
                    uniform = false;
                    break 'scan;
                }
            }
        } else {
            for px in row.chunks_exact(4) {
                if px[0] != first[0] || px[1] != first[1] || px[2] != first[2] {
                    uniform = false;
                    break 'scan;
                }
            }
        }
    }
    let center_amount = p.center.clamp(-100.0, 100.0) / 100.0;
    if uniform && center_amount == 0.0 {
        if bpp == 4 && alpha_mode == 1 {
            return;
        }
        let rgb = [dec[first[0] as usize], dec[first[1] as usize], dec[first[2] as usize]];
        let y = luma(rgb);
        let one = Rect { x0: 0, y0: 0, x1: 1, y1: 1 };
        let py = [y];
        let blurs = BlurSample {
            micro: p.needs_micro().then(|| micro_luma_at(&py, one, 0, 0)),
            clarity: p.needs_clarity().then(|| luma_blur_at(&py, one, 0, 0, clarity_r)),
            structure: p.needs_structure().then(|| luma_blur_at(&py, one, 0, 0, structure_r)),
            emboss: p.needs_emboss().then(|| emboss_lighting(y, y, y, y)),
        };
        let o = combine(rgb, &blurs, p, canvas, doc_x, doc_y);
        let q = [super::quantized::q8(o[0]), super::quantized::q8(o[1]), super::quantized::q8(o[2])];
        for ry in 0..h {
            let start = ((ry0 + ry) * stride + rx0) * bpp;
            let row = &mut reg.data[start..start + w * bpp];
            if bpp == 4 {
                for px in row.chunks_exact_mut(4) {
                    if px[3] != 0 {
                        px[0] = q[0];
                        px[1] = q[1];
                        px[2] = q[2];
                    }
                }
            } else {
                for px in row.chunks_exact_mut(3) {
                    px[0] = q[0];
                    px[1] = q[1];
                    px[2] = q[2];
                }
            }
        }
        return;
    }

    let n = w * h;
    let mut py = vec![0.0f32; n];
    let mut pr = vec![0.0f32; n];
    let mut pg = vec![0.0f32; n];
    let mut pb = vec![0.0f32; n];
    for ry in 0..h {
        let start = ((ry0 + ry) * stride + rx0) * bpp;
        let row = &reg.data[start..start + w * bpp];
        let lrow = &mut py[ry * w..(ry + 1) * w];
        let rrow = &mut pr[ry * w..(ry + 1) * w];
        let grow = &mut pg[ry * w..(ry + 1) * w];
        let brow = &mut pb[ry * w..(ry + 1) * w];
        if bpp == 4 {
            for (rx, px) in row.chunks_exact(4).enumerate() {
                let (r, g, b) = if px[3] == 0 {
                    (0.0, 0.0, 0.0)
                } else {
                    (dec[px[0] as usize], dec[px[1] as usize], dec[px[2] as usize])
                };
                rrow[rx] = r;
                grow[rx] = g;
                brow[rx] = b;
                lrow[rx] = if px[3] == 0 { 0.0 } else { luma([dec[px[0] as usize], dec[px[1] as usize], dec[px[2] as usize]]) };
            }
        } else {
            for (rx, px) in row.chunks_exact(3).enumerate() {
                let (r, g, b) = (dec[px[0] as usize], dec[px[1] as usize], dec[px[2] as usize]);
                rrow[rx] = r;
                grow[rx] = g;
                brow[rx] = b;
                lrow[rx] = luma([r, g, b]);
            }
        }
    }
    let micro_plane = (p.needs_micro() || p.needs_emboss()).then(|| plane_micro_u8(&py, w, h));
    let clarity_plane = p.needs_clarity().then(|| plane_blur_u8(&py, w, h, clarity_r));
    let structure_plane = p.needs_structure().then(|| plane_blur_u8(&py, w, h, structure_r));
    let emboss_plane = p.needs_emboss().then(|| {
        let rect = Rect { x0: 0, y0: 0, x1: w as i32, y1: h as i32 };
        let m = micro_plane.as_ref().expect("emboss computes the micro height plane");
        (0..w * h)
            .map(|i| emboss_light_at(m, rect, (i % w) as i32, (i / w) as i32))
            .collect::<Vec<f32>>()
    });

    let sharpness = p.sharpness.clamp(-100.0, 100.0) / 100.0;
    let clarity = p.clarity.clamp(-100.0, 100.0) / 100.0;
    let dehaze = p.dehaze.clamp(-100.0, 100.0) / 100.0;
    let structure = p.structure.clamp(-100.0, 100.0) / 100.0;
    let emboss_amount = p.emboss.clamp(-100.0, 100.0) / 100.0;
    let clarity_coeff = clarity * 0.7 + dehaze * 0.18;
    let structure_coeff = structure * 0.95 + dehaze * 0.24;
    let emboss_lift_plane: Option<Vec<f32>> =
        emboss_plane.as_ref().map(|r| r.iter().map(|&e| emboss_delta(e, emboss_amount)).collect());
    let fast_center = center_amount == 0.0;

    if fast_center && !p.needs_micro() {
        if let (Some(cp), Some(sp)) = (clarity_plane.as_ref(), structure_plane.as_ref()) {
            let level = fearless_simd::Level::new();
            let py = &py;
            let pr = &pr;
            let pg = &pg;
            let pb = &pb;
            let cp = cp.as_slice();
            let sp = sp.as_slice();
            let emb = emboss_lift_plane.as_deref();
            fearless_simd::dispatch!(level, simd => details_rows_simd(simd, reg, py, pr, pg, pb, cp, sp, emb, clarity_coeff, structure_coeff, dehaze));
            return;
        }
    }

    for ry in 0..h {
        let start = ((ry0 + ry) * stride + rx0) * bpp;
        let row = &mut reg.data[start..start + w * bpp];
        for rx in 0..w {
            let i = ry * w + rx;
            let px = if bpp == 4 { &mut row[rx * 4..rx * 4 + 4] } else { &mut row[rx * 3..rx * 3 + 3] };
            if bpp == 4 && px[3] == 0 {
                continue;
            }
            let base = [dec[px[0] as usize], dec[px[1] as usize], dec[px[2] as usize]];
            let o = if fast_center {
                let base_luma = luma(base);
                let sharp_delta = if sharpness != 0.0 {
                    match &micro_plane {
                        Some(mb) => (sharpness * SHARP_GAIN * soft_coring(base_luma - mb[i], MICRO_CORE)).clamp(-SHARP_CAP, SHARP_CAP),
                        None => 0.0,
                    }
                } else {
                    0.0
                };
                let clarity_detail = clarity_plane.as_ref().map_or(0.0, |v| base_luma - v[i]);
                let structure_detail = structure_plane.as_ref().map_or(0.0, |v| base_luma - v[i]);
                let dehaze_lift = dehaze * (0.6 - base_luma) * 0.22;
                let luma_delta = clarity_detail * clarity_coeff + structure_detail * structure_coeff;
                let emboss_lift = emboss_lift_plane.as_ref().map_or(0.0, |v| v[i]);
                let target_luma = (base_luma + sharp_delta + luma_delta + dehaze_lift + emboss_lift).clamp(0.0, 1.0);
                restore_color(base, base_luma, target_luma)
            } else {
                let blurs = BlurSample {
                    micro: p.needs_micro().then(|| micro_plane.as_ref().map(|v| v[i])).flatten(),
                    clarity: clarity_plane.as_ref().map(|v| v[i]),
                    structure: structure_plane.as_ref().map(|v| v[i]),
                    emboss: emboss_plane.as_ref().map(|v| v[i]),
                };
                combine(base, &blurs, p, canvas, doc_x + rx as i32, doc_y + ry as i32)
            };
            px[0] = super::quantized::q8(o[0]);
            px[1] = super::quantized::q8(o[1]);
            px[2] = super::quantized::q8(o[2]);
        }
    }
}

fn plane_micro_u8(py: &[f32], w: usize, h: usize) -> Vec<f32> {
    let rect = Rect { x0: 0, y0: 0, x1: w as i32, y1: h as i32 };
    let mut out = vec![0.0f32; w * h];
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            out[y as usize * w + x as usize] = micro_luma_at(py, rect, x, y);
        }
    }
    out
}

#[inline]
fn blur_at_local(py: &[f32], w: usize, h: usize, x: i32, y: i32, radius: i32) -> f32 {
    let near = radius.max(1);
    let far = far_radius(radius);
    let at = |dx: i32, dy: i32| -> f32 {
        let cx = (x + dx).clamp(0, w as i32 - 1) as usize;
        let cy = (y + dy).clamp(0, h as i32 - 1) as usize;
        py[cy * w + cx]
    };
    let mut s = at(0, 0) * 0.2;
    s = s + (at(near, 0) + at(-near, 0) + at(0, near) + at(0, -near)) * 0.1;
    s = s + (at(near, near) + at(near, -near) + at(-near, near) + at(-near, -near)) * 0.065;
    s = s + (at(far, 0) + at(-far, 0) + at(0, far) + at(0, -far)) * 0.055;
    s = s + (at(far, far) + at(far, -far) + at(-far, far) + at(-far, -far)) * 0.03;
    s * NORM
}

#[inline(always)]
fn blur_plane_simd<S: fearless_simd::Simd>(simd: S, padded: &[f32], pw: usize, w: usize, h: usize, pad: usize, out: &mut [f32], near: i32, far: i32) {
    use fearless_simd::prelude::*;
    let n = S::f32s::N;
    let f = |v: f32| S::f32s::splat(simd, v);
    let w0 = f(0.2);
    let w1 = f(0.1);
    let w2 = f(0.065);
    let w3 = f(0.055);
    let w4 = f(0.03);
    let wn = f(NORM);
    for y in 0..h {
        let cy = y + pad;
        let row_out = &mut out[y * w..(y + 1) * w];
        // One contiguous window per tap, valid for every x in 0..w: no clamped indexing and no
        // closure call in the inner vector loop.
        macro_rules! window {
            ($dy:expr, $dx:expr) => {{
                let sy = (cy as i32 + $dy) as usize;
                let sx = (pad as i32 + $dx) as usize;
                &padded[sy * pw + sx..sy * pw + sx + w]
            }};
        }
        let c0 = window!(0, 0);
        let nxp = window!(0, near);
        let nxn = window!(0, -near);
        let nyp = window!(near, 0);
        let nyn = window!(-near, 0);
        let dpp = window!(near, near);
        let dpn = window!(near, -near);
        let dnp = window!(-near, near);
        let dnn = window!(-near, -near);
        let fxp = window!(0, far);
        let fxn = window!(0, -far);
        let fyp = window!(far, 0);
        let fyn = window!(-far, 0);
        let fpp = window!(far, far);
        let fpn = window!(far, -far);
        let fnp = window!(-far, far);
        let fnn = window!(-far, -far);
        let mut x = 0usize;
        while x < w {
            if x + n > w {
                // Overlapping the previous vector is safe: the tail is recomputed from the same taps.
                x = w - n;
            }
            let mut s = S::f32s::from_slice(simd, &c0[x..x + n]) * w0;
            s = s + (S::f32s::from_slice(simd, &nxp[x..x + n]) + S::f32s::from_slice(simd, &nxn[x..x + n]) + S::f32s::from_slice(simd, &nyp[x..x + n]) + S::f32s::from_slice(simd, &nyn[x..x + n])) * w1;
            s = s + (S::f32s::from_slice(simd, &dpp[x..x + n]) + S::f32s::from_slice(simd, &dpn[x..x + n]) + S::f32s::from_slice(simd, &dnp[x..x + n]) + S::f32s::from_slice(simd, &dnn[x..x + n])) * w2;
            s = s + (S::f32s::from_slice(simd, &fxp[x..x + n]) + S::f32s::from_slice(simd, &fxn[x..x + n]) + S::f32s::from_slice(simd, &fyp[x..x + n]) + S::f32s::from_slice(simd, &fyn[x..x + n])) * w3;
            s = s + (S::f32s::from_slice(simd, &fpp[x..x + n]) + S::f32s::from_slice(simd, &fpn[x..x + n]) + S::f32s::from_slice(simd, &fnp[x..x + n]) + S::f32s::from_slice(simd, &fnn[x..x + n])) * w4;
            let v = s * wn;
            row_out[x..x + n].copy_from_slice(v.as_slice());
            x += n;
        }
    }
}

fn plane_blur_u8(py: &[f32], w: usize, h: usize, radius: i32) -> Vec<f32> {
    let near = radius.max(1);
    let far = far_radius(radius);
    let mut out = vec![0.0f32; w * h];
    if w == 0 || h == 0 || w < 8 {
        for y in 0..h {
            for x in 0..w {
                out[y * w + x] = blur_at_local(py, w, h, x as i32, y as i32, radius);
            }
        }
        return out;
    }
    // Replicate the tile edges into a padded luma plane so every tap is an in-bounds contiguous
    // load; the whole plane, including its clamped border, is then evaluated by one SIMD kernel.
    let pad = far as usize;
    let pw = w + 2 * pad;
    let ph = h + 2 * pad;
    let mut padded = vec![0.0f32; pw * ph];
    for y in 0..h {
        let src = &py[y * w..(y + 1) * w];
        let cy = y + pad;
        padded[cy * pw + pad..cy * pw + pad + w].copy_from_slice(src);
        let left = src[0];
        let right = src[w - 1];
        for x in 0..pad {
            padded[cy * pw + x] = left;
            padded[cy * pw + pad + w + x] = right;
        }
    }
    let top_row = padded[pad * pw..(pad + 1) * pw].to_vec();
    let bottom_row = padded[(h + pad - 1) * pw..(h + pad) * pw].to_vec();
    for y in 0..pad {
        padded[y * pw..(y + 1) * pw].copy_from_slice(&top_row);
        let by = h + pad + y;
        padded[by * pw..(by + 1) * pw].copy_from_slice(&bottom_row);
    }
    let level = fearless_simd::Level::new();
    fearless_simd::dispatch!(level, simd => blur_plane_simd(simd, &padded, pw, w, h, pad, &mut out, near, far));
    out
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn details_rows_simd<S: fearless_simd::Simd>(
    simd: S,
    reg: &mut super::quantized::U8Region<'_>,
    py: &[f32],
    pr: &[f32],
    pg: &[f32],
    pb: &[f32],
    clarity: &[f32],
    structure: &[f32],
    emboss: Option<&[f32]>,
    clarity_coeff: f32,
    structure_coeff: f32,
    dehaze: f32,
) {
    use fearless_simd::prelude::*;
    let n = S::f32s::N;
    let f = |v: f32| S::f32s::splat(simd, v);
    let zero = f(0.0);
    let one = f(1.0);
    let (bpp, stride, w, h) = (reg.bpp, reg.stride, reg.w, reg.h);
    let (rx0, ry0, doc_x, doc_y) = (reg.x0, reg.y0, reg.doc_x, reg.doc_y);
    for ry in 0..h {
        let start = ((ry0 + ry) * stride + rx0) * bpp;
        let row = &mut reg.data[start..start + w * bpp];
        let mut rx = 0usize;
        while rx + n <= w {
            let i = ry * w + rx;
            let base_l = S::f32s::from_slice(simd, &py[i..i + n]);
            let r = S::f32s::from_slice(simd, &pr[i..i + n]);
            let g = S::f32s::from_slice(simd, &pg[i..i + n]);
            let b = S::f32s::from_slice(simd, &pb[i..i + n]);
            let cv = S::f32s::from_slice(simd, &clarity[i..i + n]);
            let sv = S::f32s::from_slice(simd, &structure[i..i + n]);
            let clarity_detail = base_l - cv;
            let structure_detail = base_l - sv;
            let dehaze_lift = (f(dehaze) * (f(0.6) - base_l)) * f(0.22);
            let luma_delta = (clarity_detail * f(clarity_coeff)) + (structure_detail * f(structure_coeff));
            let emb = match emboss {
                Some(e) => S::f32s::from_slice(simd, &e[i..i + n]),
                None => zero,
            };
            let target = (((base_l + luma_delta) + dehaze_lift) + emb).max(zero).min(one);
            let low = base_l.simd_le(f(1e-4));
            let d = target - base_l;
            let low_r = (r + d).max(zero).min(one);
            let low_g = (g + d).max(zero).min(one);
            let low_b = (b + d).max(zero).min(one);
            let max_c = r.max(g).max(b);
            let k_max = max_c.simd_gt(f(1e-6)).select(one / max_c, f(1e6));
            let k = (target / base_l).max(zero).min(k_max);
            let high_r = r * k;
            let high_g = g * k;
            let high_b = b * k;
            let out_r = low.select(low_r, high_r).max(zero).min(one);
            let out_g = low.select(low_g, high_g).max(zero).min(one);
            let out_b = low.select(low_b, high_b).max(zero).min(one);
            let qr = S::u32s::truncate_from(out_r * f(255.0) + f(0.5));
            let qg = S::u32s::truncate_from(out_g * f(255.0) + f(0.5));
            let qb = S::u32s::truncate_from(out_b * f(255.0) + f(0.5));
            let ar = qr.as_slice();
            let ag = qg.as_slice();
            let ab = qb.as_slice();
            for j in 0..n {
                let px = &mut row[(rx + j) * bpp..(rx + j) * bpp + bpp];
                if bpp == 4 && px[3] == 0 {
                    continue;
                }
                px[0] = ar[j] as u8;
                px[1] = ag[j] as u8;
                px[2] = ab[j] as u8;
            }
            rx += n;
        }
        while rx < w {
            let px = &mut row[rx * bpp..rx * bpp + bpp];
            if bpp == 4 && px[3] == 0 {
                rx += 1;
                continue;
            }
            let i = ry * w + rx;
            let base = [pr[i], pg[i], pb[i]];
            let base_luma = py[i];
            let clarity_detail = base_luma - clarity[i];
            let structure_detail = base_luma - structure[i];
            let dehaze_lift = dehaze * (0.6 - base_luma) * 0.22;
            let luma_delta = clarity_detail * clarity_coeff + structure_detail * structure_coeff;
            let emb = emboss.map_or(0.0, |e| e[i]);
            let target_luma = (base_luma + luma_delta + dehaze_lift + emb).clamp(0.0, 1.0);
            let o = restore_color(base, base_luma, target_luma);
            px[0] = super::quantized::q8(o[0]);
            px[1] = super::quantized::q8(o[1]);
            px[2] = super::quantized::q8(o[2]);
            rx += 1;
        }
    }
    let _ = (doc_x, doc_y);
}


/// Whole-buffer entry: the buffer is the document canvas.
pub fn apply(buf: &mut Buffer, p: &Params) {
    let canvas = buf.rect;
    apply_in_canvas(buf, p, canvas);
}

/// Precomputed luma blurs over `rect` for one details adjustment layer, shared by all tiles and
/// independent of the six slider values.
#[derive(Clone, Debug)]
pub struct Field {
    pub rect: Rect,
    pub canvas: Rect,
    micro: Vec<f32>,
    clarity: Vec<f32>,
    structure: Vec<f32>,
    emboss: Vec<f32>,
}

/// Builds all luma blurs covering `out_rect`. `source` must hold everything within
/// `field_margin(canvas)` around `out_rect` (clamped to the canvas), so taps inside `out_rect`
/// equal canvas-clamped taps.
pub fn build_field(source: &Buffer, out_rect: Rect, canvas: Rect) -> Field {
    let py = luma_plane(&source.px);
    let (clarity_r, structure_r) = radii(canvas);
    let micro = plane_map(out_rect, |x, y| micro_luma_at(&py, source.rect, x, y));
    let clarity = plane_map(out_rect, |x, y| luma_blur_at(&py, source.rect, x, y, clarity_r));
    let structure = plane_map(out_rect, |x, y| luma_blur_at(&py, source.rect, x, y, structure_r));
    let height_light_at = |x: i32, y: i32| {
        let h = |dx: i32, dy: i32| {
            let cx = (x + dx).clamp(source.rect.x0, source.rect.x1 - 1);
            let cy = (y + dy).clamp(source.rect.y0, source.rect.y1 - 1);
            micro_luma_at(&py, source.rect, cx, cy)
        };
        emboss_lighting(h(-1, 0), h(1, 0), h(0, -1), h(0, 1))
    };
    let emboss = plane_map(out_rect, height_light_at);
    Field { rect: out_rect, canvas, micro, clarity, structure, emboss }
}

impl Field {
    pub fn covers(&self, rect: Rect) -> bool {
        self.rect.contains_rect(&rect)
    }

    /// The field as upload-ready texels `[micro, clarity, structure, 0]`, row-major in `rect`.
    /// 浮雕 lighting is derived from the micro channel's neighbours by the adjust pass.
    pub fn texels(&self) -> Vec<[f32; 4]> {
        (0..self.micro.len()).map(|i| [self.micro[i], self.clarity[i], self.structure[i], 0.0]).collect()
    }

    /// Applies `params` with the precomputed blurs to `buf` (its rect must be covered by `covers`).
    pub fn apply(&self, buf: &mut Buffer, p: &Params) {
        if p.is_identity() {
            return;
        }
        let w = self.rect.width() as usize;
        let dw = buf.rect.width() as usize;
        for (i, px) in buf.px.iter_mut().enumerate() {
            if px[3] <= 0.0 {
                continue;
            }
            let x = buf.rect.x0 + (i % dw) as i32;
            let y = buf.rect.y0 + (i / dw) as i32;
            let fi = (y - self.rect.y0) as usize * w + (x - self.rect.x0) as usize;
            let blurs = BlurSample {
                micro: Some(self.micro[fi]),
                clarity: Some(self.clarity[fi]),
                structure: Some(self.structure[fi]),
                emboss: Some(self.emboss[fi]),
            };
            let o = combine([px[0], px[1], px[2]], &blurs, p, self.canvas, x, y);
            px[..3].copy_from_slice(&o);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::{Color, ColorMode, SampleType};
    use photocraft_doc::{Adjustment, Document, Layer, LayerContent, Size};

    #[test]
    fn defaults_and_identity() {
        let d = Params::defaults();
        assert_eq!((d.sharpness, d.clarity, d.dehaze, d.structure, d.center), (0.0, 15.0, 0.0, 10.0, 0.0));
        assert!(!d.is_identity());
        assert!(Params { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 0.0 }.is_identity());
        assert!(Params { sharpness: 1e-7, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 0.0 }.is_identity());
    }

    #[test]
    fn radii_and_margin_follow_the_shorter_canvas_side() {
        assert_eq!(radii(Rect::new(0, 0, 512, 512)), (1, 3));
        assert_eq!(radii(Rect::new(0, 0, 1000, 600)), (1, 4));
        assert_eq!(radii(Rect::new(0, 0, 4000, 6000)), (8, 25));
        assert_eq!(far_radius(1), 2);
        assert_eq!(far_radius(25), 38);
        assert_eq!(far_radius(3), 5);
        assert_eq!(field_margin(Rect::new(0, 0, 4000, 6000)), 38);
    }

    #[test]
    fn blur_kernels_are_normalised_and_clamp_to_canvas() {
        let rect = Rect::new(0, 0, 11, 11);
        let px = vec![[0.25, 0.5, 0.75, 1.0]; 121];
        let py = luma_plane(&px);
        let y = luma([0.25, 0.5, 0.75]);
        assert!((luma_blur_at(&py, rect, 5, 5, 1) - y).abs() < 1e-6);
        assert!((micro_luma_at(&py, rect, 5, 5) - y).abs() < 1e-6);
        assert!((luma_blur_at(&py, rect, 0, 0, 3) - y).abs() < 1e-6);
        assert!((micro_luma_at(&py, rect, 0, 0) - y).abs() < 1e-6);
        let clear = vec![[1.0, 1.0, 1.0, 0.0]; 121];
        let py_clear = luma_plane(&clear);
        assert_eq!(py_clear, vec![0.0; 121]);
        assert_eq!(luma_blur_at(&py_clear, rect, 5, 5, 1), 0.0);
    }

    #[test]
    fn soft_coring_is_smooth_and_suppresses_low_noise() {
        assert_eq!(soft_coring(0.0, MICRO_CORE), 0.0);
        assert!(soft_coring(0.001, MICRO_CORE).abs() < 0.0002);
        assert!((soft_coring(0.01, MICRO_CORE) - (0.01 - 0.002)).abs() < 1e-7);
        assert!((soft_coring(-0.01, MICRO_CORE) + (0.01 - 0.002)).abs() < 1e-7);
    }

    #[test]
    fn restore_color_keeps_channel_ratios_even_in_highlights() {
        let base = [0.8, 0.4, 0.2];
        let y = luma(base);
        let same = restore_color(base, y, y);
        assert!(same.iter().zip(base).all(|(a, b)| (a - b).abs() < 1e-6));
        let bright = restore_color(base, y, y * 3.0);
        assert!((bright[0] - 1.0).abs() < 1e-6, "{bright:?}");
        assert!((bright[1] - 0.5).abs() < 1e-6 && (bright[2] - 0.25).abs() < 1e-6, "{bright:?}");
    }

    #[test]
    fn flat_colours_are_untouched_by_default_sharpen_clarity_structure_and_center() {
        let canvas = Rect::new(0, 0, 96, 64);
        for rgb in [[0.8, 0.4, 0.2], [0.5, 0.5, 0.5], [0.1, 0.6, 0.9], [0.05, 0.03, 0.02]] {
            let buf = Buffer { rect: canvas, px: vec![[rgb[0], rgb[1], rgb[2], 1.0]; (96 * 64) as usize] };
            for p in [
                Params::defaults(),
                Params { sharpness: 100.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 0.0 },
                Params { sharpness: -100.0, clarity: 100.0, dehaze: 0.0, structure: -100.0, center: 0.0, emboss: 0.0 },
                Params { sharpness: 80.0, clarity: 70.0, dehaze: 0.0, structure: 60.0, center: -50.0, emboss: 0.0 },
                Params { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 100.0 },
                Params { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: -100.0 },
            ] {
                let mut out = buf.clone();
                apply(&mut out, &p);
                for (a, b) in out.px.iter().zip(&buf.px) {
                    for c in 0..4 {
                        assert!((a[c] - b[c]).abs() < 1e-5, "flat {rgb:?} with {p:?}: got {a:?}, want {b:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn luma_sharpen_and_dehaze_preserve_channel_ratios_and_keep_alpha() {
        let rect = Rect::new(0, 0, 9, 7);
        let mut buf = Buffer::transparent(rect);
        for (i, p) in buf.px.iter_mut().enumerate() {
            *p = if i % 5 == 0 { [0.8, 0.2, 0.1, 0.0] } else { [0.2 + (i % 7) as f32 * 0.07, 0.15 + (i % 5) as f32 * 0.06, 0.4, 0.5] };
        }
        let before = buf.clone();
        apply(&mut buf, &Params { sharpness: 80.0, clarity: 40.0, dehaze: 30.0, structure: 50.0, center: 30.0, emboss: 0.0 });
        for (i, (a, b)) in buf.px.iter().zip(&before.px).enumerate() {
            assert_eq!(a[3], b[3], "pixel {i}: alpha changed");
            if b[3] <= 0.0 {
                assert_eq!(*a, *b, "pixel {i}: transparent pixel changed");
                continue;
            }
            if a.iter().take(3).all(|v| *v > 1e-3) && a.iter().take(3).any(|v| *v < 0.98) {
                let ratios_a = [a[0] / a[1], a[2] / a[1]];
                let ratios_b = [b[0] / b[1], b[2] / b[1]];
                assert!((ratios_a[0] - ratios_b[0]).abs() < 2e-3 && (ratios_a[1] - ratios_b[1]).abs() < 2e-3, "pixel {i}: hue/sat changed {b:?} -> {a:?}");
            }
        }
    }

    fn textured_colour_document(params: Params) -> Document {
        let mut doc = Document::with_background("t", Size::new(96, 64), ColorMode::Rgb, SampleType::F32, Color::rgba(0.7, 0.6, 0.5, 1.0));
        let rect = doc.bounds();
        let fmt = doc.pixel_format();
        let ch = fmt.channels();
        let mut data = Vec::with_capacity((rect.width() * rect.height()) as usize * ch);
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                let r = 0.25 + 0.5 * (x as f32 / 96.0) + ((x * 7 + y * 13) % 5) as f32 * 0.01;
                let g = 0.3 + 0.3 * (y as f32 / 64.0) + ((x * 3 + y * 5) % 4) as f32 * 0.01;
                let b = 0.6 - 0.2 * (x as f32 / 96.0);
                let a = if (x + y) % 29 == 0 { 0.0 } else { 1.0 };
                let px = [r.clamp(0.0, 0.95), g.clamp(0.0, 0.95), b.clamp(0.0, 0.95), a];
                data.extend_from_slice(&px[..ch]);
            }
        }
        doc.layers[0].surface_mut().expect("background surface").write_region(rect, &data);
        doc.layers.push(Layer::new("details", LayerContent::Adjustment(Adjustment::Details {
            sharpness: params.sharpness,
            clarity: params.clarity,
            dehaze: params.dehaze,
            structure: params.structure,
            center: params.center,
            emboss: params.emboss,
        })));
        doc
    }

    fn expected_source(doc: &Document) -> Buffer {
        let mut below = doc.clone();
        below.layers.truncate(1);
        crate::render(&below, doc.bounds())
    }

    fn max_diff(a: &Buffer, b: &Buffer) -> f32 {
        a.px.iter().zip(&b.px).flat_map(|(x, y)| (0..4).map(move |c| (x[c] - y[c]).abs())).fold(0.0, f32::max)
    }

    #[test]
    fn shared_field_matches_the_whole_canvas_reference_and_can_reuse_params() {
        let params = Params { sharpness: 45.0, clarity: 35.0, dehaze: -25.0, structure: 30.0, center: 60.0, emboss: 0.0 };
        let doc = textured_colour_document(params);
        let mut expected = expected_source(&doc);
        apply(&mut expected, &params);
        let actual = crate::render(&doc, doc.bounds());
        assert!(max_diff(&actual, &expected) < 1e-5, "field path differs by {}", max_diff(&actual, &expected));

        let source = expected_source(&doc);
        let field = build_field(&source, doc.bounds(), doc.bounds());
        for p in [
            Params { sharpness: 80.0, clarity: 10.0, dehaze: 0.0, structure: 20.0, center: -40.0, emboss: 0.0 },
            Params { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 0.0 },
            Params { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 90.0 },
            Params { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: -70.0 },
            Params { sharpness: 40.0, clarity: 25.0, dehaze: 10.0, structure: 15.0, center: 30.0, emboss: 60.0 },
            Params { sharpness: 40.0, clarity: 25.0, dehaze: 10.0, structure: 15.0, center: 30.0, emboss: -60.0 },
        ] {
            let mut via_field = source.clone();
            field.apply(&mut via_field, &p);
            let mut direct = source.clone();
            apply(&mut direct, &p);
            assert!(max_diff(&via_field, &direct) < 1e-5, "reused field differs by {}", max_diff(&via_field, &direct));
        }
    }

    #[test]
    fn render_is_independent_of_tiles_and_subrects() {
        let params = Params { sharpness: 30.0, clarity: 20.0, dehaze: 0.0, structure: 15.0, center: 25.0, emboss: 55.0 };
        let doc = textured_colour_document(params);
        let full = crate::render(&doc, doc.bounds());
        for tile in [1, 7, 32, 64] {
            let tiled = crate::render_tiled(&doc, doc.bounds(), tile);
            assert!(max_diff(&full, &tiled) < 1e-5, "tile {tile}: {}", max_diff(&full, &tiled));
        }
        let sub = Rect::new(10, 5, 70, 50);
        let part = crate::render_tiled(&doc, sub, 16);
        for y in sub.y0..sub.y1 {
            for x in sub.x0..sub.x1 {
                let a = full.get(x, y);
                let b = part.get(x, y);
                assert!((0..4).all(|c| (a[c] - b[c]).abs() < 1e-5), "({x},{y}): {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn apply_from_source_matches_full_canvas_on_a_subrect() {
        for emboss in [0.0, 65.0, -45.0] {
        let params = Params { sharpness: 60.0, clarity: 40.0, dehaze: 25.0, structure: 35.0, center: 45.0, emboss };
        let doc = textured_colour_document(params);
        let mut full = expected_source(&doc);
        apply(&mut full, &params);
        let source = expected_source(&doc);
        let sub = Rect::new(20, 13, 70, 51);
        let mut cropped = Buffer { rect: sub, px: Vec::with_capacity((sub.width() * sub.height()) as usize) };
        for y in sub.y0..sub.y1 {
            for x in sub.x0..sub.x1 {
                cropped.px.push(source.get(x, y));
            }
        }
        apply_from_source(&source, &mut cropped, &params, doc.bounds());
        for y in sub.y0..sub.y1 {
            for x in sub.x0..sub.x1 {
                let a = cropped.get(x, y);
                let b = full.get(x, y);
                assert!((0..4).all(|c| (a[c] - b[c]).abs() < 1e-5), "({x},{y}): {a:?} vs {b:?}");
            }
        }
        }
    }

    /// 浮雕: height is the micro-blurred luma, normals come from its gradient, and light shines
    /// from the top down. A raised horizontal band has its upper slope lit and its lower slope
    /// shaded; negative emboss flips it; flat areas stay untouched and hue/alpha survive.
    #[test]
    fn emboss_lights_top_slopes_and_shades_bottom_slopes() {
        let rect = Rect::new(0, 0, 48, 48);
        let mut buf = Buffer::transparent(rect);
        let shade = |v: f32| [0.9 * v, 0.7 * v, 0.4 * v, 1.0];
        for y in 0..48 {
            for x in 0..48 {
                let t = if (16..32).contains(&y) { 0.85 } else { 0.35 };
                // Chromatic base so the colour-preserving gain is testable.
                buf.px[(y * 48 + x) as usize] = shade(t);
            }
        }
        let pos = Params { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 100.0 };
        let neg = Params { emboss: -100.0, ..pos };
        let mut up = buf.clone();
        let mut down = buf.clone();
        apply(&mut up, &pos);
        apply(&mut down, &neg);
        let luma_of = |p: [f32; 4]| luma([p[0], p[1], p[2]]);
        let at = |x: usize, y: usize| y * 48 + x;
        // The upper slope faces the top light; the lower slope faces away from it.
        let top_slope = at(24, 15);
        let bottom_slope = at(24, 33);
        assert!(luma_of(up.px[top_slope]) > luma_of(buf.px[top_slope]) + 0.01, "top slope is lit by raised emboss");
        assert!(luma_of(down.px[top_slope]) < luma_of(buf.px[top_slope]) - 0.01, "engraved darkens the top slope");
        assert!(luma_of(up.px[bottom_slope]) < luma_of(buf.px[bottom_slope]) - 0.01, "bottom slope is shaded by raised emboss");
        assert!(luma_of(down.px[bottom_slope]) > luma_of(buf.px[bottom_slope]) + 0.01, "engraved lights the bottom slope");
        let flat = at(4, 4);
        for out in [&up, &down] {
            for c in 0..4 {
                assert!((out.px[flat][c] - buf.px[flat][c]).abs() < 1e-5, "flat pixel changed");
            }
            for i in 0..buf.px.len() {
                assert_eq!(out.px[i][3], buf.px[i][3], "alpha changed at {i}");
            }
        }
        let base = buf.px[top_slope];
        let ratios = |p: [f32; 4]| [p[0] / p[1], p[2] / p[1]];
        let (a, b) = (ratios(up.px[top_slope]), ratios(base));
        assert!((a[0] - b[0]).abs() < 2e-3 && (a[1] - b[1]).abs() < 2e-3, "hue/saturation changed");
    }

    /// The 8-bit fast path must match the float path (scalar and SIMD rows, uniform and textured).
    #[test]
    fn apply_u8_matches_the_float_path_with_emboss() {
        use super::super::quantized::{U8Region, apply_u8};
        let (w, h) = (40usize, 24usize);
        let mut data = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                let t = if x + y < 32 { 220.0 } else { 60.0 } + ((x * 7 + y * 5) % 23) as f32;
                data[i] = t.clamp(0.0, 255.0) as u8;
                data[i + 1] = (t * 0.5).clamp(0.0, 255.0) as u8;
                data[i + 2] = (255.0 - t * 0.8).clamp(0.0, 255.0) as u8;
                data[i + 3] = 255;
            }
        }
        for (sharpness, emboss, center) in [(0.0, 80.0, 0.0), (45.0, -70.0, 0.0), (0.0, 60.0, 35.0), (45.0, 0.0, 0.0)] {
            let p = Params { sharpness, clarity: 20.0, dehaze: 5.0, structure: 10.0, center, emboss };
            let mut float_doc = Document::with_background("u8", Size::new(w as u32, h as u32), ColorMode::Rgb, SampleType::F32, Color::rgba(0.0, 0.0, 0.0, 1.0));
            let rect = float_doc.bounds();
            let mut fpx = Vec::with_capacity(w * h);
            let mut flat = Vec::with_capacity(w * h * 4);
            for px in data.chunks_exact(4) {
                let c = [px[0] as f32 / 255.0, px[1] as f32 / 255.0, px[2] as f32 / 255.0, 1.0];
                fpx.push(c);
                flat.extend_from_slice(&c);
            }
            float_doc.layers[0].surface_mut().expect("surface").write_region(rect, &flat);
            let mut expected = Buffer { rect, px: fpx };
            apply(&mut expected, &p);
            let mut reg = U8Region { data: &mut data.clone(), stride: w, bpp: 4, x0: 0, y0: 0, w, h, doc_x: 0, doc_y: 0 };
            let adj = Adjustment::Details { sharpness: p.sharpness, clarity: p.clarity, dehaze: p.dehaze, structure: p.structure, center: p.center, emboss: p.emboss };
            assert!(apply_u8(&adj, &mut reg, super::super::Transfer::Srgb, None, ColorMode::Rgb));
            for (i, px) in reg.data.chunks_exact(4).enumerate() {
                for c in 0..3 {
                    let want = (expected.px[i][c].clamp(0.0, 1.0) * 255.0).round();
                    assert!((px[c] as f32 - want).abs() <= 1.0, "params {p:?} pixel {i} ch {c}: got {} want {want}", px[c]);
                }
            }
        }
    }
}
