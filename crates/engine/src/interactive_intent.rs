pub(crate) fn benefits_from_openui(prompt: &str) -> bool {
    let normalized = prompt.to_lowercase();
    let words: Vec<&str> = normalized
        .split(|character: char| !(character.is_alphanumeric() || character == '-'))
        .filter(|word| !word.is_empty())
        .collect();
    let has = |choices: &[&str]| words.iter().any(|word| choices.contains(word));

    let itinerary = has(&["plan", "suggest", "build", "create", "map", "organize"])
        && has(&[
            "trip",
            "itinerary",
            "travel",
            "route",
            "day",
            "weekend",
            "sightseeing",
        ]);
    let comparison = has(&["compare", "comparison", "versus", "vs"]);
    let calculation = has(&["calculate", "calculator", "estimate", "split", "budget"])
        && has(&[
            "bill",
            "tip",
            "cost",
            "price",
            "pricing",
            "budget",
            "seats",
            "calculator",
        ]);
    let spatial = has(&[
        "3d",
        "three-dimensional",
        "pitch",
        "roll",
        "yaw",
        "spatial",
        "geometry",
    ]) && has(&[
        "explain",
        "show",
        "model",
        "demonstrate",
        "explore",
        "understand",
        "how",
    ]);
    let custom_tool = has(&["interactive", "simulator", "sliders", "calculator"])
        && has(&["make", "build", "create", "show", "give", "design"]);
    itinerary || comparison || calculation || spatial || custom_tool
}

#[cfg(test)]
mod tests {
    use super::benefits_from_openui;

    #[test]
    fn common_requests_can_select_an_interactive_answer_without_visual_words() {
        for prompt in [
            "Plan a day in San Francisco",
            "Suggest a weekend itinerary in Toronto",
            "Compare the plans for our team",
            "Split a bill with tip for four people",
            "Estimate the monthly cost as seats change",
            "Explain pitch, roll, and yaw in 3D",
            "Make an interactive calculator for the budget",
        ] {
            assert!(benefits_from_openui(prompt), "{prompt}");
        }
    }

    #[test]
    fn ordinary_work_does_not_receive_the_large_visual_catalog() {
        for prompt in [
            "Fix the build failure",
            "Summarize the meeting notes",
            "Create a table in Postgres",
            "Review the route handler for bugs",
            "Make the app portable",
            "Estimate whether this claim is true",
        ] {
            assert!(!benefits_from_openui(prompt), "{prompt}");
        }
    }
}
