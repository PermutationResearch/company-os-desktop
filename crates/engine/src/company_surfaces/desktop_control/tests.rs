use crate::company_surfaces::{CompanySurfacesConfig, CompanySurfacesRpc};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeron_rpc::{RpcError, RpcReply, RpcService, methods};

#[tokio::test]
async fn desktop_control_status_is_company_bound_authenticated_and_secret_free() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let company = "00000000-0000-0000-0000-000000000001";
    let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
        api_base: format!("http://{address}"),
        company_id: company.into(),
        api_bearer_token: Some("fixture-bearer".into()),
        principal_token: Some("fixture-principal".into()),
    });
    let server = async {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 1024];
        while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(count > 0 && request.len() < 16384);
            request.extend_from_slice(&buffer[..count]);
        }
        let request = String::from_utf8(request).unwrap().to_lowercase();
        assert!(request.starts_with(&format!(
            "get /api/company/companies/{company}/desktop/local-status http/1.1\r\n"
        )));
        assert!(request.contains("authorization: bearer fixture-bearer\r\n"));
        assert!(request.contains("x-hsm-principal-token: fixture-principal\r\n"));
        let body = json!({"schema":"hsm.company_os.desktop_local_status.v1","company_id":company,"configured":true,"authorized_for_principal":false,"principal":"private pinned actor","allowed_bundle_ids":["com.apple.TextEdit"],"error":"private subprocess diagnostic", "command":"private executable", "native":{"status":"permissions_required","platform":"macos","permissions":{"accessibility":false,"screen_recording":true},"apps":[{"name":"private app title"}]}}).to_string();
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(
            rpc.handle(methods::GET_COMPANY_DESKTOP_CONTROL_STATUS, json!({})),
            server
        )
    })
    .await
    .unwrap();
    let RpcReply::Value(value) = result.unwrap() else {
        panic!("expected unary status")
    };
    assert_eq!(value["configured"], true);
    assert_eq!(value["authorized_for_principal"], false);
    assert_eq!(value["native"]["permissions"]["accessibility"], false);
    assert!(
        !value.to_string().contains("private"),
        "private helper metadata must not reach the UI"
    );
}

#[tokio::test]
async fn desktop_control_status_rejects_renderer_target_override() {
    let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
        api_base: "http://127.0.0.1:1".into(),
        company_id: "00000000-0000-0000-0000-000000000001".into(),
        api_bearer_token: None,
        principal_token: None,
    });
    let result = rpc
        .handle(
            methods::GET_COMPANY_DESKTOP_CONTROL_STATUS,
            json!({"companyId":"other"}),
        )
        .await;
    assert!(
        matches!(result, Err(RpcError::BadParams(_))),
        "renderer overrides must fail before HTTP"
    );
}
