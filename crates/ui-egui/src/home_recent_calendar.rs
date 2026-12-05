//! Home screen calendar mode for Recent files, after C3's bookshelf calendar.
//!
//! C3 lays its bookshelf out as a calendar: a seven-column month grid whose cells hold the
//! artwork worked on that day, a "recently modified" row above it, and a year/month timeline
//! rail on the left that jumps between months. Long-pressing a cell opens the artwork as a
//! large preview. PhotoCraft keeps its own right-click menu instead of C3's card menu.
//!
//! The calendar groups the Recent list by each file's local modification date. Grouping and
//! the month index are rebuilt only when the list changes (and at most once a minute, or when
//! the date rolls over), only cells that hold a file ask for a thumbnail, and the large preview
//! decodes one bounded 1024px image per file version on a worker thread.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Datelike, Local, NaiveDate};
use egui::{
    Align2, Color32, ColorImage, CursorIcon, FontId, Id, Rect, Response, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2,
};

use crate::chrome_ui::HomeRecentView;
use crate::home_recent_ui::{self, RecentAction};
use crate::theme::Tokens;
use crate::{PhotocraftApp, icons};

/// Cells in the "recently modified" row above the calendar (C3's limit).
const RECENT_ROW_CELLS: usize = 7;
const CELL_GAP: f32 = 8.0;
const MAX_CELL: f32 = 132.0;
const MIN_CELL: f32 = 46.0;
const CELL_RADIUS: f32 = 10.0;
const LONG_PRESS_SECONDS: f64 = 0.45;
const CLICK_GUARD_SECONDS: f64 = 0.6;
const DATA_REFRESH: Duration = Duration::from_secs(60);
const PREVIEW_MAX_DIM: u32 = 1024;
const PREVIEW_TEXTURE_CACHE: usize = 8;

/// Home calendar state: the month the user picked, the floating day strip, and the large
/// preview. Session-only; the cheap group index lives here too so Home redraws do not re-stat
/// the Recent list on every frame.
#[derive(Default)]
pub(crate) struct State {
    data: Option<Arc<CalendarData>>,
    signature: Option<u64>,
    built_at: Option<Instant>,
    built_today: Option<NaiveDate>,
    /// `None` follows the newest file's month (the "Recent" timeline entry).
    pub(crate) month: Option<(i32, u32)>,
    selected_day: Option<NaiveDate>,
    press: Option<Press>,
    suppress_click_until: f64,
    pub(crate) preview: Option<Preview>,
    strip: Option<Strip>,
    scroll_top: bool,
}

impl State {
    /// The calendar needs the Home content at its top when the timeline picks a month.
    pub(crate) fn take_scroll_top(&mut self) -> bool {
        std::mem::take(&mut self.scroll_top)
    }

    /// Leaving the calendar (List view, a month jump) must not leave a day strip floating.
    pub(crate) fn close_day_strip(&mut self) {
        self.selected_day = None;
        self.strip = None;
    }

    fn refresh(&mut self, recent: &[String]) -> Arc<CalendarData> {
        let today = Local::now().date_naive();
        let signature = recent_signature(recent);
        let stale = self.data.is_none()
            || self.signature != Some(signature)
            || self.built_today != Some(today)
            || self.built_at.is_none_or(|t| t.elapsed() >= DATA_REFRESH);
        if stale {
            self.data = Some(Arc::new(CalendarData::build(recent, today)));
            self.signature = Some(signature);
            self.built_at = Some(Instant::now());
            self.built_today = Some(today);
            // Entries of an open day strip may have been removed from Recent.
            self.strip = None;
            self.selected_day = None;
        }
        Arc::clone(self.data.get_or_insert_with(|| Arc::new(CalendarData::build(recent, today))))
    }
}

#[derive(Clone, Copy)]
struct Press {
    id: Id,
    start: f64,
    pos: egui::Pos2,
    fired: bool,
}

struct Strip {
    date: NaiveDate,
    entries: Vec<String>,
    /// Screen rect of the day cell that opened the strip, used to place it.
    anchor: Rect,
}

/// Recent files grouped by local day, newest first per day, plus the months that hold files.
pub(crate) struct CalendarData {
    pub(crate) days: BTreeMap<NaiveDate, Vec<String>>,
    pub(crate) months: BTreeMap<(i32, u32), usize>,
    pub(crate) years: Vec<i32>,
    pub(crate) latest_month: (i32, u32),
    /// The first [`RECENT_ROW_CELLS`] Recent entries, whether or not their files still exist.
    pub(crate) recent: Vec<String>,
    pub(crate) today: NaiveDate,
}

impl CalendarData {
    fn build(recent: &[String], today: NaiveDate) -> Self {
        let mut days: BTreeMap<NaiveDate, Vec<String>> = BTreeMap::new();
        let mut months: BTreeMap<(i32, u32), usize> = BTreeMap::new();
        for path in recent {
            let Some(date) = file_day(path) else { continue };
            days.entry(date).or_default().push(path.clone());
            *months.entry((date.year(), date.month())).or_default() += 1;
        }
        let latest_month = days.keys().next_back().map(|d| (d.year(), d.month())).unwrap_or((today.year(), today.month()));
        let mut years: Vec<i32> = months.keys().map(|(y, _)| *y).collect();
        years.push(today.year());
        years.sort_unstable();
        years.dedup();
        years.reverse();
        Self { days, months, years, latest_month, recent: recent.iter().take(RECENT_ROW_CELLS).cloned().collect(), today }
    }
}

fn recent_signature(recent: &[String]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    recent.len().hash(&mut h);
    for path in recent {
        path.hash(&mut h);
    }
    h.finish()
}

fn file_day(path: &str) -> Option<NaiveDate> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(DateTime::<Local>::from(modified).date_naive())
}

/// Rebuild the calendar index if the Recent list, the date, or the one-minute refresh time
/// changed, and return this frame's index.
pub(crate) fn refresh(app: &mut PhotocraftApp) -> Arc<CalendarData> {
    let recent = &app.ui.recent_files;
    app.home_calendar.refresh(recent)
}

fn cell_size(width: f32) -> f32 {
    ((width - CELL_GAP * 6.0) / 7.0).clamp(MIN_CELL, MAX_CELL)
}

/// The year/month timeline on the left of the Home screen, after C3's rail: "Recent" first,
/// then years with their months. Months without files are dim and do nothing; a click picks
/// that month, switches back to the calendar and scrolls it to the top.
pub(crate) fn rail(app: &mut PhotocraftApp, ui: &mut Ui, width: f32, data: &CalendarData) {
    let t = Tokens::get(ui.ctx());
    if data.months.is_empty() {
        ui.add_space(8.0);
        ui.label(egui::RichText::new(tl!("No recent files")).size(11.0).color(t.text_faint));
        return;
    }

    let selected = app.home_calendar.month;
    let mut pick: Option<Option<(i32, u32)>> = None;

    egui::ScrollArea::vertical().id_salt("home_timeline").max_height((ui.available_height() - 130.0).max(100.0)).auto_shrink([false, true]).show(ui, |ui| {
        let recent_resp = rail_item(ui, &t, width, 26.0, tl!("Recent"), crate::theme::semibold(12.5), selected.is_none(), true, 0.0);
        if recent_resp.clicked() {
            pick = Some(None);
        }
        ui.add_space(6.0);

        for &year in &data.years {
            let has_files = data.months.keys().any(|(y, _)| *y == year);
            let year_resp = rail_item(ui, &t, width, 22.0, &year.to_string(), crate::theme::semibold(11.5), false, has_files, 2.0);
            let year_resp = if has_files { year_resp.on_hover_cursor(CursorIcon::PointingHand) } else { year_resp };
            if year_resp.clicked()
                && let Some(month) = (1..=12).rev().find(|m| data.months.contains_key(&(year, *m)))
            {
                pick = Some(Some((year, month)));
            }

            for month in 1..=12u32 {
                let count = data.months.get(&(year, month)).copied().unwrap_or(0);
                let is_selected = selected == Some((year, month));
                let resp = rail_item(ui, &t, width, 22.0, &month.to_string(), FontId::proportional(11.5), is_selected, count > 0, 14.0);
                let label = month_title(crate::i18n::current().code(), year, month);
                let tip = if count > 0 { format!("{label} · {count}") } else { label };
                let resp = resp.on_hover_text(tip).on_hover_cursor(if count > 0 { CursorIcon::PointingHand } else { CursorIcon::Default });
                if resp.clicked() && count > 0 {
                    pick = Some(Some((year, month)));
                }
            }
            ui.add_space(8.0);
        }
    });

    if let Some(pick) = pick {
        app.home_calendar.month = pick;
        app.home_calendar.selected_day = None;
        app.home_calendar.strip = None;
        app.home_calendar.scroll_top = true;
        app.ui.chrome.home_recent_view = HomeRecentView::Calendar;
        ui.ctx().request_repaint();
    }
}

#[allow(clippy::too_many_arguments)]
fn rail_item(ui: &mut Ui, t: &Tokens, width: f32, height: f32, label: &str, font: FontId, selected: bool, enabled: bool, indent: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), if enabled { Sense::click() } else { Sense::hover() });
    if resp.hovered() && enabled && !selected {
        ui.painter().rect_filled(rect.shrink2(vec2(2.0, 2.0)), 3.0, t.hover);
    }
    if selected {
        ui.painter().rect_filled(Rect::from_min_size(pos2(rect.left() + 2.0, rect.top() + 5.0), vec2(4.0, rect.height() - 10.0)), 2.0, t.accent);
    }
    let color = if !enabled {
        Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), 70)
    } else if selected {
        t.text
    } else if indent >= 14.0 {
        t.text_dim
    } else {
        t.text
    };
    ui.painter().text(pos2(rect.left() + 4.0 + indent, rect.center().y), Align2::LEFT_CENTER, label, font, color);
    resp
}

/// Render the calendar (or the "Recent" row and month grid); returns an Open/Remove/Clear
/// action for the caller to run after the Home screen's borrow of `app` ends.
pub(crate) fn show_calendar(app: &mut PhotocraftApp, ui: &mut Ui, width: f32, data: &CalendarData) -> Option<RecentAction> {
    let mut state = std::mem::take(&mut app.home_calendar);
    let action = draw_calendar(app, ui, width, data, &mut state);
    app.home_calendar = state;
    action
}

fn draw_calendar(app: &PhotocraftApp, ui: &mut Ui, width: f32, data: &CalendarData, state: &mut State) -> Option<RecentAction> {
    let t = Tokens::get(ui.ctx());
    let lang = crate::i18n::current();
    let month = state.month.unwrap_or(data.latest_month);
    let (year, month_no) = month;
    let first = NaiveDate::from_ymd_opt(year, month_no, 1)?;

    let cell = cell_size(width);
    let grid_w = 7.0 * cell + 6.0 * CELL_GAP;
    let mut action = None;

    // ── Recently modified row ────────────────────────────────────────────────────────────
    let (row_rect, _) = ui.allocate_exact_size(vec2(width, cell), Sense::hover());
    let row_x = row_rect.left() + ((width - grid_w) / 2.0).max(0.0);
    for (i, path) in data.recent.iter().enumerate() {
        let rect = Rect::from_min_size(pos2(row_x + i as f32 * (cell + CELL_GAP), row_rect.top()), Vec2::splat(cell));
        let resp = ui.interact(rect, ui.scope_id().with(("home_recent_cell", i)), Sense::click());
        let name = crate::file_open::display_name(path);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
        let resp = resp.on_hover_text(path).on_hover_cursor(CursorIcon::PointingHand);

        paint_recent_cell(ui, rect, resp.hovered(), path, app, &t);
        match gesture(ui, state, &resp) {
            Some(Gesture::Long) => open_preview(ui, state, vec![path.clone()], 0, String::new()),
            Some(Gesture::Click) => action = Some(RecentAction::Open(path.clone())),
            None => {}
        }
        recent_context_menu(&resp, path, &mut action);
    }

    ui.add_space(26.0);

    // ── Month title and weekday header ──────────────────────────────────────────────────
    let (title_rect, _) = ui.allocate_exact_size(vec2(width, 26.0), Sense::hover());
    let title = month_title(lang.code(), year, month_no);
    ui.painter().text(pos2(title_rect.left(), title_rect.center().y), Align2::LEFT_CENTER, &title, crate::theme::semibold(18.0), t.text);

    let (week_rect, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
    let weekday = weekday_symbols(lang.code());
    for (i, symbol) in weekday.iter().enumerate() {
        let cx = row_x + i as f32 * (cell + CELL_GAP) + cell / 2.0;
        ui.painter().text(pos2(cx, week_rect.center().y), Align2::CENTER_CENTER, *symbol, crate::theme::semibold(11.0), t.text_dim);
    }
    ui.add_space(6.0);

    // ── Day grid ─────────────────────────────────────────────────────────────────────────
    let leading = first.weekday().num_days_from_sunday() as usize;
    let days = days_in_month(year, month_no);
    let rows = (leading + days as usize).div_ceil(7);
    let (grid_rect, _) = ui.allocate_exact_size(vec2(width, rows as f32 * cell + (rows.saturating_sub(1)) as f32 * CELL_GAP), Sense::hover());

    for idx in 0..rows * 7 {
        let day = idx as i64 - leading as i64 + 1;
        if day < 1 || day > days as i64 {
            continue;
        }
        let Some(date) = NaiveDate::from_ymd_opt(year, month_no, day as u32) else { continue };
        let rect =
            Rect::from_min_size(pos2(row_x + (idx % 7) as f32 * (cell + CELL_GAP), grid_rect.top() + (idx / 7) as f32 * (cell + CELL_GAP)), Vec2::splat(cell));
        let files = data.days.get(&date);
        draw_day(ui, rect, date, files, data, app, state, &t, &mut action);
    }

    ui.add_space(18.0);
    if !ui.input(|i| i.pointer.primary_down()) {
        state.press = None;
    }
    draw_strip(app, ui, state, &t, &mut action);
    action
}

fn cell_border_color(t: &Tokens) -> Color32 {
    Color32::from_rgba_unmultiplied(t.card_border.r(), t.card_border.g(), t.card_border.b(), 107)
}

#[allow(clippy::too_many_arguments)]
fn draw_day(
    ui: &mut Ui,
    rect: Rect,
    date: NaiveDate,
    files: Option<&Vec<String>>,
    data: &CalendarData,
    app: &PhotocraftApp,
    state: &mut State,
    t: &Tokens,
    action: &mut Option<RecentAction>,
) {
    let is_today = date == data.today;
    let selected = state.selected_day == Some(date);
    let painter = ui.painter().clone();
    painter.rect_filled(rect, CELL_RADIUS, Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), 10));

    let day = date.day().to_string();
    let has_files = files.is_some_and(|f| !f.is_empty());

    if let Some(files) = files.filter(|f| !f.is_empty()) {
        let cover = &files[0];
        let thumb = home_recent_ui::get_or_load_thumbnail(app, ui.ctx(), cover);
        paint_cover(ui, rect, thumb.as_ref(), t);
        paint_day_number(&painter, rect, &day, has_files, t);
        if files.len() > 1 {
            paint_stack(ui, rect, thumb.as_ref(), files.len());
        }

        let resp = ui.interact(rect, ui.scope_id().with(("home_day", date)), Sense::click());
        let label = day_caption(crate::i18n::current().code(), date);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        let resp = resp.on_hover_text(&label).on_hover_cursor(CursorIcon::PointingHand);
        if !resp.hovered() && !is_today && !selected {
            painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0, cell_border_color(t)), StrokeKind::Inside);
        }
        if resp.hovered() {
            painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0, t.accent), StrokeKind::Inside);
        }
        if is_today {
            painter.rect_stroke(rect.shrink(2.0), CELL_RADIUS - 2.0, Stroke::new(1.6, t.accent), StrokeKind::Inside);
        }
        if selected {
            painter.rect_stroke(rect.shrink(1.0), CELL_RADIUS - 1.0, Stroke::new(1.6, t.accent), StrokeKind::Inside);
        }

        match gesture(ui, state, &resp) {
            Some(Gesture::Long) => open_preview(ui, state, files.clone(), 0, label),
            Some(Gesture::Click) => {
                if files.len() == 1 {
                    *action = Some(RecentAction::Open(files[0].clone()));
                } else {
                    state.selected_day = Some(date);
                    state.strip = Some(Strip { date, entries: files.clone(), anchor: rect });
                }
            }
            None => {}
        }
        day_context_menu(&resp, files, action);
    } else {
        paint_day_number(&painter, rect, &day, false, t);
        if is_today {
            painter.rect_stroke(rect.shrink(1.0), CELL_RADIUS - 1.0, Stroke::new(1.2, t.accent), StrokeKind::Inside);
        } else {
            painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0, cell_border_color(t)), StrokeKind::Inside);
        }
    }
}

fn day_context_menu(resp: &Response, files: &[String], action: &mut Option<RecentAction>) {
    let path = files[0].clone();
    resp.context_menu(|ui| {
        if ui.button(tl!("Remove from Recent")).clicked() {
            *action = Some(RecentAction::Remove(path.clone()));
            ui.close();
        }
        if ui.button(tl!("Clear Recent Files")).clicked() {
            *action = Some(RecentAction::Clear);
            ui.close();
        }
    });
}

fn recent_context_menu(resp: &Response, path: &str, action: &mut Option<RecentAction>) {
    let path = path.to_string();
    resp.context_menu(|ui| {
        if ui.button(tl!("Remove from Recent")).clicked() {
            *action = Some(RecentAction::Remove(path.clone()));
            ui.close();
        }
        if ui.button(tl!("Clear Recent Files")).clicked() {
            *action = Some(RecentAction::Clear);
            ui.close();
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gesture {
    Click,
    Long,
}

/// Recognize a mouse press-and-hold of [`LONG_PRESS_SECONDS`] (or a long touch) as a preview
/// request, and an ordinary click as an open request. Asking for one repaint just after the
/// threshold lets the preview appear while the button is still down, without polling frames.
fn gesture(ui: &Ui, state: &mut State, resp: &Response) -> Option<Gesture> {
    let now = ui.input(|i| i.time);
    if resp.hovered() && ui.input(|i| i.pointer.primary_pressed()) {
        let pos = ui.input(|i| i.pointer.interact_pos()).unwrap_or_default();
        state.press = Some(Press { id: resp.id, start: now, pos, fired: false });
        // One wake-up just after the threshold; no per-frame polling while the button is held.
        ui.ctx().request_repaint_after(Duration::from_secs_f64(LONG_PRESS_SECONDS + 0.01));
    }
    if let Some(mut press) = state.press
        && press.id == resp.id
        && !press.fired
    {
        // A press that turned into a drag (scroll, marquee) is not a long press.
        let moved = ui.input(|i| i.pointer.interact_pos()).is_some_and(|pos| pos.distance(press.pos) > 6.0);
        if moved {
            state.press = None;
            return None;
        }
        if resp.is_pointer_button_down_on() && now - press.start >= LONG_PRESS_SECONDS {
            press.fired = true;
            state.press = Some(press);
            ui.ctx().request_repaint();
            return Some(Gesture::Long);
        }
    }
    if resp.long_touched() {
        return Some(Gesture::Long);
    }
    if resp.clicked() {
        if state.press.is_some_and(|p| p.id == resp.id && p.fired) || now < state.suppress_click_until {
            return None;
        }
        return Some(Gesture::Click);
    }
    None
}

fn open_preview(ui: &Ui, state: &mut State, paths: Vec<String>, index: usize, caption: String) {
    state.suppress_click_until = ui.input(|i| i.time) + CLICK_GUARD_SECONDS;
    state.preview = Some(Preview::new(paths, index, caption));
    state.strip = None;
    state.press = None;
}

fn paint_recent_cell(ui: &mut Ui, rect: Rect, hovered: bool, path: &str, app: &PhotocraftApp, t: &Tokens) {
    let painter = ui.painter().clone();
    painter.rect_filled(rect, CELL_RADIUS, Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), 10));
    let thumb = home_recent_ui::get_or_load_thumbnail(app, ui.ctx(), path);
    paint_cover(ui, rect, thumb.as_ref(), t);
    if !hovered {
        painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0, cell_border_color(t)), StrokeKind::Inside);
    }
    if hovered {
        painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0, t.accent), StrokeKind::Inside);
    }
    // A small clock badge marks the recently modified row, as C3's calendar does.
    let badge = Rect::from_min_size(rect.min + vec2(6.0, 6.0), vec2(20.0, 16.0));
    painter.rect_filled(badge, 4.0, Color32::from_black_alpha(170));
    icons::paint(ui, badge, "clock", 10.0, Color32::WHITE);
}

fn paint_cover(ui: &mut Ui, rect: Rect, thumb: Option<&TextureHandle>, t: &Tokens) {
    let painter = ui.painter().clone();
    if let Some(tex) = thumb {
        let size = tex.size_vec2();
        if size.x > 0.0 && size.y > 0.0 {
            egui::Image::new(egui::load::SizedTexture::new(tex.id(), size)).uv(cover_uv(size, rect)).corner_radius(CELL_RADIUS).paint_at(ui, rect);
            return;
        }
    }
    painter.rect_filled(rect, CELL_RADIUS, Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), 18));
    let box_rect = Rect::from_center_size(rect.center(), vec2(26.0, 26.0));
    icons::paint(ui, box_rect, "file", 22.0, Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), 110));
}

fn paint_day_number(painter: &egui::Painter, rect: Rect, day: &str, on_image: bool, t: &Tokens) {
    if on_image {
        let galley = painter.layout_no_wrap(day.to_owned(), crate::theme::semibold(11.0), Color32::WHITE);
        let pad = vec2(5.0, 2.0);
        let bg = Rect::from_min_size(rect.min + vec2(6.0, 6.0), galley.size() + pad * 2.0);
        painter.rect_filled(bg, bg.height() / 2.0, Color32::from_black_alpha(165));
        painter.galley(bg.min + pad, galley, Color32::WHITE);
    } else {
        painter.text(
            rect.min + vec2(9.0, 8.0),
            Align2::LEFT_TOP,
            day,
            crate::theme::semibold(10.5),
            Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), 110),
        );
    }
}

/// Right-hand slivers for a day with several files: the cover plus up to two stacked bands,
/// all cut from the same thumbnail so no extra images are decoded.
fn paint_stack(ui: &mut Ui, rect: Rect, thumb: Option<&TextureHandle>, count: usize) {
    let Some(tex) = thumb else { return };
    let size = tex.size_vec2();
    if size.x <= 0.0 || size.y <= 0.0 {
        return;
    }
    let painter = ui.painter().clone();
    let uv = cover_uv(size, rect);
    let bands = (count - 1).min(2);
    let band_w = rect.width() * 0.30;
    let weights: &[f32] = if bands == 1 { &[1.0] } else { &[0.56, 0.44] };
    let mut x = rect.right() - band_w;
    for (i, weight) in weights.iter().enumerate().take(bands) {
        let w = band_w * weight;
        let band = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
        let tint = if i == 0 { Color32::from_gray(198) } else { Color32::from_gray(176) };
        painter.image(tex.id(), band, uv, tint);
        painter.line_segment([pos2(band.left(), rect.top()), pos2(band.left(), rect.bottom())], Stroke::new(1.0, Color32::from_black_alpha(70)));
        x += w;
    }
    if count > 2 {
        let label = count.to_string();
        let galley = painter.layout_no_wrap(label.clone(), crate::theme::semibold(10.0), Color32::WHITE);
        let pad = vec2(4.0, 1.5);
        let bg = Rect::from_min_size(
            pos2(rect.right() - galley.size().x - pad.x * 2.0 - 5.0, rect.bottom() - galley.size().y - pad.y * 2.0 - 5.0),
            galley.size() + pad * 2.0,
        );
        painter.rect_filled(bg, bg.height() / 2.0, Color32::from_black_alpha(180));
        painter.galley(bg.min + pad, galley, Color32::WHITE);
    }
}

fn cover_uv(size: Vec2, rect: Rect) -> Rect {
    if size.x <= 0.0 || size.y <= 0.0 {
        return Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    }
    let tex_aspect = size.x / size.y;
    let box_aspect = rect.width() / rect.height().max(1.0);
    if tex_aspect > box_aspect {
        let visible = (box_aspect / tex_aspect).clamp(0.0, 1.0);
        let x0 = (1.0 - visible) / 2.0;
        Rect::from_min_max(pos2(x0, 0.0), pos2(x0 + visible, 1.0))
    } else {
        let visible = (tex_aspect / box_aspect).clamp(0.0, 1.0);
        let y0 = (1.0 - visible) / 2.0;
        Rect::from_min_max(pos2(0.0, y0), pos2(1.0, y0 + visible))
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

fn weekday_symbols(code: &str) -> [&'static str; 7] {
    if code.starts_with("zh") {
        ["日", "一", "二", "三", "四", "五", "六"]
    } else if code.starts_with("ja") {
        ["日", "月", "火", "水", "木", "金", "土"]
    } else {
        ["S", "M", "T", "W", "T", "F", "S"]
    }
}

const EN_MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

fn month_title(code: &str, year: i32, month: u32) -> String {
    if code.starts_with("zh") || code.starts_with("ja") { format!("{year}年{month}月") } else { format!("{} {year}", EN_MONTHS[(month - 1) as usize]) }
}

fn day_caption(code: &str, date: NaiveDate) -> String {
    if code.starts_with("zh") || code.starts_with("ja") {
        format!("{}年{}月{}日", date.year(), date.month(), date.day())
    } else {
        format!("{} {}, {}", EN_MONTHS[(date.month() - 1) as usize], date.day(), date.year())
    }
}

// ── Floating day strip ───────────────────────────────────────────────────────────────────

fn draw_strip(app: &PhotocraftApp, ui: &mut Ui, state: &mut State, t: &Tokens, action: &mut Option<RecentAction>) {
    if state.preview.is_some() {
        state.strip = None;
        return;
    }
    let Some(strip) = state.strip.take() else { return };
    let ctx = ui.ctx().clone();
    let view = ui.clip_rect();
    if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        state.selected_day = None;
        return;
    }

    let n = strip.entries.len().max(1);
    let item_w = 92.0;
    let panel_w = (n as f32 * item_w + (n as f32 - 1.0) * 8.0 + 20.0).min(view.width() - 16.0);
    let panel_h = 148.0;
    let x = (strip.anchor.center().x - panel_w / 2.0).clamp(view.left() + 8.0, (view.right() - panel_w - 8.0).max(view.left() + 8.0));
    let mut y = strip.anchor.bottom() + 8.0;
    if y + panel_h > view.bottom() - 8.0 {
        y = (strip.anchor.top() - panel_h - 8.0).max(view.top() + 8.0);
    }

    let mut close = false;
    let mut open: Option<String> = None;
    let mut preview: Option<usize> = None;

    // Clicking anywhere outside the strip closes it without reaching the calendar below.
    egui::Area::new(Id::unique("home_day_strip_backdrop")).order(egui::Order::Middle).fixed_pos(view.min).show(&ctx, |ui| {
        let (rect, resp) = ui.allocate_exact_size(view.size(), Sense::click());
        if resp.clicked() && !Rect::from_min_size(pos2(x, y), vec2(panel_w, panel_h)).contains(resp.interact_pointer_pos().unwrap_or(rect.min)) {
            close = true;
        }
    });
    if close {
        state.selected_day = None;
        return;
    }

    let panel_rect = Rect::from_min_size(pos2(x, y), vec2(panel_w, panel_h));
    egui::Area::new(Id::unique("home_day_strip")).order(egui::Order::Foreground).fixed_pos(panel_rect.min).show(&ctx, |ui| {
        ui.set_min_size(panel_rect.size());
        let painter = ui.painter().clone();
        painter.rect_filled(panel_rect.expand(6.0), 16.0, Color32::from_black_alpha(60));
        painter.rect_filled(panel_rect, 12.0, t.card);
        painter.rect_stroke(panel_rect, 12.0, Stroke::new(1.0, t.card_border), StrokeKind::Inside);

        let header = day_caption(crate::i18n::current().code(), strip.date);
        painter.text(pos2(panel_rect.left() + 10.0, panel_rect.top() + 14.0), Align2::LEFT_TOP, &header, crate::theme::semibold(11.5), t.text_dim);
        let count = strip.entries.len();
        painter.text(
            pos2(panel_rect.left() + 10.0 + 150.0, panel_rect.top() + 14.0),
            Align2::LEFT_TOP,
            count.to_string(),
            FontId::proportional(11.0),
            t.text_faint,
        );

        let close_rect = Rect::from_min_size(pos2(panel_rect.right() - 26.0, panel_rect.top() + 6.0), vec2(20.0, 20.0));
        let close_resp = ui.interact(close_rect, ui.scope_id().with("strip_close"), Sense::click());
        close_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tl!("Close preview")));
        icons::paint(ui, close_rect, "x", 12.0, if close_resp.hovered() { t.text } else { t.text_dim });
        if close_resp.clicked() {
            close = true;
        }

        let items_top = panel_rect.top() + 30.0;
        let mut xx = panel_rect.left() + 10.0;
        for (i, path) in strip.entries.iter().enumerate().take(8) {
            let item = Rect::from_min_size(pos2(xx, items_top), vec2(item_w, 108.0));
            if item.right() > panel_rect.right() - 8.0 {
                break;
            }
            let painter = ui.painter().clone();
            painter.rect_filled(Rect::from_min_size(item.min, vec2(item_w, 82.0)), 8.0, t.field);
            let thumb = home_recent_ui::get_or_load_thumbnail(app, ui.ctx(), path);
            paint_cover(ui, Rect::from_min_size(item.min, vec2(item_w, 82.0)), thumb.as_ref(), t);

            let name = crate::file_open::display_name(path);
            let galley = crate::tab_strip::elided(ui, &name, FontId::proportional(10.5), t.text, item_w);
            ui.painter().galley(pos2(item.left(), item.top() + 86.0), galley, t.text);

            let resp = ui.interact(item, ui.scope_id().with(("strip_item", i)), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
            let resp = resp.on_hover_text(path).on_hover_cursor(CursorIcon::PointingHand);
            match gesture(ui, state, &resp) {
                Some(Gesture::Long) => preview = Some(i),
                Some(Gesture::Click) => open = Some(path.clone()),
                None => {}
            }
            recent_context_menu(&resp, path, action);
            xx += item_w + 8.0;
        }
    });

    if close {
        state.selected_day = None;
        state.strip = None;
        state.press = None;
        return;
    }
    if let Some(i) = preview {
        open_preview(ui, state, strip.entries.clone(), i, day_caption(crate::i18n::current().code(), strip.date));
        state.press = None;
        return;
    }
    if let Some(path) = open {
        *action = Some(RecentAction::Open(path));
        state.selected_day = None;
        state.press = None;
        return;
    }
    state.strip = Some(strip);
}

// ── Large preview ───────────────────────────────────────────────────────────────────────

pub(crate) struct Preview {
    paths: Vec<String>,
    index: usize,
    caption: String,
    textures: std::collections::HashMap<String, PreviewTexture>,
    /// Disk keys are stat'ed once per preview session, not once per frame.
    keys: std::collections::HashMap<String, PreviewKey>,
    /// Files that failed to decode at this key, so a corrupt file is not retried every frame.
    failed: std::collections::HashMap<String, PreviewKey>,
    pending: Option<PendingPreview>,
}

struct PreviewTexture {
    key: PreviewKey,
    texture: TextureHandle,
    used: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewKey {
    OpenDoc(u64),
    Disk(Option<SystemTime>, u64),
}

struct PendingPreview {
    path: String,
    key: PreviewKey,
    slot: Arc<Mutex<PendingResult>>,
}

struct PendingResult {
    done: bool,
    image: Option<ColorImage>,
}

impl Preview {
    fn new(paths: Vec<String>, index: usize, caption: String) -> Self {
        let index = index.min(paths.len().saturating_sub(1));
        Self {
            paths,
            index,
            caption,
            textures: std::collections::HashMap::new(),
            keys: std::collections::HashMap::new(),
            failed: std::collections::HashMap::new(),
            pending: None,
        }
    }
}

fn preview_key(app: &PhotocraftApp, path: &str, cached: Option<PreviewKey>) -> Option<PreviewKey> {
    if let Some(st) = app.session.documents().iter().find(|d| d.path.as_deref().is_some_and(|p| home_recent_ui::paths_match(p, path))) {
        return Some(PreviewKey::OpenDoc(st.revision));
    }
    if let Some(key @ PreviewKey::Disk(..)) = cached {
        return Some(key);
    }
    let meta = std::fs::metadata(path).ok()?;
    Some(PreviewKey::Disk(meta.modified().ok(), meta.len()))
}

fn preview_texture(app: &PhotocraftApp, ctx: &egui::Context, preview: &mut Preview, path: &str) -> Option<TextureHandle> {
    let opts = TextureOptions {
        magnification: egui::TextureFilter::Linear,
        minification: egui::TextureFilter::Linear,
        wrap_mode: egui::TextureWrapMode::ClampToEdge,
        mipmap_mode: Some(egui::TextureFilter::Linear),
    };
    let key = preview_key(app, path, preview.keys.get(path).copied())?;
    preview.keys.insert(path.to_owned(), key);
    if preview.failed.get(path).is_some_and(|k| *k != key) {
        preview.failed.remove(path);
    }

    if let Some(entry) = preview.textures.get_mut(path) {
        if entry.key == key {
            entry.used = Instant::now();
            return Some(entry.texture.clone());
        }
        preview.textures.remove(path);
    }
    if preview.failed.get(path) == Some(&key) {
        return None;
    }

    // Finish the one worker first; it may belong to another file, which we cache for later.
    if let Some(pending) = preview.pending.take() {
        let (done, image) = {
            let mut slot = pending.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            (slot.done, if slot.done { slot.image.take() } else { None })
        };
        if done {
            if let Some(image) = image {
                let texture = ctx.load_texture(format!("home_preview_{}", pending.path), image, opts);
                preview.textures.insert(pending.path.clone(), PreviewTexture { key: pending.key, texture, used: Instant::now() });
            } else {
                preview.failed.insert(pending.path.clone(), pending.key);
            }
            trim_preview_textures(preview);
        } else {
            preview.pending = Some(pending);
        }
    }
    if let Some(entry) = preview.textures.get_mut(path) {
        if entry.key == key {
            entry.used = Instant::now();
            return Some(entry.texture.clone());
        }
    }
    if preview.failed.get(path) == Some(&key) {
        return None;
    }

    // Open documents compose on this thread, once per revision; they have no file to decode.
    if matches!(key, PreviewKey::OpenDoc(_))
        && let Some(st) = app.session.documents().iter().find(|d| d.path.as_deref().is_some_and(|p| home_recent_ui::paths_match(p, path)))
    {
        let rgba = photocraft_compose::thumbnail(&st.doc, PREVIEW_MAX_DIM);
        let image = ColorImage::from_rgba_unmultiplied([rgba.width as usize, rgba.height as usize], &rgba.pixels);
        let texture = ctx.load_texture(format!("home_preview_{path}"), image, opts);
        preview.textures.insert(path.to_owned(), PreviewTexture { key, texture: texture.clone(), used: Instant::now() });
        trim_preview_textures(preview);
        return Some(texture);
    }

    // One bounded background decode at a time: quick arrow-key flipping cannot spawn a decode
    // per file. The 256px thumbnail stays visible until the sharper image lands.
    #[cfg(not(target_arch = "wasm32"))]
    if preview.pending.is_none()
        && let PreviewKey::Disk(modified, len) = key
    {
        let slot = Arc::new(Mutex::new(PendingResult { done: false, image: None }));
        let worker_slot = Arc::clone(&slot);
        let path_owned = path.to_owned();
        let ctx_worker = ctx.clone();
        std::thread::spawn(move || {
            let image = std::panic::catch_unwind(|| home_recent_ui::load_preview_image_bounded(&path_owned, len)).ok().flatten();
            if let Ok(mut slot) = worker_slot.lock() {
                slot.image = image;
                slot.done = true;
            }
            ctx_worker.request_repaint();
        });
        preview.pending = Some(PendingPreview { path: path.to_owned(), key: PreviewKey::Disk(modified, len), slot });
    }
    None
}

fn trim_preview_textures(preview: &mut Preview) {
    while preview.textures.len() > PREVIEW_TEXTURE_CACHE {
        let Some(oldest) = preview.textures.iter().min_by_key(|(_, e)| e.used).map(|(p, _)| p.clone()) else { break };
        preview.textures.remove(&oldest);
    }
}

/// Draw the long-press preview over the whole window, C3's "large image" mode without its card
/// menu: click the image opens the file, arrows step through that day's files, Esc closes.
pub(crate) fn show_preview(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let Some(mut preview) = app.home_calendar.preview.take() else { return };
    let mut step = 0i32;
    let mut close = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let mut open = false;
    let mut remove = false;
    let mut clear = false;

    if preview.paths.len() > 1 {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight)) {
            step = 1;
        }
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft)) {
            step = -1;
        }
    }

    let path = preview.paths.get(preview.index).cloned().unwrap_or_default();
    let high_res = preview_texture(app, ctx, &mut preview, &path);
    let thumb = home_recent_ui::get_or_load_thumbnail(app, ctx, &path);
    let texture = high_res.or(thumb);
    let index = preview.index;
    let total = preview.paths.len();
    let caption = preview.caption.clone();
    let file_name = crate::file_open::display_name(&path);

    if !close {
        let screen = ctx.content_rect();
        egui::Area::new(Id::unique("home_large_preview")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            let (bg_rect, bg_resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            let painter = ui.painter().clone();
            painter.rect_filled(bg_rect, 0.0, Color32::from_black_alpha(198));

            let tex_size = texture.as_ref().map(|t| t.size_vec2()).filter(|s| s.x > 0.0 && s.y > 0.0).unwrap_or(vec2(320.0, 220.0));
            let fitted = fit_size(tex_size, vec2(screen.width() * 0.72, screen.height() * 0.62));
            let image_rect = Rect::from_center_size(screen.center() + vec2(0.0, -6.0), fitted);
            let tray = image_rect.expand(10.0);
            painter.rect_filled(tray.expand(10.0), 22.0, Color32::from_black_alpha(42));
            painter.rect_filled(tray, 16.0, Color32::from_black_alpha(235));
            painter.rect_stroke(tray, 16.0, Stroke::new(1.0, Color32::from_white_alpha(18)), StrokeKind::Inside);

            if let Some(tex) = &texture {
                painter.image(tex.id(), image_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            } else {
                let icon_box = Rect::from_center_size(image_rect.center(), vec2(44.0, 44.0));
                icons::paint(ui, icon_box, "file", 36.0, Color32::from_white_alpha(120));
            }

            let image_resp = ui.interact(image_rect, ui.scope_id().with("preview_image"), Sense::click());
            image_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &file_name));
            let image_resp = image_resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(&path);
            if image_resp.clicked() {
                open = true;
            }
            image_resp.context_menu(|ui| {
                if ui.button(tl!("Remove from Recent")).clicked() {
                    remove = true;
                    ui.close();
                }
                if ui.button(tl!("Clear Recent Files")).clicked() {
                    clear = true;
                    ui.close();
                }
            });

            if total > 1 {
                for side in [-1i32, 1] {
                    let center = pos2(image_rect.center().x + side as f32 * (image_rect.width() / 2.0 + 34.0), image_rect.center().y);
                    let circle_rect = Rect::from_center_size(center, vec2(34.0, 34.0));
                    let resp = ui.interact(circle_rect, ui.scope_id().with(("preview_step", side)), Sense::click());
                    painter.circle_filled(center, 17.0, if resp.hovered() { Color32::from_white_alpha(70) } else { Color32::from_black_alpha(150) });
                    icons::paint(ui, circle_rect, if side < 0 { "chevron-left" } else { "chevron-right" }, 16.0, Color32::WHITE);
                    if resp.clicked() {
                        step = side;
                    }
                }
            }

            let date_line = if total > 1 { format!("{caption} · {} / {total}", index + 1) } else { caption.clone() };
            if !date_line.is_empty() {
                painter.text(
                    pos2(image_rect.center().x, image_rect.top() - 34.0),
                    Align2::CENTER_CENTER,
                    date_line,
                    FontId::proportional(12.5),
                    Color32::from_white_alpha(190),
                );
            }
            painter.text(
                pos2(image_rect.center().x, image_rect.bottom() + 22.0),
                Align2::CENTER_CENTER,
                &file_name,
                crate::theme::semibold(15.0),
                Color32::WHITE,
            );
            painter.text(
                pos2(screen.center().x, screen.bottom() - 24.0),
                Align2::CENTER_CENTER,
                tl!("Esc or click outside to close"),
                FontId::proportional(11.0),
                Color32::from_white_alpha(120),
            );

            if close || (bg_resp.clicked()) {
                close = true;
            }
        });
    }

    if step != 0 && total > 1 {
        preview.index = ((preview.index as i32 + step).rem_euclid(total as i32)) as usize;
        ctx.request_repaint();
        close = false;
    }
    if open {
        let action = RecentAction::Open(path.clone());
        app.home_calendar.preview = None;
        home_recent_ui::apply_recent_action(app, action);
        return;
    }
    if remove {
        app.home_calendar.preview = None;
        home_recent_ui::apply_recent_action(app, RecentAction::Remove(path.clone()));
        return;
    }
    if clear {
        app.home_calendar.preview = None;
        home_recent_ui::apply_recent_action(app, RecentAction::Clear);
        return;
    }
    if !close {
        app.home_calendar.preview = Some(preview);
    }
}

fn fit_size(size: Vec2, bounds: Vec2) -> Vec2 {
    if size.x <= 0.0 || size.y <= 0.0 {
        return bounds;
    }
    let scale = (bounds.x / size.x).min(bounds.y / size.y);
    size * scale.max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::Queryable;

    #[test]
    fn month_grid_is_sunday_first_and_has_every_day() {
        assert_eq!(days_in_month(2026, 12), 31);
        assert_eq!(days_in_month(2028, 2), 29, "leap February");
        assert_eq!(days_in_month(2026, 2), 28);
        let first = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        assert_eq!(first.weekday().num_days_from_sunday(), 2, "1 Dec 2026 is a Tuesday");
    }

    #[test]
    fn day_cells_follow_the_first_weekday() {
        let first = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let leading = first.weekday().num_days_from_sunday() as usize;
        let days = days_in_month(2026, 12) as usize;
        assert_eq!((leading + days).div_ceil(7), 5);
    }

    #[test]
    fn month_and_day_titles_localize() {
        assert_eq!(month_title("zh-hans", 2026, 12), "2026年12月");
        assert_eq!(month_title("en", 2026, 12), "December 2026");
        let d = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        assert_eq!(day_caption("zh-hans", d), "2026年12月3日");
        assert_eq!(weekday_symbols("zh-hans")[0], "日");
    }

    #[test]
    fn cover_uv_crops_the_long_side() {
        let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0));
        let wide = cover_uv(vec2(200.0, 100.0), rect);
        assert!((wide.width() - 0.5).abs() < 1e-6, "a 2:1 image keeps the central half horizontally");
        assert_eq!(wide.height(), 1.0);
        let tall = cover_uv(vec2(100.0, 200.0), rect);
        assert!((tall.height() - 0.5).abs() < 1e-6);
        assert_eq!(tall.width(), 1.0);
    }

    #[test]
    fn recent_files_group_by_modified_day() {
        let dir = std::env::temp_dir().join(format!("photocraft-home-calendar-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let old = dir.join("two-days-ago.png");
        let now = dir.join("today.png");
        std::fs::write(&old, b"not really a png").unwrap();
        std::fs::write(&now, b"not really a png").unwrap();
        let f = std::fs::File::options().write(true).open(&old).unwrap();
        let two_days = SystemTime::now() - Duration::from_secs(60 * 60 * 48);
        f.set_times(std::fs::FileTimes::new().set_modified(two_days)).unwrap();
        drop(f);

        let recent = vec![now.to_string_lossy().into_owned(), old.to_string_lossy().into_owned()];
        let today = Local::now().date_naive();
        let data = CalendarData::build(&recent, today);
        assert!(data.days.get(&today).is_some_and(|v| v.iter().any(|p| p.ends_with("today.png"))));
        let older = data.days.keys().next().copied().unwrap();
        assert!(older < today);
        assert_eq!(data.days.get(&older).unwrap().len(), 1);

        let _ = std::fs::remove_file(&old);
        let _ = std::fs::remove_file(&now);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn preview_fits_the_window_without_distortion() {
        let fitted = fit_size(vec2(1600.0, 900.0), vec2(800.0, 600.0));
        assert!((fitted.x - 800.0).abs() < 1e-3);
        assert!((fitted.y - 450.0).abs() < 1e-3);
    }

    #[test]
    fn calendar_shows_today_cell_and_recent_row() {
        let dir = std::env::temp_dir().join(format!("photocraft-home-calendar-ui-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("calendar-cell.png");
        std::fs::write(&path, b"not really a png").unwrap();

        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.push_recent(&path.to_string_lossy());

        let mut h = egui_kittest::Harness::builder().with_size(vec2(900.0, 760.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    let recent: Vec<String> = app.ui.recent_files.clone();
                    let data = crate::home_recent_calendar::refresh(app);
                    crate::home_recent_ui::show_home_recent(app, ui, &recent, 600.0, data.as_ref());
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(2);

        let today = Local::now().date_naive();
        let label = day_caption(crate::i18n::current().code(), today);
        assert!(h.query_by_label(&label).is_some(), "the today cell exposes its date");
        assert!(h.query_by_label("calendar-cell.png").is_some(), "the recent row names the file");

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn long_preview_draws_over_the_home_screen() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let path = "/tmp/photocraft-home-preview/large.png";
        app.home_calendar.preview = Some(Preview::new(vec![path.to_owned()], 0, day_caption("en", NaiveDate::from_ymd_opt(2026, 12, 3).unwrap())));

        let mut h = egui_kittest::Harness::builder().with_size(vec2(900.0, 760.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    show_preview(app, ui.ctx());
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(2);

        assert!(h.query_by_label("large.png").is_some());
        assert!(h.state().0.home_calendar.preview.is_some(), "the preview stays open until dismissed");
    }

    /// Writes the Home screen calendar to the temp directory for a human look. Run with:
    /// `cargo test -p photocraft-ui-egui --lib render_calendar_for_visual_inspection -- --ignored`
    #[test]
    #[ignore = "writes a screenshot for visual inspection"]
    fn render_calendar_for_visual_inspection() {
        let (mut app, dir) = visual_sample_app("calendar");
        let mut h = egui_kittest::Harness::builder().with_size(vec2(1100.0, 820.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    visual_home(app, ui);
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(6);
        let image = h.render().expect("render the calendar");
        let out = std::env::temp_dir().join("photocraft-home-calendar-visual.png");
        image.save(&out).expect("save the calendar screenshot");
        eprintln!("calendar screenshot: {}", out.display());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "writes a screenshot for visual inspection"]
    fn render_long_press_preview_for_visual_inspection() {
        let (mut app, dir) = visual_sample_app("preview");
        let paths = app.ui.recent_files.clone();
        app.home_calendar.preview = Some(Preview::new(paths, 0, day_caption(crate::i18n::current().code(), Local::now().date_naive())));
        let mut h = egui_kittest::Harness::builder().with_size(vec2(1100.0, 820.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    visual_home(app, ui);
                    show_preview(app, ui.ctx());
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(8);
        std::thread::sleep(Duration::from_millis(300));
        h.run_steps(8);
        let image = h.render().expect("render the preview");
        let out = std::env::temp_dir().join("photocraft-home-preview-visual.png");
        image.save(&out).expect("save the preview screenshot");
        eprintln!("preview screenshot: {}", out.display());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn visual_home(app: &mut PhotocraftApp, ui: &mut Ui) {
        let recent: Vec<String> = app.ui.recent_files.clone();
        let data = refresh(app);
        let area = ui.available_rect_before_wrap();
        let rail_rect = Rect::from_min_size(pos2(area.left() + 36.0, area.top() + 54.0), vec2(170.0, (area.height() - 108.0).max(100.0)));
        let content = Rect::from_min_max(pos2(rail_rect.right() + 36.0, area.top() + 54.0), pos2(area.right() - 36.0, area.bottom() - 16.0));
        let _ = ui.scope_builder(egui::UiBuilder::new().max_rect(rail_rect), |ui| rail(app, ui, rail_rect.width(), data.as_ref()));
        let _ = ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                crate::home_recent_ui::show_home_recent(app, ui, &recent, content.width(), data.as_ref());
            });
        });
    }

    fn visual_sample_app(tag: &str) -> (PhotocraftApp, std::path::PathBuf) {
        use chrono::TimeZone as _;

        let dir = std::env::temp_dir().join(format!("photocraft-home-calendar-visual-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let today = Local::now().date_naive();
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let days: &[u32] = &[1, 3, 5, 8, 12, 18, 25];
        let mut entries: Vec<(u32, std::path::PathBuf)> = Vec::new();
        for (i, day) in days.iter().enumerate() {
            let date = NaiveDate::from_ymd_opt(today.year(), today.month(), *day).expect("a day in this month");
            let copies = if Some(*day) == Some(today.day()) { 3 } else { 1 };
            for copy in 0..copies {
                let path = dir.join(format!("{tag}-{day:02}-{copy}.png"));
                write_gradient_png(&path, (i as u8).wrapping_mul(29).wrapping_add(copy as u8 * 11));
                let noon = date.and_hms_opt(12, 0, 0).expect("noon");
                let stamp = Local.from_local_datetime(&noon).single().expect("local noon");
                let file = std::fs::File::options().write(true).open(&path).unwrap();
                file.set_times(std::fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(stamp.timestamp() as u64))).unwrap();
                entries.push((*day, path));
            }
        }
        entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        for (_, path) in &entries {
            app.push_recent(&path.to_string_lossy());
        }
        (app, dir)
    }

    fn write_gradient_png(path: &std::path::Path, seed: u8) {
        let mut pixels = Vec::with_capacity(64 * 64 * 4);
        for y in 0..64u32 {
            for x in 0..64u32 {
                let r = seed.wrapping_add((x * 3) as u8);
                let g = seed.wrapping_add(70).wrapping_add((y * 3) as u8);
                let b = seed.wrapping_add(140);
                pixels.extend_from_slice(&[r, g, b, 255]);
            }
        }
        let image = photocraft_codecs::Image::from_raw(64, 64, photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8, pixels)
            .expect("gradient image");
        let png = photocraft_codecs::encode(&image, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).expect("png encode");
        std::fs::write(path, png).unwrap();
    }
}
