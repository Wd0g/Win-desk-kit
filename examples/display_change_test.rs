//! 真实显示器配置变化实测：临时切换分辨率（`CDS_FULLSCREEN`，进程退出会自动还原），
//! 观察宿主的 `MonitorsChanged` / `WorkAreaChanged`，并核对 AppBar 在新分辨率下的几何；之后还原。
//! 会让屏幕闪烁，桌面图标可能被系统重新排布（还原分辨率后通常恢复）。

use std::time::{Duration, Instant};
use win_desk_kit::monitor::{dip_to_px, enumerate_monitors};
use win_desk_kit::prelude::*;
use windows::core::PCWSTR;
use windows::Win32::Graphics::Gdi::{
    ChangeDisplaySettingsExW, EnumDisplaySettingsW, CDS_FULLSCREEN, CDS_TYPE, DEVMODEW,
    DISP_CHANGE_SUCCESSFUL, DM_PELSHEIGHT, DM_PELSWIDTH, ENUM_CURRENT_SETTINGS,
};

static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}

fn collect(rx: &std::sync::mpsc::Receiver<ShellEvent>, ms: u64) -> Vec<TaskbarEvent> {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut v = Vec::new();
    while Instant::now() < end {
        if let Ok(ShellEvent::Taskbar(t)) = rx.recv_timeout(Duration::from_millis(50)) {
            v.push(t);
        }
    }
    v
}

fn set_resolution(w: u32, h: u32) -> bool {
    unsafe {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            return false;
        }
        dm.dmPelsWidth = w;
        dm.dmPelsHeight = h;
        dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
        ChangeDisplaySettingsExW(PCWSTR::null(), Some(&dm), None, CDS_FULLSCREEN, None)
            == DISP_CHANGE_SUCCESSFUL
    }
}

fn restore_resolution() {
    unsafe {
        // 传 NULL DEVMODE：恢复为注册表里保存的默认设置
        let _ = ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None);
    }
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
    let m0 = enumerate_monitors()?.remove(0);
    println!("原始: {:?} dpi={} work={:?}", m0.rect, m0.dpi, m0.work_area);
    let config = ShellConfig::builder()
        .mode(ShellMode::Enhance)
        .enable_appbar(true)
        .appbar_edge(AppBarEdge::Bottom)
        .appbar_thickness(48)
        .appbar_all_monitors(false)
        .watchdog(true)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    let evs = collect(&rx, 1500);
    let initial = evs.iter().find_map(|e| match e {
        TaskbarEvent::WorkAreaChanged { allocated_rect, .. } => Some(*allocated_rect),
        _ => None,
    });
    println!("初始 AppBar 矩形: {:?}", initial);

    // ── 降低分辨率 ──
    let (nw, nh) = (2560u32, 1440u32);
    let ok = set_resolution(nw, nh);
    check(
        "切换到 2560x1440",
        ok,
        "ChangeDisplaySettingsEx(CDS_FULLSCREEN)",
    );
    if ok {
        let evs = collect(&rx, 4000);
        let mons = evs.iter().find_map(|e| match e {
            TaskbarEvent::MonitorsChanged(m) => Some(m.clone()),
            _ => None,
        });
        check(
            "收到 MonitorsChanged 且分辨率为新值",
            mons.as_ref()
                .map(|m| m[0].rect.width() == nw as i32 && m[0].rect.height() == nh as i32)
                .unwrap_or(false),
            format!("{:?}", mons.as_ref().map(|m| m[0].rect)),
        );
        let wa = evs.iter().rev().find_map(|e| match e {
            TaskbarEvent::WorkAreaChanged { allocated_rect, .. } => Some(*allocated_rect),
            _ => None,
        });
        let px = dip_to_px(48, mons.as_ref().map(|m| m[0].dpi).unwrap_or(m0.dpi));
        // AppBar 应当贴在新分辨率的底边（若有原生任务栏，位于其上方）
        let sane = wa
            .map(|r| {
                r.left == 0
                    && r.right == nw as i32
                    && r.height() == px
                    && r.bottom <= nh as i32
                    && r.bottom > nh as i32 - 3 * px
            })
            .unwrap_or(false);
        check(
            "WorkAreaChanged 按新分辨率重新计算",
            sane,
            format!("{:?} (px={px})", wa),
        );
        let now = enumerate_monitors()?.remove(0);
        check(
            "系统工作区已缩小到新分辨率内",
            now.work_area.right == nw as i32 && now.work_area.bottom < nh as i32,
            format!("{:?}", now.work_area),
        );
    }

    // ── 还原 ──
    restore_resolution();
    let evs = collect(&rx, 4000);
    let back = enumerate_monitors()?.remove(0);
    check(
        "还原分辨率",
        back.rect == m0.rect,
        format!("{:?}", back.rect),
    );
    let wa = evs.iter().rev().find_map(|e| match e {
        TaskbarEvent::WorkAreaChanged { allocated_rect, .. } => Some(*allocated_rect),
        _ => None,
    });
    check(
        "还原后 AppBar 回到原矩形",
        wa.is_some() && wa == initial,
        format!("{:?} vs initial {:?}", wa, initial),
    );

    host.shutdown();
    std::thread::sleep(Duration::from_millis(600));
    let end = enumerate_monitors()?.remove(0);
    check(
        "shutdown 后工作区还原",
        end.work_area == m0.work_area,
        format!("{:?}", end.work_area),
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
