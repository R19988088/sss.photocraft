# 属性 / 调整面板宽度对齐与滚动条外置计划

- 日期：2026-12-25（第三轮布局修正）
- 状态：**仅分析与方案，未改代码**
- 参考截图：`QQ_1798170391376.png`（D 工作区：右侧蓝框为 dock，红框为浮出的「属性」卡）
- 上游背景：前两轮已完成数值框 `value_field` 规范、去独立滑条、对称 26 pt 内轨、Curves 间距与 Input/Output 锚定；本轮要解决的是**所有属性/调整面板的外宽、内部轨道和滚动条机制**。

## 1. 截图与用户诉求拆解

截图中可以量出三件事：

1. **宽度不一致**：右侧 dock 蓝框约 505 px，浮出的「属性」卡红框约 563 px，比例约 1.115。代码里 D 工作区的属性浮卡默认宽 320 pt，而右侧 dock 默认宽 Pro 290 pt / Studio 300 pt（320 / 290 ≈ 1.103），与截图吻合。
2. **滚动条在内部并导致内容缩放**：内容满一屏后出现滚动条，卡片内所有字段右侧同时向左缩进；内容变短滚动条消失后又弹回。
3. **内部对齐不统一**：截图是文档属性（Document Properties），W/H 与 X/Y 两列只占面板左半部分，右侧留下大块空白；Mode/Depth/Fill 下拉各有固定宽度（150/124/96 pt），没有贴到内部轨道右缘；滚动条也没有稳定地落在内容区之外。

用户最新口径：

- 所有属性和调整面板宽度都要**收窄到与右侧面板一致**；
- 内部使用**左右对称、宽度恒定的内容轨道**；
- 滚动条固定放在内容右侧的**外部留白槽**，不覆盖内容、不占用字段宽度，滚动条出现/消失时内容**不能缩放或位移**。

## 2. 根因定位（代码 + egui 机制）

### 2.1 宽度不对齐：D 工作区浮卡没有走 `panel_dock_width`

- `crates/ui-egui/src/panels/floats.rs`
  - `show()` 里 `panel_float` 初始位置为 `[center - 160, center - 230, 320, 460]`（L78-83）。
  - `panel_card()` 直接读取 `place[2]` 作为卡片宽度（L194-196），没有和右侧停靠列同步。
- `crates/ui-egui/src/panels/panel_docking.rs`
  - `panel_dock_width(app)`（L182-207）已经封装了「右侧拥有 Properties/Layers 的列宽，折叠时回退默认宽」。
  - 目前只有旧版 Studio 浮卡 `properties.rs:21-25` 和对话框 `dialogs.rs:596` 使用它；D 工作区的 `panel_card` 没用。
- 结论：截图里的浮卡是 D 工作区 `floats::panel_card`，上一轮改的 `properties_window` 在 D 工作区会于 `properties.rs:9` 直接 return，**根本没生效**。这是本轮最关键的遗漏。

### 2.2 滚动条导致内部宽度缩放：egui `ScrollArea` 默认样式会按需分配宽度

- 所有非自滚动面板都在 `panel_docking.rs::body()` 里被包进：
  `egui::ScrollArea::vertical().id_salt(...).auto_shrink([false, false])`（L1469-1472）。
- 全局滚动样式来自 `theme.rs:1100-1121`：`ScrollStyle::thin()`，
  `floating = true` 且 `floating_allocated_width = 6.0`。
- 在 egui 0.37 的 `scroll_area.rs:864-880`：
  - `show_bars` 由内容是否溢出决定；
  - `current_bar_use = show_bars * allocated_width()`（floating 分支）；
  - `inner_size = outer_size - current_bar_use`。
- 因此滚动条出现时 `inner_size` 立即少 6 pt，消失时多 6 pt；`with_row_indent()`、Curves 图块、Levels 三列、下拉/色条全部用 `ui.available_width()` 重新计算，整块内容随滚动条出现/消失而缩放。
- 滚动条绘制在 ScrollArea 视口的右边缘（body 内边距 8 pt 以内），视觉上仍在卡片内部，而不是内容轨道的右侧外部。

### 2.3 内部轨道只覆盖了「调整编辑器」，其他属性正文没有接入

- `widgets/value_row.rs:20,29-51` 定义了 `PROPERTIES_ROW_INDENT = 26.0` 和 `with_row_indent`；它被 `adjust_editors.rs:165` 包在调整编辑器外层，所以调整图层的数值行/下拉/Curves/Levels 是左右对称内轨。
- 但 `properties_body_inner()` 对非调整图层没有套这个轨道：
  - **文档属性** `panels/doc_props_ui.rs`：
    - `committed_field` 固定 74 宽（L104）、`dim_field` 固定 74 宽（L120）；
    - Mode / Depth 下拉固定 150（L193、L204），Fill 下拉固定 124（L217），Units 下拉固定 96（L241）；
    - W/H/X/Y 用 18/22 标签 + 74 字段 + 22 链接按钮，左对齐摆完就结束，右侧仍有大块空白；
    - 标题图标从 body 最左开始，没和 layer header 的 `left + 26` 对齐。
  - **图层属性** `panels/layer_props_ui.rs`：
    - Transform 用 `ui.available_width()` 算两列宽（L211），是在 body 左缘而不是 26 pt 内轨上；Align 行固定 24 pt 按钮横排。
  - **蒙版 / 矢量蒙版 / 框架 / 画板 / 渐变 / 文字 / 形状**（`mask_props_ui.rs`、`frame_tool.rs`、`canvas/artboard_ui.rs`、`gradient_ui.rs`、`vector_ui.rs`、`type_tool.rs` / `type_panels_ui.rs`）：都在同一个 Properties 宿主内，但各自有固定宽或裸 `horizontal`，没有统一到内轨。
- 旧版 Studio 浮卡 `properties.rs::properties_window`（L37-96）外框宽已跟 dock，但内部**完全没有 ScrollArea**、高度也没有按画布边界限制；内容超过窗口会直接溢出/被裁掉。
- 结论：只改 `with_row_indent` 不够；需要先统一宿主壳层的「外宽 + 固定滚动槽 + 内轨」，再把所有 Properties 正文（不只是调整图层）接到同一条内轨上。

### 2.4 D 工作区浮卡的头与关闭行为还有遗留问题

- `floats.rs::panel_card` 顶部固定画一块 tab strip（Pro 28 pt / Studio 40 pt）+ 名称 + 右侧短横握把（L209-239），没有 ×（`panel_float_tests.rs:13` 也把「无 ×」写成了 history 卡的规格）。
- 选中调整图层时，卡片外层 strip 显示「属性」，body 内又调用 `props_layout::adjustment_header` 画一行「图标 + 图层名 + ×」——出现两层标题。
- 而且 `properties_body` 收到 × 点击后走 `panel_docking::hide_panel(app, "properties")` + `app.ui.panels.properties = false`（L169-183）；D 工作区实际显示的是 `app.ui.panels.panel_float`，这条路径不会把 `panel_float` 清掉。需要把「关闭」按宿主分别路由。
- 本轮可以先保持 history / navigator 等其他 rail 卡的「无 ×」设计不变，只对 Properties / Adjustments 卡做统一标题与关闭。

### 2.5 对话框/滤镜面板同样受默认滚动样式影响

- `dialogs.rs::panel_dialog_inner`（L575-600）已经把调整/滤镜/调色对话框外宽对齐到 `panel_dock_width`；调整对话框（含 Curves）本身不滚动，宽度基本正确。
- 但滤镜类对话框在 `dialogs.rs:421-437` 里使用默认 `ScrollArea::vertical().max_height(room)`，同样会因 `show_bars * 6 pt` 让 `value_row` / `field_row` 在内容溢出时变窄。
- 调色相关对话框里的独立滚动列表（如 `color_picker_ui.rs:469`）如果也属于面板内容，需要单独确认是否沿用同一规则。

## 3. 目标几何规范（执行依据）

### 3.1 外宽：唯一来源 `panel_dock_width(app)`

| 宿主 | 目标外宽 |
|---|---|
| 右侧 dock 中的 Properties / Adjustments | 列宽本身（天然等于 `panel_dock_width`） |
| D 工作区 rail 浮卡 `panel_float = "properties" / "adjustments"` | 每帧与 `panel_dock_width(app)` 同步；右边缘不越过浮卡区域 bounds；不再保存 320 作为实际宽度 |
| 旧版 Studio 浮卡 `properties_window` | `panel_dock_width(app)`（已实现，保留） |
| 原生 `window.panel.float` 浮出的 Properties / Adjustments | 默认/渲染宽度跟 `panel_dock_width(app)`，同步修改 `FLOAT_SIZE`/测试中的固定 330、320 等期望 |
| Adjustment / Filter / Color Lookup / Color Range / Color Picker 等面板式对话框 | 外框宽 = `panel_dock_width(app)`（已基本实现，补验证并统一内部 padding 常量） |

原则：窗口过窄时统一按可用宽度 clamp；宽度只跟 dock 列宽一条来源走，不再出现 320 / 300 / 330 三套数字。

### 3.2 Properties 内部轨道

以面板 body 内容矩形（已经去掉 Frame / `body_margin`）为基准：

- `RAIL_INSET = PROPERTIES_ROW_INDENT = 26 pt`（左右各一）。
- `rail_left = body.left + 26`；`rail_right = body.right - 26`；`rail_w = body.width - 52`。
- 顶栏例外：标题行横跨整个 body；图标热区中心在 `body.left + 10`，文字左缘在 `body.left + 26`（与轨道左缘对齐）；右侧 × / 面板按钮贴 body 右缘，不贴轨道右缘。
- **所有正文控件**进入内轨：
  - 调整图层的数值行、下拉、色条、Curves 图块、Levels 三列字段、Hue/Saturation 光谱与范围条、Gradient Map 停止点行、Reset 按钮，右缘= `rail_right`，左缘= `rail_left`；
  - 文档属性 / 图层属性 / 蒙版 / 框架 / 画板 / 渐变 / 文字 / 形状里的字段、下拉、色条、按钮组同样收进 `rail_left..rail_right`，不再从 body 左缘直接起排；
  - 两列/三列控件用 `field_width(rail_w, cols, label_w)` 等分剩余宽度，不再固定 74 / 150 / 124 / 96 并留右侧死区；
  - 分区标题、分隔线可以保留整宽视觉，但其上的文字/图标与控件行必须落在内轨内；不允许出现「标题在 body 左缘、字段在 26 pt 内轨」的错层。
- 所有自定义编辑器（Curves 方图、Levels、Hue/Saturation、Gradient Map 等）一律从宿主拿**固定轨道宽**，不能在内部再读取会变化的滚动区宽度。

### 3.3 滚动条：固定右侧外置槽

目标行为：

- 面板 body 右侧始终保留 `26 pt` 对称留白；滚动条槽放在这 26 pt 的**最右端**（属于外置留白，不属于内容轨道）。
- 内容宽度 `body.width - 52` 与内容高度、是否出现滚动条**完全无关**；滚动条出现/消失只影响滚动条自身可见性，不得改变任何控件 rect。
- 滚动条最大宽度（hover 态）不超过留白槽，不覆盖 `rail_right` 以内的任何像素。

实现机制（推荐）：

1. 在 `widgets` 新增统一的 `panel_scroll`（或同类 helper），只给 Properties / Adjustments 宿主与滤镜对话框使用，不替换图层/画笔/历史等无关面板的滚动条。
2. Helper 内部把局部 `ui.style_mut().spacing.scroll` 设为：
   - `floating: true`
   - `floating_allocated_width: 0.0`（关键：egui 的 `current_bar_use` 恒为 0，`inner_size == outer_size`，滚动条显隐不再改变内容宽度）
   - `floating_width: 4.0`，`bar_width: 8.0`（保留主题的 hover 展开手感与 `theme::scroll_handle` 颜色/透明度；可按实际截图微调）
   - `bar_inner_margin / bar_outer_margin = 0.0`（或 1~2 pt，只要总宽 ≤ 留白槽）
   - 保留现有 `fade.strength = 0.0`，不染色/不遮色板。
3. ScrollArea 视口取整个 `body` 宽度（不预先扣滚动条宽），使用 `ScrollArea::vertical()`、`auto_shrink([false, false])`、`scroll_bar_visibility(VisibleWhenNeeded)`；内容在视口内通过 `rail` helper 设在 `body.left+26 .. body.right-26` 的固定矩形里绘制。
4. 浮动滚动条绘制在视口右缘（`body.right` 附近，实际位于卡片边框内侧的 body margin 内，距右边框 8 pt），最大 8 pt 宽，距离 `rail_right` 至少 18 pt，永不与内容相交；内容不足一屏时滚动条不显示但 26 pt 留白仍在，布局不变。
5. 交互不变：滚轮在内容区滚动、悬停/拖动滚动条可滚动、点击轨道翻页；滚动条的可点击区域覆盖右侧槽的整高，不抢内容点击。

对话框统一规则：

- 没有 26 pt 标题内轨的对话框（滤镜滚动体等）使用 `DIALOG_SCROLL_INSET = 12 pt`：内容左右各缩进 12 pt，滚动条在右侧 12 pt 槽内；同样设置 `floating_allocated_width = 0`，保证滤镜参数区在滚动条显隐时宽度不变。
- 不滚动的调整/Curves 对话框：外框宽 = dock 宽，正文左右各 12 pt 或沿用现有 popup 对称 margin，保证字段右缘贴内容右缘且不被任何滚动条遮挡。

### 3.4 标题 / 关闭 / 拖拽（D 工作区 Properties 卡）

| 状态 | 卡片头部 |
|---|---|
| 选中调整图层、Properties 卡 | 不再画外层「属性」strip；body 内的单行 `adjustment_header`（图标 + 层名 + ×）就是唯一标题；整行作为卡片拖拽热区（× 除外） |
| 选中非调整图层/文档、Properties 卡 | 保留一行「属性」标题；右侧短横握把可保留也可换成 ×；只允许一个标题文字，不能重复 |
| Adjustments 网格卡 | 一行「调整」标题 + 关闭 × |
| 点击 × | 由宿主分发：D rail 卡 → 关闭 `panel_float`（`set_panel_card(app, panel, false)`）；停靠面板 → 现有 `hide_panel` + `hide_panel_layout`；旧版 Studio 浮卡 → `app.ui.panels.properties = false`。只关面板，不动图层/选区/历史 |
| history 等其他 rail 卡 | 本轮不改，仍维持既有「无 ×、由 rail 图标开关」的规格与测试 |

## 4. 所有属性 / 调整面板审计表

| 面板 / 宿主 | 代码位置 | 现状问题 | 本轮目标动作 |
|---|---|---|---|
| D rail Properties 卡（文档/图层/调整层属性） | `panels/floats.rs::panel_card` | 宽 320 固定；stock ScrollArea 吃掉 6 pt；调整层双层标题；× 关不掉 `panel_float`；非调整正文无内轨 | 外宽跟 dock；`panel_scroll` 固定槽；正文接内轨；调整层单标题 + 正确的 × 关闭路由 |
| D rail Adjustments 卡 | 同上，`panel_float = "adjustments"` | 宽 320；网格外部滚动同 stock | 外宽跟 dock；网格也走统一外框与滚动槽 |
| 停靠 Properties / Adjustments | `panels/panel_docking.rs::body`、`PanelContent::body` | ScrollArea 默认样式让内宽随显隐变化；非调整正文不齐 | 仅对 Properties / Adjustments 走 `panel_scroll`；正文统一内轨；外宽天然等于列宽 |
| 旧版 Studio 浮卡 Properties | `panels/properties.rs::properties_window` | 宽已有，但无滚动；长内容溢出 | 接入 `panel_scroll` 并限制在 canvas 可用高度内；保留单标题判断 |
| 原生 `window.panel.float` 属性/调整组 | `panels/panel_docking.rs` FLOAT_SIZE / 浮动绘制 | 默认宽 300、测试/记忆里常见 320/330，与 dock 不一致 | Properties / Adjustments 组宽度同步 dock 宽；更新相关测试 |
| Image › Adjustments 对话框（含 Curves） | `dialogs.rs::panel_dialog_inner`、`adjust_dialog.rs` | 外框已跟 dock；无滚动但内部 inset 与面板不一致 | 外宽保持 dock；内部统一 12 pt 对称 inset；Curves 图块=内容轨宽 |
| 滤镜 / Filter Gallery 对话框参数滚动区 | `dialogs.rs::filter_body`（L421-437） | stock ScrollArea，滚动条出现时参数区宽度跳变 | 换 `panel_scroll` 对话框模式（12 pt 槽，allocated=0） |
| Color Lookup / 调色对话框（含滚动列表） | `dialogs.rs`、`panels/adjust_ui.rs`、`color_picker_ui.rs` | 外宽规则已有；独立滚动列表仍 stock | 外宽复核；属于滚动参数列表的改用同一固定槽 helper |
| 调整图层编辑器（20 类） | `dialogs/adjust_editors/*.rs`、`panels/adjust_ui.rs` | 已走 26 pt 内轨，但宽度来源仍受宿主滚动条影响 | 宿主稳定后复核每类：basic / curves / levels / hue_saturation / gradient_map / selective_color / halftone / cmyk_screen / line_art / chromatic_aberration / details / color_lookup；确保全部贴 rail 左右缘 |
| 文档属性（截图对象） | `panels/doc_props_ui.rs` | 固定 74/150/124/96；W/H/X/Y 两列不填满内轨；大块右侧空白 | **Phase 3 首要**：标题对齐 name_x=26；W/H/X/Y 两列均分 rail；Mode/Depth/Fill/Units 下拉撑满 rail；Rulers/Guides 行均匀排布 |
| 图层属性（Pro 非调整层） | `panels/layer_props_ui.rs` | Transform 从 body 左缘算列宽；Align 固定按钮排布 | 正文入 26 pt 内轨；Transform 两列用 rail 均分；Align 图标组在轨内均布 |
| 蒙版 / 矢量蒙版属性 | `panels/mask_props_ui.rs` | 独立 horizontal/输入行，未统一内轨 | 收进内轨；字段/下拉/滑条宽度随 rail；保留蒙版缩略图/羽化等自身交互 |
| 框架 / 画板属性 | `tools/frame_tool.rs`、`canvas/artboard_ui.rs` | 各自布局，未统一内轨 | 收进内轨；数值框/下拉贴 rail 右缘 |
| 渐变 / 形状 / 文字属性 | `tools/gradient_ui.rs`、`tools/vector_ui.rs`、`tools/type_tool.rs` / `panels/type_panels_ui.rs` | 控件宽度来源不统一 | 收进内轨；渐变条/形状色块保留自身预览，输入与下拉贴轨；文字段落/样式列表宽随 rail |
| 图层 Opacity / Fill（Studio `properties.rs::layer_controls`） | `panels/properties.rs` | 该控件不是调整参数行，仍用 slider_row；未套内轨 | 保留 slider 交互，但行宽/标签与内轨对齐，不改变控件语义 |

不在本轮范围：Layers / Channels / Paths / Brushes / History / Navigator 等其他 dock 面板的滚动条（除非它们直接嵌在 Properties 正文里）；不重新讨论是否保留滑条，不改 `value_field` 的点击/双击/拖拽/滚轮/百分比规范。

## 5. 分阶段实施顺序

### Phase 0：基线冻结（不改行为）

- 在 D 工作区（Pro 主题）分别截取：文档属性（当前截图对象）、Curves 调整层、Line Levels、Hue/Saturation、Line Art、长列表滤镜（会出现滚动条）的浮卡与停靠面板；记录卡片 rect、dock 列 rect、body rect、首个/末个字段 rect、滚动条 rect。
- 在 220 / 250 / 290 / 320 / 400 pt 宽与 1.0 / 1.5 / 2.0 缩放下记录同样数据，作为改动前后对照。

### Phase 1：统一几何原语（只加 helper + 测试，不切调用点）

1. 宽度来源：整理 `panel_docking::panel_dock_width`（去掉冗余分支，明确 iconic/empty 回退规则），新增供卡片/对话框复用的 `panel_outer_width(app, ctx)`（含窗口 clamp）。
2. 新增 `widgets/panel_scroll.rs`（名称以实现时为准）：
   - `panel_scroll_style(ui)`：复制主题 scroll 颜色/透明度，设置 `floating = true`、`floating_allocated_width = 0.0`、`floating_width = 4.0`、`bar_width = 8.0`；
   - `panel_scroll(ui, id_salt, |ui| ...)`：填充可用高度、`auto_shrink([false,false])`、`VisibleWhenNeeded`、`fade.strength = 0`；
   - `properties_rail(ui, |ui| ...)` / `rail_rect(ui)`：`RAIL_INSET = 26`，返回固定 `rail_w`，不依赖 `ScrollArea` 显隐；
   - `dialog_rail(ui, |ui| ...)`：`DIALOG_SCROLL_INSET = 12`。
3. 调整 `widgets/value_row.rs::with_row_indent`：从固定 rail helper 取宽，不再在嵌套 `horizontal` 里反复 `ui.available_width()`；`PROPERTIES_ROW_INDENT` 仍是 26，`field_row`/`value_row` 继续用既有 `value_field_in` 实现。
4. 补 widgets 级测试：滚动条显隐时 rail_w / 字段宽 / 右缘不变；滚动条 rect 与 rail 不相交；hover 展开仍不越槽。

### Phase 2：统一宿主壳层

1. `panels/floats.rs::panel_card`：
   - 对 `panel == "properties" || panel == "adjustments"`，每帧把 `place[2]` 同步为 `panel_dock_width(app)`（clamp 到 bounds 与最小 220），保留纵向高度和拖拽位置；
   - 头部按 §3.4 处理：调整层时隐藏外层 strip，让 `adjustment_header` 兼作卡片标题与拖拽条；非调整层保留单行标题；× 按宿主路由（D 卡关闭 `panel_float`）；
   - `panel_card` 不再直接决定滚动样式，交给 `draw_panel` → 新的 `panel_scroll` 路径。
2. `panels/panel_docking.rs`：
   - `body()` 中对 Properties / Adjustments 组使用 `panel_scroll`；其他面板保持现有 ScrollArea，避免误伤 Layers/History 等；
   - `PanelContent::body` 的 body margin 与 rail 计算保持统一（Pro 8，Studio 8/6/10），保证嵌套不重复加空。
3. `panels/properties.rs::properties_window`：
   - 接入 `panel_scroll`，卡片高度限制在 `canvas` 可用高度；保留已实现的 `single_header` 逻辑与 × 关闭。
4. 原生浮窗与 `window.panel.float`：Properties / Adjustments 初始与同步宽度跟 dock，修相关测试期望。
5. `properties_body_inner`：
   - 把非调整分支的正文（doc/layer/mask/frame/artboard/gradient/vector/text/shape）全部放进统一 `properties_rail`；
   - 标题行保持整宽、name_x=26；分区标题对齐轨道左缘；保留 `props_layout::section` / hairline 的全宽或轨内选择以视觉统一为准（建议分隔线轨内起止，避免与字段错层）。

### Phase 3：非调整 Properties 正文对齐（先解截图问题）

1. **`doc_props_ui.rs` 文档属性（最高优先）**：
   - 顶部「Document」标题图标热区/文字与 `name_x = left + 26` 对齐；
   - Canvas 区 W/H、X/Y 改为 2×2 网格：去掉硬编码 74/150/124/96；链接按钮 20~22 pt 保留；两个字段列用 `field_width(rail_w, 2, label_w)` 等宽并贴 rail 右缘；
   - Mode、Depth、Fill、Units 下拉改 `ui.available_width()`（或显式 `rail_w - label_col`），右缘=rail_right；
   - Rulers/Guides 图标与按钮行在 rail 内均匀排列，不越界。
2. **`layer_props_ui.rs` 图层属性**：Transform 两列基于 rail_w 均分；Align/Distribute 行在轨内均布；Quick Actions 与轨宽对齐。
3. `mask_props_ui.rs`、`frame_tool.rs`、`artboard_ui.rs`、`gradient_ui.rs`、`vector_ui.rs`、`type_tool.rs` / `type_panels_ui.rs`：逐面板清除固定宽/裸左对齐，控件贴 rail；保留自身可视化区域（渐变条、缩略图、形状预览）。
4. `properties.rs::layer_controls`：Opacity/Fill 保持既有 slider_row 交互，但包进 rail，确认标签与字段对齐。

### Phase 4：调整编辑器复核（沿用既有 26 pt 内轨）

按 4.1 的列表逐个过一遍，检查在宿主滚动条稳定后：

- `basic.rs`（Brightness/Contrast、Color Balance、Black & White、Photo Filter、Channel Mixer、Threshold）：数值行统一 `value_row`，标签/字段贴 rail。
- `curves.rs`：属性面板通道行、图块、Input/Output 行、Reset 全部以固定 rail 宽绘制；`curve_square = rail_w - CURVE_SIDE_BAR`；图块左右缘=rail；对话框内按 dialog rail 同规则。
- `levels.rs`：输入/输出三联/二联字段总宽=rail_w，字段等分剩余宽度，不因滚动条变化出现小数像素抖动。
- `hue_saturation.rs`：三条数值行 + 光谱条/范围条宽=rail_w；Range 下拉贴 rail 右缘。
- `gradient_map.rs`、`selective_color.rs`、`halftone.rs`、`cmyk_screen.rs`、`line_art.rs`、`chromatic_aberration.rs`、`details.rs`：下拉 / 色条 / 数值行贴 rail 右缘；无独立滑条。
- `panels/adjust_ui.rs` Color Lookup：`field_row` 下拉撑满 rail；单选/Dither 与轨对齐。
- `session.rs` Invert / Unsupported：提示文案在 rail 内换行，不溢出。

### Phase 5：对话框与滤镜滚动区

1. `dialogs.rs::filter_body`：替换为 `panel_scroll` 对话框模式（12 pt 固定槽，allocated=0）；`filter_preview_ui::window` 保持在参数区下方，不被滚动条挤动。
2. `filter_dialog.rs` / `gallery_ui.rs` / `camera_raw_ui` / `liquify_ui.rs` / `wide_angle_ui.rs` 等共用 `value_row` / `field_row`，因宿主固定宽度自动稳定；复核 `color_control_row` 等自定义行在 12 pt 槽内右缘对齐。
3. 调整 / Curves / Color Lookup 对话框：外框宽复核 = dock 宽；内部 12 pt 对称 inset；Curves 方图宽度=内容宽减侧条，不因窗口高度出现滚动条而改变。
4. `color_picker_ui.rs` 的滚动列表（L469）：如列表属于属性/调色编辑内容，使用同一 helper；仅颜色面板自身独立滚动体不动。

### Phase 6：测试、截图验收与出包

- 跑定向 dev/test profile 测试；不要求 release 测试。
- 启动新 release exe 在真实窗口中截取 D 工作区 Pro/Studio 各面板，对照本轮参考图逐项量测。
- 更新文档（本文件 + `ADJUSTMENT-PANEL-STANDARD-PLAN.md` / `CURVES-PANEL-REFINE-PLAN.md` 指针），提交推送并交付新 exe。

## 6. 测试计划

### 6.1 新增几何测试

1. **卡片宽度**（`panel_float_tests.rs` 或新 `panels/properties_width_tests.rs`）：
   - D 工作区 `panel_float = Some((place, "properties"))` 时，卡片外 rect 宽 = `panel_dock_width(app) ± 0.5`，与 dock 列左/右缘差在允许误差内；
   - 拖动右侧 dock 改变列宽（如 290→340→250）后下一帧卡片宽度同步变化；窗口过窄时 clamp 不越界；
   - `adjustments` 卡同样断言；
   - 历史/其他 rail 卡宽度保持原逻辑（不被本次误改）。
2. **滚动条稳定性**：
   - 构造内容不足一屏 vs 超过一屏的同一面板（例如 Line Art 6 行、Halftone 8 行、文档属性展开区），在两种状态采集同一字段 rect / Reset rect / Curves 图块 rect：`left/right/width` 差 < 0.5 px；行中心距仍 28±0.5；
   - 滚动条 rect 左缘 > 内容 rail 右缘 + 8 pt，右缘不超过卡片 body 右缘；hover 展开到最大宽度后仍不相交；
   - 滚动条从隐藏到出现再消失多个 pass 后，字段宽度不抖动（锁定 egui `floating_allocated_width = 0` 行为，防止未来升级回退）；
   - 滚动条可拖拽改变滚动偏移，滚轮在内容区可滚动。
3. **内轨对齐**（扩展 `props_layout/tests.rs`、`widgets/tests.rs`、`adjust_editors/ui_tests.rs`）：
   - 调整编辑器所有 `SpinButton` 右缘 = rail_right，标签左缘 = rail_left；Curves/Levels/Input-Output/Reset 同 rail；
   - 文档属性：W/H/X/Y 两列字段等宽且第二列右缘 = rail_right；Mode/Depth/Fill/Units 下拉右缘 = rail_right；标题文字左缘 = rail_left；
   - 图层 Transform 两列均分 rail；蒙版、框架、画板、渐变、文字/形状各页首行与最后控件不越 rail；
   - 覆盖宽度 220/250/290/320/400 pt 与缩放 1.0/1.5/2.0，Pro/Studio 主题。
4. **D 卡头部**：
   - 调整层时卡片只出现一个可见标题（图层名），无重复「属性」strip；× 点击后 `panel_float == None`；图层/选区/历史未变；
   - 非调整层文档属性仍只有一个「属性」标题 + 允许的 ×；再次从 rail 开启可恢复；
   - `history` 等其他卡既有「无 ×」测试保持通过（只针对 Properties / Adjustments 新增行为）。
5. **对话框**：
   - 滤镜对话框内容短/长（滚动条显隐）两种状态，`value_row` 字段宽度与右缘一致；
   - 调整 / Curves 对话框外宽 = dock 宽；内容右缘贴对话框 rail；无滚动条遮挡。

### 6.2 需要更新/迁移的既有测试

| 测试/文件 | 原因 | 改法 |
|---|---|---|
| `panel_float_tests.rs::the_card_the_rail_floats_a_panel_in_wears_the_docks_strip_and_no_close_button` | 目前用 `history` 验证全局无 ×；若 Properties 卡改为有 ×，需限定行为 | 保留 history 断言；新增 Properties/Adjustments 卡的单标题 + × 测试 |
| `panel_float_tests.rs::a_dragged_card_keeps_its_place_in_the_window` | 断言 `place[2]=320` 可能被同步逻辑改写 | 对 history 仍断言；对 properties 卡断言同步成 dock 宽并 clamp |
| `panels/props_layout/tests.rs` 现有 rail/× 测试 | 目前只覆盖调整层/Studio 浮卡；新增非调整文档属性、D 卡场景 | 保留已有断言；补文档属性/图层属性 rail 测试；确认 × 在 header 外缘、Reset 在 rail 右缘的关系不变 |
| `dock/tests.rs` 中 Properties 卡宽度/标题用例 | 外层 strip 在调整层时隐藏、× 路由改变 | 按新单标题规格改查询目标；保留图层/历史不变断言 |
| `panel_docking/tests.rs` 中 `MoveFloating`/固定 320/330 夹具 | 属性/调整浮窗外宽同步 dock | 更新期望宽度或改用非属性面板作固定宽度夹具 |
| `widgets/tests.rs::value_row_*` | 原断言 `field.w > 74` 且右缘贴齐 | 在固定 rail 下保留同等断言；补滚动条显隐两条 pass 的稳定性断言 |
| `adjust_editors/ui_tests.rs` Curves/Levels/Hue/LineArt 几何 | 宽度来源从 `ui.available_width()` 改为固定 rail，可能导致 0.5~1 px 期望变化 | 以 rail_right 为基准重算容差；不放松「贴右缘/贴左缘」要求 |
| `filter_dialog` 几何测试 | 滤镜滚动区改 12 pt 槽后字段宽度变化 | 按对话框 rail 期望更新；保留 3 条已知 Color Lookup 基线失败不改 |

## 7. 风险与注意事项

1. **变窄后的长标签**：D 卡 320→290 pt 后可用轨道宽约 `290 - 16(Pro body margin) - 52 = 222 pt`；诸如「Gamma Correction」「Brightness/Contrast」在部分语言下会变长，`value_row` 已有 truncate + 最小字段宽 56，需要检查截断是否可接受、hover 是否显示全称。
2. **egui 版本行为依赖**：`floating_allocated_width = 0` 的稳定宽度依赖 fork 的 `ScrollArea` 实现（`scroll_area.rs:864-880`）。通过「滚动条显隐前后控件 rect 一致」的测试锁定；如果未来升级 egui 破坏这个前提，改用自绘滚动条或在 helper 内固定分配槽。
3. **滚动条与内容交互**：ScrollArea 视口覆盖整个 body 宽度时，要确认右侧 26 pt 空白区不会拦截内容外的点击/拖拽，同时滚动条仍可拖动；保留现有焦点/滚轮行为。
4. **D 卡宽度同步与用户手动布局**：`panel_float` 的 `place[2]` 会从 320 被改写为 dock 宽；已有会话保存的 `panelLayout` 不需要迁移，下一帧自动覆盖。若以后允许用户手动调浮卡宽，需要另行决定是否允许偏离 dock 宽（当前按用户要求不允许）。
5. **原生浮窗**：`window.panel.float` 可被命令指定任意宽高，直接强制 dock 宽可能影响 `panel_docking` 既有测试与用户脚本；建议只对 `panel == "properties" || "adjustments"` 同步，其他面板保持可调。
6. **非调整属性页工作量大**：文档属性、图层属性、蒙版、框架、画板、矢量、渐变、文字/形状各自有独立布局，Phase 3 需要逐页验收，不能只改容器不做内容宽适配，否则仍会看到右侧空槽。
7. **不回归既有规范**：`value_field` 的单击/双击/拖拽/滚轮/百分比短线/精度规则不动；上两轮的 `value_row` / `field_row` 调用方不改交互，只把宽度来源接到固定 rail。
8. **只改必要范围**：Layers/Channels/History/Brushes 等非属性面板继续使用现有 ScrollArea 样式，避免一次改动波及整套 dock 视觉。

## 8. 涉及文件清单

- 宿主壳层：
  - `crates/ui-egui/src/panels/floats.rs`（D rail 卡宽度/头部/滚动）
  - `crates/ui-egui/src/panels/panel_docking.rs`（`panel_dock_width`、`body()` ScrollArea、浮动尺寸）
  - `crates/ui-egui/src/panels/properties.rs`（Studio 浮卡滚动、非调整正文入口、关闭路由）
  - `crates/ui-egui/src/panels/props_layout.rs`（header/section 与 rail 对齐）
- 统一控件/滚动：
  - `crates/ui-egui/src/widgets/value_row.rs`（`with_row_indent` 改固定 rail）
  - 新增 `crates/ui-egui/src/widgets/panel_scroll.rs`（`panel_scroll` / `properties_rail` / `dialog_rail`，从 `widgets.rs` 导出）
  - `crates/ui-egui/src/theme.rs`（如需提取 `panel_scroll_style` 常量/颜色，保留全局 scroll 不变）
- Properties 正文：
  - `panels/doc_props_ui.rs`、`panels/layer_props_ui.rs`、`panels/mask_props_ui.rs`、
    `tools/frame_tool.rs`、`canvas/artboard_ui.rs`、`tools/gradient_ui.rs`、`tools/vector_ui.rs`、
    `tools/type_tool.rs`、`panels/type_panels_ui.rs`
- 调整 / 对话框：
  - `dialogs/adjust_editors.rs`、`dialogs/adjust_editors/{basic,curves,levels,hue_saturation,gradient_map,selective_color,halftone,cmyk_screen,line_art,chromatic_aberration,details,session}.rs`
  - `panels/adjust_ui.rs`、`dialogs/adjust_dialog.rs`、`dialogs.rs`、`dialogs/filter_dialog.rs`、`dialogs/filter_preview_ui.rs`、`color_picker_ui.rs`
- 测试：
  - `panel_float_tests.rs`、`panels/props_layout/tests.rs`、`widgets/tests.rs`、`panels/panel_docking/tests.rs`、`dock/tests.rs`、`dialogs/adjust_editors/ui_tests.rs`、`dialogs/filter_dialog.rs` 测试

## 9. 验收清单

- [ ] D 工作区 Properties / Adjustments 浮卡外宽 = 右侧 dock 列宽（Pro 默认 290、Studio 默认 300），随 dock 拖动同步；不再出现 320 宽孤立卡片
- [ ] 停靠 Properties / Adjustments、旧版 Studio 浮卡、原生浮窗、调整/滤镜/调色对话框外宽同源且不越界
- [ ] 所有 Properties 正文内容（调整图层 + 文档/图层/蒙版/框架/画板/渐变/文字/形状）落在左右各 26 pt 的对称内轨内，字段/下拉/色条/Reset/Curves 图块左右缘对齐
- [ ] 文档属性截图中的 W/H/X/Y 两列与 Mode/Depth/Fill/Units 不再在右侧留下大块空白，右缘贴内轨右缘
- [ ] 滚动条固定在 body 右侧留白槽（最大 8 pt，不进入内容轨道）；滚动条出现/消失/悬停展开时，内容轨道宽度与所有控件 rect 完全不变
- [ ] 滚动条可正常悬停/拖动/滚轮滚动，不阻挡内容点击
- [ ] D 卡调整图层属性只有一行可见标题（图层名 + ×），无重复「属性」strip；× 正确关闭浮卡且不动图层/历史
- [ ] 滤镜对话框滚动条显隐时参数区宽度不抖动；调整/Curves 对话框内容右缘与内部 rail 对齐
- [ ] 定向测试通过（新增几何/滚动测试 + 受影响的既有测试）；dev/test profile 验证，不跑 release 测试
- [ ] 实际启动 release exe 在 D 工作区截图核对：卡片宽=蓝框宽、内部对称、滚动条在右侧外部、无中间空位与重影