//! C3's 柳叶笔 (Lasso Fill) input, commit and drag preview.
//!
//! The gesture is an ordinary [`Drag`](crate::canvas::Drag) of [`Tool::LassoFill`]: the press
//! starts it, moves append points every 4 document pixels (C3's mask sampling step), and the
//! release rasterizes the outline and runs `paint.lassoFill`. While dragging, the outline is
//! stroked and the area it will fill is shown as a texture built from the same coverage the
//! command paints, scaled down so a large lasso costs little to preview.

use std::sync::atomic::{AtomicU64, Ordering};

use egui::{Color32, ColorImage, TextureHandle, TextureOptions};

use crate::PhotocraftApp;
use crate::canvas::{Drag, ViewXform, paint_target};
use crate::state::Tool;

/// Preview textures are at most this long on their longer side.
const PREVIEW_MAX: f32 = 640.0;
/// Rebuild the preview at most this often (seconds), so a fast drag doesn't upload a texture per
/// pointer sample.
const PREVIEW_INTERVAL: f64 = 0.04;

/// The live preview texture and the document rectangle it covers.
#[derive(Default)]
pub(crate) struct PreviewState {
    texture: Option<TextureHandle>,
    /// Document pixel origin of the texture's top-left corner.
    doc: [i32; 2],
    /// Document pixels per texture pixel.
    scale: f32,
    size: [usize; 2],
    key: u64,
    last: f64,
}

impl PreviewState {
    pub(crate) fn clear(&mut self) {
        self.texture = None;
        self.key = 0;
    }
}

/// Rebuilds the preview texture when the outline changed enough. Called once per frame before the
/// drag is borrowed for drawing.
pub(crate) fn prepare(app: &mut PhotocraftApp, ctx: &egui::Context) {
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
    let key = outline_key(&points, mode);
    if app.lasso_fill_preview.key == key {
        return;
    }
    let now = ctx.input(|i| i.time);
    if app.lasso_fill_preview.texture.is_some() && now - app.lasso_fill_preview.last < PREVIEW_INTERVAL {
        return;
    }
    let Some(st) = app.session.active() else {
        app.lasso_fill_preview.clear();
        return;
    };
    let clip = st.doc.bounds();
    let mut min = (f32::INFINITY, f32::INFINITY);
    let mut max = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &(x, y) in &points {
        min = (min.0.min(x), min.1.min(y));
        max = (max.0.max(x), max.1.max(y));
    }
    let area = photocraft_geom::Rect::new(
        (min.0.floor() as i32).max(clip.x0),
        (min.1.floor() as i32).max(clip.y0),
        (max.0.ceil() as i32).min(clip.x1),
        (max.1.ceil() as i32).min(clip.y1),
    );
    if area.is_empty() {
        app.lasso_fill_preview.clear();
        return;
    }
    let scale = (area.width().max(area.height()) as f32 / PREVIEW_MAX).ceil().max(1.0);
    let (w, h) = ((area.width() as f32 / scale).ceil() as usize, (area.height() as f32 / scale).ceil() as usize);
    if w == 0 || h == 0 {
        app.lasso_fill_preview.clear();
        return;
    }
    let scaled: Vec<(f32, f32)> = points.iter().map(|&(x, y)| ((x - area.x0 as f32) / scale, (y - area.y0 as f32) / scale)).collect();
    let Some(cov) = photocraft_algo::lasso_fill::coverage(&scaled, photocraft_geom::Rect::new(0, 0, w as i32, h as i32), mode) else {
        app.lasso_fill_preview.clear();
        return;
    };
    let (aw, ah) = (cov.width(), cov.height());
    let (ax, ay) = (cov.area().x0, cov.area().y0);
    let mut image = ColorImage::new([aw, ah], vec![Color32::TRANSPARENT; aw * ah]);
    for y in 0..ah {
        for x in 0..aw {
            image.pixels[y * aw + x] = Color32::from_white_alpha((cov.at(ax + x as i32, ay + y as i32) * 255.0).round() as u8);
        }
    }
    let texture = ctx.load_texture("lasso-fill-preview", image, TextureOptions::LINEAR);
    app.lasso_fill_preview = PreviewState {
        texture: Some(texture),
        doc: [
            area.x0 + (cov.area().x0 as f32 * scale).round() as i32,
            area.y0 + (cov.area().y0 as f32 * scale).round() as i32,
        ],
        scale,
        size: [aw, ah],
        key,
        last: now,
    };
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

/// Paints the lasso on release: `paint.lassoFill` with the options bar's fill rule, mode,
/// opacity, strength and colour jitter. The erase key held at the press (C) outputs the
/// transparent colour, as C3's `outputsEraser`.
pub(crate) fn commit(app: &mut PhotocraftApp, d: &Drag) {
    app.lasso_fill_preview.clear();
    let points: Vec<[f64; 2]> = d.points.iter().map(|p| [p[0], p[1]]).collect();
    if points.len() < 3 {
        return;
    }
    static NEXT_SEED: AtomicU64 = AtomicU64::new(1);
    let seed = NEXT_SEED.fetch_add(1, Ordering::Relaxed);
    let o = app.ui.tool_options.clone();
    let color = o.lasso_fill_color.unwrap_or(app.session.tools.foreground);
    let mode = if d.transparent || o.lasso_fill_clear { "clear".to_string() } else { o.lasso_fill_blend_mode.label().to_string() };
    let params = serde_json::json!({
        "points": points,
        "fillMode": o.lasso_fill_mode,
        "opacity": o.lasso_fill_opacity,
        "mode": mode,
        "strength": o.lasso_fill_strength,
        "colorJitter": o.lasso_fill_color_jitter,
        "color": color,
        "seed": seed,
        "target": paint_target(app),
    });
    if let Err(e) = app.run("paint.lassoFill", params) {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}

/// Shows the fill preview under the pointer. C3 draws no white outline while the lasso is live:
/// the fill itself is the only feedback, so the released fill never replaces a different edge.
pub(crate) fn draw(app: &PhotocraftApp, painter: &egui::Painter, xf: &ViewXform, d: &Drag) {
    let Some(p) = &app.lasso_fill_preview.texture else {
        return;
    };
    let state = &app.lasso_fill_preview;
    let (w, h) = (state.size[0] as f32 * state.scale, state.size[1] as f32 * state.scale);
    let (x0, y0) = (state.doc[0] as f32, state.doc[1] as f32);
    let (x1, y1) = (x0 + w, y0 + h);
    let tint = if d.transparent || app.ui.tool_options.lasso_fill_clear {
        Color32::from_rgba_unmultiplied(210, 210, 210, 110)
    } else {
        let fg = app.ui.tool_options.lasso_fill_color.unwrap_or(app.session.tools.foreground);
        Color32::from_rgba_unmultiplied(
            (fg[0].clamp(0.0, 1.0) * 255.0) as u8,
            (fg[1].clamp(0.0, 1.0) * 255.0) as u8,
            (fg[2].clamp(0.0, 1.0) * 255.0) as u8,
            (fg[3].clamp(0.0, 1.0) * (app.ui.tool_options.lasso_fill_opacity / 100.0).clamp(0.0, 1.0) * 255.0) as u8,
        )
    };
    let mut mesh = egui::Mesh::with_texture(p.id());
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

#[cfg(test)]
mod tests {
    use egui::{Modifiers, PointerButton, Pos2, vec2};
    use egui_kittest::Harness;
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

    /// The options bar's Colour property wins over the foreground: C3 keeps a colour per tool.
    #[test]
    fn the_lasso_colour_option_paints_that_colour() {
        let mut h = harness();
        h.state_mut().ui.tool_options.lasso_fill_color = Some([0.0, 0.0, 1.0, 1.0]);
        let c = h.state().last_canvas_rect.center();
        let r = 60.0;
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
        assert!(inside[2] > 0.9 && inside[0] < 0.1, "the tool colour (blue) paints: {inside:?}");
    }
}
