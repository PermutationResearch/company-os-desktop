//! Company OS Desktop release checking and self-update, shared by the engine,
//! the `company-os-desktop update` CLI, and the UI.
//! (the sidebar update strip + macOS bundle swap).
//!
//! Release layout (see `.github/workflows/release.yml` and `edge/src/install.sh`):
//! artifacts live in the `comet-native-releases` R2 bucket, served pre-auth at
//! `{edge}/releases/*`. Signed metadata (management-plane contract §4):
//! `releases/<channel>/manifest.json` + `.sig` (Ed25519 under the keys in
//! [`signing`]), `releases/manifests/<ver>.json` + `.sig` for pinned versions,
//! and the hash-chained `releases/release-log.jsonl` ([`release_log`]).
//! `latest.txt` is never consulted. The overlap release is over: an unsigned
//! v1 manifest (no `schema`) is refused ([`ACCEPT_UNSIGNED_V1_MANIFEST`]), and
//! the feed itself must be HTTPS ([`validate_release_feed`]).
//!
//! Install kinds and their update paths:
//! - **Managed** (`~/.company-os-desktop/app/<ver>` + `current` symlink — the
//!   installer): download the headless tarball into a new versioned dir, flip
//!   the symlink, restart the service. Same flow the installer script performs,
//!   natively.
//! - **MacApp** (running out of an app bundle): download the app tarball, swap the
//!   bundle directory, relaunch. Driven by the UI.
//! - **WindowsPortable** (the Windows installer or portable zip — both carry
//!   `zeron-update.json`): swap the executable in place. Driven by the UI.
//! - **Unmanaged** (source builds, hand-copied binaries): report only — the
//!   UI's advisory strip links to [`RELEASES_PAGE`].
//!
//! Desktop installs download as soon as a release is seen and install either
//! on "Restart to update" or when the app next quits, so an app nobody
//! restarts deliberately still lands on the new version at its next launch.

pub mod policy;
pub mod release_log;
pub mod signing;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, bail};
use futures::StreamExt as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt as _;
use tokio::sync::watch;

pub use policy::{PIN_NOT_IN_LOG, ReleaseDecision, UpdateChannel, UpdatePolicy, evaluate_release};
pub use release_log::{
    ReleaseLog, ReleaseLogLine, check_not_rollback, load_seen_head, parse_and_verify,
    store_seen_head,
};
pub use signing::{
    MANIFEST_SCHEMA_V2, PINNED_RELEASE_KEYS, PINNED_TEAM_ID, PinnedKey, SigningError,
    VerifiedManifest, key_id, verify_manifest,
};
#[cfg(windows)]
pub mod windows;

/// The version compiled into this binary (the workspace version).
pub const fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Overlap release (N, §4.5) is over: a manifest without `schema` is v1 and
/// ships no signature, and it is refused. Every manifest must verify against a
/// pinned release key before anything is downloaded, staged or executed.
pub const ACCEPT_UNSIGNED_V1_MANIFEST: bool = false;

/// Background check cadence.
const CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);
/// Retry sooner after a failed check (offline boot, transient edge error).
const CHECK_RETRY: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// First check waits out engine boot (room joins, doc re-sync).
const CHECK_INITIAL_DELAY: std::time::Duration = std::time::Duration::from_secs(20);
/// While an auto-apply is deferred behind active sessions, re-probe idleness
/// this often.
const IDLE_RECHECK: Duration = Duration::from_secs(5 * 60);
/// A staged binary must answer `--version` within this window.
const STAGED_VERSION_TIMEOUT: Duration = Duration::from_secs(30);
/// Release metadata is tiny. Bound both its buffered size and total transfer
/// time so a compromised or misconfigured public feed cannot hold a checker
/// forever or make every local install buffer an unbounded response.
const RELEASE_METADATA_MAX_BYTES: usize = 1024 * 1024;
const RELEASE_METADATA_TIMEOUT: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------------------
// Release metadata
// ---------------------------------------------------------------------------

/// `{edge}/releases/<channel>/manifest.json` — written and signed by the
/// release workflow (§4.1). v1 manifests (overlap release only) carry just
/// `version` and `files`; every v2 field defaults so both parse.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// [`MANIFEST_SCHEMA_V2`] for signed manifests; empty for v1.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub schema: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub channel: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub published_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expires_at: String,
    /// Installs older than this are updated even when `auto_apply` is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_version_min: Option<String>,
    /// Which pinned key signed the bytes (`signing::key_id`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_id: String,
    /// Artifact file name → metadata. Empty for pre-manifest releases —
    /// downloads then skip checksum verification (with a log).
    #[serde(default)]
    pub files: BTreeMap<String, FileMeta>,
}

impl Manifest {
    pub fn is_v2(&self) -> bool {
        self.schema == MANIFEST_SCHEMA_V2
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FileMeta {
    #[serde(default)]
    pub sha256: Option<String>,
    /// Exact byte length; a download that differs is discarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// Artifact-name platform pair matching the packaging scripts. Unsupported
/// updater targets retain their real OS name rather than impersonating Linux.
pub fn platform_key() -> (&'static str, &'static str) {
    let os = std::env::consts::OS;
    let arch = match (os, std::env::consts::ARCH) {
        ("macos", "aarch64") => "arm64",
        (_, arch) => arch,
    };
    (os, arch)
}

fn managed_updates_supported(os: &str) -> bool {
    matches!(os, "linux" | "macos")
}

fn require_managed_update_platform() -> anyhow::Result<()> {
    if !managed_updates_supported(std::env::consts::OS) {
        bail!(
            "managed updates are not supported on {}",
            std::env::consts::OS
        );
    }
    Ok(())
}

fn require_mac_app_update_platform() -> anyhow::Result<()> {
    if std::env::consts::OS != "macos" {
        bail!(
            "macOS app updates are not supported on {}",
            std::env::consts::OS
        );
    }
    Ok(())
}

/// Company OS Desktop headless/CLI tarball (Linux CI builds).
pub fn headless_artifact(version: &str) -> String {
    let (os, arch) = platform_key();
    format!("company-os-desktop-{version}-{os}-{arch}.tar.gz")
}

/// Company OS Desktop macOS app update payload.
pub fn mac_app_artifact(version: &str) -> String {
    let (_, arch) = platform_key();
    format!("company-os-desktop-{version}-macos-{arch}-app.tar.gz")
}

fn parse_version(v: &str) -> Option<Vec<u64>> {
    let nums: Vec<u64> = v
        .trim()
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    (!nums.is_empty()).then_some(nums)
}

/// Strictly-newer dotted-numeric compare (`0.1.10` > `0.1.9` > `0.1`).
/// Unparseable versions never count as newer — garbage metadata must not
/// trigger an update loop.
pub fn version_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Fetching release metadata
// ---------------------------------------------------------------------------

/// Fetch and verify the release `policy` selects: the pinned version's own
/// manifest, else the channel manifest. A v2 manifest must verify under a
/// pinned key (`verify: <SigningError>` otherwise); an unsigned v1 manifest is
/// refused while [`ACCEPT_UNSIGNED_V1_MANIFEST`] is false. The feed must pass
/// [`validate_release_feed`]. `latest.txt` is never read.
pub async fn fetch_manifest(
    edge_url: &str,
    policy: &UpdatePolicy,
) -> anyhow::Result<VerifiedManifest> {
    validate_release_feed(edge_url)?;
    let base = edge_url.trim_end_matches('/');
    let client = http_client()?;
    if let Some(pin) = policy.pin() {
        let url = format!("{base}/releases/manifests/{pin}.json");
        let Some(verified) = load_manifest_at(&client, &url).await? else {
            bail!("pinned version {pin} has no release manifest at {url}");
        };
        if verified.manifest.version.trim() != pin {
            bail!(
                "{url} describes {} but the policy pins {pin}",
                verified.manifest.version
            );
        }
        return Ok(verified);
    }
    let dir = policy.channel.release_dir();
    let url = format!("{base}/releases/{dir}/manifest.json");
    if let Some(verified) = load_manifest_at(&client, &url).await? {
        let channel = verified.manifest.channel.trim();
        if !channel.is_empty() && channel != dir {
            bail!("{url} is a {channel} manifest, not {dir}");
        }
        return Ok(verified);
    }
    // Pre-channel edges (overlap release) publish one manifest at the root.
    if dir == "stable" {
        let legacy = format!("{base}/releases/manifest.json");
        if let Some(verified) = load_manifest_at(&client, &legacy).await? {
            return Ok(verified);
        }
    }
    bail!("no release manifest at {url}")
}

/// GET one manifest; `Ok(None)` on 404. v2 bodies fetch and verify their
/// `.sig`; v1 bodies take the overlap path.
async fn load_manifest_at(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<Option<VerifiedManifest>> {
    let resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("fetching {url}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let bytes = resp
        .error_for_status()
        .with_context(|| format!("fetching {url}"))?
        .bytes()
        .await
        .with_context(|| format!("reading {url}"))?;
    let manifest: Manifest =
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {url}"))?;
    if manifest.version.trim().is_empty() {
        bail!("{url} has an empty version");
    }
    if manifest.is_v2() {
        let sig_url = format!("{url}.sig");
        let sig = client
            .get(&sig_url)
            .send()
            .await
            .with_context(|| format!("fetching {sig_url}"))?
            .error_for_status()
            .with_context(|| format!("fetching {sig_url}: a v2 manifest must be signed"))?
            .text()
            .await
            .with_context(|| format!("reading {sig_url}"))?;
        let verified =
            verify_manifest(&bytes, &sig).map_err(|err| anyhow::anyhow!("verify: {err}"))?;
        return Ok(Some(verified));
    }
    if !ACCEPT_UNSIGNED_V1_MANIFEST {
        bail!("{url} is an unsigned v1 manifest; signed release metadata is required");
    }
    tracing::warn!(
        url,
        version = %manifest.version,
        "unsigned v1 release manifest accepted (overlap release); no signature checked"
    );
    Ok(Some(VerifiedManifest {
        manifest,
        key_id: String::new(),
        manifest_sha256: hex::encode(Sha256::digest(&bytes)),
        signature_ok: false,
    }))
}

/// Fetch and verify `releases/release-log.jsonl` (§4.2).
pub async fn fetch_release_log(edge_url: &str) -> anyhow::Result<ReleaseLog> {
    validate_release_feed(edge_url)?;
    let url = format!(
        "{}/releases/release-log.jsonl",
        edge_url.trim_end_matches('/')
    );
    let bytes = http_client()?
        .get(&url)
        .send()
        .await
        .with_context(|| format!("fetching {url}"))?
        .error_for_status()
        .with_context(|| format!("fetching {url}"))?
        .bytes()
        .await
        .with_context(|| format!("reading {url}"))?;
    parse_and_verify(&bytes).map_err(|err| anyhow::anyhow!("verify: {err}"))
}

/// Newest stable release under the default policy. Kept for the callers that
/// predate [`fetch_manifest`]; unlike its namesake it never falls back to
/// `latest.txt`.
#[deprecated(
    note = "use fetch_manifest(edge_url, &UpdatePolicy) — it carries the signature verdict"
)]
pub async fn fetch_latest(edge_url: &str) -> anyhow::Result<Manifest> {
    Ok(fetch_manifest(edge_url, &UpdatePolicy::default())
        .await?
        .manifest)
}

#[derive(Debug)]
struct ReleaseMetadataResponse {
    status: reqwest::StatusCode,
    body: Vec<u8>,
}

async fn fetch_release_metadata(
    client: &reqwest::Client,
    url: &str,
) -> anyhow::Result<ReleaseMetadataResponse> {
    fetch_release_metadata_with_limits(
        client,
        url,
        RELEASE_METADATA_TIMEOUT,
        RELEASE_METADATA_MAX_BYTES,
    )
    .await
}

async fn fetch_release_metadata_with_limits(
    client: &reqwest::Client,
    url: &str,
    timeout: Duration,
    max_bytes: usize,
) -> anyhow::Result<ReleaseMetadataResponse> {
    let request = async {
        let response = client
            .get(url)
            // Intermediaries must revalidate: the edge already bounds its own
            // cache to a minute, and a proxy holding an old manifest for
            // longer is exactly the "prompt appears late" failure.
            .header(reqwest::header::CACHE_CONTROL, "no-cache")
            .send()
            .await
            .with_context(|| format!("fetching {url}"))?;
        let status = response.status();
        if !status.is_success() {
            return Ok(ReleaseMetadataResponse {
                status,
                body: Vec::new(),
            });
        }
        if response
            .content_length()
            .is_some_and(|length| length > max_bytes as u64)
        {
            bail!("release metadata exceeds {max_bytes} bytes");
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.context("reading release metadata")?;
            anyhow::ensure!(
                body.len().saturating_add(chunk.len()) <= max_bytes,
                "release metadata exceeds {max_bytes} bytes"
            );
            body.extend_from_slice(&chunk);
        }
        Ok(ReleaseMetadataResponse { status, body })
    };
    tokio::time::timeout(timeout, request)
        .await
        .with_context(|| format!("fetching {url} exceeded the metadata deadline"))?
}

fn http_client() -> anyhow::Result<reqwest::Client> {
    http_client_with_timeouts(Duration::from_secs(15), Duration::from_secs(30))
}

fn http_client_with_timeouts(connect: Duration, read: Duration) -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(connect)
        // Inactivity timeout, not a total download cap: slow progressing
        // updates remain viable on constrained links.
        .read_timeout(read)
        .user_agent(concat!("company-os-desktop/", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                return attempt.error("too many update redirects");
            }
            if attempt.previous().iter().any(|url| url.scheme() == "https")
                && attempt.url().scheme() != "https"
            {
                return attempt.error("update redirect would downgrade HTTPS");
            }
            attempt.follow()
        }))
        .build()
        .context("building http client")
}

fn validate_release_override(value: &str) -> anyhow::Result<String> {
    let url = reqwest::Url::parse(value.trim()).context("invalid update feed URL")?;
    anyhow::ensure!(
        url.scheme() == "https" && url.host_str().is_some(),
        "update feed must use HTTPS"
    );
    anyhow::ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "update feed must be a base URL without credentials, query, or fragment"
    );
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// The project's GitHub releases page — the advisory update strip opens this
/// for unmanaged installs (source builds, hand-copied binaries), where no
/// updater flow exists to drive.
pub const RELEASES_PAGE: &str = "https://github.com/zeronsh/zeron/releases";

/// The newest release's page — the download destination offered when this
/// installation cannot replace itself.
pub const LATEST_RELEASE_PAGE: &str = "https://github.com/zeronsh/zeron/releases/latest";

fn release_base(edge_url: &str) -> anyhow::Result<String> {
    if let Ok(url) = std::env::var("ZERON_RELEASES_URL")
        && !url.trim().is_empty()
    {
        return validate_release_override(&url);
    }
    #[cfg(windows)]
    if let Some(url) = windows::release_url()? {
        return Ok(url.trim_end_matches('/').to_owned());
    }
    validate_release_feed(edge_url)?;
    Ok(format!("{}/releases", edge_url.trim_end_matches('/')))
}

/// The edge release feed must be HTTPS. Plain HTTP is accepted only from a
/// loopback host in debug builds and this crate's tests (local release
/// testing); a shipped release binary never fetches, stages or runs an update
/// served in the clear, so whatever answers on a local port cannot push a
/// binary.
pub fn validate_release_feed(edge_url: &str) -> anyhow::Result<()> {
    check_release_feed(edge_url, cfg!(any(debug_assertions, test)))
}

fn check_release_feed(edge_url: &str, allow_loopback_http: bool) -> anyhow::Result<()> {
    let url = reqwest::Url::parse(edge_url.trim()).context("invalid update feed URL")?;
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
        "http" if allow_loopback_http && loopback => Ok(()),
        _ => anyhow::bail!(
            "update feed {} is not HTTPS; refusing to check for or install updates from it",
            url.as_str().trim_end_matches('/')
        ),
    }
}

// ---------------------------------------------------------------------------
// Install-kind detection
// ---------------------------------------------------------------------------

/// How this binary was installed — decides the update path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    /// `~/.company-os-desktop/app/<ver>/company-os-desktop` behind `current`.
    Managed { app_root: PathBuf },
    /// Running out of a macOS `.app` bundle.
    MacApp { bundle: PathBuf },
    /// Windows installer or portable package with an explicit update-feed
    /// configuration.
    #[cfg(windows)]
    WindowsPortable { directory: PathBuf },
    /// Source build or hand-copied binary — updates are report-only.
    Unmanaged,
}

/// Why an installation that normally updates itself cannot right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateBlocker {
    /// macOS App Translocation ran the app from a randomized read-only path
    /// (launched from Downloads or a disk image without being moved first).
    Translocated,
    /// Running straight from the mounted disk image.
    DiskImage,
    /// The directory holding the installation is not writable by this user.
    NotWritable(PathBuf),
}

impl std::fmt::Display for UpdateBlocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Translocated | Self::DiskImage => f.write_str(
                "Zeron is running from a temporary, read-only location. Move Zeron to your \
                 Applications folder and reopen it to turn on updates.",
            ),
            Self::NotWritable(dir) => write!(
                f,
                "Zeron doesn't have permission to replace itself in {}.",
                dir.display()
            ),
        }
    }
}

impl InstallKind {
    /// Whether the desktop app downloads and installs updates itself.
    pub fn supports_desktop_update(&self) -> bool {
        match self {
            Self::MacApp { .. } => true,
            // The desktop path relaunches a GUI binary; on Linux that binary
            // is the managed install itself.
            Self::Managed { .. } => cfg!(target_os = "linux"),
            #[cfg(windows)]
            Self::WindowsPortable { .. } => true,
            Self::Unmanaged => false,
        }
    }

    /// Why this installation cannot replace itself, when it can't. Checked
    /// before downloading so the UI can explain the fix instead of failing
    /// after a wasted download with a raw rename error.
    pub fn desktop_update_blocker(&self) -> Option<UpdateBlocker> {
        match self {
            Self::MacApp { bundle } => mac_bundle_blocker(bundle, dir_writable),
            Self::Managed { app_root } => {
                (!dir_writable(app_root)).then(|| UpdateBlocker::NotWritable(app_root.clone()))
            }
            #[cfg(windows)]
            Self::WindowsPortable { directory } => {
                (!dir_writable(directory)).then(|| UpdateBlocker::NotWritable(directory.clone()))
            }
            Self::Unmanaged => None,
        }
    }

    pub async fn stage_desktop(
        &self,
        edge_url: &str,
        manifest: &Manifest,
        data_dir: &Path,
    ) -> anyhow::Result<PathBuf> {
        match self {
            Self::MacApp { .. } => stage_mac_app(edge_url, manifest, data_dir).await,
            Self::Managed { app_root } if self.supports_desktop_update() => {
                stage_headless(edge_url, manifest, app_root).await
            }
            #[cfg(windows)]
            Self::WindowsPortable { directory } => {
                windows::stage(edge_url, manifest, directory).await
            }
            _ => bail!("this installation does not support desktop updates"),
        }
    }

    /// Install a staged update. With `relaunch`, the new version starts once
    /// this process exits ("Restart to update"); without it the update takes
    /// effect at the next launch ("install on quit"). Either way the caller
    /// must quit after this succeeds.
    pub fn apply_desktop(&self, staged: &Path, relaunch: bool) -> anyhow::Result<()> {
        match self {
            Self::MacApp { bundle } => {
                apply_mac_app(staged, bundle)?;
                // The swap copied the staged bundle; the cache is spent.
                if let Some(version_dir) = staged.parent() {
                    let _ = std::fs::remove_dir_all(version_dir);
                }
                if relaunch {
                    relaunch_after_exit(Path::new("/usr/bin/open"), bundle);
                }
                Ok(())
            }
            Self::Managed { app_root } if self.supports_desktop_update() => {
                let version = staged
                    .file_name()
                    .and_then(|name| name.to_str())
                    .context("staged install has no version directory")?;
                apply_headless(app_root, version)?;
                if relaunch {
                    let binary = app_root.join("current").join("zeron");
                    relaunch_after_exit(&binary, Path::new(""));
                }
                Ok(())
            }
            #[cfg(windows)]
            Self::WindowsPortable { directory } => windows::apply(staged, directory, relaunch),
            _ => bail!("this installation does not support desktop updates"),
        }
    }
}

fn mac_bundle_blocker(bundle: &Path, writable: impl Fn(&Path) -> bool) -> Option<UpdateBlocker> {
    if bundle
        .components()
        .any(|part| part.as_os_str() == "AppTranslocation")
    {
        return Some(UpdateBlocker::Translocated);
    }
    let parent = bundle.parent()?;
    if writable(parent) {
        return None;
    }
    if bundle.starts_with("/Volumes") {
        return Some(UpdateBlocker::DiskImage);
    }
    Some(UpdateBlocker::NotWritable(parent.to_path_buf()))
}

/// Probe by creating (and removing) a file: permission bits alone miss
/// read-only mounts, ACLs, and sandboxed locations.
fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".zeron-write-probe-{}", std::process::id()));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            true
        }
        // A leftover probe from a crashed run still proves writability.
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub fn detect_install() -> InstallKind {
    let Ok(exe) = std::env::current_exe() else {
        return InstallKind::Unmanaged;
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    detect_install_from(&exe, home.as_deref())
}

fn detect_install_from(exe: &Path, home: Option<&Path>) -> InstallKind {
    detect_install_from_for_os(exe, home, std::env::consts::OS)
}

fn detect_install_from_for_os(exe: &Path, home: Option<&Path>, os: &str) -> InstallKind {
    #[cfg(windows)]
    if os == "windows" && windows::is_managed(exe) {
        return InstallKind::WindowsPortable {
            directory: exe.parent().unwrap().to_owned(),
        };
    }
    // Never interpret a coincidental Windows `%HOME%\.zeron\app` layout as
    // the Unix symlink-managed installation.
    if !managed_updates_supported(os) {
        return InstallKind::Unmanaged;
    }
    if let Some(home) = home {
        // `current_exe` resolves the `current` symlink to the versioned dir.
        let app_root = home.join(".company-os-desktop").join("app");
        if exe.starts_with(&app_root) {
            return InstallKind::Managed { app_root };
        }
    }
    for ancestor in exe.ancestors() {
        if ancestor.extension().is_some_and(|ext| ext == "app")
            && exe.starts_with(ancestor.join("Contents").join("MacOS"))
        {
            return InstallKind::MacApp {
                bundle: ancestor.to_path_buf(),
            };
        }
    }
    InstallKind::Unmanaged
}

pub fn default_data_dir() -> Option<PathBuf> {
    ["COMPANY_OS_DESKTOP_DATA_DIR", "ZERON_DATA_DIR"]
        .into_iter()
        .find_map(|name| std::env::var_os(name).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".company-os-desktop"))
        })
}

/// The version currently installed on disk for `kind`, read without executing
/// anything. A long-running process compares it with its own version to notice
/// that something else (the desktop app, `zeron update`, a re-run installer)
/// has already replaced its binary.
pub fn installed_version(kind: &InstallKind) -> Option<String> {
    let version = match kind {
        InstallKind::Managed { app_root } => std::fs::read_link(app_root.join("current"))
            .ok()?
            .file_name()?
            .to_str()?
            .to_owned(),
        InstallKind::MacApp { bundle } => bundle_short_version(
            &std::fs::read_to_string(bundle.join("Contents/Info.plist")).ok()?,
        )?,
        _ => return None,
    };
    parse_version(&version).map(|_| version)
}

/// `CFBundleShortVersionString` from an XML property list (the packaging
/// template; codesign leaves the format alone).
fn bundle_short_version(plist: &str) -> Option<String> {
    let after_key = plist
        .split("<key>CFBundleShortVersionString</key>")
        .nth(1)?;
    let value = after_key.trim_start().strip_prefix("<string>")?;
    let end = value.find("</string>")?;
    Some(value[..end].trim().to_owned())
}

// ---------------------------------------------------------------------------
// Download + verify
// ---------------------------------------------------------------------------

/// Stream `{edge}/releases/<file>` to `dest`, verifying the manifest sha256
/// and size when present. Writes through a `.partial` sidecar so an
/// interrupted download never leaves a plausible-looking artifact behind.
pub async fn download_release_file(
    edge_url: &str,
    manifest: &Manifest,
    file: &str,
    dest: &Path,
) -> anyhow::Result<()> {
    let url = format!("{}/{file}", release_base(edge_url)?);
    let meta = manifest.files.get(file);
    let expected = meta.and_then(|m| m.sha256.as_deref());
    let expected_size = meta.and_then(|m| m.size);
    if expected.is_none() {
        bail!("release metadata has no sha256 for {file}; refusing an unverifiable download");
    }
    let partial = dest.with_extension("partial");
    let resp = http_client()?
        .get(&url)
        .send()
        .await
        .with_context(|| format!("downloading {url}"))?
        .error_for_status()
        .with_context(|| format!("downloading {url}"))?;
    if let (Some(size), Some(advertised)) = (expected_size, resp.content_length())
        && advertised != size
    {
        bail!("size mismatch for {file}: manifest says {size} bytes, server offers {advertised}");
    }
    let mut out = tokio::fs::File::create(&partial)
        .await
        .with_context(|| format!("creating {}", partial.display()))?;
    let mut hasher = Sha256::new();
    let mut written: u64 = 0;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("reading download stream")?;
        written += chunk.len() as u64;
        // Stop at the first byte past the manifest size rather than filling
        // the disk with whatever the edge is really serving.
        if expected_size.is_some_and(|size| written > size) {
            drop(out);
            tokio::fs::remove_file(&partial).await.ok();
            bail!(
                "size mismatch for {file}: manifest says {} bytes, download is longer",
                expected_size.unwrap_or(0)
            );
        }
        hasher.update(&chunk);
        out.write_all(&chunk).await.context("writing download")?;
    }
    out.flush().await.context("flushing download")?;
    drop(out);
    if let Some(size) = expected_size
        && written != size
    {
        tokio::fs::remove_file(&partial).await.ok();
        bail!("size mismatch for {file}: manifest says {size} bytes, got {written}");
    }
    if let Some(expected) = expected {
        let actual = format!("{:x}", hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            tokio::fs::remove_file(&partial).await.ok();
            bail!("checksum mismatch for {file}: expected {expected}, got {actual}");
        }
    }
    tokio::fs::rename(&partial, dest)
        .await
        .with_context(|| format!("moving {} into place", dest.display()))?;
    Ok(())
}

fn run(program: &str, args: &[&str]) -> anyhow::Result<()> {
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("running {program}"))?;
    if !output.status.success() {
        bail!(
            "{program} {} failed ({}): {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Run a freshly unpacked binary's `--version` before it can replace anything:
/// proves the payload is complete, executable on this machine, and the release
/// the manifest promised.
async fn verify_staged_binary(binary: &Path, version: &str) -> anyhow::Result<()> {
    let output = tokio::time::timeout(
        STAGED_VERSION_TIMEOUT,
        tokio::process::Command::new(binary)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("staged binary version check timed out")?
    .with_context(|| format!("running {} --version", binary.display()))?;
    let reported = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    anyhow::ensure!(
        output.status.success() && reported == format!("zeron {version}"),
        "staged binary reported {reported:?} (exit {}), expected \"zeron {version}\"",
        output.status
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Managed (symlink) installs — the daemon/VPS path and Linux desktop
// ---------------------------------------------------------------------------

/// Download + unpack the headless tarball into `app_root/<ver>` (idempotent —
/// an already-staged version is reused). Returns the versioned dir.
pub async fn stage_headless(
    edge_url: &str,
    manifest: &Manifest,
    app_root: &Path,
) -> anyhow::Result<PathBuf> {
    // Reject unsupported targets before creating a stage or making a request.
    require_managed_update_platform()?;
    let version = &manifest.version;
    anyhow::ensure!(
        parse_version(version).is_some(),
        "invalid release version {version:?}"
    );
    let dest = app_root.join(version);
    if dest.join("company-os-desktop").exists() {
        return Ok(dest);
    }
    let file = headless_artifact(version);
    let stage = app_root.join(format!(".stage-{version}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).with_context(|| format!("creating {}", stage.display()))?;
    let result = async {
        let tarball = stage.join(&file);
        download_release_file(edge_url, manifest, &file, &tarball).await?;
        let unpacked = stage.join("unpacked");
        std::fs::create_dir_all(&unpacked)?;
        // Tarball root is the versioned stage dir (see scripts/package-linux.sh);
        // strip it exactly as install.sh does.
        run(
            "tar",
            &[
                "-xzf",
                &tarball.to_string_lossy(),
                "-C",
                &unpacked.to_string_lossy(),
                "--strip-components=1",
            ],
        )?;
        if !unpacked.join("company-os-desktop").is_file() {
            bail!("tarball {file} did not contain a company-os-desktop binary");
        }
        verify_staged_binary(&unpacked.join("zeron"), version).await?;
        match std::fs::rename(&unpacked, &dest) {
            Ok(()) => {}
            // Lost a race with another stager — the staged copy is equivalent.
            Err(_) if dest.join("company-os-desktop").exists() => {}
            Err(err) => {
                return Err(err).with_context(|| format!("moving {} into place", dest.display()));
            }
        }
        Ok(dest.clone())
    }
    .await;
    let _ = std::fs::remove_dir_all(&stage);
    result
}

/// Atomically repoint `app_root/current` at `app_root/<ver>` (symlink to a temp
/// name, then rename over — never a window with no `current`).
pub fn apply_headless(app_root: &Path, version: &str) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        let target = app_root.join(version);
        if !target.join("company-os-desktop").exists() {
            bail!("{} is not a staged install", target.display());
        }
        let tmp = app_root.join(format!(".current-{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(&target, &tmp).context("creating current symlink")?;
        std::fs::rename(&tmp, app_root.join("current")).context("swapping current symlink")?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (app_root, version);
        require_managed_update_platform()?;
        unreachable!("supported managed-update platforms are Unix")
    }
}

/// Whether this process is the engine service [`restart_service`] manages:
/// systemd places it in the `zeron.service` cgroup; launchd names the job in
/// `XPC_SERVICE_NAME`.
pub fn running_as_installed_service() -> bool {
    if cfg!(target_os = "macos") {
        std::env::var("XPC_SERVICE_NAME").is_ok_and(|label| label == "sh.zeron.app")
    } else if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/self/cgroup")
            .is_ok_and(|cgroups| in_zeron_service_cgroup(&cgroups))
    } else {
        false
    }
}

fn in_zeron_service_cgroup(cgroups: &str) -> bool {
    cgroups
        .lines()
        .filter_map(|line| line.rsplit(':').next())
        .any(|path| path.split('/').any(|part| part == "zeron.service"))
}

/// Restart the installed engine service (the same units `zeron daemon` and the
/// curl|sh installer manage). Called after a symlink swap so the running daemon
/// picks up the new binary. Only queues the restart: the caller may be the
/// service itself, which must stay responsive to the stop signal that follows.
pub fn restart_service() -> anyhow::Result<()> {
    require_managed_update_platform()?;
    if cfg!(target_os = "macos") {
        let output = std::process::Command::new("id").arg("-u").output()?;
        let uid = String::from_utf8_lossy(&output.stdout).trim().to_string();
        run(
            "launchctl",
            &[
                "kickstart",
                "-k",
                &format!("gui/{uid}/com.hsmii.companyos.desktop"),
            ],
        )
    } else {
        run(
            "systemctl",
            &[
                "--user",
                "--no-block",
                "restart",
                "company-os-desktop.service",
            ],
        )
    }
}

// ---------------------------------------------------------------------------
// macOS app-bundle installs — the desktop path
// ---------------------------------------------------------------------------

/// Download + unpack the app tarball into `{data_dir}/updates/<ver>/Zeron.app`
/// (idempotent). The bundle is unpacked beside its final name and renamed in
/// only after its binary answers with the expected version, so an interrupted
/// unpack can never be mistaken for a staged update. Returns the staged bundle.
pub async fn stage_mac_app(
    edge_url: &str,
    manifest: &Manifest,
    data_dir: &Path,
) -> anyhow::Result<PathBuf> {
    // Reject unsupported targets before creating a stage or making a request.
    require_mac_app_update_platform()?;
    let version = &manifest.version;
    anyhow::ensure!(
        parse_version(version).is_some(),
        "invalid release version {version:?}"
    );
    let updates = data_dir.join("updates");
    let dir = updates.join(version);
    let staged = dir.join("Zeron.app");
    let staged_binary = staged.join("Contents/MacOS/zeron");
    if staged_binary.exists() && verify_staged_binary(&staged_binary, version).await.is_ok() {
        return Ok(staged);
    }
    prune_stale_stages(&updates, version);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let file = mac_app_artifact(version);
    let tarball = dir.join(&file);
    download_release_file(edge_url, manifest, &file, &tarball).await?;
    let unpack = dir.join(".unpack");
    std::fs::create_dir_all(&unpack)?;
    let unpacked = run(
        "tar",
        &[
            "-xzf",
            &tarball.to_string_lossy(),
            "-C",
            &unpack.to_string_lossy(),
        ],
    )
    .map(|()| unpack.join("Zeron.app"));
    std::fs::remove_file(&tarball).ok();
    let unpacked = unpacked?;
    let unpacked_binary = unpacked.join("Contents/MacOS/zeron");
    if !unpacked_binary.exists() {
        let _ = std::fs::remove_dir_all(&dir);
        bail!("app tarball {file} did not contain Zeron.app");
    }
    if let Err(err) = verify_staged_binary(&unpacked_binary, version).await {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(err);
    }
    std::fs::rename(&unpacked, &staged)
        .with_context(|| format!("moving {} into place", staged.display()))?;
    let _ = std::fs::remove_dir_all(&unpack);
    Ok(staged)
}

/// Staged bundles of other versions are dead weight (each is a whole app):
/// drop them whenever a new version stages.
fn prune_stale_stages(updates: &Path, keep: &str) {
    let Ok(entries) = std::fs::read_dir(updates) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name() != keep {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Swap the installed bundle for the staged one: `ditto` the staged copy next to
/// the target (metadata-preserving, cross-volume safe), then two renames — the
/// old bundle is restored if the second rename fails.
pub fn apply_mac_app(staged: &Path, bundle: &Path) -> anyhow::Result<()> {
    require_mac_app_update_platform()?;
    let parent = bundle
        .parent()
        .context("app bundle has no parent directory")?;
    let name = bundle
        .file_name()
        .context("app bundle has no name")?
        .to_string_lossy();
    let pid = std::process::id();
    let fresh = parent.join(format!(".{name}.new-{pid}"));
    let old = parent.join(format!(".{name}.old-{pid}"));
    let _ = std::fs::remove_dir_all(&fresh);
    if let Err(err) = run(
        "ditto",
        &[&staged.to_string_lossy(), &fresh.to_string_lossy()],
    ) {
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(bundle, &old) {
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(err).context("moving the current app aside");
    }
    if let Err(err) = std::fs::rename(&fresh, bundle) {
        let _ = std::fs::rename(&old, bundle);
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(err).context("installing the new app bundle");
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Detached relauncher: waits for THIS process to exit, then runs `program`
/// (with `argument` unless empty). Launching before exit would race the
/// single-instance engine lock and the IPC port. Paths travel as positional
/// parameters, never spliced into the script. The caller quits after this.
pub fn relaunch_after_exit(program: &Path, argument: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let pid = std::process::id().to_string();
        let script = r#"while /bin/kill -0 "$1" 2>/dev/null; do sleep 0.2; done
if [ -n "$3" ]; then exec "$2" "$3"; else exec "$2"; fi"#;
        let mut command = std::process::Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(script)
            .arg("zeron-relaunch")
            .arg(&pid)
            .arg(program)
            .arg(argument)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .process_group(0);
        if let Err(err) = command.spawn() {
            tracing::error!(error = %err, "failed to spawn the relauncher");
        }
    }
    #[cfg(not(unix))]
    let _ = (program, argument);
}

// ---------------------------------------------------------------------------
// Background checker
// ---------------------------------------------------------------------------

/// What the checker reports (the engine's `UpdateStatus` stream, the desktop
/// strip). Version facts only — download/apply progress is owned by whoever
/// drives the update (UI or CLI).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub current_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(default)]
    pub update_available: bool,
    /// Epoch ms of the last successful check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `stable` | `beta` | `manual` — the policy the check ran under.
    #[serde(default)]
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_version: Option<String>,
    /// False for an unsigned v1 manifest (overlap release) and before any check.
    #[serde(default)]
    pub signature_ok: bool,
    /// The pinned key that signed the latest manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    /// Why policy refuses to apply the latest version, when it does; the UI
    /// shows it instead of an Apply button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_blocks_apply: Option<String>,
}

impl UpdateStatus {
    fn initial(policy: &UpdatePolicy) -> Self {
        Self {
            current_version: current_version().to_string(),
            latest_version: None,
            update_available: false,
            checked_at: None,
            error: None,
            channel: policy.channel.as_str().to_string(),
            pinned_version: policy.pin().map(str::to_string),
            signature_ok: false,
            key_id: None,
            policy_blocks_apply: None,
        }
    }
}

/// `ZERON_AUTO_UPDATE=1|true|yes` — legacy headless opt-in, read-only
/// fallback for daemons installed before `UpdatePolicy.auto_apply` existed.
fn auto_update_enabled() -> bool {
    std::env::var("ZERON_AUTO_UPDATE")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// `ZERON_AUTO_UPDATE=0|false|no` — the desktop app then only reports: no
/// background download and no install on quit. Unset means on.
pub fn desktop_auto_update_enabled() -> bool {
    std::env::var("ZERON_AUTO_UPDATE")
        .map(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no"))
        .unwrap_or(true)
}

/// "Nothing would be interrupted by a restart right now" — wired by the engine
/// to its live-run and open-terminal registries. `None` = no gate.
pub type QuiescentCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// Background release checker: polls `{edge}/releases` on a 6h cadence and
/// publishes [`UpdateStatus`] over a watch channel (the `UpdateStatus` RPC
/// stream). Managed installs whose policy says `auto_apply` (or that are
/// below `required_version_min`) stage + apply + service-restart on their
/// own — but only in a quiet window: while `quiescent` reports activity, the
/// apply defers and re-probes every [`IDLE_RECHECK`]. A policy change wakes
/// the loop.
#[derive(Clone)]
pub struct Updater {
    edge_url: String,
    status_tx: Arc<watch::Sender<UpdateStatus>>,
    check_tx: Arc<watch::Sender<u64>>,
    quiescent: Option<QuiescentCheck>,
    policy_rx: watch::Receiver<UpdatePolicy>,
    /// Keeps a default policy channel open for [`Updater::spawn`] callers.
    _policy_keepalive: Option<Arc<watch::Sender<UpdatePolicy>>>,
    /// `device_root`; `None` disables the seen-head and update-log writes.
    data_dir: Option<PathBuf>,
    /// Flips to true exactly once; the check loop selects against it so
    /// cancellation lands at any await point (no tokio-util in this crate).
    shutdown_tx: Arc<watch::Sender<bool>>,
    check_task: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl Updater {
    /// Spawn the check loop under the default policy (stable, no pin,
    /// auto-apply only via `ZERON_AUTO_UPDATE`). Must run on a tokio runtime.
    pub fn spawn(edge_url: String, quiescent: Option<QuiescentCheck>) -> Self {
        let (policy_tx, policy_rx) = watch::channel(UpdatePolicy::default());
        let mut updater = Self::spawn_in(edge_url, quiescent, policy_rx, default_data_dir());
        updater._policy_keepalive = Some(Arc::new(policy_tx));
        updater
    }

    /// Spawn the check loop under a live policy; `device_root` comes from
    /// [`default_data_dir`].
    pub fn spawn_with_policy(
        edge_url: String,
        quiescent: Option<QuiescentCheck>,
        policy: watch::Receiver<UpdatePolicy>,
    ) -> Self {
        Self::spawn_in(edge_url, quiescent, policy, default_data_dir())
    }

    /// [`Updater::spawn_with_policy`] with an explicit `device_root`.
    pub fn spawn_in(
        edge_url: String,
        quiescent: Option<QuiescentCheck>,
        policy: watch::Receiver<UpdatePolicy>,
        data_dir: Option<PathBuf>,
    ) -> Self {
        let (status_tx, _) = watch::channel(UpdateStatus::initial(&policy.borrow()));
        let (check_tx, _) = watch::channel(0);
        let (shutdown_tx, _) = watch::channel(false);
        let updater = Self {
            edge_url,
            status_tx: Arc::new(status_tx),
            check_tx: Arc::new(check_tx),
            quiescent,
            policy_rx: policy,
            _policy_keepalive: None,
            data_dir,
            shutdown_tx: Arc::new(shutdown_tx),
            check_task: Arc::new(std::sync::Mutex::new(None)),
        };
        // Subscribe before the task exists so a `check_now()` issued right
        // after `spawn` is never lost to the 20 s initial delay.
        let checks = updater.check_tx.subscribe();
        let for_loop = updater.clone();
        let task = tokio::spawn(async move { for_loop.check_loop(checks).await });
        *updater.check_task.lock().unwrap() = Some(task);
        updater
    }

    /// Stop the check loop and wait for it to exit — a replaced runtime must
    /// not keep polling `{edge}/releases` (or auto-applying) in the background.
    /// Idempotent, and callable from any clone.
    pub async fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        let task = self
            .check_task
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    pub fn watch(&self) -> watch::Receiver<UpdateStatus> {
        self.status_tx.subscribe()
    }

    /// The policy the next check runs under (legacy env opt-in folded in).
    pub fn policy(&self) -> UpdatePolicy {
        let mut policy = self.policy_rx.borrow().clone();
        policy.auto_apply |= auto_update_enabled();
        policy
    }

    /// Wake the release checker immediately, for example when authentication
    /// recovers after the process started offline.
    pub fn check_now(&self) {
        self.check_tx
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }

    fn quiescent_now(&self) -> bool {
        self.quiescent.as_ref().is_none_or(|check| check())
    }

    async fn check_loop(&self, mut checks: watch::Receiver<u64>) {
        let mut shutdown = self.shutdown_tx.subscribe();
        // Shutdown must cut the loop at ANY await point — including mid
        // `check_once()` / `auto_apply_when_idle()` HTTP — so the whole body
        // races the flag rather than checking it between iterations.
        tokio::select! {
            _ = shutdown.wait_for(|stop| *stop) => {}
            _ = async {
                let mut policy = self.policy_rx.clone();
                tokio::select! {
                    _ = tokio::time::sleep(CHECK_INITIAL_DELAY) => {}
                    _ = checks.changed() => {}
                    _ = policy_changed(&mut policy) => {}
                }
                loop {
                    let decision = self.check_once().await;
                    let ok = decision.is_some();
                    if let Some(decision) = decision
                        && decision.apply
                        && let InstallKind::Managed { .. } = detect_install()
                    {
                        self.auto_apply_when_idle().await;
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(if ok { CHECK_INTERVAL } else { CHECK_RETRY }) => {}
                        _ = checks.changed() => {}
                        _ = policy_changed(&mut policy) => {}
                    }
                }
            } => {}
        }
    }

    /// Fetch under the current policy, gate through the release log, and
    /// persist the log head + update-log line once everything verified.
    async fn resolve(&self) -> anyhow::Result<(VerifiedManifest, ReleaseDecision)> {
        let policy = self.policy();
        let verified = fetch_manifest(&self.edge_url, &policy).await?;
        let log = if verified.signature_ok {
            match fetch_release_log(&self.edge_url).await {
                Ok(log) => Some(log),
                Err(err) => {
                    tracing::warn!(error = %err, "release log fetch failed");
                    None
                }
            }
        } else {
            None
        };
        let seen = self.data_dir.as_deref().and_then(load_seen_head);
        let decision = evaluate_release(
            current_version(),
            &policy,
            &verified,
            log.as_ref(),
            seen.as_deref(),
        );
        if decision.status.error.is_none()
            && let (Some(log), Some(dir)) = (&log, &self.data_dir)
        {
            if let Err(err) = store_seen_head(dir, &log.head) {
                tracing::warn!(error = %err, "seen-log-head write failed");
            }
            if let Err(err) = append_update_log(dir, &verified) {
                tracing::warn!(error = %err, "update-log append failed");
            }
        }
        Ok((verified, decision))
    }

    /// Sessions must never die to an update: pre-stage the download now
    /// (harmless while busy), wait for a quiet window (no live runs, no open
    /// terminals), then apply — which re-resolves (so a long defer lands on
    /// whatever policy now allows) and reuses the staged dir, keeping the
    /// idle→restart gap to well under a second.
    async fn auto_apply_when_idle(&self) {
        if let InstallKind::Managed { app_root } = detect_install() {
            match self.resolve().await {
                Ok((verified, decision)) if decision.apply => {
                    if let Err(err) =
                        stage_headless(&self.edge_url, &verified.manifest, &app_root).await
                    {
                        tracing::warn!(error = %err, "auto-update staging failed");
                        return;
                    }
                }
                Ok(_) => return,
                Err(err) => {
                    tracing::warn!(error = %err, "auto-update staging fetch failed");
                    return;
                }
            }
        }
        let mut deferred = false;
        while !self.quiescent_now() {
            if !deferred {
                deferred = true;
                tracing::info!("auto-update deferred: sessions or terminals active");
            }
            tokio::time::sleep(IDLE_RECHECK).await;
        }
        match self.apply_inner(true).await {
            Ok(version) => {
                tracing::info!(%version, "auto-update applied; service restarting")
            }
            Err(err) => tracing::warn!(error = %err, "auto-update failed"),
        }
    }

    /// One check; `None` on failure (retry sooner). A manual channel
    /// publishes its status without touching the network.
    async fn check_once(&self) -> Option<ReleaseDecision> {
        let policy = self.policy();
        if policy.channel == UpdateChannel::Manual {
            let status = UpdateStatus::initial(&policy);
            self.status_tx.send_replace(status.clone());
            return Some(ReleaseDecision {
                status,
                apply: false,
                forced: false,
            });
        }
        match self.resolve().await {
            Ok((_, decision)) => {
                let status = &decision.status;
                if status.update_available {
                    tracing::info!(
                        latest = status.latest_version.as_deref().unwrap_or(""),
                        current = %status.current_version,
                        blocked = status.policy_blocks_apply.as_deref().unwrap_or(""),
                        "update available"
                    );
                }
                let failed = status.error.is_some();
                self.status_tx.send_replace(status.clone());
                (!failed).then_some(decision)
            }
            Err(err) => {
                tracing::debug!(error = %err, "update check failed");
                self.status_tx
                    .send_modify(|s| s.error = Some(format!("{err:#}")));
                None
            }
        }
    }

    /// Stage + apply the newest release on THIS device (managed installs only),
    /// then restart the service after a short delay so the caller's RPC reply
    /// flushes before systemd/launchd kills this process. An explicit apply
    /// ignores `auto_apply` but never a pin, a rollback refusal or a manual
    /// channel's missing manifest.
    pub async fn apply(&self) -> anyhow::Result<String> {
        self.apply_inner(false).await
    }

    async fn apply_inner(&self, require_auto: bool) -> anyhow::Result<String> {
        let InstallKind::Managed { app_root } = detect_install() else {
            bail!(
                "this install is not update-managed — the desktop app updates from its UI; \
                 source builds update via git"
            );
        };
        let (verified, decision) = self.resolve().await?;
        if let Some(err) = decision.status.error {
            bail!("{err}");
        }
        if let Some(reason) = decision.status.policy_blocks_apply {
            bail!("update blocked by policy: {reason}");
        }
        if !decision.status.update_available {
            bail!("already up to date ({})", current_version());
        }
        if require_auto && !decision.apply {
            bail!("policy no longer asks for an automatic apply");
        }
        let manifest = &verified.manifest;
        stage_headless(&self.edge_url, manifest, &app_root).await?;
        apply_headless(&app_root, &manifest.version)?;
        tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(800)).await;
            if let Err(err) = restart_service() {
                tracing::warn!(error = %err, "service restart failed — restart the engine to finish the update");
            }
        });
        Ok(manifest.version.clone())
    }
}

/// Resolves when the policy changes; never resolves once the sender is gone
/// (a closed channel must not spin the loop).
async fn policy_changed(rx: &mut watch::Receiver<UpdatePolicy>) {
    if rx.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// `updates/update-log.jsonl` (§2): one line per verified manifest.
fn append_update_log(data_dir: &Path, verified: &VerifiedManifest) -> anyhow::Result<()> {
    use std::io::Write as _;
    let dir = data_dir.join("updates");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let line = serde_json::json!({
        "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "version": verified.manifest.version,
        "channel": verified.manifest.channel,
        "key_id": verified.key_id,
        "manifest_sha256": verified.manifest_sha256,
    });
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("update-log.jsonl"))
        .context("opening update-log.jsonl")?;
    writeln!(file, "{line}").context("appending update-log.jsonl")
}

/// Open options for a device-local secret or rollback-protection marker.
///
/// The caller still selects read/write/create/truncate semantics. On Unix the
/// create mode is deliberately owner-only; the process umask may make it more
/// restrictive, never less. This is shared instead of duplicated so every
/// sensitive update marker has the same creation contract.
pub(crate) fn private_file_options() -> std::fs::OpenOptions {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
