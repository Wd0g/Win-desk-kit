//! 单显示器实测：AppBar 工作区预留、全屏退避通知、显示器变化重同步（用消息模拟）。
//! 会短暂把你的屏幕底部预留 48 DIP（窗口最大化区域会缩小），结束后恢复。

use std::time::{Duration, Instant};
use win_desk_kit::monitor::enumerate_monitors;
use win_desk_kit::prelude::*;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

unsafe extern "system" fn wnd_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn pump_for(d: Duration) {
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

fn collect(rx: &std::sync::mpsc::Receiver<ShellEvent>) -> Vec<ShellEvent> {
    let mut v = Vec::new();
    while let Ok(e) = rx.try_recv() {
        v.push(e);
    }
    v
}

fn show(label: &str, evs: &[ShellEvent]) {
    println!("{label}: {} event(s)", evs.len());
    for e in evs {
        match e {
            ShellEvent::Taskbar(TaskbarEvent::WorkAreaChanged {
                monitor_id,
                edge,
                allocated_rect,
            }) => {
                println!("   WorkAreaChanged monitor={monitor_id:#x} edge={edge:?} rect={allocated_rect:?}")
            }
            ShellEvent::Taskbar(TaskbarEvent::MonitorsChanged(m)) => {
                println!("   MonitorsChanged ({} monitor(s))", m.len())
            }
            ShellEvent::EnvGuard(e) => println!("   {e:?}"),
            _ => {}
        }
    }
}

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let before = enumerate_monitors()?;
    println!("monitors before: {:#?}", before);
    let m = &before[0];

    let config = ShellConfig::builder()
        .mode(ShellMode::Enhance)
        .enable_appbar(true)
        .appbar_edge(AppBarEdge::Bottom)
        .appbar_thickness(48)
        .watchdog(true)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    std::thread::sleep(Duration::from_millis(1200));
    show("[startup]", &collect(&rx));

    let during = enumerate_monitors()?;
    let dpi_px = win_desk_kit::monitor::dip_to_px(48, m.dpi);
    println!(
        "work area bottom: before={} during={} (expected reduced by {} px)",
        m.work_area.bottom, during[0].work_area.bottom, dpi_px
    );

    // 模拟显示器变化消息：不应产生多余事件或崩溃
    unsafe {
        let _ = PostMessageW(
            Some(windows::Win32::Foundation::HWND(host.host_hwnd() as *mut _)),
            0x007E,
            WPARAM(32),
            LPARAM(0),
        );
    }
    std::thread::sleep(Duration::from_millis(600));
    show("[after simulated WM_DISPLAYCHANGE]", &collect(&rx));

    // 全屏窗口 -> 期望收到 FullscreenAppChanged
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("WdkFullscreenTest");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let win = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("fullscreen test"),
            WS_POPUP | WS_VISIBLE,
            m.rect.left,
            m.rect.top,
            m.rect.width(),
            m.rect.height(),
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        let _ = SetForegroundWindow(win);
        pump_for(Duration::from_millis(2500));
        show("[while fullscreen window is up]", &collect(&rx));
        let _ = DestroyWindow(win);
        pump_for(Duration::from_millis(1500));
        show("[after fullscreen window closed]", &collect(&rx));
    }

    host.shutdown();
    std::thread::sleep(Duration::from_millis(500));
    let after = enumerate_monitors()?;
    println!(
        "work area bottom after shutdown: {} (originally {})",
        after[0].work_area.bottom, m.work_area.bottom
    );
    Ok(())
}
