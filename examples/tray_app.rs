//! 测试用托盘程序：用真实的 `Shell_NotifyIconW` 注册图标，并把收到的回调消息解码后打印到 stdout。
//!
//! 用法：`tray_app <v1|v4> <名称>`
//! 行为时间线：注册 -> 1.5s 修改提示文字 -> 2.5s 弹气泡 -> 之后一直响应回调；
//! 收到 `TaskbarCreated` 时重新注册；stdin 读到 "delete" 行时发 NIM_DELETE 并退出。
//! 每个事件打印一行，形如 `CB event=WM_RBUTTONUP id=1 x=100 y=200` / `REREGISTERED` / `DELETED`。

use std::io::BufRead;
use std::mem::size_of;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_TRAY: u32 = WM_APP + 1;
const WM_CMD_DELETE: u32 = WM_APP + 2;
const ICON_ID: u32 = 7;

static mut V4: bool = false;
static mut NAME: String = String::new();
static mut TB_CREATED: u32 = 0;

fn nid(hwnd: HWND, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
    let mut n = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        uFlags: flags,
        uCallbackMessage: WM_TRAY,
        hIcon: unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
        ..Default::default()
    };
    set_tip(&mut n, unsafe { (*std::ptr::addr_of!(NAME)).as_str() });
    n
}

fn set_tip(n: &mut NOTIFYICONDATAW, s: &str) {
    n.szTip = [0; 128];
    for (i, c) in s.encode_utf16().take(127).enumerate() {
        n.szTip[i] = c;
    }
}

unsafe fn add_icon(hwnd: HWND) {
    let mut n = nid(hwnd, NIF_MESSAGE | NIF_ICON | NIF_TIP);
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &n) };
    println!("ADDED ok={}", ok.as_bool());
    if unsafe { V4 } {
        n.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let ok = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &n) };
        println!("SETVERSION4 ok={}", ok.as_bool());
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            m if m == WM_TRAY => {
                let (event, id, x, y) = if V4 {
                    // V4：LOWORD(lParam)=事件，HIWORD(lParam)=图标 ID，wParam 的低/高 16 位=屏幕 x/y（有符号）
                    (
                        (lp.0 as u32) & 0xFFFF,
                        ((lp.0 as u32) >> 16) & 0xFFFF,
                        (wp.0 as u32 & 0xFFFF) as i16 as i32,
                        ((wp.0 as u32 >> 16) & 0xFFFF) as i16 as i32,
                    )
                } else {
                    // V1：wParam=图标 ID，lParam=鼠标消息
                    (lp.0 as u32, wp.0 as u32, -1, -1)
                };
                let name = match event {
                    WM_LBUTTONDOWN => "WM_LBUTTONDOWN".to_string(),
                    WM_LBUTTONUP => "WM_LBUTTONUP".to_string(),
                    WM_LBUTTONDBLCLK => "WM_LBUTTONDBLCLK".to_string(),
                    WM_RBUTTONDOWN => "WM_RBUTTONDOWN".to_string(),
                    WM_RBUTTONUP => "WM_RBUTTONUP".to_string(),
                    WM_MBUTTONDOWN => "WM_MBUTTONDOWN".to_string(),
                    WM_MBUTTONUP => "WM_MBUTTONUP".to_string(),
                    WM_MOUSEMOVE => "WM_MOUSEMOVE".to_string(),
                    WM_CONTEXTMENU => "WM_CONTEXTMENU".to_string(),
                    e if e == WM_USER => "NIN_SELECT".to_string(),
                    e if e == WM_USER + 1 => "NIN_KEYSELECT".to_string(),
                    e if e == WM_USER + 2 => "NIN_BALLOONSHOW".to_string(),
                    e if e == WM_USER + 3 => "NIN_BALLOONHIDE".to_string(),
                    e if e == WM_USER + 4 => "NIN_BALLOONTIMEOUT".to_string(),
                    e if e == WM_USER + 5 => "NIN_BALLOONUSERCLICK".to_string(),
                    e if e == WM_USER + 6 => "NIN_POPUPOPEN".to_string(),
                    e if e == WM_USER + 7 => "NIN_POPUPCLOSE".to_string(),
                    e => format!("{e:#x}"),
                };
                println!("CB event={name} id={id} x={x} y={y}");
                LRESULT(0)
            }
            m if m == WM_CMD_DELETE => {
                let n = nid(hwnd, NOTIFY_ICON_DATA_FLAGS(0));
                let ok = Shell_NotifyIconW(NIM_DELETE, &n);
                println!("DELETED ok={}", ok.as_bool());
                PostQuitMessage(0);
                LRESULT(0)
            }
            m if m != 0 && m == TB_CREATED => {
                add_icon(hwnd);
                println!("REREGISTERED");
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    unsafe {
        V4 = args.get(1).map(|s| s == "v4").unwrap_or(false);
        NAME = args.get(2).cloned().unwrap_or_else(|| "wdk-test".into());
        TB_CREATED = RegisterWindowMessageW(w!("TaskbarCreated"));
        let hinst = GetModuleHandleW(None).unwrap();
        let class = w!("WdkTrayApp");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        });
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("wdk tray app"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap();
        // 很多程序的写法：先 NIM_MODIFY，失败（图标还不存在）再 NIM_ADD。宿主必须对未知图标的 MODIFY 返回 FALSE。
        let n = nid(hwnd, NIF_TIP);
        let ok = Shell_NotifyIconW(NIM_MODIFY, &n);
        println!("MODIFY_BEFORE_ADD ok={}", ok.as_bool());
        add_icon(hwnd);
        let v4 = V4;
        println!(
            "READY pid={} hwnd={:#x} v4={}",
            std::process::id(),
            hwnd.0 as usize,
            v4
        );

        // stdin 命令线程：收到 "delete" 就让窗口过程发 NIM_DELETE
        let h = hwnd.0 as usize;
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines().map_while(Result::ok) {
                match line.trim() {
                    "delete" => {
                        let _ = PostMessageW(
                            Some(HWND(h as *mut _)),
                            WM_CMD_DELETE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    "modify" => {
                        let mut n = nid(HWND(h as *mut _), NIF_TIP);
                        set_tip(
                            &mut n,
                            &format!("{} (modified)", (*std::ptr::addr_of!(NAME)).as_str()),
                        );
                        let ok = Shell_NotifyIconW(NIM_MODIFY, &n);
                        println!("MODIFIED ok={}", ok.as_bool());
                    }
                    "balloon" => {
                        let mut n = nid(HWND(h as *mut _), NIF_INFO);
                        for (i, c) in "wdk 气泡标题".encode_utf16().take(63).enumerate() {
                            n.szInfoTitle[i] = c;
                        }
                        for (i, c) in "wdk 气泡内容 body".encode_utf16().take(255).enumerate() {
                            n.szInfo[i] = c;
                        }
                        n.dwInfoFlags = NIIF_INFO;
                        let ok = Shell_NotifyIconW(NIM_MODIFY, &n);
                        println!("BALLOON ok={}", ok.as_bool());
                    }
                    _ => {}
                }
            }
        });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = PCWSTR::null();
    }
}
