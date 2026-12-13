//! explorer.exe 重启自愈实测。会真的结束 explorer 进程（系统通常会自动重启它），桌面会闪一下。
//!
//! 流程：Replace 模式隐藏原生任务栏 -> 记录托盘图标数 -> taskkill explorer ->
//! 25 秒内每 500ms 采样（原生 Shell_TrayWnd 数量/可见性、托盘图标数）并打印事件 -> 汇总。

use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;
use win_desk_kit::win32_utils::get_window_class;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};

fn native_trays() -> Vec<(HWND, bool)> {
    unsafe extern "system" fn proc(h: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<(HWND, bool)>) };
        if get_window_class(h) == "Shell_TrayWnd" {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            if pid != std::process::id() {
                v.push((h, unsafe { IsWindowVisible(h).as_bool() }));
            }
        }
        BOOL(1)
    }
    let mut v = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    let config = ShellConfig::builder()
        .mode(ShellMode::Replace)
        .intercept_native_menu(false)
        .watchdog(true)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    std::thread::sleep(Duration::from_millis(3500));
    while rx.try_recv().is_ok() {}
    let before_icons = host.list_tray_icons().len();
    let before = native_trays();
    println!(
        "[before] native trays={:?} tray icons={before_icons}",
        before.iter().map(|t| t.1).collect::<Vec<_>>()
    );

    let simulate = std::env::args().any(|a| a == "--simulate");
    let t0 = Instant::now();
    if simulate {
        // 不杀 explorer：只把原生任务栏强行显示出来，测量被重新隐藏所需时间
        println!("[test] simulate: re-showing native taskbar");
        for (h, _) in native_trays() {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                    h,
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
                );
            }
        }
        let shown_at = Instant::now();
        while native_trays().iter().any(|t| t.1) && shown_at.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(50));
        }
        println!(
            "[test] hidden again after {:.2}s (visible now = {})",
            shown_at.elapsed().as_secs_f32(),
            native_trays().iter().any(|t| t.1)
        );
        host.shutdown();
        return Ok(());
    }
    println!("[test] killing explorer.exe ...");
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/IM", "explorer.exe"])
        .output();

    let mut last = String::new();
    let mut started_manually = false;
    let mut healed_events = 0;
    let end = Instant::now() + Duration::from_secs(40);
    while Instant::now() < end {
        while let Ok(ev) = rx.try_recv() {
            match ev {
                ShellEvent::EnvGuard(EnvGuardEvent::ExplorerRestartSelfHealed) => {
                    healed_events += 1;
                    println!(
                        "[{:>5.1}s] event: ExplorerRestartSelfHealed",
                        t0.elapsed().as_secs_f32()
                    );
                }
                ShellEvent::Tray(TrayEvent::IconAdded(i)) => {
                    println!(
                        "[{:>5.1}s] event: tray IconAdded {:?}",
                        t0.elapsed().as_secs_f32(),
                        i.tooltip.lines().next().unwrap_or("")
                    )
                }
                _ => {}
            }
        }
        let n = native_trays();
        // 本机实测：explorer 被 taskkill 后 8 秒内没有自动重启 -> 手动启动（系统会让它成为 shell）
        if !started_manually && n.is_empty() && t0.elapsed() > Duration::from_secs(8) {
            println!(
                "[{:>5.1}s] explorer did not auto-restart; starting explorer.exe",
                t0.elapsed().as_secs_f32()
            );
            let _ = std::process::Command::new("explorer.exe").spawn();
            started_manually = true;
        }
        let state = format!(
            "native trays={:?} tray icons={}",
            n.iter().map(|t| t.1).collect::<Vec<_>>(),
            host.list_tray_icons().len()
        );
        if state != last {
            println!("[{:>5.1}s] {state}", t0.elapsed().as_secs_f32());
            last = state;
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    let after = native_trays();
    let any_visible = after.iter().any(|t| t.1);
    println!(
        "\n[after] native trays={:?} any visible={any_visible} (expected false)",
        after.iter().map(|t| t.1).collect::<Vec<_>>()
    );
    println!(
        "[after] tray icons={} (before {before_icons})",
        host.list_tray_icons().len()
    );
    println!("[after] ExplorerRestartSelfHealed events={healed_events}");
    host.shutdown();
    std::thread::sleep(Duration::from_millis(800));
    println!(
        "after shutdown: any native tray visible={} (expected true)",
        native_trays().iter().any(|t| t.1)
    );
    Ok(())
}
