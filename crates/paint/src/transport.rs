//! Sequential C3 transport, with independent state for each brush lane.
use photocraft_geom::{Point, Rect};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::brush::{BrushSettings, Dynamic};
use crate::retouch::{Footprint, Region, Smudge};

/// Scale from the panel's 0..1 mixing strength (shown as 0..100 %) to [`crate::Dab::mix_strength`].
/// The slider stays 0..100 % but its top is 10× the old reference unit, so a semi-transparent dab
/// (low flow, soft edge) can still reach full mixing strength: the per-dab coverage products are
/// clamped to 1 where they lay colour down.
pub const MIX_STRENGTH_SCALE: f32 = 10.0;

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
    legacy: Smudge,
    previous: Option<Point>,
    carrier: Option<Region>,
    carrier_radius: f32,
    spacing: f32,
    pigment: f32,
    /// A previous carrier region, reused as the next dab's scratch instead of allocating.
    scratch: Option<Region>,
    /// Pre-blur copy of the dab's footprint (plus the kernel's support), reused across dabs.
    blur_snapshot: Option<Region>,
    /// V3 pickup: pre-dab copy of the dab footprint plus the carry reach, reused across dabs.
    pickup_snapshot: Option<Region>,
}

/// Native channels in a paint surface are at most 4; the stack buffers cover 8 for safety.
const MAX_CHANNELS: usize = 8;

impl Transport {
    pub fn new(brush: &BrushSettings, alpha: Option<usize>) -> Self {
        Self {
            settings: brush.mix_settings.clone(),
            alpha,
            legacy: Smudge::new(1.0, None, brush.size).with_alpha(alpha),
            previous: None,
            carrier: None,
            carrier_radius: 0.0,
            spacing: brush.spacing,
            pigment: brush.pigment_mix_strength,
            scratch: None,
            blur_snapshot: None,
            pickup_snapshot: None,
        }
    }

    pub fn dab(&mut self, work: &mut Region, fp: &Footprint) {
        self.smudge_dab(work, fp);
        self.blur_dab(work, fp);
    }

    /// Smudge precedes colour deposition; blur follows it.
    pub(crate) fn smudge_dab(&mut self, work: &mut Region, fp: &Footprint) {
        let dest = work.rect;
        self.smudge_dab_in(work, fp, dest);
    }

    /// [`Transport::smudge_dab`] over `dest` while `work` may cover a larger window.
    pub(crate) fn smudge_dab_in(&mut self, work: &mut Region, fp: &Footprint, dest: Rect) {
        if work.rect.is_empty() || work.ch == 0 {
            return;
        }
        let settings = &self.settings;
        if settings.enabled && settings.smudge_enabled && fp.dab.mix_strength > 0.0001 {
            match settings.algorithm {
                MixAlgorithm::V1 => {
                    self.legacy.strength = fp.dab.mix_strength;
                    self.legacy.dab_in(work, fp, dest);
                }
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

    fn pickup_dab(&mut self, work: &mut Region, fp: &Footprint) {
        let center = fp.dab.center;
        let previous = self.previous.unwrap_or(center);
        let (dx, dy) = (center.x - previous.x, center.y - previous.y);
        let distance = dx.hypot(dy);
        let push = distance.min(f64::from(2.0 * fp.dab.radius * self.spacing.max(0.01))) * f64::from((0.18 + fp.dab.mix_length * 1.45).min(1.0));
        let (ox, oy) = if distance > 0.0001 { (-dx / distance * push, -dy / distance * push) } else { (0.0, 0.0) };
        let rect = fp.rect.intersect(&work.rect);
        if rect.is_empty() {
            return;
        }
        let alpha = self.alpha.filter(|a| *a < work.ch);
        // Only the dab rectangle, shifted by the carry, is sampled. Clamping against the same
        // `work.rect` at the borders keeps this identical to a full snapshot. The snapshot region is
        // reused from dab to dab, so a stroke no longer allocates and copies a fresh crop per dab.
        let pad = push.abs().ceil() as i32 + 2;
        let bounds = fp.rect.inflate(pad).intersect(&work.rect);
        let mut snapshot = self.pickup_snapshot.take().unwrap_or_else(|| Region::new(bounds, work.ch));
        copy_region(&mut snapshot, work, bounds);
        let ch = work.ch;
        let w = work.width();
        let pigment = self.pigment;
        let strength = fp.dab.mix_strength;
        let sr = snapshot.rect;
        let sw = snapshot.width();
        let sw_ch = sw * ch;
        let fast = ch == 4 && alpha == Some(3) && pigment <= 0.0;
        if fast {
            // Bilinear geometry only depends on the column / row: for the interior the fractions
            // are constant and both indices advance by one pixel, so tabulate them once per dab.
            let cols: Vec<(usize, usize, f32)> = (rect.x0..rect.x1)
                .map(|x| {
                    let c = (f64::from(x) + ox).clamp(f64::from(sr.x0), f64::from(sr.x1 - 1));
                    let fl = c.floor();
                    let ix = fl as i32;
                    let jx = (ix + 1).min(sr.x1 - 1);
                    (ix as usize, jx as usize, (c - fl) as f32)
                })
                .collect();
            let rows: Vec<(usize, usize, f32)> = (rect.y0..rect.y1)
                .map(|y| {
                    let c = (f64::from(y) + oy).clamp(f64::from(sr.y0), f64::from(sr.y1 - 1));
                    let fl = c.floor();
                    let iy = fl as i32;
                    let jy = (iy + 1).min(sr.y1 - 1);
                    (iy as usize, jy as usize, (c - fl) as f32)
                })
                .collect();
            let flip: Vec<(usize, usize, f32)> = cols.iter().map(|&(a, b, f)| ((a - sr.x0 as usize) * 4, (b - sr.x0 as usize) * 4, f)).collect();
            let fw = fp.rect.width() as usize;
            let cov_base = (rect.x0 - fp.rect.x0) as usize;
            let row0 = (rect.y0 - work.rect.y0) as usize;
            let row1 = (rect.y1 - work.rect.y0) as usize;
            let snap = snapshot.data.as_slice();
            let stride = w * 4;
            let process = |xi_row: usize, row_data: &mut [f32]| {
                let y = rect.y0 + xi_row as i32;
                let (ya, yb, fy) = rows[xi_row];
                let gy = 1.0 - fy;
                let r0 = (ya - sr.y0 as usize) * sw_ch;
                let r1 = (yb - sr.y0 as usize) * sw_ch;
                let cov_row = &fp.cov[(y - fp.rect.y0) as usize * fw + cov_base..][..cols.len()];
                let mut out = 0usize;
                for (k, &(xa, xb, fx)) in flip.iter().enumerate() {
                    let cov = cov_row[k];
                    let off = out;
                    out += 4;
                    if cov <= 0.0 {
                        continue;
                    }
                    let coverage = (cov * strength).clamp(0.0, 1.0);
                    if coverage <= 0.0 {
                        continue;
                    }
                    let mut s = [0.0f32; 4];
                    for i in 0..4 {
                        let a = snap[r0 + xa + i];
                        let b = snap[r0 + xb + i];
                        let c = snap[r1 + xa + i];
                        let d = snap[r1 + xb + i];
                        s[i] = (a + (b - a) * fx) * gy + (c + (d - c) * fx) * fy;
                    }
                    let dest = &mut row_data[off..off + 4];
                    let source_alpha = s[3];
                    let old_alpha = dest[3];
                    let carried_alpha = coverage.min(source_alpha);
                    let result_alpha = old_alpha.max(carried_alpha + old_alpha * (1.0 - carried_alpha));
                    let weight = (coverage * source_alpha).clamp(0.0, 1.0);
                    for c in 0..3 {
                        dest[c] += (s[c] - dest[c]) * weight;
                    }
                    dest[3] = result_alpha;
                }
            };
            let data = &mut work.data[row0 * stride..row1 * stride];
            if (row1 - row0) * cols.len() >= 16384 {
                data.par_chunks_mut(stride).enumerate().for_each(|(i, row)| process(i, row));
            } else {
                for (i, row) in data.chunks_mut(stride).enumerate() {
                    process(i, row);
                }
            }
            self.pickup_snapshot = Some(snapshot);
            return;
        }
        let row0 = (rect.y0 - work.rect.y0) as usize;
        let row1 = (rect.y1 - work.rect.y0) as usize;
        work.data
            .par_chunks_mut(w * ch)
            .enumerate()
            .skip(row0)
            .take(row1 - row0)
            .for_each(|(row, row_data)| {
                let y = work.rect.y0 + row as i32;
                let mut source = [0.0f32; MAX_CHANNELS];
                let mut old = [0.0f32; MAX_CHANNELS];
                for x in rect.x0..rect.x1 {
                    let xx = (x - work.rect.x0) as usize;
                    let destination = &mut row_data[xx * ch..(xx + 1) * ch];
                    sample_into(&snapshot, f64::from(x) + ox, f64::from(y) + oy, &mut source[..ch]);
                    let coverage = (fp.at(x, y) * fp.dab.mix_strength).clamp(0.0, 1.0);
                    let source_alpha = alpha.map_or(1.0, |a| source[a]);
                    let old_alpha = alpha.map_or(1.0, |a| destination[a]);
                    let carried_alpha = coverage.min(source_alpha);
                    let result_alpha = old_alpha.max(carried_alpha + old_alpha * (1.0 - carried_alpha));
                    let weight = (coverage * source_alpha).clamp(0.0, 1.0);
                    old[..ch].copy_from_slice(destination);
                    for c in 0..ch {
                        if Some(c) != alpha {
                            destination[c] += (source[c] - destination[c]) * weight;
                        }
                    }
                    if alpha == Some(3) && ch == 4 && pigment > 0.0 {
                        let normal = [destination[0], destination[1], destination[2], result_alpha];
                        let result = crate::pigment::paint(
                            normal,
                            [old[0], old[1], old[2], old_alpha],
                            [source[0], source[1], source[2], source_alpha],
                            weight,
                            pigment,
                        );
                        destination.copy_from_slice(&result);
                    }
                    if let Some(a) = alpha {
                        destination[a] = result_alpha;
                    }
                }
            });
        self.pickup_snapshot = Some(snapshot);
    }

    fn sai_dab(&mut self, work: &mut Region, fp: &Footprint) {
        let radius = fp.dab.radius.max(0.5);
        let side = ((radius * 2.0).ceil() as i32).max(1);
        let local = photocraft_geom::Rect::new(0, 0, side, side);
        let ch = work.ch;
        let mut next = self.scratch.take().unwrap_or_else(|| Region::new(local, ch));
        next.rect = local;
        next.ch = ch;
        let next_len = (side * side) as usize * ch;
        if next.data.len() != next_len {
            next.data.resize(next_len, 0.0);
        }
        let alpha = self.alpha.filter(|a| *a < ch);
        let center = fp.dab.center;
        let spatial_step = self.previous.map_or(0.0, |p| (center.x - p.x).hypot(center.y - p.y) as f32 / (radius * 2.0).max(1.0));
        let stretch = fp.dab.mix_length.clamp(0.0, 1.0);
        let retention = sai_stretch_retention(stretch, self.settings.quality, spatial_step);
        // The pressure curve is the strength itself: its fraction of the full scale drives both
        // how much carrier colour is laid down (pass 2) and how much fresh canvas it picks up.
        let strength = (fp.dab.mix_strength / MIX_STRENGTH_SCALE).clamp(0.0, 1.0);
        let water = self.settings.water;
        // These depend only on the stroke settings, not on the pixel.
        let effective_strength = ((1.0 - strength).powi(2) * (1.0 - retention)).clamp(0.0, 1.0);
        let effective_water = (((1.0 - water).powi(2) * strength).clamp(0.0, 1.0)) * (1.0 - retention);
        let side_f = f64::from(side);
        let half = side_f * 0.5;
        // ---- Pass 1: rebuild the carrier from the surface under the dab. ----
        // Both samples are affine in the column / row, so the bilinear taps (floor index, fraction,
        // both neighbour offsets) are tabulated once per dab with the same coordinate expressions
        // the per-pixel sampler used. The inner loops then do four reads and three arithmetic ops
        // per channel instead of a clamp + floor + division each.
        let wr = work.rect;
        let ww = work.width() as usize;
        let wstride = ww * ch;
        let work_cols = axis_table(side, wr.x0, wr.x1 - 1, ch, |x| {
            let dx = f64::from(x) + 0.5 - half;
            center.x + dx - 0.5
        });
        let work_rows = axis_table(side, wr.y0, wr.y1 - 1, wstride, |y| {
            let dy = f64::from(y) + 0.5 - half;
            center.y + dy - 0.5
        });
        let carrier_tables = self.carrier.as_ref().map(|c| {
            let scale = self.carrier_radius / radius;
            let cr = c.rect;
            let cw = cr.width() as f64;
            let chh = cr.height() as f64;
            let cstride = c.width() * ch;
            let cols = axis_table(side, cr.x0, cr.x1 - 1, ch, |x| {
                let dx = f64::from(x) + 0.5 - half;
                dx * f64::from(scale) + cw * 0.5 - 0.5
            });
            let rows = axis_table(side, cr.y0, cr.y1 - 1, cstride, |y| {
                let dy = f64::from(y) + 0.5 - half;
                dy * f64::from(scale) + chh * 0.5 - 0.5
            });
            (&c.data, cols, rows)
        });
        let work_data = work.data.as_slice();
        let parallel_p1 = (side as usize) * (side as usize) >= 16384;
        let fast4 = ch == 4;
        if fast4 {
            let build_row = |row: usize, next_row: &mut [f32]| {
                let (ya, yb, fy) = work_rows[row];
                let gy = 1.0 - fy;
                let (cya, cyb, cfy) = match &carrier_tables {
                    Some((_, _, crows)) => crows[row],
                    None => (0, 0, 0.0),
                };
                for x in 0..side as usize {
                    let (xa, xb, fx) = work_cols[x];
                    let raw = bilinear4(work_data, ya + xa, ya + xb, yb + xa, yb + xb, fx, gy, fy);
                    let mut prem = raw;
                    if let Some(a) = alpha {
                        let av = raw[a];
                        for c in 0..4 {
                            if c != a {
                                prem[c] = raw[c] * av;
                            }
                        }
                    }
                    let retained = match &carrier_tables {
                        Some((cdata, cols, _)) => {
                            let (cxa, cxb, cfx) = cols[x];
                            bilinear4(cdata, cya + cxa, cya + cxb, cyb + cxa, cyb + cxb, cfx, 1.0 - cfy, cfy)
                        }
                        None => raw,
                    };
                    let a = alpha.map_or(1.0, |a| prem[a]);
                    let sample_alpha16 = (a.clamp(0.0, 1.0) * 65535.0).floor();
                    if sample_alpha16 == 0.0 {
                        let old_a = alpha.map_or(1.0, |a| retained[a]);
                        for c in 0..4 {
                            if Some(c) != alpha {
                                prem[c] = if old_a > 0.0 { retained[c] / old_a * a } else { 0.0 };
                            }
                        }
                    }
                    let effective = if sample_alpha16 > 0.0 { effective_strength } else { effective_water };
                    let pixel = &mut next_row[x * 4..(x + 1) * 4];
                    for c in 0..4 {
                        pixel[c] = (retained[c] + (prem[c] - retained[c]) * effective).clamp(0.0, 1.0);
                    }
                }
            };
            if parallel_p1 {
                next.data.par_chunks_mut(side as usize * 4).enumerate().for_each(|(row, next_row)| build_row(row, next_row));
            } else {
                for (row, next_row) in next.data.chunks_mut(side as usize * 4).enumerate() {
                    build_row(row, next_row);
                }
            }
        } else {
            let build_row = |row: usize, next_row: &mut [f32]| {
                let (ya, yb, fy) = work_rows[row];
                let gy = 1.0 - fy;
                for x in 0..side as usize {
                    let (xa, xb, fx) = work_cols[x];
                    let mut raw = [0.0f32; MAX_CHANNELS];
                    bilinear_taps(work_data, ya, yb, xa, xb, fx, gy, fy, &mut raw[..ch]);
                    let mut prem = raw;
                    if let Some(a) = alpha {
                        let av = raw[a];
                        for c in 0..ch {
                            if c != a {
                                prem[c] = raw[c] * av;
                            }
                        }
                    }
                    let mut retained = [0.0f32; MAX_CHANNELS];
                    if let Some((cdata, cols, rows)) = &carrier_tables {
                        let (cxa, cxb, cfx) = cols[x];
                        let (cya, cyb, cfy) = rows[row];
                        bilinear_taps(cdata, cya, cyb, cxa, cxb, cfx, 1.0 - cfy, cfy, &mut retained[..ch]);
                    } else {
                        retained[..ch].copy_from_slice(&raw[..ch]);
                    }
                    let a = alpha.map_or(1.0, |a| prem[a]);
                    let sample_alpha16 = (a.clamp(0.0, 1.0) * 65535.0).floor();
                    if sample_alpha16 == 0.0 {
                        let old_a = alpha.map_or(1.0, |a| retained[a]);
                        for c in 0..ch {
                            if Some(c) != alpha {
                                prem[c] = if old_a > 0.0 { retained[c] / old_a * a } else { 0.0 };
                            }
                        }
                    }
                    let effective = if sample_alpha16 > 0.0 { effective_strength } else { effective_water };
                    let pixel = &mut next_row[x * ch..(x + 1) * ch];
                    for c in 0..ch {
                        pixel[c] = (retained[c] + (prem[c] - retained[c]) * effective).clamp(0.0, 1.0);
                    }
                }
            };
            if parallel_p1 {
                next.data.par_chunks_mut(side as usize * ch).enumerate().for_each(|(row, next_row)| build_row(row, next_row));
            } else {
                for (row, next_row) in next.data.chunks_mut(side as usize * ch).enumerate() {
                    build_row(row, next_row);
                }
            }
        }
        // ---- Pass 2: lay the new carrier down over the dab footprint. ----
        let rect = fp.rect.intersect(&work.rect);
        let pigment = self.pigment;
        let concentration = self.settings.concentration;
        let output_strength = self.settings.output_strength;
        let mix_strength = fp.dab.mix_strength;
        let next_data = next.data.as_slice();
        let nstride = side as usize * ch;
        let cols = axis_table(rect.width() as i32, 0, side - 1, ch, |x| {
            let x = rect.x0 + x;
            f64::from(x) + 0.5 - center.x + half - 0.5
        });
        let rows = axis_table(rect.height() as i32, 0, side - 1, nstride, |y| {
            let y = rect.y0 + y;
            f64::from(y) + 0.5 - center.y + half - 0.5
        });
        let fw = fp.rect.width() as usize;
        let cov_base = (rect.x0 - fp.rect.x0) as usize;
        let cov_y0 = (rect.y0 - fp.rect.y0) as usize;
        let width = rect.width() as usize;
        let fast = ch == 4 && alpha == Some(3) && pigment <= 0.0;
        let row0 = (rect.y0 - work.rect.y0) as usize;
        let row1 = (rect.y1 - work.rect.y0) as usize;
        let data = &mut work.data[row0 * wstride..row1 * wstride];
        if fast {
            let process = |row: usize, row_data: &mut [f32]| {
                let (ya, yb, fy) = rows[row];
                let gy = 1.0 - fy;
                let cov_row = &fp.cov[(cov_y0 + row) * fw + cov_base..][..width];
                for x in 0..width {
                    let cov = cov_row[x];
                    if cov <= 0.0 {
                        continue;
                    }
                    let coverage = (cov * mix_strength * concentration * output_strength).clamp(0.0, 1.0);
                    if coverage <= 0.0 {
                        continue;
                    }
                    let (xa, xb, fx) = cols[x];
                    let carried = bilinear4(next_data, ya + xa, ya + xb, yb + xa, yb + xb, fx, gy, fy);
                    let sa = carried[3] * coverage;
                    if sa <= 0.0 {
                        continue;
                    }
                    let pixel = &mut row_data[x * 4..(x + 1) * 4];
                    let da = pixel[3];
                    let omsa = 1.0 - sa;
                    let result_a = sa + da * omsa;
                    let denom = result_a.max(1e-6);
                    pixel[0] = (carried[0] * coverage + pixel[0] * da * omsa) / denom;
                    pixel[1] = (carried[1] * coverage + pixel[1] * da * omsa) / denom;
                    pixel[2] = (carried[2] * coverage + pixel[2] * da * omsa) / denom;
                    pixel[3] = result_a;
                }
            };
            if (row1 - row0) * width >= 16384 {
                data.par_chunks_mut(wstride).enumerate().for_each(|(i, row_data)| process(i, row_data));
            } else {
                for (i, row_data) in data.chunks_mut(wstride).enumerate() {
                    process(i, row_data);
                }
            }
        } else {
            let process = |row: usize, row_data: &mut [f32]| {
                let (ya, yb, fy) = rows[row];
                let gy = 1.0 - fy;
                let cov_row = &fp.cov[(cov_y0 + row) * fw + cov_base..][..width];
                for x in 0..width {
                    let cov = cov_row[x];
                    if cov <= 0.0 {
                        continue;
                    }
                    let coverage = (cov * mix_strength * concentration * output_strength).clamp(0.0, 1.0);
                    if coverage <= 0.0 {
                        continue;
                    }
                    let (xa, xb, fx) = cols[x];
                    let mut carried = [0.0f32; MAX_CHANNELS];
                    bilinear_taps(next_data, ya, yb, xa, xb, fx, gy, fy, &mut carried[..ch]);
                    let pixel = &mut row_data[x * ch..(x + 1) * ch];
                    over_carried(pixel, &carried[..ch], alpha, coverage, pigment);
                }
            };
            if (row1 - row0) * width >= 16384 {
                data.par_chunks_mut(wstride).enumerate().for_each(|(i, row_data)| process(i, row_data));
            } else {
                for (i, row_data) in data.chunks_mut(wstride).enumerate() {
                    process(i, row_data);
                }
            }
        }
        self.scratch = self.carrier.take();
        self.carrier = Some(next);
        self.carrier_radius = radius;
    }

    fn blur(&mut self, work: &mut Region, fp: &Footprint) {
        let alpha = self.alpha.filter(|a| *a < work.ch);
        let radius = f64::from((fp.dab.radius * (0.18 + fp.dab.blur_strength * 0.82)).clamp(1.5, 127.0));
        let rect = fp.rect.intersect(&work.rect);
        if rect.is_empty() {
            return;
        }
        let work_ch = work.ch;
        let n = work_ch.min(MAX_CHANNELS);
        if n == 0 {
            return;
        }
        // Only the footprint plus the kernel's reach is needed as the pre-blur source; sampling
        // clamps to `work` bounds, and the support is wide enough that every tap a footprint pixel
        // can read stays inside this crop.
        let bounds = rect.inflate(radius.ceil() as i32 + 2).intersect(&work.rect);
        let mut snap = self.blur_snapshot.take().unwrap_or_else(|| Region::new(bounds, work_ch));
        copy_region(&mut snap, work, bounds);
        // The nine samples are a fixed weighted sum. Each axis' grid position (floor index and
        // fraction) only depends on the column / row, so they are tabulated once per dab: interior
        // pixels (the common case) then skip every clamp/floor/f64 conversion and read the
        // snapshot directly. Sample math and accumulation order match the scalar path exactly.
        const AXIS_OFFSETS: [f64; 5] = [0.0, -1.0, 1.0, -0.7, 0.7];
        const OFFSETS: [(usize, usize, f32); 9] = [
            (0, 0, 0.18),
            (0, 1, 0.14),
            (0, 2, 0.14),
            (1, 0, 0.14),
            (2, 0, 0.14),
            (3, 3, 0.10),
            (4, 3, 0.10),
            (3, 4, 0.10),
            (4, 4, 0.10),
        ];
        let target = self.settings.blur_color_target;
        let total = OFFSETS.iter().fold(0.0f32, |t, (_, _, w)| t + w);
        let inv_total = 1.0f32 / total;
        let (sx0, sy0, sw) = (snap.rect.x0, snap.rect.y0, snap.width());
        let sw_ch = sw * work_ch;
        let mut xs = Vec::with_capacity(rect.width() as usize);
        let (xlo, xhi) = (f64::from(snap.rect.x0), f64::from(snap.rect.x1 - 1));
        for x in rect.x0..rect.x1 {
            let (mut idx, f, fast) = blur_axis(x, radius, xlo, xhi, &AXIS_OFFSETS);
            for v in &mut idx {
                *v -= sx0;
            }
            xs.push(BlurAxis { idx, f, fast });
        }
        let mut ys = Vec::with_capacity(rect.height() as usize);
        let (ylo, yhi) = (f64::from(snap.rect.y0), f64::from(snap.rect.y1 - 1));
        for y in rect.y0..rect.y1 {
            let (mut idx, f, fast) = blur_axis(y, radius, ylo, yhi, &AXIS_OFFSETS);
            for v in &mut idx {
                *v -= sy0;
            }
            ys.push(BlurAxis { idx, f, fast });
        }
        let (wx0, wy0, ww) = (work.rect.x0, work.rect.y0, work.width());
        // Interior (unclamped) columns / rows share the same bilinear fractions for every pixel:
        // `frac(coord + offset * radius)` does not depend on the integer `coord`. Build a per-dab
        // plan with those constants and the column offsets so the row kernel needs no per-pixel
        // axis table; if the tables disagree (astronomically unlikely) fall back to per-pixel.
        let x_fast: Option<(i32, i32)> = {
            let mut range: Option<(usize, usize)> = None;
            for (i, a) in xs.iter().enumerate() {
                if a.fast {
                    range = Some(match range {
                        Some((lo, _)) => (lo, i + 1),
                        None => (i, i + 1),
                    });
                }
            }
            range.map(|(a, b)| (rect.x0 + a as i32, rect.x0 + b as i32))
        };
        let plan: Option<BlurPlan> = x_fast.and_then(|(fx0, fx1)| {
            let i0 = (fx0 - rect.x0) as usize;
            let i1 = (fx1 - rect.x0) as usize;
            let col_r = (fx0 - sx0) as isize;
            let mut dx = [0isize; 5];
            let mut fxv = [0.0f32; 5];
            for k in 0..5 {
                dx[k] = xs[i0].idx[k] as isize - col_r;
                fxv[k] = xs[i0].f[k];
            }
            for (i, xg) in xs.iter().enumerate().take(i1).skip(i0) {
                if !xg.fast {
                    return None;
                }
                let col = (rect.x0 + i as i32 - sx0) as isize;
                for k in 0..5 {
                    if xg.idx[k] as isize != col + dx[k] || xg.f[k] != fxv[k] {
                        return None;
                    }
                }
            }
            let jr = ys.iter().position(|a| a.fast)?;
            let fy = ys[jr].f;
            if ys.iter().any(|a| a.fast && a.f != fy) {
                return None;
            }
            Some(BlurPlan { dx, fx: fxv, fy })
        });
        let row0 = (rect.y0 - wy0) as usize;
        let rows = rect.height() as usize;
        let stride = ww * work_ch;
        let data = &mut work.data;
        let snap_data = &snap.data;
        data.par_chunks_mut(stride).enumerate().skip(row0).take(rows).for_each(|(row, row_data)| {
            let y = wy0 + row as i32;
            let yg = ys[(y - rect.y0) as usize];
            let snap_row = ((y - sy0) as usize) * sw_ch;
            let cov_row = &fp.cov[(y - fp.rect.y0) as usize * fp.rect.width() as usize..][..fp.rect.width() as usize];
            if let (Some(pl), Some((fx0, fx1))) = (plan.as_ref(), x_fast)
                && yg.fast
                && target.is_none()
            {
                let fast = BlurFast {
                    snap: snap_data,
                    dx: pl.dx,
                    fx: pl.fx,
                    fy: pl.fy,
                    alpha,
                    inv_total,
                    blur_strength: fp.dab.blur_strength,
                    cov_row,
                    cov_x0: fp.rect.x0,
                    sx0,
                    wx0,
                };
                let row_off = [
                    yg.idx[0] as usize * sw_ch,
                    yg.idx[1] as usize * sw_ch,
                    yg.idx[2] as usize * sw_ch,
                    yg.idx[3] as usize * sw_ch,
                    yg.idx[4] as usize * sw_ch,
                ];
                for x in rect.x0..fx0 {
                    let xx = (x - wx0) as usize;
                    let out = &mut row_data[xx * work_ch..(xx + 1) * work_ch];
                    blur_pixel_scalar(&snap, alpha, n, inv_total, x, y, radius, fp, out, work_ch);
                }
                let axis_zero = pl.fx[1] == 0.0 && pl.fx[2] == 0.0 && pl.fy[1] == 0.0 && pl.fy[2] == 0.0;
                if n == 4 && alpha == Some(3) {
                    if axis_zero {
                        blur_row_fast_rgba::<true>(&fast, &row_off, sw_ch, fx0, fx1, row_data);
                    } else {
                        blur_row_fast_rgba::<false>(&fast, &row_off, sw_ch, fx0, fx1, row_data);
                    }
                } else {
                    match (n, axis_zero) {
                        (4, true) => blur_row_fast::<4, true>(&fast, &row_off, sw_ch, fx0, fx1, row_data),
                        (4, false) => blur_row_fast::<4, false>(&fast, &row_off, sw_ch, fx0, fx1, row_data),
                        (3, true) => blur_row_fast::<3, true>(&fast, &row_off, sw_ch, fx0, fx1, row_data),
                        (3, false) => blur_row_fast::<3, false>(&fast, &row_off, sw_ch, fx0, fx1, row_data),
                        (2, true) => blur_row_fast::<2, true>(&fast, &row_off, sw_ch, fx0, fx1, row_data),
                        (2, false) => blur_row_fast::<2, false>(&fast, &row_off, sw_ch, fx0, fx1, row_data),
                        (1, true) => blur_row_fast::<1, true>(&fast, &row_off, sw_ch, fx0, fx1, row_data),
                        (1, false) => blur_row_fast::<1, false>(&fast, &row_off, sw_ch, fx0, fx1, row_data),
                        _ => {
                            for x in fx0..fx1 {
                                let xx = (x - wx0) as usize;
                                let out = &mut row_data[xx * work_ch..(xx + 1) * work_ch];
                                blur_pixel_scalar(&snap, alpha, n, inv_total, x, y, radius, fp, out, work_ch);
                            }
                        }
                    }
                }
                for x in fx1..rect.x1 {
                    let xx = (x - wx0) as usize;
                    let out = &mut row_data[xx * work_ch..(xx + 1) * work_ch];
                    blur_pixel_scalar(&snap, alpha, n, inv_total, x, y, radius, fp, out, work_ch);
                }
                return;
            }
            for x in rect.x0..rect.x1 {
                if let Some(target) = target
                    && work_ch >= 3
                    && target[3] >= 0.0
                {
                    let p = snap.px(x, y);
                    let distance = ((p[0] - target[0]).powi(2) + (p[1] - target[1]).powi(2) + (p[2] - target[2]).powi(2)).sqrt();
                    if alpha.is_some_and(|a| p[a] <= 0.0001) || distance > target[3] {
                        continue;
                    }
                }
                let xx = (x - wx0) as usize;
                let out = &mut row_data[xx * work_ch..(xx + 1) * work_ch];
                let xg = xs[(x - rect.x0) as usize];
                if xg.fast && yg.fast {
                    let cov_x = (x - fp.rect.x0) as usize;
                    match n {
                        4 => blur_pixel_fast::<4>(snap_data, sw_ch, snap_row, sx0, x, &xg, &yg, alpha, inv_total, fp, cov_row, cov_x, out),
                        3 => blur_pixel_fast::<3>(snap_data, sw_ch, snap_row, sx0, x, &xg, &yg, alpha, inv_total, fp, cov_row, cov_x, out),
                        2 => blur_pixel_fast::<2>(snap_data, sw_ch, snap_row, sx0, x, &xg, &yg, alpha, inv_total, fp, cov_row, cov_x, out),
                        1 => blur_pixel_fast::<1>(snap_data, sw_ch, snap_row, sx0, x, &xg, &yg, alpha, inv_total, fp, cov_row, cov_x, out),
                        _ => blur_pixel_scalar(&snap, alpha, n, inv_total, x, y, radius, fp, out, work_ch),
                    }
                } else {
                    blur_pixel_scalar(&snap, alpha, n, inv_total, x, y, radius, fp, out, work_ch);
                }
            }
        });
        self.blur_snapshot = Some(snap);
    }
}

/// Per-dab constant bilinear geometry for interior pixels (see the plan built in `blur`).
struct BlurPlan {
    dx: [isize; 5],
    fx: [f32; 5],
    fy: [f32; 5],
}

/// Shared inputs of the fixed-channel-count interior row kernel.
struct BlurFast<'a> {
    snap: &'a [f32],
    dx: [isize; 5],
    fx: [f32; 5],
    fy: [f32; 5],
    alpha: Option<usize>,
    inv_total: f32,
    blur_strength: f32,
    cov_row: &'a [f32],
    cov_x0: i32,
    sx0: i32,
    wx0: i32,
}

/// One blurred pixel's final write. Shared by every fast path so their results stay bit-identical.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn blur_finish_n<const N: usize>(
    out: &mut [f32; N],
    old: &[f32; N],
    sum: &[f32; N],
    alpha: Option<usize>,
    cov: f32,
    blur_strength: f32,
) {
    let sampled_alpha = alpha.filter(|a| *a < N).map_or(1.0, |a| sum[a]);
    if sampled_alpha <= 0.0 {
        return;
    }
    let weight = (cov * blur_strength).clamp(0.0, 1.0);
    let old_alpha = alpha.filter(|a| *a < N).map_or(1.0, |a| old[a]);
    let result_alpha = old_alpha + (old_alpha.max(sampled_alpha) - old_alpha) * weight;
    let inv_sa = 1.0 / sampled_alpha;
    let inv_ra = 1.0 / result_alpha.max(1e-6);
    for c in 0..N {
        out[c] = if Some(c) == alpha {
            result_alpha
        } else {
            (old[c] * old_alpha * (1.0 - weight) + sum[c] * inv_sa * old_alpha.max(sampled_alpha) * weight) * inv_ra
        };
    }
}

/// Accumulate one bilinear tap (corner at `a0`, next column `+N`, next row `+sw_ch`) into `sum`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blur_tap<const N: usize>(
    snap: &[f32],
    a0: usize,
    sw_ch: usize,
    fx: f32,
    fy: f32,
    alpha: Option<usize>,
    weight: f32,
    sum: &mut [f32; N],
) {
    let mut a = [0.0f32; N];
    a.copy_from_slice(&snap[a0..a0 + N]);
    let mut b = [0.0f32; N];
    b.copy_from_slice(&snap[a0 + N..a0 + 2 * N]);
    let mut c = [0.0f32; N];
    c.copy_from_slice(&snap[a0 + sw_ch..a0 + sw_ch + N]);
    let mut d = [0.0f32; N];
    d.copy_from_slice(&snap[a0 + sw_ch + N..a0 + sw_ch + 2 * N]);
    let gy = 1.0 - fy;
    let mut tap = [0.0f32; N];
    for i in 0..N {
        tap[i] = (a[i] + (b[i] - a[i]) * fx) * gy + (c[i] + (d[i] - c[i]) * fx) * fy;
    }
    premultiply_tap(&mut tap, alpha);
    for i in 0..N {
        sum[i] += tap[i] * weight;
    }
}

/// One tap that lands on a whole pixel (both bilinear fractions are zero).
#[inline(always)]
fn blur_tap_single<const N: usize>(snap: &[f32], a0: usize, alpha: Option<usize>, weight: f32, sum: &mut [f32; N]) {
    let mut tap = [0.0f32; N];
    tap.copy_from_slice(&snap[a0..a0 + N]);
    premultiply_tap(&mut tap, alpha);
    for i in 0..N {
        sum[i] += tap[i] * weight;
    }
}

/// Load a four-channel RGBA pixel.
#[inline(always)]
fn load_rgba(snap: &[f32], off: usize) -> [f32; 4] {
    let mut a = [0.0f32; 4];
    a.copy_from_slice(&snap[off..off + 4]);
    a
}

/// One full bilinear tap for RGBA with alpha channel 3, premultiplied and weighted into `sum`.
#[inline(always)]
fn tap_rgba(snap: &[f32], a0: usize, sw_ch: usize, fx: f32, fy: f32, weight: f32, sum: &mut [f32; 4]) {
    let a = load_rgba(snap, a0);
    let b = load_rgba(snap, a0 + 4);
    let c = load_rgba(snap, a0 + sw_ch);
    let d = load_rgba(snap, a0 + sw_ch + 4);
    let gy = 1.0 - fy;
    let mut tap = [0.0f32; 4];
    for i in 0..4 {
        tap[i] = (a[i] + (b[i] - a[i]) * fx) * gy + (c[i] + (d[i] - c[i]) * fx) * fy;
    }
    let av = tap[3];
    sum[0] += tap[0] * av * weight;
    sum[1] += tap[1] * av * weight;
    sum[2] += tap[2] * av * weight;
    sum[3] += av * weight;
}

/// One whole-pixel tap for RGBA with alpha channel 3.
#[inline(always)]
fn tap_rgba_single(snap: &[f32], a0: usize, weight: f32, sum: &mut [f32; 4]) {
    let t = load_rgba(snap, a0);
    let av = t[3];
    sum[0] += t[0] * av * weight;
    sum[1] += t[1] * av * weight;
    sum[2] += t[2] * av * weight;
    sum[3] += av * weight;
}

/// Straight-line RGBA (alpha = channel 3) interior row kernel: the common 8-bit / 16-bit / f32
/// surface layout, with every tap and the finish step specialised to four channels.
#[allow(clippy::too_many_arguments)]
fn blur_row_fast_rgba<const AXIS_ZERO: bool>(
    f: &BlurFast,
    row_off: &[usize; 5],
    sw_ch: usize,
    x0: i32,
    x1: i32,
    out_row: &mut [f32],
) {
    let snap = f.snap;
    let count = (x1 - x0) as usize;
    let cov_base = (x0 - f.cov_x0) as usize;
    let out_base = (x0 - f.wx0) as usize * 4;
    let cov_slice = &f.cov_row[cov_base..cov_base + count];
    let out_slice = &mut out_row[out_base..out_base + count * 4];
    for (x, (cov, out_ch)) in (x0..x1).zip(cov_slice.iter().zip(out_slice.chunks_exact_mut(4))) {
        let cov = *cov;
        if cov <= 0.0 {
            continue;
        }
        let col = (x - f.sx0) as isize;
        let cc = (col + f.dx[0]) as usize * 4;
        let old = load_rgba(snap, row_off[0] + cc);
        let oa = old[3];
        let mut sum = [old[0] * oa * 0.18, old[1] * oa * 0.18, old[2] * oa * 0.18, oa * 0.18];
        let c1 = (col + f.dx[1]) as usize * 4;
        let c2 = (col + f.dx[2]) as usize * 4;
        let c3 = (col + f.dx[3]) as usize * 4;
        let c4 = (col + f.dx[4]) as usize * 4;
        if AXIS_ZERO {
            tap_rgba_single(snap, row_off[1] + cc, 0.14, &mut sum);
            tap_rgba_single(snap, row_off[2] + cc, 0.14, &mut sum);
            tap_rgba_single(snap, row_off[0] + c1, 0.14, &mut sum);
            tap_rgba_single(snap, row_off[0] + c2, 0.14, &mut sum);
        } else {
            tap_rgba(snap, row_off[1] + cc, sw_ch, f.fx[0], f.fy[1], 0.14, &mut sum);
            tap_rgba(snap, row_off[2] + cc, sw_ch, f.fx[0], f.fy[2], 0.14, &mut sum);
            tap_rgba(snap, row_off[0] + c1, sw_ch, f.fx[1], f.fy[0], 0.14, &mut sum);
            tap_rgba(snap, row_off[0] + c2, sw_ch, f.fx[2], f.fy[0], 0.14, &mut sum);
        }
        tap_rgba(snap, row_off[3] + c3, sw_ch, f.fx[3], f.fy[3], 0.10, &mut sum);
        tap_rgba(snap, row_off[3] + c4, sw_ch, f.fx[4], f.fy[3], 0.10, &mut sum);
        tap_rgba(snap, row_off[4] + c3, sw_ch, f.fx[3], f.fy[4], 0.10, &mut sum);
        tap_rgba(snap, row_off[4] + c4, sw_ch, f.fx[4], f.fy[4], 0.10, &mut sum);
        for v in &mut sum {
            *v *= f.inv_total;
        }
        let sa = sum[3];
        if sa <= 0.0 {
            continue;
        }
        let weight = (cov * f.blur_strength).clamp(0.0, 1.0);
        let ra = oa + (oa.max(sa) - oa) * weight;
        let inv_sa = 1.0 / sa;
        let inv_ra = 1.0 / ra.max(1e-6);
        let m = oa.max(sa);
        let out: &mut [f32; 4] = out_ch.try_into().unwrap();
        out[0] = (old[0] * oa * (1.0 - weight) + sum[0] * inv_sa * m * weight) * inv_ra;
        out[1] = (old[1] * oa * (1.0 - weight) + sum[1] * inv_sa * m * weight) * inv_ra;
        out[2] = (old[2] * oa * (1.0 - weight) + sum[2] * inv_sa * m * weight) * inv_ra;
        out[3] = ra;
    }
}

/// Interior columns of one row with a fixed channel count and per-dab constant tap geometry.
/// `AXIS_ZERO` skips the four axis taps' bilinear interpolation when both axis fractions are zero
/// (an integer blur radius, e.g. the 127px clamp on large brushes).
#[allow(clippy::too_many_arguments)]
fn blur_row_fast<const N: usize, const AXIS_ZERO: bool>(
    f: &BlurFast,
    row_off: &[usize; 5],
    sw_ch: usize,
    x0: i32,
    x1: i32,
    out_row: &mut [f32],
) {
    let snap = f.snap;
    let alpha = f.alpha;
    let count = (x1 - x0) as usize;
    let cov_base = (x0 - f.cov_x0) as usize;
    let out_base = (x0 - f.wx0) as usize * N;
    let cov_slice = &f.cov_row[cov_base..cov_base + count];
    let out_slice = &mut out_row[out_base..out_base + count * N];
    for (x, (cov, out_ch)) in (x0..x1).zip(cov_slice.iter().zip(out_slice.chunks_exact_mut(N))) {
        let cov = *cov;
        if cov <= 0.0 {
            continue;
        }
        let col = (x - f.sx0) as isize;
        let cc = (col + f.dx[0]) as usize * N;
        let mut old = [0.0f32; N];
        old.copy_from_slice(&snap[row_off[0] + cc..row_off[0] + cc + N]);
        let mut sum = [0.0f32; N];
        {
            let mut p = old;
            premultiply_tap(&mut p, alpha);
            for i in 0..N {
                sum[i] = p[i] * 0.18;
            }
        }
        // Vertical axis taps (ox = 0) and horizontal axis taps (oy = 0).
        let c1 = (col + f.dx[1]) as usize * N;
        let c2 = (col + f.dx[2]) as usize * N;
        let c3 = (col + f.dx[3]) as usize * N;
        let c4 = (col + f.dx[4]) as usize * N;
        if AXIS_ZERO {
            blur_tap_single::<N>(snap, row_off[1] + cc, alpha, 0.14, &mut sum);
            blur_tap_single::<N>(snap, row_off[2] + cc, alpha, 0.14, &mut sum);
            blur_tap_single::<N>(snap, row_off[0] + c1, alpha, 0.14, &mut sum);
            blur_tap_single::<N>(snap, row_off[0] + c2, alpha, 0.14, &mut sum);
        } else {
            blur_tap::<N>(snap, row_off[1] + cc, sw_ch, f.fx[0], f.fy[1], alpha, 0.14, &mut sum);
            blur_tap::<N>(snap, row_off[2] + cc, sw_ch, f.fx[0], f.fy[2], alpha, 0.14, &mut sum);
            blur_tap::<N>(snap, row_off[0] + c1, sw_ch, f.fx[1], f.fy[0], alpha, 0.14, &mut sum);
            blur_tap::<N>(snap, row_off[0] + c2, sw_ch, f.fx[2], f.fy[0], alpha, 0.14, &mut sum);
        }
        blur_tap::<N>(snap, row_off[3] + c3, sw_ch, f.fx[3], f.fy[3], alpha, 0.10, &mut sum);
        blur_tap::<N>(snap, row_off[3] + c4, sw_ch, f.fx[4], f.fy[3], alpha, 0.10, &mut sum);
        blur_tap::<N>(snap, row_off[4] + c3, sw_ch, f.fx[3], f.fy[4], alpha, 0.10, &mut sum);
        blur_tap::<N>(snap, row_off[4] + c4, sw_ch, f.fx[4], f.fy[4], alpha, 0.10, &mut sum);
        for v in &mut sum {
            *v *= f.inv_total;
        }
        let out: &mut [f32; N] = out_ch.try_into().unwrap();
        blur_finish_n(out, &old, &sum, alpha, cov, f.blur_strength);
    }
}

/// Per-column or per-row blur grid state: the snapshot index (relative to the snapshot origin) and
/// the bilinear fraction for each of the five unique kernel offsets.
#[derive(Clone, Copy, Default)]
struct BlurAxis {
    idx: [i32; 5],
    f: [f32; 5],
    fast: bool,
}

#[inline]
fn blur_axis(coord: i32, radius: f64, lo: f64, hi: f64, offsets: &[f64; 5]) -> ([i32; 5], [f32; 5], bool) {
    let mut idx = [0i32; 5];
    let mut f = [0.0f32; 5];
    let mut fast = true;
    for (k, off) in offsets.iter().enumerate() {
        let p = coord as f64 + off * radius;
        // Fast pixels are strictly inside the snapshot, so no clamp can reach them and the second
        // bilinear index is always `floor + 1` (in bounds).
        if !(p >= lo && p < hi) {
            fast = false;
        }
        let c = p.clamp(lo, hi);
        let fl = c.floor();
        idx[k] = fl as i32;
        f[k] = (c - fl) as f32;
    }
    (idx, f, fast)
}

#[inline(always)]
fn premultiply_tap<const N: usize>(tap: &mut [f32; N], alpha: Option<usize>) {
    if let Some(al) = alpha
        && al < N
    {
        let av = tap[al];
        for i in 0..N {
            if i != al {
                tap[i] *= av;
            }
        }
    }
}

/// One interior blur pixel with a fixed channel count: the nine taps are unrolled by offset
/// group (centre pixel, vertical/horizontal pairs, diagonals) with compile-time array loads.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn blur_pixel_fast<const N: usize>(
    snap: &[f32],
    sw_ch: usize,
    snap_row: usize,
    sx0: i32,
    x: i32,
    xg: &BlurAxis,
    yg: &BlurAxis,
    alpha: Option<usize>,
    inv_total: f32,
    fp: &Footprint,
    cov_row: &[f32],
    cov_x: usize,
    out: &mut [f32],
) {
    let cov = cov_row[cov_x];
    if cov <= 0.0 {
        return;
    }
    let load = |off: usize| -> [f32; N] {
        let mut a = [0.0f32; N];
        a.copy_from_slice(&snap[off..off + N]);
        a
    };
    let mut sum = [0.0f32; N];
    let mut tap = [0.0f32; N];
    // Centre tap: both fractions are zero, so the sample is the pixel itself; the same pixel is
    // the `old` value in the finish step, so it is loaded once.
    let old: [f32; N] = load(snap_row + (x - sx0) as usize * N);
    {
        let mut p = old;
        premultiply_tap(&mut p, alpha);
        for i in 0..N {
            sum[i] = p[i] * 0.18;
        }
    }
    // Vertical axis taps (ox = 0): fx = 0, so only the two rows matter.
    for &(yi, weight) in &[(1usize, 0.14f32), (2usize, 0.14f32)] {
        let fy = yg.f[yi];
        let gy = 1.0 - fy;
        let r0 = (yg.idx[yi] as usize) * sw_ch;
        let ix = (x - sx0) as usize * N;
        let a = load(r0 + ix);
        let c = load(r0 + sw_ch + ix);
        for i in 0..N {
            tap[i] = a[i] * gy + c[i] * fy;
        }
        premultiply_tap(&mut tap, alpha);
        for i in 0..N {
            sum[i] += tap[i] * weight;
        }
    }
    // Horizontal axis taps (oy = 0): fy = 0, so only two columns of the centre row matter.
    for &(xi, weight) in &[(1usize, 0.14f32), (2usize, 0.14f32)] {
        let ix = (xg.idx[xi] as usize) * N;
        let a = load(snap_row + ix);
        let b = load(snap_row + ix + N);
        let fx = xg.f[xi];
        for i in 0..N {
            tap[i] = a[i] + (b[i] - a[i]) * fx;
        }
        premultiply_tap(&mut tap, alpha);
        for i in 0..N {
            sum[i] += tap[i] * weight;
        }
    }
    // Diagonal taps.
    for &(xi, yi, weight) in &[(3usize, 3usize, 0.10f32), (4, 3, 0.10), (3, 4, 0.10), (4, 4, 0.10)] {
        let (fx, fy) = (xg.f[xi], yg.f[yi]);
        let gy = 1.0 - fy;
        let r0 = (yg.idx[yi] as usize) * sw_ch;
        let ix = (xg.idx[xi] as usize) * N;
        let a = load(r0 + ix);
        let b = load(r0 + ix + N);
        let c = load(r0 + sw_ch + ix);
        let d = load(r0 + sw_ch + ix + N);
        for i in 0..N {
            tap[i] = (a[i] + (b[i] - a[i]) * fx) * gy + (c[i] + (d[i] - c[i]) * fx) * fy;
        }
        premultiply_tap(&mut tap, alpha);
        for i in 0..N {
            sum[i] += tap[i] * weight;
        }
    }
    for v in &mut sum {
        *v *= inv_total;
    }
    let sampled_alpha = alpha.filter(|a| *a < N).map_or(1.0, |a| sum[a]);
    if sampled_alpha <= 0.0 {
        return;
    }
    let weight = (cov * fp.dab.blur_strength).clamp(0.0, 1.0);
    let old_alpha = alpha.filter(|a| *a < N).map_or(1.0, |a| old[a]);
    let result_alpha = old_alpha + (old_alpha.max(sampled_alpha) - old_alpha) * weight;
    let inv_sa = 1.0 / sampled_alpha;
    let inv_ra = 1.0 / result_alpha.max(1e-6);
    let out: &mut [f32; N] = (&mut out[..N]).try_into().unwrap();
    for c in 0..N {
        out[c] = if Some(c) == alpha {
            result_alpha
        } else {
            (old[c] * old_alpha * (1.0 - weight) + sum[c] * inv_sa * old_alpha.max(sampled_alpha) * weight) * inv_ra
        };
    }
}

/// Write one blurred pixel with the same formula as the scalar path.
#[allow(clippy::too_many_arguments)]
#[inline]
fn blur_finish(out: &mut [f32], old: &[f32], sum: &[f32], alpha: Option<usize>, n: usize, fp: &Footprint, x: i32, y: i32) {
    let sampled_alpha = alpha.filter(|a| *a < n).map_or(1.0, |a| sum[a]);
    if sampled_alpha <= 0.0 {
        return;
    }
    let weight = (fp.at(x, y) * fp.dab.blur_strength).clamp(0.0, 1.0);
    let old_alpha = alpha.filter(|a| *a < n).map_or(1.0, |a| old[a]);
    let result_alpha = old_alpha + (old_alpha.max(sampled_alpha) - old_alpha) * weight;
    let inv_sa = 1.0 / sampled_alpha;
    let inv_ra = 1.0 / result_alpha.max(1e-6);
    for c in 0..n {
        out[c] = if Some(c) == alpha {
            result_alpha
        } else {
            (old[c] * old_alpha * (1.0 - weight) + sum[c] * inv_sa * old_alpha.max(sampled_alpha) * weight) * inv_ra
        };
    }
}

/// The general per-pixel blur for footprint pixels near the snapshot's edge (clamped taps).
#[allow(clippy::too_many_arguments)]
fn blur_pixel_scalar(
    snap: &Region,
    alpha: Option<usize>,
    n: usize,
    inv_total: f32,
    x: i32,
    y: i32,
    radius: f64,
    fp: &Footprint,
    out: &mut [f32],
    work_ch: usize,
) {
    const OFFSETS: [(f64, f64, f32); 9] = [
        (0., 0., 0.18),
        (0., -1., 0.14),
        (0., 1., 0.14),
        (-1., 0., 0.14),
        (1., 0., 0.14),
        (-0.7, -0.7, 0.10),
        (0.7, -0.7, 0.10),
        (-0.7, 0.7, 0.10),
        (0.7, 0.7, 0.10),
    ];
    let mut sum = [0.0f32; MAX_CHANNELS];
    let mut tap = [0.0f32; MAX_CHANNELS];
    if fp.at(x, y) <= 0.0 {
        return;
    }
    for (ox, oy, weight) in OFFSETS {
        sample_premultiplied_into(snap, x as f64 + ox * radius, y as f64 + oy * radius, alpha, n, &mut tap);
        for c in 0..n {
            sum[c] += tap[c] * weight;
        }
    }
    for v in &mut sum[..n] {
        *v *= inv_total;
    }
    let old = &snap.px(x, y)[..n];
    let _ = work_ch;
    blur_finish(out, old, &sum[..n], alpha, n, fp, x, y);
}

pub fn sai_stretch_retention(stretch: f32, quality: f32, spatial_step: f32) -> f32 {
    if spatial_step <= 0.0 {
        return 1.0;
    }
    (1.0 - (1.0 - stretch.clamp(0.0, 1.0)).powi(2)).powf(32.0 * spatial_step / quality.max(1.0))
}

/// Per-column (or per-row) bilinear geometry for one dab: `(first, second, fraction)` offsets into
/// the sampled region's flat buffer, clamped to `lo..=hi` exactly like [`sample_into`]. Offsets are
/// in floats and already include the axis stride (1 pixel for columns, a row for rows).
fn axis_table(count: i32, lo: i32, hi: i32, stride: usize, coord: impl Fn(i32) -> f64) -> Vec<(usize, usize, f32)> {
    (0..count)
        .map(|i| {
            let c = coord(i).clamp(f64::from(lo), f64::from(hi));
            let fl = c.floor();
            let a = fl as i32;
            let b = (a + 1).min(hi);
            ((a - lo) as usize * stride, (b - lo) as usize * stride, (c - fl) as f32)
        })
        .collect()
}

/// Four-corner bilinear sample from a flat region using precomputed offsets. The expression order
/// matches [`sample_into`] so results are bit-identical.
#[inline]
fn bilinear_taps(data: &[f32], ra: usize, rb: usize, ca: usize, cb: usize, fx: f32, gy: f32, fy: f32, out: &mut [f32]) {
    for (i, v) in out.iter_mut().enumerate() {
        let a = data[ra + ca + i];
        let b = data[ra + cb + i];
        let c = data[rb + ca + i];
        let d = data[rb + cb + i];
        *v = (a + (b - a) * fx) * gy + (c + (d - c) * fx) * fy;
    }
}

/// RGBA fast path of [`bilinear_taps`]: fixed four channels so the loads and arithmetic unroll and
/// vectorise, with the same expression order.
#[inline(always)]
fn bilinear4(data: &[f32], ia: usize, ib: usize, ic: usize, id: usize, fx: f32, gy: f32, fy: f32) -> [f32; 4] {
    let a = &data[ia..ia + 4];
    let b = &data[ib..ib + 4];
    let c = &data[ic..ic + 4];
    let d = &data[id..id + 4];
    [
        (a[0] + (b[0] - a[0]) * fx) * gy + (c[0] + (d[0] - c[0]) * fx) * fy,
        (a[1] + (b[1] - a[1]) * fx) * gy + (c[1] + (d[1] - c[1]) * fx) * fy,
        (a[2] + (b[2] - a[2]) * fx) * gy + (c[2] + (d[2] - c[2]) * fx) * fy,
        (a[3] + (b[3] - a[3]) * fx) * gy + (c[3] + (d[3] - c[3]) * fx) * fy,
    ]
}

fn sample_into(region: &Region, x: f64, y: f64, out: &mut [f32]) {
    let x = x.clamp(f64::from(region.rect.x0), f64::from(region.rect.x1 - 1));
    let y = y.clamp(f64::from(region.rect.y0), f64::from(region.rect.y1 - 1));
    let (ix, iy) = (x.floor() as i32, y.floor() as i32);
    let (jx, jy) = ((ix + 1).min(region.rect.x1 - 1), (iy + 1).min(region.rect.y1 - 1));
    let (fx, fy) = ((x - x.floor()) as f32, (y - y.floor()) as f32);
    let (a, b, c, d) = (region.px(ix, iy), region.px(jx, iy), region.px(ix, jy), region.px(jx, jy));
    for (n, value) in out.iter_mut().enumerate() {
        *value = (a[n] + (b[n] - a[n]) * fx) * (1.0 - fy) + (c[n] + (d[n] - c[n]) * fx) * fy;
    }
}

/// Copy `bounds` from `src` into `dst`, reusing `dst`'s allocation.
fn copy_region(dst: &mut Region, src: &Region, bounds: Rect) {
    let n = src.ch;
    let w = bounds.width() as usize;
    let len = w * bounds.height() as usize * n;
    dst.rect = bounds;
    dst.ch = n;
    if dst.data.len() != len {
        dst.data.resize(len, 0.0);
    }
    for y in bounds.y0..bounds.y1 {
        let d = (y - bounds.y0) as usize * w * n;
        let s = ((y - src.rect.y0) as usize * src.width() + (bounds.x0 - src.rect.x0) as usize) * n;
        dst.data[d..d + w * n].copy_from_slice(&src.data[s..s + w * n]);
    }
}

/// Bilinear sample premultiplied by the sampled alpha, into a stack buffer (no per-tap allocation).
#[inline]
fn sample_premultiplied_into(region: &Region, x: f64, y: f64, alpha: Option<usize>, n: usize, out: &mut [f32; MAX_CHANNELS]) {
    let x = x.clamp(f64::from(region.rect.x0), f64::from(region.rect.x1 - 1));
    let y = y.clamp(f64::from(region.rect.y0), f64::from(region.rect.y1 - 1));
    let (ix, iy) = (x.floor() as i32, y.floor() as i32);
    let (jx, jy) = ((ix + 1).min(region.rect.x1 - 1), (iy + 1).min(region.rect.y1 - 1));
    let (fx, fy) = ((x - x.floor()) as f32, (y - y.floor()) as f32);
    let a = region.px(ix, iy);
    let b = region.px(jx, iy);
    let c = region.px(ix, jy);
    let d = region.px(jx, jy);
    for i in 0..n {
        out[i] = (a[i] + (b[i] - a[i]) * fx) * (1.0 - fy) + (c[i] + (d[i] - c[i]) * fx) * fy;
    }
    if let Some(al) = alpha.filter(|a| *a < n) {
        let av = out[al];
        for (i, v) in out[..n].iter_mut().enumerate() {
            if i != al {
                *v *= av;
            }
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
    let n = destination.len();
    let mut old = [0.0f32; MAX_CHANNELS];
    old[..n].copy_from_slice(destination);
    for c in 0..n {
        if Some(c) != alpha {
            destination[c] = (carried[c] * coverage + destination[c] * da * (1.0 - sa)) / result_a.max(1e-6);
        }
    }
    if alpha == Some(3) && n == 4 && pigment > 0.0 {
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

/// Strength fraction (0..1) of the mixing lane from the pressure curve. The curve's own Y value
/// is the strength, directly: there is no numeric strength field any more.
/// - Pen with the curve ticked: the curve value at the pen pressure.
/// - Unticked curve (or none): flat full strength, so switching pressure control off does not
///   switch mixing off.
/// - Mouse (no pressure): flat full strength.
/// - No curve stored yet: the reference bell.
pub fn mix_pressure_value(curve: Option<&crate::pigment_material::SignedCurve>, pressure: f32, is_pen: bool) -> f32 {
    if !is_pen {
        return 1.0;
    }
    match curve {
        Some(c) if c.enabled => c.value(pressure).clamp(0.0, 1.0),
        Some(_) => 1.0,
        None => crate::pigment_material::SignedCurve::bell().value(pressure).clamp(0.0, 1.0),
    }
}

/// Strength fraction (0..1) of the blur in the mixing section, directly from its pressure curve.
/// The curve's tick is also the blur switch: unticked (or no curve yet) means no blur, ticked
/// uses the curve value for pens and flat full strength for a mouse.
pub fn blur_pressure_value(curve: Option<&crate::pigment_material::SignedCurve>, pressure: f32, is_pen: bool) -> f32 {
    match curve {
        Some(c) if c.enabled => if is_pen { c.value(pressure).clamp(0.0, 1.0) } else { 1.0 },
        _ => 0.0,
    }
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
    #[test]
    fn v1_is_the_existing_smudge_and_v2_carries_color_without_erasing() {
        let b = BrushSettings { mix_settings: BrushMixSettings { enabled: true, strength: 0.6, ..Default::default() }, ..Default::default() };
        let mut transport = Transport::new(&b, Some(3));
        let mut original = Smudge::new(0.6, None, b.size).with_alpha(Some(3));
        let mut a = paint_region();
        let mut expected = a.clone();
        for (i, x) in [2., 5., 8.].into_iter().enumerate() {
            let fp = footprint(x, i);
            transport.dab(&mut a, &fp);
            original.dab(&mut expected, &fp);
        }
        assert_eq!(a, expected);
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
    fn high_mix_strength_lets_semi_transparent_dabs_mix_further_without_overshooting() {
        // The panel's 100 % drives `Dab::mix_strength` to 10× the legacy unit, so a low-flow dab
        // (small coverage) can still reach full mixing.
        for algorithm in [MixAlgorithm::V1, MixAlgorithm::V2, MixAlgorithm::V3] {
            let settings = BrushMixSettings { enabled: true, strength: 1.0, algorithm, ..Default::default() };
            let b = BrushSettings { mix_settings: settings, ..Default::default() };
            let run = |strength: f32| {
                let mut work = Region::new(Rect::new(2, 0, 14, 5), 4);
                for y in 0..5 {
                    for x in 2..14 {
                        let px = if x < 7 { [0.0, 0.0, 1.0, 1.0] } else { [1.0, 0.0, 0.0, 1.0] };
                        work.px_mut(x, y).copy_from_slice(&px);
                    }
                }
                let mut transport = Transport::new(&b, Some(3));
                for (i, x) in [2.0, 6.0].into_iter().enumerate() {
                    let mut dab = Dab::round(Point::new(x, 2.0), 2.5, 1.0);
                    dab.alpha = 0.1;
                    dab.mix_strength = strength;
                    let fp = crate::retouch::footprint(&dab, i, 1.0);
                    transport.dab(&mut work, &fp);
                }
                let mut dragged = 0.0f32;
                for x in 7..11 {
                    let px = work.px(x, 2);
                    assert!(px.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)), "{algorithm:?} strength {strength}: {px:?}");
                    // Blue dragged onto the red half shows up as blue in the red pixel.
                    dragged = dragged.max(px[2]);
                }
                dragged
            };
            let low = run(1.0);
            let high = run(MIX_STRENGTH_SCALE);
            assert!(high > low + 0.05, "{algorithm:?}: 10× strength mixed only {low} -> {high}");
        }
    }

    #[test]
    fn pressure_curves_are_the_strength_directly() {
        // A mouse has no pressure: the mix lane keeps flat full strength, curve or not.
        assert_eq!(mix_pressure_value(None, 0.3, false), 1.0);
        let bell = crate::pigment_material::SignedCurve::bell();
        assert_eq!(mix_pressure_value(Some(&bell), 0.3, false), 1.0, "a mouse keeps the flat strength under a stored curve");
        // A ticked curve's own Y value is the strength fraction.
        assert!((mix_pressure_value(Some(&bell), 0.5, true) - 1.0).abs() < 1e-5, "{}", mix_pressure_value(Some(&bell), 0.5, true));
        assert_eq!(mix_pressure_value(Some(&bell), 1.0, true), 0.0);
        let line = crate::pigment_material::SignedCurve::line();
        assert!((mix_pressure_value(Some(&line), 0.3, true) - 0.3).abs() < 1e-5);
        assert!((mix_pressure_value(Some(&line), 0.8, true) - 0.8).abs() < 1e-5);
        // Unticking the mixing curve turns pressure control off, never mixing itself.
        let mut disabled = bell.clone();
        disabled.enabled = false;
        assert_eq!(mix_pressure_value(Some(&disabled), 0.3, true), 1.0);
        // No curve stored yet: the reference bell reaches full height at its middle and zero at the ends.
        assert!(mix_pressure_value(None, 0.3, true) > 0.5, "{}", mix_pressure_value(None, 0.3, true));
        assert_eq!(mix_pressure_value(None, 1.0, true), 0.0);
        // Blur: its curve tick is the blur switch; ticked uses the curve for pens, full for a mouse.
        assert_eq!(blur_pressure_value(None, 0.5, true), 0.0);
        assert_eq!(blur_pressure_value(Some(&disabled), 0.5, true), 0.0);
        assert!((blur_pressure_value(Some(&bell), 0.5, true) - 1.0).abs() < 1e-5);
        assert_eq!(blur_pressure_value(Some(&bell), 0.5, false), 1.0);
        assert!((blur_pressure_value(Some(&line), 0.4, true) - 0.4).abs() < 1e-5);
        // Old absolute presets keep their own reading until the panel converts them.
        let mut old = bell.clone();
        old.absolute = true;
        assert!((mix_pressure_value(Some(&old), 0.5, true) - 1.0).abs() < 1e-5);
        old.normalize_absolute(0.3, 0.0);
        assert_eq!(sai_stretch_retention(0., 4., 1.), 0.);
        assert_eq!(sai_stretch_retention(1., 4., 1.), 1.);
    }
    #[test]
    fn blur_fast_path_matches_the_scalar_reference_bit_for_bit() {
        let total = [0.18f32, 0.14, 0.14, 0.14, 0.14, 0.10, 0.10, 0.10, 0.10].into_iter().fold(0.0f32, |t, w| t + w);
        for (ch, alpha) in [(4usize, Some(3usize)), (3, None)] {
            for (radius, strength) in [(1.0f32, 1.0f32), (4.0, 0.6), (9.0, 1.0), (130.0, 1.0)] {
                for target in [None, Some([0.5f32, 0.2, 0.8, 0.4])] {
                    if target.is_some() && radius > 32.0 {
                        continue;
                    }
                    let brush = BrushSettings {
                        size: radius * 2.0,
                        hardness: 0.5,
                        mix_settings: BrushMixSettings { enabled: true, blur_strength: strength, blur_color_target: target, ..Default::default() },
                        ..Default::default()
                    };
                    let side = if radius > 32.0 { 360 } else { 64 };
                    let center = if radius > 32.0 { 8.0 + side as f32 * 0.5 } else { 40.3 };
                    let mut dab = Dab::round(Point::new(center as f64, (center as f64) - 0.6), radius, 0.8);
                    dab.blur_strength = strength;
                    let fp = crate::retouch::footprint(&dab, 0, 0.5);
                    let work_rect = fp.rect.inflate(radius.min(32.0) as i32 + 3).intersect(&Rect::new(8, 8, 8 + side, 8 + side));
                    let mut work = Region::new(work_rect, ch);
                    let mut state = 12345u32;
                    for v in work.data.iter_mut() {
                        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                        *v = (state >> 8) as f32 / 16777216.0;
                    }
                    if let Some(a) = alpha {
                        for i in (0..work.data.len()).step_by(ch) {
                            work.data[i + a] = 0.5 + 0.5 * work.data[i + a];
                        }
                    }
                    let original = work.clone();
                    let mut transport = Transport::new(&brush, alpha);
                    transport.blur(&mut work, &fp);
                    // Reference: every footprint pixel through the untouched scalar per-pixel routine.
                    let mut expected = original.clone();
                    let rect = fp.rect.intersect(&original.rect);
                    let blur_radius = f64::from((fp.dab.radius * (0.18 + fp.dab.blur_strength * 0.82)).clamp(1.5, 127.0));
                    let bounds = rect.inflate(blur_radius.ceil() as i32 + 2).intersect(&original.rect);
                    let mut snap = Region::new(bounds, ch);
                    copy_region(&mut snap, &original, bounds);
                    for y in rect.y0..rect.y1 {
                        for x in rect.x0..rect.x1 {
                            if let Some(target) = target
                                && target[3] >= 0.0
                            {
                                let p = snap.px(x, y);
                                let distance = ((p[0] - target[0]).powi(2) + (p[1] - target[1]).powi(2) + (p[2] - target[2]).powi(2)).sqrt();
                                if alpha.is_some_and(|a| p[a] <= 0.0001) || distance > target[3] {
                                    continue;
                                }
                            }
                            let i = expected.index(x, y) * ch;
                            let (head, tail) = expected.data.split_at_mut(i);
                            let _ = head;
                            blur_pixel_scalar(&snap, alpha, ch.min(MAX_CHANNELS), 1.0 / total, x, y, blur_radius, &fp, &mut tail[..ch], ch);
                        }
                    }
                    assert_eq!(work.data, expected.data, "ch {ch} radius {radius} strength {strength} target {target:?}");
                }
            }
        }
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
        assert!((a.px(4, 2)[2] - 1.).abs() < 1e-6);
    }
}
