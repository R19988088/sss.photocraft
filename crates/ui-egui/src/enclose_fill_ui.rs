//! Enclose & Fill (包围填充, ported from GrazySAI): a freehand lasso whose interior is filled up
//! to the line art found under the outline. The gesture is an ordinary
//! [`Drag`](crate::canvas::Drag) of [`Tool::EncloseFill`]: the press starts it, moves append
//! points every 4 document pixels, and the release runs `paint.encloseFill` with the options bar's
//! settings. While dragging, the outline is shown as a closed solid path.

use crate::PhotocraftApp;
use crate::canvas::{Drag, ViewXform, paint_target};

/// Shows the outline being drawn (closed back to its first point, the way the release fills it).
pub(crate) fn draw(_app: &PhotocraftApp, painter: &egui::Painter, xf: &ViewXform, d: &Drag) {
    if d.points.len() < 2 {
        return;
    }
    // On pixel centres, so a 1 pt line stays crisp wherever the canvas sits.
    let pts: Vec<egui::Pos2> = d.points.iter().map(|p| xf.to_screen(p[0] as f32, p[1] as f32).round() + egui::vec2(0.5, 0.5)).collect();
    crate::tool_feedback::draw_solid_path(painter, &pts, true);
}

/// Fills the enclosed area on release: `paint.encloseFill` with the options bar's tolerance, gap
/// closing, area scale, anti-alias, opacity, unfilled-only, erase and All Layers settings.
pub(crate) fn commit(app: &mut PhotocraftApp, d: &Drag) {
    let points: Vec<[f64; 2]> = d.points.iter().map(|p| [p[0], p[1]]).collect();
    if points.len() < 3 {
        return;
    }
    let o = app.ui.tool_options.clone();
    let params = serde_json::json!({
        "points": points,
        "tolerance": o.enclose_tolerance,
        "closeGap": o.enclose_close_gap,
        "areaScale": o.enclose_area_scale,
        "antiAlias": o.enclose_anti_alias,
        "opacity": o.enclose_opacity,
        "erase": o.enclose_erase || d.transparent,
        "unfilledOnly": o.enclose_unfilled_only,
        "sampleAllLayers": o.sample_all.enclose_fill,
        "target": paint_target(app),
    });
    let mut params = params;
    if let Some(h) = crate::fill_halftone_ui::halftone_param(app, crate::state::Tool::EncloseFill) {
        params["halftone"] = h;
    }
    if let Err(e) = app.run("paint.encloseFill", params) {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}