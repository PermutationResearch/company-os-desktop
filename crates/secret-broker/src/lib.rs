//! secret-broker — the desktop's only path to a secret value
//! (docs/management-plane-contract.md §7.3).
//!
//! A secret crosses exactly two boundaries: into a child's environment at
//! spawn (`SecretBroker::inject`) or into a closure (`with_secret`). Nothing
//! here hands back a value that could be logged, serialized, cloned into a
//! transcript or sent over the loopback RPC — `SecretHandle` deliberately
//! implements none of `Debug`, `Clone` or `Serialize`, and the broker trait
//! never returns one.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub mod file;
#[cfg(target_os = "macos")]
pub mod keychain_macos;

pub use file::FileBroker;
#[cfg(target_os = "macos")]
pub use keychain_macos::MacKeychainBroker;

/// Keychain service / secret namespace shared with the bundle id and the
/// launchd label (§1.1) so `uninstall --purge` can find every item.
pub const SERVICE: &str = "com.hsmii.companyos.desktop";

/// Where a secret lives. `CompanySecretRef` is a server-side reference only:
/// the desktop never resolves it (route PROPOSED, §14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretBackend {
    OsKeychain,
    ProtectedFile,
    CompanySecretRef,
}

impl SecretBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OsKeychain => "os_keychain",
            Self::ProtectedFile => "protected_file",
            Self::CompanySecretRef => "company_secret_ref",
        }
    }
}

impl std::fmt::Display for SecretBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Non-secret locator for a secret. Safe to persist (`enrollment.json`,
/// `adapter.json` `env_secret_refs`) and to show in doctor output.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SecretRef {
    pub backend: SecretBackend,
    pub service: String,
    pub account: String,
}

impl SecretRef {
    /// A ref under the desktop's own service (`SERVICE`).
    pub fn new(backend: SecretBackend, account: impl Into<String>) -> Self {
        Self {
            backend,
            service: SERVICE.to_owned(),
            account: account.into(),
        }
    }
}

/// An in-memory secret. Zeroized on drop; intentionally neither `Debug`,
/// `Clone` nor `Serialize` so it cannot leak through formatting, duplication
/// or a JSON envelope (see the `compile_fail` doctests on `SecretBrokerExt`).
pub struct SecretHandle(Zeroizing<Vec<u8>>);

impl SecretHandle {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(Zeroizing::new(bytes))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The raw bytes, for backend implementations that must persist them.
    /// Named after `secrecy::ExposeSecret` so the call site reads as a
    /// deliberate act in review.
    pub fn expose_secret(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for SecretHandle {
    fn from(bytes: Vec<u8>) -> Self {
        Self::new(bytes)
    }
}

impl From<String> for SecretHandle {
    fn from(text: String) -> Self {
        Self::new(text.into_bytes())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    #[error("secret not present")]
    Missing,
    #[error("secret backend: {0}")]
    Backend(String),
    #[error("secret access denied: {0}")]
    Permission(String),
}

/// Object-safe broker surface. `with_secret_erased` is the vtable entry
/// behind `SecretBrokerExt::with_secret<T>`; a generic method would make
/// `Box<dyn SecretBroker>` (what `default_broker` returns) impossible.
#[async_trait]
pub trait SecretBroker: Send + Sync {
    async fn put(&self, r: &SecretRef, value: SecretHandle) -> Result<(), SecretError>;

    /// Existence only — the one answer doctor and the UI may see.
    async fn present(&self, r: &SecretRef) -> Result<bool, SecretError>;

    /// Runs `f` over the secret bytes and discards them. Prefer
    /// `SecretBrokerExt::with_secret`, which returns the closure's value.
    async fn with_secret_erased<'a>(
        &'a self,
        r: &'a SecretRef,
        f: Box<dyn for<'b> FnOnce(&'b [u8]) + Send + 'a>,
    ) -> Result<(), SecretError>;

    /// Sets `env_name` on `cmd` for the child that will be spawned from it.
    /// The value exists in the parent only inside the `Command`'s env map;
    /// it never touches the parent's own environment, argv or logs.
    async fn inject(
        &self,
        r: &SecretRef,
        cmd: &mut tokio::process::Command,
        env_name: &str,
    ) -> Result<(), SecretError>;

    /// Idempotent: deleting an absent secret is `Ok(())` so `unenroll` and
    /// `uninstall --purge` can be re-run after a partial failure.
    async fn delete(&self, r: &SecretRef) -> Result<(), SecretError>;
}

/// The typed `with_secret<T>` from §7.3, available on every broker including
/// `dyn SecretBroker`.
///
/// The closure borrows the bytes for the duration of the call only. A value
/// computed inside the closure comes back:
///
/// ```
/// use secret_broker::{SecretBroker, SecretBrokerExt, SecretHandle, SecretRef};
/// async fn length(b: &dyn SecretBroker, r: &SecretRef) -> usize {
///     b.with_secret(r, Box::new(|bytes: &[u8]| bytes.len())).await.unwrap()
/// }
/// let _handle = SecretHandle::new(vec![1]);
/// ```
///
/// but a closure that tries to return the slice itself does not compile
/// (the control above proves the imports are right, so the failure below is
/// the borrow, not a typo):
///
/// ```compile_fail
/// use secret_broker::{SecretBroker, SecretBrokerExt, SecretRef};
/// async fn leak(b: &dyn SecretBroker, r: &SecretRef) -> &'static [u8] {
///     b.with_secret(r, Box::new(|bytes: &[u8]| bytes)).await.unwrap()
/// }
/// ```
///
/// Nor can a `SecretHandle` be cloned, formatted or serialized:
///
/// ```compile_fail
/// let h = secret_broker::SecretHandle::new(vec![1]);
/// let _copy = h.clone();
/// ```
/// ```compile_fail
/// let h = secret_broker::SecretHandle::new(vec![1]);
/// let _text = format!("{:?}", h);
/// ```
/// ```compile_fail
/// fn needs_serialize<T: serde::Serialize>(_: &T) {}
/// let h = secret_broker::SecretHandle::new(vec![1]);
/// needs_serialize(&h);
/// ```
pub trait SecretBrokerExt: SecretBroker {
    fn with_secret<'a, T: Send + 'a>(
        &'a self,
        r: &'a SecretRef,
        f: Box<dyn FnOnce(&[u8]) -> T + Send + 'a>,
    ) -> Pin<Box<dyn Future<Output = Result<T, SecretError>> + Send + 'a>>;
}

impl<B: SecretBroker + ?Sized> SecretBrokerExt for B {
    fn with_secret<'a, T: Send + 'a>(
        &'a self,
        r: &'a SecretRef,
        f: Box<dyn FnOnce(&[u8]) -> T + Send + 'a>,
    ) -> Pin<Box<dyn Future<Output = Result<T, SecretError>> + Send + 'a>> {
        Box::pin(async move {
            let mut slot: Option<T> = None;
            self.with_secret_erased(r, Box::new(|bytes| slot = Some(f(bytes))))
                .await?;
            slot.ok_or_else(|| {
                SecretError::Backend(
                    "with_secret: backend returned without invoking the closure".to_owned(),
                )
            })
        })
    }
}

/// The backend `default_broker` will serve on this host, so callers can build
/// matching `SecretRef`s without probing the broker.
pub fn default_backend() -> SecretBackend {
    #[cfg(target_os = "macos")]
    if keychain_macos::security_on_path() {
        return SecretBackend::OsKeychain;
    }
    SecretBackend::ProtectedFile
}

/// Keychain on macOS when `security` is on `PATH`, else the 0600 file store
/// under `device_root/secrets` (doctor reports the latter as
/// `warn: file-backed secret store`).
pub fn default_broker(device_root: &Path) -> Box<dyn SecretBroker> {
    match default_backend() {
        #[cfg(target_os = "macos")]
        SecretBackend::OsKeychain => Box::new(MacKeychainBroker::new()),
        _ => {
            tracing::debug!(root = %device_root.display(), "secret broker: protected-file backend");
            Box::new(FileBroker::new(device_root))
        }
    }
}

/// The exact contract error for a ref the desktop cannot resolve locally.
pub(crate) fn company_secret_ref_unsupported() -> SecretError {
    SecretError::Backend("company secret refs resolve server-side (PROPOSED)".to_owned())
}

/// A broker serves refs of its own backend only; a keychain ref must not
/// silently land in a 0600 file (doctor would then report the wrong store).
pub(crate) fn check_ref(r: &SecretRef, served: SecretBackend) -> Result<(), SecretError> {
    if r.backend == SecretBackend::CompanySecretRef {
        return Err(company_secret_ref_unsupported());
    }
    if r.backend != served {
        return Err(SecretError::Backend(format!(
            "secret ref backend `{}` is not served by the {} broker",
            r.backend, served
        )));
    }
    validate_service(&r.service)?;
    validate_account(&r.account)
}

/// Accounts are path segments (`provider/<slug>`) and `security` arguments:
/// lowercase, no leading dot per segment, so `..`, absolute paths and shell
/// metacharacters are impossible by construction.
pub(crate) fn validate_account(account: &str) -> Result<(), SecretError> {
    let invalid =
        |why: &str| SecretError::Backend(format!("invalid secret account {account:?}: {why}"));
    if account.is_empty() || account.len() > 128 {
        return Err(invalid("must be 1..=128 bytes"));
    }
    let segments: Vec<&str> = account.split('/').collect();
    if segments.len() > 3 {
        return Err(invalid("at most three `/` segments"));
    }
    for segment in segments {
        let mut chars = segment.chars();
        let leading_ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        let rest_ok = chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
        if !(leading_ok && rest_ok) {
            return Err(invalid("segments match ^[a-z0-9][a-z0-9._-]*$"));
        }
    }
    Ok(())
}

pub(crate) fn validate_service(service: &str) -> Result<(), SecretError> {
    let ok = !service.is_empty()
        && service.len() <= 128
        && service
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
    if ok {
        Ok(())
    } else {
        Err(SecretError::Backend(format!(
            "invalid secret service {service:?}: expected ^[A-Za-z0-9.-]{{1,128}}$"
        )))
    }
}

/// Shared tail of every `inject`: the bytes go into the `Command`'s private
/// env map and nowhere else.
pub(crate) fn inject_bytes(
    cmd: &mut tokio::process::Command,
    env_name: &str,
    bytes: &[u8],
) -> Result<(), SecretError> {
    if env_name.is_empty() || env_name.contains('=') || env_name.contains('\0') {
        return Err(SecretError::Backend(format!(
            "inject: invalid environment variable name {env_name:?}"
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        cmd.env(env_name, std::ffi::OsStr::from_bytes(bytes));
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let text = std::str::from_utf8(bytes).map_err(|_| {
            SecretError::Backend("inject: secret is not UTF-8 on a non-unix host".to_owned())
        })?;
        cmd.env(env_name, text);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::marker::PhantomData;

    // Autoref specialization: `probe()` on `&Wrap<T>` resolves to the
    // `T: Trait` impl when it exists and falls through to the `&Wrap<T>`
    // impl otherwise, turning "does T implement X" into a runtime bool
    // without unstable features.
    struct Wrap<T>(PhantomData<T>);
    trait ViaClone {
        fn probe_clone(&self) -> bool {
            true
        }
    }
    impl<T: Clone> ViaClone for Wrap<T> {}
    trait NoClone {
        fn probe_clone(&self) -> bool {
            false
        }
    }
    impl<T> NoClone for &Wrap<T> {}
    trait ViaDebug {
        fn probe_debug(&self) -> bool {
            true
        }
    }
    impl<T: std::fmt::Debug> ViaDebug for Wrap<T> {}
    trait NoDebug {
        fn probe_debug(&self) -> bool {
            false
        }
    }
    impl<T> NoDebug for &Wrap<T> {}
    trait ViaSerialize {
        fn probe_serialize(&self) -> bool {
            true
        }
    }
    impl<T: Serialize> ViaSerialize for Wrap<T> {}
    trait NoSerialize {
        fn probe_serialize(&self) -> bool {
            false
        }
    }
    impl<T> NoSerialize for &Wrap<T> {}

    // Macros, not generic fns: the probe must resolve at a concrete type,
    // otherwise an unbounded `T` can never prove the impl and always falls
    // through to the negative answer.
    macro_rules! is_clone {
        ($t:ty) => {
            (&Wrap::<$t>(PhantomData)).probe_clone()
        };
    }
    macro_rules! is_debug {
        ($t:ty) => {
            (&Wrap::<$t>(PhantomData)).probe_debug()
        };
    }
    macro_rules! is_serialize {
        ($t:ty) => {
            (&Wrap::<$t>(PhantomData)).probe_serialize()
        };
    }

    #[test]
    fn secret_handle_has_no_clone_debug_serialize() {
        assert!(is_clone!(Vec<u8>), "probe must detect Clone on Vec");
        assert!(is_debug!(Vec<u8>), "probe must detect Debug on Vec");
        assert!(is_serialize!(Vec<u8>), "probe must detect Serialize on Vec");
        assert!(!is_clone!(SecretHandle), "SecretHandle must not be Clone");
        assert!(!is_debug!(SecretHandle), "SecretHandle must not be Debug");
        assert!(
            !is_serialize!(SecretHandle),
            "SecretHandle must not be Serialize"
        );
    }

    /// The type-level half lives in the `compile_fail` doctests on
    /// `SecretBrokerExt`; this pins the runtime half: the closure's value
    /// comes back, the bytes do not.
    #[tokio::test]
    async fn with_secret_never_returns_by_value() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker: Box<dyn SecretBroker> = Box::new(FileBroker::new(dir.path()));
        let r = SecretRef::new(SecretBackend::ProtectedFile, "device-credential");
        broker
            .put(&r, SecretHandle::from("hunter2".to_owned()))
            .await
            .expect("put");
        let len = broker
            .with_secret(&r, Box::new(|bytes: &[u8]| bytes.len()))
            .await
            .expect("with_secret");
        assert_eq!(len, 7, "closure result is returned");
        let owned = broker
            .with_secret(&r, Box::new(|bytes: &[u8]| bytes.to_vec()))
            .await
            .expect("with_secret");
        assert_eq!(
            owned, b"hunter2",
            "an explicit copy inside the closure is the caller's choice"
        );
    }

    #[tokio::test]
    async fn with_secret_on_missing_is_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = FileBroker::new(dir.path());
        let r = SecretRef::new(SecretBackend::ProtectedFile, "admin-bearer");
        let err = broker
            .with_secret(&r, Box::new(|_: &[u8]| ()))
            .await
            .expect_err("missing secret must error");
        assert_eq!(err, SecretError::Missing);
    }

    #[tokio::test]
    async fn company_secret_ref_is_server_side_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = default_broker(dir.path());
        let r = SecretRef::new(SecretBackend::CompanySecretRef, "provider/openai");
        let expected =
            SecretError::Backend("company secret refs resolve server-side (PROPOSED)".to_owned());
        assert_eq!(broker.present(&r).await.expect_err("present"), expected);
        assert_eq!(
            broker
                .put(&r, SecretHandle::new(vec![1]))
                .await
                .expect_err("put"),
            expected
        );
        assert_eq!(broker.delete(&r).await.expect_err("delete"), expected);
        assert_eq!(
            broker
                .with_secret(&r, Box::new(|_: &[u8]| ()))
                .await
                .expect_err("with_secret"),
            expected
        );
        let mut cmd = tokio::process::Command::new("true");
        assert_eq!(
            broker.inject(&r, &mut cmd, "X").await.expect_err("inject"),
            expected
        );
    }

    #[tokio::test]
    async fn mismatched_backend_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = FileBroker::new(dir.path());
        let r = SecretRef::new(SecretBackend::OsKeychain, "device-keypair");
        let err = broker
            .present(&r)
            .await
            .expect_err("keychain ref on file broker");
        assert!(
            matches!(&err, SecretError::Backend(m) if m.contains("os_keychain") && m.contains("protected_file")),
            "error names both backends: {err}"
        );
        assert!(
            !dir.path().join("secrets").exists(),
            "nothing is created for a refused ref"
        );
    }

    #[test]
    fn account_validation_rejects_traversal_and_metacharacters() {
        for good in [
            "device-credential",
            "device-keypair",
            "policy-seal-key",
            "admin-bearer",
            "provider/openai",
            "provider/claude-code",
        ] {
            assert_eq!(
                validate_account(good),
                Ok(()),
                "{good} is a contract account"
            );
        }
        for bad in [
            "",
            "../x",
            "provider/../x",
            "/abs",
            "a//b",
            ".hidden",
            "Upper",
            "a b",
            "a;b",
            "a/b/c/d",
            "-w",
        ] {
            assert!(validate_account(bad).is_err(), "{bad:?} must be refused");
        }
        assert!(validate_service("com.hsmii.companyos.desktop").is_ok());
        assert!(validate_service("svc with space").is_err());
        assert!(validate_service("").is_err());
    }

    #[test]
    fn secret_ref_serializes_without_the_value_and_round_trips() {
        let r = SecretRef::new(SecretBackend::ProtectedFile, "provider/openai");
        let json = serde_json::to_string(&r).expect("serialize");
        assert_eq!(
            json,
            r#"{"backend":"protected_file","service":"com.hsmii.companyos.desktop","account":"provider/openai"}"#
        );
        let back: SecretRef = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, r);
    }

    #[test]
    fn default_backend_matches_default_broker_choice() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = default_broker(dir.path());
        let r = SecretRef::new(default_backend(), "device-credential");
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        // Whatever backend was chosen, a ref built from `default_backend()`
        // is one the broker serves: the only acceptable outcome is a plain
        // presence answer, never a backend-mismatch refusal.
        match rt.block_on(broker.present(&r)) {
            Ok(_) => {}
            Err(SecretError::Backend(m)) if m.contains("is not served by") => {
                panic!("default_backend disagrees with default_broker: {m}")
            }
            // A Keychain that times out or refuses is an environment
            // condition, not a mismatch.
            Err(_) => {}
        }
    }
}
