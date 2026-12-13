//! 探针：对指定托盘图标尝试多种消息投递方式，观察目标进程的窗口变化。
//! 用法：`tray_probe <提示文字关键字>`（Replace 模式，会短暂隐藏原生任务栏）

use std::collections::HashSet;
use std::time::Duration;
use win_desk_kit::prelude::*;
use win_desk_kit::win32_utils::{get_window_class, get_window_title, usize_to_hwnd};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;

fn pid_windows(pid: u32) -> Vec<(usize, String, bool)> {
    struct Ctx {
        pid: u32,
        out: Vec<(usize, String, bool)>,
    }
    unsafe extern "system" fn proc(h: HWND, lp: LPARAM) -> BOOL {
        let c = unsafe { &mut *(lp.0 as *mut Ctx) };
        let mut p = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
        if p == c.pid {
            let vis = unsafe { IsWindowVisible(h).as_bool() };
            let cls = get_window_class(h);
            let title = get_window_title(h);
            c.out
                .push((h.0 as usize, format!("{cls} \"{title}\""), vis));
        }
        BOOL(1)
    }
    let mut c = Ctx {
        pid,
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut c as *mut _ as isize));
    }
    c.out
}

fn menu_windows() -> HashSet<usize> {
    unsafe extern "system" fn proc(h: HWND, lp: LPARAM) -> BOOL {
        let s = unsafe { &mut *(lp.0 as *mut HashSet<usize>) };
        if get_window_class(h) == "#32768" && unsafe { IsWindowVisible(h).as_bool() } {
            s.insert(h.0 as usize);
        }
        BOOL(1)
    }
    let mut s = HashSet::new();
    unsafe {
        let _ = EnumWindows(Some(proc), LPARAM(&mut s as *mut _ as isize));
    }
    s
}

fn main() -> ShellResult<()> {
    let kw = std::env::args().nth(1).unwrap_or_else(|| "Clash".into());
    let config = ShellConfig::builder()
        .mode(ShellMode::Replace)
        .intercept_native_menu(true)
        .watchdog(true)
        .build();
    let (host, rx) = ShellHost::start(config)?;
    std::thread::sleep(Duration::from_millis(3500));
    while rx.try_recv().is_ok() {}
    let icons = host.list_tray_icons();
    let Some(t) = icons.iter().find(|i| i.tooltip.contains(&kw)) else {
        println!("no icon matches {kw:?}");
        host.shutdown();
        return Ok(());
    };
    let owner = usize_to_hwnd(t.key.owner_hwnd);
    let pid = t.process_id;
    println!(
        "target: owner={:#x} class={:?} uid={} cb={:#x} ver={:?} pid={pid}",
        t.key.owner_hwnd,
        get_window_class(owner),
        t.key.uid,
        t.callback_message,
        t.version
    );
    println!("owner is message-only window: {}", unsafe {
        GetParent(owner)
            .map(|p| p.0 as isize == -3)
            .unwrap_or(false)
    });
    println!("windows of pid before:");
    for w in pid_windows(pid) {
        println!("   {:#x} vis={} {}", w.0, w.2, w.1);
    }

    let cb = t.callback_message;
    let uid = t.key.uid as usize;
    let variants: Vec<(&str, Vec<u32>, bool)> = vec![
        (
            "A Post: RBUTTONDOWN+RBUTTONUP",
            vec![WM_RBUTTONDOWN, WM_RBUTTONUP],
            false,
        ),
        (
            "B Send: RBUTTONDOWN+RBUTTONUP",
            vec![WM_RBUTTONDOWN, WM_RBUTTONUP],
            true,
        ),
        ("C Post: RBUTTONUP only", vec![WM_RBUTTONUP], false),
        ("D Post: CONTEXTMENU only", vec![WM_CONTEXTMENU], false),
        (
            "E Post: LBUTTONDOWN+LBUTTONUP (left click)",
            vec![WM_LBUTTONDOWN, WM_LBUTTONUP],
            false,
        ),
    ];
    let only = std::env::var("PROBE_ONLY").ok();
    for (label, msgs, sync) in variants {
        if let Some(o) = &only {
            if !label.starts_with(o.as_str()) {
                continue;
            }
        }
        let before_menus = menu_windows();
        let before: HashSet<usize> = pid_windows(pid).iter().map(|w| w.0).collect();
        let vis_before: Vec<_> = pid_windows(pid)
            .into_iter()
            .filter(|w| w.2)
            .map(|w| w.0)
            .collect();
        unsafe {
            let fg0 = GetForegroundWindow();
            for m in &msgs {
                if sync {
                    let mut r = 0usize;
                    let ok = SendMessageTimeoutW(
                        owner,
                        cb,
                        WPARAM(uid),
                        LPARAM(*m as isize),
                        SMTO_ABORTIFHUNG,
                        2000,
                        Some(&mut r),
                    );
                    println!("   [{label}] SendMessageTimeout -> {:?}", ok);
                } else {
                    let r = PostMessageW(Some(owner), cb, WPARAM(uid), LPARAM(*m as isize));
                    if let Err(e) = r {
                        println!("   [{label}] PostMessage failed: {e}");
                    }
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            std::thread::sleep(Duration::from_millis(1500));
            let fg1 = GetForegroundWindow();
            println!(
                "[{label}] foreground {:#x} -> {:#x} ({})",
                fg0.0 as usize,
                fg1.0 as usize,
                get_window_class(fg1)
            );
        }
        let states: Vec<String> = pid_windows(pid)
            .iter()
            .filter(|w| w.1.starts_with("Tauri Window"))
            .map(|w| unsafe {
                let h = usize_to_hwnd(w.0);
                format!(
                    "{} iconic={} visible={}",
                    w.1,
                    IsIconic(h).as_bool(),
                    IsWindowVisible(h).as_bool()
                )
            })
            .collect();
        println!("   tauri window state after: {:?}", states);
        let after = pid_windows(pid);
        let new_wins: Vec<_> = after.iter().filter(|w| !before.contains(&w.0)).collect();
        let newly_visible: Vec<_> = after
            .iter()
            .filter(|w| w.2 && !vis_before.contains(&w.0))
            .collect();
        let new_menus: Vec<_> = menu_windows().difference(&before_menus).copied().collect();
        println!("   new windows: {:?}", new_wins);
        println!(
            "   newly visible: {:?}",
            newly_visible.iter().map(|w| &w.1).collect::<Vec<_>>()
        );
        println!("   new visible #32768 menus: {}", new_menus.len());
        // 清理：若出现了菜单或新可见窗口，按 Esc 关闭
        if !new_menus.is_empty() || !newly_visible.is_empty() {
            esc();
            std::thread::sleep(Duration::from_millis(500));
        }
        while let Ok(e) = rx.try_recv() {
            if let ShellEvent::Menu(m) = e {
                println!("   MENU EVENT: {:?}", std::mem::discriminant(&m));
            }
        }
    }
    if let Some(s) = std::env::var("PROBE_HOLD")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
    {
        std::thread::sleep(Duration::from_secs(s));
    }
    host.shutdown();
    Ok(())
}

fn esc() {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let mk = |up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_ESCAPE,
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
