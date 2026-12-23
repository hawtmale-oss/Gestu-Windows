//! Chat owns the conversation. Projects, terminal and files share one inspector.
use super::harness::HarnessTab;
use super::projects::ProjectsCallbacks;
use crate::icons::{IconName, icon};
use crate::state::{AppController, AppRoute};
use crate::theme::{GestuPalette, argb_to_hsla};
use crate::turn_runtime::write_recover;
use crate::ui::tokens::{
    EmbossedVariant, GestuRadius, bar_hairline, embossed_button, embossed_icon_button,
    recessed_well, style_embossed_surface,
};
use gpui_kit::{
    AnyElement, App, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder as _, px,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Default, Clone)]
pub struct Workspace {
    pub expanded: Arc<AtomicBool>,
    pub picking: Arc<AtomicBool>,
}
pub fn panel(route: AppRoute) -> bool {
    matches!(route, AppRoute::Projects | AppRoute::Harness)
}
pub fn chat(route: AppRoute) -> bool {
    route == AppRoute::Chat || panel(route)
}
pub fn width(available: f32, expanded: bool) -> f32 {
    if expanded || available < 920. {
        available
    } else {
        (available * 0.50).clamp(490., 850.)
    }
}
pub fn open(ctrl: &AppController, route: AppRoute) {
    ctrl.set_composer_menu(None);
    *write_recover(&ctrl.active_route) = route;
}
fn button(
    id: &'static str,
    glyph: IconName,
    label: &'static str,
    active: bool,
    p: &GestuPalette,
    action: impl Fn(&mut App) + 'static,
) -> AnyElement {
    if label.is_empty() {
        return embossed_icon_button(id, glyph, 28.0, 14.0, EmbossedVariant::Ghost, active, p)
            .rounded(px(GestuRadius::SMALL))
            .on_click(move |_, _, cx| {
                action(cx);
                cx.refresh_windows();
            })
            .into_any_element();
    }
    let variant = if active {
        EmbossedVariant::Tonal
    } else {
        EmbossedVariant::Ghost
    };
    embossed_button(id, label, Some(glyph), variant, p, false)
        .h(px(28.0))
        .px(px(9.0))
        .gap(px(5.0))
        .rounded(px(GestuRadius::SMALL))
        .flex_shrink_0()
        .text_size(px(12.0))
        .on_click(move |_, _, cx| {
            action(cx);
            cx.refresh_windows();
        })
        .into_any_element()
}

pub(crate) fn project_label(available: f32, unlocked: bool) -> &'static str {
    match (available > 350., unlocked) {
        (true, false) => "Projects · Pro",
        (true, true) => "Projects",
        (false, false) => "Pro",
        (false, true) => "",
    }
}

impl Workspace {
    pub fn bar(
        &self,
        ctrl: &Arc<AppController>,
        route: AppRoute,
        p: &GestuPalette,
        available: f32,
        selected: Option<String>,
        callbacks: &ProjectsCallbacks,
    ) -> AnyElement {
        let editing = panel(route);
        let labels = available >= if editing { 520. } else { 435. };
        let expanded = self.expanded.load(Ordering::SeqCst);
        let picker_enabled = !ctrl.is_feature_locked(gestu_llm::pro::ProFeature::GestuBuild);
        let picking = picker_enabled && self.picking.load(Ordering::SeqCst);
        let folder = ctrl.clone();
        let state = self.clone();
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(3.))
            .px(px(8.))
            .h(px(38.))
            .flex_shrink_0()
            .child(button(
                "chat-projects",
                IconName::Folder,
                project_label(available, picker_enabled),
                route == AppRoute::Projects,
                p,
                move |cx| {
                    if route == AppRoute::Projects {
                        open(&folder, AppRoute::Chat);
                    } else {
                        open(&folder, AppRoute::Projects);
                    }
                    state.picking.store(false, Ordering::SeqCst);
                    state.expanded.store(false, Ordering::SeqCst);
                    cx.refresh_windows();
                },
            ));
        let picker = self.picking.clone();
        row = row.when(picker_enabled, |row| {
            row.child(button(
                "project-picker",
                IconName::ChevronDown,
                "",
                picking,
                p,
                move |_| {
                    picker.store(!picking, Ordering::SeqCst);
                },
            ))
        });
        let tab = ctrl.harness.active_tab();
        let mut title = String::new();
        if let Some(id) = selected.as_ref()
            && route == AppRoute::Projects
        {
            title = ctrl
                .projects_snapshot()
                .into_iter()
                .find(|m| m.id == *id)
                .map(|m| m.name)
                .unwrap_or_default();
        } else if route == AppRoute::Harness {
            title = ctrl
                .harness
                .workspace_root()
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
        }
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(12.))
                .text_color(argb_to_hsla(p.on_surface_variant))
                .child(title),
        );
        for (id, name, glyph, target) in [
            (
                "chat-workspace-agent",
                "Agent",
                IconName::Bot,
                HarnessTab::Agent,
            ),
            (
                "chat-workspace-terminal",
                "Terminal",
                IconName::Terminal,
                HarnessTab::PowerShell,
            ),
            (
                "chat-workspace-files",
                "Files",
                IconName::FileText,
                HarnessTab::Files,
            ),
        ] {
            let c = ctrl.clone();
            let active = route == AppRoute::Harness && tab == target;
            let state = self.clone();
            row = row.child(button(
                id,
                glyph,
                if labels { name } else { "" },
                active,
                p,
                move |_| {
                    state.picking.store(false, Ordering::SeqCst);
                    if active {
                        open(&c, AppRoute::Chat);
                        state.expanded.store(false, Ordering::SeqCst);
                    } else {
                        c.harness.set_active_tab(target);
                        open(&c, AppRoute::Harness);
                    }
                },
            ));
        }
        if editing {
            if available >= 920. {
                let toggle = self.expanded.clone();
                row = row.child(button(
                    "workspace-size",
                    if expanded {
                        IconName::Minimize2
                    } else {
                        IconName::Maximize2
                    },
                    "",
                    false,
                    p,
                    move |_| toggle.store(!expanded, Ordering::SeqCst),
                ));
            }
            let c = ctrl.clone();
            let state = self.clone();
            row = row.child(button(
                "workspace-close",
                IconName::PanelRightClose,
                if labels { "Back to chat" } else { "" },
                false,
                p,
                move |_| {
                    state.picking.store(false, Ordering::SeqCst);
                    state.expanded.store(false, Ordering::SeqCst);
                    open(&c, AppRoute::Chat);
                },
            ));
        }
        let mut root = div()
            .flex()
            .flex_col()
            .w_full()
            .flex_shrink_0()
            .bg(argb_to_hsla(p.surface_container))
            .child(row);
        if picking {
            let mut list = recessed_well(p)
                .id("project-picker-options")
                .flex()
                .flex_col()
                .gap(px(2.0))
                .max_h(px(168.))
                .overflow_y_scroll()
                .mx(px(10.))
                .mb(px(8.))
                .p(px(5.));
            let select = callbacks.on_select_project.clone();
            for project in ctrl.projects_snapshot() {
                let active = selected.as_ref() == Some(&project.id);
                let c = ctrl.clone();
                let pick = self.picking.clone();
                let choose = select.clone();
                let row_el = div()
                    .id(gpui_kit::SharedString::from(format!(
                        "pick-project-{}",
                        project.id
                    )))
                    .h(px(30.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .px(px(9.))
                    .rounded(px(GestuRadius::SMALL))
                    .text_size(px(12.))
                    .child(icon(
                        if active {
                            IconName::Check
                        } else {
                            IconName::Folder
                        },
                        px(14.),
                        argb_to_hsla(if active {
                            p.on_secondary_container
                        } else {
                            p.primary
                        }),
                    ))
                    .child(project.name)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(argb_to_hsla(if active {
                                p.on_secondary_container
                            } else {
                                p.on_surface_variant
                            }))
                            .child(project.root_path),
                    )
                    .on_click(move |_, _, cx| {
                        pick.store(false, Ordering::SeqCst);
                        open(&c, AppRoute::Projects);
                        choose(project.id.clone(), cx);
                    });
                list = list.child(style_embossed_surface(
                    row_el,
                    if active {
                        EmbossedVariant::Tonal
                    } else {
                        EmbossedVariant::Ghost
                    },
                    p,
                    false,
                ));
            }
            let pick = self.picking.clone();
            let c = ctrl.clone();
            let create = callbacks.on_new_project.clone();
            root = root.child(
                list.child(
                    div().pt(px(3.0)).child(
                        embossed_button(
                            "picker-add-project",
                            "New project",
                            Some(IconName::FolderPlus),
                            EmbossedVariant::Neutral,
                            p,
                            false,
                        )
                        .h(px(28.0))
                        .px(px(10.0))
                        .rounded(px(GestuRadius::SMALL))
                        .text_size(px(12.0))
                        .on_click(move |_, _, cx| {
                            pick.store(false, Ordering::SeqCst);
                            open(&c, AppRoute::Projects);
                            create(cx);
                            cx.refresh_windows();
                        }),
                    ),
                ),
            );
        }
        root.child(bar_hairline(p)).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projects_discloses_its_plan_before_opening_on_narrow_or_wide_windows() {
        for width in [340., 520., 1040.] {
            assert!(project_label(width, false).ends_with("Pro"));
            assert!(!project_label(width, true).ends_with("Pro"));
        }
        assert!(project_label(520., false).contains("Projects"));
    }

    #[test]
    fn inspector_respects_available_width() {
        assert_eq!(width(510., false), 510.);
        assert_eq!(width(1400., true), 1400.);
        for w in [920., 1040., 1280., 1820.] {
            assert!(w - width(w, false) >= 430.);
        }
        assert!(chat(AppRoute::Projects) && chat(AppRoute::Harness) && !chat(AppRoute::Settings));
    }
}
