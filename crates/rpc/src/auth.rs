//! Loopback RPC token auth (contract §9.1).
//!
//! The IPC socket binds `127.0.0.1` and [`crate::serve_ws_listener`] already
//! refuses any handshake that carries `Origin`, which keeps browser pages out.
//! It does nothing about other *users* on a shared machine: anything that can
//! open a TCP connection to the port could otherwise speak RPC. So the engine
//! writes a fresh random token into `{data_dir}/rpc-token` (0600) every time it
//! binds the port, and every dial must present it in the [`HEADER`] header or
//! the handshake fails with 401 before a single frame is read.
//!
//! Reading the file is gated by the data dir's uid, nothing more: the token is
//! uid-bound authority, not protection from same-user malware. UI copy must not
//! claim more (contract §16, row 6).

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::{Arc, RwLock};

use rand::RngCore;

pub use crate::client::connect_ws_with_token;
pub use crate::server::serve_ws_listener_with_token;

/// The handshake header every loopback dial must carry.
pub const HEADER: &str = "x-company-os-rpc-token";

/// File name under the data dir; §2 layout.
pub const TOKEN_FILE: &str = "rpc-token";

const TOKEN_BYTES: usize = 32;

/// The token the acceptor checks against. A live handle rather than a `String`
/// so a future rotation without an engine restart needs no signature change
/// (arc-swap is not in the lockfile; a std `RwLock` read is the lightest thing
/// a synchronous handshake callback can take).
pub type SharedRpcToken = Arc<RwLock<String>>;

/// A freshly written token. Holds the hex value; `Debug` never prints it.
pub struct RpcToken {
    hex: String,
}

impl RpcToken {
    /// The hex value, exactly as written to the file.
    pub fn as_str(&self) -> &str {
        &self.hex
    }

    /// Hand the value to the acceptor.
    pub fn into_shared(self) -> SharedRpcToken {
        Arc::new(RwLock::new(self.hex))
    }
}

impl fmt::Debug for RpcToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RpcToken(<redacted>)")
    }
}

/// Write a new token to `{data_dir}/rpc-token` and return it.
///
/// Called at IPC bind, so every engine start rotates the token and any client
/// still holding the previous one is refused on its next dial. 0600 from the
/// first byte (the temp file is created with that mode, not chmod'ed after)
/// and temp+rename so a reader never sees a half-written value.
pub fn write_token(data_dir: &Path) -> io::Result<RpcToken> {
    let hex = random_hex();
    let path = data_dir.join(TOKEN_FILE);
    let tmp = data_dir.join(format!("{TOKEN_FILE}.tmp"));
    write_private(&tmp, hex.as_bytes())?;
    std::fs::rename(&tmp, &path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(RpcToken { hex })
}

/// Read the token a running engine wrote. Callers dial with
/// [`connect_ws_with_token`]; a missing file means no engine has bound the
/// port since this data dir was created (or it predates token auth).
pub fn read_token(data_dir: &Path) -> io::Result<String> {
    let raw = std::fs::read_to_string(data_dir.join(TOKEN_FILE))?;
    let token = raw.trim();
    if token.len() != TOKEN_BYTES * 2 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{TOKEN_FILE} is not a {TOKEN_BYTES}-byte hex token"),
        ));
    }
    Ok(token.to_string())
}

/// Dial the engine that owns `data_dir` with its current per-start token.
///
/// This is the production client seam for local engine IPC. Keeping the file
/// read and authenticated handshake together prevents a new CLI or viewport
/// from accidentally falling back to the token-less generic WebSocket dialer.
pub async fn connect_engine_ws(
    url: &str,
    data_dir: &Path,
) -> Result<crate::RpcClient, crate::RpcError> {
    let token = read_token(data_dir).map_err(|error| {
        crate::RpcError::Transport(format!(
            "rpc-token unavailable in the engine data directory: {error}"
        ))
    })?;
    connect_ws_with_token(url, &token).await
}

/// A token that exists only in this process, for a listener nobody was handed
/// a file for: every dial is refused, which is the fail-closed shape of the
/// token-less [`crate::serve_ws_listener`].
pub(crate) fn unshared() -> SharedRpcToken {
    Arc::new(RwLock::new(random_hex()))
}

/// Compare a presented header value to the current token without an early
/// exit on the first differing byte. Loopback timing is a weak channel, but
/// the constant-time fold costs nothing.
pub(crate) fn token_matches(presented: &[u8], current: &[u8]) -> bool {
    if presented.len() != current.len() {
        return false;
    }
    presented
        .iter()
        .zip(current)
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

fn random_hex() -> String {
    let mut bytes = [0u8; TOKEN_BYTES];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Write a file readable only by the owner (0600). On non-unix targets a plain
/// write; Windows is Phase 4 (§13).
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        // A leftover temp file keeps its old mode through OpenOptions — enforce 0600 anyway.
        file.set_permissions(PermissionsExt::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    use super::*;
    use crate::server::{FIRST_FRAME_DEADLINE, serve_ws_listener_with};
    use crate::{RpcError, RpcReply, RpcService, connect_ws, serve_ws_listener};

    struct Echo;

    #[async_trait]
    impl RpcService for Echo {
        async fn handle(
            &self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<RpcReply, RpcError> {
            match method {
                "Echo" => Ok(RpcReply::Value(params)),
                other => Err(RpcError::UnknownMethod(other.into())),
            }
        }
    }

    /// Bind an ephemeral port and serve `Echo` behind `token` with the
    /// production first-frame deadline.
    async fn serve(token: SharedRpcToken) -> u16 {
        serve_with_deadline(token, FIRST_FRAME_DEADLINE).await
    }

    async fn serve_with_deadline(token: SharedRpcToken, deadline: Duration) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(serve_ws_listener_with(
            listener,
            Arc::new(Echo),
            token,
            deadline,
        ));
        port
    }

    #[tokio::test]
    async fn handshake_without_token_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let token = write_token(dir.path()).unwrap();
        let port = serve(token.into_shared()).await;
        let url = format!("ws://127.0.0.1:{port}");

        // The public dialer surfaces the exact contract string.
        let err = connect_ws(&url)
            .await
            .err()
            .expect("token-less dial must fail");
        assert_eq!(
            err.to_string(),
            "transport: rpc: unauthenticated local client",
            "the rejection body must be the contract's exact string"
        );

        // And on the wire it is a 401 with that body — decided in the
        // handshake, so the client never gets to send a frame.
        let raw = tokio_tungstenite::connect_async(&url).await;
        match raw {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                assert_eq!(resp.status().as_u16(), 401, "status must be 401");
                let body = resp.body().as_deref().unwrap_or_default();
                assert_eq!(
                    std::str::from_utf8(body).unwrap(),
                    "rpc: unauthenticated local client"
                );
            }
            other => panic!("expected an HTTP 401 handshake error, got {other:?}"),
        }

        // A wrong token is the same refusal as no token.
        let err = connect_ws_with_token(&url, &"0".repeat(64))
            .await
            .err()
            .expect("wrong token must fail");
        assert_eq!(
            err.to_string(),
            "transport: rpc: unauthenticated local client"
        );
    }

    #[tokio::test]
    async fn handshake_with_token_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let written = write_token(dir.path()).unwrap();
        let expected = written.as_str().to_string();
        let port = serve(written.into_shared()).await;

        // A CLI verb reads the file the engine wrote, never the in-memory value.
        let token = read_token(dir.path()).unwrap();
        assert_eq!(
            token, expected,
            "read_token must return what write_token wrote"
        );

        let client = connect_ws_with_token(&format!("ws://127.0.0.1:{port}"), &token)
            .await
            .expect("dial with the file's token must succeed");
        let echoed = client
            .call("Echo", serde_json::json!("hello"))
            .await
            .unwrap();
        assert_eq!(echoed, serde_json::json!("hello"));
    }

    #[tokio::test]
    async fn engine_client_reads_current_data_dir_token() {
        let dir = tempfile::tempdir().unwrap();
        let written = write_token(dir.path()).unwrap();
        let port = serve(written.into_shared()).await;
        let url = format!("ws://127.0.0.1:{port}");

        let client = connect_engine_ws(&url, dir.path())
            .await
            .expect("the engine client must authenticate from the data-dir token");
        let echoed = client
            .call("Echo", serde_json::json!("current"))
            .await
            .unwrap();
        assert_eq!(echoed, serde_json::json!("current"));

        let missing = tempfile::tempdir().unwrap();
        let error = connect_engine_ws(&url, missing.path())
            .await
            .err()
            .expect("a client without the engine data-dir token must fail closed");
        assert!(
            error
                .to_string()
                .contains("rpc-token unavailable in the engine data directory"),
            "missing token error must identify the recoverable local cause: {error}"
        );
    }

    #[tokio::test]
    async fn origin_still_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let token = write_token(dir.path()).unwrap();
        let value = token.as_str().to_string();
        let port = serve(token.into_shared()).await;

        // A valid token does not rescue a browser dial: Origin is refused first.
        let mut req = format!("ws://127.0.0.1:{port}")
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert("origin", "https://evil.example".parse().unwrap());
        req.headers_mut().insert(HEADER, value.parse().unwrap());
        match tokio_tungstenite::connect_async(req).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => {
                assert_eq!(resp.status().as_u16(), 403, "Origin is a 403, not a 401");
                let body = resp.body().as_deref().unwrap_or_default();
                assert_eq!(
                    std::str::from_utf8(body).unwrap(),
                    "origin not allowed on local IPC"
                );
            }
            other => panic!("expected an HTTP 403 handshake error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn token_file_is_0600_and_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let first = write_token(dir.path()).unwrap();
        let path = dir.path().join(TOKEN_FILE);
        assert_eq!(read_token(dir.path()).unwrap(), first.as_str());
        assert!(
            !path.with_extension("tmp").exists() && !dir.path().join("rpc-token.tmp").exists(),
            "temp file must be renamed away"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "rpc-token must be 0600, got {mode:o}");
        }

        // A second engine start rewrites the file with a different value…
        let second = write_token(dir.path()).unwrap();
        assert_ne!(
            first.as_str(),
            second.as_str(),
            "each engine start must rotate"
        );
        assert_eq!(read_token(dir.path()).unwrap(), second.as_str());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "rotation must keep 0600, got {mode:o}");
        }

        // …and a client that cached the old one is refused by the new engine.
        let stale = first.as_str().to_string();
        let port = serve(second.into_shared()).await;
        let url = format!("ws://127.0.0.1:{port}");
        let err = connect_ws_with_token(&url, &stale)
            .await
            .err()
            .expect("a token from the previous engine start must be refused");
        assert_eq!(
            err.to_string(),
            "transport: rpc: unauthenticated local client"
        );
        connect_ws_with_token(&url, &read_token(dir.path()).unwrap())
            .await
            .expect("the current file's token must be accepted");
    }

    #[tokio::test]
    async fn token_less_listener_fails_closed() {
        // The signature-compatible wrapper has no file to hand out, so no
        // client can ever satisfy it — including one guessing the header.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(serve_ws_listener(listener, Arc::new(Echo)));
        let url = format!("ws://127.0.0.1:{port}");
        let err = connect_ws(&url).await.err().expect("must be refused");
        assert_eq!(
            err.to_string(),
            "transport: rpc: unauthenticated local client"
        );
        let err = connect_ws_with_token(&url, &"a".repeat(64))
            .await
            .err()
            .expect("must be refused");
        assert_eq!(
            err.to_string(),
            "transport: rpc: unauthenticated local client"
        );
    }

    #[tokio::test]
    async fn read_token_rejects_malformed_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_token(dir.path()).unwrap_err().kind(),
            io::ErrorKind::NotFound,
            "no engine has written a token yet"
        );
        std::fs::write(dir.path().join(TOKEN_FILE), "not-hex\n").unwrap();
        assert_eq!(
            read_token(dir.path()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[tokio::test]
    async fn idle_socket_closes_after_5s() {
        assert_eq!(
            FIRST_FRAME_DEADLINE,
            Duration::from_secs(5),
            "contract §9.1: an accepted socket that sends no frame within 5 s is closed"
        );

        // Real sockets and paused time do not mix (auto-advance fires the dial
        // timeout), so the deadline is shortened for the test instead.
        let deadline = Duration::from_millis(300);
        let dir = tempfile::tempdir().unwrap();
        let token = write_token(dir.path()).unwrap();
        let value = token.as_str().to_string();
        let port = serve_with_deadline(token.into_shared(), deadline).await;
        let url = format!("ws://127.0.0.1:{port}");

        // A client that authenticates and then says nothing is dropped.
        let mut req = url.clone().into_client_request().unwrap();
        req.headers_mut().insert(HEADER, value.parse().unwrap());
        let started = std::time::Instant::now();
        let (mut ws, _) = tokio_tungstenite::connect_async(req)
            .await
            .expect("handshake with the token succeeds");
        let ended = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("the server must close the idle socket, not hold it open");
        assert!(
            matches!(ended, None | Some(Ok(WsMessage::Close(_))) | Some(Err(_))),
            "expected a close, got {ended:?}"
        );
        let elapsed = started.elapsed();
        assert!(
            elapsed >= deadline,
            "closed after {elapsed:?}, before the {deadline:?} deadline"
        );

        // A client that sends its first frame in time keeps the socket for
        // as long as it likes: the deadline guards the first frame only.
        let client = connect_ws_with_token(&url, &value).await.unwrap();
        client.call("Echo", serde_json::json!(1)).await.unwrap();
        tokio::time::sleep(deadline * 2).await;
        let echoed = client.call("Echo", serde_json::json!(2)).await.unwrap();
        assert_eq!(echoed, serde_json::json!(2));
    }
}
