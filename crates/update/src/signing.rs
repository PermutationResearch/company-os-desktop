//! Release trust: Ed25519 keys compiled into the binary and the manifest
//! verifier built on them (management-plane contract §1.3 item 1, §4.1, §4.3).
//!
//! Keys never travel over the manifest channel — no `next_key`, no skip flag.
//! Rotation is a release whose binary carries both key ids for 90 days; the
//! manifest names the key it was signed with through `key_id` and the verifier
//! refuses anything that is not in [`PINNED_RELEASE_KEYS`]. The same public keys
//! are embedded verbatim in `install/install.sh`, which cross-checks them against
//! the binary it just downloaded (exit 20 on mismatch).

use base64::Engine as _;
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest as _, Sha256};

use crate::Manifest;

/// A release-signing public key the binary trusts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinnedKey {
    /// First 8 hex of `sha256(raw 32-byte public key)` — see [`key_id`].
    pub key_id: &'static str,
    /// Raw Ed25519 public key.
    pub public_key: [u8; 32],
}

/// The release keys this build trusts. Order is irrelevant; every key is a peer.
///
/// Slot 1 — `cos-release-2026a` — DEVELOPMENT ONLY. This key pair was generated
/// for signing test fixtures and local builds; the CI-custody key replaces it
/// before any public release (`docs/device-plane/SBOM.md` rotation drill).
///
/// Slot 2 — `cos-release-2026b` — reserved for the rotation overlap: when the
/// custody key rotates, the successor is appended here, both ship for 90 days,
/// and the predecessor is removed in the release after that. It stays empty
/// until then so `key_id` lookups cannot match a placeholder.
pub const PINNED_RELEASE_KEYS: &[PinnedKey] = if cfg!(any(debug_assertions, test)) {
    &[DEVELOPMENT_RELEASE_KEY]
} else {
    // A release build trusts no key until the CI-custody key is pinned here:
    // updates fail closed instead of trusting a development key.
    &[]
};

/// Slot 1, `cos-release-2026a`: trusted by debug builds and this crate's own
/// test build (fixtures and local release testing), never by a shipped
/// release binary.
const DEVELOPMENT_RELEASE_KEY: PinnedKey = PinnedKey {
    key_id: "789aeac8",
    public_key: [
        0xd0, 0x1f, 0x4d, 0xea, 0xe4, 0xac, 0x03, 0x00, 0xf5, 0x0b, 0xe2, 0x3f, 0x23, 0x4f, 0x44,
        0x4a, 0x67, 0x52, 0x6b, 0x58, 0x8b, 0x95, 0xc5, 0x04, 0x57, 0xbe, 0xa9, 0x9d, 0x2e, 0x19,
        0x16, 0x5b,
    ],
};

/// Apple Developer ID Team ID the macOS installer pins for
/// `codesign --verify --deep --strict` (§1.3 item 2). The placeholder never
/// equals a real Team ID, so the gate fails closed until CI signing lands.
pub const PINNED_TEAM_ID: &str = "<TEAMID>";

/// The `schema` value a signed manifest must carry (§4.1).
pub const MANIFEST_SCHEMA_V2: &str = "company-os-desktop.release-manifest.v2";

/// A producer must not mint a manifest valid for longer than this; the weekly
/// `refresh-manifests` job re-signs so a frozen edge cannot serve an
/// old-but-valid manifest forever. Enforced here too so a producer bug cannot
/// quietly extend the window.
const MAX_VALIDITY: chrono::TimeDelta = chrono::TimeDelta::days(30);

/// `key_id` of a raw public key: first 8 hex of `sha256(raw pubkey)`.
pub fn key_id(public_key: &[u8; 32]) -> String {
    hex::encode(Sha256::digest(public_key))[..8].to_string()
}

/// Why a manifest or release-log line was refused. `Display` is the text the
/// CLI prints after `verify: ` (§4.4, §11).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SigningError {
    #[error("unknown release key id {0:?}")]
    UnknownKeyId(String),
    #[error("signature does not verify under the pinned release key")]
    BadSignature,
    #[error("manifest expired at {expires_at}")]
    Expired { expires_at: String },
    #[error("{0}")]
    Malformed(String),
}

/// A manifest whose bytes verified under a pinned key.
#[derive(Debug, Clone, PartialEq)]
pub struct VerifiedManifest {
    pub manifest: Manifest,
    /// The pinned key that signed it; empty only for an unsigned v1 manifest,
    /// which is refused now that the overlap release is over.
    pub key_id: String,
    /// Hex sha256 of the exact bytes served — the value the release log names.
    pub manifest_sha256: String,
    /// False only for the retired overlap-release v1 path
    /// (`crate::fetch_manifest`); [`verify_manifest`] never returns false here.
    /// A false verdict never installs (`policy::evaluate_release`).
    pub signature_ok: bool,
}

/// Verify `sig_b64` (raw Ed25519, base64) over the exact `bytes` of a v2
/// manifest under [`PINNED_RELEASE_KEYS`], then check the validity window
/// against the wall clock.
pub fn verify_manifest(bytes: &[u8], sig_b64: &str) -> Result<VerifiedManifest, SigningError> {
    verify_manifest_at(bytes, sig_b64, chrono::Utc::now())
}

/// [`verify_manifest`] with an explicit clock (tests pin `now`).
pub fn verify_manifest_at(
    bytes: &[u8],
    sig_b64: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<VerifiedManifest, SigningError> {
    verify_manifest_with_keys(bytes, sig_b64, now, PINNED_RELEASE_KEYS)
}

/// The verifier core, generic over the trusted key set so the rotation overlap
/// (two live keys) is testable with in-test keys.
pub fn verify_manifest_with_keys(
    bytes: &[u8],
    sig_b64: &str,
    now: chrono::DateTime<chrono::Utc>,
    keys: &[PinnedKey],
) -> Result<VerifiedManifest, SigningError> {
    let manifest: Manifest = serde_json::from_slice(bytes)
        .map_err(|err| SigningError::Malformed(format!("manifest is not valid JSON: {err}")))?;
    if manifest.schema != MANIFEST_SCHEMA_V2 {
        return Err(SigningError::Malformed(format!(
            "manifest schema {:?} is not {MANIFEST_SCHEMA_V2:?}",
            manifest.schema
        )));
    }
    if manifest.version.trim().is_empty() {
        return Err(SigningError::Malformed(
            "manifest has an empty version".into(),
        ));
    }
    let key = keys
        .iter()
        .find(|key| key.key_id == manifest.key_id)
        .ok_or_else(|| SigningError::UnknownKeyId(manifest.key_id.clone()))?;
    verify_raw(&key.public_key, bytes, sig_b64)?;

    // The validity window is checked only after the signature holds: a forged
    // manifest must not be able to steer the error text.
    let published_at = parse_timestamp("published_at", &manifest.published_at)?;
    let expires_at = parse_timestamp("expires_at", &manifest.expires_at)?;
    if expires_at > published_at + MAX_VALIDITY {
        return Err(SigningError::Malformed(format!(
            "expires_at {} is more than 30 days after published_at {}",
            manifest.expires_at, manifest.published_at
        )));
    }
    if now > expires_at {
        return Err(SigningError::Expired {
            expires_at: manifest.expires_at.clone(),
        });
    }
    Ok(VerifiedManifest {
        key_id: key.key_id.to_string(),
        manifest_sha256: hex::encode(Sha256::digest(bytes)),
        signature_ok: true,
        manifest,
    })
}

/// Raw Ed25519 verification of a base64 signature under one pinned key.
/// Shared with the release log, whose lines carry no `key_id`.
pub(crate) fn verify_raw(
    public_key: &[u8; 32],
    message: &[u8],
    sig_b64: &str,
) -> Result<(), SigningError> {
    let sig = base64::engine::general_purpose::STANDARD
        .decode(sig_b64.trim())
        .map_err(|err| SigningError::Malformed(format!("signature is not base64: {err}")))?;
    let sig = Signature::from_slice(&sig)
        .map_err(|_| SigningError::Malformed("signature is not 64 bytes".into()))?;
    let key = VerifyingKey::from_bytes(public_key)
        .map_err(|_| SigningError::Malformed("pinned public key is not a valid point".into()))?;
    key.verify_strict(message, &sig)
        .map_err(|_| SigningError::BadSignature)
}

fn parse_timestamp(
    field: &str,
    value: &str,
) -> Result<chrono::DateTime<chrono::Utc>, SigningError> {
    chrono::DateTime::parse_from_rfc3339(value)
        .map(|ts| ts.with_timezone(&chrono::Utc))
        .map_err(|err| SigningError::Malformed(format!("{field} {value:?} is not RFC 3339: {err}")))
}

#[cfg(test)]
pub(crate) mod test_support {
    //! Signing helpers shared by the update crate's tests. Keys are generated
    //! per test (never written to the repo); the pinned development key's
    //! private half is read from `COS_RELEASE_DEV_KEY` only when present.

    use base64::Engine as _;
    use ed25519_dalek::{Signer as _, SigningKey};

    use super::{PinnedKey, key_id};

    pub fn fresh_key() -> SigningKey {
        SigningKey::generate(&mut rand::rngs::OsRng)
    }

    /// Pin an in-test key; the id string is leaked because `PinnedKey` holds a
    /// `&'static str` (a handful of bytes per test run).
    pub fn pin(key: &SigningKey) -> PinnedKey {
        let public_key = key.verifying_key().to_bytes();
        PinnedKey {
            key_id: Box::leak(key_id(&public_key).into_boxed_str()),
            public_key,
        }
    }

    pub fn sign_b64(key: &SigningKey, message: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(key.sign(message).to_bytes())
    }

    /// The pinned development key's private half, when the environment names
    /// its PKCS#8 PEM file (`COS_RELEASE_DEV_KEY`). Absent → the caller skips.
    pub fn dev_signing_key() -> Option<SigningKey> {
        let path = std::env::var_os("COS_RELEASE_DEV_KEY")?;
        let pem = std::fs::read_to_string(path).ok()?;
        let der: Vec<u8> = pem
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .map(|line| {
                base64::engine::general_purpose::STANDARD
                    .decode(line.trim())
                    .expect("dev key PEM body is base64")
            })
            .collect::<Vec<_>>()
            .concat();
        // PKCS#8 v1 Ed25519: the 32-byte seed is the trailing OCTET STRING.
        let seed: [u8; 32] = der[der.len() - 32..].try_into().ok()?;
        let key = SigningKey::from_bytes(&seed);
        assert_eq!(
            key_id(&key.verifying_key().to_bytes()),
            "789aeac8",
            "COS_RELEASE_DEV_KEY is not the pinned development key"
        );
        Some(key)
    }

    /// A v2 manifest body published `now`, valid for 30 days, naming `key_id`.
    pub fn manifest_json(
        version: &str,
        channel: &str,
        key_id: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Vec<u8> {
        manifest_json_with(
            version,
            channel,
            key_id,
            now,
            now + chrono::TimeDelta::days(30),
        )
    }

    pub fn manifest_json_with(
        version: &str,
        channel: &str,
        key_id: &str,
        published_at: chrono::DateTime<chrono::Utc>,
        expires_at: chrono::DateTime<chrono::Utc>,
    ) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema": super::MANIFEST_SCHEMA_V2,
            "version": version,
            "channel": channel,
            "published_at": published_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "expires_at": expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "required_version_min": "0.2.0",
            "key_id": key_id,
            "files": {
                format!("company-os-desktop-{version}-linux-x86_64.tar.gz"): {"sha256": "00", "size": 1}
            }
        }))
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;

    const FIXTURE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/release");

    fn fixture(name: &str) -> Vec<u8> {
        std::fs::read(format!("{FIXTURE_DIR}/{name}"))
            .unwrap_or_else(|err| panic!("fixture {name}: {err}"))
    }

    /// A clock inside the fixture's validity window, derived from the fixture
    /// so regenerating it never breaks these tests.
    fn fixture_clock(bytes: &[u8]) -> chrono::DateTime<chrono::Utc> {
        let manifest: Manifest = serde_json::from_slice(bytes).unwrap();
        chrono::DateTime::parse_from_rfc3339(&manifest.published_at)
            .unwrap()
            .with_timezone(&chrono::Utc)
            + chrono::TimeDelta::days(1)
    }

    #[test]
    fn key_id_is_first_8_hex_of_sha256() {
        let dev = &PINNED_RELEASE_KEYS[0];
        assert_eq!(
            key_id(&dev.public_key),
            dev.key_id,
            "pinned dev key id must match its bytes"
        );
        assert_eq!(key_id(&dev.public_key).len(), 8);
        for key in PINNED_RELEASE_KEYS {
            assert_eq!(
                key_id(&key.public_key),
                key.key_id,
                "every pinned key id matches its bytes"
            );
        }
    }

    #[test]
    fn fixture_signed_by_dev_key_passes() {
        let bytes = fixture("manifest.json");
        let sig = String::from_utf8(fixture("manifest.json.sig")).unwrap();
        let verified =
            verify_manifest_at(&bytes, &sig, fixture_clock(&bytes)).expect("fixture verifies");
        assert_eq!(verified.key_id, "789aeac8");
        assert!(verified.signature_ok);
        assert_eq!(verified.manifest.schema, MANIFEST_SCHEMA_V2);
        assert_eq!(
            verified.manifest_sha256,
            hex::encode(Sha256::digest(&bytes))
        );
        assert!(
            !verified.manifest.files.is_empty(),
            "fixture carries file metadata"
        );
    }

    #[test]
    fn bit_flipped_signature_fails() {
        let bytes = fixture("manifest.json");
        let sig = String::from_utf8(fixture("manifest.json.sig")).unwrap();
        let mut raw = base64::engine::general_purpose::STANDARD
            .decode(sig.trim())
            .unwrap();
        raw[10] ^= 0x01;
        let flipped = base64::engine::general_purpose::STANDARD.encode(raw);
        assert_eq!(
            verify_manifest_at(&bytes, &flipped, fixture_clock(&bytes)),
            Err(SigningError::BadSignature)
        );
        assert!(matches!(
            verify_manifest_at(&bytes, "not base64!", fixture_clock(&bytes)),
            Err(SigningError::Malformed(_))
        ));
    }

    #[test]
    fn channel_or_version_edit_breaks_signature() {
        let bytes = fixture("manifest.json");
        let sig = String::from_utf8(fixture("manifest.json.sig")).unwrap();
        let now = fixture_clock(&bytes);
        let text = String::from_utf8(bytes.clone()).unwrap();
        let mut manifest: Manifest = serde_json::from_slice(&bytes).unwrap();
        let other_channel = text.replacen(&format!("\"{}\"", manifest.channel), "\"beta\"", 1);
        assert_ne!(other_channel, text, "edit must change the bytes");
        assert_eq!(
            verify_manifest_at(other_channel.as_bytes(), &sig, now),
            Err(SigningError::BadSignature),
            "a re-channelled manifest must not verify"
        );
        let bumped = text.replacen(&format!("\"{}\"", manifest.version), "\"9.9.9\"", 1);
        assert_ne!(bumped, text, "edit must change the bytes");
        assert_eq!(
            verify_manifest_at(bumped.as_bytes(), &sig, now),
            Err(SigningError::BadSignature),
            "a re-versioned manifest must not verify"
        );
        // Re-serialising with a different key id is likewise a fresh, unsigned body.
        manifest.key_id = "deadbeef".into();
        let unknown = serde_json::to_vec(&manifest).unwrap();
        assert_eq!(
            verify_manifest_at(&unknown, &sig, now),
            Err(SigningError::UnknownKeyId("deadbeef".into()))
        );
    }

    #[test]
    fn expired_manifest_fails() {
        let bytes = fixture("manifest.json");
        let sig = String::from_utf8(fixture("manifest.json.sig")).unwrap();
        let manifest: Manifest = serde_json::from_slice(&bytes).unwrap();
        let after = chrono::DateTime::parse_from_rfc3339(&manifest.expires_at)
            .unwrap()
            .with_timezone(&chrono::Utc)
            + chrono::TimeDelta::seconds(1);
        assert_eq!(
            verify_manifest_at(&bytes, &sig, after),
            Err(SigningError::Expired {
                expires_at: manifest.expires_at.clone()
            })
        );
    }

    #[test]
    fn validity_window_is_capped_at_30_days() {
        let key = fresh_key();
        let pinned = pin(&key);
        let now = chrono::Utc::now();
        let body = manifest_json_with(
            "0.3.0",
            "stable",
            pinned.key_id,
            now,
            now + chrono::TimeDelta::days(31),
        );
        let sig = sign_b64(&key, &body);
        assert!(
            matches!(verify_manifest_with_keys(&body, &sig, now, &[pinned]), Err(SigningError::Malformed(msg)) if msg.contains("30 days")),
            "a 31-day manifest must be refused even with a good signature"
        );
    }

    #[test]
    fn both_pinned_keys_accepted_during_rotation() {
        let (a, b) = (fresh_key(), fresh_key());
        let keys = [pin(&a), pin(&b)];
        let now = chrono::Utc::now();
        for (signer, pinned) in [(&a, &keys[0]), (&b, &keys[1])] {
            let body = manifest_json("0.3.0", "stable", pinned.key_id, now);
            let sig = sign_b64(signer, &body);
            let verified = verify_manifest_with_keys(&body, &sig, now, &keys)
                .unwrap_or_else(|err| panic!("key {} must be accepted: {err}", pinned.key_id));
            assert_eq!(verified.key_id, pinned.key_id);
        }
        // A body naming key A but signed by key B is a bad signature, not a
        // key lookup miss: `key_id` selects the key, it never widens trust.
        let body = manifest_json("0.3.0", "stable", keys[0].key_id, now);
        let sig = sign_b64(&b, &body);
        assert_eq!(
            verify_manifest_with_keys(&body, &sig, now, &keys),
            Err(SigningError::BadSignature)
        );
        // A key outside the pinned set is refused by id before any crypto runs.
        let stranger = fresh_key();
        let stranger_id = key_id(&stranger.verifying_key().to_bytes());
        let body = manifest_json("0.3.0", "stable", &stranger_id, now);
        let sig = sign_b64(&stranger, &body);
        assert_eq!(
            verify_manifest_with_keys(&body, &sig, now, &keys),
            Err(SigningError::UnknownKeyId(stranger_id))
        );
    }

    #[test]
    fn v1_manifest_is_malformed_for_the_strict_verifier() {
        let key = fresh_key();
        let pinned = pin(&key);
        let body = br#"{"version":"0.2.1","files":{}}"#;
        let sig = sign_b64(&key, body);
        assert!(matches!(
            verify_manifest_with_keys(body, &sig, chrono::Utc::now(), &[pinned]),
            Err(SigningError::Malformed(msg)) if msg.contains("schema")
        ));
    }

    /// Live-clock path with the real pinned development key. Skips (and says
    /// so) when the private half is not available to this process.
    #[test]
    fn dev_key_signs_a_manifest_the_live_verifier_accepts() {
        let Some(key) = dev_signing_key() else {
            eprintln!("skipped: COS_RELEASE_DEV_KEY not set");
            return;
        };
        let body = manifest_json("0.3.0", "stable", "789aeac8", chrono::Utc::now());
        let sig = sign_b64(&key, &body);
        let verified =
            verify_manifest(&body, &sig).expect("dev-key manifest verifies under the live clock");
        assert_eq!(verified.key_id, "789aeac8");
    }
}
