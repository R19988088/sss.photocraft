//! The options bar has no quick-size row any more (owner, 2026-12-25): brush sizes are only in the
//! Brushes panel's fixed quick-size footer, so the bar keeps its base height for every tool.

use egui::accesskit::Role;
use egui::{Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use serde_json::json;

use super::options_bar_height;
use crate::PhotocraftApp;
use crate::state::Tool;
use crate::theme::ThemeKind;

fn size_labels() -> Vec<String> {
    super::super::brush_quick_sizes::QUICK_BRUSH_SIZES.iter().map(|v| (*v as i64).to_string()).collect()
}

fn bar(tool: Tool, theme: ThemeKind) -> Harness<'static, PhotocraftApp> {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 80, "height": 80})).unwrap();
    // The bar's fonts are installed after the first frame, so it starts on a tool without labels.
    app.ui.tool = Tool::Move;
    let mut h = Harness::builder()
        .with_size(vec2(1600.0, 320.0))
        .with_step_dt(1.0 / 60.0)
        .build_ui_state(|ui, app| crate::panels::options_bar(app, ui), app);
    PhotocraftApp::setup_context(&h.ctx, theme);
    h.state_mut().ui.tool = tool;
    h.run_steps(4);
    h
}

fn input_at_scale(screen: Rect) -> egui::RawInput {
    let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
    input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.0);
    input
}

/// Brush, Eraser and Smudge used to carry a quick-size row of number buttons; that row is gone.
#[test]
fn the_options_bar_shows_no_quick_size_buttons() {
    for tool in [Tool::Brush, Tool::Eraser, Tool::Smudge, Tool::Move] {
        let h = bar(tool, ThemeKind::ProMedium);
        for label in size_labels() {
            assert!(h.query_by_role_and_label(Role::Button, &label).is_none(), "{tool:?} still shows quick size {label}");
        }
    }
}

/// The docked bar takes exactly the base height for every tool, including Brush and Smudge.
#[test]
fn the_docked_options_bar_keeps_its_base_height() {
    for kind in [ThemeKind::ProMedium, ThemeKind::Classic] {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx, kind);
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1600.0, 900.0));
        let run = |app: &mut PhotocraftApp| {
            let mut top = 0.0;
            let mut out = ctx.run_ui(input_at_scale(screen), |ui| {
                crate::panels::options_bar(app, ui);
                top = ui.available_rect_before_wrap().top();
            });
            out.textures_delta.clear();
            top
        };
        let pro = crate::theme::Tokens::get(&ctx).pro;
        for tool in [Tool::Move, Tool::Brush, Tool::Eraser, Tool::Smudge] {
            app.ui.tool = tool;
            assert_eq!(run(&mut app), options_bar_height(pro, false), "{kind:?} {tool:?} normal");
            app.session.execute("prefs.set", json!({"path": "workspace.enableNarrowOptionsBar", "value": true})).unwrap();
            assert_eq!(run(&mut app), options_bar_height(pro, true), "{kind:?} {tool:?} narrow");
            app.session.execute("prefs.set", json!({"path": "workspace.enableNarrowOptionsBar", "value": false})).unwrap();
        }
    }
}

/// The floating options bar card also keeps the base height for Brush and Move alike.
#[test]
fn the_floating_options_bar_keeps_its_base_height() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 80, "height": 80})).unwrap();
    app.ui.tool = Tool::Move;
    app.ui.panels.options_float = Some([40.0, 80.0, 640.0, 34.0]);
    let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 700.0));
    let mut h = Harness::builder()
        .with_size(screen.size())
        .with_step_dt(1.0 / 60.0)
        .build_ui_state(move |ui, app| crate::panels::floats::show(app, ui, screen), app);
    PhotocraftApp::setup_context(&h.ctx, ThemeKind::ProMedium);
    let pro = crate::theme::Tokens::get(&h.ctx).pro;
    for tool in [Tool::Brush, Tool::Smudge, Tool::Move] {
        h.state_mut().ui.tool = tool;
        h.run_steps(3);
        let place = h.state().ui.panels.options_float.expect("the floating options bar");
        assert_eq!(place[3], options_bar_height(pro, false), "{tool:?}");
        assert!(h.query_by_role_and_label(Role::Button, "1").is_none());
    }
}