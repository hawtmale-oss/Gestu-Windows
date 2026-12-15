/// Passive telemetry monitor for children launched by Gestu. Reports available RAM/VRAM
/// without forcibly killing or unloading models on diverse hardware setups.
use crate::{
    local_llama::LocalEngineStatusSnapshot,
    read_recover,
    stream::LlmError,
    write_recover,
};
use gestu_model_fit::{
    Memory, hardware,
    pressure::{GpuSample, Level, Pressure, Reading},
};
use std::{
    future::Future,
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::sync::watch;

type Callback = Arc<dyn Fn(Option<String>) + Send + Sync>;

#[derive(Default)]
pub(crate) struct MemoryEvents(RwLock<Option<Callback>>);
impl MemoryEvents {
    pub fn set(&self, cb: Callback) {
        *write_recover(&self.0) = Some(cb);
    }
    pub fn notify(&self, message: Option<String>) {
        let cb = read_recover(&self.0).clone();
        if let Some(cb) = cb {
            cb(message);
        }
    }
}

async fn ram() -> Option<Memory> {
    tokio::task::spawn_blocking(hardware::ram_memory)
        .await
        .ok()
        .flatten()
}

fn free(m: Option<Memory>) -> String {
    m.map(|m| format!("{} MiB free", m.free))
        .unwrap_or_else(|| "reading unavailable".into())
}

pub(crate) type Lease = watch::Receiver<Option<String>>;

/// Every in-flight request subscribes while it holds the lifecycle lock. The
/// receiver count follows cancellation and early returns without manual cleanup.
pub(crate) struct Monitor {
    stop: watch::Sender<Option<String>>,
    gpu: bool,
}

impl Monitor {
    pub fn new(gpu: bool) -> Arc<Self> {
        Arc::new(Self {
            stop: watch::channel(None).0,
            gpu,
        })
    }

    pub fn subscribe(&self) -> Lease {
        self.stop.subscribe()
    }

    pub fn current(self: &Arc<Self>, running: &Option<Arc<Self>>) -> bool {
        running
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, self))
    }

    // Both references are weak while sleeping or probing. A delayed sample must
    // still match the current monitor under the engine lock before it can act.
    pub fn spawn<T, F, Fut>(owner: &Arc<T>, gpu: bool, tick: F) -> Arc<Self>
    where
        T: Send + Sync + 'static,
        F: Fn(Arc<T>, Arc<Self>, Reading) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let monitor = Self::new(gpu);
        let weak = Arc::downgrade(&monitor);
        let target = Arc::downgrade(owner);
        tokio::spawn(async move {
            let mut pressure = Pressure::default();
            let mut previous = None;
            let mut step = 0u8;
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                if weak.strong_count() == 0 || target.strong_count() == 0 {
                    break;
                }
                // Never spawn a GPU diagnostic under severe host pressure.
                let mut memory = ram().await;
                let adapter = if gpu && step == 0 && memory.is_some_and(|m| m.free > 2048) {
                    let result = tokio::task::spawn_blocking(hardware::gpu_memory)
                        .await
                        .ok()
                        .flatten();
                    memory = ram().await;
                    GpuSample::Read(result)
                } else {
                    GpuSample::Skip
                };
                let sample = pressure.observe(memory, adapter);
                if step == 0 || previous != Some(sample.level) || sample.level != Level::Normal {
                    let (Some(owner), Some(session)) = (target.upgrade(), weak.upgrade()) else {
                        break;
                    };
                    tick(owner, session, sample).await;
                }
                previous = Some(sample.level);
                step = (step + 1) % 8;
            }
        });
        monitor
    }

    /// Called under the engine lifecycle lock, after matching this session.
    /// Advisory-only: records RAM/VRAM telemetry without forcibly stopping or unloading the model.
    pub fn evaluate(
        &self,
        sample: Reading,
        status: &RwLock<LocalEngineStatusSnapshot>,
    ) -> Option<String> {
        let mut summary = format!("RAM {}", free(sample.ram));
        if self.gpu {
            summary.push_str(&format!(" · VRAM {}", free(sample.gpu)));
        }
        let label = match sample.level {
            Level::Normal => "Memory",
            Level::Low | Level::UnloadIdle => "Low memory (advisory)",
            Level::Critical => "Very low memory (advisory)",
        };
        write_recover(status).memory_status = Some(format!("{label} · {summary}"));
        None
    }
}

/// Surface a deliberate stop before connection-loss handling can restart the
/// child, switch CUDA mode or send this request to a fallback provider.
pub(crate) async fn protect<T>(
    mut lease: Option<Lease>,
    request: impl Future<Output = Result<T, LlmError>>,
) -> Result<T, LlmError> {
    let Some(rx) = lease.as_mut() else {
        return request.await;
    };
    let interrupted = async {
        let reason = rx.wait_for(Option::is_some).await.ok()?;
        reason.clone()
    };
    let result = tokio::select! {
        biased;
        Some(reason)=interrupted=>Err(LlmError::MemoryPressure(reason)),
        result=request=>result,
    };
    // Another runtime thread can signal during the final poll of the HTTP
    // future. Give that signal priority over a simultaneous connection error.
    if result.is_err()
        && let Some(reason) = rx.borrow().clone()
    {
        return Err(LlmError::MemoryPressure(reason));
    }
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::future::ready;
    use std::process::Stdio;

    // Stand-in waits for its stdin pipe and has no model, network or user data.
    pub fn dummy_child() -> tokio::process::Child {
        let mut command =
            tokio::process::Command::new(if cfg!(windows) { "more.com" } else { "cat" });
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    }
    pub fn critical() -> Reading {
        Pressure::default().observe(Memory::new(16384, 420), GpuSample::Skip)
    }
    pub fn low() -> Reading {
        let mut p = Pressure::default();
        let sample = Memory::new(16384, 1600);
        for _ in 0..2 {
            p.observe(sample, GpuSample::Skip);
        }
        p.observe(sample, GpuSample::Skip)
    }

    #[tokio::test]
    async fn runtime_memory_monitor_is_advisory_only() {
        let status = RwLock::default();
        let session = Monitor::new(true);
        let lease = session.subscribe();
        assert!(session.evaluate(low(), &status).is_none());
        assert!(
            read_recover(&status)
                .memory_status
                .as_deref()
                .unwrap_or_default()
                .contains("advisory")
        );
        assert!(session.evaluate(critical(), &status).is_none());
        assert_eq!(protect(Some(lease), ready(Ok(42))).await.unwrap(), 42);
    }
}
