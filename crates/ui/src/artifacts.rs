//! Private, device-local Markdown artifacts saved from assistant replies.
//!
//! Artifacts live outside chat documents and workspace checkouts. They are
//! ordinary Markdown files under the app data directory, so they do not sync
//! with a transcript or become visible to other workspace members.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const ARTIFACT_DIRECTORY: &str = "artifacts";
const MAX_ARTIFACT_BYTES: usize = 16 * 1024 * 1024;
const MAX_VISUALIZATION_BYTES: usize = crate::html_visualization::MAX_DOCUMENT_BYTES;

/// Save one visible assistant response without including reasoning or tool
/// traces. The caller supplies the already-rendered Markdown text.
pub(crate) fn save_assistant_response(data_dir: &Path, markdown: &str) -> Result<PathBuf, String> {
    if markdown.trim().is_empty() {
        return Err("There is no assistant text to save.".into());
    }
    if markdown.len() > MAX_ARTIFACT_BYTES {
        return Err("This response is larger than the 16 MiB artifact limit.".into());
    }

    let directory = data_dir.join(ARTIFACT_DIRECTORY);
    fs::create_dir_all(&directory)
        .map_err(|_| "Zeron could not create its local artifacts folder.".to_owned())?;
    let metadata = fs::symlink_metadata(&directory)
        .map_err(|_| "Zeron could not access its local artifacts folder.".to_owned())?;
    if !metadata.file_type().is_dir() {
        return Err("Zeron's local artifacts path is not a directory.".into());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Zeron could not secure its local artifacts folder.".to_owned())?;
    }

    let name = format!(
        "assistant-response-{}-{}.md",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
        uuid::Uuid::new_v4().simple()
    );
    let path = directory.join(name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|_| "Zeron could not create the private Markdown artifact.".to_owned())?;
    let result = file
        .write_all(markdown.as_bytes())
        .and_then(|()| file.sync_all());
    if result.is_err() {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err("Zeron could not finish saving the Markdown artifact.".into());
    }

    Ok(path)
}

/// Save a self-contained HTML visualization under private local app storage.
/// The file is only created after the user presses its Save control.
pub(crate) fn save_visualization(data_dir: &Path, html: &str) -> Result<PathBuf, String> {
    if html.trim().is_empty() {
        return Err("There is no HTML visualization to save.".into());
    }
    if html.len() > MAX_VISUALIZATION_BYTES {
        return Err("This visualization is too large to save.".into());
    }

    let directory = data_dir.join(ARTIFACT_DIRECTORY).join("visualizations");
    fs::create_dir_all(&directory)
        .map_err(|_| "Zeron could not create its visualizations folder.".to_owned())?;
    let metadata = fs::symlink_metadata(&directory)
        .map_err(|_| "Zeron could not access its visualizations folder.".to_owned())?;
    if !metadata.file_type().is_dir() {
        return Err("Zeron's visualizations path is not a directory.".into());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Zeron could not secure its visualizations folder.".to_owned())?;
    }

    let name = format!(
        "visualization-{}-{}.html",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
        uuid::Uuid::new_v4().simple()
    );
    let path = directory.join(name);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|_| "Zeron could not create the HTML visualization file.".to_owned())?;
    let result = file
        .write_all(html.as_bytes())
        .and_then(|()| file.sync_all());
    if result.is_err() {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err("Zeron could not finish saving the HTML visualization.".into());
    }
    Ok(path)
}
