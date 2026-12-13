//! 会话锁屏/解锁自愈实测（需要人工解锁）。
//!
//! 流程：Replace 模式隐藏原生任务栏 -> 5 秒后 LockWorkStation 锁屏 ->
//! 收到 Locked 事件时，模拟“原生任务栏被系统重新显示” -> 你解锁 ->
//! 收到 Unlocked 事件后检查原生任务栏是否被库重新隐藏（自愈）。最长等待 120 秒。

use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;
use win_desk_kit::win32_utils::get_window_class;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible, ShowWindow, SW_SHOW,
};

#[link(name = "user32")]
extern "system" {
    fn LockWorkStation() -> i32;
}

/// 原生（非本进程）的 Shell_TrayWnd 窗口
fn native_trays() -> Vec<HWND> {
    unsafe extern "system" fn proc(h: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        if get_window_class(h) == "Shell_TrayWnd" {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            if pid != std::process::id() {
                v.push(h);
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

fn native_visible() -> bool {
    native_trays()
        .iter()
        .any(|h| unsafe { IsWindowVisible(*h).as_bool() })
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
    std::thread::sleep(Duration::from_millis(2000));
    println!(
        "native Shell_TrayWnd windows found: {}",
        native_trays().len()
    );
    println!(
        "native taskbar visible after Replace start = {} (expected false)",
        native_visible()
    );

    let no_lock = std::env::args().any(|a| a == "--no-lock");
    std::thread::spawn(move || {
        if no_lock {
            return;
        }
        std::thread::sleep(Duration::from_secs(5));
        println!("[test] calling LockWorkStation()");
        let r = unsafe { LockWorkStation() };
        println!("[test] LockWorkStation -> {r}");
    });

    let deadline = Instant::now() + Duration::from_secs(if no_lock { 1 } else { 120 });
    let mut saw_lock = false;
    let mut healed: Option<bool> = None;
    while Instant::now() < deadline {
        let Ok(ev) = rx.recv_timeout(Duration::from_millis(200)) else {
            continue;
        };
        if let ShellEvent::EnvGuard(EnvGuardEvent::SessionStateChanged(s)) = &ev {
            println!("[event] SessionStateChanged({s:?})");
            match s {
                SessionState::Locked => {
                    saw_lock = true;
                    // 模拟系统/资源管理器在会话切换期间把任务栏重新显示出来
                    for h in native_trays() {
                        unsafe {
                            let _ = ShowWindow(h, SW_SHOW);
                        }
                    }
                    println!(
                        "[test] simulated native taskbar re-shown; visible = {}",
                        native_visible()
                    );
                }
                SessionState::Unlocked => {
                    std::thread::sleep(Duration::from_millis(1500));
                    let hidden_again = !native_visible();
                    println!("[test] after unlock: native taskbar hidden again = {hidden_again} (expected true)");
                    healed = Some(hidden_again);
                    break;
                }
                _ => {}
            }
        }
    }
    println!("\nsaw Locked event: {saw_lock}; self-heal result: {healed:?}");
    host.shutdown();
    std::thread::sleep(Duration::from_millis(500));
    println!(
        "after shutdown, native taskbar visible = {}",
        native_visible()
    );
    Ok(())
}
