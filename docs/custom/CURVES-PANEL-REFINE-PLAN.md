# 曲线与调整 / 滤镜 / 调色面板精简、对齐、等宽计划

日期：2026-12-24
分支：`engine-0235`
状态：已实现（2026-12-25，engine-0235 工作树；按 §8 默认方案执行，待提交与出包）
参考：用户附图 1（曲线面板）、图 2（通道 / 曲线 / 输入输出对齐）、图 3（提示文字）、图 4（替换颜色宽度与中间空位）

## 1. 目标与优先级

本轮按参考图做「减法 + 统一几何」，只改 UI 布局与控件宽度，不改引擎参数、图层合成、历史模型。

**P0（先做，用户明确优先）**

1. **所有调整层、滤镜、调色面板的宽度与右侧面板一致**：
   - 调整图层属性面板：内容铺满右侧面板宽度，不留内部固定窄列或居中空栏。
   - 滤镜 / 调色对话框（含替换颜色、色相/饱和度、色彩平衡、曲线/色阶等）：默认外框宽度 = 右侧面板宽度（即 Properties / Layers 所在的右侧 dock 列宽，Pro 默认 290、Studio 默认 300，随用户拖动同步），不再用固定的 440 / 380 / 600 宽。
   - 优先消除图 4 这类「左侧标签 + 右侧一组控件，中间一大段空白」的严重布局错误。
2. **所有调整图层属性面板去掉顶部「剪贴到下方图层」开关**。
3. **曲线面板去掉顶部冗余块**：剪贴行、吸管行、`点 / 铅笔 / 平滑` 模式行、底部操作说明文字。
4. **曲线图区对齐**：`通道行`、`曲线图区`、`输入/输出行` 共用同一内容列，左右外缘一致；通道选择改为等宽分段 `RGB / R / G / B`。

**P1（同类面板一致性）**

5. 色阶、阈值、色相/饱和度、可选颜色、颜色查找、渐变映射等补齐与内容列右缘对齐的布局。
6. 曲线底部啰嗦说明文字删除（属性面板与对话框均不显示）。

**P2（审计记录，默认不改，待确认）**

7. 黑白面板内置 `Default` 按钮与底部 `Reset to defaults` 重复。
8. Blur Gallery pins、Wide Angle、Liquify、Filter Gallery 的常驻说明文字。
9. Camera Raw、Filter Gallery、Liquify、Wide Angle、CAF 等独立全窗口工作区是否也压到右侧面板宽度（见 §3.6 分类）。

## 2. 现状核查（代码位置）

### 2.1 附图对应关系

- **图 1**：右侧红框 1 = `剪贴到下方图层` + 三支吸管；红框 2 = `曲线/铅笔/平滑` 模式行。左侧目标中三者全部消失，标题行下直接是通道行与曲线图。
- **图 2**：红框包住 `通道行 → 曲线图 → 输入/输出行`，不含底部 `重置为默认值`。要求三者同宽同左右缘；通道为等宽分段 `RGB / R / G / B`，`输入:` 贴左、`输出` 数值框贴右。
- **图 3**：红箭头指 `单击添加点 · 拖离或按 Ctrl 单击或按 Delete 移除`，要求整行删除。
- **图 4（新增，P0）**：`替换颜色` 对话框当前实际宽度约 440（`dialogs.rs` 通用上限），远大于右侧面板（默认 290 / 300）。`颜色` 行标签在最左，`#d48367` + 三支吸管 + 色块整组挂在最右；`Fuzziness / 极差 / 色相 / 饱和度 / 明度` 的数值字段也贴最右，标签与控件之间形成巨大空白带。红框标出右侧面板所在列宽度，目标是把对话框收窄到与右侧面板同宽，控件贴同一内容列，消除中间空位。

### 2.2 代码位置

| 现象 | 位置 | 说明 |
|---|---|---|
| 通用对话框宽度硬编码 | `crates/ui-egui/src/dialogs.rs::default_max_width`（约 573–586 行） | 普通命令/滤镜对话框 440；颜色选择 600 → 实际 `CONTENT_WIDTH=488`；曲线 `available.max(300)`；紧凑 260；下限 `set_min_width` 380（第 664 行） |
| Curves 对话框尺寸 | `dialogs.rs::CURVES_SIZE` / `resizable_min` / `resizable_max` | 初始 300×420；最大宽 = `curve_side_max(ctx)`；与右侧面板宽度脱钩 |
| 颜色选择器固定宽 | `dialogs/color_picker_ui.rs:442` `CONTENT_WIDTH = 488`、`FIELD = 200`、`body()` `ui.set_width(content_width(ui))` | 两列固定布局（色域 200 + 分量/色板列），无法在 290/300 宽度下保持两列 |
| 色彩范围 / 替换颜色等调色 | `dialogs/filter_dialog.rs::body`、`color_range_ui.rs` | 走通用 440 上限；`Color` 行 `ui.horizontal` + `right_to_left`，`Range` 行用 `value_row` 右对齐 74 字段，宽度越宽中间空位越大 |
| 替换颜色具体行 | `filter_dialog.rs:1199-1224` `Kind::Color` 分支 | 标签左对齐；`hex` 文本 + 3 个吸管按钮（`color_range_ui::eyedropper`）+ 色块整组贴右；`replace_color_result`（865–897 行）同理 |
| 右侧面板宽度来源 | `panels/panel_docking.rs::dock_metrics`（151–175 行）、`set_dock_width`（1263 行）、`default_width`（Pro 290 / Studio 300） | 目前只用于右 dock 布局，对话框没有读取它 |
| 调整层属性内宽 | `curves.rs::curve_side`（`avail.clamp(120, tallest)`） | 面板变宽后图区封顶、右侧出现空栏；`Levels` 直方图 `min(avail,300)` 同理 |
| 剪贴开关 | `panels/properties.rs::adjustment_controls` | 所有调整层共用：读取 `layer.clipped`，渲染 `toggle("Clip to layer below")` 后空 8pt |
| 吸管行 | `dialogs/adjust_editors/session.rs::layer_editor` | 仅 `levels`/`curves` 调 `layer_picker::controls` |
| 曲线模式行 | `adjust_editors/curves.rs::curves_mode_row` | 无条件画 `spline / pencil / Smooth`，属性面板与模态对话框共用 |
| 曲线通道行 | `curves.rs::editor_channel_picker` | `Channel:` 标签 + 110pt 左对齐下拉，与图/字段无共同右缘 |
| 曲线图不对称 | `curves.rs::curve_graph` | 图框左缩进 19、右缩进 5；宽面板封顶后余白不参与对齐 |
| 啰嗦提示文字 | `curves.rs` 结尾 `hint` 分支 | 11pt `text_faint`，输入输出行下占整行，属性面板和对话框都会画 |
| 现有测试依赖 | `ui_tests.rs`、`clipping_indicator_tests.rs`、`filter_dialog/tests.rs` | 依赖 `Set White Point`、`Clip to layer below`、`Edit points to modify the curve` 等文案；`filter_dialog` 现有 3 个 `colorLookup` 基线失败 |

### 2.3 既有功能入口（不能因 UI 精简丢失）

`layer.clipped` 的编辑能力只从调整层属性面板移除，其他入口保持：

- 图层面板剪贴线 Alt 单击
- `Layer › Create Clipping Mask` / `Cmd/Ctrl+Alt+G`
- 图层面板右键菜单

替换颜色吸管、曲线铅笔/平滑等引擎能力保留：可通过模态对话框或曲线图右键菜单继续使用（见 §3.3 / §8）。

## 3. 目标 UI 规范

### 3.1 统一宽度定义：与右侧面板一致

**宽度基准 `W_dock`**：右侧 dock 中 Properties / Layers 所在列的实际显示宽度。

- 取值：`panel_docking::dock_metrics(app)` 的列宽；单列即 `width`；多列时取包含 `properties` 或 `layers` 的列宽，而不是所有列总和。
- 实时跟随：用户拖动右侧面板宽度后，下次绘制（对话框打开时即时）即使用新宽度。
- 折叠保护：右侧栏收起为图标轨（`iconic_only`，显示 36pt）或完全隐藏时，不能把对话框挤成 36；回退到该列上次展开宽度，再回退主题默认（Pro 290 / Studio 300）。
- 窗口适配：`W_dialog = W_dock.min(窗口可用宽度 - 48)`；窗口极窄时取可用宽度，不横向溢出。
- **外框等宽**：对话框 visible frame 宽度与右侧面板 visible frame 宽度一致（±0.5pt，测试断言）。内部内容区另减对话框自身内边距，但**内容列不与外框做二次固定上限**。
- 位置不强制改变：仍沿用各对话框的居中 / 记忆位置；若之后要默认贴在右侧面板列上，作为独立交互调整处理，不与本轮宽度解耦混在一起。

### 3.2 调整图层属性面板

- 外框已等于右侧面板宽度；**内部所有行、图区、按钮铺满卡片内容列**，不再出现「外框 300、内容固定 250 / 300 封顶后右侧空」。
- 删除 `剪贴到下方图层` 开关及 8pt 间隔；标题下直接进入编辑器首行，间距统一 8pt。
- 宽面板下的图像类控件（曲线方块、直方图）：
  - 横向可拉伸的直方图/渐变条拉伸到内容列满宽；
  - 必须 1:1 的曲线方块可取 `min(内容列宽, 纵向可用上限)`，居中放置，但**通道行、输入/输出行仍与内容列左右缘对齐**，不得让整列固定窄于面板。
- 标准数值行继续使用 `value_row` / `field_row`：标签左、字段右贴内容列右缘。

### 3.3 Curves 属性面板最终布局（图 1 左 + 图 2）

自上而下只有：

1. **标题行**（已有，24pt）：`图标 + 层名 + 24×24 ×`。
2. **通道行**（24pt）
   - `通道:` 标签 12pt `text_dim`，左缘 = 内容列左缘。
   - 右侧分段按钮组：`RGB / R / G / B`（按 `editor_channels` 返回项生成：CMYK 5 项、Lab 3 项、Gray 1 项）；按钮等宽填满标签后到内容列右缘的空间，高 24，间隙 4，选中项沿用蓝色聚焦描边。
   - 窄面板/长译文每段最小宽不足 34pt 时回退为右对齐 150×24 下拉；不得溢出。
   - 保留 Alt/Option+数字切通道。
3. **曲线图区**
   - 外接列 = 内容列 `[rail.left, rail.right]`；左侧竖向渐变条、1:1 曲线方块、下方横向渐变条为一个整体。
   - 曲线方块边长按内容列宽计算，最大不超过纵向上限；封顶时整块在本列居中，但渐变条/图框外接矩形仍不得被单独左偏。
   - 端点手柄向外最多 3.5pt：绘制用 expand 的 painter，命中区包含手柄半径，不允许被滚动条或边界裁掉；宽高变化不产生横向滚动。
4. **输入 / 输出行**（24pt，距曲线区 4pt）
   - `输入:` 贴内容列左缘，`输出` 数值框右缘 = 内容列右缘；字段宽按可用宽度 74 → 64 → 52 自适应，两字段同宽，高 24。
5. **重置为默认值**：仍由 `properties.rs::adjustment_controls` 在编辑器外整宽绘制。
6. **删除**：剪贴行、吸管行、顶部模式行、底部提示文字行及其 4pt 间距。

> 模式功能处置（推荐）：属性面板顶部不再显示模式行；曲线图右键菜单保留 `点模式 / 铅笔 / 平滑`；模态对话框顶部保留原模式行和吸管行，仅删除啰嗦提示文字。

### 3.4 Levels 与同类调整面板

- Levels：去剪贴行、去吸管行；`通道 / Auto` 行、直方图、输入滑条与三字段、输出渐变条与两字段共用同一内容列；去掉 `shrink2(6,0)` 与 `w=min(avail,300)` 造成的不对称，以及仅 `Output Levels:` 标签缩进 26pt 的特例。
- 阈值直方图、色相/饱和度 Range 行、可选颜色 Colors 行、颜色查找 LUT 行、渐变映射 Preset 行按第 5 节表格对齐；长控件 150×24 右缘贴内容列右缘。
- 色相/饱和度光谱条、渐变条等已有满宽控件继续满宽。

### 3.5 滤镜 / 调色对话框：等宽 + 去中间空位（图 4，P0）

所有单列滤镜 / 调色对话框（`filter_dialog::body` 通用参数面板、替换颜色、色彩范围、图像调整对话框等）按下面规范：

1. **宽度**
   - 对话框外框宽 = `W_dialog = W_dock`（见 §3.1）。
   - 删除 `default_max_width` 的 440 / 600 / 260 默认值和 380 固定下限对这类对话框的作用；改用统一函数 `panel_dialog_width(app, ctx)`。
   - 对话框内边距保持现有 frame margin；`ui.set_width(内容可用宽)` 或 min/max 同值，内容不得另设 300/440 上限。
   - 不得横向裁剪任何控件；在 220 / 250 / 290 / 300 / 360 / 520 宽度下都要通过几何断言。
2. **行布局**
   - 统一内容列 `[content.left, content.right]`：标签贴左，数值框/按钮组贴右；同一面板所有行共用左右缘。
   - 普通数值行继续 `value_row`（74×24 字段右对齐）。
   - **多控件组行**（替换颜色的 `颜色` 行：`hex` + 3 吸管 + 色块；`结果` 行：`hex` + 色块）：组内间距 4~6pt 紧凑排列，整组右缘贴内容列右缘；可用宽不足时 `hex` 移到下一行或缩为 tooltip，不得把整组推到远端/溢出。
   - **禁止**在比内容控件需要宽得多的固定宽容器里，把标签放最左、整组控件放最右，形成图 4 的中间死区；`W_dock` 即容器宽，仍有多余横向空间时优先让字段/预览/图区增宽，其次保持左右贴边，不做居中悬浮的短行。
3. **替换颜色专项**
   - 首行 `局部颜色簇` 复选框贴左，宽 = 内容列。
   - `颜色` / `结果` 行按多控件组规则；`Fuzziness / 极差 / 色相 / 饱和度 / 明度` 为右对齐 `value_row`（74×24；百分比字段沿用 `value_field` 规范）。
   - `极差` 在 `局部颜色簇` 关闭时禁用态不变；吸管点击、Alt 增减采样、结果色块打开取色器行为全部不变。
   - 去掉中间空位后的目标观感：标签列与右侧数值/色块之间只保留一行标准间隙，不再是 440 宽下的整条空白带。
4. **色彩范围 / 其他滤镜参数面板**
   - `color_range_ui`、所有 `filter_dialog` 参数面板随 `W_dock` 等宽；滑块/下拉/颜色条/预览框铺满内容列或按内容列右对齐，不再用 440 宽内散布。
   - `filter_dialog.rs` 中 `Color` 多控件行改为共用 helper（如 `color_control_group`），Replace Color / Color Range / 其他颜色参数行为一致。
5. **可缩放对话框（Curves / Levels）**
   - 初始宽 = `W_dock`（高度按内容/曲线方块计算），宽度上限 = `W_dock`（不再允许拖宽到远离右侧面板宽度）；仍允许纵向调整/自适应。
   - 已保存的旧宽度大于 `W_dock` 时，打开即钳制到 `W_dock`；极小窗口下钳制到可用宽度。
6. **颜色选择器（Color Picker）**
   - 当前固定 `CONTENT_WIDTH = 488`、左色域 `200` + 右分量列两列布局；改为响应式：
     - `W_dock >= 420`：维持两列，内容宽 = `W_dock`，色域/色板列按剩余宽度分配（色域可增减，不低于 160；余量给右列色板/分量）。
     - `W_dock < 420`（含默认 Pro 290 / Studio 300）：切单列纵向：色域宽 `min(内容宽, 200)` 居中或贴左、色板与 HSB/RGB/Lab 分量纵向排列、按钮组整宽；高度不足时整体可滚动。
   - 不裁剪、不横向滚动；16 色板网格按可用宽自动换行。
7. **紧凑对话框例外**
   - 少量字段的 `__compact` 指令（例如 Fit Image、Duplicate Layer）及其专用固定小宽 260/360 属于「小确认框」，不套用右侧面板等宽；在 §3.6 分类表列明，避免把简单确认框强行拉宽。

### 3.6 面板宽度适配矩阵

| 类别 | 包含 | 目标宽度 | 布局处理 |
|---|---|---|---|
| A 调整层属性面板 | Properties 内全部调整层编辑器（Curves/Levels/Hue·Sat/Color Lookup/…） | 已是右侧面板宽；内部内容必须铺满内容列 | 去固定封顶空栏；自定义图区在内容列内对齐/居中；见 §3.2–3.4 |
| B 单列滤镜 / 调色对话框（P0） | 替换颜色、色彩范围、`filter_dialog` 参数面板、Image › Adjustments 单列对话框（Hue/Saturation、Color Balance 等） | 外框 = `W_dock` | 统一内容列、去 440/380 固定宽、多控件组紧凑换行；见 §3.5 |
| C 可缩放调整对话框 | Curves、Levels 模态对话框 | 初始/最大宽 = `W_dock`，高度自适应 | 图区按内容列宽算方块，旧宽度钳制；<br>共享编辑器删提示文字 |
| D 多列调色面板 | Color Picker（色域 + 分量 + 色板） | 外框 = `W_dock` | ≥420 两列自适应；<420 单列纵向 + 可滚动；色板换行 |
| E 紧凑确认框 | `__compact`（Fit Image 等）、Duplicate Layer（360）、About/Error | 保持专用小宽（260/360/…） | 不属于「调色/滤镜参数面板」，不强行等宽 |
| F 独立全窗口工作区 | Camera Raw、Filter Gallery、Liquify、Wide Angle、CAF、Save for Web、Preferences | 暂保持现有窗口尺寸/布局 | 不是右侧栏宽度体系；是否也收窄为右侧面板宽需单列重排，列 §8 待确认 |

> 「调色面板」在本计划中按 B/C/D 类处理；E/F 类单列，不与本轮 P0 混在一起，防止为了统一宽度破坏多列/全屏工作区。

### 3.7 文字与间距

| 项目 | 规则 |
|---|---|
| 曲线底部操作说明 | 删除整行，属性面板和对话框都不显示 |
| 吸管不可用提示（对话框） | 保留状态提示 `Unavailable in this color mode` |
| Hue/Saturation 底部坐标读数 | 数值反馈，不属于说明文字，保留 |
| 行高 / 行距 | 数值行 24、行距 `theme::ROW_GAP = 4`；图区与上下行之间 4pt |
| 长控件 | 下拉/颜色条 150×24 右对齐（分段通道按钮/满宽预览/图区除外） |
| 面板外框 | A/B/C/D 类与右侧面板同宽；E/F 类按各自表格 |

## 4. 分阶段实施步骤

### Phase 0（P0）：统一宽度 + 去除中间空位

文件：`dialogs.rs`、`panels/panel_docking.rs`（暴露宽度查询）、`dialogs/filter_dialog.rs`、`dialogs/color_range_ui.rs`、`dialogs/color_picker_ui.rs`、`dialogs/adjust_dialog.rs`

1. 在 `panel_docking` 暴露只读宽度查询 `panel_dock_width(app) -> f32`（含多列取含 properties/layers 列、折叠回退上次展开宽度/默认 290·300），并给测试用可见宽度 helper。
2. `dialogs.rs` 新增 `panel_dialog_width(app, ctx)`：`dock_w.min(content_rect.width() - 48).max(220)`（具体最小按控件可用性测试定）；对 B/C/D 类对话框不再用 `default_max_width` 的 440/600/260，并去掉/收窄 `set_min_width(380)` 对这些类别的约束。E/F 类保留分支。
3. `dialogs.rs::show` 把 `W_dialog` 传入对话框 body（或写 egui temp 供共享 helper 读取），使 `filter_dialog`、`adjust_dialog`、`color_range_ui`、`color_picker_ui` 的 `ui.set_width` / min / max 同值。
4. `filter_dialog.rs`：
   - 把 `Kind::Color` 的标签+hex+吸管组+色块抽为紧凑组 helper；整组右缘贴内容列右缘；窄宽换行不溢出。
   - `replace_color_result` 同步改同 helper；`局部颜色簇` 行贴内容列；数值行继续 `value_row`。
   - 其他 `Kind::Choice` / `Kind::Int` 行统一左标签 + 右贴内容列控件；检查所有 `ui.horizontal` 内 `right_to_left` 是否在窄宽溢出。
5. `color_range_ui`：内容宽跟随对话框可用宽，不写死；预览框/滑块/复选框贴内容列。
6. `color_picker_ui`：实现 `W_dock < 420` 单列布局与 ≥420 两列自适应；`CONTENT_WIDTH` 从固定 488 改为最小/默认常量，由父级宽度驱动；色板换行。
7. `adjust_dialog`：单列属性对话框宽 = `W_dock`；Curves 初始/最大宽 = `W_dock`，旧保存宽度钳制。
8. 回归截图对照图 4：替换颜色在 Pro/Studio 默认宽度下无中间空白带，所有控件落在内容列内。

### Phase 1：全局去掉剪贴开关

文件：`panels/properties.rs`、`panels/clipping_indicator_tests.rs`、`panels/props_layout/tests.rs`

- `adjustment_controls` 删除 `clipped` 读取与 `toggle("Clip to layer below")` 分支及多余 `add_space(8.0)`；仅保留统一顶部间距。
- 测试改为断言 Properties 中不存在 `Clip to layer below`；剪贴回归通过 `layer.createClippingMask`、图层面板剪贴线、菜单/快捷键路径验证 8/16/32 位像素、撤销、重做不变。
- 不改 i18n 表。

### Phase 2：Curves 面板重构

文件：`adjust_editors/curves.rs`、`adjust_editors/session.rs`、`panels/properties.rs`

1. **通道控件**：抽出 `tone_channel_tabs` 分段实现，Curves/Levels 共用；等宽铺满通道行剩余宽度；长译文/5 通道/窄宽回退右对齐 150×24 下拉；保留自定义通道名 `isolated_curve` 不翻译。
2. **删除顶部吸管行**：`session.rs` 不再为属性面板调用 `layer_picker::controls`；清理/改写属性面板吸管测试；对话框 `adjust_dialog::picker_controls` 保留。
3. **删除顶部模式行 / 收进右键菜单**：`curves()` 属性面板不调用 `curves_mode_row`；按推荐在曲线图 `response.context_menu` 放 `点 / 铅笔 / 平滑`；模态对话框保留模式行。
4. **对齐 rail**：`content_rail(ui, max_side)` 得到统一内容列（`clip_rect` 钳制）；通道行、曲线图区、输入/输出行统一左缘/右缘；图框重新分配左右内缩，手柄绘制与命中不越界；宽面板图方块封顶时按 §3.2/3.3 处理，不产生额外右侧空栏。
5. **删除提示文字**：删 `hint` 分支、`t2`、前置 `add_space(4.0)`；重测并更新 `CURVES_CHROME`；`curves_dialog_fits_its_graph_and_controls` 保持通过。

### Phase 3：Levels 与其他调整 / 滤镜面板审计

按第 5 节表格逐项处理；P0 = 与图 1–4 直接相关，P1 = 同一体系对齐一致性，P2 = 待确认。

### Phase 4：测试与出包

- dev/test profile 定向测试：`cargo test -p photocraft-ui-egui --lib --no-run -j 6`（不要 `--release` 跑测试）。
- 仅最后出 exe 时执行一次 `cargo build --release --locked -p photocraft -j 6`。
- 全量 lib 中既有基线失败（`dock` / `mask_properties` / 3 个 `colorLookup`）与本轮无关，记录即可。

## 5. 其他类似面板审计表

| 面板 / 文件 | 宽度 / 空位 | 顶部 / 冗余 | 对齐问题 | 啰嗦文字 | 建议 |
|---|---|---|---|---|---|
| 所有调整层属性面板 `panels/properties.rs` | 外框已是右栏宽；内部编辑器有封顶空栏 | `剪贴到下方图层` | — | — | **P0**：移除开关；内部内容铺满内容列（§3.2） |
| 替换颜色 `filter_dialog.rs:865-897, 1199-1224` | 440 固定宽 vs 右栏 290/300；标签与右组控件间大空位（图 4） | 无 | `Color` 组贴右、数值行贴右，中间空白过大；窄宽可能溢出 | 无 | **P0**：对话框宽 = 右栏宽；颜色组紧凑右贴，换行不溢出；补图 4 几何断言 |
| 通用滤镜参数对话框 `filter_dialog.rs` + `dialogs.rs` | 通用 440 / 下限 380 / compact 260 | — | 各行右对齐但容器过宽造成空带 | 无 | **P0**：B 类改成 `W_dock`；E 类 compact 除外 |
| 色彩范围 `color_range_ui.rs` | 走通用 440；预览 200 固定 | — | 宽容器下短行分散 | 无 | **P0**：随 `W_dock` 等宽，预览/滑块贴内容列 |
| 颜色选择器 `color_picker_ui.rs` | 固定 488，两列 200+分量/色板 | — | 窄于右栏时溢出、宽于右栏时空栏 | 无 | **P0**：D 类响应式；<420 单列纵向、色板换行、可滚动 |
| 模态调整对话框 `adjust_dialog.rs`、`CURVES_SIZE`、`resizable_*` | 初始 300 / 最大 graph cap；通用 440 | 吸管行（保留对话框） | 宽与右栏脱钩 | 共享 `curves()` 提示删除 | **P0**：初始/最大宽 = `W_dock`；曲线方块按内容列宽；对话框吸管/模式行保留 |
| Curves `curves.rs` + `session.rs` | 图区 `avail.clamp(120, tallest)`、宽面板封顶右侧留白 | 剪贴 + 吸管 + 模式行 + 提示行 | 通道下拉左对齐；图框左 19 / 右 5 不对称 | `Click to add a point...` / `Drag to draw...` | **P0**：§3.3 重排并删提示；右键保留模式 |
| Levels `levels.rs` + `session.rs` | 直方图 `min(avail,300)`、`shrink2(6,0)` | 剪贴 + 吸管 | `Output Levels:` 单独缩进 26pt 与其余不一致 | 无 | **P0**：去吸管/剪贴，直方图/滑条/字段统一内容列；去特例缩进 |
| Threshold `basic.rs:85` | 直方图 `min(avail,300)` + `shrink2(6,0)` | 剪贴 | 宽面板直方图与字段行右缘不齐 | 无 | **P1**：直方图满内容列或与字段同宽居中，右缘对齐 |
| Hue/Saturation `hue_saturation.rs` | 光谱条已满宽 | 剪贴 | `Range` 下拉 120 左对齐不符 150×24 右对齐 | 底部坐标读数为数据，保留 | **P1**：Range 行走 `field_row` 150×24 右对齐 |
| Selective Color `selective_color.rs` | — | 剪贴 | `Colors` 下拉 150 左对齐 | 无 | **P1**：右对齐到内容列 |
| Color Lookup `panels/adjust_ui.rs` | — | 剪贴 | LUT 下拉 170 左对齐 | 无 | **P1**：150×24 右对齐（长文件名截断 + tooltip） |
| Gradient Map `gradient_map.rs` | — | 剪贴 | `Preset:` combo `min(avail,190)` 左对齐 | 无 | **P1**：Preset 行右缘贴内容列，宽 ≤190 |
| Black & White `basic.rs:166` | — | 剪贴 | 行标准 | 无 | **P2**：内置 `Default` 与底部 Reset 重复，待确认 |
| Channel Mixer / Photo Filter / Color Balance / Brightness·Contrast / Exposure / Vibrance / Posterize / Halftone / CMYK Screen / Line Art / Chromatic Aberration / Details | 外框右栏宽；行标准 | 剪贴 | 已用标准行 | 无 | **P0**：仅去剪贴行 + 内容铺满回归 |
| Blur Gallery pins `blur_pins.rs:424-437` | 非右栏面板 | — | — | 多段常驻操作说明 | **P2**：同类文字清理候选，另行一轮 |
| Wide Angle / Liquify / Filter Gallery / Camera Raw / CAF | 全窗口/半全屏工作区 | — | — | 长说明/提示 | **P2**：F 类，是否压到右栏宽需确认，不混入 P0 |

## 6. 测试计划

### 6.1 宽度与去空位（新增，P0）

- `panel_dock_width` 单测：Pro 290 / Studio 300 / 自定义 `ui.set dockWidth`；多列取 properties/layers 列；折叠图标轨回退上次展开宽/默认；无 workspace 默认。
- 对话框等宽：在 Pro/Studio、缩放 1.0 / 1.5 / 2.0、dock 宽度 220 / 250 / 290 / 300 / 360 / 520 下打开：
  - 替换颜色（`image.adjustments.replaceColor`）
  - 色相/饱和度、色彩平衡（`adjust_dialog`）
  - 曲线/色阶（可缩放对话框）
  - 颜色选择器、色彩范围
  - 一个普通滤镜参数对话框（如高斯模糊 / Add Noise）
  - 断言：对话框外框 width ≈ `W_dialog`（±0.5）；`W_dialog == min(W_dock, window_avail - 48)`；窗口极窄时钳制不溢出。
- 替换颜色/调色面板行几何：
  - `颜色` 行的标签、hex、3 吸管、色块全部在内容矩形内；`hex + 吸管 + 色块` 组的右缘 = 内容列右缘（±0.5）；组内间距 ≤ 6pt；若换行则行高按实际增加。
  - `Fuzziness/极差/色相/饱和度/明度` 字段右缘与颜色组右缘对齐；字段尺寸 74×24（窄宽按规范）。
  - 断言不存在「中间异常空位」：标签右缘到右侧控件组左缘的距离 ≤ 内容列宽 − 标签宽 − 控件组宽（即全部剩余空间来自标准行间空白，且整个对话框宽度已等于右栏宽，不存在 440 下的额外死区）；更直接断言任意控件不越出外框且无水平滚动。
- 颜色选择器响应式：290/300 下单列、无横向溢出、所有按钮/色板在内容矩形内；≥420 时两列且外框仍 = dock 宽；高度不足时可滚动。
- 曲线可缩放对话框：打开宽度 = dock 宽；保存过旧宽 480 的记录后重新打开被钳制到当前 dock；图方块按内容列宽更新；纵向仍可调。

### 6.2 Curves / Levels 几何与交互

- `curves_panel_content_rail_aligns_channel_graph_and_fields`：Pro/Studio、宽度 250 / 292 / 340 / 540 / 760、缩放 1.0 / 1.5 / 2.0：
  - 通道行、曲线图区（含渐变条）、输入/输出行 三者 left/right 差 ≤ 0.5；
  - 通道分段按钮等宽，最后一项右缘 = rail.right；窄宽回退下拉且右对齐；
  - `输入:` 左贴 rail、`输出` 字段右贴 rail，字段 74/64/52 规范；
  - Properties 中不存在 `Clip to layer below`、`Set Black Point`、`Edit points...`、`Click to add a point...` 节点。
- `levels_and_curves_fields_follow_the_standard_size_and_right_edge` 更新为内容列断言；Levels 增补直方图/输入滑条/字段/输出字段同列断言。
- `curves_dialog_fits_its_graph_and_controls` 在删提示文字、宽度跟 dock 后仍通过。
- 交互不回退：曲线节点增删/拖拽/快速抬起提交/撤销、通道切换、Alt+数字、输入输出字段点击拖拽提交时机、`live_adjust` 一次手势一步历史。
- 右键模式菜单（若采用）：三项可用，铅笔绘制/平滑写 map/切回点；对话框铅笔/平滑测试继续通过。
- 剪贴回归：8/16/32 位像素、撤销/重做、图层面板剪贴线/菜单/快捷键；属性面板无剪贴 toggle。
- 吸管回归：保留模态对话框 `adjust_dialog::tests` 吸管测试；性质面板吸管测试（`curves_properties_white_point_eyedropper_edits_the_layer`、`levels_properties_white_point_eyedropper_edits_the_layer`）改为断言不存在。
- `clipping_indicator_tests` 中 `Edit points to modify the curve` 探针替换为仍存在的控件（如 `Input:` / `Reset to defaults`）；紧凑面板 250 宽滚动可达继续通过。
- 现有 P1 对齐项补 150×24 右对齐断言（Range / Colors / LUT / Preset）。
- 编译耗时：只跑 dev/test 定向模块；`RUST_MIN_STACK=67108864`、`-j 6`；避免 `--release` 测试。

## 7. 验收清单

- [x] **P0**：所有调整层、滤镜、调色面板（A/B/C/D 类）宽度与右侧面板宽度一致，并随右侧面板拖动宽度更新；折叠/极窄窗口按 §3.1 回退不溢出
- [x] **P0**：替换颜色等单列调色对话框中间大空位消失；标签/控件/字段都在同一内容列，无横向裁剪或滚动条
- [x] **P0**：所有调整图层属性面板顶部不再出现 `剪贴到下方图层`；图层面板/菜单/快捷键剪贴仍可用
- [x] **P0**：Curves 属性面板自上而下只有：标题行 → 通道行 → 曲线图 → 输入/输出行 → 重置；无吸管、无模式行、无提示行
- [x] **P0**：通道行、曲线图区、输入/输出行左右外缘一致；等宽分段通道；端点手柄不裁切、不产生横滚
- [x] **P0**：曲线底部啰嗦说明文字在属性面板和对话框都不再显示
- [x] **P0**：Levels 去吸管/剪贴顶部，图/滑条/字段统一内容列
- [x] **P1**：Hue/Sat Range、Selective Color、Color Lookup、Gradient Map、Threshold 对齐项按表格完成
- [x] Color Picker 在 290/300 宽下单列可用、色板换行、可滚动（顶部色域/选项固定可见，底部动作按钮在滚动区外）；Curves 对话框旧宽被钳制，宽度锁右侧面板、仅纵向可调
- [x] 定向测试通过且无新增基线外失败（新增/受影响：曲线对话框、调整编辑器、颜色选择器、滤镜对话框、属性布局、剪贴回归、Tip 网格测试；既有基线失败：brush_panel 5 条、Color Lookup 3 条、color_balance 方向键 1 条、panel_docking 历史用例）；release exe 已出包

## 8. 待确认（默认按推荐执行）

1. **吸管行**：属性面板 Levels/Curves 吸管行全部删除？（推荐：是；模态对话框保留）
2. **模式行**：属性面板不显示 `点/铅笔/平滑`，改用曲线图右键菜单保留功能？（推荐：是；对话框保留原模式行）
3. **通道控件**：按图 2 改为等宽分段按钮，CMYK/窄宽回退 150 右对齐下拉？（推荐：是）
4. **对话框位置**：宽度已等于右侧面板宽；是否还需要默认贴到右侧面板所在列（图 4 红框位置），而不是沿用居中/记忆位置？（推荐：本轮只统一宽度，位置不变；如需贴右另加）
5. **Color Picker 单列化**：宽度跟右栏后，290/300 宽下由两列改单列纵向 + 可滚动是否接受？（推荐：是；否则无法同时满足等宽与不裁剪）
6. **全窗口工作区**：Camera Raw、Filter Gallery、Liquify、Wide Angle、CAF 是否也要压到右侧面板宽度？（推荐：本轮不改，只做 A–D 类；强制等宽需要单列重排，风险较高）
7. **Black & White `Default` 按钮** 是否隐藏、以及 **P2 滤镜说明文字** 是否本轮一起清？（推荐：暂不改，另批）

## 9. 预计涉及文件

- 宽度系统 / 对话框：`crates/ui-egui/src/dialogs.rs`、`panels/panel_docking.rs`、`panels/dock.rs`（若需暴露列宽）
- 滤镜 / 调色：`crates/ui-egui/src/dialogs/filter_dialog.rs`、`dialogs/color_range_ui.rs`、`dialogs/color_picker_ui.rs`、`dialogs/adjust_dialog.rs`
- 调整面板 / 编辑器：`panels/properties.rs`、`dialogs/adjust_editors/session.rs`、`curves.rs`、`levels.rs`、`hue_saturation.rs`、`selective_color.rs`、`gradient_map.rs`、`basic.rs`、`panels/adjust_ui.rs`
- 测试：`panels/props_layout/tests.rs`、`panels/clipping_indicator_tests.rs`、`panels/panel_docking/tests.rs`、`dialogs/adjust_editors/ui_tests.rs`、`dialogs/adjust_dialog/tests.rs`、`dialogs/filter_dialog/tests.rs`、`dialogs/color_picker_ui/tests.rs`（若有）、`control/tests.rs`（dock 宽度）
- 不新增 i18n key；不改引擎、文档格式、图层合成路径。
## 10. 比例与滚动条修正（2026-12-25 第二轮）

按用户红框标注（红线为内部内容区，滚动条在右侧外部）补齐以下几何约束：

- **对称内栏**：Properties 中所有调整编辑器（数值行、下拉/色条、Curves、Levels 等）统一跑在左右各缩进 26 pt 的内部轨道上（`PROPERTIES_ROW_INDENT`，`widgets::with_row_indent` 同时裁左右两侧），标签左缘与标题层名对齐，右缘离面板右边缘 26 pt，滚动条落在右侧留白外部，不遮挡/不挤压控件。
- **重置按钮**：与内部轨道同宽同左右缘（不再铺到滚动条下方）。
- **数值/长控件行**：标签取自然宽度，控件从标签后 8 pt 起拉伸到内部轨道右缘，消除「标签在左、74 pt 框贴最右」造成的中部/右侧死区；`value_field` 的点击、双击、拖拽、滚轮、百分比显示规范不变。
- **Curves**：
  - 属性面板去掉通道行后的第二个 4 pt 间隔（仅保留 4 pt + 图块顶部 2 pt），标题/分隔线到通道行只保留 6 pt；
  - 通道行、图块（竖渐变条+方形图+横渐变条）、输入/输出行、重置按钮共用同一内部轨道左右缘；
  - 图块不再在左右额外缩 5 pt：竖条左缘贴轨道左、方图右缘贴轨道右；
  - `输入:` 与 `输出` 行改为显式左右锚定格子，`输入:` 贴轨道左缘、`输出` 数值框贴轨道右缘，不再用 right-to-left 整组排布导致左缘缩进。
- **Properties 浮卡宽度**：`properties_window` 不再固定 320 pt，改用 `panel_docking::panel_dock_width(app)`（与右侧 dock/调色对话框同宽，随拖动同步）；调整层在浮卡中也隐藏多余的「属性」标签条，只保留单行标题 + ×。
- **其他面板**：Levels、色相/饱和度、可选颜色、渐变映射、黑白、通道混合器、照片滤镜、滤镜库/滤镜对话框等共用 `with_row_indent`/`value_row`/`field_row`，自动获得对称内栏与满宽控件；下拉/色条宽度改为 `ui.available_width()` 随轨道拉伸。

## 11. 第三轮补充（2026-12-25，仅方案，未改代码）

第二轮的 26 pt 内栏仍受宿主滚动条影响：D 工作区属性浮卡宽度固定 320 pt（未跟右侧 dock 290/300 pt），
`ScrollArea` 默认 thin 样式在滚动条显隐时改变 6 pt 内宽，使 Curves/Levels 等宽度缩放；文档属性等非调整正文也未入轨。
完整审计与实施计划见 `docs/custom/PROPERTIES-PANEL-WIDTH-SCROLL-PLAN.md`（外宽统一 `panel_dock_width`、
固定右侧滚动槽 `floating_allocated_width = 0`、所有 Properties/调整面板正文接入固定内轨）。
