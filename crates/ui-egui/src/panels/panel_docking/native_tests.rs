//! Panel floats are cards inside the editor window, not OS windows.
//!
//! Floating a panel must not create a second viewport: that was the source of the canvas stutter
//! the brush options bar's in-window model avoids.

use super::*;
use egui::vec2;
use egui_kittest::Harness;

fn app_with_document() -> PhotocraftApp {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
    app.run("file.new", json!({"width": 64, "height": 48})).unwrap();
    app
}

fn lay(app: &PhotocraftApp) -> &Layout<String> {
    &app.ui.docking.as_ref().expect("a customized workspace").layout
}

fn harness(app: PhotocraftApp) -> Harness<'static, PhotocraftApp> {
    let mut ready = false;
    let mut h = Harness::builder().with_size(vec2(1280.0, 800.0)).with_step_dt(1.0 / 60.0).build_ui_state(
        move |ui, app: &mut PhotocraftApp| {
            if !ready {
                PhotocraftApp::setup_context(ui.ctx(), crate::theme::ThemeKind::ProMedium);
                ready = true;
                return;
            }
            crate::panels::dock_area(app, ui);
            egui::CentralPanel::default().show(ui, |_| {});
        },
        app,
    );
    h.run_steps(2);
    h
}

#[test]
fn a_floating_panel_is_drawn_in_the_main_window_and_has_no_viewport() {
    let mut app = app_with_document();
    app.run("window.panel.float", json!({"panel": "info"})).unwrap();
    let h = harness(app);
    let window = lay(h.state()).floating.iter().find(|window| window.contains(&"info".to_owned())).expect("the Info float").clone();
    let layer = craft_ui::docking::DockArea::<String>::floating_layer(area_id(), &window).expect("the in-window floating layer");
    assert!(h.ctx.memory(|memory| memory.area_rect(layer.id)).is_some(), "the card is drawn in the main window");
    assert!(native_viewports(h.state(), &h.ctx).is_empty(), "no panel gets an OS viewport");
}

#[test]
fn window_command_floats_in_the_main_window() {
    let mut app = app_with_document();
    app.run("window.panel.window", json!({"panel": "adjustments"})).unwrap();
    let h = harness(app);
    assert!(lay(h.state()).floating.iter().any(|window| window.contains(&"adjustments".to_owned())), "the panel floats");
    assert!(native_viewports(h.state(), &h.ctx).is_empty(), "but never as an OS window");
}
