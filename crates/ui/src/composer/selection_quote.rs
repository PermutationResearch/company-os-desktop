//! Draft-only excerpt formatting. Keep source text visually separate from the
//! operator's own instructions, including when the passage spans paragraphs.
pub(super) fn excerpt(has_draft: bool, passage: &str) -> String {
    let mut text = if has_draft {
        "\n\nQuoted context".to_owned()
    } else {
        "What does this passage mean for our work?".to_owned()
    };
    text.push('\n');
    for line in passage.lines() {
        text.push_str("\n> ");
        text.push_str(line);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::excerpt;

    #[test]
    fn an_existing_question_keeps_its_text_and_all_source_lines_are_quoted() {
        let mut draft = "Do these dates match?".to_owned();
        draft.push_str(&excerpt(true, "Café\r\n\r\nNext week"));
        assert_eq!(
            draft,
            "Do these dates match?\n\nQuoted context\n\n> Café\n> \n> Next week"
        );
    }

    #[test]
    fn an_empty_draft_gets_a_question_before_the_selected_text() {
        assert_eq!(
            excerpt(false, "Tenant request"),
            "What does this passage mean for our work?\n\n> Tenant request"
        );
    }
}
