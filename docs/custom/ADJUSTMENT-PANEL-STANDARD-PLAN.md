# 调整图层 / 滤镜面板数值行标准化计划

- 状态：**待确认，仅方案，未改代码**
- 基准：`engine-0235` @ `45c6fe95f3`（工作区另有未提交改动，与本计划无关；执行时不要混入）
- 依据截图：左图 = 目标样式（线条强化属性面板：无独立滑条、行距均匀、字段成列、单标题 + 右侧 ×）；右图 = 现状（红框标出要删除的独立滑条、「显示调整」开关，以及要合并的双层头部「属性」标签栏 + 重复类型文字）

## 1. 目标

把右侧「属性」面板中的**所有调整图层编辑器**和所有**滤镜面板**的参数行统一成同一种单行布局：

- 标签在左，数值框在右；**删除所有独立线性滑条行**（`slider_row*` / 裸 `widgets::slider`）
- 数值框全部复用 app 现有的 `widgets::value_field` 实现，不另写拖拽/点击逻辑
- 百分比字段按现有规范显示（不打印 `%`，数字下方画短线；±100 范围内取整）
- 尺寸与间距统一：行高 24、行距 4（行顶到行顶 28）、数值框 74×24 右对齐、右侧长控件 150×24、整宽按钮贴内容边缘
- 调整图层属性面板删除重复的「显示调整」开关（可见性由图层面板眼睛负责，`layer.setProps` 行为不变）
- **标题只保留一个**：属性面板只留一行标题（类型图标 + 图层名，如「线条强化 1」）；去掉标题右侧重复的类型文字（「线条强化」），也去掉显示调整图层时浮卡上方单独的「属性 | 调整」标签栏；标题行最右侧改为「×」关闭按钮（补充参考图左图，红框标出右图要替换掉的两行头部）
- 所有改动落在一条代码路径上：属性面板与 Image › Adjustments 对话框共用同一套编辑器（见第 8 节确认项 1）

## 2. App 现有规范盘点（直接复用，不重复实现）

### 2.1 数值框：`widgets::fields::value_field`

`widgets/fields.rs` 是所有数值框的唯一实现。`value_field` / `value_field_in` 的既有规范：

| 项目 | 规范 | 出处 |
|---|---|---|
| 尺寸 | 高 `VALUE_FIELD_H = 24.0`；圆角 `radius_sm`，填充 `t.field`，1px `t.field_border`；等宽数字 12pt | `fields.rs:118`、`value_field_in` |
| 单击 | 只「上膛」不进入编辑；单击框内左/右 1/4 区步进 `±1`（百分比字段 `±1%`）；中间 1/2 不步进；框左右各 3pt 外扩热区同样 `±1` | `fields.rs:304-333`、`FIELD_STEP_PAD` |
| 双击 | 0.6s 内第二击（测试环境 8 帧内）进入文本编辑；单击后再拖不改这一行为 | `fields.rs:646-666` |
| 拖拽 | scrub，速度 `0.5/px`；小范围（跨度 ≤10）或显式 `decimals` 时 fine 步长 `0.01`；先对齐步进网格再加步长，4 位小数收尾，clamp 到范围 | `fields.rs:152-157, 594` |
| 键盘 | ↑/↓ 步进 1 个单位；Shift ×10；Ctrl/Cmd ÷10（下限 0.01） | `fields.rs:717` |
| 滚轮 | 悬停或聚焦时步进，规则同键盘 | `value_field_in` 内 `step` |
| 标签划拨 | label 用 `scrub_label_within` 绑定为 scrubby caption，拖标签=拖数值；label 同时作为无障碍名（`labelled_by`） | `fields.rs:342-369`、`slider.rs:258` |
| 事件传播 | 把标签/字段的 `DRAG_STARTED / DRAGGED / DRAG_STOPPED` 合并进返回的 `Response`；`Edit::of` 据此做到「拖拽中预览、松手一个历史步骤」 | `slider.rs:278-286`、`adjust_editors.rs:120-122` |
| 文本输入 | 支持算式、Tab 链（`field_tab.rs`）、Esc/点击空白/Tab 回滚未提交输入 | `fields.rs:535-644`、`field_tab.rs` |
| 精度规则 | 显式 `decimals: Some(d)` → 固定 d 位；`None` 且字段为 `%` 且范围在 [-100,100] → 0 位整数；`None` 且 fine（跨度 ≤10）→ 2 位；其余 → 0 位 | `fields.rs:551-564` |
| 百分比显示 | 不打印 `%`；数字下方画居中圆角短线：宽 `clamp(rect.width()*0.34, 10, 20)`、高 `1.5`、中心 y = `rect.bottom() - 3.5`、填充 `t.card_border` | `fields.rs:370-376` |
| 非百分比单位 | `°`、`px`、`mm` 等单位照常打印在数字后，不画底线 | `fields.rs` units |
| 无障碍角色 | `DragValue` → `Role::SpinButton`（不是 `Slider`） | 现有测试查询方式 |

结论：**拖拽、点击、双击、百分比显示都不需要新写**；本次工作是把所有参数行接到 `value_field_in`，并统一行布局与间距。

### 2.2 行布局 / 间距 / 尺寸规范

| 项目 | 值 / 规则 | 出处 |
|---|---|---|
| 数值框高度 | 24.0 | `widgets/fields.rs:118` |
| 行间距 | `theme::ROW_GAP = 4.0` | `theme.rs:1136` |
| 全局 `item_spacing` | `(8.0, 6.0)` | `theme.rs:1086` |
| Pro 停靠面板体内 | `item_spacing.y = 0.0` | `panels/panel_docking.rs:1915` |
| 面板体内边距 | Pro `same(8)`；Studio `左右 8 / 上 6 / 下 10` | `widgets/panel.rs:53-55` |
| 浮动 Properties 卡片 | 宽 320、inner margin 14 → 内容宽 292 | `panels/properties.rs:21-36` |
| 标题行 | 高 24；图标 `left+10`，层名 `name_x = left + 26` | `panels/props_layout.rs:57-77`、`SECTION_H=24` |
| 单列数值行（现状） | 标签 + 74 宽数值框同一行；下一行是 18 高滑块；行尾 `add_space(4.0)`；整行约 50~52pt | `widgets/slider.rs:240-289` |
| 字段右缘 | 必须贴齐面板内容的右缘（既有几何测试） | `panels/props_layout/tests.rs:168-196` |
| 行高/行距基准 | 行高 24；行中心差不小于 `24 + ROW_GAP - 0.5` | `panels/props_layout/tests.rs:200-217` |

**现状问题（右图）**：

1. 每个滑条行 ≈ 24（标签+数值框）+ 6/0（item spacing）+ 18（滑块）+ 4（尾部空隙）≈ 50~52pt；线条强化 6 行就占约 310pt，窄 dock 里必然滚动。
2. 行距依赖宿主 `item_spacing`（Pro=0、Studio=6、对话框=6），同一编辑器在不同宿主里密度不一致。
3. 长控件未对齐：`line_art.rs` 的「混合模式」下拉是 `150.0` 宽但接在标签后面（不靠右）；「线条颜色」是内联小色块（见右图红框附近），与左图「右对齐 150×24 色条」不符。
4. 其他编辑器字段宽度不统一：Gradient Map `Location` 70，Curves Input/Output 52，Levels 三等分 `min(70, …)`；标签没有划拨和 `labelled_by`。
5. `panels/properties.rs:97-101` 的「Adjustment visible」开关与图层面板眼睛重复，占一行、且被截图红框标掉。
6. 面板头部重复：`props_layout::header`（`props_layout.rs:57-77`）左侧画层名「线条强化 1」，右侧又画一遍类型文字「线条强化」（`kind_label`）；Studio 浮动卡片（`properties.rs:37-68`）在它上面还有一排「属性 | 调整」标签栏和「—」隐藏按钮。两行头部加重复文字占空间，且没有参考图那样的关闭「×」。

## 3. 方案设计

### 3.1 新增统一数值行组件（追加，不替换旧滑条组件）

在 `crates/ui-egui/src/widgets/` 新增 `value_row`（放 `slider.rs` 旁或独立 `value_row.rs`，建议独立文件 + 从 `widgets.rs` 导出）：

```rust
pub fn value_row(ui: &mut Ui, label: &str, value: &mut f32, range: RangeInclusive<f32>, suffix: &str) -> Response;
pub fn value_row_prec(ui: &mut Ui, label: &str, value: &mut f32, range: RangeInclusive<f32>, suffix: &str, decimals: Option<u32>) -> Response;
```

实现要求：

- 内部只调用 `value_field_in(ui, value, range, suffix, 74.0, 0.0, FieldOpts { decimals, step_from_decimals: decimals.is_some(), ..Default::default() }, None)`；**不写任何新的点击/拖拽代码**。
- 一行精确占 `VALUE_FIELD_H`（24）：`allocate_ui_with_layout(vec2(ui.available_width(), VALUE_FIELD_H), left_to_right center)`，右对齐放 74 宽数值框（等价于 `slider_row_prec` 的标签行，但没有滑块）。
- 标签：`RichText::new(tl!(label)).color(t.text_dim)`，过长截断（hover 显示全称），通过 `scrub_label_within(ui, &l, f32::INFINITY)` 划拨数值，并把 label id 交给 `value_field_in` 作为 `labelled_by` / scrub 关联（与旧滑条行行为一致）。
- 返回值：`mark_changed` + 合并 `DRAG_STARTED | DRAGGED | DRAG_STOPPED`，使现有 `Edit::of(&r)`、历史合并（`properties_coalesce`）、LineArt 厚度「拖拽中只动行内显示、松手才提交」逻辑无需重写。
- 间距自控：`value_row` 结束处统一 `add_space(theme::ROW_GAP)`；调用方的编辑区用一个 scoped ui 把 `item_spacing.y = 0.0`（Pro/Studio/对话框都一致），组与组之间用 `8.0`。这样不再出现 Pro 与 Studio 行距不同。
- 行内标签左缩进：按左图对齐层名，默认 `26.0`（`props_layout::header` 的 `name_x`）；对话框内无标题行，缩进为 0。用一个常量/参数控制，不在每处手写。

配套两个长控件行 helper（同样 24 高、行尾 `ROW_GAP`）：

- `field_row(ui, label, width, |ui| { ... })`：标签在左、控件在右并按 `width` 靠右对齐（用于下拉框、色块等）。
- `color_field(ui, label, rgb, picker_title)`：右对齐 150×24 色条（圆角 `radius_sm`、`field_border` 描边），替代内联小色块；返回值沿用 color_button 的 `Edit` 语义（预览中不 commit）。

### 3.2 数值框交互规则（统一后）

| 操作 | 行为 |
|---|---|
| 单击框左/右 1/4 | 减/加 1 步（百分比 ±1%；小范围字段按 0.01） |
| 单击中间 1/2 | 仅上膛，不进入文字编辑 |
| 双击（0.6s 内两击） | 进入文本编辑（**不再把值清零**） |
| 按住拖动（框或标签） | scrub，实时预览；松手提交一个历史步骤 |
| ↑ / ↓（聚焦时） | ±1 步；Shift ×10；Ctrl/Cmd ÷10 |
| 滚轮悬停 | 同 ↑/↓（面板与对话框一致，不再出现「对话框滚轮可用、面板不可用」） |
| Reset | 面板底部「重置为默认值」整宽按钮；Color Balance 仍走两步会话 Reset；对话框用 Cancel/Reset 既有入口 |

### 3.3 百分比与精度规范

- 行单位传 `"%"` 时自动得到：不显示 `%`、底部短线、范围在 [-100,100] 内取整。
- 超出 ±100 的百分比字段（LineArt Intensity 0..300、Black & White -200..300、Channel Mixer -200..200）依旧画短线；数字按 0 位整数显示（与现有 `value_field` 规则一致）。
- 显式小数字段保持原精度：Exposure 2 位、Offset 4 位、Thickness 1 位（单位 `" px"`，走文字后缀不进百分比规则）、Gamma/Levels 小范围按 fine 2 位。
- 存储舍入沿用 `basic::row_value(x, min, max, decimals)`，不在控件层另行取整。
- 审查发现的「语义是百分比但单位为空」的字段（不在本次强制改，列第 8 节确认项）：
  - Halftone：Brightness `-100..100 ""`、Contrast `-100..100 ""`（其余 6 行已是 `%`）
  - Camera Raw：绝大多数 ±100 / 0..100 行当前单位 `""`
  - Filter Gallery：Range 行当前单位 `""`

### 3.4 属性面板标题栏规范（补充需求）

目标：调整图层的属性面板顶部**只保留一行标题**，与补充参考图左图一致。

| 项目 | 规范 |
|---|---|
| 结构 | 单行高 24：左为调整类型图标（沿用 `props_layout::header` 的图标位：`left + 10`，20×20 热区）+ 图层名（沿用 `name_x = left + 26`，12.5 medium，过长截断省略）；最右为「×」关闭按钮 |
| 去掉的内容 | ① 标题右侧重复的类型文字（`kind_label(layer)`，如「线条强化」）在调整图层属性面板不再绘制；② Studio 浮动卡片在显示调整图层属性时不再绘制「属性 \| 调整」标签栏行和「—」隐藏按钮（`properties.rs:37-68` 两层头部合并成这一行） |
| 关闭「×」 | 24×24 点击区（图标 14，颜色 `t.text_dim`，悬停 `t.text`），右缘贴内容右缘；tooltip/无障碍名复用既有 `tl!("Close Panel")`（「关闭面板」，35 个 locale 已有，不新增文案）；点击执行既有隐藏/关闭动作 `panel_docking::hide_panel(app, "properties")`（Pro 停靠）或 `app.ui.panels.properties = false`（Studio 浮卡）。只关面板，不删层、不改选区、不写历史 |
| 间距 | 标题行高 24；标题与下方内容之间沿用调整层分支现状：`add_space(4)` → `hairline` → `add_space(6)`（浮卡内为 6 → hairline → 8）；其下第一行内容（剪贴复选框）与标题左缘 0 缩进，编辑器行标签缩进 26 |
| 可访问性 | 可见文字只出现一次（「线条强化 1」）；标题节点的无障碍名保留既有 `"{层名} — {类型}"` 形式，避免破坏读屏/既有自动化查询；「×」按钮作为独立按钮暴露 `Close Panel` |
| 浮卡拖拽 | 浮卡原来靠标签栏拖动（`properties.rs:48-54` 的 `title` 热区）和双击折叠；合并成单标题行后，该行的空白区域（名字右侧到 × 左侧）接管拖动热区，× 保持点击不参与拖动 |
| 适用范围 | 只用于**调整图层**的 Properties 头部；其他图层类型（文字、形状、像素等）的 `props_layout::header` 仍保持现状（右侧类型文字保留）；滤镜对话框自带的窗口关闭按钮不变 |
| 切换入口 | 调整图层状态下浮卡不再显示标签栏；「调整」网格仍可经 Window › Adjustments 打开，`Window › Properties`（`window.panel.properties`）仍能切回属性页；停靠模式下标签栏属于 dock 外框，是否保留由确认项 7 决定 |

代码落点：

- `panels/props_layout.rs:57-77`：把 `header` 拆出可配置的行实现（例如 `header_row(ui, layer, show_kind, close_tip: Option<&str>) -> Option<Response>`），调整层调用时 `show_kind = false` 并绘制右侧 ×；其他调用点（`properties.rs:166/178/195` 非调整分支）保持原参数不变。
- `panels/properties.rs:195` 处对 `LayerContent::Adjustment(_)` 改用单标题行（头部只由 `properties_body_inner` 画一次）并收集「关闭」动作，绘制结束后再调用 `panel_docking::hide_panel(app, "properties")`（停靠）或 `app.ui.panels.properties = false`（Studio 浮卡），避免在 dock body 绘制内重入 dock。
- `panels/properties.rs:37-68`：当 `st.active_layer` 是调整图层且当前是 Properties 页时，浮卡跳过标签栏/「—」/`add_space(6)+hairline` 组合，让 `properties_body` 里的单标题行直接充当卡片标题（不重复画第二个标题），卡片原 `title` 拖动热区改注册到该标题行名字与 × 之间的空白区，再走原有 `add_space(6) → hairline → add_space(8)` 进入编辑器；其他状态（非调整层、调整网格页）保持标签栏不变。
- i18n：不新增 key，复用现有 `Close Panel` / `Hide Properties`。

## 4. 调整图层改造清单（20 种，15 种含滑条共 55 行）

| 类型 | 文件 | 现有滑条行 | 改造 | 保留（不是「独立滑条」） |
|---|---|---|---|---|
| Brightness/Contrast | `basic.rs:53` | Brightness -150..150、Contrast -50..100（legacy -100..100） | 2 行 → `value_row`（整数） | Use Legacy 复选框 |
| Exposure | `adjust_editors.rs:167` | Exposure -20..20（2 位）、Offset -0.5..0.5（4 位）、Gamma 0.01..9.99 | 3 行 → `value_row_prec` | — |
| Vibrance | `adjust_editors.rs:176` | Vibrance、Saturation（±100 %） | 2 行 → `value_row` | — |
| Hue/Saturation | `hue_saturation.rs:121` | Hue（°）、Saturation（%）、Lightness（%）（主/子范围各 3 行） | 3 行 → `value_row` | Range 下拉、Colorize、底部光谱条与范围手柄条（视觉编辑器，保留） |
| Color Balance | `basic.rs:115` | Cyan·Red / Magenta·Green / Yellow·Blue（±100） | 3 行 → `value_row` | Tone 单选、Preserve Luminosity、两步 Reset；**去掉动态渐变轨道** |
| Black & White | `basic.rs:158` | 6 个色相范围行（-200..300 %） | 6 行 → `value_row`（% 线、整数） | Tint 复选/色块/Default；去掉渐变轨道 |
| Photo Filter | `basic.rs:201` | Density 0..100 % | 1 行 → `value_row`；Filter/Color 行色块用 `color_field` | 单选项、Preserve Luminosity |
| Channel Mixer | `basic.rs:247` | Red/Green/Blue、Constant（±200 %） | 4 行 → `value_row`（% 线、整数） | Output Channel 下拉、Total 读数、Monochrome；去掉渐变轨道 |
| Posterize | `adjust_editors.rs:182` | Levels 2..255 | 1 行 → `value_row` | — |
| Threshold | `basic.rs:71` | Threshold Level 1..255 | 1 行 → `value_row` | 直方图 + 阈值线 |
| Gradient Map | `gradient_map.rs:170` | 无滑条 | `Location` 改标准 `value_row`（74 宽、右对齐、行距 4）；停止点色块用 `color_field`（150×24） | 渐变条、停止点拖拽/删除、Add Stop、Preset 菜单 |
| Selective Color | `selective_color.rs:29` | Cyan/Magenta/Yellow/Black（±100 %） | 4 行 → `value_row` | Colors 下拉、Relative/Absolute 单选 |
| Halftone | `halftone.rs:12` | Screen Size（px）、Screen Angle（°）、Dot Gain（%）、Brightness/Contrast（-100..100 ""）、Roughness、White Strength、Black Strength（%）共 8 行 | 8 行 → `value_row`；Brightness/Contrast 是否标 `%` 见确认项 5 | Shape / Screen 下拉、Preserve White |
| CMYK Screen Print | `cmyk_screen.rs:7` | Dot Size（px）、Screen Angle（°）、C/M/Y/K（±100 %） | 6 行 → `value_row` | — |
| Line Art（线条强化） | `line_art.rs:22` | Intensity 0..300 %、Sharpness 0..100 %、Thickness（px, 1 位）、Shadows/Midtones/Highlights 0..100 % 共 6 行 | 6 行 → `value_row`；Thickness 用 `value_row_prec(..., Some(1))`；**保留「拖拽只更新行内待定值，松手才写 params/重建场」** | Blend 下拉（150 宽右对齐）、Line Color 色条（150×24）、Clip 复选；**删除「显示调整」** |
| Chromatic Aberration | `chromatic_aberration.rs:8` | Strength、Edge Sharpen、Angle、Corner Boost、Dynamic Blur 共 5 行 | 5 行 → `value_row` | — |
| Levels | `levels.rs:73` | 无滑条行 | 像素字段保持 3 联/2 联布局，仅统一 `value_field` 的规范尺寸、行距与右对齐基准；补齐 accessible name | 直方图、输入/输出黑场灰场白场手柄轨道、Auto、通道选择、吸管 |
| Curves | `curves.rs:469` | 无滑条行 | Input/Output 成对行统一 `value_field`、行距；宽度按现有 2 联布局取统一值（优先 74，放不下再 64，由几何测试锁定） | 曲线图、铅笔、吸管、通道下拉、预设 |
| Color Lookup | `panels/adjust_ui.rs:109` | 无滑条行 | 仅间距审计（不改控件） | 下拉/文件/OK 等 |
| Invert | `session.rs:89` | 无 | 仅提示文案 | — |

**属性面板壳层（`panels/properties.rs:86-110`）**：

- 保留：`Clip to layer below` 复选、编辑器本体、`Reset to defaults` 整宽按钮。
- 删除：`Adjustment visible` 开关（`properties.rs:97-101`）及其中间 6pt 空隙；文案 key 暂留 i18n 表，不在本次清理 35 个 locale。
- 标题：按 3.4 改为单行「图标 + 层名 + ×」，删除右侧重复类型文字；Studio 浮卡同状态下删除「属性 | 调整」标签栏行与「—」按钮。
- 间距（Pro/Studio 一致）：标题行 24 → 4 → hairline → 6 → Clip 行（24）→ **8** → 编辑器行（行距 4）→ **8** → Reset 按钮；浮卡内部沿用 6 → hairline → 8；Reset 保持 `ui.available_width()` 整宽、圆角、24+ 高（现状 `secondary_button` 已是整宽）。
- 预期高度：LineArt 6 行从约 6×52≈312 降到 6×24 + 5×4 = 164，窄 dock 不再滚动。

## 5. 滤镜面板改造清单

| 面板 / 文件 | 现状 | 改造 | 保留 / 注意 |
|---|---|---|---|
| 通用滤镜参数区 `filter_dialog.rs:1021-1083` | Range 三分支：角度盘 / 对数滑条（`uses_logarithmic_slider`：min>0 且 max/min>500）→ 标签+74 字段+裸 slider / 默认 `slider_row_with`（带双击重置） | 删除后两个分支的滑条：统一 `value_row_prec`；保留 `uses_angle_dial` 角度盘分支；保留 10/100 舍入与 `px`/`°`/`%` 单位推断；删除 `RowGestures { reset }` | 角度盘 `angle_dial_row` 属于圆形表盘+度数框，不是线性滑条，保留；Choice/Bool/颜色等行不动 |
| 径向模糊中心 `filter_dialog/zoom_center.rs:21-48` | Center X/Center Y 两行 0..1 small-range 滑条 + 拖拽示意图 | 两行 → `value_row`（fine 0.01/2 位）；示意图点击/拖拽与字段双向同步逻辑不变 | 示意图自身仍保留可拖拽与坐标更新 |
| 滤镜库 `gallery_ui.rs:797-807` | Range 参数 `slider_row(..., "", None)` 取整 | → `value_row` 并沿用 `v.round()` | 左侧滤镜列表/缩略图/预览不动 |
| Camera Raw `camera_raw_ui/controls.rs:117-139` 及全文件 | 约 52 处 `row/slider/tone_row/wheel` 调用点（循环展开后 100+ 行）；双击滑条归零；Alt 拖滑条显示区域溢出 | 只改 `row/slider/tone_row/wheel` 四个中心 helper：`slider_row` → `value_row`；保留 `dirty` 标记；Alt 溢出改为 `r.dragged() && alt`（字段拖拽同样返回 dragged）；去掉双击归零（数值框双击=文本编辑） | 渐变轨道（色温/色调/彩色混合器）随滑条消失；曲线编辑器、色轮示意图、Before(Y)、Save/Load Settings 保留 |
| Liquify `liquify_ui.rs:1160-1216` | Size/Density/Pressure/Rate/Reconstruct Amount/Backdrop Opacity 共 6 行 | → `value_row`；注意 Size 1..3000 整数、Opacity 无 % | 画布推拉、重建按钮、冻结蒙版等不动 |
| 模糊画廊 Pin `blur_pins.rs:397-417` | 选中 Pin 的 Blur（px）或 Blur Angle（°）1 行动态行 | → `value_row`（px 整数 / ° 整数） | 画布 Pin 拖拽、环/带手柄、hint 不动 |
| Wide Angle `wide_angle_ui.rs:384-419` | Scale 50..150 %、Focal Length 0..200 mm、Crop Factor 0.1..10 共 3 行 | → `value_row`（Scale %、Focal Length `"mm"`、Crop Factor 2 位） | 相机示意图、约束列表、预览不动 |
| Content-Aware Fill `caf_ui/view.rs:129` | Opacity 0..100 % | → `value_row` | 采样区域/输出设置不动 |
| Smart Filter Blending `smart_filter_dialog.rs:153-169` | Opacity 0..100 % | → `value_row` | Mode 下拉、Dissolve 提示、Preview、缩略视图不动 |

**明确不在本次范围**（继续用 `slider_row*` / `slider_line`，不受新组件影响）：

- 图层样式 `layer_style.rs`、选择并遮住 `select_mask_ui.rs`、色彩范围 `color_range_ui.rs`、导出 `export_dialog.rs`、颜色面板 `color_panel_ui.rs`、蒙版属性 `mask_props_ui.rs`、画笔/形状/文字等工具选项、导航器、图层 Opacity/Fill（`properties.rs pct_slider`）、相机选项栏等。
- 旧 `slider_row / slider_row_prec / slider_row_with / slider / slider_line` 全部保留给上述面板。

## 6. 实施顺序（建议拆 5 个提交）

1. **Phase 0 基线**：在当前 `engine-0235`（未提交改动另存/暂不混入）截取现状图（LineArt、Halftone、Color Balance、Curves、Levels、PhotoFilter、Filter Gallery、Camera Raw），记录 Pro/Studio 主题与 100/150/200% 缩放的基准几何。
2. **Phase 1 组件**：新增 `widgets::value_row / value_row_prec / field_row / color_field`；在 `widgets/tests.rs` 补测试（尺寸 24、宽 74、行距、单击 1/4、双击文本、拖拽 scrub、百分比短线/取整、drag flag 传播）。不改任何调用点。
3. **Phase 2 调整图层**：改 `basic.rs` 的 `sliders()`/`gradient_slider`/`color_balance` 等、`line_art.rs`、`hue_saturation.rs`、`selective_color.rs`、`halftone.rs`、`cmyk_screen.rs`、`chromatic_aberration.rs`、`gradient_map.rs`、`levels.rs`、`curves.rs`、`panels/adjust_ui.rs`；改 `panels/properties.rs`（删「显示调整」、间距、3.4 单标题行 + × 关闭、浮卡去标签栏）与 `panels/props_layout.rs`（调整层 header 变体）；跑 `adjust_editors`、`adjust_dialog`、`props_layout`、`clipping_indicator`、`dock` 测试并修期望。
4. **Phase 3 滤镜面板**：改 `filter_dialog.rs`、`zoom_center.rs`、`gallery_ui.rs`、`camera_raw_ui/controls.rs`、`liquify_ui.rs`、`blur_pins.rs`、`wide_angle_ui.rs`、`caf_ui/view.rs`、`smart_filter_dialog.rs`；修 `filter_dialog/tests.rs` 与 Camera Raw/模糊画廊相关测试。
5. **Phase 4 回归与交付**：全量 `ui-egui` 测试 + 几何断言 + 截图对照（Pro 停靠/Studio 浮动、多缩放）；`cargo fmt`；按用户要求提交并推送 `engine-0235`（推送前报备 ahead 数）。

建议验证命令（按实际 task 配置微调）：

```powershell
cargo test -p ui-egui adjust_editors
cargo test -p ui-egui adjust_dialog
cargo test -p ui-egui filter_dialog
cargo test -p ui-egui props_layout
cargo test -p ui-egui clipping_indicator
cargo test -p ui-egui
```

## 7. 测试计划

### 7.1 新增测试

- `widgets/tests.rs`：
  - `value_row` 几何：数值框 74×24，右缘贴 `ui.max_rect().right()`；行顶到下一行顶 28（24+4）
  - 交互：单击中间不变；单击左/右 1/4 ±1；双击进入文本编辑（不归零）；拖框/拖标签 scrub 且 `DRAGGED` 标志为真、松手出现 `DRAG_STOPPED`；滚轮 ±1，Shift ×10，Ctrl ÷10
  - 百分比：字段文本无 `%`；范围 [-100,100] 与显式 decimals 的显示规则；非 `%` 单位（px/°/mm）正常显示后缀且不画底线（可沿用现有 `fields.rs` 内部测试工具）
- `dialogs/adjust_editors/ui_tests.rs`（几何回归，遍历 20 种调整、Pro + Studio Light、scale 1.0/1.5/2.0、dock 窄宽 250）：
  - 所有数值行 `Role::SpinButton` 高 24±0.5、宽 74±0.5、右缘对齐内容右缘 ±0.5；行中心距 28±0.5
  - 调整编辑器内不存在线性滑条（不再出现 `Role::Slider`；Hue 范围手柄/渐变条/曲线图如非 Slider 角色不受影响）
  - 属性面板中不存在「Adjustment visible」文本
- `dialogs/filter_dialog/tests.rs`：滤镜对话框参数区无 `Role::Slider`（角度盘与 zoom 示意图的既有角色除外），字段几何符合规范。
- 标题栏（新增，放在 `panels/props_layout/tests.rs` 或新 `panels/adjustment_header_tests.rs`）：
  - 调整层头部只有一行标题：层名可见且完整；右侧不再出现单独的 `kind_label` 节点；`Close Panel` 按钮 24×24、右缘对齐内容右缘、位于标题行垂直居中；标题行高 24
  - 点击 × 后：Studio 浮卡 `app.ui.panels.properties == false`；Pro 停靠走 `hide_panel(app, "properties")` 后该面板不再渲染；图层、选区、历史步骤数与点击前一致
  - 浮卡在调整层属性状态下查询不到「Properties / Adjustments」标签；标题行名字右侧的空白区仍可拖动浮卡（`offset` 变化），点 × 不触发拖动
  - 非调整层（文字/形状/像素）头部保持原样：「层名 — 类型」无障碍名与右侧类型文字仍在
- 浮卡网格页（`dock_tabs.properties == 1`）仍显示标签栏；`window.panel.properties` / `window.panel.adjustments` 命令在调整层选中时都能切换视图

### 7.2 需要改写/迁移的既有测试

| 测试 | 原因 | 改法 |
|---|---|---|
| `adjust_editors/ui_tests.rs::line_art_previews_appearance_and_commits_thickness_on_release` | 原来拖 `label.bottom()+14` 的滑条轨道 | 改为拖数值框（SpinButton rect）或标签；断言不变：外观行拖拽中 `live_adjust.is_some()`、松手一步历史；Thickness 拖拽中不改 layer、不预览、松手才提交并重建 |
| `adjust_editors/ui_tests.rs::color_balance_sliders_reset_and_step_like_photoshop` | 原测滑条跳点、双击清零、面板忽略滚轮 | 重写为数值框规范：单击 1/4 ±1、双击文本编辑、滚轮步进（Shift×10/Ctrl÷10）、标签划拨；历史合并测试保留 |
| `adjust_editors/ui_tests.rs::selective_color_properties_switch_colour_without_committing` 等（`Role::Slider` 查 "Cyan"） | 角色变为 `SpinButton` | 改为按 `SpinButton` + accessible name 查找并拖字段 |
| `adjust_dialog/tests.rs::color_balance_dialog_gestures_match_photoshop` | 同一编辑器；滑块双击清零/滚轮轨道不再存在 | 保留 Alt+Reset 与 Tone 切换断言；原滑条手势改为字段手势（滚轮步进规则全 app 统一） |
| `adjust_dialog/tests.rs` Selective Color 辅助 `slider_values` / `drag_slider` | 角色为 Slider | 改查 SpinButton 并读 `numeric_value` / 拖字段 rect |
| `filter_dialog/tests.rs`：`wide_positive_ranges_use_the_logarithmic_slider_path`、`lens_flare_dialog_centre_is_a_slider_from_0_to_1_defaulting_to_the_middle`、`replace_color_result_swatch_sets_the_sliders` | 对数滑条分支与滑块交互移除 | 删除/改名对数滑条断言；拖中心改拖 X/Y 字段；Replace Color 仍改字段后断言值 |
| `panels/clipping_indicator_tests.rs:144-163` `adjustment_scope_control_fits_compact_properties_before_scrolling` | 依赖 `"Adjustment visible"` 搜索目标 | 改用另一个仍可滚动到达的控件（如 `"Reset to defaults"` 或编辑器控件）并保留「滚动可达」断言 |
| `dock/tests.rs:441-484` `studio_properties_card_shows_the_adjustments_tab` | fixture 是 Curves 调整层；调整层状态下浮卡不再画「Properties / Adjustments」标签栏，原测试点击标签的步骤失效 | 改为用 `window.panel.adjustments` / `window.panel.properties` 命令切换，并断言：网格页仍显示标签栏与 `Add an adjustment`；属性页为单标题行 + `Close Panel` + `Reset to defaults`；网格页关闭标签行为按新布局调整 |
| `panels/props_layout/tests.rs:96-97` `type_layer_sections_share_one_header_style_and_actions_fit` | 断言文字层头部 `"Headline — Type Layer"` | 非调整层不受影响；确认调整层头部无障碍名保留 `"{层名} — {类型}"` 时仍通过，并新增「调整层可见文字只出现一次」的断言 |
| `adjust_editors/ui_tests.rs::hue_saturation_range_zones_drag_their_handles` / `#9242` 光谱条测试 | 保留视觉编辑器 | 无需逻辑改动，仅确认几何仍通过 |

其余出现 `Role::Slider` 的测试（`layer_pct_slider_tests`、`mask_properties_tests`、`cam_options_bar_tests`、`color_panel_tests`、`widgets/tests`、`tools/shape_stroke_ui/tests`、`brush_sections/tests`、`layer_style/tests`）属于范围外，应保持不变，作为「没误伤」回归。

### 7.3 人工核对

- 对照左图截 LineArt 面板（深色 Studio 浮动 + Pro 停靠）：无滑条、无「显示调整」、6 行整齐、字段成列、混合模式下拉与线条颜色条右对齐 150 宽、Reset 整宽、无需滚动；标题只有「线条强化 1」一行，右侧是 ×，没有重复的「线条强化」和「属性」标签栏。
- 标题栏交互：点 × 只关闭/隐藏属性面板（层、选区、撤销历史不变）；重新从 Window › Properties 打开后状态完好；浮卡拖拽仍可移动；非调整层（文字/形状）头部与之前一致。
- 同主题检查 Halftone（8 行）、Color Balance（渐变轨道消失后的行距）、Photo Filter、Curves/Levels 成对字段、Gradient Map。
- 滤镜：Gaussian Blur（普通分支）、Gaussian Blur 半径（原对数滑条）、Motion Blur（角度盘保留）、Radial Blur（zoom 中心 2 行 + 示意图）、Filter Gallery 右侧参数区、Camera Raw Light 区（Alt 拖拽溢出提示）、Liquify、Blur Gallery Pin、Wide Angle、Smart Filter Blending。
- 键盘：Tab 依次进入字段并全选；Esc 还原；↑↓ 步进；输入算式（如 `100/2`）可提交。

## 8. 待确认（执行前回复即可，括号内为推荐默认）

1. **Image › Adjustments 模态对话框**与属性面板共用同一批调整编辑器，去滑条后会一起变化。是否同意两者统一？（推荐：同意，单一实现；若对话框要保留滑条需加 host 分支，会形成两套 UI）
2. 滤镜面板分批：`filter_dialog` 通用区 + 各专用滤镜对话框 + Camera Raw 全部在本轮完成，还是先做调整图层 + `filter_dialog` 通用区、Camera Raw/滤镜库放第二批？（推荐：全部本轮完成，提交按 Phase 3 分开）
3. 数值行标签缩进：按左图与 `props_layout::header` 层名左缘对齐（26pt），还是保持现状贴 body 左缘？（推荐：26pt 对齐层名）
4. 长控件（混合模式下拉、颜色条、Gradient Map 停止色）统一右对齐 150×24？（推荐：统一）
5. Halftone Brightness/Contrast 与 Camera Raw / 滤镜库中语义为百分比但单位为空的行，是否改标 `"%"` 以显示百分比短线并取整？（推荐：语义为百分比的行改标 `"%"`；若不想扩大变更，则本轮只对已标 `"%"` 的行生效）
6. 移除滑条后，原来的「双击滑条清零/回默认」（Color Balance、Camera Raw 等）不再存在；数值框双击按 app 规范进入文本编辑，整组重置只用 Reset/Cancel/撤销。（推荐：接受，不再给数值框加双击例外）
7. Studio 浮卡在调整图层状态下隐藏「属性 | 调整」标签栏后，切到「调整」网格改用 Window › Adjustments 菜单、切回用 Window › Properties；确认接受这个入口变化（推荐：接受，与补充参考图的单标题一致；停靠模式下 dock 标签栏是否同样隐藏，推荐停靠保留 dock 外框、只合并面板内两行头部）

## 9. 验收标准

- [x] 20 种调整类型属性面板无线性滑条；15 种、55 个滑条行全部换成 `value_row`；Levels/Curves/Gradient Map 的字段宽度、对齐、行距符合规范
- [x] 「显示调整」开关从属性面板移除；图层面板眼睛仍控制可见性；`layer.setProps` 行为不变
- [x] 调整图层属性面板标题只有一行（图标 + 层名），右侧没有重复类型文字；右端为 24×24 的 × 关闭按钮（`Close Panel`），点击只隐藏/关闭属性面板，不动图层/选区/历史；Studio 浮卡在调整层属性页不再出现「属性 | 调整」标签栏和「—」按钮；非调整层头部保持原样
- [x] 第 5 节列出的滤镜面板无线性滑条；明确保留的视觉编辑器（曲线图、直方图/色阶轨道、色相光谱与范围条、渐变条、角度盘、zoom 中心示意图、Camera Raw 曲线/色轮）不受影响
- [x] 数值框交互全部来自 `value_field`：单击上膛/1/4 步进、双击文本编辑、拖拽 scrub、键盘/滚轮、标签划拨、Tab/算式/回滚与全 app 一致
- [x] 百分比字段不显示 `%`、底部短线、±100 内整数；小数/单位字段按 decimals 与后缀规范显示
- [x] 几何断言通过：行高 24、行距 4（行中心距 28）、字段 74×24 右缘对齐、长控件 150×24 右对齐、整宽按钮贴边；Pro/Studio 与 1.0/1.5/2.0 缩放均通过
- [x] 历史与性能不回退：每次拖拽一个历史步骤；拖拽中实时预览；LineArt Thickness 仍只在松手后写参数/重建场；Color Balance 会话 Reset 行为不变
- [~] 定向验证通过（dev/test profile，无需 `--release`）：
  - `panels::props_layout::` 14 passed / 0 failed（含单标题行 + × 关闭、行尺寸/间距/缩进）
  - `dialogs::adjust_dialog::` 49 passed / 0 failed
  - `dialogs::adjust_editors::` 53 passed / 0 failed / 1 ignored（含 Color Balance、全部属性面板编辑）
  - `panels::clipping_indicator_tests::` 4 passed / 0 failed / 2 ignored（含 250 宽紧凑面板滚动可达）
  - `dialogs::filter_dialog::` 56 passed / 3 failed —— 3 项均为既有基线失败（`colorLookup` 报 `fileName must be a string`，与本次滑条改造无关）
  - `widgets::tests::` 66 passed / 4 failed —— 4 项为未触碰代码的既有基线失败（本地化小数分隔符、缩放 Tab 提交及数值槽像素断言），`widgets.rs` 仅新增导出，未改 `value_field` 实现
  - 全量 `cargo test -p photocraft-ui-egui --lib` 未跑完：HEAD 将 Properties 并入 Color 卡后，`dock` / `mask_properties` 等既有测试基线本就失败，不属于本次改动引入
- [~] `cargo fmt -p photocraft-ui-egui -- --check` 仍会报仓库既有文件（如 `examples/paint_modes_bench.rs`）的格式差异，未对全 crate 做强格式化以免污染无关文件；本次新增/改动代码按现有风格手写
- [ ] 截图对照（需启动应用人工核对深色 Studio / Pro 下各面板像素效果）

## 10. 涉及文件概览

- 组件：`crates/ui-egui/src/widgets/{value_row.rs(新)/slider.rs/fields.rs/widgets.rs,tests.rs}`
- 调整图层：`crates/ui-egui/src/panels/{properties.rs,props_layout.rs,adjust_ui.rs}`、`crates/ui-egui/src/dialogs/adjust_editors{,/basic.rs,/line_art.rs,/hue_saturation.rs,/selective_color.rs,/halftone.rs,/cmyk_screen.rs,/chromatic_aberration.rs,/gradient_map.rs,/levels.rs,/curves.rs,/ui_tests.rs}`、`dialogs/adjust_dialog/tests.rs`、`panels/clipping_indicator_tests.rs`、`dock/tests.rs`、`panels/props_layout/tests.rs`
- 滤镜：`crates/ui-egui/src/dialogs/{filter_dialog.rs,filter_dialog/zoom_center.rs,gallery_ui.rs,camera_raw_ui/controls.rs,liquify_ui.rs,blur_pins.rs,wide_angle_ui.rs,caf_ui/view.rs,smart_filter_dialog.rs}` 及对应测试
- 约 26 个源码文件 + 测试文件；估 4~5 个开发批次完成，不改动 `docs/custom` 以外的文档、不动 i18n 文案表。
## 后续修订（2026-12-25，见 `CURVES-PANEL-REFINE-PLAN.md` §10）

数值框与长控件不再固定 74 / 150 pt 并贴面板最右；调整属性编辑器统一改用对称内栏
（`PROPERTIES_ROW_INDENT = 26 pt` 左右各缩进，`widgets::with_row_indent` 裁两侧），标签取自然宽度，
控件从标签后 8 pt 拉伸到内栏右缘。滚动条留在内栏右侧外部，不遮挡字段或重置按钮。

## 第三轮：宽度对齐与滚动条外置（2026-12-25，仅方案，未改代码）

D 工作区属性浮卡仍固定 320 pt（右侧 dock 默认 290/300 pt），且 `egui::ScrollArea` 默认的 thin 样式会在滚动条出现时扣掉 6 pt 内宽，导致内部内容缩放/错位；文档属性等非调整正文也还没接入 26 pt 对称内轨。完整审计、目标几何（外宽统一 `panel_dock_width`、固定滚动槽 `floating_allocated_width = 0`、所有 Properties 正文入轨）与分阶段实施/测试计划见：

- `docs/custom/PROPERTIES-PANEL-WIDTH-SCROLL-PLAN.md`
