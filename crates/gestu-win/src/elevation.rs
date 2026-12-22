use std::path::Path;

use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, w};

pub use crate::single_instance::ELEVATED_HANDOVER_ARG;

pub fn is_user_admin() -> bool {
    unsafe { IsUserAnAdmin().as_bool() }
}

fn quote_win32_arg(arg: &str) -> String {
    if !arg.is_empty()
        && !arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '"'))
    {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Builds the `ShellExecuteW` parameter string for an elevated relaunch, preserving existing
/// startup flags (such as `--debug-server`), dropping `--minimized` so the newly elevated
/// window opens visibly, and appending [`ELEVATED_HANDOVER_ARG`] once.
pub(crate) fn build_relaunch_parameters<I, S>(current_args: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut parts: Vec<String> = Vec::new();
    for arg in current_args {
        let s = arg.as_ref();
        if s == ELEVATED_HANDOVER_ARG || s == "--minimized" {
            continue;
        }
        parts.push(quote_win32_arg(s));
    }
    parts.push(ELEVATED_HANDOVER_ARG.to_string());
    parts.join(" ")
}

pub fn relaunch_elevated(exe_path: &Path) -> Result<(), String> {
    let params = build_relaunch_parameters(std::env::args().skip(1));
    let hfile = HSTRING::from(exe_path.as_os_str());
    let hparams = HSTRING::from(params);
    let hinst = unsafe { ShellExecuteW(None, w!("runas"), &hfile, &hparams, None, SW_SHOWNORMAL) };
    if (hinst.0 as isize) <= 32 {
        Err("UAC elevation was cancelled or failed".to_string())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relaunch_parameters_append_handover_flag_and_preserve_args() {
        assert_eq!(
            build_relaunch_parameters(std::iter::empty::<&str>()),
            ELEVATED_HANDOVER_ARG
        );
        assert_eq!(
            build_relaunch_parameters(["--debug-server", "--minimized"]),
            format!("--debug-server {ELEVATED_HANDOVER_ARG}")
        );
        assert_eq!(
            build_relaunch_parameters([ELEVATED_HANDOVER_ARG, "--debug-server"]),
            format!("--debug-server {ELEVATED_HANDOVER_ARG}")
        );
        assert_eq!(
            build_relaunch_parameters(["--profile", r#"C:\My Data\foo\"#]),
            format!(r#"--profile "C:\My Data\foo\\" {ELEVATED_HANDOVER_ARG}"#)
        );
    }
}
