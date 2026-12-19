//! In-process counts for long tools. Never publish file names, arguments or output.
use std::collections::HashMap;
use std::sync::{
    Arc, LazyLock, Mutex,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Default)]
pub(crate) struct Count(Arc<AtomicU64>);
static ACTIVE: LazyLock<Mutex<HashMap<String, Vec<Count>>>> = LazyLock::new(Default::default);
tokio::task_local! {static COUNT:Count;}

impl Count {
    pub(crate) fn add(&self, n: usize) {
        self.0.fetch_add(n as u64, Ordering::Relaxed);
    }
    pub(crate) fn run<T>(&self, job: impl FnOnce() -> T) -> T {
        COUNT.sync_scope(self.clone(), job)
    }
}
pub(crate) fn current() -> Count {
    COUNT.try_with(Clone::clone).unwrap_or_default()
}

pub fn amount(id: &str) -> Option<u64> {
    let map = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    let [count] = map.get(id)?.as_slice() else {
        return None;
    };
    Some(count.0.load(Ordering::Relaxed))
}

struct Active<'a>(&'a str, Count);
impl Drop for Active<'_> {
    fn drop(&mut self) {
        let mut map = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = map.get_mut(self.0) {
            v.retain(|c| !Arc::ptr_eq(&c.0, &self.1.0));
            if v.is_empty() {
                map.remove(self.0);
            }
        }
    }
}
pub(crate) async fn track<T>(id: &str, job: impl Future<Output = T>) -> T {
    if id.is_empty() {
        return job.await;
    }
    let count = Count::default();
    ACTIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(id.into())
        .or_default()
        .push(count.clone());
    let _guard = Active(id, count.clone());
    COUNT.scope(count, job).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn counters_are_scoped_and_ambiguous_ids_are_hidden() {
        let id = "progress-test";
        track(id, async {
            current().add(11);
            assert_eq!(amount(id), Some(11));
            track(id, async { assert_eq!(amount(id), None) }).await;
            assert_eq!(amount(id), Some(11));
        })
        .await;
        assert_eq!(amount(id), None);
    }
}
