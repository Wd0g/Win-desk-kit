//! 桌面外壳运行模式与全局配置

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// 外壳接管运行模式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum ShellMode {
    /// **完全替换模式**：隐藏原生任务栏（主副屏 `Shell_TrayWnd` / `Shell_SecondaryTrayWnd` 及 Win11 XAML 组件），
    /// 宿主窗口使用同名的 `Shell_TrayWnd` 窗口类以**接管托盘注册**，并重新广播 `TaskbarCreated`。
    ///
    /// 注意：此模式下不会调用 `SHAppBarMessage`（它会把消息发给我们自己的窗口），
    /// 而是把被隐藏的原生任务栏腾出的条带作为 `WorkAreaChanged` 报告。
    Replace,
    /// **增强叠加模式**：保留 Windows 原生任务栏与桌面界面，仅挂载事件钩子与附加组件。
    #[default]
    Enhance,
}

/// 屏幕保留工作区（AppBar）停靠边缘
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub enum AppBarEdge {
    /// 屏幕顶部（`ABE_TOP = 1`）
    Top,
    /// 屏幕底部（`ABE_BOTTOM = 3`）
    #[default]
    Bottom,
    /// 屏幕左侧（`ABE_LEFT = 0`）
    Left,
    /// 屏幕右侧（`ABE_RIGHT = 2`）
    Right,
}

impl AppBarEdge {
    /// 转换为 Win32 `SHAppBarMessage` 对应的 `uEdge` 常量
    pub const fn to_win32_edge(self) -> u32 {
        match self {
            Self::Left => 0,
            Self::Top => 1,
            Self::Right => 2,
            Self::Bottom => 3,
        }
    }
}


/// 纯数据矩形区域（物理像素坐标）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ScreenRect {
    /// 左边界 X
    pub left: i32,
    /// 上边界 Y
    pub top: i32,
    /// 右边界 X
    pub right: i32,
    /// 下边界 Y
    pub bottom: i32,
}

impl ScreenRect {
    /// 创建矩形区域
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    /// 宽度（像素）
    pub const fn width(&self) -> i32 {
        self.right - self.left
    }

    /// 高度（像素）
    pub const fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// 无头外壳引擎配置
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct ShellConfig {
    /// 运行模式（`Replace` 完全替换 或 `Enhance` 增强叠加）
    pub mode: ShellMode,
    /// 是否启用屏幕保留工作区（`Enhance` 下注册真实 AppBar，需要管理员权限；`Replace` 下报告原生任务栏腾出的条带）
    pub enable_appbar: bool,
    /// AppBar 停靠边缘
    pub appbar_edge: AppBarEdge,
    /// AppBar 逻辑厚度（DIP 像素，按各显示器的 DPI 自动换算为物理像素）
    pub appbar_thickness_dip: u32,
    /// `true`：每块显示器都注册一个 AppBar；`false`：只在主显示器注册
    pub appbar_all_monitors: bool,
    /// 启动时是否全局广播 `TaskbarCreated` 唤醒后台托盘程序
    pub broadcast_taskbar_created: bool,
    /// 是否启用 `#32768` 系统原生弹出菜单拦截与数据化提取。
    ///
    /// **默认关闭**：拦截成功会取消用户本来要看的原生菜单，只应在你确实要重绘菜单时开启。
    pub intercept_native_menu: bool,
    /// 是否启用低级键盘钩子拦截单按 `Win` 键（抛出 `WinKeyPressed` 事件）
    pub intercept_win_key: bool,
    /// 是否在程序退出或 Panic 时自动恢复原生任务栏与桌面状态（强烈建议保持 `true`）
    pub auto_restore_on_drop: bool,
    /// 系统状态（音量/电源/网络/输入法）变化推送的采样周期（毫秒）；`0` 表示不推送（默认）。
    ///
    /// 需要 `sys-status` feature。非 0 时宿主会启动监视线程，启动时各发一次当前状态，之后只在变化时发
    /// `ShellEvent::SysStatus`。实现是采样加差异检测，变化最多延迟一个周期，不是系统回调。
    pub sys_status_poll_ms: u32,
    /// 是否启动独立看门狗进程（进程被强杀/崩溃时恢复原生任务栏）。`Replace` 模式强烈建议开启；
    /// 开启后若找不到看门狗可执行文件，`ShellHost::start` 会失败而不是静默降级。
    pub watchdog: bool,
    /// 看门狗可执行文件路径；`None` 表示在当前 exe 同目录查找 `win-desk-watchdog.exe`
    pub watchdog_path: Option<std::path::PathBuf>,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            mode: ShellMode::Enhance,
            enable_appbar: false,
            appbar_edge: AppBarEdge::Bottom,
            appbar_thickness_dip: 48,
            appbar_all_monitors: true,
            broadcast_taskbar_created: false,
            intercept_native_menu: false,
            intercept_win_key: false,
            auto_restore_on_drop: true,
            watchdog: false,
            watchdog_path: None,
            sys_status_poll_ms: 0,
        }
    }
}

impl ShellConfig {
    /// 创建配置构建器
    pub fn builder() -> ShellConfigBuilder {
        ShellConfigBuilder::default()
    }

    /// 快速生成“完全替换模式”推荐配置
    pub fn replace_mode_default() -> Self {
        Self {
            mode: ShellMode::Replace,
            enable_appbar: true,
            appbar_edge: AppBarEdge::Bottom,
            appbar_thickness_dip: 48,
            appbar_all_monitors: true,
            broadcast_taskbar_created: true,
            intercept_native_menu: false,
            intercept_win_key: false,
            auto_restore_on_drop: true,
            watchdog: true,
            watchdog_path: None,
            sys_status_poll_ms: 0,
        }
    }
}

/// `ShellConfig` 链式构建器
#[derive(Debug, Clone, Default)]
pub struct ShellConfigBuilder {
    config: ShellConfig,
}

impl ShellConfigBuilder {
    /// 设置运行模式（`Replace` 或 `Enhance`）。
    ///
    /// 选择 `Replace` 时会**同时开启** `enable_appbar`、`broadcast_taskbar_created` 与 `watchdog`，
    /// 覆盖此前对它们的设置——所以请先调用 `mode()`，再单独调整这些选项。
    pub fn mode(mut self, mode: ShellMode) -> Self {
        self.config.mode = mode;
        if mode == ShellMode::Replace {
            self.config.enable_appbar = true;
            self.config.broadcast_taskbar_created = true;
            self.config.watchdog = true;
        }
        self
    }

    /// 推送系统状态变化（音量/电源/网络/输入法），`poll` 为采样周期（至少 100ms）；`Duration::ZERO` 关闭（默认）。
    ///
    /// 需要 `sys-status` feature。启动时各发一次当前状态，之后只在变化时发 `ShellEvent::SysStatus`。
    /// 实现是采样加差异检测，变化最多延迟一个周期，不是系统回调。
    pub fn push_sys_status(mut self, poll: std::time::Duration) -> Self {
        self.config.sys_status_poll_ms = poll.as_millis().min(u32::MAX as u128) as u32;
        self
    }

    /// 是否启动独立看门狗进程
    pub fn watchdog(mut self, enable: bool) -> Self {
        self.config.watchdog = enable;
        self
    }

    /// 指定看门狗可执行文件路径
    pub fn watchdog_path(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.config.watchdog_path = Some(path.into());
        self
    }

    /// 是否启用 AppBar 屏幕保留区
    pub fn enable_appbar(mut self, enable: bool) -> Self {
        self.config.enable_appbar = enable;
        self
    }

    /// 设置 AppBar 停靠边缘
    pub fn appbar_edge(mut self, edge: AppBarEdge) -> Self {
        self.config.appbar_edge = edge;
        self
    }

    /// 设置 AppBar 逻辑像素厚度（默认 48 DIP）
    pub fn appbar_thickness(mut self, thickness_dip: u32) -> Self {
        self.config.appbar_thickness_dip = thickness_dip;
        self
    }

    /// 是否在所有显示器上注册 AppBar（默认 true）
    pub fn appbar_all_monitors(mut self, all: bool) -> Self {
        self.config.appbar_all_monitors = all;
        self
    }

    /// 是否广播 `TaskbarCreated` 唤醒第三方托盘图标
    pub fn broadcast_taskbar_created(mut self, broadcast: bool) -> Self {
        self.config.broadcast_taskbar_created = broadcast;
        self
    }

    /// 是否启用 `#32768` 原生菜单拦截与数据化提取
    pub fn intercept_native_menu(mut self, intercept: bool) -> Self {
        self.config.intercept_native_menu = intercept;
        self
    }

    /// 是否启用 `Win` 键拦截
    pub fn intercept_win_key(mut self, intercept: bool) -> Self {
        self.config.intercept_win_key = intercept;
        self
    }

    /// 完成构建
    pub fn build(self) -> ShellConfig {
        self.config
    }
}



