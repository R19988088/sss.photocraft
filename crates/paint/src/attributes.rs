//! C3 colour-only attributes. Mode numbers belong to the brush format, not layer blending.
use photocraft_color::BlendMode;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[repr(u8)]
pub enum AttributeMode {
    #[default]
    Off = 0,
    Normal,
    Darken,
    Multiply,
    ColorBurn,
    LinearBurn,
    DarkerColor,
    Lighten,
    Screen,
    ColorDodge,
    LinearDodge,
    LighterColor,
    Overlay,
    SoftLight,
    HardLight,
    VividLight,
    LinearLight,
    PinLight,
    HardMix,
    Difference,
    Exclusion,
    Subtract,
    Divide,
    Hue,
    Saturation,
    Color,
    Luminosity,
    WatercolorBurn,
    Spectral,
    OverlaySp,
    Shine,
    LumiShade,
    Invert = 33,
}
impl AttributeMode {
    pub const ALL: [Self; 33] = [
        Self::Off,
        Self::Normal,
        Self::Darken,
        Self::Multiply,
        Self::ColorBurn,
        Self::LinearBurn,
        Self::DarkerColor,
        Self::Lighten,
        Self::Screen,
        Self::ColorDodge,
        Self::LinearDodge,
        Self::LighterColor,
        Self::Overlay,
        Self::SoftLight,
        Self::HardLight,
        Self::VividLight,
        Self::LinearLight,
        Self::PinLight,
        Self::HardMix,
        Self::Difference,
        Self::Exclusion,
        Self::Subtract,
        Self::Divide,
        Self::Hue,
        Self::Saturation,
        Self::Color,
        Self::Luminosity,
        Self::WatercolorBurn,
        Self::Spectral,
        Self::OverlaySp,
        Self::Shine,
        Self::LumiShade,
        Self::Invert,
    ];
    pub fn from_code(code: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|m| *m as u32 == code)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Normal => "Normal",
            Self::Darken => "Darken",
            Self::Multiply => "Multiply",
            Self::ColorBurn => "Color Burn",
            Self::LinearBurn => "Linear Burn",
            Self::DarkerColor => "Darker Color",
            Self::Lighten => "Lighten",
            Self::Screen => "Screen",
            Self::ColorDodge => "Color Dodge",
            Self::LinearDodge => "Linear Dodge",
            Self::LighterColor => "Lighter Color",
            Self::Overlay => "Overlay",
            Self::SoftLight => "Soft Light",
            Self::HardLight => "Hard Light",
            Self::VividLight => "Vivid Light",
            Self::LinearLight => "Linear Light",
            Self::PinLight => "Pin Light",
            Self::HardMix => "Hard Mix",
            Self::Difference => "Difference",
            Self::Exclusion => "Exclusion",
            Self::Subtract => "Subtract",
            Self::Divide => "Divide",
            Self::Hue => "Hue",
            Self::Saturation => "Saturation",
            Self::Color => "Color",
            Self::Luminosity => "Luminosity",
            Self::WatercolorBurn => "Watercolor Burn",
            Self::Spectral => "Spectral",
            Self::OverlaySp => "Overlay SP",
            Self::Shine => "Shine",
            Self::LumiShade => "Lumi Shade",
            Self::Invert => "Invert Color",
        }
    }
    pub fn blend(self, d: [f32; 3], s: [f32; 3]) -> [f32; 3] {
        let ordinary = match self {
            Self::Darken => Some(BlendMode::Darken),
            Self::Multiply => Some(BlendMode::Multiply),
            Self::LinearBurn => Some(BlendMode::LinearBurn),
            Self::Lighten => Some(BlendMode::Lighten),
            Self::Screen => Some(BlendMode::Screen),
            Self::LinearDodge => Some(BlendMode::LinearDodge),
            Self::Overlay => Some(BlendMode::Overlay),
            Self::HardLight => Some(BlendMode::HardLight),
            Self::LinearLight => Some(BlendMode::LinearLight),
            Self::PinLight => Some(BlendMode::PinLight),
            Self::Difference => Some(BlendMode::Difference),
            Self::Exclusion => Some(BlendMode::Exclusion),
            Self::Subtract => Some(BlendMode::Subtract),
            _ => None,
        };
        if let Some(mode) = ordinary {
            return photocraft_color::blend::blend_rgb(mode, d, s);
        }
        let burn = |a: f32, b: f32| if b <= 0.0001 { 0.0 } else { 1.0 - ((1.0 - a) / b).min(1.0) };
        let dodge = |a: f32, b: f32| if b >= 0.9999 { 1.0 } else { (a / (1.0 - b).max(0.0001)).min(1.0) };
        match self {
            Self::ColorBurn => std::array::from_fn(|i| burn(d[i], s[i])),
            Self::ColorDodge => std::array::from_fn(|i| dodge(d[i], s[i])),
            Self::SoftLight => std::array::from_fn(|i| {
                if s[i] <= 0.5 { d[i] - (1.0 - 2.0 * s[i]) * d[i] * (1.0 - d[i]) } else { d[i] + (2.0 * s[i] - 1.0) * (d[i].max(0.0).sqrt() - d[i]) }
            }),
            Self::VividLight | Self::HardMix => std::array::from_fn(|i| {
                let v = if s[i] <= 0.5 { burn(d[i], 2.0 * s[i]) } else { dodge(d[i], 2.0 * (s[i] - 0.5)) };
                if self == Self::HardMix { if v >= 0.5 { 1.0 } else { 0.0 } } else { v }
            }),
            Self::Divide => std::array::from_fn(|i| if s[i] <= 0.0001 { 1.0 } else { (d[i] / s[i]).clamp(0.0, 1.0) }),
            Self::Hue | Self::Saturation => {
                let a = hsl(d);
                let b = hsl(s);
                rgb(if self == Self::Hue { [b[0], a[1], a[2]] } else { [a[0], b[1], a[2]] })
            }
            Self::Color => set_lum(s, lum(d)),
            Self::Luminosity => set_lum(d, lum(s)),
            Self::DarkerColor => {
                if d.iter().sum::<f32>() <= s.iter().sum::<f32>() {
                    d
                } else {
                    s
                }
            }
            Self::LighterColor => {
                if d.iter().sum::<f32>() >= s.iter().sum::<f32>() {
                    d
                } else {
                    s
                }
            }
            // The three C3 modes live in `photocraft_color::blend` so the layer modes and these
            // brush attributes are literally the same maths.
            Self::Invert => photocraft_color::blend::blend_rgb(BlendMode::InvertColor, d, s),
            Self::Spectral => photocraft_color::blend::blend_rgb(BlendMode::Spectral, d, s),
            Self::OverlaySp => {
                let a = lum(d);
                let b = lum(s);
                let l = if a >= 0.5 { 1.0 - 2.0 * (1.0 - a) * (1.0 - b) } else { 2.0 * a * b };
                let t = (0.2 + (l - a).abs() * 1.6).clamp(0.0, 1.0);
                let c = lerp(d, s, t);
                let scale = l / lum(c).max(0.0001);
                c.map(|x| (x * scale).clamp(0.0, 1.0))
            }
            Self::Shine => {
                let l = lum(d);
                let c = std::array::from_fn(|i| (d[i] + s[i] * (l * 0.85 + 0.15)).clamp(0.0, 1.0));
                let out = lum(c).max(0.0001);
                let boost = smooth(0.35, 0.95, l) * 0.16;
                c.map(|v| (out + (v - out) * (1.0 + boost)).clamp(0.0, 1.0))
            }
            Self::LumiShade => {
                let a = lum(s);
                std::array::from_fn(|i| {
                    if a > 0.5 {
                        (d[i] + 2.0 * (a - 0.5) * s[i] * d[i]).clamp(0.0, 1.0)
                    } else {
                        (d[i] * (1.0 - 2.0 * (0.5 - a) * (1.0 - d[i]))).clamp(0.0, 1.0)
                    }
                })
            }
            Self::WatercolorBurn => photocraft_color::blend::blend_rgb(BlendMode::WatercolorBurn, d, s),
            _ => s,
        }
    }
}
fn lum(c: [f32; 3]) -> f32 {
    c[0] * 0.3 + c[1] * 0.59 + c[2] * 0.11
}
fn lerp(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}
fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let mut o = c.map(|v| v + l - lum(c));
    let n = o.into_iter().fold(f32::INFINITY, f32::min);
    let x = o.into_iter().fold(f32::NEG_INFINITY, f32::max);
    if n < 0.0 {
        o = o.map(|v| l + (v - l) * l / (l - n).max(0.0001));
    }
    if x > 1.0 {
        o = o.map(|v| l + (v - l) * (1.0 - l) / (x - l).max(0.0001));
    }
    o.map(|v| v.clamp(0.0, 1.0))
}
fn hsl(c: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = c;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 0.000001 {
        return [0.0, 0.0, l];
    }
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [h / 6.0, s, l]
}
fn rgb([h, s, l]: [f32; 3]) -> [f32; 3] {
    if s < 0.000001 {
        return [l; 3];
    }
    let q = if l >= 0.5 { l + s - l * s } else { l * (1.0 + s) };
    let p = 2.0 * l - q;
    let hue = |t: f32| {
        let t = t.rem_euclid(1.0);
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
    [hue(h + 1.0 / 3.0), hue(h), hue(h - 1.0 / 3.0)]
}

/// C3 stores a weighted HSL saturation moment independently of coverage.
pub(crate) fn saturation(rgb: [f32; 3]) -> f32 {
    hsl(rgb.map(|v| v.clamp(0.0, 1.0)))[1]
}
pub(crate) fn preserve_saturation(output: [f32; 3], recorded: f32, strength: f32) -> [f32; 3] {
    let mut value = hsl(output.map(|v| v.clamp(0.0, 1.0)));
    let t = strength.clamp(0.0, 1.0) * smooth(0.0001, 0.02, recorded);
    value[1] += (recorded.clamp(0.0, 1.0) - value[1]) * t;
    rgb(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ColorAttributes;

    fn attrs(blend: AttributeMode, blend_strength: f32, color: AttributeMode, color_strength: f32) -> ColorAttributes {
        ColorAttributes { enabled: true, blend, blend_strength, color, color_strength }
    }

    /// Straight Normal source-over result for an opaque backdrop and opaque brush (alpha 1).
    fn normal_over(dst: [f32; 4], src: [f32; 4], cov: f32) -> [f32; 4] {
        std::array::from_fn(|i| if i < 3 { dst[i] + (src[i] - dst[i]) * cov } else { 1.0 })
    }

    /// Reference W3C source-over composite with a blend function, for opaque-brush assertions.
    fn w3c(mode: AttributeMode, dst: [f32; 4], src: [f32; 4], as_: f32) -> [f32; 4] {
        let ab = dst[3];
        let ao = as_ + ab * (1.0 - as_);
        let b = mode.blend([dst[0], dst[1], dst[2]], [src[0], src[1], src[2]]);
        let mut out = [0.0; 4];
        for i in 0..3 {
            out[i] = ((1.0 - as_) * ab * dst[i] + (1.0 - ab) * as_ * src[i] + as_ * ab * b[i]) / ao;
        }
        out[3] = ao;
        out
    }

    #[test]
    fn color_attributes_use_same_destination_and_preserve_alpha() {
        let a = attrs(AttributeMode::Multiply, 0.4, AttributeMode::Screen, 0.6);
        let d = [0.2, 0.4, 0.8, 0.7];
        let s = [0.9, 0.3, 0.1, 1.0];
        let normal = [0.55, 0.35, 0.45, 0.85];
        let out = a.composite(normal, d, s, 0.5);
        // Both attributes read the same destination / brush pair through the W3C composite:
        // Multiply full = [0.31529, 0.26706, 0.38000]; Screen full = [0.62000, 0.45647, 0.68471].
        // Main then secondary: 0.55 -> 0.45612 -> 0.55445, etc.
        for (got, want) in out[..3].iter().zip([0.55445, 0.40061, 0.57962]) {
            assert!((got - want).abs() < 1e-4, "{out:?}");
        }
        assert_eq!(out[3], normal[3]);
    }

    #[test]
    fn transparent_destination_keeps_every_attribute_at_the_normal_result() {
        let dst = [0.0, 0.0, 0.0, 0.0];
        let src = [0.9, 0.3, 0.1, 1.0];
        let normal = [src[0], src[1], src[2], 0.5];
        for mode in AttributeMode::ALL {
            for (blend, color) in [(mode, AttributeMode::Off), (AttributeMode::Off, mode)] {
                let out = attrs(blend, 1.0, color, 1.0).composite(normal, dst, src, 0.5);
                for i in 0..4 {
                    assert!((out[i] - normal[i]).abs() < 1e-6, "{mode:?}: {out:?} != {normal:?}");
                }
            }
        }
        // Multiply on a new layer used to paint pure black (straight rgb 0 with alpha 0.5).
        let out = attrs(AttributeMode::Multiply, 1.0, AttributeMode::Off, 0.0).composite(normal, dst, src, 0.5);
        assert!(out[0] > 0.8 && out[3] > 0.4, "Multiply on a transparent layer: {out:?}");
    }

    #[test]
    fn semi_transparent_destination_follows_w3c_without_an_alpha_gate() {
        let src = [0.9, 0.3, 0.1, 1.0];
        for mode in AttributeMode::ALL {
            if mode == AttributeMode::Off {
                continue;
            }
            let a = attrs(mode, 1.0, AttributeMode::Off, 0.0);
            let mut at_gate: Option<([f32; 4], [f32; 4])> = None;
            for ab in [0.0, 1.0 / 255.0, 0.004, 0.01, 0.25, 0.5, 1.0] {
                let dst = [0.2, 0.4, 0.8, ab];
                let as_ = 0.5;
                let normal = [0.55, 0.35, 0.45, as_ + ab * (1.0 - as_)];
                let out = a.composite(normal, dst, src, as_);
                let want = w3c(mode, dst, src, as_);
                for i in 0..3 {
                    assert!((out[i] - want[i]).abs() < 1e-5, "{mode:?} ab {ab}: {out:?} != {want:?}");
                }
                if ab == 1.0 / 255.0 {
                    at_gate = Some((out, want));
                } else if ab == 0.004 {
                    // No threshold jump at the old 1/255 backdrop gate: the result moves with
                    // the W3C formula across it.
                    let (gate_out, gate_want) = at_gate.unwrap();
                    for i in 0..3 {
                        let step = (out[i] - gate_out[i]).abs();
                        let bound = (want[i] - gate_want[i]).abs() + 0.01;
                        assert!(step <= bound, "{mode:?} jump at ab {ab}: {gate_out:?} -> {out:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn attribute_strength_is_linear_between_normal_and_full() {
        let dst = [0.90, 0.75, 0.60, 1.0];
        let src = [0.72, 0.68, 0.86, 1.0];
        let cov = 0.8;
        let normal = normal_over(dst, src, cov);
        for mode in [AttributeMode::Overlay, AttributeMode::Screen, AttributeMode::Multiply, AttributeMode::Hue] {
            let full = w3c(mode, dst, src, cov);
            for strength in [0.0, 0.25, 0.5, 1.0] {
                let out = attrs(mode, strength, AttributeMode::Off, 0.0).composite(normal, dst, src, cov);
                for i in 0..3 {
                    let want = normal[i] + (full[i] - normal[i]) * strength;
                    assert!((out[i] - want).abs() < 1e-5, "{mode:?} s={strength} ch{i}: {out:?} != {want:?}");
                }
            }
            let off = attrs(mode, 0.0, AttributeMode::Off, 0.0).composite(normal, dst, src, cov);
            assert_eq!(off, normal, "{mode:?} strength 0 must be the normal result");
        }
    }

    #[test]
    fn brighten_attributes_have_no_floor_at_partial_strength() {
        let dst = [0.6, 0.6, 0.6, 1.0];
        let src = [0.3, 0.3, 0.3, 1.0];
        // Normal = 0.30, full Screen = 0.72; half strength must be 0.51, not floored to dst 0.6.
        let normal = normal_over(dst, src, 1.0);
        let full = w3c(AttributeMode::Screen, dst, src, 1.0);
        assert!((full[0] - 0.72).abs() < 1e-5);
        let out = attrs(AttributeMode::Screen, 0.5, AttributeMode::Off, 0.0).composite(normal, dst, src, 1.0);
        assert!((out[0] - 0.51).abs() < 1e-5, "{out:?}");
        // At unit strength the brighten modes stay >= dst across coverage, by the blend formula itself.
        for mode in [AttributeMode::Lighten, AttributeMode::Screen, AttributeMode::ColorDodge, AttributeMode::LinearDodge]
            .into_iter()
            .filter(|m| mode_is_brighten(*m))
        {
            for cov in [0.05, 0.3, 0.6, 1.0] {
                let n = normal_over(dst, src, cov);
                let out = attrs(mode, 1.0, AttributeMode::Off, 0.0).composite(n, dst, src, cov);
                for i in 0..3 {
                    assert!(out[i] >= dst[i] - 1e-6, "{mode:?} cov {cov}: {out:?} < {dst:?}");
                }
            }
        }
        let mult = attrs(AttributeMode::Multiply, 1.0, AttributeMode::Off, 0.0).composite(normal_over(dst, src, 1.0), dst, src, 1.0);
        assert!(mult[0] < dst[0], "{mult:?}");
    }

    fn mode_is_brighten(m: AttributeMode) -> bool {
        matches!(m, AttributeMode::Lighten | AttributeMode::Screen | AttributeMode::ColorDodge | AttributeMode::LinearDodge)
    }

    #[test]
    fn overlay_soft_edge_has_no_per_channel_max_plateau() {
        let dst = [0.90, 0.75, 0.60, 1.0];
        let src = [0.72, 0.68, 0.86, 1.0];
        let a = attrs(AttributeMode::Overlay, 1.0, AttributeMode::Off, 0.0);
        for (cov, want) in [
            (0.30, [0.913, 0.777, 0.686]),
            (0.74, [0.933, 0.817, 0.813]),
            (1.00, [0.944, 0.840, 0.888]),
        ] {
            let n = normal_over(dst, src, cov);
            let out = a.composite(n, dst, src, cov);
            for i in 0..3 {
                assert!((out[i] - want[i]).abs() < 1e-3, "cov {cov} ch{i}: {out:?} != {want:?}");
            }
        }
        // The old [low, high] clamp produced (0.900, 0.750, 0.792) at cov 0.74.
        let n74 = normal_over(dst, src, 0.74);
        let out74 = a.composite(n74, dst, src, 0.74);
        assert!((out74[0] - 0.900).abs() > 0.02 && (out74[1] - 0.750).abs() > 0.04, "clamp is back: {out74:?}");
        // No step across the old smoothstep window.
        for w in [0.74, 0.75, 0.76, 0.97, 0.98, 1.0].windows(2) {
            let (c0, c1) = (w[0], w[1]);
            let o0 = a.composite(normal_over(dst, src, c0), dst, src, c0);
            let o1 = a.composite(normal_over(dst, src, c1), dst, src, c1);
            let real0 = w3c(AttributeMode::Overlay, dst, src, c0);
            let real1 = w3c(AttributeMode::Overlay, dst, src, c1);
            for i in 0..3 {
                let step = (o1[i] - o0[i]).abs();
                let bound = (real1[i] - real0[i]).abs() + 1e-4;
                assert!(step <= bound, "jump {c0}->{c1} ch{i}: {o0:?} -> {o1:?} (real {real0:?} -> {real1:?})");
            }
        }
    }

    #[test]
    fn light_tan_cream_overlay_edge_is_smooth() {
        let dst = [0.90, 0.75, 0.60, 1.0];
        let src = [0.97, 0.88, 0.78, 1.0];
        let a = attrs(AttributeMode::Overlay, 1.0, AttributeMode::Off, 0.0);
        let out = a.composite(normal_over(dst, src, 0.8), dst, src, 0.8);
        for (got, want) in out[..3].iter().zip([0.975, 0.902, 0.779]) {
            assert!((got - want).abs() < 1e-3, "{out:?}");
        }
        let out74 = a.composite(normal_over(dst, src, 0.74), dst, src, 0.74);
        assert!((out74[0] - 0.970).abs() < 1e-3 && (out74[1] - 0.891).abs() < 1e-3, "{out74:?}");
    }

    #[test]
    fn all_modes_are_finite_bounded_and_keep_normal_alpha() {
        let dst = [0.4, 0.6, 0.3, 0.6];
        let src = [0.8, 0.2, 0.7, 1.0];
        for mode in AttributeMode::ALL {
            for cov in [0.0, 0.3, 0.75, 1.0] {
                let as_ = cov;
                let normal = w3c(AttributeMode::Normal, dst, src, as_);
                for strength in [0.0, 0.5, 1.0] {
                    let out = attrs(mode, strength, AttributeMode::Off, 0.0).composite(normal, dst, src, as_);
                    assert!(out.iter().all(|v| v.is_finite()), "{mode:?} {cov} {strength}: {out:?}");
                    assert!(out[..3].iter().all(|v| (0.0..=1.0).contains(v)), "{mode:?}: {out:?}");
                    assert_eq!(out[3], normal[3], "{mode:?}");
                }
            }
        }
    }

    #[test]
    fn c3_darker_color_compares_channel_sums() {
        let red = [0.9, 0.0, 0.0];
        let green = [0.0, 0.8, 0.0];
        assert_eq!(AttributeMode::DarkerColor.blend(red, green), green);
        assert_eq!(AttributeMode::LighterColor.blend(red, green), red);
    }
}
