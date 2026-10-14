use super::layout::{change_label, format_value, nice_range};
use super::spec::{self, ChartKind, ValueFormat};
use super::table_chart::{Cell, Kind, Unit, choose, parse_cell};

fn table(columns: &[&str], rows: &[&[&str]]) -> (Vec<String>, Vec<Vec<String>>) {
    (
        columns.iter().map(|c| (*c).to_owned()).collect(),
        rows.iter()
            .map(|row| row.iter().map(|c| (*c).to_owned()).collect())
            .collect(),
    )
}

/// The chooser's answer, with its chart checked against the fence rules.
fn kind_of(columns: &[&str], rows: &[&[&str]]) -> (Kind, Option<spec::ChartSpec>) {
    let (columns, rows) = table(columns, rows);
    let (kind, chart) = choose(&columns, &rows);
    assert_eq!(
        kind == Kind::None,
        chart.is_none(),
        "{kind:?} and its chart disagree"
    );
    if let Some(chart) = &chart {
        spec::validate(chart).unwrap_or_else(|e| panic!("{kind:?} chart is invalid: {e}"));
    }
    (kind, chart)
}

fn number(cell: Cell) -> (f64, Unit) {
    match cell {
        Cell::Number { value, unit, .. } => (value, unit),
        other => panic!("expected a number, got {other:?}"),
    }
}

#[test]
fn cells_read_their_units() {
    let close = |raw: &str, want: f64, unit: Unit| {
        let (value, got) = number(parse_cell(raw));
        assert!(
            (value - want).abs() < 1e-6 * want.abs().max(1.0),
            "{raw}: {value}"
        );
        assert_eq!(got, unit, "{raw}");
    };
    close("7m 48s", 468.0, Unit::Duration);
    close("5m14s", 314.0, Unit::Duration);
    close("10,176s", 10_176.0, Unit::Duration);
    close("120 ms", 0.12, Unit::Duration);
    close("1.5 min", 90.0, Unit::Duration);
    close("**41 s**", 41.0, Unit::Duration);
    close("33%", 33.0, Unit::Percent);
    close("\u{2212}0.4%", -0.4, Unit::Percent);
    close("$0.30", 0.30, Unit::Currency('$'));
    close("-$1.2M", -1.2e6, Unit::Currency('$'));
    close("8.9 GB", 8.9e9, Unit::Bytes);
    close("809 MB", 809e6, Unit::Bytes);
    close("1.36M", 1.36e6, Unit::Plain(String::new()));
    close("4.2k/s", 4200.0, Unit::Plain("/s".into()));
    close("23×", 23.0, Unit::Plain("×".into()));
    close("1,232", 1232.0, Unit::Plain(String::new()));
    match parse_cell("12/12") {
        Cell::Number {
            value,
            unit: Unit::Score,
            total: Some(total),
        } => assert_eq!((value, total), (12.0, 12.0)),
        other => panic!("12/12 is a score, got {other:?}"),
    }
    for text in [
        "0.7.0",
        "2026-10-13",
        "Opus 4.8",
        "7m 48s → 5m 14s",
        "3 files changed",
    ] {
        assert_eq!(parse_cell(text), Cell::Text, "{text}");
    }
    for missing in ["", "-", "—", "n/a"] {
        assert_eq!(parse_cell(missing), Cell::Missing, "{missing:?}");
    }
}

#[test]
fn one_measure_across_categories_is_a_bar() {
    let (kind, chart) = kind_of(
        &["File", "Edits"],
        &[
            &["ChatView.tsx", "68"],
            &["MessagesTimeline.tsx", "51"],
            &["ws.ts", "45"],
            &["Sidebar.tsx", "42"],
        ],
    );
    assert_eq!(kind, Kind::Bar);
    assert_eq!(chart.unwrap().subtitle.as_deref(), Some("Edits by File"));
}

#[test]
fn two_and_three_same_unit_measures_pair_and_group() {
    let (paired, _) = kind_of(
        &["Model", "p50", "p99"],
        &[
            &["Gemini 3 Flash", "120 ms", "410 ms"],
            &["Grok Code Fast", "95 ms", "380 ms"],
            &["Kimi K2", "210 ms", "1.2 s"],
        ],
    );
    assert_eq!(paired, Kind::Paired);
    let (grouped, chart) = kind_of(
        &["Harness", "Turns", "Interrupts", "Subagents"],
        &[
            &["Claude Code", "1219", "35", "134"],
            &["Codex", "954", "26", "62"],
        ],
    );
    assert_eq!(grouped, Kind::Grouped);
    let Some(ChartKind::Grouped(bars)) = chart.map(|c| c.kind) else {
        panic!("grouped bars expected")
    };
    assert_eq!(bars.series.len(), 3);
}

#[test]
fn ordered_rows_draw_a_line() {
    let (kind, _) = kind_of(
        &["Date", "Turns"],
        &[
            &["2026-10-01", "120"],
            &["2026-10-02", "180"],
            &["2026-10-03", "150"],
            &["2026-10-04", "210"],
        ],
    );
    assert_eq!(kind, Kind::Line);
    let (threads, _) = kind_of(
        &["Threads", "Wall time"],
        &[
            &["1", "41 s"],
            &["2", "23 s"],
            &["4", "14 s"],
            &["8", "11 s"],
        ],
    );
    assert_eq!(threads, Kind::Line, "numbers stepping up order the rows");
}

#[test]
fn wide_same_unit_matrices_are_heatmaps() {
    let (kind, _) = kind_of(
        &["Day", "9a", "10a", "11a", "12p", "1p"],
        &[
            &["Mon", "3", "9", "12", "4", "7"],
            &["Tue", "5", "11", "14", "6", "9"],
            &["Wed", "2", "8", "10", "3", "6"],
        ],
    );
    assert_eq!(kind, Kind::Heatmap);
    let week: Vec<&[&str]> = vec![
        &["Mon", "3", "9", "12", "4", "7"],
        &["Tue", "5", "11", "14", "6", "9"],
        &["Wed", "2", "8", "10", "3", "6"],
        &["Thu", "4", "10", "13", "5", "8"],
    ];
    assert_eq!(
        kind_of(&["Day", "9a", "10a", "11a", "12p", "1p"], &week).0,
        Kind::Heatmap,
        "five series over days stay a matrix, not five lines"
    );
}

#[test]
fn mixed_units_split_into_multiples() {
    let (kind, chart) = kind_of(
        &["Model", "p50", "p99", "Cost"],
        &[
            &["Gemini 3 Flash", "120 ms", "410 ms", "$0.30"],
            &["Grok Code Fast", "95 ms", "380 ms", "$0.20"],
            &["Kimi K2", "210 ms", "1.2 s", "$0.60"],
        ],
    );
    assert_eq!(kind, Kind::Multiples);
    let Some(ChartKind::Multiples(multiples)) = chart.map(|c| c.kind) else {
        panic!("multiples expected")
    };
    assert_eq!(multiples.panels.len(), 3);
    assert_eq!(
        multiples.panels[2].labels[0], "$0.30",
        "cells keep their written text"
    );
}

#[test]
fn parts_of_one_whole_are_shares() {
    let (single, _) = kind_of(
        &["Effort", "Share"],
        &[
            &["low", "4%"],
            &["medium", "23%"],
            &["high", "55%"],
            &["xhigh", "18%"],
        ],
    );
    assert_eq!(single, Kind::Share);
    let (rows, _) = kind_of(
        &["Harness", "low", "medium", "high"],
        &[
            &["Claude Code", "5%", "40%", "55%"],
            &["Codex", "11%", "50%", "39%"],
        ],
    );
    assert_eq!(
        rows,
        Kind::Share,
        "each row split into parts summing to 100%"
    );
}

#[test]
fn signed_changes_diverge() {
    let (kind, _) = kind_of(
        &["Module", "Δ lines"],
        &[
            &["engine", "+412"],
            &["ui", "-980"],
            &["proto", "-120"],
            &["rpc", "+36"],
        ],
    );
    assert_eq!(kind, Kind::Diverging);
}

#[test]
fn two_measures_in_different_units_scatter_when_there_are_enough_points() {
    let (kind, _) = kind_of(
        &["Job", "Wall time", "Peak memory"],
        &[
            &["a", "41 s", "1.2 GB"],
            &["b", "93 s", "2.4 GB"],
            &["c", "60 s", "1.9 GB"],
            &["d", "120 s", "3.1 GB"],
            &["e", "75 s", "2.0 GB"],
            &["f", "33 s", "0.9 GB"],
        ],
    );
    assert_eq!(kind, Kind::Scatter);
}

#[test]
fn metric_rows_against_a_baseline_are_change_factors() {
    // The build-cache comparison: each row its own unit, two columns.
    let (kind, chart) = kind_of(
        &["", "0.7.0 cold", "0.7.1 warm"],
        &[
            &["Wall time", "7m 48s", "5m 14s"],
            &["CPU time (user)", "10,176s", "5,131s"],
            &["Build units", "935", "40"],
            &["Avg threads busy (of 40)", "22.6", "16.8"],
            &["Peak memory (one process)", "8.9 GB", "9.1 GB"],
            &["tern binary", "809 MB", "810 MB"],
        ],
    );
    assert_eq!(kind, Kind::Change);
    let Some(ChartKind::Change(change)) = chart.map(|c| c.kind) else {
        panic!("change expected")
    };
    let labels: Vec<String> = change
        .rows
        .iter()
        .map(|row| change_label(row.base, row.value).unwrap())
        .collect();
    assert_eq!(labels, ["-33%", "-50%", "23× less", "-26%", "+2%", "same"]);
    assert_eq!(change.rows[0].base_text.as_deref(), Some("7m 48s"));
}

#[test]
fn scores_out_of_a_total_are_progress() {
    let (kind, _) = kind_of(
        &["Suite", "Passed"],
        &[
            &["parser", "12/12"],
            &["charts", "9/11"],
            &["render", "30/34"],
        ],
    );
    assert_eq!(kind, Kind::Progress);
}

#[test]
fn tables_not_worth_charting_get_none() {
    // Settings: no measures.
    assert_eq!(
        kind_of(
            &["Flag", "Default"],
            &[&["--fast", "true"], &["--json", "false"]]
        )
        .0,
        Kind::None
    );
    // Identifiers and constants are not measures.
    assert_eq!(
        kind_of(
            &["Service", "Port", "Replicas"],
            &[
                &["api", "8080", "2"],
                &["web", "3000", "2"],
                &["db", "5432", "2"]
            ],
        )
        .0,
        Kind::None
    );
    // Two bars say nothing the table doesn't.
    assert_eq!(
        kind_of(&["Model", "Score"], &[&["a", "71"], &["b", "64"]]).0,
        Kind::None
    );
    // A summary row is dropped, not drawn as the biggest bar.
    let (kind, chart) = kind_of(
        &["Team", "Tickets"],
        &[
            &["infra", "12"],
            &["web", "30"],
            &["data", "7"],
            &["**Total**", "49"],
        ],
    );
    assert_eq!(kind, Kind::Bar);
    let Some(ChartKind::Bar(bar)) = chart.map(|c| c.kind) else {
        panic!("bar expected")
    };
    assert_eq!(bar.categories, ["infra", "web", "data"]);
}

#[test]
fn new_fence_types_parse_and_validate() {
    for source in [
        r#"{"type":"grouped","categories":["a","b"],"series":[{"name":"x","values":[1,2]},{"name":"y","values":[3,4]}]}"#,
        r#"{"type":"diverging","categories":["a","b"],"series":[{"name":"Δ","values":[-1,2],"labels":["-1","+2"]}]}"#,
        r#"{"type":"scatter","points":[{"label":"a","x":1,"y":2}],"xLabel":"time","yFormat":"bytes"}"#,
        r#"{"type":"change","baseLabel":"before","valueLabel":"after","rows":[{"label":"wall","base":468,"value":314,"baseText":"7m 48s"}]}"#,
        r#"{"type":"progress","items":[{"label":"parser","value":12,"total":12}]}"#,
        r#"{"type":"multiples","panels":[{"title":"p50","categories":["a"],"values":[120],"valueFormat":"duration"}]}"#,
    ] {
        spec::parse(source).unwrap_or_else(|e| panic!("{source}: {e}"));
    }
    let two_series = r#"{"type":"diverging","categories":["a"],"series":[{"name":"x","values":[1]},{"name":"y","values":[2]}]}"#;
    assert!(
        spec::parse(two_series)
            .unwrap_err()
            .contains("exactly one series")
    );
    let no_total = r#"{"type":"progress","items":[{"label":"x","value":1,"total":0}]}"#;
    assert!(
        spec::parse(no_total)
            .unwrap_err()
            .contains("positive total")
    );
}

#[test]
fn formats_read_like_the_table() {
    assert_eq!(format_value(8.9e9, ValueFormat::Bytes), "8.9 GB");
    assert_eq!(format_value(812.0, ValueFormat::Bytes), "812 B");
    assert_eq!(nice_range(-980.0, 412.0, 4), (-1000.0, 500.0, 500.0));
    assert_eq!(
        change_label(0.0, 5.0),
        None,
        "a factor needs a positive baseline"
    );
    assert_eq!(change_label(10.0, 45.0).as_deref(), Some("4.5× more"));
}
