//! The view controls at the end of the status bar overlay the canvas without reserving space.
//! The owner removed the information group at the reading start (its zoom field moved up to the
//! title bar, `title_zoom_tests`), so only Fit, job progress, the render path and error messages
//! remain.

use egui::{Rect, vec2};
use egui_kittest::{Harness, kittest::Queryable};
use serde_json::json;

use crate::PhotocraftApp;
use crate::theme::{ThemeKind, Tokens};

const SIZE: egui::Vec2 = vec2(900.0, 200.0);

fn layout_id() -> egui::Id {
    egui::Id::new("status-bar-test-layout")
}

fn harness(kind: ThemeKind) -> Harness<'static, PhotocraftApp> {
    harness_with_size(kind, SIZE)
}

fn harness_with_size(kind: ThemeKind, size: egui::Vec2) -> Harness<'static, PhotocraftApp> {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 1080, "height": 1080, "resolution": 72, "background": "white"})).unwrap();
    app.sync_views();
    let mut h = Harness::builder().with_size(size).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            // The first frame runs before `setup_context` installs the theme's fonts.
            if ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                let bounds = ui.max_rect();
                let before = ui.available_rect_before_wrap();
                crate::panels::status_bar(app, ui);
                let after = ui.available_rect_before_wrap();
                ui.ctx().data_mut(|d| d.insert_temp(layout_id(), (bounds, before, after)));
            }
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, kind);
    h.run_steps(3);
    h
}

#[test]
fn status_controls_overlay_the_bottom_without_reserving_space() {
    for kind in ThemeKind::ALL {
        let h = harness(kind);
        let t = Tokens::for_kind(kind);
        let (bar_h, control_h) = crate::panels::status_bar_heights(&t);
        let margin = (bar_h - control_h) / 2.0;
        assert!(margin >= 3.0, "{kind:?}: margin {margin}");
        let (bounds, before, after) = h.ctx.data(|d| d.get_temp::<(Rect, Rect, Rect)>(layout_id())).unwrap();
        assert_eq!(before, after, "{kind:?}: overlays must not reduce the canvas area");
        // The information group at the reading start is gone, with its zoom field.
        assert!(h.ctx.memory(|m| m.area_rect(egui::Id::new("status_bar_info"))).is_none(), "{kind:?}");
        assert!(h.query_by_role(egui::accesskit::Role::SpinButton).is_none(), "{kind:?}: no zoom here any more");
        // Pro (Photoshop) has no Fit button in the status bar.
        if t.pro {
            assert!(h.query_by_label("Fit").is_none(), "{kind:?}");
            continue;
        }
        let actions = h.ctx.memory(|m| m.area_rect(egui::Id::new("status_bar_actions"))).unwrap();
        let fit = h.get_by_label("Fit").rect();
        let bottom_gap = 6.0 + if h.state().ui.view.shows_scrollbars() { crate::scrollbars::THICKNESS } else { 0.0 };
        assert!((actions.right() - (bounds.right() - 10.0)).abs() < 0.51, "{kind:?}: {actions:?}");
        assert!((actions.bottom() - (bounds.bottom() - bottom_gap)).abs() < 0.51, "{kind:?}: {actions:?}");
        assert!((actions.height() - bar_h).abs() < 0.51, "{kind:?}: {actions:?}");
        assert!(actions.shrink2(vec2(0.0, margin - 0.5)).contains_rect(fit), "{kind:?}: actions {actions:?}, Fit {fit:?}");
        assert!((fit.center().y - actions.center().y).abs() < 0.51, "{kind:?}: actions {actions:?}, Fit {fit:?}");
        assert!((fit.height() - control_h).abs() < 0.01, "{kind:?}: Fit {fit:?}");
    }
}

/// A bar with nothing to say is not drawn: an empty frame at the corner reads as a stray grey
/// chip over the canvas. Pro has no Fit, so an open document alone gives the bar nothing.
#[test]
fn a_bar_with_nothing_to_say_is_not_drawn() {
    let h = harness(ThemeKind::ProMedium);
    assert!(
        h.ctx.memory(|m| m.area_rect(egui::Id::new("status_bar_actions"))).is_none(),
        "an empty status bar must leave no frame in the canvas's corner"
    );
}

#[test]
fn a_narrow_status_bar_keeps_fit_clickable_in_both_directions() {
    for direction in [crate::direction::Dir::Ltr, crate::direction::Dir::Rtl] {
        let _direction = crate::direction::direction_scope(direction);
        let mut h = harness_with_size(ThemeKind::Studio, vec2(350.0, 200.0));
        h.state_mut().ui.views[0].fit_pending = false;
        h.run_steps(2);
        h.get_by_label("Fit").click();
        h.run_steps(2);
        assert!(h.state().ui.views[0].fit_pending, "{direction:?}: Fit must stay clickable");
    }
}

#[test]
fn status_overlay_preserves_canvas_bounds_and_fit_does_not_paint() {
    let mut h = Harness::builder().with_size(vec2(1400.0, 900.0)).with_max_steps(64).build_eframe(|cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, ThemeKind::Studio);
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.run("prefs.set", json!({"path": "interface.theme", "value": ThemeKind::Studio.id()})).unwrap();
        app.ui.theme = ThemeKind::Studio;
        app.run("file.new", json!({"width": 1080, "height": 1080, "background": "white"})).unwrap();
        app.ui.tool = crate::state::Tool::Brush;
        app
    });
    h.run_steps(8);
    let canvas = h.state().last_canvas_rect;
    h.state_mut().ui.panels.status_bar = false;
    h.run_steps(3);
    assert_eq!(h.state().last_canvas_rect, canvas, "hiding overlays must not resize the canvas");
    h.state_mut().ui.panels.status_bar = true;
    h.state_mut().ui.views[0].zoom = 8.0;
    h.run_steps(3);
    assert_eq!(h.state().last_canvas_rect, canvas);
    let revision = h.state().session.active().unwrap().revision;
    h.get_by_label("Fit").click();
    h.run_steps(3);
    assert!(h.state().ui.views[0].zoom < 8.0, "Fit still fits the document into the full canvas");
    assert!(!h.state().ui.views[0].fit_pending);
    assert_eq!(h.state().session.active().unwrap().revision, revision, "clicking the overlay must not paint through it");
}

/// #5016: toggling appearance between dark and light with default settings preserves the Pro
/// layout and does not make a Fit button appear.
#[test]
fn appearance_toggle_preserves_pro_layout_and_has_no_fit_button() {
    let mut h = harness(ThemeKind::ProMedium);
    assert!(h.query_by_label("Fit").is_none());
    assert!(Tokens::get(&h.ctx).pro);

    // Switch to Light mode (top-bar appearance button).
    let ctx = h.ctx.clone();
    crate::prefs_ui::cycle_appearance(h.state_mut(), &ctx);
    if h.state().session.prefs().interface.appearance_mode == photocraft_engine::prefs::AppearanceMode::Auto {
        crate::prefs_ui::cycle_appearance(h.state_mut(), &ctx);
    }
    crate::prefs_ui::tick(h.state_mut(), &ctx);
    h.run_steps(3);
    assert_eq!(h.state().session.prefs().interface.appearance_mode, photocraft_engine::prefs::AppearanceMode::Light);
    assert_eq!(h.state().ui.theme, ThemeKind::ProLight);
    assert!(Tokens::get(&h.ctx).pro);
    assert!(h.query_by_label("Fit").is_none(), "Fit button must not appear in light mode (#5016)");
}
