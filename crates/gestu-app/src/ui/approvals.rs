//! Global Approve Center: every queued consent request across all five
//! gates (action / root / memory / plan / soul), oldest-first within each
//! gate (gate order matches `ConsentGates::pending_queue()`).
//!
//! Chat keeps its existing single-banner rendering; the shell mounts this
//! center on every other route so approvals raised by Harness / Projects /
//! background work are visible (and answerable by id, not just the head
//! entry) outside Chat. Esc never dismisses an entry here: a queued request
//! resolves only via Approve/Deny or its gate timeout (deny-by-timeout).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use gestu_tools::gates::{
    ConsentGates, MemoryConsentOutcome, PendingQueueEntry, PlanApprovalDecision,
    PlanApprovalRequest,
};
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::{
    AnyElement, App, AppContext as _, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::icons::{IconName, icon};
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_alpha, argb_to_hsla};
use crate::turn_runtime::{read_recover, write_recover};
use crate::ui::settings::themed_textarea_box;
use crate::ui::tokens::GestuRadius;

/// Max characters kept from a one-line summary before truncation ("…").
pub const SUMMARY_MAX_CHARS: usize = 120;

/// Plain-words label for a `PendingQueueEntry::kind` (exact kind strings are
/// set by each gate in gestu-tools `gates.rs` pending_queue()).
pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        "action" => "Permission needed",
        "root" => "Elevated permission",
        "memory" => "Review memory change",
        "plan" => "Plan approval",
        "soul" => "Update persona?",
        _ => "Permission needed",
    }
}

/// Icon for a kind, matching `kind_label`'s plain-words framing.
pub fn kind_icon(kind: &str) -> IconName {
    match kind {
        "action" => IconName::ShieldAlert,
        "root" => IconName::Key,
        "memory" => IconName::Brain,
        "plan" => IconName::ListChecks,
        "soul" => IconName::Sparkles,
        _ => IconName::Info,
    }
}

/// Collapse whitespace/newlines to single spaces and truncate to
/// `max_chars` characters (char-boundary safe), appending "…" when cut.
pub fn truncate_summary(summary: &str, max_chars: usize) -> String {
    let one_line: String = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= max_chars {
        return one_line;
    }
    let mut out: String = one_line.chars().take(max_chars).collect();
    out.push('…');
    out
}

/// One display row in the Approve Center.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: u64,
    pub kind: &'static str,
    pub label: &'static str,
    pub summary: String,
    /// S54: plan title for plan-gate rows (empty for other kinds).
    pub title: String,
    /// S12: plan steps for plan-gate rows (empty for other kinds).
    pub steps: Vec<String>,
}

/// Flatten per-gate queues into display rows. Order is preserved exactly:
/// queues in the order given (callers pass action, root, memory, plan,
/// soul — the `ConsentGates::pending_queue()` order), oldest-first within
/// each queue. Entries carry no global timestamp, so no cross-gate
/// re-sorting is possible (or attempted).
pub fn flatten_pending(queues: &[Vec<PendingQueueEntry>]) -> Vec<Row> {
    let mut rows = Vec::new();
    for queue in queues {
        for entry in queue {
            rows.push(Row {
                id: entry.id,
                kind: entry.kind,
                label: kind_label(entry.kind),
                // The scrollable approval card is the decision surface. A clipped
                // replacement or destination can hide what the user would approve.
                summary: match entry.kind {
                    "action" | "memory" | "soul" => entry.summary.clone(),
                    _ => truncate_summary(&entry.summary, SUMMARY_MAX_CHARS),
                },
                title: String::new(),
                steps: Vec::new(),
            });
        }
    }
    rows
}

/// Attach plan steps to plan rows by request id (S12 plan artifact).
pub fn attach_plan_steps(rows: &mut [Row], plan_reqs: &[gestu_tools::gates::PlanApprovalRequest]) {
    for row in rows.iter_mut() {
        if row.kind == "plan" {
            if let Some(req) = plan_reqs.iter().find(|r| r.id == row.id) {
                row.title = req.title.clone();
                row.steps = req.steps.clone();
            }
        }
    }
}

/// Rows for all five gates, in canonical gate order.
pub fn rows_for_gates(gates: &ConsentGates) -> Vec<Row> {
    let mut rows = flatten_pending(&[
        gates.action.pending_queue(),
        gates.root.pending_queue(),
        gates.memory.pending_queue(),
        gates.plan.pending_queue(),
        gates.soul.pending_queue(),
    ]);
    let plan_reqs = gates.plan.pending_requests();
    attach_plan_steps(&mut rows, &plan_reqs);
    rows
}

/// Memory approve outcome: Keep for a remember request, Forget for a
/// forget request. Deny is always Dismiss (never the destructive Forget).
pub fn memory_outcome(approved: bool, is_forget: bool) -> MemoryConsentOutcome {
    if !approved {
        MemoryConsentOutcome::Dismiss
    } else if is_forget {
        MemoryConsentOutcome::Forget
    } else {
        MemoryConsentOutcome::Keep
    }
}

/// Plan approve decision: ApproveOnce (not workspace-wide) or Cancel.
pub fn plan_decision(approved: bool) -> PlanApprovalDecision {
    if approved {
        PlanApprovalDecision::ApproveOnce
    } else {
        PlanApprovalDecision::Cancel
    }
}

/// Resolve one queued entry by id on its owning gate. Works for non-head
/// entries: every gate's `resolve`/`respond` takes any queued id.
/// `is_forget` only matters for the memory gate.
pub fn resolve_entry(gates: &ConsentGates, row: &Row, approved: bool, is_forget: bool) -> bool {
    match row.kind {
        "action" => gates.action.resolve(row.id, approved),
        "root" => gates.root.resolve(row.id, approved),
        "memory" => gates
            .memory
            .resolve(row.id, memory_outcome(approved, is_forget)),
        "plan" => gates.plan.resolve(row.id, plan_decision(approved)),
        "soul" => gates.soul.resolve(row.id, approved),
        _ => false,
    }
}

/// Resolve an action-gate entry with session-wide consent (matching the Chat banner's
/// "Allow for session" button) so repeated desktop-control or file-write actions do not prompt
/// one by one.
pub fn resolve_entry_allow_session(gates: &ConsentGates, row: &Row) -> bool {
    if row.kind != "action" {
        return false;
    }
    gates.action.respond_allow_session(row.id)
}

/// S54: shared plan-edit editor state (shell-owned text entities).
/// One instance serves both the Approve Center and the Chat banner;
/// at most one plan is being edited at a time.
#[derive(Clone)]
pub struct PlanEditorInputs {
    pub title: Entity<TextareaState>,
    pub steps: Entity<TextareaState>,
    pub editing: Arc<RwLock<Option<u64>>>,
}

impl PlanEditorInputs {
    pub fn new(window: &mut Window, cx: &mut App) -> Self {
        Self {
            title: cx.new(|cx| TextareaState::new(window, cx).placeholder("Plan title")),
            steps: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(3, 8)
                    .placeholder("Steps (one per line)")
            }),
            editing: Arc::new(RwLock::new(None)),
        }
    }

    pub fn editing_id(&self) -> Option<u64> {
        *read_recover(&self.editing)
    }

    pub fn begin(&self, window: &mut Window, cx: &mut App, req: &PlanApprovalRequest) {
        self.title
            .update(cx, |s, c| s.set_value(req.title.clone(), window, c));
        self.steps
            .update(cx, |s, c| s.set_value(req.steps.join("\n"), window, c));
        *write_recover(&self.editing) = Some(req.id);
        cx.refresh_windows();
    }

    pub fn cancel(&self, cx: &mut App) {
        *write_recover(&self.editing) = None;
        cx.refresh_windows();
    }
}

/// S54: clean edited steps text (one step per line; trim, drop blanks).
pub fn clean_edited_steps(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// Render the plan editor fields (title + steps + Approve plan / Cancel)
/// for one pending plan request. Shared by Approve Center and Chat banner.
pub fn render_plan_edit_fields(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    editor: &PlanEditorInputs,
    req: &PlanApprovalRequest,
    id_prefix: &str,
) -> AnyElement {
    let gates = ctrl.gates.clone();
    let editor_allow = editor.clone();
    let editor_cancel = editor.clone();
    let req_title_fallback = req.title.clone();
    let req_id = req.id;
    let title_ent = editor.title.clone();
    let steps_ent = editor.steps.clone();
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(themed_textarea_box(palette, Textarea::new(&editor.title)))
        .child(themed_textarea_box(palette, Textarea::new(&editor.steps)))
        .child(
            div()
                .flex()
                .flex_row()
                .gap(px(8.0))
                .child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-approve-edited")))
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::SMALL))
                        .bg(argb_to_hsla(palette.primary))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_primary))
                        .on_click(move |_, _, app| {
                            let steps =
                                clean_edited_steps(&steps_ent.read(app).value().to_string());
                            if steps.is_empty() {
                                return;
                            }
                            let mut title = title_ent.read(app).value().trim().to_string();
                            if title.is_empty() {
                                title = req_title_fallback.clone();
                            }
                            if gates.plan.resolve_edited(req_id, title, steps) {
                                *write_recover(&editor_allow.editing) = None;
                            }
                            app.refresh_windows();
                        })
                        .child("Approve plan"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-cancel-edit")))
                        .cursor_pointer()
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(GestuRadius::SMALL))
                        .bg(argb_to_hsla(palette.surface_container_high))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(argb_to_hsla(palette.on_background))
                        .on_click(move |_, _, app| {
                            editor_cancel.cancel(app);
                        })
                        .child("Cancel"),
                ),
        )
        .into_any_element()
}

/// S54: banner-styled card hosting the plan editor (Chat surface).
pub fn render_plan_edit_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    editor: &PlanEditorInputs,
    req: &PlanApprovalRequest,
    id_prefix: &str,
) -> AnyElement {
    div()
        .w_full()
        .max_w(px(780.0))
        .mx_auto()
        .px(px(24.0))
        .pt(px(12.0))
        .child(
            div()
                .w_full()
                .p(px(14.0))
                .rounded(px(GestuRadius::CARD))
                .border_1()
                .border_color(argb_alpha(palette.primary, 0.45))
                .bg(argb_to_hsla(palette.primary_container))
                .flex()
                .flex_col()
                .gap(px(10.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_primary_container))
                        .child(format!("Approve plan: {}", req.title)),
                )
                .child(render_plan_edit_fields(
                    ctrl, palette, editor, req, id_prefix,
                )),
        )
        .into_any_element()
}

/// Render the Approve Center, or `None` when nothing is queued.
/// Title appears once ("Needs your answer" + count badge), then one
/// compact card per queued request. Chat route suppresses this (it shows
/// its banners); that decision lives in the shell.
pub fn render_approve_center(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    editor: &PlanEditorInputs,
) -> Option<AnyElement> {
    let rows = rows_for_gates(&ctrl.gates);
    if rows.is_empty() {
        return None;
    }
    let count = rows.len();
    // Memory entries: pending_queue summaries don't carry is_forget, so
    // look it up from the gate's full requests (by id) to pick Keep/Forget.
    let forget_by_id: HashMap<u64, bool> = ctrl
        .gates
        .memory
        .pending_requests()
        .iter()
        .map(|r| (r.id, r.is_forget))
        .collect();
    // Action entries: look up whether each queued request supports "Allow for session"
    // (e.g. DesktopControl, ShellCommand, HostFileWrite), matching the Chat banner.
    let session_consent_by_id: HashMap<u64, bool> = ctrl
        .gates
        .action
        .pending_requests()
        .iter()
        .map(|r| (r.id, r.action_type.allows_session_consent()))
        .collect();

    let mut stack = div()
        .w_full()
        .max_w(px(780.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb_to_hsla(palette.on_background))
                        .child("Needs your answer"),
                )
                .child(
                    div()
                        .min_w(px(19.0))
                        .h(px(19.0))
                        .px(px(5.0))
                        .rounded(px(GestuRadius::PILL))
                        .bg(argb_to_hsla(palette.primary))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(argb_to_hsla(palette.on_primary))
                        .child(count.to_string()),
                ),
        );

    for row in rows {
        let is_forget = forget_by_id.get(&row.id).copied().unwrap_or(false);
        let allows_session_consent =
            row.kind == "action" && session_consent_by_id.get(&row.id).copied().unwrap_or(false);
        stack = stack.child(approve_card(
            ctrl,
            palette,
            editor,
            &row,
            is_forget,
            allows_session_consent,
        ));
    }

    Some(
        div()
            .w_full()
            .flex()
            .justify_center()
            .px(px(24.0))
            .pt(px(12.0))
            .child(
                div()
                    .id("approve-center-scroll")
                    .w_full()
                    .max_w(px(780.0))
                    .max_h(px(360.0))
                    .overflow_y_scroll()
                    .child(stack),
            )
            .into_any_element(),
    )
}

/// One queued request: kind icon + plain-words label, one-line summary,
/// Approve / Deny. Visual language mirrors chat.rs `approval_banner`
/// (same container, border, radii, and button shapes); button ids are
/// unique per entry id so non-head entries stay addressable.
fn approve_card(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    editor: &PlanEditorInputs,
    row: &Row,
    is_forget: bool,
    allows_session_consent: bool,
) -> AnyElement {
    let gates_allow = ctrl.gates.clone();
    let gates_session = ctrl.gates.clone();
    let gates_deny = ctrl.gates.clone();
    let row_allow = row.clone();
    let row_session = row.clone();
    let row_deny = row.clone();
    let id_prefix = format!("approve-center-{}-{}", row.kind, row.id);
    // S54: plan edit state for this row (editor fields replace steps/buttons).
    let plan_req: Option<PlanApprovalRequest> = if row.kind == "plan" {
        ctrl.gates
            .plan
            .pending_requests()
            .into_iter()
            .find(|r| r.id == row.id)
    } else {
        None
    };
    let editing_this = plan_req.is_some() && editor.editing_id() == Some(row.id);
    let req_edit = plan_req.clone();
    let editor_edit = editor.clone();

    div()
        .w_full()
        .p(px(14.0))
        .rounded(px(GestuRadius::CARD))
        .border_1()
        .border_color(argb_alpha(palette.primary, 0.45))
        .bg(argb_to_hsla(palette.primary_container))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(
                            kind_icon(row.kind),
                            px(14.0),
                            argb_to_hsla(palette.on_primary_container),
                        ))
                        .child(
                            div()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .child(if is_forget {
                                    "Forget this memory?"
                                } else {
                                    row.label
                                }),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .whitespace_normal()
                        .text_size(px(12.5))
                        .text_color(argb_to_hsla(palette.on_primary_container))
                        .child(row.summary.clone()),
                )
                // S12: plan artifact — numbered steps under the summary.
                .when(!row.steps.is_empty(), |col| {
                    let mut steps_col = col.mt(px(4.0)).flex().flex_col().gap(px(2.0));
                    for (i, step) in row.steps.iter().take(8).enumerate() {
                        let one_line: String =
                            step.split_whitespace().collect::<Vec<_>>().join(" ");
                        let shown: String = one_line.chars().take(160).collect();
                        steps_col = steps_col.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .child(format!("{}. {shown}", i + 1)),
                        );
                    }
                    if row.steps.len() > 8 {
                        steps_col = steps_col.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(argb_to_hsla(palette.on_primary_container))
                                .child("…"),
                        );
                    }
                    steps_col
                })
                .when(editing_this, |col| {
                    col.child(render_plan_edit_fields(
                        ctrl,
                        palette,
                        editor,
                        plan_req.as_ref().expect("editing implies a plan request"),
                        &id_prefix,
                    ))
                }),
        )
        .when(!editing_this, |el| {
            el.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("{id_prefix}-allow")))
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(palette.primary))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(argb_to_hsla(palette.on_primary))
                            .on_click(move |_, _, app| {
                                resolve_entry(&gates_allow, &row_allow, true, is_forget);
                                app.refresh_windows();
                            })
                            .child(if is_forget { "Forget" } else { "Approve" }),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("{id_prefix}-deny")))
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(GestuRadius::SMALL))
                            .bg(argb_to_hsla(palette.error_container))
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(argb_to_hsla(palette.on_error_container))
                            .on_click(move |_, _, app| {
                                resolve_entry(&gates_deny, &row_deny, false, is_forget);
                                app.refresh_windows();
                            })
                            .child("Deny"),
                    )
                    .when(row.kind == "action" && allows_session_consent, |btns| {
                        btns.child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-allow-session")))
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(GestuRadius::SMALL))
                                .bg(argb_to_hsla(palette.surface_container_high))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.primary))
                                .on_click(move |_, _, app| {
                                    resolve_entry_allow_session(&gates_session, &row_session);
                                    app.refresh_windows();
                                })
                                .child("Allow for session"),
                        )
                    })
                    .when(row.kind == "plan" && plan_req.is_some(), |btns| {
                        btns.child(
                            div()
                                .id(SharedString::from(format!("{id_prefix}-edit")))
                                .cursor_pointer()
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(GestuRadius::SMALL))
                                .bg(argb_to_hsla(palette.surface_container_high))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb_to_hsla(palette.on_background))
                                .on_click(move |_, window, app| {
                                    if let Some(req) = &req_edit {
                                        editor_edit.begin(window, app, req);
                                    }
                                })
                                .child("Edit"),
                        )
                    }),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, kind: &'static str, summary: &str) -> PendingQueueEntry {
        PendingQueueEntry {
            id,
            kind,
            summary: summary.to_string(),
        }
    }

    #[test]
    fn kind_labels_are_plain_words_for_exact_gate_kinds() {
        // Exact kind strings written by each gate in gates.rs pending_queue().
        assert_eq!(kind_label("action"), "Permission needed");
        assert_eq!(kind_label("root"), "Elevated permission");
        assert_eq!(kind_label("memory"), "Review memory change");
        assert_eq!(kind_label("plan"), "Plan approval");
        assert_eq!(kind_label("soul"), "Update persona?");
        assert_eq!(kind_label("bogus"), "Permission needed");
    }

    #[test]
    fn kind_icons_are_distinct_per_kind() {
        let icons = [
            kind_icon("action"),
            kind_icon("root"),
            kind_icon("memory"),
            kind_icon("plan"),
            kind_icon("soul"),
        ];
        for (i, a) in icons.iter().enumerate() {
            for b in icons.iter().skip(i + 1) {
                assert_ne!(a, b);
            }
        }
        assert_eq!(kind_icon("bogus"), IconName::Info);
    }

    #[test]
    fn clean_edited_steps_trims_and_drops_blanks() {
        assert_eq!(
            clean_edited_steps("  one  \n\n two\n   \nthree "),
            vec!["one".to_string(), "two".to_string(), "three".to_string()]
        );
        assert!(clean_edited_steps("").is_empty());
        assert!(clean_edited_steps(" \n\n ").is_empty());
    }

    #[test]
    fn attach_plan_steps_maps_by_id_only_for_plan_rows() {
        let mut rows = vec![
            Row {
                id: 3,
                kind: "action",
                label: "Permission needed",
                summary: "run cmd".into(),
                title: String::new(),
                steps: Vec::new(),
            },
            Row {
                id: 7,
                kind: "plan",
                label: "Plan approval",
                summary: "big plan (2 steps)".into(),
                title: String::new(),
                steps: Vec::new(),
            },
        ];
        let reqs = vec![gestu_tools::gates::PlanApprovalRequest {
            id: 7,
            title: "big plan".into(),
            steps: vec!["step one".into(), "step two".into()],
        }];
        attach_plan_steps(&mut rows, &reqs);
        assert!(rows[0].steps.is_empty());
        assert_eq!(rows[1].steps, vec!["step one", "step two"]);
        assert_eq!(rows[1].title, "big plan");
    }

    #[test]
    fn flatten_preserves_gate_order_and_oldest_first_within_gate() {
        let queues = vec![
            vec![
                entry(1, "action", "first action"),
                entry(2, "action", "second action"),
            ],
            vec![entry(1, "root", "elevated cmd")],
            vec![],
            vec![entry(7, "plan", "big plan (3 steps)")],
            vec![entry(3, "soul", "be terse")],
        ];
        let rows = flatten_pending(&queues);
        let got: Vec<(u64, &str, &str)> = rows.iter().map(|r| (r.id, r.kind, r.label)).collect();
        assert_eq!(
            got,
            vec![
                (1, "action", "Permission needed"),
                (2, "action", "Permission needed"),
                (1, "root", "Elevated permission"),
                (7, "plan", "Plan approval"),
                (3, "soul", "Update persona?"),
            ]
        );
        assert_eq!(rows[3].summary, "big plan (3 steps)");
    }

    #[test]
    fn flatten_of_empty_queues_is_empty() {
        assert!(flatten_pending(&[]).is_empty());
        assert!(flatten_pending(&[vec![], vec![]]).is_empty());
    }

    #[test]
    fn truncate_collapses_to_one_line_and_ellipsizes() {
        assert_eq!(truncate_summary("short", 120), "short");
        assert_eq!(truncate_summary("a\n  b\tc", 120), "a b c");

        let long = "word ".repeat(50);
        let out = truncate_summary(&long, 20);
        assert_eq!(out.chars().count(), 21); // 20 kept + ellipsis
        assert!(out.ends_with('…'));
        assert!(!out.contains('\n'));

        // Char-boundary safe on multi-byte text.
        let uni = truncate_summary(&"é".repeat(30), 10);
        assert_eq!(uni.chars().count(), 11);
        assert!(uni.ends_with('…'));
    }

    #[test]
    fn approval_preserves_review_details_for_sensitive_changes() {
        let detail = format!(
            "{}\nAccount and destination or exact replacement",
            "a".repeat(160)
        );
        for kind in ["action", "memory", "soul"] {
            let rows = flatten_pending(&[vec![entry(1, kind, &detail)]]);
            assert_eq!(rows[0].summary, detail);
        }
    }

    #[test]
    fn flatten_truncates_long_summaries() {
        let rows = flatten_pending(&[vec![entry(9, "root", &"x".repeat(500))]]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].summary.chars().count(), SUMMARY_MAX_CHARS + 1);
        assert!(rows[0].summary.ends_with('…'));
    }

    #[test]
    fn memory_and_plan_outcomes_map_correctly() {
        assert_eq!(memory_outcome(true, false), MemoryConsentOutcome::Keep);
        assert_eq!(memory_outcome(true, true), MemoryConsentOutcome::Forget);
        assert_eq!(memory_outcome(false, false), MemoryConsentOutcome::Dismiss);
        // Denying a forget request must never Forget.
        assert_eq!(memory_outcome(false, true), MemoryConsentOutcome::Dismiss);

        assert_eq!(plan_decision(true), PlanApprovalDecision::ApproveOnce);
        assert_eq!(plan_decision(false), PlanApprovalDecision::Cancel);
    }

    #[tokio::test]
    async fn allow_for_session_resolves_desktop_control_and_grants_session_allowance() {
        use gestu_crypto::InMemorySettings;
        use gestu_storage::settings::AppSettings;
        use gestu_tools::gates::DestructiveActionType;

        let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
        let gates = Arc::new(ConsentGates::new(settings, None));

        assert!(DestructiveActionType::DesktopControl.allows_session_consent());
        assert!(!DestructiveActionType::HostFileDelete.allows_session_consent());

        let gates_bg = Arc::clone(&gates);
        let waiter = tokio::spawn(async move {
            gates_bg
                .action
                .confirm_action(
                    DestructiveActionType::DesktopControl,
                    "Desktop click",
                    "Click (100, 100)",
                    vec![],
                    "desktop",
                    None,
                )
                .await
        });

        let mut rows = Vec::new();
        for _ in 0..40 {
            rows = rows_for_gates(&gates);
            if !rows.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "action");

        let reqs = gates.action.pending_requests();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].action_type.allows_session_consent());

        assert!(resolve_entry_allow_session(&gates, &rows[0]));
        assert!(waiter.await.expect("gate task must complete"));
        assert!(
            gates
                .action
                .is_session_allowed(DestructiveActionType::DesktopControl, None),
            "DesktopControl must remain allowed for the remainder of the session"
        );

        let non_action = Row {
            id: 99,
            kind: "root",
            label: "Elevated permission",
            summary: "cmd".into(),
            title: String::new(),
            steps: Vec::new(),
        };
        assert!(!resolve_entry_allow_session(&gates, &non_action));
    }
}
