//! Vocabulary only. Choosing a view does not grant a permission or create a record.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) enum Kind {
    #[default]
    General,
    Property,
    Construction,
    Accounting,
}

impl Kind {
    pub(super) fn detect<'a>(titles: impl Iterator<Item = &'a str>) -> Self {
        let mut scores = [0u32; 3];
        for title in titles {
            let lower = title.to_lowercase();
            for (i, words) in [
                &[
                    "maintenance dispatch",
                    "tenant",
                    "property management",
                    "owner financial packet",
                    "locataire",
                    "gestion immobilière",
                ][..],
                &[
                    "construction",
                    "job site",
                    "change order",
                    "chantier",
                    "subcontractor",
                ],
                &[
                    "accounting",
                    "bookkeeping",
                    "reconciliation",
                    "comptabilité",
                    "rapprochement bancaire",
                ],
            ]
            .iter()
            .enumerate()
            {
                if words.iter().any(|word| lower.contains(word)) {
                    scores[i] += 1;
                }
            }
        }
        let [a, b, c] = scores;
        match () {
            _ if a > b && a > c => Self::Property,
            _ if b > a && b > c => Self::Construction,
            _ if c > a && c > b => Self::Accounting,
            _ => Self::General,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::General => "General operations",
            Self::Property => "Property management",
            Self::Construction => "Construction",
            Self::Accounting => "Accounting",
        }
    }

    pub(super) fn subject(self) -> &'static str {
        match self {
            Self::General => "Client or project",
            Self::Property => "Property or unit",
            Self::Construction => "Job site or contract",
            Self::Accounting => "Client or reporting period",
        }
    }

    pub(super) fn guidance(self) -> &'static str {
        match self {
            Self::General => "Identify the affected client or project and confirm the next owner.",
            Self::Property => "Check the relevant property, owner instructions and tenant impact.",
            Self::Construction => "Check the site, change order, schedule impact and contractor.",
            Self::Accounting => "Check the reporting period, amounts and supporting documents.",
        }
    }
}

/// Never promote an unattached human-review flag into a signed approval.
pub(super) fn proof_note(has_run: bool, has_receipt: bool) -> &'static str {
    match (has_run, has_receipt) {
        (_, true) => "Receipt linked · check what was recorded",
        (true, false) => "Run linked · check its outcome in Workflows",
        _ => "No execution evidence linked to this task",
    }
}

pub(crate) fn passage(text: &str, number: usize) -> Option<&str> {
    text.lines().nth(number.checked_sub(1)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn vocabulary_adapts_to_business_work() {
        assert_eq!(
            Kind::detect(
                [
                    "Maintenance dispatch & follow-up",
                    "Owner financial packet review"
                ]
                .into_iter()
            ),
            Kind::Property
        );
        assert_eq!(
            Kind::detect(["Suivi de chantier"].into_iter()),
            Kind::Construction
        );
        assert_eq!(
            Kind::detect(["Bank reconciliation"].into_iter()),
            Kind::Accounting
        );
        assert_eq!(
            Kind::detect(["Job site", "Bookkeeping"].into_iter()),
            Kind::General
        );
    }
    #[test]
    fn proof_requires_a_real_reference() {
        assert!(proof_note(false, false).starts_with("No execution"));
        assert!(proof_note(true, false).starts_with("Run linked"));
    }
    #[test]
    fn cites_only_the_requested_line() {
        assert_eq!(passage("A\r\nB\nC", 2), Some("B"));
        assert_eq!(passage("A", 0), None);
        assert_eq!(passage("A", 2), None);
    }
}
