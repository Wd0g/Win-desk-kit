//! 最小可运行示例（README「快速开始」中的代码）：Enhance 模式，打印窗口列表并消费 10 秒事件流。
//!
//! `cargo run --example quickstart`

use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;

fn main() -> ShellResult<()> {
    // 1. 配置。Enhance 不动原生任务栏；想接管请改成 ShellMode::Replace（需要管理员权限，见 README）
    let config = ShellConfig::builder()
        .mode(ShellMode::Enhance)
        .enable_appbar(false)
        .build();

    // 2. 启动宿主。`events` 是普通的 std::sync::mpsc::Receiver，可在任意线程消费
    let (host, events) = ShellHost::start(config)?;

    // 3. 主动查询：当前任务栏级窗口
    for w in host.list_windows()? {
        println!(
            "[窗口] {:#x} {:?} pid={} {:?}",
            w.hwnd, w.title, w.process_id, w.state
        );
    }

    // 4. 被动订阅：事件流
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match events.recv_timeout(Duration::from_millis(200)) {
            Ok(ShellEvent::Taskbar(TaskbarEvent::WindowCreated(w))) => {
                println!("新窗口: {}", w.title)
            }
            Ok(ShellEvent::Warning { code, message }) => eprintln!("警告 {code:?}: {message}"),
            Ok(other) => println!("{other:?}"),
            Err(_) => {}
        }
    }

    // 5. 离开作用域（或显式 shutdown）时，原生外壳会被恢复
    drop(host);
    Ok(())
}
