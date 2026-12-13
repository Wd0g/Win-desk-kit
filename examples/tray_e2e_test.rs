//! 托盘协议端到端测试：我们的宿主（Replace 模式）+ 真实调用 Shell_NotifyIconW 的测试程序 `tray_app`。
//! 对 v1 与 v4 各跑一遍。需要先构建所有示例（`cargo build --examples --all-features`）。

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use win_desk_kit::prelude::*;

static mut FAILS: u32 = 0;
fn check(name: &str, ok: bool, detail: impl std::fmt::Display) {
    println!("[{}] {name} — {detail}", if ok { "PASS" } else { "FAIL" });
    if !ok {
        unsafe { FAILS += 1 };
    }
}

struct App {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
}

fn spawn_app(version: &str, name: &str) -> App {
    let exe = std::env::current_exe()
        .unwrap()
        .with_file_name("tray_app.exe");
    let mut child = Command::new(exe)
        .args([version, name])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("启动 tray_app（先 cargo build --examples）");
    let stdout = child.stdout.take().unwrap();
    let stdin = child.stdin.take().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for l in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    App {
        child,
        stdin,
        lines: rx,
    }
}

impl App {
    /// 在 `ms` 毫秒内收集输出行
    fn drain(&self, ms: u64) -> Vec<String> {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut v = Vec::new();
        while Instant::now() < end {
            if let Ok(l) = self.lines.recv_timeout(Duration::from_millis(50)) {
                v.push(l);
            }
        }
        v
    }
    fn cmd(&mut self, c: &str) {
        let _ = writeln!(self.stdin, "{c}");
        let _ = self.stdin.flush();
    }
}

fn events(rx: &Receiver<ShellEvent>, ms: u64) -> Vec<TrayEvent> {
    let end = Instant::now() + Duration::from_millis(ms);
    let mut v = Vec::new();
    while Instant::now() < end {
        if let Ok(ShellEvent::Tray(t)) = rx.recv_timeout(Duration::from_millis(50)) {
            v.push(t);
        }
    }
    v
}

fn run(version: &str, host: &ShellHost, rx: &Receiver<ShellEvent>) {
    println!("\n===== tray_app {version} =====");
    let name = format!("wdk-e2e-{version}");
    let mut app = spawn_app(version, &name);
    let ready = app.drain(1500);
    let evs = events(rx, 800);
    let added = evs.iter().find_map(|e| match e {
        TrayEvent::IconAdded(s) if s.tooltip == name => Some(s.clone()),
        _ => None,
    });
    check(
        "IconAdded 收到并解析出提示文字",
        added.is_some(),
        format!("app said: {:?}", ready),
    );
    check(
        "对未注册图标的 NIM_MODIFY 返回 FALSE（审计 #4）",
        ready.iter().any(|l| l == "MODIFY_BEFORE_ADD ok=false"),
        "",
    );
    // 失败的 MODIFY 不能凭空产生图标：该图标的第一个事件必须是 IconAdded（v4 之后的 SETVERSION 会合法地产生 IconModified）
    let first = evs.iter().find(|e| match e {
        TrayEvent::IconAdded(s) | TrayEvent::IconModified(s) => s.tooltip == name,
        _ => false,
    });
    check(
        "NIM_MODIFY 失败时没有凭空产生图标",
        matches!(first, Some(TrayEvent::IconAdded(_))),
        format!("{:?}", first.map(std::mem::discriminant)),
    );
    let Some(snap) = added else {
        let _ = app.child.kill();
        return;
    };
    let want = if version == "v4" {
        NotifyIconVersion::V4
    } else {
        NotifyIconVersion::V1
    };
    // IconAdded 事件发出时 NIM_SETVERSION 还没到；版本以注册表里的最新状态为准
    let current = host
        .list_tray_icons()
        .into_iter()
        .find(|i| i.key == snap.key)
        .map(|i| i.version);
    check(
        "协议版本识别（NIM_SETVERSION 之后）",
        current == Some(want),
        format!("{:?}", current),
    );
    check(
        "图标已光栅化为 RGBA8",
        snap.icon
            .as_ref()
            .map(|i| i.width > 0 && !i.is_empty_or_transparent())
            .unwrap_or(false),
        "icon",
    );
    let key = snap.key.clone();

    // 点击转发：库发消息 -> 真实应用在回调里解码
    let (x, y) = (1234, 567);
    let cases = [
        (
            TrayClickAction::LeftClick,
            vec!["WM_LBUTTONDOWN", "WM_LBUTTONUP"],
        ),
        (
            TrayClickAction::RightClick,
            vec!["WM_RBUTTONDOWN", "WM_RBUTTONUP"],
        ),
        (
            TrayClickAction::LeftDoubleClick,
            vec!["WM_LBUTTONDBLCLK", "WM_LBUTTONUP"],
        ),
        (
            TrayClickAction::MiddleClick,
            vec!["WM_MBUTTONDOWN", "WM_MBUTTONUP"],
        ),
        (TrayClickAction::HoverMove, vec!["WM_MOUSEMOVE"]),
    ];
    for (action, expect) in cases {
        let _ = app.drain(100);
        host.click_tray_icon(&key, action, x, y)
            .expect("click_tray_icon");
        let lines = app.drain(700);
        let cb: Vec<&String> = lines.iter().filter(|l| l.starts_with("CB ")).collect();
        let got_all = expect
            .iter()
            .all(|e| cb.iter().any(|l| l.contains(&format!("event={e}"))));
        // v4 必须带正确的坐标与图标 ID；v1 只有图标 ID
        let id_ok = cb.iter().all(|l| l.contains("id=7"));
        let pos_ok = if version == "v4" && action != TrayClickAction::HoverMove {
            cb.iter().any(|l| l.contains(&format!("x={x} y={y}")))
        } else {
            true
        };
        check(
            &format!("{action:?} 回调解码"),
            got_all && id_ok && pos_ok,
            format!("{:?}", cb),
        );
    }
    // 版本相关的额外消息
    let _ = app.drain(100);
    host.click_tray_icon(&key, TrayClickAction::RightClick, x, y)
        .unwrap();
    let lines = app.drain(600);
    let has_ctx = lines.iter().any(|l| l.contains("WM_CONTEXTMENU"));
    check(
        if version == "v4" {
            "V4 右键附带 WM_CONTEXTMENU"
        } else {
            "V1 右键不发送 WM_CONTEXTMENU"
        },
        has_ctx == (version == "v4"),
        format!(
            "{:?}",
            lines
                .iter()
                .filter(|l| l.starts_with("CB"))
                .collect::<Vec<_>>()
        ),
    );

    // 通知类回调（审计后新增）：气泡的显示/隐藏/超时/点击对所有版本都发；
    // PopupOpen/Close 仅 V4，KeySelect 仅 V3+；V1 图标上必须明确失败而不是假装发出
    let notify_cases: [(TrayClickAction, &str, bool); 6] = [
        (TrayClickAction::BalloonShow, "NIN_BALLOONSHOW", true),
        (TrayClickAction::BalloonHide, "NIN_BALLOONHIDE", true),
        (TrayClickAction::BalloonTimeout, "NIN_BALLOONTIMEOUT", true),
        (
            TrayClickAction::BalloonUserClick,
            "NIN_BALLOONUSERCLICK",
            true,
        ),
        (TrayClickAction::PopupOpen, "NIN_POPUPOPEN", version == "v4"),
        (
            TrayClickAction::PopupClose,
            "NIN_POPUPCLOSE",
            version == "v4",
        ),
    ];
    for (action, expect_name, supported) in notify_cases {
        let _ = app.drain(100);
        let r = host.click_tray_icon(&key, action, x, y);
        let lines = app.drain(600);
        let cb: Vec<&String> = lines.iter().filter(|l| l.starts_with("CB ")).collect();
        if supported {
            check(
                &format!("{action:?} -> {expect_name}"),
                r.is_ok()
                    && cb.len() == 1
                    && cb[0].contains(&format!("event={expect_name}"))
                    && cb[0].contains("id=7"),
                format!("{r:?} {cb:?}"),
            );
        } else {
            check(
                &format!("{action:?} 在 {version} 图标上明确失败且不发消息"),
                matches!(r, Err(ShellError::NotApplied(_))) && cb.is_empty(),
                format!("{r:?} {cb:?}"),
            );
        }
    }
    {
        let _ = app.drain(100);
        let r = host.click_tray_icon(&key, TrayClickAction::KeySelect, x, y);
        let lines = app.drain(600);
        let cb: Vec<&String> = lines.iter().filter(|l| l.starts_with("CB ")).collect();
        if version == "v4" {
            check(
                "KeySelect -> NIN_KEYSELECT（V4 带坐标与 ID）",
                r.is_ok()
                    && cb.len() == 1
                    && cb[0].contains("event=NIN_KEYSELECT")
                    && cb[0].contains("id=7"),
                format!("{r:?} {cb:?}"),
            );
        } else {
            check(
                "KeySelect 在 V1 图标上明确失败且不发消息",
                matches!(r, Err(ShellError::NotApplied(_))) && cb.is_empty(),
                format!("{r:?} {cb:?}"),
            );
        }
    }
    // 通知类动作不应移动鼠标光标（只有真正的点击才同步光标位置）
    {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};
        let mut before = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut before);
            let _ = SetCursorPos(before.x, before.y);
        }
        let _ = host.click_tray_icon(&key, TrayClickAction::BalloonUserClick, 5, 5);
        let mut after = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut after);
        }
        check(
            "气泡类动作不移动光标",
            before.x == after.x && before.y == after.y,
            format!("{:?} -> {:?}", (before.x, before.y), (after.x, after.y)),
        );
        let _ = app.drain(300);
    }

    // NIM_MODIFY：提示文字变化
    app.cmd("modify");
    let evs = events(rx, 800);
    let modified = evs.iter().any(
        |e| matches!(e, TrayEvent::IconModified(s) if s.tooltip == format!("{name} (modified)")),
    );
    check(
        "NIM_MODIFY -> IconModified(新提示文字)",
        modified,
        format!("{} tray events", evs.len()),
    );

    // 气泡
    app.cmd("balloon");
    let evs = events(rx, 800);
    let balloon = evs.iter().any(|e| matches!(e, TrayEvent::BalloonNotification { title, body, .. } if title.contains("气泡标题") && body.contains("body")));
    check("NIF_INFO -> BalloonNotification(标题/内容)", balloon, "");

    // 手动 TaskbarCreated 广播 -> 应用重新注册
    let _ = app.drain(100);
    let id = host.broadcast_taskbar_created().expect("broadcast");
    let lines = app.drain(1500);
    let evs = events(rx, 500);
    check(
        "TaskbarCreated 广播 -> 应用重新注册",
        lines.iter().any(|l| l == "REREGISTERED"),
        format!("msg id {id}"),
    );
    check(
        "重新注册后宿主再次收到 IconAdded/Modified",
        evs.iter().any(
            |e| matches!(e, TrayEvent::IconAdded(s) | TrayEvent::IconModified(s) if s.key == key),
        ),
        "",
    );

    // NIM_DELETE
    app.cmd("delete");
    let evs = events(rx, 1000);
    let removed = evs
        .iter()
        .any(|e| matches!(e, TrayEvent::IconRemoved(k) if *k == key));
    check("NIM_DELETE -> IconRemoved", removed, "");
    check(
        "删除后 list_tray_icons 不再包含",
        !host.list_tray_icons().iter().any(|i| i.key == key),
        "",
    );
    let _ = app.child.wait();
}

#[path = "common/mod.rs"]
mod common;

fn main() -> ShellResult<()> {
    common::refuse_if_fullscreen_app();
    let config = ShellConfig::builder()
        .mode(ShellMode::Replace)
        .intercept_native_menu(false)
        .watchdog(true)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    std::thread::sleep(Duration::from_millis(3000));
    while rx.try_recv().is_ok() {}
    run("v1", &host, &rx);
    run("v4", &host, &rx);

    // 进程被强杀（没发 NIM_DELETE）：list_tray_icons 应当剔除失效窗口的僵尸图标
    println!("\n===== 僵尸图标清理 =====");
    let mut app = spawn_app("v1", "wdk-zombie");
    let _ = app.drain(1200);
    let present = host
        .list_tray_icons()
        .iter()
        .any(|i| i.tooltip == "wdk-zombie");
    check("注册后可见", present, "");
    let _ = app.child.kill();
    let _ = app.child.wait();
    std::thread::sleep(Duration::from_millis(500));
    check(
        "强杀后 list_tray_icons 剔除僵尸图标",
        !host
            .list_tray_icons()
            .iter()
            .any(|i| i.tooltip == "wdk-zombie"),
        "",
    );

    host.shutdown();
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
