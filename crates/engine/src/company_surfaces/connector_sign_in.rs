//! Native browser handoff. Company OS owns OAuth state, code exchange and the
//! credential vault; the engine optionally owns a temporary loopback listener.
//! Polling is the awaitable completion seam. No unowned task or token reaches UI.

use super::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

#[path = "connector_callback_page.rs"]
mod callback_page;

const TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub(super) struct ConnectorSignIn {
    sessions: Mutex<HashMap<String, Session>>,
}

struct Session {
    connector: String,
    expected_state: String,
    // A waiting session without a listener uses the server-owned callback.
    listener: Option<Arc<TcpListener>>,
    expires: Instant,
    status: Value,
    polling: bool,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StartParams {
    connector_key: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SessionParams {
    session_id: String,
}

fn route(connector: &str) -> Result<String, String> {
    let connector = validate_executor_namespace(connector)?;
    Ok(format!("connectors/oauth/{}", urlencoding(connector)))
}

async fn post(client: &CompanySurfacesClient, suffix: &str, body: Value) -> Result<Value, String> {
    // Completion's server deadline is 75s (exchange + identity + access probe).
    // Give that joined result five seconds to reach the desktop, still bounded.
    let timeout = Duration::from_secs(if suffix.ends_with("/complete") {
        80
    } else {
        60
    });
    let response = client
        .auth(
            client
                .http
                .post(client.url(suffix))
                .timeout(timeout)
                .json(&body),
        )
        .send()
        .await
        .map_err(
            |_| "Company OS could not confirm sign-in. Refresh Services before trying again.",
        )?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|_| "Company OS sign-in response was interrupted.")?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| "Company OS returned an invalid sign-in response.")?;
    if !status.is_success() {
        return Err(value
            .get("message")
            .and_then(Value::as_str)
            .map(sanitize_public_text)
            .or_else(|| mutation_failure(status, &text))
            .unwrap_or_else(|| "Sign-in could not finish.".into()));
    }
    Ok(value)
}

fn public_setup(value: &Value) -> Value {
    let supported = value.get("supported").and_then(Value::as_bool) == Some(true);
    let mut result = serde_json::json!({
        "status": if supported { "setup_required" } else { "unsupported" },
        "provider": value.get("provider").and_then(Value::as_str).map(sanitize_public_text),
        "message": value.get("message").and_then(Value::as_str).map(sanitize_public_text)
            .unwrap_or_else(|| "Account sign-in needs to be configured on your Company OS server.".into()),
        "setupEnv": value.get("setup_env").and_then(Value::as_array).map(|fields| fields.iter()
            .filter_map(Value::as_str).filter(|field| field.len() <= 100 && field.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
            .take(8).collect::<Vec<_>>()).unwrap_or_default(),
    });
    if let Some(url) = value
        .get("setup_url")
        .and_then(Value::as_str)
        .and_then(|url| reqwest::Url::parse(url).ok())
        .filter(|url| {
            url.scheme() == "https"
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && matches!(
                    url.host_str(),
                    Some(
                        "console.cloud.google.com"
                            | "developers.google.com"
                            | "learn.microsoft.com"
                            | "portal.azure.com"
                            | "docs.github.com"
                            | "api.slack.com"
                            | "docs.slack.dev"
                            | "developers.notion.com"
                            | "docs.stripe.com"
                    )
                )
        })
    {
        result["setupUrl"] = Value::String(url.into());
    }
    result
}

/// The server cannot turn Connect into arbitrary navigation. Authorization is
/// restricted to the setup provider and the validated callback selected below.
fn authorize_url(
    value: &Value,
    redirect: &str,
    expected_provider: &str,
) -> Result<(String, String), String> {
    let raw = value
        .get("authorization_url")
        .and_then(Value::as_str)
        .filter(|raw| raw.len() <= 16384 && !raw.chars().any(char::is_control))
        .ok_or("Sign-in returned no provider approval URL.")?;
    let url = reqwest::Url::parse(raw).map_err(|_| "Invalid provider approval URL.")?;
    let provider = value
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let approved = match provider {
        "google" => {
            url.host_str() == Some("accounts.google.com") && url.path() == "/o/oauth2/v2/auth"
        }
        "microsoft" | "microsoft_graph" => {
            url.host_str() == Some("login.microsoftonline.com")
                && url.path().ends_with("/oauth2/v2.0/authorize")
        }
        "github" => url.host_str() == Some("github.com") && url.path() == "/login/oauth/authorize",
        "slack" => url.host_str() == Some("slack.com") && url.path() == "/oauth/v2/authorize",
        "notion" => url.host_str() == Some("api.notion.com") && url.path() == "/v1/oauth/authorize",
        "stripe" => {
            url.host_str() == Some("connect.stripe.com") && url.path() == "/oauth/authorize"
        }
        _ => false,
    };
    if !approved
        || provider != expected_provider
        || url.scheme() != "https"
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("Sign-in returned an unsupported provider approval URL.".into());
    }
    let pairs: Vec<_> = url.query_pairs().collect();
    let one = |key: &str| -> Option<String> {
        let values: Vec<_> = pairs.iter().filter(|(name, _)| name == key).collect();
        (values.len() == 1).then(|| values[0].1.to_string())
    };
    let state = one("state")
        .filter(|state| !state.is_empty() && state.len() <= 256)
        .ok_or("Sign-in returned no valid callback state.")?;
    let requires_pkce = matches!(
        provider,
        "google" | "microsoft" | "microsoft_graph" | "github"
    );
    let invalid_pkce = requires_pkce
        && (one("code_challenge_method").as_deref() != Some("S256")
            || one("code_challenge").is_none_or(|challenge| {
                challenge.len() != 43
                    || !challenge
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            }));
    if one("redirect_uri").as_deref() != Some(redirect)
        || one("response_type").as_deref() != Some("code")
        || invalid_pkce
        || pairs.iter().any(|(key, _)| {
            matches!(
                key.as_ref(),
                "access_token" | "refresh_token" | "client_secret" | "code_verifier"
            )
        })
    {
        return Err("Sign-in returned an invalid callback or PKCE binding.".into());
    }
    Ok((url.into(), state))
}

/// Only authenticated setup can select server mode. Build its callback from
/// the configured API origin; setup must match it exactly, without URL extras.
fn server_redirect(
    client: &CompanySurfacesClient,
    setup: &Value,
) -> Result<Option<String>, String> {
    match setup.get("callback_mode") {
        None => return Ok(None),
        Some(Value::String(mode)) if mode == "loopback" => return Ok(None),
        Some(Value::String(mode)) if mode == "server" => {}
        _ => return Err("Company OS returned an unsupported sign-in callback mode.".into()),
    }
    let api = reqwest::Url::parse(&client.config.api_base)
        .map_err(|_| "Invalid Company OS API origin for sign-in.")?;
    if api.scheme() != "https"
        || api.host_str().is_none()
        || !api.username().is_empty()
        || api.password().is_some()
        || api.query().is_some()
        || api.fragment().is_some()
    {
        return Err("Server sign-in requires a configured HTTPS Company OS API origin.".into());
    }
    let provider = setup
        .get("provider")
        .and_then(Value::as_str)
        .filter(|provider| matches!(*provider, "slack" | "notion" | "stripe"))
        .ok_or("This provider requires a local desktop sign-in callback.")?;
    let redirect = format!(
        "{}/api/company/connectors/oauth/callback/{provider}",
        api.origin().ascii_serialization()
    );
    if setup.get("redirect_uri").and_then(Value::as_str) != Some(redirect.as_str()) {
        return Err("Company OS must use its exact HTTPS API-origin sign-in callback.".into());
    }
    Ok(Some(redirect))
}

impl ConnectorSignIn {
    pub(super) async fn setup(
        &self,
        client: &CompanySurfacesClient,
        params: StartParams,
    ) -> Result<Value, String> {
        let mut result = match client.get(&route(&params.connector_key)?).await {
            Ok(value) if value["supported"] == true && value["ready"] == true => {
                serde_json::json!({
                    "status": "ready",
                    "provider": value.get("provider").and_then(Value::as_str).map(sanitize_public_text),
                })
            }
            Ok(value) => public_setup(&value),
            Err(error) if error.contains("HTTP 404") => serde_json::json!({
                "status": "setup_required",
                "message": "Update your Company OS server to enable direct account sign-in.",
                "setupEnv": [],
            }),
            Err(error) => return Err(error),
        };
        result["connectorKey"] = Value::String(params.connector_key);
        Ok(result)
    }

    pub(super) async fn start(
        &self,
        client: &CompanySurfacesClient,
        params: StartParams,
    ) -> Result<Value, String> {
        let base = route(&params.connector_key)?;
        let setup = match client.get(&base).await {
            Ok(value) => value,
            Err(error) if error.contains("HTTP 404") => {
                return Ok(serde_json::json!({
                    "status": "setup_required", "message": "Update your Company OS server to enable direct account sign-in. Your request stays here.", "setupEnv": []
                }));
            }
            Err(error) => return Err(error),
        };
        if setup.get("supported").and_then(Value::as_bool) != Some(true)
            || setup.get("ready").and_then(Value::as_bool) != Some(true)
        {
            return Ok(public_setup(&setup));
        }
        let server_redirect = server_redirect(client, &setup)?;
        // Reopening an outstanding attempt does not create another provider
        // grant or steal its callback socket.
        let mut sessions = self.sessions.lock().await;
        sessions.retain(|_, session| session.expires > Instant::now());
        if let Some(session) = sessions.values().find(|session| {
            session.connector == params.connector_key
                && matches!(
                    session.status["status"].as_str(),
                    Some("waiting" | "saving")
                )
        }) {
            return Ok(session.status.clone());
        }
        if sessions.len() >= 16 {
            return Err("Finish or cancel an existing sign-in before starting another.".into());
        }
        let (redirect, listener) = if let Some(redirect) = server_redirect {
            (redirect, None)
        } else {
            let requested_port = setup
                .get("redirect_uri")
                .and_then(Value::as_str)
                .map(|raw| {
                    let url = reqwest::Url::parse(raw)
                        .map_err(|_| "Invalid registered sign-in callback.")?;
                    let port = url
                        .port()
                        .filter(|port| *port > 0)
                        .ok_or("Invalid registered sign-in callback.")?;
                    if raw != format!("http://127.0.0.1:{port}/connector/callback") {
                        return Err("Company OS must use a local desktop sign-in callback.");
                    }
                    Ok(port)
                })
                .transpose()?
                .unwrap_or(0);
            let listener = TcpListener::bind(("127.0.0.1", requested_port))
                .await
                .map_err(
                    |_| "The desktop could not open its local sign-in callback. Try Connect again.",
                )?;
            let redirect = format!(
                "http://127.0.0.1:{}/connector/callback",
                listener
                    .local_addr()
                    .map_err(|_| "Sign-in callback unavailable.")?
                    .port()
            );
            (redirect, Some(Arc::new(listener)))
        };
        let result = post(
            client,
            &format!("{base}/start"),
            serde_json::json!({"redirect_uri": redirect}),
        )
        .await?;
        let id = result
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            })
            .ok_or("Sign-in returned no session identity.")?
            .to_owned();
        let (url, state) = match authorize_url(
            &result,
            &redirect,
            setup
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ) {
            Ok(value) => value,
            Err(error) => {
                let _ = post(
                    client,
                    &format!("{base}/cancel"),
                    serde_json::json!({"session_id": id}),
                )
                .await;
                return Err(error);
            }
        };
        let expires_at = result
            .get("expires_at")
            .and_then(Value::as_str)
            .and_then(|date| chrono::DateTime::parse_from_rfc3339(date).ok())
            .map(|date| date.to_rfc3339());
        let status = serde_json::json!({"status":"waiting", "sessionId":id, "authorizationUrl":url,
            "provider":result.get("provider").and_then(Value::as_str), "expiresAt":expires_at});
        sessions.insert(
            id,
            Session {
                connector: params.connector_key,
                expected_state: state,
                listener,
                expires: Instant::now() + TTL,
                status: status.clone(),
                polling: false,
            },
        );
        Ok(status)
    }

    pub(super) async fn cancel(
        &self,
        client: &CompanySurfacesClient,
        params: SessionParams,
    ) -> Result<Value, String> {
        let connector = {
            let sessions = self.sessions.lock().await;
            let session = sessions
                .get(&params.session_id)
                .ok_or("This sign-in has ended. Start Connect again.")?;
            if !matches!(
                session.status["status"].as_str(),
                Some("waiting" | "saving")
            ) {
                return Ok(session.status.clone());
            }
            session.connector.clone()
        };
        // Server cancellation is authoritative, including a race with saving.
        let cancelled = post(
            client,
            &format!("{}/cancel", route(&connector)?),
            serde_json::json!({"session_id":params.session_id}),
        )
        .await?;
        if cancelled.get("status").and_then(Value::as_str) != Some("cancelled") {
            return Err(
                "Company OS did not confirm cancellation. Check the connection status.".into(),
            );
        }
        let mut sessions = self.sessions.lock().await;
        let session = sessions
            .get_mut(&params.session_id)
            .ok_or("This sign-in has ended.")?;
        session.listener = None;
        session.status = serde_json::json!({"status":"cancelled","message":"Sign-in cancelled."});
        Ok(session.status.clone())
    }

    pub(super) async fn read(
        &self,
        client: &CompanySurfacesClient,
        params: SessionParams,
    ) -> Result<Value, String> {
        let (listener, connector, expected_state) = {
            let mut sessions = self.sessions.lock().await;
            let session = sessions
                .get_mut(&params.session_id)
                .ok_or("This sign-in has ended. Start Connect again.")?;
            if session.expires <= Instant::now() && session.status["status"] == "waiting" {
                session.listener = None;
                session.status = serde_json::json!({"status":"expired","message":"Sign-in expired. Connect again to continue."});
            }
            if session.status["status"] != "waiting" || session.polling {
                return Ok(session.status.clone());
            }
            session.polling = true;
            (
                session.listener.clone(),
                session.connector.clone(),
                session.expected_state.clone(),
            )
        };
        let server_callback = listener.is_none();
        let callback = if let Some(listener) = listener {
            receive_callback(&listener, &expected_state).await
        } else {
            // The server stores its callback before exchanging it. Desktop
            // polling must never fabricate or send a provider code/error.
            Some(serde_json::json!({"state":expected_state}))
        };
        {
            let mut sessions = self.sessions.lock().await;
            let session = sessions
                .get_mut(&params.session_id)
                .ok_or("This sign-in has ended.")?;
            if session.status["status"] != "waiting" || callback.is_none() {
                session.polling = false;
                return Ok(session.status.clone());
            }
            if !server_callback {
                session.listener = None;
                session.status = serde_json::json!({"status":"saving","message":"Saving your account to Company OS…"});
            }
        }
        let mut callback = callback.expect("callback verified above");
        callback["session_id"] = Value::String(params.session_id.clone());
        let result = post(
            client,
            &format!("{}/complete", route(&connector)?),
            callback,
        )
        .await;
        let status = match result {
            Ok(value) if value.get("status").and_then(Value::as_str) == Some("saved") => {
                let verified = value.get("access_verified").and_then(Value::as_bool) == Some(true);
                let message = if verified {
                    "Your sign-in is saved in Company OS. Service access was verified."
                } else {
                    "Your sign-in is saved in Company OS. Service access has not been tested yet."
                };
                let projection = client.connectors().await.ok();
                Some(
                    serde_json::json!({"status":"saved","message":message,"accessVerified":verified,"projection":projection}),
                )
            }
            Ok(value)
                if server_callback
                    && value.get("status").and_then(Value::as_str) == Some("waiting") =>
            {
                None
            }
            Ok(_) => Some(
                serde_json::json!({"status":"error","message":"Company OS did not confirm that the account was saved. Refresh Services before trying again."}),
            ),
            Err(error) => {
                Some(serde_json::json!({"status":"error","message":sanitize_public_text(&error)}))
            }
        };
        let mut sessions = self.sessions.lock().await;
        let session = sessions
            .get_mut(&params.session_id)
            .ok_or("This sign-in has ended.")?;
        session.polling = false;
        if session.status["status"] != "cancelled"
            && let Some(status) = status
        {
            session.status = status;
        }
        Ok(session.status.clone())
    }
}

async fn receive_callback(listener: &TcpListener, expected_state: &str) -> Option<Value> {
    let incoming = tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
    match incoming {
        Ok(Ok((mut socket, _))) => {
            let authority = listener.local_addr().ok()?.to_string();
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                read_callback(&mut socket, &authority, expected_state),
            )
            .await;
            let callback = result.ok().and_then(Result::ok);
            let outcome = match callback.as_ref() {
                Some(value) if value.get("code").is_some() => {
                    callback_page::CallbackOutcome::ApprovalReceived
                }
                Some(_) => callback_page::CallbackOutcome::ProviderError,
                None => callback_page::CallbackOutcome::Invalid,
            };
            let (status, body) = callback_page::render(outcome);
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = tokio::time::timeout(
                Duration::from_secs(1),
                socket.write_all(response.as_bytes()),
            )
            .await;
            callback
        }
        _ => None,
    }
}

async fn read_callback(
    socket: &mut tokio::net::TcpStream,
    authority: &str,
    expected_state: &str,
) -> Result<Value, ()> {
    let mut request = Vec::new();
    let mut buffer = [0; 1024];
    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let count = socket.read(&mut buffer).await.map_err(|_| ())?;
        if count == 0 || request.len() + count > 16384 {
            return Err(());
        }
        request.extend_from_slice(&buffer[..count]);
    }
    let request = std::str::from_utf8(&request).map_err(|_| ())?;
    let mut lines = request.split("\r\n");
    let words: Vec<_> = lines.next().ok_or(())?.split_whitespace().collect();
    if words.len() != 3
        || words[0] != "GET"
        || !words[1].starts_with("/connector/callback?")
        || words[2] != "HTTP/1.1"
    {
        return Err(());
    }
    let hosts: Vec<_> = lines
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("host"))
        .collect();
    if hosts.len() != 1 || hosts[0].1.trim() != authority {
        return Err(());
    }
    let url = reqwest::Url::parse(&format!("http://{authority}{}", words[1])).map_err(|_| ())?;
    if url.path() != "/connector/callback" || url.fragment().is_some() {
        return Err(());
    }
    let mut values = HashMap::new();
    for (key, value) in url.query_pairs() {
        if matches!(key.as_ref(), "state" | "code" | "error") {
            if value.is_empty()
                || value.len() > 8192
                || values.insert(key.to_string(), value.to_string()).is_some()
            {
                return Err(());
            }
        }
    }
    if values.get("state").map(String::as_str) != Some(expected_state)
        || (values.contains_key("code") == values.contains_key("error"))
    {
        return Err(());
    }
    Ok(serde_json::json!(values))
}
