# 保存色彩配置（Edit › Preferences › Saving）

「保存」分类让每种保存格式各自选择写入文件时使用的 RGB 色彩配置。保存（File › Save / Save As /
Save a Copy、格式选项对话框）与 Export As 导出时，程序先把**输出用副本**转换（Convert to Profile）到该
格式选定的配置再编码，文件内嵌的也是这个配置；正在编辑的文档本身不会被改色。

## 默认值

| 格式 | 扩展名 | 默认配置 | 理由 |
|---|---|---|---|
| SSSP | `.sssp` | Display P3（`display-p3`） | 用户指定：工程文件保留广色域。导入/导出在 `project.metadata` 的 `pcColorProfile`（base64 ICC）里保存文档配置 |
| TIFF | `.tif` / `.tiff` | Display P3（`display-p3`） | 用户指定：分层/扁平 TIFF 都写入 Display P3 ICC |
| PSD / PSB | `.psd` / `.psb` | sRGB（`srgb`） | Photoshop 默认 RGB 工作空间即 sRGB IEC61966-2.1，通用交付/网页默认 |
| JPEG | `.jpg` / `.jpeg` | sRGB | 浏览器、社交平台、冲印店都按 sRGB 解释（Adobe 对在线查看的建议） |
| PNG | `.png` | sRGB | PNG 规范推荐并可由 sRGB 块表达，浏览器默认按 sRGB 显示；避免 P3 图在忽略 ICC 的查看器里发灰 |
| WebP | `.webp` | sRGB | RFC 9649 的 ICCP 可选，SDR 网页内容以 sRGB 为通用默认 |
| PDF | `.pdf` | sRGB | 屏幕/网页 PDF 通用；CMYK 文档保持自身模式与配置，不参与此转换 |
| OpenRaster | `.ora` | sRGB | ORA 不存 ICC，读取方一律按 sRGB 解释（io 导出原本就对此告警） |

每个选项的取值为 `document`（保持文档自身配置）、`srgb`、`display-p3`、`adobe-rgb-compat`（Adobe RGB
(1998)）、`prophoto-compat`（ProPhoto RGB）。`document` 不做转换；未列出的格式（`.pcraft` 原生工程、
GIF / BMP / TGA / ICO / DDS / JXL 等）不参与本设置，维持原有导出行为：能内嵌 ICC 的保留文档配置，
不能内嵌 ICC 的在导出管线里转成 sRGB。

## 行为约定

- **只转换输出副本**：`engine::color_cmds::document_for_save(doc, spec, intent, bpc)` 在需要时克隆文档副本
  并调用 `convert_document`（与 Edit › Convert to Profile 同一实现：像素、蒙版之外的颜色、文字/形状/效果
  颜色、图层缓存都会转换并打上目标 ICC）。原文档的像素与配置不变，所以同一文档连续保存成不同格式不会
  累积色差。
- **文档已在目标配置**（按颜色比对 `same_colors`）：不转换；若文档未内嵌配置而工作空间就是目标配置，
  只给副本打上目标 ICC（不改变像素值）。
- **仅 RGB 文档**：Gray / CMYK / Lab / Indexed / Duotone 等文档保持自身模式与配置（例如 CMYK 的 TIFF
  不会被「默认 Display P3」改造成 RGB）。
- **转换参数**：渲染意图与黑点补偿取自 Color Settings（`session.color.settings.intent()/bpc`）。
- **嵌入开关**：Save / Save As / Save a Copy 默认嵌入配置（`EncodeOptions::embed_icc`，沿用原行为）；
  Export As 的 Embed Color Profile 复选框仍可关闭，此时像素已按所选配置转换但不写标签（与原先一致，
  由用户显式选择）。
- **Export As**：Color Profile 下拉列出上述 5 个选择；默认值跟随当前格式在 Saving 里的配置，切换格式时
  同步更新（PNG/JPG/WebP → sRGB，TIFF → Display P3），可通过 `settings.output_profile` 显式覆盖保存
  偏好，避免二次转换。
- **不介入的导出**：File › Export › Quick Export / Export Preferences / Save for Web 仍由它们自己的
  “Convert to sRGB”开关控制；引擎自动化命令、批处理（`file.scripts.imageProcessor`）等不含界面偏好的
  路径维持原有行为。

## 落地位置

- 偏好：`crates/engine/src/prefs.rs`（`Save` 结构、`Preferences::save`）、`crates/engine/src/prefs/validate.rs`
  （`SECTIONS` 的 `save`/`Saving` 项、`choices()` 8 个格式键）。
- 转换：`crates/engine/src/cmd/color_cmds.rs`（`save_target_profile`、`document_for_save`）。
- 应用：`crates/ui-egui/src/services.rs`（`ExportSettings::save_profiles/output_profile/save_intent/save_bpc`、
  `save_profile_for`、`document_for_save`）、`crates/ui-egui/src/app/files.rs`（`save_settings` 填入偏好与
  Color Settings 参数）、`apps/photocraft/src/services.rs`（`export` 闭包与 `save_through`）、
  `apps/photocraft-web/src/web.rs`（网页版 export 闭包）、`crates/ui-egui/src/dialogs/export_dialog.rs`。
- SSSP ICC：`crates/io/src/sssp.rs`（导出写 `pcColorProfile`，`import_json` / `import_project` 读回；大于
  256 KB 的 ICC 由 `photocraft_sssp::extract` 放进资源表，导入用 `inline_resources` 还原）。
- 界面文案：`crates/ui-egui/src/prefs/prefs_ui/fields.rs`（格式名、配置名、说明）与
  `crates/ui-egui/src/i18n/zh-hans.tsv`、`zh-hant.tsv`。
