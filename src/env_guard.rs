//! 模块 6：系统环境适配与自愈 (`env_guard`)
//!
//! 核心职责：
//! 1. **UIPI 跨权限消息放行**：通过 `ChangeWindowMessageFilterEx` 放行 `WM_COPYDATA` 等消息，
//!    解决以管理员权限运行的软件无法向普通权限自定义外壳注册托盘图标的问题。
//! 2. **智能 `Win` 键拦截**：通过低级键盘钩子 `WH_KEYBOARD_LL` 区分“单按 `Win` 键”（拦截原生开始菜单并抛出 `WinKeyPressed` 事件）
//!    与“`Win + X/R/D/V` 组合快捷键”（无感放行系统快捷键）。
//! 3. **锁屏/解锁与休眠自愈**：通过 `WTSRegisterSessionNotification` 监听 `WM_WTSSESSION_CHANGE`，
//!    并在会话解锁或 `explorer.exe` 重启(`TaskbarCreated`)时自动重新接管外壳状态。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_LWIN,
    VK_RWIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, ChangeWindowMessageFilterEx, DispatchMessageW, GetMessageW, PeekMessageW,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT,
    MSG, MSGFLT_ALLOW, PM_NOREMOVE, WH_KEYBOARD_LL, WM_COPYDATA, WM_KEYDOWN, WM_KEYUP, WM_QUIT,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::error::{ShellError, ShellResult};
use crate::events::{EnvGuardEvent, SessionState, ShellEvent};

/// `WM_WTSSESSION_CHANGE` 常量 (`0x02B1`)
pub const WM_WTSSESSION_CHANGE_MSG: u32 = 0x02B1;
/// 会话加锁 (`WTS_SESSION_LOCK = 0x7`)
pub const WTS_SESSION_LOCK_CODE: usize = 0x7;
/// 会话解锁 (`WTS_SESSION_UNLOCK = 0x8`)
pub const WTS_SESSION_UNLOCK_CODE: usize = 0x8;
/// 会话登录 (`WTS_SESSION_LOGON = 0x5`)
pub const WTS_SESSION_LOGON_CODE: usize = 0x5;
/// 会话注销 (`WTS_SESSION_LOGOFF = 0x6`)
pub const WTS_SESSION_LOGOFF_CODE: usize = 0x6;

static WIN_KEY_DOWN: AtomicBool = AtomicBool::new(false);
static WIN_COMBO_USED: AtomicBool = AtomicBool::new(false);
static WIN_KEY_EVENT_TX: OnceLock<Mutex<Option<Sender<ShellEvent>>>> = OnceLock::new();

/// 为指定宿主窗口配置 UIPI（用户界面特权隔离）跨权限消息白名单
///
/// 放行 `WM_COPYDATA` 及可选自定义消息（如 `TaskbarCreated`），确保管理员权限进程也能向本窗口发送托盘报文。
pub fn allow_uipi_messages(hwnd: HWND, extra_messages: &[u32]) -> ShellResult<()> {
    unsafe {
        ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None)
            .map_err(|e| ShellError::from_win32("ChangeWindowMessageFilterEx(WM_COPYDATA)", e))?;

        for &msg in extra_messages {
            if msg != 0 {
                let _ = ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None);
            }
        }
    }
    Ok(())
}

/// 为指定窗口注册 WTS 会话状态变更通知（锁屏/解锁/登录/注销）
pub fn register_session_notification(hwnd: HWND) -> ShellResult<()> {
    unsafe {
        WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION)
            .map_err(|e| ShellError::from_win32("WTSRegisterSessionNotification", e))
    }
}

/// 注销 WTS 会话状态变更通知
pub fn unregister_session_notification(hwnd: HWND) {
    unsafe {
        let _ = WTSUnRegisterSessionNotification(hwnd);
    }
}

/// 将 `WM_WTSSESSION_CHANGE` 的 `wParam` 解析为 `SessionState`
pub fn parse_wts_session_code(wparam: usize) -> Option<SessionState> {
    match wparam {
        WTS_SESSION_LOCK_CODE => Some(SessionState::Locked),
        WTS_SESSION_UNLOCK_CODE => Some(SessionState::Unlocked),
        WTS_SESSION_LOGON_CODE => Some(SessionState::Logon),
        WTS_SESSION_LOGOFF_CODE => Some(SessionState::Logoff),
        _ => None,
    }
}

/// 低级键盘钩子（`WH_KEYBOARD_LL`）RAII 守卫，用于拦截单按 `Win` 键。
///
/// 钩子运行在**独立线程**上：低级键盘钩子回调在安装线程的消息循环里执行，系统对它有超时限制
/// （`LowLevelHooksTimeout`）。如果和会做阻塞跨进程调用的消息泵共用线程，全系统键盘输入会卡顿，
/// 多次超时后 Windows 还会**静默摘除**钩子。
pub struct WinKeyHookGuard {
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl WinKeyHookGuard {
    /// 安装低级键盘钩子，单按 `Win` 键松开时向 `tx` 发送 `ShellEvent::EnvGuard(EnvGuardEvent::WinKeyPressed)`
    pub fn install(tx: Sender<ShellEvent>) -> ShellResult<Self> {
        let cell = WIN_KEY_EVENT_TX.get_or_init(|| Mutex::new(None));
        if let Ok(mut guard) = cell.lock() {
            *guard = Some(tx);
        }

        let (init_tx, init_rx) = mpsc::sync_channel::<ShellResult<u32>>(1);
        let join = std::thread::Builder::new()
            .name("win-desk-kit-keyhook".into())
            .spawn(move || unsafe {
                // 先确保本线程有消息队列，之后 PostThreadMessage(WM_QUIT) 才一定能送达
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                let hook =
                    match SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), None, 0)
                    {
                        Ok(h) => h,
                        Err(e) => {
                            let _ = init_tx.send(Err(ShellError::from_win32(
                                "SetWindowsHookExW(WH_KEYBOARD_LL)",
                                e,
                            )));
                            return;
                        }
                    };
                let _ = init_tx.send(Ok(GetCurrentThreadId()));
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(hook);
            })
            .map_err(|e| ShellError::MessagePumpError(format!("启动键盘钩子线程失败: {e}")))?;

        match init_rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                thread_id,
                join: Some(join),
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Self::clear_sender();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Self::clear_sender();
                Err(ShellError::MessagePumpError("键盘钩子线程异常退出".into()))
            }
        }
    }

    fn clear_sender() {
        if let Some(cell) = WIN_KEY_EVENT_TX.get() {
            if let Ok(mut guard) = cell.lock() {
                *guard = None;
            }
        }
    }
}

impl Drop for WinKeyHookGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        Self::clear_sender();
    }
}
unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let vk = VIRTUAL_KEY(kb.vkCode as u16);
        let msg = wparam.0 as u32;
        let is_key_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_key_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;

        // 0xFF 虚拟静默键：由本钩子注入以抑制 Windows 原生开始菜单弹出，直接放行
        if kb.vkCode == 0xFF {
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }

        if vk == VK_LWIN || vk == VK_RWIN {
            if is_key_down {
                if !WIN_KEY_DOWN.swap(true, Ordering::SeqCst) {
                    WIN_COMBO_USED.store(false, Ordering::SeqCst);
                }
            } else if is_key_up {
                let was_down = WIN_KEY_DOWN.swap(false, Ordering::SeqCst);
                let combo_used = WIN_COMBO_USED.swap(false, Ordering::SeqCst);

                if was_down && !combo_used {
                    // 用户单独按下并释放了 Win 键：注入一次无害的 0xFF 虚拟键脉冲打断 explorer 原生开始菜单触发，
                    // 并向 UI 层抛出自定义开始菜单事件
                    suppress_native_start_menu_pulse();
                    if let Some(cell) = WIN_KEY_EVENT_TX.get() {
                        if let Ok(guard) = cell.lock() {
                            if let Some(tx) = guard.as_ref() {
                                let _ = tx.send(ShellEvent::EnvGuard(EnvGuardEvent::WinKeyPressed));
                            }
                        }
                    }
                }
            }
        } else if is_key_down && WIN_KEY_DOWN.load(Ordering::SeqCst) {
            // Win 键按住期间按下了其他键（如 Win+R, Win+E, Win+D），标记为组合键放行
            WIN_COMBO_USED.store(true, Ordering::SeqCst);
        }
    }

    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// 发送一个未映射虚拟键 (`0xFF`) 按下+抬起脉冲，使 Windows 认为 `Win` 组合键已消费，从而不弹出原生开始菜单，
/// 同时完整保留 `Win+E`/`Win+R` 等系统组合快捷键功能。
fn suppress_native_start_menu_pulse() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0xFF),
                    wScan: 0,
                    dwFlags: Default::default(),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0xFF),
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}
