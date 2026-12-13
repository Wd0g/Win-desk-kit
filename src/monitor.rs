//! 显示器枚举与 AppBar 几何计算（`taskbar` 特性的一部分）
//!
//! 几何计算全部是纯函数，可以不依赖真实硬件做单元测试（本项目开发机只有一块显示器，
//! 多显示器逻辑靠这些纯函数 + 合成布局来验证）。

use std::mem::size_of;

use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use crate::config::{AppBarEdge, ScreenRect};
use crate::error::{ShellError, ShellResult};
use crate::events::MonitorInfo;
use crate::win32_utils::from_wide_slice;

/// `MONITORINFOF_PRIMARY`
const MONITORINFOF_PRIMARY: u32 = 1;

/// 枚举当前所有显示器（主屏排在最前）。
///
/// 为得到物理像素坐标，调用线程应为 Per-Monitor DPI 感知（`ShellHost` 的消息泵线程已设置）。
pub fn enumerate_monitors() -> ShellResult<Vec<MonitorInfo>> {
    unsafe extern "system" fn proc(hmon: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let list = unsafe { &mut *(lp.0 as *mut Vec<MonitorInfo>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(hmon, &mut mi as *mut _ as *mut _) }.as_bool() {
            let (mut dx, mut dy) = (0u32, 0u32);
            let dpi = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }
                .map(|_| dx)
                .unwrap_or(96);
            let r = mi.monitorInfo.rcMonitor;
            let w = mi.monitorInfo.rcWork;
            list.push(MonitorInfo {
                id: hmon.0 as usize,
                device_name: from_wide_slice(&mi.szDevice),
                rect: ScreenRect::new(r.left, r.top, r.right, r.bottom),
                work_area: ScreenRect::new(w.left, w.top, w.right, w.bottom),
                dpi: if dpi == 0 { 96 } else { dpi },
                is_primary: (mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0,
            });
        }
        BOOL(1)
    }

    let mut list: Vec<MonitorInfo> = Vec::new();
    let ok = unsafe {
        EnumDisplayMonitors(None, None, Some(proc), LPARAM(&mut list as *mut _ as isize))
    };
    if !ok.as_bool() {
        return Err(ShellError::last_os_error("EnumDisplayMonitors"));
    }
    list.sort_by_key(|m| (!m.is_primary, m.rect.left, m.rect.top));
    Ok(list)
}

/// DIP 转物理像素（96 DPI = 1:1），四舍五入且至少 1 像素
pub fn dip_to_px(dip: u32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { 96 } else { dpi };
    (((dip as u64 * dpi as u64) + 48) / 96).max(1) as i32
}

/// 计算某显示器上 AppBar 应占用的矩形（纯函数）。
///
/// 厚度会被限制在显示器对应边长以内，避免异常参数产生反向矩形。
pub fn compute_appbar_rect(monitor: ScreenRect, edge: AppBarEdge, thickness_px: i32) -> ScreenRect {
    let max_t = match edge {
        AppBarEdge::Top | AppBarEdge::Bottom => monitor.height(),
        AppBarEdge::Left | AppBarEdge::Right => monitor.width(),
    };
    let t = thickness_px.clamp(0, max_t.max(0));
    match edge {
        AppBarEdge::Top => {
            ScreenRect::new(monitor.left, monitor.top, monitor.right, monitor.top + t)
        }
        AppBarEdge::Bottom => ScreenRect::new(
            monitor.left,
            monitor.bottom - t,
            monitor.right,
            monitor.bottom,
        ),
        AppBarEdge::Left => {
            ScreenRect::new(monitor.left, monitor.top, monitor.left + t, monitor.bottom)
        }
        AppBarEdge::Right => ScreenRect::new(
            monitor.right - t,
            monitor.top,
            monitor.right,
            monitor.bottom,
        ),
    }
}

/// 工作区在 `edge` 一侧相对显示器边缘被占用的像素数（纯函数；没有占用为 0）
pub fn reserved_on_edge(monitor: ScreenRect, work: ScreenRect, edge: AppBarEdge) -> i32 {
    match edge {
        AppBarEdge::Top => work.top - monitor.top,
        AppBarEdge::Bottom => monitor.bottom - work.bottom,
        AppBarEdge::Left => work.left - monitor.left,
        AppBarEdge::Right => monitor.right - work.right,
    }
    .max(0)
}

/// 返回一个新工作区：`edge` 一侧恰好预留 `px` 像素，其余三边保持 `work` 不变（纯函数）。
/// 预留量被限制在不会让工作区塌陷的范围内（至少留 1 像素）。
pub fn work_area_with_reservation(
    monitor: ScreenRect,
    work: ScreenRect,
    edge: AppBarEdge,
    px: i32,
) -> ScreenRect {
    let mut w = work;
    match edge {
        AppBarEdge::Top => w.top = (monitor.top + px.max(0)).min(w.bottom - 1),
        AppBarEdge::Bottom => w.bottom = (monitor.bottom - px.max(0)).max(w.top + 1),
        AppBarEdge::Left => w.left = (monitor.left + px.max(0)).min(w.right - 1),
        AppBarEdge::Right => w.right = (monitor.right - px.max(0)).max(w.left + 1),
    }
    w
}

/// 由原生任务栏窗口矩形判断它贴在显示器的哪条边、有多厚（纯函数）。
///
/// 要求它沿该边铺满整条边（允许 1 像素误差）且厚度不超过显示器对应边长的一半；
/// 否则（自动隐藏时滑出屏幕、浮动任务栏等）返回 `None`。
pub fn native_strip_of(monitor: ScreenRect, tray: ScreenRect) -> Option<(AppBarEdge, i32)> {
    let near = |a: i32, b: i32| (a - b).abs() <= 1;
    let full_w = near(tray.left, monitor.left) && near(tray.right, monitor.right);
    let full_h = near(tray.top, monitor.top) && near(tray.bottom, monitor.bottom);
    let (w, h) = (monitor.width(), monitor.height());
    if full_w && near(tray.bottom, monitor.bottom) && tray.height() > 0 && tray.height() <= h / 2 {
        return Some((AppBarEdge::Bottom, tray.height()));
    }
    if full_w && near(tray.top, monitor.top) && tray.height() > 0 && tray.height() <= h / 2 {
        return Some((AppBarEdge::Top, tray.height()));
    }
    if full_h && near(tray.left, monitor.left) && tray.width() > 0 && tray.width() <= w / 2 {
        return Some((AppBarEdge::Left, tray.width()));
    }
    if full_h && near(tray.right, monitor.right) && tray.width() > 0 && tray.width() <= w / 2 {
        return Some((AppBarEdge::Right, tray.width()));
    }
    None
}

/// 本库对工作区某一条边做的一次改动（以"该边被占用的像素数"表示）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeEdit {
    /// 被改动的边
    pub edge: AppBarEdge,
    /// 改动前该边的占用像素
    pub old: i32,
    /// 改动后（我们设置的）占用像素
    pub new: i32,
}

const ALL_EDGES: [AppBarEdge; 4] = [
    AppBarEdge::Top,
    AppBarEdge::Bottom,
    AppBarEdge::Left,
    AppBarEdge::Right,
];

/// 比较两个工作区，列出占用像素不同的每一条边（纯函数）
pub fn diff_edits(monitor: ScreenRect, before: ScreenRect, after: ScreenRect) -> Vec<EdgeEdit> {
    ALL_EDGES
        .iter()
        .filter_map(|&edge| {
            let (old, new) = (
                reserved_on_edge(monitor, before, edge),
                reserved_on_edge(monitor, after, edge),
            );
            (old != new).then_some(EdgeEdit { edge, old, new })
        })
        .collect()
}

/// 撤销本库的改动（纯函数）：只把我们改过的边改回去，且仅当那一条边现在**仍是我们设置的值**；
/// 其他边、以及被别的程序改过的边保持 `current` 不变。
pub fn undo_edits(monitor: ScreenRect, current: ScreenRect, edits: &[EdgeEdit]) -> ScreenRect {
    let mut w = current;
    for e in edits {
        if reserved_on_edge(monitor, w, e.edge) == e.new {
            w = work_area_with_reservation(monitor, w, e.edge, e.old);
        }
    }
    w
}

/// 补回被我们"吞掉"的 explorer 任务栏注册所对应的工作区预留（纯函数）。
///
/// Replace 下我们的宿主窗口类名也是 `Shell_TrayWnd`，explorer 重建任务栏（热插拔显示器、explorer 重启）时，
/// 会把 AppBar 注册发给"叫这个名字的窗口"——也就是我们。我们应答成功但不记账（见 `appbar_host`）。
/// 问题是 explorer 因此以为自己已经注册过了，之后不会再向系统注册；我们退出、把原生任务栏显示出来后，
/// 那块屏上任务栏可见，工作区却没有它的预留，最大化窗口会盖住它（实测不会自己恢复）。
///
/// `edge` / `thickness_px` 是被吞掉的那次注册所提议的停靠边与厚度。当前该边的预留已经够了（≥ 厚度 - 2）
/// 返回 `None`；不够则返回补到这个厚度之后的工作区，其他边不动。
pub fn plan_native_repair(
    monitor: ScreenRect,
    work: ScreenRect,
    edge: AppBarEdge,
    thickness_px: i32,
) -> Option<ScreenRect> {
    // 厚度不能超过垂直于停靠边那一维的一半（与 `native_strip_of` 一致）：
    // 底部/顶部的栏看显示器高度，左/右的栏看宽度。用较长边会放行把屏幕预留到只剩一小条的怪值
    let across = match edge {
        AppBarEdge::Top | AppBarEdge::Bottom => monitor.height(),
        AppBarEdge::Left | AppBarEdge::Right => monitor.width(),
    };
    if thickness_px <= 0 || thickness_px > across / 2 {
        return None;
    }
    (reserved_on_edge(monitor, work, edge) + 2 < thickness_px)
        .then(|| work_area_with_reservation(monitor, work, edge, thickness_px))
}

/// Replace 模式下对一块显示器的工作区规划结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkAreaPlan {
    /// 应该交给 UI 层占用的条带（物理像素）
    pub strip: ScreenRect,
    /// 需要把工作区改成的值；`None` 表示不用改（沿用 `base`）
    pub new_work_area: Option<ScreenRect>,
}

/// 规划 Replace 模式下一块显示器的工作区（纯函数）。
///
/// - `base`：**没有被我们改动过**的工作区（首次是系统当前值；已改动过则用当初记录的原值）。
/// - `edge` / `thickness_px`：配置的自绘条停靠边与厚度。
/// - `native`：被隐藏的原生任务栏所在的边与厚度（取不到则 `None`）。
///
/// 规则：
/// 1. `edge` 一侧在 `base` 里已经有预留（通常就是被隐藏的原生任务栏留下的）→ 直接沿用，条带取这个预留的厚度；
///    **没有**（原生任务栏自动隐藏，或配置的边与原生任务栏不同）→ 由我们自己预留 `thickness_px`。
/// 2. 原生任务栏在另一条边，且 `base` 里那一边的预留正是它留下的（厚度相差 ≤2 像素）→ 释放，
///    否则会在屏幕另一侧留下一条没人能用的死区。预留厚度对不上时认为属于别的程序，不动。
pub fn plan_replace_work_area(
    monitor: ScreenRect,
    base: ScreenRect,
    edge: AppBarEdge,
    thickness_px: i32,
    native: Option<(AppBarEdge, i32)>,
) -> WorkAreaPlan {
    let mut new_wa: Option<ScreenRect> = None;
    let mut cur = base;
    let gap = reserved_on_edge(monitor, base, edge);
    let strip_px = if gap > 0 {
        gap
    } else {
        let w = work_area_with_reservation(monitor, cur, edge, thickness_px);
        new_wa = Some(w);
        cur = w;
        thickness_px
    };
    if let Some((ne, nt)) = native {
        if ne != edge && (reserved_on_edge(monitor, cur, ne) - nt).abs() <= 2 {
            new_wa = Some(work_area_with_reservation(monitor, cur, ne, 0));
        }
    }
    WorkAreaPlan {
        strip: compute_appbar_rect(monitor, edge, strip_px),
        new_work_area: new_wa.filter(|w| *w != base),
    }
}

/// 通过 `SPI_SETWORKAREA` 设置某块显示器的工作区（`rect` 用虚拟屏幕物理坐标，系统据它判断是哪块显示器）。
///
/// 调用线程会临时切到 Per-Monitor V2 DPI 感知，保证坐标按物理像素解释（看门狗等进程不一定是 DPI 感知的）。
///
/// **不使用 `SPIF_SENDCHANGE`**。实测：广播的 `WM_SETTINGCHANGE` 会让 explorer 的任务栏窗口重新计算工作区，
/// 在原生任务栏自动隐藏（没有预留）时它会把我们刚设置的预留**在不到 1 秒内撤销**，再被我们每秒的校验
/// 重新设置，最大化窗口就在两个高度之间来回跳。所以这里自己设置，再用内部的 `notify_work_area_changed`
/// 通知除 explorer 任务栏之外的窗口。
pub fn set_work_area(rect: ScreenRect) -> ShellResult<()> {
    use windows::Win32::UI::HiDpi::{
        SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_SETWORKAREA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let mut r = RECT {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };
    // 设置之前的工作区：用来判断哪些最大化窗口是"最大化在旧工作区上"的。找包含新工作区中心点的那块显示器
    let old_work = {
        let prev =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let (cx, cy) = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
        let found = enumerate_monitors().ok().and_then(|ms| {
            ms.into_iter()
                .find(|m| {
                    cx >= m.rect.left && cx < m.rect.right && cy >= m.rect.top && cy < m.rect.bottom
                })
                .map(|m| m.work_area)
        });
        unsafe {
            let _ = SetThreadDpiAwarenessContext(prev);
        }
        found
    };
    unsafe {
        let prev = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let res = SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some(&mut r as *mut _ as *mut std::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let _ = SetThreadDpiAwarenessContext(prev);
        res.map_err(|e| ShellError::from_win32("SystemParametersInfoW(SPI_SETWORKAREA)", e))?;
    }
    notify_work_area_changed();
    // 不带广播时已经最大化的窗口不会自己调整，需要我们按"旧工作区 -> 新工作区"手动摆放
    if let Some(old) = old_work {
        relayout_maximized_windows(old, rect);
    }
    Ok(())
}

/// 一个窗口相对"最大化时的工作区"允许的最大边框偏移（像素）。Win10/11 的最大化窗口在每一边都会比工作区多出
/// 约 8~11 个不可见的边框像素（取决于 DPI），留足余量；超出说明这个窗口不是"最大化在这块工作区上"。
const MAX_FRAME_OFFSET: i32 = 24;

/// 若 `win` 是"最大化在 `old_work` 上"的窗口（四条边相对 `old_work` 的偏移都不超过 24 像素），
/// 返回它在 `new_work` 上应有的矩形：沿用同样的边框偏移（纯函数）。否则返回 `None`，窗口不动。
pub fn maximized_target(
    old_work: ScreenRect,
    new_work: ScreenRect,
    win: ScreenRect,
) -> Option<ScreenRect> {
    let off = (
        win.left - old_work.left,
        win.top - old_work.top,
        win.right - old_work.right,
        win.bottom - old_work.bottom,
    );
    let near = |v: i32| v.abs() <= MAX_FRAME_OFFSET;
    if !(near(off.0) && near(off.1) && near(off.2) && near(off.3)) {
        return None;
    }
    let target = ScreenRect::new(
        new_work.left + off.0,
        new_work.top + off.1,
        new_work.right + off.2,
        new_work.bottom + off.3,
    );
    (target != win && target.width() > 0 && target.height() > 0).then_some(target)
}

/// 让已经最大化的窗口跟着工作区变化（`old_work` -> `new_work`）。
///
/// 实测（Windows 11 build 28000）：不带 `SPIF_SENDCHANGE` 设置工作区后，**已经最大化的窗口不会自己调整**，
/// 会盖住自绘任务栏；退出时也不会自己长回去，用户的窗口会一直缩着。试过的办法：
/// - `SetWindowPos(SWP_FRAMECHANGED)`：能让窗口**缩小**，但**放大不行**；
/// - `SC_MAXIMIZE` / `ShowWindow(SW_SHOWMAXIMIZED)`：对已最大化的窗口是空操作；
/// - 还原再最大化：有效，但会闪烁；
/// - **按旧边框偏移显式设置新矩形（本函数）**：缩小与放大都有效，窗口保持最大化状态，不闪烁。
///
/// 用 `SWP_ASYNCWINDOWPOS` 让它在窗口自己的线程里异步执行，无响应的窗口不会卡住调用方。
fn relayout_maximized_windows(old_work: ScreenRect, new_work: ScreenRect) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, IsWindowVisible, IsZoomed, SetWindowPos, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
        SWP_NOZORDER,
    };
    struct Ctx {
        old: ScreenRect,
        new: ScreenRect,
    }
    unsafe extern "system" fn proc(hwnd: HWND, lp: LPARAM) -> BOOL {
        let c = unsafe { &*(lp.0 as *const Ctx) };
        if unsafe { IsWindowVisible(hwnd).as_bool() && IsZoomed(hwnd).as_bool() } {
            let class = crate::win32_utils::get_window_class(hwnd);
            if class != "Shell_TrayWnd" && class != "Shell_SecondaryTrayWnd" {
                let win = crate::win32_utils::get_window_rect(hwnd);
                if let Some(t) = maximized_target(c.old, c.new, win) {
                    let _ = unsafe {
                        SetWindowPos(
                            hwnd,
                            None,
                            t.left,
                            t.top,
                            t.width(),
                            t.height(),
                            SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                        )
                    };
                }
            }
        }
        BOOL(1)
    }
    let ctx = Ctx {
        old: old_work,
        new: new_work,
    };
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&ctx as *const Ctx as isize));
    }
}

/// 向顶层窗口异步通知"工作区变了"（`WM_SETTINGCHANGE` / `SPI_SETWORKAREA`），
/// **跳过 explorer 的任务栏窗口**（`Shell_TrayWnd` / `Shell_SecondaryTrayWnd`，见 [`set_work_area`] 的说明）。
fn notify_work_area_changed() {
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, SendNotifyMessageW, SPI_SETWORKAREA, WM_SETTINGCHANGE,
    };
    unsafe extern "system" fn proc(hwnd: windows::Win32::Foundation::HWND, _: LPARAM) -> BOOL {
        let class = crate::win32_utils::get_window_class(hwnd);
        if class != "Shell_TrayWnd" && class != "Shell_SecondaryTrayWnd" {
            // SendNotifyMessage：对其他线程的窗口是异步的，不会被无响应的窗口卡住
            let _ = unsafe {
                SendNotifyMessageW(
                    hwnd,
                    WM_SETTINGCHANGE,
                    windows::Win32::Foundation::WPARAM(SPI_SETWORKAREA.0 as usize),
                    LPARAM(0),
                )
            };
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(0));
    }
}
/// 窗口矩形是否完整覆盖显示器矩形（纯函数）
pub fn covers_monitor(window: ScreenRect, monitor: ScreenRect) -> bool {
    window.left <= monitor.left
        && window.top <= monitor.top
        && window.right >= monitor.right
        && window.bottom >= monitor.bottom
}

/// 外壳自身窗口类，不可能是“全屏应用”
fn is_shell_class(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "#32769"
            | "WinDeskKit_HostWnd"
            | "WinDeskKit_AppBarWnd"
    )
}

/// 判断前台窗口是否是“全屏应用”，返回其所在显示器 ID。
///
/// 规则：窗口完整覆盖其所在显示器，且没有标题栏（`WS_CAPTION`）——这样普通最大化窗口
/// （有标题栏）不会误判，而游戏、全屏视频、浏览器 F11 会命中。
/// 这是不依赖 `ABN_FULLSCREENAPP` 的几何判断（AppBar 注册被系统拒绝时仍可用）。
pub fn foreground_fullscreen_monitor(monitors: &[MonitorInfo]) -> Option<usize> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowLongW, GWL_STYLE, WS_CAPTION,
    };
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let class = crate::win32_utils::get_window_class(hwnd);
    if is_shell_class(&class) {
        return None;
    }
    let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
    if (style & WS_CAPTION.0) == WS_CAPTION.0 {
        return None;
    }
    let rect = crate::win32_utils::get_window_rect(hwnd);
    monitors
        .iter()
        .find(|m| covers_monitor(rect, m.rect))
        .map(|m| m.id)
}

/// `SHQueryUserNotificationState` 的返回值是否表示"有全屏/演示类应用占用屏幕"（纯函数）。
///
/// `QUNS_BUSY`(2)：全屏应用；`QUNS_RUNNING_D3D_FULL_SCREEN`(3)：D3D 独占全屏（游戏）；
/// `QUNS_PRESENTATION_MODE`(4)：演示模式。`QUNS_ACCEPTS_NOTIFICATIONS`(5)、`QUNS_QUIET_TIME`(6)、
/// `QUNS_APP`(7，Win8+ 的应用占用) 都不是需要让位的全屏。
pub fn quns_state_is_fullscreen(state: i32) -> bool {
    matches!(state, 2..=4)
}

/// 向系统询问当前是否有全屏/演示类应用（`SHQueryUserNotificationState`）；查询失败时返回 `false`
pub fn system_says_fullscreen() -> bool {
    use windows::Win32::UI::Shell::SHQueryUserNotificationState;
    unsafe { SHQueryUserNotificationState() }
        .map(|s| quns_state_is_fullscreen(s.0))
        .unwrap_or(false)
}

/// 前台窗口所在的显示器 ID
pub fn foreground_monitor_id(monitors: &[MonitorInfo]) -> Option<usize> {
    use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let id = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }.0 as usize;
    monitors.iter().find(|m| m.id == id).map(|m| m.id)
}

/// 显示器列表差异（以 `id` 为键）：返回 `(新增, 消失, 保留)` 的 id 列表（纯函数）
pub fn diff_monitor_ids(old: &[usize], new: &[usize]) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
    let added = new.iter().copied().filter(|i| !old.contains(i)).collect();
    let removed = old.iter().copied().filter(|i| !new.contains(i)).collect();
    let kept = new.iter().copied().filter(|i| old.contains(i)).collect();
    (added, removed, kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    // 合成的双屏布局：主屏 1920x1080 在 (0,0)，副屏 2560x1440 在其左侧，且 DPI 不同
    const PRIMARY: ScreenRect = ScreenRect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    const LEFT_2K: ScreenRect = ScreenRect {
        left: -2560,
        top: -200,
        right: 0,
        bottom: 1240,
    };

    #[test]
    fn dip_scaling() {
        assert_eq!(dip_to_px(48, 96), 48);
        assert_eq!(dip_to_px(48, 144), 72); // 150%
        assert_eq!(dip_to_px(48, 192), 96); // 200%
        assert_eq!(dip_to_px(1, 96), 1);
        assert_eq!(dip_to_px(0, 96), 1);
        assert_eq!(dip_to_px(48, 0), 48); // 非法 DPI 回退 96
    }

    #[test]
    fn appbar_rect_on_negative_origin_monitor() {
        // 副屏位于负坐标，且 DPI 为 144：48 DIP -> 72 px
        let t = dip_to_px(48, 144);
        let r = compute_appbar_rect(LEFT_2K, AppBarEdge::Bottom, t);
        assert_eq!(r, ScreenRect::new(-2560, 1240 - 72, 0, 1240));
        let r = compute_appbar_rect(LEFT_2K, AppBarEdge::Top, t);
        assert_eq!(r, ScreenRect::new(-2560, -200, 0, -200 + 72));
        let r = compute_appbar_rect(LEFT_2K, AppBarEdge::Left, t);
        assert_eq!(r, ScreenRect::new(-2560, -200, -2560 + 72, 1240));
        let r = compute_appbar_rect(LEFT_2K, AppBarEdge::Right, t);
        assert_eq!(r, ScreenRect::new(-72, -200, 0, 1240));
    }

    #[test]
    fn appbar_rects_of_two_monitors_do_not_overlap() {
        let a = compute_appbar_rect(PRIMARY, AppBarEdge::Bottom, 48);
        let b = compute_appbar_rect(LEFT_2K, AppBarEdge::Bottom, 72);
        let overlap = a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
        assert!(!overlap);
        // 每个保留区都完整位于各自的显示器内
        assert!(a.left >= PRIMARY.left && a.right <= PRIMARY.right && a.bottom <= PRIMARY.bottom);
        assert!(b.left >= LEFT_2K.left && b.right <= LEFT_2K.right && b.bottom <= LEFT_2K.bottom);
    }

    #[test]
    fn appbar_thickness_is_clamped() {
        let r = compute_appbar_rect(PRIMARY, AppBarEdge::Bottom, 99_999);
        assert_eq!(r, PRIMARY);
        let r = compute_appbar_rect(PRIMARY, AppBarEdge::Left, -5);
        assert_eq!(r.width(), 0);
    }

    #[test]
    fn cover_detection() {
        assert!(covers_monitor(PRIMARY, PRIMARY));
        // 比显示器略大（无边框全屏常见的溢出）
        assert!(covers_monitor(ScreenRect::new(-1, -1, 1921, 1081), PRIMARY));
        // 只覆盖工作区（有任务栏时的最大化）不算全屏
        assert!(!covers_monitor(ScreenRect::new(0, 0, 1920, 1032), PRIMARY));
        // 在副屏上的窗口不覆盖主屏
        assert!(!covers_monitor(LEFT_2K, PRIMARY));
        assert!(covers_monitor(LEFT_2K, LEFT_2K));
    }

    fn sr(l: i32, t: i32, r: i32, b: i32) -> ScreenRect {
        ScreenRect::new(l, t, r, b)
    }

    #[test]
    fn reservation_helpers() {
        let mon = sr(0, 0, 3840, 2160);
        let work = sr(0, 0, 3840, 2088); // 底部 72
        assert_eq!(reserved_on_edge(mon, work, AppBarEdge::Bottom), 72);
        assert_eq!(reserved_on_edge(mon, work, AppBarEdge::Top), 0);
        assert_eq!(
            work_area_with_reservation(mon, work, AppBarEdge::Top, 50),
            sr(0, 50, 3840, 2088)
        );
        assert_eq!(
            work_area_with_reservation(mon, work, AppBarEdge::Bottom, 0),
            sr(0, 0, 3840, 2160)
        );
        // 负坐标显示器
        let mon2 = sr(-2560, 0, 0, 1440);
        assert_eq!(
            work_area_with_reservation(mon2, mon2, AppBarEdge::Left, 40),
            sr(-2520, 0, 0, 1440)
        );
        assert_eq!(
            work_area_with_reservation(mon2, mon2, AppBarEdge::Right, 40),
            sr(-2560, 0, -40, 1440)
        );
        // 不会塌陷
        assert!(work_area_with_reservation(mon, mon, AppBarEdge::Bottom, 99999).height() >= 1);
    }

    #[test]
    fn native_strip_detection() {
        let mon = sr(0, 0, 3840, 2160);
        assert_eq!(
            native_strip_of(mon, sr(0, 2088, 3840, 2160)),
            Some((AppBarEdge::Bottom, 72))
        );
        assert_eq!(
            native_strip_of(mon, sr(0, 0, 3840, 72)),
            Some((AppBarEdge::Top, 72))
        );
        assert_eq!(
            native_strip_of(mon, sr(0, 0, 100, 2160)),
            Some((AppBarEdge::Left, 100))
        );
        assert_eq!(
            native_strip_of(mon, sr(3740, 0, 3840, 2160)),
            Some((AppBarEdge::Right, 100))
        );
        // 自动隐藏时滑出屏幕 / 浮动任务栏 / 过厚：都不是"贴边的条"
        assert_eq!(native_strip_of(mon, sr(0, 2158, 3840, 2230)), None);
        assert_eq!(native_strip_of(mon, sr(400, 2060, 3440, 2140)), None);
        assert_eq!(native_strip_of(mon, sr(0, 500, 3840, 2160)), None);
    }

    #[test]
    fn maximized_window_follows_work_area() {
        let old = sr(0, 0, 3840, 2160);
        let new = sr(0, 0, 3840, 2088);
        // 实测的最大化窗口矩形：比工作区每边多 11 个像素的不可见边框
        let win = sr(-11, -11, 3851, 2171);
        assert_eq!(
            maximized_target(old, new, win),
            Some(sr(-11, -11, 3851, 2099))
        );
        // 放大：从缩小的状态长回去（之前用 FRAMECHANGED 做不到的一半）
        assert_eq!(
            maximized_target(new, old, sr(-11, -11, 3851, 2099)),
            Some(win)
        );
        // 不是最大化在旧工作区上的窗口（普通窗口、别的显示器上的窗口）：不动
        assert_eq!(maximized_target(old, new, sr(300, 200, 1500, 900)), None);
        assert_eq!(maximized_target(old, new, sr(3840, 0, 7680, 2160)), None);
        // 工作区没变：没有需要做的
        assert_eq!(maximized_target(old, old, win), None);
        // 偏移为 0 的最大化窗口（有些程序没有隐藏边框）也能跟随
        assert_eq!(maximized_target(old, new, old), Some(new));
        // 只改了一条边（别的程序占用了右侧）：窗口随之变窄
        assert_eq!(
            maximized_target(old, sr(0, 0, 3740, 2160), win),
            Some(sr(-11, -11, 3751, 2171))
        );
    }

    #[test]
    fn native_repair_tops_up_only_the_missing_reservation() {
        let mon = sr(1920, 0, 3840, 1200);
        // 实测的损坏状态：副任务栏（40px）可见，工作区却没有它的预留
        let broken = sr(1920, 0, 3840, 1200);
        assert_eq!(
            plan_native_repair(mon, broken, AppBarEdge::Bottom, 40),
            Some(sr(1920, 0, 3840, 1160))
        );
        // 已经有足够的预留：不动（含 ±2 的容差）
        assert_eq!(
            plan_native_repair(mon, sr(1920, 0, 3840, 1160), AppBarEdge::Bottom, 40),
            None
        );
        assert_eq!(
            plan_native_repair(mon, sr(1920, 0, 3840, 1159), AppBarEdge::Bottom, 40),
            None
        );
        // 别的程序占得更多：不动，也不缩小
        assert_eq!(
            plan_native_repair(mon, sr(1920, 0, 3840, 1100), AppBarEdge::Bottom, 40),
            None
        );
        // 其他边的预留保持不变（右侧别的程序占了 100）
        assert_eq!(
            plan_native_repair(mon, sr(1920, 0, 3740, 1200), AppBarEdge::Bottom, 40),
            Some(sr(1920, 0, 3740, 1160))
        );
        // 上边、左边同理
        assert_eq!(
            plan_native_repair(mon, broken, AppBarEdge::Top, 40),
            Some(sr(1920, 40, 3840, 1200))
        );
        assert_eq!(
            plan_native_repair(mon, broken, AppBarEdge::Left, 60),
            Some(sr(1980, 0, 3840, 1200))
        );
        // 不合理的厚度（0、负数、超过显示器的一半）：不动，不能因为一个怪值把工作区弄塌
        assert_eq!(plan_native_repair(mon, broken, AppBarEdge::Bottom, 0), None);
        assert_eq!(
            plan_native_repair(mon, broken, AppBarEdge::Bottom, -5),
            None
        );
        assert_eq!(
            plan_native_repair(mon, broken, AppBarEdge::Bottom, 900),
            None
        );
        // 恰在一半以内才算合理：高 1200 的屏，底部 600 可以，601 不行；左右栏看的是宽度（1920 的一半是 960）
        assert!(plan_native_repair(mon, broken, AppBarEdge::Bottom, 600).is_some());
        assert_eq!(
            plan_native_repair(mon, broken, AppBarEdge::Bottom, 601),
            None
        );
        assert!(plan_native_repair(mon, broken, AppBarEdge::Left, 900).is_some());
        assert_eq!(plan_native_repair(mon, broken, AppBarEdge::Left, 961), None);
    }

    #[test]
    fn edits_diff_and_undo_only_touch_our_edges() {
        let mon = sr(0, 0, 3840, 2160);
        let before = sr(0, 0, 3840, 2160);
        let ours = sr(0, 0, 3840, 2088); // 我们预留了底部 72
        let edits = diff_edits(mon, before, ours);
        assert_eq!(
            edits,
            vec![EdgeEdit {
                edge: AppBarEdge::Bottom,
                old: 0,
                new: 72
            }]
        );
        // 直接撤销：回到原样
        assert_eq!(undo_edits(mon, ours, &edits), before);
        // 别的程序之后占用了右侧 100：撤销时右侧保留，只撤销我们的底部
        let with_other = sr(0, 0, 3740, 2088);
        assert_eq!(undo_edits(mon, with_other, &edits), sr(0, 0, 3740, 2160));
        // 别的程序把底部改成了别的值（100）：那条边已经不归我们，不动
        let taken_over = sr(0, 0, 3840, 2060);
        assert_eq!(undo_edits(mon, taken_over, &edits), taken_over);
        // 释放死区 + 预留顶部：两条边的改动都要能撤销
        let base = sr(0, 0, 3840, 2088); // 原生任务栏底部 72
        let now = sr(0, 72, 3840, 2160);
        let e2 = diff_edits(mon, base, now);
        assert_eq!(e2.len(), 2);
        assert_eq!(undo_edits(mon, now, &e2), base);
        // 没有改动
        assert!(diff_edits(mon, base, base).is_empty());
        assert_eq!(undo_edits(mon, base, &[]), base);
    }

    #[test]
    fn replace_plan_cases() {
        let mon = sr(0, 0, 3840, 2160);
        let thick = 72;
        // 1) 原生任务栏在底部、自绘条也在底部：直接沿用原生预留，不改工作区
        let base = sr(0, 0, 3840, 2088);
        let p = plan_replace_work_area(
            mon,
            base,
            AppBarEdge::Bottom,
            thick,
            Some((AppBarEdge::Bottom, 72)),
        );
        assert_eq!(p.new_work_area, None);
        assert_eq!(p.strip, sr(0, 2088, 3840, 2160));
        // 2) 原生任务栏自动隐藏（没有预留）：我们自己预留
        let p = plan_replace_work_area(mon, mon, AppBarEdge::Bottom, thick, None);
        assert_eq!(p.new_work_area, Some(sr(0, 0, 3840, 2088)));
        assert_eq!(p.strip, sr(0, 2088, 3840, 2160));
        // 3) 原生在底部，自绘条在顶部：预留顶部，并释放底部死区
        let p = plan_replace_work_area(
            mon,
            base,
            AppBarEdge::Top,
            thick,
            Some((AppBarEdge::Bottom, 72)),
        );
        assert_eq!(p.new_work_area, Some(sr(0, 72, 3840, 2160)));
        assert_eq!(p.strip, sr(0, 0, 3840, 72));
        // 4) 底部的预留厚度对不上原生任务栏（别的 AppBar 的）：不释放
        let other = sr(0, 0, 3840, 2060); // 100 厚，原生是 72
        let p = plan_replace_work_area(
            mon,
            other,
            AppBarEdge::Top,
            thick,
            Some((AppBarEdge::Bottom, 72)),
        );
        assert_eq!(p.new_work_area, Some(sr(0, 72, 3840, 2060)));
        // 5) 其他程序占用了右侧：保留它，只改我们这一边
        let with_other = sr(0, 0, 3740, 2160);
        let p = plan_replace_work_area(mon, with_other, AppBarEdge::Bottom, thick, None);
        assert_eq!(p.new_work_area, Some(sr(0, 0, 3740, 2088)));
        // 6) 幂等：把规划结果当作"现状"再规划，不再需要改动
        let again = plan_replace_work_area(
            mon,
            p.new_work_area.unwrap(),
            AppBarEdge::Bottom,
            thick,
            None,
        );
        assert_eq!(again.new_work_area, None);
    }
    #[test]
    fn quns_classification() {
        // 1 = NOT_PRESENT, 2 = BUSY, 3 = D3D_FULL_SCREEN, 4 = PRESENTATION_MODE,
        // 5 = ACCEPTS_NOTIFICATIONS, 6 = QUIET_TIME, 7 = APP
        for (s, want) in [
            (0, false),
            (1, false),
            (2, true),
            (3, true),
            (4, true),
            (5, false),
            (6, false),
            (7, false),
            (99, false),
        ] {
            assert_eq!(quns_state_is_fullscreen(s), want, "state {s}");
        }
    }

    #[test]
    fn monitor_diff() {
        let (added, removed, kept) = diff_monitor_ids(&[1, 2], &[2, 3]);
        assert_eq!(added, vec![3]);
        assert_eq!(removed, vec![1]);
        assert_eq!(kept, vec![2]);
        let (a, r, k) = diff_monitor_ids(&[], &[7]);
        assert_eq!((a, r, k), (vec![7], vec![], vec![]));
    }

    #[test]
    fn enumerate_real_monitors_is_sane() {
        let mons = enumerate_monitors().expect("枚举显示器不应失败");
        if mons.is_empty() {
            // 没有显示器的环境（无头的 CI 机器、远程会话的特殊状态）：没有可检查的东西，不算失败
            eprintln!("没有任何显示器，跳过");
            return;
        }
        assert!(mons[0].is_primary, "主屏应排在最前");
        assert_eq!(mons.iter().filter(|m| m.is_primary).count(), 1);
        for m in &mons {
            assert!(m.rect.width() > 0 && m.rect.height() > 0);
            assert!(m.dpi >= 96);
            assert!(!m.device_name.is_empty());
        }
    }
}
