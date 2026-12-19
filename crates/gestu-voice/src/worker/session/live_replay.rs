//! Opt-in microphone pipeline check using synthetic speech. No input/output devices.
use super::*;
use std::cell::Cell;

#[test]
#[ignore = "requires GESTU_TEST_PACK and an installed recognizer"]
fn preview_and_final() {
    let root = std::path::PathBuf::from(std::env::var_os("GESTU_TEST_PACK").unwrap());
    let voice = super::super::jenny(&root).unwrap();
    let opts = ListenOptions {
        asr_model_id: std::env::var("GESTU_TEST_ASR").unwrap_or("parakeet-tdt-0.6b-v3".into()),
        pause_timeout_secs: 1.0,
        device_name: None,
    };
    let cases = [
        "Open the desktop ticker and show me the recent conversation.",
        "Keep the original documents and save a copy in the project folder.",
        "I would like to review the spreadsheet before you send it to anyone.",
        "Change the microphone settings but leave the volume alone.",
        "Move the green button to the left and make the window smaller.",
        "Look for the latest invoice and compare the totals with last month.",
        "When I click on the ticker I want to see the history and the directory tree.",
        "Actually I meant the browser window on the second monitor.",
        "Could you check whether the voice agent remembers our conversation?",
        "Please create a separate folder for the pictures and the final report.",
        "Use the second option and do not send anything until I approve it.",
        "The live text is wrong even when the final transcript is right.",
    ];
    let (tx, rx) = mpsc::channel();
    let now = Cell::new(Instant::now());
    let mut partial = String::new();
    let mut finals = 0;
    let mut first = None;
    let mut final_start = None;
    let start = Cell::new(now.get());
    let realtime = std::env::var_os("GESTU_REPLAY_PACED").is_some();
    run_session(
        &root,
        Mode::Listening,
        false,
        &opts,
        rx,
        |accept| {
            for (i, phrase) in cases.iter().enumerate() {
                let make = || {
                    let wave = super::super::generate(&voice, phrase, [1.0, 1.12, 1.22][i % 3])?;
                    let rs =
                        sherpa_onnx::LinearResampler::create(voice.sample_rate(), 16000).unwrap();
                    Ok::<_, String>(rs.resample(&wave, true))
                };
                let wave = if let Some(dir) = std::env::var_os("GESTU_ASR_FIXTURES") {
                    let path = std::path::PathBuf::from(dir).join(format!("speech-{i}.bin"));
                    if path.exists() {
                        std::fs::read(path)
                            .unwrap()
                            .chunks_exact(4)
                            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                            .collect()
                    } else {
                        let wave = make()?;
                        std::fs::write(
                            path,
                            wave.iter()
                                .flat_map(|v| v.to_le_bytes())
                                .collect::<Vec<_>>(),
                        )
                        .unwrap();
                        wave
                    }
                } else {
                    make()?
                };
                let mut samples = vec![0.; 4000];
                samples.extend(wave);
                samples.extend(vec![0.; 32000]);
                let mut noise = 125u32;
                let mut hp = preprocess::HighPassFilter::new(16000, 80.);
                let mut gain = preprocess::StreamingAgc::new();
                if i != 0 {
                    tx.send(ParentCommand::Resume(now.get())).unwrap();
                }
                start.set(now.get());
                let clock = Instant::now();
                for (k, packet) in samples.chunks_mut(320).enumerate() {
                    if i % 2 == 1 {
                        for s in packet.iter_mut() {
                            noise = noise.wrapping_mul(1664525).wrapping_add(1013904223);
                            *s = *s * 0.20 + (noise as f32 / u32::MAX as f32 - 0.5) * 0.002;
                        }
                    }
                    hp.process_in_place(packet);
                    gain.process_in_place(packet);
                    now.set(now.get() + Duration::from_millis(20));
                    if realtime && k > 0 {
                        std::thread::sleep(
                            Duration::from_millis((k as u64) * 20).saturating_sub(clock.elapsed()),
                        );
                    }
                    assert!(!accept(16000, packet, now.get())?);
                }
            }
            Ok(())
        },
        |event| {
            let ms = now.get().duration_since(start.get()).as_millis();
            if let Some(p) = event.strip_prefix("PARTIAL:") {
                first.get_or_insert(ms);
                partial = p.to_owned();
                println!("LIVE|{finals}|{ms}|{p}");
            }
            if event == "PROCESSING" {
                final_start = Some(Instant::now())
            }
            if let Some(text) = event.strip_prefix("FINAL:") {
                println!(
                    "TURN|{}|{}|{}|{}|{}|{}|{}",
                    finals,
                    first.take().unwrap_or_default(),
                    ms,
                    final_start.take().unwrap().elapsed().as_millis(),
                    cases[finals],
                    partial,
                    text
                );
                assert!(!partial.is_empty());
                partial.clear();
                finals += 1;
            }
        },
    )
    .unwrap();
    assert_eq!(finals, cases.len());
}
