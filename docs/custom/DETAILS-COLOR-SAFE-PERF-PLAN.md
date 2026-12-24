# 「细节」调整层：保色锐化与性能重构计划

- 日期：2026-12-24
- 仓库：`source/sss.photocraft`
- 分支/基线：`engine-0235` @ `69e886ae0b`（已包含 C3 `details` 移植）
- 关联文档：`docs/custom/DETAILS-ADJUSTMENT-PORT-PLAN.md`
- 状态：**仅计划，未改代码**
- 前置结论：当前「细节」层会降饱和、降亮度不是显示误差，根因在现有 C3 公式的 17 点模糊核权重和为 1.2、锐化只作用于色度差、以及 `lumaRatio` 对 RGB 整体乘缩放；详见本文 §1。

---

## 0. 结论速览

重写「细节」层的**内部锐化与颜色合成算法**，但**不改对外接口**：

1. 五个参数名、范围 `-100..100`、默认值（`clarity=15, structure=10`）、命令、菜单、SSSP 字段与 PSD 降级全部不变；不新增 SSSP 字段、不改 UI。
2. **颜色不变**：所有细节增强只在亮度通道 \(Y\) 上计算，最后用保持色度比例的方式把目标亮度映射回 RGB；不再对色度差做锐化，不再用 `colorContrast` 拉伸颜色，不再让 `lumaRatio` 把颜色一起压暗。
3. **更好的锐化算法**：`sharpness` 从“只对色度差做反色度锐化”改为真正的**亮度微对比锐化（unsharp mask on luma）**，带噪声门限（coring）与过冲限制，边缘更清晰但不产生色边、不拉灰平坦色块。
4. **不整体变暗**：17 点核归一化回权重和 1.0。归一化后 `Y - local_mean` 这一个**局部对比项与现在完全一致**，只是删掉当前 `-0.2Y` 的直流压暗偏差；所以清晰度/结构的局部反差手感可以沿用，平坦区域不再被压暗 4%。
5. **性能大幅提升**：
   - 把“与参数无关的亮度模糊场”和“随五个滑杆变化的逐像素合成”拆开缓存：拖滑杆时字段不重建，主通道逐像素读 1 个 texel 算组合；
   - GPU 字段直接在 GPU 上渲染下方图层为 backdrop，不再每次 `photocraft_compose::render` 走 CPU 合成再上传 RGBA32F；
   - 亮度场只存 `Y + 3 个模糊`（4 个标量通道），不再存 3 路 RGB 模糊与最终 RGB；
   - micro 模糊改 3×3 可分离核；清晰度/结构保留归一化 17 点作为默认，另提供降采样盒/高斯金字塔的 O(N) 快路径；
   - 去掉 4M 像素以上退回内联 51-tap 的性能断崖，改分页字段或快路径；
   - CPU 回退路径改单通道亮度 + 运行时滑动窗口，复用 `algo::fxutil` 的盒模糊思路。

> **关于“结果使用现在的”的默认理解**：本文按“保留现有五个参数的语义、方向与细节增强手感，不保留旧公式的 1.2 压暗偏差与色度副作用”来设计。因为旧结果本身包含降饱和/压暗，若要“逐像素与旧版完全一致”同时又“不影响颜色”在数学上冲突；若确实需要旧版像素作为对照，见 §7 的 `PHOTOCRAFT_DETAILS_LEGACY` 内部调试开关方案，不进入 SSSP / UI。

---

## 1. 当前问题定位（只读分析结论）

### 1.1 关键代码位置

- CPU 公式：`crates/compose/src/adjust/details.rs`
  - 17 点核与权重：第 97–121 行
  - `combine`：第 133–186 行
  - 共享场 `build_field` / `Field::apply`：第 231–300 行
- GPU 公式：`crates/gpu/src/compose.wgsl`
  - `details_blur`：第 1294–1322 行（权重和 1.2 的注释在第 1307 行）
  - `details_finish`：第 1326–1351 行
  - `fs_details_field`：第 1358–1389 行
  - `case 31`（内联回退）/ `case 32`（读结果场）：第 1476–1509 行
- 字段缓存与上传：`crates/gpu/src/fields.rs`
  - `MAX_FIELD_PIXELS = 4 << 20`：第 28 行
  - `sync_fields` 复用判断：第 37–76 行
  - `build_field`（CPU 渲染 backdrop → GPU 上传）：第 80–171 行
  - `details_field_op`：第 242–256 行
- 计划层：`crates/gpu/src/plan/types.rs` 的 `FieldKind::Details`（第 166–172 行）把五个参数放进字段键；`planner.rs` 第 823–854 行按参数生成 `FieldSpec`。
- CPU 细节共享场：`crates/compose/src/ctx.rs` 第 172–206 行（每个条带 clone 文档并重新 `render` 下方内容）。

### 1.2 为什么会降饱和、降亮度

1. **模糊核权重和 = 1.2 而不是 1.0**
   - 平坦色 \(c\)（亮度 \(Y\)）经过三路模糊都得到 \(1.2c\)，于是：
     \[
     \text{clarityDetail}=\text{structureDetail}=Y-1.2Y=-0.2Y
     \]
   - 正值 `clarity` / `structure` 会把负的 detail 直接加到 `targetLuma`，平坦区域也系统性压暗。
   - 默认 `clarity=15, structure=10` 时平坦区亮度约乘 \(1-0.2(0.7\times0.15+0.95\times0.10)=0.96\)，即暗约 4%；清晰度 +100 暗约 14%，结构 +100 暗约 19%，两者都 +100 暗约 33%。
2. **锐化只保留色度差，且 1.2 核让平坦区色度差反号**
   - `sharp_color_detail = base - microBlur` 后扣掉其亮度，平坦区变成 \(-0.2(c-Y)\)。
   - 正 `sharpness` 把颜色往灰轴拉：`+100` 时平坦区色度只剩约 89%（约降 11%），同时 HSV 的 `V` 对饱和色还会略降（示例 `(0.8,0.4,0.2)` 约降 4.5%）。
   - 因为亮度差被扣掉，旧 `sharpness` 实际上**不锐化亮度边缘**，只改色度，属于“色边/褪色”而不是有效锐化。
3. **`lumaRatio` 对最终 RGB 做整体缩放**
   - `((adjusted - baseLuma) * colorContrast + baseLuma) * lumaRatio` 在 `targetLuma < baseLuma` 时整体乘小于 1 的系数，亮度和绝对彩度一起下降；暗部被 clamp 到 0、高光被 clamp 到 1 时进一步丢色。
   - 相对 HSV/HSL 饱和度比值可能看起来不变甚至略升，但绝对彩度和视觉鲜艳度都会随亮度下降。
4. **`colorContrast` 又在改颜色**
   - `1 + dehaze * 0.08 + clarity * 0.04` 是围绕 `baseLuma` 的通道差缩放，会改变饱和度；与“不要影响颜色”的目标冲突。
5. **当前性能瓶颈**
   - `FieldKind::Details` 把五个参数放进字段键，`sync_fields` 用整个 `spec.kind` 判等，所以**拖任意滑杆都会让整张 result field 失效重建**（与注释里“滑杆只读 field”的设计意图相反）。
   - `build_field` 每次重建先调用 `photocraft_compose::render(&below, spec.rect)` 在 CPU 合成下方图层，再把 RGBA32F 整块 `queue.write_texture` 上传，GPU 再算 3×17 taps 并输出最终 RGB；一次滑杆 tick 把 CPU 合成 + 大上传 + 51 taps 全做一遍。
   - 字段超过 `MAX_FIELD_PIXELS = 4M` 像素时直接退回 `case 31` 内联 3×17 taps（4K 画布视口很容易超过 4M），无字段可缓存。
   - CPU 回退路径 `set_details_fields` 每个条带 `doc.clone()` 并 `render` 下方内容，`build_field` 逐像素标量做最多 51 次 4 通道采样，内存与耗时都远高于必要值。

---

## 2. 目标与非目标

### 2.1 目标

1. **颜色不变**：五参数变化时保持原图色相与相对饱和度；`sharpness` 不再产生色边或褪色；`clarity` / `structure` / `center` 不再整体压暗，也不再乘 `colorContrast` 改色度。
2. **更好的锐化**：`sharpness` 改为亮度空间 unsharp mask，加入平坦区噪声抑制（coring）和过冲限制，正负值语义清晰；默认参数下平坦色块不变，边缘对比增强。
3. **保留现有参数手感**：五个参数、范围、默认值、命令、SSSP、PSD、菜单、i18n 都不变；`clarity` / `structure` / `dehaze` / `center` 的亮度和中心权重公式方向沿用，归一化核后局部对比项与现在一致。
4. **性能大幅提升**：
   - 拖五滑杆时字段缓存命中，`fields_built` 保持 0；
   - GPU 字段构建不再走 CPU backdrop 合成 + RGBA32F 上传；
   - 模糊计算从固定 51 次纹理读取改为单通道亮度场与可分离 / O(N) 路径；
   - CPU 回退与 4K+ 大画布不再出现 51-tap 内联断崖。
5. **可验证**：提供颜色不变量测试、CPU/GPU 对拍、字段缓存命中测试与基准测试。

### 2.2 非目标

- 不修改其它调整层、混合模式、图层混合、PSD 行为与 SSSP JSON schema。
- 不新增用户可见滑杆或设置；不把旧版结果做成 SSSP 持久化字段。
- 不追求与 C3/旧版逐像素一致（归一化核、亮度锐化与去掉 `colorContrast` 都会改变像素结果）；若需要对照，仅作为内部测试/调试开关。
- 不修改 `details` 之外的 `Adjustment` 分支；不改变 UI 参数面板的现有布局和范围。

---

## 3. 新算法设计（保色 + 可用锐化）

### 3.1 通道分离与颜色重建

设输入像素 RGB 为 \(c=(R,G,B)\)，沿用现有 Rec.709 亮度权重：

\[
Y = 0.2126R + 0.7152G + 0.0722B
\]

所有细节计算只作用于 \(Y\)，得到目标亮度 \(Y'\)。然后把 \(Y'\) 映射回 RGB，**主路径采用保持色度比例的亮度增益**：

\[
k = \frac{Y'}{Y},\qquad c' = k \cdot c
\]

- 在未裁切范围里，\(c'\) 三通道比例与 \(c\) 完全相同，因此色相、HSV/HSL 饱和度、色度坐标都保持，只有亮度改变。
- 对极暗像素 \(Y < \varepsilon\)（取 `1e-4` 量级）改用加性亮度差 `c' = c + (Y' - Y)`，避免除以接近 0 的值放大噪声。
- 色域处理不能直接逐通道 `clamp(0,1)`（那会把亮部推向白色、降饱和）：
  - 高光端用**软肩压缩**：沿恒定色度线把增益限制在色域边界内，再对剩余目标亮度做柔和压缩，保证高光尽量保留原色相/饱和度而不硬裁成白；
  - 负值/暗部目标亮度不低于 0；alpha 原样保持；透明像素（alpha ≤ 1e-6）跳过并保持原样。
- 若文档是 F32/HDR 且现有实现允许超出 [0,1]，沿用现有 `details` 的 [0,1] 策略并在单测里固定，避免顺手改其它色彩语义。

> 说明：主路径在 **sRGB 编码值或工作空间值** 上做乘法增益都能保持通道比例；若后续验证发现线性光与编码空间视觉差异，仍保持“只缩放亮度比例、不动通道比例”的原则，不退回逐通道锐化。

### 3.2 模糊核归一化（去掉 1.2 压暗偏差，保留局部对比）

将现有 17 点核的所有权重统一除以 1.2，使权重和为 1.0：

```text
原始（权重和 1.2）：中心 0.2，near 正向 0.1 ×4，near 对角 0.065 ×4，
                    far 正向 0.055 ×4，far 对角 0.03 ×4
归一化：全部 ÷ 1.2
```

性质：

\[
B_{\text{new}}=\frac{1}{1.2}B_{\text{old}}=\text{local\_mean},\qquad
Y-B_{\text{new}}=(Y-B_{\text{old}})+0.2Y_{\text{mean}}
\]

也就是说：**局部对比项 \(Y-\text{local\_mean}\) 与旧版完全相同**，旧的 `-0.2Y` 直流偏差被删掉。平坦区域 detail 精确为 0，所以：

- 默认 `clarity=15, structure=10` 不再把整个平坦面压暗约 4%；
- 正值清晰度/结构只放大局部反差，不再全局压暗；
- 负值反向平滑，也不改变平坦区的绝对亮度；
- 17 点空间位置与半径公式保持不变（`clarityRadius = round(min(W,H)/512)`, `structureRadius = round(min(W,H)/160)`，至少 `clarity+2`），保证与现有效果的局部反差手感一致。

`dehaze` 的亮调压暗/暗调提亮是有意的色调行为，保留公式：

\[
\text{dehazeLift}=d\cdot(0.6-Y)\cdot0.22
\]

但**删除颜色对比度乘子**：

\[
\text{colorContrast}\equiv 1
\]

即不再使用旧版 `1 + 0.08d + 0.04c` 去拉伸通道差；`dehaze` 只改变亮度目标，颜色由 §3.1 的保色重建保持。

### 3.3 新锐化算法（`sharpness`）

旧实现：`sharp_color_detail = base - microBlur` 去掉亮度差，只对色度差乘 `sharpness * 0.55`；平坦区因 1.2 核反向褪色，边缘也不增加亮度锐度。新实现：

1. **微模糊**：对亮度 \(Y\) 做 3×3 可分离二项式高斯：
   \[
   g=\frac{1}{4}[1,2,1],\qquad B_\mu = g_x * (g_y * Y)
   \]
   边界按画布矩形夹紧（与现有一致的画布边缘复制语义），透明纹素按黑色参与模糊但输出保持原 alpha。
2. **高频细节**：\(D_\mu = Y - B_\mu\)，平坦区为 0，边缘/纹理有正负过冲。
3. **噪声门限（coring）**：对 `|D|` 小于阈值 \(\tau\) 的部分做软阈值或死区，例如
   \[
   D_\mu' = \operatorname{sign}(D_\mu)\cdot\max(|D_\mu|-\tau,0)
   \]
   \(\tau\) 取亮度 0.003–0.006 量级的常量（实现时用低噪声与颗粒纹理 A/B 标定），平坦区/微弱噪声不放大。门限只作用于 micro 锐化，不作用于 clarity/structure。
4. **亮度增量**：
   \[
   \Delta Y_{\text{sharp}} = s \cdot k_s \cdot D_\mu'
   \]
   其中 \(s=\text{sharpness}/100\)，系数 \(k_s\) 初值沿用 0.55，按边缘斜率/噪声对比在测试图上标定，目标是**接近当前“锐度感”但不再拉灰颜色**。负 `sharpness` 自然变为亮度柔化/反向 unsharp，不再改色度。
5. **过冲限制**：对 \(|\Delta Y_{\text{sharp}}|\) 做限幅或按局部邻域亮度范围限幅（例如不超过局部范围的一定倍数），避免硬边出现明显白边/黑边与高光/阴影裁切。限幅只作用于 micro 锐化，不削弱 clarity/structure 的局部对比。
6. **不再有** `sharpColorDetail` 对 RGB 的直接相加；旧 `sharpness * 0.55` 的色度路径删除。

### 3.4 其余四项的亮度公式（沿用方向、改为亮度场 + 归一化）

设 \(B_c, B_s\) 是归一化后的清晰度/结构模糊亮度，\(c,t,d,w\in[-1,1]\) 为 `clarity/structure/dehaze/center` 归一化值：

\[
D_c = Y - B_c,\qquad D_s = Y - B_s
\]

\[
\text{centerStrength} = w \cdot (2\cdot\text{centerMask}-1)\cdot0.9
\]

其中 `centerMask` 仍为 `1 - smoothstep(0.18, 1.0, dist/maxDist)`，坐标仍按**文档画布**绝对坐标，不按瓦片。

\[
\Delta Y_c = D_c \cdot (0.7c + 0.18d) + D_c \cdot \text{centerStrength}
\]

\[
\Delta Y_s = D_s \cdot (0.95t + 0.24d)
\]

\[
\Delta Y_d = d\cdot(0.6-Y)\cdot0.22
\]

\[
Y' = \operatorname{clamp}\!\left(Y + \Delta Y_{\text{sharp}} + \Delta Y_c + \Delta Y_s + \Delta Y_d,\ 0,\ 1\right)
\]

然后按 §3.1 做保色重建。注意：

- `center` 仍依赖 `clarityDetail`，所以只开 `center` 也要算清晰度模糊；`dehaze` 仍需清晰度和结构两路模糊；与现有 `needs_*` 判断保持一致。
- `clarity` / `structure` 不再乘 `colorContrast`，不再通过逐通道差改变饱和度。
- 平坦区域当 \(c,t,w=0\) 或仅默认 `clarity/structure` 时：由于 \(D_c=D_s=0\)，\(Y'=Y\)，平坦色像素完全不变（除非显式开启 `dehaze` 做色调偏移）。
- 旧版 `center` 因为 `clarityDetail` 带负偏置会压暗中心；归一化后平坦中心 detail 为 0，中心权重只影响真正有局部反差的区域，不再制造暗角。

### 3.5 与“结果使用现在的”的对应关系

- **保留**：五参数名称/范围/默认值；清晰度与结构的半径、权重位置和局部反差方向；去雾的亮调压暗/暗调提亮；中心权重的平滑窗口与中心坐标；SSSP 读写与 C3 字段格式。
- **有意改变**：去掉 1.2 直流偏差；锐化改为亮度空间并增加噪声门限/过冲限制；所有颜色相关乘子（色度差锐化、`colorContrast`、RGB 整乘 `lumaRatio`）替换为保色亮度增益；因此同一组参数在旧版、C3 与新版上的像素不会逐字节相同。

---

## 4. 性能重构方案

### 4.1 字段拆分：参数无关的模糊场 vs 参数相关的逐像素合成

当前 `FieldKind::Details` 把五个参数放进字段键，`sync_fields` 用 `f.kind == spec.kind` 判等；因此拖滑杆会重建整个场。改为：

1. `FieldKind::Details`（或 `FieldKind::DetailsBase`）只描述**与参数无关的数据**：
   - 字段内容：`Y`、\(B_\mu\)、\(B_c\)、\(B_s\)（只存被启用的模糊，可缺省填 0）；
   - 缓存键：`(layer id / index, 下方图层修订, field rect, canvas rect, clarityRadius, structureRadius, precision)`，**不含五个滑杆值**；
   - `sync_fields` 复用条件只看 backdrop 修订与几何，不再比较参数；参数变化时 `fields_built` 应为 0，只更新主 pass 的 `op.p0/p1`（或增加一个轻量参数 buffer）。
2. 主通道：
   - `case 32` 从字段读 1 个 texel `(Y, B_mu, B_c, B_s)`，与 `op` 里的五参数做 §3.4 的 `details_finish_luma`，再按 §3.1 重建颜色；
   - 没开 `sharpness` 时可不读/不算 micro，没开清晰度/去雾/中心时不读 clarity，没开结构/去雾时不读 structure（按需字段或零通道标记）。
3. 缓存失效只在**下方图层变化**时发生；调整层自身滑杆、蒙版、不透明度或上方图层变化复用字段。若 `changed` 的语义不包含“params 变化”，直接用 `layer_index` 与 backdrop 修订判断，并补一条 `fields_built == 0` 的行为测试防止回归。

### 4.2 GPU 直接渲染 backdrop，去掉 CPU 合成与整块上传

当前 `fields::build_field` 对每个字段：
- `doc.clone()` + `photocraft_compose::render(&below, spec.rect)` 在 CPU 合成下方图层；
- 把 `Vec<[f32;4]>` 通过 `queue.write_texture(Rgba32Float)` 上传；
- GPU 再跑 `fs_details_field`。

改为优先走 GPU：
1. 复用现有 `plan` / executor，把 `below`（截断到 `layer_index`）在字段矩形上直接渲染到 GPU 离屏纹理 `pc_field_src`；field 区域内仅渲染字段所需的下方图层，不读回 CPU。
2. 字段 kernel 直接以该纹理为输入计算 `(Y, B_mu, B_c, B_s)` 到字段纹理；全程 GPU→GPU。
3. 仅当后端不支持浮点渲染目标、字段超出预算或嵌套组等无法直接 GPU 渲染的情况才回退 CPU；回退也改走新的单通道亮度场。
4. 去掉字段构建时为每个条带 `doc.clone()` 的逻辑；一次 render 内复用同一份 backdrop 计划/纹理。
5. 保留 `PHOTOCRAFT_STAGE_LOG` 的 `[field] ...` 日志，并把字段构建拆成 `backdrop / blur / upload` 时间段便于定位。

### 4.3 模糊实现：单通道、可分离、O(N) 快路径

1. **字段通道数**：只存亮度及其模糊，不存 3 路 RGB 模糊和最终 RGB。GPU 字段纹理打包 `(Y, B_mu, B_c, B_s)` 4 个标量：
   - 默认用 `Rgba16Float`（8 B/px）；F32/HDR 文档或对拍精度要求高时用 `Rgba32Float`（16 B/px）；
   - 对比当前 CPU 端的 3 路 `[f32;3]` 模糊（48 B/px）与临时 RGBA32F 上传（16 B/px），内存和带宽显著下降。
2. **micro 模糊**：3×3 可分离两趟（水平 `[1,2,1]/4`，垂直 `[1,2,1]/4`），每趟每像素 3 个采样，可用 `textureLoad` 或同 pass 共享内存 tile；不再用 17 点 nearest 核做 micro。
3. **clarity / structure**：
   - **默认兼容路径**：沿用现有 17 点位置、归一化权重；在 GPU 上只对 `Y` 计算（1 通道而不是 RGB），计算量降为 1/3（读取量）且可按需只算开启的通道；
   - **快路径（默认开启前需对拍验收）**：用亮度降采样金字塔（短边缩到约 512–1024 px，半径按比例缩小）做 3 次盒模糊/高斯模糊，再双线性升采样回原尺寸；每像素代价与半径无关，O(N)，适合 2K/4K/8K 和大半径 `structureRadius`；
   - 两条路径通过单元测试/对拍覆盖边缘、渐变和纹理图；快路径验收容差与视觉差异阈值在基准阶段确定。若某画布的差异超阈值，自动退回归一化 17 点路径。
   - 大半径还可用局部滑动窗口（CPU）或共享内存 tile（GPU），避免每像素 2r+1 次读取。
4. **合并 pass**：能用一个 MRT/多目标或一次分派同时产出的字段尽量合并，减少 render pass 数与全屏读写次数；若后端/管线改造成本高，先保证字段只建一次、按需通道拆分，不以 MRT 为前置。
5. **大画布/分页**：
   - `MAX_FIELD_PIXELS = 4M` 不再直接回退 51-tap 内联；改为按 tile/band 分页字段（沿用 `Ctx` 的 2M 条带思路，GPU 用字段页缓存），或在降采样快路径下覆盖整幅；
   - `case 31` 内联路径保留作正确性兜底（非默认路径），但记录统计日志，正常 4K 视口不应命中；
   - 嵌套组等无字段路径仍可走 `case 31`，其内部也改成新的亮度算法与归一化核，保证画面一致。

### 4.4 CPU 回退路径

1. `details::build_field` 改为先建单通道 `Y`，再用 `f64` 累加的滑动窗口盒模糊（复用/参考 `crates/algo/src/fxutil.rs` 的 `box_rows_n` / `box_cols_n` 的舍入与边界夹紧思路）或可分离二项式；每个输出只做常数次读写，复杂度 O(N)。
2. `Field` 只保存 `Y` / `B_mu` / `B_c` / `B_s` 的 `Vec<f32>`，`Field::apply` 逐像素只读 4 个标量并做 §3.4 的合成 + 保色重建。
3. 用 rayon 按行并行（若仓库已有依赖与约定；否则按现有并行策略），避免每个条带 clone 整个 `Document`，下方内容在字段矩形上只渲染一次。
4. CPU 与 GPU 使用同一套半径、权重、归一化与边界夹紧定义，保持瓦片/条带无关。

### 4.5 性能目标（待实测，不在计划阶段写成保证）

在 RTX 3080 Ti / Windows 本机与 CPU 回退上测量，记录当前基线后再验收：

| 场景 | 当前 | 改造后目标 |
|---|---|---|
| 拖任一滑杆（同一下方内容，1600×1000 根级细节层） | 每个 tick 重建字段：CPU 合成 backdrop + RGBA32F 上传 + 51 taps | `fields_built = 0`，仅逐像素读 1 个 texel 并计算合成；交互帧耗时目标提升 ≥5–10 倍，争取 16 ms 内 |
| 下方图层改变后重建字段（1600×1000） | CPU backdrop 合成 + 上传 + 3×17 taps | GPU 直渲染 backdrop + 单通道/可分离模糊；目标 ≥3–5 倍 |
| 4K 画布 / 超过 4M 像素视口 | 容易退回 `case 31` 内联 51 taps | 分页字段或降采样快路径，正常路径不再命中内联；目标 ≥10 倍 |
| CPU 回退 / 命令行导出 | 标量 51 taps × RGBA | 单通道亮度 + O(N) 盒模糊 + 逐像素合成；目标 ≥5 倍 |
| 字段显存/带宽 | 3 路 RGB f32 模糊 + 最终 RGB + RGBA 上传 | 4 通道亮度字段，单通道计算；CPU 内存约 1/3–1/4，GPU 上传消除 |

所有数字以实现后的基准为准；若某一项达不到，按 `backdrop 合成 / 字段构建 / 主 pass` 分段时间排查，不通过牺牲颜色不变性换速度。

---

## 5. 实施顺序（每步可独立编译与验证）

### 阶段 0：基线与验收夹具（不改运行时行为）

- 用现有 `PHOTOCRAFT_STAGE_LOG` / 简单 benchmark 记录 1600×1000 与 3840×2160 的：
  - 字段构建时间（backdrop / blur / upload）；
  - 拖滑杆 tick 时间与 `fields_built` 次数；
  - CPU fallback 时间。
- 固定合成测试图：纯色块、低对比噪声、硬边、渐变、细网格、透明角/半透明边、`center` 径向测试图；保存为测试内生成，不入库大图。
- 记录旧版行为作为“对照基线”，但新测试以 §3 目标公式为准，不把旧的 1.2 偏差当回归。

### 阶段 1：保色锐化算法（CPU + GPU 公式同步）

- 修改 `crates/compose/src/adjust/details.rs`：
  - 归一化 17 点权重；新增 3×3 可分离二项式微模糊；
  - 实现 `combine_luma`：亮度锐化 + coring + 过冲限制 + clarity/structure/dehaze/center 的亮度公式；
  - 实现保色重建（乘法增益 + 暗部保护 + 高光软肩/色域回退）；
  - 更新 `BlurSample` 为 `Y` 标量 + 三个模糊标量或等价结构。
- 同步修改 `crates/gpu/src/compose.wgsl` 的 `details_blur` / `details_finish` 与新字段格式，先保留当前 `fs_details_field` 输出最终 RGB 的形态跑通对拍；`case 32` 与 `case 31` 共用同一亮度合成逻辑。
- 修改现有单测：
  - `blur_kernel_weights_sum_to_one_point_two` → 归一化权重和 1.0 + 平坦区 detail 为 0；
  - `combine_matches_the_c3_formula` → 新公式期望值 + 保色测试；
  - `shared_field_matches_the_whole_canvas_reference` / tile 独立性测试保留并适配新结构。
- 新增测试：
  - 纯色 `(0.8, 0.4, 0.2)` 在 `sharpness`、`clarity`、`structure`、`center` 各种值（无 `dehaze`）下像素不变（容差 `1e-5`）；
  - 带边缘/噪声的图：`sharpness=+100` 边缘梯度增大但 H/S 不变；平坦噪声区在门限以下不放大；
  - 负 `sharpness` 只柔化亮度；输出三通道比例与原图一致（未裁切样本）；
  - 透明/半透明语义、画布夹紧边界不变。

### 阶段 2：字段拆分与缓存复用

- `crates/gpu/src/plan/types.rs`：`FieldKind::Details` 去掉五个参数（或改为 `DetailsBase { precision? }`），`FieldSpec` 增加仅与几何/半径有关的标识；planner 不再因滑杆不同生成不同 field。
- `crates/gpu/src/fields.rs`：
  - 字段内容改为 `(Y, B_mu, B_c, B_s)`（先沿用当前 render pass 形态，只改存储与 kernel）；
  - 复用条件不再比较参数，滑杆变化时 `fields_built = 0`；
  - `details_field_op` 改为传画布/字段几何与半径，五参数留在主 pass 的 `op` 里。
- `crates/compose/src/ctx.rs` / `details.rs`：
  - `DetailsField` 拆成 `DetailsBaseField`（亮度 + 模糊）与逐像素 `apply_from_base`；`Ctx::apply_adjustment` 用当前参数做点运算；参数变化不重建字段。
- 测试：
  - 同一文档拖五参数，连续渲染 `fields_built == 0` 且输出正确变化；
  - 修改下方图层后 `fields_built == 1`；
  - 现有 `details_parity` 改为对拍 CPU/GPU（含参数变化后的复用帧）；
  - 4M 以上视口路径按阶段 3 接管前先保证不再静默退回错误的旧公式。

### 阶段 3：GPU 直渲染 backdrop、快模糊与大画布

- `crates/gpu/src/fields.rs`：优先用 GPU 离屏渲染 `below` 到 `tex_a`，删除 CPU `render` + `queue.write_textures` 热路径；不可用时回退 CPU 新路径。
- 实现 3×3 可分离 micro；清晰度/结构先走归一化 17 点单通道；再加降采样盒/高斯快路径（可用内部环境变量切换作 A/B）。
- 处理分页/大画布：字段页或降采样覆盖整幅，正常 4K 不命中 `case 31` 内联；保留 `case 31` 作为兜底并测试嵌套组一致性。
- CPU `ctx::set_details_fields` / `build_field` 去 clone、去 RGBA，改单通道 O(N) 模糊；若仓库无 rayon 依赖则先按现有并行设施/单线程优化，不引入不必要依赖。
- 性能基准与统计：
  - `fields_built == 0` 拖滑杆；
  - 记录 `[field]` 分段时间并与阶段 0 基线对比；
  - 4K、1600×1000、CPU fallback 三组目标达标（见表）。

### 阶段 4：回归、文档与交付

- 跑完整测试门槛（见 §6）；生成本机 Release exe 供手动对比，不把旧版像素当回归期望。
- 更新 `docs/custom/PROJECT.md` 追加本改造记录；本计划文档状态改为已完成并记录实测数据。
- 不改 SSSP 格式；在 `DETAILS-ADJUSTMENT-PORT-PLAN.md` 增加“后续行为修订”链接，说明新版与 C3 像素不再逐字节一致的原因。

### 涉及文件清单（预计）

| 文件 | 改动 |
|---|---|
| `crates/compose/src/adjust/details.rs` | 归一化核、新亮度锐化/颜色重建、`DetailsBaseField`、单测 |
| `crates/compose/src/adjust.rs` | 导出新类型/函数（名称保持兼容） |
| `crates/compose/src/ctx.rs` / `render.rs` | 字段缓存拆分、按参数逐像素合成；去 clone/重复渲染 |
| `crates/gpu/src/compose.wgsl` | `details_blur` / `details_finish` 改亮度保色；字段 kernel 输出 `(Y, B_mu, B_c, B_s)`；`case 31/32` 共享新公式 |
| `crates/gpu/src/fields.rs` | 参数无关缓存、GPU 直渲染 backdrop、单通道字段、分页 |
| `crates/gpu/src/plan/types.rs` / `planner.rs` / `lower.rs` | `FieldKind::Details` 去参数；字段 op 传几何与半径；参数传主 pass |
| `crates/gpu/src/textures.rs` | 字段纹理格式/缓存大小适配 |
| `crates/gpu/tests/details_parity.rs` | 对拍新公式、缓存命中、分页/4K 路径 |
| `crates/compose/src/adjust/details.rs` 内单测 / 新增测试 | 颜色不变量、平坦区不变、核归一化、瓦片无关 |
| `docs/custom/PROJECT.md` | 记录实测与完成状态 |

不修改：`crates/doc/src/adjust.rs`、`crates/engine/src/adjust_params.rs`、`cmd*`、`crates/io/src/sssp.rs`、`adjust_map.rs`、`ui-egui` 编辑器与 i18n（参数与 SSSP 字段完全不变）。

---

## 6. 测试与验收标准

### 6.1 颜色与画面正确性

- **平坦区不变**：对多个纯色（含 `(0.8,0.4,0.2)`、高饱和、灰阶、高光/暗部），单独使用 `sharpness`、`clarity`、`structure`、`center`（不启用 `dehaze`）且归一化核下，输出与输入差 ≤ `1e-5`；默认 `clarity=15,structure=10` 不再出现约 4% 压暗。
- **色相/饱和度保持**：对未裁切测试色，改造前后 `H` 不变（角度误差 ≤ 0.5°）、HSV `S` 误差 ≤ 1%（主路径可实现几乎 0 误差）；三通道比例与输入一致（乘法增益路径）；有 `dehaze` 时亮度按公式移动但 H/S 仍保持。
- **锐化有效**：边缘测试图在 `sharpness=+100` 时边缘局部梯度/MTF 提高，无新增色边；平坦噪声图在门限下变化 ≤ 1/255；负值柔化；过冲限制防止明显白/黑边。
- **边界与 alpha**：透明像素保持原样，半透明像素原 alpha 不变；半透明模糊仍按黑参与但输出不做预乘错误；画布四角/边缘夹紧与现有一致。
- **路径一致**：CPU 整幅 vs CPU 瓦片（1/7/32/64/256）vs GPU 整幅/分页/chunk 跨边界，最大误差在既有测试容差内（`1/255 + 4*eps` 或更严）；CPU/GPU 使用同一归一化核与保色重建。
- **SSSP / PSD 回归**：`crates/io` 现有 `sssp::tests::`、`adjust_blend_roundtrip` 全绿；保存→打开参数逐项一致；C3 可读同结构；PSD 仍 no-block + 告警，不新增字段/警告。

### 6.2 性能验收

- 拖任意细节滑杆（同一下方内容）时 `stats.fields_built == 0`、无 CPU backdrop 重新合成、无整块纹理上传；主 pass 只读 1 个字段 texel/像素。
- 下方图层改变时 `fields_built == 1`，GPU 路径 `fields_cpu == 0`（有 GPU 时）。
- 4K 视口默认不进入 `case 31` 内联 51-tap；日志能证明字段页/快路径生效。
- 阶段 0 基线 vs 改造后记录表：字段构建、滑杆 tick、CPU fallback、4K 路径、内存峰值；达到 §4.5 目标或说明未达原因。
- 保持 `PHOTOCRAFT_STAGE_LOG` 与现有测试统计字段（`fields_built / fields_cpu / fields_px`）可用。

### 6.3 测试命令（计划阶段门禁）

- `cargo check --workspace`
- `cargo test -p photocraft-compose --lib adjust::`（含新 details 单测）
- `cargo test -p photocraft-io --lib sssp::tests::` 与 `cargo test -p photocraft-io --test it adjust_blend_roundtrip`
- `cargo test -p photocraft-engine --test details_adjustment`
- `cargo test -p photocraft-gpu --test details_parity`（含缓存命中/分页/对拍）
- 按仓库基线跑 release 编译与手动对照；`ui-egui` 无需改，沿用现有已知环境失败说明（缺 CJK 字体等与本改造无关）。

---

## 7. 风险与待确认项

1. **“结果使用现在的”的精确含义**：
   - 默认按“保留参数语义、对比方向与手感，不保留旧像素中的 1.2 压暗与色度副作用”执行；
   - 若要求“旧版/C3 像素级一致”同时又“不影响颜色”，两者不可同时满足。备选方案是内部调试环境变量 `PHOTOCRAFT_DETAILS_LEGACY=1` 复现旧公式（仅测试/对照用，不写 SSSP、不进 UI）；是否需要在计划确认时加入。
2. **是否所有五项都保色**：
   - 本文默认五项都走亮度通道并删除 `colorContrast`，这样才是真正“不影响颜色”；
   - 若只要求 `sharpness` 保色，而 `clarity/structure/dehaze` 仍保留旧 C3 的色度/压暗行为，则平坦区默认压暗 ~4% 和无颜色变化不能同时成立。建议全部统一为保色亮度路径。
3. **清晰度/结构模糊核**：
   - 默认第一阶段保留“归一化 17 点位置”确保局部反差手感最接近当前；性能快路径（降采样盒/高斯）需 A/B 与误差阈值确认后启用；
   - 若更看重画质而非严格当前响应，可直接把 17 点换成真高斯；本文建议先保守后快路径。
4. **跨应用观感差异**：SSSP 结构不变，但 C3 打开同一 `.sssp` 仍按旧公式渲染；PhotoCraft 新渲染更亮、更保色。这是有意修订，不是兼容性破损；确认可接受即可。
5. **并发工作区**：当前仓库有其它未提交的调整面板 UI 改动；实施时只碰本计划列出的细节相关文件，避免混入无关修改或提交。
6. **验收设备**：GPU 快路径需在用户本机 RTX 3080 Ti / Windows 上实测；CPU fallback 与无 GPU 路径同样跑一组基准，不只在有 GPU 的机器上验证。

---

## 8. 关键坑清单（实施时对照）

1. **归一化不要动局部坐标**：只把权重除以 1.2；17 点采样位置、`clarityRadius/structureRadius` 公式、`round` 半值远离零规则全部保持不变。
2. **锐化参数不再作用色度**：不要恢复 `sharpColorDetail` 对 RGB 的相加；否则又会色边/褪色。
3. **`center` 依赖 clarity 模糊**：只开 `center` 仍需构建或读取 clarity 模糊；`dehaze` 需要 clarity + structure 两路，保持 `needs_*`。
4. **颜色重建要处理暗部和色域**：不能用 `Y+1e-4` 导致近黑放大异常；不能逐通道硬 clamp 让高光变白；alpha 原样。
5. **字段键不能包含五滑杆参数**：否则拖滑杆依旧重建；修改后用 `fields_built == 0` 测试钉住。
6. **字段数据必须按画布夹紧**：不能按瓦片/条带夹紧，否则分页后出现接缝；CPU 滑动窗口的 f64 累加/边界夹紧与 GPU 一致。
7. **GPU 直渲染失败要完整回退**：后端不支持浮点目标、资源超限、嵌套组等用 CPU 新路径兜底，输出仍须通过 CPU/GPU 对拍。
8. **透明像素语义**：模糊时 alpha ≤ `1e-6` 按黑参与，输出像素 alpha ≤ 0 跳过保持原样，与现有测试一致。
9. **不要改 SSSP schema**：`details` 的五个字段、默认值、C3 `processingOrder` 刷新逻辑不动；新算法是渲染实现变更，不是文件格式变更。
10. **旧测试要按新语义更新**：旧详情单测中断言权重和 1.2、旧 `combine` 数值的测试必须显式改为归一化与保色期望，不能通过改容差掩盖旧偏差。

---

## 9. 实施记录（2026-12-24，已完成代码修改与验证）

按 §7 默认确认项（五项全走保色亮度路径、删除 `colorContrast`、核权重归一化到 1.0）落地：

- **算法（CPU `crates/compose/src/adjust/details.rs`）**
  - 17 点采样位置与 `clarityRadius` / `structureRadius` 公式不变，权重统一除以 1.2（`NORM`），平坦区 `detail = 0`。
  - 锐化改为**纯亮度高通**：微细节取亮度 3×3 二项式核（不再是 3 通道大核、不再做色度加减），`sharp_delta = soft_coring(Y - micro_luma, 0.004) * 0.55` 并限幅在 ±0.15；`soft_coring` 用 C1 连续二次膝部软门限，接近零的噪点平滑归零、无硬折线。
  - `clarity_detail = Y - clarity_blur`、`structure_detail = Y - structure_blur` 全部在亮度上计算，沿用原 `clarity*0.7 + dehaze*0.18`、`structure*0.95 + dehaze*0.24`、`center_strength` 与 `dehaze_lift` 系数，不含 `colorContrast`、不含色度偏移。
  - `restore_color`：按目标亮度与原亮度的比值 `k` 缩放 RGB，通道比例（色相与饱和度）不变；`k` 封顶 `1 / max(R,G,B)` 避免高光越界后被硬裁成白色；`base_luma <= 1e-4` 近黑像素改走加法并夹紧。输出 alpha 原样保留。
  - SSSP schema、五参数名/范围 `-100..100`、默认值、C3 `processingOrder` 刷新、UI 五滑杆与文案**均未改动**。
- **参数无关模糊场（CPU `ctx.rs` / GPU `plan/*`、`fields.rs`）**
  - `DetailsField`（`rect, canvas, micro, clarity, structure` 四条 f32 亮度通道）只依赖画布与模糊半径（`details_field_margin(canvas)`），与五个滑杆参数完全无关；`Field::apply(buf, p)` 可在同一模糊场上反复换参数计算。
  - CPU `set_details_fields` 建场去掉了 `params` 键依赖，像素计算改走 `f.apply(buf, &params)`；顺带消除了旧版在调参时重复模糊的问题（CPU 共享场在会话内按内容缓存）。
  - GPU `FieldKind::Details` 改为无参单元变体；`fs_details_field` 输出 `vec4(micro, clarity, structure, 1)`（RGBA32F），主通道 `case 32` 点读后调 `details_finish` 只做亮度合成与颜色缩放，拖滑杆时字段缓存命中、零场重建。
  - 为 Details 单独放宽字段上限至 `16 << 20` 像素（`details_field_fits`，不影响 LineArt 原有 4M 上限），4K 画布（3840×2160）也能走字段缓存路径而非每帧内联 17-tap。
- **性能实测口径（诚实边界）**
  - RTX 3080 Ti（Vulkan）1100×140 跨 1024 CHUNK 测试画布：12 组滑杆连续变化在普通合成器与 `texture_limit=128` 分页合成器上 `fields_built` **全部为 0**，缓存命中滑杆渲染平均约 **2.3 ms/次**；下方图层画一笔后正确触发 `fields_built = 1` 重建（约 3.4–3.6 ms）且与 CPU 一致。
  - 本 pass **未做** §4.2（GPU 直渲染 backdrop 替代 CPU `render(&below)` 上传）和 §4.3（降采样金字塔模糊快路径）：字段只在下方图层变动时构建，滑杆拖动的模糊重建已彻底消除；这两项保留为后续“下方图层频繁变动/大笔刷涂抹时”的可选优化。
  - 17 点位置与半径公式保留，因此大半径模糊在下方图层变动时仍需一次全场 17-tap（与画质优先取舍一致）。
- **已知边界（与本次目标无关）**
  - 嵌套在组内的 Details 没有根级字段缓存：CPU 回退仍按当前瓦片 `buf.rect` 内联模糊（`details_in_canvas`），GPU 回退走 `case 31` 内联路径。本次对拍验证覆盖根级 Details（C3 移植的主要使用路径），未改动组内瓦片合成的通用机制。
  - 高对比棋盘测试图在多个局部对比度滑杆同时正向拉满时，暗块亮度增量叠加可能触到 `target_luma.clamp(0, 1)` 下界（局部对比增强的固有暗部压缩），普通照片参数范围内不会整体偏灰或偏色。
- **测试与对拍**
  - `cargo test -p photocraft-compose --lib details`：10 passed（含平坦色默认/五参数拉满不变色、通道比例与色相保持、核归一化、soft_coring 连续与阈值、restore_color 高光不裁白、Field 复用与整画布参考一致、子矩形 halo 应用与整画布一致、透明像素 alpha 不变）。
  - `cargo test -p photocraft-gpu --test details_parity`：1 passed（1100×140、跨 chunk + 分页 `texture_limit=128` 对拍容差 `1/255 + 4*EPSILON`，12 组滑杆变化 `comp` 与 `paged` 均 `fields_built == 0` 且 CPU/GPU 像素一致，下方图层改动触发重建且一致）。
  - 回归：`cargo test -p photocraft-compose --lib adjust::`、`cargo test -p photocraft-engine --test details_adjustment`（2 passed）、`cargo test -p photocraft-io --lib sssp::tests::`（34 passed / 1 ignored）、`cargo test -p photocraft-io --test it adjust_blend_roundtrip`（4 passed）。