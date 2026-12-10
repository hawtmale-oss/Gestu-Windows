//! Contextual layman tips (S3d): one slim, dismissible bar shown at the
//! top of Projects (the only mount this slice; Chat home can adopt the
//! same bar later). First non-dismissed triggered tip wins, in the
//! priority order of [`ALL_TIPS`]. Dismissal persists via
//! `AppSettings::dismiss_tip` (`ctrl.settings`); "Learn more" opens the
//! help overlay through a shell callback.
//!
//! Trigger evaluation is factored into [`choose_tip`] over plain
//! snapshots so priority/dismissal logic is testable without an
//! `AppController`.

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::{
    AnyElement, App, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::icons::{IconName, icon};
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_to_hsla, hairline};
use crate::ui::tokens::{GestuRadius, GestuSpacing};

/// One contextual tip. `id` is the persisted dismissal key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tip {
    pub id: &'static str,
    pub text: &'static str,
}

/// Priority 1: a job is finished and waiting in Needs review.
pub static TIP_FIRST_REVIEW: Tip = Tip {
    id: "tip.first_review",
    text: "A job is finished and waiting. Open it in Projects to read what Gestu did \u{2014} changes stay in the safe copy until you keep them.",
};

/// Priority 2: a job exists, so a safe copy (worktree) was made for it.
pub static TIP_WORKTREE_COPY: Tip = Tip {
    id: "tip.worktree_copy",
    text: "Gestu made a safe copy of your folder for this job \u{2014} that's a worktree. Your original is untouched.",
};

/// Priority 3: always eligible until dismissed.
pub static TIP_ACCESS_LEVELS: Tip = Tip {
    id: "tip.access_levels",
    text: "New here? Safe, Standard and Full access control what a job may do. Standard is the everyday choice. Press ? for plain explanations.",
};

/// All tips in priority order.
pub static ALL_TIPS: &[Tip] = &[TIP_FIRST_REVIEW, TIP_WORKTREE_COPY, TIP_ACCESS_LEVELS];

/// "Learn more" button label.
pub const LEARN_MORE_LABEL: &str = "Learn more";

/// Pure priority/dismissal choice: first triggered, non-dismissed tip.
///
/// 1. `tip.first_review` when `has_review` (any project has a task in
///    `AwaitingReview`).
/// 2. `tip.worktree_copy` when `has_any_task` (any project has at least
///    one `WorkTask`, so a safe copy was made for a job).
/// 3. `tip.access_levels` always, until dismissed.
pub fn choose_tip(
    dismissed: &HashSet<String>,
    has_review: bool,
    has_any_task: bool,
) -> Option<&'static Tip> {
    if has_review && !dismissed.contains(TIP_FIRST_REVIEW.id) {
        return Some(&TIP_FIRST_REVIEW);
    }
    if has_any_task && !dismissed.contains(TIP_WORKTREE_COPY.id) {
        return Some(&TIP_WORKTREE_COPY);
    }
    if !dismissed.contains(TIP_ACCESS_LEVELS.id) {
        return Some(&TIP_ACCESS_LEVELS);
    }
    None
}

/// The currently active tip for `ctrl`, from live snapshots:
/// dismissed ids from settings, review presence via
/// `awaiting_review_count()` (AwaitingReview across all projects),
/// and any-task presence via the per-project task snapshots.
pub fn active_tip(ctrl: &AppController) -> Option<Tip> {
    let dismissed: HashSet<String> = ctrl.settings.dismissed_tips().into_iter().collect();
    let has_review = ctrl.awaiting_review_count() > 0;
    let has_any_task = ctrl
        .projects_snapshot()
        .iter()
        .any(|p| !ctrl.project_tasks_snapshot(&p.id).is_empty());
    choose_tip(&dismissed, has_review, has_any_task).copied()
}

/// Shell-wired actions for the tip bar.
pub struct TipCallbacks {
    /// Opens the help overlay (the bar's "Learn more" button; window
    /// needed to focus the help search input).
    pub on_open_help: Arc<dyn Fn(&mut Window, &mut App) + 'static>,
}

/// One slim bar (icon + text + "Learn more" ghost button + dismiss ×),
/// or `None` when no tip is active. Dismissing calls
/// `ctrl.settings.dismiss_tip(id)` and refreshes.
pub fn render_tip_bar(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    callbacks: &TipCallbacks,
) -> Option<AnyElement> {
    let tip = active_tip(ctrl)?;
    let line = hairline(palette);
    let ctrl_dismiss = ctrl.clone();
    let tip_id = tip.id;
    let on_open_help = callbacks.on_open_help.clone();

    Some(
        div()
            .id("project-tip-bar")
            .w_full()
            .min_w_0()
            .px(px(GestuSpacing::MD))
            .py(px(GestuSpacing::SM))
            .rounded(px(GestuRadius::CONTROL))
            .bg(argb_to_hsla(palette.surface_container))
            .border_1()
            .border_color(line)
            .flex()
            .flex_row()
            .items_center()
            .gap(px(GestuSpacing::SM))
            .child(icon(
                IconName::Lightbulb,
                px(14.0),
                argb_to_hsla(palette.primary),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.5))
                    .line_height(px(17.0))
                    .text_color(argb_to_hsla(palette.on_surface_variant))
                    .child(tip.text),
            )
            .child(
                div()
                    .id("tip-learn-more-btn")
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(GestuRadius::SMALL))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(argb_to_hsla(palette.on_background))
                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                    .on_click(move |_, window, app| on_open_help(window, app))
                    .child(LEARN_MORE_LABEL),
            )
            .child(
                div()
                    .id("tip-dismiss-btn")
                    .cursor_pointer()
                    .flex_shrink_0()
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(GestuRadius::SMALL))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(argb_to_hsla(palette.surface_container_high)))
                    .on_click(move |_, _, app| {
                        ctrl_dismiss.settings.dismiss_tip(tip_id);
                        app.refresh_windows();
                    })
                    .child(icon(
                        IconName::X,
                        px(12.0),
                        argb_to_hsla(palette.on_surface_variant),
                    )),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dismissed(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn chosen_id(
        dismissed: &HashSet<String>,
        has_review: bool,
        has_any_task: bool,
    ) -> Option<&'static str> {
        choose_tip(dismissed, has_review, has_any_task).map(|t| t.id)
    }

    #[test]
    fn all_tips_are_in_priority_order_with_exact_ids() {
        let ids: Vec<&str> = ALL_TIPS.iter().map(|t| t.id).collect();
        assert_eq!(
            ids,
            vec!["tip.first_review", "tip.worktree_copy", "tip.access_levels"]
        );
    }

    #[test]
    fn tip_texts_are_exact() {
        assert_eq!(
            TIP_FIRST_REVIEW.text,
            "A job is finished and waiting. Open it in Projects to read what Gestu did \u{2014} changes stay in the safe copy until you keep them."
        );
        assert_eq!(
            TIP_WORKTREE_COPY.text,
            "Gestu made a safe copy of your folder for this job \u{2014} that's a worktree. Your original is untouched."
        );
        assert_eq!(
            TIP_ACCESS_LEVELS.text,
            "New here? Safe, Standard and Full access control what a job may do. Standard is the everyday choice. Press ? for plain explanations."
        );
        assert_eq!(LEARN_MORE_LABEL, "Learn more");
    }

    #[test]
    fn tip_texts_are_at_most_40_words() {
        for tip in ALL_TIPS {
            let n = tip.text.split_whitespace().count();
            assert!(n <= 40, "{} has {n} words", tip.id);
        }
    }

    #[test]
    fn priority_is_review_then_worktree_then_access() {
        let none = dismissed(&[]);
        assert_eq!(chosen_id(&none, true, true), Some("tip.first_review"));
        assert_eq!(chosen_id(&none, true, false), Some("tip.first_review"));
        assert_eq!(chosen_id(&none, false, true), Some("tip.worktree_copy"));
        assert_eq!(chosen_id(&none, false, false), Some("tip.access_levels"));
    }

    #[test]
    fn dismissal_falls_through_to_next_triggered_tip() {
        // First dismissed: worktree copy when a job exists…
        assert_eq!(
            chosen_id(&dismissed(&["tip.first_review"]), true, true),
            Some("tip.worktree_copy")
        );
        // …otherwise the always-on access tip.
        assert_eq!(
            chosen_id(&dismissed(&["tip.first_review"]), true, false),
            Some("tip.access_levels")
        );
        assert_eq!(
            chosen_id(
                &dismissed(&["tip.first_review", "tip.worktree_copy"]),
                true,
                true
            ),
            Some("tip.access_levels")
        );
        // Worktree dismissed with no review pending: access tip.
        assert_eq!(
            chosen_id(&dismissed(&["tip.worktree_copy"]), false, true),
            Some("tip.access_levels")
        );
    }

    #[test]
    fn dismissing_everything_yields_no_tip() {
        let all = dismissed(&[
            "tip.first_review",
            "tip.worktree_copy",
            "tip.access_levels",
        ]);
        assert_eq!(chosen_id(&all, true, true), None);
        assert_eq!(chosen_id(&all, false, false), None);
        // Access tip dismissed alone, nothing triggered: nothing shows.
        assert_eq!(
            chosen_id(&dismissed(&["tip.access_levels"]), false, false),
            None
        );
    }

    #[test]
    fn unrelated_dismissed_ids_do_not_affect_choice() {
        assert_eq!(
            chosen_id(&dismissed(&["tip.something_else"]), false, false),
            Some("tip.access_levels")
        );
        assert_eq!(
            chosen_id(&dismissed(&[""]), true, true),
            Some("tip.first_review")
        );
    }
}
