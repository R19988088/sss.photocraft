//! Generic dab-driven stroke machinery for the retouching tools (Clone Stamp, Healing Brush, Spot
//! Healing, Dodge/Burn/Sponge, Blur/Sharpen, Smudge, History Brush).
//!
//! Two stroke shapes cover every retouching tool:
//!
//! * **Accumulate, then composite** ([`stroke_coverage`] + [`apply_coverage`]): the stroke's dabs build
//!   up one coverage map (flow builds up, capped at 1), and a *paint image* computed once from the
//!   pre-stroke state (a cloned source, a healed patch, an earlier history state…) is composited
//!   through it at the stroke's opacity. Pixels painted earlier in the same stroke are never re-sampled.
//! * **Sequential dabs** ([`apply_dab_stroke`]): each dab edits a working copy in place (so dab *n*
//!   sees the result of dab *n − 1*, as Dodge, Blur or Smudge need), and the finished working copy is
//!   mixed back at the stroke's opacity.
//!
//! All pixel data here is the surface's *native* channels as normalised `f32` (any depth, any colour
//! model); colour-space-specific work happens in the callbacks.

use photocraft_color::{BlendMode, PixelFormat};
use photocraft_geom::Rect;
use photocraft_raster::{Surface, from_rgba_into, to_rgba};
use rayon::prelude::*;

use crate::{Dab, Stroke, dab_coverage, dabs};

/// A rectangle of native-channel pixels (`rect.width() × rect.height() × ch` floats, row-major).
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub rect: Rect,
    pub ch: usize,
    pub data: Vec<f32>,
}

impl Region {
    /// A zeroed region.
    pub fn new(rect: Rect, ch: usize) -> Self {
        Self { rect, ch, data: vec![0.0; rect.width() as usize * rect.height() as usize * ch] }
    }
    /// Read `rect` from a surface.
    pub fn read(s: &Surface, rect: Rect) -> Self {
        Self { rect, ch: s.channels(), data: s.read_region(rect) }
    }
    /// Read `rect` from a surface, reusing this region's buffer.
    pub fn read_into(&mut self, s: &Surface, rect: Rect) {
        self.rect = rect;
        self.ch = s.channels();
        s.read_region_into(rect, &mut self.data);
    }
    pub fn width(&self) -> usize {
        self.rect.width() as usize
    }
    pub fn height(&self) -> usize {
        self.rect.height() as usize
    }
    /// Pixel index of document coordinate `(x, y)` (must lie inside `rect`).
    #[inline]
    pub fn index(&self, x: i32, y: i32) -> usize {
        (y - self.rect.y0) as usize * self.width() + (x - self.rect.x0) as usize
    }
    #[inline]
    pub fn px(&self, x: i32, y: i32) -> &[f32] {
        let i = self.index(x, y) * self.ch;
        &self.data[i..i + self.ch]
    }
    #[inline]
    pub fn px_mut(&mut self, x: i32, y: i32) -> &mut [f32] {
        let i = self.index(x, y) * self.ch;
        let n = self.ch;
        &mut self.data[i..i + n]
    }
    /// Copy of the sub-rectangle `r` (clipped to this region).
    pub fn crop(&self, r: Rect) -> Region {
        let r = r.intersect(&self.rect);
        let mut out = Region::new(r, self.ch);
        let (w, n) = (r.width() as usize, self.ch);
        for y in r.y0..r.y1 {
            let s = self.index(r.x0, y) * n;
            let d = (y - r.y0) as usize * w * n;
            out.data[d..d + w * n].copy_from_slice(&self.data[s..s + w * n]);
        }
        out
    }
    /// Write this region into a surface.
    pub fn write(&self, s: &mut Surface) {
        s.write_region(self.rect, &self.data);
    }
    /// Write the sub-rectangle `r` of this region back into a surface, row by row.
    pub fn write_sub(&self, s: &mut Surface, r: Rect) {
        let r = r.intersect(&self.rect);
        if r.is_empty() {
            return;
        }
        if r == self.rect {
            if r.width() as i64 * r.height() as i64 >= 16384 {
                s.write_region_par(r, &self.data);
            } else {
                s.write_region(r, &self.data);
            }
            return;
        }
        let n = self.ch;
        let row = r.width() as usize * n;
        let mut buf = Vec::with_capacity(row);
        for y in r.y0..r.y1 {
            let start = self.index(r.x0, y) * n;
            buf.clear();
            buf.extend_from_slice(&self.data[start..start + row]);
            s.write_region(Rect::new(r.x0, y, r.x1, y + 1), &buf);
        }
    }
}

/// One dab's footprint: coverage (hardness falloff × dab alpha) over its bounding rectangle.
#[derive(Clone, Debug, PartialEq)]
pub struct Footprint {
    pub dab: Dab,
    /// Position of the dab in the stroke (0 = first).
    pub index: usize,
    pub rect: Rect,
    /// `rect.width() × rect.height()` coverage values in 0..1 (already multiplied by flow/pressure).
    pub cov: Vec<f32>,
}

impl Footprint {
    #[inline]
    pub fn at(&self, x: i32, y: i32) -> f32 {
        self.cov[(y - self.rect.y0) as usize * self.rect.width() as usize + (x - self.rect.x0) as usize]
    }
}

/// Bounding rectangle of a dab (1 px of anti-aliasing slack included).
pub fn dab_rect(d: &Dab) -> Rect {
    crate::render::rect_around(d, d.radius)
}

/// Rasterize one dab's coverage.
pub fn footprint(d: &Dab, index: usize, hardness: f32) -> Footprint {
    // A soft tip paints past its nominal radius.
    let rect = crate::render::rect_around(d, crate::tip_reach(d.radius, hardness).max(d.radius));
    let (cx, cy) = (d.center.x as f32, d.center.y as f32);
    let mut cov = Vec::with_capacity(rect.width() as usize * rect.height() as usize);
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            let dist = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            cov.push(dab_coverage(dist, d.radius, hardness) * d.alpha);
        }
    }
    Footprint { dab: *d, index, rect, cov }
}

/// Union of the dabs' rectangles.
pub fn stroke_bounds(ds: &[Dab]) -> Rect {
    ds.iter().fold(Rect::EMPTY, |r, d| r.union(&dab_rect(d)))
}

/// Accumulated coverage of a whole stroke: dabs build up (`c ← c + d·(ceil − c)`, "flow"), capped at
/// each dab's opacity ceiling; stroke-level masks (dual brush, texture) applied. Returns the stroke
/// bounds and `width × height` coverage values. Uses the full brush engine (tips and dynamics).
pub fn stroke_coverage(stroke: &Stroke) -> (Rect, Vec<f32>) {
    let mut r = crate::StrokeRenderer::new(&stroke.brush, None, 1.0);
    r.push(&stroke.points);
    r.finish();
    r.dense_coverage()
}

/// [`stroke_coverage`] that admits the **rendered** extent before it is made dense: `None` when the
/// stroke covers more than `max_pixels`.
///
/// Rendering itself is tiled, so it holds only the tiles the dabs touch. The bounds are read from
/// those tiles, after tips, dynamics and scattering have placed every dab, so this is the stroke's
/// real extent rather than an estimate from the input points. Only then is the `width × height`
/// buffer allocated, which is what callers need bounded.
pub fn stroke_coverage_within(stroke: &Stroke, max_pixels: u64) -> Option<(Rect, Vec<f32>)> {
    let mut r = crate::StrokeRenderer::new(&stroke.brush, None, 1.0);
    r.push(&stroke.points);
    r.finish();
    let b = r.bounds();
    if u64::from(b.width()).saturating_mul(u64::from(b.height())) > max_pixels {
        return None;
    }
    Some(r.dense_coverage())
}

/// Index of the alpha channel, if the format has one.
#[inline]
pub fn alpha_index(fmt: &PixelFormat) -> Option<usize> {
    fmt.alpha.then(|| fmt.mode.color_channels())
}

/// Normal-mode "source over destination" at coverage `k`, in native channels (colour channels are
/// channel-agnostic, so this works for RGB, Gray, CMYK, Lab… at any depth).
#[inline]
pub fn over_native(fmt: &PixelFormat, dst: &mut [f32], src: &[f32], k: f32, lock_transparency: bool) {
    match alpha_index(fmt) {
        Some(a) => {
            let (da, sa) = (dst[a], src[a] * k);
            let oa = sa + da * (1.0 - sa);
            if oa > 0.0 {
                for c in 0..a {
                    dst[c] = (src[c] * sa + dst[c] * da * (1.0 - sa)) / oa;
                }
            }
            if !lock_transparency {
                dst[a] = oa;
            }
        }
        None => {
            for c in 0..dst.len() {
                dst[c] += (src[c] - dst[c]) * k;
            }
        }
    }
}

/// Composite a paint image through a coverage map onto `target`.
///
/// `paint` must cover `rect`; `cov` has one value per pixel of `rect`. The per-pixel weight is
/// `cov × opacity × selection`. Non-normal blend modes composite in straight RGBA (W3C formula).
#[allow(clippy::too_many_arguments)]
pub fn apply_coverage(
    target: &mut Surface,
    rect: Rect,
    cov: &[f32],
    opacity: f32,
    selection: Option<&Surface>,
    lock_transparency: bool,
    paint: &Region,
    blend: BlendMode,
) -> Rect {
    if rect.is_empty() {
        return Rect::EMPTY;
    }
    let fmt = target.format();
    let n = fmt.channels();
    let mut region = target.read_region(rect);
    let w = rect.width() as usize;
    let a = alpha_index(&fmt);
    for (i, c) in cov.iter().enumerate() {
        let x = rect.x0 + (i % w) as i32;
        let y = rect.y0 + (i / w) as i32;
        let sel = selection.map_or(1.0, |s| s.sample_channel(x, y, 0));
        let k = (c * opacity * sel).min(1.0);
        if k <= 0.0 {
            continue;
        }
        let px = &mut region[i * n..(i + 1) * n];
        if lock_transparency && a.is_some_and(|a| px[a] <= 0.0) {
            continue;
        }
        let src = paint.px(x, y);
        if blend == BlendMode::Normal {
            over_native(&fmt, px, src, k, lock_transparency);
        } else {
            let d = to_rgba(&fmt, px);
            let s = to_rgba(&fmt, src);
            let mut o = photocraft_color::blend::composite(blend, d, s, k);
            if lock_transparency {
                o[3] = d[3];
            }
            let mut enc = [0.0f32; 8];
            from_rgba_into(&fmt, o, &mut enc);
            px.copy_from_slice(&enc[..n]);
        }
    }
    target.write_region(rect, &region);
    rect
}

/// Run a sequential-dab stroke: `effect(work, footprint)` edits the working copy for each dab in
/// order; the result is mixed back at `stroke.brush.opacity × selection`.
///
/// The working copy covers the stroke bounds grown by `halo` pixels so neighbourhood effects (blur,
/// sharpen) can read around each dab; only the stroke bounds are written back. With
/// `lock_transparency`, alpha is preserved. Returns the damaged rectangle.
pub fn apply_dab_stroke(
    target: &mut Surface,
    stroke: &Stroke,
    selection: Option<&Surface>,
    lock_transparency: bool,
    halo: i32,
    mut effect: impl FnMut(&mut Region, &Footprint),
) -> Rect {
    let ds = dabs(stroke);
    if ds.is_empty() {
        return Rect::EMPTY;
    }
    let ctx = crate::BrushContext::new(&stroke.brush);
    let bounds = ds.iter().fold(Rect::EMPTY, |r, d| r.union(&ctx.dab_rect(d, false)));
    let outer = Rect::new(bounds.x0 - halo, bounds.y0 - halo, bounds.x1 + halo, bounds.y1 + halo);
    let orig = Region::read(target, outer);
    let mut work = orig.clone();
    for (i, d) in ds.iter().enumerate() {
        effect(&mut work, &ctx.footprint(d, i));
    }
    mix_back(target, &orig, &work, bounds, stroke.brush.opacity, selection, lock_transparency);
    bounds
}

/// Mix a sequential-dab stroke's working pixels `work` back over the original `orig` at
/// `opacity × selection` inside `rect`, and write that area to `target`: the last step of
/// [`apply_dab_stroke`], shared with live previews that run the dabs as they come.
pub fn mix_back(target: &mut Surface, orig: &Region, work: &Region, rect: Rect, opacity: f32, selection: Option<&Surface>, lock_transparency: bool) {
    let fmt = target.format();
    let a = alpha_index(&fmt);
    let mut out = orig.crop(rect);
    let n = out.ch;
    let opacity = opacity.clamp(0.0, 1.0);
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            let k = opacity * selection.map_or(1.0, |s| s.sample_channel(x, y, 0));
            if k <= 0.0 {
                continue;
            }
            let wv = work.px(x, y);
            let i = out.index(x, y) * n;
            let o = &mut out.data[i..i + n];
            match a {
                // Alpha changes: mix premultiplied, so colour under transparent pixels doesn't bleed in.
                Some(a) if !lock_transparency => mix_premultiplied(o, wv, a, k),
                _ => {
                    for c in 0..n {
                        if lock_transparency && Some(c) == a {
                            continue;
                        }
                        o[c] += (wv[c] - o[c]) * k;
                    }
                }
            }
        }
    }
    out.write(target);
}

/// `dst ← lerp(dst, src, k)` in premultiplied space (straight in, straight out; `a` = alpha index).
/// Where the result is fully transparent the colour is mixed straight, so it stays defined.
#[inline]
pub fn mix_premultiplied(dst: &mut [f32], src: &[f32], a: usize, k: f32) {
    let (Some(&da), Some(&sa)) = (dst.get(a), src.get(a)) else { return };
    let oa = da + (sa - da) * k;
    for (c, (d, s)) in dst.iter_mut().zip(src).enumerate() {
        if c == a {
            continue;
        }
        *d = if oa > 1e-6 { (*d * da + (*s * sa - *d * da) * k) / oa } else { *d + (*s - *d) * k };
    }
    if let Some(d) = dst.get_mut(a) {
        *d = oa;
    }
}

/// Smudge state: a colour buffer carried from dab to dab (centred on the dab), which is laid down at
/// `strength` and then re-picks-up the pixels under the dab. Use with [`apply_dab_stroke`].
#[derive(Clone, Debug)]
pub struct Smudge {
    /// How much carried colour each dab lays down and keeps: 0..1 is the legacy range, values
    /// above 1 (up to `transport::MIX_STRENGTH_SCALE`) lay down with coverage clamped to 1 and
    /// keep the carry fully (the re-pickup weight is clamped to 0..1).
    pub strength: f32,
    /// Finger painting: start the stroke with this native-channel colour instead of the pixels under
    /// the first dab.
    pub finger: Option<Vec<f32>>,
    radius: i32,
    /// Alpha channel index: when set, the carried colour is premultiplied, so smudging into or out
    /// of transparency never drags in the (meaningless) colour of transparent pixels.
    alpha: Option<usize>,
    /// Carried colour (premultiplied when `alpha` is set). For RGBA with alpha it is stored as
    /// per-row channel planes in SIMD lane order so the hot loop needs no deinterleave/interleave.
    carry: Option<Vec<f32>>,
    carry_planar: bool,
    lanes: usize,
    perm: [usize; 16],
    inv: [usize; 16],
}

impl Smudge {
    pub fn new(strength: f32, finger: Option<Vec<f32>>, max_brush_size: f32) -> Self {
        Self {
            strength: strength.clamp(0.0, 1.0),
            finger,
            radius: (max_brush_size / 2.0).ceil() as i32 + 2,
            alpha: None,
            carry: None,
            carry_planar: false,
            lanes: 0,
            perm: [0; 16],
            inv: [0; 16],
        }
    }

    /// Mix in premultiplied space using alpha channel `a` (the format's [`alpha_index`]).
    pub fn with_alpha(mut self, a: Option<usize>) -> Self {
        self.alpha = a;
        self
    }

    /// Apply one dab to the working copy.
    pub fn dab(&mut self, work: &mut Region, fp: &Footprint) {
        let dest = work.rect;
        self.dab_in(work, fp, dest);
    }

    /// [`Smudge::dab`] over `dest` while `work` may cover a larger window around it.
    pub fn dab_in(&mut self, work: &mut Region, fp: &Footprint, dest: Rect) {
        let (r, n) = (self.radius, work.ch);
        let side = (2 * r + 1) as usize;
        let (cx, cy) = (fp.dab.center.x.floor() as i32, fp.dab.center.y.floor() as i32);
        let wr = work.rect;
        let dest = dest.intersect(&wr);
        let alpha = self.alpha.filter(|a| *a < n);
        let planar = n == 4 && alpha == Some(3);
        if planar && self.lanes == 0 {
            let (lanes, perm, inv) = crate::mix_simd::lane_layout();
            self.lanes = lanes;
            self.perm = perm;
            self.inv = inv;
        }
        let pside = if planar {
            (side + self.lanes - 1) / self.lanes * self.lanes
        } else {
            side
        };
        if self.carry_planar != planar && self.carry.is_some() && n == 4 && self.lanes > 0 {
            let old = self.carry.take().unwrap();
            let old_pside = (side + self.lanes - 1) / self.lanes * self.lanes;
            let mut new = vec![0.0f32; side * pside * 4 + (if planar { 0 } else { 0 })];
            if !planar {
                new.resize(side * side * 4, 0.0);
            }
            let (lanes, inv) = (self.lanes, self.inv);
            if planar {
                for row in 0..side {
                    for qx in 0..side {
                        let slot = (qx / lanes) * lanes + inv[qx % lanes];
                        for c in 0..4 {
                            new[row * pside * 4 + c * pside + slot] = old[(row * side + qx) * 4 + c];
                        }
                    }
                }
            } else if self.carry_planar {
                for row in 0..side {
                    for qx in 0..side {
                        let slot = (qx / lanes) * lanes + inv[qx % lanes];
                        for c in 0..4 {
                            new[(row * side + qx) * 4 + c] = old[row * old_pside * 4 + c * old_pside + slot];
                        }
                    }
                }
            }
            self.carry = Some(new);
        }
        self.carry_planar = planar;
        if self.carry.is_none() {
            let mut c = vec![0.0f32; side * pside * n];
            let mut buf = [0.0f32; 16];
            let (lanes, inv) = (self.lanes, self.inv);
            for qy in 0..side {
                for qx in 0..side {
                    let (x, y) = (cx + qx as i32 - r, cy + qy as i32 - r);
                    if let Some(f) = &self.finger {
                        let m = n.min(buf.len());
                        buf[..m].copy_from_slice(&f[..m.min(f.len())]);
                        if f.len() < n {
                            buf[f.len()..n].fill(1.0);
                        }
                        premultiply(&mut buf[..n], alpha);
                    } else {
                        let px = work.px(x.clamp(wr.x0, wr.x1 - 1), y.clamp(wr.y0, wr.y1 - 1));
                        let m = n.min(buf.len());
                        buf[..m].copy_from_slice(&px[..m]);
                        premultiply(&mut buf[..m], alpha);
                    }
                    if planar {
                        let slot = (qx / lanes) * lanes + inv[qx % lanes];
                        for ch in 0..4 {
                            c[qy * pside * 4 + ch * pside + slot] = buf[ch];
                        }
                    } else {
                        let q = (qy * side + qx) * n;
                        c[q..q + n].copy_from_slice(&buf[..n]);
                    }
                }
            }
            self.carry = Some(c);
        }
        let carry = self.carry.as_mut().unwrap();
        let strength = self.strength;
        // `Dab::mix_strength` reaches 10× the legacy 0..1 unit: the laid-down coverage saturates
        // at 1, while the carry feedback keeps its 0..1 weight so it never extrapolates.
        let keep = strength.clamp(0.0, 1.0);
        let y0 = cy - r;
        let qy0 = (dest.y0 - y0).clamp(0, side as i32) as usize;
        let qy1 = (dest.y1 - y0).clamp(0, side as i32) as usize;
        if qy0 >= qy1 {
            return;
        }
        let w = work.width();
        let row_len = w * n;
        let work_row0 = (y0 + qy0 as i32 - wr.y0) as usize;
        let carry_slice = &mut carry[qy0 * pside * n..qy1 * pside * n];
        let work_slice = &mut work.data[work_row0 * row_len..work_row0 * row_len + (qy1 - qy0) * row_len];
        if n == 4 && alpha == Some(3) {
            let arch = pulp::Arch::new();
            let ik = 1.0 - keep;
            let (fp_x0, fp_x1, fp_y0, fp_y1, fw) = (fp.rect.x0, fp.rect.x1, fp.rect.y0, fp.rect.y1, fp.rect.width() as usize);
            let row_band = crate::mix_simd::row_band(qy1 - qy0);
            carry_slice
                .par_chunks_mut(pside * 4 * row_band)
                .zip(work_slice.par_chunks_mut(row_len * row_band))
                .enumerate()
                .for_each(|(band, (cr_band, wr_band))| {
                    for (j, (cr, wr_row)) in cr_band.chunks_mut(pside * 4).zip(wr_band.chunks_mut(row_len)).enumerate() {
                        let row = band * row_band + j;
                        let y = y0 + (qy0 + row) as i32;
                        let cov_row = (y >= fp_y0 && y < fp_y1).then(|| &fp.cov[(y - fp_y0) as usize * fw..]);
                        arch.dispatch(SmudgeRowPlanar {
                            wr_row,
                            cr_row: cr,
                            side: pside,
                            cov_row,
                            cx,
                            r,
                            dest_x0: dest.x0,
                            dest_x1: dest.x1,
                            wr_x0: wr.x0,
                            fp_x0,
                            fp_x1,
                            strength,
                            keep,
                            ik,
                            inv: self.inv,
                        });
                    }
                });
            return;
        }
        carry_slice.par_chunks_mut(side * n).zip(work_slice.par_chunks_mut(row_len)).enumerate().for_each(|(row, (cr, wr_row))| {
            let y = y0 + (qy0 + row) as i32;
            let mut buf = [0.0f32; 16];
            let cov_row = (y >= fp.rect.y0 && y < fp.rect.y1).then(|| &fp.cov[(y - fp.rect.y0) as usize * fp.rect.width() as usize..]);
            let lo = dest.x0.max(fp.rect.x0);
            let hi = dest.x1.min(fp.rect.x1);
            for qx in 0..side {
                let x = cx + qx as i32 - r;
                if x < dest.x0 || x >= dest.x1 {
                    continue;
                }
                let q = qx * n;
                let xx = (x - wr.x0) as usize * n;
                let px = &mut wr_row[xx..xx + n];
                let k = if x >= lo && x < hi { cov_row.map_or(0.0, |cov| (cov[(x - fp.rect.x0) as usize] * strength).clamp(0.0, 1.0)) } else { 0.0 };
                if k > 0.0 {
                    match alpha {
                        Some(a) => {
                            let ca = cr[q + a];
                            let m = n.min(buf.len());
                            buf[..m].copy_from_slice(&cr[q..q + m]);
                            let src = &mut buf[..m];
                            if ca > 1e-6 {
                                for (c, v) in src.iter_mut().enumerate() {
                                    if c != a {
                                        *v /= ca;
                                    }
                                }
                            }
                            mix_premultiplied(px, src, a, k);
                        }
                        None => {
                            for c in 0..n {
                                px[c] += (cr[q + c] - px[c]) * k;
                            }
                        }
                    }
                }
                let pa = alpha.map_or(1.0, |a| px[a]);
                for c in 0..n {
                    let v = if alpha.is_some_and(|a| a != c) { px[c] * pa } else { px[c] };
                    cr[q + c] = cr[q + c] * keep + v * (1.0 - keep);
                }
            }
        });
    }
}

/// One row of V1 RGBA smudge, rendered with the runtime SIMD width (`S::F32_LANES` pixels per
/// iteration); the few pixels outside the coverage row stay on the scalar path.
#[cfg(test)]
struct SmudgeRow<'a> {
    wr_row: &'a mut [f32],
    cr: &'a mut [f32],
    cov_row: Option<&'a [f32]>,
    cx: i32,
    r: i32,
    dest_x0: i32,
    dest_x1: i32,
    wr_x0: i32,
    fp_x0: i32,
    fp_x1: i32,
    strength: f32,
    keep: f32,
    ik: f32,
}

/// One RGBA pixel of V1 smudge with the plain alpha (index 3) path, expression order preserved.
#[inline(always)]
fn smudge_rgba_pixel(px: &mut [f32; 4], cr: &mut [f32; 4], cov: f32, strength: f32, keep: f32, ik: f32) {
    let k = (cov * strength).clamp(0.0, 1.0);
    let pa;
    if k > 0.0 {
        let ca = cr[3];
        let mut src = [cr[0], cr[1], cr[2], ca];
        if ca > 1e-6 {
            src[0] /= ca;
            src[1] /= ca;
            src[2] /= ca;
        }
        let da = px[3];
        let oa = da + (ca - da) * k;
        for c in 0..3 {
            px[c] = if oa > 1e-6 { (px[c] * da + (src[c] * ca - px[c] * da) * k) / oa } else { px[c] + (src[c] - px[c]) * k };
        }
        px[3] = oa;
        pa = oa;
    } else {
        pa = px[3];
    }
    for c in 0..3 {
        cr[c] = cr[c] * keep + px[c] * pa * ik;
    }
    cr[3] = cr[3] * keep + pa * ik;
}

#[cfg(test)]
impl pulp::WithSimd for SmudgeRow<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        use crate::mix_simd::{lane_perm, load_lanes, load_planes, store_planes};
        let lanes = S::F32_LANES;
        let perm = lane_perm(simd);
        let x_lo = self.dest_x0.max(self.cx - self.r);
        let x_hi = self.dest_x1.min(self.cx + self.r + 1);
        if x_lo >= x_hi {
            return;
        }
        let x_base = self.cx - self.r;
        let mut x = x_lo;
        let mut q = ((x_lo - x_base) * 4) as usize;
        let mut xx = ((x_lo - self.wr_x0) * 4) as usize;
        let Some(cov_row) = self.cov_row else {
            while x < x_hi {
                let px: &mut [f32; 4] = (&mut self.wr_row[xx..xx + 4]).try_into().unwrap();
                let cr: &mut [f32; 4] = (&mut self.cr[q..q + 4]).try_into().unwrap();
                smudge_rgba_pixel(px, cr, 0.0, self.strength, self.keep, self.ik);
                x += 1;
                q += 4;
                xx += 4;
            }
            return;
        };
        let raw_c0 = x_lo.max(self.dest_x0.max(self.fp_x0));
        let raw_c1 = x_hi.min(self.dest_x1.min(self.fp_x1));
        let (c0, c1) = if raw_c0 < raw_c1 { (raw_c0, raw_c1) } else { (x_hi, x_hi) };
        // Scalar prefix where there is no coverage row (k = 0: carry feedback only).
        while x < c0 {
            let px: &mut [f32; 4] = (&mut self.wr_row[xx..xx + 4]).try_into().unwrap();
            let cr: &mut [f32; 4] = (&mut self.cr[q..q + 4]).try_into().unwrap();
            smudge_rgba_pixel(px, cr, 0.0, self.strength, self.keep, self.ik);
            x += 1;
            q += 4;
            xx += 4;
        }
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let eps = simd.splat_f32s(1e-6);
        let s_strength = simd.splat_f32s(self.strength);
        let s_keep = simd.splat_f32s(self.keep);
        let s_ik = simd.splat_f32s(self.ik);
        let mut cov_off = (x - self.fp_x0) as usize;
        macro_rules! simd_block {
            ($xx:expr, $q:expr, $co:expr) => {{
                let xx = $xx;
                let q = $q;
                let cov_v = load_lanes::<S>(&cov_row[$co..], &perm);
                let px = load_planes(simd, &self.wr_row[xx..]);
                let cr = load_planes(simd, &self.cr[q..]);
                let k = simd.min_f32s(simd.max_f32s(simd.mul_f32s(cov_v, s_strength), zero), one);
                let active = simd.greater_than_f32s(k, zero);
                let ca = cr[3];
                let ca_ok = simd.greater_than_f32s(ca, eps);
                let ca_safe = simd.select_f32s(ca_ok, ca, one);
                let src_r = simd.select_f32s(ca_ok, simd.div_f32s(cr[0], ca_safe), cr[0]);
                let src_g = simd.select_f32s(ca_ok, simd.div_f32s(cr[1], ca_safe), cr[1]);
                let src_b = simd.select_f32s(ca_ok, simd.div_f32s(cr[2], ca_safe), cr[2]);
                let da = px[3];
                let oa = simd.add_f32s(da, simd.mul_f32s(simd.sub_f32s(ca, da), k));
                let oa_ok = simd.greater_than_f32s(oa, eps);
                let oa_safe = simd.select_f32s(oa_ok, oa, one);
                macro_rules! mix {
                    ($d:expr, $s:expr) => {{
                        let ssa = simd.mul_f32s($s, ca);
                        let dda = simd.mul_f32s($d, da);
                        let prem = simd.div_f32s(simd.add_f32s(dda, simd.mul_f32s(simd.sub_f32s(ssa, dda), k)), oa_safe);
                        let straight = simd.add_f32s($d, simd.mul_f32s(simd.sub_f32s($s, $d), k));
                        simd.select_f32s(oa_ok, prem, straight)
                    }};
                }
                let nr = simd.select_f32s(active, mix!(px[0], src_r), px[0]);
                let ng = simd.select_f32s(active, mix!(px[1], src_g), px[1]);
                let nb = simd.select_f32s(active, mix!(px[2], src_b), px[2]);
                let na = simd.select_f32s(active, oa, px[3]);
                store_planes(simd, &mut self.wr_row[xx..], [nr, ng, nb, na]);
                let crr = simd.add_f32s(simd.mul_f32s(cr[0], s_keep), simd.mul_f32s(simd.mul_f32s(nr, na), s_ik));
                let crg = simd.add_f32s(simd.mul_f32s(cr[1], s_keep), simd.mul_f32s(simd.mul_f32s(ng, na), s_ik));
                let crb = simd.add_f32s(simd.mul_f32s(cr[2], s_keep), simd.mul_f32s(simd.mul_f32s(nb, na), s_ik));
                let cra = simd.add_f32s(simd.mul_f32s(cr[3], s_keep), simd.mul_f32s(na, s_ik));
                store_planes(simd, &mut self.cr[q..], [crr, crg, crb, cra]);
            }};
        }
        while x + 2 * lanes as i32 <= c1 {
            simd_block!(xx, q, cov_off);
            let step = lanes * 4;
            simd_block!(xx + step, q + step, cov_off + lanes);
            x += 2 * lanes as i32;
            q += 2 * step;
            xx += 2 * step;
            cov_off += 2 * lanes;
        }
        if x + lanes as i32 <= c1 {
            simd_block!(xx, q, cov_off);
            x += lanes as i32;
            q += lanes * 4;
            xx += lanes * 4;
            cov_off += lanes;
        }
        while x < c1 {
            let cov = cov_row[cov_off];
            let px: &mut [f32; 4] = (&mut self.wr_row[xx..xx + 4]).try_into().unwrap();
            let cr: &mut [f32; 4] = (&mut self.cr[q..q + 4]).try_into().unwrap();
            smudge_rgba_pixel(px, cr, cov, self.strength, self.keep, self.ik);
            x += 1;
            q += 4;
            xx += 4;
            cov_off += 1;
        }
        while x < x_hi {
            let px: &mut [f32; 4] = (&mut self.wr_row[xx..xx + 4]).try_into().unwrap();
            let cr: &mut [f32; 4] = (&mut self.cr[q..q + 4]).try_into().unwrap();
            smudge_rgba_pixel(px, cr, 0.0, self.strength, self.keep, self.ik);
            x += 1;
            q += 4;
            xx += 4;
        }
    }
}

/// Planar-row variant of [`SmudgeRow`]: the carried colour is stored per row as four channel
/// planes in SIMD lane order, matching `load_planes` lane-for-lane.
struct SmudgeRowPlanar<'a> {
    wr_row: &'a mut [f32],
    cr_row: &'a mut [f32],
    side: usize,
    cov_row: Option<&'a [f32]>,
    cx: i32,
    r: i32,
    dest_x0: i32,
    dest_x1: i32,
    wr_x0: i32,
    fp_x0: i32,
    fp_x1: i32,
    strength: f32,
    keep: f32,
    ik: f32,
    inv: [usize; 16],
}

impl pulp::WithSimd for SmudgeRowPlanar<'_> {
    type Output = ();

    #[inline(always)]
    fn with_simd<S: pulp::Simd>(self, simd: S) {
        use crate::mix_simd::{load_lanes, load_plane_reg, load_planes, store_plane_reg, store_planes};
        let lanes = S::F32_LANES;
        let side = self.side;
        let perm = crate::mix_simd::lane_perm(simd);
        let inv = self.inv;
        let (cr0, rest) = self.cr_row.split_at_mut(side);
        let (cr1, rest) = rest.split_at_mut(side);
        let (cr2, cr3) = rest.split_at_mut(side);
        let x_lo = self.dest_x0.max(self.cx - self.r);
        let x_hi = self.dest_x1.min(self.cx + self.r + 1);
        if x_lo >= x_hi {
            return;
        }
        let x_base = self.cx - self.r;
        macro_rules! scalar_at {
            ($x:expr, $cov:expr) => {{
                let x = $x;
                let qx = (x - x_base) as usize;
                let slot = (qx / lanes) * lanes + inv[qx % lanes];
                let xx = (x - self.wr_x0) as usize * 4;
                let mut cbuf = [cr0[slot], cr1[slot], cr2[slot], cr3[slot]];
                let px: &mut [f32; 4] = (&mut self.wr_row[xx..xx + 4]).try_into().unwrap();
                smudge_rgba_pixel(px, &mut cbuf, $cov, self.strength, self.keep, self.ik);
                cr0[slot] = cbuf[0];
                cr1[slot] = cbuf[1];
                cr2[slot] = cbuf[2];
                cr3[slot] = cbuf[3];
            }};
        }
        let Some(cov_row) = self.cov_row else {
            for x in x_lo..x_hi {
                scalar_at!(x, 0.0);
            }
            return;
        };
        let raw_c0 = x_lo.max(self.dest_x0.max(self.fp_x0));
        let raw_c1 = x_hi.min(self.dest_x1.min(self.fp_x1));
        let (c0, c1) = if raw_c0 < raw_c1 { (raw_c0, raw_c1) } else { (x_hi, x_hi) };
        for x in x_lo..c0 {
            scalar_at!(x, 0.0);
        }
        let zero = simd.splat_f32s(0.0);
        let one = simd.splat_f32s(1.0);
        let eps = simd.splat_f32s(1e-6);
        let s_strength = simd.splat_f32s(self.strength);
        let s_keep = simd.splat_f32s(self.keep);
        let s_ik = simd.splat_f32s(self.ik);
        let mut x = c0;
        while x < c1 {
            let qx = (x - x_base) as usize;
            let rem = qx % lanes;
            if rem != 0 {
                let adv = ((lanes - rem) as i32).min(c1 - x);
                for i in 0..adv {
                    let xi = x + i;
                    scalar_at!(xi, cov_row[(xi - self.fp_x0) as usize]);
                }
                x += adv;
                continue;
            }
            if x + lanes as i32 > c1 {
                break;
            }
            let xx = (x - self.wr_x0) as usize * 4;
            let cov_off = (x - self.fp_x0) as usize;
            let cov_v = load_lanes::<S>(&cov_row[cov_off..], &perm);
            let px = load_planes(simd, &self.wr_row[xx..]);
            let cr = [
                load_plane_reg::<S>(&cr0[qx..qx + lanes]),
                load_plane_reg::<S>(&cr1[qx..qx + lanes]),
                load_plane_reg::<S>(&cr2[qx..qx + lanes]),
                load_plane_reg::<S>(&cr3[qx..qx + lanes]),
            ];
            let k = simd.min_f32s(simd.max_f32s(simd.mul_f32s(cov_v, s_strength), zero), one);
            let active = simd.greater_than_f32s(k, zero);
            let ca = cr[3];
            let ca_ok = simd.greater_than_f32s(ca, eps);
            let ca_safe = simd.select_f32s(ca_ok, ca, one);
            let src_r = simd.select_f32s(ca_ok, simd.div_f32s(cr[0], ca_safe), cr[0]);
            let src_g = simd.select_f32s(ca_ok, simd.div_f32s(cr[1], ca_safe), cr[1]);
            let src_b = simd.select_f32s(ca_ok, simd.div_f32s(cr[2], ca_safe), cr[2]);
            let da = px[3];
            let oa = simd.add_f32s(da, simd.mul_f32s(simd.sub_f32s(ca, da), k));
            let oa_ok = simd.greater_than_f32s(oa, eps);
            let oa_safe = simd.select_f32s(oa_ok, oa, one);
            macro_rules! mix {
                ($d:expr, $s:expr) => {{
                    let ssa = simd.mul_f32s($s, ca);
                    let dda = simd.mul_f32s($d, da);
                    let prem = simd.div_f32s(simd.add_f32s(dda, simd.mul_f32s(simd.sub_f32s(ssa, dda), k)), oa_safe);
                    let straight = simd.add_f32s($d, simd.mul_f32s(simd.sub_f32s($s, $d), k));
                    simd.select_f32s(oa_ok, prem, straight)
                }};
            }
            let nr = simd.select_f32s(active, mix!(px[0], src_r), px[0]);
            let ng = simd.select_f32s(active, mix!(px[1], src_g), px[1]);
            let nb = simd.select_f32s(active, mix!(px[2], src_b), px[2]);
            let na = simd.select_f32s(active, oa, px[3]);
            store_planes(simd, &mut self.wr_row[xx..], [nr, ng, nb, na]);
            let crr = simd.add_f32s(simd.mul_f32s(cr[0], s_keep), simd.mul_f32s(simd.mul_f32s(nr, na), s_ik));
            let crg = simd.add_f32s(simd.mul_f32s(cr[1], s_keep), simd.mul_f32s(simd.mul_f32s(ng, na), s_ik));
            let crb = simd.add_f32s(simd.mul_f32s(cr[2], s_keep), simd.mul_f32s(simd.mul_f32s(nb, na), s_ik));
            let cra = simd.add_f32s(simd.mul_f32s(cr[3], s_keep), simd.mul_f32s(na, s_ik));
            store_plane_reg::<S>(&mut cr0[qx..qx + lanes], crr);
            store_plane_reg::<S>(&mut cr1[qx..qx + lanes], crg);
            store_plane_reg::<S>(&mut cr2[qx..qx + lanes], crb);
            store_plane_reg::<S>(&mut cr3[qx..qx + lanes], cra);
            x += lanes as i32;
        }
        for xi in x..c1 {
            scalar_at!(xi, cov_row[(xi - self.fp_x0) as usize]);
        }
        for xi in c1..x_hi {
            scalar_at!(xi, 0.0);
        }
    }
}

/// Premultiply a straight pixel in place (no-op without alpha).
fn premultiply(px: &mut [f32], alpha: Option<usize>) {
    let Some(pa) = alpha.and_then(|a| px.get(a).copied()) else { return };
    for (c, v) in px.iter_mut().enumerate() {
        if Some(c) != alpha {
            *v *= pa;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BrushSettings, StrokePoint};
    use photocraft_geom::Point;

    fn stroke(points: &[(f64, f64)], size: f32, hardness: f32) -> Stroke {
        Stroke {
            brush: BrushSettings { size, hardness, spacing: 0.25, pressure_size: false, ..Default::default() },
            points: points.iter().map(|&(x, y)| StrokePoint::new(x, y, 1.0)).collect(),
        }
    }

    #[test]
    fn coverage_matches_apply_stroke_bounds() {
        let st = stroke(&[(10.0, 10.0), (40.0, 12.0)], 8.0, 1.0);
        let (r, cov) = stroke_coverage(&st);
        assert!(r.contains(10, 10) && r.contains(40, 12));
        let w = r.width() as usize;
        assert!((cov[(10 - r.y0) as usize * w + (25 - r.x0) as usize] - 1.0).abs() < 1e-6);
        assert!(cov.iter().all(|c| (0.0..=1.0).contains(c)));
    }

    #[test]
    fn coverage_composite_copies_exactly_at_full_hardness() {
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F, PixelFormat::CMYKA8, PixelFormat::GRAYA8] {
            let mut s = Surface::new(fmt);
            s.fill_rect(
                Rect::new(0, 0, 64, 64),
                &vec![0.2; fmt.channels()].iter().enumerate().map(|(i, v)| if i + 1 == fmt.channels() { 1.0 } else { *v }).collect::<Vec<_>>(),
            );
            let st = stroke(&[(20.0, 20.0)], 10.0, 1.0);
            let (r, cov) = stroke_coverage(&st);
            let mut paint = Region::new(r, fmt.channels());
            let n = fmt.channels();
            paint.data.iter_mut().enumerate().for_each(|(i, v)| *v = if fmt.alpha && i % n == n - 1 { 1.0 } else { 0.8 });
            apply_coverage(&mut s, r, &cov, 1.0, None, false, &paint, BlendMode::Normal);
            let p = s.pixel(20, 20);
            assert!(p[..n - 1].iter().all(|v| (v - 0.8).abs() < 1e-2) && p[n - 1] == 1.0, "{fmt:?} {p:?}");
            assert!((s.pixel(40, 40)[0] - 0.2).abs() < 1e-2);
        }
    }

    #[test]
    fn dab_stroke_runs_sequentially_and_respects_selection() {
        let mut s = Surface::new(PixelFormat::GRAY8);
        let mut sel = Surface::new(PixelFormat::GRAY8);
        sel.fill_rect(Rect::new(0, 0, 30, 100), &[1.0]);
        let st = stroke(&[(10.0, 10.0), (50.0, 10.0)], 6.0, 1.0);
        let mut seen = Vec::new();
        apply_dab_stroke(&mut s, &st, Some(&sel), false, 2, |work, fp| {
            seen.push(fp.index);
            for y in fp.rect.y0..fp.rect.y1 {
                for x in fp.rect.x0..fp.rect.x1 {
                    if fp.at(x, y) > 0.5 {
                        work.px_mut(x, y)[0] += 0.1;
                    }
                }
            }
        });
        assert!(seen.windows(2).all(|w| w[1] == w[0] + 1));
        assert!(s.pixel(20, 10)[0] > 0.1, "dabs accumulate");
        assert_eq!(s.pixel(40, 10)[0], 0.0, "outside the selection untouched");
    }

    #[test]
    fn smudge_drags_colour_along_the_stroke() {
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F] {
            let mut s = Surface::new(fmt);
            s.fill_rect(Rect::new(0, 0, 100, 40), &[1.0, 1.0, 1.0, 1.0]);
            s.fill_rect(Rect::new(0, 0, 30, 40), &[1.0, 0.0, 0.0, 1.0]);
            let st = stroke(&[(20.0, 20.0), (70.0, 20.0)], 12.0, 1.0);
            let mut sm = Smudge::new(0.8, None, 12.0);
            apply_dab_stroke(&mut s, &st, None, false, 0, |w, fp| sm.dab(w, fp));
            // Red dragged to the right of the edge, fading with distance.
            let g = |x| s.pixel(x, 20)[1];
            assert!(g(35) < 0.5, "{fmt:?} {}", g(35));
            assert!(g(35) < g(60), "{fmt:?}");
            assert_eq!(s.pixel(35, 35)[1], 1.0, "off-stroke untouched");
            // Finger painting starts with the given colour.
            let mut s2 = Surface::new(fmt);
            s2.fill_rect(Rect::new(0, 0, 100, 40), &[1.0, 1.0, 1.0, 1.0]);
            let mut fg = Smudge::new(0.8, Some(vec![0.0, 0.0, 1.0, 1.0]), 12.0);
            apply_dab_stroke(&mut s2, &st, None, false, 0, |w, fp| fg.dab(w, fp));
            assert!(s2.pixel(22, 20)[0] < 0.5);
        }
    }

    #[test]
    fn smudge_into_transparency_leaves_no_dark_fringe() {
        // #207: straight mixing dragged the black of transparent pixels into the colour.
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F] {
            let mut s = Surface::new(fmt);
            s.fill_rect(Rect::new(0, 0, 30, 40), &[1.0, 0.8, 0.0, 1.0]);
            let st = stroke(&[(20.0, 20.0), (70.0, 20.0)], 12.0, 0.5);
            let mut sm = Smudge::new(0.8, None, 12.0).with_alpha(Some(3));
            apply_dab_stroke(&mut s, &st, None, false, 0, |w, fp| sm.dab(w, fp));
            let mut smudged = 0;
            for x in 30..80 {
                for y in 14..27 {
                    let p = s.rgba(x, y);
                    if p[3] > 0.02 {
                        smudged += 1;
                        assert!(p[0] > 0.97 && (p[1] - 0.8).abs() < 0.03, "{fmt:?} ({x},{y}): {p:?} darkened");
                    }
                }
            }
            assert!(smudged > 50, "{fmt:?}: colour was dragged into the transparent area");
            // And at partial opacity the mix back is premultiplied too.
            let mut s = Surface::new(fmt);
            s.fill_rect(Rect::new(0, 0, 30, 40), &[1.0, 0.8, 0.0, 1.0]);
            let mut st = st.clone();
            st.brush.opacity = 0.5;
            let mut sm = Smudge::new(0.8, None, 12.0).with_alpha(Some(3));
            apply_dab_stroke(&mut s, &st, None, false, 0, |w, fp| sm.dab(w, fp));
            let p = s.rgba(34, 20);
            assert!(p[3] > 0.02 && p[0] > 0.97, "{fmt:?}: {p:?}");
        }
    }

    #[test]
    fn premultiplied_mix_ignores_colour_of_transparent_pixels() {
        let mut d = [0.0, 0.0, 0.0, 0.0];
        mix_premultiplied(&mut d, &[1.0, 0.5, 0.0, 1.0], 3, 0.25);
        assert_eq!(d, [1.0, 0.5, 0.0, 0.25]);
        let mut d = [0.2, 0.2, 0.2, 1.0];
        mix_premultiplied(&mut d, &[0.0, 0.0, 0.0, 0.0], 3, 1.0);
        assert_eq!(d[3], 0.0);
        // Out-of-range alpha index: untouched, no panic.
        let mut d = [0.5, 0.5];
        mix_premultiplied(&mut d, &[1.0, 1.0], 7, 0.5);
        assert_eq!(d, [0.5, 0.5]);
    }

    #[test]
    fn footprint_stays_inside_the_tips_reach() {
        let radius = 10.5f32;
        for hardness in [1.0, 0.5, 0.0] {
            let dab = Dab::round(Point::new(32.0, 32.0), radius, 1.0);
            let fp = footprint(&dab, 0, hardness);
            let mut painted = 0usize;
            let mut farthest = 0.0f64;
            for y in fp.rect.y0..fp.rect.y1 {
                for x in fp.rect.x0..fp.rect.x1 {
                    let dist = ((x as f64 + 0.5 - dab.center.x).powi(2) + (y as f64 + 0.5 - dab.center.y).powi(2)).sqrt();
                    if fp.at(x, y) <= 0.0 {
                        continue;
                    }
                    painted += 1;
                    farthest = farthest.max(dist);
                    let reach = f64::from(crate::tip_reach(radius, hardness));
                    assert!(
                        dist < reach.max(radius as f64) + 0.5,
                        "hardness {hardness}: pixel ({x}, {y}) at {dist} px from \
                         the centre is painted past the Full Size ring of \
                         {radius} px"
                    );
                }
            }
            assert!(painted > 0, "hardness {hardness}: nothing painted");
            if hardness == 1.0 {
                assert!(
                    farthest > radius as f64,
                    "a hard tip painted only {farthest} px out, so the Full \
                     Size ring at {radius} px is never reached"
                );
            }
        }
    }

    #[test]
    fn smudge_row_simd_matches_scalar_pixels() {
        let mut seed = 0x1234_5678u32;
        let mut rnd = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / 16_777_216.0
        };
        for &(strength, keep, low_alpha) in &[(2.5f32, 0.3f32, false), (0.0, 1.0, false), (1.0, 0.0, true), (0.7, 0.5, true)] {
            let r = 6i32;
            let cx = 20i32;
            let wr_x0 = 10i32;
            let width = 20usize;
            let dest_x0 = 14i32;
            let dest_x1 = 27i32;
            let fp_x0 = 14i32;
            let fp_x1 = 27i32;
            let ik = 1.0 - keep;
            let mut wr = vec![0.0f32; width * 4];
            for (i, v) in wr.iter_mut().enumerate() {
                *v = if i % 4 == 3 { 0.2 + rnd() * 0.8 } else { rnd() };
            }
            let mut cr = vec![0.0f32; (2 * r as usize + 1) * 4];
            for (i, v) in cr.iter_mut().enumerate() {
                *v = if i % 4 == 3 { if low_alpha && i % 8 == 3 { 0.0 } else { 0.2 + rnd() * 0.8 } } else { rnd() };
            }
            let cov: Vec<f32> = (0..(fp_x1 - fp_x0)).map(|_| rnd()).collect();
            let mut scalar_wr = wr.clone();
            let mut scalar_cr = cr.clone();
            let mut simd_wr = wr.clone();
            let mut simd_cr = cr.clone();
            for x in dest_x0..dest_x1 {
                let xx = ((x - wr_x0) * 4) as usize;
                let q = ((x - (cx - r)) * 4) as usize;
                let px: &mut [f32; 4] = (&mut scalar_wr[xx..xx + 4]).try_into().unwrap();
                let c: &mut [f32; 4] = (&mut scalar_cr[q..q + 4]).try_into().unwrap();
                smudge_rgba_pixel(px, c, cov[(x - fp_x0) as usize], strength, keep, ik);
            }
            pulp::Arch::new().dispatch(SmudgeRow {
                wr_row: &mut simd_wr,
                cr: &mut simd_cr,
                cov_row: Some(&cov),
                cx,
                r,
                dest_x0,
                dest_x1,
                wr_x0,
                fp_x0,
                fp_x1,
                strength,
                keep,
                ik,
            });
            for x in dest_x0..dest_x1 {
                let xx = ((x - wr_x0) * 4) as usize;
                let q = ((x - (cx - r)) * 4) as usize;
                let k = (cov[(x - fp_x0) as usize] * strength).clamp(0.0, 1.0);
                let _ = k;
                assert_eq!(&scalar_wr[xx..xx + 4], &simd_wr[xx..xx + 4], "wr x={x} strength={strength} keep={keep}");
                assert_eq!(&scalar_cr[q..q + 4], &simd_cr[q..q + 4], "cr x={x} strength={strength} keep={keep}");
            }
        }
    }
}
