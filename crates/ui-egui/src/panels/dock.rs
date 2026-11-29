use super::history::history;
use super::info::info_panel;
use super::layers::{channels, layers};
use super::navigator::navigator;
use super::properties::{adjustments_grid, properties_body};
use super::{PhotocraftApp, Stroke, Tokens, icons, pos2};

// ----------------------------------------------------------------------------- dock

/// The panels and the canvas in the space left by the menus, bars and toolbar: craft-ui's
/// docking layout, with the icon rail at the window's end edge in the Studio themes.
pub fn dock_area(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    if app.ui.panels.rail && !t.pro && app.ui.rail_float.is_none() {
        rail(app, ui, &t);
    }
    egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| crate::panel_docking::show(app, ui));
    crate::dock::persist(app, ui.ctx());
    crate::color_panel_ui::persist(app);
}

/// The dock and its icon rail as one right panel, for the layout with the toolbox between the
/// canvas and the dock. The canvas is drawn separately afterwards. Keeping the rail inside this
/// panel means the toolbox cannot cover it when it is one column wide.
pub fn dock_panel(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    // Lets the frame tick expire a drag start if this panel stops rendering (dock hidden).
    let frame = ui.ctx().cumulative_frame_nr();
    ui.ctx().data_mut(|data| data.insert_temp(egui::Id::unique("dock-edge-rendered-frame"), frame));
    let t = Tokens::get(ui.ctx());
    let (rail_w, _) = rail_widths(t.pro);
    let rail_shown = app.ui.panels.rail && app.ui.rail_float.is_none();
    let rw = if rail_shown { rail_w } else { 0.0 };
    let content = ui.available_rect_before_wrap();
    let range = crate::panels::dock_width_range(content.width());
    // The dock must leave the toolbox and the canvas's 200-point minimum room: the standard
    // layout enforces the canvas minimum inside craft-ui, the fixed-size dock-edge panel does not.
    let toolbar_w = super::toolbar::toolbar_width(t.pro, app.ui.panels.toolbar_double);
    let max_dock = (*range.end()).min((content.width() - toolbar_w - crate::panel_docking::CANVAS_MIN_WIDTH - rw).max(1.0));
    let min_dock = (*range.start()).min(max_dock);
    let locked = app.session.prefs().workspace_locked;
    let modal = crate::panel_docking::modal_open(app, ui.ctx());
    crate::panel_docking::apply_pending_dock_width(app, ui.ctx());
    let metrics = crate::panel_docking::dock_metrics(app);
    let empty = metrics.empty;
    if empty {
        // Nothing to resize or draw in the dock column, but Studio draws its floating Properties
        // group from the docking pass: keep that pass, on the full remaining area, with no column.
        if rail_shown {
            crate::direction::end_panel("dock-column").resizable(false).show_separator_line(false).exact_size(rw).frame(egui::Frame::NONE.fill(t.chrome)).show(
                ui,
                |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let rect = ui.max_rect();
                    let inner = rect.shrink2(egui::vec2(4.0, 8.0));
                    let mut rail_ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
                    rail_body(app, &mut rail_ui, &t, false);
                },
            );
        }
        crate::panels::clear_dock_edge_drag(ui.ctx());
        // A child that does not consume the parent's layout space: the docking pass still draws
        // floating windows, but the toolbox and canvas keep their room.
        let mut dock_ui = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
        crate::panel_docking::show_dock(app, &mut dock_ui);
        crate::dock::persist(app, ui.ctx());
        crate::color_panel_ui::persist(app);
        return;
    }
    let iconic = metrics.iconic_only;
    let natural_min = if iconic { metrics.minimum } else { metrics.minimum.max(min_dock) };
    let max_dock = max_dock.min(if metrics.maximum.is_finite() { metrics.maximum.max(natural_min) } else { max_dock });
    let feasible = natural_min <= max_dock + 0.5;
    let min_visible = natural_min.min(max_dock);
    // Draw the width the layout actually has, not the minimum the gestures enforce.
    let mut stored = metrics.width.clamp(1.0, max_dock);
    let generation = app.ui.docking_generation;
    let drag_id = egui::Id::unique("dock-edge-drag");
    // Resizing is unavailable while locked, modal, when the parent UI is disabled (screen picking
    // disables it), or when the window cannot fit the column minima. A disabled handle never
    // receives drag_stopped, so drop any stored start here; a start from another workspace
    // generation is stale and must not touch this one.
    let resizable = !locked && !modal && ui.is_enabled() && feasible;
    let mut drag = match if resizable { ui.ctx().data(|d| d.get_temp::<(f32, f32, u64)>(drag_id)) } else { None } {
        Some((start_x, start_w, saved)) if saved == generation => Some((start_x, start_w)),
        Some(_) => {
            crate::panels::clear_dock_edge_drag(ui.ctx());
            None
        }
        None => {
            if !resizable {
                crate::panels::clear_dock_edge_drag(ui.ctx());
            }
            None
        }
    };
    let lower = (min_visible + rw).min(max_dock + rw);
    let upper = max_dock + rw;
    // A gesture applies its minimum even without motion; idle may retain a narrower saved width.
    let pointer_width = |start_x: f32, start_w: f32| {
        let pointer = ui.ctx().input(|i| i.pointer.latest_pos()).map_or(start_x, |pos| pos.x);
        let dx = if crate::direction::is_rtl() { pointer - start_x } else { start_x - pointer };
        (start_w + dx).clamp(lower, upper)
    };
    // The release frame still carries the final pointer position; apply it before dropping the
    // drag, so the dock keeps the width the user released at instead of the previous frame's.
    if let Some((start_x, start_w)) = drag
        && !ui.ctx().input(|i| i.pointer.any_down())
    {
        let final_w = pointer_width(start_x, start_w);
        let requested = (final_w - rw).clamp(min_visible, max_dock);
        stored = crate::panel_docking::set_end_dock_total(app, requested).unwrap_or(requested).clamp(1.0, max_dock);
        drag = None;
        ui.ctx().data_mut(|d| d.remove::<(f32, f32, u64)>(drag_id));
    }
    let mut panel_w = if let Some((start_x, start_w)) = drag { pointer_width(start_x, start_w) } else { stored + rw };
    if drag.is_some() && resizable {
        let requested = (panel_w - rw).clamp(min_visible, max_dock);
        if let Some(actual) = crate::panel_docking::set_end_dock_total(app, requested) {
            // The model can land somewhere other than the pointer request (minimums, iconic
            // caps); draw the panel at the width that was actually stored.
            panel_w = (actual + rw).clamp(lower, upper);
        }
    }
    let panel =
        crate::direction::end_panel("dock-column").resizable(false).show_separator_line(false).exact_size(panel_w).frame(egui::Frame::NONE.fill(t.card)).show(
            ui,
            |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let height = ui.available_height();
                let mut dock_rect = ui.max_rect();
                if rail_shown {
                    // The rail sits between the dock (at the window edge) and the toolbox, with the
                    // chrome fill and inset the standalone rail panel gives it.
                    let rail_rect = if crate::direction::is_rtl() {
                        egui::Rect::from_min_size(egui::pos2(dock_rect.right() - rw, dock_rect.top()), egui::vec2(rw, height))
                    } else {
                        egui::Rect::from_min_size(dock_rect.min, egui::vec2(rw, height))
                    };
                    ui.painter().rect_filled(rail_rect, 0.0, t.chrome);
                    ui.allocate_rect(rail_rect, egui::Sense::hover());
                    let inner = rail_rect.shrink2(egui::vec2(4.0, 8.0));
                    let mut rail_ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
                    rail_body(app, &mut rail_ui, &t, false);
                    if crate::direction::is_rtl() {
                        dock_rect.max.x = rail_rect.left();
                    } else {
                        dock_rect.min.x = rail_rect.right();
                    }
                }
                let mut dock_ui = ui.new_child(egui::UiBuilder::new().max_rect(dock_rect));
                // The docking pass also renders floating windows (Studio floats Properties over the
                // canvas), so it runs even when the dock column itself is empty.
                crate::panel_docking::show_dock(app, &mut dock_ui);
                // Block the docking layout's column-edge handle at the dock's content edge. It is
                // registered before the resize handle so the handle wins where they overlap when the
                // rail is hidden and both edges coincide; one point either side keeps tab strips and
                // scrollbars clear.
                let dock_edge = if crate::direction::is_rtl() { dock_rect.right() } else { dock_rect.left() };
                let cover = egui::Rect::from_min_max(egui::pos2(dock_edge - 1.0, dock_rect.top()), egui::pos2(dock_edge + 1.0, dock_rect.bottom()));
                let _ = ui.interact(cover, egui::Id::unique("dock-content-edge"), egui::Sense::click_and_drag());
                // The panel's inner edge (between the toolbox and the rail): a grip that floats the
                // whole right panel, dock column and rail together, the same gesture as the rail grip.
                let panel_rect = ui.max_rect();
                let panel_edge = if crate::direction::is_rtl() { panel_rect.right() } else { panel_rect.left() };
                let handle = egui::Rect::from_min_max(egui::pos2(panel_edge - 4.0, panel_rect.top()), egui::pos2(panel_edge + 4.0, panel_rect.bottom()));
                // A locked workspace, an empty dock, a modal dialog or a disabled UI leaves the grip inert.
                let sense = if resizable { egui::Sense::drag() } else { egui::Sense::hover() };
                let response = ui.interact(handle, egui::Id::unique("dock-edge-handle"), sense);
                // The bar is always visible, on the foreground layer so no panel, rail or dock
                // content can hide it; it brightens under the pointer.
                let active = resizable && (response.hovered() || response.dragged());
                if active {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                }
                let line = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("dock-edge-line"));
                // The resize edge is an affordance, not a permanent rule: an idle full-height line
                // reads as a stray panel border when the rail and the big panel are both floating.
                // Draw it only while the edge is hovered or dragged, and light it in the accent.
                if active {
                    ui.ctx().layer_painter(line).vline(panel_edge, panel_rect.y_range(), Stroke::new(1.0, t.accent));
                }
                grip_whole_panel(app, ui, egui::Id::unique("dock-edge-handle"), &response);
            },
        );
    crate::panel_docking::record::dock_panel_rect(ui.ctx(), panel.response.rect);
    crate::dock::persist(app, ui.ctx());
    crate::color_panel_ui::persist(app);
}

/// True while the dock-edge resize drag has a stored start: a synthetic/accessibility click can
/// arrive with no pointer button down, but the in-progress dock width must not be persisted.
pub(crate) fn dock_edge_drag_active(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<(f32, f32, u64)>(egui::Id::unique("dock-edge-drag")).is_some())
}

/// Drops a dock-edge drag start that can no longer be completed (its panel stopped rendering).
pub(crate) fn clear_dock_edge_drag(ctx: &egui::Context) {
    ctx.data_mut(|data| data.remove::<(f32, f32, u64)>(egui::Id::unique("dock-edge-drag")));
}

/// The width the dock column took in the last frame (tests: an iconic-only dock must take its
/// narrow width and return the rest to the canvas).
#[cfg(test)]
pub(crate) fn dock_panel_width(ctx: &egui::Context) -> f32 {
    dock_panel_rect(ctx).width()
}

/// The actual allocated dock panel rectangle, not its requested pre-render width (tests).
#[cfg(test)]
pub(crate) fn dock_panel_rect(ctx: &egui::Context) -> egui::Rect {
    ctx.data(|data| data.get_temp::<egui::Rect>(egui::Id::unique("photo-dock-panel-rect")).unwrap_or(egui::Rect::NOTHING))
}

/// The docking layout's protected canvas panel: the document area, with the icon rail on its end
/// side, beside the dock, in the Pro themes.
pub(crate) fn canvas_panel(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let backdrop = if app.ui.view.hides_chrome() { egui::Color32::BLACK } else { crate::prefs_ui::pasteboard_color(app).unwrap_or(t.canvas) };
    if app.ui.panels.rail && t.pro && app.ui.rail_float.is_none() {
        rail(app, ui, &t);
    }
    egui::CentralPanel::default().frame(egui::Frame::NONE.fill(backdrop)).show(ui, |ui| {
        // The status bar floats over the canvas's bottom, laid out before the canvas so the two
        // share the panel's rect and the canvas keeps every point of it.
        if !app.ui.view.hides_chrome() && app.ui.panels.status_bar {
            super::status_bar(app, ui);
        }
        crate::canvas::document_area(app, ui);
    });
}

/// The icon rail's width and its buttons' size, in points.
pub(crate) fn rail_widths(pro: bool) -> (f32, f32) {
    if pro { (36.0, 28.0) } else { (44.0, 32.0) }
}

/// Shared whole-panel grip drag: on press the end dock column floats out as one window; while the
/// button stays held the window follows the pointer every frame; on release it stays where it was
/// dropped. The grip widget keeps the gesture; this only stages the float start and applies the
/// follow-through [`crate::panel_docking::rail_float_move`].
fn grip_whole_panel(app: &mut PhotocraftApp, ui: &mut egui::Ui, id: egui::Id, response: &egui::Response) {
    let record_id = id.with("whole-panel-float");
    if response.drag_started()
        && let Some(at) = response.interact_pointer_pos()
    {
        if let Some(panel) = crate::panel_docking::rail_float_start(app, at) {
            ui.ctx().data_mut(|data| data.insert_temp(record_id, (panel, at)));
        }
    }
    if response.dragged()
        && let Some(pointer) = response.interact_pointer_pos()
        && let Some((panel, origin)) = ui.ctx().data(|d| d.get_temp::<(String, egui::Pos2)>(record_id))
    {
        crate::panel_docking::rail_float_move(app, &panel, origin, pointer);
        ui.ctx().request_repaint();
    }
    if response.drag_stopped() {
        ui.ctx().data_mut(|data| data.remove::<(String, egui::Pos2)>(record_id));
    }
}

/// Narrow icon rail, unless an embedding app hides it: shows, expands or collapses panel groups.
fn rail(app: &mut PhotocraftApp, ui: &mut egui::Ui, t: &Tokens) {
    let (rw, _) = rail_widths(t.pro);
    crate::direction::end_panel("rail")
        .resizable(false)
        .exact_size(rw)
        .frame(egui::Frame::NONE.fill(t.chrome).inner_margin(egui::Margin::symmetric(4, 8)))
        .show(ui, |ui| rail_body(app, ui, t, false));
}

/// How many group buttons the rail shows in its current mode: once a customized layout holds a
/// group inside the big panel, that group keeps no rail button.
fn rail_entry_count(app: &PhotocraftApp) -> usize {
    use crate::dock::Group;
    let customized = app.ui.docking.is_some();
    [Group::Properties, Group::Navigator, Group::Color, Group::Layers, Group::History, Group::Brushes]
        .into_iter()
        .filter(|group| !customized || crate::panel_docking::rail_group_independent(app, *group))
        .count()
}

/// The rail's buttons, without the panel that normally holds them.
fn rail_body(app: &mut PhotocraftApp, ui: &mut egui::Ui, t: &Tokens, native: bool) {    let customized = app.ui.docking.is_some();
    let p = app.ui.panels.clone();
    let (_, rb) = rail_widths(t.pro);
    ui.spacing_mut().item_spacing.y = 4.0;
    // The rail's grip sits at its top: a capsule that says it can be grabbed, level with the
    // panel's tab strip. Dragging it tears the rail itself out of the window edge as its own
    // floating strip; the big right panel has a separate handle. The band is allocated first and
    // its drag is registered after it, so no sibling handle drawn earlier can take the press.
    let band = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 28.0));
    ui.allocate_rect(band, egui::Sense::hover());
    rail_grip(app, ui, band, rb, t, native);
    use crate::dock::Group;
    let entries: [(&str, &str, Group); 6] = [
        ("sliders-horizontal", tl!("Properties"), Group::Properties),
        ("navigation", tl!("Navigator"), Group::Navigator),
        ("palette", tl!("Color & Swatches"), Group::Color),
        ("layers", tl!("Layers"), Group::Layers),
        ("clock", tl!("History"), Group::History),
        ("brush", tl!("Brushes"), Group::Brushes),
    ];
    for (icon, name, g) in entries {
        // The big panel's own tab strips switch the groups it holds, so the rail keeps only the
        // panels that are not there: the independent ones, floated out of the dock's column.
        if customized && !crate::panel_docking::rail_group_independent(app, g) {
            continue;
        }
        // Studio floats Properties outside the dock.
        let docked = t.pro || g != Group::Properties;
        let on = if customized { crate::panel_docking::rail_on(app, g) } else { g.shown(&p) && !(docked && app.ui.dock.is_collapsed(g)) };
        if icons::rail_button(ui, icon, rb, on, name).clicked() {
            if customized {
                crate::panel_docking::rail_independent_click(app, g);
            } else {
                crate::dock::rail_click(app, g, docked);
            }
        }
    }
}

/// The rail's top capsule: while the rail is docked a drag tears the rail itself out as its own
/// floating strip; once floating the same capsule moves that strip. It never floats the big
/// right panel, which has its own handle.
fn rail_grip(app: &mut PhotocraftApp, ui: &mut egui::Ui, band: egui::Rect, rw: f32, t: &Tokens, native: bool) {
    let grip = ui.interact(band, egui::Id::unique("rail-drag-band"), egui::Sense::drag());
    let active = grip.hovered() || grip.dragged();
    if active {
        ui.ctx().set_cursor_icon(if grip.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
    }
    crate::panels::toolbar::grip_handle(ui, band, t, active);
    let grip = grip.on_hover_text(tl!("Drag panels"));
    if app.ui.rail_float.is_some() {
        if native {
            // The window manager's own move loop (see `options_bar::grip_move`): from the press
            // until the button is let go the strip is the manager's, at the compositor's rate —
            // it needs none of this app's frames, so no slow frame can make it trail the hand.
            let pressed = ui.ctx().input(|i| i.pointer.primary_pressed()) && (grip.hovered() || grip.is_pointer_button_down_on());
            match crate::panels::options_bar::grip_move(pressed, ui.ctx(), tl!("Tool rail"), "rail-float-move", app.ui.rail_float.as_mut()) {
                crate::panels::options_bar::GripMove::Manager => return,
                crate::panels::options_bar::GripMove::Ours => {}
            }
            // Platforms without that loop: keep the grabbed point under the screen cursor.
            if grip.drag_started() {
                let grab = ui.ctx().input(|i| i.pointer.press_origin()).unwrap_or(band.center());
                ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("rail-native-grab"), grab));
            }
            if grip.dragged() {
                let grab = ui.ctx().data(|d| d.get_temp::<egui::Pos2>(egui::Id::new("rail-native-grab"))).unwrap_or(band.center());
                let outer = ui.ctx().input(|i| i.viewport().outer_rect.map(|r| r.min));
                let local = ui.ctx().input(|i| i.pointer.latest_pos());
                if let (Some(outer), Some(local)) = (outer, local)
                    && let Some(rect) = app.ui.rail_float.as_mut()
                {
                    rect[0] = outer.x + local.x - grab.x;
                    rect[1] = outer.y + local.y - grab.y;
                }
                ui.ctx().request_repaint();
            }
            return;
        }
        if grip.dragged() {
            let delta = ui.ctx().input(|i| i.pointer.delta());
            let screen = ui.ctx().content_rect();
            if let Some(rect) = app.ui.rail_float.as_mut() {
                rect[0] = (rect[0] + delta.x).clamp(screen.left() - rect[2] + 90.0, screen.right() - 90.0);
                rect[1] = (rect[1] + delta.y).clamp(screen.top(), (screen.bottom() - 40.0).max(screen.top()));
            }
            ui.ctx().request_repaint();
        }
        return;
    }
    if grip.drag_started()
        && let Some(pointer) = grip.interact_pointer_pos()
    {
        let offset = pointer - band.min;
        let screen = ui.ctx().content_rect();
        let origin = ui.ctx().input(|i| i.viewport().outer_rect.map(|r| r.min)).unwrap_or_default();
        let height = (screen.height() - 80.0).max(300.0);
        let x = (origin.x + pointer.x - offset.x - 4.0)
            .clamp(origin.x + screen.left() - rw + 90.0, origin.x + screen.right() - 90.0);
        let y = (origin.y + pointer.y - offset.y - 8.0)
            .clamp(origin.y + screen.top(), (origin.y + screen.bottom() - 40.0).max(origin.y + screen.top()));
        let rect = [x, y, rw, height];
        app.ui.rail_float = Some(rect);
        ui.ctx().data_mut(|d| d.insert_temp(rail_float_drag_id(), (pointer, rect)));
    }
}

fn rail_float_drag_id() -> egui::Id {
    egui::Id::unique("rail-float-drag")
}

/// After the rail's grip press has detached it, keep the new strip under the pointer for the rest
/// of that drag: the docked grip it started on is gone, so no widget reports `dragged`.
fn follow_rail_float(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let Some((origin, start)) = ctx.data(|d| d.get_temp::<(egui::Pos2, [f32; 4])>(rail_float_drag_id())) else { return };
    if !ctx.input(|i| i.pointer.any_down()) {
        ctx.data_mut(|d| d.remove::<(egui::Pos2, [f32; 4])>(rail_float_drag_id()));
        return;
    }
    let Some(pointer) = ctx.input(|i| i.pointer.latest_pos()) else { return };
    if let Some(rect) = app.ui.rail_float.as_mut() {
        rect[0] = start[0] + (pointer.x - origin.x);
        rect[1] = start[1] + (pointer.y - origin.y);
    }
    ctx.request_repaint();
}

/// The icon rail as its own floating strip when [`PhotocraftApp`] has torn it out of the dock's
/// edge (`UiState::rail_float`). A native viewport, so the strip can live outside the editor
/// window; the capsule grip hands the drag to the OS window system.
pub(crate) fn floating_rail(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let Some([x, y, w, _]) = app.ui.rail_float else { return };
    let t = Tokens::get(ui.ctx());
    let (rw, rb) = rail_widths(t.pro);
    let ctx = ui.ctx().clone();
    let screen = ctx.content_rect();
    let width = if w > 0.0 { w } else { rw };
    // Contents, not a remembered height: the grip band plus one box per visible group.
    let height = 16.0 + 28.0 + rail_entry_count(app) as f32 * (rb + 4.0);
    let height = height.clamp(120.0, (screen.height() - 8.0).max(120.0));
    // The saved place is the strip's outer corner in screen points.
    let mut builder = egui::ViewportBuilder::default()
        .with_title(tl!("Tool rail"))
        .with_inner_size([width, height])
        .with_decorations(false)
        .with_resizable(false)
        .with_taskbar(false)
        .with_window_level(super::options_bar::floating_level(&ctx));
    if let Some(pos) = super::options_bar::strip_position(&ctx, [x, y]) {
        builder = builder.with_position(pos);
    }
    let viewport = egui::ViewportId::from_hash_of("floating-rail-native");
    ctx.show_viewport_immediate(viewport, builder, |ui, class| {
        let native = !matches!(class, egui::ViewportClass::EmbeddedWindow);
        let t = Tokens::get(ui.ctx());
        let frame = egui::Frame::NONE
            .fill(t.chrome)
            .stroke(super::options_bar::floating_edge(&t, ui.ctx()))
            .corner_radius(egui::CornerRadius::same(t.radius_lg as u8))
            .inner_margin(egui::Margin::symmetric(4, 8));
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            ui.set_width((width - 8.0).max(0.0));
            rail_body(app, ui, &t, native);
        });
        // Only a real move updates the strip's place, and only its position: the size belongs to
        // the builder (reading the outer size back made the window grow every frame). One writer
        // only: the builder sends the move when the saved place changes. The old "put it back"
        // command raced the builder's own move every frame of a drag — the two fought over the
        // window, which is what shook it under the hand.
        let _ = native;
    });
}

/// The dock's narrowest width (points). It is the right dock, on the left in a right-to-left UI.
pub(crate) const DOCK_MIN_WIDTH: f32 = 250.0;

/// What the dock leaves the toolbar and the canvas when it is widest (points).
const DOCK_LEAVES: f32 = 400.0;

/// The dock's width range (points) in a window `window_width` wide: from [`DOCK_MIN_WIDTH`] to
/// everything but [`DOCK_LEAVES`], and never capped below the old 520, so two-column layouts can
/// be as wide as the window allows (#7896).
pub(crate) fn dock_width_range(window_width: f32) -> std::ops::RangeInclusive<f32> {
    let max = if window_width.is_finite() { (window_width - DOCK_LEAVES).max(520.0) } else { 520.0 };
    DOCK_MIN_WIDTH..=max
}

pub(crate) fn dock_width_id() -> egui::Id {
    egui::Id::unique("dock-width-request")
}

/// Set the end dock's width on the next frame (`ui.set {dockWidth}`); clamped to its
/// window-dependent range. An external request supersedes an in-progress outer resize.
pub fn request_dock_width(ctx: &egui::Context, w: f32) {
    clear_dock_edge_drag(ctx);
    let range = dock_width_range(ctx.content_rect().width());
    let w = if w.is_finite() { w.clamp(*range.start(), *range.end()) } else { *range.start() };
    ctx.data_mut(|d| d.insert_temp(dock_width_id(), w));
}

/// One dock group's tab content; `panel_docking` bounds it and scrolls it when it's taller.
pub(crate) fn dock_body(app: &mut PhotocraftApp, ui: &mut egui::Ui, group: crate::dock::Group, tab: usize) {
    use crate::dock::Group;
    // The Color card's bodies follow its tab names (颜色 | 色板 | 属性), so the strip's order never
    // has to match a fixed index.
    let pro = Tokens::get(ui.ctx()).pro;
    let label = |group: Group| group.tabs(pro).get(tab).copied();
    match group {
        Group::Color => match label(Group::Color) {
            Some("Swatches") => crate::swatches_ui::panel(app, ui),
            Some("Properties") => properties_body(app, ui),
            _ => crate::color_panel_ui::panel(app, ui),
        },
        // Gradients and Patterns left the Color strip for their own card (Window › Gradients /
        // Patterns), which a customized workspace can show anywhere.
        Group::Presets => match label(Group::Presets) {
            Some("Patterns") => crate::preset_panels::patterns_panel(app, ui),
            _ => crate::preset_panels::gradients_panel(app, ui),
        },
        // Properties moved into the Color card; a saved customized layout may still hold its tab
        // in this strip, so that body stays.
        Group::Properties => match label(Group::Properties) {
            Some("Properties") => properties_body(app, ui),
            _ => adjustments_grid(app, ui),
        },
        Group::Character => crate::type_tool::character_panel(app, ui, tab == 1),
        Group::Navigator => match tab {
            0 => navigator(app, ui),
            1 => crate::histogram_panel::show(app, ui),
            _ => info_panel(app, ui),
        },
        Group::History => match tab {
            0 => history(app, ui),
            1 => crate::actions::panel(app, ui),
            _ => crate::comps_ui::panel(app, ui),
        },
        Group::Layers => match tab {
            0 => layers(app, ui),
            1 => channels(app, ui),
            _ => crate::vector_ui::paths_panel(app, ui),
        },
        Group::Brushes if tab == 0 => crate::brushes_tab::show(app, ui),
        Group::Brushes | Group::ToolPresets => crate::preset_panels::tool_presets_panel(app, ui),
    }
}
