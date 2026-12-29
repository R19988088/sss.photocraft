# PhotoCraft 调整层合并 GPU Pass 优化分析

日期：2026-12-28  
范围：分析 GrazySAI 的“单 GPU pass 调整栈”与 PhotoCraft 当前 GPU 合成路径的差异，评估在 PhotoCraft 中合并调整层 Pass 的可行性与性能收益。本文件只做方案设计，不修改代码。

---

## 1. 结论摘要

**可以合并，而且对“连续多个调整层”的调色/滤镜预览有大幅收益，但不建议一步做成 GrazySAI 那种全图层+全调整混合的单 shader。**

建议按两阶段推进：

1. **Phase 1（优先）：合并连续调整层为一条 `AdjustChain` 路径。**
   把当前每个调整层的 `Adjust` + `AdjMix` + `Lerp(F_QUANT)` 三个全屏 Pass 合并成 **1 个 Pass**，一次读入背景、在片元内顺序执行多级调整/混合/量化、一次写出。
   - 单调整层：Pass 数 `3 → 1`，RGBA32F 中间纹理带宽约降 `3.5×`，实际墙钟时间预计 **2.0–3.0×**（点状滤镜、内存受限场景）。
   - 3 个连续调整层：Pass 数 `9 → 1`，带宽约降 `10.5×`，预计 **5–8×**。
   - 5 个连续调整层：Pass 数 `15 → 1`，带宽约降 `17.5×`，预计 **8–12×**。
   - 计算密集/邻域采样型滤镜（ChromA、未命中字段的 Details/LineArt 等）收益递减，通常 **1.2–2.0×**，主要来自省掉 AdjMix/Quant 的中间纹理往返。

2. **Phase 2（后续按测量决定）：把 `AdjustChain` 再和相邻普通图层 `LayerBatch` 融合**，逼近 GrazySAI `gpu_live` 的单片元栈循环。收益为额外 **1.2–2.0×**，但涉及逐层贴图绑定、分页表面、蒙版、效果、剪贴与缓存检查点，复杂度显著高于 Phase 1。

结论：**值得做 Phase 1，且不是“小修小补”——N 层连续调整时上限接近 3N 倍中间带宽缩减。** 但不能把理论带宽倍数当作实际倍数，最终必须以本机 `GpuTimer` 实测为准。

**绝对红线（本轮新增分析）**：调整链融合是“性能加速路径”，不是功能路径。任何融合条件不满足、资源不够、驱动/shader 不支持或可选 pipeline 编译失败时，**只能退回 PhotoCraft 现有 GPU 多 Pass 路径；绝不允许因此把文档或整个会话切到 CPU 渲染**。具体回退状态与防护见第 3.4 节。

---

## 2. GrazySAI 现状核对

需要先纠正一个前提：GrazySAI 并不是所有调整都无条件塞进同一个 shader。

### 2.1 GrazySAI 确实有“单 Pass 调整栈”

活预览主路径在 `GrazySAI/source/GrazySAI-src/crates/paint-app/src/gpu_live.rs`：

- `fs` 片元 shader 调用 `shade_paper(...)`，在一个 Pass 内遍历 `entries` / `job` 栈；
- `build_padded` 和 `build_details_luma` 里同样按顺序循环栈条目，原地执行：
  - `kind == 3`：图层合成 `composite(...)`
  - `kind == 1`：`apply_cmyk_fx`
  - `kind == 2`：`apply_halftone_fx`
  - `kind == 4`：`apply_curves`
  - `kind == 5`：`apply_bc`
  - `kind == 6`：`apply_point_fx`
- 即：图层栈 + 点状调整（Brightness/Contrast、Curves、Levels、Hue/Saturation、GradientMap、ColorBalance、Invert、Posterize、Threshold、BrightnessContrast）+ CMYK/半调 在一个片元着色器内流水完成，中间结果留在寄存器，不落显存。
- Details/LineArt 的邻域字段先由独立 compute pass 生成（`compute_field` / `compute_details_field`），主 Pass 只读取缓存字段；所以它们也能加入单 Pass 栈。

### 2.2 GrazySAI 也不是完全单 Pass

- `gpu_live.rs` 的 `stack_needs_chain()`：只要栈里出现 `Chroma`，或 `Details/Chroma/LineArt` 数量超过 1 个，就走多 Pass `chain` 路径。
- `gpu_composite.rs` 的整图/整瓦片合成 Pass 只内联支持 `Brightness` 与 `Curves` 两个特殊条目；遇到 `Cmyk/Halftone/LineArt/Details/Chroma/Point` 会直接 `return None` 退回 CPU 路径。
- 也就是说，GrazySAI 的真实模型是：
  - 能放进一个片元 shader 的点状/可缓存字段类调整 → 单 Pass 栈循环；
  - 需要额外空间采样、无法在单 Pass 内安全处理的（色散、多个邻域滤镜）→ 独立字段 Pass 或链式多 Pass。

### 2.3 PhotoCraft 的差异

PhotoCraft 的 GPU 合成路径（`crates/gpu`）：

- `gpu/src/plan/planner.rs`：每个调整层规划为：
  - `Kernel::Adjust` 或 `Kernel::AdjustNear`（输出调整结果到临时 Slot）
  - `Kernel::AdjMix`（读原背景 + 调整结果，按混合模式/不透明度/蒙版混回）
  - 整数位深文档再追加 `Kernel::Lerp` + `F_QUANT`（按文档深度量化）
- 普通图层已有 `LayerBatch` / `LayerBatchNormal`（`batch.rs`）合并连续图层，但**调整层完全没合并**。
- 缓存机制完整：`fields.rs` 已为 Details/LineArt 建字段，`prefix`/`suffix`/检查点缓存按 Pass 边界恢复；合并时必须保持这些边界语义。
- 累加纹理格式默认为 `Rgba32Float`（`ACC_FORMAT`，16 B/像素，仅不支持可渲染时降到 `Rgba16Float`）；按 1024×1024 chunk 逐块执行（`CHUNK = 1024`），每块一个 RGBA32F 中间 Slot 约 16 MB。
- 当前 24 MP（6000×4000）文档：一张整幅 RGBA32F 纹理 384 MB；一个调整层的 3 个 Pass 约 2.69 GB 纹理读写流量（见第 4 节）。

---

## 3. 优化方案

### 3.1 Phase 1：`Kernel::AdjustChain` 合并连续调整层

#### 3.1.1 目标形态

把连续、可融合的调整层规划为一个 `Kernel::AdjustChain` Pass：

```
输入：Slot A（进入链前的背景，只读）
片元内：c = textureLoad(A, p)
for stage in stages:
    adjusted = apply_adjust(stage.adjust_kind, c, stage.params, stage.lut/field)  // 与 fs_adjust 同一段 WGSL 函数
    c = adj_mix(stage.mode, c, adjusted, stage.opacity, stage.fill, stage.mask)
    if stage.quantize != 0:
        c = floor(c * stage.quantize + 0.5) / stage.quantize
写回：Slot D（链最后一层的输出）
```

- 每个阶段保留 PhotoCraft 现有 `fs_adjust` / `fs_adjmix` / `fs_lerp(F_QUANT)` 的数学顺序和舍入位置，**逐字节等价**。
- 链内多个阶段共享一次背景读取和一次最终写出；中间 `c` 始终在寄存器中。

#### 3.1.2 如何接入 Planner

建议新增但不破坏现有路径：

- `Kernel::AdjustChain`（`plan/types.rs`）与独立 WGSL 模块 `fs_adjust_chain`（不得并入核心 `compose.wgsl` 一起编译，见 3.4 节）。
- Planner 在 `stack_inner()` 扫描连续可见调整层：
  - 遇到第一个可融合调整层开始收集；
  - 下一层仍是 `LayerContent::Adjustment` 且满足 eligibility，则并入同一链；
  - 遇到普通图层、组、剪贴层、不可融合调整、检查点边界不兼容等，结束当前链；
  - **只有 `Compositor` 传入 `chain_available == true` 时才尝试造链**；`try_build_adjust_chain()` 返回 `Option`，任何条件不满足都继续逐层旧 GPU 规划（详见 3.4.2）。
- 每个 Stage 放入共享存储缓冲（类似现有 `Pass` 参数的批量版）：
  - `adjust_kind: i32`
  - `params: [vec4<f32>; 4]`
  - `mode: u32`, `opacity: f32`, `fill: f32`
  - `flags: u32`（是否有掩码、是否量化、是否 Blend If 等）
  - `lut_offset / lut_len`（LUT 放进统一 storage buffer；无 LUT 为 0）
  - `field_slot`（Phase 2 字段类调整使用）
- 固定上限 `MAX_CHAIN_STAGES`（建议 8 或 16），超过则分段为多条链；避免单个 WGSL 循环过大、驱动编译时间爆掉。
- 如果链只有 1 个 Stage 且无收益（例如邻域 `AdjustNear`），仍走旧两/三 Pass 路径，避免无意义改动。

#### 3.1.3 第一阶段可融合范围（建议严格白名单）

**v1 必须满足**：

- 可见、非剪贴（`clipped == false`）、非组内特殊隔离边界；
- `adjustment_on_gpu(adj, mode)` 为真（CMYK/Lab 走 CPU 的保持原路径）；
- Kernel 为 `Kernel::Adjust`（纯点状，不采样邻域）；
- 无 `AdjustNear`（色散、未命中字段的 Details/LineArt 不进入 v1）；
- 无可选通道限制（`channel_weights`）、Blend If（`blend_if_active`）；
- 无蒙版（`mask_use == None`）——v1 可先排除掩码；若产品要求常见带蒙版调色，第二阶段优先补；
- 调整类型可被点状 shader 直接表达：Invert、Brightness/Contrast、Levels、Curves、Exposure、Vibrance、Hue/Saturation、ColorBalance、BlackWhite、PhotoFilter、ChannelMixer、GradientMap、SelectiveColor、Posterize、Threshold、ColorLookup 等（与现有 `fs_adjust` 的 case 对齐）；
- 不触发 `Unsupported`（例如 GradientMap 的非法 stop 检查提前拒绝）。

**v2 扩展**：

- 蒙版（mask texture array / 逐 Stage 绑定的掩码表面；注意 max sampled textures 限制，必要时限制带掩码链长度）；
- `AdjMix` 的 Dissolve、special fill、Opacity/Fill；
- 每个 Stage 后的 `F_QUANT`（整数深度）；
- 字段已缓存的 Details / LineArt 点状变体（现有 `case 32` / `case 29`），前提是 `field_tex` 可进入链绑定；
- Halftone / CMYK ScreenPrint / ChromaticAberration 若已在 `fs_adjust` 中实现且为点状，需逐个确认是否依赖邻域或外部屏幕参数；依赖邻域/多纹理的继续留在链外。

#### 3.1.4 LUT 与字段绑定

当前每个 Pass 的 LUT 是 `p.lut: Option<Vec<...>>`，由 `lut_texture()` 建独立 texture。链化后会有两种做法：

- **推荐：storage buffer 打包 LUT 行**。把链内所有 LUT 连续写入一个 `array<u32>`，Stage 记录 offset/len。现有 WGSL 的 LUT 查表是整数索引，改成 storage buffer 索引几乎零成本，且不受 sampled-texture 数量限制。
- **硬限制**：链内 LUT 总大小与 Stage 数必须设上限（先建议 Stage ≤ 8、LUT 总字节 ≤ 2 MB 或按设备 `max_storage_buffer_binding_size` 取较小值），超限只断链回退旧 GPU 多 Pass，不报 `Unsupported`；缓冲按计划缓存/复用，不每帧新建（见 3.4.3 #5）。
- 字段纹理（Details/LineArt 的 R32Float field）数量少，可用 `texture_2d` 数组或在 Phase 2 增加独立绑定槽；v1 先不支持字段调整。

#### 3.1.5 量化与像素精确性

`crates/gpu/src/plan/planner.rs` 在整数文档中会在每个调整层后生成 `Lerp(F_QUANT)`，公式：

```wgsl
floor(a * op.p0.x + 0.5) / op.p0.x
```

融合后必须保持：

1. 每个 Stage 的 `AdjMix` 结果先按原 `fs_adjmix` 公式得到；
2. 若该 Stage 对应文档有 `adjustment_quantum`，立即对 `c` 做同一 `floor(...)`；
3. 再送入下一 Stage 的 `apply_adjust`，不得延后到链尾。

这样每个中间结果的半步舍入与旧路径一致，U8/U16/F32 都能逐字节/逐值对齐。

---

### 3.2 Phase 2：图层与调整栈混合 Pass（可选）

GrazySAI 的 `gpu_live` 能在一个 shader 内同时循环图层和调整，是因为它用 64×64 瓦片图集 + entries 表：

- 图层块通过 `textureLoad(atlas, ..., slot)` 从 atlas 取；
- entries 表同时包含图层条目和调整条目；
- 图层混合与调整按栈顺序在循环内执行。

PhotoCraft 要完全对齐，需要改变图层表面的绑定架构：

- 当前 `Compositor` 按页（`PAGE=2048`）管理 resident 图层，逐 Pass 绑定独立 `bg1[i]`；
- 要在一个 shader 内访问变长图层集合，要么：
  - 限制链内最多绑定 K 个图层纹理（如 8/16 个 sampled texture），超出回退多 Pass；
  - 要么建立类似 GrazySAI 的图层 atlas + storage buffer 条目表，改动面很大（涉及 paging、上传、缓存、eviction）。
- 而且普通图层已有 `LayerBatch` 合并，真实收益主要是“图层 + 紧邻调整 + 蒙版”组合的额外 Pass 省耗，预计额外 **1.2–2.0×**，不如 Phase 1 的 2–10× 确定。

**建议：Phase 2 只做“小栈融合”原型：**

- 当连续区域是 `[普通图层 1..K + 调整层 1..M]` 且总条目数 ≤ K（例如 8），且无组/效果/剪贴/复杂蒙版时，用 `fs_stack_batch` 单 Pass 读最多 K 个图层纹理 + 调整 Stage，完成整个区域。
- 超出白名单/绑定数立即退回 Phase 1 的 `AdjustChain` + `LayerBatch`。

### 3.3 Phase 3：缓存与交互优化（与融合配合）

- `prefix`/`suffix` 缓存以 Pass 边界为恢复点；`AdjustChain` 作为一个原子 Pass，链内不设检查点。链的边界天然是检查点候选。
- 滑块拖动时，若只改链内某个调整参数，整个链本来就会重绘当前绘制区域；融合后重绘成本下降直接反映到拖动帧率。
- Details/LineArt 的字段缓存已有 `fields_built == 0` 复用逻辑，Phase 1 不破坏即可；Phase 2 字段入链后仍应保留“字段只在下方内容改变时重建”的行为。
- 记录 `Stats` 新字段：`adjust_chains`、`adjust_stages_fused`、`passes_saved`，用于基准和回归判断。

---

### 3.4 防止回退 CPU 的状态分析与硬约束（必须满足）

PhotoCraft 已有完整的 CPU 回退机制，这对兼容性很好，但对“加速路径”是风险：**一次回退不仅丢性能，还可能在整次会话/持久 memo 里停留在 CPU**。必须先看清所有会导致 CPU 的状态，再给调整链加隔离。

#### 3.4.1 现有 CPU 回退入口（代码事实）

`crates/ui-egui/src/render_path.rs` 的 `CpuReason` 是文档离开 GPU 的统一记录点：

| CpuReason | 触发来源 | 调整链是否会新增/放大 | 要求 |
|---|---|---|---|
| `Unsupported(String)` | `plan_region()` 返回 `Unsupported`；`encode()`/`Compositor::render*` 对当前文档返回 `Unsupported`（Advanced Blending、CMYK/Lab 调整、嵌套过深、native CMYK fill、coil 等） | **高风险**：链规划/编码若遗漏某个 Kernel/资源检查，一旦 Err，整份文档的当前刷新直接走 CPU | 链相关失败**一律返回 `None` 并回退旧 GPU 多 Pass**，绝不能转成 `Unsupported` |
| `CompositorBuild(String)` | `Compositor::try_new_*` 中任意一个核心 pipeline 构建失败（`setup.rs` 的 `first_error` 捕获） | **高风险**：若把 `fs_adjust_chain` 放进同一个 WGSL 模块或 `Kit::DRAWN` 一起构建，链 shader 编译/验证失败会让整个 compositor 构建失败 | 链 shader 独立 WGSL 模块；可选 pipeline 单独 error scope 构建；失败只禁用链 |
| `CompositorBuilding` | compositor 正在后台构建，构建期间整窗暂用 CPU 画布 | 若链 shader 编译很慢（DX12 FXC / Metal），会延长启动 CPU 时间；严重时用户以为退回 CPU | 链 pipeline 不阻塞核心 compositor 首次可用；激活前再后台构建/预热 |
| `GpuError(String)` | 未捕获的 GPU error（OOM、validation、internal） | **高风险**：链 shader 动态索引越界、storage buffer size 不足、绑定不一致、OOM，会触发设备 error scope / 故障标志 | 启用前自检 + 严格边界/对齐/容量检查 + 小 buffer 复用 + 失败只禁链 |
| `DeviceLost(String)` | GPU 设备丢失/TDR/驱动 reset | **高风险**：过长/过重单 shader 可能触发 Windows TDR；之后会话回退 CPU，OOM 仅自动重试有限次数 | 限制 `MAX_CHAIN_STAGES` 与复杂度预算；重滤镜不融合；每 chunk 正常 flush；必要时细分链 |
| `LayerMemory { needed, budget }` / `DisplayMemory { .. }` | 图层页或显示纹理超 GPU 内存预算，整文档刷新走 CPU | 间接风险：链新增 LUT/stage 缓冲若不计预算或重复分配，可能把原本能跑 GPU 的文档推过预算；反向地，链减少临时 Slot 应降低峰值占用 | 链资源复用现有 arena/预算并设上限；不得比旧路径多出未计费显存；验证 Slot 峰值不增加 |
| `AdjustPreview(String)` | 调整对话框预览走 CPU proxy（滤镜没有 GPU kernel 等，`#7487`） | 无关/可能被误伤：融合本身不应让原本 GPU 预览的调整变成 CPU proxy | 保持原预览路由；链只作用于文档合成，不改变 dialog preview 判定 |
| `SoftwareAdapter` / `CpuMode` / `ViewTransform` | 启动即软件适配器、用户选 CPU/`--safe-gpu`、镜像翻转视图 | 非链导致；但基准测试若落在软件适配器上会得到假数据 | 验收日志必须确认硬件适配器 + `renderPath == null`，不把软件/CpuMode 当作链回退 |

另外两个持久化/生命周期风险：

- `gpu_memo` 会把确定的 Shader 编译失败记入磁盘 memo，下次启动 `start_compositor_inner()` 直接复用失败记录、不构建 compositor，导致**跨会话持续 CPU**，直到用户点 Retry GPU 或设 `PHOTOCRAFT_GPU_REBUILD=1`。因此链的错误**不得进入**核心 `BuildFailure`/memo 路径；只有核心 shader 编译错误才能走现有 memo。
- 现有 GPU 故障恢复：`gpu_status.rs` 对非 lost 的 OOM 会尝试自动重建 GPU canvas（`OOM_AUTO_RETRIES` 次），超过后回退 CPU；validation/lost 则直接回退。链的低级错误一旦送入该路径，代价极高，所以必须在上线前拦截，而不是依赖事后恢复。

#### 3.4.2 回退层级：首选“旧 GPU 多 Pass”，禁止“回退 CPU”

调整链涉及的所有决策按以下优先级处理：

```
能融合且资源足够 → 单个 AdjustChain GPU Pass（新路径）
        ↓ 任一条件不满足 / 可选 pipeline 不可用 / 自检失败
沿用现有 GPU 计划：Adjust + AdjMix (+ Lerp F_QUANT) 多 Pass
        ↓ 只有旧路径本来就 Unsupported（与链无关）
才是 PhotoCraft 既有 CPU 逻辑（不得比改动前更容易触发）
```

即：

1. **规划阶段**：`try_build_adjust_chain()` 返回 `Option<Chain>`，而不是 `Result<_, Unsupported>`。eligible 不满足、LUT 超限、stage 超限、绑定数不足、字段未准备好、文档 depth/模式不支持链等，全部 `None`，调用方继续逐层执行旧规划（同一份 GPU plan）。
2. **能力门控**：只有当 compositor 报告 `adjust_chain_available == true` 时 planner 才生成 `Kernel::AdjustChain`。planner 对外公开的 `plan()`/`plan_region()` 默认策略必须保守（默认关闭 chain 或沿用旧路径），只有实际持有可选链 pipeline 的 `Compositor` 路径传入 capability=true，避免测试/导出/其他调用点拿到 `AdjustChain` 却没有 pipeline 绑定导致编码 Err。
3. **编码阶段防御**：即便出现 `Kernel::AdjustChain` 但链资源/绑定缺失（理论不应发生），应把问题视为内部 bug，`debug_assert`/回归测试拦截；发布版也不应把 `Unsupported` 返回给文档渲染层触发 CPU，宁可设计成 planner 永不生成，而不是运行时补救。
4. **禁止扩大现有 Unsupported 集合**：`adjustment_on_gpu`、`adjustment_program`、CMYK/Lab、Advanced Blending、effects 支持列表等现有 CPU 判定保持原样；链逻辑不得新增任何 `Unsupported("... chain ...")` 文案。

#### 3.4.3 链引入的 CPU 回退风险清单与对策

| # | 风险状态 | 具体触发 | 后果 | 必须做的防护 |
|---:|---|---|---|---|
| 1 | **核心 pipeline 构建被链 shader 拖垮** | `fs_adjust_chain` 放进 `compose.wgsl` 或 `Kit::DRAWN` 同步构建；Naga/FXC/Metal 对某段代码或动态索引报错/超时 | `Compositor::try_new_*` 返回 `Err(Unsupported)` → `CompositorBuild` → 整窗 CPU；还可能写 memo 永久 CPU | 链 shader 独立 WGSL 文件/模块；可选 pipeline 用独立 `push_error_scope` 构建；失败仅 `chain_available=false` + 一次日志；不进入 `BuildFailure`/`gpu_memo`；绝不修改核心 `compose.wgsl` 的公共函数导致原有 pipeline 重编译失败 |
| 2 | **链 pipeline 编译慢拖延启动** | 动态循环 + 全部调整 case 全塞进一个 shader，FXC 编译数秒到数十秒 | 启动期间 `CompositorBuilding` 用 CPU 更久，或 Retry 卡顿 | 先完成并激活核心 compositor，再后台构建可选链 pipeline；实测编译时间设预算（例如 DX12 单机启动增量 ≤20%，否则拆分/关闭）；按后端/适配器 capability 控制 |
| 3 | **设备能力/限额不足仍硬上** | 设备无 fragment storage buffer、`max_storage_buffers_per_shader_stage==0`、storage binding 大小不足、bind group 数不足、uniform/storage 对齐不符 | 创建 bind group/pipeline 时 validation error，可能污染设备健康或 create 失败 | 启动时读取 `device.limits()`/`downlevel_flags` 做能力位检查（fragment storage、storage buffer binding size、max bind groups、max sampled textures）；不满足直接 `chain_available=false`；v1 优先用 storage buffer 承载 LUT/stage，避开 uniform buffer 大小限制；结构体显式 padding 对齐 16 字节 |
| 4 | **计划阶段返回 Unsupported** | chain LUT 总大小超限、stage 数超限、遇到 `AdjustNear`/字段/剪贴/蒙版时误走 Err、链扫描过度嵌套 | 当前文档刷新切 CPU，且 `perf.gpu_fallback` 记录 Unsupported | `Option` 降级；白名单外直接不融合；在 chain 尝试前把所有失败条件前置成布尔判断；绝不能为链新增 `Unsupported` |
| 5 | **LUT/stage 缓冲超显存或 OOM** | 每个 Stage 复制大 ColorLookup LUT；每帧新建/丢弃 buffer；未计入 GPU 预算；大量文档/多视图同时存在 | `GpuError(Out of memory)`，OOM 自动重试次数用尽后 CPU；或触发原 `LayerMemory/DisplayMemory` | 设硬上限（例如链内 LUT 总字节 ≤ N MB、Stage ≤ 8/16，超限断链走旧路径）；LUT 复用现有缓存/缓冲池，不每帧新建；资源大小计入预算/上限检查；优先用 `try_reserve`/预算判断后创建，创建时套 error scope 失败仅禁链；注意链只应减少临时 Slot |
| 6 | **shader 运行期 validation（越界/绑定）** | 动态 stage 循环索引 storage buffer、`textureLoad` 越界、零长度/对齐错误、Stage 数与 buffer 不一致、LUT offset 溢出 | 未捕获 GPU error → `GpuError`/DeviceLost → 回退 CPU | Stage 缓冲按固定 stride 分配且至少 1 项占位；shader 内用 `min(stage_index, count-1)` 或让 bind group 最小尺寸满足 bounds；所有 offset 用 `u32` 检查溢出；**启用前自检**：在 16×16 小纹理上以代表性 Stage 组合跑一次链 pipeline，套 Validation error scope + 等待完成，成功才把 `chain_available=true` |
| 7 | **GPU TDR/超时（长链重 shader）** | 8 个重滤镜（即使只是点状）叠在一个片元 shader，寄存器溢出、占用率骤降、单 chunk 执行过久；慢核显更明显 | 设备丢失（Windows TDR）→ 整个会话 CPU；Metal/驱动重置 | 设复杂度预算：只融合点状轻量调整；重算子/多纹理采样/大 LUT 降级旧路径；限制 `MAX_CHAIN_STAGES`（先 8）；按像素/Stage 估算成本，超阈值自动分段；保持现有每 chunk 提交/flush 节奏；在低端 GPU 上实测单 chunk 时间并设安全系数 |
| 8 | **字段/邻域语义遗漏** | 误把 `AdjustNear`（色散、未命中字段的 Details/LineArt）纳入链，或链规划遗漏 `fields` 依赖 | 不是 CPU 回退但会绑定/编码失败或画面错误；错误异常可能进一步触发 `Unsupported` | Phase 1 明确排除 `AdjustNear` 及所有字段依赖；只允许 `Kernel::Adjust`；Phase 2 引入字段时复用现有 `FieldSpec` 汇总并在绑定缺失时回退旧路径，不能 Err |
| 9 | **缓存/检查点/统计代码不认新 Kernel** | `suffix.rs` 的 match、`batch.rs` 的 `batch_kernel`、`Kit::DRAWN`、`Pass::entry`、prefetch/cache signature、stats 等遗漏 `AdjustChain`，导致 assert/返回 unsupported/missing pipeline | 规划或编码 panic/Err，可能被上层捕获并走 CPU | 增加新 Kernel 时全量更新并编译器穷举检查；编写“单层/多层调整 + 上方缓存 + 草稿恢复”测试；保持 `DRAWN` 与可选 pipeline 分离，pipeline 查找不得 `unwrap` |
| 10 | **A/B 开关或单文档隔离缺失** | 某驱动/某组调色组合确定崩溃/报错，但线上无法关闭；崩溃后下次启动记忆失败导致持久 CPU | 用户机器永久 CPU/闪退 | 提供 `PHOTOCRAFT_DISABLE_ADJUST_CHAIN=1`（启动/运行期生效）与内部测试开关；可选链失败只禁用链，不影响核心 compositor；链失败日志含后端、适配器、stage 数、调整类型以便定位；不要写入核心 `gpu_memo` 失败记录 |
| 11 | **16/32-bit readback / CPU 导出路径被混淆** | `readback.rs` 明确 16/32 位 float 文档走 CPU（现有设计），与链无关 | 如果验收/日志只看“是否 CPU”会误判链失败；反之如果为规避 readback 改合成路径可能扩大范围 | 明确区分“合成路径 CPU 回退”和“既有导出/readback CPU 路径”；本轮只改合成，不动 readback 语义；验收同时检查 `renderPath`/`cpuReason` |
| 12 | **基准/测试环境假回退** | 测试机用软件适配器、`--safe-gpu`、设置 `performance.gpuBackend=cpu`，或启动时 compositor 还在 background build | 测出 CPU 性能或把 `CompositorBuilding` 误判为融合失败 | 基准/自动化断言前置条件：硬件适配器、非 CpuMode/SoftwareAdapter、等待 compositor ready、`perf.gpu_fallback == null`；否则测试直接失败/重跑 |

#### 3.4.4 运行时保护流程（建议实现顺序）

1. **启动核心 compositor（保持现状）**：`Kit` 的 28 个核心 pipeline 完全按旧流程构建，达到 `gpu` 可用状态；任何改动不得让核心 pipeline 与链 shader 共命运。
2. **能力探测**：检查设备 limits/downlevel flags 与后端；不满足则 `adjust_chain_available = false`。
3. **后台可选构建**：独立 WGSL 模块 + 独立 error scope 构建 `AdjustChain` pipeline（每种 `acc_format` 各一个）；构建失败/超时仅记录警告并保持不可用；不触碰全局 error scope、不写 `gpu_memo`。
4. **启用前自检**：用代表性 stage 组合在 16×16 离屏目标执行一次链 Pass，套 Validation error scope 并 `poll` 等待；验证输出缓冲/纹理分配成功、无 validation error 后，才将 `chain_available` 置真；自检失败丢弃 pipeline 与临时资源，回退旧 GPU 路径。
5. **规划/执行**：planner 只在 `chain_available` 为真时尝试造链；`try_build_adjust_chain` 返回 `Option`；链缓冲≥1 Stage、有上限、从缓存/预算取用；任何条件不满足继续旧 GPU `Adjust+AdjMix+Lerp` 多 Pass。
6. **旁路开关**：`PHOTOCRAFT_DISABLE_ADJUST_CHAIN=1` 可在启动/运行期强制走旧 GPU 多 Pass，用于问题定位与性能对照；不改变用户普通 GPU/CPU 偏好。

#### 3.4.5 禁用的“伪安全”做法

以下做法看起来有兜底，实际会把整个文档/会话推向 CPU，必须禁止：

- ❌ 把 `fs_adjust_chain` 加进 `compose.wgsl` 直接随 `Kit::DRAWN` 一起构建，失败就依赖 `Compositor::try_new` 返回错误走 CPU。
- ❌ 链构建/绑定检查失败时 `return Err(Unsupported("adjust chain ..."))`，让 planner/encode 的错误进入文档 `CpuReason::Unsupported`。
- ❌ 为了省事把 `AdjustChain` 首版做成“只在硬件支持存储缓冲时启用，否则让文档 fallback CPU”——不支持时应 `chain_available=false`，旧 GPU 多 Pass 仍可用。
- ❌ 依赖设备丢失后 `OOM_AUTO_RETRIES` 自动恢复或用户点 Retry GPU 来兜底链 shader 的越界/编译错误；这些不是可接受的恢复策略。
- ❌ 在每次 plan/刷新时重新创建链 storage buffer/texture，造成分配抖动和显存峰值。
- ❌ 只测 `compositor.try_new()` 成功就认为安全：还要测真正提交链 Pass 后的 error scope 自检 + 多后端运行测试。

---

## 4. 性能收益估算

### 4.1 中间纹理流量模型

PhotoCraft 默认 `ACC_FORMAT = Rgba32Float`，每像素 16 B；24 MP（6000×4000）整幅纹理：

```
384 MB / texture
```

当前每个调整层（整数文档，默认有量化 Pass）：

| Pass | 读 | 写 | 每 Pass 流量（24 MP） |
|---|---:|---:|---:|
| Adjust | A: 384 MB | tmp: 384 MB | 768 MB |
| AdjMix | A + tmp: 768 MB | out: 384 MB | 1152 MB |
| Lerp(F_QUANT) | out: 384 MB | out: 384 MB | 768 MB |
| **合计** | | | **2688 MB ≈ 2.69 GB** |

融合为 `AdjustChain` 后（N 个连续 Stage 共用一次读写）：

| 项目 | 流量（24 MP） |
|---|---:|
| 读链输入 A | 384 MB |
| 写链输出 | 384 MB |
| **合计** | **768 MB** |

理论中间带宽缩减：

| 连续调整层数 N | 原流量 | 融合后 | 流量倍数 | 原 Pass 数 → 融合 Pass 数 |
|---:|---:|---:|---:|---:|
| 1 | 2.69 GB | 0.77 GB | **3.5×** | 3 → 1 |
| 3 | 8.06 GB | 0.77 GB | **10.5×** | 9 → 1 |
| 5 | 13.44 GB | 0.77 GB | **17.5×** | 15 → 1 |
| 8 | 21.50 GB | 0.77 GB | **28.0×** | 24 → 1 |

> 说明：若设备只能用 `Rgba16Float`，绝对字节数减半，但**倍数关系不变**；chunk（1024²）机制下中间纹理为 16 MB/块，显卡 L2 大小不同会改变实际命中率，所以墙钟时间不会严格等于带宽倍数。

### 4.2 实际墙钟时间预估（需实测校准）

按“内存带宽受限 → 接近流量反比；计算受限 → 接近计算量反比”的保守区间估计：

| 场景 | 流量缩减 | 预计实际提速 | 说明 |
|---|---:|---:|---|
| 1 个点状调整层（Levels/Curves/HueSat 等） | 3.5× | **2.0–3.0×** | 还会被 shader ALU、渲染开销、显示合成摊薄 |
| 3 个连续点状调整层 | 10.5× | **5–8×** | 典型“调色叠加”栈，收益最大 |
| 5 个连续点状调整层 | 17.5× | **8–12×** | 仍要支付每像素更多 ALU |
| 1 个 C3 计算密集滤镜（Details/LineArt/Halftone/CMYK 等） | 3.5× | **1.2–2.0×** | 多半是 shader ALU/字段采样受限，不是纯带宽 |
| 多个 C3 滤镜连续栈 | 10.5×+ | **1.5–3×** | `AdjustNear`/邻域类 v1 不融合；若字段已缓存且点状化后可入链，收益上升 |
| 仅改 UI/非融合路径 | — | 应保持 **±3% 内无回退** | 回退路径不能因为 plan 扫描增加明显开销 |

### 4.3 典型硬件直觉（不作验收标准）

- 独显（例如 300–800 GB/s 显存带宽）：单层省 2–3× 明显但绝对值可能是几毫秒；3–5 层栈会从“每拖一次滑块几十 ms”降到十几 ms 级别，交互收益明显。
- 核显/共享内存（50–100 GB/s 实际带宽）：RGBA32F 中间纹理吞吐瓶颈更重，Phase 1 收益更明显，甚至可到 3–5× 单层、8–10× 多层。
- 若未来能在不改像素语义前提下把中间累加纹理从 Rgba32Float 改为局部 Rgba16Float，可再降一半带宽，但这与当前“阈值类操作必须与 CPU 对齐”的约束冲突，**不在本方案范围**。

---

## 5. 正确性与回归验证

### 5.1 必须保持逐字节等价的情况

- U8 / U16 / F32 三种深度；
- RGB / RGBA；
- 每个调整类型的现有 `fs_adjust` 分支（含颜色空间、LUT、阈值、梯度映射、special fill、Dissolve）；
- 调整层混合模式、Opacity、Fill、蒙版、通道限制、Blend If；
- 调整层上的剪贴层、调整层被剪贴、组内隔离/穿透组；
- 整数文档每个调整层后的 `F_QUANT` 舍入点；
- 检查点恢复（prefix cache）、上方缓存（suffix）、区域裁剪（scissor）和 paging。

### 5.2 测试矩阵

在 `crates/gpu/src/plan/tests.rs` 与 GPU 集成测试中新增：

1. **Plan 结构测试**：N 个简单调整层应生成 1 个 `AdjustChain` 而非 3N 个 Pass；N=1/3/5/超过上限的分段行为正确；遇到普通图层/不可融合调整/剪贴层能正确断链。
2. **像素等价测试**：同一组测试文档分别走“强制旧路径（禁用 chain 的测试开关）”与“融合路径”，比较 RGBA float 原始输出（≤1e-6 或逐 bit）与最终文档深度 dump；再加 CPU reference 对照。
3. **每个调整一个用例**：至少覆盖 Levels、Curves、HueSaturation、ColorBalance、Vibrance、Exposure、GradientMap、ChannelMixer、SelectiveColor、ColorLookup、Invert、BrightnessContrast、Posterize、Threshold、BlackWhite、PhotoFilter。
4. **混合与边界**：Normal / Dissolve / Multiply / HardMix / special fill 的 Fill<100%；带 mask、带 Blend If、带通道限制（若进入 v2）；全透明/半透明背景；HDR 值 >1；NaN/Inf 不进入合法输入但需保证 alpha=0 分支一致。
5. **缓存回归**：编辑链下方图层触发重算、编辑链内滑块只重算链区域、上方图层编辑不影响下方检查点；`fields_built == 0` 行为对 Details/LineArt 不变。
6. **设备差异**：至少 Windows Vulkan/DX12 + macOS Metal；`Rgba16Float` 回退设备跑一遍等价测试。

### 5.3 防回退要求

- 提供运行时/环境变量开关（例如 `PHOTOCRAFT_DISABLE_ADJUST_CHAIN=1` 或测试 feature），便于线上问题快速定位与 A/B 基准。
- `AdjustChain` 只对白名单条目生成；任何未知/不支持的调整类型、LUT 超限、Stage 超限、绑定资源不足，都必须自动退回原通路，不能报错中断合成。
- 链构造扫描应先做零分配快速判断，不能在普通无调整文档上引入每帧 Vec 分配或显著 plan 时间。

---

## 6. 基准与验收建议

### 6.1 测试文档

- 6000×4000（24 MP）RGBA8 主图；
- 3000×2000（6 MP）常见图；
- 100% 缩放全画布刷新（最坏情况）；
- 局部区域刷新 / 滑块拖动（实际交互路径）；
- 场景：
  - S1：1 个 Levels 调整层；
  - S2：3 个连续调整层（Levels + Curves + Hue/Saturation）；
  - S3：5 个连续调整层；
  - S4：3 个调整层 + 中间夹 1 个普通图层（应断成两段链）；
  - S5：Details / LineArt / Halftone / CMYK / ChromaticAberration 单层与两层组合；
  - S6：带蒙版的 3 层调色栈（Phase 2 目标）；
  - S7：无调整层普通图层栈（确认无回退）。

### 6.2 指标

- `gpu/src/timing.rs` 的 `GpuTimer` 实际 GPU 时间（不是仅 CPU 编码时间）；
- `Stats::passes`、新增 `adjust_stages_fused`、`passes_saved`；
- `PHOTOCRAFT_STAGE_LOG` 的 encode 分段耗时；
- 至少 9 次取中位数，记录 GPU 型号、后端（Vulkan/DX12/Metal）、ACC_FORMAT（32F/16F）。

### 6.3 验收门槛（建议）

- U8/U16/F32 golden：全部逐字节/逐值一致，GPU 旧路径 vs 融合路径一致，CPU reference 一致；
- S1 单层点状调色：GPU 中位耗时 **≥1.8×** 改善；
- S2 三层点状调色：**≥4×**；
- S3 五层点状调色：**≥6×**；
- C3 计算密集滤镜：不得回退（≥1.0×），若低于 1.05× 允许保留旧路径或仅做无字段链；
- S7 无调整普通图层：耗时回退不超过 **3%**；
- Pass 数：S2 从 9 个降至 1 个，S3 从 15 个降至 1 个（超过 `MAX_CHAIN_STAGES` 时按段计算）；
- **CPU 回退零新增**：所有基准与测试场景 `perf.renderPath == null`（或既有 GPU 状态不变）、`cpuReason` 不含 `Unsupported`/`CompositorBuild`/`GpuError`；模拟链 pipeline 不可用/超限/自检失败时仍留在旧 GPU 多 Pass，且不写 `gpu_memo`；
- 启动时间：链 pipeline 后台构建不延长核心 compositor 达到 ready 的时间（或增量在验收预算内），不额外增加启动 `CompositorBuilding` CPU 时长。

> 验收门槛以实测基线设定；若某设备/驱动上融合路径未达标，应保持“自动按设备/场景回退”，不强行启用。

---

## 7. 风险与对策

| 风险 | 说明 | 对策 |
|---|---|---|
| WGSL 大幅膨胀/编译慢 | 把全部调整 case 复制进一个动态循环 shader，驱动可能拒绝或编译数秒 | 独立 WGSL 模块 + 独立 error scope 可选构建；复用 `apply_adjust` 同一函数逻辑；只在启动后后台编译一次并缓存 pipeline；限制 `MAX_CHAIN_STAGES`；失败仅禁用链回退旧 GPU 多 Pass |
| **链导致 CPU 回退** | 链 shader 编译失败/过慢、动态索引 validation、OOM、TDR、plan/encode 返回 `Unsupported` 或 `gpu_memo` 记录失败 | 见 3.4 全表：核心 pipeline 隔离、能力门控、Option 降级、启用前自检、资源上限、复杂度预算、独立开关、不写核心 memo；任何失败只回退旧 GPU 多 Pass，绝不新增 CPU 回退 |
| 动态分支/寄存器压力 | 链内循环含多个大 case，GPU 寄存器溢出降低占用率，严重时触发 TDR | 用 `switch` + 每 Stage 常量数据；实测占用率；先覆盖简单 LUT/点状调整，重算子留后续；必要时按调整类型生成特化入口（compile-time variant）；复杂度超阈值自动断链 |
| LUT 绑定与大小 | 每 Pass 原有一个 LUT（Curve 3×256、ColorLookup 可能很大） | 统一 storage buffer + offset；超过上限则断链；保持与现 `row_cached_adjustments` 缓存键一致 |
| 掩码/Blend If/通道限制 | 会改变 AdjMix 语义，且增加纹理绑定 | v1 白名单排除；v2 掩码纹理数组/独立路径；每条都加 golden 对照 |
| 检查点/缓存失效 | `prefix`/`suffix` 依赖 Pass 索引与 Slot 生命周期 | `AdjustChain` 是原子 Pass；检查点只在链边界生成；更新 `checkpoint` 测试与 `passes.len()` 相关预算 |
| 精度漂移 | 合并循环可能被编译器重排或融合 FMA | 保持 WGSL 操作顺序与现有函数一致；禁用跨公式重写；golden 测试强制逐值对比；不接受“看起来一样” |
| 多后端差异 | Metal/Vulkan 对动态 storage buffer 索引/循环展开不同 | CI/本机双端验证；白名单按 capability 降级 |
| 维护复杂度 | `compose.wgsl` 已含大量逻辑 | 抽共享 WGSL 函数，链 shader 只做调度；为每个调整 case 加单测；加运行时禁用开关 |

---

## 8. 实施拆分

### Phase 1（MVP，建议先做）

1. `crates/gpu/src/adjust_chain.wgsl`（新独立模块，不并入核心 `compose.wgsl`）
   - 抽出可复用的 `apply_adjust_stage(...)` / `apply_adj_mix_stage(...)` / `apply_quantize(...)` 纯函数（与 `compose.wgsl` 逐公式对齐，用测试锁定）；
   - 新增 `fs_adjust_chain`：读 Stage storage buffer，循环调用上述函数；所有动态索引加边界保护。
2. `crates/gpu/src/plan/types.rs` / `planner.rs`
   - 新 `Kernel::AdjustChain`、Stage 描述结构、planner 连续调整层扫描与断链规则；
   - `PlanOptions { adjust_chain: bool }`（默认 false），`try_build_adjust_chain` 返回 `Option`，失败不产生 `Unsupported`；
   - 记录 `passes_saved` / `adjust_stages_fused`。
3. `crates/gpu/src/setup.rs` / `kit.rs` / `cells.rs` / `encode.rs`
   - **可选 pipeline**：核心 compositor 先按原路径构建；链 pipeline 使用独立 WGSL 模块 + 独立 Validation error scope 后台构建，失败只置 `chain_available=false`；
   - 设备能力门控（fragment storage、limits）；链资源上限、缓冲池/复用、预算检查；
   - 启用前 16×16 自检（Validation scope + poll），通过后才允许 planner 造链；
   - 更新 `Kernel::DRAWN`/pipeline 查找/`Pass::entry`/`batch_kernel`/`suffix.rs` 等所有 Kernel 穷举点，确保缺失不会 panic/Unsupported；
   - `PHOTOCRAFT_DISABLE_ADJUST_CHAIN=1` 旁路开关。
4. 测试：Plan 结构测试、每个调整的等价测试、U8/U16/F32 golden、无调整场景回退、**CPU 回退禁用测试**（链 pipeline 构建失败/模拟 capability=false/超限/自检失败时，`renderPath` 仍为 GPU 且走旧多 Pass；`gpu_memo` 不记录链失败；无新增 `CpuReason::Unsupported`）。
5. 基准：`GpuTimer` 基线 + 对比表（S1–S5、S7）；同时记录 `renderPath` 与 `cpuReason` 证明零链相关 CPU 回退。

### Phase 2（按测量结果决定）

- 支持蒙版、Blend If、通道限制进入链；
- 字段缓存的 Details/LineArt 点状变体进入链；
- 小栈 `LayerBatch + AdjustChain` 融合（最多 K 个图层纹理绑定）；
- 如仍不够，再评估 GrazySAI 式 atlas + storage-buffer 全栈 shader 的投入产出比。

---

## 9. 参考代码位置

- GrazySAI 活预览单 Pass 栈：`E:\000 app\GrazySAI\source\GrazySAI-src\crates\paint-app\src\gpu_live.rs`
  - `stack_needs_chain` 约 1531 行
  - `fs` / `build_padded` / `build_details_luma` 约 766–990 行
- GrazySAI 整图/瓦片合成限制：`...\gpu_composite.rs` 约 360–470 行
- PhotoCraft GPU 规划：
  - `crates\gpu\src\plan\planner.rs`（调整层 487–500、755–766、782–853，量化 264–271）
  - `crates\gpu\src\plan\types.rs`（Kernel 枚举、Pass、FieldSpec）
  - `crates\gpu\src\compose.wgsl`（`fs_adjust` 1218、`fs_adjust_near` 1416、`fs_adjmix` 1596、`fs_lerp` 1624）
  - `crates\gpu\src\cells.rs`（逐 Pass 绘制、chunk、FLUSH_OPS）
  - `crates\gpu\src\consts.rs`（`ACC_FORMAT = Rgba32Float`、`CHUNK = 1024`）
  - `crates\gpu\src\encode.rs`（plan 执行、fields/fx、缓存与统计）

---

## 10. 实施状态（2026-12-28，Phase 1 已落地）

- `Kernel::AdjustChain` + `ChainStage` 已加入 `plan/types.rs`；planner `chain_run()` 把连续的独立点状调整层（无 clipped 子层、无 mask/vector mask、无 effects、无通道限制/Blend If/Advanced Blending，且调整 kind 在点状白名单内）合并为一个 Pass，Stage 上限 8、LUT 总行上限 1024；任何超限/不满足都只结束当前链，其余走旧 `Adjust + AdjMix + Lerp`，不返回 `Unsupported`。
- `PlanOptions` 未改公开类型，改为 `plan_region_with(doc, region, adjust_chain)` + `DocCtx.adjust_chain`；公开 `plan_region()` 默认 `false`，只有持有可选链 pipeline 且自检通过的 `Compositor` 才传 `true`。
- 独立 WGSL 模块由 `kit::chain_shader()` 从 `compose.wgsl` 生成（`op` 改为私有变量，LUT 读取加上 `lut_row_base` 偏移；不改核心 `compose.wgsl`），在 `chain.rs` 用独立 Validation/Internal/Memory error scope 后台编译，失败/超时只让 runtime 保持不可用。启用前自动运行 16×16 Invert + 1/255 量化自检（独立 error scope + `poll`），输出校验通过才置 `Passed`。
- `Kit` 持有共享 `AdjustChainRuntime`；`cells.rs` 每 Pass 上传 272 字节 stage record 到只读 storage buffer（group 2），`frame_res` 把链内所有 LUT 行打包到一张 4096 宽纹理，Stage 的 `lut_base` 指向各自行。`Kernel::DRAWN` 仍为 28 项，链 pipeline 不进入核心构建与 `gpu_memo`。
- 已在 Windows DX12（RTX 3080 Ti）验证：`cargo test -p photocraft-gpu --features dx12 --lib` 57 项全过；新增测试覆盖（1）链规划 Pass 数与 stage/LUT 偏移、（2）链 WGSL 通过 naga 校验、（3）真实 GPU 上 5 层调整（含 Multiply 混合、Curves/GradientMap LUT、Posterize 量化）与旧多 Pass 逐像素对比 max diff ≤2/255 且 U8 舍入字节 0 差异、（4）链不可用（手动关闭）时仍走旧 GPU 多 Pass 正常渲染。
- 本机 DX12（RTX 3080 Ti）ignored 基准 `adjust_chain_speedup_bench`（`Compositor::render` + `device.poll(Wait)`，1024×1024 像素，每项取 5×10 次最小均值）：1 层 chain/legacy 0.77/0.87 ms（1.12×）、3 层 1.52/2.23 ms（1.47×）、5 层 1.90/3.60 ms（1.89×）。该尺寸下 GPU 像素工作已被 RTX 3080 Ti 压缩到亚毫秒，刷新耗时主要来自 CPU 规划/绑定/提交，因此实测增益低于文档早期按带宽×流量估算的 2–12×；链路径已缓存 stage buffer/bind group，避免每帧分配。
- 旁路开关 `PHOTOCRAFT_DISABLE_ADJUST_CHAIN=1` 每帧读取，运行期可切换；无新 `Unsupported`/`CompositorBuild`/`GpuError` 路径。剩余待办：更大画布/真实文档基准与性能门槛调整、U16/F32 与 macOS Metal 验证、Phase 2（mask/Blend If/字段级调整）。

---

## 11. 多调整层 GPU 收口（2026-12-28，Phase 2）

本轮目标：排查“多个调整层/某些调整层是否仍触发整文档 CPU 回退”，把可在 GPU 上保持像素一致性的调整层全部收进 GPU（连续链 `AdjustChain` 或旧 GPU 多 Pass），并保留不可安全近似的边界。

### 11.1 已消除的整文档 CPU 回退点

- **Lab/CMYK 自有通道调整**：`Invert`、`Posterize`、`Threshold`、`BrightnessContrast`、`GradientMap`、`Levels`/`Curves`（`ToneSpace::Lab`/`ToneSpace::Cmyk`）、CMYK 非 colorize `HueSaturation`、`ColorBalance` 现在都有 GPU kernel（kind 40–56）。
  - `crates/cms` 的 LUT 变换新增 `GridTables` 导出；`crates/color` 新增 `cmyk_gpu_tables()`，把内置/文档 CMYK profile 的前向/逆向 3D/4D 网格与 post 曲线一起上传，按 104 行打包进 LUT texture（设备表占用 0..103 行，调整自有行从 104 开始）；前向 post 缺省时用 `u^4` 恒等表补齐。
  - `crates/gpu/src/plan.rs` 规划时进入 `with_cmyk_space(文档 profile)` 作用域，避免取到错误/内置 profile 表。
  - Lab/CMYK 文档的 Content/Stroke 纹理改用 `TexKind::Rgba32F`（f32 全精度）保存转换后的显示 RGB，避免半精度/8-bit 量化在 Posterize/Threshold 等不连续边界放大成 1–14 级差异。
- **同位置/过近 stops 的 GradientMap**：此前只要两个 stop 间距 < 1/4095 就整份文档回退 CPU。现在 shader 用精确分段求值（LUT 行按 `(t,r,g,b)` 打包，上限 1024 stops，二分查找所在区间，与 CPU `sample_stops4` 的窗口顺序一致），不再因过近 stops 拒绝规划。
- **单 Pass 链白名单补齐**：`KIND_ALLOW` 加入 Lab/CMYK kind 40–56，以及此前漏掉的点状 C3 滤镜 kind 18 `Halftone`、27 `CmykScreenPrint`；连续调整层现在都可进单 Pass 链（仍受 `MAX_STAGES=8`、`MAX_LUT_ROWS=1024` 限制，超限只是分段继续走旧 GPU pass，不会回退 CPU）。邻域类 29/30/31/32 仍走 GPU 独立 pass（需要 field/环形采样，不进单 Pass 链）。
- **多调整层链接续**：链内遇到 mask/effects/通道限制/Blend If/Advanced Blending/LUT 超限只会结束当前链，后续调整层仍走 GPU 多 Pass；不会因链构建失败使文档回退 CPU（链 pipeline 不可用也只回退旧 GPU 路径）。

### 11.2 保留的 CPU 边界（保证像素语义正确，不强行 GPU 化）

- **简单 Normal 栈的 Lab/CMYK 原生合成**：当文档是 Lab/CMYK、所有可见层为简单 Normal 光栅+原生通道可精确表达的调整层时，CPU 会走 `native_lab::render_lab` / `native::render_cmyk` 直接在存储通道（L/a/b 或 C/M/Y/K 墨量）上合成；GPU 当前纹理是“转换后的显示 RGB”，无法还原超色域存储值。现在 `plan_region_with()` 显式识别该原生栈并返回 `Unsupported` 由 CPU 原生路径渲染（保持语义）；只要栈里出现 Multiply 等非 Normal 混合、蒙版/效果/分组等使 CPU 走显示 RGB 合成路径，Lab/CMYK 调整层即可进入上述 GPU kernel。后续若要连该场景也 GPU 化，需要独立的“原生通道纹理/合成”管线，而不是复用显示 RGB kernel。
- **>1024 个相互过近 stops 的 GradientMap**：单行 LUT 放不下精确分段表，仍回退 CPU（UI 正常范围不会触及）。
- **CMYK profile 不提供可用 LUT 网格表**：`cmyk_gpu_tables()` 返回 `None` 时 kind=-1，`Planner::adjust()` 返回 Unsupported 由 CPU 评估（内置 Coated CMYK 与常规 LUT CMYK profile 已覆盖）。
- **非调整层相关的整文档 CPU 条件（不在本次调整层范围）**：Advanced Blending、Stroke Emboss、原生 CMYK Fill（无有效 fill_cache）、Pattern Fill、Multichannel 文档、嵌套层/field/FX 超限等仍会使 planner 整体回退 CPU；它们不是调整层本身未进 GPU。

### 11.3 验证（Windows DX12，RTX 3080 Ti）

- `cargo test -p photocraft-gpu --features dx12 --lib`：60 passed / 0 failed（含新增 `stored_channel_lab_and_cmyk_stacks_stay_on_the_native_cpu_renderer`、Lab/CMYK 程序选择、exact gradient 测试）。
- GPU parity 集成测试：
  - `lab_adjustments_match_cpu`、`cmyk_adjustments_match_cpu`（U8/U16，6 种调整，含链式多调整层与分页纹理）通过，逐像素与 CPU 显示路径一致。
  - `coincident_gradient_map_stops_match_cpu`（U8/U16/F32，reverse/dither 组合，含分页）通过。
  - `c3_printing_adjustments_match_cpu`（含 CmykScreenPrint/LineArt 等）通过。
- 说明：`crates/gpu/tests/it/main.rs` 因分支 `engine-0235` 历史提交移除 GPU paint 模块，5 个旧集成测试模块本来无法编译；本轮测试时临时注释、验证后已恢复原文件结构与未提交状态无关的既有改动。

---

## 12. 邻域调整层局部刷新竖条修复（2026-12-28）

### 12.1 根因

- GPU 合成的 chunk 纹理固定为 1024²（`CHUNK=1024`），池化复用。局部刷新（damage rect）只渲染 chunk 中被请求的小矩形（`chunk.size`），但 `fs_adjust_near` 的 `texel_at()` / `details_luma_at()` 原本按 `textureDimensions(tex_a)` 与画布 `near_hi` 限制邻域读取，能读到 `chunk.size` 之外、上一个 chunk/上一帧留在复用纹理里的陈旧像素。
- 色散（kind 30）、线条强化内联环（kind 28）、细节内联/字段回退（kind 31/32）都走这两套邻域采样，局部刷新时会出现竖条/彩条类脏像素；开关下方图层触发全量重绘后 `near_hi` 被画布限制，旧像素不再被读到，条纹消失。
- 其余调整（点状 kind、AdjustChain 单 Pass 链）只读当前像素 `p`，不存在越界邻域采样。

### 12.2 修复

- **纹理边界限制**：`compose.wgsl` 新增 `near_texture_edge()`，邻域读取的逻辑边取 `min(textureDimensions(tex_a), chunk.size)-1`；`texel_at()` / `details_luma_at()` 改用它，杜绝读取当前 chunk 渲染范围之外的复用纹理残留。
- **渲染邻域 apron**：仅夹到 chunk 边界仍会在 damage rect 边缘丢真实邻域像素，因此按文档中可见邻域调整的最大 reach 扩大规划与渲染区域：`encode_inner` 用 `plan_region = region.inflate(document_adjust_apron(doc)).intersect(canvas)` 做规划和切 cell，但只保留与原始 `region` 相交的 chunk，并通过 `ChunkOut.write = chunk.rect ∩ region` 只把原始 damage rect 写回。
  - `adjustment_apron`：色散用 `chromatic_aberration::reach()`（覆盖 edge sharpen、corner boost、directional blur 及双线性 +1 像素）；线条强化用 `line_art_radius(thickness)+1`（+1 为双线性采样 footprint）；细节非 identity 用 `details_field_margin(canvas)`；其余为 0。
  - 所有消费 `ChunkOut` 的 sink 都改为按 `out.write` 取子矩形：`gpu_canvas.rs`（画布 tile 写回）、`readback.rs`（`render_to_vec_stats` / `render_bands`）、`fields.rs`（Details field 的 GPU backdrop helper）。
- 保留 `crates/gpu/src/cells.rs` 的 `run_cell(write)` 参数与 `textures.rs::ChunkOut.write` 字段，说明局部刷新只消费原 damage 区域。

### 12.3 验证

- 新增 GPU 回归测试 `parity::near_adjustments_ignore_stale_chunk_texels_on_partial_refresh`：700×300 强对比彩色条纹底图，先全量渲染预热池纹理，再对 `Rect(300,40,200,150)` 局部刷新；覆盖根级色散（strength 100 / edge sharpen 90 / corner boost 200 / dynamic blur 35）、嵌套组内 Details inline、嵌套组内 LineArt inline；普通与 paged 两种 chunk 尺寸下，局部输出必须与同一 compositor 全量渲染对应窗口逐像素一致（≤2/255）。修复前已确认该测试失败（max diff 222/255），修复后通过。
- 相关回归：`cargo test -p photocraft-gpu --features dx12 --lib` 60 passed / 0 failed；`line_art_field_covers_only_the_refreshed_region`、`chunks_keep_their_own_checkpoint_after_a_partial_refresh`、`adjustment_layers`（2 项）通过。
- 注意：GPU 局部刷新与 CPU `render(doc, strip)` 的色散半像素采样中心/canvas 语义存在既有差异，测试 oracle 采用同一 GPU compositor 的全量渲染子窗口，不混用 CPU strip 对比。