//! Sequential C3 transport, with independent state for each brush lane.
use photocraft_geom::{Point, Rect};
use serde::{Deserialize, Serialize};

use crate::brush::{BrushSettings, Dynamic};
use crate::retouch::{Footprint, Region};

/// What one dab's pickup needs, decided once and then used by whichever backend lays it down:
/// the offset the colour is read from (document pixels, already pointing back along the stroke),
/// the strength it is laid with, and the wet/flow knobs with the stroke's remaining load folded in.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FeedbackPlan {
    pub offset: [f32; 2],
    pub strength: f32,
    pub wet: f32,
    pub flow: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MixAlgorithm {
    #[default]
    V1,
    V2,
    V3,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BrushMixSettings {
    pub enabled: bool,
    pub outputs_smudge: bool,
    pub smudge_enabled: bool,
    pub blur_enabled: bool,
    pub color_output: bool,
    pub strength: f32,
    pub strength_dynamic: Dynamic,
    pub mix_pressure_curve: Option<crate::pigment_material::SignedCurve>,
    pub algorithm: MixAlgorithm,
    pub length: f32,
    pub length_dynamic: Dynamic,
    pub length_pressure_inverted: bool,
    pub concentration: f32,
    pub water: f32,
    pub smooth: f32,
    pub quality: f32,
    pub output_strength: f32,
    pub blur_strength: f32,
    pub blur_dynamic: Dynamic,
    pub blur_pressure_curve: Option<crate::pigment_material::SignedCurve>,
    pub blur_pressure_inverted: bool,
    pub blur_color_target: Option<[f32; 4]>,
    /// The wet-paint knobs the Mixer Brush works with, on all three algorithms: **wet** how much
    /// fresh canvas a dab picks up (1 = as much as the algorithm takes, 0 = it only carries paint it
    /// already has), **flow** how much of that it lays down, **load** how long the paint on the brush
    /// lasts (1 = never runs dry, 0 = the Mixer Brush's own 8 % a dab). Each has its own pressure
    /// curve, and the defaults are the Mixer Brush's own (0.5 / 1 / 0.5), because the brush's mixing
    /// is that same model: the reservoir, the pickup well and the deposit are the mixer's.
    pub wet: f32,
    pub wet_pressure_curve: Option<crate::pigment_material::SignedCurve>,
    pub flow: f32,
    pub flow_pressure_curve: Option<crate::pigment_material::SignedCurve>,
    pub load: f32,
    pub load_pressure_curve: Option<crate::pigment_material::SignedCurve>,
}

impl Default for BrushMixSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            outputs_smudge: false,
            smudge_enabled: true,
            blur_enabled: true,
            color_output: true,
            strength: 0.0,
            strength_dynamic: Dynamic::default(),
            mix_pressure_curve: None,
            algorithm: MixAlgorithm::V1,
            length: 0.5,
            length_dynamic: Dynamic::default(),
            length_pressure_inverted: false,
            concentration: 1.0,
            water: 0.0,
            smooth: 0.0,
            quality: 4.0,
            output_strength: 1.0,
            blur_strength: 0.0,
            blur_dynamic: Dynamic::default(),
            blur_pressure_curve: None,
            blur_pressure_inverted: false,
            blur_color_target: None,
            wet: 0.5,
            wet_pressure_curve: None,
            flow: 1.0,
            flow_pressure_curve: None,
            load: 0.5,
            load_pressure_curve: None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Transport {
    settings: BrushMixSettings,
    alpha: Option<usize>,
    previous: Option<Point>,
    /// The layer as it was when the stroke began: `blur_color_target` compares against this, so
    /// this stroke's own paint never makes an excluded area look eligible.
    blur_base: Option<Region>,
    pigment: f32,
    /// The stroke's own `Opacity`, the same factor the Mixer Brush multiplies into every dab's
    /// ceiling: mixing must thin with it, or a 30 % mixing brush lays 100 %.
    opacity: f32,
    /// The Mixer Brush's own state: reservoir, amount, pickup and the bounded spatial load. The
    /// brush runs `mixer::apply_mixer_dab_region` on it, so there is one implementation of the
    /// mixing, not two.
    mixer: crate::mixer::MixerState,
    /// The same settings the mixer takes, built from the brush's Mixing section.
    mixer_settings: crate::mixer::MixerSettings,
    blur_v: Region,
    blurred: Region,
}

/// RGBA in, native channels out — the reservoir is dipped in the brush's colour, which is RGBA.
fn native_color(color: [f32; 4]) -> [f32; MAX_CH] {
    let mut out = [0.0f32; MAX_CH];
    out[0] = color[0];
    out[1] = color[1];
    out[2] = color[2];
    out[3] = color[3];
    out
}


impl Transport {
    pub fn new(brush: &BrushSettings, alpha: Option<usize>) -> Self {
        Self {
            settings: brush.mix_settings.clone(),
            alpha,
            opacity: brush.opacity.clamp(0.0, 1.0),
            previous: None,
            blur_base: None,
            pigment: brush.pigment_mix_strength,
            // A stroke starts with the brush loaded full of its own colour, the Mixer Brush's
            // "load after stroke" state: what it lays at first is the colour it was dipped in.
            mixer: {
                let mut state = crate::mixer::MixerState::default();
                state.begin_stroke(brush.color);
                state
            },
            // The three knobs are carried per dab, as absolutes (`Dab::mix_wet`/`mix_flow`/
            // `mix_load` are the slider's own percentage, or its curve at this pressure), and the
            // kernel already multiplies by `Dab::mix` for the section's strength. So the settings
            // stay neutral here: scaling by the sliders as well would square them.
            mixer_settings: crate::mixer::MixerSettings {
                wet: 1.0,
                load: 1.0,
                mix: 1.0,
                flow: 1.0,
                ..Default::default()
            },
            blur_v: Region::empty(),
            blurred: Region::empty(),
        }
    }

    pub fn dab(&mut self, work: &mut Region, fp: &Footprint) {
        // C3 dispatch order (ContentView.swift:9121 runs the independent blur, 9140 the
        // transport pass): the blur comes first, so the smear reads the layer as it was rather
        // than this dab's own blur. The first dab of a stroke snapshots the untouched layer for
        // `blur_color_target` before either pass changes it.
        if self.blur_base.is_none() && self.settings.blur_color_target.is_some() {
            self.blur_base = Some(work.clone());
        }
        self.blur_dab(work, fp);
        self.smudge_dab(work, fp, photocraft_color::PixelFormat::RGBA16);
    }

    /// The mixing dab: the Mixer Brush's own kernel, on the Mixer Brush's own state. This is the
    /// whole point of the transport now — one implementation of mixing, shared by both tools, so a
    /// brush that mixes looks exactly like the mixer and inherits every parameter the render path
    /// already carries.
    pub(crate) fn smudge_dab(&mut self, work: &mut Region, fp: &Footprint, fmt: photocraft_color::PixelFormat) {
        if work.rect.is_empty() || work.ch == 0 {
            return;
        }
        // The first dab of a stroke records the layer it started from, for `blur_color_target`
        // (normally taken in `dab` before the blur; kept here for direct callers).
        if self.blur_base.is_none() && self.settings.blur_color_target.is_some() {
            self.blur_base = Some(work.clone());
        }
        let settings = &self.settings;
        if settings.enabled && settings.smudge_enabled && fp.dab.mix_strength > 0.0001 {
            // The Mixing section's three knobs, each shaped by its own pressure curve, are exactly
            // the mixer's own wet/flow/load. Its Mixing Strength curve already rides on
            // `Dab::mix`, which the kernel folds in itself, so nothing is scaled twice.
            let mut mixer_settings = self.mixer_settings.clone();
            mixer_settings.wet = (mixer_settings.wet * fp.dab.mix_wet.clamp(0.0, 1.0)).clamp(0.0, 1.0);
            // Flow is the one knob the mixer has that the brush also has, so the brush's own Flow
            // (pressure included, `Dab::alpha`) sets how much of the dab lands, and the section's
            // per-dab Flow multiplies it.
            mixer_settings.flow =
                (fp.dab.alpha.clamp(0.0, 1.0) * fp.dab.mix_flow.clamp(0.0, 1.0)).clamp(0.0, 1.0);
            mixer_settings.load = (mixer_settings.load * fp.dab.mix_load.clamp(0.0, 1.0)).clamp(0.0, 1.0);
            // The three picks are this one kernel at three reaches *and* three pickup speeds: a
            // hard brush's flat coverage makes reach alone almost invisible (a translated window
            // sums the same paint), while how fast the well follows the canvas changes the stroke
            // outright. V1 is the Mixer Brush's own rate; V2 drags harder, V3 barely lifts.
            mixer_settings.pickup_rate = match self.settings.algorithm {
                MixAlgorithm::V1 => crate::mixer::PICKUP_RATE,
                MixAlgorithm::V2 => 0.5,
                MixAlgorithm::V3 => 0.12,
            };
            crate::mixer::apply_mixer_dab_region(
                work,
                fp,
                fmt,
                None,
                &mixer_settings,
                &mut self.mixer,
                self.opacity,
                false,
            );
        }
        self.previous = Some(fp.dab.center);
    }

    pub(crate) fn blur_dab(&mut self, work: &mut Region, fp: &Footprint) {
        if !work.rect.is_empty() && work.ch > 0 && self.settings.enabled && self.settings.blur_enabled && fp.dab.blur_strength > 0.0001 {
            self.blur(work, fp);
        }
    }

    /// The C3 carrier's own two numbers for this dab, when it mixes: how much of what the brush
    /// carries survives it (`pull`) and how much of a fully covered pixel the carried colour takes
    /// (`dep`). Every mixing implementation — the CPU kernel, the GPU backend — runs on exactly
    /// these, so the three algorithms are one kernel with three constants (see [`MIX_PULL`]).
    pub fn mix_dab(&self, fp: &Footprint) -> Option<(f32, f32)> {
        if !(self.settings.enabled && self.settings.smudge_enabled && fp.dab.mix_strength > 0.0001) {
            return None;
        }
        // Wetter carries more of what it picked up; the three algorithms are these three pulls.
        let wet = fp.dab.mix_wet.clamp(0.0, 1.0);
        let base = match self.settings.algorithm {
            MixAlgorithm::V1 => MIX_PULL[0],
            MixAlgorithm::V2 => MIX_PULL[1],
            MixAlgorithm::V3 => MIX_PULL[2],
        };
        let pull = (base * wet).clamp(0.0, 1.0);
        // The same flow and ceiling the Mixer Brush's kernel deposits through: the brush's own Flow
        // (pressure included) times the stroke's opacity times the per-dab ceiling.
        let flow = (fp.dab.alpha.clamp(0.0, 1.0) * fp.dab.mix_flow.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        let ceiling = (fp.dab.opacity * self.opacity).clamp(0.0, 1.0);
        Some((pull, (flow * ceiling).clamp(0.0, 1.0)))
    }

    /// One dab's mixing in the Mixer Brush's own terms — the reservoir, the pickup well's step and
    /// the deposit ceiling — for a backend that lays the paint itself. The CPU kernel
    /// ([`smudge_dab`](Self::smudge_dab)) runs exactly these numbers, so the two cannot disagree;
    /// the three algorithms are three pickup rates, as they are there.
    /// SAI's mixing setup for a brush: the colour the stroke is dipped in, and the panel's three
    /// weights — blending, dilution and persistence. `None` when the section does not mix.
    ///
    /// The panel's percentages are the reference implementation's own three knobs; its mixing is
    /// not a pickup well but "take the canvas colour under the dab and mix the brush colour into
    /// it", so a dab with no blending drags paint and never uncovers the layer underneath.
    pub(crate) fn sai_setup(brush: &BrushSettings) -> Option<([f32; 3], f32, f32, f32, f32)> {
        let s = &brush.mix_settings;
        if !(s.enabled && s.smudge_enabled) {
            return None;
        }
        // C3's three algorithms all move the picture the same way; they differ only in how strongly
        // the colour is biased towards what the tip picked up. The third has no transport at all and
        // lays the brush colour, which is the pure-colour mode.
        //
        // A section that outputs only its smudge carries the picture and adds no colour of its own:
        // full strength, no tint.
        let (strength, tint, laying, smudge) = if s.outputs_smudge {
            (1.0, 0.0, 0.0, 1.0)
        } else {
            match s.algorithm {
                MixAlgorithm::V1 => (s.strength.clamp(0.0, 1.0), 1.0, 0.0, 0.0),
                MixAlgorithm::V2 => (s.strength.clamp(0.0, 1.0), 0.35, 0.0, 0.0),
                MixAlgorithm::V3 => (0.0, 0.0, 1.0, 0.0),
            }
        };
        Some(([brush.color[0], brush.color[1], brush.color[2]], strength, tint, laying, smudge))
    }

    /// Separable Gaussian weights for `radius`, as `(offset, weight)` pairs, the positive half
    /// only (the kernel is symmetric). Same construction as the reference: `sigma = radius/3`,
    /// two consecutive taps folded into one pair.
    fn gaussian_weights(radius: f32) -> Vec<(f32, f32)> {
        let radius = radius.clamp(1.5, 127.0);
        let support = radius.ceil() as usize;
        let sigma = f64::from(radius) / 3.0;
        let raw: Vec<f64> = (0..=support).map(|i| (-((i * i) as f64) / (2.0 * sigma * sigma)).exp()).collect();
        let total = raw[0] + 2.0 * raw.iter().skip(1).sum::<f64>();
        if total <= 0.0 {
            return vec![(0.0, 1.0)];
        }
        let mut out = vec![(0.0f32, (raw[0] / total) as f32)];
        let mut i = 1usize;
        while i <= support {
            let a = raw[i];
            let b = if i < support { raw[i + 1] } else { 0.0 };
            let denom = a + b;
            let offset = if denom > 0.0 { i as f32 + (b / denom) as f32 } else { i as f32 };
            out.push((offset, (denom / total) as f32));
            i += 2;
        }
        out
    }

    fn blur(&mut self, work: &mut Region, fp: &Footprint) {
        let alpha = self.alpha.filter(|a| *a < work.ch);
        let radius = (fp.dab.radius * (0.18 + fp.dab.blur_strength * 0.82)).clamp(1.5, 127.0);
        let rect = fp.rect.intersect(&work.rect);
        if rect.is_empty() {
            return;
        }
        // Convolve the whole region once (separable, both axes), rather than resampling nine
        // points per output pixel: a large radius needs every texel inside its support.
        let weights = Self::gaussian_weights(radius);
        let support = radius.ceil() as i32;
        // Only the pixels the merge can read are computed: the first axis runs over the dab's
        // rectangle grown by the kernel's support (so the second axis can clamp exactly as it
        // would against the whole region), and the second axis runs over the dab's rectangle.
        let vrect = rect.inflate(support).intersect(&work.rect);
        let mut vertical = std::mem::replace(&mut self.blur_v, Region::empty());
        Self::resize_to(&mut vertical, vrect, work.ch);
        let mut blurred = std::mem::replace(&mut self.blurred, Region::empty());
        Self::resize_to(&mut blurred, rect, work.ch);
        Self::gaussian_blur_axis(work, &mut vertical, &weights, alpha, true);
        Self::gaussian_blur_axis(&vertical, &mut blurred, &weights, alpha, false);
        self.blur_v = vertical;
        let n = work.ch.min(MAX_CH);
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                if let Some(target) = self.settings.blur_color_target
                    && work.ch >= 3
                    && target[3] >= 0.0
                {
                    // Compare against the stroke's starting pixels, as the reference does: this
                    // stroke's own paint must not make an excluded area look eligible.
                    let p = self.blur_base.as_ref().map_or_else(|| work.px(x, y), |b| b.px(x, y));
                    let distance = ((p[0] - target[0]).powi(2) + (p[1] - target[1]).powi(2) + (p[2] - target[2]).powi(2)).sqrt();
                    if alpha.is_some_and(|a| p[a] <= 0.0001) || distance > target[3] {
                        continue;
                    }
                }
                let sampled = blurred.px(x, y);
                let sampled_alpha = alpha.map_or(1.0, |a| sampled[a]);
                if sampled_alpha <= 0.0 {
                    continue;
                }
                // `sampled` is premultiplied; the merge works in straight colour.
                let mut straight = [0.0f32; MAX_CH];
                match alpha {
                    Some(a) => {
                        for (i, v) in straight[..n].iter_mut().enumerate() {
                            *v = if i == a { sampled[i] } else { sampled[i] / sampled_alpha };
                        }
                    }
                    None => straight[..n].copy_from_slice(&sampled[..n]),
                }
                let weight = (fp.at(x, y) * fp.dab.blur_strength).clamp(0.0, 1.0);
                let mut old = [0.0f32; MAX_CH];
                old[..n].copy_from_slice(&work.px(x, y)[..n]);
                let old_alpha = alpha.map_or(1.0, |a| old[a]);
                let result_alpha = old_alpha + (old_alpha.max(sampled_alpha) - old_alpha) * weight;
                let out = work.px_mut(x, y);
                for c in 0..n {
                    out[c] = if Some(c) == alpha {
                        result_alpha
                    } else {
                        (old[c] * old_alpha * (1.0 - weight) + straight[c] / sampled_alpha * old_alpha.max(sampled_alpha) * weight) / result_alpha.max(1e-6)
                    };
                }
            }
        }
        self.blurred = blurred;
    }

    /// Resize a reuse buffer to exactly `rect` and `ch`, keeping its allocation.
    fn resize_to(buf: &mut Region, rect: Rect, ch: usize) {
        let len = rect.width() as usize * rect.height() as usize * ch;
        buf.rect = rect;
        buf.ch = ch;
        buf.data.clear();
        buf.data.resize(len, 0.0);
    }

    /// One axis of the separable blur: `src` (clamped to its own rectangle) into `dst`'s
    /// rectangle.
    fn gaussian_blur_axis(src: &Region, dst: &mut Region, weights: &[(f32, f32)], alpha: Option<usize>, horizontal: bool) {
        let (w, h) = (src.width() as i32, src.height() as i32);
        let n = src.ch;
        let out = dst.rect;
        if out.is_empty() || n == 0 {
            return;
        }
        let (ox, oy) = (src.rect.x0, src.rect.y0);
        let width = out.width() as usize;
        let row_len = width * n;
        let row0 = (out.y0 - dst.rect.y0) as usize;
        let row1 = (out.y1 - dst.rect.y0) as usize;
        // Each output row is independent, so the rows go out to the thread pool as they are.
        let blur_row = |y: i32, buffer: &mut [f32]| {
            let mut acc = [0.0f64; MAX_CH];
            let mut row = [0.0f32; MAX_CH];
            let sy = y - oy;
            for (k, pixel) in buffer.chunks_mut(n).enumerate() {
                let sx = out.x0 + k as i32 - ox;
                acc[..n].fill(0.0);
                let mut total = 0.0f64;
                // One tap: `acc += premultiplied(px) * weight`, `total += weight`.
                let mut tap = |sx: i32, sy: i32, weight: f64| {
                    let (sx, sy) = (sx.clamp(0, w - 1), sy.clamp(0, h - 1));
                    let px = src.px(ox + sx, oy + sy);
                    let a = alpha.map_or(1.0, |ai| px[ai]);
                    for i in 0..n {
                        acc[i] += f64::from(if Some(i) == alpha { px[i] } else { px[i] * a }) * weight;
                    }
                    total += weight;
                };
                tap(sx, sy, f64::from(weights[0].1));
                for &(offset, weight) in weights.iter().skip(1) {
                    let o = offset as i32;
                    let ww = f64::from(weight);
                    if horizontal {
                        tap(sx - o, sy, ww);
                        tap(sx + o, sy, ww);
                    } else {
                        tap(sx, sy - o, ww);
                        tap(sx, sy + o, ww);
                    }
                }
                // `acc` is premultiplied and divided by the summed weight; the alpha that comes
                // out is the average coverage, and the colour is unpremultiplied against it.
                if total > 0.0 {
                    for v in acc[..n].iter_mut() {
                        *v /= total;
                    }
                }
                // Keep the premultiplied result: the merge un-premultiplies against this alpha,
                // so a nearly transparent texel never divides a tiny number into a huge one.
                for i in 0..n {
                    row[i] = acc[i] as f32;
                }
                pixel.copy_from_slice(&row[..n]);
            }
        };
        let slice = &mut dst.data[row0 * row_len..row1 * row_len];
        #[cfg(not(target_arch = "wasm32"))]
        {
            if width * (row1 - row0) >= 4096 {
                use rayon::prelude::*;
                slice.par_chunks_mut(row_len).enumerate().for_each(|(k, buffer)| blur_row(out.y0 + k as i32, buffer));
                return;
            }
        }
        for (k, buffer) in slice.chunks_mut(row_len).enumerate() {
            blur_row(out.y0 + k as i32, buffer);
        }
    }
}

pub fn sai_stretch_retention(stretch: f32, quality: f32, spatial_step: f32) -> f32 {
    if spatial_step <= 0.0 {
        return 1.0;
    }
    (1.0 - (1.0 - stretch.clamp(0.0, 1.0)).powi(2)).powf(32.0 * spatial_step / quality.max(1.0))
}

/// Channels a native pixel can have (`PixelFormat::channels` tops out at eight).
const MAX_CH: usize = 8;

/// The three mixing algorithms' one difference: how much of what the brush carries survives a dab
/// (`pull`, v1 / v2 / v3). Everything else — the carrier, the deposit, the coverage, the pressure —
/// is the same kernel, so the three can be compared dab for dab.
pub const MIX_PULL: [f32; 3] = [0.55, 0.82, 0.30];


fn sample_into(region: &Region, x: f64, y: f64, out: &mut [f32; MAX_CH]) {
    let n = region.ch.min(MAX_CH);
    let x = x.clamp(f64::from(region.rect.x0), f64::from(region.rect.x1 - 1));
    let y = y.clamp(f64::from(region.rect.y0), f64::from(region.rect.y1 - 1));
    let (ix, iy) = (x.floor() as i32, y.floor() as i32);
    let (jx, jy) = ((ix + 1).min(region.rect.x1 - 1), (iy + 1).min(region.rect.y1 - 1));
    let (fx, fy) = ((x - x.floor()) as f32, (y - y.floor()) as f32);
    let (a, b, c, d) = (region.px(ix, iy), region.px(jx, iy), region.px(ix, jy), region.px(jx, jy));
    for i in 0..n {
        out[i] = (a[i] + (b[i] - a[i]) * fx) * (1.0 - fy) + (c[i] + (d[i] - c[i]) * fx) * fy;
    }
}

/// Whether a dab of `width` × `width` pixels has enough independent rows for the thread pool.

/// An enabled section whose strength is still zero — legacy brush files, imported presets, or a
/// section whose pane was never drawn — must drag visibly instead of silently doing nothing.
pub fn effective_strength(enabled: bool, strength: f32) -> f32 {
    if enabled && strength <= 0.0 { 0.5 } else { strength }
}

/// The reference bell a mixing section starts from; mouse strokes use the flat strength.
pub fn pressure_value(curve: Option<&crate::pigment_material::SignedCurve>, strength: f32, pressure: f32, is_pen: bool) -> f32 {
    // The tick on the curve panel means "let pressure drive this". Unticked, the section keeps its
    // flat strength: a disabled curve must not switch the whole effect off.
    if let Some(c) = curve {
        return if c.enabled { c.value(pressure).clamp(0.0, 1.0) } else { strength.clamp(0.0, 1.0) };
    }
    // A mouse has no pressure, so the unticked bell has to read as the section's own percentage.
    if !is_pen {
        return strength.clamp(0.0, 1.0);
    }
    // The reference bell as one cubic: rises, touches its peak at the middle, falls back to zero.
    // Its handles are raised so the peak lands on the section's strength instead of 3/4 of it.
    let handle = (strength / 0.75).clamp(0.0, 1.0);
    let bell = crate::pigment_material::SignedCurve {
        anchors: [[0.0, 0.0], [1.0 / 3.0, handle], [2.0 / 3.0, handle], [1.0, 0.0]],
        enabled: true,
    };
    bell.value(pressure).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Control, Dab, Dynamic};
    use photocraft_geom::Rect;

    fn footprint(x: f64, index: usize) -> Footprint {
        let dab = Dab { mix_strength: 0.6, mix: 0.6, mix_length: 0.5, blur_strength: 0.0, ..Dab::round(Point::new(x, 2.0), 1.0, 1.0) };
        crate::retouch::footprint(&dab, index, 1.0)
    }
    fn paint_region() -> Region {
        let mut r = Region::new(Rect::new(0, 0, 12, 5), 4);
        for y in 0..5 {
            for x in 0..4 {
                r.px_mut(x, y).copy_from_slice(&[0., 0., 1., 1.]);
            }
        }
        r
    }
    fn same(a: &Region, b: &Region) -> bool {
        a.data.len() == b.data.len() && a.data.iter().zip(&b.data).all(|(x, y)| (x - y).abs() < 1e-6)
    }
    /// The Mixing section's Wet / Flow / Load knobs act on all three algorithms: Flow 0 lays
    /// nothing, Wet 0 keeps the paint the brush already carries, and Load 0 drains it along the
    /// stroke. Each is a per-dab value, which is where the pressure curves land.
    #[test]
    fn wet_flow_and_load_shape_every_mixing_algorithm() {
        use MixAlgorithm::*;
        for algo in [V1, V2, V3] {
            let b = BrushSettings { mix_settings: BrushMixSettings { enabled: true, strength: 0.6, algorithm: algo, ..Default::default() }, ..Default::default() };
            // Flow 0: nothing lands at all.
            let mut t = Transport::new(&b, Some(3));
            let mut a = paint_region();
            let original = a.clone();
            let mut fp = footprint(5., 0);
            fp.dab.mix_flow = 0.0;
            t.dab(&mut a, &fp);
            assert!(same(&a, &original), "{algo:?}: flow 0 lays nothing down");
            // Wet 0 is the Mixer Brush's dry brush: no fresh canvas colour is picked up, so the dab
            // lays the paint it is loaded with — the brush colour — not the canvas under it.
            let mut t = Transport::new(&b, Some(3));
            let mut a = paint_region();
            let first = footprint(2., 0);
            t.dab(&mut a, &first);
            let mut held = footprint(2., 1);
            held.dab.mix_wet = 0.0;
            t.dab(&mut a, &held);
            let laid = a.px(2, 2);
            assert!(
                laid[2] < 0.1 && laid[3] > 0.5,
                "{algo:?}: wet 0 lays the reservoir colour, not the canvas: {laid:?}"
            );
        }
        // Load 0 drains the brush: dragging a colour across a boundary changes less and less as the
        // stroke goes on. Measure how far ten dabs moved the layer.
        let b = BrushSettings { mix_settings: BrushMixSettings { enabled: true, strength: 0.6, ..Default::default() }, ..Default::default() };
        let buildup = |load: f32| {
            let mut t = Transport::new(&b, Some(3));
            let mut a = Region::new(Rect::new(0, 0, 12, 5), 4);
            for y in 0..5 {
                for x in 0..12 {
                    a.px_mut(x, y).copy_from_slice(if x < 6 { &[1., 0., 0., 1.] } else { &[0., 0., 1., 1.] });
                }
            }
            let original = a.clone();
            for i in 0..10 {
                let mut fp = footprint(6.0 + i as f64 * 0.5, i);
                fp.dab.mix_load = load;
                t.dab(&mut a, &fp);
            }
            a.data.iter().zip(&original.data).map(|(x, y)| (x - y).abs()).sum::<f32>()
        };
        let (dry, full) = (buildup(0.0), buildup(1.0));
        assert!(dry < full, "a brush with no load runs dry: {dry} vs {full}");
        assert!(dry > 0.0, "but it does not stop painting outright: {dry}");
    }
    /// The mixing kernel is the Mixer Brush's model: a dab picks the canvas colour up from behind
    /// along the stroke and lays it back down, so paint travels *forward* with the stroke while the
    /// layer itself is never displaced. The three algorithms differ only in how far they reach.
    #[test]
    fn the_mixing_kernel_smears_forward_and_the_three_rates_order_the_drag() {
        let brush = |algorithm| BrushSettings {
            mix_settings: BrushMixSettings { enabled: true, strength: 0.8, algorithm, ..Default::default() },
            ..Default::default()
        };
        // A blue band at x = 25..28 in a red field. The dab at 30 reads its colour from behind, so its
        // paint carries blue *forward*: the part of the dab past the band (x = 31 and beyond) leaves
        // the red field with blue in it. That is the smear — the layer is never displaced.
        let blue_ahead = |algorithm| {
            let mut t = Transport::new(&brush(algorithm), Some(3));
            let mut a = Region::new(Rect::new(0, 0, 40, 5), 4);
            for y in 0..5 {
                for x in 0..40 {
                    let blue = (25..28).contains(&x);
                    a.px_mut(x, y).copy_from_slice(if blue { &[0., 0., 1., 1.] } else { &[1., 0., 0., 1.] });
                }
            }
            let wide = |x: f64, index: usize| {
                let dab = Dab { mix_strength: 0.8, mix_length: 0.5, ..Dab::round(Point::new(x, 2.0), 10.0, 1.0) };
                crate::retouch::footprint(&dab, index, 1.0)
            };
            t.dab(&mut a, &wide(10.0, 0));
            t.dab(&mut a, &wide(30.0, 1));
            a.px(33, 2)[2]
        };
        for algorithm in [MixAlgorithm::V1, MixAlgorithm::V2, MixAlgorithm::V3] {
            let blue = blue_ahead(algorithm);
            assert!(blue > 0.005, "{algorithm:?} carries the band's blue forward: {blue}");
        }
        // One kernel, three pickup rates: the faster the well follows the canvas, the more of the
        // band's blue the dab carries forward. V2 is fastest, V3 slowest.
        let (v1, v2, v3) = (blue_ahead(MixAlgorithm::V1), blue_ahead(MixAlgorithm::V2), blue_ahead(MixAlgorithm::V3));
        assert!(v2 > v1, "v2 drags further than v1: {v2} vs {v1}");
        assert!(v1 > v3, "v1 drags further than v3: {v1} vs {v3}");
    }

    fn mixing_master_and_internal_switches_gate_effects_without_resetting_strengths() {
        let mut b = BrushSettings { mix_settings: BrushMixSettings { strength: 0.8, blur_strength: 1.0, ..Default::default() }, ..Default::default() };
        let mut fp = footprint(4., 0);
        fp.dab.mix_strength = 0.8;
        fp.dab.blur_strength = 1.;
        let original = paint_region();
        let mut disabled = original.clone();
        Transport::new(&b, Some(3)).dab(&mut disabled, &fp);
        assert_eq!(disabled, original, "master off gates both effects");
        b.mix_settings.enabled = true;
        b.mix_settings.smudge_enabled = false;
        b.mix_settings.blur_enabled = false;
        Transport::new(&b, Some(3)).dab(&mut disabled, &fp);
        assert_eq!(disabled, original, "both internal switches off preserve pixels");
        b.mix_settings.blur_enabled = true;
        Transport::new(&b, Some(3)).dab(&mut disabled, &fp);
        assert_ne!(disabled, original, "blur operates independently of smudge");
        assert_eq!((b.mix_settings.strength, b.mix_settings.blur_strength), (0.8, 1.0));
    }

    #[test]
    fn c3_pressure_curves_are_absolute_and_nonmonotone() {
        assert!((pressure_value(None, 0.7, 1., false) - 0.7).abs() < 1e-6);
        // One cubic instead of two segments: no flat top any more, but a firm mid-pressure response.
        assert!(pressure_value(None, 0.7, 0.3, true) > 0.5, "{}", pressure_value(None, 0.7, 0.3, true));
        assert!(pressure_value(None, 0.7, 0.5, true) > 0.65, "{}", pressure_value(None, 0.7, 0.5, true));
        assert_eq!(pressure_value(None, 0.7, 1., true), 0.);
        // An unticked curve means "no pressure response", not "off": the flat strength still drives
        // the effect, which is what the section's percentage says.
        let flat = crate::pigment_material::SignedCurve::default();
        let mut flat = flat;
        flat.enabled = false;
        for pressure in [0.0f32, 0.3, 0.7, 1.0] {
            assert!((pressure_value(Some(&flat), 0.7, pressure, true) - 0.7).abs() < 1e-6, "pressure {pressure}");
            assert!((pressure_value(Some(&flat), 0.7, pressure, false) - 0.7).abs() < 1e-6, "pressure {pressure}");
        }
        assert_eq!(sai_stretch_retention(0., 4., 1.), 0.);
        assert_eq!(sai_stretch_retention(1., 4., 1.), 1.);
        let b = BrushSettings {
            mix_settings: BrushMixSettings { strength: 0.7, strength_dynamic: Dynamic::controlled(Control::PenPressure), ..Default::default() },
            ..Default::default()
        };
        assert_eq!(b.mix_settings.strength, 0.7);
    }
    #[test]
    fn gaussian_weights_normalise_and_widen_with_the_radius() {
        let small = Transport::gaussian_weights(2.0);
        let large = Transport::gaussian_weights(40.0);
        // The positive half's weights plus their mirror sum to one.
        let sum = |w: &[(f32, f32)]| w[0].1 + 2.0 * w.iter().skip(1).map(|(_, x)| *x).sum::<f32>();
        assert!((sum(&small) - 1.0).abs() < 1e-4, "{}", sum(&small));
        assert!((sum(&large) - 1.0).abs() < 1e-4, "{}", sum(&large));
        // A wider radius spreads over more taps, which is what a box kernel cannot do.
        assert!(large.len() > small.len() + 10, "{} vs {}", large.len(), small.len());
        // Centred and symmetric: offsets ascend from zero.
        assert_eq!(small[0].0, 0.0);
        assert!(small.windows(2).all(|w| w[1].0 > w[0].0));
        // The largest weight is the centre one.
        assert!(small[0].1 > small[1].1);
    }

    #[test]
    fn blur_averages_premultiplied_color_and_obeys_target_tolerance() {
        let mut b = BrushSettings { mix_settings: BrushMixSettings { enabled: true, blur_strength: 1., ..Default::default() }, ..Default::default() };
        let mut fp = footprint(4., 0);
        fp.dab.blur_strength = 1.;
        // This is the blur pipeline's own test: the mixing lane paints by design, so keep it out of
        // the way and let it be covered where the mixing model itself is tested.
        fp.dab.mix_strength = 0.0;
        let mut a = paint_region();
        let original = a.clone();
        b.mix_settings.blur_color_target = Some([1., 0., 0., 0.01]);
        Transport::new(&b, Some(3)).dab(&mut a, &fp);
        assert_eq!(a, original);
        b.mix_settings.blur_color_target = None;
        Transport::new(&b, Some(3)).dab(&mut a, &fp);
        assert!(a.px(4, 2)[3] > 0.);
    }
}
