//! The quick-size row under the options bar of the Brush, Eraser and Smudge (owner, 2026-12-24):
//! one flat number per preset size, clicked to set the current tool's brush size directly.

use egui::accesskit::Role;
use egui::{Rect, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use serde_json::json;

use super::{
    QUICK_BRUSH_SIZES, QUICK_SIZE_ROW_H, options_bar_height, options_bar_height_for, quick_sizes_shown_for,
};
use crate::PhotocraftApp;
use crate::state::Tool;
use crate::theme::ThemeKind;

fn labels() -> Vec<String> {
    QUICK_BRUSH_SIZES.iter().map(|v| (*v as i64).to_string()).collect()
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

fn quick_button<'a>(h: &'a Harness<'_, PhotocraftApp>, label: &'a str) -> Option<egui_kittest::Node<'a>> {
    h.query_by_role_and_label(Role::Button, label)
}

fn selected_labels(h: &Harness<'_, PhotocraftApp>) -> Vec<String> {
    labels()
        .into_iter()
        .filter(|label| {
            quick_button(h, label)
                .is_some_and(|node| node.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True))
        })
        .collect()
}

/// The quick-size row opens for the Brush, Eraser and Smudge only, in both palette families.
#[test]
fn quick_sizes_show_for_brush_eraser_and_smudge_only() {
    for theme in [ThemeKind::ProMedium, ThemeKind::Classic] {
        for tool in [Tool::Brush, Tool::Eraser, Tool::Smudge] {
            let h = bar(tool, theme);
            for label in labels() {
                assert!(quick_button(&h, &label).is_some(), "{theme:?} {tool:?}: quick size {label}");
            }
        }
        for tool in [Tool::Pencil, Tool::MixerBrush, Tool::Blur, Tool::Sharpen, Tool::Move, Tool::Hand, Tool::CloneStamp] {
            let h = bar(tool, theme);
            for label in labels() {
                assert!(quick_button(&h, &label).is_none(), "{theme:?} {tool:?}: no quick size {label}");
            }
        }
    }
}

/// Clicking a number sets the live brush's size only, one journal entry, and keeps the preset.
#[test]
fn clicking_a_quick_size_sets_the_brush_size() {
    let mut h = bar(Tool::Brush, ThemeKind::ProMedium);
    h.state_mut().run("tools.setBrush", json!({"brush": {"size": 37, "opacity": 64, "hardness": 0.35}})).unwrap();
    h.state_mut().session.tools.current_preset = Some("Kept Preset".to_string());
    h.run_steps(2);
    let before = h.state().session.tools.brush.clone();
    let journal = h.state().session.journal.len();

    h.get_by_role_and_label(Role::Button, "100").click();
    h.run_steps(3);

    let after = &h.state().session.tools.brush;
    assert_eq!(after.size, 100.0);
    assert_eq!(after.opacity, before.opacity);
    assert_eq!(after.hardness, before.hardness);
    assert_eq!(after.mode, before.mode);
    assert_eq!(h.state().session.tools.current_preset.as_deref(), Some("Kept Preset"), "no preset is touched");
    assert_eq!(h.state().session.journal.len(), journal + 1, "one command for one click");
    assert_eq!(h.state().session.journal.last().unwrap().0, "tools.setBrush");
    assert_eq!(selected_labels(&h), vec!["100".to_string()]);
}

/// Clicking the size the brush already has changes nothing.
#[test]
fn clicking_the_current_size_is_a_no_op() {
    let mut h = bar(Tool::Brush, ThemeKind::ProMedium);
    h.state_mut().run("tools.setBrush", json!({"brush": {"size": 100}})).unwrap();
    h.run_steps(2);
    let journal = h.state().session.journal.len();
    h.get_by_role_and_label(Role::Button, "100").click();
    h.run_steps(3);
    assert_eq!(h.state().session.tools.brush.size, 100.0);
    assert_eq!(h.state().session.journal.len(), journal, "no command for an unchanged size");
}

/// The current size is highlighted when it is one of the presets; 337 is not one of them.
#[test]
fn quick_size_marks_the_current_size() {
    let mut h = bar(Tool::Brush, ThemeKind::ProMedium);
    h.state_mut().run("tools.setBrush", json!({"brush": {"size": 50}})).unwrap();
    h.run_steps(2);
    assert_eq!(selected_labels(&h), vec!["50".to_string()]);

    h.state_mut().run("tools.setBrush", json!({"brush": {"size": 337}})).unwrap();
    h.run_steps(2);
    assert!(selected_labels(&h).is_empty(), "337 is not a quick size");

    h.get_by_role_and_label(Role::Button, "150").click();
    h.run_steps(3);
    assert_eq!(selected_labels(&h), vec!["150".to_string()]);
    let field = h.query_all_by_role(Role::SpinButton).next().and_then(|n| n.accesskit_node().numeric_value());
    assert_eq!(field, Some(150.0), "the Size field follows the quick-size click");
}

/// Each tool keeps its own size: the quick sizes edit the active tool's brush only.
#[test]
fn quick_sizes_are_per_tool() {
    let mut h = bar(Tool::Brush, ThemeKind::ProMedium);
    h.get_by_role_and_label(Role::Button, "100").click();
    h.run_steps(3);
    assert_eq!(h.state().session.tools.brush.size, 100.0);

    h.state_mut().ui.tool = Tool::Eraser;
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "15").click();
    h.run_steps(3);
    assert_eq!(h.state().session.tools.brush.size, 15.0);

    h.state_mut().ui.tool = Tool::Brush;
    h.run_steps(2);
    assert_eq!(h.state().session.tools.brush.size, 100.0, "the Brush remembers its quick size");

    h.state_mut().ui.tool = Tool::Eraser;
    h.run_steps(2);
    assert_eq!(h.state().session.tools.brush.size, 15.0, "the Eraser remembers its quick size");
}

/// The active floating-bar slot receives the quick size within the same click frame.
#[test]
fn quick_size_updates_the_active_tool_slot() {
    let mut h = bar(Tool::Brush, ThemeKind::ProMedium);
    h.get_by_role_and_label(Role::Button, "300").click();
    h.run_steps(2);
    let slot = h.state().ui.tool_slots.brush[0].brush.as_ref().expect("the active Brush slot holds the live brush");
    assert_eq!(slot.size, 300.0);
}

/// The Eraser's Block mode has a fixed size: the row is shown disabled, like the Size field.
#[test]
fn eraser_block_mode_disables_quick_sizes() {
    let mut h = bar(Tool::Eraser, ThemeKind::ProMedium);
    h.state_mut().ui.tool_options.eraser_mode = "block".to_string();
    h.run_steps(2);
    let journal = h.state().session.journal.len();
    let size = h.state().session.tools.brush.size;
    for label in labels() {
        assert!(quick_button(&h, &label).is_some_and(|node| node.accesskit_node().is_disabled()), "Block mode disables {label}");
    }
    h.get_by_role_and_label(Role::Button, "100").click();
    h.run_steps(2);
    assert_eq!(h.state().session.tools.brush.size, size);
    assert_eq!(h.state().session.journal.len(), journal);

    h.state_mut().ui.tool_options.eraser_mode = "brush".to_string();
    h.run_steps(2);
    h.get_by_role_and_label(Role::Button, "100").click();
    h.run_steps(3);
    assert_eq!(h.state().session.tools.brush.size, 100.0);
}

/// Heights: only the three tools add the row; the narrow option trims the base as before.
#[test]
fn the_bar_height_grows_only_for_quick_size_tools() {
    for (pro, narrow, base) in [(true, false, 36.0), (true, true, 30.0), (false, false, 42.0), (false, true, 34.0)] {
        assert_eq!(options_bar_height(pro, narrow), base);
        for tool in [Tool::Brush, Tool::Eraser, Tool::Smudge] {
            assert_eq!(options_bar_height_for(tool, pro, narrow), base + QUICK_SIZE_ROW_H, "{tool:?} pro={pro} narrow={narrow}");
        }
        for tool in [Tool::Pencil, Tool::MixerBrush, Tool::Blur, Tool::Sharpen, Tool::Move, Tool::CloneStamp] {
            assert_eq!(options_bar_height_for(tool, pro, narrow), base, "{tool:?} pro={pro} narrow={narrow}");
        }
    }
    assert!(quick_sizes_shown_for(Tool::Brush, false, false, false));
    assert!(!quick_sizes_shown_for(Tool::Brush, true, false, false), "Free Transform replaces the bar");
    assert!(!quick_sizes_shown_for(Tool::Brush, false, true, false), "symmetry transform replaces the bar");
    assert!(!quick_sizes_shown_for(Tool::Brush, false, false, true), "distort controls replace the bar");
    assert!(!quick_sizes_shown_for(Tool::Move, false, false, false));
}

fn input_at_scale(screen: Rect) -> egui::RawInput {
    let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
    input.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(1.0);
    input
}

/// The docked options bar takes exactly the height the quick-size constants say.
#[test]
fn the_docked_options_bar_takes_the_quick_row_height() {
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

        app.ui.tool = Tool::Move;
        assert_eq!(run(&mut app), options_bar_height(pro, false), "{kind:?}: Move keeps the base bar");

        app.ui.tool = Tool::Brush;
        assert_eq!(run(&mut app), options_bar_height(pro, false) + QUICK_SIZE_ROW_H, "{kind:?}: Brush adds the quick row");

        app.session.execute("prefs.set", json!({"path": "workspace.enableNarrowOptionsBar", "value": true})).unwrap();
        app.ui.tool = Tool::Smudge;
        assert_eq!(run(&mut app), options_bar_height(pro, true) + QUICK_SIZE_ROW_H, "{kind:?}: Smudge narrow bar adds the quick row");
    }
}

/// The bars as pictures, for the eye: `PHOTOCRAFT_QUICK_SIZE_IMAGES=<dir>`, or the temp dir.
#[test]
#[ignore = "offscreen visual inspection; writes PNGs to PHOTOCRAFT_QUICK_SIZE_IMAGES or the temp directory"]
fn render_quick_size_bars_for_visual_inspection() {
    let out = std::env::var_os("PHOTOCRAFT_QUICK_SIZE_IMAGES")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("photocraft-quick-size"));
    std::fs::create_dir_all(&out).unwrap();
    for theme in [ThemeKind::ProMedium, ThemeKind::Classic] {
        for (tool, size) in [(Tool::Brush, 337.0), (Tool::Eraser, 100.0), (Tool::Smudge, 25.0)] {
            let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
            app.run("file.new", json!({"width": 80, "height": 80})).unwrap();
            app.ui.tool = Tool::Move;
            app.session.tools.brush.size = size;
            let mut h = Harness::builder()
                .with_size(vec2(1400.0, 120.0))
                .with_step_dt(1.0 / 60.0)
                .build_ui_state(|ui, app| crate::panels::options_bar(app, ui), app);
            PhotocraftApp::setup_context(&h.ctx, theme);
            h.state_mut().ui.tool = tool;
            h.run_steps(4);
            h.render().unwrap().save(out.join(format!("{theme:?}-{tool:?}-{}.png", size as i64))).unwrap();
        }
    }
}

/// The floating options bar card grows for the row, fits the numbers and shrinks back on Move.
#[test]
fn quick_sizes_fit_the_floating_options_bar() {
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
    h.state_mut().ui.tool = Tool::Brush;
    h.run_steps(3);

    let place = h.state().ui.panels.options_float.expect("the floating options bar");
    assert_eq!(place[3], options_bar_height_for(Tool::Brush, true, false));
    let card = Rect::from_min_size(pos2(place[0], place[1]), vec2(place[2], place[3]));
    let first = h.get_by_role_and_label(Role::Button, "1").rect();
    let last = h.get_by_role_and_label(Role::Button, "2000").rect();
    assert!(card.contains_rect(first) && card.contains_rect(last), "{card:?} must hold {first:?}..{last:?}");

    h.state_mut().ui.tool = Tool::Move;
    h.run_steps(2);
    let place = h.state().ui.panels.options_float.expect("the floating options bar");
    assert_eq!(place[3], options_bar_height_for(Tool::Move, true, false));
    assert!(quick_button(&h, "1").is_none());
}