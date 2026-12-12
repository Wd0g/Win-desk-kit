//! Win32 底层安全辅助封装（句柄转换、宽字符编解码、进程路径查询、`HICON` 转 `RGBA8` 光栅化）
//!
//! 所有 `unsafe` 跨进程/系统 API 调用均在此模块内部完成边界校验与资源自动释放（RAII）。

use std::ffi::c_void;
use std::mem::size_of;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, MAX_PATH, RECT};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CopyIcon, DestroyIcon, GetClassNameW, GetIconInfo, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsWindow, HICON, ICONINFO,
};

use crate::config::ScreenRect;
use crate::error::{ShellError, ShellResult};
use crate::events::RgbaIcon;

/// 将 `HWND` 转换为无符号整数标识
#[inline]
pub fn hwnd_to_usize(hwnd: HWND) -> usize {
    hwnd.0 as usize
}

/// 将无符号整数标识还原为 `HWND`
#[inline]
pub fn usize_to_hwnd(raw: usize) -> HWND {
    HWND(raw as *mut c_void)
}

/// 校验窗口句柄是否有效且存活
#[inline]
pub fn is_valid_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe { IsWindow(Some(hwnd)).as_bool() }
}

/// 将 Rust `&str` 编码为以 `\0` 结尾的 UTF-16 `Vec<u16>`
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 从定长或不定长 UTF-16 切片解码为 `String`（遇到首个 `\0` 截断）
pub fn from_wide_slice(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

/// 安全获取窗口类名 (`GetClassNameW`)
pub fn get_window_class(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

/// 安全获取窗口标题 (`GetWindowTextW`)
pub fn get_window_title(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return String::new();
    }
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len as usize) + 2];
    let read_len = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if read_len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..read_len as usize])
    }
}

/// 安全获取窗口屏幕矩形坐标 (`GetWindowRect`)
pub fn get_window_rect(hwnd: HWND) -> ScreenRect {
    let mut rect = RECT::default();
    if !hwnd.0.is_null() {
        let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
    }
    ScreenRect::new(rect.left, rect.top, rect.right, rect.bottom)
}

/// 获取窗口所属进程 ID (`PID`) 及可执行文件完整路径
pub fn get_window_process_info(hwnd: HWND) -> (u32, Option<String>) {
    if hwnd.0.is_null() {
        return (0, None);
    }
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return (0, None);
    }

    let exe_path = unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(process_handle) => {
                let mut buf = [0u16; (MAX_PATH as usize) * 2];
                let mut size = buf.len() as u32;
                let ok = QueryFullProcessImageNameW(
                    process_handle,
                    PROCESS_NAME_WIN32,
                    PWSTR(buf.as_mut_ptr()),
                    &mut size,
                )
                .is_ok();
                let _ = CloseHandle(process_handle);
                if ok && size > 0 {
                    Some(String::from_utf16_lossy(&buf[..size as usize]))
                } else {
                    None
                }
            }
            Err(_) => None,
        }
    };

    (pid, exe_path)
}

/// 光栅化允许的最大边长（像素）。
///
/// 图标句柄可能来自任意进程（例如任何程序都能注册托盘图标），按对方声明的尺寸直接分配内存
/// 会被一个超大 `HICON` 拖垮宿主；Windows 图标最大 256×256，这里留出余量。
pub const MAX_RASTER_DIMENSION: u32 = 512;

/// 将 `HICON` 实时光栅化为内存 `RGBA8` 字节流（`CopyIcon` + `GetIconInfo` + `GetDIBits`）
///
/// 兼容带 Alpha 通道的 32-bit 现代图标以及无 Alpha 通道（仅含 AND 掩码位图）的传统 Win32 图标。
/// 任一边超过 [`MAX_RASTER_DIMENSION`] 时返回错误。
pub fn rasterize_hicon_to_rgba(raw_hicon: HICON) -> ShellResult<RgbaIcon> {
    if raw_hicon.0.is_null() {
        return Err(ShellError::IconRasterizeError("HICON 为空指针".into()));
    }

    unsafe {
        // 1. 复制一份图标句柄，防止跨进程图标在读取期间被源进程销毁
        let hicon = CopyIcon(raw_hicon).unwrap_or(raw_hicon);
        let owns_copy = hicon.0 != raw_hicon.0 && !hicon.0.is_null();

        let mut icon_info = ICONINFO::default();
        if GetIconInfo(hicon, &mut icon_info).is_err() {
            if owns_copy {
                let _ = DestroyIcon(hicon);
            }
            return Err(ShellError::last_os_error("GetIconInfo 失败"));
        }

        // 确保函数退出时释放 GetIconInfo 分配的位图句柄与复制的图标句柄
        struct IconCleanup {
            hicon: HICON,
            owns_copy: bool,
            hbm_color: HBITMAP,
            hbm_mask: HBITMAP,
        }
        impl Drop for IconCleanup {
            fn drop(&mut self) {
                unsafe {
                    if !self.hbm_color.0.is_null() {
                        let _ = DeleteObject(HGDIOBJ(self.hbm_color.0));
                    }
                    if !self.hbm_mask.0.is_null() {
                        let _ = DeleteObject(HGDIOBJ(self.hbm_mask.0));
                    }
                    if self.owns_copy && !self.hicon.0.is_null() {
                        let _ = DestroyIcon(self.hicon);
                    }
                }
            }
        }

        let _cleanup = IconCleanup {
            hicon,
            owns_copy,
            hbm_color: icon_info.hbmColor,
            hbm_mask: icon_info.hbmMask,
        };

        let target_bmp = if !icon_info.hbmColor.0.is_null() {
            icon_info.hbmColor
        } else {
            icon_info.hbmMask
        };

        if target_bmp.0.is_null() {
            return Err(ShellError::IconRasterizeError(
                "ICONINFO 中既无 hbmColor 也无 hbmMask".into(),
            ));
        }

        let mut bmp = BITMAP::default();
        let got_obj = GetObjectW(
            HGDIOBJ(target_bmp.0),
            size_of::<BITMAP>() as i32,
            Some(&mut bmp as *mut _ as *mut c_void),
        );
        if got_obj == 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 {
            return Err(ShellError::IconRasterizeError(
                "GetObjectW 读取位图尺寸失败".into(),
            ));
        }

        let width = bmp.bmWidth as u32;
        // 单色图标只有 hbmMask 时，高度是上半 AND 掩码 + 下半 XOR 掩码之和（2 倍高度）
        let height = if icon_info.hbmColor.0.is_null() {
            (bmp.bmHeight as u32 / 2).max(1)
        } else {
            bmp.bmHeight as u32
        };
        if width > MAX_RASTER_DIMENSION || height > MAX_RASTER_DIMENSION {
            return Err(ShellError::IconRasterizeError(format!(
                "图标尺寸 {width}x{height} 超过上限 {MAX_RASTER_DIMENSION}"
            )));
        }

        let hdc = GetDC(None);
        if hdc.0.is_null() {
            return Err(ShellError::IconRasterizeError("GetDC(None) 失败".into()));
        }

        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // 负值高度表示 Top-Down（自顶向下）扫描行，无需手动上下翻转
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bgra = vec![0u8; (width * height * 4) as usize];
        let lines = GetDIBits(
            hdc,
            target_bmp,
            0,
            height,
            Some(bgra.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        );

        // 检查是否全 0 Alpha（旧版 GDI 24-bit 图标转 32-bit 时 Alpha 字节全为 0）
        let has_any_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);

        if !has_any_alpha && !icon_info.hbmMask.0.is_null() {
            let mut mask_data = vec![0u8; (width * height * 4) as usize];
            let mut mask_bmi = bmi;
            let mask_lines = GetDIBits(
                hdc,
                icon_info.hbmMask,
                0,
                height,
                Some(mask_data.as_mut_ptr() as *mut c_void),
                &mut mask_bmi,
                DIB_RGB_COLORS,
            );
            if mask_lines > 0 {
                for (color_px, mask_px) in bgra.chunks_exact_mut(4).zip(mask_data.chunks_exact(4)) {
                    // 掩码位图中白色(非0)代表透明，黑色(0)代表不透明
                    color_px[3] = if mask_px[0] == 0 { 255 } else { 0 };
                }
            } else {
                for color_px in bgra.chunks_exact_mut(4) {
                    color_px[3] = 255;
                }
            }
        }

        let _ = ReleaseDC(None, hdc);

        if lines == 0 {
            return Err(ShellError::IconRasterizeError("GetDIBits 返回 0 行".into()));
        }

        // 将 BGRA8 原地转换为标准 RGBA8
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }

        Ok(RgbaIcon {
            width,
            height,
            rgba: bgra,
        })
    }
}

/// 将菜单项位图 `HBITMAP` 光栅化为 `RgbaIcon`。
///
/// GDI 句柄属于创建它的进程：对**其他进程**菜单里的位图调用会失败并返回 `None`。
pub fn rasterize_hbitmap_to_rgba(hbitmap: HBITMAP) -> Option<RgbaIcon> {
    if hbitmap.0.is_null() {
        return None;
    }
    unsafe {
        let mut bmp = BITMAP::default();
        let got = GetObjectW(
            HGDIOBJ(hbitmap.0),
            size_of::<BITMAP>() as i32,
            Some(&mut bmp as *mut _ as *mut c_void),
        );
        if got == 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 {
            return None;
        }
        let width = bmp.bmWidth as u32;
        let height = bmp.bmHeight as u32;
        if width > MAX_RASTER_DIMENSION || height > MAX_RASTER_DIMENSION {
            return None;
        }
        let hdc = GetDC(None);
        if hdc.0.is_null() {
            return None;
        }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (width * height * 4) as usize];
        let lines = GetDIBits(
            hdc,
            hbitmap,
            0,
            height,
            Some(bgra.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = ReleaseDC(None, hdc);
        if lines == 0 {
            return None;
        }
        let has_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
            if !has_alpha {
                px[3] = 255;
            }
        }
        Some(RgbaIcon {
            width,
            height,
            rgba: bgra,
        })
    }
}

/// 辅助按类名和窗口名查找顶层窗口
pub fn find_top_window(class_name: &str, window_name: Option<&str>) -> Option<HWND> {
    let class_w = to_wide_null(class_name);
    let title_w = window_name.map(to_wide_null);
    let title_pcwstr = match &title_w {
        Some(v) => PCWSTR(v.as_ptr()),
        None => PCWSTR::null(),
    };
    let hwnd = unsafe {
        windows::Win32::UI::WindowsAndMessaging::FindWindowW(
            PCWSTR(class_w.as_ptr()),
            title_pcwstr,
        )
        .ok()?
    };
    if hwnd.0.is_null() {
        None
    } else {
        Some(hwnd)
    }
}

/// 当前进程是否以管理员权限（提升的令牌）运行。
///
/// 实测（Windows 11 build 28000）：非提升进程调用 `ABM_NEW`、`SetParent` 到桌面窗口、
/// 修改 `SHELLDLL_DefView` 可见性都会得到 `ERROR_ACCESS_DENIED`，提升后全部成功。
/// 因此 `Replace` 模式与 `desktop` 模块在该系统上应以管理员权限运行。
pub fn is_process_elevated() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut c_void),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}
