//! Opt-in, device-local collections. Never reads Outlook, Windows People or a network account.
use crate::{
    gates::DestructiveActionType,
    registry::{Tool, ToolContext, ToolEffect, ToolPolicy},
};
use chrono::{DateTime, NaiveDate, Utc};
use gestu_llm::stream::ToolSchema;
use gestu_storage::settings::KEY_TOOL_PREFIX;
use serde_json::{Value, json};
use std::{future::Future, pin::Pin, sync::Arc};

pub(crate) const CONTACTS: &str = "gestu_local_contacts_v1";
const EVENTS: &str = "gestu_local_calendar_v1";
const MAX_ROWS: usize = 500;
const MAX_ID: u64 = (1 << 53) - 1;
const SCOPE: &str = "Gestu on this PC only";
type Check<T> = Result<T, &'static str>;

fn text<'a>(args: &'a Value, key: &str, max: usize) -> Check<Option<&'a str>> {
    let Some(v) = args.get(key) else {
        return Ok(None);
    };
    let s = v.as_str().ok_or("Expected text.")?;
    if s.chars()
        .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        || s.chars().count() > max
        || s.trim().is_empty()
    {
        return Err("Provide non-empty plain text within the field limit.");
    }
    Ok(Some(s.trim()))
}
fn number(args: &Value, key: &str, default: u64, min: u64, max: u64) -> Check<u64> {
    let Some(v) = args.get(key) else {
        return Ok(default);
    };
    v.as_u64()
        .filter(|n| (min..=max).contains(n))
        .ok_or("Integer out of range.")
}
fn instant(s: &str) -> Check<i64> {
    if let Ok(day) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(day
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis());
    }
    DateTime::parse_from_rfc3339(s)
        .map(|x| x.timestamp_millis())
        .map_err(|_| "Use an ISO date or RFC 3339 time with a zone.")
}
fn timestamp(s: &str, day: bool) -> Check<i64> {
    if day != NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() {
        return Err("All-day entries need dates. Timed entries need zoned times.");
    }
    instant(s)
}
fn contact(a: &Value, id: u64) -> Check<Value> {
    let name = text(a, "name", 120)?.ok_or("A contact name is required.")?;
    let phone = text(a, "phone_number", 64)?;
    let alias = text(a, "phone", 64)?;
    if phone.is_some() && alias.is_some() && phone != alias {
        return Err("Conflicting phone numbers.");
    }
    let phone = phone.or(alias);
    let email = text(a, "email", 254)?;
    if phone.is_some_and(|s| {
        !s.chars().any(|c| c.is_ascii_digit())
            || !s
                .chars()
                .all(|c| c.is_ascii_digit() || "+ #*()-.".contains(c))
    }) || email.is_some_and(|s| {
        s.chars().any(char::is_whitespace)
            || !s.split_once('@').is_some_and(|(user, host)| {
                !user.is_empty() && !host.is_empty() && !host.contains('@')
            })
    }) {
        return Err("Check the phone number and email address.");
    }
    let mut row = json!({"contact_id":id,"name":name});
    for (k, v) in [
        ("phone_number", phone),
        ("email", email),
        ("organization", text(a, "organization", 160)?),
    ] {
        if let Some(s) = v {
            row[k] = json!(s);
        }
    }
    Ok(row)
}
fn event(a: &Value, id: u64) -> Check<Value> {
    let title = text(a, "title", 160)?.ok_or("A title is required.")?;
    let start = text(a, "start_time", 48)?.ok_or("A start time is required.")?;
    let day = match a.get("all_day") {
        Some(v) => v.as_bool().ok_or("all_day must be boolean.")?,
        None => NaiveDate::parse_from_str(start, "%Y-%m-%d").is_ok(),
    };
    let from = timestamp(start, day)?;
    let end = match text(a, "end_time", 48)? {
        Some(s) => s.to_string(),
        None => {
            let until = DateTime::<Utc>::from_timestamp_millis(
                from + if day { 86_400_000 } else { 3_600_000 },
            )
            .ok_or("Invalid end time.")?;
            if day {
                until.date_naive().to_string()
            } else {
                until.to_rfc3339()
            }
        }
    };
    if timestamp(&end, day)? <= from {
        return Err("End must be after start.");
    }
    let mut row =
        json!({"event_id":id,"title":title,"start_time":start,"end_time":end,"all_day":day});
    for (k, v) in [
        ("location", text(a, "location", 240)?),
        ("description", text(a, "description", 600)?),
    ] {
        if let Some(s) = v {
            row[k] = json!(s);
        }
    }
    Ok(row)
}

fn search(a: &Value, rows: &[Value], calendar: bool) -> Check<Value> {
    let include_description = match a.get("include_description") {
        None => false,
        Some(v) if calendar => v.as_bool().ok_or("include_description must be boolean.")?,
        _ => return Err("Only calendar entries have descriptions."),
    };
    let query = text(a, "query", 160)?.unwrap_or("").to_lowercase();
    if !calendar && query.is_empty() {
        return Err("A contact query is required.");
    }
    let start = text(a, "start_from", 48)?
        .map(instant)
        .transpose()?
        .unwrap_or(i64::MIN);
    let end = text(a, "end_to", 48)?
        .map(instant)
        .transpose()?
        .unwrap_or(i64::MAX);
    if start >= end {
        return Err("Invalid time range.");
    }
    let offset = number(a, "offset", 0, 0, MAX_ROWS as u64)? as usize;
    let limit = number(a, "limit", 10, 1, 50)? as usize;
    let mut matches = vec![];
    for row in rows {
        let fields: &[&str] = if calendar {
            &["title", "location", "description"]
        } else {
            &["name", "phone_number", "email", "organization"]
        };
        if !fields.iter().any(|k| {
            row[*k]
                .as_str()
                .is_some_and(|s| s.to_lowercase().contains(&query))
        }) {
            continue;
        }
        let mut when = 0;
        if calendar {
            when = instant(row["start_time"].as_str().ok_or("Invalid stored start.")?)?;
            let until = instant(row["end_time"].as_str().ok_or("Invalid stored end.")?)?;
            if when >= end || until <= start {
                continue;
            }
        }
        matches.push((when, row));
    }
    matches.sort_by_key(|x| x.0);
    let more = matches.len() > offset + limit;
    let mut page = vec![];
    for (_, r) in matches.into_iter().skip(offset).take(limit) {
        let mut compact = r.clone();
        if !include_description && let Some(obj) = compact.as_object_mut() {
            obj.remove("description");
        }
        page.push(compact);
    }
    let mut out = json!({"success":true,"scope":SCOPE,"truncated":more,(if calendar {"events"} else {"contacts"}):page});
    if more {
        out["next_offset"] = json!(offset + limit);
    }
    Ok(out)
}

struct LocalTool(&'static str);
impl LocalTool {
    fn spec(&self) -> (&'static str, Value, Vec<&'static str>) {
        let string = json!({"type":"string"});
        let id = json!({"type":"integer","minimum":1,"maximum":MAX_ID});
        let limit = json!({"type":"integer","minimum":1,"maximum":50});
        let offset = json!({"type":"integer","minimum":0,"maximum":MAX_ROWS});
        match self.0 {
            "search_contacts" => (
                "Search saved Gestu contacts by name, phone, organization or email.",
                json!({"query":string,"limit":limit,"offset":offset}),
                vec!["query"],
            ),
            "create_contact" => (
                "Save a local contact after approval.",
                json!({"name":string,"phone_number":string,"phone":string,"email":string,"organization":string}),
                vec!["name"],
            ),
            "delete_contact" => (
                "Delete one local contact by ID after approval.",
                json!({"contact_id":id}),
                vec!["contact_id"],
            ),
            "search_calendar_events" => (
                "List matching local events overlapping an optional date range. End is exclusive.",
                json!({"query":string,"start_from":string,"end_to":string,"include_description":{"type":"boolean","default":false},"limit":limit,"offset":offset}),
                vec![],
            ),
            "create_calendar_event" => (
                "Add one event after approval. Zoned RFC 3339 times or ISO dates for all-day. No alarms, invitations or sync.",
                json!({"title":string,"start_time":string,"end_time":string,"location":string,"description":string,"all_day":{"type":"boolean"}}),
                vec!["title", "start_time"],
            ),
            "delete_calendar_event" => (
                "Delete one local calendar event by ID after approval.",
                json!({"event_id":id}),
                vec!["event_id"],
            ),
            _ => unreachable!(),
        }
    }
    async fn run(&self, args: Value, ctx: &ToolContext) -> Check<Value> {
        if !ctx.still_allowed(self) {
            return Err("This local tool is unavailable.");
        }
        let parent = ToolPolicy::personal_source(self.0).ok_or("Unsupported collection.")?;
        let calendar = parent == "search_calendar_events";
        let (key, id_key) = if calendar {
            (EVENTS, "event_id")
        } else {
            (CONTACTS, "contact_id")
        };
        let (_, props, required) = self.spec();
        if !args
            .as_object()
            .is_some_and(|o| o.keys().all(|k| props.get(k).is_some()))
            || !required.iter().all(|k| args.get(*k).is_some())
        {
            return Err(
                "Check the required fields. Extra options, sync and reminders are unsupported.",
            );
        }
        let store = ctx.settings.raw();
        let parent_switch = format!("{KEY_TOOL_PREFIX}{parent}");
        let switch = format!("{KEY_TOOL_PREFIX}{}", self.0);
        let snapshot = store.snapshot(&[key.into(), parent_switch.clone(), switch.clone()]);
        if snapshot.boolean(&parent_switch) != Some(true) || snapshot.boolean(&switch) != Some(true)
        {
            return Err("Enable access under Tools in Settings.");
        }
        let mut rows: Vec<Value> = match snapshot.string(key) {
            Some(raw) => {
                serde_json::from_str(raw).map_err(|_| "Cannot read the local collection.")?
            }
            None if !store.has_key(key) => vec![],
            None => return Err("Invalid local collection."),
        };
        let mut ids = std::collections::HashSet::new();
        if rows.len() > MAX_ROWS
            || !rows.iter().all(|r| {
                r[id_key].as_u64().is_some_and(|n| {
                    n > 0
                        && n <= MAX_ID
                        && ids.insert(n)
                        && if calendar {
                            event(r, n).ok().as_ref() == Some(r)
                        } else {
                            contact(r, n).ok().as_ref() == Some(r)
                        }
                })
            })
        {
            return Err("Invalid or ambiguous data in the local collection.");
        }
        if self.effect() == ToolEffect::ReadOnly {
            let page = search(&args, &rows, calendar)?;
            return if ctx.still_allowed(self) {
                Ok(page)
            } else {
                Err("Access revoked.")
            };
        }
        let deleting = self.0.starts_with("delete_");
        let row = if deleting {
            let id = number(&args, id_key, 0, 1, MAX_ID)?;
            let index = rows
                .iter()
                .position(|r| r[id_key] == id)
                .ok_or("Local record no longer exists.")?;
            rows.remove(index)
        } else {
            if rows.len() >= MAX_ROWS {
                return Err("The local collection is full.");
            }
            let id = loop {
                let n = (uuid::Uuid::new_v4().as_u128() as u64) & MAX_ID;
                if n > 0 && !ids.contains(&n) {
                    break n;
                }
            };
            let row = if calendar {
                event(&args, id)?
            } else {
                contact(&args, id)?
            };
            rows.push(row.clone());
            row
        };
        let action = if deleting { "Delete" } else { "Create" };
        let kind = if calendar {
            "calendar event"
        } else {
            "contact"
        };
        let gate = ctx.gates.as_ref().ok_or("Approval unavailable.")?;
        let details: Vec<_> = row
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| {
                (
                    k.replace('_', " "),
                    v.as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
            .collect();
        let target = details
            .iter()
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join("\n");
        if !gate
            .action
            .confirm_action_mandatory(
                DestructiveActionType::PersonalDataChange,
                format!("{action} {kind} · {SCOPE}"),
                target,
                details,
                SCOPE,
                ctx.conversation_id.clone(),
            )
            .await
        {
            return Err("Change declined.");
        }
        let mut changes = store.snapshot(&[]);
        changes.put_string(
            key,
            &serde_json::to_string(&rows).map_err(|_| "Cannot encode collection.")?,
        );
        if !ctx.still_allowed(self) || !store.commit(&snapshot, &changes) {
            return Err("Access or contents changed. Review again.");
        }
        Ok(json!({"success":true,"scope":SCOPE,(id_key):row[id_key],"deleted":deleting}))
    }
}
impl Tool for LocalTool {
    fn id(&self) -> &'static str {
        self.0
    }
    fn effect(&self) -> ToolEffect {
        if self.0.starts_with("search_") {
            ToolEffect::ReadOnly
        } else {
            ToolEffect::World
        }
    }
    fn schema(&self) -> ToolSchema {
        let (desc, props, required) = self.spec();
        ToolSchema {
            name: self.0.into(),
            description: format!("{SCOPE}. {desc}"),
            parameters: json!({"type":"object","additionalProperties":false,"properties":props,"required":required}),
        }
    }
    fn execute<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> Pin<Box<dyn Future<Output = Value> + Send + 'a>> {
        Box::pin(async move {
            self.run(args, ctx)
                .await
                .unwrap_or_else(|error| json!({"success":false,"error":error}))
        })
    }
}
pub fn agenda_tools() -> Vec<Arc<dyn Tool>> {
    [
        "search_contacts",
        "create_contact",
        "delete_contact",
        "search_calendar_events",
        "create_calendar_event",
        "delete_calendar_event",
    ]
    .into_iter()
    .map(|id| Arc::new(LocalTool(id)) as Arc<dyn Tool>)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agenda_contacts_reject_conflicting_fields_and_invalid_identifiers() {
        assert!(
            contact(
                &json!({"name":"River","phone":"123","phone_number":"321"}),
                1
            )
            .is_err()
        );
        assert!(contact(&json!({"name":"River\nFake","phone":"123"}), 1).is_err());
        assert!(contact(&json!({"name":"River","email":true}), 1).is_err());
        assert!(contact(&json!({"name":"River","email":"a@@example.org"}), 1).is_err());
        assert!(contact(&json!({"name":"River","phone_number":"No phone"}), 1).is_err());
        let row = contact(
            &json!({"name":"River","phone":"123","organization":"Cedar"}),
            1,
        )
        .unwrap();
        assert_eq!(row["phone_number"], "123");
        assert_eq!(
            search(&json!({"query":"cedar"}), &[row], false).unwrap()["contacts"][0]["contact_id"],
            1
        );
        for id in [
            json!(-1),
            json!(42.5),
            json!(0),
            json!(MAX_ID + 1),
            json!("11"),
        ] {
            assert!(number(&json!({"contact_id":id}), "contact_id", 0, 1, MAX_ID).is_err());
        }
    }
    #[test]
    fn agenda_search_pages_sort_by_instant_and_exclude_private_details_by_default() {
        let rows=[
            event(&json!({"title":"second","start_time":"2031-03-31T01:30:00-04:00","description":"private"}),2).unwrap(),
            event(&json!({"title":"first","start_time":"2031-03-31T03:00:00+02:00"}),1).unwrap(),
            event(&json!({"title":"day","start_time":"2031-03-30"}),3).unwrap(),
        ];
        let mut query = json!({"start_from":"2031-03-31","end_to":"2031-04-01","limit":1});
        let page = search(&query, &rows, true).unwrap();
        assert_eq!(page["events"][0]["event_id"], 1);
        assert_eq!(page["next_offset"], 1);
        query["offset"] = json!(1);
        let page = search(&query, &rows, true).unwrap();
        assert_eq!(page["events"][0]["event_id"], 2);
        assert!(page["next_offset"].is_null());
        assert!(!page.to_string().contains("private"));
        query["include_description"] = json!(true);
        assert_eq!(
            search(&query, &rows, true).unwrap()["events"][0]["description"],
            "private"
        );
        query["include_description"] = json!("false");
        assert!(search(&query, &rows, true).is_err());
    }
    #[test]
    fn agenda_event_dates_and_limits_are_checked() {
        for args in [
            json!({"title":"test","start_time":"2031-03-30","all_day":false}),
            json!({"title":"test","start_time":"2031-03-30","end_time":"2031-03-29"}),
            json!({"title":"test","start_time":"2031-03-30T10:00"}),
            json!({"title":"test","start_time":"2031-02-29"}),
        ] {
            assert!(event(&args, 1).is_err());
        }
        for args in [
            json!({"limit":0}),
            json!({"limit":51}),
            json!({"offset":-1}),
            json!({"query":false}),
            json!({"start_from":"2031-01-02","end_to":"2031-01-01"}),
        ] {
            assert!(search(&args, &[], true).is_err());
        }
    }
}
