//! #11813: the Brush options-bar controls carry the reference application's tooltips (also their
//! accessible descriptions), and the Eraser keeps today's texts. The owner's trimmed bars hide
//! Flow, Smoothing and the pressure switches, and the Brush Settings toggle has moved to the title
//! bar, so none of those are in the bar any more.

use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

use crate::PhotocraftApp;
use crate::state::Tool;
use crate::theme::ThemeKind;

fn bar(tool: Tool) -> Harness<'static, PhotocraftApp> {
    bar_in(tool, ThemeKind::ProMedium)
}

fn bar_in(tool: Tool, theme: ThemeKind) -> Harness<'static, PhotocraftApp> {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 80, "height": 80})).unwrap();
    app.ui.tool = tool;
    let mut h = Harness::builder().with_size(vec2(1600.0, 300.0)).build_ui_state(|ui, app| crate::panels::options_bar(app, ui), app);
    PhotocraftApp::setup_context(&h.ctx, theme);
    h.run_steps(4);
    h
}

/// The descriptions of the widgets labelled `label`, or, for the controls a caption names (Mode
/// and the fields), of every control of that kind.
fn descriptions(h: &Harness<'static, PhotocraftApp>, label: &str) -> Vec<String> {
    let of = |n: egui_kittest::Node<'_>| n.accesskit_node().description().map(|d| d.to_string());
    if label == "Mode" {
        return h.query_all_by_role(egui::accesskit::Role::ComboBox).filter_map(of).collect();
    }
    // The fields too are named by the caption before them.
    if ["Opacity", "Size", "Hardness"].contains(&label) {
        return h.query_all_by_role(egui::accesskit::Role::SpinButton).filter_map(of).collect();
    }
    h.query_all_by_label(label).filter_map(of).collect()
}

const BRUSH: [(&str, &str); 3] = [
    ("Mode", "Painting Mode"),
    ("Opacity", "Set opacity for stroke"),
    ("Set painting symmetry options", "Set symmetry options for Painting"),
];

#[test]
fn the_brush_controls_have_the_reference_tooltips() {
    let h = bar(Tool::Brush);
    for (label, tip) in BRUSH {
        let found = descriptions(&h, label);
        assert!(found.iter().any(|d| d == tip), "{label}: {found:?}");
    }
}

#[test]
fn the_eraser_keeps_its_texts() {
    let h = bar(Tool::Eraser);
    for (label, tip) in BRUSH {
        assert!(!descriptions(&h, label).iter().any(|d| d == tip), "{label} changed on the Eraser");
    }
}

/// The non-Pro themes' Brush bar: the same texts where it has the same controls.
const BRUSH_CLASSIC: [(&str, &str); 2] = [("Mode", "Painting Mode"), ("Opacity", "Set opacity for stroke")];

#[test]
fn the_brush_has_the_reference_tooltips_in_other_themes_too() {
    let h = bar_in(Tool::Brush, ThemeKind::Classic);
    for (label, tip) in BRUSH_CLASSIC {
        let found = descriptions(&h, label);
        assert!(found.iter().any(|d| d == tip), "{label}: {found:?}");
    }
    let h = bar_in(Tool::Eraser, ThemeKind::Classic);
    for (label, tip) in BRUSH_CLASSIC {
        assert!(!descriptions(&h, label).iter().any(|d| d == tip), "{label} changed on the Eraser");
    }
}

/// The owner's layout: the Size field first, Mode after it (the Brush Settings toggle left the bar
/// for the title bar, and the hidden Flow and Smoothing fields are gone).
#[test]
fn the_brush_bar_starts_with_the_size_field_and_mode() {
    for tool in [Tool::Brush, Tool::Eraser] {
        for theme in [ThemeKind::ProMedium, ThemeKind::Classic] {
            let h = bar_in(tool, theme);
            let first = h
                .get_all_by_role(egui::accesskit::Role::SpinButton)
                .map(|n| (n.rect(), n.accesskit_node().label().map(|l| l.to_string())))
                .min_by(|a, b| a.0.left().total_cmp(&b.0.left()))
                .expect("a field in the bar");
            assert!(first.1.as_deref().is_some_and(|l| l.starts_with("Size")), "{tool:?}/{theme:?}: the Size field comes first");
            let modes: Vec<_> = h.get_all_by_role(egui::accesskit::Role::ComboBox).map(|n| n.rect()).collect();
            assert!(!modes.is_empty(), "{tool:?}/{theme:?}: the Mode dropdown");
            assert!(modes.iter().all(|m| first.0.right() <= m.left()), "{tool:?}/{theme:?}: Size {first:?} comes before {modes:?}");
        }
    }
}
