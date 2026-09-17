//! `OsKeychain` backend: generic-password items in the login Keychain under
//! service `com.hsmii.companyos.desktop`, driven through the `security` CLI
//! the same way `crates/engine/src/agent_accounts.rs::keychain` does.
//!
//! Every call is bounded at 15 s: an unanswered Keychain consent dialog
//! blocks `security` indefinitely. Values are stored hex-encoded so binary
//! material (the device keypair, the seal key) survives the text-only
//! `-w` round trip, and the write command is fed to `security -i` on stdin
//! rather than argv so the hex never shows up in `ps` (§1.3 item 5).

use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::AsyncWriteExt;
use zeroize::Zeroizing;

use crate::{
    SecretBackend, SecretBroker, SecretError, SecretHandle, SecretRef, check_ref, inject_bytes,
};

const EXEC_TIMEOUT: Duration = Duration::from_secs(15);
/// `errSecItemNotFound` as `security` reports it on exit.
const EXIT_ITEM_NOT_FOUND: i32 = 44;

pub struct MacKeychainBroker;

impl MacKeychainBroker {
    pub fn new() -> Self {
        Self
    }
}

impl Default for MacKeychainBroker {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `security` resolves on `PATH`; `default_broker` falls back to the
/// file store when it does not (a stripped container, a custom PATH).
pub fn security_on_path() -> bool {
    std::env::var_os("PATH").is_some_and(|path| security_in(&path))
}

fn security_in(path: &std::ffi::OsStr) -> bool {
    std::env::split_paths(path).any(|dir| {
        let candidate = dir.join("security");
        std::fs::metadata(&candidate).is_ok_and(|m| m.is_file())
    })
}

struct Outcome {
    ok: bool,
    code: Option<i32>,
    stdout: Zeroizing<Vec<u8>>,
    stderr: String,
}

impl Outcome {
    fn not_found(&self) -> bool {
        self.code == Some(EXIT_ITEM_NOT_FOUND) || self.stderr.contains("could not be found")
    }

    fn stderr_or(&self, fallback: &str) -> String {
        let trimmed = self.stderr.trim();
        if trimmed.is_empty() {
            fallback.to_owned()
        } else {
            trimmed.to_owned()
        }
    }
}

async fn run(
    mut cmd: tokio::process::Command,
    stdin: Option<Zeroizing<Vec<u8>>>,
) -> Result<Outcome, SecretError> {
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    // A timed-out `security` must not outlive the call: it may be
    // holding a consent dialog open on the user's screen.
    .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|err| SecretError::Backend(format!("security: cannot spawn: {err}")))?;
    if let Some(line) = stdin {
        let mut pipe = child
            .stdin
            .take()
            .ok_or_else(|| SecretError::Backend("security: stdin not captured".to_owned()))?;
        pipe.write_all(&line)
            .await
            .map_err(|err| SecretError::Backend(format!("security: stdin write: {err}")))?;
        drop(pipe);
    }
    match tokio::time::timeout(EXEC_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(out)) => Ok(Outcome {
            ok: out.status.success(),
            code: out.status.code(),
            stdout: Zeroizing::new(out.stdout),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }),
        Ok(Err(err)) => Err(SecretError::Backend(format!("security: {err}"))),
        Err(_) => Err(SecretError::Backend("security timed out".to_owned())),
    }
}

/// Argument-only invocations (`find`, `delete`): no secret is involved.
async fn exec(args: &[&str]) -> Result<Outcome, SecretError> {
    let mut cmd = tokio::process::Command::new("security");
    cmd.args(args);
    run(cmd, None).await
}

impl MacKeychainBroker {
    fn checked(&self, r: &SecretRef) -> Result<(), SecretError> {
        check_ref(r, SecretBackend::OsKeychain)
    }

    /// Existence probe without `-w`: needs no authorization, so a denial on
    /// the value read afterwards is distinguishable from "not present".
    async fn probe(&self, r: &SecretRef) -> Result<bool, SecretError> {
        let out = exec(&["find-generic-password", "-a", &r.account, "-s", &r.service]).await?;
        if out.ok {
            Ok(true)
        } else if out.not_found() {
            Ok(false)
        } else {
            Err(SecretError::Backend(format!(
                "security find-generic-password: {}",
                out.stderr_or("unknown error")
            )))
        }
    }

    async fn read(&self, r: &SecretRef) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        if !self.probe(r).await? {
            return Err(SecretError::Missing);
        }
        let out = exec(&[
            "find-generic-password",
            "-a",
            &r.account,
            "-s",
            &r.service,
            "-w",
        ])
        .await?;
        if !out.ok {
            return Err(SecretError::Permission(format!(
                "macOS Keychain denied access to {} — approve the prompt (choose \u{201c}Always Allow\u{201d}) and retry: {}",
                r.account,
                out.stderr_or("unknown error")
            )));
        }
        let text = Zeroizing::new(String::from_utf8_lossy(&out.stdout).trim().to_owned());
        hex::decode(text.as_bytes())
            .map(Zeroizing::new)
            .map_err(|_| {
                SecretError::Backend(format!(
                    "keychain item {} is not hex-encoded; it was not written by this broker",
                    r.account
                ))
            })
    }
}

#[async_trait]
impl SecretBroker for MacKeychainBroker {
    async fn put(&self, r: &SecretRef, value: SecretHandle) -> Result<(), SecretError> {
        self.checked(r)?;
        // account/service are charset-validated by `check_ref` and hex is
        // [0-9a-f], so the interactive command line needs no quoting.
        let line = Zeroizing::new(
            format!(
                "add-generic-password -U -a {} -s {} -w {}\n",
                r.account,
                r.service,
                hex::encode(value.expose_secret())
            )
            .into_bytes(),
        );
        let mut cmd = tokio::process::Command::new("security");
        cmd.arg("-i");
        let out = run(cmd, Some(line)).await?;
        if out.ok {
            Ok(())
        } else {
            Err(SecretError::Backend(format!(
                "Keychain write failed: {}",
                out.stderr_or("unknown error")
            )))
        }
    }

    async fn present(&self, r: &SecretRef) -> Result<bool, SecretError> {
        self.checked(r)?;
        self.probe(r).await
    }

    async fn with_secret_erased<'a>(
        &'a self,
        r: &'a SecretRef,
        f: Box<dyn for<'b> FnOnce(&'b [u8]) + Send + 'a>,
    ) -> Result<(), SecretError> {
        self.checked(r)?;
        let bytes = self.read(r).await?;
        f(&bytes);
        Ok(())
    }

    async fn inject(
        &self,
        r: &SecretRef,
        cmd: &mut tokio::process::Command,
        env_name: &str,
    ) -> Result<(), SecretError> {
        self.checked(r)?;
        let bytes = self.read(r).await?;
        inject_bytes(cmd, env_name, &bytes)
    }

    async fn delete(&self, r: &SecretRef) -> Result<(), SecretError> {
        self.checked(r)?;
        let out = exec(&[
            "delete-generic-password",
            "-a",
            &r.account,
            "-s",
            &r.service,
        ])
        .await?;
        if out.ok || out.not_found() {
            Ok(())
        } else {
            Err(SecretError::Backend(format!(
                "Keychain delete failed: {}",
                out.stderr_or("unknown error")
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SecretBrokerExt;

    #[test]
    fn security_probe_reflects_path() {
        let empty = tempfile::tempdir().expect("tempdir");
        assert!(
            !security_in(empty.path().as_os_str()),
            "a bare dir has no security binary"
        );
        let with_bin = tempfile::tempdir().expect("tempdir");
        std::fs::write(with_bin.path().join("security"), b"").expect("touch");
        let joined = std::env::join_paths([empty.path(), with_bin.path()]).expect("join");
        assert!(
            security_in(&joined),
            "a later PATH entry holding security is found"
        );
        std::fs::create_dir(empty.path().join("security")).expect("mkdir");
        assert!(
            !security_in(empty.path().as_os_str()),
            "a directory named security is not the binary"
        );
    }

    /// Writes a throwaway item to the login Keychain and removes it. Run
    /// explicitly with `--ignored`; skipped when `security` is absent.
    #[tokio::test]
    #[ignore = "touches the login Keychain; run with --ignored on a macOS host"]
    async fn keychain_roundtrip_with_security_present() {
        if !security_on_path() {
            eprintln!("skip: security not on PATH");
            return;
        }
        let broker = MacKeychainBroker::new();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .subsec_nanos();
        let r = SecretRef::new(
            SecretBackend::OsKeychain,
            format!("test-probe-{}-{nanos}", std::process::id()),
        );
        assert!(
            !broker.present(&r).await.expect("present"),
            "fresh account is absent"
        );
        assert_eq!(
            broker.with_secret(&r, Box::new(|_: &[u8]| ())).await,
            Err(SecretError::Missing)
        );
        let secret = vec![0x00, 0xff, 0x41, 0x0a, 0x20];
        broker
            .put(&r, SecretHandle::new(secret.clone()))
            .await
            .expect("put");
        assert!(
            broker.present(&r).await.expect("present"),
            "put makes it present"
        );
        let seen = broker
            .with_secret(&r, Box::new(|b: &[u8]| b.to_vec()))
            .await
            .expect("with_secret");
        assert_eq!(seen, secret, "binary bytes round-trip through hex");
        broker
            .put(&r, SecretHandle::new(b"v2".to_vec()))
            .await
            .expect("update in place");
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c").arg("printf %s \"$SECRET_BROKER_KC_TEST\"");
        broker
            .inject(&r, &mut cmd, "SECRET_BROKER_KC_TEST")
            .await
            .expect("inject");
        let out = cmd.output().await.expect("spawn");
        assert_eq!(out.stdout, b"v2", "child sees the updated value");
        broker.delete(&r).await.expect("delete");
        assert!(
            !broker.present(&r).await.expect("present"),
            "delete makes it absent"
        );
        broker
            .delete(&r)
            .await
            .expect("second delete is idempotent");
    }
}
