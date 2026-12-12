//! 模块 4：现代系统状态传感器 (`sys_status`)
//!
//! 核心职责：补齐隐藏原生任务栏后丢失的音量、电源/电池、网络连接与输入法（IME）状态指示器。
//! - 音量控制：CoreAudio (`IMMDeviceEnumerator` + `IAudioEndpointVolume`)
//! - 电池/电源：`GetSystemPowerStatus`
//! - 网络连接：WinRT `Windows::Networking::Connectivity::NetworkInformation`
//! - 输入法状态：`ImmGetContext` / `ImmGetOpenStatus` / `ImmGetConversionStatus`

use windows::Networking::Connectivity::{NetworkConnectivityLevel, NetworkInformation};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::Input::Ime::{
    ImmGetContext, ImmGetConversionStatus, ImmGetOpenStatus, ImmReleaseContext, IME_CMODE_FULLSHAPE,
    IME_CMODE_NATIVE, IME_CONVERSION_MODE, IME_SENTENCE_MODE,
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
        Self { initialized: hr.is_ok() }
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
        let is_connected = (conn.0
            & (NLM_CONNECTIVITY_IPV4_INTERNET.0 | NLM_CONNECTIVITY_IPV6_INTERNET.0))
            != 0;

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
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_IME_CONTROL};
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

