//! The panels that float *inside* the editor's window: the toolbox strip, the tool rail and the
//! options bar.
//!
//! They are drawn in the window's own pass and in its own layer, over the canvas, each with its own
//! small shadow and a handle to carry it by. Nothing here is a window of the window system's: a
//! palette lives in the app's surface, so there is no frame of Windows' to flash over it, no second
//! swapchain to present, and moving one costs the same one pass a frame the canvas already takes.
//!
//! Each palette takes its own metrics: the toolbox its column width (one column or two, as the
//! header chevron asks), the rail its icon column, the options bar its height. The other dimension
//! is what the canvas's area leaves — so a palette always fits the window it lies on, and a window
//! that grows or shrinks grows or shrinks them with it.

use egui::{Rect, UiBuilder, pos2, vec2};

use super::{PhotocraftApp, Tokens, dock, options_bar, toolbar};

/// The strip along an edge a palette is carried by, in points.
const GRIP: f32 = 13.0;

/// How far a palette's shadow reaches past its edge, in points: small, the way a card lies on the
/// canvas — not the frame's own shadow of the window system.
const SHADOW_BLUR: u8 = 6;

/// Which edge a palette carries its handle on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Handle {
    Left,
    Top,
}

/// Draw the floating palettes of this frame, and keep their places in the app's state. A palette
/// without a place yet gets one beside the window's edge and starts floating next frame.
pub fn show(app: &mut PhotocraftApp, ui: &mut egui::Ui, body_rect: Rect) {
    if app.home_screen_up() || app.ui.view.hides_chrome() {
        return;
    }
    // The canvas's rect, in the same coordinates the palettes are placed in.
    let frame_rect = if body_rect.is_finite() { body_rect } else { ui.max_rect() };
    if !frame_rect.is_finite() || frame_rect.width() < 120.0 {
        return;
    }
    let ctx = ui.ctx().clone();
    let t = Tokens::get(&ctx);
    let pro = t.pro;
    let narrow = app.session.prefs().workspace.narrow_options_bar();
    // The dock (colour and layers) never leaves its column: an earlier build could save a place
    // for it, and that place is dropped here so the dock always draws docked. The rail beside it
    // does float — its card holds only the panels that are not on screen.
    app.ui.panels.dock_float = None;
    ensure(app, frame_rect);
    let bounds = frame_rect.shrink(4.0);

    // The toolbox strip: its width is its own column (the grip is at the top, so it adds no
    // width), its height what its tools and chips take plus that grip.
    if let Some(mut place) = app.ui.panels.toolbar_float {
        place[2] = toolbar::toolbar_width(pro, app.ui.panels.toolbar_double).min(bounds.width());
        let tools = ctx
            .data(|d| d.get_temp::<egui::Vec2>(egui::Id::new(("toolbar-float", "scroll-content"))))
            .map_or(place[3], |tools| {
                let footer = ctx.data(|d| d.get_temp::<f32>(egui::Id::new(("toolbar-float", "toolbar-footer")))).unwrap_or(0.0);
                tools.y + footer + 33.0 + GRIP
            });
        place[3] = tools.clamp(160.0, bounds.height());
        palette(app, ui, frame_rect, "float-toolbar", &mut place, Handle::Top, |app, ui| {
            toolbar::floating(app, ui);
        });
        app.ui.panels.toolbar_float = Some(place);
    }

    // The tool rail: one column of the panels that are not on screen — its way of bringing one
    // up — as wide as the dock's own rail and as tall as the icons drawn in it.
    if let Some(mut place) = app.ui.panels.rail_float {
        let shown = ctx.data(|d| d.get_temp::<f32>(egui::Id::new("rail-count"))).unwrap_or(1.0);
        if shown > 0.0 {
            let (rw, _) = dock::rail_widths(pro);
            place[2] = rw.min(bounds.width());
            let used = ctx.data(|d| d.get_temp::<egui::Vec2>(egui::Id::new("rail-content")));
            place[3] = used.map_or(place[3], |used| used.y + 16.0 + GRIP).clamp(60.0, bounds.height());
            palette(app, ui, frame_rect, "float-rail", &mut place, Handle::Top, |app, ui| {
                let tokens = Tokens::get(ui.ctx());
                dock::floating_rail(app, ui, &tokens);
            });
            app.ui.panels.rail_float = Some(place);
        }
    }

    // A panel the rail brought out: one card of its own, held out of the dock's column so the
    // panel stands in one place only, and inside this window like every other palette.
    if let Some((mut place, panel)) = app.ui.panels.panel_float.clone() {
        if place[2] <= 0.0 {
            place = [frame_rect.center().x - 160.0, frame_rect.center().y - 230.0, 320.0, 460.0];
        }
        let mut restore = false;
        let label = crate::panel_docking::panel_label(&panel);
        palette(app, ui, frame_rect, "float-panel", &mut place, Handle::Top, |app, ui| {
            let tokens = Tokens::get(ui.ctx());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(label).size(12.0).color(tokens.text));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("x").clicked() {
                        restore = true;
                    }
                });
            });
            ui.separator();
            crate::panel_docking::draw_panel(app, ui, &panel);
        });
        if restore {
            app.ui.panels.panel_float = None;
            crate::panel_docking::restore_panel(app, &panel);
        } else {
            app.ui.panels.panel_float = Some((place, panel));
        }
    }
    // The options bar: its height is the bar's own (the grip is at the left, so it adds no
    // height), its width what its row of controls takes.
    if let Some(mut place) = app.ui.panels.options_float {
        place[3] = options_bar::height(pro, narrow).min(bounds.height());
        let used = ctx
            .data(|d| d.get_temp::<f32>(egui::Id::new(("options-bar-float", "bar-content"))))
            .unwrap_or(place[2]);
        // The bar's own margins (10 each side), its right gutter and the grip.
        place[2] = (used + 22.0 + GRIP).clamp(260.0, bounds.width());
        palette(app, ui, frame_rect, "float-options", &mut place, Handle::Left, |app, ui| {
            options_bar::floating(app, ui);
        });
        app.ui.panels.options_float = Some(place);
    }
}

/// One palette: a card at `place` with its own small shadow, its handle and its content. A press on
/// the handle carries it; the card stays inside `frame_rect`, the area it belongs to.
fn palette(
    app: &mut PhotocraftApp,
    ui: &mut egui::Ui,
    frame_rect: Rect,
    salt: &'static str,
    place: &mut [f32; 4],
    handle: Handle,
    mut content: impl FnMut(&mut PhotocraftApp, &mut egui::Ui),
) {
    let ctx = ui.ctx().clone();
    let t = Tokens::get(&ctx);
    let id = egui::Id::new((salt, "palette"));
    let bounds = frame_rect.shrink(4.0);
    // A palette is as large as the window lets it be: never wider than the surface it lies on.
    let mut size = vec2(place[2], place[3]);
    size.x = size.x.min(bounds.width());
    size.y = size.y.min(bounds.height());
    let mut pos = pos2(place[0], place[1]);
    let rect = Rect::from_min_size(pos, size);

    // The same layer and the same pass as the docked panels: a palette is the same panel in another
    // place, not another window and not another layer.
    let shadow = egui::epaint::Shadow {
        offset: [0, 2],
        blur: SHADOW_BLUR,
        spread: 0,
        color: egui::Color32::from_black_alpha(60),
    };
    ui.painter().add(shadow.as_shape(rect, 8));
    ui.painter().rect_filled(rect, 8, t.chrome);

    let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
    // A palette's content stays on its card: nothing of it paints past the rounded edge.
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    let full = child.max_rect();
    let grip = match handle {
        Handle::Left => Rect::from_min_size(full.min, vec2(GRIP, full.height())),
        Handle::Top => Rect::from_min_size(full.min, vec2(full.width(), GRIP)),
    };
    // A strip of the card's own colour with three dots, the palette's own pattern.
    child.painter().rect_filled(grip.shrink(2.0), 3, t.card);
    for n in 0..3 {
        let at = match handle {
            Handle::Left => pos2(grip.center().x, grip.center().y + (n as f32 - 1.0) * 5.0),
            Handle::Top => pos2(grip.center().x + (n as f32 - 1.0) * 5.0, grip.center().y),
        };
        child.painter().circle_filled(at, 1.2, t.text_faint);
    }
    let body = match handle {
        Handle::Left => Rect::from_min_max(pos2(full.left() + GRIP, full.top()), full.max),
        Handle::Top => Rect::from_min_max(pos2(full.left(), full.top() + GRIP), full.max),
    };
    let mut body_ui = child.new_child(UiBuilder::new().max_rect(body));
    content(app, &mut body_ui);

    let response = child
        .interact(grip, id.with(("grip", salt)), egui::Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::Grab);
    if response.dragged() {
        pos += response.drag_delta();
    }

    // Inside the area, always: a palette is a part of the editor's surface, not a window that
    // could be pushed past its edge.
    pos.x = pos.x.clamp(bounds.left(), (bounds.right() - size.x).max(bounds.left()));
    pos.y = pos.y.clamp(bounds.top(), (bounds.bottom() - size.y).max(bounds.top()));
    place[0] = pos.x;
    place[1] = pos.y;
    place[2] = size.x;
    place[3] = size.y;
}

/// Bring a panel out of the dock column as a card of its own in this window. A second call puts
/// it back: one panel, one place.
pub fn open_panel(app: &mut PhotocraftApp, panel: &str) {
    if app.ui.panels.panel_float.as_ref().is_some_and(|(_, id)| id == panel) {
        app.ui.panels.panel_float = None;
        crate::panel_docking::restore_panel(app, panel);
        return;
    }
    if let Some((_, id)) = app.ui.panels.panel_float.take() {
        crate::panel_docking::restore_panel(app, &id);
    }
    crate::panel_docking::hide_panel(app, panel);
    app.ui.panels.panel_float = Some(([0.0; 4], panel.to_owned()));
}

/// Give every palette a place the first time it floats: the strips beside the window's edge. Their
/// sizes are set from their own metrics as they draw; the values here only seed the place.
fn ensure(app: &mut PhotocraftApp, main: Rect) {
    if app.ui.panels.toolbar_float.is_none() && app.ui.panels.toolbar {
        app.ui.panels.toolbar_float = Some([main.left() + 6.0, main.top() + 74.0, 56.0, 420.0]);
    }
    if app.ui.panels.rail_float.is_none() && app.ui.panels.rail {
        app.ui.panels.rail_float = Some([main.right() - 34.0, main.top() + 74.0, 28.0, 470.0]);
    }
    if app.ui.panels.options_float.is_none() && app.ui.panels.options_bar {
        app.ui.panels.options_float = Some([main.left() + 64.0, main.top() + 70.0, 620.0, 34.0]);
    }
}
