//! Update crate tests (contract §15 "Update"). Network seams run against a
//! loopback HTTP responder that records every path it was asked for; the
//! policy core is exercised directly through [`evaluate_release`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::signing::test_support::{dev_signing_key, manifest_json, sign_b64};
use super::*;

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

#[test]
fn version_compare() {
    assert!(version_newer("0.1.1", "0.1.0"));
    assert!(version_newer("0.2.0", "0.1.9"));
    assert!(version_newer("0.1.10", "0.1.9"));
    assert!(version_newer("v0.1.1", "0.1.0"));
    assert!(version_newer("0.1.0.1", "0.1.0"));
    assert!(!version_newer("0.1.0", "0.1.0"));
    assert!(!version_newer("0.1.0", "0.1.1"));
    // Garbage never counts as newer.
    assert!(!version_newer("", "0.1.0"));
    assert!(!version_newer("nightly", "0.1.0"));
}

#[test]
fn install_kind_detection() {
    assert_eq!(
        detect_install_from_for_os(
            Path::new("/home/u/.company-os-desktop/app/0.1.1/company-os-desktop"),
            Some(Path::new("/home/u")),
            "linux",
        ),
        InstallKind::Managed {
            app_root: PathBuf::from("/home/u/.company-os-desktop/app")
        }
    );
    assert_eq!(
        detect_install_from_for_os(
            Path::new("/Applications/Company OS.app/Contents/MacOS/company-os-desktop"),
            Some(Path::new("/Users/u")),
            "macos",
        ),
        InstallKind::MacApp {
            bundle: PathBuf::from("/Applications/Company OS.app")
        }
    );
    // A path merely containing `.app` without the bundle layout is not a bundle.
    assert_eq!(
        detect_install_from_for_os(Path::new("/tmp/foo.app/company-os-desktop"), None, "macos"),
        InstallKind::Unmanaged
    );
    assert_eq!(
        detect_install_from_for_os(
            Path::new("/src/target/release/company-os-desktop"),
            Some(Path::new("/home/u")),
            "linux"
        ),
        InstallKind::Unmanaged
    );
    // The same layout on Windows is not the symlink-managed installation.
    assert_eq!(
        detect_install_from_for_os(
            Path::new("/home/u/.company-os-desktop/app/0.1.1/company-os-desktop"),
            Some(Path::new("/home/u")),
            "windows"
        ),
        InstallKind::Unmanaged
    );
}

#[test]
fn artifact_names_match_packaging() {
    let (os, arch) = platform_key();
    assert!(headless_artifact("0.2.0").starts_with("company-os-desktop-0.2.0-"));
    assert_eq!(
        headless_artifact("0.2.0"),
        format!("company-os-desktop-0.2.0-{os}-{arch}.tar.gz")
    );
    assert!(mac_app_artifact("0.2.0").ends_with("-app.tar.gz"));
}

#[test]
fn manifest_parses_v1_and_v2() {
    let full: Manifest = serde_json::from_str(
        r#"{"version":"0.1.1","files":{"company-os-desktop-0.1.1-linux-x86_64.tar.gz":{"sha256":"abc"}}}"#,
    )
    .unwrap();
    assert_eq!(full.version, "0.1.1");
    assert!(!full.is_v2(), "no schema means v1");
    let meta = &full.files["company-os-desktop-0.1.1-linux-x86_64.tar.gz"];
    assert_eq!(meta.sha256.as_deref(), Some("abc"));
    assert_eq!(meta.size, None, "v1 files carry no size");
    let bare: Manifest = serde_json::from_str(r#"{"version":"0.1.1"}"#).unwrap();
    assert!(bare.files.is_empty());
    // A v1 round-trip stays v1-shaped: no empty v2 keys appear.
    let text = serde_json::to_string(&bare).unwrap();
    assert!(
        !text.contains("schema"),
        "v1 serialisation must not grow v2 keys: {text}"
    );

    let v2: Manifest = serde_json::from_str(
        r#"{"schema":"company-os-desktop.release-manifest.v2","version":"0.3.0","channel":"stable",
            "published_at":"2026-09-16T20:00:00Z","expires_at":"2026-10-16T20:00:00Z",
            "required_version_min":"0.2.4","key_id":"a1b2c3d4",
            "files":{"company-os-desktop-0.3.0-linux-x86_64.tar.gz":{"sha256":"ff","size":48211234}}}"#,
    )
    .unwrap();
    assert!(v2.is_v2());
    assert_eq!(v2.required_version_min.as_deref(), Some("0.2.4"));
    assert_eq!(v2.files.values().next().unwrap().size, Some(48211234));
}

#[test]
fn update_status_new_fields_default_for_old_engines() {
    let old: UpdateStatus = serde_json::from_str(
        r#"{"currentVersion":"0.2.0","updateAvailable":true,"latestVersion":"0.2.1"}"#,
    )
    .unwrap();
    assert_eq!(old.channel, "");
    assert_eq!(old.pinned_version, None);
    assert!(!old.signature_ok);
    assert_eq!(old.key_id, None);
    assert_eq!(old.policy_blocks_apply, None);
    let policy: UpdatePolicy = serde_json::from_str(r#"{"channel":"beta"}"#).unwrap();
    assert_eq!(policy.channel, UpdateChannel::Beta);
    assert!(!policy.auto_apply);
    assert_eq!("MANUAL".parse::<UpdateChannel>(), Ok(UpdateChannel::Manual));
    assert!("nightly".parse::<UpdateChannel>().is_err());
}

#[cfg(unix)]
#[test]
fn headless_symlink_swap() {
    let tmp = tempfile::tempdir().unwrap();
    let app_root = tmp.path().join("app");
    for ver in ["0.1.0", "0.1.1"] {
        std::fs::create_dir_all(app_root.join(ver)).unwrap();
        std::fs::write(app_root.join(ver).join("company-os-desktop"), ver).unwrap();
    }
    apply_headless(&app_root, "0.1.0").unwrap();
    assert_eq!(
        std::fs::read_link(app_root.join("current")).unwrap(),
        app_root.join("0.1.0")
    );
    // Swap over an existing symlink.
    apply_headless(&app_root, "0.1.1").unwrap();
    assert_eq!(
        std::fs::read_link(app_root.join("current")).unwrap(),
        app_root.join("0.1.1")
    );
    // Unstaged version refuses.
    assert!(apply_headless(&app_root, "0.2.0").is_err());
}

// ---------------------------------------------------------------------------
// Policy core
// ---------------------------------------------------------------------------

fn signed(version: &str, required_min: Option<&str>) -> VerifiedManifest {
    VerifiedManifest {
        manifest: Manifest {
            schema: MANIFEST_SCHEMA_V2.into(),
            version: version.into(),
            channel: "stable".into(),
            published_at: "2026-09-17T00:00:00Z".into(),
            expires_at: "2026-10-17T00:00:00Z".into(),
            required_version_min: required_min.map(str::to_string),
            key_id: "789aeac8".into(),
            files: BTreeMap::new(),
        },
        key_id: "789aeac8".into(),
        manifest_sha256: "00".repeat(32),
        signature_ok: true,
    }
}

fn log_of(versions: &[&str]) -> ReleaseLog {
    let entries: Vec<ReleaseLogLine> = versions
        .iter()
        .enumerate()
        .map(|(i, version)| ReleaseLogLine {
            seq: i as u64 + 1,
            version: version.to_string(),
            channel: "stable".into(),
            manifest_sha256: "00".repeat(32),
            prev: if i == 0 {
                String::new()
            } else {
                format!("h{}", i - 1)
            },
            published_at: "2026-09-17T00:00:00Z".into(),
            sig: String::new(),
            line_sha256: format!("h{i}"),
        })
        .collect();
    ReleaseLog {
        head: entries.last().unwrap().line_sha256.clone(),
        entries,
    }
}

#[test]
fn pinned_channel_blocks_newer() {
    let log = log_of(&["0.2.4", "0.2.5", "0.3.0"]);
    let policy = UpdatePolicy {
        pinned_version: Some("0.2.5".into()),
        auto_apply: true,
        ..Default::default()
    };
    // The edge serves something newer than the pin: report it, never apply it.
    let d = evaluate_release("0.2.5", &policy, &signed("0.3.0", None), Some(&log), None);
    assert!(!d.apply, "a pin stops any other version from staging");
    assert_eq!(d.status.latest_version.as_deref(), Some("0.3.0"));
    assert_eq!(d.status.pinned_version.as_deref(), Some("0.2.5"));
    assert!(
        d.status
            .policy_blocks_apply
            .as_deref()
            .is_some_and(|r| r.contains("pinned to 0.2.5")),
        "block names the pin: {:?}",
        d.status.policy_blocks_apply
    );
    // The pinned version itself applies when it is newer than the install.
    let d = evaluate_release("0.2.4", &policy, &signed("0.2.5", None), Some(&log), None);
    assert!(d.apply, "the pinned version applies");
    assert_eq!(d.status.policy_blocks_apply, None);
    assert!(d.status.signature_ok);
    assert_eq!(d.status.key_id.as_deref(), Some("789aeac8"));
    // Already on the pin: nothing to do, nothing blocked.
    let d = evaluate_release("0.2.5", &policy, &signed("0.2.5", None), Some(&log), None);
    assert!(!d.apply && !d.status.update_available && d.status.policy_blocks_apply.is_none());
}

#[test]
fn required_version_min_forces_apply() {
    let log = log_of(&["0.2.4", "0.3.0"]);
    let quiet = UpdatePolicy {
        required_version_min: Some("0.2.4".into()),
        auto_apply: false,
        ..Default::default()
    };
    let d = evaluate_release("0.2.1", &quiet, &signed("0.3.0", None), Some(&log), None);
    assert!(
        d.apply && d.forced,
        "an install below the floor is updated without auto_apply"
    );
    assert_eq!(d.status.policy_blocks_apply, None);
    let d = evaluate_release("0.2.4", &quiet, &signed("0.3.0", None), Some(&log), None);
    assert!(
        !d.apply,
        "at the floor nothing is forced and auto_apply is off"
    );
    assert!(
        d.status.update_available,
        "the newer release is still reported"
    );
    // The manifest's own floor counts too, and manual never auto-applies.
    let d = evaluate_release(
        "0.2.1",
        &UpdatePolicy::default(),
        &signed("0.3.0", Some("0.2.4")),
        Some(&log),
        None,
    );
    assert!(
        d.apply && d.forced,
        "manifest required_version_min forces apply"
    );
    let manual = UpdatePolicy {
        channel: UpdateChannel::Manual,
        required_version_min: Some("0.2.4".into()),
        ..Default::default()
    };
    let d = evaluate_release("0.2.1", &manual, &signed("0.3.0", None), Some(&log), None);
    assert!(!d.apply, "manual channel is never auto-applied");
    assert_eq!(d.status.channel, "manual");
    // A floor the served release does not satisfy forces nothing.
    let high = UpdatePolicy {
        required_version_min: Some("9.0.0".into()),
        ..Default::default()
    };
    let d = evaluate_release("0.2.1", &high, &signed("0.3.0", None), Some(&log), None);
    assert!(!d.apply && !d.forced);
}

#[test]
fn pin_absent_from_log_sets_policy_blocks_apply() {
    let log = log_of(&["0.2.4", "0.3.0"]);
    let policy = UpdatePolicy {
        pinned_version: Some("0.2.9".into()),
        auto_apply: true,
        ..Default::default()
    };
    let d = evaluate_release("0.2.4", &policy, &signed("0.2.9", None), Some(&log), None);
    assert_eq!(
        d.status.policy_blocks_apply.as_deref(),
        Some("pinned version not in release log")
    );
    assert!(!d.apply);
    assert_eq!(
        d.status.error, None,
        "a bad pin is a policy verdict, not a check failure"
    );
}

#[test]
fn signed_release_needs_log_and_refuses_rollback() {
    let policy = UpdatePolicy {
        auto_apply: true,
        ..Default::default()
    };
    let d = evaluate_release("0.2.4", &policy, &signed("0.3.0", None), None, None);
    assert!(!d.apply);
    assert!(
        d.status
            .error
            .as_deref()
            .is_some_and(|e| e.contains("release log unavailable"))
    );
    // Version absent from the log.
    let log = log_of(&["0.2.4", "0.2.5"]);
    let d = evaluate_release("0.2.4", &policy, &signed("0.3.0", None), Some(&log), None);
    assert!(!d.apply);
    assert!(
        d.status
            .error
            .as_deref()
            .is_some_and(|e| e.contains("not in the release log"))
    );
    // Seen head ahead of the served release.
    let log = log_of(&["0.2.4", "0.2.5", "0.3.0"]);
    let d = evaluate_release(
        "0.2.4",
        &policy,
        &signed("0.2.5", None),
        Some(&log),
        Some("h2"),
    );
    assert_eq!(
        d.status.error.as_deref(),
        Some("release older than the last verified release; refusing rollback")
    );
    assert!(!d.apply && !d.status.update_available);
    // Unsigned overlap manifest: no log required, but the status says so.
    let mut unsigned = signed("0.3.0", None);
    unsigned.manifest.schema.clear();
    unsigned.key_id.clear();
    unsigned.signature_ok = false;
    let d = evaluate_release("0.2.4", &policy, &unsigned, None, None);
    assert!(d.apply, "overlap manifests still update");
    assert!(!d.status.signature_ok);
    assert_eq!(d.status.key_id, None);
}

// ---------------------------------------------------------------------------
// Loopback edge
// ---------------------------------------------------------------------------

type Routes = HashMap<String, Reply>;

#[derive(Clone)]
struct Reply {
    status: u16,
    body: Vec<u8>,
    /// Send the body as one chunk with no `Content-Length`, so the client
    /// cannot know the size up front.
    chunked: bool,
}

/// A minimal HTTP/1.1 responder: one route table, `Connection: close`, and a
/// log of every path requested — the observable seam these tests assert on.
struct TestEdge {
    url: String,
    paths: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

impl TestEdge {
    async fn serve(routes: Routes) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let paths = Arc::new(Mutex::new(Vec::new()));
        let routes = Arc::new(routes);
        let seen = paths.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let routes = routes.clone();
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let mut read = 0;
                    while read < buf.len() {
                        let n = stream.read(&mut buf[read..]).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        read += n;
                        if buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let head = String::from_utf8_lossy(&buf[..read]).into_owned();
                    let path = head
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    seen.lock().unwrap().push(path.clone());
                    let Reply {
                        status,
                        body,
                        chunked,
                    } = routes.get(&path).cloned().unwrap_or(Reply {
                        status: 404,
                        body: b"not found".to_vec(),
                        chunked: false,
                    });
                    let reason = if status == 200 { "OK" } else { "Not Found" };
                    let (framing, payload) = if chunked {
                        let mut payload = format!("{:x}\r\n", body.len()).into_bytes();
                        payload.extend_from_slice(&body);
                        payload.extend_from_slice(b"\r\n0\r\n\r\n");
                        ("Transfer-Encoding: chunked".to_string(), payload)
                    } else {
                        (format!("Content-Length: {}", body.len()), body)
                    };
                    let header = format!(
                        "HTTP/1.1 {status} {reason}\r\n{framing}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&payload).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { url, paths, task }
    }

    fn paths(&self) -> Vec<String> {
        self.paths.lock().unwrap().clone()
    }
}

impl Drop for TestEdge {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn ok(body: impl Into<Vec<u8>>) -> Reply {
    Reply {
        status: 200,
        body: body.into(),
        chunked: false,
    }
}

fn ok_chunked(body: impl Into<Vec<u8>>) -> Reply {
    Reply {
        chunked: true,
        ..ok(body)
    }
}

#[tokio::test]
async fn fetch_manifest_never_reads_latest_txt() {
    // Nothing published at all: every candidate location 404s.
    let edge = TestEdge::serve(Routes::new()).await;
    let err = fetch_manifest(&edge.url, &UpdatePolicy::default())
        .await
        .expect_err("an empty edge has no manifest");
    assert!(err.to_string().contains("no release manifest"), "{err:#}");
    let paths = edge.paths();
    assert!(!paths.is_empty(), "the edge was consulted");
    assert!(
        paths.iter().all(|p| !p.contains("latest.txt")),
        "latest.txt must never be requested: {paths:?}"
    );
    assert_eq!(
        paths,
        vec!["/releases/stable/manifest.json", "/releases/manifest.json"],
        "channel manifest first, then the pre-channel root — nothing else"
    );

    // Overlap release: a v1 manifest at the root is accepted unsigned.
    let mut routes = Routes::new();
    routes.insert(
        "/releases/manifest.json".into(),
        ok(r#"{"version":"0.9.0","files":{}}"#),
    );
    routes.insert("/releases/latest.txt".into(), ok("99.0.0"));
    let edge = TestEdge::serve(routes).await;
    let verified = fetch_manifest(&edge.url, &UpdatePolicy::default())
        .await
        .expect("v1 manifest is accepted during the overlap");
    assert_eq!(verified.manifest.version, "0.9.0");
    assert!(!verified.signature_ok);
    assert_eq!(verified.key_id, "");
    assert_eq!(verified.manifest_sha256.len(), 64);
    let paths = edge.paths();
    assert!(
        paths
            .iter()
            .all(|p| !p.contains("latest.txt") && !p.ends_with(".sig")),
        "{paths:?}"
    );

    // Beta never falls back to the root manifest; a pin reads its own file.
    let edge = TestEdge::serve(Routes::new()).await;
    let beta = UpdatePolicy {
        channel: UpdateChannel::Beta,
        ..Default::default()
    };
    assert!(fetch_manifest(&edge.url, &beta).await.is_err());
    let pinned = UpdatePolicy {
        pinned_version: Some("0.2.5".into()),
        ..Default::default()
    };
    let err = fetch_manifest(&edge.url, &pinned).await.unwrap_err();
    assert!(err.to_string().contains("pinned version 0.2.5"), "{err:#}");
    assert_eq!(
        edge.paths(),
        vec![
            "/releases/beta/manifest.json",
            "/releases/manifests/0.2.5.json"
        ]
    );
}

#[tokio::test]
async fn manifest_v2_requires_signature() {
    let now = chrono::Utc::now();
    let body = manifest_json("0.3.0", "stable", "789aeac8", now);
    // No `.sig` beside a v2 manifest: refused, never downgraded to the v1 path.
    let mut routes = Routes::new();
    routes.insert("/releases/stable/manifest.json".into(), ok(body.clone()));
    routes.insert(
        "/releases/manifest.json".into(),
        ok(r#"{"version":"0.9.9"}"#),
    );
    let edge = TestEdge::serve(routes).await;
    let err = fetch_manifest(&edge.url, &UpdatePolicy::default())
        .await
        .expect_err("unsigned v2 manifest must be refused");
    assert!(err.to_string().contains("manifest.json.sig"), "{err:#}");
    assert!(
        !edge.paths().iter().any(|p| p == "/releases/manifest.json"),
        "a refused v2 manifest must not fall through to the unsigned root: {:?}",
        edge.paths()
    );

    // A signature that does not verify is `verify: <SigningError>`.
    let mut routes = Routes::new();
    routes.insert("/releases/stable/manifest.json".into(), ok(body.clone()));
    routes.insert(
        "/releases/stable/manifest.json.sig".into(),
        ok(base64_of(&[7u8; 64])),
    );
    let edge = TestEdge::serve(routes).await;
    let err = fetch_manifest(&edge.url, &UpdatePolicy::default())
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "verify: signature does not verify under the pinned release key"
    );

    // A manifest that names an unknown key is refused by id.
    let stranger = manifest_json("0.3.0", "stable", "deadbeef", now);
    let mut routes = Routes::new();
    routes.insert("/releases/stable/manifest.json".into(), ok(stranger));
    routes.insert(
        "/releases/stable/manifest.json.sig".into(),
        ok(base64_of(&[7u8; 64])),
    );
    let edge = TestEdge::serve(routes).await;
    let err = fetch_manifest(&edge.url, &UpdatePolicy::default())
        .await
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "verify: unknown release key id \"deadbeef\""
    );

    // With the development key the whole signed path is exercised live.
    let Some(key) = dev_signing_key() else {
        eprintln!("skipped signed half: COS_RELEASE_DEV_KEY not set");
        return;
    };
    let sig = sign_b64(&key, &body);
    let mut routes = Routes::new();
    routes.insert("/releases/stable/manifest.json".into(), ok(body.clone()));
    routes.insert("/releases/stable/manifest.json.sig".into(), ok(sig.clone()));
    // A beta manifest served at the stable path is refused even when signed.
    let beta_body = manifest_json("0.3.1", "beta", "789aeac8", now);
    routes.insert("/releases/beta/manifest.json".into(), ok(beta_body.clone()));
    routes.insert(
        "/releases/beta/manifest.json.sig".into(),
        ok(sign_b64(&key, &beta_body)),
    );
    routes.insert(
        "/releases/manifests/0.3.1.json".into(),
        ok(beta_body.clone()),
    );
    routes.insert(
        "/releases/manifests/0.3.1.json.sig".into(),
        ok(sign_b64(&key, &beta_body)),
    );
    let edge = TestEdge::serve(routes).await;
    let verified = fetch_manifest(&edge.url, &UpdatePolicy::default())
        .await
        .expect("signed v2 manifest verifies");
    assert!(verified.signature_ok);
    assert_eq!(verified.key_id, "789aeac8");
    assert_eq!(verified.manifest.version, "0.3.0");
    let pinned = UpdatePolicy {
        pinned_version: Some("0.3.1".into()),
        ..Default::default()
    };
    let verified = fetch_manifest(&edge.url, &pinned)
        .await
        .expect("pinned manifest verifies");
    assert_eq!(verified.manifest.version, "0.3.1");
    let mut routes = Routes::new();
    routes.insert(
        "/releases/stable/manifest.json".into(),
        ok(beta_body.clone()),
    );
    routes.insert(
        "/releases/stable/manifest.json.sig".into(),
        ok(sign_b64(&key, &beta_body)),
    );
    let edge = TestEdge::serve(routes).await;
    let err = fetch_manifest(&edge.url, &UpdatePolicy::default())
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("is a beta manifest, not stable"),
        "{err:#}"
    );
}

fn base64_of(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[tokio::test]
async fn download_release_file_enforces_size_and_sha256() {
    let payload = b"company-os-desktop tarball bytes".to_vec();
    let sha = hex::encode(Sha256::digest(&payload));
    let mut routes = Routes::new();
    routes.insert("/releases/good.tar.gz".into(), ok(payload.clone()));
    // Chunked: the client learns the real length only by streaming.
    routes.insert(
        "/releases/chunked.tar.gz".into(),
        ok_chunked(payload.clone()),
    );
    let edge = TestEdge::serve(routes).await;
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("good.tar.gz");
    let mut manifest = Manifest {
        version: "0.3.0".into(),
        ..Default::default()
    };

    for file in ["good.tar.gz", "chunked.tar.gz"] {
        let dest = tmp.path().join(file);
        // Size too small for the body: refused, nothing left behind.
        manifest.files.insert(
            file.into(),
            FileMeta {
                sha256: Some(sha.clone()),
                size: Some(payload.len() as u64 - 1),
            },
        );
        let err = download_release_file(&edge.url, &manifest, file, &dest)
            .await
            .expect_err("a body longer than the manifest size is refused");
        assert!(err.to_string().contains("size mismatch"), "{file}: {err:#}");
        assert!(
            !dest.exists() && !dest.with_extension("partial").exists(),
            "{file}: no artifact survives a size refusal"
        );

        // Size too large: also refused.
        manifest.files.get_mut(file).unwrap().size = Some(payload.len() as u64 + 1);
        let err = download_release_file(&edge.url, &manifest, file, &dest)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("size mismatch"), "{file}: {err:#}");
        assert!(
            !dest.exists() && !dest.with_extension("partial").exists(),
            "{file}"
        );
    }

    // Exact size + sha256: accepted.
    manifest.files.get_mut("good.tar.gz").unwrap().size = Some(payload.len() as u64);
    download_release_file(&edge.url, &manifest, "good.tar.gz", &dest)
        .await
        .expect("matching size and checksum");
    assert_eq!(std::fs::read(&dest).unwrap(), payload);

    // Right size, wrong checksum: still refused.
    let dest2 = tmp.path().join("bad.tar.gz");
    manifest.files.get_mut("good.tar.gz").unwrap().sha256 = Some("00".repeat(32));
    let err = download_release_file(&edge.url, &manifest, "good.tar.gz", &dest2)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("checksum mismatch"), "{err:#}");
    assert!(!dest2.exists());
}

// ---------------------------------------------------------------------------
// Staging and applying the packages as they ship
// ---------------------------------------------------------------------------

/// Write a stand-in for the shipped program at `path`: it answers `--version`
/// with `report`, the way the real one prints its clap name.
#[cfg(unix)]
fn write_program(path: &Path, report: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\necho '{report}'\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Pack `root` (a directory inside `dir`) and serve it as release `file`.
#[cfg(unix)]
async fn serve_package(dir: &Path, root: &str, version: &str, file: &str) -> (TestEdge, Manifest) {
    let tarball = dir.join(file);
    run(
        "tar",
        &[
            "-czf",
            &tarball.to_string_lossy(),
            "-C",
            &dir.to_string_lossy(),
            root,
        ],
    )
    .unwrap();
    let body = std::fs::read(&tarball).unwrap();
    let mut manifest = Manifest {
        version: version.into(),
        ..Default::default()
    };
    manifest.files.insert(
        file.into(),
        FileMeta {
            sha256: Some(hex::encode(Sha256::digest(&body))),
            size: Some(body.len() as u64),
        },
    );
    let edge = TestEdge::serve(Routes::from([(format!("/releases/{file}"), ok(body))])).await;
    (edge, manifest)
}

/// The layout `scripts/package-linux.sh` produces, staged and applied.
#[cfg(unix)]
#[tokio::test]
async fn managed_update_installs_the_packaged_program() {
    let tmp = tempfile::tempdir().unwrap();
    let file = headless_artifact("0.3.0");
    let root = file.strip_suffix(".tar.gz").unwrap();
    write_program(
        &tmp.path().join(root).join("company-os-desktop"),
        "company-os-desktop 0.3.0",
    );
    let (edge, manifest) = serve_package(tmp.path(), root, "0.3.0", &file).await;
    let app_root = tmp.path().join("app");

    let staged = stage_headless(&edge.url, &manifest, &app_root)
        .await
        .expect("the shipped Linux package stages");
    assert_eq!(staged, app_root.join("0.3.0"));
    apply_headless(&app_root, "0.3.0").unwrap();
    assert!(
        managed_program(&app_root).is_file(),
        "\"Restart to update\" must start a file the update installed, not {}",
        managed_program(&app_root).display()
    );
}

/// The program's own name is part of the check: an upstream Zeron build in the
/// right place, or another version, never replaces an installation.
#[cfg(unix)]
#[tokio::test]
async fn managed_update_refuses_another_program_or_version() {
    for report in ["zeron 0.3.0", "company-os-desktop 0.2.9"] {
        let tmp = tempfile::tempdir().unwrap();
        let file = headless_artifact("0.3.0");
        let root = file.strip_suffix(".tar.gz").unwrap();
        write_program(&tmp.path().join(root).join("company-os-desktop"), report);
        let (edge, manifest) = serve_package(tmp.path(), root, "0.3.0", &file).await;
        let app_root = tmp.path().join("app");
        let err = stage_headless(&edge.url, &manifest, &app_root)
            .await
            .expect_err(report);
        assert!(err.to_string().contains(report), "{report}: {err:#}");
        assert!(!app_root.join("0.3.0").exists(), "{report}");
    }
}

/// The layout `scripts/package-macos.sh` produces, staged and swapped in. A
/// copy still installed under the old bundle name updates where it is.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn mac_update_installs_the_packaged_bundle() {
    for installed_name in ["Company OS.app", "Zeron.app"] {
        let tmp = tempfile::tempdir().unwrap();
        let program = "Contents/MacOS/company-os-desktop";
        let file = mac_app_artifact("0.3.0");
        write_program(
            &tmp.path().join("Company OS.app").join(program),
            "company-os-desktop 0.3.0",
        );
        let (edge, manifest) = serve_package(tmp.path(), "Company OS.app", "0.3.0", &file).await;
        let data_dir = tmp.path().join("data");

        let staged = stage_mac_app(&edge.url, &manifest, &data_dir)
            .await
            .expect("the shipped macOS package stages");
        // A second call reuses the verified stage instead of downloading again.
        assert_eq!(
            stage_mac_app(&edge.url, &manifest, &data_dir)
                .await
                .unwrap(),
            staged
        );
        assert_eq!(edge.paths().len(), 1);

        let bundle = tmp.path().join("Applications").join(installed_name);
        write_program(&bundle.join(program), "company-os-desktop 0.2.0");
        InstallKind::MacApp {
            bundle: bundle.clone(),
        }
        .apply_desktop(&staged, false)
        .unwrap();
        verify_staged_binary(&bundle.join(program), "0.3.0")
            .await
            .expect("the installed bundle now runs the new version");
    }
}

/// `--version` is checked on every platform, Windows included, against the
/// name clap prints.
#[test]
fn expected_version_report_uses_the_program_name() {
    assert_eq!(version_report("0.3.0"), "company-os-desktop 0.3.0");
}

/// The updater, the program's command line and the packaging scripts are
/// edited apart; an upstream merge once renamed only some of them back.
#[test]
fn shipped_names_match_the_program_and_packages() {
    let main = include_str!("../../../apps/zeron/src/main.rs");
    let linux = include_str!("../../../scripts/package-linux.sh");
    let macos = include_str!("../../../scripts/package-macos.sh");
    let daemon = include_str!("../../../apps/zeron/src/daemon.rs");
    for (source, expected) in [
        (main, format!("name = \"{PROGRAM}\"")),
        (linux, format!("\"$STAGE/{PROGRAM}\"")),
        (macos, format!("APP=\"$OUT_DIR/{MAC_BUNDLE}\"")),
        (macos, format!("\"$APP/{MAC_PROGRAM}\"")),
        (daemon, format!("LAUNCHD_LABEL: &str = \"{LAUNCHD_LABEL}\"")),
        (daemon, format!("SYSTEMD_UNIT: &str = \"{SYSTEMD_UNIT}\"")),
    ] {
        assert!(source.contains(&expected), "missing {expected}");
    }
}

/// The daemon recognizes its own unit, not an upstream Zeron service that may
/// run on the same machine.
#[test]
fn service_cgroup_is_the_company_os_unit() {
    let cgroup =
        |unit: &str| format!("0::/user.slice/user-1000.slice/user@1000.service/app.slice/{unit}\n");
    assert!(in_service_cgroup(&cgroup("company-os-desktop.service")));
    assert!(!in_service_cgroup(&cgroup("zeron.service")));
    assert!(!in_service_cgroup(&cgroup("app-company-os-desktop.scope")));
}

#[tokio::test]
async fn updater_honours_policy_changes_without_network_on_manual() {
    let edge = TestEdge::serve(Routes::new()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (policy_tx, policy_rx) = watch::channel(UpdatePolicy {
        channel: UpdateChannel::Manual,
        pinned_version: Some("0.2.5".into()),
        ..Default::default()
    });
    let updater = Updater::spawn_in(
        edge.url.clone(),
        None,
        policy_rx,
        Some(tmp.path().to_path_buf()),
    );
    let mut status = updater.watch();
    assert_eq!(
        status.borrow().channel,
        "manual",
        "initial status carries the policy channel"
    );
    updater.check_now();
    tokio::time::timeout(std::time::Duration::from_secs(5), status.changed())
        .await
        .expect("check publishes within 5 s")
        .unwrap();
    let published = status.borrow_and_update().clone();
    assert_eq!(published.channel, "manual");
    assert_eq!(published.pinned_version.as_deref(), Some("0.2.5"));
    assert_eq!(published.error, None);
    assert!(
        edge.paths().is_empty(),
        "a manual channel never touches the edge: {:?}",
        edge.paths()
    );

    // Switching to stable wakes the loop and hits the edge (which has nothing).
    policy_tx
        .send(UpdatePolicy {
            channel: UpdateChannel::Stable,
            ..Default::default()
        })
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), status.changed())
        .await
        .expect("policy change triggers a check")
        .unwrap();
    let published = status.borrow_and_update().clone();
    assert!(
        published.error.is_some(),
        "an empty edge reports a check error: {published:?}"
    );
    assert!(
        edge.paths()
            .iter()
            .any(|p| p == "/releases/stable/manifest.json"),
        "stable channel consults the edge: {:?}",
        edge.paths()
    );
    assert!(
        load_seen_head(tmp.path()).is_none(),
        "nothing verified, nothing persisted"
    );
    updater.shutdown().await;
}

/// Full engine-side path against a signed edge: manifest + release log verify,
/// the head is persisted, the update log gains a line, and a second check
/// against an older log is refused as a rollback. Needs the development key.
#[tokio::test]
async fn updater_persists_seen_head_and_refuses_older_log() {
    let Some(key) = dev_signing_key() else {
        eprintln!("skipped: COS_RELEASE_DEV_KEY not set");
        return;
    };
    let now = chrono::Utc::now();
    let body = manifest_json("0.3.0", "stable", "789aeac8", now);
    let sig = sign_b64(&key, &body);
    let manifest_sha256 = hex::encode(Sha256::digest(&body));
    let log_line = |seq: u64, version: &str, prev: &str| {
        release_log::test_support::line(
            &key,
            seq,
            &release_log::test_support::Entry {
                version,
                channel: "stable",
                manifest_sha256: &manifest_sha256,
                published_at: "2026-09-17T00:00:00Z",
            },
            prev,
        )
    };
    let l1 = log_line(1, "0.2.4", "");
    let l2 = log_line(2, "0.3.0", &release_log::test_support::line_sha256(&l1));
    let full_log = format!("{l1}\n{l2}\n");
    let older_log = format!("{l1}\n");

    let mut routes = Routes::new();
    routes.insert("/releases/stable/manifest.json".into(), ok(body.clone()));
    routes.insert("/releases/stable/manifest.json.sig".into(), ok(sig.clone()));
    routes.insert("/releases/release-log.jsonl".into(), ok(full_log.clone()));
    let edge = TestEdge::serve(routes).await;
    let tmp = tempfile::tempdir().unwrap();
    let (_policy_tx, policy_rx) = watch::channel(UpdatePolicy::default());
    let updater = Updater::spawn_in(
        edge.url.clone(),
        None,
        policy_rx,
        Some(tmp.path().to_path_buf()),
    );
    let mut status = updater.watch();
    updater.check_now();
    tokio::time::timeout(std::time::Duration::from_secs(5), status.changed())
        .await
        .expect("check publishes")
        .unwrap();
    let published = status.borrow_and_update().clone();
    assert_eq!(published.error, None, "{published:?}");
    assert!(published.signature_ok);
    assert_eq!(published.key_id.as_deref(), Some("789aeac8"));
    assert_eq!(published.latest_version.as_deref(), Some("0.3.0"));
    assert_eq!(
        load_seen_head(tmp.path()).as_deref(),
        Some(hex::encode(Sha256::digest(l2.as_bytes())).as_str()),
        "the verified head is persisted"
    );
    let update_log = std::fs::read_to_string(tmp.path().join("updates/update-log.jsonl")).unwrap();
    assert_eq!(update_log.lines().count(), 1);
    assert!(
        update_log.contains("\"key_id\":\"789aeac8\""),
        "{update_log}"
    );
    updater.shutdown().await;

    // Same device, an edge that rolled its log back to before the head.
    let mut routes = Routes::new();
    routes.insert("/releases/stable/manifest.json".into(), ok(body.clone()));
    routes.insert("/releases/stable/manifest.json.sig".into(), ok(sig));
    routes.insert("/releases/release-log.jsonl".into(), ok(older_log));
    let edge = TestEdge::serve(routes).await;
    let (_policy_tx, policy_rx) = watch::channel(UpdatePolicy::default());
    let updater = Updater::spawn_in(
        edge.url.clone(),
        None,
        policy_rx,
        Some(tmp.path().to_path_buf()),
    );
    let mut status = updater.watch();
    updater.check_now();
    tokio::time::timeout(std::time::Duration::from_secs(5), status.changed())
        .await
        .expect("check publishes")
        .unwrap();
    let published = status.borrow_and_update().clone();
    assert_eq!(
        published.error.as_deref(),
        Some("release older than the last verified release; refusing rollback")
    );
    assert!(!published.update_available);
    assert_eq!(
        load_seen_head(tmp.path()).as_deref(),
        Some(hex::encode(Sha256::digest(l2.as_bytes())).as_str()),
        "a refused log never moves the head"
    );
    updater.shutdown().await;
}
