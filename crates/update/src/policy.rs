//! Update policy (contract §4.3): which channel a device follows, pins,
//! the required-version floor, and the pure decision that turns a fetched
//! release into an [`UpdateStatus`] plus an apply verdict. Nothing here does
//! I/O; the network and the release-log fetch live in the crate root.

use serde::{Deserialize, Serialize};

use crate::release_log::{ReleaseLog, check_not_rollback};
use crate::signing::VerifiedManifest;
use crate::{UpdateStatus, now_ms, version_newer};

/// Which release stream a device follows. `Manual` never polls or auto-applies;
/// an explicit `update` reads the stable directory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
    Manual,
}

impl UpdateChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Beta => "beta",
            Self::Manual => "manual",
        }
    }

    /// `releases/<dir>/manifest.json`; `manual` has no directory of its own.
    pub(crate) fn release_dir(self) -> &'static str {
        match self {
            Self::Beta => "beta",
            Self::Stable | Self::Manual => "stable",
        }
    }
}

impl std::fmt::Display for UpdateChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for UpdateChannel {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stable" => Ok(Self::Stable),
            "beta" => Ok(Self::Beta),
            "manual" => Ok(Self::Manual),
            other => Err(format!(
                "unknown update channel {other:?} (stable|beta|manual)"
            )),
        }
    }
}

/// The effective update policy — `policy/local.json` narrowed by the device
/// policy (§10.2); the engine publishes it over a watch channel.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePolicy {
    #[serde(default)]
    pub channel: UpdateChannel,
    /// Stage nothing but this version (`releases/manifests/<ver>.json`).
    #[serde(default)]
    pub pinned_version: Option<String>,
    /// Installs older than this are applied even when `auto_apply` is off.
    #[serde(default)]
    pub required_version_min: Option<String>,
    #[serde(default)]
    pub auto_apply: bool,
}

impl UpdatePolicy {
    pub(crate) fn pin(&self) -> Option<&str> {
        self.pinned_version
            .as_deref()
            .map(str::trim)
            .filter(|pin| !pin.is_empty())
    }
}

/// Text for `UpdateStatus::policy_blocks_apply` when the pin names a version
/// the release log never published (§4.3).
pub const PIN_NOT_IN_LOG: &str = "pinned version not in release log";

/// What applying `policy` to a fetched release means for this device. Pure:
/// the network and the clock stay outside.
#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseDecision {
    pub status: UpdateStatus,
    /// Stage + apply `status.latest_version` on this device now (quiescence
    /// still gates). False whenever `status.policy_blocks_apply` or
    /// `status.error` is set, when nothing newer exists, when the channel is
    /// manual, and when neither `auto_apply` nor `required_version_min` asks.
    pub apply: bool,
    /// `apply` was forced by `required_version_min`, not by `auto_apply`.
    pub forced: bool,
}

/// Decide whether `release` may be staged and applied on an install running
/// `current` under `policy`. `log` is the verified release log (required for
/// a signed release; an unsigned overlap manifest has none) and `seen_head`
/// the persisted anti-rollback head.
pub fn evaluate_release(
    current: &str,
    policy: &UpdatePolicy,
    release: &VerifiedManifest,
    log: Option<&ReleaseLog>,
    seen_head: Option<&str>,
) -> ReleaseDecision {
    let manifest = &release.manifest;
    let mut status = UpdateStatus {
        current_version: current.to_string(),
        latest_version: Some(manifest.version.clone()),
        update_available: version_newer(&manifest.version, current),
        checked_at: Some(now_ms()),
        error: None,
        channel: policy.channel.as_str().to_string(),
        pinned_version: policy.pin().map(str::to_string),
        signature_ok: release.signature_ok,
        key_id: release.signature_ok.then(|| release.key_id.clone()),
        policy_blocks_apply: None,
    };
    let refuse = |status: UpdateStatus| ReleaseDecision {
        status,
        apply: false,
        forced: false,
    };

    // A signed release is only as trustworthy as the log that lists it: no
    // log, no apply. Unsigned overlap manifests never had one.
    if release.signature_ok {
        let Some(log) = log else {
            status.error =
                Some("release log unavailable; refusing a signed manifest without it".into());
            status.update_available = false;
            return refuse(status);
        };
        if let Some(pin) = policy.pin()
            && log.find_version(pin).is_none()
        {
            status.policy_blocks_apply = Some(PIN_NOT_IN_LOG.into());
            return refuse(status);
        }
        if let Err(err) = check_not_rollback(log, seen_head, &manifest.version) {
            status.error = Some(err.to_string());
            status.update_available = false;
            return refuse(status);
        }
    }
    if let Some(pin) = policy.pin()
        && manifest.version != pin
    {
        status.policy_blocks_apply = Some(format!(
            "pinned to {pin}; {} is not the pinned version",
            manifest.version
        ));
        return refuse(status);
    }
    if !status.update_available {
        return refuse(status);
    }
    // The stricter of the policy floor and the manifest floor wins.
    let floor = [
        policy.required_version_min.as_deref(),
        manifest.required_version_min.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|min| !min.is_empty())
    .fold(None::<&str>, |best, min| match best {
        Some(best) if !version_newer(min, best) => Some(best),
        _ => Some(min),
    });
    // Only a verified manifest may install anything, and only a verified one
    // may force an install through its own `required_version_min`.
    let forced = release.signature_ok
        && floor.is_some_and(|min| {
            version_newer(min, current) && !version_newer(min, &manifest.version)
        });
    let apply = release.signature_ok
        && policy.channel != UpdateChannel::Manual
        && (policy.auto_apply || forced);
    ReleaseDecision {
        status,
        apply,
        forced: apply && forced,
    }
}
