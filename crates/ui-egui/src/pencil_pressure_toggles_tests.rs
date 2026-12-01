//! #11962: the Pencil's pressure toggles left the options bars in this build (the owner's trimmed
//! bars), but the Pencil's own brush still honours them through `tools.setBrush`.

use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

use crate::PhotocraftApp;
use crate::state::Tool;

fn bar() -> Harness<'static, PhotocraftApp> {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 200, "height": 100, "background": "white"})).unwrap();
    app.ui.tool = Tool::Pencil;
    let mut h = Harness::builder().with_size(vec2(1600.0, 300.0)).build_ui_state(|ui, app| crate::panels::options_bar(app, ui), app);
    PhotocraftApp::setup_context(&h.ctx, Default::default());
    h.run_steps(4);
    h
}

#[test]
fn the_pressure_toggles_are_gone_from_the_bar() {
    let h = bar();
    for label in ["Always use pressure for opacity", "Always use pressure for size", "Pressure for Size", "Pressure for Opacity"] {
        assert_eq!(h.query_all_by_label(label).count(), 0, "{label} still in the bar");
    }
}

/// Painted width at column `x` on the active layer, through the stroke's row band.
fn width(app: &PhotocraftApp, x: i32, y: i32) -> usize {
    let st = app.session.active().expect("a document");
    let layer = st.active_layer.expect("an active layer");
    let s = st.doc.layer(layer).and_then(|l| l.surface()).expect("a raster layer");
    (y - 20..=y + 20).filter(|yy| s.rgba(x, *yy)[3] > 0.5).count()
}

#[test]
fn pressure_for_size_narrows_a_low_pressure_pencil_stroke() {
    let mut h = bar();
    let app = h.state_mut();
    app.run("layer.new.layer", json!({})).unwrap();
    app.run("tools.setBrush", json!({"brush": {"size": 13.0, "pressureSize": true, "smoothing": {"amount": 0.0}}})).unwrap();
    app.run("paint.pencil", json!({"points": [[20.0, 50.0, 0.2], [30.0, 50.0, 0.2], [60.0, 50.0, 1.0]]})).unwrap();
    let (low, high) = (width(app, 22, 50), width(app, 58, 50));
    assert!(low < high, "pressure for size on: low-pressure {low} px, high-pressure {high} px");
    assert!((2..=4).contains(&low), "pressure for size on: the 0.2 stroke is about 3 px, got {low}");

    app.run("layer.new.layer", json!({})).unwrap();
    app.run("tools.setBrush", json!({"brush": {"pressureSize": false}})).unwrap();
    app.run("paint.pencil", json!({"points": [[20.0, 50.0, 0.2], [30.0, 50.0, 0.2], [60.0, 50.0, 1.0]]})).unwrap();
    let (low, high) = (width(app, 22, 50), width(app, 58, 50));
    assert_eq!((low, high), (13, 13), "pressure for size off: every dab is 13 px");
}
