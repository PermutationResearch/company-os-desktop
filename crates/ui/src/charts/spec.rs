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
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Series {
    pub name: String,
    /// One value per x label; `null` leaves a gap.
    pub values: Vec<Option<f64>>,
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
#[serde(rename_all = "camelCase")]
pub struct BarSpec {
    pub categories: Vec<String>,
    pub series: Vec<Series>,
    /// Normalize each category to 100%.
    #[serde(default)]
    pub percent: bool,
    #[serde(default)]
    pub value_format: ValueFormat,
}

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

fn validate(spec: &ChartSpec) -> Result<(), String> {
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
        ChartKind::Bar(bar) => {
            if bar.categories.is_empty() || bar.series.is_empty() {
                return Err("Bar chart needs categories and at least one series".into());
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
    }
    Ok(())
}
