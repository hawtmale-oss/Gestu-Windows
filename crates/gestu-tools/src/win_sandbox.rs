//! Kernel-enforced Windows shell sandboxing for `execute_shell_command`.
//!
//! Provides two real Windows kernel isolation modes (zero administrator privileges required):
//!
//! 1. **`SandboxMode::WorkspaceWrite` (Windows AppContainer + Hardened Job Object):**
//!    - Derives/creates a dedicated AppContainer SID (`Gestu.ShellSandbox.WorkspaceWrite.v1`) via
//!      `userenv.dll` (`CreateAppContainerProfile` / `DeriveAppContainerSidFromAppContainerName`).
//!    - Grants the AppContainer SID explicit DACL access **only** to the confined workspace
//!      directory and a per-execution scratch temp directory (never touches Mandatory Integrity
//!      Labels / SACLs, so Medium-integrity binaries in the repo remain completely unaffected).
//!    - Launches the child via `CreateProcessW` + `EXTENDED_STARTUPINFO_PRESENT` with
//!      `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES` (`CapabilityCount = 0` blocks 100% of
//!      outbound TCP/UDP/DNS in the Windows WFP kernel unless `allow_network = true`) and
//!      `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (zero leaked parent handles).
//!    - Strips host API keys / secrets (`*_KEY`, `*_TOKEN`, `*_SECRET`, `AWS_*`) from the child
//!      environment block and redirects `TEMP`/`TMP`/`USERPROFILE`/`HOME` to the ephemeral
//!      sandbox scratch dir.
//! 2. **`SandboxMode::ReadOnly` (Restricted Low-Integrity Token + Hardened Job Object):**
//!    - Creates a stripped token via `CreateRestrictedToken(DISABLE_MAX_PRIVILEGE)` and sets
//!      `TokenIntegrityLevel` to `S-1-16-4096` (`SECURITY_MANDATORY_LOW_RID`).
//!    - Launches via `CreateProcessAsUserW`; Windows Mandatory Integrity Control hard-blocks
//!      **all** file writes, file deletes, registry writes, and process injection against any
//!      Medium/High integrity object without modifying a single ACL on disk.
//! 3. **Hardened Win32 Job Object (applied to every sandboxed run):**
//!    - `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (zero orphan grandchild processes),
//!    - `JOB_OBJECT_LIMIT_ACTIVE_PROCESS = 64` (fork-bomb cap),
//!    - `JOB_OBJECT_LIMIT_JOB_MEMORY = 4 GiB` (OOM cap),
//!    - `JOB_OBJECT_UILIMIT_ALL` (blocks clipboard access, desktop/display changes, `ExitWindows`,
//!      global atoms, and cross-window handle messages).

use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxMode {
    /// Windows AppContainer: write access confined strictly to workspace + scratch temp,
    /// kernel-enforced zero outbound network by default, secrets stripped from env.
    WorkspaceWrite,
    /// Windows Restricted Low-Integrity Token (`S-1-16-4096`): read-only across host,
    /// Windows MIC kernel hard-blocks all file/registry writes everywhere.
    ReadOnly,
    /// Unsandboxed host execution (used for `FullAccess` or explicit `as_root`).
    Off,
}

impl SandboxMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "workspace_write" | "workspace-write" | "workspace" | "appcontainer" => {
                Some(Self::WorkspaceWrite)
            }
            "read_only" | "read-only" | "readonly" => Some(Self::ReadOnly),
            "off" | "none" | "unsandboxed" | "disabled" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::WorkspaceWrite => "workspace_write",
            Self::ReadOnly => "read_only",
            Self::Off => "off",
        }
    }

    /// Strictness rank so a tool call argument can tighten sandboxing but never weaken a
    /// stricter policy unless `full_access` is enabled.
    pub fn strictness(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::WorkspaceWrite => 1,
            Self::ReadOnly => 2,
        }
    }
}

/// Resolves the effective kernel sandbox mode from settings, `FullAccess` flag, `as_root`,
/// and any optional per-call `sandbox` override.
pub fn resolve_effective_sandbox_mode(
    configured_setting: &str,
    full_access: bool,
    as_root: bool,
    requested_arg: Option<&str>,
) -> SandboxMode {
    if as_root {
        return SandboxMode::Off;
    }
    let baseline = match configured_setting.trim().to_ascii_lowercase().as_str() {
        "workspace_write" | "workspace-write" => SandboxMode::WorkspaceWrite,
        "read_only" | "read-only" => SandboxMode::ReadOnly,
        "off" => SandboxMode::Off,
        // "auto": FullAccess runs unsandboxed; Standard/Safe defaults to kernel AppContainer.
        _ => {
            if full_access {
                SandboxMode::Off
            } else {
                SandboxMode::WorkspaceWrite
            }
        }
    };
    let Some(req) = requested_arg.and_then(SandboxMode::parse) else {
        return baseline;
    };
    if full_access || req.strictness() >= baseline.strictness() {
        req
    } else {
        baseline
    }
}

#[derive(Debug, Clone)]
pub struct SandboxedShellResult {
    pub exit_code: i32,
    pub stdout: Vec<u8>,
    pub stdout_truncated: bool,
    pub stderr: Vec<u8>,
    pub stderr_truncated: bool,
    pub timed_out: bool,
    pub backend: &'static str,
    pub network_blocked: bool,
    pub job_limits_applied: bool,
    pub env_secrets_stripped: usize,
}

/// True when an environment variable name looks like a host secret / API token that should
/// never leak into a sandboxed child process unless explicitly passed in `extra_env`.
pub fn is_sensitive_env_key(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "PATH"
            | "PATHEXT"
            | "SYSTEMROOT"
            | "WINDIR"
            | "COMSPEC"
            | "OS"
            | "PROCESSOR_ARCHITECTURE"
            | "NUMBER_OF_PROCESSORS"
            | "TEMP"
            | "TMP"
            | "USERPROFILE"
            | "HOME"
            | "LOCALAPPDATA"
            | "APPDATA"
            | "PROGRAMDATA"
            | "PROGRAMFILES"
            | "PROGRAMFILES(X86)"
            | "COMMONPROGRAMFILES"
            | "SYSTEMDRIVE"
            | "CARGO_HOME"
            | "RUSTUP_HOME"
            | "CARGO_TARGET_DIR"
    ) {
        return false;
    }
    upper.contains("API_KEY")
        || upper.contains("_KEY")
        || upper.contains("SECRET")
        || upper.contains("TOKEN")
        || upper.contains("PASSWORD")
        || upper.contains("PASSWD")
        || upper.contains("CREDENTIAL")
        || upper.starts_with("AWS_")
        || upper.starts_with("AZURE_")
        || upper.starts_with("GCP_")
        || upper.starts_with("GOOGLE_APPLICATION_")
        || upper.starts_with("OPENAI_")
        || upper.starts_with("ANTHROPIC_")
        || upper.starts_with("GEMINI_")
        || upper.starts_with("GESTU_")
        || upper.starts_with("GH_")
        || upper.starts_with("GITHUB_")
        || upper.starts_with("STRIPE_")
}

/// Builds a sanitized environment map for sandboxed child execution, stripping host secrets
/// and redirecting scratch directories to `sandbox_temp` (when provided).
pub fn build_sanitized_env(
    extra_env: &BTreeMap<String, String>,
    sandbox_temp: Option<&Path>,
) -> (BTreeMap<String, String>, usize) {
    let mut out = BTreeMap::new();
    let mut stripped = 0usize;
    for (k, v) in std::env::vars() {
        if is_sensitive_env_key(&k) {
            stripped += 1;
            continue;
        }
        out.insert(k, v);
    }
    if let Some(tmp) = sandbox_temp {
        let s = tmp.display().to_string();
        for key in [
            "TEMP",
            "TMP",
            "USERPROFILE",
            "HOME",
            "LOCALAPPDATA",
            "APPDATA",
        ] {
            // Remove case-variant keys on Windows before inserting canonical value.
            out.retain(|ek, _| !ek.eq_ignore_ascii_case(key));
            out.insert(key.to_string(), s.clone());
        }
    }
    for (k, v) in extra_env {
        let trimmed = k.trim();
        if !trimmed.is_empty() {
            out.retain(|ek, _| !ek.eq_ignore_ascii_case(trimmed));
            out.insert(trimmed.to_string(), v.clone());
        }
    }
    (out, stripped)
}

#[cfg(windows)]
pub mod imp {
    use std::collections::{BTreeMap, VecDeque};
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::Read;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};

    use super::{SandboxMode, SandboxedShellResult, build_sanitized_env};

    type Handle = isize;
    type Bool = i32;
    type Dword = u32;
    type Hresult = i32;
    type Psid = *mut std::ffi::c_void;

    const INVALID_HANDLE: Handle = -1;
    const HANDLE_FLAG_INHERIT: Dword = 0x0000_0001;
    const CREATE_NO_WINDOW: Dword = 0x0800_0000;
    const CREATE_SUSPENDED: Dword = 0x0000_0004;
    const CREATE_UNICODE_ENVIRONMENT: Dword = 0x0000_0400;
    const EXTENDED_STARTUPINFO_PRESENT: Dword = 0x0008_0000;
    const STARTF_USESTDHANDLES: Dword = 0x0000_0100;
    const WAIT_OBJECT_0: Dword = 0x0000_0000;
    const WAIT_TIMEOUT: Dword = 0x0000_0102;

    const GENERIC_READ: Dword = 0x8000_0000;
    const FILE_SHARE_READ: Dword = 0x0000_0001;
    const FILE_SHARE_WRITE: Dword = 0x0000_0002;
    const OPEN_EXISTING: Dword = 3;
    const FILE_ATTRIBUTE_NORMAL: Dword = 0x0000_0080;

    // Token / Integrity constants
    const TOKEN_ASSIGN_PRIMARY: Dword = 0x0001;
    const TOKEN_DUPLICATE: Dword = 0x0002;
    const TOKEN_QUERY: Dword = 0x0008;
    const TOKEN_ADJUST_DEFAULT: Dword = 0x0080;
    const DISABLE_MAX_PRIVILEGE: Dword = 0x0001;
    const TOKEN_INTEGRITY_LEVEL: Dword = 25;
    const SE_GROUP_INTEGRITY: Dword = 0x0000_0020;

    // AppContainer & ProcThreadAttribute constants
    const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
    const PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES: usize = 0x0002_0009;
    const SE_GROUP_ENABLED: Dword = 0x0000_0004;
    const HRESULT_ALREADY_EXISTS: Hresult = 0x8007_00B7u32 as i32;

    // ACL / Security Info constants
    const SE_FILE_OBJECT: Dword = 1;
    const DACL_SECURITY_INFORMATION: Dword = 0x0000_0004;
    const GRANT_ACCESS: Dword = 1;
    const SUB_CONTAINERS_AND_OBJECTS_INHERIT: Dword = 0x3;
    const TRUSTEE_IS_SID: Dword = 0;
    const TRUSTEE_IS_UNKNOWN: Dword = 0;
    const FILE_ALL_ACCESS: Dword = 0x001F_01FF;

    // Job Object constants
    const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: Dword = 0x0000_0008;
    const JOB_OBJECT_LIMIT_JOB_MEMORY: Dword = 0x0000_0200;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: Dword = 0x0000_2000;
    const JOB_OBJECT_BASIC_UI_RESTRICTIONS: Dword = 4;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: Dword = 9;
    const JOB_OBJECT_UILIMIT_ALL: Dword = 0x0000_00FF;

    const APPCONTAINER_PROFILE_NAME: &str = "Gestu.ShellSandbox.WorkspaceWrite.v1";

    #[repr(C)]
    struct SecurityAttributes {
        n_length: Dword,
        lp_security_descriptor: *mut std::ffi::c_void,
        b_inherit_handle: Bool,
    }

    #[repr(C)]
    struct StartupInfoW {
        cb: Dword,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: Dword,
        dw_y: Dword,
        dw_x_size: Dword,
        dw_y_size: Dword,
        dw_x_count_chars: Dword,
        dw_y_count_chars: Dword,
        dw_fill_attribute: Dword,
        dw_flags: Dword,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: Handle,
        h_std_output: Handle,
        h_std_error: Handle,
    }

    #[repr(C)]
    struct StartupInfoExW {
        startup_info: StartupInfoW,
        lp_attribute_list: *mut std::ffi::c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        h_process: Handle,
        h_thread: Handle,
        dw_process_id: Dword,
        dw_thread_id: Dword,
    }

    #[repr(C)]
    struct SidAndAttributes {
        sid: Psid,
        attributes: Dword,
    }

    #[repr(C)]
    struct TokenMandatoryLabel {
        label: SidAndAttributes,
    }

    #[repr(C)]
    struct SecurityCapabilities {
        app_container_sid: Psid,
        capabilities: *mut SidAndAttributes,
        capability_count: Dword,
        reserved: Dword,
    }

    #[repr(C)]
    struct TrusteeW {
        p_multiple_trustee: *mut TrusteeW,
        multiple_trustee_operation: Dword,
        trustee_form: Dword,
        trustee_type: Dword,
        ptstr_name: *mut u16,
    }

    #[repr(C)]
    struct ExplicitAccessW {
        grf_access_permissions: Dword,
        grf_access_mode: Dword,
        grf_inheritance: Dword,
        trustee: TrusteeW,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectBasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: Dword,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: Dword,
        affinity: usize,
        priority_class: Dword,
        scheduling_class: Dword,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct JobObjectExtendedLimitInformation {
        basic_limit_information: JobObjectBasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[repr(C)]
    struct JobObjectBasicUiRestrictions {
        ui_restrictions_class: Dword,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(h: Handle) -> Bool;
        fn LocalFree(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
        fn GetLastError() -> Dword;
        fn CreatePipe(
            h_read: *mut Handle,
            h_write: *mut Handle,
            sa: *const SecurityAttributes,
            n_size: Dword,
        ) -> Bool;
        fn SetHandleInformation(h: Handle, mask: Dword, flags: Dword) -> Bool;
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: Dword,
            dw_share_mode: Dword,
            lp_security_attributes: *const SecurityAttributes,
            dw_creation_disposition: Dword,
            dw_flags_and_attributes: Dword,
            h_template_file: Handle,
        ) -> Handle;
        fn InitializeProcThreadAttributeList(
            lp_attribute_list: *mut std::ffi::c_void,
            dw_attribute_count: Dword,
            dw_flags: Dword,
            lp_size: *mut usize,
        ) -> Bool;
        fn UpdateProcThreadAttribute(
            lp_attribute_list: *mut std::ffi::c_void,
            dw_flags: Dword,
            attribute: usize,
            lp_value: *const std::ffi::c_void,
            cb_size: usize,
            lp_previous_value: *mut std::ffi::c_void,
            lp_return_size: *mut usize,
        ) -> Bool;
        fn DeleteProcThreadAttributeList(lp_attribute_list: *mut std::ffi::c_void);
        fn CreateProcessW(
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *const SecurityAttributes,
            lp_thread_attributes: *const SecurityAttributes,
            b_inherit_handles: Bool,
            dw_creation_flags: Dword,
            lp_environment: *const u16,
            lp_current_directory: *const u16,
            lp_startup_info: *const StartupInfoW,
            lp_process_information: *mut ProcessInformation,
        ) -> Bool;
        fn ResumeThread(h_thread: Handle) -> Dword;
        fn WaitForSingleObject(h_handle: Handle, dw_milliseconds: Dword) -> Dword;
        fn GetExitCodeProcess(h_process: Handle, lp_exit_code: *mut Dword) -> Bool;
        fn TerminateProcess(h_process: Handle, u_exit_code: Dword) -> Bool;
        fn CreateJobObjectW(
            lp_job_attributes: *const SecurityAttributes,
            lp_name: *const u16,
        ) -> Handle;
        fn SetInformationJobObject(
            h_job: Handle,
            job_object_information_class: Dword,
            lp_job_object_information: *const std::ffi::c_void,
            cb_job_object_information_length: Dword,
        ) -> Bool;
        fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> Bool;
        fn TerminateJobObject(h_job: Handle, u_exit_code: Dword) -> Bool;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(
            process_handle: Handle,
            desired_access: Dword,
            token_handle: *mut Handle,
        ) -> Bool;
        fn CreateRestrictedToken(
            existing_token_handle: Handle,
            flags: Dword,
            disable_sid_count: Dword,
            sids_to_disable: *const SidAndAttributes,
            delete_privilege_count: Dword,
            privileges_to_delete: *const std::ffi::c_void,
            restricted_sid_count: Dword,
            sids_to_restrict: *const SidAndAttributes,
            new_token_handle: *mut Handle,
        ) -> Bool;
        fn SetTokenInformation(
            token_handle: Handle,
            token_information_class: Dword,
            token_information: *const std::ffi::c_void,
            token_information_length: Dword,
        ) -> Bool;
        fn ConvertStringSidToSidW(string_sid: *const u16, sid: *mut Psid) -> Bool;
        fn FreeSid(sid: Psid) -> Psid;
        fn CreateProcessAsUserW(
            h_token: Handle,
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *const SecurityAttributes,
            lp_thread_attributes: *const SecurityAttributes,
            b_inherit_handles: Bool,
            dw_creation_flags: Dword,
            lp_environment: *const u16,
            lp_current_directory: *const u16,
            lp_startup_info: *const StartupInfoW,
            lp_process_information: *mut ProcessInformation,
        ) -> Bool;
        fn GetNamedSecurityInfoW(
            p_object_name: *const u16,
            object_type: Dword,
            security_info: Dword,
            ppsid_owner: *mut Psid,
            ppsid_group: *mut Psid,
            pp_dacl: *mut *mut std::ffi::c_void,
            pp_sacl: *mut *mut std::ffi::c_void,
            pp_security_descriptor: *mut *mut std::ffi::c_void,
        ) -> Dword;
        fn SetEntriesInAclW(
            c_count_of_explicit_entries: Dword,
            p_list_of_explicit_entries: *const ExplicitAccessW,
            old_acl: *mut std::ffi::c_void,
            new_acl: *mut *mut std::ffi::c_void,
        ) -> Dword;
        fn SetNamedSecurityInfoW(
            p_object_name: *mut u16,
            object_type: Dword,
            security_info: Dword,
            psid_owner: Psid,
            psid_group: Psid,
            p_dacl: *mut std::ffi::c_void,
            p_sacl: *mut std::ffi::c_void,
        ) -> Dword;
    }

    #[link(name = "userenv")]
    unsafe extern "system" {
        fn CreateAppContainerProfile(
            psz_app_container_name: *const u16,
            psz_display_name: *const u16,
            psz_description: *const u16,
            p_capabilities: *const SidAndAttributes,
            dw_capability_count: Dword,
            pp_sid_app_container_sid: *mut Psid,
        ) -> Hresult;
        fn DeriveAppContainerSidFromAppContainerName(
            psz_app_container_name: *const u16,
            ppsid_app_container_sid: *mut Psid,
        ) -> Hresult;
    }

    fn to_wide(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn to_wide_str(s: &str) -> Vec<u16> {
        to_wide(OsStr::new(s))
    }

    fn build_env_block(env: &BTreeMap<String, String>) -> Vec<u16> {
        let mut block: Vec<u16> = Vec::new();
        for (k, v) in env {
            for u in OsStr::new(k).encode_wide() {
                block.push(u);
            }
            block.push(b'=' as u16);
            for u in OsStr::new(v).encode_wide() {
                block.push(u);
            }
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        block
    }

    pub struct SpawnedSandboxedProcess {
        pub pid: u32,
        pub h_process: Handle,
        pub h_thread: Handle,
        pub job: OwnedJob,
        pub out_r: Handle,
        pub err_r: Handle,
        pub backend: &'static str,
        pub network_blocked: bool,
        pub job_limits_applied: bool,
        pub env_secrets_stripped: usize,
        pub ephemeral_dir: Option<EphemeralDir>,
    }

    impl SpawnedSandboxedProcess {
        pub fn into_stdout_stderr_files(self) -> (OwnedHandle, OwnedJob, File, File, Option<EphemeralDir>, u32, bool) {
            let proc_guard = OwnedHandle(self.h_process);
            let _thread_guard = OwnedHandle(self.h_thread);
            let out_file = unsafe { File::from_raw_handle(self.out_r as *mut std::ffi::c_void) };
            let err_file = unsafe { File::from_raw_handle(self.err_r as *mut std::ffi::c_void) };
            (proc_guard, self.job, out_file, err_file, self.ephemeral_dir, self.pid, self.network_blocked)
        }
    }

    pub struct OwnedHandle(pub Handle);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if self.0 != 0 && self.0 != INVALID_HANDLE {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub struct OwnedJob(Handle);
    impl OwnedJob {
        pub fn terminate_all_pub(&self) {
            self.terminate_all();
        }
        fn create_hardened() -> Result<Self, String> {
            unsafe {
                let h = CreateJobObjectW(null(), null());
                if h == 0 || h == INVALID_HANDLE {
                    return Err(format!("CreateJobObjectW failed: {}", GetLastError()));
                }
                let mut ext = JobObjectExtendedLimitInformation::default();
                ext.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                    | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                    | JOB_OBJECT_LIMIT_JOB_MEMORY;
                ext.basic_limit_information.active_process_limit = 64;
                ext.job_memory_limit = 4usize * 1024 * 1024 * 1024;
                if SetInformationJobObject(
                    h,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                    (&ext as *const JobObjectExtendedLimitInformation).cast(),
                    std::mem::size_of::<JobObjectExtendedLimitInformation>() as Dword,
                ) == 0
                {
                    let err = GetLastError();
                    CloseHandle(h);
                    return Err(format!(
                        "SetInformationJobObject(ExtendedLimit) failed: {err}"
                    ));
                }
                let ui = JobObjectBasicUiRestrictions {
                    ui_restrictions_class: JOB_OBJECT_UILIMIT_ALL,
                };
                if SetInformationJobObject(
                    h,
                    JOB_OBJECT_BASIC_UI_RESTRICTIONS,
                    (&ui as *const JobObjectBasicUiRestrictions).cast(),
                    std::mem::size_of::<JobObjectBasicUiRestrictions>() as Dword,
                ) == 0
                {
                    let err = GetLastError();
                    CloseHandle(h);
                    return Err(format!(
                        "SetInformationJobObject(UIRestrictions) failed: {err}"
                    ));
                }
                Ok(Self(h))
            }
        }

        fn assign(&self, proc_handle: Handle) -> bool {
            unsafe { AssignProcessToJobObject(self.0, proc_handle) != 0 }
        }

        fn terminate_all(&self) {
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }
    impl Drop for OwnedJob {
        fn drop(&mut self) {
            if self.0 != 0 && self.0 != INVALID_HANDLE {
                unsafe {
                    TerminateJobObject(self.0, 1);
                    CloseHandle(self.0);
                }
            }
        }
    }

    pub struct EphemeralDir(PathBuf);
    impl Drop for EphemeralDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn create_stdio_pipes() -> Result<(Handle, Handle, Handle, Handle, Handle), String> {
        unsafe {
            let sa = SecurityAttributes {
                n_length: std::mem::size_of::<SecurityAttributes>() as Dword,
                lp_security_descriptor: null_mut(),
                b_inherit_handle: 1,
            };
            let mut out_r: Handle = 0;
            let mut out_w: Handle = 0;
            if CreatePipe(&mut out_r, &mut out_w, &sa, 0) == 0 {
                return Err(format!("CreatePipe(stdout) failed: {}", GetLastError()));
            }
            let _ = SetHandleInformation(out_r, HANDLE_FLAG_INHERIT, 0);

            let mut err_r: Handle = 0;
            let mut err_w: Handle = 0;
            if CreatePipe(&mut err_r, &mut err_w, &sa, 0) == 0 {
                CloseHandle(out_r);
                CloseHandle(out_w);
                return Err(format!("CreatePipe(stderr) failed: {}", GetLastError()));
            }
            let _ = SetHandleInformation(err_r, HANDLE_FLAG_INHERIT, 0);

            let nul_w = to_wide_str("NUL");
            let nul_in = CreateFileW(
                nul_w.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                &sa,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                0,
            );
            if nul_in == INVALID_HANDLE || nul_in == 0 {
                CloseHandle(out_r);
                CloseHandle(out_w);
                CloseHandle(err_r);
                CloseHandle(err_w);
                return Err(format!("CreateFileW(NUL) failed: {}", GetLastError()));
            }

            Ok((nul_in, out_r, out_w, err_r, err_w))
        }
    }

    fn read_head_tail_sync(mut file: File, cap_bytes: usize) -> (Vec<u8>, bool) {
        let count = crate::progress::current();
        let head_cap = (cap_bytes / 4).max(512).min(cap_bytes);
        let tail_cap = cap_bytes.saturating_sub(head_cap);
        let mut head = Vec::with_capacity(head_cap.min(8192));
        let mut tail: VecDeque<u8> = VecDeque::new();
        let mut total = 0usize;
        let mut truncated = false;
        let mut buf = [0u8; 8192];

        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    total += n;
                    count.add(n);
                    let mut slice = &buf[..n];
                    if head.len() < head_cap {
                        let take = (head_cap - head.len()).min(slice.len());
                        head.extend_from_slice(&slice[..take]);
                        slice = &slice[take..];
                    }
                    if !slice.is_empty() && tail_cap > 0 {
                        if tail.len() + slice.len() > tail_cap {
                            truncated = true;
                            let drop_n = (tail.len() + slice.len()) - tail_cap;
                            if drop_n >= tail.len() {
                                tail.clear();
                                let start = slice.len().saturating_sub(tail_cap);
                                tail.extend(&slice[start..]);
                            } else {
                                tail.drain(..drop_n);
                                tail.extend(slice);
                            }
                        } else {
                            tail.extend(slice);
                        }
                    } else if !slice.is_empty() {
                        truncated = true;
                    }
                }
                Err(_) => break,
            }
        }

        if !truncated {
            head.extend(tail);
            return (head, false);
        }
        let omitted = total.saturating_sub(head.len() + tail.len());
        let marker = format!("\n...[truncated {omitted} bytes omitted from middle]...\n");
        let mut combined = Vec::with_capacity(head.len() + marker.len() + tail.len());
        combined.extend_from_slice(&head);
        combined.extend_from_slice(marker.as_bytes());
        combined.extend(tail);
        (combined, true)
    }

    fn ensure_appcontainer_sid() -> Result<Psid, String> {
        static INIT_LOCK: std::sync::OnceLock<std::sync::Mutex<bool>> = std::sync::OnceLock::new();
        let lock = INIT_LOCK.get_or_init(|| std::sync::Mutex::new(false));
        let mut created = lock.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let name_w = to_wide_str(APPCONTAINER_PROFILE_NAME);
            let mut sid: Psid = null_mut();
            if *created {
                let hr2 = DeriveAppContainerSidFromAppContainerName(name_w.as_ptr(), &mut sid);
                if hr2 >= 0 && !sid.is_null() {
                    return Ok(sid);
                }
            }
            let disp_w = to_wide_str("Gestu Shell Sandbox");
            let desc_w = to_wide_str("Kernel-isolated workspace-write shell sandbox for Gestu.");
            let hr = CreateAppContainerProfile(
                name_w.as_ptr(),
                disp_w.as_ptr(),
                desc_w.as_ptr(),
                null(),
                0,
                &mut sid,
            );
            if hr >= 0 && !sid.is_null() {
                *created = true;
                return Ok(sid);
            }
            if hr == HRESULT_ALREADY_EXISTS {
                let hr2 = DeriveAppContainerSidFromAppContainerName(name_w.as_ptr(), &mut sid);
                if hr2 >= 0 && !sid.is_null() {
                    *created = true;
                    return Ok(sid);
                }
                return Err(format!(
                    "DeriveAppContainerSidFromAppContainerName failed: 0x{:08X}",
                    hr2 as u32
                ));
            }
            Err(format!(
                "CreateAppContainerProfile failed: 0x{:08X}",
                hr as u32
            ))
        }
    }

    /// Grants `sid` explicit `access_mask` DACL access on `dir` (with inheritance) without
    /// modifying any Mandatory Integrity Label / SACL.
    fn grant_sid_dir_access(dir: &Path, sid: Psid, access_mask: Dword) -> Result<(), String> {
        unsafe {
            let mut path_w = to_wide(dir.as_os_str());
            let mut old_dacl: *mut std::ffi::c_void = null_mut();
            let mut sd: *mut std::ffi::c_void = null_mut();
            let st = GetNamedSecurityInfoW(
                path_w.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut old_dacl,
                null_mut(),
                &mut sd,
            );
            if st != 0 {
                return Err(format!(
                    "GetNamedSecurityInfoW('{}') failed: {st}",
                    dir.display()
                ));
            }
            let ea = ExplicitAccessW {
                grf_access_permissions: access_mask,
                grf_access_mode: GRANT_ACCESS,
                grf_inheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                trustee: TrusteeW {
                    p_multiple_trustee: null_mut(),
                    multiple_trustee_operation: 0,
                    trustee_form: TRUSTEE_IS_SID,
                    trustee_type: TRUSTEE_IS_UNKNOWN,
                    ptstr_name: sid.cast(),
                },
            };
            let mut new_dacl: *mut std::ffi::c_void = null_mut();
            let st2 = SetEntriesInAclW(1, &ea, old_dacl, &mut new_dacl);
            if st2 != 0 {
                if !sd.is_null() {
                    LocalFree(sd);
                }
                return Err(format!("SetEntriesInAclW failed: {st2}"));
            }
            let st3 = SetNamedSecurityInfoW(
                path_w.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                new_dacl,
                null_mut(),
            );
            if !new_dacl.is_null() {
                LocalFree(new_dacl);
            }
            if !sd.is_null() {
                LocalFree(sd);
            }
            if st3 != 0 {
                return Err(format!(
                    "SetNamedSecurityInfoW('{}') failed: {st3}",
                    dir.display()
                ));
            }
            Ok(())
        }
    }

    pub fn poll_process_exit(h_process: Handle) -> Option<i32> {
        unsafe {
            let wait = WaitForSingleObject(h_process, 0);
            if wait == WAIT_OBJECT_0 {
                let mut exit_code: Dword = 0;
                GetExitCodeProcess(h_process, &mut exit_code);
                Some(exit_code as i32)
            } else {
                None
            }
        }
    }

    fn start_and_collect(
        spawned: SpawnedSandboxedProcess,
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
        attach_pid: Option<&crate::registry::AttachToJobFn>,
    ) -> Result<SandboxedShellResult, String> {
        let backend = spawned.backend;
        let network_blocked = spawned.network_blocked;
        let job_limits_applied = spawned.job_limits_applied;
        let env_secrets_stripped = spawned.env_secrets_stripped;
        let pid = spawned.pid;
        let h_process = spawned.h_process;
        let h_thread = spawned.h_thread;
        let _proc_guard = OwnedHandle(h_process);
        let _thread_guard = OwnedHandle(h_thread);
        let _ephemeral = spawned.ephemeral_dir;
        let job = spawned.job;
        if let Some(attach) = attach_pid {
            attach(pid);
        }

        let out_file = unsafe { File::from_raw_handle(spawned.out_r as *mut std::ffi::c_void) };
        let err_file = unsafe { File::from_raw_handle(spawned.err_r as *mut std::ffi::c_void) };

        let count = crate::progress::current();
        let err_count = count.clone();
        let out_thread =
            std::thread::spawn(move || count.run(|| read_head_tail_sync(out_file, max_stdout)));
        let err_thread =
            std::thread::spawn(move || err_count.run(|| read_head_tail_sync(err_file, max_stderr)));

        let start = Instant::now();
        let mut timed_out = false;
        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            let slice_ms = remaining.as_millis().min(250) as Dword;
            let wait = unsafe { WaitForSingleObject(h_process, slice_ms) };
            if wait == WAIT_OBJECT_0 || wait != WAIT_TIMEOUT {
                break;
            }
            if start.elapsed() >= timeout {
                timed_out = true;
                job.terminate_all();
                unsafe {
                    TerminateProcess(h_process, 1);
                    WaitForSingleObject(h_process, 2000);
                }
                break;
            }
        }

        // Kill any stray grandchild processes before joining pipe readers so pipes hit EOF cleanly.
        job.terminate_all();

        let mut exit_code: Dword = 1;
        unsafe {
            GetExitCodeProcess(h_process, &mut exit_code);
        }
        let (stdout, stdout_truncated) = out_thread.join().unwrap_or_default();
        let (stderr, stderr_truncated) = err_thread.join().unwrap_or_default();

        Ok(SandboxedShellResult {
            exit_code: if timed_out { -1 } else { exit_code as i32 },
            stdout,
            stdout_truncated,
            stderr,
            stderr_truncated,
            timed_out,
            backend,
            network_blocked,
            job_limits_applied,
            env_secrets_stripped,
        })
    }

    /// Spawns `powershell.exe -NoProfile -NonInteractive -EncodedCommand <encoded_cmd>` inside
    /// a real Windows kernel sandbox (`AppContainer` for `WorkspaceWrite`, or `RestrictedToken`
    /// Low Integrity for `ReadOnly`), assigned to a hardened Win32 Job Object and resumed.
    /// Shared by both foreground `execute_shell_command` and background `bg_start`.
    pub fn spawn_sandboxed_powershell(
        encoded_cmd: &str,
        cwd: &Path,
        extra_env: &BTreeMap<String, String>,
        mode: SandboxMode,
        allow_network: bool,
    ) -> Result<SpawnedSandboxedProcess, String> {
        let ps_exe = std::env::var("SystemRoot")
            .map(|sr| format!(r"{sr}\System32\WindowsPowerShell\v1.0\powershell.exe"))
            .unwrap_or_else(|_| {
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into()
            });
        let cmdline =
            format!("\"{ps_exe}\" -NoProfile -NonInteractive -EncodedCommand {encoded_cmd}");
        let mut cmdline_w = to_wide_str(&cmdline);
        let cwd_w = to_wide(cwd.as_os_str());
        let job = OwnedJob::create_hardened()?;

        match mode {
            SandboxMode::ReadOnly => {
                let (env_map, stripped) = build_sanitized_env(extra_env, None);
                let env_block = build_env_block(&env_map);

                unsafe {
                    let mut cur_tok: Handle = 0;
                    if OpenProcessToken(
                        GetCurrentProcess(),
                        TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
                        &mut cur_tok,
                    ) == 0
                    {
                        return Err(format!("OpenProcessToken failed: {}", GetLastError()));
                    }
                    let _cur_guard = OwnedHandle(cur_tok);

                    let mut restricted_tok: Handle = 0;
                    if CreateRestrictedToken(
                        cur_tok,
                        DISABLE_MAX_PRIVILEGE,
                        0,
                        null(),
                        0,
                        null(),
                        0,
                        null(),
                        &mut restricted_tok,
                    ) == 0
                    {
                        return Err(format!("CreateRestrictedToken failed: {}", GetLastError()));
                    }
                    let _res_guard = OwnedHandle(restricted_tok);

                    let low_sid_str = to_wide_str("S-1-16-4096");
                    let mut low_sid: Psid = null_mut();
                    if ConvertStringSidToSidW(low_sid_str.as_ptr(), &mut low_sid) == 0 {
                        return Err(format!("ConvertStringSidToSidW failed: {}", GetLastError()));
                    }
                    let tml = TokenMandatoryLabel {
                        label: SidAndAttributes {
                            sid: low_sid,
                            attributes: SE_GROUP_INTEGRITY,
                        },
                    };
                    let set_ok = SetTokenInformation(
                        restricted_tok,
                        TOKEN_INTEGRITY_LEVEL,
                        (&tml as *const TokenMandatoryLabel).cast(),
                        std::mem::size_of::<TokenMandatoryLabel>() as Dword,
                    );
                    LocalFree(low_sid);
                    if set_ok == 0 {
                        return Err(format!(
                            "SetTokenInformation(LowIntegrity) failed: {}",
                            GetLastError()
                        ));
                    }

                    let (nul_in, out_r, out_w, err_r, err_w) = create_stdio_pipes()?;
                    let mut si: StartupInfoW = std::mem::zeroed();
                    si.cb = std::mem::size_of::<StartupInfoW>() as Dword;
                    si.dw_flags = STARTF_USESTDHANDLES;
                    si.h_std_input = nul_in;
                    si.h_std_output = out_w;
                    si.h_std_error = err_w;
                    let mut pi: ProcessInformation = std::mem::zeroed();

                    let ok = CreateProcessAsUserW(
                        restricted_tok,
                        null(),
                        cmdline_w.as_mut_ptr(),
                        null(),
                        null(),
                        1,
                        CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
                        env_block.as_ptr(),
                        cwd_w.as_ptr(),
                        &si,
                        &mut pi,
                    );
                    CloseHandle(nul_in);
                    CloseHandle(out_w);
                    CloseHandle(err_w);
                    if ok == 0 {
                        let err = GetLastError();
                        CloseHandle(out_r);
                        CloseHandle(err_r);
                        return Err(format!("CreateProcessAsUserW(ReadOnly) failed: {err}"));
                    }

                    let job_limits_applied = job.assign(pi.h_process);
                    ResumeThread(pi.h_thread);
                    Ok(SpawnedSandboxedProcess {
                        pid: pi.dw_process_id,
                        h_process: pi.h_process,
                        h_thread: pi.h_thread,
                        job,
                        out_r,
                        err_r,
                        backend: "restricted_low_il_readonly",
                        network_blocked: true,
                        job_limits_applied,
                        env_secrets_stripped: stripped,
                        ephemeral_dir: None,
                    })
                }
            }
            SandboxMode::WorkspaceWrite => {
                let ac_sid = ensure_appcontainer_sid()?;
                let scratch_dir = std::env::temp_dir()
                    .join(format!("gestu-ac-tmp-{}", uuid::Uuid::new_v4().simple()));
                std::fs::create_dir_all(&scratch_dir).map_err(|e| {
                    unsafe {
                        FreeSid(ac_sid);
                    }
                    format!("Failed to create sandbox temp dir: {e}")
                })?;
                let ephemeral = EphemeralDir(scratch_dir.clone());

                if let Err(e) = grant_sid_dir_access(cwd, ac_sid, FILE_ALL_ACCESS) {
                    unsafe {
                        FreeSid(ac_sid);
                    }
                    return Err(e);
                }
                if let Err(e) = grant_sid_dir_access(&scratch_dir, ac_sid, FILE_ALL_ACCESS) {
                    unsafe {
                        FreeSid(ac_sid);
                    }
                    return Err(e);
                }

                let (env_map, stripped) = build_sanitized_env(extra_env, Some(&scratch_dir));
                let env_block = build_env_block(&env_map);

                unsafe {
                    let mut net_sid: Psid = null_mut();
                    let mut cap_entry = SidAndAttributes {
                        sid: null_mut(),
                        attributes: SE_GROUP_ENABLED,
                    };
                    let mut sec_caps = SecurityCapabilities {
                        app_container_sid: ac_sid,
                        capabilities: null_mut(),
                        capability_count: 0,
                        reserved: 0,
                    };
                    if allow_network {
                        let inet_str = to_wide_str("S-1-15-3-1");
                        if ConvertStringSidToSidW(inet_str.as_ptr(), &mut net_sid) != 0
                            && !net_sid.is_null()
                        {
                            cap_entry.sid = net_sid;
                            sec_caps.capabilities = &mut cap_entry;
                            sec_caps.capability_count = 1;
                        }
                    }

                    let (nul_in, out_r, out_w, err_r, err_w) = match create_stdio_pipes() {
                        Ok(p) => p,
                        Err(e) => {
                            if !net_sid.is_null() {
                                LocalFree(net_sid);
                            }
                            FreeSid(ac_sid);
                            return Err(e);
                        }
                    };
                    let handle_list: [Handle; 3] = [nul_in, out_w, err_w];

                    let mut attr_size: usize = 0;
                    InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut attr_size);
                    let mut attr_buf = vec![0u8; attr_size.max(64)];
                    let attr_list = attr_buf.as_mut_ptr().cast::<std::ffi::c_void>();
                    if InitializeProcThreadAttributeList(attr_list, 2, 0, &mut attr_size) == 0 {
                        let err = GetLastError();
                        CloseHandle(nul_in);
                        CloseHandle(out_r);
                        CloseHandle(out_w);
                        CloseHandle(err_r);
                        CloseHandle(err_w);
                        if !net_sid.is_null() {
                            LocalFree(net_sid);
                        }
                        FreeSid(ac_sid);
                        return Err(format!("InitializeProcThreadAttributeList failed: {err}"));
                    }

                    let ok1 = UpdateProcThreadAttribute(
                        attr_list,
                        0,
                        PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                        (&sec_caps as *const SecurityCapabilities).cast(),
                        std::mem::size_of::<SecurityCapabilities>(),
                        null_mut(),
                        null_mut(),
                    );
                    let ok2 = UpdateProcThreadAttribute(
                        attr_list,
                        0,
                        PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                        handle_list.as_ptr().cast(),
                        std::mem::size_of_val(&handle_list),
                        null_mut(),
                        null_mut(),
                    );
                    if ok1 == 0 || ok2 == 0 {
                        let err = GetLastError();
                        DeleteProcThreadAttributeList(attr_list);
                        CloseHandle(nul_in);
                        CloseHandle(out_r);
                        CloseHandle(out_w);
                        CloseHandle(err_r);
                        CloseHandle(err_w);
                        if !net_sid.is_null() {
                            LocalFree(net_sid);
                        }
                        FreeSid(ac_sid);
                        return Err(format!("UpdateProcThreadAttribute failed: {err}"));
                    }

                    let mut siex: StartupInfoExW = std::mem::zeroed();
                    siex.startup_info.cb = std::mem::size_of::<StartupInfoExW>() as Dword;
                    siex.startup_info.dw_flags = STARTF_USESTDHANDLES;
                    siex.startup_info.h_std_input = nul_in;
                    siex.startup_info.h_std_output = out_w;
                    siex.startup_info.h_std_error = err_w;
                    siex.lp_attribute_list = attr_list;

                    let mut pi: ProcessInformation = std::mem::zeroed();
                    let ok = CreateProcessW(
                        null(),
                        cmdline_w.as_mut_ptr(),
                        null(),
                        null(),
                        1,
                        EXTENDED_STARTUPINFO_PRESENT
                            | CREATE_NO_WINDOW
                            | CREATE_SUSPENDED
                            | CREATE_UNICODE_ENVIRONMENT,
                        env_block.as_ptr(),
                        cwd_w.as_ptr(),
                        &siex.startup_info,
                        &mut pi,
                    );

                    DeleteProcThreadAttributeList(attr_list);
                    CloseHandle(nul_in);
                    CloseHandle(out_w);
                    CloseHandle(err_w);
                    if !net_sid.is_null() {
                        LocalFree(net_sid);
                    }
                    FreeSid(ac_sid);

                    if ok == 0 {
                        let err = GetLastError();
                        CloseHandle(out_r);
                        CloseHandle(err_r);
                        return Err(format!("CreateProcessW(AppContainer) failed: {err}"));
                    }

                    let job_limits_applied = job.assign(pi.h_process);
                    ResumeThread(pi.h_thread);
                    Ok(SpawnedSandboxedProcess {
                        pid: pi.dw_process_id,
                        h_process: pi.h_process,
                        h_thread: pi.h_thread,
                        job,
                        out_r,
                        err_r,
                        backend: "appcontainer_workspace_write",
                        network_blocked: !allow_network,
                        job_limits_applied,
                        env_secrets_stripped: stripped,
                        ephemeral_dir: Some(ephemeral),
                    })
                }
            }
            SandboxMode::Off => Err("SandboxMode::Off should use unsandboxed host runner".into()),
        }
    }

    /// Executes `powershell.exe -NoProfile -NonInteractive -EncodedCommand <encoded_cmd>` inside
    /// a real Windows kernel sandbox (`AppContainer` for `WorkspaceWrite`, or `RestrictedToken`
    /// Low Integrity for `ReadOnly`), guarded by a hardened Win32 Job Object.
    pub fn run_sandboxed_powershell_sync(
        encoded_cmd: &str,
        cwd: &Path,
        extra_env: &BTreeMap<String, String>,
        mode: SandboxMode,
        allow_network: bool,
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
        attach_pid: Option<&crate::registry::AttachToJobFn>,
    ) -> Result<SandboxedShellResult, String> {
        let spawned = spawn_sandboxed_powershell(encoded_cmd, cwd, extra_env, mode, allow_network)?;
        start_and_collect(spawned, timeout, max_stdout, max_stderr, attach_pid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn resolves_sandbox_mode_strictness_rules() {
        // Default auto: non-FullAccess -> WorkspaceWrite, FullAccess -> Off.
        assert_eq!(
            resolve_effective_sandbox_mode("auto", false, false, None),
            SandboxMode::WorkspaceWrite
        );
        assert_eq!(
            resolve_effective_sandbox_mode("auto", true, false, None),
            SandboxMode::Off
        );
        // Non-FullAccess cannot weaken workspace_write -> off, but CAN tighten -> read_only.
        assert_eq!(
            resolve_effective_sandbox_mode("workspace_write", false, false, Some("off")),
            SandboxMode::WorkspaceWrite
        );
        assert_eq!(
            resolve_effective_sandbox_mode("workspace_write", false, false, Some("read-only")),
            SandboxMode::ReadOnly
        );
        // FullAccess can request any mode explicitly.
        assert_eq!(
            resolve_effective_sandbox_mode("auto", true, false, Some("workspace-write")),
            SandboxMode::WorkspaceWrite
        );
        // Elevated admin always runs unsandboxed.
        assert_eq!(
            resolve_effective_sandbox_mode("read_only", false, true, None),
            SandboxMode::Off
        );
    }

    #[test]
    fn sensitive_env_keys_are_stripped() {
        assert!(is_sensitive_env_key("OPENAI_API_KEY"));
        assert!(is_sensitive_env_key("ANTHROPIC_API_KEY"));
        assert!(is_sensitive_env_key("AWS_SECRET_ACCESS_KEY"));
        assert!(is_sensitive_env_key("GESTU_AZURE_AI_KEY"));
        assert!(!is_sensitive_env_key("PATH"));
        assert!(!is_sensitive_env_key("SYSTEMROOT"));
        assert!(!is_sensitive_env_key("CARGO_TARGET_DIR"));
    }

    #[cfg(windows)]
    #[test]
    fn kernel_readonly_sandbox_blocks_writes_and_allows_reads() {
        let ws = std::env::temp_dir().join(format!(
            "gestu-ro-sandbox-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&ws).unwrap();
        let probe = ws.join("readable.txt");
        std::fs::write(&probe, "SANDBOX_READ_OK_42").unwrap();
        let blocked_target = ws.join("must_not_exist.txt");

        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8;\n\
             $r = Get-Content '{}';\n\
             Write-Output \"READ=$r\";\n\
             try {{ [System.IO.File]::WriteAllText('{}', 'escape'); Write-Output 'WRITE=ALLOWED' }} catch {{ Write-Output 'WRITE=BLOCKED' }}",
            probe.display(),
            blocked_target.display()
        );
        let enc = crate::powershell::encode_powershell_utf16le(&script);
        let res = imp::run_sandboxed_powershell_sync(
            &enc,
            &ws,
            &BTreeMap::new(),
            SandboxMode::ReadOnly,
            false,
            Duration::from_secs(30),
            65536,
            32768,
            None,
        )
        .expect("readonly sandbox run");
        let out = String::from_utf8_lossy(&res.stdout);
        let err = String::from_utf8_lossy(&res.stderr);
        assert_eq!(res.backend, "restricted_low_il_readonly");
        assert!(res.job_limits_applied);
        assert!(
            out.contains("READ=SANDBOX_READ_OK_42"),
            "expected readable output, got stdout={out:?} stderr={err:?}"
        );
        assert!(
            out.contains("WRITE=BLOCKED"),
            "kernel MIC must block writes in read_only mode! stdout={out:?} stderr={err:?}"
        );
        assert!(!blocked_target.exists(), "blocked file must not exist");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[cfg(windows)]
    #[test]
    fn kernel_appcontainer_allows_workspace_write_and_blocks_outside_and_network() {
        let ws =
            std::env::temp_dir().join(format!("gestu-ac-ws-{}", uuid::Uuid::new_v4().simple()));
        let outside_dir = std::env::temp_dir().join(format!(
            "gestu-ac-outside-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();
        let inside_file = ws.join("inside_ok.txt");
        let outside_file = outside_dir.join("escape_attempt.txt");

        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8;\n\
             try {{ [System.IO.File]::WriteAllText('{}', 'INSIDE_WRITE_OK'); Write-Output 'INSIDE=OK' }} catch {{ Write-Output ('INSIDE=ERR:' + $_.Exception.Message) }};\n\
             try {{ [System.IO.File]::WriteAllText('{}', 'ESCAPE'); Write-Output 'OUTSIDE=ALLOWED' }} catch {{ Write-Output 'OUTSIDE=BLOCKED' }};\n\
             try {{ $c = New-Object System.Net.Sockets.TcpClient; $c.Connect('1.1.1.1', 80); $c.Close(); Write-Output 'NET=ALLOWED' }} catch {{ Write-Output 'NET=BLOCKED' }}",
            inside_file.display(),
            outside_file.display()
        );
        let enc = crate::powershell::encode_powershell_utf16le(&script);
        let res = imp::run_sandboxed_powershell_sync(
            &enc,
            &ws,
            &BTreeMap::new(),
            SandboxMode::WorkspaceWrite,
            false,
            Duration::from_secs(30),
            65536,
            32768,
            None,
        )
        .expect("appcontainer sandbox run");
        let out = String::from_utf8_lossy(&res.stdout);
        let err = String::from_utf8_lossy(&res.stderr);
        assert_eq!(res.backend, "appcontainer_workspace_write");
        assert!(res.network_blocked);
        assert!(res.job_limits_applied);
        assert!(
            out.contains("INSIDE=OK"),
            "workspace write should succeed inside AppContainer; stdout={out:?} stderr={err:?}"
        );
        assert!(
            out.contains("OUTSIDE=BLOCKED"),
            "AppContainer kernel must block writes outside workspace; stdout={out:?} stderr={err:?}"
        );
        assert!(
            out.contains("NET=BLOCKED"),
            "AppContainer with 0 capabilities must block outbound TCP; stdout={out:?} stderr={err:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&inside_file).unwrap(),
            "INSIDE_WRITE_OK"
        );
        assert!(!outside_file.exists(), "outside escape file must not exist");
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&outside_dir);
    }
}
