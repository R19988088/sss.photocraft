//! C3's pattern transport — the mixing the reference editor runs on the GPU, read off
//! `Sources/Shaders/SaiMixingMath.h` and `displacementTransportResult` in `SimpleShaders.metal`:
//!
//! - Every dab moves the picture by the distance the pen travelled since the dab before, sampled
//!   from the layer as it was when the stroke started. A stroke therefore drags the pattern that was
//!   under it and never eats its own tail.
//! - The moved pixel is lerped over the destination by `coverage · strength`, with C3's alpha rules:
//!   a faint passage may swap colour but can never thin or thicken what is already down. Below 0.5
//!   the destination alpha is locked; an empty pixel only accepts a coverage of 0.5 or less.
//! - The algorithms share that transport and differ only in the colour bias (`tint`) towards the
//!   colour the tip picked up. The third lays the brush colour and moves nothing.

/// `smoothstep(0, 0.02, a)`, the fade C3 puts on a dab's first two percent of coverage so a hairline
/// edge does not show a seam.
pub fn ramp(a: f32) -> f32 {
    let t = (a / 0.02).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The picture a dab moved out from under itself, laid over `dst`. Both are straight RGBA.
///
/// `amount` is `coverage · strength`; `carried` is the alpha the tip actually lifted at its centre,
/// which caps how much opacity a dab may drag into an empty pixel.
pub fn transport(dst: [f32; 4], moved: [f32; 4], amount: f32, carried: f32) -> [f32; 4] {
    let a = amount.clamp(0.0, 1.0);
    if a <= 0.0001 {
        return dst;
    }
    let premul = |p: [f32; 4]| [p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]];
    let dst_pm = premul(dst);
    let moved_pm = premul(moved);
    let weight = a * ramp(a);
    let mut mixed: [f32; 4] = std::array::from_fn(|i| dst_pm[i] + (moved_pm[i] - dst_pm[i]) * weight);
    // A faint stroke keeps its own alpha: the colour may be swapped, the transparency may not move.
    if dst[3] > 0.002 && dst[3] < 0.5 {
        let alpha = dst[3];
        let from = [dst[0], dst[1], dst[2]];
        let to = if moved[3] > 0.01 { [moved[0], moved[1], moved[2]] } else { from };
        let out: [f32; 3] = std::array::from_fn(|i| from[i] + (to[i] - from[i]) * weight);
        return [out[0], out[1], out[2], alpha];
    }
    // Anything denser, and the empty pixel: opacity may be dragged in, but never more than the tip
    // lifted, and never more than the pixel already had.
    let mut cap = carried.clamp(0.0, 1.0);
    if dst[3] > 0.002 {
        cap = cap.min(dst[3]);
    }
    let coverage = moved[3].min(cap) * ramp(a);
    let ceiling = dst[3].max(coverage);
    if mixed[3] > ceiling + 0.0001 {
        let straight = if mixed[3] > 0.0001 { [mixed[0] / mixed[3], mixed[1] / mixed[3], mixed[2] / mixed[3]] } else { [moved[0], moved[1], moved[2]] };
        mixed = [straight[0] * ceiling, straight[1] * ceiling, straight[2] * ceiling, ceiling];
    } else if dst[3] <= 0.002 && mixed[3] < coverage - 0.0001 {
        // An empty pixel takes colour dragged in at half opacity or less; a solid patch of paint is
        // never pulled into the blank to leave a halo.
        if coverage > 0.5 {
            return dst;
        }
        let straight = if mixed[3] > 0.0001 { [mixed[0] / mixed[3], mixed[1] / mixed[3], mixed[2] / mixed[3]] } else { [moved[0], moved[1], moved[2]] };
        mixed = [straight[0] * coverage, straight[1] * coverage, straight[2] * coverage, coverage];
    }
    let alpha = mixed[3];
    if alpha > 1e-6 {
        [mixed[0] / alpha, mixed[1] / alpha, mixed[2] / alpha, alpha]
    } else {
        [0.0, 0.0, 0.0, 0.0]
    }
}

/// The colour bias the algorithms differ by: the straight colour moves towards `colour`, the alpha
/// stays exactly as it was (C3's `displacementTint`).
pub fn tint(dst: [f32; 4], colour: [f32; 3], weight: f32) -> [f32; 4] {
    let w = weight.clamp(0.0, 1.0);
    if dst[3] <= 0.0001 || w <= 0.0001 {
        return dst;
    }
    let out: [f32; 3] = std::array::from_fn(|i| {
        let from = dst[i].clamp(0.0, 1.0);
        from + (colour[i].clamp(0.0, 1.0) - from) * w
    });
    [out[0], out[1], out[2], dst[3]]
}

/// One straight pixel laid through the tip's coverage, premultiplied, as the mixer's deposit does:
/// `dst = mix(dst, paint, k)`.
pub fn lay(dst: [f32; 4], paint: [f32; 4], k: f32) -> [f32; 4] {
    let k = k.clamp(0.0, 1.0);
    if k <= 0.0 {
        return dst;
    }
    let a = dst[3];
    let from = [dst[0] * a, dst[1] * a, dst[2] * a, a];
    let out: [f32; 4] = std::array::from_fn(|i| from[i] + (paint[i] - from[i]) * k);
    let alpha = out[3];
    if alpha > 1e-6 {
        [out[0] / alpha, out[1] / alpha, out[2] / alpha, alpha]
    } else {
        [0.0, 0.0, 0.0, 0.0]
    }
}

/// One dab's deposit, C3's way (`sourceAlpha` against the ceiling, with the stroke's own base
/// restored where this stroke does not cover): the paint approaches the ceiling as the flow builds,
/// and a low-opacity passage can never paint away the part of the layer it does not cover.
pub fn deposit(dst: [f32; 4], base: [f32; 4], colour: [f32; 3], coverage: f32, flow: f32, ceiling: f32) -> [f32; 4] {
    let rate = (coverage * flow).clamp(0.0, 1.0);
    let ceiling = ceiling.clamp(0.0, 1.0);
    if rate <= 0.0 || ceiling <= 0.0 {
        return dst;
    }
    let previous = dst[3];
    let delta = (ceiling - previous).max(0.0) * rate;
    let stroke = (previous + delta).clamp(0.0, 1.0);
    let source = stroke.min(ceiling * rate);
    let replace = if previous > 0.0001 {
        ((source - delta) / previous).clamp(0.0, 1.0)
    } else {
        source
    };
    let mut out = [0.0f32; 4];
    for i in 0..4 {
        let here = dst[i] * dst[3];
        let under = base[i] * base[3];
        let painted = if i < 3 { colour[i] * source } else { source };
        out[i] = here * (1.0 - replace) + painted + under * (replace - source);
    }
    let alpha = out[3].clamp(0.0, 1.0);
    if alpha > 1e-6 {
        [out[0] / alpha, out[1] / alpha, out[2] / alpha, alpha]
    } else {
        [0.0, 0.0, 0.0, 0.0]
    }
}

/// Bilinear straight-RGBA sample of `w × h`, clamped at the edges: the tap C3 takes out of the
/// stroke's snapshot.
pub fn sample(px: &[[f32; 4]], w: i32, h: i32, x: f32, y: f32) -> [f32; 4] {
    if w <= 0 || h <= 0 || px.len() < (w * h) as usize {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let fx = x.clamp(0.0, (w - 1) as f32);
    let fy = y.clamp(0.0, (h - 1) as f32);
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let at = |x: i32, y: i32| px[(y * w + x) as usize];
    let (c00, c10, c01, c11) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    let mut out = [0.0f32; 4];
    for i in 0..4 {
        let top = c00[i] + (c10[i] - c00[i]) * tx;
        let bottom = c01[i] + (c11[i] - c01[i]) * tx;
        out[i] = top + (bottom - top) * ty;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(rgba: [f32; 4]) -> [f32; 4] {
        rgba
    }

    /// The bug the panel kept showing: easing the pen over existing paint must not clear it. A faint
    /// pixel locks its alpha, so a heavy patch dragged over it only ever swaps the colour.
    #[test]
    fn a_light_passage_keeps_the_alpha_it_found() {
        let faint = solid([0.1, 0.2, 0.9, 0.04]);
        let heavy = solid([0.9, 0.1, 0.1, 1.0]);
        let out = transport(faint, heavy, 1.0, 1.0);
        assert!((out[3] - 0.04).abs() < 1e-5, "alpha must stay at 0.04: {out:?}");
        assert!(out[0] > 0.5, "the colour may move towards what was dragged in: {out:?}");
    }

    #[test]
    fn a_light_passage_is_not_wiped_by_its_own_empty_sample() {
        let faint = solid([0.1, 0.2, 0.9, 0.04]);
        let empty = [0.0, 0.0, 0.0, 0.0];
        let out = transport(faint, empty, 1.0, 0.0);
        assert!((out[3] - 0.04).abs() < 1e-5, "nothing may be uncovered: {out:?}");
        assert!((out[2] - 0.9).abs() < 1e-5, "the colour must survive too: {out:?}");
    }

    #[test]
    fn an_empty_pixel_takes_no_solid_patch() {
        let empty = [0.0, 0.0, 0.0, 0.0];
        let heavy = solid([0.9, 0.1, 0.1, 1.0]);
        // `carried` is what the tip actually lifted: nothing, over a blank canvas.
        let out = transport(empty, heavy, 1.0, 0.0);
        assert_eq!(out, empty, "a solid patch must not be dragged into the blank");
    }

    #[test]
    fn an_empty_pixel_takes_a_half_transparent_drag() {
        let empty = [0.0, 0.0, 0.0, 0.0];
        let half = [0.9, 0.1, 0.1, 0.4];
        let out = transport(empty, half, 1.0, 0.4);
        assert!((out[3] - 0.4).abs() < 1e-5 && (out[0] - 0.9).abs() < 1e-5, "{out:?}");
    }

    #[test]
    fn the_pattern_moves_with_the_dab() {
        // A stroke over dry paint at full strength drags that paint over the pixel it lands on.
        let dry = solid([0.2, 0.4, 0.6, 1.0]);
        let moved = solid([0.8, 0.1, 0.1, 1.0]);
        let out = transport(dry, moved, 1.0, 1.0);
        assert!((out[0] - 0.8).abs() < 1e-5 && (out[3] - 1.0).abs() < 1e-5, "{out:?}");
    }

    #[test]
    fn tint_swaps_colour_and_keeps_alpha() {
        let dst = solid([0.0, 0.0, 1.0, 0.3]);
        let out = tint(dst, [1.0, 0.0, 0.0], 1.0);
        assert!((out[0] - 1.0).abs() < 1e-5 && (out[2]).abs() < 1e-5, "{out:?}");
        assert!((out[3] - 0.3).abs() < 1e-5, "tint never touches alpha: {out:?}");
    }

    #[test]
    fn v3_lays_the_brush_colour() {
        let dst = solid([0.2, 0.4, 0.6, 1.0]);
        let out = lay(dst, [1.0, 0.0, 0.0, 1.0], 1.0);
        assert!((out[0] - 1.0).abs() < 1e-5 && out[1].abs() < 1e-5, "{out:?}");
    }

    #[test]
    fn a_deposit_builds_towards_the_ceiling() {
        let empty = [0.0, 0.0, 0.0, 0.0];
        let out = deposit(empty, empty, [1.0, 0.0, 0.0], 1.0, 0.5, 1.0);
        assert!(out[3] > 0.0 && out[3] <= 0.5, "one half-flow dab lands half: {out:?}");
        let full = deposit(empty, empty, [1.0, 0.0, 0.0], 1.0, 1.0, 1.0);
        assert!((full[3] - 1.0).abs() < 1e-5 && (full[0] - 1.0).abs() < 1e-5, "{full:?}");
    }

    #[test]
    fn a_deposit_never_paints_away_what_it_does_not_cover() {
        // The layer's own pixels come back through the base wherever the stroke has no reach.
        let under = [0.0, 0.0, 1.0, 1.0];
        let out = deposit(under, under, [1.0, 0.0, 0.0], 0.0, 1.0, 1.0);
        assert_eq!(out, under, "zero coverage deposits nothing");
    }

    #[test]
    fn a_bilinear_sample_sits_between_its_neighbours() {
        let px = vec![
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 0.0, 0.0, 1.0],
        ];
        let mid = sample(&px, 2, 2, 0.5, 0.0);
        assert!((mid[0] - 0.5).abs() < 1e-6, "{mid:?}");
        let edge = sample(&px, 2, 2, 9.0, 9.0);
        assert!((edge[0] - 1.0).abs() < 1e-6, "clamped at the edge: {edge:?}");
    }
}
