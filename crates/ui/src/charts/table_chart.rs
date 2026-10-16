//! A chart for a Markdown table in a reply, chosen locally.
//!
//! Every cell is read for a number and its unit (`7m 48s`, `33%`, `$0.30`,
//! `8.9 GB`, `4.2k/s`, `12/12`). The first text column labels the rows; the
//! other numeric columns are the measures. From their count, units and signs
//! [`choose`] picks one of twelve answers, `none` included, and gates out
//! tables not worth drawing: too few rows, constants, identifiers, settings.
//! Pure: no I/O, no model call.

use super::spec::{
    BarSpec, ChangeRow, ChangeSpec, ChartKind, ChartSpec, HeatmapSpec, MAX_PANELS, MultiplesSpec,
    Panel, ProgressItem, ProgressSpec, ScatterPoint, ScatterSpec, Series, SeriesSpec, ValueFormat,
};

/// The twelve answers a table can get.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One measure across categories.
    Bar,
    /// Two same-unit measures: before/after, A vs B.
    Paired,
    /// Three or four same-unit measures.
    Grouped,
    /// Values over time, runs, versions, sizes.
    Line,
    /// A same-unit matrix where the pattern matters.
    Heatmap,
    /// Mixed units: each measure its own small chart.
    Multiples,
    /// Parts of one whole summing to 100%.
    Share,
    /// Signed changes around zero.
    Diverging,
    /// Two continuous measures and their relationship.
    Scatter,
    /// Mixed-unit metrics against a baseline, as factors.
    Change,
    /// Scores out of a total.
    Progress,
    /// Identifiers, settings, or too few values: the table already says it.
    None,
}

/// What a numeric cell measures. Two cells compare only in the same unit.
#[derive(Clone, Debug, PartialEq)]
pub enum Unit {
    /// Seconds.
    Duration,
    Percent,
    Bytes,
    Currency(char),
    /// `value` out of `total`.
    Score,
    /// A bare number, or one with a free suffix ("×", "/s", "req/s").
    Plain(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Missing,
    Text,
    Number {
        value: f64,
        unit: Unit,
        total: Option<f64>,
    },
}

const MISSING: &[&str] = &["", "-", "–", "—", "n/a", "na", "?", "none", "null", "tbd"];
const SUMMARY_ROWS: &[&str] = &[
    "total",
    "sum",
    "overall",
    "all",
    "average",
    "avg",
    "mean",
    "grand total",
];
const IDENTIFIER_COLUMNS: &[&str] = &[
    "#", "no", "no.", "n°", "rank", "id", "index", "idx", "port", "pid", "row", "line",
];
const ORDERED_HEADERS: &[&str] = &[
    "date",
    "day",
    "week",
    "month",
    "quarter",
    "year",
    "time",
    "hour",
    "version",
    "release",
    "run",
    "step",
    "iteration",
    "epoch",
    "build",
    "commit",
    "size",
    "n",
    "batch",
];
const MONTHS: &[&str] = &[
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];

/// Markdown emphasis and code ticks around a cell, typographic minus signs
/// and non-breaking spaces normalized.
pub fn clean(raw: &str) -> String {
    let mut text = raw
        .replace(['\u{a0}', '\u{202f}', '\u{2009}'], " ")
        .replace('\u{2212}', "-");
    loop {
        let trimmed = text.trim();
        let stripped = ["**", "__", "`", "*", "_"].iter().find_map(|mark| {
            (trimmed.len() > 2 * mark.len() && trimmed.starts_with(mark) && trimmed.ends_with(mark))
                .then(|| trimmed[mark.len()..trimmed.len() - mark.len()].to_owned())
        });
        match stripped {
            Some(inner) => text = inner,
            None => return trimmed.to_owned(),
        }
    }
}

/// A leading decimal number, with thousands commas ("10,176") and an
/// en-dash or hyphen sign. Returns the number and the unparsed rest.
fn leading_number(text: &str) -> Option<(f64, &str)> {
    let bytes = text.as_bytes();
    let mut end = 0;
    let mut digits = String::new();
    if let Some(rest) = text.strip_prefix('–') {
        let (value, rest) = leading_number(rest)?;
        return Some((-value, rest));
    }
    if matches!(bytes.first(), Some(b'-' | b'+')) {
        digits.push(bytes[0] as char);
        end = 1;
    }
    let start = end;
    let mut seen_point = false;
    while end < bytes.len() {
        let byte = bytes[end];
        if byte.is_ascii_digit() {
            digits.push(byte as char);
            end += 1;
        } else if byte == b'.' && !seen_point && bytes.get(end + 1).is_some_and(u8::is_ascii_digit)
        {
            seen_point = true;
            digits.push('.');
            end += 1;
        } else if byte == b','
            && !seen_point
            && end > start
            && bytes.len() >= end + 4
            && bytes[end + 1..end + 4].iter().all(u8::is_ascii_digit)
            && !bytes.get(end + 4).is_some_and(u8::is_ascii_digit)
        {
            end += 1;
        } else {
            break;
        }
    }
    if !digits.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((digits.parse().ok()?, &text[end..]))
}

/// Seconds per duration unit, if `unit` names one. A bare `m` is minutes
/// only inside a compound ("7m 48s"): alone it may be metres.
fn duration_unit(unit: &str, compound: bool) -> Option<f64> {
    Some(match unit {
        "ns" => 1e-9,
        "µs" | "us" | "μs" => 1e-6,
        "ms" => 1e-3,
        "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
        "m" if compound => 60.0,
        "min" | "mins" | "minute" | "minutes" => 60.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
        "d" | "day" | "days" => 86_400.0,
        _ => return None,
    })
}

fn split_unit(rest: &str) -> (&str, &str) {
    let rest = rest.trim_start();
    let end = rest
        .char_indices()
        .find(|(_, c)| c.is_ascii_digit() || c.is_whitespace())
        .map_or(rest.len(), |(ix, _)| ix);
    (&rest[..end], rest[end..].trim_start())
}

/// "7m 48s", "1h 2m", "41 s", "120 ms": the total in seconds, if the whole
/// text is a duration.
fn parse_duration(first: f64, rest: &str) -> Option<f64> {
    let (unit, mut tail) = split_unit(rest);
    let compound = !tail.is_empty();
    let mut total = first * duration_unit(unit, compound)?;
    while !tail.is_empty() {
        let (value, after) = leading_number(tail)?;
        let (unit, next) = split_unit(after);
        total += value * duration_unit(unit, true)?;
        tail = next;
    }
    Some(total)
}

fn bytes_unit(unit: &str) -> Option<f64> {
    Some(match unit {
        "B" | "bytes" => 1.0,
        "KB" | "kB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024f64.powi(4),
        _ => return None,
    })
}

/// Read one table cell.
pub fn parse_cell(raw: &str) -> Cell {
    let text = clean(raw);
    if MISSING.contains(&text.to_lowercase().as_str()) {
        return Cell::Missing;
    }
    // A score: "12/12", "3 / 5".
    if let Some((left, right)) = text.split_once('/')
        && let (Some((value, "")), Some((total, ""))) = (
            leading_number(left.trim()).map(|(v, r)| (v, r.trim())),
            leading_number(right.trim()).map(|(v, r)| (v, r.trim())),
        )
        && total > 0.0
        && !left.trim().starts_with(['-', '+'])
    {
        return Cell::Number {
            value,
            unit: Unit::Score,
            total: Some(total),
        };
    }
    let (negative, body) = match text.strip_prefix('-') {
        Some(rest) if rest.starts_with(['$', '€', '£', '¥']) => (true, rest),
        _ => (false, text.as_str()),
    };
    let (currency, body) = match body.chars().next() {
        Some(symbol @ ('$' | '€' | '£' | '¥')) => (Some(symbol), &body[symbol.len_utf8()..]),
        _ => (None, body),
    };
    let Some((mut value, rest)) = leading_number(body.trim_start()) else {
        return Cell::Text;
    };
    if negative {
        value = -value;
    }
    let spaced = rest.starts_with(char::is_whitespace);
    let rest = rest.trim();
    let number = |value: f64, unit: Unit| Cell::Number {
        value,
        unit,
        total: None,
    };
    if let Some(symbol) = currency {
        let (scale, tail) = compact_scale(rest);
        return if tail.is_empty() {
            number(value * scale, Unit::Currency(symbol))
        } else {
            Cell::Text
        };
    }
    if rest.is_empty() {
        return number(value, Unit::Plain(String::new()));
    }
    if rest == "%" {
        return number(value, Unit::Percent);
    }
    if let Some(seconds) = parse_duration(value, rest) {
        return number(seconds, Unit::Duration);
    }
    if let Some(scale) = bytes_unit(rest).filter(|_| spaced || rest != "B") {
        return number(value * scale, Unit::Bytes);
    }
    let (scale, tail) = compact_scale(rest);
    if tail.is_empty() {
        return number(value * scale, Unit::Plain(String::new()));
    }
    if matches!(tail, "×" | "x" | "X") {
        return number(value * scale, Unit::Plain("×".into()));
    }
    // A short free suffix ("/s", "req/s", "tok"), never a phrase.
    if tail.chars().count() <= 6
        && !tail.contains(char::is_whitespace)
        && !tail.starts_with(['.', '-', ':', '('])
    {
        return number(value * scale, Unit::Plain(tail.to_owned()));
    }
    Cell::Text
}

/// "k", "M", "B" (no space: billions) multipliers at the head of `rest`.
fn compact_scale(rest: &str) -> (f64, &str) {
    for (suffix, scale) in [("bn", 1e9), ("k", 1e3), ("K", 1e3), ("M", 1e6), ("B", 1e9)] {
        if let Some(tail) = rest.strip_prefix(suffix)
            && !tail.starts_with(|c: char| c.is_ascii_alphabetic())
        {
            return (scale, tail.trim());
        }
    }
    (1.0, rest)
}

struct Column {
    name: String,
    cells: Vec<Cell>,
    texts: Vec<String>,
}

impl Column {
    fn numeric(&self) -> bool {
        self.cells.iter().any(|c| matches!(c, Cell::Number { .. }))
            && !self.cells.iter().any(|c| matches!(c, Cell::Text))
    }

    /// The one unit every number in the column shares, if any.
    fn unit(&self) -> Option<Unit> {
        let mut units = self.cells.iter().filter_map(|c| match c {
            Cell::Number { unit, .. } => Some(unit),
            _ => None,
        });
        let first = units.next()?.clone();
        units.all(|u| *u == first).then_some(first)
    }

    fn value(&self, row: usize) -> Option<f64> {
        match self.cells.get(row)? {
            Cell::Number { value, .. } => Some(*value),
            _ => None,
        }
    }

    fn identifier(&self) -> bool {
        let name = clean(&self.name).to_lowercase();
        IDENTIFIER_COLUMNS.contains(&name.as_str()) || name.ends_with(" id")
    }

    fn constant(&self) -> bool {
        let mut values = self.cells.iter().filter_map(|c| match c {
            Cell::Number { value, .. } => Some(*value),
            _ => None,
        });
        let Some(first) = values.next() else {
            return true;
        };
        values.all(|v| (v - first).abs() <= f64::EPSILON * first.abs().max(1.0))
    }
}

fn format_for(unit: &Unit, values: impl Iterator<Item = f64>) -> ValueFormat {
    match unit {
        Unit::Duration => ValueFormat::Duration,
        Unit::Percent => ValueFormat::Percent,
        Unit::Bytes => ValueFormat::Bytes,
        Unit::Score | Unit::Currency(_) => ValueFormat::Number,
        Unit::Plain(_) => {
            if values.map(f64::abs).fold(0.0, f64::max) >= 10_000.0 {
                ValueFormat::Compact
            } else {
                ValueFormat::Number
            }
        }
    }
}

fn looks_ordered(header: &str, labels: &[String]) -> bool {
    let header = clean(header).to_lowercase();
    if ORDERED_HEADERS
        .iter()
        .any(|h| header == *h || header.starts_with(&format!("{h} ")))
    {
        return true;
    }
    let ordered_cell = |label: &String| {
        let text = clean(label).to_lowercase();
        let first = text.split([' ', '-', '/']).next().unwrap_or_default();
        let version = text.trim_start_matches('v');
        (text.len() == 4
            && text
                .parse::<u16>()
                .is_ok_and(|y| (1900..=2100).contains(&y)))
            || (text.len() >= 7
                && text.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                && text.as_bytes()[4] == b'-')
            || (version.contains('.')
                && version
                    .split('.')
                    .all(|p| !p.is_empty() && p.parse::<u32>().is_ok()))
            || MONTHS.iter().any(|m| first.starts_with(m))
            || (text.starts_with('q') && text[1..].starts_with(['1', '2', '3', '4']))
            || ["week ", "run ", "day ", "step ", "w", "sprint "]
                .iter()
                .any(|p| text.starts_with(p) && text[p.len()..].trim().parse::<u32>().is_ok())
    };
    if labels.is_empty() {
        return false;
    }
    // Plain numbers stepping up (1, 2, 4, 8 threads) order the rows too.
    let numbers: Option<Vec<f64>> = labels
        .iter()
        .map(|label| match parse_cell(label) {
            Cell::Number {
                value,
                unit: Unit::Plain(_),
                ..
            } => Some(value),
            _ => None,
        })
        .collect();
    if numbers.is_some_and(|n| n.windows(2).all(|w| w[0] < w[1])) {
        return true;
    }
    labels.iter().all(ordered_cell)
}

fn join(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [a, b] => format!("{a} vs {b}"),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn spec(subtitle: Option<String>, kind: ChartKind) -> ChartSpec {
    ChartSpec {
        title: None,
        subtitle,
        stats: Vec::new(),
        note: None,
        kind,
    }
}

/// The answer for one table, with the chart to draw unless it is
/// [`Kind::None`].
pub fn choose(columns: &[String], rows: &[Vec<String>]) -> (Kind, Option<ChartSpec>) {
    let none = (Kind::None, None);
    if columns.len() < 2 || rows.len() < 2 {
        return none;
    }
    // Summary rows ("Total", "Average") would dwarf or restate the others.
    let rows: Vec<&Vec<String>> = rows
        .iter()
        .filter(|row| {
            let label = row
                .first()
                .map(|c| clean(c).to_lowercase())
                .unwrap_or_default();
            !SUMMARY_ROWS.contains(&label.as_str())
        })
        .collect();
    let cols: Vec<Column> = columns
        .iter()
        .enumerate()
        .map(|(ix, name)| {
            let texts: Vec<String> = rows
                .iter()
                .map(|row| clean(row.get(ix).map(String::as_str).unwrap_or_default()))
                .collect();
            Column {
                name: clean(name),
                cells: texts.iter().map(|t| parse_cell(t)).collect(),
                texts,
            }
        })
        .collect();
    let label_ix = cols.iter().position(|c| !c.numeric()).unwrap_or(0);
    let label = &cols[label_ix];
    let labels: Vec<String> = label.texts.clone();
    let measures: Vec<&Column> = cols
        .iter()
        .enumerate()
        .filter(|(ix, c)| *ix != label_ix && c.numeric() && !c.identifier() && !c.constant())
        .map(|(_, c)| c)
        .collect();
    if measures.is_empty() {
        return none;
    }
    let n = rows.len();
    let by = &label.name;
    let names: Vec<&str> = measures.iter().map(|m| m.name.as_str()).collect();
    let units: Vec<Option<Unit>> = measures.iter().map(|m| m.unit()).collect();
    let same_unit = units[0].is_some() && units.iter().all(|u| *u == units[0]);

    let series = |m: &Column| -> Series {
        Series {
            name: m.name.clone(),
            values: (0..n).map(|r| m.value(r)).collect(),
            labels: m.texts.clone(),
        }
    };
    let format = |ms: &[&Column]| -> ValueFormat {
        let unit = ms[0].unit().unwrap_or(Unit::Plain(String::new()));
        format_for(
            &unit,
            ms.iter()
                .flat_map(|m| (0..n).filter_map(move |r| m.value(r))),
        )
    };
    let values_of = |ms: &[&Column]| -> Vec<f64> {
        ms.iter()
            .flat_map(|m| (0..n).filter_map(move |r| m.value(r)))
            .collect()
    };

    // Scores out of a total.
    if units[0] == Some(Unit::Score) {
        let items: Vec<ProgressItem> = (0..n)
            .filter_map(|r| match &measures[0].cells[r] {
                Cell::Number {
                    value,
                    total: Some(total),
                    ..
                } => Some(ProgressItem {
                    label: labels[r].clone(),
                    value: *value,
                    total: *total,
                }),
                _ => None,
            })
            .collect();
        if items.len() < 2 {
            return none;
        }
        return (
            Kind::Progress,
            Some(spec(
                Some(format!("{} by {by}", names[0])),
                ChartKind::Progress(ProgressSpec { items }),
            )),
        );
    }

    // Rows that are metrics in their own units (wall time, CPU, memory)
    // compared across the columns.
    let row_units: Vec<Option<Unit>> = (0..n)
        .map(|r| {
            let mut units = measures.iter().filter_map(|m| match &m.cells[r] {
                Cell::Number { unit, .. } => Some(unit.clone()),
                _ => None,
            });
            let first = units.next()?;
            units.all(|u| u == first).then_some(first)
        })
        .collect();
    let metric_rows = !label.numeric()
        && measures.len() >= 2
        && !same_unit
        && row_units.iter().all(Option::is_some)
        && row_units.iter().any(|u| *u != row_units[0]);
    if metric_rows {
        if measures.len() == 2 {
            let changes: Vec<ChangeRow> = (0..n)
                .filter_map(|r| {
                    let (base, value) = (measures[0].value(r)?, measures[1].value(r)?);
                    Some(ChangeRow {
                        label: labels[r].clone(),
                        base,
                        value,
                        base_text: Some(measures[0].texts[r].clone()),
                        value_text: Some(measures[1].texts[r].clone()),
                    })
                })
                .collect();
            if changes.len() < 3
                || changes
                    .iter()
                    .any(|row| row.base <= 0.0 || row.value <= 0.0)
            {
                return none;
            }
            return (
                Kind::Change,
                Some(spec(
                    None,
                    ChartKind::Change(ChangeSpec {
                        base_label: names[0].to_owned(),
                        value_label: names[1].to_owned(),
                        rows: changes,
                    }),
                )),
            );
        }
        if n < 2 {
            return none;
        }
        let panels: Vec<Panel> = (0..n)
            .take(MAX_PANELS)
            .map(|r| {
                let unit = row_units[r].clone().unwrap_or(Unit::Plain(String::new()));
                let values: Vec<Option<f64>> = measures.iter().map(|m| m.value(r)).collect();
                Panel {
                    title: labels[r].clone(),
                    categories: names.iter().map(|s| (*s).to_owned()).collect(),
                    value_format: format_for(&unit, values.iter().flatten().copied()),
                    labels: measures.iter().map(|m| m.texts[r].clone()).collect(),
                    values,
                }
            })
            .collect();
        return (
            Kind::Multiples,
            Some(spec(
                Some(format!("{} metrics, each on its own scale", panels.len())),
                ChartKind::Multiples(MultiplesSpec { panels }),
            )),
        );
    }

    let all_values = values_of(&measures);
    let signed = all_values.iter().any(|v| *v < 0.0) && all_values.iter().any(|v| *v > 0.0);

    // Over time, runs, versions: a line, in the leading measure's unit. Past
    // four series a line turns to spaghetti; the heatmap below reads better.
    if n >= 4 && measures.len() <= 4 && looks_ordered(by, &labels) && !signed {
        let group: Vec<&Column> = measures
            .iter()
            .filter(|m| m.unit() == units[0])
            .copied()
            .collect();
        return (
            Kind::Line,
            Some(spec(
                Some(format!(
                    "{} across {by}",
                    join(&group.iter().map(|m| m.name.as_str()).collect::<Vec<_>>())
                )),
                ChartKind::Line(SeriesSpec {
                    x: labels.clone(),
                    series: group.iter().map(|m| series(*m)).collect(),
                    stacked: Some(false),
                    percent: false,
                    y_format: format(&group),
                    markers: Vec::new(),
                }),
            )),
        );
    }

    let percent = units.iter().all(|u| *u == Some(Unit::Percent));
    let sums_to_whole = |values: &[f64]| {
        let total: f64 = values.iter().sum();
        values.iter().all(|v| *v >= 0.0) && (97.0..=103.0).contains(&total)
    };

    if measures.len() == 1 {
        let m = measures[0];
        let values: Vec<f64> = (0..n).filter_map(|r| m.value(r)).collect();
        if percent && (2..=8).contains(&values.len()) && sums_to_whole(&values) {
            let series = (0..n)
                .filter_map(|r| {
                    Some(Series {
                        name: labels[r].clone(),
                        values: vec![Some(m.value(r)?)],
                        labels: vec![m.texts[r].clone()],
                    })
                })
                .collect();
            return (
                Kind::Share,
                Some(spec(
                    Some(format!("{} by {by}, parts of one whole", m.name)),
                    ChartKind::Bar(BarSpec {
                        categories: vec![m.name.clone()],
                        series,
                        percent: true,
                        value_format: ValueFormat::Percent,
                    }),
                )),
            );
        }
        if !(3..=30).contains(&n) {
            return none;
        }
        let bar = BarSpec {
            categories: labels.clone(),
            series: vec![series(m)],
            percent: false,
            value_format: format(&measures),
        };
        return if signed {
            (
                Kind::Diverging,
                Some(spec(
                    Some(format!("{} by {by}, around zero", m.name)),
                    ChartKind::Diverging(bar),
                )),
            )
        } else {
            (
                Kind::Bar,
                Some(spec(
                    Some(format!("{} by {by}", m.name)),
                    ChartKind::Bar(bar),
                )),
            )
        };
    }

    // Each row split into parts that sum to 100%.
    if percent
        && (0..n).all(|r| {
            let parts: Vec<f64> = measures.iter().filter_map(|m| m.value(r)).collect();
            parts.len() == measures.len() && sums_to_whole(&parts)
        })
        && measures.len() <= 8
        && n <= 20
    {
        return (
            Kind::Share,
            Some(spec(
                Some(format!("Share of {} by {by}", join(&names))),
                ChartKind::Bar(BarSpec {
                    categories: labels.clone(),
                    series: measures.iter().map(|m| series(*m)).collect(),
                    percent: true,
                    value_format: ValueFormat::Percent,
                }),
            )),
        );
    }

    if !same_unit {
        if measures.len() == 2 && n >= 6 {
            let points: Vec<ScatterPoint> = (0..n)
                .filter_map(|r| {
                    Some(ScatterPoint {
                        label: labels[r].clone(),
                        x: measures[0].value(r)?,
                        y: measures[1].value(r)?,
                    })
                })
                .collect();
            if points.len() >= 6 {
                return (
                    Kind::Scatter,
                    Some(spec(
                        Some(format!("{} against {}", names[1], names[0])),
                        ChartKind::Scatter(ScatterSpec {
                            points,
                            x_label: Some(names[0].to_owned()),
                            y_label: Some(names[1].to_owned()),
                            x_format: format(&measures[..1]),
                            y_format: format(&measures[1..2]),
                        }),
                    )),
                );
            }
        }
        if !(2..=20).contains(&n) {
            return none;
        }
        let panels: Vec<Panel> = measures
            .iter()
            .take(MAX_PANELS)
            .map(|m| Panel {
                title: m.name.clone(),
                categories: labels.clone(),
                values: (0..n).map(|r| m.value(r)).collect(),
                labels: m.texts.clone(),
                value_format: format(&[*m]),
            })
            .collect();
        return (
            Kind::Multiples,
            Some(spec(
                Some(format!("{} by {by}, each on its own scale", join(&names))),
                ChartKind::Multiples(MultiplesSpec { panels }),
            )),
        );
    }

    if measures.len() >= 5 {
        if !(3..=40).contains(&n) || measures.len() > 24 {
            return none;
        }
        return (
            Kind::Heatmap,
            Some(spec(
                Some(format!("{by} × {} … {}", names[0], names[names.len() - 1])),
                ChartKind::Heatmap(HeatmapSpec {
                    rows: labels.clone(),
                    columns: names.iter().map(|s| (*s).to_owned()).collect(),
                    values: (0..n)
                        .map(|r| measures.iter().map(|m| m.value(r)).collect())
                        .collect(),
                    value_format: format(&measures),
                    low_label: None,
                    high_label: None,
                }),
            )),
        );
    }

    if !(2..=20).contains(&n) {
        return none;
    }
    let kind = if measures.len() == 2 {
        Kind::Paired
    } else {
        Kind::Grouped
    };
    (
        kind,
        Some(spec(
            Some(format!("{} by {by}", join(&names))),
            ChartKind::Grouped(BarSpec {
                categories: labels,
                series: measures.iter().map(|m| series(*m)).collect(),
                percent: false,
                value_format: format(&measures),
            }),
        )),
    )
}
