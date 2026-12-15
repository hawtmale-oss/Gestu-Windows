//! The phone has no way to wake this desktop over the current relay.
//! Keep interactive work fast, then step down after the phone goes quiet.
use gestu_storage::settings::AppSettings;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::Instant;

const FAST: Duration = Duration::from_secs(2);
const RECENT: Duration = Duration::from_secs(15);
const IDLE: Duration = Duration::from_secs(5 * 60);
const AWAY: Duration = Duration::from_secs(30 * 60);
const ACTIVE_WINDOW: Duration = Duration::from_secs(60);
const RESPONSIVE_DEVICE: &str = "desktop.relay.responsive_device";

pub(crate) fn responsive(settings: &AppSettings, device: &str) -> bool {
    !device.is_empty() && settings.get_string(RESPONSIVE_DEVICE).as_deref() == Some(device)
}

pub(crate) fn set_responsive(settings: &AppSettings, device: &str, enabled: bool) -> bool {
    if settings
        .relay_pairing()
        .is_none_or(|p| p.device_id != device)
    {
        return false;
    }
    let old = settings.get_string(RESPONSIVE_DEVICE);
    settings.raw().compare_and_set_string(
        RESPONSIVE_DEVICE,
        old.as_deref(),
        if enabled { device } else { "" },
    )
}

/// Notify keeps a permit if a setting or a gate changes during an HTTP call.
/// Repeated local events coalesce and never create a parallel polling loop.
#[derive(Default)]
pub(crate) struct Control {
    wake: Notify,
    seconds: AtomicU64,
}

impl Control {
    pub(crate) fn request(&self) {
        self.wake.notify_one();
    }

    pub(crate) fn seconds(&self) -> u64 {
        self.seconds.load(Ordering::Acquire)
    }

    pub(super) fn publish(&self, delay: Duration) -> bool {
        self.seconds.swap(delay.as_secs(), Ordering::AcqRel) != delay.as_secs()
    }

    /// None suspends all periodic work until a local state change.
    pub(super) async fn wait(&self, delay: Option<Duration>) -> bool {
        if let Some(delay) = delay {
            tokio::select! {
                _ = self.wake.notified() => true,
                _ = tokio::time::sleep(delay) => false,
            }
        } else {
            self.wake.notified().await;
            true
        }
    }
}

pub(super) struct Schedule {
    interactive: Instant,
    contact: Instant,
    failures: u32,
    limited_until: Option<Instant>,
}

impl Schedule {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            interactive: now,
            contact: now,
            failures: 0,
            limited_until: None,
        }
    }

    pub(super) fn activate(&mut self, now: Instant) {
        self.interactive = now;
        self.contact = now;
        self.failures = 0;
    }

    pub(super) fn command(&mut self, kind: &str, now: Instant) {
        // Background approval queries alone should not keep the fast loop alive.
        if kind == "needs_you" {
            self.contact = now;
        } else {
            self.activate(now);
        }
    }

    pub(super) fn result(&mut self, ok: bool, rate_limited: bool, now: Instant) {
        if ok {
            self.failures = 0;
        } else {
            self.failures = self.failures.saturating_add(1);
        }
        if rate_limited {
            self.limited_until = Some(now + IDLE);
        }
    }

    pub(super) fn cooldown(&self, now: Instant) -> Option<Duration> {
        self.limited_until
            .and_then(|until| until.checked_duration_since(now))
            .filter(|d| !d.is_zero())
    }

    pub(super) fn delay(&self, now: Instant, pending: bool, always_fast: bool) -> Duration {
        let idle_for = now.saturating_duration_since(self.contact);
        let normal =
            if always_fast || now.saturating_duration_since(self.interactive) < ACTIVE_WINDOW {
                FAST
            } else if pending || idle_for < IDLE {
                RECENT
            } else if idle_for < AWAY {
                IDLE
            } else {
                AWAY
            };
        let retry = if self.failures == 0 {
            Duration::ZERO
        } else {
            (RECENT * (1 << (self.failures - 1).min(5))).min(IDLE)
        };
        normal
            .max(retry)
            .max(self.cooldown(now).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_intervals_follow_contact_and_activity_independently() {
        let t = Instant::now();
        let mut s = Schedule::new(t);
        let at = |seconds| t + Duration::from_secs(seconds);
        for (seconds, expected) in [
            (0, 2),
            (59, 2),
            (60, 15),
            (299, 15),
            (300, 300),
            (1799, 300),
            (1800, 1800),
        ] {
            assert_eq!(s.delay(at(seconds), false, false).as_secs(), expected);
        }
        s.command("needs_you", at(1850));
        assert_eq!(s.delay(at(1850), false, false), RECENT);
        s.command("pm_chat_history", at(1900));
        assert_eq!(s.delay(at(1959), false, false), FAST);
        assert_eq!(s.delay(at(1960), false, false), RECENT);
        s.command("personal_sync", at(2000));
        assert_eq!(s.delay(at(2001), false, false), FAST);
    }

    #[test]
    fn pending_approvals_and_per_pair_override_limit_delay() {
        let t = Instant::now();
        let s = Schedule::new(t);
        assert_eq!(s.delay(t + AWAY, true, false), RECENT);
        assert_eq!(s.delay(t + AWAY, false, true), FAST);
        assert_eq!(s.delay(t + AWAY, false, false), AWAY);
    }

    #[test]
    fn transient_failures_and_rate_limits_avoid_busy_retries() {
        let t = Instant::now();
        let mut s = Schedule::new(t);
        for expected in [15, 30, 60, 120, 240, 300, 300] {
            s.result(false, false, t);
            assert_eq!(s.delay(t, false, true).as_secs(), expected);
        }
        s.result(true, false, t);
        assert_eq!(s.delay(t, false, true), FAST);
        s.result(false, true, t);
        s.activate(t + FAST);
        assert_eq!(s.cooldown(t + FAST), Some(IDLE - FAST));
        assert_eq!(s.cooldown(t + IDLE), None);
    }

    #[test]
    fn count_full_day_without_simulating_network_calls() {
        let t = Instant::now();
        let s = Schedule::new(t);
        let mut cycle = t;
        let mut polls = 0;
        while cycle < t + Duration::from_secs(86_400) {
            polls += 1;
            cycle += s.delay(cycle, false, false);
        }
        // Two requests per cycle: phone inbox and bot queue.
        assert_eq!(polls, 30 + 16 + 5 + 47);
        assert_eq!(polls * 2, 196);
    }

    #[tokio::test]
    async fn wake_interrupts_a_long_wait_and_coalesces() {
        let c = Control::default();
        c.request();
        c.request();
        assert!(c.wait(Some(AWAY)).await);
        assert!(!c.wait(Some(Duration::ZERO)).await);
        let wait = c.wait(None);
        tokio::pin!(wait);
        tokio::select! {
            _=&mut wait=>panic!("unexpected network wake while suspended"),
            _=tokio::task::yield_now()=>c.request(),
        }
        assert!(
            tokio::time::timeout(Duration::from_secs(1), wait)
                .await
                .unwrap()
        );
    }

    #[test]
    fn responsive_mode_is_off_by_default_and_cannot_follow_repair() {
        use gestu_crypto::InMemorySettings;
        use gestu_storage::models::RelayPairing;
        let settings = AppSettings::new(std::sync::Arc::new(InMemorySettings::new()));
        let mut pair = RelayPairing {
            device_id: "first".into(),
            secret: "demo".into(),
            phone_pubkey_b64: "demo".into(),
            phone_name: "QA".into(),
        };
        settings.set_relay_pairing(&pair);
        assert!(!responsive(&settings, "first"));
        assert!(set_responsive(&settings, "first", true));
        assert!(responsive(&settings, "first"));
        assert!(set_responsive(&settings, "first", false));
        assert!(!responsive(&settings, "first"));
        assert!(set_responsive(&settings, "first", true));
        pair.device_id = "second".into();
        settings.set_relay_pairing(&pair);
        assert!(!responsive(&settings, "second"));
        assert!(!set_responsive(&settings, "first", true));
    }
}
