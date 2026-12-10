//! Best-effort DACL tightening for local token files (S23 audit, Major).
//!
//! `debug.port` / `webhook.port` / `mobile.port` are written with the
//! parent directory's default inherited ACLs, under which any
//! same-user process — including low-integrity sandboxed helpers —
//! can read the bearer token or the live pairing code. Tightening the
//! file's ACL to the current user only removes those broad inherited
//! ACEs (`BUILTIN\Users`, `NT AUTHORITY\Authenticated Users`, …).
//!
//! Limit: this is defense-in-depth, not isolation. A same-user
//! process running as ADMIN (or the file owner, who can always
//! rewrite the DACL) can still read the file or undo the tightening.
//! It stops casual/low-integrity same-user readers, nothing more.

use std::path::Path;

/// Best-effort: restrict `path` to the current user only, via
/// `icacls <path> /inheritance:r /grant:r <USERNAME>:F`.
///
/// Threat addressed: same-user / low-integrity readers inheriting
/// broad DACL entries on freshly written token files (see module
/// docs). This is defense-in-depth, not isolation — same-user ADMIN
/// processes and the file owner can still read or re-ACL the file.
///
/// Never fails the caller: on missing `USERNAME`, spawn error, or a
/// non-zero `icacls` exit this logs a `warn!` with the path only
/// (never file contents) and returns.
pub fn tighten_private_file_acl(path: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        /// Matches the spawn pattern used elsewhere in this crate
        /// (tray / tts / stt): no console window for helper processes.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let username = match std::env::var("USERNAME") {
            Ok(u) if !u.trim().is_empty() => u,
            _ => {
                tracing::warn!(
                    path = %path.display(),
                    "file ACL tightening skipped: USERNAME env var missing or empty"
                );
                return;
            }
        };

        let grant = format!("{username}:F");
        let status = Command::new("icacls")
            .arg(path)
            .arg("/inheritance:r")
            .arg("/grant:r")
            .arg(&grant)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();

        match status {
            Ok(s) if s.success() => {}
            Ok(s) => {
                tracing::warn!(
                    path = %path.display(),
                    status = %s,
                    "file ACL tightening failed: icacls exited non-zero"
                );
            }
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "file ACL tightening failed: could not spawn icacls"
                );
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;

    use super::tighten_private_file_acl;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn run_icacls(args: &[&std::ffi::OsStr], what: &str) -> std::process::Output {
        match Command::new("icacls")
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            Ok(out) => {
                assert!(
                    out.status.success(),
                    "icacls {what} must succeed (status {}), stderr: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr)
                );
                out
            }
            Err(e) => {
                // SKIPPED marker, not a silent pass: icacls ships with
                // Windows, so its absence is treated as a failure of
                // the test environment.
                eprintln!("SKIPPED: icacls unavailable in test environment: {e}");
                panic!("icacls unavailable in test environment: {e}");
            }
        }
    }

    /// Temp file inside a subdir carrying an inherited
    /// `BUILTIN\Users` ACE, so the test proves tightening actually
    /// *removes* a broad ACE (a plain `%TEMP%` file may already have
    /// no Users/Authenticated Users ACE, which would pass vacuously).
    fn temp_file_with_inherited_users_ace(contents: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "gestu_file_acl_test_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        run_icacls(
            &[
                dir.as_os_str(),
                std::ffi::OsStr::new("/grant:r"),
                std::ffi::OsStr::new(r"BUILTIN\Users:(OI)(CI)R"),
            ],
            "granting BUILTIN\\Users on temp dir",
        );
        let path = dir.join("token.port");
        std::fs::write(&path, contents).expect("write temp token file");
        (dir, path)
    }

    fn icacls_output(path: &std::path::Path) -> String {
        let out = run_icacls(&[path.as_os_str()], "query");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn tighten_private_file_acl_keeps_owner_read_and_drops_broad_aces() {
        let contents = "PORT=12345\nTOKEN=test-token-not-real\n";
        let (dir, path) = temp_file_with_inherited_users_ace(contents);
        // Capture pre-state for the --nocapture evidence log, and
        // require the broad ACE to actually be present beforehand —
        // otherwise the "drops broad ACEs" assertion below would be
        // vacuous on this machine.
        let before = icacls_output(&path);
        eprintln!("--- icacls BEFORE tighten ---\n{before}");
        assert!(
            before.to_ascii_lowercase().contains(r"builtin\users"),
            "precondition: inherited BUILTIN\\Users ACE must exist before tightening\nfull output:\n{before}"
        );

        tighten_private_file_acl(&path);

        // (a) Still readable by the owner with identical contents.
        let read_back = std::fs::read_to_string(&path).expect("owner can still read file");
        assert_eq!(read_back, contents);

        // (b) No inherited ACEs for Users / Authenticated Users remain.
        // Principal-scoped substrings are checked against the whole
        // output: the leading path (`C:\Users\...`) contains neither
        // `builtin\users` nor `authenticated users`, so no false hit.
        let out = icacls_output(&path);
        eprintln!("--- icacls AFTER tighten ---\n{out}");
        let lowered = out.to_ascii_lowercase();
        assert!(
            !lowered.contains("authenticated users"),
            "Authenticated Users ACE must be gone\nfull output:\n{out}"
        );
        assert!(
            !lowered.contains(r"builtin\users"),
            "BUILTIN\\Users ACE must be gone\nfull output:\n{out}"
        );
        assert!(
            !lowered.contains("(i)"),
            "no inherited ACEs must remain\nfull output:\n{out}"
        );
        if let Ok(username) = std::env::var("USERNAME") {
            assert!(
                lowered.contains(&username.to_ascii_lowercase()),
                "current user ACE must be present\nfull output:\n{out}"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tighten_private_file_acl_missing_file_does_not_panic() {
        let path = std::env::temp_dir().join(format!(
            "gestu_file_acl_missing_{}.tmp",
            uuid::Uuid::new_v4().simple()
        ));
        assert!(!path.exists());
        // Best-effort hardening: icacls will fail, helper must swallow it.
        tighten_private_file_acl(&path);
    }
}
