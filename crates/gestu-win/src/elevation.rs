use std::path::Path;

use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, w};

pub fn is_user_admin() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}

pub fn relaunch_elevated(exe_path: &Path) -> Result<(), String> {
    let hfile = HSTRING::from(exe_path.as_os_str());
    let hinst = unsafe { ShellExecuteW(None, w!("runas"), &hfile, None, None, SW_SHOWNORMAL) };
    if (hinst.0 as isize) <= 32 {
        Err("UAC elevation was cancelled or failed".to_string())
    } else {
        Ok(())
    }
}
