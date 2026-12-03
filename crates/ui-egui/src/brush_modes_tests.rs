//! The Brush's two mode switches (the History Brush and the Color Replacement folded into the
//! Brush): two independent buttons at the right of the Brush's options bar, and the stroke each
//! switch, or both, sends.

use egui::{Modifiers, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

use crate::PhotocraftApp;
use crate::canvas::{ToolEvent, tool_event};
use crate::state::Tool;
use crate::theme::ThemeKind;

/// An 80×40 document, red on the left half and blue on the right, foreground green, with the
/// Brush picked (20 px, hard, no smoothing).
fn app() -> PhotocraftApp {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 80, "height": 40, "background": "#ff0000"})).unwrap();
    app.run("select.rect", json!({"x": 40, "y": 0, "width": 40, "height": 40})).unwrap();
    app.run("edit.fill", json!({"color": "#0000ff"})).unwrap();
    app.run("select.deselect", json!({})).unwrap();
    app.run("tools.setColors", json!({"foreground": "#00ff00"})).unwrap();
    app.ui.tool = Tool::Brush;
    crate::paint_mouse::sync_tool_brush(&mut app);
    app.run("tools.setBrush", json!({"brush": {"size": 20, "hardness": 1.0, "pressureSize": false, "smoothing": {"amount": 0.0}}})).unwrap();
    app
}

fn drag(app: &mut PhotocraftApp, pts: &[(f64, f64)]) {
    let m = Modifiers::NONE;
    let (x, y) = pts[0];
    tool_event(app, ToolEvent::Down { x, y, pressure: 1.0 }, m);
    for &(x, y) in &pts[1..] {
        tool_event(app, ToolEvent::Move { x, y, pressure: 1.0 }, m);
    }
    let &(x, y) = pts.last().unwrap();
    tool_event(app, ToolEvent::Up { x, y }, m);
    assert!(!app.ui.status_error, "{}", app.ui.status);
}

fn rgba(app: &PhotocraftApp, x: i32, y: i32) -> [f32; 4] {
    let st = app.session.active().unwrap();
    st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().rgba(x, y)
}

fn last_command(app: &PhotocraftApp) -> String {
    app.session.journal.last().map(|(id, _)| id.clone()).unwrap_or_default()
}

#[test]
fn the_two_switches_toggle_independently() {
    let app = app();
    let mut h = Harness::builder().with_size(vec2(1600.0, 300.0)).build_ui_state(|ui, app| crate::panels::options_bar(app, ui), app);
    PhotocraftApp::setup_context(&h.ctx, ThemeKind::ProMedium);
    h.run_steps(4);
    let options = |h: &Harness<'static, PhotocraftApp>| (h.state().ui.tool_options.brush_history_mode, h.state().ui.tool_options.brush_replace_mode);
    h.get_by_label("History Brush").click();
    h.run_steps(2);
    assert_eq!(options(&h), (true, false));
    h.get_by_label("Color Replacement").click();
    h.run_steps(2);
    assert_eq!(options(&h), (true, true), "the two switches are independent and can both be on");
    // Turning one off leaves the other on.
    h.get_by_label("History Brush").click();
    h.run_steps(2);
    assert_eq!(options(&h), (false, true));
}

#[test]
fn a_mode_adds_its_options_to_the_right_without_moving_the_brush_controls() {
    let app = app();
    let mut h = Harness::builder().with_size(vec2(1600.0, 300.0)).build_ui_state(|ui, app| crate::panels::options_bar(app, ui), app);
    PhotocraftApp::setup_context(&h.ctx, ThemeKind::ProMedium);
    h.run_steps(4);
    let size_before = h.get_by_label("Size:").rect();
    let mode_before = h.get_by_label("Mode:").rect();
    let opacity_before = h.get_by_label("Opacity:").rect();
    h.get_by_label("Color Replacement").click();
    h.run_steps(2);
    assert!(h.state().ui.tool_options.brush_replace_mode);
    // The Brush's own Size and Opacity stay exactly where they were: the replacement's options
    // are appended past the switches, not put in the Mode's place.
    let size_after = h.get_by_label("Size:").rect();
    let mode_after = h.get_by_label("Mode:").rect();
    let opacity_after = h.get_by_label("Opacity:").rect();
    assert!((size_after.left() - size_before.left()).abs() < 0.5, "Size moved from {size_before:?} to {size_after:?}");
    assert!((mode_after.left() - mode_before.left()).abs() < 0.5, "Mode moved from {mode_before:?} to {mode_after:?}");
    assert!((opacity_after.left() - opacity_before.left()).abs() < 0.5, "Opacity moved from {opacity_before:?} to {opacity_after:?}");
    let switch = h.get_by_label("Color Replacement").rect();
    let tolerance = h.get_by_label("Tolerance:").rect();
    assert!(tolerance.left() > switch.right(), "the replacement options start right of the switch ({switch:?} then {tolerance:?})");
}

#[test]
fn the_history_switch_paints_from_the_history_source() {
    let mut app = app();
    app.ui.tool_options.brush_history_mode = true;
    drag(&mut app, &[(10.0, 20.0), (30.0, 20.0)]);
    assert_eq!(last_command(&app), "paint.historyBrush");
}

#[test]
fn the_color_replacement_switch_recolours_the_colours_the_stroke_starts_on() {
    let mut app = app();
    app.ui.tool_options.brush_replace_mode = true;
    drag(&mut app, &[(10.0, 20.0), (30.0, 20.0)]);
    assert_eq!(last_command(&app), "paint.colorReplacement");
    // Red took the foreground's green hue (Color mode keeps its luminosity).
    let c = rgba(&app, 20, 20);
    assert!(c[1] > c[0] + 0.05 && c[1] > c[2] + 0.05, "{c:?}");
}

#[test]
fn both_switches_restore_the_history_source_through_the_replacement() {
    let mut app = app();
    app.ui.tool_options.brush_history_mode = true;
    app.ui.tool_options.brush_replace_mode = true;
    // The opening state is the red document; the stroke starts on the blue half, so only blue
    // matches and comes back as the red source's hue.
    drag(&mut app, &[(50.0, 20.0), (70.0, 20.0)]);
    assert_eq!(last_command(&app), "paint.historyReplace");
    let c = rgba(&app, 60, 20);
    assert!(c[0] > c[2], "the red source replaced the blue {c:?}");
    let red = rgba(&app, 20, 20);
    assert!(red[0] > red[2], "red is outside the tolerance and untouched {red:?}");
}

#[test]
fn reset_tool_turns_the_switches_off() {
    let mut app = app();
    app.ui.tool_options.brush_history_mode = true;
    app.ui.tool_options.brush_replace_mode = true;
    app.ui.tool_options.cr_tolerance = 80.0;
    crate::menus::invoke(&mut app, &egui::Context::default(), "tool.reset", json!({})).unwrap();
    assert!(!app.ui.tool_options.brush_history_mode);
    assert!(!app.ui.tool_options.brush_replace_mode);
    assert_eq!(app.ui.tool_options.cr_tolerance, 30.0, "the replacement settings reset with the switches");
}
