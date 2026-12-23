# SSSP：C3 原生工程格式（读写支持）

C3（`sssp_c3`，Swift/Metal）把作品存成 `.sssp`。它不是位图打包，是 **SQLite 数据库**；本仓库用 `crates/sssp` 读写它，和 C3 互通。PSD 存不下的东西（网点/半调、故障、网格、屏幕印刷…）只有 SSSP 留得住，所以图层行与菜单里给这类项打 `SSSP` 标记。

## 容器结构（与 `SSSPDocumentContainer.swift` 一致）

| 项 | 值 |
|---|---|
| 头 | `PRAGMA application_id = 0x53535350`（"SSSP"）、`user_version = 1` |
| 文档 | `document(id=1, document_id TEXT)` |
| 存档头 | `heads(kind ∈ manual/automatic, generation TEXT, saved_at REAL)`：一个文件里同时存手动保存与自动保存 |
| 元数据 | `metadata(head, scope, entity_id, json)`：项目 JSON 按实体拆开放——`root` 每个顶层键一行，`layer` 每层一行，`group` 每组一行，`layout` 存 `layers`/`groups` 的 id 顺序 |
| 像素 | `tile_payloads(version_id, width, height, tile_size, codec, data)` + `tile_refs(head, layer_id, x, y, version_id)`：每层按 `tile_size` 切块，**RGBA16Float 预乘、8 字节/像素**，`codec ∈ lzfse/raw` |
| 资源 | `resource_payloads` + `resource_refs`：JSON 里用 `{"$ssspResource": id}` 引用大块数据，C3 读出来时换成 base64 |
| 预览 | `previews(head, generation, data)`：PNG |
| 颜色身份 | `color_identity(head, layer_id, x, y, width, height, data)`：每像素 2 字节，纯黑处也能还原色相 |

图层 JSON 字段：`id/name/type/visible/locked/isSolidBackground/opacity/blendMode/clipsToLayerBelow/colorHex/style/adjustment/imageDataBase64/sourceProperties`。其中 `adjustment` 是 `{kind, payload, enabledKinds, strengths, processingOrder}`——**一个调整层可叠多种效果**，PSD 的单调整层表达不了。

## `crates/sssp` 提供的接口

- `read(path)` / `read_head(path, head)` / `heads(path)` / `is_sssp(path)`
- `write(path, &Project)`：写到临时邻居再改名，失败不会留下半个工程
- `split_layer` / `assemble_layer`：一层像素 ↔ 分块
- `encode_tile` / `decode_tile`：LZFSE 压不小就存 `raw`
- `inline` / `extract`：`{"$ssspResource": id}` ↔ base64
- `Project::new_document(w, h, tile)`

## 验证（真机）

`/Users/ddd/Desktop/小 p 设计/s2.sssp`：5000×6000、8 层、7789 块。

```
cargo test -p photocraft-sssp            # 4 项全过（含真文件回写比对）
cargo run -p photocraft-sssp --example dump -- <file.sssp>
```

回写后逐层比对：`id/name/type/adjustment` 一致，任取一块解码像素逐字节相同。

## 预览（首页日历缩略图）

`.sssp` 这个后缀在真实工程目录里出现了四种容器（`E:\作品\2026` 实测 59 个：58 个 OpenRaster zip + 1 个 SQLite；`Downloads` 另有两份 JSON 版），打开与首页日历缩略图必须四种都认：

| 种类 | 标识 | 缩略图来源 |
|---|---|---|
| C3 新版容器 | `SQLite format 3` + `PRAGMA application_id=0x53535350` | `previews` 表里的 PNG（C3 自己、本仓库另存时都会写） |
| C3 旧版/无预览容器 | 同上但 `previews` 为空 | `metadata` 图层导入后 `photocraft_compose::thumbnail` 合成，按 `canvas像素 × 24 B × 栅格层数` 计预算（900 MB 上限） |
| iOS 版 OpenRaster | ZIP，首条 `mimetype` = `image/openraster` | `Thumbnails/thumbnail.png`；没有就按 `stack.xml` 逐层解码、按 opacity/visibility 叠到 256 px（不建文档、不铺 RGBA32F 面） |
| C3 JSON 工程（旧格式） | 文本 JSON，`formatName:"sssp"`、`formatVersion:1`、`canvasWidth/canvasHeight/layers/layerOrder` | 栅格层 `imageDataBase64` 是整张 PNG（如 3508×2480）；`import_json` 后同预算（900 MB 上限）合成。`canvasTexture`（画布纹理/打光）**忽略不读也不告警**；无预览容器，文件 > 512 MB 不合成 |

- `crates/sssp`：`preview(path)` 只读 `previews`（manual 优先，缺了取 automatic），`summary(path)` 只读 canvas 尺寸与层数；两者都不解码 tile，2 GB 工程也是一次页读取。
- `crates/io/src/sssp.rs`：`thumbnail_png(path, max_dim)` 是唯一入口，按文件头分派（`PK` → ORA；首非空白字符 `{` → JSON）；`preview_png` / `import_path`（不再经临时文件）/ `json_thumbnail_png` / `composite_png` 是它的部件。**另存 `.sssp` 时写入 1024 px PNG 预览**，所以本仓库保存的文件永远命中第一条。JSON 版 `import` / `import_path` 共用 `import_json`：`layers` 按 `layerOrder` 排（顶到底，入文档反转为底到顶），调整层沿用 SQLite 版的 `adjustment_layer` 映射；尺寸不符画布的 PNG 放原点裁剪。
- `crates/io/src/ora.rs`：`thumbnail_file` / `thumbnail` 读 zip 版 `.sssp`；合成时忽略混合模式（iOS 版只写 `svg:src-over`），单层最大按画布尺寸解码，一次只留一层。sutu 的 `stack.xml` 有两处不合规，缩略图这边单独兜住：`sutu:*` 属性没声明前缀（解析前在根元素补 `xmlns:sutu`，不改文件）、层被删后 `src` 指向 zip 里已不存在的条目（跳过该层，不让整张缩略图失败）。
- 实测（`E:\作品\2026` 全量 59 个 `.sssp`，debug 构建）：59/59 都出图，zip 版 0.15–0.7 s、132 MB 的 SQLite 版 2.5 s；SQLite `previews` 为空的那份也靠图层合成拿到了图。JSON 实测：`sp__20260611165711.sssp`（8.75 MB，3508×2480，1 层「背景」）导入 0.34 s、无警告，缩略图 1024×724 用 0.48 s；`sp__20260616000340.sssp`（含 `lut` 调整层「调色 1」）导入 0.28 s，仅一条「lut 无对应调整」提示。
- `ui-egui/src/home_recent_ui.rs`：`load_scaled_image_bounded` 在 PSD 分支后识别 `sssp`，走 `read_sssp_thumbnail_bounded`（解码 + 缩到 `max_dim`），日历格、日条、长按 1024 预览共用。
- 打开/保存时的导入警告只进右下角通知卡（`notices::io_warnings`），状态栏只保留「已打开 x / 已保存 x」本身，同一条警告不会在通知卡和状态栏各出现一次。

验证：`cargo test -p photocraft-sssp preview`、`cargo test -p photocraft-io --lib sssp::`、`cargo test -p photocraft-io --lib ora::tests::thumbnail`、`cargo test -p photocraft-ui-egui --lib home_recent_ui::tests::recent_thumbnail`。

## UI 标记

- `panels/layer_row_ui.rs`：新增 `Indicator::Sssp`，网点调整层右侧画 `SSSP` pill，悬停说明「PSD 无此层类型」
- `menu_catalog::is_sssp_only` + `menus/render.rs`：`Layer → New Adjustment Layer → Halftone…`、`Image → Adjustments → Halftone…` 显示 `SSSP`

## 调整层栈：C3 合并、这里分面板

C3 把同类调整层里的所有效果合成**一个面板**：一层携带 `enabledKinds / strengths / processingOrder`，每个 kind 一个 payload；本工程是「一层一个 Adjustment、一种效果一个面板」，所以合并栈没有原生位置。

处理方式：**导入时把整段 C3 栈原样记在层上**（`layer.xmp` 里的 `sssp.adjustment` 包，PSD 也保留层 XMP），导出时再写回容器——

- **只渲染 C3 真正开着的那几项**：`enabledKinds` 里有的 kind（按 `processingOrder` 排序）才是生效的；面板自己的 `kind` 只是面板标题——一个合并面板可以叫 `halftone` 而只开了 `lineArt`。没有 `enabledKinds` 字段的老文件按 C3 的解码规则退回 `kind`。
- `enabledKinds` 存在但为空 = 这层在 C3 里整个关掉，这里同样不产生像素（存成 `Unsupported` 保真，并提示一句），**不能**按 `kind` 去套效果（`s2.sssp` 的 `psHueSaturation` 饱和度 -100 是关着的，套上去会把整幅画变灰）。
- 当前能渲染的 kind：`halftone`、`cmykScreenPrint`、`lineArt`、`psHueSaturation`、`gradientMap`、`curves`（控制点 0..255 → 0..1，`rgb` 进 master、`r/g/b` 进分通道，对应 C3 的 `curveLUTs()`）；导出时用编辑后的值刷新对应 payload（曲线层里没动过的点连同 bezier handles 原样写回）。
- 其余 kind（`enabledKinds`、`processingOrder`、`strengths`、各 payload）原样保留，C3 打开后仍是合并面板、顺序不变；
- 因此「C3 → 这里改色相/饱和度/网点 → 存回 C3」不丢栈；将来补哪个 kind，就在映射表里加一条，记录结构不用动。

真文件 `s2.sssp` 里那条调整层是 `psHueSaturation`，`enabledKinds=[]`（C3 里关着，`s2-4.sssp` 的预览是彩色的），所以导入成保真的 `Unsupported`、不生效；导出的单元测试会比对原文件与导出文件的 `processingOrder` / `enabledKinds` 是否一致。

## 接线（已完成）

- `crates/io/src/lib.rs`：`route()` 识别 `.sssp` 后缀或 `SQLite format 3` 签名 → `Route::Sssp`；`IoError::Sssp`
- `crates/io/src/sssp.rs`
  - **打开**：`import(name, bytes)` → `Document`（画布取容器尺寸、`canvasDPI` 作分辨率）。栅格层 `assemble_layer` → `f16 → f32` → `Surface(RGBA32F)`；调整层先按 `processingKinds`（`enabledKinds` 排序后）挑第一个能渲染的 kind——`halftone` → `Adjustment::Halftone`（`frequency` → `size = max(2, 180/frequency)`，即 C3 着色器的 `cellSize`；`colorMode == "color"` 才彩色；shape 认 circle/square/line/ellipse，缺字段给默认值）、`cmykScreenPrint` → `Adjustment::CmykScreenPrint`（payload 里平铺的 `cmykDotSize/cmykAngle/cmykCyan/cmykMagenta/cmykYellow/cmykBlack`）、`lineArt` → `Adjustment::LineArt`（payload 的 `lineArt{blendMode,color,intensity,sharpness,thickness,*Opacity}`）、`curves` → `Adjustment::Curves`（`controlPoints{rgb,r,g,b}` 0..255 → 0..1）；挑不出来时存成 `Adjustment::Unsupported { psd_key: kind, raw: 原始 JSON }` 并给一条提示，帧不乱、数据不丢；组按 `groups`/`parentID`/`insertionIndex` 重建为嵌套 Group（不再拍平）
  - **另存为**：`export(doc, ctl)` → 重新生成容器（tile 256、栅格层 `split_layer` 按块写、调整层回写 JSON、`Halftone` 反向生成 payload）。`Unsupported` 原样写回 C3 的 `{kind, payload, enabledKinds, strengths, processingOrder}`，所以「C3 打开 → 改 → 存回 C3」不丢效果；嵌套组、Fill/Text/Shape/Smart 像素化与 `pc` 扩展见下文「调整层映射与 `pc` 扩展」
  - **版本号**：每层的块 id 以层 id 做种子（`split_layer(..., &id)`），跨层不撞 `tile_payloads.version_id`（曾撞过：同名列的块互相覆盖，读回报 `tile falls outside the layer`）
- `apps` 保存路径：`files.rs` 的 `writable` 认 `sssp`，`.sssp` 文档另存默认还是 `.sssp`
- 图层行 `sssp_only()`：网点层，以及从 SSSP 导入、无本地实现的 C3 调整层（key 是 `gradientFault` 这种词而不是 4 字节 PSD key），右侧都打 `SSSP`

C3 的三个印刷类调整层在本地都是**独立的调整层类型**（不再挤进 C3 的合并面板）：`Layer › New Adjustment Layer › CMYK… / Line Art…`、`Image › Adjustments › CMYK… / Line Art…`，参数走 `layer.setAdjustment` 的 `cmykScreenPrint` / `lineArt` 两种 kind。CPU 实现在 `compose::adjust::cmyk_screen` / `line_art`，GPU 侧：CMYK 是解析 case（`compose.wgsl` 的 `case 27`），线条强化有自己的入口 `fs_adjust_near`（`Kernel::AdjustNear`，`case 28`，按 C3 的 `lineArtSampleWeight` / `zoneWeights` 复刻，双线性采样 `tex_a`、钳制在作品矩形内）。
GPU 与 CPU 的逐像素一致性有 `crates/gpu/tests/it/parity.rs` 的 `c3_printing_adjustments_match_cpu` 守着；线条强化在大于 `CHUNK=1024` 的画布上块边界会有极细接缝（块内只读得到本块像素），导出走 CPU 所以成图不受影响。

验证：`cargo test -p photocraft-io --lib sssp` —— 真文件 `s2.sssp`（5000×6000、8 层、7789 块）导入 8 层、含网点/未知调整、栅格层有像素；再导出回读，层数/画布/head 一致，再导入仍是 8 层。

## 调整层映射与 `pc` 扩展（P0–P4）

- **原生无损**：`halftone`、`cmykScreenPrint`、`lineArt`、`chromaticAberration`、`curves`、`gradientMap`、`psHueSaturation`（仅 master）、`levels`（仅 RGB master）、`psColorBalance`、`photoFilter`（密度 ×100 ↔ ÷100）、`posterize`、`lut`（`fileName/dimension/values`，红最快）。
- **子集映射 + 警告 + `pc.adjustment`**：多通道 Levels、HueSaturation 分色范围、非 RGB/pencil/超过 8 点的 Curves、GradientMap `dither`、Halftone `diamond/cross`。
- **纯扩展**：BrightnessContrast / Exposure / BlackWhite / ChannelMixer / Threshold / SelectiveColor 等写一个合法惰性 C3 栈（`kind` 为合法枚举、`enabledKinds: []`），完整 `Adjustment` 存入 `pc.adjustment`；任何路径都不再写 `kind:"unknown"` 或 PSD 4 字节 key。
- **图层字段**：`locked`、`isSolidBackground`、`clipsToLayerBelow`、`colorHex`、`style`（纯色 Stroke + DropShadow）、`groups`（嵌套 `parentID/insertionIndex`）、`activeLayerID` 正常写入/读回；不可映射的混合模式写 `normal` 并告警。
- **内容层像素化**：Fill/Text/Shape/Smart 导出为 tiles（内容+蒙版+效果先渲染，`opacity/blend/clip` 保留在层字段），`style` 置 `{}`；其中 Shape 额外写 `type:"shape"`（完整矢量、缓存与组件独立样式 `pc.content.componentStyles` 存入 `pc.content`，C3 把未知 type 当 raster 显示 tiles 并保留未知 `pc` 键；C3 重存写回 `type:"raster"` 时 PhotoCraft 仍按 `pc.content` 恢复矢量层），其余仍写 `type:"raster"`。Fill/Shape 可还原为可编辑层，Text/Smart 还原为栅格并警告。Fill/Shape 的效果另存到 `pc.effects`（它们的蒙版/矢量蒙版/帧照常保存），读回后从矢量路径/填充重新渲染并只应用一次蒙版与效果（Shape 的缓存由矢量重新渲染，不复用已烘焙 tiles）；Text/Smart 的 `pc` 仍保留蒙版/矢量蒙版/帧记录，但读回为栅格时不再叠加，避免二次应用。
- **`pc` 信封**（`version: 1`）：可选字段 `locks`、`label`、`mask`（画布尺寸 + 通道 + base64 f32 灰度）、`vectorMask`、`fillOpacity`、`frame`、`blendIf`、`advanced`、`effects`、`excludedChannels`、`linkGroup`、`xmp`（非调整层）、`content`、`group`（组扩展）、`adjustment`、`adjustmentFingerprint`。超过 256 KB 的 base64 字符串导出时经 `photocraft_sssp::extract` 放入 `resources`，导入先 `inline_resources()` 展开（兼容 C3 重存后的内联形态）。
- **读回优先级**：`pc.adjustment` 仅当 `adjustmentFingerprint`（`blake3:` 规范化 JSON 哈希，数值按 f64 值而非 JSON 写法参与哈希）与当前 C3 `adjustment` 一致时采用，否则以 C3 栈为准并提示「C3 调整参数已被修改」；`style` 的启用项更新 `pc.effects` 中对应的 Colour Stroke/DropShadow（保留超集效果与 `overprint`/`noise`/`useGlobalLight`/`knockOut` 等属性），没有对应项才新增，其余效果原样保留。C3 无对应字段的 `pc.*` 始终采用。C3 会整体替换顶层 `groups`，组扩展 `pc.group` 在 C3 重存后可能丢失（接受降级）。
- **旧栈清理**：从旧版 PhotoCraft 存下的 `kind:"unknown"` / PSD 4 字节 key 的调整层读入后是 `Unsupported`；写回前会校验 C3 的 23 种合法 `kind` 并过滤 `enabledKinds`/`processingOrder` 中的非法项，非法栈改写成合法惰性栈（`enabledKinds: []`）并把原始记录放进 `pc.adjustment`，旧文件重存也不会再写出 `kind:"unknown"`。
- **边界**：`pc.*` 依赖 layer id 保持 `pc-N`；C3 删除重建该层后扩展失效。PSD 溯源字段（`psd_blocks`/`psd_id`/`fill_cache`）不保存。
