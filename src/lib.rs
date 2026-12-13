//! # win-desk-kit (Headless Shell Core)
//!
//! **Windows 桌面重塑无头底层库** —— 纯数据驱动、无 UI 渲染耦合、兼容 Windows 10 至 Windows 11 最新版的 Rust 底层库。
//!
//! 负责屏蔽并接管 Windows 原生桌面外壳（`explorer.exe` 的视觉与交互部分），将底层的 Win32 / COM / WinRT
//! 复杂通信封装为安全的 Rust 结构体与事件流（`mpsc::Receiver<ShellEvent>`），供上层任意 UI 框架
//! （`egui`、`iced`、`GPUI`、`Tauri` 等）构建高度定制化的桌面环境。
//!
//! # 入口
//!
//! - [`host::ShellHost::start`]：用 [`config::ShellConfig`] 启动，返回宿主与 `Receiver<ShellEvent>` 事件流。
//! - [`events::ShellEvent`]：全部事件（纯数据，`Send + Sync + Clone`，启用 `serde` 可序列化）。
//! - [`guard::ShellGuard`]：崩溃/退出时恢复原生外壳（`ShellHost` 已内置，一般不必单独使用）。
//!
//! # Cargo features
//!
//! `taskbar`、`tray`、`menu`、`sys-status`、`desktop`、`apps`、`env_guard`、`serde`；
//! 默认启用 `taskbar` / `tray` / `menu` / `env_guard`，`full` 启用全部。
//!
//! # 权限
//!
//! 在已测的 Windows 11 build 28000 上，AppBar 注册、`SetParent` 到桌面窗口、隐藏桌面图标需要**管理员权限**；
//! 权限不足时宿主发出 [`events::ShellEvent::Warning`] 并继续运行。完整说明、限制与实测结论见仓库 `README.md`。

#![warn(missing_docs)]

pub mod config;
pub mod error;
pub mod events;
pub mod guard;
pub mod host;
pub mod stream;
pub mod win32_utils;

#[cfg(feature = "taskbar")]
pub(crate) mod appbar_host;

#[cfg(feature = "taskbar")]
pub mod monitor;

#[cfg(feature = "taskbar")]
pub mod taskbar;

#[cfg(feature = "tray")]
pub mod tray;

#[cfg(feature = "menu")]
pub mod menu;

#[cfg(feature = "sys-status")]
pub mod sys_status;

#[cfg(feature = "desktop")]
pub mod desktop;

#[cfg(feature = "apps")]
pub mod apps;

#[cfg(feature = "env_guard")]
pub mod env_guard;

/// 常用类型预导入模块
pub mod prelude {
    pub use crate::config::{AppBarEdge, ScreenRect, ShellConfig, ShellConfigBuilder, ShellMode};
    pub use crate::error::{ShellError, ShellResult};
    pub use crate::events::{
        DesktopEvent, EnvGuardEvent, MenuEvent, MenuItemSnapshot, MonitorInfo, NotifyIconVersion,
        PopupMenuSnapshot, RgbaIcon, SessionState, ShellEvent, SysStatusEvent, TaskbarEvent,
        TrayClickAction, TrayEvent, TrayIconSnapshot, TrayItemKey, WarningCode, WindowShowState,
        WindowSnapshot,
    };
    pub use crate::guard::ShellGuard;
    pub use crate::host::ShellHost;
    pub use crate::stream::EventStream;
}

#[cfg(test)]
mod tests {
    use super::prelude::*;

    #[test]
    fn test_elevation_probe_is_consistent_with_token() {
        // 只验证调用不崩溃且结果稳定；真实值取决于运行环境
        let a = crate::win32_utils::is_process_elevated();
        let b = crate::win32_utils::is_process_elevated();
        assert_eq!(a, b);
    }

    #[test]
    fn test_guard_install_and_emergency_restore() {
        let guard = ShellGuard::new(true);
        assert!(!ShellGuard::is_native_taskbar_hidden());
        ShellGuard::emergency_restore();
        drop(guard);
    }

    #[cfg(feature = "taskbar")]
    #[test]
    fn test_enumerate_taskbar_windows() {
        let windows =
            crate::taskbar::enumerate_taskbar_windows(false).expect("枚举桌面窗口不应失败");
        // Windows 桌面环境下均可正常执行枚举，验证每个返回的窗口句柄非零且标题非空
        for w in &windows {
            assert_ne!(w.hwnd, 0);
            assert!(!w.title.trim().is_empty());
        }
    }

    #[cfg(feature = "tray")]
    #[test]
    fn test_hicon_rasterize_to_rgba8() {
        use windows::Win32::UI::WindowsAndMessaging::{LoadIconW, IDI_APPLICATION};
        let hicon =
            unsafe { LoadIconW(None, IDI_APPLICATION).expect("加载系统默认图标失败") };
        let rgba_icon =
            crate::win32_utils::rasterize_hicon_to_rgba(hicon).expect("光栅化系统图标失败");
        assert!(rgba_icon.width > 0 && rgba_icon.height > 0);
        assert_eq!(
            rgba_icon.rgba.len(),
            (rgba_icon.width * rgba_icon.height * 4) as usize
        );
        assert!(!rgba_icon.is_empty_or_transparent());
    }

    #[cfg(feature = "tray")]
    #[test]
    fn test_tray_copydata_v1_to_v4_protocol_and_params() {
        use crate::tray::{
            pack_notify_icon_params, TrayRegistry, WireNotifyIconDataW, WireShellTrayPacket,
            SHELL_TRAY_MAGIC_SIGNATURE,
        };
        use std::mem::size_of;
        use windows::Win32::UI::Shell::{
            NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
        };
        use windows::Win32::UI::WindowsAndMessaging::WM_RBUTTONUP;

        let registry = TrayRegistry::new();

        let mut nid: WireNotifyIconDataW = unsafe { std::mem::zeroed() };
        nid.cb_size = size_of::<WireNotifyIconDataW>() as u32;
        nid.hwnd = 0x0012_3456;
        nid.u_id = 42;
        nid.u_flags = NIF_MESSAGE.0 | NIF_TIP.0 | NIF_INFO.0;
        nid.u_callback_message = 0x8001;
        for (i, ch) in "WeChat Tray".encode_utf16().enumerate() {
            nid.sz_tip[i] = ch;
        }
        for (i, ch) in "新消息通知".encode_utf16().enumerate() {
            nid.sz_info_title[i] = ch;
        }
        for (i, ch) in "收到一条测试消息".encode_utf16().enumerate() {
            nid.sz_info[i] = ch;
        }

        // 1. NIM_ADD + 气泡通知
        let packet_add = WireShellTrayPacket {
            dw_signature: SHELL_TRAY_MAGIC_SIGNATURE,
            dw_message: NIM_ADD.0,
            nid,
        };
        let bytes_add = unsafe {
            std::slice::from_raw_parts(
                &packet_add as *const _ as *const u8,
                size_of::<WireShellTrayPacket>(),
            )
        };
        let evs = registry.parse_tray_packet_bytes(bytes_add);
        assert_eq!(evs.len(), 2);
        match &evs[0] {
            TrayEvent::IconAdded(snap) => {
                assert_eq!(snap.key.owner_hwnd, 0x0012_3456);
                assert_eq!(snap.key.uid, 42);
                assert_eq!(snap.tooltip, "WeChat Tray");
                assert_eq!(snap.callback_message, 0x8001);
            }
            other => panic!("预期 IconAdded，实际得到 {:?}", other),
        }

        // 2. NIM_SETVERSION -> V4
        let mut nid_v4 = nid;
        nid_v4.u_timeout_or_version = 4;
        let packet_v4 = WireShellTrayPacket {
            dw_signature: SHELL_TRAY_MAGIC_SIGNATURE,
            dw_message: NIM_SETVERSION.0,
            nid: nid_v4,
        };
        let bytes_v4 = unsafe {
            std::slice::from_raw_parts(
                &packet_v4 as *const _ as *const u8,
                size_of::<WireShellTrayPacket>(),
            )
        };
        let evs_v4 = registry.parse_tray_packet_bytes(bytes_v4);
        assert_eq!(evs_v4.len(), 1);
        match &evs_v4[0] {
            TrayEvent::IconModified(snap) => {
                assert_eq!(snap.version, NotifyIconVersion::V4);
            }
            other => panic!("预期 IconModified(V4)，实际得到 {:?}", other),
        }

        // 3. 验证 V4 坐标与 UID 打包格式
        let (wp, lp) = pack_notify_icon_params(NotifyIconVersion::V4, 42, WM_RBUTTONUP, 300, 800);
        assert_eq!(wp.0 & 0xFFFF, 300);
        assert_eq!((wp.0 >> 16) & 0xFFFF, 800);
        assert_eq!((lp.0 as u32) & 0xFFFF, WM_RBUTTONUP);
        assert_eq!(((lp.0 as u32) >> 16) & 0xFFFF, 42);

        // 4. NIM_MODIFY 更新提示词
        let mut nid_mod = nid;
        nid_mod.u_flags = NIF_TIP.0;
        nid_mod.sz_tip = [0u16; 128];
        for (i, ch) in "Updated Tooltip".encode_utf16().enumerate() {
            nid_mod.sz_tip[i] = ch;
        }
        let packet_mod = WireShellTrayPacket {
            dw_signature: SHELL_TRAY_MAGIC_SIGNATURE,
            dw_message: NIM_MODIFY.0,
            nid: nid_mod,
        };
        let bytes_mod = unsafe {
            std::slice::from_raw_parts(
                &packet_mod as *const _ as *const u8,
                size_of::<WireShellTrayPacket>(),
            )
        };
        let evs_mod = registry.parse_tray_packet_bytes(bytes_mod);
        assert_eq!(evs_mod.len(), 1);

        // 5. NIM_DELETE 移除
        let packet_del = WireShellTrayPacket {
            dw_signature: SHELL_TRAY_MAGIC_SIGNATURE,
            dw_message: NIM_DELETE.0,
            nid,
        };
        let bytes_del = unsafe {
            std::slice::from_raw_parts(
                &packet_del as *const _ as *const u8,
                size_of::<WireShellTrayPacket>(),
            )
        };
        let evs_del = registry.parse_tray_packet_bytes(bytes_del);
        assert_eq!(evs_del.len(), 1);
        assert!(matches!(evs_del[0], TrayEvent::IconRemoved(_)));
    }

    /// 审计 #4/#5：NIM_MODIFY/DELETE/SETFOCUS/SETVERSION 对未知图标必须失败；
    /// NIM_ADD 的 uTimeout 不能被当成版本号；SETFOCUS 对已知图标成功但不产生事件。
    #[cfg(feature = "tray")]
    #[test]
    fn test_tray_message_semantics_match_explorer() {
        use crate::tray::{
            TrayRegistry, WireNotifyIconDataW, WireShellTrayPacket, SHELL_TRAY_MAGIC_SIGNATURE,
        };
        use std::mem::size_of;
        use windows::Win32::UI::Shell::{
            NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETFOCUS, NIM_SETVERSION,
        };

        let registry = TrayRegistry::new();
        let mut nid: WireNotifyIconDataW = unsafe { std::mem::zeroed() };
        nid.cb_size = size_of::<WireNotifyIconDataW>() as u32;
        nid.hwnd = 0x4242;
        nid.u_id = 3;
        nid.u_flags = NIF_MESSAGE.0 | NIF_TIP.0;
        nid.u_callback_message = 0x8123;
        let packet = |msg: u32, nid: WireNotifyIconDataW| {
            let p = WireShellTrayPacket {
                dw_signature: SHELL_TRAY_MAGIC_SIGNATURE,
                dw_message: msg,
                nid,
            };
            unsafe {
                std::slice::from_raw_parts(
                    &p as *const _ as *const u8,
                    size_of::<WireShellTrayPacket>(),
                )
            }
            .to_vec()
        };

        // 未注册时：MODIFY / DELETE / SETFOCUS / SETVERSION 全部失败，且不会凭空创建图标
        for m in [NIM_MODIFY.0, NIM_DELETE.0, NIM_SETFOCUS.0, NIM_SETVERSION.0] {
            assert!(
                registry.parse_tray_packet(&packet(m, nid)).is_none(),
                "msg {m} on unknown icon must fail"
            );
        }
        assert!(registry.list_icons_unchecked_len() == 0);

        // NIM_ADD 时 uTimeout = 4 只是超时值，版本应仍是 V1
        let mut add = nid;
        add.u_timeout_or_version = 4;
        let evs = registry
            .parse_tray_packet(&packet(NIM_ADD.0, add))
            .expect("add ok");
        match &evs[0] {
            TrayEvent::IconAdded(s) => assert_eq!(s.version, NotifyIconVersion::V1),
            other => panic!("unexpected {other:?}"),
        }
        // 已注册后：SETFOCUS 成功但无事件；MODIFY 成功
        assert_eq!(
            registry
                .parse_tray_packet(&packet(NIM_SETFOCUS.0, nid))
                .map(|v| v.len()),
            Some(0)
        );
        assert!(registry
            .parse_tray_packet(&packet(NIM_MODIFY.0, nid))
            .is_some());
        // 未知消息码失败
        assert!(registry.parse_tray_packet(&packet(0x77, nid)).is_none());
        // DELETE 成功一次，再次 DELETE 失败
        assert!(registry
            .parse_tray_packet(&packet(NIM_DELETE.0, nid))
            .is_some());
        assert!(registry
            .parse_tray_packet(&packet(NIM_DELETE.0, nid))
            .is_none());
    }

    /// 工作区改动记录写入状态文件后必须能被另一个进程（看门狗）原样读回
    #[cfg(feature = "taskbar")]
    #[test]
    fn test_work_area_record_file_roundtrip() {
        use crate::config::{AppBarEdge, ScreenRect};
        use crate::guard::{format_work_area_records, parse_work_area_records, WorkAreaRecord};
        use crate::monitor::EdgeEdit;
        let recs = vec![
            WorkAreaRecord {
                monitor: ScreenRect::new(0, 0, 3840, 2160),
                edits: vec![
                    EdgeEdit {
                        edge: AppBarEdge::Top,
                        old: 0,
                        new: 72,
                    },
                    EdgeEdit {
                        edge: AppBarEdge::Bottom,
                        old: 72,
                        new: 0,
                    },
                ],
            },
            // 负坐标的副屏
            WorkAreaRecord {
                monitor: ScreenRect::new(-2560, -200, 0, 1240),
                edits: vec![EdgeEdit {
                    edge: AppBarEdge::Right,
                    old: 0,
                    new: 40,
                }],
            },
        ];
        let text = format_work_area_records(&recs);
        assert_eq!(parse_work_area_records(&text), recs);
        // 损坏的行、没有任何改动的行、未知的边编号、残缺的三元组：都被跳过，不会 panic，也不会产生错误的记录
        let dirty = format!("garbage\n{text}1 2 3\n0 0 10 10\n0 0 10 10 9 0 5\n0 0 10 10 1 2\n");
        assert_eq!(parse_work_area_records(&dirty), recs);
        assert!(parse_work_area_records("").is_empty());
    }

    /// 审计 #6：超大图标必须被拒绝，而不是按对方声明的尺寸分配内存
    #[test]
    fn test_oversized_icon_is_rejected() {
        use windows::Win32::Graphics::Gdi::{CreateBitmap, DeleteObject, HGDIOBJ};
        use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, ICONINFO};
        unsafe {
            let color = CreateBitmap(1024, 1024, 1, 32, None);
            let mask = CreateBitmap(1024, 1024, 1, 1, None);
            let info = ICONINFO {
                fIcon: true.into(),
                hbmColor: color,
                hbmMask: mask,
                ..Default::default()
            };
            let icon = CreateIconIndirect(&info).expect("CreateIconIndirect");
            let r = crate::win32_utils::rasterize_hicon_to_rgba(icon);
            assert!(
                matches!(r, Err(ShellError::IconRasterizeError(_))),
                "got {r:?}"
            );
            let _ = DestroyIcon(icon);
            let _ = DeleteObject(HGDIOBJ(color.0));
            let _ = DeleteObject(HGDIOBJ(mask.0));
        }
    }

    /// 审计 #1/#18：进程内只能有一个宿主；shutdown(&self) 可重复调用，之后可以重新启动
    #[test]
    fn test_single_host_and_restart() {
        let cfg = || {
            ShellConfig::builder()
                .mode(ShellMode::Enhance)
                .enable_appbar(false)
                .build()
        };
        let (a, _rx) = ShellHost::start(cfg()).expect("first host");
        assert!(a.is_running());
        let second = ShellHost::start(cfg());
        assert!(
            matches!(second, Err(ShellError::InvalidConfig(_))),
            "second host must be refused"
        );
        a.shutdown();
        a.shutdown(); // 幂等
        assert!(!a.is_running());
        let (b, _rx2) = ShellHost::start(cfg()).expect("restart after shutdown");
        assert!(b.is_running());
        drop(b);
        drop(a);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn test_serde_roundtrip_of_config_and_events() {
        use crate::events::{MonitorInfo, PopupMenuSnapshot, WarningCode};

        // 配置：往返后字段一致（含 PathBuf 与枚举）
        let cfg = ShellConfig::builder()
            .mode(ShellMode::Replace)
            .appbar_edge(AppBarEdge::Right)
            .appbar_thickness(64)
            .watchdog_path("C:/tools/win-desk-watchdog.exe")
            .build();
        let json = serde_json::to_string(&cfg).unwrap();
        let back: ShellConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.mode, ShellMode::Replace);
        assert_eq!(back.appbar_edge, AppBarEdge::Right);
        assert_eq!(back.appbar_thickness_dip, 64);
        assert_eq!(
            back.watchdog_path.as_deref(),
            Some(std::path::Path::new("C:/tools/win-desk-watchdog.exe"))
        );

        // 事件：序列化后再反序列化，再序列化应当逐字节相同
        let mon = MonitorInfo {
            id: 65537,
            device_name: r"\\.\DISPLAY1".into(),
            rect: ScreenRect::new(0, 0, 3840, 2160),
            work_area: ScreenRect::new(0, 0, 3840, 2088),
            dpi: 144,
            is_primary: true,
        };
        let menu = PopupMenuSnapshot {
            menu_hwnd: 1,
            hmenu: 2,
            owner_hwnd: 3,
            screen_rect: ScreenRect::new(1, 2, 3, 4),
            items: vec![MenuItemSnapshot {
                index: 0,
                command_id: 1001,
                text: "打开(&O)".into(),
                is_separator: false,
                is_enabled: true,
                is_checked: true,
                is_default: false,
                is_owner_draw: false,
                icon: Some(RgbaIcon {
                    width: 1,
                    height: 1,
                    rgba: vec![1, 2, 3, 4],
                }),
                children: vec![],
            }],
        };
        let events = vec![
            ShellEvent::Taskbar(TaskbarEvent::MonitorsChanged(vec![mon])),
            ShellEvent::Menu(MenuEvent::PopupIntercepted(menu)),
            ShellEvent::Tray(TrayEvent::IconRemoved(TrayItemKey {
                owner_hwnd: 9,
                uid: 2,
                guid: Some([7; 16]),
            })),
            ShellEvent::EnvGuard(EnvGuardEvent::FullscreenAppChanged {
                is_fullscreen: true,
                monitor_id: 5,
            }),
            ShellEvent::Warning {
                code: WarningCode::WatchdogLost,
                message: "x".into(),
            },
            ShellEvent::SysStatus(SysStatusEvent::VolumeChanged {
                level_scalar: 0.5,
                percent: 50,
                is_muted: false,
            }),
        ];
        for ev in events {
            let a = serde_json::to_string(&ev).unwrap();
            let back: ShellEvent = serde_json::from_str(&a).unwrap();
            let b = serde_json::to_string(&back).unwrap();
            assert_eq!(a, b);
        }
    }
    #[cfg(feature = "tray")]
    #[test]
    fn test_shell_notify_icon_get_rect_protocol() {
        use crate::config::ScreenRect;
        use crate::tray::{
            TrayRegistry, WireNotifyIconDataW, WireShellTrayPacket, SHELL_TRAY_MAGIC_SIGNATURE,
        };
        use std::mem::size_of;
        use windows::Win32::System::DataExchange::COPYDATASTRUCT;
        use windows::Win32::UI::Shell::{NIF_MESSAGE, NIM_ADD};

        let registry = TrayRegistry::new();
        let mut nid: WireNotifyIconDataW = unsafe { std::mem::zeroed() };
        nid.cb_size = size_of::<WireNotifyIconDataW>() as u32;
        nid.hwnd = 0x1234;
        nid.u_id = 7;
        nid.u_flags = NIF_MESSAGE.0;
        nid.u_callback_message = 0x8001;
        let pkt = WireShellTrayPacket {
            dw_signature: SHELL_TRAY_MAGIC_SIGNATURE,
            dw_message: NIM_ADD.0,
            nid,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &pkt as *const _ as *const u8,
                size_of::<WireShellTrayPacket>(),
            )
        };
        registry.parse_tray_packet_bytes(bytes);
        let key = registry
            .icon_keys()
            .into_iter()
            .next()
            .expect("icon registered");

        // 构造 40 字节请求：签名、消息码、cbSize、保留、hwnd、uid、GUID
        let make = |code: u32, hwnd: u32, uid: u32| -> [u8; 40] {
            let mut b = [0u8; 40];
            b[0..4].copy_from_slice(&SHELL_TRAY_MAGIC_SIGNATURE.to_le_bytes());
            b[4..8].copy_from_slice(&code.to_le_bytes());
            b[8..12].copy_from_slice(&32u32.to_le_bytes());
            b[16..20].copy_from_slice(&hwnd.to_le_bytes());
            b[20..24].copy_from_slice(&uid.to_le_bytes());
            b
        };
        let ask = |mut b: [u8; 40]| -> Option<isize> {
            let cds = COPYDATASTRUCT {
                dwData: 3,
                cbData: 40,
                lpData: b.as_mut_ptr() as *mut _,
            };
            registry.handle_get_rect_request(&cds)
        };

        // UI 层上报了矩形（含负坐标）：位置 = x | y<<16，尺寸 = w | h<<16
        registry.set_icon_rect(&key, ScreenRect::new(-100, 50, -52, 122));
        let pos = ask(make(1, 0x1234, 7)).unwrap();
        assert_eq!(pos & 0xFFFF, (-100i16 as u16) as isize);
        assert_eq!((pos >> 16) & 0xFFFF, 50);
        let size = ask(make(2, 0x1234, 7)).unwrap();
        assert_eq!(size, 48 | (72 << 16));

        // 未上报矩形时有合理的默认值：尺寸为正，位置落在屏幕内
        let registry2 = TrayRegistry::new();
        registry2.parse_tray_packet_bytes(bytes);
        let ask2 = |mut b: [u8; 40]| {
            let cds = COPYDATASTRUCT {
                dwData: 3,
                cbData: 40,
                lpData: b.as_mut_ptr() as *mut _,
            };
            registry2.handle_get_rect_request(&cds)
        };
        let size = ask2(make(2, 0x1234, 7)).unwrap();
        assert!((size & 0xFFFF) > 0 && ((size >> 16) & 0xFFFF) > 0);
        let pos = ask2(make(1, 0x1234, 7)).unwrap();
        assert!((pos & 0xFFFF) > 0 && ((pos >> 16) & 0xFFFF) > 0);

        // 未注册的图标 -> None（宿主据此应答 0，API 随后失败）
        assert_eq!(ask(make(1, 0x9999, 1)), None);
        // 签名错误 -> 不是合法请求
        let mut bad = make(1, 0x1234, 7);
        bad[0] = 0;
        assert_eq!(ask(bad), None);
    }
    #[cfg(feature = "menu")]
    #[test]
    fn test_hmenu_recursive_extract_and_ownerdraw_fallback() {
        use crate::menu::extract_hmenu_items;
        use crate::win32_utils::to_wide_null;
        use windows::core::PCWSTR;
        use windows::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, DestroyMenu, MF_CHECKED, MF_GRAYED, MF_OWNERDRAW,
            MF_POPUP, MF_SEPARATOR, MF_STRING,
        };

        unsafe {
            let root_menu = CreatePopupMenu().expect("CreatePopupMenu 失败");
            let sub_menu = CreatePopupMenu().expect("CreatePopupMenu 子菜单失败");

            let item1 = to_wide_null("打开(&O)");
            let item2 = to_wide_null("已勾选(&C)");
            let item3 = to_wide_null("禁用项(&D)");
            let sub_title = to_wide_null("更多选项");
            let sub_item = to_wide_null("子菜单命令 1");

            let _ = AppendMenuW(sub_menu, MF_STRING, 2001, PCWSTR(sub_item.as_ptr()));
            let _ = AppendMenuW(root_menu, MF_STRING, 1001, PCWSTR(item1.as_ptr()));
            let _ = AppendMenuW(
                root_menu,
                MF_STRING | MF_CHECKED,
                1002,
                PCWSTR(item2.as_ptr()),
            );
            let _ = AppendMenuW(root_menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(
                root_menu,
                MF_STRING | MF_GRAYED,
                1003,
                PCWSTR(item3.as_ptr()),
            );
            let _ = AppendMenuW(
                root_menu,
                MF_POPUP,
                sub_menu.0 as usize,
                PCWSTR(sub_title.as_ptr()),
            );

            let items = extract_hmenu_items(root_menu, 0x9999, 0).expect("标准 HMENU 提取不应失败");
            assert_eq!(items.len(), 5);
            assert_eq!(items[0].text, "打开(&O)");
            assert_eq!(items[0].command_id, 1001);
            assert!(items[0].is_enabled);

            assert_eq!(items[1].text, "已勾选(&C)");
            assert!(items[1].is_checked);

            assert!(items[2].is_separator);

            assert_eq!(items[3].text, "禁用项(&D)");
            assert!(!items[3].is_enabled);

            assert_eq!(items[4].text, "更多选项");
            assert_eq!(items[4].children.len(), 1);
            assert_eq!(items[4].children[0].text, "子菜单命令 1");
            assert_eq!(items[4].children[0].command_id, 2001);

            // 追加一个无文本的 MFT_OWNERDRAW 项，验证自动触发 MenuOwnerDrawFallback
            let _ = AppendMenuW(root_menu, MF_OWNERDRAW, 3001, PCWSTR::null());
            let fallback_res = extract_hmenu_items(root_menu, 0x9999, 0);
            assert!(matches!(
                fallback_res,
                Err(ShellError::MenuOwnerDrawFallback {
                    menu_hwnd: 0x9999,
                    item_index: 5
                })
            ));

            let _ = DestroyMenu(root_menu);
        }
    }
}
