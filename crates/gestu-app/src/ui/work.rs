//! Right-hand work view, scoped to the visible conversation.
use super::{agents, composer::icon_button, file_paths};
use crate::icons::{IconName, icon};
use crate::state::{AppController, UiNotification, extract_created_file_from_tool_output};
use crate::theme::{GestuPalette, argb_to_hsla, hairline};
use crate::turn_runtime::read_recover;
use crate::ui::tokens::{
    CalloutTone, EmbossedVariant, GestuRadius, bar_hairline, callout_box, card_plate,
    embossed_button, embossed_chip, hero_card_plate, recessed_well, section_icon_tile,
    style_embossed_surface,
};
use gestu_storage::models::{ChatMessage, ChatRole, CreatedFile, MessagePart};
use gestu_tools::harness::{HarnessGoalState, TodoStatus};
use gpui_kit::{
    AnyElement, ClipboardItem, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder as _, px,
};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, atomic::Ordering},
};

pub(super) const KEY: &str = "chat_work_panel";
const TAB: &str = "chat_work_tab";
pub fn enabled(ctrl: &AppController) -> bool {
    ctrl.settings.raw().get_bool(KEY).unwrap_or(false)
}
pub fn show(ctrl: &AppController, open: bool) {
    ctrl.set_composer_menu(None);
    if open {
        if super::workspace::panel(*read_recover(&ctrl.active_route)) {
            super::workspace::open(ctrl, crate::state::AppRoute::Chat);
        }
        ctrl.today_drawer_open.store(false, Ordering::SeqCst);
        ctrl.side_chat_set_open(false);
        ctrl.settings.raw().put_bool(agents::KEY, false);
    }
    ctrl.settings.raw().put_bool(KEY, open);
}

pub fn toggle(ctrl: &Arc<AppController>, p: &GestuPalette, label: bool) -> AnyElement {
    let open = enabled(ctrl);
    let c = ctrl.clone();
    let variant = if open {
        EmbossedVariant::Tonal
    } else {
        EmbossedVariant::Neutral
    };
    let base = div()
        .id("toggle-work")
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(6.))
        .h(px(32.))
        .px(px(10.))
        .rounded(px(GestuRadius::PILL))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .on_click(move |_, _, cx| {
            show(&c, !open);
            cx.refresh_windows()
        })
        .child(icon(
            IconName::ListChecks,
            px(15.),
            argb_to_hsla(if open {
                p.on_secondary_container
            } else {
                p.primary
            }),
        ))
        .when(label, |b| b.child("Work"));
    style_embossed_surface(base, variant, p, false).into_any_element()
}

#[derive(Default)]
struct Contents {
    plan: Option<HarnessGoalState>,
    files: Vec<CreatedFile>,
    snippets: Vec<(String, String)>,
}

// The chat is copy-on-write. A weak pointer expires on an in-place edit,
// so streaming ticks don't repeatedly parse years of tool output.
fn cached(messages: &Arc<Vec<ChatMessage>>) -> Arc<Contents> {
    type Entry = (std::sync::Weak<Vec<ChatMessage>>, Arc<Contents>);
    thread_local! { static VIEW: std::cell::RefCell<Option<Entry>> = const { std::cell::RefCell::new(None) }; }
    VIEW.with_borrow_mut(|entry| {
        if let Some((old, data)) = entry
            && old.upgrade().is_some_and(|m| Arc::ptr_eq(&m, messages))
        {
            return data.clone();
        }
        let data = Arc::new(collect(messages));
        *entry = Some((Arc::downgrade(messages), data.clone()));
        data
    })
}

/// Same confirmed outputs as Work, without scanning the disk or chat links.
pub(crate) fn created_files(messages: &Arc<Vec<ChatMessage>>) -> Vec<CreatedFile> {
    cached(messages).files.clone()
}

fn collect(messages: &[ChatMessage]) -> Contents {
    let mut data = Contents::default();
    let mut plans = HashMap::new();
    let mut paths = HashSet::new();
    let mut files = Vec::new();
    for m in messages {
        for part in &m.parts {
            match part {
                MessagePart::ToolCall {
                    id,
                    name,
                    arguments,
                    ..
                } if name == "todo_write" => {
                    plans.insert(id, arguments);
                }
                MessagePart::ToolResult {
                    tool_name: Some(name),
                    tool_call_id: Some(id),
                    content,
                    ..
                } if name == "todo_write" => {
                    if let Some(raw) = plans.remove(id)
                        && let Ok(r) = serde_json::from_str::<serde_json::Value>(content)
                        && r["success"] == true
                        && let Ok(mut plan) = serde_json::from_str::<serde_json::Value>(raw)
                    {
                        plan["updatedAtMs"] = m.timestamp_epoch_ms.into();
                        if !plan["goal"].is_string() {
                            plan["goal"] = "".into();
                        }
                        if let Ok(goal) = serde_json::from_value(plan) {
                            data.plan = Some(goal);
                        }
                    }
                }
                MessagePart::ToolResult {
                    tool_name: Some(name),
                    content,
                    ..
                } if matches!(
                    name.as_str(),
                    "fs_write" | "doc_create_xlsx" | "doc_create_docx" | "doc_pdf"
                ) =>
                {
                    if let Some(file) = extract_created_file_from_tool_output(content) {
                        files.push(file);
                    }
                }
                MessagePart::Text(text)
                    if m.role == ChatRole::Assistant && !m.status_note && text.contains("```") =>
                {
                    let mut lines = text.lines();
                    while let Some(l) = lines.next() {
                        if let Some(lang) = l.trim().strip_prefix("```") {
                            let mut body = String::new();
                            for row in lines.by_ref() {
                                if row.trim() == "```" {
                                    if !body.trim().is_empty() {
                                        let lang = if lang.trim().is_empty() {
                                            "Plain text"
                                        } else {
                                            lang.trim()
                                        };
                                        data.snippets.push((lang.to_owned(), body));
                                    }
                                    break;
                                }
                                body.push_str(row);
                                body.push('\n');
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        files.extend(m.created_files.iter().cloned());
    }
    data.files = files
        .into_iter()
        .rev()
        .filter(|f| paths.insert(f.path.replace('/', "\\").to_lowercase()))
        .collect();
    data.snippets.reverse();
    data
}

fn artifact(path: &str) -> bool {
    let ext = Path::new(path)
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_lowercase();
    matches!(
        ext.as_str(),
        "pdf"
            | "xlsx"
            | "csv"
            | "docx"
            | "pptx"
            | "md"
            | "html"
            | "htm"
            | "txt"
            | "rtf"
            | "svg"
            | "png"
            | "jpg"
            | "jpeg"
            | "webp"
            | "gif"
            | "wav"
            | "mp3"
            | "mp4"
            | "webm"
    )
}

fn card(p: &GestuPalette) -> gpui_kit::Div {
    card_plate(p)
        .flex()
        .flex_col()
        .flex_shrink_0()
        .min_w_0()
        .w_full()
        .gap(px(6.))
        .p(px(12.))
}

pub fn panel(ctrl: &Arc<AppController>, p: &GestuPalette, width: f32) -> AnyElement {
    let cid = read_recover(&ctrl.current_conversation_id).clone();
    let msgs = read_recover(&ctrl.chat_messages).clone();
    let data = cached(&msgs);
    let tab = ctrl.settings.get_string(TAB).unwrap_or_default();
    let mut tabs = div()
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(10.))
        .pt(px(8.))
        .pb(px(6.))
        .flex_shrink_0();
    let active = match tab.as_str() {
        "Artifacts" => "Artifacts",
        "Files created" => "Files created",
        _ => "Tasks",
    };
    for label in ["Tasks", "Artifacts", "Files created"] {
        let c = ctrl.clone();
        tabs = tabs.child(
            embossed_chip(
                format!("work-{label}"),
                label,
                None,
                label == active,
                false,
                p,
            )
            .h(px(28.))
            .px(px(10.))
            .rounded(px(GestuRadius::PILL))
            .whitespace_nowrap()
            .on_click(move |_, _, cx| {
                c.settings.put_string(TAB, label);
                cx.refresh_windows()
            }),
        );
    }
    let muted = argb_to_hsla(p.on_surface_variant);
    let accent = argb_to_hsla(p.primary);
    let mut body = div()
        .id(format!("work-list-{cid}-{active}"))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(9.))
        .p(px(12.));
    if active == "Tasks" {
        let rt = ctrl.active_runtime();
        let live = rt.active_tools_snapshot();
        if rt.is_active() {
            let title = msgs
                .iter()
                .rev()
                .find(|m| m.role == ChatRole::User && !m.status_note)
                .map(|m| m.text())
                .unwrap_or_default();
            body = body.child(
                hero_card_plate(p)
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .min_w_0()
                    .w_full()
                    .gap(px(6.))
                    .p(px(12.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(accent)
                            .child("In progress"),
                    )
                    .child(div().truncate().child(title))
                    .when(live.is_empty(), |b| {
                        b.child(
                            div()
                                .text_color(muted)
                                .child(read_recover(&rt.stream_status).clone()),
                        )
                    }),
            );
        }
        for tool in live {
            body = body.child(
                card(p)
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(accent)
                            .child(format!(
                                "{} · {}s",
                                crate::voice::humanize_tool_name(&tool.name),
                                tool.started_at.elapsed().as_secs()
                            )),
                    )
                    .child(div().truncate().child(tool.detail)),
            );
        }
        if let Some(plan) =
            gestu_tools::shell_jobs::current_todo_state(&cid).or_else(|| data.plan.clone())
        {
            let (done, total) = plan.progress();
            body = body
                .child(div().font_weight(FontWeight::SEMIBOLD).child(plan.goal))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(muted)
                        .child(format!("{done} of {total} complete")),
                );
            for item in plan.items {
                let (name, color) = match item.status {
                    TodoStatus::Completed => ("Complete", muted),
                    TodoStatus::Pending => ("Pending", muted),
                    TodoStatus::InProgress => ("In progress", accent),
                    TodoStatus::Blocked => ("Blocked", argb_to_hsla(p.error)),
                };
                body = body.child(
                    card(p)
                        .child(div().text_size(px(12.)).text_color(color).child(name))
                        .child(item.title)
                        .when_some(item.notes, |b, n| b.child(div().text_color(muted).child(n))),
                );
            }
        } else if !rt.is_active() {
            body = body.child(callout_box(
                CalloutTone::Info,
                Some(IconName::ListChecks),
                Some("No active tasks"),
                "Live work and task checklists for this chat will appear here.",
                p,
            ));
        }
    } else {
        let artifacts = active == "Artifacts";
        let mut count = 0;
        for (i, file) in data
            .files
            .iter()
            .filter(|f| !artifacts || artifact(&f.path))
            .enumerate()
        {
            count += 1;
            let filename = Path::new(&file.path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let path = file.path.clone();
            let copy = path.clone();
            let notify = ctrl.ui_tx.clone();
            let open = artifact(&path);
            let reveal = path.clone();
            let tx = notify.clone();
            body = body.child(
                card(p)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(filename),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(muted)
                            .child(file.path.clone()),
                    )
                    .child(
                        div()
                            .pt(px(2.))
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.))
                            .when(open, |b| {
                                b.child(
                                    embossed_button(
                                        format!("work-open-{i}"),
                                        "Open",
                                        Some(IconName::ExternalLink),
                                        EmbossedVariant::Tonal,
                                        p,
                                        false,
                                    )
                                    .h(px(26.))
                                    .px(px(9.))
                                    .gap(px(5.))
                                    .rounded(px(GestuRadius::SMALL))
                                    .text_size(px(11.5))
                                    .on_click(move |_, _, _| {
                                        if let Err(e) =
                                            file_paths::open_path_default(Path::new(&path))
                                        {
                                            let _ = notify
                                                .send(UiNotification::StatusMessage(e.to_string()));
                                        }
                                    }),
                                )
                            })
                            .child(
                                embossed_button(
                                    format!("work-show-{i}"),
                                    "Show in folder",
                                    Some(IconName::Folder),
                                    EmbossedVariant::Neutral,
                                    p,
                                    false,
                                )
                                .h(px(26.))
                                .px(px(9.))
                                .gap(px(5.))
                                .rounded(px(GestuRadius::SMALL))
                                .text_size(px(11.5))
                                .on_click(move |_, _, _| {
                                    if let Err(e) =
                                        file_paths::reveal_in_explorer(Path::new(&reveal))
                                    {
                                        let _ = tx
                                            .send(UiNotification::StatusMessage(e.to_string()));
                                    }
                                }),
                            )
                            .child(
                                embossed_button(
                                    format!("work-copy-{i}"),
                                    "Copy path",
                                    Some(IconName::Copy),
                                    EmbossedVariant::Neutral,
                                    p,
                                    false,
                                )
                                .h(px(26.))
                                .px(px(9.))
                                .gap(px(5.))
                                .rounded(px(GestuRadius::SMALL))
                                .text_size(px(11.5))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                                }),
                            ),
                    ),
            );
        }
        if artifacts {
            for (i, (lang, snippet)) in data.snippets.iter().enumerate() {
                count += 1;
                let source = data.clone();
                let preview = snippet
                    .lines()
                    .take(4)
                    .collect::<Vec<_>>()
                    .join("\n")
                    .chars()
                    .take(200)
                    .collect::<String>();
                body = body.child(
                    card(p)
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(lang.clone()),
                        )
                        .child(
                            recessed_well(p)
                                .w_full()
                                .p(px(8.))
                                .font_family("JetBrains Mono")
                                .text_size(px(11.5))
                                .line_height(px(16.5))
                                .text_color(muted)
                                .child(preview),
                        )
                        .child(
                            div().flex().child(
                                embossed_button(
                                    format!("work-snippet-{i}"),
                                    "Copy block",
                                    Some(IconName::Copy),
                                    EmbossedVariant::Neutral,
                                    p,
                                    false,
                                )
                                .h(px(26.))
                                .px(px(9.))
                                .gap(px(5.))
                                .rounded(px(GestuRadius::SMALL))
                                .text_size(px(11.5))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        source.snippets[i].1.clone(),
                                    ))
                                }),
                            ),
                        ),
                );
            }
        }
        if count == 0 {
            body = body.child(callout_box(
                CalloutTone::Info,
                Some(if artifacts {
                    IconName::FileText
                } else {
                    IconName::Folder
                }),
                Some(if artifacts {
                    "No artifacts yet"
                } else {
                    "No files created yet"
                }),
                if artifacts {
                    "Documents, media and code blocks from this chat will appear here."
                } else {
                    "No files reported by the file or document tools in this chat yet."
                },
                p,
            ));
        }
    }
    let c = ctrl.clone();
    div()
        .id("work-panel")
        .occlude()
        .h_full()
        .flex_shrink_0()
        .w(px(agents::WIDTH.min(width - 20.)))
        .when(!agents::docked(width), |b| {
            b.absolute().right_0().top_0().shadow_lg()
        })
        .flex()
        .flex_col()
        .bg(argb_to_hsla(p.surface_container_low))
        .border_l_1()
        .border_color(hairline(p))
        .text_size(px(13.))
        .text_color(argb_to_hsla(p.on_background))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .h(px(50.))
                        .px(px(12.))
                        .gap(px(8.))
                        .child(section_icon_tile(IconName::ListChecks, 28.0, 15.0, p))
                        .child(
                            div()
                                .flex_1()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Work"),
                        )
                        .child(icon_button(
                            "close-work",
                            IconName::X,
                            p,
                            false,
                            move |_, cx| {
                                show(&c, false);
                                cx.refresh_windows();
                            },
                        )),
                )
                .child(bar_hairline(p)),
        )
        .child(tabs)
        .child(body)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn outputs_are_scoped_deduplicated_and_keep_confirmed_checklists() {
        let mut msg = ChatMessage {
            id: "m".into(),
            role: ChatRole::Assistant,
            parts: vec![
                MessagePart::Text("Result\n```rust\nlet x=1;\n```".into()),
                MessagePart::ToolCall {
                    id: "todo".into(),
                    name: "todo_write".into(),
                    arguments: r#"{"items":[{"id":"1","title":"Review","status":"completed"}]}"#
                        .into(),
                    thought_signature: None,
                    responses_reasoning_items: None,
                },
                MessagePart::ToolResult {
                    tool_name: Some("todo_write".into()),
                    tool_call_id: Some("todo".into()),
                    content: r#"{"success":true}"#.into(),
                    duration_ms: None,
                },
                MessagePart::ToolResult {
                    tool_name: Some("doc_create_docx".into()),
                    tool_call_id: Some("d".into()),
                    content: r#"{"success":true,"path":"D:/report.docx","bytes":20}"#.into(),
                    duration_ms: None,
                },
            ],
            attachments: vec![],
            ui_submission: None,
            pending: false,
            fallback_service_name: None,
            status_note: false,
            responses_id: None,
            timestamp_epoch_ms: 1,
            stat: None,
            created_files: vec![CreatedFile {
                path: r"d:\REPORT.docx".into(),
                size_bytes: 22,
            }],
        };
        let data = collect(std::slice::from_ref(&msg));
        assert_eq!(data.files.len(), 1);
        assert!(artifact(&data.files[0].path));
        assert_eq!(data.files[0].size_bytes, 22);
        assert_eq!(data.plan.unwrap().progress(), (1, 1));
        assert_eq!(data.snippets[0].1, "let x=1;\n");
        msg.role = ChatRole::User;
        assert!(collect(&[msg]).snippets.is_empty());
        assert!(collect(&[]).files.is_empty());
        assert!(!artifact("program.exe"));
    }
}
