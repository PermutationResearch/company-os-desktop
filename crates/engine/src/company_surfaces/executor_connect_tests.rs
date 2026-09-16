//! Exercise the native handoff through the public RPC with a local HTTP fixture.

use super::{CompanySurfacesConfig, CompanySurfacesRpc};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeron_rpc::{RpcError, RpcReply, RpcService, methods};

fn navigation_response(executor_url: &str) -> Value {
    json!({
        "connect_url": format!("{executor_url}/?namespace=google_gmail&display_name=Gmail"),
        "executor_url": executor_url,
        "note": "Open connect_url in a browser tab. After OAuth completes, run the admitted sync endpoint to import the connection into Company OS."
    })
}

async fn fixture_connect_url(
    response: impl FnOnce(&str) -> Value,
) -> (Result<RpcReply, RpcError>, Value) {
    fixture_connect_url_with_page(response, 200).await
}

async fn fixture_connect_url_with_page(
    response: impl FnOnce(&str) -> Value,
    browser_status: u16,
) -> (Result<RpcReply, RpcError>, Value) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    // The handoff also points at this fixture, never a real Executor instance.
    let body = response(&format!("http://{address}"));
    let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
        api_base: format!("http://{address}"),
        company_id: "00000000-0000-0000-0000-000000000001".into(),
        api_bearer_token: Some("fixture-bearer".into()),
        principal_token: Some("fixture-principal".into()),
    });
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();
    let server = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(
                count > 0 && request.len() < 16_384,
                "unfinished fixture request"
            );
            request.extend_from_slice(&buffer[..count]);
        }
        let request = String::from_utf8(request).unwrap();
        assert_eq!(
            request.lines().next(),
            Some(
                "GET /api/company/connectors/executor/connect-url?namespace=google_gmail&integration_slug=google_gmail&display_name=Gmail HTTP/1.1"
            ),
            "the handoff must only read the connect URL"
        );
        let headers = request.to_ascii_lowercase();
        assert!(headers.contains("authorization: bearer fixture-bearer\r\n"));
        assert!(headers.contains("x-hsm-principal-token: fixture-principal\r\n"));
        let body = body.to_string();
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        // A browser-readiness probe is optional for legacy handoffs. Join it
        // when present, or stop as soon as the public RPC has returned.
        if let Some((mut socket, _)) = tokio::select! {
            connection = listener.accept() => Some(connection.unwrap()),
            _ = &mut done_rx => None,
        } {
            let mut request = Vec::new();
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(
                    count > 0 && request.len() < 16_384,
                    "unfinished browser probe"
                );
                request.extend_from_slice(&buffer[..count]);
            }
            let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
            assert_eq!(request.lines().next(), Some("get / http/1.1"));
            assert!(
                !request.contains("authorization:"),
                "never forward company credentials to the browser service"
            );
            assert!(!request.contains("x-hsm-principal-token:"));
            socket.write_all(format!(
                "HTTP/1.1 {browser_status} Fixture\r\nContent-Type: text/html\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            ).as_bytes()).await.unwrap();
        }
    };
    // Both futures are owned and joined; no additional endpoint is served.
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(
            async {
                let result = rpc
                    .handle(
                        methods::GET_COMPANY_EXECUTOR_CONNECT_URL,
                        json!({
                            "namespace": "google_gmail",
                            "integrationSlug": "google_gmail",
                            "displayName": "Gmail"
                        }),
                    )
                    .await;
                drop(done_tx);
                result
            },
            server
        )
    })
    .await
    .expect("connect URL fixture timed out");
    (result, body)
}

#[tokio::test]
async fn executor_connect_url_keeps_missing_browser_setup_inside_the_desktop() {
    let (result, _) = fixture_connect_url_with_page(navigation_response, 404).await;
    assert!(
        matches!(result, Err(RpcError::Failed(message)) if message.contains("executor_browser_setup_unavailable")),
        "a missing sign-in page must return an actionable setup error, not a browser handoff"
    );
}

#[tokio::test]
async fn executor_connect_url_accepts_navigation_only_response_without_baseline() {
    let (result, response) = fixture_connect_url(navigation_response).await;
    let RpcReply::Value(reply) = result.expect("navigation-only connect response must succeed")
    else {
        panic!("expected a unary connect URL reply")
    };
    assert_eq!(
        reply,
        json!({
            "namespace": "google_gmail",
            "displayName": "Gmail",
            "connectUrl": response["connect_url"],
            "executorUrl": response["executor_url"]
        }),
        "return the validated handoff without inventing a baseline or forwarding backend notes"
    );
}

#[tokio::test]
async fn executor_connect_url_preserves_only_valid_legacy_baselines() {
    for field in ["connection_count", "connectionCount"] {
        for count in [
            json!(0),
            json!(3),
            Value::Null,
            json!(-1),
            json!("3"),
            json!(1.5),
        ] {
            let (result, _) = fixture_connect_url(|base| {
                let mut response = navigation_response(base);
                response[field] = count.clone();
                response
            })
            .await;
            let RpcReply::Value(reply) = result.expect("a baseline must remain optional") else {
                panic!("expected a unary connect URL reply")
            };
            assert_eq!(
                reply.get("connectionCount"),
                count.as_u64().map(|_| &count),
                "only a supplied unsigned count may cross the RPC: {field}={count}"
            );
        }
    }
}

#[tokio::test]
async fn executor_connect_url_rejects_unsafe_handoffs_without_baseline() {
    for (field, url) in [
        ("connect_url", "https://executor.example.invalid/"),
        ("connect_url", "http://fixture:fake@127.0.0.1/"),
        ("connect_url", "file:///tmp/executor-fixture"),
        ("executor_url", "https://executor.example.invalid"),
        ("executor_url", "http://localhost"),
    ] {
        let (result, _) = fixture_connect_url(|base| {
            let mut response = navigation_response(base);
            response[field] = json!(url);
            response
        })
        .await;
        assert!(
            matches!(result, Err(RpcError::Failed(_))),
            "accepted an unsafe or mismatched handoff: {field}={url}"
        );
    }
}
