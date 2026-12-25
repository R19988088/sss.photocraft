//! The native dock's state (#88): the panel groups of the end-side dock column, their order,
//! tab order, hidden tabs, heights and collapse.
//!
//! craft-ui's docking draws every layout (`crate::panel_docking`). Until the workspace is
//! customized, the default layout is built each frame from this state: one dock column of the
//! shown groups, top to bottom, where a group the user never resized gets its default height and
//! the last expanded group (Layers by default) fills what the others leave. The Window menu's
//! panel toggles, the icon rail, collapse and `ui.set` change this state.
//!
//! The layout is [`DockLayout`] in `UiState::dock` (serialisable, drivable with `ui.set`), saved
//! with Window › Workspace › New Workspace…, reset by Reset Workspace, and remembered across
//! launches in the preferences (`panelLayout`) while Remember Workspace Changes is on.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::state::{DockTabs, Panels};

/// A dock panel group (one tab strip).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Group {
    /// Color | Swatches | Properties: the Color card's three tabs.
    Color,
    /// Adjustments (Properties is the Color card's 属性 tab, document §2.5).
    Properties,
    /// Character | Paragraph (not in the default workspace; Window › Character opens it, #150).
    Character,
    /// Navigator | Histogram | Info.
    Navigator,
    /// History | Actions | Layer Comps.
    History,
    /// Layers | Channels | Paths.
    Layers,
    /// Brushes presets | Frequently Used.
    Brushes,
    /// Tool presets (Window › Tool Presets), docked like Brushes.
    ToolPresets,
    /// Gradients | Patterns (Window › Gradients / Patterns), apart from the Color card.
    Presets,
}

impl Group {
    /// Photoshop Essentials order, top to bottom.
    pub const ALL: [Group; 9] = [
        Group::Color,
        Group::Properties,
        Group::Character,
        Group::Navigator,
        Group::History,
        Group::Layers,
        Group::Brushes,
        Group::ToolPresets,
        Group::Presets,
    ];

    /// The D template's right-dock order, top to bottom: Color | Swatches, then Brushes |
    /// Frequently Used, then Layers | Channels | Paths (the brushes card sits above layers so the
    /// presets and their quick sizes are reachable without scrolling past the layer stack).
    /// `Group::ALL` stays the upstream Essentials order.
    pub const D_ORDER: [Group; 9] = [
        Group::Color,
        Group::Brushes,
        Group::Layers,
        Group::Properties,
        Group::Character,
        Group::Navigator,
        Group::History,
        Group::ToolPresets,
        Group::Presets,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Group::Color => "color",
            Group::Properties => "properties",
            Group::Character => "character",
            Group::Navigator => "navigator",
            Group::History => "history",
            Group::Layers => "layers",
            Group::Brushes => "brushes",
            Group::ToolPresets => "toolPresets",
            Group::Presets => "presets",
        }
    }

    /// Height (points, tab strip included) a group gets until the user resizes it, when the
    /// column has room.
    pub fn default_height(self) -> f32 {
        match self {
            Group::Color => 190.0,
            Group::Properties => 250.0,
            Group::Character => 270.0,
            Group::Navigator => 210.0,
            Group::History => 200.0,
            Group::Layers => 320.0,
            // Room for the search row, the paged list and the fixed quick-size footer (3 rows at
            // the dock's width) with a handful of preset rows.
            Group::Brushes => 380.0,
            Group::ToolPresets => 240.0,
            Group::Presets => 240.0,
        }
    }

    /// What a group left at its default height gives way down to so the filler (Layers) keeps
    /// [`Group::preferred_fill`] in a short column (#147). Content taller than this scrolls.
    pub fn compact_height(self) -> f32 {
        match self {
            Group::Color => 130.0,
            Group::Properties => 160.0,
            Group::Character => 160.0,
            Group::Navigator => 140.0,
            Group::History => 130.0,
            Group::Layers => 200.0,
            Group::Brushes => 280.0,
            Group::ToolPresets => 170.0,
            Group::Presets => 170.0,
        }
    }

    /// The height the filling group asks for before default-sized groups above it get their
    /// full defaults: Layers wants room for about ten rows at 900 pt (#147).
    pub fn preferred_fill(self) -> f32 {
        match self {
            Group::Layers => 500.0,
            Group::Brushes => 100.0,
            g => g.min_height(),
        }
    }

    /// The smallest height an expanded group can be dragged or squeezed to.
    pub fn min_height(self) -> f32 {
        match self {
            Group::Layers => 140.0,
            // Below the quick-size footer's height plus a few preset rows.
            Group::Brushes => 260.0,
            Group::ToolPresets => 120.0,
            _ => 80.0,
        }
    }

    pub fn tabs(self, _pro: bool) -> &'static [&'static str] {
        match self {
            // The Color card's three tabs, the same in every theme: 颜色 | 色板 | 属性.
            Group::Color => &["Color", "Swatches", "Properties"],
            // Properties moved into the Color card, so this card is Adjustments alone.
            Group::Properties => &["Adjustments"],
            // Gradients and Patterns left the Color strip: their own card, closed by default.
            Group::Presets => &["Gradients", "Patterns"],
            Group::Character => &["Character", "Paragraph"],
            Group::Navigator => &["Navigator", "Histogram", "Info"],
            Group::History => &["History", "Actions", "Layer Comps"],
            Group::Layers => &["Layers", "Channels", "Paths"],
            Group::Brushes => &["Brushes", "Frequently Used"],
            // Removed as a UI group: its presets are imported into the Brushes library instead.
            Group::ToolPresets => &[],
        }
    }

    /// Tabs that lay out their own scrolling list and footer, or size themselves to the group
    /// (the Navigator's preview grows with it, as in Photoshop: #2726). Channels and Paths are
    /// Layers' siblings and do the same: wrapped in the dock's scroll area as well, the two nested
    /// areas shared the wheel, and where the outer content overflowed by one physical pixel (at
    /// 125 % scaling for some window heights) the footer and list moved a pixel as you scrolled (#6238).
    pub fn scrolls_itself(self, tab: usize) -> bool {
        // Brushes and its Frequently Used tab: the search row and the fixed quick-size footer
        // must stay put while the presets under the group's header scroll, which needs the
        // group's own height, not the shared column scroll the other bodies still use.
        matches!((self, tab), (Group::Layers, 0..=2) | (Group::History, 0) | (Group::History, 1) | (Group::Navigator, 0) | (Group::Brushes, 0..=1))
    }

    pub(crate) fn tab_mut(self, tabs: &mut DockTabs) -> &mut usize {
        match self {
            Group::Color => &mut tabs.color,
            Group::Properties => &mut tabs.properties,
            Group::Character => &mut tabs.character,
            Group::Navigator => &mut tabs.navigator,
            Group::History => &mut tabs.history,
            Group::Layers => &mut tabs.layers,
            Group::Brushes => &mut tabs.brushes,
            Group::ToolPresets => &mut tabs.tool_presets,
            Group::Presets => &mut tabs.presets,
        }
    }

    /// The group for a `panels` / `dockTabs` key ("color", "properties", …).
    pub fn from_key(key: &str) -> Option<Group> {
        Group::ALL.into_iter().find(|g| g.key() == key)
    }

    pub fn shown(self, panels: &Panels) -> bool {
        match self {
            Group::Color => panels.color,
            Group::Properties => panels.properties,
            Group::Character => panels.character,
            Group::Navigator => panels.navigator,
            Group::History => panels.history,
            Group::Layers => panels.layers,
            Group::Brushes => panels.brushes,
            Group::ToolPresets => panels.tool_presets,
            Group::Presets => panels.presets,
        }
    }

    pub(crate) fn shown_mut(self, panels: &mut Panels) -> &mut bool {
        match self {
            Group::Color => &mut panels.color,
            Group::Properties => &mut panels.properties,
            Group::Character => &mut panels.character,
            Group::Navigator => &mut panels.navigator,
            Group::History => &mut panels.history,
            Group::Layers => &mut panels.layers,
            Group::Brushes => &mut panels.brushes,
            Group::ToolPresets => &mut panels.tool_presets,
            Group::Presets => &mut panels.presets,
        }
    }
}

/// Order, heights, collapsed state and visibility of individual dock tabs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockLayout {
    /// Top-to-bottom order; a group missing here (say one added after the layout was saved)
    /// goes just below the nearest group that precedes it by default (or last).
    pub order: Vec<Group>,
    /// Heights the user dragged groups to (points, tab strip included). Unset = default.
    pub heights: BTreeMap<Group, f32>,
    /// Groups collapsed to their tab strip.
    pub collapsed: Vec<Group>,
    /// Names of tabs hidden by Close (not positions: Color/Swatches swap with the theme).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub hidden_tabs: BTreeMap<Group, Vec<String>>,
    /// Tab order per group, left to right, by name like `hidden_tabs` (#2272). A group missing
    /// here keeps its default order; unknown names are ignored and tabs missing from a list
    /// follow it in their default order. Anything unreadable falls back to the defaults.
    #[serde(rename = "tabOrder", alias = "tab_order", deserialize_with = "lenient_tab_order")]
    pub tab_order: BTreeMap<Group, Vec<String>>,
}

/// Read `tabOrder` keeping what makes sense: unknown groups, non-list values and non-string names
/// are dropped instead of failing the whole saved layout.
fn lenient_tab_order<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeMap<Group, Vec<String>>, D::Error> {
    let v = Value::deserialize(d)?;
    let mut out = BTreeMap::new();
    for (k, names) in v.as_object().into_iter().flatten() {
        let (Some(g), Some(names)) = (Group::from_key(k), names.as_array()) else { continue };
        out.insert(g, names.iter().filter_map(Value::as_str).take(16).map(str::to_owned).collect());
    }
    Ok(out)
}

/// Upper bound on a stored height (guards against absurd values from `ui.set`).
const MAX_HEIGHT: f32 = 4000.0;

impl DockLayout {
    /// Every tab of `group` in the user's order (#2272), with its original index (the one
    /// `dockTabs`, commands and panel bodies use).
    pub fn ordered_tabs(&self, group: Group, pro: bool) -> Vec<(usize, &'static str)> {
        let all: Vec<(usize, &'static str)> = group.tabs(pro).iter().copied().enumerate().collect();
        let mut out: Vec<(usize, &'static str)> = Vec::with_capacity(all.len());
        for name in self.tab_order.get(&group).into_iter().flatten() {
            if let Some(&tab) = all.iter().find(|(_, n)| *n == name.as_str())
                && !out.contains(&tab)
            {
                out.push(tab);
            }
        }
        for tab in all {
            if !out.contains(&tab) {
                out.push(tab);
            }
        }
        out
    }

    /// Visible tabs in display order, retaining their original indices for commands and panel
    /// bodies.
    pub fn visible_tabs(&self, group: Group, pro: bool) -> Vec<(usize, &'static str)> {
        let hidden = self.hidden_tabs.get(&group);
        self.ordered_tabs(group, pro).into_iter().filter(|(_, name)| !hidden.is_some_and(|xs| xs.iter().any(|x| x.as_str() == *name))).collect()
    }

    /// Hide one tab; it can be reopened through Window › Panel.
    pub fn hide_tab(&mut self, group: Group, tab: usize, pro: bool) {
        let Some(&name) = group.tabs(pro).get(tab) else { return };
        let hidden = self.hidden_tabs.entry(group).or_default();
        if !hidden.iter().any(|x| x.as_str() == name) {
            hidden.push(name.to_owned());
        }
    }

    /// Restore the tab requested by the Window menu or icon rail.
    pub fn show_tab(&mut self, group: Group, tab: usize, pro: bool) {
        let Some(&name) = group.tabs(pro).get(tab) else { return };
        if let Some(hidden) = self.hidden_tabs.get_mut(&group) {
            hidden.retain(|n| n != name);
            if hidden.is_empty() {
                self.hidden_tabs.remove(&group);
            }
        }
    }

    /// Every group once, in display order.
    pub fn order(&self) -> Vec<Group> {
        let mut out: Vec<Group> = Vec::with_capacity(Group::ALL.len());
        for g in &self.order {
            if !out.contains(g) {
                out.push(*g);
            }
        }
        // Missing groups slot in below their default predecessor, so a group new to an old
        // saved layout (Character) never lands below Layers and takes over as the filler.
        for (i, g) in Group::ALL.iter().enumerate() {
            if out.contains(g) {
                continue;
            }
            let prev = Group::ALL.iter().take(i).rev().find_map(|p| out.iter().position(|x| x == p));
            match prev {
                Some(at) => out.insert(at + 1, *g),
                None => out.push(*g),
            }
        }
        out
    }

    pub fn is_collapsed(&self, g: Group) -> bool {
        self.collapsed.contains(&g)
    }

    pub fn set_collapsed(&mut self, g: Group, on: bool) {
        self.collapsed.retain(|c| *c != g);
        if on {
            self.collapsed.push(g);
        }
    }

    /// The stored (or default) height, sanitised.
    pub fn height(&self, g: Group) -> f32 {
        match self.heights.get(&g) {
            Some(h) if h.is_finite() => h.clamp(g.min_height(), MAX_HEIGHT),
            _ => g.default_height(),
        }
    }
}

/// Stretch the shown groups to the height the dock column has: as the window grows or shrinks,
/// every group takes its share of the room, so the list's footer row at the dock's bottom — the
/// link, effect, mask and folder buttons — stays on screen instead of being cut off.
pub(crate) fn fit_heights(app: &mut PhotocraftApp, available: f32) {
    if !(available.is_finite() && available > 80.0) {
        return;
    }
    let groups: Vec<Group> = app.ui.dock.order().into_iter().filter(|g| g.shown(&app.ui.panels) && !app.ui.dock.is_collapsed(*g)).collect();
    if groups.is_empty() {
        return;
    }
    let heights: Vec<f32> = groups.iter().map(|g| app.ui.dock.height(*g)).collect();
    let total: f32 = heights.iter().sum();
    let floor: f32 = groups.iter().map(|g| g.min_height()).sum();
    // The room the column has, never less than the groups' own minimums.
    let room = available.max(floor + 4.0);
    if (total - room).abs() <= 1.0 {
        return;
    }
    // Every group keeps its share (so a height the user dragged survives as a ratio) and takes
    // the points the window's own height gives it.
    let scale = room / total.max(1.0);
    for (group, height) in groups.iter().zip(heights) {
        let fitted = (height * scale).clamp(group.min_height(), MAX_HEIGHT);
        app.ui.dock.heights.insert(*group, fitted);
    }
}

/// Show `g` and expand it (Window › <panel>, the icon rail): a panel asked for is always
/// brought back, whatever state it was left in (#129).
pub fn reveal(app: &mut PhotocraftApp, g: Group) {
    *g.shown_mut(&mut app.ui.panels) = true;
    let selected = *g.tab_mut(&mut app.ui.dock_tabs);
    let pro = app.ui.theme.is_pro();
    app.ui.dock.show_tab(g, selected, pro);
    app.ui.dock.set_collapsed(g, false);
}

/// Icon rail click: a hidden group is shown, a collapsed one expanded and an expanded one
/// collapsed to its tab strip. A docked group is never hidden from the rail (it used to
/// toggle visibility, so one stray click made a panel vanish: #129); `docked` is false for
/// Studio's floating Properties card, which the rail shows and hides.
pub fn rail_click(app: &mut PhotocraftApp, g: Group, docked: bool) {
    if !g.shown(&app.ui.panels) {
        reveal(app, g);
    } else if !docked {
        *g.shown_mut(&mut app.ui.panels) = false;
    } else {
        let collapse = !app.ui.dock.is_collapsed(g);
        app.ui.dock.set_collapsed(g, collapse);
    }
}

/// A tab strip's Close: hide `tab` of `g`, and the group with its last tab. When the selected
/// tab closes, the next one on the strip (or the previous one, for the last) is selected.
pub(crate) fn close_tab(app: &mut PhotocraftApp, g: Group, tab: usize, pro: bool) {
    let shown_before = app.ui.dock.visible_tabs(g, pro);
    app.ui.dock.hide_tab(g, tab, pro);
    let remaining = app.ui.dock.visible_tabs(g, pro);
    if remaining.is_empty() {
        *g.shown_mut(&mut app.ui.panels) = false;
    } else if *g.tab_mut(&mut app.ui.dock_tabs) == tab {
        // Prefer the next tab on the strip, or the previous one when closing the last.
        let at = shown_before.iter().position(|(i, _)| *i == tab).unwrap_or(0);
        let next = shown_before.iter().skip(at + 1).find(|x| remaining.contains(x)).or_else(|| remaining.last());
        if let Some(&(next, _)) = next {
            *g.tab_mut(&mut app.ui.dock_tabs) = next;
        }
    }
}

/// What `prefs.panelLayout` holds: the live layout and open panels.
pub(crate) fn snapshot(app: &PhotocraftApp) -> Value {
    let mut layout = json!({"workspace": app.ui.workspace, "panels": app.ui.panels, "dockTabs": app.ui.dock_tabs, "dock": app.ui.dock, "timelineOpen": app.ui.timeline.open, "docking": app.ui.docking, "dockingReturns": app.ui.docking_returns, "dockingCollapsed": app.ui.docking_collapsed});
    // The D-template layout migration marker lives beside the layout, not inside it: carry it
    // through every snapshot so saving the workspace doesn't trigger the migration again.
    if let Some(version) = app.session.prefs().panel_layout.get("dOrderVersion") {
        layout["dOrderVersion"] = version.clone();
    }
    keep_newer(app, &mut layout);
    layout
}

/// A saved layout's workspace from a newer version stays as saved while the default layout
/// shows in its place (craft-ui: keep it on disk, don't overwrite it).
pub(crate) fn keep_newer(app: &PhotocraftApp, layout: &mut Value) {
    if let (None, Some(kept), Some(layout)) = (&app.ui.docking, &app.ui.docking_kept, layout.as_object_mut()) {
        layout.extend(kept.clone());
    }
}

/// Writes the current panels/layout snapshot now, for a discrete change such as the toolbar side,
/// whether or not the dock was drawn this frame. Only while Remember Workspace Changes is on.
pub(crate) fn persist_panels(app: &mut PhotocraftApp, ctx: &egui::Context) {
    if !app.session.prefs().workspace.remember_workspace_changes {
        return;
    }
    // Geometry still settling (OS window move, dock-edge drag, or a held pointer): keep the
    // toolbar-side change pending and save it once stable, even if the dock is not drawn.
    if panels_moving(app, ctx) {
        set_panels_pending(ctx, true);
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    persist_panels_now(app);
    set_panels_pending(ctx, false);
}

/// Remember the layout in the preferences once the user lets go of the mouse (Workspace ›
/// Remember Workspace Changes), and once panel windows the OS moves or resizes keep still. Cheap:
/// a small JSON compare per frame.
pub fn persist(app: &mut PhotocraftApp, ctx: &egui::Context) {
    // Once the layout changes, the newer workspace is replaced.
    if app.ui.docking.is_some() {
        app.ui.docking_kept = None;
    }
    if !app.session.prefs().workspace.remember_workspace_changes || ctx.input(|i| i.pointer.any_down()) || crate::panels::dock_edge_drag_active(ctx) {
        return;
    }
    if native_moved(app, ctx) {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    let now = snapshot(app);
    if app.session.prefs().panel_layout != now {
        app.session.prefs.edit(|p| p.panel_layout = now);
    }
}

/// A floating panel's own window has another place than last frame. A move or resize by its OS
/// title bar or edges changes the place each frame with no button down in any of the app's
/// windows. The answer is cached for the frame so the dock pass and `persist_panels` agree even
/// though only the first call can observe the change.
fn native_moved(app: &PhotocraftApp, ctx: &egui::Context) -> bool {
    let places: Vec<(u64, [f32; 4])> =
        app.ui.docking.iter().flat_map(|workspace| workspace.layout.floating.iter().filter_map(|window| Some((window.id, window.native?)))).collect();
    let places_id = egui::Id::unique("dock-native-places");
    let cache_id = egui::Id::unique("dock-native-moved-frame");
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|data| {
        // Keep any movement seen earlier in the frame, but still compare the bounds now: the
        // docking UI can update them after persist_pending's early check, and the later dock save
        // must not trust a stale `false`.
        let cached = match data.get_temp::<(u64, bool)>(cache_id) {
            Some((at, moved)) if at == frame => Some(moved),
            _ => None,
        };
        let previous = data.get_temp::<Vec<(u64, [f32; 4])>>(places_id);
        let changed = previous.as_ref().is_some_and(|last| last != &places);
        let moved = cached.unwrap_or(false) || changed;
        if changed || previous.is_none() {
            data.insert_temp(places_id, places);
        }
        data.insert_temp(cache_id, (frame, moved));
        moved
    })
}

/// Writes the panels/layout snapshot if it changed.
fn persist_panels_now(app: &mut PhotocraftApp) {
    let now = snapshot(app);
    if app.session.prefs().panel_layout != now {
        app.session.prefs.edit(|p| p.panel_layout = now);
    }
}

/// True while a persistence pass must not record geometry: an in-progress dock-edge drag, a
/// pointer button down, or a native panel window that moved this frame.
fn panels_moving(app: &PhotocraftApp, ctx: &egui::Context) -> bool {
    crate::panels::dock_edge_drag_active(ctx) || ctx.input(|i| i.pointer.any_down()) || native_moved(app, ctx)
}

/// Whether a toolbar-side save is waiting for the dock geometry to settle.
fn panels_pending(ctx: &egui::Context) -> bool {
    ctx.data(|data| data.get_temp::<bool>(egui::Id::unique("dock-persist-panels-pending")).unwrap_or(false))
}

/// Marks or clears the deferred toolbar-side save that [`persist_pending`] retries.
fn set_panels_pending(ctx: &egui::Context, pending: bool) {
    let id = egui::Id::unique("dock-persist-panels-pending");
    ctx.data_mut(|data| {
        if pending {
            data.insert_temp(id, true);
        } else {
            data.remove::<bool>(id);
        }
    });
}

/// Retries a toolbar-side save that was deferred while geometry was moving; called every frame so
/// the save happens once the geometry is stable even when the dock and toolbar were not drawn.
pub(crate) fn persist_pending(app: &mut PhotocraftApp, ctx: &egui::Context) {
    // If the dock-edge layout stopped rendering (Shift+Tab hides the dock mid-drag), its stored
    // drag start cannot be cleared by the panel; drop it so deferred saves can resume.
    let rendered = ctx.data(|data| data.get_temp::<u64>(egui::Id::unique("dock-edge-rendered-frame")));
    if rendered.is_none_or(|at| at + 1 < ctx.cumulative_frame_nr()) {
        crate::panels::clear_dock_edge_drag(ctx);
    }
    if !app.session.prefs().workspace.remember_workspace_changes {
        set_panels_pending(ctx, false);
        return;
    }
    if !panels_pending(ctx) {
        return;
    }
    if panels_moving(app, ctx) {
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
        return;
    }
    persist_panels_now(app);
    set_panels_pending(ctx, false);
}

/// The workspace a launch without a remembered layout starts on: the author's template D.
///
/// Tests keep the upstream starter workspace. They check panel behaviour rather than the template
/// a person opens with, and D's arrangement (no Properties card) would move every fixture that
/// reads the Properties panel; [`crate::workspace_ui`]'s own tests cover D itself.
pub fn launch_template() -> &'static str {
    if cfg!(test) { "Essentials" } else { crate::workspace_ui::DEFAULT }
}

/// Restore the remembered layout at launch. Without one the default template is applied.
pub fn restore(app: &mut PhotocraftApp) {
    let saved = app.session.prefs().panel_layout.clone();
    let remembered = app.session.prefs().workspace.remember_workspace_changes && saved.as_object().is_some_and(|o| !o.is_empty());
    if remembered {
        apply(app, &saved);
        if let Some(ws) = saved.get("workspace").and_then(Value::as_str) {
            app.ui.workspace = ws.to_string();
        }
        // The D template shows the rail's panels as floating cards of their own, never as tabs of
        // the right dock: a layout saved while they still were drops them back out here.
        crate::panel_docking::strip_d_rail_panels(app);
        // Layouts saved before the D template put Brushes above Layers (and gave it its Frequently
        // Used tab) move once to the current arrangement.
        crate::panel_docking::migrate_d_template(app);
    } else {
        // First launch, or nothing remembered: the default template D shows Color | Swatches →
        // Brushes | Frequently Used → Layers | Channels | Paths down the right dock, like the
        // reference's opening workspace.
        app.ui.workspace = launch_template().to_string();
        crate::menus::apply_workspace(app);
    }
    // The Properties card belongs to the D template alone.
    if app.ui.workspace != crate::workspace_ui::DEFAULT && app.ui.panels.panel_float.as_ref().is_some_and(|(_, id)| id == "properties") {
        app.ui.panels.panel_float = None;
    }
    // The floating Brush Settings window is transient, not a dock panel: remembering the
    // workspace must not leave it open on a fresh launch, especially with no document.
    // Explicit workspace switches still use `apply` and keep their stored panel visibility.
    app.ui.panels.brush_settings = false;
}

/// Apply the `panels`, `dockTabs`, `dock` and `timelineOpen` parts of a saved layout
/// (a workspace or `panelLayout`). Missing or invalid dock parts are left alone; old
/// layouts without Timeline visibility restore it closed.
///
/// `craft_ui::docking::DockArea` keeps only transient drag/focus data in `ctx.data`; the
/// split/tab arrangement is the app's own `craft_ui::docking::Layout` JSON stored here. If a
/// layout saved by a different craft-ui revision no longer deserializes, it is dropped and the
/// legacy layout is rebuilt (the split/tab arrangement resets). Panel widths are a separate
/// `egui::PanelState` migration and still carry over.
pub fn apply(app: &mut PhotocraftApp, v: &Value) {
    app.ui.docking_reveal = None;
    app.ui.docking_generation = app.ui.docking_generation.wrapping_add(1);
    (app.ui.docking, app.ui.docking_returns) = crate::panel_docking::load(v).map_or((None, Default::default()), |(w, r)| (Some(w), r));
    app.ui.docking_kept = (app.ui.docking.is_none() && crate::panel_docking::newer(v))
        .then(|| ["docking", "dockingReturns", "dockingCollapsed"].into_iter().filter_map(|key| Some((key.to_owned(), v.get(key)?.clone()))).collect());
    // Collapsed custom groups belong to the workspace; the native dock keeps its own flags.
    app.ui.docking_collapsed = match app.ui.docking {
        Some(_) => v.get("dockingCollapsed").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default(),
        None => Vec::new(),
    };
    if let Some(saved) = v.get("panels")
        && let Ok(mut p) = serde_json::from_value::<Panels>(saved.clone())
    {
        // The embedding host owns these flags, including for layouts that serialize them.
        p.menu_bar = app.ui.panels.menu_bar;
        p.rail = app.ui.panels.rail;
        // A layout saved before the toolbar could move (or with an unreadable side) keeps the
        // current side; a valid saved side still belongs to the workspace.
        p.toolbar_side = saved.get("toolbar_side").and_then(|side| serde_json::from_value(side.clone()).ok()).unwrap_or(app.ui.panels.toolbar_side);
        app.ui.panels = p;
    }
    if let Some(t) = v.get("dockTabs").and_then(|t| serde_json::from_value(t.clone()).ok()) {
        app.ui.dock_tabs = t;
    }
    if let Some(d) = v.get("dock").and_then(|d| serde_json::from_value(d.clone()).ok()) {
        app.ui.dock = d;
    }
    crate::panel_docking::sync_visibility(app);
    app.ui.timeline.open = v.get("timelineOpen").and_then(Value::as_bool).unwrap_or(false);
    if !app.ui.timeline.open {
        app.ui.timeline.playing = false;
    }
}

#[cfg(test)]
mod tests;
