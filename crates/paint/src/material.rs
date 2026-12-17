//! Spatial grain and wet-edge curves. Parameters use the reference brush's storage units.
use crate::brush::Control;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GrainSettings {
    pub density: f32,
    pub size: f32,
    /// Spatial jitter fractions, not random changes per dab.
    pub size_jitter: f32,
    pub density_jitter: f32,
    pub control: Control,
    pub fade_steps: u32,
}
impl Default for GrainSettings {
    fn default() -> Self {
        Self { density: 0.5, size: 1.0, size_jitter: 0.0, density_jitter: 0.0, control: Control::Off, fade_steps: 25 }
    }
}

macro_rules! choices {
    ($name:ident, $default:ident $(, $variant:ident)*) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub enum $name { #[default] $default, $($variant),* }
    };
}
choices!(WetStyle, Photoshop, Watercolor, Watercolor2);
choices!(WetWidthMode, Ratio, Fixed);
choices!(WetOutline, Stroke, Single);
choices!(WetEdgeControl, Expansion, SoftCoverage);
choices!(WetColorMode, Normal, Hsl, Multiply, ColorBurn);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WetEdgeSettings {
    pub style: WetStyle,
    /// Reference units: strength 0..2, width/softness 0..5, fixed width 0..256 px.
    pub strength: f32,
    pub minimum_strength: f32,
    pub control: Control,
    pub fade_steps: u32,
    pub width_mode: WetWidthMode,
    pub width: f32,
    pub fixed_width: f32,
    pub minimum_width: f32,
    pub softness: f32,
    pub brightness: f32,
    pub saturation: f32,
    pub color_mode: WetColorMode,
    pub edge_control: WetEdgeControl,
    pub outline: WetOutline,
}
impl Default for WetEdgeSettings {
    fn default() -> Self {
        Self {
            style: WetStyle::Photoshop,
            strength: 1.0,
            minimum_strength: 0.0,
            control: Control::Off,
            fade_steps: 25,
            width_mode: WetWidthMode::Ratio,
            width: 1.0,
            fixed_width: 24.0,
            minimum_width: 0.0,
            softness: 0.0,
            brightness: 0.0,
            saturation: 0.0,
            color_mode: WetColorMode::Normal,
            edge_control: WetEdgeControl::Expansion,
            outline: WetOutline::Stroke,
        }
    }
}

/// Resolved per-dab strength, width and single-dab width in the renderer's domain.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ResolvedWet {
    pub strength: f32,
    pub width: f32,
    pub stamp_width: f32,
}

#[derive(Clone, Copy, Debug)]
enum EdgeRule {
    Fixed(f32),
    Mask { a0: f32, a1: f32, b0: f32, b1: f32 },
}

/// A dab's Wet Edges Single-outline curves with every setting-dependent threshold precomputed.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WetRasterEval {
    style: WetStyle,
    edge: EdgeRule,
    strength_off: bool,
    lift_coef: f32,
    soften_a0: f32,
    soften_a1: f32,
    soften_b0: f32,
    soften_b1: f32,
    soft: f32,
    expansion: bool,
}
impl WetRasterEval {
    #[inline]
    pub(crate) fn edge(&self, a: f32, rn: f32) -> f32 {
        match self.edge {
            EdgeRule::Fixed(lo) => smooth(lo, 1.0, rn),
            EdgeRule::Mask { a0, a1, b0, b1 } => smooth(a0, a1, a) * (1.0 - smooth(b0, b1, a)),
        }
    }
    #[inline]
    pub(crate) fn alpha(&self, a: f32, edge: f32) -> f32 {
        if a <= 0.0 || self.strength_off {
            return a;
        }
        let lift = self.lift_coef * edge;
        let soften = if self.soft == 0.0 {
            1.0
        } else if self.style == WetStyle::Watercolor2 {
            edge
        } else {
            smooth(self.soften_a0, self.soften_a1, a) * (1.0 - smooth(self.soften_b0, self.soften_b1, a))
        };
        let lifted = if self.style == WetStyle::Photoshop {
            a + (1.0 - a) * lift
        } else if lift == 0.0 {
            1.0 - (1.0 - unit(a))
        } else {
            1.0 - fast_pow_unit(1.0 - unit(a), 1.0 + 3.0 * lift)
        };
        let filtered = if self.soft == 0.0 { unit(lifted) } else { unit(lifted * (1.0 - self.soft * soften * 0.75)) };
        if self.expansion { a.max(filtered) } else { filtered }
    }
}

fn unit(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = unit((x - a) / (b - a).max(0.00001));
    t * t * (3.0 - 2.0 * t)
}
fn continuous(v: f32) -> f32 {
    if v <= 0.75 { v } else { 1.0 - 0.25 / (1.0 + 4.0 * (v - 0.75)) }
}

/// `base^p` for a base in `[0, 1]` (Wet Edges' coverage lift), via a log2/exp2 pair with
/// polynomial kernels: accurate to a few 1e-6 and several times faster than a libm `powf`.
#[inline]
fn fast_pow_unit(base: f32, p: f32) -> f32 {
    if base <= 0.0 {
        return 0.0;
    }
    if base >= 1.0 {
        return 1.0;
    }
    // log2(base) = e + log2(m), m in [1, 2): log2(m) = 2/ln2 * atanh((m-1)/(m+1)).
    let bits = base.to_bits();
    let e = ((bits >> 23) as i32 - 127) as f32;
    let m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    let z = (m - 1.0) / (m + 1.0);
    let z2 = z * z;
    let ln = z
        * (2.0
            + z2 * (0.6666667
                + z2 * (0.4 + z2 * (0.2857143 + z2 * (0.22222222 + z2 * (0.18181819 + z2 * 0.15384616))))));
    let log2 = e + ln * std::f32::consts::LOG2_E;
    let y = p * log2;
    if y <= -126.0 {
        return 0.0;
    }
    // 2^y = 2^n * exp(f ln 2), f in [-0.5, 0.5].
    let n = y.round();
    let t = (y - n) * std::f32::consts::LN_2;
    let poly = 1.0
        + t * (1.0
            + t * (0.5
                + t * (0.16666667
                    + t * (0.041666668 + t * (0.008333334 + t * (0.0013888889 + t * 0.0001984127))))));
    poly * f32::from_bits(((n as i32 + 127) as u32) << 23)
}

impl WetEdgeSettings {
    pub fn resolve(&self, control: f32, diameter: f32) -> ResolvedWet {
        let watercolor = self.style != WetStyle::Photoshop;
        let strength = self.minimum_strength.min(self.strength).max(0.0);
        let raw_width = match self.width_mode {
            WetWidthMode::Ratio => self.width.clamp(0.0, 5.0),
            WetWidthMode::Fixed => self.fixed_width.clamp(0.0, 256.0),
        };
        let width = mix(self.minimum_width.clamp(0.0, raw_width), raw_width, unit(control));
        let fixed = self.width_mode == WetWidthMode::Fixed;
        let w = if fixed { width / diameter.max(1.0) } else { width };
        let sw = if fixed { 2.0 * width / diameter.max(1.0) } else { width };
        ResolvedWet {
            strength: mix(strength, self.strength.clamp(0.0, 2.0), unit(control)) * if watercolor { 1.4 } else { 0.5 },
            width: w.clamp(0.0, 5.0) * if watercolor { 0.7 } else { 0.4 },
            stamp_width: sw.clamp(0.0, 5.0) * if watercolor { 0.7 } else { 0.4 },
        }
    }
    fn width01(&self, w: f32) -> f32 {
        if self.style == WetStyle::Photoshop { unit(w) } else { continuous(w.clamp(0.0, 5.0)) }
    }
    fn strength01(&self, s: f32) -> f32 {
        let s = s.clamp(0.0, if self.style == WetStyle::Photoshop { 2.0 } else { 2.8 });
        let e = s * (0.6 + 0.4 * smooth(0.3, 0.7, s));
        if self.style == WetStyle::Photoshop { unit(e) } else { continuous(e) }
    }
    pub fn color_mask(&self, a: f32, w: f32) -> f32 {
        let t = self.width01(w);
        match self.style {
            WetStyle::Watercolor => smooth(0.008, mix(0.04, 0.12, t), a) * (1.0 - smooth(mix(0.45, 0.72, t), mix(0.78, 0.96, t), a)),
            WetStyle::Photoshop => smooth(0.01, mix(0.06, 0.14, t), a) * (1.0 - smooth(mix(0.32, 0.58, t), mix(0.66, 0.90, t), a)),
            WetStyle::Watercolor2 => 1.0,
        }
    }
    pub fn dab_edge(&self, a: f32, rn: f32, wet: ResolvedWet) -> f32 {
        if self.width_mode == WetWidthMode::Fixed {
            smooth((1.0 - wet.stamp_width).max(0.0), 1.0, rn)
        } else if self.style == WetStyle::Watercolor2 {
            smooth(1.0 - mix(0.10, 0.32, self.width01(wet.stamp_width)), 1.0, rn)
        } else {
            self.color_mask(a, wet.stamp_width)
        }
    }
    pub fn alpha(&self, a: f32, edge: f32, wet: ResolvedWet) -> f32 {
        if a <= 0.0 || wet.strength <= 0.0001 {
            return a;
        }
        let t = self.width01(wet.width);
        let lift_max = match self.style {
            WetStyle::Photoshop => mix(0.55, 0.85, t),
            WetStyle::Watercolor => mix(0.40, 0.70, t),
            WetStyle::Watercolor2 => mix(0.50, 0.85, t),
        };
        let lift = self.strength01(wet.strength) * lift_max * edge;
        let soft = unit(self.softness / 5.0);
        let lifted = if self.style == WetStyle::Photoshop {
            a + (1.0 - a) * lift
        } else if lift == 0.0 {
            1.0 - (1.0 - unit(a))
        } else {
            1.0 - fast_pow_unit(1.0 - unit(a), 1.0 + 3.0 * lift)
        };
        let filtered = if soft == 0.0 {
            unit(lifted)
        } else {
            let t = self.width01(if self.outline == WetOutline::Single { wet.stamp_width } else { wet.width });
            let soften = match self.style {
                WetStyle::Watercolor2 => edge,
                WetStyle::Watercolor => smooth(0.008, mix(0.03, 0.10, t), a) * (1.0 - smooth(mix(0.24, 0.42, t), mix(0.42, 0.68, t), a)),
                WetStyle::Photoshop => smooth(0.01, mix(0.04, 0.11, t), a) * (1.0 - smooth(mix(0.18, 0.34, t), mix(0.34, 0.60, t), a)),
            };
            unit(lifted * (1.0 - soft * soften * 0.75))
        };
        if self.edge_control == WetEdgeControl::Expansion { a.max(filtered) } else { filtered }
    }
    /// Precomputed thresholds for the per-pixel Wet Edges Single-outline curves of one dab.
    pub(crate) fn raster_eval(&self, wet: ResolvedWet) -> WetRasterEval {
        let edge = if self.width_mode == WetWidthMode::Fixed {
            EdgeRule::Fixed((1.0 - wet.stamp_width).max(0.0))
        } else if self.style == WetStyle::Watercolor2 {
            EdgeRule::Fixed(1.0 - mix(0.10, 0.32, self.width01(wet.stamp_width)))
        } else {
            let t = self.width01(wet.stamp_width);
            match self.style {
                WetStyle::Watercolor => EdgeRule::Mask { a0: 0.008, a1: mix(0.04, 0.12, t), b0: mix(0.45, 0.72, t), b1: mix(0.78, 0.96, t) },
                _ => EdgeRule::Mask { a0: 0.01, a1: mix(0.06, 0.14, t), b0: mix(0.32, 0.58, t), b1: mix(0.66, 0.90, t) },
            }
        };
        let t = self.width01(wet.width);
        let lift_max = match self.style {
            WetStyle::Photoshop => mix(0.55, 0.85, t),
            WetStyle::Watercolor => mix(0.40, 0.70, t),
            WetStyle::Watercolor2 => mix(0.50, 0.85, t),
        };
        // Single outline: the soften curve reads the stamp width.
        let t2 = self.width01(wet.stamp_width);
        let (soften_a0, soften_a1, soften_b0, soften_b1) = match self.style {
            WetStyle::Watercolor2 => (0.0, 0.0, 0.0, 0.0),
            WetStyle::Watercolor => (0.008, mix(0.03, 0.10, t2), mix(0.24, 0.42, t2), mix(0.42, 0.68, t2)),
            WetStyle::Photoshop => (0.01, mix(0.04, 0.11, t2), mix(0.18, 0.34, t2), mix(0.34, 0.60, t2)),
        };
        WetRasterEval {
            style: self.style,
            edge,
            strength_off: wet.strength <= 0.0001,
            lift_coef: self.strength01(wet.strength) * lift_max,
            soften_a0,
            soften_a1,
            soften_b0,
            soften_b1,
            soft: unit(self.softness / 5.0),
            expansion: self.edge_control == WetEdgeControl::Expansion,
        }
    }
    /// Rim mask and shaped coverage of a Stroke outline for the mask-based styles, sharing the
    /// width curve between them (same values as [`color_mask`](Self::color_mask) followed by
    /// [`alpha`](Self::alpha)).
    #[inline]
    pub(crate) fn stroke_eval(&self, a: f32, wet: ResolvedWet) -> (f32, f32) {
        let t = self.width01(wet.width);
        let edge = match self.style {
            WetStyle::Watercolor => smooth(0.008, mix(0.04, 0.12, t), a) * (1.0 - smooth(mix(0.45, 0.72, t), mix(0.78, 0.96, t), a)),
            _ => smooth(0.01, mix(0.06, 0.14, t), a) * (1.0 - smooth(mix(0.32, 0.58, t), mix(0.66, 0.90, t), a)),
        };
        if a <= 0.0 || wet.strength <= 0.0001 {
            return (edge, a);
        }
        let lift_max = match self.style {
            WetStyle::Photoshop => mix(0.55, 0.85, t),
            WetStyle::Watercolor => mix(0.40, 0.70, t),
            WetStyle::Watercolor2 => mix(0.50, 0.85, t),
        };
        let lift = self.strength01(wet.strength) * lift_max * edge;
        let soft = unit(self.softness / 5.0);
        let lifted = if self.style == WetStyle::Photoshop {
            a + (1.0 - a) * lift
        } else if lift == 0.0 {
            1.0 - (1.0 - unit(a))
        } else {
            1.0 - fast_pow_unit(1.0 - unit(a), 1.0 + 3.0 * lift)
        };
        let filtered = if soft == 0.0 {
            unit(lifted)
        } else {
            let soften = match self.style {
                WetStyle::Watercolor2 => edge,
                WetStyle::Watercolor => smooth(0.008, mix(0.03, 0.10, t), a) * (1.0 - smooth(mix(0.24, 0.42, t), mix(0.42, 0.68, t), a)),
                WetStyle::Photoshop => smooth(0.01, mix(0.04, 0.11, t), a) * (1.0 - smooth(mix(0.18, 0.34, t), mix(0.34, 0.60, t), a)),
            };
            unit(lifted * (1.0 - soft * soften * 0.75))
        };
        let alpha = if self.edge_control == WetEdgeControl::Expansion { a.max(filtered) } else { filtered };
        (edge, alpha)
    }
    /// Spatial Watercolor 2 stencil; sampling uses global coordinates, including adjacent tiles.
    pub fn spatial_edge(&self, a: f32, w: f32, x: i32, y: i32, sample: impl FnMut(i32, i32) -> f32) -> f32 {
        self.spatial_edge_impl(a, w, x, y, sample)
    }
    /// The same stencil against a dense coverage patch (`data` holds rows of `stride`, top-left
    /// pixel `(x0, y0)` and enough padding for the 9 px reach). Every tap's tile offset is computed
    /// once per pixel and sampled straight from the slice.
    #[inline]
    pub(crate) fn spatial_edge_slice(&self, a: f32, w: f32, x: i32, y: i32, data: &[f32], x0: i32, y0: i32, stride: usize) -> f32 {
        let t = self.width01(w);
        if a <= 0.02 || a >= mix(0.80, 0.98, t) {
            return 0.0;
        }
        let step = (1.0 + w.clamp(0.0, 5.0) * 1.5).max(1.0) / 3.0;
        let xf = x as f32;
        let yf = y as f32;
        let mut off0 = [0usize; 7];
        let mut off1 = [0usize; 7];
        let mut fr = [0.0f32; 7];
        let mut wt = [0.0f32; 7];
        let mut r0s = [0usize; 7];
        let mut r1s = [0usize; 7];
        let mut fys = [0.0f32; 7];
        let mut wys = [0.0f32; 7];
        for k in 0..7 {
            let d = k as i32 - 3;
            let px = xf + d as f32 * step;
            let pfx = px.floor();
            let o = (pfx as i32 - x0) as usize;
            off0[k] = o;
            off1[k] = o + 1;
            fr[k] = px - pfx;
            wt[k] = (4 - d.abs()) as f32;
            let py = yf + d as f32 * step;
            let pfy = py.floor();
            let row = (pfy as i32 - y0) as usize * stride;
            r0s[k] = row;
            r1s[k] = row + stride;
            fys[k] = py - pfy;
            wys[k] = (4 - d.abs()) as f32;
        }
        let mut gradient = 0.0;
        let mut spread = 0.0;
        for ky in 0..7 {
            let (r0, r1, fy, wy) = (r0s[ky], r1s[ky], fys[ky], wys[ky]);
            for kx in 0..7 {
                let (o0, o1, fx) = (off0[kx], off1[kx], fr[kx]);
                let n = mix(
                    mix(data[r0 + o0], data[r0 + o1], fx),
                    mix(data[r1 + o0], data[r1 + o1], fx),
                    fy,
                );
                let weight = wy * wt[kx];
                gradient += weight * (a - n).max(0.0);
                spread += weight * (a - n).abs();
            }
        }
        let signal = (spread * 1.55 + gradient * 1.75) / 240.0;
        unit(signal / (0.25 + signal) * smooth(0.02, mix(0.16, 0.34, t), a) * (1.0 - smooth(mix(0.42, 0.70, t), mix(0.80, 0.98, t), a)) * smooth(0.02, 0.3, a))
    }
    /// Row-wise Watercolor 2 stencil: computes the edge mask for every pixel of a tile row from
    /// the coverage row `a` in one pass. With an integer pixel position the tap offsets only
    /// depend on the step (`w`), so the 7×7 stencil is evaluated with contiguous inner loops over
    /// the row and lets the compiler vectorise the bilinear taps.
    pub(crate) fn spatial_edge_row(
        &self,
        a_row: &[f32],
        out: &mut [f32],
        x_start: i32,
        y: i32,
        w: f32,
        data: &[f32],
        x0: i32,
        y0: i32,
        stride: usize,
    ) {
        let n = a_row.len();
        let t = self.width01(w);
        let step = (1.0 + w.clamp(0.0, 5.0) * 1.5).max(1.0) / 3.0;
        let mut q = [0usize; 7];
        let mut qy = [0usize; 7];
        let mut fr = [0.0f32; 7];
        for k in 0..7 {
            let d = k as i32 - 3;
            let v = d as f32 * step;
            let fl = v.floor();
            q[k] = (x_start - x0 + fl as i32) as usize;
            qy[k] = (y - y0 + fl as i32) as usize;
            fr[k] = v - fl;
        }
        let lo = 0.02f32;
        let hi = mix(0.80, 0.98, t);
        let mut g = [0.0f32; 64];
        let mut s = [0.0f32; 64];
        let mut j0 = 0;
        while j0 < n {
            let m = (n - j0).min(64);
            let mut any = false;
            let mut av = [0.0f32; 64];
            for j in 0..m {
                let a = a_row[j0 + j];
                if a > lo && a < hi {
                    av[j] = a;
                    any = true;
                }
            }
            if !any {
                for j in 0..m {
                    out[j0 + j] = 0.0;
                }
                j0 += m;
                continue;
            }
            for j in 0..m {
                g[j] = 0.0;
                s[j] = 0.0;
            }
            for ky in 0..7 {
                let wy = (4 - (ky as i32 - 3).abs()) as f32;
                let fy = fr[ky];
                let r0 = qy[ky] * stride;
                let r1 = r0 + stride;
                let row0 = &data[r0..];
                let row1 = &data[r1..];
                for kx in 0..7 {
                    let weight = wy * (4 - (kx as i32 - 3).abs()) as f32;
                    let fx = fr[kx];
                    let base = q[kx] + j0;
                    for j in 0..m {
                        let o = base + j;
                        let nn = mix(
                            mix(row0[o], row0[o + 1], fx),
                            mix(row1[o], row1[o + 1], fx),
                            fy,
                        );
                        let d = av[j] - nn;
                        g[j] += weight * d.max(0.0);
                        s[j] += weight * d.abs();
                    }
                }
            }
            for j in 0..m {
                let a = av[j];
                if a == 0.0 {
                    out[j0 + j] = 0.0;
                    continue;
                }
                let signal = (s[j] * 1.55 + g[j] * 1.75) / 240.0;
                out[j0 + j] = unit(
                    signal / (0.25 + signal)
                        * smooth(0.02, mix(0.16, 0.34, t), a)
                        * (1.0 - smooth(mix(0.42, 0.70, t), mix(0.80, 0.98, t), a))
                        * smooth(0.02, 0.3, a),
                );
            }
            j0 += m;
        }
    }
    #[inline]
    fn spatial_edge_impl(&self, a: f32, w: f32, x: i32, y: i32, mut sample: impl FnMut(i32, i32) -> f32) -> f32 {
        // Both the low-coverage and the interior (near 1) weight terms are exactly zero at these
        // ends, so the 48-tap stencil can be skipped without changing the result.
        let t = self.width01(w);
        if a <= 0.02 || a >= mix(0.80, 0.98, t) {
            return 0.0;
        }
        let step = (1.0 + w.clamp(0.0, 5.0) * 1.5).max(1.0) / 3.0;
        let mut gradient = 0.0;
        let mut spread = 0.0;
        let xf = x as f32;
        let yf = y as f32;
        for dy in -3i32..=3 {
            let py = yf + dy as f32 * step;
            let pfy = py.floor();
            let iy = pfy as i32;
            let fy = py - pfy;
            let iy1 = iy.saturating_add(1);
            let wy = (4 - dy.abs()) as f32;
            for dx in -3i32..=3 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let px = xf + dx as f32 * step;
                let pfx = px.floor();
                let ix = pfx as i32;
                let fx = px - pfx;
                let ix1 = ix.saturating_add(1);
                let n = mix(
                    mix(sample(ix, iy), sample(ix1, iy), fx),
                    mix(sample(ix, iy1), sample(ix1, iy1), fx),
                    fy,
                );
                let weight = wy * (4 - dx.abs()) as f32;
                gradient += weight * (a - n).max(0.0);
                spread += weight * (a - n).abs();
            }
        }
        let signal = (spread * 1.55 + gradient * 1.75) / 240.0;
        unit(signal / (0.25 + signal) * smooth(0.02, mix(0.16, 0.34, t), a) * (1.0 - smooth(mix(0.42, 0.70, t), mix(0.80, 0.98, t), a)) * smooth(0.02, 0.3, a))
    }
    /// Straight source/base colours. Transparent base pixels do not supply a watercolour tone.
    pub fn color(&self, paint: [f32; 4], base: [f32; 4], edge: f32, wet: ResolvedWet) -> [f32; 4] {
        self.color_with_effect(paint, base, self.color_strength(wet.strength) * edge)
    }
    pub(crate) fn color_strength(&self, strength: f32) -> f32 {
        if strength <= 0.0001 {
            0.0
        } else if self.style == WetStyle::Photoshop {
            unit(strength)
        } else {
            self.strength01(strength)
        }
    }
    /// Photoshop-style tint of a constant paint colour: everything except the edge strength is
    /// fixed for the whole dab, so the HSL round trip runs once instead of per pixel.
    pub(crate) fn constant_target(&self, paint: [f32; 4]) -> Option<[f32; 3]> {
        if self.style != WetStyle::Photoshop || self.color_mode == WetColorMode::Normal {
            return None;
        }
        let (h, s, l) = rgb_to_hsl([paint[0], paint[1], paint[2]]);
        let tone = hsl_to_rgb(h, unit(s + 0.05 + self.saturation), unit(l - 0.10 - self.brightness));
        let mut target = [0.0f32; 3];
        for i in 0..3 {
            target[i] = match self.color_mode {
                WetColorMode::Multiply => paint[i] * tone[i],
                WetColorMode::ColorBurn => unit(1.0 - (1.0 - paint[i]) / tone[i].max(0.01)),
                _ => tone[i],
            };
        }
        Some(target)
    }
    pub(crate) fn color_with_target(paint: [f32; 4], target: [f32; 3], effect: f32) -> [f32; 4] {
        if effect <= 0.0 {
            return paint;
        }
        let mut out = paint;
        for i in 0..3 {
            out[i] = mix(paint[i], target[i], effect).min(paint[i]);
        }
        out
    }
    /// Target colour of the non-Photoshop styles for one base pixel. It does not depend on the
    /// dab colour or the edge strength, so a batch can compute it once per base pixel and then
    /// only blend towards it per dab (`mix(paint, target, effect * unit(base alpha)).min(paint)`).
    pub(crate) fn watercolor_target(&self, base: [f32; 4]) -> Option<[f32; 3]> {
        if self.style == WetStyle::Photoshop || self.color_mode == WetColorMode::Normal || base[3] <= 0.0001 {
            return None;
        }
        let c = base;
        let (h, s, l) = rgb_to_hsl([c[0], c[1], c[2]]);
        let (sat, drop) = match self.style {
            WetStyle::Watercolor => (0.27, 0.45),
            _ => (0.33, 0.54),
        };
        let tone = hsl_to_rgb(h, unit(s + sat + self.saturation * 2.0), unit(l - drop - self.brightness * 2.0));
        let mut target = [0.0f32; 3];
        for i in 0..3 {
            target[i] = match self.color_mode {
                WetColorMode::Multiply => c[i] * tone[i],
                WetColorMode::ColorBurn => unit(1.0 - (1.0 - c[i]) / tone[i].max(0.01)),
                _ => tone[i],
            };
        }
        Some(target)
    }
    pub(crate) fn color_with_effect(&self, paint: [f32; 4], base: [f32; 4], effect: f32) -> [f32; 4] {
        if self.color_mode == WetColorMode::Normal || effect <= 0.0 {
            return paint;
        }
        let watercolor = self.style != WetStyle::Photoshop;
        if watercolor && base[3] <= 0.0001 {
            return paint;
        }
        let c = if watercolor { base } else { paint };
        let effect = if watercolor { effect * unit(base[3]) } else { effect };
        let (h, s, l) = rgb_to_hsl([c[0], c[1], c[2]]);
        let (sat, drop) = match self.style {
            WetStyle::Photoshop => (0.05, 0.10),
            WetStyle::Watercolor => (0.27, 0.45),
            WetStyle::Watercolor2 => (0.33, 0.54),
        };
        let gain = if watercolor { 2.0 } else { 1.0 };
        let tone = hsl_to_rgb(h, unit(s + sat + self.saturation * gain), unit(l - drop - self.brightness * gain));
        let mut out = paint;
        for i in 0..3 {
            let target = match self.color_mode {
                WetColorMode::Multiply => c[i] * tone[i],
                WetColorMode::ColorBurn => unit(1.0 - (1.0 - c[i]) / tone[i].max(0.01)),
                _ => tone[i],
            };
            out[i] = mix(paint[i], target, effect).min(paint[i]);
        }
        out
    }
}

fn value_noise(x: f32, y: f32) -> f32 {
    // The renderer's integer hash keeps spatial phase stable across CPU architectures.
    let (ix, iy) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - x.floor(), y - y.floor());
    let (fx, fy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let n = |dx: i32, dy: i32| crate::rng::hash2(ix.saturating_add(dx), iy.saturating_add(dy), 0);
    mix(mix(n(0, 0), n(1, 0), fx), mix(n(0, 1), n(1, 1), fx), fy)
}
fn fbm(x: f32, y: f32) -> f32 {
    (value_noise(x, y) * 0.56 + value_noise(x * 2.07, y * 2.07) * 0.28 + value_noise(x * 4.2849, y * 4.2849) * 0.14) / 0.98
}
impl GrainSettings {
    fn sampler(&self) -> GrainSampler {
        let scale = 0.7 + unit((self.size - 1.0) / 199.0).powf(1.35) * 20.0;
        let warp = scale * 0.55 * unit(self.size_jitter).powf(1.35);
        GrainSampler { scale, warp }
    }
    pub fn sample(&self, x: f32, y: f32) -> f32 {
        self.sampler().sample(x, y)
    }
    pub fn alpha(&self, a: f32, density: f32, x: i32, y: i32) -> f32 {
        if density <= 0.0001 || a <= 0.0 {
            return a;
        }
        let (x, y) = (x as f32, y as f32);
        let noise = self.sample(x, y);
        let overlay = if a < 0.5 { 2.0 * a * noise } else { 1.0 - 2.0 * (1.0 - a) * (1.0 - noise) };
        let amount = unit(self.density_jitter).powf(1.15);
        let mask = if amount <= 0.0001 { 1.0 } else { 1.0 - amount + self.sample(x + 157.0, y + 89.0) * amount };
        unit(mix(a, overlay, unit(density)) * mask)
    }
}

/// `scale`/`warp` are constant for a brush; computing them once saves two `powf` per sample.
#[derive(Clone, Copy, Debug)]
struct GrainSampler {
    scale: f32,
    warp: f32,
}
impl GrainSampler {
    #[inline]
    fn sample(&self, x: f32, y: f32) -> f32 {
        let (wx, wy) = if self.warp > 0.0001 {
            ((fbm(x * 0.013 + 3.1, y * 0.013 + 7.2) - 0.5) * self.warp, (fbm(x * 0.013 + 11.3, y * 0.013 + 17.5) - 0.5) * self.warp)
        } else {
            (0.0, 0.0)
        };
        fbm((x + wx) / self.scale, (y + wy) / self.scale)
    }
}

/// Edge of a cached noise tile. 32² keeps an 80 px dab at ~1.4× the samples it actually needs,
/// while every later dab reuses the same field.
const GRAIN_TILE: i32 = 32;
/// ~32 MB of cached f32 tiles; a long 900 px stroke touches a few thousand.
const GRAIN_TILE_LIMIT: usize = 8192;

/// Per-stroke memo of [`GrainSettings::sample`] over the canvas.
///
/// Grain is canvas-locked: the value at a pixel depends only on the brush settings and its document
/// position. A dab's field is built from these tiles, so overlapping dabs no longer recompute the
/// same fbm (and two `powf`) per pixel.
#[derive(Debug)]
pub struct GrainCache {
    size: u32,
    size_jitter: u32,
    ready: bool,
    tiles: HashMap<(i32, i32), Arc<[f32]>>,
}
impl Default for GrainCache {
    fn default() -> Self {
        Self { size: 0, size_jitter: 0, ready: false, tiles: HashMap::new() }
    }
}
impl Clone for GrainCache {
    /// A clone is a fresh memo, not a copy of the tiles.
    fn clone(&self) -> Self {
        Self::default()
    }
}
impl GrainCache {
    fn fill(&mut self, g: &GrainSettings, x0: i32, y0: i32, w: usize, h: usize, out: &mut Vec<f32>) {
        out.clear();
        out.resize(w * h, 0.0);
        if w == 0 || h == 0 {
            return;
        }
        let (size, size_jitter) = (g.size.to_bits(), g.size_jitter.to_bits());
        if !self.ready || self.size != size || self.size_jitter != size_jitter {
            self.tiles.clear();
            self.size = size;
            self.size_jitter = size_jitter;
            self.ready = true;
        } else if self.tiles.len() > GRAIN_TILE_LIMIT {
            self.tiles.clear();
        }
        let sampler = g.sampler();
        let x1 = x0.saturating_add(w as i32);
        let y1 = y0.saturating_add(h as i32);
        let tx0 = x0.div_euclid(GRAIN_TILE);
        let ty0 = y0.div_euclid(GRAIN_TILE);
        let tx1 = (x1 - 1).div_euclid(GRAIN_TILE);
        let ty1 = (y1 - 1).div_euclid(GRAIN_TILE);
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let arr = if let Some(tile) = self.tiles.get(&(tx, ty)) {
                    tile.clone()
                } else {
                    let mut tile = vec![0.0f32; (GRAIN_TILE * GRAIN_TILE) as usize];
                    let bx = tx * GRAIN_TILE;
                    let by = ty * GRAIN_TILE;
                    for yy in 0..GRAIN_TILE {
                        for xx in 0..GRAIN_TILE {
                            tile[(yy * GRAIN_TILE + xx) as usize] = sampler.sample((bx + xx) as f32, (by + yy) as f32);
                        }
                    }
                    let tile: Arc<[f32]> = Arc::from(tile);
                    self.tiles.insert((tx, ty), tile.clone());
                    tile
                };
                let ix0 = x0.max(tx * GRAIN_TILE);
                let ix1 = x1.min((tx + 1) * GRAIN_TILE);
                let iy0 = y0.max(ty * GRAIN_TILE);
                let iy1 = y1.min((ty + 1) * GRAIN_TILE);
                let len = (ix1 - ix0) as usize;
                if len == 0 {
                    continue;
                }
                for y in iy0..iy1 {
                    let src = ((y - ty * GRAIN_TILE) * GRAIN_TILE + (ix0 - tx * GRAIN_TILE)) as usize;
                    let dst = (y - y0) as usize * w + (ix0 - x0) as usize;
                    out[dst..dst + len].copy_from_slice(&arr[src..src + len]);
                }
            }
        }
    }
}

/// One dab's grain values, laid out row-major over its rectangle.
#[derive(Debug, Default)]
pub struct GrainField {
    x0: i32,
    y0: i32,
    w: usize,
    h: usize,
    noise: Vec<f32>,
    mask: Vec<f32>,
    amount: f32,
}
impl Clone for GrainField {
    /// A clone is an empty field; the renderer refills it for the next dab.
    fn clone(&self) -> Self {
        Self::default()
    }
}
impl GrainField {
    pub fn fill(&mut self, cache: &mut GrainCache, g: &GrainSettings, x0: i32, y0: i32, w: usize, h: usize) {
        self.x0 = x0;
        self.y0 = y0;
        self.w = w;
        self.h = h;
        cache.fill(g, x0, y0, w, h, &mut self.noise);
        self.amount = unit(g.density_jitter).powf(1.15);
        if self.amount <= 0.0001 {
            self.mask.clear();
        } else {
            cache.fill(g, x0.saturating_add(157), y0.saturating_add(89), w, h, &mut self.mask);
        }
    }
    #[inline]
    pub fn alpha_at(&self, a: f32, density: f32, index: usize) -> f32 {
        if density <= 0.0001 || a <= 0.0 {
            return a;
        }
        let noise = self.noise[index];
        let overlay = if a < 0.5 { 2.0 * a * noise } else { 1.0 - 2.0 * (1.0 - a) * (1.0 - noise) };
        let mask = if self.amount <= 0.0001 { 1.0 } else { 1.0 - self.amount + self.mask[index] * self.amount };
        unit(mix(a, overlay, unit(density)) * mask)
    }
    /// Debug helper for tests: the field's top-left document pixel.
    pub fn origin(&self) -> (i32, i32) {
        (self.x0, self.y0)
    }
    pub fn size(&self) -> (usize, usize) {
        (self.w, self.h)
    }
}

fn rgb_to_hsl(c: [f32; 3]) -> (f32, f32, f32) {
    let hi = c[0].max(c[1]).max(c[2]);
    let lo = c[0].min(c[1]).min(c[2]);
    let l = (hi + lo) * 0.5;
    let d = hi - lo;
    if d < 0.000001 {
        return (0.0, 0.0, l);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(0.000001);
    let h = if hi == c[0] {
        let v = (c[1] - c[2]) / d;
        if v < 0.0 { v + 6.0 } else { v }
    } else if hi == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    };
    (h / 6.0, s, l)
}
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [f32; 3] {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h = h * 6.0;
    // h.rem_euclid(2.0) for the hue range this module passes in ([0, 6)) without fmod.
    let h2 = h - 2.0 * (h * 0.5).floor();
    let x = c * (1.0 - (h2 - 1.0).abs());
    let m = l - c * 0.5;
    let rgb = if h < 1.0 {
        [c, x, 0.0]
    } else if h < 2.0 {
        [x, c, 0.0]
    } else if h < 3.0 {
        [0.0, c, x]
    } else if h < 4.0 {
        [0.0, x, c]
    } else if h < 5.0 {
        [x, 0.0, c]
    } else {
        [c, 0.0, x]
    };
    rgb.map(|v| v + m)
}

#[cfg(test)]
mod grain_cache_tests {
    use super::*;

    #[test]
    fn cached_field_matches_direct_alpha() {
        let g = GrainSettings { density: 0.8, size: 48.0, size_jitter: 0.3, density_jitter: 0.4, ..Default::default() };
        let mut cache = GrainCache::default();
        let mut field = GrainField::default();
        let (x0, y0, w, h) = (-3, 5, 47, 39);
        field.fill(&mut cache, &g, x0, y0, w, h);
        assert_eq!(field.origin(), (x0, y0));
        assert_eq!(field.size(), (w, h));
        for y in y0..y0 + h as i32 {
            for x in x0..x0 + w as i32 {
                let a = ((x * 37 + y * 11).rem_euclid(1000)) as f32 / 999.0;
                let expect = g.alpha(a, 0.73, x, y);
                let got = field.alpha_at(a, 0.73, (y - y0) as usize * w + (x - x0) as usize);
                assert!((got - expect).abs() < 1e-6, "({x},{y}): {got} vs {expect}");
            }
        }
        // A second fill over the same rect reuses the tiles and stays exact.
        field.fill(&mut cache, &g, x0, y0, w, h);
        assert!((field.alpha_at(0.4, 0.73, 20 * w + 20) - g.alpha(0.4, 0.73, x0 + 20, y0 + 20)).abs() < 1e-6);
    }
}

#[cfg(test)]
mod wet_edge_fast_tests {
    use super::*;

    #[test]
    fn fast_pow_unit_tracks_powf() {
        let mut worst = 0.0f32;
        for i in 1..1000 {
            let base = i as f32 / 1000.0;
            for j in 0..=16 {
                let p = 1.0 + j as f32 * 0.25;
                let got = fast_pow_unit(base, p);
                let expect = base.powf(p);
                worst = worst.max((got - expect).abs());
            }
        }
        assert!(worst < 1e-4, "worst fast_pow_unit error {worst}");
        assert_eq!(fast_pow_unit(0.0, 1.5), 0.0);
        assert_eq!(fast_pow_unit(1.0, 1.5), 1.0);
    }

    #[test]
    fn spatial_edge_row_matches_slice() {
        let stride = 60usize;
        let h = 50usize;
        let data: Vec<f32> = (0..stride * h).map(|i| ((i * 37 + 11) % 97) as f32 / 97.0).collect();
        let (x0, y0) = (-11, -11);
        let ws = WetEdgeSettings { style: WetStyle::Watercolor2, outline: WetOutline::Stroke, width: 2.0, ..Default::default() };
        let x_start = 0;
        let y = 0;
        let n = 20usize;
        let a_row: Vec<f32> = (0..n).map(|i| 0.05 + ((i * 53) % 80) as f32 / 100.0).collect();
        for w in [0.0f32, 1.0, 2.0] {
            let mut out = vec![0.0f32; n];
            ws.spatial_edge_row(&a_row, &mut out, x_start, y, w, &data, x0, y0, stride);
            for i in 0..n {
                let x = x_start + i as i32;
                let expect = ws.spatial_edge_slice(a_row[i], w, x, y, &data, x0, y0, stride);
                assert!((out[i] - expect).abs() < 1e-5, "w={w} x={x}: row {} vs slice {}", out[i], expect);
            }
        }
    }
}
