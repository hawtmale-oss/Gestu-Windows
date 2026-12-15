//! Selectable rich text element integrating with `gpui_kit::base::TextSelectionLayer`
//! for drag-to-highlight, double/triple-click selection, `Ctrl+C` copy, clickable web &
//! local-file links, and right-click context menus on local file paths.

use std::cell::Cell;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::base::{
    TextSelectionHandle, TextSelectionRegistration, TextSelectionRun,
};
use gpui_kit::{
    App, BorderStyle, Bounds, Corners, CursorStyle, Edges, Element, ElementId, GlobalElementId,
    Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, MouseButton, MouseDownEvent,
    MouseUpEvent, PaintQuad, Pixels, Point, SharedString, StyledText, Subscription, TextLayout,
    Window, transparent_black,
};

/// Callback invoked when the user right-clicks a detected local file or directory path.
pub type FileContextMenuCallback =
    Arc<dyn Fn(Point<Pixels>, PathBuf, &mut Window, &mut App) + 'static>;

/// Actionable target attached to a UTF-8 byte range inside a [`SelectableRichText`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextTarget {
    /// Safe external URL (`http://`, `https://`, `mailto:`).
    ExternalUrl(String),
    /// Local filesystem file or folder.
    LocalPath(PathBuf),
}

/// An interactive UTF-8 byte range inside a [`SelectableRichText`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InteractiveRange {
    pub range: Range<usize>,
    pub target: TextTarget,
}

/// Retained element state persisted across frames by GPUI element ID.
struct RetainedSelectionState {
    handle: TextSelectionHandle,
    _refresh: Subscription,
    down_target: Rc<Cell<Option<(Point<Pixels>, usize)>>>,
}

/// Rich text that supports:
/// - Window-scoped drag-to-highlight, word/line selection, cross-block selection, and `Ctrl+C`
/// - `IBeam` cursor over text and `PointingHand` cursor over links & file paths
/// - Left-click (without drag) to open web links or local files/folders
/// - Right-click on local file/folder paths to open the file context menu (Reveal in Explorer)
pub struct SelectableRichText {
    id: ElementId,
    text: SharedString,
    styled_text: StyledText,
    document_order: u64,
    selection_color: Hsla,
    interactive_ranges: Arc<Vec<InteractiveRange>>,
    on_file_context_menu: Option<FileContextMenuCallback>,
}

impl SelectableRichText {
    pub fn new(
        id: impl Into<ElementId>,
        text: impl Into<SharedString>,
        styled_text: StyledText,
        document_order: u64,
        selection_color: Hsla,
    ) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            styled_text,
            document_order,
            selection_color,
            interactive_ranges: Arc::new(Vec::new()),
            on_file_context_menu: None,
        }
    }

    pub fn with_interactive_ranges(
        mut self,
        ranges: Vec<InteractiveRange>,
        on_file_context_menu: Option<FileContextMenuCallback>,
    ) -> Self {
        self.interactive_ranges = Arc::new(ranges);
        self.on_file_context_menu = on_file_context_menu;
        self
    }

    fn paint_selection(
        layout: &TextLayout,
        range: Range<usize>,
        color: Hsla,
        window: &mut Window,
    ) {
        if range.is_empty() {
            return;
        }
        let (Some(start), Some(end)) = (
            layout.position_for_index(range.start),
            layout.position_for_index(range.end),
        ) else {
            return;
        };
        for bounds in selection_quad_bounds(start, end, layout.bounds(), layout.line_height()) {
            window.paint_quad(PaintQuad {
                bounds,
                background: color.into(),
                corner_radii: Corners::default(),
                border_widths: Edges::default(),
                border_color: transparent_black(),
                border_style: BorderStyle::default(),
            });
        }
    }
}

fn selection_quad_bounds(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> Vec<Bounds<Pixels>> {
    if start.y == end.y {
        return vec![Bounds::from_corners(
            start,
            Point::new(end.x, end.y + line_height),
        )];
    }

    let mut quads = vec![Bounds::from_corners(
        start,
        Point::new(bounds.right(), start.y + line_height),
    )];
    if end.y > start.y + line_height {
        quads.push(Bounds::from_corners(
            Point::new(bounds.left(), start.y + line_height),
            Point::new(bounds.right(), end.y),
        ));
    }
    quads.push(Bounds::from_corners(
        Point::new(bounds.left(), end.y),
        Point::new(end.x, end.y + line_height),
    ));
    quads
}

fn find_interactive_index(
    layout: &TextLayout,
    ranges: &[InteractiveRange],
    position: Point<Pixels>,
) -> Option<usize> {
    if ranges.is_empty() {
        return None;
    }
    let idx = layout.index_for_position(position).ok()?;
    ranges
        .iter()
        .position(|ir| ir.range.start <= idx && idx < ir.range.end)
}

pub struct SelectableLayoutState {
    handle: TextSelectionHandle,
    down_target: Rc<Cell<Option<(Point<Pixels>, usize)>>>,
}

impl Element for SelectableRichText {
    type RequestLayoutState = SelectableLayoutState;
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let state = window.with_element_state(
            global_id.expect("SelectableRichText must have a stable element id"),
            |retained: Option<RetainedSelectionState>, window| {
                let retained = retained.unwrap_or_else(|| {
                    let handle = TextSelectionHandle::new(self.text.to_string(), cx);
                    let refresh = handle.refresh_window_on_change(window, cx);
                    RetainedSelectionState {
                        handle,
                        _refresh: refresh,
                        down_target: Rc::new(Cell::new(None)),
                    }
                });
                (
                    SelectableLayoutState {
                        handle: retained.handle.clone(),
                        down_target: Rc::clone(&retained.down_target),
                    },
                    retained,
                )
            },
        );
        let (layout_id, ()) = self
            .styled_text
            .request_layout(global_id, inspector_id, window, cx);
        (layout_id, state)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.styled_text
            .prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let registration = TextSelectionRegistration::new(hitbox.clone(), bounds)
            .with_document_order(self.document_order)
            .with_text_bounds(vec![bounds])
            .with_rendered_element(&state.handle, window, cx);
        state.handle.register(registration, window, cx);
        hitbox
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled_text.layout().clone();

        // Update window selection projection and paint highlight quads behind glyphs.
        let projection = state.handle.update_runs(
            &[
                TextSelectionRun::new(self.text.clone(), layout.clone(), bounds)
                    .with_document_order(self.document_order),
            ],
            cx,
        );
        for range in projection.ranges().iter().flatten().cloned() {
            Self::paint_selection(&layout, range, self.selection_color, window);
        }

        // Set text I-beam cursor by default; upgrade to pointing hand ONLY when hovering an
        // interactive link or file path (checking `hitbox.is_hovered` first avoids extra
        // mouse-position subscriptions on non-hovered paragraphs).
        window.set_cursor_style(CursorStyle::IBeam, hitbox);
        if !self.interactive_ranges.is_empty()
            && hitbox.is_hovered(window)
            && find_interactive_index(&layout, &self.interactive_ranges, window.mouse_position())
                .is_some()
        {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }

        // Paint the glyphs on top of selection quads.
        self.styled_text.paint(
            global_id,
            inspector_id,
            bounds,
            &mut (),
            &mut (),
            window,
            cx,
        );

        // Register click and right-click handlers only if this run has links or local paths.
        if !self.interactive_ranges.is_empty() {
            // Left mouse down: record target candidate without stopping propagation so
            // TextSelectionLayer can start a drag highlight seamlessly.
            {
                let hb = hitbox.clone();
                let lay = layout.clone();
                let ranges = Arc::clone(&self.interactive_ranges);
                let down_slot = Rc::clone(&state.down_target);
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, _cx| {
                    if !phase.bubble() || ev.button != MouseButton::Left {
                        return;
                    }
                    if ev.click_count == 1 && hb.is_hovered(window) {
                        let hit = find_interactive_index(&lay, &ranges, ev.position)
                            .map(|idx| (ev.position, idx));
                        down_slot.set(hit);
                    } else {
                        down_slot.set(None);
                    }
                });
            }

            // Left mouse up: if pointer didn't drag and landed on the same target, activate it.
            {
                let hb = hitbox.clone();
                let lay = layout.clone();
                let ranges = Arc::clone(&self.interactive_ranges);
                let down_slot = Rc::clone(&state.down_target);
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                    if !phase.bubble() || ev.button != MouseButton::Left {
                        return;
                    }
                    let Some((down_pos, down_idx)) = down_slot.take() else {
                        return;
                    };
                    if ev.click_count != 1 || !hb.is_hovered(window) {
                        return;
                    }
                    let dx = f32::from(ev.position.x - down_pos.x);
                    let dy = f32::from(ev.position.y - down_pos.y);
                    if dx.hypot(dy) >= 4.5 {
                        return;
                    }
                    if find_interactive_index(&lay, &ranges, ev.position) != Some(down_idx) {
                        return;
                    }
                    if let Some(ir) = ranges.get(down_idx) {
                        match &ir.target {
                            TextTarget::ExternalUrl(url) => cx.open_url(url.trim()),
                            TextTarget::LocalPath(path) => {
                                let _ = crate::ui::file_paths::open_path_default(path);
                            }
                        }
                    }
                });
            }

            // Right mouse down on a local file/folder path: open the File Context Menu
            // (with "Reveal in File Explorer" at the top) and stop propagation so the
            // generic message menu does not override it.
            if let Some(on_file_ctx) = self.on_file_context_menu.clone() {
                let hb = hitbox.clone();
                let lay = layout;
                let ranges = Arc::clone(&self.interactive_ranges);
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if !phase.bubble() || ev.button != MouseButton::Right || !hb.is_hovered(window)
                    {
                        return;
                    }
                    if let Some(idx) = find_interactive_index(&lay, &ranges, ev.position)
                        && let Some(ir) = ranges.get(idx)
                        && let TextTarget::LocalPath(path) = &ir.target
                    {
                        cx.stop_propagation();
                        on_file_ctx(ev.position, path.clone(), window, cx);
                    }
                });
            }
        }
    }
}
