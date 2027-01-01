//! The C2 Color panel layout: the reference application's own, side by side with Photoshop's
//! modes in [`super::color_panel_ui`]. The source column at the field's left (the sampled pattern
//! on top, the solid colour and its complement under it, each a click that picks what the brush
//! paints), a large saturation/brightness field with its hue strip, the recent colours and the
//! image palette. The hex colour value is in the panel's right-click menu, not above the field.
//!
//! The geometry is the reference's 54 : 8 : 168 : 8 : 25 strip at the panel's width, so the whole
//! panel scales with the dock instead of its height.

use std::sync::Arc;

use egui::{Color32, CornerRadius, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use serde_json::json;

use crate::PhotocraftApp;
use crate::panels::c32;
use crate::panels::color::{PALETTE_PICKER, PALETTE_WIDTH, PickerMarks, hsva_color32, hsva_srgb, palette_scale, srgb_bytes, srgb_hsva};
use crate::theme::Tokens;

/// The source column at the field's left, as the reference palette draws it: the sampled pattern
/// on top, the solid colour and its complement under it, then the recent swatches. Clicking the
/// top chip picks 图案, clicking the solid chip (or the complement) picks the solid colour — no
/// text switch above the panel.
///
/// 图案 can be picked before any pattern is sampled: with no patch (or after a solid pick,
/// `pattern_solid`) the brush paints the solid foreground colour, and the top chip shows that
/// colour until a sample arrives. A sampled patch is shown but not active while the solid colour
/// paints; the solid chip tells the two modes apart by its frame.
fn sources(app: &mut PhotocraftApp, ui: &mut egui::Ui, r: Rect) {
    let t = Tokens::get(ui.ctx());
    let width = r.width();
    let scale = width / 54.0;
    let pattern = app.session.tools.brush.pattern_enabled;
    let solid_output = app.session.tools.brush.pattern_solid;
    let foreground = app.session.tools.foreground;
    // Top chip: the sampled pattern. The frame marks 图案 as the armed source.
    let top = Rect::from_min_size(r.min, vec2(width, width));
    let response = ui.interact(top, ui.id().with("c2-pattern"), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Sampled Pattern"));
    crate::widgets::checker_rounded(ui.painter(), top, 6.0 * scale, t.radius_sm);
    let patch = app.session.tools.brush.sampled_pattern.as_ref();
    if let Some(patch) = patch
        && !(pattern && solid_output)
    {
        let tex = pattern_preview(ui, patch);
        ui.painter().image(tex.id(), top.shrink(1.), Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)), Color32::WHITE);
    } else if pattern || patch.is_some() {
        // 图案 with no patch yet, or after a solid pick, paints the solid colour: show what it paints.
        ui.painter().rect_filled(top.shrink(1.), t.radius_sm, c32(foreground));
    }
    ui.painter().rect_stroke(top, t.radius_sm, Stroke::new(if pattern { 2. } else { 1. }, if pattern { t.accent } else { t.field_border }), StrokeKind::Inside);
    if response.on_hover_text(tl!("Use Sampled Pattern")).clicked() {
        app.ui.color_panel.background = false;
        let _ = app.run("tools.setColorSource", json!({"pattern": true}));
    }
    // Under it: the solid colour (the bigger part of the row) and its complement, as the reference.
    let gap = 3. * scale;
    let square = width * 0.62;
    let row = Rect::from_min_size(pos2(r.left(), top.bottom() + 5. * scale), vec2(width, square));
    let solid = Rect::from_min_size(row.min, vec2(square, square));
    let solid_resp = ui.interact(solid, ui.id().with("c2-solid"), Sense::click());
    solid_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Solid Color"));
    ui.painter().rect_filled(solid, t.radius_sm, c32(foreground));
    ui.painter().rect_stroke(solid, t.radius_sm, Stroke::new(if pattern { 1. } else { 2. }, if pattern { t.field_border } else { t.accent }), StrokeKind::Inside);
    if solid_resp.double_clicked() {
        crate::color_picker_ui::open(app, "foreground");
    }
    if solid_resp.on_hover_text(tl!("Monochrome")).clicked() {
        app.ui.color_panel.background = false;
        if app.session.tools.brush.pattern_enabled {
            let _ = app.run("tools.setColorSource", json!({"pattern": false}));
        }
    }
    // The complementary colour of the foreground: click it to paint with it (solid mode).
    let c = srgb_hsva(foreground);
    let complement = egui::ecolor::Hsva::new((c.h + 0.5).rem_euclid(1.), c.s, c.v, 1.);
    let comp = Rect::from_min_size(pos2(solid.right() + gap, row.top()), vec2(width - square - gap, square));
    ui.painter().rect_filled(comp, t.radius_sm, hsva_color32(complement));
    ui.painter().rect_stroke(comp, t.radius_sm, Stroke::new(1., t.field_border), StrokeKind::Inside);
    if ui.interact(comp, ui.id().with("c2-complement"), Sense::click()).on_hover_text(tl!("Complementary Color")).clicked() {
        app.ui.color_panel.background = false;
        if app.session.tools.brush.pattern_enabled {
            let _ = app.run("tools.setColorSource", json!({"pattern": false}));
        }
        super::color_panel_ui::set_color(app, ui.ctx(), false, panels_srgb(complement));
    }
    // The recent colours: two to a row, four rows filling the column down to the field's bottom.
    let size = (width - 5. * scale) * 0.5;
    let row_gap = 3. * scale;
    let recent_top = row.bottom() + 5. * scale;
    let cell_h = ((r.bottom() - recent_top - 3.0 * row_gap) / 4.0).max(1.0);
    let recent = app.ui.color_panel.recent;
    for (i, c) in recent.into_iter().enumerate() {
        let recent = Rect::from_min_size(
            pos2(
                r.left() + (i % 2) as f32 * (size + 5. * scale),
                recent_top + (i / 2) as f32 * (cell_h + row_gap),
            ),
            vec2(size, cell_h),
        );
        ui.painter().rect_filled(recent, t.radius_sm, if c[3] > 0. { c32(c) } else { t.field });
        ui.painter().rect_stroke(recent, t.radius_sm, Stroke::new(1., t.field_border), StrokeKind::Inside);
        if c[3] > 0. && ui.interact(recent, ui.id().with(("c2-recent", i)), Sense::click()).clicked() {
            super::color_panel_ui::set_color(app, ui.ctx(), false, [c[0], c[1], c[2]]);
        }
    }
}

/// Corner radius of the C2 field and hue strip, in points.
const PICKER_CORNER: u8 = 3;

/// The saturation/brightness gradient's pixels for `hue`, top row v = 1 and the right column s = 1.
fn sv_image(hue: f32) -> egui::ColorImage {
    let n = 33;
    let mut pixels = Vec::with_capacity(n * n);
    for y in 0..n {
        let v = 1. - y as f32 / (n - 1) as f32;
        for x in 0..n {
            let s = x as f32 / (n - 1) as f32;
            pixels.push(hsva_color32(egui::ecolor::Hsva::new(hue, s, v, 1.)));
        }
    }
    egui::ColorImage::new([n, n], pixels)
}

/// The SV gradient texture for `hue`, kept in one handle and re-uploaded only when the hue
/// changes (a texture lets the rounded field clip the gradient with GPU-filtered colours).
pub(crate) fn sv_texture_id() -> egui::Id {
    egui::Id::new("c2-sv-gradient")
}

fn sv_texture(ui: &egui::Ui, hue: f32) -> egui::TextureHandle {
    type Cache = (u32, egui::TextureHandle, egui::ColorImage);
    let id = sv_texture_id();
    let key = hue.to_bits();
    let cached = ui.data(|d| d.get_temp::<Cache>(id));
    if let Some((k, tex, _)) = &cached
        && *k == key
    {
        return tex.clone();
    }
    let image = sv_image(hue);
    let tex = match cached {
        Some((_, mut tex, _)) => {
            tex.set(image.clone(), egui::TextureOptions::LINEAR);
            tex
        }
        None => ui.ctx().load_texture("c2-sv-gradient", image.clone(), egui::TextureOptions::LINEAR),
    };
    ui.data_mut(|d| d.insert_temp(id, (key, tex.clone(), image)));
    tex
}

/// The vertical hue strip's texture (red at both ends): its colours never depend on the picked
/// hue, so it is built once and kept alive in the panel's temp data.
fn hue_texture(ui: &egui::Ui) -> egui::TextureHandle {
    let id = egui::Id::new("c2-hue-gradient");
    if let Some(tex) = ui.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return tex;
    }
    let n = 128;
    let pixels = (0..n)
        .map(|i| hsva_color32(egui::ecolor::Hsva::new(i as f32 / (n - 1) as f32, 1., 1., 1.)))
        .collect();
    let image = egui::ColorImage::new([1, n], pixels);
    let tex = ui.ctx().load_texture("c2-hue-gradient", image, egui::TextureOptions::LINEAR);
    ui.data_mut(|d| d.insert_temp(id, tex.clone()));
    tex
}

/// egui HSB back to the straight sRGB the tools store.
fn panels_srgb(h: egui::ecolor::Hsva) -> [f32; 3] {
    let c = hsva_srgb(h);
    [c[0], c[1], c[2]]
}

/// Cells across the pattern preview. The patch can be 2048 x 2048, so the preview is a texture
/// built once per sampled pattern rather than one filled quad per cell on every frame.
const PREVIEW_CELLS: usize = 28;

/// The sampled pattern as a small nearest-neighbour texture, cached until the pattern changes.
fn pattern_preview(ui: &egui::Ui, patch: &photocraft_paint::brush::ColorPattern) -> Arc<egui::TextureHandle> {
    type Key = (usize, u32, u32);
    let id = egui::Id::unique("c2-source-pattern-preview");
    let key: Key = (patch.pixels.as_ptr() as usize, patch.width, patch.height);
    if let Some((cached, tex)) = ui.data(|d| d.get_temp::<(Key, Arc<egui::TextureHandle>)>(id))
        && cached == key
    {
        return tex;
    }
    let n = PREVIEW_CELLS;
    let mut image = egui::ColorImage::new([n, n], vec![Color32::TRANSPARENT; n * n]);
    for y in 0..n {
        for x in 0..n {
            // Cell centres, as the pixelated preview has always sampled them.
            let sx = (x as u32 * patch.width / n as u32).min(patch.width.saturating_sub(1));
            let sy = (y as u32 * patch.height / n as u32).min(patch.height.saturating_sub(1));
            let at = sy as usize * patch.width as usize + sx as usize;
            if let Some(c) = patch.pixels.get(at) {
                image[(x, y)] = c32(*c);
            }
        }
    }
    let tex = Arc::new(ui.ctx().load_texture("c2-source-pattern", image, egui::TextureOptions::NEAREST));
    ui.data_mut(|d| d.insert_temp(id, (key, tex.clone())));
    tex
}

/// The C2 Color tab: the source column (sampled pattern over the solid colour), the
/// saturation/brightness field, its hue strip and the recent colours. The pattern itself comes
/// from the eyedropper on the canvas (`document.samplePattern`); until one is sampled, 图案 paints
/// the solid foreground colour. The hex colour value lives in the panel's right-click menu (the
/// panel menu), where it can be typed, copied and confirmed onto the solid colour.
pub(crate) fn show(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let background = app.ui.color_panel.background;
    // The reference's 54 : 8 : 168 : 8 : 25 strip is a fixed point size (PaletteLayerPanels:
    // `scale = 1`, core 168, source 54, hue 25, gap 8). The picker stays a 168 pt square
    // whatever the dock's width, so the panel's height never follows the dock; a narrower dock
    // shrinks the strip evenly instead of clipping, and a wider one centres it.
    let width = ui.available_width().max(1.);
    let scale = palette_scale(width);
    let left = 54. * scale;
    let side = PALETTE_PICKER * scale;
    let pad = ((width - PALETTE_WIDTH * scale) / 2.).max(0.);
    let (rect, _) = ui.allocate_exact_size(vec2(width, side), Sense::hover());
    sources(app, ui, Rect::from_min_size(rect.min + vec2(pad, 0.), vec2(left, side)));
    let square = Rect::from_min_size(pos2(rect.min.x + pad + left + 8. * scale, rect.min.y), vec2(side, side));
    let strip = Rect::from_min_size(pos2(square.right() + 8. * scale, square.top()), vec2(25. * scale, square.height()));

    let key = egui::Id::new(("c2-hue", background));
    let color = if background { app.session.tools.background } else { app.session.tools.foreground };
    let raw = srgb_hsva(color);
    // A grey carries no hue of its own and black neither hue nor saturation: remember what the
    // field last showed so its knob does not jump (#3228).
    let remembered = ui.data(|d| d.get_temp::<(f32, f32)>(key)).unwrap_or((raw.h, raw.s));
    let mut h = raw;
    if h.s < 0.01 {
        h.h = remembered.0;
    }
    if h.v < 0.04 && h.s < remembered.1 {
        h.s += (remembered.1 - h.s) * (1. - h.v / 0.04).clamp(0., 1.);
    }

    // 1. Read the pointer first. `pick_pos` picks on the press itself and follows a drag from the
    //    first pixel instead of waiting for egui's drag threshold (the Hue Cube's field and strip
    //    already do, #7793), so a hue slide responds at once and the square, the knob, the hue
    //    indicator and the source chips below all show this frame's pick instead of trailing a
    //    frame behind.
    let sv_response = ui.interact(square, ui.id().with("c2-sv"), Sense::click_and_drag());
    let hue_response = ui.interact(strip, ui.id().with("c2-hue"), Sense::click_and_drag());
    let sv_pick = crate::widgets::pick_pos(&sv_response);
    let hue_pick = crate::widgets::pick_pos(&hue_response);
    let mut adjusted = false;
    if let Some(p) = hue_pick {
        // Clamped, not wrapped: dragging past the strip's end stays at red instead of jumping
        // back to the other end.
        let hue = ((p.y - strip.top()) / strip.height()).clamp(0., 1.).min(0.9999);
        if (hue - h.h).abs() > 1e-6 {
            h.h = hue;
            adjusted = true;
        }
    }
    if let Some(p) = sv_pick {
        let s = ((p.x - square.left()) / square.width()).clamp(0., 1.);
        let v = (1. - (p.y - square.top()) / square.height()).clamp(0., 1.);
        if (s - h.s).abs() > 1e-6 || (v - h.v).abs() > 1e-6 {
            h.s = s;
            h.v = v;
            adjusted = true;
        }
    }
    let picked = sv_pick.is_some() || hue_pick.is_some();
    let mut changed = adjusted;
    if picked {
        let rgb = panels_srgb(h);
        let bytes = srgb_bytes([rgb[0], rgb[1], rgb[2], 1.0]);
        if bytes != srgb_bytes(color) {
            super::color_panel_ui::set_color(app, ui.ctx(), background, rgb);
            changed = true;
        } else if !background {
            // Same colour picked again: no recolour, but picking the solid colour while 图案 is
            // armed still switches 图案 to paint it (see `apply_color::foreground_changed`).
            crate::apply_color::keep_pattern_solid(app);
        }
    }
    if changed {
        ui.ctx().request_repaint();
    }
    if picked || (raw.s > 0.001 && (raw.v > 0.04 || raw.s > remembered.1)) {
        ui.data_mut(|d| d.insert_temp(key, (h.h, h.s)));
    }
    sv_response.widget_info(|| egui::WidgetInfo::slider(true, f64::from(h.v), "Saturation / Brightness"));
    // "Hue Strip", not "Hue": the 颜色数值 rows below the swatches own "Hue", and two nodes with
    // one name would make either of them ambiguous.
    hue_response.widget_info(|| egui::WidgetInfo::slider(true, f64::from(h.h * 360.0), "Hue Strip"));

    // 2. Paint with the settled colour. The gradients stay on the panel's own layer as rounded
    //    textures; the knob and the hue indicator go on the floating overlay so they are not cut
    //    at the field's edge and can cover the dock chrome above the panel.
    let mut marks = PickerMarks::default();
    let uv = Rect::from_min_max(pos2(0., 0.), pos2(1., 1.));
    let sv_tex = sv_texture(ui, h.h);
    ui.painter().add(egui::epaint::RectShape::filled(square, CornerRadius::same(PICKER_CORNER), Color32::WHITE).with_texture(sv_tex.id(), uv));
    let knob_at = pos2(square.left() + h.s * square.width(), square.top() + (1. - h.v) * square.height());
    marks.knob(knob_at, hsva_color32(h), scale);
    let hue_tex = hue_texture(ui);
    ui.painter().add(egui::epaint::RectShape::filled(strip, CornerRadius::same(PICKER_CORNER), Color32::WHITE).with_texture(hue_tex.id(), uv));
    let y = strip.top() + h.h * strip.height();
    marks.line_segment(
        pos2(strip.left() - 2., y),
        pos2(strip.right() + 2., y),
        Stroke::new(2., Tokens::get(ui.ctx()).text),
    );
    if square.intersects(ui.clip_rect()) || strip.intersects(ui.clip_rect()) {
        marks.paint(ui.ctx(), "c2");
    }

    // Store completed selections, not every intermediate colour along a drag.
    if !ui.input(|i| i.pointer.any_down()) {
        let current = if background { app.session.tools.background } else { app.session.tools.foreground };
        let recent = &mut app.ui.color_panel.recent;
        if current[3] > 0. && srgb_bytes(recent[0]) != srgb_bytes(current) {
            recent.rotate_right(1);
            recent[0] = current;
        }
    }
}
