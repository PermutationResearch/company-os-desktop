//! `ProtectedFile` backend: `device_root/secrets/<account>` at mode 0600
//! inside 0700 directories (§2). Linux default; macOS falls back here only
//! when `security` is missing from `PATH`.

use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use zeroize::Zeroizing;

use crate::{
    SERVICE, SecretBackend, SecretBroker, SecretError, SecretHandle, check_ref, inject_bytes,
};

pub struct FileBroker {
    secrets_dir: PathBuf,
}

impl FileBroker {
    pub fn new(device_root: impl AsRef<Path>) -> Self {
        Self {
            secrets_dir: device_root.as_ref().join("secrets"),
        }
    }

    /// `device_root/secrets`, for doctor's `permissions` check.
    pub fn secrets_dir(&self) -> &Path {
        &self.secrets_dir
    }

    fn path_for(&self, r: &crate::SecretRef) -> Result<PathBuf, SecretError> {
        check_ref(r, SecretBackend::ProtectedFile)?;
        // The layout is keyed on account alone, so a foreign service would
        // collide with the desktop's own items; refuse rather than alias.
        if r.service != SERVICE {
            return Err(SecretError::Backend(format!(
                "protected-file broker serves service {SERVICE:?} only, not {:?}",
                r.service
            )));
        }
        Ok(self.secrets_dir.join(&r.account))
    }

    /// Reads the file the same way `company_auth.rs` reads its binding: a
    /// symlink or a mode other than 0600 is a refusal, not a warning, because
    /// a same-uid tamperer could otherwise redirect or widen the store.
    fn read(&self, path: &Path) -> Result<Zeroizing<Vec<u8>>, SecretError> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == ErrorKind::NotFound => return Err(SecretError::Missing),
            Err(err) => return Err(io_error("stat", path, &err)),
        };
        if metadata.file_type().is_symlink() {
            return Err(SecretError::Permission(format!(
                "secret file {} must not be a symlink",
                path.display()
            )));
        }
        if !metadata.is_file() {
            return Err(SecretError::Permission(format!(
                "secret path {} is not a regular file",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o777 != 0o600 {
                return Err(SecretError::Permission(format!(
                    "secret file {} must have mode 600",
                    path.display()
                )));
            }
        }
        fs::read(path)
            .map(Zeroizing::new)
            .map_err(|err| io_error("read", path, &err))
    }

    /// temp + rename (the `registry.rs::persist_prefs` pattern) with the
    /// temp file created at 0600 from the first byte, so a crash mid-write
    /// leaves either the old value or nothing readable — never a partial or
    /// world-readable file.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), SecretError> {
        let parent = path.parent().ok_or_else(|| {
            SecretError::Backend(format!("secret path {} has no parent", path.display()))
        })?;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(parent)
            .map_err(|err| io_error("create dir", parent, &err))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Re-tighten the store root: a pre-existing dir keeps its mode
            // through `create_dir_all`, and doctor treats anything wider
            // than 0700 as a finding.
            fs::set_permissions(&self.secrets_dir, fs::Permissions::from_mode(0o700))
                .map_err(|err| io_error("chmod", &self.secrets_dir, &err))?;
        }
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                SecretError::Backend(format!("secret path {} has no file name", path.display()))
            })?;
        let tmp = parent.join(format!(".{file_name}.{}.tmp", std::process::id()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = options
            .open(&tmp)
            .and_then(|mut file| {
                file.write_all(bytes)?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&tmp, path));
        if let Err(err) = result {
            let _ = fs::remove_file(&tmp);
            return Err(io_error("write", path, &err));
        }
        Ok(())
    }
}

fn io_error(op: &str, path: &Path, err: &std::io::Error) -> SecretError {
    let message = format!("{op} {}: {err}", path.display());
    if err.kind() == ErrorKind::PermissionDenied {
        SecretError::Permission(message)
    } else {
        SecretError::Backend(message)
    }
}

#[async_trait]
impl SecretBroker for FileBroker {
    async fn put(&self, r: &crate::SecretRef, value: SecretHandle) -> Result<(), SecretError> {
        let path = self.path_for(r)?;
        self.write(&path, value.expose_secret())
    }

    async fn present(&self, r: &crate::SecretRef) -> Result<bool, SecretError> {
        let path = self.path_for(r)?;
        match fs::symlink_metadata(&path) {
            Ok(metadata) => Ok(metadata.is_file()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
            Err(err) => Err(io_error("stat", &path, &err)),
        }
    }

    async fn with_secret_erased<'a>(
        &'a self,
        r: &'a crate::SecretRef,
        f: Box<dyn for<'b> FnOnce(&'b [u8]) + Send + 'a>,
    ) -> Result<(), SecretError> {
        let path = self.path_for(r)?;
        let bytes = self.read(&path)?;
        f(&bytes);
        Ok(())
    }

    async fn inject(
        &self,
        r: &crate::SecretRef,
        cmd: &mut tokio::process::Command,
        env_name: &str,
    ) -> Result<(), SecretError> {
        let path = self.path_for(r)?;
        let bytes = self.read(&path)?;
        inject_bytes(cmd, env_name, &bytes)
    }

    async fn delete(&self, r: &crate::SecretRef) -> Result<(), SecretError> {
        let path = self.path_for(r)?;
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(io_error("delete", &path, &err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SecretBackend, SecretBrokerExt, SecretRef};
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn file_ref(account: &str) -> SecretRef {
        SecretRef::new(SecretBackend::ProtectedFile, account)
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        fs::symlink_metadata(path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777
    }

    #[tokio::test]
    async fn protected_file_is_0600() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = FileBroker::new(dir.path());
        broker
            .put(
                &file_ref("device-credential"),
                SecretHandle::new(b"cred".to_vec()),
            )
            .await
            .expect("put");
        broker
            .put(
                &file_ref("provider/openai"),
                SecretHandle::new(b"sk".to_vec()),
            )
            .await
            .expect("put nested");
        let secrets = dir.path().join("secrets");
        assert_eq!(
            fs::read(secrets.join("device-credential")).expect("read"),
            b"cred",
            "bytes land verbatim"
        );
        #[cfg(unix)]
        {
            assert_eq!(mode_of(&secrets), 0o700, "secrets dir is 0700");
            assert_eq!(
                mode_of(&secrets.join("provider")),
                0o700,
                "nested dir is 0700"
            );
            assert_eq!(
                mode_of(&secrets.join("device-credential")),
                0o600,
                "secret file is 0600"
            );
            assert_eq!(
                mode_of(&secrets.join("provider/openai")),
                0o600,
                "nested secret file is 0600"
            );
        }
        let leftovers: Vec<_> = fs::read_dir(&secrets)
            .expect("read_dir")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files are renamed away: {leftovers:?}"
        );
    }

    #[tokio::test]
    async fn put_replaces_in_place_and_keeps_mode() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = FileBroker::new(dir.path());
        let r = file_ref("admin-bearer");
        broker
            .put(&r, SecretHandle::new(b"one".to_vec()))
            .await
            .expect("first put");
        broker
            .put(&r, SecretHandle::new(b"two".to_vec()))
            .await
            .expect("second put");
        let seen = broker
            .with_secret(&r, Box::new(|b: &[u8]| b.to_vec()))
            .await
            .expect("with_secret");
        assert_eq!(seen, b"two", "second put wins");
        #[cfg(unix)]
        assert_eq!(mode_of(&dir.path().join("secrets/admin-bearer")), 0o600);
    }

    #[tokio::test]
    async fn present_on_missing_is_false() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = FileBroker::new(dir.path());
        let present = broker
            .present(&file_ref("device-keypair"))
            .await
            .expect("present on a store that does not exist yet");
        assert!(!present, "absent secret reads as not present");
        assert!(
            !dir.path().join("secrets").exists(),
            "present() never creates the store"
        );
    }

    #[tokio::test]
    async fn delete_then_present_is_false() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = FileBroker::new(dir.path());
        let r = file_ref("policy-seal-key");
        broker
            .put(&r, SecretHandle::new(vec![7; 32]))
            .await
            .expect("put");
        assert!(
            broker.present(&r).await.expect("present"),
            "put makes it present"
        );
        broker.delete(&r).await.expect("delete");
        assert!(
            !broker.present(&r).await.expect("present"),
            "delete makes it absent"
        );
        broker
            .delete(&r)
            .await
            .expect("second delete is idempotent");
        assert_eq!(
            broker.with_secret(&r, Box::new(|_: &[u8]| ())).await,
            Err(SecretError::Missing),
            "reading a deleted secret is Missing"
        );
    }

    #[tokio::test]
    async fn inject_sets_child_env_only() {
        const NAME: &str = "SECRET_BROKER_TEST_INJECTED";
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = FileBroker::new(dir.path());
        let r = file_ref("provider/claude-code");
        broker
            .put(&r, SecretHandle::new(b"child-only-7f3a".to_vec()))
            .await
            .expect("put");
        assert!(std::env::var_os(NAME).is_none(), "parent env starts clean");
        let mut cmd = tokio::process::Command::new("sh");
        cmd.arg("-c").arg(format!("printf %s \"${NAME}\""));
        broker.inject(&r, &mut cmd, NAME).await.expect("inject");
        let out = cmd.output().await.expect("spawn sh");
        assert!(
            out.status.success(),
            "sh exits 0: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            out.stdout, b"child-only-7f3a",
            "child sees the secret in its env"
        );
        assert!(
            std::env::var_os(NAME).is_none(),
            "inject never sets the variable in the parent process"
        );
    }

    #[tokio::test]
    async fn inject_refuses_bad_env_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = FileBroker::new(dir.path());
        let r = file_ref("admin-bearer");
        broker
            .put(&r, SecretHandle::new(b"x".to_vec()))
            .await
            .expect("put");
        let mut cmd = tokio::process::Command::new("true");
        for bad in ["", "A=B", "NUL\0"] {
            let err = broker
                .inject(&r, &mut cmd, bad)
                .await
                .expect_err("bad env name");
            assert!(matches!(err, SecretError::Backend(_)), "{bad:?}: {err}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn widened_or_symlinked_file_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = FileBroker::new(dir.path());
        let r = file_ref("device-credential");
        broker
            .put(&r, SecretHandle::new(b"cred".to_vec()))
            .await
            .expect("put");
        let path = dir.path().join("secrets/device-credential");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("chmod");
        let err = broker
            .with_secret(&r, Box::new(|_: &[u8]| ()))
            .await
            .expect_err("0644 secret must be refused");
        assert!(
            matches!(&err, SecretError::Permission(m) if m.contains("mode 600")),
            "{err}"
        );

        let link = file_ref("admin-bearer");
        let target = dir.path().join("elsewhere");
        fs::write(&target, b"redirected").expect("write target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).expect("chmod target");
        std::os::unix::fs::symlink(&target, dir.path().join("secrets/admin-bearer"))
            .expect("symlink");
        let err = broker
            .with_secret(&link, Box::new(|_: &[u8]| ()))
            .await
            .expect_err("symlinked secret must be refused");
        assert!(
            matches!(&err, SecretError::Permission(m) if m.contains("symlink")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn traversal_and_foreign_service_are_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let broker = FileBroker::new(dir.path());
        let err = broker
            .put(&file_ref("../escape"), SecretHandle::new(vec![1]))
            .await
            .expect_err("traversal account");
        assert!(matches!(err, SecretError::Backend(_)), "{err}");
        assert!(
            !dir.path().join("escape").exists(),
            "nothing written outside the store"
        );

        let mut foreign = file_ref("device-credential");
        foreign.service = "com.example.other".to_owned();
        let err = broker.present(&foreign).await.expect_err("foreign service");
        assert!(
            matches!(&err, SecretError::Backend(m) if m.contains("serves service")),
            "{err}"
        );
    }
}
