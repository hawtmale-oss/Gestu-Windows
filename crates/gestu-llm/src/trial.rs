//! Desktop admission is independent of the gateway's monthly reasoning counters.
//! Keep five receipts outside the movable profile, shared across app instances
//! for this Windows user. They contain no messages or account identifiers.
//! This enforces normal client behaviour, not an account entitlement at the API.
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
};

pub const REPLIES: usize = 5;
pub const ENDED: &str =
    "All 5 trial replies used. Choose a local model, use your API key or switch to monthly Pro.";
const UNAVAILABLE: &str =
    "Cannot verify the cloud trial on this PC. Choose a local model or use your own API key.";

#[derive(Clone)]
pub(crate) struct Trial(Option<PathBuf>);

impl Trial {
    #[cfg(not(test))]
    pub fn desktop() -> Self {
        Self(
            std::env::var_os("LOCALAPPDATA")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join("Gestu Usage").join("cloud-trial")),
        )
    }

    #[cfg(test)]
    pub fn isolated(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn root(&self) -> Result<&Path, String> {
        self.0.as_deref().ok_or_else(|| UNAVAILABLE.into())
    }

    pub fn remaining(&self) -> Result<usize, String> {
        let root = self.root()?;
        let mut remaining = 0;
        for i in 1..=REPLIES {
            match fs::metadata(root.join(i.to_string())) {
                Ok(m) if m.is_file() => remaining += usize::from(m.len() == 0),
                Err(e) if e.kind() == io::ErrorKind::NotFound => remaining += 1,
                _ => return Err(UNAVAILABLE.into()),
            }
        }
        Ok(remaining)
    }

    pub fn reserve(&self) -> Result<Reply, String> {
        let root = self.root()?;
        fs::create_dir_all(root).map_err(|_| UNAVAILABLE)?;
        for i in 1..=REPLIES {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(root.join(i.to_string()))
                .map_err(|_| UNAVAILABLE)?;
            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => continue,
                Err(_) => return Err(UNAVAILABLE.into()),
            }
            // Check under the lock to avoid double-spending the last reply.
            if file.metadata().map_err(|_| UNAVAILABLE)?.len() == 0 {
                return Ok(Reply(file));
            }
        }
        if self.remaining()? == 0 {
            Err(ENDED.into())
        } else {
            Err("All remaining trial replies are in progress. Wait for a reply to finish.".into())
        }
    }
}

/// The OS releases this lock on drop, including on error or cancellation.
/// Only a completed, non-empty answer creates a durable receipt.
pub(crate) struct Reply(File);
impl Reply {
    pub fn complete(self) -> Result<(), String> {
        self.0
            .set_len(1)
            .and_then(|_| self.0.sync_all())
            .map_err(|_| UNAVAILABLE.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reservations_are_shared_and_failures_do_not_consume_replies() {
        let path = std::env::temp_dir().join(format!("gestu-trial-{}", uuid::Uuid::new_v4()));
        let trial = Trial::isolated(path.clone());
        let other = Trial::isolated(path.clone());
        assert_eq!(trial.remaining().unwrap(), 5);
        assert!(!path.exists());
        let cancelled = trial.reserve().unwrap();
        for _ in 0..4 {
            other.reserve().unwrap().complete().unwrap();
        }
        assert!(other.reserve().is_err());
        drop(cancelled);
        assert_eq!(trial.remaining().unwrap(), 1);
        other.reserve().unwrap().complete().unwrap();
        assert_eq!(Trial::isolated(path.clone()).remaining().unwrap(), 0);
        assert!(matches!(trial.reserve(), Err(e) if e == ENDED));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn trial_cannot_run_without_writable_storage() {
        let trial = Trial(None);
        assert!(trial.remaining().is_err());
        assert!(trial.reserve().is_err());
    }
}
