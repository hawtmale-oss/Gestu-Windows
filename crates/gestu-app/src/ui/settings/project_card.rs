//! Cleanup for the encrypted snapshot left by older versions of Gestu.
use super::components::{action_pill, card_header, settings_card_with};
use crate::{
    icons::IconName,
    state::{AppController, UiNotification},
    theme::GestuPalette,
};
use gestu_storage::settings::{AppSettings, KEY_LEGACY_PROJECT_CACHE as CACHE};
use gpui_kit::{Div, ParentElement};
use std::sync::Arc;

fn cached_project(settings: &AppSettings) -> Option<String> {
    settings.get_string(CACHE).filter(|s| !s.is_empty())
}

fn clear_snapshot(settings: &AppSettings, snapshot: &str) -> bool {
    settings
        .raw()
        .compare_and_set_string(CACHE, Some(snapshot), "")
}

pub(super) fn render(ctrl: &Arc<AppController>, palette: &GestuPalette) -> Option<Div> {
    let snapshot = cached_project(&ctrl.settings)?;
    let ctrl = ctrl.clone();
    Some(settings_card_with(palette, false, |card| {
        card.child(card_header(
            IconName::Brain,
            "Cached project data",
            Some("Remove the old project snapshot from this PC. Saved memories and Projects are unchanged."),
            palette,
        ))
        .child(action_pill("project-clear", "Clear cached project", false, true, palette, move |_, cx| {
            let message = if clear_snapshot(&ctrl.settings, &snapshot) {
                "Cleared the cached project."
            } else {
                "Could not clear the cached project. Try again."
            };
            let _ = ctrl.ui_tx.send(UiNotification::StatusMessage(message.into()));
            cx.refresh_windows();
        }))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_cleanup_is_visible_only_with_data_and_rejects_a_replaced_snapshot() {
        let settings = AppSettings::new(Arc::new(gestu_crypto::InMemorySettings::new()));
        assert!(cached_project(&settings).is_none());
        settings.put_string(CACHE, "old");
        let displayed = cached_project(&settings).unwrap();
        settings.put_string(CACHE, "updated");
        assert!(!clear_snapshot(&settings, &displayed));
        assert_eq!(cached_project(&settings).as_deref(), Some("updated"));
        assert!(clear_snapshot(&settings, "updated"));
        assert!(cached_project(&settings).is_none());
    }
}
