//! Photoshop's live rectangle corner-radius controls for the Properties panel: the four radii in
//! one combined field, the 2×2 corner fields with their corner glyphs, and the link toggle between
//! the two rows. Every value is a whole number of points, like every other geometry field in the box.

use egui::{Align, Color32, Layout, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use crate::theme::{self, Tokens};
use crate::widgets::{VALUE_FIELD_H, surface, value_field_integer_named};

/// The largest radius a corner field accepts (the engine's own bound for a live rectangle).
const MAX_RADIUS: f32 = 100_000.0;
/// The radius drawn on the corner glyphs, in points.
const GLYPH_RADIUS: f32 = 4.5;
/// Width of a corner glyph's slot beside its field.
const GLYPH_W: f32 = 18.0;

#[derive(Clone, Default)]
struct SummaryDraft {
    text: String,
    /// First frame of the edit: take the keyboard focus and select the text.
    fresh: bool,
}

/// The radii in Photoshop's combined box order: top-left, top-right, bottom-right, bottom-left.
fn summary_text(radii: [f64; 4]) -> String {
    format!("{} {} {} {}", whole(radii[0]), whole(radii[1]), whole(radii[2]), whole(radii[3]))
}

fn whole(radius: f64) -> i64 {
    if radius.is_finite() { radius.round().clamp(0.0, f64::from(MAX_RADIUS)) as i64 } else { 0 }
}

/// A typed combined field: four spaces-separated radii (in the summary's order) or one radius for
/// every corner. Anything else is not an edit.
fn parse_summary(text: &str) -> Option<[f64; 4]> {
    let mut values: Vec<f64> = Vec::new();
    for token in text.split(|c: char| c.is_whitespace() || c == ',' || c == '，').filter(|t| !t.is_empty()) {
        let value: f32 = token.trim_end_matches("px").parse().ok()?;
        if !value.is_finite() {
            return None;
        }
        values.push(f64::from(value.round().clamp(0.0, MAX_RADIUS)));
    }
    match values.as_slice() {
        [one] => Some([*one; 4]),
        [a, b, c, d] => Some([*a, *b, *c, *d]),
        _ => None,
    }
}

/// The combined radius field above the corner fields. Shows all four radii; a click turns it into
/// a typed field where one value can be changed without touching the other three, even while the
/// corners are linked (as Photoshop's combined box does).
fn summary_field(ui: &mut Ui, radii: [f64; 4]) -> Option<[f64; 4]> {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width();
    let draft_id = ui.scope_id().with("corner-summary-draft");
    let editor_id = ui.scope_id().with("corner-summary-editor");
    let draft = ui.data(|d| d.get_temp::<SummaryDraft>(draft_id));
    let Some(SummaryDraft { mut text, fresh }) = draft else {
        let (rect, response) = ui.allocate_exact_size(vec2(width, VALUE_FIELD_H), Sense::click());
        surface(ui, rect, if response.hovered() { t.hover } else { t.field }, false);
        if !t.bevel {
            ui.painter().rect_stroke(rect, t.radius_sm, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
        }
        let shown = summary_text(radii);
        let galley = ui.painter().layout_no_wrap(shown.clone(), theme::mono(12.0), t.text);
        ui.painter().galley(pos2(rect.left() + 6.0, rect.center().y - galley.size().y / 2.0), galley, t.text);
        response.widget_info(|| egui::WidgetInfo::text_edit(ui.is_enabled(), &shown, &shown, tl!("Corner radius")));
        if response.clicked() {
            ui.data_mut(|d| d.insert_temp(draft_id, SummaryDraft { text: shown, fresh: true }));
            ui.ctx().memory_mut(|m| m.request_focus(editor_id));
            ui.ctx().request_repaint();
        }
        return None;
    };
    // Editing: the box keeps its field face and holds a text editor with the typed radii.
    let (rect, _) = ui.allocate_exact_size(vec2(width, VALUE_FIELD_H), Sense::hover());
    surface(ui, rect, t.field, false);
    ui.painter().rect_stroke(rect, t.radius_sm, Stroke::new(1.0, t.accent_border), StrokeKind::Inside);
    let edit = rect.shrink2(vec2(4.0, 2.0));
    let before = text.clone();
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(edit));
    let response = {
        let ui = &mut child;
        ui.style_mut().visuals.widgets.inactive.bg_fill = Color32::TRANSPARENT;
        ui.style_mut().visuals.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        ui.style_mut().visuals.widgets.inactive.bg_stroke = Stroke::NONE;
        ui.style_mut().visuals.widgets.hovered.bg_stroke = Stroke::NONE;
        ui.style_mut().visuals.widgets.hovered.weak_bg_fill = Color32::TRANSPARENT;
        ui.style_mut().visuals.widgets.active.bg_stroke = Stroke::NONE;
        ui.style_mut().visuals.widgets.active.bg_fill = Color32::TRANSPARENT;
        ui.style_mut().visuals.widgets.active.weak_bg_fill = Color32::TRANSPARENT;
        ui.style_mut().override_font_id = Some(theme::mono(12.0));
        ui.spacing_mut().interact_size.y = edit.height();
        ui.spacing_mut().button_padding = vec2(0.0, 0.0);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add(egui::TextEdit::singleline(&mut text).id(editor_id).frame(egui::Frame::NONE).margin(egui::Margin::ZERO).desired_width(f32::INFINITY))
        })
        .inner
    };
    if fresh {
        ui.ctx().memory_mut(|m| m.request_focus(response.id));
        crate::widgets::field_tab::select_all(ui.ctx(), response.id, &before);
    }
    let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
    let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
    if escape {
        ui.data_mut(|d| d.remove_temp::<SummaryDraft>(draft_id));
        return None;
    }
    if enter || response.lost_focus() {
        match parse_summary(&text) {
            Some(next) => {
                ui.data_mut(|d| d.remove_temp::<SummaryDraft>(draft_id));
                let current = radii.map(|r| whole(r) as f64);
                // Leaving the field untouched never writes a shape edit.
                return (next != current).then_some(next);
            }
            // A click away drops an unreadable entry; Enter keeps it open to correct.
            None if response.lost_focus() => {
                ui.data_mut(|d| d.remove_temp::<SummaryDraft>(draft_id));
                return None;
            }
            None => {
                ui.ctx().memory_mut(|m| m.request_focus(response.id));
            }
        }
    }
    if text != before || fresh {
        ui.data_mut(|d| d.insert_temp(draft_id, SummaryDraft { text, fresh: false }));
    }
    None
}

/// Points of a rounded square outline, clockwise from the top edge. `radii` is
/// `[top-left, top-right, bottom-right, bottom-left]`.
fn rounded_square(rect: Rect, radii: [f32; 4]) -> Vec<Pos2> {
    const STEPS: usize = 6;
    let limit = rect.width().min(rect.height()) / 2.0;
    let [tl, tr, br, bl] = radii.map(|r| r.clamp(0.0, limit));
    let (l, t, r, b) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let mut pts: Vec<Pos2> = Vec::with_capacity(4 * (STEPS + 2) + 1);
    pts.push(pos2(l + tl, t));
    pts.push(pos2(r - tr, t));
    fn arc_into(pts: &mut Vec<Pos2>, center: Pos2, radius: f32, from: f32, to: f32) {
        const STEPS: usize = 6;
        for i in 1..=STEPS {
            let angle = from + (to - from) * i as f32 / STEPS as f32;
            pts.push(center + vec2(angle.cos(), angle.sin()) * radius);
        }
    }
    if tr > 0.0 {
        arc_into(&mut pts, pos2(r - tr, t + tr), tr, -std::f32::consts::FRAC_PI_2, 0.0);
    } else {
        pts.push(pos2(r, t));
    }
    pts.push(pos2(r, b - br));
    if br > 0.0 {
        arc_into(&mut pts, pos2(r - br, b - br), br, 0.0, std::f32::consts::FRAC_PI_2);
    } else {
        pts.push(pos2(r, b));
    }
    pts.push(pos2(l + bl, b));
    if bl > 0.0 {
        arc_into(&mut pts, pos2(l + bl, b - bl), bl, std::f32::consts::FRAC_PI_2, std::f32::consts::PI);
    } else {
        pts.push(pos2(l, b));
    }
    pts.push(pos2(l, t + tl));
    if tl > 0.0 {
        arc_into(&mut pts, pos2(l + tl, t + tl), tl, std::f32::consts::PI, 3.0 * std::f32::consts::FRAC_PI_2);
    } else {
        pts.push(pos2(l, t));
    }
    let first = pts[0];
    pts.push(first);
    // Drop repeated points where a straight run meets an arc.
    pts.dedup_by(|a, b| (*a - *b).length_sq() < 0.01);
    pts
}

/// A corner glyph: a square whose one rounded corner is the field's corner (Photoshop's icons
/// beside the individual fields).
fn corner_glyph(ui: &mut Ui, corner: usize, label: &str) {
    let t = Tokens::get(ui.ctx());
    let (slot, response) = ui.allocate_exact_size(vec2(GLYPH_W, VALUE_FIELD_H), Sense::hover());
    let square = Rect::from_center_size(slot.center(), vec2(13.0, 13.0));
    let mut radii = [0.0_f32; 4];
    if let Some(r) = radii.get_mut(corner) {
        *r = GLYPH_RADIUS;
    }
    let pts = rounded_square(square, radii);
    ui.painter().add(egui::Shape::line(pts, Stroke::new(1.2, t.text_dim)));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, ui.is_enabled(), label));
    response.on_hover_text(label);
}

/// One row of the 2×2 corner fields: glyph, field, field, glyph.
fn corner_row(ui: &mut Ui, first: (usize, &str), second: (usize, &str), radii: [f64; 4]) -> Option<(usize, f32)> {
    let mut changed = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let avail = ui.available_width();
        let gap = 4.0;
        let mid = 6.0;
        let field_w = ((avail - 2.0 * GLYPH_W - 2.0 * gap - mid) / 2.0).max(36.0);
        corner_glyph(ui, first.0, tl!(first.1));
        ui.add_space(gap);
        let mut v = whole(radii[first.0]) as f32;
        if value_field_integer_named(ui, tl!(first.1), &mut v, 0.0..=MAX_RADIUS, "px", field_w).changed() {
            changed = Some((first.0, v));
        }
        ui.add_space(mid);
        let mut v = whole(radii[second.0]) as f32;
        if value_field_integer_named(ui, tl!(second.1), &mut v, 0.0..=MAX_RADIUS, "px", field_w).changed() {
            changed = Some((second.0, v));
        }
        ui.add_space(gap);
        corner_glyph(ui, second.0, tl!(second.1));
    });
    changed
}

/// The live rectangle's corner block in Properties. Returns the new radii and the coalesce field
/// name when the user changes a corner.
pub(super) fn rect_corners(ui: &mut Ui, link_key: &str, radii: [f64; 4], coalesce: &dyn Fn(&str) -> String) -> Option<([f64; 4], String)> {
    let mut edit: Option<([f64; 4], String)> = None;
    if let Some(next) = summary_field(ui, radii) {
        edit = Some((next, coalesce("radius-summary")));
    }
    ui.add_space(4.0);
    let linked_id = egui::Id::unique(link_key);
    let stored = ui.data(|d| d.get_temp::<bool>(linked_id));
    // Unlinked until the radii are all one value, as Photoshop's link toggle reads them.
    let mut linked = stored.unwrap_or_else(|| radii.iter().all(|r| whole(*r) == whole(radii[0])));
    let commit = |corner: usize, value: f32, linked: bool| -> ([f64; 4], String) {
        let v = f64::from(value.round().clamp(0.0, MAX_RADIUS));
        let next = if linked { [v; 4] } else { [0, 1, 2, 3].map(|i| if i == corner { v } else { radii[i] }) };
        let field = if linked { "radius-all".to_owned() } else { format!("radius-{corner}") };
        (next, coalesce(&field))
    };
    if let Some((corner, value)) = corner_row(ui, (0, "Top Left"), (1, "Top Right"), radii) {
        edit = Some(commit(corner, value, linked));
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let size = 24.0;
        ui.add_space(((ui.available_width() - size) / 2.0).max(0.0));
        let tip = tl!("Link corners");
        let response = crate::icons::button_with_icon_size(ui, if linked { "link" } else { "unlink" }, size, 14.0, linked, tip);
        if response.clicked() {
            linked = !linked;
            ui.data_mut(|d| d.insert_temp(linked_id, linked));
        }
    });
    if let Some((corner, value)) = corner_row(ui, (3, "Bottom Left"), (2, "Bottom Right"), radii) {
        edit = Some(commit(corner, value, linked));
    }
    edit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_reads_in_photoshop_order_and_parses_whole_radii() {
        assert_eq!(summary_text([5.0, 10.0, 15.0, 20.0]), "5 10 15 20");
        assert_eq!(summary_text([47.4, 47.4, 47.4, 47.4]), "47 47 47 47");
        assert_eq!(parse_summary("5 10 15 20"), Some([5.0, 10.0, 15.0, 20.0]));
        assert_eq!(parse_summary("12"), Some([12.0; 4]));
        assert_eq!(parse_summary("12.4 7.6px 3 9"), Some([12.0, 8.0, 3.0, 9.0]));
        assert_eq!(parse_summary("1 2 3"), None);
        assert_eq!(parse_summary("a b c d"), None);
    }

    #[test]
    fn the_corner_glyph_closes_and_rounds_its_one_corner() {
        for corner in 0..4 {
            let square = Rect::from_min_max(pos2(0.0, 0.0), pos2(13.0, 13.0));
            let mut radii = [0.0_f32; 4];
            radii[corner] = 4.5;
            let pts = rounded_square(square, radii);
            assert!(pts.len() > 8, "the arc has points");
            assert_eq!(pts.first(), pts.last(), "the outline is closed");
            assert!(pts.iter().all(|p| square.expand(0.01).contains(*p)));
        }
    }

    #[test]
    fn a_typed_whole_number_is_what_the_field_stores() {
        assert_eq!(whole(47.4), 47);
        assert_eq!(whole(47.6), 48);
        assert_eq!(whole(-3.0), 0);
        assert_eq!(whole(f64::NAN), 0);
    }
}