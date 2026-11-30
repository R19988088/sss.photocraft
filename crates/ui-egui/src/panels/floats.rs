//! The four panels as windows of their own: the toolbox strip, the tool rail, the options bar and
//! the right dock.
//!
//! Each is an *immediate* viewport of the main window, drawn after the canvas: one frame is still
//! one pass of the editor, with each window's own content drawn into its own surface. A deferred
//! viewport would give every panel a pass of its own — five passes a frame — which is what made
//! moving the window and panning the canvas on the strips' own pace.
//!
//! A panel moves by its handle: pressing it places the window from this thread, a millisecond at a
//! time (`photocraft_winorder::strip_move_begin`), so the move does not wait for a frame of the
//! editor to be drawn. The place it was left at is what the panel's own `[x, y, w, h]` becomes.

use egui::{Context, Pos2, Rect, ViewportBuilder, ViewportCommand, ViewportId, WindowLevel, pos2, vec2};

use super::{PhotocraftApp, Tokens, dock, options_bar, panel_docking, toolbar};

/// The strip along an edge that a panel is dragged by, in points.
const GRIP: f32 = 13.0;

/// Which edge a window carries its handle on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Handle {
    Left,
    Top,
}

/// Draw the four floating panels of this frame, and keep their places in the app's state. A panel
/// without a place yet gets one beside the main window and starts floating on the next frame.
pub fn show(app: &mut PhotocraftApp, ctx: &Context) {
    if app.home_screen_up() || app.ui.view.hides_chrome() {
        return;
    }
    let main = ctx.input(|i| i.viewport().outer_rect.or(i.raw.screen_rect)).unwrap_or_else(|| Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0)));
    let t = Tokens::get(ctx);
    let pro = t.pro;
    let narrow = app.session.prefs().workspace.narrow_options_bar();
    ensure(app, main, pro, narrow);
    keep_owned(app, ctx);

    // The toolbox strip: its width is the column the palette asks for, its place is saved.
    if let Some(mut place) = app.ui.panels.toolbar_float {
        window(app, ctx, "float-toolbar", "Toolbar", &mut place, Handle::Top, |app, ui| {
            toolbar::floating(app, ui);
        });
        app.ui.panels.toolbar_float = Some(place);
    }

    // The tool rail: one column of group icons.
    if let Some(mut place) = app.ui.panels.rail_float {
        place[2] = dock::rail_width(pro);
        window(app, ctx, "float-rail", "Tool rail", &mut place, Handle::Top, |app, ui| {
            let tokens = Tokens::get(ui.ctx());
            dock::floating_rail(app, ui, &tokens);
        });
        app.ui.panels.rail_float = Some(place);
    }

    // The options bar: a single fixed-height row, its handle at the left as asked.
    if let Some(mut place) = app.ui.panels.options_float {
        place[3] = options_bar::height(pro, narrow);
        window(app, ctx, "float-options", "Options bar", &mut place, Handle::Left, |app, ui| {
            options_bar::floating(app, ui);
        });
        app.ui.panels.options_float = Some(place);
    }

    // The right dock, torn out: the colour and layers panels at a size of their own.
    if app.ui.panels.dock
        && let Some(mut place) = app.ui.panels.dock_float
    {
        window(app, ctx, "float-dock", "Dock", &mut place, Handle::Top, |app, ui| {
            let mut body = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
            panel_docking::show_dock(app, &mut body);
        });
        app.ui.panels.dock_float = Some(place);
    }
}


/// Keep the panels above the app's main window and below any other application: the window manager
/// holds that order for an *owned* window, so nothing has to be corrected per frame. Once a second
/// is enough — a panel only changes owner when it is created again.
fn keep_owned(app: &PhotocraftApp, ctx: &Context) {
    static LAST: std::sync::Mutex<Option<f64>> = std::sync::Mutex::new(None);
    let now = ctx.input(|i| i.time);
    let Ok(mut last) = LAST.lock() else { return };
    if last.is_some_and(|at| now - at < 0.15) {
        return;
    }
    *last = Some(now);
    let mut titles = Vec::new();
    if app.ui.panels.toolbar_float.is_some() {
        titles.push("Toolbar");
    }
    if app.ui.panels.rail_float.is_some() {
        titles.push("Tool rail");
    }
    if app.ui.panels.options_float.is_some() {
        titles.push("Options bar");
    }
    if app.ui.panels.dock_float.is_some() {
        titles.push("Dock");
    }
    drop(last);
    if !titles.is_empty() {
        let _ = photocraft_winorder::own_panels(&titles);
        // The windows these panels get are created by the framework with a frame of the window
        // system's, and Windows paints that frame's grey caption and 3D border whenever the window
        // is clicked, activated or moved. Stripped to a plain popup there is nothing to paint; the
        // call is idempotent, so a pass that finds the styles gone costs one compare per panel.
        let _ = photocraft_winorder::plain_popups(&titles);
        // The shape a framed window has, asked for by name: a plain popup is square, and the panel
        // is meant to sit beside the app's own rounded chrome. The window still draws to its edge;
        // what the corners show is the compositor's clip.
        let _ = photocraft_winorder::round_corners(&titles);
    }
}
/// Give every panel a place the first time it floats: the strips over the main window's edges, the
/// dock at its right. Their sizes are the panels' own, so a saved place only says where.
fn ensure(app: &mut PhotocraftApp, main: Rect, pro: bool, narrow: bool) {
    if app.ui.panels.toolbar_float.is_none() && app.ui.panels.toolbar {
        app.ui.panels.toolbar_float = Some([main.left() + 8.0, main.top() + 96.0, 44.0, 420.0]);
    }
    if app.ui.panels.rail_float.is_none() && app.ui.panels.rail {
        app.ui.panels.rail_float = Some([main.right() - 30.0, main.top() + 96.0, 24.0, 470.0]);
    }
    if app.ui.panels.options_float.is_none() && app.ui.panels.options_bar {
        app.ui.panels.options_float = Some([main.left() + 56.0, main.top() + 46.0, 860.0, options_bar::height(pro, narrow)]);
    }
    if app.ui.panels.dock_float.is_none() && app.ui.panels.dock {
        app.ui.panels.dock_float = Some([main.right() - 500.0 - 38.0, main.top() + 120.0, 500.0, 560.0]);
    }
    let _ = pro;
}

/// One panel's window: its handle, its own content, and the move a press on that handle starts.
fn window(
    app: &mut PhotocraftApp,
    ctx: &Context,
    salt: &'static str,
    title: &'static str,
    place: &mut [f32; 4],
    handle: Handle,
    mut content: impl FnMut(&mut PhotocraftApp, &mut egui::Ui),
) {
    let viewport = ViewportId::from_hash_of((salt, 11_u64));
    let builder = ViewportBuilder::default()
        .with_title(title)
        .with_position([place[0], place[1]])
        .with_inner_size([place[2], place[3]])
        // No frame of the window system's: the panel draws its own edge, and Windows keeps the
        // small drop shadow of a borderless window.
        .with_decorations(false)
        .with_resizable(false)
        .with_taskbar(false)
        // Never in front of another application's windows: a panel belongs to this app.
        .with_window_level(WindowLevel::Normal);
    let mut moved = None;
    ctx.show_viewport_immediate(viewport, builder, |ui, _class| {
        let t = Tokens::get(ui.ctx());
        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, t.chrome);
        let grip = match handle {
            Handle::Left => Rect::from_min_size(full.min, vec2(GRIP, full.height())),
            Handle::Top => Rect::from_min_size(full.min, vec2(full.width(), GRIP)),
        };
        ui.painter().rect_filled(grip.shrink(2.0), 3.0, t.card);
        // Three dots, the handle's own pattern: a column of them on the left edge, a row on top.
        let dots = t.text_faint;
        for n in 0..3 {
            let at = match handle {
                Handle::Left => pos2(grip.center().x, grip.center().y + (n as f32 - 1.0) * 5.0),
                Handle::Top => pos2(grip.center().x + (n as f32 - 1.0) * 5.0, grip.center().y),
            };
            ui.painter().circle_filled(at, 1.2, dots);
        }
        let body = match handle {
            Handle::Left => Rect::from_min_max(pos2(full.left() + GRIP, full.top()), full.max),
            Handle::Top => Rect::from_min_max(pos2(full.left(), full.top() + GRIP), full.max),
        };
        let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body.shrink(0.0)));
        content(app, &mut body_ui);
        // A press on the handle hands the move to the window manager: it carries this window with
        // the pointer in the compositor, at the pointer's pace, and nothing here waits for a frame
        // of the editor. The panel is a plain popup, so no caption is ever drawn to move by.
        let grip_response = ui.interact(grip, ui.id().with(("float-grip", salt)), egui::Sense::click_and_drag())
            .on_hover_cursor(egui::CursorIcon::Grab);
        if grip_response.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed()) {
            ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
        }
    });
    // Where the move left the window, adopted once the pointer is up: taken only then, so a place
    // never commands a window that is still being carried.
    if !ctx.input(|i| i.pointer.any_down())
        && let Some((x, y, w, h)) = photocraft_winorder::strip_window_rect(title)
    {
        moved = Some((x, y, w, h));
    }
    // The mover answers in physical pixels; the place is kept in points, the unit the next frame's
    // builder takes.
    if let Some((x, y, w, h)) = moved {
        let scale = ctx.pixels_per_point();
        place[0] = x as f32 / scale;
        place[1] = y as f32 / scale;
        place[2] = w as f32 / scale;
        place[3] = h as f32 / scale;
    }
}
