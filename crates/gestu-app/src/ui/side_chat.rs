//! S9d: side-chat drawer (Claude Code pattern) — a quick question
//! pane over Chat. Borrows the active conversation as context for
//! each answer; writes nothing back anywhere. Ctrl+; or the sidebar
//! message button toggles it.

use crate::turn_runtime::read_recover;
use std::sync::Arc;

use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::{
    AnyElement, App, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::icons::IconName;
use crate::state::AppController;
use crate::theme::{GestuPalette, argb_to_hsla, hairline};
use crate::ui::tokens::{
    EmbossedVariant, GestuRadius, GestuSpacing, GestuTypeScale, bar_hairline, embossed_icon_button,
    recessed_well, section_icon_tile,
};

pub const SIDE_CHAT_PLACEHOLDER: &str = "Quick question…";
pub const SIDE_CHAT_TITLE: &str = "Side chat";
pub const SIDE_CHAT_EMPTY: &str = "Quick questions, answered from this chat.";

fn submit_side_chat(
    ctrl: &Arc<AppController>,
    input: &Entity<TextareaState>,
    window: &mut Window,
    cx: &mut App,
) {
    let text = input.read(cx).value().to_string();
    if text.trim().is_empty() {
        return;
    }
    input.update(cx, |st, cx_in| {
        st.set_value("", window, cx_in);
    });
    ctrl.ask_side_chat(text);
}

pub fn render_side_chat(
    ctrl: &Arc<AppController>,
    palette: &GestuPalette,
    input: &Entity<TextareaState>,
) -> Option<AnyElement> {
    if !ctrl.side_chat_is_open() {
        return None;
    }
    let messages: Vec<(bool, String)> = read_recover(&ctrl.side_chat.messages).clone();
    let streaming = read_recover(&ctrl.side_chat.streaming).clone();
    let line = hairline(palette);

    let ctrl_close = ctrl.clone();
    let ctrl_submit_key = ctrl.clone();
    let input_key = input.clone();
    let ctrl_submit_btn = ctrl.clone();
    let input_btn = input.clone();

    let mut list = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .px(px(GestuSpacing::MD))
        .py(px(GestuSpacing::MD))
        .flex()
        .flex_col()
        .gap(px(GestuSpacing::SM));

    if messages.is_empty() && streaming.is_empty() {
        list = list.child(
            div()
                .text_size(px(GestuTypeScale::SMALL))
                .text_color(argb_to_hsla(palette.on_surface_variant))
                .child(SIDE_CHAT_EMPTY),
        );
    }
    let ws_dirs = vec![ctrl.harness.workspace_root()];
    let mut next_order = 100_000_u64;
    for (msg_idx, (is_user, text)) in messages.iter().enumerate() {
        if *is_user {
            let order = next_order;
            next_order = next_order.saturating_add(1);
            let txt_el = crate::ui::markdown::render_selectable_text(
                format!("side-chat-msg-{msg_idx}"),
                text.clone(),
                palette,
                &ws_dirs,
                false,
                order,
                None,
            );
            list = list.child(
                div().w_full().flex().justify_end().child(
                    div()
                        .max_w(px(300.0))
                        .rounded(px(GestuRadius::CHIP))
                        .bg(argb_to_hsla(palette.secondary_container))
                        .px(px(10.0))
                        .py(px(6.0))
                        .text_size(px(GestuTypeScale::SMALL))
                        .text_color(argb_to_hsla(palette.on_secondary_container))
                        .child(txt_el),
                ),
            );
        } else {
            let md_opts = crate::ui::markdown::MarkdownRenderOptions {
                base_dirs: ws_dirs.clone(),
                on_file_context_menu: None,
                doc_order_start: next_order,
            };
            let (md_el, end_order) = crate::ui::markdown::render_markdown_with_options(
                text,
                palette,
                &format!("side-chat-msg-{msg_idx}"),
                None,
                &md_opts,
            );
            next_order = end_order.max(next_order.saturating_add(1));
            list = list.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(GestuTypeScale::BODY))
                    .text_color(argb_to_hsla(palette.on_background))
                    .child(md_el),
            );
        }
    }
    if !streaming.is_empty() {
        let md_opts = crate::ui::markdown::MarkdownRenderOptions {
            base_dirs: ws_dirs.clone(),
            on_file_context_menu: None,
            doc_order_start: next_order.max(199_000),
        };
        let (stream_el, _) = crate::ui::markdown::render_markdown_with_options(
            &streaming,
            palette,
            "side-chat-streaming",
            None,
            &md_opts,
        );
        list = list.child(
            div()
                .w_full()
                .min_w_0()
                .text_size(px(GestuTypeScale::BODY))
                .text_color(argb_to_hsla(palette.on_background))
                .child(stream_el),
        );
    }

    Some(
        div()
            .id("side-chat-panel")
            .absolute()
            .top(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .w(px(380.0))
            .flex()
            .flex_col()
            .bg(argb_to_hsla(palette.surface_container_low))
            .border_l_1()
            .border_color(line)
            .shadow_lg()
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .px(px(GestuSpacing::MD))
                            .py(px(GestuSpacing::CONTROL))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(GestuSpacing::SM))
                                    .child(section_icon_tile(
                                        IconName::MessageCircle,
                                        26.0,
                                        13.5,
                                        palette,
                                    ))
                                    .child(
                                        div()
                                            .text_size(px(GestuTypeScale::BODY))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(argb_to_hsla(palette.on_background))
                                            .child(SIDE_CHAT_TITLE),
                                    ),
                            )
                            .child(
                                embossed_icon_button(
                                    "side-chat-close",
                                    IconName::X,
                                    28.0,
                                    14.0,
                                    EmbossedVariant::Ghost,
                                    false,
                                    palette,
                                )
                                .on_click(move |_, _, _cx| {
                                    ctrl_close.side_chat_set_open(false);
                                }),
                            ),
                    )
                    .child(bar_hairline(palette)),
            )
            .child(list)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(bar_hairline(palette))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_end()
                            .gap(px(GestuSpacing::SM))
                            .px(px(GestuSpacing::MD))
                            .py(px(GestuSpacing::MD))
                            .on_key_down(move |ev, window, cx| {
                                if ev.keystroke.key.as_str() == "enter"
                                    && !ev.keystroke.modifiers.shift
                                {
                                    cx.stop_propagation();
                                    submit_side_chat(&ctrl_submit_key, &input_key, window, cx);
                                }
                            })
                            .child(
                                recessed_well(palette)
                                    .flex_1()
                                    .min_w_0()
                                    .px(px(8.0))
                                    .py(px(6.0))
                                    .child(Textarea::new(input).appearance(false).bordered(false)),
                            )
                            .child(
                                embossed_icon_button(
                                    "side-chat-send",
                                    IconName::ArrowUp,
                                    34.0,
                                    16.0,
                                    EmbossedVariant::Primary,
                                    false,
                                    palette,
                                )
                                .rounded(px(GestuRadius::PILL))
                                .on_click(move |_, window, cx| {
                                    submit_side_chat(&ctrl_submit_btn, &input_btn, window, cx);
                                }),
                            ),
                    ),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_chat_strings_are_exact() {
        assert_eq!(SIDE_CHAT_TITLE, "Side chat");
        assert_eq!(SIDE_CHAT_PLACEHOLDER, "Quick question…");
        assert_eq!(SIDE_CHAT_EMPTY, "Quick questions, answered from this chat.");
    }
}
