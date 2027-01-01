//! Home screen calendar mode for Recent files, after C3's bookshelf calendar.
//!
//! C3 lays its bookshelf out as a calendar: a seven-column month grid whose cells hold the
//! artwork worked on that day, a "recently modified" row above it, and C3's fixed 58 pt
//! year/month rail on the left. PhotoCraft scrolls through all months of the displayed year;
//! the rail stays put and a click selects a month and scrolls to it. Long-pressing a cell opens
//! the artwork as a large preview. PhotoCraft keeps its own right-click menu instead of C3's
//! card menu.
//!
//! The calendar groups the Recent list by each file's local creation date, so editing an old
//! work never moves it to a newer month; the top "Recent" row stays ordered by modification
//! time. Grouping and the month index are rebuilt only when the list changes (and at most once a
//! minute, or when the date rolls over), only cells that hold a file ask for a thumbnail, and the
//! large preview decodes one bounded 1024px image per file version on a worker thread.

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Datelike, Local, NaiveDate};
use egui::{
    Align2, Color32, ColorImage, CornerRadius, CursorIcon, FontId, Id, Pos2, Rect, Response, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2,
};

use crate::chrome_ui::HomeRecentView;
use crate::home_recent_ui::{self, RecentAction};
use crate::theme::Tokens;
use crate::{PhotocraftApp, icons};

/// C3's `BookshelfTimelineRailList` idea: "Recent" first, then every year that has artwork
/// (newest year first) with only the months that hold artwork (newest month first). Empty
/// future months are never generated; the current month is always present so today's cell
/// stays reachable. Clicking a row selects it and asks the calendar body to scroll there.

/// Cells in the "recently modified" row above the calendar (C3's limit).
const RECENT_ROW_CELLS: usize = 7;

const CELL_GAP: f32 = 8.0;
const MAX_CELL: f32 = 132.0;
const MIN_CELL: f32 = 46.0;
const CELL_RADIUS: f32 = 10.0;
const LONG_PRESS_SECONDS: f64 = 0.45;
const CLICK_GUARD_SECONDS: f64 = 0.6;
const DATA_REFRESH: Duration = Duration::from_secs(60);
/// How often a visible Home checks whether an indexed file's size or modification time changed.
/// Saving in this app marks the index dirty immediately; this catches edits made elsewhere.
const FILES_RECHECK: Duration = Duration::from_secs(2);
const PREVIEW_MAX_DIM: u32 = 1024;
const PREVIEW_TEXTURE_CACHE: usize = 8;

/// The floating day strip: C3 grows it left/right from the clicked day cell, but keeps a
/// visible inset from the window's left and right edges. The inset also leaves room for the
/// strip's 6 px shadow, which used to be clipped when the old centre-then-clamp placement
/// pinned the panel 8 px from the frame.
const STRIP_ITEM_W: f32 = 92.0;
const STRIP_ITEM_GAP: f32 = 8.0;
const STRIP_PADDING_X: f32 = 10.0;
const STRIP_HEIGHT: f32 = 148.0;
const STRIP_EDGE_INSET: f32 = 16.0;
const STRIP_ANCHOR_GAP: f32 = 8.0;
const STRIP_VISIBLE_ITEMS: usize = 8;
/// C3's day strip reveal, from `BookshelfStripCollapseGeometry` and
/// `BookshelfCalendarDayStripCard`: the panel starts at 22% width around the day cell's centre
/// and springs to full size; each card then slides in 14 pt with a 0.035 s stagger.
const STRIP_REVEAL_SCALE: f32 = 0.22;
const STRIP_REVEAL_RESPONSE: f32 = 0.34;
const STRIP_REVEAL_DAMPING: f32 = 0.82;
const STRIP_ITEM_RESPONSE: f32 = 0.30;
const STRIP_ITEM_DAMPING: f32 = 0.82;
const STRIP_ITEM_STAGGER: f64 = 0.035;
const STRIP_ITEM_SLIDE: f32 = 14.0;
/// A SwiftUI spring is visually settled after ~0.6 s; the last card starts 0.035 s late.
const STRIP_SETTLE_SECONDS: f64 = 0.85;
/// C3 collapses with `spring(response: 0.30, dampingFraction: 0.90)` and fades the panel out
/// with `easeIn(duration: 0.12).delay(0.16)` once it is nearly back inside the day cell.
const STRIP_CLOSE_RESPONSE: f32 = 0.30;
const STRIP_CLOSE_DAMPING: f32 = 0.90;
const STRIP_CLOSE_FADE_DELAY: f64 = 0.16;
const STRIP_CLOSE_FADE_SECONDS: f64 = 0.12;
const STRIP_CLOSE_SECONDS: f64 = 0.30;

/// Home calendar state: the active search, the floating day strip, and the large preview.
/// Session-only; the cheap group index lives here too so Home redraws do not re-stat the
/// Recent list on every frame.
#[derive(Default)]
pub(crate) struct State {
    data: Option<Arc<CalendarData>>,
    signature: Option<u64>,
    built_at: Option<Instant>,
    built_today: Option<NaiveDate>,
    /// File metadata fingerprint of the indexed paths when they were last checked.
    files_stamp: Option<u64>,
    files_checked_at: Option<Instant>,
    /// The folder the calendar currently indexes; `None` means Recent files.
    folder: Option<String>,
    /// The Home search field: title, date, or format text.
    pub(crate) query: String,
    /// A format picked from the toolbar's format menu; `None` means every format.
    pub(crate) format: Option<String>,
    selected_day: Option<NaiveDate>,
    press: Option<Press>,
    suppress_click_until: f64,
    pub(crate) preview: Option<Preview>,
    strip: Option<Strip>,
    scroll_top: bool,
    /// Which row the C3-style left rail marks as current: a month, Recent, or Auto (pick the
    /// newest month that actually has artwork).
    rail_selected: RailSelection,
    /// A rail click waiting for the calendar body to scroll to it this frame.
    rail_jump: Option<RailSelection>,
}

impl State {
    /// The calendar needs the Home content at its top after a source change.
    pub(crate) fn take_scroll_top(&mut self) -> bool {
        std::mem::take(&mut self.scroll_top)
    }

    /// Leaving the calendar (source change, search, or list view) must not leave a day strip
    /// floating.
    pub(crate) fn close_day_strip(&mut self) {
        self.selected_day = None;
        self.strip = None;
    }

    /// Mark the day/cover index stale after a file was written, so the next Home frame re-reads
    /// modification times and promotes the edited artwork to its day's cover.
    pub(crate) fn invalidate_files(&mut self) {
        self.built_at = None;
        self.files_checked_at = None;
    }

    fn refresh(&mut self, folder: &str, recent: &[String]) -> Arc<CalendarData> {
        let today = Local::now().date_naive();
        let folder = (!folder.trim().is_empty()).then(|| folder.to_owned());
        let source_changed = self.folder != folder;
        let signature = folder.is_none().then(|| recent_signature(recent));
        // Files edited outside the app (or by a save path that did not call invalidate_files)
        // still change the cover order: check the indexed paths' size + mtime every couple of
        // seconds while Home is visible instead of waiting for the one-minute folder rescan.
        let files_changed = !source_changed
            && self.data.is_some()
            && self.files_checked_at.is_none_or(|t| t.elapsed() >= FILES_RECHECK)
            && {
                let paths = self.data.as_ref().map(|d| d.paths.as_slice()).unwrap_or(&[]);
                let stamp = files_stamp(paths, folder.as_deref());
                if self.files_stamp == Some(stamp) {
                    self.files_checked_at = Some(Instant::now());
                    false
                } else {
                    true
                }
            };
        let stale = self.data.is_none()
            || source_changed
            || files_changed
            || self.signature != signature
            || self.built_today != Some(today)
            || self.built_at.is_none_or(|t| t.elapsed() >= DATA_REFRESH);
        if stale {
            let paths = folder.as_deref().map(scan_folder).unwrap_or_else(|| recent.to_vec());
            self.files_stamp = Some(files_stamp(&paths, folder.as_deref()));
            self.files_checked_at = Some(Instant::now());
            self.data = Some(Arc::new(CalendarData::build(&paths, today, folder.clone())));
            self.signature = signature;
            self.built_at = Some(Instant::now());
            self.built_today = Some(today);
            self.folder = folder.clone();
            // Entries of an open day strip or preview may belong to the old source.
            self.strip = None;
            self.selected_day = None;
            if source_changed {
                self.preview = None;
                self.scroll_top = true;
                self.rail_selected = RailSelection::Auto;
                self.rail_jump = None;
            }
        }
        let data = self.data.get_or_insert_with(|| {
            let paths = folder.as_deref().map(scan_folder).unwrap_or_else(|| recent.to_vec());
            Arc::new(CalendarData::build(&paths, today, folder.clone()))
        });
        Arc::clone(data)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RailSelection {
    #[default]
    Auto,
    Recent,
    Month(i32, u32),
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
    /// Screen rect of the day cell that opened the strip, used to place it and to grow it open.
    anchor: Rect,
    /// egui time when the cell was clicked; the strip widens from the cell for a short beat.
    opened_at: f64,
    /// Set when the user clicks outside / presses Esc; the panel then springs back into the cell.
    closing_at: Option<f64>,
}

/// Files grouped by local day, newest first per day, plus the months that hold files.
pub(crate) struct CalendarData {
    pub(crate) days: BTreeMap<NaiveDate, Vec<String>>,
    pub(crate) months: BTreeMap<(i32, u32), usize>,
    pub(crate) years: Vec<i32>,
    /// Every file in the source, newest in the source order (Recent, or the selected folder).
    pub(crate) paths: Vec<String>,
    /// Every file that carries a creation date, newest creation first. Search shows this date.
    pub(crate) dated: Vec<(NaiveDate, String)>,
    /// The latest-modified files, regardless of creation date: the top "Recent" row.
    pub(crate) recent: Vec<String>,
    /// `Some` when the calendar indexes a folder rather than Recent files.
    pub(crate) folder: Option<String>,
    pub(crate) today: NaiveDate,
}

impl CalendarData {
    fn build(paths: &[String], today: NaiveDate, folder: Option<String>) -> Self {
        let mut days: BTreeMap<NaiveDate, Vec<String>> = BTreeMap::new();
        let mut months: BTreeMap<(i32, u32), usize> = BTreeMap::new();
        let mut dated: Vec<(NaiveDate, String)> = Vec::new();
        let mut entries: Vec<(NaiveDate, SystemTime, String)> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        for path in paths {
            let Some((created, modified)) = file_dates(path) else {
                missing.push(path.clone());
                continue;
            };
            entries.push((created, modified, path.clone()));
        }
        // Within each day the newest edit is the cover; the "Recent" row is about edits too.
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
        for (created, _, path) in &entries {
            dated.push((*created, path.clone()));
            days.entry(*created).or_default().push(path.clone());
            *months.entry((created.year(), created.month())).or_default() += 1;
        }
        // Missing files still have a place in the Recent row (and its open/remove menu), even
        // though they carry no calendar date.
        let mut recent: Vec<String> = entries.iter().take(RECENT_ROW_CELLS).map(|(_, _, path)| path.clone()).collect();
        recent.extend(missing.into_iter().take(RECENT_ROW_CELLS.saturating_sub(recent.len())));
        dated.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut years: Vec<i32> = months.keys().map(|(y, _)| *y).collect();
        years.push(today.year());
        years.sort_unstable();
        years.dedup();
        years.reverse();
        Self { days, months, years, paths: paths.to_vec(), dated, recent, folder, today }
    }

    /// Empty-state wording that names the active source.
    pub(crate) fn empty_message(&self) -> &str {
        if self.folder.is_some() { tl!("No files in this folder") } else { tl!("No recent files") }
    }

    /// Months that get a rail row and a calendar section, newest first: every month that
    /// holds artwork plus the current month (so today's cell and its "+" stay reachable even
    /// before the month's first artwork). Empty months — in particular future months — are
    /// never invented just because a year has twelve slots.
    fn feed_months(&self) -> Vec<(i32, u32)> {
        let mut months: Vec<(i32, u32)> = self.months.keys().copied().collect();
        let current = (self.today.year(), self.today.month());
        if !self.months.contains_key(&current) {
            months.push(current);
        }
        months.sort_unstable_by(|a, b| b.cmp(a));
        months
    }

    /// The newest month that actually holds artwork, if any.
    fn newest_month_with_artwork(&self) -> Option<(i32, u32)> {
        self.months.keys().next_back().copied()
    }
}

/// Files directly inside `folder` that PhotoCraft can show as artwork, newest modification
/// first. Subfolders are not walked: a calendar of a whole drive would stat and decode too
/// much, and the folder itself is the unit the user picked.
pub(crate) fn scan_folder(folder: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut files: Vec<(SystemTime, String)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else { continue };
        if !metadata.is_file() {
            continue;
        }
        let path = entry.path();
        let Some(extension) = path.extension().and_then(|e| e.to_str()) else { continue };
        let extension = extension.to_ascii_lowercase();
        if !is_calendar_file(&extension) {
            continue;
        }
        let Some(path) = path.to_str().map(str::to_owned) else { continue };
        files.push((metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH), path));
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    files.into_iter().map(|(_, path)| path).collect()
}

/// Whether a folder entry is an artwork file worth placing on the calendar. Codecs that the
/// build can read (including the TIFF path) are accepted, plus the layered/document formats
/// that have their own reader. Raw thumbnails may still fall back to the generic icon.
fn is_calendar_file(extension: &str) -> bool {
    if matches!(extension, "psd" | "psb" | "pcraft" | "ora" | "sssp") {
        return true;
    }
    if matches!(
        extension,
        "dng" | "cr2" | "cr3" | "nef" | "nrw" | "arw" | "srf" | "sr2" | "raf" | "orf" | "rw2" | "pef" | "raw" | "3fr" | "fff" | "iiq" | "mos" | "mrw" | "x3f"
    ) {
        return true;
    }
    photocraft_codecs::from_extension(extension).is_some_and(|format| format.caps().read)
}

fn recent_signature(recent: &[String]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    recent.len().hash(&mut h);
    for path in recent {
        path.hash(&mut h);
    }
    h.finish()
}

/// Cheap fingerprint of the indexed files: path, length and modification time. A save that
/// changes a cover's pixels or pulls it ahead of its day's siblings changes this stamp.
fn files_stamp(paths: &[String], folder: Option<&str>) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    paths.len().hash(&mut h);
    for path in paths {
        path.hash(&mut h);
        match std::fs::metadata(path) {
            Ok(meta) => {
                meta.len().hash(&mut h);
                let modified = meta.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
                modified.map(|d| (d.as_secs(), d.subsec_nanos())).hash(&mut h);
            }
            Err(_) => 0u8.hash(&mut h),
        }
    }
    if let Some(folder) = folder
        && let Ok(meta) = std::fs::metadata(folder)
    {
        let modified = meta.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
        modified.map(|d| (d.as_secs(), d.subsec_nanos())).hash(&mut h);
    }
    h.finish()
}

fn file_dates(path: &str) -> Option<(NaiveDate, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    // The calendar is a creation archive: a later edit must not move a work to a new month.
    // A copy can carry a fresh birth time with the original modification time; using the older
    // of the two keeps that copied work in its original month instead of collapsing it into
    // today. Files that do not expose a birth time fall back to modification.
    let created = meta.created().ok().filter(|created| *created <= modified).unwrap_or(modified);
    Some((DateTime::<Local>::from(created).date_naive(), modified))
}

/// Rebuild the calendar index if the Recent list, the date, or the one-minute refresh time
/// changed, and return this frame's index.
pub(crate) fn refresh(app: &mut PhotocraftApp) -> Arc<CalendarData> {
    let folder = app.session.prefs().interface.home_calendar_folder.clone();
    let recent = &app.ui.recent_files;
    app.home_calendar.refresh(&folder, recent)
}

fn cell_size(width: f32) -> f32 {
    ((width - CELL_GAP * 6.0) / 7.0).clamp(MIN_CELL, MAX_CELL)
}

fn alpha(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// C3's left year/month rail, adapted for PhotoCraft's Recent list: "Recent" first, then
/// every year with artwork (newest first) and under it only the months that hold artwork
/// (newest first), plus the current month. Months are listed in descending order and no
/// future placeholder months are generated. Clicking a row moves the selection and asks the
/// calendar body to scroll to that section.
/// `reserve_bottom` is the space kept for the pinned links below the scroll area.
pub(crate) fn rail(ui: &mut Ui, width: f32, data: &CalendarData, state: &mut State, reserve_bottom: f32) {
    let t = Tokens::get(ui.ctx());
    let feed = data.feed_months();
    let latest = data.newest_month_with_artwork().unwrap_or((data.today.year(), data.today.month()));
    match state.rail_selected {
        RailSelection::Auto => state.rail_selected = RailSelection::Month(latest.0, latest.1),
        RailSelection::Month(year, month) if !feed.contains(&(year, month)) => {
            state.rail_selected = RailSelection::Month(latest.0, latest.1);
        }
        _ => {}
    }

    egui::ScrollArea::vertical()
        .id_salt("home_timeline")
        .max_height((ui.available_height() - reserve_bottom).max(100.0))
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;

            let recent_selected = state.rail_selected == RailSelection::Recent;
            let recent = rail_item(ui, &t, width, 26.0, tl!("Recent"), crate::theme::semibold(12.0), recent_selected, !data.recent.is_empty(), 0.0);
            if recent.clicked() {
                state.rail_selected = RailSelection::Recent;
                state.rail_jump = Some(RailSelection::Recent);
            }
            ui.add_space(4.0);

            for (index, &year) in data.years.iter().enumerate() {
                // Breathing room between year groups, mirroring the red reference sketch:
                // 2027 with its months, a gap, then 2026 with its months.
                if index > 0 {
                    ui.add_space(12.0);
                }
                let year_color = if year == data.today.year() { alpha(t.text, 224) } else { alpha(t.text, 107) };
                ui.painter().text(
                    pos2(ui.cursor().left() + 4.0, ui.cursor().top() + 11.0),
                    Align2::LEFT_CENTER,
                    year.to_string(),
                    crate::theme::semibold(12.0),
                    year_color,
                );
                ui.add_space(20.0);

                for &(month_year, month) in feed.iter().filter(|(month_year, _)| *month_year == year) {
                    let selected = state.rail_selected == RailSelection::Month(month_year, month);
                    let label = month.to_string();
                    let resp = rail_item(ui, &t, width, 26.0, &label, crate::theme::semibold(12.0), selected, true, 0.0);
                    if resp.clicked() {
                        state.rail_selected = RailSelection::Month(month_year, month);
                        state.rail_jump = Some(RailSelection::Month(month_year, month));
                    }
                }
            }
            ui.add_space(6.0);
        });
}

fn rail_item(ui: &mut Ui, t: &Tokens, width: f32, height: f32, label: &str, font: FontId, selected: bool, enabled: bool, _indent: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if selected {
        ui.painter().rect_filled(
            Rect::from_min_size(pos2(rect.left(), rect.center().y - 9.0), vec2(6.0, 18.0)),
            3.0,
            if enabled { t.text } else { alpha(t.text_dim, 70) },
        );
    }
    let color = if enabled { t.text } else { alpha(t.text_dim, 70) };
    ui.painter().text(pos2(rect.left() + 12.0, rect.center().y), Align2::LEFT_CENTER, label, font, color);
    if enabled { resp.on_hover_cursor(egui::CursorIcon::PointingHand) } else { resp }
}

fn store_calendar_folder(app: &mut PhotocraftApp, folder: String) {
    app.session.edit_prefs(|prefs| prefs.interface.home_calendar_folder = folder);
    app.home_calendar.close_day_strip();
    app.home_calendar.preview = None;
    app.home_calendar.scroll_top = true;
}

fn choose_calendar_folder(app: &mut PhotocraftApp) {
    let current = app.session.prefs().interface.home_calendar_folder.clone();
    let initial = (!current.is_empty()).then_some(current).or_else(|| crate::file_dialog::last_used_dir(&app.ui.recent_files));
    let _ = app.ask_folder_from(initial, |app, folder| {
        store_calendar_folder(app, folder);
        app.ui.chrome.home_recent_view = HomeRecentView::Calendar;
        Ok(serde_json::Value::Null)
    });
}

fn clear_calendar_folder(app: &mut PhotocraftApp) {
    store_calendar_folder(app, String::new());
}

fn folder_display_name(path: &str) -> String {
    Path::new(path).file_name().and_then(|name| name.to_str()).filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| path.to_owned())
}

/// One-row folder picker above the calendar content. It names the folder the calendar is
/// showing, opens the system folder dialog on click, and clears the choice from its × or
/// right-click menu. Both layouts share it, so a narrow Home screen still has the entry.
pub(crate) fn folder_source(app: &mut PhotocraftApp, ui: &mut Ui, width: f32) {
    let t = Tokens::get(ui.ctx());
    let folder = app.session.prefs().interface.home_calendar_folder.clone();
    let folder_name = (!folder.is_empty()).then(|| folder_display_name(&folder));
    let label: &str = folder_name.as_deref().unwrap_or_else(|| tl!("Choose directory"));

    let (rect, resp) = ui.allocate_exact_size(vec2(width.max(0.0), 30.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let hovered = ui.rect_contains_pointer(rect);
    let painter = ui.painter().clone();
    painter.rect_filled(rect, 4.0, if hovered { t.hover } else { t.field });
    painter.rect_stroke(rect, 4.0, Stroke::new(1.0, t.field_border), StrokeKind::Inside);

    let icon_box = Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(16.0, 16.0));
    icons::paint(ui, icon_box, if folder.is_empty() { "folder" } else { "folder-open" }, 15.0, t.text_dim);

    let name_galley = crate::tab_strip::elided(ui, label, crate::theme::semibold(12.0), t.text, (rect.width() - 44.0).max(10.0));
    painter.galley(pos2(rect.left() + 32.0, rect.center().y - name_galley.size().y / 2.0), name_galley, t.text);

    let mut clear_requested = false;
    let x_resp = if folder.is_empty() {
        let chevron = Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(18.0, 18.0));
        icons::paint(ui, chevron, "chevron-down", 12.0, t.text_faint);
        None
    } else {
        let x_rect = Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(22.0, 22.0));
        let x_resp = ui.interact(x_rect, resp.id.with("clear_calendar_folder"), Sense::click());
        x_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tl!("Clear folder")));
        let color = icons::button_chrome(ui, x_rect, false, x_resp.hovered());
        icons::paint(ui, x_rect, "x", 11.0, color);
        if x_resp.clicked() {
            clear_requested = true;
        }
        Some(x_resp)
    };
    let x_hovered = x_resp.as_ref().is_some_and(|r| r.hovered());

    let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
    let resp = if folder.is_empty() { resp.on_hover_text(tl!("Choose a directory to show in the calendar")) } else { resp.on_hover_text(folder.as_str()) };
    let clicked = resp.clicked();
    if !folder.is_empty() {
        resp.context_menu(|ui| {
            if ui.button(tl!("Clear folder")).clicked() {
                clear_requested = true;
                ui.close();
            }
        });
    }

    if clear_requested {
        clear_calendar_folder(app);
    } else if clicked && !x_hovered {
        choose_calendar_folder(app);
    }
}

/// Render the calendar (or the "Recent" row and month grids); returns an Open/Remove/Clear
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

    // Two jobs run here: apply finished background decodes (even if the cell that asked for one
    // has scrolled away), and load nothing but the rows near the viewport. The calendar lays out
    // all twelve months every frame, so without the viewport gate the single thumbnail worker
    // would decode the whole year before the month on screen — minutes of disk reads on a folder
    // of layered TIFFs.
    #[cfg(not(target_arch = "wasm32"))]
    home_recent_ui::pump_thumbnail_results(app, ui.ctx());

    let cell = cell_size(width);
    let grid_w = 7.0 * cell + 6.0 * CELL_GAP;
    let mut action = None;

    // ── Recently modified row ────────────────────────────────────────────────────────────
    let (row_rect, _) = ui.allocate_exact_size(vec2(width, cell), Sense::hover());
    if state.rail_jump == Some(RailSelection::Recent) {
        ui.scroll_to_rect(row_rect, Some(egui::Align::TOP));
        state.rail_jump = None;
    }
    let row_x = row_rect.left() + ((width - grid_w) / 2.0).max(0.0);
    for (i, path) in data.recent.iter().enumerate() {
        let rect = Rect::from_min_size(pos2(row_x + i as f32 * (cell + CELL_GAP), row_rect.top()), Vec2::splat(cell));
        let resp = ui.interact(rect, ui.scope_id().with(("home_recent_cell", i)), Sense::click());
        let name = crate::file_open::display_name(path);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
        let resp = resp.on_hover_text(path).on_hover_cursor(CursorIcon::PointingHand);

        paint_recent_cell(ui, rect, resp.hovered(), path, app, &t);
        match gesture(ui, state, &resp) {
            Some(Gesture::Long) => open_preview(ui, state, vec![path.clone()], 0, String::new(), data.folder.is_none(), rect),
            Some(Gesture::Click) => action = Some(RecentAction::Open(path.clone())),
            None => {}
        }
        recent_context_menu(&resp, path, &mut action, data.folder.is_none());
    }

    ui.add_space(26.0);

    // ── Every month that has artwork, newest first, across all years ───────────────────
    // The left rail lists the same months in the same order, so a rail click scrolls to a
    // section that exists. Empty future months are not drawn.
    let weekday = weekday_symbols(lang.code());
    let mut first_month = true;
    for (year, month_no) in data.feed_months() {
        let Some(first) = NaiveDate::from_ymd_opt(year, month_no, 1) else { continue };

        if !first_month {
            ui.add_space(30.0);
        }
        first_month = false;

        let has_files = data.months.contains_key(&(year, month_no));
        let title = month_title(lang.code(), year, month_no);

        // Month title, aligned with the grid.
        let (title_rect, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
        if state.rail_jump == Some(RailSelection::Month(year, month_no)) {
            ui.scroll_to_rect(title_rect, Some(egui::Align::TOP));
            state.rail_jump = None;
        }
        let title_color = if has_files { t.text } else { t.text_dim };
        ui.painter().text(pos2(row_x, title_rect.center().y), Align2::LEFT_CENTER, &title, crate::theme::semibold(18.0), title_color);

        // Weekday header
        let (week_rect, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
        let weekday_color = if has_files { t.text_dim } else { alpha(t.text_dim, 80) };
        for (i, symbol) in weekday.iter().enumerate() {
            let cx = row_x + i as f32 * (cell + CELL_GAP) + cell / 2.0;
            ui.painter().text(pos2(cx, week_rect.center().y), Align2::CENTER_CENTER, *symbol, crate::theme::semibold(11.0), weekday_color);
        }
        ui.add_space(6.0);

        // Day grid
        let leading = first.weekday().num_days_from_sunday() as usize;
        let days = days_in_month(year, month_no);
        let rows = (leading + days as usize).div_ceil(7);
        let (grid_rect, _) = ui.allocate_exact_size(vec2(width, rows as f32 * cell + rows.saturating_sub(1) as f32 * CELL_GAP), Sense::hover());

        for idx in 0..rows * 7 {
            let day = idx as i64 - leading as i64 + 1;
            if day < 1 || day > days as i64 {
                continue;
            }
            let Some(date) = NaiveDate::from_ymd_opt(year, month_no, day as u32) else { continue };
            let rect = Rect::from_min_size(
                pos2(row_x + (idx % 7) as f32 * (cell + CELL_GAP), grid_rect.top() + (idx / 7) as f32 * (cell + CELL_GAP)),
                Vec2::splat(cell),
            );
            let files = data.days.get(&date);
            draw_day(ui, rect, date, files, data, app, state, &t, &mut action);
        }
    }

    ui.add_space(18.0);
    if !ui.input(|i| i.pointer.primary_down()) {
        state.press = None;
    }
    draw_strip(app, ui, state, &t, &mut action, data.folder.is_none());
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
        let visible = ui.is_rect_visible(rect.expand2(vec2(0.0, rect.height())));
        let cover = &files[0];
        let thumb = if visible { home_recent_ui::get_or_load_thumbnail(app, ui.ctx(), cover) } else { None };
        paint_cover(ui, rect, thumb.as_ref(), t);
        paint_day_number(&painter, rect, &day, has_files, t);
        if files.len() > 1 && visible {
            // Each stacked sliver reads its own file's cover; never reuse the day cover's
            // texture as a stand-in for the other artworks.
            let stack: Vec<Option<TextureHandle>> =
                files.iter().skip(1).take(2).map(|path| home_recent_ui::get_or_load_thumbnail(app, ui.ctx(), path)).collect();
            paint_stack(ui, rect, &stack, files.len(), t);
        }

        let resp = ui.interact(rect, ui.scope_id().with(("home_day", date)), Sense::click());
        let label = day_caption(crate::i18n::current().code(), date);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &label));
        let tip = if files.len() > 1 { format!("{label} · {} · {}", files.len(), tl!("Click to expand")) } else { label.clone() };
        let resp = resp.on_hover_text(tip).on_hover_cursor(CursorIcon::PointingHand);
        if !resp.hovered() && !is_today && !selected {
            painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0, cell_border_color(t)), StrokeKind::Inside);
        }
        if resp.hovered() && !selected {
            painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0, t.accent), StrokeKind::Inside);
        }
        if is_today {
            painter.rect_stroke(rect.shrink(2.0), CELL_RADIUS - 2.0, Stroke::new(1.6, t.accent), StrokeKind::Inside);
            // Today's "+" stays reachable over its artwork: a small badge in the bottom-left corner,
            // clear of the day number (top-left) and the stack count (bottom-right).
            let badge = Rect::from_min_size(pos2(rect.left() + 5.0, rect.bottom() - 23.0), vec2(18.0, 18.0));
            let plus = ui.interact(badge, ui.scope_id().with(("home_new", date)), Sense::click());
            plus.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tl!("New file")));
            let plus = plus.on_hover_text(tl!("New file")).on_hover_cursor(CursorIcon::PointingHand);
            painter.rect_filled(badge, 5.0, if plus.hovered() { t.accent } else { Color32::from_black_alpha(175) });
            paint_plus(&painter, badge.center(), 4.5, Stroke::new(1.6, Color32::WHITE));
            if plus.clicked() {
                *action = Some(RecentAction::NewDocument);
            }
        }
        // The open strip already shows which day is active; C3 keeps the cell itself borderless.

        match gesture(ui, state, &resp) {
            Some(Gesture::Long) => open_preview(ui, state, files.clone(), 0, label, data.folder.is_none(), rect),
            Some(Gesture::Click) => {
                if files.len() == 1 {
                    *action = Some(RecentAction::Open(files[0].clone()));
                } else {
                    state.selected_day = Some(date);
                    state.strip = Some(Strip { date, entries: files.clone(), anchor: rect, opened_at: ui.input(|i| i.time), closing_at: None });
                }
            }
            None => {}
        }
        day_context_menu(&resp, files, action, data.folder.is_none());
    } else {
        paint_day_number(&painter, rect, &day, false, t);
        if is_today {
            // Today has no artwork yet: the whole cell is a "+" button that opens New Document.
            let resp = ui.interact(rect, ui.scope_id().with(("home_new", date)), Sense::click());
            let label = day_caption(crate::i18n::current().code(), date);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &format!("{label} · {}", tl!("New file"))));
            let resp = resp.on_hover_text(tl!("New file")).on_hover_cursor(CursorIcon::PointingHand);
            let color = if resp.hovered() { t.accent } else { Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), 130) };
            paint_plus(&painter, rect.center(), 10.0, Stroke::new(if resp.hovered() { 2.4 } else { 1.8 }, color));
            painter.rect_stroke(rect.shrink(1.0), CELL_RADIUS - 1.0, Stroke::new(if resp.hovered() { 1.8 } else { 1.2 }, t.accent), StrokeKind::Inside);
            if resp.clicked() {
                *action = Some(RecentAction::NewDocument);
            }
        } else {
            painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0, cell_border_color(t)), StrokeKind::Inside);
        }
    }
}

/// A plus sign centred on `center`: two strokes `arm` long from the middle.
fn paint_plus(painter: &egui::Painter, center: Pos2, arm: f32, stroke: Stroke) {
    painter.line_segment([pos2(center.x - arm, center.y), pos2(center.x + arm, center.y)], stroke);
    painter.line_segment([pos2(center.x, center.y - arm), pos2(center.x, center.y + arm)], stroke);
}

fn day_context_menu(resp: &Response, files: &[String], action: &mut Option<RecentAction>, removable: bool) {
    if !removable {
        return;
    }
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

fn recent_context_menu(resp: &Response, path: &str, action: &mut Option<RecentAction>, removable: bool) {
    if !removable {
        return;
    }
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

fn open_preview(ui: &Ui, state: &mut State, paths: Vec<String>, index: usize, caption: String, removable: bool, anchor: Rect) {
    let now = ui.input(|i| i.time);
    state.suppress_click_until = now + CLICK_GUARD_SECONDS;
    let mut preview = Preview::new(paths, index, caption, removable);
    preview.anchor = Some(anchor);
    preview.opened_at = Some(now);
    state.preview = Some(preview);
    state.strip = None;
    state.press = None;
}

fn paint_recent_cell(ui: &mut Ui, rect: Rect, hovered: bool, path: &str, app: &PhotocraftApp, t: &Tokens) {
    let painter = ui.painter().clone();
    painter.rect_filled(rect, CELL_RADIUS, Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), 10));
    let thumb = if ui.is_rect_visible(rect.expand2(vec2(0.0, rect.height()))) { home_recent_ui::get_or_load_thumbnail(app, ui.ctx(), path) } else { None };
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

/// A strip thumbnail with the card's reveal opacity: the texture is tinted, so it fades with
/// the staggered spring instead of popping in at full brightness.
fn paint_strip_cover(ui: &mut Ui, rect: Rect, thumb: Option<&TextureHandle>, t: &Tokens, opacity: f32) {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.01 {
        return;
    }
    let alpha = (opacity * 255.0) as u8;
    let painter = ui.painter().clone();
    if let Some(tex) = thumb {
        let size = tex.size_vec2();
        if size.x > 0.0 && size.y > 0.0 {
            painter.add(egui::epaint::RectShape::filled(rect, CornerRadius::same(8), Color32::from_white_alpha(alpha)).with_texture(tex.id(), cover_uv(size, rect)));
            return;
        }
    }
    painter.rect_filled(rect, 8.0, Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), (18.0 * opacity) as u8));
    if alpha > 150 {
        let box_rect = Rect::from_center_size(rect.center(), vec2(26.0, 26.0));
        icons::paint(ui, box_rect, "file", 22.0, Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), (110.0 * opacity) as u8));
    }
}

fn paint_day_number(painter: &egui::Painter, rect: Rect, day: &str, on_image: bool, t: &Tokens) {    if on_image {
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

/// Right-hand slivers for a day with several files: the cover plus up to two stacked bands.
/// Each band draws the thumbnail of its own file (files[1], files[2]); the day cover is never
/// repeated in place of the other artworks. A missing thumbnail leaves a neutral placeholder.
fn paint_stack(ui: &mut Ui, rect: Rect, thumbs: &[Option<TextureHandle>], count: usize, t: &Tokens) {
    if count <= 1 {
        return;
    }
    let painter = ui.painter().clone();
    let bands = (count - 1).min(2);
    let band_w = rect.width() * 0.30;
    let weights: &[f32] = if bands == 1 { &[1.0] } else { &[0.56, 0.44] };
    let mut x = rect.right() - band_w;
    for (i, weight) in weights.iter().enumerate().take(bands) {
        let w = band_w * weight;
        let band = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
        let last = i + 1 == bands;
        // The last band reaches the cell's right edge, so it must carry the cell's rounded corners
        // itself: a square band painted over the rounded cover leaves a square notch in the
        // top-right and bottom-right of a multi-file day.
        let corners = if last { CornerRadius { nw: 0, ne: CELL_RADIUS as u8, sw: 0, se: CELL_RADIUS as u8 } } else { CornerRadius::ZERO };
        let painted = thumbs.get(i).and_then(|thumb| thumb.as_ref()).and_then(|tex| {
            let size = tex.size_vec2();
            (size.x > 0.0 && size.y > 0.0).then(|| {
                let uv = cover_uv(size, band);
                if last {
                    painter.add(egui::epaint::RectShape::filled(band, corners, Color32::WHITE).with_texture(tex.id(), uv));
                } else {
                    painter.image(tex.id(), band, uv, Color32::WHITE);
                }
            })
        });
        if painted.is_none() {
            let fallback = Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), 24);
            if last {
                painter.add(egui::epaint::RectShape::filled(band, corners, fallback));
            } else {
                painter.rect_filled(band, 0.0, fallback);
            }
        }
        painter.line_segment([pos2(band.left(), rect.top()), pos2(band.left(), rect.bottom())], Stroke::new(1.0, Color32::from_black_alpha(70)));
        x += w;
    }
    // C3's day stack carries an explicit expand affordance: the count plus a chevron.
    let label = count.to_string();
    let galley = painter.layout_no_wrap(label.clone(), crate::theme::semibold(10.0), Color32::WHITE);
    let pill_w = galley.size().x + 24.0;
    let bg = Rect::from_min_size(pos2(rect.right() - pill_w - 5.0, rect.bottom() - galley.size().y - 9.0), vec2(pill_w, galley.size().y + 6.0));
    painter.rect_filled(bg, bg.height() / 2.0, Color32::from_black_alpha(180));
    painter.galley(pos2(bg.left() + 5.0, bg.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
    let chevron = Rect::from_center_size(pos2(bg.right() - 8.0, bg.center().y), vec2(10.0, 10.0));
    icons::paint(ui, chevron, "chevron-down", 8.0, Color32::WHITE);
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

pub(crate) fn day_caption(code: &str, date: NaiveDate) -> String {
    if code.starts_with("zh") || code.starts_with("ja") {
        format!("{}年{}月{}日", date.year(), date.month(), date.day())
    } else {
        format!("{} {}, {}", EN_MONTHS[(date.month() - 1) as usize], date.day(), date.year())
    }
}

// ── Floating day strip ───────────────────────────────────────────────────────────────────

/// C3's placement rule for the day strip: a cell near the left edge grows rightwards from
/// the cell, a cell near the right edge grows leftwards, and a cell with room on both sides
/// stays centred under it. In every case the panel stays `STRIP_EDGE_INSET` inside the
/// viewport, so neither the card nor its shadow touches the frame.
fn strip_panel_rect(view: Rect, anchor: Rect, count: usize) -> Rect {
    let visible = count.clamp(1, STRIP_VISIBLE_ITEMS);
    let panel_w = (visible as f32 * STRIP_ITEM_W + visible.saturating_sub(1) as f32 * STRIP_ITEM_GAP + STRIP_PADDING_X * 2.0)
        .min((view.width() - STRIP_EDGE_INSET * 2.0).max(1.0));
    let panel_h = STRIP_HEIGHT.min((view.height() - STRIP_EDGE_INSET * 2.0).max(1.0));

    let centered = anchor.center().x - panel_w / 2.0;
    let left_zone = view.left() + STRIP_EDGE_INSET + panel_w / 2.0;
    let right_zone = view.right() - STRIP_EDGE_INSET - panel_w / 2.0;
    let preferred_left = if anchor.center().x < left_zone {
        // The cell is in the left edge zone: expand right from its left side.
        anchor.left()
    } else if anchor.center().x > right_zone {
        // The cell is in the right edge zone: expand left from its right side.
        anchor.right() - panel_w
    } else {
        centered
    };
    let min_left = view.left() + STRIP_EDGE_INSET;
    let max_left = (view.right() - STRIP_EDGE_INSET - panel_w).max(min_left);
    let x = preferred_left.clamp(min_left, max_left);

    let min_top = view.top() + STRIP_EDGE_INSET;
    let max_top = (view.bottom() - STRIP_EDGE_INSET - panel_h).max(min_top);
    let below = anchor.bottom() + STRIP_ANCHOR_GAP;
    let above = anchor.top() - STRIP_ANCHOR_GAP - panel_h;
    let preferred_top = if below + panel_h <= view.bottom() - STRIP_EDGE_INSET { below } else { above };
    let y = preferred_top.clamp(min_top, max_top);

    Rect::from_min_size(pos2(x, y), vec2(panel_w, panel_h))
}

fn draw_strip(app: &PhotocraftApp, ui: &mut Ui, state: &mut State, t: &Tokens, action: &mut Option<RecentAction>, removable: bool) {
    if state.preview.is_some() {
        state.strip = None;
        return;
    }
    let Some(mut strip) = state.strip.take() else { return };
    let ctx = ui.ctx().clone();
    let view = ui.clip_rect();
    let now = ctx.input(|i| i.time);
    let closing = strip.closing_at.map(|t| (now - t).max(0.0));
    if closing.is_some_and(|c| c >= STRIP_CLOSE_SECONDS) {
        state.selected_day = None;
        state.press = None;
        return;
    }
    let opening_elapsed = (now - strip.opened_at).max(0.0);
    let settled_open = strip.closing_at.is_none() && opening_elapsed >= STRIP_SETTLE_SECONDS;
    if settled_open && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        // C3 collapses the panel back into the day cell instead of removing it in one frame.
        strip.closing_at = Some(now);
        state.strip = Some(strip);
        return;
    }

    let final_rect = strip_panel_rect(view, strip.anchor, strip.entries.len());
    let reveal = match closing {
        Some(c) => strip_close_progress(c),
        None => strip_open_progress(opening_elapsed),
    };
    let panel_opacity = closing.map(strip_close_opacity).unwrap_or(1.0);
    let animating = closing.is_some() || opening_elapsed < STRIP_SETTLE_SECONDS;
    if animating {
        ctx.request_repaint();
    }
    let panel_rect = strip_open_frame(view, strip.anchor, final_rect, reveal);
    let x_scale = (panel_rect.width() / final_rect.width().max(1.0)).clamp(0.0, 2.0);
    let shadow_spread = 3.0 + 3.0 * reveal.clamp(0.0, 1.0);
    let shadow_alpha = ((24.0 + 36.0 * reveal.clamp(0.0, 1.0)) * panel_opacity) as u8;

    let mut close_button = false;
    let mut open: Option<String> = None;
    let mut preview: Option<(usize, Rect)> = None;

    // Clicking anywhere outside the strip closes it without reaching the calendar below.
    let mut close_requested = false;
    egui::Area::new(Id::unique("home_day_strip_backdrop")).order(egui::Order::Middle).fixed_pos(view.min).show(&ctx, |ui| {
        let (rect, resp) = ui.allocate_exact_size(view.size(), Sense::click());
        if resp.clicked() && !panel_rect.contains(resp.interact_pointer_pos().unwrap_or(rect.min)) {
            close_requested = true;
        }
    });
    if close_requested && settled_open {
        strip.closing_at = Some(now);
        state.strip = Some(strip);
        return;
    }

    egui::Area::new(Id::unique("home_day_strip")).order(egui::Order::Foreground).fixed_pos(panel_rect.min).show(&ctx, |ui| {
        ui.set_min_size(panel_rect.size());
        // A narrow frame mid-unfold must not let the header or later thumbnails paint outside it.
        ui.set_clip_rect(panel_rect.expand(shadow_spread));
        let painter = ui.painter().clone();
        painter.rect_filled(panel_rect.expand(shadow_spread), 16.0, Color32::from_black_alpha(shadow_alpha));
        painter.rect_filled(panel_rect, 12.0, alpha(t.card, (t.card.a() as f32 * panel_opacity) as u8));
        painter.rect_stroke(
            panel_rect,
            12.0,
            Stroke::new(1.0, alpha(t.card_border, (t.card_border.a() as f32 * panel_opacity) as u8)),
            StrokeKind::Inside,
        );

        if !animating {
            let header = day_caption(crate::i18n::current().code(), strip.date);
            painter.text(pos2(panel_rect.left() + STRIP_PADDING_X, panel_rect.top() + 14.0), Align2::LEFT_TOP, &header, crate::theme::semibold(11.5), t.text_dim);
            let count = strip.entries.len();
            painter.text(
                pos2(panel_rect.left() + STRIP_PADDING_X + 150.0, panel_rect.top() + 14.0),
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
                close_button = true;
            }
        }

        let items_top = final_rect.top() + 30.0;
        let row_center = final_rect.center().x;
        for (i, path) in strip.entries.iter().enumerate().take(STRIP_VISIBLE_ITEMS) {
            let final_left = final_rect.left() + STRIP_PADDING_X + i as f32 * (STRIP_ITEM_W + STRIP_ITEM_GAP);
            let final_item = Rect::from_min_size(pos2(final_left, items_top), vec2(STRIP_ITEM_W, 108.0));
            if final_item.right() > final_rect.right() - STRIP_PADDING_X {
                break;
            }
            let p = match closing {
                // C3 reverses the same staggered spring: each card slides back out as it fades.
                Some(c) => 1.0 - strip_item_progress(c, i),
                None => strip_item_progress(opening_elapsed, i),
            };
            let opacity = p.clamp(0.0, 1.0) * panel_opacity;
            // C3's per-card slide is inside the panel's scaleEffect, so it compresses with the panel.
            let slide = -STRIP_ITEM_SLIDE * (1.0 - p) * x_scale;
            let item_w = (STRIP_ITEM_W * x_scale).max(1.0);
            let center_x = panel_rect.center().x + (final_item.center().x - row_center) * x_scale + slide;
            let item = Rect::from_min_size(pos2(center_x - item_w / 2.0, items_top), vec2(item_w, 108.0));

            let name = crate::file_open::display_name(path);
            if opacity > 0.01 {
                let thumb = home_recent_ui::get_or_load_thumbnail(app, ui.ctx(), path);
                paint_strip_cover(ui, Rect::from_min_size(item.min, vec2(item_w, 82.0)), thumb.as_ref(), t, opacity);
                if opacity >= 0.85 {
                    let color = Color32::from_rgba_unmultiplied(t.text.r(), t.text.g(), t.text.b(), (opacity * 255.0) as u8);
                    let galley = crate::tab_strip::elided(ui, &name, FontId::proportional(10.5), color, item_w);
                    ui.painter().galley(pos2(item.left(), item.top() + 86.0), galley, color);
                }
            }

            let resp = ui.interact(final_item, ui.scope_id().with(("strip_item", i)), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
            let resp = resp.on_hover_text(path).on_hover_cursor(CursorIcon::PointingHand);
            if !animating {
                match gesture(ui, state, &resp) {
                    // The preview grows out of the cover, not the label strip under it.
                    Some(Gesture::Long) => preview = Some((i, Rect::from_min_size(final_item.min, vec2(STRIP_ITEM_W, 82.0)))),
                    Some(Gesture::Click) => open = Some(path.clone()),
                    None => {}
                }
                recent_context_menu(&resp, path, action, removable);
            }
        }
    });

    if close_button && strip.closing_at.is_none() {
        strip.closing_at = Some(now);
        state.strip = Some(strip);
        return;
    }
    if let Some((i, anchor)) = preview {
        open_preview(ui, state, strip.entries.clone(), i, day_caption(crate::i18n::current().code(), strip.date), removable, anchor);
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

/// C3 opens the large image out of the thumbnail it was pressed on: the small frame grows into
/// the viewer instead of a centered card popping in over a black screen.
const PREVIEW_OPEN_SECONDS: f64 = 0.24;

pub(crate) struct Preview {
    paths: Vec<String>,
    index: usize,
    caption: String,
    /// Recent previews keep the Remove/Clear menu; folder previews do not.
    removable: bool,
    textures: std::collections::HashMap<String, PreviewTexture>,
    /// Disk keys are stat'ed once per preview session, not once per frame.
    keys: std::collections::HashMap<String, PreviewKey>,
    /// Files that failed to decode at this key, so a corrupt file is not retried every frame.
    failed: std::collections::HashMap<String, PreviewKey>,
    pending: Option<PendingPreview>,
    /// Screen rect of the thumbnail that opened the preview; the opening animation starts here.
    anchor: Option<Rect>,
    /// egui time when the preview opened. `None` (tests constructing a preview directly) skips
    /// the animation and draws the settled viewer.
    opened_at: Option<f64>,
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
    fn new(paths: Vec<String>, index: usize, caption: String, removable: bool) -> Self {
        let index = index.min(paths.len().saturating_sub(1));
        Self {
            paths,
            index,
            caption,
            removable,
            textures: std::collections::HashMap::new(),
            keys: std::collections::HashMap::new(),
            failed: std::collections::HashMap::new(),
            pending: None,
            anchor: None,
            opened_at: None,
        }
    }

    /// 0 at the pressed thumbnail, 1 once the viewer has settled. Previews built without an
    /// anchor (tests) are already settled.
    fn open_progress(&self, now: f64) -> f32 {
        if self.anchor.is_none() {
            return 1.0;
        }
        self.opened_at.map_or(1.0, |opened| (((now - opened) / PREVIEW_OPEN_SECONDS) as f32).clamp(0.0, 1.0))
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
    let progress = preview.open_progress(ctx.input(|i| i.time));
    let animating = progress < 1.0;
    if animating {
        ctx.request_repaint();
    }
    let mut step = 0i32;
    let mut close = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let mut open = false;
    let mut remove = false;
    let mut clear = false;

    // A step during the opening animation would swap the image mid-growth; wait for it to settle.
    if preview.paths.len() > 1 && !animating {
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
    let removable = preview.removable;
    let file_name = crate::file_open::display_name(&path);

    if !close {
        let screen = ctx.content_rect();
        egui::Area::new(Id::unique("home_large_preview")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            let (bg_rect, bg_resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            let painter = ui.painter().clone();
            let ease = preview_open_ease(progress);
            painter.rect_filled(bg_rect, 0.0, Color32::from_black_alpha((198.0 * ease) as u8));

            let tex_size = texture.as_ref().map(|t| t.size_vec2()).filter(|s| s.x > 0.0 && s.y > 0.0).unwrap_or(vec2(320.0, 220.0));
            let fitted = fit_size(tex_size, vec2(screen.width() * 0.72, screen.height() * 0.62));
            let image_rect = Rect::from_center_size(screen.center() + vec2(0.0, -6.0), fitted);
            let tray = image_rect.expand(10.0);
            // The pressed thumbnail is the first frame; the card grows out of it to the viewer.
            let anchor = preview.anchor.unwrap_or(image_rect);
            let frame_inner = preview_frame(anchor, image_rect, progress);
            let frame_tray = preview_frame(anchor, tray, progress);
            painter.rect_filled(frame_tray.expand(10.0), 22.0, Color32::from_black_alpha((42.0 * ease) as u8));
            painter.rect_filled(frame_tray, 16.0, Color32::from_black_alpha((235.0 * ease) as u8));
            painter.rect_stroke(frame_tray, 16.0, Stroke::new(1.0, Color32::from_white_alpha((18.0 * ease) as u8)), StrokeKind::Inside);

            if let Some(tex) = &texture {
                // Cover-crop keeps the thumbnail's exact framing at the first frame and never
                // stretches the image while the frame's aspect ratio changes on the way to the
                // fitted viewer rect (where the crop is the whole image again).
                let uv = cover_uv(tex.size_vec2(), frame_inner);
                let radius = (CELL_RADIUS * (1.0 - ease)).round() as u8;
                painter.add(egui::epaint::RectShape::filled(frame_inner, CornerRadius::same(radius), Color32::WHITE).with_texture(tex.id(), uv));
            } else {
                let icon_box = Rect::from_center_size(frame_inner.center(), vec2(44.0, 44.0));
                icons::paint(ui, icon_box, "file", 36.0, Color32::from_white_alpha((120.0 * ease) as u8));
            }

            let image_resp = ui.interact(image_rect, ui.scope_id().with("preview_image"), Sense::click());
            image_resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &file_name));
            let image_resp = image_resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(&path);
            if !animating {
                if image_resp.clicked() {
                    open = true;
                }
                if removable {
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
                }
            }

            // Text and controls ride the last third of the growth instead of popping in at once.
            let controls = ((progress - 0.62) / 0.38).clamp(0.0, 1.0);
            if total > 1 && controls > 0.0 {
                for side in [-1i32, 1] {
                    let center = pos2(image_rect.center().x + side as f32 * (image_rect.width() / 2.0 + 34.0), image_rect.center().y);
                    let circle_rect = Rect::from_center_size(center, vec2(34.0, 34.0));
                    let resp = ui.interact(circle_rect, ui.scope_id().with(("preview_step", side)), Sense::click());
                    let fill = if resp.hovered() { Color32::from_white_alpha((70.0 * controls) as u8) } else { Color32::from_black_alpha((150.0 * controls) as u8) };
                    painter.circle_filled(center, 17.0, fill);
                    icons::paint(ui, circle_rect, if side < 0 { "chevron-left" } else { "chevron-right" }, 16.0, Color32::from_white_alpha((255.0 * controls) as u8));
                    if resp.clicked() && !animating {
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
                    Color32::from_white_alpha((190.0 * controls) as u8),
                );
            }
            painter.text(
                pos2(image_rect.center().x, image_rect.bottom() + 22.0),
                Align2::CENTER_CENTER,
                &file_name,
                crate::theme::semibold(15.0),
                Color32::from_white_alpha((255.0 * controls) as u8),
            );
            painter.text(
                pos2(screen.center().x, screen.bottom() - 24.0),
                Align2::CENTER_CENTER,
                tl!("Esc or click outside to close"),
                FontId::proportional(11.0),
                Color32::from_white_alpha((120.0 * controls) as u8),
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

/// Cubic ease-out: the frame leaves the thumbnail quickly and settles into the viewer.
fn preview_open_ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// The opening frame between the pressed thumbnail and the settled viewer.
fn preview_frame(anchor: Rect, target: Rect, progress: f32) -> Rect {
    let e = preview_open_ease(progress);
    Rect::from_min_max(anchor.min + (target.min - anchor.min) * e, anchor.max + (target.max - anchor.max) * e)
}

/// SwiftUI `.spring(response:dampingFraction:)` sampled as a 0→1 curve. `response` is the
/// oscillation period; above 1 the curve overshoots slightly, exactly as C3's 0.82 damping does.
fn spring_value(elapsed: f64, response: f32, damping: f32) -> f32 {
    if elapsed <= 0.0 {
        return 0.0;
    }
    let omega = std::f32::consts::TAU / response.max(0.001);
    let zeta = damping.clamp(0.0, 0.999);
    let damped = (omega * (1.0 - zeta * zeta).max(0.0).sqrt()).max(0.0001);
    let t = elapsed as f32;
    let decay = (-zeta * omega * t).exp();
    1.0 - decay * ((damped * t).cos() + (zeta * omega / damped) * (damped * t).sin())
}

/// The strip panel's reveal: a C3 spring (response 0.34, damping 0.82), snapped exactly to
/// 1.0 once the oscillation is over so a frame can never leave it a hair off centre.
fn strip_open_progress(elapsed: f64) -> f32 {
    if elapsed >= STRIP_SETTLE_SECONDS {
        1.0
    } else {
        spring_value(elapsed, STRIP_REVEAL_RESPONSE, STRIP_REVEAL_DAMPING)
    }
}

/// Each card trails the panel by `STRIP_ITEM_STAGGER`, then springs in from 14 pt and fades up.
fn strip_item_progress(elapsed: f64, index: usize) -> f32 {
    let t = elapsed - index as f64 * STRIP_ITEM_STAGGER;
    if t <= 0.0 {
        0.0
    } else if t >= 0.60 {
        1.0
    } else {
        spring_value(t, STRIP_ITEM_RESPONSE, STRIP_ITEM_DAMPING)
    }
}

/// Closing: the panel springs from 1 back to 0 (C3 response 0.30 / damping 0.90).
fn strip_close_progress(elapsed: f64) -> f32 {
    if elapsed >= STRIP_CLOSE_SECONDS {
        0.0
    } else {
        1.0 - spring_value(elapsed, STRIP_CLOSE_RESPONSE, STRIP_CLOSE_DAMPING)
    }
}

/// C3 keeps the panel opaque for 0.16 s, then eases it out over 0.12 s.
fn strip_close_opacity(elapsed: f64) -> f32 {
    if elapsed <= STRIP_CLOSE_FADE_DELAY {
        1.0
    } else {
        (1.0 - (elapsed - STRIP_CLOSE_FADE_DELAY) / STRIP_CLOSE_FADE_SECONDS).clamp(0.0, 1.0) as f32
    }
}

/// C3's `scaleEffect(x: 0.22→1, anchor: .center)` plus the landing offset that keeps the
/// collapsed panel centred on the day cell. The vertical box is the settled one.
fn strip_open_frame(view: Rect, anchor: Rect, settled: Rect, reveal: f32) -> Rect {
    let width = (settled.width() * (STRIP_REVEAL_SCALE + (1.0 - STRIP_REVEAL_SCALE) * reveal)).max(1.0);
    let center_x = settled.center().x + (anchor.center().x - settled.center().x) * (1.0 - reveal);
    let min_left = view.left() + STRIP_EDGE_INSET;
    let max_left = (view.right() - STRIP_EDGE_INSET - width).max(min_left);
    let x = (center_x - width / 2.0).clamp(min_left, max_left);
    Rect::from_min_size(pos2(x, settled.top()), vec2(width, settled.height()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::kittest::{NodeT, Queryable};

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
    fn preview_opens_out_of_the_pressed_thumbnail() {
        let anchor = Rect::from_min_size(pos2(312.0, 380.0), vec2(106.0, 106.0));
        let target = Rect::from_center_size(pos2(800.0, 400.0), vec2(760.0, 520.0));
        assert_eq!(preview_frame(anchor, target, 0.0), anchor, "the first frame is exactly the thumbnail");
        let settled = preview_frame(anchor, target, 1.0);
        assert!((settled.width() - target.width()).abs() < 1e-3 && (settled.height() - target.height()).abs() < 1e-3);
        let early = preview_frame(anchor, target, 0.15);
        assert!(early.width() > anchor.width() * 1.5, "the frame widens to both sides right away");
        assert!(early.width() < target.width());
        assert!(early.center().x > anchor.center().x);
        assert!(preview_open_ease(0.5) > 0.5, "cubic ease-out front-loads the motion");
    }

    #[test]
    fn day_strip_reveal_uses_c3s_collapsed_scale_and_spring() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 800.0));
        let anchor = Rect::from_min_size(pos2(400.0, 200.0), vec2(100.0, 100.0));
        let settled = strip_panel_rect(view, anchor, 3);
        let start = strip_open_frame(view, anchor, settled, 0.0);
        assert!((start.width() - settled.width() * STRIP_REVEAL_SCALE).abs() < 0.01, "C3 starts at 22% width");
        assert!((start.center().x - anchor.center().x).abs() < 0.01, "and lands on the day cell's centre");
        assert_eq!(start.height(), settled.height(), "thumbnails keep their height while the card opens");
        let end = strip_open_frame(view, anchor, settled, 1.0);
        assert!((end.width() - settled.width()).abs() < 0.5);
        assert!((end.center().x - settled.center().x).abs() < 0.5);
        let mid = strip_open_frame(view, anchor, settled, 0.5);
        assert!(mid.width() > start.width() && mid.width() < settled.width(), "it widens through the middle");
        assert!(spring_value(0.30, STRIP_REVEAL_RESPONSE, STRIP_REVEAL_DAMPING) > 1.0, "0.82 damping overshoots like C3's spring");
        assert_eq!(strip_open_progress(STRIP_SETTLE_SECONDS), 1.0, "and snaps to rest after 0.85 s");
        assert_eq!(strip_item_progress(0.0, 0), 0.0, "the first card starts from zero");
        assert_eq!(strip_item_progress(0.0, 3), 0.0, "later cards wait their 0.035 s turn");
        assert!(strip_item_progress(0.20, 0) > strip_item_progress(0.20, 3), "the row fills left to right");
    }

    #[test]
    fn day_strip_closes_back_into_the_cell() {
        assert_eq!(strip_close_progress(0.0), 1.0, "the closing frame starts fully open");
        assert_eq!(strip_close_progress(STRIP_CLOSE_SECONDS), 0.0, "and ends at the collapsed scale");
        assert!(strip_close_progress(0.15) < 0.3, "0.90 damping pulls back without overshooting much");
        assert_eq!(strip_close_opacity(STRIP_CLOSE_FADE_DELAY), 1.0, "the panel holds before fading");
        assert_eq!(strip_close_opacity(STRIP_CLOSE_FADE_DELAY + STRIP_CLOSE_FADE_SECONDS), 0.0, "then eases out");
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 800.0));
        let anchor = Rect::from_min_size(pos2(400.0, 200.0), vec2(100.0, 100.0));
        let settled = strip_panel_rect(view, anchor, 3);
        let end = strip_open_frame(view, anchor, settled, strip_close_progress(STRIP_CLOSE_SECONDS));
        assert!((end.width() - settled.width() * STRIP_REVEAL_SCALE).abs() < 0.5, "the last frame sits at 22% width on the cell");
    }

    #[test]
    fn day_strip_grows_inward_and_avoids_both_horizontal_edges() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 800.0));

        let left_anchor = Rect::from_min_size(pos2(4.0, 120.0), vec2(80.0, 80.0));
        let left = strip_panel_rect(view, left_anchor, 3);
        assert_eq!(left.left(), STRIP_EDGE_INSET, "a left-column cell expands right from the inset");
        assert_eq!(left.top(), left_anchor.bottom() + STRIP_ANCHOR_GAP);
        assert!(left.right() <= view.right() - STRIP_EDGE_INSET);

        let right_anchor = Rect::from_min_size(pos2(916.0, 120.0), vec2(80.0, 80.0));
        let right = strip_panel_rect(view, right_anchor, 3);
        assert_eq!(right.right(), view.right() - STRIP_EDGE_INSET, "a right-column cell expands left from the inset");
        assert!(right.left() >= view.left() + STRIP_EDGE_INSET);

        let middle_anchor = Rect::from_min_size(pos2(460.0, 120.0), vec2(80.0, 80.0));
        let middle = strip_panel_rect(view, middle_anchor, 3);
        assert!((middle.center().x - middle_anchor.center().x).abs() < 0.01, "a middle cell stays centred");
    }

    #[test]
    fn day_strip_clamps_an_oversized_panel_inside_a_narrow_window() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 500.0));
        let anchor = Rect::from_min_size(pos2(220.0, 300.0), vec2(60.0, 60.0));
        let panel = strip_panel_rect(view, anchor, 20);
        assert_eq!(panel.left(), STRIP_EDGE_INSET);
        assert_eq!(panel.right(), view.right() - STRIP_EDGE_INSET);
        assert_eq!(panel.width(), view.width() - STRIP_EDGE_INSET * 2.0);
        assert_eq!(panel.top(), anchor.top() - STRIP_ANCHOR_GAP - STRIP_HEIGHT, "the panel flips above when it cannot fit below");
    }

    fn calendar_with_months(months_with_art: &[(i32, u32)], today: NaiveDate) -> CalendarData {
        let months: BTreeMap<(i32, u32), usize> = months_with_art.iter().map(|&(year, month)| ((year, month), 1)).collect();
        let mut years: Vec<i32> = months.keys().map(|(year, _)| *year).collect();
        years.push(today.year());
        years.sort_unstable();
        years.dedup();
        years.reverse();
        CalendarData { days: BTreeMap::new(), months, years, paths: Vec::new(), dated: Vec::new(), recent: Vec::new(), folder: None, today }
    }

    #[test]
    fn timeline_feed_lists_artwork_months_newest_first_without_future_placeholders() {
        let new_year = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        let data = calendar_with_months(&[(2026, 12)], new_year);
        assert_eq!(data.years, vec![2027, 2026], "years run newest first");
        assert_eq!(data.feed_months(), vec![(2027, 1), (2026, 12)], "current month plus artwork months; no February–December placeholders");
        assert!(data.feed_months().iter().all(|&(year, month)| year == 2026 || month <= 1), "future months are never generated");

        let red_today = NaiveDate::from_ymd_opt(2027, 2, 10).unwrap();
        let data = calendar_with_months(&[(2027, 2), (2027, 1), (2026, 12), (2026, 11), (2026, 10), (2026, 8)], red_today);
        assert_eq!(data.years, vec![2027, 2026]);
        assert_eq!(
            data.feed_months(),
            vec![(2027, 2), (2027, 1), (2026, 12), (2026, 11), (2026, 10), (2026, 8)],
            "matches the red reference: years then months descending, empty months (2026-09) skipped"
        );
    }

    #[test]
    fn rail_lists_only_artwork_months_descending() {
        let today = NaiveDate::from_ymd_opt(2027, 2, 10).unwrap();
        let data = calendar_with_months(&[(2027, 2), (2027, 1), (2026, 12), (2026, 11), (2026, 10), (2026, 8)], today);
        let mut h = egui_kittest::Harness::builder().with_size(vec2(320.0, 760.0)).build_ui_state(
            |ui, (data, state): &mut (CalendarData, State)| {
                rail(ui, 150.0, data, state, 100.0);
            },
            (data, State::default()),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.run_steps(2);
        for present in ["2", "1", "12", "11", "10", "8"] {
            assert!(h.query_by_label(present).is_some(), "month {present} with artwork must be listed");
        }
        for absent in ["3", "4", "5", "6", "7", "9"] {
            assert!(h.query_by_label(absent).is_none(), "empty month {absent} must not be listed");
        }
        h.get_by_label("8").click();
        h.run_steps(1);
        assert_eq!(h.state().1.rail_selected, RailSelection::Month(2026, 8));
        assert_eq!(h.state().1.rail_jump, Some(RailSelection::Month(2026, 8)));
    }

    #[test]
    fn clicking_a_month_in_the_rail_selects_it_and_requests_a_jump() {
        let (mut app, dir) = visual_sample_app("rail-click");
        let mut h = egui_kittest::Harness::builder().with_size(vec2(320.0, 760.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    let data = crate::home_recent_calendar::refresh(app);
                    crate::home_recent_calendar::rail(ui, 150.0, data.as_ref(), &mut app.home_calendar, 100.0);
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(2);
        // The sample artworks sit in the current month and the two months before it, so the
        // newest non-current month is December of the previous year on 1 January.
        h.get_by_label("12").click();
        h.run_steps(1);
        assert_eq!(h.state().0.home_calendar.rail_selected, RailSelection::Month(2026, 12));
        assert_eq!(h.state().0.home_calendar.rail_jump, Some(RailSelection::Month(2026, 12)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn calendar_uses_creation_when_artwork_is_edited_later() {
        let dir = std::env::temp_dir().join(format!("photocraft-calendar-created-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("edited-old-work.png");
        std::fs::write(&file, b"not really a png").unwrap();
        let f = std::fs::File::options().write(true).open(&file).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(SystemTime::now() + Duration::from_secs(60 * 60 * 48))).unwrap();
        drop(f);

        let today = Local::now().date_naive();
        let data = CalendarData::build(&[file.to_string_lossy().into_owned()], today, None);
        assert_eq!(data.days.keys().copied().collect::<Vec<_>>(), vec![today], "a later edit must not move a work out of its creation day");
        assert_eq!(data.recent.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_row_orders_by_modification_even_when_creation_is_identical() {
        let dir = std::env::temp_dir().join(format!("photocraft-calendar-recent-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("first.png");
        let second = dir.join("second.png");
        std::fs::write(&first, b"not really a png").unwrap();
        std::fs::write(&second, b"not really a png").unwrap();
        let f = std::fs::File::options().write(true).open(&first).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(60 * 60))).unwrap();
        drop(f);
        let f = std::fs::File::options().write(true).open(&second).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(60))).unwrap();
        drop(f);

        let today = Local::now().date_naive();
        let data = CalendarData::build(&[first.to_string_lossy().into_owned(), second.to_string_lossy().into_owned()], today, None);
        assert_eq!(data.recent[0], second.to_string_lossy().into_owned());
        assert_eq!(data.recent[1], first.to_string_lossy().into_owned());
        let _ = std::fs::remove_dir_all(&dir);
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
        let data = CalendarData::build(&recent, today, None);
        assert!(data.days.get(&today).is_some_and(|v| v.iter().any(|p| p.ends_with("today.png"))));
        let older = data.days.keys().next().copied().unwrap();
        assert!(older < today);
        assert_eq!(data.days.get(&older).unwrap().len(), 1);

        let _ = std::fs::remove_file(&old);
        let _ = std::fs::remove_file(&now);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn folder_scan_keeps_artwork_and_skips_other_files() {
        let dir = std::env::temp_dir().join(format!("photocraft-calendar-folder-{}", std::process::id()));
        let nested = dir.join("sub");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(dir.join("a.png"), b"not really a png").unwrap();
        std::fs::write(dir.join("b.txt"), b"not artwork").unwrap();
        std::fs::write(dir.join("layered.psd"), b"not really a psd").unwrap();
        std::fs::write(nested.join("nested.jpg"), b"not really a jpg").unwrap();

        let files = scan_folder(&dir.to_string_lossy());
        assert_eq!(files.len(), 2, "PNG and PSD are artwork; TXT and subfolders are not");
        assert!(files.iter().any(|path| path.ends_with("a.png")));
        assert!(files.iter().any(|path| path.ends_with("layered.psd")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn folder_source_replaces_recent_files_and_clears_back() {
        let dir = std::env::temp_dir().join(format!("photocraft-calendar-source-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("one.png"), b"not really a png").unwrap();
        std::fs::write(dir.join("two.psd"), b"not really a psd").unwrap();

        let folder = dir.to_string_lossy().into_owned();
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.session.edit_prefs(|prefs| prefs.interface.home_calendar_folder = folder.clone());
        let data = refresh(&mut app);
        assert_eq!(data.folder.as_deref(), Some(folder.as_str()));
        assert_eq!(data.paths.len(), 2, "the folder replaces the empty Recent list");
        assert_eq!(data.recent.len(), 2);

        app.session.edit_prefs(|prefs| prefs.interface.home_calendar_folder.clear());
        let data = refresh(&mut app);
        assert!(data.folder.is_none(), "clearing the folder returns to Recent");
        assert!(data.paths.is_empty());
        assert_eq!(data.empty_message(), tl!("No recent files"));

        let _ = std::fs::remove_dir_all(&dir);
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

    /// A day with three files draws three distinct covers: the main cover plus each stacked
    /// sliver loads its own file instead of repeating the day cover's texture.
    #[test]
    fn multi_file_day_loads_each_files_own_cover() {
        fn write_png(path: &std::path::Path, rgb: [u8; 3], modified: SystemTime) {
            let rgba = [rgb[0], rgb[1], rgb[2], 255].repeat(16);
            let img = photocraft_codecs::Image::from_raw(4, 4, photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8, rgba).unwrap();
            let bytes = photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &photocraft_codecs::EncodeOptions::default()).unwrap();
            std::fs::write(path, bytes).unwrap();
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
        }

        let dir = std::env::temp_dir().join(format!("photocraft-home-calendar-stack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let now = SystemTime::now();
        let paths: Vec<String> = [(0u8, [255u8, 0, 0]), (1, [0, 255, 0]), (2, [0, 0, 255])]
            .into_iter()
            .map(|(i, rgb)| {
                let path = dir.join(format!("cover-{i}.png"));
                write_png(&path, rgb, now - Duration::from_millis(100 - i as u64 * 20));
                path.to_string_lossy().into_owned()
            })
            .collect();

        let folder = dir.to_string_lossy().into_owned();
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.session.edit_prefs(|prefs| prefs.interface.home_calendar_folder = folder.clone());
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

        let cache = h.state().0.thumbnail_cache.lock().unwrap();
        let loaded: Vec<&str> = paths.iter().filter(|p| cache.entries.get(*p).is_some_and(|e| e.texture.is_some())).map(String::as_str).collect();
        assert_eq!(loaded.len(), 3, "all three files of the day must have their own thumbnail; loaded: {loaded:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// After a file is saved its modification time changes; invalidating the calendar index
    /// reorders the day so the freshly edited artwork becomes the day's cover.
    #[test]
    fn saving_a_file_promotes_it_to_its_day_cover() {
        let dir = std::env::temp_dir().join(format!("photocraft-home-calendar-cover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.png");
        let b = dir.join("b.png");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let now = SystemTime::now();
        let set_mtime = |path: &std::path::Path, modified: SystemTime| {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(modified)).unwrap();
        };
        set_mtime(&a, now - Duration::from_millis(200));
        set_mtime(&b, now - Duration::from_millis(100));

        let folder = dir.to_string_lossy().into_owned();
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.session.edit_prefs(|prefs| prefs.interface.home_calendar_folder = folder.clone());
        let cover_of_shared_day = |app: &mut PhotocraftApp| -> String {
            let data = refresh(app);
            data.days
                .values()
                .find(|files| files.len() == 2)
                .and_then(|files| files.first().cloned())
                .expect("both files are grouped into one day")
        };
        assert!(cover_of_shared_day(&mut app).ends_with("b.png"), "the newer file is the cover at first");

        // Save rewrites a.png with a newer modification time and invalidates the index.
        std::fs::write(&a, b"updated a").unwrap();
        set_mtime(&a, now + Duration::from_millis(50));
        app.home_calendar.invalidate_files();
        assert!(cover_of_shared_day(&mut app).ends_with("a.png"), "the saved file becomes the cover immediately");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The home calendar shows a "+" on today's cell; clicking it opens New Document.
    #[test]
    fn clicking_todays_plus_opens_new_document() {
        let dir = std::env::temp_dir().join(format!("photocraft-home-calendar-plus-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("earlier.png");
        std::fs::write(&old, b"not really a png").unwrap();
        let f = std::fs::File::options().write(true).open(&old).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(SystemTime::now() - Duration::from_secs(60 * 60 * 48))).unwrap();
        drop(f);

        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.push_recent(&old.to_string_lossy());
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

        // Today has no artwork yet: its whole cell is the "+" button, labelled with the date and New file.
        let today = Local::now().date_naive();
        let label = format!("{} · {}", day_caption(crate::i18n::current().code(), today), tl!("New file"));
        let node = h.query_by_label(&label).expect("today's + button");
        assert_eq!(node.accesskit_node().role(), egui::accesskit::Role::Button);
        h.get_by_label(&label).click();
        h.run_steps(3);
        assert!(h.state().0.ui.dialogs.iter().any(|d| d.kind == crate::state::DialogKind::NewDocument), "the + opens New Document");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When today already holds artwork, its "+" badge sits over the cover and still opens New Document.
    #[test]
    fn todays_plus_badge_over_artwork_opens_new_document() {
        let dir = std::env::temp_dir().join(format!("photocraft-home-calendar-plus-badge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("today.png");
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
        assert!(h.query_by_label(&day_caption(crate::i18n::current().code(), today)).is_some(), "today's artwork cell keeps its date label");
        h.get_by_label(tl!("New file")).click();
        h.run_steps(3);
        assert!(h.state().0.ui.dialogs.iter().any(|d| d.kind == crate::state::DialogKind::NewDocument), "the + badge opens New Document");
        assert!(h.state().0.session.documents().is_empty(), "the artwork is not opened or created by the + click");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_preview_draws_over_the_home_screen() {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        let path = "/tmp/photocraft-home-preview/large.png";
        app.home_calendar.preview = Some(Preview::new(vec![path.to_owned()], 0, day_caption("en", NaiveDate::from_ymd_opt(2026, 12, 3).unwrap()), true));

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
        let mut h = egui_kittest::Harness::builder().with_size(vec2(1100.0, 2400.0)).build_ui_state(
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
        app.home_calendar.preview = Some(Preview::new(paths, 0, day_caption(crate::i18n::current().code(), Local::now().date_naive()), true));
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

    /// Writes a mid-unfold day strip so the clip and rounded card can be checked by eye.
    #[test]
    #[ignore = "writes a screenshot for visual inspection"]
    fn render_day_strip_unfold_for_visual_inspection() {
        let (mut app, dir) = visual_sample_app("stripopen");
        // Prime the calendar data first: a stale rebuild would drop the strip seeded here.
        let _ = refresh(&mut app);
        let entries = app.ui.recent_files.clone();
        app.home_calendar.strip = Some(Strip {
            date: Local::now().date_naive(),
            entries,
            anchor: Rect::from_center_size(pos2(480.0, 480.0), vec2(96.0, 96.0)),
            opened_at: 0.0,
            closing_at: None,
        });
        let mut h = egui_kittest::Harness::builder().with_size(vec2(1100.0, 820.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    // Pin the strip to the same mid-unfold moment on every frame of the harness.
                    if let Some(strip) = app.home_calendar.strip.as_mut() {
                        strip.opened_at = ui.input(|i| i.time) - 0.12;
                    }
                    visual_home(app, ui);
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(6);
        let image = h.render().expect("render the day strip");
        let out = std::env::temp_dir().join("photocraft-home-strip-unfold-visual.png");
        image.save(&out).expect("save the strip screenshot");
        eprintln!("strip screenshot: {}", out.display());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Writes a mid-growth long-press preview for a human look at the frame morph.
    #[test]
    #[ignore = "writes a screenshot for visual inspection"]
    fn render_preview_unfold_for_visual_inspection() {
        let (mut app, dir) = visual_sample_app("previewopen");
        let paths = app.ui.recent_files.clone();
        let mut preview = Preview::new(paths, 0, day_caption(crate::i18n::current().code(), Local::now().date_naive()), true);
        preview.anchor = Some(Rect::from_center_size(pos2(420.0, 420.0), vec2(96.0, 96.0)));
        preview.opened_at = Some(0.0);
        app.home_calendar.preview = Some(preview);
        let mut h = egui_kittest::Harness::builder().with_size(vec2(1100.0, 820.0)).build_ui_state(
            |ui, (app, ready): &mut (PhotocraftApp, bool)| {
                if *ready {
                    if let Some(preview) = app.home_calendar.preview.as_mut() {
                        preview.opened_at = Some(ui.input(|i| i.time) - PREVIEW_OPEN_SECONDS * 0.45);
                    }
                    show_preview(app, ui.ctx());
                }
            },
            (app, false),
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::default());
        h.state_mut().1 = true;
        h.run_steps(6);
        let image = h.render().expect("render the preview");
        let out = std::env::temp_dir().join("photocraft-home-preview-unfold-visual.png");
        image.save(&out).expect("save the preview screenshot");
        eprintln!("preview unfold screenshot: {}", out.display());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn visual_home(app: &mut PhotocraftApp, ui: &mut Ui) {
        let recent: Vec<String> = app.ui.recent_files.clone();
        let data = refresh(app);
        let area = ui.available_rect_before_wrap();
        let rail_rect = Rect::from_min_size(pos2(area.left() + 20.0, area.top() + 54.0), vec2(150.0, area.height() - 70.0));
        let content = Rect::from_min_max(pos2(rail_rect.right() + 36.0, area.top() + 54.0), pos2(area.right() - 36.0, area.bottom() - 16.0));
        let _ = ui.scope_builder(egui::UiBuilder::new().max_rect(rail_rect), |ui| {
            rail(ui, rail_rect.width(), data.as_ref(), &mut app.home_calendar, 100.0);
        });
        let _ = ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
            let _ = egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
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
        // Current month plus the two before it, so the continuous month feed has >1 section.
        let month_groups: &[(u32, &[u32])] = &[(0, &[1, 3, 5, 6, 8, 12, 18, 25]), (1, &[2, 9, 16, 23]), (2, &[4, 14])];
        let mut entries: Vec<(NaiveDate, std::path::PathBuf)> = Vec::new();
        for (group, (months_back, days)) in month_groups.iter().enumerate() {
            let first = NaiveDate::from_ymd_opt(today.year(), today.month(), 1).expect("the first of this month");
            let month = first.checked_sub_months(chrono::Months::new(*months_back)).expect("an earlier month");
            for (i, day) in days.iter().enumerate() {
                let date = month.with_day(*day).expect("a day in this month");
                let copies = if *months_back == 0 && Some(*day) == Some(today.day()) { 3 } else { 1 };
                for copy in 0..copies {
                    let path = dir.join(format!("{tag}-{}-{day:02}-{copy}.png", month.format("%Y%m")));
                    write_gradient_png(&path, (group as u8 * 31).wrapping_add(i as u8 * 17).wrapping_add(copy as u8 * 11));
                    let noon = date.and_hms_opt(12, 0, 0).expect("noon");
                    let stamp = Local.from_local_datetime(&noon).single().expect("local noon");
                    let file = std::fs::File::options().write(true).open(&path).unwrap();
                    file.set_times(std::fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(stamp.timestamp() as u64))).unwrap();
                    entries.push((date, path));
                }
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
