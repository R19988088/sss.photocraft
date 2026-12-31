//! Brush strokes through the real canvas: the moves before egui recognises a drag reach the
//! stroke, and stroke points carry the times the engine's time-based features need.

use egui::{Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::canvas::ViewXform;
use crate::state::Tool;

fn harness() -> Harness<'static, PhotocraftApp> {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 200, "height": 100, "background": "white"})).unwrap();
    app.sync_views();
    app.ui.tool = Tool::Brush;
    // These tests read the committed stroke's pressure; Pressure for Size is off by default now
    // (#11809), so the brush they start from has to opt in.
    app.session.tools.brush.pressure_size = true;
    // These tests assert the raw pen pressures the moves carried. The tablet response shapes and
    // delays pressure by design (it is on by default), so turn it off here and test it on its own.
    app.session.prefs.edit(|p| p.tools.tablet_pressure.enabled = false);
    let mut h = Harness::builder().with_size(vec2(900.0, 600.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            let ctx = ui.ctx().clone();
            if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            egui::CentralPanel::default().show(ui, |ui| crate::canvas::document_area(app, ui));
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
    h.run_steps(4);
    let v = &mut h.state_mut().ui.views[0];
    v.zoom = 1.0;
    v.center = [100.0, 50.0];
    v.fit_pending = false;
    h.run_steps(2);
    h
}

#[test]
fn details_adjustment_layer_brush_lift_stays_partial() {
    let _gpu = photocraft_testkit::gpu_lock();
    let built = std::panic::catch_unwind(|| {
        egui_kittest::Harness::builder()
            .with_size(egui::vec2(1100.0, 760.0))
            .with_pixels_per_point(1.0)
            .with_max_steps(64)
            .wgpu_setup(crate::gpu_canvas::wgpu_setup())
            .build_eframe(|cc| {
                PhotocraftApp::setup_context(&cc.egui_ctx, crate::theme::ThemeKind::ALL[0]);
                let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
                if let Some(rs) = cc.wgpu_render_state.as_ref() {
                    app.set_wgpu(rs.clone());
                }
                app.run("file.new", json!({"width": 300, "height": 200, "background": "white"})).unwrap();
                app.run("layer.newAdjustmentLayer.details", json!({"sharpness": 45, "clarity": 60})).unwrap();
                app.run("layer.renameLayer", json!({"name": "Details"})).unwrap();
                let bottom = app.session.active().unwrap().doc.layers[0].id;
                app.run("layer.select", json!({"layer": bottom.0})).unwrap();
                app.ui.tool = Tool::Brush;
                app.session.tools.brush.size = 30.0;
                app.session.tools.brush.smoothing.enabled = false;
                app.sync_views();
                app
            })
    });
    let Ok(mut h) = built else { return };
    h.run_steps(6);
    if !h.state().perf.gpu {
        eprintln!("skipping: the canvas fell back to the CPU here");
        return;
    }
    let p = h.state().last_canvas_rect.center();
    h.event(egui::Event::PointerMoved(p));
    h.run_steps(1);
    h.event(egui::Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.run_steps(2);
    for i in 1..=8 {
        h.event(egui::Event::PointerMoved(p + vec2(i as f32 * 8.0, 0.0)));
        h.run_steps(1);
    }
    h.event(egui::Event::PointerButton { pos: p + vec2(64.0, 0.0), button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(2);
    let app = h.state();
    assert!(app.committed_stroke.is_some(), "the brush commit took the live pixels");
    assert_ne!(app.perf.last_refresh, "gpu-full", "pen-up must not refresh the whole canvas");
    assert!(app.perf.last_refresh_px <= 120 * 60, "pen-up refresh stays in the last stroke tile, got {} px", app.perf.last_refresh_px);
}

fn screen(h: &Harness<'static, PhotocraftApp>, x: f32, y: f32) -> Pos2 {
    let app = h.state();
    let v = &app.ui.views[0];
    let xf = ViewXform {
        rect: crate::rulers::content_rect(app, app.last_canvas_rect),
        zoom: v.zoom,
        center: v.center,
        flip: app.ui.view.flip_horizontal,
        rotation: v.rotation,
        aspect: app.ui.view.display_aspect(),
    };
    xf.to_screen(x, y)
}

fn button(h: &mut Harness<'static, PhotocraftApp>, x: f32, y: f32, down: bool) {
    let p = screen(h, x, y);
    h.event(egui::Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE });
    h.run_steps(1);
}

fn move_to(h: &mut Harness<'static, PhotocraftApp>, x: f32, y: f32) {
    let p = screen(h, x, y);
    h.event(egui::Event::PointerMoved(p));
    h.run_steps(1);
}

/// The points of the committed `paint.stroke`.
fn committed_points(h: &Harness<'static, PhotocraftApp>) -> Vec<Vec<f64>> {
    let (_, p) = h.state().session.journal.iter().rev().find(|(id, _)| id == "paint.stroke").cloned().expect("a committed stroke");
    p["points"].as_array().expect("points").iter().map(|v| v.as_array().expect("point").iter().filter_map(Value::as_f64).collect()).collect()
}

#[test]
fn moves_before_the_drag_threshold_reach_the_stroke() {
    let mut h = harness();
    move_to(&mut h, 20.0, 50.0);
    button(&mut h, 20.0, 50.0, true);
    // Small steps, each well inside egui's click distance from the press.
    for x in [21.0, 22.0, 23.0] {
        move_to(&mut h, x, 50.0);
    }
    for x in [40.0, 60.0] {
        move_to(&mut h, x, 50.0);
    }
    button(&mut h, 60.0, 50.0, false);
    h.run_steps(2);
    let xs: Vec<f64> = committed_points(&h).iter().map(|p| p[0]).collect();
    for x in [21.0, 22.0, 23.0] {
        assert!(xs.iter().any(|v| (v - x).abs() < 0.01), "the move to {x} is part of the stroke: {xs:?}");
    }
}

#[test]
fn stroke_points_carry_increasing_times_from_zero() {
    let mut h = harness();
    move_to(&mut h, 20.0, 50.0);
    button(&mut h, 20.0, 50.0, true);
    for x in [30.0, 40.0, 50.0, 60.0] {
        move_to(&mut h, x, 50.0);
    }
    button(&mut h, 60.0, 50.0, false);
    h.run_steps(2);
    let pts = committed_points(&h);
    assert!(pts.len() >= 4, "{pts:?}");
    let times: Vec<f64> = pts.iter().map(|p| *p.get(6).expect("timeMs")).collect();
    assert_eq!(times.first().copied(), Some(0.0), "{times:?}");
    assert!(times.windows(2).all(|w| w[1] >= w[0]), "times never go back: {times:?}");
    assert!(times.last().copied().unwrap_or(0.0) > 0.0, "time advances over the frames: {times:?}");
}

/// Points of the drag in progress after holding the pointer still for a while.
fn held_points(h: &mut Harness<'static, PhotocraftApp>) -> (usize, usize) {
    move_to(h, 20.0, 50.0);
    button(h, 20.0, 50.0, true);
    move_to(h, 30.0, 50.0);
    let before = h.state().drag.as_ref().map_or(0, |d| d.points.len());
    h.run_steps(12);
    let after = h.state().drag.as_ref().map_or(0, |d| d.points.len());
    button(h, 30.0, 50.0, false);
    (before, after)
}

/// Build-up is off in this build (`bounded_for_render`), so a held pointer adds no timed
/// repeats: the stroke clock still runs, but nothing is emitted for it.
#[test]
fn a_held_airbrush_adds_no_timed_repeats() {
    let mut h = harness();
    h.state_mut().run("tools.setBrush", json!({"buildUp": true, "smoothing": {"amount": 0.0}})).unwrap();
    h.state_mut().run("file.new", json!({"width": 200, "height": 100, "background": "white"})).ok();
    let (before, after) = held_points(&mut h);
    assert_eq!(after, before, "Build-up is disabled, so a held pointer draws nothing more ({before} → {after})");
}

#[test]
fn a_held_plain_brush_adds_nothing() {
    let mut h = harness();
    h.state_mut().run("tools.setBrush", json!({"buildUp": false, "smoothing": {"amount": 0.0}})).unwrap();
    let (before, after) = held_points(&mut h);
    assert_eq!(after, before, "nothing changes with time, so nothing is repeated");
}

#[test]
fn spread_ms_spaces_a_frames_samples_after_the_last_point() {
    use crate::canvas::spread_ms;
    assert_eq!((0..4).map(|k| spread_ms(100.0, 116.0, k, 4)).collect::<Vec<_>>(), vec![104.0, 108.0, 112.0, 116.0]);
    assert_eq!(spread_ms(116.0, 116.0, 0, 3), 116.0, "a press frame's moves share its time");
    assert_eq!(spread_ms(120.0, 116.0, 0, 1), 116.0, "a clock that went back never goes below now");
    assert_eq!(spread_ms(f64::NAN, 116.0, 0, 1), 116.0);
}

#[test]
fn moves_in_one_frame_take_the_pressures_the_pen_reported_between_them() {
    use crate::stylus::PenSample;
    let mut h = harness();
    let pen = |p: f32| Some(PenSample { pressure: p, ..Default::default() });
    h.state().stylus.feed.set(pen(0.2));
    move_to(&mut h, 20.0, 50.0);
    button(&mut h, 20.0, 50.0, true);
    // One frame: three moves while the pen reported 0.4, 0.6 and 0.8. They go straight into the
    // next frame's raw input, as moves piling up during a slow frame do (kittest's `event`
    // delivers queued pointer moves one per frame).
    for (x, p) in [(30.0, 0.4), (40.0, 0.6), (50.0, 0.8)] {
        h.state().stylus.feed.set(pen(p));
        let q = screen(&h, x, 50.0);
        h.input_mut().events.push(egui::Event::PointerMoved(q));
    }
    h.run_steps(1);
    button(&mut h, 50.0, 50.0, false);
    h.run_steps(2);
    let pts = committed_points(&h);
    let tail: Vec<f64> = pts.iter().filter(|p| p[0] >= 29.0).map(|p| (p[2] * 100.0).round() / 100.0).collect();
    assert_eq!(tail.get(..3), Some(&[0.4, 0.6, 0.8][..]), "each move keeps its own pressure: {pts:?}");
}

#[test]
fn the_pressure_curve_shapes_the_committed_stroke() {
    use crate::stylus::PenSample;
    let mut h = harness();
    h.state_mut().run("prefs.set", json!({"path": "tools.pressureCurve", "value": [[0.0, 0.0], [0.3, 0.6], [1.0, 1.0]]})).unwrap();
    h.state().stylus.feed.set(Some(PenSample { pressure: 0.3, ..Default::default() }));
    move_to(&mut h, 20.0, 50.0);
    button(&mut h, 20.0, 50.0, true);
    for x in [40.0, 60.0] {
        h.state().stylus.feed.set(Some(PenSample { pressure: 0.3, ..Default::default() }));
        move_to(&mut h, x, 50.0);
    }
    button(&mut h, 60.0, 50.0, false);
    h.run_steps(2);
    let pts = committed_points(&h);
    assert!(pts.iter().all(|p| (p[2] - 0.6).abs() < 1e-3), "pen 0.3 through the curve is 0.6: {pts:?}");
}

#[test]
fn the_tablet_response_shapes_the_pressure_with_the_optimization_off() {
    use crate::stylus::PenSample;
    // The optimization only times the samples; it must not switch the response off. Folding the
    // flag into `enabled` handed the brush the raw reading — the old chain — and read the light
    // pressure at a stroke's start and its lift badly off.
    let mut h = harness();
    h.state_mut().session.prefs.edit(|p| p.tools.tablet_pressure.enabled = true);
    assert!(!h.state().session.prefs().tools.tablet_optimization, "the optimization stays opt-in");
    h.state().stylus.feed.set(Some(PenSample { pressure: 0.3, ..Default::default() }));
    move_to(&mut h, 20.0, 50.0);
    button(&mut h, 20.0, 50.0, true);
    for x in [40.0, 60.0] {
        h.state().stylus.feed.set(Some(PenSample { pressure: 0.3, ..Default::default() }));
        move_to(&mut h, x, 50.0);
    }
    button(&mut h, 60.0, 50.0, false);
    h.run_steps(2);
    let pts = committed_points(&h);
    // Elasticity 6 maps a 30 % press to about 8 %; the raw reading would be 30 %.
    assert!(pts.iter().all(|p| p[2] < 0.15), "the response shapes the press: {pts:?}");
    assert!(pts.iter().all(|p| p[2] >= 0.0095), "nothing paints below the 1 % floor: {pts:?}");
}
/// A Brush whose size follows pen pressure, painting on a new empty layer.
fn pressure_sized_brush(h: &mut Harness<'static, PhotocraftApp>) {
    let app = h.state_mut();
    app.run("layer.new.layer", json!({})).unwrap();
    let brush = json!({"size": 40, "hardness": 1.0, "smoothing": {"amount": 0.0}, "shapeDynamics": {"enabled": true, "size": {"control": "penPressure"}}});
    app.run("tools.setBrush", json!({ "brush": brush })).unwrap();
    h.run_steps(1);
}

/// Width in pixels of the paint on the active layer along row `y`.
fn painted_width(h: &Harness<'static, PhotocraftApp>, y: i32) -> usize {
    let st = h.state().session.active().expect("a document");
    let s = st.doc.layer(st.active_layer.expect("an active layer")).and_then(|l| l.surface()).expect("a raster layer");
    (0..200).filter(|x| s.rgba(*x, y)[3] > 0.5).count()
}

/// Press and release at (`x`, 50) in one frame, the pen reporting `samples` (`None`: cleared, as
/// a lifting pen or a mouse leaves it) before the UI runs: a tap shorter than a frame.
fn tap(h: &mut Harness<'static, PhotocraftApp>, x: f32, samples: &[Option<f32>]) {
    use crate::stylus::PenSample;
    move_to(h, x, 50.0);
    for p in samples {
        h.state().stylus.feed.set(p.map(|pressure| PenSample { pressure, ..Default::default() }));
    }
    let q = screen(h, x, 50.0);
    for pressed in [true, false] {
        h.input_mut().events.push(egui::Event::PointerButton { pos: q, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
    }
    h.run_steps(3);
}

#[test]
fn a_tap_shorter_than_a_frame_paints_at_the_pens_pressure() {
    // #1798: the pen lifted (its sample cleared) before the UI ran, so the tap read as a mouse
    // and painted a full-size dab whatever the pressure.
    let mut h = harness();
    pressure_sized_brush(&mut h);
    tap(&mut h, 50.0, &[Some(0.2), None]);
    assert!((committed_points(&h)[0][2] - 0.2).abs() < 1e-3, "{:?}", committed_points(&h));
    tap(&mut h, 150.0, &[Some(0.9), None]);
    assert!((committed_points(&h)[0][2] - 0.9).abs() < 1e-3, "{:?}", committed_points(&h));
    let st = h.state().session.active().unwrap();
    let s = st.doc.layer(st.active_layer.unwrap()).and_then(|l| l.surface()).unwrap();
    let width = |x0: i32, x1: i32| (x0..x1).filter(|x| s.rgba(*x, 50)[3] > 0.5).count() as f64;
    let (light, firm) = (width(0, 100), width(100, 200));
    assert!((light / 40.0 - 0.2).abs() < 0.1, "a light tap is a small dab: {light} px");
    assert!((firm / 40.0 - 0.9).abs() < 0.1, "a firm tap is a large dab: {firm} px");
}

#[test]
fn a_tap_never_paints_at_the_lifts_zero_pressure() {
    // X11 and a hovering macOS pen report pressure 0 around the contact.
    let mut h = harness();
    pressure_sized_brush(&mut h);
    tap(&mut h, 50.0, &[Some(0.0), Some(0.6), Some(0.0)]);
    assert!((committed_points(&h)[0][2] - 0.6).abs() < 1e-3, "{:?}", committed_points(&h));
}

#[test]
fn a_tap_over_two_frames_paints_at_the_pressure_it_reached() {
    use crate::stylus::PenSample;
    let mut h = harness();
    pressure_sized_brush(&mut h);
    let pen = |p: f32| Some(PenSample { pressure: p, ..Default::default() });
    move_to(&mut h, 50.0, 50.0);
    h.state().stylus.feed.set(pen(0.1));
    button(&mut h, 50.0, 50.0, true);
    h.state().stylus.feed.set(pen(0.5));
    h.state().stylus.feed.set(pen(0.0));
    button(&mut h, 50.0, 50.0, false);
    h.run_steps(2);
    let pts = committed_points(&h);
    assert_eq!(pts.len(), 1, "{pts:?}");
    assert!((pts[0][2] - 0.5).abs() < 1e-3, "the tap's peak, not its first touch: {pts:?}");
}

#[test]
fn a_mouse_tap_paints_a_full_dab() {
    let mut h = harness();
    pressure_sized_brush(&mut h);
    tap(&mut h, 50.0, &[]);
    assert_eq!(committed_points(&h)[0][2], 1.0);
    let w = painted_width(&h, 50) as f64;
    assert!((w - 40.0).abs() <= 3.0, "full size: {w} px");
}

#[test]
fn a_stroke_ends_at_the_last_pressure_the_pen_drew_with() {
    use crate::stylus::PenSample;
    // The lift either clears the pen (macOS proximity, a non-tablet button-up) or reports 0
    // (X11) before the UI runs the frame with the stroke's last moves.
    for lift in [None, Some(0.0)] {
        let mut h = harness();
        pressure_sized_brush(&mut h);
        let pen = |p: f32| Some(PenSample { pressure: p, ..Default::default() });
        h.state().stylus.feed.set(pen(0.4));
        move_to(&mut h, 20.0, 50.0);
        button(&mut h, 20.0, 50.0, true);
        for x in [30.0, 40.0] {
            h.state().stylus.feed.set(pen(0.4));
            move_to(&mut h, x, 50.0);
        }
        // One frame: the last moves, then the lift.
        for x in [50.0, 60.0] {
            h.state().stylus.feed.set(pen(0.4));
            let q = screen(&h, x, 50.0);
            h.input_mut().events.push(egui::Event::PointerMoved(q));
        }
        h.state().stylus.feed.set(lift.map(|p| PenSample { pressure: p, ..Default::default() }));
        let q = screen(&h, 60.0, 50.0);
        h.input_mut().events.push(egui::Event::PointerButton { pos: q, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
        h.run_steps(3);
        let pts = committed_points(&h);
        assert!(pts.iter().all(|p| (p[2] - 0.4).abs() < 1e-3), "lift {lift:?}: no full or zero pressure dab at the end: {pts:?}");
    }
}

#[test]
fn releasing_a_stroke_commits_the_live_pixels_and_replays_identically() {
    let mut h = harness();
    h.state_mut().run("tools.setBrush", json!({"brush": {"size": 14, "hardness": 0.2}, "smoothing": {"amount": 0.3}})).unwrap();
    move_to(&mut h, 20.0, 50.0);
    button(&mut h, 20.0, 50.0, true);
    for (x, y) in [(40.0, 30.0), (70.0, 60.0), (110.0, 40.0), (150.0, 70.0)] {
        move_to(&mut h, x, y);
    }
    button(&mut h, 150.0, 70.0, false);
    h.run_steps(2);
    let app = h.state();
    let st = app.session.active().unwrap();
    let committed = app.committed_stroke.as_ref().expect("the commit took the live stroke's pixels");
    assert_eq!((committed.doc, committed.revision), (st.doc.id, st.revision));
    // Replaying the journaled command from scratch gives the same pixels.
    let (_, p) = app.session.journal.iter().rev().find(|(id, _)| id == "paint.stroke").cloned().unwrap();
    let mut fresh = photocraft_engine::Session::new();
    fresh.execute("file.new", json!({"width": 200, "height": 100, "background": "white"})).unwrap();
    fresh.execute("tools.setBrush", json!({"brush": {"size": 14, "hardness": 0.2}, "smoothing": {"amount": 0.3}})).unwrap();
    fresh.execute("paint.stroke", p).unwrap();
    let a = photocraft_compose::render(&st.doc, st.doc.bounds());
    let b = photocraft_compose::render(&fresh.active().unwrap().doc, st.doc.bounds());
    assert_eq!(a.px.len(), b.px.len());
    assert!(a.px.iter().zip(&b.px).all(|(x, y)| x == y), "live commit and replay differ");
}

#[test]
fn a_committed_stroke_refreshes_only_what_each_cache_had_not_shown() {
    use crate::canvas::CommittedStroke;
    let r = |x: i32| photocraft_geom::Rect::new(x, 0, x + 10, 10);
    let c = CommittedStroke::for_test(100, vec![r(0), r(20), r(40)]);
    assert_eq!(c.since(103), Some(photocraft_geom::Rect::EMPTY), "showed the last step: nothing");
    assert_eq!(c.since(102), Some(r(40)), "one step behind: that step");
    assert_eq!(c.since(0), Some(r(0).union(&r(20)).union(&r(40))), "never showed the stroke: all of it");
    assert_eq!(c.since(99), None, "not a key of this stroke");
}

/// A stroke that grows a layer with a Gradient Overlay lays the one gradient out again over the
/// whole layer (#4053): the canvas, which already showed the live stroke, still repaints where
/// the earlier strokes are, not just the new stroke's own pixels (it repainted nothing, leaving
/// one gradient per stroke).
#[test]
fn a_committed_stroke_repaints_a_gradient_overlay_over_the_whole_layer() {
    let mut h = harness();
    h.state_mut().run("layer.new.layer", json!({})).unwrap();
    h.state_mut().run("layer.layerStyle.gradientOverlay", json!({"from": "#ff0000", "to": "#0000ff", "angle": 0})).unwrap();
    h.state_mut().run("tools.setBrush", json!({"brush": {"size": 10, "hardness": 1.0}})).unwrap();
    let drag = |h: &mut Harness<'static, PhotocraftApp>, pts: &[(f32, f32)]| {
        move_to(h, pts[0].0, pts[0].1);
        button(h, pts[0].0, pts[0].1, true);
        for (x, y) in &pts[1..] {
            move_to(h, *x, *y);
        }
        let (x, y) = pts[pts.len() - 1];
        button(h, x, y, false);
        h.run_steps(2);
    };
    drag(&mut h, &[(20.0, 20.0), (30.0, 25.0), (40.0, 30.0)]);
    drag(&mut h, &[(150.0, 60.0), (160.0, 70.0), (170.0, 80.0)]);
    let app = h.state();
    let idx = app.session.active_index().unwrap();
    let st = app.session.active().unwrap();
    let c = app.committed_stroke.as_ref().expect("the commit took the live stroke's pixels");
    assert_eq!(c.revision, st.revision);
    // A cache that showed the live stroke's last step.
    let missed = crate::canvas::damage_since(app, idx, (st.revision - 1, c.last_key()), (st.revision, 0), 0, (st.damage_from(), st.last_damage)).unwrap();
    assert!(missed.contains(25, 25), "the gradient around the first stroke is repainted: {missed:?}");
}

#[test]
fn the_stroke_trace_times_each_frame_of_a_stroke_and_ends_on_release() {
    // The app's hooks around the canvas (`raw_input_hook` starts a frame, `ui` ends it); the
    // canvas times the live stroke and the release's commit itself.
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 200, "height": 100, "background": "white"})).unwrap();
    app.sync_views();
    app.ui.tool = Tool::Brush;
    app.stroke_trace.output = crate::stroke_trace::Output::Stderr;
    let mut h = Harness::builder().with_size(vec2(900.0, 600.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            let ctx = ui.ctx().clone();
            if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            let t0 = crate::gpu_canvas::now_ms();
            let moves = ctx.input(|i| i.raw.events.iter().filter(|e| matches!(e, egui::Event::PointerMoved(_))).count());
            app.perf.stage.start(t0, moves);
            app.perf.stage.ui_start(t0, Some(0.004));
            egui::CentralPanel::default().show(ui, |ui| crate::canvas::document_area(app, ui));
            app.finish_frame(&ctx, crate::gpu_canvas::now_ms() - t0);
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
    h.run_steps(4);
    move_to(&mut h, 20.0, 50.0);
    button(&mut h, 20.0, 50.0, true);
    for x in [40.0, 60.0, 80.0, 100.0, 120.0] {
        move_to(&mut h, x, 50.0);
    }
    assert!(h.state().stroke_trace.last.is_none(), "the stroke is still being drawn");
    button(&mut h, 120.0, 50.0, false);
    h.run_steps(2);
    let s = h.state().stroke_trace.last.clone().expect("releasing ends the stroke's trace");
    assert!(s.frames >= 6, "{s:?}");
    assert!(s.stroke[1] > 0.0 && s.ui[0] >= s.stroke[0], "{s:?}");
    assert_eq!(s.moves[1], 1.0, "one move per test frame: {s:?}");
    assert_eq!(s.backend, "", "the app's adapter (none in a test)");
}

/// A Clone Stamp stroke through the canvas renders the points its commit gets (position and
/// pressure, no tilt or times), so the commit can take the live pixels; they are what replaying
/// the journaled command paints.
#[test]
fn releasing_a_clone_stamp_stroke_commits_what_a_replay_paints() {
    let setup = |run: &mut dyn FnMut(&str, Value)| {
        run("tools.setBrush", json!({"brush": {"size": 16, "hardness": 0.4}}));
        run("paint.stroke", json!({"points": [[10, 20], [190, 80]], "size": 30, "hardness": 0.5, "color": "#2060c0"}));
        run("cloneSource.set", json!({"source": [40, 30]}));
    };
    let mut h = harness();
    setup(&mut |id, p| {
        h.state_mut().run(id, p).unwrap();
    });
    h.state_mut().ui.tool = Tool::CloneStamp;
    h.run_steps(1);
    move_to(&mut h, 60.0, 50.0);
    button(&mut h, 60.0, 50.0, true);
    for (x, y) in [(80.0, 40.0), (110.0, 60.0), (140.0, 45.0), (170.0, 65.0)] {
        move_to(&mut h, x, y);
    }
    let shown = crate::canvas::live_retouch_points(h.state()).expect("a live Clone Stamp stroke");
    button(&mut h, 170.0, 65.0, false);
    h.run_steps(2);
    let app = h.state();
    let (_, p) = app.session.journal.iter().rev().find(|(id, _)| id == "paint.cloneStamp").cloned().expect("a committed Clone Stamp stroke");
    let committed: Vec<_> = p["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| photocraft_engine::paint::StrokePoint::new(q[0].as_f64().unwrap(), q[1].as_f64().unwrap(), q[2].as_f64().unwrap() as f32))
        .collect();
    assert!(shown.len() > 1 && committed.starts_with(&shown), "live {shown:?} vs committed {committed:?}");
    let mut fresh = photocraft_engine::Session::new();
    fresh.execute("file.new", json!({"width": 200, "height": 100, "background": "white"})).unwrap();
    setup(&mut |id, p| {
        fresh.execute(id, p).unwrap();
    });
    fresh.execute("paint.cloneStamp", p).unwrap();
    let st = app.session.active().unwrap();
    let a = photocraft_compose::render(&st.doc, st.doc.bounds());
    let b = photocraft_compose::render(&fresh.active().unwrap().doc, st.doc.bounds());
    assert_eq!(a.px.len(), b.px.len());
    assert!(a.px.iter().zip(&b.px).all(|(x, y)| x == y), "live commit and replay differ");
}

/// A Blur, Smudge or Dodge stroke through the canvas: releasing it commits the pixels its live
/// stroke drew (`Session::offer_live_dab`), which are what replaying the journaled command paints.
#[test]
fn releasing_a_sequential_dab_stroke_commits_what_a_replay_paints() {
    for (tool, cmd) in [(Tool::Blur, "paint.blur"), (Tool::Smudge, "paint.smudge"), (Tool::Dodge, "paint.dodge")] {
        let setup = |run: &mut dyn FnMut(&str, Value)| {
            run("tools.setBrush", json!({"brush": {"size": 24, "hardness": 0.2}}));
            run("paint.stroke", json!({"points": [[10, 20], [190, 80]], "size": 30, "hardness": 0.5, "color": "#2060c0"}));
        };
        let mut h = harness();
        setup(&mut |id, p| {
            h.state_mut().run(id, p).unwrap();
        });
        h.state_mut().ui.tool = tool;
        h.run_steps(1);
        move_to(&mut h, 40.0, 30.0);
        button(&mut h, 40.0, 30.0, true);
        for (x, y) in [(70.0, 40.0), (100.0, 55.0), (130.0, 50.0), (160.0, 70.0)] {
            move_to(&mut h, x, y);
        }
        assert!(h.state().live_stroke.is_some(), "{cmd}: a live stroke");
        h.state_mut().retouch_from_live = false;
        button(&mut h, 160.0, 70.0, false);
        h.run_steps(2);
        let app = h.state();
        assert!(app.retouch_from_live, "{cmd}: the release took the live pixels instead of rendering the stroke again");
        let (_, p) = app.session.journal.iter().rev().find(|(id, _)| id == cmd).cloned().expect("a committed stroke");
        let mut fresh = photocraft_engine::Session::new();
        fresh.execute("file.new", json!({"width": 200, "height": 100, "background": "white"})).unwrap();
        setup(&mut |id, p| {
            fresh.execute(id, p).unwrap();
        });
        let replayed = fresh.execute(cmd, p).unwrap();
        assert!(replayed.get("fromLive").is_none());
        let st = app.session.active().unwrap();
        let a = photocraft_compose::render(&st.doc, st.doc.bounds());
        let b = photocraft_compose::render(&fresh.active().unwrap().doc, st.doc.bounds());
        assert_eq!(a.px.len(), b.px.len());
        assert!(a.px.iter().zip(&b.px).all(|(x, y)| x == y), "{cmd}: live commit and replay differ");
    }
}

/// Pressure changes Smudge's painted footprint, but not the square of colour it carries.
/// Exercise the actual pen → live preview → release handoff → journal replay, then undo/redo.
#[test]
fn pressure_sized_smudge_release_matches_replay_and_undo_redo() {
    use crate::stylus::PenSample;

    let setup = |run: &mut dyn FnMut(&str, Value)| {
        run("tools.setBrush", json!({"brush": {"size":40,"hardness":0.7,"pressureSize":true,"smoothing":{"amount":0.4}}}));
        run("paint.stroke", json!({"points":[[10,20],[190,80]],"size":30,"color":"#2060c0"}));
    };
    let mut h = harness();
    h.state_mut().ui.tool = Tool::Smudge;
    h.run_steps(1);
    setup(&mut |id, p| {
        h.state_mut().run(id, p).unwrap();
    });
    let before = h.state().session.active().unwrap().doc.clone();
    h.state_mut().ui.tool_options.strength = 80.0;
    h.run_steps(1);
    let pen = |pressure| Some(PenSample { pressure, ..Default::default() });
    h.state().stylus.feed.set(pen(0.1));
    move_to(&mut h, 40.0, 30.0);
    button(&mut h, 40.0, 30.0, true);
    for (x, y, pressure) in [(65.0, 40.0, 0.4), (100.0, 55.0, 1.0), (140.0, 70.0, 0.7), (60.0, 40.0, 0.2)] {
        h.state().stylus.feed.set(pen(pressure));
        move_to(&mut h, x, y);
    }
    assert!(h.state().live_stroke.is_some());
    button(&mut h, 60.0, 40.0, false);
    h.run_steps(2);
    assert!(h.state().retouch_from_live, "release must actually reuse the live pixels");
    let (_, params) = h.state().session.journal.iter().rev().find(|(id, _)| id == "paint.smudge").cloned().unwrap();
    let points = params["points"].as_array().unwrap();
    assert!(points.iter().any(|p| p[2].as_f64().unwrap() < 0.2));
    assert!(points.iter().any(|p| p[2].as_f64().unwrap() > 0.9));

    let mut fresh = photocraft_engine::Session::new();
    fresh.execute("file.new", json!({"width":200,"height":100,"background":"white"})).unwrap();
    setup(&mut |id, p| {
        fresh.execute(id, p).unwrap();
    });
    assert_eq!(h.state().session.tools.brush, fresh.tools.brush, "replay uses the Smudge tool's actual brush");
    assert!(
        photocraft_compose::render(&before, before.bounds()).px == photocraft_compose::render(&fresh.active().unwrap().doc, before.bounds()).px,
        "the replay fixture starts with identical pixels"
    );
    assert!(fresh.execute("paint.smudge", params).unwrap().get("fromLive").is_none());
    let committed = h.state().session.active().unwrap().doc.clone();
    let expected = photocraft_compose::render(&fresh.active().unwrap().doc, committed.bounds());
    assert!(photocraft_compose::render(&committed, committed.bounds()).px == expected.px, "live commit and replay must paint identical pixels");
    h.state_mut().run("edit.undo", json!({})).unwrap();
    assert_eq!(h.state().session.active().unwrap().doc, before);
    h.state_mut().run("edit.redo", json!({})).unwrap();
    assert_eq!(h.state().session.active().unwrap().doc, committed);
}

/// The same 160 px straight stroke, handed to the canvas at three pointer speeds, must paint
/// exactly the same pixels: the dab pitch is a distance rule, so how fast the pointer crossed
/// that distance cannot change where the stamps land.
#[test]
fn stamp_distance_does_not_follow_the_pointer_speed() {
    let mut painted: Vec<Vec<f32>> = Vec::new();
    for step in [2.0_f32, 10.0, 40.0] {
        let mut h = harness();
        h.state_mut().run("tools.setBrush", json!({"brush": {"size": 20, "hardness": 1.0, "spacing": 0.5, "smoothing": {"amount": 0.0}}})).unwrap();
        h.state_mut().run("layer.new.layer", json!({})).unwrap();
        h.run_steps(1);
        move_to(&mut h, 20.0, 50.0);
        button(&mut h, 20.0, 50.0, true);
        let mut x = 20.0f32;
        while x < 180.0 {
            x = (x + step).min(180.0);
            move_to(&mut h, x, 50.0);
        }
        button(&mut h, 180.0, 50.0, false);
        h.run_steps(2);
        let st = h.state().session.active().expect("a document");
        let s = st.doc.layer(st.active_layer.expect("an active layer")).and_then(|l| l.surface()).expect("a raster layer");
        let mut row = Vec::new();
        for y in 0..100 {
            for xx in 0..200 {
                row.push(s.rgba(xx, y)[3]);
            }
        }
        painted.push(row);
    }
    for (i, other) in painted.iter().enumerate().skip(1) {
        assert_eq!(painted[0].len(), other.len());
        let worst = painted[0].iter().zip(other).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
        assert!(worst < 1.0 / 255.0, "speed {} paints different pixels: worst channel {worst}", [2.0, 10.0, 40.0][i]);
    }
}