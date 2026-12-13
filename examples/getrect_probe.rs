//! 探针：弄清 `Shell_NotifyIconGetRect` 的线协议。
//! 在 Enhance 模式（原生任务栏存活）下，用相同的 WM_COPYDATA 请求直接问资源管理器，
//! 对比 LRESULT / 回写数据 与 API 返回的 RECT。
//! 用法：`getrect_probe <owner_hwnd(十六进制)> <uid>`

use std::mem::size_of;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::Shell::{Shell_NotifyIconGetRect, NOTIFYICONIDENTIFIER};
use windows::Win32::UI::WindowsAndMessaging::*;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let hwnd = usize::from_str_radix(
        a.get(1)
            .map(|s| s.trim_start_matches("0x"))
            .unwrap_or("305c6"),
        16,
    )
    .unwrap();
    let uid: u32 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(2);

    // 1) 官方 API
    let nid = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: HWND(hwnd as *mut _),
        uID: uid,
        ..Default::default()
    };
    let r = unsafe { Shell_NotifyIconGetRect(&nid) };
    let rc = r.as_ref().map(|r| *r).unwrap_or(RECT::default());
    println!(
        "sizeof(NOTIFYICONIDENTIFIER)={}",
        size_of::<NOTIFYICONIDENTIFIER>()
    );
    println!(
        "Shell_NotifyIconGetRect -> {:?}  rect=({}, {}, {}, {})",
        r.as_ref().map(|_| "S_OK").map_err(|e| e.code()),
        rc.left,
        rc.top,
        rc.right,
        rc.bottom
    );

    // 2) 手工构造 dwData=3 请求，直接发给 Shell_TrayWnd，观察返回值
    let tray = unsafe { FindWindowW(w!("Shell_TrayWnd"), None).unwrap_or_default() };
    let mut buf = [0u8; 40];
    buf[0..4].copy_from_slice(&0x3475_3423u32.to_le_bytes());
    buf[4..8].copy_from_slice(&2u32.to_le_bytes());
    buf[8..12].copy_from_slice(&32u32.to_le_bytes());
    buf[16..20].copy_from_slice(&(hwnd as u32).to_le_bytes());
    buf[20..24].copy_from_slice(&uid.to_le_bytes());
    let cds = COPYDATASTRUCT {
        dwData: 3,
        cbData: 40,
        lpData: buf.as_mut_ptr() as *mut _,
    };
    let mut res = 0usize;
    let ok = unsafe {
        SendMessageTimeoutW(
            tray,
            WM_COPYDATA,
            WPARAM(hwnd),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut res),
        )
    };
    println!(
        "manual WM_COPYDATA(dwData=3) ok={:?} LRESULT={:#018x}",
        ok, res
    );
    println!(
        "   as 4x u16: {:#06x} {:#06x} {:#06x} {:#06x}",
        res & 0xffff,
        (res >> 16) & 0xffff,
        (res >> 32) & 0xffff,
        (res >> 48) & 0xffff
    );
    println!("buffer after call: {:02x?}", &buf[..40]);
}
