# 画笔面板：常用预设 + 快捷尺寸 + D 模板右侧顺序调整 详细计划

- 日期：2026-12-25
- 状态：**仅分析与方案，未改代码**
- 依据：用户附 4 张截图（`QQ_1798174669880.png` / `QQ_1798174721550.png` / `QQ_1798174749844.png` / `QQ_1798174920075.png`）
- 代码基线：当前 checkout `engine-0235`（工作树有未提交改动：快捷尺寸行、选项栏等）。按工作区约定最终改动落 `custom-merged`；开工前先对齐分支/提交，本计划不涉及 git 操作。
- 相关体验：修改 egui 面板验证走 dev/test profile（`cargo test -p photocraft-ui-egui --lib --no-run -j 6`），仅出包才 `cargo build --release --locked -p photocraft -j 6`。

---

## 1. 需求与截图对照

| # | 用户原话 | 截图 | 目标行为 |
|---|---|---|---|
| 1 | 在单条上按右键 增加 加入常用预设功能（常用面板的预设上按右键加入 移除常用） | 图 1：画笔行右键菜单「重命名画笔… / 删除画笔 / 加入常用」，红箭头指向顶部「常用」标签 | 画笔列表每一行（列表/网格/卡片视图）右键菜单新增常用切换：未加入显示「加入常用预设」，已加入显示「移除常用」；「常用」标签里的预设右键同样可加入/移除常用（并保留重命名、删除） |
| 2 | 图 2 顶部加入常用切换，下面显示快捷尺寸 | 图 2：Brushes 卡片顶部标签条「画笔 \| 常用」；底部 3 行快捷尺寸 `1 2 3 5 7 10 15 20 / 30 40 50 65 80 100 120 150 / 200 300 500 800 1000 1500 2000`，当前 100 高亮 | Brushes 卡片增加「常用」标签，与「画笔」并列在顶部标签条；标签内容底部固定显示快捷尺寸网格（23 个尺寸），点击直接改当前工具笔刷尺寸，当前尺寸高亮 |
| 3 | 快捷尺寸部分固定高度拉伸面板高度的时候尺寸部分不变 | 图 3：蓝框圈出底部快捷尺寸区 | 快捷尺寸区高度只由面板宽度/常量决定，与面板高度无关；上下拖动分隔条或拉伸窗口时，只有上方预设列表视口变高/变矮，快捷尺寸区高度、行数、底部位置不变 |
| 4 | D 模板修改下右侧顺序 把图层和画笔面板对调 图 4 | 图 4：右侧自上而下 颜色/色板 → 画笔/常用 → 图层/通道/路径 | D 模板右侧卡片顺序改为：**颜色（颜色/色板） → 画笔（画笔/常用） → 图层（图层/通道/路径）**；已有保存过布局的 D 模板也要迁移到新顺序；其他模板不变 |

---

## 2. 现状盘点（代码级）

### 2.1 Brushes 停靠面板（`crates/ui-egui/src/panels/brushes_tab.rs`）

- `Group::Brushes.tabs(true)` 目前只有 `&["Brushes"]`；`panel_docking.rs::PANELS` 只注册 `("brushes", "Brushes", Group::Brushes)`；`DockTabs.brushes: usize` 已存在（选中标签索引，可持久化）。
- `brushes_tab::show(app, ui)`（约 L1199）：顶部搜索行（`搜索画笔` + 导入/新建/删除图标）→ `preset_list(... max_height = ui.available_height().max(120.0))`；没有标签、没有底部快捷尺寸区。
- 预设右键菜单在 `preset_interactions`（约 L311）：目前只有「重命名画笔…」「删除画笔」，列表行 `list_row`（L418）、网格 `grid_cell`（L465）、卡片 `preset_card`（L582）三处共用；`brush_picker.rs`（工具选项栏下拉选择器）也复用 `preset_list`（L346）。
- `preset_list` 的 `Action` 枚举（L45）只有 Choose / Rename / Delete / DeleteGroup / Move 等，没有常用动作。

### 2.2 快捷尺寸（`crates/ui-egui/src/panels/options_bar.rs`）

- 目前只在选项栏有一行快捷尺寸：`QUICK_BRUSH_SIZES: [f32; 19] = [1, 2, 3, 5, 7, 10, 15, 20, 25, 30, 40, 50, 70, 100, 150, 200, 300, 500, 800]`，水平 `ScrollArea` 里单行 26 pt 高按钮，当前尺寸高亮；灰显规则（`eraserBlocksPaint`）和提交路径（`tools.setBrush.v1` + `commit_gesture` + 指针抬起 `capture_live`）都在这一块。
- 与图 2 的差异：截图是 **23 个值**：新增 `80, 120, 1000, 1500, 2000`，`70 → 65`，去掉 `25`。面板与选项栏应共用同一份常量和同一个按钮/提交实现，否则两处尺寸表会漂移（这是对选项栏的可见变更，见 §4 D3）。
- 面板快捷尺寸区目前不存在；`brushes_tab::show` 直接把全部可用高度给了列表。

### 2.3 常用（收藏）持久化现状

- `Preferences::brush_panel: Value`（`crates/engine/src/prefs.rs` L1457，注释：Brushes 面板记忆视图）目前只存 `{"group": "<分组名>"}`：`brushes_tab::remembered_group()`（L1248）→ `persist()`（L1268）→ `restore()`（L1262）。
- `BrushesPanelState`（`panels/brush_panel.rs` L84）没有 favorites 字段；`ui.get`/`ui.set` 已暴露 `brushesView` 等，不含收藏。
- 引擎侧预设命令（`engine/src/cmd/brush_cmds.rs`）：`brush.presets.save/update/delete`、`rename`（`brush_preset_cmds.rs::rename_at`）；选择按**名称**（大小写不敏感，名称唯一）。注意 `brush.presets.update` 在改动设置时会**换新的 `id`**（L1076-1080 注释），所以常用列表不能按 `id` 存，必须按名称存。
- 颜色收藏等已有翻译键 `Add to Favorites` / `Remove from Favorites` 的中文是「添加到收藏 / 从收藏中移除」，语气与「常用」不一致，不能直接复用（见 §5 i18n）。

### 2.4 D 模板顺序与用户已保存布局

- 代码内置顺序：`dock.rs` `Group::ALL` = `[Color, Properties, Character, Navigator, History, Layers, Brushes, ToolPresets, Presets]`（Layers 在 Brushes 前面）；D 模板在 `menus/invoke.rs::apply_workspace`（L892-908）重置 `ui.dock = Default::default()`，可见卡片由 `dock.order()` 过滤得到 **Color → Layers → Brushes**；`menus/workspace_ui.rs::tests::the_default_template_d_orders_the_right_dock` 与 `dock/tests.rs::the_default_template_d_shows_color_layers_and_brushes` 都断言 `[Color, Layers, Brushes]`。
- 但实际运行的用户环境（`dist/PhotoCraftData/preferences.json`，13:01 写入）：
  - `panelLayout.workspace = "D"`，`panelLayout.dock.order = []`；
  - **`panelLayout.docking` 存在已保存的 craft-ui 布局**：右列卡片组依次是 `[color, swatches]`、`[layers, channels, paths]`、`[brushes]`，各组带自己的 `height`（约 Color 240.8 / Layers 289.06 / Brushes 294.94），列宽 290（Pro 默认）；
  - `brushPanel = {"group": ""}`。
- 结论：**只改 `apply_workspace` 或 `Group::ALL` 不够**——用户带「记住工作区改动」的已保存 `docking` 布局会直接覆盖内置顺序，必须做 **D 模板保存布局迁移**。同时不能改全局 `Group::ALL`（Essentials 等其他模板沿用上游 Photoshop 顺序，改了会连带变化并打穿一批 dock 测试）。

### 2.5 现有测试约束（必须同步改）

| 位置 | 现有断言/夹具 | 影响 |
|---|---|---|
| `dock/tests.rs::brushes_is_the_only_tab_of_its_strip`（L286） | `Group::Brushes.tabs(true) == &["Brushes"]` | 新增「常用」标签后变两标签，测试改名/改断言 |
| `dock.rs` `Group::scrolls_itself` 相关测试（`dock/tests.rs` 约 L731） | `Brushes` 只有索引 0 自己滚动 | 索引 1 也要自己滚动 |
| `dock/tests.rs::the_default_template_d_shows_color_layers_and_brushes`（L980） | `[Color, Layers, Brushes]` | 改为 `[Color, Brushes, Layers]` |
| `menus/workspace_ui.rs::the_default_template_d_orders_the_right_dock`（L571-589） | 同上 | 同上，注释同步 |
| `dock/tests.rs` 高度/填充用例（L548-620 等） | Colors/Properties/Layers 高度与 filler 规则 | Brushes 的 min/default/compact 调整后需复核 |
| `brushes_tab/tests.rs::the_brushes_tab_draws_one_preview_size`、`the_preset_list_keeps_its_scrollbar_on_screen`（L408/L433） | 直接 `show(app, ui)`，列表占满高度 | `show` 拆分后更新入口（带 tab 参数），滚动条测试需扣掉底部快捷尺寸区 |
| `brushes_tab/tests.rs` 约 L575-589 持久化用例 | `prefs.brush_panel == json!({"group": "Dry Media"})` | 新 schema 带 `favorites`，更新期望 |
| `options_bar/quick_size_tests.rs` | 19 个尺寸标签、宽度/高亮断言 | 23 个值 + 迁移到共享模块后更新 import/计数 |
| `i18n/tests.rs`（`bundled_catalogs_are_consistent`、complete 语言键完整检查） | 34 个 TSV 键一致 | 新词条需补全 34 个 TSV |
| 控制通道 `ui.get facets / ui.get {facets}` 等 | 若把 favorites 放进 `BrushesPanelState` 会出现在序列化快照 | 复核相关精确 JSON 断言 |

---

## 3. 目标效果（可验收）

1. **右键菜单**：在 Brushes 卡片的「画笔」标签列表行/网格/卡片上右键，除现有重命名/删除外新增「加入常用预设」；已加入的显示「移除常用」。「常用」标签的预设行右键同样有「重命名画笔… / 删除画笔 / 移除常用（或加入常用预设）」。点击立即生效并持久化，重启后仍在。
2. **顶部切换**：Brushes 卡片标签条变为「画笔 | 常用」（dock 原生标签样式，与图 1/2/4 一致），点击切换内容区，选中标签随 `dockTabs.brushes` 持久化。「常用」标签内容：搜索行 + 收藏预设列表（按加入顺序平铺、无分组头）+ 空态提示。
3. **快捷尺寸**：两个标签底部都显示同一块快捷尺寸区：23 个值，默认宽 290/300 pt 时 8 列 3 行（8/8/7），当前工具笔刷尺寸高亮（四舍五入到整数比较），点击把当前工具笔刷尺寸设为该值（走与选项栏相同的提交/指针释放/橡皮遮挡规则）；完全对齐图 2/3。
4. **固定高度**：面板高度在最小高度以上任意拉伸（拖分隔条、改窗口高度），快捷尺寸区高度、列数、行数、底部位置完全不变；只有上方预设列表视口高度变化。面板宽度变化时列数按规则自适应（8→7→…列），高度随行数变化但仍与面板高度无关。
5. **D 模板顺序**：D 模板右侧自上而下 = 颜色/色板 → 画笔/常用 → 图层/通道/路径（图 4）。新会话、重新切换 D、以及已保存旧 D 布局的用户重启后都成立；其他模板顺序不变。
6. 全部定向测试通过；不回归已知会红的测试。

---

## 4. 总体设计决策

| 决策 | 选择 | 理由 / 备选 |
|---|---|---|
| **D1 「常用」的承载方式** | 做成 `Group::Brushes` 的**第二个 dock 标签**：`Group::Brushes.tabs(true) = &["Brushes", "Frequently Used"]`，在 `PANELS` 注册 `("brushFavorites", "Frequently Used", Group::Brushes)`，内容在 `dock_body` 里按 `DockTabs.brushes` 0/1 分发 | 图 1/2/4 的「常用」就是 dock 标签条样式（与图层面板「图层\|通道\|路径」同款）；切换与选中态直接复用 `DockTabs.brushes` 和现有布局持久化；无需自绘标签的 hover/焦点/无障碍。代价：要迁移已保存 `docking` 布局、更新注册表与固定面板清单。**备选**（不推荐）：在 `brushes_tab::show` 内部自绘分段切换，省掉 dock 迁移，但外观/交互与截图不符且要自己持久化选中态 |
| **D2 常用数据格式** | 存 `Preferences::brush_panel` JSON：`{"group": "...", "favorites": ["Hard Round", ...]}`；按**名称**存、追加顺序、大小写不敏感去重 | 与现有面板偏好同处；预设命令全按名称定位，重命名/删除都能按名称对账；不能用 `id`（`brush.presets.update` 会换新 id）。不做撤销/日志（视图偏好，不是文档编辑），与分组翻页一致 |
| **D3 快捷尺寸数据源** | 新建共享模块，`QUICK_BRUSH_SIZES: [f32; 23]`，选项栏与 Brushes 面板共用；值取图 2 的 23 个 | 两处尺寸必须一致；选项栏由 19→23 是**有意的可见变更**：去掉 `25`、`70→65`、新增 `80/120/1000/1500/2000`。选项栏仍在水平 `ScrollArea` 内，宽度可横向滚动，需在 1280/1440 宽复核；更新 `quick_size_tests` |
| **D4 D 模板顺序** | 不改 `Group::ALL`；只给 D 模板专属顺序（`apply_workspace` D 分支写入显式 `dock.order`），并新增一次性 **D 保存布局迁移**（重排卡片组 + 插入 `brushFavorites` + 调整画笔高度），带版本标记 | 不影响 Essentials 等其他模板与上游顺序；同时覆盖「用户已保存 `docking` 布局」这一真实情况 |
| **D5 「常用」列表的拖拽** | 首版**禁用**常用列表内的拖拽排序（只支持点击选择、双击/点击应用、右键菜单） | 常用是平铺虚拟列表，复用带分组语义的拖拽落点会把预设误移到别的分组；排序需求未提出，留待后续显式设计 |
| **D6 工具下拉选择器（brush_picker）** | 本次**不加**常用菜单（继续调用 `preset_list` 的空常用上下文） | 需求只说画笔面板与常用面板；picker 里右键菜单保持原样，避免把 app/prefs 依赖带进 picker |
| **D7 画布 D 卡片高度** | `Group::Brushes` 高度指标上调：min 100→260、default 200→380、compact 150→280、fill 100；D 迁移时旧 Brushes 高 < 380 提到 380（由底部 Layers filler 吸收） | 新内容固定占约 103 pt（3 行）+搜索行，原 200/295 高度列表区过窄；Layers 调到最底后自然成为列填充者（`fillers()` 取最底打开组，`preferred_fill 500`），符合「图层吃剩余高度」的既有行为 |

---

## 5. 详细改造方案

### 5.1 共享快捷尺寸模块（新文件，建议 `crates/ui-egui/src/panels/brush_quick_sizes.rs`）

**常量**

```rust
/// Single source of truth for the quick-size buttons (options bar row + Brushes panel grid).
pub const QUICK_BRUSH_SIZES: [f32; 23] = [
    1.0, 2.0, 3.0, 5.0, 7.0, 10.0, 15.0, 20.0,
    30.0, 40.0, 50.0, 65.0, 80.0, 100.0, 120.0, 150.0,
    200.0, 300.0, 500.0, 800.0, 1000.0, 1500.0, 2000.0,
];
```

**面板网格参数（建议初值，按图 2 微调）**

| 常量 | 建议值 | 说明 |
|---|---|---|
| `QS_MAX_COLS` | 8 | 290/300 pt 宽默认 8 列，23 项 = 8/8/7 三行（对齐图 2） |
| `QS_MIN_CELL_W` | 30.0 | 最小可点按格宽；`cols = floor((inner_w + QS_COL_GAP) / (QS_MIN_CELL_W + QS_COL_GAP)).clamp(1, 8)`；290 pt 宽（Pro body 内宽 ≈ 274）→ 8 列；250 pt 宽（内宽 ≈ 234）→ 7 列 4 行 |
| `QS_ROW_H` | 24.0 | 单行按钮高（图 2 约 20–22 pt，可按截图取 22–24） |
| `QS_ROW_GAP` / `QS_COL_GAP` | 4.0 | 行/列间距；每列等宽 `cell_w = (inner_w - (cols-1)*QS_COL_GAP) / cols`，数字居中 |
| `QS_PAD_TOP` / `QS_DIVIDER_GAP` / `QS_PAD_BOTTOM` | 8.0 / 6.0 / 8.0 | 分隔线（1 pt 细线，全宽）上下留白与底部留白 |
| 高度函数 | `rows = 23.div_ceil(cols)`；`quick_sizes_height(inner_w) = QS_PAD_TOP + 1.0 + QS_DIVIDER_GAP + rows*QS_ROW_H + (rows-1)*QS_ROW_GAP + QS_PAD_BOTTOM` | 3 行时约 **103 pt**；4 行约 131 pt。**函数签名里没有高度参数**——从结构上保证与面板高度无关 |

**绘制与交互 API（供两处复用）**

- `quick_size_button(ui, value, selected) -> Response`：按钮外观 + 高亮（`theme.accent` 底/描边，文字反色或加粗，对齐图 2 的 100 高亮）；hover 反馈；宽度由调用方给（选项栏 24 pt 高、8×8 小圆点缩略图 + 数字；面板只显示数字）。
- `apply_quick_size(app, ctx_frame_id, size)`：逻辑从 `options_bar.rs` 现在的 `set_quick_size` 搬过来——`tool_slots::capture_live` / `round_brush_size`（整数化）+ `commit_gesture("tools.setBrush.v1", json!({"size": ...}))`，指针仍按下时不重复提交（等抬起）；灰显条件 `eraserBlocksPaint` 保持不变。
- `is_quick_size_selected(current: f32, value: f32) -> bool`：`current.round() == value`（与选项栏一致）。
- 选项栏 `show_quick_sizes_row` 改为调用共享常量与按钮函数，布局（单行、水平滚动、26 pt 行高）不变；测试 import 路径更新。

### 5.2 Brushes 面板布局：上列表 + 下固定快捷尺寸（`panels/brushes_tab.rs`，可拆 `brushes_panel.rs`）

`brushes_tab::show` 重构为「标签内容 + 共享页脚」两层：

```
pub fn show(app, ui)            // 画笔标签：搜索行 + 预设列表（弹性）+ 页脚
pub fn show_favorites(app, ui)  // 常用标签：搜索行 + 常用列表（弹性）+ 页脚
fn brushes_panel_frame(app, ui, body: impl FnOnce(&mut Ui))  // 共享：算高度，先画 body（列表），再画固定页脚
```

`brushes_panel_frame` 关键步骤（高度不变性的核心）：

1. `let inner_w = ui.available_width(); let footer_h = brush_quick_sizes::quick_sizes_height(inner_w);`
2. `let avail_h = ui.available_height(); let list_h = (avail_h - footer_h - 1.0).max(0.0);`
   - 高度参数从不出现在 `quick_sizes_height` 里 → `footer_h` 恒定。
3. 在 `allocate_ui_with_layout(vec2(inner_w, list_h), Layout::top_down(...))` 里画 body：
   - 搜索行（`搜索画笔` 输入框 + 画笔标签的导入/新建/删除图标；常用标签保留搜索输入框，action 图标可隐藏，见 D-空态）；
   - `preset_list(..., ListLayout { max_height: list_h - search_row_h - gap, .. })`；列表 `ScrollArea` 自己滚动（`scrolls_itself` 对两个标签都返回 true，外层不再套滚动区，否则页脚会跟列表一起滚走）。
4. 剩余 rect 精确画出 1 pt 分隔线 + `quick_sizes_height` 高的网格（rows × cols，逐行 `horizontal` 等宽 cell，最后一行左对齐空位）；当前尺寸高亮，点击调用 `apply_quick_size`。
5. 保险：`ui.set_min_height(avail_h)` / `ui.set_min_width(inner_w)` 防止 egui 收缩导致布局抖动；底部位置用 `ui.max_rect().bottom()` 锚定，列表视口吃掉所有增量。

**最小高度保护**：面板内容最小高度 = 标签条 28（dock strip）+ body 上下 margin 16 + 搜索行 ~32 + 列表最小 2–3 行（76–114）+ 分隔+页脚 103 ≈ 255 → `Group::Brushes` 的 `min_height` 由 100 提到 **260**（D 的 `dock_heights` 同步）；低于最小高度时由 craft-ui 的最小高度挡住拖动，页脚不会被裁掉。

**「记住」的搜索词**：两个标签共用 `app.ui.brushes_panel.filter`（同一个搜索框语义，切换标签不丢输入）；切到常用标签时只过滤常用预设。若实现时发现来回切换保留过滤让用户困惑，可改成 `favorites_filter: String` 独立字段（不影响其他布局）。

### 5.3 「常用」标签的注册、渲染与迁移

**注册（`Group::Brushes` 两个标签）**

| 文件 | 改动 |
|---|---|
| `dock.rs` | `Group::tabs`: `Brushes => &["Brushes", "Frequently Used"]`；`scrolls_itself`: `(Group::Brushes, 0..=1) => true`；`Group::Brushes` 指标：`min_height 260`、`default_height 380`、`compact_height 280`、`preferred_fill 100`（保持高于其它组被压缩的优先级：fill 最小） |
| `panels/panel_docking.rs` | `PANELS` 增 `("brushFavorites", "Frequently Used", Group::Brushes)`；`PanelContent::D` 的 `dock_heights` 更新 Brushes 数值并复核 filler 落在底部 Layers |
| `panels/dock.rs` | `dock_body` 的 `Group::Brushes` 分支按 `tab` 0/1 分发 `brushes_tab::show` / `brushes_tab::show_favorites`；`panel_is_visible` 不需要新字段（组可见性仍由 `Panels.brushes` 管） |
| `menus/workspace_ui.rs` | `D_FIXED_PANELS` 增 `"brushFavorites"`（D 固定卡片不可关闭；`d_keeps_panel_open` 返回 true，标签菜单尾部不出现关闭项） |
| `state/color_panel.rs` | 不需要新字段：选中标签沿用 `DockTabs.brushes`（0 画笔 / 1 常用） |

**常用列表渲染（`show_favorites`）**

- 取 `app.ui.brushes_panel.favorites`（内存镜像，见 §5.4），按顺序解析成 `&BrushPreset`（名称大小写不敏感匹配）；找不到的名称视为失效条目（渲染时跳过，并在本轮 `prune` 一并清掉）。
- 搜索过滤后逐行用现有 `list_row`（无分组缩进、无折叠箭头），点击/双击 = 选择预设（与画笔标签同一条路径：`tools.setBrush` + `current_preset` + 指针释放提交）；当前预设高亮沿用现有逻辑；工具提示/拖放预览不需要。
- 拖拽：**不注册** drag source / drop target（D5）。
- 空态：无常用时居中两行提示「还没有常用画笔」「在画笔上右键可加入常用」；有常用但搜索无结果时复用画笔标签的空搜索提示。
- 右键菜单：与画笔标签共用 `preset_interactions`（见 §5.4）。

**已保存 D 布局的迁移（`panel_docking::migrate_d_template`）**

- 调用时机：`dock::restore` 中 `apply(app, &saved)` → `strip_d_rail_panels(app)` 之后，仅当 `app.ui.workspace == "D"` 且 `panel_layout["dOrderVersion"]` 缺失/`< 2`。
- 对 `app.ui.docking`（`workspace.layout` 与 `workspace.saved` 两份）做结构迁移（纯函数 + 单测）：
  1. 找到右侧/末尾停靠列（含 `color`/`swatches` 组的那一列）；只处理这一列，不碰左侧工具条、底部、浮动窗。
  2. 在含 `"brushes"` 的组 `panels` 中，若没有 `"brushFavorites"` 则在 `"brushes"` 后插入它（保持 `active = 0`，现有 `dock_tabs.brushes` 仍是 0 画笔 / 1 常用）。
  3. 把该列三个卡片组按 **颜色组 → 画笔组 → 图层组** 重排（识别：含 `color`/`swatches` 的组；含 `brushes`/`brushFavorites` 的组；含 `layers`/`channels`/`paths` 的组）。只搬组合法节点，**节点上的 `height` 跟着节点走**；列里若还有未知/其它组则保持相对位置不强行丢弃（识别不到三组时只做第 2 步、不重排）。
  4. 高度：若搬完的画笔组 `height < 380`，提到 380（差额自然由最底的 Layers filler 吸收）。
  5. 迁移后用 `craft_ui` 校验函数校验布局合法；不合法则整份放弃迁移（保留旧布局，下一帧 `valid` 逻辑回退默认），绝不写入半成品。
  6. 迁移成功后置 `app.session.edit_prefs(|p| p.panel_layout["dOrderVersion"] = json!(2))`；`dock::snapshot` 写 `panel_layout` 时保留该标记键（与 `docking`/`dock` 同写）；无标记且已是新顺序（如全新 D 第一次保存）直接写 2。
- `app.ui.dock.order`（legacy 路径与 `fit_heights`）：若为显式向量且相对顺序仍是旧的 `Color → Layers → Brushes`（其它组位置不动），改成 `Color → Brushes → Layers`；向量为空时无需处理。
- 幂等：新布局已有 `brushFavorites` 且顺序已是 Color→Brushes→Layers 时是 no-op；用户之后在 D 里手动拖回的顺序因标记=2 不再被覆盖。

### 5.4 右键菜单与常用数据流

**状态与持久化（`crates/ui-egui/src/panels/brush_panel.rs` + `brushes_tab.rs`）**

- `BrushesPanelState` 新增 `#[serde(default)] pub favorites: Vec<String>`（内存镜像，渲染直接读）。
- `restore(app)`：读 `prefs.brush_panel`（`group` + `favorites`），清洗（trim、去空、大小写不敏感去重、保序、上限 200），与当前预设库求交集（`prune`），写入 `app.ui.brushes_panel.favorites`。
- `persist(app, ctx)`：比较 `remembered_view()` 与新 JSON，有变化才写；新 JSON 固定为 `{"group": <当前分组>, "favorites": [...]}`（空数组也写，便于 schema 明确；同步改旧测试期望）。`remembered_group()` 合并进 `remembered_view()`，不再单独产出只有 `group` 的对象（否则任何分组翻页都会把 favorites 抹掉）。
- 预设库变化（其它入口删/改/重置/导入覆盖预设）在每帧 `persist` 前做一次 `prune`（仅当 `session.tools.presets` 的版本/长度变化或 `len` 不匹配时，避免每帧 O(n) 扫描）：移除库中已不存在的名称。

**右键菜单（`preset_interactions` 增加上下文）**

```rust
enum FavoriteMenu { Hide, Toggle { is_favorite: bool } }
```

| 当前所在标签 | `is_favorite` | 菜单项（自上而下） |
|---|---|---|
| 画笔 / 常用 | false | 重命名画笔… / 删除画笔 / ─── / **加入常用预设** |
| 画笔 / 常用 | true | 重命名画笔… / 删除画笔 / ─── / **移除常用** |

- 勾选/点击后 `ui.close()`（现有菜单项写法）；`Action::ToggleFavorite(String)` 加入 `Action` 枚举；`apply(app, actions)` 处理：
  - 加入：名称不在列表（大小写不敏感）则 push 到末尾（加入顺序 = 常用列表顺序）；已存在不重复。
  - 移除：大小写不敏感 retain 掉。
  - 改名成功（`Action::Rename` 执行完 `brush.presets.rename` 后）：把 favorites 中旧名原位替换为新名。
  - 删除 / 删除分组（`Action::Delete` / `DeleteGroup` 成功后）：移除对应名称（分组删除按命令返回/删除前快照里该组预设名清理）。
  - 以上操作后立即 `persist`（不等指针抬起也无妨，下一次 persist 幂等）。
- 三处行渲染（list/grid/card）把 `is_favorite` 与 `in_favorites_tab` 传到 `preset_interactions`；`brush_picker.rs` 调用 `preset_list` 时传 `FavoriteMenu::Hide`，保持原菜单（D6）。
- 常用列表的右键菜单同样保留「重命名画笔…」「删除画笔」，改名/删除后列表与 favorites 实时一致（改名保留在常用，删除则条目消失）。

### 5.5 D 模板顺序对调（`menus/invoke.rs` / `dock.rs` / `panels/panel_docking.rs`）

**顺序来源**

- 新增 `Group::D_ORDER`（或 `dock.order` 的 D 常量）：
  `[Color, Brushes, Layers, Properties, Character, Navigator, History, ToolPresets, Presets]`
  —— 可见三组在前（Color → Brushes → Layers），隐藏组排后，避免 `order()` 的「缺省补位」把隐藏组插到可见组中间。
- `apply_workspace` 的 D 分支：重置 `app.ui.dock` 后写入 `app.ui.dock.order = D_ORDER.to_vec()`，`app.ui.dock_tabs.brushes = 0`；后续 `legacy_layout` / `fit_heights` / 测试都从 `dock.order()` 拿到 `[Color, Brushes, Layers]`。
- `Group::ALL` 保持原样（Essentials 等模板不动）。
- 注释同步：`menus/workspace_ui.rs` 的模板说明、`dock.rs` `restore` 注释（L561）、`menus/invoke.rs` D 分支注释（L893）。

**高度与 filler**

- `fillers()` 取列内最底部的打开组 → 现在是 **Layers**（`preferred_fill 500`），随窗口增高吃剩余空间；Brushes 是有上限的固定区（其内部再按 §5.2 把增量给列表、页脚固定）。
- `Group::Brushes` 新指标：`min_height 260 / default_height 380 / compact_height 280 / preferred_fill 100`；`PanelContent::D` 的 `dock_heights` 使用同一组数值（原表里把 Brushes 放末尾的写法一并检查）。
- D 默认列宽不变（Pro 290 / Studio 300）；290 pt 内宽下快捷尺寸 8 列 3 行成立。

---

## 6. 涉及文件清单

| 文件 | 改动 |
|---|---|
| `crates/ui-egui/src/panels/brush_quick_sizes.rs`（新） | 23 个尺寸常量、网格列数/高度函数、按钮绘制、`apply_quick_size`、选中判断 |
| `crates/ui-egui/src/panels/options_bar.rs` | 删除本地 `QUICK_BRUSH_SIZES` / 快捷行绘制，改调共享模块（交互不变，19→23 值） |
| `crates/ui-egui/src/panels/brushes_tab.rs` | `Action::ToggleFavorite`；`BrushesPanelState.favorites`；`preset_interactions` 常用切换；`show` 拆 `brushes_panel_frame` + 固定页脚；`show_favorites`；`restore`/`persist` 新 schema + prune |
| `crates/ui-egui/src/panels/brush_panel.rs` | `BrushesPanelState` 新字段（serde default），面板状态默认/序列化测试 |
| `crates/ui-egui/src/dock.rs` | `Group::Brushes` 两标签、`scrolls_itself 0..=1`、Brushes 高度指标、`D_ORDER`、`restore` 调迁移、`snapshot` 保留迁移标记、注释 |
| `crates/ui-egui/src/panels/panel_docking.rs` | `PANELS` 注册 `brushFavorites`；`dock_body` 分发；`D` 的 `dock_heights`；`migrate_d_template`（布局树重排/插标签/提高度/幂等/校验） |
| `crates/ui-egui/src/panels/dock.rs` | Brushes 双标签 body 分发 |
| `crates/ui-egui/src/menus/invoke.rs` | `apply_workspace` D 分支写 `D_ORDER`，注释 |
| `crates/ui-egui/src/menus/workspace_ui.rs` | `D_FIXED_PANELS` 加 `brushFavorites`；模板 D 文档注释；更新 D 顺序测试 |
| `crates/ui-egui/src/tools/brush_picker.rs` | 仅适配 `preset_list` 新参数（`FavoriteMenu::Hide`） |
| `crates/ui-egui/src/i18n/*.tsv`（34 个） | 新词条：`Frequently Used`=常用、`Add to Frequently Used`=加入常用预设、`Remove from Frequently Used`=移除常用、空态两句；其余语言给出对应翻译/回退英文 |
| `crates/ui-egui/src/panels/brushes_tab/tests.rs`、`brushes_tab_tests.rs`、`options_bar/quick_size_tests.rs`、`brush_panel_tests.rs`、`dock/tests.rs`、`panel_docking/tests.rs`、`menus/workspace_ui.rs` 测试 | 见 §8 |

不改：`crates/paint`、`crates/engine` 的预设命令语义（仅可使用现有命令，无需新增命令）、`UPSTREAM.lock` 冻结区、`vendor/craft-ui`。

---

## 7. 分阶段实施顺序（每阶段可独立编译 + 跑定向测试）

### Phase 0：基线与截图量测（不改行为）

- 在 D 工作区（Pro/Studio，290/300 pt 宽，100%/150% 缩放）记录：Brushes 卡片 rect、body rect、快捷尺寸块目标 rect、行高/列距、当前选中色；记录面板高度 260/380/560/800 时的目标数据。
- 用现有 dev/test profile 确认基线测试绿（记录 `brushes_tab` / `dock` / `workspace_ui` / `options_bar` 当前结果）。

### Phase 1：共享快捷尺寸模块 + 选项栏切源 + 面板固定页脚（只做「画笔」标签）

1. 新建 `brush_quick_sizes.rs`：常量 23 值、`quick_sizes_cols` / `quick_sizes_height`、`quick_size_button`、`apply_quick_size`、`is_quick_size_selected`。
2. `options_bar.rs` 改调共享模块；更新 `quick_size_tests.rs`（标签数 19→23、新增值、高亮、block 模式灰显、指针释放提交不变）；在 1280/1440 窗口宽度核对水平滚动无回归。
3. `brushes_tab::show` 改为 `brushes_panel_frame` + 底部固定网格；按 §5.2 公式布局；`scrolls_itself` 仍只 0；更新 `brushes_tab/tests.rs` 两个直接调 `show` 的用例；新增高度不变性与列数测试（§8.1）。
4. `Group::Brushes` 指标调整 + DockHeights 复核，更新受影响 dock 高度测试。

### Phase 2：常用功能（数据模型 → 右键 → 常用标签 → 迁移）

1. `BrushesPanelState.favorites` + `restore`/`persist` 新 schema + prune；更新持久化测试。
2. `Action::ToggleFavorite`、`preset_interactions` 菜单切换（画笔/网格/卡片三视图）；改名/删除/删分组同步 favorites；picker 传 Hide。
3. `Group::Brushes` 加第二标签并注册 `brushFavorites`、`D_FIXED_PANELS`、`dock_body` 分发、`show_favorites` 列表 + 空态 + 搜索 + 点击选择；`scrolls_itself 0..=1`。
4. `panel_docking::migrate_d_template`（插标签部分先做；重排部分与 Phase 3 一起启用）+ 迁移测试。

### Phase 3：D 模板顺序对调 + 布局迁移

1. `D_ORDER` + `apply_workspace` D 分支；更新 `dock/tests.rs`、`workspace_ui.rs` 两处 D 顺序断言与注释。
2. 迁移函数补全：右列三组重排、高度补足、`dOrderVersion=2` 写入/保留、幂等与非法布局放弃。
3. 更新 `dock/tests.rs` 中 Brushes 标签/滚动/高度相关用例，`panel_docking/tests.rs` 新增已保存旧 D 布局夹具迁移测试。

### Phase 4：i18n、全量定向回归、截图核对、出包

1. 34 个 TSV 补词条（zh-hans / zh-hant 人工校对；其余语言按现有风格翻译，缺项按 `i18n` 测试规则处理）；跑 i18n 测试。
2. 跑全部相关 UI lib 测试（§8.3），处理零散期望。
3. 构建新 exe（`RUST_MIN_STACK=67108864`，`-j 6`，静态 CRT / 默认 heif 按仓库 AGENTS 出便携包），启动后按 Phase 0 记录逐项截图核对：图 1 菜单、图 2 标签+快捷尺寸、图 3 拉伸前后蓝框区高度一致、图 4 D 顺序；同时验证「用户现有 `preferences.json`（含旧 `docking`）直接启动」能迁移到新顺序。
4. 交付 exe/便携包（用户要求时）；`git status` 干净后按约定提交到 `custom-merged`。

---

## 8. 测试计划

### 8.1 新增测试

**快捷尺寸（`options_bar/quick_size_tests.rs` + 新的 `brushes_panel` 测试）**

- 23 个按钮全部出现且顺序 = 常量；点击 `65` / `100` / `2000` 后 `tools.brush.size` 变为对应值；当前 100 时 `100` 高亮、其余不高亮；block 模式下全部禁用且不改尺寸。
- 共享性：选项栏与面板调用同一 `is_quick_size_selected` / `apply_quick_size`（断言同一状态下两处高亮一致）。

**固定高度（kittest，Brushes 面板以独立 `show` 或整窗 D 布局两种方式）**

- 同一宽度（332/274），面板高度取 260 / 380 / 560 / 800：快捷尺寸块外框 `height` 完全相同（±0.5）、`bottom` 贴卡片 body 底（±0.5）、行数 3、每行按钮 rect 一致；列表视口 `height` 增量 = 面板高度增量；预设列表滚动条只出现在列表矩形内。
- 宽度 274 → 234：列数 8→7、行数 3→4、块高按公式变化，按钮不越界、不重叠。
- 最小高度 260 下：页脚完整可见（最后一行按钮 bottom ≤ body bottom - 4）、列表仍可滚动。
- 两个标签（画笔/常用）页脚 rect 相同。

**右键与常用**

- kittest 模拟右键画笔行（列表/网格各一次）：菜单含「加入常用预设」；点击后 `prefs.brush_panel["favorites"]` 追加名称；再右键同一行显示「移除常用」，点击移除；重复加入不重复。
- 常用标签：显示已加入预设、顺序 = 加入顺序；点击行切换 `current_preset`；已删除/改名的预设失联后不显示且被 prune；改名后常用项改名且留在原位；删除后常用项消失。
- 持久化：`persist` 写 `{"group": ..., "favorites": [...]}`；`restore` 读回；旧 prefs `{"group": "Dry Media"}` 启动后 favorites 为空且不丢 group；分组翻页不抹掉 favorites（`remembered_group` 修复的回归用例）。
- 空态与搜索：无常用显示提示；常用标签搜「round」只留匹配收藏。
- 常用列表不产生拖拽落点（模拟拖拽不改动 `presets` 的分组/顺序）。

**D 顺序与迁移**

- 全新 D：`apply_workspace` 后 `dock.order()` 过滤可见 = `[Color, Brushes, Layers]`；实际 kittest 布局 `rect_of(Color).bottom() <= rect_of(Brushes).top()`、`rect_of(Brushes).bottom() <= rect_of(Layers).top()`；Brushes 标签条含 `Brushes` 与 `Frequently Used` 两个 tab；Layers 高度 ≥ compact 且吃窗口增高（720 vs 900 增高差集中在 Layers）。
- 已保存旧 D 布局（构造 `docking` JSON：`[color, swatches] → [layers, channels, paths] → [brushes]`，高度 240.8/289.06/294.94，无 `brushFavorites`，`dOrderVersion` 缺失）：`restore` 后顺序变 Color→Brushes→Layers，Brushes 组 `panels = ["brushes", "brushFavorites"]`、高度 ≥ 380，Layers 仍带原高度并成为填充者；再次 `restore` 无变化（幂等）；`dOrderVersion == 2`。
- 非法/缺组布局：不重排、不插入、不报错（安全回退）。
- 其他模板（Essentials）顺序与单标签状态不变。

### 8.2 既有测试改动表

| 测试 | 改法 |
|---|---|
| `dock/tests.rs::brushes_is_the_only_tab_of_its_strip` | 改名（如 `brushes_strip_has_brushes_and_favorites_tabs`），断言 `&["Brushes", "Frequently Used"]`、两个标签对应 body 都能画（tab 0/1） |
| `dock.rs::scrolls_itself` 测试 | 断言 `(Brushes, 0)` 与 `(Brushes, 1)` 都为 true |
| `dock/tests.rs::the_default_template_d_shows_color_layers_and_brushes` | 断言改 `[Color, Brushes, Layers]` |
| `workspace_ui.rs::the_default_template_d_orders_the_right_dock` | 同上，更新函数注释与 `workspace_ui.rs` 文档注释 |
| `brushes_tab/tests.rs::the_brushes_tab_draws_one_preview_size` / `the_preset_list_keeps_its_scrollbar_on_screen` | 显式 `show` 入参或从整窗入口；滚动条断言范围扣掉快捷尺寸块（或用新的列表 rect） |
| `brushes_tab/tests.rs` 持久化用例（L575-589） | 期望 JSON 加 `"favorites": []` |
| `options_bar/quick_size_tests.rs` | 常量 import；标签数 23；新值 65/80/120/1000/1500/2000；可选 `70` 不再存在 |
| `brush_panel_tests.rs` | `BrushesPanelState` 新字段默认 `[]`、序列化往返 |
| `panel_docking/tests.rs` | 新增迁移夹具；若 PANELS 数量/标签相关断言有计数则 +1 |
| `i18n/tests.rs` | 补 34 个 TSV 后应自然通过 |

### 8.3 运行命令（dev/test profile）

```powershell
$env:RUST_MIN_STACK = '67108864'
cargo test -p photocraft-ui-egui --lib --no-run -j 6
cargo test -p photocraft-ui-egui --lib brushes_tab -j 6
cargo test -p photocraft-ui-egui --lib options_bar -j 6
cargo test -p photocraft-ui-egui --lib dock::tests -j 6
cargo test -p photocraft-ui-egui --lib workspace_ui -j 6
cargo test -p photocraft-ui-egui --lib panel_docking -j 6
cargo test -p photocraft-ui-egui --lib i18n -j 6
```

仅出包才跑 `cargo build --release --locked -p photocraft -j 6`（15 分钟级）；不跑 release 测试；不碰 `docs/custom/AGENTS.md` 列出的已知红测试。

---

## 9. 风险与注意事项

1. **已保存布局迁移是最大风险点**：不能只改代码默认顺序；必须迁移 `panelLayout.docking`（`layout` 与 `saved` 两份），并保留节点高度、`active`、`hidden`、`floating`/`native`。迁移函数保持纯函数 + 校验失败整份放弃 + `dOrderVersion` 幂等标记，避免反复覆盖用户在 D 里的手动拖动。
2. **`scrolls_itself` 与滚动条**：Brushes body 若让外层 ScrollArea 接管，快捷尺寸页脚会滚走；两个标签索引都必须 `true`。列表滚动条保持在列表视口内（`the_preset_list_keeps_its_scrollbar_on_screen` 的断言范围会变，但不放松「条在右缘且可滚」）。
3. **egui 可用高度取整抖动**：`list_h = (avail_h - footer_h - 1).max(0)` 可能出现 ±0.5 px 抖动，测试容差取 ±0.5；底部分隔线与网格之间留固定 gap，避免列表滚动条与页脚重叠。
4. **22/23 个尺寸的宽度**：290 pt 宽 8 列每格约 30.75 pt（`2000` 四位数字 + 4 pt 内边距刚好）；若 1.5×/2× 缩放下字体度量更宽，优先减小横向 gap 或字号到 11.5，不改列数规则（图 2 是 8 列）。选项栏 23 个按钮更宽，只能靠已有水平滚动兜底，需在 1280 宽核对总宽。
5. **常用按名称的边界**：预设名大小写不敏感唯一；改名/删除/导入覆盖/重置预设库都要 prune；`brush.presets.update` 会换 id 但名称不变，按名称存天然不受影响。
6. **`remembered_group` 的旧写法**：原 `persist` 把整个 `brush_panel` 替换成只有 `group` 的 JSON；改成合并视图后务必确认分组翻页、收藏增删、搜索/视图切换都不会互相覆盖；`persist` 比较后再写，避免每帧写盘。
7. **D 卡片固定行为**：`brushFavorites` 必须进 `D_FIXED_PANELS`，否则在 D 里可以关掉「常用」标签，用户会以为功能丢了；`window.panel.brushes` 命令仍控制整组显示，无需新菜单命令。
8. **其他模板**：`Group::ALL` 不动；Brushes 的 min/default 指标是全局的，但默认只有 D 打开 Brushes（其他模板 `p.brushes = false`），手动在 Essentials 打开时更高一些的默认高度可接受；重点回归 `dock/tests.rs` 的 `default_layout_shows_ten_layer_rows_at_900pt` 等长度/填充测试。
9. **i18n 34 个 TSV**：新英文键不要复用已存在的 `Add to Favorites`（其中文是「添加到收藏」）；`complete` 语言完整性测试会列出缺失语言，按提示补齐；34 个文件行序保持一致，别打乱已有行。
10. **`brush_picker` 共享 `preset_list`**：签名改动的调用方只有 picker 与 Brushes 两个，picker 传 `FavoriteMenu::Hide` 保持原菜单，避免顺手改变工具下拉的行为。

---

## 10. 验收清单

- [ ] 画笔（列表/网格/卡片）右键出现「加入常用预设」，已加入的显示「移除常用」，点击立即生效并持久化
- [ ] 常用面板预设右键支持加入/移除常用（并保留重命名、删除），改名/删除后常用列表同步
- [ ] Brushes 卡片顶部为「画笔 \| 常用」两个 dock 标签，切换正常，选中标签重启后保持
- [ ] 两个标签底部都有快捷尺寸网格：23 个值、默认 8 列 3 行（8/8/7），当前尺寸高亮，点击改当前工具笔刷尺寸，橡皮遮挡时禁用
- [ ] 快捷尺寸区固定高度：只随面板宽度变化列数/行数，不随面板高度变化；拉伸面板只有上方列表视口变化；最小高度 260 下页脚不被裁
- [ ] D 模板右侧自上而下：颜色/色板 → 画笔/常用 → 图层/通道/路径；新会话、重选 D、已有旧 D 保存布局重启后都成立；其他模板不变
- [ ] D 模板下画笔卡片不可被关标签（固定面板），Layers 在底部吃剩余高度，Brushes 默认/最小高度能同时容纳搜索行、≥2–3 行列表和快捷尺寸页脚
- [ ] 新增/修改的定向测试全绿；34 个 i18n TSV 一致；无已知红测试回归
- [ ] 实际启动 exe 在 D 工作区截图核对图 1–4；用户现有 `preferences.json` 启动后顺序与标签迁移正确