//! Incremental phone jobs ride the existing approval exchange. The per-pair
//! baseline stores IDs and field fingerprints, never a second durable journal.
use super::{B64, Value, json};
use crate::state::{AppController, pm_task_header, pm_task_result_preview};
use base64::Engine as _;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

const MAX_JSON: usize = 12_000; // sealed + Base64 must fit the worker's 16,384 character limit
const PAGE: usize = 8_192;
const MAX_PAGES: usize = 64;
const PAGE_TTL: Duration = Duration::from_secs(240);
type Key = (String, String);

#[derive(Default)]
pub(super) struct JobSync {
    device: String,
    current: Option<Baseline>,
    previous: Option<Baseline>,
    pages: Option<(Instant, Vec<u8>)>,
}

struct Baseline {
    cursor: String,
    projects: BTreeSet<(String, String)>,
    tasks: BTreeMap<Key, Stamp>,
}

#[derive(PartialEq, Eq)]
struct Stamp {
    fields: u64,
    prompt: u64,
}

fn hash(input: &Value) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    input.hash(&mut h);
    h.finish()
}

impl Stamp {
    fn from(row: &Value) -> Self {
        Self {
            fields: hash(&json!([
                row["title"],
                row["status"],
                row["preset"],
                row["created_at"],
                row["updated_at"]
            ])),
            prompt: hash(&row["prompt"]),
        }
    }
}

fn cursor() -> String {
    format!("{:016x}", rand::random::<u64>())
}

fn fits(value: &Value) -> bool {
    serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= MAX_JSON)
}

fn part(data: &[u8], id: &str, n: usize) -> Value {
    let bytes = &data[n * PAGE..data.len().min((n + 1) * PAGE)];
    let kind = if n == 0 {
        "pm_snapshot_result"
    } else {
        "pm_snapshot_page_result"
    };
    json!({"type":kind, "cursor":id, "part":n, "parts":data.len().div_ceil(PAGE), "data":B64.encode(bytes)})
}

impl JobSync {
    pub(super) fn bind(&mut self, device: &str) {
        if self.device != device {
            *self = Self {
                device: device.to_owned(),
                ..Default::default()
            };
        }
        if self
            .pages
            .as_ref()
            .is_some_and(|(time, _)| time.elapsed() >= PAGE_TTL)
        {
            self.pages = None;
        }
    }

    pub(super) fn open(&mut self, mut snapshot: Value) -> Value {
        self.pages = None;
        self.previous = None;
        self.current = None;
        let mut base = Baseline {
            cursor: cursor(),
            projects: BTreeSet::new(),
            tasks: BTreeMap::new(),
        };
        let final_ids: BTreeSet<String> = snapshot["finalized"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["id"].as_str().map(str::to_owned))
            .collect();
        if let Some(projects) = snapshot["projects"].as_array_mut() {
            for project in projects {
                let id = project["id"].as_str().unwrap_or_default().to_owned();
                base.projects.insert((
                    id.clone(),
                    project["name"].as_str().unwrap_or_default().to_owned(),
                ));
                if let Some(tasks) = project["tasks"].as_array_mut() {
                    // Only jobs visible in the native Activity window belong on the phone.
                    tasks.retain(|row| {
                        let task = row["id"].as_str().unwrap_or_default();
                        if matches!(row["status"].as_str(), Some("done" | "cancelled"))
                            && !final_ids.contains(task)
                        {
                            return false;
                        }
                        base.tasks
                            .insert((id.clone(), task.to_owned()), Stamp::from(row));
                        true
                    });
                }
            }
        }
        snapshot["job_cursor"] = json!(base.cursor);
        let reply = json!({"type":"pm_snapshot_result", "payload":snapshot});
        let answer = if fits(&reply) {
            reply
        } else {
            let data = serde_json::to_vec(&reply["payload"]).unwrap_or_default();
            if data.len() > PAGE * MAX_PAGES {
                return json!({"type":"pm_snapshot_result","error":"Project list exceeds the phone transfer limit"});
            }
            let first = part(&data, &base.cursor, 0);
            self.pages = Some((Instant::now(), data));
            first
        };
        self.current = Some(base);
        answer
    }

    pub(super) fn page(&self, request: &Value) -> Value {
        if let (Some((at, bytes)), Some(base), Some(n)) =
            (&self.pages, &self.current, request["part"].as_u64())
        {
            if at.elapsed() < PAGE_TTL
                && request["cursor"] == base.cursor
                && n > 0
                && n < bytes.len().div_ceil(PAGE) as u64
            {
                return part(bytes, &base.cursor, n as usize);
            }
        }
        json!({"type":"pm_snapshot_page_result","error":"Project list changed. Refresh again."})
    }

    pub(super) fn append(&mut self, ctrl: &AppController, base: &str, reply: &mut Value) {
        if !self.known(base) {
            return reset(reply, base);
        }
        let Ok(projects) = ctrl.conversations_db.list_projects(false) else {
            return;
        };
        let mut names = BTreeSet::new();
        let mut tasks = BTreeMap::new();
        let mut finalized = Vec::new();
        for project in projects {
            let Ok(list) = ctrl.conversations_db.list_work_tasks(&project.id, None) else {
                return;
            };
            names.insert((project.id.clone(), project.name));
            for task in list {
                let key = (project.id.clone(), task.id.clone());
                use gestu_storage::models::WorkTaskStatus;
                if matches!(
                    task.status,
                    WorkTaskStatus::Done | WorkTaskStatus::Cancelled
                ) {
                    finalized.push((key, task));
                } else {
                    tasks.insert(key, task);
                }
            }
        }
        finalized.sort_by_key(|(_, task)| std::cmp::Reverse(task.updated_at));
        tasks.extend(finalized.into_iter().take(20));
        let rows = tasks
            .iter()
            .map(|(key, task)| (key.clone(), pm_task_header(task)))
            .collect();
        self.merge(base, reply, names, rows, |key| {
            pm_task_result_preview(ctrl, &tasks[key])
        });
    }

    fn known(&self, cursor: &str) -> bool {
        [&self.current, &self.previous]
            .into_iter()
            .flatten()
            .any(|b| b.cursor == cursor)
    }

    fn merge(
        &mut self,
        base: &str,
        reply: &mut Value,
        projects: BTreeSet<(String, String)>,
        rows: BTreeMap<Key, Value>,
        preview: impl Fn(&Key) -> Option<String>,
    ) {
        let Some(old) = [&self.current, &self.previous]
            .into_iter()
            .flatten()
            .find(|b| b.cursor == base)
        else {
            return reset(reply, base);
        };
        // Echoing the cursor confirms the phone reassembled every page.
        self.pages = None;
        if old.projects != projects {
            return reset(reply, base);
        }
        let mut upsert = Vec::new();
        let mut next = BTreeMap::new();
        let removed: Vec<_> = old
            .tasks
            .keys()
            .filter(|key| !rows.contains_key(*key))
            .cloned()
            .collect();
        for (key, mut row) in rows {
            let stamp = Stamp::from(&row);
            let prior = old.tasks.get(&key);
            if prior != Some(&stamp) {
                let same = prior.is_some_and(|s| s.prompt == stamp.prompt);
                if same {
                    let fields = row.as_object_mut().unwrap();
                    fields.remove("prompt");
                    fields.remove("prompt_preview");
                }
                row["result_preview"] = json!(preview(&key));
                upsert.push(json!({"project":key.0,"task":row,"keep_prompt":same}));
            }
            next.insert(key, stamp);
        }
        if upsert.is_empty() && removed.is_empty() {
            return;
        }
        let id = cursor();
        reply["jobs"] = json!({"base":base,"next":id,"put":upsert,"remove":removed});
        if !fits(reply) {
            return reset(reply, base);
        }
        // Retain the acknowledged baseline until the phone echoes the new cursor.
        // A lost reply can then be rebuilt without transferring a full snapshot.
        if self.current.as_ref().is_some_and(|v| v.cursor == base) {
            self.previous = self.current.take();
        }
        self.current = Some(Baseline {
            cursor: id,
            projects,
            tasks: next,
        });
    }
}

// Never crowd the user's pending approvals out of their existing envelope.
fn reset(reply: &mut Value, base: &str) {
    if base.len() == 16 && base.bytes().all(|v| v.is_ascii_hexdigit()) {
        reply["jobs"] = json!({"base":base,"reset":true});
        if !fits(reply) {
            reply.as_object_mut().unwrap().remove("jobs");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const NAME: &str = "Print workshop";
    const PROJECT: &str = "private-project-710204";
    const SECOND: &str = "private-project-831615";

    fn task(id: usize, status: &str) -> Value {
        json!({"id":format!("native-task-{id}"),
               "title":match id {0=>"Prepare colour samples".to_string(),1=>"Choose a cover".to_string(),_=>format!("Material sample {id}")},
               "created_at":1740000000123u64+id as u64, "updated_at":1740000000123u64+id as u64,
               "status":status,"prompt_preview":"private-preview","prompt":"private-prompt".repeat(35),
               "preset":"standard","result_preview":"private-result"})
    }

    fn small() -> Value {
        json!({"projects":[{"id":PROJECT,"name":NAME,"tasks":[task(0,"running")]}],"finalized":[]})
    }
    fn approval() -> Value {
        json!({"type":"needs_you_result","payload":{"approvals":1,"awaiting_review":0,"pending":[{"gate":"plan","id":9,"summary":"private-plan"}]}})
    }

    fn rows(data: &Value) -> BTreeMap<Key, Value> {
        let mut rows = BTreeMap::new();
        for p in data["projects"].as_array().unwrap() {
            for row in p["tasks"].as_array().unwrap() {
                rows.insert(
                    (
                        p["id"].as_str().unwrap().to_string(),
                        row["id"].as_str().unwrap().to_string(),
                    ),
                    row.clone(),
                );
            }
        }
        rows
    }
    fn names(data: &Value) -> BTreeSet<(String, String)> {
        data["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    p["id"].as_str().unwrap().to_owned(),
                    p["name"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }
    #[test]
    fn delta_survives_loss_then_handles_remove_and_recreate() {
        let mut sync = JobSync::default();
        let mut data = small();
        let initial = sync.open(data.clone());
        let base = initial["payload"]["job_cursor"].as_str().unwrap();
        let mut reply = approval();
        sync.merge(base, &mut reply, names(&data), rows(&data), |_| {
            panic!("idle read loaded a chat")
        });
        assert_eq!(reply, approval());
        data["projects"][0]["tasks"][0]["status"] = json!("done");
        for _ in 0..2 {
            reply = approval();
            sync.merge(base, &mut reply, names(&data), rows(&data), |_| {
                Some("final output".into())
            });
            assert_eq!(reply["jobs"]["put"][0]["task"]["status"], "done");
            assert_eq!(
                reply["jobs"]["put"][0]["task"]["result_preview"],
                "final output"
            );
            assert_eq!(reply["jobs"]["put"][0]["keep_prompt"], true);
            assert!(!reply.to_string().contains("private-prompt"));
        }
        let mut removal = approval();
        sync.merge(
            reply["jobs"]["next"].as_str().unwrap(),
            &mut removal,
            names(&data),
            BTreeMap::new(),
            |_| unreachable!(),
        );
        assert_eq!(
            removal["jobs"]["remove"],
            json!([[PROJECT, "native-task-0"]])
        );
        let mut created = approval();
        sync.merge(
            removal["jobs"]["next"].as_str().unwrap(),
            &mut created,
            names(&data),
            rows(&data),
            |_| None,
        );
        assert_eq!(created["jobs"]["put"][0]["keep_prompt"], false);
        assert!(created.to_string().contains("private-prompt"));
        let mut stale = approval();
        sync.merge(base, &mut stale, names(&data), rows(&data), |_| panic!());
        assert_eq!(stale["jobs"]["reset"], true);
    }

    #[test]
    fn duplicate_page_is_stable_but_never_sent_after_repair_or_restart() {
        let mut sync = JobSync::default();
        sync.bind("phone A");
        let mut data = small();
        data["projects"][0]["tasks"][0]["prompt"] = json!("x".repeat(MAX_JSON));
        let first = sync.open(data);
        let req = json!({"cursor": first["cursor"], "part": 1});
        let page = sync.page(&req);
        assert!(page.get("data").is_some());
        assert_eq!(sync.page(&req), page);
        sync.bind("phone B");
        assert!(sync.page(&req).get("data").is_none());
        sync.bind("phone A");
        assert!(sync.page(&req).get("data").is_none());
        let mut reopened = JobSync::default();
        reopened.bind("phone A");
        assert!(reopened.page(&req).get("data").is_none());
    }

    #[test]
    fn approval_priority_and_rebinding() {
        let mut sync = JobSync::default();
        sync.bind("first");
        let mut data = small();
        let initial = sync.open(data.clone());
        let base = initial["payload"]["job_cursor"].as_str().unwrap();
        let mut reply = approval();
        data["projects"][0]["name"] = json!("Renamed");
        sync.merge(base, &mut reply, names(&data), rows(&data), |_| None);
        assert_eq!(reply["jobs"]["reset"], true);
        data["projects"][0]["name"] = json!(NAME);
        data["projects"][0]["tasks"][0]["prompt"] = json!("x".repeat(MAX_JSON));
        sync.merge(base, &mut reply, names(&data), rows(&data), |_| None);
        assert_eq!(reply["jobs"]["reset"], true);
        assert!(fits(&reply));
        assert_eq!(reply["payload"], approval()["payload"]);
        reply["payload"]["padding"] = json!("x".repeat(MAX_JSON - 190));
        sync.merge(base, &mut reply, names(&data), rows(&data), |_| None);
        assert!(reply.get("jobs").is_none() && fits(&reply));
        let page = sync.open(data);
        assert_eq!(page["parts"], 2);
        let req = json!({"cursor":page["cursor"],"part":1});
        assert!(sync.page(&req).get("data").is_some());
        sync.pages.as_mut().unwrap().0 = Instant::now() - PAGE_TTL;
        assert!(sync.page(&req).get("data").is_none());
        sync.bind("second");
        assert!(sync.page(&req).get("data").is_none() && !sync.known(base));
    }

    // The Android instrumentation consumes the exact desktop wire replies printed here.
    // No app state, network, live device or user profile is consulted.
    #[test]
    fn phone_interop() {
        let mut sync = JobSync::default();
        let tasks: Vec<_> = (0..29)
            .map(|i| task(i, if i == 0 { "running" } else { "queued" }))
            .collect();
        let mut data = json!({"projects":[{"id":PROJECT,"name":NAME,"root_path":"private-folder","tasks":tasks},
            {"id":SECOND,"name":NAME,"tasks":[{"id":"hidden","title":"Other project","status":"queued"}]}],
            "finalized":[],"conversations":[{"id":"hidden","title":"Unrelated chat"}]});
        let first = sync.open(data.clone());
        let id = first["cursor"].as_str().unwrap().to_owned();
        let count = first["parts"].as_u64().unwrap();
        assert!((2..=5).contains(&count));
        let mut pages = vec![first];
        for i in 1..count {
            pages.push(sync.page(&json!({"cursor":id,"part":i})));
        }
        for page in &pages {
            assert!(fits(page));
        }
        assert!(
            sync.page(&json!({"cursor":id,"part":count}))
                .get("error")
                .is_some()
        );
        let mut idle = approval();
        sync.merge(&id, &mut idle, names(&data), rows(&data), |_| panic!());
        assert_eq!(idle, approval());
        assert!(sync.pages.is_none());
        data["projects"][0]["tasks"][0]["status"] = json!("awaiting_review");
        data["projects"][0]["tasks"][0]["updated_at"] = json!(1740000002123u64);
        let mut change = approval();
        sync.merge(&id, &mut change, names(&data), rows(&data), |k| {
            assert_eq!(k.1, "native-task-0");
            Some("private-result".into())
        });
        assert_eq!(change["jobs"]["put"].as_array().unwrap().len(), 1);
        assert!(change.to_string().len() - idle.to_string().len() < 400);
        assert!(!change.to_string().contains("private-prompt"));
        println!(
            "PM_JOB_SAMPLE {}",
            json!({"pages":pages,"idle":idle,"change":change})
        );
    }
}
