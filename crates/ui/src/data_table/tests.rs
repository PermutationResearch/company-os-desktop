use gpui::SharedString;

use super::sort::next_sort;
use super::{Cell, Column, Row, Tone, ordered};

fn keys(rows: &[Row], order: &[usize]) -> Vec<String> {
    order.iter().map(|ix| rows[*ix].key.to_string()).collect()
}

fn sort(key: &'static str, rising: bool) -> Vec<(SharedString, bool)> {
    vec![(key.into(), rising)]
}

fn people() -> (Vec<Column>, Vec<Row>) {
    let columns = vec![
        Column::new("name", "Name"),
        Column::new("owner", "Owner").placeholder("Unassigned"),
        Column::new("hours", "Hours").end(),
    ];
    let rows = vec![
        Row::new(
            "a",
            [
                "Ada".into(),
                Cell::from(Some("zed".to_string())),
                3.0.into(),
            ],
        ),
        Row::new("b", ["bea".into(), Cell::from(None::<String>), 12.0.into()]),
        Row::new(
            "c",
            ["Cy".into(), Cell::from(Some("amy".to_string())), 3.0.into()],
        ),
    ];
    (columns, rows)
}

#[test]
fn a_press_replaces_the_sort_and_shift_joins_it() {
    let a = SharedString::from("a");
    let b = SharedString::from("b");
    assert_eq!(next_sort(&[], &a, false), [(a.clone(), true)]);
    assert_eq!(
        next_sort(&[(a.clone(), true)], &b, true),
        [(a.clone(), true), (b.clone(), true)]
    );
    assert_eq!(
        next_sort(&[(a.clone(), true), (b.clone(), true)], &a, true),
        [(a.clone(), false), (b.clone(), true)]
    );
    assert_eq!(
        next_sort(&[(a.clone(), false), (b.clone(), true)], &a, true),
        [(b.clone(), true)],
        "the third press takes a column out of the sort"
    );
    assert_eq!(
        next_sort(&[(a.clone(), true), (b.clone(), true)], &b, false),
        [(b, false)],
        "a plain press replaces a joined sort"
    );
}

#[test]
fn words_sort_without_case_and_ties_keep_incoming_order() {
    let (columns, rows) = people();
    assert_eq!(
        keys(&rows, &ordered(&rows, &columns, &sort("name", true))),
        ["a", "b", "c"]
    );
    assert_eq!(
        keys(&rows, &ordered(&rows, &columns, &sort("name", false))),
        ["c", "b", "a"]
    );
    assert_eq!(
        keys(&rows, &ordered(&rows, &columns, &sort("hours", true))),
        ["a", "c", "b"],
        "equal hours keep the order the rows came in"
    );
}

#[test]
fn empty_cells_sort_last_in_both_directions() {
    let (columns, rows) = people();
    assert_eq!(
        keys(&rows, &ordered(&rows, &columns, &sort("owner", true))),
        ["c", "a", "b"]
    );
    assert_eq!(
        keys(&rows, &ordered(&rows, &columns, &sort("owner", false))),
        ["a", "c", "b"],
        "an unassigned row stays at the bottom when the sort flips"
    );
}

#[test]
fn ranked_tags_sort_by_rank_not_label() {
    let columns = vec![Column::new("priority", "P")];
    let rows: Vec<Row> = [("low", "P3", 3.0), ("crit", "P0", 0.0), ("high", "P1", 1.0)]
        .into_iter()
        .map(|(key, label, rank)| Row::new(key, [Cell::tag(label, Tone::Neutral).ranked(rank)]))
        .collect();
    let mut all = rows.clone();
    all.push(Row::new("unset", [Cell::Empty]));
    assert_eq!(
        keys(&all, &ordered(&all, &columns, &sort("priority", true))),
        ["crit", "high", "low", "unset"]
    );
    assert_eq!(
        keys(&all, &ordered(&all, &columns, &sort("priority", false))),
        ["low", "high", "crit", "unset"]
    );
}

#[test]
fn unknown_and_unsortable_keys_leave_the_incoming_order() {
    let columns = vec![Column::new("name", "Name").unsorted()];
    let rows = vec![Row::new("b", ["b".into()]), Row::new("a", ["a".into()])];
    assert_eq!(
        keys(&rows, &ordered(&rows, &columns, &sort("name", true))),
        ["b", "a"]
    );
    assert_eq!(
        keys(&rows, &ordered(&rows, &columns, &sort("missing", true))),
        ["b", "a"]
    );
}

#[test]
#[should_panic(expected = "only a tag cell takes a rank")]
fn only_tags_take_a_rank() {
    let _ = Cell::from("text").ranked(1.0);
}
