# 代码审计记录（2026-12-12）

范围：`src/` 全部模块、`src/bin/win-desk-watchdog.rs`、`demo/iced-shell`、`Cargo.toml`。
方法：逐文件通读，按"是否会导致错误行为/资源问题/误导使用者"分级；修复后用单元测试与真机示例回归。

级别：**P1** 会导致错误行为或卡死；**P2** 特定条件下出错、安全/健壮性问题；**P3** API/文档/代码质量。

| # | 级别 | 位置 | 问题 | 处理 |
| :-- | :-- | :-- | :-- | :-- |
| 1 | P1 | host | 全局单例 `GLOBAL_PUMP_CTX`：同时启动两个 `ShellHost` 会互相覆盖上下文，第一个宿主的 `WM_DESTROY` 不再 `PostQuitMessage`，其 `shutdown()` 永远阻塞在 `join` | 进程内只允许一个活动宿主，第二个 `start` 返回 `InvalidConfig` |
| 2 | P1 | host | 任何进程都能向 `Shell_TrayWnd`（即 Replace 下我们的宿主）投递 `WM_CLOSE`/`WM_QUIT`，静默停掉消息泵：钩子、托盘全部失效而任务栏仍被隐藏 | 只有 `shutdown()` 发起时才处理关闭/退出；其他来源忽略 |
| 3 | P1 | env_guard | 低级键盘钩子装在消息泵线程上，而该线程会做阻塞的跨进程调用（`MN_GETHMENU` 最长 750ms、`WM_GETICON`、`SHAppBarMessage`）：全系统键盘输入卡顿，超时后 Windows 会**静默摘除**钩子 | 钩子移到独立线程 |
| 4 | P1 | tray | 对未注册图标的 `NIM_MODIFY` 被当成新增：破坏"先 MODIFY、失败再 ADD"的常见写法，并产生没有回调消息的图标 | 返回失败（`FALSE`），不改动注册表 |
| 5 | P2 | tray | `NIM_ADD` 把联合体字段 `uTimeout` 当成版本号；`NIM_SETFOCUS` 返回失败；`WM_COPYDATA` 返回值与是否成功处理无关 | 版本只来自 `NIM_SETVERSION`；返回值反映处理结果 |
| 6 | P2 | win32_utils | 图标/位图光栅化按对方声明的尺寸分配内存；任何进程都能注册一个超大 `HICON` 让宿主分配数百 MB | 限制最大 512×512 |
| 7 | P2 | guard | panic/控制台/异常处理器在进程整个生命周期内都会**无条件**恢复（即使是 Enhance 模式或宿主早已关闭） | 处理器只在本库确实隐藏/占用了东西时恢复；公开的 `emergency_restore` 保持无条件 |
| 8 | P2 | guard | `SetUnhandledExceptionFilter` 覆盖了已有的过滤器（崩溃上报器等）且不链式调用 | 保存并链式调用之前的过滤器 |
| 9 | P2 | guard | 崩溃恢复路径对 explorer 窗口同步 `ShowWindow`，explorer 卡死时会把崩溃中的进程也卡住 | 恢复路径改用 `ShowWindowAsync` |
| 10 | P3 | guard | 恢复时把我们自己（同名 `Shell_TrayWnd`）的宿主窗口也 `SW_SHOW` | 跳过本进程窗口 |
| 11 | P2 | guard | 看门狗继承控制台与 Job：控制台 Ctrl+C 会连带杀死看门狗；终端/IDE 结束进程树（Job）时看门狗与宿主一起被杀，无人恢复 | `DETACHED_PROCESS \| CREATE_NEW_PROCESS_GROUP`，并尝试 `CREATE_BREAKAWAY_FROM_JOB`；**Job 不允许脱离时无法修复**，改为发 `Warning(WatchdogSharesJob)` |
| 12 | P1 | menu | 所有 `#32768` 都被拦截，包括普通程序菜单栏的下拉菜单（Alt / "文件"菜单）：开启拦截后所有经典程序的菜单栏都会被取消 | 只拦截弹出式菜单（`GUI_POPUPMENUMODE`） |
| 13 | P2 | host/menu | 拦截成功后我们取消了原生菜单，紧接着又发出 `PopupClosed`；按事件名理解去关闭自绘菜单的 UI 会立刻把菜单关掉 | 被拦截的菜单不再发 `PopupClosed`（只对保持原生显示的菜单发） |
| 27 | P3 | host | `intercept_win_key` 的钩子安装失败被 `.ok()` 静默吞掉 | 发 `Warning(HookInstallFailed)` |
| 28 | P3 | host | `GetMessageW` 返回 -1（消息泵自身出错）时直接退出循环，任务栏保持隐藏 | 标记停止并立即恢复 |
| 14 | P1 | sys_status | `ImmGetContext` 对**其他进程**的窗口总是返回 NULL，输入法状态永远是"关" | 改用 `ImmGetDefaultIMEWnd` + `WM_IME_CONTROL` 跨进程查询 |
| 15 | P2 | host | 全屏状态由 `ABN_FULLSCREENAPP` 与每秒几何检测分别写入、互相覆盖 | 两个来源分别记录后取并集 |
| 16 | P2 | tray | 转发点击前把对方的**隐藏**托盘窗口设为前台，焦点被抢到不可见窗口（explorer 不这么做） | 只 `AllowSetForegroundWindow`，由对方自己置前（需回归托盘测试） |
| 17 | P2 | taskbar | `activate_window` 被前台锁拒绝时仍返回 `Ok` | 未成为前台时返回 `NotApplied` |
| 18 | P2 | host | `shutdown(&mut self)` 无法通过 `Arc<ShellHost>` 调用；演示依赖 `Arc` 析构顺序，退出时的恢复实际可能来自看门狗 | `shutdown(&self)`，演示显式调用 |
| 19 | P3 | error | 看门狗失败、"调用成功但状态没变"都用 `MessagePumpError`；`ABM_NEW` 失败信息误导（实测原因是权限） | 新增 `Watchdog`、`NotApplied` 变体，错误枚举 `#[non_exhaustive]` |
| 20 | P3 | tray | 图标删除后 UI 上报的矩形不清理 | 删除/剔除时一并清理 |
| 21 | P3 | host | AppBar 注册失败在每次重同步时重复上报、反复建窗口 | 同一显示器配置下只尝试并上报一次 |
| 22 | P3 | desktop | `attach_to_desktop_layer` 文档仍写"一律被拒"；`attach_window_to_worker_w` 不处理 24H2 新布局 | 更正文档；旧函数标记 `#[deprecated]` |
| 23 | P3 | Cargo | `desktop` feature 拉入未使用的 COM/OLE 绑定 | 移除 |
| 24 | P3 | demo | 托盘图标缓存永不刷新（`IconModified` 换图标不生效） | 修复 |
| 25 | P3 | config | `.mode(Replace)` 会覆盖之前设置的 `watchdog` / `enable_appbar` 等 | 文档写明 `mode()` 先调用 |
| 26 | P3 | menu | `≥0xF000` 走 `WM_SYSCOMMAND` 是启发式；外进程菜单项位图是对方进程的 GDI 句柄，跨进程读不到 | 文档写明 |

## 记录但不修改

- 新窗口首次快照时 `WM_GETICON` 在消息泵线程上最多阻塞约 240ms（`SMTO_ABORTIFHUNG`）。#3 修复后不再影响键盘。
- 看门狗通过 PID 打开父进程：父进程在"启动看门狗"与"看门狗 `OpenProcess`"之间的毫秒级窗口内退出且 PID 被复用时，看门狗会等错进程。概率极低。
- 只有单色掩码（无 `hbmColor`）的图标会被渲染成剪影。现代程序几乎不用。
- 隐藏/恢复任务栏时会切换 Win11 XAML 子窗口可见性；实测恢复正常，未改。

## 修复后验证

环境同 `TEST_REPORT.md`（Windows 11 build 28000，单屏，管理员除非注明）。

**静态**：12 种特性组合 `cargo check` 0 警告；`cargo clippy --all-features --all-targets` 0 警告；`cargo doc` 0 警告；
单元测试 15 → **18** 个全部通过。新增：

- `test_tray_message_semantics_match_explorer`（#4、#5）：未注册图标的 MODIFY/DELETE/SETFOCUS/SETVERSION 失败且不凭空建图标；`NIM_ADD` 的 `uTimeout=4` 不被当作 V4；SETFOCUS 成功无事件；未知消息码失败。
- `test_oversized_icon_is_rejected`（#6）：1024×1024 的 `HICON` 返回 `IconRasterizeError`。
- `test_single_host_and_restart`（#1、#18）：第二个宿主被拒；`shutdown(&self)` 幂等；关闭后可再次启动。

**真机**：

| 修复 | 验证 | 结果 |
| :-- | :-- | :-- |
| #2 外部关闭 | Replace 运行中向宿主 `Shell_TrayWnd` 投递 `WM_CLOSE`、向线程与窗口各投递 `WM_QUIT` | 宿主存活、原生任务栏仍隐藏、之后仍收到 `WindowCreated`；最终正常退出并恢复 |
| #3 钩子线程 | `winkey_test` 全部场景 | 通过（与修复前一致，钩子不再与消息泵共线程） |
| #4 MODIFY 语义 | `tray_e2e_test`：真实 `Shell_NotifyIconW(NIM_MODIFY)` 先于 ADD | 返回 `FALSE`，图标的第一个事件是 `IconAdded`；V1/V4 共 36 项全部通过（管理员与非管理员都通过） |
| #11 Job | 把宿主放进 Job 后 `TerminateJobObject` | 允许脱离：看门狗不在 Job 内、宿主被杀后恢复任务栏。不允许脱离：看门狗随宿主被杀、**不恢复**（已知限制），宿主启动时发出 `WatchdogSharesJob`（仅此情况发出） |
| #7–#10 Guard | `guard_crash_test` 六种情况 | 全部符合预期（`abort` 无看门狗不可恢复，有看门狗恢复）；看门狗被杀 → 重启，不可重启 → `WatchdogLost`，恢复后再次拉起 |
| #12 菜单栏 | `menu_popper menubar`（`SC_KEYMENU` 打开"文件"下拉）在开启拦截时 | 下拉保持打开 4.0 秒（与不开宿主的基线 4.0 秒相同），宿主记录 `flags=0x4` 并跳过；同一轮的右键菜单 `flags=0x14` 仍被拦截 |
| #13 PopupClosed | `menu_test.ps1` | 普通菜单：拦截且**不**发 `PopupClosed`；自绘菜单：降级并发 `PopupClosed` |
| #14 IME | `ime_probe`：经字符映射表的默认 IME 窗口依次设开/关/开，再跨进程读回 | 三次全部一致；iced 演示的输入法指示首次显示"中"（修复前恒为"英"） |
| #15 全屏 | `appbar_test` | `true` / `false` 各一次 |
| #16 托盘前台 | `tray_click_test`（不再替对方设前台） | Clash 15 项、蓝牙 12 项菜单仍被拦截；Argus、火绒仍弹出自绘窗口 |
| #17 激活 | `api_test` | 全部通过 |
| #21 失败去重 | 非管理员运行 `appbar_test` | 模拟 `WM_DISPLAYCHANGE` 后 0 个事件（修复前 1 个重复的 `AppBarRegistrationFailed`） |
| #18、#24 演示 | `iced-shell --replace --intercept-menu` | 菜单面板正常；退出时任务栏恢复、看门狗退出 |

**未重跑**：锁屏自愈、explorer 重启自愈（相关代码只改了恢复的条件判断，已被其他 Replace 测试覆盖）、`display_change_test`、`menu_exec_test`。
