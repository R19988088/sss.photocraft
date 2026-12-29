//! Brush Stroke effect maps: the layer's outline painted with a real brush preset
//! (`photocraft_paint`), rendered once into coverage maps reused by the GPU and CPU compositors.

use std::collections::HashMap;

use photocraft_color::PixelFormat;
use photocraft_doc::{BrushStrokeFx, StrokePosition};
use photocraft_geom::Rect;
use photocraft_paint::{BrushSettings, Pattern, PatternStyle, StrokePoint, Texture, TipShape, render_stroke};
use photocraft_raster::Surface;

use crate::effects::brush_stroke_widths;

/// Coverage maps `[outside, inside]` of a Brush Stroke over `out` (inside `region`), both
/// row-major `out.width() * out.height()`. A map is empty when that side's width is zero.
/// `shape` is the layer's shape alpha over `region`, row-major.
pub fn brush_stroke_maps(b: &BrushStrokeFx, shape: &[f32], region: Rect, out: Rect) -> [Vec<f32>; 2] {
    let (rw, rh) = (region.width(), region.height());
    let (w, h) = (out.width(), out.height());
    if w <= 0 || h <= 0 || rw <= 0 || rh <= 0 || shape.len() != (rw * rh) as usize {
        return [Vec::new(), Vec::new()];
    }
    let (in_w, out_w) = brush_stroke_widths(b);
    let want = [out_w > 0.0, in_w > 0.0];
    if !want[0] && !want[1] {
        return [Vec::new(), Vec::new()];
    }
    let mut brush = settings(b);
    let size = if b.size.is_finite() { b.size.clamp(0.0, 500.0) } else { 0.0 };
    brush.size = size.max(0.01);
    let reach = (size * 2.0 + 8.0).ceil() as i32;
    let trace = out.inflate(reach).intersect(&region);
    let contours = if trace.is_empty() { Vec::new() } else { contours(shape, region, trace) };
    if contours.is_empty() {
        return [want[0].then(|| vec![0.0; (w * h) as usize]).unwrap_or_default(), want[1].then(|| vec![0.0; (w * h) as usize]).unwrap_or_default()];
    }
    let offset = match b.position {
        StrokePosition::Center => 0.0,
        _ => size * 0.5,
    };
    let mut maps = [Vec::new(), Vec::new()];
    for side in 0..2 {
        if !want[side] {
            continue;
        }
        let mut surf = Surface::new(PixelFormat::RGBA32F);
        for chain in &contours {
            let pts = offset_path(chain, shape, region, offset, b.position == StrokePosition::Outside, b.position == StrokePosition::Center);
            if pts.len() < 2 {
                continue;
            }
            for run in local_runs(&pts, out.inflate(reach)) {
                if run.len() < 2 {
                    continue;
                }
                let pts: Vec<StrokePoint> = run.into_iter().map(|(x, y)| StrokePoint::new(f64::from(x), f64::from(y), 1.0)).collect();
                render_stroke(&mut surf, &brush, &pts, None, false, 1.0);
            }
        }
        let px = surf.read_region(out);
        let mut m = vec![0.0f32; (w * h) as usize];
        for (dst, p) in m.iter_mut().zip(px.chunks_exact(4)) {
            *dst = p[3].clamp(0.0, 1.0);
        }
        maps[side] = m;
    }
    maps
}

/// The brush preset snapshot stored on the effect, or a procedural round tip matching the
/// legacy hardness / grain / spacing values when the document has none.
fn settings(b: &BrushStrokeFx) -> BrushSettings {
    let mut brush = b.brush_data.as_ref().and_then(|v| serde_json::from_value::<BrushSettings>(v.clone()).ok()).unwrap_or_else(|| {
        let mut x = BrushSettings::default();
        x.hardness = if b.hardness.is_finite() { b.hardness.clamp(0.0, 1.0) } else { 1.0 };
        x.spacing = if b.spacing.is_finite() { b.spacing.clamp(0.01, 1.0) } else { 0.25 };
        if b.grain.is_finite() && b.grain > 0.0 {
            x.texture = Texture {
                enabled: true,
                pattern: Pattern::Procedural { style: PatternStyle::Paper, size: 128, seed: 3 },
                depth: b.grain.clamp(0.0, 1.0) * 0.7,
                ..Default::default()
            };
        }
        x
    });
    brush.tip = match brush.tip {
        TipShape::Round => TipShape::Round,
        tip => tip,
    };
    brush.color = [1.0, 1.0, 1.0, 1.0];
    brush.background = [1.0, 1.0, 1.0, 1.0];
    brush.erase = false;
    brush.mode = photocraft_color::BlendMode::Normal;
    brush.pattern_enabled = false;
    brush.sampled_pattern = None;
    brush.color_dynamics.enabled = false;
    brush.pigment = None;
    brush.canvas_material = None;
    brush.contour = None;
    brush.pose.enabled = false;
    brush.opacity = 1.0;
    // A stroke effect covers its tip once, not a pressure build-up: keep flow at full while
    // preserving the preset's spacing, tip bitmap, roundness, angle, scatter and texture.
    if brush.build_up {
        brush.flow = 1.0;
    }
    brush
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Edge {
    H(i32, i32),
    V(i32, i32),
}

fn edge_pos(e: Edge, at: impl Fn(i32, i32) -> f32, level: f32, region: Rect) -> (f32, f32) {
    match e {
        Edge::H(x, y) => {
            let a = at(x, y);
            let b = at(x + 1, y);
            let t = if (b - a).abs() < 1e-6 { 0.5 } else { ((level - a) / (b - a)).clamp(0.0, 1.0) };
            (region.x0 as f32 + x as f32 + 0.5 + t, region.y0 as f32 + y as f32 + 0.5)
        }
        Edge::V(x, y) => {
            let a = at(x, y);
            let b = at(x, y + 1);
            let t = if (b - a).abs() < 1e-6 { 0.5 } else { ((level - a) / (b - a)).clamp(0.0, 1.0) };
            (region.x0 as f32 + x as f32 + 0.5, region.y0 as f32 + y as f32 + 0.5 + t)
        }
    }
}

/// Marching-squares iso-contours at alpha 0.5, linked into polylines in document coordinates.
fn contours(shape: &[f32], region: Rect, window: Rect) -> Vec<Vec<(f32, f32)>> {
    let (w, h) = (region.width() as i32, region.height() as i32);
    let level = 0.5f32;
    let at = |x: i32, y: i32| -> f32 { shape[(y * w + x) as usize] };
    let mut adj: HashMap<Edge, Vec<Edge>> = HashMap::new();
    let mut link = |a: Edge, b: Edge| {
        adj.entry(a).or_default().push(b);
        adj.entry(b).or_default().push(a);
    };
    let x0 = (window.x0 - region.x0).max(0);
    let y0 = (window.y0 - region.y0).max(0);
    let x1 = (window.x1 - region.x0).min(w - 1);
    let y1 = (window.y1 - region.y0).min(h - 1);
    for y in y0..y1 {
        for x in x0..x1 {
            let a00 = at(x, y) >= level;
            let a10 = at(x + 1, y) >= level;
            let a11 = at(x + 1, y + 1) >= level;
            let a01 = at(x, y + 1) >= level;
            let top = Edge::H(x, y);
            let right = Edge::V(x + 1, y);
            let bottom = Edge::H(x, y + 1);
            let left = Edge::V(x, y);
            let sides: [(bool, Edge); 4] = [(a00 != a10, top), (a10 != a11, right), (a01 != a11, bottom), (a00 != a01, left)];
            let cross: Vec<Edge> = sides.iter().filter_map(|&(c, e)| c.then_some(e)).collect();
            match cross.len() {
                2 => link(cross[0], cross[1]),
                4 => {
                    let center = (at(x, y) + at(x + 1, y) + at(x + 1, y + 1) + at(x, y + 1)) * 0.25 >= level;
                    if center {
                        link(top, right);
                        link(bottom, left);
                    } else {
                        link(top, left);
                        link(right, bottom);
                    }
                }
                _ => {}
            }
        }
    }
    let mut visited: HashMap<Edge, bool> = HashMap::new();
    let mut out = Vec::new();
    let pos = |e: Edge| edge_pos(e, at, level, region);
    let walk = |start: Edge, adj: &HashMap<Edge, Vec<Edge>>, visited: &mut HashMap<Edge, bool>, pos: &dyn Fn(Edge) -> (f32, f32)| -> Vec<(f32, f32)> {
        let mut pts = vec![pos(start)];
        visited.insert(start, true);
        let mut cur = start;
        loop {
            let next = adj.get(&cur).and_then(|ns| ns.iter().copied().find(|n| !visited.contains_key(n)));
            let Some(n) = next else { break };
            visited.insert(n, true);
            pts.push(pos(n));
            cur = n;
        }
        pts
    };
    let starts: Vec<Edge> = adj.iter().filter(|(_, ns)| ns.len() == 1).map(|(&e, _)| e).collect();
    for s in starts {
        if visited.contains_key(&s) {
            continue;
        }
        let p = walk(s, &adj, &mut visited, &pos);
        if p.len() >= 2 {
            out.push(p);
        }
    }
    let remaining: Vec<Edge> = adj.keys().copied().filter(|e| !visited.contains_key(e)).collect();
    for s in remaining {
        if visited.contains_key(&s) {
            continue;
        }
        let mut p = walk(s, &adj, &mut visited, &pos);
        if p.len() >= 3 {
            // Closed loop: close it explicitly.
            let first = p[0];
            p.push(first);
            out.push(p);
        }
    }
    out
}

fn sample_shape(shape: &[f32], region: Rect, x: f32, y: f32) -> f32 {
    let w = region.width() as i32;
    let h = region.height() as i32;
    let fx = (x - region.x0 as f32 - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (y - region.y0 as f32 - 0.5).clamp(0.0, (h - 1) as f32);
    let x0 = fx.floor() as i32;
    let y0 = fy.floor() as i32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let g = |xx: i32, yy: i32| shape[(yy * w + xx) as usize];
    let a = g(x0, y0) * (1.0 - tx) + g(x1, y0) * tx;
    let b = g(x0, y1) * (1.0 - tx) + g(x1, y1) * tx;
    a * (1.0 - ty) + b * ty
}

/// Offsets a contour along its normal (inward / outward) and returns the brush centre path.
fn offset_path(chain: &[(f32, f32)], shape: &[f32], region: Rect, offset: f32, outside: bool, center: bool) -> Vec<(f32, f32)> {
    if center || offset <= 0.0 {
        return chain.to_vec();
    }
    // Normal of segment direction: (-dy, dx). Pick the sign that points into the shape.
    let mut sign = 1.0f32;
    for s in chain.windows(2) {
        let (dx, dy) = (s[1].0 - s[0].0, s[1].1 - s[0].1);
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-4 {
            continue;
        }
        let nx = -dy / len;
        let ny = dx / len;
        let mx = (s[0].0 + s[1].0) * 0.5;
        let my = (s[0].1 + s[1].1) * 0.5;
        let p = sample_shape(shape, region, mx + nx * 1.5, my + ny * 1.5);
        let q = sample_shape(shape, region, mx - nx * 1.5, my - ny * 1.5);
        sign = if p >= q { 1.0 } else { -1.0 };
        break;
    }
    let dir = if outside { -sign } else { sign };
    let n = chain.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let prev = if i == 0 { if chain[n - 1] == chain[0] && n > 2 { chain[n - 2] } else { chain[0] } } else { chain[i - 1] };
        let cur = chain[i];
        let next = if i + 1 == n { if chain[n - 1] == chain[0] && n > 2 { chain[1] } else { chain[n - 1] } } else { chain[i + 1] };
        let mut nx = 0.0f32;
        let mut ny = 0.0f32;
        for (a, b) in [(prev, cur), (cur, next)] {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = (dx * dx + dy * dy).sqrt();
            if len > 1e-5 {
                nx += -dy / len;
                ny += dx / len;
            }
        }
        let len = (nx * nx + ny * ny).sqrt();
        if len < 1e-5 {
            nx = 0.0;
            ny = 0.0;
        } else {
            nx /= len;
            ny /= len;
        }
        out.push((cur.0 + nx * dir * offset, cur.1 + ny * dir * offset));
    }
    out
}





/// Parts of a contour polyline whose segments can touch `area` (a damage window grown by the
/// brush reach), so a small edit doesn't re-stamp a long outline.
fn local_runs(pts: &[(f32, f32)], area: Rect) -> Vec<Vec<(f32, f32)>> {
    let (ax0, ay0, ax1, ay1) = (area.x0 as f32, area.y0 as f32, area.x1 as f32, area.y1 as f32);
    let mut runs: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut cur: Vec<(f32, f32)> = Vec::new();
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let near = a.0.max(b.0) >= ax0 && a.0.min(b.0) <= ax1 && a.1.max(b.1) >= ay0 && a.1.min(b.1) <= ay1;
        if near {
            if cur.is_empty() {
                cur.push(a);
            }
            cur.push(b);
        } else if !cur.is_empty() {
            runs.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        runs.push(cur);
    }
    runs
}
