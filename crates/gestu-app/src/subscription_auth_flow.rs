//! Experimental Subscription Sign-In desktop runtime flow:
//! - RFC 8252 loopback HTTP callback listener (`127.0.0.1:0`) for OpenAI "Sign in with ChatGPT"
//!   OAuth 2.0 + PKCE (`S256`), with constant-time `state` validation and 5-minute timeout.
//! - Non-blocking official CLI status probing (`claude`, `codex`, `gemini`) and interactive
//!   terminal login launcher.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use gestu_llm::subscription_auth::{
    OPENAI_SIWC_DEFAULT_MODEL, OPENAI_SIWC_INSTANCE_ID, OPENAI_SIWC_TOKEN_URL,
    SubscriptionCliPreset, SubscriptionCliStatus, build_openai_siwc_authorize_url,
    ensure_subscription_instance_configured, exchange_openai_siwc_code, generate_pkce_pair,
    generate_random_token, load_openai_siwc_session, openai_siwc_host_id,
    probe_subscription_clis, refresh_openai_siwc_token, resolve_cli_binary,
    save_openai_siwc_session, set_experimental_subscription_auth_enabled, sign_out_openai_siwc,
    subscription_cli_preset,
};
use gestu_storage::settings::AppSettings;
use reqwest::Client;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tracing::{info, warn};

use crate::state::{AppController, UiNotification};
use crate::turn_runtime::{lock_recover, write_recover};

impl AppController {
    pub fn set_experimental_subscription_auth_enabled(&self, enabled: bool) {
        set_experimental_subscription_auth_enabled(&self.settings, enabled);
        if !enabled {
            self.exp_auth.cancel_siwc();
            let cur = self.settings.current_service_id();
            if gestu_llm::subscription_auth::subscription_instance_display_name(&cur).is_some() {
                if let Some(fallback) = self
                    .settings
                    .configured_service_instances()
                    .into_iter()
                    .find(|i| {
                        gestu_llm::subscription_auth::subscription_instance_display_name(
                            &i.instance_id,
                        )
                        .is_none()
                    })
                {
                    self.settings.set_current_service_id(&fallback.instance_id);
                }
            }
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn start_openai_siwc_signin(self: &Arc<Self>) {
        set_experimental_subscription_auth_enabled(&self.settings, true);
        let auth_state = self.exp_auth.clone();
        let settings = self.settings.clone();
        let client = self.engine.http_client().clone();
        let ui_tx = self.ui_tx.clone();
        self.runtime.spawn(async move {
            run_openai_siwc_signin_flow(auth_state, settings, client, ui_tx).await;
        });
    }

    pub fn cancel_openai_siwc_signin(&self) {
        self.exp_auth.cancel_siwc();
        let _ = self.ui_tx.send(UiNotification::StatusMessage(
            "Cancelled ChatGPT sign-in.".into(),
        ));
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn refresh_openai_siwc_now(self: &Arc<Self>) {
        let auth_state = self.exp_auth.clone();
        let settings = self.settings.clone();
        let client = self.engine.http_client().clone();
        let ui_tx = self.ui_tx.clone();
        self.runtime.spawn(async move {
            run_openai_siwc_refresh_now(auth_state, settings, client, ui_tx).await;
        });
    }

    pub fn sign_out_openai_siwc(&self) {
        clear_openai_siwc_session(&self.exp_auth, &self.settings, &self.ui_tx);
    }

    pub fn enable_subscription_cli_preset(&self, preset_id: &str, make_active: bool) {
        let Some(preset) = subscription_cli_preset(preset_id) else {
            return;
        };
        set_experimental_subscription_auth_enabled(&self.settings, true);
        ensure_subscription_instance_configured(
            &self.settings,
            preset.instance_id,
            "cli-agent",
            preset.default_model,
            Some(preset.command_template),
            make_active,
        );
        let msg = if make_active {
            format!("{} added and activated for Chat.", preset.display_name)
        } else {
            format!("{} added to your model picker.", preset.display_name)
        };
        let _ = self.ui_tx.send(UiNotification::StatusMessage(msg));
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn disable_subscription_cli_preset(&self, preset_id: &str) {
        let Some(preset) = subscription_cli_preset(preset_id) else {
            return;
        };
        gestu_llm::subscription_auth::remove_subscription_instance(
            &self.settings,
            preset.instance_id,
        );
        let _ = self.ui_tx.send(UiNotification::StatusMessage(format!(
            "Removed {} from configured models.",
            preset.display_name
        )));
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn launch_subscription_cli_login(&self, preset_id: &str) {
        match launch_cli_login_terminal(preset_id) {
            Ok(msg) => {
                let _ = self.ui_tx.send(UiNotification::StatusMessage(msg));
            }
            Err(err) => {
                let _ = self.ui_tx.send(UiNotification::StatusMessage(err));
            }
        }
        let _ = self.ui_tx.send(UiNotification::Refresh);
    }

    pub fn probe_subscription_clis_async(&self) {
        spawn_cli_probe(self.exp_auth.clone(), &self.runtime, self.ui_tx.clone());
    }
}

const CALLBACK_PATH: &str = "/auth/openai/callback";
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_HTTP_REQUEST_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SiwcFlowStatus {
    #[default]
    Idle,
    WaitingForBrowser {
        port: u16,
    },
    Exchanging,
    Refreshing,
    LastError(String),
    LastSuccess(String),
}

#[derive(Default)]
pub struct ExperimentalAuthState {
    pub siwc_status: RwLock<SiwcFlowStatus>,
    pub siwc_cancel: Mutex<Option<watch::Sender<bool>>>,
    pub cli_statuses: RwLock<Option<Vec<SubscriptionCliStatus>>>,
    pub cli_probing: AtomicBool,
}

impl ExperimentalAuthState {
    pub fn cancel_siwc(&self) {
        if let Some(tx) = lock_recover(&self.siwc_cancel).take() {
            let _ = tx.send(true);
        }
        *write_recover(&self.siwc_status) = SiwcFlowStatus::Idle;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackCallbackResult {
    pub code: String,
    pub callback_client_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CallbackParse {
    Ignore,
    Ready(LoopbackCallbackResult),
    Failed(String),
}

fn parse_oauth_callback_request(raw: &str, expected_state: &str) -> CallbackParse {
    let first_line = raw.lines().next().unwrap_or("").trim();
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if !method.eq_ignore_ascii_case("GET") || target.is_empty() {
        return CallbackParse::Ignore;
    }
    let Ok(parsed) = url::Url::parse(&format!("http://127.0.0.1{target}")) else {
        return CallbackParse::Ignore;
    };
    if parsed.path() != CALLBACK_PATH {
        return CallbackParse::Ignore;
    }

    let mut code: Option<String> = None;
    let mut state: Option<String> = None;
    let mut callback_client_id: Option<String> = None;
    let mut error: Option<String> = None;
    let mut error_description: Option<String> = None;

    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" if !v.trim().is_empty() => code = Some(v.into_owned()),
            "state" if !v.trim().is_empty() => state = Some(v.into_owned()),
            "client_id" if !v.trim().is_empty() => callback_client_id = Some(v.into_owned()),
            "error" if !v.trim().is_empty() => error = Some(v.into_owned()),
            "error_description" if !v.trim().is_empty() => {
                error_description = Some(v.into_owned())
            }
            _ => {}
        }
    }

    if let Some(err) = error {
        let detail = error_description
            .filter(|d| !d.trim().is_empty())
            .map(|d| format!("{err}: {d}"))
            .unwrap_or(err);
        return CallbackParse::Failed(format!("OpenAI sign-in cancelled or denied ({detail})."));
    }

    let Some(got_state) = state else {
        return CallbackParse::Failed("OAuth callback missing state parameter.".into());
    };
    if !gestu_win::single_instance::constant_time_eq(
        got_state.as_bytes(),
        expected_state.as_bytes(),
    ) {
        return CallbackParse::Failed(
            "OAuth state mismatch — sign-in aborted for security.".into(),
        );
    }

    let Some(code) = code else {
        return CallbackParse::Failed("OAuth callback did not include an authorization code.".into());
    };

    CallbackParse::Ready(LoopbackCallbackResult {
        code,
        callback_client_id,
    })
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn build_callback_html_response(status_line: &str, title: &str, body: &str, ok: bool) -> String {
    let accent = if ok { "#52d198" } else { "#f27878" };
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;\
         background:#10131a;color:#e8ecf4;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;}}\
         .card{{max-width:460px;padding:28px 32px;border-radius:14px;background:#181c26;\
         border:1px solid #2b3242;box-shadow:0 12px 36px rgba(0,0,0,.45);}}\
         h1{{margin:0 0 10px;font-size:19px;color:{accent};}}p{{margin:0;line-height:1.55;color:#b8c0d4;font-size:14px;}}</style>\
         </head><body><div class=\"card\"><h1>{title}</h1><p>{body}</p></div></body></html>",
        title = escape_html(title),
        body = escape_html(body),
        accent = accent,
    );
    format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
        html.len(),
        html
    )
}

async fn await_loopback_callback(
    listener: TcpListener,
    expected_state: &str,
    mut cancel_rx: watch::Receiver<bool>,
    timeout: Duration,
) -> Result<LoopbackCallbackResult, String> {
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);

    loop {
        let accepted = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Err("Sign-in cancelled.".into());
                }
                continue;
            }
            _ = &mut deadline => {
                return Err("Sign-in timed out after 5 minutes waiting for browser callback.".into());
            }
            res = listener.accept() => res,
        };

        let (mut sock, _) = match accepted {
            Ok(pair) => pair,
            Err(e) => return Err(format!("Local OAuth listener error: {e}")),
        };

        let mut buf = vec![0u8; MAX_HTTP_REQUEST_BYTES];
        let n = match tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => continue,
        };
        let raw = String::from_utf8_lossy(&buf[..n]);

        match parse_oauth_callback_request(&raw, expected_state) {
            CallbackParse::Ignore => {
                let not_found =
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(not_found.as_bytes()).await;
                let _ = sock.shutdown().await;
            }
            CallbackParse::Ready(res) => {
                let resp = build_callback_html_response(
                    "200 OK",
                    "Signed in to Gestu Desktop",
                    "Your ChatGPT subscription sign-in succeeded. You can close this browser tab and return to Gestu Desktop.",
                    true,
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
                return Ok(res);
            }
            CallbackParse::Failed(msg) => {
                let resp = build_callback_html_response(
                    "400 Bad Request",
                    "Sign-in did not complete",
                    &msg,
                    false,
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
                return Err(msg);
            }
        }
    }
}

/// Runs the full OpenAI "Sign in with ChatGPT" loopback OAuth PKCE flow asynchronously.
pub async fn run_openai_siwc_signin_flow(
    auth_state: Arc<ExperimentalAuthState>,
    settings: AppSettings,
    client: Client,
    ui_tx: mpsc::UnboundedSender<UiNotification>,
) {
    if settings.total_privacy_mode() {
        let msg = "Total Privacy Mode is enabled — disable it before signing in to OpenAI.".to_string();
        *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::LastError(msg.clone());
        let _ = ui_tx.send(UiNotification::StatusMessage(msg));
        let _ = ui_tx.send(UiNotification::Refresh);
        return;
    }

    // Cancel any previous in-flight flow cleanly.
    auth_state.cancel_siwc();

    let listener = match TcpListener::bind("127.0.0.1:0").await {
        Ok(l) => l,
        Err(e) => {
            let msg = format!("Could not open local loopback callback listener: {e}");
            *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::LastError(msg.clone());
            let _ = ui_tx.send(UiNotification::StatusMessage(msg));
            let _ = ui_tx.send(UiNotification::Refresh);
            return;
        }
    };
    let port = match listener.local_addr() {
        Ok(addr) => addr.port(),
        Err(e) => {
            let msg = format!("Could not resolve loopback callback port: {e}");
            *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::LastError(msg.clone());
            let _ = ui_tx.send(UiNotification::Refresh);
            return;
        }
    };

    let (cancel_tx, cancel_rx) = watch::channel(false);
    *lock_recover(&auth_state.siwc_cancel) = Some(cancel_tx);
    *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::WaitingForBrowser { port };

    let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let (code_verifier, code_challenge) = generate_pkce_pair();
    let state_token = generate_random_token(32);
    let nonce = generate_random_token(32);
    let host_id = openai_siwc_host_id(&settings);
    let authorize_url = build_openai_siwc_authorize_url(
        &settings,
        &redirect_uri,
        &code_challenge,
        &state_token,
        &nonce,
    );

    info!(port, "Starting OpenAI SIWC loopback OAuth sign-in");
    let _ = ui_tx.send(UiNotification::OpenUrl(authorize_url));
    let _ = ui_tx.send(UiNotification::StatusMessage(format!(
        "Browser opened for ChatGPT sign-in (waiting on 127.0.0.1:{port})..."
    )));
    let _ = ui_tx.send(UiNotification::Refresh);

    let cb_res = await_loopback_callback(listener, &state_token, cancel_rx, CALLBACK_TIMEOUT).await;
    *lock_recover(&auth_state.siwc_cancel) = None;

    let cb = match cb_res {
        Ok(cb) => cb,
        Err(err) => {
            warn!(error = %err, "OpenAI SIWC loopback callback did not succeed");
            *write_recover(&auth_state.siwc_status) = if err == "Sign-in cancelled." {
                SiwcFlowStatus::Idle
            } else {
                SiwcFlowStatus::LastError(err.clone())
            };
            let _ = ui_tx.send(UiNotification::StatusMessage(err));
            let _ = ui_tx.send(UiNotification::Refresh);
            return;
        }
    };

    *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::Exchanging;
    let _ = ui_tx.send(UiNotification::Refresh);

    let fallback_cid = cb.callback_client_id.or_else(|| {
        load_openai_siwc_session(&settings)
            .map(|s| s.client_id)
            .filter(|id| !id.trim().is_empty())
    });

    match exchange_openai_siwc_code(
        &client,
        OPENAI_SIWC_TOKEN_URL,
        &cb.code,
        fallback_cid.as_deref(),
        &redirect_uri,
        &code_verifier,
        &host_id,
    )
    .await
    {
        Ok(session) => {
            let ident = session.display_identity();
            save_openai_siwc_session(&settings, &session);
            set_experimental_subscription_auth_enabled(&settings, true);
            ensure_subscription_instance_configured(
                &settings,
                OPENAI_SIWC_INSTANCE_ID,
                "openai",
                OPENAI_SIWC_DEFAULT_MODEL,
                None,
                true,
            );
            let msg = format!("Signed in with ChatGPT as {ident}");
            info!(identity = %ident, "OpenAI SIWC sign-in succeeded");
            *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::LastSuccess(msg.clone());
            let _ = ui_tx.send(UiNotification::WindowActivate);
            let _ = ui_tx.send(UiNotification::StatusMessage(msg));
            let _ = ui_tx.send(UiNotification::Refresh);
        }
        Err(err) => {
            warn!(error = %err, "OpenAI SIWC token exchange failed");
            *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::LastError(err.clone());
            let _ = ui_tx.send(UiNotification::WindowActivate);
            let _ = ui_tx.send(UiNotification::StatusMessage(err));
            let _ = ui_tx.send(UiNotification::Refresh);
        }
    }
}

/// Refreshes the stored OpenAI SIWC token on demand from Settings -> Developer & Diagnostics.
pub async fn run_openai_siwc_refresh_now(
    auth_state: Arc<ExperimentalAuthState>,
    settings: AppSettings,
    client: Client,
    ui_tx: mpsc::UnboundedSender<UiNotification>,
) {
    if settings.total_privacy_mode() {
        let msg = "Total Privacy Mode blocks token refresh.".to_string();
        *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::LastError(msg.clone());
        let _ = ui_tx.send(UiNotification::StatusMessage(msg));
        let _ = ui_tx.send(UiNotification::Refresh);
        return;
    }
    let Some(existing) = load_openai_siwc_session(&settings) else {
        *write_recover(&auth_state.siwc_status) =
            SiwcFlowStatus::LastError("Not signed in with ChatGPT.".into());
        let _ = ui_tx.send(UiNotification::Refresh);
        return;
    };

    *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::Refreshing;
    let _ = ui_tx.send(UiNotification::Refresh);

    match refresh_openai_siwc_token(&client, OPENAI_SIWC_TOKEN_URL, &existing).await {
        Ok(fresh) => {
            let ident = fresh.display_identity();
            save_openai_siwc_session(&settings, &fresh);
            let msg = format!("Refreshed ChatGPT session for {ident}");
            *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::LastSuccess(msg.clone());
            let _ = ui_tx.send(UiNotification::StatusMessage(msg));
            let _ = ui_tx.send(UiNotification::Refresh);
        }
        Err(err) => {
            *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::LastError(err.clone());
            let _ = ui_tx.send(UiNotification::StatusMessage(err));
            let _ = ui_tx.send(UiNotification::Refresh);
        }
    }
}

/// Clears the stored OpenAI SIWC session and removes its configured model instance.
pub fn clear_openai_siwc_session(
    auth_state: &ExperimentalAuthState,
    settings: &AppSettings,
    ui_tx: &mpsc::UnboundedSender<UiNotification>,
) {
    auth_state.cancel_siwc();
    sign_out_openai_siwc(settings);
    *write_recover(&auth_state.siwc_status) = SiwcFlowStatus::Idle;
    let _ = ui_tx.send(UiNotification::StatusMessage(
        "Signed out of ChatGPT subscription session.".into(),
    ));
    let _ = ui_tx.send(UiNotification::Refresh);
}

/// Spawns a background probe of official subscription CLIs (`claude`, `codex`, `gemini`) so the
/// Settings UI never touches PATH/filesystem synchronously during paint.
pub fn spawn_cli_probe(
    auth_state: Arc<ExperimentalAuthState>,
    runtime: &tokio::runtime::Runtime,
    ui_tx: mpsc::UnboundedSender<UiNotification>,
) {
    if auth_state.cli_probing.swap(true, Ordering::AcqRel) {
        return;
    }
    runtime.spawn_blocking(move || {
        let statuses = probe_subscription_clis();
        *write_recover(&auth_state.cli_statuses) = Some(statuses);
        auth_state.cli_probing.store(false, Ordering::Release);
        let _ = ui_tx.send(UiNotification::Refresh);
    });
}

/// Launches a visible interactive Windows console running the official CLI's own login command
/// (e.g. `claude login`, `codex login`, or `gemini`) — or prints install guidance if missing.
pub fn launch_cli_login_terminal(preset_id: &str) -> Result<String, String> {
    let preset: &SubscriptionCliPreset = subscription_cli_preset(preset_id)
        .ok_or_else(|| format!("Unknown CLI preset: {preset_id}"))?;
    let installed = resolve_cli_binary(preset.binary);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

        let cmd_str = if installed.is_some() {
            format!(
                "title {} Sign-In && echo Running official CLI: {} && {}",
                preset.display_name, preset.login_command, preset.login_command
            )
        } else {
            format!(
                "title Install {} && echo {} is not on PATH yet. && echo Install it with: && echo   {} && echo. && echo After installing, run: {} && echo.",
                preset.display_name,
                preset.display_name,
                preset.install_hint,
                preset.login_command
            )
        };
        std::process::Command::new("cmd.exe")
            .args(["/K", &cmd_str])
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map_err(|e| format!("Failed opening login terminal: {e}"))?;

        if installed.is_some() {
            Ok(format!("Opened terminal running `{}`.", preset.login_command))
        } else {
            Ok(format!(
                "{} is not installed yet — opened terminal with install command.",
                preset.display_name
            ))
        }
    }
    #[cfg(not(windows))]
    {
        let _ = installed;
        Ok(format!(
            "Run `{}` in your terminal to sign in to {}.",
            preset.login_command, preset.display_name
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_callback_ignores_favicon_and_rejects_bad_state() {
        assert_eq!(
            parse_oauth_callback_request("GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", "st1"),
            CallbackParse::Ignore
        );

        let ok_req = "GET /auth/openai/callback?code=abc123&state=st1&client_id=oaiapp_42 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        assert_eq!(
            parse_oauth_callback_request(ok_req, "st1"),
            CallbackParse::Ready(LoopbackCallbackResult {
                code: "abc123".into(),
                callback_client_id: Some("oaiapp_42".into()),
            })
        );

        match parse_oauth_callback_request(ok_req, "wrong_state") {
            CallbackParse::Failed(msg) => assert!(msg.contains("state mismatch")),
            other => panic!("expected Failed, got {other:?}"),
        }

        let err_req = "GET /auth/openai/callback?error=access_denied&error_description=User+cancelled HTTP/1.1\r\n\r\n";
        match parse_oauth_callback_request(err_req, "st1") {
            CallbackParse::Failed(msg) => {
                assert!(msg.contains("access_denied"));
                assert!(msg.contains("User cancelled"));
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn loopback_listener_ignores_favicon_and_completes_callback() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (_cancel_tx, cancel_rx) = watch::channel(false);

        let server = tokio::spawn(async move {
            await_loopback_callback(listener, "expected_state_xyz", cancel_rx, Duration::from_secs(5))
                .await
        });

        // 1. Browser fetches /favicon.ico first — server must return 404 and keep waiting
        {
            let mut s1 = tokio::net::TcpStream::connect(addr).await.unwrap();
            s1.write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                .await
                .unwrap();
            let mut resp = String::new();
            s1.read_to_string(&mut resp).await.unwrap();
            assert!(resp.starts_with("HTTP/1.1 404"));
        }

        // 2. Actual OAuth redirect lands
        {
            let mut s2 = tokio::net::TcpStream::connect(addr).await.unwrap();
            s2.write_all(
                b"GET /auth/openai/callback?code=live_code_9&state=expected_state_xyz&client_id=oaiapp_live HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .await
            .unwrap();
            let mut resp = String::new();
            s2.read_to_string(&mut resp).await.unwrap();
            assert!(resp.starts_with("HTTP/1.1 200 OK"));
            assert!(resp.contains("Signed in to Gestu Desktop"));
        }

        let cb = server.await.unwrap().expect("callback succeeded");
        assert_eq!(cb.code, "live_code_9");
        assert_eq!(cb.callback_client_id.as_deref(), Some("oaiapp_live"));
    }
}
