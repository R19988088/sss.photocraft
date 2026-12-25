//! Standard numeric and long-control rows for adjustment-layer Properties and filter panels.
//!
//! Every row fills the editor rail: label at the rail's left edge, then a single control that
//! stretches to the rail's right edge. That keeps the right-hand dead zone out of narrow and wide
//! panels alike while keeping every field on the same right edge. Numeric fields are the app's
//! [`value_field`](super::value_field) (same click, double-click, drag, arrow-key, wheel and
//! percent-bar behaviour) on one 24 pt line; there is no separate slider track.

use super::fields::{FieldOpts, VALUE_FIELD_H, value_field_in};
use super::scrub::scrub_label_within;
use super::{Response, Tokens, Ui, vec2};
use egui::RichText;

/// Width of a numeric field column in rows that do not stretch (kept for callers and tests).
pub const VALUE_ROW_FIELD_W: f32 = 74.0;
/// Width of a long control (dropdown, colour bar) row that does not stretch.
pub const FIELD_ROW_CONTROL_W: f32 = 150.0;
/// Horizontal inset of the editor rail in the Properties panel: both the left label edge and the
/// right control edge sit this far inside the panel body, matching the header's layer-name x.
pub const PROPERTIES_ROW_INDENT: f32 = 26.0;
/// Horizontal gap kept between a row's label and its control.
const LABEL_GAP: f32 = 8.0;
/// Narrowest a numeric field may become when a very long label fills the rail.
const MIN_FIELD_W: f32 = 56.0;

/// Runs `add` on a horizontally inset rail of `2 × indent` narrower than `ui` (indent 0 in
/// dialogs), with zero vertical item spacing so each row's explicit `theme::ROW_GAP` is the only
/// vertical spacing. The wrapper advances the parent cursor by the child's full height.
pub fn with_row_indent<R>(ui: &mut Ui, indent: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    if indent <= 0.0 {
        return row_stack(ui, add);
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = egui::Vec2::ZERO;
        ui.add_space(indent);
        let inner_w = ui.available_width();
        let rail_w = (inner_w - indent).max(0.0);
        let out = ui
            .vertical(|ui| {
                ui.set_width(rail_w);
                ui.set_max_width(rail_w);
                row_stack(ui, add)
            })
            .inner;
        // Keep the parent row exactly one rail wide: the spacer above and this empty allocation
        // reserve the right inset without drawing anything.
        ui.allocate_exact_size(vec2(indent, 0.0), egui::Sense::hover());
        out
    })
    .inner
}

/// Runs `add` with zero vertical item spacing so rows' explicit `theme::ROW_GAP` is the only gap
/// between them.
pub fn row_stack<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui)
    })
    .inner
}

/// Natural width of a row label in the body font.
fn label_width(ui: &Ui, label: &str) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    ui.painter().layout_no_wrap(tl!(label).to_owned(), font, Tokens::get(ui.ctx()).text_dim).size().x
}

/// Labelled numeric row: `Label [value field ...]` on one [`VALUE_FIELD_H`] line, followed by
/// `theme::ROW_GAP`. The label keeps its natural width and the field stretches from `LABEL_GAP`
/// past it to the rail's right edge, so no dead gap is left between them. Single click,
/// double-click, drag, arrow keys, wheel, percent display and label scrubbing are all
/// [`value_field_in`]'s own. `decimals` follows the adjustment rows' existing precision rules
/// (`Some(2)` for Exposure, `Some(4)` for Offset, …).
pub fn value_row_prec(ui: &mut Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str, decimals: Option<u32>) -> Response {
    let t = Tokens::get(ui.ctx());
    let row_w = ui.available_width();
    let natural = label_width(ui, label);
    let label_w = natural.min((row_w - MIN_FIELD_W - LABEL_GAP).max(0.0));
    let field_w = (row_w - label_w - LABEL_GAP).max(MIN_FIELD_W.min(row_w));
    let mut field = None;
    let prev_gap = ui.spacing().item_spacing.y;
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.allocate_ui_with_layout(vec2(row_w, VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let l = ui
            .allocate_ui_with_layout(vec2(label_w, VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(tl!(label)).color(t.text_dim)).truncate())
            })
            .inner;
        scrub_label_within(ui, &l, f32::INFINITY);
        ui.add_space(LABEL_GAP);
        field = Some(
            value_field_in(
                ui,
                value,
                range.clone(),
                suffix,
                field_w,
                0.0,
                FieldOpts { decimals, step_from_decimals: decimals.is_some(), ..Default::default() },
                None,
            )
            .0,
        );
    });
    ui.spacing_mut().item_spacing.y = prev_gap;
    ui.add_space(crate::theme::ROW_GAP);
    field.expect("value_row lays out its field")
}

/// [`value_row_prec`] with the field's automatic precision (whole numbers, or two decimals on a
/// small range), as most percent and integer rows use.
pub fn value_row(ui: &mut Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str) -> Response {
    value_row_prec(ui, label, value, range, suffix, None)
}

/// Labelled long-control row: label at the rail's left edge, then a control that fills the rest of
/// the rail (the `width` argument is kept for source compatibility and treated as a minimum hint
/// only when the rail is wider than the control needs). One [`VALUE_FIELD_H`] line, then
/// `theme::ROW_GAP`.
pub fn field_row<R>(ui: &mut Ui, label: &str, _width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let t = Tokens::get(ui.ctx());
    let row_w = ui.available_width();
    let natural = label_width(ui, label);
    let label_w = natural.min((row_w - MIN_FIELD_W - LABEL_GAP).max(0.0));
    let control_w = (row_w - label_w - LABEL_GAP).max(0.0);
    let mut out = None;
    let prev_gap = ui.spacing().item_spacing.y;
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.allocate_ui_with_layout(vec2(row_w, VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.allocate_ui_with_layout(vec2(label_w, VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(tl!(label)).color(t.text_dim)).truncate());
        });
        ui.add_space(LABEL_GAP);
        out = Some(
            ui.allocate_ui_with_layout(vec2(control_w, VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_width(control_w);
                add(ui)
            })
            .inner,
        );
    });
    ui.spacing_mut().item_spacing.y = prev_gap;
    ui.add_space(crate::theme::ROW_GAP);
    out.expect("field_row lays out its control")
}

/// A labelled colour bar row: the bar fills the rail beside its label and opens the Color Picker
/// for `rgb` (sRGB 0..1, like [`super::color_edit_button_srgb`]).
pub fn color_field(ui: &mut Ui, label: &str, rgb: &mut [f32; 3], title: &str) -> Response {
    use super::color::color_edit_button_srgb_sized;
    let mut srgb = [rgb[0], rgb[1], rgb[2]].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
    let r = field_row(ui, label, FIELD_ROW_CONTROL_W, |ui| {
        let w = ui.available_width();
        color_edit_button_srgb_sized(ui, &mut srgb, title, vec2(w, VALUE_FIELD_H))
    });
    if r.changed() {
        *rgb = srgb.map(|x| f32::from(x) / 255.0);
    }
    r
}