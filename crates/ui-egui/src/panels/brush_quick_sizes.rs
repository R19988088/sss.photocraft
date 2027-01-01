//! Quick brush-size presets: the fixed-height grid at the bottom of the Brushes panel's two tabs
//! (Brushes | Frequently Used). Reads [`QUICK_BRUSH_SIZES`] and commits through the same
//! `tools.setBrush` gesture as the Size field.

use egui::{FontId, Response, Sense, Ui, vec2};
use photocraft_paint::BrushSettings;

use crate::PhotocraftApp;
use crate::theme::Tokens;

/// Quick brush-size presets, in display order (the screenshot's 23 sizes: 8 / 8 / 7 at the
/// Brushes panel's default width).
pub(crate) const QUICK_BRUSH_SIZES: [f32; 23] = [
    1.0, 2.0, 3.0, 5.0, 7.0, 10.0, 15.0, 20.0, 30.0, 40.0, 50.0, 65.0, 80.0, 100.0, 120.0, 150.0, 200.0, 300.0, 500.0, 800.0, 1000.0, 1500.0,
    2000.0,
];

// Brushes panel grid: fixed-height footer, bottom-anchored. Its height follows the panel's width
// only (columns wrap when narrow); stretching the panel vertically never changes it.
/// Padding above the divider line. Zero: the footer starts at the line itself, so the list above
/// is clipped right on the line instead of ending in a blank band that reads as an opaque cover.
pub(crate) const PANEL_PAD_TOP: f32 = 0.0;
/// Gap between the divider line and the first row.
pub(crate) const PANEL_DIVIDER_GAP: f32 = 6.0;
/// Padding under the last row. Zero: the panel's own bottom body margin already leaves the gap.
pub(crate) const PANEL_PAD_BOTTOM: f32 = 0.0;
/// One row's button height.
pub(crate) const PANEL_ROW_H: f32 = 24.0;
/// Vertical gap between rows.
pub(crate) const PANEL_ROW_GAP: f32 = 4.0;
/// Horizontal gap between cells.
pub(crate) const PANEL_COL_GAP: f32 = 4.0;
/// Narrowest a cell may be before the grid wraps to fewer columns.
const PANEL_MIN_CELL_W: f32 = 30.0;
/// Most columns; the default 290/300 pt dock fits 8 (3 rows: 8 / 8 / 7).
const PANEL_MAX_COLS: usize = 8;
const PANEL_FONT: f32 = 12.0;

/// Whether `current` (the live brush size) is the preset `value`: both rounded to whole pixels,
/// as the size fields show and store them.
pub(crate) fn is_selected(current: f32, value: f32) -> bool {
    current.round() == value.round()
}

/// Columns the Brushes panel grid uses at `width` points: 1..=[`PANEL_MAX_COLS`], fewer when
/// the room is too narrow for [`PANEL_MIN_CELL_W`] cells.
pub(crate) fn panel_cols(width: f32) -> usize {
    let w = if width.is_finite() { width.max(0.0) } else { 0.0 };
    let cols = ((w + PANEL_COL_GAP) / (PANEL_MIN_CELL_W + PANEL_COL_GAP)).floor();
    (cols as usize).clamp(1, PANEL_MAX_COLS)
}

/// Rows the grid needs at `width` points.
pub(crate) fn panel_rows(width: f32) -> usize {
    let cols = panel_cols(width);
    QUICK_BRUSH_SIZES.len().div_ceil(cols)
}

/// Fixed height of the Brushes panel's quick-size footer at `width` points, divider (1 pt)
/// included. Deliberately has no height parameter: the panel's height only ever changes the
/// list above it.
pub(crate) fn panel_grid_height(width: f32) -> f32 {
    let rows = panel_rows(width).max(1) as f32;
    PANEL_PAD_TOP + 1.0 + PANEL_DIVIDER_GAP + rows * PANEL_ROW_H + (rows - 1.0) * PANEL_ROW_GAP + PANEL_PAD_BOTTOM
}

/// Width one cell takes at `width` points: the columns share the row evenly.
pub(crate) fn panel_cell_width(width: f32) -> f32 {
    let cols = panel_cols(width) as f32;
    let w = if width.is_finite() { width.max(0.0) } else { 0.0 };
    ((w - (cols - 1.0) * PANEL_COL_GAP) / cols).max(1.0)
}

/// Paint the Brushes panel's quick-size grid at the pointer's current position and apply the
/// clicked size to the active tool's brush. `width` is the panel's inner width; the caller has
/// already reserved [`panel_grid_height`] points below the divider line (this draws the rows).
pub(crate) fn panel_grid(app: &mut PhotocraftApp, ui: &mut Ui, t: &Tokens, width: f32) {
    let before = app.session.tools.brush.clone();
    // The Eraser's Block mode has a fixed size; its Size field and options-bar buttons are
    // disabled the same way.
    let enabled = !crate::eraser_ui::block_mode(app, app.ui.tool);
    let current = before.size;
    let cols = panel_cols(width);
    let cell_w = panel_cell_width(width);
    let mut picked: Option<f32> = None;
    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
    for (index, row) in QUICK_BRUSH_SIZES.chunks(cols).enumerate() {
        if index > 0 {
            ui.add_space(PANEL_ROW_GAP);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = PANEL_COL_GAP;
            for &v in row {
                let selected = is_selected(current, v);
                let response = panel_cell(ui, t, v, selected, enabled, cell_w);
                let response = response.on_hover_text(format!("{}: {} px", tl!("Size"), v as i64));
                if response.clicked() && enabled {
                    picked = Some(v);
                }
            }
        });
    }
    if let Some(v) = picked
        && (before.size - v).abs() > f32::EPSILON
    {
        let mut after = before.clone();
        after.size = v;
        commit_size(app, ui.ctx(), &before, &after);
    }
}

/// Commit a quick-size pick exactly like an edit of the Size field: one `tools.setBrush`
/// gesture and the live tool slot / active favorite kept in step in the same frame.
fn commit_size(app: &mut PhotocraftApp, ctx: &egui::Context, before: &BrushSettings, after: &BrushSettings) {
    crate::brush_panel::commit_gesture(app, ctx, before, after);
    crate::tool_slots::capture_live(app);
    crate::brushes_tab::capture_active_favorite(app);
}

/// One cell of the Brushes panel grid: a flat number across its whole cell; only the selected
/// size and hover take a background (matching the options bar's flat row).
fn panel_cell(ui: &mut Ui, t: &Tokens, value: f32, selected: bool, enabled: bool, width: f32) -> Response {
    let label = (value as i64).to_string();
    let font = FontId::proportional(PANEL_FONT);
    let idle = if enabled { t.text_faint } else { t.text_faint.gamma_multiply(0.45) };
    let (rect, response) = ui.allocate_exact_size(vec2(width, PANEL_ROW_H), Sense::click());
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
    let galley = ui.painter().layout_no_wrap(label, font, color);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    response
}