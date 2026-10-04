//! Public-RPC/HTTP tests with joined, owned loopback fixtures. No provider is
//! contacted and no actual account is authorized.
use super::*;
use std::future::Future;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

type Requests = Arc<Mutex<Vec<(String, Value)>>>;

struct Fixture {
    connector: &'static str,
    provider: &'static str,
    endpoint: String,
    pkce: bool,
    https: bool,
    setup: Value,
    start: Value,
    query: Vec<(&'static str, Option<String>)>,
    extra_query: Vec<(&'static str, String)>,
    completions: Vec<Value>,
}

impl Fixture {
    fn provider(provider: &'static str) -> Self {
        let (connector, endpoint, pkce) = match provider {
            "google" => (
                "gmail_business",
                "https://accounts.google.com/o/oauth2/v2/auth",
                true,
            ),
            "microsoft" => (
                "outlook",
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
                true,
            ),
            "github" => ("github", "https://github.com/login/oauth/authorize", true),
            "slack" => ("slack", "https://slack.com/oauth/v2/authorize", false),
            "notion" => ("notion", "https://api.notion.com/v1/oauth/authorize", false),
            "stripe" => (
                "stripe",
                "https://connect.stripe.com/oauth/authorize",
                false,
            ),
            _ => panic!("unknown fixture provider"),
        };
        Self {
            connector,
            provider,
            endpoint: endpoint.into(),
            pkce,
            https: false,
            setup: serde_json::json!({}),
            start: serde_json::json!({}),
            query: Vec::new(),
            extra_query: Vec::new(),
            completions: vec![serde_json::json!({"status":"saved"})],
        }
    }

    fn server(provider: &'static str) -> Self {
        Self {
            https: true,
            setup: serde_json::json!({"callback_mode":"server", "redirect_uri":format!("{{origin}}/api/company/connectors/oauth/callback/{provider}")}),
            ..Self::provider(provider)
        }
    }
}

// The crate has no TLS server dependency. Python's standard-library TLS proxy
// terminates a temporary OpenSSL certificate, leaving all HTTP assertions in
// the Rust fixture. Its child is killed and joined before the fixture returns.
async fn tls_proxy(
    address: std::net::SocketAddr,
) -> (tokio::process::Child, tempfile::TempDir, String) {
    let directory = tempfile::tempdir().unwrap();
    let certificate = directory.path().join("cert.pem");
    let key = directory.path().join("key.pem");
    let output = tokio::process::Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-keyout",
        ])
        .arg(&key)
        .arg("-out")
        .arg(&certificate)
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "TLS fixture certificate: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut child = tokio::process::Command::new("python3")
        .arg("-u").arg("-c").arg(r#"
import socket, ssl, sys
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(sys.argv[2], sys.argv[3])
with socket.socket() as listener:
    listener.bind(('127.0.0.1', 0))
    listener.listen()
    print(listener.getsockname()[1], flush=True)
    while True:
        connection, _ = listener.accept()
        with context.wrap_socket(connection, server_side=True) as client:
            request = b''
            while b'\r\n\r\n' not in request:
                request += client.recv(65536)
            headers, body = request.split(b'\r\n\r\n', 1)
            length = next((int(line.split(b':', 1)[1]) for line in headers.split(b'\r\n') if line.lower().startswith(b'content-length:')), 0)
            while len(body) < length:
                body += client.recv(65536)
            with socket.create_connection(('127.0.0.1', int(sys.argv[1]))) as backend:
                backend.sendall(headers + b'\r\n\r\n' + body)
                while True:
                    data = backend.recv(65536)
                    if not data:
                        break
                    client.sendall(data)
"#)
        .arg(address.port().to_string()).arg(certificate).arg(key)
        .stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true)
        .spawn().unwrap();
    let mut port = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut port)
        .await
        .unwrap();
    let port = port
        .trim()
        .parse::<u16>()
        .expect("TLS proxy must publish its bound port");
    (child, directory, format!("https://127.0.0.1:{port}"))
}

async fn fixture<F, Fut>(ready: bool, complete_status: &'static str, test: F)
where
    F: FnOnce(CompanySurfacesRpc, Requests) -> Fut,
    Fut: Future<Output = ()>,
{
    fixture_with(
        Fixture {
            setup: serde_json::json!({"ready":ready}),
            completions: vec![serde_json::json!({"status":complete_status})],
            ..Fixture::provider("google")
        },
        test,
    )
    .await;
}

async fn fixture_with<F, Fut>(options: Fixture, test: F)
where
    F: FnOnce(CompanySurfacesRpc, Requests) -> Fut,
    Fut: Future<Output = ()>,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut proxy = if options.https {
        Some(tls_proxy(address).await)
    } else {
        None
    };
    let base = proxy
        .as_ref()
        .map(|(_, _, base)| base.clone())
        .unwrap_or_else(|| format!("http://{address}"));
    let mut rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
        api_base: base.clone(),
        company_id: "00000000-0000-0000-0000-000000000001".into(),
        api_bearer_token: Some("fixture-bearer".into()),
        principal_token: Some("fixture-principal".into()),
    });
    rpc.client.as_mut().unwrap().http = reqwest::Client::builder()
        .no_proxy()
        .danger_accept_invalid_certs(options.https)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let oauth_route = format!(
        "/api/company/companies/00000000-0000-0000-0000-000000000001/connectors/oauth/{}",
        options.connector
    );
    let requests: Requests = Default::default();
    let server_requests = requests.clone();
    let (done, mut finished) = tokio::sync::oneshot::channel::<()>();
    let server = async move {
        let mut complete_count = 0;
        loop {
            let (mut socket, _) = tokio::select! {
                accepted = listener.accept() => accepted.unwrap(),
                _ = &mut finished => break,
            };
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            let split = loop {
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0 && request.len() < 65536);
                request.extend_from_slice(&buffer[..count]);
                if let Some(index) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    break index + 4;
                }
            };
            let headers = String::from_utf8(request[..split].to_vec()).unwrap();
            // A running Zeron's preview discovery HTTP-probes listeners owned
            // by processes inside a project, this test binary included. Answer
            // that bare probe and keep every client request strictly checked.
            if headers.starts_with("HEAD / HTTP/1.1\r\n")
                && !headers.to_ascii_lowercase().contains("\r\nauthorization:")
            {
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
                continue;
            }
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("authorization: bearer fixture-bearer\r\n")
            );
            assert!(
                headers
                    .to_ascii_lowercase()
                    .contains("x-hsm-principal-token: fixture-principal\r\n")
            );
            let length = headers
                .lines()
                .find_map(|line| {
                    line.split_once(':')
                        .filter(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                })
                .map(|(_, value)| value.trim().parse::<usize>().unwrap())
                .unwrap_or(0);
            while request.len() < split + length {
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                request.extend_from_slice(&buffer[..count]);
            }
            let body: Value = if length == 0 {
                Value::Null
            } else {
                serde_json::from_slice(&request[split..split + length]).unwrap()
            };
            let path = headers.lines().next().unwrap().to_owned();
            server_requests
                .lock()
                .unwrap()
                .push((path.clone(), body.clone()));
            let response = if path == format!("POST {oauth_route}/start HTTP/1.1") {
                let mut url = reqwest::Url::parse(&options.endpoint).unwrap();
                let mut query = vec![
                    ("client_id", "fixture-client".into()),
                    (
                        "redirect_uri",
                        body["redirect_uri"].as_str().unwrap().to_owned(),
                    ),
                    ("state", "fixture-state".into()),
                    ("response_type", "code".into()),
                ];
                if options.pkce {
                    query.extend([
                        ("code_challenge_method", "S256".into()),
                        ("code_challenge", "x".repeat(43)),
                    ]);
                }
                for (key, value) in &options.query {
                    query.retain(|(name, _)| name != key);
                    if let Some(value) = value {
                        query.push((key, value.clone()));
                    }
                }
                query.extend(options.extra_query.clone());
                url.query_pairs_mut().extend_pairs(query);
                let mut response = serde_json::json!({"session_id":"fixture-session","authorization_url":url.as_str(),"provider":options.provider,"expires_at":"2026-09-07T12:00:00Z"});
                response
                    .as_object_mut()
                    .unwrap()
                    .extend(options.start.as_object().unwrap().clone());
                response
            } else if path == format!("POST {oauth_route}/complete HTTP/1.1") {
                let mut response =
                    options.completions[complete_count.min(options.completions.len() - 1)].clone();
                complete_count += 1;
                response["access_token"] = "must-never-reach-ui".into();
                response
            } else if path == format!("POST {oauth_route}/cancel HTTP/1.1") {
                serde_json::json!({"status":"cancelled"})
            } else if path == format!("GET {oauth_route} HTTP/1.1") {
                let mut response = serde_json::json!({"supported":true,"ready":true,"provider":options.provider,"message":"Set up your account app.","setup_env":["HSM_OAUTH_GOOGLE_CLIENT_ID"],"client_secret":"must-never-reach-ui"});
                response
                    .as_object_mut()
                    .unwrap()
                    .extend(options.setup.as_object().unwrap().clone());
                if let Some(redirect) = response["redirect_uri"].as_str() {
                    response["redirect_uri"] = redirect.replace("{origin}", &base).into();
                }
                response
            } else {
                assert!(
                    matches!(
                        path.as_str(),
                        "GET /api/company/companies/00000000-0000-0000-0000-000000000001/connectors/catalog HTTP/1.1"
                            | "GET /api/company/companies/00000000-0000-0000-0000-000000000001/connector-accounts HTTP/1.1"
                    ),
                    "unexpected HTTP route: {path}"
                );
                serde_json::json!({"templates":[],"accounts":[],"summary":{}})
            };
            let response = response.to_string();
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).as_bytes()).await.unwrap();
        }
    };
    let outcome = std::panic::AssertUnwindSafe(tokio::time::timeout(
        std::time::Duration::from_secs(10),
        async {
            tokio::join!(
                async {
                    test(rpc, requests).await;
                    let _ = done.send(());
                },
                server
            );
        },
    ));
    use futures::FutureExt;
    let outcome = outcome.catch_unwind().await;
    if let Some((child, _, _)) = proxy.as_mut() {
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }
    outcome
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        .expect("owned sign-in fixture timed out");
}

async fn rpc_value(rpc: &CompanySurfacesRpc, method: &str, params: Value) -> Value {
    let RpcReply::Value(value) = rpc
        .handle(method, params)
        .await
        .expect("public sign-in RPC must succeed")
    else {
        panic!("expected unary response")
    };
    value
}

async fn start(rpc: &CompanySurfacesRpc) -> Value {
    rpc_value(
        rpc,
        methods::START_COMPANY_CONNECTOR_SIGN_IN,
        serde_json::json!({"connectorKey":"gmail_business"}),
    )
    .await
}

#[tokio::test]
async fn connector_setup_check_never_starts_sign_in() {
    for ready in [false, true] {
        fixture(ready, "saved", move |rpc, requests| async move {
            let result = rpc_value(
                &rpc,
                methods::READ_COMPANY_CONNECTOR_SIGN_IN_SETUP,
                serde_json::json!({"connectorKey":"gmail_business"}),
            ).await;
            assert_eq!(result["status"], if ready { "ready" } else { "setup_required" });
            assert_eq!(result["connectorKey"], "gmail_business");
            assert!(result.get("sessionId").is_none());
            assert!(result.get("authorizationUrl").is_none());
            assert!(!result.to_string().contains("must-never-reach-ui"));
            let recorded = requests.lock().unwrap();
            assert_eq!(recorded.len(), 1, "Readiness must make only its authenticated GET");
            assert!(recorded[0].0.starts_with("GET /api/company/companies/00000000-0000-0000-0000-000000000001/connectors/oauth/gmail_business "));
        }).await;
    }
}

fn callback(start: &Value, state: &str) -> String {
    let approval = reqwest::Url::parse(start["authorizationUrl"].as_str().unwrap()).unwrap();
    let redirect = approval
        .query_pairs()
        .find(|(key, _)| key == "redirect_uri")
        .unwrap()
        .1
        .to_string();
    format!("{redirect}?state={state}&code=fixture-code")
}

#[tokio::test]
async fn direct_connector_sign_in_opens_provider_then_saves_through_company_authority() {
    fixture(true,"saved", |rpc, requests| async move {
        let begin = start(&rpc).await;
        assert_eq!(begin["status"],"waiting");
        assert!(begin["authorizationUrl"].as_str().unwrap().starts_with("https://accounts.google.com/"), "open provider approval directly");
        let (browser, result) = deliver_callback(&rpc, &begin, "fixture-state").await;
        assert_eq!(browser.unwrap().status(),200);
        assert_eq!(result["status"],"saved");
        assert!(!result.to_string().contains("must-never-reach-ui"));
        assert!(!result.to_string().contains("fixture-code"));
        let recorded = requests.lock().unwrap();
        let complete = recorded.iter().find(|(path,_)| path.contains("/complete ")).unwrap();
        assert!(complete.0.starts_with("POST /api/company/companies/00000000-0000-0000-0000-000000000001/connectors/oauth/gmail_business/complete "));
        assert_eq!(complete.1,serde_json::json!({"session_id":"fixture-session","state":"fixture-state","code":"fixture-code"}));
        assert!(!recorded.iter().any(|(path,_)| path.contains("/workspace/credentials") || path.contains("executor")));
    }).await;
}

#[tokio::test]
async fn direct_connector_sign_in_rejects_wrong_callback_without_consuming_attempt() {
    fixture(true, "saved", |rpc, requests| async move {
        let begin = start(&rpc).await;
        let (browser, result) = deliver_callback(&rpc, &begin, "wrong-state").await;
        assert_eq!(browser.unwrap().status(), 400);
        assert_eq!(result["status"], "waiting");
        assert!(
            !requests
                .lock()
                .unwrap()
                .iter()
                .any(|(path, _)| path.contains("/complete "))
        );
        let (_, result) = deliver_callback(&rpc, &begin, "fixture-state").await;
        assert_eq!(result["status"], "saved");
    })
    .await;
}

#[tokio::test]
async fn direct_connector_sign_in_missing_registration_stays_inside_desktop() {
    fixture(false, "saved", |rpc, requests| async move {
        let result = start(&rpc).await;
        assert_eq!(result["status"], "setup_required");
        assert_eq!(
            result["setupEnv"],
            serde_json::json!(["HSM_OAUTH_GOOGLE_CLIENT_ID"])
        );
        assert!(result.get("authorizationUrl").is_none());
        assert!(!result.to_string().contains("must-never-reach-ui"));
        assert_eq!(
            requests.lock().unwrap().len(),
            1,
            "configuration read must not start a provider grant"
        );
    })
    .await;
}

#[tokio::test]
async fn direct_connector_sign_in_cancel_closes_callback_and_preserves_server_decision() {
    fixture(true, "saved", |rpc, requests| async move {
        let begin = start(&rpc).await;
        let result = rpc_value(
            &rpc,
            methods::CANCEL_COMPANY_CONNECTOR_SIGN_IN,
            serde_json::json!({"sessionId":begin["sessionId"]}),
        )
        .await;
        assert_eq!(result["status"], "cancelled");
        assert!(
            reqwest::get(callback(&begin, "fixture-state"))
                .await
                .is_err(),
            "cancelled callback socket must close"
        );
        let result = rpc_value(
            &rpc,
            methods::READ_COMPANY_CONNECTOR_SIGN_IN,
            serde_json::json!({"sessionId":begin["sessionId"]}),
        )
        .await;
        assert_eq!(result["status"], "cancelled");
        assert!(
            !requests
                .lock()
                .unwrap()
                .iter()
                .any(|(path, _)| path.contains("/complete "))
        );
    })
    .await;
}

#[tokio::test]
async fn direct_connector_sign_in_requires_explicit_account_save_confirmation() {
    fixture(true, "pending", |rpc, _| async move {
        let begin = start(&rpc).await;
        let (_, result) = deliver_callback(&rpc, &begin, "fixture-state").await;
        assert_eq!(
            result["status"], "error",
            "HTTP success does not prove the account was saved"
        );
    })
    .await;
}

async fn start_connector(rpc: &CompanySurfacesRpc, connector: &str) -> Value {
    rpc_value(
        rpc,
        methods::START_COMPANY_CONNECTOR_SIGN_IN,
        serde_json::json!({"connectorKey":connector}),
    )
    .await
}

/// Deliver one browser callback while polling the sign-in the way the UI does.
/// Each read services at most one loopback connection, and a running Zeron's
/// preview discovery also probes this test's callback listener, so keep
/// reading until the browser's own request has been answered.
async fn deliver_callback(
    rpc: &CompanySurfacesRpc,
    begin: &Value,
    state: &str,
) -> (reqwest::Result<reqwest::Response>, Value) {
    let browser = tokio::spawn(reqwest::get(callback(begin, state)));
    let mut status = poll(rpc, begin).await;
    while !browser.is_finished() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        status = poll(rpc, begin).await;
    }
    (browser.await.expect("browser callback task"), status)
}

async fn poll(rpc: &CompanySurfacesRpc, begin: &Value) -> Value {
    rpc_value(
        rpc,
        methods::READ_COMPANY_CONNECTOR_SIGN_IN,
        serde_json::json!({"sessionId":begin["sessionId"]}),
    )
    .await
}

async fn rejected_start(options: Fixture, expected_requests: usize) {
    let connector = options.connector;
    fixture_with(options, move |rpc, requests| async move {
        assert!(
            rpc.handle(
                methods::START_COMPANY_CONNECTOR_SIGN_IN,
                serde_json::json!({"connectorKey":connector})
            )
            .await
            .is_err(),
            "unsafe setup or approval must never yield browser navigation"
        );
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), expected_requests);
        if expected_requests == 3 {
            assert_eq!(
                requests.last().unwrap().1,
                serde_json::json!({"session_id":"fixture-session"})
            );
            assert!(
                requests.last().unwrap().0.ends_with("/cancel HTTP/1.1"),
                "rejected grant must be cancelled"
            );
        }
    })
    .await;
}

#[tokio::test]
async fn exact_provider_endpoints_support_loopback_and_provider_specific_pkce() {
    for provider in ["google", "microsoft", "github", "slack", "notion", "stripe"] {
        let options = Fixture::provider(provider);
        let connector = options.connector;
        let endpoint = options.endpoint.clone();
        fixture_with(options, move |rpc, requests| async move {
            let begin = start_connector(&rpc, connector).await;
            assert_eq!(begin["status"], "waiting", "provider: {provider}");
            let approval = reqwest::Url::parse(begin["authorizationUrl"].as_str().unwrap()).unwrap();
            assert_eq!(approval.as_str().split('?').next().unwrap(), endpoint);
            let (browser, saved) = deliver_callback(&rpc, &begin, "fixture-state").await;
            assert_eq!(browser.unwrap().status(), 200);
            assert_eq!(saved["status"], "saved");
            assert!(saved["message"].as_str().unwrap().contains("has not been tested"));
            let recorded = requests.lock().unwrap();
            assert_eq!(recorded[1].1.as_object().unwrap().len(), 1, "start sends only the callback");
            assert_eq!(recorded[2].1, serde_json::json!({"session_id":"fixture-session","state":"fixture-state","code":"fixture-code"}));
        }).await;
    }
}

#[tokio::test]
async fn approval_urls_reject_spoofed_hosts_paths_and_authorities() {
    for provider in ["github", "slack", "notion", "stripe"] {
        let approved = reqwest::Url::parse(&Fixture::provider(provider).endpoint).unwrap();
        let host = approved.host_str().unwrap();
        let path = approved.path();
        for endpoint in [
            format!("https://{host}.evil.example{path}"),
            format!("https://evil.example/{host}{path}"),
            format!("https://{host}@evil.example{path}"),
            format!("https://user@{host}{path}"),
            format!("http://{host}{path}"),
            format!("https://{host}:444{path}"),
            format!("https://{host}{path}/extra"),
            format!("https://{host}{path}/"),
            format!("https://{host}{path}%2Fextra"),
            format!("https://{host}{path}#spoof"),
        ] {
            rejected_start(
                Fixture {
                    endpoint,
                    ..Fixture::provider(provider)
                },
                3,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn approval_provider_must_match_setup_provider() {
    rejected_start(
        Fixture {
            setup: serde_json::json!({"provider":"github"}),
            ..Fixture::provider("google")
        },
        3,
    )
    .await;
}

#[tokio::test]
async fn required_pkce_providers_reject_missing_or_invalid_challenge() {
    for provider in ["google", "microsoft", "github"] {
        for (key, value) in [
            ("code_challenge", None),
            ("code_challenge", Some("short".into())),
            ("code_challenge", Some("!".repeat(43))),
            ("code_challenge_method", Some("plain".into())),
        ] {
            rejected_start(
                Fixture {
                    query: vec![(key, value)],
                    ..Fixture::provider(provider)
                },
                3,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn all_providers_require_unique_exact_callback_code_flow_and_state() {
    for provider in ["google", "microsoft", "github", "slack", "notion", "stripe"] {
        for (key, value) in [
            ("redirect_uri", Some("https://evil.example/callback".into())),
            ("redirect_uri", None),
            ("response_type", Some("token".into())),
            ("response_type", None),
            ("state", None),
            ("state", Some(String::new())),
        ] {
            rejected_start(
                Fixture {
                    query: vec![(key, value)],
                    ..Fixture::provider(provider)
                },
                3,
            )
            .await;
        }
        for (key, value) in [
            ("state", "fixture-state"),
            ("redirect_uri", "https://evil.example"),
            ("response_type", "code"),
            ("client_secret", "never-open"),
        ] {
            rejected_start(
                Fixture {
                    extra_query: vec![(key, value.into())],
                    ..Fixture::provider(provider)
                },
                3,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn server_callback_polls_existing_complete_route_without_browser_code() {
    for provider in ["slack", "notion", "stripe"] {
        let options = Fixture::server(provider);
        let connector = options.connector;
        fixture_with(Fixture {
            completions: vec![serde_json::json!({"status":"waiting", "access_verified":true}), serde_json::json!({"status":"saved", "access_verified":true})],
            ..options
        }, move |rpc, requests| async move {
            let begin = start_connector(&rpc, connector).await;
            let approval = reqwest::Url::parse(begin["authorizationUrl"].as_str().unwrap()).unwrap();
            let redirect = approval.query_pairs().find(|(key, _)| key == "redirect_uri").unwrap().1.into_owned();
            let api = reqwest::Url::parse(&rpc.client.as_ref().unwrap().config.api_base).unwrap();
            assert_eq!(redirect, format!("{}/api/company/connectors/oauth/callback/{provider}", api.origin().ascii_serialization()));
            let waiting = poll(&rpc, &begin).await;
            assert_eq!(waiting, begin, "waiting must retain the usable attempt without claiming saved or connected");
            assert_eq!(start_connector(&rpc, connector).await, begin, "reopening must reuse the attempt");
            let saved = poll(&rpc, &begin).await;
            assert_eq!(saved["status"], "saved");
            assert_eq!(saved["accessVerified"], true);
            assert!(saved["message"].as_str().unwrap().contains("Service access was verified"));
            assert!(!saved.to_string().contains("must-never-reach-ui"));
            assert_eq!(poll(&rpc, &begin).await, saved, "terminal polls must not exchange again");
            let recorded = requests.lock().unwrap();
            let completes: Vec<_> = recorded.iter().filter(|(path, _)| path.ends_with("/complete HTTP/1.1")).collect();
            assert_eq!(completes.len(), 2);
            for (_, body) in completes {
                assert_eq!(*body, serde_json::json!({"session_id":"fixture-session", "state":"fixture-state"}), "server polls must omit code and error entirely");
            }
        }).await;
    }
}

#[tokio::test]
async fn desktop_pkce_providers_cannot_switch_to_server_callback_mode() {
    for provider in ["google", "microsoft", "github"] {
        rejected_start(Fixture::server(provider), 1).await;
    }
}

#[tokio::test]
async fn server_callback_requires_exact_https_callback_on_configured_api_origin() {
    for redirect in [
        "http://127.0.0.1:49152/connector/callback",
        "https://evil.example/api/company/connectors/oauth/callback/slack",
        "{origin}.evil.example/api/company/connectors/oauth/callback/slack",
        "{origin}/api/company/connectors/oauth/callback/notion",
        "{origin}/api/company/connectors/oauth/callback/slack/extra",
        "{origin}/api/company/connectors/oauth/callback/slack?next=evil",
        "{origin}/api/company/connectors/oauth/callback/slack#spoof",
        "https://127.0.0.1:1/api/company/connectors/oauth/callback/slack",
        "https://user@127.0.0.1/api/company/connectors/oauth/callback/slack",
    ] {
        rejected_start(
            Fixture {
                setup: serde_json::json!({"callback_mode":"server", "redirect_uri":redirect}),
                ..Fixture::server("slack")
            },
            1,
        )
        .await;
    }
    rejected_start(
        Fixture {
            https: false,
            ..Fixture::server("slack")
        },
        1,
    )
    .await;
    rejected_start(
        Fixture {
            setup: serde_json::json!({"callback_mode":"server"}),
            ..Fixture::server("slack")
        },
        1,
    )
    .await;
    rejected_start(
        Fixture {
            setup: serde_json::json!({"callback_mode":"untrusted"}),
            ..Fixture::provider("google")
        },
        1,
    )
    .await;
}

#[tokio::test]
async fn server_callback_rejects_authorization_redirect_override() {
    rejected_start(
        Fixture {
            query: vec![(
                "redirect_uri",
                Some("https://evil.example/api/company/connectors/oauth/callback/slack".into()),
            )],
            ..Fixture::server("slack")
        },
        3,
    )
    .await;
}

#[tokio::test]
async fn server_waiting_can_cancel_without_completing_again() {
    fixture_with(
        Fixture {
            completions: vec![serde_json::json!({"status":"waiting"})],
            ..Fixture::server("slack")
        },
        |rpc, requests| async move {
            let begin = start_connector(&rpc, "slack").await;
            assert_eq!(poll(&rpc, &begin).await["status"], "waiting");
            let cancelled = rpc_value(
                &rpc,
                methods::CANCEL_COMPANY_CONNECTOR_SIGN_IN,
                serde_json::json!({"sessionId":begin["sessionId"]}),
            )
            .await;
            assert_eq!(cancelled["status"], "cancelled");
            assert_eq!(poll(&rpc, &begin).await, cancelled);
            assert_eq!(
                requests
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(path, _)| path.ends_with("/complete HTTP/1.1"))
                    .count(),
                1
            );
        },
    )
    .await;
}

#[tokio::test]
async fn saved_message_requires_explicit_boolean_access_verification() {
    for server in [false, true] {
        for verification in [
            None,
            Some(Value::Bool(false)),
            Some(Value::Bool(true)),
            Some(Value::String("true".into())),
        ] {
            let verified = verification == Some(Value::Bool(true));
            let mut completion = serde_json::json!({"status":"saved"});
            if let Some(verification) = verification {
                completion["access_verified"] = verification;
            }
            fixture_with(
                Fixture {
                    completions: vec![completion],
                    ..if server {
                        Fixture::server("slack")
                    } else {
                        Fixture::provider("google")
                    }
                },
                move |rpc, _| async move {
                    let begin =
                        start_connector(&rpc, if server { "slack" } else { "gmail_business" })
                            .await;
                    let saved = if server {
                        poll(&rpc, &begin).await
                    } else {
                        let (browser, saved) =
                            deliver_callback(&rpc, &begin, "fixture-state").await;
                        assert_eq!(browser.unwrap().status(), 200);
                        saved
                    };
                    assert_eq!(saved["status"], "saved");
                    assert_eq!(saved["accessVerified"], verified);
                    let message = saved["message"].as_str().unwrap();
                    assert_eq!(message.contains("Service access was verified"), verified);
                    assert_eq!(message.contains("has not been tested"), !verified);
                },
            )
            .await;
        }
    }
}

#[tokio::test]
async fn server_http_success_without_saved_status_never_claims_connection() {
    for status in ["pending", "connected", "success", "error"] {
        fixture_with(
            Fixture {
                completions: vec![serde_json::json!({"status":status,"access_verified":true})],
                ..Fixture::server("slack")
            },
            |rpc, _| async move {
                let begin = start_connector(&rpc, "slack").await;
                let result = poll(&rpc, &begin).await;
                assert_eq!(result["status"], "error");
                assert!(result.get("accessVerified").is_none());
                assert!(result.get("projection").is_none());
            },
        )
        .await;
    }
}

#[tokio::test]
async fn setup_urls_allow_official_provider_documentation_only() {
    for (provider, documentation) in [
        (
            "github",
            "https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps",
        ),
        ("slack", "https://api.slack.com/authentication/oauth-v2"),
        (
            "slack",
            "https://docs.slack.dev/authentication/installing-with-oauth/",
        ),
        ("notion", "https://developers.notion.com/docs/authorization"),
        ("stripe", "https://docs.stripe.com/connect/oauth-reference"),
    ] {
        for approved in [true, false] {
            let url = if approved {
                documentation.to_owned()
            } else {
                let url = reqwest::Url::parse(documentation).unwrap();
                format!(
                    "https://{}.evil.example{}",
                    url.host_str().unwrap(),
                    url.path()
                )
            };
            let options = Fixture::provider(provider);
            let connector = options.connector;
            fixture_with(
                Fixture {
                    setup: serde_json::json!({"ready":false,"setup_url":url}),
                    ..options
                },
                move |rpc, requests| async move {
                    let setup = rpc_value(
                        &rpc,
                        methods::READ_COMPANY_CONNECTOR_SIGN_IN_SETUP,
                        serde_json::json!({"connectorKey":connector}),
                    )
                    .await;
                    assert_eq!(setup["status"], "setup_required");
                    assert_eq!(
                        setup.get("setupUrl").and_then(Value::as_str),
                        approved.then_some(documentation)
                    );
                    assert_eq!(requests.lock().unwrap().len(), 1);
                },
            )
            .await;
        }
    }
}
