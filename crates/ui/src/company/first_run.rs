//! Guided Company OS first run.
//!
//! The renderer never advances a step from local button clicks. Every phase is
//! derived from the engine's sanitized projection of Company OS authority and
//! setup-readiness receipts.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FirstRunStage {
    Company,
    Identity,
    Model,
    ProofTask,
    Receipt,
    Complete,
}

impl FirstRunStage {
    pub(crate) fn rank(self) -> usize {
        match self {
            Self::Company => 0,
            Self::Identity => 1,
            Self::Model => 2,
            Self::ProofTask => 3,
            Self::Receipt => 4,
            Self::Complete => 5,
        }
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FirstRunEvidence {
    #[serde(default)]
    pub company_id: Option<String>,
    #[serde(default)]
    pub company_name: Option<String>,
    #[serde(default)]
    pub principal_active: bool,
    #[serde(default)]
    pub model_ready: bool,
    #[serde(default)]
    pub proof_run_id: Option<String>,
    #[serde(default)]
    pub receipt_id: Option<String>,
    #[serde(default)]
    pub issue_code: Option<String>,
    /// The specific reason behind `issue_code`, shown under the recovery card.
    #[serde(default)]
    pub issue_detail: Option<String>,
}

impl FirstRunEvidence {
    /// A verified company identity means the normal workspace is usable even
    /// when optional first-run work such as model setup or the proof task is
    /// still pending. Company access is never inferred from a local click:
    /// `company_name` is populated only after the server accepts the principal.
    pub(crate) fn has_authorized_company(&self) -> bool {
        self.company_id.as_deref().is_some_and(|id| !id.is_empty())
            && self.principal_active
            && self
                .company_name
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty())
    }

    pub(crate) fn stage(&self) -> FirstRunStage {
        if self.company_id.as_deref().is_none_or(str::is_empty) {
            return FirstRunStage::Company;
        }
        if !self.principal_active {
            return FirstRunStage::Identity;
        }
        if !self.model_ready {
            return FirstRunStage::Model;
        }
        if self.proof_run_id.as_deref().is_none_or(str::is_empty) {
            return FirstRunStage::ProofTask;
        }
        if self.receipt_id.as_deref().is_none_or(str::is_empty) {
            return FirstRunStage::Receipt;
        }
        FirstRunStage::Complete
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guided_path_requires_server_evidence() {
        let cases = [
            (FirstRunEvidence::default(), FirstRunStage::Company),
            (
                FirstRunEvidence {
                    company_id: Some("018f8518-c9f8-7d81-a6e5-9c1786b7586a".into()),
                    ..Default::default()
                },
                FirstRunStage::Identity,
            ),
            (
                FirstRunEvidence {
                    company_id: Some("018f8518-c9f8-7d81-a6e5-9c1786b7586a".into()),
                    principal_active: true,
                    ..Default::default()
                },
                FirstRunStage::Model,
            ),
            (
                FirstRunEvidence {
                    company_id: Some("018f8518-c9f8-7d81-a6e5-9c1786b7586a".into()),
                    principal_active: true,
                    model_ready: true,
                    ..Default::default()
                },
                FirstRunStage::ProofTask,
            ),
            (
                FirstRunEvidence {
                    company_id: Some("018f8518-c9f8-7d81-a6e5-9c1786b7586a".into()),
                    principal_active: true,
                    model_ready: true,
                    proof_run_id: Some("51d2e9a5-6f5c-4ddc-8c67-8f0be3454431".into()),
                    ..Default::default()
                },
                FirstRunStage::Receipt,
            ),
            (
                FirstRunEvidence {
                    company_id: Some("018f8518-c9f8-7d81-a6e5-9c1786b7586a".into()),
                    principal_active: true,
                    model_ready: true,
                    proof_run_id: Some("51d2e9a5-6f5c-4ddc-8c67-8f0be3454431".into()),
                    receipt_id: Some("run:51d2e9a5-6f5c-4ddc-8c67-8f0be3454431".into()),
                    ..Default::default()
                },
                FirstRunStage::Complete,
            ),
        ];

        for (evidence, expected) in cases {
            assert_eq!(evidence.stage(), expected);
        }
    }

    #[test]
    fn later_evidence_cannot_skip_an_earlier_authority_step() {
        let evidence = FirstRunEvidence {
            company_id: None,
            principal_active: false,
            model_ready: true,
            proof_run_id: Some("51d2e9a5-6f5c-4ddc-8c67-8f0be3454431".into()),
            receipt_id: Some("run:51d2e9a5-6f5c-4ddc-8c67-8f0be3454431".into()),
            ..Default::default()
        };

        assert_eq!(evidence.stage(), FirstRunStage::Company);
    }

    #[test]
    fn verified_company_opens_workspace_without_model_or_proof() {
        let mut evidence = FirstRunEvidence {
            company_id: Some("018f8518-c9f8-7d81-a6e5-9c1786b7586a".into()),
            principal_active: true,
            company_name: Some("Acme".into()),
            issue_code: Some("model_not_ready".into()),
            ..Default::default()
        };
        assert!(evidence.has_authorized_company());
        evidence.company_name = None;
        assert!(!evidence.has_authorized_company());
        evidence.company_name = Some("Acme".into());
        evidence.principal_active = false;
        assert!(!evidence.has_authorized_company());
    }
}
