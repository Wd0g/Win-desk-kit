//! Replace 模式工作区实测：原生任务栏设为"自动隐藏"、自绘条停靠边与原生任务栏不同、其他程序占用了工作区、
//! 崩溃（panic / abort，有无看门狗）后的还原。
//!
//! **会临时改变系统状态**：通过 `ABM_SETSTATE` 切换"自动隐藏任务栏"、用 `SPI_SETWORKAREA` 改工作区、
//! 隐藏原生任务栏。结束时会还原自动隐藏设置并校验；若中途被强杀，运行 `win-desk-watchdog.exe --restore`，
//! 并把任务栏设置里的"自动隐藏"改回即可。
//!
//! 需要先构建所有示例（`cargo build --examples --all-features`）。
//!
//! 实测中发现并修掉的两个问题，在这里都有专门的断言：
//! - 用 `SPIF_SENDCHANGE` 设置工作区会让 explorer 在不到 1 秒内撤销，库每秒重设一次，工作区在两个值之间"拉锯"
//!   → 断言"预留后 3.5 秒内工作区一次都不变化"；
//! - 不广播时已经最大化的窗口不会自己调整 → 断言"启动前就最大化的窗口会跟着调整，退出时又还原"。

use std::path::PathBuf;
use std::time::{Duration, Instant};
use win_desk_kit::config::ScreenRect;
use win_desk_kit::monitor::{enumerate_monitors, set_work_area};
use win_desk_kit::prelude::*;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_GETSTATE, ABM_SETSTATE, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect};

static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}

fn primary() -> (ScreenRect, ScreenRect) {
    let m = enumerate_monitors()
        .unwrap()
        .into_iter()
        .find(|m| m.is_primary)
        .expect("primary monitor");
    (m.rect, m.work_area)
}

fn primary_dpi() -> u32 {
    enumerate_monitors()
        .unwrap()
        .into_iter()
        .find(|m| m.is_primary)
        .expect("primary monitor")
        .dpi
}

fn work() -> ScreenRect {
    primary().1
}

/// 轮询直到工作区等于 `want`（最多 `ms` 毫秒）；返回最终值与是否达到
fn wait_work(want: ScreenRect, ms: u64) -> (ScreenRect, bool) {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        let w = work();
        if w == want {
            return (w, true);
        }
        if Instant::now() >= end {
            return (w, false);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 在 `ms` 毫秒内每 50ms 采样一次工作区，返回观察到的**不同取值个数**（1 = 完全稳定）
fn distinct_values(ms: u64) -> usize {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut seen: Vec<ScreenRect> = Vec::new();
    while Instant::now() < end {
        let w = work();
        if !seen.contains(&w) {
            seen.push(w);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    seen.len()
}

/// `ABM_GETSTATE` / `ABM_SETSTATE`：只有在**没有 Replace 宿主运行**时才能用
/// （这些消息发给第一个 `Shell_TrayWnd`，宿主运行时那是宿主自己的窗口）
fn taskbar_state() -> usize {
    let mut d = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    d.hWnd = unsafe { FindWindowW(windows::core::w!("Shell_TrayWnd"), None) }.unwrap_or_default();
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) }
}

fn set_autohide(on: bool) {
    let mut d = APPBARDATA {
        cbSize: std::mem::size_of::<APPBARDATA>() as u32,
        ..Default::default()
    };
    d.hWnd = unsafe { FindWindowW(windows::core::w!("Shell_TrayWnd"), None) }.unwrap_or_default();
    d.lParam = LPARAM(if on { 1 } else { 2 }); // ABS_AUTOHIDE / ABS_ALWAYSONTOP
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) };
    std::thread::sleep(Duration::from_millis(1200));
}

fn state_dir() -> PathBuf {
    std::env::temp_dir().join("win-desk-kit")
}

fn state_files() -> Vec<PathBuf> {
    std::fs::read_dir(state_dir())
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("workarea-"))
                })
                .collect()
        })
        .unwrap_or_default()
}

struct KillOnDrop(std::process::Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// 找某个进程的第一个可见顶层窗口
fn find_window_of_pid(pid: u32) -> HWND {
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
    };
    struct S {
        pid: u32,
        found: HWND,
    }
    unsafe extern "system" fn proc(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let s = unsafe { &mut *(lp.0 as *mut S) };
        let mut p = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
        if p == s.pid && unsafe { IsWindowVisible(h) }.as_bool() {
            s.found = h;
            return windows::core::BOOL(0);
        }
        windows::core::BOOL(1)
    }
    let mut s = S {
        pid,
        found: HWND::default(),
    };
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut s as *mut _ as isize));
    }
    s.found
}

fn window_bottom(h: HWND) -> i32 {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut r);
    }
    r.bottom
}

fn events_until<F: Fn(&ShellEvent) -> bool>(
    rx: &std::sync::mpsc::Receiver<ShellEvent>,
    ms: u64,
    f: F,
) -> Option<ShellEvent> {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if let Ok(e) = rx.recv_timeout(Duration::from_millis(50)) {
            if f(&e) {
                return Some(e);
            }
        }
    }
    None
}

fn strip_of(ev: Option<ShellEvent>) -> Option<ScreenRect> {
    match ev {
        Some(ShellEvent::Taskbar(TaskbarEvent::WorkAreaChanged { allocated_rect, .. })) => {
            Some(allocated_rect)
        }
        _ => None,
    }
}

fn replace_config(edge: AppBarEdge, watchdog: bool) -> ShellConfig {
    ShellConfig::builder()
        .mode(ShellMode::Replace)
        .appbar_edge(edge)
        .appbar_thickness(48)
        .appbar_all_monitors(false)
        .watchdog(watchdog)
        .build()
}

fn watchdog_exe() -> PathBuf {
    std::env::current_exe()
        .unwrap()
        .with_file_name("..")
        .join("win-desk-watchdog.exe")
}

fn run_restore() -> Option<i32> {
    std::process::Command::new(watchdog_exe())
        .arg("--restore")
        .status()
        .ok()
        .and_then(|s| s.code())
}

/// 子进程模式：以 Replace 模式启动宿主，等工作区被预留后按要求崩溃
fn child(mode: &str, watchdog: bool) {
    let (host, rx) = ShellHost::start(replace_config(AppBarEdge::Bottom, watchdog)).expect("start");
    let _ = events_until(&rx, 3000, |e| {
        matches!(e, ShellEvent::Taskbar(TaskbarEvent::WorkAreaChanged { .. }))
    });
    std::thread::sleep(Duration::from_millis(1500));
    println!("CHILD reserved work area = {:?}", work());
    std::mem::forget(host); // 不让 Drop 帮忙恢复，模拟真正的崩溃
    match mode {
        "panic" => panic!("故意的 panic：工作区应由 panic 钩子还原"),
        "abort" => std::process::abort(),
        _ => {}
    }
}

/// 运行崩溃子进程，等它退出，再留出时间让看门狗还原。
///
/// 注意：`abort` 会触发 Windows 错误报告，进程要过几秒才真正消失，期间线程被冻结。
fn run_child(mode: &str, watchdog: bool) -> (ScreenRect, Vec<PathBuf>) {
    let mut args = vec!["--child".to_string(), mode.to_string()];
    if watchdog {
        args.push("--watchdog".into());
    }
    let mut c = std::process::Command::new(std::env::current_exe().unwrap())
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn child");
    let _ = c.wait();
    std::thread::sleep(Duration::from_millis(3500));
    (work(), state_files())
}

#[path = "common/mod.rs"]
mod common;

fn main() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--child") {
        child(&args[i + 1], args.iter().any(|a| a == "--watchdog"));
        return;
    }
    common::refuse_if_fullscreen_app();

    // ── 保存并最终还原用户的设置 ──
    let (mon, orig_work) = primary();
    let orig_state = taskbar_state();
    println!("初始：显示器 {mon:?}，工作区 {orig_work:?}，ABM_GETSTATE={orig_state}");
    // 两个不同的厚度：原生任务栏占用的（借用预留时用它），和我们自己预留时用的 48 DIP 换算后的像素。
    // 在 150% DPI 的 Win11 上两者都是 72；在 100% DPI 的 Win10 上分别是 40 和 48，所以不能混用。
    let native_px = mon.bottom - orig_work.bottom;
    let ours_px = win_desk_kit::monitor::dip_to_px(48, primary_dpi());
    let bar = ScreenRect::new(mon.left, mon.bottom - ours_px, mon.right, mon.bottom);
    let reserved_bottom = ScreenRect::new(mon.left, mon.top, mon.right, mon.bottom - ours_px);
    let reserved_top = ScreenRect::new(mon.left, mon.top + ours_px, mon.right, mon.bottom);
    if orig_state != 0
        || native_px <= 0
        || orig_work != ScreenRect::new(mon.left, mon.top, mon.right, mon.bottom - native_px)
    {
        println!("前提不满足（需要：任务栏在底部、未自动隐藏）——不做会改系统状态的测试");
        return;
    }
    println!("原生任务栏 {native_px}px；我们自己预留时用 {ours_px}px（48 DIP）");
    let _ = std::fs::remove_dir_all(state_dir());

    // ═════════ A. 自动隐藏 + 自绘条在底部：原先不预留，现在要自己预留 ═════════
    println!("\n== A. 原生任务栏自动隐藏，自绘条在底部 ==");
    set_autohide(true);
    check(
        "前提：自动隐藏后工作区变成整屏（没有预留）",
        work() == mon,
        format!("{:?}", work()),
    );
    // 校准平台行为（不涉及本库）：explorer 在原生任务栏窗口被隐藏再显示之后，还留不留着"没有注册 AppBar 的原始工作区预留"？
    // 实测：Windows 11 留着；Windows 10 22H2 会丢掉。库 shutdown 时恢复原生任务栏，所以这决定了 shutdown 之后
    // "别人的右侧 100px"还在不在——这是 explorer 的行为，不是库的撤销逻辑（那部分由单元测试
    // `edits_diff_and_undo_only_touch_our_edges` 覆盖）。先测出来，再据此设定 E 的期望。
    let keeps_foreign = {
        let other = ScreenRect::new(mon.left, mon.top, mon.right - 100, mon.bottom);
        let _ = set_work_area(other);
        std::thread::sleep(Duration::from_millis(500));
        let _ = win_desk_kit::taskbar::set_native_taskbar_hidden(true);
        std::thread::sleep(Duration::from_millis(1500));
        let _ = win_desk_kit::taskbar::set_native_taskbar_hidden(false);
        std::thread::sleep(Duration::from_millis(2000));
        let kept = work() == other;
        let _ = set_work_area(mon);
        std::thread::sleep(Duration::from_millis(500));
        kept
    };
    println!(
        "平台行为（与本库无关）：原生任务栏隐藏再显示之后，explorer {}没有注册 AppBar 的右侧预留",
        if keeps_foreign { "保留" } else { "丢弃" }
    );
    // 启动前就已经最大化的窗口（用户最常见的状态）
    let app = KillOnDrop(
        std::process::Command::new("regedit.exe")
            .spawn()
            .expect("regedit"),
    );
    std::thread::sleep(Duration::from_millis(2000));
    let app_hwnd = find_window_of_pid(app.0.id());
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
            app_hwnd,
            windows::Win32::UI::WindowsAndMessaging::SW_MAXIMIZE,
        );
    }
    std::thread::sleep(Duration::from_millis(800));
    let before_bottom = window_bottom(app_hwnd);
    check(
        "前提：启动前窗口已最大化，盖满整屏",
        before_bottom >= mon.bottom,
        format!("bottom={before_bottom}"),
    );
    {
        let (host, rx) = ShellHost::start(replace_config(AppBarEdge::Bottom, true)).unwrap();
        let strip = strip_of(events_until(&rx, 3000, |e| {
            matches!(e, ShellEvent::Taskbar(TaskbarEvent::WorkAreaChanged { .. }))
        }));
        check(
            "WorkAreaChanged 报告的条带是底部 72px",
            strip == Some(bar),
            format!("{strip:?}"),
        );
        let (w, ok) = wait_work(reserved_bottom, 3000);
        check("库真的预留了工作区（底部少 72px）", ok, format!("{w:?}"));
        check(
            "写入了给看门狗用的状态文件",
            !state_files().is_empty(),
            format!("{} 个", state_files().len()),
        );

        // 回归：之前 explorer 会在不到 1 秒内撤销预留、库每秒重设，工作区在两个值之间拉锯
        let n = distinct_values(3500);
        check(
            "预留之后 3.5 秒内工作区稳定，不拉锯",
            n == 1,
            format!("观察到 {n} 种取值"),
        );

        // 回归：已经最大化的窗口必须跟着调整，不能盖住自绘条
        std::thread::sleep(Duration::from_millis(500));
        let b = window_bottom(app_hwnd);
        // 最大化窗口的外框会比工作区多出约 11 个像素的不可见边框，留 14px 余量
        check(
            "启动前就已最大化的窗口跟着缩了，不盖住自绘条",
            b <= reserved_bottom.bottom + 14,
            format!(
                "窗口 bottom {before_bottom} -> {b}，工作区 bottom={}，自绘条 top={}",
                reserved_bottom.bottom, bar.top
            ),
        );

        // D1. 外部（模拟 explorer）把工作区改回整屏：下一轮校验应重新预留
        let _ = set_work_area(mon);
        let immediately = work();
        let (w, ok) = wait_work(reserved_bottom, 4000);
        check(
            "外部把工作区改回整屏后，库在 ≤4 秒内重新预留",
            immediately == mon && ok,
            format!("改后立即读到 {immediately:?}（需为整屏，否则这条检查没有意义），随后 {w:?}"),
        );

        // E. 别的程序（模拟 AppBar）在我们运行期间占用了右侧 100px：必须保留，而且我们的底部预留也不能丢
        let cur = work();
        let with_other = ScreenRect::new(cur.left, cur.top, cur.right - 100, cur.bottom);
        let _ = set_work_area(with_other);
        let immediately = work();
        std::thread::sleep(Duration::from_millis(2500));
        let after = work();
        check(
            "E. 别的程序占用右侧 100px 后，库不覆盖它，也没丢自己的底部预留",
            immediately == with_other && after == with_other,
            format!("改后立即 {immediately:?}，2.5 秒后 {after:?}"),
        );

        host.shutdown();
        // shutdown 只撤销我们那条底部边；右侧 100px 是别人的，必须留着
        let want = if keeps_foreign {
            ScreenRect::new(mon.left, mon.top, mon.right - 100, mon.bottom)
        } else {
            mon
        };
        let (w, ok) = wait_work(want, 2000);
        check(
            if keeps_foreign {
                "E. shutdown 只撤销我们的底部预留，别人的右侧 100px 保留"
            } else {
                "E. shutdown 撤销了我们的底部预留（本系统的 explorer 恢复任务栏时会丢掉没有注册 AppBar 的右侧预留，所以右侧 100px 随之消失，这是平台行为）"
            },
            ok,
            format!("{w:?}"),
        );
        // 清理模拟的"别人的预留"
        let _ = set_work_area(mon);
    }
    let (w, ok) = wait_work(mon, 2000);
    check("清理后工作区为整屏", ok, format!("{w:?}"));
    std::thread::sleep(Duration::from_millis(500));
    let after_bottom = window_bottom(app_hwnd);
    check(
        "退出/清理后最大化窗口回到整屏尺寸",
        after_bottom >= mon.bottom,
        format!("窗口 bottom={after_bottom}"),
    );
    check(
        "状态文件已清理",
        state_files().is_empty(),
        format!("{} 个", state_files().len()),
    );
    drop(app);
    set_autohide(false);
    check(
        "自动隐藏已还原，工作区回到初始值",
        work() == orig_work,
        format!("{:?}", work()),
    );

    // ═════════ B. 不自动隐藏、自绘条在顶部：原生在底部，要释放底部死区 ═════════
    println!("\n== B. 原生任务栏在底部，自绘条在顶部 ==");
    {
        let (host, rx) = ShellHost::start(replace_config(AppBarEdge::Top, true)).unwrap();
        let strip = strip_of(events_until(&rx, 3000, |e| {
            matches!(e, ShellEvent::Taskbar(TaskbarEvent::WorkAreaChanged { .. }))
        }));
        check(
            &format!("条带是顶部 {ours_px}px"),
            strip
                == Some(ScreenRect::new(
                    mon.left,
                    mon.top,
                    mon.right,
                    mon.top + ours_px,
                )),
            format!("{strip:?}"),
        );
        let (w, ok) = wait_work(reserved_top, 3000);
        check(
            "顶部被预留，底部被原生任务栏隐藏后留下的死区已释放",
            ok,
            format!("{w:?}"),
        );
        let n = distinct_values(3000);
        check("稳定，不拉锯", n == 1, format!("观察到 {n} 种取值"));
        host.shutdown();
    }
    let (w, ok) = wait_work(orig_work, 2000);
    check(
        "shutdown 后恢复为原生任务栏的预留（底部 72px）",
        ok,
        format!("{w:?}"),
    );

    // ═════════ B2. 对照：与原生任务栏同一边，不应改工作区 ═════════
    println!("\n== B2. 对照：原生任务栏在底部，自绘条也在底部（借用原生预留） ==");
    {
        let (host, _rx) = ShellHost::start(replace_config(AppBarEdge::Bottom, true)).unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        check(
            "工作区没有被改动",
            work() == orig_work,
            format!("{:?}", work()),
        );
        check(
            "没有写状态文件（没有需要还原的东西）",
            state_files().is_empty(),
            "",
        );
        host.shutdown();
    }
    check(
        "shutdown 后工作区不变",
        work() == orig_work,
        format!("{:?}", work()),
    );

    // ═════════ C. 崩溃 ═════════
    println!("\n== C. 崩溃后的还原（自动隐藏已打开，子进程崩溃）==");
    for (mode, wd, label, expect_restored) in [
        ("panic", false, "panic，无看门狗（进程内 panic 钩子）", true),
        ("abort", true, "abort，有看门狗（看门狗读状态文件）", true),
        ("abort", false, "abort，无看门狗（无人兜底）", false),
    ] {
        set_autohide(true);
        let (w, files) = run_child(mode, wd);
        let restored = w == mon;
        check(
            &format!(
                "{label}：工作区{}",
                if expect_restored {
                    "已还原"
                } else {
                    "仍被预留（已知限制）"
                }
            ),
            restored == expect_restored,
            format!("{w:?}，状态文件 {} 个", files.len()),
        );
        if expect_restored {
            check(
                "  状态文件已清理",
                files.is_empty(),
                format!("{} 个", files.len()),
            );
        } else {
            check(
                "  状态文件留存，可供 --restore 使用",
                !files.is_empty(),
                format!("{} 个", files.len()),
            );
            let code = run_restore();
            std::thread::sleep(Duration::from_millis(1500));
            check(
                "  win-desk-watchdog --restore 后工作区还原",
                work() == mon && state_files().is_empty(),
                format!(
                    "{:?}，状态文件 {} 个，退出码 {code:?}",
                    work(),
                    state_files().len()
                ),
            );
        }
        // 清理：确保原生任务栏恢复、自动隐藏还原
        let _ = run_restore();
        set_autohide(false);
        let _ = set_work_area(orig_work);
        std::thread::sleep(Duration::from_millis(800));
    }

    // ── 最终校验：用户设置完全还原 ──
    let final_state = taskbar_state();
    let final_work = work();
    check(
        "用户的任务栏设置与工作区完全还原",
        final_state == orig_state && final_work == orig_work && state_files().is_empty(),
        format!("GETSTATE {orig_state}->{final_state}，工作区 {orig_work:?}->{final_work:?}"),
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
}
