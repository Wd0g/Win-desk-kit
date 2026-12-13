//! `win-desk-kit` 无头桌面外壳实时检视器示例
//!
//! 运行方式：
//! - 默认安全叠加模式（不隐藏原生任务栏，实时打印窗口、托盘与 `#32768` 菜单拦截事件）：
//!   `cargo run --example headless_inspector`
//! - 完全替换模式体验（隐藏原生任务栏 + 注册 48px 底部 AppBar，退出或 Ctrl+C 自动恢复）：
//!   `cargo run --example headless_inspector -- --replace`
//! - 紧急恢复原生任务栏（如外部进程被强杀）：
//!   `cargo run --example headless_inspector -- --restore`

use std::time::Duration;
use win_desk_kit::prelude::*;

fn main() -> ShellResult<()> {
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--restore") {
        println!("[Guard] 正在执行原生任务栏与桌面紧急恢复...");
        ShellGuard::emergency_restore();
        println!("[Guard] 原生任务栏与桌面工作区已恢复！");
        return Ok(());
    }

    let replace_mode = args.iter().any(|a| a == "--replace");
    let secs: u64 = args
        .iter()
        .position(|a| a == "--secs")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);
    let config = ShellConfig::builder()
        .mode(if replace_mode {
            ShellMode::Replace
        } else {
            ShellMode::Enhance
        })
        .appbar_edge(AppBarEdge::Bottom)
        .appbar_thickness(48)
        // 菜单拦截会隐藏并关闭原生菜单，尚未实机验证，默认关闭；加 --intercept-menu 显式开启
        .intercept_native_menu(args.iter().any(|a| a == "--intercept-menu"))
        .intercept_win_key(false)
        // Replace 模式默认启用看门狗；Enhance 下可用 --watchdog 显式开启以便测试
        .watchdog(replace_mode || args.iter().any(|a| a == "--watchdog"))
        .enable_appbar(replace_mode || args.iter().any(|a| a == "--appbar"))
        .build();

    println!("=========================================================");
    println!(" Win-desk-kit (Headless Shell Core) V0.3 实时检视器");
    println!(" 当前模式: {:?}", config.mode);
    println!("=========================================================");

    let (host, events) = ShellHost::start(config)?;
    println!(
        "[Host] 后台消息泵已启动, host_hwnd = {:#x}",
        host.host_hwnd()
    );

    #[cfg(feature = "taskbar")]
    {
        let windows = host.list_windows()?;
        println!("\n[Taskbar] 当前活动顶层窗口数量: {}", windows.len());
        for (idx, w) in windows.iter().enumerate().take(15) {
            let icon_desc = w
                .icon
                .as_ref()
                .map(|ic| format!("{}x{} RGBA8", ic.width, ic.height))
                .unwrap_or_else(|| "无图标".into());
            println!(
                "  {:02}. [{:#010x}] {:?} | PID={:<6} | Icon={} | {}",
                idx + 1,
                w.hwnd,
                w.state,
                w.process_id,
                icon_desc,
                w.title
            );
        }
    }

    #[cfg(feature = "sys-status")]
    {
        println!("\n[SysStatus] 当前系统状态传感器快照:");
        for status in win_desk_kit::sys_status::collect_all_sys_status() {
            println!("  -> {:?}", status);
        }
    }

    println!("\n[Events] 正在监听桌面事件流（持续 5 秒后自动优雅退出并恢复原生环境）...");
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if let Ok(ev) = events.recv_timeout(Duration::from_millis(200)) {
            println!("  [Event] {:?}", ev);
        }
    }

    println!("\n[Shutdown] 正在停止无头外壳宿主并由 ShellGuard 恢复原生桌面状态...");
    host.shutdown();
    println!("[Shutdown] 已安全退出。");
    Ok(())
}
