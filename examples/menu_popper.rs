//! 测试辅助：在独立进程里弹出一个真实的 `#32768` 菜单，供 `headless_inspector --intercept-menu` 拦截。
//!
//! 用法：`menu_popper [normal|ownerdraw|cmd]`
//! `cmd` 模式：不用 TPM_RETURNCMD，菜单被取消后继续运行 40 秒的消息循环，收到 WM_COMMAND 就打印命令 ID 并退出，
//! 用来端到端验证 `execute_menu_command`。
//! 输出：`TrackPopupMenu returned: <命令ID>`（0 表示菜单被取消/被关闭），以及开始/结束耗时。
//! 菜单弹出 `secs` 秒（默认 4）后若仍未被关闭，会自行 `EndMenu` 以免挂住。

use std::time::Instant;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

const TIMER_ID: usize = 1;

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            println!("WM_COMMAND received: id={}", wp.0 & 0xFFFF);
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_ID => {
            let _ = unsafe { EndMenu() };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let ownerdraw = mode == "ownerdraw";
    let cmd_mode = mode == "cmd";
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("WinDeskKitMenuPopper");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("menu popper"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            300,
            300,
            300,
            200,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        let _ = SetForegroundWindow(hwnd);

        if mode == "menubar" {
            // 菜单栏下拉：给窗口加一个菜单栏，用 SC_KEYMENU 打开"文件"下拉，测量它保持打开了多久。
            // 被（错误地）拦截时会在几十毫秒内被取消；不被拦截时会一直开到 4 秒定时器 EndMenu。
            let bar = CreateMenu().unwrap();
            let file = CreatePopupMenu().unwrap();
            let _ = AppendMenuW(file, MF_STRING, 4001, w!("新建(&N)"));
            let _ = AppendMenuW(file, MF_STRING, 4002, w!("退出(&X)"));
            let _ = AppendMenuW(bar, MF_POPUP, file.0 as usize, w!("文件(&F)"));
            let _ = SetMenu(hwnd, Some(bar));
            let _ = DrawMenuBar(hwnd);
            SetTimer(Some(hwnd), TIMER_ID, 4000, None);
            let _ = PostMessageW(
                Some(hwnd),
                WM_SYSCOMMAND,
                WPARAM(SC_KEYMENU as usize),
                LPARAM('f' as isize),
            );
            // 菜单打开后本线程阻塞在 DefWindowProc 的模态菜单循环里，只能从另一个线程采样
            let ui_tid = windows::Win32::System::Threading::GetCurrentThreadId();
            let sampler = std::thread::spawn(move || {
                let t0 = Instant::now();
                let mut entered: Option<Instant> = None;
                while t0.elapsed() < std::time::Duration::from_secs(8) {
                    let mut gti = GUITHREADINFO {
                        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                        ..Default::default()
                    };
                    let _ = GetGUIThreadInfo(ui_tid, &mut gti);
                    let in_menu = (gti.flags.0 & 0x4) != 0;
                    if in_menu && entered.is_none() {
                        entered = Some(Instant::now());
                    }
                    if !in_menu && entered.is_some() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                entered.map(|t| t.elapsed().as_millis())
            });
            println!("opening menu bar dropdown");
            let t0 = Instant::now();
            let mut msg = MSG::default();
            while !sampler.is_finished() && t0.elapsed() < std::time::Duration::from_secs(9) {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            match sampler.join().ok().flatten() {
                Some(ms) => println!("menu bar dropdown stayed open {ms} ms"),
                None => println!("menu bar dropdown never opened"),
            }
            return;
        }

        let menu = CreatePopupMenu().unwrap();
        let sub = CreatePopupMenu().unwrap();
        let _ = AppendMenuW(sub, MF_STRING, 2001, w!("子菜单命令 1"));
        let _ = AppendMenuW(menu, MF_STRING, 1001, w!("打开(&O)"));
        let _ = AppendMenuW(menu, MF_STRING | MF_CHECKED, 1002, w!("已勾选"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 1003, w!("禁用项"));
        let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("更多"));
        if ownerdraw {
            let _ = AppendMenuW(menu, MF_OWNERDRAW, 3001, PCWSTR::null());
        }

        SetTimer(Some(hwnd), TIMER_ID, 4000, None);
        let t0 = Instant::now();
        println!("popping menu (ownerdraw={ownerdraw})");
        let flags = if cmd_mode {
            TPM_LEFTALIGN | TPM_TOPALIGN
        } else {
            TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN
        };
        let cmd = TrackPopupMenu(menu, flags, 400, 400, Some(0), hwnd, None);
        println!(
            "TrackPopupMenu returned: {} after {} ms",
            cmd.0,
            t0.elapsed().as_millis()
        );
        if cmd_mode {
            let _ = KillTimer(Some(hwnd), TIMER_ID);
            println!("waiting up to 40s for WM_COMMAND...");
            let end = Instant::now() + std::time::Duration::from_secs(40);
            let mut msg = MSG::default();
            while Instant::now() < end {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        return;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            println!("no WM_COMMAND received");
        }
    }
}
