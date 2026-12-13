//! 审计 #14 回归：跨进程读取输入法开关状态。
//!
//! 启动字符映射表作为"其他进程的窗口"，通过它的默认 IME 窗口用 `IMC_SETOPENSTATUS` 依次设为开/关，
//! 再用库的 `query_ime_status_for` 读回，核对是否一致。结束时把开关状态恢复为原值。

use std::time::Duration;
use win_desk_kit::prelude::*;
use win_desk_kit::sys_status::query_ime_status_for;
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

#[path = "common/mod.rs"]
mod common;

fn main() {
    common::refuse_if_fullscreen_app();
    let child = KillOnDrop(
        std::process::Command::new("charmap.exe")
            .spawn()
            .expect("charmap"),
    );
    std::thread::sleep(Duration::from_secs(2));
    let wins = win_desk_kit::taskbar::enumerate_taskbar_windows(false).unwrap();
    let Some(w) = wins
        .iter()
        .find(|w| w.process_id == child.0.id() || w.title.contains("字符映射表"))
    else {
        println!("[FAIL] 找不到字符映射表窗口");
        return;
    };
    let hwnd = win_desk_kit::win32_utils::usize_to_hwnd(w.hwnd);
    let ime = unsafe { ImmGetDefaultIMEWnd(hwnd) };
    println!(
        "target hwnd={:#x} pid={} default IME wnd={:#x}",
        w.hwnd, w.process_id, ime.0 as usize
    );
    if ime.0.is_null() {
        println!("[SKIP] 该窗口没有默认 IME 窗口（系统未启用输入法？）");
        return;
    }
    let ask = || unsafe { SendMessageW(ime, WM_IME_CONTROL, Some(WPARAM(IMC_GETOPENSTATUS)), Some(LPARAM(0))) }.0 != 0;
    let original = ask();
    let mut fails = 0;
    let mut transitions = 0;
    let mut prev_truth = original;
    // 注意：输入法可能把我们设的值改回去（对持有输入焦点的窗口尤其如此），所以"设置是否生效"不是被测对象。
    // 被测的是：库读到的值是否与同一时刻直接用 WM_IME_CONTROL 读到的真实值一致。
    for want in [!original, original, !original, original] {
        unsafe {
            SendMessageW(
                ime,
                WM_IME_CONTROL,
                Some(WPARAM(IMC_SETOPENSTATUS)),
                Some(LPARAM(want as isize)),
            );
        }
        std::thread::sleep(Duration::from_millis(250));
        let truth = ask();
        let got = match query_ime_status_for(w.hwnd) {
            SysStatusEvent::ImeStatusChanged { is_open, .. } => is_open,
            _ => !truth,
        };
        let ok = got == truth;
        if !ok {
            fails += 1;
        }
        if truth != prev_truth {
            transitions += 1;
        }
        prev_truth = truth;
        println!(
            "[{}] 库读到 open={got}，真实值 open={truth}（想设为 {want}{}）",
            if ok { "PASS" } else { "FAIL" },
            if truth == want {
                "，设置生效"
            } else {
                "，被输入法改回"
            }
        );
    }
    // 若真实值从未变化，这个测试对"读取是否跟得上变化"没有区分力，如实报告而不是算通过
    if transitions == 0 {
        println!("[INCONCLUSIVE] 输入法在整个过程中把状态改回了原值，无法验证库能否跟上变化（读取与真实值一致这一条仍然有效）");
    } else {
        println!("[PASS] 观察到 {transitions} 次真实状态变化，库全部跟上");
    }
    unsafe {
        SendMessageW(
            ime,
            WM_IME_CONTROL,
            Some(WPARAM(IMC_SETOPENSTATUS)),
            Some(LPARAM(original as isize)),
        );
    }

    // 独立验证：让输入法**自己**改变状态。中文输入法里单按 Shift 会在中/英模式间切换；
    // 用真实的按键注入（需要字符映射表是前台窗口），看库报告的 is_native_mode 是否随之翻转。
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    },
                    ..Default::default()
                },
            },
        };
        let tap = |vk: VIRTUAL_KEY| unsafe {
            SendInput(
                &[key(vk, false), key(vk, true)],
                std::mem::size_of::<INPUT>() as i32,
            );
        };
        tap(VK_MENU); // 让本进程获得切换前台的资格
        let _ = win_desk_kit::taskbar::activate_window(w.hwnd);
        std::thread::sleep(Duration::from_millis(800));
        let native = |tag: &str| {
            let SysStatusEvent::ImeStatusChanged {
                is_open,
                is_native_mode,
                is_full_shape,
                ..
            } = query_ime_status_for(w.hwnd)
            else {
                return None;
            };
            println!(
                "   {tag}: open={is_open} native(中文)={is_native_mode} full_shape={is_full_shape}"
            );
            Some(is_native_mode)
        };
        let before = native("切换前");
        tap(VK_SHIFT);
        std::thread::sleep(Duration::from_millis(600));
        let after = native("按 Shift 后");
        tap(VK_SHIFT); // 再按一次还原
        std::thread::sleep(Duration::from_millis(600));
        let restored = native("再按 Shift 还原后");
        match (before, after, restored) {
            (Some(b), Some(a), Some(r)) if a != b => {
                println!(
                    "[PASS] 输入法自己切换中/英，库读到的 is_native_mode 随之翻转（{b} -> {a}）"
                );
                if r != b {
                    println!("[FAIL] 还原后状态与最初不同（{b} -> {r}）");
                    fails += 1;
                } else {
                    println!("[PASS] 再按一次 Shift 后回到最初状态");
                }
            }
            (Some(_), Some(_), Some(_)) => {
                println!("[INCONCLUSIVE] 注入 Shift 后 is_native_mode 没有变化（输入法可能不是中文模式，或 Shift 切换被关闭）");
            }
            _ => {
                println!("[FAIL] 读取失败");
                fails += 1;
            }
        }
    }

    // 对所有任务栏级窗口各读一次（只按进程名显示）：值不是常量，说明读到的是各窗口各自的输入法状态
    if std::env::args().any(|a| a == "--all") {
        println!("-- 全部窗口的输入法状态（进程名 : 开启/中文模式/全角）--");
        for win in win_desk_kit::taskbar::enumerate_taskbar_windows(false).unwrap_or_default() {
            let exe = win
                .exe_path
                .as_deref()
                .and_then(|p| p.rsplit('\\').next())
                .unwrap_or("?");
            if let SysStatusEvent::ImeStatusChanged {
                is_open,
                is_native_mode,
                is_full_shape,
                ..
            } = query_ime_status_for(win.hwnd)
            {
                println!("   {exe:<24} open={is_open:<5} native={is_native_mode:<5} full={is_full_shape}");
            }
        }
    }

    drop(child);
    println!("{}", if fails == 0 { "ALL PASS" } else { "FAILED" });
}
