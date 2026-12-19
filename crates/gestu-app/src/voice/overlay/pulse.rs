//! Ticker motion is local. Only the latest gated microphone strength crosses
//! the worker boundary. It never counts as a transcription or takes the floor.
use super::*;
use std::sync::RwLock;

#[derive(Default)]
pub(crate) struct Meter(RwLock<Option<(Instant, u8)>>);

impl Meter {
    pub(crate) fn update(&self, level: u8) {
        *write_recover(&self.0) = Some((Instant::now(), level.min(100)));
    }
    pub(crate) fn clear(&self) {
        *write_recover(&self.0) = None;
    }
    pub(super) fn level(&self, now: Instant) -> f32 {
        let Some((at, value)) = *read_recover(&self.0) else {
            return 0.;
        };
        let age = now.saturating_duration_since(at).as_secs_f32();
        value as f32 * 0.01 * ((0.24 - age) / 0.16).clamp(0., 1.)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Signal {
    Off,
    Standby,
    Starting,
    Listening,
    Hearing,
    Transcribing,
    Thinking,
    Responding,
    Speaking,
}

impl Signal {
    pub(super) fn from_phase(phase: VoicePhase, level: f32) -> Self {
        match phase {
            VoicePhase::Off => Self::Off,
            VoicePhase::Waiting => Self::Standby,
            VoicePhase::Starting => Self::Starting,
            VoicePhase::Processing => Self::Transcribing,
            VoicePhase::Listening if level > 0. => Self::Hearing,
            VoicePhase::Listening => Self::Listening,
            VoicePhase::Thinking => Self::Thinking,
            VoicePhase::Speaking => Self::Speaking,
        }
    }
    pub(super) fn animated(self) -> bool {
        !matches!(self, Self::Off | Self::Standby)
    }
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Off => "Voice off",
            Self::Standby => "Standby",
            Self::Starting => "Starting",
            Self::Listening => "Listening",
            Self::Hearing => "Hearing you",
            Self::Transcribing => "Transcribing",
            Self::Thinking => "Thinking",
            Self::Responding => "Responding",
            Self::Speaking => "Speaking",
        }
    }
    pub(super) fn color(self) -> u32 {
        match self {
            Self::Off => 0x97a4b7,
            Self::Standby => 0x92b7db,
            Self::Starting | Self::Listening => 0x7ed7ff,
            Self::Hearing => 0x54f1cf,
            Self::Transcribing | Self::Thinking => 0xffd580,
            Self::Speaking | Self::Responding => 0xc5a2ff,
        }
    }
}

// Unit coordinates in a 36 x 20 logical pixel area. Each pill has a soft
// halo and a one-physical-pixel antialiased edge, including on high-DPI screens.
fn blend(bg: u32, fg: u32, amount: f32) -> u32 {
    let channel = |n: u32| {
        let a = ((bg >> n) & 255) as f32;
        let b = ((fg >> n) & 255) as f32;
        ((a + (b - a) * amount).round() as u32) << n
    };
    0xff000000 | channel(16) | channel(8) | channel(0)
}

#[derive(Default)]
pub(super) struct Pulse {
    strength: f32,
}

impl Pulse {
    pub(super) fn step(&mut self, signal: Signal, level: f32, dt: f32) {
        if !matches!(signal, Signal::Hearing | Signal::Listening) {
            self.strength = 0.;
            return;
        }
        let seconds = if level > self.strength { 0.026 } else { 0.095 };
        self.strength += (level - self.strength) * (1. - (-dt / seconds).exp());
    }

    pub(super) fn paint(
        &self,
        pixels: &mut [u32],
        stride: usize,
        left: i32,
        cy: i32,
        scale: f32,
        signal: Signal,
        t: f32,
    ) {
        let width = (36. * scale).round() as i32;
        let hh = (11. * scale).round() as i32;
        if left < 0
            || cy < hh
            || left + width > stride as i32
            || (cy + hh) as usize * stride > pixels.len()
        {
            return;
        }
        for y in cy - hh..cy + hh {
            let start = y as usize * stride + left as usize;
            pixels[start..start + width as usize].fill(0xff111823);
        }
        let mut pill = |x: f32, y: f32, radius: f32, half: f32, opacity: f32| {
            let x = x * scale;
            let y = y * scale;
            let r = radius * scale;
            let extent = (half - radius).max(0.) * scale;
            let glow = r + 2.5 * scale;
            let x0 = ((x - glow).floor() as i32).max(0);
            let x1 = ((x + glow).ceil() as i32).min(width);
            for j in -hh..hh {
                let dy = ((j as f32 + 0.5 - y).abs() - extent).max(0.);
                for i in x0..x1 {
                    let dx = i as f32 + 0.5 - x;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let a = (r + 0.5 - dist).clamp(0., 1.);
                    let halo = 0.23 * ((glow - dist) / (glow - r)).clamp(0., 1.).powi(2);
                    let p = &mut pixels[(cy + j) as usize * stride + (left + i) as usize];
                    *p = blend(*p, signal.color(), opacity * (a + halo * (1. - a)));
                }
            }
        };
        match signal {
            Signal::Off | Signal::Standby => pill(18., 0., 2.6, 2.6, 0.85),
            Signal::Starting | Signal::Transcribing | Signal::Thinking => {
                for i in 0..3 {
                    let rise = (t * 5.4 - i as f32 * 1.22).sin() * 0.5 + 0.5;
                    pill(
                        8. + 10. * i as f32,
                        1.5 - 3. * rise,
                        1.9 + 0.8 * rise,
                        0.,
                        0.48 + 0.52 * rise,
                    );
                }
            }
            Signal::Listening | Signal::Hearing | Signal::Speaking | Signal::Responding => {
                for i in 0..9 {
                    let n = i as f32 - 4.;
                    let taper = 1. - n.abs() * 0.15;
                    let (height, brightness) =
                        if matches!(signal, Signal::Speaking | Signal::Responding) {
                            let wave = (t * 8.5 - n * 0.96).sin() * 0.5 + 0.5;
                            (1.5 + taper * (2. + 5.3 * wave), 0.72 + 0.28 * wave)
                        } else {
                            let breath = (t * 2.6 - n * 0.54).cos() * 0.5 + 0.5;
                            let gain = self.strength.sqrt();
                            let ripple = (t * 16. - n.abs() * 1.5).cos() * 0.18 + 0.82;
                            (
                                1.35 + taper * (breath * 1.6 * (1. - gain) + 7.8 * ripple * gain),
                                0.53 + 0.47 * breath.max(gain),
                            )
                        };
                    pill(18. + n * 4., 0., 1.23, height, brightness);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_expires_and_never_overrides_a_closed_mic() {
        let m = Meter::default();
        m.update(85);
        let now = Instant::now();
        let level = m.level(now);
        assert!(level > 0.8);
        assert_eq!(
            Signal::from_phase(VoicePhase::Listening, level),
            Signal::Hearing
        );
        for phase in [
            VoicePhase::Speaking,
            VoicePhase::Thinking,
            VoicePhase::Waiting,
            VoicePhase::Processing,
            VoicePhase::Off,
        ] {
            assert_ne!(Signal::from_phase(phase, level), Signal::Hearing);
        }
        assert_eq!(m.level(now + Duration::from_millis(260)), 0.);
        m.clear();
        assert_eq!(m.level(now), 0.);
    }

    #[test]
    fn motion_responds_to_level_and_settles_without_repainting_static_states() {
        let mut p = Pulse::default();
        p.step(Signal::Hearing, 0.85, 0.05);
        assert!(p.strength > 0.6);
        p.step(Signal::Listening, 0., 0.5);
        assert!(p.strength < 0.01);
        for signal in [
            Signal::Listening,
            Signal::Hearing,
            Signal::Thinking,
            Signal::Responding,
            Signal::Speaking,
            Signal::Off,
            Signal::Standby,
        ] {
            let render = |t| {
                let mut px = vec![0; 40 * 24];
                p.paint(&mut px, 40, 2, 12, 1., signal, t);
                px
            };
            assert_eq!(render(0.) != render(0.36), signal.animated());
        }
    }
}
