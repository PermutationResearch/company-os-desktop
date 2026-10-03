//! Cells and columns: what a table row holds and how each column reads it.

use gpui::{
    AnyElement, FontWeight, Hsla, IntoElement, ParentElement, Pixels, SharedString, Styled, div, px,
};

use crate::theme::Theme;

/// The color family a tag cell draws in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Accent,
    Success,
    Warning,
    Danger,
    Muted,
}

impl Tone {
    pub(crate) fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Neutral => theme.text,
            Self::Accent => theme.accent,
            Self::Success => theme.success,
            Self::Warning => theme.warning,
            Self::Danger => theme.danger,
            Self::Muted => theme.text_muted,
        }
    }
}

/// What a cell holds. Empty cells sort last in either direction.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Empty,
    Text(SharedString),
    Number(f64),
    /// A length of time in nanoseconds, read in its largest unit; it sorts by length.
    Duration(i64),
    /// A short label in a tinted pill; a rank, when set, is what it sorts by.
    Tag {
        label: SharedString,
        tone: Tone,
        rank: Option<f64>,
    },
}

impl Cell {
    pub fn tag(label: impl Into<SharedString>, tone: Tone) -> Self {
        Self::Tag {
            label: label.into(),
            tone,
            rank: None,
        }
    }

    /// Sorts a tag by `rank` instead of its label.
    pub fn ranked(self, rank: f64) -> Self {
        match self {
            Self::Tag { label, tone, .. } => Self::Tag {
                label,
                tone,
                rank: Some(rank),
            },
            other => panic!("only a tag cell takes a rank, not {other:?}"),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    /// The words an accessibility label reads and a sort compares.
    pub(crate) fn words(&self) -> SharedString {
        match self {
            Self::Empty => SharedString::default(),
            Self::Text(text) | Self::Tag { label: text, .. } => text.clone(),
            Self::Number(value) => value.to_string().into(),
            Self::Duration(nanos) => format_nanos(*nanos).into(),
        }
    }

    /// The value a sort compares, for cells that count.
    pub(crate) fn number(&self) -> Option<f64> {
        match self {
            Self::Number(value) => Some(*value),
            Self::Duration(nanos) => Some(*nanos as f64),
            Self::Tag { rank, .. } => *rank,
            Self::Empty | Self::Text(_) => None,
        }
    }
}

impl From<&'static str> for Cell {
    fn from(text: &'static str) -> Self {
        Self::Text(text.into())
    }
}

impl From<String> for Cell {
    fn from(text: String) -> Self {
        Self::Text(text.into())
    }
}

impl From<SharedString> for Cell {
    fn from(text: SharedString) -> Self {
        Self::Text(text)
    }
}

impl From<f64> for Cell {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl<T: Into<Cell>> From<Option<T>> for Cell {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Empty, Into::into)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Start,
    End,
}

/// A column: its key and title, its width, and how its cells read.
#[derive(Clone, Debug)]
pub struct Column {
    pub(crate) key: SharedString,
    pub(crate) title: SharedString,
    pub(crate) width: Option<Pixels>,
    pub(crate) align: Align,
    pub(crate) sortable: bool,
    pub(crate) mono: bool,
    pub(crate) decimals: usize,
    pub(crate) placeholder: Option<SharedString>,
}

impl Column {
    pub fn new(key: impl Into<SharedString>, title: impl Into<SharedString>) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            width: None,
            align: Align::Start,
            sortable: true,
            mono: false,
            decimals: 0,
            placeholder: None,
        }
    }

    /// A fixed width; columns without one share what is left.
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }

    /// Sets its cells to the end, as numbers read.
    pub fn end(mut self) -> Self {
        self.align = Align::End;
        self
    }

    /// Its header does not sort.
    pub fn unsorted(mut self) -> Self {
        self.sortable = false;
        self
    }

    /// Draws its text in the monospace face, for ids and codes.
    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    pub fn decimals(mut self, decimals: usize) -> Self {
        self.decimals = decimals;
        self
    }

    /// Muted text an empty cell shows, such as "Unassigned".
    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = Some(text.into());
        self
    }

    pub fn key(&self) -> &SharedString {
        &self.key
    }

    pub fn title(&self) -> &SharedString {
        &self.title
    }

    /// A cell's words as this column reads them aloud.
    pub(crate) fn spoken(&self, cell: &Cell) -> SharedString {
        match cell {
            Cell::Empty => self.placeholder.clone().unwrap_or_else(|| "empty".into()),
            Cell::Number(value) => format!("{value:.*}", self.decimals).into(),
            _ => cell.words(),
        }
    }
}

/// A cell drawn as its kind asks.
pub(crate) fn draw(cell: &Cell, column: &Column, theme: &Theme) -> AnyElement {
    let text = |content: SharedString| {
        let el = div().min_w_0().truncate().child(content);
        if column.mono {
            el.font_family(theme.font_mono.clone())
        } else {
            el
        }
    };
    match cell {
        Cell::Empty => match &column.placeholder {
            Some(placeholder) => text(placeholder.clone())
                .text_color(theme.text_muted)
                .into_any_element(),
            None => div().into_any_element(),
        },
        Cell::Text(content) => text(content.clone()).into_any_element(),
        Cell::Duration(nanos) => text(format_nanos(*nanos).into()).into_any_element(),
        Cell::Number(value) => {
            text(format!("{value:.*}", column.decimals).into()).into_any_element()
        }
        Cell::Tag { label, tone, .. } => {
            let color = tone.color(theme);
            div()
                .flex_none()
                .px(px(7.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .bg(color.opacity(0.10))
                .text_color(color)
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_nowrap()
                .child(label.clone())
                .into_any_element()
        }
    }
}

/// A length of time in nanoseconds as µs, ms or s with one decimal.
pub fn format_nanos(nanos: i64) -> String {
    match nanos {
        value if value < 1_000_000 => format!("{:.1} µs", value as f64 / 1_000.0),
        value if value < 1_000_000_000 => format!("{:.1} ms", value as f64 / 1_000_000.0),
        value => format!("{:.1} s", value as f64 / 1_000_000_000.0),
    }
}
