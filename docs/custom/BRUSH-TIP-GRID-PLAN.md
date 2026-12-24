# 计划：Brush Settings › Tip 网格改为「只取笔尖图案 + 图案去重」

- 日期：2026-12-24
- 状态：已实现（2026-12-25，engine-0235 工作树）
- 范围：仅改 `crates/ui-egui` 的 Brush Settings › Tip 网格及其点击行为；`crates/engine` 只暴露一个已有的内容哈希函数
- 不改：预设文件格式、预设数据内容、Brushes 面板 / 预设选择器 / 快捷键 / 工具槽的整套预设切换逻辑

## 1. 目标

把 Brush Settings › Tip 里的缩略图网格从「预设入口」改成「笔尖图案入口」：

1. 点击某个图案时，只把该图案写入当前画笔的 `tip`；不继承所属预设的任何其他参数，也不切换当前预设。
2. 同一图案只显示一个格子；去重只在 UI 网格里做，不删除、不改写预设库里的预设。

## 2. 现状与问题

- 网格在 `crates/ui-egui/src/panels/brush_sections.rs` 的 `tip_grid()`，目前直接遍历 `app.session.tools.presets`，每个预设生成一个格子，所以共用同一笔尖的预设会重复出现。
- 主画笔 lane 点击后，`tip_shape()` 返回预设名，`brush_panel.rs::settings_lane()` 通过 `.inspect(...)` 发 `tools.setBrush {"preset": name}`，整套切换到该预设；这是提交 `86e8e6536e` 的行为：颜色属性、动态、纹理、大小、硬度、角度、圆度、间距等全部来自预设。
- 副画笔 lane 走 `copy_tip == true` 分支，会复制 `tip / triangle / c3_tip_math / size / hardness / angle / roundness / spacing` 八项，同样不是「只取图案」。
- 选中高亮按 `current_preset` 的预设名查找，不是按当前画笔的笔尖图案查找。
- 网格格子下方显示所属预设的 `size` 数字，缩略图也按预设 `size` 缩放并混入预设的硬度/角度/圆度等参数；一旦点击不再继承这些参数，这些数字和缩放就会误导。

本机当前预设包实测：413 个预设中，366 个使用存储位图笔尖，按内容哈希只有 172 个唯一图案（有 194 个重复格子）；其余 47 个是计算圆头（`TipShape::Round`），按下面的图案口径归为 1 个图案。去重后网格为 **173 格**，且不改变任何预设。

## 3. 最终行为约定

### 3.1 什么算「笔尖图案」

「笔尖图案」严格等于 `paint::TipShape` 本身：

| `TipShape` | 图案含义 |
|---|---|
| `Round` | 一个计算圆头图案（不区分硬圆/软圆、角度、圆度、大小） |
| `Sampled(GrayTile)` | 内嵌灰度位图 |
| `Stored(StoredTile)` | 预设库中按内容寻址的位图 |

以下内容属于笔刷参数，不属于图案，点击时**不读取、不复制、不重置**：

- `size`、`hardness`、`angle`、`roundness`、`spacing`
- `flip_x` / `flip_y`、`aliased`、`c3_tip_math`
- 所有动态、散布、纹理、双笔、颜色属性、颜色动态、湿边、混合、颜料、平滑、不透明度、流量等

### 3.2 点击行为

- 主、副两个 lane 统一为同一套逻辑：`b.tip = clicked_pattern.clone()`，只改当前 lane 的 `tip`。
- 唯一例外是**互斥的笔尖模式开关**：应用图案时把 `b.triangle = false`、`b.square = false`。这两个开关会压过 `TipShape` 的渲染（`b.triangle` 为真时采样笔尖也会按三角渲染；`aliased && square` 时按方块渲染），不清掉会导致「点了位图图案却仍显示三角/方块」。这是为了让选中的图案真正生效，不是从预设继承参数。
- 不发送 `tools.setBrush {"preset": ...}`，不再调用 `brush.presets.setCurrent`；改由 `commit_gesture()` 提交最小 `brush` patch（通常只有 `tip`，必要时含上面两个模式位）。
- 不修改 `current_preset`、不改前景色、不触发 `PresetCaptures`（颜色/工具设置/尺寸）。
- 行为与在面板里改任何普通参数一致：如果之后点「用这些设置更新当前画笔」，仍按现有规则覆盖 `current_preset` 指向的预设。
- 副画笔 lane 只改副画笔的 `tip`；主画笔、主画笔颜色属性、`current_preset` 保持不变，副画笔自己的大小/硬度/动态等保持不变。
- 当前笔尖与该图案已经是同一个图案键时直接跳过，不发空命令。

### 3.3 网格显示

- 每个唯一图案一个格子，保留该图案在 `presets` 中**第一次出现**的位置顺序；代表格子的可读名称/悬浮提示用该代表预设名（仅作识别，不表示切换预设）。
- 去掉格子下方的预设 `size` 数字；缩略图统一按固定比例居中显示，只按图案本身绘制（用 `TipShape` + 中性造型参数，不混入代表预设的硬度/角度/圆度/flip）。Tip 面板下方已经有当前画笔的 Size 字段，不会丢失尺寸信息。
- 高亮按 `tip_key(&b.tip)` 与该格子图案键相等来判定，不再按 `current_preset` 名字判定；副画笔 lane 用副画笔的 `tip`。这样当前画笔通过导入、手改参数或复用图案得到同一图案时也能正确高亮。
- 只影响 Tip 网格的行数/内容；Brushes 面板、预设选择器、右键菜单仍完整列出全部 413 个预设。

## 4. 图案键与去重规则

统一使用一个内容键，避免 UI 和预设库各算一套哈希：

- `TipShape::Round` → 常量键 `Round`
- `TipShape::Stored(r)` → `r.key`（预设库写入时由 `preset_store::tip_hash()` 生成的内容哈希）
- `TipShape::Sampled(g)` → 调用同一个 `tip_hash(g)`（宽度 + 高度 + 全部 16 位样本）
- `Stored` 与 `Sampled` 若内容相同会得到同一个键，因此跨「按需加载的库笔尖」和「内嵌采样笔尖」的重复也能合并。

去重实现：

```text
TipPatternEntry { key, pattern: TipShape, label, count }

for preset in presets:
    key = pattern_key(&preset.brush.tip)
    if key 已见:
        count += 1
        continue
    记录 { key, pattern: preset.brush.tip.clone(), label: preset.name.clone(), count: 1 }
```

- 预设顺序决定代表项；同键后续预设只累加 `count`，不进网格。
- 去重结果按 `presets_rev` 缓存到 egui 临时数据（避免每帧对采样位图重新哈希）；缓存同时校验 `presets.len()`，会话命令改变预设时会失效。若测试或外部直接改动 `presets` 且不 bump 版本，可在辅助函数中直接调用纯函数 `dedupe_tip_patterns(&presets)` 验证，不依赖缓存。
- `Stored` 笔尖即使尚未加载完整位图，也直接用 `key` 判定；点击后把 `StoredTile` 克隆到 `tip`，`tools.setBrush` 里的现有 `Session::load_brush_tips()` 会从预设库加载完整位图并验证，加载失败仍按现有 `app.ui.status` 报错，不新增加载路径。

## 5. 代码改动清单

| 文件 | 改动 |
|---|---|
| `crates/engine/src/preset_store.rs` | 将现有 `tip_hash(&GrayTile)` 改为 `pub fn`（算法和输出完全不变），供 UI 生成同一内容键。 |
| `crates/ui-egui/src/panels/brush_sections.rs` | 新增 `pattern_key()`、`TipPatternEntry`、`dedupe_tip_patterns()`；改写 `tip_grid()` 接收去重后的条目并按图案键高亮；新增 `apply_tip_pattern()`（只写 `tip`，清 `triangle` / `square`）；改写 `tip_shape()` 不再按 preset 分支、不再返回预设名；`section_body()` / `section_body_with_canvas()` 去掉 `current: Option<&str>`、`copy_tip: bool` 和 `Option<String>` 返回值；`preset_tip()` 若不再使用则删除（`thumb_scale()` 保留给 Brushes 面板和预设对话框）。 |
| `crates/ui-egui/src/panels/brush_panel.rs` | `settings_lane()` 删除 `.inspect(...)` 里的 `tools.setBrush {"preset": name}`；调用更新后的 `section_body_with_canvas()`；更新注释。主/副 lane 都通过现有 `commit_gesture()` 提交。 |
| `crates/ui-egui/src/panels/brush_panel_tests.rs` | 替换 3 条旧的行为测试，新增去重、高亮、互斥模式清除等用例（见第 6 节）。 |
| `docs/custom/PROJECT.md` | 实现并验证后补一段变更记录（本计划阶段不改）。 |

预计只触及上述 4 个源码/测试文件，不新增依赖、不改 i18n 词典、不做预设迁移。

## 6. 测试与验收

### 6.1 必须更新的现有用例（`brush_panel_tests.rs`）

1. `tip_grid_switches_the_whole_preset_and_resets_color_attributes` → 改为 `tip_grid_only_applies_the_pattern_and_keeps_every_other_setting`：
   - 当前画笔预先设置非默认颜色属性、颜色动态、大小、硬度、角度、圆度、间距、纹理、动态；
   - 点击另一个图案后只产生 1 条 `tools.setBrush`，payload 无 `preset`、无 `brush.presets.setCurrent`；
   - `current_preset`、颜色属性、颜色动态、大小、硬度、角度、圆度、间距等全部保持原值，仅 `tip` 变为目标图案。
2. `tip_grid_applies_the_picked_presets_color_attributes` → 改为验证带特殊颜色属性的同图案预设不会把颜色属性带入，也不会多出一个格子。
3. `secondary_lane_tip_grid_only_changes_the_secondary_tip` → 改为断言副画笔点击后只变 `dualBrush.tip`，副画笔的 `size` 不被预设的 `size` 覆盖；主画笔及 `current_preset` 不变。

### 6.2 新增用例

- **去重**：3 个预设共用同一 `StoredTile.key`，网格只出现 1 个可点击项（代表名称唯一）；2 个内容相同但分别以 `Sampled` / `Stored` 存在的图案只出现 1 个；不同位图（只差 1 个像素）保持 2 个；多个 `Round` 预设合并为 1 个。
- **顺序**：去重后顺序等于各图案第一次在 `presets` 中出现的顺序；代表名称来自第一个预设。
- **高亮**：`current_preset` 指向同图案的第二个预设时，网格仍只高亮该图案格；当前画笔手工换过 `tip` 但 `current_preset` 未变时，高亮跟随 `tip`。
- **互斥模式**：当前 `triangle = true`（或 `aliased && square = true`）时点击位图图案，命令 patch 包含 `tip` 以及被清零的 `triangle`/`square`，且不包含 `size`、`hardness`、`c3TipMath` 等其他字段。
- **不误改预设库**：点击网格前后 `presets` 内容/数量完全相等。
- **无尺寸数字**：新网格不再绘制代表预设的尺寸文字（按控件树/绘制内容断言），缩略图统一尺寸。

### 6.3 验证命令

```powershell
cargo check -p photocraft-ui-egui
cargo test -p photocraft-ui-egui --lib brush_panel::tests::
cargo test -p photocraft-ui-egui --lib brush_preview::tests::
cargo test -p photocraft-engine --lib preset_store::tests::
```

已知本机 `photocraft-engine --lib` 有 3 条既有的非笔刷失败用例，不纳入本次判定；本次只看 `preset_store::tests` 和 UI 的 `brush_panel` / `brush_preview` 结果。

### 6.4 手工验收

1. 用本机 413 个预设启动 PhotoCraft，打开 Brush Settings › Tip：网格从 413 项降为 173 项；同图案不再重复；格子下方无尺寸数字。
2. 把当前画笔设为 Size 50、开启 Color Mode、改几项动态；点击一个原本 Size 298 的图案：Size 仍为 50，Color Mode/动态不变，只有笔尖图案变化，预览条随之更新。
3. 点同一个图案两次：第二次不产生新的命令/撤销步骤。
4. 切到副画笔 lane 点击图案：只换副画笔图案，副画笔大小不变，主画笔不变。
5. 关闭重开预设库文件哈希与修改时间不变（未改写预设）。

## 7. 需要确认的取舍

1. **圆头如何处理**：按「图案 = `TipShape`」的口径，47 个圆头预设（硬圆、软圆、不同角度/圆度）在网格里只显示 1 个 `Round` 格；点击它只把图案设为圆头，当前画笔自己的硬度/角度/圆度继续生效。如果希望硬圆、软圆在网格里分开显示，就必须把硬度/角度/圆度纳入图案键并随点击写入，这会与「禁止继承任何参数」冲突。
2. **去掉尺寸数字**：由于去重后同图案可能对应多个不同尺寸的预设，且点击不再继承尺寸，保留任何一个尺寸数字都会误导；计划移除格子下方的数字，Tip 面板自带的 Size 字段仍显示当前尺寸。
3. **三角/方块开关**：`triangle`、`square` 不随预设复制；但为了让点选的 `Round` 或位图图案能真正显示，需要清除当前画笔已有的这两个互斥模式位。`c3_tip_math` 保留当前画笔原值，不从预设读取。
4. **`current_preset` 保持不变**：点击图案不算切换预设；随后点「更新当前画笔」会覆盖原当前预设，这与改普通参数的行为一致。

确认以上取舍后即可按第 5 节顺序实施。