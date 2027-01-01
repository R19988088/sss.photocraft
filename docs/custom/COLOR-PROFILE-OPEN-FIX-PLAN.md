# 色彩配置读取缺口排查与「打开发灰」修复计划

- 日期：2027-01-01
- 仓库：`source/sss.photocraft`
- 分支/基线：`engine-0235` @ `ec168ebac9`（当前工作树有未提交改动，本计划只读分析，未改代码）
- 关联文档：`docs/hardware-parity.md`（§色彩管理）、`docs/target-app-parity.md`、`docs/custom/SSSP.md`
- 状态：**仅计划，未改代码**
- 用户反馈：同一张图在 Photoshop 里打开很鲜艳，在 PhotoCraft 里打开发灰。

---

## 0. 结论速览

**不是「所有格式都不读 ICC」**：PSD/PSB、JPEG（APP2）、PNG（iCCP）、TIFF（34675）、WebP（ICCP）、HEIF/AVIF、KRA/XCF/ORA 都会读内嵌 ICC，且默认策略 `policyRgb = preserve` 会保留它。真正会让 PhotoCraft 比 Photoshop「发灰」的缺口有 3 个主因 + 4 个边界问题：

| # | 缺口 | 位置（证据） | 后果 |
|---|---|---|---|
| **A（主因，Windows 必现）** | **Windows 不读显示器 ICC**：Monitor Profile=`auto` 永远落到 sRGB | `apps/photocraft/src/monitor_profile.rs:24-34`（非 macOS 返回 `None`）；`crates/engine/src/display_color.rs:172-187`（`Unsupported` 注明含 Windows）、`:338-404`（fallback sRGB）；文档自认 `docs/hardware-parity.md:55`、`docs/target-app-parity.md:84` | Photoshop 按 Windows 显示器 ICC 显示；PhotoCraft 把宽色域文档（Display P3 / Adobe RGB / ProPhoto / 相机 RAW）硬压进 sRGB，饱和与对比下降 → 发灰。Win11 HDR / 自动颜色管理（ACM）开启时更明显（PS 有 HDR/EDR，本项目缺失：`docs/hardware-parity.md:56`） |
| **B（主因，工程文件）** | **`.sssp` 工程不保存/不恢复文档 ICC** | `crates/io/src/sssp.rs:1359-1361`（JSON 导入 `Document::new` 无 `icc_profile`）、`:1440-1451`（SQLite 导入同样）、`:2901-2956`（导出只写 `canvasDPI` / `layers` / `groups`，无 ICC） | 把 P3/AdobeRGB 图存成工程再打开，像素值原样保存但被当成 sRGB → 一打开就发灰，且等于丢失配置（再导出其他格式也丢） |
| **C（主因，PNG）** | **PNG 只读 `iCCP`，不读 `cICP` / `sRGB` / `gAMA` / `cHRM`** | `crates/codecs/src/codecs/png.rs:580`（只取 `info.icc_profile`）；`crates/io/src/flat.rs:292-294` 注释「a PNG never does」（实际 `png 0.18.1` 已解析并暴露 `coding_independent_code_points` / `srgb` / `gama_chunk` / `source_chromaticities`） | 带 `cICP`（Display P3、HDR）的 PNG 被当作未标记 → 当 sRGB 显示 → 发灰。`sRGB` chunk 也被忽略：若用户工作空间不是 sRGB，会被误当工作空间 |
| D（边界） | 内嵌 ICC **解析失败**时静默当「未标记」 | `crates/engine/src/cmd/color_cmds.rs:276`、`:331`（`profile_from_bytes(b).ok()` 失败 → 走 `None` 分支，报告为 missing/untagged）；`:307-316`（工作空间不是默认 sRGB 时直接覆盖 `doc.icc_profile`） | 不常见/不支持的 ICC（特殊 class、损坏）没有提示，直接按 sRGB 显示 |
| E（边界） | 显示变换构造失败时**静默显示未管理像素** | `crates/ui-egui/src/canvas/display.rs:103-115`（`Err(_) => (None, 0)`），`:69-74`（`None` 直接 `buffer_to_image`） | 任何 `Transform::new` 失败都退回裸值，宽色域文档同样发灰且无报错 |
| F（边界） | EXIF `ColorSpace = 2`（Adobe RGB）不识别 | `crates/codecs/src/exif_color.rs:1-6,23-24`（只认 `1 = sRGB`）；`crates/engine/src/cmd/color_cmds.rs:261-267` | 没有 ICC、只写 EXIF AdobeRGB 的 JPEG/TIFF 被当 sRGB |
| G（可用性） | Color Settings 的 Monitor Profile 菜单不列已装 `.icc` | `crates/ui-egui/src/dialogs/filter_dialog.rs:763-781`（`installed_filter` 只给 `workingRgb/Cmyk/Gray` 列已装配置，没有 `monitorProfile`）；`crates/engine/src/cmd/color_cmds.rs:1303`（命令本身接受 `.icc` 路径） | Windows 用户无法在界面上手动选显示器 `.icm` 绕过 A，只能走自动化命令 |

**修复顺序建议**：先做 §1 的 5 分钟定位确认用户样本属于 A/B/C 哪一类 → 然后 P0（A：Windows 读屏 + ACM/HDR 判定）→ P1（C：PNG cICP/sRGB chunk）→ P2（B：SSSP 持久化 ICC）→ P3（D/E/F + 对话框可选 `.icm`）→ 统一验收（§5）。

---

## 1. 先定位：用户样本属于哪一类（不改代码即可做）

1. 打开 Help › System Info（或看 Edit › Color Settings 的 Monitor profile 说明）：Windows 上当前应为
   `sRGB (fallback: this platform doesn't report display profiles)` —— 证实 A 的显示侧兜底存在。
2. 临时绕过 A 做 A/B：用自动化执行 `edit.colorSettings {"monitorProfile": "<本机显示器 .icm 的绝对路径>"}`，重开同一张图。
   - 立刻变鲜艳 → 问题主要在 A（显示器配置未读 / HDR 状态）。
   - 仍然发灰 → 进入第 3 步看文档 ICC。
3. 看文档 ICC 是否真的进了 `Document::icc_profile`：
   - 原图是 PSD/JPEG/WebP/HEIF 却发灰：核对内嵌配置是否存在且能解析（D）；若是 `.sssp` → 直接是 B；若是 PNG 且只有 `cICP`/`sRGB`/`gAMA` chunk → 直接是 C。
   - 用 Edit › Assign Profile… 手动指到同一配置，若立刻变鲜艳，说明是「读取/解析/显示」链路问题而不是像素问题。
4. 本机线索：当前 Windows 颜色目录里可见 `CC_HDR_p3.icm` 与 `HDR 校准配置文件 *.icc`，显示器为 `BenQ PD2725U`。若系统正开着 **HDR** 或 **自动颜色管理 (ACM)**，还要计入 `docs/hardware-parity.md:56` 的「无 HDR/EDR 输出」：PS 走高级颜色/WCG 输出，PhotoCraft 只提交 8-bit sRGB 表面，Windows 再做 SDR→HDR 映射，整屏观感会偏灰。

> 验证完成后把结论写进本文档末尾的「定位记录」，再按对应阶段动代码。

---

## 2. 为什么现有机制接不住（关键链路）

1. **读屏入口只在 macOS/X11**
   - `detect_async()` 在 `#[cfg(not(target_os = "macos"))]` 分支直接 `None`（`monitor_profile.rs:24-34`）；`main.rs:553-556` 把 `read_displays` 设成 `monitor_profile::detect_async`，Windows 下恒为 `None`。
   - `monitor_status::start`（`crates/ui-egui/src/monitor_status.rs:189-195`）拿不到读屏函数就返回，`monitor_detection` 保持 `Unsupported`。
   - `apply()`（`monitor_status.rs:201-239`）只对 `Failed` 弹一次「Display profile not used」提示，`Unsupported` 不提示；只有 Color Settings / System Info 的摘要行会写 `fallback`。
   - `resolved_monitor`（`display_color.rs:356-363`）：`auto` + 无显示数据 + `Unsupported` → `Err("this platform doesn't report display profiles")` → sRGB。
2. **显示变换**
   - `canvas_display_for`（`display_color.rs:413-444`）：源 = 文档 profile（RGB），目标 = 显示器 profile（Windows 回落 sRGB），intent=相对比色 + BPC。宽色域文档在这一步被压进 sRGB；`is_identity` 对 sRGB→sRGB 返回 true，所以普通 sRGB 文档完全不受影响（修复不能破坏这个快路径）。
   - GPU 走 33³ LUT / matrix-shaper（`crates/ui-egui/src/canvas/display.rs:291-327`），CPU 走 `CanvasDisplay::to_rgba8`。两路都依赖 `monitor_for()`。
3. **打开策略本身是对的**
   - `open_policy` / `open_question` / `resolve_open`（`color_cmds.rs:256-370`）：有可解析内嵌 ICC 且与工作空间不同 → 默认 `preserve`（保留），会弹「Embedded Profile Mismatch」。默认工作空间 sRGB（`color_cmds.rs:140-143`），默认不问缺失（`:151`）。
   - 问题不在「打开策略把宽色域转成 sRGB」，而在「解析失败静默降级（D）」「显示端没有显示器 ICC（A）」「工程/格式层把配置丢了（B/C）」。

---

## 3. 修复方案（按优先级分阶段）

### P0 — Windows 显示器 ICC 读取 + ACM/HDR 判定（解决 A）

**新增**：`apps/photocraft/src/monitor_profile/` 下 `windows.rs`（或同文件内 `#[cfg(target_os = "windows")]` 模块），实现 `detect() -> Detection`，并把 `detect_async()` / `spawn_reader` 的 `cfg` 扩到 Windows。

**读取步骤（优先安全 Win32 API，沿用项目已有 `windows-sys` 依赖风格，新增 `Win32_Devices_Display`、`Win32_Graphics_Gdi`、`Win32_UI_HiDpi`、`Win32_System_LibraryLoader` 等 feature；不引入新 crate 更好）**：

1. `GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS)` + `QueryDisplayConfig` 枚举 active path。
2. 每个 path：
   - `DisplayConfigGetDeviceInfo(DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME)` → `viewGdiDeviceName`（如 `\\.\DISPLAY1`）
   - `DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME` → `monitorFriendlyDeviceName`、`monitorDevicePath`
   - `DisplayConfigGetDeviceInfo(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO)`（type 9，返回 `value` 位：bit0 supported / bit1 enabled / bit2 wideColorEnforced），必要时用新版 `GET_ADVANCED_COLOR_INFO_2` 读 `activeColorMode`
3. 取 ICC：
   - 首选 `WcsGetDefaultColorProfile`（`mscms.dll`，scope `WCS_PROFILE_MANAGEMENT_SCOPE_CURRENT_USER`，`CPT_ICC`，`deviceName = viewGdiDeviceName`，按返回的 `needed` 二次调用），读文件字节（限制大小，必须是普通文件）。
   - 失败回退 `CreateDCW(L"DISPLAY", viewGdiDeviceName, ...)` + `GetICMProfileW` → 读文件；再失败该显示器 `icc = None`。
   - ⚠ 本机试探时直接对 `\\.\DISPLAY1..4` 调 `WcsGetDefaultColorProfile` 返回 `ERROR_FILE_NOT_FOUND`，所以实现必须保留 `GetICMProfile` 回退，并在真机日志里打出每一步的结果。
4. 显示器 `frame`：`MonitorFromRect`/`GetMonitorInfoW` 的 `rcMonitor` 是**物理像素**、原点在主屏左上、y 向下；`display_color::Display.frame` 要的是 **OS points**（`monitor_status::window_frame` 用 `pixels_per_point / native_pixels_per_point` 换算），需除以该显示器的缩放（`GetDpiForMonitor` 或 `GetDeviceCaps(LOGPIXELSX)` 的 `dpi/96.0`）。多显示器负坐标保持原样。
5. `id`：用 `(target.adapterId, target.id)` 稳定映射成 `u32`（如 `target.id` 为主、adapter 低位混合）；不要用会变的 path 下标。
6. `profile_name`：优先显示器 ICC 的描述/文件名（与 Windows「颜色管理」一致），拿不到用 `monitorFriendlyDeviceName`。

**关键：ACM / HDR 时不能叠加显示器 ICC（防双重变换）**

- 若 `advancedColorEnabled`（HDR）或 `wideColorEnforced`（ACM 强制宽色域）为真：DWM 已经把普通 sRGB 表面映射到显示色域/亮度。此时 PhotoCraft 再套显示器 ICC 会二次变换（过饱和/偏色），所以该显示器应视为「系统已接管」：**不提供 `icc`（或提供一个标记字段）并给出明确 reason**，画布保持 sRGB 提交流程。
- 实现方式二选一（推荐 a）：
  - a. `display_color::Display` 增加 `icc_note: Option<String>`（或 `os_managed: bool`），`resolved_monitor` 在 `shown.and_then(|d| d.icc.clone())` 为 `None` 且该字段存在时，reason 用该说明代替 `"{} has no ICC profile"`（`display_color.rs:359`）。
  - b. 扩展 `MonitorDetection`/reason 枚举；改动更大，不急。
- 该场景的文案（新增 i18n key，中英同步 `crates/ui-egui/src/i18n/*.tsv`）：
  `"The display is managed by Windows HDR / Auto Color Management; the canvas is submitted as sRGB."`
- 真正的 HDR/WCG 表面输出（16-bit float/10-bit swapchain、DXGI 颜色空间声明）不在本计划范围，记入后续「HDR/EDR output」议题（对应 `docs/hardware-parity.md:56`）。

**接线与行为**

- `detect_async()` 在 Windows 返回 `Some(spawn_reader(detect))`；`spawn_reader` 的 `cfg(any(target_os = "macos", target_os = "linux"))` 扩为含 `windows`。
- `main.rs:430-434`、`:549-556` 的非 Linux 分支已使用 `detect_async`，无需改逻辑；启动时会 `pending()` 置 `Pending`，UI 先按 sRGB 渲，读屏回来后 `apply()` → LUT 失效重建（`display_signature_for` 以 monitor `content_hash` 参与 key，天然触发）。
- 重读触发沿用 `monitor_status` 现有机制（回焦、显示布局/分辨率变化、Color Settings 打开、30 s 节流，`monitor_status.rs:109-124`）；Windows 上切换 HDR/ACM 后回焦会重读。
- 失败路径：`detect()` 返回 `Err(reason)` → `set_displays` 置 `Failed` → `apply()` 弹一次「Display profile not used」并提示到 Color Settings 手选（与 macOS/Linux 行为一致）。

**验收**

- 宽色域显示器、关 HDR/ACM、系统已给显示器关联 ICC（如 OEM `.icm` 或校色 `.icm`）：System Info 显示 `auto`，打开 Display P3/Adobe RGB 图片与 PS 观感一致，明显比修复前鲜艳。
- 同一台机器开 HDR 或 ACM：状态显示「系统已接管」的 reason，不出现二次过饱和/偏色。
- 显示器全部为普通 sRGB 且 ICC ≈ sRGB：`is_identity` 命中，GPU/CPU 路径与原行为、性能一致。
- 断开/切换显示器、改默认 ICC：回焦后自动重读并刷新画布。

**工作量估算**：0.5–1 天（含纯函数单测与真机验证）。

---

### P1 — PNG 读取 `cICP` / `sRGB` / `gAMA` / `cHRM`（解决 C）

**现状**：`crates/codecs/src/codecs/png.rs:579-598` 只在 `PngExtras` 里带 `icc_profile`；`img.icc = extras.icc`（`:606`）。`flat.rs:293` 注释把 PNG 排除在 CICP 之外。流式大图路径（`PngExtras` → `flat.rs` banded 路径）同样只看 `icc`。

**改法**

1. `png.rs` 读取 `reader.info()` 后，除 `icc_profile` 外记录：
   - `info.coding_independent_code_points`（`png 0.18.1` 的 `Cicp` 字段：`color_primaries` / `transfer_function` / `matrix_coefficients` / `is_video_full_range_image`）→ 转成 `photocraft_codecs::cicp::Cicp`，写入 `img.cicp = Some(...)`（`Image` 已有该字段，HEIF 路径在用）。
   - 无 `iCCP` 时，`info.srgb.is_some()` → 明确标记为 sRGB（建议直接赋 `Builtin::Srgb.profile().to_bytes()` 到 `img.icc`，避免工作空间不是 sRGB 时被误当工作空间；`gAMA≈1/2.2 + cHRM≈sRGB` 同理）。
   - `iCCP` 与 `cICP` 同时存在时的优先级按 W3C PNG 3rd edition 规范在实现前确认（建议保持 `iCCP` 优先，不改变现有行为）。
2. `cICP` 仅处理 `matrix_coefficients == 0`（RGB 直接编码）且 `full_range == true`；否则忽略并写入 `warnings`（避免把 YCbCr 值当 RGB）。
3. `PngExtras` 增加 `cicp: Option<Cicp>` 与 `srgb_chunk: bool`，两条路径（整图 `decode_png`、流式 banded `flat.rs:940-1010`）都往 `Image`/`Document` 传递；`flat.rs:292-301` 的注释与条件改为「PNG 也可带 CICP」。
4. `cicp_profile()`（`flat.rs:318-327`）已能把非 sRGB primaries 的 CICP 映射成内置 profile（`photocraft_cms::builtin::cicp_rgb`），P3-D65 + sRGB transfer 会得到 Display P3 profile；无需新写色彩数学，只需前端把 CICP 送进来。注意它目前对「BT.709 primaries + SDR transfer」返回 `None`（未标记）；因默认工作空间就是 sRGB，观感不变，但若用户 `workingRgb != srgb` 建议改为显式赋 sRGB（与第 1 条 `sRGB` chunk 一致）。

**测试（`crates/codecs` + `crates/io`）**

- 手写最小 PNG：仅 `cICP`（primaries=12 P3-D65、transfer=13 sRGB、matrix=0、full_range=1），断言解码后 `doc.icc_profile` 为 Display P3 或 `img.cicp` 被识别；在 engine 层断言 `canvas_display_for` 产生非恒等变换（doc P3 → monitor sRGB）。
- 仅 `sRGB` chunk 的 PNG：`workingRgb=display-p3` 时仍按 sRGB 解释（而不是被当 P3）。
- 仅 `gAMA=1/2.2` + `cHRM`（sRGB 原色）的老 PNG：按 sRGB 处理。
- 带 `iCCP` 的 PNG 行为保持原样（回归）。
- 流式大 PNG（触发 banded 路径）与整图路径结果一致。

**工作量估算**：0.5 天。

---

### P2 — `.sssp` 工程持久化文档 ICC（解决 B）

**现状**：`sssp.rs` 两条导入路径（`import_json:1340-1392`、`import_project:1433+`）都用 `Document::new(..., ColorMode::Rgb, SampleType::F32)` 且从不设置 `icc_profile`；`export:2901-2956` 只写 `canvasDPI`、`layers`、`layerOrder`、`groups`、`activeLayerID`。图层像素以 F32 存在**文档色彩空间**里，所以配置丢失只是「标签」丢失，但显示与后续导出都会按 sRGB 解释。

**改法**

1. `export()`：把 `doc.icc_profile` 以 base64 写入 metadata 的自有命名空间，例如
   `project.metadata["photocraft"] = { "version": 1, "colorProfileBase64": "<...>" }`（不放在顶层旧键旁，降低与 C3 未知键冲突的风险；若确认 `photocraft_sssp` 的 metadata 是任意 JSON 且 C3 忽略未知键，也可用顶层键）。只在 `icc_profile` 非空时写。
2. `import_json` 与 `import_project`：读 `metadata["photocraft"]["colorProfileBase64"]`（兼容顶层回退名），base64 解码后 `document.icc_profile = Some(bytes)`；超过大小上限（如 16 MB）或 base64 非法 → 忽略并 `warnings.push("project color profile is damaged; opened as sRGB")`。
3. 旧工程没有该键：行为不变（未标记 → 工作空间）；不主动弹窗，可在导入 warning 中提示一次「旧工程未记录色彩配置」时要谨慎，避免每次打开旧工程都骚扰（建议仅日志）。
4. `format` crate 的 `.pcraft` 清单已有 `icc_profile` 字段（`crates/format`），无需改；确认「另存为工程」与「导入工程」走的是同一对函数即可。
5. 测试（`crates/io` `sssp` 测试模块）：
   - 构造带 Display P3 profile 的文档 → `export` → `import` → 断言 `icc_profile` 字节完全一致、`ColorState::open_policy` 不再报 missing。
   - 导入既有测试样本（`imports_a_real_c3_project` 等）不回归；无 `photocraft` 键的工程正常导入。
   - 损坏 base64 -> warning + 正常打开。

**风险**：C3 对工程 metadata 做严格校验/回写丢失未知键 → 若验证发现会被 C3 丢弃，改为只读不写 C3 不认识的位置不可行时，至少保证 PhotoCraft 自己导出→导入不丢；需实测一次 C3 打开我方导出文件（`docs/custom/SSSP.md` 流程）。

**工作量估算**：0.5 天。

---

### P3 — 诊断与边界补齐（解决 D / E / F / G）

1. **不可解析的内嵌配置不再静默（D）**
   - `color_cmds.rs:276`、`:331`：把 `doc.icc_profile.as_ref().map(|b| profile_from_bytes(b))` 的三态拆开：`None`（无配置）/ `Ok(p)`（可用）/ `Err(e)`（**有配置但解析失败**）。
   - `Err(e)` 时：`apply_open_policy` 不要走「untagged」分支，也不要覆盖 `doc.icc_profile`（`:307-316`），返回 `{"action":"unreadable","profileError": "...", "missing": true, ...}`，并写入打开警告（`ImportResult.warnings` 或 `open_prompt` 的报告里带出），状态栏/通知提示「内嵌色彩配置无法解析，已按 sRGB 显示；可用 Edit › Assign Profile 手动指定」。
   - `open_question` 在 `ask_on_missing` 打开时同样按「有但不可用」的文案询问。
   - `document_profile()`（`color_cmds.rs:555-561`）仍回退工作空间（保底），但显示层已经在上游得到提示。
   - 测试：喂一段截断/伪造的 ICC 字节给 `open_policy`，断言 `action = "unreadable"`、`doc.icc_profile` 未被覆盖/未被当未标记。
2. **显示变换失败不再显示裸值（E）**
   - `crates/ui-egui/src/canvas/display.rs:103-115`：`canvas_display()` 捕获 `Err(e)` 时返回错误（或记 `app.ui.status` + 一次性 notice），而不是 `(None, 0)`；`display_image` 的 `None` 分支只应服务「确实不需要变换」的文档。
   - 与 GPU 路径已有的 `Color management: {error}` 状态（`display.rs:318-323`）对齐。
3. **EXIF `ColorSpace = 2`（Adobe RGB）（F）**
   - `exif_color.rs`：增加 `EXIF_COLOR_SPACE_ADOBE_RGB: u16 = 2`；`color_cmds.rs:261-267` 的 `exif_srgb` 扩展成 `exif_profile`：1 → sRGB，2 → `Builtin::AdobeRgbCompat`（沿用现有内置 Adobe RGB 兼容 profile 的 id），仍受 `ignore_exif_profile_tag` 控制；仅当 `doc.icc_profile.is_none()` 时生效（ICC 优先）。
   - 测试：EXIF=2 且无 ICC 的 JPEG → 打开后 `icc_profile` 为 Adobe RGB 兼容 profile；EXIF=1 行为不变；`ignore_exif_profile_tag=true` 时不生效。
4. **Color Settings 对话框可选已安装的显示器 `.icm`（G）**
   - `filter_dialog.rs:770-780` 的 `installed_filter` 增加 `("edit.colorSettings", "monitorProfile")` → 与 `workingRgb` 相同过滤（RGB、Display/ColorSpace class 的已安装 profile）；同时保留 `auto` 与内置项。
   - 这样 Windows 在 P0 落地前/读屏失败时也能手动指定显示器配置。
5. （可选/低优先级，先记录不做）BMP V5 头内嵌 `MBED`/`ICM` profile、SVG `color-profile`、GIF 注释里的 ICC：普通用户场景极少，等有样本再做；在文档里保留为已知缺口。

**工作量估算**：0.5–1 天（含测试与 i18n）。

---

## 4. 文档同步（代码落地时一起改）

- `docs/hardware-parity.md:55`：Monitor profile detection 一栏改为「macOS 每次启动按显示器读取；Windows 读取活动显示路径的默认 ICC（WcsGetDefaultColorProfile / GetICMProfile），ACM/HDR 由系统接管时不叠加；Linux X11 colord；其余 sRGB 或手选 `.icc`」。
- `docs/target-app-parity.md:84`、`:183`、`:480`：去掉「monitor profile only at launch / auto-detected on macOS only」的过时表述（若同时修了重读，说明也更新）。
- 注释：`crates/engine/src/display_color.rs:176`（`Unsupported` 的括号列表去掉 Windows）、`apps/photocraft/src/monitor_profile.rs:14` 模块注释、`crates/io/src/flat.rs:293` 的 PNG 断言。
- 本计划末尾补「定位记录」（实际样本、最终归因、各阶段完成状态）。

---

## 5. 验收与测试矩阵

| 场景 | 预期 |
|---|---|
| 普通 sRGB 笔记本屏（无特殊 ICC）+ sRGB JPEG | 与修复前完全一致；System Info 的 Monitor profile 为 `auto`（或 fallback 到 sRGB 且 `is_identity` 恒等，零额外开销） |
| 宽色域屏（HDR/ACM 关）+ 系统关联显示器 ICC | 打开 Display P3 JPEG/PNG/PSD、Adobe RGB 文件、相机 RAW（ProPhoto）时观感与 PS 一致，不再发灰；`monitorStatus.source = "auto"` |
| 同机开 HDR 或 ACM | monitorStatus 给出「系统已接管」reason；画布不出现二次过饱和/偏色；不崩 |
| 断开外接屏/改默认 ICC/缩放变化 | 回焦后自动重读、flatten 的 LUT 重建、画布按新配置刷新 |
| PNG 仅 cICP（P3）/仅 sRGB chunk/仅 gAMA+cHRM/带 iCCP | 分别按 P3 / sRGB / sRGB / iCCP 处理（含 workingRgb≠sRGB 的情况） |
| `.sssp` 存/开（P3、AdobeRGB、sRGB、无配置） | 配置字节往返保留；旧工程仍能打开 |
| 内嵌坏 ICC 的文件 | 正常打开、有明确提示、可用 Assign Profile 修正 |
| EXIF ColorSpace=1/2/0xFFFF | 1=sRGB、2=AdobeRGB、0xFFFF=未标记；`Ignore EXIF Profile Tag` 生效 |

**建议执行的回归命令**（按仓库约定；`engine --lib` 的既有 WIP 编译失败不在本次范围内）：

```powershell
cargo test --locked -p photocraft-codecs --lib
cargo test --locked -p photocraft-io --lib
cargo test --locked -p photocraft-engine --lib color
cargo test --locked -p photocraft-ui-egui --lib monitor
cargo check --locked -p photocraft --features heif
```

Windows 真机还需要手工跑 §1 的 A/B 步骤并截图前后对比；若做发布包，按工作区 `AGENTS.md` §6 的便携包流程出一次 `dist\` 包给用户复测。

---

## 6. 风险与注意点

1. **双重变换**：Windows HDR 或 ACM 开启时叠加显示器 ICC 会过饱和/偏色，P0 必须先判定 `advancedColorEnabled`/`wideColorEnforced` 再决定是否提供 ICC；判定失败时宁可不套用并写清 reason。
2. **每显示器映射**：`Display.frame` 必须是 OS points；用 `GetMonitorInfo` 的物理像素除以缩放会受进程 DPI 感知模式影响（eframe/winit 通常 Per-Monitor V2），实现时用本机多屏 + 不同缩放各验一遍。
3. **性能**：读屏只在后台线程启动/重读，不改逐帧路径；sRGB→sRGB 仍走 `is_identity` 快路径，不新增 GPU 开销。
4. **PNG 优先级**：`iCCP`、`cICP`、`sRGB`、`gAMA`/`cHRM` 同时出现时的取舍以 W3C PNG 3rd edition 为准；不要直接推翻现有的「iCCP 优先」行为。
5. **SSSP 兼容**：新增 metadata 键必须在 C3 里实测能正常打开且不被清掉；拿不准时退而求其次放 `resources` 表（参考 `sssp.rs:2944-2949` 的 `extract` 用法）。
6. **默认工作空间假设**：「未标记 = 工作空间」在默认 `workingRgb=srgb` 下无害，但用户改成 P3 后，「显式 sRGB 的 chunk（cICP/sRGB）」与「真未标记」必须区分，否则会反向偏艳；P1 已按此设计。

---

## 7. 涉及文件清单（按阶段）

| 阶段 | 文件 | 改动 |
|---|---|---|
| P0 | `apps/photocraft/src/monitor_profile.rs`（或新增 `monitor_profile/windows.rs`） | Windows 读屏器、ACM/HDR 判定、`detect_async` 接线 |
| P0 | `crates/engine/src/display_color.rs` | `Display` 可选接管说明/reason；模块注释更新 |
| P0 | `crates/ui-egui/src/monitor_status.rs` | 新 reason 的展示与 i18n 模板；`apply()` 对 `Unsupported`/接管的提示核对 |
| P0/P3 | `crates/ui-egui/src/i18n/zh-hans.tsv` 等 | 新增文案 |
| P1 | `crates/codecs/src/codecs/png.rs` | 读 `cICP`/`sRGB`/`gAMA`/`cHRM`，`PngExtras` 扩展 |
| P1 | `crates/io/src/flat.rs` | 两条 PNG 导入路径传 `cicp`/`srgb_chunk`；注释与 `cicp_profile` 衔接 |
| P2 | `crates/io/src/sssp.rs` | 导出写配置、两条导入读配置 + 测试 |
| P3 | `crates/engine/src/cmd/color_cmds.rs` | `unreadable` 三态、EXIF AdobeRGB、不覆盖坏配置 |
| P3 | `crates/codecs/src/exif_color.rs` | `ColorSpace=2` 常量与解析 |
| P3 | `crates/ui-egui/src/canvas/display.rs` | 显示变换失败不再静默退裸值 |
| P3 | `crates/ui-egui/src/dialogs/filter_dialog.rs` | `monitorProfile` 列出已装 `.icc` |
| 文档 | `docs/hardware-parity.md`、`docs/target-app-parity.md`、本文件 | 同步能力表与定位记录 |

---

## 8. 定位记录（实施时填写）

- 样本文件 / 格式：
- System Info 的 Monitor profile 行：
- 手动指定显示器 `.icm` 后是否变鲜艳：
- 文档内嵌配置（存在？可解析？类型）：
- 最终归因（A/B/C/D/E/F）：
- 各阶段完成状态：
