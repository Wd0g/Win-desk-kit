//! 睡眠/唤醒自愈与全屏检测实测。
//!
//! - 唤醒：**无法在测试里真的让机器睡眠**，所以向宿主窗口投递真实的 `WM_POWERBROADCAST`（`PBT_APMSUSPEND` /
//!   `PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND`）模拟系统通知，核对宿主的反应（Replace 模式下把被强行显示的
//!   原生任务栏重新隐藏、事件去重、延后重同步）。真实睡眠唤醒需要人工验证。
//! - 全屏：自建一个无边框铺满屏幕的窗口，对照 `SHQueryUserNotificationState` 的返回值与宿主的 `FullscreenAppChanged`。

use std::time::{Duration, Instant};
use win_desk_kit::monitor::{enumerate_monitors, system_says_fullscreen};
use win_desk_kit::prelude::*;
use win_desk_kit::taskbar::any_native_taskbar_visible;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::SHQueryUserNotificationState;
use windows::Win32::UI::WindowsAndMessaging::*;

static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}

unsafe extern "system" fn wnd_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn pump(d: Duration) {
    let end = Instant::now() + d;
    let mut msg = MSG::default();
    while Instant::now() < end {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

fn envs(rx: &std::sync::mpsc::Receiver<ShellEvent>, ms: u64) -> Vec<EnvGuardEvent> {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut v = Vec::new();
    while Instant::now() < end {
        if let Ok(ShellEvent::EnvGuard(e)) = rx.recv_timeout(Duration::from_millis(30)) {
            v.push(e);
        }
    }
    v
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
    // `--enhance`：用 Enhance 模式（宿主窗口不叫 Shell_TrayWnd）运行，用来对比 SHQueryUserNotificationState 的表现
    let enhance = std::env::args().any(|a| a == "--enhance");
    let config = ShellConfig::builder()
        .mode(if enhance {
            ShellMode::Enhance
        } else {
            ShellMode::Replace
        })
        .intercept_native_menu(false)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    std::thread::sleep(Duration::from_millis(1500));
    let _ = envs(&rx, 300);
    let host_hwnd = HWND(host.host_hwnd() as *mut _);

    // ───── 睡眠 / 唤醒 ─────
    println!("== 睡眠/唤醒（模拟系统消息）==");
    if enhance {
        println!("(Enhance 模式：跳过睡眠/唤醒部分)");
    }
    check(
        "起始：原生任务栏已隐藏",
        enhance || !any_native_taskbar_visible(),
        "",
    );
    unsafe {
        let _ = PostMessageW(Some(host_hwnd), 0x0218, WPARAM(0x0004), LPARAM(0));
    }
    let evs = envs(&rx, 600);
    check(
        "PBT_APMSUSPEND -> SystemSuspending",
        evs.contains(&EnvGuardEvent::SystemSuspending),
        format!("{evs:?}"),
    );

    // 唤醒期间资源管理器可能把任务栏重新显示出来：模拟之
    let (nat, _) = {
        let mut v = Vec::new();
        unsafe extern "system" fn proc(h: HWND, lp: LPARAM) -> windows::core::BOOL {
            let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
            if win_desk_kit::win32_utils::get_window_class(h) == "Shell_TrayWnd" {
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
                if pid != std::process::id() {
                    v.push(h);
                }
            }
            windows::core::BOOL(1)
        }
        unsafe {
            let _ = EnumWindows(Some(proc), LPARAM(&mut v as *mut _ as isize));
        }
        (v, ())
    };
    for h in &nat {
        unsafe {
            let _ = ShowWindow(*h, SW_SHOW);
        }
    }
    check(
        "模拟唤醒：原生任务栏被重新显示",
        any_native_taskbar_visible(),
        "",
    );
    let t0 = Instant::now();
    unsafe {
        let _ = PostMessageW(Some(host_hwnd), 0x0218, WPARAM(0x0012), LPARAM(0)); // RESUMEAUTOMATIC
        let _ = PostMessageW(Some(host_hwnd), 0x0218, WPARAM(0x0007), LPARAM(0));
        // RESUMESUSPEND（同一次唤醒的第二条）
    }
    let mut hidden_after = None;
    while t0.elapsed() < Duration::from_secs(3) {
        if !any_native_taskbar_visible() {
            hidden_after = Some(t0.elapsed());
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !enhance {
        check(
            "唤醒后原生任务栏被重新隐藏",
            hidden_after.is_some(),
            format!("{:?}", hidden_after),
        );
    } else {
        // Enhance 不隐藏原生任务栏，库也不应该去隐藏它
        check(
            "Enhance 模式下唤醒不会去隐藏原生任务栏",
            hidden_after.is_none(),
            format!("{:?}", hidden_after),
        );
    }
    let evs = envs(&rx, 4500); // 覆盖 3 秒后的延后重同步
    let resumed = evs
        .iter()
        .filter(|e| **e == EnvGuardEvent::SystemResumed)
        .count();
    check(
        "同一次唤醒的两条消息只产生 1 个 SystemResumed",
        resumed == 1,
        format!("{resumed} 个"),
    );
    check(
        if enhance {
            "延后重同步之后原生任务栏仍可见"
        } else {
            "延后重同步之后原生任务栏仍是隐藏的"
        },
        any_native_taskbar_visible() == enhance,
        "",
    );
    // 第二次唤醒应当可以再次处理（pending 标志已被计时器清除）
    unsafe {
        let _ = PostMessageW(Some(host_hwnd), 0x0218, WPARAM(0x0012), LPARAM(0));
    }
    let evs = envs(&rx, 500);
    check(
        "第二次唤醒再次触发",
        evs.contains(&EnvGuardEvent::SystemResumed),
        format!("{evs:?}"),
    );
    let _ = envs(&rx, 3600);

    // ───── 全屏 ─────
    println!("== 全屏检测 ==");
    let mons = enumerate_monitors()?;
    let m = &mons[0];
    let quns = |label: &str| {
        let s = unsafe { SHQueryUserNotificationState() }
            .map(|s| s.0)
            .unwrap_or(-1);
        println!(
            "   {label}: SHQueryUserNotificationState = {s} -> system_says_fullscreen={}",
            system_says_fullscreen()
        );
        s
    };
    let base = quns("基线");
    // Replace 模式下宿主窗口占用了 Shell_TrayWnd，而 SHQueryUserNotificationState 正是向 Shell_TrayWnd 询问，
    // 所以拿不到有效答案（实测返回 0）；此时库回退到几何判断。Enhance 模式下它可用。
    if enhance {
        check(
            "基线不是全屏（QUNS）",
            !system_says_fullscreen(),
            format!("state={base}"),
        );
    } else {
        check(
            "Replace 模式下 QUNS 不可用（返回无效值 0），库回退到几何判断",
            base == 0,
            format!("state={base}"),
        );
    }
    let _ = envs(&rx, 100);
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("WdkFsTest");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let win = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("fs"),
            WS_POPUP | WS_VISIBLE,
            m.rect.left,
            m.rect.top,
            m.rect.width(),
            m.rect.height(),
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        // 前台锁：本进程不是用户正在操作的进程时 SetForegroundWindow 会被拒绝，窗口就不会成为前台窗口，
        // 全屏检测（看的是前台窗口）自然什么都看不到。先模拟一次按键获得切换前台的资格，并核对结果
        {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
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
            SendInput(&[mk(false), mk(true)], std::mem::size_of::<INPUT>() as i32);
        }
        let _ = SetForegroundWindow(win);
        pump(Duration::from_millis(2500));
        let is_fg = GetForegroundWindow() == win;
        println!("   全屏窗口是否成为前台窗口: {is_fg}");
        if !is_fg {
            println!(
                "[SKIP] 全屏窗口没能成为前台窗口（前台锁），全屏检测的结果不可信，跳过这一部分"
            );
            let _ = DestroyWindow(win);
            host.shutdown();
            let fails = FAILS;
            println!(
                "\n{}",
                if fails == 0 {
                    "ALL PASS (全屏部分已跳过)".to_string()
                } else {
                    format!("{fails} FAILED")
                }
            );
            return Ok(());
        }
        let during = quns("无边框铺满屏幕的窗口");
        if enhance {
            // `QUNS` 的基线应当是 5（接受通知）。基线不是 5 时（实测：Windows 10 22H2 虚拟机里基线就是 6 = QUIET_TIME，
            // 且全屏窗口期间仍是 6，原因没有查明），系统给不出区分"是否全屏"的信号，这条断言没有意义，跳过并说明。
            // 库本身不受影响：全屏检测以几何判断为主，`QUNS` 只是补充（见下面 FullscreenAppChanged 的断言）。
            if base != 5 {
                println!("[SKIP] 基线 QUNS={base}（不是 5），系统在此环境下无法通过 QUNS 区分全屏，跳过这条断言；几何判断仍然生效");
            } else {
                check(
                    "全屏窗口期间系统判定为全屏（QUNS ∈ 2..=4）",
                    (2..=4).contains(&during),
                    format!("state={during}"),
                );
            }
        }
        let evs = envs(&rx, 100);
        check(
            "宿主发出 FullscreenAppChanged{true}",
            evs.iter().any(|e| matches!(e, EnvGuardEvent::FullscreenAppChanged { is_fullscreen: true, monitor_id } if *monitor_id == m.id)),
            format!("{evs:?}"),
        );
        let n_true = evs
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    EnvGuardEvent::FullscreenAppChanged {
                        is_fullscreen: true,
                        ..
                    }
                )
            })
            .count();
        check(
            "同一次全屏只上报一次（去重）",
            n_true == 1,
            format!("{n_true} 次"),
        );
        let _ = DestroyWindow(win);
        pump(Duration::from_millis(1800));
        let after = quns("窗口关闭后");
        let evs = envs(&rx, 100);
        check(
            "宿主发出 FullscreenAppChanged{false}",
            evs.iter().any(|e| {
                matches!(
                    e,
                    EnvGuardEvent::FullscreenAppChanged {
                        is_fullscreen: false,
                        ..
                    }
                )
            }),
            format!("{evs:?}"),
        );
        if enhance {
            check(
                "关闭后 QUNS 恢复为非全屏",
                !system_says_fullscreen(),
                format!("state={after}"),
            );
        }
    }
    host.shutdown();
    std::thread::sleep(Duration::from_millis(500));
    check(
        "shutdown 后原生任务栏恢复可见",
        any_native_taskbar_visible(),
        "",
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
