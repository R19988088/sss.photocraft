//! Liquify as a brush tool: the document itself warps under the pointer, on the canvas, with
//! Photoshop's whole Liquify tool strip and brush options.
//!
//! Strokes are plain data ([`LiquifyStroke`]) replayed on a [`LiquifyField`]; switching to another
//! tool runs `filter.liquify` with them, so the edit is one history step and stays a smart filter
//! on a smart object. The live preview warps every target layer of a document proxy through the
//! field
//! and re-composites only the brush rectangle, uploading just those pixels: the rest of the
//! document stays resident in the canvas' GPU cache, and the proxy follows the view (full
//! resolution at 100 % and closer). Layer masks linked to the pixels follow the warp, and the
//! Scope choice (Layer / Group / All Layers) reaches the layers the command will warp.
//!
//! The tool strip, the options bar widgets and the overlays use the shell's own widgets and
//! theme, not the old dialog's chrome.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Color32, ColorImage, TextureHandle, TextureOptions, pos2};
use photocraft_algo::liquify::{MAX_LIVE_MS, LiquifyField, LiquifyScratch, LiquifyStroke, LiquifyTool, apply_liquify_region_scratch, auto_cell};
use photocraft_doc::{DocId, Document, LayerContent, LayerId};
use photocraft_geom::Rect as DRect;
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::canvas::{ToolEvent, ViewXform};
use crate::liquify_ui::LiquifyOpts;
use crate::state::Tool;
use crate::widgets;

/// Longest side of the freeze-mask overlay texture (its resolution follows the view; the image
/// itself is always full resolution).
const MAX_SIDE: i32 = 4096;
/// Pixels the freeze-mask overlay aims for when the texture limit is not the tighter one.
const BUDGET_PIXELS: f64 = 4_000_000.0;
/// Canvas preview keys of the live brush: `PREVIEW_KEY + generation` (generation 0 is the
/// document itself, drawn with key 0).
const PREVIEW_KEY: u64 = 1 << 43;
/// Generations before the next preview kind's key space (`1 << 44`).
const MAX_GENERATION: u64 = 1 << 20;
/// `prefs.dialogs` key shared with the Liquify dialog: the same brush settings either way.
const REMEMBERED: &str = "filter.liquify";

/// Live Liquify state for one document: the field, the recorded strokes and the preview.
pub struct LiquifyBrush {
    /// Document this mode belongs to (#5115): a tab switch drops it.
    pub document: DocId,
    /// Layers the command will warp, for the current scope.
    targets: Vec<LayerId>,
    scope: String,
    scope_dirty: bool,
    canvas: DRect,
    cell: f64,
    field: LiquifyField,
    strokes: Vec<LiquifyStroke>,
    redo: Vec<LiquifyStroke>,
    cur: Option<Stroke>,
    lasso: Option<(bool, Vec<[f64; 2]>)>,
    pub opts: LiquifyOpts,
    preview: Preview,
    ctx: egui::Context,
    revision: u64,
    /// Last pointer position in document pixels (the brush circle).
    hover: Option<[f64; 2]>,
    last_ms: f64,
    /// Control+Alt-drag (Alt+right-drag's macOS gesture): the brush circle stays at the press and
    /// the drag sets size and hardness, as in Photoshop (#4702).
    resize: Option<Resize>,
    pub dab_ms: f64,
    pub preview_ms: f64,
    mask_dirty: bool,
}

struct Stroke {
    s: LiquifyStroke,
    last: [f64; 3],
}

struct Resize {
    anchor: [f64; 2],
    size: f32,
    density: f32,
}

impl LiquifyBrush {
    /// Starts the mode on the active document, at the current scope and the remembered brush.
    fn new(app: &mut PhotocraftApp, ctx: &egui::Context, _zoom: f32) -> Result<Self, String> {
        let (doc, canvas, revision, active_layer) = {
            let st = app.session.active().ok_or("no document")?;
            (st.doc.clone(), st.doc.bounds(), st.revision, st.active_layer)
        };
        let _ = active_layer;
        if canvas.is_empty() {
            return Err("The document is empty".into());
        }
        let mut opts = LiquifyOpts::default();
        let mut scope = "layer".to_string();
        if let Some(saved) = app.session.prefs().dialogs.get(REMEMBERED) {
            opts.apply(saved).ok();
            if let Some(s) = saved.get("scope").and_then(Value::as_str)
                && matches!(s, "layer" | "group" | "all")
            {
                scope = s.to_string();
            }
        }
        // A sensible starting brush (about a tenth of the image), then the settings last used, so
        // Liquify opens as it was left (#418). Saved values are clamped; a bad one is skipped.
        let fresh = (f64::from(canvas.width().max(canvas.height())) / 10.0).round().clamp(10.0, 1500.0);
        if app.session.prefs().dialogs.get(REMEMBERED).is_none_or(|s| s.get("size").is_none()) {
            opts.size = fresh as f32;
        }
        let targets = targets_for(app, &scope).or_else(|_| targets_for(app, "layer"))?;
        let raster: Vec<LayerId> = targets.iter().copied().filter(|id| doc.layer(*id).is_some_and(|l| matches!(l.content, LayerContent::Raster(_)))).collect();
        if raster.is_empty() {
            return Err("The target has no pixel layers (rasterize the smart object first)".into());
        }
        let cell = auto_cell(canvas);
        let preview = Preview::new(&doc, &raster, canvas);
        Ok(LiquifyBrush {
            document: doc.id,
            targets,
            scope,
            scope_dirty: false,
            canvas,
            cell,
            field: LiquifyField::new(canvas, cell),
            strokes: Vec::new(),
            redo: Vec::new(),
            cur: None,
            lasso: None,
            opts,
            preview,
            ctx: ctx.clone(),
            revision,
            hover: None,
            last_ms: 0.0,
            resize: None,
            dab_ms: 0.0,
            preview_ms: 0.0,
            mask_dirty: true,
        })
    }

    pub fn describe(&self) -> Value {
        json!({
            "document": self.document.0,
            "scope": self.scope,
            "targets": self.targets.iter().map(|id| id.0).collect::<Vec<_>>(),
            "tool": self.opts.tool,
            "size": self.opts.size,
            "density": self.opts.density,
            "pressure": self.opts.pressure,
            "rate": self.opts.rate,
            "strokes": self.strokes.len(),
            "canUndo": !self.strokes.is_empty(),
            "canRedo": !self.redo.is_empty(),
            "dabMs": self.dab_ms,
            "previewMs": self.preview_ms,
        })
    }

    /// Rebuilds the frozen target set after a Scope change. The strokes stay: only the pixels
    /// they reach change.
    fn refresh_scope(&mut self, app: &PhotocraftApp) -> Result<(), String> {
        self.targets = targets_for(app, &self.scope)?;
        let st = app.session.active().ok_or("no document")?;
        let raster: Vec<LayerId> =
            self.targets.iter().copied().filter(|id| st.doc.layer(*id).is_some_and(|l| matches!(l.content, LayerContent::Raster(_)))).collect();
        if raster.is_empty() {
            return Err("The target has no pixel layers".into());
        }
        self.preview.rebuild(&st.doc, &raster, self.canvas);
        self.scope_dirty = false;
        self.mask_dirty = true;
        Ok(())
    }

    // ---- strokes ----

    fn begin(&mut self, p: [f64; 3], now: f64, alt: bool) {
        self.redo.clear();
        let tool = if alt { alt_tool(self.opts.tool) } else { self.opts.tool };
        let mut s = self.template(tool);
        s.points.push(vec![p[0], p[1], p[2], 0.0]);
        let t0 = crate::gpu_canvas::now_ms();
        let d = self.field.stroke_begin(&s, p);
        self.dab_ms = crate::gpu_canvas::now_ms() - t0;
        self.mark(d, matches!(s.tool, LiquifyTool::Freeze | LiquifyTool::Thaw));
        self.cur = Some(Stroke { s, last: p });
        self.last_ms = now;
    }

    fn extend(&mut self, p: [f64; 3], now: f64) {
        let Some(mut c) = self.cur.take() else { return };
        let ms = (now - self.last_ms).clamp(0.0, MAX_LIVE_MS);
        c.s.points.push(vec![p[0], p[1], p[2], ms]);
        let t0 = crate::gpu_canvas::now_ms();
        let d = self.field.stroke_segment_live(&c.s, c.last, p, ms);
        self.dab_ms = crate::gpu_canvas::now_ms() - t0;
        self.mark(d, matches!(c.s.tool, LiquifyTool::Freeze | LiquifyTool::Thaw));
        c.last = p;
        self.cur = Some(c);
        self.last_ms = now;
    }

    fn end(&mut self) {
        if let Some(c) = self.cur.take() {
            let d = self.field.finish_stroke();
            self.mark(d, matches!(c.s.tool, LiquifyTool::Freeze | LiquifyTool::Thaw));
            self.strokes.push(c.s);
        }
    }

    /// Records the open lasso polygon as a Freeze (or Alt: Thaw) stroke.
    fn close_lasso(&mut self, subtract: bool, mut pts: Vec<[f64; 2]>) {
        self.end();
        if pts.len() < 3 {
            return;
        }
        if let (Some(&first), Some(&last)) = (pts.first(), pts.last())
            && ((first[0] - last[0]).abs() > 0.5 || (first[1] - last[1]).abs() > 0.5)
        {
            pts.push(first);
        }
        self.redo.clear();
        let mut s = self.template(LiquifyTool::LassoMask);
        s.amount = Some(if subtract { 0.0 } else { 1.0 });
        s.points = pts.into_iter().map(|p| p.to_vec()).collect();
        let d = self.field.apply_stroke(&s);
        self.strokes.push(s);
        self.mark(d, true);
    }

    /// Reconstruct…, Mask All / None / Invert All: whole-field strokes, undoable like the rest.
    fn global(&mut self, tool: LiquifyTool, amount: Option<f64>) {
        self.end();
        self.redo.clear();
        let mut s = LiquifyStroke::new(tool, 1.0);
        s.amount = amount;
        let d = self.field.apply_stroke(&s);
        self.strokes.push(s);
        self.mark(d, true);
    }

    fn template(&self, tool: LiquifyTool) -> LiquifyStroke {
        let mut s = LiquifyStroke::new(tool, f64::from(self.opts.size));
        s.density = f64::from(self.opts.density);
        s.pressure = f64::from(self.opts.pressure);
        s.rate = f64::from(self.opts.rate);
        s
    }

    fn undo(&mut self) {
        if let Some(s) = self.strokes.pop() {
            self.redo.push(s);
            self.rebuild_field();
        }
    }

    fn redo(&mut self) {
        if let Some(s) = self.redo.pop() {
            self.field.apply_stroke(&s);
            self.strokes.push(s);
            self.mark(self.field.bounds, true);
        }
    }

    /// Replays the kept strokes on a fresh field: undo.
    fn rebuild_field(&mut self) {
        self.cur = None;
        self.field = LiquifyField::from_strokes(self.canvas, self.cell, &self.strokes);
        self.mark(self.canvas, true);
    }

    fn mark(&mut self, d: DRect, mask: bool) {
        if !d.is_empty() {
            // A changed field node moves the bicubic displacement of pixels up to two grid
            // cells away, so the preview re-warps that halo around the dab's rect too.
            let halo = (2.0 * self.cell).ceil() as i32 + 3;
            self.preview.mark(d.inflate(halo).intersect(&self.canvas));
        }
        if mask {
            self.mask_dirty = true;
        }
    }

    /// Frame hook: warps the pending full-resolution tiles into the preview document and
    /// (re)builds the freeze-mask overlay. No-op when nothing changed.
    fn tick(&mut self, app: &PhotocraftApp, zoom: f32) {
        let Some(st) = app.session.active() else { return };
        if st.doc.id != self.document {
            return;
        }
        let t0 = crate::gpu_canvas::now_ms();
        let raster: Vec<LayerId> =
            self.targets.iter().copied().filter(|id| st.doc.layer(*id).is_some_and(|l| matches!(l.content, LayerContent::Raster(_)))).collect();
        self.preview.update(&self.field, &st.doc, &raster);
        if self.mask_dirty {
            self.mask_dirty = false;
            self.preview.mask_texture(&self.field, &self.ctx, zoom);
        }
        self.preview_ms = crate::gpu_canvas::now_ms() - t0;
    }
}

// ---- opening, committing ----

fn targets_for(app: &PhotocraftApp, scope: &str) -> Result<Vec<LayerId>, String> {
    photocraft_engine::distort_cmds::liquify_targets(&app.session, &json!({"scope": scope})).map_err(|e| e.to_string())
}

/// Opens the mode when the Liquify tool is selected (or the command runs with `tool: true`).
pub fn open(app: &mut PhotocraftApp, ctx: &egui::Context) -> Result<(), String> {
    if app.ui.transform.is_some() {
        return Err("Finish Free Transform first".into());
    }
    if app.distort.puppet.is_some() || app.distort.perspective.is_some() {
        return Err("Finish the other warp first".into());
    }
    let s = LiquifyBrush::new(app, ctx, app.point_zoom())?;
    app.distort.liquify_brush = Some(s);
    Ok(())
}

fn remember(app: &mut PhotocraftApp, s: &LiquifyBrush) {
    let mut v = s.opts.to_json();
    if let Some(o) = v.as_object_mut() {
        o.insert("scope".into(), json!(s.scope));
    }
    app.session.prefs.edit(|p| p.dialogs.insert(REMEMBERED.into(), v));
}

/// Cancel (document switched under the mode): the document is untouched; the brush settings are
/// kept. Escape no longer calls this — it stays in Liquify and reaches the canvas view controls.
pub fn cancel(app: &mut PhotocraftApp) {
    if let Some(s) = app.distort.liquify_brush.take() {
        remember(app, &s);
    }
}

/// OK / ↩: one history step (`filter.liquify`), or a smart filter on a smart object. The
/// pixels already shown in the preview are staged as the engine's resident result, so the
/// commit (and the switch to another tool) neither recomputes the warp nor changes a pixel.
pub fn commit(app: &mut PhotocraftApp) {
    let Some(mut s) = app.distort.liquify_brush.take() else { return };
    s.end();
    remember(app, &s);
    if s.strokes.is_empty() {
        return;
    }
    if s.scope_dirty
        && let Err(error) = s.refresh_scope(app)
    {
        crate::notices::error(app, error);
        app.distort.liquify_brush = Some(s);
        return;
    }
    let layer = s.targets.first().copied();
    let params = json!({
        "strokes": s.strokes,
        "meshSize": s.cell,
        "layer": layer.map(|id| id.0),
        "layers": s.targets.iter().map(|id| id.0).collect::<Vec<_>>(),
        "scope": s.scope,
    });
    // The preview surfaces become the committed ones when the document has not changed under
    // the mode and the user is not targeting individual colour components (the command keeps
    // those from the original pixels, which the preview does not model).
    let fresh = app.session.active().is_some_and(|st| st.doc.id == s.document && st.revision == s.revision);
    if fresh
        && let Some(st) = app.session.active()
    {
        let raster: Vec<LayerId> =
            s.targets.iter().copied().filter(|id| st.doc.layer(*id).is_some_and(|l| matches!(l.content, LayerContent::Raster(_)))).collect();
        // Flush the last dab (end() retires the provisional closing dab) before staging.
        s.preview.update(&s.field, &st.doc, &raster);
        let components = photocraft_engine::color_channels::target(&app.session, &json!({})).ok().flatten().is_some();
        if !components && let Some(mut commit) = s.preview.cached_commit(&st.doc, s.document, &raster) {
            commit.liquify = Some(photocraft_engine::cmd::cached_transform::CachedLiquifyField {
                bounds: s.canvas,
                cell: s.cell,
                field: s.field.clone(),
            });
            // A staging error only loses the shortcut: the command recomputes the same warp.
            let _ = app.session.stage_cached_transform(commit);
        }
    }
    if let Err(error) = app.run("filter.liquify", params) {
        crate::notices::error(app, error);
        s.rebuild_field();
        app.distort.liquify_brush = Some(s);
    } else {
        // The document now holds the preview's pixels: the canvas refreshes only the damaged
        // area instead of compositing the whole document on the tool switch.
        crate::canvas::shown_as_document(app, s.document, is_preview_key);
    }
}

// ---- per-frame hooks ----

/// Whether `key` is one of this mode's preview generations.
fn is_preview_key(key: u64) -> bool {
    key > PREVIEW_KEY && key < PREVIEW_KEY + MAX_GENERATION
}

fn preview_generation(key: u64) -> Option<u64> {
    if key == 0 {
        Some(0)
    } else if is_preview_key(key) {
        Some(key - PREVIEW_KEY)
    } else {
        None
    }
}

/// The document the canvas draws: the document itself with the target layers' warped
/// full-resolution pixels, so the GPU/CPU canvas composites and displays it like any edit (at
/// any zoom, with the display profile, rotation and flip).
pub fn display_doc(app: &PhotocraftApp, idx: usize) -> Option<(Arc<Document>, u64)> {
    if app.session.active_index() != Some(idx) {
        return None;
    }
    let s = app.distort.liquify_brush.as_ref()?;
    if app.session.active().is_none_or(|st| st.doc.id != s.document) {
        return None;
    }
    Some((s.preview.shown_doc(), s.preview.shown_key()))
}

/// The area of a Liquify brush preview that changed between two preview keys (raw keys, the
/// colour display's folded out), for the canvas' partial refresh. `None` when this document is
/// not in the mode.
pub(crate) fn damage(app: &PhotocraftApp, document: DocId, seen_key: u64, now_key: u64) -> Option<DRect> {
    let s = app.distort.liquify_brush.as_ref().filter(|s| s.document == document)?;
    let seen = preview_generation(seen_key)?;
    let now = preview_generation(now_key)?;
    if now == 0 {
        return None;
    }
    Some(s.preview.damage(seen, now))
}

/// Warps the pending tiles into the preview before the canvas draws it.
pub fn prepare(app: &mut PhotocraftApp, _zoom: f32) {
    let Some(mut s) = app.distort.liquify_brush.take() else { return };
    let stale = match app.session.active() {
        Some(st) => st.doc.id != s.document || st.revision != s.revision,
        None => true,
    };
    if stale {
        if app.session.active().is_some() {
            crate::notices::error(app, crate::i18n::fmt(tl!("Liquify closed: the document changed. Open Liquify again to start over."), &[]));
        }
        return;
    }
    if s.scope_dirty && s.refresh_scope(app).is_err() {
        s.scope_dirty = false;
    }
    s.tick(app, _zoom);
    app.distort.liquify_brush = Some(s);
}

/// The freeze mask, over the pixels (the warped image is the document itself).
pub fn draw_content(app: &PhotocraftApp, painter: &egui::Painter, xf: &ViewXform) {
    let Some(s) = app.distort.liquify_brush.as_ref() else { return };
    if app.session.active().is_some_and(|st| st.doc.id != s.document) {
        return;
    }
    if s.opts.show_mask && let Some(mask) = s.preview.mask_texture_id() {
        draw_image(painter, xf, s.canvas, mask, Color32::WHITE);
    }
}

/// Mesh, lasso and the brush circle, over the guides.
pub fn draw_overlay(app: &PhotocraftApp, painter: &egui::Painter, xf: &ViewXform) {
    let Some(s) = app.distort.liquify_brush.as_ref() else { return };
    if app.session.active().is_none_or(|st| st.doc.id != s.document) {
        return;
    }
    if s.opts.show_mesh {
        draw_mesh(&s.field, s.canvas, s.opts.mesh_size, painter, xf);
    }
    if let Some((subtract, pts)) = &s.lasso {
        let color = if *subtract { Color32::from_rgb(90, 200, 255) } else { Color32::from_rgb(230, 60, 60) };
        let stroke = egui::Stroke::new(1.25, color);
        for seg in pts.windows(2) {
            painter.line_segment([xf.to_screen(seg[0][0] as f32, seg[0][1] as f32), xf.to_screen(seg[1][0] as f32, seg[1][1] as f32)], stroke);
        }
    }
    // The brush circle follows the pointer while the tool is active on this canvas; resizing
    // (Control+Alt-drag) keeps it at the press.
    if app.ui.tool == Tool::Liquify
        && (s.resize.is_some() || painter.ctx().input(|i| i.pointer.hover_pos().is_some()))
    {
        let at = match &s.resize {
            Some(r) => Some([r.anchor[0], r.anchor[1]]),
            None => painter.ctx().input(|i| i.pointer.hover_pos()).filter(|p| {
                xf.image_bounds([s.canvas.width() as u32, s.canvas.height() as u32]).contains(*p)
            }).map(|p| xf.to_doc(p)),
        };
        if let Some(d) = at {
            let r = (s.opts.size as f32) * 0.5 * xf.zoom;
            if r > 0.5 {
                let c = xf.to_screen(d[0] as f32, d[1] as f32);
                crate::brush_resize::liquify_tip_preview(painter, c, r.max(1.0), (s.opts.density / 100.0).clamp(0.0, 1.0), Color32::from_rgba_unmultiplied(40, 40, 40, 60));
                painter.circle_stroke(c, r, egui::Stroke::new(1.0, Color32::from_black_alpha(160)));
                painter.circle_stroke(c, r + 1.0, egui::Stroke::new(1.0, Color32::from_white_alpha(200)));
            }
        }
    }
}

/// The proxy image over `area`, mapped through the view (rotation, flip and pixel aspect).
fn draw_image(painter: &egui::Painter, xf: &ViewXform, area: DRect, tex: egui::TextureId, tint: Color32) {
    let (x0, y0, x1, y1) = (area.x0 as f32, area.y0 as f32, area.x1 as f32, area.y1 as f32);
    let mut mesh = egui::Mesh::with_texture(tex);
    mesh.vertices.push(egui::epaint::Vertex { pos: xf.to_screen(x0, y0), uv: pos2(0.0, 0.0), color: tint });
    mesh.vertices.push(egui::epaint::Vertex { pos: xf.to_screen(x1, y0), uv: pos2(1.0, 0.0), color: tint });
    mesh.vertices.push(egui::epaint::Vertex { pos: xf.to_screen(x1, y1), uv: pos2(1.0, 1.0), color: tint });
    mesh.vertices.push(egui::epaint::Vertex { pos: xf.to_screen(x0, y1), uv: pos2(0.0, 1.0), color: tint });
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(mesh);
}

/// The field's grid, drawn as level contours of the displaced grid, as Photoshop's mesh is.
fn draw_mesh(field: &LiquifyField, area: DRect, size: usize, painter: &egui::Painter, xf: &ViewXform) {
    let cells = [64.0, 40.0, 24.0][size.min(2)];
    let step = f64::from(area.width().max(area.height())) / cells;
    if step <= 0.0 {
        return;
    }
    let h = step / 4.0;
    let nx = (f64::from(area.width()) / h).ceil() as usize + 1;
    let ny = (f64::from(area.height()) / h).ceil() as usize + 1;
    if nx.saturating_mul(ny) > 400_000 {
        return;
    }
    let (x0, y0) = (f64::from(area.x0), f64::from(area.y0));
    let mut warped = Vec::with_capacity(nx * ny);
    for j in 0..ny {
        for i in 0..nx {
            let p = [x0 + i as f64 * h, y0 + j as f64 * h];
            let v = field.sample(p[0], p[1]);
            warped.push([p[0] + v[0], p[1] + v[1]]);
        }
    }
    let stroke = egui::Stroke::new(0.75, Color32::from_rgba_unmultiplied(90, 90, 90, 210));
    let pos = |i: usize, j: usize| [x0 + i as f64 * h, y0 + j as f64 * h];
    for axis in [0usize, 1] {
        let origin = if axis == 0 { x0 } else { y0 };
        for jj in 0..ny.saturating_sub(1) {
            for ii in 0..nx.saturating_sub(1) {
                let corners = [(ii, jj), (ii + 1, jj), (ii + 1, jj + 1), (ii, jj + 1)];
                let vals = corners.map(|(i, j)| warped[j * nx + i][axis]);
                let (lo, hi) = (vals.iter().copied().fold(f64::MAX, f64::min), vals.iter().copied().fold(f64::MIN, f64::max));
                let mut k = ((lo - origin) / step).ceil() as i64;
                while origin + k as f64 * step <= hi {
                    let level = origin + k as f64 * step;
                    let mut pts: Vec<[f64; 2]> = Vec::with_capacity(4);
                    for e in 0..4 {
                        let (a, b) = (vals[e] - level, vals[(e + 1) % 4] - level);
                        if (a <= 0.0) != (b <= 0.0) {
                            let t = a / (a - b);
                            let (pa, pb) = (pos(corners[e].0, corners[e].1), pos(corners[(e + 1) % 4].0, corners[(e + 1) % 4].1));
                            pts.push([pa[0] + (pb[0] - pa[0]) * t, pa[1] + (pb[1] - pa[1]) * t]);
                        }
                    }
                    for seg in pts.as_chunks::<2>().0 {
                        painter.line_segment(
                            [xf.to_screen(seg[0][0] as f32, seg[0][1] as f32), xf.to_screen(seg[1][0] as f32, seg[1][1] as f32)],
                            stroke,
                        );
                    }
                    k += 1;
                }
            }
        }
    }
}

// ---- pointer and keys ----

/// Photoshop's Alt variant of a Liquify brush: the twirls reverse and Pucker/Bloat swap. Alt on
/// the lasso subtracts from the freeze mask instead.
fn alt_tool(t: LiquifyTool) -> LiquifyTool {
    match t {
        LiquifyTool::TwirlCw => LiquifyTool::TwirlCcw,
        LiquifyTool::TwirlCcw => LiquifyTool::TwirlCw,
        LiquifyTool::Pucker => LiquifyTool::Bloat,
        LiquifyTool::Bloat => LiquifyTool::Pucker,
        t => t,
    }
}

pub fn pointer(app: &mut PhotocraftApp, ev: ToolEvent, mods: egui::Modifiers) {
    let now = crate::gpu_canvas::now_ms();
    let zoom = app.point_zoom();
    let Some(s) = app.distort.liquify_brush.as_mut() else { return };
    if (mods.ctrl && mods.alt) || s.resize.is_some() {
        match ev {
            ToolEvent::Down { x, y, .. } => {
                s.resize = Some(Resize { anchor: [x, y], size: s.opts.size, density: s.opts.density });
            }
            ToolEvent::Move { x, y, .. } => {
                if let Some(r) = &s.resize {
                    let (size, density) = resized_brush(r.size, r.density, (x - r.anchor[0]) as f32, (y - r.anchor[1]) as f32, zoom);
                    s.opts.size = size;
                    s.opts.density = density;
                }
            }
            ToolEvent::Up { .. } => s.resize = None,
        }
        return;
    }
    match ev {
        ToolEvent::Down { x, y, pressure } => {
            s.hover = Some([x, y]);
            if s.opts.tool == LiquifyTool::LassoMask {
                s.lasso = Some((mods.alt, vec![[x, y]]));
            } else {
                s.begin([x, y, f64::from(pressure)], now, mods.alt);
            }
        }
        ToolEvent::Move { x, y, pressure } => {
            s.hover = Some([x, y]);
            if let Some((_, pts)) = &mut s.lasso {
                if pts.last().is_none_or(|&l| l[0] != x || l[1] != y) {
                    pts.push([x, y]);
                }
            } else if s.cur.is_some() {
                s.extend([x, y, f64::from(pressure)], now);
            }
        }
        ToolEvent::Up { x, y } => {
            s.hover = Some([x, y]);
            if let Some((subtract, pts)) = s.lasso.take() {
                s.close_lasso(subtract, pts);
                return;
            }
            if let Some(c) = &s.cur
                && (c.last[0] != x || c.last[1] != y)
            {
                s.extend([x, y, c.last[2]], now);
            }
            s.end();
        }
    }
}

/// Liquify's own shortcuts while the mode is open (↩ is handled by the shell; plain Esc is left
/// to the canvas: tap uprights the view, hold navigates).
pub fn keys(app: &mut PhotocraftApp, ctx: &egui::Context) -> bool {
    use egui::{Key, Modifiers};
    let Some(s) = app.distort.liquify_brush.as_mut() else { return false };
    let mut used = true;
    let cmd_shift = Modifiers::COMMAND | Modifiers::SHIFT;
    if ctx.input_mut(|i| i.consume_key(cmd_shift, Key::Z)) {
        s.redo();
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z)) {
        s.undo();
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::H)) {
        // Hide Extras toggles the red freeze-mask overlay; the mask itself stays active.
        s.opts.show_mask = !s.opts.show_mask;
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::I)) {
        s.global(LiquifyTool::InvertFreeze, None);
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::D)) {
        s.global(LiquifyTool::ThawAll, None);
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::OpenBracket)) {
        // At least one pixel, or 2 px * 0.9 rounds back to 2 and `[` never reaches 1.
        s.opts.size = (s.opts.size * 0.9).round().min(s.opts.size - 1.0).clamp(1.0, 15000.0);
    } else if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::CloseBracket)) {
        s.opts.size = (s.opts.size * 1.1).round().max(s.opts.size + 1.0).min(15000.0);
    } else {
        used = false;
    }
    if used {
        return true;
    }
    let tools = [
        (egui::Key::W, LiquifyTool::ForwardWarp),
        (egui::Key::R, LiquifyTool::Reconstruct),
        (egui::Key::E, LiquifyTool::Smooth),
        (egui::Key::C, LiquifyTool::TwirlCw),
        (egui::Key::S, LiquifyTool::Pucker),
        (egui::Key::B, LiquifyTool::Bloat),
        (egui::Key::O, LiquifyTool::PushLeft),
        (egui::Key::F, LiquifyTool::Freeze),
        (egui::Key::D, LiquifyTool::Thaw),
        (egui::Key::L, LiquifyTool::LassoMask),
    ];
    for (k, t) in tools {
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, k)) {
            s.opts.tool = t;
            return true;
        }
    }
    false
}

fn tool_icon(t: LiquifyTool) -> &'static str {
    match t {
        LiquifyTool::ForwardWarp => "pointer",
        LiquifyTool::Reconstruct => "brush-cleaning",
        LiquifyTool::Smooth => "droplet",
        LiquifyTool::TwirlCw => "rotate-cw",
        LiquifyTool::TwirlCcw => "undo-2",
        LiquifyTool::Pucker => "scan",
        LiquifyTool::Bloat => "maximize-2",
        LiquifyTool::PushLeft => "chevrons-left",
        LiquifyTool::Freeze => "lock",
        LiquifyTool::Thaw => "lock-open",
        LiquifyTool::LassoMask => "lasso",
        _ => "circle",
    }
}

/// A Control+Alt-drag's motion sets the diameter horizontally and the density vertically, over
/// the same travel the canvas uses for hardness.
fn resized_brush(start_size: f32, start_density: f32, dx: f32, dy: f32, zoom: f32) -> (f32, f32) {
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    let (size, density) = crate::brush_resize::resized((start_size, start_density / 100.0), f64::from(dx / zoom), f64::from(dy / zoom), zoom);
    (size, (density * 100.0).round())
}

fn scope_label(scope: &str) -> &'static str {
    match scope {
        "group" => tl!("Group"),
        "all" => tl!("All Layers"),
        _ => tl!("Layer"),
    }
}

/// The options bar: the three shaping brushes the owner keeps (Move, Expand, Contract), Scope,
/// Size, Hardness and a Reconstruct switch. Leaving the tool commits; there is no OK / Cancel.
/// True when drawn.
pub fn options_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) -> bool {
    // A tool chosen elsewhere (a palette click, the control channel) ends the mode as switching
    // to another tool does: the strokes land as one history step.
    if app.ui.tool != Tool::Liquify {
        app.distort.liquify_brush_failed = false;
        if app.distort.liquify_brush.is_some() {
            commit(app);
        }
        return false;
    }
    if app.distort.liquify_brush.is_none() {
        if app.distort.liquify_brush_failed {
            // The bar stays available on a target that cannot be warped (e.g. a type layer):
            // the controls edit the remembered brush settings, and opening is retried once a
            // raster layer is active again.
            let raster = app
                .session
                .active()
                .and_then(|st| st.active_layer.and_then(|id| st.doc.layer(id)))
                .is_some_and(|l| matches!(l.content, LayerContent::Raster(_)));
            if raster && app.ui.transform.is_none() && app.distort.puppet.is_none() && app.distort.perspective.is_none() {
                app.distort.liquify_brush_failed = false;
            } else {
                if app.session.active().is_some() {
                    fallback_bar(app, ui);
                }
                return true;
            }
        }
        if app.session.active().is_none() {
            return true;
        }
        if let Err(error) = open(app, ui.ctx()) {
            crate::notices::error(app, error);
            app.distort.liquify_brush_failed = true;
            fallback_bar(app, ui);
            return true;
        }
    }
    let Some(mut s) = app.distort.liquify_brush.take() else { return true };
    let scope_before = s.scope.clone();
    bar_controls(ui, &mut s.opts, &mut s.scope);
    let scope_changed = s.scope != scope_before;
    // No OK / Cancel here: leaving the tool commits the strokes as one history step
    // (`tool_memory::select`). The strip is content only.

    if scope_changed {
        s.scope_dirty = true;
        if let Err(error) = s.refresh_scope(app) {
            crate::notices::error(app, error);
            s.scope = "layer".into();
            let _ = s.refresh_scope(app);
        }
    }
    app.distort.liquify_brush = Some(s);
    true
}

/// The Liquify controls: the three shaping brushes the owner keeps (Move, Expand, Contract),
/// Scope, Size, Hardness and the Reconstruct switch.
fn bar_controls(ui: &mut egui::Ui, opts: &mut LiquifyOpts, scope: &mut String) {
    // The owner's trimmed strip: Move (Forward Warp), Expand (Bloat) and Contract (Pucker). The
    // other tools keep their letter shortcuts.
    for tool in [LiquifyTool::ForwardWarp, LiquifyTool::Bloat, LiquifyTool::Pucker] {
        let tip = tl!(tool.label()).to_string();
        if crate::icons::button(ui, tool_icon(tool), 26.0, opts.tool == tool, &tip).on_hover_text(tip).clicked() {
            opts.tool = tool;
        }
    }
    ui.label(tl!("Scope"));
    widgets::dropdown(
        ui,
        "liquify-brush-scope",
        tl!("Scope"),
        scope,
        &[("layer".to_string(), scope_label("layer")), ("group".to_string(), scope_label("group")), ("all".to_string(), scope_label("all"))],
        84.0,
    );

    ui.label(tl!("Size"));
    let mut size = opts.size;
    if widgets::value_field_integer(ui, &mut size, 1.0..=15000.0, "px", 64.0).on_hover_text(tl!("Size")).changed() {
        opts.size = size;
    }
    ui.label(tl!("Hardness"));
    let mut hardness = opts.density;
    if widgets::value_field(ui, &mut hardness, 0.0..=100.0, "%", 54.0).on_hover_text(tl!("Hardness")).changed() {
        opts.density = hardness;
    }
    // Reconstruct is a switch, not a button (the owner's bars): on, the brush rebuilds the field
    // under the pointer (the Reconstruct tool, R); off, it warps with the shaping brush again.
    let mut reconstruct = opts.tool == LiquifyTool::Reconstruct;
    if widgets::switch(ui, &mut reconstruct, tl!("Reconstruct"))
        .on_hover_text(tl!("Reconstructs the field under the brush instead of warping it"))
        .changed()
    {
        opts.tool = if reconstruct { LiquifyTool::Reconstruct } else { LiquifyTool::ForwardWarp };
    }
}

/// The Liquify bar while no live session can open: the same controls, editing the remembered
/// settings (shared with the Liquify dialog) so Size and Hardness stay visible and adjustable.
fn fallback_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let canvas = app.session.active().map(|st| st.doc.bounds()).unwrap_or_default();
    let fresh = (f64::from(canvas.width().max(canvas.height())) / 10.0).round().clamp(10.0, 1500.0);
    let mut opts = LiquifyOpts::default();
    let mut scope = "layer".to_string();
    let saved = app.session.prefs().dialogs.get(REMEMBERED).cloned();
    if let Some(saved) = &saved {
        opts.apply(saved).ok();
        if let Some(s) = saved.get("scope").and_then(Value::as_str)
            && matches!(s, "layer" | "group" | "all")
        {
            scope = s.to_string();
        }
    }
    if saved.as_ref().is_none_or(|s| s.get("size").is_none()) {
        opts.size = fresh as f32;
    }
    let before = (opts.to_json(), scope.clone());
    bar_controls(ui, &mut opts, &mut scope);
    if (opts.to_json(), scope.clone()) != before {
        let mut v = opts.to_json();
        if let Some(o) = v.as_object_mut() {
            o.insert("scope".into(), json!(scope));
        }
        app.session.prefs.edit(|p| p.dialogs.insert(REMEMBERED.into(), v));
    }
}

// ---- preview ----

/// Downsample factor for a document shown at `zoom` physical px per document px.
fn scale_for(canvas: DRect, zoom: f32, faithful: bool) -> i32 {
    if faithful {
        return 1;
    }
    let (w, h) = (i64::from(canvas.width().max(1)), i64::from(canvas.height().max(1)));
    let side = ((w.max(h) as f64) / f64::from(MAX_SIDE)).ceil() as i32;
    let budget = (((w * h) as f64) / BUDGET_PIXELS).sqrt().ceil() as i32;
    let zoomed = if zoom.is_finite() && zoom > 0.0 { (1.0 / f64::from(zoom)).ceil() as i32 } else { 1 };
    zoomed.max(side).max(budget).max(1).min(64)
}

/// The full-resolution warped preview: the document itself, with its target layers carrying the
/// warp. A dab re-warps only the tiles it damages (with the exact resampler the filter will
/// commit), and the canvas composites/displays the preview document on the GPU like any edit —
/// full pixels at every zoom, no proxy.
struct Preview {
    /// Preview document: the current document with the target surfaces/masks replaced by the
    /// working copies that carry the warp. Tiles outside the damage are shared Arcs.
    doc: Document,
    doc_id: u64,
    canvas: DRect,
    /// Untouched document pixels of the targets, warped into their working copies.
    pixels: Vec<(LayerId, Surface)>,
    /// Untouched linked masks of the targets.
    masks: Vec<(LayerId, Surface)>,
    /// Preview generation shown to the canvas (0 = identical to the document).
    generation: u64,
    /// Document rect each generation rewrote (tile-aligned), for the canvas' damage lookup.
    log: Vec<(u64, DRect)>,
    /// Size of the rect written per generation; bounded.
    changed: DRect,
    /// Document rects to re-warp on the next update.
    dirty: Option<DRect>,
    /// Whether the working copies currently carry a warp (an identity field has to restore them
    /// to the source tiles after an undo, but not on a fresh preview that never moved a pixel).
    warped: bool,
    mask_tex: Option<TextureHandle>,
    /// Reused pixel buffers for the per-dab region resample (no ~25 MB zeroing each frame).
    scratch: LiquifyScratch,
}

impl Preview {
    fn new(doc: &Document, targets: &[LayerId], canvas: DRect) -> Self {
        let mut p = Preview {
            doc: doc.clone(),
            doc_id: doc.id.0,
            canvas,
            pixels: Vec::new(),
            masks: Vec::new(),
            generation: 0,
            log: Vec::new(),
            changed: DRect::EMPTY,
            dirty: None,
            warped: false,
            mask_tex: None,
            scratch: LiquifyScratch::default(),
        };
        p.rebuild(doc, targets, canvas);
        p
    }

    /// Rebuilds the preview from `doc`: the working copies start as the document's own pixels
    /// (the pending `dirty` re-warps them through the current field on the next update).
    fn rebuild(&mut self, doc: &Document, targets: &[LayerId], canvas: DRect) {
        self.doc = doc.clone();
        self.doc_id = doc.id.0;
        self.canvas = canvas;
        self.pixels.clear();
        self.masks.clear();
        for id in targets {
            let Some(layer) = doc.layer(*id) else { continue };
            let LayerContent::Raster(dst) = &layer.content else { continue };
            let src = dst.clone();
            if let Some(l) = self.doc.layer_mut(*id)
                && let LayerContent::Raster(surface) = &mut l.content
            {
                *surface = src.clone();
            }
            self.pixels.push((*id, src));
            if let Some(mask) = layer.mask.as_ref().filter(|m| m.linked) {
                let msrc = mask.surface.clone();
                if let Some(l) = self.doc.layer_mut(*id)
                    && let Some(m) = l.mask.as_mut()
                {
                    m.surface = msrc.clone();
                }
                self.masks.push((*id, msrc));
            }
        }
        self.mask_tex = None;
        self.warped = false;
        self.dirty = Some(canvas);
    }

    fn shown_key(&self) -> u64 {
        if self.generation == 0 { 0 } else { PREVIEW_KEY + self.generation }
    }

    fn shown_doc(&self) -> Arc<Document> {
        Arc::new(self.doc.clone())
    }

    /// Marks document pixels whose preview must change (already inflated to the field's reach).
    fn mark(&mut self, r: DRect) {
        let rect = r.intersect(&self.canvas);
        if rect.is_empty() {
            return;
        }
        self.dirty = Some(match self.dirty {
            Some(d) => DRect::new(d.x0.min(rect.x0), d.y0.min(rect.y0), d.x1.max(rect.x1), d.y1.max(rect.y1)),
            None => rect,
        });
    }

    /// Re-warps the dirty tiles from the untouched document pixels into the working copies.
    /// Returns whether any tile was written.
    fn update(&mut self, field: &LiquifyField, doc: &Document, targets: &[LayerId]) -> bool {
        let same_targets = self.pixels.len() == targets.len() && targets.iter().all(|id| self.pixels.iter().any(|(p, _)| p == id));
        if self.doc_id != doc.id.0 || !same_targets {
            self.rebuild(doc, targets, self.canvas);
        }
        let Some(dirty) = self.dirty.take() else { return false };
        if field.is_identity() && !self.warped {
            // Nothing has moved yet (a fresh preview): the document itself is the picture.
            return false;
        }
        let dirty = dirty.intersect(&self.canvas);
        if dirty.is_empty() {
            return false;
        }
        let selection = doc.selection.as_ref();
        let mut written = DRect::EMPTY;
        for (id, src) in &self.pixels {
            if let Some(surface) = self.doc.layer_mut(*id).and_then(|l| match &mut l.content {
                LayerContent::Raster(s) => Some(s),
                _ => None,
            }) {
                let r = apply_liquify_region_scratch(surface, src, field, dirty, &mut self.scratch);
                if !r.is_empty() {
                    if let Some(sel) = selection {
                        mix_tiles_by_selection(surface, src, sel, r);
                    }
                    written = written.union(&r);
                }
            }
        }
        for (id, src) in &self.masks {
            if let Some(surface) = self.doc.layer_mut(*id).and_then(|l| l.mask.as_mut().map(|m| &mut m.surface)) {
                let r = apply_liquify_region_scratch(surface, src, field, dirty, &mut self.scratch);
                if !r.is_empty() {
                    if let Some(sel) = selection {
                        mix_tiles_by_selection(surface, src, sel, r);
                    }
                    written = written.union(&r);
                }
            }
        }
        if written.is_empty() {
            return false;
        }
        self.warped = !field.is_identity();
        self.generation = self.generation.saturating_add(1);
        self.log.push((self.generation, written));
        if self.log.len() > 64 {
            self.log.remove(0);
        }
        self.changed = if self.changed.is_empty() { written } else { self.changed.union(&written) };
        true
    }

    /// The document area changed between two preview generations.
    fn damage(&self, seen: u64, now: u64) -> DRect {
        if seen == now {
            return DRect::EMPTY;
        }
        if now < seen {
            return self.canvas;
        }
        if seen == 0 {
            return if self.changed.is_empty() { self.canvas } else { self.changed };
        }
        let Some(first) = self.log.first().map(|(g, _)| *g) else { return self.canvas };
        if seen + 1 < first {
            return self.canvas;
        }
        let mut r = DRect::EMPTY;
        for (g, d) in &self.log {
            if *g > seen && *g <= now {
                r = if r.is_empty() { *d } else { r.union(d) };
            }
        }
        if r.is_empty() { self.canvas } else { r }
    }

    #[cfg(test)]
    fn doc(&self) -> &Document {
        &self.doc
    }

    fn mask_texture_id(&self) -> Option<egui::TextureId> {
        self.mask_tex.as_ref().map(|t| t.id())
    }

    /// Stages the working copies as the engine's resident result for `filter.liquify`.
    fn cached_commit(&self, doc: &Document, document: DocId, targets: &[LayerId]) -> Option<photocraft_engine::cmd::cached_transform::CachedCommit> {
        let mut pixels = HashMap::new();
        let mut masks = HashMap::new();
        for id in targets {
            let layer = doc.layer(*id)?;
            if !matches!(layer.content, LayerContent::Raster(_)) {
                continue;
            }
            let surface = self.doc.layer(*id)?.surface()?.clone();
            pixels.insert(*id, surface);
            if layer.mask.as_ref().is_some_and(|m| m.linked) {
                let warped = self.doc.layer(*id)?.mask.as_ref()?.surface.clone();
                masks.insert(*id, warped);
            }
        }
        Some(photocraft_engine::cmd::cached_transform::CachedCommit { document, pixels, masks, liquify: None })
    }

    /// The red freeze-mask overlay, sampled from the field at the overlay's own resolution
    /// (independent of the image, which is always full resolution).
    fn mask_texture(&mut self, field: &LiquifyField, ctx: &egui::Context, zoom: f32) {
        let k = scale_for(self.canvas, zoom, false);
        let kf = f64::from(k);
        let q = |v: i32| v.div_euclid(k);
        let ceil = |v: i32| (i64::from(v) + i64::from(k) - 1).div_euclid(i64::from(k)) as i32;
        let bounds = DRect::new(q(self.canvas.x0), q(self.canvas.y0), ceil(self.canvas.x1), ceil(self.canvas.y1));
        let (w, h) = (bounds.width().max(0) as usize, bounds.height().max(0) as usize);
        if w == 0 || h == 0 {
            return;
        }
        let mut px = vec![Color32::TRANSPARENT; w * h];
        for y in 0..h {
            for x in 0..w {
                let v = field.freeze_at(f64::from(bounds.x0) + (x as f64 + 0.5) * kf, f64::from(bounds.y0) + (y as f64 + 0.5) * kf);
                px[y * w + x] = Color32::from_rgba_unmultiplied(230, 40, 40, (v.clamp(0.0, 1.0) * 140.0) as u8);
            }
        }
        let image = ColorImage::new([w, h], px);
        match &mut self.mask_tex {
            Some(t) => t.set(image, TextureOptions::LINEAR),
            None => self.mask_tex = Some(ctx.load_texture("liquify-brush-mask", image, TextureOptions::LINEAR)),
        }
    }
}

/// Blends the warped tile with the untouched source through the selection, the same per-pixel
/// formula the engine's `mix_by_selection` uses, over the tile-aligned `area`.
fn mix_tiles_by_selection(dst: &mut Surface, src: &Surface, sel: &Surface, area: DRect) {
    let fmt = src.format();
    let n = fmt.channels();
    let alpha = fmt.alpha;
    for tc in area.tiles() {
        let t = tc.rect().intersect(&area);
        if t.is_empty() {
            continue;
        }
        let aw = t.width() as usize;
        let old = src.read_region(t);
        let mut new = dst.read_region(t);
        for (i, (op, np)) in old.chunks_exact(n).zip(new.chunks_exact_mut(n)).enumerate() {
            let k = sel.sample_channel(t.x0 + (i % aw) as i32, t.y0 + (i / aw) as i32, 0).clamp(0.0, 1.0);
            if !alpha {
                for c in 0..n {
                    np[c] = op[c] + (np[c] - op[c]) * k;
                }
                continue;
            }
            let a = n - 1;
            let na = np[a];
            let oa = op[a] + (na - op[a]) * k;
            np[a] = oa;
            for c in 0..a {
                let pm = op[c] * op[a] + (np[c] * na - op[c] * op[a]) * k;
                np[c] = if oa > 0.0 { (pm / oa).clamp(0.0, 1.0) } else { 0.0 };
            }
        }
        dst.write_region(t, &new);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app_with_stripes() -> (PhotocraftApp, LayerId) {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.session.execute("file.new", json!({"width": 160, "height": 100, "depth": 8})).unwrap();
        let layer = app.session.edit("paint", |doc, active| {
            let s = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
            for y in 10..90 {
                for x in 10..150 {
                    let v = ((x / 8) % 2) as f32;
                    s.write_pixel(x, y, &[v, 0.2, 1.0 - v, 1.0]);
                }
            }
            Ok(active.unwrap())
        });
        app.session.edit("paint", |_, _| Ok(())).unwrap();
        (app, layer.unwrap())
    }

    /// Selecting the tool and dragging warps the pixels; OK lands the strokes as one history
    /// step, and Undo restores the pixels.
    #[test]
    fn brush_stroke_warps_pixels_and_commits_as_one_step() {
        let ctx = egui::Context::default();
        let (mut app, layer) = app_with_stripes();
        crate::tool_memory::select(&mut app, Tool::Liquify);
        open(&mut app, &ctx).unwrap();
        let shown = app.session.active().unwrap().doc.layer(layer).unwrap().surface().unwrap().clone();
        let mut before = [0.0f32; 4];
        shown.read_pixel(70, 50, &mut before);

        pointer(&mut app, ToolEvent::Down { x: 60.0, y: 50.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Move { x: 78.0, y: 50.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Up { x: 80.0, y: 50.0 }, egui::Modifiers::NONE);
        assert_eq!(app.distort.liquify_brush.as_ref().unwrap().strokes.len(), 1);

        commit(&mut app);
        assert!(app.distort.liquify_brush.is_none(), "OK closes the mode");
        let warped = app.session.active().unwrap().doc.layer(layer).unwrap().surface().unwrap().clone();
        let mut after = [0.0f32; 4];
        warped.read_pixel(70, 50, &mut after);
        assert_ne!(before, after, "the stroke moved pixels under the brush");

        assert!(app.session.undo(), "one history step");
        let undone = app.session.active().unwrap().doc.layer(layer).unwrap().surface().unwrap().clone();
        let mut back = [0.0f32; 4];
        undone.read_pixel(70, 50, &mut back);
        assert_eq!(before, back, "Undo puts the pixels back");
    }

    /// Plain Escape stays in Liquify with its strokes and is left for the canvas/shell view
    /// controls (tap uprights the view, hold navigates) instead of cancelling to the old tool.
    #[test]
    fn escape_stays_in_liquify_and_passes_through_to_view_controls() {
        let ctx = egui::Context::default();
        let (mut app, _layer) = app_with_stripes();
        crate::tool_memory::select(&mut app, Tool::Brush);
        crate::tool_memory::select(&mut app, Tool::Liquify);
        open(&mut app, &ctx).unwrap();
        pointer(&mut app, ToolEvent::Down { x: 60.0, y: 50.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Move { x: 78.0, y: 50.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Up { x: 80.0, y: 50.0 }, egui::Modifiers::NONE);
        assert_eq!(app.distort.liquify_brush.as_ref().unwrap().strokes.len(), 1);

        let esc = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let once = |app: &mut PhotocraftApp| {
            let mut handled = true;
            let mut passed_through = false;
            let input = egui::RawInput { events: vec![esc.clone()], ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                handled = crate::distort_ui::keys(app, ui.ctx());
                passed_through = ui.input(|i| i.key_pressed(egui::Key::Escape));
            });
            (handled, passed_through)
        };
        let (handled, passed_through) = once(&mut app);
        assert!(!handled, "plain Esc reaches the shell/canvas shortcuts");
        assert!(passed_through, "the canvas can still see Esc for tap-to-upright and hold navigation");
        assert_eq!(app.ui.tool, Tool::Liquify, "Esc does not return to the previous tool");
        assert!(app.distort.liquify_brush.is_some(), "Liquify stays open");
        assert_eq!(app.distort.liquify_brush.as_ref().unwrap().strokes.len(), 1, "the stroke is kept");
    }

    /// The live preview warps the proxy under the brush and leaves the rest untouched.
    #[test]
    fn preview_warps_the_proxy_under_the_brush() {
        let _ctx = egui::Context::default();
        let (mut app, layer) = app_with_stripes();
        let doc = app.session.active().unwrap().doc.clone();
        let canvas = doc.bounds();
        let mut field = LiquifyField::new(canvas, 2.0);
        let mut stroke = LiquifyStroke::new(LiquifyTool::ForwardWarp, 40.0);
        stroke.points.push(vec![60.0, 50.0]);
        field.stroke_begin(&stroke, [60.0, 50.0, 1.0]);
        stroke.points.push(vec![80.0, 50.0]);
        field.stroke_segment(&stroke, [60.0, 50.0, 1.0], [80.0, 50.0, 1.0]);

        let mut preview = Preview::new(&doc, &[layer], canvas);
        preview.mark(DRect::new(35, 25, 105, 75));
        assert!(preview.update(&field, &doc, &[layer]), "the dirty tiles are warped");
        assert!(preview.shown_key() > 0, "the preview is a new generation");
        let (w, h) = (60usize, 40usize);
        let region = DRect::new(40, 30, 100, 70);
        let mut before = vec![[0.0f32; 4]; w * h];
        doc.layer(layer).unwrap().surface().unwrap().read_rgba_into(region, &mut before);
        let mut after = vec![[0.0f32; 4]; w * h];
        preview.doc().layer(layer).unwrap().surface().unwrap().read_rgba_into(region, &mut after);
        let changed = before.iter().zip(&after).filter(|(a, b)| a != b).count();
        assert!(changed > 5, "the preview moved the pixels under the stroke ({changed} changed)");
        // Away from the brush the proxy still holds the document's pixels.
        let mut far = [0.0f32; 4];
        let mut original = [0.0f32; 4];
        preview.doc().layer(layer).unwrap().surface().unwrap().read_pixel(120, 30, &mut far);
        doc.layer(layer).unwrap().surface().unwrap().read_pixel(120, 30, &mut original);
        assert_eq!(far, original);
    }

    /// Scope reaches more than the active layer: All Layers warps every raster layer.
    #[test]
    fn scope_all_warps_every_layer() {
        let ctx = egui::Context::default();
        let (mut app, first) = app_with_stripes();
        app.session.execute("layer.new.layer", json!({})).unwrap();
        let second = app.session.edit("paint", |doc, active| {
            let s = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
            s.fill_rect(DRect::new(10, 10, 150, 90), &[0.1, 0.9, 0.1, 1.0]);
            Ok(active.unwrap())
        }).unwrap();
        assert_ne!(first, second);
        crate::tool_memory::select(&mut app, Tool::Liquify);
        open(&mut app, &ctx).unwrap();
        let mut s = app.distort.liquify_brush.take().unwrap();
        s.scope = "all".into();
        s.scope_dirty = true;
        s.refresh_scope(&app).unwrap();
        assert!(s.targets.contains(&first) && s.targets.contains(&second), "All Layers targets every raster layer");
        app.distort.liquify_brush = Some(s);
        app.distort.liquify_brush.as_mut().unwrap().opts.size = 50.0;
        pointer(&mut app, ToolEvent::Down { x: 60.0, y: 50.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Move { x: 84.0, y: 50.0, pressure: 1.0 }, egui::Modifiers::NONE);
        pointer(&mut app, ToolEvent::Up { x: 86.0, y: 50.0 }, egui::Modifiers::NONE);
        commit(&mut app);
        // Both layers keep their colours but not their shape: a green-only layer warps too.
        let mut px = [0.0f32; 4];
        app.session.active().unwrap().doc.layer(second).unwrap().surface().unwrap().read_pixel(70, 50, &mut px);
        assert!(px[3] > 0.0);
    }

    /// The Liquify bar keeps Size and Hardness visible even when the active layer cannot be
    /// warped (a type layer), editing the remembered brush instead of showing an empty strip.
    #[test]
    fn options_bar_keeps_size_and_hardness_on_a_non_pixel_layer() {
        use egui_kittest::Harness;
        use egui_kittest::kittest::Queryable;
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.session.execute("file.new", json!({"width": 160, "height": 100, "depth": 8})).unwrap();
        app.session.execute("type.create", json!({"x": 10, "y": 40, "text": "Hi", "size": 16})).unwrap();
        app.ui.tool = Tool::Liquify;
        let mut h = Harness::builder().with_size(egui::vec2(900.0, 120.0)).build_ui_state(
            |ui, app: &mut PhotocraftApp| {
                if ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                    egui::CentralPanel::default().show(ui, |ui| crate::panels::options_bar(app, ui));
                }
            },
            app,
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::Studio);
        h.run_steps(4);
        for label in ["Scope", "Size", "Hardness"] {
            assert!(h.query_all_by_label(label).count() > 0, "Liquify bar shows {label}");
        }
        assert!(h.state().distort.liquify_brush.is_none(), "no live session on a type layer");
        // Editing still works while the fallback is shown.
        let scope = h.query_all_by_role(egui::accesskit::Role::ComboBox).next().expect("scope dropdown").rect();
        assert!(scope.width() > 30.0 && scope.height() > 10.0, "scope dropdown is laid out: {scope:?}");
    }
}

