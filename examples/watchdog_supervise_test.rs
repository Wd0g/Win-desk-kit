//! 看门狗监督实测：由外部脚本杀死/重命名看门狗，本进程打印收到的 Warning 事件。
//! 用法：`watchdog_supervise_test <秒数>`（Enhance 模式，不隐藏任何东西）

use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    let secs: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(15);
    let config = ShellConfig::builder()
        .mode(ShellMode::Enhance)
        .watchdog(true)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    println!("started; pid={}", std::process::id());
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        if let Ok(ShellEvent::Warning { code, message }) =
            rx.recv_timeout(Duration::from_millis(200))
        {
            println!(
                "[{:>5.1}s] Warning {code:?}: {message}",
                t0.elapsed().as_secs_f32()
            );
        }
    }
    host.shutdown();
    println!("done");
    Ok(())
}
