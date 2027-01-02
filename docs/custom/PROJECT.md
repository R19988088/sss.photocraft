# PhotoCraft 自定义版：需求、进度与上游跟随记录

> 这个仓库是 **上游 `storytold/photocraft`** 与 **作者 0.23.6 自研功能** 的合并版。
> 目标：既能持续跟随上游更新，又永久保留自研功能。

最后更新：2026-11-10（已跟随上游第二次更新）

---

## 1. 仓库关系

| | 地址 / 位置 |
|---|---|
| 上游（跟随） | https://github.com/storytold/photocraft |
| 本仓库（自定义合并版） | https://github.com/R19988088/sss.photocraft |
| 推送分支 | `custom-merged`（`main` 保持原样） |
| 合并前的自研分支 | 原 `code/` 目录，分支 `liquify-on-023`，HEAD `d0deb14`，版本 0.23.6 |
| 合并工作副本 | 工作区 `E:\000 app\s.PhotoCraft\` 下的 `source/sss.photocraft/`（即本仓库工作树） |

### 当前基线

```
上游快照   storytold/photocraft main, 2026-11-10（第二次跟随）
           工作区版本 0.24.0（自定义版）
上游祖先   2d73f62b0f83fb2330751906f1f034d95e9ab7a8 (2026-10-19)
自研基线   R19988088/S.photocraft  分支 liquify-on-023, 0.23.6, d0deb14
```

详见 `UPSTREAM.lock`。

---

## 2. 需求清单（作者指定，**优先级最高**）

以下四项一旦与上游冲突，**一律以本仓库实现为准**。

### 2.1 多层液化

- 液化是**独立工具类**（`Tool::Liquify`），不是 Filter 对话框
- 支持 `layer` / `group` / `all` 三种范围
- GPU 常驻预览 + CPU 回退
- 确认时以单个历史步提交所有目标图层

**明确要求**：上游的 `Filter › Liquify…` 全窗口对话框**不跟随、不启用**。
这是冻结区，上游改动只能手工挑拣。

### 2.2 压力优化

- 因果滤波：死区、满压校准、弹性曲线、坐标/压力滑动窗口
- 原生低延迟通道（AppKit `install_input` + WinTab）
- 默认值按 C3：**滤波默认开启，弹性 6，稳定度 2**
- **接收按时间、按样本**（2026-11-19，ProCraft 口径）：`StylusFeed` 每个样本带到达时间，
  `Stylus::select` 在 move 自己的时间上插值；抬笔帧用 `held`（笔离开时的读数）收尾，
  `ToolEvent::Up` 走 `release_pressure()`，不再回落到鼠标的 1.0。滤波按 **每个样本**喂，
  不再一帧一条（那会让窗口滞后约 80ms，抬笔尾巴变粗）。
- **dab 间距跟着实际直径**（同日）：`DabBuilder::step_len` = 实际直径 × roundness × spacing%，
  `PathWalker` 用相邻 gap 的均值推进，笔画变细时间距同步变细（重叠密度恒定）。
  旧规则（size × spacing%）会让快笔/轻压读成「间距变稀」。细则见 `AGENTS.md` §5 第 1 条。
- **新接收管线挂在开关上，默认关**（2026-11-19）：`tools.tabletOptimization` → `Stylus::optimized`，
  UI 在 `Preferences › 数位板` 的「数位板优化」。关时完全走旧链路（index 均分 / 每帧一次滤波 /
  末点压力收尾），开才启用上面两条新口径。
- **`使用数位板压感` 开关已移除**：`tools.useTabletPressure` 的 UI 行隐藏，`set` 与加载都强制
  `true`（压感永远开启）；`压感曲线`（方格 + 线性/软/硬）整块从 `工具` 页搬到 `数位板` 页，
  仍存 `tools.pressureCurve`。
- **压感不做窗口平均，抬笔读真实读数**（2026-11-19，修「抬笔有错误的压力提升」）：
  `pressure_window` 默认 5 → 1，加载时强制 1（ProCraft 的压力是原始读数，只有 3 样本一阶软化）；
  抬笔改走 `mapped_pressure()`（同一映射、无窗口、无延迟线），样本取 `held` 而非 `current`。
  旧实现 `filtered_at(clock_ms)` 取的是「窗口均值 + 延迟输出」，笔在抬笔时变细却读到前面较粗的
  样本，所以末段突然变粗。
- **参考项目间距公式的两处刻意差异**：不照搬 `SPACED_SQUARE`(262/256) 与 `extra`(0.5+
  0.174px)，保持 PS 精确密度；ProCraft 的 `speed_spacing` 默认为 0，本仓库不实现速度间距。
- **速度量纲与起笔软化按 ProCraft 对齐**（2026-11-19，用户「要对齐」）：`PathWalker` 改成在
  **每个输入点**结算速度与压力（dab 用段内插值），`StepInput.speed` 变成 0..1（60Hz 一帧位移，
  25 px 起、125 px 满，sqrt 曲线、3 帧平滑），压力走 `SOFTEN_FRAMES=2` 的软化（头几个点渐入，
  之后按帧计低通）。没位移的点（抬笔/原地加压）不软化、不改速度，抬笔压力仍是原始读数。
  细则与测试口径见 `AGENTS.md` §5 第 11 条。
- **笔迹的点取自笔本身**（2026-11-19，「速度还是影响了距离」）：winTab 包的 `PK_X/PK_Y` 进
  `Sample::pos` → `PenSample::pos` → `Stylus::pen_track()`，数位板优化开时由 `canvas.rs` 以系统
  光标的最新位置为锚点铺点（相对换算，不需要窗口原点/DPR）。原来只有 winit 的 cursor（实测
  约 60Hz，一帧一点），快速划动时相邻点被拉成 ~90px 长弦，笔迹就是直线段折线——和 dab 间距无关。
  细则是 `AGENTS.md` §5 第 12 条；这条**不看「数位板优化」开关**，笔有位置就一直用。
- **整树 Apply 时笔页的镜像最后写**（2026-11-19，修「开关打开后点应用又关了」）：Apply/OK 发的是
  整棵树，`tablet.optimization` 与它对应的 `tools.tabletOptimization` 同时在树里（后者还是旧值），
  按 key 顺序 `tools` 在后会把刚打开的开关盖回去。`Session::set_pref` 的整树分支现在把 `tablet`
  镜像留到 `tools` 之后再写；`Preferences::set("")` 也做同样的折叠。

注意：选项栏的 `pressure_size` 快捷开关保持上游默认 `false`。
「每个参数的控制默认 Off」由 `Dynamic::default()` 的 `Control::Off` 保证，两者是不同层级。

### 2.3 笔刷设置

- 面板 8 节：Tip / Basic / Motion / Texture / Color Mode / Wet Edge / Mix / Pigment
- 主/副笔刷双 lane
- 引擎模块：pigment（Kubelka-Munk）、material（grain/wet edge）、
  attributes（33 种颜色属性）、canvas_material、motion、transport
- 渲染算法**整套用自研实现**
- 选项栏不加滑条，只用数值框内拖拽

### 2.4 工具分组集合显示

- 工具栏置顶 4 槽：`[笔刷+铅笔] / [橡皮] / [涂抹] / [液化+模糊+锐化]`
- 液化组位于**第 4 个槽位**
- 选项栏**平铺显示当前工具所在组的全部工具**（不用 flyout）
- 保留上游新增工具：`MixerBrush`、`ArtHistoryBrush`、`Star`

### 2.5 默认工作区模板 D 与工具预设停靠

- 右侧面板自上而下固定为：**颜色（C2 布局）→ 图层 → 画笔 → 工具预设**，颜色之上不再有属性卡。
- 颜色卡的页签组合是 **颜色 | 色板 | 属性**（所有主题一致，2026-11-17）：属性面板
  （`properties`）并入颜色卡当第三页签；渐变、图案（`gradients` / `patterns`）离开颜色卡，
  改为独立的「预置」卡（`dock::Group::Presets`，默认关闭，`Window › Gradients / Patterns`
  照旧打开，菜单勾选与折叠语义不变）。
- `D` 是内置工作区模板（`Window › Workspace` 列表首位、顶栏工作区切换器第一项），也是
  **启动默认**：没有记忆布局（首次启动、新装、Reset Workspace）时一律应用 D
  （`crate::workspace_ui::DEFAULT`，`dock::launch_template` + `dock::restore`）。
  测试进程保留上游起始工作区（`launch_template` 在 `cfg(test)` 下返回 Essentials），否则 D
  不显示属性卡会让所有读属性面板的既有用例整片移位。
- 工具预设从浮动窗口改为**可停靠面板**（`dock::Group::ToolPresets`，面板 id `toolPresets`），
  与画笔面板同一套行为：拖到右侧停靠区、合并成 tab、拖出浮动、Close 关闭都能用；
  `Window › Tool Presets` 走 `window.panel.toolPresets → window.toggle.toolPresets`。
- 画笔面板与颜色面板滑块行原本没有无障碍名的数值框补了 `value_field_named`（如「Size Maximum」
  「Red」）：画笔画板随 D 显示后，`egui_kittest` 的无障碍检查在约 600 个既有用例上整片报错。
- 旧版布局里没有 `panels.tool_presets` 字段，按关闭处理（serde 默认 false）。

### 2.6 画笔面板的选择区（2026-11-16）

- **列表行只画笔迹**：去掉左侧笔尖缩略图和尺寸数字（`brushes_tab::list_row`）；S 形笔迹预览
  从行左边缘 6pt 起、铺到名称列之前（330pt 行宽下比旧版宽 52pt，上限 260pt 防止拉成直线）。
  网格视图不变，仍是笔尖 + 尺寸数字。
- **分组分页**：Brushes 面板一次只显示一个分组；分组标题固定在最上方，左右两个箭头切换分组
  （首尾循环），标题下面的内容单独滚动，每个分组记住各自的滚动位置。筛选框有内容时仍跨分组
  平铺匹配项（一次看全搜索结果）。Brush Preset picker 不分页，仍在一张滚动列表里平铺所有分组。
- **记住分组**：`BrushesPanelState.group` 存当前分组，写入 `Preferences::brush_panel`
  （`{"group": ...}`），启动时恢复；笔刷名本来由 `last_brush` 的 `preset` 恢复，若记住的分组
  已不存在，面板打开该笔刷所在的分组。
- 分页后跨分组拖动只能在当前分组的标题上放下（移到该组末尾）；跨分组整理用 Brush Preset picker。

### 2.7 画笔的历史记录 / 颜色替换开关（2026-12-03）

- 工具栏不再有独立的「颜色替换」和「历史记录画笔」按钮：两者改为 **画笔选项栏最右侧**（对称 ♡ 之后）
  的两个独立开关按钮，图标沿用原来的 `brush-replace` / `history-brush`；两个开关**允许同时打开**。
- 开关存在 `ToolOptions::brush_history_mode` / `brush_replace_mode`（serde 默认 false，旧文件与旧预设不受影响）；
  Reset Tool 会把它们连同颜色替换的设置一起复位。
- 画笔描边按开关分发：历史 → `paint.historyBrush`；替换 → `paint.colorReplacement`；双开 →
  `paint.historyReplace`（新命令：只在与取样色匹配的像素上，用颜色替换的混合模式写入历史记录源像素，
  即「历史记录画笔 + 颜色替换」的叠加；实现在 `photocraft-paint/src/replace.rs` 的
  `history_replacement_effect`，与颜色替换共用 `matching_weights`）。
- 选项栏：画笔本身的 Size / Opacity / 对称 / 两个开关位置固定；替换开启时，颜色替换的 **Mode**
  在原 Mode 槽里替换绘画 Mode（同宽 96，后面的不透明度不动），取样 / Limits / 容差 / Anti-alias
  追加在两个开关的右侧；历史开启时「源：…」同样追加在右侧（规范：颜色模式只在该状态替换，
  其余颜色属性与不透明度只向右增加，不移动已有控件）。
  快捷键 B 只到 Brush / Pencil / Mixer Brush，Y 只到 Art History Brush；
  两个旧工具仍保留在 `Tool::ALL` 里（旧文件、`ui.set` 兼容），但没有工具栏槽位与快捷键。
- 测试：`brush_modes_tests.rs`（开关独立、三种描边命令、双开像素、Reset Tool）、
  `replace.rs::history_replacement_restores_the_source_only_where_colours_match` 与 engine 的同名命令测试。

### 2.8 D 工作区的固定面板与标题栏屏幕模式（2026-12-03）

- D 工作区是固定的绘画布局，不再作为可随意拆分的起点：
  - 工具栏不显示 Hand / Rotate View 与 Zoom 两组（即使 `toolbar.hidden` 为空也强制隐藏；其他工作区不受影响）。
  - Window 菜单不列出画笔、通道、颜色、图层、路径、属性、色板、工具预设八项
    （`workspace_ui::D_FIXED_MENU_IDS`），其余工作区照常列出。
  - 对应的三张右侧卡片（Color / Layers / Brushes）不允许关闭：`window.panel.close`、
    `window.panel.group {operation:"close"}`、`Close Others` 都被拒绝；面板标签的右键菜单与
    组标题的 ⋯ 菜单不再显示 Close / Close Tab Group 行。
- 标题栏：屏幕模式按钮（`app-window`）从工具栏 footer 移到放大镜（search）左面；
  它与 Brush Settings 图标的间距由 6 点增至 12 点（2 倍）。工具栏 footer 只留 Quick Mask。
- 测试：`every_theme_has_the_screen_mode_button_in_the_title_bar`、
  `the_default_workspace_hides_hand_and_zoom_even_when_unhidden`、
  `the_default_workspace_leaves_its_fixed_panels_out_of_the_window_menu`、
  `the_default_workspace_refuses_to_close_its_fixed_panels`。

### 2.9 浮动卡片的 tab 条与空状态栏（2026-12-05）

- 图标条唤出的那张面板卡（面板还没进右侧大面板时的那一张）不再用「History + x」的小标题条：
  卡片直接画成 dock 自己的面板——`t.dock` 的 tab 条 + 面板名（`tl!` 本地化）+ 条尾的手柄短线，
  正文按 dock 的 `body_margin` 内缩，卡片是 `t.card` 面 + `float_stroke`/`float_shadow`、
  方角（`panels/floats.rs::panel_card`）。没有标题栏、没有关闭按钮，也没有标题条上的三个点；
  开关只有图标条那个按钮（`rail_click` → `floats::open_panel`），卡片上不再需要第二种关法。
  tab 条本身就是拖动把手，卡片仍夹在窗口内。
- 画布右下角的状态条（`panels/status_bar.rs`）只在真会画出东西时出现：Fit（仅 Studio）、
  后台任务进度、Redrawing、CPU 渲染原因、错误消息。只是打开了一个文档不再让它出现——之前
  Pro 主题下会留一个 12×24 的空灰框（用户截图里画布右下角的「小块」）。
- 测试：`status_bar_tests::a_bar_with_nothing_to_say_is_not_drawn`、
  `panel_float_tests::the_card_the_rail_floats_a_panel_in_wears_the_docks_strip_and_no_close_button`、
  `panel_float_tests::a_dragged_card_keeps_its_place_in_the_window`。

### 2.10 空格连滑与滑行距离（2026-12-05）

- 修 bug：按住空格第一次拖拽有惯性、不松空格第二次就没有。`prefs/flick_pan.rs::frame` 原来把
  任何 `Event::Key { pressed: true, .. }` 都算「打断滑行」，而空格按住时系统会一直发键盘自动
  重复（`repeat: true`），于是滑行的第一帧就被停掉。第一次拖拽通常落在键盘重复延迟里，所以
  看起来「第一次有、后面没有」。现在只认 `repeat: false` 的新按键（真正的另一次按键仍会停滑行）。
- 滑行距离跟着手的快慢走（2026-12-05 下午再调）：滑行初速 = 松手速度 × 1（`GAIN`），按 τ 0.16 s
  衰减，所以 300 pt/s ≈ 48 pt、600 ≈ 96、1200 ≈ 190、1800 ≈ 286；只有 2500 pt/s 以上的猛甩才吃到
  **400 pt** 的上限（`MAX_DISTANCE`，原本 200/140 两档是「快慢一律夹成同一段」的老口径）。
- 测试：`canvas::tests::a_second_space_pan_glides_too`（两次空格拖拽、其间夹一次空格重复事件，
  两次都要滑行）、`flick_pan::tests::a_very_fast_flick_settles_within_the_cap`、
  `flick_pan::tests::faster_releases_glide_further`（300/600/1200/1800 pt/s 越拖越远，猛甩封顶）。

### 2.11 选项栏的尺寸控件统一（2026-12-05）

- 用户口径：图1（Spot Healing 等工具的选项栏）大半截是「白色圆点笔尖 + 下方数字 + 右侧
  chevron」的老式 chip，要点开才见完整笔刷库；要全部对齐图2（画笔栏）的「大小: + 矩形数字框」。
- 实现：`panels/options_bar.rs` 里原来调用 `brush_controls::brush_preset_chip` 的两处都换成
  `opt_label(ui, tl!("Size"))` + `widgets::value_field_integer(size, 1..=MAX_BRUSH_SIZE, "px", 76.0)`
  （同一个 `commit_gesture`，一次手势一条 `tools.setBrush`）。覆盖 `options_bar.rs` 那条分支的
  全部工具：SpotHealing、Remove、Healing、CloneStamp、PatternStamp、HistoryBrush、
  ArtHistoryBrush、Dodge、Burn、Sponge、BackgroundEraser、ColorReplacement、QuickSelection，
  以及 Pencil（Pro 主题下原先只有 chip 表达尺寸，现在两种主题都显示数字框）。
- 老控件整个删掉：`brush_controls::brush_preset_chip`、`panels::brush_chip_tests`、
  `brush_picker::chip_id()`/`on_chip()`，`canvas/paint_mouse.rs` 里「点在 chip 上不算外部点击」
  的条件一并去掉。Brush Preset picker 从此只从画布右键（`has_brush_picker` 的工具）与 Brushes
  面板进入；Quick Selection 的右键是它自己的选择菜单，因此它不再有 picker 入口（与 Photoshop
  的 Quick Selection 一致；如要保留入口，可再加回一个不占位的按钮）。
- 测试：`panels::options_bar::size_field_tests::every_chip_tool_opens_with_the_size_field_instead`
  （14 个工具逐个断言：栏首第一个数字框就是当前笔刷的尺寸、且没有 “Brush Preset picker” 按钮），
  同文件 `#[ignore]` 的 `render_the_size_field_bars_for_visual_inspection` 存三张 PNG 供目检；
  `canvas_menu_tests::quick_selection_shows_the_size_field_and_its_right_click_opens_the_selection_menu`
  取代旧的 chip 开合用例。

### 2.12 首页最近使用改为 C3 日历模式（2026-12-05）

- 用户口径：看 C3 的日历模式，把首页「最近使用」换成日历；PC/Mac 长按进入大图；不要 C3 那套
  复杂顶部菜单，继续用现有右键；左侧是时间轴，点击切换；注意性能，不要浪费资源。
- 布局：新增 `crates/ui-egui/src/home_recent_calendar.rs`。内容区从上到下是「最近 7 个文件」
  一行（clock 角标）、月份标题、周日起始的 7 列月历；只给有文件的日期画封面，多文件日右侧
  叠两条同一缩略图的裁切窄条并显示数量角标，今天用 accent 描边，空格只画淡日期数字。
- 时间轴：左栏 Learn 之后插入 `home_recent_calendar::rail`，先「Recent」，再按年份列出 1–12 月；
  无文件月份 dim 且不可点；年标题跳到该年最新有文件的月份；点月份设 `state.month`、清日条、
  滚回顶部并切回日历。`State.month = None` 表示跟随最新文件月。
- 长按：同一套手势用于最近行、月历格和日条条目。鼠标按住 0.45 s（`LONG_PRESS_SECONDS`）
  在仍按住时弹出大图；拖动超过 6 px 取消，避免滚动手势误触；触摸用 `Response::long_touched`。
  触发后 `suppress_click_until` 防松手时再打开文件。
- 大图预览：全屏黑遮罩 + 居中大图（窗口 72%×62%），日期行（多图带 `n / total`）、文件名、
  左右 chevron 和 ←/→ 切换，Esc/点空白关闭，点图打开文件；右键仍是「从最近移除 / 清除最近文件」。
  C3 预览里的左时间轴、底部缩略图条和顶部卡片菜单没有搬。
- 性能取舍：`CalendarData` 只按本机时区的文件修改日期分组并保存路径，重建条件为 Recent 列表
  签名变化、跨天或距上次 ≥60 s，绘制时不再 `metadata`；只为有文件的格子请求缩略图，复用
  `home_recent_ui` 的单并发 256 px 后台加载。预览单独按 1024 px 上限解码，同一时间只允许 1 个
  pending，先用 256 px 缩略图占位，纹理最多缓存 8 张；磁盘 key 每个预览会话只 stat 一次，
  解码失败的文件按 key 记住，避免每帧重试。打开中的文档用 `photocraft_compose::thumbnail(…, 1024)`
  按 revision 缓存。
- 视图：保留列表作为第二视图；头部切换按钮默认日历。旧的卡片网格、拖放卡、`OpenDialog`
  分支删除，Open/Remove/Clear 统一走 `apply_recent_action`。
- 验证：`cargo check -p photocraft-ui-egui --tests` 通过；本机 rustc 会在默认 debuginfo 下
  链接测试二进制时 OOM，改用 `CARGO_PROFILE_TEST_DEBUG=0` 后
  `cargo test -p photocraft-ui-egui --lib home_recent` 29 passed（含
  `canvas::tests::home_recent_entries_can_be_removed` 与日历/列表切换）。另有两个 `#[ignore]`
  截图测试（`render_calendar_for_visual_inspection`、`render_long_press_preview_for_visual_inspection`）
  已实际渲染核对：最近行、月历、时间轴、日条和预览层均正常。

### 2.13 首页 TIFF 缩略图补大图路径（2026-12-05）

- 现象：部分 TIF 在首页没有缩略图。根因是 `home_recent_ui::load_scaled_image_bounded`
  对磁盘缩略图统一设了 64 MB 文件上限、4096 px 边长/16.7 MP、解码后 64 MB 分配上限；
  6000 × 4000 的扫描 TIF（未压缩 RGB8 已 72 MB）和多页/16 位/CMYK TIF 会在解码前
  被 `LimitExceeded` 拒绝，失败结果还会缓存成 `texture: None`。
- 修复：`.tif/.tiff` 改走专用 `load_tiff_scaled_bounded`，文件上限放宽到 256 MB。先查
  `tiff_info` 的 reduced-resolution / pyramid 页，取长边 ≥ 目标尺寸且 ≤ 8192 的最小页；
  没有可用金字塔页时用 `TiffBands` 分带解码，按目标像素对每条带做最近采样，不再把整张
  高分辨率图展开成 RGBA。分带组预算 256 MB；超过 256 MB 的文件仍留占位图。
- 回退：扩展名是 `.tif` 但实际是别的格式时，新路径失败后仍会落到通用解码器（≤64 MB）。
- 验证：`home_recent_ui::tests::tiff_wider_than_generic_limit_gets_a_thumbnail`
  （5000 × 300 无金字塔，走分带）和 `tiff_pyramid_reads_a_reduced_page`
  （同尺寸带金字塔，走 reduced 页）均通过；`home_recent` 全组 31 passed / 2 ignored。

### 2.14 首页日历：大 TIFF 缩略图预算与多图日圆角（2026-12-06）

- 现象：6 月的 7 / 9 / 14 三天始终是文件占位图，21 / 23 日正常。根因是 2.13 的
  `MAX_TIFF_THUMBNAIL_FILE_SIZE = 256 MB`：这三天的文件是 269 MB / 341 MB / 275 MB，全部
  超过上限；21 日 253 MB、23 日 137 MB 在上限内。`load_tiff_scaled_bounded` 在函数开头
  直接返回 `None`，所以和文件内容是否损坏无关，永远不会有缩略图。
- 修复：整文件读取预算 256 MB → **1 GiB**（`TIFF_THUMBNAIL_DECODE_BUDGET` 仍是 256 MB /
  每条带组，未放宽）；单并发加载 + 持久缓存保证只解码一次。超过 1 GiB 的文件仍留占位图。
- 多图日右侧窄条：`paint_stack` 的窄条原来用 `painter.image` 方角贴到格子右缘，把
  `paint_cover` 画出的 10 px 圆角盖成直角。最右一条改用
  `egui::epaint::RectShape::filled(...).with_texture(...)` + `CornerRadius { ne, se: CELL_RADIUS }`
  只圆右侧两角（egui 按条宽把半径夹到 w/2，视觉上与封面圆角一致），内侧窄条不动。
- 加载顺序：十二个月全部布局在 `ScrollArea` 里，原来所有有文件的格子每帧都请求缩略图，
  单并发队列按绘制顺序从 12 月排到 1 月；滚到 6 月时前面的几十张大图先解码（每张 2–4 s），
  看起来像「刷新不出来」。现在 `draw_day` / `paint_recent_cell` 只在视口内（上下各预取
  一行）请求，`pump_thumbnail_results` 每帧把已完成的结果写回纹理，滚到哪个月就优先解哪个月。
- 验证：新增 `home_recent_ui::tests::tiff_over_the_old_256_mb_cap_gets_a_thumbnail`
  （用 700 MB 的 `file_len` 走一遍真实小 TIFF，旧代码会在这里返回 `None`）；
  `home_recent` 组测试与截图测试复核。

### 2.15 首页缩略图原位展开动画（2026-12-07）

- 长按预览：`Preview` 记录被按缩略图的 `anchor` 与 `opened_at`；`show_preview` 用
  `PREVIEW_OPEN_SECONDS = 0.24` + cubic ease-out，把托盘 / 图片框从 `anchor` 插值到居中的
  大图位置。图片用 `cover_uv` + 圆角 10→0 的 `RectShape` 绘制，首帧等同缩略图、全过程不拉伸；
  黑遮罩 alpha 0→198 淡入，文字和左右箭头从 progress 0.62 起淡入。动画期间禁用点击、右键、
  方向键与条目切换，避免半途换图。
- 多图日条：按 C3 源码 `Sources/Bookshelf/BookshelfHomeView.swift` 的
  `BookshelfStripCollapseGeometry` / `BookshelfCalendarDayStripCard` 原实现移植：
  `scaleEffect(x: 0.22→1, anchor: .center)` + landing offset 让面板从日格中心左右长开；
  spring `response: 0.34, dampingFraction: 0.82`（有轻微回弹，0.85 s 后吸附）。
  每张卡 `offset(x: -14→0)` + opacity，spring `0.30 / 0.82`，按 `0.035 s * index` 依次滑入；
  阴影透明度 0.18→0.42、半径 6→14 随展开变化。动画中禁用条目点击与长按。
- 长按预览的 0.24 s 放大是 PhotoCraft 额外效果：C3 原版预览层明确“图片层不做尺寸动画”，
  只做 0.18 s 整体淡入；这段是否保留待验收。
- 验证：`day_strip_reveal_uses_c3s_collapsed_scale_and_spring`（22% 起始宽度、回弹、0.035 s 延迟）、
  `preview_opens_out_of_the_pressed_thumbnail`；`home_recent` 组 47 passed / 4 ignored。截图测试
  `render_day_strip_unfold_for_visual_inspection` 写
  `photocraft-home-strip-unfold-visual.png`。
- 收回动画：点外部、Esc、右上角 × 不再瞬间删除日条，而是给 `Strip` 置 `closing_at`，用 C3
  `spring(response: 0.30, dampingFraction: 0.90)` 把 `scaleX` 从 1 弹回 0.22、每个卡片按同一
  `0.035 s * index` 反向滑出；面板 opacity 保持 1 到 0.16 s，再用 `easeIn(0.12)` 淡到 0，0.30 s
  后移除。展开未吸附（< 0.85 s）时点外部不关闭，避免动画中途被截断。
- C3 源码副本在 PC `E:\000 app\sssp_c3`（无 `.git`，未同步任何远端）。
- 选中日内缩蓝框去掉：日条打开后 `selected_day` 不再在格子内画 1.6 px `t.accent` 描边，悬停描边
  也对选中格关闭；选中状态只由日条本身表达。

---

## 3. 进度

### 已完成

| 项目 | 状态 | 提交 |
|---|---|---|
| 三方基线环境（上游基线 / 自研 / 上游新版） | ✅ | `f854202` |
| 四项自研功能移植 | ✅ | `dd54ac2` |
| 画布投影跟随旋转但光始终朝下 | ✅ | `a3194d4` |
| Esc 复位旋转角度 | ✅ | `a3194d4` |
| Esc 按住拖动导航（原 Shift 改为 Esc） | ✅ | `a3194d4` |
| 浮动面板投影 | ✅ | `a3194d4` |
| 解除过度净化（both_axes / 混色 / 湿边 / 颜色抖动 / 混合模式 / 间距 / 翻转抖动） | ✅ | `89fd09d` |
| 纹理采样改双线性 | ✅ | `89fd09d` |
| 间距用抖动前直径 | ✅ | `89fd09d` |
| 双笔刷合并方式对齐 C3 | ✅ | `13dd1e4` |
| 三种混色模式对齐 C3 | ✅ | `13dd1e4` |
| 模糊顺序（先模糊再混色再沉积） | ✅ | `13dd1e4` |
| 可分离高斯模糊 | ✅ | `f77c2a0` |
| `blurColorTarget` 与笔画起点比较 | ✅ | `f77c2a0` |
| 旧版色板（C2 布局）的实线/图案来源与吸管采样图案 | ✅ | 未提交（工作区） |
| 颜料混合强度 `painting.pigmentMixStrength` + 颜色面板菜单滑条 | ✅ | 未提交（工作区） |
| `pm.lut` 作为颜料混色的统一底层（涂抹 / 湿料拖色 / 传输 / 沉积） | ✅ | 未提交（工作区） |
| HEIC/HEIF 打开能力默认开启（`default = ["heif"]`，纯 Rust heic-rs，无需系统 libheif） | ✅ | 2026-11-14 |
| Windows 绿色版：默认 `portable-default`，数据跟着 exe（`PhotoCraftData\`），不写 `%APPDATA%` | ✅ | 2026-11-14 |
| 右侧面板模板 D（颜色→图层→画笔→工具预设）+ 工具预设改为可停靠面板 | ✅ | 未提交（工作区） |
| 便携包 `dist\photocraft-0.24.0-windows-x64-portable-panels-d.zip`（静态 CRT，含上述改动） | ✅ | 2026-11-14 |
| 颜色面板菜单恢复显示模式（C2/色相立方体/亮度立方体/色轮/灰度·RGB·HSB·CMYK·Lab·Web 滑块，选择记入偏好） | ✅ | 未提交（工作区） |
| 便携包 `dist\photocraft-0.24.0-windows-x64-portable-panels-d2.zip`（含显示模式菜单） | ✅ | 2026-11-14 |
| 颜色面板菜单改为窄版两页（第一页十种显示模式，第二页混合强度/复制/色谱，底部圆点翻页） | ✅ | 未提交（工作区） |
| 便携包 `dist\photocraft-0.24.0-windows-x64-portable-panels-d3.zip`（含两页窄菜单） | ✅ | 2026-11-14 |
| 画笔的历史记录 / 颜色替换两开关（选项栏右侧，可同开；工具栏移除两个独立工具） | ✅ | 2026-12-03 |
| D 工作区固定面板（隐藏 Hand/Zoom、八项菜单不出现在 Window、三张卡片不可关闭）+ 屏幕模式移入标题栏 | ✅ | 2026-12-03 |
| 混合画笔接受压力：Opacity（笔刷不透明度 × Transfer 每 dab 上限，含笔压）与 Mix（Mix 节 Strength × 混合强度曲线） | ✅ | 2026-12-05 |
| 图标条唤出的面板卡改为 dock 的 tab 条（无标题栏/无关闭按钮）+ 空状态条不再显示 | ✅ | 2026-12-05 |
| 首页最近使用改为 C3 日历模式（最近行 + 月历格 + 左侧年月时间轴 + 长按大图） | ✅ | 已提交（clean-inwindow） |
| 首页大尺寸 TIFF 缩略图（金字塔页 / `TiffBands` 分带采样，1 GiB 文件预算 / 256 MB 带组预算） | ✅ | 已提交（clean-inwindow） |
| 首页单日多图横条：C3 原位展开 / 收回动画（含右侧圆角修复、选中内框移除） | ✅ | 已提交（clean-inwindow） |

**pm.lut 底层细节**（对照 `sssp_c3/backup/minimal_20261020_131735`，Swift/Metal 的 C3）：

参考版里所有**颜料色**的混色都收敛到一个函数：`pmPaintMix` → `pm_lerp`（38 波段 Kubelka-Munk，表是 32×32×320 的 `PM_lut.bin`），
alpha / 覆盖率始终由各自的管线负责（`pigmentMergedPixel`、`carrierTransportResult`、`transportC2LiquidColor`、
`mergeLayerTileKernel`）。这边的对应：

- `paint/src/pigment.rs`：新增 `lerp(from, to, t)`（= 参考版 `pm_lerp`：≤0.025 纯线性，之后按 0.025–0.16 的闸进入 KM）；
  `paint()` 改为调用它，公式与参考版 `pmPaintMix` 逐字对应（`support = smooth(0.02,0.22,dst α)`、`weight = strength * support`）。
- 沉积：`render.rs::lane_composite`（含半透明、软边、双笔刷副色、任意混合模式之后）。
- 混色 / 涂抹传输：`transport.rs` 的 V1/V2/V3 与 `over_carried`。
- **涂抹工具**：`retouch::Smudge` 新增 `with_pigment()`，颜色过 LUT、alpha 仍走原来的线性预乘混合；
  强度取自 `brush.pigment_mix_strength`（引擎 `paint.smudge` 直接读 session 笔刷，实时预览与提交同一份设置）。
- **湿料液态拖色**：`pigment_material::shade` 的 liquidity 混合改走 `pigment::lerp`（参考版
  `transportC2LiquidColor` 本来就不设强度闸，这里保持一致）。
- 不经过 LUT（与参考版一致，不是遗漏）：图层合成 / 图层混合模式 / 图层不透明度（`color/src/blend.rs`、`compose`）、
  桶填充、渐变与形状填充、液化、调整层、模糊与锐化。参考版的这几个 shader 里也没有 `pm_lerp`。
- 性能：`pigment::paint` 在 `strength*support ≤ 1e-4` 时直接返回、`lerp` 在 ≤0.025 时不查表，
  `render.rs` 保留 `pigment_mix_strength <= 0.0` 的 `native_only` 快速路径；单次混色 2 次查表，只在笔刷尺寸的 dab 内发生。

**色板移植细节**（对照旧版 `crates/ui-egui/src/color_panel.rs`）：

- 来源切换在 **C2 颜色** 布局左侧来源列（对照 C3 `SampledSourceStack`，面板菜单默认就是 C2）：
  上面是采样图案（`c2-pattern`），下面是单色色块 + 互补色（`c2-solid` / `c2-complement`），
  点击色块直接切换，**没有**顶部 `实线 / 图案` 文字按钮。图案模式下用吸管在画布上采样：
  `canvas::cursors::sample_eyedropper` 调 `document.samplePattern`（旧版同样逻辑），⌥ 采样图案、⌥ 之外按旧版行为。
- 图案模式不要求先采样：未采样时点上面的图案块同样进入图案来源，笔画直接输出单色前景色
  （`paint.stroke` 不再报 “sample a pattern with the eyedropper before painting”）；采样到方块后自动改画图案。
  图案块在有方块时显示方块预览，没有方块或单色接管时显示实际输出的单色。
- **颜色值移入右键菜单（面板菜单）**：C2 面板顶部不再显示十六进制色值；右键菜单第一页顶部是
  `#` + 可输入色值框 + `复制` / `确定`。输入期间不改颜色，按 Enter 或点 `确定` 才提交到当前实色
  （前景色，或正在编辑的背景色），图案模式下提交即把输出切回这个纯色（`pattern_solid = true`）；
  `复制` 复制字段里的合法色值（不带 `#`，非法时复制当前色）。每次重新打开菜单，字段重置为当前色。
- 图案采样后按笔刷大小取原生分辨率方块存在 `brush.sampled_pattern`，绘制时原样还原，不经过缩略图。
- 采样同时把方块的平均色（按 alpha 加权，取整到文档位深）设成前景色：颜色面板的色块/十六进制/场
  因此显示一个平均色（参考版色板同口径），单色笔画画的就是这个值；全透明方块不改前景色。
- 取纯色（场地/滑条/色块/数值）**不退出图案来源**：`brush.pattern_solid = true`，图案保持选中、笔画
  输出这个纯色（单色输出），采样块保留；再点上面的图案块或重新采样恢复图案输出（`pattern_solid = false`）。
  （点下面的单色色块 / 互补色则退出图案来源，回到单色模式，与 C3 的 `onSolidSelected` 一致。）
- `混合强度` 在颜色面板右键菜单里（旧版位置），写 `painting.pigmentMixStrength`（0–100），
  引擎在偏好变化时同步到 `brush.pigment_mix_strength`（0–1），随机重启保留；
  不随无关偏好变动覆盖笔刷自身值。
- 底部「绘画设置…」入口按要求未移植。
- 性能：图案预览改为按采样块缓存一张最近邻纹理（旧版每帧 784 个矩形），采样只渲染笔刷大小的方块。

**测试**：`photocraft-paint` 207 全绿，`photocraft-engine` 3298 全绿，全工作区编译通过。

### 待办（需要作者决策）

| 项目 | 影响 | 说明 |
|---|---|---|
| 默认笔尖数学改 `c3_tip_math = true` | **会改变所有现有预设的观感** | 现在是 Photoshop 实测模型（软笔尖外溢到 2.17R），C3 是归一化高斯 |
| 笔刷光栅化 GPU 化 | 工作量约 900 行 WGSL | 现在盖印/颜料/混色/笔触合成全在 CPU |
| 散布副本各自抖动 | 改后观感变化 | C3 是「同一颗 dab 挪几个位置」，现在是「几颗不同的 dab」 |
| `anchor_smooth` 两级 EMA | 不改观感（当前是死字段） | C3 用它做基座与方向偏移的低通 |
| V1/V3 混色模型细节 | 会改观感 | 已在 `13dd1e4` 对齐主要部分 |
| 画布投影参数 | 可调 | 已按 C3 对齐（10pt / 8pt / 0.14），如需更浓可调 |

---

## 4. 跟随上游的固定流程

### 4.1 上游更新后

```bash
# 1. 下载上游新快照（tgz 比 git clone 稳）
curl -L -o /tmp/upstream.tar.gz \
  https://codeload.github.com/storytold/photocraft/tar.gz/refs/heads/main
mkdir -p /tmp/upstream && tar xzf /tmp/upstream.tar.gz -C /tmp/upstream --strip-components=1

# 2. 记录新基线
#    更新 UPSTREAM.lock 里的 upstream.commit / upstream.date

# 3. 定点合并（不要整体覆盖）
#    crates/paint/ 和 crates/ui-egui/ 这两块绝对不要整目录覆盖
```

### 4.2 合并边界

**冻结区**（上游改动不自动接受，只手工挑拣）：

- `crates/ui-egui/src/dialogs/liquify_ui.rs` — 上游 Filter 对话框，不启用
- `crates/engine/src/cmd/distort_cmds.rs` 的 `liquify` 部分
- `crates/ui-egui/src/dialogs/distort_ui.rs` 的 liquify 部分

**自定义区**（以本仓库实现为准）：

```
crates/paint/src/tablet_pressure.rs
crates/paint/src/material.rs
crates/paint/src/pigment.rs
crates/paint/src/pigment_material.rs
crates/paint/src/attributes.rs
crates/paint/src/canvas_material.rs
crates/paint/src/motion.rs
crates/paint/src/transport.rs
crates/ui-egui/src/panels/brush_sections.rs
crates/ui-egui/src/panels/brush_panel.rs
crates/engine/src/cmd/edit_scope.rs
crates/engine/src/cmd/cached_transform.rs
```

### 4.3 合并后必跑

```bash
cargo check --workspace --lib
cargo test -p photocraft-engine --lib
cargo test -p photocraft-paint --lib
```

### 4.4 已知的预期失败

`crates/paint/src/brush_tests.rs` 里有一批上游断言会因为
`bounded_for_render` 的设计而失败。判断标准：

- 若失败项来自 `bounded_for_render` 主动关闭的特性（Pose / 画笔投影 /
  Tilt Scale / 轮廓 / Build-up / 指数平滑）→ **预期**
- 否则视为真 bug，要修代码而不是改测试

`bounded_for_render` 关闭清单（C3 没有的功能）：

```rust
pose.enabled = false
canvas_material = None
saturation_record_strength = 0.0
saturation_preserve_output = 0.0
flip_x = false; flip_y = false
shape_dynamics.brush_projection = false
contour = None
noise = grain.is_some()
shape_dynamics.tilt_scale = 0.0
build_up = false
smoothing.enabled &= smoothing.pulled_string
```

**不要**再往这个清单里加 C3 有的功能（曾经误加了 `both_axes`、
混色参数、湿边抖动、颜色抖动、混合模式、间距、翻转抖动，已全部解除）。

---

## 5. 与 C3 的数学对照

完整的逐项对照见 `docs/custom/BRUSH-C3-AUDIT.md`（473 行）。
摘要：

| 领域 | 一致度 | 备注 |
|---|---|---|
| 笔尖与形状动力学 | 高 | `c3_tip_math=true` 时逐行等价 |
| 颗粒 | 高 | 只差噪声哈希函数（C3 自己注明不追求逐位一致） |
| 湿边 | 高 | 8 个函数逐条对齐，常数一致 |
| 运动/惯性 | 高 | tiltDelay、inertia 分叉 1:1 |
| 散布 | 中 | 公式一致，随机序列不同 |
| 纹理 | 中 | 采样已改双线性；`c3_math` 默认仍 false |
| 混色传输 | 中 | V1/V2/V3 已按 C3 重写 |
| 双笔刷 | 中 | 合并方式已对齐；强度作用点仍不同 |

---

## 6. 目录结构

```
source/sss.photocraft/           ← 本仓库工作树（工作区 = E:\000 app\s.PhotoCraft\）
├── UPSTREAM.lock                跟随上游的锁文件
├── docs/custom/
│   ├── README.md                快速索引
│   ├── MERGE-DIFF.md            三方差分清单（354 行）
│   └── BRUSH-C3-AUDIT.md        笔刷逐项对照（473 行）
├── crates/
│   ├── paint/                   笔刷引擎（自研为主）
│   ├── engine/                  文档/命令/历史
│   ├── ui-egui/                 界面
│   └── ...
└── dist/                        构建产物（不入库）
```

---

## 7. 构建

### macOS ARM release

```bash
cargo build --release -p photocraft
```

产物：`target/release/photocraft`

打成 .app 见 `packaging/macos/package.sh`，或手动：

```bash
VERSION=$(grep -m1 '^version' Cargo.toml | sed 's/.*= *"//;s/"//')
APP=/tmp/pc-app/PhotoCraft.app
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/photocraft "$APP/Contents/MacOS/PhotoCraft"
cp assets/app-icon/photocraft.icns "$APP/Contents/Resources/PhotoCraft.icns"
cp NOTICE ATTRIBUTION.md "$APP/Contents/Resources/"
sed -e "s/@VERSION@/$VERSION/g" -e "s/@SHORT_VERSION@/$VERSION/g" \
    -e "s/@BUILD_SHA@/custom/g" packaging/macos/Info.plist.in > "$APP/Contents/Info.plist"
printf 'APPL????' > "$APP/Contents/PkgInfo"
codesign --force --sign - --options runtime \
    --entitlements packaging/macos/entitlements.plist "$APP"
```

**注意**：release 构建需要约 10 GB 磁盘。`target/debug` 会占 20 GB 以上，
构建 release 前建议先 `rm -rf target/debug`。

---

## 8. 上游跟随记录

| 日期 | 上游改动 | 重叠文件 | 结果 |
|---|---|---|---|
| 2026-11-09 | 首次导入基线（0.20.1） | — | 四项自研功能全部移植 |
| 2026-11-10 | 221 个文件修改、32 个新增 | 4 个 | 逐个重放我们的增量 |
| 2026-12-09 | 上游 0.24.4（`fdbd05c`，11-10 以来 12,432 个提交、4,902 个文件） | 预演 217 个冲突文件 | 不整包合并；定点挑拣「走线步数上限」+「尺寸淡出终止」；第二轮选区/蒙版四项（#12777 / #9748 / #10644 / #12292） |

### 2026-12-09 上游体检（0.24.4，为什么没有整包合并）

`main` 还是 11-10 快照。上游这一个月把 `crates/engine` 拆成了 `engine-core / engine-paint /
engine-vector / ops / raster / format / …`（25 个 crate），`ui-egui` 从 935 个文件涨到 1838
个。用 `git merge-tree --merge-base=967e8f9 clean-inwindow upstream-20261209` 预演：**217 个
冲突文件**；我们改过的 627 个文件里有 **396 个**在新树中已无同路径（整目录重排），硬合会把
自定义笔刷 / 压感 / UI 链整段带走。按 4.2「定向合并」处理，不换基线；`upstream-20261209`
分支留着做对照。

这次挑进来的两条都在 `crates/paint/src/dynamics.rs`，测试见 `walker_budget_tests`：

- **走线步数上限**（上游 #8957 / #11195）：`MAX_DISTANCE_STEPS_PER_SEGMENT = 1<<20`、
  `MAX_STEPS_PER_STROKE = 1<<21`。11 月我们的曲线 walker 把它们丢了——一次 1e9 px 的指针
  跳变会缓冲几十亿个 dab。命中单段上限时跳过本段余下路径、间距从段末重新起算；整笔上限在
  `emit` 里兜底（正常笔画碰不到）。
- **尺寸淡出终止**（上游 #17312）：`shape_dynamics.size` 的 control 是 Fade / DistanceFade、
  `minimum <= 0`、`base_diameter <= 0` 时直接不出 dab。本仓库把 Fade 读成 `DistanceFade`
  （C3 口径：32 × size × spacing 的行程），所以两种 control 都判；否则 0.5 px 的半径地板会
  一路点到笔尾，长笔画白付几千个空 dab。

### 同类修复的性能对照（2026-12-09）

| 主题 | 上游 | 本仓库 | 结论 |
|---|---|---|---|
| dab 间距 | #17310 / #17311：`max(0.5, 直径 × roundness × spacing)`，间距跟着淡出的尺寸走 | 同一条律（`DabBuilder::step_len`），另把 tilt_size 的加宽算进直径；推进用相邻两段均值 | 同解，都是单 dab 常数级。我们每 dab 多一次 hypot / tilt_reach，相对光栅化可忽略。观感差别：上游 spacing 关掉时走速度间距，我们按 ProCraft 只走距离 |
| 大笔刷光栅 | CPU 多核：sampled / textured / wet dab 全核、mip 缓存、大 dab 的新 tile 在 worker 上建（#11369 / #9617 / #11349 / #10010，已在 11-14 快照里） | 笔刷掩码搬 GPU（PaintSurface + 帧折叠） | GPU 更快：同一套实测 896 px 水彩 1.30 s → 0.15–0.18 s（7–8×），482 px 90 ms → 36–39 ms（2.4×）；整笔留在一张面上 0.20 ms/帧。小于 10 万 px 的小 dab 仍走 CPU |
| 上方图层缓存 | #8566（12-08，`crates/gpu/src/suffix.rs`，715 行）：重复编辑某层时缓存它上面的层，P60/P61 ~12 ms | 没有对应实现 | 不是同一处修复，不能直接比；若要继续跟，这是最值得评估移植的一项 |


### 2026-12-09 第二轮定点挑拣：选区/蒙版性能（#12777 / #9748 / #10644 / #12292）

| 项 | 上游 | 移植 |
|---|---|---|
| Float Selection 轮廓 | #12777（`8037bb0dc4`，11-09 作者、12-08 合入）：整块选区读成 f32 再写回，大选区在 UI 线程 >1 秒 | `float_cmds::piece_outline`：按 piece 自己的 tile 并行取 alpha，全不透明 tile 共享一个 solid tile，空 tile 丢弃（等价于原来的 `prune`）。补了 `Surface::try_solid_tile`、tile 读回失败与 OOM 的错误路径，失败时文档不变 |
| Gamut Warning 掩码 | #9748（`b6171972a0`，11-13）：16K 像素分块跑 rayon，逐像素结果一致 | `cms::GamutCheck::mask_rgba` + `color_cmds::gamut_mask` 改用它；cms 自带对照测试 |
| 矢量蒙版光栅化临时内存 | #10644（`7ef07e2cdc`，12-04）：复用 coverage 存储 | `vector_mask_rasterize` 把乘积原地写回 `vals`，不再分配第二块 `merged` |
| Load Selection 后台任务 | #12292（`ca824fb70f` + `beaea9406a` + `c250f6e20e`，12-08 合入）：读通道是秒级工作，放 worker 后窗口不再冻结；图层透明度只读自己的 tile | `refs::ResolvedSource` + `select.loadSelection` 走 `jobs::run`；`transparency_band` 只扫图层 tile 的 alpha，可取消；Add/Subtract 在选区出画布或旧选区不是 GRAY8 时回退整幅路径；`jobs_ui` 只对当前文档开 Extras |

测试：

- `cargo test -p photocraft-engine --lib float_cmds`：20 passed / 1 ignored（含新用例 `the_outline_shares_solid_tiles_and_keeps_soft_ones_exact`）
- `cargo test -p photocraft-engine --lib vector_mask`：16 passed
- `cargo test -p photocraft-engine --lib gamut`：4 passed
- `cargo test -p photocraft-cms --lib gamut`：2 passed（`mask_rgba_matches_per_pixel_check`）
- `cargo test -p photocraft-engine --lib channel_cmds`：63 passed；三条新用例（`load_selection_runs_as_a_job…`、`loading_a_layers_transparency…`、`adding_to_a_selection_past_the_canvas_edge…`）单跑通过
- `cargo check -p photocraft-ui-egui --lib`：通过

#4887（直方图选区作用域）尚未移植；#8566 上方图层缓存已移植（见下）。

### 2026-12-09 第三轮定点挑拣：上方图层缓存（#8566）

上游 #8566（`f5889884d0` + `ef4047339c`，12-08）：编辑层之上、全部对背景仿射的栈（Normal / Multiply / Screen 混合与效果）按 chunk 预渲染成透明 / 黑 / 白三张 F0 / F1 / F2，用 `F0 + (F1 − F0)·x.a + (F2 − F1)·x.rgb` 求值；同一层连续编辑两次后，用 `fs_suffix` 一个 pass 代替上方整栈。`MIN_PASSES=8`，缓存与 `prefix` 共用预算。

移植进 `crates/gpu`：

- 新增 `suffix.rs`；`batch::break_runs_at`、`compose.wgsl::fs_suffix`、`kit::clear_slot`、`prefix` 的 `reserved` 预算参数、`plan::Kernel::Suffix`（`DRAWN` 27 项）。
- `cells.rs` 的旧内联 pass 循环抽成 `draw_range(range, resume, checkpoint)`；suffix 命中时先画到边界，再（按需）用三种底色各画一遍上方栈建条目，最后用 `fs_suffix` 一次落回根。`run_cell` 保持 `()` 返回，设备丢失即结束本次刷新。
- 保守拒绝：我们没有上游的 `F_REPLACE`，`NOT_AFFINE` 改为并入本仓库独有的 `F_VECTOR / F_GATE / F_REL / F_STROKE_OUT / F_OUTLINE / F_LAYER_SHAPE / F_NO_LAYER`，凡带这些标记的上方栈不缓存（line art、描边、矢量蒙版、相对形状先保正确）。
- 管线查表用我们的 `HashMap<(Kernel, TextureFormat)>` 索引，不走上游的 `kit.pipelines.get(device, ...)`；`fs_suffix` 的 bind group 按我们的 9 槽布局（`tex_a`=背景、`tex_b`=F0、`layer_tex`=F2、`tex_c`=F1，其余 dummy）。

测试：

- `cargo test -p photocraft-gpu --lib`：54 passed
- `cargo test -p photocraft-gpu --test it`：152 passed / 2 failed / 1 ignored；两条失败在未改动的 HEAD 上同样失败（`parity::blend_if` 差 1.06/255、`timing::a_refresh_that_submits_several_times_is_one_measurement` 的 GPU 计时），非本次引入
- 新增四条缓存用例均通过：`stack_above_a_repeated_edit_is_cached_and_matches_the_cpu`、`stacks_that_arent_affine_in_their_backdrop_are_never_cached`、`no_composite_cache_budget_caches_nothing_above_the_edit`、`a_smaller_composite_cache_budget_drops_the_cached_stack_above`
- `cargo check -p photocraft-ui-egui --lib`：通过

### 第二次跟随（2026-11-10）细节

上游新功能：Average 滤镜、color glyphs、cylinder warp、`toolbar_side` 面板偏好、
`damage_span` 增量重绘、perspective crop 改进等。

与我们重叠的 4 个文件：

| 文件 | 上游改动 | 我们的改动 | 处理 |
|---|---|---|---|
| `panels/toolbar.rs` | 673 行（缩进重排） | 35 行（工具分组） | 重放成功 |
| `canvas.rs` | 226 行 | 32 行（Esc 导航、压感接线） | 重放成功 |
| `panels/panel_docking.rs` | 371 行 | 28 行（浮动面板阴影） | 手工插入 |
| `tools/brush_picker.rs` | 226 行 | 2 行（tip_texture 签名） | 重放成功 |

另外把上游新增的 API 补进我们覆盖过的文件：

- `doc_state.rs`：`damage_span` 字段 + `damage_from()`
- `lib.rs`：`whole_redraws` 计数器
- `state.rs`：`ToolbarSide` 枚举、`brush_lane`/`brush_secondary_section`
- `brush_panel.rs`：`BrushesPanelState.show_search`
- `gesture.rs`：`finish_stroke` 的新 `line` 参数
- `tool_input.rs`：`perspective_crop_ui::pointer` 的新 `mods` 参数
- `options_bar.rs`：Gradient 分支改用上游新版

### 已知的上游自带失败（与合并无关）

`photocraft-engine` 有 3 个测试在**纯上游快照上同样失败**：

- `artboard_cmds::tests::a_board_past_the_origin_moves_the_color_samplers_and_symmetry_with_the_document`
- `artboard_cmds::tests::duplicating_a_board_beside_one_past_the_origin_moves_the_color_samplers_with_the_document`
- `warp_cmds::tests::untouched_cylinder_committed_from_warp_mode_stays_a_cylinder`

前者是色板采样器 0.5px 的像素中心偏移，后者是 cylinder warp 的模式判定。
**修它们不属于本仓库范围**，跟随上游自行修复即可。

## 9. 自研改动：Ctrl+S 写回（2026-11-19）

上游只有在能装下整份文档的格式里才把保存当成"写回"（`crates/engine/src/cmd/file_cmds/paths.rs`
的 `saves_in_place` / `holds`），平铺格式一律退回"另存为"，因此打开或存成 PNG/JPG 之后每次
Ctrl+S 都会再弹一次文件选择框。改动三处：

- `paths.rs`：`layered_extension` 增加 `sssp`，`holds` 里 SSSP 视为能容纳整份文档（含印刷调整层）。
- `menus/invoke.rs` 的 `file.save`：文档已有自己的文件、且平铺文件仍装得下当前内容
  （`services::plain_raster`，单层、满不透明度、无蒙版/效果、Normal/PassThrough）时直接原地写回；
  外部程序改过该文件仍先问（`disk_change_prompt`）。
- `app/files.rs`：新增 `save_own_flat`，平铺自有文件原地保存时只留 JPEG/TIFF/Targa/DDS 选项，
  步骤记为 `file.save` 而非 `file.saveAs`。

口径：**无文件名第一次保存仍弹另存为**；平铺文件装不下（加了图层/文字/蒙版等）仍走"另存为"，
不无声压平原图。测试见 `file_dialog/tests.rs`、`file_open/tests.rs`、`file_cmds/tests.rs`。

### 备份

旧版 0.23.6 完整源码：`../backup/PhotoCraft-source-20261110-v0.23.6-final.zip`（22MB，不入库）

2026-11-14 换版本时，被替换的上一版 0.23.6 WinTab 工作树整目录留档在工作区
`backup/photocraft-winTab-source-20261114-1442/`（约 16.9 GB，含 `target/`，不入库）。

## 10. 自研改动：标题栏两个视图预览开关（2026-11-24）

标题栏右端（主题图标左侧）加两枚方形图标按钮，都是**只改视图、不改文档**的开关，点一次开、
再点一次关，开启时按钮走强调色：

- 左：`contrast` 图标 —— View › Desaturate Preview（`view.desaturate`）。把显示饱和度降到 0，
  算法是 **HSB 的 S = −100**（取最亮通道作灰度 = 明度/Value），**不是** Image › Adjustments ›
  Desaturate 的亮度加权（0.299/0.587/0.114），两者对饱和红/蓝的明暗不一样，用户明确要前者。
- 右：`arrow-left-right` 图标 —— 复用已有的 View › Flip Horizontal（`view.flipHorizontal`），
  水平镜像视图（`ViewXform.flip` 早已贯穿输入映射、绘制、滚动条、标尺）。

实现要点：

- `menus/view_cmds.rs`：`ViewOptions::desaturate`（`serde(default)`，旧 ui.ron 可读）。
- `menus/view_cmds/dispatch.rs`：`view.desaturate` 进 `handles` / `checked` / 命令分支，无参取反、
  `{"on": bool}` 显式设置；`menu_catalog.rs` 在 View › Flip Horizontal 之后加同名菜单项。
- GPU 画布：`ViewParams::desaturate` → `View` uniform 增加第 9 个 `vec4`（`VIEW_UNIFORM_SIZE`
  128 → 144，`VIEW_FLOATS` 32 → 36），`CANVAS_WGSL::fs_tile` 在显示 LUT 之后、棋盘格之前取
  `max(r,g,b)` 作灰度。
- CPU 画布：`canvas/display.rs::desaturate` 对已合成的 `ColorImage` 取最大的（预乘）通道，
  `canvas/textures.rs` 的 `shown_image` 在整张/局部/细节纹理上传前应用；开关本身折进
  `display_key`（`1 << 56`），切换时纹理重传一次。
- 窄窗口：两枚按钮各占一个 `ICON_SLOT`，只有四个图标都放得下时才显示（否则仍在 View 菜单里）。

## 11. 自研改动：TIFF 作品 Ctrl+S 写回（2026-11-25）

用户的作品是 Photoshop 分层 TIFF（`E:\作品\2026\*.tif`，tag 37724 里带整套图层）。上游把 TIFF
当平铺格式（`paths.rs` 的 `holds` / `layered_extension` 只认 psd/psb/pcraft/ora/sssp），于是
**每次 Ctrl+S 都走"另存为"**：先弹文件选择框，再弹 TIFF Options，永远不在原文件上直接保存。
改动：

- `crates/io/src/tiff_layers.rs`：新增 `pub fn holds(doc)` —— Grayscale/RGB/CMYK 且非 Multichannel
  的文档由 TIFF 完整承载（图层进 Photoshop 图层 tag，单层平铺也不丢东西）；`layered_mode` 复用它。
- `paths.rs`：`layered_extension` 增加 `tif` / `tiff`，`holds` 对 TIFF 走 `tiff_layers::holds`。
- `app/files.rs` 的 `save_in_place`：目标是 TIFF 时 `tiff_layers = Some(true)`（写回图层），
  未给压缩选择时用 **LZW**（和 Photoshop 的 Save 一致，避免把 400MB 图层块写成未压缩的巨型文件），
  并把 `tiffLayers` / `tiffCompression` 记进 `file.save` 步，回放不再问。
- 口径：**分层 TIFF 的 Ctrl+S = 原地覆盖、无任何弹窗**；Lab/Indexed/Bitmap/Duotone/Multichannel
  等 TIFF 复合图写不了的文档仍走"另存为"；Save As / Save a Copy 仍按原样弹 TIFF Options。
- 测试：`engine/.../file_cmds/tests.rs`（`layered_extension`、`holds_at`、Lab 不承载）、
  `file_open/tests.rs`（分层 TIFF 连按两次 Ctrl+S 不弹框、单层 TIFF 也不弹 TIFF Options）。

## 12. 自研改动：颜色面板 色盘在上、色条在下（2026-11-26）

用户口径：「色轮、色板这几个只在上面，不包含颜色调，这是源码代码的垃圾部分要处理掉，色条只能在下面，
禁止和色板部分混用」；随后修正为「这个部分是一个整体，我怎么开启（是开启，不应该是切换），这部分就没了？
并且顶部无论选择哪个色板模式 都应该是完整的保留」「下面点击切换点 不应该关闭右键菜单」。

- `ColorPanelMode` = 3 个**色盘**：`C2 Color` / `Hue Cube` / `Color Wheel`；新增 `ColorStrip` =
  2 个**色条**：`HSB Sliders` / `Lab Sliders`，由 `ColorPanelState.hsb_strip` / `lab_strip` 两个布尔字段
  （camelCase `hsbStrip` / `labStrip`）记录开关，`strip()` / `toggle_strip()` 读写。
- `color_panel_ui::panel()` 是色盘 + 色板 + 色条的组合：先按 `mode` 画所选色盘（永远完整保留），
  `ui.add_space(6.0)` 后画 `palette_row`（画面取色 10 格，所有面共用），再按顺序画已开启的色条
  （`strip_rows`，只有滑条，不画色盘、不画色板）。
- 右键菜单：色盘组单选（点击不关菜单，见下），色条组用 ✔ 开关（`toggle_strip`），色盘与色条可同时存在；
  `Popup::context_menu` 加 `PopupCloseBehavior::CloseOnClickOutside`，所以点页码点、点色条都不会关菜单，
  只有点菜单外面才关（菜单里的 Copy 按钮自己 `ui.close()`）。
- 删除的「色盘里混色条」垃圾代码：`BrightnessCube`、`GrayscaleSlider`、`RgbSliders`、`CmykSliders`、
  `WebColorSliders`（枚举、`Model` 的 Gray/Rgb/Cmyk/Web 分支、`hex_pair`、Web Color 六步吸附、C2 下的
  H/S/B 滑条与 `state.show_values`、色轮上方的 HSB 滑条）。
- 色条面不再画色带：`ColorRamp`（RGB/CMYK Spectrum、Grayscale Ramp、Current Colors）、`ramp` /
  `ramp_colors` / `ramp_mesh` / `ramp_color`、右下角白/黑块、Shift 轮换与 Alt 取另一色、Make Ramp Web Safe、
  `state.ramp` / `web_safe_ramp` 全部删除；菜单第二页只剩两条 Copy 命令。
- 色盘面不再画滑条：颜色值只留在色盘右上角的 hex 框（`color_source` 里那个 `#` 输入）。
  `color_field` 只留 Hue Cube；`color_field_fill_id` / `offer_color_field_fill`（只为色带撑高度）删除。
- 测试：`color_panel_tests` 重写（`every_mode_works_in_every_theme` 覆盖 3 色盘 × 全主题 + 2 色条 ×
  全主题、`the_disc_carries_no_sliders`、`the_strips_carry_no_field`、`the_strips_keep_the_palette_above_them`、
  菜单两组、`ui.set colorPanel` 认 `colorWheel` 与 `hsbStrip/labStrip`、拒收已删面）；
  `color_tab_theme_tests` 改按控件 rect 取点。与 stash 基线比没有新红（基线 49 红 → 现 46 红，少的三条是
  本轮顺手修好的；剩下的既有红与本轮无关：测试机缺中文字体、dock/浮窗主题等）。
## 13. 自研改动：首页日历连续月历、搜索与目录（2026-12-06）

用户口径：日历改为上下滚动当年所有有作品的月份，不再点左侧时间线切换；去掉顶部
「01 PhotoCraft」大标题、分隔线和整行目录条；顶部加标题/日期/格式搜索；右侧放目录入口，
没有导入目录时写「选择目录」；同一天多图沿用 C3 的堆叠，并给出可见的展开动作。

- `canvas/start_screen.rs`：顶部改为固定工具栏（搜索框、格式下拉、右侧目录按钮），内容区单独
  滚动，搜索栏不会随月历滚走；宽/窄布局共用同一工具栏。后续按用户反馈删除了日历/列表切换，
  主页固定为日历，目录入口留在右侧。
- `home_recent_calendar.rs`：恢复 C3 左栏时间轴 `rail`，位置在左侧导航 `Learn` 下方、
  底部社区链接上方；先「Recent」，再当年标题和 12 个月行。按 C3 的 42 宽行、6×18 竖向
  选中条、12 pt 粗体月份；为在左栏内放下 12 个月，行高由 C3 的 31 收紧到 26。无文件月份显示 `–` 并禁用。点击月份会选中该行并滚动日历到对应
  月标题，「Recent」回到最近行；选中条用文字色而不是蓝色强调色。
  `show_calendar` 展开最新有作品年份的全年 12 个月（12→1 月），月历随滚动区连续排列。
  日期格子多图时在右下角画「数量 + ⌄」胶囊，单击格子打开当天日条。
- `home_recent_ui.rs`：删除工具栏 `view_toggle`；搜索支持标题、日期（`YYYY-MM-DD`、
  `YYYY/MM/DD`、`YYYY年M月D日`、`M月D日`、`YYYY-MM`）、扩展名与格式名。格式菜单列出所有
  可读 codec，以及 PSD/PSB、PCRAFT、ORA、SSSP、RAW 家族；激活搜索时日历换成结果列表
  （缩略图 + 文件名 + 日期 + 格式）。
- `folder_source` 空状态文案改为 `Choose directory`（中文「选择目录」），右侧工具栏复用。
- 日期浮窗：多图日格必须单击才展开；按 C3 的左右边缘避让，左列向右展开、右列向左展开、
  中间列居中，面板与窗口左右各留 16px（连同 6px 阴影也不会贴边）；下方放不下时翻到日格上方。
  浮层最多显示 8 张缩略图，点图打开文件，长按进入大图预览，点外部或 Esc 关闭。
- 缩略图持久缓存（2026-12-06）：`Services::thumbnail_cache_dir` 在原生版指向
  `PhotoCraftData/thumbnail-cache`；每个源文件路径一个 `.pcthumb` 文件，头部记录修改时间、
  文件长度、宽高和 PNG 版本。命中时后台直接解码缓存 PNG，不再读源文件；源文件修改时间或
  长度变化才重新解码并覆盖同一缓存。仍保留内存纹理缓存和每 3 秒 stat，打开文档的实时缩略图
  不落盘。格式故障或缓存目录不可写时静默回退到源文件解码。
- 日历建立日期：`file_dates` 优先取文件创建时间（创建时间晚于修改时间时按修改时间，兼容
  复制/保留 mtime 的文件），编辑旧作品不会把它挪到新月份；同一日格按修改时间取封面。
  「Recent」行仍按修改时间排序，缺失文件的条目仍保留在 Recent 行。
- 测试：`home_recent` 43 passed / 2 ignored；`start_screen` 4 passed；新增时间轴点击选中与跳转请求的断言，工具栏不再出现日历/列表切换。

## 14. 自研改动：另存为格式顺序与项目名（2026-12-08）

用户口径：另存为列表按 SSSP、TIFF、PSD、PhotoCraft 的顺序；「C3 Project (SSSP)」改名为
「SSSP Project」，界面语言为中文/日文时显示「小p」。

- `apps/photocraft/src/services.rs`：`SAVE_FILTERS` 前四项改为 SSSP、TIFF、PSD、PhotoCraft，
  其余格式（PDF、OpenRaster、PNG、JPEG、JPEG XL、WebP、Targa…）保持原顺序；`OPEN_FILTERS` 只改名。
  文件对话框的过滤名走 `i18n::t`，其它格式的英文名不变。
- 翻译表 `zh-hans` / `zh-hant` / `ja` 增加 `SSSP Project` → 小p 项目 / 小p 專案 / 小p プロジェクト。
- 测试：`services::tests` 37 passed（新增顺序断言与中日文名称断言）。

## 15. 自研改动：TIFF 保存/另存不弹窗、默认 LZW、保留完整图层与调整图层（2026-12-18）

用户口径：修改 tif 文件的保存和另存，不要弹窗，直接启用 LZW 压缩，保留完整图层和调整图层。

- `dialogs/tiff_options_ui.rs`：移除 TIFF Options 弹窗状态（`Prompt` / `Remembered` / `wants_prompt` /
  `park` / `show` / `confirm`）与 `PhotocraftApp::tiff_options` / `tiff_remembered` 字段；新增
  `TiffChoice::automatic()`（LZW，`layers: Some(true)`）作为无脚本参数时的默认。
- `services.rs`：`FormatChoices::with_tiff_defaults(path)` 在路径为 `.tif`/`.tiff` 且脚本没给
  `tiff*` 答案时补上 `automatic()`；显式 `tiffCompression` / `tiffTransparency` / `tiffPyramid` /
  `tiffLayers` 仍按脚本执行。
- `app/files.rs`、`menus/view_cmds/dialogs.rs`：Save As、Save、Save a Copy 写 TIFF 都不再等待
  弹窗，直接 LZW + 完整图层（调整图层、填充图层随分层 TIFF 的 PSD 图层数据一起写出）；Save As /
  Save a Copy 的录制步骤带上 `tiffCompression: "lzw"` 与 `tiffLayers: true`。`file.save` 对自有
  文件的脚本参数此前被忽略，这次一并改为传入 `choices`。
- 测试：`tiff_options_ui` 单测（自动默认 LZW+图层、参数解析与回放）；`tiff_tests` /
  `tiff_options_tests` 按无弹窗行为重写；`crates/io/tests/it/tiff_layers.rs` 新增
  `lzw_keeps_full_layers_and_adjustment_layers`（TIFF Compression tag=5，调整图层回读一致）。

## 16. 修复：画笔压力控件关闭失效（Size / Opacity / Flow 的隐藏 `pressure_*` 兜底覆盖 Control=Off，2026-12-18）

用户口径：画笔无法关闭 "压力控制尺寸"；手动拉大最小尺寸虽可用，但怀疑其它参数同样受影响。根因是 0.23.5 引擎里旧隐藏开关 `pressureSize` 默认为 `true`，`dynamics::base_diameter` 在 Shape Dynamics Size Control 为 Off 时又回落到该开关；Opacity / Flow 的 `pressureOpacity` / `pressureFlow` 结构相同。选项栏压感按钮在本构建中已隐藏，面板/重置/预设读取也都不清这些字段。

- `crates/paint/src/brush.rs`：`BrushSettings::default().pressure_size` 恢复为 `false`（#11809 口径，默认笔刷不再吃压力）。
- `crates/paint/src/dynamics.rs`：`base_diameter` 在 Shape Dynamics 启用时只认 Size Control（含 Off，不再回落 `pressure_size`）；旧 `pressure_size` 仅对未启用 Shape Dynamics 的笔刷生效。`resolved_flow` / `DabBuilder` 的 Opacity 同样在 Transfer 启用时只认各自 Control，旧的 `pressure_flow` / `pressure_opacity` 仅对未启用 Transfer 的笔刷生效。新增 `size_pressure_tests::off_is_authoritative_over_the_legacy_pressure_shortcuts`。
- `crates/engine/src/cmd/brush_cmds.rs`：`merge_brush` 中一旦 patch 明确写入 `shapeDynamics.size.control` / `transfer.opacity.control` / `transfer.flow.control`，或关闭 `shapeDynamics.enabled` / `transfer.enabled`，即清掉对应旧 `pressure_*` 字段；新增 `clear_stale_pressure_size`，在 preset 解析（`resolve_brush` / `set_brush`）与 `restore_brush` 时清理“无 Size Control 的陈旧 `pressureSize`”。
- `crates/ui-egui/src/panels/brush_sections.rs`：section 1 提交前 `sync_pressure_shortcuts`，Control 变化时同步清旧开关。
- `crates/ui-egui/src/panels/brush_panel.rs`：`clear_brush_controls`（Reset）同时清 Shape Dynamics / Transfer 对应的旧开关。
- `crates/ui-egui/src/tools/bg_eraser_popup.rs`：`size_control` / `set_size_control` 改为在 Shape Dynamics 启用时读写其 `size.control`（PenPressure / StylusWheel / Off），未启用时才回落到 `pressure_size`；选 Off 会清 `pressure_size` 并关闭受支持的 Size 控件。
- 测试：paint `size_pressure_tests` 3/3 通过、原有 `brush_tests::pressure_flow_is_independent` 通过；新增 engine `brush_pressure_size_default_tests::naming_a_control_clears_the_hidden_pressure_shortcut`、ui-egui `picking_a_different_control_clears_the_hidden_pressure_shortcut` 与 background eraser 弹窗断言。注意：本分支 0.23.5 引擎替换后 `photocraft-engine` / `photocraft-ui-egui` 的 `--lib` 测试目标本身有既有编译错误（`behind` / `spatial` / `live_background_eraser` 等旧 API），`photocraft-paint` 全量测试有 16 个既有的混合/动态回归失败（都在未改动的 `brush_tests`，helper 已显式 `pressure_size: false`），与本次改动无关；`cargo check --release -p photocraft` 通过。
- 交付：release 构建包含 `c986444265`（TIF 保存简化：保存/另存不弹窗，默认 LZW 并保留完整图层与调整图层）。

## 17. 自研改动：顶部标题与系统窗口标题固定显示 PhotoCraft（2026-12-22）

用户口径：app 顶部显示为 PhotoCraft，不再显示当前文档名。

- `crates/ui-egui/src/panels/title_bar.rs`：`title_bar()` 一律绘制 `PhotoCraft`（去掉文档名与未保存圆点）；`window_title()` 一律返回 `PhotoCraft`（去掉 `name — PhotoCraft` / `*name — PhotoCraft` 与 `*PhotoCraft`）。
- `crates/engine/src/prefs.rs`：`interface.show_file_name_in_title` 保留字段兼容旧 preferences（默认改 `false`），但已不再影响标题。
- 测试：`crates/ui-egui/src/panels.rs` 的 title 测试改为断言文档打开/未保存/偏好开关下标题始终是 `PhotoCraft`、不再出现文档名。

## 18. 修复：画笔预设切换颜色属性继承 + 界面提示多语言化（2026-12-24）

### 18.1 画笔预设切换颜色属性继承（方案 A）

用户反馈：切换画笔预设时颜色属性可能被继承，怀疑预设里没有颜色属性就不会归零。

- 根因：Brushes 面板 / 右键选择器 / `,` `.` / 导入选中 / 工具预设走 `tools.setBrush {"preset": name}` → `BrushPreset::picked_over`，`color_attributes` 随预设整体替换、缺键按默认归零；真正继承来自 Brush Settings 面板 → Brush Tip Shape 预设缩略图网格——它只复制 8 个笔尖字段（tip / triangle / c3_tip_math / size / hardness / angle / roundness / spacing）再发 `brush.presets.setCurrent` 改预设名，其余 section（颜色属性、混合等）保留旧值，Update 还会把混合体写回预设。
- `crates/ui-egui/src/panels/brush_panel.rs`：主（活动笔刷）lane 的网格点击改为发 `tools.setBrush {"preset": name}`（与 Brushes 面板完整切换同一通道，颜色属性整体来自预设）；副笔刷 lane 传 `secondary` 作为 `copy_tip`，保留“只换笔尖”。
- `crates/ui-egui/src/panels/brush_sections.rs`：`tip_grid` 为缩略图补 `widget_info` 标签；`tip_shape` / `section_body_with_canvas` 新增 `copy_tip: bool`，仅副 lane 复制笔尖字段；UI 不再调用 `brush.presets.setCurrent`（引擎命令保留）。
- 测试：`brush_panel_tests.rs` 新增 3 条：`tip_grid_switches_the_whole_preset_and_resets_color_attributes`、`tip_grid_applies_the_picked_presets_color_attributes`、`secondary_lane_tip_grid_only_changes_the_secondary_tip`，全部通过。

### 18.2 界面提示多语言化（I18N-PROMPTS-PLAN P0–P4 边界）

用户要求把 `docs/custom/I18N-PROMPTS-PLAN.md` 和上面的画笔修复一起落地。截图里“正文英文 + 确定/取消中文”的根因是词典缺口 + 动态 `tl!(expr)` 不进覆盖统计 + 重复键导致 `xtask i18n-coverage` 失败。

- P0：删除 `zh-hans.tsv` / `zh-hant.tsv` 末尾重复的 `Folder` 行，`xtask i18n-coverage` 恢复 exit 0。
- P1 可提取：`xtask/src/i18n_coverage.rs` 扩展 `tl!` 绑定解析（同文件 `const/static/let` 字面量与跨文件 const glossary）、`tr_ctx`、plural 变量绑定；新增 `--strict` 模式与报告「Prompt keys」小节；`crates/ui-egui/src/i18n/prompt_keys.rs` 定义 14 条关键提示键（Rasterize 4 句、brush refusal 3 句、SSSP 提示、空选区提示、剪贴板无图像、未知调整图层、未找到自定义形状、拉直目标隐藏、画笔预设包编码失败）；`i18n/tests.rs` 新增守卫 `prompt_keys_are_translated_in_every_complete_language`（`hi` 按现状排除）。
- P1 字面量化：`dialogs/rasterize_prompt.rs`（`Kind::message_text()` 用字面量 `tl!`）、`tools/brush_refusal.rs`（HIDDEN/GROUP/LOCKED）、`tools/retouch_ui.rs`、`tools/analysis_ui.rs`、`preset_files_ui.rs` 等改为可提取字面量，模板参数不再对已译文本二次 `tl!`。
- P2 翻译：`zh-hans` 补齐 46 条（2547/2547 = 100%），`zh-hant` 补齐 77 条（100%），`ja` 补 13 条升至 2471/2547（97.02%）；14 条 `PROMPT_KEYS` 补入全部 33 个 `complete_menus` 语言（`zh-hans` / `zh-hant` 含 Rasterize、brush refusal 等全量缺项；`ar/de/el/id/ja/nl/pl/tr/vi` 补 Rasterize 4 句，`en` 无需翻译）。
- P3/P4 边界兜底：`dialogs.rs` Error 弹窗正文绘制时 `tl!(message)`；`panels/chrome_ui.rs` 状态栏两处绘制包 `tl!`；`app/commands.rs` 的 `Err(e)` 与 `canvas/cursors.rs` 的错误写入状态栏前走 `i18n::t`（词典命中即译，未命中保持原文）。
- 文档：`docs/localization.md` / `docs/localization-zh-hans.md` 改写为“UI 提示本地化、CLI/MCP/自动化保持英文”，补充 `--strict` 与 `PROMPT_KEYS` 约定；`docs/custom/I18N-PROMPTS-PLAN.md` 更新为已完成状态与剩余项。
- 验证：`cargo xtask i18n-coverage --strict` exit 0（Prompt keys 14 个全部 ok）；`cargo test -p photocraft-ui-egui --lib i18n::tests` 47 passed / 0 failed（含 `bundled_catalogs_are_consistent`、`packed_catalogs_match_their_files` 与新增守卫）；`brush_panel` 44 passed / 5 failed（5 条为既有陈旧/无关用例）；release 构建成功，交付 `dist/photocraft-0.24.0-windows-x64-engine0235-brushcolor-i18n.exe`。
- 未完成（后续阶段）：其余 32 语言自研约 127 条键补齐；`messageKey/messageArgs` 结构化管线与通知卡片延迟翻译；引擎错误 `UiMessage` 结构化；首页日历星期/月份本地化。注意：修改 TSV 后需让 `crates/ui-egui/build.rs` 重新打包词典（重建或更新 build.rs 时间戳），否则测试会读到旧打包词典；本机 `i18n::live_tests` 因测试环境缺 CJK 字体（`No glyph`）无法通过，与本次改动无关。

## 19. 移植：C3 调整图层「细节」（`details`，2026-12-24）

按 `docs/custom/DETAILS-ADJUSTMENT-PORT-PLAN.md` 完成 C3 的 `details` 调整层端到端移植（五个参数：`sharpness` / `clarity` / `dehaze` / `structure` / `center`，范围 -100..100，新层默认 clarity 15、structure 10，缺 payload 键回落默认、payload 内缺字段取 0）。

- 文档与引擎：`crates/doc/src/adjust.rs` 新增 `Adjustment::Details`（标签「细节」）；`engine::adjust_params` / `cmd/adjust_params.rs` / `cmd.rs` 的 `ADJ` 表接入 `details`，生成 `layer.newAdjustmentLayer.details` 与 `image.adjustments.details`。
- 合成（CPU）：`crates/compose/src/adjust/details.rs` 按 C3 `webApplyDetails` 实现 17 点权重和 1.2 的模糊、色度锐化、清晰度/结构/去雾/中心权重；`Ctx::set_details_fields` 在 `render_tiled_with` 瓦片并行前按 2M px 预算与 256 瓦片对齐条带构建共享场，根级细节层与瓦片无关；嵌套组或超预算退回 `details_in_canvas`。
- GPU：根级细节层由 `fs_details_field` 一次算完整结果场（`FieldKind::Details`，缓存键含五参数），主通道 `case 32` 点读，跨 1024 px CHUNK 与分页均无接缝；嵌套或超预算走 `fs_adjust_near` 的 `case 31` 内联 17-tap（修正 WGSL `round` 偶数舍入与 Rust/Swift 半值远离零的差异）。`planner` / `lower` / `fields` / `textures` / `types` 配套扩展字段类型。
- SSSP / PSD：`crates/io/src/sssp.rs` 实现 details 导入、导出与 `refresh_recorded_stack` 合并刷新（保留记录栈其它 kind、顺序与未管理字段）；PSD 映射走 no-block 并加入 `adjust_blend_roundtrip` 守卫。
- UI / i18n：新增 `adjust_editors/details.rs` 五滑杆编辑器；`KINDS` 19、菜单、图层行 SSSP 标记、预览测试样例与 `keeps_gray`（灰度文档保持灰）；`zh-hans` / `zh-hant` / `ja` 追加「Details… / Structure / Center Weight」；`adjust_preview/tests.rs` 将 `chromaticAberration` 补入灰度代理与邻域跳过列表。
- 验证：`cargo check --workspace` 通过；`photocraft-compose --lib adjust::` 58 passed；`photocraft-io --lib sssp::tests::` 34 passed / 1 ignored；`photocraft-io --test it adjust_blend_roundtrip` 4 passed；`photocraft-engine --test details_adjustment` 2 passed；`photocraft-gpu --test details_parity`（独立对拍 1100×140，跨 chunk + 分页缩限 128）1 passed，且断言字段在 GPU 构建；`photocraft-ui-egui --lib dialogs::adjust_preview::tests` 13 passed。已知环境/既有问题：本机 `photocraft-engine --lib` 与 `photocraft-gpu --test it` 的测试编译存在与细节无关的既有错误；`adjust_editors::ui_tests` 因测试环境缺 CJK 字体（`No glyph for "画"`）连既有 `lineArt` 用例都失败，新增 `details_editor_shows_five_sliders_and_previews_clarity` 未能在本机执行。

## 20. 「细节」调整层保色锐化与性能重构（2026-12-24）

用户确认旧 C3 公式会降低饱和度和亮度（17 点核权重和 1.2 使平坦区 `detail = -0.2Y` 默认压暗约 4%；锐化作用于色度差并向灰拉平；`lumaRatio` 整乘 RGB 与 `colorContrast` 拉伸通道差改变饱和度），要求保留五参数与 SSSP 兼容、换保色锐化算法并大幅提升性能。方案与实施记录见 `docs/custom/DETAILS-COLOR-SAFE-PERF-PLAN.md`。

- CPU `adjust/details.rs` 重写：17 点位置不变、权重除以 1.2 归一化；删除 `colorContrast` 与色度锐化；锐化改为亮度 3×3 二项式微模糊高通 + C1 软膝门限（tau=0.004）+ 增益 0.55、限幅 ±0.15；清晰度/结构/去雾/中心全部只在亮度增量上合成；`restore_color` 按目标亮度/原亮度比值缩放 RGB（上限 `1/max_c` 保护高光色度不硬裁白），alpha 不变。
- 模糊场参数无关化：CPU `DetailsField` 与 GPU `FieldKind::Details` 只依赖画布与固定 margin；GPU `fs_details_field` 输出 `(micro, clarity, structure)` 亮度模糊场纹理，`case 32` 只做 `details_finish` 亮度合成。拖滑杆 `fields_built == 0`；下方图层改动才重建；`details_field_fits` 放宽至 16M px 支持 4K 画布走缓存。
- SSSP schema、五参数名称/范围/默认值、C3 刷新栈与 UI 五滑杆完全不变；仅渲染算法与缓存策略改变。
- 验证：`compose --lib details` 10 passed；`gpu --test details_parity` 1 passed（12 组滑杆变化普通+分页合成器全部零场重建且 CPU/GPU 一致，下方图层改动触发重建并一致）；`engine --test details_adjustment` 2 passed；`io --lib sssp::tests::` 34 passed / 1 ignored；`io --test it adjust_blend_roundtrip` 4 passed。Release 交付 `dist/photocraft-0.24.0-windows-x64-engine0235-details-color.exe`。

## 21. 移植：GrazySAI「包围填充」Enclose & Fill（2026-12-28）

把 GrazySAI 的「包围填充」（Enclose & Fill，油漆桶的一种）移植进 PhotoCraft，作为工具栏油漆桶槽位的第二个工具；算法主体直接复用 GrazySAI 的纯计算代码，仅把并行循环改写为 `photocraft-algo` 的 `crate::par` 封装以适配 `#![forbid(unsafe_code)]`。

- 算法：`crates/algo/src/enclose_fill.rs`（GrazySAI `paint-core/src/enclose_fill.rs` 移植）——只处理套索 bbox+margin 的 work rect；方形 1D 滑窗 + 45° 对角线 run-length 闭运算桥接线稿缺口 `closeGap`；曼哈顿距离变换做面积缩放 `areaScale`（-20..20）；多边形外部 flood 判定 exterior；仅 barrier 邻接 1px 带做抗锯齿；`AllEnclosed` / `UnfilledOnly` 两种目标。`algo::paint::enclose_fill` 按 coverage × opacity × 选区做 Normal 合成或 `FillMode::Clear` 擦除。6 个单测通过。
- 引擎：新命令 `paint.encloseFill`（参数见 spec，History 名 "Enclose & Fill"），参考像素由引擎读取：`Active` 用目标表面，`sampleAllLayers`（UI 选项栏称 All Layers）用排除目标层后的其他可见图层合成（对应 GrazySAI 默认的参考图层语义）；`erase` 走 Clear；选区乘积裁剪；已注册 `hidden_target`、`targeting::PAINT_IDS` 与 `shell_commands::TOOLS`（`tools.select.encloseFill`，默认键 G）。集成测试 `crates/engine/tests/it/enclose_fill.rs` 2 个通过。
- UI：`Tool::EncloseFill`（排在 PaintBucket 后，共 72 个工具），工具栏油漆桶槽位 `[PaintBucket, EncloseFill]`，图标 `assets/icons/enclose-fill.svg`；选项栏：容差、闭合间隙、面积缩放、不透明度、抗锯齿、仅填充空缺、擦除、All Layers（附悬停说明）；拖动画闭合实线套索、松手提交；数字键改不透明度、按住擦除键（C）临时擦除、Alt 吸色、Shift+Alt 不改图层混合、栅格化提示与 `tool_reset` 均已接入；`zh-hans` / `zh-hant` 补 8 条翻译；README 工具清单更新为 72。
- 未移植 GPU compute 路径：PhotoCraft `crates/gpu` 暂无 compute pipeline，油漆桶/柳叶笔同为 CPU 多线程（rayon）填充。
- 验证：`cargo check -p photocraft-ui-egui` 通过；`cargo test -p photocraft-algo enclose_fill` 6 passed；`cargo test -p photocraft-engine --test it enclose_fill` 2 passed；ui-egui 相关单测（tool_reset、README 工具清单、tool_shortcuts）通过；其余 ui-egui 失败项为分支既有（toolbar 索引、缺 CJK 字体等）与本功能无关。Release 构建成功，交付 `dist/photocraft-0.24.0-windows-x64-engine0235-enclosefill.exe` 与 `-portable.zip`。
## 22. 图层样式面板优化 + 新增「画笔描边」（2026-12-28）

按用户截图优化图层样式面板并增加画笔描边效果：

- 布局（`crates/ui-egui/src/dialogs/layer_style.rs`、`gradient_field.rs`、`contour.rs`、`dialogs.rs`）：页面去掉右侧重复标题；右侧页面去掉内框（只保留左侧效果列表边框）；列宽改为 `LIST_W=160 / PAGE_W=374 / SIDE_W=90 / LABEL_W=84`，总宽 `DIALOG_W = LIST_W + PAGE_W + SIDE_W + 2×COL_GAP = 640`（原 800 的 80%）；页面宽度由布局剩余宽度自动计算，滚动页 `max_width` 限制为页面宽度，任何页内容都不会撑宽对话框（每页尺寸一致）；所有行标签在标签列右对齐（含渐变页的预设、颜色、位置行）、控件从同一列左对齐；渐变条起点对齐控件列。
- 新效果「画笔描边」`Effect::BrushStroke(BrushStrokeFx)`（`crates/doc/src/effects.rs`）：参数 `size` 0..500、`position`、`color`、混合模式、不透明度、叠印、画笔预设 id/名称及快照（`hardness` / `grain` / `spacing`）。引擎 `layer.layerStyle.brushStroke` 参数/默认值、`layer.layerStyle.replace`、`makeDefault` / `defaultFor`、`kind_of`、缩放与颜色命令均接入；SSSP 随 Effects serde 完整保存；PSD 导出降级为等价的普通描边（`crates/io/src/effects_map.rs`、`psd_export.rs`）。
- 合成（CPU）：`crates/compose/src/effects/composite.rs` 复用描边距离场按笔尖径向轮廓绘制内外画笔描边——`hardness` 控制软硬边（1 为硬边抗锯齿，0 为柔和衰减），`grain` 用文档坐标噪声产生干介质颗粒（局部裁剪一致），支持混合模式/不透明度/溶解/叠印与位置（内部/居中/外部）；GPU planner 对含画笔描边图层显式 `Unsupported` 回退 CPU 合成。
- UI：`KINDS` 在「斜面和浮雕」后插入「画笔描边」，支持多实例（+/−）；参数页顺序：画笔预设（会话画笔库下拉，默认 Hard Round，切换时把该预设的硬度/颗粒/间距写入快照）、大小 0~500px、位置、混合模式、不透明度、叠印、颜色；`zh-hans.tsv` 补 `Brush Preset / 画笔预设`。
- 验证：`cargo check --workspace --offline` 通过；`cargo test -p photocraft-compose --lib brush_stroke_paints` 1 passed（新增 `stroke_tests::brush_stroke_paints_with_the_tip_profile`）；`photocraft-ui-egui --lib layer_style` 82 passed（缺 CJK 字体的既有 1 条除外），两个布局测试（`layer_style_is_laid_out_like_photoshops` 阈值按新宽高比更新、`layer_style_keeps_one_size_on_every_page`）重跑均通过；release 构建成功（21m22s），交付 `dist/photocraft-0.24.0-windows-x64-engine0235-layerstyle.exe`、`-portable.zip`，并同步 `dist/photocraft.exe`。

## 23. 画笔设置整预设切换修复 + 网点参数（2026-12-29）

用户反馈：开启纹理后切换其他画笔仍会继承纹理；要求检查同类继承并新增「网点」参数（接入网点调整层参数，顶部预览，完整点径范围 + 预烘焙、无绘制延迟）。

- 继承修复：根因是 Brush Settings → Brush Tip Shape 主 lane 缩略图网格点击只复制笔尖位图（`fd218ad2ae` 的去重改动），其余 section 保留旧值。`brush_sections.rs` 的 `TipPatternEntry` 记下贡献该图案的预设名 `preset: Option<String>`；主 lane `tip_shape` 命中预设贡献项且图案不同时直接返回预设名（不改当前 `b`），`brush_panel.rs::settings_lane` 改发 `tools.setBrush {"preset": name}`，走 `BrushPreset::picked_over` 整预设替换，Texture / Halftone / Color Mode / dynamics / scattering / wet edges / mix / build-up 等全部回落预设值；副 lane 与合成的 Triangle / Round 无预设项仍只换笔尖。其余预设入口（Brushes 面板、右键 picker、`,` `.`、导入选中）已核查走同一 `setBrush preset`；`tool_slots` 空槽/首次切绘画工具的 `..current` 复制是工具槽设计，保持不变。
- 网点模型与预烘焙：新增 `crates/paint/src/halftone.rs`——`HalftoneShape`（Round/Diamond/Ellipse/Square/Cross/Line）、`Halftone`（enabled/shape/color/size/angle/density/contrast/brightness/jitter/white/black/preserveWhite，默认关闭、Round、8px、45°、50%、Preserve White=true，与网点调整层一致）和 `HalftoneMask`。静态 `OnceLock` 按形状预烘焙 512×512 双通道距离场 LUT（覆盖 `[-1,1]²`，支持 Roughness 偏移），绘制每像素只做旋转坐标、cell floor、LUT 双线性采样与闭式距离/面积公式，无逐像素 trig、形状分支或 hash；公式与 `compose/src/adjust/halftone.rs` 的 `merge_at` / `MIN_AREA` / `cell_noise` 对齐，支持 0..100% 完整点径（微小点→50% 点→融合后纸洞→实心）。`BrushSettings.halftone` 随 serde 保存（brush-bridge UNMAPPED 加 `halftone`），`bounded_for_render` 夹取非有限值。
- 渲染语义：笔刷不透明度作为网点灰度（`stroke_mask_wet` 非 dual 路径把 `m * opacity` 喂给网点），网点输出即最终墨覆盖，composite/pigment 路径在网点启用时不再外乘第二次 opacity；同时关闭会绕过 stroke mask 的 transports/plain-mix 快路径。`render.rs::BrushContext` 缓存 `HalftoneMask`，`preview_sig` 纳入 `halftone` 以刷新面板预览。
- UI：`SECTIONS` 增至 9 项，末尾 `("Halftone", true)`；`section_flag`/`clear_brush_controls` 接入 `halftone.enabled`。段体顶部 `halftone_preview` 用真实 `HalftoneMask` 渲染 0→100% 墨量条（高 60、宽随可用宽 120..320，按参数/主题签名缓存纹理）；下方 Shape / Screen / Screen Size / Screen Angle / Dot Gain / Brightness / Contrast / Roughness / White Strength / Black Strength / Preserve White，标签复用 `zh-hans.tsv` 既有翻译（Halftone=网点、Dot=圆点等）。
- 测试：`photocraft-paint --lib halftone` 4 passed（3 条 LUT/公式/全点径单测 + 新增 `halftone_brush_prints_the_full_dot_size_range_without_delay` 验证 20/50/100% opacity 下网点面积、周期点与实心端，耗时 0.07s）；`brush_panel_tests` 更新整预设切换用例并通过（新增 `halftone_section_has_a_top_preview_and_adjustment_layer_controls`），仅余 3 条分支既有失败（Mode ComboBox、Hue jitter 断言、airbrush build-up label）。
- 交付：release（thin LTO，`-j 6`，静态 CRT）17m45s 构建成功，输出 `dist/photocraft-0.24.0-windows-x64-engine0235-halftone.exe`、`dist/photocraft-0.24.0-windows-x64-engine0235-halftone-portable.zip`，并同步 `dist/photocraft.exe`；旧包未覆盖。

## 24. 网点与纹理随画笔大小缩放 + 纹理双线性采样（2026-12-29）

用户反馈：缩小画笔时网点和纹理出现固定格子块，怀疑瓦片间距；GitHub 已先把第 23 节状态提交并打标签 `画笔网点-0.8`（commit `5be6c4c532`）。

- 根因：纹理坐标 `x / texture.scale` 与网点周期 `size` 都固定在文档像素，画笔缩小后图案间距不跟着缩，小笔刷只覆盖不到一个图案周期/格子，看起来是一块块固定方格；同时纹理用最近邻 `sample_wrap`，非 1.0 缩放时每个纹素直接变成方块。
- 修复：`paint/src/render.rs::texture_at_point` 改为「一个图案瓦片铺满 `画笔直径 × texture.scale` 文档像素」，CanvasLocked / StrokeLocked 用 `brush.size`，TipLocal 用当前 dab 直径，随画笔（含压力笔尖局部）等比缩放间距；`paint/src/halftone.rs::HalftoneMask::for_brush` 让网屏周期按 `brush.size / 20` 线性缩放（默认 20px 画笔下 `size` 即文档像素，保持调整层参数直觉），`BrushContext` 使用缩放后的 mask。
- 纹理采样：`tile.rs` 新增 `PatternImage::sample_bilinear_wrap`（环形边界双线性），`texture_at_point` 用它替换最近邻，370% 等非整数缩放不再显示一格格纹素方块；网点预览把当前画笔尺寸纳入缓存签名与 mask，缩画笔时顶部预览同步变密/变疏。
- 测试：`photocraft-paint --lib halftone` 5 passed（含新增 `halftone_and_texture_spacing_scale_with_brush_size`：网点 10/20/40px 周期 4/8/16、纹理 10/20/40px 间距严格等比、370% 下采样值连续）；`tile::tests::pattern_bilinear_wrap_blends_and_wraps` 通过；既有 `texture_modulates_coverage` 按新相对间距更新坐标后通过；`chunked_rendering_matches_one_shot` 通过。
- 交付：release（`-j 6`，静态 CRT）16m34s 构建成功，输出 `dist/photocraft-0.24.0-windows-x64-engine0235-halftone-scale.exe`、`-portable.zip`，并同步 `dist/photocraft.exe`；tag `画笔网点-0.8` 保留修复前备份。

## 25. 双重画笔兼容网点 + 网点强度（2026-12-29）

用户反馈：开启网点后双重画笔其他参数无效；网点需要「强度」，参考 C3 调整图层的强度模式。

- 强度：`Halftone` 新增 `strength: f32`（0..100%，默认 100，随 serde 保存，`bounded_for_render` 夹取）；`HalftoneMask::apply` 先取原始 coverage，`strength=0` 直接返回原笔刷覆盖，`strength=100` 返回完整网点，中间按 `original + (screen - original) * strength` 线性混合（调整层式强度）。非 dual 路径仍以 `m * opacity` 作为网点 tone；强度 0 时与普通笔刷 `m * opacity` 完全一致。Brush Settings 的 Halftone 顶部预览（含尺寸签名）随强度和画笔尺寸刷新，面板在 Screen 下新增 `Strength` 百分比控件。
- 双重画笔：`render.rs::stroke_mask_wet` 的 dual 分支在 `dual_blend` 前对次笔刷 coverage 应用次笔刷自己的纹理和 `ctx.halftone`（带强度），再与主笔刷按 dual 模式混合、叠加主笔刷纹理，最后对混合结果应用主笔刷网点（带强度）；次笔刷大小 / 硬度 / 间距 / 模式 / 强度 / 自设网点均可影响网点输出。主笔刷强度可在原双重笔刷结果与完整网点间过渡。
- 测试：`photocraft-paint --lib halftone` 7 passed（新增 `halftone_strength_blends_like_an_adjustment_layer`：0% 等于普通笔刷、50% 为混合、100% 为完整点且均值落在中点；新增 `halftone_works_with_dual_brush_and_its_parameters`：次笔刷大小与次笔刷网点改变最终网点输出）；`photocraft-ui-egui` 网点面板测试通过并断言 Strength 控件与强度变化刷新预览（brush_panel 全量 51 passed / 3 条分支既有失败）。
- 交付：release（`-j 6`，静态 CRT）19m50s 构建成功，输出 `dist/photocraft-0.24.0-windows-x64-engine0235-halftone-dual-strength.exe` 与 `-portable.zip`，并同步 `dist/photocraft.exe`；旧包未覆盖。

## 26. 网点参数改为固定文档像素（不再随画笔尺寸缩放）（2026-12-29）

用户明确要求：网点参数必须按实际像素固定，不能和尺寸绑定。

- 修复：移除 `HalftoneMask::for_brush` 的 `brush.size / 20` 周期缩放（`halftone.rs` 删除 `REFERENCE_BRUSH_SIZE`），`BrushContext::new` 直接使用 `HalftoneMask::new(&brush.halftone)`；网屏周期就是 `halftone.size` 的文档像素值，与画笔直径无关。网格跟着画布实际像素走，缩放画布时按画布缩放显示。
- 预览：`halftone_preview(ui,h)` 不再接收 `brush_size`，缓存签名不再含画笔尺寸，预览按固定像素网屏绘制，避免改笔刷大小导致预览密度变化。
- 纹理维持第 24 节行为（跟随画笔直径缩放 + 双线性）。
- 测试：`halftone_screen_stays_fixed_in_pixels_while_texture_scales_with_brush_size` 验证 `HalftoneMask::new` 周期恒为 `size`（8/12px），且 6/20/64px 画笔下 `stroke_mask` 沿 x 严格 8px 周期；`photocraft-paint --lib halftone` 7 passed；`cargo check -p photocraft-ui-egui` 通过。
- 交付：release（`-j 6`，静态 CRT）25m05s 构建成功，输出 `dist/photocraft-0.24.0-windows-x64-engine0235-halftone-fixed-px.exe` 与 `-portable.zip`，并同步 `dist/photocraft.exe`；旧包未覆盖。

## 27. 修复切换笔尖（Tip）复位网点等画笔参数（2026-12-29）

用户反馈：切换 Tip 后网点参数会被复位，要求修复并排查其他参数。

- 根因：第 23 节把主 lane 的 Tip 缩略图网格改成“命中预设就整预设 `tools.setBrush {preset}` 切换”，导致用户只换笔尖时 Texture / Halftone / 形状动态 / 颜色动态 / 湿边 / 混合等所有 section 都被目标预设覆盖，网点返回默认值（未启用）。
- 修复：`brush_sections.rs::tip_shape` 不再按 `entry.preset` 整预设替换，主/副 lane 点击 Tip 网格都只修改笔尖美术（`tip` / `triangle` / `square` / `c3_tip_math`），其余 section 原样保留；预设整切换仍只通过 Brushes 面板、预设菜单、画笔拾取器等 `tools.setBrush {preset}` 入口（仍走 `picked_over`，不会继承上一支画笔的纹理/网点）。
- 排查：源码中只有 `brush_panel.rs::clear_brush_controls`（清空画笔控件）和 `BrushSettings::picked_over`（整预设切换）会写回 `halftone`；Tip 网格、副 lane、参数 section 修改均不再触碰 halftone 或其他非 tip 字段。新增 UI 测试断言点击 Tip 后 journal 补丁不含 `preset`，且 size/hardness/angle/roundness/spacing/texture/halftone(enabled,size,angle)/color_attributes/color_dynamics/shape_dynamics/scattering/wet_edges/mix_settings/motion/build_up 全部保留。
- 测试：`cargo test -p photocraft-ui-egui --lib tip_grid --offline` 4 passed（含更新后的 `tip_grid_changes_only_the_tip_and_preserves_halftone_and_other_sections` 与 `tip_grid_clears_triangle_and_square_when_applying_artwork`）。
- 交付：release 构建成功（32m48s），输出 `dist/photocraft-0.24.0-windows-x64-engine0235-tip-preserve.exe` 与 `-portable.zip`，并同步 `dist/photocraft.exe`；旧包未覆盖。

## 28. 网点边缘硬度 Edge Hardness（2026-12-29）

用户要求：网点增加「边缘硬度」参数，默认 100%，调到 1% 时是朦胧的圆；要求性能优化与预设读写。

- 参数：`Halftone` 新增 `edge_hardness: f32`（camelCase `edgeHardness`，默认 100，范围 1..=100，`bounded()` 对非有限值回退 100 并夹取）；旧预设/旧工程 JSON 缺字段时由 `#[serde(default)]` 读成 100，新预设写出 `edgeHardness`（`Halftone` 的 serde 序列化/反序列化已单测）。
- 公式：`HalftoneMask::new` 预计算 `inv_edge = 1 / edge_width`，`edge_width = 1 + (size - 1) * (1 - edge_hardness/100)`（固定文档像素，随网点周期）。`screen` 中圆点/其他形状的 `sd` 与合并后的纸洞 `sd` 均改为 `clamp(0.5 - sd * inv_edge, 0, 1)`；硬度 100 时 `inv_edge = 1` 与原公式逐像素一致（1px 抗锯齿硬边），硬度 1 时边缘过渡展宽到整个网屏周期，半调圆点变为中心保留、外缘渐变到 0 的朦胧圆。
- 性能：不重新生成 LUT、无新增每像素三角函数或分支；只是把过渡宽度倒数在 `HalftoneMask::new` 里折叠好，每像素多一次乘法；形状几何仍来自 6 份静态预烘焙 512×512 LUT。UI 预览缓存签名来自 serde（含 edgeHardness），修改硬度只重绘一次预览纹理。
- UI：Brush Settings → Halftone 在 Strength 下新增 `Edge Hardness` 数值行（1..=100 %），加入 `ROW_LABEL_KEYS` 保证标签列宽足够；`zh-hans.tsv` 增加 `Edge Hardness / 边缘硬度`。
- 测试：`cargo test -p photocraft-paint --lib halftone --offline` 9 passed（新增 `edge_hardness_softens_round_dots_from_crisp_to_misty` 验证 100% 硬边/1% 朦胧圆/单调渐变，及 `edge_hardness_roundtrips_through_presets_and_defaults_for_old_files` 验证预设读写与旧文件默认值）；`halftone_section_has_a_top_preview_and_adjustment_layer_controls` UI 测试通过（Edge Hardness 控件存在且改动刷新预览）。
- 交付：release 构建成功（16m39s），输出 `dist/photocraft-0.24.0-windows-x64-engine0235-halftone-edge-hardness.exe` 与 `-portable.zip`，并同步 `dist/photocraft.exe`；旧包未覆盖。

## 29. 多选图层整体移动 / 多选选区内容一起移动（2026-12-30）

用户要求：图层面板多选后，按住 Ctrl/⌘ 或用移动工具可直接移动全部选中图层（形状层与普通像素层都支持）；存在选区时改为只移动所有选中图层在选区内的内容。

- 引擎（`cmd/float_cmds.rs`）：`Floating` 支持多片像素选区——`layers` 记录各像素层、`parts: Vec<Arc<CutParts>>` 记录各层切出的像素、`whole` 记录非像素层（形状/文字/智能对象/填充/调整/组）；新增 `float_layout`（按 `layer_multi_cmds::move_targets` 收集选中+链接层；单选保持旧语义；`select.float` 的选区蒙版只作用于像素层）与 `union_outline`（对各 `CutParts::outline()` 的 alpha 取逐 tile 最大值合并）；`displayed` / `place_into` 一次放置所有像素片，drop 时用 `layer_multi_cmds::move_layers` 把 `whole` 层整体平移，整个 drop 为一步 `Move` 历史；`copy=true`（Alt）只复制像素层选区像素，`whole` 层留在原地；`can_float` 检查所有部分的锁并给出单层/多层/带层名的提示。`layer_multi_cmds` 重导出 `move_layers`；`layer_copy_cmds::copy_to_document` 按 `floating.layers` 找对应 part 并应用 offset；`selection`/`snap_ui`/`tool_input` 改用 `Floating::outline()`。
- UI：`move_ui::moves_selected_pixels_with` 允许多选，只要 `float_layout` 中存在可见像素层且 `select.float` 启用；`carries_selection` 仅在多选且无法浮动时携带选区；浮动预览的 bounds 并上 `whole` 层范围；`transform_controls` 的多选框按浮动 outline ∪ `whole` 层框绘制；`tool_input::handle_move_pointer` 多选时 Ctrl/⌘（含形状/画笔等临时移动工具）不再 `pickAt` 重选单层、形状工具不再抢去做单形状组件编辑，多选+选区+可浮动时不再走整层 `command_moves_layer`；`selection_drag_kind` 允许 Ctrl 在选区外也浮动。
- 测试：UI `cargo test -p photocraft-ui-egui --lib -- canvas::move_ui::tests canvas::transform_controls_tests` 41 passed（新增多选 像素+形状移动工具、Ctrl+形状工具、多选+选区 像素层仅选区移动且形状整体移动、Ctrl+画笔多选选区移动，并改写多选选区历史/变换框测试）；引擎集成 `cargo test -p photocraft-engine --test it -- multi_layer_float_move` 3 passed（多片像素层一起 float/drop/undo、Alt 复制、像素+形状+选区整体平移形状）。引擎 lib 测试仍受仓库既有缺失符号编译错误阻塞，与本次改动无关。
- 交付：release（`-j 6`，静态 CRT）17m48s 构建成功，输出 `dist/photocraft-0.24.0-windows-x64-engine0235-multi-layer-move.exe` 与 `-portable.zip`，并同步 `dist/photocraft.exe`；旧包未覆盖。

## 30. 切换工具预设时未携带的画笔参数回落默认（2027-01-02）

用户反馈：切换预设时流量（Flow）参数也会被继承；要求切换预设时预设没有的参数一律归为默认，流量默认 100%，并排查其他同类继承。

- 根因：`tool.presets.select` 把预设的 `brush` 当补丁 `tools.setBrush {"brush": …}` 叠在当前画笔上（`merge_brush`），内置工具预设只存 `size` / `hardness`（如 `Soft Round 100 px`、`Hard Round 12 px`），其余字段（`flow`、`opacity`、`spacing`、`mode`、动态、纹理、锁定等）全部继承上一份画笔；UI `select_tool_preset` 切换工具后又对工具自己的画笔重复同一补丁合并。
- 修复：`tools.setBrush` 新增 `fresh: true` 参数——先以 `BrushSettings::default()` 为底（保留会话级的 `color` / `colorCmyk` / `background` / `erase` / `seed`，它们不是画笔参数）再合并 `brush` 补丁，补丁没写的字段一律回落默认（Flow 1.0 = 100%、Opacity 1.0、Spacing 0.1 等）。`presets/tools.rs::select` 与 UI `preset_panels/panels.rs::select_tool_preset` 都改用 `fresh`。
- 同类排查：工具选项同属「预设没写就继承」逻辑（如内置 `Radial Gradient` 只存 `gradient_style`，`crop` 预设只存部分字段）——`select_tool_preset` 现在先把该预设工具自己的选项恢复到默认，再套用预设里存的 `toolOptions`；其它工具的选项保持不动（#5524 / #7356），预设里的 `toolOptions` 解析失败时整体不改（沿用原做法）。画笔预设（Brushes 面板 / 右键拾取器 / `,` `.` / 导入）走 `BrushPreset::picked_over` 整份替换，缺字段由 serde 默认补齐，无此问题；风格预设的混合/不透明度、工具预设的 `foreground` 属于显式可选捕获，保持原设计。
- 测试：`cargo test -p photocraft-ui-egui --lib --offline -j 6 -- panels::preset_panels::tests tools::crop_presets::tests tools::crop_options_labels_tests` 27 passed / 1 既有失败（`window_menu_toggles_panels_and_color_tabs` 的 `dock_tabs.color == 2` 断言，与本次改动无关）；新增 `tool_preset_resets_the_parameters_it_does_not_carry`（Flow 0.25 → 切到 `Soft Round 100 px` / `Hard Round 12 px` 后 1.0，Opacity/Spacing 同样回落；Gradient 预设把 `gradient_dither`/`gradient_reverse` 恢复默认且不动 marquee 的 `feather`），引擎单测 `tool_preset_selection_defaults_the_brush_fields_it_does_not_store` 同源覆盖（`photocraft-engine --lib` 测试目标仍有既有编译错误，未运行）。
- 交付：release（`-j 6`，静态 CRT）17m19s 构建成功，输出 `dist/photocraft-0.24.0-windows-x64-engine0235-tool-preset-defaults-portable/` 与同名 `-portable.zip`，并同步 `dist/photocraft.exe`；旧包未覆盖。
