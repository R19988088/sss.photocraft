# SSSP 图层属性保真审计与修复计划

- 日期：2026-12-21
- 代码基线：`source/sss.photocraft`，分支 `engine-0235` @ `93206ae279`（工作区另有 12 个与本计划无关的 vector 工具未提交改动）
- 对照参考：`E:\000 app\sssp_c3\Sources`（C3 源码：`SSSPProjectStore.swift`、`DrawingAdjustmentModels.swift`、`DrawingAdjustmentValueModels.swift`、`DrawingAdjustmentPayloadSupport.swift`、`DrawingCurveCore.swift`、`DrawingLUTModels.swift`、`DrawingLayerStyleModels.swift`、`C2PanelModels.swift`、`ContentView.swift`）
- 触发案例：保存 `E:\作品\2026\2026122101.sssp` 时状态栏告警
  `Curves 1: Curves cannot be expressed in SSSP yet and is saved empty`

---

## 0. 结论速览

**结论：SSSP 现在存不下全部图层属性。** 缺口分四类，严重度从高到低：

| # | 缺口 | 现状 | 是否有警告 |
|---|---|---|---|
| 1 | **Group 的子层整体不导出** | `export` 只遍历 `doc.layers` 顶层；组只写成一个空的 `type:"raster"` 层，组内所有图层在 `.sssp` 里根本不存在 | 文案说 "Group layers are flattened away"，与事实不符 |
| 2 | **Fill / Text / Shape / Smart Object 层内容 100% 丢失** | 写成 `type:"raster"`，但既不写 tiles 也不写 `imageDataBase64` → 空像素层 | 文案说 "flattened away"，与事实不符 |
| 3 | **17 种本地调整层导出为空壳**（本次警告） | 只有 Halftone / CmykScreenPrint / LineArt / ChromaticAberration 四种有 `new_stack_json` 序列化器；其余（含 Curves）落到 `kind:"unknown", enabledKinds:[]`，C3 连 `adjustment` 都解不出来 | 有警告（本次截图这一条） |
| 4 | **C3 schema 本来就没有的图层属性静默丢失** | 蒙版、矢量蒙版、填充不透明度、完整图层样式、Frame、链接组、Blend If、高级混合、排除通道、非调整层的 XMP 等 | **无警告** |
| 5 | **C3 能存、导出器没写 / 导入没读** | `groups`、`colorHex`（硬编码 `#FFFFFF`）、`style`（恒为 `{}`）、`isSolidBackground`（恒 `false`）、`locked` 子锁、`clipsToLayerBelow` 导入不读、`activeLayerID` 写空串、7 种混合模式被静默降级为 `normal` | 多数无警告 |

**本次警告的直接根因**（P0，改动很小）：

- `crates/io/src/sssp.rs:722-727` 的 `new_stack_json()` 只尝试 `halftone / cmykScreenPrint / lineArt / chromaticAberration` 四个分支；
- 「Curves 1」是 PhotoCraft 本地新建的 `Adjustment::Curves`，没有从 C3 导入时记录的栈（`recorded_stack(layer)` 为 `None`），于是走 `sssp.rs:1035-1045` 的兜底，写出 `"kind": "unknown"`；
- C3 的 `DrawingAdjustmentKind` 枚举没有 `"unknown"`，`SSSPProjectStore.swift` 里 `adjustment = try? c.decode(DrawingAdjustmentLayerConfig.self, forKey: .adjustment)` 解失败变成 `nil`，进渲染配置时 `adjustment` 为 `nil` —— 在 C3 里这层是一个没有任何效果的「空调整层」。**不是改个名字，是这层效果真的没了。**
- 而导入侧早就实现了 `curves()`（把 C3 `curves.controlPoints` 读成 `Adjustment::Curves`，有单测 `curve_points_become_a_curves_adjustment`），**唯独导出侧没写**。C3 的 `curves` 原生结构完全能装下 PhotoCraft 的曲线点。

**修复目标（DoD）**

1. 任何一次保存不再出现 "saved empty" / "unknown"；警告文案必须如实描述后果。
2. 能原生映射的调整一律写 C3 标准 kind/payload，C3 打开可编辑、重存后 PhotoCraft 再打开参数不丢（±1/255 舍入内）。
3. C3 schema 表达不了的属性走统一扩展信封 `pc`（见 §5），PhotoCraft↔SSSP 往返无损；C3 打开不报错、不崩、重存不破坏。
4. 既不能原生映射、也不打算进信封的，明确警告，不静默丢。

---

## 1. 现场复现（用户文件实测）

`E:\作品\2026\2026122101.sssp`（3840×2160 @ 300 DPI，`heads.kind = manual`，11 行 metadata：2 层 + 1 layout + 8 root，Background 一层 135 个 tile）的 metadata 实测：

```json
// layer pc-0
{"id":"pc-0","name":"Curves 1","type":"adjustment","visible":true,"locked":false,
 "isSolidBackground":false,"opacity":1.0,"blendMode":"normal","clipsToLayerBelow":false,
 "colorHex":"#FFFFFF","style":{},
 "adjustment":{"kind":"unknown","payload":{},"enabledKinds":[],"strengths":{},"processingOrder":[]}}

// layer pc-1
{"id":"pc-1","name":"Background","type":"raster","visible":true,"locked":false,
 "isSolidBackground":false,"opacity":1.0,"blendMode":"normal","clipsToLayerBelow":false,
 "colorHex":"#FFFFFF","style":{},"imageDataBase64":""}

// root
activeLayerID: ""      canvasDPI: 300.0     canvasWidth: 3840   canvasHeight: 2160
layerOrder: ["pc-0","pc-1"]                 tileSize: 256
```

可以同时看到：`style` 是空的 `{}`、`colorHex` 是写死的 `#FFFFFF`、`activeLayerID` 是空串、没有 `groups`。Background 的 135 个 tile 都在，说明像素本身写得没问题。

---

## 2. 代码定位（导出路径逐段）

`crates/io/src/sssp.rs`：

| 位置 | 行为 | 问题 |
|---|---|---|
| `export()` `:908-1068` | `for (index, layer) in doc.layers.iter().rev().enumerate()` | **只遍历顶层**，`LayerContent::Group(g).children` 完全不进入循环 |
| `:921-932` | 组装每层 JSON | `locked` 只取 `locks.all`；`isSolidBackground` 恒 `false`；`colorHex` 恒 `"#FFFFFF"`；`style` 恒 `{}` |
| `:934-950` | `Raster` 分支：f32→f16 + `split_layer` 写 tiles | 正常 |
| `:951-1016` | `Adjustment` 分支：先 `recorded_stack(layer)`，有则按当前 kind 局部刷新并原样写回 | 刷新分支有丢字段问题（见 §4 末尾） |
| `:1017-1047` | `new_stack_json()` 只有 4 个分支；`Unsupported` 的 PSD raw 解析失败时写 `"kind": psd_key`（如 `curv`，同样不是合法 C3 kind）；其余全部 `"kind":"unknown"` + 警告 | 17 种调整触发警告并写空壳 |
| `:1049-1052` | `other =>`：警告 "flattened away"，只把 `type` 改成 `"raster"` | Group/Fill/Text/Shape/Smart 全变空像素层；Group 子层连空层都没有 |
| `:683-718` | `blend_text()` | `PassThrough→"passThrough"`、`Shade/Reflect/Glow/Negation/Xor/PaintNetColorBurn/PaintNetColorDodge→"normal"`（`_ => "normal"`），全部无警告 |
| `:1056-1065` | 写 `layers / layerOrder / canvasDPI / tiles / preview` | 不写 `groups`、`activeLayerID` |

C3 侧解码（决定「写进去会怎样」）：

- `SSSPProjectStore.swift` `SSSPProjectFile.Layer.init(from:)`：`adjustment = try? c.decode(...)`（失败静默变 `nil`）；`style = try? c.decode(...) ?? .disabled`（`{}` 安全）；`imageDataBase64 ?? ""`；`blendMode` 用 `CanvasTextureBlendMode(rawValue:) ?? .normal`（未知值静默变 Normal）。
- `CanvasTextureBlendMode`（`C2PanelModels.swift:321-322`）共 32 个值，**没有 `passThrough`**；PhotoCraft 独有的 `Shade / Reflect / Glow / Negation / Xor / PaintNet*` 也没有。
- `ContentView.swift` 载入图层状态（约 `:19250-19320`）与组（约 `:19720-19760`）：`layerGroups` 从 `project.groups` 读，成员用 `memberLayerIDs`，嵌套用 `parentID`。
- `SSSPProjectStore.swift:724-760` `mergeSupportedProjectJSON`：C3 重存时以原 layer 字典为底、只覆盖 13 个已知键 → **未知的自定义 layer 键会保留**（前提是 layer id 不变；C3 打开后 id 保持 `pc-N`）。顶层 `groups` 在 `supportedTopLevel` 里，会被 C3 整体替换 → **group 上的自定义键保不住**。

---

## 3. 审计 A：图层级属性矩阵

PhotoCraft `Layer` 字段见 `crates/doc/src/lib.rs:638-692`（另有 `LayerContent` `:605-613`、`Locks` `:95-101`、`LabelColor` `:143-157`、`Effects` `:297-307`、`Group` `:318-327`）。

| PhotoCraft 字段 | C3 / SSSP 能否表达 | 当前导出 | 当前导入 | 计划 |
|---|---|---|---|---|
| `name` / `visible` / `opacity` | ✅ | ✅ | ✅ | 保持 |
| `blend`（`BlendMode`，`color/src/blend.rs:11-54`） | 32 值枚举；**无** PassThrough、Shade、Reflect、Glow、Negation、Xor、PaintNet×2 | 7 个无对应值静默写 `normal`；PassThrough 写 `passThrough`（C3 也当 normal） | C3 独有的 `overlaySp`、`preserveRange` 会被 `blend_mode()`（`sssp.rs:59`）归到 Normal/PassThrough，未告警 | P2：映射表显式化；无对应值写 `normal` **并警告**（或记入 `pc.blend`）；导入反向补警告 |
| `locks.all/pixels/transparency/position/artboard` | C3 只有单 bool `locked` | 只写 `locks.all`，子锁全丢 | `locked=true` → 只置 `locks.all` | P2：导出 `locked = all\|\|pixels\|\|transparency\|\|position\|\|artboard`；细分锁进 `pc.locks`；导入按 `isSolidBackground` 还原背景特征 |
| `isSolidBackground` | ✅ 有 | 恒 `false` | 不读 | P2：导出用 `layer.has_background_traits()`（`lib.rs:698-700`，语义同 `compose::advanced::is_background`）；导入 `true` → 还原 transparency+position 锁 |
| `clipped` | ✅ `clipsToLayerBelow` | ✅ 写 | ❌ `finish_layer` 不读 | P2：一行补读 |
| `fill_opacity` | ❌ 无字段 | 静默丢 | — | P4：`pc.fillOpacity`（C3 里整体外观会略偏浓，警告注明） |
| `mask`（像素蒙版） | ❌ 无字段 | 静默丢 | — | P4：`pc.mask`；P3 规则下栅格层可把蒙版烘进像素 |
| `vector_mask` | ❌ 无字段 | 静默丢 | — | P4：`pc.vectorMask`（serde JSON） |
| `effects`（`Effect` 10 种：DropShadow / InnerShadow / OuterGlow / InnerGlow / Stroke / ColorOverlay / GradientOverlay / PatternOverlay / Satin / BevelEmboss） | ⚠️ C3 `style` 只有 3 种：`stroke`（纯色、size、position outside/center/inside、blendMode、opacity）、`shadow`（color、opacity、angle、distance、hardness、size、blendMode）、`blur`（size、minimumSize、uniform/perspective） | `style: {}`（全部关闭） | 不读 `style` | P2：`Effect::Stroke`（`FxPaint::Color` 纯色）→ `stroke`；`Effect::DropShadow` → `shadow`；其余 8 种效果及渐变/图案描边 → `pc.effects` + 警告；导入反向生成 `Effect::Stroke` / `DropShadow`；C3 `blur` 无 PhotoCraft 对应 → 导入时记录到 `pc` 或告警 |
| `label`（12 值 `LabelColor`） | ⚠️ C3 `colorHex` 是自由 RGB | 恒 `"#FFFFFF"` | 不读 | P2：LabelColor ↔ 约定色表；导入取最近色或忽略（纯展示属性，低优先） |
| `content: Raster` | ✅ | ✅ tiles | ✅ | 保持 |
| `content: Adjustment` | 部分（见 §4） | 4 种原生 + 记录栈 | 7 种 kind 映射，其余 Unsupported | P0/P1/P4 |
| `content: Group` | ✅ C3 有 group 实体（id/name/memberLayerIDs/colorHex/opacity/visible/blendMode/parentID/insertionIndex） | ❌ 组变空 raster，**子层全部丢失**，`groups` 不写 | 只告警 "group nesting is not imported yet"，拍平 | P2：组导出为 `groups` + 嵌套 `parentID`；导入重建 Group 树 |
| `Group.expanded` / `artboard` / `frame_stroke` | ❌ 无字段 | 随组丢失 | — | `expanded` 纯 UI 状态不入文件；`artboard`/`frame_stroke` → `pc.group`（但 C3 重存会整体替换 groups，键保不住，需接受降级） |
| `content: Fill / Text / Shape / Smart` | ❌ C3 只有 raster / adjustment 两种层 | **空 raster 层**（0 像素） | — | P3：像素化（`compose::render.rs:308/343` `render_layer` / `render_layer_in` 已具备）+ `pc.content` 存可编辑数据 |
| `frame`（Frame 容器） | ❌ 无字段 | 静默丢 | — | P4：`pc.frame` + 警告 |
| `link_group` / `excluded_channels` / `blend_if` / `advanced` / `video` | ❌ 无字段 | 静默丢 | — | P4：`pc.*`（`video` 只存元数据，不存帧数据）；至少警告 |
| `psd_blocks` / `psd_id` | — | 丢 | — | **明确不保存**（PSD 溯源数据，跨格式无意义） |
| `fill_cache` | — | 丢 | — | 不保存（缓存）；P3 可用作 Fill 层像素来源 |
| `xmp` | ❌ C3 层无 xmp 字段 | 仅调整层被 `recorded_stack()` 借用来存 C3 栈；其他层丢 | — | P4：非调整层 `pc.xmp`；调整层沿用现有机制 |
| `id` | C3 用字符串 id | 重编 `pc-N` | 新 `LayerId` | 保持现状；`pc.originId` 可选记录 C3 原 id（低优先） |

---

## 4. 审计 B：调整类型（21 种 `Adjustment` 变体）映射矩阵

`crates/doc/src/adjust.rs:277-484` 共 21 个变体（含末尾 `Unsupported`）。C3 的 `DrawingAdjustmentKind`（`DrawingAdjustmentModels.swift:195-218`）共 23 种 kind：`levels, toneAdjust, colorAdjust, curves, psColorBalance, psHueSaturation, photoFilter, posterize, lut, gradientMap, replaceColor, details, halftone, illustration, pixel8bit, cmykScreenPrint, highlightSeparation, chromaticAberration, lineArt, glitch, grid, twirl, ripple`（无 `unknown`）。

| PhotoCraft 变体 | C3 kind | 参数对应 / 单位 | 现导出（本地新建） | 现导出（C3 导入后） | 现导入 | 计划 |
|---|---|---|---|---|---|---|
| `Curves` | `curves` | `payload.curves.controlPoints.{rgb,r,g,b}`，每点 `{x,y}` 0..255，可选 `incomingHandle/outgoingHandle:{dx,dy}`（PhotoCraft 只有点，省略）；结构里的 `rgb/r/g/b: Double` 四个标量不参与曲线计算（shader 只读由 controlPoints 生成的 `curvesLUT`，四个标量在 `C2AdjustmentShaders.metal` 里没有读取），写 0 | ❌ 警告空壳 | ✅ 刷新分支 `:1008` | ✅ | **P0** |
| `GradientMap` | `gradientMap` | stops：`{id, position, midpoint:0.5, opacity:1, color:"#RRGGBB"}`；`reverse`；**必须显式写** `intensity:100, tonalBias:0, preserveLuminosity:0, blendMode:"normal", mixMode:"standard"`（C3 默认是 65 / 55，不写外观不对） | ❌ 警告空壳 | ⚠️ `:987-1003` 只替换 `stops/reverse`，丢原 stop 的 `id/midpoint/opacity` | ✅ | **P1**，修 refresh 保留字段；`dither` 无对应 → 记 `pc` |
| `HueSaturation` | `psHueSaturation` | 单个 `range`（master/reds/…）+ hue/saturation/lightness/tolerance/colorize；PhotoCraft 是 master + **6 个分色范围同时生效**（`HueRange`，`adjust.rs:206-270`） | ❌ | ⚠️ `:1004-1007` 只写 4 个字段，**把 `range`/`tolerance` 丢了**（原文件若停在分色页会退回 master） | ✅ 仅 master | **P1**：master 原生写；6 个 ranges 任一非中性 → `pc.adjustment` + 警告；修 refresh 合并而非替换 |
| `Levels` | `levels` | 单通道 `{channel:"rgb"/"r"/"g"/"b", inputBlack, inputWhite, inputGamma, outputBlack, outputWhite}`，0..255；PhotoCraft 是 master + 3 分通道 + `space` + CMYK `black`（`LevelsChannel` 0..1） | ❌ | ❌（无 refresh 分支，但导入是记录的 C3 原样写回） | ✅ 仅 `channel:"rgb"` | **P1**：仅 RGB、分通道与 black 全默认时写 master×255；否则 `pc` + 警告 |
| `ColorBalance` | `psColorBalance` | `shadows/midtones/highlights` 三区（C3 `DrawingPsColorBalanceZone`）+ `preserveLuminosity` + `tone/tolerance`；PhotoCraft 数值 -100..100 同制 | ❌ | ❌ | ❌（导入未映射，变 Unsupported） | **P1**：双向原生映射 |
| `PhotoFilter` | `photoFilter` | `color:"#hex"`, `density`, `preserveLuminosity`；**单位**：PhotoCraft `density` 0..1（`color.rs:326` clamp 0..1），C3 默认 25（百分数 0..100）→ 导出 ×100、导入 ÷100 | ❌ | ❌ | ❌ | **P1**：双向（核对一次真实 C3 文件） |
| `Posterize` | `posterize` | `levels`（C3 Double，PhotoCraft u32） | ❌ | ❌ | ❌ | **P1**：双向 |
| `ColorLookup` | `lut` | `{fileName, dimension, values:[Float]}`，长度 `d³×3`，**红最快** `((b·d+g)·d+r)·3` —— 与 PhotoCraft 布局一致（`DrawingLUTModels.swift:184-196` vs `adjust.rs:348`）；`tetrahedral`/`dither`/`source` 无对应 | ❌ | ❌ | ❌ | **P1**：`lut=None`（ICC）→ 警告；否则双向；extras 进 `pc` + 警告 |
| `Vibrance` | `colorAdjust.global.{vibrance,saturation}` | C3 `DrawingToneZoneAdjustment` 有 vibrance/saturation/brightness；语义是否等同 PS Vibrance 未验证 | ❌ | ❌ | ❌ | **P1 可选项**：实测等价才映射，否则 `pc` + 警告 |
| `Invert` | 无（可用 `curves` 反向两点等价表达） | `controlPoints.rgb = [{0,255},{255,0}]` | ❌ | ❌ | ❌ | **P1 可选项**：用 curves 表达；或 `pc` + 警告 |
| `Halftone` | `halftone` | 已有双向；`HalftoneShape::{Diamond,Cross}` C3 无对应：导出 `halftone_json`（`:815`）和导入（`:227`）都 `_ => round` 静默变圆点 | ✅ | ✅ | ✅ | P1：Diamond/Cross 警告 + `pc` |
| `CmykScreenPrint` | `cmykScreenPrint` | ✅ 双向（`cmykMode:true` + 扁平字段） | ✅ | ✅ | ✅ | 保持 |
| `LineArt` | `lineArt` | ✅ 双向 | ✅ | ✅ | ✅ | 保持 |
| `ChromaticAberration` | `chromaticAberration` | ✅ 双向 | ✅ | ✅ | ✅ | 保持 |
| `BrightnessContrast` | ❌（`colorAdjust` 无 contrast） | — | ❌ | ❌ | ❌ | P4：`pc.adjustment` + 合法惰性占位栈 + 警告 |
| `Exposure` | ❌ | — | ❌ | ❌ | ❌ | 同上 |
| `BlackWhite` | ❌ | — | ❌ | ❌ | ❌ | 同上 |
| `ChannelMixer` | ❌ | — | ❌ | ❌ | ❌ | 同上 |
| `Threshold` | ❌（`posterize` 不等价） | — | ❌ | ❌ | ❌ | 同上 |
| `SelectiveColor` | ❌ | — | ❌ | ❌ | ❌ | 同上 |
| `Unsupported`（C3 专有 kind 导入的 raw） | 原样写回 | `serde_json::from_slice(raw)` 成功则原样写回 ✅ | — | ✅ | Unsupported（保留 raw） | 保持；但 `psd_key` 型 raw（PSD 二进制，非 JSON）解析失败后会写 `"kind":"curv"` 这种非法 kind（`:1028-1031`）→ 改为合法惰性栈 + `pc` + 警告 |

**修复级别归类**

- **Tier 1 原生无损**：Curves（RGB 非 pencil）、GradientMap、ColorBalance、PhotoFilter、Posterize、ColorLookup(lut)、Levels(仅 master)、HueSaturation(仅 master)、+ 已有 4 种。
- **Tier 2 原生子集 + 警告 + `pc`**：Levels 多通道、HueSaturation 分色范围、Curves 非 RGB / pencil / >8 点、GradientMap dither、Halftone Diamond/Cross、Vibrance（若语义不等价）。
- **Tier 3 纯扩展**：BrightnessContrast、Exposure、BlackWhite、ChannelMixer、Threshold、SelectiveColor（及上面各 Tier 2 的剩余参数）。

**记录栈刷新分支的现有缺陷（一并修）**

| 分支 | 位置 | 问题 |
|---|---|---|
| Halftone | `:958-960` | 无条件把 `recorded["kind"]` 改成 `"halftone"`，合并面板原本的标题 kind 会被改掉；应仅当原 kind 不在 `enabledKinds` 时才改 |
| psHueSaturation | `:1004-1007` | 整个对象被 4 字段替换，丢 `range`、`tolerance`；应 merge |
| GradientMap | `:987-1003` | 替换 `stops` 时丢每个 stop 的 `id/midpoint/opacity`；应按位置配对合并，新 stop 才生成 id |
| Curves | `refresh_curves` | 只处理 RGB 控制点；`space != Rgb` / `pencil` 时仍按控制点写回，语义错位（pencil 是 256 点折线图，C3 `DrawingCurveCore.normalized` 只取前 8 点） |

---

## 5. 设计方案

### 5.1 三层保真策略

1. **L1 原生映射**：C3 有等价 kind / 字段 → 写标准结构，C3 可看可改，零警告。
2. **L2 子集映射**：C3 只能表达一部分 → 写 C3 能吃的子集，让 C3 里**大致可见**；剩余参数写进 `pc` 扩展并警告，如
   `Hue/Saturation 1: 分色范围在 SSSP 中没有对应，仅保存在 PhotoCraft 扩展中（C3 中只生效主通道）`。
3. **L3 纯扩展**：C3 完全没有 → `pc` 存完整数据；C3 侧写一个**合法且惰性**的调整层（见 5.3），警告
   `… 在 C3 中不生效，仅保存在 PhotoCraft 扩展中`。

**兜底禁令**：任何分支都不允许再写 C3 枚举之外的 `kind`（`"unknown"`、`psd_key` 如 `"curv"`）。惰性占位栈必须 `kind` 是合法 C3 值且 `enabledKinds: []`（C3 解码成功、渲染不生效）。

### 5.2 `pc` 扩展信封（P4）

挂在 layer JSON 顶层的单个可选对象；只有存在 C3 装不下的数据时才写，普通像素层零开销：

```json
"pc": {
  "version": 1,
  "originId": "…",                       // 可选：导入自 C3 时的原 id
  "adjustment": { /* Adjustment 的 serde JSON（仅 Tier 2/3 或不完整时） */ },
  "adjustmentFingerprint": "sha256:…",   // 导出时实际写入 C3 adjustment 的规范化哈希
  "mask": { "enabled": true, "density": 1.0, "feather": 0, "linked": true, "png": "…" },
  "vectorMask": { … },
  "fillOpacity": 0.6,
  "locks": { "pixels": false, "transparency": true, "position": true, "artboard": false },
  "effects": { … },                      // 完整 Effects JSON（含不可映射的其余 8 种效果）
  "label": "red",                        // 原始枚举，防 colorHex 映射有损
  "frame": { … },
  "linkGroup": 7,
  "excludedChannels": 1,
  "blendIf": { … },
  "advanced": { … },
  "group": { "expanded": true, "artboard": { … }, "frameStroke": { … } },
  "content": { "kind": "text|shape|smart|fill", … },
  "xmp": "…"
}
```

规则：

- **大二进制**（蒙版灰度面、Fill/Text/Shape/Smart 的原始字节或缓存像素）：小则 base64 内联（如 PNG），超过阈值（建议 256 KB）用 `photocraft_sssp::extract` 放 `resources` 表。C3 读文件时 `SSSPDocumentContainer.swift:729-740` 的 `restore()` 会**递归**把任何 `{"$ssspResource": id}` 换成 base64 字符串（未知键也会被展开），C3 重存后该键会变成内联 base64 字符串而不是占位符 → PhotoCraft 的 `pc` 读取端两种形态都要认。
- **读回优先级（防旧数据覆盖 C3 修改）**：
  - `pc.adjustment` 仅当 `adjustmentFingerprint` 等于当前 C3 `adjustment` 的哈希时采用（说明 C3 没动过调整）；不等 → 以 C3 栈为准重建，丢弃 `pc.adjustment` 并给一条提示。
  - `pc.effects` 与 C3 `style`：`style` 有任何启用项 → 以 `style` 生成对应 Effect，再用 `pc.effects` 补齐不可映射项；`style` 全空且 `pc.effects` 在 → 用 `pc.effects`。
  - `pc.fillOpacity`、`pc.mask`、`pc.vectorMask`、`pc.frame`、`pc.locks`、`pc.blendIf`、`pc.advanced`、`pc.excludedChannels`、`pc.linkGroup`、`pc.content`、`pc.xmp`：C3 没有对应字段，永远采用。
  - `pc.group`：C3 重存会整体替换 `groups`（`mergeSupportedProjectJSON:728`），组上的扩展键保不住 → 读不到时静默降级（`expanded` 默认、artboard/frame_stroke 丢）。
- **兼容性实测（P4 第一件事）**：写一个带 `pc` 键的 .sssp → C3 打开 → 不做修改直接保存 → 检查 `pc` 是否还在（layer id 必须仍是 `pc-N`）。这是整条方案的前提，先验证再铺开。

### 5.3 L3 惰性占位栈

```json
"adjustment": { "kind": "<最近的合法 kind>", "payload": {}, "enabledKinds": [], "strengths": {}, "processingOrder": [] }
```

- C3 解码成功；`enabledKinds` 为空 → 无效果，面板里看到的是该 kind 的默认参数（title 文案可能让用户疑惑，所以警告里必须写清「C3 中不生效」）。
- 占位 kind 取语义最近者（BrightnessContrast / Exposure / Vibrance → `colorAdjust`；BlackWhite / ChannelMixer → `curves` 或 `lut`；Threshold → `posterize`），实现时固定成一张表并由测试锁死。
- PhotoCraft 重新导入时因 `pc.adjustment` 在，直接还原原变体，不读占位 kind。

### 5.4 警告规则

- 一条警告 = 一个具体损失，格式 `"<层名>: <中文说明>"`。
- 禁止「flattened away」这类与实际后果不符的说法；像素化就说像素化，扩展保存就说仅 PhotoCraft 可还原。
- 既有英文文案可保留英文（应用语言处理交给上层）但必须换掉 `cannot be expressed in SSSP yet and is saved empty` —— 改为 `"<层名>: <kind> 在 C3 中没有对应效果，参数仅保存在 PhotoCraft 扩展中（C3 打开时不生效）"` 等。

---

## 6. 分阶段修复计划

### P0 —— Curves 导出（消除本次警告，半天）

**改动** `crates/io/src/sssp.rs`：

1. 新增 `curves_json(&Adjustment) -> Option<Value>`：

```json
{
  "kind": "curves",
  "payload": { "curves": {
      "rgb": 0, "r": 0, "g": 0, "b": 0,
      "controlPoints": {
        "rgb": [{"x":0,"y":0},{"x":128,"y":150},{"x":255,"y":255}],
        "r": [{"x":0,"y":0},{"x":255,"y":255}], "g": [ … ], "b": [ … ]
      } } },
  "enabledKinds": ["curves"], "strengths": {}, "processingOrder": ["curves"]
}
```

   - 映射：`x = round(input*255).clamp(0,255)`，`y = round(output*255).clamp(0,255)`；空曲线 = 恒等 `[{0,0},{255,255}]`。
   - 预处理：按 x 排序、去重（同 x 取后者）、保证 2..8 个点。C3 `DrawingCurveCore.normalized` 只取前 8 点、两端强制钳制，超 8 点必须降采样（均匀取 8 个）并进 `pc` 保留原点集 + 警告；PhotoCraft 控制点数上限实现前先确认。
   - 仅当 `space == Rgb && !pencil && black.is_empty_or_identity`；否则走 Tier 2（P4 落地前先给专门警告文案，不再写 `unknown`）。
2. `new_stack_json()`（`:722-727`）追加 `.or_else(|| curves_json(adjustment))`。
3. 顺手修 `recorded` 路径：`refresh_curves` 之后不再丢 `payload.mode` 等原字段（现状没问题，补测试锁住）。
4. 新增单测：
   - `curves_layer_from_photocraft_writes_a_c3_curves_stack`：构造 `Adjustment::Curves` 文档 → `export` → 解析 metadata 断言 `kind=="curves"`、`enabledKinds==["curves"]`、坐标值与 `per_channel`；`warnings.is_empty()`。
   - `curves_round_trips_through_import_export`：export → import → 与原始 `master/per_channel` 比较（±1/255）。
   - 用真实 `2026122101.sssp` 重存验证：不再出现 `unknown`，`Curves 1` 在 C3 打开曲线生效。

**验收**：保存告警为 0；C3 打开该文件能看到曲线面板并生效；C3 保存后 PhotoCraft 再打开曲线一致。

### P1 —— 其余调整类型（约 2–3 天）

顺序按用户使用频率与置信度：

1. **GradientMap**：`gradient_map_json()`（显式写 5 个默认值，见 §4）；修 refresh 合并保留 stop 的 `id/midpoint/opacity`；`dither` 进 `pc` + 警告。
2. **HueSaturation**：`hue_saturation_json()`（master + colorize，`range:"master"`）；ranges 非中性 → `pc` + 警告；修 refresh 用 merge 保留 `range/tolerance`。
3. **Levels**：`levels_json()`（仅 RGB 且分通道/black 全默认时才写 master，`in_black*255` 等）。
4. **ColorBalance / PhotoFilter / Posterize / ColorLookup**：同时补 **导出** 与 **导入** 映射（`crates/io/src/sssp.rs` 的 `adjustment_layer()`），每对加 round-trip 单测；PhotoFilter 密度单位换算单测；LUT 用一个小 `size=2` 表断言行序一致。
5. **可选**：Vibrance（先做一次 C3 实测比对，等价才映射）、Invert（用 curves 两点表达）。
6. **Unsupported PSD raw**：解析失败不再写 `"kind": psd_key`，改合法惰性栈 + `pc` + 警告。
7. 所有 Tier 2/3 调整的兜底：统一走 `write_extension_adjustment()`（P4 实现前可先写最小 `pc.adjustment`），**删除 `kind:"unknown"` 分支**。
8. 更新 `docs/custom/SSSP.md` 的支持 kind 清单。

**验收**：新建任意一种 Adjustment 层保存，警告数 = 0 或只有「仅 PhotoCraft 扩展」的如实提示；不再有任何 `kind` 不在 C3 枚举里的文件。单测覆盖：每种变体 export → 读 metadata 断言 kind/关键字段；Tier 1 再加 export → import 参数相等。

### P2 —— 图层字段补齐（约 1–2 天）

导出（`export()` `:918-932`）：

- `locked = locks.all || locks.pixels || locks.transparency || locks.position || locks.artboard`；子锁进 `pc.locks`。
- `isSolidBackground = layer.has_background_traits()`。
- `colorHex`：按 `LabelColor` 映射表写（None → `"#FFFFFF"` 或 C3 默认色，实现时对一次 C3 `DrawingColor` 色板）。
- `blend_text`：去掉 `_ => "normal"` 的静默降级——PhotoCraft 独有 7 模式返回 `("normal", Some(warning))`；PassThrough 顶层层同样警告并写 `"normal"`。
- `style`：`effects.enabled` 为真时把 `Effect::Stroke`（纯色 FxPaint::Color）→ `stroke`、`Effect::DropShadow` → `shadow`；字段映射：`common.enabled && effects.enabled` → `enabled`；`common.opacity` → `opacity`（0..1）；`common.blend` → `blendMode` 文本（无对应值 → normal + 警告）；Stroke 的 `size/position` 直映；Shadow 的 `color/angle/distance/size` 直映，`spread` 与 C3 `hardness` 的对应需按两边渲染语义核对（不确定就留 0 + 警告）。不可映射的 effect 全部进 `pc.effects`，整层一条警告。
- `groups`：遍历顶层 `doc.layers` 时遇到 `Group`：
  - 递归收集所有后代层，layer id 与顶层共用同一套 `pc-N` 编号；
  - 写 `project.metadata["groups"] = [{id:"pcg-N", name, memberLayerIDs:[直接子 layer id], colorHex, opacity, visible, blendMode, parentID, insertionIndex}]`（`photocraft_sssp` 已支持 `scope=group` 行与 `layout/groups`）；
  - 组自身的 `visible/opacity/blend` 写 group 实体；PhotoCraft 组级 `PassThrough` 映射 `"normal"`；组 `clipped`/`locks`/`mask`/`effects` 进 `pc.group`（若需要）。
  - 注意 C3 `memberLayerIDs` 只列直接成员、嵌套靠子组的 `parentID` + 子组自己的 `memberLayerIDs`（`ContentView.swift` 载入逻辑），实现前用 C3 导出样张核对一次。
- `activeLayerID`：`Document` 没有活动层字段；可写 `layers` 第一层 id 或省略（C3 有 fallback），不作为必做项。

导入：

- `finish_layer` 补读 `clipsToLayerBelow` → `layer.clipped`；`colorHex` → `label`（反查色表，查不到保持 None）。
- `isSolidBackground == true` 或（底层 + `locked` 且无上层引用）→ 还原 `locks.transparency = true; locks.position = true`（与 `has_background_traits()` 对齐）。
- `style` 非全 disabled → 生成 `Effect::Stroke` / `Effect::DropShadow`；`blur.enabled` → 目前无对应，记 `pc` 或告警。
- `groups`：按 `parentID/insertionIndex` 重建嵌套 `LayerContent::Group`，按 `layerOrder` 排序；保留 `name/visible/opacity/blend/colorHex`；`colorHex` 映射到 `LabelColor`。

测试：blend 全枚举 round-trip（32 值，含 passThrough 特例）；LabelColor↔hex；style 映射（stroke/shadow 各自字段）；嵌套 group round-trip；`clipsToLayerBelow` round-trip；`isSolidBackground` round-trip。

### P3 —— 组内容与内容层不再丢（约 2 天）

- **Group**：随 P2 的 groups 导出，子层各自按类型处理（像素/调整/嵌套组）。删除 "flattened away" 文案。
- **Fill / Text / Shape / Smart**：
  - 像素化来源：`Fill` 优先 `layer.fill_cache`（`fill_cache.fill == *fill` 时）；`Text/Shape/Smart` 优先 `layer.surface()` 缓存；没有缓存则 `photocraft_compose::render_layer_in(doc, layer, rect)`（`compose/src/render.rs:343`，PSD 的 Flatten All Layer Effects 用的同一条路，会带入 doc 的 patterns / Global Light / 色彩模式）。
  - 规则（避免与 C3 style 双重应用）：**像素化结果 = 内容 + PhotoCraft 的蒙版/效果**；`opacity/blend/clip/locked` 仍由 C3 图层字段应用；因此这类层不再写 C3 `style`（置 `{}`），并在警告里说明。
  - 写出 `type:"raster"` + `split_layer` tiles（复用 Raster 分支代码，抽成 `write_raster_tiles(...)`）+ `imageDataBase64:""`。
  - `pc.content` 存完整可编辑数据（Fill/Text/Shape 的 serde JSON；Smart 内嵌原始字节 > 阈值走 `$ssspResource`）。
  - 警告改为：`"X: Type 层在 SSSP 中以像素保存（C3 可显示，不能再编辑文字）；可编辑数据保存在 PhotoCraft 扩展中"`。
- 性能：`render_layer_in` 全画布 3840×2160×f32×4 ≈ 132 MB/层，逐层渲染、写完 tiles 立即释放；只对确实非像素的层执行。

### P4 —— `pc` 扩展信封与警告收口（约 2–3 天）

1. 先在 C3 实测「未知 layer 键在打开→保存后是否保留」（§5.2 兼容性实测）。若不保留：把扩展改为只保证 PhotoCraft 读（接受 C3 重存丢失并写进文档），或改用 `sourceProperties.rawBlocks`（也要实测）。
2. 实现 `pc` 写入/读取模块（建议独立文件 `crates/io/src/sssp/pc.rs` 或在 `sssp.rs` 内分节），schema `version: 1`；大二进制走 `photocraft_sssp::extract`。
3. 落地范围：Tier 2/3 调整（`pc.adjustment` + `adjustmentFingerprint` + 惰性占位栈）；`fillOpacity`、`mask`、`vectorMask`、`effects`（不可映射项）、`locks` 细分、`label`、`frame`、`linkGroup`、`excludedChannels`、`blendIf`、`advanced`、`group`、`content`、非调整层 `xmp`。
4. 警告文案收口 + 单测表驱动：一个「全属性大杂烩」文档导出，断言警告集合与预期完全一致、没有任何 `saved empty` / `unknown`。
5. 更新 `docs/custom/SSSP.md`：新增「扩展信封 `pc`」一节，列 schema 与读取优先级。

### P5 ——（可选，后续）C3 专有调整的导入补齐

`levels / colorAdjust / psColorBalance / photoFilter / posterize / lut / gradientMap` 等在 P1 已顺带补导入；其余 `toneAdjust / pixel8bit / illustration / details / glitch / grid / twirl / ripple / highlightSeparation / replaceColor` 维持 `Unsupported` raw 往返（现状已无损，不强制实现）。

---

## 7. 测试与验收

- 命令：`cargo test -p photocraft-io --lib sssp`（sssp 相关单测都在 `crates/io/src/sssp.rs` 尾部）；`cargo test -p photocraft-sssp`。
- 单测清单：
  - P0：Curves 导出 / round-trip / 超 8 点降采样 / 非 RGB 或 pencil 的警告。
  - P1：每种 Adjustment 变体的「本地新建 → 导出」kind 断言；Tier 1 的往返参数断言；无 `"unknown"` 的全变体遍历测试（防回归）。
  - P2：blend 全枚举、label、style、locked/isSolidBackground、clip、嵌套 groups round-trip。
  - P3：Text/Shape/Fill/Smart 层导出后 tiles 非空且**被 C3 规则可解码**、警告文案准确、组内子层存在。
  - P4：`pc` 字段往返；C3 改过 adjustment 后旧 `pc.adjustment` 不覆盖（指纹失效）；警告集合精确断言。
- 真机验收（手工）：
  1. 用 `E:\作品\2026\2026122101.sssp` 同文档重新保存 → 0 警告，metadata 里 `kind=="curves"`。
  2. 该文件用 C3（`E:\000 app\sssp_c3`）打开：Curves 1 曲线可见且生效；C3 再保存 → PhotoCraft 打开参数仍一致。
  3. 构造含 Group（嵌套）、Text、Shape、Fill、带蒙版/描边/投影/填充不透明度的文档分别保存，逐条核对警告文案与文件内容。

---

## 8. 风险与注意事项

- **C3 默认值陷阱**：`DrawingGradientMapAdjustment` 默认 `intensity 65 / preserveLuminosity 55`、`DrawingPhotoFilterAdjustment.density 25`、`DrawingPsColorBalanceAdjustment.preserveLuminosity true`、`DrawingPsHueSaturationAdjustment.range "master"`、`DrawingLayerShadowStyle` 默认 `blendMode multiply`——导出时对应字段必须显式写出，不能依赖 `decodeDefault`。
- **C3 解码是宽容的**（`decodeDefault`/`try?`/`?? .normal`）：写错了不报错、只静默变形——每个映射都要有断言 payload 的测试，不能只断言「导出成功」。
- **Curves 8 点上限**（`DrawingCurveCore.normalized` prefix(8)）；`refresh_curves` 与新的导出都必须遵守。
- **C3 `mergeSupportedProjectJSON` 只保留 layer 级未知键**；顶层 `groups` 会被整体替换；layer id 一变（如在 C3 里删了重建）扩展即失效。这是 `pc` 方案的边界，文档要写清。
- **不要把 PSD 溯源数据塞进 `pc`**（`psd_blocks`/`psd_id`/`fill_cache`/`Effects::psd_raw`）：无意义且大幅膨胀文件。
- **`pc` 体积**：全画布蒙版 + Smart 原始字节可能很大，务必走 `$ssspResource`；注意上面说的 C3 重存会把占位符展开成内联 base64（只影响文件体积，不影响语义）。
- 基线工作区有未提交的 vector 工具改动，实施时不要混进 SSSP 相关提交；`core.autocrlf=false` 保持不变。

---

## 9. 明确不做 / 不保存

- PSD 溯源字段：`psd_blocks`、`psd_id`、`fill_cache` 缓存、`Effects::psd_raw`、`Effects::reference`（除非 P4 顺手）。
- 纯 UI 状态：`Group.expanded`（C3 不存，也无必要）。
- C3 的 `canvasTexture`（画布光效）、`marginTraces`、`layerStylePanelMemory`、`recording*` 等文档级字段：`docs/custom/SSSP.md` 已约定忽略，不属于图层属性。
- C3 `colorAdjust` / `details` 等专有视觉 kind 的 PhotoCraft 渲染实现（只做往返，不做渲染）。

---

## 10. 工作量与建议顺序

| 阶段 | 内容 | 预估 | 依赖 |
|---|---|---|---|
| P0 | Curves 导出 + 回归测试 | 0.5 天 | 无 |
| P1 | GradientMap / HueSaturation / Levels / ColorBalance / PhotoFilter / Posterize / LUT 双向 + 去 `unknown` | 2–3 天 | P0 的模板 |
| P2 | locked/背景/clip/colorHex/blend/style/groups 字段补齐 | 1–2 天 | — |
| P3 | Fill/Text/Shape/Smart 像素化 + `pc.content` | 2 天 | P2 的 groups |
| P4 | `pc` 信封、指纹、惰性占位栈、警告收口 | 2–3 天 | 先做 C3 兼容性实测 |

合计约 8–10 个工作日。若只想先止血：**只做 P0** 就能消除当前警告并让 Curves 层在 C3 里真正可用；但建议 P1 一并做掉，否则下一个本地新建的 Hue/Saturation、色阶、色彩平衡、渐变映射层会立刻触发同类警告。

---

## 11. 实施状态（2026-12-22，`engine-0235` 工作区）

已完成 P0–P4，`cargo test -p photocraft-io --lib sssp -j 6`：**30 passed / 0 failed / 1 ignored**。

| 阶段 | 状态 | 落地要点 |
|---|---|---|
| P0 Curves | ✅ | RGB 非 pencil 原生写 `curves`（0..255 点、排序去重、1 点补齐、>8 点均匀采样 8 点并警告并存完整参数）；非 RGB/pencil 惰性占位栈 + 专用警告 + `pc.adjustment`；无 `kind:"unknown"` |
| P1 其余调整 | ✅ | 双向补 Levels / ColorBalance / PhotoFilter / Posterize / ColorLookup；导出补 GradientMap / HueSaturation / Levels（显式默认值、stop 字段刷新保留）；Tier 2/3 参数入 `pc.adjustment`；PSD raw 解析失败改惰性占位；删除旧 `pc_envelope` |
| P2 图层字段 | ✅ | `locked`/子锁、`isSolidBackground`、`clipsToLayerBelow`、`LabelColor ↔ colorHex`、`style`（Stroke/DropShadow）、嵌套组 `groups/parentID/insertionIndex`、混合模式降级告警、`activeLayerID`；导入不读事项补齐 |
| P3 内容层 | ✅（有降级） | Fill/Text/Shape/Smart 导出为 raster tiles（内容+蒙版+效果渲染，层 `opacity/blend/clip` 保留，`style:{}`），组递归导出；Fill/Shape 可从 `pc.content` 还原可编辑层；Text/Smart 仅存摘要、导入为栅格并如实警告（未存完整可编辑 runs/PSD 源字节） |
| P4 `pc` 信封 | ✅（有降级） | `pc.version=1`；字段 `locks/label/mask/vectorMask/fillOpacity/frame/blendIf/advanced/effects/excludedChannels/linkGroup/xmp/content/group/adjustment/adjustmentFingerprint`；>256 KB base64 经 `extract` 进 resources、导入先 `inline_resources()`；`pc.adjustment` 仅指纹一致时采用；组 `pc.group` 在 C3 重存后可能丢失（已知降级） |

与上文设计的实现差异：

- 指纹算法实际使用 `blake3:`（`crates/io` 已有 `blake3` 依赖，未新增 sha2），对规范化 JSON 计算；测试 `pc_adjustment_is_used_only_while_the_c3_stack_matches_its_fingerprint` 覆盖指纹失效回退。
- `pc.mask` 以画布宽高 + `channels` + base64 little-endian f32 灰度数组保存（而不是 PNG 编码）；超过 256 KB 的 base64 走资源表。
- Text/Smart 的 `pc.content` 目前是调试/摘要字段（Text: text/fontFamily/sizePt/color/transform；Smart: filtersEnabled/filterCount），不是完整可编辑数据；如后续要求完整可编辑，需要补 TextLayer/SmartObject 的序列化与 `$ssspResource` 原始字节。
- `pc.group` 目前保存组 `locks/clipped/effects` 与蒙版标记，C3 重存替换顶层 `groups` 后扩展丢失属已接受边界。
- 颜色属性边缘泛白修复另见 `docs/custom/BRUSH-C3-AUDIT.md` 第 11 节与工作区 `颜色属性叠加边缘混白分析与修复计划.md`；paint 测试 215 全绿。