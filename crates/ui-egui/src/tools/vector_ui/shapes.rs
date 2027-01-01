use super::options::{draws_path, selected_shape, solid_paint};
use super::overlay::path_lines;
use super::{Affine, Color32, PhotocraftApp, Tokens, Tool, ToolOptions, Value, ViewXform, json, paint_param};
use photocraft_doc::LayerContent;

pub fn is_shape_tool(t: Tool) -> bool {
    matches!(t, Tool::Rectangle | Tool::EllipseShape | Tool::Triangle | Tool::Polygon | Tool::Star | Tool::Line | Tool::CustomShape)
}

fn rgb32(c: [f32; 4]) -> Color32 {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgb(b(c[0]), b(c[1]), b(c[2]))
}

pub(super) fn hex(c: [f32; 4]) -> String {
    let c = rgb32(c);
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

pub(super) fn stroke_param(app: &PhotocraftApp) -> Value {
    let o = &app.ui.tool_options;
    if o.stroke_width <= 0.0 {
        return Value::Null;
    }
    let mut p = o.shape_stroke.params();
    p["width"] = json!(o.stroke_width);
    p["color"] = tool_paint_param(app, true);
    p
}

/// The paint the next shape's fill (`stroke` false) or stroke takes: the options bar's gradient,
/// else the foreground / background colour.
fn tool_paint(app: &PhotocraftApp, stroke: bool) -> photocraft_doc::Fill {
    let (gradient, color) = tool_paint_source(app, stroke);
    gradient.clone().unwrap_or_else(|| solid_paint(color))
}

/// [`tool_paint`] as `shape.create` takes it.
fn tool_paint_param(app: &PhotocraftApp, stroke: bool) -> Value {
    let (gradient, color) = tool_paint_source(app, stroke);
    gradient.as_ref().map_or_else(|| json!(color), paint_param)
}

fn tool_paint_source(app: &PhotocraftApp, stroke: bool) -> (&Option<photocraft_doc::Fill>, [f32; 4]) {
    let o = &app.ui.tool_options;
    if stroke { (&o.shape_stroke_gradient, app.session.tools.background) } else { (&o.shape_fill_gradient, app.session.tools.foreground) }
}

/// Geometry of a Shape-tool drag as `shape.create` params, without fill and stroke (None when too
/// small): ⇧ constrains proportions. Custom shapes give their box as a `rect`.
/// Callers pass [`shape_mods`]: a ⇧ that merges into the selected shape layer does not constrain.
pub(super) fn shape_geometry(o: &ToolOptions, tool: Tool, start: [f64; 2], end: [f64; 2], mods: egui::Modifiers) -> Option<Value> {
    Some(if tool == Tool::Line {
        let (mut dx, mut dy) = (end[0] - start[0], end[1] - start[1]);
        if mods.shift {
            // Snap to 45°.
            let a = (dy.atan2(dx) / std::f64::consts::FRAC_PI_4).round() * std::f64::consts::FRAC_PI_4;
            let len = dx.hypot(dy);
            (dx, dy) = (len * a.cos(), len * a.sin());
        }
        if dx.hypot(dy) < 1.0 {
            return None;
        }
        json!({"kind": "line", "from": start, "to": [start[0] + dx, start[1] + dy], "weight": o.line_weight.max(1.0),
            "arrowStart": o.arrow_start, "arrowEnd": o.arrow_end,
            "arrowWidth": o.arrow_width, "arrowLength": o.arrow_length,
            "arrowConcavity": o.arrow_concavity})
    } else {
        let (mut w, mut h) = (end[0] - start[0], end[1] - start[1]);
        if mods.shift {
            let m = w.abs().max(h.abs());
            (w, h) = (m * w.signum(), m * h.signum());
        }
        let (x0, y0) = (start[0], start[1]);
        let rect = [x0.min(x0 + w).round(), y0.min(y0 + h).round(), w.abs().round(), h.abs().round()];
        if rect[2] < 1.0 || rect[3] < 1.0 {
            return None;
        }
        match tool {
            Tool::Rectangle if o.corner_radius > 0.0 => json!({"kind": "roundedRect", "rect": rect, "radii": vec![o.corner_radius; 4]}),
            Tool::Rectangle | Tool::CustomShape => json!({"kind": "rect", "rect": rect}),
            Tool::EllipseShape => json!({"kind": "ellipse", "rect": rect}),
            Tool::Triangle => json!({"kind": "polygon", "rect": rect, "sides": 3}),
            // PhotoCraft's star defaults; the Star Tool's own options are not measured yet (#11377).
            Tool::Star => json!({"kind": "star", "rect": rect, "sides": 5, "starRatio": 0.5}),
            _ => json!({"kind": "polygon", "rect": rect, "sides": o.polygon_sides.max(3)}),
        }
    })
}

/// The box `[x0, y0, x1, y1]` a Shape-tool drag draws (a line's: its ends'), which snaps while
/// Space repositions it (`snap_ui`). None when too small to draw.
pub fn shape_bounds(o: &ToolOptions, tool: Tool, start: [f64; 2], end: [f64; 2], mods: egui::Modifiers) -> Option<[f64; 4]> {
    let g = shape_geometry(o, tool, start, end, mods)?;
    if tool == Tool::Line {
        let a: [f64; 2] = serde_json::from_value(g["from"].clone()).ok()?;
        let b: [f64; 2] = serde_json::from_value(g["to"].clone()).ok()?;
        return Some([a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]);
    }
    let [x, y, w, h]: [f64; 4] = serde_json::from_value(g["rect"].clone()).ok()?;
    Some([x, y, x + w, y + h])
}

/// The active shape layer when a Shape tool holds an explicit Ctrl/⌘ selection on one of its
/// components (the blue anchors of a selected shape): the only state in which Alt subtracts.
/// A freshly drawn shape layer being active is not enough.
pub(crate) fn selected_shape_component(app: &PhotocraftApp) -> Option<photocraft_doc::LayerId> {
    let id = selected_shape(&app.session)?;
    let (target, _, heads) = crate::path_components::selected(app)?;
    (target == crate::direct_select::PathRef::Layer(id.0) && !heads.is_empty()).then_some(id)
}

/// Whether Alt over a Shape tool means Subtract Front Shape rather than the Eyedropper: Shape
/// mode, with a component explicitly selected by Ctrl/⌘ (Path mode never merges, so Alt samples).
pub(crate) fn shape_alt_subtracts(app: &PhotocraftApp) -> bool {
    is_shape_tool(app.ui.tool) && !draws_path(&app.ui.tool_options) && selected_shape_component(app).is_some()
}

/// The selected shape layer a Shape-tool drag with a path-operation modifier adds its outline to,
/// and the operation (Photoshop's: ⇧ Combine Shapes, ⌥ Subtract Front Shape, ⇧⌥ Intersect Shape
/// Areas): Shape mode only. Alt operations require a component explicitly selected with Ctrl/⌘
/// (see [`selected_shape_component`]); ⇧ alone keeps combining into the active shape layer. `None`
/// otherwise (the modifiers keep constraining proportions; Path mode adds to the work path).
fn shape_merge(app: &PhotocraftApp, mods: egui::Modifiers) -> Option<(photocraft_doc::LayerId, &'static str)> {
    if draws_path(&app.ui.tool_options) || !(mods.shift || mods.alt) {
        return None;
    }
    let op = match (mods.shift, mods.alt) {
        (true, true) => "intersect",
        (true, false) => "combine",
        _ => "subtract",
    };
    if mods.alt {
        selected_shape_component(app).map(|id| (id, op))
    } else {
        selected_shape(&app.session).map(|id| (id, op))
    }
}

/// `mods` as a Shape-tool drag's geometry and preview see them: modifiers that merge into the
/// selected shape layer ([`shape_merge`]) are consumed instead of constraining proportions.
pub(crate) fn shape_mods(app: &PhotocraftApp, mods: egui::Modifiers) -> egui::Modifiers {
    if shape_merge(app, mods).is_some() { egui::Modifiers { shift: false, alt: false, ..mods } } else { mods }
}

/// Finish a Shape-tool drag: a modifier over a selected shape layer adds the outline to that shape
/// layer as its own component with Photoshop's operation (⇧ Combine, ⌥ Subtract over a Ctrl/⌘
/// selected component, ⇧⌥ Intersect); otherwise ⇧ constrains proportions. Alt is the Eyedropper
/// unless a component is explicitly selected ([`shape_alt_subtracts`]).
pub fn finish_shape(app: &mut PhotocraftApp, tool: Tool, start: [f64; 2], end: [f64; 2], mods: egui::Modifiers) {
    let merge = shape_merge(app, mods);
    let mods = shape_mods(app, mods);
    if draws_path(&app.ui.tool_options) {
        // Path mode: the outline joins the work path (one more subpath), and no layer is made.
        let Some(outline) = shape_outline(app, tool, start, end, mods) else { return };
        // Appended here rather than with `path.set`'s `op`, which would turn a custom shape's
        // subtracted subpaths (holes) into combined ones; the shape goes in as one component.
        // A new work path takes the outline's fill rule.
        let mut path = app
            .session
            .active()
            .and_then(|st| st.doc.work_path.clone())
            .unwrap_or_else(|| photocraft_doc::vector::Path { fill_rule: outline.fill_rule, ..Default::default() });
        let outline = as_one_component(&outline, path.fill_rule).unwrap_or(outline);
        path.subpaths.extend(outline.subpaths);
        let r = app.run("path.set", json!({"name": "work", "path": photocraft_engine::vector_cmds::path_json(&path)}));
        match r {
            Ok(_) => app.ui.selected_path = Some("work".into()),
            Err(e) => {
                app.ui.status = e;
                app.ui.status_error = true;
            }
        }
        return;
    }
    if let Some((id, op)) = merge {
        // The selected shape layer keeps its existing components' paint; the new outline is
        // appended as its own independently painted component with the chosen path operation, so
        // every subpath stays vector, independent and editable.
        let selection = app.ui.direct_selection.clone();
        let r = if tool == Tool::CustomShape {
            match shape_outline(app, tool, start, end, mods) {
                Some(outline) => {
                    let rule = app
                        .session
                        .active()
                        .and_then(|st| st.doc.layer(id))
                        .and_then(|l| match &l.content {
                            LayerContent::Shape(sh) => Some(sh.path.fill_rule),
                            _ => None,
                        })
                        .unwrap_or_default();
                    let outline = as_one_component(&outline, rule).unwrap_or(outline);
                    app.run(
                        "shape.create",
                        json!({
                            "kind": "path",
                            "path": photocraft_engine::vector_cmds::path_json(&outline),
                            "addTo": id.0,
                            "op": op,
                            "fill": fill_param(app),
                            "stroke": stroke_param(app),
                        }),
                    )
                }
                None => return,
            }
        } else {
            match shape_geometry(&app.ui.tool_options, tool, start, end, mods) {
                Some(mut p) => {
                    p["addTo"] = json!(id.0);
                    p["op"] = json!(op);
                    p["fill"] = fill_param(app);
                    p["stroke"] = stroke_param(app);
                    app.run("shape.create", p)
                }
                None => return,
            }
        };
        match r {
            // Keep the Ctrl/⌘ component selection usable for the next Alt subtract; the added
            // component appends after the selected ones, so their anchors stay valid.
            Ok(_) => crate::direct_select::keep_after_command(app, selection),
            Err(e) => {
                app.ui.status = e;
                app.ui.status_error = true;
            }
        }
        return;
    }
    let Some(mut p) = shape_geometry(&app.ui.tool_options, tool, start, end, mods) else { return };
    if tool == Tool::CustomShape {
        // ⇧ keeps the shape's proportions (the rect is already squared).
        if let Ok(rect) = serde_json::from_value(p["rect"].take()) {
            let (fill, stroke) = (fill_param(app), stroke_param(app));
            crate::preset_panels::finish_custom_shape(app, rect, mods.shift, fill, stroke);
        }
        return;
    }
    if let Err(e) = create_shape(app, p) {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}

pub(super) fn fill_param(app: &PhotocraftApp) -> Value {
    if app.ui.tool_options.shape_fill { tool_paint_param(app, false) } else { Value::Null }
}

/// Create a shape layer from `shape.create` geometry with the options bar's fill and stroke: the
/// end of a drag, and the Create Rectangle / Ellipse / … dialogs (`shape_dialog`).
pub fn create_shape(app: &mut PhotocraftApp, mut geometry: Value) -> Result<Value, String> {
    geometry["fill"] = fill_param(app);
    geometry["stroke"] = stroke_param(app);
    app.run("shape.create", geometry)
}

/// A custom shape as one shape component, the way Photoshop adds it to a path: the subpaths
/// after the first join it, holes wound against it so that `rule` cuts them, so its holes cut
/// the shape only and not the work path under it. `None` for a single subpath, and when joined
/// it would cover a different area (an intersect or exclude subpath, or a cut reaching past
/// the shape, like the Crescent Moon's).
fn as_one_component(outline: &photocraft_doc::vector::Path, rule: photocraft_doc::vector::FillRule) -> Option<photocraft_doc::vector::Path> {
    use photocraft_doc::vector::{Path, PathOp, Subpath};
    // Clockwise on screen (y down) or not, from the flattened outline's signed area.
    let clockwise = |s: &Subpath| {
        let pts = photocraft_vector::flatten_subpath(s, 0.25).pts;
        let twice_area: f64 = pts.iter().zip(pts.iter().cycle().skip(1)).map(|(p, q)| p.0 * q.1 - q.0 * p.1).sum();
        twice_area > 0.0
    };
    let (first, rest) = outline.subpaths.split_first()?;
    if rest.is_empty() {
        return None;
    }
    let outer = clockwise(first);
    let mut joined = Path { fill_rule: rule, ..outline.clone() };
    for s in &mut joined.subpaths[1..] {
        let want = match s.op {
            PathOp::Join => continue,
            PathOp::Combine => outer,
            PathOp::Subtract => !outer,
            PathOp::Intersect | PathOp::Exclude => return None,
        };
        if clockwise(s) != want {
            s.knots.reverse();
            for k in &mut s.knots {
                std::mem::swap(&mut k.in_ctrl, &mut k.out_ctrl);
            }
        }
        s.op = PathOp::Join;
    }
    // Compare the two areas at a small fixed size.
    const SIDE: f64 = 128.0;
    let rect = photocraft_geom::Rect::from_xywh(0, 0, SIDE as u32, SIDE as u32);
    let cover = |p: &Path| photocraft_vector::path_coverage(&photocraft_engine::presets::shapes::fit(p, [0.0, 0.0, SIDE, SIDE], true), rect);
    let same = cover(outline).iter().zip(cover(&joined)).all(|(a, b)| (a - b).abs() <= 0.5);
    same.then_some(joined)
}

/// The outline a Shape-tool drag draws, as a path (a custom shape fitted to the drag's box).
fn shape_outline(app: &PhotocraftApp, tool: Tool, start: [f64; 2], end: [f64; 2], mods: egui::Modifiers) -> Option<photocraft_doc::vector::Path> {
    let geometry = shape_geometry(&app.ui.tool_options, tool, start, end, mods)?;
    if tool == Tool::CustomShape {
        let rect = geometry.get("rect").and_then(|r| serde_json::from_value::<[f64; 4]>(r.clone()).ok())?;
        let groups = photocraft_engine::presets::shapes::all_groups(&app.session);
        let shape = groups.iter().flat_map(|g| &g.items).find(|s| s.name == app.ui.presets_ui.shape())?;
        Some(photocraft_engine::presets::shapes::fit(&shape.path, rect, mods.shift))
    } else {
        photocraft_engine::vector_cmds::shape_path(&geometry).ok()
    }
}

/// The preview and command both use the full float tool colours, including transparent paint.
/// In Path mode only the outline shows, as the drag draws no layer. A ⇧-merge into a selected
/// shape layer previews its new component in the tool's current fill and stroke, as committed.
pub(super) fn shape_preview(app: &PhotocraftApp, tool: Tool, start: [f64; 2], end: [f64; 2], mods: egui::Modifiers) -> Option<photocraft_doc::ShapeLayer> {
    let o = &app.ui.tool_options;
    let mods = shape_mods(app, mods);
    let path = shape_outline(app, tool, start, end, mods)?;
    let paint = !draws_path(o);
    let (fill, stroke) = (
        (paint && o.shape_fill).then(|| tool_paint(app, false)),
        (paint && o.stroke_width > 0.0).then(|| o.shape_stroke.stroke(o.stroke_width, tool_paint(app, true))),
    );
    Some(photocraft_doc::ShapeLayer { path, fill, stroke, ..Default::default() })
}

/// Shape-tool drag preview using the same path and vector stroke geometry as the commit.
pub fn draw_shape_preview(app: &PhotocraftApp, painter: &egui::Painter, xf: &ViewXform, tool: Tool, start: [f64; 2], end: [f64; 2], mods: egui::Modifiers) {
    let Some(mut shape) = shape_preview(app, tool, start, end, mods) else { return };
    let path = shape.path.clone();
    let origin = xf.to_screen(0.0, 0.0);
    let x = xf.to_screen(1.0, 0.0) - origin;
    let y = xf.to_screen(0.0, 1.0) - origin;
    let transform = Affine { m: [x.x as f64, x.y as f64, y.x as f64, y.y as f64, origin.x as f64, origin.y as f64] };
    shape.path = shape.path.transform(&transform);
    if let Some(stroke) = &mut shape.stroke {
        stroke.width *= xf.zoom;
    }
    // This lightweight screen overlay retains the existing display-colour behaviour; document
    // rendering still goes through its format/profile path when the shape is committed.
    crate::shape_stroke_ui::paint_shape_preview(painter, &shape);
    let accent = Tokens::get(painter.ctx()).accent;
    for (pts, _) in path_lines(&path, &|q| xf.to_screen(q[0] as f32, q[1] as f32)) {
        // The accent path over a dark halo: visible on any pixels (#172).
        painter.extend(crate::tool_feedback::contrast_path(pts, true, accent));
    }
}
