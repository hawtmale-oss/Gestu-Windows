//! Persistent, authenticated, native Rust Elevated Desktop Broker
//! (`Gestu.exe --elevated-broker <handshake_path>`).
//!
//! Eliminates Windows UIPI blocks against elevated (High IL) apps such as Task Manager,
//! MSI Afterburner, and HWiNFO64 without spawning PowerShell scripts. Security properties:
//! - Ephemeral 256-bit CSPRNG auth token stored ONLY in an owner-only handshake JSON file,
//!   never passed in process command-line arguments, and securely wiped + deleted immediately
//!   on broker startup (or on client launch error/timeout).
//! - Win32 Named Pipe created with `FILE_FLAG_FIRST_PIPE_INSTANCE`,
//!   `PIPE_REJECT_REMOTE_CLIENTS`, and an explicit protected owner-only DACL granting
//!   `GENERIC_ALL` strictly to the current process token's `TokenUser` SID (zero `Everyone`,
//!   zero other users, zero `AppContainer` access).
//! - Constant-time token verification on every RPC request; invalid tokens are rejected and
//!   disconnected immediately.
//! - `PerMonitorV2` DPI awareness initialized before any coordinate/UIA/window call so
//!   broker geometry matches `Gestu.exe` 1:1 in physical pixels.
//! - Parent-PID watchdog (`OpenProcess(PROCESS_SYNCHRONIZE)` + `WaitForSingleObject(INFINITE)`)
//!   guarantees immediate broker exit if parent `Gestu.exe` exits or crashes (zero orphans).

use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, GENERIC_ALL,
    GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce, GetLengthSid, GetTokenInformation,
    InitializeAcl, InitializeSecurityDescriptor, IsValidSecurityDescriptor, IsValidSid,
    PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
    SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
    TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_TEMPORARY,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, FlushFileBuffers, OPEN_EXISTING,
    SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, INFINITE, OpenProcess, OpenProcessToken, PROCESS_SYNCHRONIZE,
    WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::PCWSTR;

use crate::control::MarkTarget;
use crate::desktop_control::{UiTreeOptions, input, native, target};

pub const BROKER_ARG: &str = "--elevated-broker";
pub const PIPE_PREFIX: &str = r"\\.\pipe\gestu-elev-";

const MAX_RPC_LINE_BYTES: usize = 4 * 1024 * 1024;
const PIPE_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const ELEVATION_BACKOFF: Duration = Duration::from_secs(30);
const SECURITY_DESCRIPTOR_REVISION_1: u32 = 1;

const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
const PIPE_WAIT: u32 = 0x0000_0000;
const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
const ERROR_PIPE_CONNECTED_CODE: u32 = 535;
const SE_ERR_ACCESSDENIED_CODE: isize = 5;
const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

#[link(name = "bcrypt")]
unsafe extern "system" {
    fn BCryptGenRandom(
        h_algorithm: *mut std::ffi::c_void,
        pb_buffer: *mut u8,
        cb_buffer: u32,
        dw_flags: u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateNamedPipeW(
        lp_name: *const u16,
        dw_open_mode: u32,
        dw_pipe_mode: u32,
        n_max_instances: u32,
        n_out_buffer_size: u32,
        n_in_buffer_size: u32,
        n_default_time_out: u32,
        lp_security_attributes: *const SECURITY_ATTRIBUTES,
    ) -> *mut std::ffi::c_void;
    fn ConnectNamedPipe(
        h_named_pipe: *mut std::ffi::c_void,
        lp_overlapped: *mut std::ffi::c_void,
    ) -> i32;
    fn DisconnectNamedPipe(h_named_pipe: *mut std::ffi::c_void) -> i32;
    fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> i32;
    fn ReadFile(
        h_file: *mut std::ffi::c_void,
        lp_buffer: *mut u8,
        n_number_of_bytes_to_read: u32,
        lp_number_of_bytes_read: *mut u32,
        lp_overlapped: *mut std::ffi::c_void,
    ) -> i32;
    fn WriteFile(
        h_file: *mut std::ffi::c_void,
        lp_buffer: *const u8,
        n_number_of_bytes_to_write: u32,
        lp_number_of_bytes_written: *mut u32,
        lp_overlapped: *mut std::ffi::c_void,
    ) -> i32;
}

// ---------------------------------------------------------------------------
// Wire Protocol & Handshake Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrokerHandshake {
    pub pipe_name: String,
    pub token: String,
    pub parent_pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerEnvelope {
    pub token: String,
    pub req: BrokerRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BrokerRequest {
    Ping,
    Click {
        x: Option<i32>,
        y: Option<i32>,
        button: String,
        double: bool,
        modifiers: Option<String>,
        #[serde(default)]
        hold_ms: Option<u64>,
    },
    BgClick {
        hwnd: u64,
        x: i32,
        y: i32,
        button: String,
        clicks: u32,
        #[serde(default)]
        hold_ms: u64,
    },
    BgMove {
        hwnd: u64,
        x: i32,
        y: i32,
    },
    BgTypeText {
        hwnd: u64,
        text: String,
    },
    BgPressKeys {
        hwnd: u64,
        keys: Vec<String>,
    },
    Move {
        x: i32,
        y: i32,
    },
    Drag {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        button: String,
        modifiers: Option<String>,
    },
    Scroll {
        x: Option<i32>,
        y: Option<i32>,
        direction: Option<String>,
        ticks: i32,
    },
    TypeText {
        text: String,
    },
    PressKeys {
        keys: String,
        #[serde(default)]
        hold_ms: u64,
    },
    WindowAction {
        hwnd: u64,
        action: String,
        x: Option<i32>,
        y: Option<i32>,
        width: Option<i32>,
        height: Option<i32>,
        snap: Option<String>,
        monitor_index: Option<usize>,
        #[serde(default)]
        was_hidden_tray: bool,
    },
    UiTree {
        hwnd: u64,
        max_depth: usize,
        max_elements: usize,
        query: Option<String>,
        control_types: Vec<String>,
        interactive_only: bool,
        include_offscreen: bool,
        root_automation_id: Option<String>,
    },
    UiAction {
        hwnd: u64,
        args: Value,
        mark: Option<MarkTarget>,
    },
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrokerResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elevated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl BrokerResponse {
    fn ok_empty() -> Self {
        Self {
            ok: true,
            elevated: Some(target::current_process_elevated()),
            data: None,
            error: None,
        }
    }

    fn ok_data(data: Value) -> Self {
        Self {
            ok: true,
            elevated: Some(target::current_process_elevated()),
            data: Some(data),
            error: None,
        }
    }

    fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            elevated: None,
            data: None,
            error: Some(msg.into()),
        }
    }

    fn err_with_data(msg: impl Into<String>, data: Value) -> Self {
        Self {
            ok: false,
            elevated: None,
            data: Some(data),
            error: Some(msg.into()),
        }
    }
}

// ---------------------------------------------------------------------------
// Crypto & Security Primitives (Token + Owner-Only DACL)
// ---------------------------------------------------------------------------

/// Generates 32 cryptographically random bytes encoded as 64 lowercase hex characters.
pub fn generate_auth_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(format!("BCryptGenRandom failed with NTSTATUS 0x{status:08X}"));
    }
    Ok(hex::encode(bytes))
}

/// Constant-time byte slice equality check for bearer token authentication.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

fn wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Owned Windows `SECURITY_DESCRIPTOR` with a protected DACL granting `GENERIC_ALL`
/// strictly to the current process token's `TokenUser` SID (zero `Everyone`, zero other
/// local users, zero `AppContainer` access).
pub struct OwnerOnlySecurityDescriptor {
    sd: Box<SECURITY_DESCRIPTOR>,
    _acl_buf: Vec<u32>,
    _token_user_buf: Vec<u8>,
}

impl OwnerOnlySecurityDescriptor {
    pub fn for_current_user() -> Result<Self, String> {
        unsafe {
            let mut tok = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok)
                .map_err(|e| format!("OpenProcessToken failed: {e}"))?;

            let mut needed = 0u32;
            let _ = GetTokenInformation(tok, TokenUser, None, 0, &mut needed);
            if needed == 0 {
                let _ = CloseHandle(tok);
                return Err("GetTokenInformation(TokenUser) returned zero length".into());
            }

            let mut token_user_buf = vec![0u8; needed as usize];
            let res = GetTokenInformation(
                tok,
                TokenUser,
                Some(token_user_buf.as_mut_ptr().cast()),
                needed,
                &mut needed,
            );
            let _ = CloseHandle(tok);
            res.map_err(|e| format!("GetTokenInformation(TokenUser) failed: {e}"))?;

            let token_user = &*(token_user_buf.as_ptr() as *const TOKEN_USER);
            let user_sid: PSID = token_user.User.Sid;
            if user_sid.0.is_null() || !IsValidSid(user_sid).as_bool() {
                return Err("Current process TokenUser SID is invalid".into());
            }

            let sid_len = GetLengthSid(user_sid) as usize;
            let acl_bytes = (std::mem::size_of::<ACL>()
                + std::mem::size_of::<ACCESS_ALLOWED_ACE>()
                - std::mem::size_of::<u32>()
                + sid_len
                + 3)
                & !3;
            let mut acl_buf = vec![0u32; acl_bytes / 4];
            let acl_ptr: *mut ACL = acl_buf.as_mut_ptr().cast();

            InitializeAcl(acl_ptr, acl_bytes as u32, ACL_REVISION)
                .map_err(|e| format!("InitializeAcl failed: {e}"))?;
            AddAccessAllowedAce(acl_ptr, ACL_REVISION, GENERIC_ALL.0, user_sid)
                .map_err(|e| format!("AddAccessAllowedAce failed: {e}"))?;

            let mut sd = Box::new(SECURITY_DESCRIPTOR::default());
            let sd_ptr = PSECURITY_DESCRIPTOR((sd.as_mut() as *mut SECURITY_DESCRIPTOR).cast());
            InitializeSecurityDescriptor(sd_ptr, SECURITY_DESCRIPTOR_REVISION_1)
                .map_err(|e| format!("InitializeSecurityDescriptor failed: {e}"))?;
            SetSecurityDescriptorOwner(sd_ptr, Some(user_sid), false)
                .map_err(|e| format!("SetSecurityDescriptorOwner failed: {e}"))?;
            SetSecurityDescriptorDacl(sd_ptr, true, Some(acl_ptr.cast_const()), false)
                .map_err(|e| format!("SetSecurityDescriptorDacl failed: {e}"))?;
            SetSecurityDescriptorControl(sd_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
                .map_err(|e| format!("SetSecurityDescriptorControl failed: {e}"))?;

            if !IsValidSecurityDescriptor(sd_ptr).as_bool() {
                return Err("Constructed owner-only SECURITY_DESCRIPTOR failed validation".into());
            }

            Ok(Self {
                sd,
                _acl_buf: acl_buf,
                _token_user_buf: token_user_buf,
            })
        }
    }

    pub fn security_attributes(&mut self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: (self.sd.as_mut() as *mut SECURITY_DESCRIPTOR).cast(),
            bInheritHandle: false.into(),
        }
    }

    #[cfg(test)]
    fn as_psecurity_descriptor(&self) -> PSECURITY_DESCRIPTOR {
        PSECURITY_DESCRIPTOR((self.sd.as_ref() as *const SECURITY_DESCRIPTOR as *mut SECURITY_DESCRIPTOR).cast())
    }

    #[cfg(test)]
    fn user_sid(&self) -> PSID {
        unsafe { (*(self._token_user_buf.as_ptr() as *const TOKEN_USER)).User.Sid }
    }
}

/// Writes `handshake` JSON to `path` with an explicit owner-only DACL so no other local
/// user or AppContainer can read the ephemeral broker token during startup.
pub fn write_private_handshake_file(path: &Path, handshake: &BrokerHandshake) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating secure broker directory: {e}"))?;
    }
    let payload = serde_json::to_vec(handshake)
        .map_err(|e| format!("Failed serializing broker handshake: {e}"))?;

    let mut sec = OwnerOnlySecurityDescriptor::for_current_user()?;
    let sa = sec.security_attributes();
    let path_w = wide_null(&path.to_string_lossy());
    unsafe {
        let handle = CreateFileW(
            PCWSTR(path_w.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            Some(&sa),
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_TEMPORARY,
            None,
        )
        .map_err(|e| format!("Failed creating private broker handshake file: {e}"))?;

        let mut written_total = 0usize;
        let mut write_err: Option<String> = None;
        while written_total < payload.len() {
            let chunk = &payload[written_total..];
            let to_write = chunk.len().min(u32::MAX as usize) as u32;
            let mut chunk_written = 0u32;
            let ok = WriteFile(
                handle.0,
                chunk.as_ptr(),
                to_write,
                &mut chunk_written,
                std::ptr::null_mut(),
            );
            if ok == 0 {
                write_err = Some(format!(
                    "Failed writing broker handshake file (Win32 error {})",
                    GetLastError().0
                ));
                break;
            }
            if chunk_written == 0 {
                write_err = Some("Short write on broker handshake file".into());
                break;
            }
            written_total += chunk_written as usize;
        }
        let _ = FlushFileBuffers(handle);
        let _ = CloseHandle(handle);

        if let Some(err) = write_err {
            secure_delete_file(path);
            return Err(err);
        }
    }
    Ok(())
}

/// Best-effort zero-overwrite and immediate removal of a handshake file on disk.
pub fn secure_delete_file(path: &Path) {
    if let Ok(meta) = std::fs::metadata(path) {
        let len = (meta.len() as usize).min(64 * 1024);
        if len > 0
            && let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(path)
        {
            let zeros = vec![0u8; len];
            let _ = f.write_all(&zeros);
            let _ = f.flush();
        }
    }
    let _ = std::fs::remove_file(path);
}

/// Reads a `BrokerHandshake` from `path` and IMMEDIATELY wipes + deletes `path` on disk
/// (even if reading or parsing fails, so zero secrets remain on disk).
pub fn read_and_delete_handshake_file(path: &Path) -> Result<BrokerHandshake, String> {
    let raw = std::fs::read(path);
    secure_delete_file(path);

    let bytes = raw.map_err(|e| format!("Failed reading broker handshake file: {e}"))?;
    let handshake: BrokerHandshake = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Invalid broker handshake JSON: {e}"))?;

    if !handshake.pipe_name.starts_with(PIPE_PREFIX) || handshake.pipe_name.len() > 240 {
        return Err("Invalid broker pipe name in handshake".into());
    }
    if handshake.token.len() < 32 || handshake.token.len() > 256 {
        return Err("Invalid broker token length in handshake".into());
    }
    if handshake.parent_pid == 0 {
        return Err("Invalid parent_pid in handshake".into());
    }
    Ok(handshake)
}

// ---------------------------------------------------------------------------
// Pipe I/O Helpers
// ---------------------------------------------------------------------------

struct OwnedHandle(HANDLE);

// Win32 file/pipe handles are kernel object handles valid across threads within the same process
// when access is synchronized (e.g., behind `BROKER_CLIENT` mutex).
unsafe impl Send for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct PipeIo {
    handle: HANDLE,
}

impl Read for PipeIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut read_bytes = 0u32;
        let to_read = buf.len().min(u32::MAX as usize) as u32;
        let ok = unsafe {
            ReadFile(
                self.handle.0,
                buf.as_mut_ptr(),
                to_read,
                &mut read_bytes,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let gle = unsafe { GetLastError().0 };
            if gle == 109 {
                // ERROR_BROKEN_PIPE => clean EOF on Windows named pipes.
                return Ok(0);
            }
            return Err(io::Error::from_raw_os_error(gle as i32));
        }
        Ok(read_bytes as usize)
    }
}

impl Write for PipeIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut written = 0u32;
        let to_write = buf.len().min(u32::MAX as usize) as u32;
        let ok = unsafe {
            WriteFile(
                self.handle.0,
                buf.as_ptr(),
                to_write,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let gle = unsafe { GetLastError().0 };
            return Err(io::Error::from_raw_os_error(gle as i32));
        }
        Ok(written as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        unsafe {
            FlushFileBuffers(self.handle).map_err(|e| io::Error::other(e.to_string()))?;
        }
        Ok(())
    }
}

fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<Option<String>> {
    let mut buf = Vec::with_capacity(256);
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len() + pos > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "RPC line exceeds maximum frame size",
                ));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        let n = available.len();
        if buf.len() + n > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "RPC line exceeds maximum frame size",
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(n);
    }
    if buf.ends_with(b"\r") {
        buf.pop();
    }
    String::from_utf8(buf).map(Some).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid UTF-8 in RPC frame: {e}"),
        )
    })
}

fn write_json_line<W: Write, T: Serialize>(writer: &mut W, value: &T) -> io::Result<()> {
    let mut line = serde_json::to_vec(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    line.push(b'\n');
    writer.write_all(&line)?;
    writer.flush()
}

// ---------------------------------------------------------------------------
// Broker Server Entrypoint & RPC Dispatcher
// ---------------------------------------------------------------------------

fn set_per_monitor_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn spawn_parent_watchdog(parent_pid: u32) {
    let _ = std::thread::Builder::new()
        .name("gestu-broker-parent-watchdog".into())
        .spawn(move || unsafe {
            match OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) {
                Ok(handle) => {
                    let _ = WaitForSingleObject(handle, INFINITE);
                    let _ = CloseHandle(handle);
                    std::process::exit(0);
                }
                Err(_) => {
                    // Parent process already exited; exit immediately so no elevated orphan remains.
                    std::process::exit(0);
                }
            }
        });
}

/// Early entrypoint invoked from `gestu-app/src/main.rs` when launched with
/// `Gestu.exe --elevated-broker <handshake_path>` (before GPUI/SingleInstance/logging init).
pub fn run_broker_from_handshake_path(handshake_path: &Path) -> i32 {
    crate::input_watch::set_in_broker_process(true);
    set_per_monitor_dpi_awareness();

    if handshake_path.as_os_str().is_empty() {
        return 2;
    }
    let handshake = match read_and_delete_handshake_file(handshake_path) {
        Ok(h) => h,
        Err(_) => return 3,
    };

    spawn_parent_watchdog(handshake.parent_pid);

    match run_pipe_server(&handshake.pipe_name, &handshake.token, None) {
        Ok(()) => 0,
        Err(_) => 4,
    }
}

fn broker_bg_result(
    res: Result<crate::background_input::BgInputOutcome, String>,
) -> (BrokerResponse, bool) {
    match res {
        Ok(outcome) => match serde_json::to_value(outcome) {
            Ok(data) => (BrokerResponse::ok_data(data), false),
            Err(e) => (
                BrokerResponse::err(format!("Failed serializing background outcome: {e}")),
                false,
            ),
        },
        Err(e) => (BrokerResponse::err(e), false),
    }
}

fn dispatch_rpc(req: BrokerRequest) -> (BrokerResponse, bool) {
    match req {
        BrokerRequest::Ping => (BrokerResponse::ok_empty(), false),
        BrokerRequest::Shutdown => (BrokerResponse::ok_empty(), true),
        BrokerRequest::Move { x, y } => match input::broker_move(x, y) {
            Ok(()) => (BrokerResponse::ok_empty(), false),
            Err(e) => (BrokerResponse::err(e), false),
        },
        BrokerRequest::Click {
            x,
            y,
            button,
            double,
            modifiers,
            hold_ms,
        } => match input::broker_click_with_hold(
            x,
            y,
            &button,
            double,
            modifiers.as_deref(),
            input::clamp_click_hold_ms(hold_ms.unwrap_or(0)),
        ) {
            Ok(()) => (BrokerResponse::ok_empty(), false),
            Err(e) => (BrokerResponse::err(e), false),
        },
        BrokerRequest::BgClick {
            hwnd,
            x,
            y,
            button,
            clicks,
            hold_ms,
        } => broker_bg_result(crate::background_input::bg_click(
            hwnd,
            x,
            y,
            &button,
            clicks,
            crate::background_input::clamp_hold_ms(hold_ms),
        )),
        BrokerRequest::BgMove { hwnd, x, y } => {
            broker_bg_result(crate::background_input::bg_move(hwnd, x, y))
        }
        BrokerRequest::BgTypeText { hwnd, text } => {
            broker_bg_result(crate::background_input::bg_type_text(hwnd, &text))
        }
        BrokerRequest::BgPressKeys { hwnd, keys } => {
            broker_bg_result(crate::background_input::bg_press_keys(hwnd, &keys))
        }
        BrokerRequest::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            button,
            modifiers,
        } => match input::broker_drag(from_x, from_y, to_x, to_y, &button, modifiers.as_deref()) {
            Ok(()) => (BrokerResponse::ok_empty(), false),
            Err(e) => (BrokerResponse::err(e), false),
        },
        BrokerRequest::Scroll {
            x,
            y,
            direction,
            ticks,
        } => match input::broker_scroll(x, y, direction.as_deref(), ticks) {
            Ok(()) => (BrokerResponse::ok_empty(), false),
            Err(e) => (BrokerResponse::err(e), false),
        },
        BrokerRequest::TypeText { text } => match input::broker_type_text(&text) {
            Ok(()) => (BrokerResponse::ok_empty(), false),
            Err(e) => (BrokerResponse::err(e), false),
        },
        BrokerRequest::PressKeys { keys, hold_ms } => match input::broker_press_keys(&keys, hold_ms)
        {
            Ok(()) => (BrokerResponse::ok_empty(), false),
            Err(e) => (BrokerResponse::err(e), false),
        },
        BrokerRequest::WindowAction {
            hwnd,
            action,
            x,
            y,
            width,
            height,
            snap,
            monitor_index,
            was_hidden_tray,
        } => match target::execute_window_action_local(
            HWND(hwnd as usize as *mut _),
            &action,
            x,
            y,
            width,
            height,
            snap.as_deref(),
            monitor_index,
            was_hidden_tray,
        ) {
            Ok(()) => (BrokerResponse::ok_empty(), false),
            Err(e) => (BrokerResponse::err(e), false),
        },
        BrokerRequest::UiTree {
            hwnd,
            max_depth,
            max_elements,
            query,
            control_types,
            interactive_only,
            include_offscreen,
            root_automation_id,
        } => {
            let opts = UiTreeOptions {
                max_depth: max_depth.clamp(1, 20),
                max_elements: max_elements.clamp(10, 300),
                query: query
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
                control_types: control_types
                    .into_iter()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect(),
                interactive_only,
                include_offscreen,
                root_automation_id: root_automation_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            };
            let tree = target::inspect_ui_tree_local(HWND(hwnd as usize as *mut _), &opts);
            (BrokerResponse::ok_data(tree), false)
        }
        BrokerRequest::UiAction { hwnd, args, mark } => {
            match native::execute_uia_action_broker(
                HWND(hwnd as usize as *mut _),
                &args,
                mark.as_ref(),
            ) {
                Ok(val) => (BrokerResponse::ok_data(val), false),
                Err(err_val) => {
                    let msg = err_val["error"]
                        .as_str()
                        .unwrap_or("UI Automation action failed")
                        .to_string();
                    (BrokerResponse::err_with_data(msg, err_val), false)
                }
            }
        }
    }
}

/// Runs the authenticated single-instance owner-DACL Named Pipe server loop until a valid
/// authenticated `Shutdown` request is received.
pub fn run_pipe_server(
    pipe_name: &str,
    expected_token: &str,
    ready_signal: Option<Arc<AtomicBool>>,
) -> Result<(), String> {
    let mut sec = OwnerOnlySecurityDescriptor::for_current_user()?;
    let sa = sec.security_attributes();
    let pipe_w = wide_null(pipe_name);

    let raw = unsafe {
        CreateNamedPipeW(
            pipe_w.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            256 * 1024,
            64 * 1024,
            5000,
            &sa,
        )
    };
    let pipe_handle = HANDLE(raw);
    if pipe_handle == INVALID_HANDLE_VALUE || pipe_handle.0.is_null() {
        let gle = unsafe { GetLastError().0 };
        return Err(format!("CreateNamedPipeW failed (Win32 error {gle})"));
    }
    let _owned_pipe = OwnedHandle(pipe_handle);

    if let Some(sig) = ready_signal {
        sig.store(true, Ordering::Release);
    }

    loop {
        let connected = unsafe { ConnectNamedPipe(pipe_handle.0, std::ptr::null_mut()) };
        if connected == 0 {
            let gle = unsafe { GetLastError().0 };
            if gle != ERROR_PIPE_CONNECTED_CODE {
                return Err(format!("ConnectNamedPipe failed (Win32 error {gle})"));
            }
        }

        let mut should_shutdown = false;
        {
            let mut reader = BufReader::new(PipeIo {
                handle: pipe_handle,
            });
            let mut writer = PipeIo {
                handle: pipe_handle,
            };

            loop {
                let line = match read_bounded_line(&mut reader, MAX_RPC_LINE_BYTES) {
                    Ok(Some(l)) => l,
                    Ok(None) => break, // Clean client disconnect
                    Err(_) => {
                        let _ = write_json_line(&mut writer, &BrokerResponse::err("Malformed RPC frame"));
                        break;
                    }
                };
                if line.trim().is_empty() {
                    continue;
                }
                let envelope: BrokerEnvelope = match serde_json::from_str(&line) {
                    Ok(env) => env,
                    Err(e) => {
                        let _ = write_json_line(
                            &mut writer,
                            &BrokerResponse::err(format!("Invalid RPC JSON: {e}")),
                        );
                        break;
                    }
                };

                if !constant_time_eq(envelope.token.as_bytes(), expected_token.as_bytes()) {
                    let _ = write_json_line(&mut writer, &BrokerResponse::err("Unauthorized"));
                    break;
                }

                let (resp, shutdown) = dispatch_rpc(envelope.req);
                let _ = write_json_line(&mut writer, &resp);
                if shutdown {
                    should_shutdown = true;
                    break;
                }
            }
        }

        unsafe {
            let _ = FlushFileBuffers(pipe_handle);
            let _ = DisconnectNamedPipe(pipe_handle.0);
        }

        if should_shutdown {
            break;
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Persistent Broker Client Singleton
// ---------------------------------------------------------------------------

struct ConnectedPipe {
    handle: OwnedHandle,
    token: String,
}

impl ConnectedPipe {
    fn connect(pipe_name: &str, token: String, timeout: Duration) -> Result<Self, String> {
        let pipe_w = wide_null(pipe_name);
        let deadline = Instant::now() + timeout;
        loop {
            let open_res = unsafe {
                CreateFileW(
                    PCWSTR(pipe_w.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_MODE(0),
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(SECURITY_SQOS_PRESENT.0 | SECURITY_ANONYMOUS.0),
                    None,
                )
            };
            match open_res {
                Ok(handle) if handle != INVALID_HANDLE_VALUE && !handle.0.is_null() => {
                    return Ok(Self {
                        handle: OwnedHandle(handle),
                        token,
                    });
                }
                Ok(_) | Err(_) => {
                    let gle = unsafe { GetLastError() };
                    if Instant::now() >= deadline {
                        return Err(format!(
                            "Timed out connecting to Elevated Desktop Broker pipe (Win32 error {})",
                            gle.0
                        ));
                    }
                    if gle == ERROR_PIPE_BUSY {
                        unsafe {
                            let _ = WaitNamedPipeW(pipe_w.as_ptr(), 150);
                        }
                    } else if gle == ERROR_FILE_NOT_FOUND {
                        std::thread::sleep(Duration::from_millis(25));
                    } else {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        }
    }

    fn send(&mut self, req: BrokerRequest) -> Result<BrokerResponse, String> {
        let env = BrokerEnvelope {
            token: self.token.clone(),
            req,
        };
        let mut writer = PipeIo {
            handle: self.handle.0,
        };
        write_json_line(&mut writer, &env).map_err(|e| format!("Broker write failed: {e}"))?;

        let mut reader = BufReader::new(PipeIo {
            handle: self.handle.0,
        });
        let line = read_bounded_line(&mut reader, MAX_RPC_LINE_BYTES)
            .map_err(|e| format!("Broker read failed: {e}"))?
            .ok_or_else(|| "Broker closed connection unexpectedly".to_string())?;
        serde_json::from_str::<BrokerResponse>(&line)
            .map_err(|e| format!("Invalid broker response JSON: {e}"))
    }
}

#[derive(Default)]
struct BrokerClientState {
    conn: Option<ConnectedPipe>,
    backoff_until: Option<Instant>,
    last_backoff_reason: Option<String>,
}

impl BrokerClientState {
    fn check_backoff(&self, now: Instant) -> Result<(), String> {
        if let Some(until) = self.backoff_until
            && now < until
        {
            return Err(self.last_backoff_reason.clone().unwrap_or_else(|| {
                "Elevated Desktop Broker is temporarily unavailable because Windows elevation was cancelled or failed. Retry shortly or focus a non-elevated window."
                    .into()
            }));
        }
        Ok(())
    }

    fn record_backoff(&mut self, now: Instant, duration: Duration, reason: String) {
        self.backoff_until = Some(now + duration);
        self.last_backoff_reason = Some(reason);
    }

    fn clear_backoff(&mut self) {
        self.backoff_until = None;
        self.last_backoff_reason = None;
    }
}

static BROKER_CLIENT: Mutex<BrokerClientState> = Mutex::new(BrokerClientState {
    conn: None,
    backoff_until: None,
    last_backoff_reason: None,
});

static DEFAULT_DATA_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Records the active Gestu `data_dir` so helpers that don't receive `&ToolContext`
/// (like `window_target::read`) can locate `<data_dir>/secure` for broker handshakes.
pub fn set_default_data_dir(dir: &Path) {
    if !dir.as_os_str().is_empty() {
        let mut guard = DEFAULT_DATA_DIR.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(dir.to_path_buf());
    }
}

pub fn default_data_dir() -> PathBuf {
    DEFAULT_DATA_DIR
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("gestu-broker"))
}

fn launch_elevated_broker_process(handshake_path: &Path) -> Result<(), (bool, String)> {
    let exe = std::env::current_exe()
        .map_err(|e| (false, format!("Failed locating current Gestu executable: {e}")))?;
    let exe_str = exe.to_string_lossy();
    let params_str = format!("{BROKER_ARG} \"{}\"", handshake_path.to_string_lossy());

    let verb_w = wide_null("runas");
    let exe_w = wide_null(&exe_str);
    let params_w = wide_null(&params_str);

    unsafe {
        let hinst = ShellExecuteW(
            None,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(exe_w.as_ptr()),
            PCWSTR(params_w.as_ptr()),
            PCWSTR::null(),
            SW_HIDE,
        );
        let code = hinst.0 as isize;
        if code <= 32 {
            let gle = GetLastError();
            let cancelled = gle == ERROR_CANCELLED || code == SE_ERR_ACCESSDENIED_CODE;
            if cancelled {
                return Err((
                    true,
                    "Elevated Desktop Broker was not started because the Windows UAC elevation prompt was cancelled. Approve the elevation prompt to control Administrator windows natively, or focus a non-elevated window."
                        .into(),
                ));
            }
            return Err((
                false,
                format!(
                    "Failed to start Elevated Desktop Broker (ShellExecuteW code {code}, Win32 error {}). Approve elevation or run Gestu as Administrator to control elevated windows.",
                    gle.0
                ),
            ));
        }
    }
    Ok(())
}

fn ensure_broker_locked<'a>(
    state: &'a mut BrokerClientState,
    data_dir: &Path,
) -> Result<&'a mut ConnectedPipe, String> {
    if let Some(conn) = state.conn.as_mut() {
        if let Ok(resp) = conn.send(BrokerRequest::Ping)
            && resp.ok
        {
            return Ok(state.conn.as_mut().unwrap());
        }
        state.conn = None;
    }

    let now = Instant::now();
    state.check_backoff(now)?;

    let token = generate_auth_token()?;
    let pipe_name = format!(
        "{PIPE_PREFIX}{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );
    let handshake = BrokerHandshake {
        pipe_name: pipe_name.clone(),
        token: token.clone(),
        parent_pid: std::process::id(),
    };
    let handshake_path = data_dir
        .join("secure")
        .join(format!("broker-{}.json", uuid::Uuid::new_v4().simple()));

    write_private_handshake_file(&handshake_path, &handshake)?;

    if let Err((_cancelled, msg)) = launch_elevated_broker_process(&handshake_path) {
        secure_delete_file(&handshake_path);
        state.record_backoff(Instant::now(), ELEVATION_BACKOFF, msg.clone());
        return Err(msg);
    }

    let mut conn = match ConnectedPipe::connect(&pipe_name, token, PIPE_CONNECT_TIMEOUT) {
        Ok(c) => c,
        Err(e) => {
            secure_delete_file(&handshake_path);
            let msg = format!(
                "Elevated Desktop Broker did not respond after elevation ({e}). Retry or run Gestu as Administrator to control elevated windows."
            );
            state.record_backoff(Instant::now(), ELEVATION_BACKOFF, msg.clone());
            return Err(msg);
        }
    };

    let ping_ok = conn.send(BrokerRequest::Ping).is_ok_and(|r| r.ok);
    if !ping_ok {
        secure_delete_file(&handshake_path);
        let msg = "Elevated Desktop Broker failed authentication health check. Retry or run Gestu as Administrator.".to_string();
        state.record_backoff(Instant::now(), ELEVATION_BACKOFF, msg.clone());
        return Err(msg);
    }

    state.clear_backoff();
    state.conn = Some(conn);
    Ok(state.conn.as_mut().unwrap())
}

/// Ensures the persistent Elevated Desktop Broker is running and authenticated, reusing an
/// existing healthy pipe connection (~0.2ms) or elevating once via UAC `runas` on cold start.
pub fn ensure_broker(data_dir: &Path) -> Result<(), String> {
    let mut state = BROKER_CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    let _ = ensure_broker_locked(&mut state, data_dir)?;
    Ok(())
}

/// Executes a single RPC against the persistent Elevated Desktop Broker.
pub fn execute(data_dir: &Path, req: BrokerRequest) -> Result<BrokerResponse, String> {
    let mut state = BROKER_CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    let conn = ensure_broker_locked(&mut state, data_dir)?;
    match conn.send(req) {
        Ok(resp) => Ok(resp),
        Err(e) => {
            // Drop broken pipe so the next call cleanly reconnects/restarts.
            state.conn = None;
            Err(format!("Elevated Desktop Broker RPC failed: {e}"))
        }
    }
}

/// Cleanly requests shutdown of any connected Elevated Desktop Broker and closes the pipe.
pub fn shutdown_broker() {
    let mut state = BROKER_CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut conn) = state.conn.take() {
        let _ = conn.send(BrokerRequest::Shutdown);
    }
}

// ---------------------------------------------------------------------------
// High-Level Typed Client Helpers for Desktop Tools
// ---------------------------------------------------------------------------

/// Returns `true` when `hwnd` belongs to an elevated (Administrator) process while the current
/// Gestu process is running un-elevated, so operations must route through the Elevated Broker.
pub fn hwnd_requires_elevation(hwnd: u64) -> bool {
    if hwnd == 0 || target::current_process_elevated() {
        return false;
    }
    target::is_window_elevated(HWND(hwnd as usize as *mut _))
}

fn parse_bg_outcome(
    resp: BrokerResponse,
    fallback_err: &str,
) -> Result<crate::background_input::BgInputOutcome, String> {
    if !resp.ok {
        return Err(resp.error.unwrap_or_else(|| fallback_err.to_string()));
    }
    let data = resp
        .data
        .ok_or_else(|| format!("{fallback_err}: empty payload"))?;
    serde_json::from_value(data)
        .map_err(|e| format!("Invalid background input response from broker: {e}"))
}

pub fn bg_click(
    data_dir: &Path,
    hwnd: u64,
    x: i32,
    y: i32,
    button: &str,
    clicks: u32,
    hold_ms: u64,
) -> Result<crate::background_input::BgInputOutcome, String> {
    let resp = execute(
        data_dir,
        BrokerRequest::BgClick {
            hwnd,
            x,
            y,
            button: button.to_string(),
            clicks,
            hold_ms: crate::background_input::clamp_hold_ms(hold_ms),
        },
    )?;
    parse_bg_outcome(resp, "Elevated Desktop Broker background click failed")
}

pub fn bg_move(
    data_dir: &Path,
    hwnd: u64,
    x: i32,
    y: i32,
) -> Result<crate::background_input::BgInputOutcome, String> {
    let resp = execute(data_dir, BrokerRequest::BgMove { hwnd, x, y })?;
    parse_bg_outcome(resp, "Elevated Desktop Broker background move failed")
}

pub fn bg_type_text(
    data_dir: &Path,
    hwnd: u64,
    text: &str,
) -> Result<crate::background_input::BgInputOutcome, String> {
    let resp = execute(
        data_dir,
        BrokerRequest::BgTypeText {
            hwnd,
            text: text.to_string(),
        },
    )?;
    parse_bg_outcome(resp, "Elevated Desktop Broker background type_text failed")
}

pub fn bg_press_keys(
    data_dir: &Path,
    hwnd: u64,
    keys: Vec<String>,
) -> Result<crate::background_input::BgInputOutcome, String> {
    let resp = execute(data_dir, BrokerRequest::BgPressKeys { hwnd, keys })?;
    parse_bg_outcome(resp, "Elevated Desktop Broker background press_keys failed")
}

pub fn execute_input(data_dir: &Path, req: BrokerRequest) -> Result<(), String> {
    let resp = execute(data_dir, req)?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp
            .error
            .unwrap_or_else(|| "Elevated Desktop Broker input failed".into()))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn window_action(
    data_dir: &Path,
    hwnd: u64,
    action: &str,
    x: Option<i32>,
    y: Option<i32>,
    width: Option<i32>,
    height: Option<i32>,
    snap: Option<String>,
    monitor_index: Option<usize>,
    was_hidden_tray: bool,
) -> Result<(), String> {
    let resp = execute(
        data_dir,
        BrokerRequest::WindowAction {
            hwnd,
            action: action.to_string(),
            x,
            y,
            width,
            height,
            snap,
            monitor_index,
            was_hidden_tray,
        },
    )?;
    if resp.ok {
        Ok(())
    } else {
        Err(resp
            .error
            .unwrap_or_else(|| "Elevated Desktop Broker window action failed".into()))
    }
}

pub(crate) fn ui_tree(data_dir: &Path, hwnd: u64, opts: &UiTreeOptions) -> Result<Value, String> {
    let resp = execute(
        data_dir,
        BrokerRequest::UiTree {
            hwnd,
            max_depth: opts.max_depth,
            max_elements: opts.max_elements,
            query: opts.query.clone(),
            control_types: opts.control_types.clone(),
            interactive_only: opts.interactive_only,
            include_offscreen: opts.include_offscreen,
            root_automation_id: opts.root_automation_id.clone(),
        },
    )?;
    if !resp.ok {
        return Err(resp
            .error
            .unwrap_or_else(|| "Elevated Desktop Broker UI tree inspection failed".into()));
    }
    resp.data
        .ok_or_else(|| "Elevated Desktop Broker returned empty UI tree payload".into())
}

pub fn ui_action(
    data_dir: &Path,
    hwnd: u64,
    args: Value,
    mark: Option<MarkTarget>,
) -> Result<Value, Value> {
    let resp = execute(data_dir, BrokerRequest::UiAction { hwnd, args, mark })
        .map_err(|e| serde_json::json!({ "success": false, "error": e }))?;
    if resp.ok {
        resp.data.ok_or_else(|| {
            serde_json::json!({
                "success": false,
                "error": "Elevated Desktop Broker returned empty UI action payload"
            })
        })
    } else if let Some(err_data) = resp.data {
        Err(err_data)
    } else {
        Err(serde_json::json!({
            "success": false,
            "error": resp.error.unwrap_or_else(|| "Elevated Desktop Broker UI action failed".into())
        }))
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Security::{
        ACE_HEADER, ACL_SIZE_INFORMATION, AclSizeInformation, CreateWellKnownSid, EqualSid, GetAce,
        GetAclInformation, GetSecurityDescriptorDacl, WinBuiltinAnyPackageSid, WinBuiltinUsersSid,
        WinWorldSid,
    };

    fn test_temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gestu_elev_broker_test_{tag}_{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn handshake_serialization_and_immediate_secure_deletion() {
        let tmp = test_temp_dir("handshake");
        let path = tmp.join("secure").join("broker-test.json");
        let token = generate_auth_token().expect("generate token");
        assert_eq!(token.len(), 64);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));

        let hs = BrokerHandshake {
            pipe_name: format!("{PIPE_PREFIX}unit-test-1"),
            token: token.clone(),
            parent_pid: std::process::id(),
        };
        write_private_handshake_file(&path, &hs).expect("write private handshake");
        assert!(path.exists(), "handshake file must exist before broker read");

        let read_back = read_and_delete_handshake_file(&path).expect("read handshake");
        assert_eq!(read_back, hs);
        assert!(
            !path.exists(),
            "handshake file must be deleted immediately on read"
        );

        // Even corrupt JSON must still delete the handshake file immediately!
        let bad_path = tmp.join("secure").join("broker-corrupt.json");
        std::fs::write(&bad_path, b"{\"corrupt\": true}").unwrap();
        assert!(bad_path.exists());
        assert!(read_and_delete_handshake_file(&bad_path).is_err());
        assert!(
            !bad_path.exists(),
            "corrupt handshake file must still be deleted immediately"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn token_generation_and_constant_time_auth() {
        let t1 = generate_auth_token().unwrap();
        let t2 = generate_auth_token().unwrap();
        assert_eq!(t1.len(), 64);
        assert_eq!(t2.len(), 64);
        assert_ne!(t1, t2, "random 256-bit tokens must be unique");

        assert!(constant_time_eq(t1.as_bytes(), t1.as_bytes()));
        assert!(!constant_time_eq(t1.as_bytes(), t2.as_bytes()));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abcdef", b"abcde"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn owner_only_dacl_grants_generic_all_strictly_to_current_user_sid() {
        let sec = OwnerOnlySecurityDescriptor::for_current_user()
            .expect("construct owner-only security descriptor");

        unsafe {
            let mut dacl_present = false.into();
            let mut dacl_defaulted = true.into();
            let mut dacl_ptr: *mut ACL = std::ptr::null_mut();
            GetSecurityDescriptorDacl(
                sec.as_psecurity_descriptor(),
                &mut dacl_present,
                &mut dacl_ptr,
                &mut dacl_defaulted,
            )
            .expect("GetSecurityDescriptorDacl");

            assert!(dacl_present.as_bool(), "DACL must be explicitly present");
            assert!(
                !dacl_defaulted.as_bool(),
                "DACL must not be defaulted"
            );
            assert!(
                !dacl_ptr.is_null(),
                "DACL must NOT be NULL (NULL DACL allows Everyone)"
            );

            let mut info = ACL_SIZE_INFORMATION::default();
            GetAclInformation(
                dacl_ptr.cast_const(),
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
            .expect("GetAclInformation");
            assert_eq!(
                info.AceCount, 1,
                "owner-only DACL must contain exactly 1 ACE (current user SID only)"
            );

            let mut ace_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            GetAce(dacl_ptr.cast_const(), 0, &mut ace_ptr).expect("GetAce(0)");
            let header = &*(ace_ptr as *const ACE_HEADER);
            assert_eq!(header.AceType, 0, "ACE 0 must be ACCESS_ALLOWED_ACE_TYPE");

            let ace = &*(ace_ptr as *const ACCESS_ALLOWED_ACE);
            assert_eq!(
                ace.Mask, GENERIC_ALL.0,
                "ACE 0 mask must grant GENERIC_ALL to owner SID"
            );
            let ace_sid = PSID((&ace.SidStart as *const u32 as *mut u32).cast());
            assert!(
                EqualSid(ace_sid, sec.user_sid()).is_ok(),
                "ACE 0 SID must match current process TokenUser SID"
            );

            // Prove Everyone (S-1-1-0), Builtin Users, and All App Packages (AppContainer) do NOT match!
            for well_known in [WinWorldSid, WinBuiltinUsersSid, WinBuiltinAnyPackageSid] {
                let mut sid_buf = [0u8; 68];
                let mut sid_len = sid_buf.len() as u32;
                let wk_sid = PSID(sid_buf.as_mut_ptr().cast());
                CreateWellKnownSid(well_known, None, Some(wk_sid), &mut sid_len)
                    .expect("CreateWellKnownSid");
                assert!(
                    EqualSid(ace_sid, wk_sid).is_err(),
                    "owner-only DACL must never grant access to well-known broad or AppContainer SID"
                );
            }
        }
    }

    #[test]
    fn in_process_named_pipe_json_rpc_round_trip_and_auth_rejection() {
        let pipe_name = format!("{PIPE_PREFIX}selftest-{}", uuid::Uuid::new_v4().simple());
        let valid_token = generate_auth_token().unwrap();
        let ready = Arc::new(AtomicBool::new(false));

        let srv_pipe = pipe_name.clone();
        let srv_token = valid_token.clone();
        let srv_ready = ready.clone();
        let server_thread = std::thread::spawn(move || {
            run_pipe_server(&srv_pipe, &srv_token, Some(srv_ready))
        });

        let wait_deadline = Instant::now() + Duration::from_secs(2);
        while !ready.load(Ordering::Acquire) {
            assert!(Instant::now() < wait_deadline, "pipe server did not become ready");
            std::thread::sleep(Duration::from_millis(5));
        }

        // 1. Invalid token must be rejected immediately with "Unauthorized".
        let mut bad_client = ConnectedPipe::connect(
            &pipe_name,
            "0".repeat(64),
            Duration::from_secs(2),
        )
        .expect("connect bad client");
        let bad_resp = bad_client.send(BrokerRequest::Ping).expect("receive rejection");
        assert!(!bad_resp.ok);
        assert_eq!(bad_resp.error.as_deref(), Some("Unauthorized"));
        drop(bad_client);

        // 2. Valid token succeeds and reuses the same persistent connection across multiple RPCs.
        let mut client = ConnectedPipe::connect(&pipe_name, valid_token, Duration::from_secs(2))
            .expect("connect valid client");

        let ping1 = client.send(BrokerRequest::Ping).expect("ping 1");
        assert!(ping1.ok);
        assert_eq!(ping1.elevated, Some(target::current_process_elevated()));

        let ping2 = client.send(BrokerRequest::Ping).expect("ping 2 on same pipe");
        assert!(ping2.ok);

        // 3. Round-trip UiTree & WindowAction & TypeText validation over the real pipe
        //    without synthesizing any OS input events.
        let tree_resp = client
            .send(BrokerRequest::UiTree {
                hwnd: 0,
                max_depth: 4,
                max_elements: 20,
                query: None,
                control_types: vec![],
                interactive_only: true,
                include_offscreen: false,
                root_automation_id: None,
            })
            .expect("ui_tree rpc");
        assert!(tree_resp.ok);
        assert_eq!(tree_resp.data.as_ref().unwrap()["success"], false);

        let win_resp = client
            .send(BrokerRequest::WindowAction {
                hwnd: 0,
                action: "focus".into(),
                x: None,
                y: None,
                width: None,
                height: None,
                snap: None,
                monitor_index: None,
                was_hidden_tray: false,
            })
            .expect("window_action rpc");
        assert!(!win_resp.ok);
        assert!(
            win_resp
                .error
                .as_deref()
                .unwrap_or("")
                .contains("no longer exists")
        );

        let empty_type = client
            .send(BrokerRequest::TypeText {
                text: String::new(),
            })
            .expect("type_text validation rpc");
        assert!(!empty_type.ok);

        // 4. Clean Shutdown terminates the server loop cleanly.
        let shutdown = client.send(BrokerRequest::Shutdown).expect("shutdown rpc");
        assert!(shutdown.ok);
        drop(client);

        let srv_res = server_thread.join().expect("server thread join");
        assert!(srv_res.is_ok(), "server exited with error: {srv_res:?}");
    }

    #[test]
    fn uac_cancel_backoff_prevents_spam_and_never_suggests_powershell() {
        let mut state = BrokerClientState::default();
        let t0 = Instant::now();
        assert!(state.check_backoff(t0).is_ok());

        let reason = "Elevated Desktop Broker was not started because the Windows UAC elevation prompt was cancelled. Approve the elevation prompt to control Administrator windows natively, or focus a non-elevated window.".to_string();
        state.record_backoff(t0, Duration::from_secs(30), reason.clone());

        let err = state
            .check_backoff(t0 + Duration::from_secs(5))
            .expect_err("backoff must remain active");
        assert_eq!(err, reason);
        assert!(
            !err.to_ascii_lowercase().contains("powershell"),
            "error message must never suggest PowerShell"
        );
        assert!(state.check_backoff(t0 + Duration::from_secs(31)).is_ok());

        state.clear_backoff();
        assert!(state.check_backoff(t0).is_ok());
    }

    #[test]
    fn broker_request_serde_round_trip_for_hold_ms_and_background_rpcs() {
        // Click with hold_ms present
        let click_with_hold = BrokerRequest::Click {
            x: Some(120),
            y: Some(240),
            button: "left".into(),
            double: false,
            modifiers: Some("ctrl".into()),
            hold_ms: Some(750),
        };
        let raw = serde_json::to_string(&click_with_hold).expect("serialize click with hold_ms");
        let parsed: BrokerRequest = serde_json::from_str(&raw).expect("deserialize click with hold_ms");
        match parsed {
            BrokerRequest::Click {
                x,
                y,
                button,
                double,
                modifiers,
                hold_ms,
            } => {
                assert_eq!((x, y, button.as_str(), double, modifiers.as_deref(), hold_ms), (Some(120), Some(240), "left", false, Some("ctrl"), Some(750)));
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        // Backward-compatible Click without hold_ms defaults to None
        let legacy_json = r#"{"op":"click","x":10,"y":20,"button":"right","double":true,"modifiers":null}"#;
        let legacy_parsed: BrokerRequest = serde_json::from_str(legacy_json).expect("deserialize legacy click");
        match legacy_parsed {
            BrokerRequest::Click { hold_ms, button, double, .. } => {
                assert_eq!(hold_ms, None);
                assert_eq!(button, "right");
                assert!(double);
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        // BgClick, BgMove, BgTypeText, BgPressKeys round-trips
        let bg_cases = [
            BrokerRequest::BgClick {
                hwnd: 0x1234,
                x: 50,
                y: 80,
                button: "left".into(),
                clicks: 2,
                hold_ms: 400,
            },
            BrokerRequest::BgMove {
                hwnd: 0x1234,
                x: 90,
                y: 110,
            },
            BrokerRequest::BgTypeText {
                hwnd: 0x1234,
                text: "hello background".into(),
            },
            BrokerRequest::BgPressKeys {
                hwnd: 0x1234,
                keys: vec!["enter".into(), "tab".into()],
            },
            BrokerRequest::WindowAction {
                hwnd: 0x1234,
                action: "show_background".into(),
                x: None,
                y: None,
                width: None,
                height: None,
                snap: None,
                monitor_index: None,
                was_hidden_tray: false,
            },
            BrokerRequest::UiAction {
                hwnd: 0x1234,
                args: serde_json::json!({
                    "action": "resize",
                    "width": 800.0,
                    "height": 600.0,
                    "move_x": 100.0,
                    "move_y": 150.0,
                }),
                mark: None,
            },
        ];

        for req in bg_cases {
            let encoded = serde_json::to_string(&req).expect("serialize request");
            let decoded: BrokerRequest = serde_json::from_str(&encoded).expect("deserialize request");
            let reencoded = serde_json::to_value(&decoded).expect("re-serialize request");
            assert_eq!(reencoded, serde_json::to_value(&req).unwrap());
        }

        // Zero HWND never requires elevation.
        assert!(!hwnd_requires_elevation(0));

        // Verify dispatch_rpc handles invalid-HWND Bg* and WindowAction(show_background) cleanly.
        let (r1, sd1) = dispatch_rpc(BrokerRequest::BgMove { hwnd: 0, x: 1, y: 2 });
        assert!(!r1.ok && !sd1);
        let (r2, sd2) = dispatch_rpc(BrokerRequest::BgClick {
            hwnd: 0,
            x: 1,
            y: 2,
            button: "left".into(),
            clicks: 1,
            hold_ms: 99999,
        });
        assert!(!r2.ok && !sd2);
        let (r3, sd3) = dispatch_rpc(BrokerRequest::BgTypeText {
            hwnd: 0,
            text: "hi".into(),
        });
        assert!(!r3.ok && !sd3);
        let (r4, sd4) = dispatch_rpc(BrokerRequest::BgPressKeys {
            hwnd: 0,
            keys: vec!["enter".into()],
        });
        assert!(!r4.ok && !sd4);
        let (r5, sd5) = dispatch_rpc(BrokerRequest::WindowAction {
            hwnd: 0,
            action: "show_background".into(),
            x: None,
            y: None,
            width: None,
            height: None,
            snap: None,
            monitor_index: None,
            was_hidden_tray: false,
        });
        assert!(!r5.ok && !sd5);
    }
}
