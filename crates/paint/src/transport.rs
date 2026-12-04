//! Sequential C3 transport, with independent state for each brush lane.
use photocraft_geom::{Point, Rect};
use serde::{Deserialize, Serialize};

use crate::brush::{BrushSettings, Dynamic};
use crate::retouch::{Footprint, Region};

/// What one dab's carrier feedback needs from the retention bookkeeping. `shift` is the dab's
/// actual travel in document pixels (C3's `smudgeDisplacementOffset`: direction × movement), the
/// distance the layer under the brush is carried this dab.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FeedbackPlan {
    pub keep: f32,
    pub scale: f32,
    pub has_previous: bool,
    pub shift: [f32; 2],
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
    carrier: Option<Region>,
    carrier_radius: f32,
    pigment: f32,
    /// Reused per-dab buffers: a dab must never allocate its own working regions, or a stroke
    /// costs one heap round-trip per pixel of every dab.
    next: Region,
    pickup_source: Region,
    blur_v: Region,
    blurred: Region,
}

impl Transport {
    pub fn new(brush: &BrushSettings, alpha: Option<usize>) -> Self {
        Self {
            settings: brush.mix_settings.clone(),
            alpha,
            previous: None,
            blur_base: None,
            carrier: None,
            carrier_radius: 0.0,
            pigment: brush.pigment_mix_strength,
            next: Region::empty(),
            pickup_source: Region::empty(),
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
        self.smudge_dab(work, fp);
    }

    /// Transport/smudge (pickup or carrier feedback), after the blur pass.
    pub(crate) fn smudge_dab(&mut self, work: &mut Region, fp: &Footprint) {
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
            match settings.algorithm {
                MixAlgorithm::V1 => self.feedback_dab(work, fp),
                MixAlgorithm::V2 => self.sai_dab(work, fp),
                MixAlgorithm::V3 => self.pickup_dab(work, fp),
            }
        }
        self.previous = Some(fp.dab.center);
    }

    pub(crate) fn blur_dab(&mut self, work: &mut Region, fp: &Footprint) {
        if !work.rect.is_empty() && work.ch > 0 && self.settings.enabled && self.settings.blur_enabled && fp.dab.blur_strength > 0.0001 {
            self.blur(work, fp);
        }
    }

    /// V1's `keep` and carrier scale for this dab, advancing the bookkeeping a per-dab transport
    /// would (the previous centre and the carrier's radius) without touching any pixels: what a
    /// backend that owns the pixels itself needs to reproduce the reference's retention.
    pub(crate) fn feedback_plan(&mut self, fp: &Footprint) -> FeedbackPlan {
        let radius = fp.dab.radius.max(0.5);
        let center = fp.dab.center;
        let movement = self.previous.map_or((0.0, 0.0), |p| (center.x - p.x, center.y - p.y));
        let distance = movement.0.hypot(movement.1);
        let spatial_step = distance / f64::from(radius * 2.0).max(1.0);
        let keep = (0.2 + 0.75 * fp.dab.mix_length).powf((spatial_step * 4.0).max(0.08) as f32);
        let keep = keep.clamp(0.0, 1.0);
        let has_previous = self.previous.is_some();
        let scale = if self.carrier_radius > 0.0 { self.carrier_radius / radius } else { 1.0 };
        // C3's displacement is exactly the distance the pointer travelled this dab; the
        // `max(1, 2r)` denominator only shortens it for sub-pixel brushes.
        let shift = if distance > 0.0001 {
            let factor = spatial_step * f64::from(radius) * 2.0 / distance;
            [(movement.0 * factor) as f32, (movement.1 * factor) as f32]
        } else {
            [0.0, 0.0]
        };
        self.previous = Some(center);
        self.carrier_radius = radius;
        FeedbackPlan { keep, scale, has_previous, shift }
    }

    /// V1: the reference's carrier feedback. Each dab refreshes the carrier from the layer
    /// under it, keeping `keep` of the previous carrier (so paint trails as the stroke moves),
    /// then moves the layer by the dab's actual travel and tints it with the carrier.
    fn feedback_dab(&mut self, work: &mut Region, fp: &Footprint) {
        let plan = self.feedback_plan(fp);
        self.feedback_dab_planned(work, fp, plan);
    }

    /// [`feedback_dab`](Self::feedback_dab) with the retention already planned, for a caller that
    /// ran [`feedback_plan`](Self::feedback_plan) itself (a GPU frame that has to fall back to the
    /// CPU here).
    pub(crate) fn feedback_dab_planned(&mut self, work: &mut Region, fp: &Footprint, plan: FeedbackPlan) {
        let radius = fp.dab.radius.max(0.5);
        let side = ((radius * 2.0).ceil() as i32).max(1);
        let local = photocraft_geom::Rect::new(0, 0, side, side);
        let n = work.ch.min(MAX_CH);
        let mut next = std::mem::replace(&mut self.next, Region::empty());
        if next.rect != local || next.ch != work.ch {
            next = Region::new(local, work.ch);
        }
        let alpha = self.alpha.filter(|a| *a < work.ch);
        let center = fp.dab.center;
        // The reference's retention grows with the mixing length and the distance travelled
        // (`pow(0.2 + 0.75*length, max(0.08, spatialStep*4))`), so a longer length drags more; it
        // and the carrier's scale are planned by the caller now (`feedback_plan`).
        let previous_carrier = if plan.has_previous { self.carrier.as_ref().map(|c| (c, plan.scale)) } else { None };
        let side_u = side as usize;
        let dbg = debug_transport();
        let t0 = dbg.then(std::time::Instant::now);
        // Both loops below write one pixel from one pixel's own inputs, so their rows are
        // independent: big dabs build their carrier and lay it down on the thread pool, and the
        // pixels come out bit-for-bit the same as on one thread.
        let build_row = |row: usize, out: &mut [f32]| {
            let dy = row as f64 + 0.5 - f64::from(side) * 0.5;
            for x in 0..side_u {
                let dx = x as f64 + 0.5 - f64::from(side) * 0.5;
                // C3's carrier is the dab's disc: outside it the carrier is empty, so its colour
                // never leaks into the square's corners when the next dab samples it.
                if dx.abs() > f64::from(radius) || dy.abs() > f64::from(radius) {
                    out[x * n..(x + 1) * n].fill(0.0);
                    continue;
                }
                let mut sampled = [0.0f32; MAX_CH];
                sample_into(work, center.x + dx - 0.5, center.y + dy - 0.5, &mut sampled);
                premultiplied_into(&mut sampled[..n], alpha);
                let mut fresh = sampled;
                if let Some(a) = alpha {
                    let aa = sampled[a];
                    for (i, v) in fresh[..n].iter_mut().enumerate() {
                        if i != a {
                            *v *= aa;
                        }
                    }
                }
                let mut previous = [0.0f32; MAX_CH];
                let retains = previous_carrier.is_some_and(|(c, scale)| {
                    sample_into(c, dx * f64::from(scale) + f64::from(c.rect.width()) * 0.5 - 0.5, dy * f64::from(scale) + f64::from(c.rect.height()) * 0.5 - 0.5, &mut previous);
                    alpha.map_or(1.0, |a| previous[a]) > 0.0001
                });
                let pixel = &mut out[x * n..(x + 1) * n];
                if retains {
                    for (out, (f, p)) in pixel.iter_mut().zip(fresh[..n].iter().zip(&previous[..n])) {
                        *out = f + (*p - *f) * plan.keep;
                    }
                } else {
                    pixel.copy_from_slice(&fresh[..n]);
                }
            }
        };
        if dab_rows_parallel(side_u) {
            #[cfg(not(target_arch = "wasm32"))]
            {
                use rayon::prelude::*;
                next.data.par_chunks_mut(side_u * n).enumerate().for_each(|(row, out)| build_row(row, out));
            }
        } else {
            for (row, out) in next.data.chunks_mut(side_u * n).enumerate() {
                build_row(row, out);
            }
        }
        let rect = fp.rect.intersect(&work.rect);
        let work_rect = work.rect;
        let work_width = work_rect.width() as usize;
        let t1 = dbg.then(std::time::Instant::now);
        let build_ms = t1.map_or(0.0, |t| (t - t0.unwrap()).as_secs_f64() * 1000.0);
        let next_ref = &next;
        let (shift_x, shift_y) = (f64::from(plan.shift[0]), f64::from(plan.shift[1]));
        let moves = shift_x.abs() + shift_y.abs() > 0.0001;
        // C3's displacement reads the layer as it stood before this dab, so the moved sample
        // never feeds back into itself. The snapshot is the dab's destination inflated by the
        // travel distance: one copy instead of a second full carrier pass.
        let mut snapshot_ref: Option<&Region> = None;
        if moves {
            let source = rect.inflate(shift_x.abs().max(shift_y.abs()).ceil() as i32 + 2);
            let mut snapshot = std::mem::replace(&mut self.pickup_source, Region::empty());
            snapshot.crop_into(work, source);
            self.pickup_source = snapshot;
            snapshot_ref = Some(&self.pickup_source);
        }
        let mix_strength = fp.dab.mix_strength;
        let lay_row = |row: usize, out: &mut [f32]| {
            let y = work_rect.y0 + row as i32;
            if y < rect.y0 || y >= rect.y1 {
                return;
            }
            let mut moved = [0.0f32; MAX_CH];
            let mut carried = [0.0f32; MAX_CH];
            for x in rect.x0..rect.x1 {
                let local_x = f64::from(x) + 0.5 - center.x + f64::from(side) * 0.5 - 0.5;
                let local_y = f64::from(y) + 0.5 - center.y + f64::from(side) * 0.5 - 0.5;
                let base = (x - work_rect.x0) as usize * n;
                let coverage = (fp.at(x, y) * mix_strength).clamp(0.0, 1.0);
                if let Some(snapshot) = snapshot_ref {
                    sample_into(snapshot, f64::from(x) - shift_x, f64::from(y) - shift_y, &mut moved);
                } else {
                    moved[..n].copy_from_slice(&out[base..base + n]);
                }
                displacement_transport(&mut out[base..base + n], &moved[..n], alpha, coverage);
                // The carrier only tints the moved colour; it never lays down its own alpha.
                sample_into(next_ref, local_x, local_y, &mut carried);
                displacement_tint(&mut out[base..base + n], &carried[..n], alpha, coverage);
            }
        };
        if dab_rows_parallel(work_width) {
            #[cfg(not(target_arch = "wasm32"))]
            {
                use rayon::prelude::*;
                work.data.par_chunks_mut(work_width * n).enumerate().for_each(|(row, out)| lay_row(row, out));
            }
        } else {
            for (row, out) in work.data.chunks_mut(work_width * n).enumerate() {
                lay_row(row, out);
            }
        }
        // The carrier takes the buffer just built and hands back the one it replaced: the next dab
        // overwrites every pixel of it, so a stroke recycles two buffers instead of allocating a
        // brush-sized one (`radius²·4` floats) per dab.
        if let Some(old) = self.carrier.replace(next) {
            self.next = old;
        }
        let t2 = dbg.then(std::time::Instant::now);
        let lay_ms = t2.map_or(0.0, |t| (t - t1.unwrap()).as_secs_f64() * 1000.0);
        if let (Some(_), Some(_)) = (t0, t1) {
            eprintln!(
                "[transport] V1 side {side} ch {} build {build_ms:6.2} lay {lay_ms:6.2} ms (pooled {})",
                work.ch,
                dab_rows_parallel(work_width)
            );
        }
    }

    fn pickup_dab(&mut self, work: &mut Region, fp: &Footprint) {
        let center = fp.dab.center;
        let previous = self.previous.unwrap_or(center);
        let (dx, dy) = (center.x - previous.x, center.y - previous.y);
        let distance = dx.hypot(dy);
        // Reference: `min(radius, max(distance, radius * length * 0.45))`. The floor keeps a slow
        // stroke picking up paint even when the dabs nearly coincide.
        let r = f64::from(fp.dab.radius);
        let push_distance = r.min(distance.max(r * f64::from(fp.dab.mix_length) * 0.45));
        let push = push_distance * f64::from((0.18 + fp.dab.mix_length * 1.45).min(1.0));
        let (ox, oy) = if distance > 0.0001 { (-dx / distance * push, -dy / distance * push) } else { (0.0, 0.0) };
        let rect = fp.rect.intersect(&work.rect);
        // Only the dab's own rectangle shifted by the pickup offset is ever read, never the
        // whole working region.
        let reach = ox.abs().max(oy.abs()).ceil() as i32 + 2;
        let source = rect.inflate(reach);
        let mut snapshot = std::mem::replace(&mut self.pickup_source, Region::empty());
        snapshot.crop_into(work, source);
        self.pickup_source = snapshot;
        let snapshot = &self.pickup_source;
        let n = work.ch.min(MAX_CH);
        let alpha = self.alpha.filter(|a| *a < work.ch);
        let mut source_px = [0.0f32; MAX_CH];
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                sample_into(snapshot, f64::from(x) + ox, f64::from(y) + oy, &mut source_px);
                let coverage = (fp.at(x, y) * fp.dab.mix_strength).clamp(0.0, 1.0);
                let destination = work.px_mut(x, y);
                let source_alpha = alpha.map_or(1.0, |a| source_px[a]);
                let old_alpha = alpha.map_or(1.0, |a| destination[a]);
                let carried_alpha = coverage.min(source_alpha);
                let result_alpha = old_alpha.max(carried_alpha + old_alpha * (1.0 - carried_alpha));
                let weight = (coverage * source_alpha).clamp(0.0, 1.0);
                let mut old = [0.0f32; MAX_CH];
                old[..n].copy_from_slice(&destination[..n]);
                for c in 0..n {
                    if Some(c) != alpha {
                        destination[c] += (source_px[c] - destination[c]) * weight;
                    }
                }
                if alpha == Some(3) && n == 4 && self.pigment > 0.0 {
                    let normal = [destination[0], destination[1], destination[2], result_alpha];
                    let result = crate::pigment::paint(
                        normal,
                        [old[0], old[1], old[2], old_alpha],
                        [source_px[0], source_px[1], source_px[2], source_alpha],
                        weight,
                        self.pigment,
                    );
                    destination.copy_from_slice(&result);
                }
                if let Some(a) = alpha {
                    destination[a] = result_alpha;
                }
            }
        }
    }

    fn sai_dab(&mut self, work: &mut Region, fp: &Footprint) {
        let radius = fp.dab.radius.max(0.5);
        let side = ((radius * 2.0).ceil() as i32).max(1);
        let local = photocraft_geom::Rect::new(0, 0, side, side);
        let n = work.ch.min(MAX_CH);
        let mut next = std::mem::replace(&mut self.next, Region::empty());
        if next.rect != local || next.ch != work.ch {
            next = Region::new(local, work.ch);
        }
        let alpha = self.alpha.filter(|a| *a < work.ch);
        let center = fp.dab.center;
        let spatial_step = self.previous.map_or(0.0, |p| (center.x - p.x).hypot(center.y - p.y) as f32 / (radius * 2.0).max(1.0));
        let stretch = fp.dab.mix_length.clamp(0.0, 1.0);
        let retention = sai_stretch_retention(stretch, self.settings.quality, spatial_step);
        let dynamic = if self.settings.strength > 0.0001 { fp.dab.mix_strength / self.settings.strength } else { 0.0 };
        for y in 0..side {
            let dy = f64::from(y) + 0.5 - f64::from(side) * 0.5;
            for x in 0..side {
                let dx = f64::from(x) + 0.5 - f64::from(side) * 0.5;
                let mut sampled = [0.0f32; MAX_CH];
                sample_into(work, center.x + dx - 0.5, center.y + dy - 0.5, &mut sampled);
                premultiplied_into(&mut sampled[..n], alpha);
                let mut retained = [0.0f32; MAX_CH];
                match self.carrier.as_ref() {
                    Some(c) => {
                        let scale = self.carrier_radius / radius;
                        sample_into(c, dx * f64::from(scale) + f64::from(c.rect.width()) * 0.5 - 0.5, dy * f64::from(scale) + f64::from(c.rect.height()) * 0.5 - 0.5, &mut retained);
                    }
                    None => retained[..n].copy_from_slice(&sampled[..n]),
                }
                let a = alpha.map_or(1.0, |a| sampled[a]);
                // C3 (SimpleShaders.metal:3490-3493): a stroke that starts on transparency must
                // still pick up paint it meets later, so the empty carrier is replaced outright
                // instead of blended into.
                let retained_alpha = alpha.map_or(1.0, |a| retained[a]);
                if retained_alpha <= 0.0001 && a > 0.0001 {
                    next.px_mut(x, y).copy_from_slice(&sampled[..n]);
                    continue;
                }
                let sample_alpha16 = (a.clamp(0.0, 1.0) * 65535.0).floor();
                if sample_alpha16 == 0.0 {
                    let old_a = alpha.map_or(1.0, |a| retained[a]);
                    for c in 0..n {
                        if Some(c) != alpha {
                            sampled[c] = if old_a > 0.0 { retained[c] / old_a * a } else { 0.0 };
                        }
                    }
                }
                // The reference caps the blend at 0.85: past that the carrier would stop picking
                // up paint entirely.
                let blend = self.settings.strength.min(0.85);
                let base = if sample_alpha16 > 0.0 { (1.0 - blend).powi(2) } else { (1.0 - self.settings.water).powi(2) };
                let effective = (base * dynamic).clamp(0.0, 1.0) * (1.0 - retention);
                let pixel = next.px_mut(x, y);
                for c in 0..n {
                    pixel[c] = (retained[c] + (sampled[c] - retained[c]) * effective).clamp(0.0, 1.0);
                }
            }
        }
        let rect = fp.rect.intersect(&work.rect);
        let mut carried = [0.0f32; MAX_CH];
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                let local_x = f64::from(x) + 0.5 - center.x + f64::from(side) * 0.5 - 0.5;
                let local_y = f64::from(y) + 0.5 - center.y + f64::from(side) * 0.5 - 0.5;
                sample_into(&next, local_x, local_y, &mut carried);
                let coverage = (fp.at(x, y) * fp.dab.mix_strength * self.settings.concentration * self.settings.output_strength).clamp(0.0, 1.0);
                over_carried(work.px_mut(x, y), &carried[..n], alpha, coverage, self.pigment);
            }
        }
        // As in `feedback_dab`: the carrier swaps buffers with the build scratch instead of
        // allocating the brush's area every dab (every pixel is written below).
        if let Some(old) = self.carrier.replace(next) {
            self.next = old;
        }
        self.carrier_radius = radius;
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

/// Whether a dab of `width` × `width` pixels has enough independent rows for the thread pool.
/// Below it the pool costs more than the rows it splits (the web has no pool at all).
fn dab_rows_parallel(width: usize) -> bool {    const MIN_PIXELS: usize = 8 * 1024;
    #[cfg(not(target_arch = "wasm32"))]
    {
        width * width >= MIN_PIXELS
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (width, MIN_PIXELS);
        false
    }
}

/// Per-dab transport timings, off unless `PC_TRANSPORT_DEBUG` is set.
fn debug_transport() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PC_TRANSPORT_DEBUG").is_some())
}

/// Bilinear sample of `region` at (`x`, `y`) into `out`, no allocation.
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

fn premultiplied_into(pixel: &mut [f32], alpha: Option<usize>) {
    if let Some(a) = alpha {
        let pa = pixel[a];
        for (c, v) in pixel.iter_mut().enumerate() {
            if c != a {
                *v *= pa;
            }
        }
    }
}

/// `smoothstep(0, 0.02, x)` from C3's displacement weight: below the first 2 % the move fades in
/// instead of teleporting a whole carrier.
fn displacement_ramp(x: f32) -> f32 {
    let t = (x / 0.02).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// C3's `displacementTransportResult`, on premultiplied pixels. Moves the layer's colour by the
/// dab's travel while keeping coverage stable: opaque pixels follow the moved sample, partially
/// transparent pixels keep their alpha and only shift their colour, and empty pixels can only be
/// filled to the moved sample's coverage (never above half without existing paint).
fn displacement_transport(destination: &mut [f32], moved: &[f32], alpha: Option<usize>, amount: f32) {
    let amount = amount.clamp(0.0, 1.0);
    if amount <= 0.0001 {
        return;
    }
    let n = destination.len().min(MAX_CH).min(moved.len());
    let weight = amount * displacement_ramp(amount);
    let Some(a) = alpha.filter(|a| *a < n) else {
        for c in 0..n {
            destination[c] += (moved[c] - destination[c]) * weight;
        }
        return;
    };
    let da = destination[a];
    let ma = moved[a];
    let mixed_a = da + (ma - da) * weight;
    let mut mixed = [0.0f32; MAX_CH];
    for c in 0..n {
        mixed[c] = destination[c] + (moved[c] - destination[c]) * weight;
    }
    mixed[a] = mixed_a;
    // Half-transparent paint is a glazed shape: keep its alpha, move only its straight colour.
    if da > 0.002 && da < 0.5 {
        for c in 0..n {
            if c != a {
                let ds = destination[c] / da;
                let ms = if ma > 0.01 { moved[c] / ma } else { ds };
                mixed[c] = (ds + (ms - ds) * weight) * da;
            }
        }
        mixed[a] = da;
        destination[..n].copy_from_slice(&mixed[..n]);
        return;
    }
    let carried_cap = if da > 0.002 { da.min(1.0) } else { 1.0 };
    let coverage = (ma.min(carried_cap) * displacement_ramp(amount)).clamp(0.0, 1.0);
    let ceiling = da.max(coverage);
    if mixed[a] > ceiling + 0.0001 {
        let sa = mixed[a].max(1e-6);
        for c in 0..n {
            if c != a {
                mixed[c] = mixed[c] / sa * ceiling;
            }
        }
        mixed[a] = ceiling;
    } else if da <= 0.002 && mixed[a] + 0.0001 < coverage {
        if coverage <= 0.5 {
            let sa = mixed[a].max(1e-6);
            for c in 0..n {
                if c != a {
                    mixed[c] = mixed[c] / sa * coverage;
                }
            }
            mixed[a] = coverage;
        } else {
            return;
        }
    }
    destination[..n].copy_from_slice(&mixed[..n]);
}

/// C3's `displacementTint`: pull the moved colour toward the carrier's straight colour. Coverage
/// (alpha) is left exactly as the transport found it — the carrier is a colour source, not paint.
fn displacement_tint(destination: &mut [f32], carried: &[f32], alpha: Option<usize>, weight: f32) {
    let n = destination.len().min(MAX_CH).min(carried.len());
    let weight = weight.clamp(0.0, 1.0);
    if weight <= 0.0 {
        return;
    }
    let Some(a) = alpha.filter(|a| *a < n) else {
        for c in 0..n {
            destination[c] += (carried[c] - destination[c]) * weight;
        }
        return;
    };
    let da = destination[a];
    let ca = carried[a];
    if da <= 0.0001 || ca <= 0.0001 {
        return;
    }
    for c in 0..n {
        if c != a {
            let ds = destination[c] / da;
            let cs = (carried[c] / ca).clamp(0.0, 1.0);
            destination[c] = (ds + (cs - ds) * weight) * da;
        }
    }
}

fn over_carried(destination: &mut [f32], carried: &[f32], alpha: Option<usize>, coverage: f32, pigment: f32) {
    let da = alpha.map_or(1.0, |a| destination[a]);
    let sa = alpha.map_or(1.0, |a| carried[a]) * coverage;
    if sa <= 0.0 {
        return;
    }
    let result_a = sa + da * (1.0 - sa);
    let n = destination.len().min(MAX_CH);
    let mut old = [0.0f32; MAX_CH];
    old[..n].copy_from_slice(&destination[..n]);
    for c in 0..destination.len() {
        if Some(c) != alpha {
            destination[c] = (carried[c] * coverage + destination[c] * da * (1.0 - sa)) / result_a.max(1e-6);
        }
    }
    if alpha == Some(3) && destination.len() == 4 && pigment > 0.0 {
        let source_a = carried[3];
        let source = [carried[0] / source_a, carried[1] / source_a, carried[2] / source_a, source_a];
        let result = crate::pigment::paint(
            [destination[0], destination[1], destination[2], result_a],
            [old[0], old[1], old[2], da],
            source,
            sa / result_a.max(1e-6),
            pigment,
        );
        destination.copy_from_slice(&result);
    }
    if let Some(a) = alpha {
        destination[a] = result_a;
    }
}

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
        let dab = Dab { mix_strength: 0.6, mix_length: 0.5, blur_strength: 0.0, ..Dab::round(Point::new(x, 2.0), 1.0, 1.0) };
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
    fn pattern_region() -> Region {
        // Opaque red left of x=6, blue right: a moved dab must carry the boundary with it.
        let mut r = Region::new(Rect::new(0, 0, 20, 5), 4);
        for y in 0..5 {
            for x in 0..20 {
                r.px_mut(x, y).copy_from_slice(if x < 6 { &[1., 0., 0., 1.] } else { &[0., 0., 1., 1.] });
            }
        }
        r
    }
    fn wide_footprint(x: f64, index: usize) -> Footprint {
        let dab = Dab { mix_strength: 0.6, mix_length: 0.5, blur_strength: 0.0, ..Dab::round(Point::new(x, 2.0), 3.0, 1.0) };
        crate::retouch::footprint(&dab, index, 1.0)
    }
    #[test]
    fn v1_displaces_the_pattern_forward_and_v2_carries_color_without_erasing() {
        // C3's displacement: a dab at 8 that travelled 4 px reads the layer 4 px behind it, so the
        // red/blue boundary at x=6 lands at x=10.
        let b = BrushSettings { mix_settings: BrushMixSettings { enabled: true, strength: 0.6, ..Default::default() }, ..Default::default() };
        let mut transport = Transport::new(&b, Some(3));
        let mut a = pattern_region();
        transport.dab(&mut a, &wide_footprint(4., 0));
        transport.dab(&mut a, &wide_footprint(8., 1));
        assert!(a.px(9, 2)[0] > 0.3, "the red side moved right with the dab: {:?}", a.px(9, 2));
        assert!(a.px(11, 2)[2] > 0.3, "and the blue side follows: {:?}", a.px(11, 2));
        let mut b = b;
        b.mix_settings.algorithm = MixAlgorithm::V2;
        let mut transport = Transport::new(&b, Some(3));
        let mut a = paint_region();
        transport.dab(&mut a, &footprint(2., 0));
        transport.dab(&mut a, &footprint(5., 1));
        assert!(a.px(4, 2)[3] > 0.);
        assert_eq!(a.px(2, 2)[3], 1.);
        assert!(a.px(4, 2)[2] > 0.99);
    }
    #[test]
    fn v1_plans_the_exact_dab_travel_for_displacement() {
        // C3's `smudgeDisplacementOffset`: the layer under a dab moves by the distance the
        // pointer travelled, not by the carrier's retention radius.
        let b = BrushSettings { mix_settings: BrushMixSettings { enabled: true, strength: 0.8, ..Default::default() }, ..Default::default() };
        let mut transport = Transport::new(&b, Some(3));
        let first = transport.feedback_plan(&footprint(4., 0));
        assert_eq!(first.shift, [0.0, 0.0], "the first dab has not travelled yet");
        let second = transport.feedback_plan(&footprint(8., 1));
        assert_eq!(second.shift, [4.0, 0.0], "a 4 px move displaces the layer by 4 px");
        // The move blends colour without inventing coverage: an empty destination takes the moved
        // sample's straight colour at the sample's own alpha.
        let mut dst = [0.0, 0.0, 0.0, 0.0];
        let moved = [0.2, 0.1, 0.0, 0.6];
        displacement_transport(&mut dst, &moved, Some(3), 1.0);
        assert!((dst[3] - 0.6).abs() < 1e-5, "{dst:?}");
        assert!((dst[0] - 0.2).abs() < 1e-5, "{dst:?}");
        // An opaque destination follows the moved colour exactly at full amount.
        let mut dst = [0.7, 0.2, 0.1, 1.0];
        let moved = [0.1, 0.5, 0.3, 1.0];
        displacement_transport(&mut dst, &moved, Some(3), 1.0);
        assert!((dst[0] - 0.1).abs() < 1e-5 && (dst[1] - 0.5).abs() < 1e-5, "{dst:?}");
    }

    #[test]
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
