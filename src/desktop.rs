//! 模块 5：桌面层改造 (`desktop`)
//!
//! 核心职责：
//! 1. 向 `Progman` 发送未公开消息 `0x052C` 分离出位于桌面图标层（`SHELLDLL_DefView`）之下、原生壁纸之上的 `WorkerW` 容器句柄，
//!    供外部 UI 框架挂载动态壁纸、WebView 或桌面小组件（Widgets）。
//! 2. 定位并控制原生桌面图标视图（`SHELLDLL_DefView` / `SysListView32`）的显隐状态，并在退出时由 `ShellGuard` 自动恢复。

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetParent, GetWindowLongW, IsWindowVisible, SendMessageTimeoutW,
    SetLayeredWindowAttributes, SetParent, SetWindowLongW, SetWindowPos, GWL_EXSTYLE, GWL_STYLE,
    HWND_BOTTOM, LWA_ALPHA, SMTO_NORMAL, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, WS_CHILD, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_POPUP,
};

use crate::error::{ShellError, ShellResult};
use crate::events::DesktopEvent;
use crate::guard::record_hidden_desktop_icons;
use crate::win32_utils::{
    find_top_window, hwnd_to_usize, is_valid_window, to_wide_null, usize_to_hwnd,
};

/// 触发 `Progman` 分离 `WorkerW` 层的专用消息号 (`0x052C`)
pub const WM_SPAWN_WORKERW: u32 = 0x052C;

/// 桌面层句柄拓扑快照
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopLayerHandles {
    /// `Progman` 顶层窗口句柄
    pub progman_hwnd: usize,
    /// `SHELLDLL_DefView` 桌面图标宿主句柄
    pub def_view_hwnd: usize,
    /// 可用于挂载动态壁纸/桌面小组件的底层 `WorkerW` 句柄
    pub worker_w_hwnd: usize,
}

/// 向 `Progman` 发送 `0x052C` 消息并解析出可用于挂载动态壁纸的 `WorkerW` 句柄
pub fn ensure_worker_w_canvas() -> ShellResult<DesktopLayerHandles> {
    let progman = find_top_window("Progman", None).ok_or(ShellError::InvalidHandle {
        kind: "Progman",
        raw: 0,
    })?;

    unsafe {
        let mut result: usize = 0;
        let _ = SendMessageTimeoutW(
            progman,
            WM_SPAWN_WORKERW,
            WPARAM(0x0D),
            LPARAM(0x01),
            SMTO_NORMAL,
            1000,
            Some(&mut result),
        );
    }

    let handles = locate_desktop_layers(progman)?;
    Ok(handles)
}

/// 扫描桌面窗口树，定位 `Progman`、`SHELLDLL_DefView` 与背景 `WorkerW`
pub fn locate_desktop_layers(progman: HWND) -> ShellResult<DesktopLayerHandles> {
    struct ScanState {
        def_view: HWND,
        worker_w: HWND,
    }

    unsafe extern "system" fn enum_proc(top_hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = unsafe { &mut *(lparam.0 as *mut ScanState) };
        let def_view_class = to_wide_null("SHELLDLL_DefView");
        let worker_w_class = to_wide_null("WorkerW");

        let def_view = unsafe {
            FindWindowExW(
                Some(top_hwnd),
                None,
                PCWSTR(def_view_class.as_ptr()),
                PCWSTR::null(),
            )
            .unwrap_or_default()
        };

        if !def_view.0.is_null() {
            state.def_view = def_view;
            // 找到包含 SHELLDLL_DefView 的父窗口后，其下一个兄弟 WorkerW 即为壁纸绘制层
            if let Ok(next_worker) = unsafe {
                FindWindowExW(
                    None,
                    Some(top_hwnd),
                    PCWSTR(worker_w_class.as_ptr()),
                    PCWSTR::null(),
                )
            } {
                if !next_worker.0.is_null() {
                    state.worker_w = next_worker;
                }
            }
        }
        BOOL(1)
    }

    let mut state = ScanState {
        def_view: HWND::default(),
        worker_w: HWND::default(),
    };

    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut state as *mut _ as isize));

        // Win11 24H2 兼容：有时 SHELLDLL_DefView 直接位于 Progman 下，WorkerW 也作为 Progman 子窗口或同级窗口存在
        if state.def_view.0.is_null() {
            let def_view_class = to_wide_null("SHELLDLL_DefView");
            state.def_view = FindWindowExW(
                Some(progman),
                None,
                PCWSTR(def_view_class.as_ptr()),
                PCWSTR::null(),
            )
            .unwrap_or_default();
        }

        if state.worker_w.0.is_null() {
            let worker_w_class = to_wide_null("WorkerW");
            state.worker_w = FindWindowExW(
                Some(progman),
                None,
                PCWSTR(worker_w_class.as_ptr()),
                PCWSTR::null(),
            )
            .unwrap_or_default();
        }
    }

    let worker_raw = if !state.worker_w.0.is_null() {
        hwnd_to_usize(state.worker_w)
    } else {
        hwnd_to_usize(progman)
    };

    Ok(DesktopLayerHandles {
        progman_hwnd: hwnd_to_usize(progman),
        def_view_hwnd: hwnd_to_usize(state.def_view),
        worker_w_hwnd: worker_raw,
    })
}

/// 将外部自绘窗口（如动态壁纸或桌面组件窗口）挂载到 `WorkerW` 层之下（经典做法）。
///
/// 不处理 Windows 11 24H2 起的新桌面层级，也没有失败降级，请改用 [`attach_to_desktop_layer`]。
#[deprecated(note = "不处理 Win11 24H2 新桌面层级；请使用 attach_to_desktop_layer")]
pub fn attach_window_to_worker_w(child_hwnd_raw: usize) -> ShellResult<DesktopEvent> {
    let child_hwnd = usize_to_hwnd(child_hwnd_raw);
    if !is_valid_window(child_hwnd) {
        return Err(ShellError::InvalidHandle {
            kind: "Wallpaper Child HWND",
            raw: child_hwnd_raw,
        });
    }

    let layers = ensure_worker_w_canvas()?;
    let worker_hwnd = usize_to_hwnd(layers.worker_w_hwnd);

    unsafe {
        let _ = SetParent(child_hwnd, Some(worker_hwnd))
            .map_err(|e| ShellError::from_win32("SetParent(child, WorkerW)", e))?;
    }

    Ok(DesktopEvent::WorkerWReady {
        progman_hwnd: layers.progman_hwnd,
        def_view_hwnd: layers.def_view_hwnd,
        worker_w_hwnd: layers.worker_w_hwnd,
    })
}

/// 窗口挂接到桌面层的实际方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopAttachMode {
    /// 成功 `SetParent` 进桌面窗口树（位于桌面图标之下）
    Reparented,
    /// 系统拒绝重新设置父窗口，已降级为“置底的普通顶层窗口”（Rainmeter 式）。
    /// 该模式下窗口会被其他窗口遮挡，且在“显示桌面”(Win+D) 后可能需要重新置底。
    BottomMost,
}

/// 把外部窗口挂到桌面图标层之下；`SetParent` 被系统拒绝时自动降级为置底顶层窗口。
///
/// Win11 24H2 起桌面层级改变：`DefView` 与背景 `WorkerW` 都成了 `Progman` 的子窗口，
/// 此时父窗口应取 `Progman` 并把子窗口 Z 序放在 `DefView` 之下、`WorkerW` 之上。
/// 在 Windows 11 build 28000 (26H1) 上实测：**非管理员**进程的 `SetParent` 返回 `ERROR_ACCESS_DENIED`
/// （此时走 [`DesktopAttachMode::BottomMost`]）；以管理员运行则成功（`Reparented`）。
///
/// 注意：两种结果都会**修改传入窗口的样式**——`Reparented` 改为 `WS_CHILD` + `WS_EX_LAYERED`，
/// `BottomMost` 加上 `WS_EX_TOOLWINDOW` + `WS_EX_NOACTIVATE`（不出现在任务栏、不抢焦点）。
pub fn attach_to_desktop_layer(child_hwnd_raw: usize) -> ShellResult<DesktopAttachMode> {
    let child = usize_to_hwnd(child_hwnd_raw);
    if !is_valid_window(child) {
        return Err(ShellError::InvalidHandle {
            kind: "Desktop Child HWND",
            raw: child_hwnd_raw,
        });
    }
    let layers = ensure_worker_w_canvas()?;
    let progman = usize_to_hwnd(layers.progman_hwnd);
    let worker = usize_to_hwnd(layers.worker_w_hwnd);

    // 24H2+ 布局：WorkerW 是 Progman 的子窗口
    let new_layout = unsafe { GetParent(worker).map(|p| p.0 == progman.0).unwrap_or(false) };
    let parent = if new_layout { progman } else { worker };

    unsafe {
        if SetParent(child, Some(parent)).is_ok() {
            if new_layout {
                let st = GetWindowLongW(child, GWL_STYLE) as u32;
                SetWindowLongW(child, GWL_STYLE, ((st & !WS_POPUP.0) | WS_CHILD.0) as i32);
                let ex = GetWindowLongW(child, GWL_EXSTYLE) as u32;
                SetWindowLongW(child, GWL_EXSTYLE, (ex | WS_EX_LAYERED.0) as i32);
                let _ = SetLayeredWindowAttributes(child, COLORREF(0), 0xFF, LWA_ALPHA);
                // 插在 DefView 之后（之下），仍高于 WorkerW
                let _ = SetWindowPos(
                    child,
                    Some(usize_to_hwnd(layers.def_view_hwnd)),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            return Ok(DesktopAttachMode::Reparented);
        }

        // 降级：普通顶层窗口 + 工具窗口样式（不进任务栏/不抢焦点）+ 置底
        let ex = GetWindowLongW(child, GWL_EXSTYLE) as u32;
        SetWindowLongW(
            child,
            GWL_EXSTYLE,
            (ex | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as i32,
        );
        SetWindowPos(
            child,
            Some(HWND_BOTTOM),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
        .map_err(|e| ShellError::from_win32("SetWindowPos(HWND_BOTTOM)", e))?;
    }
    Ok(DesktopAttachMode::BottomMost)
}

/// 重新把已降级的窗口压到最底层（在 Win+D / 其他窗口激活后调用）
pub fn resend_to_bottom(child_hwnd_raw: usize) {
    unsafe {
        let _ = SetWindowPos(
            usize_to_hwnd(child_hwnd_raw),
            Some(HWND_BOTTOM),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// 隐藏或显示 Windows 原生桌面图标（`SHELLDLL_DefView`），同时联动 `ShellGuard` 异常恢复。
///
/// 调用后会回读 `IsWindowVisible` 核验结果；若系统没有真正改变状态则返回错误，**不会谎报成功**。
/// 在 Windows 11 build 28000 (26H1) 上实测：非管理员进程修改 `DefView` 返回 `ERROR_ACCESS_DENIED`
/// （该函数返回 `Err`）；以管理员运行则成功。
pub fn set_native_desktop_icons_visible(visible: bool) -> ShellResult<DesktopEvent> {
    let progman = find_top_window("Progman", None).ok_or(ShellError::InvalidHandle {
        kind: "Progman",
        raw: 0,
    })?;
    let layers = locate_desktop_layers(progman)?;
    if layers.def_view_hwnd == 0 {
        return Err(ShellError::InvalidHandle {
            kind: "SHELLDLL_DefView",
            raw: 0,
        });
    }

    let def_view = usize_to_hwnd(layers.def_view_hwnd);
    let flag = if visible {
        SWP_SHOWWINDOW
    } else {
        SWP_HIDEWINDOW
    };
    unsafe {
        // 先登记再动手，保证中途崩溃时看门狗/Guard 知道要恢复
        if !visible {
            record_hidden_desktop_icons(layers.def_view_hwnd);
        }
        let res = SetWindowPos(
            def_view,
            None,
            0,
            0,
            0,
            0,
            flag | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        let now_visible = IsWindowVisible(def_view).as_bool();
        if let Err(e) = res {
            if !visible {
                record_hidden_desktop_icons(0);
            }
            return Err(ShellError::from_win32(
                "SetWindowPos(SHELLDLL_DefView)；该系统版本可能禁止跨进程修改桌面窗口",
                e,
            ));
        }
        if now_visible != visible {
            if !visible {
                record_hidden_desktop_icons(0);
            }
            return Err(ShellError::NotApplied(
                "DefView 可见性未按预期改变（被系统或资源管理器还原）".into(),
            ));
        }
        if visible {
            record_hidden_desktop_icons(0);
        }
    }

    Ok(DesktopEvent::DesktopIconsVisibilityChanged { visible })
}

// ───────────────────────── 桌面图标的读取与定位（IFolderView2） ─────────────────────────

/// 桌面上的一个图标
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DesktopIcon {
    /// 显示名称（含扩展名与否取决于用户的资源管理器设置，例如"回收站"、"报告.docx"）
    pub name: String,
    /// 图标在桌面列表视图里的横坐标（桌面视图的客户区像素）
    pub x: i32,
    /// 纵坐标
    pub y: i32,
}

/// 桌面图标的整体布局
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DesktopIconLayout {
    /// 桌面是否开启了"自动排列图标"。开启时系统自己决定位置，[`move_desktop_icon`] 会失败
    pub auto_arrange: bool,
    /// 桌面是否开启了"将图标与网格对齐"。开启时设置的位置会被吸附到网格
    pub snap_to_grid: bool,
    /// 全部图标
    pub icons: Vec<DesktopIcon>,
}

/// COM 单线程套间（STA）的 RAII 守卫。Shell 视图接口对线程模型敏感，优先用 STA；
/// 线程已被初始化为别的模式（`RPC_E_CHANGED_MODE`）时沿用现有模式，且不反初始化。
struct StaScope {
    initialized: bool,
}

impl StaScope {
    fn enter() -> Self {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            initialized: hr.is_ok(),
        }
    }
}

impl Drop for StaScope {
    fn drop(&mut self) {
        if self.initialized {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// 一个已取得的桌面视图，以及它枚举出的条目（子 PIDL）。`Drop` 时释放全部 PIDL。
struct DesktopView {
    view: windows::Win32::UI::Shell::IFolderView2,
    folder: windows::Win32::UI::Shell::IShellFolder,
    pidls: Vec<*mut windows::Win32::UI::Shell::Common::ITEMIDLIST>,
    _com: StaScope,
}

impl Drop for DesktopView {
    fn drop(&mut self) {
        for p in self.pidls.drain(..) {
            unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(p as *const _)) };
        }
    }
}

impl DesktopView {
    /// 通过 `IShellWindows` 找到桌面的 `IShellBrowser`，取其活动视图的 `IFolderView2`，并枚举全部条目。
    fn open() -> ShellResult<Self> {
        use windows::core::Interface;
        use windows::Win32::System::Com::{CoCreateInstance, IServiceProvider, CLSCTX_ALL};
        use windows::Win32::System::Variant::VARIANT;
        use windows::Win32::UI::Shell::{
            IFolderView2, IShellBrowser, IShellFolder, IShellWindows, SID_STopLevelBrowser,
            ShellWindows, _SVGIO, CSIDL_DESKTOP, SWC_DESKTOP, SWFO_NEEDDISPATCH,
        };
        let com = StaScope::enter();
        unsafe {
            let shell_windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)
                .map_err(|e| ShellError::from_win32("CoCreateInstance(ShellWindows)", e))?;
            let loc = VARIANT::from(CSIDL_DESKTOP as i32);
            let root = VARIANT::default();
            let mut hwnd = 0i32;
            let disp = shell_windows
                .FindWindowSW(&loc, &root, SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH)
                .map_err(|e| ShellError::from_win32("IShellWindows::FindWindowSW(桌面)", e))?;
            let sp: IServiceProvider = disp
                .cast()
                .map_err(|e| ShellError::from_win32("QueryInterface(IServiceProvider)", e))?;
            let browser: IShellBrowser = sp
                .QueryService(&SID_STopLevelBrowser)
                .map_err(|e| ShellError::from_win32("QueryService(STopLevelBrowser)", e))?;
            let shell_view = browser
                .QueryActiveShellView()
                .map_err(|e| ShellError::from_win32("IShellBrowser::QueryActiveShellView", e))?;
            let view: IFolderView2 = shell_view
                .cast()
                .map_err(|e| ShellError::from_win32("QueryInterface(IFolderView2)", e))?;
            let folder: IShellFolder = view
                .GetFolder()
                .map_err(|e| ShellError::from_win32("IFolderView2::GetFolder", e))?;
            let count = view
                .ItemCount(_SVGIO(2)) // SVGIO_ALLVIEW
                .map_err(|e| ShellError::from_win32("IFolderView2::ItemCount", e))?;
            let mut out = Self {
                view,
                folder,
                pidls: Vec::with_capacity(count.max(0) as usize),
                _com: com,
            };
            for i in 0..count {
                if let Ok(p) = out.view.Item(i) {
                    if !p.is_null() {
                        out.pidls.push(p);
                    }
                }
            }
            Ok(out)
        }
    }

    fn name_of(&self, pidl: *mut windows::Win32::UI::Shell::Common::ITEMIDLIST) -> String {
        use windows::Win32::UI::Shell::{Common::STRRET, StrRetToBufW, SHGDN_NORMAL};
        unsafe {
            let mut sr = STRRET::default();
            if self
                .folder
                .GetDisplayNameOf(pidl, SHGDN_NORMAL, &mut sr)
                .is_err()
            {
                return String::new();
            }
            let mut buf = [0u16; 520];
            if StrRetToBufW(&mut sr, Some(pidl as *const _), &mut buf).is_err() {
                return String::new();
            }
            crate::win32_utils::from_wide_slice(&buf)
        }
    }

    fn position_of(
        &self,
        pidl: *mut windows::Win32::UI::Shell::Common::ITEMIDLIST,
    ) -> Option<(i32, i32)> {
        unsafe { self.view.GetItemPosition(pidl) }
            .ok()
            .map(|p| (p.x, p.y))
    }

    fn flags(&self) -> (bool, bool) {
        use windows::Win32::UI::Shell::{FWF_AUTOARRANGE, FWF_SNAPTOGRID};
        let f = unsafe { self.view.GetCurrentFolderFlags() }.unwrap_or(0) as i32;
        ((f & FWF_AUTOARRANGE.0) != 0, (f & FWF_SNAPTOGRID.0) != 0)
    }

    fn icons(&self) -> Vec<DesktopIcon> {
        self.pidls
            .iter()
            .filter_map(|&p| {
                let (x, y) = self.position_of(p)?;
                Some(DesktopIcon {
                    name: self.name_of(p),
                    x,
                    y,
                })
            })
            .collect()
    }
}

/// 读取桌面的图标布局：自动排列/网格对齐开关，以及每个图标的名称与位置。
///
/// 经 `IShellWindows` → `IShellBrowser` → `IFolderView2` 读取，读到的是资源管理器**实时**的桌面视图
/// （与桌面实际显示一致，包含"此电脑""回收站"等系统图标和公共桌面上的项目）。只读，不改变任何状态。
pub fn desktop_icon_layout() -> ShellResult<DesktopIconLayout> {
    let v = DesktopView::open()?;
    let (auto_arrange, snap_to_grid) = v.flags();
    Ok(DesktopIconLayout {
        auto_arrange,
        snap_to_grid,
        icons: v.icons(),
    })
}

/// 读取桌面全部图标（[`desktop_icon_layout`] 的简化版）
pub fn desktop_icons() -> ShellResult<Vec<DesktopIcon>> {
    Ok(desktop_icon_layout()?.icons)
}

/// 把名为 `name` 的桌面图标移动到 `(x, y)`，返回系统**实际**放置的位置（开启网格对齐时会被吸附，所以可能与参数不同）。
///
/// 失败情形：
/// - 找不到该名称的图标 → [`ShellError::InvalidConfig`]；
/// - 桌面开启了"自动排列图标" → [`ShellError::NotApplied`]（系统自己排列，不接受手动位置）；
/// - 调用成功但位置没有变化（且目标位置与原位置不同）→ [`ShellError::NotApplied`]。
///
/// 这会修改用户桌面上图标的真实位置（并被资源管理器持久化），请自己保存原位置以便还原。
pub fn move_desktop_icon(name: &str, x: i32, y: i32) -> ShellResult<DesktopIcon> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Shell::SVSI_POSITIONITEM;
    let v = DesktopView::open()?;
    let (auto_arrange, _) = v.flags();
    if auto_arrange {
        return Err(ShellError::NotApplied(
            "桌面开启了\"自动排列图标\"，系统不接受手动位置".into(),
        ));
    }
    let Some(&pidl) = v.pidls.iter().find(|&&p| v.name_of(p) == name) else {
        return Err(ShellError::InvalidConfig(format!(
            "桌面上没有名为 {name:?} 的图标"
        )));
    };
    let before = v.position_of(pidl);
    let pt = POINT { x, y };
    let arr = [pidl as *const _];
    unsafe {
        v.view
            .SelectAndPositionItems(1, arr.as_ptr(), Some(&pt), SVSI_POSITIONITEM.0 as u32)
            .map_err(|e| ShellError::from_win32("IFolderView::SelectAndPositionItems", e))?;
    }
    let after = v
        .position_of(pidl)
        .ok_or_else(|| ShellError::NotApplied("移动后无法读回图标位置".into()))?;
    if before == Some(after) && before != Some((x, y)) {
        return Err(ShellError::NotApplied(format!(
            "调用成功但图标位置没有变化（仍在 {after:?}）"
        )));
    }
    Ok(DesktopIcon {
        name: name.to_string(),
        x: after.0,
        y: after.1,
    })
}
