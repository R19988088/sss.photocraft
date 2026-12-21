//! Sequential C3 transport, with independent state for each brush lane.
use photocraft_geom::{Point, Rect};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::brush::{BrushSettings, Dynamic};
use crate::mix_simd::{bilinear_regs, lane_perm, linear_x_run, load_lanes, load_planes, load_regs, store_planes};
use crate::retouch::{Footprint, Region, Smudge};

/// Scale from the panel's 0..1 mixing strength (shown as 0..100 %) to [`crate::Dab::mix_strength`].
/// The panel's 100 % is 2.5× the old reference unit, so the mixing lane tops out at 25 % strength.
pub const MIX_STRENGTH_SCALE: f32 = 2.5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MixAlgorithm {
    #[default]
    V1,
    V2,
    V3,
}

/// The 混合 master amount shown in the options bar: 0..1 scales the mixing and blur curves
/// together, proportionally (1 = 100 %, both curves act at their own full strength).
pub const MIX_BLEND_MAX: f32 = 1.0;

/// The 混合 section state of the reference screenshot, used temporarily for brushes that have no
/// mix configuration of their own: v1, Mixing ticked with this four-point curve, Blur unticked
/// on a flat zero curve. Points measured from the screenshot's graph (pressure 0..1 × strength).
pub const MIX_FALLBACK_CURVE: [[f32; 2]; 4] = [[0.0, 0.15], [0.17, 0.57], [0.55, 0.44], [1.0, 0.0]];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BrushMixSettings {
    pub enabled: bool,
    pub outputs_smudge: bool,
    pub smudge_enabled: bool,
    pub blur_enabled: bool,
    pub color_output: bool,
    pub strength: f32,
    /// 混合 master strength (0..1): scales both the mixing (`mix_pressure_curve`) and blur
    /// (`blur_pressure_curve`) values together, so the bar's one number moves both effects.
    pub blend: f32,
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
            blend: MIX_BLEND_MAX,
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

impl BrushMixSettings {
    /// The 混合 amount clamped to 0..1 (non-finite values mean 100 %).
    pub fn blend_amount(&self) -> f32 {
        if self.blend.is_finite() { self.blend.clamp(0.0, MIX_BLEND_MAX) } else { MIX_BLEND_MAX }
    }

    /// Whether this brush carries a 混合 parameter of its own (the section on, or a saved mixing
    /// or blur curve).
    pub fn has_blend_parameter(&self) -> bool {
        self.enabled || self.mix_pressure_curve.is_some() || self.blur_pressure_curve.is_some()
    }

    /// Temporarily applies the reference screenshot's 混合 strength state to a brush that has no
    /// mix parameter yet: the section on, v1, Mixing ticked with [`MIX_FALLBACK_CURVE`], Blur
    /// unticked on a flat zero curve, and the 混合 master at 100 %. Returns whether it changed.
    pub fn apply_screenshot_blend_fallback(&mut self) -> bool {
        if self.has_blend_parameter() {
            return false;
        }
        self.enabled = true;
        self.algorithm = MixAlgorithm::V1;
        self.mix_pressure_curve = Some(crate::pigment_material::SignedCurve {
            points: MIX_FALLBACK_CURVE,
            enabled: true,
            absolute: false,
        });
        self.blur_pressure_curve = Some(crate::pigment_material::SignedCurve {
            points: [[0.0, 0.0], [1.0 / 3.0, 0.0], [2.0 / 3.0, 0.0], [1.0, 0.0]],
            enabled: false,
            absolute: false,
        });
        self.blend = MIX_BLEND_MAX;
        true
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
    blur_out: Option<Region>,
    /// V3 pickup: pre-dab copy of the dab footprint plus the carry reach, reused across dabs.
    pickup_snapshot: Option<Region>,
    /// Reusable halo rows for the in-place moving V3 pickup path.
    pickup_halo: Vec<f32>,
}

/// Native channels in a paint surface are at most 4; the stack buffers cover 8 for safety.
const MAX_CHANNELS: usize = 8;

/// One RGBA pixel of SAI pass 1 with the plain alpha (index 3) layout, expression order preserved.
#[inline]
#[allow(clippy::too_many_arguments)]
fn sai_p1_scalar_px(
    work_a: &[f32],
    work_b: &[f32],
    carrier_data: Option<&[f32]>,
    work_cols: &[(usize, usize, f32)],
    carrier_cols: Option<&[(usize, usize, f32)]>,
    x: usize,
    fy: f32,
    cya: usize,
    cyb: usize,
    cfy: f32,
    effective_strength: f32,
    effective_water: f32,
    out: &mut [f32],
) {
    let (xa, xb, fx) = work_cols[x];
    let gy = 1.0 - fy;
    let raw = [
        (work_a[xa] + (work_a[xb] - work_a[xa]) * fx) * gy + (work_b[xa] + (work_b[xb] - work_b[xa]) * fx) * fy,
        (work_a[xa + 1] + (work_a[xb + 1] - work_a[xa + 1]) * fx) * gy + (work_b[xa + 1] + (work_b[xb + 1] - work_b[xa + 1]) * fx) * fy,
        (work_a[xa + 2] + (work_a[xb + 2] - work_a[xa + 2]) * fx) * gy + (work_b[xa + 2] + (work_b[xb + 2] - work_b[xa + 2]) * fx) * fy,
        (work_a[xa + 3] + (work_a[xb + 3] - work_a[xa + 3]) * fx) * gy + (work_b[xa + 3] + (work_b[xb + 3] - work_b[xa + 3]) * fx) * fy,
    ];
    let mut prem = [raw[0] * raw[3], raw[1] * raw[3], raw[2] * raw[3], raw[3]];
    let retained = match (carrier_data, carrier_cols) {
        (Some(cdata), Some(cols)) => {
            let (cxa, cxb, cfx) = cols[x];
            bilinear4(cdata, cya + cxa, cya + cxb, cyb + cxa, cyb + cxb, cfx, 1.0 - cfy, cfy)
        }
        _ => raw,
    };
    let a = prem[3];
    let sample_alpha16 = (a.clamp(0.0, 1.0) * 65535.0).floor();
    if sample_alpha16 == 0.0 {
        let old_a = retained[3];
        for c in 0..3 {
            prem[c] = if old_a > 0.0 { retained[c] / old_a * a } else { 0.0 };
        }
    }
    let effective = if sample_alpha16 > 0.0 { effective_strength } else { effective_water };
    for c in 0..4 {
        out[c] = (retained[c] + (prem[c] - retained[c]) * effective).clamp(0.0, 1.0);
    }
}

/// One row of SAI pass 1 (rebuilding the carrier from the surface under the dab): the interior
/// columns are sampled as contiguous SIMD loads; clamped borders stay scalar.
struct SaiPass1Row<'a> {
    work_a: &'a [f32],
    work_b: &'a [f32],
    carrier_data: Option<&'a [f32]>,
    work_cols: &'a [(usize, usize, f32)],
    carrier_cols: Option<&'a [(usize, usize, f32)]>,
    fy: f32,
    cya: usize,
    cyb: usize,
    cfy: f32,
    effective_strength: f32,
    effective_water: f32,
    work_run: (usize, usize),
    carrier_run: (usize, usize),
    side: usize,
    next_row: &'a mut [f32],
}

impl pulp::WithSimd for SaiPass1Row<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        use crate::mix_simd::{bilinear_slices, load_planes, store_planes};
        let lanes = S::F32_LANES;
        let block = lanes * 4;
        let (rx0, rx1) = if self.carrier_cols.is_some() {
            (self.work_run.0.max(self.carrier_run.0), self.work_run.1.min(self.carrier_run.1))
        } else {
            self.work_run
        };
        let (rx0, rx1) = if rx0 < rx1 { (rx0, rx1) } else { (0, 0) };
        let SaiPass1Row {
            work_a,
            work_b,
            carrier_data,
            work_cols,
            carrier_cols,
            fy,
            cya,
            cyb,
            cfy,
            effective_strength,
            effective_water,
            side,
            next_row,
            ..
        } = self;
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let alpha16 = simd.splat_f32s(65535.0);
        let eff_s = simd.splat_f32s(effective_strength);
        let eff_w = simd.splat_f32s(effective_water);
        let work_identity_row = fy == 0.0;
        let gy = simd.splat_f32s(1.0 - fy);
        let fy_v = simd.splat_f32s(fy);
        let carrier_identity_row = cfy == 0.0;
        let cyg = simd.splat_f32s(1.0 - cfy);
        let cfy_v = simd.splat_f32s(cfy);
        let has_carrier = carrier_data.is_some() && carrier_cols.is_some();
        let (cdata, ccols, cya_v, cyb_v) = match (carrier_data, carrier_cols) {
            (Some(d), Some(c)) => (d, c, cya, cyb),
            _ => (work_a, work_cols, 0, 0),
        };
        let scalar = |x: usize, out: &mut [f32]| {
            sai_p1_scalar_px(
                work_a,
                work_b,
                carrier_data,
                work_cols,
                carrier_cols,
                x,
                fy,
                cya,
                cyb,
                cfy,
                effective_strength,
                effective_water,
                out,
            );
        };
        macro_rules! out_ch {
            ($r:expr, $p:expr, $eff:expr) => {{
                let v = simd.add_f32s($r, simd.mul_f32s(simd.sub_f32s($p, $r), $eff));
                simd.min_f32s(simd.max_f32s(v, zero), one)
            }};
        }
        macro_rules! store_block {
            ($out:expr, $raw:expr, $retained:expr) => {{
                let out_chunk: &mut [f32] = $out;
                let raw: [S::f32s; 4] = $raw;
                let retained: [S::f32s; 4] = $retained;
                let av = raw[3];
                let av_clamped = simd.min_f32s(simd.max_f32s(av, zero), one);
                // Most blocks are fully opaque; that path needs no un-premultiply divide at all.
                let min_a = simd.reduce_min_f32s(av_clamped);
                let out: [S::f32s; 4] = if min_a * 65535.0 >= 1.0 {
                    let prem0 = simd.mul_f32s(raw[0], av);
                    let prem1 = simd.mul_f32s(raw[1], av);
                    let prem2 = simd.mul_f32s(raw[2], av);
                    [
                        out_ch!(retained[0], prem0, eff_s),
                        out_ch!(retained[1], prem1, eff_s),
                        out_ch!(retained[2], prem2, eff_s),
                        out_ch!(retained[3], av, eff_s),
                    ]
                } else {
                    let opaque = simd.greater_than_or_equal_f32s(simd.mul_f32s(av_clamped, alpha16), one);
                    let old_a = retained[3];
                    let old_ok = simd.greater_than_f32s(old_a, zero);
                    let old_safe = simd.select_f32s(old_ok, old_a, one);
                    let fixed0 = simd.select_f32s(old_ok, simd.mul_f32s(simd.div_f32s(retained[0], old_safe), av), zero);
                    let fixed1 = simd.select_f32s(old_ok, simd.mul_f32s(simd.div_f32s(retained[1], old_safe), av), zero);
                    let fixed2 = simd.select_f32s(old_ok, simd.mul_f32s(simd.div_f32s(retained[2], old_safe), av), zero);
                    let prem0 = simd.select_f32s(opaque, simd.mul_f32s(raw[0], av), fixed0);
                    let prem1 = simd.select_f32s(opaque, simd.mul_f32s(raw[1], av), fixed1);
                    let prem2 = simd.select_f32s(opaque, simd.mul_f32s(raw[2], av), fixed2);
                    let effective = simd.select_f32s(opaque, eff_s, eff_w);
                    [
                        out_ch!(retained[0], prem0, effective),
                        out_ch!(retained[1], prem1, effective),
                        out_ch!(retained[2], prem2, effective),
                        out_ch!(retained[3], av, effective),
                    ]
                };
                store_planes(simd, out_chunk, out);
            }};
        }
        let mut x = 0usize;
        while x < rx0 && x < side {
            scalar(x, &mut next_row[x * 4..(x + 1) * 4]);
            x += 1;
        }
        if rx0 < rx1 && x < side {
            let start = x;
            let end = rx1.min(side);
            let len = end - start;
            if len >= lanes {
                let n = len / lanes;
                let rem = len % lanes;
                let span = n * lanes * 4;
                let xa0 = work_cols[start].0;
                let wfx0 = work_cols[start].2;
                let w_ident = work_identity_row && wfx0 == 0.0;
                let cxa0 = ccols[start].0;
                let cfx0 = ccols[start].2;
                let c_ident = carrier_identity_row && cfx0 == 0.0;
                let wfx = simd.splat_f32s(wfx0);
                let cfx = simd.splat_f32s(cfx0);
                let out_span = &mut next_row[start * 4..start * 4 + span];
                if w_ident && c_ident {
                    let wa = &work_a[xa0..xa0 + span];
                    let ca = &cdata[cya_v + cxa0..cya_v + cxa0 + span];
                    for ((o, w), c) in out_span.chunks_exact_mut(block).zip(wa.chunks_exact(block)).zip(ca.chunks_exact(block)) {
                        let raw = load_planes(simd, w);
                        let retained = load_planes(simd, c);
                        store_block!(o, raw, retained);
                    }
                    if rem > 0 {
                        let tail = end - lanes;
                        let delta = (tail - start) * 4;
                        let wa_t = &work_a[xa0 + delta..xa0 + delta + block];
                        let ca_t = &cdata[cya_v + cxa0 + delta..cya_v + cxa0 + delta + block];
                        let raw = load_planes(simd, wa_t);
                        let retained = load_planes(simd, ca_t);
                        store_block!(&mut next_row[tail * 4..tail * 4 + block], raw, retained);
                    }
                } else if w_ident {
                    let wa = &work_a[xa0..xa0 + span];
                    let ca = &cdata[cya_v + cxa0..cya_v + cxa0 + span];
                    let cb = &cdata[cya_v + cxa0 + 4..cya_v + cxa0 + 4 + span];
                    let cc = &cdata[cyb_v + cxa0..cyb_v + cxa0 + span];
                    let cd = &cdata[cyb_v + cxa0 + 4..cyb_v + cxa0 + 4 + span];
                    for (((((o, w), a), b), c), d) in out_span
                        .chunks_exact_mut(block)
                        .zip(wa.chunks_exact(block))
                        .zip(ca.chunks_exact(block))
                        .zip(cb.chunks_exact(block))
                        .zip(cc.chunks_exact(block))
                        .zip(cd.chunks_exact(block))
                    {
                        let raw = load_planes(simd, w);
                        let retained_i = bilinear_slices(simd, a, b, c, d, cfx, cyg, cfy_v);
                        let retained = simd.deinterleave_shfl_f32s(retained_i);
                        store_block!(o, raw, retained);
                    }
                    if rem > 0 {
                        let tail = end - lanes;
                        let delta = (tail - start) * 4;
                        let wo = xa0 + delta;
                        let co = cya_v + cxa0 + delta;
                        let co2 = cyb_v + cxa0 + delta;
                        let raw = load_planes(simd, &work_a[wo..wo + block]);
                        let retained_i = bilinear_slices(
                            simd,
                            &cdata[co..co + block],
                            &cdata[co + 4..co + 4 + block],
                            &cdata[co2..co2 + block],
                            &cdata[co2 + 4..co2 + 4 + block],
                            cfx,
                            cyg,
                            cfy_v,
                        );
                        let retained = simd.deinterleave_shfl_f32s(retained_i);
                        store_block!(&mut next_row[tail * 4..tail * 4 + block], raw, retained);
                    }
                } else if c_ident {
                    let wa = &work_a[xa0..xa0 + span];
                    let wb = &work_a[xa0 + 4..xa0 + 4 + span];
                    let wc = &work_b[xa0..xa0 + span];
                    let wd = &work_b[xa0 + 4..xa0 + 4 + span];
                    let ca = &cdata[cya_v + cxa0..cya_v + cxa0 + span];
                    for (((((o, a), b), c), d), cr) in out_span
                        .chunks_exact_mut(block)
                        .zip(wa.chunks_exact(block))
                        .zip(wb.chunks_exact(block))
                        .zip(wc.chunks_exact(block))
                        .zip(wd.chunks_exact(block))
                        .zip(ca.chunks_exact(block))
                    {
                        let raw_i = bilinear_slices(simd, a, b, c, d, wfx, gy, fy_v);
                        let raw = simd.deinterleave_shfl_f32s(raw_i);
                        let retained = load_planes(simd, cr);
                        store_block!(o, raw, retained);
                    }
                    if rem > 0 {
                        let tail = end - lanes;
                        let delta = (tail - start) * 4;
                        let wo = xa0 + delta;

                        let co = cya_v + cxa0 + delta;
                        let raw_i = bilinear_slices(
                            simd,
                            &work_a[wo..wo + block],
                            &work_a[wo + 4..wo + 4 + block],
                            &work_b[wo..wo + block],
                            &work_b[wo + 4..wo + 4 + block],
                            wfx,
                            gy,
                            fy_v,
                        );
                        let raw = simd.deinterleave_shfl_f32s(raw_i);
                        let retained = load_planes(simd, &cdata[co..co + block]);
                        store_block!(&mut next_row[tail * 4..tail * 4 + block], raw, retained);
                    }
                } else {
                    let wa = &work_a[xa0..xa0 + span];
                    let wb = &work_a[xa0 + 4..xa0 + 4 + span];
                    let wc = &work_b[xa0..xa0 + span];
                    let wd = &work_b[xa0 + 4..xa0 + 4 + span];
                    let ca = &cdata[cya_v + cxa0..cya_v + cxa0 + span];
                    let cb = &cdata[cya_v + cxa0 + 4..cya_v + cxa0 + 4 + span];
                    let cc = &cdata[cyb_v + cxa0..cyb_v + cxa0 + span];
                    let cd = &cdata[cyb_v + cxa0 + 4..cyb_v + cxa0 + 4 + span];
                    for ((((((((o, a), b), c), d), e), f), g), h) in out_span
                        .chunks_exact_mut(block)
                        .zip(wa.chunks_exact(block))
                        .zip(wb.chunks_exact(block))
                        .zip(wc.chunks_exact(block))
                        .zip(wd.chunks_exact(block))
                        .zip(ca.chunks_exact(block))
                        .zip(cb.chunks_exact(block))
                        .zip(cc.chunks_exact(block))
                        .zip(cd.chunks_exact(block))
                    {
                        let raw_i = bilinear_slices(simd, a, b, c, d, wfx, gy, fy_v);
                        let raw = simd.deinterleave_shfl_f32s(raw_i);
                        let retained = if has_carrier {
                            let ret_i = bilinear_slices(simd, e, f, g, h, cfx, cyg, cfy_v);
                            simd.deinterleave_shfl_f32s(ret_i)
                        } else {
                            raw
                        };
                        store_block!(o, raw, retained);
                    }
                    if rem > 0 {
                        let tail = end - lanes;
                        let delta = (tail - start) * 4;
                        let wo = xa0 + delta;

                        let co = cya_v + cxa0 + delta;
                        let co2 = cyb_v + cxa0 + delta;
                        let raw_i = bilinear_slices(
                            simd,
                            &work_a[wo..wo + block],
                            &work_a[wo + 4..wo + 4 + block],
                            &work_b[wo..wo + block],
                            &work_b[wo + 4..wo + 4 + block],
                            wfx,
                            gy,
                            fy_v,
                        );
                        let raw = simd.deinterleave_shfl_f32s(raw_i);
                        let retained = if has_carrier {
                            let ret_i = bilinear_slices(
                                simd,
                                &cdata[co..co + block],
                                &cdata[co + 4..co + 4 + block],
                                &cdata[co2..co2 + block],
                                &cdata[co2 + 4..co2 + 4 + block],
                                cfx,
                                cyg,
                                cfy_v,
                            );
                            simd.deinterleave_shfl_f32s(ret_i)
                        } else {
                            raw
                        };
                        store_block!(&mut next_row[tail * 4..tail * 4 + block], raw, retained);
                    }
                }
                x = end;
            }
        }
        while x < side {
            scalar(x, &mut next_row[x * 4..(x + 1) * 4]);
            x += 1;
        }
    }
}
/// One RGBA pixel of the V3 pickup path (plain alpha 3, no pigment), expression order preserved.
#[inline]
#[allow(clippy::too_many_arguments)]
fn pickup_scalar_px(
    snap: &[f32],
    r0: usize,
    r1: usize,
    xa: usize,
    xb: usize,
    fx: f32,
    gy: f32,
    fy: f32,
    cov: f32,
    strength: f32,
    dest: &mut [f32],
) {
    if cov <= 0.0 {
        return;
    }
    let coverage = (cov * strength).clamp(0.0, 1.0);
    if coverage <= 0.0 {
        return;
    }
    let mut s = [0.0f32; 4];
    for i in 0..4 {
        let a = snap[r0 + xa + i];
        let b = snap[r0 + xb + i];
        let c = snap[r1 + xa + i];
        let d = snap[r1 + xb + i];
        s[i] = (a + (b - a) * fx) * gy + (c + (d - c) * fx) * fy;
    }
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

/// One row of a stationary V3 pickup dab: the carried sample is the destination pixel itself, so
/// the colour channels are unchanged and only the alpha composite needs updating.
struct PickupAlphaRow<'a> {
    cov_row: &'a [f32],
    out_row: &'a mut [f32],
    width: usize,
    strength: f32,
}

impl pulp::WithSimd for PickupAlphaRow<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        use crate::mix_simd::{lane_perm, load_lanes, load_planes, store_planes};
        let lanes = S::F32_LANES;
        let block = lanes * 4;
        let perm = lane_perm(simd);
        let PickupAlphaRow { cov_row, out_row, width, strength } = self;
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let s_strength = simd.splat_f32s(strength);
        let n = width / lanes;
        if n > 0 {
            let cov_len = n * lanes;
            let out_span = &mut out_row[..cov_len * 4];
            let cov_span = &cov_row[..cov_len];
            for (o, c) in out_span.chunks_exact_mut(block).zip(cov_span.chunks_exact(lanes)) {
                let cov = load_lanes::<S>(c, &perm);
                let coverage = simd.min_f32s(simd.max_f32s(simd.mul_f32s(cov, s_strength), zero), one);
                let active = simd.greater_than_f32s(coverage, zero);
                let px = load_planes(simd, o);
                let old_alpha = px[3];
                let carried_alpha = simd.min_f32s(coverage, old_alpha);
                let result_alpha = simd.max_f32s(
                    old_alpha,
                    simd.add_f32s(carried_alpha, simd.mul_f32s(old_alpha, simd.sub_f32s(one, carried_alpha))),
                );
                let out = [px[0], px[1], px[2], simd.select_f32s(active, result_alpha, old_alpha)];
                store_planes(simd, o, out);
            }
        }
        for x in n * lanes..width {
            let coverage = (cov_row[x] * strength).clamp(0.0, 1.0);
            if coverage > 0.0 {
                let a = out_row[x * 4 + 3];
                let carried = coverage.min(a);
                out_row[x * 4 + 3] = a.max(carried + a * (1.0 - carried));
            }
        }
    }
}

/// One row of V3 pickup: the interior columns sample the snapshot as contiguous SIMD loads.
struct PickupRow<'a> {
    snap: &'a [f32],
    flip: &'a [(usize, usize, f32)],
    flip_run: (usize, usize),
    r0: usize,
    r1: usize,
    fy: f32,
    gy: f32,
    cov_row: &'a [f32],
    row_data: &'a mut [f32],
    width: usize,
    sw_ch: usize,
    strength: f32,
}

impl pulp::WithSimd for PickupRow<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        let lanes = S::F32_LANES;
        let block = lanes * 4;
        let perm = lane_perm(simd);
        let PickupRow { snap, flip, flip_run, r0, r1, fy, gy, cov_row, row_data, width, sw_ch, strength } = self;
        let (rx0, rx1) = if flip_run.0 < flip_run.1 { flip_run } else { (0, 0) };
        let scalar = |k: usize, dest: &mut [f32]| {
            let (xa, xb, fx) = flip[k];
            pickup_scalar_px(snap, r0, r1, xa, xb, fx, gy, fy, cov_row[k], strength, dest);
        };
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let s_strength = simd.splat_f32s(strength);
        let s_gy = simd.splat_f32s(gy);
        let s_fy = simd.splat_f32s(fy);
        let fy_zero = fy == 0.0;
        macro_rules! blend_out {
            ($out:expr, $cov_chunk:expr, $s:expr) => {{
                let out_chunk: &mut [f32] = $out;
                let s: [S::f32s; 4] = $s;
                let cov = load_lanes::<S>($cov_chunk, &perm);
                let coverage = simd.min_f32s(simd.max_f32s(simd.mul_f32s(cov, s_strength), zero), one);
                let active = simd.greater_than_f32s(coverage, zero);
                let px = load_planes(simd, out_chunk);
                let source_alpha = s[3];
                let old_alpha = px[3];
                let carried_alpha = simd.min_f32s(coverage, source_alpha);
                let result_alpha = simd.max_f32s(
                    old_alpha,
                    simd.add_f32s(carried_alpha, simd.mul_f32s(old_alpha, simd.sub_f32s(one, carried_alpha))),
                );
                let weight = simd.min_f32s(simd.max_f32s(simd.mul_f32s(coverage, source_alpha), zero), one);
                let ch0 = simd.add_f32s(px[0], simd.mul_f32s(simd.sub_f32s(s[0], px[0]), weight));
                let ch1 = simd.add_f32s(px[1], simd.mul_f32s(simd.sub_f32s(s[1], px[1]), weight));
                let ch2 = simd.add_f32s(px[2], simd.mul_f32s(simd.sub_f32s(s[2], px[2]), weight));
                let out = [
                    simd.select_f32s(active, ch0, px[0]),
                    simd.select_f32s(active, ch1, px[1]),
                    simd.select_f32s(active, ch2, px[2]),
                    simd.select_f32s(active, result_alpha, px[3]),
                ];
                store_planes(simd, out_chunk, out);
            }};
        }
        let mut x = 0usize;
        while x < rx0 && x < width {
            scalar(x, &mut row_data[x * 4..(x + 1) * 4]);
            x += 1;
        }
        if rx0 < rx1 && x < width {
            let start = x;
            let end = rx1.min(width);
            let len = end - start;
            if len >= lanes {
                let fx0 = flip[start].2;
                let fx_zero = fx0 == 0.0;
                let fx = simd.splat_f32s(fx0);
                let mut n = len / lanes;
                while n > 0 && flip[start + (n - 1) * lanes].1 + block > sw_ch {
                    n -= 1;
                }
                if n > 0 {
                    let cov_len = n * lanes;
                    let span = cov_len * 4;
                    let xa0 = flip[start].0;
                    let out_span = &mut row_data[start * 4..start * 4 + span];
                    let cov_span = &cov_row[start..start + cov_len];
                    if fy_zero && fx_zero {
                        let a_span = &snap[r0 + xa0..r0 + xa0 + span];
                        for ((o, c), a) in out_span
                            .chunks_exact_mut(block)
                            .zip(cov_span.chunks_exact(lanes))
                            .zip(a_span.chunks_exact(block))
                        {
                            let s = load_planes(simd, a);
                            blend_out!(o, c, s);
                        }
                    } else if fx_zero {
                        let a_span = &snap[r0 + xa0..r0 + xa0 + span];
                        let c_span = &snap[r1 + xa0..r1 + xa0 + span];
                        for ((o, c), (a, cc)) in out_span
                            .chunks_exact_mut(block)
                            .zip(cov_span.chunks_exact(lanes))
                            .zip(a_span.chunks_exact(block).zip(c_span.chunks_exact(block)))
                        {
                            let a = load_regs::<S>(a);
                            let cc = load_regs::<S>(cc);
                            let si = [
                                simd.add_f32s(simd.mul_f32s(a[0], s_gy), simd.mul_f32s(cc[0], s_fy)),
                                simd.add_f32s(simd.mul_f32s(a[1], s_gy), simd.mul_f32s(cc[1], s_fy)),
                                simd.add_f32s(simd.mul_f32s(a[2], s_gy), simd.mul_f32s(cc[2], s_fy)),
                                simd.add_f32s(simd.mul_f32s(a[3], s_gy), simd.mul_f32s(cc[3], s_fy)),
                            ];
                            let s = simd.deinterleave_shfl_f32s(si);
                            blend_out!(o, c, s);
                        }
                    } else if fy_zero {
                        let a_span = &snap[r0 + xa0..r0 + xa0 + span];
                        let b_span = &snap[r0 + xa0 + 4..r0 + xa0 + 4 + span];
                        for ((o, c), (a, b)) in out_span
                            .chunks_exact_mut(block)
                            .zip(cov_span.chunks_exact(lanes))
                            .zip(a_span.chunks_exact(block).zip(b_span.chunks_exact(block)))
                        {
                            let a = load_regs::<S>(a);
                            let b = load_regs::<S>(b);
                            let si = [
                                simd.add_f32s(a[0], simd.mul_f32s(simd.sub_f32s(b[0], a[0]), fx)),
                                simd.add_f32s(a[1], simd.mul_f32s(simd.sub_f32s(b[1], a[1]), fx)),
                                simd.add_f32s(a[2], simd.mul_f32s(simd.sub_f32s(b[2], a[2]), fx)),
                                simd.add_f32s(a[3], simd.mul_f32s(simd.sub_f32s(b[3], a[3]), fx)),
                            ];
                            let s = simd.deinterleave_shfl_f32s(si);
                            blend_out!(o, c, s);
                        }
                    } else {
                        let a_span = &snap[r0 + xa0..r0 + xa0 + span];
                        let b_span = &snap[r0 + xa0 + 4..r0 + xa0 + 4 + span];
                        let c_span = &snap[r1 + xa0..r1 + xa0 + span];
                        let d_span = &snap[r1 + xa0 + 4..r1 + xa0 + 4 + span];
                        for ((((o, c), a), b), (cc, d)) in out_span
                            .chunks_exact_mut(block)
                            .zip(cov_span.chunks_exact(lanes))
                            .zip(a_span.chunks_exact(block))
                            .zip(b_span.chunks_exact(block))
                            .zip(c_span.chunks_exact(block).zip(d_span.chunks_exact(block)))
                        {
                            let si = bilinear_regs(
                                simd,
                                load_regs::<S>(a),
                                load_regs::<S>(b),
                                load_regs::<S>(cc),
                                load_regs::<S>(d),
                                fx,
                                s_gy,
                                s_fy,
                            );
                            let s = simd.deinterleave_shfl_f32s(si);
                            blend_out!(o, c, s);
                        }
                    }
                }
                x = start + n * lanes;
            }
        }
        while x < width {
            scalar(x, &mut row_data[x * 4..(x + 1) * 4]);
            x += 1;
        }
    }
}

/// One scalar boundary pixel of the in-place V3 pickup row (same expression order as the
/// snapshot scalar path; zero-weight corners are not read so overwritten neighbours stay unused).
#[inline]
#[allow(clippy::too_many_arguments)]
fn pickup_inplace_scalar_px(
    row: &mut [f32],
    a_other: Option<&[f32]>,
    b_other: Option<&[f32]>,
    k: usize,
    xa: usize,
    xb: usize,
    fx: f32,
    gy: f32,
    fy: f32,
    cov: f32,
    strength: f32,
) {
    let dst = k * 4;
    let (s, old) = {
        let cur: &[f32] = row;
        let mut s = [0.0f32; 4];
        for i in 0..4 {
            let a = match a_other {
                Some(z) => z[xa + i],
                None => cur[xa + i],
            };
            let b = if fx == 0.0 {
                a
            } else {
                match a_other {
                    Some(z) => z[xb + i],
                    None => cur[xb + i],
                }
            };
            let cc = if fy == 0.0 {
                a
            } else {
                match b_other {
                    Some(z) => z[xa + i],
                    None => cur[xa + i],
                }
            };
            let d = if fy == 0.0 {
                b
            } else if fx == 0.0 {
                cc
            } else {
                match b_other {
                    Some(z) => z[xb + i],
                    None => cur[xb + i],
                }
            };
            s[i] = (a + (b - a) * fx) * gy + (cc + (d - cc) * fx) * fy;
        }
        let old = [cur[dst], cur[dst + 1], cur[dst + 2], cur[dst + 3]];
        (s, old)
    };
    if cov > 0.0 {
        let coverage = (cov * strength).clamp(0.0, 1.0);
        if coverage > 0.0 {
            let source_alpha = s[3];
            let old_alpha = old[3];
            let carried_alpha = coverage.min(source_alpha);
            let result_alpha = old_alpha.max(carried_alpha + old_alpha * (1.0 - carried_alpha));
            let weight = (coverage * source_alpha).clamp(0.0, 1.0);
            let out = [
                old[0] + (s[0] - old[0]) * weight,
                old[1] + (s[1] - old[1]) * weight,
                old[2] + (s[2] - old[2]) * weight,
                result_alpha,
            ];
            row[dst..dst + 4].copy_from_slice(&out);
        }
    }
}

struct PickupInPlaceRowV2<'a> {
    row: &'a mut [f32],
    row_a: Option<&'a [f32]>,
    row_b: Option<&'a [f32]>,
    flip: &'a [(usize, usize, f32)],
    flip_run: (usize, usize),
    fy: f32,
    gy: f32,
    cov_row: &'a [f32],
    width: usize,
    active_lo: usize,
    active_hi: usize,
    strength: f32,
    reverse: bool,
}

impl pulp::WithSimd for PickupInPlaceRowV2<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        use crate::mix_simd::{bilinear_slices, lane_perm, load_lanes, load_planes, load_regs, store_planes};
        let lanes = S::F32_LANES;
        let block = lanes * 4;
        let perm = lane_perm(simd);
        let PickupInPlaceRowV2 { row, row_a, row_b, flip, flip_run, fy, gy, cov_row, width, active_lo, active_hi, strength, reverse } = self;
        let row_len = row.len();
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let s_strength = simd.splat_f32s(strength);
        let s_gy = simd.splat_f32s(gy);
        let s_fy = simd.splat_f32s(fy);
        let (rx0, rx1) = if flip_run.0 < flip_run.1 { flip_run } else { (0, 0) };
        let start = rx0.min(width);
        let end = if rx0 < rx1 { rx1.min(width) } else { start };
        let fx0 = if start < end { flip[start].2 } else { 0.0 };
        let fx_v = simd.splat_f32s(fx0);
        let fx_zero = fx0 == 0.0;
        let fy_zero = fy == 0.0;
        let mut n = 0usize;
        if end > start && end - start >= lanes {
            n = (end - start) / lanes;
            while n > 0 && flip[start + (n - 1) * lanes].1 + block > row_len {
                n -= 1;
            }
        }
        let alo = active_lo.min(width);
        let ahi = active_hi.min(width);
        let (block_first, block_end) = if n > 0 && alo < end && ahi > start {
            let first = (alo.saturating_sub(start) / lanes).min(n);
            let last = ((ahi - start + lanes - 1) / lanes).min(n);
            if last > first { (first, last) } else { (0, 0) }
        } else {
            (0, 0)
        };
        macro_rules! blend_store {
            ($dst:expr, $cov_off:expr, $s:expr) => {{
                let dst: usize = $dst;
                let s: [S::f32s; 4] = $s;
                let cov = load_lanes::<S>(&cov_row[$cov_off..$cov_off + lanes], &perm);
                let coverage = simd.min_f32s(simd.max_f32s(simd.mul_f32s(cov, s_strength), zero), one);
                let active = simd.greater_than_f32s(coverage, zero);
                let px = load_planes(simd, &row[dst..dst + block]);
                let source_alpha = s[3];
                let old_alpha = px[3];
                let carried_alpha = simd.min_f32s(coverage, source_alpha);
                let result_alpha = simd.max_f32s(
                    old_alpha,
                    simd.add_f32s(carried_alpha, simd.mul_f32s(old_alpha, simd.sub_f32s(one, carried_alpha))),
                );
                let weight = simd.min_f32s(simd.max_f32s(simd.mul_f32s(coverage, source_alpha), zero), one);
                let ch0 = simd.add_f32s(px[0], simd.mul_f32s(simd.sub_f32s(s[0], px[0]), weight));
                let ch1 = simd.add_f32s(px[1], simd.mul_f32s(simd.sub_f32s(s[1], px[1]), weight));
                let ch2 = simd.add_f32s(px[2], simd.mul_f32s(simd.sub_f32s(s[2], px[2]), weight));
                let out = [
                    simd.select_f32s(active, ch0, px[0]),
                    simd.select_f32s(active, ch1, px[1]),
                    simd.select_f32s(active, ch2, px[2]),
                    simd.select_f32s(active, result_alpha, px[3]),
                ];
                store_planes(simd, &mut row[dst..dst + block], out);
            }};
        }
        macro_rules! for_blocks {
            (|$bx:ident| $body:block) => {
                if reverse {
                    for bi in (block_first..block_end).rev() {
                        let $bx = start + bi * lanes;
                        $body
                    }
                } else {
                    for bi in block_first..block_end {
                        let $bx = start + bi * lanes;
                        $body
                    }
                }
            };
        }
        if block_first < block_end {
            if fy_zero && fx_zero {
                for_blocks!(|bx| {
                    let dst = bx * 4;
                    let xa0 = flip[bx].0;
                    let s = {
                        let cur: &[f32] = &row[..];
                        let src = match row_a {
                            Some(z) => z,
                            None => cur,
                        };
                        load_planes(simd, &src[xa0..xa0 + block])
                    };
                    blend_store!(dst, bx, s);
                });
            } else if fx_zero {
                for_blocks!(|bx| {
                    let dst = bx * 4;
                    let xa0 = flip[bx].0;
                    let s = {
                        let cur: &[f32] = &row[..];
                        let src_a = match row_a {
                            Some(z) => z,
                            None => cur,
                        };
                        let src_c = match row_b {
                            Some(z) => z,
                            None => cur,
                        };
                        let a = load_regs::<S>(&src_a[xa0..xa0 + block]);
                        let cc = load_regs::<S>(&src_c[xa0..xa0 + block]);
                        let si = [
                            simd.add_f32s(simd.mul_f32s(a[0], s_gy), simd.mul_f32s(cc[0], s_fy)),
                            simd.add_f32s(simd.mul_f32s(a[1], s_gy), simd.mul_f32s(cc[1], s_fy)),
                            simd.add_f32s(simd.mul_f32s(a[2], s_gy), simd.mul_f32s(cc[2], s_fy)),
                            simd.add_f32s(simd.mul_f32s(a[3], s_gy), simd.mul_f32s(cc[3], s_fy)),
                        ];
                        simd.deinterleave_shfl_f32s(si)
                    };
                    blend_store!(dst, bx, s);
                });
            } else if fy_zero {
                for_blocks!(|bx| {
                    let dst = bx * 4;
                    let (xa0, xb0, _) = flip[bx];
                    let s = {
                        let cur: &[f32] = &row[..];
                        let src_a = match row_a {
                            Some(z) => z,
                            None => cur,
                        };
                        let a = load_regs::<S>(&src_a[xa0..xa0 + block]);
                        let b = load_regs::<S>(&src_a[xb0..xb0 + block]);
                        let si = [
                            simd.add_f32s(a[0], simd.mul_f32s(simd.sub_f32s(b[0], a[0]), fx_v)),
                            simd.add_f32s(a[1], simd.mul_f32s(simd.sub_f32s(b[1], a[1]), fx_v)),
                            simd.add_f32s(a[2], simd.mul_f32s(simd.sub_f32s(b[2], a[2]), fx_v)),
                            simd.add_f32s(a[3], simd.mul_f32s(simd.sub_f32s(b[3], a[3]), fx_v)),
                        ];
                        simd.deinterleave_shfl_f32s(si)
                    };
                    blend_store!(dst, bx, s);
                });
            } else {
                for_blocks!(|bx| {
                    let dst = bx * 4;
                    let (xa0, xb0, _) = flip[bx];
                    let s = {
                        let cur: &[f32] = &row[..];
                        let src_a = match row_a {
                            Some(z) => z,
                            None => cur,
                        };
                        let src_c = match row_b {
                            Some(z) => z,
                            None => cur,
                        };
                        let si = bilinear_slices(
                            simd,
                            &src_a[xa0..xa0 + block],
                            &src_a[xb0..xb0 + block],
                            &src_c[xa0..xa0 + block],
                            &src_c[xb0..xb0 + block],
                            fx_v,
                            s_gy,
                            s_fy,
                        );
                        simd.deinterleave_shfl_f32s(si)
                    };
                    blend_store!(dst, bx, s);
                });
            }
        }
        let scalar_asc = |lo: usize, hi: usize, out_row: &mut [f32]| {
            let mut x = lo.max(alo);
            let stop = hi.min(ahi);
            while x < stop {
                let (xa, xb, fx) = flip[x];
                pickup_inplace_scalar_px(out_row, row_a, row_b, x, xa, xb, fx, gy, fy, cov_row[x], strength);
                x += 1;
            }
        };
        let scalar_desc = |lo: usize, hi: usize, out_row: &mut [f32]| {
            let mut x = hi.min(ahi);
            let stop = lo.max(alo);
            while x > stop {
                x -= 1;
                let (xa, xb, fx) = flip[x];
                pickup_inplace_scalar_px(out_row, row_a, row_b, x, xa, xb, fx, gy, fy, cov_row[x], strength);
            }
        };
        if reverse {
            let simd_start = start + n * lanes;
            scalar_desc(end, width, row);
            scalar_desc(simd_start, end, row);
            scalar_desc(0, start, row);
        } else {
            scalar_asc(0, start, row);
            scalar_asc(start + n * lanes, width, row);
        }
    }
}
/// One RGBA pixel of SAI pass 2 (laying the carrier down over the dab footprint), expression
/// order preserved.
#[inline]
#[allow(clippy::too_many_arguments)]
fn sai_p2_scalar_px(
    next_data: &[f32],
    cols: &[(usize, usize, f32)],
    ya: usize,
    yb: usize,
    fy: f32,
    cov: f32,
    x: usize,
    pixel: &mut [f32],
    mix_strength: f32,
    concentration: f32,
    output_strength: f32,
) {
    if cov <= 0.0 {
        return;
    }
    let coverage = (cov * mix_strength * concentration * output_strength).clamp(0.0, 1.0);
    if coverage <= 0.0 {
        return;
    }
    let (xa, xb, fx) = cols[x];
    let carried = bilinear4(next_data, ya + xa, ya + xb, yb + xa, yb + xb, fx, 1.0 - fy, fy);
    let sa = carried[3] * coverage;
    if sa <= 0.0 {
        return;
    }
    let da = pixel[3];
    let omsa = 1.0 - sa;
    let result_a = sa + da * omsa;
    let denom = result_a.max(1e-6);
    pixel[0] = (carried[0] * coverage + pixel[0] * da * omsa) / denom;
    pixel[1] = (carried[1] * coverage + pixel[1] * da * omsa) / denom;
    pixel[2] = (carried[2] * coverage + pixel[2] * da * omsa) / denom;
    pixel[3] = result_a;
}

/// One row of SAI pass 2: the interior columns run as contiguous SIMD bilinear samples.
struct SaiPass2Row<'a> {
    next_data: &'a [f32],
    cols: &'a [(usize, usize, f32)],
    cols_run: (usize, usize),
    /// Clamped border runs with a constant source column and `fx == 0`: `(start, end, source offset)`.
    pre: (usize, usize, usize),
    suf: (usize, usize, usize),
    ya: usize,
    yb: usize,
    fy: f32,
    cov_row: &'a [f32],
    row_data: &'a mut [f32],
    width: usize,
    mix_strength: f32,
    concentration: f32,
    output_strength: f32,
}

impl pulp::WithSimd for SaiPass2Row<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        use crate::mix_simd::{bilinear_slices, lane_perm, load_lanes, load_planes, load_regs, store_planes};
        let lanes = S::F32_LANES;
        let perm = lane_perm(simd);
        let (rx0, rx1) = self.cols_run;
        let SaiPass2Row {
            next_data,
            cols,
            ya,
            yb,
            fy,
            cov_row,
            row_data,
            width,
            mix_strength,
            concentration,
            output_strength,
            pre,
            suf,
            ..
        } = self;
        let scalar = |x: usize, out: &mut [f32]| {
            sai_p2_scalar_px(next_data, cols, ya, yb, fy, cov_row[x], x, out, mix_strength, concentration, output_strength);
        };
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let eps = simd.splat_f32s(1e-6);
        let mix = simd.splat_f32s(mix_strength);
        let conc = simd.splat_f32s(concentration);
        let out_s = simd.splat_f32s(output_strength);
        let gy_s = 1.0 - fy;
        let gy = simd.splat_f32s(gy_s);
        let fy_v = simd.splat_f32s(fy);
        let identity_row = fy == 0.0;
        // Clamped border columns all sample the same carrier column with `fx == 0`, so the
        // carried pixel is a constant vector for the whole run; splat it instead of falling back
        // to scalar pixels.
        macro_rules! const_carried {
            ($off:expr) => {{
                let o = $off;
                [
                    simd.splat_f32s(next_data[ya + o] * gy_s + next_data[yb + o] * fy),
                    simd.splat_f32s(next_data[ya + o + 1] * gy_s + next_data[yb + o + 1] * fy),
                    simd.splat_f32s(next_data[ya + o + 2] * gy_s + next_data[yb + o + 2] * fy),
                    simd.splat_f32s(next_data[ya + o + 3] * gy_s + next_data[yb + o + 3] * fy),
                ]
            }};
        }
        macro_rules! blend_block {
            ($out_chunk:expr, $cov_chunk:expr, $carried:expr) => {{
                let out_chunk: &mut [f32] = $out_chunk;
                let carried: [S::f32s; 4] = $carried;
                let cov = load_lanes::<S>($cov_chunk, &perm);
                let coverage = simd.min_f32s(
                    simd.max_f32s(simd.mul_f32s(simd.mul_f32s(simd.mul_f32s(cov, mix), conc), out_s), zero),
                    one,
                );
                let px = load_planes(simd, out_chunk);
                let da = px[3];
                let sa = simd.mul_f32s(carried[3], coverage);
                let active = simd.greater_than_f32s(sa, zero);
                let omsa = simd.sub_f32s(one, sa);
                let result_a = simd.add_f32s(sa, simd.mul_f32s(da, omsa));
                let denom = simd.max_f32s(result_a, eps);
                let num0 = simd.add_f32s(
                    simd.mul_f32s(carried[0], coverage),
                    simd.mul_f32s(simd.mul_f32s(px[0], da), omsa),
                );
                let num1 = simd.add_f32s(
                    simd.mul_f32s(carried[1], coverage),
                    simd.mul_f32s(simd.mul_f32s(px[1], da), omsa),
                );
                let num2 = simd.add_f32s(
                    simd.mul_f32s(carried[2], coverage),
                    simd.mul_f32s(simd.mul_f32s(px[2], da), omsa),
                );
                let out = [
                    simd.select_f32s(active, simd.div_f32s(num0, denom), px[0]),
                    simd.select_f32s(active, simd.div_f32s(num1, denom), px[1]),
                    simd.select_f32s(active, simd.div_f32s(num2, denom), px[2]),
                    simd.select_f32s(active, result_a, px[3]),
                ];
                store_planes(simd, out_chunk, out);
            }};
        }
        let block = lanes * 4;
        let mut x = 0usize;
        if pre.0 < pre.1 && pre.0 == 0 {
            let carried = const_carried!(pre.2);
            let end = pre.1.min(width);
            let n = end / lanes;
            if n > 0 {
                let cov_len = n * lanes;
                let out_span = &mut row_data[..cov_len * 4];
                let cov_span = &cov_row[..cov_len];
                for (o, c) in out_span.chunks_exact_mut(block).zip(cov_span.chunks_exact(lanes)) {
                    blend_block!(o, c, carried);
                }
                x = cov_len;
            }
        }
        while x < rx0 && x < width {
            scalar(x, &mut row_data[x * 4..(x + 1) * 4]);
            x += 1;
        }
        if rx0 < rx1 && x < width {
            let end = rx1.min(width);
            let n = if end > x { (end - x) / lanes } else { 0 };
            if n > 0 {
                let cov_len = n * lanes;
                let span = cov_len * 4;
                let xa0 = cols[x].0;
                let out_span = &mut row_data[x * 4..x * 4 + span];
                let cov_span = &cov_row[x..x + cov_len];
                if identity_row {
                    let a_span = &next_data[ya + xa0..ya + xa0 + span];
                    if cols[x].2 == 0.0 {
                        for ((o, c), car) in out_span
                            .chunks_exact_mut(block)
                            .zip(cov_span.chunks_exact(lanes))
                            .zip(a_span.chunks_exact(block))
                        {
                            let carried = load_planes(simd, car);
                            blend_block!(o, c, carried);
                        }
                    } else {
                        // `fy == 0`: the lower row is multiplied by zero, so only the two top taps
                        // contribute. Keep the separate mul/add order of `bilinear_channel`.
                        let fx = simd.splat_f32s(cols[x].2);
                        let b_span = &next_data[ya + xa0 + 4..ya + xa0 + 4 + span];
                        for ((o, c), (a, b)) in out_span
                            .chunks_exact_mut(block)
                            .zip(cov_span.chunks_exact(lanes))
                            .zip(a_span.chunks_exact(block).zip(b_span.chunks_exact(block)))
                        {
                            let a = load_regs::<S>(a);
                            let b = load_regs::<S>(b);
                            let si = [
                                simd.add_f32s(a[0], simd.mul_f32s(simd.sub_f32s(b[0], a[0]), fx)),
                                simd.add_f32s(a[1], simd.mul_f32s(simd.sub_f32s(b[1], a[1]), fx)),
                                simd.add_f32s(a[2], simd.mul_f32s(simd.sub_f32s(b[2], a[2]), fx)),
                                simd.add_f32s(a[3], simd.mul_f32s(simd.sub_f32s(b[3], a[3]), fx)),
                            ];
                            let carried = simd.deinterleave_shfl_f32s(si);
                            blend_block!(o, c, carried);
                        }
                    }
                } else {
                    let fx = simd.splat_f32s(cols[x].2);
                    let a_span = &next_data[ya + xa0..ya + xa0 + span];
                    let b_span = &next_data[ya + xa0 + 4..ya + xa0 + 4 + span];
                    let c_span = &next_data[yb + xa0..yb + xa0 + span];
                    let d_span = &next_data[yb + xa0 + 4..yb + xa0 + 4 + span];
                    for (((((o, c), a), b), cc), dd) in out_span
                        .chunks_exact_mut(block)
                        .zip(cov_span.chunks_exact(lanes))
                        .zip(a_span.chunks_exact(block))
                        .zip(b_span.chunks_exact(block))
                        .zip(c_span.chunks_exact(block))
                        .zip(d_span.chunks_exact(block))
                    {
                        let carried_i = bilinear_slices(simd, a, b, cc, dd, fx, gy, fy_v);
                        let carried = simd.deinterleave_shfl_f32s(carried_i);
                        blend_block!(o, c, carried);
                    }
                }
                x += cov_len;
            }
        }
        if suf.0 < suf.1 {
            while x < suf.0 && x < width {
                scalar(x, &mut row_data[x * 4..(x + 1) * 4]);
                x += 1;
            }
            if x == suf.0 && x < width {
                let carried = const_carried!(suf.2);
                let end = suf.1.min(width);
                let n = if end > x { (end - x) / lanes } else { 0 };
                if n > 0 {
                    let cov_len = n * lanes;
                    let out_span = &mut row_data[x * 4..x * 4 + cov_len * 4];
                    let cov_span = &cov_row[x..x + cov_len];
                    for (o, c) in out_span.chunks_exact_mut(block).zip(cov_span.chunks_exact(lanes)) {
                        blend_block!(o, c, carried);
                    }
                    x += cov_len;
                }
            }
        }
        while x < width {
            scalar(x, &mut row_data[x * 4..(x + 1) * 4]);
            x += 1;
        }
    }
}
impl Transport {
    pub fn new(brush: &BrushSettings, alpha: Option<usize>) -> Self {
        // Warm the Rayon worker pool once here so the first mixed dab doesn't pay thread-startup
        // latency inside a stroke's frame budget.
        let _ = rayon::join(|| (), || ());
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
            blur_out: None,
            pickup_snapshot: None,
            pickup_halo: Vec::new(),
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

    /// V3 pickup for a moving RGBA dab without copying the whole footprint: rows and columns are
    /// visited in dependency order and only cross-band source rows are preserved as a halo.
    fn pickup_in_place(&mut self, work: &mut Region, fp: &Footprint, rect: Rect, ox: f64, oy: f64) {
        let arch = pulp::Arch::new();
        let width = rect.width() as usize;
        let height = rect.height() as usize;
        let row_len = width * 4;
        let wstride = work.width() as usize * 4;
        let base_off = (rect.x0 - work.rect.x0) as usize * 4;
        let row0 = (rect.y0 - work.rect.y0) as usize;
        let strength = fp.dab.mix_strength;
        let flip: Vec<(usize, usize, f32)> = (0..width)
            .map(|i| {
                let x = rect.x0 + i as i32;
                let c = (f64::from(x) + ox).clamp(f64::from(rect.x0), f64::from(rect.x1 - 1));
                let fl = c.floor();
                let ix = fl as i32;
                let jx = (ix + 1).min(rect.x1 - 1);
                ((ix - rect.x0) as usize * 4, (jx - rect.x0) as usize * 4, (c - fl) as f32)
            })
            .collect();
        let rows: Vec<(usize, usize, f32)> = (0..height)
            .map(|i| {
                let y = rect.y0 + i as i32;
                let c = (f64::from(y) + oy).clamp(f64::from(rect.y0), f64::from(rect.y1 - 1));
                let fl = c.floor();
                let iy = fl as i32;
                let jy = (iy + 1).min(rect.y1 - 1);
                ((iy - rect.y0) as usize, (jy - rect.y0) as usize, (c - fl) as f32)
            })
            .collect();
        let flip_run = linear_x_run(&flip);
        let reverse = ox < 0.0;
        let descending = oy < 0.0;
        let fw = fp.rect.width() as usize;
        let cov_base = (rect.x0 - fp.rect.x0) as usize;
        let cov_y0 = (rect.y0 - fp.rect.y0) as usize;
        let nbands = if height == 0 {
            0
        } else {
            rayon::current_num_threads().max(1).min(height)
        };
        let mut specs: Vec<(usize, usize, usize)> = Vec::with_capacity(nbands);
        let mut total = 0usize;
        for bi in 0..nbands {
            let b0 = bi * height / nbands;
            let b1 = (bi + 1) * height / nbands;
            if descending {
                let min_src = rows[b0].0;
                if min_src < b0 {
                    let count = b0 - min_src;
                    specs.push((min_src, count, total));
                    total += count;
                } else {
                    specs.push((0, 0, total));
                }
            } else {
                let (a, b, fy) = rows[b1 - 1];
                let max_src = if fy == 0.0 { a } else { b };
                if max_src >= b1 {
                    let count = max_src - b1 + 1;
                    specs.push((b1, count, total));
                    total += count;
                } else {
                    specs.push((0, 0, total));
                }
            }
        }
        let mut halo = std::mem::take(&mut self.pickup_halo);
        halo.resize(total * row_len, 0.0);
        if total > 0 {
            let src = work.data.as_slice();
            for &(start_row, count, hoff) in &specs {
                for k in 0..count {
                    let lr = start_row + k;
                    let s = (row0 + lr) * wstride + base_off;
                    let d = (hoff + k) * row_len;
                    halo[d..d + row_len].copy_from_slice(&src[s..s + row_len]);
                }
            }
        }
        let halo_ref = &halo;
        let specs_ref = &specs;
        let rows_ref = &rows;
        let flip_ref = &flip;
        let mut bands: Vec<(usize, usize, &mut [f32])> = Vec::with_capacity(nbands);
        {
            let mut rest = &mut work.data[row0 * wstride..(row0 + height) * wstride];
            for bi in 0..nbands {
                let b0 = bi * height / nbands;
                let b1 = (bi + 1) * height / nbands;
                let (band, tail) = rest.split_at_mut((b1 - b0) * wstride);
                bands.push((b0, b1, band));
                rest = tail;
            }
        }
        bands.into_par_iter().enumerate().for_each(|(bi, (b0, b1, band))| {
            let rows_in_band = b1 - b0;
            let (hstart, hcount, hoff) = specs_ref[bi];
            let run_row = |r: usize, cur_local: &mut [f32], a_other: Option<&[f32]>, b_other: Option<&[f32]>| {
                let cov_full = &fp.cov[(cov_y0 + r) * fw + cov_base..][..width];
                let (lo, hi) = active_cov_span(cov_full);
                if lo >= hi {
                    return;
                }
                let (_, _, fy) = rows_ref[r];
                let gy = 1.0 - fy;
                let b_other = if fy == 0.0 { None } else { b_other };
                arch.dispatch(PickupInPlaceRowV2 {
                    row: cur_local,
                    row_a: a_other,
                    row_b: b_other,
                    flip: flip_ref,
                    flip_run,
                    fy,
                    gy,
                    cov_row: cov_full,
                    width,
                    active_lo: lo,
                    active_hi: hi,
                    strength,
                    reverse,
                });
            };
            if !descending {
                let mut rest = band;
                for j in 0..rows_in_band {
                    let r = b0 + j;
                    let (cur_full, after) = rest.split_at_mut(wstride);
                    let cur_local = &mut cur_full[base_off..base_off + row_len];
                    let (lya, lyb, fy) = rows_ref[r];
                    debug_assert!(lya >= r && lyb >= lya);
                    let a_other: Option<&[f32]> = if lya == r {
                        None
                    } else if lya < b1 {
                        let off = (lya - (r + 1)) * wstride + base_off;
                        Some(&after[off..off + row_len])
                    } else {
                        let k = hoff + (lya - hstart);
                        debug_assert!(lya >= hstart && k < hoff + hcount);
                        Some(&halo_ref[k * row_len..k * row_len + row_len])
                    };
                    let b_other: Option<&[f32]> = if fy == 0.0 {
                        None
                    } else if lyb == r {
                        None
                    } else if lyb < b1 {
                        let off = (lyb - (r + 1)) * wstride + base_off;
                        Some(&after[off..off + row_len])
                    } else {
                        let k = hoff + (lyb - hstart);
                        debug_assert!(lyb >= hstart && k < hoff + hcount);
                        Some(&halo_ref[k * row_len..k * row_len + row_len])
                    };
                    run_row(r, cur_local, a_other, b_other);
                    rest = after;
                }
            } else {
                for j in (0..rows_in_band).rev() {
                    let r = b0 + j;
                    let (before, tail) = band[..(j + 1) * wstride].split_at_mut(j * wstride);
                    let cur_full = &mut tail[..wstride];
                    let cur_local = &mut cur_full[base_off..base_off + row_len];
                    let (lya, lyb, fy) = rows_ref[r];
                    let a_other: Option<&[f32]> = if lya == r {
                        None
                    } else if lya >= b0 {
                        let off = (lya - b0) * wstride + base_off;
                        Some(&before[off..off + row_len])
                    } else {
                        let k = hoff + (lya - hstart);
                        debug_assert!(lya >= hstart && k < hoff + hcount);
                        Some(&halo_ref[k * row_len..k * row_len + row_len])
                    };
                    let b_other: Option<&[f32]> = if fy == 0.0 {
                        None
                    } else if lyb == r {
                        None
                    } else if lyb >= b0 && lyb < r {
                        let off = (lyb - b0) * wstride + base_off;
                        Some(&before[off..off + row_len])
                    } else {
                        let k = hoff + lyb.saturating_sub(hstart);
                        debug_assert!(lyb < b0 && k < hoff + hcount);
                        Some(&halo_ref[k * row_len..k * row_len + row_len])
                    };
                    run_row(r, cur_local, a_other, b_other);
                }
            }
        });
        self.pickup_halo = halo;
    }

    fn pickup_dab(&mut self, work: &mut Region, fp: &Footprint) {
        let arch = pulp::Arch::new();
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
        let ch = work.ch;
        let w = work.width();
        let pigment = self.pigment;
        let strength = fp.dab.mix_strength;
        let alpha = self.alpha.filter(|a| *a < work.ch);
        let fast = ch == 4 && alpha == Some(3) && pigment <= 0.0;
        // A stationary dab samples every pixel from itself: the colour channels stay untouched
        // and only the alpha composite changes, so no snapshot copy is needed.
        if fast && ox == 0.0 && oy == 0.0 {
            let fw = fp.rect.width() as usize;
            let cov_base = (rect.x0 - fp.rect.x0) as usize;
            let row0 = (rect.y0 - work.rect.y0) as usize;
            let row1 = (rect.y1 - work.rect.y0) as usize;
            let base_x = (rect.x0 - work.rect.x0) as usize;
            let width = rect.width() as usize;
            let stride = w * 4;
            let cov_y0 = (rect.y0 - fp.rect.y0) as usize;
            let process = |xi_row: usize, row_data: &mut [f32]| {
                let cov_full = &fp.cov[(cov_y0 + xi_row) * fw + cov_base..][..width];
                let (lo, hi) = active_cov_span(cov_full);
                if lo >= hi {
                    return;
                }
                let cov_row = &cov_full[lo..hi];
                let out_row = &mut row_data[(base_x + lo) * 4..(base_x + hi) * 4];
                arch.dispatch(PickupAlphaRow { cov_row, out_row, width: hi - lo, strength });
            };
            let data = &mut work.data[row0 * stride..row1 * stride];
            if (row1 - row0) * width >= 16384 {
                let band_rows = crate::mix_simd::row_band(row1 - row0);
                data.par_chunks_mut(stride * band_rows).enumerate().for_each(|(band, rows)| {
                    for (j, row) in rows.chunks_mut(stride).enumerate() {
                        process(band * band_rows + j, row);
                    }
                });
            } else {
                for (i, row) in data.chunks_mut(stride).enumerate() {
                    process(i, row);
                }
            }
            return;
        }
        if fast {
            self.pickup_in_place(work, fp, rect, ox, oy);
            return;
        }
        // Only the dab rectangle, shifted by the carry, is sampled; clamping against the same
        // `work.rect` at the borders keeps this identical to a full snapshot. Single-dab calls
        // pass `work.rect == rect`, so the snapshot is just the dab rectangle, which also lets a
        // dense batch window run every dab in the queue without changing any sampled coordinate.
        let bounds = rect;
        let mut snapshot = self.pickup_snapshot.take().unwrap_or_else(|| Region::new(bounds, work.ch));
        copy_region(&mut snapshot, work, bounds);
        let sr = snapshot.rect;
        let sw = snapshot.width();
        let sw_ch = sw * ch;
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
            let base_x = (rect.x0 - work.rect.x0) as usize;
            let width = rect.width() as usize;
            let snap = snapshot.data.as_slice();
            let stride = w * 4;
            let flip_run = linear_x_run(&flip);
            let process = |xi_row: usize, row_data: &mut [f32]| {
                let (ya, yb, fy) = rows[xi_row];
                let gy = 1.0 - fy;
                let r0 = (ya - sr.y0 as usize) * sw_ch;
                let r1 = (yb - sr.y0 as usize) * sw_ch;
                let cov_row = &fp.cov[(rect.y0 + xi_row as i32 - fp.rect.y0) as usize * fw + cov_base..][..width];
                let out_row = &mut row_data[base_x * 4..(base_x + width) * 4];
                arch.dispatch(PickupRow {
                    snap,
                    flip: &flip,
                    flip_run,
                    r0,
                    r1,
                    fy,
                    gy,
                    cov_row,
                    row_data: out_row,
                    width,
                    sw_ch,
                    strength,
                });
            };
            let data = &mut work.data[row0 * stride..row1 * stride];
            if (row1 - row0) * width >= 16384 {
                let band_rows = crate::mix_simd::row_band(row1 - row0);
                data.par_chunks_mut(stride * band_rows).enumerate().for_each(|(band, rows)| {
                    for (j, row) in rows.chunks_mut(stride).enumerate() {
                        process(band * band_rows + j, row);
                    }
                });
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
        let arch = pulp::Arch::new();
        let wr = work.rect;
        let dab_rect = fp.rect.intersect(&wr);
        if dab_rect.is_empty() {
            return;
        }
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
        let ww = work.width() as usize;
        let wstride = ww * ch;
        // Clamp the sampled coordinates to the dab rect exactly like a standalone dab does,
        // even when `work` is a larger dense window shared by a batch of dabs.
        let mut work_cols = axis_table(side, dab_rect.x0, dab_rect.x1 - 1, ch, |x| {
            let dx = f64::from(x) + 0.5 - half;
            center.x + dx - 0.5
        });
        let col_shift = (dab_rect.x0 - wr.x0) as usize * ch;
        if col_shift > 0 {
            for c in &mut work_cols {
                c.0 += col_shift;
                c.1 += col_shift;
            }
        }
        let mut work_rows = axis_table(side, dab_rect.y0, dab_rect.y1 - 1, wstride, |y| {
            let dy = f64::from(y) + 0.5 - half;
            center.y + dy - 0.5
        });
        let row_shift = (dab_rect.y0 - wr.y0) as usize * wstride;
        if row_shift > 0 {
            for r in &mut work_rows {
                r.0 += row_shift;
                r.1 += row_shift;
            }
        }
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
        let parallel_p1 = (side as usize) * (side as usize) >= 16384;
        let fast4 = ch == 4;
        if fast4 && alpha == Some(3) {
            let work_run = linear_x_run(&work_cols);
            let carrier_run = carrier_tables.as_ref().map_or((0, 0), |(_, cols, _)| linear_x_run(cols));
            let carrier_data = carrier_tables.as_ref().map(|(data, _, _)| data.as_slice());
            let carrier_cols = carrier_tables.as_ref().map(|(_, cols, _)| cols.as_slice());
            let work_data = work.data.as_slice();
            let build_row = |row: usize, next_row: &mut [f32]| {
                let (ya, yb, fy) = work_rows[row];
                let work_a = &work_data[ya..ya + wstride];
                let work_b = &work_data[yb..yb + wstride];
                let (cya, cyb, cfy) = match &carrier_tables {
                    Some((_, _, crows)) => crows[row],
                    None => (0, 0, 0.0),
                };
                arch.dispatch(SaiPass1Row {
                    work_a,
                    work_b,
                    carrier_data,
                    work_cols: &work_cols,
                    carrier_cols,
                    fy,
                    cya,
                    cyb,
                    cfy,
                    effective_strength,
                    effective_water,
                    work_run,
                    carrier_run,
                    side: side as usize,
                    next_row,
                });
            };
            if parallel_p1 {
                let band_rows = crate::mix_simd::row_band(side as usize);
                let row_len = side as usize * 4;
                next.data.par_chunks_mut(row_len * band_rows).enumerate().for_each(|(band, rows)| {
                    for (j, next_row) in rows.chunks_mut(row_len).enumerate() {
                        build_row(band * band_rows + j, next_row);
                    }
                });
            } else {
                for (row, next_row) in next.data.chunks_mut(side as usize * 4).enumerate() {
                    build_row(row, next_row);
                }
            }
        } else if fast4 {
            let work_data = work.data.as_slice();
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
                let band_rows = crate::mix_simd::row_band(side as usize);
                let row_len = side as usize * 4;
                next.data.par_chunks_mut(row_len * band_rows).enumerate().for_each(|(band, rows)| {
                    for (j, next_row) in rows.chunks_mut(row_len).enumerate() {
                        build_row(band * band_rows + j, next_row);
                    }
                });
            } else {
                for (row, next_row) in next.data.chunks_mut(side as usize * 4).enumerate() {
                    build_row(row, next_row);
                }
            }
        } else {
            let work_data = work.data.as_slice();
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
        let rect = dab_rect;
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
            let cols_run = linear_x_run(&cols);
            let pre = if cols_run.0 > 0 && cols_run.0 < cols_run.1 {
                let a = cols[0].0;
                if cols[..cols_run.0].iter().all(|c| c.2 == 0.0 && c.0 == a) { (0, cols_run.0, a) } else { (0, 0, 0) }
            } else {
                (0, 0, 0)
            };
            let suf_start = if cols_run.1 > cols_run.0 { cols_run.1 } else { 0 };
            let suf = if suf_start < cols.len() {
                let a = cols[suf_start].0;
                if cols[suf_start..].iter().all(|c| c.2 == 0.0 && c.0 == a) { (suf_start, cols.len(), a) } else { (0, 0, 0) }
            } else {
                (0, 0, 0)
            };
            let base_x = (rect.x0 - work.rect.x0) as usize * 4;
            let process = |row: usize, row_data: &mut [f32]| {
                let (ya, yb, fy) = rows[row];
                let cov_full = &fp.cov[(cov_y0 + row) * fw + cov_base..][..width];
                let (lo, hi) = active_cov_span(cov_full);
                if lo >= hi {
                    return;
                }
                let active = hi - lo;
                let cov_row = &cov_full[lo..hi];
                let out_row = &mut row_data[base_x + lo * 4..base_x + hi * 4];
                arch.dispatch(SaiPass2Row {
                    next_data,
                    cols: &cols[lo..hi],
                    cols_run: clip_run(cols_run, lo, hi),
                    pre: clip_const_span(pre, lo, hi),
                    suf: clip_const_span(suf, lo, hi),
                    ya,
                    yb,
                    fy,
                    cov_row,
                    row_data: out_row,
                    width: active,
                    mix_strength,
                    concentration,
                    output_strength,
                });
            };
            if (row1 - row0) * width >= 16384 {
                let band_rows = crate::mix_simd::row_band(row1 - row0);
                data.par_chunks_mut(wstride * band_rows).enumerate().for_each(|(band, rows_data)| {
                    for (j, row_data) in rows_data.chunks_mut(wstride).enumerate() {
                        process(band * band_rows + j, row_data);
                    }
                });
            } else {
                for (i, row_data) in data.chunks_mut(wstride).enumerate() {
                    process(i, row_data);
                }
            }
        } else {
            let base_x = (rect.x0 - work.rect.x0) as usize * ch;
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
                    let pixel = &mut row_data[base_x + x * ch..base_x + (x + 1) * ch];
                    over_carried(pixel, &carried[..ch], alpha, coverage, pigment);
                }
            };
            if (row1 - row0) * width >= 16384 {
                let band_rows = crate::mix_simd::row_band(row1 - row0);
                data.par_chunks_mut(wstride * band_rows).enumerate().for_each(|(band, rows)| {
                    for (j, row_data) in rows.chunks_mut(wstride).enumerate() {
                        process(band * band_rows + j, row_data);
                    }
                });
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

    /// Blur one dab in `work` (standalone path): the region itself is the pre-blur snapshot;
    /// every pixel of the dab rect is rewritten and written back in place.
    fn blur(&mut self, work: &mut Region, fp: &Footprint) {
        let work_ch = work.ch;
        let rect = fp.rect.intersect(&work.rect);
        if rect.is_empty() || work_ch == 0 || !(fp.dab.blur_strength > 0.0) {
            return;
        }
        let mut out = self.blur_out.take().unwrap_or_else(|| Region::new(rect, work_ch));
        out.rect = rect;
        out.ch = work_ch;
        let len = rect.width() as usize * rect.height() as usize * work_ch;
        if out.data.len() != len {
            out.data.resize(len, 0.0);
        }
        self.blur_into(work, &mut out, fp);
        write_sub(work, &out, rect);
        self.blur_out = Some(out);
    }

    /// Blur one dab from an external pre-blur snapshot (`snap` must cover the dab plus the
    /// kernel's reach) into `out`, whose rect becomes the dab rect. The lane transport gathers
    /// only this snapshot from its sparse layer instead of copying an inflated halo region.
    pub(crate) fn blur_snapshot_into(&mut self, snap: &Region, out: &mut Region, fp: &Footprint) {
        let rect = fp.rect.intersect(&snap.rect);
        let ch = snap.ch;
        if rect.is_empty() || ch == 0 || !(fp.dab.blur_strength > 0.0) {
            return;
        }
        out.rect = rect;
        out.ch = ch;
        let len = rect.width() as usize * rect.height() as usize * ch;
        if out.data.len() != len {
            out.data.resize(len, 0.0);
        }
        self.blur_into(snap, out, fp);
    }

    /// Blur one dab directly inside a dense `work` region (the lane's batched window): the
    /// region itself is the pre-blur snapshot, so no halo copy is needed; only the dab rect is
    /// rewritten in place.
    pub(crate) fn blur_dense(&mut self, work: &mut Region, fp: &Footprint) {
        let work_ch = work.ch;
        let rect = fp.rect.intersect(&work.rect);
        if rect.is_empty() || work_ch == 0 || !(fp.dab.blur_strength > 0.0) {
            return;
        }
        let mut out = self.blur_out.take().unwrap_or_else(|| Region::new(rect, work_ch));
        out.rect = rect;
        out.ch = work_ch;
        let len = rect.width() as usize * rect.height() as usize * work_ch;
        if out.data.len() != len {
            out.data.resize(len, 0.0);
        }
        if fp.dab.alpha > 1e-4 {
            self.blur_into(work, &mut out, fp);
            write_sub(work, &out, rect);
        }
        self.blur_out = Some(out);
    }

    /// C3's `renderBlurStamp`: for every pixel of `out.rect`, mix the old pixel with the
    /// premultiplied average of nine point samples around it (`sampleBlur9`) by `tip mask ×
    /// blur strength`. The flow (`dab.alpha`) is divided back out of `fp.cov`, so the blur amount
    /// is the coverage mask alone and a low-flow brush blurs as strongly as a full-flow one.
    fn blur_into(&self, snap: &Region, out: &mut Region, fp: &Footprint) {
        let alpha = self.alpha.filter(|a| *a < snap.ch);
        let work_ch = snap.ch;
        let n = work_ch.min(MAX_CHANNELS);
        let dab = &fp.dab;
        let strength = dab.blur_strength.clamp(0.0, 1.0);
        let rect = out.rect.intersect(&snap.rect);
        if rect.is_empty() {
            return;
        }
        if strength <= 0.0 || n == 0 || !(dab.alpha > 1e-4) {
            write_sub(out, snap, rect);
            return;
        }
        let radius = f64::from((dab.radius * (0.18 + dab.blur_strength * 0.82)).clamp(1.5, 127.0));
        let inv_alpha = 1.0 / dab.alpha;
        let taps = BlurTaps::new(radius);
        let (sx0, sy0, sx1, sy1) = (snap.rect.x0, snap.rect.y0, snap.rect.x1, snap.rect.y1);
        let sw_ch = snap.width() * work_ch;
        let out_w = rect.width() as usize;
        let out_stride = out_w * work_ch;
        // Interior pixels where all nine taps stay inside the snapshot skip the per-tap clamp.
        let (mut min_dx, mut max_dx, mut min_dy, mut max_dy) = (0, 0, 0, 0);
        for k in 0..9 {
            min_dx = min_dx.min(taps.dx[k]);
            max_dx = max_dx.max(taps.dx[k]);
            min_dy = min_dy.min(taps.dy[k]);
            max_dy = max_dy.max(taps.dy[k]);
        }
        let inner_x0 = (sx0 - min_dx).max(rect.x0);
        let inner_x1 = (sx1 - max_dx).min(rect.x1);
        let inner_y0 = (sy0 - min_dy).max(rect.y0);
        let inner_y1 = (sy1 - max_dy).min(rect.y1);
        let target = self.settings.blur_color_target;
        let fw = fp.rect.width() as usize;
        let (fx0, fy0) = (fp.rect.x0, fp.rect.y0);
        let rgba_fast = work_ch == 4 && alpha == Some(3);
        let scale = inv_alpha * strength;
        let fast_rgba = rgba_fast && target.is_none();
        let data = &mut out.data[..out_stride * rect.height() as usize];
        let process = |row_index: usize, row_data: &mut [f32], cov4: &mut Vec<f32>| {
            let y = rect.y0 + row_index as i32;
            let cov_row = &fp.cov[(y - fy0) as usize * fw + (rect.x0 - fx0) as usize..][..out_w];
            let mut row_off = [0usize; 9];
            for k in 0..9 {
                let yy = (y + taps.dy[k]).clamp(sy0, sy1 - 1);
                row_off[k] = (yy - sy0) as usize * sw_ch;
            }
            let inner_row = y >= inner_y0 && y < inner_y1;
            let col0 = (rect.x0 - sx0) as isize * work_ch as isize;
            if fast_rgba {
                // Columns whose horizontal taps all stay inside the snapshot; rows already clamp
                // their vertical taps in `row_off`, so every row can use this range.
                let ix0 = (inner_x0 - rect.x0).clamp(0, out_w as i32) as usize;
                let ix1 = ((inner_x1 - rect.x0).clamp(0, out_w as i32) as usize).max(ix0);
                for xi in 0..ix0 {
                    let out_ch = &mut row_data[xi * 4..xi * 4 + 4];
                    let amount = (cov_row[xi] * scale).clamp(0.0, 1.0);
                    blur_pixel_rgba_clamped(snap, row_off, sx0, sx1, rect.x0 + xi as i32, y, &taps, amount, out_ch);
                }
                let mut xi = ix0;
                if ix1 > ix0 {
                    let col = col0 + ix0 as isize * 4;
                    let run_w = ix1 - ix0;
                    cov4.clear();
                    cov4.reserve(run_w * 4);
                    for &c in &cov_row[ix0..ix1] {
                        let amount = (c * scale).clamp(0.0, 1.0);
                        cov4.extend_from_slice(&[amount; 4]);
                    }
                    let done = pulp::Arch::new().dispatch(BlurRgbaRun {
                        snap: &snap.data,
                        row_off,
                        dx: taps.dx,
                        col,
                        cov4,
                        out: &mut row_data[ix0 * 4..ix1 * 4],
                    });
                    xi = ix0 + done;
                }
                while xi < ix1 {
                    let out_ch = &mut row_data[xi * 4..xi * 4 + 4];
                    let amount = (cov_row[xi] * scale).clamp(0.0, 1.0);
                    if amount <= 0.0 {
                        let o = (row_off[0] as isize + col0 + xi as isize * 4) as usize;
                        out_ch.copy_from_slice(&snap.data[o..o + 4]);
                    } else {
                        let col = col0 + xi as isize * 4;
                        blur_pixel_rgba_fast(&snap.data, row_off, col, &taps, amount, out_ch);
                    }
                    xi += 1;
                }
                for xi in ix1..out_w {
                    let out_ch = &mut row_data[xi * 4..xi * 4 + 4];
                    let amount = (cov_row[xi] * scale).clamp(0.0, 1.0);
                    blur_pixel_rgba_clamped(snap, row_off, sx0, sx1, rect.x0 + xi as i32, y, &taps, amount, out_ch);
                }
            } else {
                for (xi, out_ch) in row_data.chunks_exact_mut(work_ch).enumerate() {
                    let x = rect.x0 + xi as i32;
                    let amount = (cov_row[xi] * scale).clamp(0.0, 1.0);
                    let old = snap.px(x, y);
                    if amount <= 0.0 {
                        out_ch.copy_from_slice(old);
                        continue;
                    }
                    if let Some(t) = target
                        && work_ch >= 3
                        && t[3] >= 0.0
                    {
                        let distance = ((old[0] - t[0]).powi(2) + (old[1] - t[1]).powi(2) + (old[2] - t[2]).powi(2)).sqrt();
                        if alpha.is_some_and(|a| old[a] <= 0.0001) || distance > t[3] {
                            out_ch.copy_from_slice(old);
                            continue;
                        }
                    }
                    let col = col0 + xi as isize * work_ch as isize;
                    if rgba_fast && inner_row && x >= inner_x0 && x < inner_x1 {
                        blur_pixel_rgba_fast(&snap.data, row_off, col, &taps, amount, out_ch);
                    } else if rgba_fast {
                        blur_pixel_rgba_clamped(snap, row_off, sx0, sx1, x, y, &taps, amount, out_ch);
                    } else {
                        blur_pixel_channels(snap, alpha, n, row_off, sx0, sx1, x, y, &taps, amount, out_ch);
                    }
                }
            }
        };
        if out_w * rect.height() as usize >= 4096 {
            data.par_chunks_mut(out_stride)
                .enumerate()
                .for_each_init(Vec::new, |cov4, (i, row)| process(i, row, cov4));
        } else {
            let mut cov4 = Vec::new();
            for (i, row) in data.chunks_mut(out_stride).enumerate() {
                process(i, row, &mut cov4);
            }
        }
    }
}

/// C3 `sampleBlur9`: one centre tap, four axis taps at `radius`, four diagonal taps at
/// `0.7 × radius`, with these weights (their sum is the normalising total, 1.14).
const BLUR_OFFSETS: [(f64, f64, f32); 9] = [
    (0.0, 0.0, 0.18),
    (0.0, -1.0, 0.14),
    (0.0, 1.0, 0.14),
    (-1.0, 0.0, 0.14),
    (1.0, 0.0, 0.14),
    (-0.7, -0.7, 0.10),
    (0.7, -0.7, 0.10),
    (-0.7, 0.7, 0.10),
    (0.7, 0.7, 0.10),
];
const BLUR_INV_TOTAL: f32 = 1.0 / 1.14;

/// Integer tap offsets for one dab. The taps are point samples (C3 reads the snapshot texel at
/// `floor(pixel + 0.5 + offset × radius)`), so the displacement is constant over the whole dab
/// rectangle and no per-pixel bilinear work is needed.
struct BlurTaps {
    dx: [i32; 9],
    dy: [i32; 9],
}

impl BlurTaps {
    fn new(radius: f64) -> Self {
        let mut dx = [0; 9];
        let mut dy = [0; 9];
        for k in 0..9 {
            dx[k] = (0.5 + BLUR_OFFSETS[k].0 * radius).floor() as i32;
            dy[k] = (0.5 + BLUR_OFFSETS[k].1 * radius).floor() as i32;
        }
        Self { dx, dy }
    }
}

/// `out := mix(old, blurred, amount)` in premultiplied space, RGBA fast path. Every pixel of the
/// output rectangle is written (skipped pixels keep the old pixel).
#[inline(always)]
fn blur_finish_rgba(old: [f32; 4], sum: &[f32; 4], amount: f32, out: &mut [f32]) {
    let old_a = old[3];
    let sampled_a = sum[3] * BLUR_INV_TOTAL;
    let result_a = old_a + (sampled_a - old_a) * amount;
    if result_a <= 1e-6 {
        out.copy_from_slice(&old);
        return;
    }
    let inv = 1.0 / result_a;
    let keep = old_a * (1.0 - amount);
    let take = amount * BLUR_INV_TOTAL;
    out[0] = (old[0] * keep + sum[0] * take) * inv;
    out[1] = (old[1] * keep + sum[1] * take) * inv;
    out[2] = (old[2] * keep + sum[2] * take) * inv;
    out[3] = result_a;
}

/// Weighted, premultiplied sum of the nine taps at the given float offsets. The centre tap is
/// `(0, 0)`, so `off[0]` is the pixel itself. The taps are summed as a balanced tree so the four
/// channel lanes stay independent and the dependency chains stay short.
#[inline(always)]
fn blur_sum_rgba(snap: &[f32], off: [usize; 9]) -> [f32; 4] {
    let tap = |k: usize, w: f32| -> [f32; 4] {
        let p = &snap[off[k]..off[k] + 4];
        let wa = w * p[3];
        [wa * p[0], wa * p[1], wa * p[2], wa]
    };
    let t0 = tap(0, BLUR_OFFSETS[0].2);
    let t1 = tap(1, BLUR_OFFSETS[1].2);
    let t2 = tap(2, BLUR_OFFSETS[2].2);
    let t3 = tap(3, BLUR_OFFSETS[3].2);
    let t4 = tap(4, BLUR_OFFSETS[4].2);
    let t5 = tap(5, BLUR_OFFSETS[5].2);
    let t6 = tap(6, BLUR_OFFSETS[6].2);
    let t7 = tap(7, BLUR_OFFSETS[7].2);
    let t8 = tap(8, BLUR_OFFSETS[8].2);
    let add = |x: [f32; 4], y: [f32; 4]| [x[0] + y[0], x[1] + y[1], x[2] + y[2], x[3] + y[3]];
    let s01 = add(t0, t1);
    let s23 = add(t2, t3);
    let s45 = add(t4, t5);
    let s67 = add(t6, t7);
    add(add(add(s01, s23), add(s45, s67)), t8)
}

/// One run of horizontally interior RGBA pixels of a blur row, rendered with whatever SIMD width
/// `pulp` picks at runtime (`S::F32_LANES` pixels per iteration, one register per channel plane).
struct BlurRgbaRun<'a> {
    snap: &'a [f32],
    row_off: [usize; 9],
    dx: [i32; 9],
    col: isize,
    /// Clamped blur amounts for the run, each repeated across the four RGBA lanes so it goes
    /// through the same `deinterleave_shfl_f32s` pixel-lane permutation as the snapshot pixels.
    cov4: &'a [f32],
    out: &'a mut [f32],
}

impl pulp::WithSimd for BlurRgbaRun<'_> {
    type Output = usize;

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) -> usize {
        blur_rgba_run_simd(simd, self.snap, &self.row_off, &self.dx, self.col, self.cov4, self.out)
    }
}

/// Processes the full SIMD blocks of `cov4.len() / 4` pixels and returns how many pixels were
/// written; the caller handles the remaining tail (and the clamped borders) on the scalar path.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn blur_rgba_run_simd<S: pulp::Simd>(
    simd: S,
    snap: &[f32],
    row_off: &[usize; 9],
    dx: &[i32; 9],
    col: isize,
    cov4: &[f32],
    out: &mut [f32],
) -> usize {
    let lanes = S::F32_LANES;
    let blocks = cov4.len() / 4 / lanes;
    if blocks == 0 {
        return 0;
    }
    let zero = simd.splat_f32s(0.0);
    let one = simd.splat_f32s(1.0);
    let inv_total = simd.splat_f32s(BLUR_INV_TOTAL);
    let eps = simd.splat_f32s(1e-6);
    let weights: [S::f32s; 9] = [
        simd.splat_f32s(BLUR_OFFSETS[0].2),
        simd.splat_f32s(BLUR_OFFSETS[1].2),
        simd.splat_f32s(BLUR_OFFSETS[2].2),
        simd.splat_f32s(BLUR_OFFSETS[3].2),
        simd.splat_f32s(BLUR_OFFSETS[4].2),
        simd.splat_f32s(BLUR_OFFSETS[5].2),
        simd.splat_f32s(BLUR_OFFSETS[6].2),
        simd.splat_f32s(BLUR_OFFSETS[7].2),
        simd.splat_f32s(BLUR_OFFSETS[8].2),
    ];
    for b in 0..blocks {
        let start = b * lanes;
        let cov_regs = S::as_simd_f32s(&cov4[start * 4..start * 4 + lanes * 4]).0;
        let amount = simd.deinterleave_shfl_f32s([cov_regs[0], cov_regs[1], cov_regs[2], cov_regs[3]])[0];
        let load = |k: usize| -> [S::f32s; 4] {
            let px = start as isize + dx[k] as isize;
            let o = (row_off[k] as isize + col + px * 4) as usize;
            let regs = S::as_simd_f32s(&snap[o..o + lanes * 4]).0;
            [regs[0], regs[1], regs[2], regs[3]]
        };
        let old = simd.deinterleave_shfl_f32s(load(0));
        let (old_r, old_g, old_b, old_a) = (old[0], old[1], old[2], old[3]);
        let w0a = simd.mul_f32s(weights[0], old_a);
        let mut sr = simd.mul_f32s(w0a, old_r);
        let mut sg = simd.mul_f32s(w0a, old_g);
        let mut sb = simd.mul_f32s(w0a, old_b);
        let mut sa = w0a;
        for k in 1..9 {
            let p = simd.deinterleave_shfl_f32s(load(k));
            let wa = simd.mul_f32s(weights[k], p[3]);
            sr = simd.mul_add_f32s(wa, p[0], sr);
            sg = simd.mul_add_f32s(wa, p[1], sg);
            sb = simd.mul_add_f32s(wa, p[2], sb);
            sa = simd.add_f32s(sa, wa);
        }
        let sampled_a = simd.mul_f32s(sa, inv_total);
        let result_a = simd.mul_add_f32s(simd.sub_f32s(sampled_a, old_a), amount, old_a);
        let keep = simd.mul_f32s(old_a, simd.sub_f32s(one, amount));
        let take = simd.mul_f32s(amount, inv_total);
        let inv_a = simd.div_f32s(one, result_a);
        let active = simd.greater_than_f32s(amount, zero);
        let ok = simd.and_m32s(simd.greater_than_f32s(result_a, eps), active);
        let ra = simd.select_f32s(ok, result_a, old_a);
        let rr = simd.select_f32s(
            ok,
            simd.mul_f32s(simd.mul_add_f32s(old_r, keep, simd.mul_f32s(sr, take)), inv_a),
            old_r,
        );
        let rg = simd.select_f32s(
            ok,
            simd.mul_f32s(simd.mul_add_f32s(old_g, keep, simd.mul_f32s(sg, take)), inv_a),
            old_g,
        );
        let rb = simd.select_f32s(
            ok,
            simd.mul_f32s(simd.mul_add_f32s(old_b, keep, simd.mul_f32s(sb, take)), inv_a),
            old_b,
        );
        let packed = simd.interleave_shfl_f32s([rr, rg, rb, ra]);
        let dst = S::as_mut_simd_f32s(&mut out[start * 4..start * 4 + lanes * 4]).0;
        dst[0] = packed[0];
        dst[1] = packed[1];
        dst[2] = packed[2];
        dst[3] = packed[3];
    }
    blocks * lanes
}

/// Interior RGBA pixel: every tap is inside the snapshot, so the column offset is arithmetic.
#[inline(always)]
fn blur_pixel_rgba_fast(snap: &[f32], row_off: [usize; 9], col: isize, taps: &BlurTaps, amount: f32, out: &mut [f32]) {
    let old_off = (row_off[0] as isize + col) as usize;
    let old = [snap[old_off], snap[old_off + 1], snap[old_off + 2], snap[old_off + 3]];
    if amount <= 0.0 {
        out.copy_from_slice(&old);
        return;
    }
    let mut off = [0usize; 9];
    for k in 0..9 {
        off[k] = (row_off[k] as isize + col + taps.dx[k] as isize * 4) as usize;
    }
    let sum = blur_sum_rgba(snap, off);
    blur_finish_rgba(old, &sum, amount, out);
}

/// RGBA pixel near the snapshot border: taps are clamped to the snapshot's edge.
#[allow(clippy::too_many_arguments)]
fn blur_pixel_rgba_clamped(
    snap: &Region,
    row_off: [usize; 9],
    sx0: i32,
    sx1: i32,
    x: i32,
    y: i32,
    taps: &BlurTaps,
    amount: f32,
    out: &mut [f32],
) {
    let old_px = snap.px(x, y);
    let old = [old_px[0], old_px[1], old_px[2], old_px[3]];
    if amount <= 0.0 {
        out.copy_from_slice(&old);
        return;
    }
    let mut off = [0usize; 9];
    for k in 0..9 {
        let xx = (x + taps.dx[k]).clamp(sx0, sx1 - 1);
        off[k] = row_off[k] + (xx - sx0) as usize * 4;
    }
    let sum = blur_sum_rgba(&snap.data, off);
    blur_finish_rgba(old, &sum, amount, out);
}

/// Any other channel layout (native channels, alpha at any index, or no alpha at all).
#[allow(clippy::too_many_arguments)]
fn blur_pixel_channels(
    snap: &Region,
    alpha: Option<usize>,
    n: usize,
    row_off: [usize; 9],
    sx0: i32,
    sx1: i32,
    x: i32,
    y: i32,
    taps: &BlurTaps,
    amount: f32,
    out: &mut [f32],
) {
    let old = snap.px(x, y);
    if amount <= 0.0 {
        out.copy_from_slice(old);
        return;
    }
    let alpha = alpha.filter(|a| *a < n);
    let mut sum = [0.0f32; MAX_CHANNELS];
    for k in 0..9 {
        let xx = (x + taps.dx[k]).clamp(sx0, sx1 - 1);
        let o = row_off[k] + (xx - sx0) as usize * snap.ch;
        let px = &snap.data[o..o + n];
        let w = BLUR_OFFSETS[k].2;
        match alpha {
            Some(a) => {
                let wa = w * px[a];
                for c in 0..n {
                    if c != a {
                        sum[c] += wa * px[c];
                    }
                }
                sum[a] += wa;
            }
            None => {
                for c in 0..n {
                    sum[c] += w * px[c];
                }
            }
        }
    }
    match alpha {
        Some(a) => {
            let old_a = old[a];
            let sampled_a = sum[a] * BLUR_INV_TOTAL;
            let result_a = old_a + (sampled_a - old_a) * amount;
            if result_a <= 1e-6 {
                out.copy_from_slice(old);
                return;
            }
            let inv = 1.0 / result_a;
            let keep = old_a * (1.0 - amount);
            let take = amount * BLUR_INV_TOTAL;
            for c in 0..n {
                if c != a {
                    out[c] = (old[c] * keep + sum[c] * take) * inv;
                }
            }
            out[a] = result_a;
        }
        None => {
            let keep = 1.0 - amount;
            let take = amount * BLUR_INV_TOTAL;
            for c in 0..n {
                out[c] = old[c] * keep + sum[c] * take;
            }
        }
    }
}

/// Copy `bounds` from `src` into `dst` at the same document coordinates, keeping `dst.rect`.
fn write_sub(dst: &mut Region, src: &Region, bounds: Rect) {
    let r = bounds.intersect(&dst.rect).intersect(&src.rect);
    if r.is_empty() || dst.ch != src.ch {
        return;
    }
    let n = dst.ch;
    let w = r.width() as usize * n;
    let rows = r.height() as usize;
    let dstride = dst.width() * n;
    let sstride = src.width() * n;
    let db = (r.y0 - dst.rect.y0) as usize * dstride + (r.x0 - dst.rect.x0) as usize * n;
    let sb = (r.y0 - src.rect.y0) as usize * sstride + (r.x0 - src.rect.x0) as usize * n;
    let dlen = (rows - 1) * dstride + w;
    let slen = (rows - 1) * sstride + w;
    let d = &mut dst.data[db..db + dlen];
    let s = &src.data[sb..sb + slen];
    if w * rows >= 16384 {
        d.par_chunks_mut(dstride).zip(s.par_chunks(sstride)).for_each(|(dr, sr)| dr[..w].copy_from_slice(&sr[..w]));
    } else {
        d.chunks_mut(dstride).zip(s.chunks(sstride)).for_each(|(dr, sr)| dr[..w].copy_from_slice(&sr[..w]));
    }
}

pub fn sai_stretch_retention(stretch: f32, quality: f32, spatial_step: f32) -> f32 {
    if spatial_step <= 0.0 {
        return 1.0;
    }
    (1.0 - (1.0 - stretch.clamp(0.0, 1.0)).powi(2)).powf(32.0 * spatial_step / quality.max(1.0))
}

/// Bounding column span of positive coverage values in one footprint row. Pixels outside it
/// are untouched by SAI pass 2 / pickup (the scalar paths return early on `cov <= 0`).
#[inline]
fn active_cov_span(cov: &[f32]) -> (usize, usize) {
    let len = cov.len();
    let mut lo = 0usize;
    while lo < len && cov[lo] <= 0.0 {
        lo += 1;
    }
    if lo == len {
        return (0, 0);
    }
    let mut hi = len;
    while hi > lo && cov[hi - 1] <= 0.0 {
        hi -= 1;
    }
    (lo, hi)
}

/// Intersect a half-open span with `lo..hi` and shift it to start at zero.
#[inline]
fn clip_run(span: (usize, usize), lo: usize, hi: usize) -> (usize, usize) {
    let s = span.0.max(lo);
    let e = span.1.min(hi);
    if s < e { (s - lo, e - lo) } else { (0, 0) }
}

#[inline]
fn clip_const_span(span: (usize, usize, usize), lo: usize, hi: usize) -> (usize, usize, usize) {
    let s = span.0.max(lo);
    let e = span.1.min(hi);
    if s < e { (s - lo, e - lo, span.2) } else { (0, 0, 0) }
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

/// Recursive parallel memcpy: splits a contiguous copy into cache-sized pieces across Rayon
/// workers without the per-chunk iterator setup overhead.
fn par_copy(dst: &mut [f32], src: &[f32]) {
    dst.copy_from_slice(src);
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
    if bounds == src.rect && src.data.len() == len {
        par_copy(&mut dst.data, &src.data);
        return;
    }
    let row_len = w * n;
    let src_data = &src.data;
    let sstride = src.width() * n;
    let dx0 = (bounds.x0 - src.rect.x0) as usize * n;
    let sy0 = bounds.y0 - src.rect.y0;
    if len >= 1 << 17 {
        let band_rows = crate::mix_simd::row_band(bounds.height() as usize);
        dst.data.par_chunks_mut(row_len * band_rows).enumerate().for_each(|(band, rows)| {
            for (j, drow) in rows.chunks_mut(row_len).enumerate() {
                let i = band * band_rows + j;
                let s = (sy0 as usize + i) * sstride + dx0;
                drow.copy_from_slice(&src_data[s..s + row_len]);
            }
        });
    } else {
        for (i, drow) in dst.data.chunks_mut(row_len).enumerate() {
            let s = (sy0 as usize + i) * sstride + dx0;
            drow.copy_from_slice(&src_data[s..s + row_len]);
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
/// is the strength, directly: there is no numeric strength field any more. Its tick is also the
/// mixing switch, the same way [`blur_pressure_value`] reads the blur curve:
/// - Unticked: mixing is off, so a brush can turn blur on without mixing.
/// - Pen with the curve ticked: the curve value at the pen pressure.
/// - Mouse (no pressure): flat full strength when ticked.
/// - No curve stored yet: a flat 100 % curve, for pens and mice alike.
pub fn mix_pressure_value(curve: Option<&crate::pigment_material::SignedCurve>, pressure: f32, is_pen: bool) -> f32 {
    match curve {
        Some(c) if !c.enabled => 0.0,
        Some(_) if !is_pen => 1.0,
        Some(c) => c.value(pressure).clamp(0.0, 1.0),
        None => 1.0,
    }
}

/// Strength fraction (0..1) of the blur in the mixing section, directly from its pressure curve.
/// The curve's tick is also the blur switch: unticked (or no curve yet) means no blur, ticked
/// uses the curve value for pens and flat full strength for a mouse.
pub fn blur_pressure_value(curve: Option<&crate::pigment_material::SignedCurve>, pressure: f32, is_pen: bool) -> f32 {
    match curve {
        Some(c) if c.enabled && !is_pen => 1.0,
        Some(c) if c.enabled => c.value(pressure).clamp(0.0, 1.0),
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Dab;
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
    fn stationary_v3_pickup_only_updates_semi_transparent_alpha() {
        // A dab that stays on the same centre samples each pixel from itself: channels stay put,
        // but the alpha "over" result still grows for semi-transparent pixels (full alpha is a
        // no-op). The stationary SIMD fast path must keep that exact behaviour.
        let b = BrushSettings {
            mix_settings: BrushMixSettings { enabled: true, strength: 0.9, length: 0.8, algorithm: MixAlgorithm::V3, ..Default::default() },
            ..Default::default()
        };
        let mut work = Region::new(Rect::new(0, 0, 48, 32), 4);
        for y in 0..32 {
            for x in 0..48 {
                let a = match (x + y) % 3 {
                    0 => 1.0,
                    1 => 0.5,
                    _ => 0.25,
                };
                work.px_mut(x, y).copy_from_slice(&[x as f32 / 48.0, y as f32 / 32.0, 0.3, a]);
            }
        }
        let expected = work.clone();
        let mut dab = Dab::round(Point::new(24.0, 16.0), 8.0, 0.5);
        dab.mix_strength = 0.9;
        dab.mix_length = 0.8;
        let fp = crate::retouch::footprint(&dab, 0, 1.0);
        Transport::new(&b, Some(3)).dab(&mut work, &fp);
        let mut changed = 0;
        for y in 0..32 {
            for x in 0..48 {
                let old = expected.px(x, y);
                let got = work.px(x, y);
                assert_eq!(got[..3], old[..3], "channels unchanged at ({x},{y})");
                let cov = if fp.rect.contains(x, y) { fp.at(x, y) } else { 0.0 };
                let coverage = (cov * 0.9f32).clamp(0.0, 1.0);
                let mut want = old[3];
                if coverage > 0.0 {
                    let carried = coverage.min(old[3]);
                    want = old[3].max(carried + old[3] * (1.0 - carried));
                }
                assert_eq!(got[3], want, "alpha at ({x},{y})");
                if got[3] != old[3] {
                    changed += 1;
                }
            }
        }
        assert!(changed > 0, "semi-transparent pixels are touched");
        assert_eq!(expected.px(0, 0)[3], 1.0);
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
        // The panel's 100 % drives `Dab::mix_strength` to 2.5× the legacy unit (25 % max strength),
        // so a low-flow dab (small coverage) can still mix while staying under the 25 % ceiling.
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
            assert!(high > low + 0.05, "{algorithm:?}: strength scale mixed only {low} -> {high}");
            assert_eq!(MIX_STRENGTH_SCALE, 2.5, "mixing tops out at 25 % strength");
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
        // Unticking the mixing curve turns mixing itself off (mouse and pen alike), so the mix
        // and blur switches stay independent.
        let mut disabled = bell.clone();
        disabled.enabled = false;
        assert_eq!(mix_pressure_value(Some(&disabled), 0.3, true), 0.0);
        assert_eq!(mix_pressure_value(Some(&disabled), 0.3, false), 0.0);
        // No curve stored yet: flat 100 % strength, for pens and mice alike.
        assert_eq!(mix_pressure_value(None, 0.3, true), 1.0);
        assert_eq!(mix_pressure_value(None, 1.0, true), 1.0);
        let flat = crate::pigment_material::SignedCurve::flat();
        assert_eq!(mix_pressure_value(Some(&flat), 0.3, true), 1.0);
        assert_eq!(mix_pressure_value(Some(&flat), 1.0, true), 1.0);
        // A deliberately shallow user curve is still the curve the pen follows; it is never
        // silently promoted to full strength (that made a dragged-down middle point snap back).
        let shallow = crate::pigment_material::SignedCurve::from_points(&[[0.0, 0.0], [0.1085, 0.1044], [0.5299, 0.1538], [1.0, 0.0]]);
        let shallow_at_half = mix_pressure_value(Some(&shallow), 0.5, true);
        assert!(shallow_at_half > 0.0 && shallow_at_half < 0.25, "{shallow_at_half}");
        assert_eq!(shallow_at_half, blur_pressure_value(Some(&shallow), 0.5, true));
        // Blur: its curve tick is the blur switch; ticked uses the curve for pens, flat full for a mouse.
        assert_eq!(blur_pressure_value(None, 0.5, true), 0.0);
        assert_eq!(blur_pressure_value(Some(&disabled), 0.5, true), 0.0);
        assert!((blur_pressure_value(Some(&bell), 0.5, true) - 1.0).abs() < 1e-5);
        assert_eq!(blur_pressure_value(Some(&bell), 0.5, false), 1.0);
        assert!((blur_pressure_value(Some(&line), 0.4, true) - 0.4).abs() < 1e-5);
        assert_eq!(blur_pressure_value(Some(&flat), 0.2, true), 1.0);
        // Old absolute presets keep their own reading until the panel converts them.
        let mut old = bell.clone();
        old.absolute = true;
        assert!((mix_pressure_value(Some(&old), 0.5, true) - 1.0).abs() < 1e-5);
        old.normalize_absolute(0.3, 0.0);
        assert!(!old.absolute);
        assert!((mix_pressure_value(Some(&old), 0.5, true) - 1.0).abs() < 1e-5);
        // The C3 retention table is still exact.
        assert_eq!(sai_stretch_retention(0., 4., 1.), 0.);
        assert_eq!(sai_stretch_retention(1., 4., 1.), 1.);
    }
#[test]
    fn blur_matches_the_c3_nine_tap_reference() {
        // C3 `sampleBlur9`: nine point samples with weights 0.18 / 0.14 ×4 / 0.10 ×4 at
        // radius-scaled offsets, mixed premultiplied by `tip mask × blur strength` (the dab's
        // flow cancels out of the coverage mask).
        let taps = [
            (0.0f64, 0.0f64, 0.18f64),
            (0.0, -1.0, 0.14),
            (0.0, 1.0, 0.14),
            (-1.0, 0.0, 0.14),
            (1.0, 0.0, 0.14),
            (-0.7, -0.7, 0.10),
            (0.7, -0.7, 0.10),
            (-0.7, 0.7, 0.10),
            (0.7, 0.7, 0.10),
        ];
        let flow = 0.8f32;
        for (ch, alpha) in [(4usize, Some(3usize)), (3, None), (5, Some(4))] {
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
                    let mut dab = Dab::round(Point::new(center as f64, (center as f64) - 0.6), radius, flow);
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
                    let rect = fp.rect.intersect(&original.rect);
                    let blur_radius = f64::from((radius * (0.18 + strength * 0.82)).clamp(1.5, 127.0));
                    let offsets: Vec<(i32, i32, f64)> = taps
                        .iter()
                        .map(|&(ox, oy, w)| ((0.5 + ox * blur_radius).floor() as i32, (0.5 + oy * blur_radius).floor() as i32, w))
                        .collect();
                    let bounds = rect.inflate(blur_radius.ceil() as i32 + 2).intersect(&original.rect);
                    let snap = original.crop(bounds);
                    let n = ch.min(MAX_CHANNELS);
                    for y in rect.y0..rect.y1 {
                        for x in rect.x0..rect.x1 {
                            let old = original.px(x, y);
                            let got = work.px(x, y);
                            let amount = (fp.at(x, y) / flow * strength).clamp(0.0, 1.0) as f64;
                            let skip = match target {
                                Some(t) if t[3] >= 0.0 => {
                                    let distance = ((old[0] - t[0]).powi(2) + (old[1] - t[1]).powi(2) + (old[2] - t[2]).powi(2)).sqrt();
                                    alpha.is_some_and(|a| old[a] <= 0.0001) || distance > t[3]
                                }
                                _ => false,
                            };
                            if skip || amount <= 0.0 {
                                assert_eq!(got, old, "untouched pixel {x},{y} ch {ch} radius {radius}");
                                continue;
                            }
                            let mut sum = vec![0.0f64; n];
                            for &(dx, dy, w) in &offsets {
                                let xx = (x + dx).clamp(snap.rect.x0, snap.rect.x1 - 1);
                                let yy = (y + dy).clamp(snap.rect.y0, snap.rect.y1 - 1);
                                let px = snap.px(xx, yy);
                                match alpha.filter(|a| *a < n) {
                                    Some(a) => {
                                        let wa = w * px[a] as f64;
                                        for c in 0..n {
                                            if c != a {
                                                sum[c] += wa * px[c] as f64;
                                            }
                                        }
                                        sum[a] += wa;
                                    }
                                    None => {
                                        for c in 0..n {
                                            sum[c] += w * px[c] as f64;
                                        }
                                    }
                                }
                            }
                            let mut want = old[..n].to_vec();
                            match alpha.filter(|a| *a < n) {
                                Some(a) => {
                                    let old_a = old[a] as f64;
                                    let sampled_a = sum[a] / 1.14;
                                    let result_a = old_a + (sampled_a - old_a) * amount;
                                    if result_a > 1e-6 {
                                        for c in 0..n {
                                            if c != a {
                                                want[c] = (((old[c] as f64) * old_a * (1.0 - amount) + (sum[c] / 1.14) * amount) / result_a) as f32;
                                            }
                                        }
                                        want[a] = result_a as f32;
                                    }
                                }
                                None => {
                                    for c in 0..n {
                                        want[c] = ((old[c] as f64) * (1.0 - amount) + (sum[c] / 1.14) * amount) as f32;
                                    }
                                }
                            }
                            for c in 0..n {
                                assert!((got[c] - want[c]).abs() <= 2e-5, "ch {ch} radius {radius} strength {strength} target {target:?} pixel {x},{y} channel {c}: got {} want {}", got[c], want[c]);
                            }
                        }
                    }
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
