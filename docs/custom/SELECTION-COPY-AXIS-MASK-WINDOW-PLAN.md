# 选区原层复制、Shift 轴锁、蒙版窗口拖拽与选区工具条折叠 计划

分支：`engine-0235`
文档目录：`docs/custom/`
状态：已实现并验证（19 项针对项 UI 测试通过；Windows 绿色版已构建；已提交推送 `engine-0235`）

> 注意：当前工作树已有与本任务无关的未提交改动（`apps/photocraft-web/src/web.rs`、`apps/photocraft/src/services.rs`、`crates/engine/src/prefs*`、`crates/io/src/sssp.rs`、`crates/ui-egui/src/app/files.rs`、`dialogs/export_dialog*`、`i18n/*`、`panels/options_bar.rs` 等）。实现时只改本计划列出的文件，提交前按文件拆分，不把无关改动一起提交。

## 0. 总览

| # | 需求 | 目标 | 主要落点 |
|---|---|---|---|
| 1 | 单层时，选区工具或形状工具下 `Ctrl/⌘+Alt` 拖动 | 不复制图层、不切换活动层；在原图层内复制选区/已选形状内容；**整层内容只在全选时允许** | `canvas/tool_input.rs`、`tools/move_mods.rs`、`tools/path_components.rs`、`engine/cmd/path_edit_cmds.rs` |
| 2 | 同上场景按住 `Shift` | 复制拖动稳定锁定水平/垂直轴，不再出现斜向或完全不锁 | `canvas/tool_input.rs`、`tools/move_mods.rs`、`canvas/selection.rs`、`canvas/move_ui.rs` |
| 3 | 选择与蒙版（蒙版）窗口顶部空白区 | 可按住拖动整个应用窗口，替换目前被全屏工作区吃掉的标题栏拖拽区 | `dialogs/select_mask_ui.rs`（复用 `panels/titlebar.rs` 的窗口拖动） |
| 4 | 选区工具条「样式 / 宽度 / 高度」红框区域 | 增加 `…` 按钮，默认收起，点击后展开该组控件 | `panels/options_bar.rs::marquee_options`、`state.rs`、`panels/floats.rs` |

验收以「用户实际操作路径」为准：主选项栏与浮动选项条都要验证；Windows 绿色版要实际拖窗口、实际做选区和形状复制拖动。

---

## 1. 单层 `Ctrl/⌘+Alt` 复制改为原层复制内容

### 1.1 现状与根因

**A. 选区工具（矩形/椭圆/单行/单列选框、套索、多边形套索、磁性套索、魔棒、快速选择、对象选择）**

- `crates/ui-egui/src/canvas/tool_input.rs:529-538`：按下时 `command_moves_layer(...)` 成立后，若 `mods.alt` 直接执行 `layer.duplicate {"inPlace": true}`，再创建 `Tool::Move` 的拖动。
  - 结果：在空白处/选区外 `⌘⌥` 一按下就新建一个图层并把它设为活动层（跨层状态），即使没有真正拖动也会复制。
- `command_moves_layer`（同文件 `:935-947`）判断「⌘ 且不在选区内」，所以选区外/无选区一律走这条路；选区内走 `selection_drag_kind` 的 `select.float {"copy": true}`，已经是原层复制。

**B. 形状工具（形状工具 + `⌘` 的临时移动）**

- 画布帧把 `tool_override` 设为 `Tool::Move`（`input/hold_keys.rs::for_frame`），`move_mods::filter_event` 因而生效。
- `tools/move_mods.rs:158-162`：`⌥` 拖动超过 2px 后执行 `layer.duplicate {"inPlace": true}`，仍是新建图层。
- 形状组件上按 `Ctrl/⌘+Alt`：`tools/path_components.rs::shape_command_press`（`:266-320`）把 `mods.alt` 解释为「从当前组件选择中移除」，并不会复制；空白处则落到上面的图层复制。
- `handle_move_pointer`（`tool_input.rs:264-381`）中 `temp_move`、`several`、`cross_layer` 的组合还可能先 `layer.pickAt` 切到别的图层（跨层）。

### 1.2 目标行为（实现口径）

适用范围：**当前只选中一个图层**（`st.selected_layers().len() == 1`；文档只有一层自然包含在内），工具为任意选区工具或形状工具，按下时 `mods.command && mods.alt`。

| 场景 | 新行为 |
|---|---|
| 选区工具，选区存在且按在选区内 | 保持现状：`select.float copy`，原层内浮起选区内容的副本并拖动；选区本身不丢原像素 |
| 选区工具，无选区，或按在选区外但**不是全选** | **不复制任何内容**（不复制整层、不新建图层、不移动图层、不切活动层）；状态栏给轻量提示（如「复制整层内容需先全选」），松手无历史记录 |
| 选区工具，已全选（选区覆盖整个画布）且在空白处/选区外 | 允许复制整层内容：在原图层内浮起整层内容的副本并拖动（复用全选选区 `select.float copy`），原内容不动；图层数量与活动层不变 |
| 形状工具，按在形状组件上 | `⌘⌥` 改为「复制所按/已选的形状组件并拖动副本」，仍在同一形状图层内；单纯的 `⌥`（没有 `⌘`）仍保持「从选择中移除组件」 |
| 形状工具，按在空白处且已有选中的形状组件 | 只复制当前已选中的组件（原层原路径内副本），拖动副本；不切换图层、不新建图层 |
| 形状工具，按在空白处且未选中任何组件、**不是全选** | **不复制整层**，不新建/切换图层；状态栏轻量提示 |
| 形状工具，按在空白处且已全选该形状层全部组件 | 允许在同一形状层内复制全部组件并拖动副本；若活动层是栅格像素层，则仅当画布已全选时按上一行处理，否则不复制 |
| 点击后没有真正拖动 | 不产生副本/不新建浮层、不记历史；复制动作延迟到移动超过阈值（沿用 `DUPLICATE_THRESHOLD = 2.0` 屏幕点） |
| 多图层同时选中（`selected_layers().len() > 1`） | 保持现有多层一起移动/复制的行为，不在本次修改范围内 |
| 位置锁定/像素锁定/隐藏图层 | 维持现有拒绝逻辑（`move_lock`/`press_refused`），不产生跨层副作用 |
| 不支持原层复制内容的图层类型（文字、智能对象、填充、调整、组等，没有可浮动像素或可复制形状路径） | **禁止回退到复制图层**；不改变图层、不切换活动层，状态栏给出明确提示，如「当前图层不支持在原层复制内容」 |

关键原则：

1. **禁止触发跨层状态**：本场景下不得新建图层、不得改变图层数量/顺序、不得改变 `active_layer`、不得因 `pickAt` 切到其他形状层（单层时为空操作或保持原活动层）。
2. **原层复制内容**：原图像素/原形状组件保持原位；拖动的是副本；释放后与原内容合并到同一个图层（同一历史步骤可一次撤销）。
3. **整层内容仅全选可复制**：没有选区或局部选区按在选区外，一律不允许把「整层内容」当复制源；像素层/蒙版的「全选」判定为**选区实际覆盖整个画布**（不是仅 bounds 相等：贴边椭圆、带孔选区不算全选；`select.all` / `⌘A` 产生满画布选区算全选）。实现时在 engine 增加可靠的 `selection_is_full_canvas(doc)` 判定（核对选区对每个画布像素的覆盖，或与满画布选区做等价比较），并补反例测试。形状层的「全选」= 当前形状层全部组件被选中（全选组件/`⌘A` 选中全部组件）。
4. **历史记录**：一次复制拖动 = 一个历史步骤（名称沿用 `Move` / `Duplicate`，与现有 `move_mods::fold_history` 的命名口径一致）；取消（Esc/撤销）不得留下半成品；被拒绝（非全选/不支持类型）时不产生任何历史步骤。

### 1.3 实现方案

#### 1.3.1 像素/蒙版内容：全选时复用现有浮起（float）管线

不需要给 `select.float` 新增「无视选区复制整层」的能力，因为全选本身就是覆盖整个画布的选区：

- 全选状态下 `select.float {"copy": true}` 已能把整层内容作为副本浮起、原层不变、`select.drop` 合并回同一图层并移动选区、一次撤销还原；蒙版目标同理。
- 只在 UI 入口增加前置校验：仅当 `selection_is_full_canvas(doc)` 为真时，才允许选区外/空白处的 `⌘⌥` 走全选选区浮起；否则拒绝该拖动（不调用 `layer.duplicate`、不创建浮层、不移动、不切层）。
- engine 增加只读判定 `selection_is_full_canvas(doc)`（或等价 helper 并在命令层暴露）：核对当前选区实际覆盖整个画布，避免「贴边椭圆」「带透明/孔洞选区」「bounds 等于画布但不是全选」被误判为全选。
- 现有 `select.float` 的「无选区」错误保持不变，不做整层隐式复制。

#### 1.3.2 UI：选区工具按下路径

改 `canvas/tool_input.rs::command_moves_layer` 分支（`:529-538`）：

- 保留无 `alt` 时「⌘ 拖动移动整层」的现有行为。
- 当 `mods.alt && single_layer` 时：
  - 不再调用 `layer.duplicate`。
  - 改为进入「原层复制拖动」状态：记录拖动起点、工具、复制意图；**不要**在 Down 就创建 `select.float`（等超过阈值再创建，避免点击产生浮层/历史）。
  - 第一次 Move 超过阈值时：
    - 当前目标有选区且按点在选区内：维持现有 `select.float {"copy": true}` 路径（已有）。
    - 当前无选区，或按点在选区外且 `selection_is_full_canvas` 为假：**拒绝**，不调用 `layer.duplicate`，不创建浮动副本，不移动图层；释放前可给状态栏轻量提示，Up 时无操作、无历史。
    - 按点在选区外且 `selection_is_full_canvas` 为真：按现有 `select.float {"copy": true}` 对全选选区执行，原层内容原样保留、整层内容副本浮起并随指针拖动；设置 `Drag` 的 `sel_move = Some(true)`（或新的拖动标记）走现有浮动预览/释放逻辑。
  - Up 时：未超阈值则什么都不做；已浮起则按现有 `finish_selection_drag` / Move 释放逻辑落下，合并为一个历史步骤。
  - 保证 `active_layer` 不变（如果当前文档只有一个被选层，不得触发 `pickAt` 切换）。

#### 1.3.3 UI：形状工具按下路径

改 `handle_move_pointer` 的 `temp_move` 分支与 `path_components`：

- 单层 + `mods.command && mods.alt`：
  - 绝不再进入 `layer.duplicate` / `move_mods` 的图层复制；也不进入 `empty` → `move_box` / 跨层 `pickAt`。
  - **按在形状组件上**：`shape_command_press` 区分 `mods.alt && mods.command` 与纯 `mods.alt`。
    - 纯 `alt`：保持「从组件选择中移除」。
    - `⌘⌥`：先在原形状路径内复制命中的组件（若当前无组件选择，先选中命中组件；已有选择则复制已选组件），得到新组件并选中新组件，再进入现有组件拖动预览（`path.moveAnchors` / 拖动预览）；释放提交一次 `path.moveAnchors`，整个复制+移动合并为一个历史步骤。原组件不移动。
  - **按在空白处**：
    - 活动层为形状层且有已选中的组件：只复制当前已选中的组件，在原路径内复制、选中副本并拖动。
    - 活动层为形状层且没有已选组件：仅当该形状层处于「全选全部组件」状态才复制全部组件；否则拒绝（不复制整层、不新建/切换图层，状态栏提示）。
    - 活动层为可浮动像素层：仅当画布已全选（`selection_is_full_canvas`）时走 1.3.2 的全选浮起复制；否则拒绝，不新建/切换图层。
    - 其他不支持类型：状态栏提示，不新建图层。
- 引擎侧在 `crates/engine/src/cmd/path_edit_cmds.rs` 增加原子命令 `path.duplicateComponents`（或复用 `shape.edit` + 专用包装，直接修改形状层/矢量蒙版路径）：
  - 入参：路径目标（`"name":"layer","layer":id` 或 `"name":"vectorMask"` 等与现有 path 命令一致）、待复制的组件索引（缺省全部）。
  - 把选中组件的子路径深拷贝、保持相对坐标（原地重合，随后由拖动偏移），追加到同一 `Path` 末尾并保持各自 `PathOp`；保留原组件及 live shape 信息（若 live shape 不支持多组件副本，则原组件保持 live，副本固化为普通子路径）。
  - 返回新组件索引与可选中锚点；一次操作记一个历史步骤（标签 `Duplicate`），随后拖动通过现有 coalesce/一步合并为最终 `Move` 步骤。
  - 只修改当前图层路径，不触碰其他图层/不改变活动层。

#### 1.3.4 需要核对的代码点

- `canvas/tool_input.rs`：`command_moves_layer` 调用处、`selection_drag_kind`、`handle_move_pointer` 的 `temp_move` / `several` / `cross_layer` / `empty` 分支。
- `tools/move_mods.rs`：`filter_event` / `drag_to` 中的 `layer.duplicate` 路径，避免形状工具单层 `⌘⌥` 落入。
- `tools/path_components.rs`：`shape_command_press`、`press`、`move_selected`、`moved_selected`。
- `tools/move_box.rs`：确认空白处不会触发图层框选/跨层框选。
- `engine/cmd/float_cmds.rs`、`engine/cmd/path_edit_cmds.rs`、`engine/cmd/vector_cmds.rs`、命令注册/帮助文本。
- `canvas/selection.rs` 光标状态：仅在允许复制（选区内、全选整层、已选组件/全选组件）时显示复制光标（`SelCursor::Copy`）；空白处非全选被拒绝时不得显示为可复制/图层复制光标。

### 1.4 测试

引擎（`crates/engine`）：
- `selection_is_full_canvas(doc)`：`⌘A`/`select.all` 满画布选区为真；无选区、局部矩形、贴边椭圆、带孔/带透明/羽化后未盖满画布均为假；变换/旋转后的满画布选区按实际覆盖判断。
- 全选整层复制（像素层、蒙版目标）：`select.float {"copy": true}` 原图层像素不变、副本偏移正确、drop 后仍在同一图层、图层数量不变、一次 Undo 还原。
- 无选区调用 `select.float`、非全选但试图绕过 UI 的整层复制请求均返回明确错误/被拒绝，不产生副作用。
- `path.duplicateComponents`：形状层全选全部组件/部分组件复制，原组件不变，副本可继续 `path.moveAnchors`，单步撤销；live 矩形/椭圆与复合路径两种。

UI（`crates/ui-egui`，`tool_event` 级别）：
- 选区工具（至少 `RectMarquee`、`EllipseMarquee`、`Lasso`、`MagicWand`、`QuickSelection`、`ObjectSelection`）单层空白处 `⌘⌥` 拖动，分三种前置状态：
  - **无选区**：不新建图层、不切活动层、不移动/不复制内容、不产生历史；状态栏提示。
  - **局部选区且按在选区外**：同上拒绝，绝不复制整层内容。
  - **全选（满画布选区）且按在选区外/空白处**：图层数量与 `active_layer` 不变，原位置仍有原像素，拖出整层副本并落下后同一图层出现副本、一次撤销还原；单击不拖动不产生浮层/历史。
  - 选区内（无论是否全选）：仍按现有 `select.float copy` 复制选区内容。
- 形状工具单层：
  - 组件上 `⌘⌥` 拖动：仍只有一个图层，原形状保留，同一形状层出现移动后的副本组件；纯 `⌥` 在组件上仍是移除组件。
  - 空白处且已有选中组件：只复制已选组件；空白处无组件选择且未全选组件：拒绝，不新建/切层、不复制全部；全选全部组件时允许复制全部组件并拖动。
  - 像素层空白处按画布全选/非全选分别走允许复制/拒绝路径。
- 多图层同时选中时 `⌘⌥` 行为保持原样（回归测试）。
- 文字/智能对象等不支持类型：不新建图层、不切层，状态栏提示。

---

## 2. `Ctrl/⌘+Alt` 复制时 `Shift` 轴锁不可靠

### 2.1 现状与根因

1. **选区工具在选区外/无选区时完全不锁轴**：
   - `command_moves_layer` 分支创建 `Drag::new(Tool::Move, ...)`，`sel_move` 为 `None`（`tool_input.rs:537`）。
   - `move_mods::selection_drag_to`（`move_mods.rs:172-181`）开头 `if d.sel_move.is_none() || !shift` 直接原样返回；`tool_input.rs:46` 与 `:745` 都依赖这个函数，所以 `Shift` 被丢弃。
   - 同时 `move_mods::filter_event`（`move_mods.rs:127-131`）只在 `app.active_tool() == Tool::Move` 时工作，选区工具下活动工具仍是选区工具，`move_mods` 被重置，不提供兜底约束。
2. **形状工具临时移动走 8 方向锁定，不是水平/垂直轴锁**：
   - 形状工具 `⌘` 临时 Move 在真实画布中靠 `tool_override=Some(Move)` 让 `filter_event` 生效；`drag_to` 使用 `MOVE_DIRECTIONS = 8` 和 8° 迟滞（`move_mods.rs:31-37, 148-164`），斜向附近会锁到 45°，看起来像「按了 Shift 还是斜着走 / 没触发水平或垂直」。
   - 不带 `tool_override` 的事件入口（自动化/部分临时路径）仍会跳过约束。
3. **拖拽路径分裂导致预览与释放可能不一致**：选区工具路径跳过约束，形状工具路径依赖 `tool_override` 和 `active_tool()`，`drag_offset`（`move_ui.rs`）/释放提交各读各的坐标。

### 2.2 目标行为

- 在**选区工具**和**形状工具**的 `⌘` / `⌘⌥` 移动（含原层复制拖动）中，按住 `Shift` 时始终锁定为**水平或垂直**（2 轴，不是 45° 对角线），从第一次移动起生效，直到释放；松开 `Shift` 立即恢复自由移动；拖动中途再按 `Shift` 也能重新锁轴。
- 轴锁方向需要迟滞防抖，但只在水平/垂直之间切换，不产生 45° 锁定。
- 预览位置、浮起偏移、最终落点和撤销后的偏移完全一致。
- 保持现有非目标行为不被破坏：
  - Move 工具本身按住 `Shift` 拖图层/`⌥` 复制仍按现有 8 方向规则（`move_shift_diagonal_tests.rs` 的 +80,+80 对角线用例继续通过）；
  - 选区轮廓本身的拖动（`sel_move == Some(false)`，非复制/非像素浮动）现有 45° 规则保留（`marquee_tests.rs::shift_constrains_a_selection_drag_to_an_axis` 的斜向用例继续通过）；
  - Free Transform 的 8 方向规则不变。

### 2.3 实现方案

1. 在 `tools/move_mods.rs` 增加明确的轴向锁常量/函数：
   - `pub const AXIS_DIRECTIONS: u32 = 4;`（或专用 `constrain_axis`，只投影到最近的水平/垂直方向，带迟滞）。
   - 保留 `MOVE_DIRECTIONS = 8`、`TRANSFORM_DIRECTIONS = 8` 给现有 Move 工具/Fresh Transform/选区轮廓拖动。
2. 统一 `Drag` 上的移动约束入口（不依赖 `active_tool()`）：
   - 在 `Drag` 增加/复用锁轴状态（现有 `sel_axis` 可复用或新增 `move_axis`），在 Move 与 Up 都调用同一个约束函数：凡 `d.tool == Tool::Move` 且（`d.sel_move.is_some()` 或该拖动由选区/形状临时移动或单层原层复制创建，记录到 `Drag` 的新标记如 `axis_lock`/`origin`）时，`mods.shift` 使用 `AXIS_DIRECTIONS = 4`。
   - `command_moves_layer` 创建的 `Drag` 必须带上该标记（或 `sel_move` 合适的语义，注意不能误触发 `finish_selection_drag` 的选区逻辑，建议新字段而非借 `sel_move`）。
   - `move_mods::filter_event` 的门控从「`active_tool() == Move`」改为「当前活动拖动是 Move 拖动或本次按下确实是 Move/临时 Move」，避免选区工具路径在 Move/Up 时把状态清空；同时避免影响其他工具。
   - `drag_offset` / `drag_delta` / 复制阈值判断 / Move 预览都读取约束后的最后坐标，确保预览、`select.float` 偏移、`layer.translate` 提交值一致。
3. 复制路径协调：
   - 选区工具与形状工具的原层复制都在**超过拖动阈值**后触发；`Shift` 约束先于/同时于复制偏移计算，保证副本落点与预览一致（不会出现复制按未约束坐标、移动按约束坐标）。
   - 原层浮起复制（第 1 项）走 `sel_move` 时，其 `selection_drag_to` 对浮动副本使用 `AXIS_DIRECTIONS = 4`；已有 `shift_constrains_a_floating_selection_drag` 的 `(14,2) -> (14,0)` 继续通过。
   - 释放时 `move_mods::finish` / `abandon` 的折叠历史与约束无关，保持一次复制移动一个历史步骤。
4. 光标/状态：按住 `Shift` 拖动时仍显示复制/移动光标（不因 Shift 被误判为加选），已有 `selection_cursor` 逻辑无需新增分支，但回归确认。

### 2.4 测试

- UI / 事件级：
  - 选区工具（所有选区工具）在允许移动/复制的场景下（选区内、全选后空白处；无选区/局部选区外的 `⌘⌥` 按第 1 项被拒绝不参与锁轴）单层 `⌘⌥⇧`（及 `⌘⇧` 普通移动）拖动，方向在水平/垂直两侧 ±44° 采样（例如 (100, 30)、(30, 100)、(100, 60)、(60, 100)）都严格锁到 x 或 y 单轴；拖动中途才按 `Shift`、松开 `Shift`、再次按下都能正确切换/恢复。
  - 形状工具单层空白处与组件上 `⌘⌥⇧` 同样锁水平/垂直，副本位置与预览一致；`⌘⇧` 非复制移动同样锁轴。
  - 预览偏移 == 释放后 `select.float` / `path.moveAnchors` / `layer.translate` 的最终偏移；一次撤销回原位。
  - 原有回归：`marquee_tests.rs::shift_constrains_a_selection_drag_to_an_axis`（轮廓 45°）、`marquee_tests.rs::shift_constrains_a_floating_selection_drag`、`move_shift_diagonal_tests.rs` 全部继续通过。

---

## 3. 「选择与蒙版」蒙版窗口顶部空白区可拖拽移动应用窗口

### 3.1 现状与根因

- 截图 1 的红框是「选择与蒙版」工作区顶部选项栏右侧空白区域。
- 该工作区由 `crates/ui-egui/src/dialogs/select_mask_ui.rs::show` 以 `egui::Area`（`Order::Foreground`，`fixed_pos(screen.min)`）铺满整个窗口（`:1920-1934`），顶部 `bar` 高 `BAR_H = 36.0` 直接盖住了主窗口自定义标题栏。
- 顶部栏只把左侧区域做成 `options_bar(&mut bui, w)` 控件；右侧空白区域没有 `Sense::drag` 交互，也不调用窗口拖动；`full` 区域是 `Sense::hover()` 不响应拖动。因此鼠标在顶部空白处按下拖动无法移动应用窗口。
- 主窗口标题栏的拖动由 `panels/titlebar.rs` 的 `OsDrag` / `start_os_move(ctx)` 提供：Windows 走宿主安装的 `OsDragHook` 发系统非客户区移动消息，macOS/Linux/Web 回退 `ViewportCommand::StartDrag`（`:485-536`）。选择与蒙版应复用同一入口，而不是直接只发 `StartDrag`。

### 3.2 目标行为

- 在「选择与蒙版」窗口顶部选项栏的空白区域（红框处）按下并拖动，可以像普通主窗口标题栏空白处一样移动整个操作系统窗口；空白区域随窗口宽度自适应，任何分辨率/缩放都有效。
- 空白区域悬停时显示可拖动光标（如 `Grab` / `Move`），不遮挡/不抢占选项栏已有按钮、数值框、复选框、滚动区域的点击与输入。
- 单击空白区不产生任何效果（不关闭、不提交、不改变选区）；双击/最大化等未要求行为不做额外新增。
- 系统标题栏模式（`system_title_bar`）下不产生双重点击/异常拖动；自定义标题栏与 macOS/Linux/Web 都行为一致。

### 3.3 实现方案

在 `dialogs/select_mask_ui.rs::show` 绘制顶部栏时（`:1928-1934`）：

1. `bui` 绘制完 `options_bar` 后，取本轮控件实际占用右边界（`bui.min_rect().right()` 或局部 `ui` 已用宽度），把顶部栏剩余空白矩形 `drag_area = Rect::from_min_max(pos2(used_right + margin, bar.top()), bar.right_bottom())`。
2. 仅当 `drag_area.width() > 0` 时注册 `ui.interact(drag_area, Id::unique("select-mask-topbar-drag"), Sense::click_and_drag())`（用最外层 `ui` 的剪贴/坐标，避免被子 `bui` 的布局裁剪）。
3. 按下/开始拖动时调用 `crate::titlebar::start_os_move(ctx)`（复用 Windows 的 OS move hook 与释放接管逻辑，见 `titlebar.rs::start_os_move`、`hand_off`），每次按下只触发一次；`on_hover_cursor(CursorIcon::Grab)`，拖动中可用 `Grabbing`。
4. 若当前启用系统标题栏（`crate::panels::system_title_bar(app)` / 相应偏好），跳过该交互或让原生标题栏处理，避免重复拖动路径；实际实现按现有 `titlebar` 的门控方式对齐。
5. 注意不要改变顶部栏高度与控件布局；空白区拖拽响应层要在 `options_bar` 控件之后/之上但仅限空白矩形，避免盖住已有控件；不干扰 `select-mask-view`（画布主体）的输入处理。
6. 将空白区响应/是否命中做成可在测试中查询的状态（例如 `#[cfg(test)]` 记录矩形或临时 `Id`），便于 UI 测试断言。

### 3.4 测试

- 在 `select_mask_ui` 的 egui/kittest 测试中打开工作区：
  - 顶部空白区存在拖拽响应，悬停 cursor 为 Grab；
  - 模拟在空白区按下并拖动，断言发起一次窗口移动（捕获 `ViewportCommand::StartDrag` 或测试用 `OsDragHook` 收到 `OsDrag::Move`），且空白区单击不触发任何动作；
  - 在顶部「选择主体」「调整细线」「大小」字段上按下拖动不触发窗口移动（控件点击仍生效）；
  - 不同窗口宽度下空白区位置/命中正确（宽窗口右端、窄窗口无空白时不 panic）；
  - 系统标题栏模式不触发自定义拖动。

---

## 4. 选区工具条增加 `…` 折叠「样式 / 宽度 / 高度」

### 4.1 现状与位置

- 截图 2 的选区工具条（主窗口选项栏与浮动选项条共用同一渲染函数 `panels/options_bar.rs::marquee_options`，`:372-427`）当前始终显示：
  - `Style` 标签 + 下拉框（普通 / 固定比例 / 固定大小）
  - `Width` 字段（固定大小时带单位右键菜单）
  - 交换箭头按钮
  - `Height` 字段
  - 最后是 `选择与蒙版…` 按钮（`properties::select_and_mask_button`）
- 浮动选项条宽度由内容实际宽度 `("options-bar-float", "bar-content")` 计算（`panels/floats.rs:88-99`），收起时应自动变窄，展开后变宽。

### 4.2 目标行为

- 在红框区域位置增加一个 `…`（ellipsis）按钮，放在 `Anti-alias` 之后、`选择与蒙版…` 之前（即原 `样式 / 宽度 / 高度` 组所在位置的开头）。
- **默认收起**：启动/首次显示选区工具条时不显示 `样式 / 宽度 / 换向 / 高度` 这一组，只显示 `…`；点击 `…` 展开整组控件，按钮保持按下/激活样式；再次点击收起。展开/收起只影响显示，不改变已有的 `marquee_style` / `marquee_width` / `marquee_height` / `marquee_unit` 值和选区工具行为。
- `…` 按钮使用现有 `ellipsis` 图标（`assets/icons/ellipsis.svg`，`icons::button(ui, "ellipsis", ...)`），带可本地化提示文本（如「样式与尺寸」/「Style and Size」，中英繁 i18n 同步）；展开状态与主题高亮规范对齐。
- 对 `SingleRowMarquee` / `SingleColumnMarquee`（原本 `样式 / 宽度 / 高度` 就整体禁用）：`…` 按钮禁用态或隐藏均可，但不能出现「可点击却无内容」；建议与原先一致保持该组禁用，`…` 不强制显示（或禁用并用 tooltip 说明单行/单列无样式）。
- 展开态中的控件逻辑保持原样：选择 `fixedSize` 时重置 64×64、`fixedRatio`/`normal` 重置 1×1 的既有逻辑（`:398-400`）、单位右键菜单、交换按钮等全部不变。
- 状态作用域：折叠/展开是临时 UI 状态，建议放在 `UiState`（`state.rs`，如 `marquee_style_open: bool`，默认 `false`），不要写进 `ToolOptions` 的持久化偏好/工具记忆，保证每次启动默认收起；切换工具再切回选区工具时是否保持标题可讨论，默认方案为同一会话内保持用户上次选择（启动时始终 `false`）。
- 主选项栏（`options_bar`）和浮动选项条（`options_bar::floating` / `floats.rs`）共用 `marquee_options`，两者同时生效；浮动条内容宽度下一帧自动按新宽度适配，窗口过窄时仍走原有横向滚动。

### 4.3 实现要点

- `state.rs`：在 `UiState` 增加 `pub marquee_style_open: bool`（`Default` = false），位置靠近其他工具条临时 UI 状态；如已有类似 flyout 状态键则复用命名习惯。
- `panels/options_bar.rs::marquee_options`：
  - `Anti-alias` 后渲染 `…` 按钮（仅 `sized == true` 时启用；`sized` 定义不变）；
  - `let show_style_group = o?`（从 `app.ui.marquee_style_open` 读取，注意 `let o = &mut app.ui.tool_options;` 借用冲突，先取出标志或按现有拆分方式处理借用）；
  - 仅 `show_style_group` 时绘制原 `Style` 标签+下拉框、`Width` 字段、交换按钮、`Height` 字段；顺序和间距与当前一致；
  - 按钮点击切换 `app.ui.marquee_style_open`（`!self`），保留 `select_and_mask_button(app, ui)` 始终可见在末尾。
- `panels/floats.rs`：不需要改逻辑，确认折叠后 `bar-content` 变窄、浮动条宽度收缩，展开后恢复；检查 `options_float` 的最小宽度与拖动夹取不会遮挡按钮。
- i18n：`i18n/zh-hans.tsv` / `zh-hant.tsv` 增加按钮 tooltip/标签（如英文键 `Style and Size`），保持检索/翻译测试通过。

### 4.4 测试

- UI/kittest：
  - 选区工具（`RectMarquee` / `EllipseMarquee`）默认渲染时：`…` 按钮存在，`Style` 下拉/`Width`/`Height` 标签或字段不可见/未绘制；
  - 点击 `…` 后这些控件出现且可交互（切换 `fixedSize` 仍重置为 64×64、修改宽高生效）；再点击后隐藏，且隐藏前改过的值在再次展开后保留；
  - `SingleRowMarquee` / `SingleColumnMarquee` 下行为符合 4.2（不出现可用但无内容的按钮）；
  - 浮动选项条：折叠/展开后宽度按内容收缩/扩展（`floats.rs` 宽度断言或 `bar-content` 记录值变化），不超出窗口；
  - 现有依赖 `Style`/`Width`/`Height` 可见的测试（如 `marquee_tests.rs`、`options_hit_area_tests.rs`、`select_and_mask_button_tests.rs`）如通过 UI 坐标点击这些控件，需要先展开或直接设置 `app.ui.marquee_style_open = true`，逐个修正断言而不是放宽测试。
  - 主题/按钮点击热区：`…` 按钮 24px 命中区与相邻 `Anti-alias`、`选择与蒙版…` 不重叠。

---

## 5. 涉及文件清单

**引擎**
- `crates/engine/src/cmd/float_cmds.rs` 或 `selection_cmds.rs`（新增 `selection_is_full_canvas` 判定，并核对 `select.float` 在全选/非全选下的启用与错误路径；不扩展「无选区隐式整层复制」）
- `crates/engine/src/cmd/path_edit_cmds.rs`（`path.duplicateComponents`）
- `crates/engine/src/cmd/vector_cmds.rs`（如需注册/帮助）
- 对应测试：`crates/engine/src/cmd/float_cmds/tests.rs`、`selection_cmds` 测试、`path_edit_cmds.rs` 内测试 / 新增测试文件

**UI**
- `crates/ui-egui/src/canvas/tool_input.rs`（选区/形状按下路径、Move/Up 约束、临时 Move 标记）
- `crates/ui-egui/src/tools/move_mods.rs`（轴锁、复制门控、过滤事件、历史折叠）
- `crates/ui-egui/src/tools/path_components.rs`（形状组件 `⌘⌥` 复制）
- `crates/ui-egui/src/canvas/selection.rs` / `canvas/move_ui.rs` / `canvas/drag.rs`（拖动标记、预览与释放偏移一致）
- `crates/ui-egui/src/tools/move_box.rs`（确认空白处不触发跨层/框选）
- `crates/ui-egui/src/dialogs/select_mask_ui.rs`（顶部空白区窗口拖动）
- `crates/ui-egui/src/panels/options_bar.rs`（`marquee_options` 折叠组）
- `crates/ui-egui/src/state.rs`（`UiState::marquee_style_open`）
- `crates/ui-egui/src/i18n/*.tsv`（新增按钮提示文本）
- 测试：`move_shift_diagonal_tests.rs`、`marquee_tests.rs`、`move_auto_select_tests.rs`、`canvas/move_ui/tests.rs`、`select_mask_ui` 测试、`options_hit_area_tests.rs`、`select_and_mask_button_tests.rs`、`panels/mask_properties_tests.rs`

> 注：`panels/options_bar.rs` 当前在工作树中已有无关未提交改动，编辑前先 `git diff -- crates/ui-egui/src/panels/options_bar.rs` 确认并保留，不要回退别人的改动；提交时把本任务改动与既有改动分开评估。

## 6. 实施顺序与验证

1. **先做第 2 项的拖动基础设施统一**（轴锁 + Move 拖动标记 + 预览/释放一致），因为第 1 项的原层复制拖动依赖它；第 2 项先单独提交可回归的测试。
2. **第 1 项**：engine `selection_is_full_canvas` 判定 → 选区工具入口门控（全选才允许整层，非全选拒绝不复制图层）→ 形状组件复制命令与 UI → 不支持类型/多选回归。
3. **第 4 项**（独立、低风险）：`UiState` 标志 + `marquee_options` 折叠 + 浮动条宽度验证。
4. **第 3 项**（独立）：`select_mask_ui` 顶部空白拖拽 + 标题栏 OS move 复用 + 测试。

验证命令（在 `source/sss.photocraft` 下）：

```powershell
# 引擎命令与单元测试（按改动范围至少跑）
cargo test --locked -p photocraft-engine float_cmds
cargo test --locked -p photocraft-engine path_edit

# UI 测试（包名 photocraft-ui-egui；先跑与本任务相关的测试模块/文件名）
cargo test --locked -p photocraft-ui-egui move_shift_diagonal
cargo test --locked -p photocraft-ui-egui marquee
cargo test --locked -p photocraft-ui-egui select_mask
cargo test --locked -p photocraft-ui-egui options_hit_area
cargo test --locked -p photocraft-ui-egui move_mods

# 出包前按 docs/custom/AGENTS.md 第 3 节编译 Windows x64 绿色版，并实际验证：
# 1) 单层选区/形状工具 ⌘⌥ 空白拖动：
#    - 无选区/局部选区外/非全选：不新建图层、不切层、不复制整层，仅提示
#    - 全选后空白拖动：图层数不变、活动层不变、原位保留、整层副本可拖动落下
#    - 形状工具：仅复制已选组件/全选全部组件，禁止整层隐式复制
# 2) ⌘⌥⇧ 水平/垂直拖动：预览与落点一致、松 Shift 恢复自由
# 3) 选择与蒙版顶部空白处按住可拖动应用窗口
# 4) 选区工具条默认只显示 …，点击展开/收起 样式+宽度+高度
```

## 7. 验收清单

- [x] 单层、选区工具，无选区/局部选区外 `Ctrl/⌘+Alt` 拖动（非全选）：不新建图层、不切换活动层、不复制整层、不移动原内容，仅状态栏提示。
- [x] 单层、选区工具，全选（覆盖整个画布）后 `Ctrl/⌘+Alt` 空白处拖动：在原图层内复制整层内容并拖动副本，原内容不动、图层数与活动层不变。
- [x] 单层、形状工具 `Ctrl/⌘+Alt` 拖动：组件上/已有选中组件只复制已选组件，空白处无选中且非全选时拒绝，全选全部组件时才复制全部；始终保持同一形状图层；单击不拖动无副作用。
- [x] 多图层同时选中、Move 工具本身的 `⌥` 复制、普通 `⌘` 移动不被本次改动回退。
- [x] 选区工具和形状工具下 `Ctrl/⌘+Alt` 复制拖动 + `Shift`：稳定锁定水平或垂直，预览/提交/撤销一致；原有 45° 轮廓和 Move 工具 8 方向测试继续通过。
- [x] 选择与蒙版窗口顶部空白区可拖动应用窗口，且不影响顶部所有控件操作。
- [x] 选区工具条默认收起 `样式/宽度/高度`，`…` 点击展开、再点收起，值保留，主选项栏与浮动选项条都正常。
- [x] 所有新增/调整测试通过；工作树无无关改动混入本任务提交。
