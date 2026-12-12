# win-desk-kit — Windows 桌面外壳无头底层库

> 状态：**实验性**（v0.2）。所有结论都来自在**一台**机器（Windows 11 build 28000 / 26H1，单显示器 3840×2160 @150%）上的实测，
> 未在 Windows 10 或其他 Win11 版本上验证，详见 [已知限制](#已知限制)。

`win-desk-kit` 是一个纯 Rust 库：它接管（或旁路监听）Windows 原生桌面外壳 `explorer.exe` 的视觉与交互部分，
把底层的 Win32 / COM / WinRT 通信封装成**安全的 Rust 结构体与事件流**，让你可以用任意 UI 框架
（egui、iced、GPUI、Slint、Tauri……）搭一个自己的任务栏、托盘、开始菜单和桌面。

- **无头（headless）**：库里没有任何绘制代码。状态变化通过 `std::sync::mpsc::Receiver<ShellEvent>` 抛出，动作通过 `ShellHost` 的方法触发。
- **双模式**：`Enhance`（保留原生任务栏，只旁路监听）与 `Replace`（隐藏原生任务栏并接管托盘）。
- **按需编译**：`taskbar` / `tray` / `menu` / `sys-status` / `desktop` / `env_guard` 六个 Cargo feature 独立开关。
- **不让用户陷入"没有桌面"**：panic、Ctrl+C、访问违规、`abort`、被强杀、锁屏解锁、explorer 重启，均有恢复路径（见 [Guard](#安全保护guard)）。

配套的 [`demo/iced-shell`](demo/iced-shell/README.md) 用本库的事件流驱动了一个 iced 自绘任务栏：窗口列表、托盘图标、音量/网络/电源/输入法、时钟，
右键托盘图标会把被拦截的原生菜单重绘成面板，有全屏应用时自动让位。

## 目录

- [能做什么](#能做什么)
- [环境与权限（必读）](#环境与权限必读)
- [快速开始](#快速开始)
- [核心概念](#核心概念)
- [API 速查](#api-速查)
- [各模块说明](#各模块说明)
- [安全保护（Guard）](#安全保护guard)
- [已知限制](#已知限制)
- [示例与演示](#示例与演示)
- [测试](#测试)
- [工程结构](#工程结构)

## 能做什么

| 模块 | Feature | 能力 | 实测状态 |
| :--- | :--- | :--- | :--- |
| 任务栏与窗口 | `taskbar` | 隐藏/恢复原生任务栏（含副屏与 Win11 XAML 层）；`SHAppBarMessage` 预留工作区（逐显示器、DPI 自适应、热插拔重同步）；窗口枚举与 WinEvent 事件（创建/销毁/激活/标题/最小化）；窗口操作；DWM 实时缩略图 | ✅（AppBar 需管理员） |
| 第三方托盘 | `tray` | 接管 `Shell_TrayWnd` 接收 `WM_COPYDATA`（V1~V4）；`HICON`→RGBA8；气泡通知；`TaskbarCreated` 广播与重注册；转发左/右/双击/中键/悬停（V1、V4 参数编码）；应答 `Shell_NotifyIconGetRect` | ✅ |
| 原生菜单数据化 | `menu` | 捕获 `#32768` 弹出菜单，读出文本/ID/勾选/禁用/子菜单/图标，取消原生菜单交给你重绘；自绘菜单项自动降级放行；回投 `WM_COMMAND` 执行命令 | ✅（有限制） |
| 系统状态 | `sys-status` | 音量（读/写/静音）、网络、电池/电源、输入法（IME） | ✅ |
| 桌面层 | `desktop` | 分离 `WorkerW`；把窗口挂到桌面图标之下（失败自动降级为置底窗口）；隐藏/显示桌面图标 | ✅（需管理员） |
| 环境适配 | `env_guard` | UIPI 放行；Win 键拦截（单按触发、组合键放行）；全屏检测（几何判断）；锁屏/解锁与 explorer 重启自愈 | ✅ |

`default = ["taskbar", "tray", "menu", "env_guard"]`，`full` 额外启用 `sys-status`、`desktop`、`serde`。

## 环境与权限（必读）

- **系统**：Windows 10 / 11。**仅在 Windows 11 build 28000 上验证过**。
- **工具链**：Rust 稳定版（开发用 1.100），依赖 `windows` crate 0.61。`rust-version = "1.75"` 已用 Rust 1.75 + 兼容的锁文件对库（全部特性）做过 `cargo check`；示例与演示工程未在 1.75 上验证。
- **管理员权限**：在已测系统上，以下能力在**非管理员**进程里会被系统拒绝（`ERROR_ACCESS_DENIED`），以管理员运行才成功：

  | 能力 | 非管理员 | 管理员 |
  | :--- | :--- | :--- |
  | `SHAppBarMessage(ABM_NEW)` 预留工作区 | ❌ → 发 `AppBarRegistrationFailed` | ✅ |
  | `SetParent` 到桌面窗口 | ❌ → 自动降级为置底窗口 | ✅ |
  | 隐藏/显示桌面图标 | ❌ → 返回 `Err` | ✅ |
  | 隐藏原生任务栏、托盘接管、菜单拦截（大多数程序）、窗口事件、系统状态、全屏检测、Guard | ✅ | ✅ |
  | Clash Verge 的托盘菜单读取 | ❌ → 发 `PopupNotIntercepted` | ✅ |

  `Replace` 模式或 `enable_appbar(true)` 且进程未提升时，库会发一个 `ShellEvent::Warning { code: NotElevated, .. }` 并**继续运行**。
  可用 `win32_utils::is_process_elevated()` 自行检测。为什么与资源管理器同为 Medium 完整性级别的进程会被拒，本项目没有查明。
- **看门狗可执行文件**：`Replace` 模式默认启动独立看门狗进程，需要把 `win-desk-watchdog.exe`
  （`cargo build` 随本 crate 产出）放在你的 exe 同目录（或上一级目录），或用 `.watchdog_path(..)` 指定。找不到时 `ShellHost::start` 直接失败。

## 快速开始

```toml
[dependencies]
win-desk-kit = { path = "../win-desk-kit", features = ["full"] }
```

```rust
use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;

fn main() -> ShellResult<()> {
    let config = ShellConfig::builder()
        .mode(ShellMode::Enhance)       // 想接管任务栏改成 ShellMode::Replace（需要管理员 + 看门狗）
        .enable_appbar(false)
        .build();

    // events 是普通的 std::sync::mpsc::Receiver，可在任意线程消费
    let (host, events) = ShellHost::start(config)?;

    // 主动查询
    for w in host.list_windows()? {
        println!("[窗口] {:#x} {:?} pid={} {:?}", w.hwnd, w.title, w.process_id, w.state);
    }

    // 被动订阅
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match events.recv_timeout(Duration::from_millis(200)) {
            Ok(ShellEvent::Taskbar(TaskbarEvent::WindowCreated(w))) => println!("新窗口: {}", w.title),
            Ok(ShellEvent::Warning { code, message }) => eprintln!("警告 {code:?}: {message}"),
            Ok(other) => println!("{other:?}"),
            Err(_) => {}
        }
    }
    drop(host); // 恢复原生外壳
    Ok(())
}
```

这段代码就是 [`examples/quickstart.rs`](examples/quickstart.rs)，已编译并实际运行过：`cargo run --example quickstart`。

## 核心概念

**两种模式**

| | `Enhance`（默认） | `Replace` |
| :--- | :--- | :--- |
| 原生任务栏 | 保留 | 隐藏（每秒检查，重新出现就再隐藏） |
| `Shell_TrayWnd` | 不碰 | 宿主窗口使用同名窗口类，**接管托盘注册** |
| 托盘图标 | **收不到**（系统不会注册给我们） | 启动时广播 `TaskbarCreated`，已运行的程序重新注册给我们 |
| 工作区预留 | 注册真实 AppBar（管理员） | **不调用** `SHAppBarMessage`（它会发给我们自己的窗口）；改为把"原生任务栏腾出的条带"作为 `WorkAreaChanged` 报告，你的窗口占用那块位置 |
| 适合 | 给原生任务栏加小组件、读状态 | 完整替换 |

**事件模型**：所有事件都是 `Send + Sync + Clone` 的纯数据（无裸指针，句柄以 `usize` 表示），可经 `serde` feature 序列化后走 IPC。
库在一个专用的后台线程里跑 Win32 消息泵；所有 `unsafe` 的跨进程读取都封装在库内部。

**线程**：`ShellHost` 的方法可以在任意线程调用。消息泵线程设置为 Per-Monitor-V2 DPI 感知，因此库给出的坐标一律是**物理像素**。
你的 UI 进程也应设为 Per-Monitor-V2（演示里的 `main` 展示了做法），否则 UI 与库看到的坐标不一致。

**桌面层结果不走事件通道**：`desktop` 模块的函数直接返回 `DesktopEvent`（操作结果），不会出现在 `ShellEvent` 里。

## API 速查

### 配置：`ShellConfig::builder()`

| 方法 | 说明 | 默认 |
| :--- | :--- | :--- |
| `.mode(ShellMode)` | `Enhance` / `Replace`（`Replace` 同时开启 AppBar、`TaskbarCreated` 广播、看门狗） | `Enhance` |
| `.enable_appbar(bool)` / `.appbar_edge(AppBarEdge)` / `.appbar_thickness(dip)` / `.appbar_all_monitors(bool)` | 工作区预留；厚度按各显示器 DPI 换算为物理像素 | 关 / `Bottom` / 48 / 全部显示器 |
| `.broadcast_taskbar_created(bool)` | 启动时广播 `TaskbarCreated` | `Replace` 下开 |
| `.intercept_native_menu(bool)` | 拦截 `#32768` 菜单（**成功会取消用户本来要看的原生菜单**，见[菜单](#菜单-menu)） | 关（要重绘菜单时再开） |
| `.intercept_win_key(bool)` | Win 键拦截 | 关 |
| `.watchdog(bool)` / `.watchdog_path(path)` | 看门狗进程 | `Replace` 下开 |

### 宿主：`ShellHost`

| 方法 | Feature | 说明 |
| :--- | :--- | :--- |
| `ShellHost::start(config) -> (host, Receiver<ShellEvent>)` | — | 启动；`Replace` 下会先启动看门狗再隐藏任务栏。**进程内同一时刻只能有一个宿主**，第二次调用返回 `InvalidConfig` |
| `shutdown()` / `Drop` | — | 停止消息泵并**立即恢复**原生外壳；只需 `&self`（可经 `Arc` 调用），可重复调用，之后可再 `start` |
| `list_windows()`、`activate_window` / `minimize_window` / `maximize_window` / `close_window(hwnd)` | `taskbar` | 窗口快照（含 RGBA8 图标）与操作；对失效句柄返回 `Err` 而不是崩溃 |
| `update_appbar(edge, thickness_dip)` | `taskbar` | 动态改变预留边与厚度 |
| `list_tray_icons()`、`click_tray_icon(key, action, x, y)` | `tray` | 托盘快照；转发 `LeftClick`/`LeftDoubleClick`/`RightClick`/`MiddleClick`/`HoverMove` |
| `set_tray_icon_rect(key, rect)` | `tray` | 告诉库图标在屏幕上的矩形（应答 `Shell_NotifyIconGetRect`，见[托盘](#托盘-tray)） |
| `broadcast_taskbar_created()` | `tray` | 手动广播，要求程序重新注册 |
| `execute_menu_command(owner_hwnd, command_id)` | `menu` | 向菜单所有者回投 `WM_COMMAND`（`≥0xF000` 用 `WM_SYSCOMMAND`） |

### 事件：`ShellEvent`

| 变体 | 内容 |
| :--- | :--- |
| `Taskbar(TaskbarEvent)` | `WindowCreated/Destroyed/Activated/TitleChanged/StateChanged`、`WorkAreaChanged{monitor_id, edge, allocated_rect}`、`AppBarRegistrationFailed`、`MonitorsChanged(Vec<MonitorInfo>)`、`NativeTaskbarVisibilityChanged` |
| `Tray(TrayEvent)` | `IconAdded/Modified/Removed`、`BalloonNotification`、`TaskbarCreatedBroadcasted` |
| `Menu(MenuEvent)` | `PopupIntercepted(PopupMenuSnapshot)`、`PopupFallbackNative`（含自绘项，原生菜单保留）、`PopupNotIntercepted{reason}`（读不到，原生菜单保留）、`PopupClosed`（**只**对保持原生显示的那两类菜单发出；被拦截的菜单何时关闭由你决定） |
| `SysStatus(SysStatusEvent)` | `VolumeChanged`、`PowerChanged`、`NetworkChanged`、`ImeStatusChanged`（按需用 `sys_status::query_*` 主动查询） |
| `EnvGuard(EnvGuardEvent)` | `WinKeyPressed`、`FullscreenAppChanged{is_fullscreen, monitor_id}`、`SessionStateChanged`、`ExplorerRestartSelfHealed` |
| `Warning{code, message}` | `NotElevated`、`WatchdogRestarted`、`WatchdogLost`、`WatchdogSharesJob`（看门狗脱离不了宿主的 Job，见 Guard）、`HookInstallFailed`（Win 键钩子装不上） |

> 所有事件枚举与 `ShellError` 都是 `#[non_exhaustive]`，`match` 时请保留 `_ => {}`。

> `sys_status` 的四种事件目前**不会被宿主主动推送**，需要你定期调用 `sys_status::collect_all_sys_status()`（演示里每 5 秒一次）。

### 独立函数（不经过 `ShellHost`）

| 模块 | 函数 |
| :--- | :--- |
| `monitor` | `enumerate_monitors()`、`dip_to_px`、`compute_appbar_rect`（纯函数，可脱离硬件测试） |
| `taskbar` | `set_native_taskbar_hidden`、`enumerate_taskbar_windows`、`AppBarReservation`、`DwmThumbnailPreview::{register, query_source_size, update_viewport}`（`Drop` 自动注销） |
| `sys_status` | `query_volume_status`、`set_master_volume(scalar, mute)`、`query_power_status`、`query_network_status`、`query_ime_status` / `query_ime_status_for(hwnd)`（跨进程，经目标线程的默认 IME 窗口查询）、`collect_all_sys_status` |
| `desktop` | `ensure_worker_w_canvas`、`attach_to_desktop_layer`（返回 `Reparented` / `BottomMost`）、`resend_to_bottom`、`set_native_desktop_icons_visible`（回读核验，没真正改变就 `Err`） |
| `guard` | `ShellGuard::{new, with_watchdog, emergency_restore, emergency_restore_all, watchdog_supervisor}` |
| `win32_utils` | `is_process_elevated`、`rasterize_hicon_to_rgba` 等 |

## 各模块说明

### 任务栏 (`taskbar`)

- 窗口过滤遵循 Shell 规则：可见、未被 DWM cloak、非工具窗口、无所有者（`WS_EX_APPWINDOW` 例外）、有标题。
- 进程被强杀时系统不一定发销毁事件，所以库每秒清理一次失效窗口并补发 `WindowDestroyed`。
- AppBar：每块显示器一个隐藏窗口 + 一个 `AppBarReservation`；显示器热插拔、分辨率与 DPI 变化会自动重新同步，并去重避免事件风暴。
  未启用或被拒绝时需要你自己处理"最大化窗口会盖住自绘任务栏"。

### 托盘 (`tray`)

- **`Shell_NotifyIconGetRect` 必须应答。** `tray-icon` crate（Tauri 程序，如 Clash Verge）在回调里先调它取图标矩形，取不到就**丢弃这次点击**。
  线协议：`WM_COPYDATA`，`dwData == 3`，一次 API 调用发两个请求，应答放 `LRESULT`：消息码 `1` → `x | y<<16`，消息码 `2` → `w | h<<16`（16 位补码）。
  库会应答；如果你知道图标真正画在哪，请用 `set_tray_icon_rect` 上报，否则用主屏底部条带的近似位置。
- 点击转发：V1 为 `wParam=uID, lParam=消息`；V4 为 `wParam=x|y<<16, lParam=事件|uID<<16`。右键、V4 还会附带 `WM_CONTEXTMENU` / `NIN_SELECT`。
  转发前会 `AllowSetForegroundWindow(目标进程)`，由目标程序自己在弹菜单前置前（与 explorer 一致）；这要求你的进程此刻是前台——通常用户刚点了你的 UI，满足条件。
  除悬停外会把系统光标移到传入的坐标（很多程序用 `GetCursorPos` 定位菜单），传当前光标位置即可避免跳动。
- 对**未注册**图标的 `NIM_MODIFY` / `NIM_DELETE` / `NIM_SETVERSION` 按 explorer 的语义返回失败（不会凭空新建图标），很多程序依赖"先 MODIFY、失败再 ADD"。
- **系统自带图标**（音量、网络等，回调消息为 0）无法转发——explorer 内部处理，没有可投递的回调。
- 图标注册顺序每次启动不同；需要稳定顺序请自行排序。被强杀的程序留下的僵尸图标会在 `list_tray_icons()` 时剔除。

### 菜单 (`menu`)

- **只处理弹出式菜单**（右键菜单、托盘菜单、系统菜单）；程序菜单栏的下拉（Alt、点击"文件"）一律不碰，否则开启拦截后所有经典程序的菜单栏都会被取消。
- 流程：`SetWinEventHook(MENUPOPUPSTART)` → 先**只读**提取 `HMENU`（`MN_GETHMENU`，最多重试 3 次）→ 成功才隐藏并用 `WM_CANCELMODE` 取消原生菜单（`EndMenu` 只对本线程有效）。
  含 `MFT_OWNERDRAW` 无文本项时不做任何改动，发 `PopupFallbackNative`，并在同一线程该菜单链期间不再拦截子菜单。
- **限制**：被取消后目标程序认为用户取消了菜单。`execute_menu_command` 靠 `WM_COMMAND` 回投，**只对按 `WM_COMMAND` 处理的程序有效**
  （已验证：蓝牙托盘菜单"打开设置"、测试程序）。用 `TPM_RETURNCMD` 的程序、资源管理器的 `IContextMenu` 菜单**不会**执行（后者未验证）。
- `intercept_native_menu` **默认关闭**：拦截成功会取消用户本来要看的原生菜单，只应在你确实要重绘菜单时开启。
  开启后，收到 `PopupNotIntercepted` / `PopupFallbackNative` 请不要渲染你自己的菜单，因为原生菜单还在。

### 桌面 (`desktop`)

Win11 24H2 起 `DefView` 与背景 `WorkerW` 都是 `Progman` 的子窗口，经典的"挂到 WorkerW"做法失效。
本库在管理员下 `SetParent` 到 `Progman` 并把 Z 序放在 `DefView` 之下；被拒绝时自动降级为置底的工具窗口（Win+D 后需 `resend_to_bottom`）。
参考：[Lively 相关微软说明（经 StackOverflow 转述）](https://stackoverflow.com/questions/79818519/display-directly-on-screen-work-on-windows-10-not-on-windows-11)。

### 环境 (`env_guard`)

- **Win 键**：低级键盘钩子，运行在**独立线程**上（与会做阻塞跨进程调用的消息泵分开，否则会拖慢全系统键盘输入，超时后还会被 Windows 静默摘除）；单按 Win 松开时注入一次未映射虚拟键 `0xFF` 以消费该次按下（不弹开始菜单）并发 `WinKeyPressed`；组合键（Win+R、Win+Shift…）原样放行。
  事件在**松开**时触发（为了区分单按与组合）。未提升进程的 LL 钩子收不到发往提升窗口的输入。
- **全屏检测**：前台窗口完整覆盖显示器且没有标题栏（`WS_CAPTION`）即判定全屏，不依赖 AppBar（AppBar 被拒时 `ABN_FULLSCREENAPP` 收不到）。
- **自愈**：`WM_WTSSESSION_CHANGE`（解锁后重新隐藏）；`TaskbarCreated`（explorer 重启，发 `ExplorerRestartSelfHealed`）；
  另有 1 秒定时器，原生任务栏重新出现就再隐藏，缩短闪现。

## 安全保护（Guard）

| 场景 | 手段 | 实测 |
| :--- | :--- | :--- |
| 正常退出 / `Drop` / `shutdown()` | 立即恢复任务栏、AppBar、桌面图标 | ✅ |
| Rust `panic!` | 全局 panic hook 先恢复 | ✅（但展开时 `Drop` 也会恢复，无法单独区分） |
| 访问违规等硬件异常 | `SetUnhandledExceptionFilter` | ✅ |
| Ctrl+Break / Ctrl+C / 关闭控制台 / 注销 / 关机 | `SetConsoleCtrlHandler` | ✅（Ctrl+Break） |
| `std::process::abort()`、被强杀 | 独立看门狗进程 `win-desk-watchdog` | ✅ |
| 看门狗自己死了 | 宿主每秒检查并重启，发 `WatchdogRestarted`；重启失败发 `WatchdogLost` | ✅ |
| 终端/IDE 连同进程树一起结束（Job） | 看门狗以 `CREATE_BREAKAWAY_FROM_JOB` 启动 | ✅ Job 允许脱离时；**不允许脱离时无法恢复**，启动时发 `WatchdogSharesJob` |
| 外部进程向宿主投递 `WM_CLOSE` / `WM_QUIT` | 只接受 `shutdown()` 发起的退出 | ✅ |
| 锁屏 / 解锁 | `WM_WTSSESSION_CHANGE` 后重新隐藏 | ✅（真实锁屏） |
| explorer 重启 | `TaskbarCreated` + 周期检查 | ✅（真实 `taskkill`） |

- **`abort` 等"不执行任何用户代码"的退出，进程内手段无能为力，只有看门狗能兜底**——所以 `Replace` 默认开启看门狗，且找不到它就拒绝启动。
- panic 钩子、控制台处理器、异常过滤器在进程整个生命周期内有效，但**只在本库确实隐藏/占用了东西时才恢复**；异常过滤器会链式调用你之前安装的过滤器（崩溃上报器不受影响）。
  恢复路径对 explorer 一律用 `ShowWindowAsync`，explorer 卡死时不会把崩溃中的进程也卡住。
- 手动急救：`win-desk-watchdog.exe --restore`（无参数亦可）。
- 恢复动作用 `EnumWindows` 找原生任务栏并**跳过本进程自己的窗口**（`Replace` 下宿主窗口与它同名）。

## 已知限制

- 只在一台机器、一个 Windows 版本上验证；**Windows 10 与其他 Win11 版本未验证**。
- 宿主运行在不允许脱离的 Job 里时，"被终端/IDE 杀进程树"这种退出无法自动恢复任务栏（会收到 `WatchdogSharesJob`）。
- **多显示器、真实热插拔未验证**（只有一块屏）：几何计算有单元测试（合成的双屏布局，含负坐标与混合 DPI），分辨率/DPI 切换是真机测的，但"拔插第二块屏"没测。
- **远程桌面等其他会话事件**未测；`SessionState::Logon/Logoff` 只有解析，没有实测。
- **资源管理器文件右键菜单（`IContextMenu`）未验证**，原理上回投 `WM_COMMAND` 无效。
- **非管理员下的 Win 键拦截未验证**（测试无结论）；未使用物理键盘测试，只用 `SendInput`。
- 系统自带托盘图标（音量、网络）不可转发；Clash Verge 的托盘菜单在非管理员下读不到。
- 窗口过滤、图标提取对 UWP/打包应用只做了有限验证。
- `sys_status` 的状态需要主动轮询（宿主不推送）。
- 菜单面板里的子菜单在演示中被平铺显示，未测试子菜单项点击。

## 示例与演示

`cargo build --examples --all-features` 后位于 `target/debug/examples/`。

| 示例 | 作用 | 需要 |
| :--- | :--- | :--- |
| `quickstart` | README 的最小示例 | — |
| `headless_inspector` | 实时打印窗口、系统状态与事件；`--replace` / `--appbar` / `--intercept-menu` / `--watchdog` / `--secs N`；`--restore` 急救 | — |
| `api_test` | 窗口操作、音量、AppBar 四边与动态更新，逐项 PASS/FAIL | 管理员 |
| `appbar_test` | AppBar 工作区、模拟显示器变化、全屏检测 | 管理员 |
| `display_change_test` | **真实切换分辨率**并核对 AppBar 重算（会闪屏） | 管理员 |
| `desktop_test` | WorkerW、桌面图标显隐、`SetParent` | 管理员（降级路径无需） |
| `thumb_test` | DWM 缩略图 | — |
| `tray_e2e_test` + `tray_app` | 用真实 `Shell_NotifyIconW` 的程序端到端验证托盘协议（V1/V4） | — |
| `tray_click_test` / `menu_exec_test` | 对真实托盘图标转发右键、执行菜单命令 | — |
| `menu_popper` + `scripts/menu_test.ps1` | 跨进程菜单拦截（`normal` / `ownerdraw` / `cmd` / `menubar`：菜单栏下拉不应被拦截） | — |
| `winkey_test` | 注入按键验证 Win 键拦截（会向前台窗口发按键） | 管理员 |
| `session_test` | **真实锁屏**后自愈（需人工解锁） | — |
| `explorer_restart_test` | **真实结束 explorer** 后自愈 | — |
| `guard_crash_test <panic\|av\|ctrlbreak\|abort> [--watchdog]` | Guard 各路径 | — |
| `watchdog_supervise_test` | 看门狗被杀/不可重启的监督行为 | — |
| `ime_probe` | 跨进程输入法状态读取（经字符映射表的 IME 窗口设开/关再读回） | — |
| `tray_probe` / `getrect_probe` / `abm_probe` | 协议逆向用探针 | — |

**iced 演示**：[`demo/iced-shell`](demo/iced-shell/README.md)（独立工程，不会把 iced 拖进本库依赖树）：
`cd demo/iced-shell && cargo run -- --replace --intercept-menu`。

调试环境变量：`WDK_DEBUG_HOOK=1`（菜单事件与读取失败原因）、`WDK_DEBUG_COPYDATA=1`（打印未识别的 `WM_COPYDATA`）。

> **运行这些示例前请知悉**：`Replace` 类示例会隐藏你的原生任务栏（看门狗与 `shutdown` 会恢复）；
> `display_change_test` 会切换分辨率（桌面图标可能被系统重新排布）；`session_test` 会锁屏；`explorer_restart_test` 会结束 explorer；
> `winkey_test` 会向前台窗口注入按键。

## 测试

```powershell
cargo test --all-features                       # 18 个单元测试（协议解析与语义、菜单树、GetRect 协议、几何、serde 往返、单例……）
cargo clippy --all-features --all-targets       # 0 警告
cargo doc --all-features --no-deps              # 公开 API 已全部有文档（#![warn(missing_docs)]），各特性组合 0 警告
```

单元测试之外的验证都是**真机交互式**的（上表中的示例）。一次完整的回归结果（含每一步的发现、失败原因与修复）见
[`docs/TEST_REPORT.md`](docs/TEST_REPORT.md)；代码审计发现的 28 个问题、修复与逐项验证见 [`docs/AUDIT.md`](docs/AUDIT.md)。摘要：

| 范围 | 结论 |
| :--- | :--- |
| 窗口列表/事件/操作、系统状态（含写音量） | ✅ |
| AppBar 四边与动态更新、全屏检测、真实分辨率切换 | ✅（管理员） |
| 托盘：8 个真实图标、V1/V4 端到端、`GetRect`、Clash/蓝牙/Argus/火绒 | ✅ |
| 菜单：拦截、降级、命令执行（蓝牙"打开设置"） | ✅ |
| 桌面层：WorkerW、`SetParent`、图标显隐 | ✅（管理员） |
| Win 键 | ✅（管理员，注入按键） |
| Guard 全路径、看门狗监督、锁屏自愈、explorer 重启自愈 | ✅ |
| 非管理员完整跑一遍 | 按设计降级；Clash 菜单读不到 |
| 多显示器真实热插拔、Win10、远程桌面、`IContextMenu`、非管理员 Win 键 | ❌ 未验证 |

## 工程结构

```
src/
  lib.rs            模块导出、prelude、单元测试
  config.rs         ShellConfig / ShellMode / AppBarEdge / ScreenRect
  events.rs         全部事件与快照类型（可选 serde）
  error.rs          ShellError / ShellResult
  host.rs           ShellHost、后台消息泵、WinEvent 钩子、AppBar 同步
  guard.rs          ShellGuard、看门狗启动与监督、崩溃/控制台处理器
  taskbar.rs        原生任务栏、AppBar、窗口枚举与操作、DWM 缩略图
  monitor.rs        显示器枚举与 AppBar 几何（纯函数）
  tray.rs           托盘协议解析、点击转发、GetRect 应答
  menu.rs           #32768 菜单读取与取消
  sys_status.rs     音量 / 电源 / 网络 / IME
  desktop.rs        WorkerW、桌面图标、挂载窗口
  env_guard.rs      UIPI 放行、Win 键钩子、WTS 会话通知
  win32_utils.rs    句柄/字符串辅助、HICON 光栅化、权限检测
  bin/win-desk-watchdog.rs   看门狗进程
examples/           见上表
demo/iced-shell/    iced 演示（独立工程）
docs/TEST_REPORT.md 实测记录
docs/AUDIT.md       代码审计记录
scripts/menu_test.ps1
LICENSE-MIT / LICENSE-APACHE
```

## 许可

`MIT OR Apache-2.0`，见 [LICENSE-MIT](LICENSE-MIT) 与 [LICENSE-APACHE](LICENSE-APACHE)。
`LICENSE-MIT` 里的版权人是占位的 “win-desk-kit contributors”，发布前请改成实际的版权所有者。


