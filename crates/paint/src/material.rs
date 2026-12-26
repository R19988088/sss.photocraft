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
// Independent control source for the wet-edge interior opacity. `Off` still applies the
// Maximum Opacity ceiling; every other control maps to 0..=1 solidity, scaled under that ceiling.
choices!(WetTranslucencyControl, Off, PenPressure, Dwell, Direction, PenTilt, Rotation);

fn default_internal_max_opacity() -> f32 {
    1.0
}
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
    /// 最大不透明度 0..=1，默认 1.0：湿边开启时内部覆盖率的最高不透明度。与独立控制源相乘，
    /// 控制源实度为 1（满压、停止或关闭控制）时系数等于该上限；默认 1.0 等于不封顶。
    /// 字段名保留历史上的 `internalTranslucency` 兼容语义，但 JSON 键使用 `internalMaxOpacity`，
    /// 避免旧预设里默认的 `internalTranslucency: 0` 被误读成全透明。
    #[serde(rename = "internalMaxOpacity", default = "default_internal_max_opacity")]
    pub internal_translucency: f32,
    /// 最大不透明的独立控制源。缺失时默认 `Off`：仍按最大不透明度封顶，不再被画笔的
    /// 默认压力不透明度接管；旧 JSON 中的 `internalTranslucencyControl` 键会被忽略。
    #[serde(rename = "internalMaxOpacityControl", default)]
    pub internal_translucency_control: WetTranslucencyControl,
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
            internal_translucency: 1.0,
            internal_translucency_control: WetTranslucencyControl::Off,
            color_mode: WetColorMode::Normal,
            edge_control: WetEdgeControl::Expansion,
            outline: WetOutline::Stroke,
        }
    }
}

/// Resolved per-dab strength, width and single-dab width in the renderer's domain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedWet {
    pub strength: f32,
    pub width: f32,
    pub stamp_width: f32,
    /// Post-wet internal opacity factor (1.0 = unchanged). Kept separate from dab coverage so
    /// the wet-edge lift cannot cancel it.
    pub internal_opacity: f32,
}
impl Default for ResolvedWet {
    fn default() -> Self {
        Self { strength: 0.0, width: 0.0, stamp_width: 0.0, internal_opacity: 1.0 }
    }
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
    internal_opacity: f32,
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
        if a <= 0.0 {
            return a;
        }
        let wet_alpha = if self.strength_off {
            a
        } else {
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
        };
        apply_internal_translucency(a, wet_alpha, self.internal_opacity)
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

/// Applies the internal opacity factor after wet-edge shaping.
///
/// `raw_a` is the dab's coverage before the wet edge, `wet_alpha` is the coverage after it
/// (including the edge lift), and `factor` is in 0..=1. The interior becomes `raw_a * factor`,
/// while the wet-edge increment `wet_alpha - raw_a` is preserved, so the maximum opacity can
/// cap the interior without erasing the rim. When `wet_alpha < raw_a` (a shaped stroke that
/// already darkened its interior), the result scales coherently instead.
#[inline]
pub(crate) fn apply_internal_translucency(raw_a: f32, wet_alpha: f32, factor: f32) -> f32 {
    if factor >= 1.0 {
        return wet_alpha;
    }
    let f = if factor.is_finite() { factor.clamp(0.0, 1.0) } else { 1.0 };
    if f >= 1.0 {
        return wet_alpha;
    }
    let out = if wet_alpha >= raw_a {
        wet_alpha - raw_a * (1.0 - f)
    } else {
        wet_alpha * f
    };
    unit(out)
}

impl WetEdgeSettings {
    /// 逐 dab 内部不透明度系数：`solid` 为该控制源映射出的实度（1 = 完全实，0 = 最淡）。
    /// `M = internal_translucency` 是最大不透明度上限（默认 1.0）。控制源为 `Off` 时直接返回
    /// `M`，因此仍会限制最高不透明度，不会被画笔默认压力不透明度绕过；其他控制源返回
    /// `M * solid^2.4`，实端等于 `M`、淡端为 0。湿边未开启时调用方传入 1.0，本字段不生效。
    pub fn internal_opacity_factor(&self, solid: f32) -> f32 {
        let m = if self.internal_translucency.is_finite() {
            self.internal_translucency.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if self.internal_translucency_control == WetTranslucencyControl::Off {
            return m;
        }
        let s = if solid.is_finite() { solid.clamp(0.0, 1.0) } else { 1.0 };
        m * s.powf(2.4)
    }
    fn clamp_boost(v: f32) -> f32 {
        if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
    }
    /// 用户调的变暗/饱和度增益（已按 C3 钳制到 0..1，非有限值按 0）。
    fn saturation_boost(&self) -> f32 {
        Self::clamp_boost(self.saturation)
    }
    fn brightness_boost(&self) -> f32 {
        Self::clamp_boost(self.brightness)
    }
    /// 湿边调色是否实际参与计算。颜色模式为 `Normal` 但变暗/饱和度 > 0 时按 HSL 色调替换处理，
    /// 让两个滑杆在默认模式下也能对三种湿边样式生效；两个增益都为 0 时保持直通。
    fn effective_color_mode(&self) -> WetColorMode {
        match self.color_mode {
            WetColorMode::Normal if self.saturation_boost() > 0.0 || self.brightness_boost() > 0.0 => WetColorMode::Hsl,
            mode => mode,
        }
    }
    pub(crate) fn has_color_adjustment(&self) -> bool {
        self.effective_color_mode() != WetColorMode::Normal
    }
    pub fn resolve(&self, control: f32, diameter: f32) -> ResolvedWet {
        self.resolve_with_translucency(control, diameter, 1.0)
    }
    /// Resolves strength/width like [`resolve`](Self::resolve), then attaches the per-dab
    /// post-wet internal opacity factor (clamped to 0..=1; 1 leaves the dab opaque).
    pub fn resolve_with_translucency(&self, control: f32, diameter: f32, internal_opacity: f32) -> ResolvedWet {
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
        let internal_opacity = if internal_opacity.is_finite() { internal_opacity.clamp(0.0, 1.0) } else { 1.0 };
        ResolvedWet {
            strength: mix(strength, self.strength.clamp(0.0, 2.0), unit(control)) * if watercolor { 1.4 } else { 0.5 },
            width: w.clamp(0.0, 5.0) * if watercolor { 0.7 } else { 0.4 },
            stamp_width: sw.clamp(0.0, 5.0) * if watercolor { 0.7 } else { 0.4 },
            internal_opacity,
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
        if a <= 0.0 {
            return a;
        }
        let wet_alpha = if wet.strength <= 0.0001 {
            a
        } else {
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
        };
        apply_internal_translucency(a, wet_alpha, wet.internal_opacity)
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
            internal_opacity: wet.internal_opacity,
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
        if a <= 0.0 {
            return (edge, a);
        }
        let wet_alpha = if wet.strength <= 0.0001 {
            a
        } else {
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
            if self.edge_control == WetEdgeControl::Expansion { a.max(filtered) } else { filtered }
        };
        (edge, apply_internal_translucency(a, wet_alpha, wet.internal_opacity))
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
    fn tone_base(&self) -> (f32, f32, f32) {
        match self.style {
            WetStyle::Photoshop => (0.05, 0.10, 1.0),
            WetStyle::Watercolor => (0.27, 0.45, 2.0),
            WetStyle::Watercolor2 => (0.33, 0.54, 2.0),
        }
    }
    /// Photoshop-style tint of a constant paint colour: everything except the edge strength is
    /// fixed for the whole dab, so the HSL round trip runs once instead of per pixel.
    pub(crate) fn constant_target(&self, paint: [f32; 4]) -> Option<[f32; 3]> {
        let mode = self.effective_color_mode();
        if self.style != WetStyle::Photoshop || mode == WetColorMode::Normal {
            return None;
        }
        let (sat, drop, gain) = self.tone_base();
        let (h, s, l) = rgb_to_hsl([paint[0], paint[1], paint[2]]);
        let tone = hsl_to_rgb(
            h,
            unit(s + sat + self.saturation_boost() * gain),
            unit(l - drop - self.brightness_boost() * gain),
        );
        let mut target = [0.0f32; 3];
        for i in 0..3 {
            target[i] = match mode {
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
        let mode = self.effective_color_mode();
        if self.style == WetStyle::Photoshop || mode == WetColorMode::Normal || base[3] <= 0.0001 {
            return None;
        }
        let c = base;
        let (h, s, l) = rgb_to_hsl([c[0], c[1], c[2]]);
        let (sat, drop, gain) = self.tone_base();
        let tone = hsl_to_rgb(
            h,
            unit(s + sat + self.saturation_boost() * gain),
            unit(l - drop - self.brightness_boost() * gain),
        );
        let mut target = [0.0f32; 3];
        for i in 0..3 {
            target[i] = match mode {
                WetColorMode::Multiply => c[i] * tone[i],
                WetColorMode::ColorBurn => unit(1.0 - (1.0 - c[i]) / tone[i].max(0.01)),
                _ => tone[i],
            };
        }
        Some(target)
    }
    pub(crate) fn color_with_effect(&self, paint: [f32; 4], base: [f32; 4], effect: f32) -> [f32; 4] {
        let mode = self.effective_color_mode();
        if mode == WetColorMode::Normal || effect <= 0.0 {
            return paint;
        }
        let watercolor = self.style != WetStyle::Photoshop;
        if watercolor && base[3] <= 0.0001 {
            return paint;
        }
        let c = if watercolor { base } else { paint };
        let effect = if watercolor { effect * unit(base[3]) } else { effect };
        let (h, s, l) = rgb_to_hsl([c[0], c[1], c[2]]);
        let (sat, drop, gain) = self.tone_base();
        let tone = hsl_to_rgb(
            h,
            unit(s + sat + self.saturation_boost() * gain),
            unit(l - drop - self.brightness_boost() * gain),
        );
        let mut out = paint;
        for i in 0..3 {
            let target = match mode {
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
    pub(crate) fn mask_amount(&self) -> f32 {
        unit(self.density_jitter).powf(1.15)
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
pub(crate) const GRAIN_TILE: i32 = 32;
/// Density-jitter mask samples the noise this far from the pixel (document pixels).
pub(crate) const GRAIN_MASK_DX: i32 = 157;
pub(crate) const GRAIN_MASK_DY: i32 = 89;
/// ~32 MB of cached f32 tiles; a long 900 px stroke touches a few thousand.
const GRAIN_TILE_LIMIT: usize = 8192;

/// Shared, canvas-locked grain noise tiles (pre-baked once per brush grain size).
///
/// Grain is a pure function of document position and (`size`, `size_jitter`), so the tiles can be
/// baked once — across dabs *and* across strokes — instead of being recomputed for every stroke
/// start. Tiles beyond the memory budget are evicted least-recently-used, so a long large-brush
/// stroke never throws away the tiles it is still painting over.
#[derive(Debug, Default)]
struct GrainTileStore {
    key: Option<(u32, u32)>,
    tick: u64,
    tiles: HashMap<(i32, i32), (u64, Arc<[f32]>)>,
}

fn grain_tile_store() -> std::sync::MutexGuard<'static, GrainTileStore> {
    static STORE: std::sync::OnceLock<std::sync::Mutex<GrainTileStore>> = std::sync::OnceLock::new();
    let store = STORE.get_or_init(|| std::sync::Mutex::new(GrainTileStore::default()));
    store.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Shared warp-field tiles: `fbm(x·0.013 + 3.1, y·0.013 + 7.2)` and
/// `fbm(x·0.013 + 11.3, y·0.013 + 17.5)` at every pixel, two f32 per pixel. The warp displacement
/// does not depend on the grain size, so these fields are pre-baked once and shared by every
/// `GrainSettings` (and every stroke).
#[derive(Debug, Default)]
struct WarpTileStore {
    tick: u64,
    tiles: HashMap<(i32, i32), (u64, Arc<[f32]>)>,
}
const WARP_TILE_LIMIT: usize = 2048;

fn warp_tile_store() -> std::sync::MutexGuard<'static, WarpTileStore> {
    static STORE: std::sync::OnceLock<std::sync::Mutex<WarpTileStore>> = std::sync::OnceLock::new();
    let store = STORE.get_or_init(|| std::sync::Mutex::new(WarpTileStore::default()));
    store.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Hashes of the integer noise lattice over one tile patch. A 32² tile only touches a handful of
/// lattice corners, so an octave is evaluated with one bilinear lookup per pixel instead of four
/// fresh 64-bit hashes. The interpolation repeats [`value_noise`]'s exact arithmetic, so baked
/// values stay bit-identical to direct sampling.
struct LatticeGrid {
    ix0: i32,
    iy0: i32,
    gw: usize,
    vals: Vec<f32>,
}
impl LatticeGrid {
    fn new(umin: f32, umax: f32, vmin: f32, vmax: f32) -> Self {
        let (umin, umax) = if umin <= umax { (umin, umax) } else { (umax, umin) };
        let (vmin, vmax) = if vmin <= vmax { (vmin, vmax) } else { (vmax, vmin) };
        // One lattice cell of slack on every side absorbs float rounding at the tile edges.
        let ix0 = umin.floor() as i32 - 1;
        let ix1 = umax.floor() as i32 + 2;
        let iy0 = vmin.floor() as i32 - 1;
        let iy1 = vmax.floor() as i32 + 2;
        let gw = (ix1 - ix0 + 1) as usize;
        let gh = (iy1 - iy0 + 1) as usize;
        let mut vals = Vec::with_capacity(gw * gh);
        for iy in iy0..=iy1 {
            for ix in ix0..=ix1 {
                vals.push(crate::rng::hash2(ix, iy, 0));
            }
        }
        Self { ix0, iy0, gw, vals }
    }
    #[inline(always)]
    fn tap(&self, ix: usize, iy: usize, fx: f32, fy: f32) -> f32 {
        let gw = self.gw;
        let i = iy * gw + ix;
        // One bounds check covers the whole 2×2 window (the grid keeps a slack cell on every side).
        let w = &self.vals[i..i + gw + 2];
        let n00 = w[0];
        let n10 = w[1];
        let n01 = w[gw];
        let n11 = w[gw + 1];
        let a = n00 + (n10 - n00) * fx;
        let b = n01 + (n11 - n01) * fx;
        a + (b - a) * fy
    }
    #[inline(always)]
    fn sample(&self, x: f32, y: f32) -> f32 {
        let xf = x.floor();
        let yf = y.floor();
        let ix = (xf as i32 - self.ix0) as usize;
        let iy = (yf as i32 - self.iy0) as usize;
        let fx = x - xf;
        let fy = y - yf;
        let fx = fx * fx * (3.0 - 2.0 * fx);
        let fy = fy * fy * (3.0 - 2.0 * fy);
        self.tap(ix, iy, fx, fy)
    }
    #[inline(always)]
    fn tap_axis(x: f32, origin: i32) -> (usize, f32) {
        let xf = x.floor();
        let fx = x - xf;
        ((xf as i32 - origin) as usize, fx * fx * (3.0 - 2.0 * fx))
    }
}

/// Lattice taps for a field whose `u` depends only on the column and `v` only on the row
/// (warp tiles and unwarped grain tiles). Precomputing the per-column/row floor, index and
/// smoothstep removes all coordinate math from the per-pixel loop.
struct AxisTaps {
    ix: [usize; GRAIN_TILE as usize],
    fx: [f32; GRAIN_TILE as usize],
    iy: [usize; GRAIN_TILE as usize],
    fy: [f32; GRAIN_TILE as usize],
}
struct PreparedFbm<'a> {
    grid: &'a FbmLattice,
    oct: [AxisTaps; 3],
}
impl<'a> PreparedFbm<'a> {
    fn new(grid: &'a FbmLattice, us: [f32; GRAIN_TILE as usize], vs: [f32; GRAIN_TILE as usize]) -> Self {
        let muls = [1.0f32, 2.07, 4.2849];
        let oct = std::array::from_fn(|o| {
            let g = match o {
                0 => &grid.g0,
                1 => &grid.g1,
                _ => &grid.g2,
            };
            let mut t = AxisTaps {
                ix: [0; GRAIN_TILE as usize],
                fx: [0.0; GRAIN_TILE as usize],
                iy: [0; GRAIN_TILE as usize],
                fy: [0.0; GRAIN_TILE as usize],
            };
            for j in 0..GRAIN_TILE as usize {
                let (ix, fx) = LatticeGrid::tap_axis(us[j] * muls[o], g.ix0);
                let (iy, fy) = LatticeGrid::tap_axis(vs[j] * muls[o], g.iy0);
                t.ix[j] = ix;
                t.fx[j] = fx;
                t.iy[j] = iy;
                t.fy[j] = fy;
            }
            t
        });
        Self { grid, oct }
    }
    #[inline(always)]
    fn tap_oct(g: &LatticeGrid, t: &AxisTaps, xx: usize, yy: usize) -> f32 {
        g.tap(t.ix[xx], t.iy[yy], t.fx[xx], t.fy[yy])
    }
    #[inline(always)]
    fn eval(&self, xx: usize, yy: usize) -> f32 {
        let v0 = Self::tap_oct(&self.grid.g0, &self.oct[0], xx, yy);
        let v1 = Self::tap_oct(&self.grid.g1, &self.oct[1], xx, yy);
        let v2 = Self::tap_oct(&self.grid.g2, &self.oct[2], xx, yy);
        (v0 * 0.56 + v1 * 0.28 + v2 * 0.14) / 0.98
    }
}

/// The three octave lattices of one `fbm` over a tile patch.
struct FbmLattice {
    g0: LatticeGrid,
    g1: LatticeGrid,
    g2: LatticeGrid,
}
impl FbmLattice {
    fn new(u_min: f32, u_max: f32, v_min: f32, v_max: f32) -> Self {
        Self {
            g0: LatticeGrid::new(u_min, u_max, v_min, v_max),
            g1: LatticeGrid::new(u_min * 2.07, u_max * 2.07, v_min * 2.07, v_max * 2.07),
            g2: LatticeGrid::new(u_min * 4.2849, u_max * 4.2849, v_min * 4.2849, v_max * 4.2849),
        }
    }
    /// Bit-identical to [`fbm`] at `(u, v)`.
    #[inline(always)]
    fn eval(&self, u: f32, v: f32) -> f32 {
        (self.g0.sample(u, v) * 0.56 + self.g1.sample(u * 2.07, v * 2.07) * 0.28 + self.g2.sample(u * 4.2849, v * 4.2849) * 0.14) / 0.98
    }
}

fn build_warp_tile(tx: i32, ty: i32) -> Arc<[f32]> {
    let (bx, by) = (tx * GRAIN_TILE, ty * GRAIN_TILE);
    let (x0, y0) = (bx as f32, by as f32);
    let (x1, y1) = ((bx + GRAIN_TILE - 1) as f32, (by + GRAIN_TILE - 1) as f32);
    // fbm(x·0.013 + 3.1, y·0.013 + 7.2) and fbm(x·0.013 + 11.3, y·0.013 + 17.5): the low-frequency
    // warp field spans at most a couple of lattice cells per tile, so baking its lattice once is
    // ~100× fewer hashes than sampling every pixel directly.
    let mut us_x = [0.0f32; GRAIN_TILE as usize];
    let mut vs_x = [0.0f32; GRAIN_TILE as usize];
    let mut us_y = [0.0f32; GRAIN_TILE as usize];
    let mut vs_y = [0.0f32; GRAIN_TILE as usize];
    for j in 0..GRAIN_TILE {
        us_x[j as usize] = (bx + j) as f32 * 0.013 + 3.1;
        vs_x[j as usize] = (by + j) as f32 * 0.013 + 7.2;
        us_y[j as usize] = (bx + j) as f32 * 0.013 + 11.3;
        vs_y[j as usize] = (by + j) as f32 * 0.013 + 17.5;
    }
    let (a, b) = (x0 * 0.013 + 3.1, x1 * 0.013 + 3.1);
    let (c, d) = (y0 * 0.013 + 7.2, y1 * 0.013 + 7.2);
    let fx = FbmLattice::new(a, b, c, d);
    let (a, b) = (x0 * 0.013 + 11.3, x1 * 0.013 + 11.3);
    let (c, d) = (y0 * 0.013 + 17.5, y1 * 0.013 + 17.5);
    let fy = FbmLattice::new(a, b, c, d);
    let prep_x = PreparedFbm::new(&fx, us_x, vs_x);
    let prep_y = PreparedFbm::new(&fy, us_y, vs_y);
    let mut tile = vec![0.0f32; (GRAIN_TILE * GRAIN_TILE * 2) as usize];
    for yy in 0..GRAIN_TILE {
        for xx in 0..GRAIN_TILE {
            let i = ((yy * GRAIN_TILE + xx) * 2) as usize;
            tile[i] = prep_x.eval(xx as usize, yy as usize);
            tile[i + 1] = prep_y.eval(xx as usize, yy as usize);
        }
    }
    Arc::from(tile)
}

/// The warp tiles for a batch of grain tiles; bakes any missing ones in one parallel pass.
fn warp_tiles_for(keys: &[(i32, i32)]) -> Vec<Arc<[f32]>> {
    let mut store = warp_tile_store();
    let mut missing: Vec<(i32, i32)> = Vec::new();
    for &k in keys {
        if !store.tiles.contains_key(&k) {
            missing.push(k);
        }
    }
    missing.sort_unstable();
    missing.dedup();
    if !missing.is_empty() {
        use rayon::prelude::*;
        let built: Vec<((i32, i32), Arc<[f32]>)> = if missing.len() >= 2 {
            missing.par_iter().map(|&(tx, ty)| ((tx, ty), build_warp_tile(tx, ty))).collect()
        } else {
            missing.iter().map(|&(tx, ty)| ((tx, ty), build_warp_tile(tx, ty))).collect()
        };
        for (k, tile) in built {
            store.tiles.insert(k, (0, tile));
        }
    }
    store.tick = store.tick.wrapping_add(1);
    let tick = store.tick;
    let mut out = Vec::with_capacity(keys.len());
    for &k in keys {
        let Some((last, arr)) = store.tiles.get_mut(&k) else {
            out.push(Arc::from(Vec::<f32>::new()));
            continue;
        };
        *last = tick;
        out.push(Arc::clone(arr));
    }
    if store.tiles.len() > WARP_TILE_LIMIT {
        let target = WARP_TILE_LIMIT - WARP_TILE_LIMIT / 8;
        let mut ages: Vec<(u64, (i32, i32))> = store.tiles.iter().map(|(&k, &(t, _))| (t, k)).collect();
        ages.sort_unstable();
        for &(_, k) in ages.iter().take(store.tiles.len().saturating_sub(target)) {
            store.tiles.remove(&k);
        }
    }
    out
}

/// Evaluate one `GRAIN_TILE`² block of [`GrainSampler::sample`]. Pure, so tiles can be baked in
/// parallel. `warp` is the matching warp-field tile (two f32 per pixel) when `sampler.warp`
/// warps coordinates, else `None`.
fn build_grain_tile(sampler: GrainSampler, tx: i32, ty: i32, warp: Option<&[f32]>) -> Arc<[f32]> {
    let (bx, by) = (tx * GRAIN_TILE, ty * GRAIN_TILE);
    let mut tile = vec![0.0f32; (GRAIN_TILE * GRAIN_TILE) as usize];
    let (x0, y0) = (bx as f32, by as f32);
    let (x1, y1) = ((bx + GRAIN_TILE - 1) as f32, (by + GRAIN_TILE - 1) as f32);
    let warped = sampler.warp > 0.0001;
    match warp {
        Some(w) if warped && w.len() == (GRAIN_TILE * GRAIN_TILE * 2) as usize => {
            let half = sampler.warp * 0.5;
            let scale = sampler.scale;
            let warp = sampler.warp;
            let grid = FbmLattice::new((x0 - half) / scale, (x1 + half) / scale, (y0 - half) / scale, (y1 + half) / scale);
            for yy in 0..GRAIN_TILE {
                let y = (by + yy) as f32;
                for xx in 0..GRAIN_TILE {
                    let x = (bx + xx) as f32;
                    let i = (yy * GRAIN_TILE + xx) as usize;
                    let (wx, wy) = ((w[2 * i] - 0.5) * warp, (w[2 * i + 1] - 0.5) * warp);
                    tile[i] = grid.eval((x + wx) / scale, (y + wy) / scale);
                }
            }
        }
        _ if !warped => {
            let scale = sampler.scale;
            let grid = FbmLattice::new(x0 / scale, x1 / scale, y0 / scale, y1 / scale);
            let mut us = [0.0f32; GRAIN_TILE as usize];
            let mut vs = [0.0f32; GRAIN_TILE as usize];
            for j in 0..GRAIN_TILE {
                us[j as usize] = (bx + j) as f32 / scale;
                vs[j as usize] = (by + j) as f32 / scale;
            }
            let prep = PreparedFbm::new(&grid, us, vs);
            for yy in 0..GRAIN_TILE {
                for xx in 0..GRAIN_TILE {
                    let i = (yy * GRAIN_TILE + xx) as usize;
                    tile[i] = prep.eval(xx as usize, yy as usize);
                }
            }
        }
        // A warped tile whose warp tile is unavailable: evaluate the reference formula directly.
        _ => {
            for yy in 0..GRAIN_TILE {
                for xx in 0..GRAIN_TILE {
                    let (x, y) = ((bx + xx) as f32, (by + yy) as f32);
                    let i = (yy * GRAIN_TILE + xx) as usize;
                    tile[i] = sampler.sample(x, y);
                }
            }
        }
    }
    Arc::from(tile)
}

/// Top-left and bottom-right tile coordinates touched by a document rectangle.
fn tile_span(x0: i32, y0: i32, w: usize, h: usize) -> (i32, i32, i32, i32) {
    let x1 = x0.saturating_add(w as i32);
    let y1 = y0.saturating_add(h as i32);
    (x0.div_euclid(GRAIN_TILE), y0.div_euclid(GRAIN_TILE), (x1 - 1).div_euclid(GRAIN_TILE), (y1 - 1).div_euclid(GRAIN_TILE))
}

fn prepare_buf(out: &mut Vec<f32>, len: usize) {
    if out.len() != len {
        out.clear();
        out.resize(len, 0.0);
    }
}

/// Copy a document rectangle out of the tile store, row by row (sequential writes, one tile lookup
/// per tile-row) and mark the tiles used at `tick` for LRU eviction.
fn copy_from_store(store: &mut GrainTileStore, x0: i32, y0: i32, w: usize, h: usize, out: &mut [f32], tick: u64) {
    let (tx0, _, tx1, _) = tile_span(x0, y0, w, h);
    let x1 = x0.saturating_add(w as i32);
    let y1 = y0.saturating_add(h as i32);
    let mut row_tiles: Vec<(i32, Arc<[f32]>)> = Vec::with_capacity((tx1 - tx0 + 1) as usize);
    let mut current_ty = i32::MIN;
    for y in y0..y1 {
        let ty = y.div_euclid(GRAIN_TILE);
        if ty != current_ty {
            current_ty = ty;
            row_tiles.clear();
            for tx in tx0..=tx1 {
                let Some((last, arr)) = store.tiles.get_mut(&(tx, ty)) else { continue };
                *last = tick;
                row_tiles.push((tx, Arc::clone(arr)));
            }
        }
        let iy = (y - ty * GRAIN_TILE) as usize * GRAIN_TILE as usize;
        let dst_row = (y - y0) as usize * w;
        for (tx, arr) in &row_tiles {
            let ix0 = x0.max(tx * GRAIN_TILE);
            let ix1 = x1.min((tx + 1) * GRAIN_TILE);
            let len = (ix1 - ix0) as usize;
            if len == 0 {
                continue;
            }
            let src = iy + (ix0 - tx * GRAIN_TILE) as usize;
            let dst = dst_row + (ix0 - x0) as usize;
            let src = &arr[src..src + len];
            let dst_row_out = &mut out[dst..dst + len];
            if len == GRAIN_TILE as usize {
                // Full tile segment (the common case): fixed-size copy stays inline/vectorised.
                for i in 0..GRAIN_TILE as usize {
                    dst_row_out[i] = src[i];
                }
            } else {
                dst_row_out.copy_from_slice(src);
            }
        }
    }
}

/// Shared zero tile standing in for a disabled density mask (density jitter ~0), so the direct
/// tile raster path needs no mask branch.
fn zero_grain_tile() -> Arc<[f32]> {
    static ZERO: std::sync::OnceLock<Arc<[f32]>> = std::sync::OnceLock::new();
    Arc::clone(ZERO.get_or_init(|| Arc::from(vec![0.0f32; (GRAIN_TILE * GRAIN_TILE) as usize])))
}

/// Tile references covering one document rectangle, row-major over its tile span.
#[derive(Debug)]
pub(crate) struct TileGrid {
    pub(crate) origin_tx: i32,
    pub(crate) origin_ty: i32,
    pub(crate) nx: usize,
    #[allow(dead_code)]
    pub(crate) ny: usize,
    pub(crate) tiles: Vec<Arc<[f32]>>,
}
impl TileGrid {
    fn span(x0: i32, y0: i32, w: usize, h: usize) -> (i32, i32, usize, usize) {
        let (tx0, ty0, tx1, ty1) = tile_span(x0, y0, w, h);
        (tx0, ty0, (tx1 - tx0 + 1) as usize, (ty1 - ty0 + 1) as usize)
    }
    /// Locks the tile references for a rectangle into the grid and marks them used at `tick`.
    fn build(store: &mut GrainTileStore, x0: i32, y0: i32, w: usize, h: usize, tick: u64) -> Self {
        let (tx0, ty0, nx, ny) = Self::span(x0, y0, w, h);
        let mut tiles = Vec::with_capacity(nx * ny);
        for ty in 0..ny as i32 {
            for tx in 0..nx as i32 {
                match store.tiles.get_mut(&(tx0 + tx, ty0 + ty)) {
                    Some((last, arr)) => {
                        *last = tick;
                        tiles.push(Arc::clone(arr));
                    }
                    None => tiles.push(zero_grain_tile()),
                }
            }
        }
        Self { origin_tx: tx0, origin_ty: ty0, nx, ny, tiles }
    }
    /// A grid over the rectangle's shape that reads as zeros without touching the store.
    fn zeros(x0: i32, y0: i32, w: usize, h: usize) -> Self {
        let (tx0, ty0, nx, ny) = Self::span(x0, y0, w, h);
        Self { origin_tx: tx0, origin_ty: ty0, nx, ny, tiles: vec![zero_grain_tile(); nx * ny] }
    }
    /// Sample the tile covering document point `(x, y)` (slow path for the generic raster loop).
    #[inline]
    fn get(&self, x: i32, y: i32) -> f32 {
        let tx = (x.div_euclid(GRAIN_TILE) - self.origin_tx) as usize;
        let ty = (y.div_euclid(GRAIN_TILE) - self.origin_ty) as usize;
        let lx = x.rem_euclid(GRAIN_TILE) as usize;
        let ly = y.rem_euclid(GRAIN_TILE) as usize;
        self.tiles[ty * self.nx + tx][ly * GRAIN_TILE as usize + lx]
    }
}

/// Read-only view of one dab's grain: references to the shared pre-baked noise and density-mask
/// tiles instead of copied rows. The fast round-tip raster path reads these tiles directly, so a
/// dab pays no per-dab copy of two full w×h fields (several MB for a large brush).
#[derive(Debug)]
pub(crate) struct GrainTilesView {
    pub(crate) x0: i32,
    pub(crate) y0: i32,
    pub(crate) amount: f32,
    pub(crate) noise: TileGrid,
    pub(crate) mask: TileGrid,
}
impl GrainTilesView {
    #[inline]
    fn alpha_at(&self, a: f32, density: f32, x: i32, y: i32) -> f32 {
        if density <= 0.0001 || a <= 0.0 {
            return a;
        }
        let noise = self.noise.get(x, y);
        let overlay = if a < 0.5 { 2.0 * a * noise } else { 1.0 - 2.0 * (1.0 - a) * (1.0 - noise) };
        let mask = if self.amount <= 0.0001 {
            1.0
        } else {
            1.0 - self.amount + self.mask.get(x.saturating_add(GRAIN_MASK_DX), y.saturating_add(GRAIN_MASK_DY)) * self.amount
        };
        unit(mix(a, overlay, unit(density)) * mask)
    }
}

/// Make sure every tile touched by `rects` is in the store, baking the missing ones in one
/// parallel pass (warp field first, then noise). Returns the largest tile count touched by a
/// single rectangle, the cache-budget floor.
fn ensure_tiles(store: &mut GrainTileStore, g: &GrainSettings, rects: &[(i32, i32, usize, usize)]) -> usize {
    let key = (g.size.to_bits(), g.size_jitter.to_bits());
    if store.key != Some(key) {
        store.key = Some(key);
        store.tiles.clear();
    }
    let mut missing: Vec<(i32, i32)> = Vec::new();
    let mut needed = 0usize;
    for &(x0, y0, w, h) in rects {
        if w == 0 || h == 0 {
            continue;
        }
        let (tx0, ty0, tx1, ty1) = tile_span(x0, y0, w, h);
        needed = needed.max((tx1 - tx0 + 1) as usize * (ty1 - ty0 + 1) as usize);
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let k = (tx, ty);
                if !store.tiles.contains_key(&k) {
                    missing.push(k);
                }
            }
        }
    }
    bake_missing_tiles(store, g, missing);
    needed
}

/// Bake an explicit list of missing tiles (already checked against the store).
fn bake_missing_tiles(store: &mut GrainTileStore, g: &GrainSettings, mut missing: Vec<(i32, i32)>) {
    if missing.is_empty() {
        return;
    }
    missing.sort_unstable();
    missing.dedup();
    use rayon::prelude::*;
    let sampler = g.sampler();
    let warps = if sampler.warp > 0.0001 { warp_tiles_for(&missing) } else { Vec::new() };
    let eval = |(i, &(tx, ty)): (usize, &(i32, i32))| {
        let warp = warps.get(i).map(|w| &w[..]);
        ((tx, ty), build_grain_tile(sampler, tx, ty, warp))
    };
    let built: Vec<((i32, i32), Arc<[f32]>)> = if missing.len() >= 2 {
        missing.par_iter().enumerate().map(eval).collect()
    } else {
        missing.iter().enumerate().map(eval).collect()
    };
    for (k, tile) in built {
        store.tiles.insert(k, (0, tile));
    }
}

/// Append every tile touched by a rectangle to `out`.
pub(crate) fn rect_tiles(x0: i32, y0: i32, w: usize, h: usize, out: &mut Vec<(i32, i32)>) {
    if w == 0 || h == 0 {
        return;
    }
    let (tx0, ty0, tx1, ty1) = tile_span(x0, y0, w, h);
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            out.push((tx, ty));
        }
    }
}

/// Append every tile a round dab actually samples. The fast round grain raster skips pixels with
/// `d2 >= reach2` without reading noise or mask, so tiles whose nearest pixel centre lies outside
/// that reach never need baking. `shift` is the document offset of the sampled field (0,0 for the
/// noise field, `GRAIN_MASK_DX,DY` for the density mask).
pub(crate) fn round_circle_tiles(cx: f32, cy: f32, ro: f32, reach2: f32, shift: (i32, i32), x0: i32, y0: i32, w: usize, h: usize, out: &mut Vec<(i32, i32)>) {
    if w == 0 || h == 0 {
        return;
    }
    let (sx, sy) = shift;
    let (tx0, ty0, tx1, ty1) = tile_span(x0.saturating_add(sx), y0.saturating_add(sy), w, h);
    for ty in ty0..=ty1 {
        // Pixel centres of the sampled field's tile, mapped back to document coordinates.
        let lo_y = (ty * GRAIN_TILE - sy) as f32 + 0.5;
        let hi_y = (ty * GRAIN_TILE + GRAIN_TILE - 1 - sy) as f32 + 0.5;
        let dy = if cy < lo_y { lo_y - cy } else if cy > hi_y { cy - hi_y } else { 0.0 };
        for tx in tx0..=tx1 {
            let lo_x = (tx * GRAIN_TILE - sx) as f32 + 0.5;
            let hi_x = (tx * GRAIN_TILE + GRAIN_TILE - 1 - sx) as f32 + 0.5;
            let dx = if cx < lo_x { lo_x - cx } else if cx > hi_x { cx - hi_x } else { 0.0 };
            let dxr = dx * ro;
            if dxr * dxr + dy * dy < reach2 {
                out.push((tx, ty));
            }
        }
    }
}

/// Evict least-recently-used tiles down to a low-water mark so eviction runs rarely.
fn trim_store(store: &mut GrainTileStore, needed: usize) {
    let limit = GRAIN_TILE_LIMIT.max(needed.saturating_add(needed / 4));
    if store.tiles.len() > limit {
        let target = limit.saturating_sub(limit / 8).max(needed);
        let mut ages: Vec<(u64, (i32, i32))> = store.tiles.iter().map(|(&k, &(t, _))| (t, k)).collect();
        ages.sort_unstable();
        for &(_, k) in ages.iter().take(store.tiles.len().saturating_sub(target)) {
            store.tiles.remove(&k);
        }
    }
}

impl GrainTileStore {
    fn next_tick(&mut self) -> u64 {
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }
}

/// Handle to the shared pre-baked grain tile store. Kept as a type (rather than using the store
/// directly) so callers keep a per-renderer cache object; tiles are shared across strokes.
#[derive(Debug, Default)]
pub struct GrainCache {
    _private: (),
}
impl Clone for GrainCache {
    fn clone(&self) -> Self {
        Self::default()
    }
}
impl GrainCache {
    /// Fill the noise field (and, when `mask` is given, the density-jitter mask field) for one dab
    /// rectangle: bake any missing tiles in parallel once, then copy both fields out.
    fn fill_pair(&mut self, g: &GrainSettings, x0: i32, y0: i32, w: usize, h: usize, noise: &mut Vec<f32>, mask: Option<(i32, i32, &mut Vec<f32>)>) {
        prepare_buf(noise, w * h);
        let mut mask = mask.map(|(mx, my, buf)| {
            prepare_buf(buf, w * h);
            (mx, my, buf)
        });
        if w == 0 || h == 0 {
            return;
        }
        let mut rects: Vec<(i32, i32, usize, usize)> = Vec::with_capacity(2);
        rects.push((x0, y0, w, h));
        if let Some((mx, my, _)) = &mask {
            rects.push((*mx, *my, w, h));
        }
        let mut store = grain_tile_store();
        let needed = ensure_tiles(&mut store, g, &rects);
        let tick = store.next_tick();
        copy_from_store(&mut store, x0, y0, w, h, noise, tick);
        if let Some((mx, my, buf)) = mask.as_mut() {
            copy_from_store(&mut store, *mx, *my, w, h, buf, tick);
        }
        trim_store(&mut store, needed);
    }

    /// Bake every explicit tile key and build all chunk dab views under one store lock, so a
    /// concurrent consumer with different grain settings cannot swap the store between prefetch
    /// and view construction. `specs[i] = (active, x0, y0, w, h)` matches `fields[i]`.
    pub(crate) fn prefetch_and_fill_views(
        &mut self,
        g: &GrainSettings,
        keys: &[(i32, i32)],
        specs: &[(bool, i32, i32, usize, usize)],
        fields: &mut [GrainField],
        needed: usize,
    ) {
        let key = (g.size.to_bits(), g.size_jitter.to_bits());
        let mut store = grain_tile_store();
        if store.key != Some(key) {
            store.key = Some(key);
            store.tiles.clear();
        }
        let missing: Vec<(i32, i32)> = keys.iter().copied().filter(|k| !store.tiles.contains_key(k)).collect();
        bake_missing_tiles(&mut store, g, missing);
        for ((active, x0, y0, w, h), field) in specs.iter().zip(fields.iter_mut()) {
            if *active {
                field.fill_view_locked(&mut store, g, *x0, *y0, *w, *h);
            }
        }
        trim_store(&mut store, needed);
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
    /// Settings bits the samples were baked for (lets a batch pre-fill skip a second fill).
    key: (u32, u32),
    /// Set by [`GrainField::fill_view`]: the samples are read straight from the shared tiles
    /// instead of being copied into `noise`/`mask`.
    view: Option<GrainTilesView>,
}
impl Clone for GrainField {
    /// A clone is an empty field; the renderer refills it for the next dab.
    fn clone(&self) -> Self {
        Self::default()
    }
}
impl GrainField {
    /// True when this field already holds the samples for `g` over the given rectangle.
    pub fn covers(&self, g: &GrainSettings, x0: i32, y0: i32, w: usize, h: usize) -> bool {
        self.w == w
            && self.h == h
            && self.x0 == x0
            && self.y0 == y0
            && self.key == (g.size.to_bits(), g.size_jitter.to_bits())
            && (self.view.is_some() || !self.noise.is_empty())
    }
    pub fn fill(&mut self, cache: &mut GrainCache, g: &GrainSettings, x0: i32, y0: i32, w: usize, h: usize) {
        self.x0 = x0;
        self.y0 = y0;
        self.w = w;
        self.h = h;
        self.key = (g.size.to_bits(), g.size_jitter.to_bits());
        self.view = None;
        let amount = g.mask_amount();
        self.amount = amount;
        let mask = if amount <= 0.0001 {
            self.mask.clear();
            None
        } else {
            Some((x0.saturating_add(GRAIN_MASK_DX), y0.saturating_add(GRAIN_MASK_DY), &mut self.mask))
        };
        cache.fill_pair(g, x0, y0, w, h, &mut self.noise, mask);
    }
    /// Pre-fill the field as a zero-copy view of the shared tiles (tests and direct callers; the
    /// chunk batch uses the locked prefetch-and-fill path).
    #[cfg(test)]
    pub(crate) fn fill_view(&mut self, g: &GrainSettings, x0: i32, y0: i32, w: usize, h: usize) {
        self.x0 = x0;
        self.y0 = y0;
        self.w = w;
        self.h = h;
        self.key = (g.size.to_bits(), g.size_jitter.to_bits());
        self.amount = g.mask_amount();
        self.noise.clear();
        self.mask.clear();
        let (mx, my) = (x0.saturating_add(GRAIN_MASK_DX), y0.saturating_add(GRAIN_MASK_DY));
        let mut store = grain_tile_store();
        ensure_tiles(&mut store, g, &[(x0, y0, w, h), (mx, my, w, h)]);
        let tick = store.next_tick();
        let noise = TileGrid::build(&mut store, x0, y0, w, h, tick);
        let mask = if self.amount <= 0.0001 { TileGrid::zeros(mx, my, w, h) } else { TileGrid::build(&mut store, mx, my, w, h, tick) };
        self.view = Some(GrainTilesView { x0, y0, amount: self.amount, noise, mask });
    }
    /// Pre-fill the field as a zero-copy view of already-prefetched shared tiles while the caller
    /// holds the store lock. Missing tiles read as zeros, which is safe because the round raster
    /// skips every pixel outside its reach before touching the view, and the chunk batch
    /// prefetched a superset of the tiles those pixels can read.
    fn fill_view_locked(&mut self, store: &mut GrainTileStore, g: &GrainSettings, x0: i32, y0: i32, w: usize, h: usize) {
        self.x0 = x0;
        self.y0 = y0;
        self.w = w;
        self.h = h;
        self.key = (g.size.to_bits(), g.size_jitter.to_bits());
        self.amount = g.mask_amount();
        self.noise.clear();
        self.mask.clear();
        let (mx, my) = (x0.saturating_add(GRAIN_MASK_DX), y0.saturating_add(GRAIN_MASK_DY));
        let tick = store.next_tick();
        let noise = TileGrid::build(store, x0, y0, w, h, tick);
        let mask = if self.amount <= 0.0001 { TileGrid::zeros(mx, my, w, h) } else { TileGrid::build(store, mx, my, w, h, tick) };
        self.view = Some(GrainTilesView { x0, y0, amount: self.amount, noise, mask });
    }
    pub(crate) fn view(&self) -> Option<&GrainTilesView> {
        self.view.as_ref()
    }
    #[inline]
    pub fn alpha_at(&self, a: f32, density: f32, index: usize) -> f32 {
        if density <= 0.0001 || a <= 0.0 {
            return a;
        }
        if let Some(v) = &self.view {
            let x = self.x0 + (index % self.w) as i32;
            let y = self.y0 + (index / self.w) as i32;
            return v.alpha_at(a, density, x, y);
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
    fn baked_tiles_are_bit_exact_with_direct_sampling() {
        let g = GrainSettings { density: 0.8, size: 40.0, size_jitter: 0.4, density_jitter: 0.5, ..Default::default() };
        let sampler = g.sampler();
        let w = build_warp_tile(5, 7);
        for y in 0..GRAIN_TILE {
            for x in 0..GRAIN_TILE {
                let (px, py) = ((5 * GRAIN_TILE + x) as f32, (7 * GRAIN_TILE + y) as f32);
                let i = ((y * GRAIN_TILE + x) * 2) as usize;
                assert_eq!(w[i], fbm(px * 0.013 + 3.1, py * 0.013 + 7.2), "warp x {x},{y}");
                assert_eq!(w[i + 1], fbm(px * 0.013 + 11.3, py * 0.013 + 17.5), "warp y {x},{y}");
            }
        }
        let gt = build_grain_tile(sampler, 1000, 3, Some(&w));
        for y in 0..GRAIN_TILE {
            for x in 0..GRAIN_TILE {
                let (px, py) = ((1000 * GRAIN_TILE + x) as f32, (3 * GRAIN_TILE + y) as f32);
                let i = (y * GRAIN_TILE + x) as usize;
                let (wx, wy) = ((w[2 * i] - 0.5) * sampler.warp, (w[2 * i + 1] - 0.5) * sampler.warp);
                let expect = fbm((px + wx) / sampler.scale, (py + wy) / sampler.scale);
                assert_eq!(gt[i], expect, "warped grain {x},{y}");
            }
        }
        let plain_s = GrainSettings { size_jitter: 0.0, ..g.clone() }.sampler();
        let gt0 = build_grain_tile(plain_s, -4, 9, None);
        for y in 0..GRAIN_TILE {
            for x in 0..GRAIN_TILE {
                let (px, py) = ((-4 * GRAIN_TILE + x) as f32, (9 * GRAIN_TILE + y) as f32);
                let i = (y * GRAIN_TILE + x) as usize;
                let expect = fbm(px / plain_s.scale, py / plain_s.scale);
                assert_eq!(gt0[i], expect, "plain grain {x},{y}");
            }
        }
    }

    #[test]
    fn round_circle_tiles_cover_reachable_pixels() {
        use std::collections::HashSet;
        for (cx, cy, reach, ro) in [(10.3f32, 12.7f32, 20.0f32, 1.0f32), (-35.2, 80.9, 47.0, 0.6), (110.0, 70.0, 16.0, 1.0)] {
            let (x0, y0, w, h) = ((cx - reach - 2.0).floor() as i32, (cy - reach - 2.0).floor() as i32, (reach * 2.0 + 5.0) as usize, (reach * 2.0 + 5.0) as usize);
            let reach2 = (reach + 0.5) * (reach + 0.5);
            let mut keys = Vec::new();
            round_circle_tiles(cx, cy, ro, reach2, (0, 0), x0, y0, w, h, &mut keys);
            let set: HashSet<(i32, i32)> = keys.into_iter().collect();
            let mut mkeys = Vec::new();
            round_circle_tiles(cx, cy, ro, reach2, (GRAIN_MASK_DX, GRAIN_MASK_DY), x0, y0, w, h, &mut mkeys);
            let mset: HashSet<(i32, i32)> = mkeys.into_iter().collect();
            for y in y0..y0 + h as i32 {
                for x in x0..x0 + w as i32 {
                    let dx = x as f32 + 0.5 - cx;
                    let dxr = dx * ro;
                    let dy = y as f32 + 0.5 - cy;
                    if dxr * dxr + dy * dy < reach2 {
                        assert!(set.contains(&(x.div_euclid(GRAIN_TILE), y.div_euclid(GRAIN_TILE))), "noise tile missing for ({x},{y})");
                        let mx = x + GRAIN_MASK_DX;
                        let my = y + GRAIN_MASK_DY;
                        assert!(mset.contains(&(mx.div_euclid(GRAIN_TILE), my.div_euclid(GRAIN_TILE))), "mask tile missing for ({x},{y})");
                    }
                }
            }
        }
    }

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

    #[test]
    fn grain_fast_round_raster_matches_generic_loop() {
        use crate::brush::BrushSettings;
        use crate::{BrushContext, Dab};
        use photocraft_geom::Point;
        let g = GrainSettings { density: 0.85, size: 24.0, size_jitter: 0.4, density_jitter: 0.5, ..Default::default() };
        let brush = BrushSettings { size: 48.0, hardness: 0.5, flow: 0.4, noise: true, grain: Some(g.clone()), ..Default::default() };
        let ctx = BrushContext::new(&brush);
        let d = Dab { grain_density: 0.85, ..Dab::round(Point::new(90.0, 70.0), 24.0, 0.4) };
        let rect = ctx.dab_rect(&d, false);
        let mut cache = GrainCache::default();
        let mut field = GrainField::default();
        let mut fast = Vec::new();
        ctx.rasterize_into_cached(&d, false, rect, &mut fast, None, Some((&mut cache, &mut field)), true);
        let mut generic = Vec::new();
        ctx.rasterize_into_cached(&d, false, rect, &mut generic, None, None, true);
        assert_eq!(fast.len(), generic.len());
        let worst = fast.iter().zip(&generic).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(worst < 2e-6, "fast grain raster differs from the generic loop: {worst}");
    }

    #[test]
    fn grain_tile_view_matches_copied_field_and_generic_loop() {
        use crate::brush::BrushSettings;
        use crate::{BrushContext, Dab};
        use photocraft_geom::Point;
        let g = GrainSettings { density: 0.8, size: 48.0, size_jitter: 0.35, density_jitter: 0.5, ..Default::default() };
        let brush = BrushSettings { size: 64.0, hardness: 0.5, flow: 0.4, noise: true, grain: Some(g.clone()), ..Default::default() };
        let ctx = BrushContext::new(&brush);
        let d = Dab { grain_density: 0.8, ..Dab::round(Point::new(120.0, 95.0), 31.0, 0.4) };
        let rect = ctx.dab_rect(&d, false);
        let (w, h) = (rect.width() as usize, rect.height() as usize);
        let mut copied_cache = GrainCache::default();
        let mut copied = GrainField::default();
        copied.fill(&mut copied_cache, &g, rect.x0, rect.y0, w, h);
        let mut out_copied = Vec::new();
        ctx.rasterize_into_cached(&d, false, rect, &mut out_copied, None, Some((&mut copied_cache, &mut copied)), true);
        let mut view = GrainField::default();
        view.fill_view(&g, rect.x0, rect.y0, w, h);
        let mut dummy = GrainCache::default();
        let mut out_view = Vec::new();
        ctx.rasterize_into_cached(&d, false, rect, &mut out_view, None, Some((&mut dummy, &mut view)), true);
        let mut generic = Vec::new();
        ctx.rasterize_into_cached(&d, false, rect, &mut generic, None, None, true);
        assert_eq!(out_copied.len(), out_view.len());
        let worst = out_copied.iter().zip(&out_view).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(worst < 2e-6, "tile view raster differs from the copied field: {worst}");
        let worst = generic.iter().zip(&out_view).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(worst < 2e-6, "tile view raster differs from the generic loop: {worst}");
    }

    #[test]
    fn grain_batch_matches_single_dab_render() {
        use crate::brush::BrushSettings;
        use crate::render::{StrokeRenderer, render_stroke};
        use crate::StrokePoint;
        use photocraft_color::PixelFormat;
        use photocraft_geom::Rect;
        use photocraft_raster::Surface;
        let g = GrainSettings { density: 0.8, size: 40.0, size_jitter: 0.4, density_jitter: 0.5, ..Default::default() };
        let brush =
            BrushSettings { size: 32.0, hardness: 0.5, flow: 0.35, spacing: 0.25, pressure_size: false, noise: true, grain: Some(g), ..Default::default() };
        let pts: Vec<StrokePoint> = (0..64)
            .map(|i| {
                let t = i as f64 / 63.0;
                StrokePoint {
                    time: i as f64 * 8.0,
                    ..StrokePoint::new(20.0 + t * 100.0, 60.0 + (t * 9.0).sin() * 25.0, 0.6 + 0.4 * (t * 20.0).sin().abs() as f32)
                }
            })
            .collect();
        let fmt = PixelFormat::RGBA8;
        let base = Surface::with_default(fmt, &photocraft_raster::from_rgba(&fmt, [0.8, 0.7, 0.6, 1.0]));
        let pre = base.clone();
        let mut batched = base.clone();
        render_stroke(&mut batched, &brush, &pts, None, false, 1.0);
        let mut live = base.clone();
        let mut r = StrokeRenderer::on_surface(&brush, &pre, 1.0);
        for p in &pts {
            r.push(&[*p]);
        }
        r.finish();
        r.composite(&pre, &mut live, None, false, false);
        let all = Rect::new(0, 0, 160, 120);
        let (a, b) = (batched.read_region(all), live.read_region(all));
        let worst = a.iter().zip(&b).fold(0.0f32, |m, (x, y)| m.max((x - y).abs()));
        assert!(worst <= 1e-4, "chunked grain render differs from the single-dab path: {worst}");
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
