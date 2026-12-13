//! 模块 1：任务栏与窗口管理 (`taskbar`)
//!
//! 核心职责：
//! 1. 隐藏/恢复原生任务栏（主屏 `Shell_TrayWnd`、副屏 `Shell_SecondaryTrayWnd` 及 Win11 XAML 承载子窗口）。
//! 2. `SHAppBarMessage` 注册屏幕保留工作区（支持多屏与动态 DPI 缩放）。
//! 3. `EnumWindows` + `DwmGetWindowAttribute(DWMWA_CLOAKED)` 精准枚举任务栏级应用窗口（自动过滤 Win10/11 挂起的 UWP 幽灵窗口）。
//! 4. `DwmRegisterThumbnail` 提供 GPU 级零拷贝实时窗口缩略图预览封装。

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail,
    DwmUnregisterThumbnail, DwmUpdateThumbnailProperties, DWMWA_CLOAKED, DWM_THUMBNAIL_PROPERTIES,
    DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassLongPtrW, GetForegroundWindow, GetWindow,
    GetWindowLongW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, MoveWindow,
    PostMessageW, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, GCLP_HICON, GCLP_HICONSM,
    GWL_EXSTYLE, GW_OWNER, HICON, ICON_BIG, ICON_SMALL, ICON_SMALL2, SMTO_ABORTIFHUNG, SW_HIDE,
    SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, WM_CLOSE, WM_GETICON, WS_EX_APPWINDOW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

use crate::config::{AppBarEdge, ScreenRect};
use crate::error::{ShellError, ShellResult};
use crate::events::{MonitorInfo, RgbaIcon, WindowShowState, WindowSnapshot};
use crate::guard::{clear_active_appbar, mark_taskbar_hidden, record_active_appbar};
use crate::monitor::{compute_appbar_rect, dip_to_px};
use crate::win32_utils::{
    get_window_class, get_window_process_info, get_window_rect, get_window_title, hwnd_to_usize,
    is_valid_window, rasterize_hicon_to_rgba, usize_to_hwnd,
};

/// 隐藏或恢复 Windows 原生任务栏（兼容 Win10 / Win11 主副屏与 XAML 宿主层）。
///
/// 通过枚举所有顶层窗口来找 `Shell_TrayWnd` / `Shell_SecondaryTrayWnd`，并**跳过本进程自己的窗口**：
/// Replace 模式下宿主窗口的类名就是 `Shell_TrayWnd`，如果用 `FindWindow`（取第一个匹配）会找到我们自己，
/// 把自己隐藏掉而原生任务栏纹丝不动（会话解锁/explorer 重启后的“自愈”就会失效）。
pub fn set_native_taskbar_hidden(hide: bool) -> ShellResult<()> {
    unsafe {
        let _ = EnumWindows(Some(toggle_tray_proc), LPARAM(hide as isize));
    }
    mark_taskbar_hidden(hide);
    Ok(())
}

/// 是否存在可见的原生（非本进程）任务栏窗口
pub fn any_native_taskbar_visible() -> bool {
    unsafe extern "system" fn proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let found = unsafe { &mut *(lparam.0 as *mut bool) };
        let class_name = get_window_class(hwnd);
        if class_name == "Shell_TrayWnd" || class_name == "Shell_SecondaryTrayWnd" {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid != std::process::id() && unsafe { IsWindowVisible(hwnd).as_bool() } {
                *found = true;
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut found = false;
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut found as *mut _ as isize));
    }
    found
}

/// 这个窗口是不是 explorer 自己的任务栏窗口（`Shell_TrayWnd` / `Shell_SecondaryTrayWnd`，且不属于本进程）。
///
/// Replace 模式下我们的宿主窗口类名也是 `Shell_TrayWnd`，所以 explorer 的任务栏（尤其是热插拔显示器时新建的
/// 副任务栏）用 `FindWindow("Shell_TrayWnd")` 去注册 AppBar 时会找到**我们**。需要用它把这种注册和
/// 第三方程序的注册区分开。
pub(crate) fn is_native_taskbar_window(hwnd: HWND) -> bool {
    let class_name = get_window_class(hwnd);
    if class_name != "Shell_TrayWnd" && class_name != "Shell_SecondaryTrayWnd" {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid != 0 && pid != std::process::id()
}

/// 向 explorer 的主任务栏直接询问"是否设为自动隐藏"（`ABM_GETSTATE` 的 `ABS_AUTOHIDE` 位）。
///
/// 为什么不用 `SHAppBarMessage(ABM_GETSTATE)`：它会发给系统里**第一个**叫 `Shell_TrayWnd` 的窗口，
/// Replace 模式下那可能是我们自己的宿主窗口。所以这里按抓包得到的线协议（见 `appbar_host`）自己把
/// `WM_COPYDATA` 发给 explorer 的那扇窗口。
///
/// 为什么不用窗口矩形判断：实测 Windows 10 的**副任务栏**在自动隐藏时矩形仍然贴边（不像主任务栏会滑出屏幕）。
/// 也不用注册表：`ABM_SETSTATE` 切换后 `StuckRects3` 并不更新。
///
/// 读不到（explorer 不在、没响应）返回 `None`，调用方应当按"不确定"处理。
pub(crate) fn native_autohide_enabled() -> Option<bool> {
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::UI::WindowsAndMessaging::{GetDesktopWindow, WM_COPYDATA};
    const ABM_GETSTATE_ID: u32 = 4;
    const ABS_AUTOHIDE_BIT: isize = 1;

    unsafe extern "system" fn proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let slot = unsafe { &mut *(lparam.0 as *mut Option<HWND>) };
        if get_window_class(hwnd) == "Shell_TrayWnd" {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid != 0 && pid != std::process::id() {
                *slot = Some(hwnd);
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut tray: Option<HWND> = None;
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut tray as *mut _ as isize));
    }
    let tray = tray?;

    // 64 字节报文（64 位调用方）：0 cbSize(0x28)、4 hWnd、40 dwMessage、56 dwSourceProcessId；ABM_GETSTATE 不需要共享内存
    let desktop = unsafe { GetDesktopWindow() };
    let mut buf = [0u8; 64];
    buf[0..4].copy_from_slice(&0x28u32.to_le_bytes());
    buf[4..8].copy_from_slice(&(desktop.0 as usize as u32).to_le_bytes());
    buf[40..44].copy_from_slice(&ABM_GETSTATE_ID.to_le_bytes());
    buf[56..60].copy_from_slice(&std::process::id().to_le_bytes());
    let cds = COPYDATASTRUCT {
        dwData: 0,
        cbData: buf.len() as u32,
        lpData: buf.as_mut_ptr() as *mut c_void,
    };
    let mut result = 0usize;
    let sent = unsafe {
        SendMessageTimeoutW(
            tray,
            WM_COPYDATA,
            WPARAM(desktop.0 as usize),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG,
            1000,
            Some(&mut result),
        )
    };
    if sent.0 == 0 {
        return None;
    }
    Some((result as isize) & ABS_AUTOHIDE_BIT != 0)
}

/// 原生（非本进程）任务栏窗口的屏幕矩形，主屏与副屏都包含。
///
/// 窗口被隐藏后矩形依然有效，所以 Replace 模式隐藏它之后仍能据此知道它原来贴在哪条边、有多厚。
/// 自动隐藏的任务栏平时滑出屏幕，矩形不再贴边，调用方（[`crate::monitor::native_strip_of`]）会把它判为"没有"。
pub fn native_taskbar_rects() -> Vec<ScreenRect> {
    unsafe extern "system" fn proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let list = unsafe { &mut *(lparam.0 as *mut Vec<ScreenRect>) };
        let class_name = get_window_class(hwnd);
        if class_name == "Shell_TrayWnd" || class_name == "Shell_SecondaryTrayWnd" {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            if pid != std::process::id() {
                list.push(get_window_rect(hwnd));
            }
        }
        BOOL(1)
    }
    let mut list: Vec<ScreenRect> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

unsafe extern "system" fn toggle_tray_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let hide = lparam.0 != 0;
    let cmd = if hide { SW_HIDE } else { SW_SHOW };
    let class_name = get_window_class(hwnd);
    if class_name == "Shell_TrayWnd" || class_name == "Shell_SecondaryTrayWnd" {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid != std::process::id() {
            unsafe {
                let _ = EnumChildWindows(Some(hwnd), Some(toggle_win11_xaml_child_proc), lparam);
                let _ = ShowWindow(hwnd, cmd);
            }
        }
    }
    BOOL(1)
}
unsafe extern "system" fn toggle_win11_xaml_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let hide = lparam.0 != 0;
    let cmd = if hide { SW_HIDE } else { SW_SHOW };
    let class_name = get_window_class(hwnd);
    if class_name == "Windows.UI.Composition.DesktopWindowContentBridge"
        || class_name == "Windows.UI.Input.InputSite.WindowClass"
    {
        unsafe {
            let _ = ShowWindow(hwnd, cmd);
        }
    }
    BOOL(1)
}

/// 某一块显示器上的屏幕保留工作区（`SHAppBarMessage`）。
///
/// Windows 规定一个 `HWND` 只能注册一个 AppBar，所以多显示器需要每块屏一个窗口、一个 `AppBarReservation`。
#[derive(Debug)]
pub struct AppBarReservation {
    hwnd_raw: usize,
    callback_message: u32,
    monitor_id: usize,
    allocated_rect: ScreenRect,
    registered: bool,
}

impl AppBarReservation {
    /// 在指定显示器上注册并申请屏幕保留工作区（厚度按该显示器 DPI 缩放）
    pub fn register(
        hwnd: HWND,
        callback_message: u32,
        edge: AppBarEdge,
        thickness_dip: u32,
        monitor: &MonitorInfo,
    ) -> ShellResult<Self> {
        if !is_valid_window(hwnd) {
            return Err(ShellError::InvalidHandle {
                kind: "AppBar HWND",
                raw: hwnd_to_usize(hwnd),
            });
        }

        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: hwnd,
            uCallbackMessage: callback_message,
            ..Default::default()
        };

        let added = unsafe { SHAppBarMessage(ABM_NEW, &mut abd) };
        if added == 0 {
            // 实测最常见的原因是权限：非管理员进程在 Windows 11 build 28000 上得到 ERROR_ACCESS_DENIED
            return Err(ShellError::last_os_error(
                "SHAppBarMessage(ABM_NEW) 注册失败（常见原因：进程未以管理员权限运行；或该 HWND 已注册过）",
            ));
        }

        let hwnd_raw = hwnd_to_usize(hwnd);
        record_active_appbar(hwnd_raw, callback_message);

        let mut reservation = Self {
            hwnd_raw,
            callback_message,
            monitor_id: monitor.id,
            allocated_rect: ScreenRect::default(),
            registered: true,
        };

        reservation.update_position(edge, thickness_dip, monitor)?;
        Ok(reservation)
    }

    /// 重新计算并更新保留区域（分辨率/DPI/显示器布局变化或 `ABN_POSCHANGED` 时调用）
    pub fn update_position(
        &mut self,
        edge: AppBarEdge,
        thickness_dip: u32,
        monitor: &MonitorInfo,
    ) -> ShellResult<ScreenRect> {
        self.monitor_id = monitor.id;
        let hwnd = usize_to_hwnd(self.hwnd_raw);
        let thickness_px = dip_to_px(thickness_dip, monitor.dpi);

        let want = compute_appbar_rect(monitor.rect, edge, thickness_px);
        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: hwnd,
            uCallbackMessage: self.callback_message,
            uEdge: edge.to_win32_edge(),
            rc: RECT {
                left: want.left,
                top: want.top,
                right: want.right,
                bottom: want.bottom,
            },
            ..Default::default()
        };

        unsafe {
            // 1. 询问系统可用区域（系统会避开同边已有的其他 AppBar）
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);

            // 2. 系统可能缩小了矩形，按厚度重新贴边
            match edge {
                AppBarEdge::Top => abd.rc.bottom = abd.rc.top + thickness_px,
                AppBarEdge::Bottom => abd.rc.top = abd.rc.bottom - thickness_px,
                AppBarEdge::Left => abd.rc.right = abd.rc.left + thickness_px,
                AppBarEdge::Right => abd.rc.left = abd.rc.right - thickness_px,
            }

            // 3. 提交保留区，并把窗口移到该区域（与系统记录一致）
            SHAppBarMessage(ABM_SETPOS, &mut abd);
            let _ = MoveWindow(
                hwnd,
                abd.rc.left,
                abd.rc.top,
                abd.rc.right - abd.rc.left,
                abd.rc.bottom - abd.rc.top,
                true,
            );
        }

        self.allocated_rect = ScreenRect::new(abd.rc.left, abd.rc.top, abd.rc.right, abd.rc.bottom);
        Ok(self.allocated_rect)
    }

    /// 所在显示器 ID
    pub fn monitor_id(&self) -> usize {
        self.monitor_id
    }

    /// 当前分配的屏幕保留矩形（物理像素）
    pub fn allocated_rect(&self) -> ScreenRect {
        self.allocated_rect
    }

    /// 主动注销并释放屏幕保留区
    pub fn unregister(&mut self) {
        if self.registered {
            let mut abd = APPBARDATA {
                cbSize: size_of::<APPBARDATA>() as u32,
                hWnd: usize_to_hwnd(self.hwnd_raw),
                uCallbackMessage: self.callback_message,
                ..Default::default()
            };
            unsafe {
                SHAppBarMessage(ABM_REMOVE, &mut abd);
            }
            clear_active_appbar(self.hwnd_raw);
            self.registered = false;
        }
    }
}

impl Drop for AppBarReservation {
    fn drop(&mut self) {
        self.unregister();
    }
}

/// 判断一个顶层窗口是否应当出现在任务栏应用列表中（遵循 Windows Shell 任务栏窗口过滤规范）
pub fn is_taskbar_eligible_window(hwnd: HWND) -> bool {
    if !is_valid_window(hwnd) {
        return false;
    }

    unsafe {
        // 1. 必须可见
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }

        // 2. 排除被 DWM Cloak（隐藏挂起）的 UWP/WinUI 窗口与非当前虚拟桌面窗口
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut c_void,
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return false;
        }

        // 3. 检查扩展样式与所有者窗口关系
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let is_app_window = (ex_style & WS_EX_APPWINDOW.0) != 0;
        let is_tool_window = (ex_style & WS_EX_TOOLWINDOW.0) != 0;
        let is_no_activate = (ex_style & WS_EX_NOACTIVATE.0) != 0;

        if is_tool_window || (is_no_activate && !is_app_window) {
            return false;
        }

        let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
        if !owner.0.is_null() && !is_app_window {
            return false;
        }
    }

    // 4. 排除外壳自身特殊类名与无标题空壳窗口
    let class_name = get_window_class(hwnd);
    if matches!(
        class_name.as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "InputNonClientPointerSource"
            | "#32768"
    ) {
        return false;
    }
    // 注：UWP 应用的 ApplicationFrameWindow 在挂起时会被 DWM cloak（上面已过滤），可见时按标题放行

    !get_window_title(hwnd).trim().is_empty()
}

/// 提取单个窗口的图标并光栅化为 `RgbaIcon`
pub fn extract_window_icon(hwnd: HWND) -> Option<RgbaIcon> {
    if !is_valid_window(hwnd) {
        return None;
    }

    unsafe {
        let mut icon_raw: usize = 0;
        let queries = [ICON_BIG, ICON_SMALL2, ICON_SMALL];
        for kind in queries {
            let mut result: usize = 0;
            let ok = SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(kind as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                80,
                Some(&mut result),
            );
            if ok != LRESULT(0) && result != 0 {
                icon_raw = result;
                break;
            }
        }

        if icon_raw == 0 {
            icon_raw = GetClassLongPtrW(hwnd, GCLP_HICON);
        }
        if icon_raw == 0 {
            icon_raw = GetClassLongPtrW(hwnd, GCLP_HICONSM);
        }
        if icon_raw == 0 {
            return None;
        }

        rasterize_hicon_to_rgba(HICON(icon_raw as *mut c_void)).ok()
    }
}

/// 采集指定窗口的完整快照 (`WindowSnapshot`)
pub fn capture_window_snapshot(hwnd: HWND, include_icon: bool) -> Option<WindowSnapshot> {
    if !is_valid_window(hwnd) {
        return None;
    }

    let title = get_window_title(hwnd);
    let class_name = get_window_class(hwnd);
    let (process_id, exe_path) = get_window_process_info(hwnd);
    let rect = get_window_rect(hwnd);

    let state = unsafe {
        if IsIconic(hwnd).as_bool() {
            WindowShowState::Minimized
        } else if IsZoomed(hwnd).as_bool() {
            WindowShowState::Maximized
        } else {
            WindowShowState::Normal
        }
    };

    let fg = unsafe { GetForegroundWindow() };
    let is_focused = fg.0 == hwnd.0;
    let icon = if include_icon {
        extract_window_icon(hwnd)
    } else {
        None
    };

    Some(WindowSnapshot {
        hwnd: hwnd_to_usize(hwnd),
        title,
        class_name,
        process_id,
        exe_path,
        rect,
        state,
        is_focused,
        icon,
    })
}

/// 枚举当前所有应在任务栏显示的顶层应用窗口
pub fn enumerate_taskbar_windows(include_icons: bool) -> ShellResult<Vec<WindowSnapshot>> {
    struct EnumCtx {
        include_icons: bool,
        windows: Vec<WindowSnapshot>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
        if is_taskbar_eligible_window(hwnd) {
            if let Some(snap) = capture_window_snapshot(hwnd, ctx.include_icons) {
                ctx.windows.push(snap);
            }
        }
        BOOL(1)
    }

    let mut ctx = EnumCtx {
        include_icons,
        windows: Vec::with_capacity(32),
    };

    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut _ as isize));
    }

    Ok(ctx.windows)
}

/// 激活并将指定窗口切换到前台（若已最小化则自动恢复）。
///
/// Windows 的前台锁只允许"当前前台进程"或刚收到用户输入的进程切换前台窗口。
/// 被拒绝时窗口已还原但没有成为前台，返回 [`ShellError::NotApplied`]——
/// 通常发生在调用方不是用户正在操作的进程时（例如后台定时调用）。
pub fn activate_window(hwnd_raw: usize) -> ShellResult<()> {
    let hwnd = usize_to_hwnd(hwnd_raw);
    if !is_valid_window(hwnd) {
        return Err(ShellError::InvalidHandle {
            kind: "Window HWND",
            raw: hwnd_raw,
        });
    }
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let ok = SetForegroundWindow(hwnd).as_bool();
        if !ok && GetForegroundWindow() != hwnd {
            return Err(ShellError::NotApplied(
                "SetForegroundWindow 被系统前台锁拒绝（调用方不是当前前台进程）".into(),
            ));
        }
    }
    Ok(())
}

/// 最小化指定窗口
pub fn minimize_window(hwnd_raw: usize) -> ShellResult<()> {
    let hwnd = usize_to_hwnd(hwnd_raw);
    if !is_valid_window(hwnd) {
        return Err(ShellError::InvalidHandle {
            kind: "Window HWND",
            raw: hwnd_raw,
        });
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    Ok(())
}

/// 最大化指定窗口
pub fn maximize_window(hwnd_raw: usize) -> ShellResult<()> {
    let hwnd = usize_to_hwnd(hwnd_raw);
    if !is_valid_window(hwnd) {
        return Err(ShellError::InvalidHandle {
            kind: "Window HWND",
            raw: hwnd_raw,
        });
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_MAXIMIZE);
    }
    Ok(())
}

/// 请求优雅关闭指定窗口 (`WM_CLOSE`)
pub fn close_window(hwnd_raw: usize) -> ShellResult<()> {
    let hwnd = usize_to_hwnd(hwnd_raw);
    if !is_valid_window(hwnd) {
        return Err(ShellError::InvalidHandle {
            kind: "Window HWND",
            raw: hwnd_raw,
        });
    }
    unsafe {
        PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))
            .map_err(|e| ShellError::from_win32("PostMessageW(WM_CLOSE)", e))?;
    }
    Ok(())
}

/// DWM GPU 级实时窗口缩略图预览句柄（RAII 自动注销）
#[derive(Debug)]
pub struct DwmThumbnailPreview {
    thumbnail_id: isize,
    dest_hwnd: usize,
    source_hwnd: usize,
}

impl DwmThumbnailPreview {
    /// 将源窗口 (`source_hwnd`) 的 DWM 实时缩略图绑定到目标 UI 宿主窗口 (`dest_hwnd`)
    pub fn register(dest_hwnd_raw: usize, source_hwnd_raw: usize) -> ShellResult<Self> {
        let dest_hwnd = usize_to_hwnd(dest_hwnd_raw);
        let source_hwnd = usize_to_hwnd(source_hwnd_raw);
        if !is_valid_window(dest_hwnd) {
            return Err(ShellError::InvalidHandle {
                kind: "DWM Dest HWND",
                raw: dest_hwnd_raw,
            });
        }
        if !is_valid_window(source_hwnd) {
            return Err(ShellError::InvalidHandle {
                kind: "DWM Source HWND",
                raw: source_hwnd_raw,
            });
        }

        let thumbnail_id = unsafe {
            DwmRegisterThumbnail(dest_hwnd, source_hwnd)
                .map_err(|e| ShellError::from_win32("DwmRegisterThumbnail", e))?
        };

        Ok(Self {
            thumbnail_id,
            dest_hwnd: dest_hwnd_raw,
            source_hwnd: source_hwnd_raw,
        })
    }

    /// 查询源窗口原始尺寸 `(width, height)`
    pub fn query_source_size(&self) -> ShellResult<(i32, i32)> {
        let size = unsafe {
            DwmQueryThumbnailSourceSize(self.thumbnail_id)
                .map_err(|e| ShellError::from_win32("DwmQueryThumbnailSourceSize", e))?
        };
        Ok((size.cx, size.cy))
    }

    /// 更新缩略图在目标宿主窗口中的渲染区域、不透明度与可见性
    pub fn update_viewport(
        &self,
        dest_rect: ScreenRect,
        opacity: u8,
        visible: bool,
        client_area_only: bool,
    ) -> ShellResult<()> {
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: RECT {
                left: dest_rect.left,
                top: dest_rect.top,
                right: dest_rect.right,
                bottom: dest_rect.bottom,
            },
            rcSource: RECT::default(),
            opacity,
            fVisible: BOOL::from(visible),
            fSourceClientAreaOnly: BOOL::from(client_area_only),
        };

        unsafe {
            DwmUpdateThumbnailProperties(self.thumbnail_id, &props)
                .map_err(|e| ShellError::from_win32("DwmUpdateThumbnailProperties", e))
        }
    }

    /// 获取目标宿主窗口句柄
    pub fn dest_hwnd(&self) -> usize {
        self.dest_hwnd
    }

    /// 获取源窗口句柄
    pub fn source_hwnd(&self) -> usize {
        self.source_hwnd
    }
}

impl Drop for DwmThumbnailPreview {
    fn drop(&mut self) {
        if self.thumbnail_id != 0 {
            unsafe {
                let _ = DwmUnregisterThumbnail(self.thumbnail_id);
            }
            self.thumbnail_id = 0;
        }
    }
}
