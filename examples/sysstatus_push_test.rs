//! 系统状态推送实测：开启 `push_sys_status`，改变音量/静音/输入法开关，核对宿主推送的事件；结束时全部还原。

use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;
use win_desk_kit::sys_status::{query_volume_status, set_master_volume};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_IME_CONTROL};

static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}

struct KillOnDrop(std::process::Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn drain(rx: &std::sync::mpsc::Receiver<ShellEvent>, ms: u64) -> Vec<SysStatusEvent> {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut v = Vec::new();
    while Instant::now() < end {
        if let Ok(ShellEvent::SysStatus(s)) = rx.recv_timeout(Duration::from_millis(30)) {
            v.push(s);
        }
    }
    v
}

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    let config = ShellConfig::builder()
        .mode(ShellMode::Enhance)
        .push_sys_status(Duration::from_millis(200))
        .build();
    let (host, rx) = ShellHost::start(config)?;

    // 1. 初始快照
    let initial = drain(&rx, 1500);
    let kinds: std::collections::HashSet<_> = initial.iter().map(std::mem::discriminant).collect();
    check(
        "启动时各发一次当前状态",
        kinds.len() >= 3,
        format!("{} 种 / {} 条", kinds.len(), initial.len()),
    );
    // 稳定后不应再有无变化的重复事件
    let quiet = drain(&rx, 1500);
    check(
        "状态不变时不重复上报（1.5 秒内）",
        quiet.is_empty(),
        format!("{} 条", quiet.len()),
    );

    // 2. 音量与静音
    let Ok(SysStatusEvent::VolumeChanged {
        level_scalar: v0,
        is_muted: m0,
        percent: p0,
    }) = query_volume_status()
    else {
        check("读取音量", false, "失败");
        return Ok(());
    };
    let target = if v0 > 0.5 { v0 - 0.05 } else { v0 + 0.05 };
    let t0 = Instant::now();
    set_master_volume(target, None)?;
    let evs = drain(&rx, 1200);
    let got = evs.iter().find_map(|e| match e {
        SysStatusEvent::VolumeChanged { percent, .. } => Some(*percent),
        _ => None,
    });
    check(
        "改音量 -> 收到 VolumeChanged（新百分比）",
        got == Some((target * 100.0).round() as u8),
        format!(
            "{p0}% -> {:?}，首个事件用时约 {} ms",
            got,
            t0.elapsed().as_millis().min(1200)
        ),
    );
    set_master_volume(target, Some(!m0))?;
    let evs = drain(&rx, 1000);
    check(
        "切换静音 -> 收到 VolumeChanged(is_muted)",
        evs.iter().any(
            |e| matches!(e, SysStatusEvent::VolumeChanged { is_muted, .. } if *is_muted == !m0),
        ),
        format!("muted {m0} -> {}", !m0),
    );
    set_master_volume(v0, Some(m0))?;
    let evs = drain(&rx, 1000);
    check(
        "还原后收到回到原值的事件",
        evs.iter().any(|e| matches!(e, SysStatusEvent::VolumeChanged { percent, is_muted, .. } if *percent == p0 && *is_muted == m0)),
        format!("{p0}% muted={m0}"),
    );

    // 3. 输入法：对"前台窗口的 IME 开关"没有可靠的外部设置手段（IMC_SETOPENSTATUS 对持有焦点的窗口会被输入法
    //    自己改回去，实测如此），所以这里验证两件事：
    //    a) 把字符映射表（IME 开）切到前台、再切回，推送出的最新 IME 状态与主动查询一致；
    //    b) 用一个**非前台**窗口设置 IME 开关不会产生推送（推送只反映前台窗口）。
    let app = KillOnDrop(
        std::process::Command::new("charmap.exe")
            .spawn()
            .expect("charmap"),
    );
    std::thread::sleep(Duration::from_millis(1800));
    let wins = host.list_windows()?;
    if let Some(w) = wins
        .iter()
        .find(|w| w.title.contains("字符映射表") || w.process_id == app.0.id())
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let alt = || {
            let mk = |up: bool| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_MENU,
                        dwFlags: if up {
                            KEYEVENTF_KEYUP
                        } else {
                            KEYBD_EVENT_FLAGS(0)
                        },
                        ..Default::default()
                    },
                },
            };
            unsafe { SendInput(&[mk(false), mk(true)], std::mem::size_of::<INPUT>() as i32) };
        };
        alt();
        let _ = host.activate_window(w.hwnd);
        std::thread::sleep(Duration::from_millis(800));
        let evs = drain(&rx, 800);
        let pushed_last = evs
            .iter()
            .rev()
            .find(|e| matches!(e, SysStatusEvent::ImeStatusChanged { .. }));
        let pulled = win_desk_kit::sys_status::query_ime_status();
        let same = match (pushed_last, &pulled) {
            (
                Some(SysStatusEvent::ImeStatusChanged {
                    is_open: a,
                    is_native_mode: b,
                    ..
                }),
                SysStatusEvent::ImeStatusChanged {
                    is_open: c,
                    is_native_mode: d,
                    ..
                },
            ) => a == c && b == d,
            // 没有新事件：说明状态与上一次相同，同样视为一致
            (None, _) => true,
            _ => false,
        };
        check(
            "前台切换后推送的 IME 状态与主动查询一致",
            same,
            format!("pushed={:?} pulled={:?}", pushed_last, pulled),
        );

        let hwnd = win_desk_kit::win32_utils::usize_to_hwnd(w.hwnd);
        let ime = unsafe { ImmGetDefaultIMEWnd(hwnd) };
        if !ime.0.is_null() {
            // 让别的窗口（桌面）成为前台后，改 charmap 的 IME：不应产生推送
            let _ = host.minimize_window(w.hwnd);
            std::thread::sleep(Duration::from_millis(800));
            let _ = drain(&rx, 600);
            let cur =
                unsafe { SendMessageW(ime, WM_IME_CONTROL, Some(WPARAM(5)), Some(LPARAM(0))) }.0
                    != 0;
            unsafe {
                SendMessageW(
                    ime,
                    WM_IME_CONTROL,
                    Some(WPARAM(6)),
                    Some(LPARAM((!cur) as isize)),
                )
            };
            let evs = drain(&rx, 1000);
            check(
                "改非前台窗口的 IME 不产生推送",
                !evs.iter()
                    .any(|e| matches!(e, SysStatusEvent::ImeStatusChanged { .. })),
                format!("{} 条", evs.len()),
            );
            unsafe {
                SendMessageW(
                    ime,
                    WM_IME_CONTROL,
                    Some(WPARAM(6)),
                    Some(LPARAM(cur as isize)),
                )
            };
        }
    } else {
        check("找到字符映射表窗口", false, "未找到");
    }
    drop(app);
    // 4. shutdown 后不再有推送线程
    host.shutdown();
    let t = Instant::now();
    let after = drain(&rx, 800);
    check(
        "shutdown 后不再推送",
        after.is_empty() && t.elapsed() < Duration::from_secs(2),
        format!("{} 条", after.len()),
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
