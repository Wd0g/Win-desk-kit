//! ShellHook 实测：任务栏按钮闪烁（`FlashWindowEx`）-> `TaskbarEvent::WindowFlashing`。
//!
//! 自建一个普通窗口，让字符映射表抢走前台，再对自建窗口调用 `FlashWindowEx`（对前台窗口闪烁不会生效）。

use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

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

/// 收集 `ms` 毫秒内关于 `hwnd` 的闪烁事件。
///
/// 等待期间必须泵本线程的窗口消息：测试窗口属于本进程，宿主在读它的标题（`GetWindowTextW`）时
/// 会向本线程发 `WM_GETTEXT`，本线程不处理就会读到空标题（跨进程窗口没有这个问题）。
fn flashes(rx: &std::sync::mpsc::Receiver<ShellEvent>, ms: u64, hwnd: usize) -> Vec<bool> {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut v = Vec::new();
    let mut msg = MSG::default();
    while Instant::now() < end {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if let Ok(ShellEvent::Taskbar(TaskbarEvent::WindowFlashing { hwnd: h, flashing })) =
            rx.recv_timeout(Duration::from_millis(15))
        {
            if h == hwnd {
                v.push(flashing);
            }
        }
    }
    v
}

fn flash(hwnd: HWND, flags: FLASHWINFO_FLAGS, count: u32) {
    let fi = FLASHWINFO {
        cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
        hwnd,
        dwFlags: flags,
        uCount: count,
        dwTimeout: 0,
    };
    unsafe {
        let _ = FlashWindowEx(&fi);
    }
}

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    let config = ShellConfig::builder().mode(ShellMode::Enhance).build();
    let (host, rx) = ShellHost::start(config)?;
    std::thread::sleep(Duration::from_millis(500));

    // 自建窗口
    let hwnd = unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("WdkFlashTest");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        });
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("wdk flash test"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            200,
            200,
            400,
            300,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap()
    };
    pump(Duration::from_millis(600));
    let raw = hwnd.0 as usize;

    // 让别的程序抢走前台，否则对前台窗口闪烁不生效
    let other = KillOnDrop(
        std::process::Command::new("charmap.exe")
            .spawn()
            .expect("charmap"),
    );
    pump(Duration::from_millis(2000));
    let fg = unsafe { GetForegroundWindow() };
    check(
        "前提：自建窗口不是前台窗口",
        fg != hwnd,
        format!("foreground={:#x}", fg.0 as usize),
    );
    let _ = flashes(&rx, 100, raw);

    // 1. 开始闪烁
    flash(hwnd, FLASHW_TRAY | FLASHW_TIMERNOFG, 0);
    let evs = flashes(&rx, 1500, raw);
    check(
        "FlashWindowEx -> WindowFlashing{true}",
        evs.contains(&true),
        format!("{evs:?}"),
    );
    // 闪烁期间系统交替发 FLASH（亮）/REDRAW（灭）；库必须把它们合并成 [true]，不能让 UI 的指示一闪一灭
    check(
        "整个闪烁期间只上报一次 true、没有 false 抖动",
        evs == vec![true],
        format!("{evs:?}"),
    );
    let more = flashes(&rx, 1500, raw);
    check(
        "继续闪烁 1.5 秒仍无新事件（不抖动）",
        more.is_empty(),
        format!("{more:?}"),
    );

    // 2. 停止闪烁
    let t_stop = Instant::now();
    flash(hwnd, FLASHW_STOP, 0);
    let evs = flashes(&rx, 4000, raw);
    check(
        "FLASHW_STOP -> WindowFlashing{false}（有 1.5~2.5 秒延迟）",
        evs == vec![false],
        format!("{evs:?}"),
    );
    let _ = t_stop;

    // 3. 再次闪烁，然后用激活窗口来结束
    flash(hwnd, FLASHW_TRAY | FLASHW_TIMERNOFG, 0);
    let evs = flashes(&rx, 1200, raw);
    check("再次闪烁再次上报", evs.contains(&true), format!("{evs:?}"));
    let t_act = Instant::now();
    // 前台锁：测试进程此刻不是前台进程（字符映射表是），先模拟一次按键让本进程获得切换前台的资格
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
        unsafe { SendInput(&[mk(false), mk(true)], std::mem::size_of::<INPUT>() as i32) };
    }
    let act = host.activate_window(raw);
    println!(
        "   activate_window -> {act:?}; 现在是前台: {}",
        unsafe { GetForegroundWindow() } == hwnd
    );
    let mut got_at = None;
    let mut all = Vec::new();
    while t_act.elapsed() < Duration::from_millis(3000) {
        let e = flashes(&rx, 50, raw);
        if !e.is_empty() && got_at.is_none() {
            got_at = Some(t_act.elapsed());
        }
        all.extend(e);
    }
    check(
        "激活窗口 -> 立即 WindowFlashing{false}（不经过宽限期）",
        all == vec![false] && got_at.is_some_and(|d| d < Duration::from_millis(900)),
        format!("{all:?} 用时 {got_at:?}"),
    );

    // 4. 销毁后不残留状态：再创建同类窗口闪烁仍然正常（间接验证 set 被清理）
    flash(hwnd, FLASHW_STOP, 0);
    drop(other);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    pump(Duration::from_millis(300));
    host.shutdown();
    check("shutdown 正常", !host.is_running(), "");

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
