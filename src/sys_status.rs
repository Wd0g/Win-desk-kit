//! 模块 4：现代系统状态传感器 (`sys_status`)
//!
//! 核心职责：补齐隐藏原生任务栏后丢失的音量、电源/电池、网络连接与输入法（IME）状态指示器。
//! - 音量控制：CoreAudio (`IMMDeviceEnumerator` + `IAudioEndpointVolume`)
//! - 电池/电源：`GetSystemPowerStatus`
//! - 网络连接：WinRT `Windows::Networking::Connectivity::NetworkInformation`
//! - 输入法状态：`ImmGetContext` / `ImmGetOpenStatus` / `ImmGetConversionStatus`

use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::Input::Ime::{
    ImmGetContext, ImmGetConversionStatus, ImmGetOpenStatus, ImmReleaseContext,
    IME_CMODE_FULLSHAPE, IME_CMODE_NATIVE, IME_CONVERSION_MODE, IME_SENTENCE_MODE,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::error::{ShellError, ShellResult};
use crate::events::SysStatusEvent;
use crate::win32_utils::hwnd_to_usize;

/// COM 初始化的 RAII 守卫：成对 `CoInitializeEx` / `CoUninitialize`。
///
/// 之前每次调用都 `CoInitializeEx(MTA)` 且从不反初始化，会把调用线程永久置为 MTA，
/// 导致 winit/iced 随后的 `OleInitialize` 以 `RPC_E_CHANGED_MODE` panic。
/// 若线程已经以别的模式初始化过（`RPC_E_CHANGED_MODE`），则沿用现有模式且不反初始化。
struct ComScope {
    initialized: bool,
}

impl ComScope {
    fn enter() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // S_OK / S_FALSE 都需要配对一次 CoUninitialize；RPC_E_CHANGED_MODE 则不需要
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { CoUninitialize() };
        }
    }
}

/// 读取系统主音频输出设备的当前音量与静音状态
pub fn query_volume_status() -> ShellResult<SysStatusEvent> {
    unsafe {
        let _com = ComScope::enter();
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| ShellError::from_win32("CoCreateInstance(MMDeviceEnumerator)", e))?;

        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| ShellError::from_win32("GetDefaultAudioEndpoint", e))?;

        let endpoint_vol: IAudioEndpointVolume = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| ShellError::from_win32("IMMDevice::Activate(IAudioEndpointVolume)", e))?;

        let scalar = endpoint_vol
            .GetMasterVolumeLevelScalar()
            .map_err(|e| ShellError::from_win32("GetMasterVolumeLevelScalar", e))?
            .clamp(0.0, 1.0);

        let muted = endpoint_vol
            .GetMute()
            .map_err(|e| ShellError::from_win32("GetMute", e))?
            .as_bool();

        let percent = (scalar * 100.0).round() as u8;
        Ok(SysStatusEvent::VolumeChanged {
            level_scalar: scalar,
            percent,
            is_muted: muted,
        })
    }
}

/// 设置系统主音频输出音量（`0.0 ~ 1.0`）及可选静音状态
pub fn set_master_volume(level_scalar: f32, mute: Option<bool>) -> ShellResult<SysStatusEvent> {
    unsafe {
        let _com = ComScope::enter();
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| ShellError::from_win32("CoCreateInstance(MMDeviceEnumerator)", e))?;

        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| ShellError::from_win32("GetDefaultAudioEndpoint", e))?;

        let endpoint_vol: IAudioEndpointVolume = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| ShellError::from_win32("IMMDevice::Activate(IAudioEndpointVolume)", e))?;

        let clamped = level_scalar.clamp(0.0, 1.0);
        endpoint_vol
            .SetMasterVolumeLevelScalar(clamped, std::ptr::null())
            .map_err(|e| ShellError::from_win32("SetMasterVolumeLevelScalar", e))?;

        if let Some(m) = mute {
            endpoint_vol
                .SetMute(m, std::ptr::null())
                .map_err(|e| ShellError::from_win32("SetMute", e))?;
        }

        query_volume_status()
    }
}

/// 读取电池与交流电源状态 (`GetSystemPowerStatus`)
pub fn query_power_status() -> ShellResult<SysStatusEvent> {
    let mut sps = SYSTEM_POWER_STATUS::default();
    unsafe {
        GetSystemPowerStatus(&mut sps)
            .map_err(|e| ShellError::from_win32("GetSystemPowerStatus", e))?;
    }

    let ac_online = sps.ACLineStatus == 1;
    // BatteryFlag: 8 表示充电中，128 表示无电池
    let has_battery = (sps.BatteryFlag & 128) == 0 && sps.BatteryFlag != 255;
    let is_charging = has_battery && ((sps.BatteryFlag & 8) != 0);
    let battery_percent = if has_battery && sps.BatteryLifePercent <= 100 {
        Some(sps.BatteryLifePercent)
    } else {
        None
    };
    let battery_saver = sps.SystemStatusFlag == 1;

    Ok(SysStatusEvent::PowerChanged {
        ac_online,
        is_charging,
        battery_percent,
        battery_saver,
    })
}

/// 读取当前网络连接状态与信号强度（WinRT `NetworkInformation`）
pub fn query_network_status() -> ShellResult<SysStatusEvent> {
    let profile_res = NetworkInformation::GetInternetConnectionProfile();
    match profile_res {
        Ok(profile) => {
            let level = profile
                .GetNetworkConnectivityLevel()
                .unwrap_or(NetworkConnectivityLevel::None);
            let is_connected = level == NetworkConnectivityLevel::InternetAccess
                || level == NetworkConnectivityLevel::ConstrainedInternetAccess
                || level == NetworkConnectivityLevel::LocalAccess;

            let profile_name = profile.ProfileName().ok().map(|s| s.to_string());
            let signal_bars = profile
                .GetSignalBars()
                .ok()
                .and_then(|iref| iref.Value().ok());

            Ok(SysStatusEvent::NetworkChanged {
                is_connected,
                profile_name,
                signal_bars,
            })
        }
        // WinRT 在部分环境返回 E_ACCESSDENIED（实测），降级到 Win32 NetworkListManager
        Err(_) => query_network_status_nlm(),
    }
}

/// 降级路径：Win32 `INetworkListManager`（不依赖 WinRT，无信号强度信息）
fn query_network_status_nlm() -> ShellResult<SysStatusEvent> {
    use windows::Win32::Networking::NetworkListManager::{
        INetworkListManager, NetworkListManager, NLM_CONNECTIVITY_IPV4_INTERNET,
        NLM_CONNECTIVITY_IPV6_INTERNET, NLM_ENUM_NETWORK_CONNECTED,
    };
    unsafe {
        let _com = ComScope::enter();
        let mgr: INetworkListManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)
            .map_err(|e| ShellError::from_win32("CoCreateInstance(NetworkListManager)", e))?;
        let conn = mgr
            .GetConnectivity()
            .map_err(|e| ShellError::from_win32("INetworkListManager::GetConnectivity", e))?;
        let is_connected =
            (conn.0 & (NLM_CONNECTIVITY_IPV4_INTERNET.0 | NLM_CONNECTIVITY_IPV6_INTERNET.0)) != 0;

        let mut profile_name = None;
        if let Ok(enum_networks) = mgr.GetNetworks(NLM_ENUM_NETWORK_CONNECTED) {
            let mut fetched = 0u32;
            let mut slot = [None];
            if enum_networks.Next(&mut slot, Some(&mut fetched)).is_ok() && fetched > 0 {
                if let Some(net) = slot[0].take() {
                    profile_name = net.GetName().ok().map(|b| b.to_string());
                }
            }
        }

        Ok(SysStatusEvent::NetworkChanged {
            is_connected,
            profile_name,
            signal_bars: None,
        })
    }
}

/// 读取当前前台窗口的输入法（IME）开启与中英/全半角状态
pub fn query_ime_status() -> SysStatusEvent {
    let fg = unsafe { GetForegroundWindow() };
    query_ime_status_for(hwnd_to_usize(fg))
}

/// 读取指定窗口的输入法（IME）状态。
///
/// `ImmGetContext` 只能取到**本线程**窗口的输入上下文，对其他进程的窗口总是返回 NULL。
/// 这里改为向该窗口所属线程的默认 IME 窗口（`ImmGetDefaultIMEWnd`）发送 `WM_IME_CONTROL`
/// （`IMC_GETOPENSTATUS` / `IMC_GETCONVERSIONMODE`），可以跨进程查询；拿不到时再退回 `ImmGetContext`。
pub fn query_ime_status_for(hwnd_raw: usize) -> SysStatusEvent {
    use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_IME_CONTROL,
    };
    const IMC_GETCONVERSIONMODE: usize = 0x0001;
    const IMC_GETOPENSTATUS: usize = 0x0005;

    let off = SysStatusEvent::ImeStatusChanged {
        foreground_hwnd: hwnd_raw,
        is_open: false,
        is_native_mode: false,
        is_full_shape: false,
    };
    if hwnd_raw == 0 {
        return off;
    }
    let hwnd = crate::win32_utils::usize_to_hwnd(hwnd_raw);
    unsafe {
        let ime_wnd = ImmGetDefaultIMEWnd(hwnd);
        if !ime_wnd.0.is_null() {
            let ask = |cmd: usize| -> Option<usize> {
                let mut r = 0usize;
                let ok = SendMessageTimeoutW(
                    ime_wnd,
                    WM_IME_CONTROL,
                    windows::Win32::Foundation::WPARAM(cmd),
                    windows::Win32::Foundation::LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    100,
                    Some(&mut r),
                );
                (ok.0 != 0).then_some(r)
            };
            if let Some(open) = ask(IMC_GETOPENSTATUS) {
                let conv = ask(IMC_GETCONVERSIONMODE).unwrap_or(0) as u32;
                return SysStatusEvent::ImeStatusChanged {
                    foreground_hwnd: hwnd_raw,
                    is_open: open != 0,
                    is_native_mode: (conv & IME_CMODE_NATIVE.0) != 0,
                    is_full_shape: (conv & IME_CMODE_FULLSHAPE.0) != 0,
                };
            }
        }

        // 退路：仅对本线程窗口有效
        let himc = ImmGetContext(hwnd);
        if himc.0.is_null() {
            return off;
        }
        let is_open = ImmGetOpenStatus(himc).as_bool();
        let mut conv = IME_CONVERSION_MODE(0);
        let mut sent = IME_SENTENCE_MODE(0);
        let _ = ImmGetConversionStatus(himc, Some(&mut conv), Some(&mut sent));
        let _ = ImmReleaseContext(hwnd, himc);
        SysStatusEvent::ImeStatusChanged {
            foreground_hwnd: hwnd_raw,
            is_open,
            is_native_mode: (conv.0 & IME_CMODE_NATIVE.0) != 0,
            is_full_shape: (conv.0 & IME_CMODE_FULLSHAPE.0) != 0,
        }
    }
}
/// 一次性采集全部系统状态快照（音量、电池、网络、IME）
pub fn collect_all_sys_status() -> Vec<SysStatusEvent> {
    let mut list = Vec::with_capacity(4);
    if let Ok(v) = query_volume_status() {
        list.push(v);
    }
    if let Ok(p) = query_power_status() {
        list.push(p);
    }
    if let Ok(n) = query_network_status() {
        list.push(n);
    }
    list.push(query_ime_status());
    list
}

/// 判断两次采样之间是否有**值得上报**的变化（纯函数，可脱离系统做单元测试）。
///
/// 忽略不影响显示的抖动：音量只比较整数百分比与静音；输入法不比较前台窗口句柄
/// （切换前台窗口但输入法状态相同，不算变化）。`prev` 为 `None`（首次采样）一律算变化。
pub fn status_changed(prev: Option<&SysStatusEvent>, now: &SysStatusEvent) -> bool {
    use SysStatusEvent::*;
    match (prev, now) {
        (None, _) => true,
        (
            Some(VolumeChanged {
                percent: a,
                is_muted: m1,
                ..
            }),
            VolumeChanged {
                percent: b,
                is_muted: m2,
                ..
            },
        ) => a != b || m1 != m2,
        (
            Some(PowerChanged {
                ac_online: a1,
                is_charging: c1,
                battery_percent: p1,
                battery_saver: s1,
            }),
            PowerChanged {
                ac_online: a2,
                is_charging: c2,
                battery_percent: p2,
                battery_saver: s2,
            },
        ) => a1 != a2 || c1 != c2 || p1 != p2 || s1 != s2,
        (
            Some(NetworkChanged {
                is_connected: c1,
                profile_name: n1,
                signal_bars: b1,
            }),
            NetworkChanged {
                is_connected: c2,
                profile_name: n2,
                signal_bars: b2,
            },
        ) => c1 != c2 || n1 != n2 || b1 != b2,
        (
            Some(ImeStatusChanged {
                is_open: o1,
                is_native_mode: n1,
                is_full_shape: f1,
                ..
            }),
            ImeStatusChanged {
                is_open: o2,
                is_native_mode: n2,
                is_full_shape: f2,
                ..
            },
        ) => o1 != o2 || n1 != n2 || f1 != f2,
        // 变体不同（不应发生）或未来新增变体：保守地当作变化
        _ => true,
    }
}

/// 系统状态变化监视器：在独立线程里定期采样，只在**变化时**把 [`SysStatusEvent`] 发到事件通道。
///
/// 实现是"采样 + 差异检测"，不是系统回调（`IAudioEndpointVolumeCallback`、`WM_POWERBROADCAST`、
/// `NetworkStatusChanged` 各有各的线程/窗口要求，且 IME 与前台窗口绑定没有统一的回调）。
/// 代价是变化最多延迟一个采样周期；好处是四种状态走同一套路径，行为一致、容易测试。
///
/// 启动时会先各发一次当前状态；音量与输入法每个周期采样，电源与网络（较慢的系统调用）每 4 个周期一次。
/// `Drop` 时停止线程。
pub struct SysStatusWatcher {
    stop: Option<std::sync::mpsc::Sender<()>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl SysStatusWatcher {
    /// 启动监视线程。`interval` 会被限制在 100ms 以上。事件接收端关闭后线程自行退出。
    pub fn start(
        tx: std::sync::mpsc::Sender<crate::events::ShellEvent>,
        interval: std::time::Duration,
    ) -> ShellResult<Self> {
        let interval = interval.max(std::time::Duration::from_millis(100));
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let join = std::thread::Builder::new()
            .name("win-desk-kit-sysstatus".into())
            .spawn(move || {
                // 整个线程生命周期持有一次 COM 初始化（各查询函数内部的 ComScope 只是嵌套计数）
                let _com = ComScope::enter();
                let mut last: [Option<SysStatusEvent>; 4] = [None, None, None, None];
                let mut tick: u64 = 0;
                loop {
                    let mut samples: Vec<(usize, Option<SysStatusEvent>)> = vec![
                        (0, query_volume_status().ok()),
                        (3, Some(query_ime_status())),
                    ];
                    if tick % 4 == 0 {
                        samples.push((1, query_power_status().ok()));
                        samples.push((2, query_network_status().ok()));
                    }
                    for (slot, sample) in samples {
                        let Some(now) = sample else { continue };
                        if status_changed(last[slot].as_ref(), &now) {
                            last[slot] = Some(now.clone());
                            if tx.send(crate::events::ShellEvent::SysStatus(now)).is_err() {
                                return; // 接收端已关闭
                            }
                        } else {
                            // 不上报，但保留最新的前台窗口句柄等无关字段不必更新
                        }
                    }
                    tick += 1;
                    match stop_rx.recv_timeout(interval) {
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        _ => return, // 收到停止信号或发送端已丢弃
                    }
                }
            })
            .map_err(|e| ShellError::MessagePumpError(format!("启动系统状态监视线程失败: {e}")))?;
        Ok(Self {
            stop: Some(stop_tx),
            join: Some(join),
        })
    }
}

impl Drop for SysStatusWatcher {
    fn drop(&mut self) {
        drop(self.stop.take()); // 发送端丢弃 -> 线程的 recv_timeout 立刻返回
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SysStatusEvent::*;

    fn vol(p: u8, m: bool, s: f32) -> SysStatusEvent {
        VolumeChanged {
            level_scalar: s,
            percent: p,
            is_muted: m,
        }
    }

    #[test]
    fn change_detection_ignores_noise_and_catches_real_changes() {
        // 首次采样一律上报
        assert!(status_changed(None, &vol(50, false, 0.5)));
        // 同一百分比、scalar 有微小抖动：不算变化
        assert!(!status_changed(
            Some(&vol(50, false, 0.500)),
            &vol(50, false, 0.504)
        ));
        assert!(status_changed(
            Some(&vol(50, false, 0.5)),
            &vol(51, false, 0.51)
        ));
        assert!(status_changed(
            Some(&vol(50, false, 0.5)),
            &vol(50, true, 0.5)
        ));

        let ime = |hwnd, open, native| ImeStatusChanged {
            foreground_hwnd: hwnd,
            is_open: open,
            is_native_mode: native,
            is_full_shape: false,
        };
        // 切换前台窗口但输入法状态相同：不算变化
        assert!(!status_changed(
            Some(&ime(1, true, true)),
            &ime(2, true, true)
        ));
        assert!(status_changed(
            Some(&ime(1, true, true)),
            &ime(1, false, true)
        ));
        assert!(status_changed(
            Some(&ime(1, true, true)),
            &ime(1, true, false)
        ));

        let net = |c, n: Option<&str>| NetworkChanged {
            is_connected: c,
            profile_name: n.map(Into::into),
            signal_bars: None,
        };
        assert!(!status_changed(
            Some(&net(true, Some("Meta"))),
            &net(true, Some("Meta"))
        ));
        assert!(status_changed(
            Some(&net(true, Some("Meta"))),
            &net(false, None)
        ));
        assert!(status_changed(
            Some(&net(true, Some("A"))),
            &net(true, Some("B"))
        ));

        let pw = |ac, ch, p| PowerChanged {
            ac_online: ac,
            is_charging: ch,
            battery_percent: p,
            battery_saver: false,
        };
        assert!(!status_changed(
            Some(&pw(true, false, None)),
            &pw(true, false, None)
        ));
        assert!(status_changed(
            Some(&pw(true, false, Some(80))),
            &pw(true, false, Some(79))
        ));
        assert!(status_changed(
            Some(&pw(true, false, Some(80))),
            &pw(false, false, Some(80))
        ));

        // 变体不同：保守地当作变化
        assert!(status_changed(Some(&vol(1, false, 0.01)), &net(true, None)));
    }

    #[test]
    fn watcher_emits_initial_snapshot_then_stops_on_drop() {
        let (tx, rx) = std::sync::mpsc::channel();
        let w = SysStatusWatcher::start(tx, std::time::Duration::from_millis(100)).unwrap();
        let first = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("初始状态应当立即上报");
        assert!(matches!(first, crate::events::ShellEvent::SysStatus(_)));
        // 稍等一轮，收集所有初始事件：四种状态各至多一条（可能因机器无音频设备等少于 4 条）
        std::thread::sleep(std::time::Duration::from_millis(600));
        let mut kinds = std::collections::HashSet::new();
        kinds.insert(std::mem::discriminant(match &first {
            crate::events::ShellEvent::SysStatus(s) => s,
            _ => unreachable!(),
        }));
        while let Ok(crate::events::ShellEvent::SysStatus(s)) = rx.try_recv() {
            kinds.insert(std::mem::discriminant(&s));
        }
        assert!(
            kinds.len() >= 2,
            "至少应收到 2 种状态的初始快照，实际 {}",
            kinds.len()
        );
        let t0 = std::time::Instant::now();
        drop(w);
        assert!(
            t0.elapsed() < std::time::Duration::from_secs(2),
            "Drop 应当立刻停止线程"
        );
    }
}
