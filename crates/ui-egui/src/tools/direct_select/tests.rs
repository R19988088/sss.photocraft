//! #790: paths can be reshaped after they're drawn, as in Photoshop: the Direct Selection tool
//! (A), and the Pen with ⌘/Ctrl (Direct Selection) or ⌥/Alt (Convert Point). #3204: Convert Point
//! is a tool of its own, in the Pen's flyout.

use egui::Modifiers;
use photocraft_doc::vector::Path;
use photocraft_geom::Point;
use serde_json::json;

use super::{Drag, PathRef};
use crate::PhotocraftApp;
use crate::canvas::{ToolEvent, tool_event};
use crate::state::Tool;

fn app(tool: Tool) -> PhotocraftApp {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.session.execute("file.new", json!({"width": 200, "height": 200})).unwrap();
    app.sync_views();
    app.ui.tool = tool;
    app
}

/// A square work path; knot 1 at (120, 40) is smooth with horizontal handles.
fn with_path(app: &mut PhotocraftApp) {
    let path = json!({"subpaths": [{"closed": true, "knots": [
        [40, 40],
        {"anchor": [120, 40], "in": [100, 40], "out": [140, 40], "smooth": true},
        [120, 120],
        [40, 120],
    ]}]});
    app.run("path.set", json!({"name": "work", "path": path})).unwrap();
}

fn work(app: &PhotocraftApp) -> Path {
    app.session.active().unwrap().doc.work_path.clone().unwrap()
}

fn anchor(app: &PhotocraftApp, k: usize) -> Point {
    work(app).subpaths[0].knots[k].anchor
}

fn steps(app: &PhotocraftApp) -> usize {
    app.session.active().unwrap().history.entries().len()
}

fn drag(app: &mut PhotocraftApp, from: [f64; 2], to: [f64; 2], mods: Modifiers) {
    tool_event(app, ToolEvent::Down { x: from[0], y: from[1], pressure: 1.0 }, mods);
    let mid = [(from[0] + to[0]) / 2.0, (from[1] + to[1]) / 2.0];
    tool_event(app, ToolEvent::Move { x: mid[0], y: mid[1], pressure: 1.0 }, mods);
    tool_event(app, ToolEvent::Move { x: to[0], y: to[1], pressure: 1.0 }, mods);
    tool_event(app, ToolEvent::Up { x: to[0], y: to[1] }, mods);
}

fn click(app: &mut PhotocraftApp, at: [f64; 2], mods: Modifiers) {
    drag(app, at, at, mods);
}

#[test]
fn dragging_an_anchor_moves_it_in_one_undoable_step() {
    let mut app = app(Tool::DirectSelection);
    with_path(&mut app);
    let (before, n) = (work(&app), steps(&app));
    drag(&mut app, [40.5, 120.5], [50.5, 130.5], Modifiers::NONE);
    assert_eq!(anchor(&app, 3), Point::new(50.0, 130.0));
    assert_eq!(anchor(&app, 0), Point::new(40.0, 40.0), "only the dragged anchor moved");
    assert_eq!(steps(&app), n + 1, "one history step for the whole drag");
    assert_eq!((app.ui.direct_selection.target, app.ui.direct_selection.anchors.clone()), (Some(PathRef::Work), vec![[0, 3]]));
    assert!(app.session.undo());
    assert_eq!(work(&app), before);
}

#[test]
fn the_preview_is_what_the_drag_commits() {
    let mut app = app(Tool::DirectSelection);
    with_path(&mut app);
    tool_event(&mut app, ToolEvent::Down { x: 80.0, y: 120.0, pressure: 1.0 }, Modifiers::NONE);
    tool_event(&mut app, ToolEvent::Move { x: 80.0, y: 150.0, pressure: 1.0 }, Modifiers::NONE);
    let Some(Drag::Edit { preview: Some(shown), .. }) = app.ui.direct_selection.drag.clone() else { panic!("a segment drag with a preview") };
    assert_ne!(shown, work(&app), "the document changes only on release");
    tool_event(&mut app, ToolEvent::Up { x: 80.0, y: 150.0 }, Modifiers::NONE);
    assert_eq!(work(&app), shown);
    // The straight bottom segment moved with both its anchors.
    assert_eq!((anchor(&app, 2), anchor(&app, 3)), (Point::new(120.0, 150.0), Point::new(40.0, 150.0)));
}

#[test]
fn a_smooth_points_handles_turn_together_and_alt_breaks_them() {
    let mut app = app(Tool::DirectSelection);
    with_path(&mut app);
    click(&mut app, [120.0, 40.0], Modifiers::NONE);
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 1]], "a click selects the anchor and shows its handles");
    drag(&mut app, [140.0, 40.0], [120.0, 60.0], Modifiers::NONE);
    let k = work(&app).subpaths[0].knots[1];
    assert_eq!(k.out_ctrl, Point::new(120.0, 60.0));
    assert!((k.in_ctrl.x - 120.0).abs() < 1e-9 && (k.in_ctrl.y - 20.0).abs() < 1e-9, "the opposite handle turned with it: {:?}", k.in_ctrl);
    drag(&mut app, [120.0, 20.0], [100.0, 20.0], Modifiers::ALT);
    let k = work(&app).subpaths[0].knots[1];
    assert_eq!((k.in_ctrl, k.out_ctrl, k.smooth), (Point::new(100.0, 20.0), Point::new(120.0, 60.0), false));
}

#[test]
fn marquee_shift_and_empty_clicks_select_like_photoshop() {
    let mut app = app(Tool::DirectSelection);
    with_path(&mut app);
    drag(&mut app, [100.0, 100.0], [180.0, 180.0], Modifiers::NONE);
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 2]]);
    click(&mut app, [40.0, 120.0], Modifiers::SHIFT);
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 2], [0, 3]], "⇧-click adds");
    // Dragging one selected anchor moves them all.
    drag(&mut app, [40.0, 120.0], [40.0, 110.0], Modifiers::NONE);
    assert_eq!((anchor(&app, 2), anchor(&app, 3)), (Point::new(120.0, 110.0), Point::new(40.0, 110.0)));
    click(&mut app, [40.0, 110.0], Modifiers::SHIFT);
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 2]], "⇧-click on a selected anchor deselects it");
    click(&mut app, [80.0, 80.0], Modifiers::NONE);
    assert!(app.ui.direct_selection.anchors.is_empty(), "a click on empty canvas deselects");
    click(&mut app, [80.0, 40.0], Modifiers::ALT);
    assert_eq!(app.ui.direct_selection.anchors.len(), 4, "⌥-click selects the whole subpath");
}

#[test]
fn pen_with_command_ends_the_path_being_drawn_when_pressed_off_it() {
    let mut app = app(Tool::Pen);
    for p in [[30.0, 30.0], [90.0, 30.0]] {
        click(&mut app, p, Modifiers::NONE);
    }
    assert_eq!(app.ui.pen.as_ref().map(|p| p.knots.len()), Some(2));
    // ⌘-click (Ctrl-click off the Mac) on empty canvas: the path is finished, open.
    click(&mut app, [170.0, 170.0], Modifiers::COMMAND);
    assert!(app.ui.pen.is_none());
    assert_eq!(app.ui.tool, Tool::Pen, "the Pen stays the tool");
    assert!(!work(&app).subpaths[0].closed);
    // ⌘-drag then edits the finished path.
    drag(&mut app, [90.0, 30.0], [90.0, 70.0], Modifiers::COMMAND);
    assert_eq!(anchor(&app, 1), Point::new(90.0, 70.0));
    // Without ⌘ the Pen draws again.
    click(&mut app, [150.0, 150.0], Modifiers::NONE);
    assert_eq!(app.ui.pen.as_ref().map(|p| p.knots.len()), Some(1));
}

/// #4022: ⌘/Ctrl-dragging an anchor of the path being drawn moves it in place; the path stays
/// unfinished, outside the document and its history, and the Pen carries on from its last anchor.
#[test]
fn pen_with_command_edits_the_path_being_drawn_in_place() {
    let mut app = app(Tool::Pen);
    for p in [[30.0, 30.0], [90.0, 30.0]] {
        click(&mut app, p, Modifiers::NONE);
    }
    let before = steps(&app);
    drag(&mut app, [90.0, 30.0], [90.0, 70.0], Modifiers::COMMAND);
    let pen = app.ui.pen.clone().expect("still drawing");
    assert_eq!(pen.knots.len(), 2);
    assert_eq!(pen.knots[1][0], [90.0, 70.0], "the anchor moved");
    assert_eq!(pen.knots[0][0], [30.0, 30.0]);
    assert!(app.session.active().unwrap().doc.work_path.is_none(), "not committed");
    assert_eq!(steps(&app), before, "no history step until the path is finished");
    // Let go of ⌘: the next click adds an anchor after the moved one.
    click(&mut app, [150.0, 150.0], Modifiers::NONE);
    assert_eq!(app.ui.pen.as_ref().map(|p| p.knots.len()), Some(3));
    crate::vector_ui::pen_commit(&mut app, false);
    let wp = work(&app);
    assert_eq!(wp.subpaths[0].knots.len(), 3);
    assert_eq!(wp.subpaths[0].knots[1].anchor, Point::new(90.0, 70.0));
    assert_eq!(app.ui.direct_selection.target, None, "the Pen selection is gone with the Pen path");
}

/// ⌘/Ctrl-click selects an anchor of the path being drawn, showing its handles; ⌘-dragging one
/// turns it and the other follows (a smooth point), still without committing.
#[test]
fn pen_with_command_turns_a_handle_of_the_path_being_drawn() {
    let mut app = app(Tool::Pen);
    click(&mut app, [30.0, 30.0], Modifiers::NONE);
    drag(&mut app, [90.0, 30.0], [110.0, 30.0], Modifiers::NONE);
    assert_eq!(app.ui.pen.as_ref().unwrap().knots[1], [[90.0, 30.0], [70.0, 30.0], [110.0, 30.0]]);
    click(&mut app, [90.0, 30.0], Modifiers::COMMAND);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Pen));
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 1]]);
    drag(&mut app, [110.0, 30.0], [110.0, 50.0], Modifiers::COMMAND);
    let k = app.ui.pen.as_ref().expect("still drawing").knots[1];
    assert_eq!(k[2], [110.0, 50.0], "the outgoing handle turned");
    let (o, i) = ([k[2][0] - k[0][0], k[2][1] - k[0][1]], [k[1][0] - k[0][0], k[1][1] - k[0][1]]);
    assert!((o[0] * i[1] - o[1] * i[0]).abs() < 1e-6 && o[0] * i[0] + o[1] * i[1] < 0.0, "the incoming handle stays opposite: {k:?}");
    assert!(app.session.active().unwrap().doc.work_path.is_none());
}

/// The Curvature Pen too: ⌘/Ctrl-dragging an anchor of its path in progress moves it, and the
/// curve through the anchors follows.
#[test]
fn curvature_pen_with_command_moves_an_anchor_of_the_path_being_drawn() {
    let mut app = app(Tool::CurvaturePen);
    for p in [[30.0, 30.0], [90.0, 30.0], [150.0, 60.0]] {
        click(&mut app, p, Modifiers::NONE);
    }
    let before = app.ui.pen.clone().unwrap();
    drag(&mut app, [90.0, 30.0], [90.0, 10.0], Modifiers::COMMAND);
    let pen = app.ui.pen.clone().expect("still drawing");
    assert!(pen.curvature && pen.knots.len() == 3);
    assert_eq!(pen.knots[1][0], [90.0, 10.0]);
    assert_ne!(pen.knots[1][1], before.knots[1][1], "the handles follow the moved anchor");
    assert!(app.session.active().unwrap().doc.work_path.is_none());
}

#[test]
fn pen_with_alt_converts_points() {
    let mut app = app(Tool::Pen);
    with_path(&mut app);
    click(&mut app, [120.0, 40.0], Modifiers::ALT);
    assert_eq!(work(&app).subpaths[0].knots[1], photocraft_doc::Knot::corner(120.0, 40.0), "⌥-click makes a corner");
    drag(&mut app, [40.0, 120.0], [40.0, 140.0], Modifiers::ALT);
    let k = work(&app).subpaths[0].knots[3];
    assert_eq!((k.in_ctrl, k.out_ctrl, k.smooth), (Point::new(40.0, 100.0), Point::new(40.0, 140.0), true), "⌥-drag pulls out smooth handles");
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Work));
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 3]], "the converted anchor stays selected, so its handles show");
    assert!(app.ui.pen.is_none(), "no pen path was started");
    // ⌥ off the path adds no anchor and starts no Pen path.
    click(&mut app, [170.0, 170.0], Modifiers::ALT);
    assert!(app.ui.pen.is_none(), "⌥ never starts a Pen path");
    // Without ⌥ the Pen still adds an anchor.
    click(&mut app, [170.0, 170.0], Modifiers::NONE);
    assert_eq!(app.ui.pen.as_ref().map(|p| p.knots.len()), Some(1));
}

#[test]
fn pen_alt_convert_on_a_shape_layer_selects_the_converted_anchor() {
    let mut app = app(Tool::Pen);
    let id = app.run("shape.create", json!({"kind": "rect", "rect": [40, 40, 80, 80], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let n = steps(&app);
    drag(&mut app, [120.0, 120.0], [140.0, 150.0], Modifiers::ALT);
    assert!(app.ui.pen.is_none(), "⌥ never starts a Pen path");
    assert_eq!(steps(&app), n + 1, "one history step for the conversion");
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Layer(id)));
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 2]], "the converted shape anchor stays selected");
    let k = app.run("shape.info", json!({"layer": id})).unwrap()["path"]["subpaths"][0]["knots"][2].clone();
    assert_eq!(k["anchor"], json!([120.0, 120.0]));
    assert_eq!((k["in"].clone(), k["out"].clone()), (json!([100.0, 90.0]), json!([140.0, 150.0])), "symmetric handles");
}

#[test]
fn pen_alt_convert_on_a_saved_path_selects_the_converted_anchor() {
    let mut app = app(Tool::Pen);
    with_path(&mut app);
    save_path(&mut app);
    app.ui.selected_path = Some("Saved".into());
    drag(&mut app, [40.0, 120.0], [40.0, 140.0], Modifiers::ALT);
    assert!(app.ui.pen.is_none(), "⌥ never starts a Pen path");
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Saved(0)));
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 3]]);
    let k = saved(&app).subpaths[0].knots[3];
    assert_eq!((k.in_ctrl, k.out_ctrl, k.smooth), (Point::new(40.0, 100.0), Point::new(40.0, 140.0), true));
    assert_eq!(work(&app).subpaths[0].knots[3].smooth, false, "the work path is untouched");
}

#[test]
fn pen_alt_draft_convert_keeps_its_selection_after_commit() {
    let mut app = app(Tool::Pen);
    for p in [[40.0, 40.0], [100.0, 40.0], [160.0, 40.0]] {
        click(&mut app, p, Modifiers::NONE);
    }
    drag(&mut app, [100.0, 40.0], [100.0, 70.0], Modifiers::ALT);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Pen));
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 1]]);
    crate::vector_ui::pen_commit(&mut app, false);
    assert_eq!(app.ui.pen, None);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Work));
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 1]], "the committed anchor keeps its handles visible");
    assert!(super::still_valid(&app, &app.ui.direct_selection));
}

#[test]
fn pen_alt_draft_convert_keeps_its_selection_on_the_committed_shape() {
    let mut app = app(Tool::Pen);
    app.ui.tool_options.vector_mode = "shape".into();
    for p in [[40.0, 40.0], [100.0, 40.0], [160.0, 40.0]] {
        click(&mut app, p, Modifiers::NONE);
    }
    drag(&mut app, [100.0, 40.0], [100.0, 70.0], Modifiers::ALT);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Pen));
    crate::vector_ui::pen_commit(&mut app, false);
    assert_eq!(app.ui.pen, None);
    let id = app.session.active().unwrap().active_layer.expect("a new shape layer").0;
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Layer(id)));
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 1]], "the converted shape anchor keeps its handles visible");
    assert!(super::still_valid(&app, &app.ui.direct_selection));
    let k = app.run("shape.info", json!({"layer": id})).unwrap()["path"]["subpaths"][0]["knots"][1].clone();
    assert_eq!((k["in"].clone(), k["out"].clone()), (json!([100.0, 10.0]), json!([100.0, 70.0])));
}

#[test]
fn pen_alt_drag_on_a_draft_anchor_pulls_out_symmetric_handles_without_adding_an_anchor() {
    let mut app = app(Tool::Pen);
    for p in [[40.0, 40.0], [100.0, 40.0], [160.0, 40.0]] {
        click(&mut app, p, Modifiers::NONE);
    }
    let n = steps(&app);
    drag(&mut app, [100.0, 40.0], [100.0, 70.0], Modifiers::ALT);
    let pen = app.ui.pen.clone().expect("still drawing");
    assert_eq!(pen.knots.len(), 3, "no anchor was added on top of the dragged one");
    let k = pen.knots[1];
    assert_eq!(k[0], [100.0, 40.0], "the anchor stayed put");
    assert_eq!((k[1], k[2]), ([100.0, 10.0], [100.0, 70.0]), "both handles mirror through the anchor");
    assert!(!pen.unlinked.contains(&1), "a smooth point, not a cusp");
    assert_eq!(pen.knots[0], [[40.0, 40.0]; 3]);
    assert_eq!(pen.knots[2], [[160.0, 40.0]; 3]);
    assert_eq!(steps(&app), n, "the draft is not committed yet");
    assert!(app.session.active().unwrap().doc.work_path.is_none());

    // The last anchor too: it converts instead of rewriting just its outgoing handle.
    drag(&mut app, [160.0, 40.0], [180.0, 70.0], Modifiers::ALT);
    let pen = app.ui.pen.clone().unwrap();
    assert_eq!(pen.knots.len(), 3, "no anchor added at the last one either");
    let k = pen.knots[2];
    assert_eq!(k[0], [160.0, 40.0]);
    assert_eq!((k[1], k[2]), ([140.0, 10.0], [180.0, 70.0]), "symmetric handles: {k:?}");
}

#[test]
fn pen_alt_off_the_draft_never_adds_an_anchor_or_ends_the_draft() {
    let mut app = app(Tool::Pen);
    click(&mut app, [40.0, 40.0], Modifiers::NONE);
    click(&mut app, [100.0, 40.0], Modifiers::NONE);
    let draft = app.ui.pen.clone().unwrap();
    // ⌥ on a segment is Convert Point: it changes nothing and adds no anchor.
    drag(&mut app, [70.0, 40.0], [70.0, 70.0], Modifiers::ALT);
    assert_eq!(app.ui.pen.as_ref(), Some(&draft), "⌥ on a segment changes nothing");
    // ⌥ off the path leaves the draft alone: no anchor, no commit.
    drag(&mut app, [40.0, 140.0], [60.0, 160.0], Modifiers::ALT);
    assert_eq!(app.ui.pen.as_ref(), Some(&draft), "⌥ off the draft adds no anchor and keeps the draft");
    assert!(app.session.active().unwrap().doc.work_path.is_none());
}

#[test]
fn curvature_pen_alt_while_drawing_never_adds_an_anchor() {
    let mut app = app(Tool::CurvaturePen);
    click(&mut app, [40.0, 40.0], Modifiers::NONE);
    click(&mut app, [100.0, 40.0], Modifiers::NONE);
    let draft = app.ui.pen.clone().unwrap();
    assert_eq!(draft.knots.len(), 2);
    drag(&mut app, [70.0, 40.0], [70.0, 70.0], Modifiers::ALT);
    assert_eq!(app.ui.pen.as_ref(), Some(&draft), "⌥ between anchors adds no anchor");
    drag(&mut app, [40.0, 140.0], [60.0, 160.0], Modifiers::ALT);
    assert_eq!(app.ui.pen.as_ref(), Some(&draft), "⌥ on empty canvas adds no anchor");
    assert!(app.session.active().unwrap().doc.work_path.is_none());
}

#[test]
fn shape_layer_paths_are_edited_too() {
    let mut app = app(Tool::DirectSelection);
    let id = app.run("shape.create", json!({"kind": "rect", "rect": [20, 20, 60, 60], "fill": "#3070c0"})).unwrap()["layer"].as_u64().unwrap();
    drag(&mut app, [80.0, 80.0], [100.0, 90.0], Modifiers::NONE);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Layer(id)));
    let info = app.run("shape.info", json!({"layer": id})).unwrap();
    assert_eq!(info["path"]["subpaths"][0]["knots"][2]["anchor"], json!([100.0, 90.0]));
    let b: [i64; 4] = serde_json::from_value(info["bounds"].clone()).unwrap();
    assert!(b[0] + b[2] >= 100 && b[1] + b[3] >= 90, "the shape re-rendered: {b:?}");
}

#[test]
fn the_convert_point_tool_converts_points_without_a_modifier() {
    let mut app = app(Tool::ConvertPoint);
    with_path(&mut app);
    let n = steps(&app);
    click(&mut app, [120.0, 40.0], Modifiers::NONE);
    assert_eq!(work(&app).subpaths[0].knots[1], photocraft_doc::Knot::corner(120.0, 40.0), "a click makes a corner");
    assert_eq!(steps(&app), n + 1);
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 1]], "the converted anchor is selected");
    drag(&mut app, [40.0, 120.0], [40.0, 140.0], Modifiers::NONE);
    let k = work(&app).subpaths[0].knots[3];
    assert_eq!((k.in_ctrl, k.out_ctrl, k.smooth), (Point::new(40.0, 100.0), Point::new(40.0, 140.0), true), "a drag pulls out smooth handles");
    assert_eq!(steps(&app), n + 2, "one history step per press");
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 3]]);
    assert!(app.ui.pen.is_none(), "the tool never starts a pen path");
    assert_eq!(app.ui.tool, Tool::ConvertPoint);
    assert!(app.session.undo() && app.session.undo());
    assert!(work(&app).subpaths[0].knots[1].smooth, "undo restores the smooth point");
}

#[test]
fn the_convert_point_tool_moves_a_handle_alone_and_ignores_empty_canvas_and_segments() {
    let mut app = app(Tool::DirectSelection);
    with_path(&mut app);
    // Select the smooth anchor with Direct Selection so its handles show.
    click(&mut app, [120.0, 40.0], Modifiers::NONE);
    app.ui.tool = Tool::ConvertPoint;
    drag(&mut app, [140.0, 40.0], [140.0, 70.0], Modifiers::NONE);
    let k = work(&app).subpaths[0].knots[1];
    assert_eq!((k.out_ctrl, k.in_ctrl, k.smooth), (Point::new(140.0, 70.0), Point::new(100.0, 40.0), false), "the handle moved without its twin");
    // Nothing happens on empty canvas or on a segment, and the tool keeps the event.
    let (before, n) = (work(&app), steps(&app));
    click(&mut app, [80.0, 80.0], Modifiers::NONE);
    drag(&mut app, [120.0, 80.0], [120.0, 100.0], Modifiers::NONE);
    assert!(app.ui.direct_selection.drag.is_none(), "no marquee");
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 1]], "the selection stays");
    assert_eq!((work(&app), steps(&app)), (before, n));
    assert!(app.ui.pen.is_none() && app.drag.is_none(), "the press was not handed to another tool");
}

#[test]
fn the_convert_point_tool_with_command_is_direct_selection() {
    let mut app = app(Tool::ConvertPoint);
    with_path(&mut app);
    drag(&mut app, [40.5, 120.5], [50.5, 130.5], Modifiers::COMMAND);
    assert_eq!(anchor(&app, 3), Point::new(50.0, 130.0), "⌘-drag moves the anchor");
    assert!(work(&app).subpaths[0].knots[3].in_ctrl == work(&app).subpaths[0].knots[3].anchor, "and does not pull out handles");
    // A handle drag with ⌘ turns the smooth pair together, like Direct Selection.
    click(&mut app, [120.0, 40.0], Modifiers::COMMAND);
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 1]]);
    drag(&mut app, [140.0, 40.0], [120.0, 60.0], Modifiers::COMMAND);
    let k = work(&app).subpaths[0].knots[1];
    assert!((k.in_ctrl.x - 120.0).abs() < 1e-9 && (k.in_ctrl.y - 20.0).abs() < 1e-9, "the twin handle turned with it: {:?}", k.in_ctrl);
}

#[test]
fn the_convert_point_tool_shows_the_path_overlay() {
    let mut app = app(Tool::ConvertPoint);
    assert!(super::shows(&app, Modifiers::NONE), "anchors are drawn before any press");
    app.ui.tool = Tool::Pen;
    assert!(!super::shows(&app, Modifiers::NONE));
    assert!(super::shows(&app, Modifiers::COMMAND));
}

/// One key press through the canvas arrow keys, as egui delivers it.
fn press(app: &mut PhotocraftApp, key: egui::Key, mods: Modifiers) -> bool {
    let ctx = egui::Context::default();
    ctx.input_mut(|i| {
        i.modifiers = mods;
        i.events.push(egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: mods });
    });
    crate::move_mods::arrow_keys(app, &ctx)
}

/// #4486: the arrow keys nudge the selected anchors 1 px (⇧ 10 px), one history step per press,
/// as in Photoshop. With no anchor selected they leave the path alone.
#[test]
fn arrow_keys_nudge_the_selected_anchors() {
    let mut app = app(Tool::DirectSelection);
    with_path(&mut app);
    // The path stays targeted after a click on empty canvas, but no anchor is selected.
    click(&mut app, [40.0, 120.0], Modifiers::NONE);
    click(&mut app, [80.0, 80.0], Modifiers::NONE);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Work));
    let n = steps(&app);
    assert!(!press(&mut app, egui::Key::ArrowRight, Modifiers::NONE), "no anchor selected: not Direct Selection's key");
    assert_eq!(steps(&app), n);
    click(&mut app, [40.0, 120.0], Modifiers::NONE);
    click(&mut app, [120.0, 120.0], Modifiers::SHIFT);
    let (before, n) = (work(&app), steps(&app));
    assert!(press(&mut app, egui::Key::ArrowRight, Modifiers::NONE));
    assert_eq!((anchor(&app, 2), anchor(&app, 3)), (Point::new(121.0, 120.0), Point::new(41.0, 120.0)));
    assert!(press(&mut app, egui::Key::ArrowDown, Modifiers::SHIFT));
    assert_eq!((anchor(&app, 2), anchor(&app, 3)), (Point::new(121.0, 130.0), Point::new(41.0, 130.0)), "⇧ nudges 10 px");
    assert_eq!(anchor(&app, 0), Point::new(40.0, 40.0), "unselected anchors stay");
    assert_eq!(steps(&app), n + 2, "one history step per press");
    assert!(app.session.undo() && app.session.undo());
    assert_eq!(work(&app), before);
}

/// #5475: ⇧ during an anchor drag locks it to 45°, whether it's held from the press or added later.
#[test]
fn shift_locks_an_anchor_drag_to_45_degrees() {
    let mut app = app(Tool::DirectSelection);
    with_path(&mut app);
    tool_event(&mut app, ToolEvent::Down { x: 40.0, y: 40.0, pressure: 1.0 }, Modifiers::NONE);
    tool_event(&mut app, ToolEvent::Move { x: 70.0, y: 44.0, pressure: 1.0 }, Modifiers::SHIFT);
    let Some(Drag::Edit { preview: Some(p), .. }) = &app.ui.direct_selection.drag else { panic!("dragging") };
    assert_eq!(p.subpaths[0].knots[0].anchor, Point::new(70.0, 40.0), "the preview is locked too");
    tool_event(&mut app, ToolEvent::Up { x: 100.0, y: 47.0 }, Modifiers::SHIFT);
    assert_eq!(anchor(&app, 0), Point::new(100.0, 40.0));

    // Diagonal, and without ⇧ the drag stays free.
    // (⇧ at the press would deselect the anchor, so it comes once the drag is under way.)
    tool_event(&mut app, ToolEvent::Down { x: 100.0, y: 40.0, pressure: 1.0 }, Modifiers::NONE);
    tool_event(&mut app, ToolEvent::Up { x: 131.0, y: 69.0 }, Modifiers::SHIFT);
    let a = anchor(&app, 0);
    assert!((a.x - 130.0).abs() < 1e-9 && (a.y - 70.0).abs() < 1e-9, "{a:?}");
    drag(&mut app, [130.0, 70.0], [140.0, 73.0], Modifiers::NONE);
    assert_eq!(anchor(&app, 0), Point::new(140.0, 73.0));
}

#[test]
fn the_curvature_pen_drags_an_anchor_of_the_active_path_without_a_modifier() {
    // As in Photoshop: with no path being drawn, pressing an anchor and dragging moves it.
    let mut app = app(Tool::CurvaturePen);
    with_path(&mut app);
    assert!(super::shows(&app, Modifiers::NONE), "the Curvature Pen shows the active path's anchors");
    let (before, n) = (work(&app), steps(&app));
    drag(&mut app, [40.5, 120.5], [50.5, 130.5], Modifiers::NONE);
    assert_eq!(anchor(&app, 3), Point::new(50.0, 130.0));
    assert_eq!(anchor(&app, 0), Point::new(40.0, 40.0), "only the dragged anchor moved");
    assert_eq!(work(&app).subpaths.len(), 1, "no new path was started");
    assert!(app.ui.pen.is_none(), "nor is one being drawn");
    assert_eq!(steps(&app), n + 1, "one history step for the whole drag");
    assert!(app.session.undo());
    assert_eq!(work(&app), before);
}

#[test]
fn the_curvature_pen_off_an_anchor_still_draws_and_edits_its_own_path() {
    let mut app = app(Tool::CurvaturePen);
    with_path(&mut app);
    let before = work(&app);
    // A press on empty canvas starts a new path, as before (a segment would get an anchor).
    click(&mut app, [80.0, 170.0], Modifiers::NONE);
    click(&mut app, [170.0, 170.0], Modifiers::NONE);
    assert_eq!(app.ui.pen.as_ref().map(|p| p.knots.len()), Some(2));
    assert!(!super::shows(&app, Modifiers::NONE), "while drawing, the Curvature Pen shows its own path");
    // While drawing, a press on an anchor of the path being drawn moves that one, not the work path's.
    drag(&mut app, [170.0, 170.0], [180.0, 160.0], Modifiers::NONE);
    assert_eq!(app.ui.pen.as_ref().and_then(|p| p.knots.get(1)).map(|k| k[0]), Some([180.0, 160.0]));
    assert_eq!(work(&app), before);
}

#[test]
fn a_closed_curvature_pen_path_stays_editable_with_the_curvature_pen() {
    let mut app = app(Tool::CurvaturePen);
    app.ui.tool_options.vector_mode = "path".into();
    for p in [[40.0, 40.0], [160.0, 40.0], [100.0, 160.0], [40.0, 40.0]] {
        click(&mut app, p, Modifiers::NONE);
    }
    assert!(app.ui.pen.is_none(), "clicking the first anchor closed the path");
    assert!(work(&app).subpaths[0].closed);
    let n = steps(&app);
    tool_event(&mut app, ToolEvent::Down { x: 100.0, y: 160.0, pressure: 1.0 }, Modifiers::NONE);
    tool_event(&mut app, ToolEvent::Move { x: 100.0, y: 180.0, pressure: 1.0 }, Modifiers::NONE);
    let Some(Drag::Edit { preview: Some(shown), .. }) = app.ui.direct_selection.drag.clone() else { panic!("an anchor drag with a preview") };
    tool_event(&mut app, ToolEvent::Up { x: 100.0, y: 180.0 }, Modifiers::NONE);
    assert_eq!(work(&app), shown, "the preview is what the drag commits");
    assert_eq!((work(&app).subpaths.len(), steps(&app)), (1, n + 1));
    // The whole loop reflows through the moved anchor, as the Curvature Pen drew it.
    let pts = [[40.0, 40.0], [160.0, 40.0], [100.0, 180.0]];
    let want = photocraft_vector::edit::curvature_knots(&pts, &[false; 3], true);
    for (k, w) in work(&app).subpaths[0].knots.iter().zip(want) {
        assert_eq!([[k.anchor.x, k.anchor.y], [k.in_ctrl.x, k.in_ctrl.y], [k.out_ctrl.x, k.out_ctrl.y]], w);
    }
}

/// A Pen-drawn work path: a closed square of corners (40, 40)–(160, 160).
fn with_corner_square(app: &mut PhotocraftApp) {
    let path = json!({"subpaths": [{"closed": true, "knots": [[40, 40], [160, 40], [160, 160], [40, 160]]}]});
    app.run("path.set", json!({"name": "work", "path": path})).unwrap();
}

#[test]
fn the_curvature_pen_adds_an_anchor_on_a_segment_and_drags_it_in_one_step() {
    let mut app = app(Tool::CurvaturePen);
    with_corner_square(&mut app);
    let n = steps(&app);
    // A press on the top edge adds an anchor there; the drag pulls it up.
    drag(&mut app, [100.0, 40.0], [100.0, 10.0], Modifiers::NONE);
    let sp = &work(&app).subpaths[0];
    assert_eq!(sp.knots.len(), 5, "one anchor added");
    assert_eq!(sp.knots[1].anchor, Point::new(100.0, 10.0));
    assert!(app.ui.pen.is_none(), "no new path was started");
    assert_eq!(steps(&app), n + 1, "adding and dragging the anchor is one history step");
    assert!(app.session.undo());
    assert_eq!(work(&app).subpaths[0].knots.len(), 4);
    // A click on a segment just adds the anchor.
    click(&mut app, [160.0, 100.0], Modifiers::NONE);
    assert_eq!(work(&app).subpaths[0].knots.len(), 5);
}

#[test]
fn a_curvature_pen_double_click_rounds_a_pen_corner_and_back() {
    let mut app = app(Tool::CurvaturePen);
    with_corner_square(&mut app);
    let before = work(&app);
    crate::vector_ui::curvature_toggle(&mut app, 160.0, 40.0);
    let k = work(&app).subpaths[0].knots[1];
    assert!(k.smooth && k.in_ctrl != k.anchor && k.out_ctrl != k.anchor, "the corner turned smooth: {k:?}");
    crate::vector_ui::curvature_toggle(&mut app, 160.0, 40.0);
    assert_eq!(work(&app), before);
    // Off the path it does nothing (and starts nothing).
    crate::vector_ui::curvature_toggle(&mut app, 100.0, 100.0);
    assert_eq!((work(&app), app.ui.pen.is_none()), (before, true));
}

#[test]
fn the_curvature_pen_cursor_shows_what_a_press_does() {
    use crate::tool_feedback::{Badge, badge};
    let mut app = app(Tool::CurvaturePen);
    with_corner_square(&mut app);
    for (at, want) in [([100.0, 40.0], Some(Badge::Add)), ([160.0, 40.0], Some(Badge::Move)), ([100.0, 100.0], None)] {
        app.hover_doc = Some(at);
        assert_eq!(badge(&app, Tool::CurvaturePen, Modifiers::NONE), want, "at {at:?}");
    }
    // ⌘/Ctrl is Direct Selection: no Curvature Pen badge.
    app.hover_doc = Some([160.0, 40.0]);
    assert_eq!(badge(&app, Tool::CurvaturePen, Modifiers::COMMAND), None);
    // While drawing, its own anchors take the move badge and the active path's segments none.
    click(&mut app, [20.0, 180.0], Modifiers::NONE);
    click(&mut app, [60.0, 190.0], Modifiers::NONE);
    app.hover_doc = Some([60.0, 190.0]);
    assert_eq!(badge(&app, Tool::CurvaturePen, Modifiers::NONE), Some(Badge::Move));
    app.hover_doc = Some([100.0, 40.0]);
    assert_eq!(badge(&app, Tool::CurvaturePen, Modifiers::NONE), None);
}

/// The real canvas: a Curvature Pen double-click on a Pen corner of the active path rounds it.
#[test]
fn a_curvature_pen_double_click_through_the_canvas_rounds_a_corner() {
    use egui::{PointerButton, vec2};
    use egui_kittest::Harness;
    let mut app = app(Tool::CurvaturePen);
    with_corner_square(&mut app);
    app.ui.extras.rulers = false;
    let mut h = Harness::builder().with_size(vec2(1000.0, 700.0)).with_step_dt(1.0 / 60.0).build_ui_state(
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
    v.center = [100.0, 100.0];
    v.fit_pending = false;
    h.run_steps(2);
    let p = {
        let app = h.state();
        let v = &app.ui.views[0];
        let xf = crate::canvas::ViewXform {
            rect: crate::rulers::content_rect(app, app.last_canvas_rect),
            zoom: v.zoom,
            center: v.center,
            flip: false,
            rotation: v.rotation,
            aspect: app.ui.view.display_aspect(),
        };
        xf.to_screen(160.0, 40.0)
    };
    for _ in 0..2 {
        h.event(egui::Event::PointerMoved(p));
        h.run_steps(1);
        for down in [true, false] {
            h.event(egui::Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: down, modifiers: Modifiers::NONE });
            h.run_steps(1);
        }
    }
    h.run_steps(1);
    let k = work(h.state()).subpaths[0].knots[1];
    assert!(k.smooth && k.in_ctrl != k.anchor, "the double-clicked corner is smooth: {k:?}");
    assert!(h.state().ui.pen.is_none(), "and no path was started");
}

/// #9114: with type on a path selected, Direct Selection reshapes the type's own path (in front of
/// the work path it was made from) and the type follows, in one undoable step.
#[test]
fn dragging_an_anchor_of_type_on_a_path_moves_the_type() {
    let mut app = app(Tool::DirectSelection);
    app.run("path.set", json!({"name": "work", "path": {"subpaths": [{"closed": false, "knots": [[100, 20], [100, 180]]}]}})).unwrap();
    let id = app.run("type.create", json!({"x": 20, "y": 70, "text": "On a path", "size": 24})).unwrap()["layer"].as_u64().unwrap();
    app.run("type.attachToPath", json!({})).unwrap();
    let type_path = |app: &PhotocraftApp| match &app.session.active().unwrap().doc.layer(photocraft_doc::LayerId(id)).unwrap().content {
        photocraft_doc::LayerContent::Text(t) => photocraft_engine::type_extra_cmds::type_path(t).unwrap(),
        _ => panic!("not a type layer"),
    };
    let n = steps(&app);
    drag(&mut app, [100.2, 180.2], [160.2, 180.2], Modifiers::NONE);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::TypePath(id)), "the type path, in front of the work path");
    let end = type_path(&app).subpaths[0].knots[1].anchor;
    assert!((end.x - 160.0).abs() < 1e-6 && (end.y - 180.0).abs() < 1e-6, "{end:?}");
    assert_eq!(work(&app).subpaths[0].knots[1].anchor, Point::new(100.0, 180.0), "the work path stays");
    assert_eq!(steps(&app), n + 1);
    assert!(app.session.undo());
    assert_eq!(type_path(&app).subpaths[0].knots[1].anchor.x.round(), 100.0);
}

/// #9114: with a type-on-a-path layer's vector mask targeted, Direct Selection edits the mask, not
/// the Type Path; untargeted, it edits the Type Path and the mask stays.
#[test]
fn a_targeted_vector_mask_on_type_on_a_path_is_edited_not_the_type_path() {
    let mut app = app(Tool::DirectSelection);
    app.run("path.set", json!({"name": "work", "path": {"subpaths": [{"closed": false, "knots": [[100, 20], [100, 180]]}]}})).unwrap();
    let id = app.run("type.create", json!({"x": 20, "y": 70, "text": "On a path", "size": 24})).unwrap()["layer"].as_u64().unwrap();
    app.run("type.attachToPath", json!({})).unwrap();
    let rect = json!({"subpaths": [{"closed": true, "knots": [[20, 20], [180, 20], [180, 160], [20, 160]]}]});
    app.run("layer.vectorMask.add", json!({"layer": id, "path": rect})).unwrap();
    app.ui.vector_mask_target = true;
    let layer = |app: &PhotocraftApp| app.session.active().unwrap().doc.layer(photocraft_doc::LayerId(id)).unwrap().clone();
    let type_path = |app: &PhotocraftApp| match &layer(app).content {
        photocraft_doc::LayerContent::Text(t) => photocraft_engine::type_extra_cmds::type_path(t).unwrap(),
        _ => panic!("not a type layer"),
    };
    let before = type_path(&app);
    drag(&mut app, [20.2, 20.2], [40.2, 30.2], Modifiers::NONE);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Layer(id)));
    assert_eq!(layer(&app).vector_mask.unwrap().path.subpaths[0].knots[0].anchor, Point::new(40.0, 30.0), "the mask's corner moved");
    assert_eq!(type_path(&app), before, "the Type Path stays");
    // With the mask no longer targeted, the Type Path is in front again and the mask stays.
    app.ui.vector_mask_target = false;
    drag(&mut app, [100.2, 180.2], [160.2, 180.2], Modifiers::NONE);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::TypePath(id)));
    assert!((type_path(&app).subpaths[0].knots[1].anchor.x - 160.0).abs() < 1e-6);
    assert_eq!(layer(&app).vector_mask.unwrap().path.subpaths[0].knots[0].anchor, Point::new(40.0, 30.0));
}

fn save_path(app: &mut PhotocraftApp) {
    let path = photocraft_engine::vector_cmds::path_json(&work(app));
    app.run("path.set", json!({"name": "Saved", "path": path})).unwrap();
}

fn saved(app: &PhotocraftApp) -> Path {
    app.session.active().unwrap().doc.paths.iter().find(|path| path.name == "Saved").unwrap().path.clone()
}

/// The arrow keys nudge the anchors of the selected saved path, and the selection follows each
/// nudge's new revision; the work path stays.
#[test]
fn arrow_keys_nudge_the_selected_saved_path() {
    let mut app = app(Tool::DirectSelection);
    with_path(&mut app);
    save_path(&mut app);
    app.ui.selected_path = Some("Saved".into());
    click(&mut app, [40.0, 120.0], Modifiers::NONE);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Saved(0)));
    let (work_before, n) = (work(&app), steps(&app));
    assert!(press(&mut app, egui::Key::ArrowRight, Modifiers::NONE));
    assert!(press(&mut app, egui::Key::ArrowRight, Modifiers::NONE));
    assert_eq!(saved(&app).subpaths[0].knots[3].anchor, Point::new(42.0, 120.0));
    assert_eq!(work(&app), work_before);
    assert_eq!(steps(&app), n + 2);
}

#[test]
fn selected_saved_and_work_paths_win_overlapping_shape_hits() {
    for name in ["Saved", "work"] {
        let mut app = app(Tool::DirectSelection);
        app.ui.extras.snap = false; // This case isolates hit priority and exact anchor movement.
        let id = app.run("shape.create", json!({"kind":"rect", "rect":[40,40,80,80]})).unwrap()["layer"].as_u64().unwrap();
        with_path(&mut app);
        save_path(&mut app);
        app.ui.selected_path = Some(name.into());
        let (before_work, before_saved, n) = (work(&app), saved(&app), steps(&app));
        let before_shape = app.run("shape.info", json!({"layer":id})).unwrap()["path"].clone();
        drag(&mut app, [40.0, 120.0], [55.0, 130.0], Modifiers::NONE);
        let (actual, unchanged, target) = if name == "Saved" { (saved(&app), work(&app), PathRef::Saved(0)) } else { (work(&app), saved(&app), PathRef::Work) };
        assert_eq!(actual.subpaths[0].knots[3].anchor, Point::new(55.0, 130.0));
        assert_eq!(unchanged, if name == "Saved" { before_work.clone() } else { before_saved.clone() });
        assert_eq!(app.ui.direct_selection.target.as_ref(), Some(&target));
        assert_eq!(steps(&app), n + 1);
        assert_eq!(app.run("shape.info", json!({"layer":id})).unwrap()["path"], before_shape);
        assert!(app.session.undo());
        assert_eq!(work(&app), before_work);
        assert_eq!(saved(&app), before_saved);
        app.sync_views();
        assert!(app.ui.direct_selection.anchors.is_empty(), "undo invalidates runtime anchor ownership");
    }
}

fn start_command_drag(app: &mut PhotocraftApp) {
    assert!(super::pointer(app, ToolEvent::Down { x: 40.0, y: 120.0, pressure: 1.0 }, Modifiers::COMMAND));
    assert!(matches!(app.ui.direct_selection.drag, Some(Drag::Edit { .. })));
}

fn consume_stale_drag(app: &mut PhotocraftApp) {
    assert!(super::pointer(app, ToolEvent::Move { x: 60.0, y: 140.0, pressure: 1.0 }, Modifiers::NONE));
    assert!(super::pointer(app, ToolEvent::Up { x: 60.0, y: 140.0 }, Modifiers::NONE));
    assert!(app.ui.direct_selection.drag.is_none());
    assert!(app.ui.direct_selection.anchors.is_empty());
    assert!(!app.ui.direct_selection.cancelled_drag);
}

#[test]
fn direct_selection_cannot_apply_to_another_document_or_a_reopened_identity() {
    for reopen in [false, true] {
        let mut app = app(Tool::Pen);
        with_path(&mut app);
        let source = app.session.active().unwrap().doc.clone();
        let revision = app.session.active().unwrap().revision;
        start_command_drag(&mut app);
        if reopen {
            app.session.close(0).unwrap();
        }
        app.session.add_document((*source).clone(), None);
        app.session.active_mut().unwrap().revision = revision;
        let (before, n) = (work(&app), steps(&app));
        if !reopen {
            assert_ne!(source.id, app.session.active().unwrap().doc.id);
        } else {
            assert_eq!(source.id, app.session.active().unwrap().doc.id, "a reopened document may preserve its ID");
        }
        // The frame hook may cancel before the old pointer event arrives.
        app.sync_views();
        consume_stale_drag(&mut app);
        assert_eq!(work(&app), before);
        assert_eq!(steps(&app), n);
        assert!(app.ui.pen.is_none(), "an old release must not start a new Pen draft");
        if !reopen {
            assert_eq!(app.session.documents()[0].doc.work_path.as_ref(), source.work_path.as_ref());
        }
    }
}

#[test]
fn external_revision_cancels_preview_and_preserves_the_new_path() {
    let mut app = app(Tool::Pen);
    with_path(&mut app);
    start_command_drag(&mut app);
    assert!(super::pointer(&mut app, ToolEvent::Move { x: 50.0, y: 130.0, pressure: 1.0 }, Modifiers::COMMAND));
    app.session.execute("path.moveAnchors", json!({"name":"work", "anchors":[[0,0]], "move":[-5,7]})).unwrap();
    let (before, n) = (work(&app), steps(&app));
    consume_stale_drag(&mut app);
    assert_eq!(work(&app), before);
    assert_eq!(steps(&app), n);
    assert!(app.ui.pen.is_none());
}

#[test]
fn layer_path_and_tool_changes_cancel_the_owned_edit() {
    for change in ["layer", "path", "vectorMask", "tool"] {
        let mut app = app(Tool::Pen);
        with_path(&mut app);
        save_path(&mut app);
        let first = app.session.active().unwrap().active_layer.unwrap();
        app.run("layer.new.layer", json!({})).unwrap();
        let second = app.session.active().unwrap().active_layer.unwrap();
        app.run("layer.select", json!({"layer":first.0})).unwrap();
        start_command_drag(&mut app);
        match change {
            "layer" => {
                app.session.execute("layer.select", json!({"layer":second.0})).unwrap();
            }
            "path" => app.ui.selected_path = Some("Saved".into()),
            "vectorMask" => app.ui.vector_mask_target = true,
            "tool" => app.ui.tool = Tool::Brush,
            _ => panic!("unknown target-change fixture: {change}"),
        }
        let (before_work, before_saved, n) = (work(&app), saved(&app), steps(&app));
        consume_stale_drag(&mut app);
        assert_eq!(work(&app), before_work, "{change}");
        assert_eq!(saved(&app), before_saved, "{change}");
        assert_eq!(steps(&app), n, "{change}");
        assert!(app.ui.pen.is_none());
    }
}

#[test]
fn closing_a_document_and_changing_marquee_target_discard_old_events() {
    let mut app = app(Tool::Pen);
    with_path(&mut app);
    start_command_drag(&mut app);
    let closed = app.session.close(0).unwrap();
    app.sync_views();
    consume_stale_drag(&mut app);
    assert_eq!(closed.doc.work_path.as_ref().unwrap().subpaths[0].knots[3].anchor, Point::new(40.0, 120.0));

    app.session.add_document((*closed.doc).clone(), None);
    app.sync_views();
    save_path(&mut app);
    app.ui.tool = Tool::DirectSelection;
    assert!(super::pointer(&mut app, ToolEvent::Down { x: 30.0, y: 110.0, pressure: 1.0 }, Modifiers::NONE));
    assert!(matches!(app.ui.direct_selection.drag, Some(Drag::Marquee { .. })));
    app.ui.selected_path = Some("Saved".into());
    let n = steps(&app);
    consume_stale_drag(&mut app);
    assert_eq!(steps(&app), n);
}

#[test]
fn serialized_anchor_selection_has_no_runtime_ownership_and_is_not_restored() {
    let mut app = app(Tool::DirectSelection);
    with_path(&mut app);
    click(&mut app, [40.0, 120.0], Modifiers::NONE);
    let serialized = serde_json::to_value(&app.ui.direct_selection).unwrap();
    assert!(serialized.get("owner").is_none());
    assert!(serialized.get("drag").is_none());
    assert!(serialized.get("cancelled_drag").is_none());
    app.ui.direct_selection = serde_json::from_value(serialized).unwrap();
    assert!(app.ui.direct_selection.owner.is_none());
    super::cancel_stale(&mut app);
    assert!(app.ui.direct_selection.anchors.is_empty());
    assert!(app.ui.direct_selection.target.is_none());
}

#[test]
fn command_drag_after_failed_pen_commit_preserves_draft_and_existing_work_path() {
    let mut app = app(Tool::Pen);
    with_path(&mut app);
    app.ui.extras.snap = false;
    for [x, y] in [[1e40, 0.0], [40.0, 120.0]] {
        tool_event(&mut app, ToolEvent::Down { x, y, pressure: 1.0 }, Modifiers::NONE);
        tool_event(&mut app, ToolEvent::Up { x, y }, Modifiers::NONE);
    }
    let before_draft = app.ui.pen.as_ref().unwrap().knots.clone();
    let (before_work, n, revision) = (work(&app), steps(&app), app.session.active().unwrap().revision);
    // ⌘ off the draft ends it (a press on it would edit it in place, #4022); here that fails.
    tool_event(&mut app, ToolEvent::Down { x: 40.0, y: 40.0, pressure: 1.0 }, Modifiers::COMMAND);
    assert!(app.ui.pen.as_ref().unwrap().commit_failed);
    assert!(app.ui.direct_selection.drag.is_none(), "the press must not go on to edit the old work path");
    assert!(app.ui.direct_selection.cancelled_drag);
    tool_event(&mut app, ToolEvent::Move { x: 60.0, y: 140.0, pressure: 1.0 }, Modifiers::COMMAND);
    tool_event(&mut app, ToolEvent::Up { x: 60.0, y: 140.0 }, Modifiers::COMMAND);
    assert_eq!(app.ui.pen.as_ref().unwrap().knots, before_draft);
    assert_eq!(work(&app), before_work);
    assert_eq!(steps(&app), n);
    assert_eq!(app.session.active().unwrap().revision, revision);
    assert!(app.ui.status_error);
    assert!(!app.ui.direct_selection.cancelled_drag);
}

#[test]
fn switching_between_selection_and_convert_tools_cancels_an_in_flight_drag() {
    for (from, to) in [(Tool::DirectSelection, Tool::ConvertPoint), (Tool::ConvertPoint, Tool::DirectSelection)] {
        let mut app = app(from);
        with_path(&mut app);
        let (before, n) = (work(&app), steps(&app));
        tool_event(&mut app, ToolEvent::Down { x: 40.0, y: 120.0, pressure: 1.0 }, Modifiers::NONE);
        assert!(app.ui.direct_selection.drag.is_some());
        app.ui.tool = to;
        app.sync_views();
        consume_stale_drag(&mut app);
        assert_eq!((work(&app), steps(&app)), (before, n));
    }
}

#[test]
fn the_convert_point_tool_edits_selected_saved_paths_without_changing_the_work_path() {
    let mut app = app(Tool::ConvertPoint);
    with_path(&mut app);
    save_path(&mut app);
    app.ui.selected_path = Some("Saved".into());
    let (before_work, before_saved, n) = (work(&app), saved(&app), steps(&app));
    click(&mut app, [120.0, 40.0], Modifiers::NONE);
    assert_eq!(saved(&app).subpaths[0].knots[1], photocraft_doc::Knot::corner(120.0, 40.0));
    assert_eq!(work(&app), before_work);
    assert_eq!(steps(&app), n + 1);
    assert_eq!(app.ui.direct_selection.target, Some(PathRef::Saved(0)));
    assert!(app.session.undo());
    assert_eq!(saved(&app), before_saved);
}

#[test]
fn changing_the_channel_vector_mask_target_cancels_an_owned_edit() {
    let mut app = app(Tool::DirectSelection);
    with_path(&mut app);
    tool_event(&mut app, ToolEvent::Down { x: 40.0, y: 120.0, pressure: 1.0 }, Modifiers::NONE);
    assert!(app.ui.direct_selection.drag.is_some());
    let (before, n) = (work(&app), steps(&app));
    app.session.active_mut().unwrap().channel_view.target = photocraft_engine::channel_cmds::ChannelTarget::VectorMask;
    assert!(!app.ui.vector_mask_target, "the channel target can change before the UI syncs its mask flag");
    consume_stale_drag(&mut app);
    assert_eq!((work(&app), steps(&app)), (before, n));
}

/// Photoshop's Path Selection (black arrow) with ⌘/Ctrl is the Direct Selection tool for the
/// press: dragging a vector point of a shape moves only that anchor (one undoable step) while the
/// tool stays Path Selection. A ⌘-press off the points (the shape's interior) still picks the
/// component and drags the whole shape.
#[test]
fn path_selection_with_command_drags_a_single_anchor() {
    let mut app = app(Tool::PathSelection);
    let id = app.run("shape.create", json!({"kind": "rect", "rect": [40, 40, 80, 80], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let id = photocraft_doc::LayerId(id);
    let anchors = |app: &PhotocraftApp| -> Vec<Point> {
        let st = app.session.active().unwrap();
        let photocraft_doc::LayerContent::Shape(sh) = &st.doc.layer(id).unwrap().content else { panic!("not a shape layer") };
        sh.path.subpaths[0].knots.iter().map(|k| k.anchor).collect()
    };
    let before = anchors(&app);
    let k = before.iter().position(|p| *p == Point::new(40.0, 40.0)).expect("the top-left corner is an anchor");
    // ⌘-drag on the top-left anchor: only that anchor moves, as one step.
    let n = steps(&app);
    drag(&mut app, [40.0, 40.0], [30.0, 25.0], Modifiers::COMMAND);
    assert_eq!(app.ui.tool, Tool::PathSelection, "the tool stays Path Selection");
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, k]], "the point under the press is selected");
    let moved = anchors(&app);
    assert_eq!(moved[k], Point::new(30.0, 25.0), "the dragged anchor moved");
    for (i, (a, b)) in moved.iter().zip(&before).enumerate() {
        assert!(i == k || a == b, "anchor {i} stays: {a:?} vs {b:?}");
    }
    assert_eq!(steps(&app), n + 1, "one undoable step for the whole drag");
    // A ⌘-press off the points (the shape's interior): Path Selection picks the component and
    // drags the whole shape, not a single anchor.
    drag(&mut app, [80.0, 60.0], [85.0, 67.0], Modifiers::COMMAND);
    let want: Vec<Point> = moved.iter().map(|p| Point::new(p.x + 5.0, p.y + 7.0)).collect();
    assert_eq!(anchors(&app), want, "the whole shape moved by the drag");
    assert_eq!(app.ui.tool, Tool::PathSelection, "the tool stays Path Selection");
}

/// ⇧ dragging a rectangle's top edge (its two anchors selected) keeps the edges parallel, so the
/// shape stays a live rectangle and its corner radii can still be set afterwards.
#[test]
fn shift_dragging_a_rectangles_edge_anchors_keeps_it_live() {
    let mut app = app(Tool::DirectSelection);
    let id = app.run("shape.create", json!({"kind": "rect", "rect": [40, 40, 80, 60], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap();
    let id = photocraft_doc::LayerId(id);
    app.ui.extras.snap = false;
    app.ui.view.show.smart_guides = false;
    let live = |app: &PhotocraftApp| -> Option<photocraft_doc::vector::LiveShape> {
        let st = app.session.active().unwrap();
        match &st.doc.layer(id).unwrap().content {
            photocraft_doc::LayerContent::Shape(sh) => sh.live.clone(),
            _ => panic!("not a shape layer"),
        }
    };
    // Marquee the top edge's two anchors.
    drag(&mut app, [30.0, 30.0], [130.0, 50.0], Modifiers::NONE);
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 0], [0, 1]], "the top edge's anchors are selected");
    // Drag one of them with ⇧ held: the move is constrained vertically and both anchors go.
    tool_event(&mut app, ToolEvent::Down { x: 40.0, y: 40.0, pressure: 1.0 }, Modifiers::NONE);
    tool_event(&mut app, ToolEvent::Move { x: 41.0, y: 60.0, pressure: 1.0 }, Modifiers::SHIFT);
    tool_event(&mut app, ToolEvent::Up { x: 41.0, y: 60.0 }, Modifiers::SHIFT);
    assert_eq!(
        live(&app),
        Some(photocraft_doc::vector::LiveShape::Rect { rect: [40.0, 60.0, 80.0, 40.0], radii: [0.0; 4] }),
        "the moved top edge is parallel: still a live rectangle"
    );
    // Its corner radius can be set again.
    app.run("shape.edit", json!({"layer": id.0, "radii": [10, 10, 10, 10]})).unwrap();
    assert!(matches!(live(&app), Some(photocraft_doc::vector::LiveShape::Rect { radii, .. }) if radii == [10.0; 4]));
    // A ⇧ drag of one corner alone breaks the rectangle: the live shape is gone.
    app.run("edit.undo", json!({})).unwrap();
    app.run("edit.undo", json!({})).unwrap();
    assert!(live(&app).is_some());
    drag(&mut app, [150.0, 150.0], [150.0, 150.0], Modifiers::NONE);
    tool_event(&mut app, ToolEvent::Down { x: 40.0, y: 40.0, pressure: 1.0 }, Modifiers::NONE);
    tool_event(&mut app, ToolEvent::Move { x: 60.0, y: 40.0, pressure: 1.0 }, Modifiers::SHIFT);
    tool_event(&mut app, ToolEvent::Up { x: 60.0, y: 40.0 }, Modifiers::SHIFT);
    assert!(live(&app).is_none(), "one corner moved off the rectangle: a plain path");
}

/// The active document's shape layer `id`, for the shape-layer regression tests below.
fn shape_layer(app: &PhotocraftApp, id: photocraft_doc::LayerId) -> photocraft_doc::ShapeLayer {
    let st = app.session.active().unwrap();
    match &st.doc.layer(id).unwrap().content {
        photocraft_doc::LayerContent::Shape(sh) => sh.clone(),
        _ => panic!("not a shape layer"),
    }
}

fn shape_anchors(app: &PhotocraftApp, id: photocraft_doc::LayerId) -> Vec<Point> {
    shape_layer(app, id).path.subpaths[0].knots.iter().map(|k| k.anchor).collect()
}

fn mods_ctrl_only() -> Modifiers {
    Modifiers { ctrl: true, ..Default::default() }
}

/// Direct Selection: marquee the top edge's two anchors, then ⌘/Ctrl-drag one of them: both move,
/// the rectangle stays a live rectangle, and its corner radii can still be set.
#[test]
fn direct_selection_marquee_then_command_drag_moves_all_selected() {
    for mods in [Modifiers::COMMAND, mods_ctrl_only()] {
        let mut app = app(Tool::DirectSelection);
        let id = photocraft_doc::LayerId(app.run("shape.create", json!({"kind": "rect", "rect": [40, 40, 80, 60], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap());
        app.ui.extras.snap = false;
        app.ui.view.show.smart_guides = false;
        drag(&mut app, [30.0, 30.0], [130.0, 50.0], Modifiers::NONE);
        assert_eq!(app.ui.direct_selection.anchors, vec![[0, 0], [0, 1]], "the top edge's anchors are selected");
        let n = steps(&app);
        drag(&mut app, [40.0, 40.0], [40.0, 55.0], mods);
        assert_eq!(
            shape_anchors(&app, id),
            vec![Point::new(40.0, 55.0), Point::new(120.0, 55.0), Point::new(120.0, 100.0), Point::new(40.0, 100.0)],
            "both selected anchors moved with {mods:?}"
        );
        assert_eq!(shape_layer(&app, id).path.subpaths[0].knots.len(), 4, "no anchor added");
        assert_eq!(steps(&app), n + 1, "one history step for the drag");
        assert!(
            matches!(shape_layer(&app, id).live, Some(photocraft_doc::vector::LiveShape::Rect { rect, radii }) if rect == [40.0, 55.0, 80.0, 45.0] && radii == [0.0; 4]),
            "the moved top edge is parallel: still a live rectangle"
        );
        app.run("shape.edit", json!({"layer": id.0, "radii": [10, 10, 10, 10]})).unwrap();
        assert!(matches!(shape_layer(&app, id).live, Some(photocraft_doc::vector::LiveShape::Rect { radii, .. }) if radii == [10.0; 4]));
    }
}

/// Path Selection + ⌘/Ctrl (both the platform command key and a physical Control): a blank-canvas
/// drag boxes anchors (it no longer moves the whole shape), and with the modifier still held ⇧
/// dragging one selected anchor moves all selected anchors; the moved top edge keeps the rectangle
/// live so its corner radii stay editable.
#[test]
fn path_selection_with_command_marquee_selects_and_drags_anchors() {
    for mods in [Modifiers::COMMAND, mods_ctrl_only()] {
        let mut app = app(Tool::PathSelection);
        let id = photocraft_doc::LayerId(app.run("shape.create", json!({"kind": "rect", "rect": [40, 40, 80, 60], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap());
        app.ui.extras.snap = false;
        app.ui.view.show.smart_guides = false;
        // A blank-canvas drag with ⌘/Ctrl boxes the top edge's two anchors.
        drag(&mut app, [20.0, 30.0], [130.0, 50.0], mods);
        assert_eq!(app.ui.tool, Tool::PathSelection, "the tool stays Path Selection");
        assert_eq!(app.ui.direct_selection.target, Some(PathRef::Layer(id.0)));
        assert_eq!(app.ui.direct_selection.anchors, vec![[0, 0], [0, 1]], "the marquee boxed the two top anchors with {mods:?}");
        assert_eq!(
            shape_anchors(&app, id),
            vec![Point::new(40.0, 40.0), Point::new(120.0, 40.0), Point::new(120.0, 100.0), Point::new(40.0, 100.0)],
            "the marquee moved nothing"
        );
        // ⇧ while dragging one of them down: the two move together, keeping the edges parallel.
        let n = steps(&app);
        let shift = Modifiers { shift: true, ..mods };
        tool_event(&mut app, ToolEvent::Down { x: 40.0, y: 40.0, pressure: 1.0 }, mods);
        tool_event(&mut app, ToolEvent::Move { x: 41.0, y: 60.0, pressure: 1.0 }, shift);
        tool_event(&mut app, ToolEvent::Up { x: 41.0, y: 60.0 }, shift);
        assert_eq!(
            shape_anchors(&app, id),
            vec![Point::new(40.0, 60.0), Point::new(120.0, 60.0), Point::new(120.0, 100.0), Point::new(40.0, 100.0)],
            "both boxed anchors moved with {mods:?}"
        );
        assert_eq!(shape_layer(&app, id).path.subpaths[0].knots.len(), 4, "no anchor added");
        assert_eq!(steps(&app), n + 1, "one history step");
        assert!(
            matches!(shape_layer(&app, id).live, Some(photocraft_doc::vector::LiveShape::Rect { rect, radii }) if rect == [40.0, 60.0, 80.0, 40.0] && radii == [0.0; 4]),
            "still a live rectangle after the ⇧ move"
        );
        app.run("shape.edit", json!({"layer": id.0, "radii": [10, 10, 10, 10]})).unwrap();
        assert!(matches!(shape_layer(&app, id).live, Some(photocraft_doc::vector::LiveShape::Rect { radii, .. }) if radii == [10.0; 4]), "corner radii are still draggable/editable");
    }
}

/// Direct Selection dragging one anchor of a live rectangle moves that anchor alone in one step:
/// the knot count is unchanged and nothing is left at the old position.
#[test]
fn dragging_an_anchor_of_a_live_rect_never_adds_an_anchor() {
    let mut app = app(Tool::DirectSelection);
    let id = photocraft_doc::LayerId(app.run("shape.create", json!({"kind": "rect", "rect": [40, 40, 80, 60], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap());
    app.ui.extras.snap = false;
    app.ui.view.show.smart_guides = false;
    let n = steps(&app);
    drag(&mut app, [120.0, 40.0], [135.0, 30.0], Modifiers::NONE);
    assert_eq!(shape_layer(&app, id).path.subpaths[0].knots.len(), 4, "no anchor added");
    assert_eq!(
        shape_anchors(&app, id),
        vec![Point::new(40.0, 40.0), Point::new(135.0, 30.0), Point::new(120.0, 100.0), Point::new(40.0, 100.0)],
        "only the dragged anchor moved; nothing stays at the old top-right corner"
    );
    assert_eq!(steps(&app), n + 1, "one history step");
}

/// Curvature Pen + ⌥ on an anchor: converts it to a smooth point with symmetric collinear handles,
/// in one step; no anchor is added (four knots stay four).
#[test]
fn curvature_pen_alt_drag_on_anchor_converts_to_smooth_without_adding_anchor() {
    let mut app = app(Tool::CurvaturePen);
    with_corner_square(&mut app);
    let n = steps(&app);
    drag(&mut app, [160.0, 40.0], [190.0, 20.0], Modifiers::ALT);
    let sp = &work(&app).subpaths[0];
    assert_eq!(sp.knots.len(), 4, "no anchor was added");
    let k = sp.knots[1];
    assert_eq!(k.anchor, Point::new(160.0, 40.0), "the anchor stayed where it was");
    assert!(k.smooth, "it became a smooth point: {k:?}");
    assert_eq!((k.in_ctrl, k.out_ctrl), (Point::new(130.0, 60.0), Point::new(190.0, 20.0)), "two symmetric handles on one line");
    assert_eq!(steps(&app), n + 1, "one history step");
    assert!(app.ui.pen.is_none(), "no pen path was started");
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 1]], "the converted anchor stays selected so its handles show");
}

/// Curvature Pen + ⌥ on a segment (not on an anchor) does nothing: never adds an anchor.
#[test]
fn curvature_pen_alt_on_a_segment_adds_no_anchor() {
    let mut app = app(Tool::CurvaturePen);
    with_corner_square(&mut app);
    let before = work(&app);
    let n = steps(&app);
    drag(&mut app, [100.0, 40.0], [100.0, 10.0], Modifiers::ALT);
    assert_eq!((work(&app), steps(&app)), (before, n));
}

/// Curvature Pen with a physical Control (or ⌘ on the Mac) drags the anchor under the pointer like
/// Direct Selection, instead of entering its add-anchor-on-segment path; the knot count is unchanged.
#[test]
fn curvature_pen_with_ctrl_drags_anchor_without_adding_a_point() {
    for mods in [Modifiers::COMMAND, mods_ctrl_only()] {
        let mut app = app(Tool::CurvaturePen);
        with_corner_square(&mut app);
        let n = steps(&app);
        drag(&mut app, [160.0, 40.0], [180.0, 30.0], mods);
        let sp = &work(&app).subpaths[0];
        assert_eq!(sp.knots.len(), 4, "no anchor added with {mods:?}");
        assert_eq!(sp.knots[1].anchor, Point::new(180.0, 30.0), "the anchor moved with {mods:?}");
        assert_eq!(sp.knots[0].anchor, Point::new(40.0, 40.0), "the other anchors stay");
        assert_eq!(steps(&app), n + 1, "one history step");
    }
}

/// A Curvature Pen press just beside an anchor (visually on the point, outside the 6 pt anchor
/// circle) snaps to that anchor rather than inserting a new anchor beside it.
#[test]
fn curvature_pen_press_near_an_anchor_grabs_it_instead_of_adding_a_point() {
    let mut app = app(Tool::CurvaturePen);
    with_corner_square(&mut app);
    let n = steps(&app);
    drag(&mut app, [152.0, 40.0], [152.0, 10.0], Modifiers::NONE);
    let sp = &work(&app).subpaths[0];
    assert_eq!(sp.knots.len(), 4, "no anchor added near the corner");
    assert_eq!(sp.knots[1].anchor, Point::new(160.0, 10.0), "the corner anchor itself moved");
    assert_eq!(steps(&app), n + 1, "one history step");
}

/// 2026-12-27: the Curvature Pen with several anchors already selected moves the whole selection
/// when pressed on one of them; it must not collapse the selection, add an anchor or curve only
/// the pressed point.
#[test]
fn curvature_pen_drag_selected_anchors_moves_them_without_adding() {
    let mut app = app(Tool::CurvaturePen);
    with_path(&mut app);
    let n = steps(&app);
    drag(&mut app, [20.0, 30.0], [130.0, 50.0], mods_ctrl_only());
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 0], [0, 1]]);
    drag(&mut app, [120.0, 40.0], [140.0, 60.0], Modifiers::NONE);
    let sp = &work(&app).subpaths[0];
    assert_eq!(sp.knots.len(), 4, "no anchor added");
    assert_eq!(sp.knots[0].anchor, Point::new(60.0, 60.0), "the other selected anchor moved too");
    assert_eq!(sp.knots[1].anchor, Point::new(140.0, 60.0), "the pressed anchor moved");
    assert_eq!(sp.knots[2].anchor, Point::new(120.0, 120.0), "unselected anchors stay");
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 0], [0, 1]], "the selection stays intact");
    assert_eq!(steps(&app), n + 1, "the box selection adds no history step; the drag is one step");
}

/// A path whose smooth anchor 1 at (120, 40) has short handles 5 px either side, inside the
/// 6 pt anchor grab radius (the rounded-corner / zoomed-out situation).
fn with_short_handle_path(app: &mut PhotocraftApp) {
    let path = json!({"subpaths": [{"closed": true, "knots": [
        [40, 40],
        {"anchor": [120, 40], "in": [115, 40], "out": [125, 40], "smooth": true},
        [120, 120],
        [40, 120],
    ]}]});
    app.run("path.set", json!({"name": "work", "path": path})).unwrap();
}

/// 2026-12-27: clicking an anchor selects it and shows its handles; dragging the selected anchor
/// again must move the anchor, not the short handle that sits inside the same grab circle.
#[test]
fn selected_anchor_drag_wins_over_shown_handle() {
    let mut app = app(Tool::DirectSelection);
    with_short_handle_path(&mut app);
    click(&mut app, [120.0, 40.0], Modifiers::NONE);
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 1]], "the anchor is selected and its handles show");
    let n = steps(&app);
    drag(&mut app, [120.0, 40.0], [140.0, 50.0], Modifiers::NONE);
    let sp = &work(&app).subpaths[0];
    assert_eq!(sp.knots.len(), 4, "no anchor added or moved to a new position");
    let k = sp.knots[1];
    assert_eq!(k.anchor, Point::new(140.0, 50.0), "the anchor itself moved, not a handle");
    assert_eq!((k.in_ctrl, k.out_ctrl), (Point::new(135.0, 50.0), Point::new(145.0, 50.0)), "handles translated with the anchor");
    assert_eq!(steps(&app), n + 1, "one history step");
}

/// 2026-12-27: with several anchors selected (some with short shown handles), dragging one of
/// the selected anchors moves the whole selected set, never a single handle.
#[test]
fn multi_selected_anchors_with_handles_drag_together() {
    let mut app = app(Tool::DirectSelection);
    with_short_handle_path(&mut app);
    click(&mut app, [40.0, 40.0], Modifiers::NONE);
    click(&mut app, [120.0, 40.0], Modifiers::SHIFT);
    assert_eq!(app.ui.direct_selection.anchors, vec![[0, 0], [0, 1]]);
    let n = steps(&app);
    drag(&mut app, [120.0, 40.0], [140.0, 50.0], Modifiers::NONE);
    let sp = &work(&app).subpaths[0];
    assert_eq!(sp.knots.len(), 4, "no anchor added");
    assert_eq!(sp.knots[0].anchor, Point::new(60.0, 50.0), "the other selected anchor moved too");
    assert_eq!(sp.knots[1].anchor, Point::new(140.0, 50.0));
    assert_eq!(sp.knots[2].anchor, Point::new(120.0, 120.0), "unselected anchors stay");
    assert_eq!(steps(&app), n + 1, "one history step for both anchors");
}

/// 2026-12-27: ⌘/Ctrl-dragging selected anchors never creates or moves a handle; the handles of
/// a selected smooth anchor just translate with it and corner anchors keep retracted handles.
#[test]
fn command_drag_selected_anchors_never_creates_or_moves_handles() {
    for mods in [Modifiers::COMMAND, mods_ctrl_only()] {
        let mut app = app(Tool::DirectSelection);
        with_short_handle_path(&mut app);
        click(&mut app, [40.0, 40.0], Modifiers::NONE);
        click(&mut app, [120.0, 40.0], Modifiers::SHIFT);
        let n = steps(&app);
        drag(&mut app, [120.0, 40.0], [120.0, 60.0], mods);
        let sp = &work(&app).subpaths[0];
        assert_eq!(sp.knots.len(), 4, "no anchor added with {mods:?}");
        assert_eq!(sp.knots[0].anchor, Point::new(40.0, 60.0), "the selected corner moved with {mods:?}");
        assert_eq!(sp.knots[1].anchor, Point::new(120.0, 60.0), "the selected smooth anchor moved with {mods:?}");
        assert_eq!((sp.knots[0].in_ctrl, sp.knots[0].out_ctrl), (Point::new(40.0, 60.0), Point::new(40.0, 60.0)), "the corner stays without handles with {mods:?}");
        assert_eq!((sp.knots[1].in_ctrl, sp.knots[1].out_ctrl), (Point::new(115.0, 60.0), Point::new(125.0, 60.0)), "handles translated, never turned or created with {mods:?}");
        assert_eq!(steps(&app), n + 1, "one history step with {mods:?}");
    }
}

/// 2026-12-27: with selected anchors, ⌘/Ctrl+arrows nudge only the selected anchors (⇧ 10 px),
/// instead of doing nothing; each press is one history step and unselected anchors/layers stay.
#[test]
fn ctrl_arrow_keys_nudge_selected_anchors() {
    for mods in [Modifiers::COMMAND, mods_ctrl_only()] {
        let mut app = app(Tool::DirectSelection);
        with_path(&mut app);
        click(&mut app, [40.0, 40.0], Modifiers::NONE);
        click(&mut app, [40.0, 120.0], Modifiers::SHIFT);
        let n = steps(&app);
        assert!(press(&mut app, egui::Key::ArrowRight, mods), "⌘/Ctrl+→ nudges with {mods:?}");
        assert_eq!((anchor(&app, 0), anchor(&app, 3)), (Point::new(41.0, 40.0), Point::new(41.0, 120.0)));
        assert_eq!(anchor(&app, 1), Point::new(120.0, 40.0), "unselected anchors stay");
        assert_eq!(steps(&app), n + 1, "one history step per press");
        assert!(press(&mut app, egui::Key::ArrowDown, mods | Modifiers::SHIFT));
        assert_eq!((anchor(&app, 0), anchor(&app, 3)), (Point::new(41.0, 50.0), Point::new(41.0, 130.0)), "⌘/Ctrl+⇧+arrow nudges 10 px");
        assert_eq!(steps(&app), n + 2);
    }
}

/// 2026-12-27: Path Selection + ⌘/Ctrl boxes anchors on blank canvas, then the same modifier
/// with arrow keys nudges the boxed anchors directly (not the whole shape/layer).
#[test]
fn path_selection_ctrl_arrow_keys_nudge_selected_anchors() {
    for mods in [Modifiers::COMMAND, mods_ctrl_only()] {
        let mut app = app(Tool::PathSelection);
        let id = photocraft_doc::LayerId(app.run("shape.create", json!({"kind": "rect", "rect": [40, 40, 80, 60], "fill": "#ff0000"})).unwrap()["layer"].as_u64().unwrap());
        app.ui.extras.snap = false;
        app.ui.view.show.smart_guides = false;
        drag(&mut app, [20.0, 30.0], [130.0, 50.0], mods);
        assert_eq!(app.ui.direct_selection.anchors, vec![[0, 0], [0, 1]]);
        let n = steps(&app);
        assert!(press(&mut app, egui::Key::ArrowRight, mods), "⌘/Ctrl+→ nudges Path Selection anchors with {mods:?}");
        assert_eq!(
            shape_anchors(&app, id),
            vec![Point::new(41.0, 40.0), Point::new(121.0, 40.0), Point::new(120.0, 100.0), Point::new(40.0, 100.0)],
            "only the boxed anchors moved; the shape was not moved as a layer with {mods:?}"
        );
        assert_eq!(steps(&app), n + 1, "one history step per press");
    }
}
