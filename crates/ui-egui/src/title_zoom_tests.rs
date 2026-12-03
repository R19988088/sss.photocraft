//! The zoom field at the title bar's far end: same field and typed-entry rules as the old
//! status-bar one (scrubbed with the mouse, typing held until Enter, Esc drops it), now beside
//! the window buttons.

use egui::{pos2, vec2};
use egui_kittest::{Harness, kittest::Queryable};
use serde_json::json;

use crate::PhotocraftApp;
use crate::theme::ThemeKind;

const SIZE: egui::Vec2 = vec2(900.0, 200.0);

fn harness(kind: ThemeKind) -> Harness<'static, PhotocraftApp> {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 1080, "height": 1080, "resolution": 72, "background": "white"})).unwrap();
    app.sync_views();
    let mut h = Harness::builder().with_size(SIZE).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            // The first frame runs before `setup_context` installs the theme's fonts.
            if ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                crate::panels::title_bar(app, ui);
            }
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, kind);
    h.run_steps(3);
    h
}

#[test]
fn the_zoom_field_sits_at_the_title_bars_far_end() {
    for kind in [ThemeKind::ProMedium, ThemeKind::Studio] {
        let h = harness(kind);
        let field = h.get_by_role(egui::accesskit::Role::SpinButton).rect();
        assert!(field.center().y < 40.0, "{kind:?}: the title bar's row, not the canvas: {field:?}");
        assert!(field.left() > SIZE.x / 2.0, "{kind:?}: at the far end: {field:?}");
        assert!(field.right() <= SIZE.x - 8.0 && field.right() >= SIZE.x - 80.0, "{kind:?}: clear of the window buttons: {field:?}");
    }
}

/// A number field opens its editor on the second click (fields.rs `number_edit`): the first arms
/// it, the second opens the text.
fn open_zoom_editor(h: &mut Harness<'_, PhotocraftApp>) {
    h.get_by_role(egui::accesskit::Role::SpinButton).click();
    h.run_steps(1);
    h.get_by_role(egui::accesskit::Role::SpinButton).click();
    h.run_steps(2);
}

fn cursor_warp(h: &Harness<'_, PhotocraftApp>) -> Option<egui::Pos2> {
    h.output().viewport_output.values().flat_map(|v| &v.commands).find_map(|c| match c {
        egui::ViewportCommand::CursorPosition(p) => Some(*p),
        _ => None,
    })
}

fn fullscreen(h: &mut Harness<'_, PhotocraftApp>, on: bool) {
    h.input_mut().viewports.entry(egui::ViewportId::ROOT).or_default().fullscreen = Some(on);
    h.state_mut().ui.views[0].zoom = 10.0;
    h.run_steps(2);
}

fn begin_zoom_drag(h: &mut Harness<'_, PhotocraftApp>) -> egui::Pos2 {
    let start = h.get_by_role(egui::accesskit::Role::SpinButton).rect().center();
    h.hover_at(start);
    h.run_steps(1);
    h.drag_at(start);
    h.run_steps(1);
    start
}

/// #3344: the field scrubs across either fullscreen edge, as the status bar's did.
#[test]
fn fullscreen_title_zoom_wraps_without_turning_the_warp_into_a_value_change() {
    for kind in [ThemeKind::ProMedium, ThemeKind::Studio] {
        for left in [true, false] {
            let mut h = harness(kind);
            fullscreen(&mut h, true);
            let start = begin_zoom_drag(&mut h);
            let edge = pos2(if left { 0.5 } else { SIZE.x - 0.5 }, start.y);
            h.hover_at(edge);
            h.run_steps(1);
            let target = cursor_warp(&h).unwrap_or_else(|| panic!("{kind:?}: wrap at {edge:?}"));
            assert_eq!(target.y, edge.y, "{kind:?}: preserve Y");
            assert_eq!(target.x, if left { SIZE.x - 3.0 } else { 3.0 });
            let at_edge = h.state().ui.views[0].zoom;
            h.hover_at(target);
            h.run_steps(1);
            assert_eq!(h.state().ui.views[0].zoom, at_edge, "{kind:?}: cursor teleport must not change zoom");
            assert!(cursor_warp(&h).is_none(), "{kind:?}: landing margin must not bounce");
            let next = target + vec2(if left { -40.0 } else { 40.0 }, 0.0);
            h.hover_at(next);
            h.run_steps(1);
            let continued = h.state().ui.views[0].zoom;
            assert!((continued - at_edge - if left { -0.2 } else { 0.2 }).abs() < 0.015, "{kind:?}: {at_edge} -> {continued}");
            h.drop_at(next);
            h.run_steps(2);
            h.hover_at(edge);
            h.run_steps(1);
            assert_eq!(h.state().ui.views[0].zoom, continued, "{kind:?}: pointer movement after release is not scrubbing");
            assert!(cursor_warp(&h).is_none());
        }
    }
}

#[test]
fn title_zoom_does_not_warp_for_windowed_scrubbing_or_hovering() {
    for kind in [ThemeKind::ProMedium, ThemeKind::Studio] {
        let mut h = harness(kind);
        fullscreen(&mut h, true);
        h.hover_at(pos2(0.5, SIZE.y - 10.0));
        h.run_steps(1);
        assert!(cursor_warp(&h).is_none(), "hovering the edge");
        fullscreen(&mut h, false);
        let start = begin_zoom_drag(&mut h);
        let edge = pos2(0.5, start.y);
        h.hover_at(edge);
        h.run_steps(1);
        assert!(cursor_warp(&h).is_none(), "ordinary windowed DragValue");
        assert!(h.state().ui.views[0].zoom < 10.0);
        h.drop_at(edge);
        h.run_steps(2);
    }
}

#[test]
fn fullscreen_title_zoom_keeps_typing_and_clears_a_pending_warp_on_release() {
    let mut h = harness(ThemeKind::ProMedium);
    fullscreen(&mut h, true);
    let start = begin_zoom_drag(&mut h);
    h.hover_at(pos2(0.5, start.y));
    h.run_steps(1);
    let target = cursor_warp(&h).expect("wrap");
    let before = h.state().ui.views[0].zoom;
    h.drop_at(target);
    h.run_steps(2);
    assert_eq!(h.state().ui.views[0].zoom, before);
    open_zoom_editor(&mut h);
    h.event(egui::Event::Text("250%".into()));
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert_eq!(h.state().ui.views[0].zoom, 2.5);
    assert!(cursor_warp(&h).is_none());
    open_zoom_editor(&mut h);
    h.key_press(egui::Key::ArrowUp);
    h.run_steps(2);
    assert!((h.state().ui.views[0].zoom - 2.51).abs() < 0.0001, "keep keyboard stepping in fullscreen");
}

#[test]
fn fullscreen_title_zoom_preserves_shift_precision_and_recovers_from_the_minimum() {
    let mut h = harness(ThemeKind::ProMedium);
    fullscreen(&mut h, true);
    let start = begin_zoom_drag(&mut h);
    h.event(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
    let to = start + vec2(40.0, 0.0);
    h.hover_at(to);
    h.run_steps(1);
    assert!((h.state().ui.views[0].zoom - 10.02).abs() < 0.005, "Shift reduces sensitivity by ten");
    h.drop_at(to);
    h.event(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run_steps(2);
    h.state_mut().ui.views[0].zoom = 0.01;
    h.run_steps(2);
    let start = begin_zoom_drag(&mut h);
    h.hover_at(pos2(0.5, start.y));
    h.run_steps(1);
    let target = cursor_warp(&h).expect("wrap");
    let minimum = crate::zoom_levels::min(h.state().ui.views[0].doc_size);
    assert_eq!(h.state().ui.views[0].zoom, minimum);
    h.hover_at(target);
    h.run_steps(1);
    let next = target - vec2(100.0, 0.0);
    h.hover_at(next);
    h.run_steps(1);
    assert_eq!(h.state().ui.views[0].zoom, minimum);
    h.hover_at(next + vec2(20.0, 0.0));
    h.run_steps(1);
    assert!(h.state().ui.views[0].zoom > minimum, "reversing direction responds immediately after reaching a bound");
}

/// A zoom typed into the title bar, then any other zoom before the first one has settled: the new
/// zoom wins and lands exactly, with nothing of the typed one left to multiply it.
#[test]
fn a_typed_title_zoom_leaves_nothing_for_the_next_zoom_and_lands_exactly() {
    for animated in [true, false] {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 1080, "height": 1080, "resolution": 72, "background": "white"})).unwrap();
        app.run("prefs.set", json!({"values": {"general.animatedZoom": animated}})).unwrap();
        app.sync_views();
        let mut h = Harness::builder().with_size(SIZE).build_ui_state(
            |ui, app: &mut PhotocraftApp| {
                if ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                    crate::panels::title_bar(app, ui);
                }
            },
            app,
        );
        PhotocraftApp::setup_context(&h.ctx, ThemeKind::ProMedium);
        h.run_steps(3);
        for (typed, want) in [("1600", 16.0), ("200", 2.0), ("6400", 64.0)] {
            open_zoom_editor(&mut h);
            h.event(egui::Event::Text(typed.into()));
            h.key_press(egui::Key::Enter);
            h.run_steps(60);
            assert_eq!(h.state().ui.views[0].zoom, want, "typed {typed}, animated {animated}");
        }
        open_zoom_editor(&mut h);
        h.event(egui::Event::Text("1600".into()));
        h.key_press(egui::Key::Enter);
        h.run_steps(1);
        crate::panels::actions::run_view(h.state_mut(), "view.actualPixels", serde_json::Value::Null).unwrap();
        h.run_steps(60);
        assert_eq!(h.state().ui.views[0].zoom, 1.0, "Actual Pixels after a typed 1600 %, animated {animated}");
    }
}

/// `80,,2` typed into the title bar's zoom field: Enter opens Photoshop's "Invalid numeric entry"
/// message and applies the leading 80 %.
#[test]
fn a_second_separator_in_the_title_zoom_field_opens_the_invalid_entry_message_and_applies_the_leading_number() {
    crate::i18n::with_decimal_separator(Some(','), || {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 1080, "height": 1080, "resolution": 72, "background": "white"})).unwrap();
        app.sync_views();
        let mut h = Harness::builder().with_size(SIZE).build_ui_state(
            |ui, app: &mut PhotocraftApp| {
                crate::zoom_field::tick(app, &ui.ctx().clone());
                if ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                    crate::panels::title_bar(app, ui);
                }
            },
            app,
        );
        PhotocraftApp::setup_context(&h.ctx, ThemeKind::ProMedium);
        h.run_steps(3);
        let range = crate::zoom_levels::percent_range(&h.state().ui.views[0]);
        open_zoom_editor(&mut h);
        for c in "80,,2".chars() {
            h.event(egui::Event::Text(c.to_string()));
            h.run_steps(1);
        }
        assert!(h.state().ui.dialogs.is_empty(), "no message while typing");
        h.key_press(egui::Key::Enter);
        h.run_steps(3);
        assert_eq!(h.state().ui.views[0].zoom, 0.8, "the number before the second separator");
        let messages: Vec<String> = h
            .state()
            .ui
            .dialogs
            .iter()
            .filter(|d| d.kind == crate::state::DialogKind::Error)
            .filter_map(|d| d.fields.get("message")?.as_str().map(String::from))
            .collect();
        let pct = |v: f32| format!("{v:.2}").replace('.', ",");
        let want =
            format!("Invalid numeric entry. An integer between {}% and {}% is required. Previous value was inserted.", pct(*range.start()), pct(*range.end()));
        assert_eq!(messages, [want], "one message, in the dialog the app shows errors in");
    });
}
