# C3「细节」调整层移植计划

- 日期：2026-12-24
- 目标仓库：`source/sss.photocraft`（分支 `engine-0235` @ `45c6fe95f3`；工作区另有本地化等未提交改动，与本计划无关，实施时不要混在一起提交）
- 参考实现：`E:\000 app\sssp_c3\Sources`
  - `Adjustment/DrawingAdjustmentValueModels.swift`（`DrawingDetailsAdjustment`，第 119–144 行）
  - `Adjustment/DrawingAdjustmentPayloadSupport.swift`（payload 键、`defaultPayload(for: .details)`，第 196–199 行）
  - `Adjustment/AdjustmentLayerPanels.swift`（五个滑杆，第 304–309 行）
  - `AdjustmentGPU/C2AdjustmentGPU.swift`（细节的模糊场与半径，第 594–631 行）
  - `Shaders/C2AdjustmentShaders.metal`（`webApplyDetails`、`webSampleBlurredRGB`、`webSample`，第 107–113、905–951、1088–1140 行）
- 状态：**仅计划，未改任何代码**

---

## 0. 结论速览

把 C3 的调整层「细节」（kind: `details`）完整移植到 PhotoCraft：

1. 新增原生调整层类型 `Adjustment::Details { sharpness, clarity, dehaze, structure, center }`；
2. 在 CPU（`photocraft-compose`）与 GPU（`photocraft-gpu`）上按 C3 的 `webApplyDetails` 逐公式实现，两条路径结果一致、瓦片无关；
3. SSSP 原生读写：导入 C3 的 `details` 栈，导出写回 C3 可解码、可编辑的 `details` 栈；C3 合并面板里其它 kind 与顺序原样保留。**不依赖 `pc` 扩展信封**，参数与 C3 一一对应；
4. 提供 `Layer → New Adjustment Layer → 细节…` 与 `Image → Adjustments → 细节…`（破坏性）入口、属性面板五个滑杆（`-100..100`，步进 1）；
5. PSD 没有这种调整层：和 色散 / 线条强化 / CMYK 一样只作为只在 SSSP 保存的层（图层行显示 `SSSP` 标记，PSD 导出时该层无调整块、只保留像素与现有告警路径）。

不做的部分：不移植 C3 同用模糊场的 `illustration`（插画）等其它 kind；不新增任何 C3 之外的参数；不改动现有 `chromaticAberration` / `lineArt` 实现。

---

## 1. C3 参考规格（必须逐项对齐）

### 1.1 数据模型与默认值

C3 `DrawingDetailsAdjustment`：

| 字段 | 类型 | 范围 | 步进 | 新层默认（`defaultPayload`） | 解码缺省 |
|---|---|---|---|---|---|
| `sharpness`（锐化） | Double | -100..100 | 1 | 0 | 0 |
| `clarity`（清晰度） | Double | -100..100 | 1 | **15** | 0 |
| `dehaze`（去雾） | Double | -100..100 | 1 | 0 | 0 |
| `structure`（结构） | Double | -100..100 | 1 | **10** | 0 |
| `center`（中心） | Double | -100..100 | 1 | 0 | 0 |

- C3 标题：`细节` / `ディテール` / `Details`。
- `enabledKinds` / `processingOrder` 的 kind 字符串都是 `"details"`；`payload.mode = "details"`。
- **两套默认值不要混**：
  - 新建层（C3 `defaultPayload(for: .details)`）：`clarity = 15, structure = 10`，其余 0；
  - 解码 C3 已有 payload 时缺字段取 0（`decodeDefault`）；只有整个 `payload` 键缺失时 C3 才回落到 `defaultPayload(for:)`。
- C3 数值是 `Double`，本项目存 `f32`（滑杆步进 1，-100..100 内整数精确表示，写回 C3 无舍入损失）。

### 1.2 SSSP 中的形态

```json
{
  "kind": "details",
  "payload": {
    "mode": "details",
    "details": {
      "sharpness": -20,
      "clarity": 15,
      "dehaze": 8,
      "structure": 10,
      "center": 30
    }
  },
  "enabledKinds": ["details"],
  "strengths": {},
  "processingOrder": ["details"]
}
```

（`crates/io/src/sssp.rs` 的 `C3_ADJUSTMENT_KINDS` 第 435 行已经包含 `"details"`，不需要新增合法 kind。）

### 1.3 算法（`webApplyDetails`，CPU 与 GPU 都按此实现）

归一化：五个值各自 `clamp(-100, 100) / 100`，记为 `sharpness / clarity / dehaze / structure / centerAmount`（均在 `-1..1`）。

**半径（由文档画布短边决定，与滑杆无关）：**

```
W = 画布宽, H = 画布高（文档画布，不是瓦片/视口）
clarityRadius   = max(1, round(min(W, H) / 512))
structureRadius = max(clarityRadius + 2, round(min(W, H) / 160))
microRadius     = 1
```

- `round` 取四舍五入（.5 远离零，Rust `f32::round` / Swift `.rounded()` / Metal `round()` 一致）。
- 某个模糊是否需要算：
  - `needsMicro = |sharpness| > 1e-6`
  - `needsClarity = |clarity| > 1e-6 || |dehaze| > 1e-6 || |centerAmount| > 1e-6`
  - `needsStructure = |structure| > 1e-6 || |dehaze| > 1e-6`
- 特例：`clarityRadius == 1 && needsMicro` 时，`clarityBlur` 直接复用 `microBlur`（不再算第二遍 17 点）。

**17 点模糊 `blur(center, radius)`：**

- `nearRadius = max(1, radius)`，`farRadius = max(1, round(radius * 1.5))`；
- 中心 0.2；
- 四正向 near × 0.1，四对角 near × 0.065；
- 四正向 far × 0.055，四对角 far × 0.03；
- **全部是整数坐标的最近邻读取（不是双线性）**，坐标夹紧到文档画布边界（边缘复制）；
- **权重之和是 1.20，不是 1.0——照抄，不要归一化**（这是 C3 的实际输出）。

**采样语义：**

- 透明像素（alpha ≤ 1e-6）作为纯黑 `(0,0,0)` 参与模糊；半透明像素用其非预乘 RGB（C3 是预乘纹理除以 alpha 还原，PhotoCraft 的 Buffer 本身就是直通 RGB，直接取 RGB 等价）；
- 输出像素 alpha 不变；alpha ≤ 0 的像素整像素跳过（保持原样）。

**每像素合成（设 `base` 为当前像素 RGB，`L(c) = dot(c, [0.2126, 0.7152, 0.0722])`）：**

```
baseLuma = L(base)
clarityDetail   = baseLuma - L(clarityBlur)        // 未启用清晰度相关时为 0
structureDetail = baseLuma - L(structureBlur)      // 未启用结构/去雾时为 0

sharpColorDetail = base - microBlur
sharpLumaDelta   = L(sharpColorDetail)
sharpColorDetail = sharpColorDetail - sharpLumaDelta
// 即锐化只作用在色度差上，亮度差被扣掉

center         = (W * 0.5, H * 0.5)
absolutePos    = 画布坐标像素中心：(x - canvas.x0 + 0.5, y - canvas.y0 + 0.5)
centerDist     = length(absolutePos - center) / max(1, length(center))
centerMask     = 1 - smoothstep(0.18, 1.0, centerDist)
centerStrength = centerAmount * (2 * centerMask - 1) * 0.9
centerDetail   = clarityDetail * centerStrength

dehazeLift = dehaze * (0.6 - baseLuma) * 0.22
lumaDelta  = clarityDetail * (clarity * 0.7 + dehaze * 0.18)
           + structureDetail * (structure * 0.95 + dehaze * 0.24)
targetLuma = clamp(baseLuma + lumaDelta + centerDetail + dehazeLift, 0, 1)
lumaRatio  = targetLuma / max(1e-4, baseLuma + 1e-4)
colorContrast = 1 + dehaze * 0.08 + clarity * 0.04

adjusted = base + sharpColorDetail * (sharpness * 0.55)
adjusted = ((adjusted - baseLuma) * colorContrast + baseLuma) * lumaRatio
out      = clamp(adjusted, 0, 1)，alpha 保持
```

- 注意 `center` 依赖 `clarityDetail`，所以只开 `center` 也必须算清晰度模糊（见 `needsClarity`）。
- `dehaze` 同时依赖清晰度与结构两个模糊。
- 所有算术用 `f32`（与 GPU 一致；CPU 不要用 `f64` 造成不必要偏差）。

### 1.4 边界语义（踩坑点）

C3 的 `webSample` 把坐标夹到纹理边界。C3 的模糊场按 ROI 生成，ROI 边界会夹到 ROI 边缘；对整幅画布输出（或一个足够大的 ROI）语义就是**夹到文档画布边界**。PhotoCraft 必须按文档画布夹紧，不能按 256 px 瓦片或 band 夹紧，否则会出现瓦片接缝、缩放/平移时结果变化。

---

## 2. PhotoCraft 接入点（按文件）

| 文件 | 改动 |
|---|---|
| `crates/doc/src/adjust.rs` | 新增 `Adjustment::Details { sharpness, clarity, dehaze, structure, center }`（字段全 `f32`，注释注明 C3 `details`）；`label()` 返回 `"细节"`。Serde 派生自动兼容旧文档（新 variant 只增不改） |
| `crates/engine/src/adjust_params.rs` | `from_params("details", …)`：基于 `base` 或默认值读取五键，逐项 `clamp(-100, 100)`；`to_params` 写回五键；默认值 = 新层默认（0, 15, 0, 10, 0）。`{}` 得到新层默认，与 C3 新层一致 |
| `crates/engine/src/cmd/adjust_params.rs` | `adjustment_kind`：`Adjustment::Details { .. } => "details"` |
| `crates/engine/src/cmd.rs` | `ADJ` 表新增一行：`("details", "细节…", r#"{"sharpness":-100..100=0,"clarity":-100..100=15,"dehaze":-100..100=0,"structure":-100..100=10,"center":-100..100=0} (C3's 细节: …)"#)`；自动生成 `layer.newAdjustmentLayer.details` 与 `image.adjustments.details` 两条命令 |
| `crates/compose/src/adjust.rs` | `mod details;` 导出 `DetailsParams`、`details_params()`；`apply_in` / `apply_with` 增加 `Adjustment::Details` 分支（单缓冲区入口，canvas = `buf.rect`） |
| `crates/compose/src/adjust/details.rs`（新） | C3 公式的 CPU 实现：`Params`、`defaults()`、`identity()`、`radii(canvas)`、17 点模糊、最终合成。同时提供“只做逐像素合成”的 `apply_from_blurs(...)`，供共享场路径调用 |
| `crates/compose/src/ctx.rs` | `Ctx` 新增 details 共享场（见 §3.2）；`apply_adjustment` 增加 `Details` 分支，用共享场按像素合成，避免瓦片夹紧 |
| `crates/compose/src/render.rs` | `render_tiled_with` 在 `set_line_field` 之后调用 `cx.set_details_fields(doc, rect)`，在瓦片并行前把细节模糊场算好 |
| `crates/gpu/src/plan/lower.rs` | `adjustment_program` 增加 `Details` → `(31, p, None)`：`p0 = [sharpness, clarity, dehaze, structure]`，`p1 = [center, …]` |
| `crates/gpu/src/plan/planner.rs` | `adjust()` 的 `AdjustNear` 匹配加入 `Adjustment::Details { .. }`（复用已有 `p3 = 画布矩形` 的夹紧语义） |
| `crates/gpu/src/compose.wgsl` | `fs_adjust_near` 新增 `case 31`：与 CPU 同一公式；`tex_a` 读取经画布矩形夹紧；透明像素按 `(0,0,0)` 采样；注意 `abs_coord` 要用 `chunk.origin + p - canvas 原点 + 0.5` |
| `crates/ui-egui/src/dialogs/adjust_editors/details.rs`（新） | 五个滑杆：`sharpness`（锐化）、`clarity`（清晰度）、`dehaze`（去雾）、`structure`（结构）、`center`（中心），均 -100..100，步进 1，默认 0/15/0/10/0 |
| `crates/ui-egui/src/dialogs/adjust_editors.rs` | `KINDS` 扩到 19，`mod details;`，`editor()` 增加 `"details"` 分支 |
| `crates/ui-egui/src/menu_catalog.rs` | `Image → Adjustments` 与 `Layer → New Adjustment Layer` 各加 `Details…` 指向 `*.details`；`is_sssp_only` 加入两个 id；`title_case` 测试表补条目 |
| `crates/ui-egui/src/panels/layer_row_ui.rs` | `sssp_only()` 加入 `Adjustment::Details { .. }`（图层行显示 `SSSP` 标记） |
| `crates/io/src/sssp.rs` | 导入/导出/`refresh_recorded_stack` 三处（见 §4） |
| `crates/io/src/adjust_map.rs` | PSD 导出编码的 no-block 分支加入 `Adjustment::Details { .. }`（与 Halftone/Cmyk/LineArt/ChromaticAberration 同组：只保留层与像素，现有 PSD 告警/降级路径） |
| 各 `match Adjustment` 穷举点 | 由编译器找齐（预览、图层内容选项、图层行测试等）并补齐 |
| i18n `crates/ui-egui/src/i18n/*.tsv` | 新源串 `Details` / `Details…` / `Sharpen` / `Clarity` / `Dehaze` / `Structure` / `Center`。中文：细节 / 细节… / 锐化 / 清晰度 / 去雾 / 结构 / 中心（日文：ディテール 等）。**注意现有 `Sharpness → 锐度` 属于线条强化，不要再复用 `Sharpness` 这个源串，避免把线条强化的译名改成“锐化”** |

说明：

- `image.adjustments.details` 破坏性调整会走现有 `apply_in` / 目标像素/蒙版/通道路径；对蒙版/通道这类灰度平面行为与其它 RGB 调整一致。
- 非 RGB 文档（CMYK / Lab）：细节只作用于合成后的 RGB 画面，和 色散、线条强化一致；不进入 `lab_channel_adjustment` / `cmyk_channel_adjustment`。
- 色散当前只有命令和编辑器、没进菜单；细节需要按用户要求进菜单（调整图层入口是核心）。

---

## 3. 渲染实现方案

### 3.1 GPU（`compose.wgsl` case 31）

在 `fs_adjust_near` 内联完成，不新增渲染 pass：

- 仅在 `src.a > 0` 时执行；
- 设 `p3` 为画布矩形（planner 已为 `AdjustNear` 自动填充）：
  - `near_lo = p3.xy - chunk.origin`，`near_hi = p3.zw - 1 - chunk.origin`；
  - 像素采样 `details_texel(q)`：`q` 夹到 `[near_lo, near_hi]`，`textureLoad(tex_a, q, 0)`，`a <= 1e-6` 返回 `vec3(0)`，否则 `.rgb`；
  - 像素中心坐标 `abs = vec2(chunk.origin.x + p.x - canvas.x0 + 0.5, chunk.origin.y + p.y - canvas.y0 + 0.5)`。
- 写一个 `details_blur(center_px: vec2<i32>, radius: i32) -> vec3<f32>` 实现 17 点核；
- 画布尺寸 `vec2<f32>(p3.z - p3.x, p3.w - p3.y)` 计算 `clarityRadius / structureRadius`；
- 按 `needsMicro / needsClarity / needsStructure` 只算所需模糊，`clarityRadius == 1 && needsMicro` 复用 `microBlur`；
- 合成公式与 §1.3 逐项相同，返回 `vec4(rgb, src.a)`。
- 计算量最坏 3 × 17 = 51 次 `textureLoad`/像素，远低于线条强化场化前的最坏 441 点环；先不引入模糊场缓存。若后续实测 4K+ 画布拖滑杆帧率不够，再按 C3 `c2BlurFieldKernel` 的思路把三个模糊场做成 `FieldSpec` 缓存（只影响性能，不改语义与测试断言）。

### 3.2 CPU（`photocraft-compose`）——关键是瓦片/band 无关

不能像 色散那样在 `apply_in` 里直接用 `buf` 自身做邻居采样：细节模糊半径最大可到 `round(min(W,H)/160)*1.5`（例如短边 4000 → 结构半径 25、远圈 38 px），256 px 瓦片边界会夹出明显接缝，且带 band 渲染的尺寸会变化。

沿用线条强化的共享场模式，但场内容换成模糊结果：

1. **共享场构建（`render_tiled_with` 瓦片并行前）**：
   - 找出所有 `visible` 的 `Adjustment::Details` 图层及其在根/分组中的索引（与 `set_line_field` 查找方式一致；分组内细节层需要能按层索引定位）；
   - 需要的最大外圈 = `max(微圈 2, round(clarityRadius*1.5), round(structureRadius*1.5))`，只为启用的模糊算；
   - 对每个细节层：把其下方图层（`doc.layers.truncate(index)`，与线条强化一致）在 `field_rect = 当前渲染 rect.inflate(最大外圈) ∩ 画布` 上渲染一次；
   - 在 `field_rect` 内计算 17 点模糊，只保存覆盖渲染 `rect` 的模糊结果（`micro / clarity / structure`，按需），存进 `Ctx` 的 details 场缓存，key 为细节层索引（同一次渲染里每个细节层一份；滑杆/调整值变化不影响模糊，因为半径只由画布决定）；
   - 场像素预算沿用 `MAX_FIELD_PIXELS`（4M px）思路，超预算时把渲染 rect 按横向条带切块（每条带单独渲染下方内容并建场，瓦片从所属条带读），**不要退回到按瓦片夹紧采样**；
   - 渲染 rect 小于整幅画布时只构建视口范围，不付全画布的代价。
2. **逐像素应用（`Ctx::apply_adjustment` 的 `Details` 分支）**：
   - 从共享场按文档坐标读取当前像素的 `microBlur / clarityBlur / structureBlur`；
   - 调 `details::apply_from_blurs(c, blurs, params, canvas, x, y)`（就是 §1.3 的合成段）；
   - 场覆盖不到该像素（理论上不应发生）时按“无模糊 = 自身”处理并 `debug_assert!`，不允许夹到瓦片。
3. **单缓冲区入口（`adjust::apply_in` / `apply_with`、破坏性命令、导出的单块预览）**：
   - 直接走 `details::apply(buf, &params)`，以 `buf.rect` 为整幅画布：先克隆源像素，按画布边界夹紧算所需模糊，再合成。此时 `buf` 本身就是完整区域，没有瓦片接缝问题。
4. **`center` 坐标**：统一以文档画布为坐标系；单缓冲区入口下画布即 `buf.rect`。

### 3.3 路径一致性

- CPU 共享场路径、CPU 单缓冲区路径、GPU 路径三者共用同一套公式与边界定义（画布夹紧、透明记黑、不归一化权重、`f32` 运算）；
- 线条强化已有“场路径 vs 逐环路径 vs GPU”的对拍测试模式（`crates/gpu/tests/it/parity.rs` 第 272–390、3710–3860 行附近），细节按同样方式覆盖。

---

## 4. SSSP 兼容（导入 / 导出 / 记录栈）

### 4.1 导入 `crates/io/src/sssp.rs`

- `fn details(adjustment: &Value) -> Option<Adjustment>`：
  - `payload = adjustment.get("payload")?.get("details")`；
  - 键缺失时取 0（`number(payload, "sharpness").unwrap_or(0.0)` …），读入后 `clamp(-100.0, 100.0)` 存 `f32`；
  - 特殊匹配 C3：`payload` 键整个缺失时用 C3 新层默认（`clarity 15, structure 10`），`payload` 存在但 `details` 缺失时全 0；
  - `payload.details` 不是对象 / 缺失但 payload 存在：返回全 0 的 `Details`（C3 会解码成零值启用层），不要让整层落到 `Unsupported`。
- `adjustment_layer()` 的 `candidates` match 增加 `"details" => details(adjustment)`；
- 按现有 `enabledKinds` / `processingOrder` 规则：只有 `details` 在 `enabledKinds` 里才映射；`enabledKinds: []` 维持 inert（`Unsupported` + 无警告静默显示为空，与 C3 一致）；
- 旧版本保存过的 `Unsupported { psd_key: "details", raw }` 文档：新版本重新导入时自动映射成原生 `Details`；若其 `pc.adjustment` 仍是旧值，按现有迁移逻辑不参与渲染。

### 4.2 导出

- `fn details_json(adjustment: &Adjustment) -> Option<Value>`，格式严格按 §1.2，五键全写（即使是 0）；
- `new_stack_json()` 链加 `.or_else(|| details_json(adjustment))`（放在 `chromatic_aberration_json` 附近）；
- `refresh_recorded_stack(recorded, adjustment)` 增加分支：
  - 若 `recorded["payload"]["details"]` 不是对象先补 `{}`；
  - `merge_fields` 写入 `sharpness / clarity / dehaze / structure / center`；
  - **不覆盖** `recorded.kind` / `enabledKinds` / `processingOrder` / 其它 payload（C3 合并面板的其它 kind、顺序、额外字段保持原样，和现有 lineArt/色散 做法一致）；
- `note_adjustment_losses`：`Details` 无字段损失，不加警告、不挂 `pc.adjustment`；
- `inert_stack_json` 无需改动（`Details` 永远能原生写出）；
- 往返性质：
  - C3 保存的 details 层 → PhotoCraft 导入 → 改任意滑杆 → 保存 → C3 打开：kind 仍是 `details`，五值等于改后值，无警告；
  - C3 合并面板（如 `enabledKinds: ["details","chromaticAberration"]`，`processingOrder` 按 C3 原序）→ PhotoCraft 只展示第一个可映射 kind → 编辑细节再保存：`processingOrder`、`chromaticAberration` payload、其它残余字段逐字节保留；
  - PhotoCraft 新建 details 层 → 保存 → C3 导入：C3 显示“细节”面板，默认值/修改值一致；
  - `pc` 指纹 `adjustmentFingerprint` 逻辑沿用，无需改。

### 4.3 PSD

- `crates/io/src/adjust_map.rs` 的 no-block 分支加 `Adjustment::Details { .. }`（PSD 无该调整层类型）；
- 图层行 `sssp_only` 显示 `SSSP` 标记，导出 PSD 走现有“该层像素保留、调整不写入”的告警路径；
- 菜单 `is_sssp_only` 加 `image.adjustments.details` / `layer.newAdjustmentLayer.details` 两项。

---

## 5. UI / 命令 / 交互

- **新建层**：`layer.newAdjustmentLayer.details`，默认 `clarity 15 / structure 10`（与 C3 新层一致），默认层名“细节 N”，参数规格：
  `{"sharpness":-100..100=0,"clarity":-100..100=15,"dehaze":-100..100=0,"structure":-100..100=10,"center":-100..100=0}`
- **破坏性调整**：`image.adjustments.details`，同参规格，作用于活动图层/蒙版/通道。
- **属性面板**：标题“细节”，五个滑杆顺序与 C3 一致：锐化、清晰度、去雾、结构、中心；范围 `-100..100`，步进 1，数值显示整数；双击重置到各自默认（0 / 15 / 0 / 10 / 0，与 C3 新层一致）；拖动实时预览、松手一次提交（沿用 `Edit` 机制）。
- **菜单**：`Layer → New Adjustment Layer → 细节…` 与 `Image → Adjustments → 细节…`，排在 C3 系列调整（网点 / CMYK / 线条强化）附近。
- **图层行**：显示 `SSSP` 胶囊标记（只在 `.sssp` 项目保存）。
- **i18n**：中文简体/繁体/日文按 §2 词条补齐，其它语言缺省回落英文源串；跑 `xtask` 的本地化覆盖检查（若当前工作区已有未提交的 i18n 改动，注意只追加本功能词条）。

---

## 6. 实施顺序（每步可独立编译与测试）

1. **文档模型 + 参数层 + 命令 + SSSP 读写**（`doc` / `engine` / `io`）
   - 加 enum、`from_params` / `to_params`、`adjustment_kind`、`ADJ` 表、`details_json` / `details()` / `refresh_recorded_stack`、PSD no-block、`sssp_only`；
   - 测试：参数往返、范围钳制、SSSP 新建层导出 JSON 结构、C3 fixture 导入、缺字段默认、合并栈刷新、禁用栈 inert、PSD 导出不崩且带告警。
2. **CPU 参考实现 + 共享场 + 接 `Ctx`**（`compose`）
   - `details.rs` 公式与 17 点核、单缓冲区路径、`Ctx` details 场与 `render_tiled_with` 预构建、超预算条带切分；
   - 测试：居中/角落/空值/各单参数与组合参数解析值对照（按 §1.3 手算期望值）、权重和 1.2 的核、半径随画布尺寸取整、alpha 语义、瓦片无关（`render_tiled` 64/128/256 与单块完全一致，包含视口小于画布、非零画布原点）。
3. **GPU shader + planner**
   - `case 31`、`lower.rs` case 31、planner 加入 `AdjustNear`；
   - 对拍测试：CPU 单缓冲区 vs GPU 全画布（容差沿用现有 parity 用例，如 ≤ 1e-4/1e-5）、GPU 分块/不同 chunk 尺寸一致（512²、整幅、跨 chunk 边界的画布角点）、`details` 滑杆组合（每个字段单独 + 全开 + 负值）。
4. **UI 编辑器 + 菜单 + i18n + 图层行测试**
   - `adjust_editors/details.rs`、`KINDS`、菜单、`is_sssp_only`、`sssp_only`、编辑器滑杆范围/默认/重置测试、菜单命令存在性与 SSSP 标记测试。
5. **联调与验收**
   - 实际从 C3 拿一份含「细节」层的 `.sssp`（以及一份合并了多 kind 的栈）走完整导入→编辑→保存→回开 C3；
   - 生成 C3 同参数对照图做像素级比对（尤其画布边缘、`center` 渐变、半径切换的尺寸边界）；
   - 性能：4K 画布拖五个滑杆的 GPU 帧耗时记录（对比直接 51-tap 的代价）；CPU 大图导出不出现瓦片接缝、内存峰值受限。

验收标准：

- [ ] 新建层默认值与 C3 相同（清晰度 15、结构 10），五个滑杆范围/步进/标签与 C3 相同；
- [ ] CPU 与 GPU 输出一致，且与 C3 同参数同画布输出在浮点误差内一致（边缘不夹瓦片）；
- [ ] `.sssp` 保存后再打开参数逐项一致；C3 打开该 `.sssp` 能显示并编辑「细节」；C3 合并栈的其它 kind/顺序不丢；
- [ ] 旧 `.sssp` 中 `details` 层不再落到 `Unsupported`，旧版本写出的 inert/记录数据可正常迁移；
- [ ] PSD 导出不写调整块、给出既有告警、图层仍可保存为像素；图层行/菜单显示 `SSSP`；
- [ ] `docs/custom/AGENTS.md` 规定的测试门槛通过（新增代码相关包全绿，已知会红清单除外）。

---

## 7. 常见坑清单（实施时对照）

1. 17 点模糊权重和是 **1.2**，不要改 1.0；采样是**最近邻**，不要用双线性。
2. 半径由**文档画布**短边算，不是视口、瓦片或图层尺寸；`clarityRadius` 与 `structureRadius` 互相牵连（后者至少前者 + 2）。
3. `structureRadius` 的远圈是 `round(radius * 1.5)`，CPU 场的膨胀量按远圈算，少算会在场边缘出现暗角/接缝。
4. `center` 用**画布绝对像素中心**（+0.5），不是瓦片局部坐标；分母是 `max(1, length(center))`；`smoothstep(0.18, 1.0, d)` 是标准 0..1 平滑步（不是 0.18 之外的线性）。
5. 只开 `center` 也要算清晰度模糊；只开 `dehaze` 要同时算清晰度和结构模糊；`clarityRadius == 1 && sharpness` 时复用微模糊。
6. 锐化只保留色度差（扣掉亮度差），`colorContrast` 乘在围绕 `baseLuma` 的通道差上，最后整体乘 `lumaRatio`；最后 `clamp(0,1)`，alpha 不变。
7. 透明像素在模糊里算黑色，但输出层透明像素保持原样（GPU 在 `src.a <= 0` 直接返回）。
8. C3 解码默认与新层默认不同：缺字段 = 0；缺整个 `payload` = C3 `defaultPayload`（15/10）。
9. 不要动 `C3_ADJUSTMENT_KINDS` 已有 `"details"`；不要给 details 加 `pc.adjustment` 或损失警告。
10. 新增 i18n 用新源串 `Sharpen`（中文“锐化”），不要复用现有 `Sharpness`（线条强化用“锐度”）。
11. 当前工作区有未提交的 i18n / 光标等改动：实施时逐文件最小改动，不要 `git add -A` 把无关改动一起提交。