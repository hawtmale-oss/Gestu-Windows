//! Bounded device queues. The audio callback never runs an inference.
use crate::preprocess::{HighPassFilter, StreamingAgc};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use sherpa_onnx::LinearResampler;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

type Packet = (Instant, Vec<f32>);

/// Returns the default Windows microphone display name if available.
pub fn default_input_device_name() -> Option<String> {
    cpal::default_host()
        .default_input_device()
        .and_then(|d| d.name().ok())
}

/// Lists available microphone input devices (default device first, deduplicated).
pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    let default_name = host.default_input_device().and_then(|d| d.name().ok());
    let mut out = Vec::new();
    if let Some(ref def) = default_name
        && !def.trim().is_empty()
    {
        out.push(def.clone());
    }
    if let Ok(devices) = host.input_devices() {
        for dev in devices {
            if let Ok(name) = dev.name() {
                let trimmed = name.trim();
                if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                    out.push(trimmed.to_string());
                }
            }
        }
    }
    out
}

fn select_input_device(device_name: Option<&str>) -> Result<Device, String> {
    let host = cpal::default_host();
    if let Some(wanted) = device_name.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(devices) = host.input_devices()
    {
        let mut partial_match = None;
        let wanted_low = wanted.to_ascii_lowercase();
        for dev in devices {
            if let Ok(name) = dev.name() {
                if name.eq_ignore_ascii_case(wanted) {
                    return Ok(dev);
                }
                if partial_match.is_none() && name.to_ascii_lowercase().contains(&wanted_low) {
                    partial_match = Some(dev);
                }
            }
        }
        if let Some(dev) = partial_match {
            return Ok(dev);
        }
    }
    host.default_input_device()
        .ok_or_else(|| "No default microphone. Check Windows microphone access.".into())
}

/// Smart multi-channel mono downmix:
/// - For single-channel mics, returns samples directly.
/// - For stereo / multi-channel USB interfaces or wireless headsets where one channel is
///   silent or phase-inverted, selects the dominant active channel instead of halving SNR
///   or cancelling speech by blindly averaging `(ch0 + ch1) / 2`.
fn downmix_packet<T: SizedSample>(data: &[T], channels: usize, ch_energy: &mut [f32]) -> Vec<f32>
where
    f32: FromSample<T>,
{
    if channels <= 1 {
        return data.iter().map(|v| v.to_sample::<f32>()).collect();
    }
    let frames = data.len() / channels;
    if frames == 0 {
        return Vec::new();
    }
    let mut pkt_sq = [0.0f64; 8];
    let tracked = channels.min(pkt_sq.len());
    let mut cross_01 = 0.0f64;
    for frame in data.chunks_exact(channels) {
        let mut s0 = 0.0f32;
        for (c, sample) in frame.iter().take(tracked).enumerate() {
            let v = sample.to_sample::<f32>();
            pkt_sq[c] += (v as f64) * (v as f64);
            if c == 0 {
                s0 = v;
            } else if c == 1 {
                cross_01 += (s0 as f64) * (v as f64);
            }
        }
    }
    let inv = 1.0 / frames as f64;
    let mut best_ch = 0usize;
    let mut best_rms = 0.0f32;
    let mut second_rms = 0.0f32;
    for c in 0..tracked {
        let cur = (pkt_sq[c] * inv).sqrt() as f32;
        // Fast attack, slow decay EMA so channel choice never chatters mid-word.
        let alpha = if cur > ch_energy[c] { 0.35 } else { 0.04 };
        ch_energy[c] = ch_energy[c] * (1.0 - alpha) + cur * alpha;
        let e = ch_energy[c];
        if e > best_rms {
            second_rms = best_rms;
            best_rms = e;
            best_ch = c;
        } else if e > second_rms {
            second_rms = e;
        }
    }

    let imbalanced = best_rms > 1e-4 && best_rms > second_rms * 2.5;
    let phase_inverted = channels == 2 && cross_01 < -0.15 * (pkt_sq[0] * pkt_sq[1]).sqrt();
    if imbalanced || phase_inverted {
        data.chunks_exact(channels)
            .map(|frame| frame[best_ch].to_sample::<f32>())
            .collect()
    } else {
        let inv_ch = 1.0 / channels as f32;
        data.chunks_exact(channels)
            .map(|frame| frame.iter().map(|v| v.to_sample::<f32>()).sum::<f32>() * inv_ch)
            .collect()
    }
}

fn input<T: SizedSample>(
    device: &Device,
    cfg: &StreamConfig,
    tx: SyncSender<Packet>,
    failed: Arc<AtomicBool>,
) -> Result<Stream, String>
where
    f32: FromSample<T>,
{
    let channels = cfg.channels as usize;
    let device_failure = failed.clone();
    let mut ch_energy = [0.0f32; 8];
    device
        .build_input_stream(
            cfg,
            move |data: &[T], _| {
                let mono = downmix_packet(data, channels, &mut ch_energy);
                if tx.try_send((Instant::now(), mono)).is_err() {
                    failed.store(true, Ordering::Release);
                }
            },
            move |_| device_failure.store(true, Ordering::Release),
            None,
        )
        .map_err(|e| format!("Cannot start microphone: {e}"))
}

pub fn capture(
    accept: impl FnMut(i32, &[f32], Instant) -> Result<bool, String>,
) -> Result<(), String> {
    capture_with_device(None, accept)
}

pub fn capture_with_device(
    device_name: Option<&str>,
    mut accept: impl FnMut(i32, &[f32], Instant) -> Result<bool, String>,
) -> Result<(), String> {
    let device = select_input_device(device_name)?;
    let format = device
        .default_input_config()
        .map_err(|e| format!("Microphone not available: {e}"))?;
    let cfg = format.config();
    let raw_rate = cfg.sample_rate.0 as i32;
    let resampler = if raw_rate != 16_000 {
        LinearResampler::create(raw_rate, 16_000)
    } else {
        None
    };
    let out_rate = if resampler.is_some() {
        16_000
    } else {
        raw_rate
    };
    let mut high_pass = HighPassFilter::new(out_rate, 80.0);
    let mut agc = StreamingAgc::new();
    // Preserve the first packets during cold recognizer startup. At a typical
    // 10 ms / 48 kHz this holds 8 s of mono audio in about 1.5 MiB of RAM.
    let (tx, rx) = mpsc::sync_channel(800);
    let failed = Arc::new(AtomicBool::new(false));
    let stream = match format.sample_format() {
        SampleFormat::F32 => input::<f32>(&device, &cfg, tx, failed.clone()),
        SampleFormat::I16 => input::<i16>(&device, &cfg, tx, failed.clone()),
        SampleFormat::U16 => input::<u16>(&device, &cfg, tx, failed.clone()),
        SampleFormat::I32 => input::<i32>(&device, &cfg, tx, failed.clone()),
        _ => return Err("Unsupported microphone format.".into()),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    loop {
        let (captured, packet) = rx
            .recv_timeout(Duration::from_secs(4))
            .map_err(|_| "The microphone stopped delivering audio.")?;
        if failed.load(Ordering::Acquire) {
            return Err("Microphone input was interrupted. Please try again.".into());
        }
        if !packet.is_empty() {
            let mut conditioned = if let Some(ref rs) = resampler {
                rs.resample(&packet, false)
            } else {
                packet
            };
            if conditioned.is_empty() {
                continue;
            }
            high_pass.process_in_place(&mut conditioned);
            agc.process_in_place(&mut conditioned);
            if accept(out_rate, &conditioned, captured)? {
                return Ok(());
            }
        }
    }
}

fn output<T: SizedSample + FromSample<f32>>(
    device: &Device,
    cfg: &StreamConfig,
    rate: i32,
    rx: Receiver<Vec<f32>>,
    done: SyncSender<Result<(), String>>,
) -> Result<Stream, String> {
    let channels = cfg.channels as usize;
    let step = rate as f64 / cfg.sample_rate.0 as f64;
    let mut buffer = Vec::<f32>::new();
    let mut cursor: f64 = 0.0;
    let failed = done.clone();
    device
        .build_output_stream(
            cfg,
            move |data: &mut [T], _| {
                data.fill(T::from_sample(0.));
                for frame in data.chunks_exact_mut(channels) {
                    if cursor as usize >= buffer.len() {
                        match rx.try_recv() {
                            Ok(next) => {
                                buffer = next;
                                cursor = 0.;
                            }
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => {
                                let _ = done.try_send(Ok(()));
                                break;
                            }
                        }
                    }
                    let i = cursor as usize;
                    let a = buffer[i];
                    let b = *buffer.get(i + 1).unwrap_or(&a);
                    frame.fill(T::from_sample(
                        (a + (b - a) * (cursor.fract() as f32)).clamp(-1., 1.),
                    ));
                    cursor += step;
                }
            },
            move |e| {
                let _ = failed.try_send(Err(e.to_string()));
            },
            None,
        )
        .map_err(|e| e.to_string())
}

pub fn play(
    rate: i32,
    chunks: impl Iterator<Item = Result<Vec<f32>, String>>,
) -> Result<(), String> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("No default speakers.")?;
    let format = device.default_output_config().map_err(|e| e.to_string())?;
    let cfg = format.config();
    let (tx, rx) = mpsc::sync_channel(4);
    let (done, status) = mpsc::sync_channel(1);
    let stream = match format.sample_format() {
        SampleFormat::F32 => output::<f32>(&device, &cfg, rate, rx, done),
        SampleFormat::I16 => output::<i16>(&device, &cfg, rate, rx, done),
        SampleFormat::U16 => output::<u16>(&device, &cfg, rate, rx, done),
        SampleFormat::I32 => output::<i32>(&device, &cfg, rate, rx, done),
        _ => return Err("Unsupported speaker format.".into()),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    for chunk in chunks {
        let mut samples = chunk?;
        let start = Instant::now();
        loop {
            match tx.try_send(samples) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Full(pending)) => samples = pending,
                Err(_) => return Err("Audio device closed.".into()),
            }
            if status.try_recv().is_ok() || start.elapsed() > Duration::from_secs(120) {
                return Err("Audio playback stopped.".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    drop(tx);
    status
        .recv_timeout(Duration::from_secs(180))
        .map_err(|_| "Audio playback timed out.")??;
    // Wait for the device buffer to drain before the app reopens the mic.
    std::thread::sleep(Duration::from_millis(80));
    Ok(())
}
