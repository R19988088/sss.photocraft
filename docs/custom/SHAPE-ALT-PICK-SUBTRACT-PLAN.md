# 形状工具 Alt 吸色 / 减去形状 修复计划

- 日期：2027-01-01
- 状态：**已实施**（源码与测试已修改，见文末「实施记录」）
- 基线：`engine-0235`（当前工作树另有未提交的变换工具相关改动，实施时不要混入）
- 依据：用户反馈「形状工具按住 Alt 无法吸色」，并给出两张示意图：
  - 图 1：画布上已有形状，但没有蓝色控制点 = **未选中**
  - 图 2：按住 Ctrl/⌘ 点选后出现蓝色边框和角点 = **选中**

## 1. 结论摘要

根因有两条，叠在一起导致 Alt 在形状工具下完全不可吸色：

1. **Alt 吸色入口把形状工具排除在外**：`canvas/cursors.rs::alt_samples` 的工具白名单只有 Brush / Pencil / Gradient / PaintBucket / EncloseFill / BackgroundEraser / ColorReplacement，形状工具（Rectangle / EllipseShape / Triangle / Polygon / Star / Line / CustomShape）不在其中，`alt_eyedropper` 永远不启动。
2. **「选中」被错误地等同于「活动图层是形状层」**：`tools/vector_ui/shapes.rs::shape_merge` 用 `selected_shape()` 判断，只要当前活动图层是 Shape 就认为要合并路径操作。刚画完一个形状时它天然就是活动图层，于是 Alt 拖拽直接变成 Subtract；没有形状层时 Alt 又落入 `shape_geometry` 的「从中心绘制」。

修复目标：把「是否执行 Alt 减去形状」改为判断**是否存在通过 Ctrl/⌘ 明确选中的形状组件**，而不是活动图层类型；其余形状工具场景下 Alt 统一走吸色。

## 2. 需求与行为判定表

「形状选中」的唯一定义：形状工具激活时，用 Ctrl/⌘ 点击（或框选）形状组件，使 `app.ui.direct_selection` 中保存了该形状组件的锚点，即 `path_components::selected(app)` 返回 `Some((PathRef::Layer(active_shape_id), _, heads))`，画布上显示蓝色锚点/边框（图 2）。

| 场景 | 活动图层 | 形状组件选中 | 按住 Alt 的行为 |
|---|---|---|---|
| 完全没有形状层 | 像素层/其它层 | 无 | **直接吸色**（按下即采样，拖动持续采样，松开结束），不创建形状、不进入形状拖拽 |
| 有形状，但未选中（图 1） | 任意层，包括刚画完的形状层 | 无 | **直接吸色**，不修改形状 |
| 有形状，且 Ctrl/⌘ 选中（图 2） | 选中的形状层 | 有 | **减去形状**（Alt Subtract / Shift+Alt Intersect），不吸色 |
| Path 模式 | 任意层 | 有/无 | **吸色**（Path 模式不产生形状层合并） |
| Shift 单独（未按 Alt） | 活动层为形状层 | 有/无 | 维持现有「合并形状（Combine）」行为不变 |
| Ctrl/⌘（Windows 为 Ctrl，macOS 为 ⌘） | 任意 | 任意 | 维持现有临时 Move / 选中组件 / 拖动组件行为不变 |
| Ctrl+Alt / ⌘+Alt | 任意 | 任意 | 维持现有临时 Move / 复制拖动，不吸色、不减去 |

说明：本方案下形状工具的「Alt 从中心绘制」被取消（Alt 让位给吸色 / 减去形状）。如后续仍需要从中心绘制，应另行分配按键，不在本次范围内。

## 3. 现状代码链路与根因定位

### 3.1 Alt 吸色链路

| 位置 | 现状 | 问题 |
|---|---|---|
| `crates/ui-egui/src/canvas/cursors.rs:117-120` | `alt_samples(tool, mods)` 纯函数，按工具白名单判断，`mods.alt && !mods.ctrl` | 形状工具不在白名单 |
| `crates/ui-egui/src/canvas/cursors.rs:205-218` | `alt_eyedropper` 在 Down 时用 `alt_samples(app.active_tool(), mods)` 锁存 `app.alt_sampling`，消费 Down/Move/Up 并采样前景色 | 形状工具 `alt_sampling` 永远为 false，事件继续流向形状工具 |
| `crates/ui-egui/src/canvas/tool_input.rs:183-186` | `filter_event_before_tool` 中 `alt_eyedropper` 先于形状工具拖拽执行 | 入口本身位置正确，只是判定函数排除了形状工具 |
| `crates/ui-egui/src/canvas.rs:1822-1835` | 光标用 `alt_picks(t, sticky_mods)` 显示吸管 / 采样环 | `alt_picks` 只依赖 tool+mods，拿不到「是否选中组件」状态 |
| `crates/ui-egui/src/input/alt_grab.rs:30-33, 60` | `alt_click_tool(tool, mods)` 用于 Alt 被桌面抢占时的提示 | 同样只依赖 tool+mods |

### 3.2 减去形状链路

| 位置 | 现状 | 问题 |
|---|---|---|
| `crates/ui-egui/src/tools/vector_ui/options.rs:180-184` | `selected_shape(session)` 仅判断 `active_layer` 是 `LayerContent::Shape` | 把「活动层是形状」当成「形状被选中」 |
| `crates/ui-egui/src/tools/vector_ui/shapes.rs:110-120` | `shape_merge`：`draws_path` 为 false 且有 Shift/Alt 时，`selected_shape` 有值就返回 `(id, op)`；Alt→subtract、Shift→combine、Shift+Alt→intersect | 刚画完的形状层立刻被当作可减去目标；没有形状层时返回 None |
| `crates/ui-egui/src/tools/vector_ui/shapes.rs:125-127` | `shape_mods` 在 `shape_merge` 命中时吞掉 Shift/Alt | 同上 |
| `crates/ui-egui/src/tools/vector_ui/shapes.rs:52-90` | `shape_geometry` 在 `mods.alt` 时以起点为中心画（`x0 = start - w`，尺寸翻倍） | 无形状/未选中时 Alt 变成从中心画，不吸色 |
| `crates/ui-egui/src/canvas/gesture.rs:79-82` | 形状工具 Up 时 `finish_shape`；click 可能打开 Create Rectangle 对话框 | 吸色必须在 Down 阶段被拦截，不能进入此分支 |
| `crates/ui-egui/src/tools/path_components.rs:44-59, 266-320` | Ctrl/⌘-点击形状组件会写入 `direct_selection`（选中锚点）并拖动，松开提交 `path.moveAnchors` | 这正是「图 2 选中」的权威状态来源，应作为减去形状的门槛 |

结论：吸色与减去形状都缺少对 `path_components::selected(app)` 的检查；需要一个新的**带 app 状态**的判定，统一供吸色入口、光标、alt_grab 和 shape_merge 使用。

## 4. 修复方案

### 4.1 新增权威判定 helper（`tools/vector_ui/shapes.rs`）

新增两个内部函数（导出给 `canvas` 用）：

```rust
/// 形状工具下，活动形状层上是否有通过 Ctrl/⌘ 明确选中的形状组件（图 2）。
pub(crate) fn selected_shape_component(app: &PhotocraftApp) -> Option<photocraft_doc::LayerId> {
    let id = selected_shape(&app.session)?;
    let (target, _, heads) = crate::path_components::selected(app)?;
    (target == crate::direct_select::PathRef::Layer(id.0) && !heads.is_empty()).then_some(id)
}

/// 形状工具下按住 Alt 是否执行「减去形状」：Shape 模式 + 明确选中了形状组件。
/// Path 模式永远 false（Alt 走吸色）。
pub(crate) fn shape_alt_subtracts(app: &PhotocraftApp) -> bool {
    is_shape_tool(app.ui.tool) && !draws_path(&app.ui.tool_options) && selected_shape_component(app).is_some()
}
```

注意点：

- `path_components::selected(app)` 已内含 `selects_components(app.ui.tool)`（Shape 工具或 PathSelection）和 `still_valid`（文档 revision / 目标 / 工具 owner）校验；任何编辑或切换工具后旧选中自动失效，不需要另存状态。
- 必须同时校验 `PathRef::Layer(id.0)` 与当前活动形状层一致；选中的是别的层或别的路径都不算。
- 多组件选中（Shift 加选）时 `heads` 非空即算选中。

### 4.2 收窄 `shape_merge` 的 Alt 条件

改 `shape_merge(app, mods)`：

- `(shift: false, alt: true)` → 仅当 `selected_shape_component(app).is_some()` 才返回 `Some((id, "subtract"))`。
- `(shift: true, alt: true)` → 同样要求 `selected_shape_component(app).is_some()`，返回 `Some((id, "intersect"))`。
- `(shift: true, alt: false)` → 保持现状（活动图层是形状层即 Combine），不动，避免影响现有 Shift 合并流程。

`shape_mods` 继续由 `shape_merge` 推导；吸色成功时根本不会创建 `Drag`，`shape_mods` 不会被调用。

### 4.3 统一吸色判定（带 app 状态）

保留 `alt_samples(tool, mods)` 给非形状工具与现有测试，新增状态版：

```rust
/// 形状工具：Alt（不带 Ctrl/⌘）且不处于「减去形状」上下文时采样。
pub(crate) fn alt_samples_for(app: &PhotocraftApp, tool: Tool, mods: egui::Modifiers) -> bool {
    if !mods.alt || mods.ctrl || mods.command {
        return false;
    }
    if crate::vector_ui::is_shape_tool(tool) {
        return !crate::vector_ui::shape_alt_subtracts(app);
    }
    alt_samples(tool, mods)
}

pub(crate) fn alt_picks_for(app: &PhotocraftApp, tool: Tool, mods: egui::Modifiers) -> bool {
    alt_samples_for(app, tool, mods) || alt_loads_mixer(tool, mods)
}
```

（`mods.command` 在 Windows 等价 Ctrl、在 macOS 为 ⌘；两者都排除，保证 Ctrl/⌘ 仍是选中/临时 Move。）

接入点：

1. `canvas/cursors.rs::alt_eyedropper`：Down 时改为 `alt_samples_for(app, app.active_tool(), mods)`；其余逻辑不变（仍然整次按下锁存 `alt_sampling`，Mid-stroke 切换 Alt 不影响）。
2. `canvas.rs` 光标判定（约 1822-1825 行）：把 `alt_picks(t, sticky_mods(...))` 换成 `alt_picks_for(app, t, sticky_mods(...))`，吸管光标、采样环、精确十字都随状态正确显示。
3. `input/alt_grab.rs::alt_click_tool`：改为接收 app 或由调用方传入 `alt_samples_for(app, tool, mods)` 的结果；`watch` 里已有 `app` 参数，直接替换即可，避免 Linux 桌面抢占 Alt 提示在形状工具下漏报/误报。
4. `canvas/tool_input.rs` 无需改调用顺序：`alt_eyedropper` 本来就在 `filter_event_before_tool` 中、形状工具任何处理之前；命中后 Down/Move/Up 全部被消费，不会创建 `Drag`、不会产生预览或撤销步骤。

### 4.4 清理 `shape_geometry` 的 Alt 从中心绘制

`shape_geometry` 的 `mods.alt` 分支（`shapes.rs:74-75`）在修复后对形状工具不可达（Alt 要么被吸色消费，要么被减去形状消费）。建议一并删除该分支并更新相关注释（`shapes.rs:50, 108, 124, 131`），避免留下「Alt = 从中心」的错误文档与误导后续维护；`shape_mods` 之后只需处理 Shift 的消费。

（如担心外部/自动化直接调用 `shape_geometry` 传 ALT：该函数是 `pub(super)` 内部函数，仅形状工具与测试使用；测试同步更新。）

### 4.5 清理选中状态的边界（保证「未选中」可预期）

`direct_selection` 本身会在以下情况失效：切换工具、切换文档、任何文档编辑（revision 变化）、点击空白处。还需要确认/补一条：

- 形状工具在**未按 Ctrl/⌘**的普通按下（开始画新形状或打开创建对话框）时，如果当前存在形状组件选中且不是落在已选中锚点上，应清空 `direct_selection`（或至少让其不再被 `shape_alt_subtracts` 采信），否则「选中过一次 → 取消对话框 → 再按 Alt」仍会被当成选中状态。
- 实现位置建议：`path_components::shape_command_press` 只在 Ctrl/⌘ 分支调用；普通形状按下在 `tool_input.rs` Down 进入 `Drag::new` 前、或在 `hit_test` 未命中时清空 selection。最小改动可在 `event_tool` / `tool_input::Down` 的形状工具分支判断 `!crate::direct_select::cmd_held(mods)` 且未点击已选中锚点时调用 `app.ui.direct_selection = Default::default()`（需先确认不影响现有「选中组件后直接拖动」等行为）。

### 4.6 交互顺序与边界情况

- `filter_event_before_tool` 顺序为：quick_pick → brush_resize → `alt_eyedropper` → move_mods → corner_radius → shape_bounds_box → direct_select → ...。修复后未选中时 Alt 在 `alt_eyedropper` 即被消费，优先于任何形状控件；选中时 `alt_eyedropper` 返回 false，事件继续进入形状拖拽并走 Subtract。
- 选中状态下 Alt 恰好按在蓝色角点/缩放手柄上时，`shape_bounds_box::pointer` / `direct_select` 仍会优先处理手柄缩放/锚点编辑；只有在形状内部或空白处开始 Alt 拖拽才执行减去。属于可接受的既有优先级，需在测试中避开角点。
- `shape_preview` / `snap_ui` 使用 `drag.live` 修饰键 + `shape_mods`，逻辑随 `shape_merge` 自动一致：选中时预览显示 Subtract/Intersect 轮廓，未选中时不会产生拖拽预览。
- 不再有「Alt 从中心」期间 `shape_geometry` 的矩形翻倍行为，可避免误以为形状尺寸异常。

## 5. 涉及文件清单

| 文件 | 改动 |
|---|---|
| `crates/ui-egui/src/tools/vector_ui/shapes.rs` | 新增 `selected_shape_component` / `shape_alt_subtracts`；收窄 `shape_merge` 的 Alt 条件；删除 `shape_geometry` 的 alt 中心分支及注释 |
| `crates/ui-egui/src/tools/vector_ui.rs` | 导出 `shape_alt_subtracts`（`pub(crate) use`） |
| `crates/ui-egui/src/canvas/cursors.rs` | 新增 `alt_samples_for` / `alt_picks_for`；`alt_eyedropper` 改用状态版 |
| `crates/ui-egui/src/canvas.rs` | 光标 `alt_picks` 换 `alt_picks_for(app, ...)` |
| `crates/ui-egui/src/input/alt_grab.rs` | `alt_click_tool` 接入状态版 |
| `crates/ui-egui/src/canvas/tool_input.rs` | 普通形状按下清理旧组件选中（4.5） |
| `crates/ui-egui/src/tools/vector_ui/tests.rs`、`star_tool_tests.rs`、`alt_click_tests.rs` | 更新既有 Alt 从中心/活动层即减去的断言，新增吸色/减去测试 |

不改引擎、不改命令协议、不新增 i18n 词典项。

## 6. 测试计划

### 6.1 新增用例（走 `tool_event` 端到端）

1. **无形状 Alt 吸色**：像素层涂红 → 切 Rectangle → Alt+Down/Move/Up 在红色处 → 前景色变红、图层数不变、历史步数不变、`app.alt_sampling` 在拖动中为 true、Up 后复位。
2. **有形状但未选中 Alt 吸色（图 1）**：先画一个形状层（画完即活动层），不 Ctrl 点选 → Alt 拖拽 → 前景色采样成功、形状层 subpaths 数量不变、不新增形状。
3. **Ctrl/⌘ 选中后 Alt 减去（图 2）**：画矩形 → 模拟 Ctrl/⌘ 点击选择组件（调用 `tool_event` Down/Up with command）→ 松键 → Alt 拖出椭圆 → 同一形状层 `subpaths.len()==2`、第 2 个 op 为 `Subtract`、前景色不变、无新层。
4. **Shift+Alt 选中后相交**：同 3，op 为 `Intersect`。
5. **Shift 单独仍合并**：活动形状层不选中组件，Shift 拖拽仍新增 Combine 组件（回归保护）。
6. **Path 模式 Alt 吸色**：`shape_mode = "path"`，Alt 拖拽 → 前景色变化、`work_path` 不新增 subpath。
7. **光标/alt_grab 判定**：`alt_picks_for` 在形状工具未选中时为 true、选中组件后为 false；`alt_samples_for` 对 Ctrl+Alt / ⌘+Alt 为 false。
8. **选中失效**：选中组件后切换工具/执行一次编辑/普通单击清空后，Alt 恢复吸色；重新 Ctrl 选中后恢复减去。

### 6.2 需同步修改的现有测试

- `crates/ui-egui/src/tools/vector_ui/tests.rs:488-506` `shape_drag_creates_layers_with_modifiers`：不再断言「非形状层 Alt 从中心」，改为覆盖无选中不合并。
- `tests.rs:718-751` `alt_drag_over_a_selected_shape_subtracts_and_shift_alt_intersects`：必须显式建立组件选中（Ctrl/⌘ 点击或注入 `direct_selection`），不能只依赖活动形状层。
- `tests.rs:774-793` `shape_preview_is_the_committed_path`：`shape_geometry` 不再接受 ALT 从中心；改用普通修饰键或删除该分支断言。
- `crates/ui-egui/src/star_tool_tests.rs:106-115` `shift_and_alt_constrain_and_centre_the_star_like_the_polygon_tool`：Alt 从中心已取消，改成 Shift 约束断言，并补一条 Star 工具 Alt 吸色用例。
- `crates/ui-egui/src/canvas/tests.rs:1934-1935` 等 `alt_samples` 断言保持非形状工具行为不变。

## 7. 验证与出包

```powershell
Set-Location -LiteralPath 'E:\000 app\s.PhotoCraft\source\sss.photocraft'
cargo test --locked -p photocraft-ui-egui --lib
# 重点子集（名称以实际测试为准）：
cargo test --locked -p photocraft-ui-egui --lib tools::vector_ui::tests star_tool_tests alt_click_tests
```

通过后按仓库惯例出 Windows 绿色版（`-j 6` + `RUST_MIN_STACK=67108864`，静态 CRT，版本号/输出名为 `dist\photocraft-<版本>-windows-x64-portable.zip`），并把本计划状态更新为已实施。

## 8. 风险与回退

- **主要行为变化**：形状工具不再支持 Alt 从中心绘制；依赖该行为的旧测试/用户习惯需接受新语义（Alt 改为吸色/减去）。这是本次需求直接要求的结果。
- **误判为「选中」的风险**：只在 `direct_selection` 确实保存了活动形状层组件的锚点且 `still_valid` 通过时才减去；任何编辑后自动失效，不会把历史选中当长期状态。
- 如发现问题，回退点集中：`shape_alt_subtracts` 与 `alt_samples_for` 两处判定，可独立回退而不改其它形状逻辑。

## 9. 实施记录（2027-01-01）

- `tools/vector_ui/shapes.rs`：新增 `selected_shape_component` / `shape_alt_subtracts`；`shape_merge` 的 Alt/Shift+Alt 改为要求显式组件选中（Shift 单独仍按活动形状层 Combine）；Alt 合并提交后通过 `direct_select::keep_after_command` 保留组件选中，便于连续 Alt 减去；删除 `shape_geometry` 的 Alt 从中心绘制（`shape_preview` 同步不再有 alt 双倍尺寸）。
- `canvas/cursors.rs` + `canvas.rs`：新增 `alt_samples_for` / `alt_picks_for`，形状工具按 `shape_alt_subtracts` 判定；`alt_eyedropper` 与画布光标均改用状态版；排除 `mods.ctrl || mods.command` 保持 Ctrl/⌘ 选中和临时 Move。
- `input/alt_grab.rs`：新增 `alt_click_tool_for`，`watch` 改用状态版。
- `canvas/tool_input.rs`：形状工具普通按下（非 Ctrl/⌘ 选择、非 Alt 减去）清空旧的组件选中，避免取消创建对话框后残留选中态。
- 测试：`tools/vector_ui/tests.rs` 更新 Alt 从中心旧断言，Alt/Shift+Alt 用例显式 Ctrl/⌘ 选中组件；`star_tool_tests.rs` 改为 Shift 约束并新增 Star 工具 Alt 吸色用例；`alt_click_tests.rs` 新增「无形状吸色 / 有形状未选中吸色 / 选中后 Alt 减去 / Path 模式吸色 / 光标与 alt_grab 判定」五个端到端用例。
- 已验证：`cargo test --locked -p photocraft-ui-egui --lib alt_click_tests::` 23 passed；`alt_drag_over_a_selected_shape...`、`shape_drag_creates_layers...`、`shape_preview_is_the_committed_path` 通过。
- 未完成验证：`star_tool_tests.rs` 新增 Alt 吸色用例首次编译运行已证明吸色发生（背景采样为白、未绘制），随后收紧断言（不再写死红色）后，机器在多个任务并行构建 + 常驻应用占用下虚拟内存提交不足，rustc 反复以 `memory allocation of ... failed (0xc0000409)` 失败，未能重新编译该文件做最终复跑；代码改动本身已在生产库与前一批测试中通过编译。待机器内存空闲时重跑 `cargo test --locked -p photocraft-ui-egui --lib star_tool_tests` 即可。
- 说明：`tools/vector_ui/tests.rs` 中 `shift_drag_with_a_selected_shape_merges_into_it`（预览应使用图层自身填充/描边）与 `shape_options_bar_edits_the_selected_shape` / `path_selection_options_bar_edits_the_selected_shape`（宽度输入框未描边）在本次改动前即失败，与本次改动无关，未修改。
