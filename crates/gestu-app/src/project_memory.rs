//! One opt-in connection to the local C++ Project Manager. The project cache
//! is distinct from native core memory. Only a reviewed choice crosses over.
#[cfg(test)]
mod tests;

use gestu_storage::{
    memory::MemoryStore,
    models::{MemoryCategory, MemoryEntry},
    settings::AppSettings,
};
use reqwest::{Client, header::HeaderValue};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, time::Duration};
use tokio::sync::mpsc;
use uuid::Uuid;

use gestu_storage::settings::KEY_LEGACY_PROJECT_CACHE as CACHE;
const INVALID: &str = "Could not verify the project. Reconnect with a Windows code.";
const OFFLINE: &str = "Connection lost. Check the local Project Manager and your Windows code.";
const CHANGED: &str = "Memory changed during review. Compare the latest versions.";
pub const DISABLED: &str = "Project memory requires memory enabled and Total Privacy Mode off.";
type Result<T> = std::result::Result<T, &'static str>;

pub fn allowed(settings: &AppSettings) -> bool {
    settings.is_memory_enabled() && !settings.total_privacy_mode()
}
fn check(settings: &AppSettings) -> Result<()> {
    allowed(settings).then_some(()).ok_or(DISABLED)
}
fn line(value: &str, max: usize) -> bool {
    !value.trim().is_empty()
        && value.encode_utf16().count() <= max
        && !value.chars().any(char::is_control)
}
fn id_ok(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|v| v.to_string() == id)
}
fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}
fn membership(project: &str, facts: &[Fact]) -> String {
    let mut ids = facts.iter().map(|f| f.id.as_str()).collect::<Vec<_>>();
    ids.sort_unstable();
    let mut frame = format!("{project}\n");
    for id in ids {
        frame.push_str(id);
        frame.push('\n');
    }
    hash(&frame)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fact {
    id: String,
    pub device: String,
    pub key: String,
    pub text: String,
    pub category: MemoryCategory,
}
impl Fact {
    fn valid(&self) -> bool {
        id_ok(&self.id)
            && matches!(self.device.as_str(), "Browser" | "Android" | "Windows")
            && line(&self.key, 80)
            && self.key.trim() == self.key
            && line(&self.text, 200)
    }
    pub fn matches(&self, entry: &MemoryEntry) -> bool {
        self.key == entry.key && self.text == entry.content && self.category == entry.category
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Snapshot {
    pub project_id: String,
    pub name: String,
    pub cursor: u64,
    state: String,
    membership: String,
    pub facts: Vec<Fact>,
}
impl Snapshot {
    fn valid(&self, project: &str) -> bool {
        self.project_id == project
            && id_ok(project)
            && line(&self.name, 80)
            && self.state.len() == 64
            && self.state.bytes().all(|b| b.is_ascii_hexdigit())
            && self.facts.len() <= 50
            && self.facts.len() as u64 <= self.cursor
            && self.facts.iter().all(Fact::valid)
            && self
                .facts
                .iter()
                .map(|f| &f.key)
                .collect::<BTreeSet<_>>()
                .len()
                == self.facts.len()
            && self
                .facts
                .iter()
                .map(|f| &f.id)
                .collect::<BTreeSet<_>>()
                .len()
                == self.facts.len()
            && self.membership == membership(project, &self.facts)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Delta {
    project_id: String,
    name: String,
    cursor: u64,
    state: String,
    membership: String,
    changes: Vec<Fact>,
    published: Option<Vec<String>>,
}
impl Delta {
    fn merge(self, project: &str, base: Option<&Snapshot>) -> Result<Snapshot> {
        if self.project_id != project
            || self.changes.len() > 50
            || base.is_some_and(|old| old.project_id != project || old.cursor > self.cursor)
        {
            return Err(INVALID);
        }
        let mut facts = base.map_or_else(Vec::new, |old| old.facts.clone());
        let count = self.changes.len() as u64;
        if count > self.cursor - base.map_or(0, |s| s.cursor) {
            return Err(INVALID);
        }
        facts.extend(self.changes);
        if let Some(live) = self.published {
            if live.len() > 50 || live.iter().collect::<BTreeSet<_>>().len() != live.len() {
                return Err(INVALID);
            }
            facts.retain(|f| live.contains(&f.id));
            if facts.len() != live.len() {
                return Err(INVALID);
            }
        }
        facts.sort_by(|a, b| a.key.cmp(&b.key));
        let next = Snapshot {
            project_id: self.project_id,
            name: self.name,
            cursor: self.cursor,
            state: self.state,
            membership: self.membership,
            facts,
        };
        next.valid(project).then_some(next).ok_or(INVALID)
    }
}

pub fn eligible(entry: &MemoryEntry) -> bool {
    entry.key.trim() == entry.key && line(&entry.key, 80) && line(&entry.content, 200)
}

#[derive(Clone)]
pub enum Choice {
    Keep(Fact, Option<MemoryEntry>),
    Offer(MemoryEntry),
}

pub struct Peer {
    client: Client,
    code: HeaderValue,
    settings: AppSettings,
    pub current: Snapshot,
    pub events: mpsc::Receiver<()>,
}

async fn call<T: DeserializeOwned>(
    client: &Client,
    code: &HeaderValue,
    settings: &AppSettings,
    name: &str,
    args: Value,
) -> Result<(T, Option<u64>)> {
    check(settings)?;
    let mut response = client
        .post("http://127.0.0.1:3784/mcp")
        .header("X-Gestu-Project", code.clone())
        .json(&json!({"jsonrpc":"2.0","method":"tools/call","id":1,
            "params":{"name":name,"arguments":args}}))
        .send()
        .await
        .map_err(|_| OFFLINE)?
        .error_for_status()
        .map_err(|_| OFFLINE)?;
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| OFFLINE)? {
        if data.len() + chunk.len() > 192 * 1024 {
            return Err(INVALID);
        }
        data.extend_from_slice(&chunk);
    }
    check(settings)?;
    let reply: Value = serde_json::from_slice(&data).map_err(|_| INVALID)?;
    if reply["jsonrpc"] != "2.0" || reply["id"] != 1 || reply["result"]["isError"] != false {
        return Err(INVALID);
    }
    let payload = serde_json::from_str(
        reply["result"]["content"][0]["text"]
            .as_str()
            .ok_or(INVALID)?,
    )
    .map_err(|_| INVALID)?;
    Ok((payload, reply["result"]["_meta"]["memoryWait"].as_u64()))
}

impl Peer {
    pub async fn connect(code: &str, settings: AppSettings) -> Result<Self> {
        check(&settings)?;
        let code = code.trim();
        if code.len() != 32
            || !code
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err("Paste the 32-character Windows project code.");
        }
        let mut code = HeaderValue::from_str(code).map_err(|_| INVALID)?;
        code.set_sensitive(true);
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| OFFLINE)?;
        let (status, _): (Value, _) = call(
            &client,
            &code,
            &settings,
            "project_updates",
            json!({"mode":"status"}),
        )
        .await?;
        let project = status["projectId"]
            .as_str()
            .filter(|id| id_ok(id))
            .ok_or(INVALID)?;
        let version = status["version"].as_u64().ok_or(INVALID)?;
        // Register before the first read so a simultaneous publication cannot be missed.
        let events = listen(project).await;
        let raw = settings.get_string(CACHE);
        let saved = raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Snapshot>(s).ok())
            .filter(|s| {
                s.valid(project)
                    && (s.cursor < version || (s.cursor == version && status["state"] == s.state))
            });
        // Always use the Windows-only route, even for an unchanged cached project.
        let (current, watch) = Self::fetch(
            &client,
            &code,
            &settings,
            project,
            saved.as_ref(),
            raw.as_deref(),
        )
        .await?;
        let events = match watch {
            Some(since) => {
                local_notifications(client.clone(), code.clone(), settings.clone(), since)
            }
            None => events?,
        };
        Ok(Self {
            client,
            code,
            settings,
            current,
            events,
        })
    }

    async fn fetch(
        client: &Client,
        code: &HeaderValue,
        settings: &AppSettings,
        project: &str,
        mut base: Option<&Snapshot>,
        expected: Option<&str>,
    ) -> Result<(Snapshot, Option<u64>)> {
        let (next, watch) = loop {
            let (since, known) = base.map_or_else(
                || (0, membership(project, &[])),
                |s| (s.cursor, s.membership.clone()),
            );
            let (data, watch): (Delta, _) = call(
                client,
                code,
                settings,
                "project_updates",
                json!({"mode":"memory","projectId":project,"since":since,"known":known}),
            )
            .await?;
            match data.merge(project, base) {
                Ok(next) => break (next, watch),
                Err(_) if base.is_some() => base = None,
                Err(err) => return Err(err),
            }
        };
        check(settings)?;
        let encoded = serde_json::to_string(&next).map_err(|_| INVALID)?;
        if expected != Some(&encoded)
            && !settings
                .raw()
                .compare_and_set_string(CACHE, expected, &encoded)
        {
            return Err("Cannot save the project view. Check desktop storage and reconnect.");
        }
        Ok((next, watch))
    }

    pub async fn refresh(&mut self) -> Result<()> {
        let expected = serde_json::to_string(&self.current).map_err(|_| INVALID)?;
        self.current = Self::fetch(
            &self.client,
            &self.code,
            &self.settings,
            &self.current.project_id,
            Some(&self.current),
            Some(&expected),
        )
        .await?
        .0;
        Ok(())
    }

    /// Revalidate both ends at confirmation. A publication never writes native memory.
    pub async fn apply(&self, store: &MemoryStore, choice: &Choice) -> Result<&'static str> {
        check(&self.settings)?;
        let project = &self.current.project_id;
        match choice {
            Choice::Keep(fact, old) => {
                if !self.current.facts.contains(fact) {
                    return Err(CHANGED);
                }
                store.keep_project_fact(
                    old.as_ref(),
                    &fact.key,
                    &fact.text,
                    fact.category,
                    &format!("Project {project}/{}", fact.id),
                )?;
                Ok("Saved one fact to Windows memory.")
            }
            Choice::Offer(entry) => {
                if !eligible(entry) || !store.get_all_memories().contains(entry) {
                    return Err(CHANGED);
                }
                let (reply, _): (Value, _) = call(
                    &self.client,
                    &self.code,
                    &self.settings,
                    "project_propose_many",
                    json!({"projectId":project,"findings":[{"thread":"Core memory",
                        "ref":format!("core/{}",&hash(&entry.key)[..32]),"kind":"memory",
                        "key":entry.key,"text":entry.content,"category":entry.category}]}),
                )
                .await?;
                match reply["accepted"][0]["status"].as_str() {
                    Some("pending") => Ok("Sent one fact for project review."),
                    Some("shared") => Ok("This fact is already published."),
                    _ => Err(INVALID),
                }
            }
        }
    }
}

// Some installations cannot share a Windows event across the two processes.
// A local wait is versioned so a change between fetch and registration is not lost.
// No facts, messages or grants are carried in the notification body.
fn local_notifications(
    client: Client,
    code: HeaderValue,
    settings: AppSettings,
    mut since: u64,
) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(async move {
        while allowed(&settings) {
            let request = async {
                let mut reply = client
                    .post("http://127.0.0.1:3784/memory-watch")
                    .header("X-Gestu-Project", code.clone())
                    .timeout(Duration::from_secs(55))
                    .json(&json!({"since":since}))
                    .send()
                    .await
                    .ok()?
                    .error_for_status()
                    .ok()?;
                let mut body = Vec::new();
                while let Some(chunk) = reply.chunk().await.ok()? {
                    if body.len() + chunk.len() > 64 {
                        return None;
                    }
                    body.extend_from_slice(&chunk);
                }
                let value: Value = serde_json::from_slice(&body).ok()?;
                value["revision"].as_u64()
            };
            let started = std::time::Instant::now();
            let result = tokio::select! {
                _=tx.closed()=>return,
                result=request=>result,
            };
            // A closed grant or host also wakes the UI for one final revalidation.
            let Some(next) = result else {
                let _ = tx.try_send(());
                return;
            };
            if next < since || (next == since && started.elapsed() < Duration::from_secs(1)) {
                return;
            }
            if next != since {
                since = next;
                let _ = tx.try_send(());
            }
        }
    });
    rx
}

// Coalesce bursts and let one
// incremental fetch cover them all. The timeout checks cancellation, never HTTP.
async fn listen(project: &str) -> Result<mpsc::Receiver<()>> {
    use windows::{
        Win32::{
            Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::{CreateEventW, WaitForSingleObject},
        },
        core::HSTRING,
    };
    let name = format!("Local\\Gestu.ProjectMemory.{project}");
    let (tx, rx) = mpsc::channel(1);
    let (ready, started) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("project-memory".into())
        .spawn(move || {
            // SAFETY: The worker owns this handle, waits synchronously and closes it once.
            unsafe {
                let Ok(handle) = CreateEventW(None, false, false, &HSTRING::from(name)) else {
                    return;
                };
                let _ = ready.send(());
                while !tx.is_closed() {
                    match WaitForSingleObject(handle, 1000) {
                        WAIT_OBJECT_0 => {
                            let _ = tx.try_send(());
                        }
                        WAIT_TIMEOUT => {}
                        _ => break,
                    }
                }
                let _ = CloseHandle(handle);
            }
        })
        .map_err(|_| OFFLINE)?;
    started.await.map_err(|_| OFFLINE)?;
    Ok(rx)
}
