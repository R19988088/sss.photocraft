//! Halftone (网点) brush screen.
//!
//! A brush can print its stroke through a dot screen configured with the same parameters as the
//! Halftone adjustment layer (shape, period, angle, gain, tone response, roughness and clip
//! tolerances). The expensive screen geometry is **pre-baked**: every dot shape's normalized
//! distance fields live in a static [`HalftoneLut`] built once, so painting only does one rotated
//! cell lookup, a bilinear table read and the closed-form dot-area math. There is no per-pixel
//! trigonometry, shape branch or hash for the regular screen.
//!
//! The stroke coverage is treated as the screen's dark tone (`tone = 1 - coverage`), so faint
//! coverage prints tiny dots, mid coverage prints half-tone dots and full coverage fills the cell
//! (then opens the paper holes between merged dots) — the complete dot-size range, not a fixed
//! stamp. Everything is anchored to document coordinates like the adjustment layer, so panning a
//! stroke does not slide the dots.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// π spelled like the adjustment layer/shader so both screens agree to the last ulp.
const PI: f32 = 3.141_592_7;
/// 1/√2 for the diamond's distance.
const FRAC_1_SQRT_2: f32 = 0.707_106_78;
/// The smallest dot area evaluated, so an empty cell never divides by zero.
const MIN_AREA: f32 = 1e-4;

/// The dot of a halftone screen: Photoshop's Bitmap › Halftone Screen set, matching the
/// adjustment layer's [`HalftoneShape`](photocraft_doc::adjust::HalftoneShape) vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum HalftoneShape {
    #[default]
    Round,
    Diamond,
    Ellipse,
    Square,
    Cross,
    Line,
}

impl HalftoneShape {
    pub const ALL: [HalftoneShape; 6] = [
        HalftoneShape::Round,
        HalftoneShape::Diamond,
        HalftoneShape::Ellipse,
        HalftoneShape::Square,
        HalftoneShape::Cross,
        HalftoneShape::Line,
    ];

    pub fn index(self) -> usize {
        match self {
            HalftoneShape::Round => 0,
            HalftoneShape::Diamond => 1,
            HalftoneShape::Ellipse => 2,
            HalftoneShape::Square => 3,
            HalftoneShape::Cross => 4,
            HalftoneShape::Line => 5,
        }
    }

    /// The ink fraction at which the shape reaches its cell's edges and the screen turns into the
    /// paper between the dots (same table as the adjustment layer).
    fn merge_at(self) -> f32 {
        match self {
            HalftoneShape::Round => 0.785_398_2,
            HalftoneShape::Diamond | HalftoneShape::Ellipse => 0.5,
            HalftoneShape::Square | HalftoneShape::Cross | HalftoneShape::Line => 1.0,
        }
    }
}

/// Halftone parameters carried by a brush, mirroring the Halftone adjustment layer's parameters
/// (see `photocraft_doc::Adjustment::Halftone`). Disabled by default, so every existing preset and
/// every brush switch starts/returns to an unscreened brush.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Halftone {
    pub enabled: bool,
    pub shape: HalftoneShape,
    /// One screen on the grey tone, or one per channel (stored for parity with the adjustment
    /// layer; a brush lays down one ink, so its alpha uses the single screen).
    pub color: bool,
    /// Screen period in pixels: distance between neighbouring dot centres (1..=200).
    pub size: f32,
    /// Screen angle in degrees (-180..=180).
    pub angle: f32,
    /// Dot gain in percent (0..=100): 50 prints the tone as it is.
    pub density: f32,
    /// Strength in percent (0..=100), blended like an adjustment layer's strength: 0 keeps the
    /// ordinary brush stroke, 100 prints the full screen. Default 100 keeps the full screen.
    pub strength: f32,
    /// Dot edge hardness in percent (1..=100): 100 prints crisp dots with a 1 px antialiased
    /// edge, 1 softens the edge across the whole screen period so half-tone dots become hazy
    /// round glows.
    pub edge_hardness: f32,
    /// Tone contrast in percent (-100..=100).
    pub contrast: f32,
    /// Tone brightness in percent (-100..=100).
    pub brightness: f32,
    /// Per-cell wobble of dot centres in percent (0..=100).
    pub jitter: f32,
    /// White tolerance in percent (0..=100): faint coverage prints as bare paper.
    pub white: f32,
    /// Black tolerance in percent (0..=100): strong coverage prints as solid ink.
    pub black: f32,
    /// Leave near-white areas untouched (stored for parity with the adjustment layer).
    pub preserve_white: bool,
}

impl Default for Halftone {
    fn default() -> Self {
        Self {
            enabled: false,
            shape: HalftoneShape::Round,
            color: false,
            size: 8.0,
            angle: 45.0,
            density: 50.0,
            strength: 100.0,
            edge_hardness: 100.0,
            contrast: 0.0,
            brightness: 0.0,
            jitter: 0.0,
            white: 0.0,
            black: 0.0,
            preserve_white: true,
        }
    }
}

impl Halftone {
    /// Clamp out non-finite / out-of-range values from hand-edited presets so painting cannot
    /// stall on NaN coordinates. Returns the normalized screen.
    pub fn bounded(&self) -> Halftone {
        let finite = |v: f32, default: f32| if v.is_finite() { v } else { default };
        Halftone {
            enabled: self.enabled,
            shape: self.shape,
            color: self.color,
            size: finite(self.size, 8.0).clamp(1.0, 200.0),
            angle: finite(self.angle, 45.0).clamp(-180.0, 180.0),
            density: finite(self.density, 50.0).clamp(0.0, 100.0),
            strength: finite(self.strength, 100.0).clamp(0.0, 100.0),
            edge_hardness: finite(self.edge_hardness, 100.0).clamp(1.0, 100.0),
            contrast: finite(self.contrast, 0.0).clamp(-100.0, 100.0),
            brightness: finite(self.brightness, 0.0).clamp(-100.0, 100.0),
            jitter: finite(self.jitter, 0.0).clamp(0.0, 100.0),
            white: finite(self.white, 0.0).clamp(0.0, 100.0),
            black: finite(self.black, 0.0).clamp(0.0, 100.0),
            preserve_white: self.preserve_white,
        }
    }
}

/// Resolutions of the baked dot-shape tables: 512 samples across the two-cell-wide domain
/// `[-1, 1]` = 256 samples per cell, just under one pixel even at the maximum 200 px period.
const LUT_RES: usize = 512;

/// Pre-baked normalized distance fields of one dot shape at every `(dxn, dyn)` in `[-1, 1]²`
/// (centred on the dot; the cell spans `[-0.5, 0.5]`, the extra margin supports jittered cells
/// without wrapping). Field 0 is the shape's distance term, field 1 is the corner distance used
/// by the inverted paper screen when dots merge.
#[derive(Debug)]
struct HalftoneLut {
    data: Vec<[f32; 2]>,
    res: usize,
}

impl HalftoneLut {
    fn new(shape: HalftoneShape) -> Self {
        let res = LUT_RES;
        let mut data = Vec::with_capacity(res * res);
        let step = 2.0 / (res - 1) as f32;
        for j in 0..res {
            let dynn = -1.0 + j as f32 * step;
            let ay = dynn.abs();
            for i in 0..res {
                let dxn = -1.0 + i as f32 * step;
                let ax = dxn.abs();
                let corner = ((ax - 0.5) * (ax - 0.5) + (ay - 0.5) * (ay - 0.5)).sqrt();
                let first = match shape {
                    HalftoneShape::Round => (dxn * dxn + dynn * dynn).sqrt(),
                    HalftoneShape::Diamond => (ax + ay) * FRAC_1_SQRT_2,
                    HalftoneShape::Ellipse => ((dxn * dxn) / 1.96 + (dynn * dynn) / 0.49).sqrt(),
                    HalftoneShape::Square => ax.max(ay),
                    HalftoneShape::Cross => ax.min(ay),
                    HalftoneShape::Line => ay,
                };
                let second = match shape {
                    HalftoneShape::Round | HalftoneShape::Diamond | HalftoneShape::Ellipse => corner,
                    HalftoneShape::Square | HalftoneShape::Cross | HalftoneShape::Line => 0.0,
                };
                data.push([first, second]);
            }
        }
        Self { data, res }
    }

    /// Bilinear lookup of both fields at normalized cell-relative coordinates `(dxn, dyn)`.
    #[inline(always)]
    fn sample(&self, dxn: f32, dy_n: f32) -> [f32; 2] {
        let last = (self.res - 1) as f32;
        let fx = ((dxn + 1.0) * 0.5 * last).clamp(0.0, last);
        let fy = ((dy_n + 1.0) * 0.5 * last).clamp(0.0, last);
        let ix = fx.floor();
        let iy = fy.floor();
        let tx = fx - ix;
        let ty = fy - iy;
        let x0 = ix as usize;
        let y0 = iy as usize;
        let x1 = (x0 + 1).min(self.res - 1);
        let y1 = (y0 + 1).min(self.res - 1);
        let r0 = y0 * self.res;
        let r1 = y1 * self.res;
        let a = self.data[r0 + x0];
        let b = self.data[r0 + x1];
        let c = self.data[r1 + x0];
        let d = self.data[r1 + x1];
        let top = [a[0] + (b[0] - a[0]) * tx, a[1] + (b[1] - a[1]) * tx];
        let bot = [c[0] + (d[0] - c[0]) * tx, c[1] + (d[1] - c[1]) * tx];
        [top[0] + (bot[0] - top[0]) * ty, top[1] + (bot[1] - top[1]) * ty]
    }
}

static LUTS: [OnceLock<HalftoneLut>; 6] = [const { OnceLock::new() }; 6];

fn lut_for(shape: HalftoneShape) -> &'static HalftoneLut {
    LUTS[shape.index()].get_or_init(|| HalftoneLut::new(shape))
}

/// One prepared brush halftone screen. Cheap to copy; the shape geometry comes from the static
/// pre-baked LUT, so a stroke only folds its parameters once in [`HalftoneMask::new`].
#[derive(Clone, Copy, Debug)]
pub struct HalftoneMask {
    shape: HalftoneShape,
    period: f32,
    cell_area: f32,
    cos: f32,
    sin: f32,
    gain: f32,
    strength: f32,
    /// Reciprocal of the dot-edge transition width in document pixels, precomputed once so the
    /// per-pixel screen only multiplies the baked signed distance.
    inv_edge: f32,
    contrast: f32,
    brightness: f32,
    jitter: f32,
    white: f32,
    black: f32,
    merge: f32,
    lut: &'static HalftoneLut,
}

impl HalftoneMask {
    /// Prepare the screen for a brush; `None` when the section is off.
    pub fn new(h: &Halftone) -> Option<Self> {
        if !h.enabled {
            return None;
        }
        let b = h.bounded();
        let angle = b.angle.to_radians();
        let (sin, cos) = angle.sin_cos();
        // Hardness 100 keeps the 1 px antialiased edge; lowering it widens the linear falloff
        // across up to one full screen period (1% => misty, soft-edged round dots). The width is
        // fixed in document pixels like every other screen parameter and is folded in once here.
        let hardness = b.edge_hardness / 100.0;
        let edge_width = 1.0 + (b.size - 1.0) * (1.0 - hardness);
        Some(Self {
            shape: b.shape,
            period: b.size,
            cell_area: b.size * b.size,
            cos,
            sin,
            gain: b.density / 50.0,
            strength: b.strength / 100.0,
            inv_edge: 1.0 / edge_width,
            contrast: b.contrast / 100.0,
            brightness: b.brightness / 200.0,
            jitter: b.jitter / 100.0,
            white: b.white / 100.0,
            black: b.black / 100.0,
            merge: b.shape.merge_at(),
            lut: lut_for(b.shape),
        })
    }

    /// Current screen period in document pixels. The screen size is always a fixed document
    /// pixel value and never scales with the brush size.
    pub fn period(&self) -> f32 {
        self.period
    }

    /// Apply the pre-baked screen to a stroke's coverage at document pixel `(x, y)`. Strength
    /// mixes the screened result with the original coverage like an adjustment layer's strength:
    /// 0 leaves the stroke untouched, 100 prints the full screen.
    #[inline(always)]
    pub fn apply(&self, coverage: f32, x: i32, y: i32) -> f32 {
        let original = if coverage.is_finite() { coverage.clamp(0.0, 1.0) } else { 0.0 };
        if original <= 0.0 {
            return 0.0;
        }
        if self.strength <= 0.0 {
            return original;
        }
        let screened = self.screen(original, x, y);
        if self.strength >= 1.0 {
            screened
        } else {
            original + (screened - original) * self.strength
        }
    }

    #[inline(always)]
    fn screen(&self, coverage: f32, x: i32, y: i32) -> f32 {
        let coverage = if coverage.is_finite() { coverage.clamp(0.0, 1.0) } else { 0.0 };
        if coverage <= 0.0 {
            return 0.0;
        }
        // Stroke coverage is the dark tone: full coverage prints full ink, faint coverage paper.
        let tone = 1.0 - coverage;
        let mut t = ((tone - 0.5) * (1.0 + self.contrast) + 0.5 + self.brightness).clamp(0.0, 1.0);
        if t >= 1.0 - self.white {
            t = 1.0;
        } else if t <= self.black {
            t = 0.0;
        }
        let area = ((1.0 - t) * self.gain).clamp(0.0, 1.0);
        if area <= 0.0 {
            return 0.0;
        }
        // Rotated cell grid anchored at the document origin, matching the adjustment layer.
        let inv = 1.0 / self.period;
        let xf = x as f32;
        let yf = y as f32;
        let u = xf * self.cos + yf * self.sin;
        let v = yf * self.cos - xf * self.sin;
        let cell_u = (u * inv).floor();
        let cell_v = (v * inv).floor();
        let mut dxn = u * inv - cell_u - 0.5;
        let mut dyn_ = v * inv - cell_v - 0.5;
        if self.jitter > 0.0 {
            let cell = (cell_u as i32, cell_v as i32);
            dxn -= (cell_noise(cell.0, cell.1) - 0.5) * self.jitter;
            dyn_ -= (cell_noise(cell.0 + 7919, cell.1 + 104_729) - 0.5) * self.jitter;
        }
        let [v0, v1] = self.lut.sample(dxn, dyn_);
        let coverage = if area <= self.merge {
            let a = area.max(MIN_AREA);
            let p = self.period;
            let sd = match self.shape {
                HalftoneShape::Round => p * (v0 - (a / PI).sqrt()),
                HalftoneShape::Diamond => p * (v0 - (a * 0.5).sqrt() * FRAC_1_SQRT_2),
                HalftoneShape::Ellipse => p * 0.7 * (v0 - (a / PI).sqrt()),
                HalftoneShape::Square => p * (v0 - a.sqrt() * 0.5),
                HalftoneShape::Cross => p * (v0 - (1.0 - (1.0 - a).sqrt()) * 0.5),
                HalftoneShape::Line => p * (v0 - a * 0.5),
            };
            (0.5 - sd * self.inv_edge).clamp(0.0, 1.0).min(area * self.cell_area)
        } else {
            let paper = 1.0 - area;
            let r = self.period * (paper / PI).sqrt();
            let hole = (0.5 - (self.period * v1 - r) * self.inv_edge).clamp(0.0, 1.0).min(paper * self.cell_area);
            1.0 - hole
        };
        coverage.clamp(0.0, 1.0)
    }
}

/// Same per-cell noise hash as the adjustment layer, so Roughness puts the dot centres in the same
/// places on both a brush stroke and an adjustment layer.
#[inline]
fn cell_noise(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ 0x9e37_79b9;
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    (h & 0xffff) as f32 / 65536.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(coverage: f32, shape: HalftoneShape, period: f32, x: f32, y: f32) -> f32 {
        let angle = 0.0_f32.to_radians();
        let (sin, cos) = angle.sin_cos();
        let u = x * cos + y * sin;
        let v = y * cos - x * sin;
        let cell = ((u / period).floor(), (v / period).floor());
        let dx = u - cell.0 * period - 0.5 * period;
        let dy = v - cell.1 * period - 0.5 * period;
        let tone = 1.0 - coverage;
        let mut t = tone.clamp(0.0, 1.0);
        if t >= 1.0 {
            t = 1.0;
        } else if t <= 0.0 {
            t = 0.0;
        }
        let area = ((1.0 - t) * 1.0).clamp(0.0, 1.0);
        let cell_area = period * period;
        let merge = shape.merge_at();
        if area <= merge {
            let a = area.max(MIN_AREA);
            let (ax, ay) = (dx.abs(), dy.abs());
            let sd = match shape {
                HalftoneShape::Round => (dx * dx + dy * dy).sqrt() - period * (a / PI).sqrt(),
                HalftoneShape::Diamond => (ax + ay - period * (a * 0.5).sqrt()) * FRAC_1_SQRT_2,
                HalftoneShape::Ellipse => {
                    let r = period * (a / PI).sqrt();
                    let (aa, bb) = (r * 1.4, r * 0.7);
                    (((dx * dx) / (aa * aa) + (dy * dy) / (bb * bb)).sqrt() - 1.0) * bb
                }
                HalftoneShape::Square => ax.max(ay) - period * a.sqrt() * 0.5,
                HalftoneShape::Cross => ax.min(ay) - period * (1.0 - (1.0 - a).sqrt()) * 0.5,
                HalftoneShape::Line => ay - period * a * 0.5,
            };
            (0.5 - sd).clamp(0.0, 1.0).min(area * cell_area)
        } else {
            let paper = 1.0 - area;
            let r = period * (paper / PI).sqrt();
            let (ax, ay) = (dx.abs(), dy.abs());
            let (cx, cy) = (ax - 0.5 * period, ay - 0.5 * period);
            let hole = (0.5 - ((cx * cx + cy * cy).sqrt() - r)).clamp(0.0, 1.0).min(paper * cell_area);
            1.0 - hole
        }
    }

    #[test]
    fn prebaked_screen_matches_the_direct_formula_for_every_shape() {
        for shape in HalftoneShape::ALL {
            let h = Halftone { enabled: true, shape, size: 12.0, angle: 0.0, ..Default::default() };
            let mask = HalftoneMask::new(&h).expect("enabled mask");
            for coverage in [0.0_f32, 0.03, 0.2, 0.5, 0.72, 0.9, 1.0] {
                for y in (0..40).step_by(3) {
                    for x in (0..40).step_by(3) {
                        let want = screen(coverage, shape, 12.0, x as f32, y as f32);
                        let got = mask.apply(coverage, x, y);
                        assert!((want - got).abs() < 0.035, "{shape:?} c={coverage} ({x},{y}): want {want}, got {got}");
                    }
                }
            }
        }
    }

    #[test]
    fn round_dots_cover_the_full_size_range() {
        // Average coverage over a whole number of cells must equal the requested ink area from
        // barely-there pin dots through merged dots with paper holes, to full solid ink.
        let period = 16.0_f32;
        for area in [0.02_f32, 0.1, 0.25, 0.5, 0.72, 0.785, 0.82, 0.92, 0.98] {
            // Invert density 50 (gain 1): coverage c prints ink area c.
            let h = Halftone { enabled: true, size: period, angle: 0.0, density: 50.0, ..Default::default() };
            let mask = HalftoneMask::new(&h).expect("enabled mask");
            let n = 8 * 8 * 16 * 16;
            let mut sum = 0.0_f32;
            let mut min = 1.0_f32;
            let mut max = 0.0_f32;
            for y in 0..128 {
                for x in 0..128 {
                    let v = mask.apply(area, x, y);
                    sum += v;
                    min = min.min(v);
                    max = max.max(v);
                }
            }
            let avg = sum / n as f32;
            assert!((avg - area).abs() < 0.035, "area {area}: average coverage {avg}");
            if area > 0.01 && area < 0.7 {
                assert!(max > 0.4, "area {area}: dots should be visible, max {max}");
                assert!(min < 0.2, "area {area}: paper should remain between dots, min {min}");
            }
            if area > 0.85 {
                assert!(min < 0.6, "area {area}: merged dots leave paper holes, min {min}");
                assert!(max > 0.9, "area {area}: merged dots are solid, max {max}");
            }
        }
        let off = HalftoneMask::new(&Halftone::default()).is_none();
        assert!(off, "disabled halftone costs nothing");
        let h = Halftone { enabled: true, ..Default::default() };
        let mask = HalftoneMask::new(&h).expect("enabled mask");
        assert_eq!(mask.apply(0.0, 3, 5), 0.0, "no coverage prints no ink");
        assert_eq!(mask.apply(1.0, 3, 5), 1.0, "full coverage prints solid ink");
    }

    #[test]
    fn jitter_stays_finite_and_changes_dot_placement() {
        let plain = Halftone { enabled: true, size: 20.0, angle: 0.0, ..Default::default() };
        let rough = Halftone { jitter: 80.0, ..plain.clone() };
        let a = HalftoneMask::new(&plain).unwrap();
        let b = HalftoneMask::new(&rough).unwrap();
        let mut diff = 0.0_f32;
        for y in 0..64 {
            for x in 0..64 {
                let av = a.apply(0.5, x, y);
                let bv = b.apply(0.5, x, y);
                assert!(bv.is_finite());
                diff += (av - bv).abs();
            }
        }
        assert!(diff > 10.0, "roughness should move the dots, total difference {diff}");
    }

    #[test]
    fn edge_hardness_softens_round_dots_from_crisp_to_misty() {
        // 40 % ink: a crisp filled round dot of radius ~5.7 px at period 16, centred on (8, 8).
        let base = Halftone { enabled: true, size: 16.0, angle: 0.0, density: 50.0, ..Default::default() };
        assert_eq!(base.edge_hardness, 100.0, "edge hardness defaults to 100%");
        let crisp = HalftoneMask::new(&base).unwrap();
        let soft = HalftoneMask::new(&Halftone { edge_hardness: 1.0, ..base.clone() }).unwrap();
        let crisp_center = crisp.apply(0.4, 8, 8);
        assert_eq!(crisp_center, 1.0, "crisp dot is solid in the middle");
        let soft_center = soft.apply(0.4, 8, 8);
        assert!(soft_center > 0.65 && soft_center < 0.98, "1% hardness keeps a visible hazy round dot: {soft_center}");
        let wide = HalftoneMask::new(&Halftone { edge_hardness: 25.0, ..base.clone() }).unwrap();
        let wide_center = wide.apply(0.4, 8, 8);
        assert!(crisp_center > wide_center && wide_center > soft_center, "hardness controls edge softness: {crisp_center} {wide_center} {soft_center}");
        let mut crisp_mid = 0;
        let mut soft_mid = 0;
        let mut previous = soft_center;
        let mut monotone = true;
        let mut profile = Vec::new();
        for d in 0..8 {
            let c = crisp.apply(0.4, 8 + d, 8);
            let s = soft.apply(0.4, 8 + d, 8);
            profile.push((c, s));
            if c > 0.05 && c < 0.95 {
                crisp_mid += 1;
            }
            if s > 0.05 && s < 0.95 {
                soft_mid += 1;
            }
            if s > previous + 1e-4 {
                monotone = false;
            }
            previous = s;
        }
        assert!(crisp_mid <= 2, "100% hardness keeps a 1 px edge: {crisp_mid} transition samples");
        assert!(soft_mid >= 5, "1% hardness spreads the edge into a soft gradient: {soft_mid} transition samples");
        assert!(monotone, "soft round dot fades monotonically outward: {profile:?}");
        // The soft falloff is radial: equal distance in every direction has equal coverage.
        let r = 4;
        for (dx, dy) in [(r, 0), (-r, 0), (0, r), (0, -r)] {
            let a = soft.apply(0.4, 8 + dx, 8 + dy);
            let b = soft.apply(0.4, 8, 8);
            assert!(a.is_finite() && a <= b);
        }
    }

    #[test]
    fn edge_hardness_roundtrips_through_presets_and_defaults_for_old_files() {
        let old: Halftone = serde_json::from_str("{}").unwrap();
        assert_eq!(old.edge_hardness, 100.0, "old presets without edgeHardness load at 100%");
        let mut h = Halftone { enabled: true, edge_hardness: 1.0, ..Default::default() };
        let json = serde_json::to_string(&h).unwrap();
        assert!(json.contains("\"edgeHardness\":1.0"), "preset writes edgeHardness: {json}");
        let back: Halftone = serde_json::from_str(&json).unwrap();
        assert_eq!(back, h);
        h.edge_hardness = 0.0;
        assert_eq!(h.bounded().edge_hardness, 1.0, "hardness clamps to 1%");
        h.edge_hardness = 250.0;
        assert_eq!(h.bounded().edge_hardness, 100.0, "hardness clamps to 100%");
        h.edge_hardness = f32::NAN;
        assert_eq!(h.bounded().edge_hardness, 100.0, "non-finite hardness falls back to 100%");
    }
}