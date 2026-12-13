//! 探针：最小化的 SHAppBarMessage(ABM_NEW) 在本系统上是否可用（权限、窗口样式、回调消息等不同组合）。
use std::mem::size_of;
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn wp(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn try_new(label: &str, ex: WINDOW_EX_STYLE, style: WINDOW_STYLE, cb: u32) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("AbmProbe");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wp),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let h = CreateWindowExW(
            ex,
            class,
            w!("probe"),
            style,
            0,
            1800,
            400,
            72,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: h,
            uCallbackMessage: cb,
            ..Default::default()
        };
        let r = SHAppBarMessage(ABM_NEW, &mut abd);
        println!("{label}: ABM_NEW -> {r} (lasterr={:?})", GetLastError());
        if r != 0 {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
        let _ = DestroyWindow(h);
    }
}

fn main() {
    let tray = unsafe { FindWindowW(w!("Shell_TrayWnd"), None).unwrap_or_default() };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(tray, Some(&mut pid)) };
    println!("Shell_TrayWnd={:#x} owner pid={}", tray.0 as usize, pid);
    let cb = WM_USER + 0x101;
    try_new(
        "A visible popup, callback",
        WINDOW_EX_STYLE(0),
        WS_POPUP | WS_VISIBLE,
        cb,
    );
    try_new(
        "B hidden toolwindow topmost, callback",
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        WS_POPUP,
        cb,
    );
    try_new(
        "C visible, callback=0",
        WINDOW_EX_STYLE(0),
        WS_POPUP | WS_VISIBLE,
        0,
    );
    try_new(
        "D overlapped visible, callback",
        WINDOW_EX_STYLE(0),
        WS_OVERLAPPEDWINDOW | WS_VISIBLE,
        cb,
    );
}
