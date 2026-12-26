//! Window › Brush Settings (F5) and Window › Brushes: Photoshop's floating brush panel.
//!
//! Brush Settings: the section list with enable boxes on the left (clicking a controls section
//! shows and enables it; Build-up and Protect Texture only toggle), the selected section's controls on the right (see [`crate::brush_sections`]),
//! and a live stroke preview strip below, rendered with the real brush engine and cached on the
//! settings (it re-renders only when they change). Brushes: the presets in collapsible groups with
//! tip thumbnails and stroke previews, a size slider and a search field.
//!
//! The panel never writes the session brush itself: each frame's edits become one
//! `tools.setBrush` call carrying only the changed fields (Rule 1), so the journal, the control
//! channel and the MCP server see exactly what the panel did and can do the same. A drag's calls
//! share a `coalesce` key, so a whole gesture is one journal entry ([`commit_gesture`]).
//!
//! The lock beside a section name keeps that section's settings when another preset is picked
//! (`locks` in the brush, applied by the engine). The Brushes tab lives in [`crate::brushes_tab`].

use egui::{Color32, CornerRadius, Sense, Stroke, vec2};
use photocraft_engine::BrushSettings;
use photocraft_engine::paint;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::brush_preview;
use crate::theme::{self, Tokens};
use crate::{PhotocraftApp, icons, widgets};

pub use crate::brush_preview::{preview_pixels, preview_sig};
pub use crate::brush_sections::section_body;
pub use photocraft_engine::brush_cmds::brush_patch;

/// The eight brush-setting categories mirrored by the reference panel.
pub const SECTIONS: [(&str, bool); 8] =
    [("Tip", false), ("Basic", false), ("Motion", true), ("Texture", true), ("Color Mode", true), ("Wet Edge", true), ("Mix", true), ("Pigment", true)];

pub(crate) fn section_label(name: &str) -> &str {
    crate::i18n::tr_ctx(crate::i18n::current(), "brushSection", name)
}

pub(crate) fn section_visible(section: usize) -> bool {
    section < SECTIONS.len()
}

/// Panel width and the stroke strip's size.
pub(crate) const WIDTH: f32 = 340.0;
const PANEL_PAD: f32 = 10.0;
/// egui's floating scroll bar width and the half-width nudge moving it clear of the controls.
const SCROLLBAR_WIDTH: f32 = 10.0;
const SCROLLBAR_SHIFT: f32 = SCROLLBAR_WIDTH * 0.5;
const LIST_WIDTH: f32 = 120.0;
const STRIP: (u32, u32) = (368, 60);

/// The blend mode picker in the lane-tab row: narrow enough for the two tabs to keep their place.
const MODE_PICKER_WIDTH: f32 = 82.0;

/// Height the panel opens at, and the shortest it can be pulled with the bottom grip.
const DEFAULT_HEIGHT: f32 = 640.0;
const MIN_HEIGHT: f32 = 300.0;

/// How the Brushes tab lists presets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BrushesView {
    /// Rows: the stroke preview and the name.
    #[default]
    List,
    /// Tip thumbnails with their sizes.
    Grid,
}

/// A rename in progress in the Brushes tab (a preset, or a group when `group` is set).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Renaming {
    pub group: bool,
    /// The preset (or group) being renamed.
    pub name: String,
    /// With `group`: the nested folder of group `name` being renamed (empty = the group itself).
    pub folder: Vec<String>,
    /// The text typed so far.
    pub text: String,
}

/// Brushes panel view state (serde, so the control channel can read and drive it).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BrushesPanelState {
    #[serde(default = "crate::panels::brush_panel::default_true")]
    pub show_search: bool,
    /// Collapsed groups and folders: a group's label, or for a nested folder the group's label and
    /// the folder path joined with `/` ([`crate::brushes_tab::folder_view_key`]).
    pub collapsed: Vec<String>,
    /// Case-insensitive name filter.
    pub filter: String,
    pub view: BrushesView,
    pub renaming: Option<Renaming>,
    /// The Brush Preset picker's cards: show the preset's name. At least one of the three parts
    /// is always on, and the picker's cards never go empty (see [`crate::brush_picker`]).
    pub show_name: bool,
    /// The Brush Preset picker's cards: show the stroke preview.
    pub show_stroke: bool,
    /// The Brush Preset picker's cards: show the tip thumbnail.
    pub show_tip: bool,
    /// The group the Brushes panel shows (`crate::brushes_tab::preset_list` pages one group at a
    /// time): its panel label, empty while the panel hasn't paged yet (it then opens on the
    /// selected preset's group). Saved in `Preferences::brush_panel` and restored at launch.
    pub group: String,
    /// Preset names the user marked "add to Frequently Used", in the order they were added. The
    /// Brushes panel's Frequently Used tab lists them top to bottom. Names (not ids) so the list
    /// survives a preset being edited; matched case-insensitively. Saved in
    /// `Preferences::brush_panel` with `group`, pruned against the library at launch.
    pub favorites: Vec<String>,
    /// Each favorite's own temporary brush settings (size and every other parameter), keyed by the
    /// preset's canonical name. Picking a favorite restores this copy; edits while that favorite is
    /// active are captured back into it. The Brushes tab always loads the preset's fixed settings
    /// instead and never touches these entries. Saved with `Preferences::brush_panel` (without
    /// large tip bitmaps) under `favoriteBrushes`.
    #[serde(skip)]
    pub favorite_brushes: std::collections::BTreeMap<String, BrushSettings>,
    /// Set when `favorites` or `favorite_brushes` changed, so `persist` can skip rebuilding the
    /// serialized map on frames where nothing changed.
    #[serde(skip)]
    pub favorites_dirty: bool,
    /// The favorite whose temporary parameters are currently loaded into the live brush, if any.
    /// Only edits made while this is set and the live brush is still that favorite update its
    /// temporary copy.
    #[serde(skip)]
    pub active_favorite: Option<String>,
    /// The Brush Preset picker's cards: their size scale, from the picker's footer slider
    /// (`crate::brush_picker::body`). 1 is the standard size; the cards' width, height and
    /// insides multiply by it (`crate::brushes_tab`) — the height down to a 0.50 floor, the
    /// width all the way — the text holds its 1.0 size, and at or below the compact threshold
    /// the tips drop the size number under them and take their cell whole.
    pub scale: f32,
}

impl Default for BrushesPanelState {
    fn default() -> Self {
        Self {
            show_search: true,
            collapsed: Vec::new(),
            filter: String::new(),
            view: BrushesView::default(),
            renaming: None,
            show_name: true,
            show_stroke: true,
            show_tip: true,
            group: String::new(),
            favorites: Vec::new(),
            favorite_brushes: std::collections::BTreeMap::new(),
            favorites_dirty: false,
            active_favorite: None,
            scale: 1.0,
        }
    }
}

fn default_true() -> bool {
    true
}

/// Switch-only rows do not select a control pane.
fn checkbox_only(section: usize) -> bool {
    matches!(section, 5 | 6)
}

/// The enable flag behind section `i` (None for Brush Tip Shape).
pub fn section_flag(b: &mut BrushSettings, i: usize) -> Option<&mut bool> {
    Some(match i {
        2 => &mut b.motion.enabled,
        3 => &mut b.texture.enabled,
        5 => &mut b.wet_edges,
        6 => &mut b.mix_settings.enabled,
        7 => &mut b.pigment.as_mut()?.enabled,
        _ => return None,
    })
}

fn section_enabled(b: &BrushSettings, section: usize) -> bool {
    match section {
        1 => b.shape_dynamics.enabled || b.scattering.enabled || b.transfer.enabled,
        2 => b.motion.enabled,
        3 => b.texture.enabled,
        4 => b.color_attributes.enabled || b.color_dynamics.enabled,
        5 => b.wet_edges,
        6 => b.mix_settings.enabled,
        7 => b.pigment.as_ref().is_some_and(|p| p.enabled),
        _ => false,
    }
}

fn set_section_enabled(b: &mut BrushSettings, section: usize, enabled: bool) {
    match section {
        1 => {
            b.shape_dynamics.enabled = enabled;
            b.scattering.enabled = enabled;
            b.transfer.enabled = enabled;
        }
        4 => {
            b.color_attributes.enabled = enabled;
            b.color_dynamics.enabled = enabled;
        }
        6 => {
            // A stroke's mixing strength is `strength × the curve`, so switching Mixing on while
            // `strength` is still zero would enable a section that cannot change a single pixel —
            // every one of the three algorithms stays gated behind `mix_strength > 0.0001`.
            if enabled && b.mix_settings.strength <= 0.0 {
                b.mix_settings.strength = 0.5;
            }
            b.mix_settings.enabled = enabled;
        }
        7 => {
            // Same trap as Mixing: the material field's every consumer is multiplied by the thickness
            // (or the visual thickness / highlight strength), so enabling the section while all of them
            // sit at the zero default paints a field of zeros and looks like the switch does nothing.
            let p = b.pigment.get_or_insert_with(Default::default);
            if enabled && p.thickness == 0.0 && p.visual_thickness == 0.0 && p.highlight_strength == 0.0 {
                p.thickness = 60.0;
                p.highlight_strength = 0.3;
            }
            p.enabled = enabled;
        }
        _ => {
            if let Some(flag) = section_flag(b, section) {
                *flag = enabled;
            }
        }
    }
}

/// The lock behind section `i` (every section but Brush Tip Shape has one, as in Photoshop).
pub fn section_lock(b: &mut BrushSettings, i: usize) -> Option<&mut bool> {
    let _ = (b, i);
    None
}

/// Send the panel's edits (`before` → `after`) through `tools.setBrush`.
pub fn commit(app: &mut PhotocraftApp, before: &BrushSettings, after: &BrushSettings) {
    send(app, before, after, None);
}

fn send(app: &mut PhotocraftApp, before: &BrushSettings, after: &BrushSettings, key: Option<String>) -> bool {
    if before == after {
        return false;
    }
    let patch = brush_patch(before, after);
    if patch.as_object().is_some_and(Map::is_empty) {
        return false;
    }
    let mut p = json!({ "brush": patch });
    if let Some(k) = key {
        p["coalesce"] = json!(k);
    }
    // A drag edits the brush several times per frame and never reads the reply: skip the
    // serialisation of the brush's bitmaps (megabytes on an imported tip), which was the cost
    // behind a stuttering curve drag.
    p["quiet"] = json!(true);
    if let Err(e) = app.run("tools.setBrush", p) {
        app.ui.status = e;
    }
    true
}

const GESTURE: &str = "brush-set-gesture";

/// The current brush-edit gesture number. A pointer press starts a new gesture (once per frame);
/// [`commit_gesture`] ends one after an edit made with the pointer up (a click, a typed value).
fn gesture(ctx: &egui::Context) -> u64 {
    let frame = ctx.cumulative_pass_nr();
    let pressed = ctx.input(|i| i.pointer.any_pressed());
    ctx.data_mut(|d| {
        let g = d.get_temp_mut_or_default::<(u64, u64)>(egui::Id::new(GESTURE));
        if pressed && g.1 != frame {
            g.0 += 1;
            g.1 = frame;
        }
        g.0
    })
}

/// [`commit`] as part of a gesture: every call of one drag carries the same `coalesce` key, so
/// the engine journals the drag as a single `tools.setBrush` (Rule 1: one command per gesture).
/// Call it every frame (it tracks presses even when nothing changed).
pub fn commit_gesture(app: &mut PhotocraftApp, ctx: &egui::Context, before: &BrushSettings, after: &BrushSettings) {
    let g = gesture(ctx);
    if send(app, before, after, Some(format!("brush-ui:{g}"))) && !ctx.input(|i| i.pointer.any_down()) {
        ctx.data_mut(|d| d.get_temp_mut_or_default::<(u64, u64)>(egui::Id::new(GESTURE)).0 += 1);
    }
}

/// Group label for presets saved without a group.
pub const UNGROUPED: &str = "My Brushes";

/// Preset indices in panel order: groups in order of first appearance.
pub fn grouped_presets(presets: &[paint::BrushPreset]) -> Vec<(String, Vec<usize>)> {
    let mut out: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, p) in presets.iter().enumerate() {
        let g = if p.group.is_empty() { UNGROUPED } else { p.group.as_str() };
        match out.iter_mut().find(|(n, _)| n == g) {
            Some((_, v)) => v.push(i),
            None => out.push((g.to_string(), vec![i])),
        }
    }
    out
}

/// A fresh "Brush N" name.
pub(crate) fn new_preset_name(presets: &[paint::BrushPreset]) -> String {
    (1..).map(|n| format!("Brush {n}")).find(|n| !presets.iter().any(|p| &p.name == n)).unwrap_or_else(|| "Brush".into())
}

pub(crate) fn run_or_status(app: &mut PhotocraftApp, id: &str, p: Value) {
    if let Err(e) = app.run(id, p) {
        app.ui.status = e;
    }
}

pub(crate) fn full_uv() -> egui::Rect {
    egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0))
}

/// Clicking a controls section shows and enables it; the final five rows only toggle, keeping
/// the current controls open. The lock on the right is a separate hit target.
fn section_list(app: &mut PhotocraftApp, ui: &mut egui::Ui, b: &mut BrushSettings) {
    let t = Tokens::get(ui.ctx());
    ui.vertical(|ui| {
        ui.set_width(LIST_WIDTH);
        ui.spacing_mut().item_spacing.y = 1.0;
        let (br_rect, br_resp) = ui.allocate_exact_size(vec2(LIST_WIDTH, 23.0), Sense::click());
        if br_resp.hovered() {
            ui.painter().rect_filled(br_rect, t.radius_sm, t.hover);
        }
        let icon_rect = egui::Rect::from_center_size(egui::pos2(br_rect.left() + 12.0, br_rect.center().y), vec2(13.0, 13.0));
        icons::paint(ui, icon_rect, "brush", 12.0, if br_resp.hovered() { t.text } else { t.icon });
        let galley = ui.painter().layout_no_wrap(tl!("Brushes").to_string(), theme::semibold(12.0), if br_resp.hovered() { t.text } else { t.text_dim });
        ui.painter().galley(egui::pos2(br_rect.left() + 26.0, br_rect.center().y - galley.size().y / 2.0), galley, t.text);
        if br_resp.clicked() {
            let _ = crate::menus::invoke(app, ui.ctx(), "window.panel.brushes", json!({}));
        }
        ui.add_space(3.0);
        widgets::hairline(ui);
        ui.add_space(3.0);
        for (i, (name, has_box)) in SECTIONS.iter().enumerate() {
            if app.ui.tool == crate::Tool::Eraser && matches!(i, 4 | 6) {
                continue;
            }
            let sel = app.ui.brush_section == i;
            let (r, resp) = ui.allocate_exact_size(vec2(LIST_WIDTH, 23.0), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, sel, section_label(name)));
            if sel {
                ui.painter().rect_filled(r, t.radius_sm, t.accent_soft);
            } else if resp.hovered() {
                ui.painter().rect_filled(r, t.radius_sm, t.hover);
            }
            let mut x = r.left() + 7.0;
            if *has_box {
                let box_rect = egui::Rect::from_center_size(egui::pos2(x + 6.0, r.center().y), vec2(13.0, 13.0));
                let enabled = section_enabled(b, i);
                let box_resp = ui.interact(box_rect, ui.id().with(("brush-sec-box", i)), Sense::click());
                box_resp.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::CheckBox,
                        true,
                        enabled,
                        crate::i18n::fmt(tl!("Enable {name}"), &[("name", section_label(name))]),
                    )
                });
                widgets::check_box(ui.painter(), box_rect, enabled, box_resp.hovered(), box_resp.is_pointer_button_down_on(), &t);
                if box_resp.clicked() {
                    set_section_enabled(b, i, !enabled);
                }
            }
            // The rows without a box pad to the same column, as Photoshop does.
            x += 20.0;
            let color = if sel { t.text } else { t.text_dim };
            let font = if i == 0 { theme::semibold(12.0) } else { theme::medium(12.0) };
            let mut job = egui::text::LayoutJob::simple_singleline(section_label(name).to_string(), font, color);
            job.wrap = egui::text::TextWrapping::truncate_at_width((r.right() - 22.0 - x).max(0.0));
            let galley = ui.painter().layout_job(job);
            let elided = galley.elided;
            ui.painter().galley(egui::pos2(x, r.center().y - galley.size().y / 2.0), galley, color);
            let resp = if elided { resp.on_hover_text(section_label(name)) } else { resp };
            if resp.clicked() {
                let on_checkbox = *has_box && resp.interact_pointer_pos().is_some_and(|p| p.x < r.left() + 24.0);
                if !on_checkbox {
                    if *has_box && !section_enabled(b, i) {
                        set_section_enabled(b, i, true);
                    }
                    app.ui.brush_section = i;
                }
            }
        }
    });
}

fn settings_tab(app: &mut PhotocraftApp, ui: &mut egui::Ui, width: f32) {
    ui.push_id(("brush-lane", app.ui.brush_lane), |ui| settings_lane(app, ui, width));
}

fn brush_with_secondary(parent: &BrushSettings, secondary: &BrushSettings) -> BrushSettings {
    let mut brush = parent.clone();
    let dual = &mut brush.dual_brush;
    dual.tip = secondary.tip.clone();
    dual.size = secondary.size;
    dual.hardness = secondary.hardness;
    dual.roundness = secondary.roundness;
    dual.angle = secondary.angle;
    dual.spacing = secondary.spacing;
    dual.opacity = secondary.opacity;
    dual.flow = secondary.flow;
    dual.grain = secondary.grain.clone();
    dual.wet_edges = secondary.wet_edges;
    dual.wet_edge = secondary.wet_edge.clone();
    dual.full_parameters = Some(Box::new(secondary.clone()));
    brush
}

fn settings_lane(app: &mut PhotocraftApp, ui: &mut egui::Ui, width: f32) {
    let t = Tokens::get(ui.ctx());
    let before = app.session.tools.brush.clone();
    let mut base = before.clone();
    let secondary = app.ui.brush_lane == 1;
    if secondary {
        std::mem::swap(&mut app.ui.brush_section, &mut app.ui.brush_secondary_section);
    }
    // Each lane's percentage lives on the parent brush (the secondary's inside `dual_brush`), not
    // on the lane's working copy, so the box in the list column edits `base` directly.
    let mut strength = if secondary { base.dual_brush.secondary_strength } else { base.dual_brush.primary_strength } * 100.0;
    let mut strength_changed = false;
    let mut b = if secondary { crate::brush_sections::secondary_defaults(&base) } else { base.clone() };
    let lane_before = secondary.then(|| b.clone());
    let mut secondary_flip = before.dual_brush.flip;
    // Older UI state and control clients could select any of the previous section entries.
    if !section_visible(app.ui.brush_section) || (app.ui.tool == crate::Tool::Eraser && matches!(app.ui.brush_section, 4 | 6)) {
        app.ui.brush_section = 0;
    }
    let section = app.ui.brush_section;
    let on = section == 2 || !SECTIONS[section].1 || section_enabled(&b, section);
    // The controls fill whatever height the panel is dragged to (its bottom edge is resizable),
    // leaving the preview strip and its buttons their room at the bottom. The budget is worked
    // out in `window()` from the window's current height and the measured height of everything
    // that isn't the lane, so the lane (and with it the panel) really does get shorter when the
    // bottom edge is pulled up.
    let lane_height = ui.ctx().data(|d| d.get_temp::<f32>(egui::Id::new("brush-settings-lane"))).unwrap_or(480.0);
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(LIST_WIDTH);
            ui.spacing_mut().item_spacing.y = 1.0;
            strength_changed = crate::brush_sections::lane_strength(ui, &mut strength);
            ui.add_space(5.0);
            section_list(app, ui, &mut b);
        });
        widgets::vline(ui, lane_height);
        ui.vertical(|ui| {
            // Derived, not taken from the available width: the column's own content (the tip grid,
            // the strip) sizes itself from this value, so reading the layout back would feed any
            // off-by-a-few into the window's width and leave a gutter on the right.
            let lane_width = (width - LIST_WIDTH - 9.0 - 2.0 * ui.spacing().item_spacing.x).max(140.0);
            // The controls run to the panel's right margin. The bars float over the content instead
            // of reserving a strip, so the pane's edges line up with the panel's on both sides.
            ui.style_mut().spacing.scroll = egui::style::ScrollStyle::floating();
            // One scroll bar width plus the half-bar shift is the bar's own gutter on the right: the
            // controls keep their old width and the floating bar sits clear of their right edge.
            let controls_width = (lane_width - SCROLLBAR_WIDTH - SCROLLBAR_SHIFT).max(140.0);
            ui.set_width(lane_width);
            egui::ScrollArea::vertical().id_salt(("brush-section", section)).max_height(lane_height).auto_shrink([false, false]).show(ui, |ui| {
                ui.set_width(controls_width);
                // A section that's off shows its options greyed out (Photoshop). Both lanes edit
                // their working copy in place; the Tip grid writes only the tip artwork and its
                // mutually exclusive triangle/square overrides, never any other preset parameter.
                ui.add_enabled_ui(on, |ui| {
                    if secondary && section == 0 {
                        widgets::checkbox(ui, &mut secondary_flip, tl!("Flip"));
                    }
                    crate::brush_sections::section_body_with_canvas(
                        ui,
                        &mut b,
                        section,
                        &app.session.tools.presets,
                        &app.session.tools.canvas_presets,
                    );
                });
            });
        });
    });
    ui.add_space(6.0);
    widgets::hairline(ui);
    ui.add_space(6.0);
    // The strip spans the panel and its buttons sit in a row beneath it: three 24-point buttons do
    // not fit in a column as tall as the strip, and the third was clipped by the panel's bottom
    // edge. The strip is rendered at twice its point size so it stays sharp on a Retina display.
    // The panel's content width, not the ui's available width: this row sits outside the
    // `set_width` scope, and its available width runs wider than the panel, which grew the window.
    let strip_w = width;
    let (strip, _) = ui.allocate_exact_size(vec2(strip_w, STRIP.1 as f32), Sense::hover());
    ui.painter().rect_filled(strip, t.radius_sm, t.field);
    let tex = brush_preview::stroke_texture(ui.ctx(), "settings-strip", &b, (strip_w * 2.0) as u32, STRIP.1 * 2, t.text);
    ui.painter().image(tex.id(), strip, full_uv(), Color32::WHITE);
    // The three buttons sit in a row under the strip, right-aligned to the strip's own edge: this
    // column's available width runs past the panel's margin, so padding by width overshoots.
    ui.add_space(8.0);
    let (bar, _) = ui.allocate_exact_size(vec2(strip.width(), 24.0), Sense::hover());
    let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::right_to_left(egui::Align::Center)));
    // Overwrite the preset the current brush was picked from (Photoshop's "update the selected
    // brush"): no new preset, the brush keeps its place in the list. Laid out right to left, so
    // this one is added first and ends at the panel's margin.
    let current = app.session.tools.current_preset.clone().filter(|n| app.session.tools.presets.iter().any(|p| p.name.eq_ignore_ascii_case(n)));
    let update =
        bar_ui.add_enabled_ui(current.is_some(), |ui| icons::button(ui, "check", 24.0, false, tl!("Update the current brush with these settings"))).inner;
    update.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, current.is_some(), "Update the current brush with these settings"));
    if update.clicked() {
        let preset = if secondary { brush_with_secondary(&base, &b) } else { b.clone() };
        run_or_status(app, "brush.presets.update", json!({ "brush": serde_json::to_value(&preset).unwrap_or(Value::Null) }));
    }
    if icons::button(&mut bar_ui, "undo-2", 24.0, false, tl!("Reset the brush to the defaults")).clicked() {
        b = BrushSettings { color: b.color, background: b.background, locks: b.locks.clone(), ..Default::default() };
    }
    let new = icons::button(&mut bar_ui, "square-plus", 24.0, false, tl!("Create new brush from these settings"));
    if crate::brush_picker::named(new, "Create new brush from these settings").clicked() {
        let preset = if secondary { brush_with_secondary(&base, &b) } else { b.clone() };
        crate::brush_preset_dialog::open(app, Some(&preset));
    }
    if secondary {
        std::mem::swap(&mut app.ui.brush_section, &mut app.ui.brush_secondary_section);
    }
    // The edited percentage goes onto the parent brush; the lane's working copy already took the
    // section edits, and the parent is what the command carries.
    if strength_changed {
        let rounded = strength.round();
        if secondary {
            base.dual_brush.enabled = rounded > 0.0;
            base.dual_brush.secondary_strength = rounded / 100.0;
        } else {
            base.dual_brush.primary_strength = rounded / 100.0;
        }
    }
    if secondary {
        if strength_changed || lane_before.as_ref().is_some_and(|previous| *previous != b) || secondary_flip != base.dual_brush.flip {
            let mut parent = brush_with_secondary(&base, &b);
            parent.dual_brush.flip = secondary_flip;
            commit_gesture(app, ui.ctx(), &before, &parent);
        }
    } else {
        let mut after = b;
        // The lane's copy carries the sections' edits; the percentage came from the parent, so it
        // is only put back when the box above was what changed (a reset keeps its own default).
        if strength_changed {
            after.dual_brush.primary_strength = base.dual_brush.primary_strength;
        }
        commit_gesture(app, ui.ctx(), &before, &after);
    }
}

/// Clear brush controls and reset their options, keeping locked sections intact.
pub fn clear_brush_controls(current: &BrushSettings) -> BrushSettings {
    let mut b = current.clone();
    let d = BrushSettings::default();
    let l = &current.locks;
    if !l.shape_dynamics {
        b.shape_dynamics = d.shape_dynamics;
        b.pressure_size = false;
    }
    if !l.scattering {
        b.scattering = d.scattering;
    }
    if !l.texture {
        b.texture = d.texture;
    }
    if !l.dual_brush {
        b.dual_brush = d.dual_brush;
    }
    if !l.color_dynamics {
        b.color_dynamics = d.color_dynamics;
    }
    if !l.transfer {
        b.transfer = d.transfer;
        b.pressure_opacity = false;
        b.pressure_flow = false;
    }
    if !l.pose {
        b.pose = d.pose;
    }
    if !l.noise {
        b.noise = d.noise;
        b.grain = d.grain;
    }
    if !l.wet_edges {
        b.wet_edges = d.wet_edges;
        b.wet_edge = d.wet_edge;
    }
    if !l.build_up {
        b.build_up = d.build_up;
        b.build_up_rate = d.build_up_rate;
    }
    if !l.protect_texture {
        b.protect_texture = d.protect_texture;
    }
    b.pigment = d.pigment;
    b.mix_settings = d.mix_settings;
    b.color_attributes = d.color_attributes;
    b.hardness_dynamic = d.hardness_dynamic;
    b.build_up = false;
    b.smoothing = d.smoothing;
    b
}

/// Copy the current brush's Texture settings to other painting tools that have Texture enabled.
pub fn copy_texture_to_other_tools(app: &mut PhotocraftApp) {
    let texture = app.session.tools.brush.texture.clone();
    for (_, brush) in &mut app.ui.tool_brushes {
        if brush.texture.enabled {
            brush.texture = texture.clone();
        }
    }
}

/// The Brush Settings panel menu actions (hamburger menu).
pub fn panel_menu(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    if ui.button(tl!("New Brush Preset…")).clicked() {
        let name = new_preset_name(&app.session.tools.presets);
        run_or_status(app, "brush.presets.save", json!({ "name": name }));
        if app.session.tools.presets.iter().any(|p| p.name == name) {
            app.ui.brushes_panel.renaming = Some(Renaming { group: false, name: name.clone(), folder: Vec::new(), text: String::new() });
            app.ui.brush_picker_list.renaming = Some(Renaming { group: false, name, folder: Vec::new(), text: String::new() });
        }
        ui.close();
    }
    ui.separator();
    if ui.button(tl!("Clear Brush Controls")).clicked() {
        let before = app.session.tools.brush.clone();
        let cleared = clear_brush_controls(&before);
        commit(app, &before, &cleared);
        ui.close();
    }
    let has_locks = app.session.tools.brush.locks != photocraft_paint::brush::SectionLocks::default();
    if ui.add_enabled(has_locks, egui::Button::new(tl!("Reset All Locked Settings"))).clicked() {
        let before = app.session.tools.brush.clone();
        let mut after = before.clone();
        after.locks = photocraft_paint::brush::SectionLocks::default();
        commit(app, &before, &after);
        ui.close();
    }
    let has_texture = app.session.tools.brush.texture.enabled;
    if ui.add_enabled(has_texture, egui::Button::new(tl!("Copy Texture to Other Tools"))).clicked() {
        copy_texture_to_other_tools(app);
        ui.close();
    }
}

/// A full-width row placed at the cursor: `allocate_exact_size` clips its width to the space egui
/// reports as available, which comes out narrower than the panel's content and left the end of a
/// row short of the right margin.
fn row_rect(ui: &egui::Ui, width: f32, height: f32) -> egui::Rect {
    egui::Rect::from_min_size(ui.next_widget_position(), vec2(width, height))
}

/// The panel menu button's box, and the gap before each item of the lane row.
const MENU_BOX: f32 = 20.0;
/// How far the menu icon sits inside its own box.
const MENU_GLYPH_INSET: f32 = 4.0;
const LANE_GAP: f32 = 8.0;

/// The lane tabs on the left, the blend mode picker and the panel menu on the right. Both ends are
/// laid out in their own child rect: the tabs from the panel's left edge, the other two from its
/// right edge, so the two margins come out equal however wide the translations make the tabs.
fn lane_row(app: &mut PhotocraftApp, ui: &mut egui::Ui, b: &mut BrushSettings, open: &mut bool, width: f32) {
    let row = row_rect(ui, width, 26.0);
    ui.allocate_rect(row, Sense::hover());
    let group = LANE_GAP + MENU_BOX + LANE_GAP + MODE_PICKER_WIDTH;
    let tabs = egui::Rect::from_min_max(row.min, egui::pos2(row.right() - group, row.max.y));
    let mut tabs_ui = ui.new_child(egui::UiBuilder::new().max_rect(tabs).layout(egui::Layout::left_to_right(egui::Align::Center)));
    tabs_ui.spacing_mut().item_spacing.x = LANE_GAP;
    crate::brush_sections::dual_brush_header(&mut tabs_ui, &mut app.ui.brush_lane);
    // Both end items get their own rect against the row's right edge: a right-to-left layout left
    // them short of the margin by a few points.
    // The icon inside its 20-point box is drawn a few points in, so the box is hung past the row's
    // edge by that much: the glyph, not its invisible box, lands on the same inset as the tab.
    let anchor = row.right() + MENU_GLYPH_INSET;
    let menu_rect = egui::Rect::from_min_size(
        egui::pos2(anchor - MENU_BOX, row.center().y - MENU_BOX / 2.0),
        egui::vec2(MENU_BOX, MENU_BOX),
    );
    let mut menu_ui =
        ui.new_child(egui::UiBuilder::new().max_rect(menu_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
    let menu_btn = widgets::panel_menu_button(&mut menu_ui);
    egui::Popup::menu(&menu_btn).show(|ui| {
        widgets::style_spectrum_popup_menu(ui);
        ui.set_min_width(180.0);
        panel_menu(app, ui);
        ui.separator();
        if ui.button(tl!("Close")).clicked() {
            *open = false;
            ui.close();
        }
        if ui.button(tl!("Close Tab Group")).clicked() {
            *open = false;
            ui.close();
        }
    });
    let picker_rect = egui::Rect::from_min_size(
        egui::pos2(anchor - group + LANE_GAP, row.min.y),
        egui::vec2(MODE_PICKER_WIDTH, row.height()),
    );
    let mut picker_ui =
        ui.new_child(egui::UiBuilder::new().max_rect(picker_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
    widgets::dropdown(
        &mut picker_ui,
        "brush-dual-mode",
        tl!("Mode:"),
        &mut b.dual_brush.mode,
        &crate::brush_sections::DUAL_MODES,
        MODE_PICKER_WIDTH,
    );
}

/// The panel's title row: the name centred across the panel, the close button at the row's end.
/// Dragging the row is the one way to move the panel — the window itself is pinned (`movable(false)`)
/// so a drag that starts on a control, a slider or the curve graph never shifts the whole panel.
fn panel_title(ui: &mut egui::Ui, t: &Tokens, open: &mut bool, width: f32) {
    let bar = row_rect(ui, width, 22.0);
    let grab = ui.allocate_rect(bar, Sense::click_and_drag());
    if grab.dragged() {
        let delta = ui.ctx().input(|i| i.pointer.delta());
        let pos_id = egui::Id::new("brush-settings-pos");
        let pos = ui.ctx().data(|d| d.get_temp::<egui::Pos2>(pos_id)).unwrap_or(bar.left_top());
        ui.ctx().data_mut(|d| d.insert_temp(pos_id, pos + delta));
    }
    if grab.hovered() || grab.dragged() {
        ui.ctx().set_cursor_icon(if grab.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
    }
    let galley = ui.painter().layout_no_wrap(tl!("Brush Settings").to_string(), theme::medium(12.5), t.text);
    ui.painter().galley(egui::pos2(bar.center().x - galley.size().x / 2.0, bar.center().y - galley.size().y / 2.0), galley, t.text);
    let close = egui::Rect::from_center_size(egui::pos2(bar.right() - 10.0, bar.center().y), vec2(20.0, 20.0));
    let mut close_ui =
        ui.new_child(egui::UiBuilder::new().max_rect(close).layout(egui::Layout::left_to_right(egui::Align::Center)));
    close_ui.set_clip_rect(close_ui.clip_rect().union(bar));
    if icons::button(&mut close_ui, "x", 20.0, false, tl!("Close")).clicked() {
        *open = false;
    }
}

pub fn window(app: &mut PhotocraftApp, ctx: &egui::Context) {
    if !app.ui.panels.brush_settings {
        return;
    }
    let t = Tokens::get(ctx);
    let frame = egui::Frame::NONE
        .fill(t.card)
        .stroke(Stroke::new(1.0, t.card_border))
        .corner_radius(CornerRadius::same(t.radius_lg as u8))
        .shadow(egui::Shadow { offset: [0, 10], blur: 30, spread: 0, color: t.shadow })
        .inner_margin(egui::Margin::same(PANEL_PAD as i8));
    let canvas = app.last_canvas_rect;
    let mut open = true;
    // The panel's height is ours to keep, not the content's: a bottom grip pulls it shorter and
    // the controls scroll instead of pushing the panel back open (egui would otherwise let the
    // content grow the window and never shrink it again).
    let height_id = egui::Id::new("brush-settings-height");
    let panel_height = ctx
        .data(|d| d.get_temp::<f32>(height_id))
        .unwrap_or(DEFAULT_HEIGHT)
        .clamp(MIN_HEIGHT, (canvas.height() - 40.0).max(MIN_HEIGHT));
    // The window never moves by itself: only the title row (see `panel_title`) drags it, so a drag
    // on a slider, the curve graph or the preview strip stays inside the panel. Its position lives
    // in this context, clamped so the title row always stays reachable.
    let pos_id = egui::Id::new("brush-settings-pos");
    let outer_w = WIDTH + 20.0 + SCROLLBAR_WIDTH + SCROLLBAR_SHIFT;
    let default_pos = egui::pos2((canvas.right() - outer_w - 10.0).max(canvas.left() + 8.0), canvas.top() + 24.0);
    let stored = ctx.data(|d| d.get_temp::<egui::Pos2>(pos_id)).unwrap_or(default_pos);
    let pos = egui::pos2(
        stored.x.clamp(canvas.left() - outer_w + 90.0, canvas.right() - 90.0),
        stored.y.clamp(canvas.top(), canvas.bottom() - 40.0),
    );
    ctx.data_mut(|d| d.insert_temp(pos_id, pos));
    egui::Window::new(tl!("Brush Settings"))
        .id(egui::Id::new("brush-settings"))
        .title_bar(false)
        .movable(false)
        .resizable(false)
        .scroll(false)
        .fixed_size([outer_w, panel_height])
        .frame(frame)
        .current_pos(pos)
        .show(ctx, |ui| {
            // Fill the window's inner width rather than forcing WIDTH: the contents then end at the
            // panel's own margin on both sides instead of leaving a gutter on the right.
            // The vertical scroll area in the body reserves a bar's width from the parent ui, so
            // the available width came out 15 points short of the panel's content and the header
            // rows ended inside the right margin. Floating bars reserve nothing.
            ui.style_mut().spacing.scroll = egui::style::ScrollStyle::floating();
            // The body is the panel's own width: measuring it back from the layout picks up the
            // vertical bar's reserve (which comes and goes with the panel's height) and leaves the
            // contents ending inside the right margin by that much. One scroll bar width plus half a bar
            // is added to the right for the bar's gutter, so the bar no longer floats over the controls.
            let body = WIDTH + SCROLLBAR_WIDTH + SCROLLBAR_SHIFT;
            ui.set_width(body);
            ui.set_max_width(body);
            // No title and no brush-selection tab in the header: right-aligned, the colour
            // attribute's mode picker sits just left of the close button. The brush list itself
            // lives in the Brushes panel (the toolbar's brush button opens it).
            // Everything outside the controls (header, hairline, preview strip, its buttons) is
            // measured at the end of this frame and subtracted next frame, so the lane gets
            // exactly the space that's left and the panel keeps the height it was dragged to.
            let overhead_id = egui::Id::new("brush-settings-overhead");
            let overhead = ctx.data(|d| d.get_temp::<f32>(overhead_id)).unwrap_or(150.0);
            let full_height = ui.available_height();
            let lane_height = (full_height - overhead).clamp(120.0, 900.0);
            ctx.data_mut(|d| d.insert_temp(egui::Id::new("brush-settings-lane"), lane_height));
            let before = app.session.tools.brush.clone();
            let mut b = before.clone();
            // The title sits centred on the row, the close button at its end.
            panel_title(ui, &t, &mut open, body);
            ui.add_space(6.0);
            // The lane tabs lead the row; the blend mode picker and the panel menu end it, flush
            // with the panel's right edge so the margins match the left one's.
            lane_row(app, ui, &mut b, &mut open, body);
            commit_gesture(app, ui.ctx(), &before, &b);
            ui.add_space(6.0);
            {
                let hair = row_rect(ui, body, 1.0);
                ui.allocate_rect(hair, Sense::hover());
                ui.painter().line_segment([hair.left_center(), hair.right_center()], Stroke::new(1.0, t.separator));
            }
            ui.add_space(6.0);
            settings_tab(app, ui, body);
            let content_height = ui.min_rect().height();
            ctx.data_mut(|d| d.insert_temp(overhead_id, (content_height - lane_height).max(0.0)));
            // Grip along the bottom edge: drag it up to shorten the panel (the controls scroll
            // instead of pushing the panel back open).
            ui.add_space(2.0);
            let grip_rect = row_rect(ui, body, 10.0);
            let grip = ui.allocate_rect(grip_rect, egui::Sense::drag());
            if grip.hovered() || grip.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            }
            ui.painter().rect_filled(
                egui::Rect::from_center_size(grip_rect.center(), egui::vec2(56.0, 2.0)),
                1.0,
                if grip.hovered() || grip.dragged() { t.text } else { t.text_faint },
            );
            if grip.dragged() {
                let dy = ui.ctx().input(|i| i.pointer.delta().y);
                let next = (panel_height + dy).clamp(MIN_HEIGHT, (canvas.height() - 40.0).max(MIN_HEIGHT));
                ui.ctx().data_mut(|d| d.insert_temp(height_id, next));
            }
        });
    if !open {
        app.ui.panels.brush_settings = false;
    }
}

#[cfg(test)]
#[path = "brush_panel_tests.rs"]
mod tests;
