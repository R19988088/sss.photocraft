//! The card the rail brings a panel out in is the dock's own panel, not a little window of its
//! own: the strip with the panel's name and the grip, no title bar, and no × — the rail's icon is
//! what opens and closes it, so a button beside the name would be a second way to do one thing.

use egui::{Rect, vec2};
use egui_kittest::{Harness, kittest::Queryable};
use serde_json::json;

use crate::PhotocraftApp;
use crate::theme::ThemeKind;

#[test]
fn the_card_the_rail_floats_a_panel_in_wears_the_docks_strip_and_no_close_button() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 1080, "height": 1080, "background": "white"})).unwrap();
    app.ui.panels.panel_float = Some(([0.0; 4], "history".to_owned()));
    let mut h = Harness::builder().with_size(vec2(900.0, 720.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            // The first frame runs before `setup_context` installs the theme's fonts.
            if ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                crate::panels::floats::show(app, ui, ui.max_rect());
            }
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, ThemeKind::ProMedium);
    h.run_steps(3);

    let id = egui::Id::new(("panel-card", "history")).with("chrome");
    let (rect, strip, tab) = h.ctx.data(|d| d.get_temp::<(Rect, Rect, Rect)>(id)).expect("the card is drawn");
    let t = crate::theme::Tokens::get(&h.ctx);
    assert_eq!(strip, Rect::from_min_size(rect.min, vec2(rect.width(), crate::panel_docking::tab_strip_height(t.pro))), "the strip is the card's own top row, with no title bar above it");
    assert_eq!(tab.top(), strip.top(), "the tab sits in the strip");
    assert!(tab.width() > 20.0 && tab.right() <= strip.right(), "the tab starts at the card's edge: {tab:?} of {strip:?}");
    // The name is drawn in the strip (a galley, not a widget); the × that used to close the card is
    // gone with the title row, and nothing replaces it.
    assert!(h.query_by_label("x").is_none(), "no close button on the card");
    assert!(h.query_by_label("Close").is_none(), "no close label on the card");
}

/// Run explicitly to inspect the card in the real window; writes PNGs to
/// `PHOTOCRAFT_PANEL_CARD_IMAGES` or the temp directory.
#[test]
#[ignore = "offscreen visual inspection; writes PNGs to PHOTOCRAFT_PANEL_CARD_IMAGES or the temp directory"]
fn render_the_panel_card_for_visual_inspection() {
    let out = std::env::var_os("PHOTOCRAFT_PANEL_CARD_IMAGES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("photocraft-panel-card"));
    std::fs::create_dir_all(&out).unwrap();
    for theme in [ThemeKind::ProMedium, ThemeKind::Studio] {
        let mut h = Harness::builder().with_size(vec2(1600.0, 900.0)).with_max_steps(64).build_eframe(|cc| {
            PhotocraftApp::setup_context(&cc.egui_ctx, theme);
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
            app.run("prefs.set", json!({"path": "interface.theme", "value": theme.id()})).unwrap();
            app.ui.theme = theme;
            app.run("file.new", json!({"width": 1080, "height": 1080, "background": "white"})).unwrap();
            app.ui.panels.panel_float = Some(([420.0, 150.0, 320.0, 460.0], "history".to_owned()));
            app
        });
        h.run_steps(8);
        h.render().unwrap().save(out.join(format!("{theme:?}-panel-card.png"))).unwrap();
    }
}

/// A card pushed past the window's end corner is clamped inside it, as every palette.
#[test]
fn a_dragged_card_keeps_its_place_in_the_window() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 1080, "height": 1080, "background": "white"})).unwrap();
    // Pushed past the window's end corner: the card is clamped inside it, as every palette.
    app.ui.panels.panel_float = Some(([10_000.0, 10_000.0, 320.0, 460.0], "history".to_owned()));
    let mut h = Harness::builder().with_size(vec2(900.0, 720.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            if ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                crate::panels::floats::show(app, ui, ui.max_rect());
            }
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, ThemeKind::ProMedium);
    h.run_steps(3);
    let (place, panel) = h.state().ui.panels.panel_float.clone().expect("the card is still up");
    assert_eq!(panel, "history");
    assert!(place[0] + place[2] <= 900.0 + 0.5, "the card stays inside the window: {place:?}");
    assert!(place[1] + place[3] <= 720.0 + 0.5, "the card stays inside the window: {place:?}");
}
