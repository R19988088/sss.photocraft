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

use super::panel_docking::{FLOAT_SHADOW_MARGIN, float_shadow, float_stroke};
use super::{PhotocraftApp, Tokens, dock, options_bar};

/// The strip along an edge a palette is carried by, in points.
const GRIP: f32 = 13.0;

/// What a dock tab puts around its panel's name, before a character is drawn (craft-ui's
/// `TAB_PADDING`). The card of a panel the rail floats draws its tab with the same padding.
const TAB_PADDING: f32 = 24.0;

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
    // Neither the dock nor the toolbox is a draggable palette in this build (the owner's layout):
    // the dock is always docked and the toolbox is an anchored floating card (left-aligned on the
    // canvas's side edge, vertically centred) drawn by `toolbar::floating_card` after these
    // palettes. A place saved by an earlier build is dropped here. The rail beside the dock does
    // float — its card holds only the panels that are not on screen.
    app.ui.panels.dock_float = None;
    app.ui.panels.toolbar_float = None;
    ensure(app, frame_rect);
    let bounds = frame_rect.shrink(FLOAT_SHADOW_MARGIN);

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
    // panel stands in one place only, and inside this window like every other palette. It wears
    // the dock's own panel chrome — its tab strip, and no title bar — because the rail's icon is
    // what opens and closes it.
    if let Some((mut place, panel)) = app.ui.panels.panel_float.clone() {
        if place[2] <= 0.0 {
            place = [frame_rect.center().x - 160.0, frame_rect.center().y - 230.0, 320.0, 460.0];
        }
        panel_card(app, ui, frame_rect, &mut place, &panel);
        app.ui.panels.panel_float = Some((place, panel));
    }
    // The options bar: its height is the bar's own (the grip is at the left, so it adds no
    // height), its width what its row of controls takes.
    if let Some(mut place) = app.ui.panels.options_float {
        place[3] = options_bar::height_for(pro, narrow).min(bounds.height());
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

    // 横向浮动工具条：画笔 5 个预设槽 + 橡皮 1 槽 + 涂抹 1 槽，与原有各工具选项栏互不影响。
    // Window › Tool Switcher Bar 默认关闭，打开后才显示。
    if app.ui.panels.tool_switcher_bar
        && let Some(mut place) = app.ui.panels.tool_slots_float
    {
        place[3] = crate::tool_slots::HEIGHT.min(bounds.height());
        let used = ctx
            .data(|d| d.get_temp::<f32>(egui::Id::new(("tool-slots-float", "bar-content"))))
            .unwrap_or(place[2]);
        // 内容左右边距 10、右侧留白 2 和左侧把手。
        place[2] = (used + 22.0 + GRIP).clamp(260.0, bounds.width());
        palette(app, ui, frame_rect, "float-tool-slots", &mut place, Handle::Left, |app, ui| {
            crate::tool_slots::bar(app, ui);
        });
        app.ui.panels.tool_slots_float = Some(place);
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
    let bounds = frame_rect.shrink(FLOAT_SHADOW_MARGIN);
    // A palette is as large as the window lets it be: never wider than the surface it lies on.
    let mut size = vec2(place[2], place[3]);
    size.x = size.x.min(bounds.width());
    size.y = size.y.min(bounds.height());
    let mut pos = pos2(place[0], place[1]);
    let rect = Rect::from_min_size(pos, size);
    crate::pointer_guard::mark(&ctx, rect);

    // The same layer and the same pass as the docked panels: a palette is the same panel in another
    // place, not another window and not another layer.
    ui.painter().add(float_shadow(&t).as_shape(rect, 4));
    ui.painter().rect_filled(rect, 4, t.chrome);

    let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
    // A palette's content stays on its card: nothing of it paints past the rounded edge.
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    let full = child.max_rect();
    let grip = match handle {
        Handle::Left => Rect::from_min_size(full.min, vec2(GRIP, full.height())),
        Handle::Top => Rect::from_min_size(full.min, vec2(full.width(), GRIP)),
    };
    // A strip of the card's own colour with three dots, the palette's own pattern.
    child.painter().rect_filled(grip.shrink(2.0), 3, t.dock);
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
    // The hairline is painted after the content, so every floating bar (tool options, rail and
    // the tool switcher) ends with the same complete rounded outline; geometry is unchanged.
    ui.painter().rect_stroke(rect, 4, float_stroke(&t), egui::StrokeKind::Inside);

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

/// One panel the rail brought out, drawn as the dock draws its own panels: a tab strip with the
/// panel's name (and the grip that carries the card) over the panel's body, inside the dock's
/// body margin. There is no title bar and no close button — the rail's icon is the card's switch,
/// so a button beside the name would be a second way to do one thing.
fn panel_card(app: &mut PhotocraftApp, ui: &mut egui::Ui, frame_rect: Rect, place: &mut [f32; 4], panel: &str) {
    let ctx = ui.ctx().clone();
    let t = Tokens::get(&ctx);
    let id = egui::Id::new(("panel-card", panel));
    let bounds = frame_rect.shrink(FLOAT_SHADOW_MARGIN);
    // As large as the window lets it be: never larger than the surface it lies on.
    let mut size = vec2(place[2], place[3]);
    size.x = size.x.min(bounds.width()).max(1.0);
    size.y = size.y.min(bounds.height()).max(1.0);
    let mut pos = pos2(place[0], place[1]);
    let rect = Rect::from_min_size(pos, size);
    crate::pointer_guard::mark(&ctx, rect);

    // The dock's floating frame: the panel's face inside a hairline, over the one palette shadow.
    ui.painter().add(float_shadow(&t).as_shape(rect, 0));
    ui.painter().rect_filled(rect, 0, t.card);
    ui.painter().rect_stroke(rect, 0, float_stroke(&t), egui::StrokeKind::Inside);

    let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
    // The card's content stays on its card: nothing of it paints past the edge.
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    let full = child.max_rect();
    let strip = Rect::from_min_size(full.min, vec2(full.width(), crate::panel_docking::tab_strip_height(t.pro).min(full.height())));
    // A press on the strip carries the card, as a press on the dock's strip carries its group.
    let handle = child
        .interact(strip, id.with("strip"), egui::Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::Grab)
        .on_hover_text(tl!("Drag panels"));

    // The strip's own darker well and, over it, the active tab in the panel's face.
    child.painter().rect_filled(strip, 0, t.dock);
    let name = tl!(crate::panel_docking::panel_label(panel)).to_string();
    let galley = child.painter().layout_no_wrap(name, egui::FontId::proportional(12.0), t.text);
    let tab_w = (galley.size().x + TAB_PADDING).min(strip.width());
    let rtl = crate::direction::is_rtl();
    let tab = if rtl {
        Rect::from_min_size(pos2(strip.right() - tab_w, strip.top()), vec2(tab_w, strip.height()))
    } else {
        Rect::from_min_size(strip.min, vec2(tab_w, strip.height()))
    };
    child.painter().rect_filled(tab, 0, t.card);
    let text_x = if rtl { tab.right() - TAB_PADDING / 2.0 - galley.size().x } else { tab.left() + TAB_PADDING / 2.0 };
    child.painter().galley(pos2(text_x, tab.center().y - galley.size().y / 2.0), galley, t.text);
    // Where the card's chrome landed, for the tests that lock its shape.
    #[cfg(test)]
    ctx.data_mut(|d| d.insert_temp(id.with("chrome"), (rect, strip, tab)));
    // The dock's grip at the strip's other end: the short bar that says the card can be carried.
    let grip = Rect::from_min_size(pos2(if rtl { strip.left() } else { strip.right() - TAB_PADDING }, strip.top()), vec2(TAB_PADDING, strip.height()));
    let bar = 9.0;
    child.painter().line_segment(
        [grip.center() - vec2(bar, 0.0), grip.center() + vec2(bar, 0.0)],
        egui::Stroke::new(2.0, if handle.hovered() || handle.dragged() { t.text } else { t.text_faint }),
    );

    // The panel itself, inside the margin its docked card gives it.
    let body = Rect::from_min_max(pos2(full.left(), strip.bottom()), full.max);
    let mut body_ui = child.new_child(UiBuilder::new().max_rect(body));
    egui::Frame::NONE.inner_margin(crate::widgets::body_margin(t.pro)).show(&mut body_ui, |ui| {
        crate::panel_docking::draw_panel(app, ui, panel);
    });

    if handle.dragged() {
        pos += handle.drag_delta();
    }
    // Inside the area, always: a card is a part of the editor's surface, not a window that could
    // be pushed past its edge.
    pos.x = pos.x.clamp(bounds.left(), (bounds.right() - size.x).max(bounds.left()));
    pos.y = pos.y.clamp(bounds.top(), (bounds.bottom() - size.y).max(bounds.top()));
    place[0] = pos.x;
    place[1] = pos.y;
    place[2] = size.x;
    place[3] = size.y;
}

/// Whether `panel` is the card the rail is holding open.
pub(crate) fn panel_card_open(app: &PhotocraftApp, panel: &str) -> bool {
    app.ui.panels.panel_float.as_ref().is_some_and(|(_, id)| id == panel)
}

/// Open or put away `panel`'s card without touching the dock layout. The D template's Properties
/// panel is never a tab of the dock column there, so the card opens and closes on its own.
pub(crate) fn set_panel_card(app: &mut PhotocraftApp, panel: &str, open: bool) {
    if open {
        if !panel_card_open(app, panel) {
            // Switching to another panel's card keeps the card's place: the new card takes over
            // where the open one sits instead of jumping back to the middle of the window.
            let place = app.ui.panels.panel_float.as_ref().map_or([0.0; 4], |(place, _)| *place);
            app.ui.panels.panel_float = Some((place, panel.to_owned()));
        }
    } else if panel_card_open(app, panel) {
        app.ui.panels.panel_float = None;
    }
}

/// Bring a panel out of the dock column as a card of its own in this window. A second call puts
/// the card away again (the panel stays hidden, as the rail showed it — it does not jump back into
/// the dock column). One panel, one place.
pub fn open_panel(app: &mut PhotocraftApp, panel: &str) {
    if app.ui.panels.panel_float.as_ref().is_some_and(|(_, id)| id == panel) {
        app.ui.panels.panel_float = None;
        return;
    }
    // Switching to another panel's card closes the first card too: the dock column does not
    // regain a panel the rail is holding in a card.
    app.ui.panels.panel_float = None;
    crate::panel_docking::hide_panel(app, panel);
    app.ui.panels.panel_float = Some(([0.0; 4], panel.to_owned()));
}

/// Give every palette a place the first time it floats: the strips beside the window's edge. Their
/// sizes are set from their own metrics as they draw; the values here only seed the place.
/// The toolbox stays docked in this build (the owner's layout: no floating left strip), so it is
/// deliberately not seeded here.
fn ensure(app: &mut PhotocraftApp, main: Rect) {
    if app.ui.panels.rail_float.is_none() && app.ui.panels.rail {
        app.ui.panels.rail_float = Some([main.right() - 34.0, main.top() + 74.0, 28.0, 470.0]);
    }
    if app.ui.panels.options_float.is_none() && app.ui.panels.options_bar {
        app.ui.panels.options_float = Some([main.left() + 64.0, main.top() + 70.0, 620.0, 34.0]);
    }
    // 新横向浮动工具条：默认放在画布上方居中、工具选项栏下方，可拖动；Window 菜单打开后才显示。
    if app.ui.panels.tool_switcher_bar && app.ui.panels.tool_slots_float.is_none() {
        app.ui.panels.tool_slots_float = Some([
            main.center().x - 290.0,
            main.top() + 112.0,
            580.0,
            crate::tool_slots::HEIGHT,
        ]);
    }
}
