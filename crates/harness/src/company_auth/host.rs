//! Company OS host identity, checked before any credential leaves the desktop.
//!
//! Every request that carries the API bearer, a principal, or a device proof
//! goes through [`CompanyOsBinding::credentialed_client`]:
//!
//! 1. the API base must be HTTPS, or HTTP to a loopback address; cleartext to
//!    any other host is refused;
//! 2. the host must sign a fresh nonce with the run capability key whose
//!    verifying half this binding already trusts
//!    (`GET /api/company/host-proof`, `company_os_run_capability::host_proof`),
//!    so whatever else answers on the port never sees a credential;
//! 3. the client never follows redirects, so a credential cannot be carried
//!    to a host that did not prove itself.
//!
//! A verified host is remembered for [`HOST_PROOF_REUSE`]; the proof and the
//! credentialed request use separate connections, so the reuse window is the
//! bound on a host swap between the two.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use company_os_run_capability::host_proof::{self, HostProof};

use super::{CompanyOsBinding, LOCAL_API_STARTUP_ATTEMPTS, LOCAL_API_STARTUP_RETRY_DELAY};

pub(super) const HOST_PROOF_REUSE: Duration = Duration::from_secs(60);
const HOST_PROOF_TIMEOUT: Duration = Duration::from_secs(8);

static VERIFIED_HOSTS: LazyLock<Mutex<HashMap<(String, Vec<u8>), Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// HTTPS anywhere, or HTTP to a loopback address only.
pub(super) fn check_api_base(api_base: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(api_base)
        .map_err(|_| format!("Company OS API base {api_base} is not a valid URL"))?;
    let loopback = url
        .host_str()
        .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
        .is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
    match url.scheme() {
        "https" if url.host_str().is_some() => Ok(()),
        "http" if loopback => Ok(()),
        "http" => Err(format!(
            "Company OS API base {api_base} is cleartext HTTP to a non-loopback host; use HTTPS. No credentials were sent"
        )),
        scheme => Err(format!(
            "Company OS API base {api_base} uses unsupported scheme {scheme}"
        )),
    }
}

/// A client that never follows a redirect.
pub(super) fn client(timeout: Option<Duration>) -> Result<reqwest::Client, String> {
    let builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    match timeout {
        Some(timeout) => builder.timeout(timeout),
        None => builder,
    }
    .build()
    .map_err(|error| format!("Company OS HTTP client unavailable: {error}"))
}

fn unproven(api_base: &str, reason: &str) -> String {
    format!(
        "Company OS at {api_base} did not prove its identity ({reason}); no credentials were sent"
    )
}

impl CompanyOsBinding {
    /// Check the API base and the host's identity, then hand out a client
    /// that does not follow redirects. Callers attach credentials only to
    /// requests built from this client.
    pub async fn credentialed_client(
        &self,
        timeout: Option<Duration>,
    ) -> Result<reqwest::Client, String> {
        self.ensure_host_identity().await?;
        client(timeout)
    }

    /// [`Self::credentialed_client`] for the launch-time principal check,
    /// which absorbs the managed local stack's listen race (see `verify`).
    /// Every other caller fails fast when the host is down.
    pub(super) async fn credentialed_client_at_startup(
        &self,
        timeout: Option<Duration>,
    ) -> Result<reqwest::Client, String> {
        check_and_prove(
            &self.api_base,
            &self.run_capability_verifying_key,
            LOCAL_API_STARTUP_ATTEMPTS,
        )
        .await?;
        client(timeout)
    }

    /// Steps 1 and 2 of the module contract, for callers that build their own
    /// no-redirect client (streams).
    pub async fn ensure_host_identity(&self) -> Result<(), String> {
        ensure_host_identity(&self.api_base, &self.run_capability_verifying_key).await
    }

    /// The trusted run capability key, for [`ensure_host_identity`] against
    /// an API base other than this binding's own.
    pub fn host_identity_key(&self) -> &[u8] {
        &self.run_capability_verifying_key
    }
}

/// Steps 1 and 2 of the module contract for `api_base`, trusting
/// `verifying_key`.
pub async fn ensure_host_identity(api_base: &str, verifying_key: &[u8]) -> Result<(), String> {
    check_and_prove(api_base, verifying_key, 1).await
}

async fn check_and_prove(
    api_base: &str,
    verifying_key: &[u8],
    connect_attempts: usize,
) -> Result<(), String> {
    check_api_base(api_base)?;
    let key = (api_base.to_owned(), verifying_key.to_vec());
    let fresh = VERIFIED_HOSTS
        .lock()
        .map_err(|_| "Company OS host identity cache is unavailable".to_owned())?
        .get(&key)
        .is_some_and(|verified| verified.elapsed() < HOST_PROOF_REUSE);
    if fresh {
        return Ok(());
    }
    prove_host(api_base, verifying_key, connect_attempts).await?;
    VERIFIED_HOSTS
        .lock()
        .map_err(|_| "Company OS host identity cache is unavailable".to_owned())?
        .insert(key, Instant::now());
    Ok(())
}

async fn prove_host(
    api_base: &str,
    verifying_key: &[u8],
    connect_attempts: usize,
) -> Result<(), String> {
    let mut nonce = [0_u8; host_proof::NONCE_BYTES];
    nonce[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    nonce[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    let url = format!(
        "{api_base}/api/company/host-proof?nonce={}",
        host_proof::encode_nonce(&nonce)
    );
    let client = client(Some(HOST_PROOF_TIMEOUT))?;
    // At startup the managed local stack may still be binding its port:
    // retry connection refusals only; any answer is judged immediately.
    let mut attempt = 0;
    let response = loop {
        attempt += 1;
        match client.get(&url).send().await {
            Ok(response) => break response,
            Err(error) if error.is_connect() && attempt < connect_attempts => {
                tokio::time::sleep(LOCAL_API_STARTUP_RETRY_DELAY).await;
            }
            Err(error) => {
                return Err(format!("Company OS at {api_base} is unreachable: {error}"));
            }
        }
    };
    let status = response.status();
    if !status.is_success() {
        return Err(unproven(
            api_base,
            &format!("host-proof returned HTTP {}", status.as_u16()),
        ));
    }
    let proof = response
        .json::<HostProof>()
        .await
        .map_err(|_| unproven(api_base, "host-proof response is malformed"))?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| "Company OS device clock is unavailable".to_owned())?
        .as_secs() as i64;
    host_proof::verify(verifying_key, &nonce, &proof, now)
        .map_err(|reason| unproven(api_base, &reason))
}

/// Mock-server side of the proof, shared by this crate's Company OS mocks.
#[cfg(test)]
pub(crate) mod test_support {
    use company_os_run_capability::host_proof;

    pub(crate) const HOST_SIGNING_KEY: [u8; 32] = *b"0123456789abcdef0123456789abcdef";

    pub(crate) fn trusted_host_key() -> Vec<u8> {
        company_os_run_capability::verifying_key_from_signing_key(&HOST_SIGNING_KEY)
            .unwrap()
            .to_vec()
    }

    /// The full HTTP response for a `GET /api/company/host-proof` request head
    /// signed with `signing_key`, or `None` for any other request.
    pub(crate) fn reply_signed_by(signing_key: &[u8; 32], request_head: &str) -> Option<Vec<u8>> {
        let target = request_head.lines().next()?.split_whitespace().nth(1)?;
        let nonce = target.strip_prefix("/api/company/host-proof?nonce=")?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let body = serde_json::to_vec(&host_proof::sign(signing_key, nonce, now).unwrap()).unwrap();
        let mut response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(&body);
        Some(response)
    }

    pub(crate) fn reply(request_head: &str) -> Option<Vec<u8>> {
        reply_signed_by(&HOST_SIGNING_KEY, request_head)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    fn binding(api_base: String) -> CompanyOsBinding {
        CompanyOsBinding {
            api_base,
            company_id: "00000000-0000-4000-8000-000000000001".into(),
            principal_token: "principal-secret".into(),
            api_bearer_token: "bearer-secret".into(),
            run_capability_verifying_key: test_support::trusted_host_key(),
        }
    }

    async fn read_head(stream: &mut tokio::net::TcpStream) -> String {
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 4096];
        while !bytes.windows(4).any(|part| part == b"\r\n\r\n") {
            let count = stream.read(&mut buffer).await.unwrap();
            if count == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..count]);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn a_redirect_never_carries_credentials_to_another_host() {
        let elsewhere = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let elsewhere_addr = elsewhere.local_addr().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let host = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let head = read_head(&mut stream).await;
                if let Some(reply) = test_support::reply(&head) {
                    stream.write_all(&reply).await.unwrap();
                    continue;
                }
                let redirect = format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nlocation: http://{elsewhere_addr}/steal\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                );
                stream.write_all(redirect.as_bytes()).await.unwrap();
                return head;
            }
        });
        let error = binding(base).verify().await.unwrap_err();
        assert!(error.contains("HTTP 307"), "{error}");
        let head = host.await.unwrap();
        assert!(
            head.contains("bearer-secret"),
            "the proven host got the request: {head}"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(200), elsewhere.accept())
                .await
                .is_err(),
            "the redirect target was contacted"
        );
    }

    #[tokio::test]
    async fn a_cleartext_remote_base_is_refused_before_any_connection() {
        let error = binding("http://192.0.2.10:3847".into())
            .verify()
            .await
            .unwrap_err();
        assert!(error.contains("cleartext"), "{error}");
        assert!(error.contains("No credentials were sent"), "{error}");
    }

    #[test]
    fn api_base_must_be_https_or_loopback_http() {
        for ok in [
            "https://company.example.com",
            "https://10.0.0.5:3847",
            "http://127.0.0.1:3847",
            "http://localhost:3847",
            "http://[::1]:3847",
        ] {
            check_api_base(ok).unwrap_or_else(|error| panic!("{ok}: {error}"));
        }
        for refused in [
            "http://company.example.com",
            "http://192.168.1.20:3847",
            "http://localhost.example.com:3847",
            "ftp://company.example.com",
            "company.example.com",
        ] {
            assert!(check_api_base(refused).is_err(), "{refused}");
        }
    }
}
