//! Selected path components and their Path Operations, as in Photoshop. Path Selection (A) clicks a
//! component to select it (⇧ adds or removes one, a click off every component deselects) and drags
//! the selected components. With components selected, Path Selection's Path Operations menu and
//! its keys (`+` Combine Shapes, `-` Subtract Front Shape) change their operation through
//! `path.setOperation`, one History step; with none selected, and always with the Pen tools (which
//! show no component selection), they set how the next path is added. The first component always
//! combines, so it keeps its operation. The selection is Direct Selection's: every anchor of a
//! selected component.

use egui::{Event, Key, Modifiers};
use photocraft_doc::{LayerContent, Path, PathOp};
use photocraft_geom::Point;
use serde_json::json;

use crate::PhotocraftApp;
use crate::direct_select::{DirectSelection, Edit, Drag, PathRef, active_paths};
use crate::state::Tool;

/// The `pen_path_op` value of an operation (`Join` belongs to its component's first subpath).
fn op_value(op: PathOp) -> &'static str {
    match op {
        PathOp::Combine | PathOp::Join => "combine",
        PathOp::Subtract => "subtract",
        PathOp::Intersect => "intersect",
        PathOp::Exclude => "exclude",
    }
}

/// The path Path Selection selects in: the targeted vector mask or the active shape layer's
/// path, else the Work Path (`active_paths`, front first).
fn target(app: &PhotocraftApp) -> Option<(PathRef, Path)> {
    active_paths(app).into_iter().next()
}

/// The tools that act on selected path components: Path Selection, and the Shape tools, whose
/// ⌘/Ctrl-press picks a component of the shape under the pointer.
fn selects_components(tool: Tool) -> bool {
    tool == Tool::PathSelection || crate::vector_ui::is_shape_tool(tool)
}

/// The selected components: their path and the first subpath of each, in order. `None` with
/// nothing selected, a selection on a path that is not an active one any more, or a tool that
/// does not act on components (the only ones that show them).
pub(crate) fn selected(app: &PhotocraftApp) -> Option<(PathRef, Path, Vec<usize>)> {
    if !selects_components(app.ui.tool) {
        return None;
    }
    let sel = &app.ui.direct_selection;
    if !crate::direct_select::still_valid(app, sel) {
        return None;
    }
    let r = sel.target.filter(|r| *r != PathRef::Pen)?;
    let (_, path) = active_paths(app).into_iter().find(|(p, _)| *p == r)?;
    let components = path.components();
    let mut heads: Vec<usize> = sel.anchors.iter().filter_map(|[s, _]| components.iter().find(|c| c.contains(s)).map(|c| c.start)).collect();
    heads.sort_unstable();
    heads.dedup();
    (!heads.is_empty()).then_some((r, path, heads))
}

/// Keeps a component selection across a `shape.edit` that changed the path (corner radius or
/// Properties edit): rebinds it to the new revision and refreshes the selected components'
/// anchors, whose count changes when a sharp rectangle becomes rounded or back.
pub(crate) fn rebind_shape_selection(app: &mut PhotocraftApp, saved: DirectSelection) {
    crate::direct_select::keep_after_command(app, saved);
    let Some((_, path, heads)) = selected(app) else { return };
    let components = path.components();
    let mut anchors = Vec::new();
    for h in heads {
        if let Some(c) = components.iter().find(|c| c.start == h) {
            for s in c.clone() {
                if let Some(sp) = path.subpaths.get(s) {
                    for k in 0..sp.knots.len() {
                        anchors.push([s, k]);
                    }
                }
            }
        }
    }
    if !anchors.is_empty() {
        app.ui.direct_selection.anchors = anchors;
    }
}

/// Starts a component marquee on the active shape layer for a Shape tool's ⌘/Ctrl-press on blank
/// canvas while Select Across Layers is off. The marquee selects the anchors inside the box on
/// that layer's path only, so whole components within the box are selected; the Shape tool never
/// falls through to drawing a new shape.
pub(crate) fn shape_command_marquee(app: &mut PhotocraftApp, at: [f64; 2], add: bool) {
    let active_shape = app.session.active().and_then(|st| {
        let id = st.active_layer?;
        matches!(st.doc.layer(id)?.content, LayerContent::Shape(_)).then_some(id)
    });
    app.ui.direct_selection = match active_shape {
        Some(id) => DirectSelection {
            target: Some(PathRef::Layer(id.0)),
            drag: Some(Drag::Marquee { start: at, end: at, add }),
            owner: crate::direct_select::Owner::current(app),
            ..Default::default()
        },
        None => DirectSelection::default(),
    };
}

/// The operation every selected component has, for the menu's icon; `None` when they differ.
pub(crate) fn selected_op(app: &PhotocraftApp) -> Option<&'static str> {
    let (_, path, heads) = selected(app)?;
    let mut ops = heads.iter().filter(|h| **h < path.subpaths.len()).map(|h| op_value(path.effective_op(*h)));
    let first = ops.next()?;
    ops.all(|o| o == first).then_some(first)
}

/// A Path Operations pick (menu or key): the selected components take `op`, and the tool keeps it
/// for the next path. New Layer is not an operation a component can have: it only sets the tool.
/// The first component always combines (it is what the others act on), so it keeps its operation.
pub(crate) fn set_op(app: &mut PhotocraftApp, op: &str) -> Result<(), String> {
    app.ui.tool_options.pen_path_op = op.into();
    if op == "newLayer" {
        return Ok(());
    }
    let Some((r, path, heads)) = selected(app) else { return Ok(()) };
    let heads: Vec<usize> = heads.into_iter().filter(|h| *h != 0).collect();
    if heads.iter().all(|h| path.subpaths.get(*h).is_some_and(|s| op_value(s.op) == op)) {
        return Ok(());
    }
    let mut params = r.params(app);
    params["subpaths"] = json!(heads);
    params["op"] = json!(op);
    run_selected_command(app, "path.setOperation", params)
}

fn run_selected_command(app: &mut PhotocraftApp, id: &str, params: serde_json::Value) -> Result<(), String> {
    let selection = std::mem::take(&mut app.ui.direct_selection);
    let result = app.run(id, params);
    if result.is_ok() || crate::direct_select::still_valid(app, &selection) {
        crate::direct_select::keep_after_command(app, selection);
    }
    result.map(|_| ())
}

/// The component of `path` under `at`: on its outline within `tol`, else inside it. The frontmost
/// (last) component wins.
fn component_at(path: &Path, at: [f64; 2], tol: f64) -> Option<std::ops::Range<usize>> {
    let components = path.components();
    if let Some(hit) = photocraft_vector::edit::hit(path, Point::new(at[0], at[1]), tol, &[]) {
        let s = match hit {
            photocraft_vector::edit::Hit::Anchor([s, _])
            | photocraft_vector::edit::Hit::Handle([s, _], _)
            | photocraft_vector::edit::Hit::Segment([s, _], _) => s,
        };
        return components.into_iter().find(|c| c.contains(&s));
    }
    components.into_iter().rev().find(|c| {
        // Even-odd over the component's flattened subpaths: a hole in it is not inside.
        let crossings: usize = path
            .subpaths
            .get(c.clone())
            .unwrap_or_default()
            .iter()
            .filter(|s| s.closed)
            .map(|s| crossings(&photocraft_vector::flatten::flatten_subpath(s, 0.25).pts, at))
            .sum();
        crossings % 2 == 1
    })
}

/// Is a component of Path Selection's target path under document point `at`? Path Selection with
/// ⌘/Ctrl over a component keeps its component pick and drag; anywhere else is the anchor marquee.
pub(crate) fn component_under(app: &PhotocraftApp, at: [f64; 2]) -> bool {
    let tol = 6.0 / f64::from(app.point_zoom().max(0.01));
    target(app).is_some_and(|(_, path)| component_at(&path, at, tol).is_some())
}

/// How many edges of the closed polygon `pts` a ray from `at` to the right crosses.
fn crossings(pts: &[(f64, f64)], at: [f64; 2]) -> usize {
    let n = pts.len();
    (0..n)
        .filter(|&i| {
            let (Some(&(xi, yi)), Some(&(xj, yj))) = (pts.get(i), pts.get((i + 1) % n)) else { return false };
            (yi > at[1]) != (yj > at[1]) && at[0] < (xj - xi) * (at[1] - yi) / (yj - yi) + xi
        })
        .count()
}

/// Path Selection's press at `at`: selects the component there (⇧ adds or removes it). Pressing a
/// selected component keeps the selection, so the drag moves all of it; pressing off every
/// component deselects, unless ⇧ is held.
pub(crate) fn press(app: &mut PhotocraftApp, at: [f64; 2], shift: bool) {
    let tol = 6.0 / f64::from(app.point_zoom().max(0.01));
    let Some((r, path)) = target(app) else {
        app.ui.direct_selection = DirectSelection::default();
        return;
    };
    let current = selected(app).filter(|(sr, ..)| *sr == r).map(|(.., heads)| heads).unwrap_or_default();
    let Some(hit) = component_at(&path, at, tol) else {
        if !shift {
            app.ui.direct_selection = DirectSelection::default();
        }
        return;
    };
    let was_selected = current.contains(&hit.start);
    let heads: Vec<usize> = match (shift, was_selected) {
        (true, true) => current.into_iter().filter(|h| *h != hit.start).collect(),
        (true, false) => current.into_iter().chain([hit.start]).collect(),
        (false, true) => current,
        (false, false) => vec![hit.start],
    };
    let components = path.components();
    let anchors = components
        .iter()
        .filter(|c| heads.contains(&c.start))
        .flat_map(|c| c.clone())
        .flat_map(|s| (0..path.subpaths.get(s).map_or(0, |sp| sp.knots.len())).map(move |k| [s, k]))
        .collect::<Vec<_>>();
    app.ui.direct_selection = if anchors.is_empty() {
        DirectSelection::default()
    } else {
        DirectSelection { target: Some(r), anchors, owner: crate::direct_select::Owner::current(app), ..Default::default() }
    };
}

/// The component of the shape layer under `at` for a Shape tool's ⌘/Ctrl-press: the frontmost
/// visible, unlocked shape layer with a component there, or only the active layer when Select
/// Across Layers is off.
fn shape_component_at(app: &PhotocraftApp, at: [f64; 2], tol: f64) -> Option<(u64, Path, std::ops::Range<usize>)> {
    let st = app.session.active()?;
    let mut layers: Vec<photocraft_doc::LayerId> = Vec::new();
    if app.ui.tool_options.cross_layer_select {
        for (path, _, l) in st.doc.walk().iter().rev() {
            if !l.visible || !(1..=path.len()).all(|n| st.doc.layer_at(&path[..n]).is_some_and(|a| a.visible)) {
                continue;
            }
            if matches!(l.content, LayerContent::Shape(_)) {
                layers.push(l.id);
            }
        }
    } else if let Some(id) = st.active_layer {
        layers.push(id);
    }
    layers.into_iter().find_map(|id| {
        let locks = st.doc.effective_locks(id);
        if locks.all || locks.pixels {
            return None;
        }
        let l = st.doc.layer(id)?;
        let LayerContent::Shape(sh) = &l.content else { return None };
        component_at(&sh.path, at, tol).map(|c| (id.0, sh.path.clone(), c))
    })
}

/// The anchors of the components whose first subpaths are `heads`, in path order.
fn anchors_of(path: &Path, heads: &[usize]) -> Vec<[usize; 2]> {
    path.components()
        .iter()
        .filter(|c| heads.contains(&c.start))
        .flat_map(|c| c.clone())
        .flat_map(|s| (0..path.subpaths.get(s).map_or(0, |sp| sp.knots.len())).map(move |k| [s, k]))
        .collect()
}

/// A Shape tool's ⌘/Ctrl-press at `at`: the shape component under the pointer becomes the
/// selected component (⇧ adds or removes one, ⌥ removes one from the selection, a plain press
/// keeps an already selected component so the drag moves every selected one) and the press starts
/// dragging the selected components, so the release commits one `path.moveAnchors`. False when
/// there is no shape component under the pointer: the press then moves the layer as before.
pub(crate) fn shape_command_press(app: &mut PhotocraftApp, at: [f64; 2], mods: Modifiers) -> bool {
    let tol = 6.0 / f64::from(app.point_zoom().max(0.01));
    let Some((id, path, hit)) = shape_component_at(app, at, tol) else { return false };
    if app.session.active().and_then(|st| st.active_layer).map(|l| l.0) != Some(id) && app.run("layer.select", json!({"layer": id})).is_err() {
        return false;
    }
    let r = PathRef::Layer(id);
    let components = path.components();
    let current: Vec<usize> = if crate::direct_select::still_valid(app, &app.ui.direct_selection) && app.ui.direct_selection.target == Some(r) {
        let mut heads: Vec<usize> = app
            .ui
            .direct_selection
            .anchors
            .iter()
            .filter_map(|[s, _]| components.iter().find(|c| c.contains(s)).map(|c| c.start))
            .collect();
        heads.sort_unstable();
        heads.dedup();
        heads
    } else {
        Vec::new()
    };
    let was_selected = current.contains(&hit.start);
    let heads: Vec<usize> = if mods.alt {
        // ⌥ takes the component out of the selection; one that isn't selected changes nothing.
        if !was_selected {
            return true;
        }
        current.into_iter().filter(|h| *h != hit.start).collect()
    } else if mods.shift {
        if was_selected {
            current.into_iter().filter(|h| *h != hit.start).collect()
        } else {
            current.into_iter().chain([hit.start]).collect()
        }
    } else if was_selected {
        current
    } else {
        vec![hit.start]
    };
    let anchors = anchors_of(&path, &heads);
    if anchors.is_empty() {
        app.ui.direct_selection = DirectSelection::default();
        return true;
    }
    let owner = crate::direct_select::Owner::current(app);
    app.ui.direct_selection = DirectSelection {
        target: Some(r),
        anchors: anchors.clone(),
        owner,
        drag: Some(Drag::Edit { target: r, base: path, edit: Edit::Anchors(anchors), start: at, end: at, preview: None, axis: false }),
        ..Default::default()
    };
    true
}

/// A Shape tool's ⌘/Ctrl+⌥-press on the active shape layer: copies the component under the
/// pointer (or the selected components when pressing a selected one / blank canvas) inside the
/// same shape layer with `path.duplicateComponents` and drags the copies, one History step.
/// Never picks another layer or duplicates the layer: a focus-layer copy is content only, and
/// whole-layer content may only be copied when every component is selected. Returns false when
/// the active layer is not a shape layer, so the caller can refuse or handle raster content.
pub(crate) fn shape_alt_copy_press(app: &mut PhotocraftApp, at: [f64; 2]) -> bool {
    let Some(st) = app.session.active() else { return false };
    let Some(id) = st.active_layer else { return false };
    let Some(layer) = st.doc.layer(id) else { return false };
    let LayerContent::Shape(sh) = &layer.content else { return false };
    let locks = st.doc.effective_locks(id);
    if locks.all || locks.pixels {
        app.ui.status = tl!("This shape layer is locked.").into();
        app.ui.status_error = false;
        return true;
    }
    let path = sh.path.clone();
    let r = PathRef::Layer(id.0);
    let tol = 6.0 / f64::from(app.point_zoom().max(0.01));
    let hit = component_at(&path, at, tol);
    let components = path.components();
    let current: Vec<usize> = if crate::direct_select::still_valid(app, &app.ui.direct_selection) && app.ui.direct_selection.target == Some(r) {
        let mut heads: Vec<usize> = app
            .ui
            .direct_selection
            .anchors
            .iter()
            .filter_map(|[s, _]| components.iter().find(|c| c.contains(s)).map(|c| c.start))
            .collect();
        heads.sort_unstable();
        heads.dedup();
        heads
    } else {
        Vec::new()
    };
    let source: Vec<usize> = match hit {
        Some(range) => {
            if current.contains(&range.start) {
                current
            } else {
                vec![range.start]
            }
        }
        None => {
            if current.is_empty() {
                app.ui.status = tl!("Select all components, or press on a component, to copy it; whole content copies only when everything is selected.").into();
                app.ui.status_error = false;
                return true;
            }
            current
        }
    };
    if source.is_empty() {
        return true;
    }
    // The copy itself waits in `Drag::CopyPending` until the pointer moves past the drag threshold
    // (see `direct_select::pointer`), so a click creates no duplicate and no history step.
    let owner = crate::direct_select::Owner::current(app);
    let ds = &mut app.ui.direct_selection;
    if ds.target != Some(r) {
        *ds = DirectSelection { target: Some(r), ..Default::default() };
    }
    ds.owner = owner;
    ds.segment = None;
    ds.coalesce = None;
    ds.drag = Some(Drag::CopyPending { target: r, source, start: at, end: at });
    true
}

/// Path Selection's drag by `d` with components selected on the path it edits: moves those
/// components, one History step. `None` with none or all of them selected: the whole path moves
/// instead, which keeps a live rectangle or ellipse live.
pub(crate) fn move_selected(app: &mut PhotocraftApp, d: [f64; 2]) -> Option<Result<(), String>> {
    let (r, _) = moving_selected(app)?;
    let mut params = r.params(app);
    params["anchors"] = json!(app.ui.direct_selection.anchors);
    params["move"] = json!(d);
    Some(run_selected_command(app, "path.moveAnchors", params))
}

/// The path [`move_selected`] moves components of, with some but not all of them selected.
fn moving_selected(app: &PhotocraftApp) -> Option<(PathRef, Path)> {
    let (r, path, heads) = selected(app)?;
    (target(app).map(|(t, _)| t) == Some(r) && heads.len() < path.components().len()).then_some((r, path))
}

/// The path [`move_selected`] leaves after a drag by `d`, for the drag's live preview: the
/// selected components moved with their handles, as `path.moveAnchors` moves them.
pub(crate) fn moved_selected(app: &PhotocraftApp, d: [f64; 2]) -> Option<(PathRef, Path)> {
    let (r, mut path) = moving_selected(app)?;
    photocraft_vector::edit::move_anchors(&mut path, &app.ui.direct_selection.anchors, d).ok()?;
    Some((r, path))
}

/// Do `+` and `-` pick a Path Operation with `tool`? The tools whose options bar has the menu.
fn has_keys(tool: Tool) -> bool {
    matches!(tool, Tool::Pen | Tool::FreeformPen | Tool::CurvaturePen | Tool::PathSelection)
}

/// Consumes this frame's `+` (Combine Shapes) and `-` (Subtract Front Shape) presses while a tool
/// with the Path Operations menu is active, as in Photoshop. `+` is ⇧= on many layouts and the
/// keypad's key on all, so ⇧ is allowed; with these tools ⇧+ / ⇧− step no blend mode.
pub fn handle_keys(app: &mut PhotocraftApp, ctx: &egui::Context) {
    if !has_keys(app.ui.tool) {
        return;
    }
    let ops: Vec<&str> = ctx.input_mut(|i| {
        let mut out = Vec::new();
        i.events.retain(|e| match e {
            Event::Key { key, pressed: true, modifiers, .. } if !modifiers.command && !modifiers.ctrl && !modifiers.alt => {
                let op = match key {
                    Key::Plus => "combine",
                    Key::Equals if modifiers.shift => "combine",
                    Key::Minus => "subtract",
                    _ => return true,
                };
                out.push(op);
                false
            }
            _ => true,
        });
        out
    });
    for op in ops {
        if let Err(e) = set_op(app, op) {
            app.ui.status = e;
            app.ui.status_error = true;
        }
    }
}

#[cfg(test)]
mod tests;
