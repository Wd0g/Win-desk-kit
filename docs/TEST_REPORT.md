# 实测记录与发现（按时间顺序）

> 这是开发过程中逐项实机验证的原始记录，保留了每一步的发现、失败原因与修复。
> 对外文档请看 [../README.md](../README.md)；各测试对应的可运行示例见 [../examples/](../examples/)。
> 测试环境：Windows 11 build 28000（26H1），单显示器 3840×2160 @150%，除注明外均为管理员权限。
>
> **说明**：下面第一至第三节是项目早期的设计文档，其中的“快速开始”“安全保护”表格已过时，以新 README 为准；
> 第四节起的内容仍是有效的实测记录。

---
# Win-desk-kit (Headless Shell Core)

**Windows 桌面重塑无头底层库** —— 纯数据驱动、无 UI 渲染耦合、兼容 Windows 10 至 Windows 11 最新版的 Rust 底层桌面外壳接管引擎。

负责屏蔽并接管 Windows 原生桌面外壳（`explorer.exe` 的视觉与交互部分），将底层的 Win32 / COM / WinRT 复杂通信封装为安全的 Rust 结构体与事件流（`mpsc::Receiver<ShellEvent>`），供上层任意 UI 框架（`egui`、`iced`、`GPUI`、`Tauri`、`Slint` 等）构建高度定制化的桌面环境。

---

## 一、 核心设计原则

1. **Headless（无头架构）**
   库内不含任何图形绘制代码，仅通过 `std::sync::mpsc::Receiver<ShellEvent>` 向外抛出状态变更事件，并暴露线程安全的方法供 UI 层触发系统动作（切换焦点、转发托盘点击、执行菜单命令、调整屏幕工作区等）。
2. **双模式与按需编译**
   - **完全替换模式 (`ShellMode::Replace`)**：隐藏原生任务栏（主屏 `Shell_TrayWnd`、副屏 `Shell_SecondaryTrayWnd` 及 Win11 XAML 宿主组件），注册自定义 AppBar 保留区，接管系统托盘与菜单。
   - **增强叠加模式 (`ShellMode::Enhance`)**：保留原生桌面与任务栏，仅挂载事件监听器与附加组件。
   - **Feature Flags 按需引入**：支持 `taskbar`、`tray`、`menu`、`sys-status`、`desktop`、`env_guard` 独立或组合编译。
3. **内存安全与熔断保护 (`ShellGuard`)**
   - 所有 Win32 跨进程指针与裸句柄操作严格收敛在库内部，对外仅暴露纯 Rust 结构体与无符号句柄 ID。
   - 内置 `Drop` 析构恢复、全局 `std::panic::set_hook` 熔断钩子、进程异常退出恢复，确保宿主程序 Panic 或退出时**瞬间恢复原生任务栏与桌面图标**，绝不让用户陷入“无桌面可用”的死锁状态。

---

## 二、 六大核心功能模块

| 模块名称 | Feature Flag | 核心职责 | 关键底层技术路线 |
| :--- | :--- | :--- | :--- |
| **1. 任务栏与窗口管理** | `taskbar` | 隐藏原生任务栏、保留屏幕工作区、追踪运行中窗口与 DWM 预览 | • 隐藏 `Shell_TrayWnd`、`Shell_SecondaryTrayWnd` 及 Win11 XAML 承载窗口<br>• `SHAppBarMessage` 注册屏幕保留区（支持多屏与 DPI 缩放）<br>• `EnumWindows` + `SetWinEventHook` 追踪窗口状态，`DwmRegisterThumbnail` 提供 GPU 级缩略图预览 |
| **2. 第三方系统托盘** | `tray` | 接管后台程序托盘图标、提取高清 RGBA8 图标、触发原生或自绘右键菜单 | • 抢占/代理 `Shell_TrayWnd` 接收 `WM_COPYDATA`，兼容解析 `NOTIFYICONDATAW` V1~V4 协议<br>• 启动时全局广播 `TaskbarCreated` 唤醒已运行软件重新注册图标<br>• `CopyIcon` + `GetDIBits` 将 `HICON` 实时光栅化为内存 RGBA8 字节流<br>• 转发左右键与坐标，配合 `AllowSetForegroundWindow` 确保微信/Electron 等自绘菜单正常弹出与失焦关闭 |
| **3. 原生菜单数据化** | `menu` | 拦截系统经典右键菜单并提取结构化数据，供 Rust 重绘统一风格 | • `SetWinEventHook` 捕获 `#32768` 系统菜单弹出事件（`EVENT_SYSTEM_MENUPOPUPSTART`）<br>• 隐藏原生窗口后通过 `MN_GETHMENU` 递归读取 `HMENU`（文本、ID、禁用/勾选状态、子菜单）<br>• 遇到 `MFT_OWNERDRAW` 无法解析文本时自动取消隐藏，降级放行原生菜单 |
| **4. 现代系统状态** | `sys-status` | 补齐隐藏原生任务栏后丢失的 WinRT/系统级状态指示器 | • 音量：CoreAudio (`IAudioEndpointVolume`)<br>• 网络：WinRT `NetworkInformation`<br>• 电池：`GetSystemPowerStatus`<br>• 输入法：`ImmGetContext` / `ImmGetConversionStatus` |
| **5. 桌面层改造** | `desktop` | 支持动态壁纸挂载、自定义桌面图标显隐控制 | • 向 `Progman` 发送 `0x052C` 分离出 `WorkerW` 层，暴露句柄供外部挂载动态壁纸/Widgets<br>• 定位 `SHELLDLL_DefView` / `SysListView32` 控制原生桌面文件图标显隐 |
| **6. 系统环境适配** | `env_guard` | 处理权限隔离、快捷键、全屏退避与系统休眠自愈 | • 权限放行：`ChangeWindowMessageFilterEx` 解决管理员权限软件托盘无法交互的问题<br>• 快捷键拦截：低级键盘钩子 `WH_KEYBOARD_LL` 拦截 Win 键，抛出自定义开始菜单事件<br>• 全屏退避：监听 `ABN_FULLSCREENAPP`，看视频/打游戏时通知 UI 自动隐藏任务栏<br>• 状态自愈：监听锁屏解锁（`WM_WTSSESSION_CHANGE`）与 `explorer.exe` 重启，自动重新接管 |

---

## 三、 快速开始

```rust
use win_desk_kit::prelude::*;

fn main() -> ShellResult<()> {
    // 1. 构建配置（默认 Enhance 安全预览模式，生产环境可切换为 ShellMode::Replace）
    let config = ShellConfig::builder()
        .mode(ShellMode::Enhance)
        .appbar_edge(AppBarEdge::Bottom)
        .appbar_thickness(48)
        .intercept_win_key(false)
        .build();

    // 2. 启动无头外壳宿主（自动挂载 Panic 熔断保护器 ShellGuard）
    let (host, events) = ShellHost::start(config)?;

    // 3. 获取当前桌面活动窗口快照
    #[cfg(feature = "taskbar")]
    for win in host.list_windows()? {
        println!("[Window] hwnd={:#x} title={}", win.hwnd, win.title);
    }

    // 4. 在 UI 线程或主循环中消费纯数据事件流
    for event in events.iter().take(10) {
        println!("收到桌面外壳事件: {:?}", event);
    }

    // host 离开作用域时，ShellGuard 自动恢复原生任务栏并释放所有钩子与 AppBar
    Ok(())
}
```

---

## 四、 安全保护（Guard）

| 场景 | 保护手段 | 验证情况 |
| :--- | :--- | :--- |
| 正常退出 / Drop | ShellGuard::drop 恢复任务栏、AppBar、桌面图标 | 已验证（Enhance） |
| Rust panic | 全局 panic hook 先恢复再继续 panic | 单元测试仅覆盖调用不崩溃 |
| Ctrl+C / 关闭控制台 / 注销 / 关机 | `SetConsoleCtrlHandler` | 已实现，未实测 |
| 硬件异常（访问违规等） | `SetUnhandledExceptionFilter` | 已实现，未实测 |
| 进程被强杀 / abort / 崩溃 | 独立看门狗进程 `win-desk-watchdog`（`cargo build` 随库产出） | 已验证：宿主被 Kill 后看门狗随即退出并执行恢复 |

`ShellConfig.watchdog`：`Replace` 模式默认开启；找不到看门狗 exe 时 `ShellHost::start` 直接失败，而不是无保护地隐藏任务栏。
看门狗 exe 默认在宿主 exe 同目录（或其上一级目录）查找，也可用 `.watchdog_path(..)` 指定。
手动急救：`win-desk-watchdog.exe --restore`（无参数亦可）。

---

## 五、 菜单拦截的实测与已知限制

- 复现脚本：`cargo build --all-targets --all-features` 后运行 `scripts/menu_test.ps1 -Mode normal|ownerdraw`
  （跨进程：`headless_inspector --intercept-menu` + `menu_popper`）。
- 已验证：跨进程读取菜单树（含子菜单、勾选、禁用、分隔线）；成功后约 10 ms 内取消原生菜单；
  含 `MFT_OWNERDRAW` 项时原生菜单保持显示并发出 `PopupFallbackNative`；`PopupClosed` 总会发出。
- 取消原生菜单使用向菜单所有者窗口发送 `WM_CANCELMODE`（`EndMenu` 只对本线程有效，跨进程无用）。
- **限制**：被取消后目标程序会认为用户“取消了菜单”。`execute_menu_command` 通过 `WM_COMMAND` 回投，
  只对按 `WM_COMMAND` 处理的程序有效；资源管理器等基于 `IContextMenu` 的 Shell 右键菜单需要另行处理，尚未实现。
  因此 `intercept_native_menu` 保持默认关闭，建议只对白名单进程开启。

---

## 六、 桌面层 (desktop) 的实测结论

测试环境：Windows 11 build 28000 (26H1)，与资源管理器同为 Medium 完整性级别。

| 能力 | 结果 |
| :--- | :--- |
| 发送 `0x052C` 并定位 `Progman` / `SHELLDLL_DefView` / `WorkerW` | 可用。新布局下 `DefView` 与 `WorkerW` 都是 `Progman` 的子窗口 |
| `SetParent` 到 `WorkerW` / `Progman`（含 `WS_CHILD`、`WS_EX_LAYERED`、DPI 感知等多种组合） | **全部 `ERROR_ACCESS_DENIED`**；在资源管理器启动的、不在测试 Job 内的进程里同样失败 |
| 隐藏/显示桌面图标（`ShowWindow` / `SetWindowPos` / `WM_COMMAND 0x7402`） | **无效**，`SetWindowPos` 返回 `ERROR_ACCESS_DENIED` |
| 隐藏原生任务栏 `Shell_TrayWnd` | 可用（作对照，说明不是通用的跨进程限制） |

库的处理：
- `attach_to_desktop_layer`：先尝试 `SetParent`，被拒时自动降级为“置底的工具窗口”（`DesktopAttachMode::BottomMost`）。
- `set_native_desktop_icons_visible`：回读 `IsWindowVisible` 核验，系统没有真正改变状态时返回 `Err`，不再谎报成功。
- 参考：Windows 11 24H2 起桌面窗口层级改变，见 [Lively 相关微软说明（经 StackOverflow 转述）](https://stackoverflow.com/questions/79818519/display-directly-on-screen-work-on-windows-10-not-on-windows-11)。

---

## 七、 多显示器 / DPI / 全屏（V0.3）的实测结论

开发机只有一块 3840×2160、150% 缩放（144 DPI）的显示器，因此：

| 能力 | 验证方式 | 结果 |
| :--- | :--- | :--- |
| 显示器枚举（物理像素、DPI、主屏、工作区） | 真机 | 通过 |
| 每屏 AppBar 矩形计算（含负坐标副屏、混合 DPI、厚度钳制、互不重叠） | 纯函数单元测试（合成的双屏布局） | 通过 |
| 显示器热插拔/DPI 变化后的重同步（`WM_DISPLAYCHANGE` / `WM_DPICHANGED`，防重入、防自触发） | 仅用模拟消息验证不崩溃、不产生多余事件 | **未经真实热插拔验证** |
| 全屏退避（`FullscreenAppChanged`） | 真机：自建全屏窗口 → `true`，关闭 → `false` | 通过（几何检测：覆盖整屏且无标题栏） |
| AppBar 注册 `ABM_NEW` | 真机 | **失败**：在 Windows 11 build 28000 上，连最小化的独立探针程序（`examples/abm_probe.rs`）也返回 `ERROR_ACCESS_DENIED` |

AppBar 被拒绝时，库会为每块显示器发出 `TaskbarEvent::AppBarRegistrationFailed`；此时系统不会替你预留工作区，
最大化窗口会盖住自绘任务栏，需要 UI 层自行处理。正因为 `ABN_FULLSCREENAPP` 只会发给已注册的 AppBar，
全屏检测改用了不依赖 AppBar 的几何判断（`ABN_FULLSCREENAPP` 若到达则走同一套去重状态）。

---

## 八、 权限结论：需要管理员权限

在 Windows 11 build 28000 上，以下能力在**非管理员**下全部被拒（`ERROR_ACCESS_DENIED`），**以管理员运行后全部成功**：
AppBar 注册、`SetParent` 到桌面窗口、隐藏桌面图标。托盘右键转发也受益（蓝牙图标由无响应变为成功拦截到 12 项菜单）。
可用 `win32_utils::is_process_elevated()` 检测；`Replace` 模式与 `desktop` 模块建议要求管理员权限（或后续用 `uiAccess` 清单替代）。
为什么非提升的 Medium 进程（与资源管理器同级）会被拒，本项目没有查明。

启动时若 `mode == Replace` 或 `enable_appbar` 且进程未提升，库会发出 `ShellEvent::Warning { code: WarningCode::NotElevated, .. }` 并**继续运行**
（随后每块显示器还会收到 `AppBarRegistrationFailed`）。已实测：提升运行无警告且 AppBar 注册成功；经资源管理器以普通权限启动则收到上述两个事件。

---

## 九、 Win 键拦截的实测（`examples/winkey_test.rs`）

用 `SendInput` 注入按键验证（注入按键同样会经过低级键盘钩子；未用物理键盘测试）：

| 场景 | 期望 | 结果 |
| :--- | :--- | :--- |
| 基线：未启用钩子，单按 LWin | 开始菜单打开（证明检测方法有效） | 打开（前台为 `SearchHost.exe`） |
| 启用钩子，单按 LWin | 收到 1 次 `WinKeyPressed`，开始菜单不打开 | 通过 |
| 启用钩子，单按 RWin | 同上 | 通过 |
| 启用钩子，Win+R | 无 `WinKeyPressed`，运行对话框正常打开 | 通过 |
| 启用钩子，Win+Shift 后释放 | 无 `WinKeyPressed`，开始菜单不打开 | 通过 |

机制：Win 键松开时若期间没有按过别的键，就注入一次未映射虚拟键 `0xFF` 的按下/抬起，让系统认为 Win 键已被“消费”，从而不弹开始菜单。

---

## 十、 Clash Verge（Tauri / `tray-icon`）无响应的根因：`Shell_NotifyIconGetRect`

`tray-icon` 在收到托盘回调后先调 `Shell_NotifyIconGetRect` 取图标矩形，**取不到就直接 `return 0` 丢弃该次点击**
（见 `tray-icon-0.28.0/src/platform_impl/windows/mod.rs` 的 `tray_proc`）。Replace 模式下 `Shell_TrayWnd` 是我们的窗口，
以前不应答这个请求，所以 Clash 对任何转发都没有反应。

线协议（对照真实 explorer 与被替换窗口的返回得出，见 `examples/getrect_probe.rs`）：`WM_COPYDATA`，`dwData == 3`，40 字节请求
`[签名 0x34753423][消息码][cbSize=32][保留][hwnd u32][uID u32][GUID 16]`。**一次 API 调用发两个请求，应答都在 `LRESULT` 里：**

| 消息码 | LRESULT |
| :--- | :--- |
| `1` | `x \| (y << 16)`：图标左上角（物理像素，16 位补码） |
| `2` | `w \| (h << 16)`：图标宽高 |

未注册的图标返回 0，API 随即失败。库现在会应答它；UI 层可用 `ShellHost::set_tray_icon_rect` 上报图标的真实屏幕位置，
未上报时用主屏底部条带的近似位置。单元测试 `test_shell_notify_icon_get_rect_protocol` 覆盖了协议与负坐标打包。

修复后实测（Replace 模式，`tray_click_test`）：Clash Verge 右键 → 拦截到 15 项菜单；蓝牙 12 项；Argus、火绒弹出各自窗口；
扬声器是 explorer 内部图标（回调消息为 0），无法转发。

## 十一、 iced 演示的点击交互（真实鼠标点击 + 截图核对）

- 点击窗口按钮：前台窗口由演示自己切换为被点击的最小化窗口（`无标题 - Notepad`）。
- 点击拦截菜单面板中的菜单项：`menu_popper cmd`（不用 `TPM_RETURNCMD`）收到 `WM_COMMAND id=1001`，
  即 `execute_menu_command` 端到端可用（对按 `WM_COMMAND` 处理的程序）。

---

## 十二、 会话锁屏/解锁自愈的实测（`examples/session_test.rs`，真实锁屏 + 人工解锁）

| 步骤 | 结果 |
| :--- | :--- |
| Replace 模式启动后，原生 `Shell_TrayWnd` 可见性 | false（已隐藏） |
| 调用 `LockWorkStation` | 收到 `SessionStateChanged(Locked)` |
| 模拟系统把任务栏重新显示 | 可见 = true |
| 用户解锁 | 收到 `SessionStateChanged(Unlocked)`，1.5 秒后原生任务栏再次被隐藏（自愈成功） |

顺带修掉两个只在 Replace 模式下才会暴露的缺陷：
1. `set_native_taskbar_hidden` 与 `ShellGuard::emergency_restore` 以前用 `FindWindow("Shell_TrayWnd")`，会先命中**我们自己的同名宿主窗口**，
   于是自愈时隐藏的是自己，真正的原生任务栏不受影响；panic/Ctrl+C 路径下恢复也会漏掉原生任务栏。现在改为枚举所有顶层窗口并跳过本进程自己的窗口。
2. `ShellHost::shutdown()` 以前不恢复原生外壳（要等 `Drop`），现在在消息泵退出、宿主窗口销毁之后立即恢复。

---

## 十三、 explorer.exe 重启自愈的实测（`examples/explorer_restart_test.rs`）

真实 `taskkill /F /IM explorer.exe`，Replace 模式运行中：

| 观察 | 结果 |
| :--- | :--- |
| 本机 explorer 被杀后是否自动重启 | **没有**（8 秒内未重启，测试里手动 `explorer.exe` 启动；这是本机的情况，不是库的行为） |
| 新 explorer 的 `Shell_TrayWnd` 出现后 | 最迟 1 秒内被周期检查重新隐藏（采样到 0 次可见；模拟模式实测 0.51 秒） |
| `TaskbarCreated` 到达（约新任务栏出现后 1.5 秒） | 收到 `ExplorerRestartSelfHealed`；第三方托盘图标与系统扬声器图标重新向我们的窗口注册（6 → 7 个） |
| 结束后 | 原生任务栏恢复可见 |

改进：Replace 模式下消息泵的 1 秒定时器会检查原生任务栏是否又可见，可见就再隐藏，不必等 `TaskbarCreated` 广播。

---

## 十四、 Guard 各保护路径的实测（`examples/guard_crash_test.rs`）

Replace 模式隐藏原生任务栏 2 秒后触发故障，进程死亡后检查原生任务栏是否可见：

| 故障 | 退出码 | 无看门狗 | 有看门狗 |
| :--- | :--- | :--- | :--- |
| `panic!` | `0x65` | 已恢复 | — |
| 空指针写入（访问违规） | `0xC0000005` | 已恢复（未处理异常过滤器） | 已恢复 |
| `CTRL_BREAK_EVENT` | `0xC000013A` | 已恢复（控制台事件处理器） | — |
| `std::process::abort()` | `0xC0000409` | **未恢复** | 已恢复 |

结论：panic、硬件异常、控制台事件都由进程内路径恢复；`abort` / 快速失败（`0xC0000409`）和被强杀这类不执行任何用户代码的退出，只有看门狗能兜底。
因此 `Replace` 模式默认启用看门狗是必要的，不是可选的优化。
（`panic` 一项在展开时 `Drop` 也会恢复，所以它本身不能单独区分 panic hook 与 `Drop`；`av` 与 `ctrlbreak` 不展开，才真正证明了各自的处理器。）

---

## 十五、 完整回归测试记录（2026-12-12，Windows 11 build 28000，单显示器 3840×2160 @150%，管理员权限）

| # | 步骤 | 结论 |
| :--- | :--- | :--- |
| 0 | 全特性组合编译（11 种 + 无特性）无警告；单元测试 14 个 | 通过（本机未安装 clippy，未检查） |
| 1 | Enhance 冒烟：窗口列表、`WindowCreated` / `WindowActivated` / `WindowDestroyed`（含被强杀进程）、音量/电源/网络/输入法 | 通过 |
| 2 | 菜单拦截：普通菜单（子菜单/勾选/禁用/分隔线、约 30 ms 内取消原生菜单、`PopupClosed`）与含自绘项的降级放行 | 通过 |
| 3 | AppBar：工作区底边 2088 → 2016（-72px）并在退出后恢复；模拟 `WM_DISPLAYCHANGE` 无多余事件；全屏窗口 `true` / `false` | 通过 |
| 4 | 桌面层：`WorkerW` 定位、隐藏/恢复桌面图标（回读核验）、`SetParent` 为 `Reparented` | 通过 |
| 5 | Replace + 托盘：8 个图标（V1/V4）、Clash/蓝牙菜单拦截（15/12 项）、Argus/火绒弹窗 | 通过 |
| 6 | Win 键：基线、LWin、RWin、Win+R、Win+Shift，且无遗留按下状态 | 通过 |
| 7a | Guard 故障矩阵：panic / 访问违规 / Ctrl+Break（无看门狗均恢复）、abort（无看门狗不可恢复，有看门狗恢复） | 通过 |
| 7b | **看门狗监督（新增）**：看门狗被杀 → 2 秒内自动重启并发 `WatchdogRestarted`；重启失败 → `WatchdogLost`；可执行文件恢复后再次自动拉起 | 通过 |
| 8 | iced 演示端到端：自动右键蓝牙 → 菜单面板渲染；点 ✕ 关闭面板；点最小化窗口的按钮 → 窗口还原并成为前台 | 通过（截图 + 真实鼠标点击） |
| 9a | 锁屏/解锁自愈（真实锁屏，人工解锁） | 通过 |
| 9b | explorer 重启自愈（真实 `taskkill`） | 通过 |

**未覆盖**：多显示器与真实 DPI/热插拔、`IContextMenu`（资源管理器右键菜单）、远程桌面会话事件、非 Windows 11 版本（Win10）、非管理员环境下 Replace/desktop 的完整表现。

---

## 十六、 补充测试记录（同日，管理员权限，除非注明）

| 项目 | 方式 | 结果 |
| :--- | :--- | :--- |
| clippy（lib / bin / examples / tests，全特性） | `cargo clippy --all-features --all-targets` | 修复 5 处后 0 警告 |
| serde 往返 | 单元测试（`serde_json` 作 dev-dependency）：配置（含 `PathBuf`）与 6 类事件 | 通过 |
| 窗口操作 API | `examples/api_test.rs`，对 regedit 执行 minimize / activate / maximize / close；对已销毁窗口返回 `Err` | 全部通过 |
| 音量设置 | 同上：改音量、静音开关、还原 | 通过 |
| AppBar 四边与动态更新 | 同上：Top/Left/Right/Bottom 各预留 72px，`update_appbar` 厚度 48→80 DIP，shutdown 后还原 | 通过 |
| DWM 缩略图 | `examples/thumb_test.rs`：注册、查询源尺寸、`visible=false` 隐藏、`Drop` 注销；整屏截图确认字符映射表的内容画在目标窗口里 | 通过 |
| 托盘协议端到端 | `examples/tray_e2e_test.rs` + `tray_app.rs`（真实 `Shell_NotifyIconW`）：V1/V4 各一遍，左/右/双击/中键/悬停的回调解码、V4 坐标与图标 ID、V1 不发 `WM_CONTEXTMENU`、`NIM_MODIFY`、气泡、`TaskbarCreated` 重注册、`NIM_DELETE`、强杀后僵尸图标清理 | 全部通过 |
| 真实分辨率切换 | `examples/display_change_test.rs`：3840×2160 → 2560×1440（DPI 随之 144→96）→ 还原 | `MonitorsChanged`、AppBar 重算、还原后矩形一致，全部通过 |
| 菜单命令执行 | `examples/menu_exec_test.rs`：拦截蓝牙托盘菜单，`execute_menu_command` 执行“打开设置” | 设置窗口真的打开，通过 |
| 非管理员（经资源管理器启动）| 同一批示例 | 见下 |

### 非管理员的实际表现

- 正常：窗口列表/事件、sys_status、托盘端到端（V1/V4 全通过）、普通菜单拦截、全屏检测、看门狗与 Guard。
- 按设计降级：AppBar 注册失败（`AppBarRegistrationFailed` + `Warning(NotElevated)`）；隐藏桌面图标返回 `Err`；`SetParent` 降级为 `BottomMost`。
- **Clash Verge 的托盘菜单读不到**：`MN_GETHMENU` 返回 `ERROR_ACCESS_DENIED`（管理员下成功，原因未查明；它与资源管理器同为 Medium 完整性）。
  库现在会发出 `MenuEvent::PopupNotIntercepted { reason }`，原生菜单保持显示，而不是静默忽略。
- 未能验证：非管理员下的 Win 键拦截——注入的按键连基线（不启用钩子时的开始菜单）都没生效，测试无结论。
  已知 Windows 规则：未提升进程的低级键盘钩子收不到发往提升窗口的输入。

### 未做 / 无法做

- 多显示器与真实热插拔（只有一块屏）。
- 资源管理器文件右键菜单（`IContextMenu`）：用脚本驱动资源管理器窗口不可靠（窗口未能成为前台、按键落到了别的程序），已放弃，**未验证**。
  原理上这类菜单靠 `TPM_RETURNCMD` 返回命令，不会收到 `WM_COMMAND`，回投无效。
- 纯 DPI 缩放比例切换（会修改系统持久设置）：仅通过分辨率切换间接覆盖了 DPI 变化路径。


---

## 附：文档整理时的两处修订

- `ShellConfig` 的 `intercept_native_menu` 默认值由 `true` 改为 `false`：拦截成功会取消用户本来要看的原生菜单，不应是静默默认行为。
  依赖旧默认值的示例（`tray_probe`）已改为显式开启；`menu_test.ps1` 的 normal / ownerdraw 回归在改动后重新通过。
- 新增 `examples/quickstart.rs`（README 的最小示例，已实际运行）。

## 附：发布准备时的修订

- 删除从未被发出的 `ShellEvent::Desktop` 与 `ShellEvent::GuardRestored` 变体；`DesktopEvent` 保留，作为 `desktop` 模块函数的返回值。
- 启用 `#![warn(missing_docs)]` 并补全文档（含事件变体字段）；各特性组合下 `cargo doc` 0 警告；修正了一处误入的韩文注释与已过时的 `Replace` 模式说明。
- 移除未使用的 `bitflags` 依赖；补 `LICENSE-MIT` / `LICENSE-APACHE`（Apache 文本取自 cargo 注册表中的标准副本）。
- 用 Rust 1.75 + MSRV 兼容锁文件对库（全部特性）执行 `cargo check` 通过，验证了 `rust-version = "1.75"`。

## 附：代码审计

全量代码审计发现 28 个问题（含 6 个 P1），修复与逐项真机验证见 [AUDIT.md](AUDIT.md)。


## 附：Replace 模式工作区与异步事件流

- `examples/work_area_test.rs`：29 项真机断言（自动隐藏/不同边/借用对照/他人占用/panic·abort·有无看门狗·`--restore`），
  过程中会切换任务栏"自动隐藏"，结束时校验 `ABM_GETSTATE` 与工作区回到初始值、注册表 `StuckRects3` 未变。
- `examples/async_test.rs`：真实 tokio 单线程运行时 + 真实宿主，7 项（含"等待期间心跳照常运行"、取消安全、`Stream` 轮询、shutdown 后以 `None` 结束）。
- 发现与纠正的错误假设见 [GAPS.md](GAPS.md) 的"本轮实测里纠正的错误假设"。

## 附：一次测试事故与"前台有全屏程序时拒绝运行"的保护

回归过程中用户恰好在全屏玩游戏（QUNS=2，前台为全屏窗口），而我没有先检查前台就连续运行了会抢焦点、模拟按键、改音量、移动光标、
临时切换任务栏自动隐藏的示例。这些测试当时都通过并还原了现场，但它们本不该在那时运行。表现出来的"失败"也是假象：
全屏检测测试的前提（基线不是全屏）不成立，shellhook 测试里被激活的窗口被游戏抢回前台。

改进：所有会抢焦点/模拟输入/改系统状态的示例（20 个，含 `session_test` 锁屏、`explorer_restart_test` 结束 explorer、
`display_change_test` 改分辨率）开头调用 `examples/common/mod.rs` 的 `refuse_if_fullscreen_app()`：
前台有全屏程序（几何判断或 `SHQueryUserNotificationState`）时直接以**退出码 3** 结束，不产生任何输出或副作用。
实测：全屏无边框窗口在前台时，6 个高风险示例都在 40–70 ms 内退出码 3；回归中途游戏再次开局，后续测试全部被拒绝，游戏未受影响。

另：`power_fullscreen_test` 的全屏部分依赖测试窗口真的成为前台窗口，现在先模拟按键获取前台资格并核对，
拿不到就报告 `[SKIP]` 而不是失败（之前的一次失败正是前台锁，不是库的回归；加固后连续 3 次通过）。

## 附：Replace 下处理第三方 AppBar

- `examples/appbar_host_test.rs`：39 项真机断言，宿主在进程内以 Replace 运行，`appbar_client.exe` 子进程用真实的 `SHAppBarMessage` 注册。
- 先抓包再实现：同一个客户端在实现前得到 `NEW ok=false` 与全部 `ret=0`；抓到的 64 字节真实报文被用作 `appbar_host` 单元测试的数据。
- 回归：`tray_e2e_test` 52/52、`power_fullscreen_test` 12/12、`work_area_test` 29/29、`api_test` 16/16、iced 演示端到端，均通过。
- 只用自己写的客户端验证；没有真正的第三方 AppBar 程序，没有 32 位调用方。

## 附：真实第三方程序实测（Rainmeter 4.5.28、Windows 放大镜）

**我事先的假设有一半是错的**：我以为 Rainmeter 会注册 AppBar，可以拿它测 AppBar 处理。实测刷新 Rainmeter 时宿主一条 `ABM_*` 消息都没收到：
它的小组件是普通的桌面窗口（类 `RainmeterMeterWindow`），根本不用 AppBar 协议。所以它验证的是另一件事；真正注册 AppBar 的是放大镜。

**Rainmeter（`examples/rainmeter_test.rs`，12/12）**：托盘接管（V1、图标光栅化）、拦截它的真实右键菜单（21 个顶层项，9 个带子菜单，6 条分隔线，
文本是中文界面）、用**命令 ID**（4004「管理」）回投 `WM_COMMAND` 后 Rainmeter 真的弹出了「Rainmeter 管理器」窗口，随后用 `WM_CLOSE` 关闭；
执行后托盘图标仍在、菜单可再次拦截且结构不变。绝不执行「退出」（4002）。

这个测试第一版有一项失败，值得如实记录：我最初选「刷新全部」(4001) 作为命令，断言"皮肤窗口句柄全部重建"。`execute_menu_command` 返回了 `Ok`，
但窗口句柄没有变——**这是我对 Rainmeter 刷新行为的假设错了**（刷新并不销毁重建窗口），不是库的问题，**但我当时没有办法证明刷新被执行了**。
所以换成了效果明确可观测的「管理」。结论是「回投命令这条路径对 Rainmeter 有效」（有可见窗口证明），而不是"刷新被执行了"。

**Windows 放大镜（停靠模式，真实的内置 AppBar 客户端）**：宿主在进程内以 Replace 运行，启动 `magnify.exe` 后按 Ctrl+Alt+D 切到停靠模式。
- 宿主收到：`ABM_NEW` → `ABM_QUERYPOS`（请求整屏顶部）→ `ABM_SETPOS`（顶部 150px）→ 对四条边各发一次 `ABM_GETAUTOHIDEBAR` 与 `ABM_GETSTATE`；
- 工作区变为 `(0,150,3840,2088)`：顶部被预留 150px，我们自己的底部 72px 保持不变；发出 `ExternalAppBarChanged{Top, Some(0,0,3840,150)}`；
- 结束放大镜进程（**它没发 `ABM_REMOVE`**）后 ≤3 秒工作区还原，发出 `ExternalAppBarChanged{rect: None}`；
- 结束后 `MagnificationMode` / `RunningState` 注册表与测试前一致。

放大镜这条**没有做成可重复的示例**：触发停靠要向前台发 Ctrl+Alt+D 按键，我不愿意把一个往别人窗口里发按键的测试留在仓库里；这次是手动跑的，Ctrl+Alt+D 发出时放大镜刚启动并在前台。
注册表里设 `MagnificationMode=3` 的做法我也试过，没有切到停靠，所以不能靠它自动化。

## 附：发布前整理时发现的问题

- **默认 feature 下 `cargo test` / `cargo build --examples` 编译失败。** 7 个示例（`api_test`、`apps_test`、`async_test`、
  `desktop_icons_test`、`desktop_test`、`ime_probe`、`sysstatus_push_test`）依赖非默认 feature。我此前所有验证都用 `--all-features`，
  所以一直没发现——任何人克隆仓库直接 `cargo test` 都会失败。现在用 `required-features` 声明，默认 feature 下 `cargo test` 通过（35 个单元测试）。
  注意 `cargo build` 遇到第一个失败就会停，要用 `--keep-going` 才能看全；我第一次列出的失败清单因此漏了 `ime_probe`。
- **CI 脚本的两个坑，只有把每个 step 的命令原样在本地跑一遍才暴露：** `--features ""` 会被 cargo 拒绝（空组合那一项会让 CI 变红）；
  GitHub 的 Windows 默认 shell 是 PowerShell，多行脚本里前面的命令失败会被吞掉、只看最后一条命令的退出码，会让"示例必须能编译"这类检查假绿。
  现在全局用 `bash -eo pipefail`，并用"前一条失败、后一条成功"的对照脚本确认会正确失败。
- **CI 本身没有在 GitHub 上跑过。** 本地做到的是：YAML 能解析，每个 job 的命令原样跑过且通过，MSRV job 在临时副本里完整重放。
  没法本地验证的：GitHub runner 上的环境差异（例如没有真实显示器、没有音频设备时 `lib.rs` 的单例测试会启动宿主窗口、
  `monitor` 的显示器枚举测试）。推送后第一次运行如果有红灯，以那次结果为准。

## 附：Windows 10 22H2 虚拟机实测

**环境**：VMware Workstation 26.0.1 里的 Windows 10 x64（22H2，build 19045.6456），单显示器 1684×1134 @100%，原生任务栏在底部 40px、未自动隐藏。
通过 `vmrun`（VMware Tools 来宾操作）拷入示例、在 `dev` 账户的已登录桌面里运行并取回输出；需要管理员权限的测试用"最高权限、交互式"的临时计划任务启动
（直接用 `vmrun` 启动得到的是 UAC 过滤后的令牌，`regedit` 会报 740 错误）。测试前虚拟机有快照；测试后删除了计划任务与来宾里的文件。

| 测试 | 结果 |
| :-- | :-- |
| `api_test` | 16/16（窗口操作、音量、AppBar 四边与 `update_appbar`） |
| `apps_test` / `async_test` / `sysstatus_push_test` / `ime_probe` / `shellhook_test` | 11 / 7 / 8 / 5 / 8，全过 |
| `thumb_test` / `desktop_test` / `appbar_test` | 输出正常（缩略图 1→82 种颜色；WorkerW `Reparented`；工作区少 48px、全屏事件一进一出） |
| `desktop_icons_test`（含写入模式） | 8/8，图标布局与测试前一致 |
| `power_fullscreen_test`（Replace / `--enhance`） | 12/12、13/13（`--enhance` 里 `QUNS` 那条断言按下面的发现改成了跳过） |
| `tray_e2e_test` | 52/52 |
| `work_area_test` | 29/29（含平台校准，见下） |
| `appbar_host_test` | 39/39，**包括宿主机上被跳过的 S7**（全屏时第三方 AppBar 收到 `ABN_FULLSCREENAPP`） |
| 崩溃保护矩阵（panic / av / ctrlbreak / abort，有无看门狗） | 6/6 符合预期，`abort` 无看门狗残留（已知限制，`--restore` 后恢复） |
| 看门狗监督（杀掉后重启、无法重启后 `WatchdogLost`） | 通过，与宿主机一致 |
| `explorer_restart_test`（真的杀掉并重启 explorer） | 通过，收到 `ExplorerRestartSelfHealed` |
| `display_change_test`（真实切到 2560×1440 再还原） | 7/7 |
| `winkey_test` | 通过（单按 Win 被拦截；Win+R 不受影响） |
| 菜单拦截（`menu_popper` 普通 / 自绘） | 拦截 1 次 / 降级放行 1 次，与宿主机一致 |
| 真 AppBar 先向 explorer 注册、再启动 Replace 宿主 | 宿主运行期间和退出后预留都保持，AppBar 退出后工作区回到基线 |
| Replace 的可视化确认 | 运行期间截图里底部没有任务栏；`Shell_TrayWnd` 的所有者从 explorer 变成宿主，结束后恢复 |

**没有在 Win10 上跑的**：`session_test`（会锁屏，`vmrun` 没法输密码解锁）、`tray_click_test` / `menu_exec_test`（依赖宿主机上的 Clash、蓝牙图标）、`rainmeter_test`。

### 在 Win10 上发现的问题与纠正

1. **我先后给出了两个错误解释，第二个是被数据推翻的。** `power_fullscreen_test --enhance` 在 Win10 上失败：全屏期间 `QUNS` 返回 6，而测试期望 2~4。
   我第一反应是"Win10 对全屏窗口返回 6（Win11 返回 2）"，据此改了测试和注释；重跑后发现**基线本来就是 6**，全屏期间不变——所以根本不是"全屏时返回 6"。
   原因没有查明（注册表里没有 Toast/勿扰相关项）。正确的处理是：基线不是 5 时跳过这条断言并说明原因；库不改（把 6 当全屏会让用户开勿扰时误报）。
2. **`work_area_test` 的 E 项在 Win10 上失败**：`shutdown` 后右侧 100px 也没了。不带本库做对照实验（只隐藏再显示 explorer 的任务栏窗口）：
   **Win10 的 explorer 会丢弃没有注册 AppBar 的原始工作区预留**，Win11 不会。所以是平台行为，不是库的撤销逻辑出错。测试改成先校准平台行为再设期望。
   **代价**：这一项在 Win10 上的断言变弱了，"只撤销自己那条边"在 Win10 上没有被真机直接验证（单元测试和 Win11 验证过）。
3. **两个测试硬编码了 72px**（宿主机 150% DPI 下的值），虚拟机里原生任务栏 40px、我们自己的条 48px（48 DIP @100%）。改成区分"原生任务栏厚度"（借用预留时）和"自己预留的厚度"，宿主机上结果不变（29/29，37/37 + 1 项因前台锁跳过）。
4. **`ctrlbreak` 用例会让我的运行器控制台停在"终止批处理操作吗(Y/N)?"**，之后的 `winkey_test` 把按键打到了这个卡住的控制台上，表现为超时。清掉后 14 秒跑完、结果与之前一致。这是测试运行器的副作用，不是库的问题。
5. **我的 PowerShell 辅助脚本出过三次问题**：`ProcessStartInfo.ArgumentList` 在这个 PowerShell 里是 null，13 次调用在启动前就失败了；`dot-source` 被执行策略禁止；有一条命令因为文本里的字符被工具拒绝执行。都发生在测试运行器里，没有在来宾里留下任何东西。
6. 清理后核对：任务栏设置的 `flags` 与停靠边没变；`StuckRects3` 里存的屏幕尺寸字段被 explorer 按当前分辨率重写了（旧值是 1024×768 时代的），所以**不是字节级一致**，但用户可见的设置没变。

## 附：多显示器（Win10 虚拟机，两块虚拟显示器）

**为什么之前没测**：只有一块物理屏。**怎么做到的**：从虚拟机快照做**链接克隆**（原虚拟机不动），在克隆的 vmx 里加
`svga.numDisplays = "2"`、`svga.autodetect = "TRUE"`、`guestInfo.svga.wddm.bootTopology = "1920x1200+0+0 1920x1200+1920+0"`，**开机时**得到两块显示器；
运行时用 `VMwareResolutionSet.exe <主屏> <总数> , x y w h , x y w h` 拿掉/加回第二块。

**一路上被推翻的假设**：
1. 只写 `svga.numDisplays`、不写 `bootTopology`：来宾里始终只有 1 个显示器，`DISPLAY2` 一直是 `attached=False`，`DisplaySwitch /extend` 也没用。
2. `VMwareResolutionSet` 在**没有** `bootTopology` 时会把两个段合并成一块 3542×1200 的大屏，不是两块显示器。
3. **Workstation 的图形界面窗口会覆盖拓扑**：日志里出现 `Tools_SetGuestResolution: Sending rpcMsg = Resolution_Set 3542 1200`——是宿主侧的"自动适应客户机"在跟着窗口调整。
   关掉 `vmware.exe` 界面进程、以无界面方式启动后才稳定（连续观察 4 分钟 `monitors=2`）。
4. 文档建议的 `guestInfo.svga.wddm.modeset="FALSE"` + `restrictModesToBootTopology="TRUE"` 在这里**反而让第二块显示器消失**，去掉后正常。
5. 不带 `-snapshot` 的链接克隆会在**原虚拟机上自动新建一个快照**（`Clone`）。测完后已删除，并把原虚拟机还原到"快照 1"后重新启动。

**`examples/multimon_test.rs`**（只有 1 块屏时输出 `[SKIP]` 且什么也不做）：对称布局与"第二块 1280×1024 且垂直错开 100px"的布局，**各 29/29**。覆盖：
Enhance 下两块屏各注册 AppBar（工作区各自少 48）；Replace 下主/副任务栏都隐藏与恢复，借用预留时工作区不变；原生自动隐藏时每块屏各自预留 48、3.5 秒内只有 1 种状态；
第三方 AppBar 停靠在第二块屏右侧只影响那块屏、停靠在第一块屏左侧只影响第一块；崩溃（panic、abort+看门狗）两块屏同时还原，abort 无看门狗两块屏都残留、`--restore` 后都清理。

**热插拔（手动，没有做成示例，因为依赖 VMware Tools 的工具）**：运行 Replace 宿主时拿掉、加回第二块显示器。每次都收到 `MonitorsChanged` 与对应的 `WorkAreaChanged`，没有崩溃或警告；
~~宿主正常退出后现场完整还原~~ **（这句是错的，见下面的"更正"）**。**发现**：加回之后第二块屏底部被预留 88px（我们的 48 + 40px 原生残留），多占 40px 直到退出。
事件序列里主屏还出现过一次 1152→1160 的条带抖动（先按"自己预留"算，随后又借用原生预留），最终收敛。

**没验证**：混合 DPI、第二块屏在主屏左/上（负坐标）、3 块及以上、物理多显示器、Win11 多显示器。两块虚拟屏都是 100% DPI。

## 更正与跟进：热插拔后多占 40px（已修复）

### 先更正我之前说错的话
上一节写"宿主退出后现场完整还原"，**是错的**。那次观察用的是 `System.Windows.Forms.Screen.AllScreens`，它在没有消息泵的长驻进程里会**缓存**结果（拿掉显示器之后还说有两块、工作区也是陈旧的）。
换成直接调系统接口（`EnumDisplayMonitors` + `GetMonitorInfo`）后看到真实状态：宿主退出后第二块屏 **任务栏可见、工作区却没有它的预留**（`reserved_bottom=0`），explorer 自己也不会纠正（等了 45 秒）。

### 根因（有数据，不是猜）
1. Replace 下我们的宿主窗口类名也是 `Shell_TrayWnd`。explorer 在热插拔时重建副任务栏，把 AppBar 注册（`ABM_NEW/QUERYPOS/SETPOS`）发给"叫这个名字的窗口"——也就是我们。
2. 旧代码把它当成**第三方 AppBar** 记账并并入工作区：窗口句柄 `131298`、矩形 `(1920,1112,3840,1152)` 与探针里 explorer 重建的副任务栏**完全一致**；`[workarea]` 调试日志里该显示器的记录是 `Bottom:0→48`、`0→80`、`0→88`，每次重新协商都叠加，直到 88 = 40（它自己）+ 48（我们自己预留）。
3. explorer 因为我们应答了成功，**以为自己注册过了**，之后不会再向系统注册。我们退出、把原生任务栏显示出来后，那块屏上任务栏可见，工作区没有它的预留，最大化窗口会盖住它。
4. **这是上一轮新写的 AppBar 处理（`appbar_host`）引入的**，当时没有区分"explorer 自己的任务栏窗口"和"第三方程序"。

### 修复
- 来自 explorer 自己任务栏窗口的 `NEW/REMOVE/QUERYPOS/SETPOS/ACTIVATE/WINDOWPOSCHANGED`：只应答成功，**不记账、不并入工作区、不发 `ExternalAppBarChanged`**，但记下它提议的位置。
- 恢复时（所有路径共用的 `emergency_restore`）补回被吞掉的那些注册对应的预留，**只在两个条件同时满足时**：explorer **没有**设为自动隐藏；那扇窗口当前的真实矩形确实贴边且厚度一致。

### 修复过程中我自己犯的错（都是被测试抓出来的）
1. **我的合理性检查有缺陷**：`plan_native_repair` 的厚度上限最初用的是显示器较长边的一半（960），900px 的"任务栏"会被放行、把 1200 高的屏预留到只剩 300px。单元测试 `native_repair_tops_up_only_the_missing_reservation` 抓到，改成垂直于停靠边那一维的一半。
2. **第一版修复让 `multimon_test` 退化**（29/29 → 24/29）：自动隐藏开着时，explorer 照样会发 `ABM_SETPOS` 提议它停靠时的位置，我也补回了，结果在自动隐藏时错误地预留了 40px。**这正是我事先担心的陷阱，当时的缓解（"只补我们吞掉的"）不够。** 是重跑已有的多显示器测试才发现的，不是新写的测试。
3. **第二版用"窗口当前矩形是否贴边"判断自动隐藏，仍然失败**：Win10 的**副任务栏**在自动隐藏时矩形仍然贴边（主任务栏才会滑出屏幕）。`[repair]` 调试日志里同一扇窗口 `贴边且一致=true` 而自动隐藏是开的。
4. **最终方案**：直接把 `ABM_GETSTATE` 按抓包得到的线协议发给 explorer 的主任务栏（`SHAppBarMessage` 会发给"第一个叫 `Shell_TrayWnd` 的窗口"，Replace 下可能是我们）。先在虚拟机里用不带库的脚本验证：自动隐藏关返回 0、开返回 1，来回切换读数一致；Win11 上由 S9 的"补回"断言间接验证（读不对它就会失败）。读不到时按"不确定"处理：不补。

### 验证
- `examples/appbar_host_test.rs` 新增 S9（用类名 `Shell_SecondaryTrayWnd` 的另一个进程冒充 explorer 的副任务栏）、S9b（它注销后退出时不补）、S9c（窗口不贴边时不补）。
  **同一份测试在修复前的库（`a5c7532`，用 `git worktree` 检出）上 FAIL=3，修复后 FAIL=0**——说明它抓得住这个缺陷。
  注意：这个对照是用 S9 的**早期版本**做的（假窗口当时是 10×10）；之后为了配合"贴边"检查，假窗口改成了像真任务栏一样贴边，并新增了 S9c，**这个最终版本我没有再对修复前的库复测**。
- Win10 虚拟机（两块屏）：`appbar_host_test` 48/48，`multimon_test` 29/29；**原始热插拔场景**（运行中拿掉再加回第二块屏，退出后不做任何手动修复）退出后与基线完全一致。
- Win11 宿主机：`appbar_host_test` 48/48（含 S9）、`work_area_test` 29/29、`api_test` 16/16、崩溃矩阵 6/6；任务栏注册表设置未变。

### 没有证实的猜测
我怀疑 **explorer 重启**会触发同样的问题（新任务栏也会向我们注册）。实测重启期间**没有任何 AppBar 消息**发给我们，工作区与基线一致——**猜测没有被证实**，这条路径不受影响，也不是这次修复的覆盖范围。

### 仍然存在的限制
- 宿主 `abort`、由**看门狗**恢复时，看门狗是另一个进程，不知道进程内吞掉过哪些注册，补不回。要手动切一下"自动隐藏任务栏"让 explorer 重新注册（我在虚拟机里验证过这样有效；不能做进库，因为它会临时改用户的设置）。
- 只验证了 VMware 的虚拟显示器热插拔，不是物理拔插；explorer 的行为在不同版本上可能不同。
