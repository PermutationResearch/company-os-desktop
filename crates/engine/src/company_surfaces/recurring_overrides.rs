//! Evidence-only projection for repeated human decision overrides.
//!
//! The native app never receives full Decision Stories. This adapter reads the
//! company-bound index and stories, validates the small relationship needed for
//! review, and returns a bounded projection. A repeated override is only a
//! possible lesson: it cannot promote or alter policy from this surface.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zeron_rpc::{
    COMPANY_RECURRING_OVERRIDES_ACCESS_DENIED, COMPANY_RECURRING_OVERRIDES_SCHEMA,
    CompanyRecurringOverrideOccurrence, CompanyRecurringOverridePattern,
    CompanyRecurringOverridesProjection,
};

use super::{CompanySurfacesClient, records};

const MAX_DECISION_EPISODES: usize = 24;
const MAX_RESPONSE_BYTES: usize = 512 * 1024;
const STORY_SCHEMA: &str = "hsm.company_os.decision_story.v1";

#[derive(Debug)]
struct Candidate {
    group_key: String,
    decision_key: String,
    recommended_option: String,
    selected_option: String,
    occurrence: CompanyRecurringOverrideOccurrence,
}

#[derive(Debug)]
struct PatternAccumulator {
    decision_key: String,
    recommended_option: String,
    selected_option: String,
    occurrences: Vec<CompanyRecurringOverrideOccurrence>,
}

impl CompanySurfacesClient {
    pub(super) async fn read_company_recurring_overrides(
        &self,
    ) -> Result<CompanyRecurringOverridesProjection, String> {
        let index = self.decision_get("decision-episodes").await?;
        let episode_ids = decision_episode_ids(&index)?;
        let mut stories = Vec::with_capacity(episode_ids.len());

        for episode_id in episode_ids {
            let story = self
                .decision_get(&format!("decision-episodes/{episode_id}/story"))
                .await?;
            stories.push((episode_id, story));
        }

        Ok(project_recurring_overrides(
            &self.config.company_id,
            stories,
        ))
    }

    /// This bounded reader deliberately avoids the general Company OS `get`
    /// helper: decision stories can contain long rationales and we should not
    /// accept an arbitrary-sized response merely to render a small review cue.
    async fn decision_get(&self, suffix: &str) -> Result<Value, String> {
        let mut response = self
            .auth(self.http.get(self.url(suffix)))
            .send()
            .await
            .map_err(|_| {
                "Could not connect to Company OS while reading decision evidence. Check that Company OS is running, then retry.".to_owned()
            })?;
        match response.status().as_u16() {
            200 => {}
            401 | 403 => {
                return Err(COMPANY_RECURRING_OVERRIDES_ACCESS_DENIED.into());
            }
            404 => return Err("Decision evidence is no longer available in this company".into()),
            _ => return Err("Company OS could not read decision evidence. Try again".into()),
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
        {
            return Err("Decision evidence is too large for the desktop reader".into());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "Company OS could not finish reading decision evidence".to_owned())?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err("Decision evidence is too large for the desktop reader".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes)
            .map_err(|_| "Company OS returned invalid decision evidence".to_owned())
    }
}

fn decision_episode_ids(index: &Value) -> Result<Vec<uuid::Uuid>, String> {
    let episodes = index
        .get("episodes")
        .and_then(Value::as_array)
        .ok_or_else(|| "Company OS returned an invalid decision index".to_owned())?;
    let mut ids = BTreeSet::new();
    for episode in episodes {
        let Some(id) = episode.get("episode_id").and_then(Value::as_str) else {
            continue;
        };
        if let Ok(id) = records::record_uuid(id) {
            ids.insert(id);
        }
    }
    Ok(ids.into_iter().take(MAX_DECISION_EPISODES).collect())
}

fn project_recurring_overrides(
    company_id: &str,
    stories: Vec<(uuid::Uuid, Value)>,
) -> CompanyRecurringOverridesProjection {
    let mut groups = BTreeMap::<String, PatternAccumulator>::new();
    let mut seen_episode_ids = BTreeSet::new();

    for (requested_episode_id, response) in stories {
        if !seen_episode_ids.insert(requested_episode_id) {
            continue;
        }
        let Some(candidate) = candidate_from_story(requested_episode_id, &response) else {
            continue;
        };
        let group = groups
            .entry(candidate.group_key)
            .or_insert_with(|| PatternAccumulator {
                decision_key: candidate.decision_key,
                recommended_option: candidate.recommended_option,
                selected_option: candidate.selected_option,
                occurrences: Vec::new(),
            });
        group.occurrences.push(candidate.occurrence);
    }

    let mut patterns = groups
        .into_iter()
        .filter_map(|(group_key, mut pattern)| {
            pattern
                .occurrences
                .sort_by(|left, right| right.opened_at.cmp(&left.opened_at));
            if pattern.occurrences.len() < 2 {
                return None;
            }
            let mature_outcome_episode_count = pattern
                .occurrences
                .iter()
                .filter(|item| item.has_mature_outcome_evidence)
                .count();
            Some(CompanyRecurringOverridePattern {
                id: format!(
                    "recurring-override:{:x}",
                    Sha256::digest(group_key.as_bytes())
                ),
                decision_key: pattern.decision_key,
                recommended_option: pattern.recommended_option,
                selected_option: pattern.selected_option,
                count: pattern.occurrences.len(),
                mature_outcome_episode_count,
                occurrences: pattern.occurrences,
            })
        })
        .collect::<Vec<_>>();
    patterns.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.id.cmp(&right.id))
    });

    CompanyRecurringOverridesProjection {
        schema: COMPANY_RECURRING_OVERRIDES_SCHEMA.into(),
        company_id: company_id.to_owned(),
        patterns,
    }
}

fn candidate_from_story(requested_episode_id: uuid::Uuid, response: &Value) -> Option<Candidate> {
    let story = response.get("story")?.as_object()?;
    if story.get("schema")?.as_str()? != STORY_SCHEMA {
        return None;
    }
    let decision_key_raw = story.get("decision_key")?.as_str()?;
    let decision_key = public_text(decision_key_raw, 240)?;
    let open = story.get("open")?.as_object()?;
    if records::record_uuid(open.get("episode_id")?.as_str()?).ok()? != requested_episode_id {
        return None;
    }
    let question = public_text(open.get("question")?.as_str()?, 600)?;
    let opened_at = normalized_time(open.get("opened_at")?.as_str()?)?;
    let resolution = story.get("resolution")?.as_object()?;
    let mode = resolution.get("mode")?.as_str()?;
    if !matches!(mode, "human" | "hybrid") {
        return None;
    }
    let selected_key_raw = resolution.get("option_key")?.as_str()?;
    let interventions = story.get("interventions")?.as_array()?;
    let intervention = interventions.iter().rev().find_map(|item| {
        let item = item.as_object()?;
        (item.get("kind")?.as_str()? == "override"
            && item.get("selected_option_key")?.as_str()? == selected_key_raw)
            .then_some(item)
    })?;
    let recommendations = story.get("recommendations")?.as_array()?;
    let recommended_key_raw = recommendations.iter().rev().find_map(|item| {
        let item = item.as_object()?;
        let option_key = item.get("option_key")?.as_str()?;
        (option_key != selected_key_raw).then_some(option_key)
    })?;
    let alternatives = story.get("open")?.get("alternatives")?.as_array()?;

    let recommended_option = option_label(alternatives, recommended_key_raw)?;
    let selected_option = option_label(alternatives, selected_key_raw)?;
    let reason = reason_for(intervention);
    let has_mature_outcome_evidence = story
        .get("outcomes")?
        .as_array()?
        .iter()
        .any(|outcome| outcome.get("status").and_then(Value::as_str) == Some("mature"));

    Some(Candidate {
        group_key: format!("{decision_key_raw}\u{1f}{recommended_key_raw}\u{1f}{selected_key_raw}"),
        decision_key,
        recommended_option,
        selected_option,
        occurrence: CompanyRecurringOverrideOccurrence {
            episode_id: requested_episode_id.to_string(),
            question,
            opened_at,
            reason,
            has_mature_outcome_evidence,
        },
    })
}

fn option_label(alternatives: &[Value], key: &str) -> Option<String> {
    let label = alternatives.iter().find_map(|item| {
        let item = item.as_object()?;
        (item.get("key")?.as_str()? == key)
            .then(|| item.get("label")?.as_str())
            .flatten()
    });
    public_text(label.unwrap_or(key), 160)
}

fn reason_for(intervention: &serde_json::Map<String, Value>) -> String {
    let missing_context_reason = intervention
        .get("missing_context")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|item| item.get("detail").and_then(Value::as_str))
        .and_then(|value| public_text(value, 480));
    if let Some(reason) = missing_context_reason {
        return reason;
    }
    let reason_codes = intervention
        .get("reason_codes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|value| public_text(value, 80))
        .map(|value| value.replace(['_', '-'], " "))
        .collect::<Vec<_>>();
    if !reason_codes.is_empty() {
        return reason_codes.join(" · ");
    }
    intervention
        .get("rationale")
        .and_then(Value::as_str)
        .and_then(|value| public_text(value, 480))
        .unwrap_or_else(|| "No reason was recorded.".into())
}

fn normalized_time(value: &str) -> Option<String> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|value| value.with_timezone(&Utc).to_rfc3339())
}

fn public_text(value: &str, max_chars: usize) -> Option<String> {
    let (value, _) = records::public_record_text(value, max_chars, false);
    (!value.trim().is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::company_surfaces::{CompanySurfacesConfig, CompanySurfacesRpc};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use zeron_rpc::{RpcReply, RpcService, methods};

    const COMPANY: &str = "00000000-0000-0000-0000-000000000001";
    const EPISODE_A: &str = "00000000-0000-0000-0000-000000000002";
    const EPISODE_B: &str = "00000000-0000-0000-0000-000000000003";

    fn story(episode_id: &str, mature: bool) -> Value {
        serde_json::json!({"story": {
            "schema": STORY_SCHEMA,
            "decision_key": "capacity:next-week",
            "open": {
                "episode_id": episode_id,
                "question": "Where should next week's capacity go?",
                "alternatives": [
                    {"key": "balanced", "label": "Balanced"},
                    {"key": "priority", "label": "Priority"}
                ],
                "opened_at": "2026-09-14T12:00:00Z"
            },
            "recommendations": [{"option_key": "balanced", "rationale": "Protect the planned mix."}],
            "interventions": [{
                "kind": "override", "selected_option_key": "priority",
                "rationale": "A customer escalated.", "reason_codes": ["missing_context"],
                "missing_context": [{"key": "customer_escalation", "detail": "A customer escalated."}]
            }],
            "resolution": {"option_key": "priority", "mode": "human"},
            "outcomes": if mature { vec![serde_json::json!({"status": "mature"})] } else { Vec::new() }
        }})
    }

    #[test]
    fn recurring_overrides_need_two_distinct_enacted_decisions() {
        let episode_a = records::record_uuid(EPISODE_A).unwrap();
        let episode_b = records::record_uuid(EPISODE_B).unwrap();
        let duplicate = project_recurring_overrides(
            COMPANY,
            vec![
                (episode_a, story(EPISODE_A, false)),
                (episode_a, story(EPISODE_A, false)),
            ],
        );
        assert!(duplicate.patterns.is_empty());

        let projection = project_recurring_overrides(
            COMPANY,
            vec![
                (episode_a, story(EPISODE_A, true)),
                (episode_b, story(EPISODE_B, false)),
            ],
        );
        assert_eq!(projection.patterns.len(), 1);
        let pattern = &projection.patterns[0];
        assert_eq!(pattern.recommended_option, "Balanced");
        assert_eq!(pattern.selected_option, "Priority");
        assert_eq!(pattern.count, 2);
        assert_eq!(pattern.mature_outcome_episode_count, 1);
        let rendered = serde_json::to_string(pattern).unwrap().to_ascii_lowercase();
        assert!(!rendered.contains("success"));
        assert!(!rendered.contains("improved"));
        assert!(!rendered.contains("roi"));
    }

    #[test]
    fn malformed_or_automated_stories_do_not_become_lessons() {
        let episode_a = records::record_uuid(EPISODE_A).unwrap();
        let episode_b = records::record_uuid(EPISODE_B).unwrap();
        let mut automated = story(EPISODE_A, false);
        automated["story"]["resolution"]["mode"] = serde_json::json!("automated");
        let mut mismatched = story(EPISODE_B, false);
        mismatched["story"]["open"]["episode_id"] = serde_json::json!(EPISODE_A);
        let projection = project_recurring_overrides(
            COMPANY,
            vec![(episode_a, automated), (episode_b, mismatched)],
        );
        assert!(projection.patterns.is_empty());
    }

    async fn fixture_read(
        responses: Vec<Value>,
    ) -> (Result<RpcReply, zeron_rpc::RpcError>, Vec<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let rpc = CompanySurfacesRpc::new(CompanySurfacesConfig {
            api_base: format!("http://{address}"),
            company_id: COMPANY.into(),
            api_bearer_token: Some("fixture-bearer".into()),
            principal_token: Some("fixture-principal".into()),
        });
        let server = async move {
            let mut requests = Vec::new();
            for body in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let count = socket.read(&mut buffer).await.unwrap();
                    assert!(
                        count > 0 && request.len() < 16_384,
                        "fixture request did not finish"
                    );
                    request.extend_from_slice(&buffer[..count]);
                }
                let body = body.to_string();
                socket
                    .write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
                    .await
                    .unwrap();
                requests.push(String::from_utf8(request).unwrap());
            }
            requests
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(
                rpc.handle(
                    methods::READ_COMPANY_RECURRING_OVERRIDES,
                    serde_json::json!({})
                ),
                server
            )
        })
        .await
        .expect("recurring overrides fixture timed out")
    }

    #[tokio::test]
    async fn rpc_reads_only_company_scoped_authenticated_decision_routes() {
        let (result, requests) = fixture_read(vec![
            serde_json::json!({"episodes": [{"episode_id": EPISODE_A}, {"episode_id": EPISODE_B}]}),
            story(EPISODE_A, false),
            story(EPISODE_B, false),
        ])
        .await;
        let RpcReply::Value(value) = result.unwrap() else {
            panic!("expected unary recurring overrides projection");
        };
        assert_eq!(requests.len(), 3);
        assert!(requests[0].starts_with(&format!(
            "GET /api/company/companies/{COMPANY}/decision-episodes HTTP/1.1\r\n"
        )));
        for (request, episode) in requests[1..].iter().zip([EPISODE_A, EPISODE_B]) {
            assert!(request.starts_with(&format!(
                "GET /api/company/companies/{COMPANY}/decision-episodes/{episode}/story HTTP/1.1\r\n"
            )));
            let headers = request.to_ascii_lowercase();
            assert!(headers.contains("authorization: bearer fixture-bearer\r\n"));
            assert!(headers.contains("x-hsm-principal-token: fixture-principal\r\n"));
        }
        let projection: CompanyRecurringOverridesProjection =
            serde_json::from_value(value).unwrap();
        assert_eq!(projection.schema, COMPANY_RECURRING_OVERRIDES_SCHEMA);
        assert_eq!(projection.company_id, COMPANY);
        assert_eq!(projection.patterns.len(), 1);
    }
}
