# 画笔 / 橡皮 / 涂抹 选项栏快捷尺寸选择计划（QUICK-SIZE-PLAN）

- 日期：2026-12-24
- 状态：**已按本计划实施**（见第 10 节实施记录）
- 依据截图：画笔选项栏（`大小: 337 | 模式: 正常 | 不透明度: 100 | 混合: 100 …`）下方新增一排数字 `1 2 3 5 7 10 15 20 25 30 40 50 70 100 150 200 300 500 800`，点击数字直接切换当前画笔尺寸

## 0. 结论摘要

- 在**画笔（Brush）、橡皮（Eraser）、涂抹（Smudge）**三个工具的选项栏（options bar）主控制行下方，增加一条**快捷尺寸行**：固定 19 个尺寸数字，点击某个数字立刻把当前工具的 `brush.size` 设为该值。
- 只改 `crates/ui-egui` 的选项栏与浮动选项栏适配（约 4 个源码文件 + 1 个新测试文件），**不改引擎、不改命令协议、不改 i18n 词典、不新增偏好项**。
- 点击走与「大小」输入框完全相同的 `tools.setBrush` 路径（`brush_panel::commit_gesture`），因此每个工具各自记住尺寸、浮动工具条的当前槽同步更新、不修改预设、不产生撤销历史步骤。
- 选项栏高度仅在当前工具为这三者之一时增加 `QUICK_SIZE_ROW_H = 26.0 pt`（停靠态与浮动态同步适配）；其它工具、特殊模式（变换 / 对称变换 / 液化变形等）保持原样。

## 1. 需求与范围

### 1.1 要做的

| 项目 | 说明 |
|---|---|
| 出现位置 | 选项栏主控制行正下方，作为同一条选项栏的第二行 |
| 生效工具 | `Tool::Brush`（画笔）、`Tool::Eraser`（橡皮）、`Tool::Smudge`（涂抹） |
| 交互 | 单击数字 → 立即把当前画笔 `size` 切换为该值；再次单击当前值不产生任何改动 |
| 当前值提示 | 当前 `size` 四舍五入后等于某个预设值时，该数字高亮（选中态）；当前值不在列表中（如截图里的 337）则无高亮 |
| 两种选项栏形态 | 停靠选项栏（`panels::options_bar`）与浮动选项栏（`panels::floats` 里的 `options_float`）都显示 |
| 窄选项栏 / 多语言 | 跟随现有窄选项栏偏好与 RTL 方向；数字本身无需翻译 |

### 1.2 本次不做

- 不为 `Tool::Pencil`（铅笔）、`Tool::MixerBrush`（混合画笔）、`Tool::Blur` / `Tool::Sharpen` 以及其它带 Size 控件的笔刷类工具显示（后续要加只需改一个工具列表常量）。
- 不做可自定义尺寸列表 / 右键编辑 / 添加删除 / 配置持久化。
- 不新增快捷键，不改动 `[` / `]` 或 Alt+右键拖拽缩放逻辑。
- 不改 `tool_slots` 横向浮动工具条（它已有自己的 5+1+1 预设槽）。
- 不改「大小」输入框本身的行为与取值范围（1..=MAX_BRUSH_SIZE）。

## 2. 截图还原与数值规格

### 2.1 尺寸列表（与截图逐项一致，共 19 个）

```rust
pub(super) const QUICK_BRUSH_SIZES: [f32; 19] = [
    1.0, 2.0, 3.0, 5.0, 7.0, 10.0, 15.0, 20.0, 25.0, 30.0, 40.0, 50.0, 70.0,
    100.0, 150.0, 200.0, 300.0, 500.0, 800.0,
];
```

- 最大值 800 远小于 `MAX_BRUSH_SIZE = 5000`（`crates/paint/src/brush.rs:19`），无需额外 clamp。
- 最小 1 与「大小」字段下限一致（`tools.setBrush` 同范围 1..=MAX_BRUSH_SIZE，见 `tools/brush_resize.rs:25`）。

### 2.2 由截图反推的几何与配色（截图主题 = `ThemeKind::ProMedium`，缩放约 1.5×）

对截图做像素测量后的结论（用于定常量，不要求像素级复刻）：

| 项目 | 截图测量（px，1.5×） | 折算 pt | 方案取值 |
|---|---|---|---|
| 选项栏整高 | 94 | ≈63 | 主行 36 + 快捷行 26 = 62（`ProMedium`） |
| 快捷行文字高度 | ≈15 | ≈10（12pt 字体的数字字形高度） | 正文字体 `proportional(12.0)`（与 `TextStyle::Body` 的 Pro 字号一致，`theme.rs:1080`） |
| 相邻数字间空隙 | ≈25 | ≈16.7 | 左右内边距 6 + 间距 4 → 字间空隙 16 |
| 快捷行整体范围 | x 278..1134，栏体 x 50..1390 | 居中于整条栏（中心 706 vs 720） | 在选项栏内容宽度内水平居中 |
| 数字 idle 颜色 | `rgb(167,167,167)` | — | `t.text_faint`（ProMedium = `rgb(160,160,160)`） |
| 行背景 | 与栏体同为 `rgb(83,83,83)` | — | 不画额外色带/分隔线 |
| 当前值 337 | 不在列表中，无高亮 | — | 匹配用 `size.round()`；不在列表中则不高亮 |

### 2.3 视觉状态

| 状态 | 背景 | 边框 | 文字 |
|---|---|---|---|
| 普通 | 无 | 无 | `t.text_faint` |
| 悬停 | `t.hover`，圆角 `t.radius_sm.min(6.0)` | 无 | `t.text` |
| 选中（当前尺寸） | `t.accent_soft` | 1px `t.accent_border`（Inside） | `t.accent_text` |
| 禁用（橡皮 Block 模式） | 无 | 无 | `t.text_faint` 降不透明度（约 45%） |

- 尺寸：按钮高 24 pt，宽度 = 数字文本宽度 + 左右各 6 pt，按钮间距 4 pt，整行分配高度 26 pt。
- 外观参照 `tool_slots::slot_button`（`crates/ui-egui/src/tool_slots.rs:354-380`）的画法：`allocate_exact_size + Sense::click + painter 居中画 galley`，不使用 egui 默认按钮框，以贴近截图的无框数字观感。
- Tooltip：`format!("{}: {} px", tl!("Size"), n)`（复用已有 `Size` 译文，**不新增 i18n 键**）。
- 无障碍：`WidgetInfo::selected(Role::Button, enabled, selected, &n.to_string())`，测试与读屏按数字标签识别。

## 3. 现状代码盘点

### 3.1 选项栏主结构（`crates/ui-egui/src/panels/options_bar.rs`）

| 位置 | 现状 |
|---|---|
| `options_bar_height(pro, narrow)`（L33-40） | 仅按主题/窄模式返回 `36 / 30 / 42 / 34` 四种高度 |
| `bar(app, ui, id)`（L64-212） | `egui::Panel::top(id).exact_size(options_bar_height(t.pro, narrow))`；内部一个横向 `ScrollArea`；`direction::horizontal_centered` 里先画工具组按钮（L82-125）+ 竖线，再画各工具选项（L127-202） |
| 主选项分支 | `Tool::Brush` / `Tool::Eraser` 在 `brush_specific_options`（L216-337，分 `t.pro` 与非 Pro 两套布局）；`Tool::Smudge` 在 `retouch_brush_options`（L342-374）；三者最后都通过 `crate::brush_panel::commit_gesture(app, ui.ctx(), &before, &brush)` 提交 |
| 特殊模式提前返回 | `app.ui.transform.is_some()`（L127）、`symmetry_ui::options_bar` / `distort_ui::options_bar`（L131）为真时整条栏换成对应控件，不再显示工具选项 |
| 宽度回报（L207-208） | `ui.min_rect().width()` 写入临时数据 `(id, "bar-content")`，供浮动选项栏计算卡片宽度 |
| 现有测试挂载点 | L849-856 的 `mod zoom_buttons_tests; mod size_field_tests; mod hand_tooltips_tests;`（文件位于 `panels/options_bar/` 目录） |

### 3.2 高度与浮动选项栏的消费方

| 位置 | 现状 |
|---|---|
| `crates/ui-egui/src/panels/floats.rs:85-98` | 浮动选项栏卡片高度 `place[3] = options_bar::height(pro, narrow).min(bounds.height())` |
| `crates/ui-egui/src/panels/floats.rs:304-305` | 首次浮动时的初始 `place`（`[.., 620.0, 34.0]`，下一帧会被覆盖） |
| `crates/ui-egui/src/panels/compact_visual_regressions.rs:441-467` | 直接断言 `options_bar_height` 四态高度（保留该函数与断言不动） |
| 同文件 L469+ | `narrow_tool_options_can_scroll_to_the_last_control`：360/800/1280 宽 × 1.0/1.5/2.0 缩放的横向滚动测试 |

### 3.3 画笔尺寸的状态链路（决定点击后怎么落地）

1. 每帧 `app/frame.rs:255` 调用 `paint_mouse::sync_tool_brush(app)`（`canvas/paint_mouse.rs:23-78`）：当前工具已同步时只调用 `tool_slots::capture_live(app)`；切换工具时把旧工具画笔存入 `app.ui.tool_brushes`，并优先取 `tool_slots` 当前槽的笔刷。
2. 选项栏 `bar()` 在 L137 先 `sync_tool_brush(app)`，所以栏内看到的 `app.session.tools.brush` 就是当前工具的 live brush。
3. 尺寸修改由 `BrushSettings` 前后两份拷贝 + `brush_panel::commit_gesture`（`panels/brush_panel.rs:258-263`）→ `send()`（L216-236）发出 `tools.setBrush`，带 `quiet: true` 与 `coalesce: "brush-ui:{gesture}"`，同一手势只记一条命令，并且**不进撤销历史**（笔刷设置不属于文档编辑）。
4. `app.run("tools.setBrush", …)` 成功后 `app.session.tools.brush` 立即更新；下一次 `sync_tool_brush` 的 `capture_live` 会把新笔刷写入当前激活槽（`tool_slots.rs:124-140`）。
5. `tool_slots::capture_live` 比较 `slot.brush == Some(session.tools.brush)`，不一致才抄写，开销可忽略。
6. 橡皮 Block 模式：`eraser_ui::block_mode(app, tool)`（`tools/eraser_ui.rs:73-75`）为真时，现有「大小 / 硬度 / 不透明度」字段被 `add_enabled_ui(!block, …)` 禁用，尺寸不生效。

## 4. 交互与数据流设计

### 4.1 点击行为

```
用户单击数字 n
  ├─ 若当前工具是橡皮且处于 Block 模式 → 按钮禁用，无任何动作
  ├─ 读取 before = app.session.tools.brush.clone()
  ├─ 若 (before.size - n).abs() < f32::EPSILON → 不做任何事（不产生 journal 记录）
  └─ after = before.clone(); after.size = n
       └─ brush_panel::commit_gesture(app, ctx, &before, &after)
            └─ tools.setBrush { brush: { size: n }, quiet: true, coalesce: "brush-ui:{g}" }
       └─ tool_slots::capture_live(app)   // 同一帧内把新笔刷写回当前激活槽
```

- 只改 `size` 一个字段：`opacity`、`hardness`、`mode`、`mix_settings`、动态、纹理、笔尖位图全部原样保留。
- 与在「大小」输入框键入 `n` 后回车**完全等价**：不改 `current_preset`，不改任何已保存预设，不新增撤销步骤。
- 因为 `session.tools.brush` 本来就按工具隔离（`sync_tool_brush` 负责存取 `ui.tool_brushes` 与 `tool_slots`）：
  - 画笔里点 100 → 切到橡皮点 25 → 切回画笔仍是 100，橡皮是 25；
  - 画笔 5 个槽、橡皮/涂抹各 1 个槽各自跟着自己的 live brush 更新；
  - 工具栏右侧「大小」字段下一帧即显示新数值。
- 同一帧若主行控件也改动了本次 `BrushSettings`（极少见），`quick_size_row` 在**主行提交之后**才克隆 `before`，不会覆盖主行改动；两处共用 `commit_gesture` 的 gesture 号，仍合并为同一手势的一条命令。
- 按钮使用 `Sense::click()`，不抢键盘焦点，不影响正在输入的文字字段与快捷键。

### 4.2 高亮（选中）规则

- `selected = (before.size.round() - n).abs() < f32::EPSILON`。
- 337 → 无高亮；337.4 → 四舍五入 337，无高亮；99.6 → 100 高亮；点击 100 后 `size = 100.0` 精确高亮 100。
- 高亮是只读反馈，不改变尺寸；禁用态下仍可保留高亮（但按钮整体变淡）。

## 5. 布局 / 高度 / 视觉规范

### 5.1 选项栏结构调整

当前主行是 `ScrollArea → Frame → direction::horizontal_centered(工具组 + vline + 全部工具选项)`。改为：

```
Panel::top(id).exact_size(height_for(app, t.pro, narrow))
└─ ScrollArea::horizontal()（与现在同一个，两行共用）
   └─ Frame::NONE（右侧留白 2，同现在）
      └─ 垂直两行（item_spacing.y = 0）
         ├─ 第 1 行：高度 = options_bar_height(t.pro, narrow)，方向 direction::row()
         │    └─ 原内容原样搬入：工具组按钮 → vline → 各工具选项（早退逻辑保持不变）
         └─ 第 2 行（仅 quick_sizes_shown(app) 为真时）：
              ├─ 高度 QUICK_SIZE_ROW_H = 26.0
              └─ 在主选项行实际宽度内水平居中放快捷尺寸按钮（direction 感知 RTL）
```

要点：

- 把原来 `horizontal_centered` 闭包里的内容（L78-203，含工具组循环、vline 与所有 `return` 分支）整体提取为一个私有函数 `options_controls(app, ui, t, tool)`，避免嵌套闭包里 `return` 语义混乱。
- 主行子区域固定分配 `options_bar_height(t.pro, narrow)` 高度并使用 `direction::row()` 垂直居中，这样显示快捷行时主行仍保持原来的垂直居中位置，不会在两行之间被拉偏。
- 快捷行水平居中：先量出所有按钮总宽 `total = Σ(glyph_w + 12) + 18×4`（12pt 字体下约 540 pt），在**主选项行实际占用宽度**内 `add_space(((row_width - total) / 2).max(0.0))` 再横向排列按钮（`row_width` 取主选项行 `horizontal_centered` 的 response rect 宽度），这样停靠宽窗时数字仍紧贴「大小 … 混合」下方，不会跑到整窗正中；RTL 下从阅读起始侧对称处理。
- 窄窗口：快捷行与主行在**同一个横向 ScrollArea** 内，共享滚动位置；主行（约 650–750 pt）通常比快捷行（约 540 pt）宽，因此不会额外撑宽选项栏。
- 浮动选项栏：卡片宽度仍由 `(id, "bar-content")` 的 `ui.min_rect().width()` 决定（取两行中的较宽者），高度由新的 `height_for(app, pro, narrow)` 决定；拖动把手、阴影、左右 10 pt 边距逻辑不变。
- `reveal_focused_control(ui)` 保持在两行绘制之后调用，键盘聚焦滚动行为不变。

### 5.2 显示条件（高度计算与绘制必须用同一判据）

```rust
/// 有快捷尺寸行的工具：只有画笔、橡皮、涂抹。
pub(super) fn has_quick_sizes(tool: Tool) -> bool {
    matches!(tool, Tool::Brush | Tool::Eraser | Tool::Smudge)
}

/// 实际显示条件：工具匹配，且选项栏没有被变换/对称变换/变形模式的专用栏取代。
pub(crate) fn quick_sizes_shown(app: &PhotocraftApp) -> bool {
    has_quick_sizes(app.ui.tool)
        && app.ui.transform.is_none()
        && app.ui.symmetry_transform.is_none()
        && app.distort.puppet.is_none()
        && app.distort.perspective.is_none()
        && app.distort.vanishing.is_none()
}
```

- 该判据与 `bar()` 内 L127-133 的早退条件一致，保证「高度多加的 26 pt」和「是否真的画了第二行」永远不会错位。
- 橡皮 Block 模式不隐藏行（保持高度稳定），只把整行禁用变淡，与「大小」字段禁用状态一致。

### 5.3 高度表

新增（旧 `options_bar_height` 保持不动，供现有测试与基础高度使用）：

```rust
pub(super) const QUICK_SIZE_ROW_H: f32 = 26.0;

pub(super) fn options_bar_height_for(tool: Tool, pro: bool, narrow: bool) -> f32 {
    options_bar_height(pro, narrow) + if has_quick_sizes(tool) { QUICK_SIZE_ROW_H } else { 0.0 }
}

pub(crate) fn height_for(app: &PhotocraftApp, pro: bool, narrow: bool) -> f32 {
    options_bar_height(pro, narrow) + if quick_sizes_shown(app) { QUICK_SIZE_ROW_H } else { 0.0 }
}
```

| 主题 / 模式 | 基础高度 | 画笔 / 橡皮 / 涂抹（显示快捷行） |
|---|---|---|
| Pro 标准 | 36 | 62 |
| Pro 窄选项栏 | 30 | 56 |
| 非 Pro 标准 | 42 | 68 |
| 非 Pro 窄选项栏 | 34 | 60 |

- `bar()` 用 `height_for(app, t.pro, narrow)` 作为 `Panel::top` 的 `exact_size`。
- `floats.rs:88` 从 `options_bar::height(pro, narrow)` 改为 `options_bar::height_for(app, pro, narrow)`；`narrow` 局部变量若不再使用一并删除（`pro` 仍被 rail 宽度使用，保留）。
- `floats.rs:305` 的初始高度 `34.0` 可保持不变（下一帧按 `height_for` 修正）或改成基础高度，二选一即可。

## 6. 代码改动清单

| 文件 | 改动 |
|---|---|
| `crates/ui-egui/src/panels/options_bar.rs` | 新增常量与 3 个判定/高度函数；新增 `quick_size_row` 与 `quick_size_button`；把主行内容提取为 `options_controls`；`bar()` 改为垂直两行并改用 `height_for`；挂载 `#[cfg(test)] mod quick_size_tests;` |
| `crates/ui-egui/src/panels/options_bar/quick_size_tests.rs`（新） | 第 7 节的自动化测试 |
| `crates/ui-egui/src/panels/floats.rs` | 浮动选项栏高度改用 `options_bar::height_for(app, pro, narrow)`（L88），清理不再使用的 `narrow` 绑定 |
| 受影响的既有测试 harness（仅高度不足时调大窗口，不改断言） | `options_hit_area_tests.rs`（1400×60，Studio 下 Brush 变成 68 high）、`brush_opacity_minimum_tests.rs`（1400×60）等；实施时以实际测试失败为准逐个处理 |

不改：引擎 / paint / commands / prefs / i18n / tool_slots / 预设文件格式。

### 6.1 `quick_size_row` 伪代码

```rust
fn quick_size_row(app: &mut PhotocraftApp, ui: &mut egui::Ui, t: Tokens, row_width: f32) {
    let tool = app.ui.tool;
    let before = app.session.tools.brush.clone();
    let enabled = !crate::eraser_ui::block_mode(app, tool);
    let current = before.size.round();
    let mut picked: Option<f32> = None;

    // total 为 19 个按钮宽之和 + 18 个间距
    let pad = ((row_width - total) / 2.0).max(0.0);
    ui.add_enabled_ui(enabled, |ui| {
        ui.spacing_mut().item_spacing.x = QUICK_SIZE_GAP; // 4.0
        // 在 row_width 内水平居中（RTL 感知）
        centered_row(ui, |ui| {
            ui.add_space(pad);
            for &v in &QUICK_BRUSH_SIZES {
                let selected = (current - v).abs() < f32::EPSILON;
                let r = quick_size_button(ui, &t, v, selected, ui.is_enabled());
                let r = r.on_hover_text(format!("{}: {} px", tl!("Size"), v as i64));
                if r.clicked() && enabled {
                    picked = Some(v);
                }
            }
        });
    });

    if let Some(v) = picked
        && (before.size - v).abs() > f32::EPSILON
    {
        let mut after = before.clone();
        after.size = v;
        crate::brush_panel::commit_gesture(app, ui.ctx(), &before, &after);
        crate::tool_slots::capture_live(app);
    }
}
```

### 6.2 `quick_size_button` 伪代码

```rust
fn quick_size_button(ui: &mut egui::Ui, t: &Tokens, value: f32, selected: bool, enabled: bool) -> egui::Response {
    let label = (value as i64).to_string();
    let font = egui::FontId::proportional(12.0);
    let color = if !enabled {
        t.text_faint.linear_multiply(0.45)
    } else if selected {
        t.accent_text
    } else {
        t.text_faint
    };
    let galley = ui.painter().layout_no_wrap(label.clone(), font, color);
    let size = egui::vec2(galley.size().x + 2.0 * QUICK_SIZE_PAD_X, QUICK_SIZE_BUTTON_H);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, &label));
    let corner = t.radius_sm.min(6.0);
    if selected && enabled {
        ui.painter().rect_filled(rect, corner, t.accent_soft);
        ui.painter().rect_stroke(rect, corner, egui::Stroke::new(1.0, t.accent_border), egui::StrokeKind::Inside);
    } else if enabled && resp.hovered() {
        ui.painter().rect_filled(rect, corner, t.hover);
    }
    let draw_color = if enabled && resp.hovered() && !selected { t.text } else { color };
    let galley = ui.painter().layout_no_wrap(label, egui::FontId::proportional(12.0), draw_color);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, draw_color);
    resp
}
```

（实现时复用已有 `widgets::vline` / `Tokens` 字段；hover 时重新布局或先定颜色再布局一次即可，不必两遍布局。）

## 7. 测试计划

### 7.1 新增自动化测试（`panels/options_bar/quick_size_tests.rs`）

| # | 测试 | 断言 |
|---|---|---|
| 1 | `quick_sizes_show_for_brush_eraser_and_smudge_only` | Brush / Eraser / Smudge 各自有 19 个数字按钮且标签精确等于列表；Pencil、MixerBrush、Blur、Sharpen、Move 一个都没有；Pro / Classic 两主题都成立 |
| 2 | `clicking_a_quick_size_sets_the_brush_size` | Brush 点击 `100` → `session.tools.brush.size == 100.0`；journal 只新增 1 条 `tools.setBrush`；其它 BrushSettings 字段与点击前逐项相等；`current_preset` 不变 |
| 3 | `clicking_the_current_size_is_a_no_op` | 先设为 100，再点 `100` → journal 条数不变 |
| 4 | `quick_size_marks_the_current_size` | size=50 → `50` 为 selected、其它未选；size=337 → 无任何 selected；点 `150` 后 `150` selected 且「大小」SpinButton 数值为 150 |
| 5 | `quick_sizes_are_per_tool` | 画笔点 100 → 切橡皮点 25 → 切回画笔仍 100、橡皮仍 25（走 `tool_memory::select` / `sync_tool_brush` 真实链路） |
| 6 | `quick_size_updates_the_active_tool_slot` | 画笔激活槽绑定画笔后点击 `300` → 该槽 `brush.as_ref().unwrap().size == 300.0`（验证同帧 `capture_live`） |
| 7 | `eraser_block_mode_disables_quick_sizes` | Eraser Mode=block 时 19 个按钮都是 disabled，点击不改 size、不产生命令；切回 brush 模式恢复可用 |
| 8 | `the_bar_height_grows_only_for_quick_size_tools` | 纯函数：四态高度表（36+26=62 / 30+26=56 / 42+26=68 / 34+26=60）；非三工具返回基础高度；同时用 `ctx.run_ui` 验证 `options_bar` 实际占用的 top 高度与 `height_for` 一致 |
| 9 | `quick_sizes_hide_under_transform_and_symmetry_bars` | 设置 `ui.transform` / `ui.symmetry_transform` 后无数字按钮，且高度退回基础值 |
| 10 | `quick_sizes_fit_the_floating_options_bar` | `floats::show` 或 `options_bar::height_for` + `bar-content`：浮动卡片高度 = 62（ProMedium Brush），切到 Move 后回到 36；卡片内 19 个按钮都在卡片 rect 内、不被裁剪 |

另加一个 `#[ignore]` 的可视化渲染测试（仿 `size_field_tests::render_the_size_field_bars_for_visual_inspection`），对 Brush / Eraser / Smudge × ProMedium / Classic × 当前值 337 / 100 出图，人工核对是否与参考截图一致。

### 7.2 既有测试回归重点

- `panels/compact_visual_regressions.rs::the_narrow_options_bar_preference_shortens_the_bar`（默认工具是 Brush，已改为按 `options_bar_height_for(tool, pro, narrow)` 断言新栏高，仍验证窄选项栏比标准栏矮 6 pt）
- `panels/compact_visual_regressions.rs::narrow_tool_options_can_scroll_to_the_last_control`（360/800/1280 宽 × 三缩放，Brush 栏窄滚动）
- `brush_options_tooltips_tests.rs`（Brush 工具栏首字段仍为 Size，Mode 仍在 Size 右侧）
- `options_bar/size_field_tests.rs`（所有 chip 工具的 Size 字段检查）
- `options_hit_area_tests.rs` / `brush_opacity_minimum_tests.rs`（1400×60 Harness；其实测失败在干净 HEAD 上同样存在，与本改动无关，未改这些 Harness）
- `panels/options_bar/zoom_buttons_tests.rs`、`hand_tooltips_tests.rs`
- `floats` 相关测试（若有）：浮动卡片宽高
- `cargo test -p photocraft-ui-egui` 全量

## 8. 验证与出包

1. 定向测试：`cargo test -p photocraft-ui-egui quick_size`
2. 选项栏相关：`cargo test -p photocraft-ui-egui options_bar` / `brush_options_tooltips` / `options_hit_area` / `size_field` / `the_narrow_options_bar_preference_shortens_the_bar` / `narrow_tool_options_can_scroll_to_the_last_control`
3. 全量：`cargo test -p photocraft-ui-egui`（引擎未改，不必重跑 paint/engine，但可顺带确认干净）
4. 手工验收（Windows 绿色版）：
   - 画笔 / 橡皮 / 涂抹：两行都出现，点数字立即生效，同时「大小」字段数字跟着变；再用数位板画一笔，笔迹粗细等于所选值（受形状动态影响与手动输入同一口径）。
   - 未列出的值 337：无高亮；点 300 后 300 高亮；点 800 正常。
   - 橡皮切 Block 模式：快捷行变灰不可点；切回 Brush 模式恢复。
   - 切到铅笔 / 移动 / 模糊：快捷行消失，栏高恢复；切回画笔恢复。
   - 浮动选项栏（把选项栏拖成浮动）：卡片高度包含第二行，第二行不溢出、不裁切；切工具后卡片高度跟着收放。
   - 窄窗口 / 窄选项栏：两行共享横向滚动，能滚到最后一个 800。
   - 重启软件：当前槽 / 各工具尺寸记忆与使用输入框设置完全一致。
   - 多主题：ProMedium（截图主题）、Classic（浅色 bevel）、Studio 下文字对比度正常。
5. 出包（确认后按仓库文档执行）：Windows x64 绿色便携版 `cargo build --release --locked -p photocraft -j 6`（带 `RUST_MIN_STACK=67108864` 与静态 CRT），产物按 `docs/custom/AGENTS.md` 3.2 节打包到 `E:\000 app\s.PhotoCraft\dist\`；macOS arm64 如需同步出包按 3.1 节。

## 9. 风险、回滚与待确认

### 9.1 风险

| 风险 | 影响 | 对策 |
|---|---|---|
| 高度与绘制条件不一致 | 栏高多 26 pt 但没画第二行，或第二行被裁切 | 高度与绘制共用 `quick_sizes_shown(app)` 一个判据；测试 #8/#9 锁住 |
| 既有 60px 高测试 Harness 放不下两行 | 相关 UI 测试元素被裁 / 坐标偏移 | 实测这些测试在干净 HEAD 已失败；锁定本改动的是新增的 10 个测试与停靠/浮动高度测试 |
| 浮动卡片高度/宽度未同步 | 浮动选项栏第二行被裁或卡片留白 | `floats.rs` 改 `height_for`；测试 #10 锁住 |
| 点击后当前槽没同步 | 切工具后尺寸回到旧值 | 提交后同帧调用 `tool_slots::capture_live(app)`；测试 #6 锁住 |
| 覆盖主行同帧编辑 | 罕见情况下丢主行改动 | 快捷行在主行提交之后再克隆 `before`；共用 gesture key |
| 橡皮 Block 模式仍可点 | 显示尺寸会变但擦除尺寸固定，造成误解 | 与 Size 字段同样禁用；测试 #7 锁住 |

整体改动为纯 UI 增量（约 120–150 行实现 + 测试），风险低；如需回滚，撤销 `options_bar.rs` / `floats.rs` / 新测试文件这一组改动即可，不涉及数据迁移。

### 9.2 待确认（默认按推荐值执行）

1. **生效工具**：只对画笔、橡皮、涂抹三者显示，铅笔 / 混合画笔 / 模糊 / 锐化不显示。——默认按此。
2. **尺寸列表**：固定使用截图中的 19 个值 `1 2 3 5 7 10 15 20 25 30 40 50 70 100 150 200 300 500 800`，不可自定义。——默认按此。
3. **点击语义**：只改当前工具的当前画笔尺寸（等同在「大小」框输入数字），不写入预设文件；当前值不在列表时无高亮。——默认按此。
4. **位置与样式**：选项栏主行下方居中一行无框灰色数字，当前值高亮；显示时选项栏增高 26 pt。——默认按截图与本文规格。
## 10. 实施记录（2026-12-24）

- 实际基线：`engine-0235` @ `a688e58f22`（实施时工作区原本干净，只有未跟踪的计划文档）。
- 改动文件：
  - `crates/ui-egui/src/panels/options_bar.rs`：新增 `QUICK_BRUSH_SIZES` / `QUICK_SIZE_ROW_H` 等常量、`has_quick_sizes` / `quick_sizes_shown` / `quick_sizes_shown_for` / `options_bar_height_for` / `height_for`；`bar()` 改为两行布局，主选项提取为 `options_controls()` 并返回主行实际宽度；新增 `quick_size_row()` / `quick_size_button()`；挂载测试模块。
  - `crates/ui-egui/src/panels/options_bar/quick_size_tests.rs`（新）：10 个自动化测试 + 1 个 `#[ignore]` 渲染检查。
  - `crates/ui-egui/src/panels/floats.rs`：浮动选项栏高度改用 `options_bar::height_for(app, pro, narrow)`。
  - `crates/ui-egui/src/panels/compact_visual_regressions.rs`：`the_narrow_options_bar_preference_shortens_the_bar` 按 `options_bar_height_for` 断言新栏高（默认工具为 Brush）。
- 验证结果：
  - `quick_size_tests`：10 passed / 0 failed（含点击设值、no-op、当前值高亮、按工具独立、槽同步、橡皮 Block 禁用、高度表、停靠栏实际高度、浮动卡片适配、工具可见范围）。
  - `the_narrow_options_bar_preference_shortens_the_bar`：通过（窄栏比标准栏矮 6 pt，Brush 基础 36+26 → 30+26）。
  - 渲染检查（`PHOTOCRAFT_QUICK_SIZE_IMAGES`）：ProMedium 画笔（337）下数字行从「大小」下方延伸到「混合」下方，与参考截图排版一致；橡皮 100 选中态为蓝底白字 + 蓝边。
  - 说明：基线 HEAD 本身存在若干既有失败测试（例如 `tool_memory::tests::selected_tool_and_non_default_options_roundtrip`、`options_hit_area_tests::options_added_regions_preserve_modifiers_and_numeric_drag_rate`、`narrow_tool_options_can_scroll_to_the_last_control` 在 Studio 360 宽下等），已用 stash 回到干净 HEAD 复现确认与本改动无关。
- 出包：已按第 8 节构建 Windows x64 绿色便携版（-j 6、RUST_MIN_STACK=67108864、静态 CRT、默认 heif + portable-default），产物为 `E:\000 app\s.PhotoCraft\dist\photocraft-0.24.0-windows-x64-engine0235-quicksize.exe`。
