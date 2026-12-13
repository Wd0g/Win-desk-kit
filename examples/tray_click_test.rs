//! 托盘点击转发实测（Replace 模式，会短暂隐藏原生任务栏并移动鼠标，结束后恢复）。
//!
//! 流程：启动宿主并拦截菜单 -> 等待托盘图标重新注册 -> 依次对若干目标图标转发“右键” ->
//! 观察 3 秒内是否出现菜单事件 -> 若仍有残留的 `#32768` 菜单则发送 Esc 关闭 -> 恢复鼠标位置并退出。
//!
//! 用法：`tray_click_test [关键字1 关键字2 ...]`，关键字匹配托盘图标提示文本，默认 `Clash 蓝牙 扬声器`。

use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetCursorPos, IsWindowVisible, SetCursorPos,
};

fn drain(rx: &std::sync::mpsc::Receiver<ShellEvent>, dur: Duration) -> Vec<ShellEvent> {
    let end = Instant::now() + dur;
    let mut v = Vec::new();
    while Instant::now() < end {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(50)) {
            v.push(e);
        }
    }
    v
}

/// 所有可见顶层窗口 (hwnd, class, pid)，用于点击前后做差
fn visible_windows() -> Vec<(usize, String, u32)> {
    unsafe extern "system" fn proc(h: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<(usize, String, u32)>) };
        if unsafe { IsWindowVisible(h).as_bool() } {
            let mut pid = 0u32;
            unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(h, Some(&mut pid))
            };
            v.push((
                win_desk_kit::win32_utils::hwnd_to_usize(h),
                win_desk_kit::win32_utils::get_window_class(h),
                pid,
            ));
        }
        BOOL(1)
    }
    let mut v = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn press_escape() {
    let mk = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_ESCAPE,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    let inputs = [mk(Default::default()), mk(KEYEVENTF_KEYUP)];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    let mut keywords: Vec<String> = std::env::args().skip(1).collect();
    if keywords.is_empty() {
        keywords = vec!["Clash".into(), "蓝牙".into(), "扬声器".into()];
    }

    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
    }

    let config = ShellConfig::builder()
        .mode(ShellMode::Replace)
        .intercept_native_menu(true)
        .watchdog(true)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    println!("[host] started; waiting for tray icons to re-register...");
    let _ = drain(&rx, Duration::from_millis(3000));

    let icons = host.list_tray_icons();
    println!("[tray] {} icons registered", icons.len());
    for i in &icons {
        println!(
            "   - uid={} ver={:?} cb={:#x} pid={} tip={:?}",
            i.key.uid,
            i.version,
            i.callback_message,
            i.process_id,
            i.tooltip.lines().next().unwrap_or("")
        );
    }

    for kw in &keywords {
        let Some(target) = icons.iter().find(|i| i.tooltip.contains(kw.as_str())) else {
            println!("\n[test:{kw}] no icon matches, skipped");
            continue;
        };
        println!(
            "\n[test:{kw}] right-click -> owner={:#x} uid={} ver={:?}",
            target.key.owner_hwnd, target.key.uid, target.version
        );
        let _ = drain(&rx, Duration::from_millis(100)); // 清空旧事件
        let before: std::collections::HashSet<usize> =
            visible_windows().into_iter().map(|w| w.0).collect();
        match host.click_tray_icon(&target.key, TrayClickAction::RightClick, cursor.x, cursor.y) {
            Ok(()) => println!("   forwarded OK"),
            Err(e) => {
                println!("   forward FAILED: {e}");
                continue;
            }
        }
        let evs = drain(&rx, Duration::from_millis(3000));
        let new_wins: Vec<_> = visible_windows()
            .into_iter()
            .filter(|w| !before.contains(&w.0))
            .collect();
        println!(
            "   new visible top-level windows after click: {:?}",
            new_wins
        );
        let mut saw_menu = false;
        for e in &evs {
            if let ShellEvent::Menu(m) = e {
                saw_menu = true;
                match m {
                    MenuEvent::PopupIntercepted(s) => {
                        println!(
                            "   MENU intercepted: {} top-level items, owner={:#x}",
                            s.items.len(),
                            s.owner_hwnd
                        );
                        for it in &s.items {
                            println!(
                                "      [{}] {:?} id={} enabled={} sub={}",
                                it.index,
                                it.text,
                                it.command_id,
                                it.is_enabled,
                                it.children.len()
                            );
                        }
                    }
                    other => println!("   MENU event: {:?}", other),
                }
            }
        }
        if !saw_menu {
            println!(
                "   no #32768 menu event within 3s (may be a non-Win32 flyout or ignored click)"
            );
        }
        // 只有点击之后“新出现”的可见窗口才算我们造成的（系统里可能常驻着无关的 #32768 窗口）
        let new_menus = new_wins.iter().filter(|w| w.1 == "#32768").count();
        if new_menus > 0 || !new_wins.is_empty() {
            println!(
                "   click opened {} new window(s) -> sending Esc to dismiss",
                new_wins.len()
            );
            press_escape();
            std::thread::sleep(Duration::from_millis(400));
            let after: Vec<_> = visible_windows()
                .into_iter()
                .filter(|w| new_wins.iter().any(|n| n.0 == w.0))
                .collect();
            println!("   of those, still visible after Esc: {}", after.len());
        }
    }

    unsafe {
        let _ = SetCursorPos(cursor.x, cursor.y);
    }
    println!("\n[host] shutting down (taskbar will be restored)");
    host.shutdown();
    Ok(())
}
