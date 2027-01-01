//! Dab rasterisation and stroke compositing.
//!
//! A stroke paints into a sparse, tiled *stroke buffer* (coverage plus, with Color Dynamics, a
//! premultiplied colour), exactly like a private stroke layer: dabs build up with flow up to their
//! opacity ceiling, stroke-level masks (Dual Brush, Texture) apply when the buffer is composited,
//! and the whole buffer composites onto the pre-stroke pixels at the stroke opacity. Because the
//! buffer is sparse and compositing always starts from the pre-stroke pixels, strokes can be fed in
//! chunks and re-composited incrementally for interactive painting (see [`StrokeRenderer`]).

use crate::material::{
    GrainCache, GrainField, GrainSettings, ResolvedWet, WetEdgeSettings, WetOutline, WetRasterEval, WetStyle,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use photocraft_color::{BlendMode, ColorMode, PixelFormat, SampleType};
use photocraft_geom::{Point, Rect, TILE_SIZE, TileCoord};
use photocraft_raster::{Surface, from_rgba_into, to_rgba};

use crate::brush::{BrushSettings, ColorPattern, MaskMode, Pattern, TipShape};
use crate::dynamics::DabGenerator;
use crate::retouch::{Footprint, alpha_index, over_native};
use crate::rng::hash2;
use crate::tile::{Mips, PatternImage};
use crate::{Dab, StrokePoint, dab_coverage, tip_falloff, tip_reach};
use rayon::prelude::*;


/// Salt of the 8-bit dither's per-pixel noise.
const DITHER_SALT: u64 = 0x0000_6469_7468_6572;

/// Before a stroke's result is quantised to 8 bits, offset every channel of the pixel by the same
/// deterministic noise of under half a level, so fractional values round up or down in proportion
/// (a soft, low-flow stroke's fine gradient survives as grain instead of bands). A value already on
/// an 8-bit level still rounds back to itself, and because the noise depends only on the pixel's
/// position, the live preview, the commit and a replay all agree.
#[inline]
fn dither8(px: &mut [f32], x: i32, y: i32) {
    let d = (hash2(x, y, DITHER_SALT) - 0.5) / 255.0;
    for v in px.iter_mut() {
        *v += d;
    }
}

/// SIMD coverage row for [`rasterize_round`]: writes `alpha * falloff` for each pixel inside the
/// row's circle span (the row is already zeroed by the caller).
struct RasterRoundRowSimd<'a> {
    row: &'a mut [f32],
    rect_x0: i32,
    a: usize,
    b: usize,
    cx: f32,
    dy2: f32,
    ro: f32,
    reach2: f32,
    r0: f32,
    s: f32,
    alpha: f32,
}

impl pulp::WithSimd for RasterRoundRowSimd<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        let lanes = S::F32_LANES;
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let c64 = simd.splat_f32s(64.0);
        let v_cx = simd.splat_f32s(self.cx);
        let v_ro = simd.splat_f32s(self.ro);
        let v_dy2 = simd.splat_f32s(self.dy2);
        let v_reach2 = simd.splat_f32s(self.reach2);
        let v_r0 = simd.splat_f32s(self.r0);
        let v_s = simd.splat_f32s(self.s);
        let v_alpha = simd.splat_f32s(self.alpha);
        let mut off = [0.0f32; 16];
        for (j, o) in off.iter_mut().enumerate().take(lanes) {
            *o = j as f32;
        }
        let offs = S::as_simd_f32s(&off[..lanes]).0[0];
        let row = self.row;
        let mut i = self.a;
        while i + lanes <= self.b {
            let base = simd.splat_f32s((self.rect_x0 + i as i32) as f32 + 0.5);
            let dx = simd.sub_f32s(simd.add_f32s(base, offs), v_cx);
            let dxr = simd.mul_f32s(dx, v_ro);
            let d2 = simd.add_f32s(simd.mul_f32s(dxr, dxr), v_dy2);
            let active = simd.less_than_f32s(d2, v_reach2);
            let dd = simd.sqrt_f32s(d2);
            let q = simd.div_f32s(simd.sub_f32s(dd, v_r0), v_s);
            let u = simd.mul_f32s(q, q);
            let mut g = simd.sub_f32s(one, simd.div_f32s(u, c64));
            g = simd.max_f32s(simd.min_f32s(g, one), zero);
            for _ in 0..6 {
                g = simd.mul_f32s(g, g);
            }
            let core = simd.less_than_or_equal_f32s(dd, v_r0);
            let fall = simd.select_f32s(core, one, g);
            let val = simd.select_f32s(active, simd.mul_f32s(fall, v_alpha), zero);
            S::as_mut_simd_f32s(&mut row[i..i + lanes]).0[0] = val;
            i += lanes;
        }
        for xx in i..self.b {
            let dx = (self.rect_x0 + xx as i32) as f32 + 0.5 - self.cx;
            let d2 = (dx * self.ro).powi(2) + self.dy2;
            if d2 >= self.reach2 {
                continue;
            }
            let dd = d2.sqrt();
            let val = if dd <= self.r0 {
                1.0
            } else {
                let x = (dd - self.r0) / self.s;
                crate::soft_exp(x * x)
            };
            if val > 0.0 {
                row[xx] = val * self.alpha;
            }
        }
    }
}

/// One row (up to 64 pixels) of the opaque plain RGBA8 blend, processed `S::F32_LANES` pixels at
/// a time. RGBA bytes are converted through the exact `2^23 + n` float bit trick, so no SIMD
/// integer/float conversion instruction is needed.
struct PlainRowSimd<'a> {
    dp: &'a mut [u32],
    pp: &'a [u32],
    cov: &'a [f32],
    opacity: f32,
    src: [f32; 4],
    dither: bool,
    x0: i32,
    y: i32,
}

impl pulp::WithSimd for PlainRowSimd<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        let lanes = S::F32_LANES;
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let v255 = simd.splat_f32s(255.0);
        let vop = simd.splat_f32s(self.opacity);
        let magic_bits = simd.splat_u32s(0x4B00_0000);
        let magic = simd.transmute_f32s_u32s(magic_bits);
        let mask_byte = simd.splat_u32s(0xFF);
        let sh_u8 = simd.splat_u32s(8);
        let sh_u16 = simd.splat_u32s(16);
        let sr = simd.splat_f32s(self.src[0]);
        let sg = simd.splat_f32s(self.src[1]);
        let sb = simd.splat_f32s(self.src[2]);
        let mut off_u32 = [0u32; 16];
        for (j, o) in off_u32.iter_mut().enumerate().take(lanes) {
            *o = j as u32;
        }
        let offs_u32 = S::as_simd_u32s(&off_u32[..lanes]).0[0];
        let yh = simd.splat_u32s((self.y as u32).wrapping_mul(0x85EB_CA77));
        let c1 = simd.splat_u32s(0x9E37_79B1);
        let c2 = simd.splat_u32s(0x2C1B_3C6D);
        let c3 = simd.splat_u32s(0x297A_2D39);
        let to_f = |b: S::u32s| simd.sub_f32s(simd.transmute_f32s_u32s(simd.or_u32s(b, magic_bits)), magic);
        let quant = |v: S::f32s| {
            let cl = simd.max_f32s(simd.min_f32s(v, one), zero);
            let qf = simd.add_f32s(simd.mul_f32s(cl, v255), magic);
            simd.and_u32s(simd.transmute_u32s_f32s(qf), mask_byte)
        };
        let width = self.cov.len();
        let mut i = 0;
        while i + lanes <= width {
            let mut noise = zero;
            if self.dither {
                let shr = |v, n: u32| simd.wrapping_dyn_shr_u32s(v, simd.splat_u32s(n));
                let xv = simd.add_u32s(simd.splat_u32s(self.x0 as u32 + i as u32), offs_u32);
                let mut h = simd.xor_u32s(simd.mul_u32s(xv, c1), yh);
                h = simd.xor_u32s(h, shr(h, 15));
                h = simd.mul_u32s(h, c2);
                h = simd.xor_u32s(h, shr(h, 12));
                h = simd.mul_u32s(h, c3);
                h = simd.xor_u32s(h, shr(h, 15));
                let hv = shr(h, 9);
                let hf = to_f(hv);
                noise = simd.div_f32s(simd.sub_f32s(simd.div_f32s(hf, simd.splat_f32s(8_388_608.0)), simd.splat_f32s(0.5)), v255);
            }
            let pv = S::as_simd_u32s(&self.pp[i..i + lanes]).0[0];
            let pr = to_f(simd.and_u32s(pv, mask_byte));
            let pg = to_f(simd.and_u32s(simd.wrapping_dyn_shr_u32s(pv, sh_u8), mask_byte));
            let pb = to_f(simd.and_u32s(simd.wrapping_dyn_shr_u32s(pv, sh_u16), mask_byte));
            let cov = S::as_simd_f32s(&self.cov[i..i + lanes]).0[0];
            let k = simd.min_f32s(simd.mul_f32s(cov, vop), one);
            let inv = simd.sub_f32s(one, k);
            let kpos = simd.greater_than_f32s(k, zero);
            let r = simd.add_f32s(simd.add_f32s(simd.mul_f32s(sr, k), simd.mul_f32s(simd.div_f32s(pr, v255), inv)), noise);
            let g = simd.add_f32s(simd.add_f32s(simd.mul_f32s(sg, k), simd.mul_f32s(simd.div_f32s(pg, v255), inv)), noise);
            let b = simd.add_f32s(simd.add_f32s(simd.mul_f32s(sb, k), simd.mul_f32s(simd.div_f32s(pb, v255), inv)), noise);
            let qr = quant(r);
            let qg = simd.wrapping_dyn_shl_u32s(quant(g), sh_u8);
            let qb = simd.wrapping_dyn_shl_u32s(quant(b), sh_u16);
            let out = simd.or_u32s(simd.or_u32s(qr, qg), simd.or_u32s(qb, simd.splat_u32s(0xFF00_0000)));
            let px = simd.select_u32s(kpos, out, pv);
            S::as_mut_simd_u32s(&mut self.dp[i..i + lanes]).0[0] = px;
            i += lanes;
        }
        while i < width {
            let p = self.pp[i].to_le_bytes();
            let mut d = [p[0], p[1], p[2], p[3]];
            StrokeRenderer::plain_blend_pixel(&mut d, &p, self.cov[i], self.opacity, self.src, self.dither, self.x0 + i as i32, self.y);
            self.dp[i] = u32::from_le_bytes(d);
            i += 1;
        }
    }
}

/// Edge of a stroke-buffer tile.
pub const COV_TILE: i32 = 64;
/// Per-pixel material layout: `[strength, width, stamp_width, edge, internal_opacity]`.
/// Untouched slots keep factor 1.0 so a missing material never darkens a dab.
const EMPTY_MATERIAL: [f32; 5] = [0.0, 0.0, 0.0, 0.0, 1.0];
/// Computed tips with a smaller radius (in pixels) are rasterised by area, not at pixel centres.
const SMALL_TIP_RADIUS: f32 = 3.0;
/// Sub-pixel sample offsets (a 4×4 grid) for the area coverage of small tips.
const SUBPIXEL: [f32; 4] = [-0.375, -0.125, 0.125, 0.375];
const NOISE_SALT: u64 = 0x006E_6F69_7365;

#[inline]
/// Where an aliased (Pencil) dab of `diameter` pixels centred near (`x`, `y`) lands on the pixel
/// grid: the centre of the pixel holding the point for odd diameters, the nearest pixel corner
/// for even ones. Its footprint is then a whole-pixel block around that point, the same square
/// the Pencil cursor shows ([`grid_square`]).
pub fn grid_center(x: f64, y: f64, diameter: f32) -> (f32, f32) {
    let n = if diameter.is_finite() { diameter.round().max(1.0) as i64 } else { 1 };
    let snap = |v: f64| if n % 2 == 1 { v.floor() + 0.5 } else { v.round() };
    (snap(x) as f32, snap(y) as f32)
}

/// The whole-pixel square `[x0, y0, x1, y1]` an aliased dab of `diameter` pixels at (`x`, `y`)
/// can touch (see [`grid_center`]): the Pencil's cursor.
pub fn grid_square(x: f64, y: f64, diameter: f32) -> [f64; 4] {
    let n = if diameter.is_finite() { f64::from(diameter.round().clamp(1.0, 100_000.0)) } else { 1.0 };
    let (cx, cy) = grid_center(x, y, n as f32);
    let h = n / 2.0;
    [f64::from(cx) - h, f64::from(cy) - h, f64::from(cx) + h, f64::from(cy) + h]
}

fn prof_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PC_PROF").is_some())
}

pub(crate) static PROF_EXTRA: [std::sync::atomic::AtomicU64; 8] = [const { std::sync::atomic::AtomicU64::new(0) }; 8];

#[inline]
pub(crate) fn prof_extra(slot: usize, t: std::time::Instant) {
    if prof_on() {
        PROF_EXTRA[slot].fetch_add(t.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Combine brush coverage `v` with a mask value `t` (texture/dual tip) at `depth`.
/// Every mode maps `v = 0` to 0 (a mask never adds paint where the brush has none).
pub fn mask_combine(mode: MaskMode, v: f32, t: f32, d: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let lerp = |a: f32, b: f32| a + (b - a) * d;
    let r = match mode {
        MaskMode::Normal => v + d * t - v * d * t,
        MaskMode::Multiply => v * (1.0 - d + d * t),
        MaskMode::Subtract => (v - d * (1.0 - t)).max(0.0),
        MaskMode::Darken => v.min(1.0 - d + d * t),
        MaskMode::Overlay => {
            let o = if v < 0.5 { 2.0 * v * t } else { 1.0 - 2.0 * (1.0 - v) * (1.0 - t) };
            lerp(v, o)
        }
        MaskMode::ColorDodge => lerp(v, (v / (1.0 - t).max(1e-3)).min(1.0)),
        MaskMode::ColorBurn => lerp(v, 1.0 - ((1.0 - v) / t.max(1e-3)).min(1.0)),
        MaskMode::LinearBurn => lerp(v, (v + t - 1.0).max(0.0)),
        MaskMode::HardMix => lerp(v, if v + t > 1.0 { 1.0 } else { 0.0 }),
        MaskMode::LinearHeight => v * ((t - (1.0 - d * v)) * 4.0 + 0.5).clamp(0.0, 1.0),
        MaskMode::Height => {
            if t >= 1.0 - d * v {
                v
            } else {
                0.0
            }
        }
    };
    r.clamp(0.0, 1.0)
}

/// C3 combines completed lane coverages; lifting modes also show a secondary-only footprint.
pub fn dual_blend(mode: MaskMode, p: f32, s: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    let s = s.clamp(0.0, 1.0);
    let lifts = matches!(mode, MaskMode::Normal | MaskMode::Darken | MaskMode::Overlay | MaskMode::LinearBurn | MaskMode::HardMix);
    if p <= 0.001 {
        return if lifts { s } else { 0.0 };
    }
    let alpha = match mode {
        MaskMode::Normal => p + s - p * s,
        MaskMode::Multiply => p * s,
        MaskMode::Darken => p.min(s),
        MaskMode::Overlay => {
            if p < 0.5 {
                2.0 * p * s
            } else {
                1.0 - 2.0 * (1.0 - p) * (1.0 - s)
            }
        }
        MaskMode::ColorDodge => {
            if s >= 1.0 {
                1.0
            } else {
                (p / (1.0 - s).max(0.0001)).min(1.0)
            }
        }
        MaskMode::ColorBurn => {
            if s <= 0.0 {
                0.0
            } else {
                (1.0 - (1.0 - p) / s.max(0.0001)).max(0.0)
            }
        }
        MaskMode::LinearBurn => (p + s - 1.0).max(0.0),
        MaskMode::HardMix => {
            if p + s >= 1.0 {
                1.0
            } else {
                0.0
            }
        }
        MaskMode::LinearHeight => p * (0.5 + 0.5 * s),
        MaskMode::Subtract | MaskMode::Height => mask_combine(mode, p, s, 1.0),
    };
    if lifts { alpha } else { alpha.min(p) }
}

const HEIGHT_REACH: f32 = 12.0;

/// Combine brush coverage `v` with a Texture pattern value `t` at `depth` (Brush Settings ›
/// Texture). Where it differs from [`mask_combine`] (still used for the Dual Brush) it follows
/// Photoshop as measured with single dabs over a grey ramp (#3340):
/// - Subtract takes `depth × t` away, so a white pattern removes the most paint.
/// - Color Dodge and Color Burn move the pattern toward their neutral colour as depth falls.
/// - Height treats the pattern as a height field the brush presses into: the paint reaches
///   `12 × depth × v` and fills whatever lies below that, so a low depth paints only the dark
///   valleys, from about 17 % the whole pattern is under the paint, and a brighter pattern
///   takes paint away.
/// - Linear Height is Height, but where the reach stays below the top of the pattern the paint
///   fades with the pattern instead of being cut off.
pub fn texture_combine(mode: MaskMode, v: f32, t: f32, d: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    let r = match mode {
        MaskMode::Subtract => v - d * t,
        MaskMode::ColorDodge => v / (1.0 - d * t).max(1e-3),
        MaskMode::ColorBurn => 1.0 - (1.0 - v) / (1.0 - d + d * t).max(1e-3),
        // Photoshop steps the depth in 1/255ths here, which shows at the lowest depths.
        MaskMode::Height => HEIGHT_REACH * (d * 255.0).round() / 255.0 * v - t,
        MaskMode::LinearHeight => {
            let reach = HEIGHT_REACH * (d * 255.0).round() / 255.0 * v;
            if reach < 1.0 { reach * (1.0 - t) } else { reach - t }
        }
        _ => mask_combine(mode, v, t, d),
    };
    if r.is_finite() { r.clamp(0.0, 1.0) } else { 0.0 }
}

/// A stroke-ready brush: the settings plus prepared tip mips and texture.
#[derive(Clone, Debug)]
pub struct BrushContext {
    pub brush: BrushSettings,
    tip: Option<Arc<Mips>>,
    dual_tip: Option<Arc<Mips>>,
    texture: Option<Arc<PatternImage>>,
    halftone: Option<crate::halftone::HalftoneMask>,
    secondary: Option<Box<BrushContext>>,
    texture_origin: Option<Point>,
    texture_tip: Option<Dab>,
}

fn prepare_pattern(b: &BrushSettings) -> Option<Arc<PatternImage>> {
    let t = &b.texture;
    if !t.enabled {
        return None;
    }
    let mut img = match &t.pattern {
        Pattern::Procedural { style, size, seed } => crate::procedural::pattern(*style, *size, *seed),
        p => match p.bitmap() {
            Some(g) if g.is_valid() => PatternImage { width: g.width as usize, height: g.height as usize, data: g.to_f32() },
            _ => return None,
        },
    };
    for v in &mut img.data {
        *v = t.level(*v);
    }
    Some(Arc::new(img))
}

/// The pixel rectangle `reach` (plus 1 px of anti-aliasing slack) around a dab's centre. The casts
/// saturate and the arithmetic saturates, so a far or non-finite centre or reach from a direct
/// caller gives a (possibly empty) rectangle instead of an `i32` overflow (#977).
pub(crate) fn rect_around(d: &Dab, reach: f32) -> Rect {
    let rr = (reach.ceil() as i32).saturating_add(1);
    let (cx, cy) = (d.center.x.floor() as i32, d.center.y.floor() as i32);
    Rect::new(cx.saturating_sub(rr), cy.saturating_sub(rr), cx.saturating_add(rr).saturating_add(1), cy.saturating_add(rr).saturating_add(1))
}

impl BrushContext {
    pub fn new(brush: &BrushSettings) -> Self {
        let brush = brush.bounded_for_render();
        let mips = |t: &TipShape| match t.bitmap() {
            Some(g) if g.is_valid() => Some(Arc::new(Mips::new(g))),
            _ => None,
        };
        Self {
            texture_origin: None,
            texture_tip: None,
            tip: mips(&brush.tip),
            dual_tip: if brush.dual_brush.enabled { mips(&brush.dual_brush.tip) } else { None },
            texture: prepare_pattern(&brush),
            halftone: crate::halftone::HalftoneMask::new(&brush.halftone),
            secondary: brush.dual_brush.enabled.then(|| brush.dual_brush.resolved_brush(&brush)).flatten().as_ref().map(|b| Box::new(Self::new(b))),
            brush,
        }
    }

    /// Texture value at a document pixel (bilinear, tiled).
    #[inline]
    pub fn texture_at(&self, x: i32, y: i32) -> f32 {
        self.texture_at_point(x as f32 + 0.5, y as f32 + 0.5, self.texture_tip.as_ref())
    }

    fn texture_at_point(&self, mut x: f32, mut y: f32, dab: Option<&Dab>) -> f32 {
        use crate::brush::TextureCoordinateMode;
        let Some(p) = &self.texture else { return 1.0 };
        let diameter;
        match self.brush.texture.coordinate_mode {
            TextureCoordinateMode::CanvasLocked => diameter = self.brush.size,
            TextureCoordinateMode::StrokeLocked => {
                if let Some(origin) = self.texture_origin {
                    x -= origin.x as f32;
                    y -= origin.y as f32;
                }
                diameter = self.brush.size;
            }
            TextureCoordinateMode::TipLocal => {
                if let Some(d) = dab {
                    let dx = x - d.center.x as f32;
                    let dy = -(y - d.center.y as f32);
                    let (sn, cs) = (if self.brush.c3_tip_math { -d.angle } else { d.angle }).sin_cos();
                    let u = (dx * cs + dy * sn) * if d.flip_x { -1.0 } else { 1.0 };
                    let v = (-dx * sn + dy * cs) * if d.flip_y { -1.0 } else { 1.0 };
                    x = u + d.radius;
                    y = (if self.brush.c3_tip_math { -v } else { v }) / d.roundness.max(0.001) + d.radius;
                    diameter = (d.radius * 2.0).max(0.01);
                } else {
                    diameter = self.brush.size;
                }
            }
        }
        // One pattern tile spans `brush diameter × scale` document pixels, so shrinking or
        // growing the brush scales the texture spacing with it instead of leaving a fixed
        // document-space grid that turns a small brush into single blocks of one cell.
        let scale = self.brush.texture.scale.max(0.01);
        let period = diameter.max(0.01) * scale;
        if !(period.is_finite() && period > 0.0) {
            return 1.0;
        }
        // Bilinear wrap: nearest-texel sampling made fractional scales look like square blocks.
        let fx = x / period * p.width.max(1) as f32 - 0.5;
        let fy = y / period * p.width.max(1) as f32 - 0.5;
        p.sample_bilinear_wrap(fx, fy)
    }

    /// Bounding rectangle of a dab (rotated sampled tips need the corner reach).
    pub fn dab_rect(&self, d: &Dab, dual: bool) -> Rect {
        if dual && let Some(ctx) = &self.secondary {
            return ctx.dab_rect(d, false);
        }
        let sampled = if dual { self.dual_tip.is_some() } else { self.tip.is_some() };
        let hardness = if dual {
            if self.brush.dual_brush.hardness_dynamic.is_active() { d.hardness } else { self.brush.dual_brush.hardness }
        } else if self.brush.hardness_dynamic.is_active() || self.brush.pigment.is_some() || self.brush.contour.is_some() {
            d.hardness
        } else {
            self.brush.hardness
        };
        // A computed soft tip paints past its nominal radius (see `tip_shape`).
        let aliased = self.brush.aliased && !dual;
        let reach = if sampled || self.brush.triangle {
            d.radius * std::f32::consts::SQRT_2
        } else if aliased || self.brush.c3_tip_math {
            d.radius + 1.0
        } else {
            crate::tip_reach(d.radius, hardness).max(d.radius)
        };
        rect_around(d, reach)
    }

    /// Rasterise a dab over `rect` into `out` (tip shape × noise × per-tip texture × wet edges × flow).
    /// Wet Edges shapes this one dab; a stroke applies it to its accumulated coverage instead.
    pub fn rasterize(&self, d: &Dab, dual: bool, rect: Rect, out: &mut Vec<f32>) {
        self.rasterize_into(d, dual, rect, out, None);
    }

    /// Circle parameters `(cx, cy, ro, reach2)` for dabs that take the plain round grain-view
    /// fast path. `None` means the generic raster may read the whole dab rectangle, so the chunk
    /// prefetcher must bake every tile it touches instead of pruning to the circle.
    pub(crate) fn round_grain_circle(&self, d: &Dab) -> Option<(f32, f32, f32, f32)> {
        let b = &self.brush;
        if !(b.noise && b.grain.is_some())
            || d.grain_density <= 0.0001
            || b.erase
            || b.c3_tip_math
            || b.triangle
            || b.aliased
            || b.wet_edges
            || b.texture.enabled
            || b.dual_brush.enabled
            || self.tip.is_some()
            || d.angle != 0.0
            || d.proj_scale < 0.999
        {
            return None;
        }
        let hardness = if b.hardness_dynamic.is_active() || b.pigment.is_some() || b.contour.is_some() { d.hardness } else { b.hardness };
        let r = d.radius;
        if !(r.is_finite() && d.roundness.is_finite() && d.alpha.is_finite() && hardness.is_finite() && d.center.x.is_finite() && d.center.y.is_finite()) {
            return None;
        }
        let ro = d.roundness.max(0.5 / r).min(1.0);
        let rm = (r * ro).max(0.5);
        if !rm.is_finite() || rm < SMALL_TIP_RADIUS {
            return None;
        }
        let reach = crate::tip_reach(rm, hardness).max(rm);
        if !reach.is_finite() {
            return None;
        }
        Some((d.center.x as f32, d.center.y as f32, ro, (reach + 0.5) * (reach + 0.5)))
    }

    /// A dab the fused round path can draw directly into the coverage tiles. Requires the plain round
    /// tip used by ordinary and wet-edge strokes (no bitmap tip, texture, grain, scatter, tilt or dual).
    fn round_batch_dab(&self, d: &Dab) -> Option<RoundDab> {
        let b = &self.brush;
        if b.erase
            || b.c3_tip_math
            || b.triangle
            || b.aliased
            || b.noise
            || b.grain.is_some()
            || self.tip.is_some()
            || b.texture.enabled
            || b.dual_brush.enabled
            || d.angle != 0.0
            || d.proj_scale < 0.999
            || (d.roundness - 1.0).abs() > 1e-6
        {
            return None;
        }
        let wet = b.wet_edge.as_ref().filter(|w| b.wet_edges && w.outline == WetOutline::Stroke).map(|_| d.wet_edge);
        let hardness = if b.hardness_dynamic.is_active() || b.pigment.is_some() || b.contour.is_some() { d.hardness } else { b.hardness };
        let ro = d.roundness.max(0.5 / d.radius).min(1.0);
        let rm = (d.radius * ro).max(0.5);
        if rm < SMALL_TIP_RADIUS {
            return None;
        }
        let reach = crate::tip_reach(rm, hardness).max(rm);
        if !d.center.x.is_finite() || !d.center.y.is_finite() || ![rm, hardness, d.alpha].iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(RoundDab {
            rect: rect_around(d, reach),
            cx: d.center.x as f32,
            cy: d.center.y as f32,
            rm,
            reach2: (reach + 0.5) * (reach + 0.5),
            hardness,
            alpha: d.alpha,
            ceil: d.opacity,
            wet,
        })
    }

    /// [`rasterize`](Self::rasterize); with `depth`, Wet Edges is left out of `out` and each
    /// painted pixel's depth inside the dab (`1 − rn`) goes to `depth`, for the stroke to apply it.
    pub fn rasterize_into(&self, d: &Dab, dual: bool, rect: Rect, out: &mut Vec<f32>, depth: Option<&mut Vec<f32>>) {
        self.rasterize_into_cached(d, dual, rect, out, depth, None, true);
    }

    /// [`rasterize_into`](Self::rasterize_into) with a per-stroke grain memo. The renderer passes
    /// its cache here; direct callers keep the uncached path.
    pub fn rasterize_into_cached(
        &self,
        d: &Dab,
        dual: bool,
        rect: Rect,
        out: &mut Vec<f32>,
        mut depth: Option<&mut Vec<f32>>,
        grain_cache: Option<(&mut GrainCache, &mut GrainField)>,
        row_parallel: bool,
    ) {
        if dual && let Some(ctx) = &self.secondary {
            ctx.rasterize_into_cached(d, false, rect, out, depth, grain_cache, row_parallel);
            return;
        }
        let (w, h) = (rect.width() as usize, rect.height() as usize);
        if let Some(dp) = depth.as_deref_mut() {
            dp.clear();
            dp.resize(w * h, 0.0);
        }
        let b = &self.brush;
        let hardness = if dual {
            if b.dual_brush.hardness_dynamic.is_active() { d.hardness } else { b.dual_brush.hardness }
        } else if b.hardness_dynamic.is_active() || b.pigment.is_some() || b.contour.is_some() {
            d.hardness
        } else {
            b.hardness
        };
        let mips = if dual { self.dual_tip.as_deref() } else { self.tip.as_deref() };
        let aliased = b.aliased && !dual;
        let wet_settings = if dual {
            b.dual_brush.wet_edges.then_some(b.dual_brush.wet_edge.as_ref()).flatten()
        } else {
            b.wet_edges.then_some(b.wet_edge.as_ref()).flatten()
        };
        let single_wet = wet_settings.filter(|w| !b.erase && w.outline == WetOutline::Single);
        let grain = if dual { b.dual_brush.grain.as_ref() } else { b.noise.then_some(b.grain.as_ref()).flatten() };
        let grain_field = match (grain, grain_cache) {
            (Some(g), Some((cache, field))) if d.grain_density > 0.0001 => {
                if !field.covers(g, rect.x0, rect.y0, w, h) {
                    // A lone round dab only samples the tiles its reach touches: prefetch (and
                    // view) just the circle instead of baking the bounding rectangle's corners.
                    if depth.is_none()
                        && let Some((cx, cy, ro, reach2)) = self.round_grain_circle(d)
                    {
                        let rr = reach2.sqrt() + 3.0;
                        let pref_reach2 = rr * rr;
                        let mut keys: Vec<(i32, i32)> = Vec::new();
                        crate::material::round_circle_tiles(cx, cy, ro, pref_reach2, (0, 0), rect.x0, rect.y0, w, h, &mut keys);
                        if g.mask_amount() > 0.0001 {
                            crate::material::round_circle_tiles(
                                cx,
                                cy,
                                ro,
                                pref_reach2,
                                (crate::material::GRAIN_MASK_DX, crate::material::GRAIN_MASK_DY),
                                rect.x0,
                                rect.y0,
                                w,
                                h,
                                &mut keys,
                            );
                        }
                        let n = keys.len();
                        cache.prefetch_and_fill_views(g, &keys, &[(true, rect.x0, rect.y0, w, h)], std::slice::from_mut(field), n);
                    } else {
                        field.fill(cache, g, rect.x0, rect.y0, w, h);
                    }
                }
                Some(&*field)
            }
            _ => None,
        };
        let noise = b.noise && b.grain.is_none() && !dual;
        let tex_tip = !dual && b.texture.enabled && b.texture.each_tip && self.texture.is_some();
        let (cx, cy) = if aliased { grid_center(d.center.x, d.center.y, 2.0 * d.radius) } else { (d.center.x as f32, d.center.y as f32) };
        let (sn, cs) = (if b.c3_tip_math { -d.angle } else { d.angle }).sin_cos();
        let (fx, fy) = (if d.flip_x { -1.0 } else { 1.0 }, if d.flip_y { -1.0 } else { 1.0 });
        // Brush Projection: stretch the sampling coordinates along the tilt direction, which
        // foreshortens the tip there by `proj_scale`.
        let proj = (!dual && d.proj_scale < 0.999).then(|| {
            let (ps, pc) = d.proj_angle.sin_cos();
            (pc, ps, 1.0 / d.proj_scale.max(0.05) - 1.0)
        });
        let r = d.radius;
        let ro = if b.c3_tip_math { d.roundness.max(0.01) } else { d.roundness.max(0.5 / r).min(1.0) };
        let rm = (r * ro).max(0.5);
        let reach = if b.c3_tip_math {
            rm + 1.0
        } else if aliased || mips.is_some() {
            rm
        } else {
            crate::tip_reach(rm, hardness).max(rm)
        };
        let reach2 = (reach + 0.5) * (reach + 0.5);
        // Sampled-tip mapping.
        let (level, inv_scale, tw, th) = match mips {
            Some(m) => {
                let (w0, h0, _) = &m.levels[0];
                let big = *w0.max(h0) as f32;
                (m.level_for(2.0 * r * ro.max(0.25)), big / (2.0 * r), *w0 as f32, *h0 as f32)
            }
            None => (0, 1.0, 1.0, 1.0),
        };
        // Keep local Y up for bitmap sampling; C3 angles turn clockwise on the screen.
        let to_tip = |dx: f32, dy: f32| {
            let (mut ux, mut uy) = (dx, -dy);
            if let Some((ax, ay, k)) = proj {
                let t = (ux * ax + uy * ay) * k;
                ux += t * ax;
                uy += t * ay;
            }
            ((ux * cs + uy * sn) * fx, (-ux * sn + uy * cs) * fy)
        };
        // A tip a few pixels across takes each pixel's covered area (a 4×4 grid inside it):
        // sampling only the pixel centre made a tiny dab's total coverage swing with its sub-pixel
        // position, and thin lines beaded.
        let small = mips.is_none() && !aliased && if b.c3_tip_math { r * 2.0 < 5.0 } else { rm < SMALL_TIP_RADIUS };
        let small_reach2 = (reach + 0.75) * (reach + 0.75);
        // Keep ordinary computed tips separate from the feature loop, so their dense rows
        // can be vectorised without the per-pixel sampled-mask and stroke-depth branches.
        let plain_round = !(b.c3_tip_math
            || mips.is_some()
            || b.triangle
            || small
            || (aliased && b.square)
            || noise
            || grain.is_some()
            || tex_tip
            || single_wet.is_some())
            && depth.is_none()
            && proj.is_none()
            && d.angle == 0.0
            && d.radius.is_finite()
            && d.roundness.is_finite()
            && rm.is_finite()
            && cx.is_finite()
            && cy.is_finite()
            && hardness.is_finite()
            && d.alpha.is_finite()
            && w > 0;
        // Plain computed round tip with the cached procedural grain field: the hot path for
        // grainy brushes. Same pixel maths as the generic loop below, with the tip shape hoisted
        // and the grain overlay read straight from the pre-filled field.
        let plain_grain = grain_field.is_some()
            && !(b.c3_tip_math
                || mips.is_some()
                || b.triangle
                || small
                || aliased
                || noise
                || tex_tip
                || single_wet.is_some())
            && depth.is_none()
            && proj.is_none()
            && d.angle == 0.0
            && d.radius.is_finite()
            && d.roundness.is_finite()
            && rm.is_finite()
            && cx.is_finite()
            && cy.is_finite()
            && hardness.is_finite()
            && d.alpha.is_finite()
            && w > 0;
        // Plain sampled (bitmap) tip with no extra features: hoist the bilinear mapping out of the
        // per-pixel feature loop so large square/concrete tips stay fast enough for live strokes.
        let plain_sampled = mips.is_some()
            && !(b.c3_tip_math
                || b.triangle
                || small
                || aliased
                || noise
                || grain.is_some()
                || tex_tip
                || single_wet.is_some())
            && depth.is_none()
            && proj.is_none()
            && d.angle == 0.0
            && !d.flip_x
            && !d.flip_y
            && d.radius.is_finite()
            && d.roundness.is_finite()
            && rm.is_finite()
            && cx.is_finite()
            && cy.is_finite()
            && d.alpha.is_finite()
            && w > 0;
        // Sampled (bitmap) tips under any affine transform (rotation, flip, roundness, projection)
        // and with per-pixel features still use one linear look-up per pixel instead of rebuilding
        // the transform and bounds-checking all four bilinear taps in the generic feature loop.
        let single_eval = single_wet.map(|ws| ws.raster_eval(d.wet_edge));
        let sampled_affine = mips.is_some()
            && !b.triangle
            && !(aliased && b.square)
            && !small
            && d.radius.is_finite()
            && d.roundness.is_finite()
            && rm.is_finite()
            && cx.is_finite()
            && cy.is_finite()
            && ro.is_finite()
            && ro > 0.0
            && d.alpha.is_finite()
            && w > 0
            // Large live dabs take the affine sampler, whose reassociated transform differs by
            // < 1e-5; tiny oracle-tested dabs stay on the exact scalar path.
            && w * h >= 4096;
        // The fast paths overwrite every pixel of `out`, so they reuse the scratch buffer without
        // zero-filling it; only the generic loop relies on cleared zeros.
        if !(plain_round || plain_grain || plain_sampled || sampled_affine) || out.len() != w * h {
            out.clear();
            out.resize(w * h, 0.0);
        }
        if plain_round {
            rasterize_round(d, rect, out, hardness, aliased, row_parallel);
            return;
        }
        if plain_sampled
            && let Some(m) = mips
        {
            rasterize_plain_sampled(m, level, inv_scale, tw, th, cx, cy, ro, rect, out, d.alpha, row_parallel);
            return;
        }
        if plain_grain
            && let Some(f) = grain_field
        {
            match f.view() {
                Some(view) => rasterize_round_grain_view(cx, cy, rm, ro, reach2, hardness, d, rect, out, view, row_parallel),
                None => rasterize_round_grain(cx, cy, rm, ro, reach2, hardness, d, rect, out, f, row_parallel),
            }
            return;
        }
        if sampled_affine
            && let Some(m) = mips
        {
            let (ux, vx) = to_tip(1.0, 0.0);
            let (uy, vy) = to_tip(0.0, 1.0);
            // C3 always samples the full-resolution level and clamps its coordinates.
            let (sel_level, sel_wl, sel_hl) = if b.c3_tip_math {
                (0, m.levels[0].0, m.levels[0].1)
            } else {
                let (lw, lh, _) = m.levels[level];
                (level, lw, lh)
            };
            let params = SampledAffine {
                m,
                level: sel_level,
                inv_scale,
                tw,
                th,
                cx,
                cy,
                ro,
                wl: sel_wl,
                hl: sel_hl,
                alpha: d.alpha,
                hardness,
                ux,
                uy,
                vx,
                vy,
                c3: b.c3_tip_math,
                noise,
                grain_field,
                grain,
                tex_ctx: tex_tip.then_some(self),
                tex_dab: d,
                single_eval,
                aliased,
                rect,
                out,
                depth: depth.as_deref_mut(),
                row_parallel,
            };
            rasterize_sampled_affine(params);
            return;
        }
        // Plain large triangle tips: clip each row to the three half-planes so the feature loop
        // only visits the triangle's ~1/4 of its bounding box, instead of all four million pixels.
        let plain_triangle = b.triangle
            && !small
            && !aliased
            && !b.c3_tip_math
            && !noise
            && grain_field.is_none()
            && grain.is_none()
            && !tex_tip
            && single_eval.is_none()
            && depth.is_none()
            && d.radius.is_finite()
            && d.roundness.is_finite()
            && rm.is_finite()
            && cx.is_finite()
            && cy.is_finite()
            && ro.is_finite()
            && ro > 0.0
            && d.alpha.is_finite()
            && w * h >= 4096;
        if plain_triangle {
            let (ux, vx) = to_tip(1.0, 0.0);
            let (uy, vy) = to_tip(0.0, 1.0);
            let r = d.radius.max(0.1);
            let ro2 = ro.max(1e-6);
            let dx0 = rect.x0 as f32 + 0.5 - cx;
            let render_tri = |yy: usize, row: &mut [f32]| {
                row.fill(0.0);
                let y = rect.y0 + yy as i32;
                let dy = y as f32 + 0.5 - cy;
                // u(x) = u0 + ux*dx, v(x) = v0 + vx*dx; half-plane inequalities are linear in x.
                let u0 = ux * dx0 + uy * dy;
                let v0 = vx * dx0 + vy * dy;
                let qx0 = u0 / r;
                let qx1 = ux / r;
                let qy0 = -v0 / (r * ro2);
                let qy1 = -vx / (r * ro2);
                // e1 = qy + 1 - 2*qx; e3 = qy + 2*qx + 1; e2 = 1 - qy; all > 0.
                let e1a = qy0 + 1.0 - 2.0 * qx0;
                let e1b = qy1 - 2.0 * qx1;
                let e2a = 1.0 - qy0;
                let e2b = -qy1;
                let e3a = qy0 + 2.0 * qx0 + 1.0;
                let e3b = qy1 + 2.0 * qx1;
                let mut lo = 0.0f64;
                let mut hi = (w - 1) as f64;
                for (a, b) in [(e1a, e1b), (e2a, e2b), (e3a, e3b)] {
                    if b == 0.0 {
                        if a <= 0.0 {
                            return;
                        }
                    } else {
                        let t = (-a as f64) / (b as f64);
                        if b > 0.0 {
                            lo = lo.max(t);
                        } else {
                            hi = hi.min(t);
                        }
                    }
                }
                if lo > hi {
                    return;
                }
                let x0 = (lo.floor() as isize - 1).clamp(0, w as isize) as usize;
                let x1 = (hi.ceil() as isize + 2).clamp(0, w as isize) as usize;
                for xx in x0..x1 {
                    let dx = dx0 + xx as f32;
                    let u = ux * dx + uy * dy;
                    let v = vx * dx + vy * dy;
                    let val = triangle_mask(u, v, r, ro2, hardness, false);
                    if val > 0.0 {
                        row[xx] = val * d.alpha;
                    }
                }
            };
            if row_parallel && h > 1 && w * h >= 4096 {
                out.par_chunks_mut(w).enumerate().for_each(|(yy, row)| render_tri(yy, row));
            } else {
                for yy in 0..h {
                    render_tri(yy, &mut out[yy * w..(yy + 1) * w]);
                }
            }
            return;
        }
        // The single-dab Wet Edges outline (Photoshop / Watercolor / Watercolor 2) is a plain
        // computed round tip shaped by two smooth curves: keep it out of the generic feature loop.
        if single_wet.is_some()
            && !(b.c3_tip_math
                || mips.is_some()
                || b.triangle
                || small
                || aliased
                || noise
                || grain.is_some()
                || tex_tip)
            && proj.is_none()
            && d.angle == 0.0
            && d.radius.is_finite()
            && d.roundness.is_finite()
            && rm.is_finite()
            && cx.is_finite()
            && cy.is_finite()
            && hardness.is_finite()
            && d.alpha.is_finite()
            && w > 0
            && let Some(dp) = depth.as_deref_mut()
            && let Some(ws) = single_wet
        {
            let eval = ws.raster_eval(d.wet_edge);
            rasterize_round_single_wet(
                RoundWetDab { cx, cy, rm, ro, reach2, hardness, alpha: d.alpha },
                rect,
                out,
                dp,
                &eval,
            );
            return;
        }
        let render_row = |yy: usize, out_row: &mut [f32], mut depth_row: Option<&mut [f32]>| {
            let y = rect.y0 + yy as i32;
            let dy = y as f32 + 0.5 - cy;
            for xx in 0..w {
                let x = rect.x0 + xx as i32;
                let dx = x as f32 + 0.5 - cx;
                let (u, v) = to_tip(dx, dy);
                let (mut val, rn) = match mips {
                    _ if b.triangle => {
                        let value = if small {
                            let mut sum = 0.0;
                            for sy in SUBPIXEL {
                                for sx in SUBPIXEL {
                                    let (su, sv) = to_tip(dx + sx, dy + sy);
                                    sum += triangle_mask(su, sv, r, ro, hardness, true);
                                }
                            }
                            sum / (SUBPIXEL.len() * SUBPIXEL.len()) as f32
                        } else {
                            triangle_mask(u, v, r, ro, hardness, false)
                        };
                        (if aliased { if value >= 0.5 { 1.0 } else { 0.0 } } else { value }, 1.0 - value)
                    }
                    // Block: the whole-pixel square, hard (the Eraser's Block mode).
                    _ if aliased && b.square => {
                        if dx.abs() >= r || dy.abs() >= r {
                            continue;
                        }
                        (1.0, 0.0)
                    }
                    None if small => {
                        let d2 = (u * ro).powi(2) + v * v;
                        if d2 >= small_reach2 {
                            continue;
                        }
                        let mut sum = 0.0;
                        for sy in SUBPIXEL {
                            for sx in SUBPIXEL {
                                let (su, sv) = to_tip(dx + sx, dy + sy);
                                let sd = ((su * ro).powi(2) + sv * sv).sqrt();
                                // Each sample takes the tip's own edge, so the covered area
                                // changes smoothly with the dab's position.
                                sum += if b.c3_tip_math { c3_tip_falloff(sd / ro, r, hardness, true) } else { tip_falloff(sd, rm, hardness) };
                            }
                        }
                        (sum / (SUBPIXEL.len() * SUBPIXEL.len()) as f32, d2.sqrt() / rm)
                    }
                    None => {
                        let d2 = (u * ro).powi(2) + v * v;
                        if d2 >= reach2 {
                            continue;
                        }
                        let dd = d2.sqrt();
                        let val = if aliased {
                            if dd <= rm { 1.0 } else { 0.0 }
                        } else if b.c3_tip_math {
                            c3_tip_falloff(dd / ro, r, hardness, false)
                        } else {
                            dab_coverage(dd, rm, hardness)
                        };
                        (val, dd / rm)
                    }
                    Some(m) => {
                        let (px, py) = (u * inv_scale + tw / 2.0, -(v / ro) * inv_scale + th / 2.0);
                        if px < -1.0 || py < -1.0 || px > tw + 1.0 || py > th + 1.0 {
                            continue;
                        }
                        let s = if b.c3_tip_math { c3_sampled_mask(m, px / tw, py / th, hardness) } else { m.sample_clamped(level, px / tw, py / th) };
                        let val = if aliased { if s >= 0.5 { 1.0 } else { 0.0 } } else { s };
                        (val, 1.0 - s)
                    }
                };
                if val <= 0.0 {
                    continue;
                }
                if noise && val < 1.0 {
                    let n = hash2(x, y, NOISE_SALT);
                    let hard = if n < val { 1.0 } else { 0.0 };
                    val += (hard - val) * 0.7;
                }
                if let Some(f) = grain_field {
                    val = f.alpha_at(val, d.grain_density, yy * w + xx);
                } else if let Some(g) = grain {
                    val = g.alpha(val, d.grain_density, x, y);
                }
                let single_edge = single_eval.as_ref().map(|e| e.edge(val, rn));
                if let (Some(e), Some(edge)) = (single_eval.as_ref(), single_edge) {
                    val = e.alpha(val, edge);
                }
                if tex_tip {
                    val = b.texture.combine(val, self.texture_at_point(x as f32 + 0.5, y as f32 + 0.5, Some(d)), d.depth);
                }
                if let Some(dp) = depth_row.as_deref_mut() {
                    dp[xx] = single_edge.unwrap_or_else(|| (1.0 - rn).clamp(0.0, 1.0));
                }
                out_row[xx] = val * d.alpha;
            }
        };
        if w == 0 {
            return;
        }
        if row_parallel && h > 1 && w * h >= 4096 {
            match depth.as_deref_mut() {
                Some(dp) => out.par_chunks_mut(w).zip(dp.par_chunks_mut(w)).enumerate().for_each(|(yy, (row, drow))| render_row(yy, row, Some(drow))),
                None => out.par_chunks_mut(w).enumerate().for_each(|(yy, row)| render_row(yy, row, None)),
            }
        } else {
            match depth.as_deref_mut() {
                Some(dp) => {
                    for yy in 0..h {
                        render_row(yy, &mut out[yy * w..(yy + 1) * w], Some(&mut dp[yy * w..(yy + 1) * w]));
                    }
                }
                None => {
                    for yy in 0..h {
                        render_row(yy, &mut out[yy * w..(yy + 1) * w], None);
                    }
                }
            }
        }
    }

    /// One dab's dense footprint (for the sequential retouch tools).
    pub fn footprint(&self, d: &Dab, index: usize) -> Footprint {
        let rect = self.dab_rect(d, false);
        let mut cov = Vec::new();
        self.rasterize(d, false, rect, &mut cov);
        Footprint { dab: *d, index, rect, cov }
    }

    /// [`footprint`](Self::footprint) reusing `out`'s coverage buffer when its size already fits:
    /// large live dabs (a 2000 px tip) avoid allocating and zero-filling tens of megabytes per dab.
    pub fn footprint_into(&self, d: &Dab, index: usize, out: &mut Footprint) {
        let rect = self.dab_rect(d, false);
        let mut cov = std::mem::take(&mut out.cov);
        self.rasterize(d, false, rect, &mut cov);
        out.dab = *d;
        out.index = index;
        out.rect = rect;
        out.cov = cov;
    }

    /// Stroke-level masks applied to accumulated coverage `c` at a pixel.
    #[inline]
    pub fn stroke_mask(&self, c: f32, dual: Option<f32>, x: i32, y: i32) -> f32 {
        self.stroke_mask_wet(c, dual, x, y)
    }

    /// [`stroke_mask`](Self::stroke_mask) with Wet Edges from the stroke's material at the pixel.
    #[inline]
    pub fn stroke_mask_wet(&self, c: f32, dual: Option<f32>, x: i32, y: i32) -> f32 {
        let b = &self.brush;
        if let Some(ctx) = &self.secondary {
            let p = c * b.opacity * b.dual_brush.primary_strength;
            let mut secondary = dual.unwrap_or(0.0) * b.dual_brush.secondary_strength;
            if ctx.texture.is_some() && !ctx.brush.texture.each_tip {
                secondary = ctx.brush.texture.combine(secondary, ctx.texture_at(x, y), ctx.brush.texture.depth.clamp(0.0, 1.0));
            }
            if let Some(h) = &ctx.halftone {
                secondary = h.apply(secondary, x, y);
            }
            let mut result = dual_blend(b.dual_brush.mode, p, secondary);
            if self.texture.is_some() && !b.texture.each_tip {
                result = b.texture.combine(result, self.texture_at(x, y), b.texture.depth.clamp(0.0, 1.0));
            }
            if let Some(h) = &self.halftone {
                result = h.apply(result, x, y);
            }
            return result;
        }
        let c = c * b.dual_brush.primary_strength.clamp(0.0, 1.0);
        let mut m = c;
        if let Some(dv) = dual {
            m = mask_combine(b.dual_brush.mode, m, dv, (b.dual_brush.opacity * b.dual_brush.secondary_strength).clamp(0.0, 1.0));
        }
        if self.texture.is_some() && !b.texture.each_tip {
            m = b.texture.combine(m, self.texture_at(x, y), b.texture.depth.clamp(0.0, 1.0));
        }
        if let Some(h) = &self.halftone {
            // Brush opacity is the halftone's tone (as the adjustment layer's pixel tone): mid
            // opacity prints partial dots, full opacity prints solid ink. The outer composite must
            // not multiply opacity a second time when the screen is active.
            m = h.apply(m * b.opacity.clamp(0.0, 1.0), x, y);
        }
        m
    }
}

// ---------------------------------------------------------------------------
// Sparse stroke buffer
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct CovTile {
    cov: Vec<f32>,
    /// Wet Edges: the deepest any dab reaches each pixel (`1 − rn` of the nearest dab), empty
    /// without Wet Edges. The stroke's interior is deep, its rim shallow, whatever the dabs' overlap.
    depth: Vec<f32>,
    /// Premultiplied native colour channels (`nc` per pixel), empty without per-dab colour.
    col: Vec<f32>,
    /// Per-pixel resolved wet parameters and single-dab edge weight.
    material: Vec<[f32; 5]>,
    pigment: Vec<[f32; 4]>,
    pigment_settings: Vec<crate::pigment_material::ResolvedPigment>,
    pigment_motion: Vec<[f32; 2]>,
    saturation: Vec<[f32; 2]>,
}

/// A sparse tiled coverage (+ optional colour) buffer.
#[derive(Clone, Debug, Default)]
pub struct CoverageMap {
    tiles: HashMap<(i32, i32), CovTile>,
    nc: usize,
    bounds: Rect,
    dirty: HashSet<(i32, i32)>,
}

/// A [`CoverageMap::get`] sampler that keeps the last 64² tile it looked at. Wet Edges' Watercolor 2
/// stencil takes 48 bilinear taps per pixel, nearly all inside the same tile; this turns the
/// per-tap `HashMap` lookup into one comparison.
struct TileSampler<'a> {
    map: &'a CoverageMap,
    key: (i32, i32),
    tile: Option<&'a CovTile>,
}
impl<'a> TileSampler<'a> {
    #[inline]
    fn new(map: &'a CoverageMap) -> Self {
        Self { map, key: (i32::MIN, i32::MIN), tile: None }
    }
    #[inline]
    fn tile(&mut self, x: i32, y: i32) -> Option<&'a CovTile> {
        let (tx, ty) = (x.div_euclid(COV_TILE), y.div_euclid(COV_TILE));
        if (tx, ty) != self.key {
            self.key = (tx, ty);
            self.tile = self.map.tiles.get(&self.key);
        }
        self.tile
    }
    #[inline]
    fn get(&mut self, x: i32, y: i32) -> f32 {
        let (tx, ty) = (x.div_euclid(COV_TILE), y.div_euclid(COV_TILE));
        self.tile(x, y).map_or(0.0, |t| t.cov[((y - ty * COV_TILE) * COV_TILE + (x - tx * COV_TILE)) as usize])
    }
    #[inline]
    fn material_at(&mut self, x: i32, y: i32) -> (ResolvedWet, f32) {
        let (tx, ty) = (x.div_euclid(COV_TILE), y.div_euclid(COV_TILE));
        let i = ((y - ty * COV_TILE) * COV_TILE + (x - tx * COV_TILE)) as usize;
        let m = self.tile(x, y).and_then(|t| t.material.get(i)).copied().unwrap_or(EMPTY_MATERIAL);
        (
            ResolvedWet { strength: m[0], width: m[1], stamp_width: m[2], internal_opacity: m[4] },
            m[3],
        )
    }
}

/// Dense coverage patch (tile rectangle plus the Watercolor 2 stencil's reach) so the 48 bilinear
/// taps per pixel read a flat slice instead of going through tile lookups.
struct CovPatch {
    x0: i32,
    y0: i32,
    w: usize,
    h: usize,
    data: Vec<f32>,
}
impl CovPatch {
    fn default_empty() -> Self {
        Self { x0: 0, y0: 0, w: 0, h: 0, data: Vec::new() }
    }
    fn build(&mut self, cov: &CoverageMap, tr: Rect) {
        // Max stencil offset: 3 * (1 + 5 * 1.5) / 3 = 8.5 px, plus the bilinear +1 tap.
        const HALO: i32 = 11;
        let x0 = tr.x0 - HALO;
        let y0 = tr.y0 - HALO;
        let w = (tr.width() + 2 * HALO as u32) as usize;
        let h = (tr.height() + 2 * HALO as u32) as usize;
        self.x0 = x0;
        self.y0 = y0;
        self.w = w;
        self.h = h;
        self.data.clear();
        self.data.resize(w * h, 0.0);
        for y in y0..y0 + h as i32 {
            let ty = y.div_euclid(COV_TILE);
            let row_in_tile = (y - ty * COV_TILE) as usize * COV_TILE as usize;
            let mut x = x0;
            let x1 = x0 + w as i32;
            while x < x1 {
                let tx = x.div_euclid(COV_TILE);
                let end = x1.min((tx + 1) * COV_TILE);
                let len = (end - x) as usize;
                let dst = (y - y0) as usize * w + (x - x0) as usize;
                if let Some(tile) = cov.tiles.get(&(tx, ty)) {
                    let src = row_in_tile + (x - tx * COV_TILE) as usize;
                    self.data[dst..dst + len].copy_from_slice(&tile.cov[src..src + len]);
                }
                x = end;
            }
        }
    }
}

struct AccTileParams<'a> {
    rect: Rect,
    vals: &'a [f32],
    ceil: f32,
    color: Option<(&'a [f32], bool)>,
    depth: Option<&'a [f32]>,
    wet: Option<(ResolvedWet, Option<f32>)>,
    saturation: Option<(f32, f32, f32, PixelFormat)>,
    nc: usize,
}

/// One dab's contribution to a chunk-level accumulation batch (simple strokes only).
struct AccumJob<'a> {
    rect: Rect,
    vals: &'a [f32],
    ceil: f32,
    depth: Option<&'a [f32]>,
    wet: Option<(ResolvedWet, Option<f32>)>,
    /// Per-dab native colour (Color Dynamics / per-tip colour), uniform across the dab.
    color: Option<[f32; 4]>,
}

/// A plain round dab whose coverage can be evaluated while accumulating, with no scratch buffer.
struct RoundDab {
    rect: Rect,
    cx: f32,
    cy: f32,
    rm: f32,
    reach2: f32,
    hardness: f32,
    alpha: f32,
    ceil: f32,
    /// Wet Edges material per dab; `None` for plain round strokes, which need no depth/material tiles.
    wet: Option<ResolvedWet>,
}

fn accumulate_round_tile(tile: &mut CovTile, tr: Rect, d: &RoundDab) {
    let (tx, ty) = (tr.x0.div_euclid(COV_TILE), tr.y0.div_euclid(COV_TILE));
    let (r0, s) = crate::tip_shape(d.rm, d.hardness);
    let reach_cut = crate::tip_reach(d.rm, d.hardness).max(d.rm) + 0.5;
    let wet = d.wet;
    let want_depth = wet.is_some() && !tile.depth.is_empty();
    let want_material = wet.is_some() && !tile.material.is_empty();
    let tile_x0 = tx * COV_TILE;
    let tile_y0 = ty * COV_TILE;
    for y in tr.y0..tr.y1 {
        let dy = y as f32 + 0.5 - d.cy;
        let dy2 = dy * dy;
        if dy2 >= d.reach2 {
            continue;
        }
        // Only the circle's span in this 64 px row can carry coverage; the corners stay zero.
        let (xa, xb) = if d.cx.abs() > 1_000_000.0 || d.cy.abs() > 1_000_000.0 {
            (tr.x0, tr.x1)
        } else {
            let half = (d.reach2 - dy2).max(0.0).sqrt();
            let xa = ((d.cx - half - 0.5).floor() as i32 - 1).max(tr.x0);
            let xb = ((d.cx + half - 0.5).ceil() as i32 + 1).min(tr.x1);
            (xa, xb)
        };
        if xa >= xb {
            continue;
        }
        let trow = ((y - tile_y0) * COV_TILE) as usize;
        for x in xa..xb {
            let dx = x as f32 + 0.5 - d.cx;
            let dist2 = dx * dx + dy2;
            if dist2 >= d.reach2 {
                continue;
            }
            let dist = dist2.sqrt();
            if dist >= reach_cut {
                continue;
            }
            let fall = if dist <= r0 {
                1.0
            } else {
                let q = (dist - r0) / s;
                crate::soft_exp(q * q)
            };
            let v = fall * d.alpha;
            if v <= 0.0 {
                continue;
            }
            let ti = trow + (x - tile_x0) as usize;
            if want_depth {
                let depth = (1.0 - dist / d.rm).clamp(0.0, 1.0);
                let slot = &mut tile.depth[ti];
                *slot = slot.max(depth);
            }
            let c = tile.cov[ti];
            let nv = if d.ceil > c { c + v * (d.ceil - c) } else { c };
            if want_material {
                let w = wet.unwrap_or_default();
                let incoming = [w.strength, w.width, w.stamp_width, 0.0, w.internal_opacity];
                let weight = if nv > 0.0 { (nv - c) / nv } else { 0.0 };
                let slot = &mut tile.material[ti];
                for (dst, src) in slot.iter_mut().zip(incoming) {
                    *dst += (src - *dst) * weight;
                }
            }
            tile.cov[ti] = nv;
        }
    }
}

/// SIMD version of the plain round-dab tile accumulation (no Wet Edges depth/material).
struct AccumRoundTile<'a> {
    cov: &'a mut [f32],
    tile_x0: i32,
    tile_y0: i32,
    tr: Rect,
    cx: f32,
    cy: f32,
    r0: f32,
    s: f32,
    reach2: f32,
    reach_cut: f32,
    alpha: f32,
    ceil: f32,
}

impl pulp::WithSimd for AccumRoundTile<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        let lanes = S::F32_LANES;
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let c64 = simd.splat_f32s(64.0);
        let v_cx = simd.splat_f32s(self.cx);
        let v_r0 = simd.splat_f32s(self.r0);
        let v_s = simd.splat_f32s(self.s);
        let v_alpha = simd.splat_f32s(self.alpha);
        let v_ceil = simd.splat_f32s(self.ceil);
        let v_reach2 = simd.splat_f32s(self.reach2);
        let v_reach_cut = simd.splat_f32s(self.reach_cut);
        let mut off_arr = [0.0f32; 16];
        for (j, o) in off_arr.iter_mut().enumerate().take(lanes) {
            *o = j as f32;
        }
        let offs = S::as_simd_f32s(&off_arr[..lanes]).0[0];
        let (tile_x0, tile_y0) = (self.tile_x0, self.tile_y0);
        let cov = self.cov;
        for y in self.tr.y0..self.tr.y1 {
            let dy = y as f32 + 0.5 - self.cy;
            let dy2 = dy * dy;
            if dy2 >= self.reach2 {
                continue;
            }
            let (xa, xb) = if self.cx.abs() > 1_000_000.0 || self.cy.abs() > 1_000_000.0 {
                (self.tr.x0, self.tr.x1)
            } else {
                let half = (self.reach2 - dy2).max(0.0).sqrt();
                let xa = ((self.cx - half - 0.5).floor() as i32 - 1).max(self.tr.x0);
                let xb = ((self.cx + half - 0.5).ceil() as i32 + 1).min(self.tr.x1);
                (xa, xb)
            };
            if xa >= xb {
                continue;
            }
            let trow = ((y - tile_y0) * COV_TILE) as usize;
            let v_dy2 = simd.splat_f32s(dy2);
            let mut x = xa;
            while x + lanes as i32 <= xb {
                let xf = simd.add_f32s(simd.splat_f32s(x as f32 + 0.5), offs);
                let dx = simd.sub_f32s(xf, v_cx);
                let dist2 = simd.add_f32s(simd.mul_f32s(dx, dx), v_dy2);
                let dist = simd.sqrt_f32s(dist2);
                let in2 = simd.less_than_f32s(dist2, v_reach2);
                let incut = simd.less_than_f32s(dist, v_reach_cut);
                let active = simd.and_m32s(in2, incut);
                let q = simd.div_f32s(simd.sub_f32s(dist, v_r0), v_s);
                let u = simd.mul_f32s(q, q);
                let mut g = simd.sub_f32s(one, simd.div_f32s(u, c64));
                g = simd.max_f32s(simd.min_f32s(g, one), zero);
                for _ in 0..6 {
                    g = simd.mul_f32s(g, g);
                }
                let core = simd.less_than_or_equal_f32s(dist, v_r0);
                let fall = simd.select_f32s(core, one, g);
                let v = simd.select_f32s(active, simd.mul_f32s(fall, v_alpha), zero);
                let idx = trow + (x - tile_x0) as usize;
                let c0 = S::as_simd_f32s(&cov[idx..idx + lanes]).0[0];
                let greater = simd.greater_than_f32s(v_ceil, c0);
                let pos = simd.greater_than_f32s(v, zero);
                let upd = simd.and_m32s(greater, pos);
                let nv = simd.add_f32s(c0, simd.mul_f32s(v, simd.sub_f32s(v_ceil, c0)));
                let out = simd.select_f32s(upd, nv, c0);
                S::as_mut_simd_f32s(&mut cov[idx..idx + lanes]).0[0] = out;
                x += lanes as i32;
            }
            for x in x..xb {
                let dx = x as f32 + 0.5 - self.cx;
                let dist2 = dx * dx + dy2;
                if dist2 >= self.reach2 {
                    continue;
                }
                let dist = dist2.sqrt();
                if dist >= self.reach_cut {
                    continue;
                }
                let fall = if dist <= self.r0 {
                    1.0
                } else {
                    let q = (dist - self.r0) / self.s;
                    crate::soft_exp(q * q)
                };
                let v = fall * self.alpha;
                if v <= 0.0 {
                    continue;
                }
                let ti = trow + (x - tile_x0) as usize;
                let c = cov[ti];
                if self.ceil > c {
                    cov[ti] = c + v * (self.ceil - c);
                }
            }
        }
    }
}

/// Accumulate one dab into one 64² tile. Tiles are disjoint, so a dab's tiles can run in parallel.
fn accumulate_tile(tile: &mut CovTile, tr: Rect, p: &AccTileParams) {
    let w = p.rect.width() as usize;
    let want_col = p.color.is_some() && p.nc > 0;
    let (tx, ty) = (tr.x0.div_euclid(COV_TILE), tr.y0.div_euclid(COV_TILE));
    // Per-dab colour and Wet Edges depth together (Single outline): one tight pass over the
    // tile with every branch hoisted out of the pixel loop.
    if let (Some((colors, true)), Some((wet, single)), Some(depths)) = (p.color, p.wet, p.depth)
        && p.saturation.is_none()
        && want_col
        && tile.cov.len() == (COV_TILE * COV_TILE) as usize
        && tile.col.len() == tile.cov.len() * p.nc
        && tile.material.len() == tile.cov.len()
        && tile.depth.len() == tile.cov.len()
    {
        let single = single.unwrap_or(0.0);
        let wet0 = wet.strength;
        let wet1 = wet.width;
        let wet2 = wet.stamp_width;
        let wet4 = wet.internal_opacity;
        let stride = p.nc;
        let xoff = p.rect.x0;
        let yoff = p.rect.y0;
        let vals = p.vals;
        let ceil = p.ceil;
        let tcov = &mut tile.cov;
        let tdepth = &mut tile.depth;
        let tmat = &mut tile.material;
        let tcol = &mut tile.col;
        for y in tr.y0..tr.y1 {
            let row = (y - yoff) as usize * w + (tr.x0 - xoff) as usize;
            let trow = ((y - ty * COV_TILE) * COV_TILE) as usize;
            for x in tr.x0..tr.x1 {
                let idx = row + (x - tr.x0) as usize;
                let v = vals[idx];
                if v <= 0.0 {
                    continue;
                }
                let ti = trow + (x - tx * COV_TILE) as usize;
                let dv = depths[idx];
                let slot = &mut tdepth[ti];
                *slot = slot.max(dv);
                let c = tcov[ti];
                let nv = if ceil > c { c + v * (ceil - c) } else { c };
                let weight = if nv > 0.0 { (nv - c) / nv } else { 0.0 };
                let m = &mut tmat[ti];
                m[0] += (wet0 - m[0]) * weight;
                m[1] += (wet1 - m[1]) * weight;
                m[2] += (wet2 - m[2]) * weight;
                let edge = single * dv;
                m[3] += (edge - m[3]) * weight;
                m[4] += (wet4 - m[4]) * weight;
                let incoming = nv.min(ceil * v);
                let retained = (nv - incoming).max(0.0);
                let col = &colors[idx * stride..(idx + 1) * stride];
                let q = &mut tcol[ti * stride..(ti + 1) * stride];
                if c > 0.0001 {
                    for i in 0..stride {
                        q[i] = col[i] * incoming + q[i] / c * retained;
                    }
                } else {
                    for i in 0..stride {
                        q[i] = col[i] * incoming;
                    }
                }
                tcov[ti] = nv;
            }
        }
        return;
    }
    // Per-dab uniform colour (Color Dynamics per tip): tight branch-free accumulation of
    // coverage and the three colour channels in one pass.
    if p.depth.is_none()
        && p.wet.is_none()
        && p.saturation.is_none()
        && let Some((colors, false)) = p.color
        && p.nc > 0
        && tile.cov.len() == (COV_TILE * COV_TILE) as usize
        && tile.col.len() == tile.cov.len() * p.nc
    {
        let nc = p.nc;
        let ceil = p.ceil;
        let vals = p.vals;
        let xoff = p.rect.x0;
        let yoff = p.rect.y0;
        let tcov = &mut tile.cov;
        let tcol = &mut tile.col;
        let tile_x0 = tx * COV_TILE;
        let tile_y0 = ty * COV_TILE;
        for y in tr.y0..tr.y1 {
            let vi = (y - yoff) as usize * w + (tr.x0 - xoff) as usize;
            let sw = (tr.x1 - tr.x0) as usize;
            let vs = &vals[vi..vi + sw];
            let ti0 = ((y - tile_y0) * COV_TILE + (tr.x0 - tile_x0)) as usize;
            let cv = &mut tcov[ti0..ti0 + sw];
            // The common 3/4-channel formats are unrolled so the per-pixel channel loop is not a
            // runtime loop; keep the exact `q / c * retained` order for bit-identical results.
            if nc == 3 {
                let (c0, c1, c2) = (colors[0], colors[1], colors[2]);
                let cl = &mut tcol[ti0 * 3..(ti0 + sw) * 3];
                for i in 0..sw {
                    let v = vs[i];
                    if v <= 0.0 {
                        continue;
                    }
                    let c = cv[i];
                    let nv = if ceil > c { c + v * (ceil - c) } else { c };
                    let incoming = nv.min(ceil * v);
                    let retained = (nv - incoming).max(0.0);
                    let o = i * 3;
                    if c > 0.0001 {
                        cl[o] = c0 * incoming + cl[o] / c * retained;
                        cl[o + 1] = c1 * incoming + cl[o + 1] / c * retained;
                        cl[o + 2] = c2 * incoming + cl[o + 2] / c * retained;
                    } else {
                        cl[o] = c0 * incoming;
                        cl[o + 1] = c1 * incoming;
                        cl[o + 2] = c2 * incoming;
                    }
                    cv[i] = nv;
                }
            } else if nc == 4 {
                let (c0, c1, c2, c3) = (colors[0], colors[1], colors[2], colors[3]);
                let cl = &mut tcol[ti0 * 4..(ti0 + sw) * 4];
                for i in 0..sw {
                    let v = vs[i];
                    if v <= 0.0 {
                        continue;
                    }
                    let c = cv[i];
                    let nv = if ceil > c { c + v * (ceil - c) } else { c };
                    let incoming = nv.min(ceil * v);
                    let retained = (nv - incoming).max(0.0);
                    let o = i * 4;
                    if c > 0.0001 {
                        cl[o] = c0 * incoming + cl[o] / c * retained;
                        cl[o + 1] = c1 * incoming + cl[o + 1] / c * retained;
                        cl[o + 2] = c2 * incoming + cl[o + 2] / c * retained;
                        cl[o + 3] = c3 * incoming + cl[o + 3] / c * retained;
                    } else {
                        cl[o] = c0 * incoming;
                        cl[o + 1] = c1 * incoming;
                        cl[o + 2] = c2 * incoming;
                        cl[o + 3] = c3 * incoming;
                    }
                    cv[i] = nv;
                }
            } else {
                for i in 0..sw {
                    let v = vs[i];
                    if v <= 0.0 {
                        continue;
                    }
                    let c = cv[i];
                    let nv = if ceil > c { c + v * (ceil - c) } else { c };
                    let incoming = nv.min(ceil * v);
                    let retained = (nv - incoming).max(0.0);
                    let q = &mut tcol[(ti0 + i) * nc..(ti0 + i + 1) * nc];
                    if c > 0.0001 {
                        for k in 0..nc {
                            q[k] = colors[k] * incoming + q[k] / c * retained;
                        }
                    } else {
                        for k in 0..nc {
                            q[k] = colors[k] * incoming;
                        }
                    }
                    cv[i] = nv;
                }
            }
        }
        return;
    }
    for y in tr.y0..tr.y1 {
        let row = (y - p.rect.y0) as usize * w;
        let trow = ((y - ty * COV_TILE) * COV_TILE) as usize;
        for x in tr.x0..tr.x1 {
            let v = p.vals[row + (x - p.rect.x0) as usize];
            if v <= 0.0 {
                continue;
            }
            let ti = trow + (x - tx * COV_TILE) as usize;
            let dv = p.depth.and_then(|dp| dp.get(row + (x - p.rect.x0) as usize)).copied();
            if let (Some(dv), Some(slot)) = (dv, tile.depth.get_mut(ti)) {
                *slot = slot.max(dv);
            }
            let c = tile.cov[ti];
            let nv = if p.ceil > c { c + v * (p.ceil - c) } else { c };
            if let (Some((wet, single)), Some(slot)) = (p.wet, tile.material.get_mut(ti)) {
                let edge = single.map_or(0.0, |strength| strength * dv.unwrap_or(0.0));
                let incoming = [wet.strength, wet.width, wet.stamp_width, edge, wet.internal_opacity];
                let weight = if nv > 0.0 { (nv - c) / nv } else { 0.0 };
                for (dst, src) in slot.iter_mut().zip(incoming) {
                    *dst += (src - *dst) * weight;
                }
            }
            if let (true, Some((colors, per_pixel))) = (want_col, p.color) {
                let offset = if per_pixel { (row + (x - p.rect.x0) as usize) * p.nc } else { 0 };
                let col = &colors[offset..offset + p.nc];
                let incoming = nv.min(p.ceil * v);
                let retained = (nv - incoming).max(0.0);
                let q = &mut tile.col[ti * p.nc..(ti + 1) * p.nc];
                for i in 0..p.nc {
                    q[i] = col[i] * incoming + if c > 0.0001 { q[i] / c * retained } else { 0.0 };
                }
                if let Some((record, preserve, opacity, fmt)) = p.saturation {
                    let mut native = [0.0; 8];
                    native[..p.nc].copy_from_slice(q);
                    if fmt.alpha {
                        native[p.nc] = 1.0;
                    }
                    let mut rgba = to_rgba(&fmt, &native[..fmt.channels()]);
                    for channel in &mut rgba[..3] {
                        *channel *= opacity;
                    }
                    let memory = &mut tile.saturation[ti];
                    let previous = if memory[1] > 0.0001 { memory[0] / memory[1] } else { 0.0 };
                    let rgb = crate::attributes::preserve_saturation([rgba[0], rgba[1], rgba[2]], previous, preserve);
                    rgba[..3].copy_from_slice(&rgb.map(|v| v / opacity.max(0.000001)));
                    from_rgba_into(&fmt, rgba, &mut native);
                    q.copy_from_slice(&native[..p.nc]);
                    native[..p.nc].copy_from_slice(col);
                    if fmt.alpha {
                        native[p.nc] = 1.0;
                    }
                    let source = to_rgba(&fmt, &native[..fmt.channels()]);
                    let sat = crate::attributes::saturation([source[0], source[1], source[2]]);
                    let weight = (incoming * opacity * record).clamp(0.0, 1.0);
                    *memory = [memory[0] * (1.0 - weight) + sat * weight, memory[1] * (1.0 - weight) + weight];
                }
            }
            tile.cov[ti] = nv;
        }
    }
}

fn accumulate_batch(cov: &mut CoverageMap, jobs: &[AccumJob], bounds: Rect) {
    if jobs.is_empty() {
        return;
    }
    cov.bounds = cov.bounds.union(&bounds);
    let mut keys = Vec::new();
    for j in jobs {
        for ty in j.rect.y0.div_euclid(COV_TILE)..=(j.rect.y1 - 1).div_euclid(COV_TILE) {
            for tx in j.rect.x0.div_euclid(COV_TILE)..=(j.rect.x1 - 1).div_euclid(COV_TILE) {
                keys.push((tx, ty));
            }
        }
    }
    keys.sort_unstable();
    keys.dedup();
    let want_depth = jobs.iter().any(|j| j.depth.is_some());
    let want_wet = jobs.iter().any(|j| j.wet.is_some());
    let nc = cov.nc;
    let want_col = jobs.iter().any(|j| j.color.is_some()) && nc > 0;
    let mut tiles: Vec<((i32, i32), CovTile)> = keys
        .into_iter()
        .map(|key| {
            let mut tile = cov.tiles.remove(&key).unwrap_or_else(|| CovTile {
                cov: vec![0.0; (COV_TILE * COV_TILE) as usize],
                depth: Vec::new(),
                material: Vec::new(),
                pigment: Vec::new(),
                pigment_settings: Vec::new(),
                pigment_motion: Vec::new(),
                saturation: Vec::new(),
                col: if want_col { vec![0.0; (COV_TILE * COV_TILE) as usize * nc] } else { Vec::new() },
            });
            if want_depth && tile.depth.is_empty() {
                tile.depth = vec![0.0; (COV_TILE * COV_TILE) as usize];
            }
            if want_wet && tile.material.is_empty() {
                tile.material = vec![EMPTY_MATERIAL; (COV_TILE * COV_TILE) as usize];
            }
            if want_col && tile.col.is_empty() {
                tile.col = vec![0.0; (COV_TILE * COV_TILE) as usize * nc];
            }
            (key, tile)
        })
        .collect();
    tiles.par_iter_mut().for_each(|((tx, ty), tile)| {
        let tile_rect = Rect::new(*tx * COV_TILE, *ty * COV_TILE, (*tx + 1) * COV_TILE, (*ty + 1) * COV_TILE);
        for j in jobs {
            let tr = tile_rect.intersect(&j.rect);
            if tr.is_empty() {
                continue;
            }
            let p = AccTileParams {
                rect: j.rect,
                vals: j.vals,
                ceil: j.ceil,
                color: j.color.as_ref().map(|c| (&c[..nc], false)),
                depth: j.depth,
                wet: j.wet,
                saturation: None,
                nc,
            };
            accumulate_tile(tile, tr, &p);
        }
    });
    for (key, tile) in tiles {
        cov.tiles.insert(key, tile);
        cov.dirty.insert(key);
    }
}

#[cfg(test)]
pub(crate) static ROUND_BATCH_DISABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Tests switch the fused path off to compare it against rasterise-then-accumulate.
#[inline]
fn round_batch_disabled() -> bool {
    #[cfg(test)]
    {
        ROUND_BATCH_DISABLED.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(test))]
    {
        false
    }
}

fn accumulate_round_batch(cov: &mut CoverageMap, dabs: &[RoundDab], bounds: Rect) {
    if dabs.is_empty() {
        return;
    }
    cov.bounds = cov.bounds.union(&bounds);
    let mut keys = Vec::new();
    for d in dabs {
        let ty0 = d.rect.y0.div_euclid(COV_TILE);
        let ty1 = (d.rect.y1 - 1).div_euclid(COV_TILE);
        let tx0 = d.rect.x0.div_euclid(COV_TILE);
        let tx1 = (d.rect.x1 - 1).div_euclid(COV_TILE);
        for ty in ty0..=ty1 {
            // Nearest pixel centre in the tile, so a dab only allocates the tiles its circle reaches.
            let lo_y = (ty * COV_TILE) as f32 + 0.5;
            let hi_y = (ty * COV_TILE + COV_TILE - 1) as f32 + 0.5;
            let dy = if d.cy < lo_y { lo_y - d.cy } else if d.cy > hi_y { d.cy - hi_y } else { 0.0 };
            for tx in tx0..=tx1 {
                let lo_x = (tx * COV_TILE) as f32 + 0.5;
                let hi_x = (tx * COV_TILE + COV_TILE - 1) as f32 + 0.5;
                let dx = if d.cx < lo_x { lo_x - d.cx } else if d.cx > hi_x { d.cx - hi_x } else { 0.0 };
                if d.cx.abs() > 1_000_000.0 || d.cy.abs() > 1_000_000.0 || dx * dx + dy * dy < d.reach2 {
                    keys.push((tx, ty));
                }
            }
        }
    }
    keys.sort_unstable();
    keys.dedup();
    let any_wet = dabs.iter().any(|d| d.wet.is_some());
    let len = (COV_TILE * COV_TILE) as usize;
    let mut tiles: Vec<((i32, i32), CovTile)> = keys
        .into_iter()
        .map(|key| {
            let mut tile = cov.tiles.remove(&key).unwrap_or_else(|| CovTile {
                cov: vec![0.0; len],
                depth: Vec::new(),
                material: Vec::new(),
                pigment: Vec::new(),
                pigment_settings: Vec::new(),
                pigment_motion: Vec::new(),
                saturation: Vec::new(),
                col: Vec::new(),
            });
            if any_wet && tile.depth.is_empty() {
                tile.depth = vec![0.0; len];
            }
            if any_wet && tile.material.is_empty() {
                tile.material = vec![EMPTY_MATERIAL; len];
            }
            (key, tile)
        })
        .collect();
    tiles.par_iter_mut().for_each(|((tx, ty), tile)| {
        let tile_rect = Rect::new(*tx * COV_TILE, *ty * COV_TILE, (*tx + 1) * COV_TILE, (*ty + 1) * COV_TILE);
        for d in dabs {
            let tr = tile_rect.intersect(&d.rect);
            if !tr.is_empty() {
                if d.wet.is_none() && tile.cov.len() == (COV_TILE * COV_TILE) as usize {
                    let (r0, s) = crate::tip_shape(d.rm, d.hardness);
                    let reach_cut = crate::tip_reach(d.rm, d.hardness).max(d.rm) + 0.5;
                    pulp::Arch::new().dispatch(AccumRoundTile {
                        cov: &mut tile.cov,
                        tile_x0: *tx * COV_TILE,
                        tile_y0: *ty * COV_TILE,
                        tr,
                        cx: d.cx,
                        cy: d.cy,
                        r0,
                        s,
                        reach2: d.reach2,
                        reach_cut,
                        alpha: d.alpha,
                        ceil: d.ceil,
                    });
                } else {
                    accumulate_round_tile(tile, tr, d);
                }
            }
        }
    });
    for (key, tile) in tiles {
        cov.tiles.insert(key, tile);
        cov.dirty.insert(key);
    }
}

/// One dab of a Single-outline Wet Edges batch: rasterised coverage, depth and its resolved wet
/// settings, enough to both accumulate and tint each pixel inside the tile pass.
struct SingleBatchJob<'a> {
    rect: Rect,
    vals: &'a [f32],
    depths: &'a [f32],
    ceil: f32,
    d_color: [f32; 4],
    wet: ResolvedWet,
    cs: f32,
    ps_target: Option<[f32; 3]>,
}

impl CoverageMap {
    pub fn new(color_channels: usize) -> Self {
        Self { nc: color_channels, ..Default::default() }
    }
    pub fn bounds(&self) -> Rect {
        self.bounds
    }
    #[inline]
    pub fn get(&self, x: i32, y: i32) -> f32 {
        let (tx, ty) = (x.div_euclid(COV_TILE), y.div_euclid(COV_TILE));
        self.tiles.get(&(tx, ty)).map_or(0.0, |t| t.cov[((y - ty * COV_TILE) * COV_TILE + (x - tx * COV_TILE)) as usize])
    }

    /// Wet Edges depth at a pixel (see [`CovTile::depth`]); `None` when the stroke has none.
    #[inline]
    pub fn depth(&self, x: i32, y: i32) -> Option<f32> {
        let (tx, ty) = (x.div_euclid(COV_TILE), y.div_euclid(COV_TILE));
        self.tiles.get(&(tx, ty)).and_then(|t| t.depth.get(((y - ty * COV_TILE) * COV_TILE + (x - tx * COV_TILE)) as usize).copied())
    }

    fn pigment_at(&self, x: i32, y: i32) -> [f32; 4] {
        let (tx, ty) = (x.div_euclid(COV_TILE), y.div_euclid(COV_TILE));
        let i = ((y - ty * COV_TILE) * COV_TILE + x - tx * COV_TILE) as usize;
        self.tiles.get(&(tx, ty)).and_then(|t| t.pigment.get(i)).copied().unwrap_or([0.0; 4])
    }
    #[cfg(test)]
    fn pigment_sample(&self, x: f32, y: f32) -> [f32; 4] {
        let (ix, iy) = (x.floor() as i32, y.floor() as i32);
        let (fx, fy) = (x - x.floor(), y - y.floor());
        let (a, b, c, d) = (self.pigment_at(ix, iy), self.pigment_at(ix + 1, iy), self.pigment_at(ix, iy + 1), self.pigment_at(ix + 1, iy + 1));
        std::array::from_fn(|i| (a[i] + (b[i] - a[i]) * fx) * (1.0 - fy) + (c[i] + (d[i] - c[i]) * fx) * fy)
    }
    fn accumulate_pigment(&mut self, ctx: &BrushContext, d: &Dab, rect: Rect, vals: &[f32], motion: [f32; 2]) {
        if !d.pigment.enabled || ctx.brush.erase || d.alpha <= 0.0 || rect.is_empty() {
            return;
        }
        let width = rect.width() as usize;
        let mask = |ix: i32, iy: i32| {
            if ix < rect.x0 || ix >= rect.x1 || iy < rect.y0 || iy >= rect.y1 {
                return 0.0;
            }
            vals.get((iy - rect.y0) as usize * width + (ix - rect.x0) as usize).copied().unwrap_or(0.0) / d.alpha.max(1e-6)
        };
        // Emboss samples the hard tip at fractional positions, before grain, wet edges or flow.
        let hard_tip = |x: f32, y: f32| {
            let dx = x + 0.5 - d.center.x as f32;
            let dy = -(y + 0.5 - d.center.y as f32);
            let (sn, cs) = (if ctx.brush.c3_tip_math { -d.angle } else { d.angle }).sin_cos();
            let (u, v) = (dx * cs + dy * sn, -dx * sn + dy * cs);
            let roundness = d.roundness.max(0.01);
            if ctx.brush.triangle {
                return triangle_mask(u, v, d.radius.max(0.1), roundness, 1.0, false);
            }
            if let Some(m) = ctx.tip.as_ref() {
                let (w, h, _) = &m.levels[0];
                let big = *w.max(h) as f32;
                let u = u * if d.flip_x { -1.0 } else { 1.0 };
                let v = v * if d.flip_y { -1.0 } else { 1.0 };
                m.sample_clamped(0, u * big / (d.radius * 2.0).max(0.2) / *w as f32 + 0.5, -v / roundness * big / (d.radius * 2.0).max(0.2) / *h as f32 + 0.5)
            } else {
                dab_coverage(u.hypot(v / roundness), d.radius.max(0.1), 1.0)
            }
        };
        let step = (d.radius * 0.075).clamp(0.65, 3.0);
        let dirs = [
            [1.0, 0.0],
            [-1.0, 0.0],
            [0.0, 1.0],
            [0.0, -1.0],
            [std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2],
            [-std::f32::consts::FRAC_1_SQRT_2, std::f32::consts::FRAC_1_SQRT_2],
            [std::f32::consts::FRAC_1_SQRT_2, -std::f32::consts::FRAC_1_SQRT_2],
            [-std::f32::consts::FRAC_1_SQRT_2, -std::f32::consts::FRAC_1_SQRT_2],
        ];
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                let (tx, ty) = (x.div_euclid(COV_TILE), y.div_euclid(COV_TILE));
                let Some(tile) = self.tiles.get_mut(&(tx, ty)) else { continue };
                let i = ((y - ty * COV_TILE) * COV_TILE + x - tx * COV_TILE) as usize;
                let coverage = mask(x, y);
                if coverage <= 0.0 {
                    continue;
                }
                let near = dirs.map(|o| hard_tip(x as f32 + o[0] * step, y as f32 + o[1] * step));
                let far = dirs.map(|o| hard_tip(x as f32 + o[0] * step * 2.15, y as f32 + o[1] * step * 2.15));
                let (sn, cs) = (if ctx.brush.c3_tip_math { -d.angle } else { d.angle }).sin_cos();
                let dx = x as f32 + 0.5 - d.center.x as f32;
                let dy = -(y as f32 + 0.5 - d.center.y as f32);
                let aspect = ctx.tip.as_ref().map_or([1.0, 1.0], |m| {
                    let (w, h, _) = &m.levels[0];
                    let big = *w.max(h) as f32;
                    [*w as f32 / big, *h as f32 / big]
                });
                let local = [
                    (dx * cs + dy * sn) / (d.radius * aspect[0]).max(0.1),
                    (if ctx.brush.c3_tip_math { dx * sn - dy * cs } else { -dx * sn + dy * cs }) / (d.radius * d.roundness * aspect[1]).max(0.1),
                ];
                let pattern = if ctx.texture.is_some() && ctx.brush.texture.each_tip {
                    ctx.texture_at_point(x as f32 + 0.5, y as f32 + 0.5, Some(d))
                } else if ctx.tip.is_some() {
                    hard_tip(x as f32, y as f32)
                } else {
                    1.0
                };
                let emboss = crate::pigment_material::emboss_height(coverage, local, pattern, near, far);
                let deposit = crate::pigment_material::deposit(d.pigment, coverage, d.alpha, d.opacity * ctx.brush.opacity, emboss);
                if tile.pigment.is_empty() {
                    let len = (COV_TILE * COV_TILE) as usize;
                    tile.pigment = vec![[0.0; 4]; len];
                    tile.pigment_settings = vec![Default::default(); len];
                    tile.pigment_motion = vec![[0.0; 2]; len];
                }
                tile.pigment[i] = crate::pigment_material::over_material(tile.pigment[i], deposit);
                tile.pigment_settings[i] = d.pigment;
                tile.pigment_motion[i] = motion;
            }
        }
    }

    /// Accumulate dab values over `rect`: flow builds up towards the dab's opacity ceiling
    /// (`c ← c + v·(ceil − c)`). `color` = native colour for per-dab colour. `depth` (Wet Edges, one
    /// value per pixel of `rect`) keeps the deepest any dab reaches each pixel.
    pub fn accumulate(&mut self, rect: Rect, vals: &[f32], ceil: f32, color: Option<&[f32]>, depth: Option<&[f32]>) {
        self.accumulate_wet(rect, vals, ceil, color.map(|c| (c, false)), depth, None, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn accumulate_wet(
        &mut self,
        rect: Rect,
        vals: &[f32],
        ceil: f32,
        color: Option<(&[f32], bool)>,
        depth: Option<&[f32]>,
        wet: Option<(ResolvedWet, Option<f32>)>,
        saturation: Option<(f32, f32, f32, PixelFormat)>,
    ) {
        if rect.is_empty() {
            return;
        }
        self.bounds = self.bounds.union(&rect);
        let w = rect.width() as usize;
        let nc = self.nc;
        let (t0x, t0y) = (rect.x0.div_euclid(COV_TILE), rect.y0.div_euclid(COV_TILE));
        let (t1x, t1y) = ((rect.x1 - 1).div_euclid(COV_TILE), (rect.y1 - 1).div_euclid(COV_TILE));
        let want_col = color.is_some() && nc > 0;
        let params = AccTileParams { rect, vals, ceil, color, depth, wet, saturation, nc };
        // Remove the touched tiles from the map in order, then do all buffer allocation, the
        // "does this dab reach the tile" scan and accumulation in parallel. Allocating ~1000
        // coverage/colour tiles (~64 MB for a 1500 px dab) on one thread was a visible first-dab
        // hitch; each tile is independent so it can be prepared on the worker that fills it.
        let mut jobs: Vec<((i32, i32), Rect, Option<CovTile>)> = Vec::new();
        for ty in t0y..=t1y {
            for tx in t0x..=t1x {
                let tr = Rect::new(tx * COV_TILE, ty * COV_TILE, (tx + 1) * COV_TILE, (ty + 1) * COV_TILE).intersect(&rect);
                if tr.is_empty() {
                    continue;
                }
                let existing = self.tiles.remove(&(tx, ty));
                jobs.push(((tx, ty), tr, existing));
            }
        }
        let run_tile = |key: (i32, i32), tr: Rect, existing: Option<CovTile>| -> ((i32, i32), Option<CovTile>, bool) {
            // Skip tiles this dab doesn't touch.
            let any = (tr.y0..tr.y1).any(|y| {
                let row = (y - rect.y0) as usize * w;
                vals[row + (tr.x0 - rect.x0) as usize..row + (tr.x1 - rect.x0) as usize].iter().any(|&v| v > 0.0)
            });
            if !any {
                return (key, existing, false);
            }
            let mut tile = existing.unwrap_or_else(|| CovTile {
                cov: vec![0.0; (COV_TILE * COV_TILE) as usize],
                depth: Vec::new(),
                material: Vec::new(),
                pigment: Vec::new(),
                pigment_settings: Vec::new(),
                pigment_motion: Vec::new(),
                saturation: Vec::new(),
                col: if want_col { vec![0.0; (COV_TILE * COV_TILE) as usize * nc] } else { Vec::new() },
            });
            if want_col && tile.col.is_empty() {
                tile.col = vec![0.0; (COV_TILE * COV_TILE) as usize * nc];
            }
            if depth.is_some() && tile.depth.is_empty() {
                tile.depth = vec![0.0; (COV_TILE * COV_TILE) as usize];
            }
            if wet.is_some() && tile.material.is_empty() {
                tile.material = vec![EMPTY_MATERIAL; (COV_TILE * COV_TILE) as usize];
            }
            if saturation.is_some() && tile.saturation.is_empty() {
                tile.saturation = vec![[0.0; 2]; (COV_TILE * COV_TILE) as usize];
            }
            accumulate_tile(&mut tile, tr, &params);
            (key, Some(tile), true)
        };
        if jobs.len() > 1 {
            let done: Vec<_> = jobs.into_par_iter().map(|(key, tr, existing)| run_tile(key, tr, existing)).collect();
            for (key, tile, touched) in done {
                if let Some(tile) = tile {
                    self.tiles.insert(key, tile);
                }
                if touched {
                    self.dirty.insert(key);
                }
            }
        } else {
            for (key, tr, existing) in jobs {
                let (key, tile, touched) = run_tile(key, tr, existing);
                if let Some(tile) = tile {
                    self.tiles.insert(key, tile);
                }
                if touched {
                    self.dirty.insert(key);
                }
            }
        }
    }

    /// Accumulate a chunk's Single-outline Wet Edges dabs (per-dab colour + depth + material) with
    /// one parallel pass over the covered tiles, in dab order per tile. The per-pixel colour is
    /// derived on the fly from the pre-stroke surface, so no per-dab colour buffer is allocated.
    #[allow(clippy::too_many_arguments)]
    fn accumulate_single_batch(&mut self, jobs: &[SingleBatchJob], bounds: Rect, ws: &WetEdgeSettings, fmt: PixelFormat, base: Option<&Surface>) {
        if jobs.is_empty() {
            return;
        }
        self.bounds = self.bounds.union(&bounds);
        let len = (COV_TILE * COV_TILE) as usize;
        let nc = self.nc;
        let mut keys = Vec::new();
        for j in jobs {
            for ty in j.rect.y0.div_euclid(COV_TILE)..=(j.rect.y1 - 1).div_euclid(COV_TILE) {
                for tx in j.rect.x0.div_euclid(COV_TILE)..=(j.rect.x1 - 1).div_euclid(COV_TILE) {
                    keys.push((tx, ty));
                }
            }
        }
        keys.sort_unstable();
        keys.dedup();
        let mut tiles: Vec<((i32, i32), CovTile)> = keys
            .into_iter()
            .map(|key| {
                let mut tile = self.tiles.remove(&key).unwrap_or_else(|| CovTile {
                    cov: vec![0.0; len],
                    depth: Vec::new(),
                    material: Vec::new(),
                    pigment: Vec::new(),
                    pigment_settings: Vec::new(),
                    pigment_motion: Vec::new(),
                    saturation: Vec::new(),
                    col: Vec::new(),
                });
                if tile.depth.len() != len {
                    tile.depth = vec![0.0; len];
                }
                if tile.material.len() != len {
                    tile.material = vec![EMPTY_MATERIAL; len];
                }
                if tile.col.len() != len * nc {
                    tile.col = vec![0.0; len * nc];
                }
                (key, tile)
            })
            .collect();
        let n = fmt.channels();
        let rgba8 = fmt.mode == ColorMode::Rgb && fmt.alpha && n == 4 && nc == 3;
        let normal_color = !ws.has_color_adjustment();
        let watercolor_pre = !normal_color && ws.style != WetStyle::Photoshop && base.is_some();
        struct SingleScratch {
            base_px: Vec<f32>,
            pre: Vec<[f32; 4]>,
        }
        tiles.par_iter_mut().for_each_init(
            || SingleScratch { base_px: Vec::new(), pre: Vec::new() },
            |scratch, ((tx, ty), tile)| {
            let (tx, ty) = (*tx, *ty);
            let tile_rect = Rect::new(tx * COV_TILE, ty * COV_TILE, (tx + 1) * COV_TILE, (ty + 1) * COV_TILE);
            let xoff = tile_rect.x0;
            let yoff = tile_rect.y0;
            let base_px = &mut scratch.base_px;
            if let Some(base) = base {
                base.read_region_into(tile_rect, base_px);
            } else {
                base_px.clear();
            }
            // Non-Photoshop styles: the target colour only depends on the base pixel, so it is
            // computed once per base pixel instead of running the HSL round trip for every dab.
            if watercolor_pre {
                scratch.pre.clear();
                scratch.pre.resize(len, [0.0; 4]);
                for i in 0..len {
                    let base_rgba = if rgba8 {
                        base_px.get(i * 4..i * 4 + 4).map_or([0.0; 4], |p| [p[0], p[1], p[2], p[3]])
                    } else {
                        base_px.get(i * n..(i + 1) * n).map_or([0.0; 4], |p| to_rgba(&fmt, p))
                    };
                    scratch.pre[i] = match ws.watercolor_target(base_rgba) {
                        Some(t) => [t[0], t[1], t[2], base_rgba[3].clamp(0.0, 1.0)],
                        None => [0.0, 0.0, 0.0, 0.0],
                    };
                }
            }
            enum ColKind {
                Paint,
                Ps([f32; 3]),
                Water,
            }
            let tcov = &mut tile.cov;
            let tdepth = &mut tile.depth;
            let tmat = &mut tile.material;
            let tcol = &mut tile.col;
            for j in jobs {
                let tr = tile_rect.intersect(&j.rect);
                if tr.is_empty() {
                    continue;
                }
                let jw = j.rect.width() as usize;
                let jxoff = j.rect.x0;
                let jyoff = j.rect.y0;
                let single = j.cs;
                let paint = j.d_color;
                let kind = if let Some(target) = j.ps_target {
                    ColKind::Ps([target[0] - paint[0], target[1] - paint[1], target[2] - paint[2]])
                } else if watercolor_pre {
                    ColKind::Water
                } else {
                    ColKind::Paint
                };
                for y in tr.y0..tr.y1 {
                    let trow = ((y - ty * COV_TILE) * COV_TILE) as usize;
                    let vrow = (y - jyoff) as usize * jw;
                    let brow = (y - yoff) as usize * COV_TILE as usize;
                    for x in tr.x0..tr.x1 {
                        let idx = vrow + (x - jxoff) as usize;
                        let v = j.vals[idx];
                        if v <= 0.0 {
                            continue;
                        }
                        let ti = trow + (x - tx * COV_TILE) as usize;
                        let dv = j.depths[idx];
                        let slot = &mut tdepth[ti];
                        *slot = slot.max(dv);
                        let c = tcov[ti];
                        let nv = if j.ceil > c { c + v * (j.ceil - c) } else { c };
                        let weight = if nv > 0.0 { (nv - c) / nv } else { 0.0 };
                        let m = &mut tmat[ti];
                        m[0] += (j.wet.strength - m[0]) * weight;
                        m[1] += (j.wet.width - m[1]) * weight;
                        m[2] += (j.wet.stamp_width - m[2]) * weight;
                        let edge = single * dv;
                        m[3] += (edge - m[3]) * weight;
                        m[4] += (j.wet.internal_opacity - m[4]) * weight;
                        let bi = brow + (x - xoff) as usize;
                        let rgba = match kind {
                            ColKind::Paint => paint,
                            ColKind::Ps(d) => {
                                if edge <= 0.0 {
                                    paint
                                } else {
                                    [
                                        (paint[0] + d[0] * edge).min(paint[0]),
                                        (paint[1] + d[1] * edge).min(paint[1]),
                                        (paint[2] + d[2] * edge).min(paint[2]),
                                        paint[3],
                                    ]
                                }
                            }
                            ColKind::Water => {
                                if edge <= 0.0 {
                                    paint
                                } else {
                                    let t = scratch.pre[bi];
                                    let e2 = edge * t[3];
                                    [
                                        (paint[0] + (t[0] - paint[0]) * e2).min(paint[0]),
                                        (paint[1] + (t[1] - paint[1]) * e2).min(paint[1]),
                                        (paint[2] + (t[2] - paint[2]) * e2).min(paint[2]),
                                        paint[3],
                                    ]
                                }
                            }
                        };
                        let incoming = nv.min(j.ceil * v);
                        let retained = (nv - incoming).max(0.0);
                        let q = &mut tcol[ti * nc..(ti + 1) * nc];
                        if rgba8 {
                            if c > 0.0001 {
                                for ch in 0..3 {
                                    q[ch] = rgba[ch] * incoming + q[ch] / c * retained;
                                }
                            } else {
                                for ch in 0..3 {
                                    q[ch] = rgba[ch] * incoming;
                                }
                            }
                        } else {
                            let mut encoded = [0.0; 8];
                            from_rgba_into(&fmt, rgba, &mut encoded);
                            if c > 0.0001 {
                                for ch in 0..nc {
                                    q[ch] = encoded[ch] * incoming + q[ch] / c * retained;
                                }
                            } else {
                                for ch in 0..nc {
                                    q[ch] = encoded[ch] * incoming;
                                }
                            }
                        }
                        tcov[ti] = nv;
                    }
                }
            }
        });
        for (key, tile) in tiles {
            self.tiles.insert(key, tile);
            self.dirty.insert(key);
        }
    }

    fn take_dirty(&mut self) -> Vec<(i32, i32)> {
        let mut v: Vec<_> = self.dirty.drain().collect();
        v.sort_unstable();
        v
    }

    /// The finished coverage over the tiles `keys`: `tail`'s copy of a tile where finishing the
    /// stroke changes it (see [`StrokeRenderer::tail_preview`]), else this map's own.
    fn finished_subset(&self, tail: Option<&Self>, keys: &HashSet<(i32, i32)>) -> Self {
        let tile = |k: &(i32, i32)| tail.and_then(|t| t.tiles.get(k)).or_else(|| self.tiles.get(k)).map(|t| (*k, t.clone()));
        Self { tiles: keys.iter().filter_map(tile).collect(), nc: self.nc, bounds: tail.map_or(self.bounds, |t| t.bounds), dirty: HashSet::new() }
    }

    /// Union two passes of the same brush stroke without applying opacity twice where they
    /// overlap. The stronger coverage wins, including its per-dab colour when present.
    fn union_max(&mut self, other: &Self) {
        self.bounds = self.bounds.union(&other.bounds);
        for (&key, source) in &other.tiles {
            let Some(target) = self.tiles.get_mut(&key) else {
                self.tiles.insert(key, source.clone());
                self.dirty.insert(key);
                continue;
            };
            if target.depth.is_empty() {
                target.depth.clone_from(&source.depth);
            } else {
                for (dst, src) in target.depth.iter_mut().zip(&source.depth) {
                    *dst = dst.max(*src);
                }
            }
            for (index, (dst, src)) in target.cov.iter_mut().zip(&source.cov).enumerate() {
                if *src > *dst {
                    *dst = *src;
                    if let Some(material) = source.material.get(index) {
                        if target.material.is_empty() {
                            target.material = vec![EMPTY_MATERIAL; source.cov.len()];
                        }
                        if let Some(slot) = target.material.get_mut(index) {
                            *slot = *material;
                        }
                    }
                    if let Some(value) = source.pigment.get(index) {
                        if target.pigment.is_empty() {
                            target.pigment = vec![[0.0; 4]; source.cov.len()];
                            target.pigment_settings = vec![Default::default(); source.cov.len()];
                            target.pigment_motion = vec![[0.0; 2]; source.cov.len()];
                        }
                        target.pigment[index] = *value;
                        target.pigment_settings[index] = source.pigment_settings[index];
                        target.pigment_motion[index] = source.pigment_motion[index];
                    }
                    let start = index.saturating_mul(self.nc);
                    let end = start.saturating_add(self.nc);
                    if let (Some(dst_color), Some(src_color)) = (target.col.get_mut(start..end), source.col.get(start..end)) {
                        dst_color.copy_from_slice(src_color);
                    }
                }
            }
            self.dirty.insert(key);
        }
    }
}

// ---------------------------------------------------------------------------
// Stroke renderer
// ---------------------------------------------------------------------------

/// What [`StrokeRenderer::composite_union_live`] drew last: the coverage tiles of the passes'
/// smoothing tails (redrawn without them next time) and the merged bounds.
#[derive(Clone, Debug, Default)]
pub struct UnionLive {
    tail_keys: HashSet<(i32, i32)>,
    bounds: Rect,
}

impl UnionLive {
    /// The merged bounds of the finished passes, as last drawn.
    pub fn bounds(&self) -> Rect {
        self.bounds
    }
}

/// Each colour-transport lane owns its carrier and sparse working pixels.
#[derive(Clone, Debug)]
struct LaneTransport {
    /// The stroke's working layer (the pre-stroke pixels plus this stroke's mixing, colour
    /// deposit and blur), read by [`StrokeRenderer::transported_output`].
    mix: MixTiles,
    state: crate::transport::Transport,
    blur_state: crate::transport::Transport,
    /// Mix lane working pixels for the current dab (also the blur output on a blur dab).
    region: crate::retouch::Region,
    /// Pre-blur snapshot for a blur dab (the dab rect grown by the kernel's reach).
    blur_region: crate::retouch::Region,
    /// V1 dense window over a chunk's queued dabs, reused across chunks.
    window: crate::retouch::Region,
    /// Every mixing algorithm batches the chunk's dabs onto one dense window: overlapping dabs
    /// then share a single read/write of the working layer instead of copying each dab rectangle
    /// in and out.
    pending: Vec<(Dab, Rect, Vec<f32>)>,
    blur_enabled: bool,
    deposit_color: bool,
    /// Reused footprint coverage buffer so a dab does not allocate its mask copy every time.
    mask_buf: Vec<f32>,
}

/// Fast non-cryptographic hasher for integer tile keys (the mixing layers do several tile map
/// lookups per dab, where the default SipHash shows up in profiles).
#[derive(Default, Clone, Copy)]
struct TileKeyHasher(u64);
impl TileKeyHasher {
    #[inline]
    fn add(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}
impl std::hash::Hasher for TileKeyHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut b = [0u8; 8];
            b[..chunk.len()].copy_from_slice(chunk);
            self.add(u64::from_le_bytes(b));
        }
    }
    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.add(v as u64);
    }
    #[inline]
    fn write_i32(&mut self, v: i32) {
        self.add(v as u32 as u64);
    }
    #[inline]
    fn write_usize(&mut self, v: usize) {
        self.add(v as u64);
    }
}
type TileMap<V> = HashMap<(i32, i32), V, std::hash::BuildHasherDefault<TileKeyHasher>>;

/// Sparse float tiles holding a mix stroke's working layer: only the tiles a dab touches are
/// loaded from the pre-stroke surface and converted once. Reading and writing the working layer
/// per dab then stays in f32 memory instead of re-encoding the surface around every dab.
const MIX_TILE: i32 = COV_TILE;
#[derive(Clone, Debug)]
struct MixTiles {
    ch: usize,
    /// Shared, copy-on-write tiles: cloning a layer (renderer snapshot, blur overlay) shares the
    /// untouched tiles instead of duplicating 64 KB per tile.
    tiles: TileMap<Arc<Vec<f32>>>,
    pre: Arc<Surface>,
}
impl MixTiles {
    fn new(pre: Arc<Surface>) -> Self {
        Self { ch: pre.channels(), tiles: TileMap::default(), pre }
    }
    fn materialize(&mut self, tx: i32, ty: i32) -> &mut Arc<Vec<f32>> {
        let Self { tiles, pre, .. } = self;
        tiles.entry((tx, ty)).or_insert_with(|| {
            let r = Rect::new(tx * MIX_TILE, ty * MIX_TILE, (tx + 1) * MIX_TILE, (ty + 1) * MIX_TILE);
            let mut v = Vec::new();
            pre.read_region_into(r, &mut v);
            Arc::new(v)
        })
    }
    fn ensure(&mut self, tx: i32, ty: i32) -> &mut Vec<f32> {
        Arc::make_mut(self.materialize(tx, ty))
    }
    fn read_into(&mut self, rect: Rect, out: &mut Vec<f32>) {
        let ch = self.ch;
        let w = rect.width() as usize;
        let len = w * rect.height() as usize * ch;
        // Every entry is overwritten by the tile copies below; only resize when the shape changes.
        if out.len() != len {
            out.resize(len, 0.0);
        }
        if rect.is_empty() {
            return;
        }
        for ty in rect.y0.div_euclid(MIX_TILE)..=(rect.y1 - 1).div_euclid(MIX_TILE) {
            for tx in rect.x0.div_euclid(MIX_TILE)..=(rect.x1 - 1).div_euclid(MIX_TILE) {
                let tr = Rect::new(tx * MIX_TILE, ty * MIX_TILE, (tx + 1) * MIX_TILE, (ty + 1) * MIX_TILE).intersect(&rect);
                if tr.is_empty() {
                    continue;
                }
                let tile = self.materialize(tx, ty);
                let tile: &[f32] = tile.as_slice();
                let span = tr.width() as usize * ch;
                for y in tr.y0..tr.y1 {
                    let src = (((y - ty * MIX_TILE) as usize) * MIX_TILE as usize + (tr.x0 - tx * MIX_TILE) as usize) * ch;
                    let dst = ((y - rect.y0) as usize * w + (tr.x0 - rect.x0) as usize) * ch;
                    out[dst..dst + span].copy_from_slice(&tile[src..src + span]);
                }
            }
        }
    }
    fn write_from(&mut self, rect: Rect, src: Rect, data: &[f32]) {
        let ch = self.ch;
        let w = src.width() as usize;
        if rect.is_empty() {
            return;
        }
        for ty in rect.y0.div_euclid(MIX_TILE)..=(rect.y1 - 1).div_euclid(MIX_TILE) {
            for tx in rect.x0.div_euclid(MIX_TILE)..=(rect.x1 - 1).div_euclid(MIX_TILE) {
                let tr = Rect::new(tx * MIX_TILE, ty * MIX_TILE, (tx + 1) * MIX_TILE, (ty + 1) * MIX_TILE).intersect(&rect);
                if tr.is_empty() {
                    continue;
                }
                let tile = self.ensure(tx, ty);
                let span = tr.width() as usize * ch;
                for y in tr.y0..tr.y1 {
                    let s = ((y - src.y0) as usize * w + (tr.x0 - src.x0) as usize) * ch;
                    let dst = (((y - ty * MIX_TILE) as usize) * MIX_TILE as usize + (tr.x0 - tx * MIX_TILE) as usize) * ch;
                    tile[dst..dst + span].copy_from_slice(&data[s..s + span]);
                }
            }
        }
    }
    fn read_region(&mut self, rect: Rect) -> Vec<f32> {
        let mut v = Vec::new();
        self.read_into(rect, &mut v);
        v
    }
    /// A region whose tiles are already materialised (every dab writes its rectangle).
    fn read_region_ro(&self, rect: Rect) -> Vec<f32> {
        let ch = self.ch;
        let w = rect.width() as usize;
        let mut out = self.pre.read_region(rect);
        for ty in rect.y0.div_euclid(MIX_TILE)..=(rect.y1 - 1).div_euclid(MIX_TILE) {
            for tx in rect.x0.div_euclid(MIX_TILE)..=(rect.x1 - 1).div_euclid(MIX_TILE) {
                let Some(tile) = self.tiles.get(&(tx, ty)) else { continue };
                let tr = Rect::new(tx * MIX_TILE, ty * MIX_TILE, (tx + 1) * MIX_TILE, (ty + 1) * MIX_TILE).intersect(&rect);
                if tr.is_empty() {
                    continue;
                }
                let span = tr.width() as usize * ch;
                for y in tr.y0..tr.y1 {
                    let s = (((y - ty * MIX_TILE) as usize) * MIX_TILE as usize + (tr.x0 - tx * MIX_TILE) as usize) * ch;
                    let d = ((y - rect.y0) as usize * w + (tr.x0 - rect.x0) as usize) * ch;
                    out[d..d + span].copy_from_slice(&tile[s..s + span]);
                }
            }
        }
        out
    }
    /// A pixel of the working layer. Only tiles a dab has touched are asked for pixels.
    fn rgba(&self, x: i32, y: i32) -> [f32; 4] {
        let (tx, ty) = (x.div_euclid(MIX_TILE), y.div_euclid(MIX_TILE));
        if let Some(tile) = self.tiles.get(&(tx, ty)) {
            let i = (((y - ty * MIX_TILE) as usize) * MIX_TILE as usize + (x - tx * MIX_TILE) as usize) * self.ch;
            to_rgba(&self.pre.format(), &tile[i..i + self.ch])
        } else {
            self.pre.rgba(x, y)
        }
    }
    #[cfg(test)]
    fn write_pixel(&mut self, x: i32, y: i32, px: &[f32]) {
        let (tx, ty) = (x.div_euclid(MIX_TILE), y.div_euclid(MIX_TILE));
        let ch = self.ch;
        let tile = self.ensure(tx, ty);
        let i = (((y - ty * MIX_TILE) as usize) * MIX_TILE as usize + (x - tx * MIX_TILE) as usize) * ch;
        tile[i..i + ch].copy_from_slice(&px[..ch]);
    }
}

impl LaneTransport {
    fn new(brush: &BrushSettings, pre: &Surface) -> Option<Self> {
        let m = &brush.mix_settings;
        (!brush.erase && m.enabled).then(|| {
            // One shared pre-stroke surface behind all sparse working layers.
            let pre = Arc::new(pre.clone());
            let alpha = alpha_index(&pre.format());
            Self {
                mix: MixTiles::new(pre),
                state: crate::transport::Transport::new(brush, alpha),
                blur_state: crate::transport::Transport::new(brush, alpha),
                region: crate::retouch::Region::new(Rect::EMPTY, 0),
                blur_region: crate::retouch::Region::new(Rect::EMPTY, 0),
                window: crate::retouch::Region::new(Rect::EMPTY, 0),
                pending: Vec::new(),
                blur_enabled: m.blur_enabled,
                deposit_color: m.color_output,
                mask_buf: Vec::new(),
            }
        })
    }
    /// The lane's visible pixels.
    fn visible(&self) -> &MixTiles {
        &self.mix
    }
    fn visible_mut(&mut self) -> &mut MixTiles {
        &mut self.mix
    }
    /// Every algorithm (and blurring dabs) runs on the dense window: each dab's pixel work is
    /// confined to its own rectangle and reads the same pre-dab pixels it would see standalone.
    fn queueable(&self, _d: &Dab) -> bool {
        true
    }
    fn queue(&mut self, d: &Dab, rect: Rect, mask: &[f32]) {
        self.pending.push((*d, rect, mask.to_vec()));
    }
    /// Run the queued dabs on one dense window over their union, then write it back once.
    fn process_pending(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let bbox = self.pending.iter().fold(Rect::EMPTY, |r, (_, rect, _)| r.union(rect));
        let max_reach = self
            .pending
            .iter()
            .filter(|(d, _, _)| self.blur_enabled && d.blur_strength > 0.0001)
            .map(|(d, _, _)| {
                let radius = (d.radius * (0.18 + d.blur_strength * 0.82)).clamp(1.5, 127.0);
                radius.ceil() as i32 + 2
            })
            .max()
            .unwrap_or(0);
        let work_rect = if max_reach > 0 { bbox.inflate(max_reach) } else { bbox };
        let ch = self.mix.ch;
        let fmt = self.mix.pre.format();
        let Self { state, blur_state, mix, window, deposit_color, pending, blur_enabled, .. } = self;
        let mut win = std::mem::replace(window, crate::retouch::Region::new(Rect::EMPTY, 0));
        win.rect = work_rect;
        win.ch = ch;
        let len = (work_rect.width() as usize) * (work_rect.height() as usize) * ch;
        if win.data.len() != len {
            win.data.resize(len, 0.0);
        }
        let t0 = std::time::Instant::now();
        mix.read_into(work_rect, &mut win.data);
        prof_extra(4, t0);
        for (d, rect, cov) in std::mem::take(pending) {
            let fp = Footprint { dab: d, index: 0, rect, cov };
            if *blur_enabled && d.blur_strength > 0.0001 {
                blur_state.blur_dense(&mut win, &fp);
            }
            let t1 = std::time::Instant::now();
            state.smudge_dab_in(&mut win, &fp, rect);
            prof_extra(5, t1);
            if *deposit_color {
                let t2 = std::time::Instant::now();
                deposit_mask(&mut win, rect, &fp.cov, &d, fmt);
                prof_extra(6, t2);
            }
        }
        let t3 = std::time::Instant::now();
        mix.write_from(bbox, work_rect, &win.data);
        prof_extra(7, t3);
        *window = win;
    }
    fn dab(&mut self, ctx: &BrushContext, d: &Dab, rect: Rect, mask: &[f32], color: Option<(&[f32], bool)>) {
        let m = &ctx.brush.mix_settings;
        let blur_active = m.blur_enabled && d.blur_strength > 0.0001;
        let fmt = self.mix.pre.format();
        let ch = self.mix.ch;
        self.mask_buf.clear();
        self.mask_buf.extend_from_slice(mask);
        let footprint = Footprint {
            dab: *d,
            index: 0,
            rect,
            // V3 pickup reads the coverage mask too; keep it for every algorithm.
            cov: std::mem::take(&mut self.mask_buf),
        };
        // C3's order inside a dab: blur acts on the pre-dab picture first, then the mixing /
        // carrier stamps and the colour deposit operate on the post-blur pixels (C3 re-snapshots
        // the tile after its blur stamp for exactly this reason).
        if blur_active {
            let radius = (d.radius * (0.18 + d.blur_strength * 0.82)).clamp(1.5, 127.0);
            let reach = radius.ceil() as i32 + 2;
            let snap_rect = rect.inflate(reach);
            let t0 = std::time::Instant::now();
            self.mix.read_into(snap_rect, &mut self.blur_region.data);
            self.blur_region.rect = snap_rect;
            self.blur_region.ch = ch;
            prof_extra(0, t0);
            let Self { blur_state, blur_region, region, .. } = self;
            blur_state.blur_snapshot_into(blur_region, region, &footprint);
        } else {
            let t0 = std::time::Instant::now();
            self.mix.read_into(rect, &mut self.region.data);
            self.region.rect = rect;
            self.region.ch = ch;
            prof_extra(0, t0);
        }
        let t1 = std::time::Instant::now();
        self.state.smudge_dab(&mut self.region, &footprint);
        prof_extra(1, t1);
        if self.deposit_color {
            let t2 = std::time::Instant::now();
            deposit_color_region(&mut self.region, rect, mask, d, fmt, color);
            prof_extra(2, t2);
        }
        let t3 = std::time::Instant::now();
        self.mix.write_from(rect, rect, &self.region.data);
        prof_extra(3, t3);
        self.mask_buf = footprint.cov;
    }
}

/// One axis of a sampled-pattern lookup (`sample()`'s bilinear grid position), precomputed per
/// column or row for a dab. Mirrors `ColorPattern::sample` exactly.
#[derive(Clone, Copy, Default)]
struct PatternAxis {
    valid: bool,
    i0: usize,
    i1: usize,
    f: f32,
}

#[inline]
fn pattern_axis(value: f32, size: u32) -> PatternAxis {
    let s = size as f32;
    let p = value + s * 0.5 - 0.5;
    if p < -0.5 || p >= s - 0.5 {
        return PatternAxis::default();
    }
    let p = p.max(0.0);
    let i = p.floor() as u32;
    let last = size.saturating_sub(1);
    PatternAxis { valid: true, i0: i.min(last) as usize, i1: (i + 1).min(last) as usize, f: p.fract() }
}

/// Per-dab sampling plan for [`ColorPattern::sample_pigment`]: every column's and row's bilinear
/// grid state for the centre and the four ±1 taps (clamped like `sample_pigment` does), so the
/// per-pixel loop is just table lookups instead of five full `sample()` calls.
struct PatternDab {
    cols_c: Vec<PatternAxis>,
    cols_k: Vec<PatternAxis>,
    cols_l: Vec<PatternAxis>,
    cols_r: Vec<PatternAxis>,
    rows_c: Vec<PatternAxis>,
    rows_k: Vec<PatternAxis>,
    rows_u: Vec<PatternAxis>,
    rows_d: Vec<PatternAxis>,
    pwidth: usize,
}

impl PatternDab {
    fn new(pattern: &ColorPattern, rect: Rect, cx: f32, cy: f32, scale: f32) -> Self {
        let (w, h) = (rect.width() as usize, rect.height() as usize);
        let (pw, ph) = (pattern.width, pattern.height);
        let (hx, hy) = (pw as f32 * 0.5, ph as f32 * 0.5);
        let (lo_x, hi_x) = (-hx + 0.5, hx - 0.5);
        let (lo_y, hi_y) = (-hy + 0.5, hy - 0.5);
        let mut cols_c = Vec::with_capacity(w);
        let mut cols_k = Vec::with_capacity(w);
        let mut cols_l = Vec::with_capacity(w);
        let mut cols_r = Vec::with_capacity(w);
        for i in 0..w {
            let x = scale * (rect.x0 as f32 + i as f32 + 0.5 - cx);
            cols_c.push(pattern_axis(x, pw));
            cols_k.push(pattern_axis(x.clamp(lo_x, hi_x), pw));
            cols_l.push(pattern_axis((x - 1.0).clamp(lo_x, hi_x), pw));
            cols_r.push(pattern_axis((x + 1.0).clamp(lo_x, hi_x), pw));
        }
        let mut rows_c = Vec::with_capacity(h);
        let mut rows_k = Vec::with_capacity(h);
        let mut rows_u = Vec::with_capacity(h);
        let mut rows_d = Vec::with_capacity(h);
        for j in 0..h {
            let y = scale * (rect.y0 as f32 + j as f32 + 0.5 - cy);
            rows_c.push(pattern_axis(y, ph));
            rows_k.push(pattern_axis(y.clamp(lo_y, hi_y), ph));
            rows_u.push(pattern_axis((y - 1.0).clamp(lo_y, hi_y), ph));
            rows_d.push(pattern_axis((y + 1.0).clamp(lo_y, hi_y), ph));
        }
        Self { cols_c, cols_k, cols_l, cols_r, rows_c, rows_k, rows_u, rows_d, pwidth: pw as usize }
    }

    #[inline]
    fn bilinear(pixels: &[[f32; 4]], col: PatternAxis, row: PatternAxis, pw: usize) -> [f32; 4] {
        let r0 = row.i0 * pw;
        let r1 = row.i1 * pw;
        let a = &pixels[r0 + col.i0];
        let b = &pixels[r0 + col.i1];
        let c = &pixels[r1 + col.i0];
        let d = &pixels[r1 + col.i1];
        let (fx, fy) = (col.f, row.f);
        let gy = 1.0 - fy;
        let mut out = [0.0f32; 4];
        for k in 0..4 {
            out[k] = (a[k] + (b[k] - a[k]) * fx) * gy + (c[k] + (d[k] - c[k]) * fx) * fy;
        }
        out
    }

    #[inline]
    fn sample(&self, pixels: &[[f32; 4]], col: usize, row: usize) -> [f32; 4] {
        self.sample_row(pixels, col, self.row(row))
    }

    #[inline]
    fn row(&self, row: usize) -> PatternRow {
        PatternRow { c: self.rows_c[row], k: self.rows_k[row], u: self.rows_u[row], d: self.rows_d[row] }
    }

    #[inline]
    fn sample_row(&self, pixels: &[[f32; 4]], col: usize, r: PatternRow) -> [f32; 4] {
        let cc = self.cols_c[col];
        if !cc.valid || !r.c.valid {
            return [0.0; 4];
        }
        let pw = self.pwidth;
        let center = Self::bilinear(pixels, cc, r.c, pw);
        if center[3] <= 0.0001 {
            return center;
        }
        let mut sum = [center[0] * center[3] * 4.0, center[1] * center[3] * 4.0, center[2] * center[3] * 4.0];
        let mut weight = center[3] * 4.0;
        let ck = self.cols_k[col];
        let cl = self.cols_l[col];
        if cl.valid && r.k.valid {
            let p = Self::bilinear(pixels, cl, r.k, pw);
            weight += p[3];
            for i in 0..3 {
                sum[i] += p[i] * p[3];
            }
        }
        let cr = self.cols_r[col];
        if cr.valid && r.k.valid {
            let p = Self::bilinear(pixels, cr, r.k, pw);
            weight += p[3];
            for i in 0..3 {
                sum[i] += p[i] * p[3];
            }
        }
        if r.u.valid && ck.valid {
            let p = Self::bilinear(pixels, ck, r.u, pw);
            weight += p[3];
            for i in 0..3 {
                sum[i] += p[i] * p[3];
            }
        }
        if r.d.valid && ck.valid {
            let p = Self::bilinear(pixels, ck, r.d, pw);
            weight += p[3];
            for i in 0..3 {
                sum[i] += p[i] * p[3];
            }
        }
        let w = weight.max(0.0001);
        [sum[0] / w, sum[1] / w, sum[2] / w, center[3]]
    }
}

/// The four row-axis states of one dab row (centre, clamped, tap up, tap down).
#[derive(Clone, Copy)]
struct PatternRow {
    c: PatternAxis,
    k: PatternAxis,
    u: PatternAxis,
    d: PatternAxis,
}

/// Sample `pattern` for every pixel of a dab (`rect`, centre, scale as the renderer computes it),
/// scaling coverage by the sampled alpha and filling `colors` with native per-pixel colours.
/// Returns false when the patch is unusable and the caller should fall back to `sample_pigment`.
fn fill_pattern_colors(
    pattern: &ColorPattern,
    rect: Rect,
    cx: f32,
    cy: f32,
    scale: f32,
    fmt: PixelFormat,
    scratch: &mut [f32],
    colors: &mut Vec<f32>,
) -> bool {
    let (w, h) = (rect.width() as usize, rect.height() as usize);
    if pattern.width == 0 || pattern.height == 0 || pattern.pixels.len() != pattern.width as usize * pattern.height as usize {
        return false;
    }
    let plan = PatternDab::new(pattern, rect, cx, cy, scale);
    let pixels = &pattern.pixels[..];
    let nc = fmt.mode.color_channels();
    colors.resize(w * h * nc, 0.0);
    if w * h >= 8192 {
        scratch.par_chunks_mut(w).zip(colors.par_chunks_mut(w * nc)).enumerate().for_each(|(row, (cov_row, col_row))| {
            let mut native = [0.0f32; 8];
            let pr = plan.row(row);
            for (col, coverage) in cov_row.iter_mut().enumerate() {
                if *coverage <= 0.0 {
                    continue;
                }
                let rgba = plan.sample_row(pixels, col, pr);
                *coverage *= rgba[3];
                from_rgba_into(&fmt, rgba, &mut native);
                let o = col * nc;
                col_row[o..o + nc].copy_from_slice(&native[..nc]);
            }
        });
    } else {
        let mut native = [0.0f32; 8];
        for (i, coverage) in scratch.iter_mut().enumerate() {
            if *coverage <= 0.0 {
                continue;
            }
            let (col, row) = (i % w, i / w);
            let rgba = plan.sample(pixels, col, row);
            *coverage *= rgba[3];
            from_rgba_into(&fmt, rgba, &mut native);
            let o = i * nc;
            colors[o..o + nc].copy_from_slice(&native[..nc]);
        }
    }
    true
}

/// One row of colour deposit onto an RGBA (alpha last) working layer, SIMD over the dab's
/// columns with the scalar `over_native` expression order.
struct DepositRow<'a> {
    row: &'a mut [f32],
    cov_row: &'a [f32],
    col0: usize,
    width: usize,
    src: [f32; 4],
    opacity: f32,
}

impl pulp::WithSimd for DepositRow<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        use crate::mix_simd::{lane_perm, load_lanes, load_planes, store_planes};
        let lanes = S::F32_LANES;
        let perm = lane_perm(simd);
        let DepositRow { row, cov_row, col0, width, src, opacity } = self;
        let scalar = |x: usize, px: &mut [f32]| {
            let k = cov_row[x] * opacity;
            if k <= 0.0 {
                return;
            }
            let (da, sa) = (px[3], src[3] * k);
            let oa = sa + da * (1.0 - sa);
            if oa > 0.0 {
                for c in 0..3 {
                    px[c] = (src[c] * sa + px[c] * da * (1.0 - sa)) / oa;
                }
            }
            px[3] = oa;
        };
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let s_opacity = simd.splat_f32s(opacity);
        let src_a = simd.splat_f32s(src[3]);
        let src_r = simd.splat_f32s(src[0]);
        let src_g = simd.splat_f32s(src[1]);
        let src_b = simd.splat_f32s(src[2]);
        let mut x = 0usize;
        while x + lanes <= width {
            let col = col0 + x;
            let dst = &mut row[col * 4..(col + lanes) * 4];
            let cov = load_lanes::<S>(&cov_row[x..], &perm);
            let k = simd.mul_f32s(cov, s_opacity);
            let active = simd.greater_than_f32s(k, zero);
            let px = load_planes(simd, dst);
            let da = px[3];
            let sa = simd.mul_f32s(src_a, k);
            let omsa = simd.sub_f32s(one, sa);
            let oa = simd.add_f32s(sa, simd.mul_f32s(da, omsa));
            let oa_ok = simd.greater_than_f32s(oa, zero);
            let denom = simd.select_f32s(oa_ok, oa, one);
            macro_rules! blend {
                ($src_c:expr, $dst_c:expr) => {{
                    let num = simd.add_f32s(
                        simd.mul_f32s($src_c, sa),
                        simd.mul_f32s(simd.mul_f32s($dst_c, da), omsa),
                    );
                    let v = simd.select_f32s(oa_ok, simd.div_f32s(num, denom), $dst_c);
                    simd.select_f32s(active, v, $dst_c)
                }};
            }
            let out = [
                blend!(src_r, px[0]),
                blend!(src_g, px[1]),
                blend!(src_b, px[2]),
                simd.select_f32s(active, oa, px[3]),
            ];
            store_planes(simd, dst, out);
            x += lanes;
        }
        while x < width {
            let col = col0 + x;
            scalar(x, &mut row[col * 4..(col + 1) * 4]);
            x += 1;
        }
    }
}

/// Deposit the dab's colour into `region` over its coverage mask, rows in parallel.
fn deposit_mask(region: &mut crate::retouch::Region, rect: Rect, cov: &[f32], d: &Dab, fmt: PixelFormat) {
    let n = fmt.channels();
    let mut native = [0.0; 8];
    from_rgba_into(&fmt, d.color, &mut native);
    let src = &native[..n];
    let w = region.width();
    let row_len = w * region.ch;
    let (x0, y0) = (region.rect.x0, region.rect.y0);
    let row_start = (rect.y0 - y0) as usize;
    let cov_w = rect.width() as usize;
    let rows = rect.height() as usize;
    if fmt.mode == ColorMode::Rgb && fmt.alpha && n == 4 && alpha_index(&fmt) == Some(3) {
        let src4 = [native[0], native[1], native[2], native[3]];
        let col0 = (rect.x0 - x0) as usize;
        let opacity = d.opacity;
        let arch = pulp::Arch::new();
        let process = |r: usize, row: &mut [f32]| {
            let cov_row = &cov[r * cov_w..(r + 1) * cov_w];
            arch.dispatch(DepositRow { row, cov_row, col0, width: cov_w, src: src4, opacity });
        };
        if rows * cov_w >= 16384 {
            region
                .data
                .par_chunks_mut(row_len)
                .skip(row_start)
                .take(rows)
                .enumerate()
                .for_each(|(r, row)| process(r, row));
        } else {
            for (r, row) in region.data.chunks_mut(row_len).skip(row_start).take(rows).enumerate() {
                process(r, row);
            }
        }
        return;
    }
    region
        .data
        .par_chunks_mut(row_len)
        .skip(row_start)
        .take(rows)
        .enumerate()
        .for_each(|(r, row)| {
            let y = rect.y0 + r as i32;
            for x in rect.x0..rect.x1 {
                let k = cov[(y - rect.y0) as usize * cov_w + (x - rect.x0) as usize] * d.opacity;
                if k <= 0.0 {
                    continue;
                }
                let off = (x - x0) as usize * region.ch;
                over_native(&fmt, &mut row[off..off + n], src, k, false);
            }
        });
}

/// Deposit the dab's colour into the mix lane over its coverage mask, rows in parallel. `color`
/// carries per-dab or per-pixel output colours from the single-dab wet outline path.
fn deposit_color_region(
    region: &mut crate::retouch::Region,
    rect: Rect,
    mask: &[f32],
    d: &Dab,
    fmt: PixelFormat,
    color: Option<(&[f32], bool)>,
) {
    let n = fmt.channels();
    let nc = fmt.mode.color_channels();
    let mut native = [0.0; 8];
    from_rgba_into(&fmt, d.color, &mut native);
    let w = region.width();
    let ch = region.ch;
    let row_len = w * ch;
    let (x0, y0) = (region.rect.x0, region.rect.y0);
    let row_start = (rect.y0 - y0) as usize;
    let cw = rect.width() as usize;
    let process = |r: usize, row: &mut [f32]| {
        let y = rect.y0 + r as i32;
        let mut native = native;
        for x in rect.x0..rect.x1 {
            let i = r * cw + (x - rect.x0) as usize;
            let k = mask[i] * d.opacity;
            if k <= 0.0 {
                continue;
            }
            if let Some((colors, per_pixel)) = color {
                let offset = if per_pixel { i * nc } else { 0 };
                if let Some(c) = colors.get(offset..offset + nc) {
                    native[..nc].copy_from_slice(c);
                }
            }
            let off = (x - x0) as usize * ch;
            let _ = y;
            over_native(&fmt, &mut row[off..off + n], &native[..n], k, false);
        }
    };
    let rows = rect.height() as usize;
    if rows * cw >= 4096 {
        region.data.par_chunks_mut(row_len).skip(row_start).take(rows).enumerate().for_each(|(r, row)| process(r, row));
    } else {
        for (r, row) in region.data.chunks_mut(row_len).skip(row_start).take(rows).enumerate() {
            process(r, row);
        }
    }
}

/// Incremental stroke rendering: feed points, composite dirty tiles from the pre-stroke pixels.
#[derive(Clone, Debug)]
pub struct StrokeRenderer {
    pub ctx: BrushContext,
    generator: DabGenerator,
    cov: CoverageMap,
    dual: Option<CoverageMap>,
    fmt: Option<PixelFormat>,
    per_dab_color: bool,
    material_base: Option<Arc<Surface>>,
    material_candidates: HashMap<(i32, i32), Arc<[[f32; 4]]>>,
    previous_centers: [Option<Point>; 2],
    transports: [Option<LaneTransport>; 2],
    dabs_done: usize,
    scratch: Vec<f32>,
    /// Wet Edges depth of the dab being accumulated (see [`CovTile::depth`]).
    depth_scratch: Vec<f32>,
    /// Per-stroke grain memo and the field built from it for the dab being rasterised.
    grain_cache: GrainCache,
    grain_field: GrainField,
    grain_cache_dual: GrainCache,
    grain_field_dual: GrainField,
    dab_buf: Vec<Dab>,
    dual_buf: Vec<Dab>,
    all_dabs: Option<Vec<Dab>>,
    prof: [u64; 24],
    prof_count: [u64; 8],
}

impl StrokeRenderer {
    /// Composite the union of this stroke and a mirrored pass as one stroke. This keeps
    /// overlapping dabs on a symmetry axis under one opacity ceiling at every bit depth.
    pub fn composite_union(&self, other: &Self, pre: &Surface, target: &mut Surface, selection: Option<&Surface>, lock_transparency: bool) -> Rect {
        self.composite_union_many(std::iter::once(other), pre, target, selection, lock_transparency)
    }

    fn union_transport_work(to: &mut Option<LaneTransport>, from: &Option<LaneTransport>, coverage: &CoverageMap, incoming: &CoverageMap) {
        let Some(source) = from else {
            return;
        };
        let Some(target) = to else {
            *to = Some(source.clone());
            return;
        };
        let channels = target.mix.ch;
        for (&(tx, ty), tile) in &incoming.tiles {
            let rect = Rect::new(tx * COV_TILE, ty * COV_TILE, (tx + 1) * COV_TILE, (ty + 1) * COV_TILE);
            let previous = coverage.tiles.get(&(tx, ty));
            let owns = |i: usize| tile.cov[i] > previous.map_or(0.0, |t| t.cov[i]);
            if !(0..tile.cov.len()).any(owns) {
                continue;
            }
            let mut pixels = target.visible().read_region_ro(rect);
            let values = source.visible().read_region_ro(rect);
            for i in 0..tile.cov.len() {
                if owns(i) {
                    let start = i * channels;
                    pixels[start..start + channels].copy_from_slice(&values[start..start + channels]);
                }
            }
            target.visible_mut().write_from(rect, rect, &pixels);
        }
    }

    /// Combine all symmetry passes before applying brush opacity and selection once.
    pub fn composite_union_many<'a>(
        &self,
        others: impl IntoIterator<Item = &'a Self>,
        pre: &Surface,
        target: &mut Surface,
        selection: Option<&Surface>,
        lock_transparency: bool,
    ) -> Rect {
        let mut merged = self.clone();
        for other in others {
            Self::union_transport_work(&mut merged.transports[0], &other.transports[0], &merged.cov, &other.cov);
            if let (Some(to), Some(from)) = (&merged.dual, &other.dual) {
                Self::union_transport_work(&mut merged.transports[1], &other.transports[1], to, from);
            }
            merged.cov.union_max(&other.cov);
            if let (Some(to), Some(from)) = (&mut merged.dual, &other.dual) {
                to.union_max(from);
            }
        }
        merged.composite(pre, target, selection, lock_transparency, true)
    }

    /// Coverage tiles (stroke and Dual Brush) changed since the last call or composite, into
    /// `keys`; forgets them.
    fn drain_dirty_into(&mut self, keys: &mut HashSet<(i32, i32)>) {
        keys.extend(self.cov.dirty.drain());
        if let Some(d) = self.dual.as_mut() {
            keys.extend(d.dirty.drain());
        }
    }

    /// Every coverage tile (stroke and Dual Brush), into `keys`.
    fn keys_into(&self, keys: &mut HashSet<(i32, i32)>) {
        keys.extend(self.cov.tiles.keys());
        if let Some(d) = &self.dual {
            keys.extend(d.tiles.keys());
        }
    }

    /// Live preview of a stroke painted as several passes (the stroke, then its symmetry
    /// mirrors): leaves `target` as finishing every pass now and compositing them with
    /// [`composite_union_many`](Self::composite_union_many) over `pre` would, but redraws only the
    /// coverage tiles that changed since the previous call (new dabs, and the smoothing tail now
    /// and before). `full` redraws every tile: on the first call, or when a pass joins. Returns
    /// the damaged rectangle.
    pub fn composite_union_live(
        passes: &mut [&mut Self],
        live: &mut UnionLive,
        full: bool,
        pre: &Surface,
        target: &mut Surface,
        selection: Option<&Surface>,
        lock_transparency: bool,
    ) -> Rect {
        let mut keys = std::mem::take(&mut live.tail_keys);
        for p in passes.iter_mut() {
            p.drain_dirty_into(&mut keys);
            if full {
                p.keys_into(&mut keys);
            }
        }
        let spatial = passes.iter().any(|p| p.spatial_wet());
        let tails: Vec<_> = passes.iter().map(|p| p.tail_preview()).collect();
        let mut tail_keys = HashSet::new();
        for t in tails.iter().flatten() {
            t.keys_into(&mut tail_keys);
        }
        keys.extend(&tail_keys);
        if spatial {
            Self::expand_keys(&mut keys);
        }
        let output_keys = keys.clone();
        if spatial {
            Self::expand_keys(&mut keys);
        }
        let mut merged: Option<Self> = None;
        for (p, t) in passes.iter().zip(&tails) {
            let cov = p.cov.finished_subset(t.as_ref().map(|t| &t.cov), &keys);
            let dual = p.dual.as_ref().map(|d| d.finished_subset(t.as_ref().and_then(|t| t.dual.as_ref()), &keys));
            match merged.as_mut() {
                None => {
                    merged = Some(Self {
                        ctx: p.ctx.clone(),
                        generator: p.generator.clone(),
                        cov,
                        dual,
                        fmt: p.fmt,
                        per_dab_color: p.per_dab_color,
                        material_base: p.material_base.clone(),
                        material_candidates: p.material_candidates.clone(),
                        previous_centers: p.previous_centers,
                        transports: t.as_ref().unwrap_or(p).transports.clone(),
                        dabs_done: p.dabs_done,
                        scratch: Vec::new(),
                        depth_scratch: Vec::new(),
                        grain_cache: GrainCache::default(),
                        grain_field: GrainField::default(),
                        grain_cache_dual: GrainCache::default(),
                        grain_field_dual: GrainField::default(),
                        dab_buf: Vec::new(),
                        dual_buf: Vec::new(),
                        all_dabs: None,
                        prof: [0; 24],
                        prof_count: [0; 8],
                    })
                }
                Some(m) => {
                    let source = t.as_ref().unwrap_or(p);
                    Self::union_transport_work(&mut m.transports[0], &source.transports[0], &m.cov, &cov);
                    if let (Some(to), Some(from)) = (&m.dual, &dual) {
                        Self::union_transport_work(&mut m.transports[1], &source.transports[1], to, from);
                    }
                    m.cov.union_max(&cov);
                    if let (Some(to), Some(from)) = (&mut m.dual, &dual) {
                        to.union_max(from);
                    }
                }
            }
        }
        let Some(mut merged) = merged else { return Rect::EMPTY };
        let (before, after) = (live.bounds, merged.bounds());
        // Back to the pre-stroke pixels where the previous call drew and nothing covers now.
        let mut keys: Vec<_> = output_keys.iter().copied().collect();
        keys.sort_unstable();
        let mut dmg = Rect::EMPTY;
        let mut region = Vec::new();
        for &(tx, ty) in &keys {
            let tile = Rect::new(tx * COV_TILE, ty * COV_TILE, (tx + 1) * COV_TILE, (ty + 1) * COV_TILE);
            let old = tile.intersect(&before);
            if !old.is_empty() {
                pre.read_region_into(old, &mut region);
                target.write_region(old, &region);
                dmg = dmg.union(&old);
            }
            if merged.cov.tiles.contains_key(&(tx, ty)) {
                dmg = dmg.union(&tile.intersect(&after));
            }
        }
        merged.cov.dirty = output_keys;
        if let Some(d) = merged.dual.as_mut() {
            d.dirty.clear();
        }
        merged.composite_tiles(pre, target, selection, lock_transparency, false, false);
        live.tail_keys = tail_keys;
        live.bounds = after;
        dmg
    }
    /// `fmt` = target pixel format (needed for per-dab colour); `zoom` for smoothing.
    pub fn new(brush: &BrushSettings, fmt: Option<PixelFormat>, zoom: f32) -> Self {
        let single = brush.wet_edges
            && brush.wet_edge.as_ref().is_some_and(|w| w.outline == WetOutline::Single && w.has_color_adjustment());
        let per_dab_color = (brush.saturation_record_strength > 0.0
            || brush.saturation_preserve_output > 0.0
            || brush.color_dynamics.enabled
            || brush.paints_pattern()
            || brush.canvas_material.is_some()
            || brush.pigment.as_ref().is_some_and(|p| p.enabled)
            || single)
            && !brush.erase
            && fmt.is_some();
        let nc = if per_dab_color { fmt.map_or(0, |f| f.mode.color_channels()) } else { 0 };
        Self {
            ctx: BrushContext::new(brush),
            generator: DabGenerator::new(brush, zoom),
            cov: CoverageMap::new(nc),
            dual: brush
                .dual_brush
                .enabled
                .then(|| CoverageMap::new(if brush.dual_brush.full_parameters.is_some() { fmt.map_or(0, |f| f.mode.color_channels()) } else { 0 })),
            fmt,
            per_dab_color,
            material_base: None,
            material_candidates: HashMap::new(),
            previous_centers: [None; 2],
            transports: [None, None],
            dabs_done: 0,
            scratch: Vec::new(),
            depth_scratch: Vec::new(),
            grain_cache: GrainCache::default(),
            grain_field: GrainField::default(),
            grain_cache_dual: GrainCache::default(),
            grain_field_dual: GrainField::default(),
            dab_buf: Vec::new(),
            dual_buf: Vec::new(),
            all_dabs: None,
            prof: [0; 24],
            prof_count: [0; 8],
        }
    }

    #[inline]
    fn prof_mark(&mut self, slot: usize, t: std::time::Instant) {
        if prof_on() {
            self.prof[slot] += t.elapsed().as_nanos() as u64;
        }
    }

    /// Return accumulated profile timings in ms (slots) and counts, then reset.
    pub fn prof_take(&mut self) -> ([f64; 24], [u64; 8]) {
        let ns = std::mem::take(&mut self.prof);
        let n = std::mem::take(&mut self.prof_count);
        let mut ms = [0.0; 24];
        for i in 0..24 {
            ms[i] = ns[i] as f64 / 1e6;
        }
        for i in 0..8 {
            ms[16 + i] = PROF_EXTRA[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / 1e6;
        }
        (ms, n)
    }

    /// Prepare colour filtering against the immutable pre-stroke pixels.
    pub fn on_surface(brush: &BrushSettings, pre: &Surface, zoom: f32) -> Self {
        let t_prof = std::time::Instant::now();
        let mut renderer = Self::new(brush, Some(pre.format()), zoom);
        renderer.transports[0] = LaneTransport::new(&renderer.ctx.brush, pre);
        renderer.transports[1] = renderer.ctx.secondary.as_ref().and_then(|c| LaneTransport::new(&c.brush, pre));
        let needs_base = |b: &BrushSettings| {
            b.wet_edges && b.wet_edge.as_ref().is_some_and(|w| w.outline == WetOutline::Single && w.has_color_adjustment())
        };
        if needs_base(brush) || renderer.ctx.secondary.as_ref().is_some_and(|c| needs_base(&c.brush)) {
            renderer.material_base = Some(Arc::new(pre.clone()));
        }
        renderer.prof_mark(0, t_prof);
        renderer
    }

    /// Keep a copy of every primary dab (for tests and sequential tools).
    pub fn record_dabs(mut self) -> Self {
        self.all_dabs = Some(Vec::new());
        self
    }
    pub fn dabs(&self) -> &[Dab] {
        self.all_dabs.as_deref().unwrap_or(&[])
    }
    pub fn dab_count(&self) -> usize {
        self.dabs_done
    }
    /// Union of the dab rectangles so far.
    pub fn bounds(&self) -> Rect {
        self.dual.as_ref().filter(|_| self.ctx.secondary.is_some()).map_or(self.cov.bounds, |d| self.cov.bounds.union(&d.bounds))
    }

    fn raster_pending(&mut self) {
        let mut dabs = std::mem::take(&mut self.dab_buf);
        let mut duals = std::mem::take(&mut self.dual_buf);
        let wet = self.ctx.brush.wet_edges && !self.ctx.brush.erase;
        let single_settings = wet
            .then(|| {
                self.ctx
                    .brush
                    .wet_edge
                    .as_ref()
                    .filter(|w| w.outline == WetOutline::Single && w.has_color_adjustment())
            })
            .flatten();
        let mut native = [0.0f32; 8];
        let mut colors = Vec::new();
        let mut base_pixels = Vec::new();
        let mut canvas_colors = Vec::new();
        // Simple strokes have no grain or stroke texture state: rasterise the whole chunk's dabs in
        // parallel, then accumulate them in order. A chunk is many dabs, so this fills the cores
        // without paying rayon's dispatch cost once per 80 px dab.
        let simple_accum = self.transports.iter().all(Option::is_none)
            && self.dual.is_none()
            && !self.per_dab_color
            && self.ctx.brush.pigment.is_none()
            && !self.ctx.brush.paints_pattern()
            && self.ctx.brush.canvas_material.is_none()
            && self.ctx.brush.saturation_record_strength <= 0.0
            && self.ctx.brush.saturation_preserve_output <= 0.0;
        // Color Dynamics / per-dab colour can share the chunk-level parallel accumulation too:
        // each job carries its own uniform colour, so all dabs of the chunk accumulate in dab
        // order per tile without re-entering the per-tile parallel loop for every dab.
        let simple_accum_color = self.per_dab_color
            && self.fmt.is_some()
            && self.cov.nc > 0
            && self.cov.nc <= 4
            && !(wet
                && self
                    .ctx
                    .brush
                    .wet_edge
                    .as_ref()
                    .is_some_and(|w| w.outline == WetOutline::Single && w.has_color_adjustment()))
            && self.transports.iter().all(Option::is_none)
            && self.dual.is_none()
            && self.ctx.brush.pigment.is_none()
            && !self.ctx.brush.paints_pattern()
            && self.ctx.brush.canvas_material.is_none()
            && self.ctx.brush.saturation_record_strength <= 0.0
            && self.ctx.brush.saturation_preserve_output <= 0.0;
        // Wet edges carrying depth need the sequential accumulation to stay bit-identical; the
        // Watercolor style is the hot path this fusion exists for, so only it keeps the fused
        // round dabs.
        let wet_fusible = !wet
            || self
                .ctx
                .brush
                .wet_edge
                .as_ref()
                .is_some_and(|w| w.outline == WetOutline::Stroke && (w.style == WetStyle::Watercolor || w.strength.max(w.minimum_strength) > 0.0));
        if simple_accum && !round_batch_disabled() && wet_fusible {
            let rounds: Option<Vec<RoundDab>> = dabs.iter().map(|d| self.ctx.round_batch_dab(d)).collect();
            if let Some(rounds) = rounds {
                let bounds = rounds.iter().fold(Rect::EMPTY, |r, d| r.union(&d.rect));
                let t_rb = std::time::Instant::now();
                accumulate_round_batch(&mut self.cov, &rounds, bounds);
                if prof_on() {
                    self.prof[4] += t_rb.elapsed().as_nanos() as u64;
                }
                self.dabs_done += dabs.len();
                if let Some(all) = self.all_dabs.as_mut() {
                    all.extend_from_slice(&dabs);
                }
                dabs.clear();
                duals.clear();
                self.dab_buf = dabs;
                self.dual_buf = duals;
                return;
            }
        }
        let t_batch = std::time::Instant::now();
        let has_grain = self.ctx.brush.noise && self.ctx.brush.grain.is_some();
        let batch_ok = dabs.len() > 1
            && !self.ctx.brush.texture.enabled
            && (has_grain || (!self.ctx.brush.noise && self.ctx.brush.grain.is_none()));
        let mut batch = batch_ok.then(|| {
            if has_grain {
                // Grain: bake every missing tile for the chunk in one parallel pass (a single
                // dab only touches a few tiles, which barely fills the thread pool), then give
                // each dab a zero-copy tile view and rasterise the dabs in parallel.
                let g = self.ctx.brush.grain.as_ref();
                let rects: Vec<Rect> = dabs.iter().map(|d| self.ctx.dab_rect(d, false)).collect();
                let mut fields: Vec<GrainField> = (0..rects.len()).map(|_| GrainField::default()).collect();
                if let Some(g) = g {
                    let masked = g.mask_amount() > 0.0001;
                    let mut keys: Vec<(i32, i32)> = Vec::new();
                    let mut specs: Vec<(bool, i32, i32, usize, usize)> = Vec::with_capacity(rects.len());
                    let mut needed = 0usize;
                    for (r, d) in rects.iter().zip(dabs.iter()) {
                        let (w, h) = (r.width() as usize, r.height() as usize);
                        if d.grain_density <= 0.0001 {
                            specs.push((false, r.x0, r.y0, w, h));
                            continue;
                        }
                        let before = keys.len();
                        if let Some((cx, cy, ro, reach2)) = self.ctx.round_grain_circle(d) {
                            // The round raster runs its inner loop over a per-row span widened by
                            // 2 px, so prefetch with a 3 px margin around the true reach.
                            let rr = reach2.sqrt() + 3.0;
                            let pref_reach2 = rr * rr;
                            crate::material::round_circle_tiles(cx, cy, ro, pref_reach2, (0, 0), r.x0, r.y0, w, h, &mut keys);
                            if masked {
                                crate::material::round_circle_tiles(
                                    cx,
                                    cy,
                                    ro,
                                    pref_reach2,
                                    (crate::material::GRAIN_MASK_DX, crate::material::GRAIN_MASK_DY),
                                    r.x0,
                                    r.y0,
                                    w,
                                    h,
                                    &mut keys,
                                );
                            }
                        } else {
                            crate::material::rect_tiles(r.x0, r.y0, w, h, &mut keys);
                            if masked {
                                crate::material::rect_tiles(
                                    r.x0.saturating_add(crate::material::GRAIN_MASK_DX),
                                    r.y0.saturating_add(crate::material::GRAIN_MASK_DY),
                                    w,
                                    h,
                                    &mut keys,
                                );
                            }
                        }
                        needed = needed.max(keys.len() - before);
                        specs.push((true, r.x0, r.y0, w, h));
                    }
                    self.grain_cache.prefetch_and_fill_views(g, &keys, &specs, &mut fields, needed);
                }
                dabs.par_iter()
                    .zip(rects.into_par_iter())
                    .zip(fields.into_par_iter())
                    .map(|((d, rect), mut field)| {
                        let mut out = Vec::new();
                        let mut dep = Vec::new();
                        let mut cache = GrainCache::default();
                        let big = rect.width() as usize * rect.height() as usize > 65536;
                        self.ctx.rasterize_into_cached(d, false, rect, &mut out, if wet { Some(&mut dep) } else { None }, Some((&mut cache, &mut field)), big);
                        (rect, out, dep)
                    })
                    .collect::<Vec<_>>()
            } else {
                dabs.par_iter()
                    .map(|d| {
                        let rect = self.ctx.dab_rect(d, false);
                        let mut out = Vec::new();
                        let mut dep = Vec::new();
                        self.ctx.rasterize_into_cached(d, false, rect, &mut out, if wet { Some(&mut dep) } else { None }, None, false);
                        (rect, out, dep)
                    })
                    .collect::<Vec<_>>()
            }
        });
        if prof_on() {
            self.prof[2] += t_batch.elapsed().as_nanos() as u64;
        }
        let single_batch_ok = single_settings.is_some()
            && self.per_dab_color
            && self.fmt.is_some()
            && self.transports.iter().all(Option::is_none)
            && self.dual.is_none()
            && self.ctx.brush.pigment.is_none()
            && !self.ctx.brush.paints_pattern()
            && self.ctx.brush.canvas_material.is_none()
            && self.ctx.brush.saturation_record_strength <= 0.0
            && self.ctx.brush.saturation_preserve_output <= 0.0
            && !self.ctx.brush.noise
            && self.ctx.brush.grain.is_none()
            && !self.ctx.brush.texture.enabled;
        if single_batch_ok && let (Some(b), Some(f), Some(ws)) = (batch.as_ref(), self.fmt, single_settings) {
            let jobs: Vec<SingleBatchJob> = dabs
                .iter()
                .zip(b.iter())
                .map(|(d, (rect, out, dep))| SingleBatchJob {
                    rect: *rect,
                    vals: out.as_slice(),
                    depths: dep.as_slice(),
                    ceil: d.opacity,
                    d_color: d.color,
                    wet: d.wet_edge,
                    cs: ws.color_strength(d.wet_edge.strength),
                    ps_target: ws.constant_target(d.color),
                })
                .collect();
            let bounds = dabs.iter().fold(Rect::EMPTY, |r, d| r.union(&self.ctx.dab_rect(d, false)));
            let base = self.material_base.as_deref();
            let t_sb = std::time::Instant::now();
            self.cov.accumulate_single_batch(&jobs, bounds, ws, f, base);
            if prof_on() {
                self.prof[3] += t_sb.elapsed().as_nanos() as u64;
            }
            self.dabs_done += dabs.len();
            if let Some(all) = self.all_dabs.as_mut() {
                all.extend_from_slice(&dabs);
            }
            dabs.clear();
            duals.clear();
            self.dab_buf = dabs;
            self.dual_buf = duals;
            return;
        }
        if (simple_accum || simple_accum_color) && let Some(b) = batch.as_ref() {
            let brush = &self.ctx.brush;
            let jobs: Vec<AccumJob> = dabs
                .iter()
                .zip(b.iter())
                .map(|(d, (rect, out, dep))| AccumJob {
                    rect: *rect,
                    vals: out,
                    ceil: d.opacity,
                    depth: if wet && !dep.is_empty() { Some(dep.as_slice()) } else { None },
                    wet: if wet {
                        brush.wet_edge.as_ref().map(|w| (d.wet_edge, (w.outline == WetOutline::Single).then(|| w.color_strength(d.wet_edge.strength))))
                    } else {
                        None
                    },
                    color: if self.per_dab_color {
                        self.fmt.map(|f| {
                            let mut native = [0.0f32; 8];
                            from_rgba_into(&f, d.color, &mut native);
                            let nc = self.cov.nc.min(4);
                            let mut c = [0.0f32; 4];
                            c[..nc].copy_from_slice(&native[..nc]);
                            c
                        })
                    } else {
                        None
                    },
                })
                .collect();
            let bounds = dabs.iter().fold(Rect::EMPTY, |r, d| r.union(&self.ctx.dab_rect(d, false)));
            let t_sa = std::time::Instant::now();
            accumulate_batch(&mut self.cov, &jobs, bounds);
            if prof_on() {
                self.prof[4] += t_sa.elapsed().as_nanos() as u64;
            }
            self.dabs_done += dabs.len();
            if let Some(all) = self.all_dabs.as_mut() {
                all.extend_from_slice(&dabs);
            }
            dabs.clear();
            duals.clear();
            self.dab_buf = dabs;
            self.dual_buf = duals;
            return;
        }
        let t_loop = std::time::Instant::now();
        let mut t_transport = 0u64;
        for (dab_index, d) in dabs.iter().enumerate() {
            let rect = if let Some(b) = batch.as_mut() {
                let (rect, out, dep) = std::mem::replace(&mut b[dab_index], (Rect::EMPTY, Vec::new(), Vec::new()));
                self.scratch = out;
                self.depth_scratch = dep;
                rect
            } else {
                self.ctx.texture_origin.get_or_insert(d.center);
                self.ctx.texture_tip = Some(*d);
                let rect = self.ctx.dab_rect(d, false);
                // Wet Edges acts on the whole stroke (#2088): the dab records how deep it reaches each
                // pixel and the stroke darkens its own rim when composited, not every dab's.
                self.ctx.rasterize_into_cached(
                    d,
                    false,
                    rect,
                    &mut self.scratch,
                    wet.then_some(&mut self.depth_scratch),
                    Some((&mut self.grain_cache, &mut self.grain_field)),
                    true,
                );
                rect
            };
            let single =
                self.ctx.brush.wet_edge.as_ref().filter(|w| wet && w.outline == WetOutline::Single && w.has_color_adjustment());
            let pattern = self.ctx.brush.paints_pattern().then_some(self.ctx.brush.sampled_pattern.as_ref()).flatten();
            let col = if let (Some(pattern), Some(f)) = (pattern, self.fmt) {
                if single.is_some()
                    && let Some(base) = &self.material_base
                {
                    base.read_region_into(rect, &mut base_pixels);
                }
                let width = rect.width() as usize;
                let scale = pattern.width.max(pattern.height) as f32 / (2.0 * d.radius).max(1.0);
                let filled = single.is_none()
                    && fill_pattern_colors(pattern, rect, d.center.x as f32, d.center.y as f32, scale, f, &mut self.scratch, &mut colors);
                if !filled {
                    colors.clear();
                    let plan = (pattern.width > 0 && pattern.height > 0 && pattern.pixels.len() == pattern.width as usize * pattern.height as usize)
                        .then(|| PatternDab::new(pattern, rect, d.center.x as f32, d.center.y as f32, scale));
                    for (i, coverage) in self.scratch.iter_mut().enumerate() {
                        let mut rgba = if let Some(plan) = &plan {
                            plan.sample(&pattern.pixels, i % width, i / width)
                        } else {
                            pattern.sample_pigment(
                                scale * (rect.x0 as f32 + (i % width) as f32 + 0.5 - d.center.x as f32),
                                scale * (rect.y0 as f32 + (i / width) as f32 + 0.5 - d.center.y as f32),
                            )
                        };
                        *coverage *= rgba[3];
                        if let Some(w) = single {
                            let channels = f.channels();
                            let base = base_pixels.get(i * channels..(i + 1) * channels).map_or([0.0; 4], |p| to_rgba(&f, p));
                            rgba = w.color(rgba, base, self.depth_scratch[i], d.wet_edge);
                        }
                        from_rgba_into(&f, rgba, &mut native);
                        colors.extend_from_slice(&native[..f.mode.color_channels()]);
                    }
                }
                Some((colors.as_slice(), true))
            } else {
                match (self.per_dab_color, self.fmt, single) {
                    (true, Some(f), Some(w)) => {
                        let nc = f.mode.color_channels();
                        let n = f.channels();
                        colors.clear();
                        if let Some(base) = &self.material_base {
                            base.read_region_into(rect, &mut base_pixels);
                        } else {
                            base_pixels.clear();
                        }
                        let len = self.scratch.len();
                        colors.resize(len * nc, 0.0);
                        let width = rect.width() as usize;
                        let rgba8 = f.mode == ColorMode::Rgb && f.alpha && n == 4 && nc == 3;
                        let cs = w.color_strength(d.wet_edge.strength);
                        let ps_target = w.constant_target(d.color);
                        let (depth, base_px) = (&self.depth_scratch, &base_pixels);
                        if width > 0 && len >= width && width * nc > 0 && !colors.is_empty() {
                            colors.par_chunks_mut(width * nc).enumerate().for_each(|(row, out_row)| {
                                let start = row * width;
                                for xx in 0..width {
                                    let i = start + xx;
                                    if i >= len {
                                        break;
                                    }
                                    let out = &mut out_row[xx * nc..(xx + 1) * nc];
                                    if let Some(target) = ps_target {
                                        let rgba = WetEdgeSettings::color_with_target(d.color, target, cs * depth[i]);
                                        if rgba8 {
                                            out.copy_from_slice(&rgba[..3]);
                                        } else {
                                            let mut encoded = [0.0; 8];
                                            from_rgba_into(&f, rgba, &mut encoded);
                                            out.copy_from_slice(&encoded[..nc]);
                                        }
                                    } else if rgba8 {
                                        let base = base_px.get(i * 4..i * 4 + 4).map_or([0.0; 4], |p| [p[0], p[1], p[2], p[3]]);
                                        let rgba = w.color_with_effect(d.color, base, cs * depth[i]);
                                        out.copy_from_slice(&rgba[..3]);
                                    } else {
                                        let base = base_px.get(i * n..(i + 1) * n).map_or([0.0; 4], |p| to_rgba(&f, p));
                                        let rgba = w.color(d.color, base, depth[i], d.wet_edge);
                                        let mut encoded = [0.0; 8];
                                        from_rgba_into(&f, rgba, &mut encoded);
                                        out.copy_from_slice(&encoded[..nc]);
                                    }
                                }
                            });
                        }
                        Some((colors.as_slice(), true))
                    }
                    (true, Some(f), None) => {
                        from_rgba_into(&f, d.color, &mut native);
                        Some((&native[..f.mode.color_channels()], false))
                    }
                    _ => None,
                }
            };
            let col = if let (Some(material), Some(f)) = (&self.ctx.brush.canvas_material, self.fmt) {
                canvas_colors.clear();
                let nc = f.mode.color_channels();
                let width = rect.width() as usize;
                for i in 0..self.scratch.len() {
                    let mut rgba = d.color;
                    if let Some((values, per_pixel)) = col {
                        let off = if per_pixel { i * nc } else { 0 };
                        let mut value = [0.0; 8];
                        value[..nc].copy_from_slice(&values[off..off + nc]);
                        if let Some(ai) = alpha_index(&f) {
                            value[ai] = d.color[3];
                        }
                        rgba = to_rgba(&f, &value[..f.channels()]);
                    }
                    let rgb = material.pigment_response(
                        [rgba[0], rgba[1], rgba[2]],
                        [rect.x0 as f32 + (i % width) as f32 + 0.5, rect.y0 as f32 + (i / width) as f32 + 0.5],
                        self.ctx.brush.opacity,
                        d.alpha,
                    );
                    rgba[..3].copy_from_slice(&rgb);
                    let mut encoded = [0.0; 8];
                    from_rgba_into(&f, rgba, &mut encoded);
                    canvas_colors.extend_from_slice(&encoded[..nc]);
                }
                Some((canvas_colors.as_slice(), true))
            } else {
                col
            };
            let material = if wet {
                self.ctx.brush.wet_edge.as_ref().map(|w| (d.wet_edge, (w.outline == WetOutline::Single).then(|| w.color_strength(d.wet_edge.strength))))
            } else {
                None
            };
            if let Some(transport) = self.transports[0].as_mut() {
                let tt = std::time::Instant::now();
                if transport.queueable(d) && col.is_none() {
                    transport.queue(d, rect, &self.scratch);
                } else {
                    transport.process_pending();
                    transport.dab(&self.ctx, d, rect, &self.scratch, col);
                }
                if prof_on() {
                    t_transport += tt.elapsed().as_nanos() as u64;
                }
            } else {
            }
            self.cov.accumulate_wet(
                rect,
                &self.scratch,
                d.opacity,
                col,
                wet.then_some(&self.depth_scratch[..]),
                material,
                self.fmt
                    .filter(|_| self.ctx.brush.saturation_record_strength > 0.0 || self.ctx.brush.saturation_preserve_output > 0.0)
                    .map(|f| (self.ctx.brush.saturation_record_strength, self.ctx.brush.saturation_preserve_output, self.ctx.brush.opacity, f)),
            );
            let motion = dab_motion(&mut self.previous_centers[0], d);
            self.cov.accumulate_pigment(&self.ctx, d, rect, &self.scratch, motion);
            // Bounds track the full dab rectangle (even fully transparent parts), like the damage.
            self.cov.bounds = self.cov.bounds.union(&rect);
        }
        if prof_on() {
            self.prof[5] += t_loop.elapsed().as_nanos() as u64;
            self.prof[14] += t_transport;
        }
        if let Some(dm) = self.dual.as_mut() {
            for d in &duals {
                if let Some(ctx) = self.ctx.secondary.as_mut() {
                    ctx.texture_origin.get_or_insert(d.center);
                    ctx.texture_tip = Some(*d);
                }
                let rect = self.ctx.dab_rect(d, true);
                let secondary = self.ctx.secondary.as_ref();
                let secondary_brush = secondary.map(|ctx| &ctx.brush);
                let wet_settings = secondary_brush.map_or(self.ctx.brush.dual_brush.wet_edge.as_ref(), |b| b.wet_edge.as_ref());
                let wet = secondary_brush.map_or(self.ctx.brush.dual_brush.wet_edges, |b| b.wet_edges) && !self.ctx.brush.erase;
                self.ctx.rasterize_into_cached(
                    d,
                    true,
                    rect,
                    &mut self.scratch,
                    wet.then_some(&mut self.depth_scratch),
                    Some((&mut self.grain_cache_dual, &mut self.grain_field_dual)),
                    true,
                );
                let material = if wet {
                    wet_settings.map(|w| (d.wet_edge, (w.outline == WetOutline::Single).then(|| w.color_strength(d.wet_edge.strength))))
                } else {
                    None
                };
                let single =
                    wet.then_some(wet_settings).flatten().filter(|w| w.outline == WetOutline::Single && w.has_color_adjustment());
                if single.is_some()
                    && let (Some(base), Some(_)) = (&self.material_base, self.fmt)
                {
                    base.read_region_into(rect, &mut base_pixels);
                }
                let col = if let (Some(ctx), Some(f)) = (secondary, self.fmt) {
                    let mut filled = false;
                    if single.is_none()
                        && ctx.brush.canvas_material.is_none()
                        && ctx.brush.paints_pattern()
                        && let Some(p) = &ctx.brush.sampled_pattern
                    {
                        filled = fill_pattern_colors(p, rect, d.center.x as f32, d.center.y as f32, 1.0, f, &mut self.scratch, &mut colors);
                    }
                    if !filled {
                        colors.clear();
                        let width = rect.width() as usize;
                        for (i, coverage) in self.scratch.iter_mut().enumerate() {
                            let mut rgba = if ctx.brush.paints_pattern() {
                                if let Some(p) = &ctx.brush.sampled_pattern {
                                    let rgba = p.sample_pigment(
                                        rect.x0 as f32 + (i % width) as f32 + 0.5 - d.center.x as f32,
                                        rect.y0 as f32 + (i / width) as f32 + 0.5 - d.center.y as f32,
                                    );
                                    *coverage *= rgba[3];
                                    rgba
                                } else {
                                    d.color
                                }
                            } else {
                                d.color
                            };
                            if let Some(material) = &ctx.brush.canvas_material {
                                let rgb = material.pigment_response(
                                    [rgba[0], rgba[1], rgba[2]],
                                    [rect.x0 as f32 + (i % width) as f32 + 0.5, rect.y0 as f32 + (i / width) as f32 + 0.5],
                                    ctx.brush.opacity,
                                    d.alpha,
                                );
                                rgba[..3].copy_from_slice(&rgb);
                            }
                            if let Some(ws) = single {
                                let n = f.channels();
                                let base = base_pixels.get(i * n..(i + 1) * n).map_or([0.0; 4], |p| to_rgba(&f, p));
                                rgba = ws.color(rgba, base, self.depth_scratch[i], d.wet_edge);
                            }
                            from_rgba_into(&f, rgba, &mut native);
                            colors.extend_from_slice(&native[..f.mode.color_channels()]);
                        }
                    }
                    Some((colors.as_slice(), true))
                } else {
                    None
                };
                let ceiling = secondary.map_or(1.0, |ctx| ctx.brush.opacity) * d.opacity;
                if let (Some(transport), Some(ctx)) = (self.transports[1].as_mut(), secondary) {
                    transport.dab(ctx, d, rect, &self.scratch, col);
                }
                dm.accumulate_wet(
                    rect,
                    &self.scratch,
                    ceiling,
                    col,
                    wet.then_some(&self.depth_scratch[..]),
                    material,
                    self.fmt.and_then(|f| {
                        secondary_brush
                            .filter(|b| b.saturation_record_strength > 0.0 || b.saturation_preserve_output > 0.0)
                            .map(|b| (b.saturation_record_strength, b.saturation_preserve_output, b.opacity, f))
                    }),
                );
                let motion = dab_motion(&mut self.previous_centers[1], d);
                if let Some(ctx) = secondary {
                    dm.accumulate_pigment(ctx, d, rect, &self.scratch, motion);
                }
            }
        }
        self.dabs_done += dabs.len();
        if let Some(all) = self.all_dabs.as_mut() {
            all.extend_from_slice(&dabs);
        }
        for t in self.transports.iter_mut().flatten() {
            let tt = std::time::Instant::now();
            t.process_pending();
            if prof_on() {
                self.prof[6] += tt.elapsed().as_nanos() as u64;
            }
        }
        dabs.clear();
        duals.clear();
        self.dab_buf = dabs;
        self.dual_buf = duals;
    }

    /// See [`DabGenerator::wants_time`].
    pub fn wants_time(&self) -> bool {
        self.generator.wants_time()
    }

    /// The string between the brush and the pointer while smoothing lags (see
    /// [`Smoother::string`](crate::dynamics::Smoother::string)).
    pub fn smoothing_string(&self) -> Option<([f64; 2], [f64; 2])> {
        self.generator.smoothing_string()
    }

    /// Feed input points (any chunking gives the same result).
    pub fn push(&mut self, pts: &[StrokePoint]) {
        self.generator.push(pts, &mut self.dab_buf, &mut self.dual_buf);
        let t_prof = std::time::Instant::now();
        self.raster_pending();
        self.prof_mark(1, t_prof);
    }

    /// End of stroke (smoothing catch-up, a lone first point).
    pub fn finish(&mut self) {
        self.generator.finish(&mut self.dab_buf, &mut self.dual_buf);
        self.raster_pending();
    }

    /// The primary dabs finishing the stroke now would add, without finishing it: for live
    /// previews of sequential-dab tools, which run each dab themselves (see [`tail_preview`](Self::tail_preview)).
    pub fn tail_dabs(&self) -> Vec<Dab> {
        let mut generator = self.generator.clone();
        let (mut dabs, mut duals) = (Vec::new(), Vec::new());
        generator.finish(&mut dabs, &mut duals);
        dabs
    }

    /// What finishing the stroke now would add (the smoothing catch-up tail to the last point, or
    /// a lone first dab), for live previews: a renderer holding copies of the coverage tiles the
    /// tail touches with the tail rendered in, so its `composite` draws exactly those tiles as
    /// [`finish`](Self::finish) would leave them. `None` when finishing adds nothing.
    pub fn tail_preview(&self) -> Option<StrokeRenderer> {
        let mut generator = self.generator.clone();
        let (mut dabs, mut duals) = (Vec::new(), Vec::new());
        generator.finish(&mut dabs, &mut duals);
        if dabs.is_empty() && duals.is_empty() {
            return None;
        }
        let mut keys = HashSet::new();
        for r in dabs.iter().map(|d| self.ctx.dab_rect(d, false)).chain(duals.iter().map(|d| self.ctx.dab_rect(d, true))) {
            if r.is_empty() {
                continue;
            }
            for ty in r.y0.div_euclid(COV_TILE)..=(r.y1 - 1).div_euclid(COV_TILE) {
                for tx in r.x0.div_euclid(COV_TILE)..=(r.x1 - 1).div_euclid(COV_TILE) {
                    keys.insert((tx, ty));
                }
            }
        }
        let subset = |m: &CoverageMap| CoverageMap {
            tiles: keys.iter().filter_map(|k| m.tiles.get(k).map(|t| (*k, t.clone()))).collect(),
            nc: m.nc,
            bounds: m.bounds,
            dirty: HashSet::new(),
        };
        let mut t = StrokeRenderer {
            ctx: self.ctx.clone(),
            generator,
            cov: subset(&self.cov),
            dual: self.dual.as_ref().map(subset),
            fmt: self.fmt,
            per_dab_color: self.per_dab_color,
            material_base: self.material_base.clone(),
            material_candidates: self.material_candidates.clone(),
            previous_centers: self.previous_centers,
            transports: self.transports.clone(),
            dabs_done: self.dabs_done,
            scratch: Vec::new(),
            depth_scratch: Vec::new(),
            grain_cache: GrainCache::default(),
            grain_field: GrainField::default(),
            grain_cache_dual: GrainCache::default(),
            grain_field_dual: GrainField::default(),
            dab_buf: dabs,
            dual_buf: duals,
            all_dabs: None,
            prof: [0; 24],
            prof_count: [0; 8],
        };
        t.raster_pending();
        // Tiles whose coverage the tail doesn't change still composite the same: redraw them all.
        t.cov.dirty.extend(t.cov.tiles.keys().copied());
        Some(t)
    }

    /// Mark the coverage tiles over `r` for the next `composite` (e.g. to redraw over a preview).
    pub fn mark_dirty(&mut self, r: Rect) {
        if r.is_empty() {
            return;
        }
        for ty in r.y0.div_euclid(COV_TILE)..=(r.y1 - 1).div_euclid(COV_TILE) {
            for tx in r.x0.div_euclid(COV_TILE)..=(r.x1 - 1).div_euclid(COV_TILE) {
                if self.cov.tiles.contains_key(&(tx, ty)) {
                    self.cov.dirty.insert((tx, ty));
                }
            }
        }
    }

    /// The coverage tiles touched since the last call (or `composite`), as one rectangle clipped to
    /// the stroke bounds, and forget them: what a live preview that composites its own paint has
    /// to redraw.
    pub fn take_dirty_rect(&mut self) -> Rect {
        let r = self
            .cov
            .take_dirty()
            .into_iter()
            .fold(Rect::EMPTY, |acc, (tx, ty)| acc.union(&Rect::new(tx * COV_TILE, ty * COV_TILE, (tx + 1) * COV_TILE, (ty + 1) * COV_TILE)));
        if let Some(d) = self.dual.as_mut() {
            d.dirty.clear();
        }
        r.intersect(&self.bounds())
    }

    /// Final coverage over `r`, one value per pixel in rows (as [`dense_coverage`](Self::dense_coverage)
    /// over its bounds).
    pub fn coverage_in(&self, r: Rect) -> Vec<f32> {
        (r.y0..r.y1).flat_map(|y| (r.x0..r.x1).map(move |x| (x, y))).map(|(x, y)| self.coverage_at(x, y)).collect()
    }

    fn expand_keys(keys: &mut HashSet<(i32, i32)>) {
        let changed: Vec<_> = keys.iter().copied().collect();
        for (x, y) in changed {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    keys.insert((x + dx, y + dy));
                }
            }
        }
    }

    fn spatial_wet(&self) -> bool {
        let b = &self.ctx.brush;
        let spatial = |w: &crate::material::WetEdgeSettings| w.style == WetStyle::Watercolor2 && w.outline == WetOutline::Stroke;
        (b.wet_edges && b.wet_edge.as_ref().is_some_and(spatial))
            || self.ctx.secondary.as_ref().is_some_and(|c| c.brush.wet_edges && c.brush.wet_edge.as_ref().is_some_and(spatial))
            || (self.ctx.secondary.is_none() && b.dual_brush.enabled && b.dual_brush.wet_edges && b.dual_brush.wet_edge.as_ref().is_some_and(spatial))
    }

    fn wet_pixel(&self, dual: bool, x: i32, y: i32) -> (f32, f32, ResolvedWet) {
        let map = if dual { self.dual.as_ref().unwrap_or(&self.cov) } else { &self.cov };
        let mut sampler = TileSampler::new(map);
        self.wet_pixel_sampled(dual, x, y, &mut sampler)
    }

    fn wet_pixel_sampled(&self, dual: bool, x: i32, y: i32, sampler: &mut TileSampler) -> (f32, f32, ResolvedWet) {
        self.wet_pixel_sampled_patch(dual, x, y, sampler, None)
    }

    fn wet_pixel_sampled_patch(&self, dual: bool, x: i32, y: i32, sampler: &mut TileSampler, patch: Option<&CovPatch>) -> (f32, f32, ResolvedWet) {
        let b = &self.ctx.brush;
        let c = sampler.get(x, y);
        let ws = if dual {
            if let Some(ctx) = &self.ctx.secondary {
                ctx.brush.wet_edges.then_some(ctx.brush.wet_edge.as_ref()).flatten()
            } else {
                b.dual_brush.wet_edges.then_some(b.dual_brush.wet_edge.as_ref()).flatten()
            }
        } else {
            b.wet_edges.then_some(b.wet_edge.as_ref()).flatten()
        };
        let (wet, single_edge) = sampler.material_at(x, y);
        let Some(ws) = ws.filter(|_| !b.erase) else { return (c, 0.0, wet) };
        if c <= 0.0 {
            return (0.0, 0.0, wet);
        }
        if ws.outline == WetOutline::Single {
            return (c, single_edge, wet);
        }
        let edge = if ws.style == WetStyle::Watercolor2 {
            match patch {
                Some(p) => ws.spatial_edge_slice(c, wet.width, x, y, &p.data, p.x0, p.y0, p.w),
                None => ws.spatial_edge(c, wet.width, x, y, |px, py| sampler.get(px, py)),
            }
        } else {
            let (edge, alpha) = ws.stroke_eval(c, wet);
            return (alpha, edge, wet);
        };
        (ws.alpha(c, edge, wet), edge, wet)
    }

    fn material_color(&self, src: [f32; 4], base: [f32; 4], x: i32, y: i32) -> [f32; 4] {
        self.material_color_wet(src, base, x, y, None)
    }

    fn material_color_wet(&self, mut src: [f32; 4], base: [f32; 4], x: i32, y: i32, primary: Option<(f32, f32, ResolvedWet)>) -> [f32; 4] {
        let b = &self.ctx.brush;
        if b.erase {
            return src;
        }
        if b.wet_edges
            && let Some(ws) = b.wet_edge.as_ref().filter(|w| w.outline != WetOutline::Single)
        {
            let (_, edge, wet) = primary.unwrap_or_else(|| self.wet_pixel(false, x, y));
            src = ws.color(src, base, edge, wet);
        }
        if self.ctx.secondary.is_none()
            && self.dual.is_some()
            && b.dual_brush.wet_edges
            && let Some(ws) = &b.dual_brush.wet_edge
        {
            let (_, edge, wet) = self.wet_pixel(true, x, y);
            src = if ws.outline == WetOutline::Single { ws.color_with_effect(src, base, edge) } else { ws.color(src, base, edge, wet) };
        }
        src
    }

    fn transported_output(&self, destination: [f32; 4], normal: [f32; 4], x: i32, y: i32, selection: f32) -> [f32; 4] {
        if self.transports.iter().all(Option::is_none) {
            return normal;
        }
        let brush = &self.ctx.brush;
        // Plain mix strokes (single lane, no wet edges, texture, material or attributes) output the
        // transported pixel unchanged: coverage already shaped it, opacity is 1. A non-Normal Mode
        // still needs its blend pass, so such strokes take the general path below.
        if self.dual.is_none()
            && !brush.color_attributes.enabled
            && brush.wet_edge.is_none()
            && !brush.texture.enabled
            && !brush.halftone.enabled
            && self.ctx.texture.is_none()
            && brush.canvas_material.is_none()
            && brush.dual_brush.primary_strength >= 1.0
            && brush.opacity >= 0.999
            && matches!(brush.mode, BlendMode::Normal | BlendMode::Dissolve)
            && let Some(t) = &self.transports[0]
        {
            return t.visible().rgba(x, y);
        }
        let lane_source = |map: &CoverageMap, b: &BrushSettings| {
            let c = map.get(x, y);
            let mut source = b.color;
            let (tx, ty) = (x.div_euclid(COV_TILE), y.div_euclid(COV_TILE));
            let i = ((y - ty * COV_TILE) * COV_TILE + x - tx * COV_TILE) as usize;
            if let (Some(tile), Some(fmt)) = (map.tiles.get(&(tx, ty)), self.fmt)
                && c > 0.0
                && !tile.col.is_empty()
            {
                let mut px = [0.0; 8];
                from_rgba_into(&fmt, source, &mut px);
                for (ch, v) in px.iter_mut().take(map.nc).enumerate() {
                    *v = tile.col[i * map.nc + ch] / c;
                }
                source = to_rgba(&fmt, &px[..fmt.channels()]);
            }
            source
        };
        let lane_wet_color = |secondary: bool, b: &BrushSettings, value: [f32; 4]| {
            if !secondary {
                return self.material_color(value, destination, x, y);
            }
            if b.wet_edges
                && let Some(w) = b.wet_edge.as_ref().filter(|w| w.outline == WetOutline::Stroke)
            {
                let (_, edge, wet) = self.wet_pixel(true, x, y);
                w.color(value, destination, edge, wet)
            } else {
                value
            }
        };
        let primary = self.transports[0].as_ref().map_or_else(
            || {
                let source = self.material_color(lane_source(&self.cov, brush), destination, x, y);
                let coverage = self.wet_pixel(false, x, y).0 * brush.opacity;
                self.fmt.map_or_else(
                    || photocraft_color::blend::composite(brush.mode, destination, source, coverage),
                    |fmt| lane_composite(&fmt, brush, destination, source, coverage, false),
                )
            },
            |t| {
                let value = t.visible().rgba(x, y);
                let value = paint_mode_over(brush.mode, destination, lane_wet_color(false, brush, value));
                lane_color_attribute_value(&brush.color_attributes, value, destination, self.cov.get(x, y))
            },
        );
        let output: [f32; 4] = if let (Some(ctx), Some(dm)) = (&self.ctx.secondary, &self.dual) {
            let secondary = self.transports[1].as_ref().map_or_else(
                || {
                    let c = self.wet_pixel(true, x, y).0;
                    let source = lane_wet_color(true, &ctx.brush, lane_source(dm, &ctx.brush));
                    self.fmt.map_or_else(
                        || photocraft_color::blend::composite(ctx.brush.mode, destination, source, c),
                        |fmt| lane_composite(&fmt, &ctx.brush, destination, source, c, false),
                    )
                },
                |t| {
                    let value = t.visible().rgba(x, y);
                    let value = paint_mode_over(ctx.brush.mode, destination, lane_wet_color(true, &ctx.brush, value));
                    lane_color_attribute_value(&ctx.brush.color_attributes, value, destination, dm.get(x, y))
                },
            );
            let p = self.cov.get(x, y) * brush.opacity * brush.dual_brush.primary_strength;
            let d = dm.get(x, y) * brush.dual_brush.secondary_strength;
            let weight = (d / (p + d).max(0.0001)).clamp(0.0, 1.0);
            let union = p + d - p * d;
            let filtered = self.coverage_at(x, y);
            let factor = (filtered / union.max(0.0001)).clamp(0.0, 1.0);
            std::array::from_fn(|i| destination[i] + (primary[i] + (secondary[i] - primary[i]) * weight - destination[i]) * factor)
        } else {
            let base = self.cov.get(x, y);
            let masked = self.coverage_at(x, y);
            let factor = if base > 0.0 { (masked / base).clamp(0.0, 1.0) } else { 0.0 };
            let opacity = if brush.halftone.enabled { 1.0 } else { brush.opacity };
            std::array::from_fn(|i| destination[i] + (primary[i] - destination[i]) * factor * opacity)
        };
        let mut result = std::array::from_fn(|i| destination[i] + (output[i] - destination[i]) * selection);
        if brush.erase {
            result = normal;
        }
        result
    }

    fn shade_pigment(
        &self,
        normal: [f32; 4],
        x: i32,
        y: i32,
        pre: &Surface,
        candidates: &HashMap<(i32, i32), Arc<[[f32; 4]]>>,
        selection: Option<&Surface>,
    ) -> [f32; 4] {
        let mut selected = [0.0; 8];
        let selection_value = selection.map_or(1.0, |s| {
            s.read_pixel(x, y, &mut selected);
            selected[0]
        });
        if self.coverage_at(x, y) * selection_value <= 0.0 {
            return normal;
        }
        let bilinear = |point: [f32; 2], read: &dyn Fn(i32, i32) -> [f32; 4]| {
            let (ix, iy) = (point[0].floor() as i32, point[1].floor() as i32);
            let (fx, fy) = (point[0] - point[0].floor(), point[1] - point[1].floor());
            let (a, b, c, d) = (read(ix, iy), read(ix + 1, iy), read(ix, iy + 1), read(ix + 1, iy + 1));
            std::array::from_fn(|i| (a[i] + (b[i] - a[i]) * fx) * (1.0 - fy) + (c[i] + (d[i] - c[i]) * fx) * fy)
        };
        let source = |xx: i32, yy: i32| {
            let (tx, ty) = (xx.div_euclid(COV_TILE), yy.div_euclid(COV_TILE));
            let i = ((yy - ty * COV_TILE) * COV_TILE + xx - tx * COV_TILE) as usize;
            candidates.get(&(tx, ty)).and_then(|v| v.get(i)).copied().unwrap_or_else(|| pre.rgba(xx, yy))
        };
        let shade_lane = |map: &CoverageMap| {
            let (tx, ty) = (x.div_euclid(COV_TILE), y.div_euclid(COV_TILE));
            let i = ((y - ty * COV_TILE) * COV_TILE + x - tx * COV_TILE) as usize;
            let tile = map.tiles.get(&(tx, ty));
            let settings = tile.and_then(|t| t.pigment_settings.get(i)).copied().unwrap_or_default();
            let motion = tile.and_then(|t| t.pigment_motion.get(i)).copied().unwrap_or([0.0; 2]);
            let material = |xx: i32, yy: i32| {
                let raw = map.pigment_at(xx, yy);
                let mut selected = [0.0; 8];
                let selection = selection.map_or(1.0, |s| {
                    s.read_pixel(xx, yy, &mut selected);
                    selected[0]
                });
                let opacity = if self.ctx.secondary.is_some() || self.ctx.brush.halftone.enabled { 1.0 } else { self.ctx.brush.opacity };
                let coverage = (self.coverage_at(xx, yy) * opacity * selection).clamp(0.0, 1.0);
                if raw[3] > 0.0 { raw.map(|v| v * coverage / raw[3]) } else { [0.0, 0.0, 0.0, coverage] }
            };
            crate::pigment_material::shade(
                normal,
                settings,
                settings.pressure,
                motion,
                |o| bilinear([x as f32 + o[0], y as f32 + o[1]], &material),
                |o| bilinear([x as f32 + o[0], y as f32 + o[1]], &source),
            )
        };
        let primary = shade_lane(&self.cov);
        if let (Some(_), Some(dm)) = (&self.ctx.secondary, &self.dual) {
            let secondary = shade_lane(dm);
            let p = self.cov.get(x, y) * self.ctx.brush.opacity * self.ctx.brush.dual_brush.primary_strength;
            let d = dm.get(x, y) * self.ctx.brush.dual_brush.secondary_strength;
            let w = (d / (p + d).max(0.0001)).clamp(0.0, 1.0);
            std::array::from_fn(|i| primary[i] + (secondary[i] - primary[i]) * w)
        } else {
            primary
        }
    }

    /// Final stroke coverage at a pixel (stroke-level masks applied, before opacity/selection).
    pub fn coverage_at(&self, x: i32, y: i32) -> f32 {
        self.coverage_at_wet(None, x, y)
    }

    /// [`coverage_at`](Self::coverage_at) with an already-resolved primary Wet Edges pixel. The
    /// composite resolves it for colour anyway; passing it here avoids a second 48-tap stencil.
    #[inline]
    fn coverage_at_wet(&self, primary: Option<(f32, f32, ResolvedWet)>, x: i32, y: i32) -> f32 {
        let mut ps = TileSampler::new(&self.cov);
        let mut ds = self.dual.as_ref().map(TileSampler::new);
        self.coverage_at_wet_sampled(primary, x, y, &mut ps, ds.as_mut())
    }

    #[inline]
    fn coverage_at_wet_sampled(
        &self,
        primary: Option<(f32, f32, ResolvedWet)>,
        x: i32,
        y: i32,
        ps: &mut TileSampler,
        mut ds: Option<&mut TileSampler>,
    ) -> f32 {
        let c = ps.get(x, y);
        if c <= 0.0 && self.ctx.secondary.is_none() {
            return 0.0;
        }
        let b = &self.ctx.brush;
        if b.wet_edge.is_none() && b.dual_brush.wet_edge.is_none() && self.ctx.secondary.as_ref().is_none_or(|c| c.brush.wet_edge.is_none()) {
            return self.ctx.stroke_mask_wet(c, ds.as_mut().map(|d| d.get(x, y)), x, y);
        }
        let c = match primary {
            Some((c, _, _)) => c,
            None => self.wet_pixel_sampled(false, x, y, ps).0,
        };
        let dual = ds.map(|d| self.wet_pixel_sampled(true, x, y, d).0);
        self.ctx.stroke_mask_wet(c, dual, x, y)
    }

    /// Dense final coverage over the stroke bounds.
    pub fn dense_coverage(&self) -> (Rect, Vec<f32>) {
        let b = self.bounds();
        let out = (b.y0..b.y1).flat_map(|y| (b.x0..b.x1).map(move |x| (x, y))).map(|(x, y)| self.coverage_at(x, y)).collect();
        (b, out)
    }

    /// Fast path for ordinary constant-colour normal strokes on RGBA8: blends the dirty coverage
    /// tiles straight into the target surface's bytes, reading the untouched pixels from `pre`
    /// without per-tile float buffers or the generic per-pixel feature checks.
    /// Cheap uniform [-0.5, 0.5) / 255 dither noise for the live plain RGBA8 blender (a 32-bit
    /// integer hash: identical statistical role as `dither8`, a fraction of the 64-bit cost).
    #[inline(always)]
    fn plain_dither(x: i32, y: i32) -> f32 {
        let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
        h ^= h >> 15;
        h = h.wrapping_mul(0x2C1B_3C6D);
        h ^= h >> 12;
        h = h.wrapping_mul(0x297A_2D39);
        h ^= h >> 15;
        ((h >> 8) as f32 / 16_777_216.0 - 0.5) / 255.0
    }

    /// Whole-row SIMD blend for opaque constant colour over opaque RGBA8 pixels. Returns false
    /// when the row is not eligible (the caller then uses `plain_blend_pixel`).
    fn plain_blend_row_simd(dp: &mut [u8], pp: &[u8], cov: &[f32], opacity: f32, src: [f32; 4], dither: bool, x0: i32, y: i32) -> bool {
        let width = cov.len();
        if src[3] != 1.0 || width < 4 || !pp.chunks_exact(4).all(|p| p[3] == 255) {
            return false;
        }
        let (Ok(pp_u32), Ok(dp_u32)) = (bytemuck::try_cast_slice::<u8, u32>(pp), bytemuck::try_cast_slice_mut::<u8, u32>(dp)) else {
            return false;
        };
        pulp::Arch::new().dispatch(PlainRowSimd { dp: dp_u32, pp: pp_u32, cov, opacity, src, dither, x0, y });
        true
    }

    /// Blend one RGBA8 pixel of a plain constant-colour stroke from the pre-stroke pixel `pp`.
    #[inline(always)]
    fn plain_blend_pixel(dp: &mut [u8], pp: &[u8], cov: f32, opacity: f32, src: [f32; 4], dither: bool, x: i32, y: i32) {
        let k = (cov * opacity).min(1.0);
        if k <= 0.0 {
            dp.copy_from_slice(pp);
            return;
        }
        // Byte to [0, 1] conversion table (exact `b as f32 / 255.0`).
        const U8F: [f32; 256] = {
            let mut t = [0.0f32; 256];
            let mut i = 0;
            while i < 256 {
                t[i] = i as f32 / 255.0;
                i += 1;
            }
            t
        };
        // Opaque brush over an opaque canvas: the result is opaque, so no un-premultiply
        // division is needed. `k + (1 - k)` is exactly 1 here (Sterbenz), and the alpha byte is 255.
        if src[3] == 1.0 && pp[3] == 255 {
            let inv = 1.0 - k;
            let d = if dither { Self::plain_dither(x, y) } else { 0.0 };
            for c in 0..3 {
                let v = src[c] * k + U8F[pp[c] as usize] * inv + d;
                dp[c] = (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
            dp[3] = 255;
            return;
        }
        let (d0, d1, d2, da) = (U8F[pp[0] as usize], U8F[pp[1] as usize], U8F[pp[2] as usize], U8F[pp[3] as usize]);
        let sa = src[3] * k;
        let oa = sa + da * (1.0 - sa);
        let mut out = [d0, d1, d2, oa];
        if oa > 0.0 {
            let back = da * (1.0 - sa);
            out[0] = (src[0] * sa + d0 * back) / oa;
            out[1] = (src[1] * sa + d1 * back) / oa;
            out[2] = (src[2] * sa + d2 * back) / oa;
        }
        if dither {
            let d = Self::plain_dither(x, y);
            for v in out.iter_mut() {
                *v += d;
            }
        }
        for c in 0..4 {
            dp[c] = (out[c].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
    }

    fn composite_plain_rgba8(
        &self,
        pre: &Surface,
        target: &mut Surface,
        keys: &[(i32, i32)],
        bounds: Rect,
        src: [f32; 4],
        opacity: f32,
        dither: bool,
    ) -> Rect {
        const SPER: i32 = TILE_SIZE / COV_TILE;
        let mut groups: HashMap<(i32, i32), Vec<(i32, i32, Rect)>> = HashMap::new();
        let mut dmg = Rect::EMPTY;
        for &(tx, ty) in keys {
            if !self.cov.tiles.contains_key(&(tx, ty)) {
                continue;
            }
            let tr = Rect::new(tx * COV_TILE, ty * COV_TILE, (tx + 1) * COV_TILE, (ty + 1) * COV_TILE).intersect(&bounds);
            if tr.is_empty() {
                continue;
            }
            dmg = dmg.union(&tr);
            groups.entry((tx.div_euclid(SPER), ty.div_euclid(SPER))).or_default().push((tx, ty, tr));
        }
        if groups.is_empty() {
            return dmg;
        }
        let blank = pre.try_default_tile().ok().map(Arc::new);
        let mut items: Vec<(TileCoord, Vec<(i32, i32, Rect)>, Arc<photocraft_raster::Tile>, Arc<photocraft_raster::Tile>)> = groups
            .into_iter()
            .filter_map(|((stx, sty), list)| {
                let tc = TileCoord::new(stx, sty);
                let tile = target.take_tiles(tc.rect()).into_iter().next()?.1;
                let pre_tile = pre.tile(tc).cloned().or_else(|| blank.clone())?;
                Some((tc, list, tile, pre_tile))
            })
            .collect();
        items.par_iter_mut().for_each(|(tc, list, tile, pre_tile)| {
            let tile = Arc::make_mut(tile);
            let mut dst = tile.bytes_mut();
            let pre_bytes = pre_tile.bytes();
            let (sx0, sy0) = (tc.tx * TILE_SIZE, tc.ty * TILE_SIZE);
            for &(tx, ty, tr) in list.iter() {
                let Some(cov_tile) = self.cov.tiles.get(&(tx, ty)) else { continue };
                let cw = tr.width() as usize;
                let cx0 = tx * COV_TILE;
                let cy0 = ty * COV_TILE;
                for y in tr.y0..tr.y1 {
                    let crow = ((y - cy0) as usize) * COV_TILE as usize + (tr.x0 - cx0) as usize;
                    let cov_row = &cov_tile.cov[crow..crow + cw];
                    let drow = ((y - sy0) as usize) * TILE_SIZE as usize + (tr.x0 - sx0) as usize;
                    let dbytes = &mut dst[drow * 4..(drow + cw) * 4];
                    let pbytes = &pre_bytes[drow * 4..(drow + cw) * 4];
                    if !Self::plain_blend_row_simd(dbytes, pbytes, cov_row, opacity, src, dither, tr.x0, y) {
                        for i in 0..cw {
                            let dp = &mut dbytes[i * 4..i * 4 + 4];
                            let pp = &pbytes[i * 4..i * 4 + 4];
                            Self::plain_blend_pixel(dp, pp, cov_row[i], opacity, src, dither, tr.x0 + i as i32, y);
                        }
                    }
                }
            }
        });
        target.put_tiles(items.into_iter().map(|(tc, _, tile, _)| (tc, tile)));
        dmg
    }

    /// Plain RGBA8 strokes (constant colour, Normal, no wet/dual/transport/texture/selection)
    /// blend straight into the target bytes.
    fn plain_u8_eligible(&self, fmt: PixelFormat, selection: Option<&Surface>, lock_transparency: bool) -> bool {
        let b = &self.ctx.brush;
        let pigment_active = !b.erase
            && (b.pigment.as_ref().is_some_and(|p| p.enabled)
                || self.ctx.secondary.as_ref().is_some_and(|c| c.brush.pigment.as_ref().is_some_and(|p| p.enabled)));
        fmt.mode == ColorMode::Rgb
            && fmt.alpha
            && fmt.sample == SampleType::U8
            && fmt.channels() == 4
            && !self.per_dab_color
            && self.dual.is_none()
            && self.ctx.secondary.is_none()
            && self.transports.iter().all(Option::is_none)
            && !b.color_attributes.enabled
            && b.pigment_mix_strength <= 0.0
            && b.wet_edge.is_none()
            && b.dual_brush.wet_edge.is_none()
            && !b.wet_edges
            && !b.texture.enabled
            && !b.halftone.enabled
            && self.ctx.texture.is_none()
            && b.canvas_material.is_none()
            && !b.dual_brush.enabled
            && b.dual_brush.primary_strength >= 1.0
            && !b.erase
            && b.mode == BlendMode::Normal
            && selection.is_none()
            && !lock_transparency
            && !pigment_active
    }

    /// Composite the stroke plus the smoothing/last-dab `tail` preview in one pass where possible.
    /// The tail is what finishing the stroke now would add; it is shown but not kept in `self.cov`.
    /// Returns `(damage, tail_damage)` where `tail_damage` is `Some` when a tail was drawn (and
    /// must be undone before the next composite). Falls back to the general two-pass preview.
    pub fn composite_with_tail(&mut self, pre: &Surface, target: &mut Surface, selection: Option<&Surface>, lock_transparency: bool) -> (Rect, Option<Rect>) {
        let mut generator = self.generator.clone();
        let (mut dabs, mut duals) = (Vec::new(), Vec::new());
        generator.finish(&mut dabs, &mut duals);
        if dabs.is_empty() && duals.is_empty() {
            return (self.composite(pre, target, selection, lock_transparency, false), None);
        }
        // Fast path: ordinary round tips on the plain RGBA8 compositor. The common case is one
        // tail dab; evaluate its coverage while blending instead of cloning the whole stroke's
        // coverage tiles into a throw-away renderer and compositing twice.
        let fmt = target.format();
        if duals.is_empty()
            && dabs.len() <= 4
            && selection.is_none()
            && pre.format() == fmt
            && self.plain_u8_eligible(fmt, None, lock_transparency)
        {
            let rounds: Option<Vec<RoundDab>> = dabs.iter().map(|d| self.ctx.round_batch_dab(d)).collect();
            if let Some(rounds) = rounds.filter(|r| r.iter().all(|d| d.wet.is_none())) {
                let mut src = [0.0f32; 8];
                let b = &self.ctx.brush;
                let opacity = if self.ctx.secondary.is_some() || b.halftone.enabled { 1.0 } else { b.opacity.clamp(0.0, 1.0) };
                from_rgba_into(&fmt, b.color, &mut src);
                let dither = fmt.sample == SampleType::U8 && !b.aliased;
                let tail_bounds = rounds.iter().fold(Rect::EMPTY, |r, d| r.union(&d.rect));
                let bounds = self.bounds().union(&tail_bounds);
                let mut keys: Vec<(i32, i32)> = self.cov.take_dirty();
                for d in &rounds {
                    let ty0 = d.rect.y0.div_euclid(COV_TILE);
                    let ty1 = (d.rect.y1 - 1).div_euclid(COV_TILE);
                    let tx0 = d.rect.x0.div_euclid(COV_TILE);
                    let tx1 = (d.rect.x1 - 1).div_euclid(COV_TILE);
                    for ty in ty0..=ty1 {
                        let lo_y = (ty * COV_TILE) as f32 + 0.5;
                        let hi_y = (ty * COV_TILE + COV_TILE - 1) as f32 + 0.5;
                        let dy = if d.cy < lo_y { lo_y - d.cy } else if d.cy > hi_y { d.cy - hi_y } else { 0.0 };
                        for tx in tx0..=tx1 {
                            let lo_x = (tx * COV_TILE) as f32 + 0.5;
                            let hi_x = (tx * COV_TILE + COV_TILE - 1) as f32 + 0.5;
                            let dx = if d.cx < lo_x { lo_x - d.cx } else if d.cx > hi_x { d.cx - hi_x } else { 0.0 };
                            if d.cx.abs() > 1_000_000.0 || d.cy.abs() > 1_000_000.0 || dx * dx + dy * dy < d.reach2 {
                                keys.push((tx, ty));
                            }
                        }
                    }
                }
                keys.sort_unstable();
                keys.dedup();
                let dmg = self.composite_plain_rgba8_tail(pre, target, &keys, bounds, [src[0], src[1], src[2], src[3]], opacity, dither, &rounds);
                return (dmg, Some(dmg));
            }
        }
        let dmg = self.composite(pre, target, selection, lock_transparency, false);
        if let Some(mut tail) = self.tail_preview() {
            let td = tail.composite(pre, target, selection, lock_transparency, false);
            return (dmg.union(&td), Some(td));
        }
        (dmg, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn composite_plain_rgba8_tail(
        &self,
        pre: &Surface,
        target: &mut Surface,
        keys: &[(i32, i32)],
        bounds: Rect,
        src: [f32; 4],
        opacity: f32,
        dither: bool,
        tail: &[RoundDab],
    ) -> Rect {
        const SPER: i32 = TILE_SIZE / COV_TILE;
        struct TailShape {
            cx: f32,
            cy: f32,
            rm: f32,
            reach2: f32,
            reach_cut: f32,
            r0: f32,
            s: f32,
            alpha: f32,
            ceil: f32,
        }
        let shapes: Vec<TailShape> = tail
            .iter()
            .map(|d| {
                let (r0, s) = crate::tip_shape(d.rm, d.hardness);
                let reach_cut = crate::tip_reach(d.rm, d.hardness).max(d.rm) + 0.5;
                TailShape { cx: d.cx, cy: d.cy, rm: d.rm, reach2: d.reach2, reach_cut, r0, s, alpha: d.alpha, ceil: d.ceil }
            })
            .collect();
        let mut groups: HashMap<(i32, i32), Vec<(i32, i32, Rect)>> = HashMap::new();
        let mut dmg = Rect::EMPTY;
        for &(tx, ty) in keys {
            let has_cov = self.cov.tiles.contains_key(&(tx, ty));
            let tr = Rect::new(tx * COV_TILE, ty * COV_TILE, (tx + 1) * COV_TILE, (ty + 1) * COV_TILE).intersect(&bounds);
            if tr.is_empty() || (!has_cov && tail.is_empty()) {
                continue;
            }
            dmg = dmg.union(&tr);
            groups.entry((tx.div_euclid(SPER), ty.div_euclid(SPER))).or_default().push((tx, ty, tr));
        }
        if groups.is_empty() {
            return dmg;
        }
        let blank = pre.try_default_tile().ok().map(Arc::new);
        let mut items: Vec<(TileCoord, Vec<(i32, i32, Rect)>, Arc<photocraft_raster::Tile>, Arc<photocraft_raster::Tile>)> = groups
            .into_iter()
            .filter_map(|((stx, sty), list)| {
                let tc = TileCoord::new(stx, sty);
                let tile = target.take_tiles(tc.rect()).into_iter().next()?.1;
                let pre_tile = pre.tile(tc).cloned().or_else(|| blank.clone())?;
                Some((tc, list, tile, pre_tile))
            })
            .collect();
        items.par_iter_mut().for_each(|(tc, list, tile, pre_tile)| {
            let tile = Arc::make_mut(tile);
            let mut dst = tile.bytes_mut();
            let pre_bytes = pre_tile.bytes();
            let (sx0, sy0) = (tc.tx * TILE_SIZE, tc.ty * TILE_SIZE);
            for &(tx, ty, tr) in list.iter() {
                let cov_tile = self.cov.tiles.get(&(tx, ty));
                let cw = tr.width() as usize;
                let cx0 = tx * COV_TILE;
                let cy0 = ty * COV_TILE;
                for y in tr.y0..tr.y1 {
                    let crow = ((y - cy0) as usize) * COV_TILE as usize + (tr.x0 - cx0) as usize;
                    let cov_row = cov_tile.map(|c| &c.cov[crow..crow + cw]);
                    let drow = ((y - sy0) as usize) * TILE_SIZE as usize + (tr.x0 - sx0) as usize;
                    let dbytes = &mut dst[drow * 4..(drow + cw) * 4];
                    let pbytes = &pre_bytes[drow * 4..(drow + cw) * 4];
                    let py = y as f32 + 0.5;
                    if cov_row.is_some() && shapes.is_empty() {
                        if !Self::plain_blend_row_simd(dbytes, pbytes, cov_row.unwrap(), opacity, src, dither, tr.x0, y) {
                            for i in 0..cw {
                                let dp = &mut dbytes[i * 4..i * 4 + 4];
                                let pp = &pbytes[i * 4..i * 4 + 4];
                                Self::plain_blend_pixel(dp, pp, cov_row.unwrap()[i], opacity, src, dither, tr.x0 + i as i32, y);
                            }
                        }
                        continue;
                    }
                    let mut row_cov = [0.0f32; COV_TILE as usize];
                    for i in 0..cw {
                        let x = tr.x0 + i as i32;
                        let mut c = cov_row.map_or(0.0, |r| r[i]);
                        if !shapes.is_empty() {
                            let px = x as f32 + 0.5;
                            for sh in &shapes {
                                let dx = px - sh.cx;
                                let dy = py - sh.cy;
                                let d2 = dx * dx + dy * dy;
                                if d2 >= sh.reach2 {
                                    continue;
                                }
                                let dist = d2.sqrt();
                                if dist >= sh.reach_cut {
                                    continue;
                                }
                                let fall = if dist <= sh.r0 {
                                    1.0
                                } else {
                                    let q = (dist - sh.r0) / sh.s;
                                    crate::soft_exp(q * q)
                                };
                                let v = fall * sh.alpha;
                                if v > 0.0 && sh.ceil > c {
                                    c = c + v * (sh.ceil - c);
                                }
                            }
                        }
                        row_cov[i] = c;
                    }
                    if !Self::plain_blend_row_simd(dbytes, pbytes, &row_cov[..cw], opacity, src, dither, tr.x0, y) {
                        for i in 0..cw {
                            let dp = &mut dbytes[i * 4..i * 4 + 4];
                            let pp = &pbytes[i * 4..i * 4 + 4];
                            Self::plain_blend_pixel(dp, pp, row_cov[i], opacity, src, dither, tr.x0 + i as i32, y);
                        }
                    }
                }
            }
        });
        target.put_tiles(items.into_iter().map(|(tc, _, tile, _)| (tc, tile)));
        dmg
    }

    /// Per-dab colour version of [`composite_plain_rgba8`]: Color Dynamics / pattern strokes on
    /// RGBA8 with Normal mode use a solid tight loop reading each pixel's premultiplied stroke
    /// colour from the coverage tile instead of the generic float/region feature path (no
    /// per-tile f32 read/write copies, no per-pixel `to_rgba`/`over_native` round trips).
    #[allow(clippy::too_many_arguments)]
    fn composite_plain_rgba8_dab(
        &self,
        pre: &Surface,
        target: &mut Surface,
        keys: &[(i32, i32)],
        bounds: Rect,
        src: [f32; 4],
        opacity: f32,
        dither: bool,
    ) -> Rect {
        const SPER: i32 = TILE_SIZE / COV_TILE;
        const U8F: [f32; 256] = {
            let mut t = [0.0f32; 256];
            let mut i = 0;
            while i < 256 {
                t[i] = i as f32 / 255.0;
                i += 1;
            }
            t
        };
        let mut groups: HashMap<(i32, i32), Vec<(i32, i32, Rect)>> = HashMap::new();
        let mut dmg = Rect::EMPTY;
        for &(tx, ty) in keys {
            if !self.cov.tiles.contains_key(&(tx, ty)) {
                continue;
            }
            let tr = Rect::new(tx * COV_TILE, ty * COV_TILE, (tx + 1) * COV_TILE, (ty + 1) * COV_TILE).intersect(&bounds);
            if tr.is_empty() {
                continue;
            }
            dmg = dmg.union(&tr);
            groups.entry((tx.div_euclid(SPER), ty.div_euclid(SPER))).or_default().push((tx, ty, tr));
        }
        if groups.is_empty() {
            return dmg;
        }
        let blank = pre.try_default_tile().ok().map(Arc::new);
        let mut items: Vec<(TileCoord, Vec<(i32, i32, Rect)>, Arc<photocraft_raster::Tile>, Arc<photocraft_raster::Tile>)> = groups
            .into_iter()
            .filter_map(|((stx, sty), list)| {
                let tc = TileCoord::new(stx, sty);
                let tile = target.take_tiles(tc.rect()).into_iter().next()?.1;
                let pre_tile = pre.tile(tc).cloned().or_else(|| blank.clone())?;
                Some((tc, list, tile, pre_tile))
            })
            .collect();
        let alpha_const = src[3];
        items.par_iter_mut().for_each(|(tc, list, tile, pre_tile)| {
            let tile = Arc::make_mut(tile);
            let mut dst = tile.bytes_mut();
            let pre_bytes = pre_tile.bytes();
            let (sx0, sy0) = (tc.tx * TILE_SIZE, tc.ty * TILE_SIZE);
            for &(tx, ty, tr) in list.iter() {
                let Some(cov_tile) = self.cov.tiles.get(&(tx, ty)) else { continue };
                let col_nonempty = !cov_tile.col.is_empty();
                let cw = tr.width() as usize;
                let cx0 = tx * COV_TILE;
                let cy0 = ty * COV_TILE;
                for y in tr.y0..tr.y1 {
                    let crow = ((y - cy0) as usize) * COV_TILE as usize + (tr.x0 - cx0) as usize;
                    let cov_row = &cov_tile.cov[crow..crow + cw];
                    let drow = ((y - sy0) as usize) * TILE_SIZE as usize + (tr.x0 - sx0) as usize;
                    let dbytes = &mut dst[drow * 4..(drow + cw) * 4];
                    let pbytes = &pre_bytes[drow * 4..(drow + cw) * 4];
                    let row_opaque = alpha_const == 1.0 && pbytes.chunks_exact(4).all(|p| p[3] == 255);
                    if row_opaque {
                        for i in 0..cw {
                            let dp = &mut dbytes[i * 4..i * 4 + 4];
                            let pp = &pbytes[i * 4..i * 4 + 4];
                            let c = cov_row[i];
                            let k = (c * opacity).min(1.0);
                            if k <= 0.0 || c <= 0.0 {
                                dp.copy_from_slice(pp);
                                continue;
                            }
                            let ti = ((y - cy0) as usize) * COV_TILE as usize + (tr.x0 - cx0) as usize + i;
                            let (sr, sg, sb) = if col_nonempty && ti * 3 + 2 < cov_tile.col.len() {
                                let pc = &cov_tile.col[ti * 3..ti * 3 + 3];
                                (pc[0] / c, pc[1] / c, pc[2] / c)
                            } else {
                                (src[0], src[1], src[2])
                            };
                            let inv = 1.0 - k;
                            let dn = if dither { Self::plain_dither(tr.x0 + i as i32, y) } else { 0.0 };
                            let r = ((sr * k + U8F[pp[0] as usize] * inv + dn).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                            let g = ((sg * k + U8F[pp[1] as usize] * inv + dn).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                            let b = ((sb * k + U8F[pp[2] as usize] * inv + dn).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                            dp.copy_from_slice(&[r, g, b, 255]);
                        }
                    } else {
                        for i in 0..cw {
                            let dp = &mut dbytes[i * 4..i * 4 + 4];
                            let pp = &pbytes[i * 4..i * 4 + 4];
                            let c = cov_row[i];
                            if c <= 0.0 || c * opacity <= 0.0 {
                                dp.copy_from_slice(pp);
                                continue;
                            }
                            let ti = ((y - cy0) as usize) * COV_TILE as usize + (tr.x0 - cx0) as usize + i;
                            let mut pixel_src = src;
                            if col_nonempty && ti * 3 + 2 < cov_tile.col.len() {
                                let pc = &cov_tile.col[ti * 3..ti * 3 + 3];
                                pixel_src[0] = pc[0] / c;
                                pixel_src[1] = pc[1] / c;
                                pixel_src[2] = pc[2] / c;
                            }
                            Self::plain_blend_pixel(dp, pp, c, opacity, pixel_src, dither, tr.x0 + i as i32, y);
                        }
                    }
                }
            }
        });
        target.put_tiles(items.into_iter().map(|(tc, _, tile, _)| (tc, tile)));
        dmg
    }

    /// Composite the stroke buffer onto `target`, reading original pixels from `pre` (the
    /// pre-stroke surface; pass a clone of the target taken before the first `push`). With
    /// `all = false` only tiles touched since the last composite are processed (interactive use).
    /// Returns the damaged rectangle.
    pub fn composite(&mut self, pre: &Surface, target: &mut Surface, selection: Option<&Surface>, lock_transparency: bool, all: bool) -> Rect {
        self.composite_tiles(pre, target, selection, lock_transparency, all, true)
    }

    fn composite_tiles(&mut self, pre: &Surface, target: &mut Surface, selection: Option<&Surface>, lock_transparency: bool, all: bool, halo: bool) -> Rect {
        let r = self.composite_tiles_inner(pre, target, selection, lock_transparency, all, halo);
        r
    }
    fn composite_tiles_inner(&mut self, pre: &Surface, target: &mut Surface, selection: Option<&Surface>, lock_transparency: bool, all: bool, halo: bool) -> Rect {
        let t_comp = std::time::Instant::now();
        let pigment_active = !self.ctx.brush.erase
            && (self.ctx.brush.pigment.as_ref().is_some_and(|p| p.enabled)
                || self.ctx.secondary.as_ref().is_some_and(|c| c.brush.pigment.as_ref().is_some_and(|p| p.enabled)));
        let spatial = self.spatial_wet() || pigment_active;
        if !all && let Some(d) = &self.dual {
            self.cov.dirty.extend(d.dirty.iter().copied());
        }
        if spatial && !all && halo {
            Self::expand_keys(&mut self.cov.dirty);
        }
        let keys: Vec<(i32, i32)> = if all {
            self.cov.dirty.clear();
            let mut k: Vec<_> = self.cov.tiles.keys().copied().collect();
            if self.ctx.secondary.is_some()
                && let Some(d) = &self.dual
            {
                k.extend(d.tiles.keys().copied());
            }
            k.sort_unstable();
            k.dedup();
            k
        } else {
            self.cov.take_dirty()
        };
        if let Some(d) = self.dual.as_mut() {
            d.dirty.clear();
        }
        let bounds = self.bounds();
        let fmt = target.format();
        let n = fmt.channels();
        let a_idx = alpha_index(&fmt);
        let nc = fmt.mode.color_channels();
        let b = &self.ctx.brush;
        let opacity = if self.ctx.secondary.is_some() || b.halftone.enabled { 1.0 } else { b.opacity.clamp(0.0, 1.0) };
        let mut src = [0.0f32; 8];
        from_rgba_into(&fmt, b.color, &mut src);
        // A colour picked as CMYK paints its inks as they are in a CMYK target (#4344).
        if let (ColorMode::Cmyk, Some((rgb, inks))) = (fmt.mode, b.color_cmyk)
            && rgb == [b.color[0], b.color[1], b.color[2]]
        {
            src[..4].copy_from_slice(&inks);
        }
        if let Some(a) = a_idx {
            src[a] = b.color[3];
        }
        // 8-bit targets: the pixels the stroke changes are dithered as they are quantised, so
        // soft, low-flow strokes don't band (see `dither8`). Aliased strokes (the Pencil, the
        // Eraser's Pencil and Block modes) paint every pixel by the same amount, so they have no
        // gradient to band and are not dithered: a Pencil line at partial opacity is one flat
        // colour, as in Photoshop, not grain that a tolerance-0 Magic Wand or Paint Bucket trips on.
        let dither = fmt.sample == SampleType::U8 && !b.aliased;
        let plain_u8 = fmt.mode == ColorMode::Rgb
            && fmt.alpha
            && fmt.sample == SampleType::U8
            && n == 4
            && !self.per_dab_color
            && self.dual.is_none()
            && self.ctx.secondary.is_none()
            && self.transports.iter().all(Option::is_none)
            && !b.color_attributes.enabled
            && b.pigment_mix_strength <= 0.0
            && b.wet_edge.is_none()
            && b.dual_brush.wet_edge.is_none()
            && !b.wet_edges
            && !b.texture.enabled
            && !b.halftone.enabled
            && self.ctx.texture.is_none()
            && b.canvas_material.is_none()
            && !b.dual_brush.enabled
            && b.dual_brush.primary_strength >= 1.0
            && !b.erase
            && b.mode == BlendMode::Normal
            && selection.is_none()
            && !lock_transparency
            && !pigment_active;
        if plain_u8 {
            let dmg = self.composite_plain_rgba8(pre, target, &keys, bounds, [src[0], src[1], src[2], src[3]], opacity, dither);
            self.prof_mark(7, t_comp);
            return if all { bounds } else { dmg };
        }
        // Per-dab colour (Color Dynamics, pattern/saturation strokes) on RGBA8 Normal: the
        // stroke colour already lives in each coverage tile's `col` buffer. Blend bytes directly
        // instead of copying every dirty tile through a dense f32 `Region` and the feature loop.
        let color_attrs_noop = !b.color_attributes.enabled
            || (b.color_attributes.blend_strength <= 0.0 && b.color_attributes.color_strength <= 0.0);
        let plain_dab_u8 = fmt.mode == ColorMode::Rgb
            && fmt.alpha
            && fmt.sample == SampleType::U8
            && n == 4
            && self.per_dab_color
            && self.dual.is_none()
            && self.ctx.secondary.is_none()
            && self.transports.iter().all(Option::is_none)
            && color_attrs_noop
            && b.pigment_mix_strength <= 0.0
            && b.wet_edge.is_none()
            && b.dual_brush.wet_edge.is_none()
            && !b.wet_edges
            && !b.texture.enabled
            && !b.halftone.enabled
            && self.ctx.texture.is_none()
            && b.canvas_material.is_none()
            && !b.dual_brush.enabled
            && b.dual_brush.primary_strength >= 1.0
            && !b.erase
            && b.mode == BlendMode::Normal
            && selection.is_none()
            && !lock_transparency
            && !pigment_active;
        if plain_dab_u8 {
            let dmg = self.composite_plain_rgba8_dab(pre, target, &keys, bounds, [src[0], src[1], src[2], src[3]], opacity, dither);
            self.prof_mark(7, t_comp);
            return if all { bounds } else { dmg };
        }
        let mut dmg = Rect::EMPTY;
        let mut candidates = std::mem::take(&mut self.material_candidates);
        let mut material_regions = Vec::new();
        let mut region = Vec::new();
        let plain_mix = (self.dual.is_none()
            && !b.color_attributes.enabled
            && b.wet_edge.is_none()
            && !b.texture.enabled
            && !b.halftone.enabled
            && self.ctx.texture.is_none()
            && b.canvas_material.is_none()
            && b.dual_brush.primary_strength >= 1.0
            && b.opacity >= 0.999
            && !b.erase
            && b.mode == BlendMode::Normal
            && !lock_transparency
            && selection.is_none()
            && !pigment_active)
            && self.transports[0].is_some();
        let spatial_wet2 = self.ctx.secondary.is_none()
            && b.wet_edges
            && !b.erase
            && b.wet_edge.as_ref().is_some_and(|w| w.style == WetStyle::Watercolor2 && w.outline == WetOutline::Stroke);
        // Photoshop-style wet colour of a constant stroke colour is a single fixed tint: resolve
        // it once instead of running the HSL round trip for every pixel.
        let ps_color = (!self.per_dab_color
            && self.ctx.secondary.is_none()
            && self.dual.is_none()
            && !b.paints_pattern()
            && b.canvas_material.is_none()
            && b.wet_edges
            && !b.erase
            && !plain_mix)
            .then(|| {
                let ws = b.wet_edge.as_ref()?;
                if ws.outline != WetOutline::Stroke {
                    return None;
                }
                let paint = to_rgba(&fmt, &src[..n]);
                ws.constant_target(paint).map(|target| (ws, target))
            })
            .flatten();
        let prof_on_now = prof_on();
        let mut prof_pre = 0u64;
        let mut prof_mixread = 0u64;
        let mut prof_proc = 0u64;
        let mut prof_write = 0u64;
        let mut prof_px = 0u64;
        let n_keys = keys.len() as u64;
        struct CompTask {
            tx: i32,
            ty: i32,
            tr: Rect,
            region: Vec<f32>,
            mix_region: Option<Vec<f32>>,
            sel: Option<(usize, Vec<f32>)>,
            patch: CovPatch,
            wc2_uniform: Option<ResolvedWet>,
        }
        // Bounded batches: a tile only holds its region buffers while its batch is in flight, so a
        // whole-canvas composite keeps a few MB of scratch instead of one copy per tile.
        const COMP_TILE_BATCH: usize = 48;
        for batch_start in (0..keys.len()).step_by(COMP_TILE_BATCH) {
        let mut tasks: Vec<CompTask> = Vec::with_capacity(COMP_TILE_BATCH);
        for &(tx, ty) in &keys[batch_start..(batch_start + COMP_TILE_BATCH).min(keys.len())] {
            let primary_tile = self.cov.tiles.get(&(tx, ty));
            if primary_tile.is_none() && self.dual.as_ref().is_none_or(|d| !d.tiles.contains_key(&(tx, ty))) {
                continue;
            }
            let tr = Rect::new(tx * COV_TILE, ty * COV_TILE, (tx + 1) * COV_TILE, (ty + 1) * COV_TILE).intersect(&bounds);
            if tr.is_empty() {
                continue;
            }
            if prof_on_now {
                prof_px += tr.width() as u64 * tr.height() as u64;
            }
            let tp0 = std::time::Instant::now();
            let mut region = Vec::new();
            pre.read_region_into(tr, &mut region);
            if prof_on_now {
                prof_pre += tp0.elapsed().as_nanos() as u64;
            }
            // One bulk read of the transported layer per tile, instead of a per-pixel sample.
            let tp1 = std::time::Instant::now();
            let mix_region = if plain_mix { self.transports[0].as_mut().map(|t| t.visible_mut().read_region(tr)) } else { None };
            if prof_on_now {
                prof_mixread += tp1.elapsed().as_nanos() as u64;
            }
            let sel = selection.map(|s| (s.channels(), s.read_region(tr)));
            let mut patch = CovPatch::default_empty();
            let wc2_uniform: Option<ResolvedWet> = if spatial_wet2 && !plain_mix {
                patch.build(&self.cov, tr);
                primary_tile.and_then(|t| {
                    let mut found: Option<[f32; 5]> = None;
                    for i in 0..t.cov.len() {
                        if t.cov[i] > 0.0 {
                            let m = t.material.get(i).copied().unwrap_or(EMPTY_MATERIAL);
                            match found {
                                None => found = Some(m),
                                Some(f) if f != m => return None,
                                _ => {}
                            }
                        }
                    }
                    found.map(|m| ResolvedWet {
                        strength: m[0],
                        width: m[1],
                        stamp_width: m[2],
                        internal_opacity: m[4],
                    })
                })
            } else {
                None
            };
            tasks.push(CompTask { tx, ty, tr, region, mix_region, sel, patch, wc2_uniform });
        }
        // Everything except the final `target.write_region` is per-tile independent, so the
        // tiles are spread over the pool once per composite instead of once per tile.
        let process_task = |task: &mut CompTask| {
            let CompTask { tx, ty, tr, region, mix_region, sel, patch, wc2_uniform } = task;
            let (tx, ty, tr) = (*tx, *ty, *tr);
            let primary_tile = self.cov.tiles.get(&(tx, ty));
            let Some(tile) = primary_tile.or_else(|| self.dual.as_ref().and_then(|d| d.tiles.get(&(tx, ty)))) else { return };
            let mix_region: Option<&[f32]> = mix_region.as_deref();
            let sel = sel.as_ref().map(|(sc, v)| (*sc, v.as_slice()));
            let w = tr.width() as usize;
            let row_len = w * n;
            let wet_patch = (spatial_wet2 && !plain_mix).then_some(&*patch);
            let wc2_uniform = *wc2_uniform;
            // The per-pixel body is independent for every pixel: per-dab colour goes into a
            // local `pixel_src`, so every stroke can split the tile into rows.
            let process_row = |row: usize, px_row: &mut [f32]| {
                let y = tr.y0 + row as i32;
                // Watercolor 2 Stroke without a canvas material: the whole row shares the
                // default wet state (width 0), so the 7×7 stencil can run over contiguous row
                // slices instead of per-pixel lookups.
                let mut row_a = [0.0f32; 64];
                let mut row_e = [0.0f32; 64];
                let row_ws = if let Some(wet0) = wc2_uniform
                    && let Some(tile) = primary_tile
                    && let Some(ws) = b.wet_edge.as_ref()
                {
                    let row_w = w;
                    let ti0 = ((y - ty * COV_TILE) * COV_TILE + (tr.x0 - tx * COV_TILE)) as usize;
                    row_a[..row_w].copy_from_slice(&tile.cov[ti0..ti0 + row_w]);
                    let sp = wet_patch.expect("spatial patch present for row_ws");
                    ws.spatial_edge_row(
                        &row_a[..row_w],
                        &mut row_e[..row_w],
                        tr.x0,
                        y,
                        wet0.width,
                        &sp.data,
                        sp.x0,
                        sp.y0,
                        sp.w,
                    );
                    Some((ws, wet0))
                } else {
                    None
                };
                let mut ps = TileSampler::new(&self.cov);
                let mut ds = self.dual.as_ref().map(TileSampler::new);
                for x in tr.x0..tr.x1 {
                    let xx = (x - tr.x0) as usize;
                    let ti = ((y - ty * COV_TILE) * COV_TILE + (x - tx * COV_TILE)) as usize;
                    let c = primary_tile.map_or(0.0, |t| t.cov[ti]);
                    if c <= 0.0 && self.ctx.secondary.is_none() {
                        continue;
                    }
                    if let Some(mr) = mix_region {
                        let start = (row * w + xx) * n;
                        px_row[xx * n..(xx + 1) * n].copy_from_slice(&mr[start..start + n]);
                        continue;
                    }
                    let i = row * w + xx;
                    let primary_wet = if let Some((ws, wet0)) = row_ws {
                        let e = row_e[xx];
                        Some((ws.alpha(c, e, wet0), e, wet0))
                    } else if b.wet_edges && b.wet_edge.as_ref().is_some_and(|w| w.outline != WetOutline::Single) {
                        Some(self.wet_pixel_sampled_patch(false, x, y, &mut ps, wet_patch))
                    } else {
                        None
                    };
                    let m = self.coverage_at_wet_sampled(primary_wet, x, y, &mut ps, ds.as_mut());
                    let s = sel.as_ref().map_or(1.0, |(sc, v)| v[i * sc]);
                    let mut k = (m * opacity * s).min(1.0);
                    if k <= 0.0 {
                        continue;
                    }
                    if b.mode == BlendMode::Dissolve {
                        k = if hash2(x, y, b.seed) < k { 1.0 } else { 0.0 };
                        if k == 0.0 {
                            continue;
                        }
                    }
                    let px = &mut px_row[xx * n..(xx + 1) * n];
                    if b.erase {
                        if let (Some(a), false) = (a_idx, lock_transparency) {
                            px[a] *= 1.0 - k;
                        }
                        if dither {
                            dither8(px, x, y);
                        }
                        continue;
                    }
                    if lock_transparency && a_idx.is_some_and(|a| px[a] <= 0.0) {
                        continue;
                    }
                    let mut pixel_src = src;
                    if self.per_dab_color && c > 0.0 && !tile.col.is_empty() {
                        let p = &tile.col[ti * nc..(ti + 1) * nc];
                        for ch in 0..nc {
                            pixel_src[ch] = p[ch] / c;
                        }
                    }
                    let primary_color = b.wet_edges
                        && b.wet_edge.as_ref().is_some_and(|w| {
                            w.outline == WetOutline::Stroke
                                && w.has_color_adjustment()
                                && w.strength.max(w.minimum_strength) > 0.0
                        });
                    let dual_color = b.dual_brush.enabled
                        && b.dual_brush.wet_edges
                        && b.dual_brush.wet_edge.as_ref().is_some_and(|w| {
                            w.has_color_adjustment() && w.strength.max(w.minimum_strength) > 0.0
                        });
                    if primary_color || dual_color {
                        let rgba = if let Some((ws, target)) = ps_color
                            && primary_color
                            && !dual_color
                        {
                            let (_, edge, wet) = match primary_wet {
                                Some(v) => v,
                                None => self.wet_pixel(false, x, y),
                            };
                            let paint = to_rgba(&fmt, &pixel_src[..n]);
                            WetEdgeSettings::color_with_target(paint, target, ws.color_strength(wet.strength) * edge)
                        } else {
                            self.material_color_wet(to_rgba(&fmt, &pixel_src[..n]), to_rgba(&fmt, px), x, y, primary_wet)
                        };
                        from_rgba_into(&fmt, rgba, &mut pixel_src);
                    }
                    let destination = to_rgba(&fmt, px);
                    let source = to_rgba(&fmt, &pixel_src[..n]);
                    let native_only = self.ctx.secondary.is_none()
                        && !b.color_attributes.enabled
                        && b.pigment_mix_strength <= 0.0
                        && matches!(b.mode, BlendMode::Normal | BlendMode::Dissolve);
                    let mut result = if native_only { destination } else { lane_composite(&fmt, b, destination, source, k, lock_transparency) };
                    if let (Some(ctx), Some(dm)) = (&self.ctx.secondary, &self.dual)
                        && let Some(tile) = dm.tiles.get(&(tx, ty))
                        && tile.cov[ti] > 0.0
                        && !tile.col.is_empty()
                    {
                        let coverage = tile.cov[ti];
                        let mut secondary = pixel_src;
                        for (ch, value) in secondary.iter_mut().enumerate().take(nc) {
                            *value = tile.col[ti * nc + ch] / coverage;
                        }
                        let mut other = to_rgba(&fmt, &secondary[..n]);
                        if ctx.brush.wet_edges
                            && let Some(ws) = ctx.brush.wet_edge.as_ref().filter(|w| w.outline != WetOutline::Single)
                        {
                            let (_, edge, wet) = self.wet_pixel(true, x, y);
                            other = ws.color(other, destination, edge, wet);
                        }
                        let secondary = lane_composite(&fmt, &ctx.brush, destination, other, k, lock_transparency);
                        let p = self.wet_pixel(false, x, y).0 * b.opacity * b.dual_brush.primary_strength;
                        let d = self.wet_pixel(true, x, y).0 * b.dual_brush.secondary_strength;
                        let weight = (d / (p + d).max(0.0001)).clamp(0.0, 1.0);
                        for ch in 0..4 {
                            result[ch] += (secondary[ch] - result[ch]) * weight;
                        }
                    }
                    if native_only {
                        over_native(&fmt, px, &pixel_src[..n], k, lock_transparency);
                    } else {
                        let mut encoded = [0.0; 8];
                        from_rgba_into(&fmt, result, &mut encoded);
                        px.copy_from_slice(&encoded[..n]);
                    }
                    if self.transports.iter().any(Option::is_some) {
                        let mut result = self.transported_output(destination, to_rgba(&fmt, px), x, y, s);
                        if lock_transparency {
                            result[3] = destination[3];
                        }
                        let mut encoded = [0.0; 8];
                        from_rgba_into(&fmt, result, &mut encoded);
                        px.copy_from_slice(&encoded[..n]);
                    }
                    if dither && !pigment_active {
                        dither8(px, x, y);
                    }
                }
            };
            for (row, px_row) in region.chunks_mut(row_len).enumerate() {
                process_row(row, px_row);
            }
        };
        let tp2 = std::time::Instant::now();
        if pigment_active {
            for task in &mut tasks {
                process_task(task);
            }
        } else {
            tasks.par_iter_mut().for_each(|task| process_task(task));
        }
        if prof_on_now {
            prof_proc += tp2.elapsed().as_nanos() as u64;
        }
        for task in &tasks {
            if pigment_active {
                let (tx, ty, tr) = (task.tx, task.ty, task.tr);
                let w = tr.width() as usize;
                let pixels = candidates.entry((tx, ty)).or_insert_with(|| {
                    (0..COV_TILE).flat_map(|yy| (0..COV_TILE).map(move |xx| pre.rgba(tx * COV_TILE + xx, ty * COV_TILE + yy))).collect::<Vec<_>>().into()
                });
                let pixels = Arc::make_mut(pixels);
                for y in tr.y0..tr.y1 {
                    for x in tr.x0..tr.x1 {
                        let i = (y - tr.y0) as usize * w + (x - tr.x0) as usize;
                        let ti = ((y - ty * COV_TILE) * COV_TILE + x - tx * COV_TILE) as usize;
                        pixels[ti] = to_rgba(&fmt, &task.region[i * n..(i + 1) * n]);
                    }
                }
                material_regions.push(tr);
            } else {
                let tp3 = std::time::Instant::now();
                target.write_region(task.tr, &task.region);
                if prof_on_now {
                    prof_write += tp3.elapsed().as_nanos() as u64;
                }
                dmg = dmg.union(&task.tr);
            }
        }
        }
        if prof_on_now {
            self.prof[9] += t_comp.elapsed().as_nanos() as u64;
            self.prof[10] += prof_pre;
            self.prof[11] += prof_proc;
            self.prof[12] += prof_write;
            self.prof[13] += prof_mixread;
            self.prof_count[0] += n_keys;
            self.prof_count[1] += prof_px;
        }
        for tr in material_regions {
            region.clear();
            for y in tr.y0..tr.y1 {
                for x in tr.x0..tr.x1 {
                    let (tx, ty) = (x.div_euclid(COV_TILE), y.div_euclid(COV_TILE));
                    let ti = ((y - ty * COV_TILE) * COV_TILE + x - tx * COV_TILE) as usize;
                    let normal = candidates.get(&(tx, ty)).and_then(|v| v.get(ti)).copied().unwrap_or_else(|| pre.rgba(x, y));
                    let shaded = self.shade_pigment(normal, x, y, pre, &candidates, selection);
                    let mut native = [0.0; 8];
                    from_rgba_into(&fmt, shaded, &mut native);
                    let mut selected = [0.0; 8];
                    let selection_value = selection.map_or(1.0, |s| {
                        s.read_pixel(x, y, &mut selected);
                        selected[0]
                    });
                    if dither && self.coverage_at(x, y) * selection_value > 0.0 {
                        dither8(&mut native[..n], x, y);
                    }
                    region.extend_from_slice(&native[..n]);
                }
            }
            target.write_region(tr, &region);
        }
        self.material_candidates = candidates;
        let out = if all { bounds } else { dmg };
        self.prof_mark(7, t_comp);
        out
    }
}

fn lane_composite(fmt: &PixelFormat, b: &BrushSettings, destination: [f32; 4], source: [f32; 4], coverage: f32, lock: bool) -> [f32; 4] {
    let mut normal = if matches!(b.mode, BlendMode::Normal | BlendMode::Dissolve) {
        let n = fmt.channels();
        let mut d = [0.0; 8];
        let mut s = [0.0; 8];
        from_rgba_into(fmt, destination, &mut d);
        from_rgba_into(fmt, source, &mut s);
        over_native(fmt, &mut d[..n], &s[..n], coverage, lock);
        to_rgba(fmt, &d[..n])
    } else {
        photocraft_color::blend::composite(b.mode, destination, source, coverage)
    };
    if lock {
        normal[3] = destination[3];
    }
    let amount = coverage * source[3];
    if b.pigment_mix_strength > 0.0 && fmt.mode == ColorMode::Rgb {
        let combined = amount + destination[3] * (1.0 - amount);
        normal = crate::pigment::paint(normal, destination, source, amount / combined.max(0.000001), b.pigment_mix_strength);
    }
    if b.color_attributes.enabled {
        normal = b.color_attributes.composite(normal, destination, source, amount);
    }
    if lock {
        normal[3] = destination[3];
    }
    normal
}

/// Apply color attributes to a mixing lane's pixel. The lane pixel is the mixed picture content
/// itself (`normal`) and also the source colour of the attribute blend; its effective source
/// alpha is the lane's stroke coverage (never multiplied by the lane pixel's own alpha again).
fn lane_color_attribute_value(attrs: &crate::ColorAttributes, value: [f32; 4], destination: [f32; 4], coverage: f32) -> [f32; 4] {
    if !attrs.enabled {
        return value;
    }
    attrs.composite(value, destination, [value[0], value[1], value[2], 1.0], coverage)
}

/// Read a transport lane's pixel back as the stroke's paint: the lane already holds the dab laid
/// over the pre-stroke pixels, so the options-bar Mode has to blend that pixel with the backdrop
/// here — otherwise a mixing brush paints the plain colour whatever the mode says. Normal and
/// Dissolve need no pass: the lane is already a plain source-over of the dab.
fn paint_mode_over(mode: BlendMode, destination: [f32; 4], painted: [f32; 4]) -> [f32; 4] {
    if matches!(mode, BlendMode::Normal | BlendMode::Dissolve) {
        return painted;
    }
    photocraft_color::blend::composite(mode, destination, painted, 1.0)
}

fn c3_tip_falloff(distance: f32, radius: f32, hardness: f32, subpixel: bool) -> f32 {
    if hardness >= 0.999 {
        return if subpixel { if distance <= radius { 1.0 } else { 0.0 } } else { (radius - distance + 0.5).clamp(0.0, 1.0) };
    }
    if distance <= 0.0 {
        return 1.0;
    }
    let h = hardness.clamp(0.0, 0.999);
    let t = ((distance / radius.max(0.0005) - h) / (1.0 - h)).clamp(0.0, 1.0);
    let tail = (-2.5f32).exp();
    ((-2.5 * t * t).exp() - tail) / (1.0 - tail)
}

fn c3_sampled_mask(m: &Mips, u: f32, v: f32, hardness: f32) -> f32 {
    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
        return 0.0;
    }
    let (w, h, _) = &m.levels[0];
    let (w, h) = (*w as f32, *h as f32);
    let sample = |x: f32, y: f32| m.sample_clamped(0, x.clamp(0.5 / w, 1.0 - 0.5 / w), y.clamp(0.5 / h, 1.0 - 0.5 / h));
    let base = sample(u, v);
    let hrd = hardness.clamp(0.0, 1.0);
    if hrd >= 0.999 {
        return base;
    }
    let boost = ((1.0 - hrd) * 5.0).clamp(0.0, 1.0);
    let rx = ((0.6 + boost * 6.4) / w).min(0.125);
    let ry = ((0.6 + boost * 6.4) / h).min(0.125);
    let mut blur = base * 0.28;
    for (x, y) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
        blur += sample(u + x * rx, v + y * ry) * 0.11;
    }
    for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        blur += sample(u + x * rx, v + y * ry) * 0.07;
    }
    base.min(base + (blur - base) * boost).clamp(0.0, 1.0).powf(2.2 - 1.2 * hrd)
        * c3_tip_falloff((u * 2.0 - 1.0).abs().max((v * 2.0 - 1.0).abs()), 1.0, hrd, false)
}

fn triangle_mask(u: f32, v: f32, radius: f32, roundness: f32, hardness: f32, subpixel: bool) -> f32 {
    let qx = u / radius.max(0.1);
    let qy = -v / (radius * roundness).max(0.1);
    let edge = ((qy + 1.0 - 2.0 * qx) / 5.0f32.sqrt()).min(1.0 - qy).min((qy + 2.0 * qx + 1.0) / 5.0f32.sqrt());
    if edge <= 0.0 {
        return 0.0;
    }
    let distance = (1.0 - edge / 0.4472136).clamp(0.0, 1.0);
    c3_tip_falloff(distance * radius, radius, hardness, subpixel)
}

fn dab_motion(previous: &mut Option<Point>, d: &Dab) -> [f32; 2] {
    let last = previous.replace(d.center).unwrap_or(d.center);
    let dx = (d.center.x - last.x) as f32;
    let dy = (d.center.y - last.y) as f32;
    let length = dx.hypot(dy);
    let cap = (d.radius * 2.0 * 0.08).clamp(2.0, 8.0);
    let k = if length > cap { cap / length } else { 1.0 };
    [dx * k, dy * k]
}

/// Render a whole stroke onto `target` (one-shot). Returns the damaged rectangle.
pub fn render_stroke(
    target: &mut Surface,
    brush: &BrushSettings,
    points: &[StrokePoint],
    selection: Option<&Surface>,
    lock_transparency: bool,
    zoom: f32,
) -> Rect {
    if points.is_empty() {
        return Rect::EMPTY;
    }
    let pre = target.clone();
    let mut r = StrokeRenderer::on_surface(brush, &pre, zoom);
    r.push(points);
    r.finish();
    r.composite(&pre, target, selection, lock_transparency, true)
}

// The zero-angle transform only changes signs; squaring gives the same radial distance.
#[inline(never)]
/// Plain sampled tip: the generic per-pixel feature loop reduced to the same bilinear lookup as
/// [`Mips::sample_clamped`], with column coordinates and the two source rows prepared once per row.
fn rasterize_plain_sampled(
    m: &Mips,
    level: usize,
    inv_scale: f32,
    tw: f32,
    th: f32,
    cx: f32,
    cy: f32,
    ro: f32,
    rect: Rect,
    out: &mut [f32],
    alpha: f32,
    row_parallel: bool,
) {
    let w = rect.width() as usize;
    let h = rect.height() as usize;
    let (wsel_n, hsel_n, data) = &m.levels[level];
    let (wl, hl) = (*wsel_n, *hsel_n);
    let (wsel, hsel) = (wl as f32, hl as f32);
    // Pad index: source x0 maps to pad[x0+3]; two leading entries cover x0 = -2/-1, trailing
    // entries are the zero samples outside the bitmap.
    let pad_len = wl + 6;
    let cols: Vec<(usize, f32)> = (0..w)
        .map(|xx| {
            let x = rect.x0 + xx as i32;
            let dx = x as f32 + 0.5 - cx;
            let u = dx;
            let px = u * inv_scale + tw / 2.0;
            if px < -1.0 || px > tw + 1.0 {
                return (wl + 4, 0.0);
            }
            let fx = (px / tw) * wsel - 0.5;
            let x0 = fx.floor();
            let tx = fx - x0;
            let idx = (x0 as i64 + 3).clamp(0, (wl + 3) as i64) as usize;
            (idx, tx)
        })
        .collect();
    let render_row = |pad: (&mut Vec<f32>, &mut Vec<f32>), yy: usize, row: &mut [f32]| {
        let (pad0, pad1) = pad;
        pad0.clear();
        pad0.resize(pad_len, 0.0);
        pad1.clear();
        pad1.resize(pad_len, 0.0);
        let y = rect.y0 + yy as i32;
        let dy = y as f32 + 0.5 - cy;
        let v = -dy;
        let py = -(v / ro) * inv_scale + th / 2.0;
        if py < -1.0 || py > th + 1.0 {
            row.fill(0.0);
            return;
        }
        let fy = (py / th) * hsel - 0.5;
        let y0 = fy.floor();
        let ty = fy - y0;
        let y0 = y0 as i64;
        if y0 >= 0 && y0 < hl as i64 {
            let src = &data[y0 as usize * wl..y0 as usize * wl + wl];
            pad0[3..3 + wl].copy_from_slice(src);
        }
        let y1 = y0 + 1;
        if y1 >= 0 && y1 < hl as i64 {
            let src = &data[y1 as usize * wl..y1 as usize * wl + wl];
            pad1[3..3 + wl].copy_from_slice(src);
        }
        for (xx, &(ix, tx)) in cols.iter().enumerate() {
            let a = pad0[ix] + (pad0[ix + 1] - pad0[ix]) * tx;
            let b = pad1[ix] + (pad1[ix + 1] - pad1[ix]) * tx;
            let s = a + (b - a) * ty;
            row[xx] = if s > 0.0 { s * alpha } else { 0.0 };
        }
    };
    if w == 0 {
        return;
    }
    if row_parallel && h > 1 && w * h >= 4096 {
        out.par_chunks_mut(w).enumerate().for_each_init(|| (Vec::new(), Vec::new()), |pad, (yy, row)| {
            render_row((&mut pad.0, &mut pad.1), yy, row);
        });
    } else {
        let mut pad = (Vec::new(), Vec::new());
        for yy in 0..h {
            render_row((&mut pad.0, &mut pad.1), yy, &mut out[yy * w..(yy + 1) * w]);
        }
    }
}

struct SampledAffine<'a> {
    m: &'a Mips,
    level: usize,
    inv_scale: f32,
    tw: f32,
    th: f32,
    cx: f32,
    cy: f32,
    ro: f32,
    wl: usize,
    hl: usize,
    alpha: f32,
    hardness: f32,
    ux: f32,
    uy: f32,
    vx: f32,
    vy: f32,
    c3: bool,
    noise: bool,
    grain_field: Option<&'a GrainField>,
    grain: Option<&'a GrainSettings>,
    tex_ctx: Option<&'a BrushContext>,
    tex_dab: &'a Dab,
    single_eval: Option<WetRasterEval>,
    aliased: bool,
    rect: Rect,
    out: &'a mut [f32],
    depth: Option<&'a mut Vec<f32>>,
    row_parallel: bool,
}

#[inline(always)]
fn affine_span(a0: f32, step: f32, min: f32, max: f32, len: usize) -> Option<(usize, usize)> {
    if len == 0 {
        return None;
    }
    let a = a0 as f64;
    let d = step as f64;
    let (lo, hi) = (min as f64, max as f64);
    let (mut t0, mut t1) = (0.0f64, (len - 1) as f64);
    if d.abs() < 1e-12 {
        if a < lo || a > hi {
            return None;
        }
    } else {
        let ta = (lo - a) / d;
        let tb = (hi - a) / d;
        let (l, h) = if ta < tb { (ta, tb) } else { (tb, ta) };
        t0 = t0.max(l);
        t1 = t1.min(h);
    }
    if t0 > t1 {
        return None;
    }
    let start = ((t0.floor() as isize) - 1).clamp(0, len as isize) as usize;
    let end = ((t1.ceil() as isize) + 2).clamp(0, len as isize) as usize;
    (start < end).then_some((start, end))
}

#[inline(always)]
fn bilinear_pad(pad: &[f32], stride: usize, x0: i32, y0: i32, tx: f32, ty: f32) -> f32 {
    let i = ((y0 + 1) as usize) * stride + (x0 + 1) as usize;
    let a = pad[i] + (pad[i + 1] - pad[i]) * tx;
    let b = pad[i + stride] + (pad[i + stride + 1] - pad[i + stride]) * tx;
    a + (b - a) * ty
}

fn pad_level_zero(data: &[f32], w: usize, h: usize) -> (Vec<f32>, usize) {
    let stride = w + 2;
    let mut pad = vec![0.0f32; stride * (h + 2)];
    for y in 0..h {
        pad[(y + 1) * stride + 1..(y + 1) * stride + 1 + w].copy_from_slice(&data[y * w..(y + 1) * w]);
    }
    (pad, stride)
}

/// Any sampled tip under an arbitrary affine transform, with the optional per-pixel features
/// (noise, grain, per-tip texture, Single-outline Wet Edges, aliasing and C3 falloff) in one row
/// pass. The texture is padded once, so the per-pixel work is one affine step and four texel reads
/// instead of re-deriving the transform and bounds-checking every bilinear tap. `C3` pre-blurs its
/// full-resolution tip once per dab (9-tap convolution over the tiny source) and samples the two
/// resulting buffers, instead of doing 36 bounds-checked taps per output pixel.
#[allow(clippy::too_many_arguments)]
fn rasterize_sampled_affine(p: SampledAffine<'_>) {
    let w = p.rect.width() as usize;
    let h = p.rect.height() as usize;
    if w == 0 || h == 0 {
        return;
    }
    let (wl, hl) = (p.wl, p.hl);
    let (wl_f, hl_f) = (wl as f32, hl as f32);
    let (_, _, src) = &p.m.levels[p.level];
    let (padded, stride) = pad_level_zero(src, wl, hl);
    // C3's 9-tap blurred mask is linear in the source, so bake it at the source texel centres
    // once per dab and take two bilinear samples per pixel (base + blurred).
    let (blur_pad, blur_stride, c3_luts) = if p.c3 && p.hardness < 0.999 {
        let hrd = p.hardness.clamp(0.0, 1.0);
        let boost = ((1.0 - hrd) * 5.0).clamp(0.0, 1.0);
        let (w0, h0, d0) = &p.m.levels[0];
        let (w0f, h0f) = (*w0 as f32, *h0 as f32);
        let rx = ((0.6 + boost * 6.4) / w0f).min(0.125);
        let ry = ((0.6 + boost * 6.4) / h0f).min(0.125);
        let lo_u = 0.5 / w0f;
        let hi_u = 1.0 - lo_u;
        let lo_v = 0.5 / h0f;
        let hi_v = 1.0 - lo_v;
        let sample = |u: f32, v: f32| p.m.sample_clamped(0, u.clamp(lo_u, hi_u), v.clamp(lo_v, hi_v));
        let mut blurred = vec![0.0f32; *w0 * *h0];
        for y in 0..*h0 {
            let v = (y as f32 + 0.5) / h0f;
            for x in 0..*w0 {
                let u = (x as f32 + 0.5) / w0f;
                let mut b = sample(u, v) * 0.28;
                for &(dx, dy) in &[(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                    b += sample(u + dx * rx, v + dy * ry) * 0.11;
                }
                for &(dx, dy) in &[(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                    b += sample(u + dx * rx, v + dy * ry) * 0.07;
                }
                blurred[y * *w0 + x] = b;
            }
        }
        let _ = d0;
        let (bp, bs) = pad_level_zero(&blurred, *w0, *h0);
        // Large C3 dabs: `powf`/`exp` per output pixel dominate the pass. Both curves are 1-D
        // functions baked into small lookup tables once per dab (the tiny exact-dab tests stay on
        // the scalar path).
        let mut pow_lut = vec![0.0f32; 4097];
        for (i, v) in pow_lut.iter_mut().enumerate() {
            *v = (i as f32 / 4096.0).powf(2.2 - 1.2 * hrd);
        }
        let mut fall_lut = vec![0.0f32; 2049];
        let tail = (-2.5f32).exp();
        for (i, v) in fall_lut.iter_mut().enumerate() {
            let d = i as f32 / 2048.0;
            let t = ((d - hrd) / (1.0 - hrd).max(1e-6)).clamp(0.0, 1.0);
            *v = ((-2.5 * t * t).exp() - tail) / (1.0 - tail);
        }
        (bp, bs, Some((pow_lut, fall_lut)))
    } else {
        (Vec::new(), 0, None)
    };
    // Affine sampling coordinates `fx`, `fy` (texel coordinates whose integer positions are texel
    // centres): dx = x + 0.5 - cx, dy = y + 0.5 - cy.
    let fu = p.inv_scale * wl_f / p.tw.max(1e-20);
    let fv = -(p.inv_scale * hl_f) / (p.ro.max(1e-20) * p.th.max(1e-20));
    let fx_dx = p.ux * fu;
    let fx_dy = p.uy * fu;
    let fy_dx = p.vx * fv;
    let fy_dy = p.vy * fv;
    let fx_c = 0.5 * wl_f - 0.5;
    let fy_c = 0.5 * hl_f - 0.5;
    let dx0 = p.rect.x0 as f32 + 0.5 - p.cx;
    let (wl_lim, hl_lim) = (wl_f, hl_f);
    let grain_density = p.tex_dab.grain_density;
    let c3 = p.c3;
    let noise = p.noise;
    let aliased = p.aliased;
    let single_eval = p.single_eval;
    let alpha = p.alpha;
    let hardness = p.hardness;
    let hrd = hardness.clamp(0.0, 1.0);
    let c3_low_hard = c3 && hardness < 0.999;
    let tex_ctx = p.tex_ctx;
    let tex_dab = p.tex_dab;
    let grain_field = p.grain_field;
    let grain = p.grain;
    let wlf = wl_f.max(1e-20);
    let hlf = hl_f.max(1e-20);
    // Most arbitrary-tip brushes have no extra per-pixel feature: a branch-free bilinear loop
    // is several times faster than the flexible feature loop.
    let plain = !c3
        && !noise
        && grain_field.is_none()
        && grain.is_none()
        && tex_ctx.is_none()
        && single_eval.is_none()
        && !aliased
        && p.depth.is_none();
    if plain {
        let dx_base = p.rect.x0 as f32 + 0.5 - p.cx;
        let render_plain = |yy: usize, row: &mut [f32]| {
            row.fill(0.0);
            let y = p.rect.y0 + yy as i32;
            let dy = y as f32 + 0.5 - p.cy;
            let fx_row = fx_dx * dx_base + fx_dy * dy + fx_c;
            let fy_row = fy_dx * dx_base + fy_dy * dy + fy_c;
            let sx = affine_span(fx_row, fx_dx, -1.0, wl_lim, w);
            let sy = affine_span(fy_row, fy_dx, -1.0, hl_lim, w);
            let (Some((ax0, ax1)), Some((ay0, ay1))) = (sx, sy) else { return };
            let (lo, hi) = (ax0.max(ay0), ax1.min(ay1));
            if lo >= hi {
                return;
            }
            for xx in lo..hi {
                let dx = dx_base + xx as f32;
                let fx = fx_dx * dx + fx_dy * dy + fx_c;
                let fy = fy_dx * dx + fy_dy * dy + fy_c;
                if fx <= -1.0 || fy <= -1.0 || fx >= wl_lim || fy >= hl_lim {
                    continue;
                }
                let xf = fx.floor();
                let yf = fy.floor();
                let tx = fx - xf;
                let ty = fy - yf;
                let s = bilinear_pad(&padded, stride, xf as i32, yf as i32, tx, ty);
                if s > 0.0 {
                    row[xx] = s * alpha;
                }
            }
        };
        if p.row_parallel && h > 1 && w * h >= 4096 {
            p.out.par_chunks_mut(w).enumerate().for_each(|(yy, row)| render_plain(yy, row));
        } else {
            for yy in 0..h {
                render_plain(yy, &mut p.out[yy * w..(yy + 1) * w]);
            }
        }
        return;
    }
    // Plain C3 sampled tip (the 9-tap blur is pre-baked): dedicated loop without the generic
    // feature checks, using the per-dab lookup tables for the pow/falloff curves.
    let c3_only = c3
        && !noise
        && grain_field.is_none()
        && grain.is_none()
        && tex_ctx.is_none()
        && single_eval.is_none()
        && !aliased
        && p.depth.is_none();
    if c3_only {
        let inv_wlf = 1.0 / wlf;
        let inv_hlf = 1.0 / hlf;
        // Hoist the lookup-table choice out of the row loop: the per-pixel closure has no Option
        // matches and only runs bilinear reads + two table loads.
        let mut render_c3_rows = |with_blur: bool| {
            let (pow_lut, fall_lut, bp, bs, boost) = match (with_blur, c3_luts.as_ref()) {
                (true, Some((pow_lut, fall_lut))) => (pow_lut.as_slice(), fall_lut.as_slice(), blur_pad.as_slice(), blur_stride, ((1.0 - hrd) * 5.0).clamp(0.0, 1.0)),
                _ => (&[][..], &[][..], &[][..], 0usize, 0.0),
            };
            let render_c3 = |yy: usize, row: &mut [f32]| {
                row.fill(0.0);
                let y = p.rect.y0 + yy as i32;
                let dy = y as f32 + 0.5 - p.cy;
                let fx_row = fx_dx * dx0 + fx_dy * dy + fx_c;
                let fy_row = fy_dx * dx0 + fy_dy * dy + fy_c;
                let sx = affine_span(fx_row, fx_dx, -1.0, wl_lim, w);
                let sy = affine_span(fy_row, fy_dx, -1.0, hl_lim, w);
                let (Some((ax0, ax1)), Some((ay0, ay1))) = (sx, sy) else { return };
                let (lo, hi) = (ax0.max(ay0), ax1.min(ay1));
                if lo >= hi {
                    return;
                }
                let mut fx = fx_dx * (dx0 + lo as f32) + fx_dy * dy + fx_c;
                let mut fy = fy_dx * (dx0 + lo as f32) + fy_dy * dy + fy_c;
                for xx in lo..hi {
                    let un = (fx + 0.5) * inv_wlf;
                    let vn = (fy + 0.5) * inv_hlf;
                    if (0.0..=1.0).contains(&un) && (0.0..=1.0).contains(&vn) {
                        let fxc = fx.clamp(0.0, wlf - 1.0);
                        let fyc = fy.clamp(0.0, hlf - 1.0);
                        let xf = fxc.floor();
                        let yf = fyc.floor();
                        let tx = fxc - xf;
                        let ty = fyc - yf;
                        let base = bilinear_pad(&padded, stride, xf as i32, yf as i32, tx, ty);
                        let s = if with_blur {
                            let blur = bilinear_pad(bp, bs, xf as i32, yf as i32, tx, ty);
                            let v = base.min(base + (blur - base) * boost).clamp(0.0, 1.0);
                            let pw = pow_lut[((v * 4096.0) as usize).min(4096)];
                            let d = (un * 2.0 - 1.0).abs().max((vn * 2.0 - 1.0).abs());
                            let fw = fall_lut[((d.clamp(0.0, 1.0) * 2048.0) as usize).min(2048)];
                            pw * fw
                        } else {
                            base
                        };
                        if s > 0.0 {
                            row[xx] = s * alpha;
                        }
                    }
                    fx += fx_dx;
                    fy += fy_dx;
                }
            };
            if p.row_parallel && h > 1 && w * h >= 4096 {
                p.out.par_chunks_mut(w).enumerate().for_each(|(yy, row)| render_c3(yy, row));
            } else {
                for yy in 0..h {
                    render_c3(yy, &mut p.out[yy * w..(yy + 1) * w]);
                }
            }
        };
        if c3_luts.is_some() {
            render_c3_rows(true);
        } else {
            render_c3_rows(false);
        }
        return;
    }
    let render_row = |yy: usize, row: &mut [f32], mut depth_row: Option<&mut [f32]>| {
        row.fill(0.0);
        let y = p.rect.y0 + yy as i32;
        let dy = y as f32 + 0.5 - p.cy;
        let fx_row = fx_dx * dx0 + fx_dy * dy + fx_c;
        let fy_row = fy_dx * dx0 + fy_dy * dy + fy_c;
        let sx = affine_span(fx_row, fx_dx, -1.0, wl_lim, w);
        let sy = affine_span(fy_row, fy_dx, -1.0, hl_lim, w);
        let (Some((ax0, ax1)), Some((ay0, ay1))) = (sx, sy) else { return };
        let (lo, hi) = (ax0.max(ay0), ax1.min(ay1));
        if lo >= hi {
            return;
        }
        for xx in lo..hi {
            let x = p.rect.x0 + xx as i32;
            let dx = x as f32 + 0.5 - p.cx;
            let fx = fx_dx * dx + fx_dy * dy + fx_c;
            let fy = fy_dx * dx + fy_dy * dy + fy_c;
            let mut s;
            if c3 {
                let un = (fx + 0.5) / wlf;
                let vn = (fy + 0.5) / hlf;
                if !(0.0..=1.0).contains(&un) || !(0.0..=1.0).contains(&vn) {
                    continue;
                }
                let fxc = fx.clamp(0.0, wlf - 1.0);
                let fyc = fy.clamp(0.0, hlf - 1.0);
                let xf = fxc.floor();
                let yf = fyc.floor();
                let tx = fxc - xf;
                let ty = fyc - yf;
                let base = bilinear_pad(&padded, stride, xf as i32, yf as i32, tx, ty);
                s = if c3_low_hard {
                    let blur = bilinear_pad(&blur_pad, blur_stride, xf as i32, yf as i32, tx, ty);
                    let boost = ((1.0 - hrd) * 5.0).clamp(0.0, 1.0);
                    let v = base.min(base + (blur - base) * boost).clamp(0.0, 1.0);
                    let (pow_lut, fall_lut) = c3_luts.as_ref().unwrap();
                    let pw = pow_lut[((v * 4096.0) as usize).min(4096)];
                    let d = (un * 2.0 - 1.0).abs().max((vn * 2.0 - 1.0).abs());
                    let fw = fall_lut[((d.clamp(0.0, 1.0) * 2048.0) as usize).min(2048)];
                    pw * fw
                } else {
                    base
                };
            } else {
                if !(fx > -1.0 && fy > -1.0 && fx < wl_lim && fy < hl_lim) {
                    continue;
                }
                let xf = fx.floor();
                let yf = fy.floor();
                let tx = fx - xf;
                let ty = fy - yf;
                s = bilinear_pad(&padded, stride, xf as i32, yf as i32, tx, ty);
            }
            if s <= 0.0 {
                continue;
            }
            let rn = 1.0 - s;
            let mut val = if aliased {
                if s >= 0.5 {
                    1.0
                } else {
                    0.0
                }
            } else {
                s
            };
            if val <= 0.0 {
                continue;
            }
            if noise && val < 1.0 {
                let n = hash2(x, y, NOISE_SALT);
                let hard = if n < val { 1.0 } else { 0.0 };
                val += (hard - val) * 0.7;
            }
            if let Some(f) = grain_field {
                val = f.alpha_at(val, grain_density, yy * w + xx);
            } else if let Some(g) = grain {
                val = g.alpha(val, grain_density, x, y);
            }
            let single_edge = single_eval.map(|e| e.edge(val, rn));
            if let (Some(e), Some(edge)) = (single_eval, single_edge) {
                val = e.alpha(val, edge);
            }
            if let Some(ctx) = tex_ctx {
                let tex = ctx.texture_at_point(x as f32 + 0.5, y as f32 + 0.5, Some(tex_dab));
                val = ctx.brush.texture.combine(val, tex, tex_dab.depth);
            }
            if let Some(dp) = depth_row.as_deref_mut() {
                dp[xx] = single_edge.unwrap_or_else(|| (1.0 - rn).clamp(0.0, 1.0));
            }
            row[xx] = val * alpha;
        }
    };
    if let Some(dp) = p.depth {
        let drow_slice = dp.as_mut_slice();
        if p.row_parallel && h > 1 && w * h >= 4096 {
            p.out
                .par_chunks_mut(w)
                .zip(drow_slice.par_chunks_mut(w))
                .enumerate()
                .for_each(|(yy, (row, drow))| render_row(yy, row, Some(drow)));
        } else {
            for yy in 0..h {
                render_row(yy, &mut p.out[yy * w..(yy + 1) * w], Some(&mut drow_slice[yy * w..(yy + 1) * w]));
            }
        }
    } else if p.row_parallel && h > 1 && w * h >= 4096 {
        p.out.par_chunks_mut(w).enumerate().for_each(|(yy, row)| render_row(yy, row, None));
    } else {
        for yy in 0..h {
            render_row(yy, &mut p.out[yy * w..(yy + 1) * w], None);
        }
    }
}

fn rasterize_round(d: &Dab, rect: Rect, out: &mut [f32], hardness: f32, aliased: bool, row_parallel: bool) {
    let (cx, cy) = if aliased { grid_center(d.center.x, d.center.y, 2.0 * d.radius) } else { (d.center.x as f32, d.center.y as f32) };
    let ro = d.roundness.max(0.5 / d.radius).min(1.0);
    let rm = (d.radius * ro).max(0.5);
    let w = rect.width() as usize;
    let h = rect.height() as usize;
    let reach = if aliased { rm } else { tip_reach(rm, hardness).max(rm) };
    let reach2 = (reach + 0.5) * (reach + 0.5);
    let (r0, s) = if aliased { (0.0, 1.0) } else { crate::tip_shape(rm, hardness) };
    let render_row = |yy: usize, row: &mut [f32]| {
        let dy = (rect.y0 + yy as i32) as f32 + 0.5 - cy;
        if aliased {
            for (xx, dst) in row.iter_mut().enumerate() {
                let dx = (rect.x0 + xx as i32) as f32 + 0.5 - cx;
                let d2 = (dx * ro).powi(2) + dy * dy;
                *dst = if d2 < reach2 && d2.sqrt() <= rm { d.alpha } else { 0.0 };
            }
        } else {
            // The buffer may hold an older dab's row: clear it, then only evaluate the circle's
            // horizontal span instead of every corner of its bounding square.
            row.fill(0.0);
            let dy2 = dy * dy;
            if dy2 >= reach2 {
                return;
            }
            // Far off-canvas coordinates lose integer precision in the span estimate: scan the
            // whole row there, as before, so boundary pixels keep their exact coverage.
            let (xa, xb) = if cx.abs() > 1_000_000.0 || cy.abs() > 1_000_000.0 {
                (rect.x0, rect.x1)
            } else {
                let half = ((reach2 - dy2).max(0.0)).sqrt() / ro;
                let xa = ((cx - half - 0.5).floor() as i32 - 1).max(rect.x0);
                let xb = ((cx + half - 0.5).ceil() as i32 + 1).min(rect.x1);
                (xa, xb)
            };
            if xa >= xb {
                return;
            }
            let (a, b) = ((xa - rect.x0) as usize, (xb - rect.x0) as usize);
            if !(cx.abs() > 1_000_000.0 || cy.abs() > 1_000_000.0) {
                pulp::Arch::new().dispatch(RasterRoundRowSimd {
                    row,
                    rect_x0: rect.x0,
                    a,
                    b,
                    cx,
                    dy2,
                    ro,
                    reach2,
                    r0,
                    s,
                    alpha: d.alpha,
                });
                return;
            }
            for xx in a..b {
                let dx = (rect.x0 + xx as i32) as f32 + 0.5 - cx;
                let d2 = (dx * ro).powi(2) + dy2;
                if d2 >= reach2 {
                    continue;
                }
                let dd = d2.sqrt();
                let val = if dd <= r0 {
                    1.0
                } else {
                    let x = (dd - r0) / s;
                    crate::soft_exp(x * x)
                };
                if val > 0.0 {
                    row[xx] = val * d.alpha;
                }
            }
        }
    };
    if row_parallel && h > 1 && w * h >= 4096 {
        out.par_chunks_mut(w).enumerate().for_each(|(yy, row)| render_row(yy, row));
    } else {
        for (yy, row) in out.chunks_exact_mut(w).enumerate() {
            render_row(yy, row);
        }
    }
}

/// Plain computed round tip modulated by a pre-filled [`GrainField`]: the vectoriser-friendly twin
/// of the generic loop, used whenever a brush has procedural grain and no other per-pixel feature.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn rasterize_round_grain(
    cx: f32,
    cy: f32,
    rm: f32,
    ro: f32,
    reach2: f32,
    hardness: f32,
    d: &Dab,
    rect: Rect,
    out: &mut [f32],
    grain: &GrainField,
    row_parallel: bool,
) {
    let w = rect.width() as usize;
    let h = rect.height() as usize;
    let (r0, s) = crate::tip_shape(rm, hardness);
    let (alpha, density) = (d.alpha, d.grain_density);
    let render_row = |yy: usize, row: &mut [f32]| {
        let dy = (rect.y0 + yy as i32) as f32 + 0.5 - cy;
        let base = yy * w;
        for (xx, dst) in row.iter_mut().enumerate() {
            let dx = (rect.x0 + xx as i32) as f32 + 0.5 - cx;
            let d2 = (dx * ro).powi(2) + dy * dy;
            if d2 >= reach2 {
                *dst = 0.0;
                continue;
            }
            let dd = d2.sqrt();
            let val = if dd <= r0 {
                1.0
            } else {
                let x = (dd - r0) / s;
                crate::soft_exp(x * x)
            };
            *dst = if val <= 0.0 { 0.0 } else { grain.alpha_at(val, density, base + xx) * alpha };
        }
    };
    if row_parallel && h > 1 && w * h >= 4096 {
        out.par_chunks_mut(w).enumerate().for_each(|(yy, row)| render_row(yy, row));
    } else {
        for yy in 0..h {
            render_row(yy, &mut out[yy * w..(yy + 1) * w]);
        }
    }
}

/// [`rasterize_round_grain`] reading the grain straight from the shared pre-baked tiles instead
/// of copied fields: no per-dab noise/mask copy, and each row is split at tile column edges so the
/// branchless inner loop streams contiguous tile slices.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn rasterize_round_grain_view(
    cx: f32,
    cy: f32,
    rm: f32,
    ro: f32,
    reach2: f32,
    hardness: f32,
    d: &Dab,
    rect: Rect,
    out: &mut [f32],
    view: &crate::material::GrainTilesView,
    row_parallel: bool,
) {
    const TILE: i32 = crate::material::GRAIN_TILE;
    let w = rect.width() as usize;
    let h = rect.height() as usize;
    if w == 0 || h == 0 || out.len() != w * h {
        return;
    }
    let (x0, y0) = (view.x0, view.y0);
    let (n, m) = (&view.noise, &view.mask);
    let (r0, s) = crate::tip_shape(rm, hardness);
    let (alpha, density) = (d.alpha, d.grain_density);
    let density_u = density.clamp(0.0, 1.0);
    let amount = if view.amount > 0.0001 { view.amount } else { 0.0 };
    // Segment boundaries along x: every tile column edge of both grids inside the rectangle,
    // expressed in noise coordinates (the mask grid lives GRAIN_MASK_DX pixels to the right).
    let x1 = x0 + w as i32;
    let mut bounds: Vec<i32> = Vec::with_capacity(n.nx + m.nx + 2);
    bounds.push(x0);
    bounds.push(x1);
    for i in 0..=n.nx as i32 {
        let bx = (n.origin_tx + i) * TILE;
        if bx > x0 && bx < x1 {
            bounds.push(bx);
        }
    }
    // Always include the mask grid's tile edges: even an unmasked field has a zero mask grid
    // with the shifted origin, and each segment must stay inside one mask tile for the slicing.
    for i in 0..=m.nx as i32 {
        let bx = (m.origin_tx + i) * TILE - crate::material::GRAIN_MASK_DX;
        if bx > x0 && bx < x1 {
            bounds.push(bx);
        }
    }
    bounds.sort_unstable();
    bounds.dedup();
    struct Seg {
        xx0: usize,
        len: usize,
        n_tile: usize,
        n_col: usize,
        m_tile: usize,
        m_col: usize,
    }
    let segs: Vec<Seg> = bounds
        .windows(2)
        .map(|p| {
            let (a, b) = (p[0], p[1]);
            let ntx = a.div_euclid(TILE);
            let mxa = a.saturating_add(crate::material::GRAIN_MASK_DX);
            let mtx = mxa.div_euclid(TILE);
            Seg {
                xx0: (a - x0) as usize,
                len: (b - a) as usize,
                n_tile: (ntx - n.origin_tx) as usize,
                n_col: (a - ntx * TILE) as usize,
                m_tile: (mtx - m.origin_tx) as usize,
                m_col: (mxa - mtx * TILE) as usize,
            }
        })
        .collect();
    let render_row = |yy: usize, dst_row: &mut [f32]| {
        dst_row.fill(0.0);
        let y = y0 + yy as i32;
        let dy = y as f32 + 0.5 - cy;
        let dy2 = dy * dy;
        if dy2 >= reach2 {
            return;
        }
        // Horizontal span of this row that can be inside the reach (+2 px slack for the trimmed
        // prefetch margin); rows and columns outside stay zero and never touch the tile arrays.
        let rx = (reach2 - dy2).sqrt() / ro;
        let x_lo = ((cx - 0.5 - rx - 2.0).floor() as i32).max(x0);
        let x_hi = ((cx - 0.5 + rx + 2.0).ceil() as i32).min(x0 + w as i32);
        if x_lo >= x_hi {
            return;
        }
        let (a_rel, b_rel) = ((x_lo - x0) as usize, (x_hi - x0) as usize);
        let nty = y.div_euclid(TILE);
        let n_row = (nty - n.origin_ty) as usize * n.nx;
        let n_ly = (y - nty * TILE) as usize * TILE as usize;
        let ym = y.saturating_add(crate::material::GRAIN_MASK_DY);
        let mty = ym.div_euclid(TILE);
        let m_row = (mty - m.origin_ty) as usize * m.nx;
        let m_ly = (ym - mty * TILE) as usize * TILE as usize;
        for seg in &segs {
            let a = seg.xx0.max(a_rel);
            let b = (seg.xx0 + seg.len).min(b_rel);
            if a >= b {
                continue;
            }
            let (o0, o1) = (a - seg.xx0, b - seg.xx0);
            let nsrc = &n.tiles[n_row + seg.n_tile][n_ly + seg.n_col + o0..n_ly + seg.n_col + o1];
            let msrc = &m.tiles[m_row + seg.m_tile][m_ly + seg.m_col + o0..m_ly + seg.m_col + o1];
            let dst = &mut dst_row[a..b];
            let bx = x0 + a as i32;
            for i in 0..b - a {
                let dx = (bx + i as i32) as f32 + 0.5 - cx;
                let dxr = dx * ro;
                let d2 = dxr * dxr + dy2;
                let dd = d2.sqrt();
                let t = (dd - r0) / s;
                let fall = crate::soft_exp(t * t);
                let val = if dd <= r0 { 1.0f32 } else { fall };
                let val = if d2 < reach2 { val } else { 0.0 };
                let noise = nsrc[i];
                let overlay = if val < 0.5 { 2.0 * val * noise } else { 1.0 - 2.0 * (1.0 - val) * (1.0 - noise) };
                let mask = 1.0 - amount + msrc[i] * amount;
                let g = (val + (overlay - val) * density_u) * mask;
                dst[i] = g.clamp(0.0, 1.0) * alpha;
            }
        }
    };
    if row_parallel && h > 1 && w * h >= 4096 {
        out.par_chunks_mut(w).enumerate().for_each(|(yy, row)| render_row(yy, row));
    } else {
        for yy in 0..h {
            render_row(yy, &mut out[yy * w..(yy + 1) * w]);
        }
    }
}

struct RoundWetDab {
    cx: f32,
    cy: f32,
    rm: f32,
    ro: f32,
    reach2: f32,
    hardness: f32,
    alpha: f32,
}

/// A computed round dab under the Single-outline Wet Edges curves: coverage, edge and shaped
/// alpha in one pass, with the curve thresholds hoisted into `eval`.
fn rasterize_round_single_wet(d: RoundWetDab, rect: Rect, out: &mut [f32], depth: &mut [f32], eval: &WetRasterEval) {
    let w = rect.width() as usize;
    let h = rect.height() as usize;
    // Branchless per pixel: out-of-reach and zero-coverage pixels are selected away instead of
    // skipping, so the dense rows stay one straight-line computation for the vectoriser.
    for yy in 0..h {
        let y = rect.y0 + yy as i32;
        let dy = y as f32 + 0.5 - d.cy;
        let row = &mut out[yy * w..(yy + 1) * w];
        let drow = &mut depth[yy * w..(yy + 1) * w];
        for xx in 0..w {
            let x = rect.x0 + xx as i32;
            let dx = x as f32 + 0.5 - d.cx;
            let d2 = (dx * d.ro).powi(2) + dy * dy;
            let dd = d2.sqrt();
            let val = dab_coverage(dd, d.rm, d.hardness);
            let rn = dd / d.rm;
            let edge = eval.edge(val, rn);
            let alpha = eval.alpha(val, edge);
            let ok = d2 < d.reach2 && val > 0.0;
            drow[xx] = if ok { edge } else { 0.0 };
            row[xx] = if ok { alpha * d.alpha } else { 0.0 };
        }
    }
}

#[cfg(test)]
#[path = "render_reference.rs"]
mod reference;

#[cfg(test)]
mod material_regression {
    use super::*;
    use crate::material::{WetColorMode, WetEdgeSettings};
    use photocraft_geom::Point;

    #[test]
    fn transported_lanes_filter_their_own_completed_wet_colors_before_merging() {
        let first = WetEdgeSettings { outline: WetOutline::Stroke, color_mode: WetColorMode::Hsl, ..Default::default() };
        let second = WetEdgeSettings { outline: WetOutline::Stroke, color_mode: WetColorMode::Multiply, ..Default::default() };
        let secondary = BrushSettings {
            wet_edges: true,
            wet_edge: Some(second.clone()),
            mix_settings: crate::transport::BrushMixSettings { enabled: true, ..Default::default() },
            ..Default::default()
        };
        let brush = BrushSettings {
            wet_edges: true,
            wet_edge: Some(first.clone()),
            mix_settings: crate::transport::BrushMixSettings { enabled: true, ..Default::default() },
            dual_brush: crate::DualBrush { enabled: true, mode: crate::MaskMode::Normal, full_parameters: Some(Box::new(secondary)), ..Default::default() },
            ..Default::default()
        };
        let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::F32, true);
        let destination = [0.8, 0.6, 0.4, 1.0];
        let base = Surface::with_default(fmt, &destination);
        let mut renderer = StrokeRenderer::on_surface(&brush, &base, 1.0);
        let rect = Rect::new(0, 0, 1, 1);
        renderer.cov.accumulate_wet(rect, &[0.4], 1.0, None, None, Some((first.resolve(1.0, 20.0), None)), None);
        renderer.dual.as_mut().unwrap().accumulate_wet(rect, &[0.6], 1.0, None, None, Some((second.resolve(1.0, 20.0), None)), None);
        let a = [0.5, 0.3, 0.1, 1.0];
        let b = [0.2, 0.6, 0.8, 1.0];
        renderer.transports[0].as_mut().unwrap().visible_mut().write_pixel(0, 0, &a);
        renderer.transports[1].as_mut().unwrap().visible_mut().write_pixel(0, 0, &b);
        let (_, edge_a, wet_a) = renderer.wet_pixel(false, 0, 0);
        let (_, edge_b, wet_b) = renderer.wet_pixel(true, 0, 0);
        let a = first.color(a, destination, edge_a, wet_a);
        let b = second.color(b, destination, edge_b, wet_b);
        let p = 0.4 * brush.dual_brush.primary_strength;
        let d = 0.6 * brush.dual_brush.secondary_strength;
        let weight = d / (p + d);
        let factor = (renderer.coverage_at(0, 0) / (p + d - p * d)).clamp(0.0, 1.0);
        let expected: [f32; 4] = std::array::from_fn(|i| destination[i] + (a[i] + (b[i] - a[i]) * weight - destination[i]) * factor);
        let actual = renderer.transported_output(destination, [0.0; 4], 0, 0, 1.0);
        for i in 0..4 {
            assert!((actual[i] - expected[i]).abs() < 1e-6, "{actual:?} != {expected:?}");
        }
    }

    #[test]
    fn lane_color_attribute_uses_lane_content_and_coverage_once() {
        let attrs = crate::ColorAttributes {
            enabled: true,
            blend: crate::AttributeMode::Overlay,
            blend_strength: 1.0,
            color: crate::AttributeMode::Off,
            color_strength: 0.0,
        };
        let destination = [0.90, 0.75, 0.60, 1.0];
        let value = [0.95, 0.85, 0.75, 0.5];
        let out = lane_color_attribute_value(&attrs, value, destination, 0.8);
        // Opaque backdrop: dst + (Overlay(dst, laneRGB) - dst) * cov, once.
        // Overlay = (0.99, 0.925, 0.80); -> (0.972, 0.890, 0.760).
        for (got, want) in out[..3].iter().zip([0.972, 0.890, 0.760]) {
            assert!((got - want).abs() < 1e-4, "{out:?}");
        }
        assert_eq!(out[3], value[3]);
        // The lane pixel's own alpha no longer multiplies coverage again.
        let opaque_lane = lane_color_attribute_value(&attrs, [value[0], value[1], value[2], 1.0], destination, 0.8);
        assert_eq!(out[..3], opaque_lane[..3]);
        // Off / disabled leaves the lane pixel untouched.
        let off = crate::ColorAttributes { enabled: false, ..attrs };
        assert_eq!(lane_color_attribute_value(&off, value, destination, 0.8), value);
    }

    #[test]
    fn saturated_alpha_still_accepts_the_next_dab_color() {
        let mut map = CoverageMap::new(3);
        let rect = Rect::new(0, 0, 1, 1);
        map.accumulate(rect, &[1.0], 1.0, Some(&[1.0, 0.0, 0.0]), None);
        map.accumulate(rect, &[1.0], 1.0, Some(&[0.0, 0.0, 1.0]), None);
        let tile = &map.tiles[&(0, 0)];
        assert_eq!(tile.cov[0], 1.0);
        assert_eq!(&tile.col[..3], &[0.0, 0.0, 1.0]);
    }

    #[test]
    fn c3_soft_tip_has_exact_gaussian_edge_and_sampled_hardness_only_removes_coverage() {
        let tail = (-2.5f32).exp();
        let expected = ((-2.5f32 * 0.25).exp() - tail) / (1.0 - tail);
        assert!((c3_tip_falloff(5.0, 10.0, 0.0, false) - expected).abs() < 1e-6);
        assert_eq!(c3_tip_falloff(10.0, 10.0, 0.0, false), 0.0);
        assert_eq!(c3_tip_falloff(10.1, 10.0, 1.0, true), 0.0);
        let tile = crate::GrayTile::from_fn(8, 8, |x, y| if x > 1 && x < 6 && y > 1 && y < 6 { 1.0 } else { 0.0 });
        let m = Mips::new(&tile);
        for y in 0..16 {
            for x in 0..16 {
                let u = (x as f32 + 0.5) / 16.0;
                let v = (y as f32 + 0.5) / 16.0;
                assert!(c3_sampled_mask(&m, u, v, 0.0) <= c3_sampled_mask(&m, u, v, 1.0) + 1e-6);
            }
        }
        assert_eq!(triangle_mask(9.0, 0.0, 10.0, 1.0, 1.0, false), 0.0);
        assert!(triangle_mask(0.0, 0.0, 10.0, 1.0, 1.0, false) > 0.9);
    }

    #[test]
    fn pigment_shading_is_incremental_and_selection_clipped() {
        use crate::pigment_material::PigmentSettings;
        let brush = BrushSettings {
            c3_tip_math: true,
            hardness: 0.6,
            color: [0.6, 0.2, 0.1, 1.0],
            pigment: Some(PigmentSettings {
                enabled: true,
                thickness: 80.0,
                visual_thickness: 70.0,
                highlight_strength: 0.6,
                liquidity: 0.4,
                ..Default::default()
            }),
            ..Default::default()
        };
        let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::F32, true);
        let base = Surface::with_default(fmt, &[0.2, 0.3, 0.4, 1.0]);
        let mut renderer = StrokeRenderer::on_surface(&brush, &base, 1.0);
        let mut incremental = base.clone();
        let mut dabs = Vec::new();
        for x in [60.0, 64.0, 69.0] {
            let mut d = Dab::round(Point::new(x, 32.0), 9.0, 0.7);
            d.color = brush.color;
            d.hardness = brush.hardness;
            d.pigment = crate::pigment_material::ResolvedPigment {
                enabled: true,
                pressure: 1.0,
                thickness: 0.8,
                visual_thickness: 0.7,
                highlight_strength: 0.6,
                liquidity: 0.4,
                ..Default::default()
            };
            dabs.push(d);
        }
        for d in &dabs {
            renderer.dab_buf.push(*d);
            renderer.raster_pending();
            renderer.composite(&base, &mut incremental, None, false, false);
        }
        let mut whole = StrokeRenderer::on_surface(&brush, &base, 1.0);
        whole.dab_buf = dabs;
        whole.raster_pending();
        let mut target = base.clone();
        whole.composite(&base, &mut target, None, false, true);
        for y in 20..45 {
            for x in 48..82 {
                let a = incremental.rgba(x, y);
                let b = target.rgba(x, y);
                for ch in 0..4 {
                    assert!((a[ch] - b[ch]).abs() < 1e-5, "({x},{y}) {a:?} != {b:?}");
                }
            }
        }
        let sf = PixelFormat::new(ColorMode::Grayscale, SampleType::F32, false);
        let mut selection = Surface::new(sf);
        selection.write_pixel(64, 32, &[1.0]);
        let mut clipped = base.clone();
        whole.composite(&base, &mut clipped, Some(&selection), false, true);
        assert_eq!(clipped.rgba(63, 32), base.rgba(63, 32));
        assert_eq!(clipped.rgba(65, 32), base.rgba(65, 32));
        assert_ne!(clipped.rgba(64, 32), base.rgba(64, 32));
    }

    #[test]
    fn pigment_bilinear_sampling_interpolates_across_negative_tile_boundary() {
        let mut map = CoverageMap::new(0);
        map.accumulate(Rect::new(-1, 0, 1, 1), &[1.0, 1.0], 1.0, None, None);
        for ((tx, _), tile) in &mut map.tiles {
            tile.pigment = vec![[if *tx < 0 { 0.0 } else { 1.0 }; 4]; tile.cov.len()];
        }
        assert_eq!(map.pigment_sample(-0.25, 0.0), [0.75; 4]);
        assert_eq!(map.pigment_sample(-0.75, 0.0), [0.25; 4]);
    }

    #[test]
    fn dual_brush_opacity_controls_mask_strength() {
        // Secondary Strength scales the dual coverage, Opacity the mask strength: both must be
        // set for the secondary tip to contribute at all.
        let brush = BrushSettings { dual_brush: crate::DualBrush { opacity: 0.25, secondary_strength: 1.0, ..Default::default() }, ..Default::default() };
        let ctx = BrushContext::new(&brush);
        let got = ctx.stroke_mask(0.8, Some(0.2), 0, 0);
        assert!((got - 0.64).abs() < 1e-6, "{got}");
    }

    #[test]
    fn material_single_filters_each_dab_before_accumulating_color() {
        for style in [WetStyle::Photoshop, WetStyle::Watercolor, WetStyle::Watercolor2] {
            let settings = WetEdgeSettings { style, outline: WetOutline::Single, color_mode: WetColorMode::Hsl, ..Default::default() };
            let brush = BrushSettings { hardness: 0.2, wet_edges: true, wet_edge: Some(settings.clone()), ..Default::default() };
            let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::F32, true);
            let base = Surface::with_default(fmt, &[0.8, 0.7, 0.6, 1.0]);
            let mut renderer = StrokeRenderer::on_surface(&brush, &base, 1.0);
            let mut a = Dab::round(Point::new(32.0, 32.0), 10.0, 0.5);
            a.color = [0.6, 0.3, 0.2, 1.0];
            a.wet_edge = settings.resolve(0.0, 20.0);
            a.wet_edge.strength = 0.0;
            let mut b = a;
            b.radius = 30.0;
            b.color = [0.2, 0.5, 0.4, 1.0];
            b.wet_edge = settings.resolve(1.0, 60.0);
            let rect = Rect::new(41, 32, 42, 33);
            let mut expected = [0.0; 3];
            let mut coverage = 0.0;
            for dab in [a, b] {
                let (mut alpha, mut edge) = (Vec::new(), Vec::new());
                renderer.ctx.rasterize_into(&dab, false, rect, &mut alpha, Some(&mut edge));
                let filtered = settings.color(dab.color, [0.8, 0.7, 0.6, 1.0], edge[0], dab.wet_edge);
                let next = coverage + alpha[0] * (dab.opacity - coverage);
                let weight = next.min(dab.opacity * alpha[0]);
                let retained = (next - weight).max(0.0);
                for ch in 0..3 {
                    expected[ch] = filtered[ch] * weight + if coverage > 0.0001 { expected[ch] / coverage * retained } else { 0.0 };
                }
                coverage = next;
            }
            renderer.dab_buf = vec![a, b];
            renderer.raster_pending();
            let tile = &renderer.cov.tiles[&(0, 0)];
            let offset = (32 * COV_TILE as usize + 41) * 3;
            for (got, want) in tile.col[offset..offset + 3].iter().zip(expected) {
                assert!((*got - want).abs() < 1e-6, "{style:?}: {got} != {want}");
            }
            let mut target = base.clone();
            renderer.composite(&base, &mut target, None, false, true);
            let actual = target.rgba(41, 32);
            for ch in 0..3 {
                let want = expected[ch] + [0.8, 0.7, 0.6][ch] * (1.0 - coverage);
                assert!((actual[ch] - want).abs() < 1e-6, "{style:?} composite channel {ch}");
            }
        }
    }

    /// The tabulated per-dab pattern sampler and the tiled fill must reproduce
    /// `ColorPattern::sample_pigment` and the original per-pixel colour loop bit for bit.
    #[test]
    fn mix_and_blur_lanes_are_independent() {
        use crate::transport::{BrushMixSettings, MixAlgorithm};
        let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::F32, true);
        let mut base = Surface::new(fmt);
        for y in 0..64 {
            for x in 0..80 {
                let px = if x < 40 { [0.85, 0.15, 0.1, 1.0] } else { [0.1, 0.15, 0.85, 1.0] };
                base.write_pixel(x, y, &px);
            }
        }
        let run = |strength: f32, blur: f32| {
            let brush = BrushSettings {
                size: 16.0,
                hardness: 0.7,
                spacing: 0.25,
                color: [1.0, 1.0, 1.0, 1.0],
                mix_settings: BrushMixSettings {
                    enabled: true,
                    smudge_enabled: strength > 0.0,
                    blur_enabled: blur > 0.0,
                    color_output: true,
                    strength,
                    blur_strength: blur,
                    algorithm: MixAlgorithm::V1,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut dabs = Vec::new();
            for i in 0..10 {
                let mut d = Dab::round(Point::new(24.0 + i as f64 * 3.0, 32.0), 8.0, 0.7);
                d.color = [1.0, 1.0, 1.0, 1.0];
                d.alpha = 0.5;
                d.opacity = 0.9;
                d.mix_strength = strength;
                d.blur_strength = blur;
                d.hardness = 0.7;
                dabs.push(d);
            }
            let mut renderer = StrokeRenderer::on_surface(&brush, &base, 1.0);
            renderer.dab_buf = dabs;
            renderer.raster_pending();
            let mut target = base.clone();
            renderer.composite(&base, &mut target, None, false, true);
            target
        };
        let plain = run(0.0, 0.0);
        let mixed = run(1.0, 0.0);
        let blurred = run(0.0, 1.0);
        let both = run(1.0, 1.0);
        let diff = |a: [f32; 4], b: [f32; 4]| (0..3).map(|i| (a[i] - b[i]).abs()).fold(0.0f32, f32::max);
        let mix_signal = diff(mixed.rgba(44, 32), plain.rgba(44, 32));
        let blur_signal = diff(blurred.rgba(36, 32), plain.rgba(36, 32));
        let both_mix = diff(both.rgba(44, 32), blurred.rgba(44, 32));
        let both_blur = diff(both.rgba(36, 32), mixed.rgba(36, 32));
        assert!(mix_signal > 0.05, "smudge dragged no colour across the boundary");
        assert!(blur_signal > 0.02, "blur did not blend the existing picture into the stroke");
        // Blur acts first and mixing works on the post-blur pixels (C3's dab order): both
        // effects stay visible in one stroke instead of one hiding the other.
        assert!(both_mix > mix_signal * 0.35, "blur erased the mixing effect");
        assert!(both_blur > blur_signal * 0.2, "mixing erased the blur effect");
    }

    #[test]
    fn pattern_dab_fast_sampler_matches_sample_pigment_bit_for_bit() {
        let (pw, ph) = (13u32, 9u32);
        let mut pixels = Vec::new();
        let mut seed = 7u32;
        for i in 0..(pw * ph) as usize {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let r = ((seed >> 8) & 255) as f32 / 255.0;
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            let a = if i % 7 == 0 { 0.0 } else { ((seed >> 8) & 255) as f32 / 255.0 };
            pixels.push([r, 1.0 - r, (r * 0.5 + 0.25).clamp(0.0, 1.0), a]);
        }
        let pattern = ColorPattern { width: pw, height: ph, pixels: pixels.into() };
        for &(radius, cx, cy, rect) in &[
            (24.0f32, 60.37f32, 40.91f32, Rect::new(30, 10, 90, 70)),
            (5.0f32, 50.0f32, 50.0f32, Rect::new(38, 38, 62, 62)),
            (3.0f32, 61.5f32, 47.25f32, Rect::new(52, 38, 72, 58)),
            (40.0f32, 60.93f32, 50.21f32, Rect::new(0, 0, 120, 100)),
        ] {
            let scale = pw.max(ph) as f32 / (2.0 * radius).max(1.0);
            let plan = PatternDab::new(&pattern, rect, cx, cy, scale);
            for j in 0..rect.height() as usize {
                for i in 0..rect.width() as usize {
                    let x = scale * (rect.x0 as f32 + i as f32 + 0.5 - cx);
                    let y = scale * (rect.y0 as f32 + j as f32 + 0.5 - cy);
                    assert_eq!(plan.sample(&pattern.pixels, i, j), pattern.sample_pigment(x, y), "radius {radius} pixel {i},{j}");
                }
            }
            // The tiled fill (parallel for big rects) against the original per-pixel loop.
            let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::U8, true);
            let (w, h) = (rect.width() as usize, rect.height() as usize);
            let mut coverage: Vec<f32> = (0..w * h).map(|i| 0.05 + 0.95 * ((i * 37 % 101) as f32 / 100.0)).collect();
            let base = coverage.clone();
            let mut colors = Vec::new();
            assert!(fill_pattern_colors(&pattern, rect, cx, cy, scale, fmt, &mut coverage, &mut colors));
            let mut reference_coverage = base;
            let mut reference_colors = Vec::new();
            let mut native = [0.0f32; 8];
            for (k, cov) in reference_coverage.iter_mut().enumerate() {
                let rgba = pattern.sample_pigment(
                    scale * (rect.x0 as f32 + (k % w) as f32 + 0.5 - cx),
                    scale * (rect.y0 as f32 + (k / w) as f32 + 0.5 - cy),
                );
                *cov *= rgba[3];
                from_rgba_into(&fmt, rgba, &mut native);
                reference_colors.extend_from_slice(&native[..fmt.mode.color_channels()]);
            }
            assert_eq!(coverage, reference_coverage, "radius {radius} coverage");
            assert_eq!(colors, reference_colors, "radius {radius} colours");
        }
    }
}
