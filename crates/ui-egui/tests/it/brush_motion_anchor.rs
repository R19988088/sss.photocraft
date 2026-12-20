//! 运笔 › 引导 › 锚点定位（C3 `BrushStrokeMotion.resolveAnchor`）以及拉伸/拉绳模式下低压力笔触的回归。
//!
//! 走真实入口：`tool_event`（Down/Move/Up → LiveStroke → commit → 图层像素）与笔刷设置窗口的
//! kittest 点击流（启用运笔 → 引导选「定位」→ 拖锚点盘），不直接改引擎中间状态。

use egui::Modifiers;
use photocraft_engine::Session;
use photocraft_ui_egui::canvas::{ToolEvent, tool_event};
use photocraft_ui_egui::paint_mouse::sync_tool_brush;
use photocraft_ui_egui::{PhotocraftApp, Tool};
use serde_json::{Value, json};

fn app_with_brush(brush: Value) -> PhotocraftApp {
    let mut app = PhotocraftApp::new(Session::new(), Default::default());
    app.run("file.new", json!({"width": 420, "height": 240, "background": "transparent"})).unwrap();
    app.sync_views();
    app.ui.extras.rulers = false;
    app.ui.tool = Tool::Brush;
    sync_tool_brush(&mut app);
    app.run("tools.setBrush", json!({"brush": brush})).unwrap();
    app
}

/// 活动图层不透明像素的外接矩形、最大 alpha 与像素数。
fn layer_stats(app: &PhotocraftApp) -> (Option<(i32, i32, i32, i32)>, f32, u32) {
    let st = app.session.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    let b = surf.content_bounds();
    let mut max_a = 0.0_f32;
    let mut n = 0u32;
    for y in 0..240 {
        for x in 0..420 {
            let a = surf.rgba(x, y)[3];
            if a > 0.001 {
                n += 1;
                max_a = max_a.max(a);
            }
        }
    }
    let bounds = (!b.is_empty()).then_some((b.x0, b.y0, b.x1, b.y1));
    (bounds, max_a, n)
}

fn stroke(app: &mut PhotocraftApp, from: (f64, f64), to: (f64, f64), pressure: f32, steps: usize) {
    tool_event(app, ToolEvent::Down { x: from.0, y: from.1, pressure }, Modifiers::NONE);
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        tool_event(app, ToolEvent::Move { x: from.0 + (to.0 - from.0) * t, y: from.1 + (to.1 - from.1) * t, pressure }, Modifiers::NONE);
    }
    tool_event(app, ToolEvent::Up { x: to.0, y: to.1 }, Modifiers::NONE);
}

fn pressure_sized_brush() -> Value {
    json!({
        "size": 40.0, "spacing": 0.25, "hardness": 1.0, "opacity": 1.0, "flow": 1.0,
        "shapeDynamics": {"enabled": true, "size": {"control": "penPressure", "minimum": 0.0}}
    })
}

fn with_pulled_string(mut brush: Value) -> Value {
    brush["smoothing"] = json!({"enabled": true, "amount": 0.5, "pulledString": true, "catchUp": true, "catchUpOnEnd": true, "adjustForZoom": true});
    brush
}

#[test]
fn anchor_guide_pins_the_pen_down_edge_and_scales_against_pressure() {
    // 无锚点：落笔点 150 是笔尖中心。
    let plain = json!({"size": 40.0, "spacing": 0.25, "hardness": 1.0, "opacity": 1.0, "flow": 1.0});
    let mut app = app_with_brush(plain.clone());
    tool_event(&mut app, ToolEvent::Down { x: 150.0, y: 120.0, pressure: 1.0 }, Modifiers::NONE);
    tool_event(&mut app, ToolEvent::Up { x: 150.0, y: 120.0 }, Modifiers::NONE);
    let (free_bounds, _, _) = layer_stats(&app);
    assert_eq!(free_bounds, Some((128, 98, 172, 142)), "笔尖应以下笔点 150 为中心");

    // 锚点在右侧 (+X)：整支笔左移半个笔尖宽，右缘贴住下笔点 150。
    let mut anchored = plain;
    anchored["motion"] = json!({"enabled": true, "guideMode": "anchor", "anchorPointX": 1.0});
    let mut app = app_with_brush(anchored);
    tool_event(&mut app, ToolEvent::Down { x: 150.0, y: 120.0, pressure: 1.0 }, Modifiers::NONE);
    tool_event(&mut app, ToolEvent::Up { x: 150.0, y: 120.0 }, Modifiers::NONE);
    let (anchor_bounds, _, _) = layer_stats(&app);
    assert_eq!(anchor_bounds, Some((108, 98, 152, 142)), "锚点边 (152≈下笔点) 固定，笔尖整体左移 20 px");

    // 锚点 + 压感尺寸 + 拉绳：压力变化时锚点边固定，另一侧随尺寸反向伸缩。
    for (pressure, want) in [(1.0_f32, Some((108, 98, 282, 142))), (0.5, Some((128, 108, 282, 132)))] {
        let mut brush = with_pulled_string(pressure_sized_brush());
        brush["motion"] = json!({"enabled": true, "guideMode": "anchor", "anchorPointX": 1.0});
        let mut app = app_with_brush(brush);
        stroke(&mut app, (150.0, 120.0), (280.0, 120.0), pressure, 13);
        let stats = layer_stats(&app);
        assert_eq!(stats.0, want, "pressure {pressure}");
    }
    // 对照：同一支笔关掉锚点，右缘不再贴住笔位（整条线右移半个笔尖宽、笔压 1.0 全宽）。
    let mut brush = with_pulled_string(pressure_sized_brush());
    brush["motion"] = json!({"enabled": true, "guideMode": "off"});
    let mut app = app_with_brush(brush);
    stroke(&mut app, (150.0, 120.0), (280.0, 120.0), 1.0, 13);
    let (free_bounds, _, _) = layer_stats(&app);
    assert!(free_bounds.unwrap().2 > 290, "关掉锚点后右缘应越过锚点边：{free_bounds:?}");
}

#[test]
fn low_pressure_contact_is_a_faint_fraction_of_a_pixel_in_both_string_modes() {
    // 压感 0.001、压感尺寸 Minimum 0：笔尖只有 0.04 px 宽，覆盖应是 2% 左右的淡点，
    // 而不是 1 px 实的发丝线；拉绳开/关表现一致（拉绳只延迟位置，不改笔触参数）。
    for pulled in [false, true] {
        let mut brush = pressure_sized_brush();
        if pulled {
            brush = with_pulled_string(brush);
        }
        let mut app = app_with_brush(brush);
        stroke(&mut app, (100.0, 120.0), (260.0, 120.0), 0.001, 16);
        let (_, max_a, n) = layer_stats(&app);
        assert!(n > 0, "pulled={pulled}: 接触仍应留下亚像素覆盖");
        assert!(max_a < 0.05, "pulled={pulled}: 压感 0.001 不应画出实线，最大 alpha={max_a}");
    }
    // 满压不变：仍是完整实线。
    let mut app = app_with_brush(with_pulled_string(pressure_sized_brush()));
    stroke(&mut app, (100.0, 120.0), (260.0, 120.0), 1.0, 16);
    let (_, max_a, _) = layer_stats(&app);
    assert!(max_a > 0.99, "满压应保持不透明：{max_a}");
}

#[test]
fn motion_page_edits_guide_and_anchor_point() {
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};
    let mut app = PhotocraftApp::new(Session::new(), Default::default());
    app.run("file.new", json!({"width": 300, "height": 200})).unwrap();
    app.ui.panels.brush_settings = true;
    app.ui.brush_section = 2;
    app.session.tools.brush.size = 40.0;
    let mut h = Harness::builder().with_size(egui::vec2(1200.0, 900.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            let ctx = ui.ctx().clone();
            if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            photocraft_ui_egui::brush_panel::window(app, &ctx);
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, photocraft_ui_egui::theme::ThemeKind::ALL[0]);
    h.run_steps(4);
    let motion = |h: &Harness<'static, PhotocraftApp>| h.state().session.tools.brush.motion.clone();
    assert!(!motion(&h).enabled, "默认运笔未启用");

    // 点「运笔」行的复选框启用整页。
    {
        let enabled = h.query_by_label("Enable Motion").map(|n| {
            let r = n.rect();
            n.click();
            r
        });
        assert!(enabled.is_some(), "找不到运笔启用框: {:?}", motion(&h));
    }
    h.run_steps(3);
    assert!(motion(&h).enabled, "点启用框后运笔应打开");
    assert!(!h.state().ui.status_error, "{}", h.state().ui.status);

    // 引导下拉选「定位」。
    {
        let combo = h
            .query_all_by_label("Guide")
            .find(|n| n.accesskit_node().role() == egui::accesskit::Role::ComboBox)
            .map(|n| {
                n.click();
                n.rect()
            });
        assert!(combo.is_some(), "找不到引导下拉");
    }
    h.run_steps(3);
    {
        let option = h.query_by_label("Anchor").map(|n| {
            n.click();
            n.rect()
        });
        assert!(option.is_some(), "引导下拉里没有 Anchor/定位 选项");
    }
    h.run_steps(3);
    assert_eq!(motion(&h).guide_mode, photocraft_paint::motion::GuideMode::Anchor);
    assert!(!h.state().ui.status_error, "{}", h.state().ui.status);

    // 把锚点盘上的圆点从中心拖到右缘。
    let pad = h.query_by_label("Anchor Point").map(|n| n.rect());
    let pad = pad.expect("找不到锚点盘");
    let center = pad.center();
    let to = center + egui::vec2(34.0, 0.0);
    h.input_mut().events.push(egui::Event::PointerMoved(center));
    h.run_steps(1);
    h.input_mut().events.push(egui::Event::PointerButton { pos: center, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
    h.run_steps(1);
    h.input_mut().events.push(egui::Event::PointerMoved(to));
    h.run_steps(2);
    h.input_mut().events.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run_steps(3);
    let after = motion(&h);
    assert!(after.anchor_point_x > 0.9 && after.anchor_point_y.abs() < 0.1, "拖到右缘后锚点应写入 (1, 0): {after:?}");
    assert_eq!(after.guide_mode, photocraft_paint::motion::GuideMode::Anchor, "拖锚点不应清掉引导模式");
    assert!(!h.state().ui.status_error, "{}", h.state().ui.status);
}