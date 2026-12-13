//! 真实第三方程序实测：Rainmeter（需要已安装并运行）。
//!
//! Replace 宿主接管托盘后，对 Rainmeter 的真实托盘图标：
//! 1. 它的托盘图标被宿主接管（V1，提示文字 "Rainmeter"）；
//! 2. 右键转发 -> 拦截它的真实右键菜单，菜单项与 Rainmeter 的菜单结构吻合；
//! 3. 回投 `WM_COMMAND`（命令 4004「管理」，用命令 ID 而不是文本，不依赖界面语言）-> Rainmeter 真的执行了：
//!    它会弹出 Manage 窗口（Rainmeter 进程里**新出现的可见窗口**），随后用 `WM_CLOSE` 关掉它；
//! 4. 执行之后菜单还能再次被拦截，Rainmeter 仍然正常。
//!
//! 绝不会执行「退出」（4002）。前台有全屏程序时拒绝运行；Rainmeter 没在运行时跳过。
//!
//! 注意：Rainmeter **不使用 AppBar 协议**（它的小组件是普通的桌面窗口，实测刷新时宿主没有收到任何 `ABM_*` 消息），
//! 所以这个测试验证的是托盘接管与菜单拦截/命令回投，不是 AppBar。真正注册 AppBar 的第三方程序见 docs/TEST_REPORT.md
//! 里的放大镜（停靠模式）实测。

use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, WM_CLOSE,
};

#[path = "common/mod.rs"]
mod common;

static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}

/// 某个进程当前所有**可见**的顶层窗口：(句柄, 类名, 标题)
fn visible_windows(pid: u32) -> Vec<(usize, String, String)> {
    struct S {
        pid: u32,
        out: Vec<(usize, String, String)>,
    }
    unsafe extern "system" fn proc(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let s = unsafe { &mut *(lp.0 as *mut S) };
        let mut p = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
        if p == s.pid && unsafe { IsWindowVisible(h) }.as_bool() {
            let mut c = [0u16; 128];
            let n = unsafe { GetClassNameW(h, &mut c) } as usize;
            let mut t = [0u16; 256];
            let m = unsafe { GetWindowTextW(h, &mut t) } as usize;
            s.out.push((
                h.0 as usize,
                String::from_utf16_lossy(&c[..n]),
                String::from_utf16_lossy(&t[..m]),
            ));
        }
        windows::core::BOOL(1)
    }
    let mut s = S {
        pid,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut s as *mut _ as isize));
    }
    s.out
}
fn menu_after_right_click(
    host: &ShellHost,
    rx: &std::sync::mpsc::Receiver<ShellEvent>,
    key: &TrayItemKey,
) -> Option<PopupMenuSnapshot> {
    while rx.try_recv().is_ok() {}
    host.click_tray_icon(key, TrayClickAction::RightClick, 1800, 1000)
        .ok()?;
    let end = Instant::now() + Duration::from_millis(4000);
    while Instant::now() < end {
        if let Ok(ShellEvent::Menu(MenuEvent::PopupIntercepted(s))) =
            rx.recv_timeout(Duration::from_millis(50))
        {
            return Some(s);
        }
    }
    None
}

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    let config = ShellConfig::builder()
        .mode(ShellMode::Replace)
        .intercept_native_menu(true)
        .watchdog(true)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    std::thread::sleep(Duration::from_millis(3000));
    while rx.try_recv().is_ok() {}

    let Some(icon) = host
        .list_tray_icons()
        .into_iter()
        .find(|i| i.tooltip.contains("Rainmeter"))
    else {
        println!("[SKIP] 没有找到 Rainmeter 的托盘图标（Rainmeter 没在运行？），跳过");
        host.shutdown();
        return Ok(());
    };
    check(
        "宿主接管了 Rainmeter 的托盘图标",
        icon.process_id != 0 && icon.callback_message != 0,
        format!(
            "uid={} ver={:?} pid={} tip={:?}",
            icon.key.uid, icon.version, icon.process_id, icon.tooltip
        ),
    );
    check(
        "图标已光栅化为 RGBA8",
        icon.icon.as_ref().is_some_and(|i| i.width > 0),
        "",
    );

    // 右键 -> 拦截菜单
    let Some(menu) = menu_after_right_click(&host, &rx, &icon.key) else {
        check(
            "右键后拦截到 Rainmeter 的菜单",
            false,
            "没有收到 PopupIntercepted",
        );
        host.shutdown();
        return Ok(());
    };
    check(
        "拦截到 Rainmeter 的真实右键菜单",
        menu.items.len() >= 15,
        format!("{} 个顶层项", menu.items.len()),
    );
    let by_id = |id: u32| menu.items.iter().find(|i| i.command_id == id);
    let refresh = by_id(4001);
    let quit = by_id(4002);
    check(
        "菜单里有「刷新全部」(4001)、「退出」(4002)，且可用",
        refresh.is_some_and(|i| i.is_enabled) && quit.is_some_and(|i| i.is_enabled),
        format!(
            "刷新={:?} 退出={:?}",
            refresh.map(|i| &i.text),
            quit.map(|i| &i.text)
        ),
    );
    let with_sub: Vec<_> = menu
        .items
        .iter()
        .filter(|i| !i.children.is_empty())
        .collect();
    check(
        "带子菜单的项（皮肤、主题等）读到了子项",
        with_sub.len() >= 4
            && with_sub.iter().all(|i| {
                i.children
                    .iter()
                    .any(|c| !c.text.is_empty() || c.is_separator)
            }),
        format!("{} 个带子菜单的项", with_sub.len()),
    );
    let seps = menu.items.iter().filter(|i| i.is_separator).count();
    check("分隔线被识别", seps >= 4, format!("{seps} 条"));

    // 回投命令：管理（会弹出 Manage 窗口，这是一个可观测的、无害的效果）
    let manage = by_id(4004);
    check(
        "菜单里有「管理」(4004)",
        manage.is_some_and(|i| i.is_enabled),
        format!("{:?}", manage.map(|i| &i.text)),
    );
    let Some(manage) = manage else {
        host.shutdown();
        return Ok(());
    };
    assert_eq!(
        manage.command_id, 4004,
        "只执行「管理」，绝不执行别的命令（尤其是 4002 退出）"
    );
    let before: Vec<usize> = visible_windows(icon.process_id)
        .iter()
        .map(|w| w.0)
        .collect();
    let r = host.execute_menu_command(menu.owner_hwnd, manage.command_id);
    check(
        "execute_menu_command(4004) 返回 Ok",
        r.is_ok(),
        format!("{r:?}"),
    );
    let mut fresh: Vec<(usize, String, String)> = Vec::new();
    let end = Instant::now() + Duration::from_millis(6000);
    while Instant::now() < end && fresh.is_empty() {
        std::thread::sleep(Duration::from_millis(200));
        fresh = visible_windows(icon.process_id)
            .into_iter()
            .filter(|w| !before.contains(&w.0))
            .collect();
    }
    check(
        "Rainmeter 真的执行了「管理」：进程里出现了新的可见窗口",
        !fresh.is_empty(),
        format!(
            "{:?}",
            fresh.iter().map(|w| (&w.1, &w.2)).collect::<Vec<_>>()
        ),
    );
    // 把弹出的窗口关掉（正常的 WM_CLOSE，不杀进程）
    for w in &fresh {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(w.0 as *mut _)),
                WM_CLOSE,
                windows::Win32::Foundation::WPARAM(0),
                LPARAM(0),
            );
        }
    }
    std::thread::sleep(Duration::from_millis(1200));
    let left: Vec<usize> = visible_windows(icon.process_id)
        .iter()
        .map(|w| w.0)
        .filter(|h| !before.contains(h))
        .collect();
    check(
        "弹出的窗口已关闭，现场还原",
        left.is_empty(),
        format!("残留 {} 个", left.len()),
    );
    // 执行命令之后托盘图标仍在，菜单仍然能再次拦截
    let icon2 = host
        .list_tray_icons()
        .into_iter()
        .find(|i| i.tooltip.contains("Rainmeter"));
    check("执行后托盘图标仍在", icon2.is_some(), "");
    if let Some(icon2) = icon2 {
        let again = menu_after_right_click(&host, &rx, &icon2.key);
        check(
            "执行命令之后菜单仍可再次拦截，结构不变",
            again
                .as_ref()
                .is_some_and(|m| m.items.len() == menu.items.len()),
            format!(
                "{:?} 个顶层项（之前 {}）",
                again.as_ref().map(|m| m.items.len()),
                menu.items.len()
            ),
        );
    }

    host.shutdown();
    let fails = unsafe { FAILS };
    println!(
        "\n{}",
        if fails == 0 {
            "ALL PASS".to_string()
        } else {
            format!("{fails} FAILED")
        }
    );
    Ok(())
}
