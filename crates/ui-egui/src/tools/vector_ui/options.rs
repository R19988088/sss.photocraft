use super::path_ops::active_path_name;
use super::pen::path_operations_menu;
use super::shapes::is_shape_tool;
use super::{ArrowDefaultLink, arrow_default_link_id, copy_arrow_to_tool_defaults};
use super::{GradientChoices, LayerContent, PaintChange, PhotocraftApp, Tokens, Tool, Value, json, paint_param, swatch};

// ---------------------------------------------------------------------------------------------
// Options bars

/// Options bar for vector tools; false for other tools.
pub fn options_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui, tool: Tool) -> bool {
    if !(is_shape_tool(tool)
        || matches!(
            tool,
            Tool::Pen | Tool::FreeformPen | Tool::CurvaturePen | Tool::AddAnchorPoint | Tool::DeleteAnchorPoint | Tool::PathSelection | Tool::DirectSelection
        ))
    {
        return false;
    }
    let t = Tokens::get(ui.ctx());
    let lbl = |ui: &mut egui::Ui, s: &str| {
        let label = ui.label(egui::RichText::new(s).color(t.text_dim).size(12.0));
        // The caption scrubs and names the control drawn right after it.
        crate::widgets::scrub_option_label(ui, &label);
    };
    let target = selected_shape(&app.session);
    if tool == Tool::PathSelection && !crate::direct_select::active_paths(app).is_empty() {
        path_operations_menu(app, ui);
        crate::widgets::vline(ui, 22.0);
    }
    let o = &mut app.ui.tool_options;
    if tool == Tool::PathSelection && target.is_none() {
        lbl(ui, if app.ui.vector_mask_target { "Drag to move the targeted vector mask" } else { tl!("Drag to move the selected path") });
        return true;
    }
    if tool == Tool::DirectSelection && target.is_none() {
        let (shift, alt) = (crate::shortcuts::pretty("Shift"), crate::shortcuts::pretty("Alt"));
        lbl(
            ui,
            &crate::i18n::fmt(
                tl!("Click: select anchor · Drag: move anchor, handle or segment · {shift}-click: add · {alt}-click: whole subpath"),
                &[("shift", &shift), ("alt", &alt)],
            ),
        );
        return true;
    }
    if matches!(tool, Tool::AddAnchorPoint | Tool::DeleteAnchorPoint) {
        let hint = if tool == Tool::AddAnchorPoint {
            tl!("Click a segment to add an anchor point · {alt}-click an anchor to delete it")
        } else {
            tl!("Click an anchor point to delete it · {alt}-click a segment to add one")
        };
        lbl(ui, &crate::i18n::fmt(hint, &[("alt", &crate::shortcuts::pretty("Alt"))]));
        return true;
    }
    if matches!(tool, Tool::Pen | Tool::FreeformPen | Tool::CurvaturePen) {
        let opts = [("path".to_string(), tl!("Path")), ("shape".to_string(), tl!("Shape"))];
        crate::widgets::dropdown(ui, "pen-mode", tl!("Mode"), &mut o.vector_mode, &opts, 80.0);
        crate::widgets::vline(ui, 22.0);
        if o.vector_mode == "shape" {
            crate::widgets::value_field(ui, &mut o.stroke_width, 0.0..=288.0, "px", 58.0).accessible_name(tl!("Stroke:"));
            if let Some(change) =
                crate::shape_stroke_ui::button(ui, "pen-stroke", &o.shape_stroke, &mut app.ui.stroke_editor, false, true, None, o.stroke_width > 0.0)
            {
                o.shape_stroke = change.options;
                o.stroke_width = enabled_stroke_width(o.stroke_width);
            }
        }
        crate::widgets::vline(ui, 22.0);
        path_operations_menu(app, ui);
        let o = &mut app.ui.tool_options;
        if tool == Tool::Pen {
            crate::widgets::vline(ui, 22.0);
            crate::widgets::checkbox(ui, &mut o.pen_auto_add_delete, tl!("Auto Add/Delete"));
        }
        crate::widgets::vline(ui, 22.0);
        crate::widgets::checkbox(ui, &mut o.cross_layer_select, tl!("Select Across Layers"));
        let enter = crate::shortcuts::pretty("Enter");
        match tool {
            Tool::FreeformPen => {
                crate::widgets::vline(ui, 22.0);
                lbl(ui, tl!("Curve Fit:"));
                crate::widgets::value_field(ui, &mut o.curve_fit, 0.5..=10.0, "px", 58.0);
                let alt = crate::shortcuts::pretty("Alt");
                lbl(ui, &crate::i18n::fmt(tl!("Drag: draw freehand · {alt}-click: straight segment · Release on the start point: close"), &[("alt", &alt)]));
            }
            Tool::CurvaturePen => lbl(
                ui,
                &crate::i18n::fmt(
                    tl!("Click: smooth point · Double-click: corner · Drag a point: move · Click first point: close · {key} finish"),
                    &[("key", &enter)],
                ),
            ),
            _ => lbl(
                ui,
                &crate::i18n::fmt(
                    tl!("Click: corner · Drag: smooth · {alt}-drag: break handle · Click or drag first point: close · {key} finish · Esc cancel"),
                    &[("alt", &crate::shortcuts::pretty("Alt")), ("key", &enter)],
                ),
            ),
        }
        // Path mode: Make Selection from the path being drawn or the active path, as Photoshop's
        // options bar's "Make: Selection…" does (#5703).
        if app.ui.tool_options.vector_mode == "path" {
            crate::widgets::vline(ui, 22.0);
            let has_path = active_path_name(app).is_some() || app.ui.pen.as_ref().is_some_and(|p| p.knots.len() >= 2);
            if ui.add_enabled(has_path, egui::Button::new(tl!("Make Selection"))).clicked()
                && let Err(e) = crate::canvas_tool_menu::make_selection(app)
            {
                app.ui.status = e;
                app.ui.status_error = true;
            }
            // Make: Shape turns the path into a shape layer with the shape fill and stroke (#10934).
            let has_shape_path = super::path_ops::shape_source_path(app).is_some() || app.ui.pen.as_ref().is_some_and(|p| p.knots.len() >= 2);
            if ui.add_enabled(has_shape_path, egui::Button::new(tl!("Make Shape"))).clicked()
                && let Err(e) = super::make_shape(app)
            {
                app.ui.status = e;
                app.ui.status_error = true;
            }
        }
        return true;
    }
    if is_shape_tool(tool) {
        // Shape draws a shape layer, Path adds the outline to the work path (#9453).
        let opts = [("shape".to_string(), tl!("Shape")), ("path".to_string(), tl!("Path"))];
        crate::widgets::dropdown(ui, "shape-mode", tl!("Mode"), &mut app.ui.tool_options.shape_mode, &opts, 80.0);
    } else {
        // Path Selection and Direct Selection edit the selected shape layer: the Shape tools'
        // Path mode isn't theirs to show or change.
        let mut mode = "shape".to_string();
        crate::widgets::dropdown(ui, "shape-mode", tl!("Mode"), &mut mode, &[("shape".to_string(), tl!("Shape"))], 80.0);
    }
    crate::widgets::vline(ui, 22.0);
    // The Shape tools' Path mode hides Fill and Stroke (an outline has no paint); the tool's
    // geometry, the Line's arrowheads included, stays.
    let paint = !(is_shape_tool(tool) && draws_path(&app.ui.tool_options));
    crate::shape_options::options_bar(app, ui, tool, paint);
    if is_shape_tool(tool) {
        crate::widgets::vline(ui, 22.0);
        crate::widgets::checkbox(ui, &mut app.ui.tool_options.cross_layer_select, tl!("Select Across Layers"));
    }
    // Photoshop-style arrowhead settings at the right of Line options.
    if tool == Tool::Line {
        crate::widgets::vline(ui, 22.0);
        ui.menu_image_button(crate::icons::image("settings", 18.0, t.icon), |ui| {
            let o = &mut app.ui.tool_options;
            ui.set_min_width(170.0);
            ui.label(tl!("Arrowheads"));
            ui.separator();
            ui.horizontal(|ui| {
                ui.checkbox(&mut o.arrow_start, tl!("Start"));
                ui.checkbox(&mut o.arrow_end, tl!("End"));
            });
            ui.horizontal(|ui| {
                ui.label(tl!("Width"));
                ui.add(egui::DragValue::new(&mut o.arrow_width).range(1.0..=4096.0).suffix(" px"));
            });
            ui.horizontal(|ui| {
                ui.label(tl!("Length"));
                ui.add(egui::DragValue::new(&mut o.arrow_length).range(1.0..=4096.0).suffix(" px"));
            });
            ui.horizontal(|ui| {
                ui.label(tl!("Concavity"));
                ui.add(egui::DragValue::new(&mut o.arrow_concavity).range(0.0..=100.0).suffix(" %"));
            });
        })
        .response
        .on_hover_text(tl!("Arrowhead options"));
    }
    true
}

/// Whether the Shape tools are in Path mode: a drag adds its outline to the work path.
pub(crate) fn draws_path(o: &crate::state::ToolOptions) -> bool {
    o.shape_mode == "path"
}

/// Whether the active layer supplies the selected-shape options.
pub(super) fn selected_shape(session: &photocraft_engine::Session) -> Option<photocraft_doc::LayerId> {
    let st = session.active()?;
    let layer = st.active_layer?;
    matches!(st.doc.layer(layer)?.content, LayerContent::Shape(_)).then_some(layer)
}

/// The live shape the Properties panel and Shape tool bar edit: the layer's own live shape, or
/// for a compound shape (e.g. shapes added with the Shape tool) the live parameters of its single
/// component selected with Path Selection or a Shape tool's ⌘/Ctrl-click.
pub(crate) fn selected_live(
    app: &PhotocraftApp,
    id: photocraft_doc::LayerId,
    sh: &photocraft_doc::ShapeLayer,
) -> Option<(Option<usize>, photocraft_doc::vector::LiveShape)> {
    if let Some(live) = &sh.live {
        return Some((None, live.clone()));
    }
    let (r, _, heads) = crate::path_components::selected(app)?;
    if r != crate::direct_select::PathRef::Layer(id.0) {
        return None;
    }
    let [idx] = heads.as_slice() else { return None };
    sh.live_at(*idx).map(|live| (Some(*idx), live.clone()))
}

/// The single subpath selected with Path Selection / Direct Selection on shape layer `id`, when
/// the layer has no single-layer live shape (`sh.live`): the paint target of a compound shape's
/// component. Empty or multiple selection targets the layer as a whole.
pub(crate) fn selected_component_subpath(
    app: &PhotocraftApp,
    id: photocraft_doc::LayerId,
    sh: &photocraft_doc::ShapeLayer,
) -> Option<usize> {
    if sh.live.is_some() {
        return None;
    }
    let (r, _, heads) = crate::path_components::selected(app)?;
    if r != crate::direct_select::PathRef::Layer(id.0) {
        return None;
    }
    let [idx] = heads.as_slice() else { return None };
    sh.component_index_of_subpath(*idx).map(|_| *idx)
}

// ---------------------------------------------------------------------------------------------
// Properties (shape layers)

pub(super) fn solid_paint(c: [f32; 4]) -> photocraft_doc::Fill {
    photocraft_doc::Fill::Solid(photocraft_doc::Color::rgba(c[0], c[1], c[2], c[3]))
}

pub(crate) fn enabled_stroke_width(width: f32) -> f32 {
    if width.is_finite() && width > 0.0 { width } else { 3.0 }
}

/// One corner of the live rectangle, preserving the other three radii.
/// The engine takes the full [top-left, top-right, bottom-right, bottom-left] array.
#[cfg(test)]
pub(super) fn corner_radii_patch(radii: [f64; 4], corner: usize, radius: f32) -> Value {
    let mut next = radii;
    if let Some(r) = next.get_mut(corner) {
        *r = f64::from(radius.max(0.0));
    }
    json!({"radii": next})
}

/// Follow the existing brush/mask continuous-edit convention: one history state per press or
/// keyboard edit, with every value tick of a held-pointer gesture sharing its key.
pub(crate) fn paint_gesture(ui: &egui::Ui, key: egui::Id) -> u64 {
    let pass = ui.ctx().cumulative_pass_nr();
    let pressed = ui.input(|i| i.pointer.any_pressed());
    ui.data_mut(|d| {
        let gesture = d.get_temp_mut_or_default::<(u64, u64)>(key);
        if pressed && gesture.1 != pass {
            gesture.0 = gesture.0.wrapping_add(1);
            gesture.1 = pass;
        }
        gesture.0
    })
}

/// Properties panel for a shape layer: Appearance (fill, stroke) and live shape geometry.
pub fn shape_properties(app: &mut PhotocraftApp, ui: &mut egui::Ui, id: photocraft_doc::LayerId) {
    if app.session.active().is_some_and(|st| {
        let locks = st.doc.effective_locks(id);
        locks.all || locks.pixels
    }) {
        ui.disable();
    }
    let Some(sh) = app.session.active().and_then(|s| s.doc.layer(id)).and_then(|l| match &l.content {
        LayerContent::Shape(sh) => Some(sh.clone()),
        _ => None,
    }) else {
        return;
    };
    let t = Tokens::get(ui.ctx());
    let live_target = selected_live(app, id, &sh);
    let component_target = live_target.as_ref().and_then(|(component, _)| *component).or_else(|| selected_component_subpath(app, id, &sh));
    let component_style = component_target.and_then(|idx| sh.component_index_of_subpath(idx)).and_then(|ci| sh.component_style_at(ci));
    let fill = component_style.map_or(sh.fill.as_ref(), |style| style.fill.as_ref());
    let stroke = component_style.map_or(sh.stroke.as_ref(), |style| style.stroke.as_ref());
    let mut edit: Option<Value> = None;
    // A swatch picked in a Fill/Stroke popover joins the Recently Used Colors once the edit took it.
    let mut recent: Option<[f32; 3]> = None;
    let doc_id = app.session.active().map(|st| st.doc.id);
    let key = |k: &str| format!("shape-{doc_id:?}-{}-{k}", id.0);
    let gesture_key = ui.scope_id().with(key("paint-gesture"));
    let gesture = paint_gesture(ui, gesture_key);
    let component_key = component_target.map_or(usize::MAX, |c| c);
    let coalesce = |field: &str| format!("{}:{}:{component_key}:{gesture}", key(field), gesture_key.value());
    // The shared collapsible section headers (#155).
    // Prefs "Appearance" is theme chrome (Giao diện); shape fill/stroke is Diện mạo.
    if crate::props_layout::section(ui, "appearance", crate::i18n::tr_ctx(crate::i18n::current(), "shape", "Appearance")) {
        let (fg, bg) = (app.session.tools.foreground, app.session.tools.background);
        let lib = crate::paint_picker::library(&app.session, ui.ctx());
        let mut picks: Vec<(bool, PaintChange)> = Vec::new();
        let style_options = stroke.map(crate::shape_stroke_ui::StrokeOptions::from).unwrap_or_default();
        let stroke_enabled = stroke.is_some_and(|stroke| stroke.width > 0.0);
        let closed = sh.path.subpaths.iter().all(|s| s.closed);
        let corners = !matches!(sh.live, Some(photocraft_doc::LiveShape::Ellipse { .. }));
        let style_target = app.session.active().map(|st| (st.doc.id, id));
        // One row, flush with both panel sides, in Photoshop's proportions: fill swatch, stroke
        // swatch, stroke width, compact line-style dropdown.
        let avail = ui.available_width();
        let gap = 4.0;
        let style_w = (avail * 0.30).clamp(64.0, 110.0);
        let width_w = (avail - 60.0 - 4.0 * gap - style_w).max(48.0);
        let mut gradients = GradientChoices {
            presets: &app.session.presets.gradients,
            current: &app.session.presets.gradient,
            recent: &mut app.ui.recent_gradients,
            fg,
            bg,
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            // The swatches are unlabelled as in Photoshop's Live Shape Properties; a zero-width
            // labelled slot keeps the accessible name the colour picker's tests and screen
            // readers look for.
            let (_, fill_label) = ui.allocate_exact_size(egui::vec2(0.0, crate::widgets::VALUE_FIELD_H), egui::Sense::hover());
            fill_label.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, tl!("Fill")));
            if let Some(change) = swatch(ui, &lib, fill, fg, tl!("Set shape fill type"), &mut gradients) {
                let fill = match &change {
                    PaintChange::None => Some(Value::Null),
                    PaintChange::Color(color) => Some(json!(color)),
                    PaintChange::Gradient(g) => Some(paint_param(g)),
                    PaintChange::OpenPicker => None,
                };
                if let Some(fill) = fill {
                    edit = Some(json!({"fill": fill, "coalesce": coalesce("fill")}));
                }
                picks.push((false, change));
            }
            if let Some(change) = swatch(ui, &lib, stroke.map(|s| &s.paint), fg, tl!("Set shape stroke type"), &mut gradients) {
                let width = enabled_stroke_width(stroke.map_or(0.0, |s| s.width));
                let stroke = match &change {
                    PaintChange::None => Some(Value::Null),
                    PaintChange::Color(color) => Some(json!({"color": color, "width": width})),
                    PaintChange::Gradient(g) => Some(json!({"color": paint_param(g), "width": width})),
                    PaintChange::OpenPicker => None,
                };
                if let Some(stroke) = stroke {
                    edit = Some(json!({"stroke": stroke, "coalesce": coalesce("stroke")}));
                }
                picks.push((true, change));
            }
            let mut w = stroke.map_or(0.0, |s| s.width);
            if crate::widgets::value_field_integer(ui, &mut w, 0.0..=288.0, "px", width_w).accessible_name(tl!("Stroke:")).changed() && (stroke.is_some() || w > 0.0) {
                edit = Some(json!({"stroke": {"width": w}, "coalesce": coalesce("stroke-w")}));
            }
            if let Some(change) = crate::shape_stroke_ui::compact_button(
                ui,
                &key("style"),
                &style_options,
                &mut app.ui.stroke_editor,
                closed,
                corners,
                style_target,
                stroke_enabled,
                style_w,
            ) {
                let mut stroke = change.options.params();
                if !stroke_enabled {
                    stroke["width"] = json!(3.0);
                }
                edit = Some(json!({"stroke": stroke, "coalesce": change.coalesce}));
            }
        });
        // The three icon dropdowns of Photoshop's next row: stroke alignment, caps, corners.
        // Always clickable, even with stroke width 0: the geometry is stored on a zero-width
        // stroke (never a click-through to the canvas) and shows once a width is set.
        let mut style = style_options;
        if crate::shape_stroke_ui::geometry_row(ui, &mut style) {
            let mut stroke_params = style.params();
            if stroke.is_none() {
                stroke_params["width"] = json!(0.0);
            }
            edit = Some(json!({"stroke": stroke_params, "coalesce": coalesce("stroke-geometry")}));
        }
        for (is_stroke, change) in picks {
            match change {
                PaintChange::OpenPicker => {
                    let which = if is_stroke { crate::shape_fill_ui::Paint::Stroke } else { crate::shape_fill_ui::Paint::Fill };
                    crate::shape_fill_ui::open_paint(app, which, Some(id), false, fg);
                }
                PaintChange::Color(c) => recent = Some([c[0], c[1], c[2]]),
                PaintChange::None | PaintChange::Gradient(_) => {}
            }
        }
    }
    if let Some((_, live)) = &live_target
        // An ellipse has nothing of its own to set once width and height move to Transform only.
        && !matches!(live, photocraft_doc::vector::LiveShape::Ellipse { .. })
        && crate::props_layout::section(ui, "liveShape", tl!("Shape"))
    {
        let num = |ui: &mut egui::Ui, label: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>, unit: &str| -> bool {
            ui.label(egui::RichText::new(tl!(&label)).color(t.text_dim).size(12.0));
            crate::widgets::value_field_integer(ui, v, range, unit, 64.0).accessible_name(tl!(&label)).changed()
        };
        // Width and height are already in the Transform section above; the shape section only
        // carries what is its own (corners, sides, arrow geometry).
        ui.vertical(|ui| match live {
            photocraft_doc::vector::LiveShape::Rect { radii, .. } => {
                let link_key = key("corners-link");
                if let Some((next, field)) = super::shape_corners::rect_corners(ui, &link_key, *radii, &coalesce) {
                    let mut patch = json!({"radii": next});
                    patch["coalesce"] = json!(field);
                    edit = Some(patch);
                }
            }
            photocraft_doc::vector::LiveShape::Polygon { sides, star_ratio, corner_radius, .. } => {
                // One radius rounds every vertex of a triangle, polygon or star, as in Photoshop.
                ui.horizontal(|ui| {
                    let mut r = *corner_radius as f32;
                    if num(ui, tl!("Corner radius"), &mut r, 0.0..=100000.0, "px") {
                        edit = Some(json!({"cornerRadius": r, "coalesce": key("corner-radius")}));
                    }
                });
                ui.horizontal(|ui| {
                    let mut n = *sides as f32;
                    if num(ui, tl!("Sides"), &mut n, 3.0..=100.0, "") {
                        edit = Some(json!({"sides": n.round() as u32, "coalesce": key("sides")}));
                    }
                    let mut sr = (*star_ratio * 100.0) as f32;
                    if num(ui, tl!("Star ratio"), &mut sr, 1.0..=100.0, "%") {
                        edit = Some(json!({"starRatio": sr as f64 / 100.0, "coalesce": key("star")}));
                    }
                })
                .inner
            }
            photocraft_doc::vector::LiveShape::ArrowLine { weight, start, end, width, length, concavity, .. } => {
                // This is a selected, saved Arrow; unlike the tool's defaults, edits update its geometry.
                ui.horizontal(|ui| {
                    let mut value = *start;
                    if ui.checkbox(&mut value, tl!("Start")).changed() {
                        edit = Some(json!({"arrowStart": value, "coalesce": key("arrow-start")}));
                    }
                    let mut value = *end;
                    if ui.checkbox(&mut value, tl!("End")).changed() {
                        edit = Some(json!({"arrowEnd": value, "coalesce": key("arrow-end")}));
                    }
                });
                ui.horizontal(|ui| {
                    let mut v = *width as f32;
                    if num(ui, "Width", &mut v, 1.0..=4096.0, "px") {
                        edit = Some(json!({"arrowWidth": v, "coalesce": key("arrow-width")}));
                    }
                });
                ui.horizontal(|ui| {
                    let mut v = *length as f32;
                    if num(ui, "Length", &mut v, 1.0..=4096.0, "px") {
                        edit = Some(json!({"arrowLength": v, "coalesce": key("arrow-length")}));
                    }
                });
                ui.horizontal(|ui| {
                    let mut v = *weight as f32;
                    if num(ui, "Weight", &mut v, 1.0..=10000.0, "px") {
                        edit = Some(json!({"weight": v, "coalesce": key("arrow-weight")}));
                    }
                });
                ui.horizontal(|ui| {
                    let mut v = *concavity as f32;
                    if num(ui, "Concavity", &mut v, 0.0..=100.0, "%") {
                        edit = Some(json!({"arrowConcavity": v, "coalesce": key("arrow-concavity")}));
                    }
                });

                // Explicitly adopt this arrow's values as defaults for new arrows.
                let target = app.session.active().map(|st| (st.doc.id.0, id.0));
                let mut linked = ui.ctx().data(|data| {
                    let state = data.get_temp::<ArrowDefaultLink>(arrow_default_link_id()).unwrap_or_default();
                    state.target == target && state.enabled
                });

                if ui.checkbox(&mut linked, tl!("Set as default")).on_hover_text(tl!("Use these settings for new arrows")).changed() {
                    ui.ctx().data_mut(|data| {
                        data.insert_temp(arrow_default_link_id(), ArrowDefaultLink { target, enabled: linked });
                    });
                    if linked {
                        copy_arrow_to_tool_defaults(app, id);
                    }
                }
            }
            photocraft_doc::vector::LiveShape::Line { weight, .. } => {
                ui.horizontal(|ui| {
                    let mut w = *weight as f32;
                    if num(ui, tl!("Weight"), &mut w, 1.0..=10000.0, "px") {
                        edit = Some(json!({"weight": w, "coalesce": key("weight")}));
                    }
                })
                .inner
            }
            _ => {}
        });
    }
    shape_operation_buttons(app, ui, id, &sh);
    if let Some(mut p) = edit {
        p["layer"] = json!(id.0);
        if let Some(component) = component_target {
            p["component"] = json!(component);
        }

        let selection = app.ui.direct_selection.clone();
        match app.run("shape.edit", p) {
            Ok(_) => {
                crate::path_components::rebind_shape_selection(app, selection);
                // Remember recently used colors after a successful edit.
                if let Some(rgb) = recent {
                    crate::paint_picker::remember(app, rgb);
                }

                // Only a successful Properties edit updates new-arrow defaults,
                // and only while the user explicitly enables the checkbox.
                let target = app.session.active().map(|st| (st.doc.id.0, id.0));
                let linked = ui.ctx().data(|data| {
                    let state = data.get_temp::<ArrowDefaultLink>(arrow_default_link_id()).unwrap_or_default();
                    state.enabled && state.target == target
                });

                if linked {
                    copy_arrow_to_tool_defaults(app, id);
                }
            }
            Err(e) => {
                app.ui.status = e;
                app.ui.status_error = true;
            }
        }
        if !ui.input(|i| i.pointer.any_down()) {
            ui.data_mut(|d| {
                let gesture = d.get_temp_mut_or_default::<(u64, u64)>(gesture_key);
                gesture.0 = gesture.0.wrapping_add(1);
            });
        }
    }
}

/// Photoshop's four shape path operations in the Properties panel, in its order. Combining is the
/// base component's operation; Subtract, Intersect and Exclude apply to the other components.
const SHAPE_OPS: [(&str, &str, &str); 4] = [
    ("combine", "Combine Shapes", "path-op-combine"),
    ("subtract", "Subtract Front Shape", "path-op-subtract"),
    ("intersect", "Intersect Shape Areas", "path-op-intersect"),
    ("exclude", "Exclude Overlapping Shapes", "path-op-exclude"),
];

fn shape_op_name(op: photocraft_doc::vector::PathOp) -> &'static str {
    use photocraft_doc::vector::PathOp;
    match op {
        PathOp::Combine | PathOp::Join => "combine",
        PathOp::Subtract => "subtract",
        PathOp::Intersect => "intersect",
        PathOp::Exclude => "exclude",
    }
}

/// The four path-operation buttons under a shape's Properties, as in Photoshop: the selected
/// component's operation is highlighted (with no component selected the frontmost one is the
/// target), and picking another turns the selected components with `path.setOperation`, one
/// History step, keeping the component selection and live shape parameters.
fn shape_operation_buttons(app: &mut PhotocraftApp, ui: &mut egui::Ui, id: photocraft_doc::LayerId, sh: &photocraft_doc::ShapeLayer) {
    let target = crate::direct_select::PathRef::Layer(id.0);
    let heads: Vec<usize> = match crate::path_components::selected(app) {
        Some((r, _, heads)) if r == target => heads,
        _ => sh.path.components().last().map(|c| vec![c.start]).unwrap_or_default(),
    };
    if heads.is_empty() {
        return;
    }
    let mut ops = heads.iter().filter(|h| **h < sh.path.subpaths.len()).map(|h| shape_op_name(sh.path.effective_op(*h)));
    let current = ops.next().filter(|op| ops.all(|other| other == *op));
    let mut picked: Option<&'static str> = None;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (op, label, glyph) in SHAPE_OPS {
            if crate::icons::button_with_icon_size(ui, glyph, 28.0, 18.0, current == Some(op), tl!(label)).clicked() {
                picked = Some(op);
            }
        }
    });
    if let Some(op) = picked {
        apply_shape_operation(app, id, &heads, op);
    }
}

fn apply_shape_operation(app: &mut PhotocraftApp, id: photocraft_doc::LayerId, heads: &[usize], op: &str) {
    app.ui.tool_options.pen_path_op = op.into();
    // The first component is the combined base of the others, never a subtraction or cutout.
    let targets: Vec<usize> = heads.iter().copied().filter(|h| *h != 0).collect();
    if targets.is_empty() {
        return;
    }
    let unchanged = app.session.active().and_then(|st| st.doc.layer(id)).is_some_and(|l| match &l.content {
        LayerContent::Shape(sh) => targets
            .iter()
            .all(|h| sh.path.subpaths.get(*h).is_some_and(|s| shape_op_name(s.op) == op)),
        _ => false,
    });
    if unchanged {
        return;
    }
    let params = json!({"name": "layer", "layer": id.0, "subpaths": targets, "op": op});
    let selection = app.ui.direct_selection.clone();
    match app.run("path.setOperation", params) {
        Ok(_) => crate::path_components::rebind_shape_selection(app, selection),
        Err(e) => {
            app.ui.status = e;
            app.ui.status_error = true;
        }
    }
}

#[cfg(test)]
mod shape_operation_tests {
    use super::*;

    /// The Properties panel's four operation buttons change the targeted component's operation
    /// through `path.setOperation` as one History step and leave both components live and
    /// editable; an already-current operation adds no step.
    #[test]
    fn property_operation_buttons_change_a_component_and_keep_it_live() {
        use photocraft_doc::vector::PathOp;
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.run("file.new", json!({"width": 300, "height": 240})).unwrap();
        let id = app
            .run("shape.create", json!({"kind": "roundedRect", "rect": [20, 20, 80, 60], "radii": 10}))
            .unwrap()["layer"]
            .as_u64()
            .unwrap();
        app.run("shape.create", json!({"kind": "rect", "rect": [60, 40, 90, 70], "fill": "#00ff00", "addTo": id, "op": "combine"}))
            .unwrap();
        let id = photocraft_doc::LayerId(id);
        let steps = app.session.active().unwrap().history.past_len();
        let op = |app: &PhotocraftApp, sub: usize| {
            let st = app.session.active().unwrap();
            let LayerContent::Shape(sh) = &st.doc.layer(id).unwrap().content else { panic!("shape") };
            sh.path.subpaths[sub].op
        };
        let lives = |app: &PhotocraftApp| {
            let st = app.session.active().unwrap();
            let LayerContent::Shape(sh) = &st.doc.layer(id).unwrap().content else { panic!("shape") };
            (sh.live.is_none(), sh.component_live.iter().map(|l| l.is_some()).collect::<Vec<_>>())
        };
        apply_shape_operation(&mut app, id, &[1], "subtract");
        assert_eq!((op(&app, 0), op(&app, 1)), (PathOp::Combine, PathOp::Subtract));
        assert_eq!(app.session.active().unwrap().history.past_len(), steps + 1);
        assert_eq!(lives(&app), (true, vec![true, true]));
        // Already Subtract: no extra step; another operation changes it to Subtract/Exclude.
        apply_shape_operation(&mut app, id, &[1], "subtract");
        assert_eq!(app.session.active().unwrap().history.past_len(), steps + 1);
        apply_shape_operation(&mut app, id, &[1], "intersect");
        assert_eq!(op(&app, 1), PathOp::Intersect);
        apply_shape_operation(&mut app, id, &[1], "exclude");
        assert_eq!(op(&app, 1), PathOp::Exclude);
        assert_eq!(lives(&app), (true, vec![true, true]));
        // The first component stays the combined base when picked with the rest.
        apply_shape_operation(&mut app, id, &[0, 1], "subtract");
        assert_eq!((op(&app, 0), op(&app, 1)), (PathOp::Combine, PathOp::Subtract));
        app.run("edit.undo", json!({})).unwrap();
        assert_eq!(op(&app, 1), PathOp::Exclude);
        assert_eq!(lives(&app), (true, vec![true, true]));
    }
}
