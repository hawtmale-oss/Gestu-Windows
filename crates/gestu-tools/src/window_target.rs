//! Opaque, conversation-scoped window references. Never accept raw handles from a model.
use super::*;
use crate::control;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::POINT,
    Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub id: String,
    raw: usize,
    pub pid: u32,
    thread: u32,
    class: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bounds {
    pub rect: [i32; 4],
    pub dpi: u32,
}
struct Snapshot {
    id: String,
    controls: Vec<Value>,
    depth: usize,
    limit: usize,
    truncated: bool,
}
struct Entry {
    owner: String,
    window: Window,
    seen: Instant,
    snapshot: Option<Snapshot>,
}
static WINDOWS: Mutex<VecDeque<Entry>> = Mutex::new(VecDeque::new());

fn owner(ctx: &ToolContext) -> String {
    let conversation = ctx.conversation_id.clone().unwrap_or_else(control::owner);
    format!(
        "{:?}:{:?}:{:?}:{:?}",
        ctx.data_dir, conversation, ctx.subagent_mode, ctx.browser_profile
    )
}
fn token() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..16].to_string()
}

impl Window {
    pub fn handle(&self) -> HWND {
        HWND(self.raw as *mut _)
    }
    fn identify(hwnd: HWND, id: String) -> Result<Self, String> {
        unsafe {
            let mut pid = 0;
            let thread = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut buf = [0u16; 256];
            let len = GetClassNameW(hwnd, &mut buf);
            if thread == 0
                || pid == 0
                || len <= 0
                || !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
            {
                return Err(
                    "Window unavailable or minimized. Restore it and inspect again.".into(),
                );
            }
            Ok(Self {
                id,
                raw: hwnd.0 as usize,
                pid,
                thread,
                class: String::from_utf16_lossy(&buf[..len as usize]),
            })
        }
    }
    pub fn check(&self) -> Result<(), String> {
        if Self::identify(self.handle(), self.id.clone())? != *self {
            return Err("Window replaced. Inspect again.".into());
        }
        Ok(())
    }
    pub fn contains(&self, (x, y): (i32, i32)) -> bool {
        unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) == self.handle() }
    }
    pub fn bounds(&self) -> Result<Bounds, String> {
        self.check()?;
        unsafe {
            let mut r = RECT::default();
            let h = self.handle();
            if DwmGetWindowAttribute(
                h,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut r as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
            .is_err()
            {
                GetWindowRect(h, &mut r).map_err(|e| e.to_string())?;
            }
            let rect = [r.left, r.top, r.right - r.left, r.bottom - r.top];
            let dpi = GetDpiForWindow(h);
            if rect[2] <= 0 || rect[3] <= 0 || dpi == 0 {
                return Err("Invalid window bounds".into());
            }
            Ok(Bounds { rect, dpi })
        }
    }
}
pub fn select(a: &Value, ctx: &ToolContext) -> Result<Window, String> {
    control::check()?;
    let owner = owner(ctx);
    let title = a["window_title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if a.get("window_title").is_some() && title.is_none() {
        return Err("Invalid window title".into());
    }
    let hwnd = if a.get("window_id").is_some() {
        if title.is_some() {
            return Err("Use window_id or window_title".into());
        }
        None
    } else if let Some(t) = title {
        Some(find_window_by_title(t).ok_or(
            "Expected one visible window matching the title. Specify a more precise title.",
        )?)
    } else {
        Some(unsafe { GetForegroundWindow() })
    };
    let mut entries = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    entries.retain(|e| e.seen.elapsed() < Duration::from_secs(1200));
    let w = if let Some(h) = hwnd {
        Some(Window::identify(h, token())?)
    } else {
        None
    };
    if let Some(i) = entries.iter().position(|e| {
        e.owner == owner
            && match &w {
                Some(win) => {
                    e.window.raw == win.raw
                        && e.window.pid == win.pid
                        && e.window.thread == win.thread
                        && e.window.class == win.class
                }
                None => a["window_id"] == e.window.id,
            }
    }) {
        let mut e = entries.remove(i).unwrap();
        e.window.check()?;
        e.seen = Instant::now();
        let win = e.window.clone();
        entries.push_back(e);
        return Ok(win);
    }
    let window = w.ok_or("Window reference expired. Inspect by title again.")?;
    if entries.len() >= 32 {
        entries.pop_front();
    }
    entries.push_back(Entry {
        owner,
        window: window.clone(),
        seen: Instant::now(),
        snapshot: None,
    });
    Ok(window)
}

fn delta(prev: &Snapshot, next: &Snapshot) -> Option<Value> {
    if prev.truncated || next.truncated || prev.depth != next.depth || prev.limit != next.limit {
        return None;
    }
    let updates: Vec<_> = next
        .controls
        .iter()
        .enumerate()
        .filter(|(i, c)| prev.controls.get(*i) != Some(*c))
        .map(|(i, c)| json!([i, c]))
        .collect();
    if updates.len() * 2 > next.controls.len() {
        return None;
    }
    Some(json!({"since":prev.id,"replace":updates,"length":next.controls.len()}))
}

pub async fn read(win: &Window, a: &Value, remember: bool) -> Result<Value, String> {
    let depth = a["max_depth"].as_u64().unwrap_or(5).clamp(1, 8) as usize;
    let limit = a["max_elements"].as_u64().unwrap_or(100).clamp(10, 250) as usize;
    let w = win.clone();
    let job = tokio::task::spawn_blocking(move || inspect_ui_tree(w.handle(), depth, limit));
    let mut result = tokio::time::timeout(Duration::from_secs(4), job)
        .await
        .map_err(|_| "UI Automation provider timed out")?
        .map_err(|e| e.to_string())?;
    control::check()?;
    win.check()?;
    if result["success"] != true {
        return Err(result["error"]
            .as_str()
            .unwrap_or("Tree unavailable")
            .into());
    }
    result["window_id"] = json!(win.id);
    if remember {
        let next = Snapshot {
            id: token(),
            controls: result["controls"].as_array().unwrap().clone(),
            depth,
            limit,
            truncated: result["truncated"] == true,
        };
        let mut entries = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = entries.iter_mut().find(|e| e.window == *win) {
            if let Some(prev) = &e.snapshot
                && a["since"] == prev.id
                && let Some(diff) = delta(prev, &next)
            {
                result.as_object_mut().unwrap().remove("controls");
                result["delta"] = diff;
            }
            result["snapshot_id"] = json!(next.id);
            e.snapshot = Some(next);
        }
    }
    Ok(result)
}

// Match a literal word or phrase, never a partial number inside a different label.
fn matches_label(name: &str, query: &str) -> bool {
    let name = name.to_lowercase();
    let q = query.trim().to_lowercase();
    !q.is_empty()
        && name.match_indices(&q).any(|(i, _)| {
            !name[..i].ends_with(char::is_alphanumeric)
                && !name[i + q.len()..].starts_with(char::is_alphanumeric)
        })
}
fn unique(tree: &Value, target: &str, role: Option<&str>) -> Result<Value, String> {
    if tree["truncated"] == true {
        return Err("Large control tree. Inspect it and use a specific control.".into());
    }
    let mut found = tree["controls"]
        .as_array()
        .ok_or("No controls")?
        .iter()
        .filter(|c| {
            c["enabled"] == true
                && c["type"] != "Window"
                && c["type"] != "Pane"
                && role.is_none_or(|r| {
                    c["type"]
                        .as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(r))
                })
                && c["name"].as_str().is_some_and(|s| matches_label(s, target))
        });
    let Some(one) = found.next() else {
        // Spoken labels often include a role. Prefer the literal phrase and
        // only relax it on a miss, restricting the new search to real buttons.
        if role.is_none() {
            if let Some((name, kind)) = target.trim().rsplit_once(' ') {
                if kind.eq_ignore_ascii_case("button") && !name.trim().is_empty() {
                    return unique(tree, name, Some("Button"));
                }
            }
        }
        return Err("No matching enabled control. Inspect desktop_ui_tree.".into());
    };
    if found.next().is_some() {
        return Err("Ambiguous control. Specify its full label or role.".into());
    }
    Ok(one.clone())
}
pub(super) async fn refresh_point(win: &Window, a: &Value) -> Result<(i32, i32), String> {
    let tree = read(win, &json!({"max_depth":8,"max_elements":250}), false).await?;
    let c = unique(
        &tree,
        a["target"].as_str().ok_or("Expected target label")?,
        a["role"].as_str(),
    )?;
    let coord = |k: &str| {
        c[k].as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or("No current click position")
    };
    Ok((coord("click_x")?, coord("click_y")?))
}
pub async fn click(mut a: Value, ctx: &ToolContext) -> Result<Value, String> {
    if (a.get("target").is_some() || a.get("expect_text").is_some())
        && !ctx.settings.is_tool_enabled("desktop_ui_tree", true)
    {
        return Err("UI inspection disabled".into());
    }
    let win = select(&a, ctx)?;
    if a.get("target").is_some() {
        if a.get("frame_id").is_some()
            || a.get("x").is_some()
            || a.get("y").is_some()
            || a["coord_space"] == "screenshot"
            || a["current_position"] == true
        {
            return Err("Use a target label or coordinates separately".into());
        }
        let (x, y) = refresh_point(&win, &a).await?;
        a["x"] = json!(x);
        a["y"] = json!(y);
    }
    let expect = if a.get("expect_text").is_some() {
        Some(
            a["expect_text"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or("Invalid expected text")?
                .to_owned(),
        )
    } else {
        None
    };
    let wait = a["timeout_ms"].as_u64().unwrap_or(1200).min(10000);
    let mut out = input::run_bound("desktop_click", a, ctx, Some(&win)).await?;
    out["window_id"] = json!(win.id);
    if let Some(text) = expect {
        verify(&mut out, &win, &text, wait).await;
    }
    Ok(out)
}
pub async fn verify(out: &mut Value, w: &Window, text: &str, ms: u64) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(ms.max(100));
    let verified = tokio::time::timeout_at(deadline, async {
        loop {
            let Ok(tree) = read(w, &Value::Null, false).await else {
                return false;
            };
            if tree["controls"].as_array().is_some_and(|list| {
                list.iter().any(|c| {
                    ["name", "value"].iter().any(|k| {
                        c[*k]
                            .as_str()
                            .is_some_and(|s| s.to_lowercase().contains(&text.to_lowercase()))
                    })
                })
            }) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await
    .unwrap_or(false);
    if verified {
        out["verification"] = json!("expected_text_found")
    } else {
        out["success"] = json!(false);
        out["verification"] = json!("condition_unconfirmed");
        out["error"] =
            json!("Action sent. Expected window text unconfirmed. Inspect before repeating.");
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(rows: Vec<Value>) -> Snapshot {
        Snapshot {
            id: "base".into(),
            controls: rows,
            depth: 5,
            limit: 100,
            truncated: false,
        }
    }

    #[test]
    fn patches_apply_to_exact_base_including_deletions() {
        let a = snapshot(vec![json!(1), json!(2), json!(3)]);
        let mut b = snapshot(vec![json!(1), json!(4)]);
        assert_eq!(
            delta(&a, &b),
            Some(json!({"since":"base","replace":[[1,4]],"length":2}))
        );
        assert_eq!(delta(&a, &a).unwrap()["replace"], json!([]));
        b.truncated = true;
        assert!(delta(&a, &b).is_none());
        b.truncated = false;
        b.limit = 20;
        assert!(delta(&a, &b).is_none());
        assert!(delta(&a, &snapshot(vec![json!(4), json!(5)])).is_none());
    }

    #[test]
    fn spoken_button_role_respects_literal_labels_and_ambiguity() {
        let mut t = json!({"controls":[
            {"type":"Button","name":"Send 217","enabled":true},
            {"type":"Text","name":"Send","enabled":true},
            {"type":"Text","name":"Refresh","enabled":true}
        ]});
        assert_eq!(unique(&t, "send Button", None).unwrap()["name"], "Send 217");
        assert!(unique(&t, "refresh button", None).is_err());
        assert!(unique(&t, "send button", Some("Text")).is_err());
        t["controls"][2] = json!({"type":"Button","name":"Send 222","enabled":true});
        assert!(unique(&t, "send button", None).is_err());
        t["controls"][2]["name"] = json!("Send Button");
        assert_eq!(
            unique(&t, "send button", None).unwrap()["name"],
            "Send Button"
        );
    }

    #[test]
    fn local_resolution_needs_an_unambiguous_complete_word() {
        let mut t = json!({"controls":[
            {"type":"Button","name":"Go 174","enabled":true},
            {"type":"Button","name":"Go 1742","enabled":true},
            {"type":"Text","name":"Go 174","enabled":true},
            {"type":"Button","name":"Go 174","enabled":false}
        ]});
        assert_eq!(unique(&t, "174", Some("button")).unwrap()["name"], "Go 174");
        for label in ["Go", "17", "174", ""] {
            assert!(unique(&t, label, None).is_err());
        }
        t["truncated"] = json!(true);
        assert!(unique(&t, "1742", None).is_err());
        assert!(matches_label("Grün • 591", "GRÜN"));
    }

    #[tokio::test]
    async fn rejects_unknown_ids_instead_of_switching_to_foreground() {
        let ctx = crate::tests::test_context(
            gestu_storage::settings::AppSettings::new(Arc::new(
                gestu_crypto::InMemorySettings::new(),
            )),
            std::env::temp_dir(),
        );
        assert!(select(&json!({"window_id":"unknown"}), &ctx).is_err());
        assert!(select(&json!({"window_title":"","window_id":"unknown"}), &ctx).is_err());
    }

    #[tokio::test]
    #[ignore = "requires the isolated Gestu window fixture"]
    async fn window_fixture() {
        use crate::control;
        use windows::Win32::UI::WindowsAndMessaging::*;
        let title = std::env::var("GESTU_WINDOW_FIXTURE").unwrap();
        assert!(title.starts_with("GestuFixture-"));
        let settings = gestu_storage::settings::AppSettings::new(Arc::new(
            gestu_crypto::InMemorySettings::new(),
        ));
        let dir = std::env::temp_dir().join(token());
        let ctx = crate::tests::test_context(settings, dir.clone());
        let tree = DesktopUiTreeTool
            .execute(json!({"window_title":title}), &ctx)
            .await;
        let id = tree["window_id"].as_str().expect("fixture window");
        let win = select(&json!({"window_id":id}), &ctx).unwrap();
        assert_eq!(
            win.pid,
            std::env::var("GESTU_WINDOW_FIXTURE_PID")
                .unwrap()
                .parse::<u32>()
                .unwrap()
        );
        let w = win.handle();
        let button = unique(&tree, "Send", Some("Button")).unwrap();
        let x = button["click_x"].as_i64().unwrap() as i32;
        let y = button["click_y"].as_i64().unwrap() as i32;
        assert!(!win.contains((x, y)), "fixture should be occluded");
        let cursor = || unsafe {
            let mut p = POINT::default();
            GetCursorPos(&mut p).unwrap();
            (p.x, p.y)
        };
        let before = cursor();
        let fg = unsafe { GetForegroundWindow() };
        assert_ne!(fg, w);
        let v = native::NativeAction
            .execute(
                json!({"window_id":id,"name":"Send","action":"invoke","expect_text":"Count 1"}),
                &ctx,
            )
            .await;
        assert_eq!(v["verification"], "expected_text_found", "{v}");
        assert_eq!(fg, unsafe { GetForegroundWindow() });
        assert_eq!(before, cursor());
        let changed = DesktopUiTreeTool
            .execute(json!({"window_id":id,"since":tree["snapshot_id"]}), &ctx)
            .await;
        assert_eq!(
            changed["delta"]["replace"].as_array().unwrap().len(),
            1,
            "{changed}"
        );
        assert!(changed["controls"].is_null());
        let again = DesktopUiTreeTool
            .execute(json!({"window_id":id,"since":tree["snapshot_id"]}), &ctx)
            .await;
        assert!(again["controls"].is_array());
        println!(
            "Verified covered button via {}, stationary cursor and foreground, delta {} vs full {} bytes",
            v["delivery"],
            changed.to_string().len(),
            again.to_string().len()
        );
        let img = capture::shot(&json!({"window_id":id}), &ctx).await.unwrap();
        assert_eq!(img["backend"], "wgc-window");
        let f = control::Frame::latest("desktop", "").unwrap();
        let (sx, sy) = f.scale();
        let px = (x as f64 - f.source[0]) / sx;
        let py = (y as f64 - f.source[1]) / sy;
        let path = img["path"].as_str().unwrap();
        let screenshot = image::open(path).unwrap().to_rgb8();
        let pixel = screenshot.get_pixel(px as u32 + 35, py as u32);
        assert!(
            pixel[1] > 120 && pixel[0] < 100,
            "expected the green button, got {pixel:?}"
        );
        std::fs::remove_file(path).unwrap();
        let mut r = RECT::default();
        unsafe {
            GetWindowRect(w, &mut r).unwrap();
            SetWindowPos(
                w,
                None,
                r.left + 500,
                r.top + 25,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        let moved = control::Frame::latest("desktop", "").unwrap();
        assert_eq!(
            moved.map(px, py).unwrap(),
            ((x + 500) as f64, (y + 25) as f64)
        );
        let crop=capture::shot(&json!({"window_id":id,"x":px-50.0,"y":py-20.0,"width":100,"height":40,"coord_space":"screenshot","zoom":2}),&ctx).await.unwrap();
        std::fs::remove_file(crop["path"].as_str().unwrap()).unwrap();
        assert_eq!(crop["width"], 200);
        let out=DesktopClickTool.execute(json!({"x":100,"y":40,"coord_space":"screenshot","window_id":id,"expect_text":"Count 2"}),&ctx).await;
        assert_eq!(out["verification"], "expected_text_found", "{out}");
        unsafe {
            SetWindowPos(
                w,
                None,
                0,
                0,
                500,
                400,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert!(control::Frame::latest("desktop", "").is_err());
        println!(
            "Verified capture through occlusion, moved frame, crop click, expected text and resize invalidation"
        );
        let _ = std::fs::remove_dir(dir.join("screenshots"));
        let _ = std::fs::remove_dir(dir);
    }
}
