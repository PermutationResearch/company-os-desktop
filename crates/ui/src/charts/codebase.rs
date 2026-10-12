//! Measure a git checkout for the codebase map: line counts of tracked source
//! files, which of them are tests, and how often each changed recently.
//!
//! Runs on a background executor. Reads only tracked files under the chat's
//! own checkout; nothing is written. Results are cached briefly per
//! (directory, window, extensions) so scrolling a reply back into view does
//! not rescan.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::spec::TreeNode;

const MAX_FILES: usize = 100_000;
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const CACHE_TTL: Duration = Duration::from_secs(120);

/// Extensions measured when a fence names none.
const SOURCE_EXTENSIONS: &[&str] = &[
    "rs", "ts", "tsx", "js", "jsx", "mjs", "cjs", "css", "scss", "py", "go", "java", "kt", "swift",
    "c", "h", "cc", "cpp", "hpp", "m", "mm", "rb", "php", "cs", "lua", "luau", "sql", "sh", "vue",
    "svelte", "zig", "ex", "exs", "dart", "scala",
];

#[derive(Clone, Debug, PartialEq)]
pub struct CodebaseMap {
    pub name: String,
    pub tree: TreeNode,
    pub files: usize,
    pub lines: u64,
    pub test_lines: u64,
    /// File edits inside the window, counted once per commit per file.
    pub edits: u64,
    pub days: u32,
}

type CacheKey = (PathBuf, u32, Vec<String>);
static CACHE: Mutex<Option<HashMap<CacheKey, (Instant, Arc<CodebaseMap>)>>> = Mutex::new(None);

/// Resolve `requested` inside `workspace_root`, refusing anything outside it.
pub fn resolve_dir(workspace_root: &str, requested: Option<&str>) -> Result<PathBuf, String> {
    if workspace_root.trim().is_empty() {
        return Err("This chat has no local checkout to map".into());
    }
    let root = Path::new(workspace_root)
        .canonicalize()
        .map_err(|_| "This chat's checkout is not on this computer".to_owned())?;
    let dir = match requested
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != ".")
    {
        Some(path) => root
            .join(path)
            .canonicalize()
            .map_err(|_| format!("{path} does not exist in this checkout"))?,
        None => root.clone(),
    };
    if !dir.starts_with(&root) {
        return Err("The codebase map only reads inside this chat's checkout".into());
    }
    if !dir.is_dir() {
        return Err("The codebase map needs a directory".into());
    }
    Ok(dir)
}

pub fn scan_cached(
    dir: &Path,
    days: u32,
    extensions: &[String],
) -> Result<Arc<CodebaseMap>, String> {
    let mut extensions: Vec<String> = extensions
        .iter()
        .map(|e| e.trim_start_matches('.').to_ascii_lowercase())
        .collect();
    extensions.sort();
    extensions.dedup();
    let key = (dir.to_path_buf(), days, extensions.clone());
    if let Some((at, map)) = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .get(&key)
        && at.elapsed() < CACHE_TTL
    {
        return Ok(map.clone());
    }
    let map = Arc::new(scan(dir, days, &extensions)?);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let cache = cache.get_or_insert_with(HashMap::new);
    cache.retain(|_, (at, _)| at.elapsed() < CACHE_TTL);
    cache.insert(key, (Instant::now(), map.clone()));
    Ok(map)
}

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotepath=off"])
        .args(args)
        .output()
        .map_err(|_| "git is not available".to_owned())?;
    if !output.status.success() {
        return Err("This directory is not inside a git checkout".into());
    }
    Ok(output.stdout)
}

pub fn scan(dir: &Path, days: u32, extensions: &[String]) -> Result<CodebaseMap, String> {
    // Paths relative to `dir`, restricted to it.
    let listed = git(dir, &["ls-files", "-z", "--", "."])?;
    let wanted = |path: &str| {
        let ext = Path::new(path)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);
        match ext {
            Some(ext) if extensions.is_empty() => SOURCE_EXTENSIONS.contains(&ext.as_str()),
            Some(ext) => extensions.iter().any(|e| *e == ext),
            None => false,
        }
    };
    let files: Vec<String> = listed
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .filter_map(|p| std::str::from_utf8(p).ok())
        .filter(|p| wanted(p))
        .take(MAX_FILES + 1)
        .map(str::to_owned)
        .collect();
    if files.len() > MAX_FILES {
        return Err("This checkout has too many files to map; narrow the path".into());
    }
    if files.is_empty() {
        return Err("No matching source files are tracked here".into());
    }

    let churn = churn(dir, days).unwrap_or_default();
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("checkout")
        .to_owned();
    let mut root = TreeNode {
        name: name.clone(),
        ..TreeNode::default()
    };
    let (mut lines, mut test_lines, mut edits, mut counted) = (0u64, 0u64, 0u64, 0usize);
    for path in &files {
        let Some(count) = count_lines(&dir.join(path)) else {
            continue;
        };
        if count == 0 {
            continue;
        }
        let heat = churn.get(path.as_str()).copied().unwrap_or(0);
        let test = is_test_path(path);
        lines += count;
        edits += heat;
        counted += 1;
        if test {
            test_lines += count;
        }
        insert(
            &mut root,
            path,
            TreeNode {
                value: Some(count as f64),
                heat: Some(heat as f64),
                test,
                ..TreeNode::default()
            },
        );
    }
    if counted == 0 {
        return Err("No readable source files are tracked here".into());
    }
    Ok(CodebaseMap {
        name,
        tree: root,
        files: counted,
        lines,
        test_lines,
        edits,
        days,
    })
}

/// Edits per path (relative to `dir`) in the last `days` days.
fn churn(dir: &Path, days: u32) -> Result<HashMap<String, u64>, String> {
    let since = format!("--since={days}.days.ago");
    let log = git(
        dir,
        &[
            "log",
            &since,
            "--no-renames",
            "--relative",
            "--name-only",
            "--format=",
            "--",
            ".",
        ],
    )?;
    let mut counts = HashMap::new();
    for line in String::from_utf8_lossy(&log).lines() {
        let line = line.trim();
        if !line.is_empty() {
            *counts.entry(line.to_owned()).or_insert(0) += 1;
        }
    }
    Ok(counts)
}

fn count_lines(path: &Path) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)
        .ok()?
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    Some(line_count(&bytes))
}

pub fn line_count(bytes: &[u8]) -> u64 {
    let newlines = bytes.iter().filter(|b| **b == b'\n').count() as u64;
    if bytes.last().is_some_and(|b| *b != b'\n') {
        newlines + 1
    } else {
        newlines
    }
}

/// Test files by common naming conventions. Inline test modules (Rust
/// `#[cfg(test)]`) are not detected.
pub fn is_test_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let in_test_dir = lower.split('/').rev().skip(1).any(|dir| {
        matches!(
            dir,
            "test" | "tests" | "__tests__" | "spec" | "specs" | "e2e"
        )
    });
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    let stem = file.split('.').next().unwrap_or(file);
    in_test_dir
        || file.contains(".test.")
        || file.contains(".spec.")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with("_spec")
        || stem.starts_with("test_")
        || stem == "tests"
        || stem == "test"
}

fn insert(root: &mut TreeNode, path: &str, mut leaf: TreeNode) {
    let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let Some(file) = parts.pop() else { return };
    let mut node = root;
    for part in parts {
        // A directory created here gains a child before this call returns,
        // so it never reads as a leaf afterwards.
        let ix = match node
            .children
            .iter()
            .position(|c| c.name == part && !c.is_leaf())
        {
            Some(ix) => ix,
            None => {
                node.children.push(TreeNode {
                    name: part.to_owned(),
                    ..TreeNode::default()
                });
                node.children.len() - 1
            }
        };
        node = &mut node.children[ix];
    }
    leaf.name = file.to_owned();
    node.children.push(leaf);
}
