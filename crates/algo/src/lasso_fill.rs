//! C3's 柳叶笔 (lasso fill) geometry, restored from `LassoFillGeometry` /
//! `LassoFillMaskGPU.runInterlace`: points are cleaned at 0.75 px, the closed mask path
//! starts at the midpoint of the last and first points, every point is the control of a
//! quadratic to the midpoint with the next point, and the path closes back to that start.
//! The flattening tolerance is C3's 0.0625 px. Coverage is 8-bit, as C3 keeps its mask in R8.

use photocraft_geom::Rect;

/// C3's 柳叶笔 fill rule: `interlace` alternates on every crossing (even-odd), `expand` fills
/// every region reached from the first point outwards (a triangle fan).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LassoFillMode {
    Interlace,
    Expand,
}

impl LassoFillMode {
    pub fn from_name(name: &str) -> Self {
        match name {
            "expand" => Self::Expand,
            _ => Self::Interlace,
        }
    }
}

/// C3 `cleanedPoints`: points closer than this to the previous one are dropped.
const CLEAN_DISTANCE: f32 = 0.75;
/// C3's `flatteningTolerance`, in document pixels.
const FLATTENING_TOLERANCE: f32 = 0.0625;

/// Rasterized outline coverage clipped to a pixel rectangle.
#[derive(Clone, Debug)]
pub struct Coverage {
    area: Rect,
    width: usize,
    data: Vec<u8>,
}

impl Coverage {
    /// Rebuilds a coverage from already-rasterized pieces. The tile cache uses this on release
    /// to hand the exact previewed mask to the paint command instead of rasterizing again.
    pub fn from_parts(area: Rect, width: usize, data: Vec<u8>) -> Self {
        Self { area, width, data }
    }

    pub fn area(&self) -> Rect {
        self.area
    }
    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        if self.width == 0 { 0 } else { self.data.len() / self.width }
    }
    /// The coverage of pixel `(x, y)`, 0–1. Pixels outside the area are 0.
    pub fn at(&self, x: i32, y: i32) -> f32 {
        if x < self.area.x0 || y < self.area.y0 || x >= self.area.x1 || y >= self.area.y1 {
            return 0.0;
        }
        let i = (y - self.area.y0) as usize * self.width + (x - self.area.x0) as usize;
        f32::from(self.data[i]) / 255.0
    }
    pub fn data(&self) -> &[u8] {
        &self.data
    }
}

/// Builds the fill coverage for `points` (document pixels), clipped to `clip`. Returns `None`
/// when the outline has no area or lies outside the clip.
pub fn coverage(points: &[(f32, f32)], clip: Rect, mode: LassoFillMode) -> Option<Coverage> {
    if clip.is_empty() {
        return None;
    }
    let outline = outline(points, mode);
    if outline.len() < 3 {
        return None;
    }
    let full = bounds(&outline)?;
    coverage_of(&outline, full, clip, mode)
}

/// Rasterizes the same full-resolution outline into several clipped rectangles, flattening the
/// outline once. This is C3's tile cache rebuild: every tile is an exact document-pixel crop of
/// the one mask, not a lower-resolution approximation.
pub fn coverage_rects(points: &[(f32, f32)], clip: Rect, mode: LassoFillMode, rects: &[Rect]) -> Vec<Option<Coverage>> {
    if clip.is_empty() {
        return vec![None; rects.len()];
    }
    let outline = outline(points, mode);
    let Some(full) = (outline.len() >= 3).then(|| bounds(&outline)).flatten() else {
        return vec![None; rects.len()];
    };
    rects.iter().map(|&r| coverage_of(&outline, full, r.intersect(&clip), mode)).collect()
}

fn outline(points: &[(f32, f32)], mode: LassoFillMode) -> Vec<(f32, f32)> {
    match mode {
        LassoFillMode::Interlace => c3_path(points),
        LassoFillMode::Expand => cleaned(points),
    }
}

fn coverage_of(outline: &[(f32, f32)], full: Rect, clip: Rect, mode: LassoFillMode) -> Option<Coverage> {
    if outline.len() < 3 {
        return None;
    }
    let area = full.intersect(&clip);
    if area.is_empty() {
        return None;
    }
    let rule = match mode {
        LassoFillMode::Interlace => crate::selection::FillRule::EvenOdd,
        // The fan is the union of triangles from the first point; for an open outline that is
        // the same area as its non-zero closed polygon, without the even-odd holes.
        LassoFillMode::Expand => crate::selection::FillRule::NonZero,
    };
    let m = crate::selection::polygon_rule(outline, area, true, rule);
    let data = m.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8).collect();
    Some(Coverage { area, width: area.width() as usize, data })
}

/// C3 `cleanedPoints`: drops non-finite points and points closer than 0.75 px to the previous
/// one, and drops the last point when it lies closer than 0.75 px to the first.
fn cleaned(points: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(points.len());
    for &p in points {
        if !p.0.is_finite() || !p.1.is_finite() {
            continue;
        }
        if let Some(&last) = out.last() {
            let (dx, dy) = (p.0 - last.0, p.1 - last.1);
            if dx * dx + dy * dy < CLEAN_DISTANCE * CLEAN_DISTANCE {
                continue;
            }
        }
        out.push(p);
    }
    if let (Some(&first), Some(&last)) = (out.first(), out.last()) {
        let (dx, dy) = (first.0 - last.0, first.1 - last.1);
        if dx * dx + dy * dy < CLEAN_DISTANCE * CLEAN_DISTANCE {
            out.pop();
        }
    }
    out
}

/// Pixel bounds of the outline (floored/ceiled outward).
fn bounds(points: &[(f32, f32)]) -> Option<Rect> {
    let mut min = (f32::INFINITY, f32::INFINITY);
    let mut max = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &(x, y) in points {
        min = (min.0.min(x), min.1.min(y));
        max = (max.0.max(x), max.1.max(y));
    }
    if !min.0.is_finite() || !max.0.is_finite() {
        return None;
    }
    Some(Rect::new(min.0.floor() as i32, min.1.floor() as i32, max.0.ceil() as i32, max.1.ceil() as i32))
}

/// C3 `LassoFillMaskGPU.runInterlace`'s path, flattened for the CPU rasterizer.
///
/// ```text
/// move(mid(p[n-1], p[0]))
/// for i in 0..n: quad(control = p[i], end = mid(p[i], p[i+1]))
/// close
/// ```
fn c3_path(points: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let cleaned = cleaned(points);
    let n = cleaned.len();
    if n < 3 {
        return cleaned;
    }
    let mid = |a: (f32, f32), b: (f32, f32)| ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5);
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(n * 8);
    let mut current = mid(cleaned[n - 1], cleaned[0]);
    out.push(current);
    for i in 0..n {
        let control = cleaned[i];
        let end = mid(control, cleaned[(i + 1) % n]);
        flatten_quad(current, control, end, &mut out);
        current = end;
    }
    out
}

/// C3 `appendQuadraticEdges`: splits a quadratic until its second difference is within
/// 0.0625 px, then emits the chord. `from` is already in `out`.
fn flatten_quad(from: (f32, f32), control: (f32, f32), to: (f32, f32), out: &mut Vec<(f32, f32)>) {
    let error = (
        from.0 * 0.25 - control.0 * 0.5 + to.0 * 0.25,
        from.1 * 0.25 - control.1 * 0.5 + to.1 * 0.25,
    );
    if (error.0 * error.0 + error.1 * error.1).sqrt() <= FLATTENING_TOLERANCE {
        out.push(to);
        return;
    }
    let first_control = ((from.0 + control.0) * 0.5, (from.1 + control.1) * 0.5);
    let second_control = ((control.0 + to.0) * 0.5, (control.1 + to.1) * 0.5);
    let middle = ((first_control.0 + second_control.0) * 0.5, (first_control.1 + second_control.1) * 0.5);
    flatten_quad(from, first_control, middle, out);
    flatten_quad(middle, second_control, to, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(cx: f32, cy: f32, r: f32) -> [(f32, f32); 4] {
        [(cx - r, cy - r), (cx + r, cy - r), (cx + r, cy + r), (cx - r, cy + r)]
    }

    #[test]
    fn square_coverage_fills_inside() {
        let points = square(10.0, 10.0, 5.0);
        let clip = Rect::new(0, 0, 24, 24);
        let cov = coverage(&points, clip, LassoFillMode::Interlace).unwrap();
        assert_eq!(cov.area(), Rect::new(5, 5, 15, 15));
        assert!(cov.at(10, 10) > 0.99);
        assert_eq!(cov.at(4, 10), 0.0);
        assert_eq!(cov.at(10, 4), 0.0);
    }

    #[test]
    fn expand_fills_a_self_crossing_star_where_interlace_leaves_a_hole() {
        // A {5/2} star: the centre has winding number 2, so non-zero fills it and even-odd does not.
        let mut points = Vec::new();
        for k in 0..5 {
            let a = std::f32::consts::TAU * (2 * k) as f32 / 5.0 - std::f32::consts::FRAC_PI_2;
            points.push((10.0 + 8.0 * a.cos(), 10.0 + 8.0 * a.sin()));
        }
        let clip = Rect::new(0, 0, 20, 20);
        let interlace = coverage(&points, clip, LassoFillMode::Interlace).unwrap();
        let expand = coverage(&points, clip, LassoFillMode::Expand).unwrap();
        assert!(expand.at(10, 10) > 0.9, "expand fills the centre");
        assert!(interlace.at(10, 10) < 0.1, "interlace leaves the centre empty");
    }

    #[test]
    fn coverage_clips_to_the_clip_rect() {
        let points = square(10.0, 10.0, 9.0);
        let clip = Rect::new(0, 0, 12, 20);
        let cov = coverage(&points, clip, LassoFillMode::Interlace).unwrap();
        assert_eq!(cov.area(), Rect::new(1, 1, 12, 19));
        assert_eq!(cov.at(12, 10), 0.0);
    }
}
