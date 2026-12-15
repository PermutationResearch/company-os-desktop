use super::{DateTime, Deserialize, Serialize, Utc, Value, sanitize_public_text};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanySourceSync {
    pub company_id: String,
    #[serde(default)]
    pub restricted: bool,
    pub sources: Vec<SourceSync>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceSync {
    pub name: String,
    pub mode: String,
    pub status: String,
    pub last_attempt: Option<DateTime<Utc>>,
    pub last_success: Option<DateTime<Utc>>,
}

fn time(value: &Value) -> Option<DateTime<Utc>> {
    Some(DateTime::parse_from_rfc3339(value.as_str()?).ok()?.to_utc())
}

/// Only source identity, state and dates may leave the authenticated engine.
/// The backend updates last_sync_at even on failed and queued attempts.
pub fn project_source_sync(company_id: &str, summary: &Value) -> Option<CompanySourceSync> {
    let runs = summary.get("sync_runs")?.as_array()?;
    let mut sources = Vec::new();
    for source in summary.get("sources")?.as_array()? {
        let id = source.get("id")?.as_str()?;
        let matching = runs
            .iter()
            .filter(|run| run["source_id"].as_str() == Some(id));
        // The summary contains only the 25 newest runs, newest first.
        let latest = matching
            .clone()
            .next()
            .and_then(|run| run["status"].as_str());
        let last_success = matching
            .filter(|run| run["status"] == "succeeded")
            .filter_map(|run| time(&run["finished_at"]))
            .max();
        let status = match (source["status"].as_str(), latest) {
            (Some("paused"), _) => "Paused",
            (_, Some("queued")) => "Queued",
            (_, Some("running")) => "Syncing",
            (Some("error"), _) | (_, Some("failed")) => "Failed",
            (Some("degraded"), _) | (_, Some("partial")) => "Partial",
            (_, Some("succeeded")) if last_success.is_some() => "Synced",
            (Some("healthy"), _) => "Healthy",
            _ => "Configured",
        };
        sources.push(SourceSync {
            name: sanitize_public_text(source["name"].as_str()?)
                .chars()
                .take(96)
                .collect(),
            mode: sanitize_public_text(source["sync_mode"].as_str()?).replace('_', " "),
            status: status.to_owned(),
            last_attempt: time(&source["last_sync_at"]),
            last_success,
        });
    }
    Some(CompanySourceSync {
        company_id: company_id.to_owned(),
        restricted: false,
        sources,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn source_sync_keeps_prior_success_separate_from_latest_failure() {
        let summary = json!({
            "sources":[{"id":"a","name":"Orders","sync_mode":"scheduled","status":"error",
                "last_sync_at":"2026-01-03T12:00:00Z","config_summary":"private"}],
            "sync_runs":[
                {"source_id":"a","status":"failed","finished_at":"2026-01-03T12:00:00Z","error":"private"},
                {"source_id":"b","status":"succeeded","finished_at":"2026-01-02T12:00:00Z"},
                {"source_id":"a","status":"succeeded","finished_at":"2026-01-01T12:00:00Z"}
            ]
        });
        let sync = project_source_sync("workspace", &summary).unwrap();
        let row = &sync.sources[0];
        assert_eq!(row.status, "Failed");
        assert_eq!(
            row.last_success,
            time(&summary["sync_runs"][2]["finished_at"])
        );
        assert_eq!(
            row.last_attempt,
            time(&summary["sources"][0]["last_sync_at"])
        );
        assert!(!serde_json::to_string(&sync).unwrap().contains("private"));
    }

    #[test]
    fn source_sync_does_not_infer_success_from_activity() {
        let summary = json!({
            "sources":[{"id":"a","name":"Orders","sync_mode":"manual","status":"healthy","last_sync_at":"2026-01-03T12:00:00Z"}],
            "sync_runs":[{"source_id":"a","status":"running"}]
        });
        let sync = project_source_sync("workspace", &summary).unwrap();
        assert_eq!(sync.sources[0].status, "Syncing");
        assert!(sync.sources[0].last_success.is_none());
        assert!(project_source_sync("workspace", &json!({})).is_none());
    }
}
