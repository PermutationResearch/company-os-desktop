//! The append-only release log (`releases/release-log.jsonl`, contract §4.2):
//! one signed line per published release, hash-chained through `prev`, so a
//! client can tell "the edge is serving an older log" from "nothing new".
//!
//! Each line is signed over its canonical form (the object without `sig`,
//! keys sorted, no whitespace — `canonical_line`); `prev` names the sha256 of
//! the previous line exactly as it appears in the file. Lines carry no
//! `key_id`, so every pinned release key is tried. After a log verifies the
//! client persists the head hash to `updates/seen-log-head`; a later log that
//! does not contain that head, or a release that sits before it, is refused
//! as a rollback.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::signing::{PINNED_RELEASE_KEYS, PinnedKey, SigningError, verify_raw};

/// Relative to `device_root`; the sha256 of the last verified log line.
pub const SEEN_HEAD_FILE: &str = "updates/seen-log-head";

/// The exact text §11 reserves for an anti-rollback refusal.
pub const ROLLBACK_REFUSED: &str =
    "release older than the last verified release; refusing rollback";

/// One verified line of the release log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseLogLine {
    pub seq: u64,
    pub version: String,
    pub channel: String,
    pub manifest_sha256: String,
    /// sha256 of the previous line's bytes; empty on the first line.
    pub prev: String,
    pub published_at: String,
    /// base64 raw Ed25519 over [`canonical_line`] of this object.
    pub sig: String,
    /// sha256 of this line's bytes — what the next line's `prev` and the
    /// stored head refer to. Derived on parse, never part of the wire form.
    #[serde(skip)]
    pub line_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseLog {
    /// sha256 of the last line.
    pub head: String,
    pub entries: Vec<ReleaseLogLine>,
}

impl ReleaseLog {
    /// The newest entry for `version`, whichever channel published it.
    pub fn find_version(&self, version: &str) -> Option<&ReleaseLogLine> {
        self.entries
            .iter()
            .rev()
            .find(|line| line.version == version)
    }

    fn index_of_hash(&self, hash: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|line| line.line_sha256 == hash)
    }
}

/// Parse and verify every line (signature under a pinned key, `prev` chain,
/// consecutive `seq`). An empty log is malformed: a release channel that has
/// shipped a signed manifest has at least one line.
pub fn parse_and_verify(bytes: &[u8]) -> Result<ReleaseLog, SigningError> {
    parse_and_verify_with_keys(bytes, PINNED_RELEASE_KEYS)
}

/// [`parse_and_verify`] under an explicit key set (rotation tests).
pub fn parse_and_verify_with_keys(
    bytes: &[u8],
    keys: &[PinnedKey],
) -> Result<ReleaseLog, SigningError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| SigningError::Malformed("release log is not UTF-8".into()))?;
    let mut entries: Vec<ReleaseLogLine> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let raw = raw.trim_end_matches('\r');
        if raw.trim().is_empty() {
            continue;
        }
        let number = index + 1;
        let value: serde_json::Value = serde_json::from_str(raw).map_err(|err| {
            SigningError::Malformed(format!("release log line {number} is not JSON: {err}"))
        })?;
        let mut line: ReleaseLogLine = serde_json::from_value(value.clone())
            .map_err(|err| SigningError::Malformed(format!("release log line {number}: {err}")))?;
        let canonical = canonical_line(&value)?;
        if !keys
            .iter()
            .any(|key| verify_raw(&key.public_key, &canonical, &line.sig).is_ok())
        {
            return Err(SigningError::BadSignature);
        }
        let expected_prev = entries
            .last()
            .map(|prev| prev.line_sha256.as_str())
            .unwrap_or("");
        if line.prev != expected_prev {
            return Err(SigningError::Malformed(format!(
                "release log line {number} (seq {}): prev does not match the previous line",
                line.seq
            )));
        }
        if let Some(prev) = entries.last()
            && line.seq != prev.seq + 1
        {
            return Err(SigningError::Malformed(format!(
                "release log line {number}: seq {} does not follow {}",
                line.seq, prev.seq
            )));
        }
        line.line_sha256 = hex::encode(Sha256::digest(raw.as_bytes()));
        entries.push(line);
    }
    let head = entries
        .last()
        .map(|line| line.line_sha256.clone())
        .ok_or_else(|| SigningError::Malformed("release log is empty".into()))?;
    Ok(ReleaseLog { head, entries })
}

/// The bytes a line's signature covers: the JSON object minus `sig`, keys
/// sorted at every level, no whitespace. Mirrors
/// `python3 -c 'json.dumps(obj, sort_keys=True, separators=(",", ":"))'`
/// in `scripts/make-release-fixtures.sh` and the CI signer.
pub fn canonical_line(value: &serde_json::Value) -> Result<Vec<u8>, SigningError> {
    let serde_json::Value::Object(map) = value else {
        return Err(SigningError::Malformed(
            "release log line is not an object".into(),
        ));
    };
    let sorted: BTreeMap<&String, &serde_json::Value> = map
        .iter()
        .filter(|(key, _)| key.as_str() != "sig")
        .collect();
    let mut out = Vec::new();
    write_canonical_map(&sorted, &mut out)?;
    Ok(out)
}

fn write_canonical(value: &serde_json::Value, out: &mut Vec<u8>) -> Result<(), SigningError> {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<&String, &serde_json::Value> = map.iter().collect();
            write_canonical_map(&sorted, out)
        }
        serde_json::Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical(item, out)?;
            }
            out.push(b']');
            Ok(())
        }
        scalar => serde_json::to_writer(&mut *out, scalar)
            .map_err(|err| SigningError::Malformed(format!("canonicalising line: {err}"))),
    }
}

fn write_canonical_map(
    map: &BTreeMap<&String, &serde_json::Value>,
    out: &mut Vec<u8>,
) -> Result<(), SigningError> {
    out.push(b'{');
    for (i, (key, value)) in map.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut *out, key)
            .map_err(|err| SigningError::Malformed(format!("canonicalising line: {err}")))?;
        out.push(b':');
        write_canonical(value, out)?;
    }
    out.push(b'}');
    Ok(())
}

/// The head hash persisted by the last successful check, if any.
pub fn load_seen_head(data_dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(data_dir.join(SEEN_HEAD_FILE)).ok()?;
    let head = head.trim();
    (!head.is_empty()).then(|| head.to_string())
}

/// Persist `head` (temp + rename, like every other device_root writer).
pub fn store_seen_head(data_dir: &Path, head: &str) -> anyhow::Result<()> {
    let path = data_dir.join(SEEN_HEAD_FILE);
    let dir = path.parent().context("seen-log-head has no parent")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = dir.join(format!(".seen-log-head.tmp-{}", std::process::id()));
    std::fs::write(&tmp, format!("{head}\n"))
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, &path).with_context(|| format!("moving {} into place", path.display()))
}

/// Refuse a log that does not contain the stored head (an older or forked
/// log), a version the log never published, and a release that was published
/// before the stored head (an older manifest served against a current log).
pub fn check_not_rollback(
    log: &ReleaseLog,
    seen_head: Option<&str>,
    version: &str,
) -> Result<(), SigningError> {
    let seen_index = match seen_head {
        Some(head) => Some(
            log.index_of_hash(head)
                .ok_or_else(|| SigningError::Malformed(ROLLBACK_REFUSED.into()))?,
        ),
        None => None,
    };
    let version_index = log
        .entries
        .iter()
        .rposition(|line| line.version == version)
        .ok_or_else(|| {
            SigningError::Malformed(format!("version {version} is not in the release log"))
        })?;
    if seen_index.is_some_and(|seen| version_index < seen) {
        return Err(SigningError::Malformed(ROLLBACK_REFUSED.into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signing::test_support::{fresh_key, pin, sign_b64};

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/release/release-log.jsonl"
    );

    fn fixture() -> Vec<u8> {
        std::fs::read(FIXTURE).expect("release-log fixture")
    }

    /// Build a signed, chained log in-test so the chain rules are exercised
    /// without the fixture key.
    fn build_log(key: &ed25519_dalek::SigningKey, versions: &[&str]) -> String {
        let mut lines: Vec<String> = Vec::new();
        for (i, version) in versions.iter().enumerate() {
            let prev = lines
                .last()
                .map(|line| hex::encode(Sha256::digest(line.as_bytes())))
                .unwrap_or_default();
            let mut obj = serde_json::json!({
                "seq": i as u64 + 1,
                "version": version,
                "channel": "stable",
                "manifest_sha256": hex::encode(Sha256::digest(version.as_bytes())),
                "prev": prev,
                "published_at": "2026-09-17T00:00:00Z",
            });
            let sig = sign_b64(key, &canonical_line(&obj).unwrap());
            obj["sig"] = serde_json::Value::String(sig);
            lines.push(obj.to_string());
        }
        lines.join("\n") + "\n"
    }

    #[test]
    fn head_hash_chain_verifies() {
        let bytes = fixture();
        let log = parse_and_verify(&bytes).expect("fixture log verifies under the dev key");
        let text = String::from_utf8(bytes.clone()).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        assert!(lines.len() >= 3, "fixture has at least three lines");
        assert_eq!(log.entries.len(), lines.len());
        assert_eq!(
            log.head,
            hex::encode(Sha256::digest(lines.last().unwrap().as_bytes())),
            "head is the sha256 of the last line as served"
        );
        for pair in log.entries.windows(2) {
            assert_eq!(
                pair[1].prev, pair[0].line_sha256,
                "prev links to the previous line"
            );
            assert_eq!(pair[1].seq, pair[0].seq + 1);
        }
        // Splicing a line out breaks the chain even though every remaining
        // signature is genuine.
        let spliced = format!("{}\n{}\n", lines[0], lines[2]);
        assert!(
            matches!(parse_and_verify(spliced.as_bytes()), Err(SigningError::Malformed(msg)) if msg.contains("prev")),
            "a spliced log must fail on the chain, not the signature"
        );
        // Editing a field breaks that line's signature.
        let tampered = text.replacen(&format!("\"{}\"", log.entries[1].version), "\"0.0.1\"", 1);
        assert_ne!(tampered, text);
        assert_eq!(
            parse_and_verify(tampered.as_bytes()),
            Err(SigningError::BadSignature)
        );
    }

    #[test]
    fn check_not_rollback_refuses_older_head_and_older_version() {
        let log = parse_and_verify(&fixture()).unwrap();
        let versions: Vec<&str> = log.entries.iter().map(|l| l.version.as_str()).collect();
        let newest = *versions.last().unwrap();
        let older = versions[versions.len() - 2];
        let middle_head = log.entries[log.entries.len() - 2].line_sha256.clone();

        assert_eq!(
            check_not_rollback(&log, None, newest),
            Ok(()),
            "first contact accepts"
        );
        assert_eq!(check_not_rollback(&log, Some(&log.head), newest), Ok(()));
        assert_eq!(
            check_not_rollback(&log, Some(&middle_head), newest),
            Ok(()),
            "a newer log than the seen head is fine"
        );
        assert_eq!(
            check_not_rollback(&log, Some(&log.head), older),
            Err(SigningError::Malformed(ROLLBACK_REFUSED.into())),
            "a release behind the seen head is a rollback"
        );
        assert_eq!(
            check_not_rollback(&log, Some("0".repeat(64).as_str()), newest),
            Err(SigningError::Malformed(ROLLBACK_REFUSED.into())),
            "a log that does not contain the seen head is older or forked"
        );
        assert!(
            matches!(check_not_rollback(&log, None, "42.0.0"), Err(SigningError::Malformed(msg)) if msg.contains("not in the release log"))
        );
        // The wire text is the exact §11 string.
        assert_eq!(
            SigningError::Malformed(ROLLBACK_REFUSED.into()).to_string(),
            "release older than the last verified release; refusing rollback"
        );
    }

    #[test]
    fn in_test_key_chain_and_rotation() {
        let (a, b) = (fresh_key(), fresh_key());
        let log_a = build_log(&a, &["0.1.0", "0.2.0"]);
        let log_b = build_log(&b, &["0.1.0"]);
        assert!(parse_and_verify_with_keys(log_a.as_bytes(), &[pin(&a), pin(&b)]).is_ok());
        assert!(
            parse_and_verify_with_keys(log_b.as_bytes(), &[pin(&a), pin(&b)]).is_ok(),
            "either pinned key signs lines"
        );
        assert_eq!(
            parse_and_verify_with_keys(log_a.as_bytes(), &[pin(&b)]),
            Err(SigningError::BadSignature),
            "a key outside the set never verifies"
        );
        assert!(matches!(
            parse_and_verify_with_keys(b"", &[pin(&a)]),
            Err(SigningError::Malformed(msg)) if msg.contains("empty")
        ));
        // Canonical form ignores key order and whitespace, but not values.
        let a1 = serde_json::json!({"seq": 1, "version": "x", "sig": "zz"});
        let a2: serde_json::Value =
            serde_json::from_str(r#"{ "sig":"other", "version" : "x", "seq":1 }"#).unwrap();
        assert_eq!(canonical_line(&a1).unwrap(), canonical_line(&a2).unwrap());
        assert_eq!(canonical_line(&a1).unwrap(), br#"{"seq":1,"version":"x"}"#);
    }

    #[test]
    fn seen_head_round_trips_through_temp_and_rename() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(load_seen_head(tmp.path()), None, "absent file is None");
        store_seen_head(tmp.path(), "abc123").unwrap();
        assert_eq!(load_seen_head(tmp.path()).as_deref(), Some("abc123"));
        store_seen_head(tmp.path(), "def456").unwrap();
        assert_eq!(
            load_seen_head(tmp.path()).as_deref(),
            Some("def456"),
            "overwrite replaces"
        );
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path().join("updates"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with('.'))
            .collect();
        assert!(leftovers.is_empty(), "no temp files survive: {leftovers:?}");
        std::fs::write(tmp.path().join(SEEN_HEAD_FILE), "  \n").unwrap();
        assert_eq!(load_seen_head(tmp.path()), None, "blank file is None");
    }
}
