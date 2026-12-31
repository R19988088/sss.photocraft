//! Adjustment parameters (data only). Evaluation lives in `photocraft-compose`.

use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub input: f32,
    pub output: f32,
}

/// Whether `points` is the straight 0→0, 1→1 line (or too short to be a curve).
pub fn is_identity_curve(points: &[CurvePoint]) -> bool {
    match points {
        [a, b] => a.input == 0.0 && a.output == 0.0 && b.input == 1.0 && b.output == 1.0,
        p => p.len() < 2,
    }
}

/// The dot of a [`Adjustment::Halftone`] screen: Photoshop's Bitmap › Halftone Screen set
/// (Round, Diamond, Ellipse, Line, Square, Cross) plus the screen shapes the reference app's
/// comic screentone offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HalftoneShape {
    /// A round dot growing from the cell's centre.
    #[default]
    Round,
    /// A diamond (a square screen at 45° to its own grid).
    Diamond,
    /// An ellipse, wider than tall.
    Ellipse,
    /// A square dot filling its cell.
    Square,
    /// A cross of two bars.
    Cross,
    /// One bar across the cell: a line screen.
    Line,
}

/// How [`Adjustment::LineArt`]'s ink meets the artwork (C3's four line-art blend modes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum LineArtBlend {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
}

impl LineArtBlend {
    pub fn label(self) -> &'static str {
        match self {
            LineArtBlend::Normal => "Normal",
            LineArtBlend::Multiply => "Multiply",
            LineArtBlend::Screen => "Screen",
            LineArtBlend::Overlay => "Overlay",
        }
    }

    /// C3's index order (`blendMode` 0..3 in its shader).
    pub fn from_index(index: i64) -> Self {
        match index {
            1 => LineArtBlend::Multiply,
            2 => LineArtBlend::Screen,
            3 => LineArtBlend::Overlay,
            _ => LineArtBlend::Normal,
        }
    }

    pub fn index(self) -> i64 {
        match self {
            LineArtBlend::Normal => 0,
            LineArtBlend::Multiply => 1,
            LineArtBlend::Screen => 2,
            LineArtBlend::Overlay => 3,
        }
    }
}

impl HalftoneShape {
    /// The shape's index in the shader's parameter record (declaration order).
    pub fn index(self) -> u32 {
        match self {
            HalftoneShape::Round => 0,
            HalftoneShape::Diamond => 1,
            HalftoneShape::Ellipse => 2,
            HalftoneShape::Square => 3,
            HalftoneShape::Cross => 4,
            HalftoneShape::Line => 5,
        }
    }

    /// Every shape, in index order.
    pub const ALL: [HalftoneShape; 6] =
        [HalftoneShape::Round, HalftoneShape::Diamond, HalftoneShape::Ellipse, HalftoneShape::Square, HalftoneShape::Cross, HalftoneShape::Line];
}

/// A 3D LUT file format (Photoshop's `LUTFormat`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LutFormat {
    #[serde(rename = "cube")]
    Cube,
    #[serde(rename = "3dl")]
    ThreeDl,
    #[serde(rename = "look")]
    Look,
}

/// A Color Lookup's LUT file as loaded: its format and bytes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LutSource {
    pub format: LutFormat,
    pub bytes: Arc<Vec<u8>>,
}

/// Entries in a pencil-drawn Curves map (one per 8-bit level, as in PSD `curv` maps).
pub const CURVE_MAP_LEN: usize = 256;

/// A pencil-mode curve from its map: `outputs[k]` (0..=1) is the output at input `k / 255`.
/// Missing entries repeat the last one; extra entries are ignored.
pub fn curve_map(outputs: &[f32]) -> Vec<CurvePoint> {
    let last = (CURVE_MAP_LEN - 1) as f32;
    let mut prev = 0.0;
    (0..CURVE_MAP_LEN)
        .map(|k| {
            let out = outputs.get(k).copied().filter(|v| v.is_finite()).map_or(prev, |v| v.clamp(0.0, 1.0));
            prev = out;
            CurvePoint { input: k as f32 / last, output: out }
        })
        .collect()
}

/// The [`CURVE_MAP_LEN`] outputs (0..=1) of `points` read as a pencil-mode curve: straight
/// segments between the points, constant outside the first/last (identity without two points).
pub fn curve_map_outputs(points: &[CurvePoint]) -> Vec<f32> {
    let mut pts: Vec<(f32, f32)> = points.iter().filter(|p| p.input.is_finite() && p.output.is_finite()).map(|p| (p.input, p.output)).collect();
    pts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let last = (CURVE_MAP_LEN - 1) as f32;
    (0..CURVE_MAP_LEN)
        .map(|k| {
            let x = k as f32 / last;
            let y = match (pts.first(), pts.last()) {
                (Some(a), Some(b)) if pts.len() >= 2 => {
                    if x <= a.0 {
                        a.1
                    } else if x >= b.0 {
                        b.1
                    } else {
                        let i = pts.partition_point(|p| p.0 < x);
                        match (pts.get(i.wrapping_sub(1)), pts.get(i)) {
                            (Some(p0), Some(p1)) if p1.0 > p0.0 => p0.1 + (p1.1 - p0.1) * (x - p0.0) / (p1.0 - p0.0),
                            (_, Some(p1)) => p1.1,
                            _ => b.1,
                        }
                    }
                }
                _ => x,
            };
            y.clamp(0.0, 1.0)
        })
        .collect()
}

/// Number of values in the table of a `size`³ Color Lookup (`size³ × 3`). `None` for a size
/// below 2 or one whose table length overflows: a stored document's size is untrusted.
pub fn lut3d_len(size: u32) -> Option<usize> {
    if size < 2 {
        return None;
    }
    usize::try_from(size).ok()?.checked_pow(3)?.checked_mul(3)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LevelsChannel {
    pub in_black: f32,
    pub in_white: f32,
    pub gamma: f32,
    pub out_black: f32,
    pub out_white: f32,
}

impl Default for LevelsChannel {
    fn default() -> Self {
        Self { in_black: 0.0, in_white: 1.0, gamma: 1.0, out_black: 0.0, out_white: 1.0 }
    }
}

/// Which document channels the per-channel records of Levels and Curves address. Compositing
/// happens in display RGB; `Cmyk` and `Lab` records are applied to the pixel converted into that
/// space (the same conversions the document's surfaces use), so ink and Lab channel edits behave
/// like Photoshop's in CMYK and Lab documents. Grayscale documents use `Rgb` with the master record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToneSpace {
    /// `per_channel` = red, green, blue.
    #[default]
    Rgb,
    /// `per_channel` = cyan, magenta, yellow plus `black`; values are channel brightness
    /// (1 - ink), and the master record applies to all four inks.
    Cmyk,
    /// `per_channel` = lightness, a, b (stored 0..=1 like Lab surfaces); there is no composite
    /// record in Lab, so the master is ignored.
    Lab,
}

/// One of Hue/Saturation's six colour ranges (reds, yellows, greens, cyans, blues, magentas).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HueRange {
    /// Hue shift in degrees (-180..=180).
    pub hue: f32,
    /// Saturation change in percent (-100..=100).
    pub saturation: f32,
    /// Lightness change in percent (-100..=100).
    pub lightness: f32,
    /// Hue degrees where the range starts fading in, is fully on, starts fading out and ends
    /// (Photoshop's four range sliders). May wrap past 0/360.
    pub bounds: [f32; 4],
}

impl HueRange {
    /// The neutral range `i` (0 = reds … 5 = magentas) with Photoshop's default extent: fully on
    /// for 30° around its centre, fading over 30° each side.
    pub fn neutral(i: usize) -> Self {
        let c = 60.0 * i as f32;
        Self { hue: 0.0, saturation: 0.0, lightness: 0.0, bounds: [c - 45.0, c - 15.0, c + 15.0, c + 45.0] }
    }

    pub fn defaults() -> [HueRange; 6] {
        std::array::from_fn(Self::neutral)
    }

    /// The canonical form of four range sliders: increasing, within one turn, centre in
    /// -30..330 (so the default reds are -45, -15, 15, 45 whichever way they were written).
    pub fn canonical_bounds(b: [f32; 4]) -> [f32; 4] {
        if b.iter().any(|v| !v.is_finite()) {
            return [-45.0, -15.0, 15.0, 45.0];
        }
        let mut out = [b[0]; 4];
        for k in 1..4 {
            out[k] = (out[k - 1] + (b[k] - out[k - 1]).rem_euclid(360.0)).min(out[0] + 359.0);
        }
        let centre = (out[1] + out[2]) / 2.0;
        let shift = (centre + 30.0).rem_euclid(360.0) - 30.0 - centre;
        out.map(|v| v + shift)
    }

    pub fn is_neutral(&self) -> bool {
        self.hue == 0.0 && self.saturation == 0.0 && self.lightness == 0.0
    }

    /// How much a pixel of hue `deg` (degrees) belongs to this range, 0..=1.
    pub fn weight(&self, deg: f32) -> f32 {
        let [a, b, c, d] = self.bounds;
        // Measure from the range's start so wrap-around ranges (reds) work.
        let rel = |x: f32| if x.is_finite() { (x - a).rem_euclid(360.0) } else { 0.0 };
        let b = rel(b);
        let c = rel(c).max(b);
        let d = rel(d).max(c);
        let h = rel(deg);
        if h <= b {
            if b <= 0.0 { 1.0 } else { h / b }
        } else if h <= c {
            1.0
        } else if h <= d {
            if d <= c { 1.0 } else { (d - h) / (d - c) }
        } else {
            0.0
        }
    }
}

fn default_hue_ranges() -> [HueRange; 6] {
    HueRange::defaults()
}

/// Photoshop adjustment layers (Layer → New Adjustment Layer).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Adjustment {
    BrightnessContrast {
        brightness: f32,
        contrast: f32,
        legacy: bool,
    },
    /// R, G, B (or the channels `space` names) first, then the master (composite) record.
    /// In CMYK this also applies to `black`; in Lab the master is ignored.
    Levels {
        master: LevelsChannel,
        per_channel: [LevelsChannel; 3],
        #[serde(default)]
        space: ToneSpace,
        /// The black ink channel when `space` is [`ToneSpace::Cmyk`].
        #[serde(default)]
        black: LevelsChannel,
    },
    /// R, G, B curves (or the channels `space` names) first, then the master (composite) curve.
    /// In CMYK this also applies to `black`; in Lab the master is ignored.
    Curves {
        master: Vec<CurvePoint>,
        per_channel: [Vec<CurvePoint>; 3],
        #[serde(default)]
        space: ToneSpace,
        /// The black ink curve when `space` is [`ToneSpace::Cmyk`] (empty = identity).
        #[serde(default)]
        black: Vec<CurvePoint>,
        /// Drawn with the pencil (Photoshop's "Draw to modify the curve", PSD `curv` map form):
        /// every curve is a [`CURVE_MAP_LEN`]-entry map (see [`curve_map`]) evaluated
        /// piecewise-linearly instead of a spline through its points.
        #[serde(default)]
        pencil: bool,
    },
    Exposure {
        exposure: f32,
        offset: f32,
        gamma: f32,
    },
    Vibrance {
        vibrance: f32,
        saturation: f32,
    },
    /// Master hue / saturation / lightness (or the Colorize colour) plus six hue ranges.
    HueSaturation {
        hue: f32,
        saturation: f32,
        lightness: f32,
        colorize: bool,
        #[serde(default = "default_hue_ranges")]
        ranges: [HueRange; 6],
    },
    ColorBalance {
        shadows: [f32; 3],
        midtones: [f32; 3],
        highlights: [f32; 3],
        preserve_luminosity: bool,
    },
    BlackWhite {
        weights: [f32; 6],
        tint: Option<[f32; 3]>,
    },
    PhotoFilter {
        color: [f32; 3],
        density: f32,
        preserve_luminosity: bool,
    },
    ChannelMixer {
        matrix: [[f32; 4]; 3],
        monochrome: bool,
    },
    /// A 3D LUT: `size`³ RGB triplets, red varying fastest (`((b·size + g)·size + r)·3`), in 0..=1.
    /// `lut` is None for a lookup Photoshop stores as an ICC profile (identity here).
    ColorLookup {
        name: String,
        lut: Option<Arc<Vec<f32>>>,
        size: u32,
        /// Tetrahedral instead of trilinear interpolation.
        #[serde(default)]
        tetrahedral: bool,
        /// Ordered dither of ±½ an 8-bit step to hide banding (Photoshop's "Dither").
        #[serde(default)]
        dither: bool,
        /// The LUT file `lut` was read from, embedded unchanged on PSD save as Photoshop does.
        /// None for a table made in PhotoCraft (a built-in look); a save also ignores it when
        /// it no longer parses to `lut`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<LutSource>,
    },
    Invert,
    Posterize {
        levels: u32,
    },
    Threshold {
        level: f32,
    },
    GradientMap {
        stops: Vec<(f32, [f32; 3])>,
        reverse: bool,
        /// Ordered dither of ±½ an 8-bit step to hide banding.
        #[serde(default)]
        dither: bool,
    },
    /// Per range (reds, yellows, greens, cyans, blues, magentas, whites, neutrals, blacks) the
    /// cyan, magenta, yellow and black change in percent (-100..=100), as in Photoshop.
    SelectiveColor {
        relative: bool,
        adjustments: [[f32; 4]; 9],
    },
    /// A dot screen (网点 / comic screentone) that turns the tones below into printable halftone
    /// dots. Photoshopped as an artistic pass on the composite: every pixel picks its dot from the
    /// tone at its own document position, so the effect is analytic — one screen per channel, no
    /// neighbourhood read, no extra pass (`photocraft-compose::adjust::halftone` and the shader's
    /// `halftone` case evaluate the same formula).
    Halftone {
        /// Screen period in pixels: the distance between neighbouring dot centres (1..=200).
        size: f32,
        /// Screen angle in degrees (the cell grid is rotated about the canvas origin).
        angle: f32,
        /// Dot gain in percent: 50 prints the tone as it is, above fatten the dots, below thin them.
        density: f32,
        /// Tone contrast about mid-grey in percent (-100..=100).
        contrast: f32,
        /// Tone brightness in percent (-100..=100); negative darkens the dots.
        brightness: f32,
        /// Per-cell wobble of the dot centres in percent of half a cell (0..=100): a hand-drawn
        /// screen instead of a mechanically regular one.
        jitter: f32,
        shape: HalftoneShape,
        /// One screen on the grey tone (black dots on white), or one per channel at its own angle.
        color: bool,
        /// Leave near-white pixels untouched, so paper stays paper.
        preserve_white: bool,
        /// White tolerance in percent of the tone range (0..=100): tones this close to white
        /// print as bare paper, so highlights carry no stray dots.
        #[serde(default)]
        white: f32,
        /// Black tolerance in percent of the tone range (0..=100): tones this close to black
        /// print as one solid dot.
        #[serde(default)]
        black: f32,
    },
    /// A CMYK screen print (C3's `cmykScreenPrint`): the tone is split into cyan, magenta,
    /// yellow and black ink and each ink is printed as its own dot screen at its own angle, so
    /// the result looks like four-colour print. PSD has no such layer.
    CmykScreenPrint {
        /// Dot size in pixels: the screen cell's side (2..=96), as C3's `cmykDotSize`.
        dot_size: f32,
        /// Base screen angle in degrees; the inks sit at +15° (cyan), +75° (magenta), 0°
        /// (yellow) and +45° (black) from it, as in C3.
        angle: f32,
        /// Cyan ink strength in percent (-100..=100): negative thins the ink, positive prints it
        /// solid.
        cyan: f32,
        /// Magenta ink strength in percent (-100..=100).
        magenta: f32,
        /// Yellow ink strength in percent (-100..=100).
        yellow: f32,
        /// Black ink strength in percent (-100..=100).
        black: f32,
    },
    /// C3's line art (`lineArt`, 线条强化): ink lines grown along the edges of what is below, with
    /// the thickness, sharpness, zone opacities and blend of C3's own pass. PSD has no such
    /// layer.
    LineArt {
        /// Line intensity in percent (0..=300): 100 is C3's default.
        intensity: f32,
        /// Edge cutoff in percent (0..=100): higher keeps only the harder edges.
        sharpness: f32,
        /// Reach of the edge search in pixels (0.1..=30): the line's thickness. C3's default is
        /// 13 and its ring caps the read at 10 px, so thicker lines soften rather than widen.
        thickness: f32,
        /// Opacity in the shadow zone in percent (0..=100).
        shadows: f32,
        /// Opacity in the midtone zone in percent (0..=100).
        midtones: f32,
        /// Opacity in the highlight zone in percent (0..=100).
        highlights: f32,
        /// Ink colour (linear RGB 0..=1).
        color: [f32; 3],
        /// How the ink meets the artwork below: C3's normal / multiply / screen / overlay.
        #[serde(default)]
        blend: LineArtBlend,
    },
    /// C3's 色散 (`chromaticAberration`): the red and blue channels ride apart along one axis,
    /// pushed further by hard edges and by the canvas rim, with an optional directional blur that
    /// bites hardest in the highlights. C3 evaluates `webApplyChromaticAberration`; this build
    /// evaluates the same formula in `photocraft_compose::adjust::chromatic_aberration` and in the
    /// shader's own case. PSD has no such layer.
    ChromaticAberration {
        /// Offset strength in percent (0..=100): the base offset is 12 × strength/100 pixels.
        strength: f32,
        /// Edge emphasis in percent (0..=100): harder edges push the offset further apart.
        edge_sharpen: f32,
        /// Direction of the split in degrees (C3's `angle`).
        angle: f32,
        /// Corner boost (0..=500): the canvas rim reaches up to 5.25× the base offset.
        corner_boost: f32,
        /// Directional blur in percent (0..=100), stronger in the highlights.
        dynamic_blur: f32,
    },
    /// 细节 (`details`): luma-only sharpening, clarity, dehaze, structure, a centre mask and
    /// 浮雕 (emboss). Evaluated colour-preservingly in `photocraft_compose::adjust::details` and
    /// the GPU shader (normalised blurs on luma, single-gain RGB reconstruction). PSD has no such
    /// layer.
    Details {
        /// Edge sharpening on luma in percent (-100..=100).
        sharpness: f32,
        /// Local contrast in percent (-100..=100). C3's new-layer default is 15.
        clarity: f32,
        /// Haze removal in percent (-100..=100).
        dehaze: f32,
        /// Larger-scale local contrast in percent (-100..=100). C3's new-layer default is 10.
        structure: f32,
        /// Centre-weighted clarity in percent (-100..=100).
        center: f32,
        /// 浮雕: height-normal lighting lit from the top (light shining down) in percent (-100..=100). 0 = none.
        #[serde(default)]
        emboss: f32,
    },
    /// A PSD adjustment we can't evaluate yet; preserved raw for round-trip, shared between
    /// document snapshots (#4535).
    Unsupported {
        psd_key: String,
        raw: std::sync::Arc<[u8]>,
    },
}

impl Adjustment {
    pub fn label(&self) -> &str {
        match self {
            Adjustment::BrightnessContrast { .. } => "Brightness/Contrast",
            Adjustment::Levels { .. } => "Levels",
            Adjustment::Curves { .. } => "Curves",
            Adjustment::Exposure { .. } => "Exposure",
            Adjustment::Vibrance { .. } => "Vibrance",
            Adjustment::HueSaturation { .. } => "Hue/Saturation",
            Adjustment::ColorBalance { .. } => "Color Balance",
            Adjustment::BlackWhite { .. } => "Black & White",
            Adjustment::PhotoFilter { .. } => "Photo Filter",
            Adjustment::ChannelMixer { .. } => "Channel Mixer",
            Adjustment::ColorLookup { .. } => "Color Lookup",
            Adjustment::Invert => "Invert",
            Adjustment::Posterize { .. } => "Posterize",
            Adjustment::Threshold { .. } => "Threshold",
            Adjustment::GradientMap { .. } => "Gradient Map",
            Adjustment::SelectiveColor { .. } => "Selective Color",
            Adjustment::Halftone { .. } => "网点",
            Adjustment::CmykScreenPrint { .. } => "CMYK",
            Adjustment::LineArt { .. } => "线条强化",
            Adjustment::ChromaticAberration { .. } => "色散",
            Adjustment::Details { .. } => "细节",
            Adjustment::Unsupported { .. } => "Adjustment",
        }
    }

    pub fn default_hue_saturation() -> Self {
        Adjustment::HueSaturation { hue: 0.0, saturation: 0.0, lightness: 0.0, colorize: false, ranges: HueRange::defaults() }
    }

    pub fn identity_curves() -> Self {
        let line = || vec![CurvePoint { input: 0.0, output: 0.0 }, CurvePoint { input: 1.0, output: 1.0 }];
        Adjustment::Curves { master: line(), per_channel: [line(), line(), line()], space: ToneSpace::Rgb, black: Vec::new(), pencil: false }
    }

    pub fn identity_levels() -> Self {
        Adjustment::Levels { master: LevelsChannel::default(), per_channel: Default::default(), space: ToneSpace::Rgb, black: LevelsChannel::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hue_range_weights() {
        let reds = HueRange::neutral(0);
        assert_eq!(reds.weight(0.0), 1.0);
        assert_eq!(reds.weight(350.0), 1.0);
        assert!((reds.weight(30.0) - 0.5).abs() < 1e-5);
        assert!((reds.weight(330.0) - 0.5).abs() < 1e-5);
        assert_eq!(reds.weight(60.0), 0.0);
        assert_eq!(reds.weight(180.0), 0.0);
        let blues = HueRange::neutral(4);
        assert_eq!(blues.weight(240.0), 1.0);
        assert_eq!(blues.weight(120.0), 0.0);
        // Degenerate bounds never divide by zero.
        let odd = HueRange { bounds: [10.0, 10.0, 10.0, 10.0], ..HueRange::neutral(0) };
        assert!(odd.weight(10.0).is_finite() && odd.weight(200.0).is_finite());
        let nan = HueRange { bounds: [f32::NAN; 4], ..HueRange::neutral(0) };
        assert!(nan.weight(10.0).is_finite());
    }

    #[test]
    fn old_files_get_neutral_new_fields() {
        let a: Adjustment = serde_json::from_str(r#"{"HueSaturation":{"hue":1.0,"saturation":2.0,"lightness":3.0,"colorize":false}}"#).unwrap();
        assert!(matches!(a, Adjustment::HueSaturation { ranges, .. } if ranges == HueRange::defaults()));
        let c: Adjustment = serde_json::from_str(r#"{"Curves":{"master":[],"per_channel":[[],[],[]]}}"#).unwrap();
        assert!(matches!(c, Adjustment::Curves { space: ToneSpace::Rgb, pencil: false, .. }));
        let g: Adjustment = serde_json::from_str(r#"{"GradientMap":{"stops":[],"reverse":true}}"#).unwrap();
        assert!(matches!(g, Adjustment::GradientMap { dither: false, .. }));
    }

    #[test]
    fn lut3d_len_rejects_tiny_and_overflowing_sizes() {
        assert_eq!(lut3d_len(0), None);
        assert_eq!(lut3d_len(1), None);
        assert_eq!(lut3d_len(2), Some(24));
        assert_eq!(lut3d_len(33), Some(33 * 33 * 33 * 3));
        assert_eq!(lut3d_len(1 << 22), None, "(2²²)³ overflows a 64-bit length");
        assert_eq!(lut3d_len(u32::MAX), None);
    }
}
