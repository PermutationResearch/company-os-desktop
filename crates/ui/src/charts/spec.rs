//! The JSON an assistant writes inside a ```chart fence.
//!
//! One object per fence. `type` picks the chart; `title`, `subtitle`,
//! `stats` and `note` are shared by every type. Unknown fields are ignored so
//! agents can add hints without breaking older clients.

use serde::Deserialize;

pub const MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_POINTS: usize = 20_000;
pub const MAX_TREE_NODES: usize = 60_000;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChartSpec {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub subtitle: Option<String>,
    /// Headline numbers drawn above the chart, left to right.
    #[serde(default)]
    pub stats: Vec<Stat>,
    /// One line of small print under the chart.
    #[serde(default)]
    pub note: Option<String>,
    #[serde(flatten)]
    pub kind: ChartKind,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Stat {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ChartKind {
    Area(SeriesSpec),
    Line(SeriesSpec),
    Bar(BarSpec),
    Heatmap(HeatmapSpec),
    Treemap(TreemapSpec),
    /// A treemap of the chat's own checkout, measured by the client: line
    /// counts from tracked files and churn from `git log`.
    Codebase(CodebaseSpec),
    /// Side-by-side bars per category: two series compare a pair (before and
    /// after, A vs B), three or four compare a group.
    Grouped(BarSpec),
    /// One signed series drawn left and right of zero.
    Diverging(BarSpec),
    /// Two continuous measures per item, one point each.
    Scatter(ScatterSpec),
    /// Each row's value against its baseline, as a factor on a log scale.
    Change(ChangeSpec),
    /// Scores out of a total.
    Progress(ProgressSpec),
    /// One small ranked chart per measure, for measures in different units.
    Multiples(MultiplesSpec),
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ValueFormat {
    #[default]
    Number,
    /// Values are already percentages (0-100).
    Percent,
    /// 1.2k, 3.4M.
    Compact,
    /// Seconds rendered as 41 s, 1.5 min, 2.1 h.
    Duration,
    /// Bytes rendered as 812 B, 8.9 GB.
    Bytes,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Series {
    pub name: String,
    /// One value per x label; `null` leaves a gap.
    pub values: Vec<Option<f64>>,
    /// Optional display text per value ("$0.30", "7m 48s"); an empty or
    /// missing entry falls back to the formatted number.
    #[serde(default)]
    pub labels: Vec<String>,
}

impl Series {
    /// The text a value is shown as.
    pub fn label(&self, ix: usize, format: ValueFormat) -> Option<String> {
        if let Some(label) = self.labels.get(ix).filter(|label| !label.is_empty()) {
            return Some(label.clone());
        }
        self.values
            .get(ix)
            .copied()
            .flatten()
            .map(|value| super::layout::format_value(value, format))
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Marker {
    /// Index into `x`, or the x label itself.
    pub x: MarkerX,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum MarkerX {
    Index(usize),
    Label(String),
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SeriesSpec {
    pub x: Vec<String>,
    pub series: Vec<Series>,
    /// Stack series on top of each other (area charts stack by default).
    #[serde(default)]
    pub stacked: Option<bool>,
    /// Normalize each x to 100%.
    #[serde(default)]
    pub percent: bool,
    #[serde(default)]
    pub y_format: ValueFormat,
    #[serde(default)]
    pub markers: Vec<Marker>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(from = "BarWire")]
pub struct BarSpec {
    pub categories: Vec<String>,
    pub series: Vec<Series>,
    /// Normalize each category to 100%.
    pub percent: bool,
    pub value_format: ValueFormat,
}

/// A bar chart as written. One measure may be given flat, as top-level
/// `values` and `labels` beside `categories` (the shape `multiples` panels
/// use), instead of wrapped in a one-element `series`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BarWire {
    categories: Vec<String>,
    #[serde(default)]
    series: Vec<Series>,
    #[serde(default)]
    values: Option<Vec<Option<f64>>>,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    percent: bool,
    #[serde(default)]
    value_format: ValueFormat,
}

impl From<BarWire> for BarSpec {
    fn from(wire: BarWire) -> Self {
        let mut series = wire.series;
        if series.is_empty()
            && let Some(values) = wire.values
        {
            series.push(Series {
                name: String::new(),
                values,
                labels: wire.labels,
            });
        }
        Self {
            categories: wire.categories,
            series,
            percent: wire.percent,
            value_format: wire.value_format,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScatterSpec {
    pub points: Vec<ScatterPoint>,
    #[serde(default)]
    pub x_label: Option<String>,
    #[serde(default)]
    pub y_label: Option<String>,
    #[serde(default)]
    pub x_format: ValueFormat,
    #[serde(default)]
    pub y_format: ValueFormat,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ScatterPoint {
    pub label: String,
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChangeSpec {
    /// What the baseline column is ("0.7.0 cold").
    pub base_label: String,
    /// What the compared column is ("0.7.1 warm").
    pub value_label: String,
    pub rows: Vec<ChangeRow>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ChangeRow {
    pub label: String,
    pub base: f64,
    pub value: f64,
    /// The baseline and value as written, with their own units.
    #[serde(default)]
    pub base_text: Option<String>,
    #[serde(default)]
    pub value_text: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ProgressSpec {
    pub items: Vec<ProgressItem>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct ProgressItem {
    pub label: String,
    pub value: f64,
    pub total: f64,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct MultiplesSpec {
    pub panels: Vec<Panel>,
}

/// One small ranked chart: one measure across the shared categories.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Panel {
    pub title: String,
    pub categories: Vec<String>,
    pub values: Vec<Option<f64>>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub value_format: ValueFormat,
}

pub const MAX_PANELS: usize = 12;

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HeatmapSpec {
    pub rows: Vec<String>,
    pub columns: Vec<String>,
    /// `values[row][column]`.
    pub values: Vec<Vec<Option<f64>>>,
    #[serde(default)]
    pub value_format: ValueFormat,
    #[serde(default)]
    pub low_label: Option<String>,
    #[serde(default)]
    pub high_label: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TreemapSpec {
    pub root: TreeNode,
    /// What a leaf's size measures ("lines").
    #[serde(default)]
    pub value_label: Option<String>,
    /// What a leaf's color measures ("edits in 60 days").
    #[serde(default)]
    pub heat_label: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct TreeNode {
    pub name: String,
    /// Leaf size. A directory's size is the sum of its children.
    #[serde(default)]
    pub value: Option<f64>,
    /// Leaf color intensity, on the scale of the whole map.
    #[serde(default)]
    pub heat: Option<f64>,
    /// Marks a test file; the codebase map can hide these.
    #[serde(default)]
    pub test: bool,
    #[serde(default)]
    pub children: Vec<TreeNode>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CodebaseSpec {
    /// Directory inside the chat's checkout; defaults to its root.
    #[serde(default)]
    pub path: Option<String>,
    /// Churn window in days.
    #[serde(default = "default_days")]
    pub days: u32,
    /// File extensions to include, without dots. Empty means common source
    /// files.
    #[serde(default)]
    pub extensions: Vec<String>,
}

fn default_days() -> u32 {
    60
}

impl TreeNode {
    pub fn is_leaf(&self) -> bool {
        self.children.is_empty()
    }

    /// A leaf's own value, or the sum of its children's.
    pub fn total(&self) -> f64 {
        if self.is_leaf() {
            self.value.unwrap_or(0.0).max(0.0)
        } else {
            self.children.iter().map(TreeNode::total).sum()
        }
    }

    pub fn count(&self) -> usize {
        1 + self.children.iter().map(TreeNode::count).sum::<usize>()
    }

    pub fn max_heat(&self) -> f64 {
        if self.is_leaf() {
            self.heat.unwrap_or(0.0)
        } else {
            self.children
                .iter()
                .map(TreeNode::max_heat)
                .fold(0.0, f64::max)
        }
    }

    /// The node at `path` (child names from this node), if it exists.
    pub fn descend(&self, path: &[String]) -> Option<&TreeNode> {
        let mut node = self;
        for name in path {
            node = node.children.iter().find(|child| &child.name == name)?;
        }
        Some(node)
    }

    /// This tree without test leaves and without directories left empty.
    pub fn without_tests(&self) -> Option<TreeNode> {
        if self.is_leaf() {
            return (!self.test).then(|| self.clone());
        }
        let children: Vec<_> = self
            .children
            .iter()
            .filter_map(TreeNode::without_tests)
            .collect();
        (!children.is_empty()).then(|| TreeNode {
            children,
            ..self.clone()
        })
    }
}

/// Parse and bound one fence body.
pub fn parse(source: &str) -> Result<ChartSpec, String> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err("Chart exceeds the 2 MiB preview limit".into());
    }
    let spec: ChartSpec =
        serde_json::from_str(source).map_err(|error| format!("Chart JSON: {error}"))?;
    validate(&spec)?;
    Ok(spec)
}

pub(crate) fn validate(spec: &ChartSpec) -> Result<(), String> {
    match &spec.kind {
        ChartKind::Area(series) | ChartKind::Line(series) => {
            if series.x.is_empty() || series.series.is_empty() {
                return Err("Chart needs x labels and at least one series".into());
            }
            if series.x.len() * series.series.len() > MAX_POINTS {
                return Err("Chart has too many points to preview".into());
            }
            if let Some(bad) = series
                .series
                .iter()
                .find(|s| s.values.len() != series.x.len())
            {
                return Err(format!(
                    "Series \"{}\" has {} values for {} x labels",
                    bad.name,
                    bad.values.len(),
                    series.x.len()
                ));
            }
        }
        ChartKind::Bar(bar) | ChartKind::Grouped(bar) | ChartKind::Diverging(bar) => {
            if bar.categories.is_empty() || bar.series.is_empty() {
                return Err("Bar chart needs categories and at least one series".into());
            }
            if matches!(spec.kind, ChartKind::Diverging(_)) && bar.series.len() != 1 {
                return Err("Diverging chart takes exactly one series".into());
            }
            if bar.categories.len() * bar.series.len() > MAX_POINTS {
                return Err("Chart has too many bars to preview".into());
            }
            if let Some(bad) = bar
                .series
                .iter()
                .find(|s| s.values.len() != bar.categories.len())
            {
                return Err(format!(
                    "Series \"{}\" has {} values for {} categories",
                    bad.name,
                    bad.values.len(),
                    bar.categories.len()
                ));
            }
        }
        ChartKind::Heatmap(heat) => {
            if heat.rows.is_empty() || heat.columns.is_empty() {
                return Err("Heatmap needs rows and columns".into());
            }
            if heat.rows.len() * heat.columns.len() > MAX_POINTS {
                return Err("Heatmap has too many cells to preview".into());
            }
            if heat.values.len() != heat.rows.len()
                || heat
                    .values
                    .iter()
                    .any(|row| row.len() != heat.columns.len())
            {
                return Err(
                    "Heatmap values must be one row per row label, one value per column".into(),
                );
            }
        }
        ChartKind::Treemap(tree) => {
            if tree.root.count() > MAX_TREE_NODES {
                return Err("Treemap has too many nodes to preview".into());
            }
            if tree.root.total() <= 0.0 {
                return Err("Treemap has no positive values".into());
            }
        }
        ChartKind::Codebase(codebase) => {
            if codebase.days == 0 || codebase.days > 3650 {
                return Err("Codebase days must be between 1 and 3650".into());
            }
        }
        ChartKind::Scatter(scatter) => {
            if scatter.points.is_empty() {
                return Err("Scatter chart needs at least one point".into());
            }
            if scatter.points.len() > MAX_POINTS {
                return Err("Scatter chart has too many points to preview".into());
            }
            if scatter
                .points
                .iter()
                .any(|p| !p.x.is_finite() || !p.y.is_finite())
            {
                return Err("Scatter points must be finite numbers".into());
            }
        }
        ChartKind::Change(change) => {
            if change.rows.is_empty() {
                return Err("Change chart needs at least one row".into());
            }
            if change.rows.len() > MAX_POINTS {
                return Err("Change chart has too many rows to preview".into());
            }
        }
        ChartKind::Progress(progress) => {
            if progress.items.is_empty() {
                return Err("Progress chart needs at least one item".into());
            }
            if let Some(bad) = progress
                .items
                .iter()
                .find(|item| !(item.total > 0.0) || !item.value.is_finite())
            {
                return Err(format!("\"{}\" needs a positive total", bad.label));
            }
        }
        ChartKind::Multiples(multiples) => {
            if multiples.panels.is_empty() || multiples.panels.len() > MAX_PANELS {
                return Err(format!("Multiples take 1 to {MAX_PANELS} panels"));
            }
            if let Some(bad) = multiples.panels.iter().find(|panel| {
                panel.categories.is_empty() || panel.values.len() != panel.categories.len()
            }) {
                return Err(format!(
                    "Panel \"{}\" has {} values for {} categories",
                    bad.title,
                    bad.values.len(),
                    bad.categories.len()
                ));
            }
        }
    }
    Ok(())
}
