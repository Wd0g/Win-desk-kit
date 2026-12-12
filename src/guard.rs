//! 安全熔断保护器（`ShellGuard`）
//!
//! 核心职责：
//! 1. 注册全局 Panic Hook：当宿主程序任意线程发生 Panic 时，在栈展开第一时刻立刻恢复原生任务栏与工作区。
//! 2. RAII 生命周期保护：当 `ShellGuard` 或 `ShellHost` 被 Drop 时，自动恢复隐藏的 `Shell_TrayWnd`、`Shell_SecondaryTrayWnd`、
//!    注销 `SHAppBarMessage` 屏幕保留区，并恢复原生桌面图标。
//! 3. 提供静态紧急救援入口 `ShellGuard::emergency_restore()`，即使外部进程被强杀也可通过命令行一键恢复桌面。

use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::Win32::System::Diagnostics::Debug::{
    SetUnhandledExceptionFilter, EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER,
};
use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_REMOVE, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, FindWindowExW, GetWindowThreadProcessId, ShowWindowAsync, SW_SHOW,
};

use crate::error::{ShellError, ShellResult};
use crate::win32_utils::{find_top_window, get_window_class, to_wide_null, usize_to_hwnd};

static PANIC_HOOK_ONCE: Once = Once::new();
static TASKBAR_HIDDEN_BY_KIT: AtomicBool = AtomicBool::new(false);
/// 最多同时追踪的 AppBar 数量（每块显示器一个）
const MAX_TRACKED_APPBARS: usize = 16;
#[allow(clippy::declare_interior_mutable_const)]
const ZERO_SLOT: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_APPBARS: [AtomicUsize; MAX_TRACKED_APPBARS] = [ZERO_SLOT; MAX_TRACKED_APPBARS];
static ACTIVE_APPBAR_MSG: AtomicU32 = AtomicU32::new(0);
static HIDDEN_DESKTOP_ICONS_HWND: AtomicUsize = AtomicUsize::new(0);
/// 安装我们的未处理异常过滤器之前已存在的过滤器（函数指针，0 表示无），用于链式调用
static PREV_EXCEPTION_FILTER: AtomicUsize = AtomicUsize::new(0);

/// 本库当前是否隐藏/占用了任何原生外壳资源（任务栏、AppBar、桌面图标）
fn kit_has_state() -> bool {
    TASKBAR_HIDDEN_BY_KIT.load(Ordering::SeqCst)
        || HIDDEN_DESKTOP_ICONS_HWND.load(Ordering::SeqCst) != 0
        || ACTIVE_APPBARS.iter().any(|s| s.load(Ordering::SeqCst) != 0)
}

/// 只在本库确实改动过原生外壳时才恢复。
///
/// panic 钩子、控制台处理器、异常过滤器在进程整个生命周期内都有效（即使宿主早已关闭或运行在 Enhance 模式），
/// 所以它们必须用这个有条件的版本，避免去碰与本库无关的状态。
pub(crate) fn restore_if_needed() {
    if kit_has_state() {
        ShellGuard::emergency_restore();
    }
}

/// 记录原生任务栏已被本库隐藏
#[allow(dead_code)]
pub(crate) fn mark_taskbar_hidden(hidden: bool) {
    TASKBAR_HIDDEN_BY_KIT.store(hidden, Ordering::SeqCst);
}

/// 记录已注册的 AppBar 宿主窗口句柄，以便崩溃时自动注销释放屏幕空间
#[allow(dead_code)]
pub(crate) fn record_active_appbar(hwnd: usize, callback_msg: u32) {
    ACTIVE_APPBAR_MSG.store(callback_msg, Ordering::SeqCst);
    for slot in ACTIVE_APPBARS.iter() {
        if slot.load(Ordering::SeqCst) == hwnd {
            return;
        }
    }
    for slot in ACTIVE_APPBARS.iter() {
        if slot
            .compare_exchange(0, hwnd, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            return;
        }
    }
}

/// 清除已注销的 AppBar 记录
#[allow(dead_code)]
pub(crate) fn clear_active_appbar(hwnd: usize) {
    for slot in ACTIVE_APPBARS.iter() {
        let _ = slot.compare_exchange(hwnd, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

/// 记录被隐藏的桌面图标视图句柄
#[allow(dead_code)]
pub(crate) fn record_hidden_desktop_icons(hwnd: usize) {
    HIDDEN_DESKTOP_ICONS_HWND.store(hwnd, Ordering::SeqCst);
}

/// 看门狗可执行文件名（随本 crate 的 `win-desk-watchdog` bin 目标构建）
pub const WATCHDOG_EXE_NAME: &str = "win-desk-watchdog.exe";

/// 看门狗进程槽位（由 `ShellGuard` 与后台监督线程共享）
#[derive(Debug)]
struct WatchdogSlot {
    child: Option<Child>,
    path: PathBuf,
    /// 看门狗没能脱离宿主所在的 Job：结束整个 Job（终端/IDE 杀进程树）时它会一起被杀
    shares_job: bool,
    /// `ShellGuard` 已被销毁：不再重启看门狗
    closed: bool,
}

/// 看门狗的当前状态（`WatchdogSupervisor::check` 的返回值）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchdogStatus {
    /// 仍在运行
    Alive,
    /// 发现它已死亡并已重新启动
    Respawned,
    /// 它已死亡且重启失败（此时进程被强杀/abort 将**无人兜底**）
    Lost(String),
}

/// 看门狗监督器：可克隆、可跨线程，用来周期性检查看门狗是否还活着，死了就重新拉起。
#[derive(Debug, Clone)]
pub struct WatchdogSupervisor {
    slot: Arc<Mutex<WatchdogSlot>>,
}

impl WatchdogSupervisor {
    /// 检查看门狗；若已死亡则尝试重新启动
    pub fn check(&self) -> WatchdogStatus {
        let Ok(mut slot) = self.slot.lock() else {
            return WatchdogStatus::Lost("看门狗状态锁已损坏".into());
        };
        if slot.closed {
            return WatchdogStatus::Alive;
        }
        let dead = match slot.child.as_mut() {
            Some(c) => !matches!(c.try_wait(), Ok(None)),
            None => true,
        };
        if !dead {
            return WatchdogStatus::Alive;
        }
        match spawn_watchdog_process(&slot.path) {
            Ok((child, shares_job)) => {
                slot.child = Some(child);
                slot.shares_job = shares_job;
                WatchdogStatus::Respawned
            }
            Err(e) => {
                slot.child = None;
                WatchdogStatus::Lost(e.to_string())
            }
        }
    }
}

/// 启动看门狗进程。
///
/// - `DETACHED_PROCESS`：不附加控制台，否则控制台的 Ctrl+C 会连同看门狗一起结束；
/// - `CREATE_NEW_PROCESS_GROUP`：不在宿主的控制台进程组里；
/// - `CREATE_BREAKAWAY_FROM_JOB`：尽量脱离宿主所在的 Job，终端/IDE 结束进程树时看门狗才能活下来去恢复桌面。
///   所在 Job 不允许脱离时这一项会导致创建失败，此时去掉它重试。
///
/// 返回 `(子进程, 是否与宿主共处一个无法脱离的 Job)`。
/// 实测：Job 设置了 `JOB_OBJECT_LIMIT_BREAKAWAY_OK` 时看门狗能脱离并在 `TerminateJobObject` 后恢复桌面；
/// 不允许脱离时看门狗会和宿主一起被杀，没有任何恢复——调用方应据此警告用户。
fn spawn_watchdog_process(path: &Path) -> ShellResult<(Child, bool)> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let spawn = |flags: u32| {
        Command::new(path)
            .arg(std::process::id().to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(flags)
            .spawn()
    };
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    if let Ok(c) = spawn(base | CREATE_BREAKAWAY_FROM_JOB) {
        return Ok((c, false));
    }
    let c = spawn(base).map_err(|e| ShellError::Watchdog(format!("启动看门狗失败: {e}")))?;
    Ok((c, current_process_in_job()))
}

/// 当前进程是否在某个 Job 里
fn current_process_in_job() -> bool {
    use windows::Win32::System::JobObjects::IsProcessInJob;
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut in_job = windows::core::BOOL(0);
    unsafe { IsProcessInJob(GetCurrentProcess(), None, &mut in_job) }.is_ok() && in_job.as_bool()
}

/// 安全熔断保护器（RAII + 全局 Panic Hook + 控制台/异常处理 + 可选看门狗进程）
#[derive(Debug)]
pub struct ShellGuard {
    auto_restore_on_drop: bool,
    watchdog: Option<Arc<Mutex<WatchdogSlot>>>,
}

impl ShellGuard {
    /// 创建并激活安全熔断器（不启动看门狗）
    pub fn new(auto_restore_on_drop: bool) -> Self {
        Self::install_panic_hook();
        Self {
            auto_restore_on_drop,
            watchdog: None,
        }
    }

    /// 创建熔断器并启动独立看门狗进程。
    ///
    /// 看门狗监视当前进程，一旦当前进程消失（含被 `TerminateProcess` 强杀、`abort`、崩溃），
    /// 立即恢复原生任务栏与桌面图标。`watchdog_path` 为 `None` 时在当前 exe 同目录查找
    /// [`WATCHDOG_EXE_NAME`]。找不到或启动失败时返回错误，调用方应据此拒绝进入 Replace 模式。
    /// 看门狗自身死亡时可用 [`ShellGuard::watchdog_supervisor`] 周期性检查并重启。
    pub fn with_watchdog(
        auto_restore_on_drop: bool,
        watchdog_path: Option<&Path>,
    ) -> ShellResult<Self> {
        let mut guard = Self::new(auto_restore_on_drop);
        let path: PathBuf = match watchdog_path {
            Some(p) => p.to_path_buf(),
            None => {
                // 依次查找：exe 同目录；上一级目录（cargo 的 examples/、deps/ 布局）
                let exe_dir = std::env::current_exe()
                    .ok()
                    .and_then(|e| e.parent().map(Path::to_path_buf))
                    .ok_or_else(|| ShellError::Watchdog("无法确定当前 exe 目录".into()))?;
                let same_dir = exe_dir.join(WATCHDOG_EXE_NAME);
                let parent_dir = exe_dir.parent().map(|p| p.join(WATCHDOG_EXE_NAME));
                if same_dir.is_file() {
                    same_dir
                } else {
                    parent_dir.unwrap_or(same_dir)
                }
            }
        };
        if !path.is_file() {
            return Err(ShellError::Watchdog(format!(
                "未找到看门狗可执行文件: {}",
                path.display()
            )));
        }
        let (child, shares_job) = spawn_watchdog_process(&path)?;
        guard.watchdog = Some(Arc::new(Mutex::new(WatchdogSlot {
            child: Some(child),
            path,
            shares_job,
            closed: false,
        })));
        Ok(guard)
    }

    /// 看门狗是否已启动
    pub fn has_watchdog(&self) -> bool {
        self.watchdog.is_some()
    }

    /// 看门狗是否与宿主困在同一个**不允许脱离**的 Job 里。
    ///
    /// 为 `true` 时，结束整个 Job（很多终端/IDE 关闭时就是这么做的）会把看门狗一起杀掉，不会有任何恢复。
    pub fn watchdog_shares_job(&self) -> bool {
        self.watchdog
            .as_ref()
            .and_then(|s| s.lock().ok().map(|s| s.shares_job))
            .unwrap_or(false)
    }

    /// 取得看门狗监督器（未启用看门狗时返回 `None`）
    pub fn watchdog_supervisor(&self) -> Option<WatchdogSupervisor> {
        self.watchdog.as_ref().map(|slot| WatchdogSupervisor {
            slot: Arc::clone(slot),
        })
    }
    /// 挂载全局 Panic 钩子、控制台控制事件处理器与未处理异常过滤器（幂等，全局仅注册一次）
    pub fn install_panic_hook() {
        PANIC_HOOK_ONCE.call_once(|| {
            let prev_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |panic_info| {
                // 在 Panic 发生的第一时间恢复（仅当本库确实隐藏/占用了东西）
                restore_if_needed();
                prev_hook(panic_info);
            }));
            unsafe {
                // Ctrl+C / Ctrl+Break / 关闭控制台 / 注销 / 关机
                let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), true);
                // 访问违规等硬件异常（不吞掉异常，仅先恢复桌面，再交给之前的过滤器，例如崩溃上报器）
                let prev: LPTOP_LEVEL_EXCEPTION_FILTER =
                    SetUnhandledExceptionFilter(Some(unhandled_exception_filter));
                if let Some(p) = prev {
                    PREV_EXCEPTION_FILTER.store(p as usize, Ordering::SeqCst);
                }
            }
        });
    }

    /// 完整恢复：在 [`emergency_restore`](Self::emergency_restore) 基础上，
    /// 额外扫描并显示所有 `SHELLDLL_DefView`（桌面图标层）。
    ///
    /// 不依赖进程内记录的状态，因此可在**另一个进程**（如看门狗、`--restore` 命令）中调用。
    pub fn emergency_restore_all() {
        Self::emergency_restore();
        unsafe {
            let _ = EnumWindows(Some(show_desktop_views_proc), LPARAM(0));
            if let Some(progman) = find_top_window("Progman", None) {
                let cls = to_wide_null("SHELLDLL_DefView");
                if let Ok(v) = FindWindowExW(Some(progman), None, PCWSTR(cls.as_ptr()), PCWSTR::null()) {
                    let _ = ShowWindowAsync(v, SW_SHOW);
                }
            }
        }
    }

    /// 立即强制恢复所有被接管/隐藏的 Windows 原生外壳组件（无锁、可在 Panic 上下文中安全调用）。
    ///
    /// **无条件**执行（不检查本库是否改动过什么），适合手动急救与看门狗。
    /// 对 explorer 窗口一律用 `ShowWindowAsync`，explorer 卡死时也不会把调用方一起卡住。
    ///
    /// 执行动作：
    /// 1. 显示主屏任务栏 `Shell_TrayWnd` 及其内部 Win11 XAML 宿主子窗口
    /// 2. 枚举并显示所有副屏任务栏 `Shell_SecondaryTrayWnd`
    /// 3. 若存在未注销的 `AppBar`，调用 `SHAppBarMessage(ABM_REMOVE)` 归还屏幕工作区
    /// 4. 若原生桌面图标被隐藏，恢复 `SW_SHOW`
    pub fn emergency_restore() {
        // 1. 枚举所有 Shell_TrayWnd / Shell_SecondaryTrayWnd（含 Win11 XAML 承载子窗口）并显示。
        //    不用 FindWindow：Replace 模式下它会先命中我们自己的同名窗口，导致真正的原生任务栏没被恢复。
        unsafe {
            let _ = EnumWindows(Some(restore_trays_proc), LPARAM(0));
        }        TASKBAR_HIDDEN_BY_KIT.store(false, Ordering::SeqCst);

        // 3. 注销残留的 AppBar 屏幕保留工作区
        let callback_msg = ACTIVE_APPBAR_MSG.load(Ordering::SeqCst);
        for slot in ACTIVE_APPBARS.iter() {
            let appbar_raw = slot.swap(0, Ordering::SeqCst);
            if appbar_raw != 0 {
                let mut abd = APPBARDATA {
                    cbSize: size_of::<APPBARDATA>() as u32,
                    hWnd: usize_to_hwnd(appbar_raw),
                    uCallbackMessage: callback_msg,
                    ..Default::default()
                };
                unsafe {
                    SHAppBarMessage(ABM_REMOVE, &mut abd);
                }
            }
        }
        // 4. 恢复被隐藏的原生桌面图标层
        let desktop_icons_raw = HIDDEN_DESKTOP_ICONS_HWND.swap(0, Ordering::SeqCst);
        if desktop_icons_raw != 0 {
            unsafe {
                let _ = ShowWindowAsync(usize_to_hwnd(desktop_icons_raw), SW_SHOW);
            }
        }
    }

    /// 查询当前原生任务栏是否处于被本库隐藏的状态
    pub fn is_native_taskbar_hidden() -> bool {
        TASKBAR_HIDDEN_BY_KIT.load(Ordering::SeqCst)
    }
}

impl Drop for ShellGuard {
    fn drop(&mut self) {
        if self.auto_restore_on_drop {
            restore_if_needed();
        }
        // 已正常恢复，不再需要看门狗（并禁止监督器再把它拉起来）
        if let Some(slot) = self.watchdog.take() {
            if let Ok(mut s) = slot.lock() {
                s.closed = true;
                if let Some(mut child) = s.child.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
            }
        }
    }
}

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> BOOL {
    // 先恢复，再返回 FALSE 交给后续处理器（默认处理器会终止进程）
    restore_if_needed();
    BOOL(0)
}

unsafe extern "system" fn unhandled_exception_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    restore_if_needed();
    let prev = PREV_EXCEPTION_FILTER.load(Ordering::SeqCst);
    if prev != 0 {
        // SAFETY: 该值来自 SetUnhandledExceptionFilter 返回的有效函数指针
        let f: unsafe extern "system" fn(*const EXCEPTION_POINTERS) -> i32 =
            unsafe { std::mem::transmute(prev) };
        return unsafe { f(info) };
    }
    0 // EXCEPTION_CONTINUE_SEARCH：保持原有崩溃行为
}

unsafe extern "system" fn show_desktop_views_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    let cls = to_wide_null("SHELLDLL_DefView");
    unsafe {
        if let Ok(v) = FindWindowExW(Some(hwnd), None, PCWSTR(cls.as_ptr()), PCWSTR::null()) {
            let _ = ShowWindowAsync(v, SW_SHOW);
        }
    }
    BOOL(1)
}

unsafe extern "system" fn restore_trays_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    let class_name = get_window_class(hwnd);
    if class_name == "Shell_TrayWnd" || class_name == "Shell_SecondaryTrayWnd" {
        // Replace 模式下我们自己的宿主窗口也叫 Shell_TrayWnd，不能把它显示出来
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == std::process::id() {
            return BOOL(1);
        }
        unsafe {
            let _ = ShowWindowAsync(hwnd, SW_SHOW);
            let _ = EnumChildWindows(
                Some(hwnd),
                Some(restore_win11_xaml_children_proc),
                LPARAM(0),
            );
        }
    }
    BOOL(1)
}

unsafe extern "system" fn restore_win11_xaml_children_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    let class_name = get_window_class(hwnd);
    if class_name == "Windows.UI.Composition.DesktopWindowContentBridge"
        || class_name == "Windows.UI.Input.InputSite.WindowClass"
        || class_name == "MSTaskSwWClass"
        || class_name == "ReBarWindow32"
    {
        unsafe {
            let _ = ShowWindowAsync(hwnd, SW_SHOW);
        }
    }
    BOOL(1)
}



