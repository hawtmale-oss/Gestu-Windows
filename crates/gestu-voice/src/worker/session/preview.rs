//! Display-only corrections for the fast streaming recognizer. Audio capture
//! never waits for a preview, and no preview can produce a command or FINAL.
use super::FinalRecognizer;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

struct Revision {
    text: String,
    rolling: bool,
    paused: bool,
    elapsed: Duration,
}

#[derive(Default)]
pub(super) struct Preview {
    pending: Option<mpsc::Receiver<Revision>>,
    last_sent: usize,
    last_voice: usize,
    slow: bool,
    held: Option<String>,
    pause_checked: bool,
    raw: String,
    shown: String,
    // Replace a stable prefix, allowing new streaming words to keep arriving.
    prefix: Option<(Vec<String>, String)>,
}

fn key(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(key).collect()
}

// Join overlapping windows only on a corroborated phrase. A clipped word at
// the left edge of the incoming window must never replace older history.
fn join_window(previous: &str, next: &str) -> Option<String> {
    let a = words(previous);
    let b = words(next);
    for j in 1..b.len().saturating_sub(2).min(10) {
        if let Some(i) = a
            .windows(3)
            .enumerate()
            .rev()
            .take(64)
            .find_map(|(i, w)| (w == &b[j..j + 3]).then_some(i))
        {
            return Some(
                previous
                    .split_whitespace()
                    .take(i)
                    .chain(next.split_whitespace().skip(j))
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
    }
    None
}

impl Preview {
    pub(super) fn reset(&mut self) {
        // Dropping this turn's receiver prevents late results crossing a reset.
        *self = Self::default();
    }

    fn correct(&mut self, raw: &str, text: &str) {
        let a = words(raw);
        let b = words(text);
        if a.is_empty() || b.is_empty() {
            return;
        }
        // Preserve newly arriving words even if the offline pass was slow.
        // Do not commit its last (often unfinished) word mid-sentence.
        let mut anchor = None;
        for j in (0..b.len()).rev().skip(1).take(6) {
            if b[j].is_empty() {
                continue;
            }
            let found = (0..a.len()).rev().take(8).find(|&i| {
                a[i] == b[j]
                    && ((i > 0 && j > 0 && a[i - 1] == b[j - 1])
                        || (b[j].len() >= 4 && a[i].len() >= 4 && i.abs_diff(j) <= 3))
            });
            if let Some(i) = found {
                anchor = Some((i + 1, j + 1));
                break;
            }
        }
        // When streaming Zipformer mangles a regional accent so no recent word
        // matches the offline recognizer's accurate transcript (either no anchor
        // at all, or the last anchor is 3+ words stale), trust the offline model
        // for the full captured prefix rather than keeping Zipformer's gibberish.
        let (take, count) = match anchor {
            Some((t, c)) if t >= a.len().saturating_sub(2) => (t, c),
            _ if a.len() >= 2
                && b.len() >= 2
                && a.len().abs_diff(b.len()) <= (a.len() / 2).max(3) =>
            {
                (a.len(), b.len())
            }
            Some((t, c)) => (t, c),
            None => return,
        };
        if self.prefix.as_ref().is_some_and(|(k, _)| k.len() > take) {
            return;
        }
        let corrected = text
            .split_whitespace()
            .take(count)
            .collect::<Vec<_>>()
            .join(" ");
        self.prefix = Some((a[..take].to_vec(), corrected));
    }

    fn caption(&self, raw: &str) -> String {
        if let Some((keys, text)) = &self.prefix {
            let mut stream = raw.split_whitespace();
            if keys
                .iter()
                .all(|k| stream.next().is_some_and(|w| &key(w) == k))
            {
                let tail = stream.collect::<Vec<_>>().join(" ").to_ascii_lowercase();
                if tail.is_empty() {
                    return text.clone();
                }
                return format!("{} {tail}", text.trim_end_matches(['.', ',', '?', '!']));
            }
        }
        crate::preprocess::clean_offline_transcript("", raw)
    }

    pub(super) fn update(
        &mut self,
        raw: &str,
        speech: &[f32],
        rate: i32,
        quiet_ms: u32,
        model: Option<&Arc<FinalRecognizer>>,
    ) -> Option<String> {
        let sr = rate.max(8000) as usize;
        let voiced = speech.len().saturating_sub(quiet_ms as usize * sr / 1000);
        if quiet_ms < 80 {
            self.pause_checked = false;
            if let Some(text) = self.held.take() {
                self.correct(&self.raw.clone(), &text);
            }
        }
        let mut changed = self.raw != raw;
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(r) => {
                    self.pending = None;
                    self.slow = r.elapsed > Duration::from_millis(1400);
                    let corrected = if r.rolling {
                        join_window(&self.shown, &r.text)
                    } else {
                        Some(r.text)
                    };
                    if let Some(t) = corrected {
                        let paused =
                            r.paused && quiet_ms >= 180 && voiced <= self.last_voice + sr / 12;
                        self.correct(raw, &t);
                        if paused
                            && !t.is_empty()
                            && words(raw).len().abs_diff(words(&t).len())
                                <= (words(raw).len() / 3).max(3)
                        {
                            self.held = Some(t);
                        }
                        changed = true;
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        // Recheck a natural pause promptly. During continuous speech cap the
        // frequency and window, even for a two-minute dictation.
        let paused = quiet_ms >= 240;
        let due = if paused {
            quiet_ms < 520 && !self.pause_checked
        } else {
            quiet_ms < 100 && speech.len() >= self.last_sent + sr * 13 / 10
        };
        if due
            && !self.slow
            && self.pending.is_none()
            && let Some(rec) = model
        {
            let begin = speech.len().saturating_sub(sr * 10);
            let clip = speech[begin..].to_vec();
            let rec = rec.clone();
            let (tx, rx) = mpsc::sync_channel(1);
            self.last_sent = speech.len();
            self.pause_checked = paused;
            self.last_voice = voiced;
            if std::thread::Builder::new()
                .name("gestu-live-caption".into())
                .spawn(move || {
                    let start = Instant::now();
                    if let Ok(text) = rec.transcribe("", rate, &clip) {
                        let _ = tx.send(Revision {
                            text,
                            rolling: begin != 0,
                            paused,
                            elapsed: start.elapsed(),
                        });
                    }
                })
                .is_ok()
            {
                self.pending = Some(rx)
            }
        }
        if !changed {
            return None;
        }
        self.raw = raw.into();
        let caption = self.held.clone().unwrap_or_else(|| self.caption(raw));
        if caption.is_empty() || caption == self.shown {
            return None;
        }
        self.shown = caption.clone();
        Some(caption)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repaired_prefix_survives_new_words_and_resets_between_turns() {
        let mut p = Preview::default();
        p.correct(
            "OPEN THE WRONG FOLDER AND SAVE",
            "Open the right folder and save",
        );
        assert_eq!(
            p.caption("OPEN THE WRONG FOLDER AND SAVE THIS"),
            "Open the right folder and save this"
        );
        assert_eq!(p.caption("OPEN THE NEW DOCUMENT"), "Open the new document");
        p.reset();
        // Heavy regional accent where Zipformer has zero exact-word matches
        // with Whisper/Parakeet still adopts the accurate offline revision.
        p.correct("LOOK AT DE BAR CON", "Look at the back one");
        assert_eq!(
            p.caption("LOOK AT DE BAR CON PLEASE"),
            "Look at the back one please"
        );
        assert_eq!(p.caption("SOMETHING COMPLETELY NEW"), "Something completely new");
        p.reset();
        assert_eq!(
            p.caption("OPEN THE WRONG FOLDER AND SAVE"),
            "Open the wrong folder and save"
        );
    }
    #[test]
    fn late_correction_cannot_change_the_following_utterance() {
        let mut p = Preview::default();
        let (send, rx) = mpsc::sync_channel(1);
        p.pending = Some(rx);
        p.reset();
        assert!(
            send.send(Revision {
                text: "An older turn".into(),
                rolling: false,
                paused: true,
                elapsed: Duration::ZERO
            })
            .is_err()
        );
        assert_eq!(
            p.update("NEW TURN", &[], 16000, 0, None).as_deref(),
            Some("New turn")
        );
    }
    #[test]
    fn rolling_captions_need_overlap_and_never_duplicate_it() {
        assert_eq!(
            join_window("Keep the first set of notes", "rst set of notes and this").as_deref(),
            Some("Keep the first set of notes and this")
        );
        assert!(join_window("No matches in this", "Totally different set of words").is_none());
    }
}
