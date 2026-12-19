# 湿边 × 混色/模糊冲突：失败尝试记录（2026-12-19）

## 结论与当前状态

- 问题：开启 **湿边（Wet Edges）** 后，混色（涂抹/transport）和模糊的效果仍不正常；混色、模糊、湿边各自单独开启都正常。用户确认这是湿边与混色/模糊的输出合成冲突，不是强度或曲线问题。
- 硬约束：**禁止再修改任何强度语义、曲线或最大压力行为**（用户已明确否决“改强度”的方案）。
- 处理结果：`engine-0235` 已回退到 `6d6fdcc77c`，`crates/paint/src/{render,transport,brush_tests}.rs` 与 `6d6fdcc77c` 完全一致；本次只新增本记录文档。
- 失败尝试完整保留在备份分支 **`backup-wet-mix-20261219`**（指向 `d72598381e`，已推到 `origin`）。
- 回退前相关提交链：`6d6fdcc77c` → `2db5a353b8` → `74cfcc5cdd` → `d72598381e`。

## 失败尝试一览

| 提交 | 方案 | 结果 |
|---|---|---|
| `2db5a353b8` fix(brush): 最大压力下涂抹/模糊不再被颜色沉积覆盖 | 在 `render.rs` 增加颜色沉积阶段的输出混合（`mix_deposit_toward_lane`、`deposit_color_follow`）；同时在 `transport.rs` 中用 `MIX_STRENGTH_REFERENCE = 10` 把 V1/V2/V3 的 transport 强度统一 `/10` 归一化 | **被用户否决**：改强度语义是错的。`74cfcc5cdd` 已回滚 `transport.rs` 的缩放，但保留 `render.rs` 的颜色沉积混合 |
| `74cfcc5cdd` fix(brush): keep mix/blur output combined without rescaling strength | `transport.rs` 恢复到 `6d6fdcc77c` 原始强度语义；`render.rs` 保留 `deposit_color_follow(d) = max((mix_strength / 10).clamp(0, 1), blur_strength * 0.5)`，在 `deposit_mask` / `deposit_color_region` 中把笔色向 lane 混合后再 `over_native` | 聚焦回归测试通过并出过 `pressurefix2` exe，但用户反馈：**只要开启湿边，混合和模糊仍有问题** |
| `d72598381e` fix(brush): wet edges shape pigment without diluting smudge/blur transport | 在 `LaneTransport` 增加平行的纯 transport 底图 lane（`base`、`base_state`、`base_blur_state`、`base_region`、`base_window`），只做 blur/smudge、不做颜色沉积；单 lane 合成改为 `out = T + f × (L − T)`（`T` = 纯 transport 底图，`L` = 含笔色沉积的 lane，`f` = 湿边覆盖率）；`color_output = false` 时直接输出完整 transport；新增测试 `wet_edges_do_not_dilute_smudge_or_blur_transport` | 新测试与既有聚焦测试通过并出过 `wetfix` exe，但用户反馈：**仍然不行，湿边和涂抹、模糊有冲突**。整次尝试判为失败并回退 |

## `d72598381e` 诊断到但未真正解决的点

- 诊断定位到旧合成 `transported_output` 中湿边系数 `factor = coverage_at / cov` 会乘在整条 lane 的差值上：`destination + (primary − destination) × factor × opacity`，因此涂抹/模糊造成的传输变化也被湿边透明度压薄。
- 并行纯 transport 底图方案理论上应把湿边只作用在颜料层，但实际仍无法满足用户对湿边 + 涂抹/模糊组合的预期，说明问题不只在这一处乘法，或底图 lane 的 transport 状态/合成顺序仍与 C3 的真实管线不一致（尤其是湿边下透明像素、V1 冻结 carry、颜色沉积与 transport 的先后关系）。
- 在此之前较早的文档笔记 `docs/custom/PAINT-GPU.md`（2026-12-11“湿边在混色笔画上不出现”）也已记录：真正方向应是把湿边覆盖率喂进混合内核的落色（`k = fp.at(x,y) * dep` 乘湿边系数），而不是在最终合成阶段事后套整层遮罩；当时试过的三种补法（`material_color`、降 `cap` 等）均不成立。该笔记属于 GPU/混合内核路线，与本次 CPU `LaneTransport` 的具体架构仍需对齐核实。

## 相关文件与测试背景

- 本次失败尝试只涉及：`crates/paint/src/render.rs`、`crates/paint/src/transport.rs`、`crates/paint/src/brush_tests.rs`。
- 回退后工作区原有的未提交改动（SSSP、GPU、UI、颜色等）未动，不属于本任务。
- `6d6fdcc77c` 原有的 `photocraft-paint --lib` 测试基线为 15 个既有失败（工作区既有未提交改动导致，与湿边/混色无关）；提交 `d72598381e` 时全量 paint lib 为 177 passed / 15 failed，新增回归测试本身通过，但仍未解决真实交互中的湿边冲突。

## 下一步注意

1. 不要再从 **强度、曲线、压力归一化** 入手；也不要恢复 `2db5a353b8` 的 `/10` transport 强度缩放。
2. 先以最小复现固定“湿边开启 + 单独涂抹 / 单独模糊 / 涂抹+颜色输出”的期望像素关系，再决定是否重构落色路径。
3. 若回到 `PAINT-GPU.md` 所说的“把湿边覆盖率喂进落色内核”路线，需要先核对 CPU `LaneTransport` 的 dab/批处理顺序与 GPU 混合内核的差异，避免再次在最终合成阶段套整层湿边遮罩。
4. 用户当前画笔配置为单 lane（dual off）、Normal 模式、V1、颜色输出开、湿边开、涂抹与模糊默认启用；验证时优先用这套配置复测。