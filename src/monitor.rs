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
        AppBarEdge::Top => ScreenRect::new(monitor.left, monitor.top, monitor.right, monitor.top + t),
        AppBarEdge::Bottom => {
            ScreenRect::new(monitor.left, monitor.bottom - t, monitor.right, monitor.bottom)
        }
        AppBarEdge::Left => ScreenRect::new(monitor.left, monitor.top, monitor.left + t, monitor.bottom),
        AppBarEdge::Right => {
            ScreenRect::new(monitor.right - t, monitor.top, monitor.right, monitor.bottom)
        }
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
    const PRIMARY: ScreenRect = ScreenRect { left: 0, top: 0, right: 1920, bottom: 1080 };
    const LEFT_2K: ScreenRect = ScreenRect { left: -2560, top: -200, right: 0, bottom: 1240 };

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

    #[test]
    fn quns_classification() {
        // 1 = NOT_PRESENT, 2 = BUSY, 3 = D3D_FULL_SCREEN, 4 = PRESENTATION_MODE,
        // 5 = ACCEPTS_NOTIFICATIONS, 6 = QUIET_TIME, 7 = APP
        for (s, want) in [(0, false), (1, false), (2, true), (3, true), (4, true), (5, false), (6, false), (7, false), (99, false)] {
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
        assert!(!mons.is_empty());
        assert!(mons[0].is_primary, "主屏应排在最前");
        assert_eq!(mons.iter().filter(|m| m.is_primary).count(), 1);
        for m in &mons {
            assert!(m.rect.width() > 0 && m.rect.height() > 0);
            assert!(m.dpi >= 96);
            assert!(!m.device_name.is_empty());
        }
    }
}

