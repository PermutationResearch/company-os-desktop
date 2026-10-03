//! The append-only release log (`releases/release-log.jsonl`, contract §4.2):
//! one signed line per published release, hash-chained through `prev`, so a
//! client can tell "the edge is serving an older log" from "nothing new".
//!
//! Wire rule (shared verbatim with `scripts/sign-release.sh`,
//! `scripts/make-release-fixtures.sh` and `install/install.sh`): a line is
//! compact JSON with the members `seq, version, channel, manifest_sha256,
//! prev, published_at, sig` in that order and `sig` last. The signed bytes are
//! the line's own bytes with the trailing `,"sig":"…"` member cut off and the
//! object re-closed with `}` ([`signed_bytes`]) — never a re-serialisation, so
//! producer and verifier can disagree about nothing. `prev` is the sha256 of
//! the previous line exactly as served (no newline); `seq` counts from 1. Lines
//! carry no `key_id`, so every pinned release key is tried. After a log
//! verifies the client persists the head hash (sha256 of the last line) to
//! `updates/seen-log-head`; a later log that does not contain that head, or a
//! release that sits before it, is refused as a rollback.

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

/// The member that must close every line: `,"sig":"<b64>"}`.
const SIG_MEMBER_PREFIX: &[u8] = b",\"sig\":\"";

/// One verified line of the release log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseLogLine {
    pub seq: u64,
    pub version: String,
    pub channel: String,
    /// The manifest hash at publish time. Informational: the weekly
    /// `refresh-manifests` job re-signs manifest bytes (new `expires_at`)
    /// without appending a line, so verifiers match a manifest to the log by
    /// `(version, channel)`, never by this hash.
    pub manifest_sha256: String,
    /// sha256 of the previous line's bytes; empty on the first line.
    pub prev: String,
    pub published_at: String,
    /// base64 raw Ed25519 over [`signed_bytes`] of this line.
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

    /// The newest entry for `version` on `channel` — the lookup the contract
    /// uses to tie a served manifest to the log (`manifest_sha256` is only
    /// informational, see [`ReleaseLogLine::manifest_sha256`]).
    pub fn find_release(&self, version: &str, channel: &str) -> Option<&ReleaseLogLine> {
        self.entries
            .iter()
            .rev()
            .find(|line| line.version == version && line.channel == channel)
    }

    fn index_of_hash(&self, hash: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|line| line.line_sha256 == hash)
    }
}

/// Parse and verify every line (signature under a pinned key, `prev` chain,
/// `seq` consecutive from 1). An empty log is malformed: a release channel
/// that has shipped a signed manifest has at least one line.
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
        let mut line: ReleaseLogLine = serde_json::from_str(raw).map_err(|err| {
            SigningError::Malformed(format!("release log line {number} is not valid: {err}"))
        })?;
        let (message, sig) = split_signed(raw.as_bytes())
            .map_err(|err| SigningError::Malformed(format!("release log line {number}: {err}")))?;
        // The sliced signature and the parsed one describe the same member;
        // base64 needs no JSON escaping, so anything else is a malformed line
        // rather than a signature to try.
        if sig != line.sig.as_bytes() {
            return Err(SigningError::Malformed(format!(
                "release log line {number}: sig member is not plain base64"
            )));
        }
        if !keys
            .iter()
            .any(|key| verify_raw(&key.public_key, &message, &line.sig).is_ok())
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
        let expected_seq = entries.last().map(|prev| prev.seq + 1).unwrap_or(1);
        if line.seq != expected_seq {
            return Err(SigningError::Malformed(format!(
                "release log line {number}: seq {} is not {expected_seq}",
                line.seq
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

/// The bytes a line's signature covers: the line up to (not including) the
/// last `,"sig":"` plus a closing `}`. The line is never re-serialised; the
/// only requirement is that `sig` is the final member.
pub fn signed_bytes(line: &[u8]) -> Result<Vec<u8>, SigningError> {
    split_signed(line).map(|(message, _)| message)
}

/// `(signed bytes, base64 signature)` of one line, or why the line's last
/// member is not `"sig"`.
fn split_signed(line: &[u8]) -> Result<(Vec<u8>, &[u8]), SigningError> {
    let start = line
        .windows(SIG_MEMBER_PREFIX.len())
        .rposition(|window| window == SIG_MEMBER_PREFIX)
        .ok_or_else(|| SigningError::Malformed("no \",\\\"sig\\\":\\\"\" member".into()))?;
    let after = &line[start + SIG_MEMBER_PREFIX.len()..];
    let Some(sig) = after.strip_suffix(b"\"}") else {
        return Err(SigningError::Malformed(
            "the sig member must close the line".into(),
        ));
    };
    if sig.contains(&b'"') {
        return Err(SigningError::Malformed(
            "the sig member must be the last member".into(),
        ));
    }
    let mut message = line[..start].to_vec();
    message.push(b'}');
    Ok((message, sig))
}

/// The head hash persisted by the last successful check, if any.
pub fn load_seen_head(data_dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(data_dir.join(SEEN_HEAD_FILE)).ok()?;
    let head = head.trim();
    (!head.is_empty()).then(|| head.to_string())
}

/// Persist `head` as `<hex>\n` (temp + rename, 0600, like every other
/// device_root writer).
pub fn store_seen_head(data_dir: &Path, head: &str) -> anyhow::Result<()> {
    let path = data_dir.join(SEEN_HEAD_FILE);
    let dir = path.parent().context("seen-log-head has no parent")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = dir.join(format!(".seen-log-head.tmp-{}", std::process::id()));
    {
        use std::io::Write as _;
        let mut file = crate::private_file_options()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        file.write_all(format!("{head}\n").as_bytes())
            .with_context(|| format!("writing {}", tmp.display()))?;
        file.sync_all().ok();
    }
    std::fs::rename(&tmp, &path).with_context(|| format!("moving {} into place", path.display()))
}

/// Refuse a log that does not contain the stored head: it is older than what
/// this device already verified, or a fork of it.
pub fn check_log_contains_seen_head(
    log: &ReleaseLog,
    seen_head: Option<&str>,
) -> Result<usize, SigningError> {
    match seen_head {
        Some(head) => log
            .index_of_hash(head)
            .ok_or_else(|| SigningError::Malformed(ROLLBACK_REFUSED.into())),
        None => Ok(0),
    }
}

/// Refuse a log that does not contain the stored head (an older or forked
/// log), a version the log never published, and a release that was published
/// before the stored head (an older manifest served against a current log).
pub fn check_not_rollback(
    log: &ReleaseLog,
    seen_head: Option<&str>,
    version: &str,
) -> Result<(), SigningError> {
    let seen_index = seen_head
        .map(|_| check_log_contains_seen_head(log, seen_head))
        .transpose()?;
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
pub(crate) mod test_support {
    //! Producer-side helpers for tests: build lines exactly as
    //! `scripts/sign-release.sh` does (fixed key order, compact, `sig` last).

    use ed25519_dalek::SigningKey;
    use sha2::{Digest as _, Sha256};

    use crate::signing::test_support::sign_b64;

    /// One release described by a log line.
    pub struct Entry<'a> {
        pub version: &'a str,
        pub channel: &'a str,
        pub manifest_sha256: &'a str,
        pub published_at: &'a str,
    }

    /// The unsigned body in the producer's fixed order — the exact bytes the
    /// signature covers.
    pub fn body(seq: u64, entry: &Entry<'_>, prev: &str) -> String {
        format!(
            r#"{{"seq":{seq},"version":"{}","channel":"{}","manifest_sha256":"{}","prev":"{prev}","published_at":"{}"}}"#,
            entry.version, entry.channel, entry.manifest_sha256, entry.published_at
        )
    }

    /// A finished line: the body with `,"sig":"<b64>"` spliced in before the
    /// closing brace.
    pub fn line(key: &SigningKey, seq: u64, entry: &Entry<'_>, prev: &str) -> String {
        let body = body(seq, entry, prev);
        let sig = sign_b64(key, body.as_bytes());
        format!("{},\"sig\":\"{sig}\"}}", &body[..body.len() - 1])
    }

    pub fn line_sha256(line: &str) -> String {
        hex::encode(Sha256::digest(line.as_bytes()))
    }

    /// A chained log for `versions` on `stable`, one line each, trailing
    /// newline. Returns the text and each line separately.
    pub fn build_log(key: &SigningKey, versions: &[&str]) -> (String, Vec<String>) {
        build_log_on(key, "stable", versions)
    }

    pub fn build_log_on(
        key: &SigningKey,
        channel: &str,
        versions: &[&str],
    ) -> (String, Vec<String>) {
        let mut lines: Vec<String> = Vec::new();
        for (i, version) in versions.iter().enumerate() {
            let prev = lines.last().map(|l| line_sha256(l)).unwrap_or_default();
            let entry = Entry {
                version,
                channel,
                manifest_sha256: &hex::encode(Sha256::digest(version.as_bytes())),
                published_at: "2026-09-17T00:00:00Z",
            };
            lines.push(line(key, i as u64 + 1, &entry, &prev));
        }
        (lines.join("\n") + "\n", lines)
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{Entry, build_log, line, line_sha256};
    use super::*;
    use crate::signing::test_support::{fresh_key, pin, sign_b64};

    const FIXTURE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/release/release-log.jsonl"
    );

    fn fixture() -> Vec<u8> {
        std::fs::read(FIXTURE).expect("release-log fixture")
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
        assert_eq!(log.entries[0].seq, 1, "seq counts from 1");
        assert_eq!(log.entries[0].prev, "", "the first line has no prev");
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
    fn signed_bytes_are_the_line_minus_the_trailing_sig_member() {
        let raw = br#"{"seq":1,"version":"0.3.0","channel":"stable","manifest_sha256":"ab","prev":"","published_at":"2026-09-16T20:00:00Z","sig":"AAAA"}"#;
        assert_eq!(
            signed_bytes(raw).unwrap(),
            br#"{"seq":1,"version":"0.3.0","channel":"stable","manifest_sha256":"ab","prev":"","published_at":"2026-09-16T20:00:00Z"}"#
        );
        // Whitespace and key order are signed as-is: no canonicalisation.
        let spaced = br#"{ "version":"0.3.0", "seq":1 ,"sig":"AAAA"}"#;
        assert_eq!(
            signed_bytes(spaced).unwrap(),
            br#"{ "version":"0.3.0", "seq":1 }"#
        );
        // `sig` must be the last member.
        for (bad, why) in [
            (&br#"{"sig":"AAAA","seq":1}"#[..], "sig first"),
            (
                &br#"{"seq":1,"sig":"AAAA","version":"x"}"#[..],
                "sig in the middle",
            ),
            (&br#"{"seq":1}"#[..], "no sig"),
            (
                &br#"{"seq":1,"sig":"AAAA"} "#[..],
                "trailing space after the brace",
            ),
        ] {
            assert!(
                matches!(signed_bytes(bad), Err(SigningError::Malformed(_))),
                "{why} must be malformed"
            );
        }
        // A value that merely contains the marker does not fool the slice: the
        // LAST occurrence is the member.
        let decoy = br#"{"version":",\"sig\":\"","sig":"BBBB"}"#;
        assert_eq!(
            signed_bytes(decoy).unwrap(),
            br#"{"version":",\"sig\":\""}"#
        );
    }

    #[test]
    fn producer_shaped_lines_verify_and_reserialised_ones_do_not() {
        let key = fresh_key();
        let keys = [pin(&key)];
        let (text, lines) = build_log(&key, &["0.1.0", "0.2.0"]);
        let log = parse_and_verify_with_keys(text.as_bytes(), &keys).expect("chain verifies");
        assert_eq!(log.head, line_sha256(&lines[1]));
        assert_eq!(log.entries[1].prev, line_sha256(&lines[0]));
        // The same object with one byte of whitespace added inside the body
        // is still valid JSON with `sig` last, but it is not the bytes the
        // producer signed: the rule is bytes, not a canonical form.
        let spaced = lines[0].replacen("\"seq\":", "\"seq\": ", 1);
        assert_ne!(spaced, lines[0]);
        let spaced_log = format!("{spaced}\n");
        assert_eq!(
            parse_and_verify_with_keys(spaced_log.as_bytes(), &keys),
            Err(SigningError::BadSignature),
            "re-serialised bytes must not verify"
        );
        // A key-sorting re-serialiser moves `version` after `sig`; that shape
        // is rejected as malformed before any crypto runs. Sort through a
        // BTreeMap: serde_json's own map order flips with its preserve_order
        // feature, which a workspace build unifies on (gpui enables it).
        let value: std::collections::BTreeMap<String, serde_json::Value> =
            serde_json::from_str(&lines[0]).unwrap();
        let sorted = serde_json::to_string(&value).unwrap();
        assert_ne!(sorted, lines[0], "sorted keys differ from the producer's");
        let sorted_log = format!("{sorted}\n");
        assert!(
            matches!(parse_and_verify_with_keys(sorted_log.as_bytes(), &keys), Err(SigningError::Malformed(msg)) if msg.contains("sig")),
            "sorted keys put sig before version, which is malformed"
        );
        // A line whose sig is not the last member is malformed before any
        // crypto runs, even with a genuine signature.
        let body_no_brace = &lines[0][..lines[0].len() - 1];
        let sig_start = body_no_brace.rfind(",\"sig\":\"").unwrap();
        let sig = &body_no_brace[sig_start + 8..body_no_brace.len() - 1];
        let moved = format!("{{\"sig\":\"{sig}\",{}}}\n", &lines[0][1..sig_start]);
        assert!(
            matches!(parse_and_verify_with_keys(moved.as_bytes(), &keys), Err(SigningError::Malformed(msg)) if msg.contains("sig")),
            "sig not last is malformed"
        );
        // seq must start at 1 and stay consecutive.
        let entry = Entry {
            version: "0.1.0",
            channel: "stable",
            manifest_sha256: "00",
            published_at: "2026-09-17T00:00:00Z",
        };
        let from_two = format!("{}\n", line(&key, 2, &entry, ""));
        assert!(
            matches!(parse_and_verify_with_keys(from_two.as_bytes(), &keys), Err(SigningError::Malformed(msg)) if msg.contains("seq 2 is not 1")),
            "a log must start at seq 1"
        );
        let skipped = format!(
            "{}\n{}\n",
            lines[0],
            line(&key, 3, &entry, &line_sha256(&lines[0]))
        );
        assert!(
            matches!(parse_and_verify_with_keys(skipped.as_bytes(), &keys), Err(SigningError::Malformed(msg)) if msg.contains("seq 3 is not 2")),
            "seq must be consecutive"
        );
        // A first line with a non-empty prev is a chain break.
        let dangling = format!("{}\n", line(&key, 1, &entry, "abc"));
        assert!(matches!(
            parse_and_verify_with_keys(dangling.as_bytes(), &keys),
            Err(SigningError::Malformed(msg)) if msg.contains("prev")
        ));
        // CRLF line endings are tolerated; the hash covers the line without
        // the CR.
        let crlf = lines.join("\r\n") + "\r\n";
        let log = parse_and_verify_with_keys(crlf.as_bytes(), &keys).unwrap();
        assert_eq!(log.head, line_sha256(&lines[1]));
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
        let unknown_head = "0".repeat(64);
        assert_eq!(
            check_not_rollback(&log, Some(&unknown_head), newest),
            Err(SigningError::Malformed(ROLLBACK_REFUSED.into())),
            "a log that does not contain the seen head is older or forked"
        );
        assert_eq!(
            check_log_contains_seen_head(&log, Some(&unknown_head)),
            Err(SigningError::Malformed(ROLLBACK_REFUSED.into()))
        );
        assert_eq!(
            check_log_contains_seen_head(&log, Some(&middle_head)),
            Ok(log.entries.len() - 2)
        );
        assert_eq!(check_log_contains_seen_head(&log, None), Ok(0));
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
        let (log_a, _) = build_log(&a, &["0.1.0", "0.2.0"]);
        let (log_b, _) = build_log(&b, &["0.1.0"]);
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
        // A signature over anything but the sliced bytes is refused.
        let body = super::test_support::body(
            1,
            &Entry {
                version: "0.1.0",
                channel: "stable",
                manifest_sha256: "00",
                published_at: "2026-09-17T00:00:00Z",
            },
            "",
        );
        let over_newline = sign_b64(&a, format!("{body}\n").as_bytes());
        let wrong = format!("{},\"sig\":\"{over_newline}\"}}\n", &body[..body.len() - 1]);
        assert_eq!(
            parse_and_verify_with_keys(wrong.as_bytes(), &[pin(&a)]),
            Err(SigningError::BadSignature),
            "the newline is not signed"
        );
    }

    #[test]
    fn find_release_matches_version_and_channel() {
        let key = fresh_key();
        let (stable, _) = super::test_support::build_log_on(&key, "stable", &["0.1.0"]);
        let (beta, _) = super::test_support::build_log_on(&key, "beta", &["0.2.0"]);
        // Splice: seq 2 on beta chained after seq 1 on stable.
        let first = stable.trim_end().to_string();
        let entry = Entry {
            version: "0.2.0",
            channel: "beta",
            manifest_sha256: "00",
            published_at: "2026-09-17T00:00:00Z",
        };
        let second = line(&key, 2, &entry, &line_sha256(&first));
        let _ = beta;
        let log =
            parse_and_verify_with_keys(format!("{first}\n{second}\n").as_bytes(), &[pin(&key)])
                .unwrap();
        assert!(log.find_release("0.2.0", "beta").is_some());
        assert!(log.find_release("0.2.0", "stable").is_none());
        assert!(log.find_version("0.2.0").is_some());
    }

    #[test]
    fn seen_head_round_trips_through_temp_and_rename() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(load_seen_head(tmp.path()), None, "absent file is None");
        store_seen_head(tmp.path(), "abc123").unwrap();
        assert_eq!(load_seen_head(tmp.path()).as_deref(), Some("abc123"));
        assert_eq!(
            std::fs::read_to_string(tmp.path().join(SEEN_HEAD_FILE)).unwrap(),
            "abc123\n",
            "the file stores the hex plus one newline"
        );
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
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(tmp.path().join(SEEN_HEAD_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "seen-log-head is 0600 (§2)");
        }
        std::fs::write(tmp.path().join(SEEN_HEAD_FILE), "  \n").unwrap();
        assert_eq!(load_seen_head(tmp.path()), None, "blank file is None");
    }
}
