//! Company OS run admission that survives a missing or dropped response.
//!
//! reqwest reports three different failures as the same bare
//! `error sending request for url (...)`: nothing listening on
//! `127.0.0.1:3847` (a launchd restore or restart), the server dropping the
//! connection mid-request, and the client timeout firing while admission
//! waits on a company lock. In the last two the run may already be admitted.
//!
//! [`send_admission`] resends the identical idempotent request, waiting on
//! `GET /api/company/health` between attempts instead of sleeping blind, and
//! reports the full error source chain when it gives up.

use std::error::Error as StdError;
use std::fmt;
use std::future::Future;
use std::time::Duration;

/// How long to wait for Company OS and how many times to send.
#[derive(Clone, Debug)]
pub struct ReadinessPolicy {
    /// Public readiness probe: 200 once the API and Postgres are up.
    pub health_url: String,
    /// Total time to wait for readiness across all attempts.
    pub ready_within: Duration,
    /// Sends of the admission request, including the first.
    pub max_attempts: u32,
}

impl ReadinessPolicy {
    /// Defaults for a Company OS API base such as `http://127.0.0.1:3847`.
    pub fn for_api_base(api_base: &str) -> Self {
        Self {
            health_url: format!("{}/api/company/health", api_base.trim_end_matches('/')),
            ready_within: Duration::from_secs(30),
            max_attempts: 3,
        }
    }
}

/// Admission failed without any HTTP response from Company OS.
#[derive(Debug)]
pub struct AdmissionTransportError {
    pub attempts: u32,
    /// The last request's error with every `source()` joined by `": "`.
    pub chain: String,
    /// Gave up because the health probe never answered 200 in time, rather
    /// than because the attempts ran out.
    pub not_ready: bool,
}

impl fmt::Display for AdmissionTransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = if self.not_ready {
            "Company OS did not become ready"
        } else {
            "no response from Company OS"
        };
        write!(
            f,
            "{state} after {} attempt(s): {}",
            self.attempts, self.chain
        )
    }
}

impl StdError for AdmissionTransportError {}

/// `err` followed by each of its sources, joined by `": "`.
///
/// reqwest's own `Display` (and `{:#}`) stops at "error sending request for
/// url (...)"; the actionable part ("tcp connect error: Connection refused")
/// lives only in the source chain.
pub fn error_chain(err: &(dyn StdError + 'static)) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !out.ends_with(&text) {
            out.push_str(": ");
            out.push_str(&text);
        }
        source = cause.source();
    }
    out
}

/// Send an admission request, waiting for Company OS when it is unreachable.
///
/// `send` builds and sends the request; it is called once per attempt and
/// must send the same idempotent request every time (for run admission, the
/// same `external_run_id`, which the server deduplicates), because a timed-out
/// or dropped attempt may already have been applied. Any HTTP response,
/// including 4xx/5xx, is returned unchanged: the server answered, so the
/// caller handles it as before. Only transport failures are retried.
pub async fn send_admission<F, Fut>(
    client: &reqwest::Client,
    policy: &ReadinessPolicy,
    mut send: F,
) -> Result<reqwest::Response, AdmissionTransportError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<reqwest::Response, reqwest::Error>>,
{
    let deadline = tokio::time::Instant::now() + policy.ready_within;
    let mut attempts = 0;
    loop {
        attempts += 1;
        let err = match send().await {
            Ok(response) => return Ok(response),
            Err(err) => err,
        };
        let give_up = |not_ready| AdmissionTransportError {
            attempts,
            chain: error_chain(&err),
            not_ready,
        };
        if attempts >= policy.max_attempts {
            return Err(give_up(false));
        }
        if !wait_until_ready(client, &policy.health_url, deadline).await {
            return Err(give_up(true));
        }
    }
}

/// Poll the health probe with backoff until it answers 200 or `deadline`.
async fn wait_until_ready(
    client: &reqwest::Client,
    health_url: &str,
    deadline: tokio::time::Instant,
) -> bool {
    let mut delay = Duration::from_millis(200);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return false;
        }
        let probe = client
            .get(health_url)
            .timeout(remaining.min(Duration::from_secs(2)))
            .send()
            .await;
        if probe.is_ok_and(|response| response.status().is_success()) {
            return true;
        }
        tokio::time::sleep(delay.min(remaining)).await;
        delay = (delay * 2).min(Duration::from_secs(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const HEALTH_OK: &str = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok";

    /// What the fake Company OS does with one admission request.
    #[derive(Clone, Copy)]
    enum Admit {
        Status(u16),
        /// Read the request, then close without answering.
        HangUp,
    }

    /// Serve `GET /api/company/health` with 200 and count `POST /agent-runs`.
    fn serve(listener: TcpListener, admit: Admit, admissions: Arc<AtomicU32>) {
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                answer(stream, admit, &admissions).await;
            }
        });
    }

    async fn answer(mut stream: TcpStream, admit: Admit, admissions: &AtomicU32) {
        let request = read_head(&mut stream).await;
        let reply = if request.starts_with("GET /api/company/health") {
            HEALTH_OK.to_owned()
        } else {
            admissions.fetch_add(1, Ordering::SeqCst);
            let Admit::Status(status) = admit else {
                return;
            };
            format!("HTTP/1.1 {status} Response\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
        };
        let _ = stream.write_all(reply.as_bytes()).await;
    }

    /// The request line and headers; test requests carry no body.
    async fn read_head(stream: &mut TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 4096];
        while !bytes.windows(4).any(|part| part == b"\r\n\r\n") {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(count) => bytes.extend_from_slice(&buffer[..count]),
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// A loopback port with nothing listening on it.
    fn free_addr() -> std::net::SocketAddr {
        let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        reservation.local_addr().unwrap()
    }

    async fn admit(
        base: &str,
        ready_within: Duration,
    ) -> Result<reqwest::Response, AdmissionTransportError> {
        let client = reqwest::Client::new();
        let policy = ReadinessPolicy {
            ready_within,
            ..ReadinessPolicy::for_api_base(base)
        };
        let url = format!("{base}/agent-runs");
        send_admission(&client, &policy, || client.post(&url).send()).await
    }

    #[tokio::test]
    async fn waits_for_a_server_that_starts_late_and_admits_once() {
        let address = free_addr();
        let admissions = Arc::new(AtomicU32::new(0));
        let counted = admissions.clone();
        let late_start = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(700)).await;
            serve(
                TcpListener::bind(address).await.unwrap(),
                Admit::Status(201),
                counted,
            );
        });

        let response = admit(&format!("http://{address}"), Duration::from_secs(10))
            .await
            .expect("admission must succeed once Company OS is listening");
        late_start.await.unwrap();

        assert_eq!(response.status(), reqwest::StatusCode::CREATED);
        assert_eq!(
            admissions.load(Ordering::SeqCst),
            1,
            "exactly one admission"
        );
    }

    #[tokio::test]
    async fn reports_the_connect_cause_when_company_os_never_comes_up() {
        let error = admit(
            &format!("http://{}", free_addr()),
            Duration::from_millis(600),
        )
        .await
        .expect_err("nothing is listening");

        let message = error.to_string();
        assert!(error.not_ready, "{message}");
        assert!(
            message.starts_with("Company OS did not become ready"),
            "{message}"
        );
        // The OS words the refused connect differently: "Connection refused"
        // on Unix, WSAECONNREFUSED ("actively refused", os error 10061) on
        // Windows. Either way the cause must reach the message.
        let refused = if cfg!(windows) {
            "(os error 10061)"
        } else {
            "Connection refused"
        };
        assert!(message.contains(refused), "cause must be named: {message}");
    }

    #[tokio::test]
    async fn an_http_error_is_returned_unchanged_and_not_retried() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let admissions = Arc::new(AtomicU32::new(0));
        serve(listener, Admit::Status(400), admissions.clone());

        let response = admit(&base, Duration::from_secs(5))
            .await
            .expect("an HTTP answer is not a transport failure");

        assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
        assert_eq!(admissions.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_dropped_request_is_resent_until_attempts_run_out() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let admissions = Arc::new(AtomicU32::new(0));
        serve(listener, Admit::HangUp, admissions.clone());

        let error = admit(&base, Duration::from_secs(5))
            .await
            .expect_err("the server never answers an admission");

        assert_eq!(error.attempts, 3, "{error}");
        assert_eq!(admissions.load(Ordering::SeqCst), 3);
        assert!(!error.not_ready, "{error}");
        assert!(
            error.to_string().starts_with("no response from Company OS"),
            "a dropped connection is not a readiness failure: {error}"
        );
        assert!(
            error
                .to_string()
                .contains("connection closed before message completed"),
            "cause must be named: {error}"
        );
    }
}
