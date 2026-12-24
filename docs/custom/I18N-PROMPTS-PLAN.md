# 界面提示多语言化修复计划（I18N-PROMPTS-PLAN）



* 日期：2026-12-23

* 仓库：`source/sss.photocraft`，当前分支 `engine-0235`（领先 `origin/custom-merged` 13 个提交，工作区有未提交改动）

* 状态：**2026-12-24 已完成 P0 / P1 全部、P2 优先子集（zh-hans、zh-hant 100%，ja 97.02%，14 条 `PROMPT_KEYS` 覆盖全部 33 个 `complete_menus` 语言）与 P3/P4 的 UI 边界兜底**；剩余：P2-3 其余 32 语言自研 127 条键、P3 的 `messageKey/messageArgs` 结构化管线与通知延迟翻译、P4-2 引擎错误结构化、P5 首页日历本地化。修复记录见 `docs/custom/PROJECT.md` 第 18 节

## 0. 结论摘要

截图里「正文英文 + 确定 / 取消中文」不是单条漏翻，而是三个问题叠加：



1. **词典缺口**：`This type layer must be rasterized…` 这 4 句 Rasterize 提示只存在于 22/34 个语言词典，`zh-hans`、`zh-hant`、`ja`、`de` 等 12 个语言全部没有，运行时回退成英文源文。

2. **覆盖率工具看不见提示文案**：所有对话框文案走的是 `tl!(text)` / `Kind::message()` 运行时变量，而 `xtask i18n-coverage` 只认字面量 `tl!("...")`。全仓约 360 处动态 `tl!(expr)` 调用、约 2550 条只能从词典反推的键不在统计内。`zh-hans` 报告 99.56% 覆盖，但按源码实际引用的词典字面量统计只有 94.4%（缺 172 条）。

3. **覆盖率工具当前跑不起来**：`zh-hans.tsv:3286` 与 `zh-hant.tsv:3228` 各有一个重复键 `Folder`，`cargo xtask i18n-coverage` 实测 exit 1，`bundled_catalogs_are_consistent` 测试也会红。

此外还有成体系的未本地化路径：引擎报错 / 状态栏 / 通知卡片仍是英文原文，自研功能有约 127 条键只写进了 `zh-hans`/`zh-hant`，切换到其它 32 种语言时这些功能反而显示英文。

## 1. 截图问题的直接原因

调用链：



* `crates/ui-egui/src/dialogs/rasterize_prompt.rs:55-65`：`Kind::message()` 返回 4 句英文之一（type /shape/smart object /fill）。

* `crates/ui-egui/src/dialogs.rs:409-411`：把 `message` 写入对话框字段。

* `crates/ui-egui/src/dialogs/rasterize_prompt.rs:199`：绘制时 `tl!(text)`，`text` 是运行时变量。

* `crates/ui-egui/src/i18n.rs:194-203`：当前语言词典查不到该英文源文时返回英文原文；`OK` / `Cancel` 按钮因词典有条目而显示中文。

实测这 4 句在 22 个词典中存在（az, bs, cs, da, es, fi, fr, he, hu, it, ka, ko, nb, pt-br, ro, ru, sr, sv, ta, th, uk, ur），在 12 个词典中缺失：`ar, de, el, hi, id, ja, nl, pl, tr, vi, zh-hans, zh-hant`。

## 2. 全面排查结果

### 2.1 词典现状（以真实 xtask 为准）

临时去掉上述重复键后运行 `xtask i18n-coverage`（运行后文件已按 SHA-256 校验还原）；该工具统计 2507 个源键：



| 语言      | 覆盖率               | 缺少数  |
| ------- | ----------------- | ---- |
| zh-hans | 2496/2507（99.56%） | 11   |
| zh-hant | 2466/2507（98.36%） | 41   |
| ja      | 2454/2507（97.89%） | 53   |
| de      | 2233/2507（89.07%） | 274  |
| ar      | 2203/2507（87.87%） | 304  |
| id      | 2232/2507（89.03%） | 275  |
| ta      | 2086/2507（83.21%） | 421  |
| hi      | 400/2507（15.96%）  | 2107 |

其它语言多在 88%–91%。但这是「xtask 能提取的键」的覆盖率，不等于提示文案覆盖率。

按另一份扫描（非测试 `ui-egui` 源码里出现的、词典里存在的字面量，共 3064 条）统计：



| 语言      | 已翻译 / 引用         | 缺失   |
| ------- | ---------------- | ---- |
| zh-hans | 2892/3064（94.4%） | 172  |
| ja      | 2862/3064（93.4%） | 202  |
| zh-hant | 2832/3064（92.4%） | 232  |
| de      | 2636/3064（86.0%） | 428  |
| id      | 2616/3064（85.4%） | 448  |
| ar      | 2603/3064（85.0%） | 461  |
| ta      | 2582/3064（84.3%） | 482  |
| hi      | 504/3064（16.4%）  | 2560 |

`zh-hans` 172 条缺口中包含大量真实可见的提示与状态文案，例如：



* 对话框 / 确认：4 句 Rasterize 提示、`Import Brushes` 标题、`Save for Web (Legacy)`、`Vanishing Point`、`Merge Channels` 等对话框标签。

* 状态 / 通知 / 报错：`Nothing to paste: the clipboard holds no image`、`Autosave failed: {error}`、`Recovered {name}`、`Step {step} ({id}) failed: {error}`、`GPU device was lost; using the CPU renderer.`、`GPU error; using the CPU renderer.`、`Invalid panel layout; restored the default dock`、`{shortcut} is already in use by {commands} and will be removed from it when you click OK.`、`{shortcut} assigned.`、`Preferences were reset: {error}`、`Display profile not used` 等。

按全部词典并集约 5057 条键统计（含上游遗留的 legacy 键、可能已不再引用）：`zh-hans` 约缺 1480 条，这就是 28 个「大词典」（4000–4600 条）与 `zh-hans`（3573 条）的体量差；legacy 键需要先由 P1 的准确提取确认是否仍在使用，再决定是否补翻。

### 2.2 提示文案的动态键不入覆盖统计



* `xtask/src/i18n_coverage.rs:176-200` 的 `tl_keys` 只扫描字面量 `tl!("`；`tl!(var)` 全部漏掉。

* 扫描到 **360 处动态&#x20;**`tl!(expr)`，集中在：对话框 `Kind::message()` / `trn` 结果、工具告警（`brush_refusal`、`retouch_ui`、`eraser_ui`、`options_bar`、`zoom_field`、`transform_controls`、`move_lock`、`type_tool/pointer`）、表驱动标签（`filter.name()`、`tool.label()`、`mode.label()`）等。

* 实测完全没有任何词典条目的提示：


  * `brush_refusal.rs` 3 条 `Could not use the {tool} because …`（target layer is hidden / layer is locked / pixels in a group cannot be edited…）：**0/34**。

  * 自研 SSSP 提示 `Only an SSSP project keeps this layer: PSD has no 网点 adjustment`：**0/34**（连 `zh-hans` 都没有，目前永远英文）。

  * `No pixels are selected.`：**3/34**。

  * `Import Brushes` 标题：28/34，`zh-hans` 缺失。

* `xtask` 的 `menu_catalog.rs` / `menus.rs` / 引擎 `CommandSpec` 提取也只覆盖菜单与命令标签，不覆盖对话框标题 `__label` 等数据驱动字符串。

### 2.3 错误弹窗、状态栏、通知卡片仍有大量英文原文



* **Error 弹窗不翻译**：`dialogs.rs:409-411` 直接 `ui.label(message)`，没有 `tl!`；标题 `Error` 才走 `tl!`（`dialogs.rs:894`）。从引擎返回的错误在 `zh-hans` 下正文就是英文。

* **状态栏原样绘制**：`panels/chrome_ui.rs:255,266` 直接绘制 `app.ui.status`，没有翻译。

* **命令错误原样进状态栏**：`app/commands.rs:201-203` 的 `Err(e) => self.ui.status = e.clone()`；`canvas/cursors.rs:190-196` 还把引擎错误同时放进状态栏和 Error 弹窗。UI 共 332 处 `.ui.status =` 赋值，其中约 228 处的右值不是直接的 `tl!` / `i18n::`（多为 `e.clone()`、引擎返回值或辅助函数）。

* **引擎没有 i18n**：粗扫非测试代码，`crates/engine/src` 至少有 162 处 `Err("…".into())` + 126 处 `Err(format!(…))`，全部 `format!` 约 1509 处，均为英文。

* **通知卡片（toast）**：`notices.rs:45-48` 在绘制时对 `title` / `lines` 调 `i18n::t`，但 `notices.rs:155-174` 的 `io_warnings` 行来自引擎 / 编解码器 warning、`file_failures` 行来自文件失败信息，都是英文自由文本，查不到键，原样显示；`notices.rs:178-185` 的 `error` 在入队前翻译一次，语言切换不会更新已入队卡片。

* **翻译时机不统一**：


  * 打开时翻译：`delete_layer_prompt.rs:26-31`、`disk_change_prompt.rs:27-34`、`replace_prompt.rs:25-31`、`preset_group_prompt.rs:52-70`、`open_prompt.rs` 损坏文档文案。

  * 绘制时翻译：`rasterize_prompt.rs:199`、`mask_trash_prompt.rs:68`。

  * 不翻译：`dialogs.rs:410` Error、上述引擎错误直出路径。

  * 后果：弹窗打开期间切换语言行为不一致；`ui.inspect` 里 `message` 有时是英文键、有时已是译文。

### 2.4 自研功能字符串只进了中文词典



* 约 **127 条键只存在于&#x20;**`zh-hans`**&#x20;/&#x20;**`zh-hant`（其中 104 条仅 `zh-hans`，23 条两者都有），其余 32 个词典完全没有。切到日 / 德 / 法 / 俄等语言时，自研功能显示英文。

* 例子：`brush_share_dialog.rs`（`Share Brushes`、`Export ({n})`、`Import ({n})`、`No brush presets to share`、`Select at least one preset to export/import`、`Brush {n}`）、形状 / 矢量面板（`Delete Path`、`Duplicate Path`、`Fill Path`、`Save Path`）、`tool_reset.rs` 的 `Reset All Tools`（该句其它语言有，但相关自研句只在 zh-hans）、SSSP 图层保留提示等。

* 自研首页日历：`home_recent_calendar.rs:999-1017` 只有 `zh` / `ja` 分支，其它语言用英文月份；`home_recent_ui.rs:918-921` 直接写死 `"{year}年{month}月{day}日"` / `"{month}月{day}日"` / `"{year}年{month}月"`，没有进词典。

### 2.5 工具链与文档的缺口



1. **重复键导致工具失败**：`zh-hans.tsv:3286` 与第 235 行重复 `Folder→文件夹`；`zh-hant.tsv:3228` 与第 237 行重复 `Folder→資料夾`。`xtask/src/i18n_coverage.rs:493-495` 的 `parse_catalog` 直接返回 `Err`，实测 `xtask i18n-coverage` exit 1；`crates/ui-egui/src/i18n/tests.rs:535-542` 的 `bundled_catalogs_are_consistent` 会失败。

2. `complete_menus`**&#x20;语义过宽**：它实际只覆盖菜单 / 命令 / 字面量 `tl!`，不代表提示、错误、状态栏完整。

3. **文档政策与需求冲突**：`docs/localization-zh-hans.md:40-42` 明确写「状态消息、错误与自动化输出保持英文」，与「把各种提示都改为多语言」不一致，需要改写为：**UI 内所有提示本地化；CLI / MCP / 自动化通道保持英文 ID 与英文结果**。

4. `docs/localization.md` 的覆盖率定义也只按 xtask 口径，缺「提示覆盖率」。

## 3. 目标与验收标准

**范围（要做）**：所有用户可见提示，包括模态确认 / 警告 / 错误弹窗、工具拒绝告警、Error 对话框、状态栏消息、通知卡片（toast）、弹窗 / 面板标题与提示性 tooltip、自研功能提示、首页日历文案。目标语言为全部 34 个词典（`hi` 当前有意不完整，按现状排除并标注）。

**非目标**：命令 ID、文件路径、图层 / 预设 / 文档名、CLI/MCP/ 自动化输出（继续保持英文，避免破坏脚本）。

**验收标准**：



1. `zh-hans.tsv` / `zh-hant.tsv` 无重复键；`cargo xtask i18n-coverage` exit 0；`cargo test -p photocraft-ui-egui --lib i18n` 全绿。

2. 新增提示键守卫测试：`complete_menus` 的 33 个语言对所有「提示键」缺失为 0（`hi` 除外）；报告按语言列出缺失。

3. 截图场景：`zh-hans` 下 Rasterize 4 种提示全部中文，`ja`/`de`/`fr` 等 12 个语言也不再回退英文。

4. 源码中用户可达的提示路径不再有「英文自由文本直出」：Error 弹窗、状态栏、通知卡片在 `zh-hans` 下显示中文；引擎错误 / 警告通过结构化键或 UI 侧映射本地化，且自动化通道输出保持英文不变。

5. `zh-hans` 按源码引用的 172 条缺失至少清零提示 / 状态 / 弹窗子集，并补齐其余引用键；自研 127 条键补齐到其余语言（至少 `zh-hant, ja, ko, de, fr, es, ru, it, pt-br` 先全量，再覆盖其余语言）。

## 4. 分阶段修复方案

### P0 修复词典与工具链（约 0.5 小时）



1. 删除 `zh-hans.tsv:3286` 与 `zh-hant.tsv:3228` 的重复 `Folder` 行（保留 235 / 237 行的首条），注意保留工作区里已有的未提交 `Brush {n}` 等改动。

2. 运行验证并留存基线：

* `cargo test -p photocraft-ui-egui --lib i18n`

* `cargo xtask i18n-coverage`（exit 0，期望 `zh-hans 11 missing / zh-hant 41 missing / ja 53 missing`）

1. 基线报告可归档到 `build/logs/i18n-coverage-YYYYMMDD.txt`（不提交）。

### P1 让提示键可提取、可守卫（约 0.5–1 天）



1. **提示文案定义改为字面量&#x20;**`tl!`：逐一把以下动态键改为在定义处直接写 `tl!("字面量")`（或 `const` 字面量被 xtask 能解析），让现有提取器自动收录：

* `dialogs/rasterize_prompt.rs` 的 `Kind::message()` 4 句；

* `tools/brush_refusal.rs` 的 HIDDEN / LOCKED / GROUP 3 句；

* `tools/retouch_ui.rs`、`tools/eraser_ui.rs`、`panels/options_bar.rs`、`canvas/zoom_field.rs`、`canvas/transform_controls.rs`、`tools/transform_tool/begin.rs`、`tools/move_lock.rs`、`tools/type_tool/pointer.rs`、`tools/analysis_ui.rs`、`dialogs/preset_group_prompt.rs`、`tools/tool_reset.rs`、`dialogs/brush_share_dialog.rs`、`preset_files_ui.rs` 等处的告警 / 标题键。

* 表驱动标签（`filter.name()`、`tool.label()`、`mode.label()`）继续允许动态，但需要下面的运行时守卫测试兜底。

1. **扩展&#x20;**`xtask/src/i18n_coverage.rs`：

* `tl_keys` 支持解析 `tl!(IDENT)` / `tl!(&IDENT)`（解析同文件 `const IDENT: &str = "…"`）以及 `tr_ctx` 键；

* 增加 `--prompts` 或 `--strict` 模式：对提示键集合检查 `complete_menus` 语言缺失即非零退出；

* 报告增加「提示键缺口」小节，避免 `complete_menus: true` 误导。

1. **新增运行时守卫测试**（放在 `crates/ui-egui/src/i18n/live_tests.rs` 或新 `prompt_coverage_tests.rs`）：

* 维护 / 生成 `PROMPT_KEYS` 清单（对话框 / 告警 / 通知 / 状态提示的英文源键），断言 `zh-hans, zh-hant, ja, de, fr, es, ru, it, pt-br, ko, …`（`complete_menus` 语言）每条都存在；

* 失败信息按语言列出缺失键，便于批量补词。

1. 更新 `docs/localization.md` / `docs/localization-zh-hans.md`：补充提示覆盖率口径，改写「状态 / 错误保持英文」条款（自动化通道仍英文）。

### P2 补齐提示翻译（约 1–2 天）



1. `zh-hans`**&#x20;优先**：

* 补 xtask 实测的 11 条：`CMYK…`、`Color Jitter`、`Could not encode the brush preset pack`、`D`、`Desaturate Preview`、`Imported brush {preset} from {file}`、`Interlace`、`Line Art…`、`Only an SSSP project keeps this layer: PSD has no 网点 adjustment`、`Reconstructs the field under the brush instead of warping it`、`low`。

* 补 4 句 Rasterize 提示（建议译文见附录 B）。

* 补 `brush_refusal` 3 条模板、`No pixels are selected.`、`Import Brushes` 标题、`Share Brushes` 等自研 / 提示键。

* 清理 172 条引用缺失中的提示 / 状态 / 通知 / 对话框子集（例如第 2.1 节列出的 20 余条），其余标签类一并补齐。

1. **补齐 12 个缺 Rasterize 的语言**：`ar, de, el, hi, id, ja, nl, pl, tr, vi, zh-hans, zh-hant`；把 `brush_refusal` 3 条模板和 SSSP 提示加到全部 34 个词典（至少除 `hi` 外的 33 个）。

2. **fork 自研 127 条键**：以 `zh-hans` 为母本翻译到其余 32 个词典（英文源键用代码里的字面量），先保证 `zh-hant, ja, ko, de, fr, es, ru, it, pt-br`，再覆盖余下语言。

3. 复数键（`@plural`）缺失项按 xtask 报告逐条补齐，保持 `{group}` / `{n}` 等占位符与单复数规则。

4. 全局术语校对：统一 `图层 / 图层蒙版 / 矢量蒙版 / 栅格化 / 智能对象 / 调整图层` 等术语（沿用 `docs/localization-zh-hans.md` 术语表）；占位符、弯引号、省略号不得增删。

### P3 统一弹窗 / 提示渲染管线（约 1–2 天）

目标：**字段存英文 key + 参数，绘制时统一翻译**；兼容现有 `ui.inspect` 与测试。



1. 在 `ui-egui` 增加提示字段约定（最小侵入）：

* 对话框 JSON 增加 `messageKey`、`messageArgs`（对象）；原 `message` 保留为兼容快照（可由 key 生成），绘制时优先用 `messageKey + messageArgs`，否则回退对 `message` 调 `tl!`。

* 提供公共 helper 例如 `prompt_text(fields) -> String`（`i18n::fmt(tl!(key), args)`），所有对话框 body 改用该 helper。

1. 迁移以下对话框 / 提示（逐个改、逐个补测试）：

* Error 弹窗：`dialogs.rs:409-411` 用 helper 翻译 `message`；`Error` 标题走 `tl!`；

* `delete_layer_prompt.rs`、`disk_change_prompt.rs`、`replace_prompt.rs`、`open_prompt.rs`、`preset_group_prompt.rs`、`mask_trash_prompt.rs`、`rasterize_prompt.rs`；

* `dont_show_again.rs` 的 title/message/ok\_label、`dialogs/actions stop` 文案；

* `brush_share_dialog.rs`、`tool_reset.rs` 的 `__label` / `message` 字段改为 key；

* `dialog title` 里 `tl!(&title(d))` / `tl!(&with_dots)` 的标题键纳入 P1 清单。

1. 状态栏：`app.ui.status` 改为通过 helper 赋值（`set_status_key` / `set_status_error`），或在 `chrome_ui.rs:255,266` 绘制处包一层 `i18n::t(&app.ui.status)` 作为兜底；优先改造 228 处未走 `tl!` 的赋值点中用户可见的错误路径。

2. 通知卡片：入队时保存 key + 参数（或英文模板 + args），绘制时翻译；`notices::io_warnings` / `file_failures` 接入 P4 的结构化警告 / 失败信息。

3. 测试更新：调整依赖 `fields["message"]` 为已译文的 live tests，保持控制通道结构兼容（`message` 仍存在，新增字段向后兼容）。

### P4 引擎错误与警告多语言（约 2–4 天，可分批交付）



1. **UI 边界先兜底**：`DialogKind::Error`、`ui.status`、`notices::error` 入口对英文源文本调用 `i18n::t`（词典已有键即命中，查不到保持原文，不引入回归）。这一层不需要改引擎即可先在 `zh-hans` 生效。

2. **引擎错误结构化（核心）**：

* 优先处理用户命令错误：图层锁定 / 隐藏 / 组内像素、空选区、非像素图层、调整 / 滤镜不适用、变换锁定、图层蒙版 / 矢量蒙版错误、文件打开 / 保存失败、预设导入失败、GPU 回退等；

* 建议在 `photocraft-engine` 定义稳定的 `UiMessage { key: &'static str, args: … }`（或 `UiError`），`Display` 仍输出英文供 CLI/MCP/ 日志；UI 层只按 `key + args` 翻译；

* 把高频 `Err(format!("…{runtime}…"))` 改为「英文模板键 + 具名参数」，避免把运行时值烘焙进源文导致查不到键；

* 不逐个翻译内部 `format!`（粗扫 1509 处，多数不可达或仅日志）；按「UI 可达」清单推进，每批附使用例子与回归测试。

1. **警告 / 编解码器信息**：`warnings: Vec<String>`（打开、保存、导出、导入、RAW 等）改为 `WarningId + args` 或至少在 UI 侧建立已知英文模板映射；通知卡片按 key 翻译。

2. **自动化兼容**：CLI/MCP/ 脚本通道继续拿英文 / 命令 ID（`docs/localization.md` 已保证），由 UI 层单独本地化；加一条测试锁定 `ui.inspect` 的英文 / 结构不变。

### P5 自研功能对齐、文档与 CI（约 0.5–1 天）



1. 自研功能文案补齐到所有词典（127 条）；`home_recent_calendar.rs:999-1017` 的星期 / 月份 / 日期格式改用 `tl!`/`trn` 或语言表，不再只判断 `zh`/`ja`。

2. 新增约定写入 `docs/custom/AGENTS.md` / `docs/localization*.md`：

* 新增用户可见文案必须在**定义处**使用字面量 `tl!`/`trn`，不得对格式化后的字符串或动态变量调用 `tl!` 承载新文案；

* 新功能 PR 必须更新全部语言词典（至少 `zh-hans, zh-hant, ja, ko, de, fr, es, ru, it, pt-br` 与英文源键），否则 `prompt_coverage_tests` 失败；

* `complete_menus` 与「提示完整」分开标注（或新增 `complete_prompts`），`hi` 保持明确不完整。

1. CI / 本地门禁：

* `cargo test -p photocraft-ui-egui --lib i18n`（含 `bundled_catalogs_are_consistent`、新增提示守卫）；

* `cargo xtask i18n-coverage --strict`（重复键 / 提示缺失非零退出）。

## 5. 任务与优先级一览



| ID   | 优先级 | 任务                                        | 主要文件                                                   | 验收                         |
| ---- | --- | ----------------------------------------- | ------------------------------------------------------ | -------------------------- |
| P0-1 | P0  | 删除 `zh-hans` / `zh-hant` 重复 `Folder`      | `i18n/zh-hans.tsv:3286`、`zh-hant.tsv:3228`             | xtask exit 0；catalog 测试绿   |
| P1-1 | P1  | 提示文案改为字面量 `tl!`（约 20+ 处动态键）               | `dialogs/*`、`tools/*`、`notices.rs`                     | 覆盖报告出现全部提示键                |
| P1-2 | P1  | 扩展 xtask 提取 + `--strict`                  | `xtask/src/i18n_coverage.rs`                           | 提示缺口可量化、非零退出               |
| P1-3 | P1  | 提示键守卫测试                                   | `i18n/live_tests.rs` 或新测试文件                            | 缺任何 `complete_menus` 语言即失败 |
| P2-1 | P1  | 补 `zh-hans` 提示与状态缺失（11 + 172 中提示子集）       | `i18n/zh-hans.tsv`                                     | 截图 4 句等全部中文                |
| P2-2 | P1  | 补 12 语言 Rasterize + 34 语言 brush refusal 等 | 各 `i18n/*.tsv`                                         | 无提示键回退英文                   |
| P2-3 | P1  | 自研 127 条键补到其余语言                           | 各 `i18n/*.tsv`                                         | 切 ja/de/fr 等不显示英文自研文案      |
| P3-1 | P2  | 对话框 `messageKey/messageArgs` 与 helper     | `dialogs.rs`、`dialogs/*`                               | Error / 确认框随语言实时切换         |
| P3-2 | P2  | 状态栏 / 通知统一翻译                              | `chrome_ui.rs`、`notices.rs`、app 赋值点                    | `zh-hans` 无英文状态直出          |
| P4-1 | P2  | UI 边界兜底翻译                                 | Error / 状态栏 / 通知入口                                     | 词典已有键立即生效                  |
| P4-2 | P2  | 引擎用户可达错误结构化                               | `crates/engine/src/**`                                 | 高频错误中文显示、自动化输出不变           |
| P5-1 | P3  | 日历 / 自研 i18n、文档与 CI 门禁                    | `home_recent_calendar.rs`、`home_recent_ui.rs`、`docs/*` | 新功能不再漏翻                    |

工作量合计：P0–P3 约 3–5 个工作日；P4 按引擎错误面分批，首批 2–4 天；P5 约 0.5–1 天。

## 6. 验证清单



1. `cargo test -p photocraft-ui-egui --lib i18n`：`bundled_catalogs_are_consistent`、`every_language_packs_into_the_binary`、新增提示守卫全部通过。

2. `cargo xtask i18n-coverage --strict`：exit 0；`zh-hans`、`zh-hant`、`ja`、`de` 等提示键缺口为 0。

3. 截图复现路径回归：把界面语言设为 `zh-hans`，在文字 / 形状 / 智能对象 / 填充图层上触发栅格化 → 4 种提示正文均中文；切 `ja`、`de`、`fr` → 对应语言显示，不出现英文源句。

4. 错误路径抽查（`zh-hans`）：`brush_refusal` 隐藏 / 锁定 / 组内提示、空选区提示、`Nothing to paste…`、`Autosave failed…`、`GPU device was lost…`、`Recovered {name}`、`{shortcut} is already in use…`、Error 弹窗与通知卡片。

5. 自动化不回归：`ui.inspect` 字段仍包含 `message`（结构兼容），CLI/MCP 输出仍为英文 / 命令 ID。

6. 语言切换：弹窗打开期间切语言，正文与标题随界面语言刷新（P3 后）。

## 7. 风险与注意事项



* 词典由 `build.rs` 打包进二进制，改 TSV 后必须重新编译才会生效；`include_str!`/packed catalogs 的测试会检查占位符，改译文时不要改动 `{}`、`{{}}` 占位符、弯引号与省略号。

* 当前工作区有未提交改动（`zh-hans.tsv`、`zh-hant.tsv` 各 1 行 `Brush {n}` 等）且分支 `engine-0235` 领先 `origin/custom-merged` 13 个提交；P0 编辑请基于当前工作区，逐文件核对 diff，不要覆盖未提交内容。

* 不要在 `tl!` 内对 `format!` 后的整句做查表（运行时值会使键永远匹配不到）；统一「英文模板键 + 具名参数 + 绘制时 `fmt`」。

* 已翻译字符串再次 `tl!` 一般不会命中（保持原样），但不要依赖对译文做二次查表；P3 起用显式 key。

* 自研功能字符串量较大（约 127 条 × 32 语言）；建议机器翻译初稿 + `zh-hans` 语义校对，先覆盖核心 9 种语言再铺开；`hi` 当前不完整，除非需求明确，否则不纳入本轮验收。

* 引擎错误面很大（粗扫 288 处 Err + 1509 处 `format!`），必须按「UI 可达 / 高频」分批，不要一次性全仓替换；CLI/MCP 英文输出是兼容性约束。

## 附录 A：xtask 实测缺失源键清单（修复重复键后）

`zh-hans`（11 条）：

`CMYK…`、`Color Jitter`、`Could not encode the brush preset pack`、`D`、`Desaturate Preview`、`Imported brush {preset} from {file}`、`Interlace`、`Line Art…`、`Only an SSSP project keeps this layer: PSD has no 网点 adjustment`、`Reconstructs the field under the brush instead of warping it`、`low`

`zh-hant`（41 条）节选：

`Anchor Point`、`Anchor Smooth`、`Brush group`、`Brush presets menu`、`Close preview`、`Drive`、`Esc or click outside to close`、`Export ({n})`、`Export All`、`Format: {format} · {n} presets`、`Free space`、`Group: {group}`、`Guide`、`Image tip as a new brush preset` 等。

## 附录 B：截图 4 句的 `zh-hans` 建议译文



* `This type layer must be rasterized before proceeding. Its text will no longer be editable. Rasterize the type?`

  → 必须先栅格化此文字图层才能继续，栅格化后文字将无法再编辑。要栅格化文字吗？

* `This shape layer must be rasterized before proceeding. It will no longer be editable as a shape. Rasterize the shape?`

  → 必须先栅格化此形状图层才能继续，栅格化后它不再是可编辑的形状。要栅格化形状吗？

* `This smart object must be rasterized before proceeding. Edit Contents will no longer be available. Rasterize the smart object?`

  → 必须先栅格化此智能对象才能继续，栅格化后将无法再使用 “编辑内容”。要栅格化智能对象吗？

* `This fill layer must be rasterized before proceeding. Its fill content will no longer be editable. Rasterize the layer?`

  → 必须先栅格化此填充图层才能继续，栅格化后填充内容将无法再编辑。要栅格化图层吗？

## 附录 C：关键文件索引



* 词典目录：`crates/ui-egui/src/i18n/*.tsv`（34 个 TSV，源文英文）

* 语言注册与回退：`crates/ui-egui/src/i18n.rs`

* 词典一致性与动态测试：`crates/ui-egui/src/i18n/tests.rs`、`crates/ui-egui/src/i18n/live_tests.rs`

* 覆盖率工具：`xtask/src/i18n_coverage.rs`

* 弹窗框架：`crates/ui-egui/src/dialogs.rs`、`crates/ui-egui/src/dialogs/*.rs`

* 通知：`crates/ui-egui/src/notices.rs`

* 状态栏：`crates/ui-egui/src/panels/chrome_ui.rs`

* 命令错误转状态：`crates/ui-egui/src/app/commands.rs`

* 引擎命令错误源：`crates/engine/src/**`

* 本地化说明：`docs/localization.md`、`docs/localization-zh-hans.md`

* 自研日历：`crates/ui-egui/src/home_recent_calendar.rs`、`home_recent_ui.rs`