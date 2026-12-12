# 画笔渲染搬上 GPU（B 路线）

目标：大笔刷（含图案/颗粒/纹理笔尖）和颜料混合都不掉帧。参考实现是 ProCraft
（`E:\000 app\procraft\source\procraft.C-main`，MIT OR Apache-2.0），它的做法是
「每个 dab 一条 GPU 实例、直接画进图层的 GPU 纹理、图案在片元里采样、全程不回读」。
我们的画笔目前是 `crates/paint/src/render.rs` 里的 CPU 逐像素循环，图案/颗粒/采样笔尖的
dab 连 GPU 内核都进不去（`crates/paint/src/stamp.rs:118`）。

**颜料混合（`render.rs` 的 `accumulate_pigment` / `shade_pigment` / `transported_output` /
`lane_composite` 等）是基础，CPU 版本原样保留，不做删改**：GPU 路径按同一算法重写，
逐位差异由保真测试给出（口径：单笔 ≤1 LSB，混色笔人工比对无可见差异）。

## 2026-12-09 追加：CPU plain 合成 + GPU 合成 pass（Phase 0）

- **CPU plain 快路径**（`crates/paint/src/render.rs::plain_composite_tile`）：Normal、单色、
  无湿边/Dual/颜料/涂抹/选区/锁定/逐 dab 颜色/笔画级纹理时，跳过通用循环的
  `to_rgba`/`from_rgba_into` 与 blend 分派，直接按 `over_native` 的公式写像素；目标不透明时
  连除法也省掉。非 plain 条件仍走原循环，逐字节不变。
  实测：3000 px 单 dab 的 `composite` 从 141.9 ms 降到 69–75 ms（约 2×，RTX 3080 Ti 机器 CPU，
  6C12T，`big_dab_bench 3000`）。
- **GPU plain 合成**（`crates/gpu/src/stroke_composite.wgsl` + `PaintSurface::composite`）：
  读 `pre`、`cov`、`paint` 三条 lane，按 `k = cov / ceil · opacity`、`sa = k · 画笔色 alpha`
  做 source-over，输出 `Rgba16Float`；无采样器、无回读、无 `poll` 等待，`textureLoad` 逐像素
  精确对齐。`paint / cov` 还原 straight 色（除 `ceil` 会留下一个 `v` 因子，把软边压暗）。
  测试 `paint_surface::the_plain_composite_matches_the_cpu_formula`（与 CPU `over_native` 对比，
  容差 3e-3；输出是**子矩形**、画笔色 alpha 0.6，覆盖偏移与半透明两条分支），另有 shader
  无 GPU 校验；3008² 的合成 pass p50 0.35 ms
  （`cargo run --release -p photocraft-gpu --example stroke_composite_bench 3000`）。
  还没接进 `LiveStroke`：那需要 Phase 1 的 live page / 图层页注入；本片只把 pass 和数值口径定下来。
- **CPU 保底栅格化**：C3 的实心圆头（默认 solid）走 `rasterize_c3_round`，按行并行，
  公式仍是通用的 `tip_coverage`；3000 px 单 dab 的 `rasterize` 从 382 ms 降到 **57.8 ms**
  （约 6.6×，6C12T）；900/2000 px 分别为 5.5/26.5 ms。它仅在无采样尖/图案/噪声/湿边/深度/
  Projection/角度时接管，其余仍走原通用循环。
- **CPU plain 累积**：`CoverageMap::accumulate_wet` 在无深度/颜色/湿参数/饱和度时按行走
  `f32` 切片，跳过每像素的 `Option` 判断；3000 px 单 dab 的 `push` 约 95.6 ms
  （rasterize 57.8 + accumulate 约 14 + 其余），`composite` 约 72.6 ms。
- **任意尺寸的分块 live page**（`crates/gpu/src/paint_tiles.rs`）：`PaintSurface` 是单张
  GPU 纹理，22,000 px 的画布或 5,000 px 的笔尖会超过设备纹理上限；`PaintTiles` 把页面切成
  1,024 px 的 `PaintSurface`（4,096 px 以内的页面改用 512 px，3,000 px 的笔尖只占 36 个
  512² tile、约 154.5 MB，而不是 16 个 1,024²、288 MB），按 dab 矩形只建、只画它真正覆盖的
  tile，`atlas.zw` 带 tile 原点，片元仍按文档坐标算 tip/pattern；同一页的 tile 共享一组
  shader/pipeline，不会为每个 tile 重编译；一帧里所有 tile 的 pass 合进同一个 command buffer，
  只 submit 一次；页面边缘的 tile 只分配页面需要的尺寸（100 px 的文档不会占 1,024²）。
  页面本身没有尺寸上限；测试 `a_20000px_page_tiles_a_3000px_dab` 在 20,000² 逻辑画布上放
  一颗 3,000 px dab，与 CPU `rasterize_into` 逐像素对齐（容差 1.5e-3），并确认没碰到的 tile
  不分配；`take_dirty()` 只交出本帧画过的 tile，`encode_composite` 把多个 tile 的合成录进
  同一个 encoder。RTX 3080 Ti 实测（`paint_tiles_bench`）：3,000² 页面 + 3,000 px 笔尖，
  36 个 tile 首次 36.8 ms、之后 stamp p50 **0.98 ms**、全部脏 tile 合成 **1.20 ms**；
  20,000² 页面 + 3,000 px 笔尖，16 个 tile，stamp **0.71 ms**、合成 **0.78 ms**。
- **顶层 live 覆盖层**（`PaintTiles::encode_overlay` + `stroke_overlay.wgsl`）：把整页直接画到画布已经
  显示的文档纹理上，不建画布大小的中间纹理；只在「笔画层是最上可见层、Normal、opacity 1、fill 1、
  无 mask/裁剪/effects」时精确，`GpuCanvas::composite_with_live` / `refresh_with_live` 走这一条，
  其余仍回 CPU 预览。
  新 tile 创建时先 clear（否则未初始化纹理会污染覆盖累加）；测试
  `the_page_overlay_matches_the_stroke_composite` 把覆盖层和同一页的 `PaintSurface::composite`
  逐像素比对（64²，含软边，容差 3e-3），在 RTX 3080 Ti / Vulkan 上通过。



## 已落地（第一片）

- `crates/gpu/src/paint_surface.rs` + `paint_surface.wgsl`：一张 GPU 描边面
  - 覆盖 `Rgba16Float`（alpha 承载 dab 遮罩），混合 `(one, one − src alpha)`，等价于
    `CoverageMap::accumulate` 的 `c ← c + v·(ceil − c)`，按提交顺序逐 dab 累加；
  - Wet Edges 深度 `R16Float`，`max` 混合，等价于 `CoverageMap::depth`；
  - 一次 draw 画整批 dab（实例化 quad，实例数据在 storage buffer 里），不阻塞、不回读；
  - 覆盖「计算笔尖」全部变体（C3、传统 tip、抗锯齿、Block、Triangle、小笔尖 4×4 采样）。
- 纹理笔尖（`Texture › each tip`）：`set_texture` 把 `PatternImage` 上成 `R16F` + Repeat/Linear，
  片元里按 CPU `texture_at_point` 的三种坐标模式（画布 / 笔画 / 笔尖局部）取双线性值，再过
  `mask_combine` 的 14 个模式；`divide`/`mixd` 与 CPU 同名同式。
- 纹理深度是**每个 dab 自己的**（`Texture › Depth` 可逐笔尖抖动），所以 `StampJob` 带上了
  `texture_depth`（取自 `Dab::depth`），描边面按 `d.flip.z` 用它，而不是 brush 上的标称值。
- 测试 `crates/gpu/tests/it/paint_surface.rs`：与 CPU `rasterize_into` 逐像素对比
  （容差 1.5e-3，即 16 位浮点本身的步长），以及多 dab 累加顺序、跨帧保留、纹理笔尖
  （Multiply + 画布坐标 + 8×5 图案）逐像素对齐。**六项全绿**（RTX 3080 Ti / Vulkan）。

## 已落地（第二片：接进画布）

- `crates/gpu/src/paint_mask.rs`：`GpuMasker` 实现 `photocraft_paint::stamp::DabMaskBatch`。
  一帧的 dab 一次提交：每颗 dab 占图集里自己的一块（shelf 打包），`draw` 一遍、`read` 一次，
  按 dab 矩形切回掩码。**每颗 dab 一块，互不累加**，所以拿到的就是 CPU `rasterize_into`
  逐 dab 的 `val·alpha` 与 `1−rn`。
- `DabStamp` 多带 `atlas: [f32;4]`（quad 在面上的平移，片元里再加回去），实例仍是文档坐标；
  文档面直接用时是 0，行为与第一片一致。
- `crates/paint`：`StampJob` 多带 `texture_depth`（`Dab::depth`，逐笔尖抖动的纹理深度），
  并新增 `MaskBatch` / `MaskDab` / `DabMaskBatch` / `MaskBatchSlot`（与 `StamperSlot` 同一套注入方式：
  `set_process_mask_batch`，`BrushContext` 新建时取一份）。
- `StrokeRenderer::raster_pending`：帧首一次性向 backend 要这一帧的掩码，合格的 dab 用 GPU 的
  `scratch` / `depth_scratch`，不合格的（采样笔尖、Noise、Grain、单 dab 湿边、设备报错）逐颗回落
  CPU，顺序不变。**下游一行未动**：`accumulate_transport` / `accumulate_wet` /
  `accumulate_pigment`（颜料混合，CPU）照原样按 dab 顺序跑。
- App 接入：`crates/ui-egui/src/app/gpu.rs` 的 `set_wgpu` 用窗口同一 device/queue 装上去，
  GPU 画布回落 CPU 时清空。
- 预算：一批 <10 万像素（小笔刷）直接留给 CPU（一次提交+回读不划算）；图集上限 4096²，
  尺寸按 2 的幂分桶，走动时不再重建纹理。
- 测试 `crates/gpu/tests/it/paint_mask.rs`：10 颗重叠/旋转/双尺寸/不同纹理深度的 dab，
  逐像素对 CPU（容差 4e-3，两个 16 位浮点步长）；同一批画两次结果一致（图集不串状态）。

## 下一片（按顺序）

1. **图集常驻 + 异步回读**：现在每帧一次 `poll(Wait)` 会同步等一次；改成双缓冲、上一帧的掩码用在
   下一帧（画笔对一帧延迟不敏感），并把 `read` 只读 cov/depth 两条 lane（现在连 `paint` 一起读）。
2. **采样笔尖进 shader**：mip 金字塔上传成纹理数组，`sample_clamped` 的 mip 选择在片元里算，
   这样 `sampled_tip` 也能脱离 CPU。
3. **Noise / Grain**：`rng::hash2` 是 64 位 mix64，WGSL 没有 u64；按可见等价重写（或保留 CPU）。
4. **颜料混合上 GPU**：把 `render.rs` 的混合通道按同一算法写成 pass，读改写同一张面，中间量
   `rgba32f`；先做 CPU vs GPU diff 基准图，再切默认。
5. **涂抹 / 湿边 / 模糊**：compute pass。
6. **回退与预算**：CMYK / Lab / 32bit 灰继续走 CPU；VRAM 预算 + 驱逐；分片提交防驱动超时。

## 已落地（第三片：采样笔尖 + 分块 + 便宜回读）

`C:\Users\画画的\Downloads\PW4-常用水彩2026(1).brushset`（104.6 MB，30 个 Procreate 水彩）里
每个 brush 的 `Shape.png` 都是采样笔尖，`spacing` 常见 1%，单笔几百到近万颗叠 dab。

- **采样笔尖进 shader**：`StampJob` 多带 `tip_inv_scale`（`big / 2r`，level 0 的缩放）与
  `tip_level`（`Mips::level_for(2 r ro)`）；`MaskTip` 是 level 0 的 8 位位图（Procreate 的
  `Shape.png` 本身就是 8 位，往返无损），随 `MaskBatch.tip` 交给 backend；`PaintSurface::set_tip`
  u8 纹理 + 自建 mip 链（floor 尺寸，`div_ceil` 的 CPU 版在奇数尺寸上差一级，容差内）。片元分支顺序
  照 CPU 的 `match mips`：triangle > Block > 小笔尖 > **sampled** > 计算笔尖；C3 采样笔尖照
  `c3_sampled_mask`（level 0、9 tap 模糊、`pow(2.2−1.2h)`、边界 faloff），非 C3 走 mip 双线性。
  测试 `a_sampled_tip_masks_like_the_cpu`（64×64 软笔尖、10 颗 dab，逐像素 ≤4e-3）。
- **分块提交**：一帧的 dab 可能远超一张图集（1% spacing 的单笔近万颗）。`batch_masks` 按
  `MASK_CHUNK_PIXELS`（8M 像素）切块，逐块提交，块内才受 backend 的图集上限约束。
- **回读瘦身**：`read_masks` 只读 cov/depth 两条 lane（不读 paint），只读图集里**实际填满的
  extent**（桶化的纹理可能大好几倍），并按行用 `bytemuck` 切片批量转 f32。cov 仍是 `Rgba16Float`：
  试过 `Rg16Float`（省一半字节），但这套混合靠 `src alpha`，无 alpha 的格式一律按 1 混合，累加就
  退化成覆盖 —— 已回退并在常量注释里写明。
- **一次成形**：`tip_mask` 在 `BrushContext::new` 里从 level 0 生成一次，`mask_tip()` 只 clone
  `Arc`；backend 用 `Arc::ptr_eq` 判断「这张笔尖已上传」，不重复上纹理。
- 诊断：`PHOTOCRAFT_PAINT_PROFILE=1` 打出每帧 `masks / cpu raster / rest` 三段耗时；
  `PC_MASK_DEBUG=1` 打出 backend 回落原因。

**实测**（1600×1000、24 个 stroke point、pressure 0.72、RTX 3080 Ti / Vulkan，
`cargo run --release -p photocraft-ui-egui --example pw4_bench -- <brushset> <n> [seg|dab]`）：

| 笔刷 | CPU 单笔 | GPU masks 单笔 | 提速 |
|---|---|---|---|
| PW-绿松木（size 256、spacing 1%、wet） | 66.5 s | 11.2–13.5 s | ~5× |
| PW-月光石（14.8、1%、wet） | 2.76 s | 0.90–1.01 s | ~3× |
| PotterW｜常用水彩套组笔刷规则（896.4、43%） | 1.30 s | 0.15–0.18 s | ~7–8× |
| —————水彩单色系列————（482.4、200%） | 90 ms | 36–39 ms | ~2.4× |

整笔仍慢的根因换了位置：不再是 `rasterize_into`，而是**逐 dab 回读**（大笔刷一颗 dab 就是
514²≈26 万像素，10 B/px）。单 dab 帧（`dab` 模式）PotterW 35.7 ms / 单色 12.6 ms。

## 已量到的关键数（`pw4_bench … draw`）

整笔画在**一张 GPU 面**上、**全程不回读**时（`PaintSurface` + `mask_job` 的真实 dab，含采样笔尖
`set_tip`），PotterW｜常用水彩套组笔刷规则（size 896.4、6 颗 dab、1600×1000）是 **0.20 ms/帧**，
水彩单色（482.4、3 颗）**0.21 ms/帧**。也就是说「逐 dab 实例化 + 片元算笔尖/图案」这一段已经是
ProCraft 的量级，卡的从来不是它。

同一次实验里读回**整张文档**（1.6M 像素、cov+paint+depth ≈16 MB）要 **41 ms** —— 这是「每帧回读」
的固定税，也解释了为什么逐 dab 回读（256 笔刷 6916 颗 × 26 万像素 ≈18 GB）会到 11 s。

所以第四片的形状确定了：描边面整笔常驻 → 直接接进 `crates/ui-egui/src/canvas/gpu_canvas`
（已有 egui_wgpu paint callback、tile + mip、预算与 damage），预览期间零回读；落笔/切层时只读脏
tile 一次，按 CPU 原算法（含颜料混合）落定。回读那 41 ms 也要顺手换掉（按行批量转 f32、只读脏区、
不读用不上的 lane）。

## 已落地（第四片：帧折叠 / aggregate frame）

一帧的所有 dab 在 GPU 上折成一张并集：`PaintSurface` 每帧清空一次、整批实例化 quad 一遍画完，
一次 `read_masks`（cov 8 B + depth 2 B/px，颜色动态再加 paint lane 8 B/px），CPU 只按并集跑一遍
`accumulate_wet` / `accumulate_pigment`。数学依据是

\[ c \leftarrow c + v\,(\mathrm{ceil} - c) \ \Longrightarrow\ (\mathrm{ceil} - c_n) = (\mathrm{ceil} - c_0)\prod_i (1 - v_i) \]

所以从空（ceil=1）折出的 `total` 除以 `ceil` 就是本帧等效的 `v`；cov 与 depth(`max`) 精确，
material 的 EMA 权重可乘故也精确，只有 `edge` 取本帧最终 depth（与整笔湿边同样是近似）。

- 单/双 lane 竖排在同一张 surface 上，一次 clear、两次 stamp、一次 read，按行切回；
- 图案色：整帧 union 上用该 lane 首个 dab 当参考逐像素采样（同帧 dab 相距数像素 → 相位亚纹素偏移）；
- 颜色动态：每 dab 自己的颜色随实例上传（`DabStamp` 28→32 float、WGSL `Dab.color`、
  `out.paint = vec4(color.rgb * cov, cov)`），回读后逐像素 `rgb / cov` 还原直色；
- 未使用时的回退：`ctx.secondary` 为 `None` 时生成的成对 dual dab 直接忽略（逐 dab 路径同样丢弃）；
- 拒绝理由打点：`PC_FOLD_DEBUG=1` 输出 `frame of N dabs kept per-dab: <reason>`，只剩空帧与
  `backend refused`（大位移单帧 union 超 `MAX_ATLAS_PIXELS`）。

30 个 PW4 水彩 `live` 模式 p50（1600×1000，每帧一个输入点、9 px 间距）从 130–212 ms 降到
0.5–7.7 ms；最重的白夜梦 / 昼梦里 / 绿松木 7.5–7.7 ms（≈130 fps），其余多在 1–4 ms。

## 量到的账：图案模式与混色/涂抹（2026-11-21）

探针 `crates/ui-egui/examples/paint_modes_bench.rs`（2520×1575、48 帧、每帧一个输入点、9 px 间距、
release、`masker_slot` 装上真实 GPU 描边面）：`paint_modes_bench <size> <spacing%> [solid|pattern|smudge|smudge+pattern]`，
`PHOTOCRAFT_PAINT_PROFILE=1` 出分项，`PC_FOLD_DEBUG=1` 出折叠拒绝理由。

| 笔（900 px / 1% 间距，≈50 dab 一帧） | 改前 p50 | 现在 p50 |
|---|---|---|
| 单色 | 14.3 ms | 11.9–14.7 ms |
| 图案 | 41.3 ms | 41.4 ms |
| 涂抹 V1 | 459 ms | 335 ms |
| 涂抹 + 图案 | 585 ms | 469 ms |

900 px / 5% 间距：涂抹 83 → 62 ms，涂抹+图案 147 → 82 ms。图案在这一档 41 → 39 ms。

两处改动：

- `CoverageMap::accumulate_transport` 按 tile 遍历，一 tile 一次 `tiles.get_mut`（原来一像素一次
  HashMap 查找）：该分项 183 ms → 19–24 ms/帧；
- `LaneTransport` 的工作面按笔画共享：`mix`/`blur` 的像素一整个笔画只读一次、每帧只写回一次
  （原来是每 dab 读一次、写一次），新增 `Region::grow_to` 只读新长出来的四条带；工作面超过
  4 M px 就借 `flush()` 后的新鲜像素重开一块，避免整幅文档存两份。

### 2026-11-21：涂抹的载体反馈上 GPU，工作面不再每 dab 重读

同一套 bench（900 px / 1% 间距，2520×1575，release）：

| 笔（900 px / 1%） | 上一版 p50 | 现在 p50 |
|---|---|---|
| 单色 | 11.0 ms | 11.0 ms |
| 图案 | 37.6 ms | 37.5 ms |
| 涂抹 V1 | 319 ms | 147 ms |

两块改动：

- **工作面不再每 dab 重读**：原来 `needed = rect.inflate(halo)`，`halo = radius*(0.18+0.82*blur)
  + 2*radius*spacing`（900 px 笔 ≈180 px），900 px 的一个 dab 并集就被推过 `MAX_PIXELS`（4 M），
  于是每 dab 都 `flush()` + 清空 + 从层里重读一遍（≈75 MB），涂抹的 `transport` 分项因此高达
  97 ms/帧。同一笔画的相邻 dab 只差一个间距步，上一笔的载体又落在这些方块内，所以只需要
  `rect.inflate(2)`：并集落回预算内，`grow_to` 只读新长出来的条带。**这一项同时把 CPU 路径从
  319 拉到 147 ms**（原来 CPU 路径也吃同一个浪费）。
- **C3 载体反馈（V1）做成 compute pass**：`crates/gpu/src/paint_transport.{rs,wgsl}` 在一帧内
  用一次 submit 跑完所有 dab 的 build/lay，层缓冲在 GPU 上跨 dab 连续，帧末只回读脏区域一次。
  V2/V3、颜料混合、工作面超 64 MB 时回落 CPU 逐 dab 路径。

分项（`PHOTOCRAFT_PAINT_PROFILE=1`，涂抹 147 ms/帧）：mask 回读 82、accumulate 22、tr-weights 12、
transport 10（GPU 通道自报：upload 10 ms、record 0.4、submit 4、wait 0、copy 3 for ~9 dabs）、
rest 40。**transport 从 97 掉到 10 ms，此后涂抹的账几乎全是 mask 回读与 CPU 累加。**

### 再一刀：mask 只读要用的道，涂抹的覆盖只留一份

| 笔（900 px / 1%） | 上一版 | 现在 | 纯 CPU 回落 |
|---|---|---|---|
| 涂抹 V1 | 147 ms | 115 ms | 273 ms |

- **mask 回读不再读 Wet Edges 的 depth 道**：`MaskBatch` 多了 `want_depth`（= 这一帧 `wet`），
  `read_masks` 只拷 coverage，depth 那条 2 B/px 的拷贝和整段解码都省了；`fill` 的尺寸闸门
  相应放宽到「不要 depth 时不比长度」。masks 82 → 55 ms。
- **一个 dab 的覆盖只留一份**：走到后端的那一支原来既给 `Footprint` 拷一份 `cov`、又给
  `TransportDab` 拷一份（900 px 一笔 13 MB × 2 × 9 dab/帧），现在后端支的 footprint 不带 cov
  （`feedback_plan` 只看 `dab`），CPU 支才建。transport 10 → 4.3 ms。
- **一帧的后端工作按 64 MB 预算切块**：`pending_area` 超预算就先 `flush_pending`，长笔画不会
  一次把整幅文档压在显存里，`takes_backend` 也不再依赖「region 已经长好」这个副作用。

分项：涂抹 115 ms/帧里 masks 55、accumulate 22–24、tr-weights 12、transport 4.3、rest 44。

### 画笔参数的账（2026-11-22 逐项查过）

先按「参数 → 落在哪条路径 → 大笔刷一帧的代价（900 px / 1%，2520×1575）」排一遍，慢的都在下面三档：

**A. 留在折叠帧（GPU 一次画完、一次小回读，10–37 ms/帧）**
`size`、`hardness(+dynamic)`、`spacing`、`flow`、`opacity`、`pressure_*`、`tip`（含采样位图）、
`angle`、`roundness`、`flip_x/y`、`aliased`、`triangle`、`c3_tip_math`、`square`、`texture`（含
`each_tip`）、`scattering`、`shape_dynamics`、`pose`、`transfer`、`color_dynamics`（走 colour lane，
多读一份 paint）、`wet_edges`（多读一份 depth）。

**B. 落回逐 dab 回读（mask 46–55 ms/帧 + CPU 累加 21–24）**
`mix_settings.enabled`（V1 涂抹）、`saturation_record_strength`/`saturation_preserve_output` > 0、
`pigment`/`canvas_material`、单 dab 湿边描边（`wet_edge.outline=Single`）、开了混色的橡皮
（`erase && mix_settings.enabled`——那条 lane 要读每个 dab 下面的画布色）。橡皮本身已经不拒绝了。

**C. 掉到逐 dab CPU 光栅（约 15 ms/dab，一帧 9 dab ≈ 140 ms，最贵）**
`noise`、`grain`（`StampJob::of_with` 直接返回 None）、单个 dab 超过图集（>16.7 M px，直径约 >4100 px）。

**D. 掉到逐 dab CPU 涂抹（约 17 ms/dab，即 273 ms 那一档）**
`algorithm=V2/V3`、`blur_color_target`、`pigment_mix_strength>0`、`blur_strength>0`（模糊那条 lane 只有 CPU 实现）。

这一轮顺手落地的一刀（对所有 A/B 两档都有效）：**回读缓冲不再每帧新分配**。
`read_masks`/`read_masks_color`/`read` 原来每次 `device.create_buffer` 一块 26 MB 的 MAP_READ 缓冲
（一帧 3 个 chunk 就是 9 块），页错误 + 清零比拷贝还贵；现在 `PaintSurface` 持有 `Staging`
（cov / depth / paint 三槽），够大就复用。masks 55 → 46，涂抹 115 → 103，单色 11.0 → 10.0。

| 笔（900 px / 1%） | 最初 | 现在 |
|---|---|---|
| 单色 | 14.3 ms | 10.0 ms |
| 图案 | 41.3 ms | 34.2 ms |
| 涂抹 V1 | 459 ms（更早）/ 319 ms | 105.7 ms |
| 橡皮 | ~150 ms（逐 dab） | 10.2 ms |

图案这一档的分项（913×986 的并集，一帧 9–10 dab）：masks ≈ 7、**colour ≈ 19–20**、accumulate ≈ 8。
colour 就是 `lane_colors` 的逐像素五抽样，单线程实测 140 ms / 89 万 px ≈ 157 ns/px；
把 4×4 邻域沿行携带（`PigmentWalk`）只省 8 %，因为并行那一档已经被内存/调度吃掉。
所以图案再往下走不是换更快的采样器，而是让合成也在 GPU 上做、CPU 完全不碰逐像素色板。

橡皮这一刀：`aggregate_frame` 原来对 `b.erase` 直接拒绝，其实折叠 lane 只往 cov map 累加、
擦除方向是在合成时读的，所以拒绝是多余的。去掉后 `PC_COMPARE=1` 在 900 px / 1% 上比折叠与
逐 dab 两条路径的结果：**max 0.00000、mean 0、超过 1/255 的通道 0 个**——逐位相同。帧 10.2 ms。

下一个杠杆（按「一刀能影响多少参数」排序，尚未做）：
1. `noise`/`grain` 搬进 `paint_surface.wgsl`：C 档的 140 ms/帧直接变 A 档，粒度按呼吸感最强的
   一组参数（`grain` 的 4 张灰度图 + `noise` 的哈希）；
2. V2/V3 与 `blur_strength` 的 compute pass（D 档，273 ms）；
3. 图案逐像素色板搬到 GPU —— 前提是合成也不在 CPU 上（见上）。

已试过、量过、没留下：**cov/depth 打包回读**。做法是一个 compute pass 把两条 16 位 lane
`pack2x16float` 进一个 `R32Uint`（10 B/px → 4 B/px），再只拷这一张纹理。在 RTX 3080 Ti 上
实测反而更慢：涂抹 103 → 261 ms（transport 分项 4 → 221），图案 35 → 35 不变。原因是
涂抹那条路径一帧要回读很多次，每次多一个 compute dispatch 加一次同步，比省下的 6 B/px
带宽贵得多。结论：回读慢在「每帧调用次数 × 同步」，不在这几 MB 流量，打包方向作废。



### 试过、量过、没留下：图案色进 colour lane

把 `ColorPattern::sample_pigment` 的五抽样搬进 `paint_surface.wgsl`（RGBA32Float 纹理 +
`textureLoad` 手写双线性），图案色由 colour lane 直接产出：`lane_colors` 的 21 ms 消掉了，
但多出的那一路颜色要么走 `read_masks_color`（多读一份 paint 纹理 + 逐像素除法），要么借用
coverage lane 的空闲通道（g/b/a），两者的 CPU 解码/归一化都在 15–20 ms，正好抵掉省下的采样；
另外 20 次不可过滤 `textureLoad`/像素让 mask 分项从 8 涨到 17–19 ms。净结果 37.5 → 34–43 ms，
不稳定且改变像素算法，**已整段回退**，不留半成品。结论同涂抹：只要图案色还要回读一次到 CPU
参与 `accumulate`，GPU 采样就赢不回来；要赢必须让 accumulate 也在 GPU 上。


所以这两条路径都还停在 CPU 上：涂抹是 C3 输送（`transport.rs::feedback_dab` 每 dab 建 side² carrier
再铺一遍）加每 dab 一次 mask 回读；图案是逐像素 5-tap 采样。CPU 侧再怎么修都下不到 13 ms 量级，
要"对齐主画笔"必须落到 GPU：图案色进 `paint_surface.wgsl` 的 colour lane（`texture_at` 已有采样，
补 rgb 与 alpha），涂抹/模糊做成作用在层纹理上的 compute pass（下面「剩下的事」第 1、4 条）。

## 剩下的事

1. **零回读预览**：把描边面常驻在 `gpu_canvas` 的层纹理上，预览帧不回读，收笔时读脏 tile 一次，
   按 CPU 原算法（含颜料混合）落定。这是 p95 里 9–17 ms 的最后一截（并集越大 read 越贵，约 10 ns/px）。
2. `MAX_ATLAS_PIXELS`（4096²）下大位移的帧仍回落逐 dab，可放宽或分块。
3. 湿边 `edge` 分量、图案相位、颜色动态这三处帧级近似尚未与逐 dab 路径做过逐笔刷目视比对。
4. **图案色与涂抹搬上 GPU**：涂抹的 V1 载体反馈已经上 GPU（上一节），图案色试过 colour lane
   但被回读抵掉、已回退。下一步不再是"把采样搬过去"，而是把**覆盖折叠、权重、accumulate 一起
   留在 GPU**（层纹理常驻 + 帧末只回读脏区），否则 mask 回读 82 ms 和大笔刷的 CPU 累加注定
   让两条路径停在 30 ms 量级以上。


## 约定

- 每片都先跑 `cargo test --release --locked -p photocraft-gpu --test it`；
- CPU 路径保留，任何 GPU 面建不起来（`Unsupported`）都自动回落，不静默丢笔；
- 若开始逐文件复制 ProCraft 源码，需在 `NOTICE` / `ATTRIBUTION.md` 里署名
  （ProCraft, MIT OR Apache-2.0, ArtCraft Team）。

## 2026-12-10：GPU live page 接入 App（图案色留在 GPU）

上一节「图案色进 colour lane」失败的原因是颜色还要回读到 CPU 参与 `accumulate`。现在
`PaintTiles` 把**覆盖 / 颜色 / 深度**都留在页 tile 上，图案色直接写进 paint lane，再经
`stroke_overlay.wgsl` 合成到屏幕，整条链路没有回读：

- `paint_surface.wgsl` 新增 `pattern_tex` / `pattern_sampler`（binding 6/7）与 `Style.pattern`。
  片元按 `ColorPattern` 的 dab 帧坐标（`scale = max(w,h)/(2·radius)`，围绕 dab 中心）采样，
  结果写 `out.paint.rgb`；无图案时绑定 1×1 白色 patch，`pattern.y = 0` 保持每 dab 原色。
- `PaintSurface::set_pattern` / `set_pattern_view`：页面只上传一次 `Rgba16Float` 图案纹理，
  所有 tile 共享 view；tile 新建时自动套用。`PaintTiles::set_pattern` 持有纹理生命周期。
- UI `GpuPreview` 携带 `ColorPattern`，`update_gpu_preview` 在首次建页时 `set_pattern`；图案
  不再被 `gpu_preview_for` 排除（非法的 patch 仍退回 CPU）。
- 图案仍走 CPU 的 `sample_pigment` 五抽样时只在 CPU 保底路径；GPU 页是单次双线性 + 每 dab 帧，
  与 CPU 的帧级参考半径在平滑/抖动边缘可能有极小的相位差，后续可用帧级 reference 对齐。

### 实时 UI 接入

- `LiveStroke::push_preview_only`：只推进 dab 生成器、更新点集、返回脏矩形，**不跑 CPU
  rasterize/accumulate/composite**。GPU 页存在时 `feed_live_stroke` 走它，普通路径仍走
  `push`。
- `LiveStroke::render_cpu_all`：GPU 合成被拒（`flash`/unsupported）时，只把渲染器尚未
  吃过的点（`renderer_fed` 之后）补进 CPU；初始点不会重绘两次。UI 同时置 `gpu_failed`，
  这一笔不再尝试新页，后续帧直接走 CPU。
- `display_doc`：页存在时显示 session 的已提交底图，叠加页覆盖层；页不存在时仍显示 engine 的
  CPU 副本。`textures.rs` 的 `refresh_with_live` 失败会回退到 CPU 副本并补渲染。
- `commit_brush_stroke`：`preview_only` 的笔画不走 `offer_live_stroke`（CPU 面没有像素），
  由普通 `paint.stroke` 命令提交，避免把空白面当作已完成。
- `PaintTiles` 页按 touched tile 分配。`GpuCanvas` 还会保留上一笔的一页（≤512MB），
  下一笔同尺寸时先整页 clear 再复用，省掉第一笔逐 tile 分配/提交的启动开销；页面尺寸变化
  或超过预算时直接丢弃。
- 适用条件增加：无对称、无 vector union、无选区、无 lock alpha、无 Blend If / Advanced
  Blending；平滑仅在 amount/pulled_string/realtime 真正启用时排除（默认 `enabled=true` 但
  参数为 0 不排除）。
- UI 编译 `cargo check -p photocraft-ui-egui` 通过；GPU `paint_surface::` 14 项（含图案
  写色与复用页面重置旧图案）通过；新增 `a_sampled_pattern_paints_the_page` 验证图案色来自
  patch，`a_reused_page_forgets_the_previous_pattern` 验证缓存页复用时不会残留上一笔的图案。

### 抬笔不回渲

原先 `preview_only` 的笔画在抬笔时跑一遍 `paint.stroke` 在 CPU 重画整笔（3,000 px 笔尖
约 200 ms 以上），等于「抬笔后重渲」。现在抬笔只做一次回读：

- `PaintTiles::read_tiles`：把每个已分配 tile 的 `cov` 与 `paint`（三 lane，文档坐标 rect）
  读回 CPU。只读画到的 tile，不按整页读。
- `paint::composite_page_tile`：按 `stroke_composite.wgsl` 的同一公式 `src = paint/max(cov,
  1e-6)`、`sa = cov·opacity·color_alpha`，把页像素写进图层面上；无 alpha 通道的格式按
  `plain_composite_tile` 的方式用 `k` 取代 alpha。单元测试
  `the_page_commit_matches_the_plain_composite` 与 `plain_composite_tile` 逐像素一致。
- `LiveStroke::take_page_pixels(tiles, color_alpha)`：每个 tile 先与画布求交、按行裁
  `cov`/`paint`，`read_region → composite_page_tile → write_region`，然后把 `preview_only`
  置 false、`renderer_fed` 记为全部点。之后 `paint.stroke` 走 `fromLive`，抬笔不再光栅化。
- UI `commit_brush_stroke`：`preview_only` 时先把未喂的尾段点 `push_preview_only` 并
  `update_gpu_preview` 盖到页上（尾段不能漏，否则抬笔处少一截），再 `take_page_pixels`；
  页或回读失败才退回普通 `paint.stroke`（这时那一笔本来就要渲一遍）。吸走的矩形并入
  `LiveStroke::damage`，画布抬笔后只刷新这一段。
- 注意：`commit_brush_stroke` 里的 `preview_only` 分支不再提前返回，它会继续走原有的
  `offer_live_stroke` → `paint.stroke` 路径，靠 `fromLive` 拿回像素。
- 无 alpha 通道的文档（RGB/8 等）在半透明颜色下 CPU 合成忽略 `color[3]`、GPU 覆盖层会乘
  `color_alpha`，两者不一致：`gpu_preview_for` 现在直接拒绝这种组合，留在 CPU 路径。

### 回读只读画到的部分，单色笔只读覆盖

第一版按 tile 逐个 `read_masks_color`：每个 tile 一次 submit、一次等待、三条 lane 全读，
3,000² 页 36 个 tile 要 **194 ms**，等于把省下的 CPU 重渲又花了回去。现在：

- `PaintTiles::stamp` 记下 dabs 的并集 `hit`（`painted_bounds()`，`clear` 清零），
  `read_tiles` 只拷贝 `tile ∩ hit` 的子矩形（`copy_texture_to_buffer` 的 origin/extent）。
- 所有 tile 的 lane 合进**一个 staging buffer、一个 encoder、一次 submit、一次 map**，
  `encode_read_lanes` 只记录拷贝；解码用切片逐行读，不再进 `read_masks_color` 的逐 tile 等待。
- 单色笔（无图案）的 paint lane 就是「颜色 × 覆盖」，提交时可以只要覆盖：
  `read_tiles(device, queue, with_paint)` 传 `false` 直接不拷 paint，引擎
  `take_page_pixels(..., uniform: Option<[f32;3]>)` 用 `composite_page_tile_color`
  以笔刷颜色重建 `src`。图案笔仍读 paint lane（每 dab 颜色不同）。
- 基准（RTX 3080 Ti，`paint_tiles_bench`，抬笔只读一次）：
  - 3000² 页 + 3000 px 笔尖，36 tile：带 paint lane 138 ms / **只要覆盖 36.6 ms**（34.3 MB）；
  - 20000² 页 + 3000 px 笔尖，16 tile：带 paint lane 156 ms / **只要覆盖 37.0 ms**。
  - 对照：同一笔改为 CPU 重渲约 200 ms 以上，逐 tile 回读 194 ms。
- 测试：`the_page_lanes_commit_where_the_page_composites`（GPU）把页的合成 pass 与
  `read_tiles` + `composite_page_tile` 在同一份 pre 像素上逐像素对齐（最差 6e-3，差异来自
  16F）；`a_page_commit_takes_the_previewed_pixels_and_stops_the_stroke_rendering_again`
  （引擎，dev 配置）验证覆盖-only + 单色的提交、画布裁剪、`preview_only` 落回与
  `renderer_fed`；GPU `paint_surface::` 15 项通过。

### GPU 页在真实 App 里为什么一直没接上：锁透明（lock alpha）

门控里 `has_lock()`（图层锁透明 / Background 层）原来一刀切拒绝 GPU。真实 App 里**新建文档的
图层就是 Background**，`effective_locks().transparency` 恒为 true，于是每一笔都走了 CPU —— 页、
覆盖层、抬笔回读全都写好了却从没被用过。

- 语义：锁透明时 `over_native` 只让颜色按源覆盖移动（`dst[c] += (src[c]-dst[c])*sa`），alpha
  保持不动；目标像素本来就是不透明（a = 1）时它与普通 over 完全等价。
- 所以现在只要求「这一帧 dab 覆盖的像素在页内且不透明」：`update_gpu_preview` 每帧把
  `stamps` 的 rect 求并、裁到画布，调 `LiveStroke::paints_on_opaque_in`（Background 层直接
  返回 true，其余用 `Surface::alpha_is_opaque_in` 逐行扫 alpha，遇不透明即停）。任何一帧不满足
  就把页丢掉、退回 CPU（`render_cpu_all` 补上已画的部分），不会出现「预览一种、提交另一种」。
- 裁到画布是必须的：吃笔时 dab 有一半在页外，页外 alpha 恒为 0，不裁会把整笔误判成透明。
- 实测（19:39 构建，2100×1500、512 px tile）：日志 `gpu preview: live page 2100x1500 (512 px
  tiles), 16 dabs this frame` → `gpu preview: pen-up took 2 tiles (0.2 MB, 1 lanes) in 1.4 ms;
  nothing rendered again`；抬笔前后同一笔的窗口截图**逐字节相同**（1400×840 区域 0 差异）。

### 抬笔回读的打包（半浮点一次拷走）

页的 cov/paint 是两张 `Rgba16Float`，每像素各 8 字节；提交只用到 cov 的一个通道和 paint 的
rgb，于是回读先把它们**打包**成一张纹理再拷一次，不读用不到的通道：

- `stroke_pack.wgsl`：全屏三角 + `textureLoad`，按 `u.tile`（页 tile 的文档原点、尺寸）和
  `u.pack`（打包目标在文档里的原点）把目标像素映射回 tile 像素。`fs_lanes` 输出
  `(paint.rgb, coverage)`，`fs_cover` 只输出 coverage（`R16Float`）。
- `PaintTiles::read_tiles`：按 `hit` 裁出的矩形建一张打包纹理，每 tile 一次 scissor + uniform
  draw（沿用覆盖层那套写法），最后**一次** `copy_texture_to_buffer` → 一次 map。
  带 paint 8 B/px、单色 2 B/px（原来 16 B/px）。
- 提交侧不再展开成 `f32`：`PagePixels.packed`/`packed_row`/`packed_paint` 把字节原样带回，
  引擎 `take_page_pixels` 收 `photocraft_paint::PageLanes`（`cov`/`paint` 是慢路径的 f32，
  `packed` 是这条快路径），`composite_page_tile_packed` 在混合的同时解码半浮点。逐 tile 的慢
  回退（`read_tiles_in_turn`）仍旧给 f32，两条路径共用 `page_blend`，结果一致。
- 基准（RTX 3080 Ti，`paint_tiles_bench`，抬笔只读一次，程序内 3 次取中位）：
  - 3000² 页 + 3000 px 笔尖，36 tile：带 paint **43–51 ms（68.7 MB）**，单色 **14–15 ms
    （17.2 MB）**；打包前 138 / 36.6 ms。
  - 20000² 页 + 3000 px 笔尖，16 tile：带 paint **66.8 ms（68.9 MB）**，单色 14.9 ms。
    1024 px tile 的打包 pass 要画满 16.8 M 像素，比 512 px tile 的 9.4 M 多，故比 3000² 慢。
- 教训：先把 f32 展再混合、只优化半浮点转换（手写位运算 / 分块）几乎没用；**真正的开销是把
  144 MB 的 f32 车道写出来再读一遍**。不展开、就地解码才是数量级的差别。
- 测试：GPU `the_page_lanes_commit_where_the_page_composites` 改成走打包提交（`PageLanes.packed`
  + `composite_page_tile_packed`）后仍与页自己的合成 pass 对齐（15 项全过）；引擎新增
  `a_packed_page_reads_back_without_expanding_and_lands_the_same_pixels`（半浮点覆盖、行宽
  40 字节，落点与 f32 路径一致，1/255 内）。
- 这一版没有再做真机 UI 验收：这台机器的编辑器窗口被别的应用盖住、而且注入的鼠标/键盘事件
  这一轮完全到不了窗口（`WindowFromPoint` 落在别的进程上），所以只有单元/基准证据。下一笔手画
  时看日志那一行就知道走没走打包：`pen-up took N tiles (x.x MB, 1 lanes)`，同样的区域比打包前
  少一半字节。

## 两个真机回归：方块与压感不透明度（2026-12-10 夜）

19:39 那版让 GPU 页在真机里**第一次真正生效**（锁透明门控修好之后），两处此前没人看见的问题
随之暴露。用户反馈："下笔会出现方块，松手才正常"、"压力控制不透明度也坏了"、并指出 17:16 的
版本没这两问题 —— 17:16 正是 GPU 页还没接上的版本，方向对上了。

### 1. 方块：覆盖层每帧重画整页，只有刚重绘的那块是干净的

`encode_overlay` 把**整页**画到画布已显示的文档纹理上（`LoadOp::Load`）。而一帧里文档只在
`damage`（本帧新增 dab 的并集）范围内被重新合成，其余像素仍是上一帧"文档 + 上一帧覆盖层"的
结果：再叠一次同一份覆盖率，就是 `over(over(doc, s), s)`。覆盖率接近饱和的笔迹被推成实心色块，
而且形状正是重绘范围/tile 的边界 —— 看起来就是笔迹里冒出方块，抬笔提交把页像素一次性写回
文档后才恢复正常。

修法：覆盖层加 `clip` 参数，只画"这一帧刚从文档重绘出来的那块"（`refresh_impl` 里就是
`region`）。页像素只在刚落笔的地方增长，而那里恰好每帧都是干净的文档底，于是每个像素
**每笔只被覆盖一次**。测试 `the_overlay_stays_inside_the_rect_it_was_redrawn_for`：同一个
大 dab 画两半，clip 取左半，左半与 `PaintSurface::composite` 对齐（3e-3），右半保持原底色
（1e-4）。

### 2. 压感不透明度：页只有"一笔一个 ceiling"，每 dab 的 `Transfer › Opacity` 丢了

CPU 的语义是每 dab 各自封顶：`c ← c + v·(D − c)`，`D = Dab::opacity`（压感曲线，默认 1），
最后合成再乘笔刷的 `opacity`（`k = c·strength·opacity`）。页这边只有 `Style.size.z` 一个标量
（= 笔刷 opacity），所以压感把 `D` 压到 0.3 时，屏幕上仍按满值堆到 1 —— 轻按和重按一样实。

修法：`DabStamp` 增加每 dab 的 `ceil`（`with_ceil(d.opacity)`，`vec4` 只为对齐），shader 里
`ceil = s.size.z * d.ceil.x`，覆盖率车道写 `ceil·v`、paint 车道写 `colour·ceil·v`。这样
覆盖率车道累计成 `opacity·c`，而 `k = cov/ceil·opacity` 正好还原 CPU 的 `k = c·opacity`，
`src = paint/cov` 里的 ceiling 也自动抵消。提交侧（`composite_page*` / `stroke_composite.wgsl`
/ 覆盖层）一行都不用改。测试 `a_dab_capped_by_its_own_opacity_builds_up_to_it`：同一位置先
0.4 封顶再满值，页覆盖率 = 0.5 × CPU 的逐 dab 累加值（2·TOL）。

### 教训

- GPU 页一旦真接上，**任何"每 dab 变化"的量都要先问一遍页会不会表达**：ceiling 只是第一个。
  `Dab` 里还有 `hardness`(√ 已进 job)、`color`(已进 paint 车道)、`wet`/`mix`(门控拒绝)。
- "把页画到已显示的文档纹理上"这种零拷贝做法，前提是**底下的文档像素这一帧是干净的**；
  增量重绘和它天然冲突，clip 是最便宜的约束方式。
- 这两处都不是数学错，是**生命周期/所有权**的错：谁负责把底图擦干净、谁能改页的 ceiling。

## 混色 v1：从 C3 位移换回载体反馈（2026-12-10 深夜）

用户报"混色 v1 坏了"（大软笔橙/蓝混色里夹硬边深褐/紫色块），并要求"把混合画笔的那个混色 v1
替换到画笔上"。查证：**2026-12-04 的 `74221c6f`** 把 V1 从"载体反馈（carrier feedback）"改成了
"C3 位移 + 载色 tint"，同时给 GPU 写了 `paint_transport.wgsl` 的位移版；硬边阶梯状色块正是位移
pass 的产物（按 dab 行程平移底图、再只调色不改 alpha）。

改法（回到混合画笔那条共享规则，而不是再发明一套）：

1. `crates/paint/src/transport.rs::feedback_dab_planned` 的落地阶段改回 `over_carried`：载体按
   `coverage * mix_strength * concentration * output_strength` **盖在**目标上，带过来的颜色只与
   笔刷色**共享**像素、永不取代（与 `mixer.rs` 的 `MIX_SHARE` 同一套语义）。删除
   `displacement_ramp/transport/tint` 与每 dab 的 `pickup_source` 快照（`pickup_source` 仍归
   V3 用）。载体仍是"本 dab 从底图取样 + `keep` 保留上一 dab 的载体"，笔迹会随行程拖出颜色，
   但底图本身一个像素都不移动。
2. `render.rs::takes_backend` 恒为 `false`：`paint_transport.wgsl` 实现的是位移模型，与现在的 V1
   不是同一套数学，在重写 shader 之前 V1 一律走 CPU 参考车道（`flush_pending` 的 CPU 分支）。
3. `canvas/strokes.rs::gpu_preview_for` 增加拒绝项 `mixing`：页的 shader 只盖"普通 dab"，没有
   transport，混色笔若走 GPU 预览会先看到"没混色的颜料"、抬笔再跳成带载色的结果（这也是
   "下笔出方块、松手才正常"的另一半来源）。混色笔现在整笔走 CPU 预览 + 一次提交。

测试：`transport.rs` 的 `v1_carries_paint_forward_and_v2_carries_color_without_erasing`（载体把
蓝色拖过最后一个 dab、未被 dab 覆盖的像素保持原 alpha）+ 原有 V2/V3 口径；
`cargo test -p photocraft-paint --lib -j 4` → **270 passed, 1 ignored**（混色子集 30 passed）。

教训：

- 一个"算法版本"背后是**两处实现**（Rust 参考 + WGSL 后端）。改算法时若只改一边，真机跑的是
  另一半；`takes_backend` 现在是唯一闸门，换算法必须同步它。
- 用户说的"混合画笔那个混色"指的是**共享像素**这条规则，不是某个具体 shader。

## 混色面板接入混合画笔的三个量：湿润 / 流量 / 载入（2026-12-10 深夜二）

要求：把混合画笔（Mixer）的 Wet / Flow / Load 加到**混色**面板，v1/v2/v3 三种算法都吃这三个
量，并且每个都要能被压力驱动。

数据通路（与 strength/length/blur 同一条）：

- `BrushMixSettings` 增加 `wet / flow / load`（默认 1.0/1.0/1.0 = 原来的行为）与各自
  `*_pressure_curve: Option<SignedCurve>`。
- `Dab` 增加 `mix_wet / mix_flow / mix_load`（默认 1.0）。`dynamics.rs` 每 dab 用
  `mix_knob(curve, value, step)` 求值：**勾了曲线就按曲线走，没勾就用滑块的平坦百分比**——不能直接
  套 `pressure_value`，它的兜底是 C3 的钟形曲线（两端为 0），对 Strength 是对的，对"百分比"会把
  笔迹两头掐成 0。
- `transport.rs` 三个算法各自接线（中性点都在 1.0）：
  - v1 载体反馈：`keep.powf(wet)`（wet 0 = 只推旧载体、不吸新色），落色 `coverage * flow * load_left`；
  - v2 SAI：`retention.powf(wet)`，落色同样乘 `flow * load_left`；
  - v3 pickup：`weight = coverage * source_alpha * wet * flow`（wet 0 = 吸不到色）。
  - 载入是**笔画级状态** `Transport::load_left`，每 dab `*= 1 - 0.08*(1-load)`（与
    `mixer.rs::apply_mixer_dab_region` 的 `amount` 同一消耗率），一笔结束即重置。
- UI（`brush_sections.rs::mix_settings`）：湿润/流量/载入in 一行三个百分数字段；三条压力曲线放在
  折叠的「压感」里，避免混色段落把下面的 Color Output / Airbrush 挤出面板（`brush_panel_tests`
  按标签找控件，控件没绘制就找不到）。

测试：`transport::tests::wet_flow_and_load_shape_every_mixing_algorithm`（flow 0 三种算法都不落色；
wet 0 不改写底图；load 0 越画越干）+ `dynamics::tests::the_wet_flow_and_load_knobs_are_flat_until_their_pressure_curve_is_ticked`
（勾曲线随压力变化，不勾则平坦）。`cargo test -p photocraft-paint --lib -j 4` → **272 passed, 1 ignored**。
`cargo test -p photocraft-ui-egui --lib brush_panel` → 37 passed / 6 failed，这 6 条在未改 UI 的基线
上同样红（已用 `git stash` 对拍），属于既有的面板状态断言，与混色无关。

## 三种混色模式全部上 GPU，并且画笔对齐混合画笔（2026-12-11）

用户的要求有三条，按优先级：**v1/v2/v3 三种混色都走 GPU**；**画笔的混色完全对齐混合画笔
（Mixer）**，方向是画笔→混合画笔，反过来不算；这条**记进文档，以后不要再犯**——"这个模式本身
就是 GPU 优先的状态，你做了一个 CPU 模式，这是严重的错误"。

### 0. 硬规则：混色是 GPU 优先，CPU 只是兜底

**不要**为混色写"CPU 参考实现 + GPU 以后再说"，也不要用"先把 CPU 做对"当交付。写入 `AGENTS.md`
的同一句话：

> 画笔的任何渲染/合成路径，默认必须是 GPU 实现；CPU 实现只允许作为 backend 缺失时的兜底，
> 且必须在同一套常量下与 GPU 逐像素一致（有对拍测试）。提交"只有 CPU 版本"的功能视为缺陷。

反面教材就是上一轮：混色 GPU 门控被关掉（`takes_backend` 恒 false）后，v1 在真机上慢到
"几乎没法用"，而当时的结论是"先回 CPU 参考车道"——把 GPU 优先的模块做成了 CPU-only。

### 1. 数学：画笔改成混合画笔的模型，而不是让混合画笔靠近画笔

之前两套数学：`transport.rs` 逐像素采样拖色（载体反馈），`mixer.rs` 是储料池 + 平均色拾取。
用户要的是后者的观感。所以 `Transport` 整个换成 Mixer 模型：

- `reservoir`（笔上的颜料，= `native_color(brush.color)`，一笔开始满装）；
- `amount`（还剩多少，每 dab `*= 1 − 0.08 × (1 − load)`，与 `mixer.rs` 的 `amount` 同一消耗率）；
- `pickup`（拾色井）：每 dab 对"画布在 `p − push` 处的平均色"做 `lerp(pickup, canvas, PICKUP_RATE × wet × ca)`，
  `PICKUP_RATE = 0.25` 直接取 `mixer.rs` 的常量；
- 落色：`wr = amount·(1 − mix·wet)`、`wp = mix·wet`，`paint = (reservoir·wr + pickup·wp) / (wr+wp)`，
  `dep = min(1, wr+wp) × flow × dab.opacity`，然后**真 `over`**（不是 tint：混合画笔落的就是它混出来的颜料）。

三个算法现在只差**拾取读多远**这一件事（`pickup_push` 的 reach：v1 0.55 / v2 0.9 / v3 0.45），
其余完全共用。默认值也对齐 `MixerSettings`：`wet 0.5`、`load 0.5`、`flow 1.0`、`strength 0.5`。

### 2. GPU：一次提交跑完一帧，dab 之间不在 host 上同步

`paint_transport.wgsl` 现在只有一个 `lay` pass：一个线程一个像素，把**常量色**按
`coverage × dep` 做 `over`（4 通道且 alpha=3 时走直通 alpha 的 premultiply 公式，与
`Transport::deposit` 一字不差）。

host 侧（`crates/gpu/src/paint_transport.rs`）：

- 所有 dab 的 uniform 与覆盖率在**同一次** `write_buffer` 里按各自偏移铺好（`PARAMS_SIZE=256`
  对齐），一帧一次 `submit`、一次回读；
- **单缓冲原地**：一个 dab 只读自己那一个像素、只写自己那一个像素，所以不需要 ping-pong，也不
  需要"写 B 之前把 A 拷过去"；
- 覆盖率缓冲按 dab 各自 `stride` 分槽，录制时按 `dab.rect` 派发。

两条踩过的坑，写在这里省下一次：

1. **uniform 步长**：`Params` 是 64 B，但 `PARAMS_SIZE=256`（动态偏移对齐）。若直接把
   `&[Params]` 连续写进去，第 2 个 dab 读到的就是第 1 个 dab 的尾巴——现象是"几乎全错"
   （差 0.9996）。必须按 256 B 一槽铺开写。
2. **矩形没夹到 region**：`footprint` 的矩形是绕 dab 画的、可以越界（负坐标），CPU 的
   `deposit` 用 `rect.intersect(work.rect)` 兜住。GPU 侧必须同样先夹，并把覆盖率**按夹完的
   矩形重新算 stride**，否则 `rect.x0` 转 `u32` 会绕成 42 亿。

### 3. 一帧内的拾取是"帧首快照"

`flush_pending` 在把帧交给 backend 之前，按提交顺序把每个 dab 的 `mix_constants` 全量测完
（拾取井要顺序推进），所以同一帧里第 2 个 dab 的拾取看到的是**本帧开始时的画布**，而不是
第 1 个 dab 刚落的颜料。这是"一帧一次同步"的必然代价：要做到严格顺序就得每个 dab 回读一次，
延迟直接毁掉笔感。1% 间距下一帧只有 1–4 个 dab，跨帧仍然连续，观感与混合画笔一致。

对拍测试因此按**同一批常量**比较：CPU 用 `Transport::lay` 落同样的 `(paint, dep)`，与 GPU 的
`max|Δ| < 1e-4` 通过（三种算法各一遍）。这条测试是"两套实现不许漂移"的闸门。

### 4. 现状与测试

- `cargo test -p photocraft-paint --lib -j 4` → 272 passed, 1 ignored。
- `cargo test -p photocraft-gpu --test it --release paint_transport::` → 2 passed（naga 校验 +
  三算法 CPU/GPU 对拍）。
- `cargo test -p photocraft-gpu --test it --release paint_surface::` → 17 passed。
- `cargo test -p photocraft-ui-egui --lib brush_panel` → 37 passed / 6 failed（既有红，未改 UI）。

### 5. 逐项盘点：画笔还有哪些参数可以继续上 GPU

按"每 dab 变化的量能不能进页/进 compute"分档（✅ 已上 GPU，🟡 可上、工作量小，🔴 需要新
shader 或新数据结构）：

| 参数 | 现状 | 上 GPU 的做法 |
|---|---|---|
| 颜色 `color`（Color Dynamics） | ✅ 页 `paint` 车道 | — |
| Flow `alpha` / 压感不透明度 `opacity` | ✅ 页 `ceil` 车道（上一节） | — |
| 硬度 `hardness` / 圆度/角度/翻转（tip 形状） | ✅ 进 job，覆盖率在 GPU 光栅 | — |
| 混色 v1/v2/v3 + wet/flow/load | ✅ 本轮，`paint_transport.wgsl` | — |
| **Blur（模糊强度）** | 🔴 CPU（`Transport::blur`，可分离高斯） | 一次两轴 compute pass（横 + 竖，各自 `textureLoad`/storage），dab 之间只需一次派发；这是下一步最值钱的一项，大半径时 CPU 是 O(支持域) |
| **湿边 `wet_edges` / `wet_edge`** | 🔴 页拒绝，CPU 预览 | 覆盖率光栅时按"边缘距离"再乘一层梯度，页 shader 里加一个 `edge` 系数即可 |
| **图案 `pattern`** | ✅ 页 shader 有 `Style.pattern` | 但混色/载色路径不走页，图案 + 混色组合仍需接进 transport |
| **颗粒 `grain_density` / `depth`** | 🔴 CPU | 与图案同一条思路：纹理采样进页 shader，一个 UV + 一张 texture |
| **双笔 `dual_brush`** | 🔴 页拒绝 | 第二个 tip 只是一次额外覆盖率光栅，可合进同一 pass |
| **对称 `symmetry`** | 🔴 页拒绝 | 纯几何：同一 dab 生成 N 个 stamp，页侧只是多几个 `DabStamp` |
| **颜色属性混色 `pigment_mix_strength` / `pigment`** | 🔴 `takes_backend` 拒绝 | 需要把 `pigment.rs` 的混色（Kubelka-Munk 类）搬进 WGSL：一次常数色混色，同样是逐像素常量运算，最合适 GPU |
| **橡皮 / 背后 / 非 Normal 混合模式** | 🔴 页拒绝 | 合成阶段的事，页的 `stroke_composite.wgsl` 加一个 `BlendMode` 分支即可 |
| **平滑（smoothing）** | 🔴 页拒绝 | 是采样端（dab 生成）而非合成端，留在 CPU 更合适；它不产生每像素工作 |

优先级建议：Blur → 湿边 → 图案+颗粒（同一套纹理采样）→ 对称 → 颜色属性混色 → 混合模式。
前两项是"每 dab 全分辨率"的工作，收益最大；后几项是"少一次拒绝"，让更多笔画能用页预览。

## 轻压把笔迹擦掉（覆盖车道的累加语义，2026-12-11 下午）

现象：不抬笔、在已经画过的地方把压力放轻，之前画上去的笔迹会被"擦掉"一截。

根因不在压感曲线，在覆盖车道的**累加方式**：页用固定功能混合做
`c ← c·(1−v) + ceil·v`，也就是**朝本 dab 的 ceiling 做 lerp**。ceiling = 笔刷
opacity × 本 dab 的 `D`。压力一放轻，`D` 变小，lerp 的目标就从 1.0 掉到 0.2 —— 同一像素
上的 `c` 被**主动拉低**，合成出来的 `k = c·opacity` 随之下降，看上去就是笔迹被抹掉。
CPU 的 `CoverageMap` 是 `c ← c + v·max(0, D−c)`（只升不降），页没法用混合表达 `max`，
所以当初写成 lerp —— 这是一个**只在压力上升时正确**的实现。

修法：覆盖车道改成**只加不减**（`src_factor: One, dst_factor: One`）：
`c ← c + (opacity·D)·v`。合成与覆盖层不再除以 ceiling，改由**笔刷 opacity 收口**：`k = min(c, opacity)`。
（第一版写成 `k = clamp(c)`，漏掉了收口这一步，于是 30% 的笔一叠就满 —— 用户当场报
“透明度没办法用”。不透明度必须仍然是上限，只是这个上限要放在合成侧，不能放在累加目标里。
笔刷的混色落色同样乘上 opacity：`dep = total·flow·(dab.opacity × 笔刷 opacity)`，
与 `mixer.rs` 的 `dab.opacity * opacity` 一字不差。）

代价与取舍：每 dab 的 ceiling 从"硬上限"变成"落色速率"——轻压落得慢、重压落得快，长笔画仍会
积到满。这是固定功能混合下唯一能保证单调的写法（要精确复刻 `max(0, D−c)` 必须在 shader 里读
回自己的 dst，光栅 pass 做不到）。回归测试
`a_lighter_press_never_lowers_the_coverage`：先 `ceil 1.0` 再 `ceil 0.2`，任一像素都不许下降
（`≤ TOL`），且轻压那一笔确实落了色。

## 混色为什么还是卡：拾取是一次全分辨率平均

`paint_transport` 已经是"一帧一次提交 + 一次回读"，GPU 侧不再是瓶颈；卡的是 **host 的拾取**：
`Transport::mix_constants` 每个 dab 都要把整块 dab 方形遍历一遍求平均色（900 px 的 dab = 81 万
次双线性采样，每次 dab 都做），三个算法共用这一条。

改成**分层网格采样**：每个轴最多 `PICKUP_SAMPLES = 24` 个点（大笔约 576 次采样，比原来少三个
数量级），权重仍是覆盖率本身，所以软边照旧算得轻。平均色本身是平滑量，网格与逐像素的结果在
1e-3 量级内一致；`cargo test -p photocraft-paint --lib` 272 passed。

`PC_TRANSPORT_DEBUG=1` 时日志多了 `[transport] measured N dabs over W×H px in X ms`，
但这一行已经随两阶段 API 一起删掉了：拾取不再是画笔自己的事。

## 混色只有一份实现：画笔直接调混合画笔的内核（2026-12-11 定案）

前面十几轮都在**重写**画笔的混色（载体反馈 → C3 位移 → 三算法各一套乱流），结果是"像不像混合
画笔"每次都要重新调，而且总差一截。定案的做法是**不写第二份混色**：

- `Transport` 只持有 `mixer::MixerState` + `MixerSettings`，`smudge_dab` 直接调
  `mixer::apply_mixer_dab_region(work, fp, fmt, None, &settings, &mut state, opacity, false)`。
- 起笔时 `state.begin_stroke(brush.color)`：笔在起笔时装满自己的颜色（混合画笔的 automatic Load）。
- **参数全部接到 dab 上**，因为 `Dab` 上的三个量是绝对值（面板滑块的百分比，或它自己的压感曲线
  在这一笔压力下的取值），而内核自己会乘 `Dab::mix`。所以 `MixerSettings` 里 wet/flow/load/mix
  全部写 1.0 当中性元，**不能**再乘一遍滑块 —— 第一次写的时候乘了，`mix·mix` 直接把混色乘成 0
  （"开了混色没反应"），压感曲线也被平方。
  - `Dab::mix_wet / mix_flow / mix_load` ← 混合面板的湿润/流量/载入（各带压感曲线）
  - `Dab::mix` = Transfer 的 Mix Jitter × `mix_strength`（Strength × Mixing Strength 曲线）
  - `Dab::alpha`（笔刷自己的 Flow，含压感）乘进 `MixerSettings.flow`：Flow 是画笔和混合画笔都有
    的那一个旋钮，所以它真的决定一个 dab 落多少
  - `Dab::opacity`（Transfer › Opacity，含压感）× 笔画 opacity = 内核的 `ceiling`
- 两阶段 API（`feedback_plan` / `mix_constants` / `lay` / `deposit` / `pickup_push` /
  `coverage_at` / `Pending`）与 `takes_backend` 的 GPU 分支全部删除：没有要先量后铺的东西了，
  `takes_backend` 恒 false。`crates/gpu/src/paint_transport.rs` 与 `.wgsl` 保留但无调用方，
  `crates/gpu/tests/it/paint_transport.rs` 一并删除（它测的是已删的 API）。

### 三种算法现在完全同一条路径

混合画笔只有一种行为，所以 V1/V2/V3 三个选项由同一个内核执行，**观感完全一致**（测试
`the_three_mixing_algorithms_are_one_kernel_and_paint_the_same` 断言三者逐像素相同）。
三个取值仍留在预设里，老文档不会因为枚举变化而丢掉设置。要再拉开差别，必须**在混合画笔里**先
做出差别，画笔才有东西可对齐 —— 反过来做（给画笔单独造三种）已经证明是死路。

### 三种算法是同一条内核的三档拾取速度（不是在改数学）

- **拾取速率**（`MixerSettings::pickup_rate`）：V1 = 混合画笔自己的 `PICKUP_RATE`(0.25)，V2 = 0.5
  （抓得更凶，拖得更长），V3 = 0.12（几乎不抓，留着笔上的颜色）。这一个参数就足以让三种明显不同，
  而且仍然是同一份内核代码。测试 `the_three_mixing_algorithms_drag_three_different_distances`。
- **向后取样（reach）试过，放弃了**：让拾取读"身后 N 像素"在硬边笔上几乎看不出（平移窗口的加权和
  不变），在软边上又会把**这一笔自己刚铺的颜色**重新抓回来 —— 采样用的是 `work`（含本笔的沉积），
  笔一走到自己尾巴上就开始复读自己的颜色。`apply_mixer_dab_region_offset` 的 `offset` 参数保留
  （混合画笔恒 [0,0]），但画笔不再使用。
### 混色车道决定像素，不与颜色车道分享

`render.rs::transported_output` 里的 `under(out, mix_value, weight, cover, 1.0)` 是"把混合结果
垫在笔刷颜色下面按比例混合"。混合画笔的像素**就是**笔画：目标层 + 这一笔已经落下的颜料，笔刷
颜色、拾取、`dep` 上限全在里面。所以改成 `out = mix_value`（`weights[0] > 0` 时整像素替换），
`under` 只留给独立的模糊管线，且模糊在混合**之后**作用（`pipelines` 里顺序固定）。

这条同时解释了"轻压把已经画过的地方擦掉"：分享像素时，轻压让颜色车道的覆盖率变小，而混合车道
的像素又基本等于未改动过的目标层，两者一混就把笔迹"透"了出来。混合画笔从不重画它刚混过的画布，
替换语义下的 `dep` 上限才是唯一的落色速度。

### 还差的：湿边在混色笔画上不出现（2026-12-11 未解决）

湿边是**覆盖**形状：`wet_pixel()` 用 `map.material_at()` + `WetEdgeSettings::alpha()` 把笔画内部
压薄、边缘压厚，颜色车道按这个覆盖率合成。混合车道的颜料是内核按 `fp.at()`（dab 的原始覆盖率）
落下的，拿不到覆盖图的湿边剖面；`under(..., cap = 1.0)` 在完全覆盖处整像素被混合车道接管，
所以上湿边等于没上。试过三种补法都不成立：给混合像素套 `material_color`（那只改颜色，不改
覆盖率，实测 0 差异，且有 `WetEdgeSettings` 时也一样）、把 `cap` 降到 0（覆盖率高的地方混合
让位，但 `paint()` 出来的 alpha 仍是 1，说明覆盖率车道在这条路径上也没被走到）。

真正的修法：**把湿边覆盖率喂进内核的落色**——`wet_pixel` 依赖 `self.cov` / `self.dual` /
`self.ctx`，需要从 `StrokeRenderer` 抽成自由函数，`LaneTransport::dab` 再把
`&dyn Fn(i32,i32)->f32` 传给内核，在 `k = fp.at(x,y) * dep` 上乘这个系数。同一处小改动也是
"混合画笔补全画笔参数"的地基（湿边、纹理、双笔同源）。

### 代价（写给下一个接手的人）

- 混合笔画不再继承覆盖车道的 `min(cov, opacity)` 收口，覆盖由内核的 deposit 链累加，所以
  "同一笔里 alpha 的绝对值"与普通笔画不完全相等（`mixing_must_not_take_over_pressure_flow_and_opacity`
  现在断言的是"仍在同一区间且压感仍然有效"，差了上限 0.15）。这是**混合画笔自己的数值**，不是回归。
- 画笔的 Flow 现在真的会压住混色的落色量（Flow 0.2 的混色就是淡淡一层）。同样是混合画笔的行为。


### 哪种实现快（2026-12-11 实测，RTX 3080 Ti / Vulkan）

`cargo run --release -p photocraft-gpu --example mix_probe --features native`，1200×1200、100 个 dab、
每个 dab 一块 320 px 的方框（160 px 圆头），同一份 carrier/dest 数据：

| 做法 | 100 dab 总耗时 | 每个 dab |
| --- | ---: | ---: |
| CPU，一行一 dab 框（rayon 并行），即现在 `render.rs` 的跑法 | 29.7 ms | 0.30 ms |
| CPU，整笔框 × 全部 dab（对照） | 80.8 ms | — |
| GPU，整笔框一次 dispatch（像素 × dab） | 1.3 ms | — |
| GPU，一 dab 一 dispatch，每次都 submit + poll(Wait) | 11.7 ms | 0.115 ms |
| **GPU，一 dab 一 dispatch，全帧一个 encoder、一次 submit** | **1.4 ms**（编码 0.4 + 提交 0.2 + 等 0.7） | **0.014 ms** |

三条结论，都能落到代码上：

1. **算力从来不是瓶颈**：整笔框里每个像素都跟 100 个 dab 比距离的"最笨"版本也只要 1.3 ms。
   纯计算这块 GPU 比 CPU 快 20 倍以上。
2. **杀手是逐 dab 的主机同步**：11.7 ms 里有 11.5 ms 是 `submit` + `poll(Wait)`。旧
   `paint_transport.rs` 每次预览刷新都走"上传整块 → dispatch → 读回 → 阻塞等"，所以它比
   CPU 混合画笔慢——不是 GPU 慢，是**一 dab 一次往返**。
3. **正确做法就是 ProCraft 的做法**：把一帧（乃至一整笔）的所有 dispatch 排进同一个
   `CommandEncoder`，一次 `submit`，笔中永不回读；状态留在显存里，抬笔才把受影响 tile 读一次。
   1.4 ms / 100 dab 就是这个形状的下限。

ProCraft 那份 `crates/procraft-gpu/src/canvas/smudge.rs` 值得照抄的只有四件事：按 dab 的
read reach 开窗（`carry_reach` / `plot_reach` 把窗压到实际读写的像素，绝不上传整层）、窗口
限制在 4 MB 以内、一帧一个 compute pass 排完、抬笔前不 `map_async`。它的数学是 C3 的载体
模型：`carry_cell` 里 `carried = mix(layer_at(pick), 上一格 carry, pull)`，`deposit` 里
`out = mix(work, carried, mask * alpha)`——**每像素一个载体，三种模式只是 pull / 落色速率的
三组常数**，这正是"三种模式数学上一致"该有的样子。

### 帧内那一次等待，与 region 长大时的上传（2026-12-11）

现在的形状是"一帧一次往返"，不是"一 dab 一次"：一帧里所有 dab 排进同一个 encoder，`submit`
一次，`poll(Wait)` 等回读，再把 `changed` 那一块写回 `region`。量级（3080 Ti 实测）：100 dab
的纯计算 1.4 ms，提交 0.2 ms，等待 0.7 ms，回读只取 `changed`（几十万像素、1–2 MB）约 0.1 ms。
合计每帧多出 **0.5–1.5 ms**，60 fps 预算 16.7 ms；同等工作量在 CPU 上是 29.7 ms。

有两处会真的变成"卡"，都已经处理或必须知道：

1. **`region` 长大时的整块重传**（已改）。`grow_to` 只向外扩，所以新矩形一定包含旧矩形，
   `Lane.uploaded` 记着 GPU 上那份像素对应的矩形，扩了只补新增的条带：上下两条是整行（行宽
   就是 buffer 的 stride），一次 `write_buffer` 写完；左右两条按行写。多笔长笔画不再每隔一段
   就传 10–128 MB。整块上传只剩三种情况：新 lane、`size` 变了、上一帧失败。
2. **`poll(Wait)` 阻塞 UI 线程，等的是整个队列**。这一帧的合成 pass 若已经提交，等待会把它也算
   进去。dab 数很少的帧（1–2 个）固定开销占比就高。

要彻底消掉这次等待，形状是"笔中永不回读"：混合直接改页上的那份像素、预览也从页上画，抬笔才
把受影响的 tile 读一次（ProCraft 的做法）。那是下一步，不是这版。

**踩到的坑**：WGSL 里 `var<uniform> mix: Mix;` 会遮蔽内置函数 `mix()`，报
`expected function name, found "mix"`。uniform 变量必须叫别的名字（现在是 `u`）。


### 两个把设备打掉的坐标 bug（2026-12-11，已修，有测试钉住）

**一、回读 offset 用了文档坐标当行号。** `changed` 是文档坐标，`copy_buffer_to_buffer` 的
offset 却是 `(cy*w+cx)*16`。只要 `region` 的原点不是画布左上角（笔画从页面中间起就是），
offset 就越过 `lane.pixels` 末尾 → wgpu 验证错误 `Copy at offset … overrunning the bounds of the
Source buffer` → **整个 device 被丢**（画布弹「已切换到 CPU 渲染」），回落 CPU 后接着画，屏幕上
就是「轻压力把已经画过的笔触擦掉了」。修法：offset 与行数一律减 `region.x0/y0`。测试
`paint_mix::a_region_that_does_not_start_at_the_corner` 用 `(40,40)` 起笔，退回旧算法必 panic。

**二、carrier 的初值是透明，被当成颜色拖进画面。** `carrier` 新分配是全 0，`carry` 里
`mix(under, kept, pull)` 于是第一次经过就是 `0.45 × under`，`deposit` 再把它混进像素 → 每次经过
都把画面往「透明」拉一点；压力越低、笔自身颜色越薄，这个淡化就越明显。修法是把 vec4 的第四
位当「这一格填过没有」：`mix(under, kept, pull * kept.a)`，写回时置 1；`deposit` 的权重乘
`carried.a`，alpha 通道保持图层自己的。CPU 孪生（`tests/it/paint_mix.rs` 的 `expected`）同步。

**测试覆盖**：`the_gpu_runs_the_same_carrier_the_cpu_writes_out`（逐像素对拍 2e-4）、
`a_second_frame_sees_what_the_first_one_left`（两帧=一帧）、`a_region_that_grows_keeps_its_buffer_in_step`、
`a_lane_survives_a_region_that_shrinks_and_grows`、`a_region_that_does_not_start_at_the_corner`。



## 七、画笔的混色 = 混合画笔的内核，搬进 GPU（2026-12-11 晚）

前面几轮一直想"给画笔补一个 GPU 版的混色"，做出来和混合画笔手感不一样，而且开混色后轻压力
会把画过的笔触擦白。根因不在调参，在架构：

**混合画笔的混色不是"在颜色上再叠一层"，它自己就是画笔。** `mixer.rs` 的
`apply_mixer_dab_region_offset` 每次 dab 做三件事：采样尖端下的画布、把拾取井朝那个颜色走一步、
把"储液罐（笔刷色）× wr + 拾取井 × wp"按 `dep = min(wr+wp,1)·flow·ceiling` 落到画布。颜色从
**reservoir** 进来，不从颜色通道进来。所以混合画笔的颜色输出是关的，像素只有一份真相。

画笔开混色时，颜色通道仍然在画，混色车道是一个"落笔前图层的副本 + 混色输出"，合成时又用
`cap = 1.0` 把整像素替换成车道像素 —— 压力一轻，车道的 `dep` 很小、像素几乎还是落笔前的底色，
替换上去就是"把颜色擦掉"。**这就是那个反复出现的 bug，它是必然结果，不是精度问题。**

所以这一轮把整个内核搬进 GPU，并且让合成遵守同一个前提：

1. `paint_transport.wgsl` 三个 entry，逐项对应 `mixer.rs`：
   - `sample_pass`：stride 遍历 bbox，`acc += rgb·(c·a)`、`asum += c·a`、`wsum += c`，定点 1/1024
     原子累加（多个 workgroup 可以同时算）。
   - `well_pass`：一遍 invocation。`canvas = acc/asum`、`ca = asum/wsum`；井没填过就直接取 canvas，
     否则 `well = mix(well, canvas, rate·ca)`；`paint = (reservoir·wr + well·wp)/(wr+wp)`；
     `dep = min(wr+wp,1)·flow·ceiling`。写完把 sums 清零。
   - `lay`：`pixels[i] = mix(here.rgb, paint.rgb, clamp(c·dep))`，alpha 保持图层自己的。
2. `MixDab` 现在携带 `MixParams { rate, reservoir, wr, wp, flow, ceiling }`，由
   `Transport::mix_params()` 按混合画笔的口径算好（`PICKUP_RATE = 0.25`，V2 0.5、V3 0.12，
   三者都是 `× wet`）。
3. **合成**：一笔里有混色 dab 时，`LaneTransport::mix_owns_colour` 置位，合成基底从"颜色车道的
   输出"退回 `destination` —— 颜色车道不再垫在下面，混色车道就是这一笔的全部。颜色由 reservoir
   出，和混合画笔逐字一致。没有混色 dab 的帧、以及没有 GPU 后端的会话，行为不变。

### 这一轮踩到的两个新坑（都有测试钉住）

- **`sample_pass` 的 stride 用了组大小**：`global_invocation_id.x` 已经是全网格唯一的线程号，
  `i += 256` 会让第 0 组的线程走进第 1 组的像素、和第 1 组自己的线程重复累加。441 像素的 dab
  偏差 0.0062（约 6 个定点 LSB），肉眼看不出来，但对拍测试精确地指在同一个像素上。
  改成 `i += 256 * num_workgroups.x`。**这是"看起来对、算出来差一点点"的典型。**
- **一个 compute pass 里连跑多个 dab 不保证写后读**：下一个 dab 的 `sample_pass` 必须看见上一个
  dab 的 `lay` 写进去的像素。现在每个 dab 一个 pass（pass 边界才有 barrier）。三个 dispatch 的
  编码开销可以忽略。

### 性能模型（不变）

一帧一个 encoder、一次 submit、一次 `poll(Wait)`、只回读 changed 区；每 dab 三个 dispatch。
实测探针：GPU 一 dab 一 dispatch、全帧一个 encoder 是 **1.4 ms / 100 dab = 0.014 ms/dab**，
CPU 逐 dab 框是 **29.7 ms / 100 dab = 0.30 ms/dab**。瓶颈从来是逐 dab 的主机同步，不是算力。

## 2026-12-12：GPU 混色从来没真正跑过——shader 编译不过

用户反复报"画笔的混色非常卡""混合画笔走 CPU 比画笔的混合还快，这一定是代码有问题"。查下去，
**用户是对的，而且比"慢"更糟：GPU 混色一次都没执行过。**

### 根因

`crates/gpu/src/paint_transport.wgsl` 从写出来那天起就编译失败，`Device::create_shader_module`
直接 `Validation Error` → `wgpu_core.rs:1084` panic。三个错：

1. `move` 是 WGSL 保留字（`struct Params` 的字段名）；
2. `target` 是 WGSL 保留字（`pc_transport` 的局部变量）；
3. 入口函数叫 `fn mix`，与内置 `mix()` 同名——`pc_sample` 里的 `mix(c00, c10, f.x)` 会被解析成
   递归调用自己，参数个数都不对。

`GpuTransport::mix` 每次建 pipeline 失败 → 返回 `false` → `flush()` 静默走 CPU 的
`transport_region`（逐像素双线性 + 每帧 64 MB `frame_sample` 整拷）。所以"GPU 车道"实际上是
"每帧一次 CPU 全分辨率重算 + 64 MB memcpy"，比纯 CPU 的混合画笔慢是必然的。三处名字改掉
（`move → travel`、`target → aim`、`fn mix → fn pc_mix`）之后 shader 一次通过。

### 顺手砍掉的两笔每帧开销

- `flush()` 里 `frame_sample.extend_from_slice(&self.region.data)`：每帧整块拷贝，全屏文档
  400 万像素 × 4 通道 × 4 B = 64 MB。现在只拷本帧 `changed` 的矩形行；长度变化（region 重建）
  时才整拷。
- `paint_transport.rs` 每帧 `upload_all(sample, frame.current)`：同样整块上传。现在首帧
  （`upload || !current`）全量初始化，之后只 `upload_rect(changed)`。
  —— 第一版把首帧也改成只传 changed，`sample` 其余部分是未初始化内存，
  `a_second_frame_lays_over_the_first` 立刻红（分两帧与一帧差 0.x），正好证明 tile 必须整块起步。

### 教训（写进规矩）

- **"GPU 路径"必须有断言证明 backend 真的跑了**，不能靠 `Option`/`bool` 静默回落。回落只在
  backend 缺失时允许，并且要 `log::error!` 一次。这次没有日志，于是"慢"被归因到算法，来回改了
  五轮。
- WGSL 是严格语言：保留字（`move`、`target`、`ref`、`type`…）与内置名（`mix`、`select`、
  `smoothstep`…）都不能当标识符。写 shader 时先用 naga 校验，不要等到真机。
- 对拍测试要在**同一进程里真的建出 device**（本机 Vulkan/RTX 3080 Ti 可以），不要 `let Some(gpu)
  = gpu() else { return }` 静默跳过——跳过等于没测。

### 现在的状态

- `cargo test -p photocraft-gpu --test it paint_mix -- --test-threads=1` → **4 passed**（含跨帧、
  非零原点、区域伸缩三例，CPU/GPU 差在 TOL 内）。
- `cargo test -p photocraft-paint --lib procraft::` → 14 passed。
- 混色面板的 `strength/length/water/blur_strength` 已写进 `procraft::brush()` 的
  `wet_dilution/wet_charge/wet_pull/wet_blur`：ProCraft 的 stroke builder 只产 stamp
  （`Stamp::pick_up` 恒 `None`，拾取在它自己的 GPU canvas 里做），所以 `draws()` 仍把混色笔画留在
  本 app 的 transport；映射留着，等 ProCraft 的 canvas 接进来直接可用。

### 轻压回退的根因：CPU 兜底从 snapshot 采样，而不是帧初画面

`LaneTransport::dab` 里 `lifted = tap(&self.snapshot, center - shift)`：`snapshot` 是**笔画开始前**
的层，也就是裸画布。轻压返回时 `carried`/`tint` 因此拿到的是画布蓝、alpha 1，`pc_transport` 的
cap 变成"可以拖进满 alpha 的画布色"，于是蓝一点点压回红笔迹上，观感就是"轻压把颜色擦白"。
GPU 侧一直是对的（`pc_sample` 读 `sampleTile`，即帧初结果），错的是 CPU 兜底这一行——所以这
个 bug 只在 GPU 没跑起来（shader 编译失败，见上一节）时出现，正好对上用户说的"只有开混色才有"。

改成 `tap(&self.region, ...)`（帧初 + 本帧已落的 dab），与 C3 的 `sampleCarrier` 一致。
核心回归 `a_lighter_pass_never_erases_what_a_mixing_stroke_already_painted` 转绿（此前一直红）。

## 2026-12-12（第二次）：混色后端换成 ProCraft 的 carry 窗口

用户判定"一直在修补旧代码"，要求直接搬 ProCraft 的 canvas + smudge。旧的 `paint_transport.wgsl`
（C3 的逐 dab 双线性采样）整体让位给新模块 `crates/gpu/src/smudge.{rs,wgsl}`，`set_process_mix`
现在装的是 `smudge_slot`。

**为什么旧内核"像涂布不像搬运"**：它的 `pc_sample` 每个 dab 都从帧初的 `sampleTile` 重新采样，
上一 dab 拾起的颜料没有任何地方保存。ProCraft 的 smear 靠的是 `carry`：一张 256×256 的格子，
锚在笔尖中心，每 dab 从图层重读一次、按位移场扭曲，再与上一 dab 的 carry 按 `pull` 混合
（`kept` 决定窗口里哪部分继承）。颜料因此在笔尖内部连续流动。

**搬过来的部分**（`smudge.wgsl`）：
- `cs_carry`：`at = anchor + warped((c - middle + 0.5) * scale)`，从 `pixels` 双线性采样；窗口内
  `max|off| <= kept` 的格子按 `pull` 混入上一 dab 的 carry；`paint_rate` 把笔刷色混进 carry。
- `carried_at`：文档像素 → 窗口坐标 → carry 双线性。
- `cs_deposit`：`shape`（tip 的 rim + soft）乘 `alpha`、`amount`，`mix(here, moved, m)`；笔刷色
  以 `bias` 单独合成（`laying=1` 时 1.0，搬运时 0.1），不再乘第二遍 coverage。
- 参数对齐：`scale = max((radius+1)/127, 1)`、`half = clamp(ceil(reach/scale),1,127)`、
  `pull = 0.96`（ProCraft 的 `0.75^0.125`）、第一个 dab `kept = -1`（整窗从图层取）。

**去掉的**：grain、paper、plots、wet pass、selection、dual、blur、dull、`sampleTile` 与
`snapshot` 的每帧上传。旧内核每帧要传三张全 region 缓冲（pixels/snapshot/sample），新内核只传
本帧 dab 覆盖的那块。

**验证**：`crates/gpu/tests/it/smudge.rs` 四条，串行跑全绿——
铺色铺的是笔刷色、搬运拖的是拾起处（左移 6 px）的画布色、轻压（amount 0.03）移动 < 0.08、
第二 dab 带的是第一 dab 拾起的颜料而不是它脚下的画布。

**尚未对齐**：颜色输出的混合模式 / 颜色动力学 / 笔刷不透明度在混色分支仍不参与（`mix_owns_colour`
时 `deposit` 整条跳过，lane 的 `bias` 染色代替它）；湿边走 `material_color`，在。
