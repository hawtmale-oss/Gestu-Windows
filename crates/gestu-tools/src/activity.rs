//! Process-local signals. No coordinates, screenshots, keystrokes or target data are retained.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    Reading,
    Input,
}
#[derive(Default)]
struct Signal {
    running: usize,
    ended: Option<Instant>,
}
impl Signal {
    fn visible(&self, now: Instant) -> bool {
        self.running > 0
            || self
                .ended
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(1350))
    }
}
#[derive(Default)]
struct Signals {
    input: Signal,
    reading: Signal,
}
impl Signals {
    fn get(&mut self, kind: Activity) -> &mut Signal {
        match kind {
            Activity::Input => &mut self.input,
            Activity::Reading => &mut self.reading,
        }
    }
    fn visible(&self, now: Instant) -> Option<Activity> {
        if self.input.visible(now) {
            Some(Activity::Input)
        } else if self.reading.visible(now) {
            Some(Activity::Reading)
        } else {
            None
        }
    }
}
static SIGNALS: std::sync::LazyLock<Mutex<Signals>> = std::sync::LazyLock::new(Default::default);
fn signals() -> std::sync::MutexGuard<'static, Signals> {
    SIGNALS.lock().unwrap_or_else(|e| e.into_inner())
}

#[must_use]
pub struct Guard(Activity);
impl Drop for Guard {
    fn drop(&mut self) {
        let mut s = signals();
        let entry = s.get(self.0);
        entry.running -= 1;
        entry.ended = Some(Instant::now());
    }
}
fn enter(kind: Activity) -> Guard {
    signals().get(kind).running += 1;
    Guard(kind)
}
pub fn input() -> Guard {
    enter(Activity::Input)
}
pub fn reading() -> Guard {
    enter(Activity::Reading)
}
pub fn current() -> Option<Activity> {
    signals().visible(Instant::now())
}
pub async fn during_input<F: std::future::Future>(job: F) -> F::Output {
    let _activity = input();
    job.await
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlapping_read_does_not_flash_green_during_control() {
        let mut s = Signals::default();
        let now = Instant::now();
        s.reading.running = 1;
        assert_eq!(s.visible(now), Some(Activity::Reading));
        s.input.running = 1;
        assert_eq!(s.visible(now), Some(Activity::Input));
        s.input.running = 0;
        s.input.ended = Some(now);
        assert_eq!(
            s.visible(now + Duration::from_millis(950)),
            Some(Activity::Input)
        );
        assert_eq!(
            s.visible(now + Duration::from_secs(2)),
            Some(Activity::Reading)
        );
        s.reading.running = 0;
        assert_eq!(s.visible(now + Duration::from_secs(2)), None);
    }
}
