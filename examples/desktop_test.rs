//! V0.4 桌面层实测：WorkerW 分离、桌面图标显隐、把一个测试窗口挂到 WorkerW 层。
//! 会短暂（约 2 秒）隐藏桌面图标并在桌面背景层显示一个纯色矩形，结束后全部恢复。

use std::time::Duration;
use win_desk_kit::desktop::*;
use win_desk_kit::guard::ShellGuard;
use win_desk_kit::win32_utils::{get_window_class, hwnd_to_usize, usize_to_hwnd};
use windows::core::{w, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, FillRect, GetDC, ReleaseDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

fn dump_tree(parent: HWND, depth: usize) {
    unsafe extern "system" fn proc(h: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        v.push(h);
        BOOL(1)
    }
    let mut kids: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(
            Some(parent),
            Some(proc),
            LPARAM(&mut kids as *mut _ as isize),
        );
    }
    // EnumChildWindows 递归返回全部后代；这里只打印直接子窗口
    for k in kids {
        let p = unsafe { GetParent(k).unwrap_or_default() };
        if p.0 == parent.0 {
            println!(
                "{}- {:#x} {:?} visible={}",
                "  ".repeat(depth),
                hwnd_to_usize(k),
                get_window_class(k),
                unsafe { IsWindowVisible(k).as_bool() }
            );
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            FillRect(
                hdc,
                &rc,
                CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00_C0_70_20)),
            );
            let _ = EndPaint(hwnd, &ps);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};

#[path = "common/mod.rs"]
mod common;

fn main() {
    common::refuse_if_fullscreen_app();
    let _guard = ShellGuard::new(true); // 任何异常都会恢复桌面图标
    if std::env::args().any(|a| a == "dpi") {
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
                windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
            );
        }
    }

    let progman = unsafe { FindWindowW(w!("Progman"), None).unwrap_or_default() };
    println!("Progman = {:#x}", hwnd_to_usize(progman));
    println!("[before] Progman children:");
    dump_tree(progman, 1);

    println!("\n== ensure_worker_w_canvas ==");
    match ensure_worker_w_canvas() {
        Ok(h) => {
            println!("{h:#?}");
            println!(
                "worker_w class={:?}, def_view class={:?}",
                get_window_class(usize_to_hwnd(h.worker_w_hwnd)),
                get_window_class(usize_to_hwnd(h.def_view_hwnd))
            );
            println!("[after] Progman children:");
            dump_tree(progman, 1);
            println!(
                "worker_w parent = {:#x}",
                hwnd_to_usize(unsafe {
                    GetParent(usize_to_hwnd(h.worker_w_hwnd)).unwrap_or_default()
                })
            );
        }
        Err(e) => println!("FAILED: {e}"),
    }

    println!("\n== hide desktop icons for 1.5s ==");
    let dv = ensure_worker_w_canvas()
        .map(|h| usize_to_hwnd(h.def_view_hwnd))
        .unwrap();
    match set_native_desktop_icons_visible(false) {
        Ok(ev) => println!("{ev:?}"),
        Err(e) => println!("hide FAILED: {e}"),
    }
    println!("DefView visible while hidden = {}", unsafe {
        IsWindowVisible(dv).as_bool()
    });
    std::thread::sleep(Duration::from_millis(1500));
    match set_native_desktop_icons_visible(true) {
        Ok(ev) => println!("{ev:?} (restored)"),
        Err(e) => println!("show FAILED: {e}"),
    }
    println!("DefView visible after restore = {}", unsafe {
        IsWindowVisible(dv).as_bool()
    });

    println!("\n== attach test window to WorkerW for 2.5s ==");
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("WdkDesktopTest");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let win = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("wdk desktop test"),
            WS_POPUP | WS_VISIBLE,
            100,
            100,
            420,
            260,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        match attach_to_desktop_layer(hwnd_to_usize(win)) {
            Ok(mode) => println!("attach mode: {mode:?}"),
            Err(e) => println!("attach FAILED: {e}"),
        }
        let _ = ShowWindow(win, SW_SHOW);
        let _ = InvalidateRect(Some(win), None, true);
        let _ = GetDC(Some(win)).0.is_null();
        let mut msg = MSG::default();
        let end = std::time::Instant::now() + Duration::from_millis(2500);
        while std::time::Instant::now() < end {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        println!(
            "test window: visible={} parent={:#x} parent_class={:?}",
            IsWindowVisible(win).as_bool(),
            hwnd_to_usize(GetParent(win).unwrap_or_default()),
            get_window_class(GetParent(win).unwrap_or_default())
        );
        let _ = DestroyWindow(win);
        let _ = ReleaseDC(None, GetDC(None));
    }
    ShellGuard::emergency_restore_all();
    println!("\ndone, desktop restored");
}
