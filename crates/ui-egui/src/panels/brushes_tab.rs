//! Window › Brushes: the brush presets in groups, as a list (stroke preview and name) or a grid
//! of tips, with a size slider and a search field.
//!
//! The Brushes panel shows one group at a time: its header is fixed above a scrolling page, with
//! an arrow either side stepping to the group before or after (wrapping), and the group it was
//! left on is remembered across launches. A filter searches every group and stacks their
//! matches, whichever group the panel was paging.
//!
//! Presets and groups are organised like Photoshop's panel: drag a preset within its group or
//! into another group or folder (onto a preset, or onto a header to append), drag a group's or
//! folder's header onto another header to put it inside that folder (or onto the header's upper
//! edge to place it before, which reorders siblings and moves a folder out to the top level), and
//! right-click for Rename and Delete. Groups hold nested folders ([`BrushPreset::folder`],
//! e.g. an imported `.abr` file's own folders), drawn indented under their group and opened or
//! closed like groups. Every change is a `brush.presets.*` command, so it is journaled, drivable,
//! and persisted by the preset store.
//!
//! The list itself ([`preset_list`]) is shared with the Brush Preset picker (`brush_picker`), so
//! both show, pick and organise presets the same way; each keeps its own view state and the
//! picker keeps every group stacked in one scroll ([`ListLayout::paged`]).

use std::collections::BTreeMap;

use egui::{Color32, RichText, Sense, Stroke, pos2, vec2};
use photocraft_engine::paint::BrushPreset;
use photocraft_engine::BrushSettings;
use serde_json::json;

use super::brush_quick_sizes;
use crate::brush_panel::{BrushesPanelState, BrushesView, Renaming, UNGROUPED, full_uv, grouped_presets, run_or_status};
use crate::brush_preview;
use crate::state::Tool;
use crate::theme::{self, Tokens};
use crate::{PhotocraftApp, icons, widgets};

/// What a drag in the Brushes tab carries.
#[derive(Clone, Debug, PartialEq)]
pub enum BrushDrag {
    Preset(String),
    Group(String),
    /// A nested folder of a group.
    Folder {
        group: String,
        folder: Vec<String>,
    },
}

/// What a preset list does after drawing (the presets are borrowed while it draws).
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// A click: make the preset current.
    Select(String),
    /// A double-click: make the preset current and dismiss the picker showing it (Photoshop).
    Choose(String),
    /// A click in the Frequently Used tab: load that favorite's own temporary brush settings
    /// (falling back to the preset's fixed settings the first time) instead of the fixed preset.
    PickFavorite(String),
    /// View only: open or close a group or folder (by its [`folder_view_key`]; [`preset_list`]
    /// applies it to its view state).
    ToggleGroup(String),
    /// View only: page a [`ListLayout::paged`] list to this group (by its panel label).
    ShowGroup(String),
    Move {
        name: String,
        group: String,
        /// The nested folder in `group` (`None`: the command's default).
        folder: Option<Vec<String>>,
        index: Option<usize>,
    },
    /// Move a group (`folder` empty) among the groups, or a nested folder among its siblings;
    /// `before` is a group, or a sibling folder's name.
    MoveGroup {
        group: String,
        folder: Vec<String>,
        before: Option<String>,
    },
    /// Move a group (`folder` empty) or nested folder into another folder: `into` is (group,
    /// folder path, `[]` = directly in the group), or `None` for the top level (it becomes a
    /// group). `before` is a folder (or top-level group) there to land before.
    MoveInto {
        group: String,
        folder: Vec<String>,
        into: Option<(String, Vec<String>)>,
        before: Option<String>,
    },
    /// View only: show the rename bar for a preset or group ([`preset_list`] applies it).
    BeginRename(Renaming),
    /// Commit a rename typed in the rename bar.
    Rename(Renaming),
    Delete(String),
    /// Add the preset to, or take it out of, the Brushes panel's Frequently Used tab.
    ToggleFavorite(String),
    /// Delete a group (`folder` empty) or one of its nested folders, with their presets.
    DeleteGroup {
        group: String,
        folder: Vec<String>,
    },
}

/// How a preset list is laid out: the Brushes tab's, or the Brush Preset picker's (narrower,
/// denser).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListLayout {
    /// The scroll area's id and its height limit.
    pub id: &'static str,
    pub max_height: f32,
    /// Width of a grid cell (its height is 6 points more) and the grid's left indent.
    pub cell: f32,
    pub indent: f32,
    /// The Brush Preset picker's cards: a tip cell and a stroke cell on top and the name across
    /// the bottom (or, with only the tip and the name on, in the stroke's cell). Replaces the
    /// list/grid choice in the picker.
    pub cards: bool,
    /// Show one group at a time under a fixed header whose arrows page through the groups (the
    /// Brushes panel), rather than stacking every group in the one scroll (the picker).
    pub paged: bool,
    /// The rows' context menu offers Add to Frequently Used / Remove from Frequently Used (the
    /// Brushes panel); the picker leaves it out (it has no Frequently Used tab).
    pub favorites_menu: bool,
}

/// The Brushes tab's list.
pub const PANEL_LIST: ListLayout =
    ListLayout { id: "brush-presets", max_height: 400.0, cell: 52.0, indent: 20.0, cards: false, paged: true, favorites_menu: true };

/// The group key (`BrushPreset::group`) behind a panel label: ungrouped presets show as
/// [`UNGROUPED`].
pub fn group_key(presets: &[BrushPreset], label: &str) -> String {
    if label == UNGROUPED && !presets.iter().any(|p| p.group == UNGROUPED) { String::new() } else { label.to_string() }
}

/// Deepest nested folder the panel draws; deeper folders show at this depth.
pub const MAX_VIEW_DEPTH: usize = photocraft_engine::brush_preset_cmds::MAX_FOLDER_DEPTH;

/// The collapse key of a nested folder of the group shown as `label` (`label` itself for the
/// group).
pub fn folder_view_key(label: &str, folder: &[String]) -> String {
    if folder.is_empty() { label.to_string() } else { format!("{label}/{}", folder.join("/")) }
}

/// A group's content in panel order: its presets and nested folders.
#[derive(Debug)]
pub enum Node<'a> {
    Preset(&'a BrushPreset),
    Folder(FolderNode<'a>),
}

/// A nested folder and what it holds.
#[derive(Debug)]
pub struct FolderNode<'a> {
    /// The folder's path in its group.
    pub path: Vec<String>,
    pub children: Vec<Node<'a>>,
    /// Presets in it and below it.
    pub count: usize,
}

/// The tree of a group's presets (`items`, in library order): each folder appears where its first
/// preset is, presets keep their order. Paths deeper than [`MAX_VIEW_DEPTH`] are cut there.
pub fn folder_tree<'a>(items: &[&'a BrushPreset]) -> Vec<Node<'a>> {
    level(items.iter().map(|p| (p.folder.get(..p.folder.len().min(MAX_VIEW_DEPTH)).unwrap_or_default(), *p)).collect(), &[])
}

/// A preset with its folder path below the level being built.
type Entry<'a> = (&'a [String], &'a BrushPreset);

/// One level of [`folder_tree`]: `items` pairs each preset with its path below `prefix`. The
/// recursion is as deep as the longest path (at most [`MAX_VIEW_DEPTH`]).
fn level<'a>(items: Vec<Entry<'a>>, prefix: &[String]) -> Vec<Node<'a>> {
    enum Slot {
        Preset(usize),
        Folder(usize),
    }
    let mut slots = Vec::new();
    let mut folders: Vec<(&String, Vec<Entry<'a>>)> = Vec::new();
    for (i, (path, p)) in items.iter().enumerate() {
        match path.split_first() {
            None => slots.push(Slot::Preset(i)),
            Some((name, rest)) => match folders.iter_mut().position(|(n, _)| *n == name) {
                Some(k) => {
                    if let Some((_, v)) = folders.get_mut(k) {
                        v.push((rest, *p));
                    }
                }
                None => {
                    slots.push(Slot::Folder(folders.len()));
                    folders.push((name, vec![(rest, *p)]));
                }
            },
        }
    }
    let mut folders: Vec<Option<(&String, Vec<Entry<'a>>)>> = folders.into_iter().map(Some).collect();
    slots
        .into_iter()
        .filter_map(|s| match s {
            Slot::Preset(i) => items.get(i).map(|(_, p)| Node::Preset(p)),
            Slot::Folder(k) => {
                let (name, sub) = folders.get_mut(k)?.take()?;
                let path: Vec<String> = prefix.iter().cloned().chain(std::iter::once(name.clone())).collect();
                let count = sub.len();
                let children = level(sub, &path);
                Some(Node::Folder(FolderNode { path, children, count }))
            }
        })
        .collect()
}

/// Where a preset dropped onto `target` lands: (group, folder, index in that group after the
/// dragged preset is taken out). `after` = dropped on the target's lower (list) or right (grid)
/// half.
pub fn drop_target(presets: &[BrushPreset], dragged: &str, target: &str, after: bool) -> Option<(String, Vec<String>, usize)> {
    let t = presets.iter().find(|p| p.name == target)?;
    let members: Vec<&str> = presets.iter().filter(|p| p.group == t.group).map(|p| p.name.as_str()).collect();
    let tp = members.iter().position(|n| *n == target)?;
    let mut idx = tp + usize::from(after);
    if let Some(dp) = members.iter().position(|n| *n == dragged)
        && dp < idx
    {
        idx -= 1;
    }
    Some((t.group.clone(), t.folder.clone(), idx))
}

/// Apply the view-only actions to `st`; returns the rest, the commands for [`apply`].
fn view_actions(st: &mut BrushesPanelState, acts: Vec<Action>) -> Vec<Action> {
    acts.into_iter()
        .filter_map(|a| match a {
            Action::ToggleGroup(g) => {
                let c = &mut st.collapsed;
                match c.iter().position(|x| *x == g) {
                    Some(i) => drop(c.remove(i)),
                    None => c.push(g),
                }
                None
            }
            Action::BeginRename(r) => {
                st.renaming = Some(r);
                None
            }
            Action::ShowGroup(g) => {
                st.group = g;
                None
            }
            a => Some(a),
        })
        .collect()
}

/// Turn a preset list's actions into commands.
pub fn apply(app: &mut PhotocraftApp, acts: Vec<Action>) {
    for a in acts {
        match a {
            Action::Select(name) => {
                // The Brushes tab loads the preset's fixed settings; it is not a favorite slot.
                capture_active_favorite(app);
                app.ui.brushes_panel.active_favorite = None;
                run_or_status(app, "tools.setBrush", json!({ "preset": name }));
            }
            Action::Choose(name) => {
                // The double-click's first click already picked it.
                let favorite_active = app.ui.brushes_panel.active_favorite.is_some();
                if favorite_active || app.session.tools.current_preset.as_deref() != Some(name.as_str()) {
                    capture_active_favorite(app);
                    app.ui.brushes_panel.active_favorite = None;
                    run_or_status(app, "tools.setBrush", json!({ "preset": name }));
                }
            }
            Action::PickFavorite(name) => pick_favorite(app, &name),
            Action::ToggleGroup(_) | Action::BeginRename(_) | Action::ShowGroup(_) => {}
            Action::ToggleFavorite(name) => toggle_favorite(app, &name),
            Action::Move { name, group, folder, index } => {
                let mut p = json!({ "name": name, "group": group });
                if let Some(f) = folder {
                    p["folder"] = json!(f);
                }
                if let Some(i) = index {
                    p["index"] = json!(i);
                }
                run_or_status(app, "brush.presets.move", p);
            }
            Action::MoveGroup { group, folder, before } => {
                let mut p = json!({ "group": group, "before": before });
                if !folder.is_empty() {
                    p["folder"] = json!(folder);
                }
                run_or_status(app, "brush.presets.moveGroup", p);
            }
            Action::MoveInto { group, folder, into, before } => {
                let into = match into {
                    Some((g, f)) => json!({ "group": g, "folder": f }),
                    None => json!({}),
                };
                let mut p = json!({ "group": group, "into": into });
                if !folder.is_empty() {
                    p["folder"] = json!(folder);
                }
                if let Some(b) = before {
                    p["before"] = json!(b);
                }
                run_or_status(app, "brush.presets.moveGroup", p);
            }
            Action::Rename(r) => {
                let text = r.text.trim().to_string();
                let old = r.folder.last().unwrap_or(&r.name);
                if !text.is_empty() && text != *old {
                    if r.group {
                        let mut p = json!({ "group": r.name, "newName": text });
                        if !r.folder.is_empty() {
                            p["folder"] = json!(r.folder);
                        }
                        run_or_status(app, "brush.presets.renameGroup", p);
                    } else if run_or_status_ok(app, "brush.presets.rename", json!({ "name": r.name, "newName": text })) {
                        // The favorites list and the favorites' temporary copies store names, so a
                        // renamed preset keeps both under its new name.
                        rename_favorite_state(app, &r.name, &text);
                    }
                }
            }
            Action::Delete(name) => {
                if run_or_status_ok(app, "brush.presets.delete", json!({ "name": name })) {
                    remove_favorite_state(app, &name);
                }
            }
            Action::DeleteGroup { group, folder } => {
                // The deleted presets are those the group command deletes: same group, folder under
                // `folder` (or the whole group when `folder` is empty).
                let key = group_key(&app.session.tools.presets, &group);
                let removed: Vec<String> = app
                    .session
                    .tools
                    .presets
                    .iter()
                    .filter(|p| p.group == key && p.folder.starts_with(&folder))
                    .map(|p| p.name.clone())
                    .collect();
                let mut p = json!({ "group": group });
                if !folder.is_empty() {
                    p["folder"] = json!(folder);
                }
                if run_or_status_ok(app, "brush.presets.deleteGroup", p) {
                    for name in removed {
                        remove_favorite_state(app, &name);
                    }
                }
            }
        }
    }
}

/// Position of `name` in the favorites list (names match case-insensitively, like preset lookup).
fn favorite_index(favorites: &[String], name: &str) -> Option<usize> {
    favorites.iter().position(|n| n.eq_ignore_ascii_case(name))
}

/// Whether `name` is in the favorites list.
pub(crate) fn is_favorite(favorites: &[String], name: &str) -> bool {
    favorite_index(favorites, name).is_some()
}

/// The preset library's canonical spelling of `name` when it exists, else `name` itself.
fn canonical_preset_name(app: &PhotocraftApp, name: &str) -> String {
    app.session
        .tools
        .presets
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(name))
        .map_or_else(|| name.to_string(), |p| p.name.clone())
}

fn favorite_brush<'a>(map: &'a BTreeMap<String, BrushSettings>, name: &str) -> Option<&'a BrushSettings> {
    map.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, brush)| brush)
}

fn favorite_brush_remove(map: &mut BTreeMap<String, BrushSettings>, name: &str) {
    if let Some(key) = map.keys().find(|key| key.eq_ignore_ascii_case(name)).cloned() {
        map.remove(&key);
    }
}

fn favorite_brush_rename(map: &mut BTreeMap<String, BrushSettings>, old: &str, new: &str) {
    let Some(key) = map.keys().find(|key| key.eq_ignore_ascii_case(old)).cloned() else { return };
    let Some(brush) = map.remove(&key) else { return };
    if favorite_brush(map, new).is_none() {
        map.insert(new.to_string(), brush);
    }
}

/// Add `name` to the favorites with the preset's fixed settings as its first temporary copy, or
/// take it out of the favorites and drop that copy when it already is one. Adding the brush that
/// is already the live brush starts its temporary copy from the current live settings.
fn toggle_favorite(app: &mut PhotocraftApp, name: &str) {
    capture_active_favorite(app);
    let canonical = canonical_preset_name(app, name);
    let mut added = false;
    {
        let st = &mut app.ui.brushes_panel;
        match favorite_index(&st.favorites, &canonical) {
            Some(i) => {
                st.favorites.remove(i);
                favorite_brush_remove(&mut st.favorite_brushes, &canonical);
                if st.active_favorite.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&canonical)) {
                    st.active_favorite = None;
                }
            }
            None => {
                st.favorites.push(canonical.clone());
                added = true;
            }
        }
        st.favorites_dirty = true;
    }
    if added
        && app.ui.tool == Tool::Brush
        && app.ui.brush_tool == Tool::Brush
        && app.session.tools.current_preset.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&canonical))
    {
        // The brush already on screen becomes this favorite's temporary copy.
        app.ui.brushes_panel.favorite_brushes.insert(canonical.clone(), app.session.tools.brush.clone());
        app.ui.brushes_panel.active_favorite = Some(canonical);
    }
}

/// Take `name` out of the favorites list and drop its temporary copy (no-op when absent).
fn remove_favorite_state(app: &mut PhotocraftApp, name: &str) {
    let st = &mut app.ui.brushes_panel;
    let before = st.favorites.len();
    remove_favorite(&mut st.favorites, name);
    favorite_brush_remove(&mut st.favorite_brushes, name);
    if st.active_favorite.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(name)) {
        st.active_favorite = None;
    }
    if st.favorites.len() != before {
        st.favorites_dirty = true;
    }
}

/// Follow a preset rename in the favorites list, its temporary copy and the active marker.
fn rename_favorite_state(app: &mut PhotocraftApp, old: &str, new: &str) {
    let st = &mut app.ui.brushes_panel;
    rename_favorite(&mut st.favorites, old, new);
    favorite_brush_rename(&mut st.favorite_brushes, old, new);
    if st.active_favorite.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(old)) {
        st.active_favorite = Some(new.to_string());
    }
    st.favorites_dirty = true;
}

/// Capture the live brush into the active favorite's temporary copy when edits happened since the
/// last frame. Stops tracking when the tool or current preset moved away from that favorite.
pub(crate) fn capture_active_favorite(app: &mut PhotocraftApp) {
    let Some(name) = app.ui.brushes_panel.active_favorite.clone() else { return };
    let still_active = app.ui.tool == Tool::Brush
        && app.ui.brush_tool == Tool::Brush
        && app.session.tools.current_preset.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&name));
    if !still_active {
        app.ui.brushes_panel.active_favorite = None;
        return;
    }
    let canonical = canonical_preset_name(app, &name);
    let unchanged = favorite_brush(&app.ui.brushes_panel.favorite_brushes, &canonical) == Some(&app.session.tools.brush);
    if unchanged {
        return;
    }
    favorite_brush_remove(&mut app.ui.brushes_panel.favorite_brushes, &canonical);
    app.ui.brushes_panel.favorite_brushes.insert(canonical, app.session.tools.brush.clone());
    app.ui.brushes_panel.favorites_dirty = true;
}

/// Per-frame capture, called right after the brush/tool sync so a favorite keeps every temporary
/// edit (size, hardness and the rest).
pub(crate) fn sync_active_favorite(app: &mut PhotocraftApp) {
    capture_active_favorite(app);
}

/// Stop capturing edits into the active favorite (another picker or tool slot took over).
pub(crate) fn deactivate_favorite(app: &mut PhotocraftApp) {
    app.ui.brushes_panel.active_favorite = None;
}

/// Pick a favorite from the Frequently Used tab: restore its own temporary brush settings (or the
/// preset's fixed settings on the first pick), and make it the favorite edits are captured into.
fn pick_favorite(app: &mut PhotocraftApp, name: &str) {
    let Some(preset_name) = app.session.tools.presets.iter().find(|p| p.name.eq_ignore_ascii_case(name)).map(|p| p.name.clone()) else {
        return;
    };
    capture_active_favorite(app);
    let already_active = app.ui.tool == Tool::Brush
        && app.ui.brush_tool == Tool::Brush
        && app.ui.brushes_panel.active_favorite.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(&preset_name))
        && app.session.tools.current_preset.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&preset_name));
    if already_active {
        return;
    }
    if app.ui.tool != Tool::Brush {
        crate::tool_memory::select(app, Tool::Brush);
        crate::paint_mouse::sync_tool_brush(app);
    }
    app.ui.brushes_panel.active_favorite = None;
    let stored = favorite_brush(&app.ui.brushes_panel.favorite_brushes, &preset_name).cloned();
    if let Some(stored) = stored {
        let current = app.session.tools.brush.clone();
        let mut brush = crate::tool_slots::session_fields(&current, &stored);
        let _ = app.session.load_brush_tips(&mut brush);
        app.session.tools.brush = brush.clone();
        app.session.tools.current_preset = Some(preset_name.clone());
        app.session.tools.brush_changed();
        app.ui.brush_tool = Tool::Brush;
        favorite_brush_remove(&mut app.ui.brushes_panel.favorite_brushes, &preset_name);
        app.ui.brushes_panel.favorite_brushes.insert(preset_name.clone(), brush);
    } else {
        // First pick: start from the preset's fixed settings and keep that as its temporary copy.
        if !run_or_status_ok(app, "tools.setBrush", json!({ "preset": preset_name })) {
            return;
        }
        app.ui.brush_tool = Tool::Brush;
        app.ui.brushes_panel.favorite_brushes.insert(preset_name.clone(), app.session.tools.brush.clone());
    }
    app.ui.brushes_panel.active_favorite = Some(preset_name);
    app.ui.brushes_panel.favorites_dirty = true;
    crate::tool_slots::capture_live(app);
}

/// Take `name` out of the favorites list (no-op when absent).
fn remove_favorite(favorites: &mut Vec<String>, name: &str) {
    if let Some(i) = favorite_index(favorites, name) {
        favorites.remove(i);
    }
}

/// Follow a preset rename in the favorites list, keeping its position; when the new name is
/// already another favorite, the old entry goes instead of creating a duplicate.
fn rename_favorite(favorites: &mut Vec<String>, old: &str, new: &str) {
    let Some(i) = favorite_index(favorites, old) else { return };
    if favorite_index(favorites, new).is_some_and(|j| j != i) {
        favorites.remove(i);
    } else {
        favorites[i] = new.to_string();
    }
}

/// Drop favorites whose preset no longer exists in `presets`.
pub(crate) fn prune_favorites(favorites: &mut Vec<String>, presets: &[BrushPreset]) {
    favorites.retain(|n| presets.iter().any(|p| p.name.eq_ignore_ascii_case(n)));
}

/// Whether every brush preset the library will have is in `Session::tools::presets` already: a
/// background preset store (`Services::preset_store`) is still loading its user presets until the
/// first frame that attaches it (or reports it gone).
fn presets_library_ready(app: &PhotocraftApp) -> bool {
    app.services.preset_store.is_none() || app.session.preset_store.is_some()
}

/// Like [`run_or_status`], and says whether the command ran (so name-keyed state such as the
/// favorites list can follow it).
fn run_or_status_ok(app: &mut PhotocraftApp, id: &str, p: serde_json::Value) -> bool {
    match app.run(id, p) {
        Ok(_) => true,
        Err(e) => {
            app.ui.status = e;
            false
        }
    }
}

/// Is the pointer on the second half of `r` (lower in a list, right in a grid)?
fn second_half(ui: &egui::Ui, r: egui::Rect, grid: bool) -> bool {
    ui.ctx().pointer_interact_pos().is_some_and(|p| if grid { p.x > r.center().x } else { p.y > r.center().y })
}

/// Drag, drop and context menu of one preset cell or row. `favorite` is `Some(is_favorite)` in
/// the Brushes panel (the menu offers Add to / Remove from Frequently Used) and `None` in the
/// Brush Preset picker; `draggable` is off in the Frequently Used tab, where rows stay in the
/// order they were added.
fn preset_interactions(
    ui: &egui::Ui,
    resp: &egui::Response,
    r: egui::Rect,
    p: &BrushPreset,
    presets: &[BrushPreset],
    grid: bool,
    favorite: Option<bool>,
    draggable: bool,
    acts: &mut Vec<Action>,
) {
    let t = Tokens::get(ui.ctx());
    if draggable {
        resp.dnd_set_drag_payload(BrushDrag::Preset(p.name.clone()));
        if let Some(d) = resp.dnd_hover_payload::<BrushDrag>()
            && matches!(&*d, BrushDrag::Preset(n) if *n != p.name)
        {
            widgets::drop_line(ui, r, second_half(ui, r, grid), grid, &t);
        }
        if let Some(d) = resp.dnd_release_payload::<BrushDrag>()
            && let BrushDrag::Preset(n) = &*d
            && *n != p.name
            && let Some((group, folder, index)) = drop_target(presets, n, &p.name, second_half(ui, r, grid))
        {
            acts.push(Action::Move { name: n.clone(), group, folder: Some(folder), index: Some(index) });
        }
    }
    if resp.double_clicked() {
        acts.push(Action::Choose(p.name.clone()));
    } else if resp.clicked() {
        acts.push(Action::Select(p.name.clone()));
    }
    resp.context_menu(|ui| {
        if ui.button(tl!("Rename Brush…")).clicked() {
            acts.push(Action::BeginRename(Renaming { group: false, name: p.name.clone(), folder: Vec::new(), text: String::new() }));
            ui.close();
        }
        if ui.button(tl!("Delete Brush")).clicked() {
            acts.push(Action::Delete(p.name.clone()));
            ui.close();
        }
        if let Some(is_fav) = favorite {
            ui.separator();
            let label = if is_fav { tl!("Remove from Frequently Used") } else { tl!("Add to Frequently Used") };
            if ui.button(label).clicked() {
                acts.push(Action::ToggleFavorite(p.name.clone()));
                ui.close();
            }
        }
    });
}

/// Width a list row keeps for the stroke preview: 60 % of the row, so the stroke reads as the
/// row's own curve and the preset's name sits in the remaining 40 % at its right.
const STROKE_SHARE: f32 = 0.6;

/// The gap between a list row's left edge and its stroke preview.
const STROKE_PAD: f32 = 6.0;

/// Which part of a list row's height is the stroke preview (the rest pads it top and bottom).
const STROKE_ROW_SHARE: f32 = 0.78;

/// The widest a list row's stroke preview grows on a very wide panel, so a slow stroke keeps a
/// readable S instead of stretching into a line.
const STROKE_MAX_W: f32 = 460.0;

/// Where a list row's stroke preview starts (from the row's left edge) and how wide it is: 60 % of
/// the row's width, from 60 points up to [`STROKE_MAX_W`].
pub(crate) fn stroke_span(row_width: f32) -> (f32, f32) {
    let room = if row_width.is_finite() { row_width } else { 0.0 };
    (STROKE_PAD, (room * STROKE_SHARE - STROKE_PAD).clamp(60.0, STROKE_MAX_W).round())
}

/// The Brushes tab's preview size slider range: what the grid cells and list rows scale between
/// (1 = the standard size). Not the picker's cards' scale ([`crate::brush_picker::SCALE_RANGE`]).
pub(crate) const PREVIEW_SCALE_RANGE: std::ops::RangeInclusive<f32> = 0.5..=2.0;

/// The preset lists' bar: a thin solid groove with a visible thumb, drawn whether or not the pointer
/// is over the list. The theme's floating bar appeared only while the list scrolled, so the panel did
/// not read as scrollable; the groove stays, but the thumb takes the one scrollbar colour
/// ([`crate::theme::scroll_handle`]) so it matches every other bar in the app.
fn bar_scroll(ui: &mut egui::Ui) -> (egui::style::ScrollStyle, [egui::style::WidgetVisuals; 3], egui::Color32) {
    let t = Tokens::get(ui.ctx());
    let scroll = ui.style().spacing.scroll;
    let visuals = [ui.visuals().widgets.inactive, ui.visuals().widgets.hovered, ui.visuals().widgets.active];
    let extreme = ui.visuals().extreme_bg_color;
    ui.style_mut().spacing.scroll = egui::style::ScrollStyle {
        floating: false,
        bar_width: 6.0,
        bar_inner_margin: 2.0,
        bar_outer_margin: 2.0,
        foreground_color: true,
        dormant_background_opacity: 0.0,
        active_background_opacity: 0.0,
        interact_background_opacity: 0.2,
        ..scroll
    };
    ui.visuals_mut().extreme_bg_color = t.chrome;
    // A solid bar is always opaque, so the shared handle colour carries its own alpha here.
    let handle = crate::theme::scroll_handle(&t);
    let v = ui.visuals_mut();
    for wv in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active] {
        wv.fg_stroke = egui::Stroke::new(1.0, handle);
    }
    (scroll, visuals, extreme)
}

/// Puts the bar styles back after [`bar_scroll`], so rows and the pager keep the theme's colours.
fn restore_scroll(ui: &mut egui::Ui, saved: (egui::style::ScrollStyle, [egui::style::WidgetVisuals; 3], egui::Color32)) {
    let (scroll, visuals, extreme) = saved;
    ui.style_mut().spacing.scroll = scroll;
    let v = ui.visuals_mut();
    [v.widgets.inactive, v.widgets.hovered, v.widgets.active] = visuals;
    ui.visuals_mut().extreme_bg_color = extreme;
}

/// A list row's height at preview `scale` (1 = the standard 38 points, tighter than the old 44 so
/// more presets fit in the panel).
pub(crate) fn list_row_height(scale: f32) -> f32 {
    38.0 * if scale.is_finite() { scale.clamp(*PREVIEW_SCALE_RANGE.start(), *PREVIEW_SCALE_RANGE.end()) } else { 1.0 }
}

/// A grid cell's width at preview `scale` (1 = the layout's own cell).
pub(crate) fn grid_cell_width(cell: f32, scale: f32) -> f32 {
    cell * if scale.is_finite() { scale.clamp(*PREVIEW_SCALE_RANGE.start(), *PREVIEW_SCALE_RANGE.end()) } else { 1.0 }
}

#[allow(clippy::too_many_arguments)]
fn list_row(
    ui: &mut egui::Ui,
    p: &BrushPreset,
    current: bool,
    presets: &[BrushPreset],
    indent: f32,
    scale: f32,
    favorite: Option<bool>,
    draggable: bool,
    acts: &mut Vec<Action>,
) {
    let t = Tokens::get(ui.ctx());
    let row_h = list_row_height(scale);
    let sense = if draggable { Sense::click_and_drag() } else { Sense::click() };
    let (full, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), sense);
    // Rows inside nested folders are indented; the whole width stays the drop target.
    let r = egui::Rect::from_min_max(full.min + vec2(indent.min(full.width() / 2.0), 0.0), full.max);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, current, &p.name));
    if !ui.is_rect_visible(r) {
        return;
    }
    if current {
        ui.painter().rect_filled(r, t.radius_sm, t.accent_soft);
    } else if resp.hovered() {
        ui.painter().rect_filled(r, t.radius_sm, t.hover);
    }
    let pb = &p.brush;
    // The row shows the stroke it paints, not the tip: no thumbnail and no size number. The stroke
    // takes 60 % of the row's width and the name sits to its right, in what is left.
    let (x, w) = stroke_span(r.width());
    let stroke = brush_preview::stroke_texture(ui.ctx(), &format!("brushes-stroke-{w}:{}", p.name), pb, w as u32, 36, t.text);
    let sh = (row_h * STROKE_ROW_SHARE).round();
    let sr = egui::Rect::from_min_size(pos2(r.left() + x, r.center().y - sh / 2.0), vec2(w, sh));
    ui.painter().image(stroke.id(), sr, full_uv(), Color32::WHITE);
    crate::layer_row_ui::label(ui.painter(), sr.right() + 10.0, r.center().y, r.right() - 6.0, &p.name, egui::FontId::proportional(12.0), t.text_dim);
    preset_interactions(ui, &resp, r, p, presets, false, favorite, draggable, acts);
}

/// The gap between grid cells, across and down.
const GRID_GAP: f32 = 3.0;
/// The picker's cards pack tighter than the grid: their horizontal gap (the vertical one stays
/// [`GRID_GAP`]).
const CARD_GAP: f32 = 1.0;

/// The grid's columns in a list `width` points wide: how many `cell`-wide cells separated by
/// `gap` fit past the `indent`, and the left margin that centres them in the room past it. At
/// least one column.
pub(crate) fn grid_columns(width: f32, cell: f32, indent: f32, gap: f32) -> (f32, usize) {
    let room = if width.is_finite() { (width - indent).max(0.0) } else { 0.0 };
    let cols = if cell.is_finite() && cell > 0.0 { ((room + gap) / (cell + gap)).floor() } else { 1.0 };
    // `as` saturates (and NaN becomes 0), so this is a whole number from 1 to a sane bound.
    let cols = (cols as usize).clamp(1, 256);
    let used = cols as f32 * cell + (cols - 1) as f32 * gap;
    // Whole points keep the tiles' edges crisp.
    let left = indent + ((room - used) / 2.0).max(0.0).floor();
    (if left.is_finite() { left } else { 0.0 }, cols)
}

fn grid_cell(ui: &mut egui::Ui, p: &BrushPreset, current: bool, presets: &[BrushPreset], cell: f32, favorite: Option<bool>, acts: &mut Vec<Action>) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(cell, cell + 6.0), Sense::click_and_drag());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, current, &p.name));
    if !ui.is_rect_visible(r) {
        return;
    }
    if current {
        ui.painter().rect_filled(r, 3.0, t.accent_soft);
        ui.painter().rect_stroke(r, 3.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
    } else if resp.hovered() {
        ui.painter().rect_filled(r, 3.0, t.hover);
    }
    let pb = &p.brush;
    let tip = brush_preview::tip_texture(ui.ctx(), &format!("brushes-tip:{}", p.name), pb, 36, t.text);
    let side = (cell - 14.0).max(8.0);
    let ir = egui::Rect::from_center_size(pos2(r.center().x, r.top() + side / 2.0 + 4.0), vec2(side, side) * crate::brush_sections::thumb_scale(pb.size));
    ui.painter().image(tip.id(), ir, full_uv(), Color32::WHITE);
    ui.painter().text(
        pos2(r.center().x, r.bottom() - 7.0),
        egui::Align2::CENTER_CENTER,
        format!("{}", pb.size.round() as i64),
        egui::FontId::proportional(9.5),
        t.text_dim,
    );
    let resp = resp.on_hover_text(&p.name);
    preset_interactions(ui, &resp, r, p, presets, true, favorite, true, acts);
}

/// Padding, tip cell width and name row height, at scale 1; the footer slider multiplies them
/// (heights down to [`CARD_MIN_H_SCALE`]).
const CARD_PAD: f32 = 4.0;
const CARD_TIP_W: f32 = 46.0;
/// The tip thumbnail's base size at scale 1, before the footer slider and the per-preset
/// [`crate::brush_sections::thumb_scale`]: the tips read small at 28 px, so the base carries a
/// 60 % bump.
const CARD_TIP_BASE: f32 = 28.0 * 1.6;
const CARD_NAME_H: f32 = 20.0;
/// A full card's height at scale 1: the tip/stroke row takes what the name row leaves. The
/// footer slider multiplies it down to [`CARD_MIN_H_SCALE`].
const CARD_MAX_H: f32 = 70.0;
/// The widest a lone card grows at scale 1; past it the room is shared between columns.
const CARD_MAX_W: f32 = 300.0;
/// Tip alone: a grid of small [`CARD_TIP_ONLY_W`] × [`CARD_TIP_ONLY_H`] cells (scale 1).
const CARD_TIP_ONLY_W: f32 = 60.0;
const CARD_TIP_ONLY_H: f32 = 70.0;
/// Tip + name, no stroke: a grid of [`CARD_TIP_NAME_W`] × [`CARD_TIP_NAME_H`] cells (scale 1).
const CARD_TIP_NAME_W: f32 = 150.0;
const CARD_TIP_NAME_H: f32 = 70.0;
/// The footer scale's floor for heights and padding (the widths keep shrinking).
const CARD_MIN_H_SCALE: f32 = 0.60;
/// At or below this scale the tips drop their size numbers and fill their cell whole.
const CARD_COMPACT_SCALE: f32 = 0.70;
/// stay readable from the smallest card to the largest.
const CARD_NAME_FONT: f32 = 12.0;
const CARD_NUM_FONT: f32 = 11.0;
/// The cards' own fill: [`Tokens::card`] (what the picker's popup is filled with) this much
/// darker, so the cards read as tiles against it.
const CARD_BG_SHADE: f32 = 0.90;

/// The picker's cards in a list `width` points wide, `indent` past its left edge: how wide each
/// card is and how many sit in a row. A lone card fills the room up to [`CARD_MAX_W`] × `scale`
/// (wider lists leave the rest empty); from two columns on, the cards share the room, filling it
/// fully. `scale` is the picker's footer slider ([`crate::brush_picker::body`]), already floored
/// so the widths never reach zero.
fn card_columns(width: f32, indent: f32, scale: f32) -> (f32, usize) {
    let max_w = CARD_MAX_W * scale;
    let room = if width.is_finite() { (width - indent).max(0.0) } else { CARD_MAX_W };
    let cols = ((room / max_w).floor() as usize).clamp(1, 256);
    let share = (room - CARD_GAP * (cols - 1) as f32) / cols as f32;
    let card_w = if cols == 1 { room.min(max_w) } else { share };
    (if card_w.is_finite() { card_w.max(1.0) } else { CARD_MAX_W }, cols)
}

/// Is the card showing the tip alone (no name, no stroke)? Then it's a small tip cell in a grid.
fn tip_only(show: (bool, bool, bool)) -> bool {
    show == (false, false, true)
}

/// Is the card showing the tip and the name with the stroke off? Then it's a tip-and-name cell.
fn tip_and_name(show: (bool, bool, bool)) -> bool {
    show == (true, false, true)
}

/// `c` darker by `f` in gamma space, kept opaque — [`Color32::gamma_multiply`] fades the alpha
/// along with the channels, so it can't darken a fill over its own color.
fn darker(c: Color32, f: f32) -> Color32 {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied((r as f32 * f).round() as u8, (g as f32 * f).round() as u8, (b as f32 * f).round() as u8, a)
}

/// Where a card's tip thumbnail goes in its `cell`. `number_h` is the height of the size number
/// under it, `None` on compact cards (no number: the tip takes the cell whole). Otherwise the
/// number keeps a band at the bottom of the cell and the tip is centred in what's left above it,
/// at [`CARD_TIP_BASE`] × `scale` or that room's side, whichever is smaller, times the preset's
/// [`crate::brush_sections::thumb_scale`]: big brushes still read bigger than small ones, and
/// none of them reaches down over the number.
fn card_tip_rect(cell: egui::Rect, number_h: Option<f32>, size: f32, scale: f32) -> egui::Rect {
    let Some(number_h) = number_h else {
        return egui::Rect::from_center_size(cell.center(), egui::Vec2::splat((cell.width().min(cell.height()) - 2.0).max(1.0)));
    };
    // The number sits 1 pt off the cell's bottom, with a 1 pt gap above it.
    let room = egui::Rect::from_min_max(cell.min, pos2(cell.right(), (cell.bottom() - number_h - 2.0).max(cell.top())));
    let side = (CARD_TIP_BASE * scale).min(room.width().min(room.height())).max(0.0) * crate::brush_sections::thumb_scale(size);
    egui::Rect::from_center_size(room.center(), egui::Vec2::splat(if side.is_finite() { side.max(1.0) } else { 1.0 }))
}

/// One preset in the Brush Preset picker: a 2 × 2 grid whose bottom row (the name) spans both
/// columns — tip at the top left, stroke preview at the top right. A part that's off loses its
/// cell (the other takes the room): with only the tip and the name on, the name moves into the
/// stroke's cell and the bottom row is gone. At least one part is always on. `show` is the three
/// gear boxes (name, stroke, tip); `width` is the row slot the card fills (a [`card_columns`]
/// column or a fixed cell, [`CARD_TIP_ONLY_W`]/[`CARD_TIP_NAME_W`]), and `scale` the footer
/// slider: heights and padding floor at [`CARD_MIN_H_SCALE`], the text holds its 1.0 size
/// ([`CARD_NAME_FONT`], [`CARD_NUM_FONT`]), and at or below [`CARD_COMPACT_SCALE`] the tips
/// drop their size numbers and take their cell whole.
#[allow(clippy::too_many_arguments)]
fn preset_card(
    ui: &mut egui::Ui,
    p: &BrushPreset,
    current: bool,
    presets: &[BrushPreset],
    show: (bool, bool, bool),
    width: f32,
    scale: f32,
    favorite: Option<bool>,
    acts: &mut Vec<Action>,
) {
    let (show_name, show_stroke, show_tip) = show;
    let tip_only = tip_only(show);
    let compact = scale <= CARD_COMPACT_SCALE;
    let t = Tokens::get(ui.ctx());
    let name_in_top = tip_and_name(show);
    // Widths (which arrive scaled) keep narrowing with the slider and heights stop at the floor;
    // the text holds its 1.0 size — the fonts don't take the scale.
    let scale_h = scale.max(CARD_MIN_H_SCALE);
    let pad = CARD_PAD * scale;
    let pad_y = CARD_PAD * scale_h;
    let name_h = if show_name && !name_in_top { CARD_NAME_H * scale_h } else { 0.0 };
    // The tip/stroke row: the tip-only or tip-and-name card's own height less the padding, else
    // what [`CARD_MAX_H`] leaves past the padding and the name row. A card with no top part at
    // all (the name alone) has no such row.
    let top_h = if tip_only {
        (CARD_TIP_ONLY_H - CARD_PAD * 2.0) * scale_h
    } else if name_in_top {
        (CARD_TIP_NAME_H - CARD_PAD * 2.0) * scale_h
    } else if show_tip || show_stroke {
        (CARD_MAX_H - CARD_PAD * 2.0 - CARD_NAME_H) * scale_h
    } else {
        0.0
    };
    let (full, resp) = ui.allocate_exact_size(vec2(width, pad_y * 2.0 + top_h + name_h), Sense::click_and_drag());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, current, &p.name));
    if !ui.is_rect_visible(full) {
        return;
    }
    // The card is inset a little in its column; the whole column stays the drop target.
    let card = full.shrink2(vec2((4.0 * scale).min(full.width() * 0.5), 0.0));
    // Every card carries its own background, a touch darker than the popup behind it, so the
    // cards read as tiles; the current and hover fills paint over it.
    ui.painter().rect_filled(card, 3.0, darker(t.card, CARD_BG_SHADE));
    if current {
        ui.painter().rect_filled(card, 3.0, t.accent_soft);
        ui.painter().rect_stroke(card, 3.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
    } else if resp.hovered() {
        ui.painter().rect_filled(card, 3.0, t.hover);
    }
    let pb = &p.brush;
    let inner = card.shrink2(vec2(pad, pad_y));
    let top = egui::Rect::from_min_size(inner.left_top(), vec2(inner.width(), top_h));
    let mut x = top.left();
    if show_tip {
        // The tip thumbnail with the size under it (like the list row). With the tip alone the
        // cell takes the whole card, so the thumbnail is centred in it (the tip-only grid).
        // Compact cards drop the number — it wouldn't fit — and the tip takes the cell whole.
        let tip_w = if tip_only { top.width() } else { (CARD_TIP_W * scale).min(top.width() * 0.5) };
        let cell = egui::Rect::from_min_size(top.left_top(), vec2(tip_w, top_h));
        let tip = brush_preview::tip_texture(ui.ctx(), &format!("brushes-tip:{}", p.name), pb, 36, t.text);
        let number =
            (!compact).then(|| ui.painter().layout_no_wrap(format!("{}", pb.size.round() as i64), egui::FontId::proportional(CARD_NUM_FONT), t.text_faint));
        let tr = card_tip_rect(cell, number.as_ref().map(|g| g.size().y), pb.size, scale);
        ui.painter().image(tip.id(), tr, full_uv(), Color32::WHITE);
        if let Some(g) = number {
            let at = pos2(cell.center().x - g.size().x / 2.0, cell.bottom() - 1.0 - g.size().y);
            ui.painter().galley(at, g, t.text_faint);
        }
        x = cell.right();
    }
    if show_stroke || name_in_top {
        // The stroke preview, or the name where it goes when the stroke is hidden.
        let cell = egui::Rect::from_min_max(pos2(x, top.top()), top.right_bottom());
        if show_stroke {
            let cw = if cell.width().is_finite() { cell.width().max(1.0) } else { 1.0 };
            let w = ((cw - 16.0 * scale).clamp(24.0 * scale, 260.0 * scale)).min(cw).max(1.0).round();
            let h = (36.0 * scale_h).round().max(1.0) as u32;
            let stroke = brush_preview::stroke_texture(ui.ctx(), &format!("brushes-stroke-{w}:{}", p.name), pb, w as u32, h, t.text);
            let sr = egui::Rect::from_min_size(pos2(cell.left() + 8.0 * scale, cell.center().y - 18.0 * scale_h), vec2(w, 36.0 * scale_h));
            ui.painter().image(stroke.id(), sr, full_uv(), Color32::WHITE);
        } else {
            crate::layer_row_ui::label(
                ui.painter(),
                cell.left() + 8.0 * scale,
                cell.center().y,
                cell.right() - 6.0 * scale,
                &p.name,
                egui::FontId::proportional(CARD_NAME_FONT),
                t.text_dim,
            );
        }
    }
    if name_h > 0.0 {
        // The merged bottom row: the name across the whole card.
        let cell = egui::Rect::from_min_size(pos2(inner.left(), top.bottom()), vec2(inner.width(), name_h));
        crate::layer_row_ui::label(
            ui.painter(),
            cell.left() + 6.0 * scale,
            cell.center().y,
            cell.right() - 6.0 * scale,
            &p.name,
            egui::FontId::proportional(CARD_NAME_FONT),
            t.text_dim,
        );
    }
    let resp = resp.on_hover_text(&p.name);
    // A tip-only card's grid drops between columns, like the Brushes tab's: the rest drop between
    // rows (there is a row under the tip there).
    preset_interactions(ui, &resp, card, p, presets, tip_only, favorite, true, acts);
}

/// Indent of one nested folder level.
const FOLDER_INDENT: f32 = 16.0;

/// What dropping the group or folder (`src_group`, `src_folder`; a group when `src_folder` is
/// empty) on the header of (`group`, `folder`) does, as in Photoshop's Brushes panel: on the
/// header's upper edge (`edge`) it lands before that folder, next to it (reordering when they are
/// siblings); anywhere else it goes into that folder. `None` when the drop does nothing: onto
/// itself, into one of its own folders, or into the folder it is already in.
pub fn folder_drop(src_group: &str, src_folder: &[String], group: &str, folder: &[String], edge: bool) -> Option<Action> {
    if src_group == group && folder.starts_with(src_folder) {
        return None;
    }
    let src = (src_group.to_string(), src_folder.to_vec());
    if !edge {
        let parent = src_folder.split_last().map(|(_, p)| p);
        if src_group == group && parent == Some(folder) {
            return None;
        }
        return Some(Action::MoveInto { group: src.0, folder: src.1, into: Some((group.to_string(), folder.to_vec())), before: None });
    }
    match folder.split_last() {
        // Before a top-level group: groups reorder; a nested folder moves out to the top level.
        None if src_folder.is_empty() => Some(Action::MoveGroup { group: src.0, folder: src.1, before: Some(group.to_string()) }),
        None => Some(Action::MoveInto { group: src.0, folder: src.1, into: None, before: Some(group.to_string()) }),
        Some((leaf, parent)) => {
            let sibling = src_group == group && src_folder.split_last().map(|(_, p)| p) == Some(parent);
            if sibling {
                Some(Action::MoveGroup { group: src.0, folder: src.1, before: Some(leaf.clone()) })
            } else {
                Some(Action::MoveInto { group: src.0, folder: src.1, into: Some((group.to_string(), parent.to_vec())), before: Some(leaf.clone()) })
            }
        }
    }
}

/// A group's or nested folder's header: chevron, folder, name, count. Click toggles; a group or
/// folder dragged here lands before it (its upper edge) or goes into it ([`folder_drop`]); a
/// preset dropped here moves to the end of the group or folder. `key` is the group key, `folder` the nested folder's path (empty for the
/// group), `label` the group's panel label.
fn group_header(ui: &mut egui::Ui, label: &str, key: &str, folder: &[String], open: bool, count: usize, acts: &mut Vec<Action>) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click_and_drag());
    if resp.hovered() {
        ui.painter().rect_filled(r, t.radius_sm, t.hover);
    }
    let shown = folder.last().map_or(label, String::as_str);
    let x = r.left() + 4.0 + FOLDER_INDENT * folder.len().min(MAX_VIEW_DEPTH) as f32;
    icons::paint(
        ui,
        egui::Rect::from_min_size(pos2(x, r.center().y - 7.0), vec2(14.0, 14.0)),
        if open { "chevron-down" } else { "chevron-right" },
        12.0,
        t.text_dim,
    );
    icons::paint(
        ui,
        egui::Rect::from_min_size(pos2(x + 18.0, r.center().y - 8.0), vec2(16.0, 16.0)),
        if open { "folder-open" } else { "folder" },
        14.0,
        t.icon,
    );
    let font = if folder.is_empty() { theme::semibold(12.0) } else { theme::medium(12.0) };
    ui.painter().text(pos2(x + 40.0, r.center().y), egui::Align2::LEFT_CENTER, shown, font, t.text);
    ui.painter().text(pos2(r.right() - 8.0, r.center().y), egui::Align2::RIGHT_CENTER, count.to_string(), theme::medium(11.0), t.text_faint);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::DisclosureTriangle, true, shown));
    let me = match folder {
        [] => BrushDrag::Group(key.to_string()),
        f => BrushDrag::Folder { group: key.to_string(), folder: f.to_vec() },
    };
    resp.dnd_set_drag_payload(me);
    // The upper third of the header places a dragged folder before this one; the rest drops it in.
    let edge = ui.ctx().pointer_interact_pos().is_some_and(|p| p.y < r.top() + r.height() / 3.0);
    let folder_action = |d: &BrushDrag| match d {
        BrushDrag::Group(g) => folder_drop(g, &[], key, folder, edge),
        BrushDrag::Folder { group, folder: f } => folder_drop(group, f, key, folder, edge),
        BrushDrag::Preset(_) => None,
    };
    if let Some(d) = resp.dnd_hover_payload::<BrushDrag>() {
        match (&*d, folder_action(&d)) {
            (BrushDrag::Preset(_), _) | (_, Some(Action::MoveInto { before: None, .. })) => {
                ui.painter().rect_stroke(r, t.radius_sm, Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
            }
            (_, Some(_)) => widgets::drop_line(ui, r, false, false, &t),
            _ => {}
        }
    }
    if let Some(d) = resp.dnd_release_payload::<BrushDrag>() {
        match &*d {
            BrushDrag::Preset(n) => acts.push(Action::Move { name: n.clone(), group: key.to_string(), folder: Some(folder.to_vec()), index: None }),
            other => acts.extend(folder_action(other)),
        }
    }
    if resp.clicked() {
        acts.push(Action::ToggleGroup(folder_view_key(label, folder)));
    }
    resp.context_menu(|ui| {
        if ui.button(tl!("Rename Group…")).clicked() {
            acts.push(Action::BeginRename(Renaming { group: true, name: key.to_string(), folder: folder.to_vec(), text: String::new() }));
            ui.close();
        }
        if ui.button(tl!("Delete Group")).clicked() {
            acts.push(Action::DeleteGroup { group: key.to_string(), folder: folder.to_vec() });
            ui.close();
        }
    });
}

/// How a group's content is drawn.
struct Draw<'a> {
    label: &'a str,
    key: &'a str,
    presets: &'a [BrushPreset],
    /// The selected preset's name (by identity, so look-alike duplicates stay distinct).
    current: Option<&'a str>,
    collapsed: &'a [String],
    grid: bool,
    layout: ListLayout,
    /// The picker cards' parts — name, stroke, tip — from the gear's boxes.
    show: (bool, bool, bool),
    /// The picker cards' size scale (its footer slider, 1 = standard): multiplies [`CARD_MAX_W`]
    /// and [`CARD_MAX_H`], or [`CARD_TIP_ONLY_W`]/[`CARD_TIP_ONLY_H`] for tip-only cards and
    /// [`CARD_TIP_NAME_W`]/[`CARD_TIP_NAME_H`] for tip-and-name ones; the text holds its 1.0
    /// size ([`CARD_NAME_FONT`], [`CARD_NUM_FONT`]); at or below [`CARD_COMPACT_SCALE`] the tips
    /// drop their size numbers.
    scale: f32,
    /// Preset names in the Brushes panel's Frequently Used list (empty in the picker), for the
    /// context menu's Add to / Remove from Frequently Used.
    favorites: &'a [String],
    /// Whether the context menu offers the Frequently Used toggle at all ([`ListLayout::favorites_menu`]).
    favorites_menu: bool,
}

/// Draw `nodes` (a group's or folder's content) at nesting `depth`: runs of presets as rows or a
/// grid, nested folders as headers with their content below when open. `depth` is bounded by
/// [`folder_tree`] (paths are cut at [`MAX_VIEW_DEPTH`]).
fn draw_nodes(ui: &mut egui::Ui, d: &Draw, nodes: &[Node], depth: usize, acts: &mut Vec<Action>) {
    let indent = FOLDER_INDENT * depth as f32;
    let mut run: Vec<&BrushPreset> = Vec::new();
    let flush = |ui: &mut egui::Ui, run: &mut Vec<&BrushPreset>, acts: &mut Vec<Action>| {
        if run.is_empty() {
            return;
        }
        if d.layout.cards {
            // The picker's cards: [`card_columns`] cards sharing each row, a centred grid of
            // small [`CARD_TIP_ONLY_W`] cells, or card-wide [`CARD_TIP_NAME_W`] cells snapped
            // to the indent like the full-card rows. The scale floors at the slider's own
            // bottom end.
            let scale = d.scale.max(*crate::brush_picker::SCALE_RANGE.start());
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = vec2(CARD_GAP, GRID_GAP);
                let fixed = if tip_only(d.show) {
                    Some(CARD_TIP_ONLY_W * scale)
                } else if tip_and_name(d.show) {
                    Some(CARD_TIP_NAME_W * scale)
                } else {
                    None
                };
                if let Some(cell) = fixed {
                    // Tip-only cells centre their whole columns like a grid; the card-sized
                    // tip-and-name cells start at the indent.
                    let (mut left, cols) = grid_columns(ui.available_width(), cell, indent, CARD_GAP);
                    if tip_and_name(d.show) {
                        left = indent;
                    }
                    for row in run.chunks(cols) {
                        ui.horizontal(|ui| {
                            ui.add_space(left);
                            for p in row {
                                let favorite = d.favorites_menu.then(|| is_favorite(d.favorites, &p.name));
                                preset_card(ui, p, d.current.is_some_and(|n| p.name.eq_ignore_ascii_case(n)), d.presets, d.show, cell, scale, favorite, acts);
                            }
                        });
                    }
                } else {
                    let (card_w, cols) = card_columns(ui.available_width(), indent, scale);
                    for row in run.chunks(cols) {
                        ui.horizontal(|ui| {
                            ui.add_space(indent);
                            for p in row {
                                let favorite = d.favorites_menu.then(|| is_favorite(d.favorites, &p.name));
                                preset_card(ui, p, d.current.is_some_and(|n| p.name.eq_ignore_ascii_case(n)), d.presets, d.show, card_w, scale, favorite, acts);
                            }
                        });
                    }
                }
            });
        } else if d.grid {
            // Rows of whole columns, each with the same margin: a wrapped row indented only
            // its first line and left the spare width on the right.
            let (left, cols) = grid_columns(ui.available_width(), grid_cell_width(d.layout.cell, d.scale), d.layout.indent + indent, GRID_GAP);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = vec2(GRID_GAP, GRID_GAP);
                for row in run.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.add_space(left);
                        for p in row {
                            let favorite = d.favorites_menu.then(|| is_favorite(d.favorites, &p.name));
                            grid_cell(
                                ui,
                                p,
                                d.current.is_some_and(|n| p.name.eq_ignore_ascii_case(n)),
                                d.presets,
                                grid_cell_width(d.layout.cell, d.scale),
                                favorite,
                                acts,
                            );
                        }
                    });
                }
            });
        } else {
            for p in run.iter() {
                let favorite = d.favorites_menu.then(|| is_favorite(d.favorites, &p.name));
                list_row(ui, p, d.current.is_some_and(|n| p.name.eq_ignore_ascii_case(n)), d.presets, indent, d.scale, favorite, true, acts);
            }
        }
        run.clear();
    };
    for n in nodes {
        match n {
            Node::Preset(p) => run.push(p),
            Node::Folder(f) => {
                flush(ui, &mut run, acts);
                let open = !d.collapsed.contains(&folder_view_key(d.label, &f.path));
                group_header(ui, d.label, d.key, &f.path, open, f.count, acts);
                if open && depth < MAX_VIEW_DEPTH {
                    draw_nodes(ui, d, &f.children, depth + 1, acts);
                }
            }
        }
    }
    flush(ui, &mut run, acts);
}

/// The rename bar shown while a preset or group is being renamed. Enter or OK renames, Escape or
/// Cancel stops.
fn rename_bar(ui: &mut egui::Ui, st: &mut BrushesPanelState, acts: &mut Vec<Action>) {
    let Some(r) = st.renaming.as_mut() else { return };
    let t = Tokens::get(ui.ctx());
    if r.text.is_empty() {
        r.text = r.folder.last().unwrap_or(&r.name).clone();
    }
    let mut done = false;
    ui.horizontal(|ui| {
        let name_label = ui.label(RichText::new(if r.group { tl!("Group name") } else { tl!("Brush name") }).color(t.text_dim));
        let resp = ui
            .add(egui::TextEdit::singleline(&mut r.text).desired_width((ui.available_width() - 140.0).max(60.0)).id_salt("brush-rename"))
            .labelled_by(name_label.id);
        if !resp.has_focus() && !resp.lost_focus() {
            resp.request_focus();
        }
        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let clicked = widgets::dialog_buttons(
            ui,
            &[
                widgets::DialogButton::new(widgets::ButtonRole::Default, tl!("OK"), 52.0),
                widgets::DialogButton::new(widgets::ButtonRole::Cancel, tl!("Cancel"), 60.0),
            ],
        );
        if clicked == Some(widgets::ButtonRole::Default) || enter {
            acts.push(Action::Rename(r.clone()));
            done = true;
        }
        if clicked == Some(widgets::ButtonRole::Cancel) || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            done = true;
        }
    });
    if done {
        st.renaming = None;
    }
    ui.add_space(4.0);
}

/// The height of a paged list's fixed group header; its page scrolls under it.
const PAGER_H: f32 = 24.0;

/// The groups `presets` shows, in panel order, each with the presets matching `filter` (a group
/// with no match is left out).
fn visible_groups<'a>(presets: &'a [BrushPreset], filter: &str) -> Vec<(String, Vec<&'a BrushPreset>)> {
    grouped_presets(presets)
        .into_iter()
        .filter_map(|(label, items)| {
            let items: Vec<&BrushPreset> = items
                .into_iter()
                .filter_map(|i| presets.get(i))
                .filter(|p| filter.is_empty() || p.name.to_lowercase().contains(filter))
                .collect();
            (!items.is_empty()).then_some((label, items))
        })
        .collect()
}

/// Which page a paged list shows: the group the panel was left on while it still exists, else
/// the group of the preset the tool has (so the brush `last_brush` restored opens on its page),
/// else the first group.
fn shown_group(groups: &[(String, Vec<&BrushPreset>)], remembered: &str, current: Option<&str>) -> Option<usize> {
    if let Some(i) = groups.iter().position(|(g, _)| g == remembered) {
        return Some(i);
    }
    if let Some(name) = current
        && let Some(i) = groups.iter().position(|(_, items)| items.iter().any(|p| p.name.eq_ignore_ascii_case(name)))
    {
        return Some(i);
    }
    (!groups.is_empty()).then_some(0)
}

/// A [`ListLayout::paged`] list: the shown group's header fixed at the top, its rows (or grid
/// cells) scrolling under it. The header's chevrons page through `groups`, wrapping at either
/// end; presets dropped on the header move to the end of the group.
fn paged_groups(
    ui: &mut egui::Ui,
    presets: &[BrushPreset],
    current: Option<&str>,
    st: &BrushesPanelState,
    layout: ListLayout,
    groups: &[(String, Vec<&BrushPreset>)],
    grid: bool,
    show: (bool, bool, bool),
    acts: &mut Vec<Action>,
) {
    let Some(shown) = shown_group(groups, &st.group, current) else { return };
    let Some((label, items)) = groups.get(shown) else { return };
    let key = group_key(presets, label);
    let before = if shown == 0 { groups.len().saturating_sub(1) } else { shown - 1 };
    let next = (shown + 1) % groups.len();
    let paged = groups.len() > 1;
    pager_header(ui, label, &key, items.len(), if paged { groups.get(before).map(|(l, _)| l.as_str()) } else { None }, if paged { groups.get(next).map(|(l, _)| l.as_str()) } else { None }, acts);
    ui.add_space(4.0);
    let content_height = (layout.max_height - PAGER_H - 4.0).max(80.0);
    // Each page keeps its scroll offset, so paging back to a group lands where it was left. The
    // bar stays on screen instead of floating in only while the list scrolls.
    let saved_bar = bar_scroll(ui);
    egui::ScrollArea::vertical()
        .id_salt((layout.id, label.as_str()))
        .max_height(content_height)
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .auto_shrink([false, true])
        .show(ui, |ui| {
        // A preset dragged to the page's edge scrolls it, as in the stacked list (#5741).
        let dragging = egui::DragAndDrop::has_payload_of_type::<BrushDrag>(ui.ctx()) && ui.input(|i| i.pointer.primary_down());
        let pointer = ui.ctx().pointer_interact_pos();
        let delta = crate::panels::layer_drag_edge_scroll(pointer, ui.clip_rect(), dragging, ui.input(|i| i.stable_dt));
        if delta != 0.0 {
            ui.scroll_with_delta(vec2(0.0, delta));
            ui.ctx().request_repaint();
        }
        ui.spacing_mut().item_spacing.y = 1.0;
        let d = Draw {
            label: label.as_str(),
            key: &key,
            presets,
            current,
            collapsed: &st.collapsed,
            grid,
            layout,
            show,
            scale: st.scale,
            favorites: &st.favorites,
            favorites_menu: layout.favorites_menu,
        };
        draw_nodes(ui, &d, &folder_tree(items), 0, acts);
        ui.add_space(2.0);
    });
    restore_scroll(ui, saved_bar);
}

/// The paged list's fixed group header: a chevron at either end pages to `before` or `after`
/// (drawn faint and inert when `groups` has one group), with the folder, the group's name and its
/// count between them. Right-click renames or deletes the group.
fn pager_header(ui: &mut egui::Ui, label: &str, key: &str, count: usize, before: Option<&str>, after: Option<&str>, acts: &mut Vec<Action>) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), PAGER_H), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::DisclosureTriangle, true, label));
    let arrow = 20.0;
    let prev_rect = egui::Rect::from_center_size(pos2(r.left() + 2.0 + arrow / 2.0, r.center().y), vec2(arrow, arrow));
    let next_rect = egui::Rect::from_center_size(pos2(r.right() - 2.0 - arrow / 2.0, r.center().y), vec2(arrow, arrow));
    if pager_arrow(ui, prev_rect, "chevron-left", tl!("Previous brush group"), before.is_some()) {
        if let Some(b) = before {
            acts.push(Action::ShowGroup(b.to_string()));
        }
    }
    if pager_arrow(ui, next_rect, "chevron-right", tl!("Next brush group"), after.is_some()) {
        if let Some(a) = after {
            acts.push(Action::ShowGroup(a.to_string()));
        }
    }
    let x = prev_rect.right() + 6.0;
    icons::paint(ui, egui::Rect::from_min_size(pos2(x, r.center().y - 8.0), vec2(16.0, 16.0)), "folder-open", 14.0, t.icon);
    let count_at = next_rect.left() - 8.0;
    crate::layer_row_ui::label(ui.painter(), x + 22.0, r.center().y, count_at - 22.0, label, theme::semibold(12.0), t.text);
    ui.painter().text(pos2(count_at, r.center().y), egui::Align2::RIGHT_CENTER, count.to_string(), theme::medium(11.0), t.text_faint);
    if resp.dnd_hover_payload::<BrushDrag>().is_some_and(|d| matches!(&*d, BrushDrag::Preset(_))) {
        ui.painter().rect_stroke(r, t.radius_sm, Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
    }
    if let Some(d) = resp.dnd_release_payload::<BrushDrag>() {
        if let BrushDrag::Preset(n) = &*d {
            acts.push(Action::Move { name: n.clone(), group: key.to_string(), folder: Some(Vec::new()), index: None });
        }
    }
    resp.context_menu(|ui| {
        if ui.button(tl!("Rename Group…")).clicked() {
            acts.push(Action::BeginRename(Renaming { group: true, name: key.to_string(), folder: Vec::new(), text: String::new() }));
            ui.close();
        }
        if ui.button(tl!("Delete Group")).clicked() {
            acts.push(Action::DeleteGroup { group: key.to_string(), folder: Vec::new() });
            ui.close();
        }
    });
}

/// A paged header's chevron: hover highlight and the arrow, `enabled` where a neighbouring group
/// exists. Returns whether it was clicked.
fn pager_arrow(ui: &egui::Ui, rect: egui::Rect, icon: &str, label: &str, enabled: bool) -> bool {
    let t = Tokens::get(ui.ctx());
    let resp = ui.interact(rect, ui.id().with(("brush-page", icon)), if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    let hot = enabled && resp.hovered();
    if hot {
        ui.painter().rect_filled(rect, t.radius_sm, t.hover);
    }
    icons::paint(ui, rect, icon, 12.0, if !enabled { t.text_faint } else if hot { t.text } else { t.text_dim });
    enabled && resp.on_hover_text(label).clicked()
}

/// The presets in their groups, filtered by `st.filter`, as rows or tip cells (`st.view`) or as
/// the picker's cards (`layout.cards`, drawn from the `st.show_*` parts), with the rename bar
/// above them while a rename is open. `current` is the selected preset's name: selection is by
/// identity, so it survives edits and tells look-alike duplicates apart. Group toggles, paging and
/// renames update `st`; the returned actions are commands for [`apply`].
pub fn preset_list(ui: &mut egui::Ui, presets: &[BrushPreset], current: Option<&str>, st: &mut BrushesPanelState, layout: ListLayout) -> Vec<Action> {
    let mut acts = Vec::new();
    let before = ui.available_height();
    rename_bar(ui, st, &mut acts);
    // The rename bar sits above the list inside the same fixed height: give it its room back.
    let layout = ListLayout { max_height: (layout.max_height - (before - ui.available_height()).max(0.0)).max(80.0), ..layout };
    let filter = st.filter.trim().to_lowercase();
    let grid = st.view == BrushesView::Grid;
    let show = (st.show_name, st.show_stroke, st.show_tip);
    let groups = visible_groups(presets, &filter);
    if groups.is_empty() {
        ui.label(RichText::new(tl!("No brush presets")).color(Tokens::get(ui.ctx()).text_faint));
    } else if layout.paged && filter.is_empty() {
        paged_groups(ui, presets, current, st, layout, &groups, grid, show, &mut acts);
    } else {
        // The picker stacks every group in one scroll, and a filter shows every group's matches
        // (searching across the whole library, not only the group the panel was paging).
        let collapsed = &st.collapsed;
        let favorites: Vec<String> = if layout.favorites_menu { st.favorites.clone() } else { Vec::new() };
        // A filter's list and the picker's stacked list keep their bar on screen too.
        let saved_bar = bar_scroll(ui);
        egui::ScrollArea::vertical()
            .id_salt(layout.id)
            .max_height(layout.max_height)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .auto_shrink([false, true])
            .show(ui, |ui| {
            // A preset, group or folder dragged to the list's top or bottom edge (or past it) scrolls
            // the list, as the Layers panel's rows do, so it can be dropped on rows out of view (#5741).
            let dragging = egui::DragAndDrop::has_payload_of_type::<BrushDrag>(ui.ctx()) && ui.input(|i| i.pointer.primary_down());
            let pointer = ui.ctx().pointer_interact_pos();
            let delta = crate::panels::layer_drag_edge_scroll(pointer, ui.clip_rect(), dragging, ui.input(|i| i.stable_dt));
            if delta != 0.0 {
                ui.scroll_with_delta(vec2(0.0, delta));
                ui.ctx().request_repaint();
            }
            ui.spacing_mut().item_spacing.y = 1.0;
            for (label, items) in groups {
                let key = group_key(presets, &label);
                let open = !filter.is_empty() || !collapsed.contains(&label);
                group_header(ui, &label, &key, &[], open, items.len(), &mut acts);
                if !open {
                    continue;
                }
                let d = Draw {
                    label: &label,
                    key: &key,
                    presets,
                    current,
                    collapsed,
                    grid,
                    layout,
                    show,
                    scale: st.scale,
                    favorites: &favorites,
                    favorites_menu: layout.favorites_menu,
                };
                draw_nodes(ui, &d, &folder_tree(&items), 0, &mut acts);
                ui.add_space(2.0);
            }
        });
        restore_scroll(ui, saved_bar);
    }
    // The dragged preset or group follows the pointer.
    if let Some(d) = egui::DragAndDrop::payload::<BrushDrag>(ui.ctx())
        && let Some(p) = ui.ctx().pointer_interact_pos()
    {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        let name = match &*d {
            BrushDrag::Preset(n) => n.clone(),
            BrushDrag::Group(g) => {
                if g.is_empty() {
                    UNGROUPED.to_string()
                } else {
                    g.clone()
                }
            }
            BrushDrag::Folder { folder, .. } => folder.last().cloned().unwrap_or_default(),
        };
        egui::Area::new(egui::Id::unique(("brush-drag-label", layout.id))).order(egui::Order::Tooltip).fixed_pos(p + vec2(12.0, 8.0)).interactable(false).show(
            ui.ctx(),
            |ui| {
                if matches!(&*d, BrushDrag::Preset(_)) {
                    ui.set_opacity(0.8);
                }
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if let BrushDrag::Preset(n) = &*d
                            && let Some(preset) = presets.iter().find(|preset| preset.name == *n)
                        {
                            let brush = &preset.brush;
                            let tip = brush_preview::tip_texture(
                                ui.ctx(),
                                &format!("brushes-drag-tip:{}", preset.name),
                                brush,
                                36,
                                Tokens::get(ui.ctx()).text,
                            );
                            ui.add(egui::Image::new(&tip).fit_to_exact_size(vec2(36.0, 36.0)).alt_text(&preset.name));
                        }
                        ui.label(name);
                    });
                });
            },
        );
    }
    view_actions(st, acts)
}

/// Run `body` in the area above the Brushes panel's fixed quick-size footer, then draw the
/// footer at the bottom. The footer's height depends only on the panel's width
/// ([`brush_quick_sizes::panel_grid_height`]), so stretching the panel vertically only grows the
/// area `body` gets: the search row, the group header and the scrolling list. Window › Show Quick
/// Sizes turns the footer off; the body then gets the whole panel.
fn tab_frame(app: &mut PhotocraftApp, ui: &mut egui::Ui, mut body: impl FnMut(&mut PhotocraftApp, &mut egui::Ui)) {
    let t = Tokens::get(ui.ctx());
    let outer = ui.available_rect_before_wrap();
    let inner_w = outer.width().max(180.0);
    let show_quick_sizes = app.ui.panels.show_quick_sizes;
    let footer_h = if show_quick_sizes { brush_quick_sizes::panel_grid_height(inner_w).min(outer.height()) } else { 0.0 };
    let body_h = (outer.height() - footer_h).max(0.0);
    let body_rect = egui::Rect::from_min_size(outer.min, vec2(outer.width(), body_h));
    let footer_rect = egui::Rect::from_min_max(pos2(outer.left(), body_rect.bottom()), outer.max);
    let mut body_ui = ui.new_child(egui::UiBuilder::new().max_rect(body_rect).layout(egui::Layout::top_down(egui::Align::Min)));
    body_ui.set_clip_rect(body_ui.clip_rect().intersect(body_rect));
    body(app, &mut body_ui);
    if show_quick_sizes {
        let mut footer_ui = ui.new_child(egui::UiBuilder::new().max_rect(footer_rect).layout(egui::Layout::top_down(egui::Align::Min)));
        draw_quick_sizes_footer(app, &mut footer_ui, &t, inner_w);
    }
    ui.allocate_rect(outer, Sense::hover());
}

/// The quick-size footer: the 1 pt divider, then the 23 size buttons in the grid
/// [`brush_quick_sizes::panel_grid`] lays out. The clicked size goes through the same
/// `tools.setBrush` gesture as the options bar's quick-size row.
fn draw_quick_sizes_footer(app: &mut PhotocraftApp, ui: &mut egui::Ui, t: &Tokens, inner_w: f32) {
    ui.add_space(brush_quick_sizes::PANEL_PAD_TOP);
    let (line, _) = ui.allocate_exact_size(vec2(inner_w, 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0.0, t.separator);
    ui.add_space(brush_quick_sizes::PANEL_DIVIDER_GAP);
    brush_quick_sizes::panel_grid(app, ui, t, inner_w);
    ui.add_space(brush_quick_sizes::PANEL_PAD_BOTTOM);
}

/// Width the Brushes group's tab strip reserves for the preset search box ([`tab_search`]) drawn
/// right after the panel tabs. `panel_width` is the dock column's width; the strip shares it
/// between the tabs, this box, the drag bar and the group header, and craft-ui squeezes the
/// widest tab when the row is still too narrow.
pub(crate) fn tab_search_width(panel_width: f32, d_template: bool) -> f32 {
    // The header's grip and ☰ (plus ⋯ outside the D template), the drag bar, and the two short
    // tabs 画笔 | 常用.
    let header = if d_template { 52.0 } else { 80.0 };
    let drag_bar = 40.0;
    let tabs = 98.0;
    (panel_width - header - drag_bar - tabs).clamp(72.0, 220.0)
}

/// The preset search box in the Brushes group's tab strip, to the right of the panel tabs: the
/// same filter for the Brushes and the Frequently Used tab, now inline beside the tabs instead of
/// on a row of its own above the list.
pub(crate) fn tab_search(ui: &mut egui::Ui, filter: &mut String) {
    let t = Tokens::get(ui.ctx());
    let strip = ui.max_rect();
    let h = (strip.height() - 4.0).clamp(18.0, widgets::TEXT_FIELD_H);
    // A small gap after the last tab, like the reference layout.
    let field_w = (strip.width() - 4.0).max(24.0);
    let rect = egui::Rect::from_center_size(pos2(strip.left() + 4.0 + field_w * 0.5, strip.center().y), vec2(field_w, h));
    let field_resp = ui.interact(rect, ui.id().with("brush-search-hit"), Sense::click());
    ui.painter().rect_filled(rect, t.radius_sm, t.field);
    if !t.bevel {
        ui.painter().rect_stroke(rect, t.radius_sm, Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
    }
    let icon = egui::Rect::from_center_size(pos2(rect.left() + 13.0, rect.center().y), vec2(16.0, 16.0));
    icons::paint(ui, icon, "search", 13.0, t.text_faint);
    let text_rect = egui::Rect::from_min_max(pos2(rect.left() + 23.0, rect.top() + 1.0), pos2(rect.right() - 3.0, rect.bottom() - 1.0));
    let mut child =
        ui.new_child(egui::UiBuilder::new().max_rect(text_rect).layout(egui::Layout::centered_and_justified(egui::Direction::TopDown)));
    child.spacing_mut().interact_size.y = text_rect.height();
    child.style_mut().visuals.selection.bg_fill = t.field_selection();
    let edit = egui::TextEdit::singleline(filter)
        .id(ui.id().with("brush-search"))
        .hint_text(tl!("Search Brushes").to_owned())
        .frame(egui::Frame::NONE)
        .font(egui::FontId::proportional(12.5))
        .text_color(t.text)
        .min_size(text_rect.size())
        .align(egui::Align2::LEFT_CENTER)
        .char_limit(widgets::TEXT_FIELD_LIMIT);
    let text_resp = child.add(edit);
    if field_resp.clicked() {
        text_resp.request_focus();
    }
}

/// The Frequently Used tab's content: every favorite preset, in the order it was added, as list
/// rows (no group headers, no drag reordering; right-click removes or renames it), filtered by the
/// same search box as the Brushes tab. Double-click picks and dismisses a picker like the list.
fn favorites_body(app: &mut PhotocraftApp, ui: &mut egui::Ui, t: &Tokens) {
    // The search box sits in the panel's tab strip, right of the tabs.
    ui.add_space(4.0);
    let filter = app.ui.brushes_panel.filter.trim().to_lowercase();
    // Only the favorite whose temporary copy is loaded into the live brush is highlighted here;
    // picking the same preset in the Brushes tab loads the fixed preset instead.
    let current = app.ui.brushes_panel.active_favorite.clone().filter(|name| {
        app.ui.tool == Tool::Brush
            && app.ui.brush_tool == Tool::Brush
            && app.session.tools.current_preset.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(name))
    });
    let scale = app.ui.brushes_panel.scale;
    let favorites = app.ui.brushes_panel.favorites.clone();
    let presets = &app.session.tools.presets;
    let mut acts: Vec<Action> = Vec::new();
    let mut known = 0usize;
    let mut rows: Vec<&BrushPreset> = Vec::new();
    for name in &favorites {
        if let Some(p) = presets.iter().find(|p| p.name.eq_ignore_ascii_case(name)) {
            known += 1;
            if filter.is_empty() || p.name.to_lowercase().contains(&filter) {
                rows.push(p);
            }
        }
    }
    if known == 0 {
        ui.add_space(8.0);
        ui.label(RichText::new(tl!("No frequently used brushes yet")).color(t.text_dim));
        ui.add_space(2.0);
        ui.label(RichText::new(tl!("Right-click a brush to add it to Frequently Used")).color(t.text_faint));
    } else if rows.is_empty() {
        ui.label(RichText::new(tl!("No brush presets")).color(t.text_faint));
    } else {
        let rest = ui.available_height().max(80.0);
        let saved_bar = bar_scroll(ui);
        egui::ScrollArea::vertical()
            .id_salt("brush-presets-favorites")
            .max_height(rest)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                for p in &rows {
                    let is_current = current.as_deref().is_some_and(|n| p.name.eq_ignore_ascii_case(n));
                    list_row(ui, p, is_current, presets, 0.0, scale, Some(true), false, &mut acts);
                }
            });
        restore_scroll(ui, saved_bar);
    }
    // Clicks in this tab pick the favorite's own temporary copy, never the fixed Brushes-tab
    // preset; the other actions (search, rename, remove) go through the shared handler.
    let acts = acts
        .into_iter()
        .map(|a| match a {
            Action::Select(name) | Action::Choose(name) => Action::PickFavorite(name),
            other => other,
        })
        .collect();
    apply(app, acts);
}

/// Forget previews of presets that no longer exist.
fn forget_missing_previews(app: &PhotocraftApp, ctx: &egui::Context) {
    let names: std::collections::HashSet<&str> = app.session.tools.presets.iter().map(|p| p.name.as_str()).collect();
    brush_preview::with_cache(ctx, |c| {
        c.retain(|slot| slot.split_once(':').is_none_or(|(_, n)| names.contains(n)));
    });
}

/// The Brushes tab (Brushes): the search row and the preset list above the fixed quick-size
/// footer.
pub fn show(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    // The panel's own size slider is gone: the brush size already has its field in the options
    // bar, and the row it took goes to the presets.
    app.ui.brushes_panel.scale = 1.0;
    tab_frame(app, ui, |app, ui| {
        // The search box sits in the panel's tab strip, right of the tabs; the preview-size slider
        // Photoshop puts here is gone, so the list starts directly under the tabs.
        ui.add_space(4.0);
        // The panel scrolls itself (`Group::scrolls_itself`): the group's header and the quick-size
        // footer stay put; only the rows under the header scroll, so the list takes exactly what
        // the body has left above the footer.
        let rest = ui.available_height().max(80.0);
        let acts = preset_list(ui, &app.session.tools.presets, app.session.tools.current_preset.as_deref(), &mut app.ui.brushes_panel, ListLayout { max_height: rest, ..PANEL_LIST });
        apply(app, acts);
    });
    forget_missing_previews(app, ui.ctx());
}

/// The Brushes panel's Frequently Used tab: the presets marked in their context menu, above the
/// same fixed quick-size footer as the Brushes tab.
pub fn show_favorites(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    app.ui.brushes_panel.scale = 1.0;
    tab_frame(app, ui, |app, ui| {
        let t = Tokens::get(ui.ctx());
        favorites_body(app, ui, &t);
    });
    forget_missing_previews(app, ui.ctx());
}

/// The Brushes panel's remembered view: the group it is paging and its Frequently Used presets
/// (`Preferences::brush_panel`).
fn remembered_view(app: &PhotocraftApp) -> serde_json::Value {
    let mut brushes = serde_json::Map::new();
    for name in &app.ui.brushes_panel.favorites {
        if let Some(brush) = favorite_brush(&app.ui.brushes_panel.favorite_brushes, name)
            && let Some(slim) = photocraft_engine::brush_cmds::brush_without_bitmaps(brush)
            && let Ok(value) = serde_json::to_value(slim)
        {
            brushes.insert(name.clone(), value);
        }
    }
    let mut view = json!({ "group": app.ui.brushes_panel.group, "favorites": &app.ui.brushes_panel.favorites });
    if !brushes.is_empty() {
        view["favoriteBrushes"] = serde_json::Value::Object(brushes);
    }
    view
}

/// Remember the group the panel pages, its Frequently Used list and each favorite's temporary
/// brush copy in the preferences once the user lets go of the pointer, so the next launch opens
/// there with the same temporary sizes and parameters. Favorites naming presets that are gone
/// from the library (and their temporary copies) are dropped here too, but only once the preset
/// store has attached: user presets load in the background after launch, and pruning against the
/// built-in library alone would drop them.
pub fn persist(app: &mut PhotocraftApp, ctx: &egui::Context) {
    if ctx.input(|i| i.pointer.any_down()) {
        return;
    }
    let library_ready = presets_library_ready(app);
    let state = &mut app.ui.brushes_panel;
    if library_ready {
        let before = state.favorites.len();
        prune_favorites(&mut state.favorites, &app.session.tools.presets);
        if state.favorites.len() != before {
            state.favorites_dirty = true;
        }
    }
    let orphans: Vec<String> = state
        .favorite_brushes
        .keys()
        .filter(|key| !state.favorites.iter().any(|name| name.eq_ignore_ascii_case(key)))
        .cloned()
        .collect();
    for key in orphans {
        state.favorite_brushes.remove(&key);
        state.favorites_dirty = true;
    }
    if let Some(active) = state.active_favorite.clone()
        && !state.favorites.iter().any(|name| name.eq_ignore_ascii_case(&active))
    {
        state.active_favorite = None;
    }
    let prefs = &app.session.prefs().brush_panel;
    let same_group = prefs.get("group").and_then(serde_json::Value::as_str) == Some(state.group.as_str());
    let same_favorites = prefs.get("favorites") == Some(&json!(&state.favorites));
    if !state.favorites_dirty && same_group && same_favorites {
        return;
    }
    let now = remembered_view(app);
    if app.session.prefs().brush_panel != now {
        app.session.prefs.edit(|p| p.brush_panel = now);
    }
    app.ui.brushes_panel.favorites_dirty = false;
}

/// Restore the group the panel was paging, its Frequently Used presets and their temporary brush
/// copies at launch. A missing or empty group name leaves the default, which opens on the
/// selected preset's group; duplicates collapse, names are canonicalised when the library has
/// them already, and malformed temporary copies are ignored (the first pick then uses the
/// preset's fixed settings). Names not in the built-in library are kept: user presets arrive
/// later with the background preset store, and `persist` prunes names that are really gone once
/// that store has attached.
pub fn restore(app: &mut PhotocraftApp) {
    let saved = app.session.prefs().brush_panel.clone();
    if let Some(g) = saved.get("group").and_then(serde_json::Value::as_str) {
        app.ui.brushes_panel.group = g.to_string();
    }
    let mut favorites: Vec<String> = Vec::new();
    if let Some(list) = saved.get("favorites").and_then(serde_json::Value::as_array) {
        for name in list.iter().filter_map(serde_json::Value::as_str) {
            let name = name.trim();
            if name.is_empty() || favorites.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                continue;
            }
            let canonical = app.session.tools.presets.iter().find(|p| p.name.eq_ignore_ascii_case(name)).map_or(name, |p| p.name.as_str());
            favorites.push(canonical.to_string());
        }
    }
    let mut brushes = BTreeMap::new();
    if let Some(saved_brushes) = saved.get("favoriteBrushes").and_then(serde_json::Value::as_object) {
        for name in &favorites {
            if let Some(value) = saved_brushes.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value)
                && let Ok(brush) = serde_json::from_value::<BrushSettings>(value.clone())
            {
                brushes.insert(name.clone(), brush);
            }
        }
    }
    let state = &mut app.ui.brushes_panel;
    state.favorites = favorites;
    state.favorite_brushes = brushes;
    state.active_favorite = None;
    state.favorites_dirty = false;
}

#[cfg(test)]
mod tests;
