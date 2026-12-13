//! 公共 API 实测：窗口操作、音量设置、AppBar 各边与动态更新。每项打印 PASS / FAIL。
//! 会启动并关闭 regedit，临时改变并还原系统音量，临时在屏幕四边预留工作区。

use std::time::Duration;
use win_desk_kit::monitor::enumerate_monitors;
use win_desk_kit::prelude::*;
use win_desk_kit::sys_status::{query_volume_status, set_master_volume};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindow, IsZoomed};

/// 离开作用域（含提前返回）时结束并回收子进程
struct KillOnDrop(std::process::Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}
fn hw(raw: usize) -> windows::Win32::Foundation::HWND {
    windows::Win32::Foundation::HWND(raw as *mut _)
}
fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    // 基线必须在启动宿主（会注册 AppBar）之前测量
    let m0 = enumerate_monitors()?.remove(0);
    let config = ShellConfig::builder()
        .mode(ShellMode::Enhance)
        .enable_appbar(true)
        .appbar_edge(AppBarEdge::Bottom)
        .appbar_thickness(48)
        .appbar_all_monitors(false)
        .watchdog(true)
        .build();
    let (host, _rx) = ShellHost::start(config)?;
    sleep(800);

    // ───── 窗口操作 ─────
    println!("== 窗口操作（regedit）==");
    let _child = KillOnDrop(
        std::process::Command::new("regedit.exe")
            .spawn()
            .expect("启动 regedit"),
    );
    sleep(2500);
    let wins = host.list_windows()?;
    let target = wins.iter().find(|w| w.class_name == "RegEdit_RegEdit");
    check(
        "list_windows 能找到新启动的窗口",
        target.is_some(),
        format!("{} windows", wins.len()),
    );
    if let Some(t) = target {
        let h = t.hwnd;
        check(
            "窗口快照含图标/标题/PID",
            t.icon.is_some() && !t.title.is_empty() && t.process_id != 0,
            &t.title,
        );
        host.minimize_window(h)?;
        sleep(600);
        check(
            "minimize_window",
            unsafe { IsIconic(hw(h)).as_bool() },
            "IsIconic",
        );
        host.activate_window(h)?;
        sleep(900);
        check(
            "activate_window 还原并置前台",
            unsafe { !IsIconic(hw(h)).as_bool() && GetForegroundWindow() == hw(h) },
            "foreground==target",
        );
        host.maximize_window(h)?;
        sleep(700);
        check(
            "maximize_window",
            unsafe { IsZoomed(hw(h)).as_bool() },
            "IsZoomed",
        );
        host.close_window(h)?;
        sleep(1500);
        check(
            "close_window (WM_CLOSE)",
            unsafe { !IsWindow(Some(hw(h))).as_bool() },
            "window gone",
        );
        // 无效句柄应当返回错误而不是崩溃
        check(
            "对已销毁窗口操作返回 Err",
            host.activate_window(h).is_err(),
            "Err(InvalidHandle)",
        );
    }

    // ───── 音量 ─────
    println!("== 音量 ==");
    if let Ok(SysStatusEvent::VolumeChanged {
        level_scalar: v0,
        is_muted: m0,
        percent: p0,
    }) = query_volume_status()
    {
        let target = if v0 > 0.5 { v0 - 0.05 } else { v0 + 0.05 };
        let r = set_master_volume(target, None);
        let ok = matches!(r, Ok(SysStatusEvent::VolumeChanged { level_scalar, .. }) if (level_scalar - target).abs() < 0.02);
        check(
            "set_master_volume 改变音量",
            ok,
            format!("{p0}% -> {:.0}%", target * 100.0),
        );
        let r = set_master_volume(target, Some(!m0));
        check(
            "静音开关",
            matches!(r, Ok(SysStatusEvent::VolumeChanged { is_muted, .. }) if is_muted == !m0),
            format!("muted {m0} -> {}", !m0),
        );
        let r = set_master_volume(v0, Some(m0));
        let ok = matches!(r, Ok(SysStatusEvent::VolumeChanged { level_scalar, is_muted, .. }) if (level_scalar - v0).abs() < 0.02 && is_muted == m0);
        check(
            "还原音量与静音状态",
            ok,
            format!("back to {p0}% muted={m0}"),
        );
    } else {
        check("读取音量", false, "query_volume_status failed");
    }

    // ───── AppBar 各边 ─────
    println!("== AppBar 各边与 update_appbar ==");
    let px = win_desk_kit::monitor::dip_to_px(48, m0.dpi);
    println!("   基线工作区: {:?}  (48 DIP = {px}px)", m0.work_area);
    for (edge, name) in [
        (AppBarEdge::Top, "Top"),
        (AppBarEdge::Left, "Left"),
        (AppBarEdge::Right, "Right"),
        (AppBarEdge::Bottom, "Bottom"),
    ] {
        host.update_appbar(edge, 48)?;
        sleep(1200);
        let w = enumerate_monitors()?.remove(0).work_area;
        let (dtop, dleft, dright, dbottom) = (
            w.top - m0.work_area.top,
            w.left - m0.work_area.left,
            m0.work_area.right - w.right,
            m0.work_area.bottom - w.bottom,
        );
        // Bottom 的基线已含原生任务栏；其余边应恰好缩小 px，并且 Bottom 回到基线减 px
        let ok = match edge {
            AppBarEdge::Top => dtop == px,
            AppBarEdge::Left => dleft == px,
            AppBarEdge::Right => dright == px,
            AppBarEdge::Bottom => dbottom == px,
        };
        check(
            &format!("edge={name} 预留 {px}px"),
            ok,
            format!(
                "work area now {:?} (Δtop={dtop} Δleft={dleft} Δright={dright} Δbottom={dbottom})",
                w
            ),
        );
    }
    // 厚度动态变化
    host.update_appbar(AppBarEdge::Bottom, 80)?;
    sleep(1200);
    let w = enumerate_monitors()?.remove(0).work_area;
    let px80 = win_desk_kit::monitor::dip_to_px(80, m0.dpi);
    check(
        "update_appbar 厚度 48 → 80 DIP",
        m0.work_area.bottom - w.bottom == px80,
        format!("Δbottom={} expected {px80}", m0.work_area.bottom - w.bottom),
    );

    host.shutdown();
    sleep(600);
    let end = enumerate_monitors()?.remove(0).work_area;
    check(
        "shutdown 后工作区还原",
        end == m0.work_area,
        format!("{:?}", end),
    );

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
