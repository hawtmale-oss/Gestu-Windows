//! Opt-in local fixtures. Run one engine per test process, with one test thread.
use crate::browser_pane::{self, DesktopBrowserDriver};
use gestu_crypto::InMemorySettings;
use gestu_storage::settings::AppSettings;
use gestu_tools::browser::{BrowserDriver, BrowserPointerAction, BrowserScreenshotRegion};
use std::{
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
struct Browser(Child);
impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "disposable local browser test"]
async fn local_control_benchmark() {
    let engine = std::env::var("GESTU_BENCH_ENGINE").unwrap_or_else(|_| "chrome".into());
    let dir = std::env::temp_dir().join(format!("gestu-bench-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let settings = AppSettings::new(Arc::new(InMemorySettings::new()));
    let mut process = None;
    let driver: Arc<dyn BrowserDriver> = if engine == "webview2" {
        browser_pane::set_data_dir(dir.clone());
        let d = DesktopBrowserDriver::new(settings, dir.clone());
        let d = Arc::new(d);
        d.navigate("about:blank", 150).await.unwrap();
        d
    } else {
        let exe = if engine == "edge" {
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
        } else {
            r"C:\Program Files\Google\Chrome\Application\chrome.exe"
        };
        let child = Command::new(exe)
            .args([
                if std::env::var_os("GESTU_BENCH_VISIBLE").is_some() {
                    "--new-window"
                } else {
                    "--headless=new"
                },
                "--window-size=1200,850",
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--disable-sync",
            ])
            .arg(format!("--user-data-dir={}", dir.display()))
            .arg("about:blank")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        process = Some(Browser(child));
        let portfile = dir.join("DevToolsActivePort");
        for _ in 0..150 {
            if portfile.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let port = std::fs::read_to_string(portfile)
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        settings.set_browser_engine("chrome_cdp");
        settings.set_chrome_auto_launch(false);
        settings.set_chrome_debug_port(port);
        Arc::new(DesktopBrowserDriver::new(settings, dir.clone()))
    };
    let setup=driver.eval_js(r#"
      if(location.href!=="about:blank")throw new Error("Expected an isolated blank page");
      document.body.innerHTML='<button id="hit" style="position:absolute;width:28px;height:24px;padding:0;background:#00fa00;border:0"></button><div style="height:2500px"></div>';
      window.hits=0;window.misses=0;
      document.onclick=e=>{if(e.target.id==='hit')window.hits++;else window.misses++};
      return [innerWidth,innerHeight,devicePixelRatio];
    "#.into()).await.unwrap();
    println!("viewport {setup}");
    for i in 0..=20 {
        let x = 230 + (i * 47) % 145;
        let y = 116 + (i * 37) % 82;
        let sy = if i % 2 == 0 { 0 } else { 128 };
        let state=driver.eval_js(format!("window.scrollTo(0,{sy});var b=document.getElementById('hit');b.style.left='{}px';b.style.top='{}px';window.hits=window.misses=0;return [innerWidth,innerHeight];",x-14,y+sy-12)).await.unwrap();
        assert!(
            state["result"][0].as_i64().unwrap() > x + 60
                && state["result"][1].as_i64().unwrap() > y + 40,
            "{state}"
        );
        for kind in ["overview", "crop"] {
            let region = if kind == "crop" {
                Some(BrowserScreenshotRegion {
                    x: (x - 50) as f64,
                    y: (y - 20) as f64,
                    width: 100.,
                    height: 40.,
                    centered: false,
                    coord_space: "viewport".into(),
                    zoom: 3.,
                })
            } else {
                None
            };
            let start = Instant::now();
            let v = driver
                .screenshot_with_options(dir.clone(), region, false)
                .await
                .unwrap();
            let capture = start.elapsed().as_micros();
            let path = v["path"].as_str().unwrap();
            let rgb = image::open(path).unwrap().to_rgb8();
            let _ = std::fs::remove_file(path);
            let (px, py) = if kind == "crop" {
                (rgb.width() / 2, rgb.height() / 2)
            } else {
                (
                    (x as f64 * rgb.width() as f64 / state["result"][0].as_f64().unwrap()).round()
                        as u32,
                    (y as f64 * rgb.height() as f64 / state["result"][1].as_f64().unwrap()).round()
                        as u32,
                )
            };
            let color = rgb.get_pixel(px, py).0;
            let green = color[1] > 175 && color[0] < 90 && color[2] < 90;
            let start = Instant::now();
            let action = driver
                .click_at(BrowserPointerAction {
                    x: px as f64,
                    y: py as f64,
                    end_x: None,
                    end_y: None,
                    coord_space: "screenshot".into(),
                    button: "left".into(),
                    double: false,
                    hover_only: false,
                })
                .await
                .unwrap();
            let clicked = start.elapsed().as_micros();
            let result = driver
                .eval_js(
                    "var a=[window.hits,window.misses];window.hits=window.misses=0;return a;"
                        .into(),
                )
                .await
                .unwrap();
            let hit = result["result"][0] == 1 && result["result"][1] == 0;
            if i == 1 {
                println!("sample {kind} {v} {result} {action}");
            }
            if i != 0 {
                println!(
                    "BENCH {engine} {kind} {i} {capture} {clicked} {} {} {} {}",
                    u8::from(green),
                    u8::from(hit),
                    rgb.width(),
                    rgb.height()
                );
            }
            if std::env::var_os("GESTU_REQUIRE_CORRECT").is_some() {
                assert!(green && hit, "{engine} {kind} {v} {result}");
            }
        }
    }
    // Exercise the same indexed, selector and text paths as a real agent.
    driver.eval_js(r#"
        document.body.innerHTML='<button id="green" style="width:160px;height:60px">Green 147</button>';
        window.log=[];
        for (const k of ['pointermove','pointerdown','click']) document.getElementById('green').addEventListener(k,()=>window.log.push(k));
        return true;
    "#.into()).await.unwrap();
    for target in [
        (Some(1), None, None),
        (None, Some("#green".to_string()), None),
        (None, None, Some("Green 147".to_string())),
    ] {
        driver.snapshot(500, 10, None, false).await.unwrap();
        driver
            .eval_js("window.log=[];return true;".into())
            .await
            .unwrap();
        let (idx, sel, txt) = target;
        let hovered = driver.hover(idx, sel.clone(), txt.clone()).await.unwrap();
        assert_eq!(hovered["hovered"], true);
        let after = driver.eval_js("return window.log;".into()).await.unwrap();
        let events = after["result"].as_array().unwrap();
        assert!(events.iter().all(|e| e == "pointermove"), "{after}");
        if idx.is_some() {
            assert!(!events.is_empty(), "{engine} {after}");
        }
        let click = driver.click(idx, sel, txt).await.unwrap();
        assert_eq!(click["success"], true, "{click}");
        let result = driver
            .eval_js("return window.log.filter(e=>e==='click').length;".into())
            .await
            .unwrap();
        assert_eq!(result["result"], 1, "{engine} {result}");
    }
    println!("Verified one click per hover/click pair for {engine}");
    drop(process);
}
