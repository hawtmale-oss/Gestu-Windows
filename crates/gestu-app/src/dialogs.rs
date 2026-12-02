//! Native file dialogs without re-entering the UI or polluting async worker pools.
//!
//! A Windows file dialog (`IFileOpenDialog` / `IFileSaveDialog`) requires a COM STA apartment
//! (`COINIT_APARTMENTTHREADED`) and runs its own modal Win32 message loop until it closes.
//! Opened from a GPUI click handler, that loop would re-enter GPUI and abort; run on GPUI's
//! shared background executor pool, it risks `RPC_E_CHANGED_MODE` collisions with MTA threads
//! and pins a shared pool worker. Instead, each dialog runs on a dedicated short-lived OS thread
//! (`gestu-dialog`) and delivers its result back via a oneshot channel awaited on GPUI's executor.

use gpui_kit::App;

fn spawn_dialog_thread<T: Send + 'static>(
    dialog: impl FnOnce() -> Option<T> + Send + 'static,
) -> std::io::Result<tokio::sync::oneshot::Receiver<Option<T>>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("gestu-dialog".into())
        .spawn(move || {
            let _ = tx.send(dialog());
        })?;
    Ok(rx)
}

/// Shows `dialog` on a dedicated short-lived OS thread, then calls `then` with its answer on the
/// UI thread. Nothing is called when the dialog is cancelled (`None`).
pub fn run<T: Send + 'static>(
    cx: &mut App,
    dialog: impl FnOnce() -> Option<T> + Send + 'static,
    then: impl FnOnce(T, &mut App) + 'static,
) {
    let rx = match spawn_dialog_thread(dialog) {
        Ok(rx) => rx,
        Err(err) => {
            tracing::warn!(error = %err, "failed to spawn native dialog thread");
            return;
        }
    };
    cx.spawn(async move |cx| {
        if let Ok(Some(value)) = rx.await {
            let _ = cx.update(|cx| {
                then(value, cx);
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_runs_on_dedicated_named_os_thread() {
        let caller_id = std::thread::current().id();
        let rx = spawn_dialog_thread(move || {
            let cur = std::thread::current();
            Some((cur.id(), cur.name().unwrap_or("").to_string()))
        })
        .expect("spawn dialog thread");

        let (worker_id, worker_name) = rx.blocking_recv().expect("oneshot recv").expect("Some");
        assert_ne!(worker_id, caller_id);
        assert_eq!(worker_name, "gestu-dialog");
    }

    #[test]
    fn cancelled_dialog_delivers_none() {
        let rx = spawn_dialog_thread(|| None::<String>).expect("spawn dialog thread");
        assert_eq!(rx.blocking_recv().expect("oneshot recv"), None);
    }
}
