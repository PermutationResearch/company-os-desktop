//! Host-owned renewable run authority consumed by existing broker/MCP readers.
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::company_auth::CompanyOsRuntimeGrant;
use crate::scratch::ScratchDir;

#[derive(Debug)]
pub(crate) struct RunGrantFile {
    directory: ScratchDir,
    path: PathBuf,
    company_id: String,
    run_id: String,
    #[cfg(unix)]
    evidence: Option<tokio::task::JoinHandle<()>>,
}

impl RunGrantFile {
    pub(crate) fn new(grant: &CompanyOsRuntimeGrant) -> Result<Self, String> {
        let directory = ScratchDir::new("run-authority")
            .map_err(|_| "Company OS could not create private run authority")?;
        let file = Self {
            path: directory.path().join("grant.json"),
            directory,
            company_id: grant.company_id.clone(),
            run_id: grant.run_id.clone(),
            #[cfg(unix)]
            evidence: None,
        };
        file.write(grant)?;
        Ok(file)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn for_run(
        grant: &CompanyOsRuntimeGrant,
        binding: &crate::company_auth::CompanyOsBinding,
    ) -> Result<Self, String> {
        let mut file = Self::new(grant)?;
        #[cfg(unix)]
        if std::env::var("COMPANY_OS_DESKTOP_EVIDENCE").as_deref() == Ok("host")
            && grant
                .scopes
                .split(',')
                .any(|s| s == "company_os:provider_evidence")
        {
            let listener =
                tokio::net::UnixListener::bind(file.path.with_file_name("evidence.sock"))
                    .map_err(|e| format!("Company OS evidence channel unavailable: {e}"))?;
            let task =
                crate::desktop_evidence::serve_once(listener, binding.clone(), grant.clone());
            file.evidence = Some(tokio::spawn(async move {
                if let Ok(Err(_)) =
                    tokio::time::timeout(std::time::Duration::from_secs(90), task).await
                {
                    tracing::warn!("Company OS could not record provider readiness");
                }
            }));
        }
        Ok(file)
    }

    pub(crate) fn write(&self, grant: &CompanyOsRuntimeGrant) -> Result<(), String> {
        if grant.company_id != self.company_id || grant.run_id != self.run_id {
            return Err("Company OS renewed authority changed the admitted run".into());
        }
        let metadata = std::fs::symlink_metadata(self.directory.path())
            .map_err(|_| "Company OS private run authority cannot be inspected")?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err("Company OS run authority directory is unsafe".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            if metadata.uid() != unsafe { libc::geteuid() }
                || metadata.permissions().mode() & 0o777 != 0o700
            {
                return Err("Company OS run authority directory must remain owner-only".into());
            }
        }
        match std::fs::symlink_metadata(&self.path) {
            Ok(metadata) => {
                if !metadata.is_file() || metadata.file_type().is_symlink() {
                    return Err("Company OS run authority file is unsafe".into());
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::{MetadataExt, PermissionsExt};
                    if metadata.uid() != unsafe { libc::geteuid() }
                        || metadata.permissions().mode() & 0o777 != 0o600
                    {
                        return Err("Company OS run authority file must remain owner-only".into());
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("Company OS run authority file cannot be inspected".into()),
        }
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema":"hsm.company_os.run_grant_file.v1",
            "company_id": grant.company_id,
            "run_id": grant.run_id,
            "payload": grant.signed_payload,
            "signature": grant.signature,
        }))
        .map_err(|_| "Company OS renewed authority cannot be encoded")?;
        if bytes.len() > 16 * 1024 {
            return Err("Company OS renewed authority exceeds the broker file limit".into());
        }
        let temporary = self
            .directory
            .path()
            .join(format!(".grant-{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            std::fs::rename(&temporary, &self.path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(temporary);
        }
        result.map_err(|_| "Company OS could not publish renewed run authority".into())
    }
}

#[cfg(unix)]
impl Drop for RunGrantFile {
    fn drop(&mut self) {
        if let Some(task) = self.evidence.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::company_auth::HostModelBinding;

    fn grant() -> CompanyOsRuntimeGrant {
        CompanyOsRuntimeGrant {
            company_id: uuid::Uuid::new_v4().to_string(),
            principal: "worker".into(),
            scopes: "company_os:tasks".into(),
            provider: "omp".into(),
            host_model_binding: HostModelBinding::zeron_selected(
                "omp",
                "model",
                "zeron-desktop:test",
            )
            .unwrap(),
            run_id: uuid::Uuid::new_v4().to_string(),
            policy_version: None,
            signed_payload: "first".into(),
            signature: "signature".into(),
            mcp_tools: vec!["company_os_health".into()],
            workspace_roots: vec!["/private/tmp".into()],
            command_prefixes: vec![],
            egress_domains: vec![],
            allow_subagents: false,
            risk_ceiling: 0.5,
            expires_at_unix: i64::MAX,
        }
    }

    #[test]
    fn broker_file_publishes_latest_same_run_authority_and_cleans_up() {
        let mut grant = grant();
        let file = RunGrantFile::new(&grant).unwrap();
        let directory = file.path().parent().unwrap().to_path_buf();
        grant.signed_payload = "second".into();
        file.write(&grant).unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap();
        assert_eq!(body["schema"], "hsm.company_os.run_grant_file.v1");
        assert_eq!(body["payload"], "second");
        assert_eq!(body["run_id"], grant.run_id);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(file.path()).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(file);
        assert!(
            !directory.exists(),
            "ended sessions must remove their ephemeral grant files"
        );
    }

    #[test]
    fn broker_file_refuses_another_run_without_replacing_current_authority() {
        let original = grant();
        let file = RunGrantFile::new(&original).unwrap();
        let before = std::fs::read(file.path()).unwrap();
        assert!(file.write(&grant()).is_err());
        assert_eq!(std::fs::read(file.path()).unwrap(), before);
    }

    #[cfg(unix)]
    #[test]
    fn broker_file_refuses_a_symlink_without_touching_its_target() {
        let original = grant();
        let file = RunGrantFile::new(&original).unwrap();
        let target = file.path().parent().unwrap().join("other");
        std::fs::write(&target, "untouched").unwrap();
        std::fs::remove_file(file.path()).unwrap();
        std::os::unix::fs::symlink(&target, file.path()).unwrap();
        assert!(file.write(&original).is_err());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "untouched");
    }
}
