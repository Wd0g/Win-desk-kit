//! 多显示器真机测试：`appbar_all_monitors` 的默认值是 `true`，而其他所有示例都用 `false`（只管主屏），
//! 所以这条默认路径之前从没有在真实的多显示器环境里跑过。
//!
//! 需要至少两块显示器，否则输出 `[SKIP]` 并退出（不做任何改动）。两块屏按**从左到右**排序，0 号最左。
//! 前提：原生任务栏在两块屏的底部、未自动隐藏。
//!
//! 会临时：隐藏原生任务栏（含副屏的 `Shell_SecondaryTrayWnd`）、切换"自动隐藏任务栏"、改工作区、启动 `appbar_client`。
//! 结束时还原并校验。前台有全屏程序时拒绝运行。需要先构建所有示例。
//!
//! 覆盖：
//! - M1 Enhance 下真 AppBar：两块屏各注册一个，工作区各减 48px，`shutdown` 后各自还原
//! - M2 Replace 借用原生预留：主/副任务栏都被隐藏，工作区不变，事件覆盖两块屏，`shutdown` 后任务栏都恢复
//! - M3 Replace + 原生自动隐藏：每块屏各自预留，稳定、不拉锯，`shutdown` 后两块屏都还原
//! - M4 第三方 AppBar 停靠在第二块屏：只影响那一块屏
//! - M5 宿主崩溃（abort + 看门狗 / panic）：两块屏的预留都被还原

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use win_desk_kit::config::ScreenRect;
use win_desk_kit::events::MonitorInfo;
use win_desk_kit::monitor::{dip_to_px, enumerate_monitors};
use win_desk_kit::prelude::*;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_GETSTATE, ABM_SETSTATE, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible,
};

#[path = "common/mod.rs"]
mod common;

static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}

fn sr(l: i32, t: i32, r: i32, b: i32) -> ScreenRect {
    ScreenRect::new(l, t, r, b)
}

/// 所有显示器，按从左到右排序
fn monitors() -> Vec<MonitorInfo> {
    let mut v = enumerate_monitors().unwrap();
    v.sort_by_key(|m| m.rect.left);
    v
}

fn works() -> Vec<ScreenRect> {
    monitors().iter().map(|m| m.work_area).collect()
}

fn wait_works(want: &[ScreenRect], ms: u64) -> (Vec<ScreenRect>, bool) {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        let w = works();
        if w == want || Instant::now() >= end {
            let ok = w == want;
            return (w, ok);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 在 `ms` 毫秒内观察各显示器工作区的不同取值组合数（1 = 完全稳定）
fn distinct_states(ms: u64) -> usize {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut seen: Vec<Vec<ScreenRect>> = Vec::new();
    while Instant::now() < end {
        let w = works();
        if !seen.contains(&w) {
            seen.push(w);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    seen.len()
}

fn bottom_apps(w: &[ScreenRect], px: i32, mons: &[MonitorInfo]) -> Vec<ScreenRect> {
    // 在各自工作区的基础上，再从底部去掉 px
    w.iter()
        .zip(mons)
        .map(|(w, _)| sr(w.left, w.top, w.right, w.bottom - px))
        .collect()
}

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
    d.lParam = LPARAM(if on { 1 } else { 2 });
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) };
    std::thread::sleep(Duration::from_millis(1500));
}

/// 本进程之外的、explorer 的任务栏窗口：(类名, 是否可见)
fn native_taskbars() -> Vec<(String, bool)> {
    struct S {
        me: u32,
        out: Vec<(String, bool)>,
    }
    unsafe extern "system" fn proc(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        let s = unsafe { &mut *(lp.0 as *mut S) };
        let mut buf = [0u16; 64];
        let n = unsafe { GetClassNameW(h, &mut buf) } as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        if class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd" {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            if pid != s.me {
                s.out.push((class, unsafe { IsWindowVisible(h) }.as_bool()));
            }
        }
        windows::core::BOOL(1)
    }
    let mut s = S {
        me: std::process::id(),
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut s as *mut _ as isize));
    }
    s.out
}

fn state_files() -> usize {
    std::fs::read_dir(std::env::temp_dir().join("win-desk-kit"))
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("workarea-"))
                .count()
        })
        .unwrap_or(0)
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn run_restore() {
    let _ = Command::new(exe_dir().join("..").join("win-desk-watchdog.exe"))
        .arg("--restore")
        .status();
}

fn config(mode: ShellMode, watchdog: bool) -> ShellConfig {
    ShellConfig::builder()
        .mode(mode)
        .enable_appbar(true)
        .appbar_edge(AppBarEdge::Bottom)
        .appbar_thickness(48)
        .appbar_all_monitors(true) // 默认值，这正是要测的路径
        .watchdog(watchdog)
        .build()
}

/// 收集一段时间内每块显示器最近一次 `WorkAreaChanged` 的条带
fn collect_strips(rx: &Receiver<ShellEvent>, ms: u64) -> HashMap<usize, ScreenRect> {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut m = HashMap::new();
    while Instant::now() < end {
        if let Ok(ShellEvent::Taskbar(TaskbarEvent::WorkAreaChanged {
            monitor_id,
            allocated_rect,
            ..
        })) = rx.recv_timeout(Duration::from_millis(40))
        {
            m.insert(monitor_id, allocated_rect);
        }
    }
    m
}

struct Client {
    child: Child,
    lines: Receiver<String>,
    seen: Vec<String>,
}

impl Client {
    fn spawn(args: &[&str]) -> Self {
        let mut child = Command::new(exe_dir().join("appbar_client.exe"))
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("启动 appbar_client（先 cargo build --examples）");
        let out = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(l).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            lines: rx,
            seen: Vec::new(),
        }
    }

    fn wait_line(&mut self, pat: &str, ms: u64) -> Option<String> {
        if let Some(l) = self.seen.iter().find(|l| l.contains(pat)) {
            return Some(l.clone());
        }
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            if let Ok(l) = self.lines.recv_timeout(Duration::from_millis(50)) {
                let hit = l.contains(pat);
                self.seen.push(l.clone());
                if hit {
                    return Some(l);
                }
            }
        }
        None
    }

    fn finish(mut self) {
        let _ = self.child.wait();
    }
}

/// 子进程模式：以 Replace 模式启动宿主（所有显示器），预留好后按要求崩溃
fn child_host(mode: &str, watchdog: bool) {
    let (host, _rx) = ShellHost::start(config(ShellMode::Replace, watchdog)).expect("start");
    std::thread::sleep(Duration::from_millis(5000));
    std::mem::forget(host);
    match mode {
        "panic" => panic!("故意的 panic"),
        _ => std::process::abort(),
    }
}

fn main() {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--child-host") {
        child_host(&args[i + 1], args.iter().any(|a| a == "--watchdog"));
        return;
    }
    common::refuse_if_fullscreen_app();

    let mons = monitors();
    println!("显示器 {} 块：", mons.len());
    for m in &mons {
        println!(
            "   id={} {} rect={:?} work={:?} dpi={}",
            m.id, m.device_name, m.rect, m.work_area, m.dpi
        );
    }
    if mons.len() < 2 {
        println!(
            "[SKIP] 只有 {} 块显示器，这个测试需要至少两块，什么也没做",
            mons.len()
        );
        return;
    }
    let (m0, m1) = (mons[0].clone(), mons[1].clone());
    let orig = works();
    let orig_state = taskbar_state();
    let native_px: Vec<i32> = mons
        .iter()
        .map(|m| m.rect.bottom - m.work_area.bottom)
        .collect();
    println!("ABM_GETSTATE={orig_state}，两块屏的原生任务栏厚度 = {native_px:?}");
    if orig_state != 0
        || native_px.iter().any(|&p| p <= 0)
        || mons.iter().any(|m| m.work_area.top != m.rect.top)
    {
        println!("前提不满足（需要：两块屏的任务栏都在底部、未自动隐藏）——不做会改系统状态的测试");
        return;
    }
    let ours_px: Vec<i32> = mons.iter().map(|m| dip_to_px(48, m.dpi)).collect();
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("win-desk-kit"));
    let tb0 = native_taskbars();
    check(
        "前提：explorer 的任务栏窗口都可见（主 + 副）",
        tb0.len() >= 2 && tb0.iter().all(|t| t.1),
        format!("{tb0:?}"),
    );

    // ═════════ M1. Enhance：两块屏各注册一个真 AppBar ═════════
    println!("\n== M1. Enhance 模式，appbar_all_monitors=true ==");
    {
        let (host, rx) = ShellHost::start(config(ShellMode::Enhance, true)).unwrap();
        let strips = collect_strips(&rx, 2500);
        check(
            "两块屏都收到了 WorkAreaChanged",
            strips.contains_key(&m0.id) && strips.contains_key(&m1.id),
            format!("{strips:?}"),
        );
        let want: Vec<ScreenRect> = orig
            .iter()
            .zip(&ours_px)
            .map(|(w, p)| sr(w.left, w.top, w.right, w.bottom - p))
            .collect();
        let (w, ok) = wait_works(&want, 3000);
        check("每块屏的工作区各自再少 48 DIP", ok, format!("{w:?}"));
        host.shutdown();
    }
    let (w, ok) = wait_works(&orig, 3000);
    check("shutdown 后两块屏都还原", ok, format!("{w:?}"));

    // ═════════ M2. Replace 借用原生预留 ═════════
    println!("\n== M2. Replace 模式（借用原生预留），appbar_all_monitors=true ==");
    {
        let (host, rx) = ShellHost::start(config(ShellMode::Replace, true)).unwrap();
        let strips = collect_strips(&rx, 3000);
        check(
            "两块屏都收到了 WorkAreaChanged",
            strips.contains_key(&m0.id) && strips.contains_key(&m1.id),
            format!("{strips:?}"),
        );
        for (i, m) in [&m0, &m1].iter().enumerate() {
            let want = sr(
                m.rect.left,
                m.rect.bottom - native_px[i],
                m.rect.right,
                m.rect.bottom,
            );
            check(
                &format!("{} 号屏的条带 = 原生任务栏腾出的位置", i),
                strips.get(&m.id) == Some(&want),
                format!("{:?} 期望 {want:?}", strips.get(&m.id)),
            );
        }
        let tb = native_taskbars();
        check(
            "explorer 的主/副任务栏都被隐藏",
            !tb.is_empty() && tb.iter().all(|t| !t.1),
            format!("{tb:?}"),
        );
        check(
            "借用预留：两块屏的工作区都没被改动，也没有状态文件",
            works() == orig && state_files() == 0,
            format!("{:?}，状态文件 {}", works(), state_files()),
        );
        host.shutdown();
    }
    let tb = native_taskbars();
    check(
        "shutdown 后主/副任务栏都恢复可见",
        tb.len() >= 2 && tb.iter().all(|t| t.1),
        format!("{tb:?}"),
    );
    check("工作区不变", works() == orig, format!("{:?}", works()));

    // ═════════ M3. Replace + 原生自动隐藏：每块屏各自预留 ═════════
    println!("\n== M3. Replace + 原生任务栏自动隐藏：每块屏各自预留 ==");
    set_autohide(true);
    let full: Vec<ScreenRect> = mons.iter().map(|m| m.rect).collect();
    check(
        "前提：自动隐藏后两块屏的工作区都是整屏",
        works() == full,
        format!("{:?}", works()),
    );
    {
        let (host, rx) = ShellHost::start(config(ShellMode::Replace, true)).unwrap();
        let want: Vec<ScreenRect> = mons
            .iter()
            .zip(&ours_px)
            .map(|(m, p)| sr(m.rect.left, m.rect.top, m.rect.right, m.rect.bottom - p))
            .collect();
        let (w, ok) = wait_works(&want, 4000);
        check("两块屏各自预留了底部 48 DIP", ok, format!("{w:?}"));
        let n = distinct_states(3500);
        check(
            "稳定，不拉锯（两块屏的组合状态只有 1 种）",
            n == 1,
            format!("观察到 {n} 种"),
        );
        let strips = collect_strips(&rx, 300);
        let _ = strips; // 事件在前面的等待里已经发过，这里只是清空
        check(
            "状态文件已写（给看门狗用）",
            state_files() >= 1,
            format!("{} 个", state_files()),
        );
        host.shutdown();
    }
    let (w, ok) = wait_works(&full, 3000);
    check("shutdown 后两块屏都回到整屏", ok, format!("{w:?}"));
    check(
        "状态文件已清理",
        state_files() == 0,
        format!("{} 个", state_files()),
    );

    // ═════════ M4. 第三方 AppBar 只影响它所在的那块屏 ═════════
    println!("\n== M4. 第三方 AppBar 停靠在第二块屏（自动隐藏仍开着）==");
    {
        let (host, rx) = ShellHost::start(config(ShellMode::Replace, true)).unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        let base: Vec<ScreenRect> = mons
            .iter()
            .zip(&ours_px)
            .map(|(m, p)| sr(m.rect.left, m.rect.top, m.rect.right, m.rect.bottom - p))
            .collect();
        let (_, ok) = wait_works(&base, 3000);
        check(
            "先确认基线：两块屏都只有我们自己的底部预留",
            ok,
            format!("{:?}", works()),
        );
        let mut c = Client::spawn(&[
            "--monitor",
            "1",
            "--edge",
            "right",
            "--size",
            "100",
            "--secs",
            "3",
            "--label",
            "M1R",
        ]);
        let sp = c.wait_line("SETPOS", 5000).unwrap_or_default();
        check(
            "第三方 AppBar 在第二块屏上提交了位置",
            sp.contains("ret=1") && !sp.is_empty(),
            sp.clone(),
        );
        let want = vec![
            base[0],
            sr(
                base[1].left,
                base[1].top,
                base[1].right - 100,
                base[1].bottom,
            ),
        ];
        let (w, ok) = wait_works(&want, 3000);
        check(
            "只有第二块屏右侧少 100px，第一块屏不变",
            ok,
            format!("{w:?}"),
        );
        let ev = collect_strips(&rx, 200);
        let _ = ev;
        c.finish();
        let (w, ok) = wait_works(&base, 4000);
        check("注销后第二块屏还原", ok, format!("{w:?}"));
        // 再来一个停靠在第一块屏左侧的：只影响第一块屏
        let mut c2 = Client::spawn(&[
            "--monitor",
            "0",
            "--edge",
            "left",
            "--size",
            "80",
            "--secs",
            "3",
            "--label",
            "M0L",
        ]);
        let sp2 = c2.wait_line("SETPOS", 5000).unwrap_or_default();
        let want2 = vec![
            sr(
                base[0].left + 80,
                base[0].top,
                base[0].right,
                base[0].bottom,
            ),
            base[1],
        ];
        let (w, ok) = wait_works(&want2, 3000);
        check(
            "停靠在第一块屏左侧：只有第一块屏左侧少 80px",
            ok && sp2.contains("ret=1"),
            format!("{w:?} | {sp2}"),
        );
        c2.finish();
        let (w, ok) = wait_works(&base, 4000);
        check("注销后第一块屏还原", ok, format!("{w:?}"));
        host.shutdown();
    }
    let (w, ok) = wait_works(&full, 3000);
    check("shutdown 后两块屏都回到整屏", ok, format!("{w:?}"));

    // ═════════ M5. 宿主崩溃：两块屏的预留都要被还原 ═════════
    println!("\n== M5. 宿主崩溃（自动隐藏仍开着）==");
    for (mode, wd, expect_restored, label) in [
        ("panic", false, true, "panic，无看门狗（进程内钩子）"),
        ("abort", true, true, "abort，有看门狗"),
        (
            "abort",
            false,
            false,
            "abort，无看门狗（已知限制：残留，--restore 可清理）",
        ),
    ] {
        let mut a = vec!["--child-host", mode];
        if wd {
            a.push("--watchdog");
        }
        let mut ch = Command::new(std::env::current_exe().unwrap())
            .args(&a)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // 崩溃前确认两块屏都预留了
        let want_res: Vec<ScreenRect> = mons
            .iter()
            .zip(&ours_px)
            .map(|(m, p)| sr(m.rect.left, m.rect.top, m.rect.right, m.rect.bottom - p))
            .collect();
        let (_, reserved) = wait_works(&want_res, 4500);
        let _ = ch.wait();
        std::thread::sleep(Duration::from_millis(3500)); // abort 要几秒才真正消失；再留出看门狗还原的时间
        let after = works();
        let restored = after == full;
        check(
            &format!(
                "{label}：崩溃前两块屏都预留了；崩溃后{}",
                if expect_restored {
                    "两块屏都已还原"
                } else {
                    "仍被预留"
                }
            ),
            reserved && restored == expect_restored,
            format!(
                "崩溃前预留={reserved}，崩溃后 {after:?}，状态文件 {}",
                state_files()
            ),
        );
        if !expect_restored {
            run_restore();
            std::thread::sleep(Duration::from_millis(1500));
            check(
                "  --restore 后两块屏都还原、状态文件清理",
                works() == full && state_files() == 0,
                format!("{:?}，状态文件 {}", works(), state_files()),
            );
        }
        run_restore();
        std::thread::sleep(Duration::from_millis(600));
    }

    // ── 收尾：还原用户设置并校验 ──
    set_autohide(false);
    run_restore();
    std::thread::sleep(Duration::from_millis(800));
    let _ = bottom_apps(&orig, 0, &mons);
    let tb = native_taskbars();
    check(
        "用户的任务栏设置与两块屏的工作区完全还原",
        taskbar_state() == orig_state
            && works() == orig
            && state_files() == 0
            && tb.iter().all(|t| t.1),
        format!(
            "GETSTATE {orig_state}->{}，工作区 {:?} -> {:?}，状态文件 {}，任务栏可见 {tb:?}",
            taskbar_state(),
            orig,
            works(),
            state_files()
        ),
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
