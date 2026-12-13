//! Win 键拦截实测。会向系统注入按键：单按 Win、Win+R（随后按 Esc 关闭运行框）。
//!
//! 流程：
//! A. 基线（未启用钩子）：单按 Win，开始菜单应当打开 —— 用来证明“如何检测开始菜单”是有效的
//! B. 启用钩子：单按 LWin / RWin，期望收到 WinKeyPressed 且开始菜单不打开
//! C. 启用钩子：Win+R 组合键，期望不收到 WinKeyPressed，运行对话框正常打开

use std::time::Duration;
use win_desk_kit::prelude::*;
use win_desk_kit::win32_utils::{get_window_class, get_window_process_info, get_window_title};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

fn send(vk: VIRTUAL_KEY, up: bool) {
    let input = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                ..Default::default()
            },
        },
    };
    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
}

/// 依次按下 keys，再按相反顺序抬起（保证不会遗留“卡住”的按键）
fn chord(keys: &[VIRTUAL_KEY]) {
    for k in keys {
        send(*k, false);
        std::thread::sleep(Duration::from_millis(60));
    }
    for k in keys.iter().rev() {
        send(*k, true);
        std::thread::sleep(Duration::from_millis(60));
    }
}

fn foreground_desc() -> (String, String, String) {
    let h = unsafe { GetForegroundWindow() };
    let (_, exe) = get_window_process_info(h);
    let exe = exe.unwrap_or_default();
    let name = exe.rsplit('\\').next().unwrap_or("").to_string();
    (name, get_window_class(h), get_window_title(h))
}

fn start_menu_open() -> bool {
    let (exe, class, _) = foreground_desc();
    let e = exe.to_lowercase();
    e.contains("startmenuexperiencehost")
        || e.contains("searchhost")
        || class == "Windows.UI.Core.CoreWindow"
}

fn run_dialog_open() -> bool {
    let (exe, class, _) = foreground_desc();
    exe.to_lowercase() == "explorer.exe" && class == "#32770"
}

fn press_escape() {
    chord(&[VK_ESCAPE]);
    std::thread::sleep(Duration::from_millis(400));
}

fn count_winkey_events(rx: &std::sync::mpsc::Receiver<ShellEvent>) -> usize {
    let mut n = 0;
    while let Ok(e) = rx.try_recv() {
        if matches!(e, ShellEvent::EnvGuard(EnvGuardEvent::WinKeyPressed)) {
            n += 1;
        }
    }
    n
}

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    println!("== A. 基线：未启用钩子，单按 LWin ==");
    std::thread::sleep(Duration::from_millis(800));
    chord(&[VK_LWIN]);
    std::thread::sleep(Duration::from_millis(1500));
    let (exe, class, title) = foreground_desc();
    println!("   前台: exe={exe:?} class={class:?} title={title:?}");
    let baseline_opens = start_menu_open();
    println!("   开始菜单打开 = {baseline_opens}");
    if baseline_opens {
        press_escape();
        println!("   按 Esc 后开始菜单仍打开 = {}", start_menu_open());
    }

    let config = ShellConfig::builder()
        .mode(ShellMode::Enhance)
        .intercept_win_key(true)
        .watchdog(false)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    std::thread::sleep(Duration::from_millis(800));
    let _ = count_winkey_events(&rx);

    println!("\n== B1. 钩子已启用：单按 LWin ==");
    chord(&[VK_LWIN]);
    std::thread::sleep(Duration::from_millis(1500));
    let n = count_winkey_events(&rx);
    let opened = start_menu_open();
    let (exe, class, _) = foreground_desc();
    println!("   前台: exe={exe:?} class={class:?}");
    println!("   WinKeyPressed 事件数 = {n}（期望 1）；开始菜单打开 = {opened}（期望 false）");
    if opened {
        press_escape();
    }

    println!("\n== B2. 钩子已启用：单按 RWin ==");
    chord(&[VK_RWIN]);
    std::thread::sleep(Duration::from_millis(1500));
    let n = count_winkey_events(&rx);
    let opened = start_menu_open();
    println!("   WinKeyPressed 事件数 = {n}（期望 1）；开始菜单打开 = {opened}（期望 false）");
    if opened {
        press_escape();
    }

    println!("\n== C. 钩子已启用：Win+R 组合键 ==");
    chord(&[VK_LWIN, VK_R]);
    std::thread::sleep(Duration::from_millis(1500));
    let n = count_winkey_events(&rx);
    let run_open = run_dialog_open();
    let (exe, class, title) = foreground_desc();
    println!("   前台: exe={exe:?} class={class:?} title={title:?}");
    println!("   WinKeyPressed 事件数 = {n}（期望 0）；运行对话框打开 = {run_open}（期望 true）");
    if run_open || start_menu_open() {
        press_escape();
        println!("   按 Esc 后运行框仍打开 = {}", run_dialog_open());
    }

    println!("\n== D. 钩子已启用：Win 键按住期间按其它键后释放（如 Win+Shift，再单独松开）==");
    chord(&[VK_LWIN, VK_SHIFT]);
    std::thread::sleep(Duration::from_millis(1000));
    let n = count_winkey_events(&rx);
    println!(
        "   WinKeyPressed 事件数 = {n}（期望 0）；开始菜单打开 = {}",
        start_menu_open()
    );
    if start_menu_open() {
        press_escape();
    }

    host.shutdown();
    // 兜底：确保没有遗留按下状态
    send(VK_LWIN, true);
    send(VK_RWIN, true);
    println!("\n完成。");
    Ok(())
}
