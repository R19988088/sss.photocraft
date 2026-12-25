# 光标碰到面板必回箭头 — 修复计划

- 日期：2026-12-25
- 状态：**仅分析与方案，未改代码**
- 适用范围：`crates/ui-egui`（落 `custom-merged`，不动 `vendor/craft-ui` 与 `UPSTREAM.lock` 冻结区）

## 1. 问题与验收口径

**现象**：任何工具的预览形状（笔刷圆环/笔尖轮廓、十字光标、手形、放大镜、钢笔图标、油漆桶、裁剪/变换旋转箭头、选区复制/剪刀徽标等）在指针滑到面板上时仍然显示；面板区域看不到系统鼠标箭头，无法定位。

**目标**：

1. 指针落在**任何面板表面**（停靠面板、浮动工具条/卡片、Brush Settings 等浮动窗口、文档标签条、状态栏、任务栏、对话框/弹出菜单、面板自己的 OS 视口等）时，画布不得再设置任何工具光标形状（包括 OS 光标位图 `cursor_image`、`CursorIcon` 以及画布在指针处画的自定义光标图标/徽标）。
2. 面板空白处/非交互区域显示**系统鼠标箭头**；面板自己的控件光标（文本框 I 形、拖拽把手 Grab、按钮 PointingHand、分割条 Resize 等）保持原样，不被画布覆盖。
3. 指针离开面板回到画布后，工具光标立即恢复；拖动中（画笔从画布拖到面板上、笔刷尺寸拖拽等）同样以面板为准显示箭头。
4. 不影响现有「指针在另一个 OS 浮动面板窗口」的保护（`tool_cursor::pointer_elsewhere`）。

## 2. 根因定位（代码 + egui 机制）

### 2.1 画布所有工具光标都只看 `response.hover_pos()`

- `crates/ui-egui/src/canvas.rs:1681` `draw_canvas_tool_cursor()` 是整个画布光标的唯一分发入口（L1668 调用）：
  - L1688、L1702、L1719、L1721、L1723、L1728、L1731、L1740、L1745、L1747、L1749、L1756、L1783 全部用 `response.hover_pos()` 作为「指针在画布上」的判据；
  - 分支里调用 `ctx.set_cursor_icon(...)`、`tool_cursor::{hand, zoom, pen, circle, crosshair, outline, bucket}`、`icons::cursor` / `cursor_badge` / `cursor_copy_badge`、`crop_ui::draw_turn_cursor`、`transform_tool::draw_handle_cursor`。
- `canvas.rs:1788` `draw_default_tool_cursor()` 在同一个已判定为 `Some(p)` 的位置上给所有绘画类工具画提示（L1829-1882 笔刷轮廓/像素方块/十字等）。
- 画布控件本身是整块矩形：`canvas.rs:2238` `ui.allocate_rect(rect, Sense::click_and_drag())`。面板如果画在画布矩形之上，画布 widget 就在面板下面。

### 2.2 `response.hover_pos()` 为什么会在面板上仍为 `Some`

egui 0.37 的 `Response::hover_pos()`（`response.rs:629`）= `hovered()` 时返回**全局指针位置**，而 `hovered` 由上一帧 widget 命中测试决定（`interaction.rs:252-301` + `hit_test.rs:42-199`）：

1. **只有 sense click/drag 的控件才会挡住下面的 widget**。面板的大块背景通常只是绘制或 `Sense::hover()`：
   - 浮动工具条/卡片 `panels/floats.rs` 的 `palette()` / `panel_card()`（L117-259）用 `ui.new_child` 画在**同一层**，整张卡片只有左边把手（L167-169）或顶部标签条（L211-214）是 `Sense::click_and_drag`，卡片内边距、空白、纯文字标签都不挡命中；
   - craft-ui 浮动面板 `vendor/craft-ui/src/docking/chrome.rs:224` 只对整块 panel `allocate_rect(rect, Sense::hover())`，`hit_test` 里 hover-only 不算 interactive，`hits.drag/click` 仍然是下面的画布；
   - `egui::Window`（`panels/brush_panel.rs:749`、`preset_panels`、`gradient_ui::editor_window`、`type_panels_ui`、`analysis_ui`、`timeline_ui`、`workspace_ui` 等）的 body 只有标签/留白，没有整面 click/drag 控件；
   - 标签条 `canvas/tabs.rs:91-100`、状态栏 `panels/status_bar.rs:40-48` 是 `Order::Foreground` 的 Area，但空白处同样没有 interactive widget。
   - 结果：指针在面板的留白/边距/标签上时，命中测试选中的 click/drag 目标仍是画布 → `response.hovered()` 为真 → `hover_pos()` 为 `Some`。
2. **拖动中 egui 强制只 hover 被拖控件**（`interaction.rs:257-260`）：从画布起笔后把指针拖到面板上，`hovered()` 仍为画布、`hover_pos()` 直接返回全局指针位置，连 `rect.contains` 都不检查，所以绘制中划过面板时笔刷轮廓也一直跟着。
3. 现有保护只覆盖两类，不覆盖窗口内面板：
   - `tool_cursor::pointer_elsewhere`（`tool_cursor.rs:183`，`canvas.rs:1697`）只处理**独立 OS 视口**的浮动面板；
   - `dialogs::free_pointer_over`（`dialogs.rs:83`）只用 `dialogs::rects` 保护模态对话框下的自由画布，不涵盖普通面板/浮动窗口/工具条。

### 2.3 为什么笔刷形状盖住了箭头

- `tool_cursor.rs:61-85` `CursorLifecycle`：每帧 `on_begin_pass` 清 `cursor_image`；`on_end_pass` 只有在**别的控件把 `cursor_icon` 改成了非 `None`** 时才丢弃 `cursor_image`，否则把 `None` 兜底成 `Crosshair`（后端不支持位图时用）。
- 面板留白/标签不设置任何 `cursor_icon` → 画布写入的 `cursor_image` 存活到帧末并交给 OS；OS 自定义位图光标画在所有窗口内容之上，于是面板上显示笔刷轮廓、系统箭头被替换。
- 自绘类光标（`icons::cursor` / `cursor_badge`，`icons.rs:71-114`）用 `Order::Tooltip` 的 Area 把图标画在指针处，并配合 `CursorIcon::None` 隐藏系统箭头；这类只在画布分支调用，门控失效时同样会浮在面板之上。
- 另有独立光标态路径：`canvas.rs:833-935` 对话框下自由画布（手形/缩放/吸管等，依赖 `free_hover`/`free_pointer_over`）、`canvas.rs:2093` `layer_picker_eyedropper`、`canvas.rs:2457` 平移手形、`tools/brush_resize.rs:156` 笔刷尺寸拖拽（`CursorIcon::None` + painter 画圆）、`canvas/select_mask_view.rs:318`、`panels/clip_line_ui.rs:114-115`。这些也需要同一判定，否则仍会在面板上留形状。

## 3. 修复方案

### 3.1 新增统一判定 `pointer_guard::over_panel(ctx, p) -> bool`

新建 `crates/ui-egui/src/pointer_guard.rs`（名字可定，核心是**唯一判据 + 双来源**），合起来判断「指针 p（全局屏幕坐标）是否在面板上」：

1. **Area 类面板自动识别**（无需逐个登记，天然覆盖以后新增的窗口）：
   - 用 `ctx.layer_id_at(p)` 查指针处最上层可交互 Area；排除 `Order::Tooltip` / `Order::Debug`（`icons::cursor` 等自绘光标 Area 也是 `interactable(false)`，天然被排除）与当前画布自己的 layer；
   - 命中任何 `Order::Background / Middle / Foreground` 的 Area（`egui::Window`、`Area::new(...).order(Foreground)`、craft-ui `FloatingFrame`、对话框、菜单、弹出层、标签条、状态栏）即算面板。
   - 另外 `egui::Popup::is_any_open(ctx)` 时一律算面板（与 `dialogs::free_pointer_over` 口径一致）。
2. **同层子 UI 面板按矩形登记**（egui 的 Area 表里没有它们）：
   - 每帧开始时由 `pointer_guard::begin_frame` 清空上一帧之前的数据；各宿主在面板绘制时调用 `pointer_guard::mark(ctx, rect)`（或 `mark_ui(ui)` 取 `ui.max_rect()`），记录 `(rect, frame_nr)`；
   - 查询时同时看**当前帧已登记**和**上一帧登记**（与 egui 的命中测试一样有一帧延迟；也覆盖「面板在静止指针下刚弹出的那一帧」）；
   - 数据按 `ctx.viewport_id()` 分开存（多视口/文档独立窗口的屏幕坐标不互相污染）；
   - 预计 O(面板数 ≤ 数十) 的线性扫描，每帧每个画布只查一次，开销可忽略。
3. **OS 视口面板**：保留 `tool_cursor::pointer_elsewhere` 作为独立前置条件（与 `over_panel` 结果取 OR），不改现有逻辑。

单元可测：用 `egui::Harness` 搭一个 `CentralPanel` 画布 + 同层 `new_child` 卡片 / `egui::Window` / `Area(Foreground)`，断言 `over_panel` 在各区域真假。

### 3.2 画布侧统一门控

- `canvas.rs::draw_canvas_tool_cursor()` 开头只算一次有效指针：

  ```rust
  let hover_pos = response
      .hover_pos()
      .filter(|p| !crate::pointer_guard::over_panel(ctx, *p));
  ```

  把函数内所有 `response.hover_pos()` 换成这个 `hover_pos`；`draw_default_tool_cursor` 继续只用已门控的 `p`，不再自己判断。
- 在 `canvas.rs:833-935` 的对话框自由画布分支、`layer_picker_eyedropper`（L2093）、平移手形（L2457）、`brush_resize`（L156）、`select_mask_view`（L318）同样套用 `over_panel`（对话框已有 `dialogs::rects`，只要把对话框外框也 `mark` 进同一表即可复用）。
- 门控放在**设置任何光标/位图/绘制光标徽标之前**：`set_cursor_icon`、`set_cursor_image`、`icons::cursor*`、`draw_turn_cursor`、`draw_handle_cursor` 等只在有效指针上执行；指针在面板上时画布什么都不设，也不画。
- 面板上的默认箭头由 egui 默认 `CursorIcon::Default` 给出；面板控件在画布之后调用 `on_hover_cursor`/`set_cursor_icon` 时仍能覆盖成 I 形/手形/Resize 等（画布不参与、不覆盖）。

### 3.3 帧末兜底（防止漏网/单帧延迟）

修改 `tool_cursor.rs::CursorLifecycle::on_end_pass`：

- 若指针在面板上（`pointer_guard::over_panel`，包含**当前帧**新登记的面板）：
  - `cursor_image` 仍为 `Some` → 丢弃；
  - `cursor_icon == CursorIcon::None`（画布自己的 sentinel）→ 改成 `CursorIcon::Default`，**不要**按原逻辑兜底成 `Crosshair`。
- 指针不在面板上：完全保持原逻辑（`None` + 有位图 → `Crosshair`；有其它控件改过 icon → 丢弃位图）。
- 自绘图标（`icons::cursor*`）无法靠帧末挽回，必须靠 3.2 的源头门控；`CursorLifecycle` 只作为 OS 位图层的最后保险。

### 3.4 需要登记/确认的面板清单

| 面板 / 宿主 | 位置 | 方式 |
|---|---|---|
| 浮动工具条、工具槽条、rail 卡、Properties 等 panel 卡 | `panels/floats.rs::palette` / `panel_card` | **必须 `mark` 整张卡片 rect**（同层 `new_child`，Area 表查不到） |
| 停靠区、docked 面板分隔/整列 | `panels/panel_docking.rs` / `panels/dock.rs` | 停靠区 `mark`（画布 rect 通常不重叠，作为保险与折叠浮出场景） |
| 任务条（上下文任务栏、裁剪任务条、框架任务条） | `widgets/task_bar.rs`、`canvas/crop_task_bar.rs`、`frame_tool::task_bar` | `mark` 每条任务条 rect |
| 标尺、画布滚动条（画布内浮层，有自己的光标） | `canvas/rulers.rs`、`canvas/scrollbars.rs` | 建议 `mark`；这样标尺上也不会出现笔刷轮廓，标尺自己的 Resize/Crosshair 仍保留 |
| 标题栏/菜单栏、选项栏、左侧工具条 | `panels/titlebar.rs`、`panels/options_bar*`、`panels/toolbar*` | egui `Panel`（非 Area，通常不与画布 rect 重叠）；`mark` 以便未来浮出/重叠 |
| 文档标签条 | `canvas/tabs.rs:91` | 自动（`Order::Foreground` Area）；可 `mark` 其 `tab_strip` rect 作双保险 |
| 状态栏 | `panels/status_bar.rs:40` | 自动（Foreground Area） |
| Brush Settings / 预设 / 渐变 / 文字 / 分析 / 时间轴 / 工作区窗口 | `panels/brush_panel.rs:749` 等 `egui::Window` | 自动（Middle Area） |
| 浮动面板（craft-ui FloatingFrame）与 OS 浮动面板 | `vendor/craft-ui` / `panel_docking::native_viewports` | 窗口内自动（Area）；OS 视口继续 `pointer_elsewhere` |
| 调色板、对话框、菜单、弹出层、通知、取色 HUD | `dialogs.rs`、`dialogs/palette.rs`、`menus/*`、`notices.rs`、`paint_mouse.rs`、`layer_pick_ui.rs` 等 | 自动（Area）；对话框外框同时 `mark` 供 `free_pointer_over` 复用 |

### 3.5 为什么不靠「给面板补 click/drag 命中块」单独解决

- 改 `Sense::hover()` → `Sense::click_and_drag()` 会改变整个面板/停靠系统的 hover 与拖拽语义（跨面板拖图层面板、标签拖拽、滑块/滚动条等），且要改 vendor/craft-ui，风险大、回归面广；
- 更关键的是 egui 在拖动中强制 `hovered = 拖动控件`（`interaction.rs:257-260`），**拖动经过面板时命中块也挡不住 `hover_pos()`**，解决不了画笔拖过面板的场景。
- 因此以「指针几何判定 + 面板登记/Area 查询」为主；给面板补输入阻挡可作为另一项独立改动，不混入本修复。

## 4. 实施步骤

### 阶段 1：判定模块 + 画布主路径 + 同层面板登记

1. 新增 `pointer_guard.rs`：
   - `begin_frame(ctx)` / `mark(ctx, rect)` / `over_panel(ctx, p) -> bool`；
   - Area 判定用 `ctx.layer_id_at`，按 `viewport_id` 存临时数据（`ctx.data_mut`），记录 `frame_nr`；
   - 排除 Tooltip/Debug 层、`interactable(false)` 的 Area、画布自身 layer；`Popup::is_any_open` 算面板。
2. `app/frame.rs::ui_body` 开头调用 `pointer_guard::begin_frame`（或放进 `CursorLifecycle::on_begin_pass`，按视口清理；注意 `ui_body` 每视口只跑一次）。
3. `canvas.rs::draw_canvas_tool_cursor` 收敛 `response.hover_pos()` 为唯一门控后的 `hover_pos`；检查 `draw_default_tool_cursor` 及内部所有 `set_cursor_icon` / `set_cursor_image` / `icons::cursor*` 调用点都只拿有效 `p`。
4. 在 `panels/floats.rs::palette`、`panel_card`、`widgets/task_bar.rs` 加 `mark`；`panels/panel_docking` 停靠区加 `mark`（可选但建议）。
5. `CursorLifecycle::on_end_pass` 加面板兜底逻辑。

### 阶段 2：补齐其余光标路径与画布内浮层

6. 给 `canvas.rs:833-935` 对话框自由画布、`layer_picker_eyedropper`（L2093）、平移手形（L2457）、`brush_resize`（L156）、`select_mask_view`（L318）接入 `over_panel`；`dialogs.rs` 把对话框外框 `mark` 进同一表（其 `rects` 可保留或改为读 `pointer_guard`）。
7. 标尺/滚动条自绘层 `mark`（`rulers.rs`、`scrollbars.rs`）。
8. 全仓审计所有 `set_cursor_icon(CursorIcon::None)` + 自绘光标的位置（`rg 'set_cursor_icon\(.*None|icons::cursor|tool_cursor::'`），确认没有绕过 `over_panel` 的独立入口；对画布外的工具/对话框自身画布（如 `camera_raw_preview_ui`、`select_mask_ui` 等）属于它们自己的面板内交互，不套画布门控。

### 阶段 3：回归测试与验收

9. 新增测试（见第 5 节）。
10. 手动验收（第 6 节），跑测试与格式/静态检查，更新 `docs/custom/PROJECT.md` 记录。

## 5. 测试计划

复用 `crates/ui-egui/src/canvas/tool_cursor/tests.rs` 的 `harness()`（`Harness::builder().with_size(vec2(600,500))` + `CentralPanel` 画布）；现有测试 `brush_hover_uses_an_os_bitmap_that_survives_motion_but_not_tool_or_panel_changes`（L676）只覆盖了 top panel，需要扩展：

1. **同层浮动卡片**：在 harness 的 `ui_body` 中、`document_area` 之后用 `ui.new_child(UiBuilder::new().max_rect(card))` 画一块带边距/标签的卡片（模仿 `floats::palette`/`panel_card`，加 `mark`）。指针移到卡片留白、标签文字上：断言 `platform_output.cursor_image.is_none()`、`cursor_icon == CursorIcon::Default`。换 Brush/Hand/Zoom/Pen/PaintBucket 各测一次。
2. **Area 浮动窗口**：画一个 `egui::Window`（或 `Area::new(..).order(Middle/Foreground)`）覆盖画布一部分，窗口体内放一个 `ui.label` 和留白；指针在窗口 body 留白/标签上：无 `cursor_image`、`cursor_icon == Default`；指针回到画布：位图/图标恢复。
3. **拖动跨面板**：从画布起笔（`Event::PointerButton` 按下 + 多次 `PointerMoved`）拖到浮动卡片上：该帧 `cursor_image.is_none()`、`cursor_icon == Default`；拖回画布恢复。
4. **自绘光标**：切到会走 `icons::cursor`/`cursor_badge` 的工具（如选区移动/复制、变换旋转区、Crop 旋转），指针移到面板上：断言 `cursor_icon == Default` 且不存在 `Tooltip` 层的光标 Area（可通过 `ctx.layer_id_at`/第二帧输出判断；至少断言不是 `None`）。
5. **面板自身光标不被覆盖**：在卡片里放一个 `TextEdit`（I 形）、一个可拖分割条/按钮（PointingHand），悬停时断言 `cursor_icon` 是该控件光标而非 `Default`，同时 `cursor_image.is_none()`。
6. **面板刚在指针下弹出**：指针不动，打开卡片（下一帧才出现）：断言从出现的那一帧起 `cursor_image` 已清掉、显示箭头（验证 `on_end_pass` 兜底用当前帧登记）。
7. **标尺/滚动条**：指针在标尺上无笔刷位图、保留标尺 cursor；滚动条同理。
8. **多视口**：可选，验证按 `viewport_id` 隔离（不影响已有 `pointer_elsewhere` 测试）。

建议命令（Windows / 本机 `RUST_MIN_STACK` 约定）：

```powershell
Set-Location 'E:\000 app\s.PhotoCraft\source\sss.photocraft'
$env:RUST_MIN_STACK = '67108864'
cargo test -p photocraft-ui-egui --locked --lib canvas::tool_cursor
cargo test -p photocraft-ui-egui --locked --lib panel_float_tests
cargo fmt --all -- --check
cargo clippy -p photocraft-ui-egui --all-targets -- -D warnings
```

## 6. 手动验收矩阵

- **工具**（每种都在画布上正常显示、碰到每个面板变箭头、回画布恢复）：
  Brush / Eraser / Pencil（圆环、笔尖轮廓、像素方块、Precise 十字、Caps Lock 十字）、Hand（张开/抓取位图）、Zoom（放大/缩小）、Pen / CurvaturePen（钢笔图标与闭合/续接标识）、PaintBucket、Eyedropper / ColorSampler、Crop / PerspectiveCrop（含旋转箭头）、Free Transform（旋转/缩放/扭曲手形）、Move / 选区移动与复制（箭头 + 徽标）、Type（I 形/文字框光标）、Frame / Artboard / Slice、Gradient、Lasso 等。
- **面板**：标题栏/菜单、选项栏（停靠与浮动）、工具槽条、rail 卡、Properties 卡、Brush Settings 窗口、Presets 窗口、渐变/文字/时间轴/工作区窗口、文档标签条、状态栏、停靠 dock 与 craft-ui 浮动面板、右键菜单/下拉/取色器弹出、任何对话框（Curves 等）与通知、上下文任务栏、裁剪/框架任务条、标尺、滚动条；如启用 OS 浮动面板则一并验证。
- **状态**：静止悬停、快速划过边界、面板在静止指针下打开/关闭、从画布拖到面板/从面板拖回、Alt 临时吸管、Space 手形、笔刷尺寸拖拽（右键拖动）。

## 7. 风险与注意

1. **一帧延迟**：`layer_id_at`/上一帧登记和 egui 命中测试一样晚一帧；新弹出的面板用 `on_end_pass` 的当前帧登记兜底，避免首帧漏出笔刷位图。
2. **多视口**：登记表必须按 `ctx.viewport_id()` 分开，否则文档独立窗口/浮动面板视口的屏幕矩形会误伤主视口；OS 浮动面板仍只走 `pointer_elsewhere`。
3. **不要误伤 Tooltip/Debug 层**：`icons::cursor`/`cursor_badge` 自己也是 Tooltip Area 且 `interactable(false)`，查询时排除 Tooltip 层与不可交互 Area；egui 的普通 tooltip 也不应把画布光标打掉（如需可只排除不可交互的）。
4. **不要盖掉面板控件自己的光标**：画布在面板上「什么都不设」，而不是主动 `set_cursor_icon(Default)`；否则画布若晚于某个控件绘制会把 I 形/手形盖回箭头。
5. **拖动中**：必须用几何判定而非 `response.hovered()`；`hovered()` 在拖动时被 egui 固定为拖动控件，不能用。
6. **自绘光标**：`CursorIcon::None` + `icons::cursor` 的路径不能只做帧末清位图，必须在调用前门控，否则 Tooltip 层的箭头仍会画在面板上。
7. **不改 vendor / 冻结区**；若实现中确实需要 craft-ui 配合登记浮动框，优先利用它已是 Area 的 `layer_id_at` 自动识别，不改 vendor 代码。
8. **性能**：每帧几次线性矩形扫描 + 一次 `layer_id_at`，可忽略；不要在每帧分配新的大容器（复用 `ctx.data` 里的 Vec）。

## 8. 预计改动文件

| 文件 | 改动 |
|---|---|
| `crates/ui-egui/src/pointer_guard.rs`（新） | 面板区域登记表、`layer_id_at` 判定、`over_panel` |
| `crates/ui-egui/src/app/frame.rs` | `ui_body` 开头 `begin_frame` |
| `crates/ui-egui/src/canvas.rs` | `draw_canvas_tool_cursor` / `draw_default_tool_cursor` 及 L833-935、L2093、L2457 等门控 |
| `crates/ui-egui/src/canvas/tool_cursor.rs` | `CursorLifecycle::on_end_pass` 面板兜底；相关单元测试辅助 |
| `crates/ui-egui/src/panels/floats.rs` | `palette` / `panel_card` 登记卡片 rect |
| `crates/ui-egui/src/panels/panel_docking.rs`（或 `dock.rs`） | 停靠区登记（保险） |
| `crates/ui-egui/src/widgets/task_bar.rs`、`canvas/crop_task_bar.rs`、`frame_tool.rs` | 任务条 rect 登记 |
| `crates/ui-egui/src/canvas/rulers.rs`、`canvas/scrollbars.rs` | 标尺/滚动条区域登记（阶段 2） |
| `crates/ui-egui/src/tools/brush_resize.rs`、`canvas/select_mask_view.rs`、`dialogs.rs` | 其余光标路径接入统一判定 / 对话框 rect 登记（阶段 2） |
| `crates/ui-egui/src/canvas/tool_cursor/tests.rs` | 新增面板/拖动/自绘光标回归测试 |

## 9. 验收标准（Definition of Done）

- 手动矩阵里所有「工具 × 面板」组合：指针在面板上**从不出现**工具预览形状，显示系统箭头（或该面板控件自己的光标）；回到画布立即恢复。
- 新增回归测试全部通过，现有 `canvas::tool_cursor`、`panel_float_tests` 不回归；`cargo fmt`、`cargo clippy -p photocraft-ui-egui` 通过。
- 未修改 `vendor/craft-ui`、冻结区文件与上游 `main` 分支。