//! Explicit local benchmark. No desktop input. Temporary captures are deleted immediately.
use super::*;
#[tokio::test]
#[ignore = "reads the current display"]
async fn desktop_control_benchmark() {
    use gestu_crypto::InMemorySettings;
    use gestu_storage::settings::AppSettings;
    let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
    let dir = std::env::temp_dir().join(format!("gestu-bench-{}", uuid::Uuid::new_v4()));
    let ctx = crate::tests::test_context(settings, dir.clone());
    for i in 0..=20 {
        for (kind, args) in [
            ("overview", json!({})),
            (
                "crop",
                json!({"x":10,"y":10,"width":320,"height":180,"zoom":2,"grid_overlay":false}),
            ),
        ] {
            let start = std::time::Instant::now();
            let v = DesktopScreenshotTool.execute(args, &ctx).await;
            let elapsed = start.elapsed().as_micros();
            if let Some(path) = v["path"].as_str() {
                std::fs::remove_file(path).unwrap();
            } else {
                panic!("Capture failed: {}", v["error"])
            }
            if i != 0 {
                println!(
                    "BENCH desktop {kind} {i} {elapsed} 0 0 0 {} {}",
                    v["width"], v["height"]
                );
            }
        }
    }
    let _ = std::fs::remove_dir(dir.join("screenshots"));
    let _ = std::fs::remove_dir(dir);
}

#[tokio::test]
#[ignore = "reads the current display"]
async fn mapping_control_benchmark() {
    let settings =
        gestu_storage::settings::AppSettings::new(Arc::new(gestu_crypto::InMemorySettings::new()));
    let dir = std::env::temp_dir().join(format!("gestu-bench-{}", uuid::Uuid::new_v4()));
    let ctx = crate::tests::test_context(settings.clone(), dir.clone());
    for mode in ["eco", "compact", "hd", "crop"] {
        settings.set_vision_screenshot_mode(mode);
        let crop = mode == "crop";
        let args = if crop {
            json!({"x":200,"y":90,"width":320,"height":180,"zoom":3,"grid_overlay":false})
        } else {
            json!({})
        };
        let v = DesktopScreenshotTool.execute(args, &ctx).await;
        std::fs::remove_file(v["path"].as_str().unwrap()).unwrap();
        let (iw, ih) = (
            v["width"].as_i64().unwrap() as i32,
            v["height"].as_i64().unwrap() as i32,
        );
        let (x, y, w, h) = if crop {
            (200, 90, 320, 180)
        } else {
            (0, 0, unsafe { GetSystemMetrics(SM_CXSCREEN) }, unsafe {
                GetSystemMetrics(SM_CYSCREEN)
            })
        };
        let mut correct = 0;
        let mut worst = 0.;
        for row in 1..=5 {
            for col in 1..=5 {
                let (u, v) = (col * iw / 6, row * ih / 6);
                let (left, top) = mapped_pixel(u, v);
                let error = (left as f64 - x as f64 - u as f64 * w as f64 / iw as f64)
                    .hypot(top as f64 - y as f64 - v as f64 * h as f64 / ih as f64);
                if error <= 1.5 {
                    correct += 1;
                }
                worst = f64::max(worst, error);
            }
        }
        println!("MAP {mode} {correct} {worst:.2} {iw} {ih} {w} {h}");
    }
    println!(
        "PARSE {}",
        ["ctrl+f", "ctrl+shift+f", "ctrl+s", "f1", "f12"]
            .iter()
            .filter(|s| parse_combo(s).is_some())
            .count()
    );
    let _ = std::fs::remove_dir(dir.join("screenshots"));
    let _ = std::fs::remove_dir(dir);
}

fn mapped_pixel(u: i32, v: i32) -> (i32, i32) {
    let f = crate::control::Frame::latest("desktop", &capture::stamp()).unwrap();
    input::point(
        &json!({"coord_space":"screenshot","x":u,"y":v}),
        "x",
        "y",
        Some(&f),
    )
    .unwrap()
}

#[tokio::test]
#[ignore = "read-only live capture for 1 second in memory"]
async fn local_observation_smoke() {
    let settings =
        gestu_storage::settings::AppSettings::new(Arc::new(gestu_crypto::InMemorySettings::new()));
    settings.set_live_observation(true);
    let dir = std::env::temp_dir().join(format!("gestu-bench-{}", uuid::Uuid::new_v4()));
    let ctx = crate::tests::test_context(settings, dir.clone());
    let turn = gestu_llm::control::Session::new(None, None);
    let lease = turn.lease();
    gestu_llm::control::TURN
        .scope(turn, async {
            for _ in 0..4 {
                let args = json!({});
                let v = crate::control::scope(
                    &ctx,
                    &args,
                    DesktopScreenshotTool.execute(args.clone(), &ctx),
                )
                .await;
                assert!(v["success"] == true, "{}", v["error"]);
                println!("LIVE {} {} {}", v["backend"], v["width"], v["height"]);
                let id = v["path"].as_str().unwrap();
                assert!(id.starts_with("gestu-frame:"));
                assert!(gestu_llm::control::TURN.with(|s| s.read(id).unwrap().len()) > 100);
                tokio::time::sleep(std::time::Duration::from_millis(230)).await;
            }
        })
        .await;
    assert!(!lease.valid());
    assert!(!dir.join("screenshots").exists());
}

#[test]
fn window_label_route_uses_the_real_tool_contract() {
    use gestu_llm::direct::{DirectTurn, Route};
    let mut schemas = vec![DesktopUiTreeTool.schema(), DesktopClickTool.schema()];
    let plan = DirectTurn {
        route: Route::Window,
        acknowledgement: "Done.".into(),
    };
    assert!(plan.reduce(&mut schemas));
    assert_eq!(schemas.len(), 1);
    assert_eq!(schemas[0].name, "desktop_click");
    let props = &schemas[0].parameters["properties"];
    assert!(props["target"].is_object() && props["window_title"].is_object());
}
