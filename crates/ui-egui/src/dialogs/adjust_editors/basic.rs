use super::hue_saturation::RANGE_LABELS;
use super::{
    Color32, Edit, EditorCx, HUE_RANGES, PHOTO_FILTERS, RichText, Sense, Stroke, StrokeKind, Tokens, Value, adjust_params, color_field_picker_edit,
    color_field_row, flag, json, num, nums, pos2, rgb_of, round, tone, vec2, widgets,
};

/// Labelled value rows over top-level keys: (key, label, min, max, default, unit, decimals).
/// A row of [`sliders`]: params key, label, range, default, unit, and its decimal places (None:
/// two for a range of 10 or less, else whole numbers).
type SliderRow<'a> = (&'a str, &'a str, f32, f32, f32, &'a str, Option<u32>);

/// The value a [`sliders`] row stores for `x`: rounded to `decimals` places, or by its range.
pub(crate) fn row_value(x: f32, min: f32, max: f32, decimals: Option<u32>) -> f32 {
    match decimals {
        Some(d) => {
            let scale = 10f32.powi(d.min(6) as i32);
            (x * scale).round() / scale
        }
        None if max - min <= 10.0 => round(x, 0.01),
        None => x.round(),
    }
}

pub(super) fn sliders(ui: &mut egui::Ui, v: &mut Value, rows: &[SliderRow]) -> Edit {
    widgets::row_stack(ui, |ui| {
        let mut e = Edit::default();
        for &(key, text, min, max, default, unit, decimals) in rows {
            let mut x = num(v, key, default).clamp(min, max);
            let r = widgets::value_row_prec(ui, text, &mut x, min..=max, unit, decimals);
            if r.changed() {
                v[key] = json!(row_value(x, min, max, decimals));
            }
            e.add(Edit::of(&r));
        }
        e
    })
}

/// A 24 pt row with a radio button on the left and a right-aligned `width`-wide control, followed
/// by `theme::ROW_GAP` (Photo Filter's Filter and Color rows). Returns whether the radio was
/// clicked and the control's result.
fn radio_row<R>(ui: &mut egui::Ui, active: bool, label: &str, width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> (bool, R) {
    let mut clicked = false;
    let mut out = None;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), widgets::VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        if ui.radio(active, tl!(label)).clicked() {
            clicked = true;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            out = Some(
                ui.allocate_ui_with_layout(vec2(width, widgets::VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| add(ui)).inner,
            );
        });
    });
    ui.add_space(crate::theme::ROW_GAP);
    (clicked, out.expect("radio_row lays out its control"))
}

fn dim_label(ui: &mut egui::Ui, text: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(RichText::new(text).color(t.text_dim).size(12.0));
}

// ---------------------------------------------------------------------------------------------
// Brightness/Contrast

pub(super) fn brightness_contrast(ui: &mut egui::Ui, v: &mut Value) -> Edit {
    let legacy = flag(v, "legacy", false);
    let lo = if legacy { -100.0 } else { -50.0 };
    let mut e = sliders(ui, v, &[("brightness", tl!("Brightness"), -150.0, 150.0, 0.0, "", None), ("contrast", tl!("Contrast"), lo, 100.0, 0.0, "", None)]);
    let mut l = legacy;
    if widgets::checkbox(ui, &mut l, tl!("Use Legacy")).changed() {
        v["legacy"] = json!(l);
        if !l {
            v["contrast"] = json!(num(v, "contrast", 0.0).max(-50.0));
        }
        e.add(Edit::discrete(true));
    }
    e
}

// ---------------------------------------------------------------------------------------------
// Threshold

pub(super) fn threshold(ui: &mut egui::Ui, v: &mut Value, cx: &EditorCx) -> Edit {
    let t = Tokens::get(ui.ctx());
    let w = ui.available_width().min((ui.clip_rect().right() - ui.cursor().left()).max(0.0));
    let (hr, _) = ui.allocate_exact_size(vec2(w, 90.0), Sense::hover());
    let p = ui.painter_at(hr.expand(1.0));
    p.rect_filled(hr, 0.0, t.field);
    if let Some(h) = &cx.hist {
        tone::draw_histogram(&p, hr, &h[0], Color32::from_gray(if t.pro { 150 } else { 110 }));
    }
    let level = num(v, "level", 128.0);
    let x = hr.left() + level / 255.0 * hr.width();
    p.line_segment([pos2(x, hr.top()), pos2(x, hr.bottom())], Stroke::new(1.0, t.accent));
    p.rect_stroke(hr, 0.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);
    ui.add_space(4.0);
    sliders(ui, v, &[("level", tl!("Threshold Level"), 1.0, 255.0, 128.0, "", None)])
}

// ---------------------------------------------------------------------------------------------
// Color Balance

/// Where the Color Balance editor rooted at `mem` keeps its Tone choice.
fn color_balance_tone_id(mem: egui::Id) -> egui::Id {
    mem.with("cb-tone")
}

/// Photoshop's Color Balance reset to defaults (Alt+Cancel in the dialog; the Properties panel's
/// Reset once the layer is as the panel found it): every tone back to 0 and the Tone choice back
/// to Midtones; Preserve Luminosity stays as it is.
pub fn reset_color_balance(ctx: &egui::Context, mem: egui::Id, v: &mut Value) {
    for key in ["shadows", "midtones", "highlights"] {
        v[key] = json!([0.0, 0.0, 0.0]);
    }
    ctx.data_mut(|d| d.insert_temp(color_balance_tone_id(mem), 1usize));
}

/// Kind-specific editor memory after Alt+Reset (or Properties Reset to defaults). Color Balance
/// shows Midtones; other kinds have no dialog-local temp to clear yet.
pub fn reset_adjustment_editor(ctx: &egui::Context, kind: &str, mem: egui::Id, v: &mut Value) {
    if kind == "colorBalance" {
        reset_color_balance(ctx, mem, v);
    }
}

pub(super) fn color_balance(ui: &mut egui::Ui, v: &mut Value, cx: &EditorCx) -> Edit {
    let tone_id = color_balance_tone_id(cx.mem);
    let mut tone_ix: usize = ui.data(|d| d.get_temp(tone_id)).unwrap_or(1);
    ui.horizontal(|ui| {
        dim_label(ui, tl!("Tone:"));
        for (i, l) in [tl!("Shadows"), tl!("Midtones"), tl!("Highlights")].iter().enumerate() {
            if ui.radio(tone_ix == i, *l).clicked() {
                tone_ix = i;
            }
        }
    });
    ui.add_space(4.0);
    ui.data_mut(|d| d.insert_temp(tone_id, tone_ix));
    let key = ["shadows", "midtones", "highlights"][tone_ix.min(2)];
    let mut vals = nums(v, key, [0.0; 3]);
    let mut e = Edit::default();
    let rows = [tl!("Cyan  ·  Red"), tl!("Magenta  ·  Green"), tl!("Yellow  ·  Blue")];
    let mut changed = false;
    for (i, text) in rows.iter().enumerate() {
        let r = widgets::value_row(ui, text, &mut vals[i], -100.0..=100.0, "");
        changed |= r.changed();
        e.add(Edit::of(&r));
    }
    if changed {
        v[key] = json!(vals.map(f32::round));
    }
    let mut pl = flag(v, "preserveLuminosity", true);
    if widgets::checkbox(ui, &mut pl, tl!("Preserve Luminosity")).changed() {
        v["preserveLuminosity"] = json!(pl);
        e.add(Edit::discrete(true));
    }
    e
}

// ---------------------------------------------------------------------------------------------
// Black & White

pub(super) fn black_white(ui: &mut egui::Ui, v: &mut Value, cx: &EditorCx) -> Edit {
    let mut e = Edit::default();
    for (i, key) in HUE_RANGES.iter().enumerate() {
        let mut x = num(v, key, adjust_params::BW_DEFAULTS[i]).clamp(-200.0, 300.0);
        let r = widgets::value_row(ui, RANGE_LABELS[i], &mut x, -200.0..=300.0, "%");
        if r.changed() {
            v[*key] = json!(x.round());
        }
        e.add(Edit::of(&r));
    }
    ui.add_space(2.0);
    let mut on = flag(v, "tint", false);
    if widgets::checkbox(ui, &mut on, tl!("Tint")).changed() {
        v["tint"] = json!(on);
        e.add(Edit::discrete(true));
    }
    ui.add_space(4.0);
    let mut c = rgb_of(v, "tintColor", [0.882, 0.827, 0.702]);
    let edit = ui.add_enabled_ui(on, |ui| color_field_row(ui, "Tint", &mut c, "Tint Color")).inner;
    if edit.changed {
        v["tintColor"] = json!(adjust_params::hex(c));
    }
    e.add(edit);
    if widgets::secondary_button(ui, tl!("Default"), ui.available_width()).clicked() {
        for (i, key) in HUE_RANGES.iter().enumerate() {
            v[*key] = json!(adjust_params::BW_DEFAULTS[i]);
        }
        e.add(Edit::discrete(true));
    }
    let _ = cx;
    e
}

// ---------------------------------------------------------------------------------------------
// Photo Filter

/// The editor memory key of Photo Filter's Filter / Color choice (unset: Color for a colour that
/// is no preset).
pub(crate) const PHOTO_FILTER_MODE: &str = "pf-mode";

pub(super) fn photo_filter(ui: &mut egui::Ui, v: &mut Value, cx: &EditorCx) -> Edit {
    let mut e = Edit::default();
    let mut c = rgb_of(v, "color", [236.0 / 255.0, 138.0 / 255.0, 0.0]);
    let hex = adjust_params::hex(c);
    let preset = PHOTO_FILTERS.iter().find(|f| adjust_params::hex(f.2.map(|x| f32::from(x) / 255.0)) == hex).map(|f| f.0);
    let mode_id = cx.mem.with(PHOTO_FILTER_MODE);
    let mut use_color: bool = ui.data(|d| d.get_temp(mode_id)).unwrap_or(preset.is_none());
    let mut sel = preset.unwrap_or("custom").to_string();
    let mut opts: Vec<(String, &str)> = PHOTO_FILTERS.iter().map(|f| (f.0.to_string(), f.1)).collect();
    if preset.is_none() {
        opts.insert(0, ("custom".into(), "Custom"));
    }
    let filter_id = format!("{mode_id:?}-filter");
    let filter_enabled = !use_color;
    let (filter_clicked, changed) = radio_row(ui, !use_color, tl!("Filter:"), widgets::FIELD_ROW_CONTROL_W, |ui| {
        ui.add_enabled_ui(filter_enabled, |ui| widgets::dropdown(ui, &filter_id, tl!("Filter:"), &mut sel, &opts, widgets::FIELD_ROW_CONTROL_W)).inner
    });
    if filter_clicked {
        use_color = false;
    }
    if changed && let Some(f) = PHOTO_FILTERS.iter().find(|f| f.0 == sel) {
        c = f.2.map(|x| f32::from(x) / 255.0);
        v["color"] = json!(adjust_params::hex(c));
        e.add(Edit::discrete(true));
    }
    let mut srgb = [c[0], c[1], c[2]].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
    let color_enabled = use_color;
    let title = crate::color_picker_ui::title_for(tl!("Photo Filter"));
    let (color_clicked, r) = radio_row(ui, use_color, tl!("Color:"), widgets::FIELD_ROW_CONTROL_W, |ui| {
        ui.add_enabled_ui(color_enabled, |ui| {
            crate::widgets::color_edit_button_srgb_sized(ui, &mut srgb, &title, vec2(widgets::FIELD_ROW_CONTROL_W, widgets::VALUE_FIELD_H))
        })
        .inner
    });
    if color_clicked {
        use_color = true;
    }
    if r.changed() {
        c = srgb.map(|x| f32::from(x) / 255.0);
        v["color"] = json!(adjust_params::hex(c));
    }
    e.add(color_field_picker_edit(ui, &r));
    ui.data_mut(|d| d.insert_temp(mode_id, use_color));
    e.add(sliders(ui, v, &[("density", tl!("Density"), 0.0, 100.0, 25.0, "%", None)]));
    let mut pl = flag(v, "preserveLuminosity", true);
    if widgets::checkbox(ui, &mut pl, tl!("Preserve Luminosity")).changed() {
        v["preserveLuminosity"] = json!(pl);
        e.add(Edit::discrete(true));
    }
    e
}

// ---------------------------------------------------------------------------------------------
// Channel Mixer

pub(super) fn channel_mixer(ui: &mut egui::Ui, v: &mut Value, cx: &EditorCx) -> Edit {
    let t = Tokens::get(ui.ctx());
    let mono = flag(v, "monochrome", false);
    let out_id = cx.mem.with("cm-out");
    let mut out: usize = ui.data(|d| d.get_temp(out_id)).unwrap_or(0);
    let outs: &[(usize, &str)] = if mono { &[(0, tl!("Gray"))] } else { &[(0, tl!("Red")), (1, tl!("Green")), (2, tl!("Blue"))] };
    if out >= outs.len() {
        out = 0;
    }
    let out_key = format!("{out_id:?}");
    widgets::field_row(ui, "Output Channel:", widgets::FIELD_ROW_CONTROL_W, |ui| {
        widgets::dropdown(ui, &out_key, tl!("Output Channel:"), &mut out, outs, widgets::FIELD_ROW_CONTROL_W);
    });
    ui.data_mut(|d| d.insert_temp(out_id, out));
    let key = if mono { "gray" } else { ["red", "green", "blue"][out] };
    let identity: [f32; 4] = if mono { [40.0, 40.0, 20.0, 0.0] } else { std::array::from_fn(|i| if i == out { 100.0 } else { 0.0 }) };
    let mut row = nums(v, key, if mono { nums(v, "red", identity) } else { identity });
    let mut e = Edit::default();
    let mut changed = false;
    for (i, text) in [tl!("Red"), tl!("Green"), tl!("Blue")].iter().enumerate() {
        let r = widgets::value_row(ui, text, &mut row[i], -200.0..=200.0, "%");
        changed |= r.changed();
        e.add(Edit::of(&r));
    }
    let total = row[0] + row[1] + row[2];
    let warn = total > 100.0;
    ui.allocate_ui_with_layout(vec2(ui.available_width(), widgets::VALUE_FIELD_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        dim_label(ui, tl!("Total:"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(format!("{total:+.0}%")).font(crate::theme::mono(12.0)).color(if warn { t.warning } else { t.text }));
        });
    });
    ui.add_space(crate::theme::ROW_GAP);
    let r = widgets::value_row(ui, tl!("Constant"), &mut row[3], -200.0..=200.0, "%");
    changed |= r.changed();
    e.add(Edit::of(&r));
    if changed {
        v[key] = json!(row.map(f32::round));
    }
    let mut m = mono;
    if widgets::checkbox(ui, &mut m, tl!("Monochrome")).changed() {
        v["monochrome"] = json!(m);
        if m {
            v["gray"] = json!([40.0, 40.0, 20.0, 0.0]);
        } else if let Some(o) = v.as_object_mut() {
            o.remove("gray");
        }
        e.add(Edit::discrete(true));
    }
    e
}