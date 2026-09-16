//! Prompt-local Agent Skills discovery for the Zeron harness.
//!
//! The harness deliberately exposes a small, relevance-ranked index instead
//! of copying every skill body into every turn.  Full `SKILL.md` files remain
//! ordinary workspace files and are read only when the agent chooses one from
//! the index.  Global collections (`.claude/skills`, `.agents/skills`, and
//! `HSM_SKILL_EXTERNAL_DIRS`) are not scanned unless explicitly opted in.

use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const DEFAULT_LIMIT: usize = 8;
const MAX_DESCRIPTION_CHARS: usize = 240;
const MAX_INDEX_CHARS: usize = 6_000;
const MAX_METADATA_BYTES: u64 = 16 * 1024;
const MAX_SKILL_BYTES: u64 = 1024 * 1024;
const MAX_SCAN_FILES: usize = 2_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillSummary {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct SkillIndex {
    entries: Vec<SkillSummary>,
}

impl SkillIndex {
    /// Build the default prompt-local index for one workspace and user turn.
    pub fn for_prompt(cwd: &Path, prompt: &str) -> Self {
        Self::from_roots(&skill_roots(cwd)).relevant_to(prompt, DEFAULT_LIMIT)
    }

    /// Build a catalog from explicitly chosen roots.  This is public so the
    /// catalog can be tested without depending on the process environment.
    pub fn from_roots(roots: &[PathBuf]) -> Self {
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        for root in roots {
            let root = expand_home(root);
            // The desktop process and the spawned provider do not necessarily
            // share a relative cwd. Store canonical paths in the prompt index
            // so an on-demand native read addresses the file we actually
            // inspected while building the catalog.
            let root = fs::canonicalize(&root).unwrap_or(root);
            let mut paths = Vec::new();
            collect_skill_files(&root, &mut paths, MAX_SCAN_FILES);
            paths.sort();
            for path in paths {
                if let Ok(summary) = summarize_skill(&root, &path)
                    && seen.insert(summary.slug.clone())
                {
                    entries.push(summary);
                }
            }
        }
        entries.sort_by(|a, b| a.slug.cmp(&b.slug));
        Self { entries }
    }

    pub fn entries(&self) -> &[SkillSummary] {
        &self.entries
    }

    /// Keep only entries whose slug/name/description shares concrete terms
    /// with the current prompt.  Ties are deterministic, which keeps the
    /// prompt cache stable across repeated turns.
    pub fn relevant_to(&self, prompt: &str, limit: usize) -> Self {
        let terms = terms(prompt);
        let mut ranked: Vec<(usize, &SkillSummary)> = self
            .entries
            .iter()
            .filter_map(|entry| {
                let score = relevance_score(entry, &terms);
                (score > 0).then_some((score, entry))
            })
            .collect();
        ranked.sort_by(|(left_score, left), (right_score, right)| {
            right_score
                .cmp(left_score)
                .then_with(|| left.slug.cmp(&right.slug))
        });
        let entries = ranked
            .into_iter()
            .take(limit.max(1))
            .map(|(_, entry)| entry.clone())
            .collect();
        Self { entries }
    }

    /// Read one listed skill body on demand.  The normal ACP path does not
    /// call this eagerly; the prompt points the agent at the same file so its
    /// native file-reading tool can make the decision to load it.
    pub fn read_body(&self, slug: &str, max_bytes: usize) -> Result<String, String> {
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.slug == slug)
            .ok_or_else(|| format!("skill is not in the relevant index: {slug}"))?;
        let raw = read_text_capped(&entry.path, MAX_SKILL_BYTES)?;
        let body = strip_frontmatter(&raw).to_owned();
        Ok(truncate_chars(&body, max_bytes.max(1)))
    }

    /// Compact prompt block: summaries and paths only, never the full body.
    pub fn prompt_block(&self) -> String {
        if self.entries.is_empty() {
            return String::new();
        }
        let mut lines = vec![
            "## Relevant skills (index only)".to_owned(),
            "The entries below are the only default skill collection for this turn. Full instructions are not loaded. If one is directly relevant, read its listed `SKILL.md` with your file-reading tool before acting. Do not scan unrelated skill collections unless explicitly requested.".to_owned(),
            "File-tool contract: every listed path is canonical and exact. Read it as listed. A search tool's `path` names exactly one directory. Never join multiple directories with semicolons or other delimiters; issue one search per directory or search their common workspace root. If a read or search fails, inspect the current directory and target existence, then retry with corrected arguments before concluding the content is missing.".to_owned(),
            String::new(),
        ];
        for entry in &self.entries {
            let description = if entry.description.is_empty() {
                "No short description provided.".to_owned()
            } else {
                clamp_line(&entry.description, MAX_DESCRIPTION_CHARS)
            };
            lines.push(format!(
                "- `{}` — **{}** — {} — read `{}` on demand",
                entry.slug,
                entry.name,
                description,
                entry.path.display()
            ));
        }
        truncate_chars(&lines.join("\n"), MAX_INDEX_CHARS)
    }
}

/// Append the compact index to the initial user turn.  Empty matches preserve
/// the original prompt byte-for-byte, which is useful for providers that use
/// prompt hashes for caching.
pub fn prompt_with_index(cwd: &Path, prompt: &str) -> String {
    let block = SkillIndex::for_prompt(cwd, prompt).prompt_block();
    if block.is_empty() {
        prompt.to_owned()
    } else {
        format!("{prompt}\n\n{block}")
    }
}

/// Default roots are intentionally project-scoped.  An explicit
/// `ZERON_SKILL_ROOTS` value is an opt-in escape hatch for a user-owned pack;
/// global Hermes/Claude/Codex collections are ignored unless
/// `ZERON_INCLUDE_EXTERNAL_SKILLS=1` is also set.
pub fn skill_roots(cwd: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |path: PathBuf| {
        let path = expand_home(&path);
        if seen.insert(path.clone()) {
            roots.push(path);
        }
    };

    push(cwd.join("skills"));
    push(cwd.join(".zeron").join("skills"));
    if let Some(home) = std::env::var_os("HSMII_HOME") {
        push(PathBuf::from(home).join("skills"));
    }
    if let Ok(raw) = std::env::var("ZERON_SKILL_ROOTS") {
        for root in raw
            .split(',')
            .map(str::trim)
            .filter(|root| !root.is_empty())
        {
            push(PathBuf::from(root));
        }
    }
    if env_truthy("ZERON_INCLUDE_EXTERNAL_SKILLS") {
        if let Ok(raw) = std::env::var("HSM_SKILL_EXTERNAL_DIRS") {
            for root in raw
                .split(',')
                .map(str::trim)
                .filter(|root| !root.is_empty())
            {
                push(PathBuf::from(root));
            }
        }
    }
    roots
}

fn relevance_score(entry: &SkillSummary, query_terms: &[String]) -> usize {
    let slug_terms = terms(&entry.slug);
    let name_terms = terms(&entry.name);
    let description_terms = terms(&entry.description);
    query_terms.iter().fold(0, |score, term| {
        score
            + slug_terms
                .iter()
                .filter(|candidate| *candidate == term)
                .count()
                * 5
            + name_terms
                .iter()
                .filter(|candidate| *candidate == term)
                .count()
                * 3
            + description_terms
                .iter()
                .filter(|candidate| *candidate == term)
                .count()
                * 2
    })
}

fn terms(value: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "a", "an", "and", "are", "as", "be", "by", "do", "for", "from", "has", "in", "is", "it",
        "make", "of", "on", "or", "only", "the", "this", "to", "with", "you", "skill", "skills",
        "md",
    ];
    value
        .split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|term| term.len() >= 3 && !STOP.contains(&term.as_str()))
        .collect()
}

fn collect_skill_files(dir: &Path, out: &mut Vec<PathBuf>, remaining: usize) {
    if remaining == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if out.len() >= remaining {
            return;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        if file_type.is_dir() {
            collect_skill_files(&path, out, remaining);
        } else if file_type.is_file() && name.eq_ignore_ascii_case("SKILL.md") {
            out.push(path);
        }
    }
}

fn summarize_skill(root: &Path, path: &Path) -> Result<SkillSummary, String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "skill path is outside its root".to_owned())?;
    let parent = relative.parent().unwrap_or_else(|| Path::new(""));
    let slug = if parent.as_os_str().is_empty() {
        relative
            .file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        parent.to_string_lossy().replace('\\', "/")
    };
    if slug.is_empty() {
        return Err("skill slug is empty".into());
    }
    // Metadata discovery must not eagerly load the full instruction body.
    // The body is a separate on-demand read through `read_body`/the native
    // file tool after the agent has selected this entry.
    let raw = read_text_prefix(path, MAX_METADATA_BYTES)?;
    let name = frontmatter_value(&raw, "name")
        .or_else(|| frontmatter_value(&raw, "title"))
        .unwrap_or_else(|| title_from_slug(&slug));
    let description = frontmatter_value(&raw, "description")
        .or_else(|| frontmatter_value(&raw, "summary"))
        .unwrap_or_else(|| first_body_line(&raw));
    Ok(SkillSummary {
        slug,
        name: clamp_line(&name, 96),
        description: clamp_line(&description, MAX_DESCRIPTION_CHARS),
        path: path.to_path_buf(),
    })
}

fn frontmatter_value(raw: &str, key: &str) -> Option<String> {
    let trimmed = raw.trim_start();
    if !trimmed.starts_with("---") {
        return None;
    }
    let end = trimmed[3..].find("\n---")? + 3;
    let block = &trimmed[3..end];
    let lines: Vec<&str> = block.lines().collect();
    let prefix = format!("{key}:");
    let index = lines
        .iter()
        .position(|line| line.trim_start().starts_with(&prefix))?;
    let first = lines[index].trim_start()[prefix.len()..].trim();
    if first == ">" || first == ">-" || first == "|" || first == "|-" {
        let mut parts = Vec::new();
        for line in lines.iter().skip(index + 1) {
            if !line.chars().next().is_some_and(char::is_whitespace) && line.contains(':') {
                break;
            }
            let part = line.trim();
            if !part.is_empty() {
                parts.push(part);
            }
        }
        return (!parts.is_empty()).then(|| parts.join(" "));
    }
    let value = unquote(first);
    (!value.is_empty()).then(|| value.to_owned())
}

fn first_body_line(raw: &str) -> String {
    strip_frontmatter(raw)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#') && *line != "---")
        .unwrap_or("No short description provided.")
        .to_owned()
}

fn strip_frontmatter(raw: &str) -> &str {
    let trimmed = raw.trim_start();
    if trimmed.starts_with("---")
        && let Some(end) = trimmed[3..].find("\n---").map(|offset| offset + 3)
    {
        return trimmed[end + 4..].trim_start();
    }
    trimmed
}

fn read_text_capped(path: &Path, max_bytes: u64) -> Result<String, String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| format!("stat {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(format!(
            "refusing non-regular skill file: {}",
            path.display()
        ));
    }
    if metadata.len() > max_bytes {
        return Err(format!(
            "skill file is too large: {} bytes (max {max_bytes})",
            metadata.len()
        ));
    }
    let mut file =
        fs::File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.read_to_end(&mut bytes)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    String::from_utf8(bytes).map_err(|error| format!("skill file is not UTF-8: {error}"))
}

fn read_text_prefix(path: &Path, max_bytes: u64) -> Result<String, String> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| format!("stat {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(format!(
            "refusing non-regular skill file: {}",
            path.display()
        ));
    }
    let file = fs::File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut bytes = Vec::with_capacity(max_bytes as usize);
    file.take(max_bytes)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read metadata {}: {error}", path.display()))?;
    String::from_utf8(bytes).map_err(|error| format!("skill metadata is not UTF-8: {error}"))
}

fn title_from_slug(slug: &str) -> String {
    slug.rsplit('/').next().unwrap_or(slug).replace('-', " ")
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            value
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        })
        .unwrap_or(value)
}

fn clamp_line(value: &str, max_chars: usize) -> String {
    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&value, max_chars)
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_owned();
    }
    let mut truncated: String = value.chars().take(max_chars.saturating_sub(1)).collect();
    truncated.push('…');
    truncated
}

fn expand_home(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text == "~" {
        return std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| path.to_path_buf());
    }
    if let Some(rest) = text.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    path.to_path_buf()
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn write_skill(root: &Path, slug: &str, description: &str, body: &str) {
        let dir = root.join(slug);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {}\ndescription: {}\n---\n\n{}",
                slug.replace('/', "-"),
                description,
                body
            ),
        )
        .unwrap();
    }

    #[test]
    fn relevance_is_compact_and_excludes_unrelated_entries() {
        let dir = tempdir().unwrap();
        write_skill(
            dir.path(),
            "harness-debugging",
            "Debug agent harness event streams and tool routing",
            "SECRET FULL BODY",
        );
        write_skill(
            dir.path(),
            "poster-design",
            "Create a visual poster",
            "UNRELATED FULL BODY",
        );
        let index = SkillIndex::from_roots(&[dir.path().to_path_buf()])
            .relevant_to("fix harness event routing", 8);
        assert_eq!(index.entries().len(), 1);
        assert_eq!(index.entries()[0].slug, "harness-debugging");
        let prompt = index.prompt_block();
        assert!(prompt.contains("harness-debugging"));
        assert!(!prompt.contains("SECRET FULL BODY"));
        assert!(!prompt.contains("poster-design"));
    }

    #[test]
    fn default_roots_do_not_scan_global_collections() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("skills/local")).unwrap();
        fs::create_dir_all(dir.path().join(".claude/skills/unrelated")).unwrap();
        fs::write(
            dir.path().join("skills/local/SKILL.md"),
            "---\nname: local\ndescription: local workspace skill\n---\nbody",
        )
        .unwrap();
        fs::write(
            dir.path().join(".claude/skills/unrelated/SKILL.md"),
            "---\nname: unrelated\ndescription: unrelated\n---\nbody",
        )
        .unwrap();
        let roots = vec![dir.path().join("skills")];
        let index = SkillIndex::from_roots(&roots);
        assert_eq!(
            index
                .entries()
                .iter()
                .map(|entry| entry.slug.as_str())
                .collect::<Vec<_>>(),
            vec!["local"]
        );
    }

    #[test]
    fn full_body_is_loaded_only_when_requested() {
        let dir = tempdir().unwrap();
        write_skill(
            dir.path(),
            "reader",
            "read files",
            "# Full instructions\n\nDo the work.",
        );
        let index = SkillIndex::from_roots(&[dir.path().to_path_buf()]);
        assert!(index.prompt_block().contains("index only"));
        assert_eq!(
            index.read_body("reader", 1024).unwrap(),
            "# Full instructions\n\nDo the work."
        );
    }

    #[test]
    fn prompt_without_match_is_unchanged() {
        let dir = tempdir().unwrap();
        write_skill(dir.path(), "reader", "read files", "full");
        assert_eq!(prompt_with_index(dir.path(), "say hello"), "say hello");
    }

    #[test]
    fn prompt_contract_forbids_joining_multiple_search_roots() {
        let dir = tempdir().unwrap();
        write_skill(dir.path(), "reader", "read repository files", "full");
        let prompt = SkillIndex::from_roots(&[dir.path().to_path_buf()])
            .relevant_to("read repository files", 8)
            .prompt_block();

        assert!(prompt.contains("Never join multiple directories with semicolons"));
        assert!(prompt.contains("retry with corrected arguments"));
    }

    #[test]
    fn indexed_skill_paths_are_absolute_even_for_relative_roots() {
        let current = std::env::current_dir().unwrap();
        let dir = tempfile::Builder::new()
            .prefix("zeron-skill-relative-")
            .tempdir_in(&current)
            .unwrap();
        write_skill(dir.path(), "reader", "read repository files", "full");
        let relative_root = dir.path().strip_prefix(&current).unwrap().to_path_buf();
        let index = SkillIndex::from_roots(&[relative_root]);

        assert_eq!(index.entries().len(), 1);
        assert!(index.entries()[0].path.is_absolute());
        assert!(
            index
                .prompt_block()
                .contains(index.entries()[0].path.to_string_lossy().as_ref())
        );
    }
}
