//! Command palette (S6b): Ctrl+K "jump to anything". A centered modal
//! card (help-overlay pattern: backdrop click-close, card stop-propagation,
//! Esc handled by the shell) with a shell-owned search input and a ranked
//! entry list. This module owns the pure ranking + file-walking logic and
//! the rendering; `GestuShell` owns the open state, the search input, the
//! entry list, and every activation side effect.
//!
//! Ranking is substring tiers ONLY (no fuzzy/subsequence matching):
//! label-prefix > word-boundary substring > plain substring, case-insensitive.
//! An empty query shows boosted entries first (stable), capped at
//! [`MAX_ENTRIES`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::icons::{IconName, icon};
use crate::state::AppRoute;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla};
use crate::ui::tokens::{
    EmbossedVariant, GestuRadius, GestuSpacing, bar_hairline, card_plate, keycap_badge,
    modal_backdrop, recessed_well, style_embossed_surface,
};

/// Search input placeholder (set on the shell-owned input at construction).
pub const PALETTE_PLACEHOLDER: &str = "Jump to anything\u{2026}";
/// Maximum rows the ranked list ever returns/shows.
pub const MAX_ENTRIES: usize = 24;
/// Maximum directory depth the project file walker descends (root's
/// direct children are depth 1; files at depth 6 are included).
pub const MAX_WALK_DEPTH: usize = 6;
/// Directories the file walker never descends into.
pub const SKIP_WALK_DIRS: [&str; 4] = [".git", "target", "node_modules", ".gestu-worktrees"];
/// Chip shown on awaiting-review task entries.
pub const REVIEW_CHIP: &str = "Needs review";
/// Chip shown on file entries.
pub const FILE_CHIP: &str = "File";

/// What activating an entry does. The shell owns the side effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    GotoRoute(AppRoute),
    NewProject,
    NewJob,
    OpenHelp,
    OpenProject(String),
    OpenReviewTask { project_id: String, task_id: String },
    OpenConversation(String),
    OpenFile { project_id: String, path: String },
}

/// One palette row: visible label, optional right-aligned chip, a boost
/// flag (boosted entries sort first on an empty query and win tier ties),
/// and the action activation runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteEntry {
    pub label: String,
    pub chip: Option<String>,
    pub boost: bool,
    pub action: PaletteAction,
}

impl PaletteEntry {
    pub fn new(label: impl Into<String>, action: PaletteAction) -> Self {
        Self {
            label: label.into(),
            chip: None,
            boost: false,
            action,
        }
    }

    pub fn with_chip(mut self, chip: impl Into<String>) -> Self {
        self.chip = Some(chip.into());
        self
    }

    pub fn with_boost(mut self, boost: bool) -> Self {
        self.boost = boost;
        self
    }
}

/// Route rows in display order: (route, label, chord chip). The chips are
/// the existing shell chords (Ctrl+1/2/3/4, Ledger Ctrl+5, Projects
/// Ctrl+7, Settings Ctrl+,) — Ctrl+6 is deliberately unbound.
pub const ROUTE_ENTRIES: [(AppRoute, &str, &str); 7] = [
    (AppRoute::Chat, "Chat", "Ctrl+1"),
    (AppRoute::Today, "Today", "Ctrl+2"),
    (AppRoute::Studio, "Studio", "Ctrl+3"),
    (AppRoute::Harness, "Harness", "Ctrl+4"),
    (AppRoute::Projects, "Projects", "Ctrl+7"),
    (AppRoute::Ledger, "Ledger", "Ctrl+5"),
    (AppRoute::Settings, "Settings", "Ctrl+,"),
];

/// Open/selected state plus the entry list captured when the palette was
/// opened. Owned by the shell behind `Arc<Mutex<..>>` (the `HelpState`
/// precedent); the search text lives in the shell-owned input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PaletteState {
    pub open: bool,
    pub selected: usize,
    pub entries: Vec<PaletteEntry>,
}

impl PaletteState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Match tier for `needle` (already trimmed + lowercased, non-empty)
/// inside `label_lower`: 0 = label prefix, 1 = word-boundary substring
/// (a match preceded by a non-alphanumeric char), 2 = any substring.
/// Substring tiers only — no fuzzy subsequence matching.
fn match_tier(label_lower: &str, needle: &str) -> Option<u8> {
    if label_lower.starts_with(needle) {
        return Some(0);
    }
    let mut tier2 = false;
    for (idx, _) in label_lower.match_indices(needle) {
        tier2 = true;
        let prev = label_lower[..idx].chars().next_back();
        if prev.is_some_and(|c| !c.is_alphanumeric()) {
            return Some(1);
        }
    }
    if tier2 { Some(2) } else { None }
}

/// Rank `entries` for `query`, capped at [`MAX_ENTRIES`].
///
/// Empty (or whitespace-only) query: stable sort by `!boost` so boosted
/// entries come first in their original relative order, then the rest in
/// document order (the shell builds routes first, so they lead the rest).
///
/// Non-empty query: case-insensitive substring tiers (label-prefix >
/// word-boundary > substring; non-matches dropped), tie-broken by boost,
/// then original order. Substring tiers only — no fuzzy matching.
pub fn rank_entries(query: &str, entries: Vec<PaletteEntry>) -> Vec<PaletteEntry> {
    let needle = query.trim().to_ascii_lowercase();
    let mut indexed: Vec<(usize, PaletteEntry)> = entries.into_iter().enumerate().collect();
    if needle.is_empty() {
        // Vec::sort_by is stable, so equal keys keep document order.
        indexed.sort_by_key(|(_, e)| !e.boost);
    } else {
        let mut tiered: Vec<(u8, usize, PaletteEntry)> = Vec::new();
        for (idx, entry) in indexed {
            let label_lower = entry.label.to_ascii_lowercase();
            if let Some(tier) = match_tier(&label_lower, &needle) {
                tiered.push((tier, idx, entry));
            }
        }
        tiered.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(b.2.boost.cmp(&a.2.boost))
                .then(a.1.cmp(&b.1))
        });
        let mut out: Vec<PaletteEntry> = tiered.into_iter().map(|(_, _, e)| e).collect();
        out.truncate(MAX_ENTRIES);
        return out;
    }
    let mut out: Vec<PaletteEntry> = indexed.into_iter().map(|(_, e)| e).collect();
    out.truncate(MAX_ENTRIES);
    out
}

/// Wrap-around selection step for ↑/↓: returns the new index, or 0 when
/// the list is empty.
pub fn step_selection(selected: usize, len: usize, down: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if down {
        (selected + 1) % len
    } else if selected == 0 {
        len - 1
    } else {
        selected - 1
    }
}

/// Walk `root` collecting relative file paths (with `/` separators),
/// depth ≤ [`MAX_WALK_DEPTH`], skipping `.git` / `target` /
/// `node_modules` / `.gestu-worktrees`, stopping at `cap` entries.
/// Entries within each directory are visited in name order so the result
/// is deterministic; unreadable directories are skipped silently.
/// Symlinks are not followed: a symlink (even to a directory) is reported
/// as a file entry, never descended into.
pub fn walk_project_files(root: &Path, cap: usize) -> Vec<String> {
    if cap == 0 || !root.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    walk_dir(root, root, 1, cap, &mut out);
    out
}

fn walk_dir(root: &Path, dir: &Path, depth: usize, cap: usize, out: &mut Vec<String>) {
    if out.len() >= cap || depth > MAX_WALK_DEPTH {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<std::fs::DirEntry> = read_dir.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        if out.len() >= cap {
            return;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if SKIP_WALK_DIRS.contains(&name.as_str()) {
                continue;
            }
            if depth < MAX_WALK_DEPTH {
                walk_dir(root, &entry.path(), depth + 1, cap, out);
            }
        } else if let Ok(rel) = entry.path().strip_prefix(root) {
            out.push(relative_slash_path(rel));
        }
    }
}

fn relative_slash_path(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Actions the shell wires to its `PaletteState` slot.
pub struct PaletteCallbacks {
    pub on_close: Arc<dyn Fn(&mut App) + 'static>,
    pub on_activate: Arc<dyn Fn(PaletteAction, &mut Window, &mut App) + 'static>,
}

/// Modal palette overlay (lightbox pattern): backdrop click closes, the
/// card stops propagation so clicks inside don't close it, and the shell's
/// key handler owns ↑/↓/Enter/Esc. Returns `None` when closed so the shell
/// can `when_some` it and count it in `widgets_covered`.
#[allow(clippy::too_many_arguments)]
pub fn render_palette_overlay(
    open: bool,
    palette: &GestuPalette,
    search: &Entity<InputState>,
    entries: &[PaletteEntry],
    selected: usize,
    callbacks: &PaletteCallbacks,
) -> Option<AnyElement> {
    if !open {
        return None;
    }
    let on_close_bg = callbacks.on_close.clone();

    let mut list = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .px(px(GestuSpacing::SM))
        .py(px(GestuSpacing::SM))
        .flex()
        .flex_col()
        .gap(px(3.0));
    for (idx, entry) in entries.iter().enumerate() {
        list = list.child(palette_row(
            entry,
            idx == selected,
            palette,
            &callbacks.on_activate,
        ));
    }

    Some(
        modal_backdrop(palette)
            .id("palette-backdrop")
            .flex()
            .items_center()
            .justify_center()
            .p(px(24.0))
            .on_click(move |_, _, app| on_close_bg(app))
            .child(
                card_plate(palette)
                    .id("palette-card")
                    .w(px(560.0))
                    .max_h(px(480.0))
                    .rounded(px(GestuRadius::SHEET))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .on_click(|_, _, app| app.stop_propagation())
                    .child(
                        div()
                            .w_full()
                            .px(px(GestuSpacing::LG))
                            .py(px(GestuSpacing::MD))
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
                                    )
                                    .child(keycap_badge("Esc", palette)),
                            ),
                    )
                    .child(bar_hairline(palette))
                    .child(list),
            )
            .into_any_element(),
    )
}

fn palette_row(
    entry: &PaletteEntry,
    is_selected: bool,
    palette: &GestuPalette,
    on_activate: &Arc<dyn Fn(PaletteAction, &mut Window, &mut App) + 'static>,
) -> AnyElement {
    let on_activate = on_activate.clone();
    let action = entry.action.clone();
    let variant = if is_selected {
        EmbossedVariant::Tonal
    } else {
        EmbossedVariant::Ghost
    };
    let label_color = if is_selected {
        argb_to_hsla(palette.on_secondary_container)
    } else {
        argb_to_hsla(palette.on_background)
    };
    let mut row = div()
        .id(SharedString::from(format!("palette-row-{}", entry.label)))
        .w_full()
        .min_w_0()
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(GestuRadius::CONTROL))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(GestuSpacing::MD))
        .on_click(move |_, window, app| on_activate(action.clone(), window, app))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(13.5))
                .font_weight(if is_selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .text_color(label_color)
                .child(entry.label.clone()),
        );
    if let Some(chip) = &entry.chip {
        let chip_el = if chip.contains('+') {
            keycap_badge(chip.clone(), palette)
        } else if chip == REVIEW_CHIP {
            div()
                .flex_shrink_0()
                .px(px(7.0))
                .py(px(2.0))
                .rounded(px(GestuRadius::PILL))
                .bg(argb_alpha(palette.primary, if palette.dark { 0.18 } else { 0.14 }))
                .border_1()
                .border_color(argb_alpha(palette.primary, 0.42))
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb_to_hsla(palette.primary))
                .child(chip.clone())
        } else {
            div()
                .flex_shrink_0()
                .px(px(7.0))
                .py(px(2.0))
                .rounded(px(GestuRadius::SNUG))
                .bg(argb_to_hsla(palette.surface_container_high))
                .border_1()
                .border_color(argb_alpha(palette.outline_variant, 0.70))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(chip.clone())
        };
        row = row.child(chip_el);
    }
    style_embossed_surface(row, variant, palette, false).into_any_element()
}

/// Absolute path for a walked relative path (kept for the shell's
/// `OpenFile` activation; `Path::join` on the project root).
pub fn join_relative(root: &Path, rel: &str) -> PathBuf {
    root.join(rel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    fn entry(label: &str, boost: bool) -> PaletteEntry {
        PaletteEntry {
            label: label.to_string(),
            chip: None,
            boost,
            action: PaletteAction::OpenHelp,
        }
    }

    fn labels(entries: &[PaletteEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.label.as_str()).collect()
    }

    #[test]
    fn empty_query_boosts_first_stable_then_document_order() {
        let ranked = rank_entries(
            "",
            vec![
                entry("Chat", false),
                entry("Fix bug", true),
                entry("Today", false),
                entry("Review jobs", true),
            ],
        );
        assert_eq!(
            labels(&ranked),
            vec!["Fix bug", "Review jobs", "Chat", "Today"]
        );
    }

    #[test]
    fn whitespace_query_is_empty_query() {
        let ranked = rank_entries("   ", vec![entry("Chat", false), entry("Fix bug", true)]);
        assert_eq!(labels(&ranked), vec!["Fix bug", "Chat"]);
    }

    #[test]
    fn tiers_prefix_then_word_boundary_then_substring() {
        let ranked = rank_entries(
            "rev",
            vec![
                entry("Preview pane", false),  // substring only
                entry("Review jobs", false),   // prefix
                entry("Open review", false),   // word boundary (space)
                entry("src/review.rs", false), // word boundary (/)
                entry("Unrelated", false),     // no match
            ],
        );
        assert_eq!(
            labels(&ranked),
            vec![
                "Review jobs",
                "Open review",
                "src/review.rs",
                "Preview pane"
            ]
        );
    }

    #[test]
    fn ranking_is_case_insensitive_and_boost_wins_within_a_tier() {
        let ranked = rank_entries(
            "REVIEW",
            vec![
                entry("review later", false),
                entry("Review now", true),
                entry("REVIEW PAGE", false),
            ],
        );
        assert_eq!(
            labels(&ranked),
            vec!["Review now", "review later", "REVIEW PAGE"]
        );
    }

    #[test]
    fn boost_does_not_beat_a_better_tier() {
        let ranked = rank_entries("rev", vec![entry("Preview", true), entry("Review", false)]);
        assert_eq!(labels(&ranked), vec!["Review", "Preview"]);
    }

    #[test]
    fn no_fuzzy_subsequence_matching() {
        // "rvw" is a subsequence of "Review" but not a substring: no match.
        assert!(rank_entries("rvw", vec![entry("Review jobs", true)]).is_empty());
        assert!(rank_entries("zzzz", vec![entry("Review jobs", true)]).is_empty());
    }

    #[test]
    fn ranking_caps_at_24() {
        let entries: Vec<PaletteEntry> = (0..40)
            .map(|i| entry(&format!("item {i}"), false))
            .collect();
        assert_eq!(rank_entries("item", entries.clone()).len(), 24);
        assert_eq!(rank_entries("", entries).len(), 24);
    }

    #[test]
    fn selection_steps_wrap_and_handle_empty() {
        assert_eq!(step_selection(0, 3, true), 1);
        assert_eq!(step_selection(2, 3, true), 0);
        assert_eq!(step_selection(0, 3, false), 2);
        assert_eq!(step_selection(1, 3, false), 0);
        assert_eq!(step_selection(5, 0, true), 0);
        assert_eq!(step_selection(5, 0, false), 0);
    }

    #[test]
    fn route_chips_are_exact() {
        let chips: Vec<(&str, &str)> = ROUTE_ENTRIES
            .iter()
            .map(|(route, _label, chip)| (route.as_str(), *chip))
            .collect();
        assert_eq!(
            chips,
            vec![
                ("chat", "Ctrl+1"),
                ("today", "Ctrl+2"),
                ("studio", "Ctrl+3"),
                ("harness", "Ctrl+4"),
                ("projects", "Ctrl+7"),
                ("ledger", "Ctrl+5"),
                ("settings", "Ctrl+,"),
            ]
        );
        let labels: Vec<&str> = ROUTE_ENTRIES.iter().map(|(_, l, _)| *l).collect();
        assert_eq!(
            labels,
            vec![
                "Chat", "Today", "Studio", "Harness", "Projects", "Ledger", "Settings"
            ]
        );
    }

    #[test]
    fn placeholder_and_chips_are_exact() {
        assert_eq!(PALETTE_PLACEHOLDER, "Jump to anything\u{2026}");
        assert_eq!(REVIEW_CHIP, "Needs review");
        assert_eq!(FILE_CHIP, "File");
        assert_eq!(MAX_ENTRIES, 24);
    }

    static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_tree() -> PathBuf {
        let n = TEMP_COUNTER.fetch_add(1, AtomicOrdering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "gestu-palette-walk-test-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp tree");
        root
    }

    #[test]
    fn walker_collects_relative_paths_skips_dirs_and_bounds_depth_and_cap() {
        let root = temp_tree();
        let write = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).expect("mkdir");
            std::fs::write(&p, "x").expect("write file");
        };
        write("a.rs");
        write("src/main.rs");
        write("src/deep/nested/file.rs");
        // Depth 7 file (a/b/c/d/e/f/g.rs): beyond MAX_WALK_DEPTH.
        write("a/b/c/d/e/f/g.rs");
        // Depth 6 file: included.
        write("a/b/c/d/e/deep6.rs");
        // Skipped directories at multiple levels.
        write(".git/config");
        write("target/debug/build.rs");
        write("node_modules/pkg/index.js");
        write(".gestu-worktrees/wt/file.rs");
        write("src/target/skip.rs");

        let files = walk_project_files(&root, 100);
        assert!(files.contains(&"a.rs".to_string()), "got {files:?}");
        assert!(files.contains(&"src/main.rs".to_string()), "got {files:?}");
        assert!(
            files.contains(&"src/deep/nested/file.rs".to_string()),
            "got {files:?}"
        );
        assert!(
            files.contains(&"a/b/c/d/e/deep6.rs".to_string()),
            "got {files:?}"
        );
        assert!(
            !files.contains(&"a/b/c/d/e/f/g.rs".to_string()),
            "depth 7 must be excluded: {files:?}"
        );
        for skipped in [
            ".git/config",
            "target/debug/build.rs",
            "node_modules/pkg/index.js",
        ] {
            assert!(
                !files.iter().any(|f| f == skipped),
                "{skipped} in {files:?}"
            );
        }
        assert!(
            !files.iter().any(|f| f.contains(".gestu-worktrees")),
            "got {files:?}"
        );
        assert!(
            !files.iter().any(|f| f.contains("src/target")),
            "got {files:?}"
        );
        assert!(
            files.iter().all(|f| !f.contains('\\')),
            "slash only: {files:?}"
        );

        // Cap honored.
        assert_eq!(walk_project_files(&root, 2).len(), 2);
        assert!(walk_project_files(&root, 0).is_empty());
        // Missing / non-dir roots yield nothing, silently.
        assert!(walk_project_files(&root.join("does-not-exist"), 10).is_empty());
        assert!(walk_project_files(&root.join("a.rs"), 10).is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }
}
