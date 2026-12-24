use super::brush_controls::{mixer_combination_dropdown, paint_mode_dropdown, tool_mode_dropdown};
use super::properties::{select_and_mask_button, selection_mode_buttons};
use super::{BlendMode, Color32, PhotocraftApp, RichText, Sense, Tokens, Tool, Value, icons, json, starts_blend_group, widgets};
use photocraft_paint::BrushSettings;

// Custom controls also need to bring keyboard focus into a scroll viewport.
pub(super) fn reveal_focused_control(ui: &egui::Ui) {
    // read_response reprocesses pointer events. Reading a popup's newly focused field
    // during its opening click can undo the focus that the popup just requested.
    if ui.input(|input| input.pointer.any_pressed() || input.pointer.any_released()) {
        return;
    }
    let focused = ui.memory(|memory| memory.focused());
    let key = ui.scope_id().with("scroll-focused-control");
    let changed = ui.data_mut(|data| {
        let previous = data.get_temp::<Option<egui::Id>>(key).flatten();
        data.insert_temp(key, focused);
        previous != focused
    });
    if changed
        && let Some(response) = focused.and_then(|id| ui.ctx().read_response(id))
        && response.layer_id == ui.layer_id()
        && ui.min_rect().contains_rect(response.rect)
    {
        ui.scroll_to_rect(response.rect, Some(egui::Align::Center));
    }
}

// ----------------------------------------------------------------------------- options bar

/// Options bar height: Preferences ▸ Workspace ▸ Enable Narrow Options Bar trims it, as in
/// Photoshop, leaving the document more room.
pub(super) fn options_bar_height(pro: bool, narrow: bool) -> f32 {
    match (pro, narrow) {
        (true, false) => 36.0,
        (true, true) => 30.0,
        (false, false) => 42.0,
        (false, true) => 34.0,
    }
}

/// Quick brush-size presets under the options bar of the Brush, Eraser and Smudge.
pub(super) const QUICK_BRUSH_SIZES: [f32; 19] = [
    1.0, 2.0, 3.0, 5.0, 7.0, 10.0, 15.0, 20.0, 25.0, 30.0, 40.0, 50.0, 70.0, 100.0, 150.0, 200.0, 300.0, 500.0, 800.0,
];
/// Height the options bar adds while the quick-size row is shown.
pub(super) const QUICK_SIZE_ROW_H: f32 = 26.0;
const QUICK_SIZE_BUTTON_H: f32 = 24.0;
const QUICK_SIZE_PAD_X: f32 = 6.0;
const QUICK_SIZE_GAP: f32 = 4.0;
const QUICK_SIZE_FONT: f32 = 12.0;

/// The tools whose options bar carries the quick-size row.
pub(super) fn has_quick_sizes(tool: Tool) -> bool {
    matches!(tool, Tool::Brush | Tool::Eraser | Tool::Smudge)
}

/// Whether the quick-size row is shown now: one of those tools, with the bar showing its own
/// options rather than the transform, symmetry-transform or distort controls that replace them.
pub(crate) fn quick_sizes_shown(app: &PhotocraftApp) -> bool {
    let distort = app.distort.puppet.is_some() || app.distort.perspective.is_some() || app.distort.vanishing.is_some();
    quick_sizes_shown_for(app.ui.tool, app.ui.transform.is_some(), app.ui.symmetry_transform.is_some(), distort)
}

pub(super) fn quick_sizes_shown_for(tool: Tool, transform: bool, symmetry_transform: bool, distort: bool) -> bool {
    has_quick_sizes(tool) && !transform && !symmetry_transform && !distort
}

/// Options bar height for a tool alone (no transform/distort override), for tests and callers
/// without an app.
pub(super) fn options_bar_height_for(tool: Tool, pro: bool, narrow: bool) -> f32 {
    options_bar_height(pro, narrow) + if has_quick_sizes(tool) { QUICK_SIZE_ROW_H } else { 0.0 }
}

/// The tools the options bar stands side by side: the whole toolbar slot the active tool belongs
/// to, in the toolbar's own order (hidden tools left out), or the tool alone when it sits in none.
fn tool_group(app: &PhotocraftApp) -> Vec<Tool> {
    let mut sections = super::toolbar::visible_sections(&app.session.prefs().toolbar.hidden).into_iter().flatten();
    let tool = app.ui.tool;
    sections.find(|(_, tools)| tools.contains(&tool)).map(|(_, tools)| tools).unwrap_or_else(|| vec![tool])
}

pub fn options_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    bar(app, ui, "options_bar");
}

/// The same bar in a window of its own: its layout state is keyed apart from the main window's.
pub fn floating(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    bar(app, ui, "options-bar-float");
}

/// The bar's current height, for the window that floats it.
pub(crate) fn height_for(app: &PhotocraftApp, pro: bool, narrow: bool) -> f32 {
    options_bar_height(pro, narrow) + if quick_sizes_shown(app) { QUICK_SIZE_ROW_H } else { 0.0 }
}

fn bar(app: &mut PhotocraftApp, ui: &mut egui::Ui, id: &'static str) {
    crate::vector_ui::track_arrow_default_selection(app, ui.ctx());
    crate::eraser_ui::alert_for_a_field_gone(app, ui.ctx());
    let t = Tokens::get(ui.ctx());
    let narrow = app.session.prefs().workspace.narrow_options_bar();
    let base = options_bar_height(t.pro, narrow);
    let show_quick = quick_sizes_shown(app);
    egui::Panel::top(id)
        .exact_size(height_for(app, t.pro, narrow))
        .frame(egui::Frame::NONE.fill(t.chrome).inner_margin(egui::Margin::symmetric(10, 0)))
        .show(ui, |ui| {
            ui.style_mut().spacing.scroll = egui::style::ScrollStyle { bar_width: 4.0, ..egui::style::ScrollStyle::floating() };
            egui::ScrollArea::horizontal().id_salt("tool-options").auto_shrink([false, false]).show(ui, |ui| {
                // Font ink can extend beyond its advance width at fractional positions.
                // Include its gutter in the container layout, including right-aligned actions.
                egui::Frame::NONE.inner_margin(egui::Margin { right: 2, ..Default::default() }).show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        // The options row keeps the bar's own height; the quick-size row (Brush,
                        // Eraser and Smudge only) takes the 26 pt below it.
                        let row_h = if show_quick { base } else { ui.available_height() };
                        let options_width = ui
                            .allocate_ui_with_layout(egui::vec2(ui.available_width(), row_h), crate::direction::row(), |ui| options_controls(app, ui, t))
                            .inner;
                        if show_quick {
                            quick_size_row(app, ui, t, options_width);
                        }
                    });
                    reveal_focused_control(ui);
                    // What the bar's row of controls actually takes, for the window that floats
                    // it: its card is exactly that wide on the next frame.
                    let used = ui.min_rect().width();
                    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new((id, "bar-content")), used));
                });
            });
        });
}

/// The quick-size row under the options bar: every preset number is a flat button; a click sets
/// the current tool's size directly, the same `tools.setBrush` path as the Size field. Centred
/// under the options row `row_width` wide, so docked bars keep the numbers beside the controls.
fn quick_size_row(app: &mut PhotocraftApp, ui: &mut egui::Ui, t: Tokens, row_width: f32) {
    let before = app.session.tools.brush.clone();
    // The Eraser's Block mode has a fixed size; its Size field is disabled the same way.
    let enabled = !crate::eraser_ui::block_mode(app, app.ui.tool);
    let current = before.size.round();
    let font = egui::FontId::proportional(QUICK_SIZE_FONT);
    let total: f32 = QUICK_BRUSH_SIZES
        .iter()
        .map(|&v| ui.painter().layout_no_wrap((v as i64).to_string(), font.clone(), t.text_faint).size().x + 2.0 * QUICK_SIZE_PAD_X)
        .sum::<f32>()
        + QUICK_SIZE_GAP * (QUICK_BRUSH_SIZES.len().saturating_sub(1) as f32);
    let pad = ((row_width - total) / 2.0).max(0.0);
    let mut picked: Option<f32> = None;
    ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), QUICK_SIZE_ROW_H), crate::direction::row(), |ui| {
        ui.spacing_mut().item_spacing.x = QUICK_SIZE_GAP;
        ui.add_space(pad);
        ui.add_enabled_ui(enabled, |ui| {
            for &v in &QUICK_BRUSH_SIZES {
                let selected = (current - v).abs() < f32::EPSILON;
                let response = quick_size_button(ui, &t, v, selected, ui.is_enabled());
                let response = response.on_hover_text(format!("{}: {} px", tl!("Size"), v as i64));
                if response.clicked() && enabled {
                    picked = Some(v);
                }
            }
        });
    });
    if let Some(v) = picked
        && (before.size - v).abs() > f32::EPSILON
    {
        let mut after = before.clone();
        after.size = v;
        crate::brush_panel::commit_gesture(app, ui.ctx(), &before, &after);
        // Keep the active tool slot in step within the same frame, as a Size-field edit does.
        crate::tool_slots::capture_live(app);
    }
}

/// A flat number in the quick-size row; only hover and the current size take a background.
fn quick_size_button(ui: &mut egui::Ui, t: &Tokens, value: f32, selected: bool, enabled: bool) -> egui::Response {
    let label = (value as i64).to_string();
    let font = egui::FontId::proportional(QUICK_SIZE_FONT);
    let idle = if enabled { t.text_faint } else { t.text_faint.gamma_multiply(0.45) };
    let galley = ui.painter().layout_no_wrap(label.clone(), font.clone(), idle);
    let size = egui::vec2(galley.size().x + 2.0 * QUICK_SIZE_PAD_X, QUICK_SIZE_BUTTON_H);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, &label));
    let corner = t.radius_sm.min(6.0);
    if selected && enabled {
        ui.painter().rect_filled(rect, corner, t.accent_soft);
        ui.painter().rect_stroke(rect, corner, egui::Stroke::new(1.0, t.accent_border), egui::StrokeKind::Inside);
    } else if enabled && response.hovered() {
        ui.painter().rect_filled(rect, corner, t.hover);
    }
    let color = if !enabled {
        idle
    } else if selected {
        t.accent_text
    } else if response.hovered() {
        t.text
    } else {
        t.text_faint
    };
    let galley = if color == idle { galley } else { ui.painter().layout_no_wrap(label, font, color) };
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    response
}

/// One options row: the tool group, then the active tool's controls. Returns the width the row
/// actually takes, so the quick-size row can centre under it.
fn options_controls(app: &mut PhotocraftApp, ui: &mut egui::Ui, t: Tokens) -> f32 {
    let row = crate::direction::horizontal_centered(ui, |ui| {
        // Every tool of the active tool's group stands in the bar, one button each:
        // Pencil sits beside Brush, Blur and Sharpen beside Liquify, and the whole
        // marquee family beside a marquee, so no second tool hides in a flyout.
        let group = tool_group(app);
        let icon = if t.pro { 24.0 } else { 26.0 };
        for (index, tool) in group.iter().enumerate() {
            let selected = *tool == app.ui.tool;
            let tip = match crate::tool_shortcuts::shortcut(app, *tool) {
                Some(sc) => format!("{}  ({})", tl!(tool.label()), crate::shortcuts::pretty(&sc)),
                None => tl!(tool.label()).to_string(),
            };
            if index > 0 {
                ui.add_space(1.0);
            }
            let button = icons::button(ui, icons::tool_icon(*tool), icon, selected, &tip);
            // Photoshop: right-click the tool icon for Reset Tool / Reset All Tools
            // (#2825). Only the active tool's button carries it.
            let mut reset = None;
            if selected {
                button.context_menu(|ui| {
                    if ui.button(tl!("Reset Tool")).clicked() {
                        reset = Some("tool.reset");
                        ui.close();
                    }
                    if ui.button(tl!("Reset All Tools")).clicked() {
                        reset = Some("tool.resetAll");
                        ui.close();
                    }
                });
            }
            if let Some(id) = reset
                && let Err(e) = crate::menus::invoke(app, ui.ctx(), id, json!({}))
            {
                app.ui.status = e;
            }
            if button.clicked() && !selected {
                crate::tool_memory::select(app, *tool);
                // Picking the Brush opens the Brushes panel, as the toolbar's own
                // brush button does.
                if *tool == Tool::Brush
                    && !app.ui.panels.brushes
                    && let Err(e) = crate::menus::invoke(app, ui.ctx(), "window.panel.brushes", json!({}))
                {
                    app.ui.status = e;
                }
            }
        }
        widgets::vline(ui, 22.0);
        if app.ui.transform.is_some() {
            crate::transform_tool::options_bar(app, ui);
            return;
        }
        if crate::symmetry_ui::options_bar(app, ui) || crate::distort_ui::options_bar(app, ui) {
            return;
        }
        let tool = app.ui.tool;
        // The options bar shows the active tool's brush: switch it in before drawing the
        // chip, so a tool change swaps the brush with it (Photoshop keeps one per tool).
        crate::paint_mouse::sync_tool_brush(app);
        // Brush edits here go through `tools.setBrush`, one journal entry per gesture (Rule 1).
        // Every tool that paints with the brush opens with the bar's one Size
        // control, the Brush's own field (owner, 2026-12-05): the old round
        // preset chip with its number under the tip is gone, and a brush preset
        // is picked by the canvas's right-click or the Brushes panel.
        if (tool.is_brushlike()
            && !matches!(tool, Tool::Brush | Tool::Pencil | Tool::MixerBrush | Tool::Eraser | Tool::Blur | Tool::Sharpen | Tool::Smudge))
            || tool == Tool::QuickSelection
        {
            let before = app.session.tools.brush.clone();
            let mut brush = before.clone();
            opt_label(ui, tl!("Size"));
            widgets::value_field_integer(ui, &mut brush.size, 1.0..=photocraft_engine::paint::MAX_BRUSH_SIZE, "px", 76.0);
            crate::brush_panel::commit_gesture(app, ui.ctx(), &before, &brush);
            widgets::vline(ui, 22.0);
        }
        if matches!(tool, Tool::CloneStamp | Tool::PatternStamp | Tool::HistoryBrush | Tool::Healing | Tool::ArtHistoryBrush) {
            let before = app.session.tools.brush.clone();
            let mut brush = before.clone();
            // Mode is the tool's own brush's, kept per tool like its size.
            if let Some(modes) = crate::blend_keys::tool_modes(tool) {
                opt_label(ui, tl!("Mode"));
                if let Some(Some(m)) =
                    tool_mode_dropdown(ui, "retouch-mode", &modes, Some(crate::blend_keys::brush_tool_mode(tool, brush.mode)))
                {
                    brush.mode = m;
                }
            }
            // Flow is hidden in this build (the owner's bars); Opacity stays.
            if matches!(tool, Tool::CloneStamp | Tool::HistoryBrush | Tool::ArtHistoryBrush) {
                let width = if t.pro { 62.0 } else { 66.0 };
                percent_field(ui, tl!("Opacity"), &mut brush.opacity, 1.0..=100.0, width);
            }
            crate::brush_panel::commit_gesture(app, ui.ctx(), &before, &brush);
            widgets::vline(ui, 22.0);
        }
        if crate::eraser_ui::options_bar(app, ui, tool)
            || crate::retouch_ui::options_bar(app, ui, tool)
            || retouch_brush_options(app, ui, tool)
            || crate::vector_ui::options_bar(app, ui, tool)
            || crate::analysis_ui::options_bar(app, ui, tool)
            || crate::slice_ui::options_bar(app, ui, tool)
            || crate::frame_tool::options_bar(app, ui, tool)
            || crate::artboard_tool::options_bar(app, ui, tool)
        {
            return;
        }
        let brush_before = app.session.tools.brush.clone();
        let mut brush = brush_before.clone();
        let b = &mut brush;
        tool_specific_options(app, ui, t, tool, b);
        // Painting symmetry is independent of visual theme. Keep the options-bar
        // action available for Brush, Pencil and Eraser in every palette (#2659).
        if matches!(tool, Tool::Brush | Tool::Pencil | Tool::Eraser) {
            crate::symmetry_ui::menu(app, ui);
        }
        // The Brush's two mode switches close the bar, after the symmetry menu
        // (the owner's layout): History Brush and Color Replacement.
        if tool == Tool::Brush {
            brush_mode_switches(app, ui);
            // Their options are appended past the switches: switching a mode on
            // adds controls to the right, it never moves what is already there.
            brush_mode_options(app, ui);
        }
        crate::brush_panel::commit_gesture(app, ui.ctx(), &brush_before, &brush);
    });
    row.response.rect.width()
}

/// The per-tool options of the bar: the brush, mixer, marquee, pencil and view controls.
/// Brush family options share the same per-tool settings model.
fn brush_specific_options(app: &mut PhotocraftApp, ui: &mut egui::Ui, t: Tokens, b: &mut BrushSettings) {
    match app.ui.tool {
        Tool::Brush | Tool::Eraser if t.pro => {
            // A Block-mode Eraser has a fixed size, opacity and flow (Photoshop, #2770).
            let block = crate::eraser_ui::block_mode(app, app.ui.tool);
            // The Brush's own tooltips (#11813); the Eraser keeps its texts.
            let brush = app.ui.tool == Tool::Brush;
            let tip = |r: egui::Response, text: &str| if brush { r.on_hover_text(text) } else { r };
            // The Brush Settings toggle now sits in the title bar (the owner's layout), not here.
            ui.add_enabled_ui(!block, |ui| {
                opt_label(ui, tl!("Size"));
                widgets::value_field_integer(ui, &mut b.size, 1.0..=photocraft_engine::paint::MAX_BRUSH_SIZE, "px", 76.0);
            });
            widgets::vline(ui, 22.0);
            // The Eraser has no blend mode: its Mode is Brush, Pencil or Block (#2662).
            if app.ui.tool == Tool::Eraser {
                crate::eraser_ui::mode_dropdown(ui, &mut app.ui.tool_options.eraser_mode);
            } else if app.ui.tool_options.brush_replace_mode {
                // The replacement's Mode takes this slot only while the switch is on; the
                // dropdown is the paint Mode's width so Opacity does not move.
                crate::retouch_ui::color_replacement_mode(&mut app.ui.tool_options, ui, 96.0);
            } else {
                opt_label(ui, tl!("Mode"));
                let held = app.held_erase;
                paint_mode_dropdown(ui, "brush-mode", b, &mut app.ui.tool_options.brush_clear, held);
                // The dropdown's button, by the id its combo box takes from "brush-mode".
                if let Some(mode) = ui.ctx().read_response(ui.make_persistent_id(egui::IdSalt::new("brush-mode"))) {
                    tip(mode, tl!("Painting Mode"));
                }
            }
            ui.add_enabled_ui(!block, |ui| {
                // A whole number from 1 to 100, as in Photoshop: 0 paints nothing (#11812). The
                // Eraser's says so when a typed value was past that (#11938).
                if brush {
                    tip(whole_percent_field(ui, tl!("Opacity"), &mut b.opacity, 1.0..=100.0, 62.0), tl!("Set opacity for stroke"));
                    blend_field(ui, b, 62.0);
                } else if eraser_percent(ui, tl!("Opacity"), &mut b.opacity) {
                    range_alert(&mut app.ui, ONE_TO_100);
                }
            });
            // The airbrush toggle stays; Flow and Smoothing are hidden in this build (the owner's
            // trimmed bars), and so are the pressure switches.
            ui.add_enabled_ui(!block && !crate::eraser_ui::pencil_mode(app, app.ui.tool), |ui| {
                let airbrush = icons::button(ui, "sparkles", 24.0, b.build_up, tl!("Enable airbrush-style build-up effects"));
                if crate::brush_picker::named(airbrush, "Enable airbrush-style build-up effects").clicked() {
                    b.build_up = !b.build_up;
                }
            });
        }
        // Pencil: Photoshop's options (no hardness or flow: the pencil is always hard).
        Tool::Pencil => {
            // Size is the bar's field in both themes, as the Brush's; the old chip is gone.
            opt_label(ui, tl!("Size"));
            widgets::value_field_integer(ui, &mut b.size, 1.0..=photocraft_engine::paint::MAX_BRUSH_SIZE, "px", 76.0);
            widgets::vline(ui, 22.0);
            opt_label(ui, tl!("Mode"));
            let held = app.held_erase;
            paint_mode_dropdown(ui, "pencil-mode", b, &mut app.ui.tool_options.pencil_clear, held);
            whole_percent_field(ui, tl!("Opacity"), &mut b.opacity, 1.0..=100.0, if t.pro { 62.0 } else { 66.0 });
            // Smoothing and the pressure switches are hidden in this build (the owner's bars).
            widgets::vline(ui, 22.0);
            widgets::checkbox(ui, &mut app.ui.tool_options.pencil_auto_erase, tl!("Auto Erase"))
                .on_hover_text(tl!("Draws background color over foreground colors"));
        }
        Tool::Brush | Tool::Eraser => {
            // The Brush Settings toggle sits in the title bar now (the owner's layout); the Size
            // field comes first in the bar.
            // A Block-mode Eraser has a fixed size, opacity and flow (Photoshop, #2770).
            let block = crate::eraser_ui::block_mode(app, app.ui.tool);
            ui.add_enabled_ui(!block, |ui| {
                opt_label(ui, tl!("Size"));
                widgets::value_field_integer(ui, &mut b.size, 1.0..=photocraft_engine::paint::MAX_BRUSH_SIZE, "px", 76.0);
            });
            widgets::vline(ui, 22.0);
            // The Brush's own tooltips here too (#11813); the Eraser keeps its texts.
            let brush = app.ui.tool == Tool::Brush;
            let tip = |r: egui::Response, text: &str| if brush { r.on_hover_text(text) } else { r };
            if app.ui.tool == Tool::Eraser {
                crate::eraser_ui::mode_dropdown(ui, &mut app.ui.tool_options.eraser_mode);
            } else if app.ui.tool_options.brush_replace_mode {
                crate::retouch_ui::color_replacement_mode(&mut app.ui.tool_options, ui, 96.0);
            } else {
                opt_label(ui, tl!("Mode"));
                let held = app.held_erase;
                paint_mode_dropdown(ui, "brush-mode", b, &mut app.ui.tool_options.brush_clear, held);
                if let Some(mode) = ui.ctx().read_response(ui.make_persistent_id(egui::IdSalt::new("brush-mode"))) {
                    tip(mode, tl!("Painting Mode"));
                }
            }
            // A Pencil-mode Eraser is always hard and at full flow (Photoshop).
            let fixed = block || crate::eraser_ui::pencil_mode(app, app.ui.tool);
            ui.add_enabled_ui(!fixed, |ui| percent_field(ui, tl!("Hardness"), &mut b.hardness, 0.0..=100.0, 66.0));
            let opacity = ui.add_enabled_ui(!block, |ui| whole_percent_field(ui, tl!("Opacity"), &mut b.opacity, 1.0..=100.0, 66.0)).inner;
            tip(opacity, tl!("Set opacity for stroke"));
            if brush {
                ui.add_enabled_ui(!block, |ui| blend_field(ui, b, 66.0));
            }
            // Flow and Smoothing are hidden in this build (the owner's trimmed bars), and so are the
            // pressure switches.
        }
        Tool::MixerBrush => {
            // The Brush's standard Size control, and no Current Brush Load colour swatch (the
            // owner's bar): the Mixer Brush's own size is what the bar shows first.
            opt_label(ui, tl!("Size"));
            widgets::value_field_integer(ui, &mut b.size, 1.0..=photocraft_engine::paint::MAX_BRUSH_SIZE, "px", 76.0);
            widgets::vline(ui, 22.0);
            if let Some(r) = mixer_combination_dropdown(ui, &mut app.ui.tool_options.mixer_combination, &mut b.mixer) {
                r.on_hover_text(tl!("Useful mixer brush combinations"));
            }
            widgets::vline(ui, 22.0);
            for (label, value) in
                [(tl!("Wet"), &mut b.mixer.wet), (tl!("Load"), &mut b.mixer.load), (tl!("Mix"), &mut b.mixer.mix), (tl!("Flow"), &mut b.mixer.flow)]
            {
                percent_field(ui, label, value, 0.0..=100.0, 62.0);
            }
            blend_field(ui, b, 62.0);
            widgets::vline(ui, 22.0);
            widgets::checkbox(ui, &mut b.mixer.sample_all_layers, tl!("Sample All Layers"));
        }
        _ => {}
    }
}

/// The retouching tools that brush with the Brush's own settings, in the owner's trimmed bars:
/// Blur and Sharpen keep Size, Hardness and Range (Layer / Group / All Layers); the Smudge takes
/// the Brush's bar itself (Size, Mode, Opacity and the painting symmetry menu). True for them.
fn retouch_brush_options(app: &mut PhotocraftApp, ui: &mut egui::Ui, tool: Tool) -> bool {
    if !matches!(tool, Tool::Blur | Tool::Sharpen | Tool::Smudge) {
        return false;
    }
    let before = app.session.tools.brush.clone();
    let mut brush = before.clone();
    let b = &mut brush;
    opt_label(ui, tl!("Size"));
    widgets::value_field_integer(ui, &mut b.size, 1.0..=photocraft_engine::paint::MAX_BRUSH_SIZE, "px", 76.0);
    widgets::vline(ui, 22.0);
    if tool == Tool::Smudge {
        opt_label(ui, tl!("Mode"));
        let held = app.held_erase;
        let mut clear = false;
        paint_mode_dropdown(ui, "smudge-mode", b, &mut clear, held);
        whole_percent_field(ui, tl!("Opacity"), &mut b.opacity, 1.0..=100.0, 62.0);
        blend_field(ui, b, 62.0);
        widgets::vline(ui, 22.0);
    } else {
        percent_field(ui, tl!("Hardness"), &mut b.hardness, 0.0..=100.0, 60.0);
        widgets::vline(ui, 22.0);
        opt_label(ui, tl!("Scope"));
        let scope = if tool == Tool::Blur { &mut app.ui.tool_options.blur_scope } else { &mut app.ui.tool_options.sharpen_scope };
        let opts = [("layer".to_string(), tl!("Layer")), ("group".to_string(), tl!("Group")), ("all".to_string(), tl!("All Layers"))];
        widgets::dropdown(ui, "retouch-scope", tl!("Scope"), scope, &opts, 116.0);
    }
    if tool == Tool::Smudge {
        widgets::vline(ui, 22.0);
        crate::symmetry_ui::menu(app, ui);
    }
    crate::brush_panel::commit_gesture(app, ui.ctx(), &before, &brush);
    true
}

/// Marquee tools: selection mode, feather, anti-alias, style and fixed size.
fn marquee_options(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    ui.spacing_mut().item_spacing.x = 2.0;
    for (i, (icon, tip)) in [
        ("square", tl!("New selection").to_string()),
        ("plus", crate::i18n::fmt(tl!("Add to selection  ({key})"), &[("key", &crate::shortcuts::pretty("Shift"))])),
        ("minus", crate::i18n::fmt(tl!("Subtract from selection  ({key})"), &[("key", &crate::shortcuts::pretty("Alt"))])),
        ("squares-subtract", crate::i18n::fmt(tl!("Intersect with selection  ({key})"), &[("key", &crate::shortcuts::pretty("Shift+Alt"))])),
    ]
    .iter()
    .enumerate()
    {
        if icons::button(ui, icon, 24.0, app.ui.selection_mode == i as u8, tip).clicked() {
            app.ui.selection_mode = i as u8;
        }
    }
    ui.spacing_mut().item_spacing.x = 8.0;
    widgets::vline(ui, 22.0);
    let (units, size) = fixed_size_units(app);
    let o = &mut app.ui.tool_options;
    opt_label(ui, tl!("Feather"));
    widgets::value_field(ui, &mut o.feather, 0.0..=1000.0, "px", 62.0);
    // Photoshop greys Anti-alias for the Rectangular Marquee (its edges are always hard).
    ui.add_enabled_ui(app.ui.tool == Tool::EllipseMarquee, |ui| widgets::checkbox(ui, &mut o.anti_alias, tl!("Anti-alias")));
    widgets::vline(ui, 22.0);
    // A single row or column has no style or size: Photoshop greys them.
    let sized = matches!(app.ui.tool, Tool::RectMarquee | Tool::EllipseMarquee);
    ui.add_enabled_ui(sized, |ui| opt_label(ui, tl!("Style")));
    let styles = [("normal".to_string(), tl!("Normal")), ("fixedRatio".to_string(), tl!("Fixed Ratio")), ("fixedSize".to_string(), tl!("Fixed Size"))];
    if ui.add_enabled_ui(sized, |ui| widgets::dropdown(ui, "marquee-style", tl!("Style"), &mut o.marquee_style, &styles, 96.0)).inner {
        (o.marquee_width, o.marquee_height) = if o.marquee_style == "fixedSize" { (64.0, 64.0) } else { (1.0, 1.0) };
    }
    let fixed = sized && o.marquee_style != "normal";
    let fixed_size = o.marquee_style == "fixedSize";
    // Fixed Size shows its pixels in the unit picked by right-clicking Width or Height (#7910).
    let units = widgets::FieldUnits { unit: photocraft_engine::prefs::Unit::parse(&o.marquee_unit).unwrap_or_default(), ..units };
    ui.add_enabled_ui(fixed, |ui| {
        let mut picked = None;
        opt_label(ui, tl!("Width"));
        if fixed_size {
            picked = fixed_size_field(ui, &mut o.marquee_width, units, size[0]);
        } else {
            widgets::value_field(ui, &mut o.marquee_width, crate::tool_memory::style_range(&o.marquee_style), "", 62.0);
        }
        if icons::button(ui, "arrow-left-right", 22.0, false, tl!("Swaps height and width")).clicked() {
            std::mem::swap(&mut o.marquee_width, &mut o.marquee_height);
        }
        opt_label(ui, tl!("Height"));
        if fixed_size {
            picked = fixed_size_field(ui, &mut o.marquee_height, units, size[1]).or(picked);
        } else {
            widgets::value_field(ui, &mut o.marquee_height, crate::tool_memory::style_range(&o.marquee_style), "", 62.0);
        }
        if let Some(name) = picked {
            o.marquee_unit = name.into();
        }
    });
    widgets::vline(ui, 22.0);
    select_and_mask_button(app, ui);
}

/// Lasso family: selection mode, feather, anti-alias, magnetic settings and the drawing hints.
fn lasso_options(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    selection_mode_buttons(&mut app.ui.selection_mode, ui);
    widgets::vline(ui, 22.0);
    opt_label(ui, tl!("Feather"));
    widgets::value_field(ui, &mut app.ui.tool_options.feather, 0.0..=1000.0, "px", 62.0);
    widgets::checkbox(ui, &mut app.ui.tool_options.anti_alias, tl!("Anti-alias"));
    widgets::vline(ui, 22.0);
    if app.ui.tool == Tool::MagneticLasso {
        let o = &mut app.ui.tool_options;
        opt_label(ui, tl!("Width"));
        widgets::value_field(ui, &mut o.magnetic_width, 1.0..=256.0, "px", 58.0)
            .on_hover_text(tl!("Follows only edges this close to the pointer ([ and ] change it)"));
        opt_label(ui, tl!("Contrast"));
        widgets::value_field(ui, &mut o.magnetic_contrast, 1.0..=100.0, "%", 58.0)
            .on_hover_text(tl!("Higher values follow only edges that contrast sharply with their surroundings"));
        opt_label(ui, tl!("Frequency"));
        widgets::value_field(ui, &mut o.magnetic_frequency, 0.0..=100.0, "", 50.0).on_hover_text(tl!("How often fastening points are placed by themselves"));
        if icons::button(ui, "circle-dot", 24.0, o.magnetic_pressure, tl!("Use tablet pressure to change pen width")).clicked() {
            o.magnetic_pressure = !o.magnetic_pressure;
        }
        widgets::vline(ui, 22.0);
    }
    select_and_mask_button(app, ui);
    if crate::lasso_ui::active(app) || (app.ui.tool == Tool::PolygonLasso && !app.ui.polygon.is_empty()) {
        hint(ui, &crate::i18n::fmt(tl!("Click the first point or press {key} to close · Esc cancels"), &[("key", &crate::shortcuts::pretty("Enter"))]));
    } else if app.ui.tool == Tool::Lasso {
        hint(ui, tl!("Hold Alt while drawing for straight segments"));
    }
    if app.ui.tool == Tool::MagneticLasso && app.ui.magnetic.active() {
        hint(
            ui,
            &crate::i18n::fmt(
                tl!("Click the first point or press {key} to close · {del} removes a point · Esc cancels"),
                &[("key", &crate::shortcuts::pretty("Enter")), ("del", &crate::shortcuts::pretty("Backspace"))],
            ),
        );
    }
}

/// Selection and paint tools expose their controls as a family of options rows.
fn selection_specific_options(app: &mut PhotocraftApp, ui: &mut egui::Ui, tool: Tool) {
    match app.ui.tool {
        Tool::RectMarquee | Tool::EllipseMarquee | Tool::SingleRowMarquee | Tool::SingleColumnMarquee => {
            marquee_options(app, ui);
        }
        Tool::Lasso | Tool::PolygonLasso | Tool::MagneticLasso => {
            lasso_options(app, ui);
        }
        Tool::MagicWand => {
            selection_mode_buttons(&mut app.ui.selection_mode, ui);
            widgets::vline(ui, 22.0);
            opt_label(ui, tl!("Tolerance"));
            widgets::value_field(ui, &mut app.ui.tool_options.tolerance, 0.0..=255.0, "", 58.0);
            widgets::checkbox(ui, &mut app.ui.tool_options.anti_alias, tl!("Anti-alias"));
            widgets::checkbox(ui, &mut app.ui.tool_options.contiguous, tl!("Contiguous"));
            widgets::checkbox(ui, &mut app.ui.tool_options.sample_all.magic_wand, tl!("Sample All Layers"));
            widgets::vline(ui, 22.0);
            if widgets::secondary_button(ui, tl!("Select Subject"), 0.0).clicked() {
                let r = app.run("select.subject", json!({}));
                crate::retouch_ui::report_smart_result(app, r, tl!("No subject found — try Object Selection or the Lasso"));
            }
            select_and_mask_button(app, ui);
        }
        Tool::PaintBucket => {
            opt_label(ui, tl!("Fill"));
            let mut src = u8::from(app.ui.tool_options.bucket_fill_pattern);
            if widgets::dropdown(ui, "bucket-src", tl!("Source"), &mut src, &[(0u8, tl!("Foreground")), (1, tl!("Pattern"))], 100.0) {
                app.ui.tool_options.bucket_fill_pattern = src == 1;
            }
            opt_label(ui, tl!("Mode"));
            if let Some(modes) = crate::blend_keys::tool_modes(tool) {
                let o = &mut app.ui.tool_options;
                let current = if o.bucket_clear { None } else { Some(o.bucket_blend_mode) };
                if let Some(m) = tool_mode_dropdown(ui, "bucket-mode", &modes, current) {
                    o.bucket_clear = m.is_none();
                    if let Some(m) = m {
                        o.bucket_blend_mode = m;
                    }
                }
            }
            opt_label(ui, tl!("Opacity"));
            widgets::value_field(ui, &mut app.ui.tool_options.fill_opacity, 1.0..=100.0, "%", 62.0);
            opt_label(ui, tl!("Tolerance"));
            widgets::value_field(ui, &mut app.ui.tool_options.tolerance, 0.0..=255.0, "", 58.0);
            widgets::checkbox(ui, &mut app.ui.tool_options.anti_alias, tl!("Anti-alias"));
            widgets::checkbox(ui, &mut app.ui.tool_options.contiguous, tl!("Contiguous"));
            widgets::checkbox(ui, &mut app.ui.tool_options.sample_all.paint_bucket, tl!("All Layers"));
        }
        Tool::LassoFill => {
            opt_label(ui, tl!("Fill"));
            let mut expand = u8::from(app.ui.tool_options.lasso_fill_mode == "expand");
            if widgets::dropdown(ui, "lasso-fill-shape", tl!("Shape"), &mut expand, &[(0u8, tl!("Interlace")), (1, tl!("Expand"))], 92.0) {
                app.ui.tool_options.lasso_fill_mode = if expand == 1 { "expand" } else { "interlace" }.into();
            }
            opt_label(ui, tl!("Mode"));
            if let Some(modes) = crate::blend_keys::tool_modes(tool) {
                let o = &mut app.ui.tool_options;
                let current = if o.lasso_fill_clear { None } else { Some(o.lasso_fill_blend_mode) };
                if let Some(m) = tool_mode_dropdown(ui, "lasso-fill-mode", &modes, current) {
                    o.lasso_fill_clear = m.is_none();
                    if let Some(m) = m {
                        o.lasso_fill_blend_mode = m;
                    }
                }
            }
            opt_label(ui, tl!("Opacity"));
            widgets::value_field(ui, &mut app.ui.tool_options.lasso_fill_opacity, 1.0..=100.0, "%", 62.0);
            opt_label(ui, tl!("Color Jitter"));
            widgets::value_field(ui, &mut app.ui.tool_options.lasso_fill_color_jitter, 0.0..=100.0, "%", 62.0);
        }
        Tool::Gradient => {
            // Live "Gradient" (a Gradient Fill layer) or "Classic gradient" (pixels).
            let mut classic = app.ui.tool_options.gradient_classic;
            if widgets::dropdown(ui, "gradient-mode", tl!("Mode"), &mut classic, &[(false, "Gradient"), (true, "Classic gradient")], 118.0) {
                app.ui.tool_options.gradient_classic = classic;
            }
            // Live "Gradient" (a Gradient Fill layer) or "Classic gradient" (pixels):
            // both paint with the same engine-owned preset (#1651), and either swatch
            // click opens the Gradient Editor window, as in Photoshop.
            if crate::gradient_ui::preset_swatch(app, ui) {
                app.ui.panels.gradient_editor = true;
            }
            widgets::vline(ui, 22.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            let before = app.ui.tool_options.clone();
            for (style, icon, tip) in [
                ("linear", "gradient", tl!("Linear Gradient")),
                ("radial", "circle", tl!("Radial Gradient")),
                ("angle", "rotate-cw", tl!("Angle Gradient")),
                ("reflected", "arrow-left-right", tl!("Reflected Gradient")),
                ("diamond", "diamond", tl!("Diamond Gradient")),
            ] {
                if icons::button(ui, icon, 24.0, app.ui.tool_options.gradient_style == style, tip).clicked() {
                    app.ui.tool_options.gradient_style = style.into();
                }
            }
            ui.spacing_mut().item_spacing.x = 8.0;
            // Only the Classic gradient paints pixels with a blend Mode and Opacity; the live
            // Gradient makes a Normal, 100 % fill layer, changed in the Layers panel (#12007).
            if classic {
                widgets::vline(ui, 22.0);
                opt_label(ui, tl!("Mode"));
                let opts: Vec<(BlendMode, &str)> = BlendMode::LAYER_MODES.iter().map(|m| (*m, m.label())).collect();
                // The wheel over it steps the mode, as over the Layers panel's (#2061).
                widgets::dropdown_wheel_grouped(ui, "gradient-blend-mode", tl!("Blend Mode"), &mut app.ui.tool_options.gradient_blend_mode, &opts, 96.0, |m| {
                    starts_blend_group(*m)
                });
                opt_label(ui, tl!("Opacity"));
                widgets::value_field(ui, &mut app.ui.tool_options.fill_opacity, 1.0..=100.0, "%", 62.0);
            }
            widgets::checkbox(ui, &mut app.ui.tool_options.gradient_reverse, tl!("Reverse"));
            widgets::checkbox(ui, &mut app.ui.tool_options.gradient_dither, tl!("Dither"));
            // Live mode: the options also change a selected gradient fill layer.
            crate::gradient_ui::options_changed(app, &before);
        }
        Tool::PerspectiveCrop => crate::perspective_crop_ui::options_bar(app, ui),
        Tool::Crop => {
            let before_ratio = crate::crop_ui::preset_ratio(app);
            let doc_size = app.session.active().map_or((0.0, 0.0), |s| (f64::from(s.doc.size.width), f64::from(s.doc.size.height)));
            // Ratios, sizes, saved presets, New / Delete Crop Preset… (#2443, #1919).
            crate::crop_presets::dropdown(app, ui);
            let o = &mut app.ui.tool_options;
            let mut turn = false;
            let mut ratio_base = None;
            if o.crop_ratio == crate::crop_size::WHR {
                // ⇄ turns the frame with W and H, as with a ratio.
                turn = crate::crop_size::fields(o, ui);
            } else {
                // Keep partial edits in ToolOptions so the first side survives a frame;
                // Original Ratio shows the document's numbers, as Photoshop does.
                let (mut rw, mut rh) = crate::crop_size::custom_ratio_fields(o, doc_size);
                let decimals = crate::crop_size::RATIO_DECIMALS;
                let fw = widgets::value_field_prec(ui, &mut rw, 0.0..=99_999.0, "", 54.0, decimals);
                let swap = icons::button(ui, "arrow-left-right", 22.0, false, tl!("Swaps height and width")).clicked();
                let fh = widgets::value_field_prec(ui, &mut rh, 0.0..=99_999.0, "", 54.0, decimals);
                let (cw, ch) = (fw.changed(), fh.changed());
                if swap {
                    std::mem::swap(&mut rw, &mut rh);
                    turn = true;
                }
                if cw || ch || swap {
                    crate::crop_size::set_custom_ratio_fields(o, rw, rh);
                }
                // Every ratio typed or scrubbed in one edit fits from the frame the edit
                // started with: 1:3 on the way to 16:3 mustn't shrink it first (#7752).
                let base_id = egui::Id::unique("crop-ratio-edit-base");
                if cw || ch {
                    ratio_base = ui.data(|d| d.get_temp::<[f64; 4]>(base_id)).or(app.ui.crop_rect);
                }
                if ![&fw, &fh].iter().any(|f| f.has_focus() || f.dragged()) {
                    ui.data_mut(|d| d.remove::<[f64; 4]>(base_id));
                } else if let Some(base) = ratio_base {
                    ui.data_mut(|d| d.insert_temp(base_id, base));
                }
            }
            widgets::vline(ui, 22.0);
            if widgets::secondary_button(ui, tl!("Clear"), 0.0).clicked() {
                crate::crop_size::clear_ratio(o);
            }
            crate::crop_straighten::options_button(&mut app.crop.straighten, ui);
            crate::crop_overlay::options_button(o, ui);
            let pick_shield_color = crate::crop_shield::options_button(&mut o.crop_shield, ui);
            widgets::checkbox(ui, &mut o.crop_delete, tl!("Delete Cropped Pixels"));
            // Fill: what a turned or extending crop puts where the image doesn't reach
            // (#3823). Generative Expand is not offered. The first entry names the outcome as in
            // Photoshop: the background colour, or transparency with Delete Cropped Pixels off
            // (#10872); both store `crop_content_aware: false`.
            ui.label(tl!("Fill:"));
            let delete_cropped_pixels = o.crop_delete;
            widgets::dropdown(
                ui,
                "crop-fill",
                tl!("Fill:"),
                &mut o.crop_content_aware,
                &[(false, crate::crop_ui::fill_label(delete_cropped_pixels)), (true, tl!("Content-Aware Fill"))],
                150.0,
            );
            if turn {
                crate::crop_ui::turn_frame(app);
            }
            if crate::crop_ui::preset_ratio(app) != before_ratio {
                match ratio_base {
                    Some(base) => crate::crop_ui::apply_ratio_from(app, base),
                    None => crate::crop_ui::apply_ratio(app),
                }
            }
            if pick_shield_color {
                crate::crop_shield::pick_custom_color(app);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icons::button(
                    ui,
                    "check",
                    26.0,
                    false,
                    &crate::i18n::fmt(tl!("Commit current crop operation  ({key})"), &[("key", &crate::shortcuts::pretty("Enter"))]),
                )
                .clicked()
                {
                    crate::canvas::commit_crop(app);
                }
                if icons::button(ui, "ban", 26.0, false, tl!("Cancel current crop operation  (Esc)")).clicked() {
                    crate::crop_ui::dismiss(app);
                }
                // No Reset button here: moving the crop frame must not put a second undo entry
                // beside Commit and Cancel. `crop_ui::reset` stays available to commands and
                // tests; only its options-bar button is hidden.
            });
        }
        // Every theme gets the font, style and size controls (#1387), as with Auto-Select (#1275).
        Tool::Type | Tool::VerticalType | Tool::HorizontalTypeMask | Tool::VerticalTypeMask => crate::type_tool::options_bar(app, ui),
        _ => {}
    }
}

fn is_selection_options_tool(tool: Tool) -> bool {
    matches!(
        tool,
        Tool::RectMarquee
            | Tool::EllipseMarquee
            | Tool::SingleRowMarquee
            | Tool::SingleColumnMarquee
            | Tool::Lasso
            | Tool::PolygonLasso
            | Tool::MagneticLasso
            | Tool::MagicWand
            | Tool::PaintBucket
            | Tool::LassoFill
            | Tool::Gradient
            | Tool::PerspectiveCrop
            | Tool::Crop
            | Tool::Type
            | Tool::VerticalType
            | Tool::HorizontalTypeMask
            | Tool::VerticalTypeMask
    )
}

/// The Brush's two mode switches, at the bar's right after the symmetry menu: History Brush
/// (the stroke paints the History source) and Color Replacement (the stroke recolours the colours
/// it starts on). They are independent, so both can be on: the History source restored through the
/// replacement's blend mode.
fn brush_mode_switches(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    widgets::vline(ui, 22.0);
    let o = &mut app.ui.tool_options;
    for (icon, on, name) in
        [("history-brush", &mut o.brush_history_mode, "History Brush"), ("brush-replace", &mut o.brush_replace_mode, "Color Replacement")]
    {
        let resp = crate::brush_picker::named(icons::button(ui, icon, 24.0, *on, name), name);
        if resp.clicked() {
            *on = !*on;
        }
    }
}

/// The options a Brush mode adds: they go to the right of the switches, past every control that
/// was already in the bar, so turning a mode on never shifts Size, Mode or Opacity (#owner).
fn brush_mode_options(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let replace = app.ui.tool_options.brush_replace_mode;
    let history = app.ui.tool_options.brush_history_mode;
    if replace {
        if crate::retouch_ui::color_replacement_extra_options(&mut app.ui.tool_options, ui) {
            crate::eraser_ui::open_range_alert(app);
        }
    }
    if history {
        widgets::vline(ui, 22.0);
        crate::retouch_ui::history_source_label(&app.session, ui);
    }
}

fn tool_specific_options(app: &mut PhotocraftApp, ui: &mut egui::Ui, t: Tokens, tool: Tool, b: &mut BrushSettings) {
    if matches!(app.ui.tool, Tool::Brush | Tool::Eraser | Tool::Pencil | Tool::MixerBrush) {
        brush_specific_options(app, ui, t, b);
        return;
    }
    if is_selection_options_tool(app.ui.tool) {
        selection_specific_options(app, ui, tool);
        return;
    }
    match app.ui.tool {
        Tool::Move => {
            let o = &mut app.ui.tool_options;
            widgets::checkbox(ui, &mut o.move_auto_select, tl!("Auto-Select:"));
            widgets::dropdown(
                ui,
                "move-target",
                tl!("Auto-Select:"),
                &mut o.move_target,
                &[("group".to_string(), tl!("Group")), ("layer".to_string(), tl!("Layer"))],
                76.0,
            );
            widgets::vline(ui, 22.0);
            widgets::checkbox(ui, &mut o.move_show_transform, tl!("Show Transform Controls"));
            widgets::vline(ui, 22.0);
            crate::align_bar::options(app, ui);
            crate::align_bar::gear(app, ui);
        }
        Tool::Eyedropper => crate::eyedropper_ui::options(app, ui),
        Tool::Zoom => {
            // Resize Windows to Fit is Preferences › Zoom Resizes Windows itself, as in
            // Photoshop: one setting, shown in both places (zoom_window_fit.rs).
            let mut fit = app.session.prefs().general.zoom_resizes_windows;
            if widgets::checkbox(ui, &mut fit, tl!("Resize Windows to Fit")).on_hover_text(tl!("Resize windows when zooming using the Zoom Tool")).changed() {
                app.session.prefs.edit(|p| p.general.zoom_resizes_windows = fit);
            }
            widgets::checkbox(ui, &mut app.ui.tool_options.zoom_scrubby, tl!("Scrubby Zoom"))
                .on_hover_text(tl!("Click and move left or right to scale using the Zoom Tool (OpenGL only)"));
            // The same three buttons as the Hand bar, with the reference tooltips (#12068).
            zoom_screen_buttons(app, ui);
        }
        Tool::RotateView => {
            hint(ui, tl!("Drag around the center to rotate the view  ·  Shift constrains to 15°"));
            if let Some(i) = app.session.active_index() {
                ui.label(tl!("Angle"));
                let mut angle = app.command_view(i).map(|v| v.rotation).unwrap_or(0.0);
                if widgets::value_field(ui, &mut angle, -180.0..=180.0, "°", 56.0).changed()
                    && let Some(v) = app.command_view_mut(i)
                {
                    v.rotation = crate::rotate_view::wrap_deg(angle);
                }
                if widgets::secondary_button(ui, tl!("Reset View"), 0.0).clicked()
                    && let Some(v) = app.command_view_mut(i)
                {
                    v.rotation = 0.0;
                }
            }
        }
        Tool::Hand => {
            widgets::checkbox(ui, &mut app.ui.tool_options.hand_scroll_all, tl!("Scroll All Windows"))
                .on_hover_text(tl!("Scroll all open document windows when using the hand tool"));
            // The reference tooltips and no hint text, as on the Zoom bar (#12026).
            zoom_screen_buttons(app, ui);
        }
        // Retouching and smart-selection tools draw their bar in `retouch_ui::options_bar`.
        _ => {}
    }
}

/// The Zoom and Hand bars' 100 % / Fit Screen / Fill Screen buttons. They act on the camera of
/// the window the user is working in (`command_view_mut`): a document window has its own, the
/// main canvas keeps its own, and clicking one never zooms another view.
fn zoom_screen_buttons(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let animated = app.session.prefs().general.animated_zoom;
    if widgets::secondary_button(ui, "100%", 0.0).on_hover_text(tl!("Zoom current window to 1:1")).clicked()
        && let Some(view) = app.session.active_index().and_then(|i| app.command_view_mut(i))
    {
        view.zoom = 1.0;
        view.request_zoom_animation(animated);
        view.zoom_anchor = None;
        view.fit_pending = false;
        view.fill_pending = false;
    }
    if widgets::secondary_button(ui, tl!("Fit Screen"), 0.0).on_hover_text(tl!("Zoom current window to screen size")).clicked()
        && let Some(view) = app.session.active_index().and_then(|i| app.command_view_mut(i))
    {
        view.fit_pending = true;
        view.request_zoom_animation(animated);
        view.zoom_anchor = None;
        view.fill_pending = false;
    }
    if widgets::secondary_button(ui, tl!("Fill Screen"), 0.0).on_hover_text(tl!("Zoom current window to fill the screen")).clicked()
        && let Some(view) = app.session.active_index().and_then(|i| app.command_view_mut(i))
    {
        view.fill_pending = true;
        view.request_zoom_animation(animated);
        view.zoom_anchor = None;
        view.fit_pending = false;
    }
}

#[cfg(test)]
mod zoom_buttons_tests;

#[cfg(test)]
mod size_field_tests;

#[cfg(test)]
mod quick_size_tests;

#[cfg(test)]
mod hand_tooltips_tests;

/// Width of the Layers panel's Opacity and Fill fields, with room for their pop-up slider's ▾.
pub(super) const LAYER_PCT_W: f32 = 66.0 + widgets::POPUP_ARROW_W;

/// The `layer.setProps` edit of a Layers panel Opacity or Fill (`key`) field at `pct` percent. A
/// drag of the pop-up slider (`drag`) coalesces into one history step, as in Photoshop.
pub(super) fn pct_action(target: &Value, key: &str, pct: f32, drag: Option<u64>) -> (String, Value) {
    let mut p = target.clone();
    p[key] = json!(pct / 100.0);
    if let Some(n) = drag {
        p["coalesce"] = json!(format!("layer-{key}-slider:{n}"));
    }
    ("layer.setProps".into(), p)
}

/// Photoshop's scrubby Opacity/Fill labels: drag horizontally to change the percentage without
/// hitting the small number field. The unique drag ID coalesces every frame into one undo step.
pub(super) fn scrub_pct_label(ui: &mut egui::Ui, text: &str, percent: &mut f32, max_w: f32) -> widgets::PopupFieldResponse {
    // Elide to the room left in the row (full text on hover): a longer translation shrinks here
    // instead of running over the fixed controls beside it (#3580).
    let resp = widgets::elided_label_sensed(ui, text, max_w, Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
    let key = resp.id.with("percent-label-drag");
    if resp.drag_started() {
        let stamp = ui.ctx().cumulative_pass_nr();
        ui.data_mut(|d| d.insert_temp(key, (*percent, stamp)));
    }
    let mut out = widgets::PopupFieldResponse::default();
    if resp.dragged()
        && let Some((start, stamp)) = ui.data(|d| d.get_temp::<(f32, u64)>(key))
        && let (Some(origin), Some(pos)) = (ui.input(|i| i.pointer.press_origin()), resp.interact_pointer_pos())
    {
        // Match DragValue's 0.5 percentage-point per screen point; do not jump on press.
        let next = (start + (pos.x - origin.x) * 0.5).clamp(0.0, 100.0);
        if next.is_finite() && next != *percent {
            *percent = next;
            out.changed = true;
            out.drag = Some(stamp);
        }
    }
    if resp.drag_stopped() {
        ui.data_mut(|d| d.remove::<(f32, u64)>(key));
    }
    out
}

/// Width of `s` as [`label`] draws it (body text).
pub(super) fn body_text_width(ui: &egui::Ui, s: &str) -> f32 {
    let font = egui::TextStyle::Body.resolve(ui.style());
    ui.painter().layout_no_wrap(s.to_string(), font, Color32::WHITE).size().x
}

/// Options-bar label: Photoshop writes "Size:" with a colon.
/// An options-bar label; one right before a value field scrubs it when dragged (Photoshop).
pub(crate) fn opt_label(ui: &mut egui::Ui, s: &str) {
    let t = Tokens::get(ui.ctx());
    let text = if t.pro && !s.ends_with(':') { format!("{s}:") } else { s.to_string() };
    let label = ui.add(egui::Label::new(RichText::new(tl!(&text)).color(t.text_dim)).selectable(false));
    widgets::scrub_option_label(ui, &label);
}

/// The largest Fixed Size side, in pixels.
pub(crate) const FIXED_SIZE_MAX_PX: f64 = 300_000.0;

/// The resolution Fixed Size's units convert at (the active document's, 72 ppi without one) and
/// the document's size in pixels, which a percentage is of. The unit is the caller's.
fn fixed_size_units(app: &PhotocraftApp) -> (widgets::FieldUnits, [f64; 2]) {
    let ppi = app.session.prefs().units_and_rulers.point_size.per_inch();
    let (dpi, size) = app
        .session
        .active()
        .map_or((72.0, [1.0, 1.0]), |d| (f64::from(d.doc.resolution_dpi.max(1.0)), [f64::from(d.doc.size.width), f64::from(d.doc.size.height)]));
    (widgets::FieldUnits { unit: photocraft_engine::prefs::Unit::Pixels, dpi, ppi }, size)
}

/// One of Fixed Size's Width and Height (#7910): `px` shown in `units.unit` (a typed unit converts),
/// still stored in pixels. A right-click lists the units, as on the rulers; returns the one picked.
fn fixed_size_field(ui: &mut egui::Ui, px: &mut f32, units: widgets::FieldUnits, extent: f64) -> Option<&'static str> {
    let widgets::FieldUnits { unit, dpi, ppi } = units;
    let to_unit = |px: f64| unit.from_px(px, dpi, extent, ppi) as f32;
    let before = to_unit(f64::from(*px));
    let mut v = before;
    let places = unit.decimals() as u32;
    let resp = widgets::value_field_extent(ui, &mut v, to_unit(1.0)..=to_unit(FIXED_SIZE_MAX_PX), unit.suffix(), 62.0, places, units, extent);
    // Leaving the field re-reads the rounded text it showed (100 px at 72 ppi reads back as
    // 1.389 in); that isn't an edit, so the pixels stay exact.
    let shown = |x: f32| (f64::from(x) * 10f64.powi(places as i32)).round();
    if resp.changed() && shown(v) != shown(before) {
        *px = unit.to_px(f64::from(v), dpi, extent, ppi).clamp(1.0, FIXED_SIZE_MAX_PX) as f32;
    }
    let mut picked = None;
    resp.context_menu(|ui| picked = crate::rulers::unit_menu(ui, unit));
    picked
}

fn percent_field(ui: &mut egui::Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, width: f32) -> egui::Response {
    opt_label(ui, label);
    let mut percent = *value * 100.0;
    let r = widgets::value_field_named(ui, label, &mut percent, range, "%", width);
    if r.changed() {
        *value = percent / 100.0;
    }
    r
}

/// The reference's alerts for an Eraser Opacity typed out of range (#11938).
pub const ONE_TO_100: &str = "An integer between 1% and 100% is required. Closest value inserted.";

/// The Eraser's Opacity or Flow: whole percents 1..100 that say when a typed value was past them.
fn eraser_percent(ui: &mut egui::Ui, label: &str, value: &mut f32) -> bool {
    opt_label(ui, label);
    let mut percent = *value * 100.0;
    let (r, alert) = widgets::value_field_whole_alerting(ui, label, &mut percent, 1.0..=100.0, "%", 62.0);
    if r.changed() {
        *value = percent / 100.0;
    }
    alert
}

/// Shows one of the range alerts as a modal with OK, once even if more than one pass asks.
fn range_alert(ui_state: &mut crate::state::UiState, text: &str) {
    let message = tl!(text).to_owned();
    let shown =
        ui_state.dialogs.iter().any(|d| d.kind == crate::state::DialogKind::Error && d.fields.get("message").and_then(|m| m.as_str()) == Some(&message));
    if !shown {
        ui_state.open_dialog(crate::state::DialogKind::Error, serde_json::json!({ "message": message }).as_object().cloned().unwrap_or_default());
    }
}

/// [`percent_field`] that keeps whole percents (`33.7` becomes 34 %). A value set elsewhere (a
/// `tools.setBrush` fraction, an older saved 0) shows as the whole percent in range.
fn whole_percent_field(ui: &mut egui::Ui, label: &str, value: &mut f32, range: std::ops::RangeInclusive<f32>, width: f32) -> egui::Response {
    opt_label(ui, label);
    let mut percent = (*value * 100.0).round().max(*range.start()).min(*range.end());
    let r = widgets::value_field_named(ui, label, &mut percent, range.clone(), "%", width);
    if r.changed() {
        *value = percent.round().max(*range.start()).min(*range.end()) / 100.0;
    }
    r
}

/// The options bar's 混合 field (Brush, Smudge and Mixer Brush): one percentage that scales both
/// the mixing (混色) and blur (模糊) curve strengths together, proportionally. A brush without a
/// 混合 parameter of its own is a closed switch (0 %), not a state inherited from the previous
/// brush; raising the percentage switches 混合 on for that brush.
fn blend_field(ui: &mut egui::Ui, b: &mut BrushSettings, width: f32) -> egui::Response {
    opt_label(ui, tl!("Blend"));
    let mut percent = (b.mix_settings.blend_display_amount() * 100.0).round();
    let r = widgets::value_field_named(ui, "Blend", &mut percent, 0.0..=100.0, "%", width);
    if r.changed() {
        b.mix_settings.set_blend_from_options(percent);
    }
    r
}

fn hint(ui: &mut egui::Ui, s: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(RichText::new(s).color(t.text_faint));
}

#[cfg(test)]
#[path = "../eraser_range_alert_tests.rs"]
mod eraser_range_alert_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn app_with(tool: Tool) -> PhotocraftApp {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.ui.tool = tool;
        app
    }

    /// The bar stands the whole toolbar slot the active tool belongs to, in the toolbar's order,
    /// so no second tool hides in a flyout.
    #[test]
    fn the_bar_stands_the_active_tools_whole_slot() {
        let brush = tool_group(&app_with(Tool::Pencil));
        assert_eq!(brush, vec![Tool::Brush, Tool::Pencil], "the pencil's slot stands beside the brush");
        assert_eq!(tool_group(&app_with(Tool::Brush)), brush, "either tool of a slot shows the slot");
        assert_eq!(tool_group(&app_with(Tool::Blur)), vec![Tool::Liquify, Tool::Blur, Tool::Sharpen]);
        let marquees = tool_group(&app_with(Tool::MagicWand));
        assert_eq!(marquees.first(), Some(&Tool::RectMarquee), "the marquee family keeps the toolbar's order: {marquees:?}");
        // The two single-line marquees stay in the slot's data but never occupy a button.
        assert_eq!(marquees.len(), 8, "the marquee family stands at once: {marquees:?}");
        assert_eq!(tool_group(&app_with(Tool::Zoom)), vec![Tool::Zoom], "a one-tool slot stands alone");
    }
}
