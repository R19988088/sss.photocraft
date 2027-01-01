//! Mixer Brush: a reservoir of loaded paint plus a pickup well that mixes in canvas colour.
//!
//! Model (behavioural, our own): each dab samples the canvas colour under its footprint. The pickup
//! colour `P` moves towards it by `wet`. The deposited colour mixes the reservoir `R` (weight
//! `amount × (1 − mix·wet)`) with the pickup (weight `mix·wet`); it lands at `flow` times the total
//! weight. The reservoir amount drains per dab unless `load` is 100 %, so low Load strokes dry out.
//! A dry brush (`wet = 0`) paints only reservoir colour; an empty, wet brush smears canvas colour.

use std::sync::Arc;

use photocraft_raster::{Surface, from_rgba, from_rgba_into, to_rgba};
use serde::{Deserialize, Serialize};

use photocraft_color::PixelFormat;
use photocraft_geom::{Rect, TILE_SIZE};

use crate::Stroke;
use crate::retouch::{Footprint, Region, alpha_index, apply_dab_stroke, over_native};
use rayon::prelude::*;

/// Fraction of the way the pickup colour moves towards the canvas colour per dab at 100 % Wet.
pub const PICKUP_RATE: f32 = 0.25;

/// Mixer Brush options (all 0..1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MixerSettings {
    pub wet: f32,
    pub load: f32,
    pub mix: f32,
    pub flow: f32,
    /// Pick up colour from all visible layers instead of the target layer only.
    pub sample_all_layers: bool,
}

impl Default for MixerSettings {
    fn default() -> Self {
        Self { wet: 0.5, load: 0.5, mix: 0.5, flow: 1.0, sample_all_layers: false }
    }
}

/// Paint carried between strokes (session tool state).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MixerState {
    /// Loaded paint (straight RGBA), None = clean/unloaded.
    pub reservoir: Option<[f32; 4]>,
    /// Remaining reservoir amount 0..1.
    pub amount: f32,
    /// Colour picked up from the canvas (straight RGBA), None = clean.
    pub pickup: Option<[f32; 4]>,
}

impl MixerState {
    /// Load the reservoir with a colour (full).
    pub fn load(&mut self, color: [f32; 4]) {
        self.reservoir = Some(color);
        self.amount = 1.0;
    }
    /// Clean the brush (drop the picked-up colour).
    pub fn clean(&mut self) {
        self.pickup = None;
    }
}

/// Paint a Mixer Brush stroke. `sample` is the surface colour is picked up from (the layer itself
/// when None; a flattened composite for Sample All Layers). Returns the damaged rectangle.
pub fn apply_mixer_stroke(
    target: &mut Surface,
    sample: Option<&Surface>,
    stroke: &Stroke,
    m: &MixerSettings,
    state: &mut MixerState,
    selection: Option<&Surface>,
    lock_transparency: bool,
) -> Rect {
    let fmt = target.format();
    let mut st = stroke.clone();
    st.brush.opacity = 1.0;
    apply_dab_stroke(target, &st, selection, lock_transparency, 0, |work, fp| {
        apply_mixer_dab(work, fp, &fmt, sample, m, state, lock_transparency);
    })
}

/// Number of native channels a mixer dab works in (RGBA, CMYKA, GrayA…; all fit in 8).
const MAX_CH: usize = 8;

/// Finish one dab after its canvas samples were accumulated: update the pickup well and reservoir,
/// and return the native deposited colour and its coverage multiplier.
fn finish_mixer_dab(
    fmt: &PixelFormat,
    fp: &crate::retouch::Footprint,
    m: &MixerSettings,
    state: &mut MixerState,
    acc: &[f32; MAX_CH],
    wsum: f32,
    asum: f32,
) -> Option<([f32; MAX_CH], f32)> {
    let n = fmt.channels();
    let a = alpha_index(fmt);
    let nc = fmt.mode.color_channels();
    let native = |c: [f32; 4]| {
        let mut v = from_rgba(fmt, c);
        if let Some(ai) = a {
            v[ai] = 1.0;
        }
        v
    };
    let res = state.reservoir.map(native);
    let mut amount = if res.is_some() { state.amount.clamp(0.0, 1.0) } else { 0.0 };
    let mut pickup: Option<Vec<f32>> = state.pickup.map(native);
    let (wet, mix, flow, load) = (m.wet.clamp(0.0, 1.0), m.mix.clamp(0.0, 1.0), m.flow.clamp(0.0, 1.0), m.load.clamp(0.0, 1.0));
    // Transfer › Wetness / Mix Jitter scale the settings per dab.
    let (wet, mix) = (wet * fp.dab.wet.clamp(0.0, 1.0), mix * fp.dab.mix.clamp(0.0, 1.0));
    if asum > 1e-6 && wet > 0.0 {
        let ca = asum / wsum.max(1e-6);
        let canvas: Vec<f32> = (0..n).map(|c| if c < nc { acc[c] / asum } else { 1.0 }).collect();
        pickup = Some(match pickup.take() {
            None => canvas,
            Some(p) => p.iter().zip(&canvas).map(|(p, c)| p + (c - p) * PICKUP_RATE * wet * ca).collect(),
        });
    }
    let wr = if res.is_some() { amount * (1.0 - mix * wet) } else { 0.0 };
    let wp = if pickup.is_some() { mix * wet } else { 0.0 };
    let total = wr + wp;
    let mut paint = [0.0f32; MAX_CH];
    if total > 1e-6 {
        for c in 0..n {
            let rv = res.as_ref().map_or(0.0, |v| v[c]);
            let pv = pickup.as_ref().map_or(0.0, |v| v[c]);
            paint[c] = (rv * wr + pv * wp) / total;
        }
    }
    amount *= 1.0 - 0.08 * (1.0 - load);
    state.amount = amount;
    state.pickup = pickup.map(|p| to_rgba(fmt, &p));
    (total > 1e-6).then_some((paint, total.min(1.0) * flow))
}

/// Mix one dab into the working pixels `work`, carrying `state` from dab to dab: the per-dab half
/// of [`apply_mixer_stroke`], shared with live previews that run the dabs as they come.
pub fn apply_mixer_dab(
    work: &mut Region,
    fp: &Footprint,
    fmt: &PixelFormat,
    sample: Option<&Surface>,
    m: &MixerSettings,
    state: &mut MixerState,
    lock_transparency: bool,
) {
    let n = fmt.channels();
    if n > MAX_CH {
        return;
    }
    let a = alpha_index(fmt);
    let nc = fmt.mode.color_channels();
    let mut acc = [0.0f32; MAX_CH];
    let (mut wsum, mut asum) = (0.0f32, 0.0f32);
    let r = fp.rect.intersect(&work.rect);
    if r.is_empty() {
        return;
    }
    let (ww, fpw, work_ch) = (work.width() as usize, fp.rect.width() as usize, work.ch);
    let (wx0, wy0) = (work.rect.x0, work.rect.y0);
    let sample_same = sample.is_some_and(|s| s.format() == *fmt);
    // Sample the canvas under the dab without per-pixel allocations.
    for y in r.y0..r.y1 {
        let cov_row = &fp.cov[(y - fp.rect.y0) as usize * fpw..];
        let work_row = &work.data[((y - wy0) as usize * ww) * work_ch..];
        for x in r.x0..r.x1 {
            let w = cov_row[(x - fp.rect.x0) as usize];
            if w <= 0.0 {
                continue;
            }
            let mut tmp = [0.0f32; MAX_CH];
            let px: &[f32] = match sample {
                Some(s) => {
                    if sample_same {
                        s.read_pixel(x, y, &mut tmp[..n]);
                    } else {
                        from_rgba_into(fmt, s.rgba(x, y), &mut tmp[..n]);
                    }
                    &tmp[..n]
                }
                None => {
                    let base = ((x - wx0) as usize) * work_ch;
                    &work_row[base..base + work_ch]
                }
            };
            let al = a.map_or(1.0, |ai| px[ai]);
            for c in 0..nc {
                acc[c] += px[c] * w * al;
            }
            wsum += w;
            asum += w * al;
        }
    }
    if let Some((paint, dep)) = finish_mixer_dab(fmt, fp, m, state, &acc, wsum, asum) {
        for y in r.y0..r.y1 {
            let cov_row = &fp.cov[(y - fp.rect.y0) as usize * fpw..];
            let work_row = &mut work.data[((y - wy0) as usize * ww) * work_ch..];
            for x in r.x0..r.x1 {
                let k = cov_row[(x - fp.rect.x0) as usize] * dep;
                if k > 0.0 {
                    let base = ((x - wx0) as usize) * work_ch;
                    over_native(fmt, &mut work_row[base..base + work_ch], &paint[..n], k, lock_transparency);
                }
            }
        }
    }
}

/// SIMD accumulation of the mixer's sample pass (no sample surface): sums premultiplied colour
/// and coverage/alpha weights over one tile intersection.
struct MixerSampleTile<'a> {
    bytes: &'a [u32],
    cov: &'a [f32],
    fp_rect: Rect,
    fpw: usize,
    tr: Rect,
    tx0: i32,
    ty0: i32,
    tw: usize,
}

impl pulp::WithSimd for MixerSampleTile<'_> {
    type Output = ([f32; 3], f32, f32);

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) -> Self::Output {
        let lanes = S::F32_LANES;
        let inv255 = simd.splat_f32s(1.0 / 255.0);
        let magic_bits = simd.splat_u32s(0x4B00_0000);
        let magic = simd.transmute_f32s_u32s(magic_bits);
        let mask_byte = simd.splat_u32s(0xFF);
        let sh8 = simd.splat_u32s(8);
        let sh16 = simd.splat_u32s(16);
        let zero = simd.splat_f32s(0.0);
        let (mut a0v, mut a1v, mut a2v) = (zero, zero, zero);
        let (mut wsv, mut asv) = (zero, zero);
        let (mut sa0, mut sa1, mut sa2, mut sw, mut sa) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let tw = self.tw;
        for y in self.tr.y0..self.tr.y1 {
            let cov_off = (y - self.fp_rect.y0) as usize * self.fpw + (self.tr.x0 - self.fp_rect.x0) as usize;
            let cov = &self.cov[cov_off..cov_off + tw];
            let pix_off = ((y - self.ty0) * TILE_SIZE + (self.tr.x0 - self.tx0)) as usize;
            let px = &self.bytes[pix_off..pix_off + tw];
            let mut x = 0;
            while x + lanes <= tw {
                let pv = S::as_simd_u32s(&px[x..x + lanes]).0[0];
                let to_f = |b: S::u32s| {
                    simd.mul_f32s(simd.sub_f32s(simd.transmute_f32s_u32s(simd.or_u32s(b, magic_bits)), magic), inv255)
                };
                let r = to_f(simd.and_u32s(pv, mask_byte));
                let g = to_f(simd.and_u32s(simd.wrapping_dyn_shr_u32s(pv, sh8), mask_byte));
                let b = to_f(simd.and_u32s(simd.wrapping_dyn_shr_u32s(pv, sh16), mask_byte));
                let a = to_f(simd.and_u32s(simd.wrapping_dyn_shr_u32s(pv, simd.splat_u32s(24)), mask_byte));
                let w = S::as_simd_f32s(&cov[x..x + lanes]).0[0];
                let m = simd.mul_f32s(w, a);
                a0v = simd.add_f32s(a0v, simd.mul_f32s(r, m));
                a1v = simd.add_f32s(a1v, simd.mul_f32s(g, m));
                a2v = simd.add_f32s(a2v, simd.mul_f32s(b, m));
                wsv = simd.add_f32s(wsv, w);
                asv = simd.add_f32s(asv, m);
                x += lanes;
            }
            for i in x..tw {
                let p = px[i].to_le_bytes();
                let w = cov[i];
                let al = p[3] as f32 * (1.0 / 255.0);
                let m = w * al;
                sa0 += p[0] as f32 * (1.0 / 255.0) * m;
                sa1 += p[1] as f32 * (1.0 / 255.0) * m;
                sa2 += p[2] as f32 * (1.0 / 255.0) * m;
                sw += w;
                sa += m;
            }
        }
        let mut ta0 = [0.0f32; 16];
        let mut ta1 = [0.0f32; 16];
        let mut ta2 = [0.0f32; 16];
        let mut tws = [0.0f32; 16];
        let mut tas = [0.0f32; 16];
        S::as_mut_simd_f32s(&mut ta0[..lanes]).0[0] = a0v;
        S::as_mut_simd_f32s(&mut ta1[..lanes]).0[0] = a1v;
        S::as_mut_simd_f32s(&mut ta2[..lanes]).0[0] = a2v;
        S::as_mut_simd_f32s(&mut tws[..lanes]).0[0] = wsv;
        S::as_mut_simd_f32s(&mut tas[..lanes]).0[0] = asv;
        let mut out = [0.0f32; 3];
        for k in 0..lanes {
            out[0] += ta0[k];
            out[1] += ta1[k];
            out[2] += ta2[k];
            sw += tws[k];
            sa += tas[k];
        }
        out[0] += sa0;
        out[1] += sa1;
        out[2] += sa2;
        (out, sw, sa)
    }
}

/// SIMD deposit of one tile on an opaque RGBA8 canvas: the scalar opaque fast path without
/// division, using the same arithmetic order and `2^23 + n` float tricks for byte conversion.
struct MixerDepositTile<'a> {
    dp: &'a mut [u32],
    cov: &'a [f32],
    fp_rect: Rect,
    fpw: usize,
    tr: Rect,
    tx0: i32,
    ty0: i32,
    tw: usize,
    paint: [f32; 3],
    dep: f32,
}

impl pulp::WithSimd for MixerDepositTile<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        let lanes = S::F32_LANES;
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let v255 = simd.splat_f32s(255.0);
        let inv255 = simd.splat_f32s(1.0 / 255.0);
        let dep = simd.splat_f32s(self.dep);
        let magic_bits = simd.splat_u32s(0x4B00_0000);
        let magic = simd.transmute_f32s_u32s(magic_bits);
        let mask_byte = simd.splat_u32s(0xFF);
        let sh8 = simd.splat_u32s(8);
        let sh16 = simd.splat_u32s(16);
        let p0 = simd.splat_f32s(self.paint[0]);
        let p1 = simd.splat_f32s(self.paint[1]);
        let p2 = simd.splat_f32s(self.paint[2]);
        let to_f = |b: S::u32s| {
            simd.mul_f32s(simd.sub_f32s(simd.transmute_f32s_u32s(simd.or_u32s(b, magic_bits)), magic), inv255)
        };
        let quant = |v: S::f32s| {
            let cl = simd.max_f32s(simd.min_f32s(v, one), zero);
            let qf = simd.add_f32s(simd.mul_f32s(cl, v255), simd.splat_f32s(0.5));
            simd.and_u32s(simd.transmute_u32s_f32s(qf), mask_byte)
        };
        let tw = self.tw;
        for y in self.tr.y0..self.tr.y1 {
            let cov_off = (y - self.fp_rect.y0) as usize * self.fpw + (self.tr.x0 - self.fp_rect.x0) as usize;
            let cov_row = &self.cov[cov_off..cov_off + tw];
            let pix_off = ((y - self.ty0) * TILE_SIZE + (self.tr.x0 - self.tx0)) as usize;
            let row = &mut self.dp[pix_off..pix_off + tw];
            let mut x = 0;
            while x + lanes <= tw {
                let pv = S::as_simd_u32s(&row[x..x + lanes]).0[0];
                let cov = S::as_simd_f32s(&cov_row[x..x + lanes]).0[0];
                let k = simd.mul_f32s(cov, dep);
                let kpos = simd.greater_than_f32s(k, zero);
                let invk = simd.sub_f32s(one, k);
                let pr = simd.mul_f32s(to_f(simd.and_u32s(pv, mask_byte)), invk);
                let pg = simd.mul_f32s(to_f(simd.and_u32s(simd.wrapping_dyn_shr_u32s(pv, sh8), mask_byte)), invk);
                let pb = simd.mul_f32s(to_f(simd.and_u32s(simd.wrapping_dyn_shr_u32s(pv, sh16), mask_byte)), invk);
                let r = simd.add_f32s(simd.mul_f32s(p0, k), pr);
                let g = simd.add_f32s(simd.mul_f32s(p1, k), pg);
                let b = simd.add_f32s(simd.mul_f32s(p2, k), pb);
                let qr = quant(r);
                let qg = simd.wrapping_dyn_shl_u32s(quant(g), sh8);
                let qb = simd.wrapping_dyn_shl_u32s(quant(b), sh16);
                let out = simd.or_u32s(simd.or_u32s(qr, qg), simd.or_u32s(qb, simd.splat_u32s(0xFF00_0000)));
                let res = simd.select_u32s(kpos, out, pv);
                S::as_mut_simd_u32s(&mut row[x..x + lanes]).0[0] = res;
                x += lanes;
            }
            for i in x..tw {
                let k = cov_row[i] * self.dep;
                if k <= 0.0 {
                    continue;
                }
                let p = row[i].to_le_bytes();
                let invk = 1.0 - k;
                let q = |c: f32, v: u8| ((c * k + v as f32 * (1.0 / 255.0) * invk).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                let r = q(self.paint[0], p[0]);
                let g = q(self.paint[1], p[1]);
                let b = q(self.paint[2], p[2]);
                row[i] = u32::from_le_bytes([r, g, b, 255]);
            }
        }
    }
}

/// [`apply_mixer_dab`] straight on an RGBA8 surface: samples and deposits tile by tile without
/// copying the whole footprint through a dense `Region` (a 2000 px tip covers 4 M pixels).
pub fn apply_mixer_dab_surface(
    surf: &mut Surface,
    fp: &Footprint,
    fmt: &PixelFormat,
    sample: Option<&Surface>,
    m: &MixerSettings,
    state: &mut MixerState,
    lock_transparency: bool,
) -> bool {
    let n = fmt.channels();
    if n != 4 || surf.format() != *fmt || !matches!((fmt.mode, fmt.sample, fmt.alpha), (photocraft_color::ColorMode::Rgb, photocraft_color::SampleType::U8, true)) {
        return false;
    }
    let r = fp.rect;
    if r.is_empty() {
        return true;
    }
    let mut tiles = surf.take_tiles(r);
    let fpw = r.width() as usize;
    const INV255: f32 = 1.0 / 255.0;
    // Sample All Layers reads the pre-stroke composite tile by tile (same tile coordinates) instead
    // of a per-pixel surface lookup; RGBA8 and RGBA32F are the live and flattened-composite formats.
    let sample_kind = sample.map(|s| {
        let f = s.format();
        if !matches!(f.mode, photocraft_color::ColorMode::Rgb) || !f.alpha {
            0
        } else if matches!(f.sample, photocraft_color::SampleType::U8) {
            1
        } else if matches!(f.sample, photocraft_color::SampleType::F32) {
            2
        } else {
            0
        }
    });
    let sample_default = sample.map(|s| to_rgba(&s.format(), &s.default_pixel()));
    let part = |(tc, tile): &(photocraft_geom::TileCoord, Arc<photocraft_raster::Tile>)| {
        let tr = tc.rect().intersect(&r);
        let bytes = tile.bytes();
        let mut a0 = 0.0f32;
        let mut a1 = 0.0f32;
        let mut a2 = 0.0f32;
        let (mut wsum, mut asum) = (0.0f32, 0.0f32);
        let tw = tr.width() as usize;
        if sample.is_none() {
            if let Ok(bu) = bytemuck::try_cast_slice::<u8, u32>(&bytes[..]) {
                let (o, w, s) = pulp::Arch::new().dispatch(MixerSampleTile {
                    bytes: bu,
                    cov: &fp.cov,
                    fp_rect: r,
                    fpw,
                    tr,
                    tx0: tc.tx * TILE_SIZE,
                    ty0: tc.ty * TILE_SIZE,
                    tw,
                });
                let mut acc = [0.0f32; MAX_CH];
                acc[0] = o[0];
                acc[1] = o[1];
                acc[2] = o[2];
                return (acc, w, s);
            }
            for y in tr.y0..tr.y1 {
                let tile_row = (y - tc.ty * TILE_SIZE) as usize * TILE_SIZE as usize;
                let cov = &fp.cov[((y - r.y0) as usize * fpw + (tr.x0 - r.x0) as usize)..][..tw];
                let off = (tile_row + (tr.x0 - tc.tx * TILE_SIZE) as usize) * 4;
                for (cov_w, px) in cov.iter().zip(bytes[off..off + tw * 4].chunks_exact(4)) {
                    let w = *cov_w;
                    let al = px[3] as f32 * INV255;
                    let m = w * al;
                    a0 += px[0] as f32 * INV255 * m;
                    a1 += px[1] as f32 * INV255 * m;
                    a2 += px[2] as f32 * INV255 * m;
                    wsum += w;
                    asum += m;
                }
            }
        } else if sample_kind == Some(1) {
            // Sample All Layers with an RGBA8 composite: the sample tile has the same layout as
            // the working tile, so the same SIMD accumulator reads it directly.
            let sample_tile = sample.unwrap().tile(*tc);
            if let Some(st) = sample_tile
                && let Ok(bu) = bytemuck::try_cast_slice::<u8, u32>(&st.bytes()[..])
            {
                let (o, w, s) = pulp::Arch::new().dispatch(MixerSampleTile {
                    bytes: bu,
                    cov: &fp.cov,
                    fp_rect: r,
                    fpw,
                    tr,
                    tx0: tc.tx * TILE_SIZE,
                    ty0: tc.ty * TILE_SIZE,
                    tw,
                });
                let mut acc = [0.0f32; MAX_CH];
                acc[0] = o[0];
                acc[1] = o[1];
                acc[2] = o[2];
                return (acc, w, s);
            }
            let sbytes = sample_tile.as_ref().map(|t| t.bytes());
            for y in tr.y0..tr.y1 {
                let tile_row = (y - tc.ty * TILE_SIZE) as usize * TILE_SIZE as usize;
                let cov = &fp.cov[((y - r.y0) as usize * fpw + (tr.x0 - r.x0) as usize)..][..tw];
                let mut pi = tile_row + (tr.x0 - tc.tx * TILE_SIZE) as usize;
                for cov_w in cov {
                    let w = *cov_w;
                    if w > 0.0 {
                        let px = match (sample_kind, sbytes.as_deref()) {
                            (Some(1), Some(b)) => {
                                let i = pi * 4;
                                [b[i] as f32 * INV255, b[i + 1] as f32 * INV255, b[i + 2] as f32 * INV255, b[i + 3] as f32 * INV255]
                            }
                            (Some(2), Some(b)) => {
                                let i = pi * 16;
                                let f = |o: usize| f32::from_ne_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
                                [f(i), f(i + 4), f(i + 8), f(i + 12)]
                            }
                            (Some(1 | 2), None) => sample_default.unwrap_or([0.0; 4]),
                            _ => sample.unwrap().rgba(tc.tx * TILE_SIZE + (pi - tile_row) as i32, y),
                        };
                        let al = px[3];
                        let m = w * al;
                        a0 += px[0] * m;
                        a1 += px[1] * m;
                        a2 += px[2] * m;
                        wsum += w;
                        asum += m;
                    }
                    pi += 1;
                }
            }
        } else {
            let sample = sample.unwrap();
            let sample_tile = sample_kind.filter(|k| *k != 0).and_then(|_| sample.tile(*tc));
            let sbytes = sample_tile.map(|t| t.bytes());
            for y in tr.y0..tr.y1 {
                let tile_row = (y - tc.ty * TILE_SIZE) as usize * TILE_SIZE as usize;
                let cov = &fp.cov[((y - r.y0) as usize * fpw + (tr.x0 - r.x0) as usize)..][..tw];
                let mut pi = tile_row + (tr.x0 - tc.tx * TILE_SIZE) as usize;
                for cov_w in cov {
                    let w = *cov_w;
                    if w > 0.0 {
                        let px = match (sample_kind, sbytes.as_deref()) {
                            (Some(1), Some(b)) => {
                                let i = pi * 4;
                                [b[i] as f32 * INV255, b[i + 1] as f32 * INV255, b[i + 2] as f32 * INV255, b[i + 3] as f32 * INV255]
                            }
                            (Some(2), Some(b)) => {
                                let i = pi * 16;
                                let f = |o: usize| f32::from_ne_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
                                [f(i), f(i + 4), f(i + 8), f(i + 12)]
                            }
                            (Some(1 | 2), None) => sample_default.unwrap_or([0.0; 4]),
                            _ => sample.rgba(tc.tx * TILE_SIZE + (pi - tile_row) as i32, y),
                        };
                        let al = px[3];
                        let m = w * al;
                        a0 += px[0] * m;
                        a1 += px[1] * m;
                        a2 += px[2] * m;
                        wsum += w;
                        asum += m;
                    }
                    pi += 1;
                }
            }
        }
        let mut acc = [0.0f32; MAX_CH];
        acc[0] = a0;
        acc[1] = a1;
        acc[2] = a2;
        (acc, wsum, asum)
    };
    let parts: Vec<_> = if tiles.len() > 1 { tiles.par_iter().map(part).collect() } else { tiles.iter().map(part).collect() };
    let mut acc = [0.0f32; MAX_CH];
    let (mut wsum, mut asum) = (0.0f32, 0.0f32);
    for (a, w, s) in parts {
        for c in 0..4 {
            acc[c] += a[c];
        }
        wsum += w;
        asum += s;
    }
    if let Some((paint, dep)) = finish_mixer_dab(fmt, fp, m, state, &acc, wsum, asum) {
        let (p0, p1, p2) = (paint[0], paint[1], paint[2]);
        let deposit = |(tc, tile): &mut (photocraft_geom::TileCoord, Arc<photocraft_raster::Tile>)| {
            let tr = tc.rect().intersect(&r);
            let t = Arc::make_mut(tile);
            let mut bytes = t.bytes_mut();
            let tw = tr.width() as usize;
            // The SIMD deposit assumes every pixel in the tile is opaque; a transparent canvas
            // keeps the exact scalar over path.
            let all_opaque = !lock_transparency && bytes.chunks_exact(4).all(|p| p[3] == 255);
            if all_opaque
                && let Ok(bu) = bytemuck::try_cast_slice_mut::<u8, u32>(&mut bytes[..])
            {
                pulp::Arch::new().dispatch(MixerDepositTile {
                    dp: bu,
                    cov: &fp.cov,
                    fp_rect: r,
                    fpw,
                    tr,
                    tx0: tc.tx * TILE_SIZE,
                    ty0: tc.ty * TILE_SIZE,
                    tw,
                    paint: [p0, p1, p2],
                    dep,
                });
                return;
            }
            for y in tr.y0..tr.y1 {
                let tile_row = (y - tc.ty * TILE_SIZE) as usize * TILE_SIZE as usize;
                let cov = &fp.cov[((y - r.y0) as usize * fpw + (tr.x0 - r.x0) as usize)..][..tw];
                let off = (tile_row + (tr.x0 - tc.tx * TILE_SIZE) as usize) * 4;
                for (cov_w, px) in cov.iter().zip(bytes[off..off + tw * 4].chunks_exact_mut(4)) {
                    let k = *cov_w * dep;
                    if k <= 0.0 {
                        continue;
                    }
                    if px[3] == 255 && !lock_transparency {
                        // Opaque canvas, opaque source: lerp toward the mixed colour, no division.
                        let invk = 1.0 - k;
                        px[0] = ((p0 * k + px[0] as f32 * INV255 * invk).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                        px[1] = ((p1 * k + px[1] as f32 * INV255 * invk).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                        px[2] = ((p2 * k + px[2] as f32 * INV255 * invk).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                        continue;
                    }
                    let (d0, d1, d2, da) = (px[0] as f32 * INV255, px[1] as f32 * INV255, px[2] as f32 * INV255, px[3] as f32 * INV255);
                    // over_native for RGBA8: the mixer's source alpha is 1, so sa = k.
                    let oa = k + da * (1.0 - k);
                    let inv = 1.0 / oa;
                    let back = da * (1.0 - k);
                    px[0] = (((p0 * k + d0 * back) * inv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    px[1] = (((p1 * k + d1 * back) * inv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    px[2] = (((p2 * k + d2 * back) * inv).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    if !lock_transparency {
                        px[3] = ((oa.clamp(0.0, 1.0)) * 255.0 + 0.5) as u8;
                    }
                }
            }
        };
        if tiles.len() > 1 {
            tiles.par_iter_mut().for_each(deposit);
        } else {
            tiles.iter_mut().for_each(deposit);
        }
    }
    surf.put_tiles(tiles);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BrushSettings, StrokePoint};
    use photocraft_color::PixelFormat;

    fn stroke(y: f64) -> Stroke {
        Stroke {
            brush: BrushSettings { size: 8.0, hardness: 1.0, spacing: 0.25, pressure_size: false, ..Default::default() },
            points: vec![StrokePoint::new(4.0, y, 1.0), StrokePoint::new(196.0, y, 1.0)],
        }
    }

    #[test]
    fn low_load_runs_dry_and_full_load_does_not() {
        for (load, expect_dry) in [(0.0, true), (1.0, false)] {
            let mut s = Surface::new(PixelFormat::RGBA8);
            let mut st = MixerState::default();
            st.load([1.0, 0.0, 0.0, 1.0]);
            apply_mixer_stroke(&mut s, None, &stroke(10.0), &MixerSettings { wet: 0.0, load, mix: 0.0, flow: 1.0, ..Default::default() }, &mut st, None, false);
            let (start, end) = (s.rgba(10, 10)[3], s.rgba(190, 10)[3]);
            assert!(start > 0.95, "{start}");
            if expect_dry {
                assert!(end < start * 0.6, "load {load}: {start} → {end}");
                assert!(st.amount < 0.2);
            } else {
                assert!(end > 0.95, "{end}");
                assert!((st.amount - 1.0).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn wet_brush_picks_up_and_smears_canvas_colour() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        // Blue canvas on the left half, white on the right.
        s.fill_rect(Rect::new(0, 0, 100, 20), &[0.0, 0.0, 1.0, 1.0]);
        s.fill_rect(Rect::new(100, 0, 200, 20), &[1.0, 1.0, 1.0, 1.0]);
        let mut st = MixerState::default();
        st.load([1.0, 0.0, 0.0, 1.0]);
        apply_mixer_stroke(
            &mut s,
            None,
            &stroke(10.0),
            &MixerSettings { wet: 1.0, load: 0.3, mix: 0.9, flow: 1.0, ..Default::default() },
            &mut st,
            None,
            false,
        );
        // Blue is dragged into the white half.
        let c = s.rgba(115, 10);
        assert!(c[2] > c[1] + 0.05 && c[1] < 0.95, "{c:?}");
        // The pickup well now holds a canvas-contaminated colour.
        let p = st.pickup.unwrap();
        assert!(p[2] > 0.2, "{p:?}");
        st.clean();
        assert!(st.pickup.is_none());
    }

    #[test]
    fn dry_empty_brush_paints_nothing() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        let mut st = MixerState::default();
        let dmg = apply_mixer_stroke(&mut s, None, &stroke(10.0), &MixerSettings { wet: 0.0, ..Default::default() }, &mut st, None, false);
        assert!(!dmg.is_empty());
        assert_eq!(s.rgba(50, 10)[3], 0.0);
    }

    #[test]
    fn transfer_wetness_control_scales_pickup_per_dab() {
        // Wetness on Pen Pressure: no pressure means a dry brush (no pickup), full pressure picks up.
        let run = |pressure: f32| {
            let mut s = Surface::new(PixelFormat::RGBA8);
            s.fill_rect(Rect::new(0, 0, 200, 20), &[0.0, 0.0, 1.0, 1.0]);
            let mut st = MixerState::default();
            st.load([1.0, 0.0, 0.0, 1.0]);
            let mut k = stroke(10.0);
            k.brush.transfer = crate::Transfer { enabled: true, wetness: crate::Dynamic::controlled(crate::Control::PenPressure), ..Default::default() };
            for p in &mut k.points {
                p.pressure = pressure;
            }
            apply_mixer_stroke(&mut s, None, &k, &MixerSettings { wet: 1.0, load: 1.0, mix: 1.0, flow: 1.0, ..Default::default() }, &mut st, None, false);
            st.pickup
        };
        assert!(run(0.0).is_none());
        assert!(run(1.0).is_some_and(|p| p[2] > 0.2));
    }
}
