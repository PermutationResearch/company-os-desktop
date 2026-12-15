use super::{DateTime, Deserialize, Serialize, Utc, Value, sanitize_public_text};

pub const CARD_KINDS: [&str; 6] = [
    "customers",
    "tickets",
    "orders",
    "suppliers",
    "invoices",
    "products",
];

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BusinessCards {
    pub company_id: String,
    pub partial: bool,
    pub cards: Vec<BusinessCard>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BusinessCard {
    pub kind: String,
    pub title: String,
    pub status: Option<String>,
    pub detail: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
}

fn compact(value: &Value) -> Option<String> {
    let s = value.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    Some(
        sanitize_public_text(s)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(96)
            .collect(),
    )
}

/// Display only a few recent records, without contact details, raw IDs,
/// customer references, or unrelated provider-specific columns.
pub fn project_business_cards(kind: &str, response: &Value) -> Option<Vec<BusinessCard>> {
    if !CARD_KINDS.contains(&kind) || response["entity_kind"] != kind {
        return None;
    }
    Some(
        response["rows"]
            .as_array()?
            .iter()
            .filter_map(|row| {
                let label = |field| compact(&row[field]);
                let (title, detail) = match kind {
                    "customers" => (
                        label("name")?,
                        label("segment").map(|v| format!("Segment · {v}")),
                    ),
                    "tickets" => (
                        label("subject")?,
                        label("priority").map(|v| format!("Priority · {v}")),
                    ),
                    "products" => (
                        label("name")?,
                        label("category").map(|v| format!("Category · {v}")),
                    ),
                    "suppliers" => (
                        label("name")?,
                        row["risk_score"]
                            .as_number()
                            .map(|v| format!("Risk score · {v}")),
                    ),
                    "orders" | "invoices" => (
                        label("external_id")?,
                        row["total_amount"]
                            .as_number()
                            .and_then(|v| label("currency").map(|c| format!("Total · {v} {c}"))),
                    ),
                    _ => return None,
                };
                Some(BusinessCard {
                    kind: kind.to_owned(),
                    title,
                    status: label("status"),
                    detail,
                    updated_at: row["updated_at"]
                        .as_str()
                        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                        .map(|t| t.to_utc()),
                })
            })
            .take(5)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn business_cards_include_only_matching_display_fields() {
        let response = json!({"entity_kind":"tickets","rows":[{"subject":"Heat\nrepair","priority":"high",
            "status":"open","email":"private","customer_external_id":"private","sentiment":"private","name":"private"}]});
        assert!(project_business_cards("customers", &response).is_none());
        let cards = project_business_cards("tickets", &response).unwrap();
        assert_eq!(cards[0].title, "Heat repair");
        assert_eq!(cards[0].detail.as_deref(), Some("Priority · high"));
        assert!(!serde_json::to_string(&cards).unwrap().contains("private"));
    }

    #[test]
    fn business_cards_preserve_invoice_amounts_and_bound_rows() {
        let rows = vec![json!({"external_id":"INV-1","total_amount":0,"currency":"CAD"}); 10];
        let cards =
            project_business_cards("invoices", &json!({"entity_kind":"invoices","rows":rows}))
                .unwrap();
        assert_eq!(cards.len(), 5);
        assert_eq!(cards[0].detail.as_deref(), Some("Total · 0 CAD"));
    }
}
