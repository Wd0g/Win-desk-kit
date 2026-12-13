//! DWM 缩略图实测：把 regedit 的实时缩略图挂到我们自己的窗口上，采样屏幕像素确认确实画出来了。

use std::time::{Duration, Instant};
use win_desk_kit::config::ScreenRect;
use win_desk_kit::taskbar::{enumerate_taskbar_windows, DwmThumbnailPreview};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, EndPaint, FillRect, GetDC, GetPixel, ReleaseDC, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn wnd_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_PAINT {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(h, &mut ps);
            let mut rc = windows::Win32::Foundation::RECT::default();
            let _ = GetClientRect(h, &mut rc);
            FillRect(
                hdc,
                &rc,
                CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00_20_20_20)),
            );
            let _ = EndPaint(h, &ps);
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// 离开作用域（含提前返回）时结束并回收子进程
struct KillOnDrop(std::process::Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn pump(d: Duration) {
    let end = Instant::now() + d;
    let mut msg = MSG::default();
    while Instant::now() < end {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// 在屏幕矩形内按网格采样，返回不同颜色的数量
fn distinct_colors(x0: i32, y0: i32, w: i32, h: i32) -> usize {
    use std::collections::HashSet;
    let mut set = HashSet::new();
    unsafe {
        let dc = GetDC(None);
        for gy in 0..24 {
            for gx in 0..32 {
                let c = GetPixel(dc, x0 + gx * w / 32, y0 + gy * h / 24);
                set.insert(c.0);
            }
        }
        ReleaseDC(None, dc);
    }
    set.len()
}

#[path = "common/mod.rs"]
mod common;

fn main() {
    common::refuse_if_fullscreen_app();
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let _source_app = KillOnDrop(
        std::process::Command::new("charmap.exe")
            .spawn()
            .expect("charmap"),
    );
    std::thread::sleep(Duration::from_secs(3));
    let wins = enumerate_taskbar_windows(false).unwrap();
    let Some(src) = wins.iter().find(|w| w.title.contains("字符映射表")) else {
        println!("[FAIL] 找不到字符映射表窗口");
        return;
    };
    // 把源窗口放到屏幕右侧、保证可见且不被缩略图目标窗口盖住
    unsafe {
        let _ = SetWindowPos(
            HWND(src.hwnd as *mut _),
            None,
            1200,
            300,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_SHOWWINDOW,
        );
    }
    std::thread::sleep(Duration::from_millis(800));
    println!(
        "source: hwnd={:#x} title={:?} rect={:?}",
        src.hwnd, src.title, src.rect
    );

    let (px, py, pw, ph) = (200, 200, 640, 400);
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("WdkThumbDest");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let dest = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class,
            w!("thumb dest"),
            WS_POPUP | WS_VISIBLE,
            px,
            py,
            pw,
            ph,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        pump(Duration::from_millis(600));
        let before = distinct_colors(px, py, pw, ph);
        println!("before thumbnail: distinct colors in dest area = {before}");

        let thumb = DwmThumbnailPreview::register(dest.0 as usize, src.hwnd);
        match &thumb {
            Ok(t) => {
                let (sw, sh) = t.query_source_size().unwrap_or((0, 0));
                println!(
                    "[{}] DwmRegisterThumbnail ok, source size = {sw}x{sh}",
                    if sw > 0 && sh > 0 { "PASS" } else { "FAIL" }
                );
                t.update_viewport(ScreenRect::new(0, 0, pw, ph), 255, true, false)
                    .unwrap();
            }
            Err(e) => println!("[FAIL] register failed: {e}"),
        }
        pump(Duration::from_millis(
            if std::env::var_os("THUMB_HOLD").is_some() {
                6000
            } else {
                1200
            },
        ));
        let during = distinct_colors(px, py, pw, ph);
        println!(
            "[{}] with thumbnail: distinct colors = {during} (before {before})",
            if during >= before + 2 { "PASS" } else { "FAIL" }
        );

        // 不可见时应当消失
        if let Ok(t) = &thumb {
            t.update_viewport(ScreenRect::new(0, 0, pw, ph), 255, false, false)
                .unwrap();
            pump(Duration::from_millis(800));
            let hidden = distinct_colors(px, py, pw, ph);
            println!(
                "[{}] visible=false -> distinct colors = {hidden}",
                if hidden <= before + 1 { "PASS" } else { "FAIL" }
            );
        }
        drop(thumb); // Drop 注销缩略图
        let _ = DestroyWindow(dest);
    }
}
