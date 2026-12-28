//! Halftone screening (网点 / comic screentone) for [`Adjustment::Halftone`].
//!
//! Every pixel picks its dot from the tone at its own document position: a screen cell grid is
//! rotated by the screen angle, the tone inside the cell becomes the dot's area, and the dot's
//! shape decides how that area sits around the cell's centre. Nothing reads a neighbour, so the
//! pass costs one cell lookup and one shape distance per channel and the same formula runs on
//! the CPU here and in the GPU's `halftone` kernel (`crates/gpu/src/compose.wgsl`), which is what
//! keeps the two renders identical to the last level.
//!
//! [`Adjustment::Halftone`]: photocraft_doc::Adjustment::Halftone

use photocraft_doc::adjust::HalftoneShape;

/// Channels at or above this (8-bit 252) are left alone with Preserve White, so paper stays paper.
pub const HALFTONE_WHITE_MIN: f32 = 252.0 / 255.0;

/// π as the shader spells it: both sides multiply by the same literal, so no ulp of difference.
const PI: f32 = 3.141_592_7;
/// 1/√2 for the diamond's distance.
const FRAC_1_SQRT_2: f32 = 0.707_106_78;
/// The smallest dot area the shapes are evaluated at, so an empty cell never divides by zero.
const MIN_AREA: f32 = 1e-4;

/// Screen angles added to the layer's own angle for the red, green and blue screens (`color`):
/// a four-colour set's 15°/75°/0° with blue on the base angle.
const SCREEN_OFFSETS: [f32; 3] = [15.0, 75.0, 0.0];

/// The ink fraction at which the shape reaches its cell's edges and the screen turns into the
/// paper between the dots: a circle touches at π/4, a diamond and the ellipse at half their cell.
/// A square, a line screen and a cross already tile their cell, so they never need a paper screen.
fn merge_at(shape: HalftoneShape) -> f32 {
    match shape {
        HalftoneShape::Round => 0.785_398_2,
        HalftoneShape::Diamond | HalftoneShape::Ellipse => 0.5,
        HalftoneShape::Square | HalftoneShape::Cross | HalftoneShape::Line => 1.0,
    }
}

/// A dot screen: the parameters of [`Adjustment::Halftone`] folded into what every pixel needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HalftoneScreen {
    /// Screen period in pixels (the cell's side).
    pub period: f32,
    /// (cos, sin) of the red, green and blue screens' angles; blue's is the layer's own angle.
    pub axes: [(f32, f32); 3],
    /// Ink gain from the Density percentage: 1 at 50%, 0 at 0%, 2 at 100%.
    pub gain: f32,
    /// Contrast as a factor on the tone about mid-grey: `1 + contrast/100`.
    pub contrast: f32,
    /// Brightness as an offset on the tone: `brightness/200`.
    pub brightness: f32,
    /// Cell-centre wobble as a fraction of half a cell (0..=1).
    pub jitter: f32,
    pub shape: HalftoneShape,
    /// One screen per channel instead of one screen on the grey tone.
    pub color: bool,
    /// Leave near-white pixels untouched.
    pub preserve_white: bool,
    /// White tolerance (0..=1 of the tone range): tones at or above `1 - white` print as paper.
    pub white: f32,
    /// Black tolerance (0..=1 of the tone range): tones at or below `black` print as solid ink.
    pub black: f32,
}

impl HalftoneScreen {
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        size: f32,
        angle: f32,
        density: f32,
        contrast: f32,
        brightness: f32,
        jitter: f32,
        shape: HalftoneShape,
        color: bool,
        preserve_white: bool,
        white: f32,
        black: f32,
    ) -> Self {
        let period = size.clamp(1.0, 512.0);
        let base = angle.to_radians();
        let axes = SCREEN_OFFSETS.map(|deg| {
            let a = base + deg.to_radians();
            (a.cos(), a.sin())
        });
        Self {
            period,
            axes,
            gain: density.clamp(0.0, 100.0) / 50.0,
            contrast: contrast.clamp(-100.0, 100.0) / 100.0,
            brightness: brightness.clamp(-100.0, 100.0) / 200.0,
            jitter: jitter.clamp(0.0, 100.0) / 100.0,
            shape,
            color,
            preserve_white,
            white: white.clamp(0.0, 100.0) / 100.0,
            black: black.clamp(0.0, 100.0) / 100.0,
        }
    }

    /// The printed colour at document pixel `(x, y)` for the tone `c`.
    ///
    /// Each channel prints as paper minus its dot's coverage, so dark tone turns into ink and
    /// light tone leaves the paper. In colour each channel keeps its own screen angle; in mono
    /// all three channels share one screen on the grey tone (black dots on white).
    pub fn eval(&self, c: [f32; 3], x: i32, y: i32) -> [f32; 3] {
        let merge = merge_at(self.shape);
        let cell_area = self.period * self.period;
        if self.color {
            [
                1.0 - self.dot_cached(c[0], x, y, 0, merge, cell_area),
                1.0 - self.dot_cached(c[1], x, y, 1, merge, cell_area),
                1.0 - self.dot_cached(c[2], x, y, 2, merge, cell_area),
            ]
        } else {
            // The W3C luminosity, as the Gradient Map's tone and Photoshop's grey screens use.
            let tone = 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
            [1.0 - self.dot_cached(tone, x, y, 2, merge, cell_area); 3]
        }
    }

    /// The dot's coverage at `(x, y)` for one screen's `tone`.
    #[inline(always)]
    fn dot_cached(&self, tone: f32, x: i32, y: i32, axis: usize, merge: f32, cell_area: f32) -> f32 {
        let period = self.period;
        let (cos, sin) = self.axes[axis.min(2)];
        // The cell grid, rotated about the canvas origin: exact document coordinates keep dots
        // from jumping when the canvas is panned or a tile is re-rendered.
        let u = x as f32 * cos + y as f32 * sin;
        let v = y as f32 * cos - x as f32 * sin;
        let iu = (u / period).floor();
        let iv = (v / period).floor();
        let fu = u - iu * period;
        let fv = v - iv * period;
        let cell = (iu as i32, iv as i32);
        // A hand-drawn screen: the cell's dot sits a little off-centre, hashed per cell. The hash
        // runs whatever the amount so multiplying by 0 keeps the centre exactly centred; with no
        // jitter the offset is exactly zero, so the per-cell hashes can be skipped.
        let (ox, oy) = if self.jitter == 0.0 {
            (0.0, 0.0)
        } else {
            (
                (cell_noise(cell.0, cell.1) - 0.5) * self.jitter * period,
                (cell_noise(cell.0 + 7919, cell.1 + 104_729) - 0.5) * self.jitter * period,
            )
        };
        let dx = fu - 0.5 * period - ox;
        let dy = fv - 0.5 * period - oy;
        // Tone → ink: brightness and contrast act on the tone, density as a gain on the ink.
        let mut t = ((tone - 0.5) * (1.0 + self.contrast) + 0.5 + self.brightness).clamp(0.0, 1.0);
        // White and black tolerance: the ends of the tone range print as pure paper and pure ink
        // instead of as vanishingly small or nearly closed dots, so highlights and shadows stay
        // clean. White is tested first, as a tone can only be clipped from one end.
        if t >= 1.0 - self.white {
            t = 1.0;
        } else if t <= self.black {
            t = 0.0;
        }
        let area = ((1.0 - t) * self.gain).clamp(0.0, 1.0);
        let (ax, ay) = (dx.abs(), dy.abs());
        // The ink dot grows from the cell's centre until the shape reaches the cell's edges; a
        // further tone is the paper the dots leave between them, as a printed screen works.
        if area <= merge {
            let sd = self.shape_distance(dx, dy, area.max(MIN_AREA), period);
            // One pixel of antialiasing across the dot's edge, so dots and line screens stay
            // smooth at any angle without supersampling. A dot smaller than a pixel covers no
            // more than its own area (πr²), which keeps near-white paper clean.
            return (0.5 - sd).clamp(0.0, 1.0).min(area * cell_area);
        }
        // The paper between four merged dots: the same screen, inverted, at the cell's corners.
        // At full ink there is no paper at all, so black prints solid (not a grid of pinholes).
        let paper = 1.0 - area;
        let r = period * (paper / PI).sqrt();
        let (cx, cy) = (ax - 0.5 * period, ay - 0.5 * period);
        let hole = (0.5 - ((cx * cx + cy * cy).sqrt() - r)).clamp(0.0, 1.0).min(paper * cell_area);
        1.0 - hole
    }

    /// The shape's signed distance from `(dx, dy)` to its edge, in pixels: negative inside the
    /// dot. Every shape is sized so that it covers `area` of its cell.
    fn shape_distance(&self, dx: f32, dy: f32, area: f32, period: f32) -> f32 {
        let (ax, ay) = (dx.abs(), dy.abs());
        match self.shape {
            // Radius for the area: πr² = area·p².
            HalftoneShape::Round => (dx * dx + dy * dy).sqrt() - period * (area / PI).sqrt(),
            // Half diagonal of a diamond whose area 2h² is area·p².
            HalftoneShape::Diamond => (ax + ay - period * (area * 0.5).sqrt()) * FRAC_1_SQRT_2,
            // An ellipse with the circle's area, 1.4 as wide as it is tall.
            HalftoneShape::Ellipse => {
                let r = period * (area / PI).sqrt();
                let (a, b) = (r * 1.4, r * 0.7);
                (((dx * dx) / (a * a) + (dy * dy) / (b * b)).sqrt() - 1.0) * b
            }
            // Half side of a square whose area (2s)² is area·p².
            HalftoneShape::Square => ax.max(ay) - period * area.sqrt() * 0.5,
            // Two crossing bars of width w, area 2wp - w²: w/p = 1 - √(1 - area).
            HalftoneShape::Cross => ax.min(ay) - period * (1.0 - (1.0 - area).sqrt()) * 0.5,
            // A line screen: bars of width w = area·p across every cell.
            HalftoneShape::Line => ay - period * area * 0.5,
        }
    }

    /// The screen as the GPU kernel's four parameter records (`crates/gpu/src/plan/lower.rs`):
    /// `p0 = (period, blue cos, blue sin, gain)`, `p1 = (red cos, red sin, green cos, green sin)`,
    /// `p2 = (contrast, brightness, jitter, shape)`, `p3 = (flags, white, black, 0)` where the
    /// flags carry color (bit 0) and Preserve White (bit 1). Preserve White's threshold is the
    /// named constant both sides spell `252.0 / 255.0`, so no parameter slot is spent on it.
    pub fn program_params(&self) -> [[f32; 4]; 4] {
        let blue = self.axes[2];
        let red = self.axes[0];
        let green = self.axes[1];
        [
            [self.period, blue.0, blue.1, self.gain],
            [red.0, red.1, green.0, green.1],
            [self.contrast, self.brightness, self.jitter, self.shape.index() as f32],
            [(if self.color { 1.0 } else { 0.0 }) + (if self.preserve_white { 2.0 } else { 0.0 }), self.white, self.black, 0.0],
        ]
    }
}

#[inline(always)]
fn apply_halftone_scalar(screen: &HalftoneScreen, dec: &[f32; 256], merge: f32, cell_area: f32, p: &mut [u8], x: i32, y: i32) {
    if p.len() == 4 && p[3] == 0 {
        return;
    }
    let c = [dec[p[0] as usize], dec[p[1] as usize], dec[p[2] as usize]];
    if screen.preserve_white && c[0] >= HALFTONE_WHITE_MIN && c[1] >= HALFTONE_WHITE_MIN && c[2] >= HALFTONE_WHITE_MIN {
        return;
    }
    if screen.color {
        p[0] = super::quantized::q8(1.0 - screen.dot_cached(c[0], x, y, 0, merge, cell_area));
        p[1] = super::quantized::q8(1.0 - screen.dot_cached(c[1], x, y, 1, merge, cell_area));
        p[2] = super::quantized::q8(1.0 - screen.dot_cached(c[2], x, y, 2, merge, cell_area));
    } else {
        let tone = 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
        let v = super::quantized::q8(1.0 - screen.dot_cached(tone, x, y, 2, merge, cell_area));
        p[0] = v;
        p[1] = v;
        p[2] = v;
    }
}

#[inline(always)]
fn halftone_round_uniform_vec<S: fearless_simd::Simd>(simd: S, screen: &HalftoneScreen, area_scalar: f32, x: S::f32s, ysin: f32, ycos: f32) -> S::f32s {
    use fearless_simd::prelude::*;
    let f = |v: f32| S::f32s::splat(simd, v);
    let one = f(1.0);
    let zero = f(0.0);
    let period = f(screen.period);
    let (cos, sin) = screen.axes[2];
    let u = x * f(cos) + f(ysin);
    let v = f(ycos) - x * f(sin);
    let iu = (u / period).floor();
    let iv = (v / period).floor();
    let fu = u - iu * period;
    let fv = v - iv * period;
    let half = f(0.5 * screen.period);
    let dx = fu - half;
    let dy = fv - half;
    let cell_area = screen.period * screen.period;
    // The tone is constant across the block, so the dot/paper radius is a scalar; only the
    // screen geometry varies from lane to lane.
    if area_scalar <= 0.785_398_2 {
        let radius = f(screen.period * (area_scalar.max(MIN_AREA) / PI).sqrt());
        let limit = f(area_scalar * cell_area);
        let sd = (dx * dx + dy * dy).sqrt() - radius;
        let cov_dot = (f(0.5) - sd).max(zero).min(one).min(limit);
        (one - cov_dot).max(zero).min(one) * f(255.0) + f(0.5)
    } else {
        let paper = 1.0 - area_scalar;
        let radius = f(screen.period * (paper / PI).sqrt());
        let limit = f(paper * cell_area);
        let cx = dx.abs() - half;
        let cy = dy.abs() - half;
        let hole = (f(0.5) - ((cx * cx + cy * cy).sqrt() - radius)).max(zero).min(one).min(limit);
        let cov_merge = one - hole;
        (one - cov_merge).max(zero).min(one) * f(255.0) + f(0.5)
    }
}

#[inline(always)]
fn halftone_uniform_area(screen: &HalftoneScreen, c: [f32; 3]) -> f32 {
    let tone = (0.3 * c[0] + 0.59 * c[1]) + 0.11 * c[2];
    let mut t = (((tone - 0.5) * (1.0 + screen.contrast) + 0.5) + screen.brightness).clamp(0.0, 1.0);
    if t >= 1.0 - screen.white {
        t = 1.0;
    } else if t <= screen.black {
        t = 0.0;
    }
    ((1.0 - t) * screen.gain).clamp(0.0, 1.0)
}

#[inline(always)]
fn halftone_round_vec<S: fearless_simd::Simd>(simd: S, screen: &HalftoneScreen, r: S::f32s, g: S::f32s, b: S::f32s, x: S::f32s, y: S::f32s) -> S::f32s {
    use fearless_simd::prelude::*;
    let f = |v: f32| S::f32s::splat(simd, v);
    let one = f(1.0);
    let zero = f(0.0);
    let tone = (r * f(0.3) + g * f(0.59)) + b * f(0.11);
    let mut t = (((tone - f(0.5)) * f(1.0 + screen.contrast) + f(0.5)) + f(screen.brightness)).max(zero).min(one);
    // Scalar order: white tolerance first, then black tolerance.
    let blacked = t.simd_le(f(screen.black)).select(zero, t);
    t = t.simd_ge(f(1.0 - screen.white)).select(one, blacked);
    let area = ((one - t) * f(screen.gain)).max(zero).min(one);
    let period = f(screen.period);
    let (cos, sin) = screen.axes[2];
    let u = x * f(cos) + y * f(sin);
    let v = y * f(cos) - x * f(sin);
    let iu = (u / period).floor();
    let iv = (v / period).floor();
    let fu = u - iu * period;
    let fv = v - iv * period;
    let half = f(0.5 * screen.period);
    let dx = fu - half;
    let dy = fv - half;
    let (ax, ay) = (dx.abs(), dy.abs());
    let dot_mask = area.simd_le(f(0.785_398_2));
    // Flat-colour regions (illustrations, type, most screen blocks) keep every lane of a block
    // on the same side of the merge threshold. Take only that branch instead of evaluating both
    // dot and paper distances; mixed lanes still compute both and select exactly as before.
    if dot_mask.all_true() {
        let sd = (dx * dx + dy * dy).sqrt() - period * (area.max(f(MIN_AREA)) / f(PI)).sqrt();
        let cov_dot = (f(0.5) - sd).max(zero).min(one).min(area * f(screen.period * screen.period));
        return (one - cov_dot).max(zero).min(one) * f(255.0) + f(0.5);
    }
    if dot_mask.all_false() {
        let paper = one - area;
        let radius = period * (paper / f(PI)).sqrt();
        let cx = ax - half;
        let cy = ay - half;
        let hole = (f(0.5) - ((cx * cx + cy * cy).sqrt() - radius)).max(zero).min(one).min(paper * f(screen.period * screen.period));
        let cov_merge = one - hole;
        return (one - cov_merge).max(zero).min(one) * f(255.0) + f(0.5);
    }
    // Round dot: signed distance minus the radius for the area.
    let sd = (dx * dx + dy * dy).sqrt() - period * (area.max(f(MIN_AREA)) / f(PI)).sqrt();
    let cov_dot = (f(0.5) - sd).max(zero).min(one).min(area * f(screen.period * screen.period));
    // Paper between four merged round dots.
    let paper = one - area;
    let radius = period * (paper / f(PI)).sqrt();
    let cx = ax - half;
    let cy = ay - half;
    let hole = (f(0.5) - ((cx * cx + cy * cy).sqrt() - radius)).max(zero).min(one).min(paper * f(screen.period * screen.period));
    let cov_merge = one - hole;
    let cov = dot_mask.select(cov_dot, cov_merge);
    ((one - cov).max(zero).min(one) * f(255.0)) + f(0.5)
}


#[inline(always)]
fn halftone_rows_simd<S: fearless_simd::Simd, const BPP: usize, const OPAQUE: bool>(simd: S, reg: &mut super::quantized::U8Region<'_>, screen: &HalftoneScreen) {
    use fearless_simd::prelude::*;
    let dec = super::quantized::decode_table();
    let merge = merge_at(screen.shape);
    let cell_area = screen.period * screen.period;
    let (stride, w, h) = (reg.stride, reg.w, reg.h);
    let (rx0, ry0, doc_x, doc_y) = (reg.x0, reg.y0, reg.doc_x, reg.doc_y);
    let n = S::f32s::N;
    let lane = S::f32s::from_fn(simd, |i| i as f32);
    for ry in 0..h {
        let start = ((ry0 + ry) * stride + rx0) * BPP;
        let row = &mut reg.data[start..start + w * BPP];
        let y_scalar = doc_y + ry as i32;
        let y = S::f32s::splat(simd, y_scalar as f32);
        let (sin, cos) = (screen.axes[2].1, screen.axes[2].0);
        let ysin = y_scalar as f32 * sin;
        let ycos = y_scalar as f32 * cos;
        let mut rx = 0;
        while rx + n <= w {
            let block_start = rx * BPP;
            let block_end = block_start + n * BPP;
            // An opaque RGBA block with Preserve White off needs no per-pixel escape check.
            if !OPAQUE || screen.preserve_white {
                let mut has_special = false;
                for px in row[block_start..block_end].chunks_exact(BPP) {
                    if (BPP == 4 && !OPAQUE && px[3] == 0)
                        || (screen.preserve_white && px[0] >= 252 && px[1] >= 252 && px[2] >= 252)
                    {
                        has_special = true;
                        break;
                    }
                }
                if has_special {
                    for (i, p) in row[block_start..block_end].chunks_exact_mut(BPP).enumerate() {
                        apply_halftone_scalar(screen, dec, merge, cell_area, p, doc_x + (rx + i) as i32, y_scalar);
                    }
                    rx += n;
                    continue;
                }
            }
            let block = &row[block_start..block_end];
            // Flat-colour blocks (illustrations, type, most screen content) share one RGB
            // value across all lanes: decode and tone-map it once instead of 24 table loads.
            let first = &block[..BPP];
            let word = |px: &[u8]| -> u32 {
                if BPP == 4 {
                    u32::from_ne_bytes([px[0], px[1], px[2], px[3]])
                } else {
                    u32::from_ne_bytes([px[0], px[1], px[2], 0])
                }
            };
            let fw = word(first);
            let pair = (fw as u64) | ((fw as u64) << 32);
            let uniform = if BPP == 4 {
                let b = &row[block_start..block_end];
                u64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) == pair
                    && u64::from_ne_bytes([b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]) == pair
                    && u64::from_ne_bytes([b[16], b[17], b[18], b[19], b[20], b[21], b[22], b[23]]) == pair
                    && u64::from_ne_bytes([b[24], b[25], b[26], b[27], b[28], b[29], b[30], b[31]]) == pair
            } else {
                block.chunks_exact(BPP).skip(1).all(|px| word(px) == fw)
            };
            let x = S::f32s::splat(simd, (doc_x + rx as i32) as f32) + lane;
            let v = if uniform {
                let c = [
                    dec[first[0] as usize],
                    dec[first[1] as usize],
                    dec[first[2] as usize],
                ];
                let area = halftone_uniform_area(screen, c);
                halftone_round_uniform_vec(simd, screen, area, x, ysin, ycos)
            } else {
                let r = S::f32s::from_fn(simd, |i| dec[block[i * BPP] as usize]);
                let g = S::f32s::from_fn(simd, |i| dec[block[i * BPP + 1] as usize]);
                let b = S::f32s::from_fn(simd, |i| dec[block[i * BPP + 2] as usize]);
                halftone_round_vec(simd, screen, r, g, b, x, y)
            };
            let q = S::u32s::truncate_from(v);
            let qs = q.as_slice();
            for (i, px) in row[block_start..block_end].chunks_exact_mut(BPP).enumerate() {
                let val = qs[i] as u8;
                px[0] = val;
                px[1] = val;
                px[2] = val;
            }
            rx += n;
        }
        while rx < w {
            let p = &mut row[rx * BPP..rx * BPP + BPP];
            apply_halftone_scalar(screen, dec, merge, cell_area, p, doc_x + rx as i32, y_scalar);
            rx += 1;
        }
    }
}

/// 8-bit RGB/RGBA destructive fast path: evaluates [`HalftoneScreen::eval`] directly on the
/// tile bytes. The screen is one rotated dot per pixel (no neighbourhood), so it matches the
/// float path pixel for pixel after the same 8-bit encode.
pub(super) fn apply_u8(reg: &mut super::quantized::U8Region<'_>, screen: &HalftoneScreen) {
    let dec = super::quantized::decode_table();
    let merge = merge_at(screen.shape);
    let cell_area = screen.period * screen.period;
    let (bpp, stride, w, h) = (reg.bpp, reg.stride, reg.w, reg.h);
    let (rx0, ry0, doc_x, doc_y) = (reg.x0, reg.y0, reg.doc_x, reg.doc_y);
    if (bpp == 3 || bpp == 4) && !screen.color && screen.shape == HalftoneShape::Round && screen.jitter == 0.0 {
        if w == 0 || h == 0 {
            return;
        }
        let level = fearless_simd::Level::new();
        if bpp == 4 {
            let (rx0, ry0) = (reg.x0, reg.y0);
            let mut opaque = true;
            'scan: for ry in 0..h {
                let start = ((ry0 + ry) * stride + rx0) * 4;
                let row = &reg.data[start..start + w * 4];
                if row.chunks_exact(4).any(|px| px[3] == 0) {
                    opaque = false;
                    break 'scan;
                }
            }
            if opaque {
                fearless_simd::dispatch!(level, simd => halftone_rows_simd::<_, 4, true>(simd, reg, screen));
            } else {
                fearless_simd::dispatch!(level, simd => halftone_rows_simd::<_, 4, false>(simd, reg, screen));
            }
        } else {
            fearless_simd::dispatch!(level, simd => halftone_rows_simd::<_, 3, true>(simd, reg, screen));
        }
        return;
    }
    for ry in 0..h {
        let start = ((ry0 + ry) * stride + rx0) * bpp;
        let row = &mut reg.data[start..start + w * bpp];
        let y = doc_y + ry as i32;
        if bpp == 4 {
            for (rx, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                apply_halftone_scalar(screen, dec, merge, cell_area, p, doc_x + rx as i32, y);
            }
        } else {
            for (rx, p) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                apply_halftone_scalar(screen, dec, merge, cell_area, p, doc_x + rx as i32, y);
            }
        }
    }
}

/// The per-cell hash the jitter offsets come from: the shader's `halftone_noise`, bit for bit.
pub fn cell_noise(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ 0x9e37_79b9;
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    (h & 0xffff) as f32 / 65536.0
}
