//! 无头外壳事件流与纯数据快照定义
//!
//! 所有结构体均为纯 Rust 数据（`Send + Sync + Clone`），不含裸指针，
//! 可直接通过 `std::sync::mpsc` 或异步通道投递给任意 UI 渲染线程，也可序列化通过 IPC 传输。

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::config::{AppBarEdge, ScreenRect};

/// 显示器信息纯数据快照（物理像素坐标）
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct MonitorInfo {
    /// `HMONITOR` 的数值，热插拔后可能变化，只应在同一配置周期内当作 ID 使用
    pub id: usize,
    /// 设备名，例如 `\\.\DISPLAY1`
    pub device_name: String,
    /// 整个显示器矩形
    pub rect: ScreenRect,
    /// 工作区矩形（扣除任务栏/AppBar 之后）
    pub work_area: ScreenRect,
    /// 有效 DPI（96 = 100%）
    pub dpi: u32,
    /// 是否主显示器
    pub is_primary: bool,
}

/// RGBA8 内存光栅化图像数据（由 `HICON` 实时光栅化生成）
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct RgbaIcon {
    /// 图标宽度（像素）
    pub width: u32,
    /// 图标高度（像素）
    pub height: u32,
    /// 紧密排列的 RGBA8 字节流（长度 = `width * height * 4`）
    pub rgba: Vec<u8>,
}

impl RgbaIcon {
    /// 判断图标像素是否全透明
    pub fn is_empty_or_transparent(&self) -> bool {
        self.rgba.is_empty() || self.rgba.chunks_exact(4).all(|px| px[3] == 0)
    }
}

/// 窗口运行状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum WindowShowState {
    /// 正常显示
    Normal,
    /// 最小化到任务栏
    Minimized,
    /// 最大化
    Maximized,
}

/// 桌面顶层应用窗口快照
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct WindowSnapshot {
    /// 窗口句柄无符号标识（`HWND`）
    pub hwnd: usize,
    /// 窗口标题
    pub title: String,
    /// 窗口类名
    pub class_name: String,
    /// 所属进程 ID (`PID`)
    pub process_id: u32,
    /// 可执行文件完整路径（如可读取）
    pub exe_path: Option<String>,
    /// 窗口矩形坐标
    pub rect: ScreenRect,
    /// 显示状态（正常/最小化/最大化）
    pub state: WindowShowState,
    /// 是否为当前前台焦点窗口
    pub is_focused: bool,
    /// 窗口应用图标（可选 RGBA8）
    pub icon: Option<RgbaIcon>,
}

/// 第三方托盘图标协议版本（`NOTIFYICONDATAW` V1~V4）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum NotifyIconVersion {
    /// Windows 95/2000 传统协议 (`0`)
    V1,
    /// Windows XP/Vista 协议 (`NOTIFYICON_VERSION = 3`)
    V3,
    /// Windows 7/10/11 现代扩展协议 (`NOTIFYICON_VERSION_4 = 4`)
    V4,
    /// 其他未知版本号
    Unknown(u32),
}

impl From<u32> for NotifyIconVersion {
    fn from(v: u32) -> Self {
        match v {
            0 => Self::V1,
            3 => Self::V3,
            4 => Self::V4,
            other => Self::Unknown(other),
        }
    }
}

/// 第三方系统托盘图标唯一键（由宿主窗口句柄 `hWnd` + `uID` 或 `guidItem` 唯一定位）
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct TrayItemKey {
    /// 注册托盘图标的后台窗口句柄
    pub owner_hwnd: usize,
    /// 应用内托盘图标 ID (`uID`)
    pub uid: u32,
    /// 可选 GUID 标识（若 `NIF_GUID` 置位）
    pub guid: Option<[u8; 16]>,
}

/// 第三方系统托盘图标纯数据快照
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct TrayIconSnapshot {
    /// 托盘项唯一键
    pub key: TrayItemKey,
    /// 回调窗口消息 ID (`uCallbackMessage`)
    pub callback_message: u32,
    /// 悬停提示文本 (`szTip`)
    pub tooltip: String,
    /// 是否隐藏 (`NIS_HIDDEN`)
    pub is_hidden: bool,
    /// 协议版本 (`V1` ~ `V4`)
    pub version: NotifyIconVersion,
    /// 所属进程 ID (`PID`)
    pub process_id: u32,
    /// 光栅化后的高清 RGBA8 图标数据
    pub icon: Option<RgbaIcon>,
}

/// 要转发给托盘图标所属程序的动作（对应 `Shell_NotifyIcon` 回调消息）
///
/// 前五项是鼠标交互；其余是 explorer 本来会发的通知类消息，Replace 模式下没有人替我们发，需要 UI 层按需调用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub enum TrayClickAction {
    /// 左键单击（`WM_LBUTTONDOWN/UP`，V2+ 另附 `NIN_SELECT`）
    LeftClick,
    /// 左键双击
    LeftDoubleClick,
    /// 右键单击（V2+ 另附 `WM_CONTEXTMENU`）
    RightClick,
    /// 中键单击
    MiddleClick,
    /// 鼠标悬停移动（`WM_MOUSEMOVE`）
    HoverMove,
    /// 键盘选中图标（`NIN_KEYSELECT`）。仅 V3+ 图标支持，否则返回 `NotApplied`
    KeySelect,
    /// 气泡通知已显示（`NIN_BALLOONSHOW`）：你的 UI 把 `BalloonNotification` 画出来之后调用
    BalloonShow,
    /// 气泡通知被关闭（`NIN_BALLOONHIDE`）
    BalloonHide,
    /// 气泡通知超时消失（`NIN_BALLOONTIMEOUT`）
    BalloonTimeout,
    /// 用户点击了气泡通知（`NIN_BALLOONUSERCLICK`）：很多程序据此打开相关窗口
    BalloonUserClick,
    /// V4 富提示即将显示（`NIN_POPUPOPEN`，鼠标悬停时）。仅 V4 图标支持，否则返回 `NotApplied`
    PopupOpen,
    /// V4 富提示关闭（`NIN_POPUPCLOSE`）。仅 V4 图标支持，否则返回 `NotApplied`
    PopupClose,
}
/// 原生菜单项状态与属性快照
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct MenuItemSnapshot {
    /// 菜单项位置索引
    pub index: u32,
    /// 菜单命令 ID (`wID`，分隔线或子菜单为 0)
    pub command_id: u32,
    /// 菜单显示文本（已清理或保留快捷键助记符）
    pub text: String,
    /// 是否为分隔线 (`MFT_SEPARATOR`)
    pub is_separator: bool,
    /// 是否启用可点击 (`!MFS_DISABLED && !MFS_GRAYED`)
    pub is_enabled: bool,
    /// 是否处于勾选状态 (`MFS_CHECKED`)
    pub is_checked: bool,
    /// 是否为默认加粗项 (`MFS_DEFAULT`)
    pub is_default: bool,
    /// 是否为自绘菜单项 (`MFT_OWNERDRAW`)
    pub is_owner_draw: bool,
    /// 菜单项位图/图标（可选 RGBA8）
    pub icon: Option<RgbaIcon>,
    /// 递归嵌套子菜单项列表
    pub children: Vec<MenuItemSnapshot>,
}

/// 捕获的 `#32768` 原生弹出菜单完整结构快照
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct PopupMenuSnapshot {
    /// `#32768` 菜单窗口句柄 (`HWND`)
    pub menu_hwnd: usize,
    /// 底层菜单句柄 (`HMENU`)
    pub hmenu: usize,
    /// 弹出菜单对应的目标/所有者窗口句柄 (`HWND`)
    pub owner_hwnd: usize,
    /// 菜单在屏幕上的原始弹出坐标矩形
    pub screen_rect: ScreenRect,
    /// 顶层菜单项列表（含递归子菜单）
    pub items: Vec<MenuItemSnapshot>,
}

/// 1. 任务栏与窗口管理模块事件
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub enum TaskbarEvent {
    /// 新顶层应用窗口创建并显示
    WindowCreated(WindowSnapshot),
    /// 顶层应用窗口关闭销毁
    WindowDestroyed {
        /// 已销毁窗口的 `HWND`
        hwnd: usize,
    },
    /// 焦点窗口切换
    WindowActivated {
        /// 获得焦点的窗口 `HWND`
        hwnd: usize,
    },
    /// 窗口标题变更（仅在标题真的变化时发出）
    WindowTitleChanged {
        /// 窗口 `HWND`
        hwnd: usize,
        /// 新标题
        title: String,
    },
    /// 窗口状态或位置变更（最小化/最大化/恢复）
    WindowStateChanged(WindowSnapshot),
    /// **Replace 模式**下，第三方 AppBar（侧栏、Rainmeter、别的自绘条）注册/移动/注销。
    ///
    /// 它们占用的屏幕位置已经由库并入了工作区，这个事件让你的 UI 知道旁边多了/少了什么（例如在同一条边上要不要让位）。
    ExternalAppBarChanged {
        /// 该 AppBar 的窗口 `HWND`
        hwnd: usize,
        /// 停靠边
        edge: AppBarEdge,
        /// 提交的位置（物理像素）；`None` 表示它已经注销或已不存在
        rect: Option<ScreenRect>,
    },
    /// 窗口请求用户注意（`FlashWindowEx`，任务栏按钮闪烁）开始或结束。
    ///
    /// 来自系统的 ShellHook 通知：`HSHELL_FLASH` 表示开始闪烁；之后收到 `HSHELL_REDRAW`
    /// 或该窗口被激活就认为闪烁结束（`REDRAW` 本身不区分原因，所以这是推断而非精确信号）。
    WindowFlashing {
        /// 窗口 `HWND`
        hwnd: usize,
        /// `true` 开始闪烁，`false` 结束
        flashing: bool,
    },
    /// AppBar 屏幕保留工作区变更。
    ///
    /// `Replace` 模式下不会真的注册 AppBar，这里报告的是被隐藏的原生任务栏腾出的条带。
    WorkAreaChanged {
        /// 该保留区所在显示器的 `HMONITOR`
        monitor_id: usize,
        /// 停靠边
        edge: AppBarEdge,
        /// 分配到的矩形（物理像素）
        allocated_rect: ScreenRect,
    },
    /// 在某块显示器上注册 AppBar（屏幕保留区）失败；此时系统不会替你预留工作区
    AppBarRegistrationFailed {
        /// 失败的显示器 `HMONITOR`
        monitor_id: usize,
        /// 失败原因
        reason: String,
    },
    /// 显示器配置变化（热插拔、分辨率、DPI、主屏切换）；携带变化后的完整显示器列表
    MonitorsChanged(Vec<MonitorInfo>),
    /// 原生任务栏显隐状态变更
    NativeTaskbarVisibilityChanged {
        /// `true` 表示已被隐藏
        hidden: bool,
    },
}

/// 2. 第三方系统托盘模块事件
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub enum TrayEvent {
    /// 新增托盘图标 (`NIM_ADD`)
    IconAdded(TrayIconSnapshot),
    /// 更新托盘图标或提示文本 (`NIM_MODIFY`)
    IconModified(TrayIconSnapshot),
    /// 移除托盘图标 (`NIM_DELETE`)
    IconRemoved(TrayItemKey),
    /// 托盘气泡通知触发 (`NIF_INFO`)
    BalloonNotification {
        /// 发出通知的托盘图标
        key: TrayItemKey,
        /// 通知标题
        title: String,
        /// 通知正文
        body: String,
        /// `NIIF_*` 标志位
        info_flags: u32,
    },
    /// 已全局广播 `TaskbarCreated` 消息
    TaskbarCreatedBroadcasted {
        /// `TaskbarCreated` 注册窗口消息的 ID
        message_id: u32,
    },
}

/// 3. 原生菜单数据化模块事件
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub enum MenuEvent {
    /// 成功拦截并数据化解析 `#32768` 系统菜单（原生窗口已隐藏，交由 UI 层自绘）
    PopupIntercepted(PopupMenuSnapshot),
    /// 检测到 `MFT_OWNERDRAW` 自绘菜单项，已自动恢复显示并降级放行原生菜单
    PopupFallbackNative {
        /// 菜单窗口 `HWND`
        menu_hwnd: usize,
        /// 触发降级的自绘菜单项索引
        owner_draw_index: u32,
    },
    /// 无法读取该菜单（目标进程拒绝/无响应/读取失败），原生菜单保持显示，UI 层不应期待收到结构化数据。
    /// 实测：Clash Verge 的托盘菜单在非管理员运行时会走到这里（`MN_GETHMENU` 立即失败）。
    PopupNotIntercepted {
        /// 菜单窗口 `HWND`
        menu_hwnd: usize,
        /// 无法读取的原因
        reason: String,
    },
    /// 保持原生显示的菜单（`PopupFallbackNative` / `PopupNotIntercepted`）已关闭。
    ///
    /// 被成功拦截（`PopupIntercepted`）的菜单**不会**收到这个事件：那个原生菜单是本库自己取消的，
    /// 你重绘的菜单何时关闭由你决定。
    PopupClosed {
        /// 已关闭的菜单窗口 `HWND`
        menu_hwnd: usize,
    },
}

/// 4. 现代系统状态模块事件
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub enum SysStatusEvent {
    /// 主音频输出音量或静音状态变化
    VolumeChanged {
        /// 归一化音量 `0.0 ~ 1.0`
        level_scalar: f32,
        /// 百分比 `0 ~ 100`
        percent: u8,
        /// 是否静音
        is_muted: bool,
    },
    /// 电池与电源状态变化
    PowerChanged {
        /// 是否接入交流电源
        ac_online: bool,
        /// 是否正在充电
        is_charging: bool,
        /// 电量百分比 `0 ~ 100`（台式机无电池时为 `None`）
        battery_percent: Option<u8>,
        /// 是否开启节电模式
        battery_saver: bool,
    },
    /// 网络连接状态变化
    NetworkChanged {
        /// 是否已连接互联网
        is_connected: bool,
        /// 当前活动网络名称或配置名
        profile_name: Option<String>,
        /// 信号强度格数 `0 ~ 5`（有线网络或未知时为 `None`）
        signal_bars: Option<u8>,
    },
    /// 输入法（IME）中英/全半角状态变化
    ImeStatusChanged {
        /// 前台窗口句柄
        foreground_hwnd: usize,
        /// IME 是否处于开启/中文输入态
        is_open: bool,
        /// 是否为原生中文字符转换模式 (`IME_CMODE_NATIVE`)
        is_native_mode: bool,
        /// 是否为全角模式 (`IME_CMODE_FULLSHAPE`)
        is_full_shape: bool,
    },
}

/// 5. 桌面层改造的操作结果。
///
/// 注意：它**不会**经 `ShellEvent` 通道推送，而是作为 `desktop` 模块各函数的返回值。
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub enum DesktopEvent {
    /// 成功通过 `0x052C` 分离出 `WorkerW` 动态壁纸承载层
    WorkerWReady {
        /// `Progman` 窗口句柄
        progman_hwnd: usize,
        /// `SHELLDLL_DefView` 桌面图标宿主句柄
        def_view_hwnd: usize,
        /// 可挂载动态壁纸/Widgets 的底层 `WorkerW` 句柄
        worker_w_hwnd: usize,
    },
    /// 原生桌面文件图标显隐状态变化
    DesktopIconsVisibilityChanged {
        /// 变更后图标是否可见
        visible: bool,
    },
}

/// 系统会话锁屏/登录状态
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum SessionState {
    /// 会话已锁定 (`WTS_SESSION_LOCK`)
    Locked,
    /// 会话已解锁 (`WTS_SESSION_UNLOCK`)
    Unlocked,
    /// 用户登录 (`WTS_SESSION_LOGON`)
    Logon,
    /// 用户注销 (`WTS_SESSION_LOGOFF`)
    Logoff,
}

/// 6. 系统环境适配与自愈模块事件
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub enum EnvGuardEvent {
    /// 用户单按 `Win` 键（已拦截原生开始菜单，请求打开自定义开始菜单）
    WinKeyPressed,
    /// 全屏应用状态变更（`ABN_FULLSCREENAPP`，用于游戏/视频自动隐藏任务栏）
    FullscreenAppChanged {
        /// `true` 表示有全屏应用出现，`false` 表示已结束
        is_fullscreen: bool,
        /// 发生全屏的显示器 `HMONITOR`（无法确定时为 0）
        monitor_id: usize,
    },
    /// Windows 会话锁屏/解锁变更 (`WM_WTSSESSION_CHANGE`)
    SessionStateChanged(SessionState),
    /// 检测到 `explorer.exe` 重启并已完成外壳自愈重接管
    ExplorerRestartSelfHealed,
    /// 系统即将睡眠/休眠（`PBT_APMSUSPEND`）
    SystemSuspending,
    /// 系统从睡眠/休眠恢复；库已立即重新同步显示器与 AppBar（`Replace` 下重新隐藏原生任务栏），
    /// 并会在约 3 秒后再同步一次（唤醒后显示器与 explorer 往往还没就绪）
    SystemResumed,
}

/// 非致命警告的类别（库会继续运行，但部分能力可能不可用）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub enum WarningCode {
    /// 进程未以管理员权限运行：在 Windows 11 build 28000 上实测，AppBar 注册、桌面窗口 `SetParent`、
    /// 隐藏桌面图标都会被系统拒绝（`ERROR_ACCESS_DENIED`）
    NotElevated,
    /// 看门狗进程意外死亡，已被重新启动
    WatchdogRestarted,
    /// 看门狗进程死亡且无法重启：此后宿主被强杀/`abort` 将无人恢复原生任务栏
    WatchdogLost,
    /// 看门狗与宿主处在同一个不允许脱离的 Job 中：结束整个 Job（终端/IDE 杀进程树）时看门狗会一起被杀、无人恢复
    WatchdogSharesJob,
    /// Replace 模式下无法为自绘任务栏预留屏幕工作区（`SPI_SETWORKAREA` 失败）：最大化窗口可能盖住自绘任务栏
    WorkAreaNotApplied,
    /// 配置要求的系统钩子安装失败（例如 `intercept_win_key` 的低级键盘钩子），对应功能不可用
    HookInstallFailed,
}

/// 无头外壳统一顶层事件枚举。
///
/// 本模块的事件枚举均为 `#[non_exhaustive]`：后续版本可能增加变体，`match` 时请保留 `_ => {}`。
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
#[non_exhaustive]
pub enum ShellEvent {
    /// 任务栏与窗口追踪事件
    Taskbar(TaskbarEvent),
    /// 系统托盘图标与通知事件
    Tray(TrayEvent),
    /// 原生 `#32768` 菜单拦截与数据化事件
    Menu(MenuEvent),
    /// 现代系统状态（音量/电源/网络/输入法）事件
    SysStatus(SysStatusEvent),
    /// 环境防护、快捷键与自愈事件
    EnvGuard(EnvGuardEvent),
    /// 非致命警告（例如权限不足导致部分能力不可用）；库会继续运行
    Warning {
        /// 警告类别
        code: WarningCode,
        /// 面向人的说明
        message: String,
    },
}




