//! 横向浮动工具条：画笔 5 个预设槽 + 橡皮 1 槽 + 涂抹 1 槽，每槽绑定笔刷预设并记录独立的
//! 整套临时参数；在笔刷列表里选预设时绑定到当前激活槽；各槽的参数、预设互不影响。

use egui_kittest::{Harness, kittest::Queryable};
use photocraft_ui_egui::tool_slots::{self, BRUSH_SLOTS};
use photocraft_ui_egui::{PhotocraftApp, Tool, paint_mouse};
use serde_json::{Value, json};

fn app() -> PhotocraftApp {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
    app.background_jobs = false;
    app.run("file.new", json!({"width": 64, "height": 64})).unwrap();
    app.ui.tool = Tool::Brush;
    paint_mouse::sync_tool_brush(&mut app);
    app
}

fn preset_names(app: &PhotocraftApp) -> (String, String) {
    let presets = &app.session.tools.presets;
    assert!(presets.len() >= 2, "built-in brush presets are available");
    (presets[0].name.clone(), presets[1].name.clone())
}

fn pick_preset(app: &mut PhotocraftApp, name: &str) {
    app.run("tools.setBrush", json!({"preset": name})).unwrap();
}

fn set_brush(app: &mut PhotocraftApp, size: f32, opacity: f32) {
    app.session.tools.brush.size = size;
    app.session.tools.brush.opacity = opacity;
    app.session.tools.brush_changed();
}

/// 在两个画笔槽上分别选不同预设、改不同临时参数，来回切槽时各自恢复自己的预设和临时参数。
#[test]
fn brush_slots_keep_preset_and_temporary_parameters_apart() {
    let mut app = app();
    let (a, b) = preset_names(&app);

    pick_preset(&mut app, &a);
    set_brush(&mut app, 31.0, 0.25);
    tool_slots::capture_live(&mut app);
    assert_eq!(app.ui.tool_slots.brush[0].preset.as_deref(), Some(a.as_str()));

    // 点第 2 个槽：先激活它，再在笔刷列表选另一个预设；临时参数也改成它自己的。
    tool_slots::activate(&mut app, Tool::Brush, 1);
    pick_preset(&mut app, &b);
    set_brush(&mut app, 74.0, 0.8);
    tool_slots::capture_live(&mut app);
    assert_eq!(app.ui.tool_slots.brush[1].preset.as_deref(), Some(b.as_str()));

    tool_slots::activate(&mut app, Tool::Brush, 0);
    assert_eq!(app.session.tools.current_preset.as_deref(), Some(a.as_str()), "slot 0 restores its preset");
    assert_eq!((app.session.tools.brush.size, app.session.tools.brush.opacity), (31.0, 0.25), "slot 0 restores its own temporary parameters");

    tool_slots::activate(&mut app, Tool::Brush, 1);
    assert_eq!(app.session.tools.current_preset.as_deref(), Some(b.as_str()), "slot 1 restores its preset");
    assert_eq!((app.session.tools.brush.size, app.session.tools.brush.opacity), (74.0, 0.8), "slot 1 restores its own temporary parameters");
}

/// 橡皮和涂抹各一个槽：各自保留绑定的预设和自己的一套参数，不互相覆盖，也不覆盖画笔槽。
#[test]
fn eraser_and_smudge_have_their_own_slots() {
    let mut app = app();
    let (a, b) = preset_names(&app);

    tool_slots::activate(&mut app, Tool::Eraser, 0);
    pick_preset(&mut app, &a);
    set_brush(&mut app, 45.0, 0.4);
    tool_slots::capture_live(&mut app);

    tool_slots::activate(&mut app, Tool::Smudge, 0);
    pick_preset(&mut app, &b);
    set_brush(&mut app, 66.0, 0.9);
    tool_slots::capture_live(&mut app);

    tool_slots::activate(&mut app, Tool::Brush, 0);
    tool_slots::activate(&mut app, Tool::Eraser, 0);
    assert_eq!(app.ui.tool, Tool::Eraser);
    assert_eq!(app.ui.brush_tool, Tool::Eraser);
    assert_eq!(app.session.tools.current_preset.as_deref(), Some(a.as_str()), "eraser keeps its preset");
    assert_eq!((app.session.tools.brush.size, app.session.tools.brush.opacity), (45.0, 0.4), "eraser keeps its params");

    tool_slots::activate(&mut app, Tool::Smudge, 0);
    assert_eq!(app.session.tools.current_preset.as_deref(), Some(b.as_str()), "smudge keeps its preset");
    assert_eq!((app.session.tools.brush.size, app.session.tools.brush.opacity), (66.0, 0.9), "smudge keeps its params");
}

/// 用工具栏切到别的工具再切回画笔，回到上次激活的画笔槽及其参数。
#[test]
fn switching_tools_returns_to_the_last_active_slot() {
    let mut app = app();
    tool_slots::activate(&mut app, Tool::Brush, 2);
    set_brush(&mut app, 52.0, 0.5);
    tool_slots::capture_live(&mut app);

    app.ui.tool = Tool::Move;
    paint_mouse::sync_tool_brush(&mut app);
    app.ui.tool = Tool::Brush;
    paint_mouse::sync_tool_brush(&mut app);
    assert_eq!(app.ui.tool_slots.active_brush, 2, "the last active brush slot is remembered");
    assert_eq!((app.session.tools.brush.size, app.session.tools.brush.opacity), (52.0, 0.5));
}

/// 槽位存进 preferences 再读回（含绑定预设、临时参数和激活槽）；损坏的值被忽略并回到默认空槽。
#[test]
fn slots_round_trip_and_damaged_json_is_ignored() {
    let mut app = app();
    let (a, _) = preset_names(&app);
    pick_preset(&mut app, &a);
    set_brush(&mut app, 37.0, 0.6);
    tool_slots::capture_live(&mut app);
    tool_slots::activate(&mut app, Tool::Brush, 3);

    let saved = tool_slots::saved_json(&app.ui.tool_slots, &Value::Null);
    assert_eq!(saved["brush"][0]["preset"], json!(a));
    assert_eq!(saved["activeBrush"], json!(3));

    let mut restored = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
    assert!(tool_slots::restore(&mut restored, &saved));
    assert_eq!(restored.ui.tool_slots, app.ui.tool_slots);

    assert!(!tool_slots::restore(&mut restored, &json!("junk")));
    let partial = json!({"brush": [{"preset": "x"}], "activeBrush": 99});
    assert!(tool_slots::restore(&mut restored, &partial));
    assert_eq!(restored.ui.tool_slots.brush.len(), BRUSH_SLOTS);
    assert_eq!(restored.ui.tool_slots.active_brush, 0);
}

fn harness(app: PhotocraftApp) -> Harness<'static, PhotocraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(760.0, 90.0)).build_ui_state(
        |ui, app| {
            let ctx = ui.ctx().clone();
            egui::Area::new(egui::Id::new("tool-slots-bar-test"))
                .fixed_pos(egui::pos2(10.0, 10.0))
                .show(&ctx, |ui| {
                    ui.set_min_size(egui::vec2(720.0, tool_slots::HEIGHT));
                    tool_slots::bar(app, ui);
                });
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, Default::default());
    h.run_steps(3);
    h
}

/// 绑定预设后槽按钮显示真实笔刷名；每个槽宽度固定为 6 个中文字符 + 左右 8px 内边距，
/// 不随预设名长短变化；点击真实名字仍切到对应槽。
#[test]
fn bound_slots_show_the_real_brush_name_in_a_fixed_six_character_slot() {
    let mut placeholder_app = app();
    placeholder_app.ui.tool_slots = Default::default();
    let placeholder_h = harness(placeholder_app);
    let placeholder_width: f32 =
        placeholder_h.ctx.data(|d| d.get_temp(egui::Id::new(("tool-slots-float", "bar-content")))).unwrap();

    let mut app = app();
    let (a, b) = preset_names(&app);
    pick_preset(&mut app, &a);
    tool_slots::capture_live(&mut app);
    tool_slots::activate(&mut app, Tool::Brush, 1);
    pick_preset(&mut app, &b);
    tool_slots::capture_live(&mut app);

    let mut h = harness(app);
    let width: f32 = h.ctx.data(|d| d.get_temp(egui::Id::new(("tool-slots-float", "bar-content")))).unwrap();
    assert!((width - placeholder_width).abs() < 0.5, "slots have a fixed width regardless of names: {width} vs {placeholder_width}");
    let slot_rect = h.query_all_by_label(&a).next().expect("the bound slot shows its preset name").rect();
    let expected = 6.0 * 12.0 + 16.0;
    assert!((slot_rect.width() - expected).abs() < 0.5, "slot width = six Chinese chars + 2×8px padding: {}", slot_rect.width());

    h.get_by_label(&b).click();
    h.run_steps(2);
    assert_eq!(h.state().ui.tool_slots.active_brush, 1);
    h.get_by_label(&a).click();
    h.run_steps(2);
    assert_eq!(h.state().ui.tool_slots.active_brush, 0);
    let brush1 = photocraft_ui_egui::i18n::fmt(photocraft_ui_egui::i18n::t("Brush {n}"), &[("n", "1")]);
    assert!(h.query_by_label(&brush1).is_none(), "a bound slot no longer shows the placeholder label");
}

/// 点浮动条上的槽：画笔槽切到该槽，橡皮/涂抹槽切到对应工具。
#[test]
fn clicking_the_bar_activates_slots_and_tools() {
    let app = app();
    let mut h = harness(app);
    let brush2 = photocraft_ui_egui::i18n::fmt(photocraft_ui_egui::i18n::t("Brush {n}"), &[("n", "2")]);
    h.get_by_label(&brush2).click();
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, Tool::Brush);
    assert_eq!(h.state().ui.tool_slots.active_brush, 1, "clicking Brush 2 selects slot 2");

    let eraser = photocraft_ui_egui::i18n::t("Eraser").to_owned();
    h.get_by_label(&eraser).click();
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, Tool::Eraser);
    assert_eq!(h.state().ui.brush_tool, Tool::Eraser);

    let smudge = photocraft_ui_egui::i18n::t("Smudge").to_owned();
    h.get_by_label(&smudge).click();
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, Tool::Smudge);
    assert_eq!(h.state().ui.brush_tool, Tool::Smudge);
}

/// The tool switcher bar is hidden by default and the Window-menu command toggles it; the
/// floating options/rail bars no longer carry quick-size switching.
#[test]
fn the_tool_switcher_bar_is_hidden_by_default_and_toggled_from_the_window_menu() {
    let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_max_steps(64).build_eframe(|cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.session.prefs.edit(|p| p.interface.language = "en".into());
        app.run("file.new", json!({"width": 800, "height": 600, "background": "white"})).expect("new");
        app
    });
    h.run_steps(6);
    assert!(!h.state().ui.panels.tool_switcher_bar, "default off");
    assert!(h.state().ui.panels.tool_slots_float.is_none(), "no bar placement while hidden");
    let brush1 = photocraft_ui_egui::i18n::fmt(photocraft_ui_egui::i18n::t("Brush {n}"), &[("n", "1")]);
    assert!(h.query_all_by_label(&brush1).all(|n| n.rect().center().y > 300.0), "bar not drawn while hidden");

    let ctx = egui::Context::default();
    photocraft_ui_egui::menus::invoke(&mut h.state_mut(), &ctx, "window.panel.toolSwitcherBar", json!({})).expect("show");
    assert!(h.state().ui.panels.tool_switcher_bar);
    h.run_steps(4);
    assert!(h.state().ui.panels.tool_slots_float.is_some(), "turning the switch on places the bar");
    assert!(
        h.query_all_by_label(&brush1).any(|n| n.rect().center().y < 300.0),
        "the bar is drawn near the top when enabled"
    );
    photocraft_ui_egui::menus::invoke(&mut h.state_mut(), &ctx, "window.panel.toolSwitcherBar", json!({})).expect("hide");
    assert!(!h.state().ui.panels.tool_switcher_bar);
}

/// 真实编辑器窗口里浮动条会显示在自己的位置，槽上显示绑定的真实笔刷名，按钮可点。
#[test]
fn the_floating_bar_is_part_of_the_editor() {
    let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_max_steps(64).build_eframe(|cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.session.prefs.edit(|p| p.interface.language = "en".into());
        // The bar is hidden by default (Window > Tool Switcher Bar); this test shows it.
        app.ui.panels.tool_switcher_bar = true;
        app.run("file.new", json!({"width": 800, "height": 600, "background": "white"})).expect("new");
        let a = app.session.tools.presets[0].name.clone();
        let b = app.session.tools.presets[1].name.clone();
        app.run("tools.setBrush", json!({"preset": a})).expect("pick preset a");
        tool_slots::capture_live(&mut app);
        tool_slots::activate(&mut app, Tool::Brush, 1);
        app.run("tools.setBrush", json!({"preset": b})).expect("pick preset b");
        tool_slots::capture_live(&mut app);
        app
    });
    h.run_steps(6);
    let place = h.state().ui.panels.tool_slots_float.expect("the bar gets a place");
    assert!(place[2] >= 400.0, "the bar is wide enough for its slots: {place:?}");
    assert_eq!(place[3], tool_slots::HEIGHT);
    let b = h.state().session.tools.presets[1].name.clone();
    let slot = h.query_all_by_label(&b).find(|n| n.rect().center().y < 300.0).expect("the floating bar shows the preset name");
    slot.click();
    h.run_steps(3);
    assert_eq!(h.state().ui.tool, Tool::Brush);
    assert_eq!(h.state().ui.tool_slots.active_brush, 1);
    if let Ok(dir) = std::env::var("PHOTOCRAFT_TOOL_SLOTS_SNAPSHOT") {
        std::fs::create_dir_all(&dir).unwrap();
        h.render().unwrap().save(std::path::Path::new(&dir).join("editor.png")).unwrap();
    }
}