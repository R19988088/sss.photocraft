//! Shared SIMD helpers for the mixing lane (V1 smudge, V2 SAI, V3 pickup) and colour deposit.
//!
//! Every helper works on 8-bit RGBA-in-f32 pixels (four channels, alpha last). One SIMD register
//! holds one channel plane of `S::F32_LANES` pixels after `load_planes`; the arithmetic keeps the
//! exact expression order of the scalar paths so both produce bit-identical pixels.

use pulp::Simd;

/// Load `4 * lanes` interleaved floats as four SIMD registers without deinterleaving.
#[inline(always)]
pub(crate) fn load_regs<S: Simd>(data: &[f32]) -> [S::f32s; 4] {
    let lanes = S::F32_LANES;
    let regs = S::as_simd_f32s(&data[..lanes * 4]).0;
    [regs[0], regs[1], regs[2], regs[3]]
}


/// Load `lanes` contiguous f32 values directly (natural lane order).
#[inline(always)]
pub(crate) fn load_plane_reg<S: Simd>(data: &[f32]) -> S::f32s {
    S::as_simd_f32s(&data[..S::F32_LANES]).0[0]
}

/// Store one channel-plane register back to contiguous f32 values (natural lane order).
#[inline(always)]
pub(crate) fn store_plane_reg<S: Simd>(out: &mut [f32], v: S::f32s) {
    S::as_mut_simd_f32s(&mut out[..S::F32_LANES]).0[0] = v;
}

/// The runtime SIMD pixel order: for a contiguous block of `lanes` memory pixels, plane lane `k`
/// corresponds to pixel `perm[k]`. Also returns the inverse map (`inv[pixel] = lane`) so a planar
/// buffer can be stored directly in SIMD lane order.
pub(crate) fn lane_layout() -> (usize, [usize; 16], [usize; 16]) {
    struct Probe;
    impl pulp::WithSimd for Probe {
        type Output = (usize, [usize; 16], [usize; 16]);
        #[inline(always)]
        fn with_simd<S: Simd>(self, simd: S) -> Self::Output {
            let lanes = S::F32_LANES;
            let perm = lane_perm(simd);
            let mut inv = [0usize; 16];
            for k in 0..lanes {
                inv[perm[k]] = k;
            }
            (lanes, perm, inv)
        }
    }
    pulp::Arch::new().dispatch(Probe)
}

/// Load `lanes` RGBA pixels into `[r, g, b, a]` channel planes.
#[inline(always)]
pub(crate) fn load_planes<S: Simd>(simd: S, data: &[f32]) -> [S::f32s; 4] {
    simd.deinterleave_shfl_f32s(load_regs::<S>(data))
}

/// Lane order of the deinterleave shuffle: lane `k` of a plane holds pixel `perm[k]` of the
/// memory run. Wider shuffles (AVX2's 256-bit lanes) permute pixels inside the register, so any
/// per-pixel value loaded straight from memory (a coverage row) must be gathered in this order.
#[inline(always)]
pub(crate) fn lane_perm<S: Simd>(simd: S) -> [usize; 16] {
    let lanes = S::F32_LANES;
    let mut id = [0.0f32; 64];
    for i in 0..lanes {
        id[i * 4] = i as f32;
    }
    let planes = load_planes(simd, &id[..lanes * 4]);
    let mut values = [0.0f32; 16];
    S::as_mut_simd_f32s(&mut values[..lanes]).0[0] = planes[0];
    let mut perm = [0usize; 16];
    for (k, slot) in perm.iter_mut().enumerate().take(lanes) {
        *slot = values[k].round() as usize;
    }
    perm
}

/// Load `lanes` per-pixel values from a flat row into the lane order of [`load_planes`].
#[inline(always)]
pub(crate) fn load_lanes<S: Simd>(src: &[f32], perm: &[usize; 16]) -> S::f32s {
    let lanes = S::F32_LANES;
    let mut tmp = [0.0f32; 16];
    let mask = lanes - 1;
    for (k, slot) in tmp.iter_mut().enumerate().take(lanes) {
        *slot = src[perm[k] & mask];
    }
    S::as_simd_f32s(&tmp[..lanes]).0[0]
}

/// Store `[r, g, b, a]` channel planes as `lanes` interleaved RGBA pixels.
#[inline(always)]
pub(crate) fn store_planes<S: Simd>(simd: S, out: &mut [f32], planes: [S::f32s; 4]) {
    let lanes = S::F32_LANES;
    let packed = simd.interleave_shfl_f32s(planes);
    let dst = S::as_mut_simd_f32s(&mut out[..lanes * 4]).0;
    dst[0] = packed[0];
    dst[1] = packed[1];
    dst[2] = packed[2];
    dst[3] = packed[3];
}

/// Four-corner bilinear interpolation of four interleaved pixel runs, with the scalar paths'
/// expression order `(a + (b - a) * fx) * gy + (c + (d - c) * fx) * fy`.
#[inline(always)]
fn bilinear_channel<S: Simd>(
    simd: S,
    a: S::f32s,
    b: S::f32s,
    c: S::f32s,
    d: S::f32s,
    fx: S::f32s,
    gy: S::f32s,
    fy: S::f32s,
) -> S::f32s {
    let ab = simd.add_f32s(a, simd.mul_f32s(simd.sub_f32s(b, a), fx));
    let cd = simd.add_f32s(c, simd.mul_f32s(simd.sub_f32s(d, c), fx));
    simd.add_f32s(simd.mul_f32s(ab, gy), simd.mul_f32s(cd, fy))
}

/// Four-corner bilinear interpolation of four interleaved pixel runs, with the scalar paths'
/// expression order `(a + (b - a) * fx) * gy + (c + (d - c) * fx) * fy`.
///
/// Written out per channel: `core::array::from_fn` produces a helper function that is not
/// inlined into AVX2 code and would turn every vector op into an out-of-line call.
/// Four-corner bilinear interpolation over contiguous interleaved pixel slices. Loads one
/// register at a time instead of keeping all sixteen corner registers live, and keeps the exact
/// scalar expression order `(a + (b - a) * fx) * gy + (c + (d - c) * fx) * fy`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn bilinear_slices<S: Simd>(
    simd: S,
    a: &[f32],
    b: &[f32],
    c: &[f32],
    d: &[f32],
    fx: S::f32s,
    gy: S::f32s,
    fy: S::f32s,
) -> [S::f32s; 4] {
    let lanes = S::F32_LANES;
    let span = lanes * 4;
    let (a, b, c, d) = (&a[..span], &b[..span], &c[..span], &d[..span]);
    let mut out = [simd.splat_f32s(0.0); 4];
    for (r, slot) in out.iter_mut().enumerate() {
        let off = r * lanes;
        let av = load_plane_reg::<S>(&a[off..off + lanes]);
        let bv = load_plane_reg::<S>(&b[off..off + lanes]);
        let cv = load_plane_reg::<S>(&c[off..off + lanes]);
        let dv = load_plane_reg::<S>(&d[off..off + lanes]);
        let left = simd.add_f32s(av, simd.mul_f32s(simd.sub_f32s(bv, av), fx));
        let right = simd.add_f32s(cv, simd.mul_f32s(simd.sub_f32s(dv, cv), fx));
        *slot = simd.add_f32s(simd.mul_f32s(left, gy), simd.mul_f32s(right, fy));
    }
    out
}

#[inline(always)]
pub(crate) fn bilinear_regs<S: Simd>(
    simd: S,
    a: [S::f32s; 4],
    b: [S::f32s; 4],
    c: [S::f32s; 4],
    d: [S::f32s; 4],
    fx: S::f32s,
    gy: S::f32s,
    fy: S::f32s,
) -> [S::f32s; 4] {
    [
        bilinear_channel(simd, a[0], b[0], c[0], d[0], fx, gy, fy),
        bilinear_channel(simd, a[1], b[1], c[1], d[1], fx, gy, fy),
        bilinear_channel(simd, a[2], b[2], c[2], d[2], fx, gy, fy),
        bilinear_channel(simd, a[3], b[3], c[3], d[3], fx, gy, fy),
    ]
}

/// Longest run `[start, end)` of a per-column bilinear table ([`crate::transport::axis_table`])
/// where the taps are a linear ramp: `first(x) = first(start) + (x - start) * 4`,
/// `second = first + 4` and the fraction is constant. Those columns can be sampled as contiguous
/// SIMD loads with a fixed interpolation weight; everything else (clamped borders) stays scalar.
pub(crate) fn linear_x_run(cols: &[(usize, usize, f32)]) -> (usize, usize) {
    let len = cols.len();
    let mut best = (0usize, 0usize);
    let mut start = 0usize;
    let mut valid = false;
    for i in 0..len {
        let unit = cols[i].1 == cols[i].0 + 4;
        let extends = valid && i > start && unit && cols[i].0 == cols[i - 1].0 + 4 && cols[i].2 == cols[start].2;
        if extends {
            continue;
        }
        if valid && i - start > best.1 - best.0 {
            best = (start, i);
        }
        if unit {
            start = i;
            valid = true;
        } else {
            valid = false;
            start = i + 1;
        }
    }
    if valid && len - start > best.1 - best.0 {
        best = (start, len);
    }
    best
}

#[cfg(test)]
mod tests {
    use super::{lane_perm, linear_x_run, load_lanes, load_planes, store_planes};

    struct Probe;
    impl pulp::WithSimd for Probe {
        type Output = ();
        fn with_simd<S: pulp::Simd>(self, simd: S) {
            let lanes = S::F32_LANES;
            let perm = lane_perm(simd);
            // `load_planes` lane k must be pixel `perm[k]` of the memory run.
            let data: Vec<f32> = (0..(lanes * 4) as u32).map(|v| v as f32).collect();
            let planes = load_planes(simd, &data);
            for (k, &p) in perm.iter().enumerate().take(lanes) {
                assert!(p < lanes, "perm entry {k} out of range: {p}");
                for c in 0..4 {
                    let mut buf = [0.0f32; 16];
                    S::as_mut_simd_f32s(&mut buf[..lanes]).0[0] = planes[c];
                    assert_eq!(buf[k], data[p * 4 + c], "plane {c} lane {k}");
                }
            }
            // A flat row gathered with the same table lines up with the planes lane for lane.
            let cov: Vec<f32> = (0..lanes as u32).map(|v| 10.0 + v as f32).collect();
            let shared = load_lanes::<S>(&cov, &perm);
            let mut buf = [0.0f32; 16];
            S::as_mut_simd_f32s(&mut buf[..lanes]).0[0] = shared;
            for (k, &p) in perm.iter().enumerate().take(lanes) {
                assert_eq!(buf[k], cov[p], "cov lane {k}");
            }
            // And the deinterleave/interleave pair round-trips the memory run exactly.
            let mut out = vec![0.0f32; lanes * 4];
            store_planes(simd, &mut out, planes);
            assert_eq!(out, data);
        }
    }

    #[test]
    fn simd_lane_permutation_is_consistent() {
        let _ = (load_planes::<pulp::Scalar>, store_planes::<pulp::Scalar>);
        pulp::Arch::new().dispatch(Probe);
    }

    #[test]
    fn linear_run_finds_the_interior_ramp() {
        // low clamp (first constant, fx 0), interior ramp, high clamp.
        let cols = vec![
            (0, 4, 0.0),
            (0, 4, 0.0),
            (0, 4, 0.25),
            (4, 8, 0.25),
            (8, 12, 0.25),
            (12, 16, 0.25),
            (16, 16, 0.0),
            (16, 16, 0.0),
        ];
        assert_eq!(linear_x_run(&cols), (2, 6));
        assert_eq!(linear_x_run(&[(0, 4, 0.5), (4, 8, 0.5)]), (0, 2));
        assert_eq!(linear_x_run(&[(0, 0, 0.0), (0, 0, 0.0)]), (0, 0));
    }
}
/// Rows per parallel task: one chunk per available Rayon worker (at least one). Splitting a dab
/// into many tiny bands costs more in scheduling than it gains in load balance, while one equal
/// band per worker keeps every thread busy for the same time.
#[inline]
pub(crate) fn row_band(rows: usize) -> usize {
    let _ = rayon::current_num_threads();
    rows.min(16).max(1)
}