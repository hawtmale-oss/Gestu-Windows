use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rand::Rng;
use tokio::sync::mpsc;

/// CLI flag passed by [`crate::elevation::relaunch_elevated`] so the elevated replacement
/// process waits briefly for the exiting non-elevated primary to release its single-instance lock.
pub const ELEVATED_HANDOVER_ARG: &str = "--elevated-handover";
pub const HANDOVER_RETRY_TIMEOUT: Duration = Duration::from_secs(5);
pub const HANDOVER_RETRY_INTERVAL: Duration = Duration::from_millis(100);

/// Returns `true` if the current process was launched with [`ELEVATED_HANDOVER_ARG`].
pub fn is_elevated_handover_launch() -> bool {
    std::env::args().any(|a| a == ELEVATED_HANDOVER_ARG)
}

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

struct GuardResources {
    #[cfg(windows)]
    mutex_handle: Option<WinMutexHandle>,
    lock_file: Option<File>,
    released: bool,
}

pub struct SingleInstanceGuard {
    resources: Mutex<GuardResources>,
    lock_path: PathBuf,
    port_path: PathBuf,
    shutdown_flag: Arc<AtomicBool>,
}

impl SingleInstanceGuard {
    /// Releases the named mutex, exclusive lock file, port file, and activation listener early
    /// (idempotent) so a replacement process (e.g. elevated relaunch) can acquire the primary
    /// lock cleanly before this process finishes tearing down. Once released, a later `Drop` is
    /// a no-op so it can never delete files created by the replacement instance.
    pub fn release_for_handover(&self) {
        self.shutdown_flag.store(true, Ordering::SeqCst);
        let mut res = self.resources.lock().unwrap_or_else(|e| e.into_inner());
        if res.released {
            return;
        }
        res.released = true;
        let _ = fs::remove_file(&self.port_path);
        // Release the exclusive lock file handle before attempting to remove the file on Windows.
        drop(res.lock_file.take());
        let _ = fs::remove_file(&self.lock_path);
        #[cfg(windows)]
        {
            drop(res.mutex_handle.take());
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.release_for_handover();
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

enum PrimaryLockAttempt {
    Acquired {
        #[cfg(windows)]
        mutex_handle: Option<WinMutexHandle>,
        lock_file: Option<File>,
    },
    Busy,
    #[cfg(windows)]
    MutexUnavailable,
}

fn try_acquire_primary_locks(
    data_dir: &Path,
    lock_path: &Path,
    port_path: &Path,
) -> PrimaryLockAttempt {
    #[cfg(windows)]
    let mutex_handle = match acquire_named_mutex(data_dir) {
        MutexAcquire::Primary(handle) => Some(handle),
        MutexAcquire::AlreadyExists => return PrimaryLockAttempt::Busy,
        MutexAcquire::Unavailable => return PrimaryLockAttempt::MutexUnavailable,
    };

    #[cfg(not(windows))]
    {
        let _ = data_dir;
        if try_activate_existing(port_path) {
            return PrimaryLockAttempt::Busy;
        }
    }
    #[cfg(windows)]
    let _ = port_path;

    match open_exclusive_lock_file(lock_path) {
        Ok(file) => PrimaryLockAttempt::Acquired {
            #[cfg(windows)]
            mutex_handle,
            lock_file: Some(file),
        },
        Err(err) if is_sharing_violation(&err) => {
            #[cfg(windows)]
            drop(mutex_handle);
            PrimaryLockAttempt::Busy
        }
        Err(_) => PrimaryLockAttempt::Acquired {
            #[cfg(windows)]
            mutex_handle,
            lock_file: None,
        },
    }
}

/// Acquires a per-`data_dir` Windows named mutex (`CreateMutexW`) and exclusive `instance.lock`
/// (`share_mode(0)`) + `instance.port`. When launched with [`ELEVATED_HANDOVER_ARG`], retries
/// with short backoff up to [`HANDOVER_RETRY_TIMEOUT`] for the exiting instance to release its
/// lock before falling back to activating an existing primary. Never panics if lock files cannot
/// be created.
pub fn acquire_or_activate(
    data_dir: &Path,
) -> (SingleInstanceOutcome, mpsc::UnboundedReceiver<()>) {
    if is_elevated_handover_launch() {
        acquire_or_activate_with_handover(data_dir, HANDOVER_RETRY_TIMEOUT, HANDOVER_RETRY_INTERVAL)
    } else {
        acquire_or_activate_with_handover(data_dir, Duration::ZERO, Duration::ZERO)
    }
}

/// Like [`acquire_or_activate`], retrying primary lock acquisition up to `max_wait` in
/// `retry_interval` steps when handing over from an exiting instance.
pub fn acquire_or_activate_with_handover(
    data_dir: &Path,
    max_wait: Duration,
    retry_interval: Duration,
) -> (SingleInstanceOutcome, mpsc::UnboundedReceiver<()>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let _ = fs::create_dir_all(data_dir);
    let lock_path = data_dir.join("instance.lock");
    let port_path = data_dir.join("instance.port");

    let deadline = (!max_wait.is_zero()).then(|| Instant::now() + max_wait);
    let step = retry_interval.max(Duration::from_millis(10));

    #[cfg(windows)]
    let (mutex_handle, lock_file) = loop {
        match try_acquire_primary_locks(data_dir, &lock_path, &port_path) {
            PrimaryLockAttempt::Acquired {
                mutex_handle,
                lock_file,
            } => break (mutex_handle, lock_file),
            PrimaryLockAttempt::Busy => {
                if let Some(end) = deadline {
                    let remaining = end.saturating_duration_since(Instant::now());
                    if !remaining.is_zero() {
                        std::thread::sleep(remaining.min(step));
                        continue;
                    }
                }
                let _ = try_activate_existing_with_retry(&port_path, 20, Duration::from_millis(25));
                return (SingleInstanceOutcome::ActivatedExisting, rx);
            }
            PrimaryLockAttempt::MutexUnavailable => {
                if let Some(end) = deadline {
                    let remaining = end.saturating_duration_since(Instant::now());
                    if !remaining.is_zero() && (port_path.exists() || lock_path.exists()) {
                        std::thread::sleep(remaining.min(step));
                        continue;
                    }
                }
                if try_activate_existing(&port_path) {
                    return (SingleInstanceOutcome::ActivatedExisting, rx);
                }
                let lock_file = match open_exclusive_lock_file(&lock_path) {
                    Ok(file) => Some(file),
                    Err(err) if is_sharing_violation(&err) => {
                        let _ = try_activate_existing_with_retry(
                            &port_path,
                            20,
                            Duration::from_millis(25),
                        );
                        return (SingleInstanceOutcome::ActivatedExisting, rx);
                    }
                    Err(_) => None,
                };
                break (None, lock_file);
            }
        }
    };

    #[cfg(not(windows))]
    let lock_file = loop {
        match try_acquire_primary_locks(data_dir, &lock_path, &port_path) {
            PrimaryLockAttempt::Acquired { lock_file } => break lock_file,
            PrimaryLockAttempt::Busy => {
                if let Some(end) = deadline {
                    let remaining = end.saturating_duration_since(Instant::now());
                    if !remaining.is_zero() {
                        std::thread::sleep(remaining.min(step));
                        continue;
                    }
                }
                let _ = try_activate_existing_with_retry(&port_path, 20, Duration::from_millis(25));
                return (SingleInstanceOutcome::ActivatedExisting, rx);
            }
        }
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
            resources: Mutex::new(GuardResources {
                #[cfg(windows)]
                mutex_handle,
                lock_file,
                released: false,
            }),
            lock_path,
            port_path,
            shutdown_flag: shutdown,
        }),
        rx,
    )
}

fn try_activate_existing_with_retry(port_path: &Path, attempts: usize, delay: Duration) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_handover_dir(prefix: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{prefix}_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn handover_releases_mutex_and_allows_retry_acquisition_without_clobbering_new_primary() {
        let dir = temp_handover_dir("single_handover");
        let (first, _rx1) = acquire_or_activate(&dir);
        let SingleInstanceOutcome::Primary(old_guard) = first else {
            panic!("first launch must acquire primary");
        };

        let child_dir = dir.clone();
        let child = std::thread::spawn(move || {
            acquire_or_activate_with_handover(
                &child_dir,
                Duration::from_secs(3),
                Duration::from_millis(25),
            )
        });

        // Simulate elevated child spinning briefly while old instance finishes shutdown and
        // releases the lock prior to exit.
        std::thread::sleep(Duration::from_millis(120));
        old_guard.release_for_handover();

        let (child_outcome, _rx2) = child.join().expect("handover thread must not panic");
        let SingleInstanceOutcome::Primary(new_guard) = child_outcome else {
            panic!("handover child must acquire primary after old guard releases");
        };

        let new_port_before = fs::read_to_string(dir.join("instance.port"))
            .expect("new primary must write instance.port");
        assert!(dir.join("instance.lock").is_file());

        // Calling release again and dropping the old guard must be idempotent and must NOT
        // delete the replacement primary's instance.lock or instance.port.
        old_guard.release_for_handover();
        drop(old_guard);

        let new_port_after = fs::read_to_string(dir.join("instance.port"))
            .expect("dropping released old guard must preserve new primary's instance.port");
        assert_eq!(new_port_before, new_port_after);
        assert!(dir.join("instance.lock").is_file());

        drop(new_guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn handover_falls_back_to_activating_existing_when_primary_never_exits() {
        let dir = temp_handover_dir("single_handover_timeout");
        let (first, mut rx1) = acquire_or_activate(&dir);
        let SingleInstanceOutcome::Primary(guard) = first else {
            panic!("first launch must acquire primary");
        };

        let start = Instant::now();
        let (second, _rx2) = acquire_or_activate_with_handover(
            &dir,
            Duration::from_millis(120),
            Duration::from_millis(25),
        );
        assert!(
            matches!(second, SingleInstanceOutcome::ActivatedExisting),
            "timed-out handover must fall back to activating the existing primary"
        );
        assert!(
            start.elapsed() >= Duration::from_millis(100),
            "handover should retry until deadline before falling back"
        );

        let woke = tokio::time::timeout(Duration::from_secs(2), rx1.recv()).await;
        assert!(woke.is_ok(), "existing primary should receive activation");

        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }
}
