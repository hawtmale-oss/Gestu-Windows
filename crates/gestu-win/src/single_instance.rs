use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rand::Rng;
use tokio::sync::mpsc;

#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
#[cfg(windows)]
use windows::Win32::System::Threading::CreateMutexW;
#[cfg(windows)]
use windows::core::PCWSTR;

pub enum SingleInstanceOutcome {
    Primary(SingleInstanceGuard),
    ActivatedExisting,
}

#[cfg(windows)]
struct WinMutexHandle(HANDLE);

#[cfg(windows)]
unsafe impl Send for WinMutexHandle {}
#[cfg(windows)]
unsafe impl Sync for WinMutexHandle {}

#[cfg(windows)]
impl Drop for WinMutexHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = HANDLE::default();
        }
    }
}

pub struct SingleInstanceGuard {
    #[cfg(windows)]
    mutex_handle: Option<WinMutexHandle>,
    lock_file: Option<File>,
    lock_path: PathBuf,
    port_path: PathBuf,
    shutdown_flag: Arc<AtomicBool>,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.shutdown_flag.store(true, Ordering::SeqCst);
        let _ = fs::remove_file(&self.port_path);
        // Release the exclusive lock file handle before attempting to remove the file on Windows.
        drop(self.lock_file.take());
        let _ = fs::remove_file(&self.lock_path);
        #[cfg(windows)]
        {
            drop(self.mutex_handle.take());
        }
    }
}

#[cfg(windows)]
enum MutexAcquire {
    Primary(WinMutexHandle),
    AlreadyExists,
    Unavailable,
}

#[cfg(windows)]
fn mutex_name_for_dir(data_dir: &Path) -> String {
    let canonical = fs::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let mut normalized = canonical.to_string_lossy().to_ascii_lowercase();
    if let Some(stripped) = normalized.strip_prefix(r"\\?\") {
        normalized = stripped.to_string();
    }
    let normalized = normalized.trim_end_matches(['\\', '/']);

    // Deterministic 128-bit FNV-1a hash so distinct data_dirs get independent named mutexes.
    let mut hash: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for b in normalized.as_bytes() {
        hash ^= u128::from(*b);
        hash = hash.wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b);
    }
    format!("Local\\GestuSingleInstance_{hash:032x}")
}

#[cfg(windows)]
fn acquire_named_mutex(data_dir: &Path) -> MutexAcquire {
    let name = mutex_name_for_dir(data_dir);
    let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        match CreateMutexW(None, false, PCWSTR::from_raw(name_w.as_ptr())) {
            Ok(handle) if !handle.is_invalid() => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(handle);
                    MutexAcquire::AlreadyExists
                } else {
                    MutexAcquire::Primary(WinMutexHandle(handle))
                }
            }
            _ => MutexAcquire::Unavailable,
        }
    }
}

fn open_exclusive_lock_file(lock_path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(windows)]
    {
        // share_mode(0) forbids concurrent read/write/delete opens by any other handle or process.
        opts.share_mode(0);
    }
    opts.open(lock_path)
}

fn is_sharing_violation(err: &std::io::Error) -> bool {
    // Win32 ERROR_SHARING_VIOLATION (32) or ERROR_LOCK_VIOLATION (33)
    matches!(err.raw_os_error(), Some(32 | 33))
}

/// Acquires a per-`data_dir` Windows named mutex (`CreateMutexW`) and exclusive `instance.lock`
/// (`share_mode(0)`) + `instance.port`. If an existing primary instance is already running, sends
/// `<token> ACTIVATE\n` to wake it and returns `ActivatedExisting`. Never panics if lock files
/// cannot be created.
pub fn acquire_or_activate(data_dir: &Path) -> (SingleInstanceOutcome, mpsc::UnboundedReceiver<()>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let _ = fs::create_dir_all(data_dir);
    let lock_path = data_dir.join("instance.lock");
    let port_path = data_dir.join("instance.port");

    #[cfg(windows)]
    let mutex_handle = match acquire_named_mutex(data_dir) {
        MutexAcquire::Primary(handle) => Some(handle),
        MutexAcquire::AlreadyExists => {
            let _ = try_activate_existing_with_retry(&port_path, 20, Duration::from_millis(25));
            return (SingleInstanceOutcome::ActivatedExisting, rx);
        }
        MutexAcquire::Unavailable => {
            if try_activate_existing(&port_path) {
                return (SingleInstanceOutcome::ActivatedExisting, rx);
            }
            None
        }
    };

    #[cfg(not(windows))]
    if try_activate_existing(&port_path) {
        return (SingleInstanceOutcome::ActivatedExisting, rx);
    }

    let lock_file = match open_exclusive_lock_file(&lock_path) {
        Ok(file) => Some(file),
        Err(err) if is_sharing_violation(&err) => {
            let _ = try_activate_existing_with_retry(&port_path, 20, Duration::from_millis(25));
            return (SingleInstanceOutcome::ActivatedExisting, rx);
        }
        Err(_) => None,
    };

    let shutdown = Arc::new(AtomicBool::new(false));

    if let Ok(listener) = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        && let Ok(local_addr) = listener.local_addr()
    {
        let mut token_bytes = [0u8; 24];
        rand::rng().fill_bytes(&mut token_bytes);
        let token = hex::encode(token_bytes);
        let port = local_addr.port();
        let _ = listener.set_nonblocking(true);
        let _ = fs::write(&port_path, format!("{port}\n{token}\n"));

        let shutdown_bg = shutdown.clone();
        std::thread::Builder::new()
            .name("gestu-single-instance".into())
            .spawn(move || {
                while !shutdown_bg.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            let mut reader = BufReader::new(stream);
                            let mut line = String::new();
                            if reader.read_line(&mut line).is_ok() {
                                let expected = format!("{token} ACTIVATE");
                                if constant_time_eq(line.trim().as_bytes(), expected.as_bytes()) {
                                    let _ = tx.send(());
                                }
                            }
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Err(_) => break,
                    }
                }
            })
            .ok();
    }

    (
        SingleInstanceOutcome::Primary(SingleInstanceGuard {
            #[cfg(windows)]
            mutex_handle,
            lock_file,
            lock_path,
            port_path,
            shutdown_flag: shutdown,
        }),
        rx,
    )
}

fn try_activate_existing_with_retry(
    port_path: &Path,
    attempts: usize,
    delay: Duration,
) -> bool {
    for attempt in 0..attempts {
        if try_activate_existing(port_path) {
            return true;
        }
        if attempt + 1 < attempts {
            std::thread::sleep(delay);
        }
    }
    false
}

fn try_activate_existing(port_path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(port_path) else {
        return false;
    };
    let mut lines = raw.lines();
    let Some(port) = lines.next().and_then(|s| s.trim().parse::<u16>().ok()) else {
        return false;
    };
    let Some(token) = lines.next().map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(350)) else {
        return false;
    };
    let msg = format!("{token} ACTIVATE\n");
    stream.write_all(msg.as_bytes()).is_ok() && stream.flush().is_ok()
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}
