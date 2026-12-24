//! Standard numeric and long-control rows for adjustment-layer Properties and filter panels.
//!
//! A [`value_row`] is the app's [`value_field`](super::value_field) (same click, double-click,
//! drag, arrow-key, wheel and percent-bar behaviour) on one 24 pt line with its dimmed label on the
//! left, right-aligned 74 pt field, followed by `theme::ROW_GAP` — no separate slider track. A
//! [`field_row`] lays out a long control (dropdown, colour bar) the same way, right-aligned in a
//! fixed column.

use super::fields::{FieldOpts, VALUE_FIELD_H, value_field_in};
use super::scrub::scrub_label_within;
use super::{Response, Tokens, Ui, vec2};
use egui::RichText;

/// Width of the numeric field column in a [`value_row`].
pub const VALUE_ROW_FIELD_W: f32 = 74.0;
/// Width of a long control (dropdown, colour bar) in a [`field_row`].
pub const FIELD_ROW_CONTROL_W: f32 = 150.0;
/// Label indent of editor rows in the Properties panel (under the header's layer name).
pub const PROPERTIES_ROW_INDENT: f32 = 26.0;
/// Horizontal gap kept between a row's label and its control.
const LABEL_GAP: f32 = 8.0;

/// Editor temp key holding the label indent of the rows being drawn: 26 pt in the Properties
/// panel (aligned under the header's layer name), 0 in dialogs.
const ROW_INDENT: &str = "photocraft.value-row-indent";

/// Sets the label indent read by [`value_row`] / [`field_row`] for the duration of `add`.
pub fn with_row_indent<R>(ui: &mut Ui, indent: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.data_mut(|d| d.insert_temp(egui::Id::new(ROW_INDENT), indent));
    let out = add(ui);
    ui.data_mut(|d| d.remove::<f32>(egui::Id::new(ROW_INDENT)));
    out
}

fn row_indent(ui: &Ui) -> f32 {
    ui.data(|d| d.get_temp::<f32>(egui::Id::new(ROW_INDENT))).unwrap_or(0.0)
}

/// Runs `add` with zero vertical item spacing so [`value_row`] and [`field_row`]'s explicit
/// `theme::ROW_GAP` is the only gap between rows in the Pro dock, the Studio Properties card and
/// dialogs alike. Callers put explicit `add_space` between groups.
pub fn row_stack<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui)
    })
    .inner
}

/// Labelled numeric row: `Label ........ [value field]` on one [`VALUE_FIELD_H`] line, followed
/// by `theme::ROW_GAP`. The label scrubs the field; single click, double-click, drag, arrow keys,
/// wheel and percent display are all [`value_field_in`]'s own. `decimals` follows the adjustment
/// rows' existing precision rules (`Some(2)` for Exposure, `Some(4)` for Offset, …).
pub fn value_row_prec(ui: &mut Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str, decimals: Option<u32>) -> Response {
    let t = Tokens::get(ui.ctx());
    let width = ui.available_width();
    let mut field = None;
    let indent = row_indent(ui);
    // Zero vertical item spacing while the row allocates so the host's spacing (0 in the Pro
    // dock, 6 in Studio cards and dialogs) is not added after it: the row's own ROW_GAP is the
    // whole gap to the next row.
    let prev_gap = ui.spacing().item_spacing.y;
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.allocate_ui_with_layout(vec2(width, VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        if indent > 0.0 {
            ui.add_space(indent);
        }
        let label_w = (width - indent - VALUE_ROW_FIELD_W - LABEL_GAP).max(0.0);
        let l = ui
            .allocate_ui_with_layout(vec2(label_w, VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(tl!(label)).color(t.text_dim)).truncate())
            })
            .inner;
        scrub_label_within(ui, &l, f32::INFINITY);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            field = Some(
                value_field_in(
                    ui,
                    value,
                    range.clone(),
                    suffix,
                    VALUE_ROW_FIELD_W,
                    0.0,
                    FieldOpts { decimals, step_from_decimals: decimals.is_some(), ..Default::default() },
                    None,
                )
                .0,
            );
        });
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

/// Labelled long-control row: label left, a `width`-wide control right-aligned in the same column
/// as [`value_row`]'s field, one [`VALUE_FIELD_H`] line, then `theme::ROW_GAP`.
pub fn field_row<R>(ui: &mut Ui, label: &str, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let t = Tokens::get(ui.ctx());
    let row_w = ui.available_width();
    let mut out = None;
    let indent = row_indent(ui);
    let prev_gap = ui.spacing().item_spacing.y;
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.allocate_ui_with_layout(vec2(row_w, VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        if indent > 0.0 {
            ui.add_space(indent);
        }
        let label_w = (row_w - indent - width - LABEL_GAP).max(0.0);
        ui.allocate_ui_with_layout(vec2(label_w, VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(tl!(label)).color(t.text_dim)).truncate());
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            out = Some(
                ui.allocate_ui_with_layout(vec2(width, VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| add(ui)).inner,
            );
        });
    });
    ui.spacing_mut().item_spacing.y = prev_gap;
    ui.add_space(crate::theme::ROW_GAP);
    out.expect("field_row lays out its control")
}

/// A labelled 150×24 colour bar row (Adjustment rows' Line Color, Tint, Photo Filter colour):
/// opens the Color Picker for `rgb` (sRGB 0..1, like [`super::color_edit_button_srgb`]).
pub fn color_field(ui: &mut Ui, label: &str, rgb: &mut [f32; 3], title: &str) -> Response {
    use super::color::color_edit_button_srgb_sized;
    let mut srgb = [rgb[0], rgb[1], rgb[2]].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
    let r = field_row(ui, label, FIELD_ROW_CONTROL_W, |ui| {
        color_edit_button_srgb_sized(ui, &mut srgb, title, vec2(FIELD_ROW_CONTROL_W, VALUE_FIELD_H))
    });
    if r.changed() {
        *rgb = srgb.map(|x| f32::from(x) / 255.0);
    }
    r
}