//! 独立看门狗进程。
//!
//! 用法：`win-desk-watchdog <父进程 PID>`
//!
//! 等待父进程退出（无论正常退出、崩溃还是被强杀），随后恢复原生任务栏与桌面图标。
//! 该进程不创建任何窗口，也不依赖父进程内存中的状态。
//! 不带参数或带 `--restore` 时，立即执行一次恢复并退出（可作为手动急救命令）。

use win_desk_kit::guard::ShellGuard;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{
    OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};

fn main() {
    let arg = std::env::args().nth(1);
    let pid = match arg.as_deref() {
        None | Some("--restore") => {
            ShellGuard::emergency_restore_all();
            return;
        }
        Some(s) => match s.parse::<u32>() {
            Ok(p) => p,
            Err(_) => {
                eprintln!("用法: win-desk-watchdog <父进程PID> | --restore");
                std::process::exit(2);
            }
        },
    };

    unsafe {
        // 打开失败说明父进程已不存在（或无权打开）：按已消失处理，直接恢复
        if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(handle, INFINITE);
            let _ = CloseHandle(handle);
        }
    }
    ShellGuard::emergency_restore_all();
}
