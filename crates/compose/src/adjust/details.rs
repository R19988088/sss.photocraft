//! C3's 细节 (`details`) adjustment.
//!
//! Port of C3's `webApplyDetails` / `webSampleBlurredRGB` / `c2BlurFieldKernel`
//! (`Sources/Shaders/C2AdjustmentShaders.metal`): micro sharpening (chroma only), local contrast
//! at two canvas-derived radii, dehaze and a centre-weighted clarity term.
//!
//! The 17-tap blur is a nearest-neighbour kernel whose weights sum to 1.2 (not 1.0) — that is
//! C3's actual formula and is replicated verbatim. Taps clamp to the document canvas, never to a
//! tile, so the result is independent of how a render is split into tiles or bands.

use crate::{Buffer, Rect};

const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
const EPS: f32 = 1e-6;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub sharpness: f32,
    pub clarity: f32,
    pub dehaze: f32,
    pub structure: f32,
    pub center: f32,
}

impl Params {
    /// C3's `defaultPayload(for: .details)`: clarity 15, structure 10.
    pub fn defaults() -> Self {
        Self { sharpness: 0.0, clarity: 15.0, dehaze: 0.0, structure: 10.0, center: 0.0 }
    }

    /// True when the adjustment changes nothing.
    pub fn is_identity(&self) -> bool {
        [self.sharpness, self.clarity, self.dehaze, self.structure, self.center].iter().all(|v| v.abs() <= EPS)
    }

    pub fn needs_micro(&self) -> bool {
        self.sharpness.abs() > EPS
    }

    pub fn needs_clarity(&self) -> bool {
        self.clarity.abs() > EPS || self.dehaze.abs() > EPS || self.center.abs() > EPS
    }

    pub fn needs_structure(&self) -> bool {
        self.structure.abs() > EPS || self.dehaze.abs() > EPS
    }
}

/// Blur radii (`clarity`, `structure`) derived from the shorter side of the document canvas.
pub fn radii(canvas: Rect) -> (i32, i32) {
    let side = canvas.width().max(1).min(canvas.height().max(1)) as f32;
    let clarity = (side / 512.0).round().max(1.0) as i32;
    let structure = (side / 160.0).round().max((clarity + 2) as f32) as i32;
    (clarity, structure)
}

/// Radius of the outer ring of the 17-tap kernel for `radius`.
pub fn far_radius(radius: i32) -> i32 {
    ((radius.max(1) as f32) * 1.5).round().max(1.0) as i32
}

/// Largest reach (in pixels) any active blur of `params` needs around the output pixel.
pub fn reach(params: &Params, canvas: Rect) -> i32 {
    let (clarity, structure) = radii(canvas);
    let mut r = 1;
    if params.needs_micro() {
        r = r.max(far_radius(1));
    }
    if params.needs_clarity() {
        r = r.max(far_radius(clarity));
    }
    if params.needs_structure() {
        r = r.max(far_radius(structure));
    }
    r
}

#[inline]
fn luma(c: [f32; 3]) -> f32 {
    c[0] * LUMA[0] + c[1] * LUMA[1] + c[2] * LUMA[2]
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn sample(px: &[[f32; 4]], rect: Rect, x: i32, y: i32) -> [f32; 3] {
    let cx = x.clamp(rect.x0, rect.x1 - 1);
    let cy = y.clamp(rect.y0, rect.y1 - 1);
    let p = px[(cy - rect.y0) as usize * rect.width() as usize + (cx - rect.x0) as usize];
    if p[3] <= EPS { [0.0; 3] } else { [p[0], p[1], p[2]] }
}

/// The 17-tap nearest-neighbour blur of C3's `webSampleBlurredRGB` at pixel `(x, y)`.
pub fn blur_at(px: &[[f32; 4]], rect: Rect, x: i32, y: i32, radius: i32) -> [f32; 3] {
    let near = radius.max(1);
    let far = far_radius(radius);
    let at = |dx: i32, dy: i32| sample(px, rect, x + dx, y + dy);
    let mut s = [0.0f32; 3];
    let mut add = |c: [f32; 3], w: f32| {
        s[0] += c[0] * w;
        s[1] += c[1] * w;
        s[2] += c[2] * w;
    };
    add(at(0, 0), 0.2);
    for (dx, dy) in [(near, 0), (-near, 0), (0, near), (0, -near)] {
        add(at(dx, dy), 0.1);
    }
    for (dx, dy) in [(near, near), (near, -near), (-near, near), (-near, -near)] {
        add(at(dx, dy), 0.065);
    }
    for (dx, dy) in [(far, 0), (-far, 0), (0, far), (0, -far)] {
        add(at(dx, dy), 0.055);
    }
    for (dx, dy) in [(far, far), (far, -far), (-far, far), (-far, -far)] {
        add(at(dx, dy), 0.03);
    }
    s
}

/// Blurred neighbours of one output pixel; `None` means that blur is not needed (its detail is 0).
#[derive(Clone, Copy, Debug, Default)]
pub struct BlurSample {
    pub micro: Option<[f32; 3]>,
    pub clarity: Option<[f32; 3]>,
    pub structure: Option<[f32; 3]>,
}

/// The pointwise combination of C3's `webApplyDetails` (everything except the three blurs).
pub fn combine(base: [f32; 3], blurs: &BlurSample, p: &Params, canvas: Rect, x: i32, y: i32) -> [f32; 3] {
    let sharpness = p.sharpness.clamp(-100.0, 100.0) / 100.0;
    let clarity = p.clarity.clamp(-100.0, 100.0) / 100.0;
    let dehaze = p.dehaze.clamp(-100.0, 100.0) / 100.0;
    let structure = p.structure.clamp(-100.0, 100.0) / 100.0;
    let center_amount = p.center.clamp(-100.0, 100.0) / 100.0;

    let base_luma = luma(base);
    let clarity_detail = match blurs.clarity {
        Some(b) => base_luma - luma(b),
        None => 0.0,
    };
    let structure_detail = match blurs.structure {
        Some(b) => base_luma - luma(b),
        None => 0.0,
    };

    let mut sharp_color_detail = match blurs.micro {
        Some(b) => [base[0] - b[0], base[1] - b[1], base[2] - b[2]],
        None => [0.0; 3],
    };
    let sharp_luma_delta = luma(sharp_color_detail);
    for c in &mut sharp_color_detail {
        *c -= sharp_luma_delta;
    }

    let w = canvas.width().max(1) as f32;
    let h = canvas.height().max(1) as f32;
    let center = [w * 0.5, h * 0.5];
    let abs_pos = [(x - canvas.x0) as f32 + 0.5, (y - canvas.y0) as f32 + 0.5];
    let dist = ((abs_pos[0] - center[0]).powi(2) + (abs_pos[1] - center[1]).powi(2)).sqrt();
    let max_dist = (center[0] * center[0] + center[1] * center[1]).sqrt().max(1.0);
    let center_dist = dist / max_dist;
    let center_mask = 1.0 - smoothstep(0.18, 1.0, center_dist);
    let center_strength = center_amount * (2.0 * center_mask - 1.0) * 0.9;
    let center_detail = clarity_detail * center_strength;

    let dehaze_lift = dehaze * (0.6 - base_luma) * 0.22;
    let luma_delta = clarity_detail * (clarity * 0.7 + dehaze * 0.18) + structure_detail * (structure * 0.95 + dehaze * 0.24);
    let target_luma = (base_luma + luma_delta + center_detail + dehaze_lift).clamp(0.0, 1.0);
    let luma_ratio = target_luma / (base_luma + 1e-4).max(1e-4);
    let color_contrast = 1.0 + dehaze * 0.08 + clarity * 0.04;

    let mut adjusted = [
        base[0] + sharp_color_detail[0] * (sharpness * 0.55),
        base[1] + sharp_color_detail[1] * (sharpness * 0.55),
        base[2] + sharp_color_detail[2] * (sharpness * 0.55),
    ];
    for c in &mut adjusted {
        *c = ((*c - base_luma) * color_contrast + base_luma) * luma_ratio;
        *c = c.clamp(0.0, 1.0);
    }
    adjusted
}

fn blurs_for(px: &[[f32; 4]], rect: Rect, x: i32, y: i32, p: &Params, canvas: Rect) -> BlurSample {
    let (clarity_r, structure_r) = radii(canvas);
    let micro = p.needs_micro().then(|| blur_at(px, rect, x, y, 1));
    let clarity = if p.needs_clarity() {
        if clarity_r == 1 {
            micro.or_else(|| Some(blur_at(px, rect, x, y, 1)))
        } else {
            Some(blur_at(px, rect, x, y, clarity_r))
        }
    } else {
        None
    };
    let structure = p.needs_structure().then(|| blur_at(px, rect, x, y, structure_r));
    BlurSample { micro, clarity, structure }
}

/// Single-buffer path (whole canvas in `buf`, or a destructive adjustment): `canvas` names the
/// document canvas used for radii and the centre term. Neighbour taps clamp to `buf.rect`.
pub fn apply_in_canvas(buf: &mut Buffer, p: &Params, canvas: Rect) {
    if p.is_identity() {
        return;
    }
    let src = buf.px.clone();
    let w = buf.rect.width().max(1) as usize;
    for (i, px) in buf.px.iter_mut().enumerate() {
        if px[3] <= 0.0 {
            continue;
        }
        let x = buf.rect.x0 + (i % w) as i32;
        let y = buf.rect.y0 + (i / w) as i32;
        let base = [px[0], px[1], px[2]];
        let blurs = blurs_for(&src, buf.rect, x, y, p, canvas);
        let o = combine(base, &blurs, p, canvas, x, y);
        px[..3].copy_from_slice(&o);
    }
}

/// Whole-buffer entry: the buffer is the document canvas.
pub fn apply(buf: &mut Buffer, p: &Params) {
    let canvas = buf.rect;
    apply_in_canvas(buf, p, canvas);
}

/// Precomputed blurs over `rect` for one details adjustment layer, shared by all tiles.
#[derive(Clone, Debug)]
pub struct Field {
    pub rect: Rect,
    pub canvas: Rect,
    pub params: Params,
    micro: Option<Vec<[f32; 3]>>,
    clarity: Option<Vec<[f32; 3]>>,
    structure: Option<Vec<[f32; 3]>>,
}

/// Builds the blurs covering `out_rect`. `source` must hold everything within `reach` around
/// `out_rect` (clamped to the canvas), so taps inside it equal canvas-clamped taps.
pub fn build_field(source: &Buffer, out_rect: Rect, p: &Params, canvas: Rect) -> Field {
    let w = out_rect.width() as usize;
    let len = w * out_rect.height() as usize;
    let mut micro = p.needs_micro().then(|| vec![[0.0f32; 3]; len]);
    let mut clarity = p.needs_clarity().then(|| vec![[0.0f32; 3]; len]);
    let mut structure = p.needs_structure().then(|| vec![[0.0f32; 3]; len]);
    let (clarity_r, structure_r) = radii(canvas);
    for y in out_rect.y0..out_rect.y1 {
        for x in out_rect.x0..out_rect.x1 {
            let i = (y - out_rect.y0) as usize * w + (x - out_rect.x0) as usize;
            if let Some(m) = micro.as_mut() {
                m[i] = blur_at(&source.px, source.rect, x, y, 1);
            }
            if let Some(c) = clarity.as_mut() {
                c[i] = if clarity_r == 1 {
                    micro.as_ref().map(|m| m[i]).unwrap_or_else(|| blur_at(&source.px, source.rect, x, y, 1))
                } else {
                    blur_at(&source.px, source.rect, x, y, clarity_r)
                };
            }
            if let Some(s) = structure.as_mut() {
                s[i] = blur_at(&source.px, source.rect, x, y, structure_r);
            }
        }
    }
    Field { rect: out_rect, canvas, params: *p, micro, clarity, structure }
}

impl Field {
    pub fn covers(&self, rect: Rect) -> bool {
        self.rect.contains_rect(&rect)
    }

    /// Applies the precomputed blurs to `buf` (whose rect must be covered by [`Self::covers`]).
    pub fn apply(&self, buf: &mut Buffer) {
        if self.params.is_identity() {
            return;
        }
        let w = self.rect.width() as usize;
        for (i, px) in buf.px.iter_mut().enumerate() {
            if px[3] <= 0.0 {
                continue;
            }
            let x = buf.rect.x0 + (i % buf.rect.width() as usize) as i32;
            let y = buf.rect.y0 + (i / buf.rect.width() as usize) as i32;
            let fi = (y - self.rect.y0) as usize * w + (x - self.rect.x0) as usize;
            let blurs = BlurSample {
                micro: self.micro.as_ref().map(|v| v[fi]),
                clarity: self.clarity.as_ref().map(|v| v[fi]),
                structure: self.structure.as_ref().map(|v| v[fi]),
            };
            let base = [px[0], px[1], px[2]];
            let o = combine(base, &blurs, &self.params, self.canvas, x, y);
            px[..3].copy_from_slice(&o);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::{Color, ColorMode, SampleType};
    use photocraft_doc::{Adjustment, Document, Layer, LayerContent, Size};

    #[test]
    fn defaults_and_identity() {
        let d = Params::defaults();
        assert_eq!((d.sharpness, d.clarity, d.dehaze, d.structure, d.center), (0.0, 15.0, 0.0, 10.0, 0.0));
        assert!(!d.is_identity());
        assert!(Params { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0 }.is_identity());
        assert!(Params { sharpness: 1e-7, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0 }.is_identity());
    }

    #[test]
    fn radii_follow_the_shorter_canvas_side() {
        assert_eq!(radii(Rect::new(0, 0, 512, 512)), (1, 3));
        assert_eq!(radii(Rect::new(0, 0, 1000, 600)), (1, 4)); // round(600/512)=1, round(600/160)=4
        assert_eq!(radii(Rect::new(0, 0, 4000, 6000)), (8, 25));
        assert_eq!(radii(Rect::new(0, 0, 1, 1)), (1, 3));
        assert_eq!(far_radius(1), 2);
        assert_eq!(far_radius(25), 38); // 37.5 rounds away from zero
        assert_eq!(far_radius(3), 5); // 4.5 -> 5
    }

    #[test]
    fn blur_kernel_weights_sum_to_one_point_two() {
        // C3's weights sum to 1.2 (not 1.0) — the kernel intentionally brightens the average.
        let rect = Rect::new(0, 0, 11, 11);
        let px = vec![[0.25, 0.5, 0.75, 1.0]; 121];
        let b = blur_at(&px, rect, 5, 5, 1);
        assert!((b[0] - 0.25 * 1.2).abs() < 1e-5, "{b:?}");
        assert!((b[1] - 0.5 * 1.2).abs() < 1e-5, "{b:?}");
        assert!((b[2] - 0.75 * 1.2).abs() < 1e-5, "{b:?}");
        // Canvas clamping: a pixel near the corner samples the edge repeatedly.
        let corner = blur_at(&px, rect, 0, 0, 1);
        assert!(corner.iter().zip(b.iter()).all(|(a, b)| (a - b).abs() < 1e-6));
        // Transparent texels count as black.
        let mut clear = vec![[1.0, 1.0, 1.0, 0.0]; 121];
        assert_eq!(blur_at(&clear, rect, 5, 5, 1), [0.0; 3]);
        clear[60] = [0.5, 0.5, 0.5, 1.0];
        let one = blur_at(&clear, rect, 5, 5, 1);
        assert!((one[0] - 0.5 * 0.2).abs() < 1e-6, "{one:?}");
    }

    #[test]
    fn combine_matches_the_c3_formula() {
        let canvas = Rect::new(0, 0, 100, 100);
        let params = Params { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 100.0 };
        let blurs = BlurSample { micro: None, clarity: Some([0.0, 0.0, 0.0]), structure: None };
        let centre = combine([0.5, 0.5, 0.5], &blurs, &params, canvas, 50, 50);
        let corner = combine([0.5, 0.5, 0.5], &blurs, &params, canvas, 0, 0);
        assert!((centre[0] - 0.95).abs() < 1e-3, "{centre:?}");
        assert!((corner[0] - 0.05).abs() < 1e-3, "{corner:?}");

        // Zero parameters (apart from C3's 1e-4 guard in the luma ratio) change nothing.
        let zero = Params { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0 };
        let base = [0.2, 0.4, 0.8];
        let same = combine(base, &BlurSample { micro: Some([0.9, 0.1, 0.1]), clarity: Some([0.0; 3]), structure: Some([1.0; 3]) }, &zero, canvas, 10, 10);
        assert!(same.iter().zip(base.iter()).all(|(a, b)| (a - b).abs() < 1e-3));

        // Sharpening is chroma-only: a neutral luma difference never moves a grey.
        let sharp = Params { sharpness: 100.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0 };
        let grey = combine([0.5, 0.5, 0.5], &BlurSample { micro: Some([0.4, 0.4, 0.4]), ..Default::default() }, &sharp, canvas, 5, 5);
        assert!(grey.iter().all(|v| (v - 0.5).abs() < 1e-3), "{grey:?}");
        let colour = combine([0.6, 0.4, 0.2], &BlurSample { micro: Some([0.5, 0.4, 0.2]), ..Default::default() }, &sharp, canvas, 5, 5);
        // The red lift (0.1) has its luma (0.02126) removed, then is scaled by 0.55.
        assert!((colour[0] - (0.6 + (0.1 - 0.1 * 0.2126) * 0.55)).abs() < 1e-3, "{colour:?}");
    }

    fn noisy_document(params: Params) -> Document {
        let mut doc = Document::with_background("t", Size::new(96, 64), ColorMode::Rgb, SampleType::F32, Color::rgba(0.7, 0.6, 0.5, 1.0));
        let rect = doc.bounds();
        let fmt = doc.pixel_format();
        let ch = fmt.channels();
        let mut data = Vec::with_capacity((rect.width() * rect.height()) as usize * ch);
        for y in rect.y0..rect.y1 {
            for x in rect.x0..rect.x1 {
                let r = ((x * 7 + y * 13) % 17) as f32 / 16.0;
                let g = ((x * 3 + y * 5) % 13) as f32 / 12.0;
                let b = ((x + y * 2) % 11) as f32 / 10.0;
                let a = if (x + y) % 29 == 0 { 0.0 } else if (x * 3 + y) % 19 == 0 { 0.5 } else { 1.0 };
                let px = [r, g, b, a];
                data.extend_from_slice(&px[..ch]);
            }
        }
        doc.layers[0].surface_mut().expect("background surface").write_region(rect, &data);
        doc.layers.push(Layer::new("details", LayerContent::Adjustment(Adjustment::Details {
            sharpness: params.sharpness,
            clarity: params.clarity,
            dehaze: params.dehaze,
            structure: params.structure,
            center: params.center,
        })));
        doc
    }

    fn max_diff(a: &Buffer, b: &Buffer) -> f32 {
        a.px.iter().zip(&b.px).flat_map(|(x, y)| (0..4).map(move |c| (x[c] - y[c]).abs())).fold(0.0, f32::max)
    }

    #[test]
    fn shared_field_matches_the_whole_canvas_reference() {
        let params = Params { sharpness: 45.0, clarity: 35.0, dehaze: -25.0, structure: 30.0, center: 60.0 };
        let doc = noisy_document(params);
        let mut below = doc.clone();
        below.layers.truncate(1);
        let mut expected = crate::render(&below, doc.bounds());
        apply(&mut expected, &params);
        let actual = crate::render(&doc, doc.bounds());
        assert!(max_diff(&actual, &expected) < 1e-6, "field path differs by {}", max_diff(&actual, &expected));
    }

    #[test]
    fn render_is_independent_of_tiles_and_subrects() {
        let params = Params { sharpness: 30.0, clarity: 20.0, dehaze: 0.0, structure: 15.0, center: 0.0 };
        let doc = noisy_document(params);
        let full = crate::render(&doc, doc.bounds());
        for tile in [1, 7, 32, 64] {
            let tiled = crate::render_tiled(&doc, doc.bounds(), tile);
            assert!(max_diff(&full, &tiled) < 1e-6, "tile {tile}: {}", max_diff(&full, &tiled));
        }
        let sub = Rect::new(10, 5, 70, 50);
        let part = crate::render_tiled(&doc, sub, 16);
        for y in sub.y0..sub.y1 {
            for x in sub.x0..sub.x1 {
                let a = full.get(x, y);
                let b = part.get(x, y);
                assert!((0..4).all(|c| (a[c] - b[c]).abs() < 1e-6), "({x},{y}): {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn single_buffer_apply_keeps_alpha_and_skips_transparent_pixels() {
        let rect = Rect::new(0, 0, 9, 7);
        let mut buf = Buffer::transparent(rect);
        for (i, p) in buf.px.iter_mut().enumerate() {
            *p = if i % 5 == 0 { [0.8, 0.2, 0.1, 0.0] } else { [(i % 7) as f32 / 6.0, 0.4, 0.6, 0.5] };
        }
        let before = buf.clone();
        apply(&mut buf, &Params { sharpness: 20.0, clarity: 20.0, dehaze: 10.0, structure: 20.0, center: 30.0 });
        for (i, (a, b)) in buf.px.iter().zip(&before.px).enumerate() {
            assert_eq!(a[3], b[3], "pixel {i}: alpha changed");
            if b[3] <= 0.0 {
                assert_eq!(*a, *b, "pixel {i}: transparent pixel changed");
            }
        }
    }
}

