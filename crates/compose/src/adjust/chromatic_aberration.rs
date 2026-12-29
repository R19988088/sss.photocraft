//! C3's 色散 (chromatic aberration, `kind: "chromaticAberration"`).
//!
//! A port of C3's `webApplyChromaticAberration` (`Sources/Shaders/C2AdjustmentShaders.metal`):
//! the red channel is read one offset to the right of the blue one, the offset grows on hard
//! edges (`edgeSharpen`) and towards the canvas rim (`cornerBoost`), and an optional blur along
//! the same axis smooths the red and blue reads, most of all in the highlights (`dynamicBlur`).
//! Green stays where it is. The shader evaluates the same formula, so both paths agree.

use photocraft_geom::Rect;

use crate::Buffer;

/// The effect's sliders, as C3 stores them (`DrawingChromaticAberrationAdjustment`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    /// Offset strength in percent (0..=100): the base offset is 12 × strength/100 pixels.
    pub strength: f32,
    /// Edge emphasis in percent (0..=100).
    pub edge_sharpen: f32,
    /// Direction of the split in degrees.
    pub angle: f32,
    /// Corner boost (0..=500).
    pub corner_boost: f32,
    /// Directional blur in percent (0..=100).
    pub dynamic_blur: f32,
}

impl Params {
    /// C3's defaults for a new layer: strength 35, edge sharpen 40, the rest neutral.
    pub fn defaults() -> Self {
        Self { strength: 35.0, edge_sharpen: 40.0, angle: 0.0, corner_boost: 0.0, dynamic_blur: 0.0 }
    }
}

impl Default for Params {
    fn default() -> Self {
        Self::defaults()
    }
}

/// Largest document-pixel displacement any sample of this adjustment can reach, for the GPU
/// compositor's refresh apron: offset taps plus the directional blur's two extra steps, rounded up
/// and with one pixel for the bilinear tap footprint. A zero-strength adjustment reads nothing
/// outside its own pixel.
pub fn reach(params: &Params) -> i32 {
    let strength = params.strength.clamp(0.0, 100.0);
    if strength <= 1e-6 {
        return 0;
    }
    let edge_sharpen = params.edge_sharpen.clamp(0.0, 100.0) / 100.0;
    let corner_boost = params.corner_boost.clamp(0.0, 500.0) / 500.0;
    let dynamic_blur = params.dynamic_blur.clamp(0.0, 100.0) / 100.0;
    let base_offset = f32::max(0.25, strength / 100.0 * 12.0);
    let offset = (base_offset * (1.0 + edge_sharpen * 1.5 + corner_boost * 5.25)).ceil() as i32;
    let blur = (base_offset * dynamic_blur * (0.35 + 1.85)).ceil() as i32;
    offset + 2 * blur + 1
}

const LUMA: [f32; 3] = [0.299, 0.587, 0.114];

fn luma(c: [f32; 3]) -> f32 {
    LUMA[0] * c[0] + LUMA[1] * c[1] + LUMA[2] * c[2]
}

/// Bilinear read of `src` at document pixel `x` / `y`, clamped to the buffer's own rect — the
/// same clamp C3's sampler applies at the canvas edge.
fn sample(src: &[[f32; 4]], rect: Rect, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = (rect.width().max(1), rect.height().max(1));
    let fx = (x - rect.x0 as f32 - 0.5).clamp(0.0, w as f32 - 1.0);
    let fy = (y - rect.y0 as f32 - 0.5).clamp(0.0, h as f32 - 1.0);
    let x0 = fx.floor() as usize;
    let y0 = fy.floor() as usize;
    let x1 = (x0 + 1).min(w as usize - 1);
    let y1 = (y0 + 1).min(h as usize - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let w0 = w as usize;
    let at = |px: usize, py: usize| -> [f32; 3] {
        let p = src[py * w0 + px];
        [p[0], p[1], p[2]]
    };
    let top = mix3(at(x0, y0), at(x1, y0), tx);
    let bottom = mix3(at(x0, y1), at(x1, y1), tx);
    mix3(top, bottom, ty)
}

#[inline]
fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

/// Decoded-tile / sample-grid fast path.
///
/// Every sample in the non-blur branch reads whole document pixels (the split offset is rounded
/// before sampling, and the edge taps sit one whole pixel away). Sampling a whole pixel on the
/// half-texel grid is a 2×2 bilinear average of the neighbouring texels, so the tile can be
/// resampled once into a `(w+1) × (h+1)` grid of integer-coordinate samples — including the
/// clamped left/top (`0`) and right/bottom (`w`/`h`) border columns. The per-pixel pass then
/// becomes a handful of grid lookups with the exact same floats as [`sample`] produces.
pub(super) fn apply_u8(reg: &mut super::quantized::U8Region<'_>, params: &Params) {
    let strength = params.strength.clamp(0.0, 100.0);
    if strength <= 1e-6 {
        return;
    }
    let dynamic_blur = params.dynamic_blur.clamp(0.0, 100.0) / 100.0;
    let (bpp, stride, w, h) = (reg.bpp, reg.stride, reg.w, reg.h);
    let (rx0, ry0, doc_x, doc_y) = (reg.x0, reg.y0, reg.doc_x, reg.doc_y);
    if w == 0 || h == 0 {
        return;
    }
    // A one-colour tile samples back to itself everywhere (all splits/blur taps read the same
    // colour, and every centre/edge luma difference is zero), so nothing needs to be done.
    let first = {
        let start = (ry0 * stride + rx0) * bpp;
        let p0 = &reg.data[start..start + 3];
        [p0[0], p0[1], p0[2]]
    };
    let mut uniform = true;
    'flat: for ry in 0..h {
        let start = ((ry0 + ry) * stride + rx0) * bpp;
        let row = &reg.data[start..start + w * bpp];
        for px in row.chunks_exact(bpp) {
            if px[0] != first[0] || px[1] != first[1] || px[2] != first[2] {
                uniform = false;
                break 'flat;
            }
        }
    }
    if uniform {
        return;
    }
    // The directional blur needs sub-pixel bilinear reads; use the exact float path there.
    if dynamic_blur > 0.0 {
        let dec = super::quantized::decode_table();
        let mut buf = Buffer::transparent(Rect { x0: doc_x, y0: doc_y, x1: doc_x + w as i32, y1: doc_y + h as i32 });
        for ry in 0..h {
            let start = ((ry0 + ry) * stride + rx0) * bpp;
            let row = &reg.data[start..start + w * bpp];
            for rx in 0..w {
                let p = &row[rx * bpp..rx * bpp + bpp];
                let a = if bpp == 4 { dec[p[3] as usize] } else { 1.0 };
                buf.px[ry * w + rx] = [dec[p[0] as usize], dec[p[1] as usize], dec[p[2] as usize], a];
            }
        }
        apply(&mut buf, params);
        for ry in 0..h {
            let start = ((ry0 + ry) * stride + rx0) * bpp;
            let row = &mut reg.data[start..start + w * bpp];
            for rx in 0..w {
                let p = &mut row[rx * bpp..rx * bpp + bpp];
                if bpp == 4 && p[3] == 0 {
                    continue;
                }
                let q = buf.px[ry * w + rx];
                p[0] = super::quantized::q8(q[0]);
                p[1] = super::quantized::q8(q[1]);
                p[2] = super::quantized::q8(q[2]);
            }
        }
        return;
    }
    let dec = super::quantized::decode_table();
    let gw = w + 1;
    let gh = h + 1;
    let mut grid = vec![[0.0f32; 3]; gw * gh];
    let mut luma_grid = vec![0.0f32; gw * gh];
    let mut prev = vec![[0.0f32; 3]; gw];
    let mut cur = vec![[0.0f32; 3]; gw];
    let fill_horiz = |row: &[u8], out: &mut [[f32; 3]], w: usize| {
        let px = |x: usize| -> [f32; 3] {
            let p = &row[x * bpp..x * bpp + 3];
            [dec[p[0] as usize], dec[p[1] as usize], dec[p[2] as usize]]
        };
        out[0] = px(0);
        for x in 1..w {
            let a = px(x - 1);
            let b = px(x);
            out[x] = mix3(a, b, 0.5);
        }
        out[w] = px(w - 1);
    };
    {
        let start = (ry0 * stride + rx0) * bpp;
        fill_horiz(&reg.data[start..start + w * bpp], &mut prev, w);
        grid[..gw].copy_from_slice(&prev);
        for gy in 1..h {
            let start = ((ry0 + gy) * stride + rx0) * bpp;
            fill_horiz(&reg.data[start..start + w * bpp], &mut cur, w);
            for gx in 0..gw {
                grid[gy * gw + gx] = mix3(prev[gx], cur[gx], 0.5);
            }
            std::mem::swap(&mut prev, &mut cur);
        }
        // `prev` now holds the horizontally mixed last source row.
        grid[h * gw..h * gw + gw].copy_from_slice(&prev);
    }
    for (i, g) in grid.iter().enumerate() {
        luma_grid[i] = luma(*g);
    }

    let edge_sharpen = params.edge_sharpen.clamp(0.0, 100.0) / 100.0;
    let angle = params.angle.to_radians();
    let corner_boost = params.corner_boost.clamp(0.0, 500.0) / 500.0;
    let canvas_size = [w.max(1) as f32, h.max(1) as f32];
    let base_offset = f32::max(0.25, strength / 100.0 * 12.0);
    let dir = [angle.cos(), angle.sin()];
    let edge_scale = f32::max(1.0, canvas_size[0].min(canvas_size[1]) * 0.5);
    let gx_clamp = |dx: i32| dx.clamp(0, gw as i32 - 1) as usize;
    let gy_clamp = |dy: i32| dy.clamp(0, gh as i32 - 1) as usize;
    let wf = w as f32;
    let hf = h as f32;

    for ry in 0..h {
        let start = ((ry0 + ry) * stride + rx0) * bpp;
        let row = &mut reg.data[start..start + w * bpp];
        let py = ry as i32;
        let boundary_y_down = (py + 1).clamp(0, gh as i32 - 1) as usize;
        let boundary_y_up = (py - 1).clamp(0, gh as i32 - 1) as usize;
        for rx in 0..w {
            let p = &mut row[rx * bpp..rx * bpp + bpp];
            if bpp == 4 && p[3] == 0 {
                continue;
            }
            let px = rx as i32;
            let gi = ry * gw + rx;
            let base = grid[gi];
            let center_luma = luma_grid[gi];
            let mut edge_mask = 0.0;
            if edge_sharpen > 1e-6 {
                let cx_left = gx_clamp(px - 1);
                let cx_right = gx_clamp(px + 1);
                let left_l = luma_grid[ry * gw + cx_left];
                let right_l = luma_grid[ry * gw + cx_right];
                let up_l = luma_grid[boundary_y_up * gw + rx];
                let down_l = luma_grid[boundary_y_down * gw + rx];
                let grad_x = (right_l - left_l).abs();
                let grad_y = (down_l - up_l).abs();
                edge_mask = ((grad_x + grad_y) * 1.75).clamp(0.0, 1.0);
            }
            let offset_scale = if corner_boost > 0.0 {
                let ax = rx as f32;
                let ay = ry as f32;
                let edge_distance = ax.min(ay).min(wf - 1.0 - ax).min(hf - 1.0 - ay);
                let edge_t = 1.0 - (edge_distance / edge_scale).clamp(0.0, 1.0);
                let edge_norm = smooth01(edge_t);
                1.0 + edge_mask * edge_sharpen * 1.5 + edge_norm * corner_boost * 5.25
            } else {
                1.0 + edge_mask * edge_sharpen * 1.5
            };
            let offset = [dir[0] * base_offset * offset_scale, dir[1] * base_offset * offset_scale];
            let rox = offset[0].round() as i32;
            let roy = offset[1].round() as i32;
            let red_i = gy_clamp(py + roy) * gw + gx_clamp(px + rox);
            let blue_i = gy_clamp(py - roy) * gw + gx_clamp(px - rox);
            let r = grid[red_i][0];
            let g = base[1];
            let b = grid[blue_i][2];
            p[0] = super::quantized::q8(r);
            p[1] = super::quantized::q8(g);
            p[2] = super::quantized::q8(b);
        }
    }
}

/// C3's `smoothstep(0, 1, t)`.
fn smooth01(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Apply the effect to `buf`, measuring the canvas rim on `buf`'s own rect. Compositing calls
/// [`apply_in_canvas`] instead, since a band or tile is not the whole canvas.
pub fn apply(buf: &mut Buffer, params: &Params) {
    let canvas = buf.rect;
    apply_in_canvas(buf, params, canvas);
}

/// Apply the effect to `buf` (a band or tile of an adjustment's backdrop, in document pixels),
/// with `canvas` the document canvas the rim distance and its scale are measured on — the same
/// rect the GPU planner hands `fs_adjust_near` in `p3`.
pub fn apply_in_canvas(buf: &mut Buffer, params: &Params, canvas: Rect) {
    let strength = params.strength.clamp(0.0, 100.0);
    if strength <= 1e-6 {
        return;
    }
    let edge_sharpen = params.edge_sharpen.clamp(0.0, 100.0) / 100.0;
    let angle = params.angle.to_radians();
    let corner_boost = params.corner_boost.clamp(0.0, 500.0) / 500.0;
    let dynamic_blur = params.dynamic_blur.clamp(0.0, 100.0) / 100.0;

    let rect = buf.rect;
    let (w, h) = (rect.width(), rect.height());
    if w <= 0 || h <= 0 {
        return;
    }
    let src = buf.px.clone();
    let canvas_size = [canvas.width().max(1) as f32, canvas.height().max(1) as f32];
    let base_offset = f32::max(0.25, strength / 100.0 * 12.0);
    let dir = [angle.cos(), angle.sin()];
    let edge_scale = f32::max(1.0, canvas_size[0].min(canvas_size[1]) * 0.5);

    for (i, p) in buf.px.iter_mut().enumerate() {
        let (px, py) = ((i % w as usize) as i32, (i / w as usize) as i32);
        if p[3] <= 0.0 {
            continue;
        }
        // Document pixels: the buffer's rect may be a band or a tile, and `sample` clamps to it.
        let x = rect.x0 as f32 + px as f32;
        let y = rect.y0 as f32 + py as f32;
        let base = sample(&src, rect, x, y);
        let center_luma = luma(base);

        // Hard edges push the split apart.
        let mut edge_mask = 0.0;
        if edge_sharpen > 1e-6 {
            let left = sample(&src, rect, x - 1.0, y);
            let right = sample(&src, rect, x + 1.0, y);
            let up = sample(&src, rect, x, y - 1.0);
            let down = sample(&src, rect, x, y + 1.0);
            let grad_x = (luma(right) - luma(left)).abs();
            let grad_y = (luma(down) - luma(up)).abs();
            edge_mask = ((grad_x + grad_y) * 1.75).clamp(0.0, 1.0);
        }

        // …and so does the canvas rim, measured from the canvas, not from this band.
        let abs_coord = [x - canvas.x0 as f32, y - canvas.y0 as f32];
        let edge_distance = abs_coord[0]
            .min(abs_coord[1])
            .min(canvas_size[0] - 1.0 - abs_coord[0])
            .min(canvas_size[1] - 1.0 - abs_coord[1]);
        let edge_t = 1.0 - (edge_distance / edge_scale).clamp(0.0, 1.0);
        let edge_norm = smooth01(edge_t);
        let highlight_mask = smooth01((center_luma - 0.55) / 0.45);

        let offset_scale = 1.0 + edge_mask * edge_sharpen * 1.5 + edge_norm * corner_boost * 5.25;
        let offset = [dir[0] * base_offset * offset_scale, dir[1] * base_offset * offset_scale];
        let blur_radius = base_offset * dynamic_blur * (0.35 + highlight_mask * 1.85);
        let red_at = (x + offset[0].round(), y + offset[1].round());
        let blue_at = (x - offset[0].round(), y - offset[1].round());

        let (r, g, b) = if blur_radius <= 0.45 {
            (sample(&src, rect, red_at.0, red_at.1)[0], base[1], sample(&src, rect, blue_at.0, blue_at.1)[2])
        } else {
            let blur = (dir[0] * blur_radius.round(), dir[1] * blur_radius.round());
            let taps = |cx: f32, cy: f32, ch: usize| -> f32 {
                sample(&src, rect, cx, cy)[ch] * 0.4
                    + sample(&src, rect, cx + blur.0, cy + blur.1)[ch] * 0.22
                    + sample(&src, rect, cx - blur.0, cy - blur.1)[ch] * 0.22
                    + sample(&src, rect, cx + blur.0 * 2.0, cy + blur.1 * 2.0)[ch] * 0.08
                    + sample(&src, rect, cx - blur.0 * 2.0, cy - blur.1 * 2.0)[ch] * 0.08
            };
            let r = taps(red_at.0, red_at.1, 0);
            let g_base = base[1];
            let g_blurred = taps(x, y, 1);
            let g_weight = (dynamic_blur * (0.15 + highlight_mask * 0.4)).clamp(0.0, 1.0);
            let g = g_base + (g_blurred - g_base) * g_weight;
            let b = taps(blue_at.0, blue_at.1, 2);
            (r, g, b)
        };
        p[0] = r;
        p[1] = g;
        p[2] = b;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf_of(px: Vec<[f32; 4]>, w: i32, h: i32) -> Buffer {
        let mut buf = Buffer::transparent(Rect { x0: 0, y0: 0, x1: w, y1: h });
        buf.px.copy_from_slice(&px);
        buf
    }

    /// A flat field must come back unchanged: there is no edge and no rim, and the split reads
    /// the same colour it writes.
    #[test]
    fn a_flat_field_is_left_alone() {
        let mut buf = buf_of(vec![[0.4, 0.5, 0.6, 1.0]; 16 * 16], 16, 16);
        apply(&mut buf, &Params { strength: 60.0, edge_sharpen: 50.0, angle: 0.0, corner_boost: 0.0, dynamic_blur: 0.0 });
        for p in &buf.px {
            assert!((p[0] - 0.4).abs() < 1e-4 && (p[1] - 0.5).abs() < 1e-4 && (p[2] - 0.6).abs() < 1e-4, "{p:?}");
        }
    }

    /// Red and blue split apart along the angle, green does not move.
    #[test]
    fn red_and_blue_ride_apart() {
        let w = 32;
        let mut px = vec![[0.0, 0.0, 0.0, 1.0]; w * 16];
        // A single red pixel at (16, 8) and a blue one 6 px to its right.
        px[8 * w + 16] = [1.0, 0.0, 0.0, 1.0];
        px[8 * w + 22] = [0.0, 0.0, 1.0, 1.0];
        let mut buf = buf_of(px, w as i32, 16);
        apply(&mut buf, &Params { strength: 100.0, edge_sharpen: 0.0, angle: 0.0, corner_boost: 0.0, dynamic_blur: 0.0 });
        // The offset is 12 px, so the pixel at (16, 8) reads its red from x+12 (a red 0 there,
        // clamped) and its blue from x-12.
        let at = |x: usize, y: usize| buf.px[y * w + x];
        assert!(at(16, 8)[0].abs() < 1e-4, "red reads from the right: {:?}", at(16, 8));
        // The blue pixel at (22, 8) reads its blue from x-12 = 10 → black as well, and its red
        // from 34 → clamped to the edge.
        assert!(at(22, 8)[2].abs() < 1e-4, "{:?}", at(22, 8));
        assert!(at(22, 8)[1].abs() < 1e-4, "green stays");
    }

    /// Strength 0 is exactly a no-op.
    #[test]
    fn zero_strength_changes_nothing() {
        let mut px = vec![[0.2, 0.4, 0.8, 1.0]; 8 * 8];
        px[0] = [1.0, 0.0, 0.0, 1.0];
        let mut buf = buf_of(px.clone(), 8, 8);
        apply(&mut buf, &Params { strength: 0.0, edge_sharpen: 100.0, angle: 30.0, corner_boost: 500.0, dynamic_blur: 100.0 });
        assert_eq!(buf.px, px);
    }
}