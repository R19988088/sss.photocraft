//! 横向浮动工具条（画笔 5 槽 + 橡皮 1 槽 + 涂抹 1 槽）。
//!
//! 每个槽绑定一个笔刷预设，并记录自己的整套临时笔刷参数：切槽时把该槽的参数写回
//! `session.tools.brush`，参数被改动时再写回槽里，互不影响；在笔刷列表里选定预设时，
//! 绑定到当前激活的槽（即“先激活槽，再选预设”）。橡皮和涂抹各只有一个槽。
//!
//! 槽位状态属于界面，随 preferences 里的 `toolSlots` 持久化；原有的各工具选项栏
//! （options bar）与各工具的 `tool_brushes` 记忆保持不变。

use egui::{FontId, Sense, Stroke, StrokeKind, Vec2};
use photocraft_engine::BrushSettings;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::state::Tool;
use crate::theme::Tokens;

/// 画笔预设槽数量。
pub const BRUSH_SLOTS: usize = 5;
/// 浮动工具条的内容高度。
pub const HEIGHT: f32 = 42.0;
const SLOT_H: f32 = 26.0;
/// 每个槽固定为 6 个中文字的宽度（另加左右内边距），过长的预设名截断并显示省略号。
const SLOT_CHARS: usize = 6;
const NAME_FONT_SIZE: f32 = 12.0;
const SLOT_PAD_X: f32 = 8.0;
/// 每个槽的固定宽度：6 个中文字符（每个 12px）+ 左右各 8px 内边距。
const SLOT_W: f32 = SLOT_CHARS as f32 * NAME_FONT_SIZE + 2.0 * SLOT_PAD_X;
const ICON_BOX: f32 = 24.0;
const CONTENT_WIDTH_KEY: &str = "tool-slots-float";

/// 一个预设槽：绑定的笔刷预设名 + 该槽独立的整套临时参数（含笔尖位图，内存中完整）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolSlot {
    pub preset: Option<String>,
    pub brush: Option<BrushSettings>,
}

impl Default for ToolSlot {
    fn default() -> Self {
        Self { preset: None, brush: None }
    }
}

/// 三个工具的全部预设槽和画笔的上次激活槽。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolSlots {
    pub brush: Vec<ToolSlot>,
    pub eraser: ToolSlot,
    pub smudge: ToolSlot,
    pub active_brush: usize,
}

impl Default for ToolSlots {
    fn default() -> Self {
        Self {
            brush: vec![ToolSlot::default(); BRUSH_SLOTS],
            eraser: ToolSlot::default(),
            smudge: ToolSlot::default(),
            active_brush: 0,
        }
    }
}

impl ToolSlots {
    /// 旧文件、手改文件里槽数不对或下标越界时收回有效范围。
    pub fn sanitize(mut self) -> Self {
        self.brush.truncate(BRUSH_SLOTS);
        while self.brush.len() < BRUSH_SLOTS {
            self.brush.push(ToolSlot::default());
        }
        if self.active_brush >= BRUSH_SLOTS {
            self.active_brush = 0;
        }
        self
    }

    /// 有预设槽的工具的当前槽下标；其它工具没有槽。
    pub fn active_index(&self, tool: Tool) -> Option<usize> {
        match tool {
            Tool::Brush => Some(self.active_brush.min(BRUSH_SLOTS - 1)),
            Tool::Eraser | Tool::Smudge => Some(0),
            _ => None,
        }
    }

    pub fn slot(&self, tool: Tool, index: usize) -> Option<&ToolSlot> {
        match tool {
            Tool::Brush => self.brush.get(index),
            Tool::Eraser => Some(&self.eraser),
            Tool::Smudge => Some(&self.smudge),
            _ => None,
        }
    }

    pub fn slot_mut(&mut self, tool: Tool, index: usize) -> Option<&mut ToolSlot> {
        match tool {
            Tool::Brush => self.brush.get_mut(index),
            Tool::Eraser => Some(&mut self.eraser),
            Tool::Smudge => Some(&mut self.smudge),
            _ => None,
        }
    }

    /// 有槽的工具的槽数量。
    pub fn slot_count(tool: Tool) -> usize {
        match tool {
            Tool::Brush => BRUSH_SLOTS,
            Tool::Eraser | Tool::Smudge => 1,
            _ => 0,
        }
    }
}

fn is_slot_tool(tool: Tool) -> bool {
    matches!(tool, Tool::Brush | Tool::Eraser | Tool::Smudge)
}

/// 把当前 live brush（属于 `ui.brush_tool`）写回它当前激活的槽。
/// 在切槽/切工具前、以及每帧参数改动后调用，让槽位始终是该槽最新的一套临时参数。
pub fn capture_live(app: &mut PhotocraftApp) {
    let tool = app.ui.brush_tool;
    let Some(index) = app.ui.tool_slots.active_index(tool) else { return };
    let unchanged = {
        let Some(slot) = app.ui.tool_slots.slot(tool, index) else { return };
        slot.preset == app.session.tools.current_preset && slot.brush.as_ref() == Some(&app.session.tools.brush)
    };
    if unchanged {
        return;
    }
    let preset = app.session.tools.current_preset.clone();
    let brush = app.session.tools.brush.clone();
    if let Some(slot) = app.ui.tool_slots.slot_mut(tool, index) {
        slot.preset = preset;
        slot.brush = Some(brush);
    }
}

/// 某工具当前槽里保存的笔刷和预设（预设在笔刷列表里已不存在时视为未绑定）。
fn stored_active(app: &PhotocraftApp, tool: Tool) -> Option<(BrushSettings, Option<String>)> {
    let index = app.ui.tool_slots.active_index(tool)?;
    let slot = app.ui.tool_slots.slot(tool, index)?;
    let brush = slot.brush.clone()?;
    let preset = slot
        .preset
        .clone()
        .filter(|name| app.session.tools.presets.iter().any(|p| p.name.eq_ignore_ascii_case(name)));
    Some((brush, preset))
}

/// 进入某工具时，从它的当前槽取出笔刷（没有保存过则 None，走原来的按工具起始/继承逻辑）。
pub(crate) fn take_active_brush(app: &PhotocraftApp, tool: Tool) -> Option<(BrushSettings, Option<String>)> {
    if !is_slot_tool(tool) {
        return None;
    }
    stored_active(app, tool)
}

/// 把工具切换时的会话字段（前景/背景色、erase、seed）保留，只套用槽位里的笔刷参数。
pub(crate) fn session_fields(current: &BrushSettings, brush: &BrushSettings) -> BrushSettings {
    BrushSettings { color: current.color, background: current.background, erase: current.erase, seed: current.seed, ..brush.clone() }
}

/// 点击浮动工具条上的槽（或工具图标）：激活这个槽并切换到它的工具和预设/参数。
pub fn activate(app: &mut PhotocraftApp, tool: Tool, index: usize) {
    if !is_slot_tool(tool) {
        return;
    }
    let index = if tool == Tool::Brush { index.min(BRUSH_SLOTS - 1) } else { 0 };
    // 先保存当前工具的当前槽，再切走：两个槽的参数互不覆盖。
    capture_live(app);
    // A tool-slot pick owns the live brush from here on; a Favorite no longer captures into it.
    crate::brushes_tab::capture_active_favorite(app);
    crate::brushes_tab::deactivate_favorite(app);
    if app.ui.tool != tool {
        crate::tool_memory::select(app, tool);
    }
    if tool == Tool::Brush {
        app.ui.tool_slots.active_brush = index;
    }
    if app.ui.brush_tool != tool {
        crate::paint_mouse::sync_tool_brush(app);
    } else {
        apply_active_slot(app, tool);
    }
    capture_live(app);
}

/// 工具没变时（例如在画笔的 5 个槽之间切换）直接套用当前激活槽的参数。
fn apply_active_slot(app: &mut PhotocraftApp, tool: Tool) {
    if let Some((stored, preset)) = stored_active(app, tool) {
        let current = app.session.tools.brush.clone();
        let mut brush = session_fields(&current, &stored);
        let _ = app.session.load_brush_tips(&mut brush);
        app.session.tools.brush = brush;
        app.session.tools.current_preset = preset;
        app.session.tools.brush_changed();
        app.ui.brush_tool = tool;
        return;
    }
    // 空槽从当前 live brush 开始一份独立副本，先不绑定预设；之后在笔刷列表里选预设即绑定到该槽。
    let brush = app.session.tools.brush.clone();
    if let Some(index) = app.ui.tool_slots.active_index(tool)
        && let Some(slot) = app.ui.tool_slots.slot_mut(tool, index)
    {
        slot.brush = Some(brush);
        slot.preset = None;
    }
    app.session.tools.current_preset = None;
    app.session.tools.brush_changed();
    app.ui.brush_tool = tool;
}

/// Reset Tool：清空该工具的当前槽（其它画笔槽保留）。
pub(crate) fn reset_tool_slot(app: &mut PhotocraftApp, tool: Tool) {
    if let Some(index) = app.ui.tool_slots.active_index(tool)
        && let Some(slot) = app.ui.tool_slots.slot_mut(tool, index)
    {
        *slot = ToolSlot::default();
    }
}

/// Reset All Tools：清空所有槽。
pub(crate) fn reset_all_slots(app: &mut PhotocraftApp) {
    app.ui.tool_slots = ToolSlots::default();
}

/// 存进 preferences 的 JSON：槽位笔刷去掉位图（引用的笔尖在启用时由 `load_brush_tips` 补全）；
/// 位图太大无法写入的槽沿用上次存下的笔刷，免得一次丢失。
pub fn saved_json(slots: &ToolSlots, old: &Value) -> Value {
    let save_slot = |slot: &ToolSlot, old_slot: Option<&Value>| -> Value {
        let brush = match &slot.brush {
            Some(b) => match brush_without_bitmaps(b).and_then(|c| serde_json::to_value(c).ok()) {
                Some(v) => v,
                None => old_slot.and_then(|o| o.get("brush")).cloned().unwrap_or(Value::Null),
            },
            None => Value::Null,
        };
        json!({"preset": slot.preset, "brush": brush})
    };
    let old_slot = |group: &str, index: Option<usize>| -> Option<Value> {
        let arr = old.get(group)?;
        match index {
            Some(i) => arr.get(i).cloned(),
            None => Some(arr.clone()),
        }
    };
    let brush: Vec<Value> = slots
        .brush
        .iter()
        .enumerate()
        .map(|(i, s)| save_slot(s, old_slot("brush", Some(i)).as_ref()))
        .collect();
    json!({
        "brush": brush,
        "eraser": save_slot(&slots.eraser, old_slot("eraser", None).as_ref()),
        "smudge": save_slot(&slots.smudge, old_slot("smudge", None).as_ref()),
        "activeBrush": slots.active_brush,
    })
}

/// 去掉笔尖位图，得到可写入 preferences 的笔刷；采样笔尖太大时返回 None（沿用旧的）。
fn brush_without_bitmaps(b: &BrushSettings) -> Option<BrushSettings> {
    photocraft_engine::brush_cmds::brush_without_bitmaps(b)
}

/// 从 preferences 读回槽位（损坏的值忽略，槽数/下标收回有效范围）。
pub fn restore(app: &mut PhotocraftApp, saved: &Value) -> bool {
    if saved.is_null() {
        return false;
    }
    match serde_json::from_value::<ToolSlots>(saved.clone()) {
        Ok(slots) => {
            app.ui.tool_slots = slots.sanitize();
            true
        }
        Err(_) => {
            log::warn!("Preferences: ignoring the remembered tool slots: they don't read back");
            false
        }
    }
}

/// 槽位标签：画笔为「笔刷 1..5」，橡皮和涂抹就是「橡皮」「涂抹」。
fn slot_label(tool: Tool, index: usize) -> String {
    match tool {
        Tool::Brush => crate::i18n::fmt(tl!("Brush {n}"), &[("n", &(index + 1).to_string())]),
        Tool::Eraser => tl!("Eraser").to_owned(),
        Tool::Smudge => tl!("Smudge").to_owned(),
        other => tl!(other.label()).to_owned(),
    }
}

/// 槽显示的真实预设名：槽绑定的预设在笔刷列表里仍存在时，返回列表里的正式名字。
fn bound_preset_name(app: &PhotocraftApp, tool: Tool, index: usize) -> Option<String> {
    let name = app.ui.tool_slots.slot(tool, index)?.preset.as_deref()?;
    app.session.tools.presets.iter().find(|p| p.name.eq_ignore_ascii_case(name)).map(|p| p.name.clone())
}

/// 槽位按钮文字：绑定预设时显示真实笔刷名，未绑定（或预设已不存在）时显示「笔刷 1..5」「橡皮擦」「涂抹」。
fn slot_text(app: &PhotocraftApp, tool: Tool, index: usize) -> String {
    bound_preset_name(app, tool, index).unwrap_or_else(|| slot_label(tool, index))
}

/// 单个槽的 tooltip：槽名 + 绑定的预设名（有的话）。
fn slot_tip(app: &PhotocraftApp, tool: Tool, index: usize) -> String {
    let label = slot_label(tool, index);
    match bound_preset_name(app, tool, index) {
        Some(preset) => format!("{label} · {preset}"),
        None => label,
    }
}

/// 横向浮动工具条的内容：画笔图标 + 5 槽，橡皮图标 + 1 槽，涂抹图标 + 1 槽。
pub fn bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE
        .inner_margin(egui::Margin { left: 10, right: 10, top: 0, bottom: 0 })
        .show(ui, |ui| {
            egui::Frame::NONE.inner_margin(egui::Margin { right: 2, ..Default::default() }).show(ui, |ui| {
                crate::direction::horizontal_centered(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    group(app, ui, &t, Tool::Brush);
                    crate::widgets::vline(ui, 22.0);
                    group(app, ui, &t, Tool::Eraser);
                    crate::widgets::vline(ui, 22.0);
                    group(app, ui, &t, Tool::Smudge);
                });
            });
            let used = ui.min_rect().width();
            ui.ctx()
                .data_mut(|d| d.insert_temp(egui::Id::new((CONTENT_WIDTH_KEY, "bar-content")), used));
        });
}

fn group(app: &mut PhotocraftApp, ui: &mut egui::Ui, t: &Tokens, tool: Tool) {
    let active_tool = app.ui.tool == tool;
    let active_index = app.ui.tool_slots.active_index(tool).unwrap_or(0);
    let tool_tip = tl!(tool.label());
    let icon = crate::icons::button_flat(ui, crate::icons::tool_icon(tool), ICON_BOX, active_tool, tool_tip);
    if icon.clicked() {
        activate(app, tool, active_index);
    }
    for i in 0..ToolSlots::slot_count(tool) {
        let label = slot_text(app, tool, i);
        let selected = active_tool && active_index == i;
        let tip = slot_tip(app, tool, i);
        if slot_button(ui, t, &label, selected, &tip).clicked() {
            activate(app, tool, i);
        }
    }
}

fn slot_button(ui: &mut egui::Ui, t: &Tokens, label: &str, selected: bool, tip: &str) -> egui::Response {
    let font = FontId::proportional(NAME_FONT_SIZE);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(SLOT_W, SLOT_H), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, label));
    let corner = t.radius_sm.min(6.0);
    if selected {
        ui.painter().rect_filled(rect, corner, t.accent_soft);
        ui.painter().rect_stroke(rect, corner, Stroke::new(1.0, t.accent_border), StrokeKind::Inside);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, corner, t.hover);
    } else {
        ui.painter().rect_filled(rect, corner, t.card);
        ui.painter().rect_stroke(rect, corner, Stroke::new(1.0, t.card_border), StrokeKind::Inside);
    }
    let color = if selected { t.accent_text } else { t.text };
    let mut job = egui::text::LayoutJob::default();
    job.append(label, 0.0, egui::text::TextFormat { font_id: font, color, ..Default::default() });
    job.wrap = egui::text::TextWrapping {
        max_width: SLOT_W - 2.0 * SLOT_PAD_X,
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    if tip == label { resp } else { resp.on_hover_text(tip) }
}

