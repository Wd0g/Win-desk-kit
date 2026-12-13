//! 一个"第三方 AppBar 程序"：用真实的 `SHAppBarMessage` 注册、查询位置、提交位置，并打印收到的回调。
//!
//! 用来验证 Replace 模式下宿主是否像 explorer 一样响应 AppBar 协议（见 `examples/appbar_host_test.rs`），
//! 也可以单独对着真实的 explorer 运行，对照"真实系统的行为应该是什么"。
//!
//! 用法：`appbar_client [--edge top|bottom|left|right] [--size 像素] [--secs 秒] [--no-remove] [--label 名字] [--try-autohide] [--monitor N] [--native-class]`
//! （`--native-class`：窗口类名用 `Shell_SecondaryTrayWnd`，冒充 explorer 自己的副任务栏；窗口会像真的任务栏一样移到它提交的位置。
//! `--offscreen`：与 `--native-class` 合用，窗口被移到屏幕外——模拟任务栏设为"自动隐藏"时平时滑出屏幕、矩形不贴边的状态）
//! （`--monitor N`：停靠在第 N 块显示器上，按从左到右排序，0 起；默认主显示器）
//!
//! 输出（每行一个事件，供测试程序解析）：
//! - `NEW ok=<bool>`、`QUERYPOS in=(l,t,r,b) out=(l,t,r,b) ret=<n>`、`SETPOS in=... out=... ret=<n>`
//! - `GETSTATE ret=<n>`、`GETTASKBARPOS ret=<n> edge=<n> rc=(...)`
//! - `CB ABN_POSCHANGED` 等回调
//! - `REMOVE ret=<n>`

use std::mem::size_of;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CALLBACK_MSG: u32 = WM_USER + 0x2A5;

unsafe extern "system" fn wnd_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == CALLBACK_MSG {
        let name = match w.0 as u32 {
            ABN_STATECHANGE => "ABN_STATECHANGE",
            ABN_POSCHANGED => "ABN_POSCHANGED",
            ABN_FULLSCREENAPP => "ABN_FULLSCREENAPP",
            ABN_WINDOWARRANGE => "ABN_WINDOWARRANGE",
            _ => "ABN_?",
        };
        println!("CB {name} lparam={}", l.0);
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn rc_str(r: &RECT) -> String {
    format!("({},{},{},{})", r.left, r.top, r.right, r.bottom)
}

fn main() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let edge_name = arg("--edge").unwrap_or_else(|| "right".into());
    let size: i32 = arg("--size").and_then(|s| s.parse().ok()).unwrap_or(100);
    let secs: u64 = arg("--secs").and_then(|s| s.parse().ok()).unwrap_or(3);
    let no_remove = args.iter().any(|a| a == "--no-remove");
    let native_class = args.iter().any(|a| a == "--native-class");
    let offscreen = args.iter().any(|a| a == "--offscreen");
    let label = arg("--label").unwrap_or_else(|| "client".into());
    let edge = match edge_name.as_str() {
        "top" => ABE_TOP,
        "bottom" => ABE_BOTTOM,
        "left" => ABE_LEFT,
        _ => ABE_RIGHT,
    };

    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = if native_class {
            w!("Shell_SecondaryTrayWnd")
        } else {
            w!("WdkAppBarClient")
        };
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class,
            w!("appbar client"),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            10,
            10,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();

        // 目标显示器矩形：默认主显示器；`--monitor N` 时取按从左到右排序的第 N 块
        let m = match arg("--monitor").and_then(|s| s.parse::<usize>().ok()) {
            Some(n) => {
                let mut rects: Vec<RECT> = Vec::new();
                unsafe extern "system" fn cb(
                    _: windows::Win32::Graphics::Gdi::HMONITOR,
                    _: windows::Win32::Graphics::Gdi::HDC,
                    r: *mut RECT,
                    lp: LPARAM,
                ) -> windows::core::BOOL {
                    unsafe { (*(lp.0 as *mut Vec<RECT>)).push(*r) };
                    windows::core::BOOL(1)
                }
                let _ = windows::Win32::Graphics::Gdi::EnumDisplayMonitors(
                    None,
                    None,
                    Some(cb),
                    LPARAM(&mut rects as *mut _ as isize),
                );
                rects.sort_by_key(|r| r.left);
                match rects.get(n) {
                    Some(r) => *r,
                    None => {
                        println!("{label} NO_SUCH_MONITOR index={n} count={}", rects.len());
                        return;
                    }
                }
            }
            None => {
                let mon = MonitorFromPoint(
                    windows::Win32::Foundation::POINT { x: 0, y: 0 },
                    MONITOR_DEFAULTTOPRIMARY,
                );
                let mut mi = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                let _ = GetMonitorInfoW(mon, &mut mi);
                mi.rcMonitor
            }
        };
        println!("{label} MONITOR rc={}", rc_str(&m));

        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: hwnd,
            uCallbackMessage: CALLBACK_MSG,
            ..Default::default()
        };

        let r = SHAppBarMessage(ABM_NEW, &mut abd);
        println!("{label} NEW ok={}", r != 0);

        let st = SHAppBarMessage(ABM_GETSTATE, &mut abd);
        println!("{label} GETSTATE ret={st}");
        // 注意：对真实 explorer 这条会真的把任务栏设为自动隐藏，所以默认不发，需要显式 --try-autohide
        if args.iter().any(|a| a == "--try-autohide") {
            let mut ah = APPBARDATA {
                cbSize: size_of::<APPBARDATA>() as u32,
                hWnd: hwnd,
                uEdge: ABE_BOTTOM,
                lParam: LPARAM(1),
                ..Default::default()
            };
            let r = SHAppBarMessage(ABM_SETAUTOHIDEBAR, &mut ah);
            println!("{label} SETAUTOHIDEBAR ret={r}");
        }
        let mut tb = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: hwnd,
            ..Default::default()
        };
        let r = SHAppBarMessage(ABM_GETTASKBARPOS, &mut tb);
        println!(
            "{label} GETTASKBARPOS ret={r} edge={} rc={}",
            tb.uEdge,
            rc_str(&tb.rc)
        );

        // 想要的位置：贴着显示器 `edge` 一侧，厚度 size
        abd.uEdge = edge;
        abd.rc = match edge {
            ABE_TOP => RECT {
                left: m.left,
                top: m.top,
                right: m.right,
                bottom: m.top + size,
            },
            ABE_BOTTOM => RECT {
                left: m.left,
                top: m.bottom - size,
                right: m.right,
                bottom: m.bottom,
            },
            ABE_LEFT => RECT {
                left: m.left,
                top: m.top,
                right: m.left + size,
                bottom: m.bottom,
            },
            _ => RECT {
                left: m.right - size,
                top: m.top,
                right: m.right,
                bottom: m.bottom,
            },
        };
        let want = abd.rc;
        let r = SHAppBarMessage(ABM_QUERYPOS, &mut abd);
        println!(
            "{label} QUERYPOS in={} out={} ret={r}",
            rc_str(&want),
            rc_str(&abd.rc)
        );

        // 标准做法：根据 QUERYPOS 调整后的矩形，保持厚度不变
        match edge {
            ABE_TOP => abd.rc.bottom = abd.rc.top + size,
            ABE_BOTTOM => abd.rc.top = abd.rc.bottom - size,
            ABE_LEFT => abd.rc.right = abd.rc.left + size,
            _ => abd.rc.left = abd.rc.right - size,
        }
        let before_set = abd.rc;
        let r = SHAppBarMessage(ABM_SETPOS, &mut abd);
        println!(
            "{label} SETPOS in={} out={} ret={r}",
            rc_str(&before_set),
            rc_str(&abd.rc)
        );
        let dx = if native_class && offscreen { 20000 } else { 0 };
        let _ = MoveWindow(
            hwnd,
            abd.rc.left + dx,
            abd.rc.top,
            abd.rc.right - abd.rc.left,
            abd.rc.bottom - abd.rc.top,
            true,
        );
        println!("{label} FINAL rc={}", rc_str(&abd.rc));

        // 等待并打印回调
        let end = Instant::now() + Duration::from_secs(secs);
        let mut msg = MSG::default();
        while Instant::now() < end {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        if no_remove {
            println!("{label} (不注销，直接退出)");
        } else {
            let r = SHAppBarMessage(ABM_REMOVE, &mut abd);
            println!("{label} REMOVE ret={r}");
        }
        let _ = DestroyWindow(hwnd);
    }
}
