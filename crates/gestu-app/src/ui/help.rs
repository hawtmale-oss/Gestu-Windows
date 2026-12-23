//! Help overlay (S3d): the ONE screen where words are allowed, and still
//! terse. Plain, layman glossary ("Words Gestu uses") + honest recipes
//! ("Common jobs") for flows that exist today. Search filters by
//! case-insensitive substring over term + body + keywords.
//!
//! Ownership: `GestuShell` owns `help_search: Entity<InputState>`
//! (mirroring `sidebar_search`) and a `HelpState`; this module only
//! renders. Modal shape mirrors the shell lightbox/quota modals:
//! absolute inset backdrop click-close, card stop-propagation, Esc
//! close handled by the shell key handler.

use std::sync::Arc;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, px,
};

use crate::icons::{IconName, icon};
use crate::theme::{GestuPalette, argb_to_hsla};
use crate::ui::tokens::{
    EmbossedVariant, GestuRadius, GestuSpacing, bar_hairline, card_plate, embossed_button,
    modal_backdrop, recessed_well, section_icon_tile,
};

/// Overlay title.
pub const HELP_TITLE: &str = "Help";
/// Glossary section heading.
pub const GLOSSARY_TITLE: &str = "Words Gestu uses";
/// Recipes section heading.
pub const RECIPES_TITLE: &str = "Common jobs";
/// Header close button label (same wording as the lightbox).
pub const CLOSE_LABEL: &str = "Close (Esc)";
/// Search input placeholder (set on the shell-owned input at construction).
pub const HELP_SEARCH_PLACEHOLDER: &str = "Search help...";

/// Open/closed state for the overlay. Owned by the shell behind
/// `Arc<Mutex<..>>`; the search text lives in the shell-owned
/// `help_search` input, read here via the `query` argument.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HelpState {
    pub open: bool,
}

impl HelpState {
    pub fn new() -> Self {
        Self { open: false }
    }
}

/// One help entry: a term (or recipe name), its layman body, and
/// lowercase search keywords (not shown to the user).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub term: &'static str,
    pub body: &'static str,
    pub keywords: &'static str,
}

/// The glossary, in display order. Bodies are locked by test:
/// each is at most 35 words.
pub fn glossary() -> &'static [Entry] {
    &[
        Entry {
            term: "Worktree",
            body: "A safe copy of your project folder made for one job. Your original folder is untouched until you choose Keep.",
            keywords: "copy safe folder worktree branch",
        },
        Entry {
            term: "Job",
            body: "One piece of work in a project, such as fixing a bug. Each job runs in its own safe copy.",
            keywords: "task job work dispatch bug",
        },
        Entry {
            term: "Review changes",
            body: "See exactly what a job changed, file by file, in plain lines. Nothing is kept until you tap Keep.",
            keywords: "diff changes review files lines",
        },
        Entry {
            term: "Branch",
            body: "A named line of saved versions of your project. Each job gets its own branch so parallel jobs don't collide.",
            keywords: "branch versions git parallel",
        },
        Entry {
            term: "Model",
            body: "The AI brain doing the job. Gestu picks a good all-rounder by default; you can change it in Settings.",
            keywords: "model ai brain settings provider",
        },
        Entry {
            term: "Tokens and cost",
            body: "Tokens are how the AI counts text \u{2014} more text costs more. Gestu estimates cost per job and Standard mode asks before spending more.",
            keywords: "tokens cost price spending usage",
        },
        Entry {
            term: "Access levels",
            body: "Safe: look and suggest only. Standard: edits only in your folder and asks first. Full access: can do anything \u{2014} pick only if you understand the risks.",
            keywords: "access safe standard full permission preset",
        },
        Entry {
            term: "Permission",
            body: "When a job needs to do something bigger \u{2014} run a command or reach the internet \u{2014} Gestu asks here first. Unanswered asks expire as No.",
            keywords: "permission approve ask command internet consent",
        },
        Entry {
            term: "Side chat",
            body: "A quick question pane. It borrows this chat for context but never changes it \u{2014} close it and nothing is saved.",
            keywords: "side chat quick question ephemeral context",
        },
        Entry {
            term: "Project",
            body: "A folder Gestu may work in, plus every job started in it.",
            keywords: "project folder jobs",
        },
        Entry {
            term: "Voice conversation",
            body: "Press F9 (or the voice button) and just talk: Gestu listens, answers out loud, then listens again. Choose End to switch off the mic. With always-on wake words enabled, F9 returns to standby.",
            keywords: "voice talk speak hands-free f9 microphone listen aloud",
        },
    ]
}

/// "Common jobs" recipes: honest to today's flows only (Projects
/// dispatch + Needs review reading; Projects scheduling).
pub fn recipes() -> &'static [Entry] {
    &[
        Entry {
            term: "Fix a bug",
            body: "Projects \u{2192} pick a folder \u{2192} describe the bug \u{2192} Start job \u{2192} review the changes when it finishes.",
            keywords: "fix bug projects start job",
        },
        Entry {
            term: "Review before keeping",
            body: "Finished jobs wait in Projects under Needs review. Open one to read the diff, leave notes for the agent, then Keep, Ask for changes, or Undo.",
            keywords: "review finished needs review read keeping undo ask",
        },
        Entry {
            term: "Run something every day",
            body: "In Projects, the Scheduled section runs jobs on a timetable. Gestu runs them only within the access level you pick.",
            keywords: "schedule recurring daily projects access",
        },
    ]
}

fn matches_query(entry: &Entry, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    entry.term.to_ascii_lowercase().contains(needle_lower)
        || entry.body.to_ascii_lowercase().contains(needle_lower)
        || entry.keywords.to_ascii_lowercase().contains(needle_lower)
}

fn filter_from(entries: &'static [Entry], query: &str) -> Vec<Entry> {
    let needle = query.trim().to_ascii_lowercase();
    entries
        .iter()
        .copied()
        .filter(|e| matches_query(e, &needle))
        .collect()
}

/// Glossary entries matching `query` (case-insensitive substring over
/// term + body + keywords). Empty query returns the whole glossary.
pub fn filter_entries(query: &str) -> Vec<Entry> {
    filter_from(glossary(), query)
}

/// Recipe entries matching `query`, same matching as [`filter_entries`].
pub fn filter_recipes(query: &str) -> Vec<Entry> {
    filter_from(recipes(), query)
}

/// Actions the shell wires to its `HelpState` slot.
pub struct HelpCallbacks {
    pub on_close: Arc<dyn Fn(&mut App) + 'static>,
}

/// Modal help overlay (lightbox pattern): backdrop click closes, the
/// card stops propagation so clicks inside don't close it, and the
/// shell's Esc handler closes it (order: lightbox, then help, then
/// menus). Returns `None` when closed so the shell can `when_some` it
/// and count it in `widgets_covered`.
pub fn render_help_overlay(
    open: bool,
    palette: &GestuPalette,
    search: &Entity<InputState>,
    query: &str,
    callbacks: &HelpCallbacks,
) -> Option<AnyElement> {
    if !open {
        return None;
    }
    let on_close_bg = callbacks.on_close.clone();
    let on_close_btn = callbacks.on_close.clone();

    let mut list = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .px(px(GestuSpacing::XL))
        .py(px(GestuSpacing::MD))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::LG));

    let glossary_hits = filter_entries(query);
    if !glossary_hits.is_empty() {
        list = list.child(section(GLOSSARY_TITLE, &glossary_hits, palette));
    }
    let recipe_hits = filter_recipes(query);
    if !recipe_hits.is_empty() {
        list = list.child(section(RECIPES_TITLE, &recipe_hits, palette));
    }

    Some(
        modal_backdrop(palette)
            .id("help-backdrop")
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .on_click(move |_, _, app| on_close_bg(app))
            .child(
                card_plate(palette)
                    .id("help-card")
                    .w(px(600.0))
                    .h(px(560.0))
                    .max_h(px(560.0))
                    .rounded(px(GestuRadius::SHEET))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .on_click(|_, _, app| app.stop_propagation())
                    .child(
                        div()
                            .w_full()
                            .px(px(GestuSpacing::XL))
                            .py(px(GestuSpacing::MD))
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(GestuSpacing::MD))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(GestuSpacing::CONTROL))
                                    .child(section_icon_tile(
                                        IconName::CircleQuestionMark,
                                        30.0,
                                        15.0,
                                        palette,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(15.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .child(HELP_TITLE),
                                    ),
                            )
                            .child(
                                embossed_button(
                                    "help-close-btn",
                                    CLOSE_LABEL,
                                    Some(IconName::X),
                                    EmbossedVariant::Neutral,
                                    palette,
                                    false,
                                )
                                .h(px(30.0))
                                .px(px(10.0))
                                .text_size(px(12.0))
                                .on_click(move |_, _, app| on_close_btn(app)),
                            ),
                    )
                    .child(bar_hairline(palette))
                    .child(
                        div()
                            .w_full()
                            .px(px(GestuSpacing::XL))
                            .pt(px(GestuSpacing::MD))
                            .child(
                                recessed_well(palette)
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(icon(
                                        IconName::Search,
                                        px(14.0),
                                        argb_to_hsla(palette.on_surface_variant),
                                    ))
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(search).appearance(false).bordered(false),
                                        ),
                                    ),
                            ),
                    )
                    .child(list),
            )
            .into_any_element(),
    )
}

fn section(title: &'static str, entries: &[Entry], palette: &GestuPalette) -> AnyElement {
    let mut col = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::SM))
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(title),
        );
    for entry in entries {
        col = col.child(entry_row(entry, palette));
    }
    col.into_any_element()
}

fn entry_row(entry: &Entry, palette: &GestuPalette) -> AnyElement {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.on_background))
                .child(entry.term),
        )
        .child(
            div()
                .text_size(px(12.5))
                .line_height(px(18.0))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(entry.body),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word_count(s: &str) -> usize {
        s.split_whitespace().count()
    }

    #[test]
    fn glossary_has_exact_terms_in_order() {
        let terms: Vec<&str> = glossary().iter().map(|e| e.term).collect();
        assert_eq!(
            terms,
            vec![
                "Worktree",
                "Job",
                "Review changes",
                "Branch",
                "Model",
                "Tokens and cost",
                "Access levels",
                "Permission",
                "Side chat",
                "Project",
                "Voice conversation",
            ]
        );
        assert_eq!(glossary().len(), 11);
    }

    #[test]
    fn recipes_have_exact_terms_in_order() {
        let terms: Vec<&str> = recipes().iter().map(|e| e.term).collect();
        assert_eq!(
            terms,
            vec![
                "Fix a bug",
                "Review before keeping",
                "Run something every day"
            ]
        );
        assert_eq!(recipes().len(), 3);
    }

    #[test]
    fn every_body_is_at_most_35_words() {
        for entry in glossary().iter().chain(recipes()) {
            let n = word_count(entry.body);
            assert!(
                n <= 35,
                "{} body has {n} words: {:?}",
                entry.term,
                entry.body
            );
            assert!(!entry.term.trim().is_empty());
            assert!(!entry.body.trim().is_empty());
        }
    }

    #[test]
    fn glossary_bodies_are_exact() {
        let by_term = |term: &str| glossary().iter().find(|e| e.term == term).unwrap().body;
        assert_eq!(
            by_term("Worktree"),
            "A safe copy of your project folder made for one job. Your original folder is untouched until you choose Keep."
        );
        assert_eq!(
            by_term("Job"),
            "One piece of work in a project, such as fixing a bug. Each job runs in its own safe copy."
        );
        assert_eq!(
            by_term("Review changes"),
            "See exactly what a job changed, file by file, in plain lines. Nothing is kept until you tap Keep."
        );
        assert_eq!(
            by_term("Branch"),
            "A named line of saved versions of your project. Each job gets its own branch so parallel jobs don't collide."
        );
        assert_eq!(
            by_term("Model"),
            "The AI brain doing the job. Gestu picks a good all-rounder by default; you can change it in Settings."
        );
        assert_eq!(
            by_term("Tokens and cost"),
            "Tokens are how the AI counts text \u{2014} more text costs more. Gestu estimates cost per job and Standard mode asks before spending more."
        );
        assert_eq!(
            by_term("Access levels"),
            "Safe: look and suggest only. Standard: edits only in your folder and asks first. Full access: can do anything \u{2014} pick only if you understand the risks."
        );
        assert_eq!(
            by_term("Permission"),
            "When a job needs to do something bigger \u{2014} run a command or reach the internet \u{2014} Gestu asks here first. Unanswered asks expire as No."
        );
        assert_eq!(
            by_term("Project"),
            "A folder Gestu may work in, plus every job started in it."
        );
    }

    #[test]
    fn recipe_bodies_are_exact() {
        let by_term = |term: &str| recipes().iter().find(|e| e.term == term).unwrap().body;
        assert_eq!(
            by_term("Fix a bug"),
            "Projects \u{2192} pick a folder \u{2192} describe the bug \u{2192} Start job \u{2192} review the changes when it finishes."
        );
        assert_eq!(
            by_term("Review before keeping"),
            "Finished jobs wait in Projects under Needs review. Open one to read the diff, leave notes for the agent, then Keep, Ask for changes, or Undo."
        );
        assert_eq!(
            by_term("Run something every day"),
            "In Projects, the Scheduled section runs jobs on a timetable. Gestu runs them only within the access level you pick."
        );
    }

    #[test]
    fn filter_empty_query_returns_everything() {
        assert_eq!(filter_entries("").len(), 11);
        assert_eq!(filter_entries("   ").len(), 11);
        assert_eq!(filter_recipes("").len(), 3);
    }

    #[test]
    fn filter_is_case_insensitive_substring_over_term_body_keywords() {
        let hits: Vec<&str> = filter_entries("WORKTREE").iter().map(|e| e.term).collect();
        assert_eq!(hits, vec!["Worktree"]);

        // Body substring: both entries mention a safe copy.
        let hits: Vec<&str> = filter_entries("safe copy").iter().map(|e| e.term).collect();
        assert_eq!(hits, vec!["Worktree", "Job"]);

        // Keyword-only hit ("diff" appears only in keywords).
        let hits: Vec<&str> = filter_entries("diff").iter().map(|e| e.term).collect();
        assert_eq!(hits, vec!["Review changes"]);

        assert!(filter_entries("zzzz-no-match").is_empty());
        assert!(filter_recipes("zzzz-no-match").is_empty());
    }

    #[test]
    fn filter_recipes_matches_recipe_text() {
        let hits: Vec<&str> = filter_recipes("bug").iter().map(|e| e.term).collect();
        assert_eq!(hits, vec!["Fix a bug"]);
        let hits: Vec<&str> = filter_recipes("schedule").iter().map(|e| e.term).collect();
        assert_eq!(hits, vec!["Run something every day"]);
    }

    #[test]
    fn help_state_defaults_closed() {
        assert!(!HelpState::new().open);
        assert!(!HelpState::default().open);
    }

    #[test]
    fn section_and_control_strings_are_exact() {
        assert_eq!(HELP_TITLE, "Help");
        assert_eq!(GLOSSARY_TITLE, "Words Gestu uses");
        assert_eq!(RECIPES_TITLE, "Common jobs");
        assert_eq!(CLOSE_LABEL, "Close (Esc)");
        assert_eq!(HELP_SEARCH_PLACEHOLDER, "Search help...");
    }
}
