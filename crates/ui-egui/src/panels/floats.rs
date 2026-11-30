//! The four panels as palettes floating *inside* the editor's window: the toolbox strip, the tool
//! rail, the options bar and the right dock.
//!
//! They are drawn in the window's own pass and in its own layer, over the canvas, each with its own
//! small shadow and a handle to carry it by. Nothing here is a window of the window system's: a
//! palette lives in the app's surface, so there is no frame of Windows' to flash over it, no second
//! swapchain to present, and moving one costs the same one pass a frame the canvas already takes.
//! The place a palette was left at is its own `[x, y, w, h]` in window points, and it never leaves
//! the window.

use egui::{Rect, UiBuilder, vec2};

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

/// Draw the four floating palettes of this frame, and keep their places in the app's state. A
/// palette without a place yet gets one beside the window's edge and starts floating next frame.
pub fn show(app: &mut PhotocraftApp, ui: &mut egui::Ui, body_rect: Rect) {
    if app.home_screen_up() || app.ui.view.hides_chrome() {
        return;
    }
    // The canvas's rect, in the same coordinates the palettes are placed in.
    let frame_rect = if body_rect.is_finite() { body_rect } else { ui.max_rect() };
    if !frame_rect.is_finite() || frame_rect.width() < 120.0 { return; }
    let ctx = ui.ctx().clone();
    let t = Tokens::get(&ctx);
    let pro = t.pro;
    let narrow = app.session.prefs().workspace.narrow_options_bar();
    // The dock (colour and layers) never leaves its column: an earlier build could save a place
    // for it, and that place is dropped here so the dock always draws docked.
    app.ui.panels.dock_float = None;
    ensure(app, frame_rect, pro, narrow);

    // The toolbox strip: its width is the column the palette asks for, its place is saved.
    if let Some(mut place) = app.ui.panels.toolbar_float {
        palette(app, ui, frame_rect, "float-toolbar", &mut place, Handle::Top, |app, ui| {
            toolbar::floating(app, ui);
        });
        app.ui.panels.toolbar_float = Some(place);
    }

    // The tool rail: one column of group icons.
    if let Some(mut place) = app.ui.panels.rail_float {
        place[2] = dock::rail_width(pro);
        palette(app, ui, frame_rect, "float-rail", &mut place, Handle::Top, |app, ui| {
            let tokens = Tokens::get(ui.ctx());
            dock::floating_rail(app, ui, &tokens);
        });
        app.ui.panels.rail_float = Some(place);
    }

    // The options bar: a single fixed-height row, its handle at the left as asked, as wide as the
    // window leaves room for after the toolbox.
    if let Some(mut place) = app.ui.panels.options_float {
        place[3] = options_bar::height(pro, narrow);
        place[2] = (frame_rect.right() - 4.0 - place[0]).max(240.0);
        palette(app, ui, frame_rect, "float-options", &mut place, Handle::Left, |app, ui| {
            options_bar::floating(app, ui);
        });
        app.ui.panels.options_float = Some(place);
    }

    // The right dock stays docked: its own docking tree already floats panels of its own, and
    // drawing that tree a second time here would duplicate every widget in it.
    let _ = &mut app.ui.panels.dock_float;
}

/// One palette: a card at `place` with its own small shadow, its handle and its content. A press on
/// the handle carries it; the card stays inside `frame_rect`, the window it belongs to.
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
    let mut pos = egui::pos2(place[0], place[1]);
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
    let full = child.max_rect();
    let grip = match handle {
        Handle::Left => Rect::from_min_size(full.min, vec2(GRIP, full.height())),
        Handle::Top => Rect::from_min_size(full.min, vec2(full.width(), GRIP)),
    };
    // A strip of the card's own colour with three dots, the palette's own pattern.
    child.painter().rect_filled(grip.shrink(2.0), 3, t.card);
    for n in 0..3 {
        let at = match handle {
            Handle::Left => egui::pos2(grip.center().x, grip.center().y + (n as f32 - 1.0) * 5.0),
            Handle::Top => egui::pos2(grip.center().x + (n as f32 - 1.0) * 5.0, grip.center().y),
        };
        child.painter().circle_filled(at, 1.2, t.text_faint);
    }
    let body = match handle {
        Handle::Left => Rect::from_min_max(egui::pos2(full.left() + GRIP, full.top()), full.max),
        Handle::Top => Rect::from_min_max(egui::pos2(full.left(), full.top() + GRIP), full.max),
    };
    let mut body_ui = child.new_child(UiBuilder::new().max_rect(body));
    content(app, &mut body_ui);

    let response = child
        .interact(grip, id.with(("grip", salt)), egui::Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::Grab);
    if response.dragged() {
        pos += response.drag_delta();
    }

    // Inside the window, always: a palette is a part of the editor's surface, not a window that
    // could be pushed past its edge.
    let bounds = frame_rect.shrink(4.0);
    pos.x = pos.x.clamp(bounds.left(), (bounds.right() - size.x).max(bounds.left()));
    pos.y = pos.y.clamp(bounds.top(), (bounds.bottom() - size.y).max(bounds.top()));
    place[0] = pos.x;
    place[1] = pos.y;
    place[2] = size.x;
    place[3] = size.y;
}

/// Give every palette a place the first time it floats: the strips over the window's edges, the
/// dock at its right. Their sizes are the panels' own, so a saved place only says where.
fn ensure(app: &mut PhotocraftApp, main: Rect, pro: bool, narrow: bool) {
    if app.ui.panels.toolbar_float.is_none() && app.ui.panels.toolbar {
        app.ui.panels.toolbar_float = Some([main.left() + 6.0, main.top() + 44.0, 44.0, 420.0]);
    }
    if app.ui.panels.rail_float.is_none() && app.ui.panels.rail {
        app.ui.panels.rail_float = Some([main.right() - 30.0, main.top() + 44.0, 24.0, 470.0]);
    }
    if app.ui.panels.options_float.is_none() && app.ui.panels.options_bar {
        let x = main.left() + 56.0;
        let w = (main.right() - 4.0 - x).max(240.0);
        app.ui.panels.options_float = Some([x, main.top() + 34.0, w, options_bar::height(pro, narrow)]);
    }
}
