//! The ticker's pinned view. It borrows the active conversation and the
//! current voice session. Never enumerate a folder or store a second chat.
use super::*;
use gestu_storage::models::CreatedFile;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    History,
    Files,
}

#[derive(Default)]
struct Folder {
    path: PathBuf,
    children: BTreeMap<String, Folder>,
    files: BTreeMap<String, PathBuf>,
}

impl Folder {
    fn add(&mut self, path: PathBuf) {
        let Some(name) = path.file_name() else { return };
        let mut dir = self;
        for c in path
            .parent()
            .unwrap_or(std::path::Path::new(""))
            .components()
        {
            let part = c.as_os_str();
            let prefix = dir.path.join(part);
            dir = dir
                .children
                .entry(part.to_string_lossy().to_lowercase())
                .or_insert_with(|| Folder {
                    path: prefix,
                    ..Default::default()
                });
        }
        dir.files
            .insert(name.to_string_lossy().to_lowercase(), path);
    }

    fn flatten(&self, level: i32, closed: &HashSet<PathBuf>, out: &mut Vec<Entry>) {
        for item in self.children.values() {
            let mut node = item;
            // Compress only the unbranched root, e.g. C:\Users\Me\Documents.
            while level == 0 && node.files.is_empty() && node.children.len() == 1 {
                node = node.children.values().next().unwrap();
            }
            let expanded = !closed.contains(&node.path);
            out.push(Entry {
                depth: level,
                path: node.path.clone(),
                folder: Some(expanded),
            });
            if expanded {
                node.flatten(level + 1, closed, out);
            }
        }
        for path in self.files.values() {
            out.push(Entry {
                depth: level,
                path: path.clone(),
                folder: None,
            });
        }
    }
}

struct Entry {
    depth: i32,
    path: PathBuf,
    folder: Option<bool>,
}

struct Message {
    at: i64,
    label: &'static str,
    text: String,
    user: bool,
}

fn history(chat: &[ChatMessage], voice: &[ChatMessage]) -> Vec<Message> {
    let mut all = Vec::new();
    for (messages, spoken) in [(voice, true), (chat, false)] {
        let mut count = 0;
        for m in messages.iter().rev() {
            if m.status_note
                || m.pending
                || m.ui_submission.is_some()
                || !matches!(m.role, ChatRole::User | ChatRole::Assistant)
            {
                continue;
            }
            let text = m.text();
            let user = m.role == ChatRole::User;
            let task = if spoken && !user {
                text.strip_prefix("Sent for work, completion unconfirmed: ")
            } else {
                None
            };
            let body = task.unwrap_or(&text).trim();
            if body.is_empty() {
                continue;
            }
            let label = match (spoken, user, task.is_some()) {
                (_, _, true) => "Sent to agent",
                (true, true, _) => "You  ·  Voice",
                (true, false, _) => "Gestu  ·  Voice",
                (false, true, _) => "You  ·  Chat",
                _ => "Gestu  ·  Chat",
            };
            let text = crate::voice::dialogue::excerpt(body, 6000);
            all.push(Message {
                at: m.timestamp_epoch_ms,
                label,
                text,
                user,
            });
            count += 1;
            if count >= 120 {
                break;
            }
        }
    }
    all.reverse();
    all.sort_by_key(|m| m.at);
    all.dedup_by(|next, prev| {
        next.user
            && prev.label == "Sent to agent"
            && prev.text == next.text
            && next.at.abs_diff(prev.at) < 5000
    });
    all.drain(..all.len().saturating_sub(120));
    all
}

#[derive(Default)]
pub(super) struct Panel {
    id: String,
    chat: Weak<Vec<ChatMessage>>,
    voice_id: String,
    voice: Vec<ChatMessage>,
    messages: Vec<Message>,
    root: Folder,
    count: usize,
    closed: HashSet<PathBuf>,
    tab: Tab,
    scroll: [i32; 2],
    metrics: Vec<i32>,
    measure_key: (i32, i32),
    rows: Vec<Entry>,
    page: i32,
    limit: i32,
    step: i32,
    top: i32,
    tabs: i32,
    width: i32,
}

impl Panel {
    pub(super) fn new(id: String) -> Self {
        Self {
            id,
            scroll: [i32::MAX, 0],
            ..Self::default()
        }
    }
    pub(super) fn belongs_to(&self, c: &AppController) -> bool {
        self.id == *read_recover(&c.current_conversation_id)
    }
    fn update_files(&mut self, files: Vec<CreatedFile>, root: &std::path::Path) {
        self.root = Folder::default();
        self.count = files.len();
        for f in files {
            let path = PathBuf::from(f.path);
            self.root.add(if path.is_absolute() {
                path
            } else {
                root.join(path)
            });
        }
        self.refresh_rows();
    }
    fn refresh_rows(&mut self) {
        self.rows.clear();
        self.root.flatten(0, &self.closed, &mut self.rows);
    }
    pub(super) fn sync(&mut self, c: &AppController) -> bool {
        let chat = read_recover(&c.chat_messages).clone();
        let new_chat = !self.chat.ptr_eq(&Arc::downgrade(&chat));
        let voice = c.dialogue.ticker_log(&mut self.voice_id);
        if !new_chat && voice.is_none() {
            return false;
        }
        if let Some(v) = voice {
            self.voice = v
        }
        if new_chat {
            self.chat = Arc::downgrade(&chat);
            self.update_files(
                crate::ui::work::created_files(&chat),
                &c.registry.context.workspace_dir,
            );
        }
        self.messages = history(&chat, &self.voice);
        self.metrics.clear();
        true
    }

    fn position(&self) -> i32 {
        self.scroll[self.tab as usize].min(self.limit)
    }
    pub(super) fn scroll(&mut self, delta: i32) {
        let offset = (self.position() + delta).clamp(0, self.limit);
        self.scroll[self.tab as usize] = if self.tab == Tab::History && offset == self.limit {
            i32::MAX
        } else {
            offset
        };
    }
    pub(super) fn wheel(&mut self, delta: i32) {
        self.scroll(-delta.signum() * self.step * 2);
    }

    pub(super) fn click(&mut self, x: i32, y: i32) -> Option<PathBuf> {
        if y < self.tabs {
            return None;
        }
        if y < self.top {
            self.tab = if x < self.width / 2 {
                Tab::History
            } else {
                Tab::Files
            };
        } else if y >= self.top + self.page {
            if x < self.width / 4 {
                self.scroll(-self.page + self.step)
            } else if x >= self.width * 3 / 4 {
                self.scroll(self.page - self.step)
            } else if self.tab == Tab::History {
                self.scroll[0] = i32::MAX
            } else {
                self.scroll[1] = 0
            }
        } else if self.tab == Tab::Files {
            let index = ((y - self.top + self.position()) / self.step) as usize;
            if let Some(row) = self.rows.get(index) {
                let path = row.path.clone();
                if row.folder.is_none() {
                    return Some(path);
                }
                if !self.closed.remove(&path) {
                    self.closed.insert(path);
                }
                self.refresh_rows();
            }
        }
        None
    }

    pub(super) unsafe fn paint(&mut self, buf: &mut Canvas, head: i32, size: i32, dpi: i32) {
        let s = |v: i32| (v * dpi + 48) / 96;
        let w = buf.w;
        let pad = s(14);
        let h = buf.h;
        let tab_h = size + s(21);
        let footer = size + s(19);
        let top = head + tab_h;
        let bottom = h - footer;
        self.page = bottom - top;
        self.top = top;
        self.tabs = head;
        self.width = w;
        let accent = 0x8fd4ff;
        let gold = 0xffcf83;
        let muted = 0x9db2cd;
        let white = 0xe9eff8;
        let rect = |left, top, right, bottom| RECT {
            left,
            top,
            right,
            bottom,
        };
        let band = |buf: &mut Canvas, left: i32, top: i32, right: i32, bottom: i32, color: u32| {
            for row in buf
                .pixels()
                .chunks_exact_mut(w as usize)
                .take(bottom.max(0) as usize)
                .skip(top.max(0) as usize)
            {
                row[left.clamp(0, w) as usize..right.clamp(left, w) as usize].fill(color);
            }
        };
        for (i, (tab, title)) in [
            (Tab::History, format!("History   {}", self.messages.len())),
            (Tab::Files, format!("Files   {}", self.count)),
        ]
        .into_iter()
        .enumerate()
        {
            let left = i as i32 * w / 2;
            let active = self.tab == tab;
            if active {
                band(buf, left, head, left + w / 2, top, 0x1a2a3e);
                band(buf, left + pad, top - s(2), left + w / 2 - pad, top, accent);
            }
            buf.label(
                &title,
                rect(left + pad, head, left + w / 2, top),
                size,
                true,
                if active { accent } else { muted },
            );
        }
        let content = if self.tab == Tab::Files {
            self.step = size + s(16);
            self.rows.len() as i32 * self.step
        } else {
            self.step = size + s(5);
            if self.measure_key != (w, size) || self.metrics.len() != self.messages.len() {
                self.measure_key = (w, size);
                self.metrics = self
                    .messages
                    .iter()
                    .map(|msg| {
                        let mut r = rect(0, 0, w - 2 * pad, 0);
                        buf.text(&msg.text, &mut r, size, false, white, Some(0))
                            .max(size)
                            + size
                            + s(25)
                    })
                    .collect();
            }
            self.metrics.iter().sum()
        };
        self.limit = (content - self.page).max(0);
        self.scroll(0);
        let pos = self.position();
        let saved = SaveDC(buf.dc);
        if saved == 0 {
            return;
        }
        let _ = IntersectClipRect(buf.dc, 0, top, w, bottom);
        if content == 0 {
            let (title, help) = if self.tab == Tab::Files {
                (
                    "No files yet",
                    "Files created in this chat will appear here, grouped by folder.",
                )
            } else {
                (
                    "No history yet",
                    "Your chat messages and current voice conversation will appear here.",
                )
            };
            buf.label(
                title,
                rect(pad, top + s(20), w - pad, top + s(50)),
                size,
                true,
                white,
            );
            buf.text(
                help,
                &mut rect(pad, top + s(52), w - pad, bottom),
                size,
                false,
                muted,
                Some(0),
            );
        } else if self.tab == Tab::History {
            let mut y = top - pos;
            for (msg, height) in self.messages.iter().zip(&self.metrics) {
                if y >= bottom {
                    break;
                }
                // At the latest position, avoid a clipped word just under the
                // tab bar. It is still available by scrolling up.
                let fragment = pos == self.limit && y < top && y + height < top + self.page / 4;
                if y + height > top && !fragment {
                    let by = y + s(8);
                    let line = by + size + s(8);
                    let time = chrono::DateTime::from_timestamp_millis(msg.at)
                        .map(|v| v.with_timezone(&chrono::Local).format("%H:%M").to_string())
                        .unwrap_or_default();
                    buf.label(
                        msg.label,
                        rect(pad, by, w - pad - size * 3, line),
                        size - 1,
                        true,
                        if msg.user { gold } else { accent },
                    );
                    buf.label(
                        &time,
                        rect(w - pad - size * 3, by, w, line),
                        size - 1,
                        false,
                        muted,
                    );
                    buf.text(
                        &msg.text,
                        &mut rect(pad, line, w - pad, y + height - s(4)),
                        size,
                        false,
                        white,
                        Some(0),
                    );
                    let end = y + height;
                    if end < bottom && end > top {
                        band(buf, pad, end - 1, w - pad, end, 0x263448);
                    }
                }
                y += height;
            }
        } else {
            for (i, row) in self
                .rows
                .iter()
                .enumerate()
                .skip((pos / self.step) as usize)
            {
                let y = top - pos + (i as i32) * self.step;
                if y >= bottom {
                    break;
                }
                let left = pad + (row.depth * s(16)).min(w / 3);
                for level in 0..row.depth.min(8) {
                    let guide = pad + s(level * 16 + 5);
                    if guide < left {
                        band(
                            buf,
                            guide,
                            y.max(top),
                            guide + 1,
                            (y + self.step).min(bottom),
                            0x2c3b50,
                        );
                    }
                }
                let folder = row.folder.is_some();
                let color = if folder { gold } else { white };
                let name = if row.depth == 0 {
                    row.path.display().to_string()
                } else {
                    row.path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string()
                };
                let name = if name.chars().count() > 42 && folder {
                    format!(
                        "{}…{}",
                        name.chars().take(3).collect::<String>(),
                        name.chars()
                            .skip(name.chars().count() - 34)
                            .collect::<String>()
                    )
                } else {
                    name
                };
                let glyph = match row.folder {
                    Some(true) => "⌄",
                    Some(false) => "›",
                    None => "·",
                };
                buf.label(
                    glyph,
                    rect(left, y, left + s(18), y + self.step),
                    size + s(3),
                    true,
                    if folder { gold } else { accent },
                );
                buf.label(
                    &name,
                    rect(left + s(18), y, w - pad - s(20), y + self.step),
                    size,
                    folder,
                    color,
                );
                if !folder {
                    buf.label(
                        "↗",
                        rect(w - pad - s(15), y, w, y + self.step),
                        size,
                        false,
                        muted,
                    );
                }
            }
        }
        let _ = RestoreDC(buf.dc, saved);
        if self.limit > 0 {
            let thumb = (self.page * self.page / content).max(s(14));
            let y = top + ((self.page - thumb) as i64 * pos as i64 / self.limit as i64) as i32;
            band(buf, w - s(5), y, w - s(2), y + thumb, 0x577595);
        }
        band(buf, 0, bottom, w, bottom + 1, 0x344358);
        let in_history = self.tab == Tab::History;
        let footer_text = if in_history {
            if pos < self.limit {
                "Jump to latest"
            } else {
                "Latest"
            }
        } else if pos > 0 {
            "Back to top"
        } else {
            "Show in Explorer"
        };
        buf.label(
            "↑",
            rect(pad, bottom, w / 4, h),
            size + s(3),
            true,
            if pos > 0 { accent } else { 0x50647f },
        );
        let center = (w - (footer_text.chars().count() as i32 * (size - 1)) / 2) / 2;
        buf.label(
            footer_text,
            rect(center.max(w / 5), bottom, w - pad - s(20), h),
            size - 1,
            false,
            muted,
        );
        buf.label(
            "↓",
            rect(w - pad - s(14), bottom, w, h),
            size + s(3),
            true,
            if pos < self.limit { accent } else { 0x50647f },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Panel {
        let mut p = Panel::new("demo".into());
        let files = [
            r"D:\Projects\Field notes\Reports\Overview.pdf",
            r"D:\Projects\Field notes\Reports\Tables\Observations.csv",
            r"D:\Projects\Field notes\Reports\Tables\Locations.xlsx",
            r"D:\Projects\Field notes\Images\Map.png",
            r"D:\Projects\Field notes\Images\Site plan.svg",
            r"D:\Projects\Field notes\Readme.md",
        ];
        p.update_files(
            files
                .into_iter()
                .map(|path| CreatedFile {
                    path: path.into(),
                    size_bytes: 50,
                })
                .collect(),
            std::path::Path::new("D:\\"),
        );
        for (i, (label, text)) in [
            ("You  ·  Chat", "Create a folder for the field notes."),
            (
                "Gestu  ·  Chat",
                "I created the folder and saved the map, site plan and notes.",
            ),
            ("You  ·  Voice", "Where did you save the tables?"),
            (
                "Gestu  ·  Voice",
                "They’re in Reports, under Tables. You can find both files in the Files tab.",
            ),
            ("You  ·  Voice", "Did the final report include the map?"),
            (
                "Gestu  ·  Voice",
                "Yes. The map is on page two of Overview.pdf, just before the observations.",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            p.messages.push(Message {
                at: 1797703200000 + i as i64 * 61000,
                label,
                text: text.into(),
                user: i % 2 == 0,
            });
        }
        p
    }

    unsafe fn preview(frame: &mut TickerFrame, name: &str) {
        if let Some(dir) = std::env::var_os("GESTU_TICKER_PREVIEW") {
            let w = frame.canvas.w as u32;
            let h = frame.canvas.h as u32;
            let pixels = frame
                .canvas
                .pixels()
                .iter()
                .flat_map(|px| {
                    let [b, g, r, a] = px.to_le_bytes();
                    [r, g, b, a]
                })
                .collect::<Vec<_>>();
            image::save_buffer(
                PathBuf::from(dir).join(format!("{name}.png")),
                &pixels,
                w,
                h,
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
    }
    #[test]
    fn pages_and_folder_targets_follow_the_rendered_layout() {
        unsafe {
            for dpi in [96, 144, 192] {
                let mut p = sample();
                let mut v = super::super::tests::fixture(Signal::Listening);
                v.card = None;
                v.working = false;
                v.compact = true;
                v.size = 14;
                let mut frame = render_surface(&v, dpi, Some(&mut p)).unwrap();
                frame.draw(&pulse::Pulse::default(), Signal::Listening, 0.3);
                if dpi == 144 {
                    preview(&mut frame, "history");
                }
                assert!(p.position() > 0);
                let last = p.position();
                p.wheel(5);
                assert!(p.position() < last);
                p.click(p.width / 2, p.top + p.page + 2);
                assert_eq!(p.position(), last);
                p.click(p.width * 3 / 4, p.tabs + 2);
                let mut frame = render_surface(&v, dpi, Some(&mut p)).unwrap();
                frame.draw(&pulse::Pulse::default(), Signal::Listening, 0.4);
                if dpi == 144 {
                    preview(&mut frame, "files");
                }
                assert_eq!(p.rows.len(), 10);
                assert_eq!(
                    p.click(50, p.top + p.step * 2 + 1).unwrap(),
                    PathBuf::from(r"D:\Projects\Field notes\Images\Map.png")
                );
                assert!(p.click(50, p.top + p.step + 1).is_none());
                assert_eq!(p.rows.len(), 8);
                p.click(50, p.top + p.step + 1);
                assert_eq!(p.rows.len(), 10);
            }
        }
    }

    #[test]
    fn history_never_includes_private_parts_or_doubled_handoffs() {
        let msg = |role, text: &str, at| ChatMessage {
            role,
            parts: vec![
                MessagePart::Text(text.into()),
                MessagePart::Reasoning("private".into()),
            ],
            timestamp_epoch_ms: at,
            id: at.to_string(),
            pending: false,
            status_note: false,
            attachments: vec![],
            created_files: vec![],
            stat: None,
            responses_id: None,
            ui_submission: None,
            fallback_service_name: None,
        };
        let mut note = msg(ChatRole::Assistant, "private", 7);
        note.status_note = true;
        let h = history(
            &[
                msg(ChatRole::User, "Send the draft", 3),
                msg(ChatRole::Tool, "private", 4),
                note,
                msg(ChatRole::Assistant, "Done", 5),
            ],
            &[
                msg(ChatRole::User, "Go ahead", 1),
                msg(
                    ChatRole::Assistant,
                    "Sent for work, completion unconfirmed: Send the draft",
                    2,
                ),
            ],
        );
        assert_eq!(
            h.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(),
            ["Go ahead", "Send the draft", "Done"]
        );
    }
}
