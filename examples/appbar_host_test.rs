//! Replace 模式下宿主作为外壳处理**第三方 AppBar** 的真机测试。
//!
//! 宿主（Replace）在本进程里运行；"第三方 AppBar"是 `appbar_client.exe` 子进程，用真实的 `SHAppBarMessage`
//! 注册、查询位置、提交位置、注销——与侧栏、Rainmeter 之类程序走的是同一条路径。
//!
//! 会临时隐藏原生任务栏、改工作区、切换"自动隐藏任务栏"（场景 S6，结束时还原并校验）。
//! 前台有全屏程序时拒绝运行。需要先构建所有示例。

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use win_desk_kit::config::ScreenRect;
use win_desk_kit::monitor::enumerate_monitors;
use win_desk_kit::prelude::*;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Shell::{SHAppBarMessage, ABM_GETSTATE, ABM_SETSTATE, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::*;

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

fn work() -> ScreenRect {
    enumerate_monitors()
        .unwrap()
        .into_iter()
        .find(|m| m.is_primary)
        .unwrap()
        .work_area
}

fn wait_work(want: ScreenRect, ms: u64) -> (ScreenRect, bool) {
    let end = Instant::now() + Duration::from_millis(ms);
    loop {
        let w = work();
        if w == want || Instant::now() >= end {
            return (w, w == want);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// 一个正在运行的 `appbar_client` 子进程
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

    /// 等到出现包含 `pat` 的一行（最多 `ms` 毫秒），返回它；期间读到的行都保存在 `seen`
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

    fn drain(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            if let Ok(l) = self.lines.recv_timeout(Duration::from_millis(50)) {
                self.seen.push(l);
            }
        }
    }

    fn finish(mut self) -> Vec<String> {
        let _ = self.child.wait();
        self.drain(100);
        self.seen
    }
}

/// 从形如 `... key=(l,t,r,b) ...` 的行里取出矩形
fn rc_of(line: &str, key: &str) -> Option<ScreenRect> {
    let i = line.find(&format!("{key}=("))? + key.len() + 2;
    let j = line[i..].find(')')? + i;
    let n: Vec<i32> = line[i..j]
        .split(',')
        .filter_map(|x| x.trim().parse().ok())
        .collect();
    (n.len() == 4).then(|| sr(n[0], n[1], n[2], n[3]))
}

fn events_matching<F: Fn(&TaskbarEvent) -> bool>(
    rx: &Receiver<ShellEvent>,
    ms: u64,
    f: F,
) -> Vec<TaskbarEvent> {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut v = Vec::new();
    while Instant::now() < end {
        if let Ok(ShellEvent::Taskbar(t)) = rx.recv_timeout(Duration::from_millis(30)) {
            if f(&t) {
                v.push(t);
            }
        }
    }
    v
}

fn replace_config(watchdog: bool) -> ShellConfig {
    ShellConfig::builder()
        .mode(ShellMode::Replace)
        .appbar_edge(AppBarEdge::Bottom)
        .appbar_thickness(48)
        .appbar_all_monitors(false)
        .watchdog(watchdog)
        .build()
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
    std::thread::sleep(Duration::from_millis(1200));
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

fn run_restore() {
    let _ = Command::new(exe_dir().join("..").join("win-desk-watchdog.exe"))
        .arg("--restore")
        .status();
}

unsafe extern "system" fn plain_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// 子进程模式：以 Replace 宿主运行一段时间后崩溃（模拟宿主崩溃时第三方 AppBar 还在）
fn child_host(mode: &str, watchdog: bool) {
    let (host, _rx) = ShellHost::start(replace_config(watchdog)).expect("start");
    std::thread::sleep(Duration::from_millis(6000));
    std::mem::forget(host);
    match mode {
        "panic" => panic!("故意的 panic"),
        _ => std::process::abort(),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--child-host") {
        child_host(&args[i + 1], args.iter().any(|a| a == "--watchdog"));
        return;
    }
    common::refuse_if_fullscreen_app();

    let mon = enumerate_monitors()
        .unwrap()
        .into_iter()
        .find(|m| m.is_primary)
        .unwrap();
    let (m, orig) = (mon.rect, mon.work_area);
    let orig_state = taskbar_state();
    println!("初始：显示器 {m:?}，工作区 {orig:?}，ABM_GETSTATE={orig_state}");
    // 两个不同的厚度：原生任务栏占用的（借用预留时我们的条用它），和我们自己预留时用的 48 DIP 换算后的像素。
    // 150% DPI 的 Win11 上两者都是 72；100% DPI 的 Win10 上分别是 40 和 48，所以不能混用。
    let native_px = m.bottom - orig.bottom;
    let ours_px = win_desk_kit::monitor::dip_to_px(48, mon.dpi);
    if orig_state != 0 || native_px <= 0 || orig != sr(m.left, m.top, m.right, m.bottom - native_px)
    {
        println!("前提不满足（需要：任务栏在底部、未自动隐藏）——不做会改系统状态的测试");
        return;
    }
    println!("原生任务栏 {native_px}px；我们自己预留时用 {ours_px}px（48 DIP）");
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("win-desk-kit"));
    let bar_top = m.bottom - native_px; // 我们自己的任务栏条（借用原生预留）的上沿
    let ours_top = m.bottom - ours_px; // 原生任务栏自动隐藏、我们自己预留时的上沿

    // ═════════ S1. 右侧 100px、S2. 对照、S7. 回调 ═════════
    println!("\n== S1. 一个第三方 AppBar 注册在右侧 ==");
    {
        let (host, rx) = ShellHost::start(replace_config(true)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let mut a = Client::spawn(&[
            "--edge",
            "right",
            "--size",
            "100",
            "--secs",
            "3",
            "--label",
            "A",
            "--try-autohide",
        ]);
        check(
            "NEW 成功（以前一律返回 FALSE）",
            a.wait_line("NEW ok=", 5000)
                .is_some_and(|l| l.contains("ok=true")),
            format!("{:?}", a.seen.last()),
        );
        let gs = a.wait_line("GETSTATE", 3000).unwrap_or_default();
        check("GETSTATE 返回 0", gs.contains("ret=0"), gs.clone());
        let ah = a.wait_line("SETAUTOHIDEBAR", 3000).unwrap_or_default();
        check(
            "SETAUTOHIDEBAR 明确返回 FALSE（不支持自动隐藏的 AppBar）",
            ah.contains("ret=0"),
            ah.clone(),
        );
        let tp = a.wait_line("GETTASKBARPOS", 3000).unwrap_or_default();
        check(
            "GETTASKBARPOS 给出我们的任务栏条（底部 72px）",
            tp.contains("ret=1")
                && tp.contains("edge=3")
                && rc_of(&tp, "rc") == Some(sr(m.left, bar_top, m.right, m.bottom)),
            tp.clone(),
        );
        let q = a.wait_line("QUERYPOS", 3000).unwrap_or_default();
        // 右侧 AppBar 夹在上下占用之间：不与我们底部的条重叠
        let want_rc = sr(m.right - 100, m.top, m.right, bar_top);
        check(
            "QUERYPOS 把矩形调整为不压住我们的条",
            rc_of(&q, "out") == Some(want_rc),
            q.clone(),
        );
        let sp = a.wait_line("SETPOS", 3000).unwrap_or_default();
        check(
            "SETPOS 返回的矩形与 QUERYPOS 一致",
            rc_of(&sp, "out") == Some(want_rc) && sp.contains("ret=1"),
            sp.clone(),
        );
        let (w, ok) = wait_work(sr(m.left, m.top, m.right - 100, bar_top), 3000);
        check("工作区被预留了右侧 100px", ok, format!("{w:?}"));
        let evs = events_matching(&rx, 300, |t| {
            matches!(t, TaskbarEvent::ExternalAppBarChanged { rect: Some(_), .. })
        });
        check(
            "发出 ExternalAppBarChanged{rect: Some}",
            !evs.is_empty(),
            format!("{} 个", evs.len()),
        );
        let lines = a.finish();
        check(
            "客户端 REMOVE 返回成功",
            lines.iter().any(|l| l.contains("REMOVE ret=1")),
            "",
        );
        let (w, ok) = wait_work(orig, 3000);
        check("注销后工作区还原", ok, format!("{w:?}"));
        let evs = events_matching(&rx, 500, |t| {
            matches!(t, TaskbarEvent::ExternalAppBarChanged { rect: None, .. })
        });
        check(
            "发出 ExternalAppBarChanged{rect: None}",
            !evs.is_empty(),
            format!("{} 个", evs.len()),
        );
        host.shutdown();
    }
    check(
        "shutdown 后工作区不变，没有残留状态文件",
        work() == orig && state_files() == 0,
        format!("{:?}，状态文件 {}", work(), state_files()),
    );

    // ═════════ S2/S3/S4 ═════════
    println!("\n== S2. 底部 AppBar：叠在我们的条之上 ==");
    {
        let (host, _rx) = ShellHost::start(replace_config(true)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let mut b = Client::spawn(&[
            "--edge", "bottom", "--size", "60", "--secs", "2", "--label", "B",
        ]);
        let sp = b.wait_line("SETPOS", 5000).unwrap_or_default();
        check(
            "矩形在我们的条上方（bottom 贴着 2088）",
            rc_of(&sp, "out") == Some(sr(m.left, bar_top - 60, m.right, bar_top)),
            sp.clone(),
        );
        let (w, ok) = wait_work(sr(m.left, m.top, m.right, bar_top - 60), 3000);
        check(
            &format!("工作区底部预留到 {}px（{native_px} + 60）", native_px + 60),
            ok,
            format!("{w:?}"),
        );
        let _ = b.finish();
        let (w, ok) = wait_work(orig, 3000);
        check("注销后还原", ok, format!("{w:?}"));
        host.shutdown();
    }

    println!("\n== S3. 同一边两个 AppBar：后来的退让，先来的收到 ABN_POSCHANGED ==");
    {
        let (host, _rx) = ShellHost::start(replace_config(true)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let mut a = Client::spawn(&[
            "--edge", "right", "--size", "100", "--secs", "6", "--label", "A",
        ]);
        let _ = a.wait_line("SETPOS", 5000);
        let mut b = Client::spawn(&[
            "--edge", "right", "--size", "80", "--secs", "2", "--label", "B",
        ]);
        let sp = b.wait_line("SETPOS", 5000).unwrap_or_default();
        check(
            "第二个退让到第一个里面（right=3740）",
            rc_of(&sp, "out") == Some(sr(m.right - 180, m.top, m.right - 100, bar_top)),
            sp.clone(),
        );
        let (w, ok) = wait_work(sr(m.left, m.top, m.right - 180, bar_top), 3000);
        check("工作区右侧预留 180px", ok, format!("{w:?}"));
        let got_cb = a.wait_line("CB ABN_POSCHANGED", 3000).is_some();
        check("先注册的那个收到了 ABN_POSCHANGED 回调", got_cb, "");
        let _ = b.finish();
        let (w, ok) = wait_work(sr(m.left, m.top, m.right - 100, bar_top), 3000);
        check("第二个注销后只剩第一个的 100px", ok, format!("{w:?}"));
        let _ = a.finish();
        let (w, ok) = wait_work(orig, 4000);
        check("全部注销后还原", ok, format!("{w:?}"));
        host.shutdown();
    }

    println!("\n== S4. 顶部 + 左侧：左侧夹在上下占用之间 ==");
    {
        let (host, _rx) = ShellHost::start(replace_config(true)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let mut t = Client::spawn(&[
            "--edge", "top", "--size", "50", "--secs", "3", "--label", "T",
        ]);
        let sp_t = t.wait_line("SETPOS", 5000).unwrap_or_default();
        let mut l = Client::spawn(&[
            "--edge", "left", "--size", "80", "--secs", "2", "--label", "L",
        ]);
        let sp_l = l.wait_line("SETPOS", 5000).unwrap_or_default();
        check(
            "顶部：铺满宽度",
            rc_of(&sp_t, "out") == Some(sr(m.left, m.top, m.right, m.top + 50)),
            sp_t.clone(),
        );
        check(
            "左侧：从顶部 AppBar 下方开始、到我们的条上方结束",
            rc_of(&sp_l, "out") == Some(sr(m.left, m.top + 50, m.left + 80, bar_top)),
            sp_l.clone(),
        );
        let (w, ok) = wait_work(sr(m.left + 80, m.top + 50, m.right, bar_top), 3000);
        check("工作区四边合并正确", ok, format!("{w:?}"));
        let _ = l.finish();
        let _ = t.finish();
        let (w, ok) = wait_work(orig, 4000);
        check("全部注销后还原", ok, format!("{w:?}"));
        host.shutdown();
    }

    // ═════════ S5. 不注销就消失 ═════════
    println!("\n== S5. AppBar 进程不注销就退出（崩溃/被杀） ==");
    {
        let (host, rx) = ShellHost::start(replace_config(true)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let mut c = Client::spawn(&[
            "--edge",
            "right",
            "--size",
            "100",
            "--secs",
            "1",
            "--no-remove",
            "--label",
            "C",
        ]);
        let _ = c.wait_line("SETPOS", 5000);
        let (w, ok) = wait_work(sr(m.left, m.top, m.right - 100, bar_top), 3000);
        check("先确认它占用了右侧 100px", ok, format!("{w:?}"));
        let _ = c.finish(); // 进程退出，窗口销毁，但没发 ABM_REMOVE
        let (w, ok) = wait_work(orig, 4000);
        check(
            "进程消失后 ≤4 秒内宿主自己清理并还原工作区",
            ok,
            format!("{w:?}"),
        );
        let evs = events_matching(&rx, 300, |t| {
            matches!(t, TaskbarEvent::ExternalAppBarChanged { rect: None, .. })
        });
        check(
            "发出 ExternalAppBarChanged{rect: None}",
            !evs.is_empty(),
            format!("{} 个", evs.len()),
        );
        host.shutdown();
    }

    // ═════════ S7. 全屏回调 ═════════
    println!("\n== S7. 全屏应用出现/消失时，第三方 AppBar 收到 ABN_FULLSCREENAPP ==");
    {
        let (host, _rx) = ShellHost::start(replace_config(true)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let mut a = Client::spawn(&[
            "--edge", "right", "--size", "100", "--secs", "7", "--label", "A",
        ]);
        let _ = a.wait_line("SETPOS", 5000);
        unsafe {
            let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap();
            let class = windows::core::w!("WdkAppBarFs");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(plain_proc),
                hInstance: hinst.into(),
                lpszClassName: class,
                ..Default::default()
            });
            let win = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                windows::core::w!("fs"),
                WS_POPUP | WS_VISIBLE,
                m.left,
                m.top,
                m.right - m.left,
                m.bottom - m.top,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .unwrap();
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
            let end = Instant::now() + Duration::from_millis(2500);
            let mut msg = MSG::default();
            while Instant::now() < end {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            let is_fg = GetForegroundWindow() == win;
            let on = a.wait_line("ABN_FULLSCREENAPP lparam=1", 1500).is_some();
            let _ = DestroyWindow(win);
            if is_fg {
                check("全屏窗口出现 -> 收到 ABN_FULLSCREENAPP(1)", on, "");
                check(
                    "全屏窗口关闭 -> 收到 ABN_FULLSCREENAPP(0)",
                    a.wait_line("ABN_FULLSCREENAPP lparam=0", 4000).is_some(),
                    "",
                );
            } else {
                println!("[SKIP] 全屏窗口没能成为前台窗口（前台锁），跳过全屏回调检查");
            }
        }
        let _ = a.finish();
        host.shutdown();
    }

    // ═════════ S6. 自动隐藏 + 第三方 AppBar：两种预留机制叠加 ═════════
    println!("\n== S6. 原生任务栏自动隐藏（我们自己预留）+ 底部第三方 AppBar ==");
    set_autohide(true);
    check(
        "前提：自动隐藏后工作区为整屏",
        work() == m,
        format!("{:?}", work()),
    );
    {
        let (host, _rx) = ShellHost::start(replace_config(true)).unwrap();
        let (w, ok) = wait_work(sr(m.left, m.top, m.right, ours_top), 3000);
        check(
            &format!("我们自己预留了底部 {ours_px}px"),
            ok,
            format!("{w:?}"),
        );
        let mut b = Client::spawn(&[
            "--edge", "bottom", "--size", "60", "--secs", "3", "--label", "B",
        ]);
        let sp = b.wait_line("SETPOS", 5000).unwrap_or_default();
        check(
            "第三方底部 AppBar 叠在我们的条上方",
            rc_of(&sp, "out") == Some(sr(m.left, ours_top - 60, m.right, ours_top)),
            sp.clone(),
        );
        let (w, ok) = wait_work(sr(m.left, m.top, m.right, ours_top - 60), 3000);
        check(
            &format!("工作区底部 {}px，且稳定（不拉锯）", ours_px + 60),
            ok,
            format!("{w:?}"),
        );
        let _ = b.finish();
        let (w, ok) = wait_work(sr(m.left, m.top, m.right, ours_top), 4000);
        check(
            &format!("第三方注销后回到只有我们的 {ours_px}px"),
            ok,
            format!("{w:?}"),
        );
        host.shutdown();
    }
    let (w, ok) = wait_work(m, 3000);
    check("shutdown 后全部撤销，工作区回到整屏", ok, format!("{w:?}"));
    set_autohide(false);
    check(
        "自动隐藏已还原",
        work() == orig && taskbar_state() == orig_state,
        format!("{:?} state={}", work(), taskbar_state()),
    );

    // ═════════ S8. 宿主崩溃时第三方 AppBar 造成的预留也要还原 ═════════
    println!("\n== S8. 宿主崩溃，第三方 AppBar 还在 ==");
    for (mode, wd, label, expect_restored) in [
        ("panic", false, "panic，无看门狗（进程内钩子）", true),
        ("abort", true, "abort，有看门狗（读状态文件）", true),
    ] {
        let mut args = vec!["--child-host", mode];
        if wd {
            args.push("--watchdog");
        }
        let mut host_child = Command::new(std::env::current_exe().unwrap())
            .args(&args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(2000));
        let mut a = Client::spawn(&[
            "--edge",
            "right",
            "--size",
            "100",
            "--secs",
            "10",
            "--no-remove",
            "--label",
            "A",
        ]);
        let _ = a.wait_line("SETPOS", 5000);
        let (w, ok) = wait_work(sr(m.left, m.top, m.right - 100, bar_top), 3000);
        let reserved = ok;
        let _ = host_child.wait();
        std::thread::sleep(Duration::from_millis(3500)); // abort 会触发错误报告，进程要几秒才消失；再留出看门狗还原的时间
        let after = work();
        check(
            &format!(
                "{label}：崩溃前确实预留了右侧 100px，崩溃后工作区{}",
                if expect_restored {
                    "已还原"
                } else {
                    "仍被预留"
                }
            ),
            reserved && (after == orig) == expect_restored,
            format!("崩溃前 {w:?}，崩溃后 {after:?}，状态文件 {}", state_files()),
        );
        drop(a.child.kill());
        let _ = a.child.wait();
        run_restore();
        std::thread::sleep(Duration::from_millis(800));
    }

    // ═════════ S9. explorer 自己的任务栏窗口向我们注册（热插拔显示器时副任务栏重建就是这样）═════════
    //
    // Replace 下我们的宿主窗口类名也是 Shell_TrayWnd，explorer 重建副任务栏时会把 AppBar 注册发给我们。
    // 用类名 Shell_SecondaryTrayWnd 的另一个进程来冒充它。之前的缺陷（在 Win10 虚拟机上用 VMware 拿掉再加回第二块
    // 显示器时发现）：1) 被当成第三方 AppBar 记账，运行期间多占一条任务栏的厚度，且每次协商叠加；
    // 2) explorer 以为自己注册过了、不会再向系统注册，宿主退出后那块屏任务栏可见而工作区没有它的预留。
    println!("\n== S9. explorer 自己的任务栏窗口向宿主注册 ==");
    let fake_px = 60; // 提议一条右侧 60px 的"任务栏"：当前右侧没有任何预留，所以能分辨"有没有补回"
    {
        let (host, rx) = ShellHost::start(replace_config(true)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let mut n = Client::spawn(&[
            "--native-class",
            "--edge",
            "right",
            "--size",
            "60",
            "--secs",
            "3",
            "--no-remove",
            "--label",
            "N",
        ]);
        let sp = n.wait_line("SETPOS", 5000).unwrap_or_default();
        check(
            "应答成功",
            sp.contains("ret=1") && !sp.is_empty(),
            sp.clone(),
        );
        check(
            "不调整它提议的矩形（不是第三方，不参与叠放与退让）",
            rc_of(&sp, "in").is_some() && rc_of(&sp, "in") == rc_of(&sp, "out"),
            sp.clone(),
        );
        std::thread::sleep(Duration::from_millis(1500));
        check(
            "运行期间工作区不受它影响（没有被当成第三方记账）",
            work() == orig,
            format!("{:?}", work()),
        );
        let evs = events_matching(&rx, 500, |t| {
            matches!(t, TaskbarEvent::ExternalAppBarChanged { .. })
        });
        check(
            "不发 ExternalAppBarChanged",
            evs.is_empty(),
            format!("{} 个", evs.len()),
        );
        host.shutdown();
        let expect = sr(m.left, m.top, m.right - fake_px, m.bottom - native_px);
        let (w, ok) = wait_work(expect, 3000);
        check(
            "宿主退出后，补回了被吞掉的那条注册对应的预留（explorer 以为自己注册过了，不会再注册）",
            ok,
            format!("{w:?} 期望 {expect:?}"),
        );
        let _ = n.finish();
        // 清理我们为了验证而补回的这条"假预留"
        let _ = win_desk_kit::monitor::set_work_area(orig);
        run_restore();
        let (w, ok) = wait_work(orig, 3000);
        check("清理后工作区回到初始值", ok, format!("{w:?}"));
    }
    println!("-- S9c. 窗口不贴边（模拟任务栏设为自动隐藏、滑出屏幕）：explorer 照样会发 SETPOS，但退出时不应补 --");
    {
        let (host, _rx) = ShellHost::start(replace_config(true)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let mut n = Client::spawn(&[
            "--native-class",
            "--offscreen",
            "--edge",
            "right",
            "--size",
            "60",
            "--secs",
            "3",
            "--no-remove",
            "--label",
            "N3",
        ]);
        let sp = n.wait_line("SETPOS", 5000).unwrap_or_default();
        check(
            "应答成功",
            sp.contains("ret=1") && !sp.is_empty(),
            sp.clone(),
        );
        std::thread::sleep(Duration::from_millis(1500));
        host.shutdown();
        std::thread::sleep(Duration::from_millis(1500));
        check(
            "窗口没贴边：不补，不会因为 explorer 的 SETPOS 在自动隐藏时错误地预留一条",
            work() == orig,
            format!("{:?}", work()),
        );
        let _ = n.finish();
        let _ = win_desk_kit::monitor::set_work_area(orig);
        run_restore();
    }
    println!("-- S9b. 它注销之后，退出时不应再补 --");
    {
        let (host, _rx) = ShellHost::start(replace_config(true)).unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        let mut n = Client::spawn(&[
            "--native-class",
            "--edge",
            "right",
            "--size",
            "60",
            "--secs",
            "2",
            "--label",
            "N2",
        ]);
        let _ = n.wait_line("SETPOS", 5000);
        let _ = n.wait_line("REMOVE", 5000);
        let _ = n.finish();
        host.shutdown();
        std::thread::sleep(Duration::from_millis(1500));
        check(
            "注销了的注册，退出时不补",
            work() == orig,
            format!("{:?}", work()),
        );
    }
    // ── 最终校验 ──
    run_restore();
    check(
        "用户的任务栏设置与工作区完全还原，没有残留状态文件",
        taskbar_state() == orig_state && work() == orig && state_files() == 0,
        format!(
            "GETSTATE {orig_state}->{}，工作区 {orig:?}->{:?}，状态文件 {}",
            taskbar_state(),
            work(),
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
