//! Files drawer. Cache directory listings only for expanded branches.
use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

#[derive(Default)]
pub(super) struct Browser {
    branches: RwLock<HashMap<PathBuf, Branch>>,
    sequence: AtomicU64,
    preview: AtomicBool,
    focus: AtomicBool,
    entered_fullscreen: AtomicBool,
    message: RwLock<String>,
}
struct Branch {
    id: u64,
    rows: Option<Vec<WorkspaceFileEntry>>,
}
impl Browser {
    pub(super) fn reset(&self) {
        write_recover(&self.branches).clear();
        self.preview.store(false, Relaxed);
        self.notice("");
    }
    pub(super) fn notice(&self, text: &str) {
        *write_recover(&self.message) = text.into();
    }
    pub(super) fn select(&self) {
        self.preview.store(true, Relaxed);
        self.notice("");
    }
}

impl HarnessWorkspaceState {
    pub fn file_focus(&self) -> bool {
        self.files.focus.load(Relaxed)
    }
    pub fn exit_file_focus(&self, window: &mut Window) {
        self.files.focus.store(false, Relaxed);
        if self.files.entered_fullscreen.swap(false, Relaxed) && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
    }
    fn showing_preview(&self) -> bool {
        self.files.preview.load(Relaxed) && read_recover(&self.preview_path).is_some()
    }
    pub fn file_panel_width(&self, available: f32, expanded: bool) -> f32 {
        if expanded || self.file_focus() || available < 740. {
            return available;
        }
        if self.showing_preview() {
            if available < 1000. {
                available
            } else {
                (available - 420.).min(1040.)
            }
        } else {
            (available * 0.29).clamp(300., 420.)
        }
    }
    fn read_branch(self: &Arc<Self>, path: PathBuf) {
        let id = self.files.sequence.fetch_add(1, Relaxed);
        write_recover(&self.files.branches).insert(path.clone(), Branch { id, rows: None });
        let state = self.clone();
        self.runtime.spawn_blocking(move || {
            let rows = list_directory_entries(&path);
            {
                let mut branches = write_recover(&state.files.branches);
                if let Some(branch) = branches.get_mut(&path)
                    && branch.id == id
                {
                    branch.rows = Some(rows);
                }
            }
            state.trigger_refresh();
        });
    }
}

fn action(
    id: &'static str,
    label: &'static str,
    p: &GestuPalette,
    f: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    embossed_button(id, label, None, EmbossedVariant::Neutral, p, false)
        .flex_shrink_0()
        .h(px(26.))
        .px(px(9.))
        .rounded(px(7.))
        .text_size(px(12.))
        .on_click(move |_, w, cx| {
            f(w, cx);
            cx.refresh_windows();
        })
        .into_any_element()
}
struct Row {
    depth: usize,
    entry: Option<WorkspaceFileEntry>,
    expanded: bool,
    label: String,
}
fn flatten(dir: &Path, depth: usize, branches: &HashMap<PathBuf, Branch>, out: &mut Vec<Row>) {
    let Some(branch) = branches.get(dir) else {
        return;
    };
    if let Some(entries) = &branch.rows
        && !entries.is_empty()
    {
        for e in entries {
            let expanded = e.is_dir && branches.contains_key(&e.path);
            out.push(Row {
                depth,
                entry: Some(e.clone()),
                expanded,
                label: e.name.clone(),
            });
            if expanded {
                flatten(&e.path, depth + 1, branches, out);
            }
        }
    } else {
        let label = if branch.rows.is_none() {
            "Loading…"
        } else {
            "No visible files"
        };
        out.push(Row {
            depth,
            entry: None,
            expanded: false,
            label: label.into(),
        });
    }
}
fn tree(
    st: &Arc<HarnessWorkspaceState>,
    p: GestuPalette,
    width: f32,
    dirty: bool,
    on_file_context_menu: FileContextMenuCallback,
) -> AnyElement {
    let root = st.workspace_root();
    if !read_recover(&st.files.branches).contains_key(&root) {
        st.read_branch(root.clone());
    }
    let mut rows = Vec::new();
    flatten(&root, 0, &read_recover(&st.files.branches), &mut rows);
    let selected = read_recover(&st.preview_path).clone();
    let state = st.clone();
    let on_ctx_list = on_file_context_menu.clone();
    let list = gpui_kit::uniform_list(
        SharedString::from(format!("file-tree-{}", root.display())),
        rows.len(),
        move |range, _, _| {
            range
                .map(|i| {
                    let row = &rows[i];
                    let mut el = div()
                        .id(("file-branch", i))
                        .w_full()
                        .h(px(30.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .pl(px(8. + (row.depth as f32 * 15.).min(width * 0.45)))
                        .pr(px(7.))
                        .text_size(px(13.))
                        .rounded(px(6.));
                    if let Some(e) = &row.entry {
                        let state = state.clone();
                        let path = e.path.clone();
                        let ctx_path = e.path.clone();
                        let on_ctx = on_ctx_list.clone();
                        let folder = e.is_dir;
                        let highlight = selected.as_ref() == Some(&path);
                        el = el
                            .cursor_pointer()
                            .when(highlight, |el| el.bg(argb_to_hsla(p.secondary_container)))
                            .hover(|s| s.bg(argb_to_hsla(p.surface_container_high)))
                            .on_click(move |_, _, cx| {
                                if folder {
                                    let closed = write_recover(&state.files.branches)
                                        .remove(&path)
                                        .is_some();
                                    if !closed {
                                        state.read_branch(path.clone());
                                    }
                                } else if highlight {
                                    state.files.select();
                                } else if dirty {
                                    state.files.notice(
                                        "Save or discard your changes before switching files.",
                                    );
                                } else {
                                    state.open_file_preview(&path);
                                }
                                cx.refresh_windows();
                            })
                            .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                                cx.stop_propagation();
                                on_ctx(ev.position, ctx_path.clone(), window, cx);
                            });
                        if folder {
                            el = el.child(icon(
                                if row.expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                px(12.),
                                argb_to_hsla(p.on_surface_variant),
                            ));
                        } else {
                            el = el.child(div().w(px(12.)).flex_shrink_0());
                        }
                        el = el.child(icon(
                            if !folder {
                                IconName::FileText
                            } else if row.expanded {
                                IconName::FolderOpen
                            } else {
                                IconName::Folder
                            },
                            px(15.),
                            argb_to_hsla(if folder {
                                p.primary
                            } else {
                                p.on_surface_variant
                            }),
                        ));
                    }
                    el.child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
                })
                .collect::<Vec<_>>()
        },
    )
    .flex_1()
    .min_h_0()
    .w_full();
    let open = st.clone();
    let refresh = st.clone();
    let resume = st.clone();
    let can_resume = read_recover(&st.preview_path).is_some() && !st.showing_preview();
    let on_ctx_root = on_file_context_menu;
    let root_ctx_path = root.clone();
    div()
        .h_full()
        .min_h_0()
        .w(px(width))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .bg(argb_to_hsla(p.surface_container_low))
        .border_l_1()
        .border_color(hairline(&p))
        .child(
            div()
                .flex()
                .items_center()
                .p(px(9.))
                .gap(px(5.))
                .child(
                    div()
                        .id("files-root-header")
                        .flex_1()
                        .min_w_0()
                        .cursor_pointer()
                        .px(px(4.))
                        .py(px(2.))
                        .rounded(px(6.))
                        .hover(|s| s.bg(argb_to_hsla(p.surface_container_high)))
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(13.))
                        .on_mouse_down(MouseButton::Right, move |ev, window, cx| {
                            cx.stop_propagation();
                            on_ctx_root(ev.position, root_ctx_path.clone(), window, cx);
                        })
                        .child(
                            root.file_name()
                                .unwrap_or(root.as_os_str())
                                .to_string_lossy()
                                .into_owned(),
                        ),
                )
                .child(action("files-open", "Open folder", &p, move |_, cx| {
                    if dirty {
                        open.files
                            .notice("Save or discard your changes before switching folders.");
                        return;
                    }
                    let state = open.clone();
                    crate::dialogs::run(
                        cx,
                        || rfd::FileDialog::new().pick_folder(),
                        move |folder, _| state.set_workspace_root(folder),
                    );
                }))
                .child(action("files-refresh", "Refresh", &p, move |_, _| {
                    let paths = read_recover(&refresh.files.branches)
                        .keys()
                        .cloned()
                        .collect::<Vec<_>>();
                    for path in paths {
                        refresh.read_branch(path);
                    }
                })),
        )
        .when(can_resume, |el| {
            el.child(action(
                "files-resume",
                "Return to preview",
                &p,
                move |_, _| resume.files.select(),
            ))
        })
        .child(list)
        .into_any_element()
}
pub(super) fn render(
    st: &Arc<HarnessWorkspaceState>,
    p: &GestuPalette,
    width: f32,
    editor: &Entity<TextareaState>,
    dirty: bool,
    save: HarnessSavePreviewCallback,
    on_file_context_menu: FileContextMenuCallback,
) -> AnyElement {
    let preview = st.showing_preview();
    let focus = st.file_focus();
    let show_tree = !preview || (!focus && width >= 800.);
    let tree_width = if !preview {
        width
    } else if show_tree {
        (width * 0.32).clamp(264., 380.)
    } else {
        0.
    };
    let back = st.clone();
    let expand = st.clone();
    let discard = st.clone();
    let msg = read_recover(&st.files.message).clone();
    let mut body = div().flex_1().w_full().min_h_0().flex().flex_row();
    if preview {
        let bar = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(6.))
            .p(px(8.))
            .when(!focus, |el| {
                el.child(action("files-back", "Folders", p, move |_, _| {
                    back.files.preview.store(false, Relaxed);
                }))
            })
            .child(div().flex_1())
            .when(dirty, |el| {
                el.child(action("files-discard", "Discard edits", p, move |_, _| {
                    *write_recover(&discard.preview_editor_synced) = None;
                    discard.files.notice("");
                }))
            })
            .child(action(
                "files-focus",
                if focus {
                    "Exit full screen"
                } else {
                    "Full screen"
                },
                p,
                move |w, _| {
                    if focus {
                        expand.exit_file_focus(w);
                    } else {
                        expand.files.focus.store(true, Relaxed);
                        if !w.is_fullscreen() {
                            expand.files.entered_fullscreen.store(true, Relaxed);
                            w.toggle_fullscreen();
                        }
                    }
                },
            ));
        body = body.child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(bar)
                .child(render_file_preview_tab(
                    st,
                    p,
                    hairline(p),
                    width - tree_width,
                    editor,
                    dirty,
                    save,
                    on_file_context_menu.clone(),
                )),
        );
    }
    if show_tree {
        body = body.child(tree(st, *p, tree_width, dirty, on_file_context_menu));
    }
    div()
        .size_full()
        .flex()
        .flex_col()
        .min_h_0()
        .overflow_hidden()
        .bg(argb_to_hsla(p.background))
        .text_color(argb_to_hsla(p.on_background))
        .when(!msg.is_empty(), |el| {
            el.child(
                div().w_full().px(px(8.)).pt(px(8.)).child(
                    callout_shell(CalloutTone::Error, p)
                        .w_full()
                        .px(px(10.))
                        .py(px(7.))
                        .text_size(px(12.))
                        .text_color(argb_to_hsla(p.on_error_container))
                        .child(msg),
                ),
            )
        })
        .child(body)
        .into_any_element()
}
