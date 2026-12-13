//! 拦截菜单后用 `execute_menu_command` 执行真实托盘菜单项（蓝牙图标 -> 打开设置），
//! 检查目标程序是否真的执行了该命令（出现新窗口）。

use std::collections::HashSet;
use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    let kw = std::env::args().nth(1).unwrap_or_else(|| "蓝牙".into());
    let item_kw = std::env::args().nth(2).unwrap_or_else(|| "打开设置".into());
    let config = ShellConfig::builder()
        .mode(ShellMode::Replace)
        .intercept_native_menu(true)
        .watchdog(true)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    std::thread::sleep(Duration::from_millis(3500));
    while rx.try_recv().is_ok() {}
    let icons = host.list_tray_icons();
    let Some(icon) = icons.iter().find(|i| i.tooltip.contains(&kw)) else {
        println!("[FAIL] 找不到托盘图标 {kw:?}");
        host.shutdown();
        return Ok(());
    };
    let before: HashSet<usize> = host.list_windows()?.iter().map(|w| w.hwnd).collect();
    host.click_tray_icon(&icon.key, TrayClickAction::RightClick, 3300, 2100)?;

    let deadline = Instant::now() + Duration::from_secs(4);
    let mut menu = None;
    while Instant::now() < deadline {
        if let Ok(ShellEvent::Menu(MenuEvent::PopupIntercepted(m))) =
            rx.recv_timeout(Duration::from_millis(100))
        {
            menu = Some(m);
            break;
        }
    }
    let Some(m) = menu else {
        println!("[FAIL] 没有拦截到菜单");
        host.shutdown();
        return Ok(());
    };
    println!(
        "拦截到菜单：{} 项，owner={:#x}",
        m.items.len(),
        m.owner_hwnd
    );
    for it in &m.items {
        println!(
            "   [{}] id={} {:?} enabled={}",
            it.index, it.command_id, it.text, it.is_enabled
        );
    }
    let Some(item) = m
        .items
        .iter()
        .find(|i| i.text.contains(&item_kw) && i.command_id != 0)
    else {
        println!("[FAIL] 找不到菜单项 {item_kw:?}");
        host.shutdown();
        return Ok(());
    };
    println!("执行菜单项 {:?} (id={})", item.text, item.command_id);
    host.execute_menu_command(m.owner_hwnd, item.command_id)?;
    std::thread::sleep(Duration::from_millis(4000));
    let after = host.list_windows()?;
    let new_wins: Vec<_> = after.iter().filter(|w| !before.contains(&w.hwnd)).collect();
    println!(
        "命令执行后新增窗口: {:?}",
        new_wins
            .iter()
            .map(|w| (&w.title, &w.class_name, w.process_id))
            .collect::<Vec<_>>()
    );
    println!(
        "[{}] 命令被目标程序执行（出现新窗口）",
        if new_wins.is_empty() { "FAIL" } else { "PASS" }
    );
    host.shutdown();
    Ok(())
}
