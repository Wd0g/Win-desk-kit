//! 无头外壳核心宿主 (`ShellHost`) 与后台 Win32 消息泵线程
//!
//! 将隐藏任务栏、AppBar 注册、`WM_COPYDATA` 托盘拦截、`SetWinEventHook` 窗口与 `#32768` 菜单捕获、
//! `WH_KEYBOARD_LL` Win 键钩子及会话自愈统一托管在专用 Win32 GUI 线程中，
//! 对外仅暴露线程安全的 `ShellHost` 控制器与 `std::sync::mpsc::Receiver<ShellEvent>` 纯数据通道。

#[cfg(any(feature = "taskbar", feature = "menu"))]
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
#[cfg(any(feature = "tray", feature = "taskbar"))]
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{ABN_FULLSCREENAPP, ABN_POSCHANGED};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowThreadProcessId, KillTimer, PostMessageW, PostThreadMessageW, RegisterClassExW,
    RegisterWindowMessageW, SetTimer, SetWindowPos, TranslateMessage, CW_USEDEFAULT, HWND_TOPMOST,
    MSG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_QUIT, WM_TIMER, WM_USER, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

#[cfg(feature = "taskbar")]
use crate::config::AppBarEdge;
#[cfg(feature = "taskbar")]
use crate::config::ScreenRect;
use crate::config::{ShellConfig, ShellMode};
use crate::error::{ShellError, ShellResult};
#[cfg(feature = "menu")]
use crate::events::MenuEvent;
#[cfg(all(feature = "env_guard", feature = "taskbar"))]
use crate::events::SessionState;
use crate::events::{EnvGuardEvent, ShellEvent, WarningCode};
#[cfg(feature = "taskbar")]
use crate::events::{MonitorInfo, TaskbarEvent, WindowSnapshot};
#[cfg(feature = "tray")]
use crate::events::{TrayClickAction, TrayEvent, TrayIconSnapshot, TrayItemKey};
use crate::guard::{ShellGuard, WatchdogStatus, WatchdogSupervisor};
#[cfg(feature = "taskbar")]
use crate::monitor::{
    diff_monitor_ids, enumerate_monitors, foreground_fullscreen_monitor, plan_replace_work_area,
};
#[cfg(feature = "menu")]
use crate::win32_utils::get_window_class;
#[cfg(feature = "taskbar")]
use crate::win32_utils::{get_window_title, is_valid_window};
use crate::win32_utils::{hwnd_to_usize, to_wide_null, usize_to_hwnd};

#[cfg(feature = "taskbar")]
use crate::taskbar::{
    activate_window, capture_window_snapshot, close_window, enumerate_taskbar_windows,
    is_taskbar_eligible_window, maximize_window, minimize_window, set_native_taskbar_hidden,
    AppBarReservation,
};

#[cfg(feature = "tray")]
use crate::tray::{broadcast_taskbar_created, TrayRegistry};

#[cfg(feature = "menu")]
use crate::menu::{execute_menu_command, intercept_popup_menu_window};

#[cfg(feature = "env_guard")]
use crate::env_guard::{
    allow_uipi_messages, parse_wts_session_code, register_session_notification,
    unregister_session_notification, WinKeyHookGuard, WM_WTSSESSION_CHANGE_MSG,
};

/// 内部 AppBar 回调消息 (`WM_USER + 0x101`)
const WM_KIT_APPBAR_CALLBACK: u32 = WM_USER + 0x101;
/// 内部请求重新同步 AppBar（锁被占用时延后处理，避免同线程重入死锁）
#[cfg(feature = "taskbar")]
const WM_KIT_RESYNC: u32 = WM_USER + 0x103;
/// `WM_DISPLAYCHANGE`
#[cfg(feature = "taskbar")]
const WM_DISPLAYCHANGE_MSG: u32 = 0x007E;
/// `WM_DPICHANGED`
#[cfg(feature = "taskbar")]
const WM_DPICHANGED_MSG: u32 = 0x02E0;
/// 内部动态更新 AppBar 参数消息 (`WM_USER + 0x102`)
const WM_KIT_UPDATE_APPBAR: u32 = WM_USER + 0x102;
/// AppBar 专用窗口类名
const APPBAR_CLASS: &str = "WinDeskKit_AppBarWnd";
/// 定时清理失效窗口的计时器 ID
const REAPER_TIMER_ID: usize = 0x4B01;
/// 睡眠唤醒后的延后重同步计时器（显示器、explorer 往往在唤醒后几秒才就绪）
const RESUME_TIMER_ID: usize = 0x4B02;
/// `WM_POWERBROADCAST`
const WM_POWERBROADCAST_MSG: u32 = 0x0218;
/// 即将挂起（睡眠/休眠）
const PBT_APMSUSPEND: usize = 0x0004;
/// 从挂起恢复（用户触发）
const PBT_APMRESUMESUSPEND: usize = 0x0007;
/// 从挂起恢复（系统自动唤醒，一定会收到）
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
/// 唤醒后多久做一次延后重同步
const RESUME_RESYNC_DELAY_MS: u32 = 3000;

/// WinEvent 常量定义
const EVENT_SYSTEM_FOREGROUND_ID: u32 = 0x0003;
const EVENT_SYSTEM_MENUPOPUPSTART_ID: u32 = 0x0006;
const EVENT_SYSTEM_MENUPOPUPEND_ID: u32 = 0x0007;
const EVENT_SYSTEM_MINIMIZESTART_ID: u32 = 0x0016;
const EVENT_SYSTEM_MINIMIZEEND_ID: u32 = 0x0017;
const EVENT_OBJECT_CREATE_ID: u32 = 0x8000;
const EVENT_OBJECT_DESTROY_ID: u32 = 0x8001;
const EVENT_OBJECT_SHOW_ID: u32 = 0x8002;
const EVENT_OBJECT_HIDE_ID: u32 = 0x8003;
const EVENT_OBJECT_NAMECHANGE_ID: u32 = 0x800C;

const OBJID_WINDOW_ID: i32 = 0;

/// 全局后台消息泵上下文（供 Win32 WndProc 与 WinEventHook 回调访问）
struct PumpSharedContext {
    config: ShellConfig,
    event_tx: Sender<ShellEvent>,
    #[cfg(feature = "tray")]
    tray_registry: TrayRegistry,
    #[cfg(feature = "taskbar")]
    appbar: Mutex<AppBarState>,
    host_hwnd: usize,
    #[cfg(feature = "taskbar")]
    hinstance: usize,
    /// 全屏状态：(最近一次上报值, ABN_FULLSCREENAPP 给出的显示器, 几何检测给出的显示器)
    #[cfg(feature = "taskbar")]
    fullscreen: Mutex<FullscreenState>,
    /// Replace 模式下，向我们注册的第三方 AppBar（宿主窗口占用了 `Shell_TrayWnd`，它们的 `SHAppBarMessage` 都发给我们）
    #[cfg(feature = "taskbar")]
    appbar_clients: Mutex<Vec<crate::appbar_host::Client>>,
    /// 已收到唤醒通知、延后重同步计时器尚未到点
    resume_pending: AtomicBool,
    /// 与 `ShellHost::running` 共享：为 false 表示 `shutdown()` 已发起，只有此时才处理关闭/退出消息
    running: Arc<AtomicBool>,
    /// 看门狗监督器（未启用看门狗时为 None）
    watchdog: Option<WatchdogSupervisor>,
    /// 上一次上报的看门狗状态，避免重复刷警告
    watchdog_lost_reported: std::sync::atomic::AtomicBool,
    #[cfg(feature = "taskbar")]
    tracked_windows: Mutex<HashMap<usize, String>>,
    taskbar_created_msg: u32,
    /// 已由 ShellHook 报告正在闪烁的窗口
    #[cfg(feature = "taskbar")]
    flashing: Mutex<HashMap<usize, FlashState>>,
    /// 注册的 `SHELLHOOK` 窗口消息 ID（0 = 注册失败）
    #[cfg(feature = "taskbar")]
    shellhook_msg: u32,
    #[cfg(feature = "menu")]
    menu_state: Mutex<MenuState>,
}

/// 全屏检测的两个来源分别记录，取并集上报，避免互相覆盖
#[cfg(feature = "taskbar")]
#[derive(Default)]
struct FullscreenState {
    reported: Option<usize>,
    from_abn: Option<usize>,
    from_geometry: Option<usize>,
}

/// 每块显示器一个 AppBar（Windows 规定一个 HWND 只能注册一个 AppBar）
#[cfg(feature = "taskbar")]
struct AppBarEntry {
    hwnd: usize,
    reservation: AppBarReservation,
}

#[cfg(feature = "taskbar")]
struct AppBarState {
    edge: AppBarEdge,
    thickness_dip: u32,
    /// monitor id -> AppBar
    bars: HashMap<usize, AppBarEntry>,
    /// 最近一次上报的显示器列表，用于判断是否需要发 `MonitorsChanged`
    monitors: Vec<MonitorInfo>,
    /// Replace 模式下各显示器最近一次上报的“被隐藏的原生任务栏腾出的条带”，用于去重
    vacated: HashMap<usize, ScreenRect>,
    /// 当前显示器配置下注册失败过的显示器：不再反复建窗口重试、重复上报（显示器配置变化时清空）
    failed: std::collections::HashSet<usize>,
    /// Replace 模式下由本库用 `SPI_SETWORKAREA` 改过工作区的显示器（monitor id -> 我们改了哪几条边）
    work_area: HashMap<usize, crate::guard::WorkAreaRecord>,
    /// 设置这些记录时，原生任务栏是否还"贴边"（有一条贴着屏幕边缘的任务栏窗口）。
    ///
    /// 用户切换"自动隐藏任务栏"时 explorer 会重写工作区，而它写入的值可能恰好等于我们设置的值，
    /// 光比较矩形分不清是谁改的，所以这个状态一变，旧记录就必须作废。
    /// 不能用注册表（实测 `ABM_SETSTATE` 切换后 `StuckRects3` 并不更新）或 `ABM_GETSTATE`
    /// （Replace 下它会发给我们自己的窗口），只有窗口矩形是可观测的：自动隐藏时任务栏滑出屏幕，不再贴边。
    work_area_native_docked: Option<bool>,
}

/// 菜单拦截的会话状态
#[cfg(feature = "menu")]
#[derive(Default)]
struct MenuState {
    /// 已向 UI 层上报过的菜单窗口（用于在窗口销毁后仍能发出 `PopupClosed`）
    known: std::collections::HashSet<usize>,
    /// 因自绘项而降级放行的线程 -> 触发降级的菜单窗口。
    /// 降级期间同一线程弹出的子菜单不再拦截，否则会把整条原生菜单链取消掉。
    native_threads: HashMap<u32, usize>,
}

static GLOBAL_PUMP_CTX: OnceLock<Mutex<Option<Arc<PumpSharedContext>>>> = OnceLock::new();

/// 进程内是否已有活动的 `ShellHost`。
///
/// 窗口过程与 WinEvent 回调通过全局上下文找到宿主状态，两个宿主同时运行会互相覆盖，
/// 导致其中一个永远无法退出消息循环，所以只允许一个。
static HOST_ACTIVE: AtomicBool = AtomicBool::new(false);

fn set_global_pump_ctx(ctx: Option<Arc<PumpSharedContext>>) {
    let lock = GLOBAL_PUMP_CTX.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = ctx;
    }
}

fn get_global_pump_ctx() -> Option<Arc<PumpSharedContext>> {
    let lock = GLOBAL_PUMP_CTX.get()?;
    lock.lock().ok()?.clone()
}

/// 无头桌面外壳核心宿主控制器。
///
/// 进程内同一时刻只能有一个（第二次 `start` 会返回 `InvalidConfig`）；`shutdown()` 之后可以再启动新的。
/// 所有方法都只需 `&self`，可以放进 `Arc` 在多个线程间共享。
pub struct ShellHost {
    config: ShellConfig,
    host_hwnd: Arc<AtomicUsize>,
    pump_thread_id: Arc<AtomicU32>,
    running: Arc<AtomicBool>,
    #[cfg(feature = "tray")]
    tray_registry: TrayRegistry,
    pump_join: Mutex<Option<JoinHandle<()>>>,
    /// `shutdown()` 是否已完成（保证只执行一次，并在最后释放单例标志）
    shut_down: AtomicBool,
    _guard: ShellGuard,
}

impl ShellHost {
    /// 与 [`start`](Self::start) 相同，但返回异步事件流 [`EventStream`](crate::stream::EventStream)，可以直接在 `async` 代码里 `next().await`，
    /// 不会阻塞执行器线程，也不依赖任何特定运行时。
    pub fn start_async(config: ShellConfig) -> ShellResult<(Self, crate::stream::EventStream)> {
        let (host, rx) = Self::start(config)?;
        Ok((host, crate::stream::EventStream::new(rx)))
    }

    /// 启动无头桌面外壳引擎，返回 `(ShellHost, Receiver<ShellEvent>)`
    pub fn start(config: ShellConfig) -> ShellResult<(Self, Receiver<ShellEvent>)> {
        if HOST_ACTIVE
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err(ShellError::InvalidConfig(
                "进程内已有一个运行中的 ShellHost；请先 shutdown() 再启动新的".into(),
            ));
        }
        match Self::start_inner(config) {
            Ok(v) => Ok(v),
            Err(e) => {
                HOST_ACTIVE.store(false, Ordering::SeqCst);
                Err(e)
            }
        }
    }

    fn start_inner(config: ShellConfig) -> ShellResult<(Self, Receiver<ShellEvent>)> {
        // 先于任何隐藏动作启动看门狗；失败则直接拒绝启动，避免“无保护地隐藏任务栏”
        let guard = if config.watchdog {
            ShellGuard::with_watchdog(config.auto_restore_on_drop, config.watchdog_path.as_deref())?
        } else {
            ShellGuard::new(config.auto_restore_on_drop)
        };
        let (event_tx, event_rx) = mpsc::channel::<ShellEvent>();
        let (init_tx, init_rx) = mpsc::sync_channel::<ShellResult<(usize, u32)>>(1);

        let host_hwnd_atomic = Arc::new(AtomicUsize::new(0));
        let pump_tid_atomic = Arc::new(AtomicU32::new(0));
        let running = Arc::new(AtomicBool::new(true));

        #[cfg(feature = "tray")]
        let tray_registry = TrayRegistry::new();
        #[cfg(feature = "tray")]
        let tray_registry_clone = tray_registry.clone();

        let watchdog_for_pump = guard.watchdog_supervisor();
        let watchdog_shares_job = guard.watchdog_shares_job();
        let cfg_clone = config.clone();
        let hwnd_clone = Arc::clone(&host_hwnd_atomic);
        let tid_clone = Arc::clone(&pump_tid_atomic);
        let running_clone = Arc::clone(&running);

        let join_handle = thread::Builder::new()
            .name("win-desk-kit-pump".into())
            .spawn(move || {
                run_message_pump_thread(
                    cfg_clone,
                    event_tx,
                    init_tx,
                    hwnd_clone,
                    tid_clone,
                    running_clone,
                    watchdog_for_pump,
                    watchdog_shares_job,
                    #[cfg(feature = "tray")]
                    tray_registry_clone,
                );
            })
            .map_err(|e| ShellError::MessagePumpError(format!("启动消息泵线程失败: {}", e)))?;

        match init_rx.recv() {
            Ok(Ok((hwnd_raw, tid))) => {
                host_hwnd_atomic.store(hwnd_raw, Ordering::SeqCst);
                pump_tid_atomic.store(tid, Ordering::SeqCst);
            }
            Ok(Err(err)) => {
                running.store(false, Ordering::SeqCst);
                let _ = join_handle.join();
                return Err(err);
            }
            Err(e) => {
                running.store(false, Ordering::SeqCst);
                let _ = join_handle.join();
                return Err(ShellError::MessagePumpError(format!(
                    "消息泵初始化通道异常断开: {}",
                    e
                )));
            }
        }

        Ok((
            Self {
                config,
                host_hwnd: host_hwnd_atomic,
                pump_thread_id: pump_tid_atomic,
                running,
                #[cfg(feature = "tray")]
                tray_registry,
                pump_join: Mutex::new(Some(join_handle)),
                shut_down: AtomicBool::new(false),
                _guard: guard,
            },
            event_rx,
        ))
    }

    /// 获取当前运行配置
    pub fn config(&self) -> &ShellConfig {
        &self.config
    }

    /// 获取底层隐藏消息宿主窗口句柄 (`HWND`)
    pub fn host_hwnd(&self) -> usize {
        self.host_hwnd.load(Ordering::SeqCst)
    }

    /// 判断后台消息泵是否正在运行（`shutdown()` 后或消息泵异常退出后为 `false`）
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// 获取当前桌面所有应在任务栏展示的顶层应用窗口快照
    #[cfg(feature = "taskbar")]
    pub fn list_windows(&self) -> ShellResult<Vec<WindowSnapshot>> {
        enumerate_taskbar_windows(true)
    }

    /// 激活指定窗口并将其置于前台
    #[cfg(feature = "taskbar")]
    pub fn activate_window(&self, hwnd: usize) -> ShellResult<()> {
        activate_window(hwnd)
    }

    /// 最小化指定窗口
    #[cfg(feature = "taskbar")]
    pub fn minimize_window(&self, hwnd: usize) -> ShellResult<()> {
        minimize_window(hwnd)
    }

    /// 最大化指定窗口
    #[cfg(feature = "taskbar")]
    pub fn maximize_window(&self, hwnd: usize) -> ShellResult<()> {
        maximize_window(hwnd)
    }

    /// 请求关闭指定窗口 (`WM_CLOSE`)
    #[cfg(feature = "taskbar")]
    pub fn close_window(&self, hwnd: usize) -> ShellResult<()> {
        close_window(hwnd)
    }

    /// 动态调整 AppBar 屏幕保留工作区边缘与厚度（DIP）
    #[cfg(feature = "taskbar")]
    pub fn update_appbar(&self, edge: AppBarEdge, thickness_dip: u32) -> ShellResult<()> {
        let hwnd = usize_to_hwnd(self.host_hwnd());
        if !is_valid_window(hwnd) {
            return Err(ShellError::InvalidHandle {
                kind: "Host HWND",
                raw: self.host_hwnd(),
            });
        }
        unsafe {
            PostMessageW(
                Some(hwnd),
                WM_KIT_UPDATE_APPBAR,
                WPARAM(edge.to_win32_edge() as usize),
                LPARAM(thickness_dip as isize),
            )
            .map_err(|e| ShellError::from_win32("PostMessageW(WM_KIT_UPDATE_APPBAR)", e))?;
        }
        Ok(())
    }

    /// 获取当前已注册的第三方系统托盘图标列表
    #[cfg(feature = "tray")]
    pub fn list_tray_icons(&self) -> Vec<TrayIconSnapshot> {
        self.tray_registry.list_icons()
    }

    /// 告知库某个托盘图标当前在屏幕上的矩形（物理像素）。
    /// 许多应用（如基于 `tray-icon` 的 Tauri 程序）收到点击前会先通过 `Shell_NotifyIconGetRect` 询问它。
    #[cfg(feature = "tray")]
    pub fn set_tray_icon_rect(&self, key: &TrayItemKey, rect: crate::config::ScreenRect) {
        self.tray_registry.set_icon_rect(key, rect);
    }

    /// 向指定托盘图标转发鼠标点击或悬停动作（内置 `AllowSetForegroundWindow` 焦点传递）
    #[cfg(feature = "tray")]
    pub fn click_tray_icon(
        &self,
        key: &TrayItemKey,
        action: TrayClickAction,
        screen_x: i32,
        screen_y: i32,
    ) -> ShellResult<()> {
        self.tray_registry
            .forward_click(key, action, screen_x, screen_y)
    }

    /// 手动触发全局 `TaskbarCreated` 广播，要求后台程序重新注册托盘图标
    #[cfg(feature = "tray")]
    pub fn broadcast_taskbar_created(&self) -> ShellResult<u32> {
        broadcast_taskbar_created()
    }

    /// 执行被拦截的 `#32768` 菜单项命令 ID
    #[cfg(feature = "menu")]
    pub fn execute_menu_command(&self, owner_hwnd: usize, command_id: u32) -> ShellResult<()> {
        execute_menu_command(owner_hwnd, command_id)
    }

    /// 优雅停止后台消息泵并恢复本库改动过的原生桌面组件。可重复调用，只有第一次生效。
    pub fn shutdown(&self) {
        if self.shut_down.swap(true, Ordering::SeqCst) {
            return;
        }
        // 先置 false：消息泵只在 running == false 时才处理 WM_CLOSE / WM_QUIT
        self.running.store(false, Ordering::SeqCst);
        let hwnd_raw = self.host_hwnd.swap(0, Ordering::SeqCst);
        let tid = self.pump_thread_id.swap(0, Ordering::SeqCst);

        unsafe {
            if hwnd_raw != 0 {
                let _ = PostMessageW(
                    Some(usize_to_hwnd(hwnd_raw)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            if tid != 0 {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }

        let handle = self.pump_join.lock().ok().and_then(|mut g| g.take());
        if let Some(handle) = handle {
            let _ = handle.join();
        }

        // 消息泵已退出（宿主窗口已销毁），此时恢复原生任务栏才会命中真正的 explorer 窗口
        if self.config.auto_restore_on_drop {
            crate::guard::restore_if_needed();
        }
        HOST_ACTIVE.store(false, Ordering::SeqCst);
    }
}

impl Drop for ShellHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_message_pump_thread(
    config: ShellConfig,
    event_tx: Sender<ShellEvent>,
    init_tx: mpsc::SyncSender<ShellResult<(usize, u32)>>,
    host_hwnd_atomic: Arc<AtomicUsize>,
    pump_tid_atomic: Arc<AtomicU32>,
    running: Arc<AtomicBool>,
    watchdog: Option<WatchdogSupervisor>,
    watchdog_shares_job: bool,
    #[cfg(feature = "tray")] tray_registry: TrayRegistry,
) {
    unsafe {
        // 本线程按 Per-Monitor V2 工作：枚举显示器/AppBar 才能拿到真实物理像素坐标
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinstance = match GetModuleHandleW(None) {
            Ok(h) => h,
            Err(e) => {
                let _ = init_tx.send(Err(ShellError::from_win32("GetModuleHandleW", e)));
                return;
            }
        };

        // 1. 若处于完全替换模式，先隐藏原生任务栏，再创建类名为 "Shell_TrayWnd" 的抢占窗口接收 WM_COPYDATA；
        //    若处于增强模式，则使用独立类名 "WinDeskKit_HostWnd" 避免干扰原生任务栏。
        #[cfg(feature = "taskbar")]
        if config.mode == ShellMode::Replace {
            if let Err(e) = set_native_taskbar_hidden(true) {
                let _ = init_tx.send(Err(e));
                return;
            }
            let _ = event_tx.send(ShellEvent::Taskbar(
                TaskbarEvent::NativeTaskbarVisibilityChanged { hidden: true },
            ));
        }

        let class_name_str = if config.mode == ShellMode::Replace {
            "Shell_TrayWnd"
        } else {
            "WinDeskKit_HostWnd"
        };
        let class_name_w = to_wide_null(class_name_str);

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: PCWSTR(class_name_w.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        // AppBar 专用窗口类（与宿主共用窗口过程）
        let appbar_class_w = to_wide_null(APPBAR_CLASS);
        let _ = RegisterClassExW(&WNDCLASSEXW {
            lpszClassName: PCWSTR(appbar_class_w.as_ptr()),
            ..wc
        });

        let hwnd_res = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
            PCWSTR(class_name_w.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        );

        let hwnd = match hwnd_res {
            Ok(h) if !h.0.is_null() => h,
            Ok(_) => {
                let _ = init_tx.send(Err(ShellError::last_os_error("CreateWindowExW 返回空句柄")));
                return;
            }
            Err(e) => {
                let _ = init_tx.send(Err(ShellError::from_win32("CreateWindowExW", e)));
                return;
            }
        };

        // 将我们的抢占窗口置于 Z 序最顶层，确保 FindWindowW("Shell_TrayWnd", NULL) 命中本窗口
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );

        let mut tid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut tid));
        let current_tid = windows::Win32::System::Threading::GetCurrentThreadId();
        let pump_tid = if current_tid != 0 { current_tid } else { tid };

        let tb_created_w = to_wide_null("TaskbarCreated");
        let taskbar_created_msg = RegisterWindowMessageW(PCWSTR(tb_created_w.as_ptr()));

        // ShellHook：接收任务栏按钮闪烁（FlashWindowEx）等只有"外壳"才能收到的通知。
        // 注册失败不致命，只是收不到 WindowFlashing。
        #[cfg(feature = "taskbar")]
        let shellhook_msg = {
            let w = to_wide_null("SHELLHOOK");
            let msg = RegisterWindowMessageW(PCWSTR(w.as_ptr()));
            let reg = msg != 0
                && windows::Win32::UI::WindowsAndMessaging::RegisterShellHookWindow(hwnd).as_bool();
            if std::env::var_os("WDK_DEBUG_HOOK").is_some() {
                eprintln!(
                    "[shellhook] SHELLHOOK msg id={msg:#x} registered={reg} hwnd={:#x}",
                    hwnd_to_usize(hwnd)
                );
            }
            if msg != 0 && !reg {
                let _ = event_tx.send(ShellEvent::Warning {
                    code: WarningCode::HookInstallFailed,
                    message: "RegisterShellHookWindow 失败：收不到窗口闪烁通知".into(),
                });
                0
            } else {
                msg
            }
        };

        // 放行跨权限 UIPI 消息（允许管理员权限软件向本窗口发送 WM_COPYDATA）
        #[cfg(feature = "env_guard")]
        {
            let _ = allow_uipi_messages(hwnd, &[taskbar_created_msg]);
            let _ = register_session_notification(hwnd);
        }

        // 初始化已有任务栏窗口集合
        #[cfg(feature = "taskbar")]
        let initial_tracked: HashMap<usize, String> = enumerate_taskbar_windows(false)
            .unwrap_or_default()
            .into_iter()
            .map(|w| (w.hwnd, w.title))
            .collect();

        let _ = SetTimer(Some(hwnd), REAPER_TIMER_ID, 1000, None);

        let shared_ctx = Arc::new(PumpSharedContext {
            config: config.clone(),
            event_tx: event_tx.clone(),
            #[cfg(feature = "tray")]
            tray_registry,
            #[cfg(feature = "taskbar")]
            appbar: Mutex::new(AppBarState {
                edge: config.appbar_edge,
                thickness_dip: config.appbar_thickness_dip,
                bars: HashMap::new(),
                monitors: Vec::new(),
                vacated: HashMap::new(),
                failed: std::collections::HashSet::new(),
                work_area: HashMap::new(),
                work_area_native_docked: None,
            }),
            host_hwnd: hwnd_to_usize(hwnd),
            #[cfg(feature = "taskbar")]
            hinstance: hinstance.0 as usize,
            #[cfg(feature = "taskbar")]
            fullscreen: Mutex::new(FullscreenState::default()),
            running: Arc::clone(&running),
            #[cfg(feature = "taskbar")]
            appbar_clients: Mutex::new(Vec::new()),
            resume_pending: AtomicBool::new(false),
            watchdog,
            watchdog_lost_reported: AtomicBool::new(false),
            #[cfg(feature = "taskbar")]
            tracked_windows: Mutex::new(initial_tracked),
            taskbar_created_msg,
            #[cfg(feature = "taskbar")]
            flashing: Mutex::new(HashMap::new()),
            #[cfg(feature = "taskbar")]
            shellhook_msg,
            #[cfg(feature = "menu")]
            menu_state: Mutex::new(MenuState::default()),
        });

        set_global_pump_ctx(Some(Arc::clone(&shared_ctx)));

        // 首次同步显示器与 AppBar（启用时）
        #[cfg(feature = "taskbar")]
        sync_appbars(&shared_ctx);

        // 安装 WinEventHook 监听窗口生命周期、焦点与 #32768 弹出菜单
        let hook_flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hook_system = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND_ID,
            EVENT_SYSTEM_MINIMIZEEND_ID,
            None,
            Some(win_event_hook_proc),
            0,
            0,
            hook_flags,
        );
        let hook_object = SetWinEventHook(
            EVENT_OBJECT_CREATE_ID,
            EVENT_OBJECT_NAMECHANGE_ID,
            None,
            Some(win_event_hook_proc),
            0,
            0,
            hook_flags,
        );

        // 安装可选的低级键盘 Win 键拦截钩子
        #[cfg(feature = "env_guard")]
        let _win_key_guard = if config.intercept_win_key {
            match WinKeyHookGuard::install(event_tx.clone()) {
                Ok(g) => Some(g),
                Err(e) => {
                    let _ = event_tx.send(ShellEvent::Warning {
                        code: WarningCode::HookInstallFailed,
                        message: format!("Win 键拦截不可用：{e}"),
                    });
                    None
                }
            }
        } else {
            None
        };

        // 系统状态变化推送（可选）：随消息泵线程结束而 Drop
        #[cfg(feature = "sys-status")]
        let _sys_watcher = if config.sys_status_poll_ms > 0 {
            match crate::sys_status::SysStatusWatcher::start(
                event_tx.clone(),
                std::time::Duration::from_millis(config.sys_status_poll_ms as u64),
            ) {
                Ok(w) => Some(w),
                Err(e) => {
                    let _ = event_tx.send(ShellEvent::Warning {
                        code: WarningCode::HookInstallFailed,
                        message: format!("系统状态推送不可用：{e}"),
                    });
                    None
                }
            }
        } else {
            None
        };

        host_hwnd_atomic.store(hwnd_to_usize(hwnd), Ordering::SeqCst);
        pump_tid_atomic.store(pump_tid, Ordering::SeqCst);

        // 通知主线程初始化完成
        let _ = init_tx.send(Ok((hwnd_to_usize(hwnd), pump_tid)));

        if watchdog_shares_job {
            let _ = event_tx.send(ShellEvent::Warning {
                code: WarningCode::WatchdogSharesJob,
                message: "看门狗无法脱离宿主所在的 Job：若宿主被所在终端/IDE 连同进程树一起结束，原生任务栏将不会被恢复（可运行 win-desk-watchdog.exe --restore 手动恢复）".into(),
            });
        }

        // 权限不足只警告、不阻止运行：这些模式依赖的系统调用在非管理员下会被拒绝
        if (config.mode == ShellMode::Replace || config.enable_appbar)
            && !crate::win32_utils::is_process_elevated()
        {
            let _ = event_tx.send(ShellEvent::Warning {
                code: WarningCode::NotElevated,
                message: "进程未以管理员权限运行：AppBar 屏幕保留区注册、桌面层改造等能力在该系统上会被拒绝（ERROR_ACCESS_DENIED）。请以管理员身份运行，或忽略此警告并自行处理工作区。".into(),
            });
        }

        // 若配置要求广播 TaskbarCreated，则唤醒所有已运行托盘软件重新注册图标
        #[cfg(feature = "tray")]
        if config.broadcast_taskbar_created {
            if let Ok(msg_id) = broadcast_taskbar_created() {
                let _ = event_tx.send(ShellEvent::Tray(TrayEvent::TaskbarCreatedBroadcasted {
                    message_id: msg_id,
                }));
            }
        }

        // 标准 Win32 消息循环。
        // 任何进程都能向我们的窗口投递 WM_QUIT（Replace 模式下它叫 Shell_TrayWnd，很好找），
        // 所以只有 shutdown() 发起（running == false）时才真正退出。
        let mut msg = MSG::default();
        let mut pump_failed = false;
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 == -1 {
                pump_failed = true;
                break;
            }
            if ret.0 == 0 || !running.load(Ordering::SeqCst) {
                if !running.load(Ordering::SeqCst) {
                    break;
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if pump_failed {
            // 消息泵自身出错：不能让任务栏一直被隐藏而无人接管
            running.store(false, Ordering::SeqCst);
            crate::guard::restore_if_needed();
        }

        // 清理钩子与窗口资源
        if !hook_system.0.is_null() {
            let _ = UnhookWinEvent(hook_system);
        }
        if !hook_object.0.is_null() {
            let _ = UnhookWinEvent(hook_object);
        }

        #[cfg(feature = "taskbar")]
        release_work_areas(&shared_ctx);

        #[cfg(feature = "taskbar")]
        if shellhook_msg != 0 {
            let _ = windows::Win32::UI::WindowsAndMessaging::DeregisterShellHookWindow(hwnd);
        }

        #[cfg(feature = "env_guard")]
        unregister_session_notification(hwnd);

        #[cfg(feature = "taskbar")]
        if let Ok(mut st) = shared_ctx.appbar.lock() {
            for (_, mut entry) in st.bars.drain() {
                entry.reservation.unregister();
                let _ = DestroyWindow(usize_to_hwnd(entry.hwnd));
            }
        }

        set_global_pump_ctx(None);
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(ctx) = get_global_pump_ctx() {
        match msg {
            WM_COPYDATA => {
                // AppBar 协议（dwData == 0）：Replace 下所有程序的 SHAppBarMessage 都发给我们，必须像 explorer 一样处理
                #[cfg(feature = "taskbar")]
                if ctx.config.mode == ShellMode::Replace {
                    let cds_ptr = lparam.0 as *const COPYDATASTRUCT;
                    if !cds_ptr.is_null() && unsafe { (*cds_ptr).dwData } == 0 {
                        return handle_appbar_message(&ctx, cds_ptr);
                    }
                }
                #[cfg(feature = "tray")]
                {
                    let cds_ptr = lparam.0 as *const COPYDATASTRUCT;
                    if std::env::var_os("WDK_DEBUG_COPYDATA").is_some() && !cds_ptr.is_null() {
                        let cds = unsafe { &*cds_ptr };
                        if cds.dwData != crate::tray::SH_TRAY_COPYDATA_ID {
                            let n = (cds.cbData as usize).min(160);
                            let bytes: Vec<String> = if cds.lpData.is_null() {
                                Vec::new()
                            } else {
                                unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, n) }
                                    .iter()
                                    .map(|b| format!("{b:02x}"))
                                    .collect()
                            };
                            eprintln!(
                                "[copydata] dwData={} cbData={} from_wparam={:#x} bytes={}",
                                cds.dwData,
                                cds.cbData,
                                wparam.0,
                                bytes.join(" ")
                            );
                        }
                    }
                    // Shell_NotifyIconGetRect 请求（dwData == 3）
                    if !cds_ptr.is_null() && unsafe { (*cds_ptr).dwData } == 3 {
                        if let Some(r) = ctx.tray_registry.handle_get_rect_request(cds_ptr) {
                            return LRESULT(r);
                        }
                        return LRESULT(0);
                    }
                    // Shell_NotifyIcon 的返回值就是这里的 LRESULT：成功处理返回 TRUE，失败（如对未知图标 MODIFY）返回 FALSE
                    if let Some(tray_events) =
                        unsafe { ctx.tray_registry.handle_wm_copydata(cds_ptr) }
                    {
                        for ev in tray_events {
                            let _ = ctx.event_tx.send(ShellEvent::Tray(ev));
                        }
                        return LRESULT(1);
                    }
                    if !cds_ptr.is_null()
                        && unsafe { (*cds_ptr).dwData } == crate::tray::SH_TRAY_COPYDATA_ID
                    {
                        return LRESULT(0);
                    }
                }
            }
            WM_KIT_APPBAR_CALLBACK => {
                let notify_code = wparam.0 as u32;
                match notify_code {
                    ABN_POSCHANGED => {
                        // 其他 AppBar/任务栏变化，重新计算所有显示器上的保留区
                        #[cfg(feature = "taskbar")]
                        sync_appbars(&ctx);
                    }
                    ABN_FULLSCREENAPP => {
                        let is_fullscreen = lparam.0 != 0;
                        #[cfg(feature = "taskbar")]
                        {
                            let monitor_id = ctx
                                .appbar
                                .try_lock()
                                .ok()
                                .and_then(|st| {
                                    st.bars
                                        .iter()
                                        .find(|(_, e)| e.hwnd == hwnd_to_usize(hwnd))
                                        .map(|(id, _)| *id)
                                })
                                .unwrap_or(0);
                            if let Ok(mut fs) = ctx.fullscreen.lock() {
                                fs.from_abn = is_fullscreen.then_some(monitor_id);
                            }
                            publish_fullscreen(&ctx);
                        }
                        #[cfg(not(feature = "taskbar"))]
                        let _ = is_fullscreen;
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_KIT_UPDATE_APPBAR => {
                #[cfg(feature = "taskbar")]
                {
                    let edge = match wparam.0 as u32 {
                        0 => AppBarEdge::Left,
                        1 => AppBarEdge::Top,
                        2 => AppBarEdge::Right,
                        _ => AppBarEdge::Bottom,
                    };
                    if let Ok(mut st) = ctx.appbar.lock() {
                        st.edge = edge;
                        st.thickness_dip = (lparam.0 as u32).max(16);
                    }
                    sync_appbars(&ctx);
                }
                return LRESULT(0);
            }
            #[cfg(feature = "taskbar")]
            WM_KIT_RESYNC | WM_DISPLAYCHANGE_MSG | WM_DPICHANGED_MSG => {
                // 显示器热插拔 / 分辨率 / DPI 变化 / 延后重同步。
                // WM_DPICHANGED 的 lParam 是建议矩形；AppBar 窗口位置由 sync 重新设置，不采用建议值。
                sync_appbars(&ctx);
                return LRESULT(0);
            }
            WM_POWERBROADCAST_MSG => {
                match wparam.0 {
                    PBT_APMSUSPEND => {
                        let _ = ctx
                            .event_tx
                            .send(ShellEvent::EnvGuard(EnvGuardEvent::SystemSuspending));
                    }
                    // 自动唤醒时系统会先后发 RESUMEAUTOMATIC 与（有用户输入时）RESUMESUSPEND，两者都当作唤醒，
                    // 但同一次唤醒只处理一次：延后计时器未到点前重复到达的直接并入
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                        let first = !ctx.resume_pending.swap(true, Ordering::SeqCst);
                        if first {
                            let _ = ctx
                                .event_tx
                                .send(ShellEvent::EnvGuard(EnvGuardEvent::SystemResumed));
                            // 立即做一次，再在几秒后做第二次（显示器/explorer 唤醒后往往还没就绪）
                            resync_after_resume(&ctx, hwnd);
                            unsafe {
                                let _ = SetTimer(
                                    Some(hwnd),
                                    RESUME_TIMER_ID,
                                    RESUME_RESYNC_DELAY_MS,
                                    None,
                                );
                            }
                        }
                    }
                    _ => {}
                }
                // 对 WM_POWERBROADCAST 返回 TRUE 表示同意（对挂起查询无意义，但这是约定的返回值）
                return LRESULT(1);
            }
            WM_TIMER if wparam.0 == RESUME_TIMER_ID => {
                unsafe {
                    let _ = KillTimer(Some(hwnd), RESUME_TIMER_ID);
                }
                ctx.resume_pending.store(false, Ordering::SeqCst);
                resync_after_resume(&ctx, hwnd);
                return LRESULT(0);
            }
            #[cfg(feature = "env_guard")]
            WM_WTSSESSION_CHANGE_MSG => {
                if let Some(state) = parse_wts_session_code(wparam.0) {
                    let _ = ctx.event_tx.send(ShellEvent::EnvGuard(
                        EnvGuardEvent::SessionStateChanged(state),
                    ));
                    // 解锁后若处于完全替换模式，自动重申隐藏原生任务栏，实现锁屏自愈
                    #[cfg(feature = "taskbar")]
                    if state == SessionState::Unlocked && ctx.config.mode == ShellMode::Replace {
                        let _ = set_native_taskbar_hidden(true);
                    }
                }
                return LRESULT(0);
            }
            WM_TIMER if wparam.0 == REAPER_TIMER_ID => {
                #[cfg(feature = "taskbar")]
                expire_flashing(&ctx);
                // 看门狗监督：它死了就拉起来，拉不起来就警告（此后被强杀将无人兜底）
                if let Some(w) = &ctx.watchdog {
                    match w.check() {
                        WatchdogStatus::Alive => {
                            ctx.watchdog_lost_reported.store(false, Ordering::SeqCst);
                        }
                        WatchdogStatus::Respawned => {
                            let _ = ctx.event_tx.send(ShellEvent::Warning {
                                code: WarningCode::WatchdogRestarted,
                                message: "看门狗进程意外退出，已重新启动".into(),
                            });
                        }
                        WatchdogStatus::Lost(reason) => {
                            if !ctx.watchdog_lost_reported.swap(true, Ordering::SeqCst) {
                                let _ = ctx.event_tx.send(ShellEvent::Warning {
                                    code: WarningCode::WatchdogLost,
                                    message: format!("看门狗进程已死亡且无法重启：{reason}"),
                                });
                            }
                        }
                    }
                }
                #[cfg(feature = "taskbar")]
                check_fullscreen(&ctx);
                // Replace 模式：explorer 重启（新任务栏在 TaskbarCreated 广播前就已显示）或其他原因导致
                // 原生任务栏重新出现时，不等广播，最迟 1 秒内再次隐藏，缩短闪现时间
                #[cfg(feature = "taskbar")]
                if ctx.config.mode == ShellMode::Replace
                    && ShellGuard::is_native_taskbar_hidden()
                    && crate::taskbar::any_native_taskbar_visible()
                {
                    let _ = set_native_taskbar_hidden(true);
                }
                // Replace 模式：explorer 可能在任意时刻重写工作区（例如用户切换了"自动隐藏任务栏"），
                // 每秒核对一次，需要时重新规划（没有变化时不会产生任何事件或系统调用）
                #[cfg(feature = "taskbar")]
                if ctx.config.mode == ShellMode::Replace && ctx.config.enable_appbar {
                    sync_appbars(&ctx);
                }
                // 被强杀的进程不一定会触发 EVENT_OBJECT_DESTROY，定时清理已失效窗口
                #[cfg(feature = "taskbar")]
                {
                    let dead: Vec<usize> = match ctx.tracked_windows.lock() {
                        Ok(mut map) => {
                            let dead: Vec<usize> = map
                                .keys()
                                .copied()
                                .filter(|&raw| !is_valid_window(usize_to_hwnd(raw)))
                                .collect();
                            for raw in &dead {
                                map.remove(raw);
                            }
                            dead
                        }
                        Err(_) => Vec::new(),
                    };
                    for raw in dead {
                        let _ =
                            ctx.event_tx
                                .send(ShellEvent::Taskbar(TaskbarEvent::WindowDestroyed {
                                    hwnd: raw,
                                }));
                    }
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                // 只接受 shutdown() 发起的关闭；其他进程投递的 WM_CLOSE 一律忽略，
                // 否则消息泵会被外部静默停掉，而原生任务栏仍处于隐藏状态
                if !ctx.running.load(Ordering::SeqCst) && hwnd_to_usize(hwnd) == ctx.host_hwnd {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), REAPER_TIMER_ID);
                        let _ = DestroyWindow(hwnd);
                    }
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                // AppBar 窗口被销毁（显示器拔出）不能让消息循环退出
                if hwnd_to_usize(hwnd) == ctx.host_hwnd {
                    unsafe {
                        windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0);
                    }
                }
                return LRESULT(0);
            }
            #[cfg(feature = "taskbar")]
            other if ctx.shellhook_msg != 0 && other == ctx.shellhook_msg => {
                handle_shell_hook(&ctx, wparam.0, lparam.0 as usize);
                return LRESULT(0);
            }
            other if ctx.taskbar_created_msg != 0 && other == ctx.taskbar_created_msg => {
                // 监听到 explorer.exe 重启广播的 TaskbarCreated，若处于 Replace 模式立即重新隐藏原生任务栏并提升抢占窗口 Z 序
                #[cfg(feature = "tray")]
                let is_own_broadcast = crate::tray::recently_self_broadcast();
                #[cfg(not(feature = "tray"))]
                let is_own_broadcast = false;
                if ctx.config.mode == ShellMode::Replace && !is_own_broadcast {
                    #[cfg(feature = "taskbar")]
                    let _ = set_native_taskbar_hidden(true);
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            0,
                            0,
                            0,
                            0,
                            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                        );
                    }
                    let _ = ctx.event_tx.send(ShellEvent::EnvGuard(
                        EnvGuardEvent::ExplorerRestartSelfHealed,
                    ));
                }
            }
            _ => {}
        }
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn win_event_hook_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    // 菜单弹出/关闭事件携带的是 OBJID_CLIENT / OBJID_MENU 等对象 ID，不能被下面的 OBJID_WINDOW 过滤掉
    let is_menu_event =
        event == EVENT_SYSTEM_MENUPOPUPSTART_ID || event == EVENT_SYSTEM_MENUPOPUPEND_ID;
    if std::env::var_os("WDK_DEBUG_HOOK").is_some() && is_menu_event {
        eprintln!(
            "[hook] event={event:#x} hwnd={:#x} class={:?} id_object={id_object} id_child={id_child}",
            hwnd_to_usize(hwnd),
            crate::win32_utils::get_window_class(hwnd)
        );
    }
    if !is_menu_event && (hwnd.0.is_null() || id_object != OBJID_WINDOW_ID || id_child != 0) {
        return;
    }

    #[allow(unused_variables)]
    let Some(ctx) = get_global_pump_ctx() else {
        return;
    };

    match event {
        EVENT_SYSTEM_MENUPOPUPSTART_ID => {
            #[cfg(feature = "menu")]
            if ctx.config.intercept_native_menu && get_window_class(hwnd) == "#32768" {
                let raw = hwnd_to_usize(hwnd);
                let tid = unsafe { GetWindowThreadProcessId(hwnd, None) };
                let in_native_chain = ctx
                    .menu_state
                    .lock()
                    .map(|s| s.native_threads.contains_key(&tid))
                    .unwrap_or(false);
                if !in_native_chain {
                    if let Some(menu_ev) = intercept_popup_menu_window(hwnd) {
                        // 只有保持原生显示的菜单才会在关闭时发 PopupClosed；被拦截的菜单是我们自己取消的
                        if matches!(
                            menu_ev,
                            MenuEvent::PopupFallbackNative { .. }
                                | MenuEvent::PopupNotIntercepted { .. }
                        ) {
                            if let Ok(mut st) = ctx.menu_state.lock() {
                                st.known.insert(raw);
                                st.native_threads.insert(tid, raw);
                            }
                        }
                        let _ = ctx.event_tx.send(ShellEvent::Menu(menu_ev));
                    }
                }
            }
        }
        EVENT_SYSTEM_MENUPOPUPEND_ID => {
            #[cfg(feature = "menu")]
            {
                let raw = hwnd_to_usize(hwnd);
                // 窗口此时可能已销毁（类名为空），因此以“是否上报过”为准而不是看类名
                let was_known = ctx
                    .menu_state
                    .lock()
                    .map(|mut s| {
                        s.native_threads.retain(|_, v| *v != raw);
                        s.known.remove(&raw)
                    })
                    .unwrap_or(false);
                if was_known {
                    let _ = ctx
                        .event_tx
                        .send(ShellEvent::Menu(MenuEvent::PopupClosed { menu_hwnd: raw }));
                }
            }
        }
        EVENT_SYSTEM_FOREGROUND_ID => {
            #[cfg(feature = "taskbar")]
            check_fullscreen(&ctx);
            #[cfg(feature = "taskbar")]
            if is_taskbar_eligible_window(hwnd) {
                let _ = ctx
                    .event_tx
                    .send(ShellEvent::Taskbar(TaskbarEvent::WindowActivated {
                        hwnd: hwnd_to_usize(hwnd),
                    }));
            }
        }
        EVENT_OBJECT_CREATE_ID | EVENT_OBJECT_SHOW_ID =>
        {
            #[cfg(feature = "taskbar")]
            if is_taskbar_eligible_window(hwnd) {
                let raw = hwnd_to_usize(hwnd);
                let is_newly_tracked = match ctx.tracked_windows.lock() {
                    Ok(mut map) => map.insert(raw, get_window_title(hwnd)).is_none(),
                    Err(_) => false,
                };
                if is_newly_tracked {
                    if let Some(snap) = capture_window_snapshot(hwnd, true) {
                        let _ = ctx
                            .event_tx
                            .send(ShellEvent::Taskbar(TaskbarEvent::WindowCreated(snap)));
                    }
                }
            }
        }
        EVENT_OBJECT_DESTROY_ID | EVENT_OBJECT_HIDE_ID => {
            #[cfg(feature = "taskbar")]
            {
                let raw = hwnd_to_usize(hwnd);
                let was_tracked = match ctx.tracked_windows.lock() {
                    Ok(mut map) => {
                        if !is_taskbar_eligible_window(hwnd) {
                            map.remove(&raw).is_some()
                        } else {
                            false
                        }
                    }
                    Err(_) => false,
                };
                if was_tracked {
                    let _ = ctx
                        .event_tx
                        .send(ShellEvent::Taskbar(TaskbarEvent::WindowDestroyed {
                            hwnd: raw,
                        }));
                }
            }
        }
        EVENT_OBJECT_NAMECHANGE_ID => {
            #[cfg(feature = "taskbar")]
            {
                let raw = hwnd_to_usize(hwnd);
                let title = get_window_title(hwnd);
                // 仅当标题真正变化时才通知（系统会对同一标题重复触发 NAMECHANGE）
                let changed = match ctx.tracked_windows.lock() {
                    Ok(mut map) => match map.get_mut(&raw) {
                        Some(old) if *old != title => {
                            *old = title.clone();
                            true
                        }
                        _ => false,
                    },
                    Err(_) => false,
                };
                if changed {
                    let _ =
                        ctx.event_tx
                            .send(ShellEvent::Taskbar(TaskbarEvent::WindowTitleChanged {
                                hwnd: raw,
                                title,
                            }));
                }
            }
        }
        EVENT_SYSTEM_MINIMIZESTART_ID | EVENT_SYSTEM_MINIMIZEEND_ID => {
            #[cfg(feature = "taskbar")]
            if is_taskbar_eligible_window(hwnd) {
                if let Some(snap) = capture_window_snapshot(hwnd, false) {
                    let _ = ctx
                        .event_tx
                        .send(ShellEvent::Taskbar(TaskbarEvent::WindowStateChanged(snap)));
                }
            }
        }
        _ => {}
    }
}

/// 把 AppBar 与当前显示器配置同步：新增的屏建窗口并注册、消失的屏注销并销毁、保留的屏按最新几何/DPI 更新。
///
/// 只能在消息泵线程调用。若状态锁正被占用（`SHAppBarMessage` 会同步回调到本线程的窗口过程，造成重入），
/// 则投递 `WM_KIT_RESYNC` 延后处理，避免同线程重复加锁死锁。
#[cfg(feature = "taskbar")]
fn sync_appbars(ctx: &PumpSharedContext) {
    let Ok(mut st) = ctx.appbar.try_lock() else {
        unsafe {
            let _ = PostMessageW(
                Some(usize_to_hwnd(ctx.host_hwnd)),
                WM_KIT_RESYNC,
                WPARAM(0),
                LPARAM(0),
            );
        }
        return;
    };
    let Ok(mons) = enumerate_monitors() else {
        return;
    };

    // 显示器布局变化事件（忽略 work_area：AppBar 自己会改变它，否则会无限自触发）
    let key = |m: &MonitorInfo| (m.id, m.rect, m.dpi, m.is_primary, m.device_name.clone());
    let changed =
        st.monitors.len() != mons.len() || st.monitors.iter().map(key).ne(mons.iter().map(key));
    st.monitors = mons.clone();
    if changed {
        st.failed.clear();
        let _ = ctx
            .event_tx
            .send(ShellEvent::Taskbar(TaskbarEvent::MonitorsChanged(
                mons.clone(),
            )));
    }

    if !ctx.config.enable_appbar {
        return;
    }

    let (edge, thickness) = (st.edge, st.thickness_dip);

    // Replace 模式：宿主窗口自己就是 "Shell_TrayWnd"，`SHAppBarMessage` 会把消息发给我们自己而不是资源管理器，
    // 因此无法（也不应）注册 AppBar。原生任务栏只是被隐藏，资源管理器通常仍保留着它的工作区预留，
    // 此时直接把“预留区与显示器边缘之间的条带”报告给 UI 层，让自绘任务栏占用原生任务栏腾出的位置。
    //
    // 但有两种情况系统里**没有**可借用的预留：原生任务栏设为自动隐藏，或自绘条停靠的边与原生任务栏不同。
    // 这时由本库自己用 `SPI_SETWORKAREA` 预留（并释放原生任务栏留下的死区）。我们只记录**自己改了哪几条边**，
    // 以便 shutdown / panic / 看门狗只撤销这几条边，不碰别的程序对其他边的改动。规划逻辑见 [`plan_replace_work_area`]。
    if ctx.config.mode == ShellMode::Replace {
        let natives = crate::taskbar::native_taskbar_rects();
        let targets: Vec<&MonitorInfo> = if ctx.config.appbar_all_monitors {
            mons.iter().collect()
        } else {
            mons.iter().filter(|m| m.is_primary).collect()
        };
        let mut records_changed = false;
        // 第三方 AppBar：先清掉已经不存在的（崩溃/被杀不会发 ABM_REMOVE），再把它们占用的位置并入下面的规划
        let clients = prune_clients(ctx);
        // 用户切换了"自动隐藏"：explorer 重写了工作区，旧记录作废（见字段说明）
        let docked_now = mons.iter().any(|m| {
            natives
                .iter()
                .any(|r| crate::monitor::native_strip_of(m.rect, *r).is_some())
        });
        if !st.work_area.is_empty() && st.work_area_native_docked != Some(docked_now) {
            st.work_area.clear();
            st.work_area_native_docked = None;
            records_changed = true;
        }
        for m in targets {
            // "基准"工作区 = 当前值去掉我们自己做的改动（只撤销我们改过且仍是我们设置值的那几条边）。
            // 这样别人（explorer、别的 AppBar）改过的边、以及他们改过的其他边，都会保留在基准里。
            let current = m.work_area;
            let rec_edits = st.work_area.get(&m.id).map(|r| r.edits.clone());
            let base = match &rec_edits {
                Some(edits) => crate::monitor::undo_edits(m.rect, current, edits),
                None => current,
            };
            let native = natives
                .iter()
                .find_map(|r| crate::monitor::native_strip_of(m.rect, *r));
            let thickness_px = crate::monitor::dip_to_px(thickness, m.dpi);
            let plan = plan_replace_work_area(m.rect, base, edge, thickness_px, native);
            let want = plan.new_work_area.unwrap_or(base);
            // 第三方 AppBar 占用的位置（它们的矩形是从显示器边缘算起、已经叠在我们的条之外）并入工作区
            let want = crate::appbar_host::apply_clients(
                m.rect,
                want,
                client_extents(&clients, m.rect, None),
            );

            // 当前值与想要的值不同才动手；设置后读回系统实际生效的值（可能被系统微调）
            let mut final_wa = current;
            if want != current {
                match crate::monitor::set_work_area(want) {
                    Ok(()) => {
                        final_wa = enumerate_monitors()
                            .ok()
                            .and_then(|v| v.into_iter().find(|x| x.id == m.id))
                            .map(|x| x.work_area)
                            .unwrap_or(want);
                    }
                    Err(e) => {
                        let _ = ctx.event_tx.send(ShellEvent::Warning {
                            code: WarningCode::WorkAreaNotApplied,
                            message: format!(
                                "无法为自绘任务栏预留工作区：{e}。最大化窗口可能盖住自绘任务栏"
                            ),
                        });
                    }
                }
            }
            // 记录"基准 -> 现在"之间我们做了哪几条边的改动；没有改动就不留记录
            let edits = crate::monitor::diff_edits(m.rect, base, final_wa);
            let new_rec = if edits.is_empty() {
                None
            } else {
                Some(crate::guard::WorkAreaRecord {
                    monitor: m.rect,
                    edits,
                })
            };
            if st.work_area.get(&m.id) != new_rec.as_ref() {
                match new_rec {
                    Some(r) => {
                        st.work_area.insert(m.id, r);
                    }
                    None => {
                        st.work_area.remove(&m.id);
                    }
                }
                records_changed = true;
            }

            // 排查工作区问题用：设置环境变量 WDK_DEBUG_WORKAREA 后，打印每块显示器每次校验的完整决策过程
            if std::env::var_os("WDK_DEBUG_WORKAREA").is_some() {
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() % 1_000_000)
                    .unwrap_or(0);
                eprintln!(
                    "[workarea {ms:>6}] id={} rect={:?} current={:?} rec={:?} base={:?} native={:?} natives={} plan_strip={:?} plan_new={:?} want={:?} final={:?}",
                    m.id, m.rect, current, rec_edits, base, native, natives.len(), plan.strip, plan.new_work_area, want, final_wa
                );
            }
            if st.vacated.get(&m.id) != Some(&plan.strip) {
                st.vacated.insert(m.id, plan.strip);
                let _ = ctx
                    .event_tx
                    .send(ShellEvent::Taskbar(TaskbarEvent::WorkAreaChanged {
                        monitor_id: m.id,
                        edge,
                        allocated_rect: plan.strip,
                    }));
            }
        }
        if records_changed {
            if st.work_area.is_empty() {
                st.work_area_native_docked = None;
            } else if st.work_area_native_docked.is_none() {
                st.work_area_native_docked = Some(docked_now);
            }
            let recs: Vec<crate::guard::WorkAreaRecord> = st.work_area.values().cloned().collect();
            crate::guard::record_work_area_overrides(&recs);
        }
        return;
    }
    let targets: Vec<&MonitorInfo> = if ctx.config.appbar_all_monitors {
        mons.iter().collect()
    } else {
        mons.iter().filter(|m| m.is_primary).collect()
    };
    let new_ids: Vec<usize> = targets.iter().map(|m| m.id).collect();
    let old_ids: Vec<usize> = st.bars.keys().copied().collect();
    let (_added, removed, _kept) = diff_monitor_ids(&old_ids, &new_ids);

    for id in removed {
        if let Some(mut entry) = st.bars.remove(&id) {
            entry.reservation.unregister();
            unsafe {
                let _ = DestroyWindow(usize_to_hwnd(entry.hwnd));
            }
        }
    }

    for m in targets {
        if let Some(entry) = st.bars.get_mut(&m.id) {
            let before = entry.reservation.allocated_rect();
            if let Ok(rect) = entry.reservation.update_position(edge, thickness, m) {
                if rect != before {
                    let _ = ctx
                        .event_tx
                        .send(ShellEvent::Taskbar(TaskbarEvent::WorkAreaChanged {
                            monitor_id: m.id,
                            edge,
                            allocated_rect: rect,
                        }));
                }
            }
            continue;
        }
        if st.failed.contains(&m.id) {
            continue;
        }

        // 新显示器：创建 AppBar 窗口并注册
        let class_w = to_wide_null(APPBAR_CLASS);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                PCWSTR(class_w.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                m.rect.left,
                m.rect.top,
                1,
                1,
                None,
                None,
                Some(windows::Win32::Foundation::HINSTANCE(
                    ctx.hinstance as *mut std::ffi::c_void,
                )),
                None,
            )
        };
        let Ok(hwnd) = hwnd else { continue };
        #[cfg(feature = "env_guard")]
        {
            let _ = allow_uipi_messages(hwnd, &[]);
        }
        match AppBarReservation::register(hwnd, WM_KIT_APPBAR_CALLBACK, edge, thickness, m) {
            Ok(reservation) => {
                let rect = reservation.allocated_rect();
                st.bars.insert(
                    m.id,
                    AppBarEntry {
                        hwnd: hwnd_to_usize(hwnd),
                        reservation,
                    },
                );
                let _ = ctx
                    .event_tx
                    .send(ShellEvent::Taskbar(TaskbarEvent::WorkAreaChanged {
                        monitor_id: m.id,
                        edge,
                        allocated_rect: rect,
                    }));
            }
            Err(e) => {
                st.failed.insert(m.id);
                // 系统拒绝（实测：非管理员进程在 Windows 11 build 28000 上返回 ERROR_ACCESS_DENIED，提升后成功）。
                // 上报给 UI 层：它需要自己处理“没有保留区，最大化窗口会盖住自绘任务栏”的情况。
                let _ = ctx.event_tx.send(ShellEvent::Taskbar(
                    TaskbarEvent::AppBarRegistrationFailed {
                        monitor_id: m.id,
                        reason: e.to_string(),
                    },
                ));
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }
}

/// `SHELLHOOK` 通知码
#[cfg(feature = "taskbar")]
mod hshell {
    pub const WINDOWDESTROYED: usize = 2;
    pub const WINDOWACTIVATED: usize = 4;
    pub const REDRAW: usize = 6;
    pub const HIGHBIT: usize = 0x8000;
    /// 窗口请求注意（任务栏按钮闪烁）
    pub const FLASH: usize = REDRAW | HIGHBIT;
    /// 被"粗暴"激活（例如通过任务栏之外的途径抢到前台）
    pub const RUDEAPPACTIVATED: usize = WINDOWACTIVATED | HIGHBIT;
}

/// 一个正在闪烁的窗口的状态
#[cfg(feature = "taskbar")]
struct FlashState {
    /// 最近一次收到 `HSHELL_FLASH`（按钮"亮"）
    last_flash: std::time::Instant,
    /// 最近一次收到 `HSHELL_REDRAW`（按钮"灭"）之后，是否还没有等到下一次 `FLASH`
    redraw_at: Option<std::time::Instant>,
}

/// `REDRAW` 之后多久还没有再来 `FLASH`，就认为闪烁已经结束。
///
/// 实测：闪烁期间系统按光标闪烁周期交替发 `HSHELL_FLASH`（亮）与 `HSHELL_REDRAW`（灭），
/// 序列形如 `FLASH, REDRAW, FLASH, REDRAW…`，所以不能把单个 `REDRAW` 当作结束。
/// 默认闪烁周期约 0.5 秒；取 1.5 秒留出余量，代价是结束通知有 1.5~2.5 秒延迟（计时器每秒检查一次）。
/// 窗口被激活或销毁是确定信号，立即结束。
#[cfg(feature = "taskbar")]
const FLASH_END_GRACE: std::time::Duration = std::time::Duration::from_millis(1500);
/// 完全没有 `FLASH`/`REDRAW` 超过这么久也认为已结束（兜底）
#[cfg(feature = "taskbar")]
const FLASH_STALE: std::time::Duration = std::time::Duration::from_secs(5);

/// 处理 ShellHook 通知：`HSHELL_FLASH` -> `WindowFlashing{true}`（每次闪烁只发一次）；
/// 结束时（见 [`FLASH_END_GRACE`]）发 `WindowFlashing{false}`
#[cfg(feature = "taskbar")]
fn handle_shell_hook(ctx: &PumpSharedContext, code: usize, hwnd_raw: usize) {
    let hwnd = usize_to_hwnd(hwnd_raw);
    if std::env::var_os("WDK_DEBUG_HOOK").is_some() {
        eprintln!(
            "[shellhook] code={code:#x} hwnd={hwnd_raw:#x} class={:?} eligible={}",
            crate::win32_utils::get_window_class(hwnd),
            is_taskbar_eligible_window(hwnd)
        );
    }
    let now = std::time::Instant::now();
    let Ok(mut map) = ctx.flashing.lock() else {
        return;
    };
    let ended = match code {
        hshell::FLASH => {
            match map.get_mut(&hwnd_raw) {
                Some(st) => {
                    st.last_flash = now;
                    st.redraw_at = None;
                    return;
                }
                None => {
                    if !is_taskbar_eligible_window(hwnd) {
                        return;
                    }
                    map.insert(
                        hwnd_raw,
                        FlashState {
                            last_flash: now,
                            redraw_at: None,
                        },
                    );
                }
            }
            drop(map);
            let _ = ctx
                .event_tx
                .send(ShellEvent::Taskbar(TaskbarEvent::WindowFlashing {
                    hwnd: hwnd_raw,
                    flashing: true,
                }));
            return;
        }
        hshell::REDRAW => {
            if let Some(st) = map.get_mut(&hwnd_raw) {
                st.redraw_at.get_or_insert(now);
            }
            return;
        }
        hshell::WINDOWACTIVATED | hshell::RUDEAPPACTIVATED => map.remove(&hwnd_raw).is_some(),
        hshell::WINDOWDESTROYED => {
            map.remove(&hwnd_raw);
            false
        }
        _ => false,
    };
    drop(map);
    if ended {
        let _ = ctx
            .event_tx
            .send(ShellEvent::Taskbar(TaskbarEvent::WindowFlashing {
                hwnd: hwnd_raw,
                flashing: false,
            }));
    }
}

/// 每秒由计时器调用：结束那些"灭"之后一直没有再亮、或长时间没有任何通知的闪烁
#[cfg(feature = "taskbar")]
fn expire_flashing(ctx: &PumpSharedContext) {
    let now = std::time::Instant::now();
    let expired: Vec<usize> = match ctx.flashing.lock() {
        Ok(mut map) => {
            let dead: Vec<usize> = map
                .iter()
                .filter(|(_, st)| {
                    let after_redraw = st
                        .redraw_at
                        .is_some_and(|t| now.duration_since(t) >= FLASH_END_GRACE);
                    let stale = now
                        .duration_since(st.last_flash.max(st.redraw_at.unwrap_or(st.last_flash)))
                        >= FLASH_STALE;
                    after_redraw || stale
                })
                .map(|(k, _)| *k)
                .collect();
            for k in &dead {
                map.remove(k);
            }
            dead
        }
        Err(_) => return,
    };
    for hwnd in expired {
        let _ = ctx
            .event_tx
            .send(ShellEvent::Taskbar(TaskbarEvent::WindowFlashing {
                hwnd,
                flashing: false,
            }));
    }
}
/// 按两个来源（`ABN_FULLSCREENAPP`、几何检测）的并集上报全屏状态，只在变化时发事件
#[cfg(feature = "taskbar")]
fn publish_fullscreen(ctx: &PumpSharedContext) {
    let Ok(mut fs) = ctx.fullscreen.lock() else {
        return;
    };
    let now = fs.from_geometry.or(fs.from_abn);
    if fs.reported == now {
        return;
    }
    let prev = fs.reported;
    fs.reported = now;
    drop(fs);
    let ev = match now {
        Some(id) => EnvGuardEvent::FullscreenAppChanged {
            is_fullscreen: true,
            monitor_id: id,
        },
        None => EnvGuardEvent::FullscreenAppChanged {
            is_fullscreen: false,
            monitor_id: prev.unwrap_or(0),
        },
    };
    let _ = ctx.event_tx.send(ShellEvent::EnvGuard(ev));
    // 第三方 AppBar 也需要知道（真实 explorer 会发 ABN_FULLSCREENAPP，让它们自己让位）
    if ctx.config.mode == ShellMode::Replace {
        notify_clients(
            ctx,
            None,
            windows::Win32::UI::Shell::ABN_FULLSCREENAPP,
            now.is_some() as isize,
        );
    }
}

/// 全屏检测：几何判断（覆盖整屏且无标题栏）与 `SHQueryUserNotificationState`（系统对"忙/D3D 全屏/演示模式"的判断，
/// 能识别游戏的独占全屏）取并集。前者给出显示器；后者不带显示器信息，取前台窗口所在的显示器。
#[cfg(feature = "taskbar")]
fn check_fullscreen(ctx: &PumpSharedContext) {
    let monitors = match enumerate_monitors() {
        Ok(m) => m,
        Err(_) => return,
    };
    let geometry = foreground_fullscreen_monitor(&monitors);
    let system = if crate::monitor::system_says_fullscreen() {
        crate::monitor::foreground_monitor_id(&monitors).or_else(|| monitors.first().map(|m| m.id))
    } else {
        None
    };
    if let Ok(mut fs) = ctx.fullscreen.lock() {
        fs.from_geometry = geometry.or(system);
    }
    publish_fullscreen(ctx);
}

/// 睡眠唤醒后的自愈：重新同步显示器与 AppBar，Replace 模式下重新隐藏原生任务栏
#[cfg(feature = "taskbar")]
fn resync_after_resume(ctx: &PumpSharedContext, hwnd: HWND) {
    if ctx.config.mode == ShellMode::Replace {
        let _ = set_native_taskbar_hidden(true);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
    if let Ok(mut st) = ctx.appbar.lock() {
        st.failed.clear(); // 唤醒后之前被拒的显示器可能已经恢复
    }
    sync_appbars(ctx);
    check_fullscreen(ctx);
}

#[cfg(not(feature = "taskbar"))]
fn resync_after_resume(_ctx: &PumpSharedContext, _hwnd: HWND) {}

// ───────────────────────── 作为外壳处理第三方 AppBar ─────────────────────────

/// 包含 `rc` 中心点的显示器；没有则取主显示器
#[cfg(feature = "taskbar")]
fn monitor_containing(rc: ScreenRect) -> Option<MonitorInfo> {
    let ms = enumerate_monitors().ok()?;
    let (cx, cy) = ((rc.left + rc.right) / 2, (rc.top + rc.bottom) / 2);
    ms.iter()
        .find(|m| cx >= m.rect.left && cx < m.rect.right && cy >= m.rect.top && cy < m.rect.bottom)
        .or_else(|| ms.iter().find(|m| m.is_primary))
        .or(ms.first())
        .cloned()
}

/// 把共享内存里的 `uEdge`（+12）与 `rc`（+16）改成 `edge_abe` / `rc`（见 `appbar_host` 的线协议说明）
#[cfg(feature = "taskbar")]
fn write_back_shared(m: &crate::appbar_host::WireMsg, edge_abe: u32, rc: ScreenRect) {
    if m.shared == 0 {
        return;
    }
    let p = unsafe {
        windows::Win32::UI::Shell::SHLockShared(
            windows::Win32::Foundation::HANDLE(m.shared as *mut _),
            m.pid,
        )
    } as *mut u8;
    if p.is_null() {
        return;
    }
    unsafe {
        (p.add(12) as *mut u32).write_unaligned(edge_abe);
        let r = [rc.left, rc.top, rc.right, rc.bottom];
        for (i, v) in r.iter().enumerate() {
            (p.add(16 + 4 * i) as *mut i32).write_unaligned(*v);
        }
        let _ = windows::Win32::UI::Shell::SHUnlockShared(p as *const _);
    }
}

/// 某块显示器上，第三方 AppBar 已提交位置所占用的各边像素；`except` 指定要排除的窗口（QUERYPOS/SETPOS 时排除自己）
#[cfg(feature = "taskbar")]
fn client_extents(
    clients: &[crate::appbar_host::Client],
    monitor: ScreenRect,
    except: Option<usize>,
) -> crate::appbar_host::Extents {
    let mut ext = crate::appbar_host::Extents::default();
    for c in clients {
        if Some(c.hwnd) == except {
            continue;
        }
        if let Some(r) = c.rect {
            let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            if cx >= monitor.left && cx < monitor.right && cy >= monitor.top && cy < monitor.bottom
            {
                ext.set_max(c.edge, crate::appbar_host::extent_of(monitor, c.edge, r));
            }
        }
    }
    ext
}

/// 我们自己的任务栏条在某块显示器上占用的各边像素
#[cfg(feature = "taskbar")]
fn own_extents(ctx: &PumpSharedContext, mon: &MonitorInfo) -> crate::appbar_host::Extents {
    let mut e = crate::appbar_host::Extents::default();
    if let Ok(st) = ctx.appbar.try_lock() {
        if let Some(strip) = st.vacated.get(&mon.id) {
            e.set_max(
                st.edge,
                crate::appbar_host::extent_of(mon.rect, st.edge, *strip),
            );
        }
    }
    e
}

/// 向第三方 AppBar 发回调通知（`ABN_*`）；`except` 指定不通知的窗口（触发变化的那个）
#[cfg(feature = "taskbar")]
fn notify_clients(ctx: &PumpSharedContext, except: Option<usize>, abn: u32, lparam: isize) {
    let list: Vec<(usize, u32)> = match ctx.appbar_clients.lock() {
        Ok(g) => g
            .iter()
            .filter(|c| Some(c.hwnd) != except && c.callback != 0)
            .map(|c| (c.hwnd, c.callback))
            .collect(),
        Err(_) => return,
    };
    for (hwnd, cb) in list {
        unsafe {
            let _ = PostMessageW(
                Some(usize_to_hwnd(hwnd)),
                cb,
                WPARAM(abn as usize),
                LPARAM(lparam),
            );
        }
    }
}

/// 清掉已经不存在的第三方 AppBar（进程崩溃或被杀不会发 `ABM_REMOVE`），返回当前仍有效的客户端快照
#[cfg(feature = "taskbar")]
fn prune_clients(ctx: &PumpSharedContext) -> Vec<crate::appbar_host::Client> {
    let mut gone = Vec::new();
    let snapshot = match ctx.appbar_clients.lock() {
        Ok(mut g) => {
            g.retain(|c| {
                let alive = is_valid_window(usize_to_hwnd(c.hwnd));
                if !alive {
                    gone.push(*c);
                }
                alive
            });
            g.clone()
        }
        Err(_) => return Vec::new(),
    };
    for c in &gone {
        let _ = ctx
            .event_tx
            .send(ShellEvent::Taskbar(TaskbarEvent::ExternalAppBarChanged {
                hwnd: c.hwnd,
                edge: c.edge,
                rect: None,
            }));
    }
    if gone.iter().any(|c| c.rect.is_some()) {
        notify_clients(ctx, None, windows::Win32::UI::Shell::ABN_POSCHANGED, 0);
    }
    snapshot
}

/// 处理 `SHAppBarMessage` 发来的 `WM_COPYDATA`（`dwData == 0`）。返回值就是 `SHAppBarMessage` 的返回值。
#[cfg(feature = "taskbar")]
fn handle_appbar_message(ctx: &PumpSharedContext, cds_ptr: *const COPYDATASTRUCT) -> LRESULT {
    use crate::appbar_host::{
        abe_from_edge, edge_from_abe, parse_wire, place_appbar, Client, Extents,
    };
    use windows::Win32::UI::Shell::{
        ABM_ACTIVATE, ABM_GETAUTOHIDEBAR, ABM_GETAUTOHIDEBAREX, ABM_GETSTATE, ABM_GETTASKBARPOS,
        ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETAUTOHIDEBAR, ABM_SETAUTOHIDEBAREX, ABM_SETPOS,
        ABM_SETSTATE, ABM_WINDOWPOSCHANGED,
    };
    let cds = unsafe { &*cds_ptr };
    if cds.lpData.is_null() {
        return LRESULT(0);
    }
    let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
    let Some(m) = parse_wire(bytes) else {
        if std::env::var_os("WDK_DEBUG_COPYDATA").is_some() {
            eprintln!(
                "[appbar] 无法解析的报文 cbData={}（32 位调用方？目前不支持）",
                cds.cbData
            );
        }
        return LRESULT(0);
    };
    let hwnd_raw = m.hwnd as usize;
    if std::env::var_os("WDK_DEBUG_COPYDATA").is_some() {
        eprintln!(
            "[appbar] msg={} hwnd={hwnd_raw:#x} edge={} rc={:?}",
            m.message, m.edge, m.rc
        );
    }

    // explorer 自己的任务栏窗口发来的注册/定位不是"第三方 AppBar"：Replace 下我们的宿主窗口类名也是 `Shell_TrayWnd`，
    // explorer 在热插拔显示器时重建副任务栏，会向"叫 Shell_TrayWnd 的窗口"（也就是我们）注册 AppBar。
    // 如果把它当第三方记下来，它占的位置会被并入工作区，结果是加回显示器后那块屏多占一条原生任务栏的厚度，
    // 并且每次重新协商还会叠加（实测 0→48→80→88 才稳定）。应答成功即可，不记账、不并入工作区。
    // 这些窗口本来就被我们隐藏了，它们要占的位置由"借用原生预留"或我们自己的预留负责。
    {
        let positions_caller = matches!(
            m.message,
            ABM_NEW | ABM_REMOVE | ABM_QUERYPOS | ABM_SETPOS | ABM_ACTIVATE | ABM_WINDOWPOSCHANGED
        );
        if positions_caller && crate::taskbar::is_native_taskbar_window(usize_to_hwnd(hwnd_raw)) {
            if std::env::var_os("WDK_DEBUG_COPYDATA").is_some() {
                eprintln!("[appbar]   来自 explorer 自己的任务栏窗口，应答成功但不记账");
            }
            // 但要记下它提议的位置：explorer 以为自己注册过了，之后不会再向系统注册，
            // 我们退出时要补回这块屏的预留（见 guard::repair_swallowed_native_registrations）
            match m.message {
                ABM_QUERYPOS | ABM_SETPOS => {
                    if let Some(edge) = edge_from_abe(m.edge) {
                        crate::guard::note_native_registration(hwnd_raw, edge, m.rc);
                    }
                }
                ABM_REMOVE => crate::guard::forget_native_registration(hwnd_raw),
                _ => {}
            }
            return LRESULT(1);
        }
    }

    match m.message {
        ABM_NEW => {
            // 没有启用工作区管理时我们没有能力兑现 AppBar 的预留，明确拒绝，让对方当作普通窗口处理
            if !ctx.config.enable_appbar || !is_valid_window(usize_to_hwnd(hwnd_raw)) {
                return LRESULT(0);
            }
            let Ok(mut g) = ctx.appbar_clients.lock() else {
                return LRESULT(0);
            };
            if g.iter().any(|c| c.hwnd == hwnd_raw) {
                return LRESULT(0); // 已经注册过：与真实系统一致，返回 FALSE
            }
            g.push(Client {
                hwnd: hwnd_raw,
                callback: m.callback,
                edge: edge_from_abe(m.edge).unwrap_or(AppBarEdge::Bottom),
                rect: None,
            });
            LRESULT(1)
        }
        ABM_REMOVE => {
            let removed = ctx.appbar_clients.lock().ok().and_then(|mut g| {
                g.iter()
                    .position(|c| c.hwnd == hwnd_raw)
                    .map(|i| g.remove(i))
            });
            if let Some(c) = removed {
                let _ =
                    ctx.event_tx
                        .send(ShellEvent::Taskbar(TaskbarEvent::ExternalAppBarChanged {
                            hwnd: c.hwnd,
                            edge: c.edge,
                            rect: None,
                        }));
                if c.rect.is_some() {
                    sync_appbars(ctx);
                    notify_clients(ctx, Some(hwnd_raw), ABN_POSCHANGED, 0);
                }
            }
            LRESULT(1)
        }
        ABM_QUERYPOS | ABM_SETPOS => {
            let Some(edge) = edge_from_abe(m.edge) else {
                return LRESULT(0);
            };
            let Some(mon) = monitor_containing(m.rc) else {
                return LRESULT(0);
            };
            // 同一条边上已被占用的像素：我们自己的任务栏条 + 其他第三方 AppBar
            let clients = prune_clients(ctx);
            let mut others: Extents = own_extents(ctx, &mon);
            let theirs = client_extents(&clients, mon.rect, Some(hwnd_raw));
            for e in [
                AppBarEdge::Top,
                AppBarEdge::Bottom,
                AppBarEdge::Left,
                AppBarEdge::Right,
            ] {
                others.set_max(e, theirs.get(e));
            }
            let placed = place_appbar(mon.rect, edge, m.rc, others);
            write_back_shared(&m, m.edge, placed);

            if m.message == ABM_SETPOS {
                let changed = ctx
                    .appbar_clients
                    .lock()
                    .ok()
                    .and_then(|mut g| {
                        g.iter_mut().find(|c| c.hwnd == hwnd_raw).map(|c| {
                            let changed = c.rect != Some(placed) || c.edge != edge;
                            c.rect = Some(placed);
                            c.edge = edge;
                            changed
                        })
                    })
                    .unwrap_or(false);
                if changed {
                    let _ = ctx.event_tx.send(ShellEvent::Taskbar(
                        TaskbarEvent::ExternalAppBarChanged {
                            hwnd: hwnd_raw,
                            edge,
                            rect: Some(placed),
                        },
                    ));
                    sync_appbars(ctx);
                    notify_clients(ctx, Some(hwnd_raw), ABN_POSCHANGED, 0);
                }
            }
            LRESULT(1)
        }
        ABM_GETTASKBARPOS => {
            // 告诉调用方"任务栏"（也就是我们自己的条）在哪：主显示器上的条带
            let primary = enumerate_monitors()
                .ok()
                .and_then(|v| v.into_iter().find(|m| m.is_primary));
            let strip = primary.and_then(|p| {
                ctx.appbar
                    .try_lock()
                    .ok()
                    .and_then(|st| st.vacated.get(&p.id).map(|r| (st.edge, *r)))
            });
            match strip {
                Some((edge, rect)) => {
                    write_back_shared(&m, abe_from_edge(edge), rect);
                    LRESULT(1)
                }
                None => LRESULT(0),
            }
        }
        // 与真实系统一致：没有自动隐藏的 AppBar，也不支持把它设为自动隐藏（返回 FALSE，调用方应退回普通 AppBar）
        ABM_GETAUTOHIDEBAR | ABM_GETAUTOHIDEBAREX | ABM_SETAUTOHIDEBAR | ABM_SETAUTOHIDEBAREX => {
            LRESULT(0)
        }
        // 任务栏状态：我们没有"自动隐藏/始终置顶"这类设置，返回 0（实测真实 explorer 在本机也返回 0）
        ABM_GETSTATE => LRESULT(0),
        ABM_SETSTATE => LRESULT(0),
        ABM_ACTIVATE | ABM_WINDOWPOSCHANGED => LRESULT(1),
        _ => LRESULT(0),
    }
}

/// 退出时撤销本库对工作区做的改动（只撤销我们改过的边，且那条边仍是我们设置的值），并清除记录与状态文件
#[cfg(feature = "taskbar")]
fn release_work_areas(ctx: &PumpSharedContext) {
    let Ok(mut st) = ctx.appbar.lock() else {
        return;
    };
    if st.work_area.is_empty() {
        return;
    }
    // 运行期间"原生任务栏是否贴边"变过（用户切换了自动隐藏）：explorer 已经按新状态重写了工作区，
    // 记录里的改动是旧状态下的，不能撤销
    let docked_now = enumerate_monitors().map(|mons| {
        let natives = crate::taskbar::native_taskbar_rects();
        mons.iter().any(|m| {
            natives
                .iter()
                .any(|r| crate::monitor::native_strip_of(m.rect, *r).is_some())
        })
    });
    if docked_now.ok() == st.work_area_native_docked {
        if let Ok(mons) = enumerate_monitors() {
            for rec in st.work_area.values() {
                if let Some(m) = mons.iter().find(|m| m.rect == rec.monitor) {
                    let target = crate::monitor::undo_edits(m.rect, m.work_area, &rec.edits);
                    if target != m.work_area {
                        let _ = crate::monitor::set_work_area(target);
                    }
                }
            }
        }
    }
    st.work_area.clear();
    drop(st);
    crate::guard::record_work_area_overrides(&[]);
}
