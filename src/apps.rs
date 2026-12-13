//! 模块 7：应用目录（开始菜单所需的数据）(`apps`)
//!
//! 开始菜单需要的"所有应用"数据：枚举已安装应用（包括传统 Win32 程序与 UWP/打包应用）、取图标、启动、搜索。
//! 数据源是 Shell 的虚拟文件夹 `shell:AppsFolder`（`FOLDERID_AppsFolder`），与系统开始菜单"所有应用"同源。
//!
//! 本模块**不包含**：固定项/最近使用（系统没有稳定的公开 API，需要自己持久化）、拼音搜索、跳转列表。

use crate::error::{ShellError, ShellResult};
use crate::events::RgbaIcon;

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

/// 应用目录中的一个条目
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct AppEntry {
    /// 显示名称（例如"字符映射表"、"计算器"）
    pub name: String,
    /// 应用标识：UWP/打包应用是 AUMID（如 `Microsoft.WindowsCalculator_8wekyb3d8bbwe!App`），
    /// 传统程序是 `{已知文件夹GUID}\相对路径` 或 `.lnk` 路径形式。把它交给 [`launch_app`] / [`app_icon`]。
    pub app_id: String,
}

/// COM 初始化守卫（STA 优先；线程已是别的模式时沿用，不反初始化）
struct ComGuard(bool);
impl ComGuard {
    fn enter() -> Self {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// 把 COM 分配的宽字符串转成 `String` 并释放
unsafe fn take_pwstr(p: windows::core::PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

/// 枚举全部已安装应用，按名称（不区分大小写）排序。
///
/// 与系统"所有应用"同源，所以包含传统程序、UWP 应用以及开始菜单里的快捷方式文件夹项（例如"Windows 工具"）。
/// 调用较慢（实测数百 ms 量级，取决于安装的应用数量），不要放在 UI 线程里每帧调用；结果可以缓存。
pub fn list_apps() -> ShellResult<Vec<AppEntry>> {
    use windows::Win32::UI::Shell::{
        BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, SHGetKnownFolderItem,
        KF_FLAG_DEFAULT, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
    };
    let _com = ComGuard::enter();
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)
            .map_err(|e| ShellError::from_win32("SHGetKnownFolderItem(AppsFolder)", e))?;
        let en: IEnumShellItems = folder
            .BindToHandler(None, &BHID_EnumItems)
            .map_err(|e| ShellError::from_win32("IShellItem::BindToHandler(EnumItems)", e))?;
        let mut out = Vec::new();
        loop {
            let mut batch: [Option<IShellItem>; 16] = Default::default();
            let mut fetched = 0u32;
            let _ = en.Next(&mut batch, Some(&mut fetched));
            if fetched == 0 {
                break;
            }
            for item in batch.iter().flatten() {
                let name = item
                    .GetDisplayName(SIGDN_NORMALDISPLAY)
                    .map(|p| take_pwstr(p))
                    .unwrap_or_default();
                let id = item
                    .GetDisplayName(SIGDN_PARENTRELATIVEPARSING)
                    .map(|p| take_pwstr(p))
                    .unwrap_or_default();
                if !name.is_empty() && !id.is_empty() {
                    out.push(AppEntry { name, app_id: id });
                }
            }
        }
        out.sort_by_key(|a| a.name.to_lowercase());
        Ok(out)
    }
}

fn apps_folder_path(app_id: &str) -> String {
    format!("shell:AppsFolder\\{app_id}")
}

/// 取应用图标（`size` × `size` 像素的 RGBA8，`size` 限制在 16..=256）。
///
/// 由系统图标缓存提供，会按请求尺寸选择最接近的图标并缩放；UWP 应用返回其磁贴图标。
pub fn app_icon(app_id: &str, size: u32) -> ShellResult<RgbaIcon> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    };
    let size = size.clamp(16, 256) as i32;
    let _com = ComGuard::enter();
    let path = crate::win32_utils::to_wide_null(&apps_folder_path(app_id));
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None).map_err(|e| {
                ShellError::from_win32("SHCreateItemFromParsingName(AppsFolder)", e)
            })?;
        let hbm = factory
            .GetImage(
                SIZE { cx: size, cy: size },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .map_err(|e| ShellError::from_win32("IShellItemImageFactory::GetImage", e))?;
        let icon = crate::win32_utils::rasterize_hbitmap_to_rgba(hbm);
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        icon.ok_or_else(|| ShellError::IconRasterizeError(format!("无法光栅化应用图标: {app_id}")))
    }
}

/// 启动应用。
///
/// 返回 `Ok` 只表示 Shell 接受了启动请求，**不保证**应用窗口已经出现（UWP 应用可能稍后才冷启动）。
/// 与在开始菜单里点击应用等价（经 `ShellExecuteExW("shell:AppsFolder\\<app_id>")`）。
pub fn launch_app(app_id: &str) -> ShellResult<()> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    if app_id.is_empty() {
        return Err(ShellError::InvalidConfig("app_id 为空".into()));
    }
    let _com = ComGuard::enter();
    let file = crate::win32_utils::to_wide_null(&apps_folder_path(app_id));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }
        .map_err(|e| ShellError::from_win32("ShellExecuteExW(AppsFolder)", e))
}

/// 在应用列表里搜索（纯函数）。按相关度排序，最多返回 `limit` 条；`query` 为空时返回空。
///
/// 匹配规则（不区分大小写，越靠前越相关）：
/// 1. 名称完全相同；2. 名称以查询开头；3. 某个单词以查询开头；4. 各单词首字母缩写以查询开头（`vsc` → Visual Studio Code）；
/// 5. 名称包含查询。同一档内保持原列表顺序。**不支持拼音**（中文名按字面匹配）。
pub fn search_apps<'a>(apps: &'a [AppEntry], query: &str, limit: usize) -> Vec<&'a AppEntry> {
    let q = query.trim().to_lowercase();
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut scored: Vec<(u8, usize, &AppEntry)> = apps
        .iter()
        .enumerate()
        .filter_map(|(i, a)| {
            let n = a.name.to_lowercase();
            let words: Vec<&str> = n
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .collect();
            let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
            let score = if n == q {
                0
            } else if n.starts_with(&q) {
                1
            } else if words.iter().any(|w| w.starts_with(&q)) {
                2
            } else if words.len() > 1 && initials.starts_with(&q) {
                3
            } else if n.contains(&q) {
                4
            } else {
                return None;
            };
            Some((score, i, a))
        })
        .collect();
    scored.sort_by_key(|(s, i, _)| (*s, *i));
    scored.into_iter().take(limit).map(|(_, _, a)| a).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(n: &str) -> AppEntry {
        AppEntry {
            name: n.into(),
            app_id: format!("id-{n}"),
        }
    }

    #[test]
    fn search_ranks_exact_prefix_word_initials_substring() {
        let apps = vec![
            app("Notepad++"),
            app("Visual Studio Code"),
            app("Code Blocks"),
            app("Barcode Scanner"),
            app("code"),
            app("字符映射表"),
            app("记事本"),
        ];
        let names = |q: &str| {
            search_apps(&apps, q, 10)
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>()
        };
        // 完全相同 > 前缀 > 单词前缀 > 缩写 > 包含
        assert_eq!(
            names("code"),
            vec![
                "code",
                "Code Blocks",
                "Visual Studio Code",
                "Barcode Scanner"
            ]
        );
        // 缩写
        assert_eq!(names("vsc"), vec!["Visual Studio Code"]);
        // 不区分大小写，忽略首尾空白
        assert_eq!(names("  NOTEPAD "), vec!["Notepad++"]);
        // 中文按字面匹配
        assert_eq!(names("字符"), vec!["字符映射表"]);
        assert_eq!(names("映射"), vec!["字符映射表"]);
        // 不支持拼音：明确的行为
        assert!(names("jishiben").is_empty());
        // 空查询、limit
        assert!(names("").is_empty() && names("   ").is_empty());
        assert_eq!(search_apps(&apps, "o", 2).len(), 2);
        assert!(search_apps(&apps, "o", 0).is_empty());
        // 单个单词的名称不会被"缩写"规则误判（缩写需要 >= 2 个单词）
        assert!(names("n").iter().all(|n| n.to_lowercase().contains('n')));
    }
}
