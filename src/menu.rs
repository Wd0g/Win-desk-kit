//! 模块 3：原生菜单数据化 (`menu`)
//!
//! 核心职责：
//! 1. 配合 `SetWinEventHook(EVENT_SYSTEM_MENUPOPUPSTART)` 捕获类名为 `#32768` 的系统经典右键菜单窗口。
//! 2. 发送 `MN_GETHMENU` (`0x01E1`) 获取 `HMENU`，通过 `GetMenuItemInfoW` 只读递归解析菜单树
//!    （文本、命令 ID、禁用/勾选/默认状态、分隔线、位图图标、多级子菜单）；解析成功后才隐藏并取消原生菜单。
//! 3. **智能降级机制**：一旦检测到无法提取文本的 `MFT_OWNERDRAW` 自绘菜单项，不做任何改动，
//!    原生菜单照常显示，并抛出 `MenuEvent::PopupFallbackNative`。
//! 4. 提供 `execute_menu_command` 供上层 UI 触发菜单项命令（自动识别普通 `WM_COMMAND` 与 `0xF000+` 系统菜单 `WM_SYSCOMMAND`）。

use std::ffi::c_void;
use std::mem::size_of;

use windows::core::PWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetMenuItemCount, GetMenuItemInfoW, GetWindow,
    GetWindowThreadProcessId, PostMessageW, SendMessageTimeoutW, ShowWindow, GUITHREADINFO,
    GW_OWNER, HMENU, MENUITEMINFOW, MFS_CHECKED, MFS_DEFAULT, MFS_DISABLED, MFS_GRAYED,
    MFT_OWNERDRAW, MFT_SEPARATOR, MIIM_BITMAP, MIIM_CHECKMARKS, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
    MIIM_STRING, MIIM_SUBMENU, MN_GETHMENU, SMTO_ABORTIFHUNG, SW_HIDE, WM_CANCELMODE, WM_COMMAND,
    WM_SYSCOMMAND,
};

use crate::error::{ShellError, ShellResult};
use crate::events::{MenuEvent, MenuItemSnapshot, PopupMenuSnapshot};
use crate::win32_utils::{
    get_window_class, get_window_rect, hwnd_to_usize, is_valid_window, rasterize_hbitmap_to_rgba,
    usize_to_hwnd,
};

/// 最大递归子菜单深度保护（防止恶意循环句柄导致栈溢出）
const MAX_MENU_RECURSION_DEPTH: usize = 8;

/// 调试输出开关：设置环境变量 `WDK_DEBUG_HOOK` 后向 stderr 打印拦截各阶段结果
fn dbg_enabled() -> bool {
    std::env::var_os("WDK_DEBUG_HOOK").is_some()
}

/// 取消另一进程中正处于模态菜单循环的菜单。
///
/// `EndMenu()` 只对**调用线程自己**的菜单循环有效，跨进程无用。这里改为向菜单所属线程的
/// 菜单所有者窗口发送 `WM_CANCELMODE`（`DefWindowProc` 会据此结束菜单模式）。
fn cancel_foreign_menu(menu_hwnd: HWND, owner: HWND) {
    unsafe {
        let mut _r: usize = 0;
        for target in [owner, menu_hwnd] {
            if !target.0.is_null() {
                let _ = SendMessageTimeoutW(
                    target,
                    WM_CANCELMODE,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    100,
                    Some(&mut _r),
                );
            }
        }
    }
}

/// `GUITHREADINFO.flags`：线程处于菜单模式
const GUI_INMENUMODE: u32 = 0x0000_0004;
/// `GUITHREADINFO.flags`：线程有活动的弹出式菜单（`TrackPopupMenu`，包括系统菜单）
const GUI_POPUPMENUMODE: u32 = 0x0000_0010;

/// 菜单是否来自程序**菜单栏**的下拉（Alt、点击"文件"等），而不是右键/托盘这类弹出式菜单。
///
/// 两者窗口类都是 `#32768`。菜单栏下拉时线程处于菜单模式但没有 `GUI_POPUPMENUMODE`。
/// 拦截并取消菜单栏下拉会让所有经典程序的菜单栏无法使用，所以必须跳过。
fn is_menu_bar_dropdown(menu_hwnd: HWND) -> bool {
    unsafe {
        let tid = GetWindowThreadProcessId(menu_hwnd, None);
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if tid == 0 || GetGUIThreadInfo(tid, &mut info).is_err() {
            return false;
        }
        let flags = info.flags.0;
        if dbg_enabled() {
            eprintln!("[menu] GUITHREADINFO.flags={flags:#x}");
        }
        (flags & GUI_INMENUMODE) != 0 && (flags & GUI_POPUPMENUMODE) == 0
    }
}

/// 找出菜单所属线程当前的“菜单所有者窗口”（即传给 `TrackPopupMenu` 的 `hWnd`）
fn menu_owner_window(menu_hwnd: HWND) -> HWND {
    unsafe {
        let tid = GetWindowThreadProcessId(menu_hwnd, None);
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if tid != 0 && GetGUIThreadInfo(tid, &mut info).is_ok() {
            if !info.hwndMenuOwner.0.is_null() {
                return info.hwndMenuOwner;
            }
            if !info.hwndActive.0.is_null() {
                return info.hwndActive;
            }
        }
        let owner = GetWindow(menu_hwnd, GW_OWNER).unwrap_or_default();
        if !owner.0.is_null() {
            owner
        } else {
            GetForegroundWindow()
        }
    }
}

/// 拦截并解析刚弹出的 `#32768` 原生系统菜单窗口
///
/// 只处理**弹出式**菜单（右键菜单、托盘菜单、系统菜单）；程序菜单栏的下拉菜单直接返回 `None`、不做任何改动。
///
/// 流程（**先读后动**：读取阶段不改变菜单任何状态，因此失败时对用户完全透明）：
/// 1. 校验窗口类名为 `#32768`，发送 `MN_GETHMENU` 获取 `HMENU`。
/// 2. 只读递归提取菜单树。
/// 3. 若遇到无法读取文本的 `MFT_OWNERDRAW` 项：什么都不做，原生菜单照常显示，返回 `PopupFallbackNative`。
/// 4. 若全部解析成功：隐藏原生菜单窗口，并向菜单所有者发送 `WM_CANCELMODE` 结束菜单循环，
///    返回结构化 `PopupIntercepted(PopupMenuSnapshot)`。
pub fn intercept_popup_menu_window(menu_hwnd: HWND) -> Option<MenuEvent> {
    if !is_valid_window(menu_hwnd) {
        return None;
    }
    if get_window_class(menu_hwnd) != "#32768" {
        return None;
    }
    if is_menu_bar_dropdown(menu_hwnd) {
        return None;
    }

    let screen_rect = get_window_rect(menu_hwnd);

    // 菜单刚弹出时，菜单所属线程可能还没进入消息循环，所以最多尝试 3 次（每次最长 250ms）。
    let mut raw_hmenu: usize = 0;
    let mut ok = LRESULT(0);
    let mut last_error = windows::Win32::Foundation::WIN32_ERROR(0);
    for _ in 0..3 {
        raw_hmenu = 0;
        ok = unsafe {
            SendMessageTimeoutW(
                menu_hwnd,
                MN_GETHMENU,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                250,
                Some(&mut raw_hmenu),
            )
        };
        last_error = unsafe { windows::Win32::Foundation::GetLastError() };
        if ok != LRESULT(0) && raw_hmenu != 0 {
            break;
        }
        if !is_valid_window(menu_hwnd) {
            return None;
        }
    }
    if ok == LRESULT(0) || raw_hmenu == 0 {
        // 实测：Clash Verge 的托盘菜单在非管理员运行时 MN_GETHMENU 立即失败（原因未查明，管理员运行则成功）。
        // 菜单保持原生显示，并明确告知 UI 层，而不是静默吞掉。
        if dbg_enabled() {
            eprintln!(
                "[menu] MN_GETHMENU 失败 ok={ok:?} hmenu={raw_hmenu:#x} lasterr={last_error:?}"
            );
        }
        return Some(MenuEvent::PopupNotIntercepted {
            menu_hwnd: hwnd_to_usize(menu_hwnd),
            reason: format!(
                "MN_GETHMENU 失败（lasterr={}）：无法跨进程读取该菜单",
                last_error.0
            ),
        });
    }
    let hmenu = HMENU(raw_hmenu as *mut c_void);
    let owner_hwnd = menu_owner_window(menu_hwnd);

    match extract_hmenu_items(hmenu, hwnd_to_usize(menu_hwnd), 0) {
        Ok(items) => {
            if dbg_enabled() {
                eprintln!(
                    "[menu] 提取成功 items={} owner={:#x}，开始隐藏并取消原生菜单",
                    items.len(),
                    hwnd_to_usize(owner_hwnd)
                );
            }
            unsafe {
                let _ = ShowWindow(menu_hwnd, SW_HIDE);
            }
            cancel_foreign_menu(menu_hwnd, owner_hwnd);
            Some(MenuEvent::PopupIntercepted(PopupMenuSnapshot {
                menu_hwnd: hwnd_to_usize(menu_hwnd),
                hmenu: raw_hmenu,
                owner_hwnd: hwnd_to_usize(owner_hwnd),
                screen_rect,
                items,
            }))
        }
        Err(ShellError::MenuOwnerDrawFallback {
            menu_hwnd: raw_hwnd,
            item_index,
        }) => Some(MenuEvent::PopupFallbackNative {
            menu_hwnd: raw_hwnd,
            owner_draw_index: item_index,
        }),
        Err(e) => {
            if dbg_enabled() {
                eprintln!("[menu] 提取失败: {e}");
            }
            Some(MenuEvent::PopupNotIntercepted {
                menu_hwnd: hwnd_to_usize(menu_hwnd),
                reason: format!("读取菜单项失败：{e}"),
            })
        }
    }
}

/// 递归读取 `HMENU` 菜单树，转换为纯数据 `Vec<MenuItemSnapshot>`
///
/// 若遇到 `MFT_OWNERDRAW` 且无文本的菜单项，返回 ` Err(ShellError::MenuOwnerDrawFallback)` 触发自动降级。
pub fn extract_hmenu_items(
    hmenu: HMENU,
    menu_hwnd_raw: usize,
    depth: usize,
) -> ShellResult<Vec<MenuItemSnapshot>> {
    if hmenu.0.is_null() || depth > MAX_MENU_RECURSION_DEPTH {
        return Ok(Vec::new());
    }

    let count = unsafe { GetMenuItemCount(Some(hmenu)) };
    if count < 0 {
        return Err(ShellError::last_os_error("GetMenuItemCount 失败"));
    }

    let mut items = Vec::with_capacity(count as usize);

    for idx in 0..(count as u32) {
        let mut mii = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_FTYPE
                | MIIM_ID
                | MIIM_STATE
                | MIIM_STRING
                | MIIM_SUBMENU
                | MIIM_BITMAP
                | MIIM_CHECKMARKS,
            dwTypeData: PWSTR::null(),
            cch: 0,
            ..Default::default()
        };

        // 第一次调用：获取状态标志与文本字符长度 cch
        let first_ok = unsafe { GetMenuItemInfoW(hmenu, idx, true, &mut mii).is_ok() };
        if !first_ok {
            continue;
        }

        let is_separator = (mii.fType.0 & MFT_SEPARATOR.0) != 0;
        let is_owner_draw = (mii.fType.0 & MFT_OWNERDRAW.0) != 0;

        let mut text = String::new();
        if !is_separator && mii.cch > 0 {
            let mut text_buf = vec![0u16; (mii.cch as usize) + 2];
            mii.cch = text_buf.len() as u32;
            mii.dwTypeData = PWSTR(text_buf.as_mut_ptr());
            if unsafe { GetMenuItemInfoW(hmenu, idx, true, &mut mii).is_ok() } {
                let len = (mii.cch as usize).min(text_buf.len());
                text = String::from_utf16_lossy(&text_buf[..len]);
            }
        }

        // 关键降级判断：若菜单项标记为 MFT_OWNERDRAW 且无法解析出任何文本（非分隔线），触发降级放行原生菜单
        if is_owner_draw && !is_separator && text.trim().is_empty() {
            return Err(ShellError::MenuOwnerDrawFallback {
                menu_hwnd: menu_hwnd_raw,
                item_index: idx,
            });
        }

        let is_disabled = (mii.fState.0 & (MFS_DISABLED.0 | MFS_GRAYED.0)) != 0;
        let is_checked = (mii.fState.0 & MFS_CHECKED.0) != 0;
        let is_default = (mii.fState.0 & MFS_DEFAULT.0) != 0;

        // 提取菜单项关联位图图标（优先 hbmpItem，其次勾选位图）。
        // 这些是菜单所属进程的 GDI 句柄：对其他进程的菜单读不到（返回 None），只对本进程菜单有效。
        let bmp_candidate = if !mii.hbmpItem.0.is_null() && (mii.hbmpItem.0 as isize) > 11 {
            Some(mii.hbmpItem)
        } else if is_checked && !mii.hbmpChecked.0.is_null() {
            Some(mii.hbmpChecked)
        } else if !is_checked && !mii.hbmpUnchecked.0.is_null() {
            Some(mii.hbmpUnchecked)
        } else {
            None
        };
        let icon = bmp_candidate.and_then(rasterize_hbitmap_to_rgba);

        // 递归提取子菜单
        let children = if !mii.hSubMenu.0.is_null() {
            extract_hmenu_items(mii.hSubMenu, menu_hwnd_raw, depth + 1)?
        } else {
            Vec::new()
        };

        items.push(MenuItemSnapshot {
            index: idx,
            // 分隔线与子菜单项的 wID 无意义（子菜单项里 wID 实为 HMENU），统一置 0
            command_id: if is_separator || !mii.hSubMenu.0.is_null() {
                0
            } else {
                mii.wID
            },
            text,
            is_separator,
            is_enabled: !is_disabled,
            is_checked,
            is_default,
            is_owner_draw,
            icon,
            children,
        });
    }

    Ok(items)
}

/// 触发目标窗口执行自绘菜单选中的 `command_id`
///
/// - 若 `command_id >= 0xF000`（如窗口标题栏系统菜单的移动/最小化/最大化/关闭 `SC_*`），发送 `WM_SYSCOMMAND`。
///   这是启发式：极少数程序自己的命令 ID 也落在这个区间，会被误发为 `WM_SYSCOMMAND`。
/// - 否则发送标准 `WM_COMMAND`。
///
/// 只对按 `WM_COMMAND` 分发命令的程序有效；用 `TPM_RETURNCMD` 自己接收返回值的程序（包括资源管理器的
/// `IContextMenu` 菜单）在菜单被取消后不会执行任何命令。
pub fn execute_menu_command(owner_hwnd_raw: usize, command_id: u32) -> ShellResult<()> {
    if command_id == 0 {
        return Ok(());
    }
    let owner_hwnd = usize_to_hwnd(owner_hwnd_raw);
    if !is_valid_window(owner_hwnd) {
        return Err(ShellError::InvalidHandle {
            kind: "Menu Owner HWND",
            raw: owner_hwnd_raw,
        });
    }

    let msg = if command_id >= 0xF000 {
        WM_SYSCOMMAND
    } else {
        WM_COMMAND
    };

    unsafe {
        PostMessageW(
            Some(owner_hwnd),
            msg,
            WPARAM(command_id as usize),
            LPARAM(0),
        )
        .map_err(|e| ShellError::from_win32("PostMessageW(WM_COMMAND/WM_SYSCOMMAND)", e))?;
    }

    Ok(())
}
