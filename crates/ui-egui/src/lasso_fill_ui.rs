//! C3's 柳叶笔 (Lasso Fill) input, commit and drag preview.
//!
//! The gesture is an ordinary [`Drag`](crate::canvas::Drag) of [`Tool::LassoFill`]: the press
//! starts it, moves append points every 4 document pixels (C3's mask sampling step), and the
//! release rasterizes the outline and runs `paint.lassoFill`. While dragging, the fill is kept
//! in C3-style 128 px tiles at full document resolution, and only the tiles the growing outline
//! touches are re-rasterized and re-uploaded. The preview is left in place until the command
//! has painted, so the release never removes the fill for a frame.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};

use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use photocraft_paint::rng::{rand_signed, stream};

use photocraft_geom::Rect;

use crate::PhotocraftApp;
use crate::canvas::{Drag, ViewXform, paint_target};
use crate::state::Tool;

/// C3 keeps the live mask in 128×128 R8 tiles and only uploads the tiles the growing outline
/// touched. The preview below is the same cache at document resolution: each tile is a crop of
/// the exact coverage the commit paints, never a downscaled texture.
const TILE: i32 = 128;
/// Rebuild the preview at most this often (seconds). One tile job is in flight at a time, so a
/// slow long outline naturally coalesces instead of queueing full-canvas previews.
const PREVIEW_INTERVAL: f64 = 0.016;

/// One stroke, one colour: C3 jitters the colour at the press and keeps it for the whole fill.
static NEXT_LASSO_SEED: AtomicU64 = AtomicU64::new(1);

/// C3's `webUILassoFillJitteredColor`: hue ±180°, saturation ±45 and value ±35 (of 255),
/// scaled by the jitter strength. The engine's `colorJitter` applies the same formula, so the
/// resolved colour here is passed to it with jitter 0.
pub(crate) fn jittered_color(c: [f32; 4], amount: f32, seed: u64) -> [f32; 4] {    if amount <= 0.0 {
        return c;
    }
    let [h, s, v] = rgb_to_hsv([c[0], c[1], c[2]]);
    let dh = rand_signed(seed, 0, stream::HUE) * 0.5 * amount;
    let ds = rand_signed(seed, 0, stream::SAT) * (45.0 / 255.0) * amount;
    let dv = rand_signed(seed, 0, stream::BRIGHT) * (35.0 / 255.0) * amount;
    let [r, g, b] = hsv_to_rgb(h + dh, (s + ds).clamp(0.0, 1.0), (v + dv).clamp(0.0, 1.0));
    [r, g, b, c[3]]
}

/// Resolves one stroke's jittered colour; the seed advances for every new lasso.
pub(crate) fn next_stroke_color(c: [f32; 4], jitter_percent: f32) -> [f32; 4] {
    let seed = NEXT_LASSO_SEED.fetch_add(1, Ordering::Relaxed);
    jittered_color(c, (jitter_percent / 100.0).clamp(0.0, 1.0), seed)
}

fn rgb_to_hsv(c: [f32; 3]) -> [f32; 3] {
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    let d = mx - mn;
    let h = if d <= 0.0 {
        0.0
    } else if mx == c[0] {
        ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if mx == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    } / 6.0;
    [h, if mx > 0.0 { d / mx } else { 0.0 }, mx]
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h6 = h.rem_euclid(1.0) * 6.0;
    let i = h6.floor();
    let f = h6 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match i as i32 {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct TileKey(i32, i32);

struct PreviewTile {
    texture: Option<TextureHandle>,
    cov: photocraft_algo::lasso_fill::Coverage,
}

struct PreviewJob {
    id: u64,
    points: Vec<(f32, f32)>,
    clip: Rect,
    mode: photocraft_algo::lasso_fill::LassoFillMode,
    tiles: Vec<(TileKey, Rect)>,
}

struct PreviewResult {
    id: u64,
    points: Vec<(f32, f32)>,
    mode: photocraft_algo::lasso_fill::LassoFillMode,
    updates: Vec<(TileKey, Option<photocraft_algo::lasso_fill::Coverage>)>,
}

/// C3's live mask cache: one document-resolution texture for every 128 px tile the lasso has
/// touched. Only tiles whose outline changed are rebuilt; the rest stay resident.
pub(crate) struct PreviewState {
    tiles: HashMap<TileKey, PreviewTile>,
    /// The outline the cached tiles were built from. The next job diffs against this, not the
    /// latest pointer position, so a dropped job never leaves a stale hole behind.
    cached_points: Vec<(f32, f32)>,
    cached_mode: Option<photocraft_algo::lasso_fill::LassoFillMode>,
    last: f64,
    jobs: Option<Sender<PreviewJob>>,
    results: Option<Receiver<PreviewResult>>,
    next_id: u64,
    pending: u64,
    requested: u64,
}

impl Default for PreviewState {
    fn default() -> Self {
        Self {
            tiles: HashMap::new(),
            cached_points: Vec::new(),
            cached_mode: None,
            last: 0.0,
            jobs: None,
            results: None,
            next_id: 0,
            pending: 0,
            requested: 0,
        }
    }
}

impl PreviewState {
    pub(crate) fn clear(&mut self) {
        self.tiles.clear();
        self.cached_points.clear();
        self.cached_mode = None;
        self.pending = 0;
        self.requested = 0;
    }

    fn ensure_worker(&mut self) {
        if self.jobs.is_some() {
            return;
        }
        let (job_tx, job_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("lasso-fill-preview".into()).spawn(move || {
            while let Ok(job) = job_rx.recv() {
                if result_tx.send(build_preview(job)).is_err() {
                    break;
                }
            }
        });
        if spawned.is_ok() {
            self.jobs = Some(job_tx);
            self.results = Some(result_rx);
        }
    }

    /// Merges completed tile updates into the cache. A result for an older outline is ignored;
    /// the next job diffs from the last result actually installed.
    fn poll(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.results else {
            return;
        };
        while let Ok(result) = rx.try_recv() {
            if result.id != self.pending {
                continue;
            }
            self.pending = 0;
            for (key, cov) in result.updates {
                match cov {
                    Some(cov) => {
                        let texture = tile_texture(ctx, key, &cov);
                        self.tiles.insert(key, PreviewTile { texture: Some(texture), cov });
                    }
                    None => {
                        self.tiles.remove(&key);
                    }
                }
            }
            self.cached_points = result.points;
            self.cached_mode = Some(result.mode);
            ctx.request_repaint();
        }
    }

    /// Finishes the cache for the last pointer position, then assembles the exact full-document
    /// mask the preview was showing. On release only the final dirty tiles are rasterized; a long
    /// lasso never re-runs its whole bounding box, and the paint command consumes this same mask.
    fn finalize(&mut self, points: &[(f32, f32)], clip: Rect, mode: photocraft_algo::lasso_fill::LassoFillMode) -> Option<photocraft_algo::lasso_fill::Coverage> {
        if self.cached_mode != Some(mode) || self.cached_points.len() < 3 || points.len() < self.cached_points.len() {
            self.tiles.clear();
            self.cached_points.clear();
            self.cached_mode = Some(mode);
        }
        let dirty = if self.cached_points.len() < 3 { all_tiles(points, clip) } else { dirty_tiles(&self.cached_points, points, clip) };
        if !dirty.is_empty() {
            let rects: Vec<Rect> = dirty.iter().map(|&k| tile_rect(k, clip)).collect();
            let coverage = photocraft_algo::lasso_fill::coverage_rects(points, clip, mode, &rects);
            for (key, cov) in dirty.into_iter().zip(coverage) {
                if let Some(cov) = cov {
                    let texture = self.tiles.get(&key).and_then(|t| t.texture.clone());
                    self.tiles.insert(key, PreviewTile { texture, cov });
                } else {
                    self.tiles.remove(&key);
                }
            }
        }
        self.cached_points = points.to_vec();
        self.cached_mode = Some(mode);
        let width = (clip.x1 - clip.x0) as usize;
        let height = (clip.y1 - clip.y0) as usize;
        if width == 0 || height == 0 || self.tiles.is_empty() {
            return None;
        }
        let mut data = vec![0u8; width * height];
        for tile in &self.tiles {
            let area = tile.1.cov.area();
            let w = tile.1.cov.width();
            let src = tile.1.cov.data();
            let dst_x = (area.x0 - clip.x0) as usize;
            let dst_y = (area.y0 - clip.y0) as usize;
            for row in 0..tile.1.cov.height() {
                let dst = (dst_y + row) * width + dst_x;
                data[dst..dst + w].copy_from_slice(&src[row * w..(row + 1) * w]);
            }
        }
        Some(photocraft_algo::lasso_fill::Coverage::from_parts(clip, width, data))
    }
}

fn tile_texture(ctx: &egui::Context, key: TileKey, cov: &photocraft_algo::lasso_fill::Coverage) -> TextureHandle {
    let (w, h) = (cov.width(), cov.height());
    let mut image = ColorImage::new([w, h], vec![Color32::TRANSPARENT; w * h]);
    let area = cov.area();
    for y in 0..h {
        for x in 0..w {
            image.pixels[y * w + x] =
                Color32::from_white_alpha((cov.at(area.x0 + x as i32, area.y0 + y as i32) * 255.0).round() as u8);
        }
    }
    ctx.load_texture(format!("lasso-fill-tile-{}-{}", key.0, key.1), image, TextureOptions::LINEAR)
}

/// Rasterizes only the requested tiles from one flattened outline, all at full document
/// resolution. Returned `None` means a previously occupied tile became empty.
fn build_preview(job: PreviewJob) -> PreviewResult {
    let rects: Vec<Rect> = job.tiles.iter().map(|&(_, r)| r).collect();
    let coverage = photocraft_algo::lasso_fill::coverage_rects(&job.points, job.clip, job.mode, &rects);
    let updates = job.tiles.into_iter().map(|(key, _)| key).zip(coverage).collect();
    PreviewResult { id: job.id, points: job.points, mode: job.mode, updates }
}

/// Rebuilds only the tiles affected by the points appended since the cached outline. This is the
/// difference from C3's first implementation: a long stroke no longer re-rasterizes its whole
/// bounding box every sample, and no preview texture is ever downscaled.
pub(crate) fn prepare(app: &mut PhotocraftApp, ctx: &egui::Context) {
    app.lasso_fill_preview.poll(ctx);
    let (points, mode) = match app.drag.as_ref().filter(|d| d.tool == Tool::LassoFill) {
        Some(d) => (
            d.points.iter().map(|p| (p[0] as f32, p[1] as f32)).collect::<Vec<_>>(),
            photocraft_algo::lasso_fill::LassoFillMode::from_name(&app.ui.tool_options.lasso_fill_mode),
        ),
        None => {
            app.lasso_fill_preview.clear();
            return;
        }
    };
    if points.len() < 3 {
        app.lasso_fill_preview.clear();
        return;
    }
    let Some(st) = app.session.active() else {
        app.lasso_fill_preview.clear();
        return;
    };
    let clip = st.doc.bounds();
    let state = &mut app.lasso_fill_preview;
    if state.pending != 0 {
        ctx.request_repaint();
        return;
    }
    let reset = state.cached_mode != Some(mode) || state.cached_points.len() < 3 || points.len() < state.cached_points.len();
    if reset {
        state.tiles.clear();
        state.cached_points.clear();
        state.cached_mode = Some(mode);
    }
    let key = outline_key(&points, mode);
    if state.requested == key && !state.tiles.is_empty() {
        return;
    }
    let now = ctx.input(|i| i.time);
    if !state.tiles.is_empty() && now - state.last < PREVIEW_INTERVAL {
        return;
    }
    let dirty = if state.cached_points.len() < 3 {
        all_tiles(&points, clip)
    } else {
        dirty_tiles(&state.cached_points, &points, clip)
    };
    if dirty.is_empty() {
        return;
    }
    let tiles: Vec<(TileKey, Rect)> = dirty.iter().map(|&k| (k, tile_rect(k, clip))).collect();
    state.ensure_worker();
    let Some(tx) = &state.jobs else {
        state.clear();
        return;
    };
    let job_id = state.next_id.wrapping_add(1);
    state.next_id = job_id;
    let job = PreviewJob { id: job_id, points, clip, mode, tiles };
    if tx.send(job).is_err() {
        state.jobs = None;
        state.results = None;
        state.clear();
        return;
    }
    state.pending = job_id;
    state.requested = key;
    state.last = now;
    ctx.request_repaint();
}

/// Hashes the outline so an unchanged outline doesn't rebuild the texture every frame.
fn outline_key(points: &[(f32, f32)], mode: photocraft_algo::lasso_fill::LassoFillMode) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    points.len().hash(&mut h);
    for &(x, y) in points {
        x.to_bits().hash(&mut h);
        y.to_bits().hash(&mut h);
    }
    (mode == photocraft_algo::lasso_fill::LassoFillMode::Expand).hash(&mut h);
    h.finish()
}

fn tile_rect(key: TileKey, clip: Rect) -> Rect {
    Rect::new((key.0 * TILE).max(clip.x0), (key.1 * TILE).max(clip.y0), ((key.0 + 1) * TILE).min(clip.x1), ((key.1 + 1) * TILE).min(clip.y1))
}

fn all_tiles(points: &[(f32, f32)], clip: Rect) -> Vec<TileKey> {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &(x, y) in points {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    let mut out = HashSet::new();
    add_rect(&mut out, Rect::new(x0.floor() as i32 - 4, y0.floor() as i32 - 4, x1.ceil() as i32 + 4, y1.ceil() as i32 + 4), clip);
    let mut keys: Vec<TileKey> = out.into_iter().collect();
    keys.sort_by_key(|k| (k.1, k.0));
    keys
}

/// Tiles whose raster can change when the outline grows. Adding a point only edits the segment
/// at the tail and the closing edge between the last and first points; the closed loop's other
/// edges are unchanged. Mark those paths, plus the first curve whose start midpoint moved.
fn dirty_tiles(cached: &[(f32, f32)], points: &[(f32, f32)], clip: Rect) -> Vec<TileKey> {
    let mut set = HashSet::new();
    let first = points[0];
    let second = points[1];
    let last = *points.last().unwrap();
    let previous = *cached.last().unwrap();
    for p in [first, second, last, previous] {
        add_point(&mut set, p, 4, clip);
    }
    // First curve: start = mid(last, first) moves with every new point.
    add_segment(&mut set, first, second, 3, clip);
    // The symmetric difference between the cached closed outline and the new one is the polygon
    // first → previous → every new point → last. Mark its interior, not just the two closing
    // edges, or a fast append can leave a stale hole in the middle of the newly filled wedge.
    let mut changed: Vec<(f32, f32)> = Vec::with_capacity(points.len() - cached.len() + 2);
    changed.push(first);
    changed.push(previous);
    changed.extend_from_slice(&points[cached.len()..]);
    add_region(&mut set, &changed, clip);
    add_segment(&mut set, previous, first, 3, clip);
    add_segment(&mut set, last, first, 3, clip);
    // New tail segments (the input appends every 4 document pixels).
    for i in cached.len()..points.len() {
        add_segment(&mut set, points[i - 1], points[i], 3, clip);
    }
    let mut keys: Vec<TileKey> = set.into_iter().collect();
    keys.sort_by_key(|k| (k.1, k.0));
    keys
}

fn add_point(set: &mut HashSet<TileKey>, p: (f32, f32), margin: i32, clip: Rect) {
    add_rect(set, Rect::new(p.0 as i32 - margin, p.1 as i32 - margin, p.0 as i32 + margin + 1, p.1 as i32 + margin + 1), clip);
}

/// Samples the segment densely enough that every tile it crosses is marked, including a tile it
/// only grazes by the antialiasing margin.
fn add_segment(set: &mut HashSet<TileKey>, a: (f32, f32), b: (f32, f32), margin: i32, clip: Rect) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt();
    let steps = (len / 4.0).ceil().max(1.0) as usize;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        add_point(set, (a.0 + dx * t, a.1 + dy * t), margin, clip);
    }
}

/// Marks every tile crossed by the polygon's scanlines. Horizontally this spans the polygon's
/// widest crossing, so no interior tile is left on an old cached value. A thin, long wedge costs
/// one short span per scanline rather than samples over its whole bounding box.
fn add_region(set: &mut HashSet<TileKey>, polygon: &[(f32, f32)], clip: Rect) {
    if polygon.len() < 3 {
        return;
    }
    let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
    for &(_, y) in polygon {
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let y0 = (min_y.floor() as i32).max(clip.y0);
    let y1 = (max_y.ceil() as i32).min(clip.y1);
    for y in (y0..y1).step_by(4) {
        let sy = y as f32 + 0.5;
        let mut xs: Vec<f32> = Vec::new();
        for i in 0..polygon.len() {
            let a = polygon[i];
            let b = polygon[(i + 1) % polygon.len()];
            if (a.1 <= sy && b.1 > sy) || (b.1 <= sy && a.1 > sy) {
                xs.push(a.0 + (sy - a.1) / (b.1 - a.1) * (b.0 - a.0));
            }
        }
        if xs.is_empty() {
            continue;
        }
        let (lo, hi) = (xs.iter().copied().fold(f32::INFINITY, f32::min), xs.iter().copied().fold(f32::NEG_INFINITY, f32::max));
        let lo = (lo.floor() as i32).max(clip.x0);
        let hi = (hi.ceil() as i32).min(clip.x1);
        for x in (lo..hi).step_by(4) {
            add_point(set, (x as f32 + 0.5, sy), 4, clip);
        }
    }
}

fn add_rect(set: &mut HashSet<TileKey>, rect: Rect, clip: Rect) {
    let x0 = rect.x0.max(clip.x0);
    let y0 = rect.y0.max(clip.y0);
    let x1 = rect.x1.min(clip.x1);
    let y1 = rect.y1.min(clip.y1);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let tx0 = x0.div_euclid(TILE);
    let ty0 = y0.div_euclid(TILE);
    let tx1 = (x1 - 1).div_euclid(TILE);
    let ty1 = (y1 - 1).div_euclid(TILE);
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            set.insert(TileKey(tx, ty));
        }
    }
}

/// Paints the lasso on release: `paint.lassoFill` with the options bar's fill rule, mode,
/// opacity, strength and colour jitter. The erase key held at the press (C) outputs the
/// transparent colour, as C3's `outputsEraser`.
pub(crate) fn commit(app: &mut PhotocraftApp, d: &Drag) {
    let points: Vec<[f64; 2]> = d.points.iter().map(|p| [p[0], p[1]]).collect();
    if points.len() < 3 {
        return;
    }
    let o = app.ui.tool_options.clone();
    let color = d.lasso_color.unwrap_or(app.session.tools.foreground);
    let mode = if d.transparent || o.lasso_fill_clear { "clear".to_string() } else { o.lasso_fill_blend_mode.label().to_string() };
    let params = serde_json::json!({
        "points": points,
        "fillMode": o.lasso_fill_mode,
        "opacity": o.lasso_fill_opacity,
        "mode": mode,
        "colorJitter": 0,
        "color": color,
        "target": paint_target(app),
    });
    let mut params = params;
    if let Some(h) = crate::fill_halftone_ui::halftone_param(app, crate::state::Tool::LassoFill) {
        params["halftone"] = h;
    }
    // Hand the preview cache's exact mask to the engine: C3's release merges the same tiles it
    // was showing, so the fill never changes shape and a long lasso is not rasterized twice.
    let points_f32: Vec<(f32, f32)> = d.points.iter().map(|p| (p[0] as f32, p[1] as f32)).collect();
    let fill_mode = photocraft_algo::lasso_fill::LassoFillMode::from_name(&o.lasso_fill_mode);
    let clip = app.session.active().map(|st| st.doc.bounds());
    let cached = clip.and_then(|clip| app.lasso_fill_preview.finalize(&points_f32, clip, fill_mode));
    let result = match cached {
        Some(cov) => photocraft_engine::cmd::paint_cmds::paint_lasso_fill_cached(&mut app.session, &params, &cov).map_err(|e| e.to_string()),
        None => app.run("paint.lassoFill", params),
    };
    if let Err(e) = result {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}

/// Shows the cached tile fill under the pointer, 1:1 with document pixels. C3 draws no white
/// outline while the lasso is live: the fill itself is the only feedback, so the released fill
/// never replaces a different edge.
pub(crate) fn draw(app: &PhotocraftApp, painter: &egui::Painter, xf: &ViewXform, d: &Drag) {
    let state = &app.lasso_fill_preview;
    if state.tiles.is_empty() {
        return;
    }
    let tint = if d.transparent || app.ui.tool_options.lasso_fill_clear {
        Color32::from_rgba_unmultiplied(210, 210, 210, 110)
    } else {
        let fg = d.lasso_color.unwrap_or(app.session.tools.foreground);
        Color32::from_rgba_unmultiplied(
            (fg[0].clamp(0.0, 1.0) * 255.0) as u8,
            (fg[1].clamp(0.0, 1.0) * 255.0) as u8,
            (fg[2].clamp(0.0, 1.0) * 255.0) as u8,
            (fg[3].clamp(0.0, 1.0) * (app.ui.tool_options.lasso_fill_opacity / 100.0).clamp(0.0, 1.0) * 255.0) as u8,
        )
    };
    for tile in state.tiles.values() {
        let Some(texture) = &tile.texture else {
            continue;
        };
        let area = tile.cov.area();
        let (x0, y0) = (area.x0 as f32, area.y0 as f32);
        let (x1, y1) = (area.x1 as f32, area.y1 as f32);
        let mut mesh = egui::Mesh::with_texture(texture.id());
        let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
        let uvs = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
        for ((dx, dy), uv) in corners.iter().zip(uvs) {
            let pos = xf.to_screen(*dx, *dy);
            mesh.vertices.push(egui::epaint::Vertex { pos, uv: egui::pos2(uv.0, uv.1), color: tint });
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(egui::Shape::mesh(mesh));
    }
}

#[cfg(test)]
mod tests {
    use egui::{Modifiers, PointerButton, Pos2, vec2};
    use egui_kittest::Harness;
    use photocraft_geom::Rect;
    use serde_json::json;

    use crate::state::Tool;

    fn harness() -> Harness<'static, crate::PhotocraftApp> {
        let mut app = crate::PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 400, "height": 300, "background": "transparent"})).unwrap();
        app.run("layer.new.layer", json!({})).unwrap();
        app.run("tools.setColors", json!({"foreground": "#ff0000"})).unwrap();
        app.ui.tool = Tool::LassoFill;
        app.sync_views();
        let mut h = Harness::builder().with_size(vec2(1200.0, 800.0)).with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, app: &mut crate::PhotocraftApp| {
                let ctx = ui.ctx().clone();
                if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                    return;
                }
                egui::CentralPanel::default().show(ui, |ui| crate::canvas::document_area(app, ui));
            },
            app,
        );
        crate::PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
        h.run_steps(4);
        h
    }

    fn press(h: &mut Harness<'static, crate::PhotocraftApp>, pos: Pos2, pressed: bool) {
        h.event(egui::Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.run_steps(2);
    }

    /// The release path hands the engine a mask assembled from the preview tiles. It must be
    /// byte-for-byte the mask a direct full rasterization would produce.
    #[test]
    fn cached_tiles_assemble_the_same_mask() {
        let points = [(40.0, 40.0), (220.0, 60.0), (200.0, 250.0), (50.0, 210.0)];
        let clip = Rect::new(0, 0, 320, 320);
        let mut state = super::PreviewState::default();
        let cached = state.finalize(&points, clip, photocraft_algo::lasso_fill::LassoFillMode::Interlace).unwrap();
        let direct = photocraft_algo::lasso_fill::coverage(&points, clip, photocraft_algo::lasso_fill::LassoFillMode::Interlace).unwrap();
        for y in 0..clip.height() as i32 {
            for x in 0..clip.width() as i32 {
                let a = cached.at(x, y);
                let b = direct.at(x, y);
                assert!((a - b).abs() < 1e-6, "cache and direct mask differ at ({x}, {y}): {a} vs {b}");
            }
        }
    }

    /// Growing the outline only updates the tail and closing-edge tiles, but the assembled mask
    /// must still match a fresh full rasterization exactly.
    #[test]
    fn incremental_tiles_match_a_full_raster() {
        let clip = Rect::new(0, 0, 320, 320);
        let mut state = super::PreviewState::default();
        let mut points = vec![(40.0, 40.0), (220.0, 60.0), (200.0, 250.0), (50.0, 210.0)];
        assert!(state.finalize(&points, clip, photocraft_algo::lasso_fill::LassoFillMode::Interlace).is_some());
        points.extend([(30.0, 120.0), (90.0, 300.0), (250.0, 280.0)]);
        let cached = state.finalize(&points, clip, photocraft_algo::lasso_fill::LassoFillMode::Interlace).unwrap();
        let direct = photocraft_algo::lasso_fill::coverage(&points, clip, photocraft_algo::lasso_fill::LassoFillMode::Interlace).unwrap();
        for y in 0..clip.height() as i32 {
            for x in 0..clip.width() as i32 {
                let a = cached.at(x, y);
                let b = direct.at(x, y);
                assert!((a - b).abs() < 1e-6, "incremental cache differs at ({x}, {y}): {a} vs {b}");
            }
        }
    }

    /// A square drawn with the 柳叶笔 fills its inside through the real canvas input, and the
    /// release commits one `Lasso Fill` history step.
    #[test]
    fn a_square_lasso_fills_inside_only() {
        let mut h = harness();
        let c = h.state().last_canvas_rect.center();
        let r = 80.0;
        let corners = [c + vec2(-r, -r), c + vec2(r, -r), c + vec2(r, r), c + vec2(-r, r)];
        h.event(egui::Event::PointerMoved(corners[0]));
        h.run_steps(1);
        press(&mut h, corners[0], true);
        for p in &corners[1..] {
            h.event(egui::Event::PointerMoved(*p));
            h.run_steps(1);
        }
        press(&mut h, corners[3], false);
        h.run_steps(3);

        let app = h.state();
        let v = app.ui.views[0].clone();
        let d = (c - app.last_canvas_rect.center()) / v.zoom;
        let st = app.session.active().unwrap();
        let layer = st.active_layer.expect("a paint layer");
        let inside = st.doc.layer(layer).unwrap().surface().unwrap().rgba((d.x + v.center[0]) as i32, (d.y + v.center[1]) as i32);
        assert!(inside[0] > 0.9 && inside[3] > 0.9, "inside the square: {inside:?}");
        let outside = st.doc.layer(layer).unwrap().surface().unwrap().rgba((d.x + v.center[0] + 150.0) as i32, (d.y + v.center[1]) as i32);
        assert_eq!(outside[3], 0.0, "outside stays transparent: {outside:?}");
        assert_eq!(st.history.undo_label(), Some("Lasso Fill"));
    }

    /// Escape-held navigation owns the press: the 柳叶笔 must not start an outline, and the drag
    /// turns or zooms the view instead.
    #[test]
    fn escape_navigation_does_not_start_a_lasso() {
        let mut h = harness();
        let c = h.state().last_canvas_rect.center();
        h.event(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        h.run_steps(1);
        press(&mut h, c, true);
        assert!(h.state().drag.is_none(), "Escape navigation owns the press");
        h.event(egui::Event::PointerMoved(c + vec2(0.0, 60.0)));
        h.run_steps(2);
        assert!(h.state().drag.is_none(), "Escape navigation keeps owning the drag");
        press(&mut h, c + vec2(0.0, 60.0), false);
        h.event(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        h.run_steps(2);
    }
}
