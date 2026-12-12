//! 审计 #14 回归：跨进程读取输入法开关状态。
//!
//! 启动字符映射表作为"其他进程的窗口"，通过它的默认 IME 窗口用 `IMC_SETOPENSTATUS` 依次设为开/关，
//! 再用库的 `query_ime_status_for` 读回，核对是否一致。结束时把开关状态恢复为原值。

use std::time::Duration;
use win_desk_kit::sys_status::query_ime_status_for;
use win_desk_kit::prelude::*;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_IME_CONTROL};

const IMC_GETOPENSTATUS: usize = 0x0005;
const IMC_SETOPENSTATUS: usize = 0x0006;

/// 离开作用域（含提前返回）时结束并回收子进程
struct KillOnDrop(std::process::Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn main() {
    let child = KillOnDrop(std::process::Command::new("charmap.exe").spawn().expect("charmap"));
    std::thread::sleep(Duration::from_secs(2));
    let wins = win_desk_kit::taskbar::enumerate_taskbar_windows(false).unwrap();
    let Some(w) = wins.iter().find(|w| w.process_id == child.0.id() || w.title.contains("字符映射表")) else {
        println!("[FAIL] 找不到字符映射表窗口");
        return;
    };
    let hwnd = win_desk_kit::win32_utils::usize_to_hwnd(w.hwnd);
    let ime = unsafe { ImmGetDefaultIMEWnd(hwnd) };
    println!("target hwnd={:#x} pid={} default IME wnd={:#x}", w.hwnd, w.process_id, ime.0 as usize);
    if ime.0.is_null() {
        println!("[SKIP] 该窗口没有默认 IME 窗口（系统未启用输入法？）");
        return;
    }
    let original = unsafe { SendMessageW(ime, WM_IME_CONTROL, Some(WPARAM(IMC_GETOPENSTATUS)), Some(LPARAM(0))) }.0 != 0;
    let mut fails = 0;
    for want in [true, false, true] {
        unsafe {
            SendMessageW(ime, WM_IME_CONTROL, Some(WPARAM(IMC_SETOPENSTATUS)), Some(LPARAM(want as isize)));
        }
        std::thread::sleep(Duration::from_millis(200));
        let got = match query_ime_status_for(w.hwnd) {
            SysStatusEvent::ImeStatusChanged { is_open, .. } => is_open,
            _ => false,
        };
        let ok = got == want;
        if !ok {
            fails += 1;
        }
        println!("[{}] set open={want} -> query_ime_status_for reports open={got}", if ok { "PASS" } else { "FAIL" });
    }
    unsafe {
        SendMessageW(ime, WM_IME_CONTROL, Some(WPARAM(IMC_SETOPENSTATUS)), Some(LPARAM(original as isize)));
    }
    drop(child);
    println!("{}", if fails == 0 { "ALL PASS" } else { "FAILED" });
}
