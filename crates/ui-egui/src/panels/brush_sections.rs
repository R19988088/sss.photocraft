//! The Brush Settings panel's eight reference categories. Each edits a working copy of the brush;
//! the panel turns the difference into one `tools.setBrush` call.

use egui::{Color32, RichText, Sense, Stroke, pos2, vec2};
use photocraft_engine::BrushSettings;
use photocraft_engine::paint::{self, BrushPreset, Control, Dynamic, MAX_BRUSH_SIZE, MaskMode, Pattern, PatternStyle, TipShape};

use crate::brush_preview;
use crate::icons;
use crate::theme::{self, Tokens};
use crate::widgets;
use paint::material::{
    GrainSettings, WetColorMode, WetEdgeControl, WetEdgeSettings, WetOutline, WetStyle, WetTranslucencyControl, WetWidthMode,
};

pub const CONTROLS: [(Control, &str); 11] = [
    (Control::Off, "Off"),
    (Control::DistanceFade, "Fade"),
    (Control::PenPressureInverse, "Inverse Pen Pressure"),
    (Control::Speed, "Speed"),
    (Control::PressureRelease, "Pressure Release"),
    (Control::PenPressure, "Pen Pressure"),
    (Control::PenTilt, "Pen Tilt"),
    (Control::StylusWheel, "Stylus Wheel"),
    (Control::Rotation, "Rotation"),
    (Control::InitialDirection, "Initial Direction"),
    (Control::Direction, "Direction"),
];

fn reference_controls(id: &str) -> Vec<(Control, &'static str)> {
    use paint::brush::{
        REFERENCE_BASE_CONTROLS, REFERENCE_PIGMENT_CONTROLS, REFERENCE_SHAPE_CONTROLS, REFERENCE_SIZE_CONTROLS, REFERENCE_SPACING_CONTROLS,
        REFERENCE_TEXTURE_CONTROLS, REFERENCE_TRANSFER_CONTROLS,
    };
    let allowed = match id {
        "brush-size-ctl" | "hardness-control" | "brush-angle-ctl" => REFERENCE_SIZE_CONTROLS,
        "brush-opacity-ctl" | "brush-flow-ctl" => REFERENCE_TRANSFER_CONTROLS,
        "scatter-spacing-control" => REFERENCE_SPACING_CONTROLS,
        "brush-depth-ctl" => REFERENCE_TEXTURE_CONTROLS,
        "thickness" | "visual-height" => REFERENCE_PIGMENT_CONTROLS,
        "stroke-jitter-control" | "brush-round-ctl" | "brush-scatter-ctl" | "brush-count-ctl" | "inertia-control" => REFERENCE_SHAPE_CONTROLS,
        _ => REFERENCE_BASE_CONTROLS,
    };
    allowed
        .iter()
        .map(|&control| {
            let label = if control == Control::Fade { "Fade" } else { CONTROLS.iter().find(|(value, _)| *value == control).map_or("Off", |(_, label)| *label) };
            (control, label)
        })
        .collect()
}

const TRANSLUCENCY_CONTROLS: [(WetTranslucencyControl, &str); 6] = [
    // Kept as an internal enum name; the visible setting is Maximum Opacity and its controller.
    (WetTranslucencyControl::Off, "Off"),
    (WetTranslucencyControl::PenPressure, "Pen Pressure"),
    (WetTranslucencyControl::Dwell, "Dwell"),
    (WetTranslucencyControl::Direction, "Direction"),
    (WetTranslucencyControl::PenTilt, "Pen Tilt"),
    (WetTranslucencyControl::Rotation, "Rotation"),
];

pub const MASK_MODES: [(MaskMode, &str); 10] = [
    (MaskMode::Multiply, "Multiply"),
    (MaskMode::Subtract, "Subtract"),
    (MaskMode::Darken, "Darken"),
    (MaskMode::Overlay, "Overlay"),
    (MaskMode::ColorDodge, "Color Dodge"),
    (MaskMode::ColorBurn, "Color Burn"),
    (MaskMode::LinearBurn, "Linear Burn"),
    (MaskMode::HardMix, "Hard Mix"),
    (MaskMode::LinearHeight, "Linear Height"),
    (MaskMode::Height, "Height"),
];

const PATTERNS: [(PatternStyle, &str); 4] =
    [(PatternStyle::Paper, "Paper"), (PatternStyle::Canvas, "Canvas"), (PatternStyle::Noise, "Noise"), (PatternStyle::Dots, "Dots")];

/// Every caption a parameter row can show in this panel (English source keys). The label column
/// is measured from them in the current language, so no caption is ever elided or crowded.
const ROW_LABEL_KEYS: &[&str] = &[
    "Control:",
    "Flow Algorithm:",
    "Size",
    "Opacity",
    "Flow",
    "Hardness",
    "Grain Density",
    "Grain Size",
    "Angle",
    "Roundness",
    "Stroke Jitter",
    "Spacing",
    "Scatter",
    "Count",
    "Inertia",
    "Guide",
    "Length:",
    "Hue Jitter",
    "Saturation Jitter",
    "Brightness Jitter",
    "Purity",
    "Texture Pattern",
    "Pattern Size",
    "Scale",
    "Brightness",
    "Contrast",
    "Coordinates:",
    "Mode:",
    "Depth",
    "Wet Edge Mode",
    "Strength",
    "Edge Control",
    "Outline",
    "Color Mode",
    "Softness",
    "Darkening",
    "Saturation Boost",
    "Maximum Opacity",
    "Maximum Opacity Control",
    "Width Mode",
    "Fixed Width",
    "Width",
    "Blend Attribute",
    "Color Attribute",
    "Mix Type",
    "Mixing",
    "Blur",
    "Highlight Strength",
    "Highlight Brightness",
    "Highlight Ratio",
    "Thickness",
    "Texture Strength",
    "Anchor Delay",
    "Anchor Smooth",
    "Stroke Smoothing",
    "Tilt Delay",
    "Tilt X",
    "Tilt Y",
    "Rotation",
    "Pressure",
    "Pattern:",
];

/// Left inset of a row caption and the fixed gap between the caption column and its controls.
const ROW_LABEL_PAD: f32 = 2.0;
const ROW_LABEL_GAP: f32 = 8.0;

/// Width of the caption column: wide enough for the longest row caption in the current UI
/// language (e.g. 最大不透明度控制), measured once per language and cached on the context.
fn row_label_width(ui: &egui::Ui) -> f32 {
    let lang = crate::i18n::current();
    let key = egui::Id::new(("brush-row-label-col", lang.code()));
    if let Some(width) = ui.ctx().data(|d| d.get_temp::<f32>(key)) {
        return width;
    }
    let font = egui::TextStyle::Body.resolve(ui.style());
    let mut widest = 0.0_f32;
    for text in ROW_LABEL_KEYS {
        let w = ui.painter().layout_no_wrap(tl!(*text).to_string(), font.clone(), Color32::WHITE).size().x;
        widest = widest.max(w);
    }
    let width = (widest + 2.0 * ROW_LABEL_PAD).ceil().max(64.0);
    ui.ctx().data_mut(|d| d.insert_temp(key, width));
    width
}

/// A row caption: left-aligned in the shared caption column, with its inner padding, never elided.
fn parameter_label(ui: &mut egui::Ui, label: &str, width: f32) {
    let t = Tokens::get(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(width, 24.0), Sense::hover());
    let galley = ui.painter().layout_no_wrap(label.to_string(), egui::TextStyle::Body.resolve(ui.style()), t.text_dim);
    let pos = pos2(rect.left() + ROW_LABEL_PAD, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(pos, galley, t.text_dim);
    // Keep the caption discoverable to accessibility tools and tests.
    ui.interact(rect, ui.id().with(("row-label", label)), Sense::hover())
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label));
}

/// A standard single-line row: caption in the left column, the closure lays its controls in the
/// right column (whose width is passed in), ending flush with the panel's right margin.
fn labeled_control_row<R>(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui, f32) -> R) -> R {
    let mut out = None;
    ui.horizontal(|ui| {
        let column = ui.available_width();
        let label_w = row_label_width(ui);
        parameter_label(ui, label, label_w);
        let gap = ui.spacing().item_spacing.x.max(ROW_LABEL_GAP);
        // `parameter_label` already consumed `label_w` plus one item spacing; the controls own
        // everything up to the content column's right edge.
        let control_w = (column - label_w - gap).max(60.0);
        out = Some(add(ui, control_w));
    });
    out.expect("labeled row closure always runs")
}

/// A standard caption + right-aligned dropdown row.
fn labeled_dropdown<T: PartialEq + Clone>(
    ui: &mut egui::Ui,
    label: &str,
    id: &str,
    current: &mut T,
    options: &[(T, &str)],
) -> bool {
    labeled_control_row(ui, label, |ui, control_w| widgets::dropdown(ui, id, label, current, options, control_w))
}

/// Label share of the controls column and its three-field cell width. The cells form one grid
/// across the controls area; rows with fewer fields fill the right-hand cells, so every row ends
/// on the panel's right margin and Min / Max / Jitter line up across all parameters.
fn field_grid(ui: &egui::Ui, column: f32) -> (f32, f32) {
    let gap = ui.spacing().item_spacing.x.max(ROW_LABEL_GAP);
    let label_width = row_label_width(ui);
    let control_width = (column - label_width - gap).max(60.0);
    let width = ((control_width - gap * 2.0) / 3.0).max(24.0);
    (label_width, width)
}

fn numeric_fields(ui: &mut egui::Ui, label: &str, fields: [(Option<&mut f32>, std::ops::RangeInclusive<f32>, &str); 3]) -> bool {
    let mut changed = false;
    ui.push_id(label, |ui| {
        ui.horizontal(|ui| {
            let gap = ui.spacing().item_spacing.x.max(ROW_LABEL_GAP);
            let column = ui.available_width();
            let (label_width, cell) = field_grid(ui, column);
            let control_width = (column - label_width - gap).max(60.0);
            let present = fields.iter().filter(|f| f.0.is_some()).count();
            parameter_label(ui, label, label_width);
            if present == 0 {
                return;
            }
            // Fields sit in one fixed three-column grid (Minimum, Maximum, Jitter) inside the
            // controls area. A lone value takes the two right-hand cells, ending on the right
            // margin; missing columns are skipped with an empty spacer so the remaining fields
            // stay in their own columns across every row.
            let mut next_col = 0usize;
            for (index, (field, range, suffix)) in fields.into_iter().enumerate() {
                let Some(field) = field else { continue };
                let (target_col, span) = if present == 1 && index == 1 { (1usize, 2usize) } else { (index, 1usize) };
                while next_col < target_col {
                    ui.allocate_exact_size(vec2(cell, 24.0), Sense::hover());
                    next_col += 1;
                }
                let width = if span == 2 { cell * 2.0 + gap } else { cell };
                ui.push_id(index, |ui| {
                    let hint = [tl!("Minimum"), tl!("Maximum"), tl!("Jitter")].get(index).copied().unwrap_or("");
                    changed |= widgets::value_field_integer_named(ui, &format!("{label} {hint}"), field, range, suffix, width)
                        .on_hover_text(hint)
                        .changed();
                });
                next_col = target_col + span;
            }
        });
    });
    changed
}

fn numeric_row(
    ui: &mut egui::Ui,
    label: &str,
    minimum: Option<&mut f32>,
    value: &mut f32,
    jitter: Option<&mut f32>,
    range: std::ops::RangeInclusive<f32>,
    suffix: &str,
) -> bool {
    numeric_fields(ui, label, [(minimum, range.clone(), suffix), (Some(value), range.clone(), suffix), (jitter, range, suffix)])
}

/// Percent field over a 0..`max` fraction.
fn pct(ui: &mut egui::Ui, label: &str, v: &mut f32, max: f32) -> bool {
    signed_pct(ui, label, v, 0.0, max)
}

/// Percent field over a `min..max` fraction.
fn signed_pct(ui: &mut egui::Ui, label: &str, v: &mut f32, min: f32, max: f32) -> bool {
    let mut p = (*v * 100.0).round();
    let changed = numeric_row(ui, label, None, &mut p, None, min * 100.0..=max * 100.0, "%");
    if changed {
        *v = (p.round() / 100.0).clamp(min, max);
    }
    changed
}

/// Percent field over a raw reference range, shown as 0..100 % like the mixing and blur
/// strengths. C3's panel normalises every range with `percent1000`, so a wet-edge strength of
/// 2.0 reads 100 %, a width or softness of 5.0 reads 100 %.
fn scaled_pct(ui: &mut egui::Ui, label: &str, v: &mut f32, raw_max: f32) -> bool {
    let mut p = (*v / raw_max * 100.0).round();
    let changed = numeric_row(ui, label, None, &mut p, None, 0.0..=100.0, "%");
    if changed {
        *v = (p.round() / 100.0 * raw_max).clamp(0.0, raw_max);
    }
    changed
}

/// [`scaled_pct`] with the section's minimum, both on the same 0..100 % scale.
fn scaled_pct_row(ui: &mut egui::Ui, label: &str, minimum: &mut f32, value: &mut f32, raw_max: f32) -> bool {
    let (mut pmin, mut p) = (*minimum / raw_max * 100.0, *value / raw_max * 100.0);
    let changed = numeric_row(ui, label, Some(&mut pmin), &mut p, None, 0.0..=100.0, "%");
    if changed {
        *minimum = (pmin.round() / 100.0 * raw_max).clamp(0.0, raw_max);
        *value = (p.round() / 100.0 * raw_max).clamp(0.0, raw_max);
    }
    changed
}

fn num(ui: &mut egui::Ui, label: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str) -> bool {
    let mut x = *v;
    let changed = numeric_row(ui, label, None, &mut x, None, range.clone(), suffix);
    if changed {
        *v = x.round().clamp(*range.start(), *range.end());
    }
    changed
}

fn dim(ui: &mut egui::Ui, s: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(RichText::new(s).color(t.text_dim));
}

/// Whether a dynamic's control has a 0..1 input its own response curve shapes (everything except
/// Off and Angle, whose controls set an angle).
pub(crate) fn takes_curve(control: Control, angle: bool) -> bool {
    !angle && control != Control::Off
}

/// egui memory key of the open/closed state of a dynamic's curve editor. Keyed by the lane's own ui
/// as well as the parameter: the primary and the secondary brush share the parameter ids, so one
/// lane's curve used to open (or stay shut) because of the other lane's.
pub(crate) fn curve_open_id(ui: &egui::Ui, id: &str) -> egui::Id {
    egui::Id::new(("brush-curve-open", id, ui.id()))
}

/// `Control: [Off ▾] [25] [~]`: the controller pop-up, Fade's step count and the button that
/// shows this dynamic's own response curve (lit while the curve isn't linear). `angle` offers the
/// direction controls (Photoshop only has them for Angle Jitter).
fn control_row(ui: &mut egui::Ui, id: &str, d: &mut Dynamic, angle: bool) {
    let open_id = curve_open_id(ui, id);
    let mut open: bool = ui.data(|m| m.get_temp(open_id)).unwrap_or(false);
    let gap = ui.spacing().item_spacing.x.max(ROW_LABEL_GAP);
    labeled_control_row(ui, tl!("Control:"), |ui, control_w| {
        let extras = if d.control == Control::Fade {
            56.0 + 22.0 + 2.0 * gap
        } else if takes_curve(d.control, angle) {
            22.0 + gap
        } else {
            0.0
        };
        let width = (control_w - extras).max(60.0);
        widgets::dropdown(ui, id, tl!("Control:"), &mut d.control, &reference_controls(id), width);
        if d.control == Control::Fade {
            let mut steps = d.fade_steps as f32;
            if widgets::value_field_integer_named(ui, tl!("Fade steps"), &mut steps, 1.0..=9999.0, "", 56.0)
                .on_hover_text(tl!("Fade steps"))
                .changed()
            {
                d.fade_steps = steps.round().clamp(1.0, 9999.0) as u32;
            }
        }
        if takes_curve(d.control, angle) && crate::icons::button(ui, "spline", 22.0, open || !d.curve.is_linear(), tl!("Response curve")).clicked() {
            open = !open;
        }
    });
    if open && takes_curve(d.control, angle) {
        let mut points = d.curve.points();
        if crate::pressure_curve_ui::edit_points(ui, egui::Id::new(("brush-curve-rect", id)), &mut points) {
            d.curve = paint::ResponseCurve::new(&points);
        }
    }
    ui.data_mut(|m| m.insert_temp(open_id, open));
    ui.add_space(2.0);
}

/// The value row of a [`parameter`] block: the label and its Minimum / Maximum / Jitter fields.
fn parameter_values(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    value: &mut f32,
    d: &mut Dynamic,
    range: std::ops::RangeInclusive<f32>,
    percent: bool,
    angle: bool,
    dynamics_enabled: bool,
) {
    let scale = if percent { 100.0 } else { 1.0 };
    let mut maximum = *value * scale;
    let mut minimum = d.minimum * 100.0;
    let mut jitter = d.jitter * if angle { 360.0 } else { 100.0 };
    // Size uses pixels for the maximum and percent for the dynamic floor.
    ui.push_id(id, |ui| {
        ui.horizontal(|ui| {
            let gap = ui.spacing().item_spacing.x.max(ROW_LABEL_GAP);
            let column = ui.available_width();
            let (label_width, _) = field_grid(ui, column);
            let control_width = (column - label_width - gap).max(60.0);
            parameter_label(ui, label, label_width);
            let cell = ((control_width - gap * 2.0) / 3.0).max(24.0);
            let min_enabled = d.control != Control::Off || d.jitter > 0.0 || id == "brush-flow-ctl" || id == "brush-depth-ctl";
            ui.push_id(0, |ui| {
                if ui
                    .add_enabled_ui(dynamics_enabled && min_enabled, |ui| {
                        widgets::value_field_integer_named(ui, &format!("{label} {}", tl!("Minimum")), &mut minimum, 0.0..=100.0, "%", cell)
                    })
                    .inner
                    .on_hover_text(tl!("Minimum"))
                    .changed()
                {
                    d.minimum = minimum / 100.0;
                }
            });
            ui.push_id(1, |ui| {
                if widgets::value_field_integer_named(
                    ui,
                    &format!("{label} {}", tl!("Maximum")),
                    &mut maximum,
                    *range.start() * scale..=*range.end() * scale,
                    if percent {
                        "%"
                    } else if angle {
                        "°"
                    } else {
                        "px"
                    },
                    cell,
                )
                .on_hover_text(tl!("Maximum"))
                .changed()
                {
                    *value = maximum / scale;
                }
            });
            ui.push_id(2, |ui| {
                if ui
                    .add_enabled_ui(dynamics_enabled, |ui| {
                        widgets::value_field_integer_named(
                            ui,
                            &format!("{label} {}", tl!("Jitter")),
                            &mut jitter,
                            0.0..=if angle { 360.0 } else { 100.0 },
                            if angle { "°" } else { "%" },
                            cell,
                        )
                    })
                    .inner
                    .on_hover_text(tl!("Jitter"))
                    .changed()
                {
                    d.jitter = jitter / if angle { 360.0 } else { 100.0 };
                }
            });
        });
    });
}

/// A parameter and its controller form the reference's two-row block.
fn parameter(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    value: &mut f32,
    d: &mut Dynamic,
    range: std::ops::RangeInclusive<f32>,
    percent: bool,
    angle: bool,
    dynamics_enabled: bool,
) {
    parameter_values(ui, id, label, value, d, range, percent, angle, dynamics_enabled);
    ui.add_enabled_ui(dynamics_enabled, |ui| control_row(ui, id, d, angle));
    ui.add_space(6.0);
}

/// The Flow algorithm picker, on its own row between the Flow values and Flow's Control row.
fn flow_algorithm_row(ui: &mut egui::Ui, version: &mut u8) {
    labeled_dropdown(ui, tl!("Flow Algorithm:"), "brush-flow-algorithm", version, &[(1u8, "V1"), (2u8, "V2")]);
}

fn size_row(ui: &mut egui::Ui, label: &str, size: &mut f32, max: f32, restore: Option<f32>) {
    num(ui, label, size, 1.0..=max, "px");
    if let Some(orig) = restore
        && crate::icons::button(ui, "undo-2", 22.0, false, tl!("Restore original size")).clicked()
    {
        *size = orig.clamp(1.0, max);
    }
}

/// Which part of the angle/roundness widget a drag grabbed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EllipseGrab {
    Angle,
    Roundness,
}

/// Outer radius of the angle/roundness widget's ellipse.
const ELLIPSE_R: f32 = 34.0;

/// Screen positions (relative to the widget centre) of the two roundness handles.
pub fn roundness_handles(angle: f32, roundness: f32) -> [egui::Vec2; 2] {
    let (s, c) = angle.to_radians().sin_cos();
    // The minor axis is the major axis turned 90° counter-clockwise; screen y points down.
    let minor = vec2(-s, -c) * ELLIPSE_R * roundness.clamp(0.0, 1.0);
    [minor, -minor]
}

/// What a press at `rel` (relative to the centre) grabs: a roundness handle within 7 px, else the angle.
pub fn ellipse_grab(rel: egui::Vec2, angle: f32, roundness: f32) -> EllipseGrab {
    if roundness_handles(angle, roundness).iter().any(|h| (*h - rel).length() <= 7.0) { EllipseGrab::Roundness } else { EllipseGrab::Angle }
}

/// The new (angle, roundness) for a drag to `rel`: the angle points at the pointer (degrees,
/// counter-clockwise, -180..180); the roundness is the pointer's distance along the minor axis.
pub fn ellipse_drag(grab: EllipseGrab, rel: egui::Vec2, angle: f32, roundness: f32) -> (f32, f32) {
    match grab {
        EllipseGrab::Angle if rel.length() > 1.0 => ((-rel.y).atan2(rel.x).to_degrees().round(), roundness),
        EllipseGrab::Angle => (angle, roundness),
        EllipseGrab::Roundness => {
            let (s, c) = angle.to_radians().sin_cos();
            let along = (rel.x * -s + rel.y * -c).abs();
            (angle, (along / ELLIPSE_R).clamp(0.01, 1.0))
        }
    }
}

/// Photoshop's angle/roundness widget: drag the arrow to rotate, the dots to squash.
pub(crate) fn ellipse_widget(ui: &mut egui::Ui, angle: &mut f32, roundness: &mut f32) -> bool {
    ellipse_widget_sized(ui, angle, roundness, 84.0)
}

/// [`ellipse_widget`] drawn in a `side`-point box: the Brush Settings tip area gives it 60 % of
/// the controls column, so the tip reads at the size the brush is, not as a small dial.
pub(crate) fn ellipse_widget_sized(ui: &mut egui::Ui, angle: &mut f32, roundness: &mut f32, side: f32) -> bool {
    let t = Tokens::get(ui.ctx());
    let side = if side.is_finite() { side.max(84.0) } else { 84.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(side, side), Sense::click_and_drag());
    let c = rect.center();
    // The drag maths works in the 84-point widget's units: a pointer offset is converted into
    // them, so a bigger box grabs and drags with the same feel (`ELLIPSE_R` stays the unit).
    let radius = (side / 2.0 - 6.0).max(ELLIPSE_R);
    let unit = ELLIPSE_R / radius;
    let to_unit = |p: egui::Pos2| (p - c) * unit;
    let grab_id = resp.id.with("grab");
    let mut changed = false;
    if resp.drag_started()
        && let Some(p) = resp.interact_pointer_pos()
    {
        let g = ellipse_grab(to_unit(p), *angle, *roundness);
        ui.data_mut(|d| d.insert_temp(grab_id, g == EllipseGrab::Roundness));
    }
    if (resp.dragged() || resp.clicked())
        && let Some(p) = resp.interact_pointer_pos()
    {
        let grab = if resp.clicked() {
            ellipse_grab(to_unit(p), *angle, *roundness)
        } else if ui.data(|d| d.get_temp::<bool>(grab_id)).unwrap_or(false) {
            EllipseGrab::Roundness
        } else {
            EllipseGrab::Angle
        };
        let (a, r) = ellipse_drag(grab, to_unit(p), *angle, *roundness);
        if a != *angle || (r - *roundness).abs() > 1e-4 {
            *angle = a;
            *roundness = r;
            changed = true;
        }
    }
    let p = ui.painter();
    let ring = radius + 6.0;
    p.circle_filled(c, ring, t.field);
    p.circle_stroke(c, ring, Stroke::new(1.0, t.field_border));
    p.line_segment([c - vec2(ring, 0.0), c + vec2(ring, 0.0)], Stroke::new(1.0, t.separator));
    p.line_segment([c - vec2(0.0, ring), c + vec2(0.0, ring)], Stroke::new(1.0, t.separator));
    let (s, co) = angle.to_radians().sin_cos();
    let major = vec2(co, -s);
    let minor = vec2(-s, -co);
    let rr = roundness.clamp(0.01, 1.0);
    let pts: Vec<egui::Pos2> = (0..48)
        .map(|i| {
            let a = i as f32 / 48.0 * std::f32::consts::TAU;
            c + major * a.cos() * radius + minor * a.sin() * radius * rr
        })
        .collect();
    p.add(egui::Shape::convex_polygon(pts, t.text.gamma_multiply(0.18), Stroke::new(1.5, t.text)));
    // Arrow along the major axis.
    let tip = c + major * (radius + 5.0);
    p.line_segment([c, tip], Stroke::new(1.5, t.accent));
    let back = tip - major * 7.0;
    p.add(egui::Shape::convex_polygon(vec![tip, back + minor * 4.0, back - minor * 4.0], t.accent, Stroke::NONE));
    let handle_k = radius / ELLIPSE_R;
    for h in roundness_handles(*angle, *roundness) {
        let h = c + h * handle_k;
        p.circle_filled(h, 4.0, Color32::WHITE);
        p.circle_stroke(h, 4.0, Stroke::new(1.0, t.accent));
    }
    let _ = resp.on_hover_text(tl!("Drag the arrow to set the angle, the dots to set the roundness"));
    changed
}

/// Share of the controls column the tip's curve takes (the numbers take the rest, at its right).
const TIP_CURVE_SHARE: f32 = 0.6;

/// A caption above its whole-number field, for the narrow column at the tip curve's right: the
/// caption is cut to the column rather than truncating the number beside it.
fn stacked_field(ui: &mut egui::Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str, col: f32) -> bool {
    widgets::elided_label_sensed(ui, label, col, Sense::hover());
    widgets::value_field_integer_named(ui, label, value, range, suffix, col).changed()
}

/// Thumbnails show relative size: small tips are drawn smaller (down to 30 %), 40 px and up fill the cell.
pub fn thumb_scale(size: f32) -> f32 {
    (size / 40.0).clamp(0.3, 1.0)
}

/// One unique tip artwork shown in the Tip grid. `pattern` is exactly what the grid writes into
/// the working brush's `tip`; `label` only names the first preset that contributed it.
#[derive(Clone)]
pub(crate) struct TipPatternEntry {
    pub key: String,
    pub pattern: TipShape,
    pub label: String,
    pub count: usize,
    /// The built-in triangle mode (the shape override, not a TipShape bitmap).
    pub triangle: bool,
    /// First preset that contributed this artwork; the primary lane switches to it as a whole
    /// preset (so every section, including Texture/Halftone/etc., comes from that preset).
    pub preset: Option<String>,
}

/// Content key for a tip artwork, shared with the preset store's on-disk tile names.
pub(crate) fn pattern_key(tip: &TipShape) -> String {
    match tip {
        TipShape::Round => "Round".to_string(),
        TipShape::Stored(r) => r.key.clone(),
        TipShape::Sampled(g) => photocraft_engine::preset_store::tip_hash(g),
    }
}

/// Collapse presets to unique tip artworks, keeping the order and name of the first occurrence.
pub(crate) fn dedupe_tip_patterns(presets: &[BrushPreset]) -> Vec<TipPatternEntry> {
    let mut out: Vec<TipPatternEntry> = Vec::new();
    let mut index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for preset in presets {
        let key = pattern_key(&preset.brush.tip);
        if let Some(&i) = index.get(&key) {
            out[i].count += 1;
            continue;
        }
        index.insert(key.clone(), out.len());
        out.push(TipPatternEntry {
            key,
            pattern: preset.brush.tip.clone(),
            label: preset.name.clone(),
            count: 1,
            triangle: false,
            preset: Some(preset.name.clone()),
        });
    }
    out
}

/// Cache the deduplicated grid on egui's temp store; any change to the preset count invalidates it.
fn cached_tip_patterns(ctx: &egui::Context, presets: &[BrushPreset]) -> Vec<TipPatternEntry> {
    let id = egui::Id::new(("brush-tip-pattern-grid-cache", crate::i18n::current().code()));
    if let Some((len, entries)) = ctx.data(|d| d.get_temp::<(usize, Vec<TipPatternEntry>)>(id)) {
        if len == presets.len() {
            return entries;
        }
    }
    let mut entries = dedupe_tip_patterns(presets);
    // With the shape dropdown gone the grid is the only tip picker, so Round and Triangle are
    // always offered even when no preset currently uses them.
    if !entries.iter().any(|e| e.triangle) {
        entries.insert(
            0,
            TipPatternEntry {
                key: "Triangle".into(),
                pattern: TipShape::Round,
                label: tl!("Triangle").to_string(),
                count: 0,
                triangle: true,
                preset: None,
            },
        );
    }
    if !entries.iter().any(|e| e.key == "Round") {
        entries.insert(
            0,
            TipPatternEntry {
                key: "Round".into(),
                pattern: TipShape::Round,
                label: tl!("Round Tip").to_string(),
                count: 0,
                triangle: false,
                preset: None,
            },
        );
    }
    ctx.data_mut(|d| d.insert_temp(id, (presets.len(), entries.clone())));
    entries
}

/// Photoshop's scrolling grid of unique tip artworks; `highlight` is the current tip's content
/// key, so any preset (or hand-edited brush) using the same artwork highlights the same cell.
/// Returns the clicked index into `entries`.
fn tip_grid(ui: &mut egui::Ui, id: &str, entries: &[TipPatternEntry], highlight: Option<&str>) -> Option<usize> {
    let t = Tokens::get(ui.ctx());
    let mut clicked = None;
    let frame = egui::Frame::NONE.fill(t.field).stroke(Stroke::new(1.0, t.field_border)).corner_radius(t.radius_sm as u8).inner_margin(egui::Margin::same(3));
    frame.show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt(id).max_height(104.0).auto_shrink([false, true]).show(ui, |ui| {
            // Five tips to a row, whatever the panel's width leaves (Photoshop's grid fills its
            // pane edge to edge instead of stopping short at a fourth cell).
            const GAP: f32 = 2.0;
            // Leave room for the scroll bar the grid may reserve; five cells still have to fit,
            // so the last row ends flush with the pane instead of wrapping at a fourth.
            let cell_w = ((ui.available_width() - 8.0 - 4.0 * GAP) / 5.0).floor().max(30.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(GAP, GAP);
                for (i, entry) in entries.iter().enumerate() {
                    let (cell, resp) = ui.allocate_exact_size(vec2(cell_w, 50.0), Sense::click());
                    if !ui.is_rect_visible(cell) {
                        continue;
                    }
                    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &entry.label));
                    if highlight.is_some_and(|key| key == entry.key) {
                        ui.painter().rect_filled(cell, 3.0, t.accent_soft);
                        ui.painter().rect_stroke(cell, 3.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(cell, 3.0, t.hover);
                    }
                    let side = 34.0_f32.min(cell_w - 6.0);
                    let ir = egui::Rect::from_center_size(cell.center(), vec2(side, side));
                    if entry.triangle {
                        let p = |fx: f32, fy: f32| pos2(ir.left() + ir.width() * fx, ir.top() + ir.height() * fy);
                        ui.painter().add(egui::Shape::convex_polygon(
                            vec![p(0.5, 0.05), p(0.95, 0.92), p(0.05, 0.92)],
                            t.text,
                            Stroke::NONE,
                        ));
                    } else {
                        // Thumbnail only the artwork, with neutral shape parameters so no preset's
                        // hardness / angle / roundness / flip leaks into the picture. Every cell uses
                        // the same scale; clicking no longer carries any preset size.
                        let tex = brush_preview::tip_texture_shaped(
                            ui.ctx(),
                            &format!("{id}:{}", entry.key),
                            &entry.pattern,
                            (1.0, 0.0, 1.0),
                            34,
                            t.text,
                        );
                        ui.painter().image(tex.id(), ir, egui::Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    if resp.on_hover_text(&entry.label).clicked() {
                        clicked = Some(i);
                    }
                }
            });
        });
    });
    ui.add_space(6.0);
    clicked
}

/// The Brush Tip Shape section: the tip grid and the tip's own controls. In the primary lane,
/// picking a grid cell that names a preset switches the entire preset (so no other section,
/// including Texture / Halftone / dynamics, is inherited from the previous brush); the secondary
/// lane and the synthetic entries without a preset only write the tip artwork into `b.tip`.
/// Returns the preset name to switch to when the caller must issue `tools.setBrush {preset}`.
fn tip_shape(ui: &mut egui::Ui, b: &mut BrushSettings, presets: &[BrushPreset], secondary: bool) -> Option<String> {
    let entries = cached_tip_patterns(ui.ctx(), presets);
    let current_key = if b.triangle { "Triangle".to_string() } else { pattern_key(&b.tip) };
    if let Some(entry) = tip_grid(ui, "brush-tip-grid", &entries, Some(&current_key)).and_then(|i| entries.get(i)) {
        if entry.key != current_key {
            if !secondary
                && let Some(preset) = entry.preset.clone()
            {
                return Some(preset);
            }
            if entry.triangle {
                b.triangle = true;
                b.square = false;
                b.tip = TipShape::Round;
                b.c3_tip_math = true;
            } else if entry.key == "Round" || matches!(entry.pattern, TipShape::Round) {
                b.triangle = false;
                b.square = false;
                b.tip = TipShape::Round;
                b.c3_tip_math = true;
            } else {
                b.tip = entry.pattern.clone();
                // Triangle and square take precedence over TipShape when rendering; clear them so
                // the picked artwork is what actually paints. They are mode switches, not settings.
                b.triangle = false;
                b.square = false;
            }
        }
    }
    let orig = b.tip.bitmap_size().map(|(w, h)| w.max(h) as f32);
    size_row(ui, tl!("Size"), &mut b.size, MAX_BRUSH_SIZE, orig);
    // The tip's own curve takes 60 % of the controls column, and its two numbers sit at the curve's
    // right: the dial reads as the brush's tip instead of a small gauge, and neither the Roundness
    // nor the Angle caption is cut short.
    let lane = ui.available_width();
    let side = (lane * TIP_CURVE_SHARE).floor().max(84.0);
    let mut widget_angle = if b.c3_tip_math { -b.angle } else { b.angle };
    let widget_changed = ui
        .horizontal_top(|ui| {
            let changed = ellipse_widget_sized(ui, &mut widget_angle, &mut b.roundness, side);
            ui.add_space(ui.spacing().item_spacing.x.max(8.0));
            let col = ui.available_width().max(56.0);
            ui.vertical(|ui| {
                ui.set_width(col);
                ui.spacing_mut().item_spacing.y = 5.0;
                // The two rows sit centred against the curve's height.
                ui.add_space(((side - 84.0) / 2.0).max(0.0));
                let mut roundness = (b.roundness * 100.0).round();
                if stacked_field(ui, tl!("Roundness"), &mut roundness, 1.0..=100.0, "%", col) {
                    b.roundness = (roundness / 100.0).clamp(0.01, 1.0);
                }
                let mut angle = if b.c3_tip_math { -b.angle } else { b.angle };
                if stacked_field(ui, tl!("Angle"), &mut angle, -180.0..=180.0, "°", col) {
                    b.angle = if b.c3_tip_math { -angle } else { angle };
                    widget_angle = angle;
                }
            });
            changed
        })
        .inner;
    if widget_changed {
        b.angle = if b.c3_tip_math { -widget_angle } else { widget_angle };
    }
    // The spacing parameter (minimum / maximum / jitter / control) lives with the tip's own
    // controls, below the ellipse.
    let old_jitter = b.scattering.spacing_jitter;
    let mut spacing = b.spacing;
    parameter(ui, "scatter-spacing-control", tl!("Spacing"), &mut spacing, &mut b.scattering.spacing_jitter, 0.01..=10.0, true, false, true);
    if spacing != b.spacing {
        b.spacing = spacing;
        b.spacing_enabled = true;
    }
    if b.scattering.spacing_jitter != old_jitter {
        b.scattering.enabled = true;
    }
    None
}

/// Live preview strip at the top of the Halftone pane: a coverage ramp from bare paper to solid
/// ink, printed through the same pre-baked screen as the brush so the whole dot-size range is
/// visible. Cached per parameter signature; dragging a slider only re-renders this small strip.
fn halftone_preview(ui: &mut egui::Ui, h: &paint::Halftone, brush_size: f32) {
    use std::hash::{Hash, Hasher};
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width().floor().clamp(120.0, 320.0) as u32;
    let height = 60u32;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_vec(h).unwrap_or_default().hash(&mut hasher);
    (w, height, brush_size.to_bits(), t.field.to_array(), t.text.to_array()).hash(&mut hasher);
    let sig = hasher.finish();
    let id = egui::Id::new("brush-halftone-preview-tex");
    let ctx = ui.ctx().clone();
    let cached = ctx.data(|d| d.get_temp::<(u64, egui::TextureHandle)>(id));
    let tex = match cached {
        Some((s, tex)) if s == sig => tex,
        _ => {
            let enabled = paint::Halftone { enabled: true, ..h.clone() };
            let mask = paint::HalftoneMask::for_brush(&enabled, brush_size);
            let text = t.text.to_array();
            let mut rgba = Vec::with_capacity((w * height * 4) as usize);
            for y in 0..height {
                for x in 0..w {
                    let coverage = x as f32 / (w.saturating_sub(1).max(1)) as f32;
                    let c = mask.as_ref().map_or(0.0, |m| m.apply(coverage, x as i32, y as i32));
                    rgba.extend_from_slice(&[text[0], text[1], text[2], (c * 255.0).round().clamp(0.0, 255.0) as u8]);
                }
            }
            let image = egui::ColorImage::from_rgba_unmultiplied([w as usize, height as usize], &rgba);
            let tex = ctx.load_texture("brush-halftone-preview", image, egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, (sig, tex.clone())));
            tex
        }
    };
    let (rect, _) = ui.allocate_exact_size(vec2(w as f32, height as f32), Sense::hover());
    ui.painter().rect_filled(rect, t.radius_sm, t.field);
    ui.painter().image(tex.id(), rect, egui::Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
    ui.painter().rect_stroke(rect, t.radius_sm, Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
    ui.add_space(2.0);
}

fn halftone_settings(ui: &mut egui::Ui, b: &mut BrushSettings) {
    let brush_size = b.size;
    let h = &mut b.halftone;
    halftone_preview(ui, h, brush_size);
    let shape_opts = [
        (paint::HalftoneShape::Round, tl!("Dot")),
        (paint::HalftoneShape::Diamond, tl!("Diamond")),
        (paint::HalftoneShape::Ellipse, tl!("Ellipse")),
        (paint::HalftoneShape::Square, tl!("Square")),
        (paint::HalftoneShape::Cross, tl!("Cross")),
        (paint::HalftoneShape::Line, tl!("Line")),
    ];
    labeled_dropdown(ui, tl!("Shape:"), "brush-halftone-shape", &mut h.shape, &shape_opts);
    labeled_dropdown(ui, tl!("Screen:"), "brush-halftone-screen", &mut h.color, &[(false, tl!("Grayscale")), (true, tl!("Color"))]);
    num(ui, tl!("Strength"), &mut h.strength, 0.0..=100.0, "%");
    num(ui, tl!("Screen Size"), &mut h.size, 1.0..=200.0, " px");
    num(ui, tl!("Screen Angle"), &mut h.angle, -180.0..=180.0, "°");
    num(ui, tl!("Dot Gain"), &mut h.density, 0.0..=100.0, "%");
    num(ui, tl!("Brightness"), &mut h.brightness, -100.0..=100.0, "%");
    num(ui, tl!("Contrast"), &mut h.contrast, -100.0..=100.0, "%");
    num(ui, tl!("Roughness"), &mut h.jitter, 0.0..=100.0, "%");
    num(ui, tl!("White Strength"), &mut h.white, 0.0..=100.0, "%");
    num(ui, tl!("Black Strength"), &mut h.black, 0.0..=100.0, "%");
    widgets::checkbox(ui, &mut h.preserve_white, tl!("Preserve White"));
}

fn shape_dynamics(ui: &mut egui::Ui, b: &mut BrushSettings) {
    let sd = &mut b.shape_dynamics;
    parameter(ui, "brush-angle-ctl", tl!("Angle"), &mut b.angle, &mut sd.angle, -180.0..=180.0, false, true, true);
    parameter(ui, "brush-round-ctl", tl!("Roundness"), &mut b.roundness, &mut sd.roundness, 0.01..=1.0, true, false, true);
    // 0.23.5 的 ShapeDynamics 没有 Tilt Angle/Size/Opacity 与 Follow Azimuth，保留空白。
    let mut stroke = sd.stroke_jitter.jitter * 100.0;
    let mut minimum = sd.stroke_jitter.minimum * 100.0;
    if numeric_fields(ui, tl!("Stroke Jitter"), [(Some(&mut minimum), 0.0..=100.0, "%"), (Some(&mut stroke), 0.0..=1000.0, "%"), (None, 0.0..=100.0, "%")]) {
        sd.stroke_jitter.jitter = stroke / 100.0;
        sd.stroke_jitter.minimum = minimum / 100.0;
    }
    control_row(ui, "stroke-jitter-control", &mut sd.stroke_jitter, false);
}

fn scattering(ui: &mut egui::Ui, b: &mut BrushSettings) {
    let sc = &mut b.scattering;
    let mut scatter = sc.scatter.jitter * 100.0;
    let mut minimum = sc.scatter.minimum * 100.0;
    let mut jitter = sc.range_jitter * 100.0;
    if numeric_fields(
        ui,
        tl!("Scatter"),
        [
            (Some(&mut minimum), 0.0..=100.0, "%"),
            (Some(&mut scatter), 0.0..=if b.c3_tip_math { 5000.0 } else { 1000.0 }, "%"),
            (Some(&mut jitter), 0.0..=100.0, "%"),
        ],
    ) {
        sc.scatter.jitter = scatter / 100.0;
        sc.scatter.minimum = (minimum / 100.0).clamp(0.0, 1.0);
        sc.range_jitter = (jitter / 100.0).clamp(0.0, 1.0);
    }
    control_row(ui, "brush-scatter-ctl", &mut sc.scatter, false);
    let mut count = sc.count as f32;
    let mut minimum = sc.minimum_count.unwrap_or(sc.count_jitter.minimum * count).max(1.0);
    let mut jitter = sc.count_jitter.jitter * 100.0;
    // Count and jitter retain their own supported ranges.
    let old_minimum = minimum;
    if numeric_fields(ui, tl!("Count"), [(Some(&mut minimum), 1.0..=16.0, ""), (Some(&mut count), 1.0..=16.0, ""), (Some(&mut jitter), 0.0..=100.0, "%")]) {
        sc.count = count.round() as u32;
        if minimum != old_minimum {
            sc.minimum_count = Some(minimum);
        }
        sc.count_jitter.jitter = jitter / 100.0;
    }
    control_row(ui, "brush-count-ctl", &mut sc.count_jitter, false);
    widgets::checkbox(ui, &mut sc.both_axes, tl!("Both Axes"));
    let mut spacing = b.spacing;
    parameter(ui, "scatter-spacing-control", tl!("Spacing"), &mut spacing, &mut sc.spacing_jitter, 0.01..=10.0, true, false, true);
    if spacing != b.spacing {
        b.spacing = spacing;
        b.spacing_enabled = true;
    }
}

/// A square thumbnail of `pattern` with the texture's current Invert / Brightness / Contrast
/// adjustments applied, cached per slot. Used by the texture picker grid for the built-in
/// patterns, the scanned user assets and the current custom pattern.
fn texture_thumb(ui: &egui::Ui, slot: &str, tx: &paint::Texture, pattern: &Pattern, n: u32) -> egui::TextureHandle {
    let ctx = ui.ctx();
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    match pattern {
        Pattern::Procedural { style, size, seed } => (*style as u32, *size, *seed, 0u64).hash(&mut h),
        p => p.bitmap().map_or((0, 0, 0, 0), |g| {
            (g.width, g.height, g.data.len() as u32, g.data.iter().step_by((g.data.len() / 512).max(1)).map(|v| *v as u32).sum::<u32>())
        })
        .hash(&mut h),
    }
    tx.invert.hash(&mut h);
    tx.brightness.to_bits().hash(&mut h);
    tx.contrast.to_bits().hash(&mut h);
    n.hash(&mut h);
    let sig = h.finish();
    let slot_name = format!("texture-thumb-{slot}");
    let sample = {
        let mut sample = tx.clone();
        sample.pattern = pattern.clone();
        sample
    };
    brush_preview::with_cache(ctx, |c| {
        c.get(&slot_name, sig, || {
            let img = match &sample.pattern {
                Pattern::Procedural { style, size, seed } => paint::procedural::pattern(*style, (*size).clamp(4, 1024), *seed),
                p => match p.bitmap() {
                    Some(g) if g.is_valid() => {
                        paint::tile::PatternImage { width: g.width as usize, height: g.height as usize, data: g.to_f32() }
                    }
                    _ => paint::tile::PatternImage { width: 1, height: 1, data: vec![0.5] },
                },
            };
            let px: Vec<u8> = (0..n * n)
                .flat_map(|i| {
                    let x = sample.level(img.sample_wrap((i % n) as f32, (i / n) as f32));
                    let g = (x * 255.0).round() as u8;
                    [g, g, g, 255]
                })
                .collect();
            let img = egui::ColorImage::from_rgba_unmultiplied([n as usize, n as usize], &px);
            ctx.load_texture(slot_name.clone(), img, egui::TextureOptions::LINEAR)
        })
    })
}

#[derive(Clone, Copy)]
enum TextureChoice {
    Procedural(PatternStyle),
    Asset(usize),
    /// The current pattern isn't in the list (a preset's packaged tile): selecting it is a no-op.
    KeepCustom,
}

fn texture_pattern_key(pattern: &Pattern) -> Option<String> {
    match pattern {
        Pattern::Tile(g) => Some(photocraft_engine::preset_store::tip_hash(g)),
        Pattern::Stored(r) => Some(r.key.clone()),
        Pattern::Procedural { .. } => None,
    }
}

fn texture_choice_pattern(tx: &paint::Texture, assets: &[photocraft_engine::texture_assets::TextureAsset], choice: TextureChoice) -> Option<Pattern> {
    match choice {
        TextureChoice::Procedural(style) => {
            let size = match &tx.pattern {
                Pattern::Procedural { size, .. } => *size,
                _ => 128,
            };
            Some(Pattern::Procedural { style, size, seed: 1 })
        }
        TextureChoice::Asset(i) => {
            let asset = assets.get(i)?;
            photocraft_engine::texture_assets::load_tile(&asset.path).ok().map(Pattern::Tile)
        }
        TextureChoice::KeepCustom => None,
    }
}

/// Scan the texture folder (cached on the egui context; `refresh` forces a rescan).
fn texture_assets_cached(ctx: &egui::Context, dir: Option<&std::path::Path>, refresh: bool) -> Vec<photocraft_engine::texture_assets::TextureAsset> {
    let Some(dir) = dir else { return Vec::new() };
    let id = egui::Id::new("brush-texture-assets-cache");
    if !refresh
        && let Some((cached_dir, assets)) = ctx.data(|d| d.get_temp::<(std::path::PathBuf, Vec<photocraft_engine::texture_assets::TextureAsset>)>(id))
        && cached_dir == dir
    {
        return assets;
    }
    let assets = photocraft_engine::texture_assets::scan_dir(dir);
    ctx.data_mut(|d| d.insert_temp(id, (dir.to_path_buf(), assets.clone())));
    assets
}

fn texture(ui: &mut egui::Ui, b: &mut BrushSettings, services: &crate::Services) {
    let tx = &mut b.texture;
    let t = Tokens::get(ui.ctx());
    // Toolbar: Open Folder on the left, Refresh on the far right.
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    let dir = services.textures_dir.clone();
    let mut refresh = false;
    let mut left_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center)));
    left_ui.set_clip_rect(left_ui.clip_rect().union(bar));
    let tint = if dir.is_some() { t.text } else { t.text_faint };
    let open = left_ui.add_enabled(dir.is_some(), egui::Button::image_and_text(icons::image("folder-open", 13.0, tint), tl!("Open Folder")));
    open.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, dir.is_some(), tl!("Open Folder")));
    if open.clicked()
        && let Some(dir) = &dir
    {
        let _ = std::fs::create_dir_all(dir);
        if let Some(open_folder) = &services.open_folder {
            let _ = open_folder(dir);
        }
    }
    let refresh_rect = egui::Rect::from_min_size(pos2(bar.right() - 24.0, bar.top()), vec2(24.0, 24.0));
    let mut right_ui = ui.new_child(egui::UiBuilder::new().max_rect(refresh_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
    right_ui.set_clip_rect(right_ui.clip_rect().union(bar));
    if icons::button(&mut right_ui, "rotate-cw", 24.0, false, tl!("Refresh Textures")).clicked() {
        refresh = true;
    }
    let assets = texture_assets_cached(ui.ctx(), dir.as_deref(), refresh);

    // Grid entries: the four built-in procedural patterns, then the scanned folder assets, then
    // (when needed) the current custom pattern. Mirrors the Tip grid's artwork + picker layout.
    let current_key = texture_pattern_key(&tx.pattern);
    let selected_style = match &tx.pattern {
        Pattern::Procedural { style, .. } => Some(*style),
        _ => None,
    };
    let proc_size = match &tx.pattern {
        Pattern::Procedural { size, .. } => *size,
        _ => 128,
    };
    struct TextureItem {
        label: String,
        choice: TextureChoice,
        preview: Pattern,
        selected: bool,
    }
    let mut items: Vec<TextureItem> = Vec::new();
    for (style, label) in PATTERNS {
        items.push(TextureItem {
            label: tl!(label).to_string(),
            choice: TextureChoice::Procedural(style),
            preview: Pattern::Procedural { style, size: proc_size, seed: 1 },
            selected: selected_style == Some(style),
        });
    }
    for (i, asset) in assets.iter().enumerate() {
        items.push(TextureItem {
            label: asset.name.clone(),
            choice: TextureChoice::Asset(i),
            preview: Pattern::Tile((*asset.thumb).clone()),
            selected: current_key.as_deref() == Some(asset.key.as_str()),
        });
    }
    if matches!(tx.pattern, Pattern::Tile(_) | Pattern::Stored(_)) && !items.iter().any(|item| item.selected) {
        items.push(TextureItem {
            label: tl!("Custom").to_string(),
            choice: TextureChoice::KeepCustom,
            preview: tx.pattern.clone(),
            selected: true,
        });
    }
    let mut picked: Option<TextureChoice> = None;
    let frame = egui::Frame::NONE.fill(t.field).stroke(Stroke::new(1.0, t.field_border)).corner_radius(t.radius_sm as u8).inner_margin(egui::Margin::same(3));
    frame.show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt("brush-texture-grid").max_height(104.0).auto_shrink([false, true]).show(ui, |ui| {
            const GAP: f32 = 2.0;
            let cell_w = ((ui.available_width() - 8.0 - 4.0 * GAP) / 5.0).floor().max(30.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(GAP, GAP);
                for (i, item) in items.iter().enumerate() {
                    let (cell, resp) = ui.allocate_exact_size(vec2(cell_w, 50.0), Sense::click());
                    if !ui.is_rect_visible(cell) {
                        continue;
                    }
                    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &item.label));
                    if item.selected {
                        ui.painter().rect_filled(cell, 3.0, t.accent_soft);
                        ui.painter().rect_stroke(cell, 3.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(cell, 3.0, t.hover);
                    }
                    let side = 36.0_f32.min(cell_w - 6.0);
                    let ir = egui::Rect::from_center_size(cell.center(), vec2(side, side));
                    let tex = texture_thumb(ui, &format!("item-{i}"), tx, &item.preview, 48);
                    ui.painter().image(tex.id(), ir, egui::Rect::from_min_max(egui::Pos2::ZERO, pos2(1.0, 1.0)), Color32::WHITE);
                    ui.painter().rect_stroke(ir, 0.0, Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
                    if resp.on_hover_text(&item.label).clicked() {
                        picked = Some(item.choice);
                    }
                }
            });
        });
    });
    ui.add_space(6.0);
    // Picker button below the grid, on the same caption + right-aligned control row as the rest.
    let selected_idx = items.iter().position(|item| item.selected).unwrap_or(0);
    let mut chosen = selected_idx;
    let labels: Vec<String> = items.iter().map(|item| item.label.clone()).collect();
    let options: Vec<(usize, &str)> = labels.iter().enumerate().map(|(i, label)| (i, label.as_str())).collect();
    labeled_control_row(ui, tl!("Texture Pattern"), |ui, control_w| {
        if widgets::dropdown_literal(ui, "brush-pattern", tl!("Texture Pattern"), &mut chosen, &options, control_w) && chosen != selected_idx {
            picked = Some(items[chosen].choice);
        }
    });
    if let Some(choice) = picked
        && let Some(pattern) = texture_choice_pattern(tx, &assets, choice)
    {
        tx.pattern = pattern;
    }
    ui.add_space(2.0);
    if let Pattern::Procedural { size, .. } = &mut tx.pattern {
        let mut s = *size as f32;
        if num(ui, tl!("Pattern Size"), &mut s, 16.0..=1024.0, "px") {
            *size = s as u32;
        }
    }
    pct(ui, tl!("Scale"), &mut tx.scale, 10.0);
    let mut br = (tx.brightness * 150.0).round();
    if num(ui, tl!("Brightness"), &mut br, -150.0..=150.0, "") {
        tx.brightness = br / 150.0;
    }
    // Photoshop's -50..100 contrast onto the model's -1..1.
    let mut ct = if tx.contrast < 0.0 { tx.contrast * 50.0 } else { tx.contrast * 100.0 }.round();
    if num(ui, tl!("Contrast"), &mut ct, -50.0..=100.0, "") {
        tx.contrast = if ct < 0.0 { ct / 50.0 } else { ct / 100.0 };
    }
    labeled_dropdown(
        ui,
        tl!("Coordinates:"),
        "texture-coordinates",
        &mut tx.coordinate_mode,
        &[(paint::brush::TextureCoordinateMode::CanvasLocked, "Canvas Locked"), (paint::brush::TextureCoordinateMode::StrokeLocked, "Stroke Locked"), (paint::brush::TextureCoordinateMode::TipLocal, "Tip Local")],
    );
    widgets::checkbox(ui, &mut tx.each_tip, tl!("Texture Each Tip"));
    widgets::checkbox(ui, &mut tx.invert, tl!("Invert"));
    widgets::checkbox(ui, &mut b.protect_texture, tl!("Protect Texture"));
    ui.add_space(4.0);
    labeled_dropdown(ui, tl!("Mode:"), "brush-texture-mode", &mut tx.mode, &MASK_MODES);
    ui.add_space(4.0);
    parameter(ui, "brush-depth-ctl", tl!("Depth"), &mut tx.depth, &mut tx.depth_jitter, 0.0..=1.0, true, false, tx.each_tip);
}

pub(crate) fn secondary_defaults(b: &BrushSettings) -> BrushSettings {
    b.dual_brush.resolved_brush(b).unwrap_or_else(|| {
        let d = &b.dual_brush;
        BrushSettings {
            tip: d.tip.clone(),
            size: d.size,
            hardness: d.hardness,
            roundness: d.roundness,
            angle: d.angle,
            spacing: d.spacing,
            opacity: d.opacity,
            flow: d.flow,
            pressure_size: false,
            grain: d.grain.clone(),
            wet_edges: d.wet_edges,
            wet_edge: d.wet_edge.clone(),
            scattering: paint::Scattering {
                enabled: d.scatter > 0.0 || d.count > 1,
                scatter: Dynamic::jitter(d.scatter),
                both_axes: d.both_axes,
                count: d.count,
                ..Default::default()
            },
            ..Default::default()
        }
    })
}

/// The percentage beside a lane's name, in points: three digits and the `%` suffix.
const LANE_VALUE: f32 = 52.0;

/// The secondary colour's blend modes, for the mode picker in the panel's header row
/// (`brush_panel`): it sits by the close button, not beside the percentages. The list is
/// ProCraft's brush studio's: thirteen modes in its order.
pub(crate) const DUAL_MODES: [(MaskMode, &str); 10] = [
    (MaskMode::Multiply, "Multiply"),
    (MaskMode::Darken, "Darken"),
    (MaskMode::ColorBurn, "Color Burn"),
    (MaskMode::LinearBurn, "Linear Burn"),
    (MaskMode::Normal, "Normal"),
    (MaskMode::ColorDodge, "Color Dodge"),
    (MaskMode::Overlay, "Overlay"),
    (MaskMode::HardMix, "Hard Mix"),
    (MaskMode::Subtract, "Subtract"),
    (MaskMode::LinearHeight, "Linear Height"),
];

/// The lane tabs: one row, and only the picked lane's strength is shown (below, in the section
/// list's column), so the two lanes no longer read as two always-open percentages.
pub(crate) fn dual_brush_header(ui: &mut egui::Ui, lane: &mut usize) {
    // Tighter than the stock pill: the two tabs, the blend mode and the menu share one line of a
    // 340-point panel, and the stock padding ran the second tab into the blend mode's box.
    if widgets::pill_tab_sized(ui, tl!("Primary Brush"), *lane == 0, 10.0, 11.5).clicked() {
        *lane = 0;
    }
    ui.add_space(8.0);
    if widgets::pill_tab_sized(ui, tl!("Secondary Brush"), *lane == 1, 10.0, 11.5).clicked() {
        *lane = 1;
    }
}

/// The picked lane's strength percentage: a caption in the section list's column with the field
/// right-aligned to it, as the reference panel has it. Returns whether the value was edited.
pub(crate) fn lane_strength(ui: &mut egui::Ui, value: &mut f32) -> bool {
    let t = Tokens::get(ui.ctx());
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
    let galley = ui
        .painter()
        .layout_no_wrap(tl!("Strength").to_string(), theme::medium(12.0), t.text);
    ui.painter()
        .galley(pos2(row.left() + 7.0, row.center().y - galley.size().y / 2.0), galley, t.text);
    // Right-aligned to the column, as beside the reference panel's slider.
    let field_x = row.right() - LANE_VALUE;
    let mut field_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(egui::Rect::from_center_size(pos2(field_x + LANE_VALUE / 2.0, row.center().y), vec2(LANE_VALUE, 22.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    field_ui.set_clip_rect(field_ui.clip_rect().union(row));
    widgets::value_field_integer_named(&mut field_ui, tl!("Strength"), value, 0.0..=100.0, "%", LANE_VALUE).changed()
}

fn color_dynamics(ui: &mut egui::Ui, b: &mut BrushSettings) {
    let c = &mut b.color_dynamics;
    widgets::checkbox(ui, &mut c.per_tip, tl!("Apply Per Tip"));
    ui.add_space(6.0);
    for (id, label, amount, control, minimum) in [
        ("hue", "Hue Jitter", &mut c.hue_jitter, &mut c.hue_control, &mut c.hue_minimum),
        ("saturation", "Saturation Jitter", &mut c.saturation_jitter, &mut c.saturation_control, &mut c.saturation_minimum),
        ("brightness", "Brightness Jitter", &mut c.brightness_jitter, &mut c.brightness_control, &mut c.brightness_minimum),
        ("purity", "Purity", &mut c.purity, &mut c.purity_control, &mut c.purity_minimum),
    ] {
        ui.push_id(id, |ui| {
            let mut value = *amount * 100.0;
            let mut min = *minimum * 100.0;
            if numeric_fields(
                ui,
                tl!(label),
                [
                    (Some(&mut min), 0.0..=100.0, "%"),
                    (Some(&mut value), if id == "purity" { -100.0..=100.0 } else { 0.0..=100.0 }, "%"),
                    (None, 0.0..=100.0, "%"),
                ],
            ) {
                *amount = value / 100.0;
                *minimum = min.clamp(0.0, 100.0) / 100.0;
            }
            material_control(ui, id, control, &mut 25);
        });
    }
}

/// Tilt is stored in degrees (±90, W3C Pointer Events); Photoshop shows it as ±100 %.
fn tilt(ui: &mut egui::Ui, label: &str, deg: &mut f32) {
    let mut v = (*deg / 90.0).clamp(-1.0, 1.0);
    if signed_pct(ui, label, &mut v, -1.0, 1.0) {
        *deg = v * 90.0;
    }
}

#[allow(dead_code)] // Pose is not part of the reference categories.
fn pose(ui: &mut egui::Ui, b: &mut BrushSettings) {
    let p = &mut b.pose;
    tilt(ui, tl!("Tilt X"), &mut p.tilt_x);
    tilt(ui, tl!("Tilt Y"), &mut p.tilt_y);
    widgets::checkbox(ui, &mut p.override_tilt, tl!("Override Tilt"));
    ui.add_space(8.0);
    num(ui, tl!("Rotation"), &mut p.rotation, 0.0..=360.0, "°");
    widgets::checkbox(ui, &mut p.override_rotation, tl!("Override Rotation"));
    ui.add_space(8.0);
    pct(ui, tl!("Pressure"), &mut p.pressure, 1.0);
    widgets::checkbox(ui, &mut p.override_pressure, tl!("Override Pressure"));
}

fn material_control(ui: &mut egui::Ui, id: &str, control: &mut Control, fade_steps: &mut u32) {
    let gap = ui.spacing().item_spacing.x.max(ROW_LABEL_GAP);
    labeled_control_row(ui, tl!("Control:"), |ui, control_w| {
        let extras = if *control == Control::Fade { 56.0 + gap } else { 0.0 };
        widgets::dropdown(ui, id, tl!("Control:"), control, &reference_controls(id), (control_w - extras).max(60.0));
        if *control == Control::Fade {
            let mut n = *fade_steps as f32;
            if widgets::value_field_integer_named(ui, tl!("Fade steps"), &mut n, 1.0..=9999.0, "", 56.0)
                .on_hover_text(tl!("Fade steps"))
                .changed()
            {
                *fade_steps = n as u32;
            }
        }
    });
}

fn grain_settings(ui: &mut egui::Ui, settings: &mut Option<GrainSettings>) {
    let mut g = settings.clone().unwrap_or_default();
    let before = g.clone();
    let mut density = g.density * 100.0;
    let mut density_jitter = g.density_jitter * 100.0;
    if numeric_row(ui, tl!("Grain Density"), None, &mut density, Some(&mut density_jitter), 0.0..=100.0, "%") {
        g.density = density / 100.0;
        g.density_jitter = density_jitter / 100.0;
    }
    let mut size_jitter = g.size_jitter * 100.0;
    if numeric_fields(ui, tl!("Grain Size"), [(None, 1.0..=300.0, ""), (Some(&mut g.size), 1.0..=300.0, ""), (Some(&mut size_jitter), 0.0..=100.0, "%")]) {
        g.size_jitter = size_jitter / 100.0;
    }
    material_control(ui, "grain-control", &mut g.control, &mut g.fade_steps);
    if before != g {
        *settings = Some(g.clone());
    }
}

fn wet_settings(ui: &mut egui::Ui, settings: &mut Option<WetEdgeSettings>) {
    let mut w = settings.clone().unwrap_or_default();
    let before = w.clone();
    labeled_dropdown(
        ui,
        tl!("Wet Edge Mode"),
        "wet-style",
        &mut w.style,
        &[(WetStyle::Photoshop, "Photoshop"), (WetStyle::Watercolor, tl!("Watercolor")), (WetStyle::Watercolor2, tl!("Watercolor 2"))],
    );
    // The three wet-edge amounts use the same 0..100 % display as the mixing strength and the
    // blur strength: 100 % is the reference range's top (strength 2, width 5, softness 5), which is
    // what C3's `percent1000` binding shows.
    scaled_pct_row(ui, tl!("Strength"), &mut w.minimum_strength, &mut w.strength, 2.0);
    material_control(ui, "wet-control", &mut w.control, &mut w.fade_steps);
    labeled_dropdown(
        ui,
        tl!("Edge Control"),
        "wet-edge",
        &mut w.edge_control,
        &[(WetEdgeControl::Expansion, tl!("Expansion")), (WetEdgeControl::SoftCoverage, tl!("Soft Coverage"))],
    );
    labeled_dropdown(
        ui,
        tl!("Outline"),
        "wet-outline",
        &mut w.outline,
        &[(WetOutline::Stroke, tl!("Whole Stroke")), (WetOutline::Single, tl!("Single Tip"))],
    );
    labeled_dropdown(
        ui,
        tl!("Color Mode"),
        "wet-color",
        &mut w.color_mode,
        &[
            (WetColorMode::Normal, tl!("Normal")),
            (WetColorMode::Hsl, "HSL"),
            (WetColorMode::Multiply, tl!("Multiply")),
            (WetColorMode::ColorBurn, tl!("Color Burn")),
        ],
    );
    scaled_pct(ui, tl!("Softness"), &mut w.softness, 5.0);
    pct(ui, tl!("Darkening"), &mut w.brightness, 1.0);
    pct(ui, tl!("Saturation Boost"), &mut w.saturation, 1.0);
    pct(ui, tl!("Maximum Opacity"), &mut w.internal_translucency, 1.0);
    labeled_control_row(ui, tl!("Maximum Opacity Control"), |ui, control_w| {
        let picked = ui
            .scope(|ui| {
                widgets::dropdown(ui, "wet-opacity-control", tl!("Maximum Opacity Control"), &mut w.internal_translucency_control, &TRANSLUCENCY_CONTROLS, control_w)
            })
            .response;
        if w.internal_translucency_control == WetTranslucencyControl::Off {
            picked.on_hover_text(tl!("Off only applies the Maximum Opacity cap"));
        }
    });
    labeled_dropdown(
        ui,
        tl!("Width Mode"),
        "wet-width",
        &mut w.width_mode,
        &[(WetWidthMode::Ratio, tl!("Ratio")), (WetWidthMode::Fixed, tl!("Fixed Size"))],
    );
    if before.width_mode != w.width_mode && w.width_mode == WetWidthMode::Ratio {
        w.minimum_width = w.minimum_width.min(5.0);
    }
    if w.width_mode == WetWidthMode::Fixed {
        numeric_row(ui, tl!("Fixed Width"), Some(&mut w.minimum_width), &mut w.fixed_width, None, 0.0..=256.0, " px");
    } else {
        scaled_pct_row(ui, tl!("Width"), &mut w.minimum_width, &mut w.width, 5.0);
        // Switching back to a ratio clamps the shared minimum to the ratio's range.
        w.minimum_width = w.minimum_width.clamp(0.0, 5.0);
    }
    // Strength and width use continuous reference units, not integer pixel rows.
    if w != before {
        *settings = Some(w.clone());
    }
}

/// Controls for section `i` (see [`crate::brush_panel::SECTIONS`]). `presets` feed the Tip grid;
/// the primary lane returns the preset name picked there so the panel can switch the whole preset.
pub fn section_body(ui: &mut egui::Ui, b: &mut BrushSettings, i: usize, presets: &[BrushPreset]) {
    let services = crate::Services::default();
    let _ = section_body_with_canvas(ui, b, i, presets, &[], &services, false);
}

/// Keep the hidden legacy `pressure_*` shortcuts in step with the visible Control dropdowns:
/// once the user picks a Control (including Off), that dropdown is authoritative, so clearing the
/// stale shortcut keeps the `tools.setBrush` patch self-contained and saved presets clean. The
/// engine enforces the same rule for non-UI callers in `merge_brush`.
fn sync_pressure_shortcuts(b: &mut BrushSettings, old: &BrushSettings) {
    if b.shape_dynamics.size.control != old.shape_dynamics.size.control {
        b.pressure_size = false;
    }
    if b.transfer.opacity.control != old.transfer.opacity.control {
        b.pressure_opacity = false;
    }
    if b.transfer.flow.control != old.transfer.flow.control {
        b.pressure_flow = false;
    }
}

pub(crate) fn section_body_with_canvas(
    ui: &mut egui::Ui,
    b: &mut BrushSettings,
    i: usize,
    presets: &[BrushPreset],
    _canvases: &[paint::canvas_material::CanvasPreset],
    services: &crate::Services,
    secondary: bool,
) -> Option<String> {
    let t = Tokens::get(ui.ctx());
    let note = |ui: &mut egui::Ui, s: &str| {
        ui.label(RichText::new(s).color(t.text_faint).font(theme::medium(11.5)));
    };
    match i {
        0 => {
            return tip_shape(ui, b, presets, secondary);
        }
        1 => {
            let old = b.clone();
            parameter(ui, "brush-size-ctl", tl!("Size"), &mut b.size, &mut b.shape_dynamics.size, 1.0..=MAX_BRUSH_SIZE, false, false, true);
            parameter(ui, "brush-opacity-ctl", tl!("Opacity"), &mut b.opacity, &mut b.transfer.opacity, 0.0..=1.0, true, false, true);
            parameter_values(ui, "brush-flow-ctl", tl!("Flow"), &mut b.flow, &mut b.transfer.flow, 0.0..=1.0, true, false, true);
            // Flow stops at 0.1 % (0.001): the field shows whole percents, so its bottom reads
            // `0` while the brush keeps the faintest flow instead of going dry.
            b.flow = if b.flow.is_finite() { b.flow.max(paint::brush::FLOW_FLOOR) } else { paint::brush::FLOW_FLOOR };
            // Flow Algorithm sits right under the Flow values, above Flow's Control row.
            flow_algorithm_row(ui, &mut b.flow_algorithm_version);
            control_row(ui, "brush-flow-ctl", &mut b.transfer.flow, false);
            ui.add_space(6.0);
            ui.add_enabled_ui(b.c3_tip_math || matches!(b.tip, TipShape::Round), |ui| {
                parameter(ui, "hardness-control", tl!("Hardness"), &mut b.hardness, &mut b.hardness_dynamic, 0.0..=1.0, true, false, true);
            });
            grain_settings(ui, &mut b.grain);
            shape_dynamics(ui, b);
            inertia_settings(ui, b);
            scattering(ui, b);
            if b.shape_dynamics != old.shape_dynamics {
                b.shape_dynamics.enabled = true;
            }
            if b.scattering != old.scattering {
                b.scattering.enabled = true;
            }
            if b.transfer != old.transfer {
                b.transfer.enabled = true;
            }
            sync_pressure_shortcuts(b, &old);
        }
        2 => motion_settings(ui, b),
        3 => {
            ui.add_enabled_ui(b.texture.enabled, |ui| texture(ui, b, services));
        }
        4 => {
            color_attributes(ui, &mut b.color_attributes);
            ui.separator();
            color_dynamics(ui, b);
        }
        5 => {
            ui.add_enabled_ui(b.wet_edges, |ui| wet_settings(ui, &mut b.wet_edge));
        }
        6 => {
            ui.add_enabled_ui(b.mix_settings.enabled, |ui| mix_settings(ui, &mut b.mix_settings));
        }
        7 => pigment_settings(ui, &mut b.pigment, true),
        8 => halftone_settings(ui, b),
        _ => note(ui, ""),
    }
    None
}

fn signed_curve(ui: &mut egui::Ui, id: &str, curve: &mut Option<paint::pigment_material::SignedCurve>, maximum: f32, minimum: f32, control: Control) {
    // Every curve starts flat along the bottom (0 %); once a pressure-like control is chosen,
    // show the matching straight response until the user bends it.
    let lower = if maximum > 1e-4 { (minimum / maximum).clamp(0.0, 1.0) } else { 0.0 };
    let fallback = match control {
        Control::Off => paint::pigment_material::SignedCurve::default(),
        Control::PenPressureInverse => paint::pigment_material::SignedCurve::line_between(1.0, lower),
        _ => paint::pigment_material::SignedCurve::line_between(lower, 1.0),
    };
    let mut value = curve.clone().unwrap_or(fallback);
    let was_absolute = value.absolute;
    if was_absolute {
        value.normalize_absolute(value.peak().max(1e-4), -1.0);
    }
    if effect_curve_graph(ui, id, &mut value, true) || was_absolute {
        *curve = Some(value);
    }
}

fn effect_curve_graph(ui: &mut egui::Ui, id: &str, curve: &mut paint::pigment_material::SignedCurve, signed: bool) -> bool {
    let before = curve.clone();
    let minimum = if signed { -1.0 } else { 0.0 };
    let mut enabled_changed = false;
    ui.push_id(id, |ui| {
        if signed && widgets::checkbox(ui, &mut curve.enabled, tl!("Enabled")).changed() {
            enabled_changed = true;
        }
        let t = Tokens::get(ui.ctx());
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width().min(260.0), 120.0), Sense::click_and_drag());
        let graph = rect.shrink(8.0);
        ui.painter().rect_filled(rect, t.radius_sm, t.field);
        let y_at = |v: f32| graph.bottom() - (v - minimum) / (1.0 - minimum) * graph.height();
        let zero_y = y_at(0.0).clamp(graph.top(), graph.bottom());
        ui.painter().line_segment([pos2(graph.left(), zero_y), pos2(graph.right(), zero_y)], Stroke::new(1.0, t.field_border));
        let to_pos = |p: [f32; 2]| pos2(graph.left() + p[0] * graph.width(), y_at(p[1].clamp(minimum, 1.0)));
        // Draw the shape even when the tick is off (a disabled curve still shows what it would do).
        let preview = paint::pigment_material::SignedCurve { enabled: true, ..curve.clone() };
        let line: Vec<_> = (0..=128)
            .map(|i| {
                let x = i as f32 / 128.0;
                to_pos([x, preview.value(x).clamp(minimum, 1.0)])
            })
            .collect();
        ui.painter().add(egui::Shape::line(line, Stroke::new(1.5, t.accent)));
        // Four points lie on the curve: no handles and no separate control points to fight over.
        let key = ui.id().with("signed-curve-point");
        let nearest = |pos: egui::Pos2| {
            curve
                .points
                .iter()
                .enumerate()
                .map(|(i, p)| (i, to_pos(*p).distance(pos)))
                .filter(|(_, d)| *d <= 24.0)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i)
        };
        let hovered = response.hover_pos().or_else(|| response.interact_pointer_pos()).and_then(&nearest);
        if (response.hovered() || response.dragged()) && hovered.is_some() {
            ui.ctx().set_cursor_icon(if response.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
        }
        // Grab the point under the press, not under the pointer after egui's drag threshold moved it.
        if response.drag_started()
            && let Some(at) = ui.input(|i| i.pointer.press_origin()).or_else(|| response.interact_pointer_pos())
        {
            let picked = nearest(at).unwrap_or(usize::MAX);
            ui.data_mut(|d| d.insert_temp(key, picked));
        }
        if response.dragged()
            && let Some(pos) = response.interact_pointer_pos()
            && let Some(selected @ 0..4) = ui.data(|d| d.get_temp::<usize>(key)).filter(|&i| i < 4)
        {
            // Ends keep their x and move over the full height; the two middle points move freely in
            // the box, stopping just short of their neighbours so the curve stays a function of x.
            let y = ((graph.bottom() - pos.y) / graph.height() * (1.0 - minimum) + minimum).clamp(minimum, 1.0);
            let gap = 0.01;
            let x = (pos.x - graph.left()) / graph.width();
            let x = match selected {
                0 => 0.0,
                3 => 1.0,
                1 => x.clamp(gap, (curve.points[2][0] - gap).max(gap)),
                _ => x.clamp((curve.points[1][0] + gap).min(1.0 - gap), 1.0 - gap),
            };
            curve.points[selected] = [x, y];
            curve.absolute = false;
            curve.normalize_handles_with_minimum(minimum);
        }
        if response.drag_stopped() {
            ui.data_mut(|d| d.insert_temp(key, usize::MAX));
        }
        let active = ui.data(|d| d.get_temp::<usize>(key)).filter(|&i| i < 4 && response.dragged());
        for (i, p) in curve.points.into_iter().enumerate() {
            let pos = to_pos(p);
            if active == Some(i) || (hovered == Some(i) && response.hovered()) {
                ui.painter().circle_stroke(pos, 8.0, Stroke::new(1.0, t.accent));
            }
            ui.painter().circle_filled(pos, 5.0, t.card);
            ui.painter().circle_stroke(pos, 5.0, Stroke::new(1.5, t.text));
        }
    });
    enabled_changed || *curve != before
}

pub(crate) fn pigment_settings(ui: &mut egui::Ui, settings: &mut Option<paint::pigment_material::PigmentSettings>, _primary: bool) {
    let mut p = settings.clone().unwrap_or_default();
    let before = p.clone();
    // Brushes and presets saved before the section was wired up carry `enabled` with every material
    // parameter still at the zero default, which paints a field of zeros: heal them once, on sight.
    if p.enabled && p.thickness == 0.0 && p.visual_thickness == 0.0 && p.highlight_strength == 0.0 {
        p.thickness = 60.0;
        p.highlight_strength = 0.3;
    }
    pct(ui, tl!("Highlight Strength"), &mut p.highlight_strength, 1.0);
    pct(ui, tl!("Highlight Brightness"), &mut p.highlight_brightness, 1.0);
    pct(ui, tl!("Highlight Ratio"), &mut p.highlight_ratio, 1.0);
    let thickness_fraction = (p.thickness / 100.0).clamp(0.0, 1.0);
    for (id, label, value, minimum, jitter, control) in [
        ("thickness", "Thickness", &mut p.thickness, &mut p.thickness_minimum, &mut p.thickness_jitter, &mut p.thickness_control),
        (
            "visual-height",
            "Texture Strength",
            &mut p.visual_thickness,
            &mut p.visual_thickness_minimum,
            &mut p.visual_thickness_jitter,
            &mut p.visual_thickness_control,
        ),
    ] {
        ui.push_id(id, |ui| {
            numeric_row(ui, tl!(label), Some(minimum), value, Some(jitter), 0.0..=100.0, "");
            material_control(ui, id, control, &mut 25);
            if id == "thickness" {
                let minimum_fraction = *minimum / 100.0;
                signed_curve(ui, "pigment-thickness-curve", &mut p.thickness_curve, thickness_fraction, minimum_fraction, *control);
            }
        });
    }
    if p != before {
        *settings = Some(p);
    }
}

fn mix_settings(ui: &mut egui::Ui, m: &mut paint::transport::BrushMixSettings) {
    use paint::transport::MixAlgorithm as A;
    labeled_dropdown(ui, tl!("Mix Type"), "mix-algorithm", &mut m.algorithm, &[(A::V1, "v1"), (A::V2, "v2"), (A::V3, "v3")]);
    // Each curve is its effect's switch and strength at once: the tick turns mixing / blur on
    // and off, the curve sets the strength under pen pressure (flat 100 % for a mouse).
    // With no stored curve every section starts flat along the bottom (0 %), never at the top.
    reference_effect_curve(ui, "mix-pressure-curve", tl!("Mixing"), &mut m.mix_pressure_curve, true);
    reference_effect_curve(ui, "blur-pressure-curve", tl!("Blur"), &mut m.blur_pressure_curve, false);
}

fn default_effect_curve(enabled: bool) -> paint::pigment_material::SignedCurve {
    let mut c = paint::pigment_material::SignedCurve::default();
    c.enabled = enabled;
    c
}

fn reference_effect_curve(ui: &mut egui::Ui, id: &str, label: &str, curve: &mut Option<paint::pigment_material::SignedCurve>, default_enabled: bool) {
    let mut value = curve.clone().unwrap_or_else(|| default_effect_curve(default_enabled));
    let was_absolute = value.absolute;
    if was_absolute {
        // Old absolute curves baked their strength into the Y height; rescale the peak to 100 %
        // instead of dividing by the removed numeric strength (which left bell curves near flat).
        let peak = value.peak();
        if peak <= 1e-4 {
            let enabled = value.enabled;
            value = default_effect_curve(enabled);
        } else {
            value.normalize_absolute(peak, 0.0);
        }
    }
    let before = value.clone();
    let mut ticked = false;
    ui.push_id(id, |ui| {
        ticked = widgets::checkbox(ui, &mut value.enabled, label).changed();
    });
    let dragged = effect_curve_graph(ui, id, &mut value, false);
    if ticked || dragged || was_absolute || value != before {
        *curve = Some(value);
    }
}

pub(crate) fn color_attributes(ui: &mut egui::Ui, attributes: &mut paint::brush::ColorAttributes) {
    let modes: Vec<_> = paint::AttributeMode::ALL.into_iter().map(|m| (m, m.label())).collect();
    labeled_dropdown(ui, tl!("Blend Attribute"), "blend-attribute", &mut attributes.blend, &modes);
    pct(ui, tl!("Strength"), &mut attributes.blend_strength, 1.0);
    labeled_dropdown(ui, tl!("Color Attribute"), "color-attribute", &mut attributes.color, &modes);
    ui.push_id("color-strength", |ui| pct(ui, tl!("Strength"), &mut attributes.color_strength, 1.0));
}

fn anchor_pad_point(relative: egui::Vec2, radius: f32) -> egui::Vec2 {
    let point = relative / radius;
    point / point.length().max(1.0)
}

fn anchor_pad(ui: &mut egui::Ui, x: &mut f32, y: &mut f32, brush_size: f32) {
    let t = Tokens::get(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(84.0, 84.0), Sense::click_and_drag());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Slider, ui.is_enabled(), tl!("Anchor Point")));
    let center = rect.center();
    let radius = (brush_size.min(42.0) * 0.65).max(10.0);
    if ui.is_enabled() && (response.is_pointer_button_down_on() || response.clicked())
        && let Some(pointer) = response.interact_pointer_pos()
    {
        let point = anchor_pad_point(pointer - center, radius);
        *x = point.x;
        *y = point.y;
    }
    let painter = ui.painter();
    painter.circle_filled(center, 40.0, t.field);
    painter.circle_stroke(center, 40.0, Stroke::new(1.0, t.field_border));
    painter.line_segment([center - vec2(40.0, 0.0), center + vec2(40.0, 0.0)], Stroke::new(1.0, t.separator));
    painter.line_segment([center - vec2(0.0, 40.0), center + vec2(0.0, 40.0)], Stroke::new(1.0, t.separator));
    painter.circle_filled(center, radius, t.accent.gamma_multiply(0.20));
    painter.circle_stroke(center, radius, Stroke::new(1.5, t.accent));
    let point = center + vec2(x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0)) * radius;
    painter.line_segment([center, point], Stroke::new(1.5, t.accent));
    painter.circle_filled(point, 4.0, t.text);
    painter.circle_stroke(point, 4.0, Stroke::new(1.0, t.accent));
}

fn motion_settings(ui: &mut egui::Ui, b: &mut BrushSettings) {
    use paint::motion::GuideMode;
    let brush_size = b.size;
    let motion = &mut b.motion;
    ui.add_enabled_ui(motion.enabled, |ui| {
        anchor_pad(ui, &mut motion.anchor_point_x, &mut motion.anchor_point_y, brush_size);
        labeled_dropdown(ui, tl!("Guide"), "motion-guide-mode", &mut motion.guide_mode, &[(GuideMode::Off, "Off"), (GuideMode::Anchor, "Anchor")]);
        pct(ui, tl!("Anchor Delay"), &mut motion.anchor_delay, 1.0);
        pct(ui, tl!("Anchor Smooth"), &mut motion.anchor_smooth, 1.0);
        pct(ui, tl!("Stroke Smoothing"), &mut motion.smoothing, 1.0);
        pct(ui, tl!("Tilt Delay"), &mut motion.tilt_delay, 1.0);
        widgets::checkbox(ui, &mut motion.anchor_delay_pressure_enabled, tl!("Pressure Controls Anchor Delay"));
    });
    ui.separator();
    // 运笔 › 拉绳模式: ProCraft's pulled-string lag, kept independently editable.
    let rope = &mut b.smoothing;
    let mut enabled = rope.enabled && rope.pulled_string;
    if widgets::checkbox(ui, &mut enabled, tl!("Pulled String Mode")).changed() {
        rope.enabled = enabled;
        rope.pulled_string = enabled;
        if enabled && rope.amount <= 0.0 {
            rope.amount = 0.1;
        }
    }
    ui.add_enabled_ui(enabled, |ui| {
        let mut length = rope.amount * paint::dynamics::MAX_STRING_PX as f32;
        if num(ui, tl!("Length:"), &mut length, 0.0..=paint::dynamics::MAX_STRING_PX as f32, "px") {
            rope.amount = length / paint::dynamics::MAX_STRING_PX as f32;
        }
        widgets::checkbox(ui, &mut rope.catch_up_on_end, tl!("Catch-up on Stroke End"));
        widgets::checkbox(ui, &mut rope.adjust_for_zoom, tl!("Adjust for Zoom"));
    });
}

fn inertia_settings(ui: &mut egui::Ui, b: &mut BrushSettings) {
    let inertia = &mut b.inertia;
    let before = inertia.clone();
    let mut amount = inertia.amount * 100.0;
    if numeric_fields(
        ui,
        tl!("Inertia"),
        [(Some(&mut inertia.min_distance), 0.0..=10000.0, "px"), (Some(&mut amount), 0.0..=100.0, "%"), (None, 0.0..=100.0, "%")],
    ) {
        inertia.amount = amount / 100.0;
    }
    labeled_dropdown(ui, tl!("Control:"), "inertia-control", &mut inertia.control, &reference_controls("inertia-control"));
    if *inertia != before {
        inertia.enabled = inertia.amount > 0.0;
    }
}

#[allow(dead_code)] // Canvas material is not part of the reference categories.
fn canvas_settings(ui: &mut egui::Ui, b: &mut BrushSettings, presets: &[BrushPreset], canvases: &[paint::canvas_material::CanvasPreset]) {
    let Some(m) = b.canvas_material.as_mut() else { return };
    ui.horizontal(|ui| {
        dim(ui, tl!("Pattern:"));
        let selected = canvases
            .iter()
            .find(|p| Some(p.id.as_str()) == m.preset_id.as_deref())
            .map(|p| p.name.as_str())
            .or(m.preset_id.as_deref())
            .unwrap_or(tl!("Choose Pattern"));
        egui::ComboBox::from_id_salt("canvas-material-preset").selected_text(selected).show_ui(ui, |ui| {
            for preset in canvases {
                if ui.selectable_label(m.preset_id.as_deref() == Some(&preset.id), &preset.name).clicked() {
                    *m = preset.material.clone();
                    m.enabled = true;
                }
            }
            for preset in presets {
                if let Some(other) = &preset.brush.canvas_material
                    && other.pattern.bitmap().is_some()
                    && ui.selectable_label(m.preset_id == other.preset_id, &preset.name).clicked()
                {
                    *m = other.clone();
                    m.enabled = true;
                }
            }
        });
    });
    if m.pattern.bitmap().is_none() {
        dim(ui, tl!("Import a C3 preset with a packaged canvas pattern."));
    }
    pct(ui, tl!("Scale"), &mut m.scale, 10.0);
    m.scale = m.scale.max(0.01);
    pct(ui, tl!("Strength"), &mut m.strength, 1.0);
    let modes: Vec<_> = [
        paint::AttributeMode::Normal,
        paint::AttributeMode::Multiply,
        paint::AttributeMode::Overlay,
        paint::AttributeMode::WatercolorBurn,
        paint::AttributeMode::LinearBurn,
    ]
    .into_iter()
    .map(|m| (m, m.label()))
    .collect();
    widgets::dropdown(ui, "canvas-material-mode", tl!("Mode:"), &mut m.blend_mode, &modes, 160.0);
    let mut curve = canvas_edit_curve(&m.curve);
    if effect_curve_graph(ui, "canvas-color-curve", &mut curve, false) {
        m.set_curve(curve.points.to_vec());
    }
}

fn canvas_edit_curve(points: &[[f32; 2]]) -> paint::pigment_material::SignedCurve {
    paint::pigment_material::SignedCurve::from_points(points)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::accesskit::Role;
    use egui_kittest::{
        Harness,
        kittest::{NodeT, Queryable},
    };

    fn minimum_brush() -> BrushSettings {
        let mut b = BrushSettings { size: 137.0, ..Default::default() };
        b.shape_dynamics.size.minimum = 0.2;
        b.shape_dynamics.roundness.minimum = 0.35;
        b.transfer.opacity.minimum = 0.4;
        b.transfer.flow.minimum = 0.55;
        b.transfer.wetness.minimum = 0.6;
        b.transfer.mix.minimum = 0.75;
        b
    }

    fn section_harness(section: usize, b: BrushSettings) -> Harness<'static, BrushSettings> {
        let mut ready = false;
        let mut h = Harness::builder().with_size(vec2(340.0, 3600.0)).build_ui_state(
            move |ui, b: &mut BrushSettings| {
                if !ready {
                    crate::PhotocraftApp::setup_context(ui.ctx(), theme::ThemeKind::ProMedium);
                    ready = true;
                    return;
                }
                section_body(ui, b, section, &[]);
            },
            b,
        );
        h.run_steps(3);
        h
    }

    #[test]
    fn picking_a_different_control_clears_the_hidden_pressure_shortcut() {
        let mut old = BrushSettings::default();
        old.pressure_size = true;
        old.pressure_opacity = true;
        old.pressure_flow = true;
        old.shape_dynamics.size.control = Control::PenPressure;
        old.transfer.opacity.control = Control::PenPressure;
        old.transfer.flow.control = Control::PenPressure;

        let mut off = old.clone();
        off.shape_dynamics.size.control = Control::Off;
        sync_pressure_shortcuts(&mut off, &old);
        assert!(!off.pressure_size, "Size Control Off clears the legacy switch");
        assert!(off.pressure_opacity && off.pressure_flow, "untouched Transfer controls keep theirs");

        let mut transfer_off = old.clone();
        transfer_off.transfer.opacity.control = Control::Off;
        transfer_off.transfer.flow.control = Control::Off;
        sync_pressure_shortcuts(&mut transfer_off, &old);
        assert!(!transfer_off.pressure_opacity && !transfer_off.pressure_flow);
        assert!(transfer_off.pressure_size, "the untouched Size control keeps its switch");
    }

    #[test]
    fn fresh_effect_curves_start_flat_at_the_bottom() {
        let mix = default_effect_curve(true);
        assert!(mix.enabled && mix.points.iter().all(|p| p[1] == 0.0), "{:?}", mix.points);
        let blur = default_effect_curve(false);
        assert!(!blur.enabled && blur.points.iter().all(|p| p[1] == 0.0), "{:?}", blur.points);
        let pigment = paint::pigment_material::SignedCurve::default();
        assert!(pigment.points.iter().all(|p| p[1] == 0.0), "{:?}", pigment.points);
    }

    #[test]
    fn motion_page_keeps_pulled_string_independent_of_anchor_enable() {
        let mut h = section_harness(2, BrushSettings::default());
        assert!(!h.state().motion.enabled);
        // C3's Motion page: guide selector, anchor delay/smooth, stroke smoothing, tilt delay. The
        // old anchor X/Y spin boxes and the blank smoothing row are gone; the pulled string block
        // has no independent "Smoothing" / "Stroke Catch-up" checkboxes.
        for label in ["Anchor Delay", "Anchor Smooth", "Stroke Smoothing", "Tilt Delay"] {
            assert!(h.query_all_by_label(label).next().is_some(), "{label} is on the Motion page");
        }
        // The guide selector's row label and its own accessible name are both "Guide".
        assert!(h.query_all_by_label("Guide").next().is_some(), "Guide is on the Motion page");
        for label in ["Smoothing", "Stroke Catch-up", "Anchor X", "Anchor Y"] {
            assert!(h.query_by_label(label).is_none(), "{label} was removed");
        }
        h.get_by_label("Pulled String Mode").click();
        h.run_steps(2);
        let b = h.state();
        assert!(b.smoothing.enabled && b.smoothing.pulled_string && b.smoothing.amount > 0.0);
        assert!(!b.motion.enabled, "rope does not enable unrelated anchor motion");
        h.get_by_label("Pulled String Mode").click();
        h.run_steps(2);
        assert!(!h.state().smoothing.enabled && !h.state().smoothing.pulled_string);
    }

    #[test]
    fn compact_numeric_columns_align_and_reserve_missing_jitter() {
        let mut ready = false;
        let mut h = Harness::builder().with_size(vec2(400.0, 400.0)).build_ui_state(
            move |ui, values: &mut [f32; 8]| {
                if !ready {
                    crate::PhotocraftApp::setup_context(ui.ctx(), theme::ThemeKind::ProMedium);
                    ready = true;
                    return;
                }
                let [a, b, c, d, e, f, g, h] = values;
                numeric_row(ui, "Full", Some(a), b, Some(c), 0.0..=100.0, "%");
                numeric_row(ui, "No jitter", Some(d), e, None, 0.0..=100.0, "%");
                numeric_row(ui, "Following", Some(f), g, Some(h), 0.0..=100.0, "%");
            },
            [11.0, 22.0, 33.0, 44.0, 55.0, 66.0, 77.0, 88.0],
        );
        h.run_steps(3);
        let rect = |value| h.query_all_by_role(Role::SpinButton).find(|n| n.accesskit_node().numeric_value() == Some(value)).expect("numeric field").rect();
        for column in [[11.0, 44.0, 66.0], [22.0, 55.0, 77.0]] {
            let first = rect(column[0]);
            for value in &column[1..] {
                let other = rect(*value);
                assert!((first.left() - other.left()).abs() < 0.1, "same column start: {first:?} vs {other:?}");
                assert!((first.width() - other.width()).abs() < 0.1, "same column width");
            }
        }
        assert!((rect(33.0).left() - rect(88.0).left()).abs() < 0.1);
        assert!((rect(11.0).width() - rect(33.0).width()).abs() < 0.1);
        assert!(rect(11.0).right() < rect(22.0).left());
        assert!(rect(22.0).right() < rect(33.0).left());
        let middle = rect(44.0);
        assert_eq!(
            h.query_all_by_role(Role::SpinButton)
                .filter(|n| {
                    let r = n.rect();
                    r.center().y >= middle.top() && r.center().y <= middle.bottom()
                })
                .count(),
            2,
            "missing jitter leaves an empty third column"
        );
        assert_eq!(h.query_all_by_role(Role::Slider).count(), 0, "compact rows have no large sliders");
        assert_eq!(h.state(), &[11.0, 22.0, 33.0, 44.0, 55.0, 66.0, 77.0, 88.0]);
    }

    #[test]
    fn rendering_brush_sections_preserves_saved_settings_in_every_theme() {
        for kind in theme::ThemeKind::ALL {
            for section in 0..8 {
                let mut brush = minimum_brush();
                brush.color_dynamics.hue_jitter = 0.37;
                let mut h = section_harness(section, brush.clone());
                crate::PhotocraftApp::setup_context(&h.ctx, kind);
                h.run_steps(3);
                assert_eq!(h.state(), &brush, "{kind:?}, section {section}: rendering preserves settings");
            }
        }
    }

    #[test]
    fn secondary_tip_panel_exposes_independent_opacity_and_flow() {
        let mut brush = BrushSettings::default();
        brush.dual_brush.enabled = true;
        brush.dual_brush.opacity = 0.63;
        brush.dual_brush.flow = 0.28;
        let secondary = secondary_defaults(&brush);
        let h = section_harness(1, secondary);
        assert!(h.get_by_label("Opacity").rect().is_positive());
        assert!(h.get_by_label("Flow").rect().is_positive());
        assert_eq!(h.state().opacity, 0.63);
        assert_eq!(h.state().flow, 0.28);
    }

    fn set_controls(b: &mut BrushSettings, control: Control) {
        for d in [
            &mut b.shape_dynamics.size,
            &mut b.shape_dynamics.roundness,
            &mut b.transfer.opacity,
            &mut b.transfer.flow,
            &mut b.transfer.wetness,
            &mut b.transfer.mix,
        ] {
            d.control = control;
        }
    }

    #[test]
    fn minimum_fields_follow_their_control_or_jitter_and_flow_stays_enabled() {
        let mut h = section_harness(1, minimum_brush());
        for (control, _) in CONTROLS {
            set_controls(h.state_mut(), control);
            h.run_steps(2);
            for value in [20.0, 35.0, 40.0, 55.0] {
                let field = h.query_all_by_role(Role::SpinButton).find(|n| n.accesskit_node().numeric_value() == Some(value)).expect("minimum input");
                assert_eq!(field.accesskit_node().is_disabled(), control == Control::Off && value != 55.0, "minimum {value}, {control:?}");
            }
        }
        set_controls(h.state_mut(), Control::Off);
        h.state_mut().shape_dynamics.size.jitter = 0.17;
        h.run_steps(2);
        for (value, disabled) in [(20.0, false), (35.0, true), (40.0, true), (55.0, false)] {
            let field = h.query_all_by_role(Role::SpinButton).find(|n| n.accesskit_node().numeric_value() == Some(value)).expect("minimum input");
            assert_eq!(field.accesskit_node().is_disabled(), disabled, "each minimum follows its own dynamic");
        }
    }

    fn drag(h: &mut Harness<'static, BrushSettings>, from: egui::Pos2, to: egui::Pos2) {
        h.event(egui::Event::PointerMoved(from));
        h.run_steps(1);
        h.event(egui::Event::PointerButton { pos: from, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        h.run_steps(1);
        h.event(egui::Event::PointerMoved(to));
        h.run_steps(1);
        h.event(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
        h.run_steps(2);
    }

    #[test]
    fn disabled_minimum_ignores_input_and_keeps_its_value_for_reactivation() {
        let mut h = section_harness(1, minimum_brush());
        let before = h.state().clone();
        let field = h.query_all_by_role(Role::SpinButton).find(|n| n.accesskit_node().numeric_value() == Some(20.0)).unwrap();
        let center = field.rect().center();
        field.click();
        h.key_press(egui::Key::ArrowUp);
        h.event(egui::Event::Text("99".into()));
        h.key_press(egui::Key::Enter);
        drag(&mut h, center, center + vec2(60.0, 0.0));
        assert_eq!(h.state(), &before, "disabled interactions never rewrite brush settings");

        h.state_mut().shape_dynamics.size.control = Control::PenPressure;
        h.run_steps(2);
        let field = h.query_all_by_role(Role::SpinButton).find(|n| n.accesskit_node().numeric_value() == Some(20.0)).unwrap();
        assert!(!field.accesskit_node().is_disabled());
        field.click();
        h.key_press(egui::Key::ArrowUp);
        h.run_steps(2);
        assert_eq!(h.state().shape_dynamics.size.minimum, 0.21, "active minimum is editable");
        let minimum = h.state().shape_dynamics.size.minimum;
        h.state_mut().shape_dynamics.size.control = Control::Off;
        h.run_steps(2);
        assert_eq!(h.state().shape_dynamics.size.minimum, minimum, "Off keeps the saved minimum");
    }

    #[test]
    fn anchor_pad_maps_coordinates_and_clamps_to_circle() {
        assert_eq!(anchor_pad_point(vec2(0.0, 0.0), 20.0), egui::Vec2::ZERO);
        assert_eq!(anchor_pad_point(vec2(10.0, -5.0), 20.0), vec2(0.5, -0.25));
        assert_eq!(anchor_pad_point(vec2(-100.0, 0.0), 20.0), vec2(-1.0, 0.0));
        let diagonal = anchor_pad_point(vec2(100.0, 100.0), 20.0);
        assert!((diagonal.length() - 1.0).abs() < 1e-6);
        assert!((diagonal.x - diagonal.y).abs() < 1e-6);
    }

    #[test]
    fn ellipse_widget_drags_angle_and_roundness() {
        // Pointing straight up is 90° (counter-clockwise from +x; screen y is down).
        assert_eq!(ellipse_drag(EllipseGrab::Angle, vec2(0.0, -20.0), 0.0, 1.0), (90.0, 1.0));
        assert_eq!(ellipse_drag(EllipseGrab::Angle, vec2(-20.0, 0.0), 0.0, 1.0).0.abs(), 180.0);
        // The centre itself doesn't change the angle.
        assert_eq!(ellipse_drag(EllipseGrab::Angle, vec2(0.2, 0.1), 30.0, 0.5), (30.0, 0.5));
        // At angle 0 the minor axis is vertical: half the radius up is 50 % roundness.
        let (_, r) = ellipse_drag(EllipseGrab::Roundness, vec2(0.0, -ELLIPSE_R / 2.0), 0.0, 1.0);
        assert!((r - 0.5).abs() < 1e-4);
        // Handles sit on the minor axis and are what a press there grabs.
        let [h, _] = roundness_handles(0.0, 0.5);
        assert!((h - vec2(0.0, -ELLIPSE_R / 2.0)).length() < 1e-4);
        assert_eq!(ellipse_grab(h, 0.0, 0.5), EllipseGrab::Roundness);
        assert_eq!(ellipse_grab(vec2(ELLIPSE_R, 0.0), 0.0, 0.5), EllipseGrab::Angle);
        // Rotated 90°: the minor axis is horizontal.
        let [h, _] = roundness_handles(90.0, 1.0);
        assert!((h.x.abs() - ELLIPSE_R).abs() < 1e-3 && h.y.abs() < 1e-3, "{h:?}");
        let (_, r) = ellipse_drag(EllipseGrab::Roundness, vec2(500.0, 0.0), 90.0, 0.2);
        assert_eq!(r, 1.0);
    }

    /// The tip curve's disc on screen: its centre and its radius (the biggest circle the section
    /// draws — the tip previews are images, the bezier curve is not a circle).
    fn tip_curve_disc(h: &Harness<'static, BrushSettings>) -> (egui::Pos2, f32) {
        fn biggest(shape: &egui::Shape) -> Option<(egui::Pos2, f32)> {
            match shape {
                egui::Shape::Circle(c) => Some((c.center, c.radius)),
                egui::Shape::Vec(shapes) => shapes.iter().filter_map(biggest).max_by(|a, b| a.1.total_cmp(&b.1)),
                _ => None,
            }
        }
        h.output()
            .shapes
            .iter()
            .filter_map(|shape| biggest(&shape.shape))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .expect("the tip curve")
    }

    /// [`section_harness`] with the harness's accessible-name check off: the tip's curve is measured
    /// here, and the same section's rendered names are covered above.
    fn tip_harness(b: BrushSettings) -> Harness<'static, BrushSettings> {
        let mut ready = false;
        let mut h = Harness::builder()
            .with_size(vec2(340.0, 1200.0))
            .with_accessibility_check(false)
            .build_ui_state(
                move |ui, b: &mut BrushSettings| {
                    if !ready {
                        crate::PhotocraftApp::setup_context(ui.ctx(), theme::ThemeKind::ProMedium);
                        ready = true;
                        return;
                    }
                    section_body(ui, b, 0, &[]);
                },
                b,
            );
        h.run_steps(3);
        h
    }

    /// The roundness dots as drawn: the section's four-point circles, at whatever size the curve is.
    fn tip_curve_handles(h: &Harness<'static, BrushSettings>) -> Vec<egui::Pos2> {
        fn collect(shape: &egui::Shape, out: &mut Vec<egui::Pos2>) {
            match shape {
                egui::Shape::Circle(c) if (c.radius - 4.0).abs() < 1e-3 => out.push(c.center),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for shape in &h.output().shapes {
            collect(&shape.shape, &mut out);
        }
        out
    }

    #[test]
    fn tip_curve_gets_sixty_percent_and_its_numbers_sit_at_its_right() {
        let b = BrushSettings { angle: -23.0, roundness: 0.473, c3_tip_math: false, ..Default::default() };
        let h = tip_harness(b.clone());
        let (centre, radius) = tip_curve_disc(&h);
        assert!(radius * 2.0 > 84.0, "the curve grew past the old 84 point dial: {}", radius * 2.0);
        assert!(radius * 2.0 >= (340.0 - 150.0) * 0.5, "the curve takes most of the controls column: {}", radius * 2.0);
        let field = |value: f64| {
            h.query_all_by_role(Role::SpinButton)
                .find(|n| n.accesskit_node().numeric_value() == Some(value))
                .unwrap_or_else(|| panic!("the {value} field"))
                .rect()
        };
        let roundness = field(47.0);
        let angle = field(-23.0);
        assert!(
            roundness.left() > centre.x + radius && angle.left() > centre.x + radius,
            "the numbers belong right of the curve: {roundness:?} {angle:?} beside {centre:?} r{radius}"
        );
        assert!((roundness.left() - angle.left()).abs() < 0.5, "the two numbers share one column");
        // Captions sit above their numbers instead of being cut beside them.
        let caption = |text: &str| {
            h.query_all(egui_kittest::kittest::by().label(text).include_labels())
                .find(|n| n.accesskit_node().role() == Role::Label)
                .unwrap_or_else(|| panic!("the {text} caption"))
                .rect()
        };
        let roundness_caption = caption(&tl!("Roundness"));
        let angle_caption = caption(&tl!("Angle"));
        assert!(roundness_caption.bottom() <= roundness.top() + 1.0 && angle_caption.bottom() <= angle.top() + 1.0, "captions sit above their numbers");
        assert!((roundness_caption.left() - angle_caption.left()).abs() < 0.5, "captions share the column's edge");
        assert_eq!(h.state(), &b, "layout does not round imported values");
    }

    #[test]
    fn tip_curve_pointer_drags_follow_the_drawn_size() {
        let mut b = BrushSettings { roundness: 0.5, c3_tip_math: false, ..Default::default() };
        let mut h = tip_harness(b.clone());
        let (c, ring) = tip_curve_disc(&h);
        // The dial's maths works in the 84 point widget's units; on screen the ellipse is drawn at
        // `inner` (the disc carries a 6 point ring), so a unit is `scale` screen points.
        let inner = ring - 6.0;
        let scale = inner / ELLIPSE_R;
        drag(&mut h, c + vec2(35.0, 0.0) * scale, c + vec2(0.0, -35.0) * scale);
        b.angle = 90.0;
        assert_eq!(h.state(), &b, "the arrow changes only the angle");
        // The dots are drawn where the widget's own grab maths looks for them, at the bigger size:
        // pressing one still grabs the roundness rather than the angle.
        let dots = tip_curve_handles(&h);
        for handle in roundness_handles(b.angle, b.roundness) {
            let want = c + handle * scale;
            let drawn = *dots.iter().min_by(|a, b| (*a).distance(want).total_cmp(&(*b).distance(want))).unwrap_or(&want);
            assert!((drawn - want).length() <= 1.5, "a dot is drawn at {drawn:?}, its grab sits at {want:?}");
            assert_eq!(ellipse_grab((drawn - c) / scale, b.angle, b.roundness), EllipseGrab::Roundness, "a press at the drawn dot grabs the roundness");
        }
        assert_eq!(h.state().angle, 90.0, "the dots leave the angle");
    }
}
