//! 左侧工具栏是画布上的浮动卡片：贴画布左边缘、上下垂直居中，顶部文档标签条避开它的列。

use egui::{Rect, pos2, vec2};
use egui_kittest::{Harness, kittest::Queryable};
use serde_json::json;

use crate::PhotocraftApp;
use crate::theme::ThemeKind;

fn harness(size: egui::Vec2) -> Harness<'static, PhotocraftApp> {
    let mut h = Harness::builder().with_size(size).with_max_steps(64).build_eframe(|cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, ThemeKind::ProMedium);
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.run("prefs.set", json!({"values": {"interface.theme": ThemeKind::ProMedium.id()}})).unwrap();
        app.run("file.new", json!({"width": 400, "height": 300, "name": "a.png"})).unwrap();
        app
    });
    h.run_steps(6);
    h
}

fn card(h: &Harness<'static, PhotocraftApp>) -> Rect {
    let p = h.state().ui.panels.toolbar_float.expect("the toolbox card is drawn");
    Rect::from_min_size(pos2(p[0], p[1]), vec2(p[2], p[3]))
}

#[test]
fn the_toolbox_floats_left_aligned_and_vertically_centred_over_the_canvas() {
    let mut h = harness(vec2(1200.0, 1000.0));
    let r = card(&h);
    let canvas = h.state().last_canvas_rect;
    let gap = crate::panels::toolbar::FLOAT_GAP;
    assert!((r.left() - canvas.left() - gap).abs() < 0.6, "the card is left-aligned on the canvas's left edge: {r:?} in {canvas:?}");
    assert!(
        (r.center().y - canvas.center().y).abs() < 1.0,
        "the card is centred vertically on the canvas: {r:?} in {canvas:?}"
    );
    assert!(r.top() >= canvas.top() + gap - 0.01 && r.bottom() <= canvas.bottom() - gap + 0.01, "the card stays inside the canvas: {r:?} in {canvas:?}");
    // The canvas runs under the card (it is not a docked strip): the canvas keeps the window's
    // width up to the dock.
    assert!(canvas.left() < r.right() && canvas.width() > r.right(), "the canvas extends past the card's column: {canvas:?}");
    // The card is no longer a full-height column.
    assert!(r.height() < canvas.height() - 2.0, "the card is no taller than its tools leave it: {} of {}", r.height(), canvas.height());
    // Its tools are drawn in it and still take clicks.
    let brush = h
        .query_all_by_label_contains("Brush Tool")
        .find(|n| r.contains(n.rect().center()))
        .expect("the Brush Tool in the floating toolbox");
    // The whole tool button, not a sliver, is inside the card.
    assert!(r.contains_rect(brush.rect()), "the Brush Tool sits inside the floating card: {:?} in {r:?}", brush.rect());
    // No width / side header row: the first tool is the top of the card, and the card hugs its
    // content with the same 8-point gap above the first tool and below the Quick Mask.
    assert!(
        h.query_all_by_label_contains("Move Toolbar to the").all(|n| !r.contains(n.rect().center())),
        "the floating card has no header toggle"
    );
    let quick_mask = h
        .query_all_by_label_contains("Quick Mask")
        .find(|n| r.contains(n.rect().center()))
        .expect("the Quick Mask button in the floating toolbox");
    let top_gap = brush.rect().top() - r.top();
    let bottom_gap = r.bottom() - quick_mask.rect().bottom();
    assert!((top_gap - 8.0).abs() < 1.5, "8 points above the first tool: {top_gap} in {r:?}");
    assert!((bottom_gap - 8.0).abs() < 1.5, "8 points below the Quick Mask: {bottom_gap} in {r:?}");
    brush.click();
    h.run_steps(2);
    assert_eq!(h.state().ui.tool, crate::state::Tool::Brush);
}

#[test]
fn the_document_tab_strip_keeps_clear_of_the_toolbox_column() {
    let mut h = harness(vec2(1200.0, 1000.0));
    // Let the card settle on its content height before measuring.
    h.run_steps(2);
    let r = card(&h);
    let strip = h.state().tab_strip.as_ref().expect("the document tab strip is drawn").rect;
    assert!(
        strip.left() >= r.right(),
        "the tab strip starts past the toolbox card's right edge: strip {strip:?}, card {r:?}"
    );
    assert!((strip.top() - h.state().last_canvas_rect.top()).abs() < 0.6, "the strip still sits on the canvas's top edge: {strip:?}");
    // The first tab starts inside the cleared strip, not under the card.
    let (_, tab) = h.state().tab_strip.as_ref().unwrap().tabs[0];
    assert!(tab.left() >= r.right(), "the first tab is clear of the card: tab {tab:?}, card {r:?}");
}

#[test]
fn moving_the_toolbar_to_the_right_keeps_the_card_on_the_canvas_and_tabs_clear() {
    let mut h = harness(vec2(1200.0, 1000.0));
    h.state_mut().ui.panels.toolbar_side = crate::state::ToolbarSide::Right;
    h.run_steps(4);
    let r = card(&h);
    let canvas = h.state().last_canvas_rect;
    let gap = crate::panels::toolbar::FLOAT_GAP;
    assert!((r.right() - (canvas.right() - gap)).abs() < 0.6, "on the right the card is right-aligned on the canvas: {r:?} in {canvas:?}");
    assert!((r.center().y - canvas.center().y).abs() < 1.0, "still centred vertically: {r:?} in {canvas:?}");
    let strip = h.state().tab_strip.as_ref().expect("the tab strip is drawn").rect;
    assert!(strip.right() <= r.left(), "the tab strip stops before the card's column: strip {strip:?}, card {r:?}");
}
