//! 供会抢焦点 / 模拟输入 / 改系统状态的测试示例共用（通过 `#[path = "common/mod.rs"] mod common;` 引入）。
//!
//! `examples/common/` 是子目录，cargo 不会把它当成一个示例。

use win_desk_kit::monitor::{
    enumerate_monitors, foreground_fullscreen_monitor, system_says_fullscreen,
};

/// 前台有全屏程序（游戏、全屏视频、演示）时拒绝继续并以退出码 3 结束。
///
/// 这类测试会创建窗口并抢前台、模拟按键、改音量/分辨率/任务栏设置、移动鼠标，对正在全屏运行的程序是明显的干扰；
/// 同时全屏测试自己的前提（"基线不是全屏"）也不成立，结果没有意义。
pub fn refuse_if_fullscreen_app() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let geometric = enumerate_monitors()
        .map(|m| foreground_fullscreen_monitor(&m).is_some())
        .unwrap_or(false);
    if geometric || system_says_fullscreen() {
        eprintln!(
            "前台有全屏程序（游戏/视频/演示）。这个测试会抢焦点、模拟输入或改系统状态，现在运行会干扰它，已退出。\n\
             请先退出全屏程序再运行（退出码 3）。"
        );
        std::process::exit(3);
    }
}
