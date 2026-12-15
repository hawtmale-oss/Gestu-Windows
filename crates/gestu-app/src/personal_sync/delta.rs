//! Pull-only, revisioned streams. Persist fingerprints and deletion markers,
//! never another local copy of the transcript. A cursor acknowledges only
//! what the receiver actually committed, not what the relay accepted.
use super::{fingerprint, fresh};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) const MAX_BYTES: usize = 11_500;
const CHUNK: usize = 7_500;
const MAX_DELETIONS: usize = 512;

#[derive(Serialize, Deserialize)]
pub(super) struct Ledger {
    epoch: String,
    seq: u64,
    rows: BTreeMap<String, (u64, String)>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            epoch: fresh(),
            seq: 0,
            rows: BTreeMap::new(),
        }
    }
}

pub(super) type Rows = BTreeMap<String, Value>;

pub(super) fn add(rows: &mut Rows, id: &str, mut row: Value) -> Result<(), &'static str> {
    if id.is_empty() || id.len() > 160 || rows.contains_key(id) {
        return Err("invalid_record");
    }
    row["id"] = id.into();
    // A new reply changes the chat head, but it does not conflict with a
    // title edit. Deleting a preceding message similarly changes "after".
    row["rev"] = fingerprint(&(
        id,
        &row["kind"],
        &row["text"],
        &row["role"],
        &row["at"],
        &row["editable"],
        &row["key"],
        &row["category"],
    ))
    .into();
    rows.insert(id.into(), row);
    Ok(())
}

impl Ledger {
    pub(super) fn update(&mut self, rows: &Rows) -> bool {
        let before = self.seq;
        for (id, (seq, rev)) in &mut self.rows {
            if !rev.is_empty() && !rows.contains_key(id) {
                self.seq += 1;
                *seq = self.seq;
                rev.clear();
            }
        }
        let compact = self.rows.len().saturating_sub(rows.len()) > MAX_DELETIONS;
        if compact {
            *self = Self::default();
        }
        for (id, row) in rows {
            let rev = fingerprint(&(&row["rev"], &row["head"], &row["after"]));
            if self.rows.get(id).is_none_or(|(_, hash)| *hash != rev) {
                self.seq += 1;
                self.rows.insert(id.clone(), (self.seq, rev));
            }
        }
        compact || before != self.seq
    }

    pub(super) fn page(&self, rows: &Rows, stream: &str, cursor: &str) -> Value {
        let mut start = 0;
        let mut fragment = None;
        let mut reset = true;
        let mut parts = cursor.split(':');
        if parts.next() == Some(&self.epoch)
            && let Some(n) = parts
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|n| *n <= self.seq)
        {
            start = n;
            reset = false;
            if let (Some(v), Some(offset)) = (parts.next(), parts.next()) {
                fragment = v.parse::<u64>().ok().zip(offset.parse::<usize>().ok());
            }
        }
        let mut changed: Vec<_> = self
            .rows
            .iter()
            .filter(|(_, (seq, hash))| *seq > start && (!reset || !hash.is_empty()))
            .map(|(id, (seq, _))| (*seq, id))
            .collect();
        changed.sort_unstable();
        let mut result = json!({"stream":stream,"reset":reset,"rows":[],"more":false});
        let mut used = 480; // includes cursor, envelope fields and request id
        let mut after = start;
        let mut next = None;
        for (seq, id) in changed {
            let gone = json!({"id":id,"deleted":true});
            let row = rows.get(id).unwrap_or(&gone);
            let bytes = serde_json::to_vec(row).unwrap();
            if used + bytes.len() + 1 > MAX_BYTES {
                if after == start {
                    // Only large records need base64. An edit during transfer
                    // gives the row a new sequence and restarts its fragments.
                    let offset = fragment
                        .filter(|(v, n)| *v == seq && *n < bytes.len() && *n % CHUNK == 0)
                        .map(|(_, n)| n)
                        .unwrap_or(0);
                    let end = (offset + CHUNK).min(bytes.len());
                    result["fragment"] = json!({"seq":seq,"offset":offset,"length":bytes.len(),
                        "data":STANDARD.encode(&bytes[offset..end])});
                    if end == bytes.len() {
                        after = seq;
                    } else {
                        next = Some(format!("{}:{after}:{seq}:{end}", self.epoch));
                    }
                }
                break;
            }
            used += bytes.len() + 1;
            result["rows"].as_array_mut().unwrap().push(row.clone());
            after = seq;
        }
        // A reset snapshot can omit old tombstones. Advance over the tail
        // when there is no more visible data.
        if reset && next.is_none() && !self.rows.values().any(|(v, h)| *v > after && !h.is_empty())
        {
            after = self.seq;
        }
        result["more"] = (after < self.seq).into();
        result["cursor"] = next
            .unwrap_or_else(|| format!("{}:{after}", self.epoch))
            .into();
        result
    }
}
