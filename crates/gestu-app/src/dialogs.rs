//! Native file dialogs without re-entering the UI.
//!
//! A Windows file dialog runs its own message loop until it closes. Opened from a click handler,
//! that loop would dispatch paint and input messages back into gpui while the click still holds
//! the app, and gpui aborts on the double borrow. So the dialog runs on a background thread, and
//! its answer is handed to the UI on the next tick, when nothing else holds the app.

use gpui_kit::App;

/// Shows `dialog` off the UI thread, then calls `then` with its answer on the UI thread. Nothing
/// is called when the dialog is cancelled (`None`).
pub fn run<T: Send + 'static>(
    cx: &mut App,
    dialog: impl FnOnce() -> Option<T> + Send + 'static,
    then: impl FnOnce(T, &mut App) + 'static,
) {
    let answer = cx.background_executor().spawn(async move { dialog() });
    cx.spawn(async move |cx| {
        if let Some(value) = answer.await {
            let _ = cx.update(|cx| {
                then(value, cx);
                cx.refresh_windows();
            });
        }
    })
    .detach();
}
