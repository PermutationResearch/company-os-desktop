//! Server side: dispatch loop over string frames + the WebSocket acceptor.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request as HandshakeRequest, Response as HandshakeResponse,
};
use tokio_tungstenite::tungstenite::http::StatusCode;

use crate::auth::{self, SharedRpcToken};
use crate::{ClientFrame, RpcError, RpcReply, RpcService, ServerFrame};

/// Serve one connection: read client frames from `inbound`, write server frames to `out`.
/// Returns when `inbound` closes; all in-flight request tasks are aborted on exit.
pub async fn serve_connection(
    service: Arc<dyn RpcService>,
    out: mpsc::Sender<String>,
    mut inbound: mpsc::Receiver<String>,
) {
    let mut running: HashMap<u64, tokio::task::AbortHandle> = HashMap::new();
    while let Some(payload) = inbound.recv().await {
        // ndjson: a transport may batch several frames per message.
        for line in payload.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let frame: ClientFrame = match serde_json::from_str(line) {
                Ok(frame) => frame,
                Err(err) => {
                    tracing::warn!(error = %err, "rpc: dropping malformed client frame");
                    continue;
                }
            };
            running.retain(|_, task| !task.is_finished());
            if frame.cancel {
                if let Some(task) = running.remove(&frame.id) {
                    task.abort();
                }
                continue;
            }
            let Some(method) = frame.method else {
                tracing::warn!(id = frame.id, "rpc: frame has neither method nor cancel");
                continue;
            };
            let task = tokio::spawn(handle_request(
                service.clone(),
                out.clone(),
                frame.id,
                method,
                frame.params,
            ));
            running.insert(frame.id, task.abort_handle());
        }
    }
    for (_, task) in running {
        task.abort();
    }
}

async fn handle_request(
    service: Arc<dyn RpcService>,
    out: mpsc::Sender<String>,
    id: u64,
    method: String,
    params: serde_json::Value,
) {
    let send = |frame: ServerFrame| {
        let out = out.clone();
        async move {
            match serde_json::to_string(&frame) {
                Ok(json) => out.send(json).await.map_err(|_| RpcError::Closed),
                Err(err) => {
                    tracing::error!(error = %err, "rpc: failed to serialize server frame");
                    Err(RpcError::Closed)
                }
            }
        }
    };
    match service.handle(&method, params).await {
        Ok(RpcReply::Value(value)) => {
            let _ = send(ServerFrame {
                id,
                ok: Some(value),
                ..Default::default()
            })
            .await;
        }
        Ok(RpcReply::Stream(mut stream)) => {
            // Only the versioned checkout-PR stream uses an explicit readiness
            // frame. Sending it for legacy streams would make older clients remove
            // their pending stream as if it were a unary response.
            if method == crate::methods::WATCH_CHECKOUT_CHANGE_REQUEST
                && send(ServerFrame {
                    id,
                    ok: Some(serde_json::json!({ "stream": true })),
                    ..Default::default()
                })
                .await
                .is_err()
            {
                return;
            }
            while let Some(item) = stream.next().await {
                if send(ServerFrame {
                    id,
                    item: Some(item),
                    ..Default::default()
                })
                .await
                .is_err()
                {
                    return; // connection gone
                }
            }
            let _ = send(ServerFrame {
                id,
                done: true,
                ..Default::default()
            })
            .await;
        }
        Err(err) => {
            let _ = send(ServerFrame {
                id,
                err: Some(err.to_string()),
                ..Default::default()
            })
            .await;
        }
    }
}

/// How long an accepted socket may stay silent before it is closed.
///
/// Belt and braces under the handshake token check (contract §9.1): a client
/// that authenticated and then never sends an RPC frame is holding a
/// connection for no reason this protocol recognises. Control frames do not
/// count — tungstenite answers pings itself, and a client that only pings has
/// still not spoken RPC. The deadline guards the first frame only; an idle
/// subscriber after that is a normal viewport.
pub(crate) const FIRST_FRAME_DEADLINE: Duration = Duration::from_secs(5);

/// Accept WebSocket connections forever, serving each with `service`.
///
/// Token-less, and therefore fail-closed: no token file is written, the
/// acceptor checks against a value that exists only in this process, and
/// every dial is refused with `rpc: unauthenticated local client`. It exists
/// so callers that predate token auth still compile; an engine that wants
/// clients calls [`serve_ws_listener_with_token`] with the token it wrote
/// through [`auth::write_token`].
pub async fn serve_ws_listener(listener: TcpListener, service: Arc<dyn RpcService>) {
    tracing::warn!("rpc: serving the IPC port without a token file; every dial will be refused");
    serve_ws_listener_with_token(listener, service, auth::unshared()).await
}

/// Accept WebSocket connections forever, serving each with `service`, and
/// admit only handshakes that carry [`auth::HEADER`] equal to `token`.
pub async fn serve_ws_listener_with_token(
    listener: TcpListener,
    service: Arc<dyn RpcService>,
    token: SharedRpcToken,
) {
    serve_ws_listener_with(listener, service, token, FIRST_FRAME_DEADLINE).await
}

/// [`serve_ws_listener_with_token`] with an explicit first-frame deadline, so
/// a test can prove the idle close without waiting the production 5 s.
pub(crate) async fn serve_ws_listener_with(
    listener: TcpListener,
    service: Arc<dyn RpcService>,
    token: SharedRpcToken,
    first_frame_deadline: Duration,
) {
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                tracing::debug!(%peer, "rpc: connection accepted");
                tokio::spawn(serve_ws_socket(
                    stream,
                    service.clone(),
                    token.clone(),
                    first_frame_deadline,
                ));
            }
            Err(err) => {
                tracing::warn!(error = %err, "rpc: accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

async fn serve_ws_socket(
    stream: TcpStream,
    service: Arc<dyn RpcService>,
    token: SharedRpcToken,
    first_frame_deadline: Duration,
) {
    // Native viewports dial this socket with a bare `connect_async` and send
    // no `Origin` header. A browser always attaches `Origin` to a WebSocket
    // handshake and cannot forge or suppress it from script, and WebSockets
    // are exempt from the Same-Origin Policy — so only rejecting any handshake
    // that carries `Origin` keeps a page the user happens to visit from
    // reaching this local socket. Keep this check.
    //
    // Origin keeps browsers out; the token keeps other local users out. Both
    // are decided here, in the handshake, so an unauthenticated peer never
    // gets a socket to send a frame on. The token is read from the shared
    // handle per handshake, not captured, so a rotation is seen at once.
    //
    // The large `Err` (ErrorResponse) is the shape tungstenite's Callback
    // trait requires; it can't be boxed away here.
    #[allow(clippy::result_large_err)]
    let admit = |req: &HandshakeRequest, resp: HandshakeResponse| {
        if let Some(origin) = req.headers().get("origin") {
            tracing::warn!(
                origin = %String::from_utf8_lossy(origin.as_bytes()),
                "rpc: rejecting handshake carrying an Origin header (cross-origin browser dial)"
            );
            let mut err = ErrorResponse::new(Some("origin not allowed on local IPC".to_string()));
            *err.status_mut() = StatusCode::FORBIDDEN;
            return Err(err);
        }
        let presented = req.headers().get(auth::HEADER).map(|v| v.as_bytes());
        let authenticated = {
            let current = token
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            presented.is_some_and(|value| auth::token_matches(value, current.as_bytes()))
        };
        if !authenticated {
            tracing::warn!(
                header_present = presented.is_some(),
                "rpc: rejecting handshake without the current rpc-token"
            );
            let mut err = ErrorResponse::new(Some("rpc: unauthenticated local client".to_string()));
            *err.status_mut() = StatusCode::UNAUTHORIZED;
            return Err(err);
        }
        Ok(resp)
    };
    let ws = match tokio_tungstenite::accept_hdr_async(stream, admit).await {
        Ok(ws) => ws,
        Err(err) => {
            tracing::warn!(error = %err, "rpc: websocket handshake failed");
            return;
        }
    };
    let (mut sink, mut ws_stream) = ws.split();
    let (out_tx, mut out_rx) = mpsc::channel::<String>(256);
    let (in_tx, in_rx) = mpsc::channel::<String>(256);

    // Pump: socket <-> string channels. Ends when either side closes, or when
    // the peer has not sent its first RPC frame by the deadline.
    let pump = tokio::spawn(async move {
        let first_frame = tokio::time::sleep(first_frame_deadline);
        tokio::pin!(first_frame);
        let mut seen_frame = false;
        loop {
            tokio::select! {
                _ = &mut first_frame, if !seen_frame => {
                    tracing::warn!(
                        deadline_ms = first_frame_deadline.as_millis() as u64,
                        "rpc: closing accepted socket that sent no frame by the deadline"
                    );
                    let _ = sink.send(WsMessage::Close(None)).await;
                    break;
                }
                frame = out_rx.recv() => match frame {
                    Some(text) => {
                        if sink.send(WsMessage::Text(text)).await.is_err() {
                            break;
                        }
                    }
                    None => {
                        let _ = sink.send(WsMessage::Close(None)).await;
                        break;
                    }
                },
                message = ws_stream.next() => match message {
                    Some(Ok(WsMessage::Text(text))) => {
                        seen_frame = true;
                        if in_tx.send(text).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => {} // ping/pong/binary — ignored
                },
            }
        }
    });

    serve_connection(service, out_tx, in_rx).await;
    pump.abort();
}
