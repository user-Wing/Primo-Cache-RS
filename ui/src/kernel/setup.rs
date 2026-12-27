use super::*;
use std::{os::windows::process::CommandExt, process::Command};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

pub(super) fn run(action: &str, request: &str) -> Result<(), String> {
    let mut path = [0; 260];
    let size = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    if size == 0 || size >= path.len() {
        return Err("无法定位 Windows 系统目录".into());
    }
    let system = PathBuf::from(String::from_utf16_lossy(&path[..size]));
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let package = exe.parent().unwrap();
    if action == "install" && !package.join("primocche-test.sys").is_file() {
        return Err("缺少本地测试驱动，请使用 tools/dist.ps1 构建的完整目录".into());
    }
    let output = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"))
        .current_dir(&system)
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("../../../driver/setup.ps1"),
        ])
        .env("PRIMO_PACKAGE", package)
        .env(
            "PRIMO_SERVICE_HASH",
            option_env!("PRIMO_TEST_SERVICE").unwrap_or_default(),
        )
        .env(
            "PRIMO_DRIVER_HASH",
            option_env!("PRIMO_TEST_SYS").unwrap_or_default(),
        )
        .env("PRIMO_ACTION", action)
        .env("PRIMO_REQUEST", request)
        .output()
        .map_err(|e| format!("无法运行服务管理程序  {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "操作失败  {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}
