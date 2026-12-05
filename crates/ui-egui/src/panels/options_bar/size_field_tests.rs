//! The options bar's one Size control (2026-12-05): every paint tool that used the old round
//! preset chip (tip, number under it, chevron) now opens with the Brush's own "Size:" field, as
//! the Brush and the Eraser do. The chip is gone, with its Brush Preset picker entry; the picker
//! opens on the canvas's right-click, and the Brushes panel edits the same brush.

use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

use crate::PhotocraftApp;
use crate::state::Tool;

/// A size no default tip has, so the field is told apart from any other number on the bar.
const SIZE: f32 = 173.0;

fn bar(tool: Tool) -> Harness<'static, PhotocraftApp> {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 80, "height": 80})).unwrap();
    // The bar's fonts are installed after the first frame, so it starts on a tool without labels.
    app.ui.tool = Tool::Move;
    app.session.tools.brush.size = SIZE;
    let mut h = Harness::builder().with_size(vec2(1600.0, 300.0)).with_step_dt(1.0 / 60.0).build_ui_state(|ui, app| crate::panels::options_bar(app, ui), app);
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ProMedium);
    h.state_mut().ui.tool = tool;
    h.run_steps(4);
    h
}

/// Every tool that had the chip opens with the Size field, and no tool shows the chip.
#[test]
fn every_chip_tool_opens_with_the_size_field_instead() {
    let tools = [
        Tool::SpotHealing,
        Tool::Remove,
        Tool::Healing,
        Tool::CloneStamp,
        Tool::PatternStamp,
        Tool::HistoryBrush,
        Tool::ArtHistoryBrush,
        Tool::Dodge,
        Tool::Burn,
        Tool::Sponge,
        Tool::BackgroundEraser,
        Tool::ColorReplacement,
        Tool::QuickSelection,
        // Pencil had the chip as its only size control in the Pro theme.
        Tool::Pencil,
    ];
    for tool in tools {
        let h = bar(tool);
        assert!(h.query_all_by_label("Brush Preset picker").next().is_none(), "{tool:?}: the chip is gone");
        // The bar opens with the Size field: the first number on it is the live brush's size
        // (each tool syncs its own brush in, so the state is the truth it must match).
        let size = f64::from(h.state().session.tools.brush.size.round() as i64 as f32);
        let first = h.query_all_by_role(egui::accesskit::Role::SpinButton).next().map(|n| n.accesskit_node().numeric_value()).flatten();
        assert_eq!(first, Some(size), "{tool:?}: the bar opens with the Size field");
    }
}

/// The bars as pictures, for the eye: `PHOTOCRAFT_SIZE_FIELD_IMAGES=<dir>`, or the temp dir.
#[test]
#[ignore]
fn render_the_size_field_bars_for_visual_inspection() {
    let out = std::env::var_os("PHOTOCRAFT_SIZE_FIELD_IMAGES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("photocraft-size-field"));
    std::fs::create_dir_all(&out).unwrap();
    for tool in [Tool::SpotHealing, Tool::QuickSelection, Tool::Pencil] {
        let mut h = Harness::builder().with_size(vec2(1600.0, 900.0)).with_max_steps(64).build_eframe(|cc| {
            PhotocraftApp::setup_context(&cc.egui_ctx, crate::theme::ThemeKind::ProMedium);
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
            app.run("file.new", json!({"width": 1080, "height": 1080, "background": "white"})).unwrap();
            app.ui.tool = tool;
            app.session.tools.brush.size = SIZE;
            app
        });
        h.run_steps(8);
        h.render().unwrap().save(out.join(format!("{tool:?}-bar.png"))).unwrap();
    }
}
