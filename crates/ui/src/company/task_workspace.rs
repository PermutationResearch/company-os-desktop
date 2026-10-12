//! Device-local presentation bookmarks. This module cannot mutate Company OS
//! execution: it stores record identifiers and the selected reader view only.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeron_rpc::CompanyTaskDetail;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TaskWorkspaceView {
    #[default]
    Brief,
    Run,
    Evidence,
}

impl TaskWorkspaceView {
    pub(crate) const ALL: [Self; 3] = [Self::Brief, Self::Run, Self::Evidence];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Brief => "Brief",
            Self::Run => "Recorded run",
            Self::Evidence => "Evidence & approvals",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TaskWorkspaceBookmark {
    pub company_id: String,
    pub task_id: String,
    pub title: String,
    pub run_id: Option<String>,
    pub view: TaskWorkspaceView,
    pub parked: bool,
}

impl TaskWorkspaceBookmark {
    pub(crate) fn from_detail(detail: &CompanyTaskDetail, view: TaskWorkspaceView) -> Self {
        Self {
            company_id: detail.company_id.clone(),
            task_id: detail.task_id.clone(),
            title: detail.title.clone(),
            run_id: detail.run.as_ref().and_then(|run| run.run_id.clone()),
            view,
            parked: false,
        }
    }

    /// Fresh task metadata must not replace the run the operator was reviewing.
    pub(crate) fn observe(&mut self, detail: &CompanyTaskDetail) {
        self.title = detail.title.clone();
        if self.run_id.is_none() {
            self.run_id = detail.run.as_ref().and_then(|run| run.run_id.clone());
        }
    }
}

// Encoding instead of interpolating identifiers as paths keeps hostile or
// unexpectedly formatted record keys confined to the presentation directory.
fn identity(value: &str) -> String {
    value
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn directory(data_dir: &Path, company_id: &str) -> PathBuf {
    data_dir
        .join("company-task-views")
        .join(identity(company_id))
}

pub(crate) fn load(
    data_dir: &Path,
    company_id: &str,
    task_id: &str,
) -> io::Result<Option<TaskWorkspaceBookmark>> {
    let path = directory(data_dir, company_id).join(format!("{}.json", identity(task_id)));
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let bookmark: TaskWorkspaceBookmark = serde_json::from_slice(&bytes)?;
    if bookmark.company_id != company_id || bookmark.task_id != task_id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Task view identity mismatch",
        ));
    }
    Ok(Some(bookmark))
}

pub(crate) fn save(data_dir: &Path, bookmark: &TaskWorkspaceBookmark) -> io::Result<()> {
    let directory = directory(data_dir, &bookmark.company_id);
    std::fs::create_dir_all(&directory)?;
    let file = identity(&bookmark.task_id);
    let path = directory.join(format!("{file}.json"));
    let temporary = directory.join(format!("{file}.{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        std::fs::write(&temporary, serde_json::to_vec(bookmark)?)?;
        std::fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

/// Visible presentation changes follow persistence, so a failed park never
/// claims that the view will survive restart.
pub(crate) fn commit(
    data_dir: &Path,
    current: &mut TaskWorkspaceBookmark,
    next: TaskWorkspaceBookmark,
) -> io::Result<()> {
    save(data_dir, &next)?;
    *current = next;
    Ok(())
}

pub(crate) fn parked_workspaces(
    data_dir: &Path,
    company_id: &str,
) -> io::Result<Vec<TaskWorkspaceBookmark>> {
    let entries = match std::fs::read_dir(directory(data_dir, company_id)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut bookmarks = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let bookmark: TaskWorkspaceBookmark = serde_json::from_slice(&std::fs::read(path)?)?;
        if bookmark.company_id == company_id && bookmark.parked {
            bookmarks.push(bookmark);
        }
    }
    bookmarks.sort_by(|a, b| {
        a.title
            .cmp(&b.title)
            .then_with(|| a.task_id.cmp(&b.task_id))
    });
    Ok(bookmarks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bookmark(company: &str) -> TaskWorkspaceBookmark {
        TaskWorkspaceBookmark {
            company_id: company.into(),
            task_id: "task/../../outside".into(),
            title: "Review quote".into(),
            run_id: Some("recorded-run".into()),
            view: TaskWorkspaceView::Evidence,
            parked: true,
        }
    }

    #[test]
    fn parked_reader_restores_same_refs_and_view_after_reload() {
        let dir = tempfile::tempdir().unwrap();
        let saved = bookmark("company-a");
        save(dir.path(), &saved).unwrap();
        let restored = load(dir.path(), &saved.company_id, &saved.task_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            restored, saved,
            "Parking must preserve the recorded run and view"
        );
        assert_eq!(
            parked_workspaces(dir.path(), "company-a").unwrap(),
            vec![saved.clone()]
        );
        let mut active = restored;
        active.parked = false;
        save(dir.path(), &active).unwrap();
        assert!(
            parked_workspaces(dir.path(), "company-a")
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            load(dir.path(), "company-a", &saved.task_id).unwrap(),
            Some(active)
        );
    }

    #[test]
    fn same_task_identifier_in_another_company_has_no_access_to_saved_view() {
        let dir = tempfile::tempdir().unwrap();
        let saved = bookmark("company-a");
        save(dir.path(), &saved).unwrap();
        assert_eq!(load(dir.path(), "company-b", &saved.task_id).unwrap(), None);
        assert!(
            parked_workspaces(dir.path(), "company-b")
                .unwrap()
                .is_empty()
        );
        assert!(!dir.path().join("outside").exists());
    }

    #[test]
    fn refreshing_task_retains_the_run_being_reviewed() {
        let mut saved = bookmark("company-a");
        let detail: CompanyTaskDetail = serde_json::from_value(serde_json::json!({
            "schema": "company-os.task-detail.v1", "companyId": "company-a",
            "taskId": saved.task_id, "displayNumber": null, "title": "Updated task",
            "specification": null, "specificationTruncated": false, "owner": null,
            "state": "in_progress", "requiresHuman": false, "dueAt": null,
            "run": {"runId": "new-run", "status": "running", "updatedAt": null, "finishedAt": null}
        }))
        .unwrap();
        saved.observe(&detail);
        assert_eq!(saved.run_id.as_deref(), Some("recorded-run"));
        assert_eq!(saved.view, TaskWorkspaceView::Evidence);
        assert!(saved.parked);
        assert_eq!(saved.title, "Updated task");
    }

    #[test]
    fn failed_storage_does_not_claim_that_the_view_is_parked() {
        let dir = tempfile::tempdir().unwrap();
        let unavailable = dir.path().join("storage-is-a-file");
        std::fs::write(&unavailable, b"occupied").unwrap();
        let mut current = bookmark("company-a");
        current.parked = false;
        let before = current.clone();
        let mut next = current.clone();
        next.parked = true;
        assert!(commit(&unavailable, &mut current, next).is_err());
        assert_eq!(
            current, before,
            "Failed persistence must preserve the active view"
        );
    }
}
