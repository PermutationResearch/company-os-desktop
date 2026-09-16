use super::*;

pub(super) fn safe(text: &str, max: usize) -> bool {
    text.chars().count() <= max
        && !text.contains('\0')
        && text.lines().all(|line| sanitize_public_text(line) == line)
        && !text.contains("[redacted by Company OS]")
}

pub(super) fn slug(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 96
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(super) fn skill_ref(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 192
        && safe(text, 192)
        && !text.starts_with('/')
        && !text.contains('\\')
        && text
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

pub(super) fn validate_draft(draft: &AgentBlueprint) -> Result<(), String> {
    if draft.name.is_empty()
        || draft.name.len() > 128
        || !draft
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        || draft.title.trim().is_empty()
        || !safe(&draft.title, 160)
        || !safe(&draft.instructions, 8_000)
        || draft.instructions.trim().is_empty()
        || draft.outcomes.len() > 12
        || draft.boundaries.len() > 12
        || draft
            .outcomes
            .iter()
            .chain(&draft.boundaries)
            .any(|v| v.trim().is_empty() || !safe(v, 240))
        || draft.skill_refs.len() > 24
        || draft.new_skills.len() > 6
        || draft.account_needs.len() > 12
        || draft
            .budget_monthly_cents
            .is_some_and(|v| !(0..=100_000_000).contains(&v))
        || draft
            .reports_to
            .as_ref()
            .is_some_and(|v| records::record_uuid(v).is_err())
    {
        return Err("Keep a clear job title, instructions and a small set of skills and deliverables within the editor limits.".into());
    }
    let mut refs = std::collections::HashSet::new();
    for skill in &draft.skill_refs {
        if !skill_ref(skill) || !refs.insert(skill) {
            return Err("Use unique skill names from the available library.".into());
        }
    }
    for skill in &draft.new_skills {
        if !slug(&skill.slug)
            || !refs.insert(&skill.slug)
            || skill.name.trim().is_empty()
            || !safe(&skill.name, 160)
            || skill.description.trim().is_empty()
            || !safe(&skill.description, 600)
            || skill.body.trim().is_empty()
            || !safe(&skill.body, 8_000)
        {
            return Err(
                "Each new skill needs a unique name, description and reviewable instructions."
                    .into(),
            );
        }
    }
    if draft
        .account_needs
        .iter()
        .any(|n| n.service.trim().is_empty() || !safe(&n.service, 96) || !safe(&n.reason, 240))
    {
        return Err("Keep account requirements short and free of credentials.".into());
    }
    if briefing(draft).chars().count() > 8_000 {
        return Err(
            "Shorten the combined instructions, outcomes and operating limits to 8,000 characters."
                .into(),
        );
    }
    Ok(())
}

/// These sections become actual working instructions, not UI-only fields.
pub(super) fn briefing(draft: &AgentBlueprint) -> String {
    let mut result = draft.instructions.trim().to_owned();
    for (heading, values) in [
        ("Expected outcomes", &draft.outcomes),
        ("Operating limits", &draft.boundaries),
    ] {
        if !values.is_empty() {
            result.push_str(&format!("\n\n## {heading}\n"));
            result.push_str(
                &values
                    .iter()
                    .map(|v| format!("- {v}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
    }
    if !draft.account_needs.is_empty() {
        result.push_str("\n\n## Account requirements\nUse only connected accounts and approved tools. Ask for setup when access is missing.\n");
        result.push_str(
            &draft
                .account_needs
                .iter()
                .map(|v| format!("- {}: {}", v.service, v.reason))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    result
}

pub(super) fn digest(draft: &AgentBlueprint, materials: &[BuilderSkill]) -> String {
    let selected: Vec<_> = materials
        .iter()
        .map(|s| (&s.slug, &s.content_sha256))
        .collect();
    hash(&serde_json::to_string(&(draft, selected)).unwrap_or_default())
}

pub(super) fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub(super) fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}
