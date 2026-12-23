//! Shape stroke geometry controls shared by the tool defaults and Properties.
use egui::{Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use crate::theme::Tokens;
use photocraft_doc::{LineCap, LineJoin, ShapeStroke, StrokeAlign};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Colour and width stay in their existing controls. These options never replace a shape's paint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StrokeOptions {
    pub align: StrokeAlign,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter_limit: f32,
    pub dashes: Vec<f32>,
    pub dash_offset: f32,
    pub opacity: f32,
}

impl Default for StrokeOptions {
    fn default() -> Self {
        Self::from(&ShapeStroke::default())
    }
}

impl From<&ShapeStroke> for StrokeOptions {
    fn from(s: &ShapeStroke) -> Self {
        Self { align: s.align, cap: s.cap, join: s.join, miter_limit: s.miter_limit, dashes: s.dashes.clone(), dash_offset: s.dash_offset, opacity: s.opacity }
    }
}

impl StrokeOptions {
    pub fn params(&self) -> Value {
        json!({"align": format!("{:?}", self.align).to_ascii_lowercase(),
            "cap": format!("{:?}", self.cap).to_ascii_lowercase(), "join": format!("{:?}", self.join).to_ascii_lowercase(),
            "miterLimit": self.miter_limit, "dashes": self.dashes, "dashOffset": self.dash_offset, "opacity": self.opacity * 100.0})
    }

    pub fn stroke(&self, width: f32, paint: photocraft_doc::Fill) -> ShapeStroke {
        ShapeStroke {
            width,
            paint,
            align: self.align,
            cap: self.cap,
            join: self.join,
            miter_limit: self.miter_limit,
            dashes: self.dashes.clone(),
            dash_offset: self.dash_offset,
            opacity: self.opacity,
        }
    }

    fn label(&self) -> &'static str {
        if self.dashes.is_empty() {
            "Solid"
        } else if self.dashes == [4.0, 2.0] {
            "Dashed"
        } else if self.dashes == [0.0, 2.0] && self.cap == LineCap::Round {
            "Dotted"
        } else {
            "Custom"
        }
    }

    fn preset(&mut self, name: &str) {
        self.dash_offset = 0.0;
        self.dashes = match name {
            "Dashed" => vec![4.0, 2.0],
            "Dotted" => {
                self.cap = LineCap::Round;
                vec![0.0, 2.0]
            }
            _ => Vec::new(),
        };
    }

    pub(crate) fn valid(&self) -> bool {
        self.stroke(3.0, photocraft_doc::Fill::Solid(photocraft_doc::Color::BLACK)).validate().is_ok()
    }
}

#[derive(Clone)]
struct DragCache {
    shape: photocraft_doc::ShapeLayer,
    clip: egui::Rect,
    image_rect: egui::Rect,
    texture: egui::TextureHandle,
}

/// The drag uses the committed vector rasterizer. Cache by geometry/style/visible region, and
/// cap proxy resolution so oversized windows cannot allocate a document-sized preview.
pub fn paint_shape_preview(painter: &egui::Painter, shape: &photocraft_doc::ShapeLayer) {
    let clip = painter.clip_rect();
    if !clip.is_finite() || clip.is_negative() {
        return;
    }
    let id = egui::Id::unique("shape-drag-render");
    let cached = painter.ctx().data(|d| d.get_temp::<DragCache>(id));
    let cache = cached.filter(|c| c.shape == *shape && c.clip == clip).or_else(|| {
        let scale = (2048.0 / clip.width().max(clip.height()).max(1.0)).min(1.0);
        let mut proxy = shape.clone();
        let tr = photocraft_geom::Affine { m: [scale as f64, 0.0, 0.0, scale as f64, -(clip.left() * scale) as f64, -(clip.top() * scale) as f64] };
        proxy.path = proxy.path.transform(&tr);
        if let Some(stroke) = proxy.stroke.as_mut() {
            stroke.width *= scale;
        }
        for style in proxy.component_styles.iter_mut().flatten() {
            if let Some(stroke) = style.stroke.as_mut() {
                stroke.width *= scale;
            }
        }
        let canvas = photocraft_geom::Rect::from_size(photocraft_geom::Size::new((clip.width() * scale).ceil() as u32, (clip.height() * scale).ceil() as u32));
        let compiled = photocraft_vector::CompiledShape::new(&proxy, photocraft_vector::DEFAULT_TOLERANCE, canvas);
        let bounds = compiled.bounds()?.intersect(&canvas);
        if bounds.is_empty() {
            return None;
        }
        let rgba = compiled.render_rgba(bounds);
        let bytes: Vec<u8> = rgba.iter().flat_map(|p| p.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)).collect();
        let texture = painter.ctx().load_texture(
            "shape-drag",
            egui::ColorImage::from_rgba_unmultiplied([bounds.width() as usize, bounds.height() as usize], &bytes),
            egui::TextureOptions::LINEAR,
        );
        let screen = |x: i32, y: i32| clip.min + vec2(x as f32, y as f32) / scale;
        Some(DragCache {
            shape: shape.clone(),
            clip,
            image_rect: egui::Rect::from_min_max(screen(bounds.x0, bounds.y0), screen(bounds.x1, bounds.y1)),
            texture,
        })
    });
    if let Some(cache) = cache {
        painter.image(cache.texture.id(), cache.image_rect, egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)), egui::Color32::WHITE);
        painter.ctx().data_mut(|d| d.insert_temp(id, cache));
    }
}

mod editor;

pub use editor::{StrokeEditor, button, compact_button};

fn open_frame_id() -> egui::Id {
    egui::Id::unique("shape-stroke-open-frame")
}

pub(super) fn mark_rendered(ctx: &egui::Context, key: &str) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(("shape-stroke-rendered", key)), pass));
}

/// A hidden options row or collapsed Appearance section no longer owns input.
/// Called after all options bars and Properties windows have had a chance to draw.
pub(crate) fn finish_frame(app: &mut crate::PhotocraftApp, ctx: &egui::Context) {
    let Some(e) = &app.ui.stroke_editor else { return };
    let shown = ctx.data(|d| d.get_temp::<u64>(egui::Id::unique(("shape-stroke-rendered", e.key.as_str()))));
    if shown != Some(ctx.cumulative_pass_nr()) {
        editor::close_children(ctx, &e.key);
        app.ui.stroke_editor = None;
    }
}

#[derive(Clone, Default)]
struct CanvasDismissal {
    held: bool,
    consumed_frame: Option<u64>,
}

/// Pressing the canvas dismisses this popup and consumes that entire gesture. In particular,
/// its release must not open a shape-size dialog or commit a shape dragged behind the popup.
pub(crate) fn dismiss_from_canvas(app: &mut crate::PhotocraftApp, response: &egui::Response) -> bool {
    let ctx = &response.ctx;
    let frame = ctx.cumulative_frame_nr();
    let was_open = app.ui.stroke_editor.is_some() || ctx.data(|d| d.get_temp::<u64>(open_frame_id())) == Some(frame);
    let (pressed, down) = ctx.input(|i| (i.pointer.any_pressed(), i.pointer.any_down()));
    let dismiss = was_open && pressed && response.contains_pointer();
    if dismiss && let Some(e) = app.ui.stroke_editor.take() {
        editor::close_children(ctx, &e.key);
        ctx.request_repaint();
    }
    ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_default::<CanvasDismissal>(egui::Id::unique("shape-stroke-canvas-dismissal"));
        state.held |= dismiss;
        let consumed = state.held || state.consumed_frame == Some(frame);
        if consumed {
            state.held = down;
            state.consumed_frame = Some(frame);
        }
        consumed
    })
}

/// Drop a popup whose source disappeared or changed outside this editor (including Undo).
pub(crate) fn sync_editor(app: &mut crate::PhotocraftApp, ctx: &egui::Context) {
    let Some(e) = &app.ui.stroke_editor else { return };
    let valid = if let Some((doc, layer)) = e.target {
        app.session.active().is_some_and(|st| {
            let locks = st.doc.effective_locks(layer);
            st.doc.id == doc
                && st.active_layer == Some(layer)
                && !locks.all
                && !locks.pixels
                && st.doc.layer(layer).is_some_and(|l| match &l.content {
                    photocraft_doc::LayerContent::Shape(shape) => shape.stroke.as_ref().map(StrokeOptions::from).unwrap_or_default() == e.original,
                    _ => false,
                })
        })
    } else {
        let tool = app.ui.tool;
        ((e.key == "tool-stroke" && crate::vector_ui::is_shape_tool(tool))
            || (e.key == "pen-stroke" && tool == crate::state::Tool::Pen && app.ui.tool_options.vector_mode == "shape"))
            && app.ui.tool_options.shape_stroke == e.original
    };
    if !valid {
        editor::close_children(ctx, &e.key);
        app.ui.stroke_editor = None;
    } else {
        // The options row can process a batched press+release before the canvas is drawn.
        // Keep the opening state for this frame so that click is still dismissal-only.
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| d.insert_temp(open_frame_id(), frame));
    }
}

/// The stroke alignment dropdown in Properties: how the stroke sits on the path — inside,
/// centered or outside — beside the line style dropdown, as in Photoshop's Appearance row.
/// Returns true when the user picks another alignment. Disabled while the shape has no stroke:
/// picking an alignment never turns a stroke on.
pub fn align_button(ui: &mut egui::Ui, align: &mut StrokeAlign, enabled: bool) -> bool {
    let t = crate::theme::Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(72.0, crate::widgets::VALUE_FIELD_H), if enabled { egui::Sense::click() } else { egui::Sense::hover() });
    let response = response.on_hover_text(tl!("Stroke alignment"));
    let hovered = enabled && response.hovered();
    crate::widgets::surface(ui, rect, if hovered { t.hover } else { t.field }, false);
    if !t.bevel {
        let border = if hovered { t.accent_border } else { t.field_border };
        ui.painter().rect_stroke(rect, t.radius_sm, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
    }
    let ink = if enabled { t.text_dim } else { t.text_faint };
    let glyph = egui::Rect::from_center_size(egui::pos2(rect.left() + 17.0, rect.center().y), vec2(14.0, 14.0));
    // Photoshop's stroke alignment button: the path's square with its four corner handles and the
    // stroke's filled square inside.
    ui.painter().rect_stroke(glyph.shrink(1.0), 1.0, egui::Stroke::new(1.2, ink), egui::StrokeKind::Inside);
    for corner in [glyph.left_top(), glyph.right_top(), glyph.left_bottom(), glyph.right_bottom()] {
        ui.painter().rect_filled(egui::Rect::from_center_size(corner, vec2(2.6, 2.6)), 0.0, ink);
    }
    ui.painter().rect_filled(egui::Rect::from_center_size(glyph.center(), vec2(5.4, 5.4)), 0.5, ink);
    let chevron = egui::Rect::from_center_size(egui::pos2(rect.right() - 11.0, rect.center().y), vec2(10.0, 10.0));
    crate::icons::paint(ui, chevron, "chevron-down", 10.0, ink);
    let name = |value: StrokeAlign| match value {
        StrokeAlign::Inside => tl!("Inside"),
        StrokeAlign::Center => tl!("Center"),
        StrokeAlign::Outside => tl!("Outside"),
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, format!("{}: {}", tl!("Stroke alignment"), name(*align))));
    let mut changed = false;
    if enabled {
        egui::Popup::menu(&response).show(|ui| {
            for (value, label) in [(StrokeAlign::Inside, "Inside"), (StrokeAlign::Center, "Center"), (StrokeAlign::Outside, "Outside")] {
                if ui.selectable_label(*align == value, tl!(label)).clicked() {
                    if *align != value {
                        *align = value;
                        changed = true;
                    }
                    ui.close();
                }
            }
        });
    }
    changed
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GlyphKind {
    Align,
    Cap,
    Join,
}

/// Draws the small Photoshop-style stroke geometry icons.
fn paint_stroke_glyph(painter: &egui::Painter, r: Rect, ink: Color32, kind: GlyphKind, index: usize) {
    match kind {
        GlyphKind::Align => {
            let path = r.shrink((r.width() * 0.18).max(1.5));
            painter.rect_stroke(path, 0.0, Stroke::new(1.0, ink), StrokeKind::Inside);
            for corner in [path.left_top(), path.right_top(), path.left_bottom(), path.right_bottom()] {
                painter.rect_filled(Rect::from_center_size(corner, vec2(2.1, 2.1)), 0.0, ink);
            }
            let band = match index {
                0 => path.shrink(2.0),
                1 => path,
                _ => path.expand(2.0),
            };
            painter.rect_stroke(band, 0.0, Stroke::new(1.4, ink), StrokeKind::Middle);
        }
        GlyphKind::Cap => {
            let y = r.center().y;
            let x0 = r.left() + 1.5;
            let x1 = r.right() - 1.5;
            let end = if index == 0 { x1 } else { x1 - 3.0 };
            painter.line_segment([pos2(x0, y), pos2(end, y)], Stroke::new(2.2, ink));
            match index {
                0 => {
                    painter.line_segment([pos2(x1, y - 3.8), pos2(x1, y + 3.8)], Stroke::new(1.2, ink));
                }
                1 => {
                    painter.circle_filled(pos2(end, y), 3.0, ink);
                }
                _ => {
                    painter.rect_filled(Rect::from_center_size(pos2((end + x1) / 2.0, y), vec2(5.6, 5.6)), 0.0, ink);
                }
            }
        }
        GlyphKind::Join => {
            let (x0, y0, x1, y1) = (r.left() + 1.5, r.top() + 1.5, r.right() - 1.5, r.bottom() - 1.5);
            let stroke = Stroke::new(2.1, ink);
            match index {
                0 => {
                    painter.line_segment([pos2(x0, y1), pos2(x0, y0)], stroke);
                    painter.line_segment([pos2(x0, y0), pos2(x1, y0)], stroke);
                }
                1 => {
                    let rad = (r.width().min(r.height()) * 0.32).max(3.0);
                    painter.line_segment([pos2(x0, y1), pos2(x0, y0 + rad)], stroke);
                    let c = pos2(x0 + rad, y0 + rad);
                    let pts: Vec<egui::Pos2> = (0..=6)
                        .map(|i| {
                            let a = std::f32::consts::PI + std::f32::consts::FRAC_PI_2 * i as f32 / 6.0;
                            pos2(c.x + rad * a.cos(), c.y + rad * a.sin())
                        })
                        .collect();
                    painter.add(egui::Shape::line(pts, stroke));
                    painter.line_segment([pos2(x0 + rad, y0), pos2(x1, y0)], stroke);
                }
                _ => {
                    let cut = (r.width().min(r.height()) * 0.32).max(3.0);
                    painter.line_segment([pos2(x0, y1), pos2(x0, y0 + cut)], stroke);
                    painter.line_segment([pos2(x0, y0 + cut), pos2(x0 + cut, y0)], stroke);
                    painter.line_segment([pos2(x0 + cut, y0), pos2(x1, y0)], stroke);
                }
            }
        }
    }
}

fn icon_dropdown(
    ui: &mut egui::Ui,
    width: f32,
    kind: GlyphKind,
    current: usize,
    labels: &[&str],
    prefix: &str,
) -> Option<usize> {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(width, crate::widgets::VALUE_FIELD_H), Sense::click());
    let current_name = tl!(labels.get(current).copied().unwrap_or(""));
    let full = format!("{}: {}", tl!(prefix), current_name);
    let response = response.on_hover_text(full.clone());
    let hovered = response.hovered();
    crate::widgets::surface(ui, rect, if hovered { t.hover } else { t.field }, false);
    if !t.bevel {
        let border = if response.has_focus() { t.accent } else if hovered { t.accent_border } else { t.field_border };
        ui.painter().rect_stroke(rect, t.radius_sm, Stroke::new(1.0, border), StrokeKind::Inside);
    }
    let ink = t.text_dim;
    let glyph = Rect::from_center_size(pos2(rect.left() + width * 0.5 - 4.0, rect.center().y), vec2(16.0, 16.0));
    paint_stroke_glyph(ui.painter(), glyph, ink, kind, current);
    let chevron = Rect::from_center_size(pos2(rect.right() - 11.0, rect.center().y), vec2(10.0, 10.0));
    crate::icons::paint(ui, chevron, "chevron-down", 10.0, ink);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, full.clone()));
    let mut picked = None;
    egui::Popup::menu(&response).show(|ui| {
        ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
        ui.set_min_width(78.0);
        for (i, label) in labels.iter().enumerate() {
            let selected = i == current;
            let (r, item) = ui.allocate_exact_size(vec2(72.0, 28.0), Sense::click());
            if selected {
                ui.painter().rect_filled(r, t.radius_sm, t.accent_soft);
            } else if item.hovered() {
                ui.painter().rect_filled(r, t.radius_sm, t.hover);
            }
            let ink = if selected { t.accent_text } else { t.text };
            paint_stroke_glyph(ui.painter(), Rect::from_center_size(r.center(), vec2(16.0, 16.0)), ink, kind, i);
            let item = item.on_hover_text(tl!(*label));
            item.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), tl!(*label)));
            if item.clicked() {
                picked = Some(i);
                ui.close();
            }
        }
    });
    picked
}

/// Properties' three Photoshop icon dropdowns under the fill/stroke row: stroke alignment
/// (inside / centered / outside), caps (flat / round / square) and corners (miter / round /
/// bevel). The three fields share the row's full width equally, flush with both panel sides.
/// They always stay clickable: a shape without a stroke still configures its geometry, which
/// becomes visible as soon as a stroke width is entered (Photoshop behaves the same way).
/// Returns true when the user picked another value.
pub fn geometry_row(ui: &mut egui::Ui, style: &mut StrokeOptions) -> bool {
    let gap = 4.0;
    let width = ((ui.available_width() - 2.0 * gap) / 3.0).max(40.0);
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        let align = matches!(style.align, StrokeAlign::Inside)
            .then_some(0)
            .or_else(|| matches!(style.align, StrokeAlign::Center).then_some(1))
            .unwrap_or(2);
        if let Some(i) = icon_dropdown(ui, width, GlyphKind::Align, align, &["Inside", "Center", "Outside"], "Stroke alignment") {
            let next = [StrokeAlign::Inside, StrokeAlign::Center, StrokeAlign::Outside][i];
            if next != style.align {
                style.align = next;
                changed = true;
            }
        }
        let cap = matches!(style.cap, LineCap::Butt)
            .then_some(0)
            .or_else(|| matches!(style.cap, LineCap::Round).then_some(1))
            .unwrap_or(2);
        if let Some(i) = icon_dropdown(ui, width, GlyphKind::Cap, cap, &["Butt / Flat", "Round", "Square"], "Caps") {
            let next = [LineCap::Butt, LineCap::Round, LineCap::Square][i];
            if next != style.cap {
                style.cap = next;
                changed = true;
            }
        }
        let join = matches!(style.join, LineJoin::Miter)
            .then_some(0)
            .or_else(|| matches!(style.join, LineJoin::Round).then_some(1))
            .unwrap_or(2);
        if let Some(i) = icon_dropdown(ui, width, GlyphKind::Join, join, &["Miter", "Round", "Bevel"], "Corners") {
            let next = [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel][i];
            if next != style.join {
                style.join = next;
                changed = true;
            }
        }
    });
    changed
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod shortcut_tests;
