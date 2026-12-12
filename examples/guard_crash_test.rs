//! Guard 进程内保护路径实测：panic / 硬件异常 / Ctrl+Break / abort。
//!
//! 用法：`guard_crash_test <panic|av|ctrlbreak|abort> [--watchdog]`
//! 默认**不启动看门狗**，以单独检验进程内的恢复路径；加 `--watchdog` 可检验兜底。
//! 进程会在隐藏原生任务栏 2 秒后触发指定故障；外部脚本在进程退出后检查任务栏是否可见。

use std::time::Duration;
use win_desk_kit::prelude::*;
use windows::Win32::System::Console::{AllocConsole, GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT};

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    let mode = std::env::args().nth(1).unwrap_or_else(|| "panic".into());
    let watchdog = std::env::args().any(|a| a == "--watchdog");
    if mode == "ctrlbreak" {
        // 本进程由脚本以无控制台方式启动；分配一个控制台才能收到控制台事件
        unsafe {
            let _ = AllocConsole();
        }
    }
    let config = ShellConfig::builder()
        .mode(ShellMode::Replace)
        .intercept_native_menu(false)
        .watchdog(watchdog)
        .build();
    let (host, _rx) = ShellHost::start(config)?;
    println!("started mode={mode} watchdog={watchdog}, native taskbar hidden; triggering in 2s");
    std::thread::sleep(Duration::from_secs(2));
    match mode.as_str() {
        "panic" => {
            let _keep = &host;
            panic!("故意的 panic：验证 panic hook 先恢复任务栏");
        }
        "av" => unsafe {
            // 空指针写入 -> EXCEPTION_ACCESS_VIOLATION -> 未处理异常过滤器
            std::ptr::write_volatile(std::ptr::null_mut::<u8>(), 1);
        },
        "ctrlbreak" => unsafe {
            let _ = GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, 0);
            std::thread::sleep(Duration::from_secs(5));
            println!("still alive after CTRL_BREAK (unexpected)");
        },
        "abort" => std::process::abort(),
        other => println!("unknown mode {other}"),
    }
    Ok(())
}
