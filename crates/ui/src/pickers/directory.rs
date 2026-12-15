//! Reference models are searchable even when there is no local account.
//! They never enter the host's model map, auto pool, or run request.
use super::*;
use std::sync::LazyLock;

#[derive(serde::Deserialize)]
struct Entry {
    id: String,
    label: String,
    context: Option<u64>,
}

static DIRECTORY: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../harness/src/company_directory.json"))
        .expect("bundled Company model directory")
});

pub(super) fn context(harness: HarnessId, id: &str) -> Option<u64> {
    static CONTEXT: LazyLock<HashMap<&'static str, u64>> = LazyLock::new(|| {
        DIRECTORY
            .iter()
            .filter_map(|m| Some((m.id.as_str(), m.context?)))
            .collect()
    });
    CONTEXT
        .get(pool::catalog_key(harness, id).as_str())
        .copied()
}

pub(super) fn append(
    rows: &mut Vec<ModelRowData>,
    query: &str,
    harness: HarnessId,
    live: &HashSet<&str>,
) {
    let query = query.to_lowercase();
    let mut matches = Vec::new();
    for entry in DIRECTORY.iter() {
        if live.contains(entry.id.as_str()) {
            continue;
        }
        let provider = entry.id.split_once('/').map_or("", |(p, _)| p);
        let rank = if query.is_empty() || entry.id == query || provider == query {
            0
        } else if entry.label.to_lowercase().starts_with(&query) {
            1
        } else if entry.id.to_lowercase().contains(&query)
            || entry.label.to_lowercase().contains(&query)
        {
            2
        } else {
            continue;
        };
        matches.push((rank, provider, entry));
    }
    matches.sort_by_key(|(rank, _, _)| *rank);
    rows.extend(matches.into_iter().map(|(_, provider, entry)| {
        let context = entry.context.map_or_else(String::new, |n| format!(" · {n} tokens"));
        ModelRowData {
            harness,
            harness_name: provider.to_owned().into(),
            selected_only: false,
            directory_only: true,
            ambiguous: false,
            model: Model {
                id: entry.id.clone(),
                label: entry.label.clone(),
                description: Some(entry.id.clone()),
                reasoning_levels: vec![],
                options: vec![],
                readiness: ModelReadiness::LoginRequired {
                    message: format!("{}{context}\nThis model is listed for comparison. No connected route offers it.", entry.id),
                },
            },
        }
    }));
}
