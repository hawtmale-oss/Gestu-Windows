//! Control sessions live for one agent turn. Frames never enter persistent chat history.
use crate::engine::SteeringQueue;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::watch;

static GENERATION: AtomicU64 = AtomicU64::new(1);
pub static CONTROL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub fn interrupt() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
}
pub fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

#[derive(Clone)]
pub struct Session {
    once: Option<Arc<std::sync::atomic::AtomicBool>>,
    pub id: String,
    pub generation: u64,
    pub lifetime: Arc<()>,
    pub cancel: Option<watch::Receiver<bool>>,
    pub steering: Option<SteeringQueue>,
    // Pixel buffers belong to the turn and never enter chat or the global frame ledger.
    pixels: Arc<Mutex<std::collections::VecDeque<(String, Arc<image::RgbImage>)>>>,
    consumed: Arc<Mutex<std::collections::VecDeque<(String, Vec<u8>)>>>,
    frames: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}
#[derive(Clone)]
pub struct Lease {
    life: Weak<()>,
    generation: u64,
    cancel: Option<watch::Receiver<bool>>,
    steering: Option<SteeringQueue>,
}
impl Lease {
    pub fn valid(&self) -> bool {
        self.life.strong_count() > 0
            && self.generation == generation()
            && !self.cancel.as_ref().is_some_and(|r| *r.borrow())
            && !self.steering.as_ref().is_some_and(|q| q.has_pending())
    }
}
tokio::task_local! {pub static TURN:Session;}
impl Session {
    pub fn new(cancel: Option<watch::Receiver<bool>>, steering: Option<SteeringQueue>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            generation: generation(),
            lifetime: Arc::new(()),
            cancel,
            steering,
            once: None,
            pixels: Default::default(),
            consumed: Default::default(),
            frames: Default::default(),
        }
    }
    pub fn lease(&self) -> Lease {
        Lease {
            life: Arc::downgrade(&self.lifetime),
            generation: self.generation,
            cancel: self.cancel.clone(),
            steering: self.steering.clone(),
        }
    }
    /// Refresh the control session lease after the user sends a new steering
    /// instruction or follow-up command so observation and control tools can
    /// resume cleanly after an earlier interruption.
    pub fn renew(&mut self) {
        self.lifetime = Arc::new(());
        self.id = uuid::Uuid::new_v4().to_string();
        self.generation = generation();
    }
    pub fn keep_pixels(&self, key: &str, rgb: image::RgbImage) {
        const MAX: usize = 48 * 1024 * 1024;
        if rgb.len() > MAX {
            return;
        }
        let mut entries = self.pixels.lock().unwrap_or_else(|e| e.into_inner());
        while entries.len() >= 8
            || entries.iter().map(|(_, img)| img.len()).sum::<usize>() + rgb.len() > MAX
        {
            entries.pop_front();
        }
        entries.push_back((key.to_owned(), Arc::new(rgb)));
    }
    pub fn pixels(&self, key: &str) -> Option<Arc<image::RgbImage>> {
        self.pixels
            .lock()
            .ok()?
            .iter()
            .rev()
            .find(|(id, _)| id == key)
            .map(|(_, v)| v.clone())
    }
    pub fn clear_pixels(&self) {
        self.pixels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
    pub fn image(&self, bytes: Vec<u8>) -> String {
        let key = format!("gestu-frame:{}.jpg", uuid::Uuid::new_v4());
        let mut store = self.frames.lock().unwrap_or_else(|e| e.into_inner());
        if store.len() >= 16 {
            store.clear();
        }
        store.insert(key.clone(), bytes);
        key
    }
    /// Previously attached frames may be inspected during the same turn only.
    pub fn saved_image(&self, key: &str) -> Option<Vec<u8>> {
        self.consumed
            .lock()
            .ok()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }
    pub fn read(&self, key: &str) -> std::io::Result<Vec<u8>> {
        if key.starts_with("gestu-frame:") {
            let bytes = self
                .frames
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(key)
                .ok_or(std::io::ErrorKind::NotFound)?;
            if bytes.len() <= 4 * 1024 * 1024 {
                let mut cache = self.consumed.lock().unwrap_or_else(|e| e.into_inner());
                if cache.len() >= 6 {
                    cache.pop_front();
                }
                cache.push_back((key.into(), bytes.clone()));
            }
            Ok(bytes)
        } else {
            std::fs::read(key)
        }
    }
}
pub fn active() -> bool {
    TURN.try_with(|s| s.lease().valid()).unwrap_or(true)
}
pub fn is_control(name: &str) -> bool {
    name.starts_with("desktop_") || name.starts_with("browser_")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn images_are_consumed_once_and_watches_expire() {
        let (stop, rx) = watch::channel(false);
        let s = Session::new(Some(rx), None);
        let lease = s.lease();
        let key = s.image(vec![1, 2, 3]);
        assert_eq!(s.read(&key).unwrap(), vec![1, 2, 3]);
        assert!(s.read(&key).is_err());
        assert_eq!(s.saved_image(&key), Some(vec![1, 2, 3]));
        assert!(Session::new(None, None).saved_image(&key).is_none());
        assert!(lease.valid());
        stop.send(true).unwrap();
        assert!(!lease.valid());
        let owner = Session::new(None, None);
        let lease = owner.lease();
        drop(owner);
        assert!(!lease.valid());
        let mut s2 = Session::new(None, None);
        assert!(s2.lease().valid());
        interrupt();
        assert!(!s2.lease().valid());
        s2.renew();
        assert!(s2.lease().valid());
    }
}

use crate::engine::{ToolExecutionOutput, ToolExecutor};
use gestu_storage::models::ToolCallRecord;
use serde_json::json;

/// The model may opt into a short local receipt for the last, single
/// click. A delivery receipt does not verify an application-level outcome.
pub(crate) fn click_receipt(name: &str, args: &str, output: &ToolExecutionOutput) -> bool {
    if !output.succeeded || output.tool_name != name {
        return false;
    }
    let expected = match name {
        "desktop_click" => "inserted",
        "browser_click" => "dispatched",
        _ => return false,
    };
    let (Ok(a), Ok(v)) = (
        serde_json::from_str::<serde_json::Value>(args),
        serde_json::from_str::<serde_json::Value>(&output.content),
    ) else {
        return false;
    };
    a["finish"] == true
        && a["observe"] != true
        && a["hover_only"] != true
        && a["end_x"].is_null()
        && a["end_y"].is_null()
        && v["success"] == true
        && v["delivery"] == expected
        && v["error"].is_null()
        && v["observation_error"].is_null()
        && v["hovered"] != true
        && v["verification"] != "condition_unconfirmed"
        && (a["expect_text"].is_null() || v["verification"] == "expected_text_found")
        && (a["expect_title"].is_null() || v["verification"] == "expected_title_found")
}

/// Final replies can quote only the exact condition the tool verified, never
/// arbitrary page text or an unverified model assertion.
pub(crate) fn receipt_text(name: &str, args: &str, out: &ToolExecutionOutput) -> Option<String> {
    if !click_receipt(name, args, out) {
        return None;
    }
    let a: serde_json::Value = serde_json::from_str(args).ok()?;
    if a["report_expected"] != true {
        return Some("Done.".into());
    }
    let text = a["expect_text"]
        .as_str()
        .or_else(|| a["expect_title"].as_str())?;
    if text.trim().is_empty() || text.len() > 256 || text.chars().any(char::is_control) {
        return None;
    }
    Some(text.to_owned())
}

#[cfg(test)]
#[test]
fn only_returns_a_verified_final_value() {
    let mut out = ToolExecutionOutput {
        tool_call_id: "x".into(),
        tool_name: "desktop_click".into(),
        succeeded: true,
        duration_ms: 1,
        content: json!({"success":true,"delivery":"inserted","verification":"unknown"}).to_string(),
    };
    let args = r#"{"finish":true,"report_expected":true,"expect_text":"Saved"}"#;
    assert_eq!(receipt_text("desktop_click", args, &out), None);
    out.content =
        json!({"success":true,"delivery":"inserted","verification":"expected_text_found"})
            .to_string();
    assert_eq!(
        receipt_text("desktop_click", args, &out).as_deref(),
        Some("Saved")
    );
    assert_eq!(
        receipt_text(
            "desktop_click",
            r#"{"report_expected":true,"finish":true}"#,
            &out
        ),
        None
    );
    out.succeeded = false;
    assert_eq!(receipt_text("desktop_click", args, &out), None);
}

#[cfg(test)]
#[test]
fn receipt_requires_explicit_final_click_and_known_delivery() {
    let mut out = ToolExecutionOutput {
        tool_call_id: "a".into(),
        tool_name: "browser_click".into(),
        content: json!({"success":true,"delivery":"dispatched"}).to_string(),
        duration_ms: 1,
        succeeded: true,
    };
    let done = r#"{"index":1,"finish":true}"#;
    assert!(click_receipt("browser_click", done, &out));
    for args in [
        "{}",
        r#"{"finish":true,"hover_only":true}"#,
        r#"{"finish":true,"expect_text":"sent"}"#,
        r#"{"finish":true,"observe":true}"#,
    ] {
        assert!(!click_receipt("browser_click", args, &out));
    }
    out.succeeded = false;
    assert!(!click_receipt("browser_click", done, &out));
    out.succeeded = true;
    out.tool_name = "desktop_click".into();
    assert!(!click_receipt("desktop_click", done, &out));
    out.content = json!({"success":true,"delivery":"inserted"}).to_string();
    assert!(click_receipt("desktop_click", done, &out));
}

/// A user-specified one-click budget outlives individual frame and intent IDs.
/// Applied only to explicit single-click instructions. Other tasks (e.g.
/// entering a number on a keypad) may legitimately repeat a control.
fn one_click_request(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let words: Vec<_> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    let mut clicks = words
        .iter()
        .enumerate()
        .filter(|(_, w)| matches!(**w, "click" | "tap" | "press"));
    let Some((at, _)) = clicks.next() else {
        return false;
    };
    if clicks.next().is_some()
        || words.iter().any(|w| {
            matches!(
                *w,
                "each" | "twice" | "repeat" | "double" | "multiple" | "until" | "every"
            )
        })
    {
        return false;
    }
    let after = &words[at + 1..];
    let single = at > 0 && matches!(words[at - 1], "single" | "one");
    single
        || after.windows(2).any(|p| p == ["one", "time"])
        || after.iter().enumerate().any(|(i, w)| {
            *w == "once"
                && after.get(i + 1).is_none_or(|v| {
                    !matches!(
                        *v,
                        "it" | "the"
                            | "you"
                            | "there"
                            | "this"
                            | "that"
                            | "ready"
                            | "visible"
                            | "loaded"
                    )
                })
        })
}
impl Session {
    pub(crate) fn user_instruction(&mut self, text: &str) {
        self.once = one_click_request(text).then(Default::default);
    }
    fn block_click(&self, call: &ToolCallRecord) -> bool {
        let Some(sent) = &self.once else { return false };
        if !matches!(call.name.as_str(), "browser_click" | "desktop_click") {
            return false;
        }
        let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments) else {
            return false;
        };
        args["hover_only"] != true
            && args["end_x"].is_null()
            && (args["double"] == true || sent.load(Ordering::Acquire))
    }
    fn record_click(&self, call: &ToolCallRecord, out: &ToolExecutionOutput) {
        let Some(sent) = &self.once else { return };
        if !matches!(call.name.as_str(), "browser_click" | "desktop_click")
            || call.name != out.tool_name
        {
            return;
        }
        let Ok(a) = serde_json::from_str::<serde_json::Value>(&call.arguments) else {
            return;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&out.content) else {
            return;
        };
        if a["hover_only"] != true
            && a["end_x"].is_null()
            && v["hovered"] != true
            && matches!(v["delivery"].as_str(), Some("inserted" | "dispatched"))
        {
            sent.store(true, Ordering::Release);
        }
    }
}
#[cfg(test)]
#[test]
fn explicit_click_budget_survives_fresh_frames_and_observations() {
    for text in [
        "Click the moving icon once.",
        "Please tap once",
        "Give it a single click.",
    ] {
        assert!(one_click_request(text));
    }
    for text in [
        "Click A then click B",
        "Click each once",
        "Click once the app is ready",
        "Enter 100",
        "Click 0 twice",
        "Once loaded, click here",
    ] {
        assert!(!one_click_request(text));
    }
    let mut s = Session::new(None, None);
    s.user_instruction("Click the circle once and describe the change.");
    let mut call = ToolCallRecord {
        id: "1".into(),
        name: "desktop_click".into(),
        arguments: r#"{"observe":true}"#.into(),
        thought_signature: None,
        responses_reasoning_items: None,
    };
    let mut out = ToolExecutionOutput {
        tool_call_id: "1".into(),
        tool_name: call.name.clone(),
        duration_ms: 0,
        succeeded: false,
        content: r#"{"error":"Target no longer visible"}"#.into(),
    };
    s.record_click(&call, &out);
    assert!(!s.block_click(&call));
    out.content = r#"{"delivery":"inserted","verification":"condition_unconfirmed"}"#.into();
    s.record_click(&call, &out);
    call.arguments = r#"{"frame_id":"later","intent_id":"again"}"#.into();
    assert!(s.block_click(&call));
    call.name = "desktop_screenshot".into();
    assert!(!s.block_click(&call));
    s.user_instruction("Click again");
    call.name = "desktop_click".into();
    assert!(!s.block_click(&call));
}

pub(crate) async fn execute_ordered(
    control_session: &Session,
    exec: &dyn ToolExecutor,
    calls: &[ToolCallRecord],
    exec_indices: &[usize],
) -> Vec<ToolExecutionOutput> {
    // Drop the input lock around non-control tools. They can themselves run agents.
    let mut owner = None;
    let mut results = Vec::with_capacity(exec_indices.len());
    let mut blocked = false;
    for &idx in exec_indices {
        let call = &calls[idx];
        let lease_valid = control_session.lease().valid();
        if blocked || !lease_valid {
            let interrupted_by_user =
                !lease_valid && control_session.generation != generation();
            let err = if interrupted_by_user {
                "Control was interrupted by the user. Pause and wait for the user's next instruction before controlling the browser or desktop again."
            } else {
                "Sequence stopped. Reobserve before continuing."
            };
            results.push(ToolExecutionOutput {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                succeeded: false,
                duration_ms: 0,
                content: json!({"success": false, "error": err}).to_string(),
            });
            continue;
        }
        if control_session.block_click(call) {
            results.push(ToolExecutionOutput{
                tool_call_id:call.id.clone(),tool_name:call.name.clone(),duration_ms:0,succeeded:false,
                content:json!({"success":false,"error":"Only one click was requested. Do not repeat input. Report the observed result or uncertainty."}).to_string(),
            });
            blocked = true;
            continue;
        }
        let out = if crate::control::is_control(&call.name) {
            if owner.is_none() {
                owner = Some(crate::control::CONTROL_LOCK.lock().await);
            }
            crate::control::TURN
                .scope(control_session.clone(), exec.execute_tool(call))
                .await
        } else {
            drop(owner.take());
            exec.execute_tool(call).await
        };
        control_session.record_click(call, &out);
        blocked = !out.succeeded || receipt_text(&call.name, &call.arguments, &out).is_some();
        results.push(out);
    }
    results
}

#[cfg(test)]
mod ordering {
    use super::*;
    struct Recorder(Mutex<Vec<String>>);
    impl ToolExecutor for Recorder {
        fn tool_schemas(&self) -> Vec<crate::stream::ToolSchema> {
            Vec::new()
        }
        fn is_write_tool(&self, _: &str) -> bool {
            true
        }
        fn execute_tool<'a>(
            &'a self,
            c: &'a ToolCallRecord,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolExecutionOutput> + Send + 'a>>
        {
            Box::pin(async move {
                assert!(TURN.try_with(|_| ()).is_ok());
                self.0.lock().unwrap().push(c.id.clone());
                tokio::task::yield_now().await;
                ToolExecutionOutput {
                    tool_call_id: c.id.clone(),
                    tool_name: c.name.clone(),
                    succeeded: !c.id.ends_with('2'),
                    duration_ms: 0,
                    content: "{}".into(),
                }
            })
        }
    }
    #[tokio::test]
    async fn orders_input_through_observation_and_blocks_after_failure() {
        let recorder = Recorder(Mutex::new(Vec::new()));
        let calls = |prefix: &str| {
            [
                "desktop_click",
                "desktop_screenshot",
                "browser_click",
                "browser_type",
            ]
            .iter()
            .enumerate()
            .map(|(i, name)| ToolCallRecord {
                id: format!("{prefix}{i}"),
                name: name.to_string(),
                arguments: "{}".into(),
                thought_signature: None,
                responses_reasoning_items: None,
            })
            .collect::<Vec<_>>()
        };
        let (a, b) = (calls("a"), calls("b"));
        let (s, t) = (Session::new(None, None), Session::new(None, None));
        let (one, two) = tokio::join!(
            execute_ordered(&s, &recorder, &a, &[0, 1, 2, 3]),
            execute_ordered(&t, &recorder, &b, &[0, 1, 2, 3])
        );
        for results in [one, two] {
            assert_eq!(
                results.iter().map(|r| r.succeeded).collect::<Vec<_>>(),
                [true, true, false, false]
            );
        }
        let log = recorder.0.into_inner().unwrap();
        assert!(
            log == ["a0", "a1", "a2", "b0", "b1", "b2"]
                || log == ["b0", "b1", "b2", "a0", "a1", "a2"]
        );
    }
}
