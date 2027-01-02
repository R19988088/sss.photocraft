//! The Pen's modifiers while drawing, through the real canvas (#3306): ⌥/Alt breaks the handle
//! being pulled out and grabs either of the last anchor's handles alone, and dragging on the first
//! anchor closes the path with that anchor's handles pulled out.

use egui::{Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use serde_json::json;

use crate::PhotocraftApp;
use crate::canvas::ViewXform;
use crate::state::Tool;

fn harness() -> Harness<'static, PhotocraftApp> {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.run("file.new", json!({"width": 200, "height": 150})).unwrap();
    app.sync_views();
    app.ui.tool = Tool::Pen;
    let mut h = Harness::builder().with_size(vec2(900.0, 600.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            let ctx = ui.ctx().clone();
            if !ctx.fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            crate::shortcuts::handle(app, &ctx);
            egui::CentralPanel::default().show(ui, |ui| crate::canvas::document_area(app, ui));
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::ALL[0]);
    h.run_steps(4);
    let v = &mut h.state_mut().ui.views[0];
    v.zoom = 1.0;
    v.center = [100.0, 75.0];
    v.fit_pending = false;
    h.run_steps(2);
    h
}

fn screen(h: &Harness<'static, PhotocraftApp>, p: [f32; 2]) -> Pos2 {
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
    xf.to_screen(p[0], p[1])
}

fn mods(h: &mut Harness<'static, PhotocraftApp>, m: Modifiers) {
    h.event(egui::Event::ModifiersChanged(m));
    h.run_steps(1);
}

fn button(h: &mut Harness<'static, PhotocraftApp>, p: Pos2, down: bool, m: Modifiers) {
    h.event(egui::Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: down, modifiers: m });
    h.run_steps(1);
}

fn move_to(h: &mut Harness<'static, PhotocraftApp>, from: [f32; 2], to: [f32; 2]) {
    for i in 1..=6 {
        let t = i as f32 / 6.0;
        let q = screen(h, [from[0] + (to[0] - from[0]) * t, from[1] + (to[1] - from[1]) * t]);
        h.event(egui::Event::PointerMoved(q));
        h.run_steps(1);
    }
}

/// A drag from `pts[0]` through the other points; `alt_from` is the index of the point from
/// which ⌥/Alt is held (`Some(0)`: before the press).
fn drag(h: &mut Harness<'static, PhotocraftApp>, pts: &[[f32; 2]], alt_from: Option<usize>) {
    let held = |i: usize| if alt_from.is_some_and(|a| i >= a) { Modifiers::ALT } else { Modifiers::NONE };
    let p = screen(h, pts[0]);
    mods(h, held(0));
    h.event(egui::Event::PointerMoved(p));
    h.run_steps(1);
    button(h, p, true, held(0));
    for (i, w) in pts.windows(2).enumerate() {
        mods(h, held(i + 1));
        move_to(h, w[0], w[1]);
    }
    let end = *pts.last().unwrap();
    button(h, screen(h, end), false, held(pts.len() - 1));
    mods(h, Modifiers::NONE);
    h.run_steps(1);
}

fn click(h: &mut Harness<'static, PhotocraftApp>, p: [f32; 2]) {
    drag(h, &[p], None);
}

fn near(a: [f64; 2], b: [f64; 2]) -> bool {
    (a[0] - b[0]).abs() < 0.05 && (a[1] - b[1]).abs() < 0.05
}

#[test]
fn space_repositions_a_pen_anchor_and_keeps_its_handles() {
    let mut h = harness();
    h.state_mut().ui.extras.snap = false;
    click(&mut h, [20.0, 20.0]);
    let center = h.state().ui.views[0].center;
    let p = screen(&h, [80.0, 50.0]);
    h.event(egui::Event::PointerMoved(p));
    button(&mut h, p, true, Modifiers::NONE);
    move_to(&mut h, [80.0, 50.0], [100.0, 60.0]);
    h.event(egui::Event::Key { key: Key::Space, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(1);
    move_to(&mut h, [100.0, 60.0], [120.0, 90.0]);
    let k = h.state().ui.pen.as_ref().unwrap().knots[1];
    assert!(near(k[0], [100.0, 80.0]) && near(k[1], [80.0, 70.0]) && near(k[2], [120.0, 90.0]), "anchor and handles moved together: {k:?}");
    assert_eq!(h.state().ui.views[0].center, center, "the canvas never pans");
    h.event(egui::Event::Key { key: Key::Space, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(1);
    move_to(&mut h, [120.0, 90.0], [130.0, 80.0]);
    let p = screen(&h, [130.0, 80.0]);
    button(&mut h, p, false, Modifiers::NONE);
    let k = h.state().ui.pen.as_ref().unwrap().knots[1];
    assert!(near(k[0], [100.0, 80.0]) && near(k[1], [70.0, 80.0]) && near(k[2], [130.0, 80.0]), "releasing Space resumes handle shaping: {k:?}");
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert!(h.state().session.active().unwrap().doc.work_path.is_some());
}

#[test]
fn alt_breaks_the_handle_being_dragged_and_grabs_the_last_outgoing_handle() {
    let mut h = harness();
    click(&mut h, [20.0, 20.0]);
    // Drag out a smooth anchor, then hold ⌥ halfway: the incoming handle stays where it was.
    drag(&mut h, &[[100.0, 20.0], [120.0, 40.0], [100.0, 60.0]], Some(2));
    let pen = h.state().ui.pen.clone().unwrap();
    let k = pen.knots[1];
    assert!(near(k[1], [80.0, 0.0]), "incoming handle stayed put: {k:?}");
    assert!(near(k[2], [100.0, 60.0]), "outgoing handle followed the pointer: {k:?}");

    // ⌥-drag the outgoing handle's end: it turns alone and no anchor is added.
    drag(&mut h, &[[100.0, 60.0], [140.0, 20.0]], Some(0));
    let pen = h.state().ui.pen.clone().unwrap();
    assert_eq!(pen.knots.len(), 2, "no new anchor on the handle");
    assert!(near(pen.knots[1][1], [80.0, 0.0]) && near(pen.knots[1][2], [140.0, 20.0]), "{:?}", pen.knots[1]);

    click(&mut h, [150.0, 120.0]);
    h.key_press(Key::Enter);
    h.run_steps(2);
    let doc = &h.state().session.active().unwrap().doc;
    let k = &doc.work_path.as_ref().unwrap().subpaths[0].knots[1];
    assert!(!k.smooth, "the broken handle is a cusp in the work path");
    assert!(near([k.out_ctrl.x, k.out_ctrl.y], [140.0, 20.0]));
}

/// #6077: both handles of the last anchor are drawn, so ⌥/Alt grabs either one, as in Photoshop.
/// Dragging the incoming handle turns it alone; the outgoing handle and the anchors stay put.
#[test]
fn alt_drag_turns_the_last_anchors_incoming_handle_alone() {
    let mut h = harness();
    click(&mut h, [20.0, 20.0]);
    drag(&mut h, &[[100.0, 20.0], [120.0, 40.0]], None);
    let k = h.state().ui.pen.clone().unwrap().knots[1];
    assert!(near(k[1], [80.0, 0.0]) && near(k[2], [120.0, 40.0]), "smooth anchor pulled out: {k:?}");

    drag(&mut h, &[[80.0, 0.0], [60.0, 30.0]], Some(0));
    let pen = h.state().ui.pen.clone().unwrap();
    assert_eq!(pen.knots.len(), 2, "no new anchor on the handle");
    let k = pen.knots[1];
    assert!(near(k[0], [100.0, 20.0]), "the anchor stayed put: {k:?}");
    assert!(near(k[1], [60.0, 30.0]), "the incoming handle followed the pointer: {k:?}");
    assert!(near(k[2], [120.0, 40.0]), "the outgoing handle stayed put: {k:?}");

    click(&mut h, [150.0, 120.0]);
    h.key_press(Key::Enter);
    h.run_steps(2);
    let doc = &h.state().session.active().unwrap().doc;
    let k = &doc.work_path.as_ref().unwrap().subpaths[0].knots[1];
    assert!(!k.smooth, "the broken handle is a cusp in the work path");
    assert!(near([k.in_ctrl.x, k.in_ctrl.y], [60.0, 30.0]) && near([k.out_ctrl.x, k.out_ctrl.y], [120.0, 40.0]));
}

#[test]
fn opening_a_new_document_finishes_the_previous_pen_path() {
    let mut h = harness();
    click(&mut h, [20.0, 20.0]);
    click(&mut h, [120.0, 20.0]);
    assert_eq!(h.state().ui.pen.as_ref().map(|p| p.knots.len()), Some(2));
    let original = h.state().session.active().unwrap().doc.id;

    h.state_mut().run("file.new", json!({"width": 300, "height": 200})).unwrap();
    assert!(h.state().ui.pen.is_none(), "the Pen draft must not overlay the new document");
    let docs = h.state().session.documents();
    assert_eq!(docs.len(), 2);
    assert_eq!(docs[0].doc.id, original);
    assert_eq!(docs[0].doc.work_path.as_ref().unwrap().subpaths[0].knots.len(), 2);
    assert!(docs[1].doc.work_path.is_none(), "the new document starts with no path");
}

#[test]
fn dragging_on_the_first_anchor_closes_with_its_handles_in_one_step() {
    let mut h = harness();
    let before = h.state().session.active().unwrap().history.past_len();
    for p in [[20.0, 20.0], [120.0, 20.0], [120.0, 100.0]] {
        click(&mut h, p);
    }
    drag(&mut h, &[[20.0, 20.0], [40.0, 0.0]], None);
    assert!(h.state().ui.pen.is_none(), "the path is finished");
    let st = h.state().session.active().unwrap();
    assert_eq!(st.history.past_len(), before + 1, "one History step");
    let sp = &st.doc.work_path.as_ref().unwrap().subpaths[0];
    assert!(sp.closed && sp.knots.len() == 3, "closed, without an extra anchor: {sp:?}");
    let k = &sp.knots[0];
    assert!(near([k.in_ctrl.x, k.in_ctrl.y], [0.0, 40.0]) && near([k.out_ctrl.x, k.out_ctrl.y], [40.0, 0.0]), "{k:?}");
    assert!(k.smooth);

    // A plain click on a smooth first anchor closes without touching its handles. This path is
    // drawn over the anchors of the one just finished, which Auto Add/Delete would delete (#4144).
    h.state_mut().ui.tool_options.pen_auto_add_delete = false;
    drag(&mut h, &[[20.0, 20.0], [40.0, 20.0]], None);
    click(&mut h, [120.0, 20.0]);
    click(&mut h, [120.0, 100.0]);
    click(&mut h, [20.0, 20.0]);
    // The second path joins the Work Path as its last subpath (#4721).
    let subs = h.state().session.active().unwrap().doc.work_path.clone().unwrap().subpaths;
    assert_eq!(subs.len(), 2, "the first path stays");
    let sp = subs.last().unwrap();
    let k = &sp.knots[0];
    assert!(sp.closed && sp.knots.len() == 3);
    assert!(near([k.in_ctrl.x, k.in_ctrl.y], [0.0, 20.0]) && near([k.out_ctrl.x, k.out_ctrl.y], [40.0, 20.0]), "{k:?}");
}

/// ⌥-dragging an anchor of the path being drawn converts that anchor to a smooth point with
/// symmetric dual handles, as in figure 3 — never an extra anchor with a single handle.
#[test]
fn alt_drag_on_a_pen_anchor_pulls_out_symmetric_handles_without_adding_an_anchor() {
    let mut h = harness();
    for p in [[20.0, 20.0], [100.0, 20.0], [160.0, 20.0]] {
        click(&mut h, p);
    }
    drag(&mut h, &[[100.0, 20.0], [100.0, 60.0]], Some(0));
    let pen = h.state().ui.pen.clone().unwrap();
    assert_eq!(pen.knots.len(), 3, "no anchor added on the dragged one");
    let k = pen.knots[1];
    assert_eq!(k[0], [100.0, 20.0], "anchor stays put");
    assert!(near(k[1], [100.0, -20.0]) && near(k[2], [100.0, 60.0]), "symmetric dual handles: {k:?}");
    assert!(!pen.unlinked.contains(&1));

    drag(&mut h, &[[160.0, 20.0], [180.0, 60.0]], Some(0));
    let pen = h.state().ui.pen.clone().unwrap();
    assert_eq!(pen.knots.len(), 3, "no anchor added on the last one either");
    let k = pen.knots[2];
    assert!(near(k[0], [160.0, 20.0]) && near(k[1], [140.0, -20.0]) && near(k[2], [180.0, 60.0]), "symmetric dual handles: {k:?}");
}

/// The accent round handle end painted at `at` (vector_ui::draw_handle).
fn handle_dot_painted(h: &Harness<'static, PhotocraftApp>, at: Pos2) -> bool {
    let accent = crate::theme::Tokens::get(&h.ctx).accent;
    h.output().shapes.iter().any(|c| matches!(&c.shape, egui::Shape::Circle(c) if c.radius == 3.0 && c.center.distance(at) < 1.0 && c.fill == accent))
}

/// After ⌥-dragging an anchor of the Pen draft (and after committing it), both symmetric handles
/// remain visibly painted — not just stored in the geometry.
#[test]
fn alt_converted_pen_anchor_keeps_both_handles_painted_after_release_and_commit() {
    let mut h = harness();
    h.state_mut().ui.extras.snap = false;
    for p in [[40.0, 40.0], [100.0, 40.0], [160.0, 40.0]] {
        click(&mut h, p);
    }
    drag(&mut h, &[[100.0, 40.0], [140.0, 40.0]], Some(0));
    let anchor = screen(&h, [100.0, 40.0]);
    let (in_end, out_end) = (screen(&h, [60.0, 40.0]), screen(&h, [140.0, 40.0]));
    assert!(handle_dot_painted(&h, in_end) && handle_dot_painted(&h, out_end), "both draft handles are painted after release");
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert!(h.state().ui.pen.is_none() && h.state().session.active().unwrap().doc.work_path.is_some());
    assert_eq!(h.state().ui.direct_selection.target, Some(crate::direct_select::PathRef::Work));
    assert!(handle_dot_painted(&h, anchor) == false, "the anchor itself is a square, not a dot");
    assert!(handle_dot_painted(&h, in_end) && handle_dot_painted(&h, out_end), "both committed handles are painted");
}

/// ⌥-dragging an anchor of a finished shape layer shows both handles after releasing, as the
/// Direct Selection tool does.
#[test]
fn alt_converted_shape_anchor_shows_both_handles_after_release() {
    let mut h = harness();
    h.state_mut().ui.extras.snap = false;
    let id = h.state_mut().run("shape.create", json!({"kind": "rect", "rect": [40, 40, 80, 80], "fill": "#ff0000"})).unwrap()["layer"]
        .as_u64()
        .unwrap();
    h.run_steps(2);
    drag(&mut h, &[[120.0, 120.0], [150.0, 120.0]], Some(0));
    assert_eq!(h.state().ui.direct_selection.target, Some(crate::direct_select::PathRef::Layer(id)));
    assert_eq!(h.state().ui.direct_selection.anchors, vec![[0, 2]]);
    assert!(handle_dot_painted(&h, screen(&h, [90.0, 120.0])), "incoming handle is painted");
    assert!(handle_dot_painted(&h, screen(&h, [150.0, 120.0])), "outgoing handle is painted");
}

/// #5702: a finished work path showed again whenever the Pen came back, and ⌫ / Delete reached
/// Edit › Clear (the pixels under it) instead, so the path looked impossible to delete. With the
/// Pen the key deletes the path, in one undoable step, and leaves the pixels; other tools keep
/// Edit › Clear.
#[test]
fn delete_with_the_pen_deletes_the_finished_work_path_not_the_pixels() {
    let mut h = harness();
    h.state_mut().run("layer.new.layer", json!({})).unwrap();
    h.state_mut()
        .session
        .edit("paint", |doc, a| {
            doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(0, 0, 200, 150), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
    for p in [[20.0, 20.0], [120.0, 20.0], [120.0, 100.0]] {
        click(&mut h, p);
    }
    h.key_press(Key::Enter);
    h.run_steps(2);
    let work = |h: &Harness<'static, PhotocraftApp>| h.state().session.active().unwrap().doc.work_path.is_some();
    let red = |h: &Harness<'static, PhotocraftApp>| {
        let st = h.state().session.active().unwrap();
        st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().rgba(60, 60) == [1.0, 0.0, 0.0, 1.0]
    };
    assert!(work(&h) && h.state().ui.pen.is_none(), "a finished work path");
    let steps = h.state().session.active().unwrap().history.past_len();

    h.key_press(Key::Delete);
    h.run_steps(2);
    assert!(!work(&h), "Delete deletes the work path");
    assert!(red(&h), "and leaves the pixels under it");
    assert_eq!(h.state().session.active().unwrap().history.past_len(), steps + 1, "one History step");
    h.state_mut().run("edit.undo", json!({})).unwrap();
    assert!(work(&h), "Undo brings it back");

    h.state_mut().ui.tool = Tool::PathSelection;
    h.key_press(Key::Backspace);
    h.run_steps(2);
    assert!(!work(&h), "Backspace with Path Selection deletes it too");
    h.state_mut().run("edit.undo", json!({})).unwrap();

    h.state_mut().ui.tool = Tool::Brush;
    h.key_press(Key::Delete);
    h.run_steps(2);
    assert!(work(&h), "another tool's Delete is Edit › Clear, not Delete Path");
}

fn space(h: &mut Harness<'static, PhotocraftApp>, down: bool) {
    h.event(egui::Event::Key { key: Key::Space, physical_key: None, pressed: down, repeat: false, modifiers: Modifiers::NONE });
    h.run_steps(1);
}

/// Did the last frame paint the Pen's path in progress: an accent polyline starting at `at`, its
/// first anchor on screen (`vector_ui::draw_overlay`)?
fn pen_path_painted(h: &Harness<'static, PhotocraftApp>, at: Pos2) -> bool {
    let accent = crate::theme::Tokens::get(&h.ctx).accent;
    h.output().shapes.iter().any(|c| match &c.shape {
        egui::Shape::Path(p) => {
            p.stroke.width == 1.5
                && matches!(p.stroke.color, egui::epaint::ColorMode::Solid(col) if col == accent)
                && p.points.len() >= 2
                && p.points[0].distance(at) < 1.0
        }
        _ => false,
    })
}

/// #6592: holding Space to pan with the Hand keeps the Pen's path in progress, and shows it, as in
/// Photoshop.
#[test]
fn space_pan_keeps_the_pen_path_in_progress_visible() {
    let mut h = harness();
    click(&mut h, [20.0, 20.0]);
    click(&mut h, [100.0, 20.0]);
    assert_eq!(h.state().ui.pen.as_ref().map(|p| p.knots.len()), Some(2));
    let p = screen(&h, [150.0, 100.0]);
    h.event(egui::Event::PointerMoved(p));
    h.run_steps(1);
    assert!(pen_path_painted(&h, screen(&h, [20.0, 20.0])), "drawn before Space");
    space(&mut h, true);
    assert!(pen_path_painted(&h, screen(&h, [20.0, 20.0])), "drawn with Space held, before the drag");
    let c0 = h.state().ui.views[0].center;
    button(&mut h, p, true, Modifiers::NONE);
    for i in 1..=5 {
        // A pan frame paints the image and its overlays with the view it started with.
        let first = screen(&h, [20.0, 20.0]);
        h.event(egui::Event::PointerMoved(p + vec2(10.0 * i as f32, 0.0)));
        h.run_steps(1);
        let pen = h.state().ui.pen.as_ref().map(|p| p.knots.len());
        let painted = pen_path_painted(&h, first);
        assert_eq!(pen, Some(2), "the path in progress is kept while panning (step {i})");
        assert!(painted, "the path in progress is drawn while panning (step {i})");
    }
    button(&mut h, p + vec2(50.0, 0.0), false, Modifiers::NONE);
    space(&mut h, false);
    h.run_steps(1);
    let c1 = h.state().ui.views[0].center;
    assert!((c1[0] - (c0[0] - 50.0)).abs() < 0.5, "Space-drag panned: {c0:?} -> {c1:?}");
    assert_eq!(h.state().ui.tool, Tool::Pen);
    assert_eq!(h.state().ui.pen.as_ref().map(|p| p.knots.len()), Some(2), "the path in progress survives the pan");
    assert!(pen_path_painted(&h, screen(&h, [20.0, 20.0])), "drawn after the pan");
}
