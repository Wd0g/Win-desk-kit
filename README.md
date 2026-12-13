# win-desk-kit — Windows 桌面外壳无头底层库

> 状态：**实验性**（v0.3）。结论来自两个环境上的实测：**Windows 11** build 28000 / 26H1（物理机，单显示器 3840×2160 @150%），
> 以及 **Windows 10 22H2** build 19045（VMware 虚拟机，单显示器 1684×1134 @100%）。
> Win10 虚拟机上还用**两块虚拟显示器**（对称与不对称两种布局）测过多显示器。
> 其他 Windows 版本、物理的 Win10 机器、物理多显示器、Win11 上的多显示器都未验证，详见 [已知限制](#已知限制)。

`win-desk-kit` 是一个纯 Rust 库：它接管（或旁路监听）Windows 原生桌面外壳 `explorer.exe` 的视觉与交互部分，
把底层的 Win32 / COM / WinRT 通信封装成**安全的 Rust 结构体与事件流**，让你可以用任意 UI 框架
（egui、iced、GPUI、Slint、Tauri……）搭一个自己的任务栏、托盘、开始菜单和桌面。

- **无头（headless）**：库里没有任何绘制代码。状态变化通过 `std::sync::mpsc::Receiver<ShellEvent>` 抛出，动作通过 `ShellHost` 的方法触发。
- **双模式**：`Enhance`（保留原生任务栏，只旁路监听）与 `Replace`（隐藏原生任务栏并接管托盘）。
- **按需编译**：`taskbar` / `tray` / `menu` / `sys-status` / `desktop` / `apps` / `env_guard` 七个 Cargo feature 独立开关。
- **不让用户陷入"没有桌面"**：panic、Ctrl+C、访问违规、`abort`、被强杀、锁屏解锁、explorer 重启，均有恢复路径（见 [Guard](#安全保护guard)）。

配套的 [`demo/iced-shell`](demo/iced-shell/README.md) 用本库的事件流驱动了一个 iced 自绘任务栏：窗口列表、托盘图标、音量/网络/电源/输入法、时钟，
右键托盘图标会把被拦截的原生菜单重绘成面板，有全屏应用时自动让位。
（演示没有用到 `apps`、桌面图标、闪烁与推送这些后加的能力，它们由各自的示例与测试覆盖。）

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
| 系统状态 | `sys-status` | 音量（读/写/静音）、网络、电池/电源、输入法（IME，跨进程）；可选的**变化推送**（采样加差异检测） | ✅ |
| 桌面层 | `desktop` | 分离 `WorkerW`；把窗口挂到桌面图标之下（失败自动降级为置底窗口）；隐藏/显示桌面图标；**读取桌面全部图标的名称与位置、移动图标**（`IFolderView2`） | ✅（挂载/显隐需管理员；图标读写不需要） |
| 应用目录 | `apps` | 开始菜单所需的数据：枚举已安装应用（Win32 与 UWP，146 个实测）、取图标（RGBA8）、启动、搜索（前缀/单词/缩写/子串，不支持拼音） | ✅ |
| 环境适配 | `env_guard` | UIPI 放行；Win 键拦截（单按触发、组合键放行）；全屏检测（几何判断）；锁屏/解锁与 explorer 重启自愈 | ✅ |

`default = ["taskbar", "tray", "menu", "env_guard"]`，`full` 额外启用 `sys-status`、`desktop`、`apps`、`serde`、`futures`。
`serde` 让事件与配置可序列化；`futures` 让 [`EventStream`](#异步) 实现 `futures_core::Stream`。

另外还有：窗口任务栏按钮**闪烁**事件（ShellHook）、托盘的气泡/悬浮提示/键盘激活回调、**睡眠唤醒自愈**、`SHQueryUserNotificationState` 全屏识别（见各模块说明）。

## 环境与权限（必读）

- **系统**：Windows 10 / 11（仅 64 位）。**只在 Windows 11 build 28000（物理机）和 Windows 10 22H2 build 19045（虚拟机）上验证过**，见下文与 [docs/TEST_REPORT.md](docs/TEST_REPORT.md)。
- **工具链**：Rust 稳定版（开发用 1.100），依赖 `windows` crate 0.61。`rust-version = "1.75"` 已用 Rust 1.75 + 兼容的锁文件对库（全部特性）做过 `cargo check`（CI 里每次都会跑）；**示例、测试与演示工程不保证能在 1.75 上编译**。
- **范围**：只支持 64 位 Windows。32 位系统、32 位进程（WOW64）调用方都不在范围内。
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
| 工作区预留 | 注册真实 AppBar（管理员） | **不调用** `SHAppBarMessage`（它会发给我们自己的窗口）。原生任务栏在同一边时借用它留下的预留，把条带作为 `WorkAreaChanged` 报告；**原生任务栏自动隐藏、或自绘条停靠的边与原生任务栏不同**时，库自己用 `SPI_SETWORKAREA` 预留，并释放原生任务栏留下的死区（见[工作区](#replace-模式的工作区)）。不需要管理员权限 |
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
| `.push_sys_status(Duration)` | 系统状态变化推送的采样周期（≥100ms；`ZERO` 关闭）。需要 `sys-status` | 关 |
| `.watchdog(bool)` / `.watchdog_path(path)` | 看门狗进程 | `Replace` 下开 |

### 宿主：`ShellHost`

| 方法 | Feature | 说明 |
| :--- | :--- | :--- |
| `ShellHost::start_async(config) -> (host, EventStream)` | — | 同 `start`，但返回[异步事件流](#异步)，可直接 `next().await` |
| `ShellHost::start(config) -> (host, Receiver<ShellEvent>)` | — | 启动；`Replace` 下会先启动看门狗再隐藏任务栏。**进程内同一时刻只能有一个宿主**，第二次调用返回 `InvalidConfig` |
| `shutdown()` / `Drop` | — | 停止消息泵并**立即恢复**原生外壳；只需 `&self`（可经 `Arc` 调用），可重复调用，之后可再 `start` |
| `list_windows()`、`activate_window` / `minimize_window` / `maximize_window` / `close_window(hwnd)` | `taskbar` | 窗口快照（含 RGBA8 图标）与操作；对失效句柄返回 `Err` 而不是崩溃 |
| `update_appbar(edge, thickness_dip)` | `taskbar` | 动态改变预留边与厚度 |
| `list_tray_icons()`、`click_tray_icon(key, action, x, y)` | `tray` | 托盘快照；转发鼠标动作（`LeftClick`/`LeftDoubleClick`/`RightClick`/`MiddleClick`/`HoverMove`）和通知类动作（`BalloonShow`/`BalloonHide`/`BalloonTimeout`/`BalloonUserClick`、V4 的 `PopupOpen`/`PopupClose`、V3+ 的 `KeySelect`）；图标版本不支持该动作时返回 `NotApplied` |
| `set_tray_icon_rect(key, rect)` | `tray` | 告诉库图标在屏幕上的矩形（应答 `Shell_NotifyIconGetRect`，见[托盘](#托盘-tray)） |
| `broadcast_taskbar_created()` | `tray` | 手动广播，要求程序重新注册 |
| `execute_menu_command(owner_hwnd, command_id)` | `menu` | 向菜单所有者回投 `WM_COMMAND`（`≥0xF000` 用 `WM_SYSCOMMAND`） |

### 事件：`ShellEvent`

| 变体 | 内容 |
| :--- | :--- |
| `Taskbar(TaskbarEvent)` | `WindowCreated/Destroyed/Activated/TitleChanged/StateChanged`、`WindowFlashing{hwnd, flashing}`、`ExternalAppBarChanged{hwnd, edge, rect}`（Replace 下第三方 AppBar）、`WorkAreaChanged{monitor_id, edge, allocated_rect}`、`AppBarRegistrationFailed`、`MonitorsChanged(Vec<MonitorInfo>)`、`NativeTaskbarVisibilityChanged` |
| `Tray(TrayEvent)` | `IconAdded/Modified/Removed`、`BalloonNotification`、`TaskbarCreatedBroadcasted` |
| `Menu(MenuEvent)` | `PopupIntercepted(PopupMenuSnapshot)`、`PopupFallbackNative`（含自绘项，原生菜单保留）、`PopupNotIntercepted{reason}`（读不到，原生菜单保留）、`PopupClosed`（**只**对保持原生显示的那两类菜单发出；被拦截的菜单何时关闭由你决定） |
| `SysStatus(SysStatusEvent)` | `VolumeChanged`、`PowerChanged`、`NetworkChanged`、`ImeStatusChanged`（按需用 `sys_status::query_*` 主动查询） |
| `EnvGuard(EnvGuardEvent)` | `WinKeyPressed`、`FullscreenAppChanged{is_fullscreen, monitor_id}`、`SessionStateChanged`、`ExplorerRestartSelfHealed`、`SystemSuspending`、`SystemResumed` |
| `Warning{code, message}` | `NotElevated`、`WatchdogRestarted`、`WatchdogLost`、`WatchdogSharesJob`（看门狗脱离不了宿主的 Job，见 Guard）、`HookInstallFailed`（Win 键钩子装不上） |

> 所有事件枚举与 `ShellError` 都是 `#[non_exhaustive]`，`match` 时请保留 `_ => {}`。

> `sys_status` 的四种事件**默认不推送**：用 `.push_sys_status(Duration)` 开启（启动时各发一次当前状态，之后只在变化时发），或自己定期调用 `sys_status::collect_all_sys_status()`。
> 推送是"采样 + 差异检测"，不是系统回调，变化最多延迟一个采样周期。

### 独立函数（不经过 `ShellHost`）

| 模块 | 函数 |
| :--- | :--- |
| `monitor` | `enumerate_monitors()`、`dip_to_px`、`compute_appbar_rect`（纯函数，可脱离硬件测试） |
| `taskbar` | `set_native_taskbar_hidden`、`enumerate_taskbar_windows`、`AppBarReservation`、`DwmThumbnailPreview::{register, query_source_size, update_viewport}`（`Drop` 自动注销） |
| `sys_status` | `query_volume_status`、`set_master_volume(scalar, mute)`、`query_power_status`、`query_network_status`、`query_ime_status` / `query_ime_status_for(hwnd)`（跨进程，经目标线程的默认 IME 窗口查询）、`collect_all_sys_status` |
| `desktop` | `ensure_worker_w_canvas`、`attach_to_desktop_layer`（返回 `Reparented` / `BottomMost`）、`resend_to_bottom`、`set_native_desktop_icons_visible`（回读核验，没真正改变就 `Err`）、`desktop_icon_layout()` / `desktop_icons()`（名称与位置、自动排列/网格对齐开关）、`move_desktop_icon(name, x, y)`（返回实际位置） |
| `apps` | `list_apps()`、`app_icon(app_id, size)`、`launch_app(app_id)`、`search_apps(&apps, query, limit)`（纯函数） |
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

- **气泡与悬浮提示回调**：explorer 显示气泡时会通知程序 `NIN_BALLOONSHOW`，用户点击时发 `NIN_BALLOONUSERCLICK`……Replace 模式下没人替我们发，所以由你的 UI 在画出/关闭气泡时调用 `click_tray_icon(key, BalloonShow / BalloonUserClick / …)`。
  `PopupOpen`/`PopupClose`（V4 悬浮富提示）与 `KeySelect` 同理。这些动作**不会移动鼠标光标**；`BalloonUserClick` 与 `KeySelect` 会让出前台权限（程序常据此开窗口）。

### 菜单 (`menu`)

- **只处理弹出式菜单**（右键菜单、托盘菜单、系统菜单）；程序菜单栏的下拉（Alt、点击"文件"）一律不碰，否则开启拦截后所有经典程序的菜单栏都会被取消。
- 流程：`SetWinEventHook(MENUPOPUPSTART)` → 先**只读**提取 `HMENU`（`MN_GETHMENU`，最多重试 3 次）→ 成功才隐藏并用 `WM_CANCELMODE` 取消原生菜单（`EndMenu` 只对本线程有效）。
  含 `MFT_OWNERDRAW` 无文本项时不做任何改动，发 `PopupFallbackNative`，并在同一线程该菜单链期间不再拦截子菜单。
- **限制**：被取消后目标程序认为用户取消了菜单。`execute_menu_command` 靠 `WM_COMMAND` 回投，**只对按 `WM_COMMAND` 处理的程序有效**
  （已验证：蓝牙托盘菜单"打开设置"、测试程序）。用 `TPM_RETURNCMD` 的程序、资源管理器的 `IContextMenu` 菜单**不会**执行（后者未验证）。
- `intercept_native_menu` **默认关闭**：拦截成功会取消用户本来要看的原生菜单，只应在你确实要重绘菜单时开启。
  开启后，收到 `PopupNotIntercepted` / `PopupFallbackNative` 请不要渲染你自己的菜单，因为原生菜单还在。

### 桌面图标读写（`desktop`）

- 经 `IShellWindows` → `IShellBrowser` → `IFolderView2` 取资源管理器**实时**的桌面视图，读到的与屏幕上看到的一致（含"此电脑""回收站"与公共桌面项目）。不需要管理员权限。
- `move_desktop_icon` 返回系统**实际**放置的位置（开启"将图标与网格对齐"时会吸附）；开启"自动排列图标"时返回 `NotApplied`。它会修改用户桌面的真实布局（资源管理器会持久化），调用前请自己保存原位置。
- 坐标是桌面列表视图的客户区像素。
- 不能创建、删除、重命名图标，也不处理桌面右键菜单。

### 应用目录（`apps`）

- 数据源是 `shell:AppsFolder`（与系统开始菜单"所有应用"同源），同时包含传统程序和 UWP 应用；`app_id` 对 UWP 是 AUMID（含 `!`），对传统程序是 `{已知文件夹GUID}\相对路径`。
- `list_apps()` 实测约 260 ms（146 个应用），不要放在 UI 帧循环里；结果可缓存。`app_icon` 取系统图标缓存里最接近尺寸的图标，没有专属图标的条目会得到通用文档图标。
- `launch_app` 的 `Ok` 只表示 Shell 接受了请求，不保证窗口已出现。
- **不包含**：固定项/最近使用（系统没有稳定的公开 API，需要自己持久化）、拼音搜索、跳转列表。

### 桌面 (`desktop`)

Win11 24H2 起 `DefView` 与背景 `WorkerW` 都是 `Progman` 的子窗口，经典的"挂到 WorkerW"做法失效。
本库在管理员下 `SetParent` 到 `Progman` 并把 Z 序放在 `DefView` 之下；被拒绝时自动降级为置底的工具窗口（Win+D 后需 `resend_to_bottom`）。
参考：[Lively 相关微软说明（经 StackOverflow 转述）](https://stackoverflow.com/questions/79818519/display-directly-on-screen-work-on-windows-10-not-on-windows-11)。

### Replace 模式的工作区

Replace 下我们不能用 `SHAppBarMessage`，所以屏幕工作区（最大化窗口能用的范围）怎么留给自绘条是个独立问题：

| 情形 | 做法 |
| :-- | :-- |
| 原生任务栏在同一边、没有自动隐藏 | 借用 explorer 仍保留着的预留，**不改工作区**，也不写状态文件 |
| 原生任务栏**自动隐藏**（没有预留） | 库自己用 `SPI_SETWORKAREA` 预留 `appbar_thickness` |
| 自绘条停靠的边与原生任务栏**不同** | 预留自绘条这一边，**释放**原生任务栏被隐藏后留下的死区（仅当那条边的预留厚度与原生任务栏吻合时；否则认为是别的程序的，不动） |

实测中三个容易做错的点（都有对应的断言，见 `examples/work_area_test.rs`）：

1. **不能带 `SPIF_SENDCHANGE`。** 广播的 `WM_SETTINGCHANGE` 会让 explorer 的任务栏窗口重新计算工作区，在自动隐藏（没有预留）时
   它会在不到 1 秒内撤销我们的预留，库每秒再重设一次，工作区在两个值之间"拉锯"，最大化窗口会跳。库改为自己设置，
   再单独通知除 explorer 任务栏以外的窗口。
2. **已经最大化的窗口不会自己调整。** 不广播时它们仍按旧工作区摆放（盖住自绘条），退出时也不会长回去。试过的办法里
   `SWP_FRAMECHANGED` 只能让窗口缩小、不能放大，`SC_MAXIMIZE` 对已最大化的窗口是空操作，还原再最大化会闪；
   库最终按"旧工作区 → 新工作区"的边框偏移显式设置新矩形（缩小、放大都有效，保持最大化状态，不闪）。
3. **只记录并撤销我们自己改的那几条边**（边、改前、改后），不保存整块矩形。别的 AppBar 程序在我们运行期间占用了其他边，
   退出时不会被覆盖，也不会被漏掉。

崩溃保护：改动写入 `%TEMP%\win-desk-kit\workarea-<pid>.txt`。进程内的 panic / 控制台 / 异常处理器、独立看门狗、
`win-desk-watchdog.exe --restore` 都据此撤销。**只有 `abort` 且没有看门狗时预留会残留**（和原生任务栏被隐藏一样），
下次运行 `--restore` 即可清理。

局限：
- 用户**在运行期间切换"自动隐藏任务栏"**：库用"原生任务栏窗口是否贴边"判断并作废旧记录。`ABM_SETSTATE` 切换后注册表不更新、
  Replace 下 `ABM_GETSTATE` 又会发给我们自己，所以只能用窗口矩形这个间接信号。**这条路径没有在真机上测过**
  （Replace 运行时无法从外部触发切换），只有"外部改写工作区后库会重新预留"的模拟测试。
- 多显示器：**在 Win10 虚拟机的两块虚拟显示器上验证过**（见 `examples/multimon_test.rs`，对称与"第二块更小且垂直错开"两种布局，都是 100% DPI）。`SPI_SETWORKAREA` 靠矩形判断是哪块显示器，实测各自独立。**没有验证**：混合 DPI、第二块屏在主屏左边/上边（负坐标）、3 块及以上、物理多显示器、Win11 上的多显示器。

### 作为外壳处理第三方 AppBar（Replace）

Replace 下宿主窗口占用了 `Shell_TrayWnd`，所有程序调用 `SHAppBarMessage` 时消息都发给我们。**以前我们一律忽略**，
其他 AppBar 程序（侧栏、Rainmeter、别的自绘条）注册会失败。现在像 explorer 一样处理：

| 消息 | 行为 |
| :-- | :-- |
| `ABM_NEW` / `ABM_REMOVE` | 注册 / 注销（重复注册返回 FALSE；`enable_appbar(false)` 时拒绝，让对方当普通窗口） |
| `ABM_QUERYPOS` / `ABM_SETPOS` | 把请求的矩形调整成不压住我们的条与其他 AppBar：沿停靠边保持厚度、往已被占用的位置里面退让；上/下边铺满宽度，左/右边夹在上下占用之间。`SETPOS` 提交后并入工作区 |
| `ABM_GETTASKBARPOS` | 返回**我们的**任务栏条（边与矩形） |
| `ABM_GETSTATE` / `ABM_SETSTATE` | 返回 0（我们没有"自动隐藏/始终置顶"设置；实测真实 explorer 在本机也返回 0） |
| `ABM_GETAUTOHIDEBAR` / `ABM_SETAUTOHIDEBAR`（含 `EX`） | 返回 FALSE：不支持自动隐藏的 AppBar |
| `ABM_ACTIVATE` / `ABM_WINDOWPOSCHANGED` | 接受，无动作 |

- 位置变化时向**其他**已注册的 AppBar 发 `ABN_POSCHANGED`；全屏应用出现/消失时向全部发 `ABN_FULLSCREENAPP`。
- 它们占用的位置并入我们的"按边记录的改动"，所以**崩溃时一起被还原**（panic 钩子、看门狗、`--restore`），
  与"自动隐藏时自己预留"两种机制可以叠加（实测：自动隐藏 + 底部第三方 AppBar → 底部 132px，退出全部撤销）。
- 进程不注销就消失（崩溃、被杀）：每秒清理，≤4 秒内释放它的预留并发 `ExternalAppBarChanged{rect: None}`。
- 事件 `ExternalAppBarChanged{hwnd, edge, rect}`：让你的 UI 知道旁边多了/少了什么。
- 线协议（实测抓包得出，写在 `src/appbar_host.rs` 的模块文档里）：`WM_COPYDATA`，`dwData == 0`，64 字节，结果经
  `SHLockShared` 写回共享内存。

**局限**：
- **真实程序验证：Windows 自带的放大镜（停靠模式）**注册成功——它发的是 `ABM_NEW`→`QUERYPOS`→`SETPOS`→每条边的 `GETAUTOHIDEBAR`/`GETSTATE`，工作区顶部随之预留 150px，被强杀（没发 `ABM_REMOVE`）后 ≤3 秒清理。除此之外只用自己写的客户端（`examples/appbar_client.rs`，同一个 `SHAppBarMessage`）验证过。**没有验证过 Rainmeter 之外的第三方侧栏**；注意 **Rainmeter 本身不使用 AppBar 协议**（小组件是普通桌面窗口），不在这条覆盖范围内。
- **32 位调用方**（WOW64）的报文更短、布局不同，**不支持，也不计划支持**（返回 0）。本库的范围只含 64 位 Windows。
- **DPI 不感知的 AppBar** 发来的是虚拟化坐标，没有换算。
- 多显示器：见上，只在 Win10 虚拟机的两块虚拟显示器上验证过。
- 其他程序若找到的是 explorer 自己的（被我们隐藏的）`Shell_TrayWnd` 而不是我们的，注册会落到 explorer 上；我们把宿主窗口置于最顶层使 `FindWindow` 优先命中它，但没有对这个顺序做保证。

### 异步

`EventStream`（`ShellHost::start_async` 或 `EventStream::new(rx)`）把事件通道桥接成 `async` 接口，**不依赖任何运行时**
（`std` 实现：一个后台线程 + 共享队列 + `Waker`）：

```rust
let (host, mut events) = ShellHost::start_async(config)?;
while let Some(ev) = events.next().await { /* ... */ }
```

- 取消安全：`next()` 的 `Future` 被丢弃（`select!`、`timeout` 落选）不丢事件。
- 宿主 `shutdown` 后取空队列即返回 `None`；`EventStream` 丢弃后桥接线程在 ≤100ms 内退出。
- 队列**无界**，与 `mpsc::channel` 一致，长期不消费会一直占内存。
- 启用 `futures` feature 后实现 `futures_core::Stream`，可配合 `StreamExt`。
- 已在真实 tokio 单线程运行时里验证（`examples/async_test.rs`）；没有在 async-std、smol 上试过，但实现里只用了 `std::task`。

### 任务栏按钮闪烁

`WindowFlashing{hwnd, flashing}` 来自 ShellHook（`RegisterShellHookWindow`）。**实测**闪烁期间系统交替发 `HSHELL_FLASH`（亮）和 `HSHELL_REDRAW`（灭），
所以库把一次闪烁合并成一个 `flashing:true`，直到窗口被激活/销毁（立即发 `false`），或"灭"之后 1.5 秒内没有再亮（有 1.5~2.5 秒延迟）才发 `flashing:false`。

### 环境 (`env_guard`)

- **Win 键**：低级键盘钩子，运行在**独立线程**上（与会做阻塞跨进程调用的消息泵分开，否则会拖慢全系统键盘输入，超时后还会被 Windows 静默摘除）；单按 Win 松开时注入一次未映射虚拟键 `0xFF` 以消费该次按下（不弹开始菜单）并发 `WinKeyPressed`；组合键（Win+R、Win+Shift…）原样放行。
  事件在**松开**时触发（为了区分单按与组合）。未提升进程的 LL 钩子收不到发往提升窗口的输入。
- **全屏检测**：几何判断（前台窗口完整覆盖显示器且没有标题栏）与 `SHQueryUserNotificationState`（系统对"忙/D3D 独占全屏/演示模式"的判断）取并集，不依赖 AppBar。
  **注意**：Replace 模式下宿主窗口占用了 `Shell_TrayWnd`，而 `SHQueryUserNotificationState` 正是向它询问，所以此时它返回无效值，库只剩几何判断；独占全屏的游戏在 Replace 下是否命中**没有测过**。
- **睡眠/唤醒**：`SystemSuspending` / `SystemResumed`。唤醒后立即并在约 3 秒后各重新同步一次显示器与 AppBar，Replace 下重新隐藏原生任务栏。
  **真实的睡眠唤醒没有测**（无法在测试里让机器睡眠），测试用的是向宿主窗口投递真实的 `WM_POWERBROADCAST` 消息。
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

- 只在两个环境上验证（Win11 物理机、Win10 22H2 虚拟机，各一台）；**其他 Windows 版本、物理的 Win10 机器未验证**。虚拟机的显示适配器、DPI（100%）与物理机不同，结论不等于所有 Win10 机器。
- **Windows 10 与 Windows 11 的已知差异**（实测）：explorer 在原生任务栏窗口被隐藏再显示后，Win10 会丢弃没有注册 AppBar 的原始工作区预留，Win11 不会；所以在 Win10 上 Replace 宿主 `shutdown` 恢复原生任务栏后，别的程序用 `SPI_SETWORKAREA` 直接设置的预留会随之消失（真正注册过 AppBar 的不受影响）。另外 `SHQueryUserNotificationState` 在测试用的 Win10 虚拟机里基线就是 6（QUIET_TIME）且不随全屏变化，原因没有查明；库的全屏检测以几何判断为主，所以不受影响。
- 宿主运行在不允许脱离的 Job 里时，"被终端/IDE 杀进程树"这种退出无法自动恢复任务栏（会收到 `WatchdogSharesJob`）。
- **多显示器**只在 Win10 虚拟机的两块虚拟显示器上做过真机验证；几何计算另有单元测试（合成的双屏布局，含负坐标与混合 DPI）。
- **热插拔**用 VMware Tools 在运行中拿掉、加回第二块虚拟显示器验证过（**不是物理拔插**）。验证中发现并修掉了两个问题：explorer 重建副任务栏时会向"叫 `Shell_TrayWnd` 的窗口"（Replace 下是我们）注册 AppBar——旧代码把它当成第三方 AppBar 记账（运行期间第二块屏多占 40px，每次协商还叠加），而且因为 explorer 以为自己注册过了，宿主退出后那块屏**任务栏可见、工作区却没有它的预留**。现在：来自 explorer 自己任务栏窗口的注册只应答、不记账，退出时补回预留（前提：直接问 explorer 确认任务栏**没有**设为自动隐藏，且那扇窗口当前确实贴边）。**看门狗进程补不回**：它不知道进程内吞掉过哪些注册，宿主 `abort` 且恰好发生在热插拔之后时，这块屏会残留一段没有预留的任务栏，需要手动切一下"自动隐藏任务栏"让 explorer 重新注册。
- **`appbar_all_monitors` 默认是 `true`，而 `multimon_test` 之前的所有示例都用 `false`**：默认路径在这次之前从没有真机跑过。
- **`appbar_all_monitors` 默认是 `true`，而 `multimon_test` 之前的所有示例都用 `false`**：默认路径在这次之前从没有真机跑过。
- **远程桌面等其他会话事件**未测；`SessionState::Logon/Logoff` 只有解析，没有实测。
- **资源管理器文件右键菜单（`IContextMenu`）未验证**，原理上回投 `WM_COMMAND` 无效。
- **非管理员下的 Win 键拦截未验证**（测试无结论）；未使用物理键盘测试，只用 `SendInput`。
- 系统自带托盘图标（音量、网络）不可转发；Clash Verge 的托盘菜单在非管理员下读不到。
- 窗口过滤、图标提取对 UWP/打包应用只做了有限验证。
- 输入法状态的读取是跨进程的（`WM_IME_CONTROL`），不同窗口读到不同的值；但**没有做成受控变化验证**：输入法会把程序设置的开关改回去，对字符映射表注入 Shift 也没能切换中英模式。没有读取输入语言/键盘布局（TSF）。
- 网络状态没有 Wi-Fi 信号强度；系统状态变化推送是采样，不是系统回调。
- 睡眠/唤醒、独占全屏游戏、桌面右键菜单、任务栏按钮进度/叠加图标（`ITaskbarList3`）、Toast 通知、虚拟桌面切换、托盘溢出区等**没有实现或没有真机验证**，完整清单见 [docs/GAPS.md](docs/GAPS.md)。
- 菜单面板里的子菜单在演示中被平铺显示，未测试子菜单项点击。

## 示例与演示

`cargo build --examples --all-features` 后位于 `target/debug/examples/`。

| 示例 | 作用 | 需要 |
| :--- | :--- | :--- |
| `quickstart` | README 的最小示例 | — |
| `headless_inspector` | 实时打印窗口、系统状态与事件；`--replace` / `--appbar` / `--intercept-menu` / `--watchdog` / `--secs N`；`--restore` 急救 | — |
| `api_test` | 窗口操作、音量、AppBar 四边与动态更新，逐项 PASS/FAIL | 管理员 |
| `appbar_test` | AppBar 工作区、模拟显示器变化、全屏检测 | 管理员 |
| `rainmeter_test` | 真实 Rainmeter：托盘接管、拦截它的真实右键菜单（21 项、9 个带子菜单）、回投命令「管理」确认它真的执行并关闭弹出的窗口（Rainmeter 没运行时跳过；绝不执行「退出」） | — |
| `multimon_test` | 多显示器（`appbar_all_monitors` 默认路径）：Enhance 下各屏注册 AppBar、Replace 下主/副任务栏隐藏与恢复、自动隐藏时各屏各自预留、第三方 AppBar 只影响所在屏、崩溃后各屏还原（**会临时切换自动隐藏**；少于两块屏时输出 `[SKIP]` 且什么也不做） | — |
| `appbar_client` | 一个"第三方 AppBar"：真实 `SHAppBarMessage` 注册/查询/提交/注销并打印回调（可单独对着 explorer 运行做对照） | — |
| `appbar_host_test` | Replace 下宿主处理第三方 AppBar：叠放、退让、回调、不注销就消失、全屏回调、与自动隐藏叠加、宿主崩溃还原（会临时切换自动隐藏） | — |
| `work_area_test` | Replace 模式工作区：自动隐藏、不同边、他人占用、崩溃还原（**会临时切换任务栏自动隐藏设置**，结束时还原并校验） | — |
| `async_test` | 真实 tokio 运行时里消费真实宿主的异步事件流（会临时改音量并还原） | — |
| `display_change_test` | **真实切换分辨率**并核对 AppBar 重算（会闪屏） | 管理员 |
| `desktop_test` | WorkerW、桌面图标显隐、`SetParent` | 管理员（降级路径无需） |
| `thumb_test` | DWM 缩略图 | — |
| `tray_e2e_test` + `tray_app` | 用真实 `Shell_NotifyIconW` 的程序端到端验证托盘协议（V1/V4） | — |
| `tray_click_test` / `menu_exec_test` | 对真实托盘图标转发右键、执行菜单命令 | — |
| `sysstatus_push_test` | 系统状态变化推送：改音量/静音（会还原）、前台切换时的 IME | — |
| `power_fullscreen_test [--enhance]` | 睡眠/唤醒自愈（模拟系统消息）、全屏检测与去重 | — |
| `shellhook_test` | 任务栏按钮闪烁事件 | — |
| `desktop_icons_test [--readonly]` | 读取桌面图标、**临时移动一个图标并还原**（先备份位置） | — |
| `apps_test [--dump 目录]` | 枚举应用、取图标、启动字符映射表、搜索 | — |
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

调试环境变量：`WDK_DEBUG_HOOK=1`（菜单事件与读取失败原因）、`WDK_DEBUG_COPYDATA=1`（打印未识别的 `WM_COPYDATA`，以及 Replace 下收到的每条 AppBar 消息）、`WDK_DEBUG_WORKAREA=1`（Replace 下每块显示器每次校验的完整决策过程：当前值、基线、原生任务栏、规划结果、最终值，以及退出时补回预留的判断依据）。

> **运行这些示例前请知悉**：`Replace` 类示例会隐藏你的原生任务栏（看门狗与 `shutdown` 会恢复）；
> `display_change_test` 会切换分辨率（桌面图标可能被系统重新排布）；`session_test` 会锁屏；`explorer_restart_test` 会结束 explorer；
> `winkey_test` 会向前台窗口注入按键。

## 测试

```powershell
cargo test                                      # 默认 feature：36 个单元测试 + 文档测试（示例里需要 sys-status / desktop / apps / futures 的会被跳过）
cargo test --all-features                       # 40 个单元测试（协议解析与语义、菜单树、GetRect 协议、几何与工作区规划、serde 往返、单例、变化检测、应用搜索、异步事件流……）
cargo clippy --all-features --all-targets       # 0 警告
cargo doc --all-features --no-deps              # 公开 API 已全部有文档（#![warn(missing_docs)]），各特性组合 0 警告
```

**示例都假设默认 feature**（`--no-default-features` 下大部分示例编译不过，这是有意的：它们演示的就是默认能力）；
需要额外 feature 的示例在 `Cargo.toml` 里用 `required-features` 声明，缺 feature 时被跳过而不是让整个构建失败。

### 在虚拟机里做真机测试

[`tools/vm-agent`](tools/vm-agent/README.md) 是一个放在测试虚拟机里的提权代理（**不属于库**），比 `vmrun` 的来宾操作好用得多：同步返回输出与退出码、约 100 ms 一次调用、能截所有显示器。
Win10 与多显示器的验证都是靠它做的；README 里也记录了用 VMware 配出两块虚拟显示器时踩过的坑。

### 格式

整个仓库按默认的 `rustfmt` 配置格式化（没有 `rustfmt.toml`）。提交前运行 `cargo fmt`；`tools/vm-agent` 与 `demo/iced-shell`
是独立工程，要各自在目录里运行一次。CI 会用 `cargo fmt --check` 检查这三处。
那次一次性的全量格式化提交已登记在 [`.git-blame-ignore-revs`](.git-blame-ignore-revs)，GitHub 的 blame 页面会自动跳过它；
本地用 `git config blame.ignoreRevsFile .git-blame-ignore-revs` 启用。

### 持续集成

[`.github/workflows/ci.yml`](.github/workflows/ci.yml) 在 GitHub 的 Windows runner 上检查：clippy（`-D warnings`）、文档（`-D warnings`）、
格式（`cargo fmt --check`）、单元测试、默认 feature 下示例能编译、17 种 feature 组合、MSRV 1.75（只管库）、iced 演示与 vm-agent 两个独立工程。
**CI 绿灯只说明"能编译、静态检查通过、纯逻辑单元测试通过"**，不说明外壳行为正确——隐藏任务栏、托盘接管、AppBar、崩溃还原这些
只能在真实桌面上用下面的示例验证，runner 做不了。

单元测试之外的验证都是**真机交互式**的（上表中的示例）。一次完整的回归结果（含每一步的发现、失败原因与修复）见
[`docs/TEST_REPORT.md`](docs/TEST_REPORT.md)；代码审计发现的 28 个问题、修复与逐项验证见 [`docs/AUDIT.md`](docs/AUDIT.md)。摘要：

| 范围 | 结论 |
| :--- | :--- |
| 窗口列表/事件/操作、系统状态（含写音量） | ✅ |
| AppBar 四边与动态更新、全屏检测、真实分辨率切换 | ✅（管理员） |
| 托盘：8 个真实图标、V1/V4 端到端、`GetRect`、Clash/蓝牙/Argus/火绒 | ✅ |
| 菜单：拦截、降级、命令执行（蓝牙"打开设置"） | ✅ |
| 桌面层：WorkerW、`SetParent`、图标显隐 | ✅（管理员） |
| 桌面图标读写、应用目录、系统状态推送、闪烁事件、托盘通知类回调 | ✅ |
| 睡眠/唤醒（模拟消息）、全屏（`QUNS` 与几何） | ✅（真实睡眠、独占全屏游戏未测） |
| Win 键 | ✅（管理员，注入按键） |
| Guard 全路径、看门狗监督、锁屏自愈、explorer 重启自愈 | ✅ |
| 非管理员完整跑一遍 | 按设计降级；Clash 菜单读不到 |
| **Windows 10 22H2（虚拟机）**：AppBar、Replace 隐藏/恢复、工作区、崩溃保护矩阵、看门狗监督、explorer 重启自愈、托盘 e2e、菜单拦截、Win 键、真实分辨率切换、桌面层、桌面图标读写、缩略图 | ✅（见 [TEST_REPORT](docs/TEST_REPORT.md) 的 Win10 一节） |
| **多显示器（Win10 虚拟机，两块虚拟屏，对称与不对称布局）**：Enhance 下两块屏各注册 AppBar；Replace 下主/副任务栏都隐藏与恢复；原生自动隐藏时每块屏各自预留且不拉锯；第三方 AppBar 只影响所在那块屏；崩溃后两块屏都还原 | ✅（`multimon_test` 29/29，见 [TEST_REPORT](docs/TEST_REPORT.md)） |
| 物理多显示器、混合 DPI、负坐标、3 块及以上、物理 Win10 机器、远程桌面、`IContextMenu`、非管理员 Win 键、Win10 上的锁屏自愈与真实托盘程序（Clash/蓝牙等） | ❌ 未验证 |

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
  desktop.rs        WorkerW、桌面图标显隐与读写、挂载窗口
  apps.rs           应用目录（枚举/图标/启动/搜索）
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

本项目采用双许可，你可以**任选其一**使用：

- [Apache License 2.0](LICENSE-APACHE)
- [MIT 许可](LICENSE-MIT)

SPDX 标识：`MIT OR Apache-2.0`。

版权署名为 “win-desk-kit contributors”，表示所有贡献者共同持有，而不是某一个人。

### 贡献

除非你明确另行声明，你有意提交、并被收录进本项目的任何贡献（按 Apache-2.0 许可证的定义），
都将按上述方式双许可（MIT 或 Apache-2.0，任选其一），不附加任何其他条款或条件。