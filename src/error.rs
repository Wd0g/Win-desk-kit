//! 统一错误类型定义

use std::fmt;

/// `win-desk-kit` 统一返回结果类型
pub type ShellResult<T> = Result<T, ShellError>;

/// 无头外壳底层库错误枚举
///
/// 标记为 `#[non_exhaustive]`：后续版本可能增加变体，匹配时请保留通配分支。
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ShellError {
    /// Win32 / COM / WinRT 系统调用错误
    Win32 {
        /// 操作上下文说明
        context: &'static str,
        /// Win32 HRESULT 错误码
        hresult: i32,
        /// 错误消息
        message: String,
    },
    /// 目标窗口或系统句柄不存在/已失效
    InvalidHandle {
        /// 句柄类型说明
        kind: &'static str,
        /// 原始句柄数值
        raw: usize,
    },
    /// 当前功能模块或特性未启用/未初始化
    ModuleUnavailable(&'static str),
    /// 后台消息泵线程启动或通信失败
    MessagePumpError(String),
    /// 原生菜单含自绘项（`MFT_OWNERDRAW`），已自动触发降级放行
    MenuOwnerDrawFallback {
        /// 菜单窗口句柄
        menu_hwnd: usize,
        /// 触发降级的菜单项索引
        item_index: u32,
    },
    /// 图标光栅化（`HICON` -> `RGBA8`）失败
    IconRasterizeError(String),
    /// 参数配置非法
    InvalidConfig(String),
    /// 看门狗进程找不到、启动失败等
    Watchdog(String),
    /// 系统调用返回成功，但目标状态并没有真的改变（例如前台锁拒绝激活、explorer 还原了可见性）
    NotApplied(String),
}

impl ShellError {
    /// 从 `windows::core::Error` 构造带上下文的错误
    pub fn from_win32(context: &'static str, err: windows::core::Error) -> Self {
        Self::Win32 {
            context,
            hresult: err.code().0,
            message: err.message(),
        }
    }

    /// 构造通用 Win32 失败错误（读取当前线程 `GetLastError`）
    pub fn last_os_error(context: &'static str) -> Self {
        let err = windows::core::Error::from_win32();
        Self::from_win32(context, err)
    }
}

impl fmt::Display for ShellError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Win32 {
                context,
                hresult,
                message,
            } => write!(
                f,
                "[Win32Error] {} (HRESULT: {:#010x}): {}",
                context, *hresult as u32, message
            ),
            Self::InvalidHandle { kind, raw } => {
                write!(f, "[InvalidHandle] {} 句柄无效或已销毁: {:#x}", kind, raw)
            }
            Self::ModuleUnavailable(module) => {
                write!(f, "[ModuleUnavailable] 模块不可用或未启用: {}", module)
            }
            Self::MessagePumpError(msg) => {
                write!(f, "[MessagePumpError] 消息泵故障: {}", msg)
            }
            Self::MenuOwnerDrawFallback {
                menu_hwnd,
                item_index,
            } => write!(
                f,
                "[MenuOwnerDrawFallback] 菜单 {:#x} 第 {} 项为 MFT_OWNERDRAW，已降级放行原生渲染",
                menu_hwnd, item_index
            ),
            Self::IconRasterizeError(msg) => {
                write!(f, "[IconRasterizeError] 图标光栅化失败: {}", msg)
            }
            Self::InvalidConfig(msg) => {
                write!(f, "[InvalidConfig] 配置参数无效: {}", msg)
            }
            Self::Watchdog(msg) => write!(f, "[Watchdog] 看门狗: {}", msg),
            Self::NotApplied(msg) => write!(f, "[NotApplied] 操作未生效: {}", msg),
        }
    }
}

impl std::error::Error for ShellError {}
