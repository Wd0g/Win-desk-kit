//! 模块 2：第三方系统托盘 (`tray`)
//!
//! 核心职责：
//! 1. 接收并解析发往 `Shell_TrayWnd` 的 `WM_COPYDATA`（签名 `0x34753423`），兼容 V1~V4 协议与 32/64 位跨进程报文。
//! 2. 启动时通过 `RegisterWindowMessageW("TaskbarCreated")` + `SendNotifyMessageW(HWND_BROADCAST)` 唤醒所有已运行后台程序重新注册图标。
//! 3. 调用 `CopyIcon` + `GetDIBits` 将 `HICON` 实时光栅化为内存 `RGBA8` 字节流。
//! 4. 转发左/右键及悬停事件，并用 `AllowSetForegroundWindow` 把前台权限让给目标程序，使其自绘菜单能弹出并在失焦时关闭。

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Arc, RwLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Shell::{
    NIF_GUID, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_STATE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIM_SETFOCUS, NIM_SETVERSION, NIS_HIDDEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, PostMessageW,
    RegisterWindowMessageW, SendNotifyMessageW, SetCursorPos, HICON, HWND_BROADCAST, SM_CXSCREEN,
    SM_CYSCREEN, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_USER,
};

use crate::error::{ShellError, ShellResult};
use crate::events::{NotifyIconVersion, TrayClickAction, TrayEvent, TrayIconSnapshot, TrayItemKey};
use crate::win32_utils::{
    from_wide_slice, is_valid_window, rasterize_hicon_to_rgba, to_wide_null, usize_to_hwnd,
};

/// `shell32.dll` 发送给 `Shell_TrayWnd` 的 `WM_COPYDATA` `dwData` 标识
pub const SH_TRAY_COPYDATA_ID: usize = 1;

/// `SHELLTRAYDATA` 报文魔数签名 (`0x34753423`)
pub const SHELL_TRAY_MAGIC_SIGNATURE: u32 = 0x3475_3423;

/// `NIN_SELECT` 常量 (`WM_USER + 0`)
pub const NIN_SELECT: u32 = WM_USER;
/// `NIN_KEYSELECT` (`NIN_SELECT | NINF_KEY`)
pub const NIN_KEYSELECT: u32 = WM_USER + 1;
/// `NIN_BALLOONSHOW`
pub const NIN_BALLOONSHOW: u32 = WM_USER + 2;
/// `NIN_BALLOONHIDE`
pub const NIN_BALLOONHIDE: u32 = WM_USER + 3;
/// `NIN_BALLOONTIMEOUT`
pub const NIN_BALLOONTIMEOUT: u32 = WM_USER + 4;
/// `NIN_BALLOONUSERCLICK`
pub const NIN_BALLOONUSERCLICK: u32 = WM_USER + 5;
/// `NIN_POPUPOPEN`（仅 V4）
pub const NIN_POPUPOPEN: u32 = WM_USER + 6;
/// `NIN_POPUPCLOSE`（仅 V4）
pub const NIN_POPUPCLOSE: u32 = WM_USER + 7;

/// `shell32.dll` 跨进程（兼容 WOW64 32位与 64位）固定布局的 `NOTIFYICONDATAW` 报文体。
///
/// 字段名与 Win32 `NOTIFYICONDATAW` 一一对应（含义见 MSDN），因此不逐字段重复文档。
///
/// 注意：Windows 内核中 `HWND` 与 `HICON` 有效句柄值均在低 32 位，
/// `shell32!Shell_NotifyIconW` 在封装 `WM_COPYDATA` 时统一使用 32 位固定宽度字段以便 32/64 位进程互操作。
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(missing_docs)]
pub struct WireNotifyIconDataW {
    pub cb_size: u32,
    pub hwnd: u32,
    pub u_id: u32,
    pub u_flags: u32,
    pub u_callback_message: u32,
    pub h_icon: u32,
    pub sz_tip: [u16; 128],
    pub dw_state: u32,
    pub dw_state_mask: u32,
    pub sz_info: [u16; 256],
    pub u_timeout_or_version: u32,
    pub sz_info_title: [u16; 64],
    pub dw_info_flags: u32,
    pub guid_item: [u8; 16],
    pub h_balloon_icon: u32,
}

/// `SHELLTRAYDATA` 完整报文头 + 载荷
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(missing_docs)]
pub struct WireShellTrayPacket {
    pub dw_signature: u32,
    pub dw_message: u32,
    pub nid: WireNotifyIconDataW,
}

static SELF_BROADCAST_AT: std::sync::Mutex<Option<std::time::Instant>> =
    std::sync::Mutex::new(None);

fn mark_self_broadcast() {
    if let Ok(mut g) = SELF_BROADCAST_AT.lock() {
        *g = Some(std::time::Instant::now());
    }
}

/// 最近 3 秒内是否由本库自己广播过 `TaskbarCreated`（用于区分“自己的广播”与“explorer 真正重启”）
pub(crate) fn recently_self_broadcast() -> bool {
    SELF_BROADCAST_AT
        .lock()
        .ok()
        .and_then(|g| *g)
        .map(|t| t.elapsed() < std::time::Duration::from_secs(3))
        .unwrap_or(false)
}

/// 全局广播 `TaskbarCreated` 消息，通知所有后台常驻应用重新向当前托盘宿主注册图标
///
/// 使用 `SendNotifyMessageW(HWND_BROADCAST)` 异步非阻塞广播，避免单个无响应软件卡死主线程。
pub fn broadcast_taskbar_created() -> ShellResult<u32> {
    mark_self_broadcast();
    let name = to_wide_null("TaskbarCreated");
    let msg_id = unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) };
    if msg_id == 0 {
        return Err(ShellError::last_os_error(
            "RegisterWindowMessageW(TaskbarCreated) 失败",
        ));
    }

    unsafe {
        SendNotifyMessageW(HWND_BROADCAST, msg_id, WPARAM(0), LPARAM(0))
            .map_err(|e| ShellError::from_win32("SendNotifyMessageW(TaskbarCreated)", e))?;
    }

    Ok(msg_id)
}

/// 第三方托盘图标状态注册表与协议解析器
#[derive(Debug, Default, Clone)]
pub struct TrayRegistry {
    items: Arc<RwLock<HashMap<TrayItemKey, TrayIconSnapshot>>>,
    /// UI 层上报的图标屏幕矩形
    rects: Arc<RwLock<HashMap<TrayItemKey, crate::config::ScreenRect>>>,
}

impl TrayRegistry {
    /// 创建空的托盘状态注册表
    pub fn new() -> Self {
        Self {
            items: Arc::new(RwLock::new(HashMap::new())),
            rects: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// 获取当前所有有效托盘图标快照列表（自动剔除宿主窗口已销毁的僵尸图标）
    pub fn list_icons(&self) -> Vec<TrayIconSnapshot> {
        let mut guard = match self.items.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        guard.retain(|key, _| is_valid_window(usize_to_hwnd(key.owner_hwnd)));
        if let Ok(mut rects) = self.rects.write() {
            rects.retain(|k, _| guard.contains_key(k));
        }
        guard.values().cloned().collect()
    }

    /// 根据唯一键查询单个托盘图标快照
    pub fn get_icon(&self, key: &TrayItemKey) -> Option<TrayIconSnapshot> {
        let guard = match self.items.read() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get(key).cloned()
    }

    /// 解析 `WM_COPYDATA` 指针并更新内部注册表。
    ///
    /// 返回 `Some(events)` 表示这是一条合法的托盘请求且**处理成功**（`Shell_NotifyIcon` 应返回 `TRUE`，
    /// `events` 可能为空，例如 `NIM_SETFOCUS`）；`None` 表示不是托盘报文或处理失败（应返回 `FALSE`）。
    ///
    /// # Safety
    /// 调用方必须确保 `cds_ptr` 来自真实的 `WM_COPYDATA` `lParam` 或有效内存块。
    pub unsafe fn handle_wm_copydata(
        &self,
        cds_ptr: *const COPYDATASTRUCT,
    ) -> Option<Vec<TrayEvent>> {
        if cds_ptr.is_null() {
            return None;
        }
        let cds = unsafe { &*cds_ptr };
        if cds.dwData != SH_TRAY_COPYDATA_ID || cds.lpData.is_null() {
            return None;
        }

        // 校验最小报文长度（至少包含签名、消息类型及 V1 基础头部）
        let min_len = 8 + 24;
        if (cds.cbData as usize) < min_len {
            return None;
        }

        let raw_bytes =
            unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
        self.parse_tray_packet(raw_bytes)
    }

    /// 处理 `Shell_NotifyIconGetRect` 的线协议请求（`WM_COPYDATA`，`dwData == 3`）。
    ///
    /// 请求体（40 字节）：签名 `0x34753423`、`消息码`、`cbSize(32)`、保留、`hwnd(u32)`、`uID(u32)`、`GUID(16)`。
    /// 实测（对照真实 explorer 与被替换窗口的返回，见 `examples/getrect_probe.rs`）：
    /// 一次 API 调用会发两个请求，应答都放在 `LRESULT` 里，每个值是两个 16 位整数：
    /// - 消息码 `1`：`x | (y << 16)`，图标左上角（物理像素，16 位补码）
    /// - 消息码 `2`：`w | (h << 16)`，图标宽高
    ///
    /// 图标未注册时返回 `0`，API 随即失败（`E_FAIL`）。
    /// 很多应用（例如基于 `tray-icon` 的 Tauri 程序，包括 Clash Verge）在收到鼠标消息时会先调这个 API，
    /// 失败就**直接丢弃该次点击**，所以接管 `Shell_TrayWnd` 的外壳必须应答它。
    ///
    /// 返回 `Some(lresult)`；`None` 表示不是合法请求。
    pub(crate) fn handle_get_rect_request(&self, cds_ptr: *const COPYDATASTRUCT) -> Option<isize> {
        let cds = unsafe { &*cds_ptr };
        if cds.cbData < 24 || cds.lpData.is_null() {
            return None;
        }
        let b = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
        let sig = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        if sig != SHELL_TRAY_MAGIC_SIGNATURE {
            return None;
        }
        let code = u32::from_le_bytes([b[4], b[5], b[6], b[7]]);
        let hwnd = u32::from_le_bytes([b[16], b[17], b[18], b[19]]) as usize;
        let uid = u32::from_le_bytes([b[20], b[21], b[22], b[23]]);
        let guid = if cds.cbData >= 40 && b[24..40] != [0u8; 16] {
            let mut g = [0u8; 16];
            g.copy_from_slice(&b[24..40]);
            Some(g)
        } else {
            None
        };
        let key = TrayItemKey {
            owner_hwnd: hwnd,
            uid,
            guid,
        };
        let rect = self.icon_rect(&key)?;
        let pack = |a: i32, b: i32| -> isize {
            ((a as i16 as u16) as isize) | (((b as i16 as u16) as isize) << 16)
        };
        match code {
            1 => Some(pack(rect.left, rect.top)),
            2 => Some(pack(rect.width(), rect.height())),
            _ => Some(0),
        }
    }

    /// 当前登记的图标数量（不做窗口存活检查，仅供测试）
    #[cfg(test)]
    pub(crate) fn list_icons_unchecked_len(&self) -> usize {
        match self.items.read() {
            Ok(g) => g.len(),
            Err(p) => p.into_inner().len(),
        }
    }

    /// 当前登记的所有图标 key（不做窗口存活检查，仅供测试）
    #[cfg(test)]
    pub(crate) fn icon_keys(&self) -> Vec<TrayItemKey> {
        match self.items.read() {
            Ok(g) => g.keys().cloned().collect(),
            Err(p) => p.into_inner().keys().cloned().collect(),
        }
    }

    /// 由 UI 层告知某个托盘图标当前在屏幕上的矩形（物理像素），用于应答 `Shell_NotifyIconGetRect`。
    pub fn set_icon_rect(&self, key: &TrayItemKey, rect: crate::config::ScreenRect) {
        if let Ok(mut g) = self.rects.write() {
            g.insert(key.clone(), rect);
        }
    }

    /// 图标矩形：优先用 UI 层上报的；没有则按注册顺序在主屏底部条带右侧排成一排（近似值）。
    fn icon_rect(&self, key: &TrayItemKey) -> Option<crate::config::ScreenRect> {
        let guard = match self.items.read() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        // GUID 图标的 key 带 guid；请求里没带 guid 时按 (hwnd, uid) 宽松匹配
        let found = guard
            .keys()
            .find(|k| {
                *k == key
                    || (key.guid.is_none() && k.owner_hwnd == key.owner_hwnd && k.uid == key.uid)
            })
            .cloned()?;
        if let Ok(r) = self.rects.read() {
            if let Some(rect) = r.get(&found) {
                return Some(*rect);
            }
        }
        let mut keys: Vec<&TrayItemKey> = guard.keys().collect();
        keys.sort_by_key(|k| (k.owner_hwnd, k.uid));
        let index = keys.iter().position(|k| **k == found).unwrap_or(0) as i32;
        let (sw, sh, dpi) = unsafe {
            (
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
                GetDpiForSystem().max(96) as i32,
            )
        };
        let w = 32 * dpi / 96;
        let h = 48 * dpi / 96;
        let right = sw - index * w;
        Some(crate::config::ScreenRect::new(right - w, sh - h, right, sh))
    }
    /// 从原始字节切片解析 `SHELLTRAYDATA` 报文，返回产生的事件（失败时为空）。
    ///
    /// 需要区分"成功但无事件"与"失败"时请用 [`TrayRegistry::parse_tray_packet`]。
    pub fn parse_tray_packet_bytes(&self, bytes: &[u8]) -> Vec<TrayEvent> {
        self.parse_tray_packet(bytes).unwrap_or_default()
    }

    /// 从原始字节切片解析 `SHELLTRAYDATA` 报文。
    ///
    /// 语义与 explorer 一致：
    /// - `NIM_ADD`：新增；已存在时覆盖（宽松处理，`TaskbarCreated` 重新注册时常见）；
    /// - `NIM_MODIFY` / `NIM_DELETE` / `NIM_SETFOCUS` / `NIM_SETVERSION`：图标**不存在时失败**（返回 `None`）。
    ///   很多程序依赖"先 `NIM_MODIFY`，失败再 `NIM_ADD`"，把对未知图标的 MODIFY 当成新增会产生没有回调消息的图标。
    pub fn parse_tray_packet(&self, bytes: &[u8]) -> Option<Vec<TrayEvent>> {
        if bytes.len() < size_of::<u32>() * 6 {
            return None;
        }

        let signature = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if signature != SHELL_TRAY_MAGIC_SIGNATURE {
            return None;
        }

        let dw_message = u32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);

        // 拷贝到零填充的固定结构体缓冲，兼容 V1/V2/V3/V4 不同截断长度的报文
        let mut wire_nid: WireNotifyIconDataW = unsafe { std::mem::zeroed() };
        let copy_len = (bytes.len() - 8).min(size_of::<WireNotifyIconDataW>());
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes[8..].as_ptr(),
                &mut wire_nid as *mut WireNotifyIconDataW as *mut u8,
                copy_len,
            );
        }

        let owner_hwnd = wire_nid.hwnd as usize;
        let flags = wire_nid.u_flags;
        let guid = if (flags & NIF_GUID.0) != 0 && wire_nid.guid_item != [0u8; 16] {
            Some(wire_nid.guid_item)
        } else {
            None
        };

        let key = TrayItemKey {
            owner_hwnd,
            uid: wire_nid.u_id,
            guid,
        };

        let mut events = Vec::new();
        let mut guard = match self.items.write() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        match dw_message {
            x if x == NIM_DELETE.0 => {
                guard.remove(&key)?;
                if let Ok(mut rects) = self.rects.write() {
                    rects.remove(&key);
                }
                events.push(TrayEvent::IconRemoved(key));
            }
            x if x == NIM_SETFOCUS.0 => {
                // 程序把键盘焦点交还给托盘区；我们没有焦点概念，图标存在即视为成功
                if !guard.contains_key(&key) {
                    return None;
                }
            }
            x if x == NIM_SETVERSION.0 => {
                let existing = guard.get_mut(&key)?;
                existing.version = NotifyIconVersion::from(wire_nid.u_timeout_or_version);
                events.push(TrayEvent::IconModified(existing.clone()));
            }
            x if x == NIM_MODIFY.0 && !guard.contains_key(&key) => return None,
            x if x == NIM_ADD.0 || x == NIM_MODIFY.0 => {
                let mut pid: u32 = 0;
                if owner_hwnd != 0 {
                    unsafe {
                        GetWindowThreadProcessId(usize_to_hwnd(owner_hwnd), Some(&mut pid));
                    }
                }

                let is_new = !guard.contains_key(&key);
                let mut entry = guard.get(&key).cloned().unwrap_or(TrayIconSnapshot {
                    key: key.clone(),
                    callback_message: 0,
                    tooltip: String::new(),
                    is_hidden: false,
                    version: NotifyIconVersion::V1,
                    process_id: pid,
                    icon: None,
                });

                if pid != 0 {
                    entry.process_id = pid;
                }

                if (flags & NIF_MESSAGE.0) != 0 {
                    entry.callback_message = wire_nid.u_callback_message;
                }

                if (flags & NIF_TIP.0) != 0 {
                    entry.tooltip = from_wide_slice(&wire_nid.sz_tip);
                }

                if (flags & NIF_STATE.0) != 0 {
                    let mask = wire_nid.dw_state_mask;
                    if (mask & NIS_HIDDEN.0) != 0 {
                        entry.is_hidden = (wire_nid.dw_state & NIS_HIDDEN.0) != 0;
                    }
                }

                if (flags & NIF_ICON.0) != 0 && wire_nid.h_icon != 0 {
                    let hicon = HICON(wire_nid.h_icon as usize as *mut c_void);
                    if let Ok(rgba_icon) = rasterize_hicon_to_rgba(hicon) {
                        entry.icon = Some(rgba_icon);
                    }
                }

                // 注意：NIM_ADD 时联合体字段是 uTimeout（气泡超时），不是版本号；版本只能通过 NIM_SETVERSION 设置

                guard.insert(key.clone(), entry.clone());

                if is_new || dw_message == NIM_ADD.0 {
                    events.push(TrayEvent::IconAdded(entry));
                } else {
                    events.push(TrayEvent::IconModified(entry));
                }

                // 若携带气泡通知 (NIF_INFO) 且内容非空，额外抛出气泡通知事件
                if (flags & NIF_INFO.0) != 0 {
                    let body = from_wide_slice(&wire_nid.sz_info);
                    let title = from_wide_slice(&wire_nid.sz_info_title);
                    if !body.is_empty() || !title.is_empty() {
                        events.push(TrayEvent::BalloonNotification {
                            key,
                            title,
                            body,
                            info_flags: wire_nid.dw_info_flags,
                        });
                    }
                }
            }
            _ => return None,
        }

        Some(events)
    }

    /// 转发托盘鼠标点击/悬停事件到目标后台程序
    ///
    /// 核心兼容处理：
    /// 1. 调用 `AllowSetForegroundWindow(pid)` 把前台权限让给目标进程，由它自己在弹菜单前 `SetForegroundWindow`
    ///    （与 explorer 的做法一致）。这要求调用方此刻是前台进程——通常是用户刚点了你的 UI，满足条件。
    /// 2. 严格区分 `V1/V3` 与 `V4` (`NOTIFYICON_VERSION_4`) 的 `wParam`/`lParam` 坐标打包协议。
    ///
    /// **副作用**：除 `HoverMove` 外会把系统鼠标光标移动到 `(screen_x, screen_y)`——很多程序收到回调后
    /// 用 `GetCursorPos` 决定菜单位置。传入当前光标位置即可避免可见的跳动。
    pub fn forward_click(
        &self,
        key: &TrayItemKey,
        action: TrayClickAction,
        screen_x: i32,
        screen_y: i32,
    ) -> ShellResult<()> {
        let item = self.get_icon(key).ok_or(ShellError::InvalidHandle {
            kind: "TrayItemKey",
            raw: key.owner_hwnd,
        })?;

        let owner_hwnd = usize_to_hwnd(item.key.owner_hwnd);
        if !is_valid_window(owner_hwnd) {
            return Err(ShellError::InvalidHandle {
                kind: "Tray Owner HWND",
                raw: item.key.owner_hwnd,
            });
        }

        if item.callback_message == 0 {
            return Ok(());
        }

        // 只有较新的回调协议才有的消息：图标版本不够时明确失败，而不是假装发出去了
        let v4_only = matches!(
            action,
            TrayClickAction::PopupOpen | TrayClickAction::PopupClose
        );
        let v3_plus = matches!(action, TrayClickAction::KeySelect);
        let too_old = (v4_only && item.version != NotifyIconVersion::V4)
            || (v3_plus && matches!(item.version, NotifyIconVersion::V1));
        if too_old {
            return Err(ShellError::NotApplied(format!(
                "该图标使用 {:?} 回调协议，不支持 {action:?}",
                item.version
            )));
        }
        let is_pointer_click = matches!(
            action,
            TrayClickAction::LeftClick
                | TrayClickAction::LeftDoubleClick
                | TrayClickAction::RightClick
                | TrayClickAction::MiddleClick
        );

        unsafe {
            // 同步鼠标物理坐标，许多传统软件在收到托盘消息时会直接调用 GetCursorPos()
            if is_pointer_click {
                let _ = SetCursorPos(screen_x, screen_y);
            }

            // 把前台权限让给目标进程（它弹菜单/开窗口前会自己 SetForegroundWindow）。
            // 不替它把那个通常不可见的托盘窗口设为前台：那样会把焦点抢到看不见的窗口上。
            if is_pointer_click
                || matches!(
                    action,
                    TrayClickAction::BalloonUserClick | TrayClickAction::KeySelect
                )
            {
                let mut pid: u32 = item.process_id;
                if pid == 0 {
                    GetWindowThreadProcessId(owner_hwnd, Some(&mut pid));
                }
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
            }

            let msg_sequence: &[u32] = match action {
                TrayClickAction::LeftClick => &[WM_LBUTTONDOWN, WM_LBUTTONUP, NIN_SELECT],
                TrayClickAction::LeftDoubleClick => &[WM_LBUTTONDBLCLK, WM_LBUTTONUP],
                TrayClickAction::RightClick => &[WM_RBUTTONDOWN, WM_RBUTTONUP, WM_CONTEXTMENU],
                TrayClickAction::MiddleClick => &[WM_MBUTTONDOWN, WM_MBUTTONUP],
                TrayClickAction::HoverMove => &[WM_MOUSEMOVE],
                TrayClickAction::KeySelect => &[NIN_KEYSELECT],
                TrayClickAction::BalloonShow => &[NIN_BALLOONSHOW],
                TrayClickAction::BalloonHide => &[NIN_BALLOONHIDE],
                TrayClickAction::BalloonTimeout => &[NIN_BALLOONTIMEOUT],
                TrayClickAction::BalloonUserClick => &[NIN_BALLOONUSERCLICK],
                TrayClickAction::PopupOpen => &[NIN_POPUPOPEN],
                TrayClickAction::PopupClose => &[NIN_POPUPCLOSE],
                // 枚举是 non_exhaustive：未来新增的动作在这里显式拒绝，而不是静默什么都不做
                #[allow(unreachable_patterns)]
                _ => {
                    return Err(ShellError::NotApplied(format!(
                        "暂不支持的托盘动作 {action:?}"
                    )));
                }
            };

            for &mouse_msg in msg_sequence {
                // V1 协议不需要发送 NIN_SELECT / WM_CONTEXTMENU
                if matches!(item.version, NotifyIconVersion::V1)
                    && (mouse_msg == NIN_SELECT || mouse_msg == WM_CONTEXTMENU)
                {
                    continue;
                }

                let (wparam, lparam) = pack_notify_icon_params(
                    item.version,
                    item.key.uid,
                    mouse_msg,
                    screen_x,
                    screen_y,
                );

                // 失败常见原因：目标进程是更高完整性级别（管理员），被 UIPI 拦截（ERROR_ACCESS_DENIED）
                if let Err(e) =
                    PostMessageW(Some(owner_hwnd), item.callback_message, wparam, lparam)
                {
                    return Err(ShellError::from_win32(
                        "PostMessageW(托盘回调；目标可能是更高权限进程被 UIPI 拦截)",
                        e,
                    ));
                }
            }
        }

        Ok(())
    }
}

/// 根据 `NOTIFYICON_VERSION` 规范打包 `wParam` 与 `lParam`
#[inline]
pub fn pack_notify_icon_params(
    version: NotifyIconVersion,
    uid: u32,
    mouse_msg: u32,
    screen_x: i32,
    screen_y: i32,
) -> (WPARAM, LPARAM) {
    match version {
        NotifyIconVersion::V4 => {
            // V4: LOWORD(wParam) = x, HIWORD(wParam) = y
            //     LOWORD(lParam) = event, HIWORD(lParam) = icon_uid
            let x_u16 = (screen_x as i16) as u16 as usize;
            let y_u16 = (screen_y as i16) as u16 as usize;
            let wparam = WPARAM((x_u16 & 0xFFFF) | ((y_u16 & 0xFFFF) << 16));

            let ev_u16 = (mouse_msg & 0xFFFF) as isize;
            let id_u16 = (uid & 0xFFFF) as isize;
            let lparam = LPARAM(ev_u16 | (id_u16 << 16));
            (wparam, lparam)
        }
        _ => {
            // V1 ~ V3: wParam = uID, lParam = mouse_msg
            (WPARAM(uid as usize), LPARAM(mouse_msg as isize))
        }
    }
}
