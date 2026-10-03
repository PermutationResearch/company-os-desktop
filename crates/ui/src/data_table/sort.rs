//! Sorting: which columns a header press sorts by, and the row order that gives.

use std::cmp::Ordering;

use gpui::SharedString;

use super::{Cell, Row};

/// The sort after a press on column `key`: alone it replaces the sort, with
/// Shift it joins it; each press turns it rising, falling, then off.
pub(crate) fn next_sort(
    sort: &[(SharedString, bool)],
    key: &SharedString,
    join: bool,
) -> Vec<(SharedString, bool)> {
    let now = sort
        .iter()
        .find(|(known, _)| known == key)
        .map(|(_, rising)| *rising);
    let turned = match now {
        None => Some(true),
        Some(true) => Some(false),
        Some(false) => None,
    };
    let mut next: Vec<(SharedString, bool)> = if join {
        sort.iter()
            .filter(|(known, _)| known != key)
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let at = if join {
        sort.iter()
            .position(|(known, _)| known == key)
            .unwrap_or(next.len())
    } else {
        0
    };
    if let Some(rising) = turned {
        next.insert(at.min(next.len()), (key.clone(), rising));
    }
    next
}

/// `order` sorted by each `(column, rising)` key in turn, the first deciding
/// most. Empty cells go last either way; numbers come before words; words
/// compare without case. Ties keep their incoming order.
pub(crate) fn sorted_by(rows: &[Row], mut order: Vec<usize>, keys: &[(usize, bool)]) -> Vec<usize> {
    order.sort_by(|a, b| {
        keys.iter().fold(Ordering::Equal, |so_far, (col, rising)| {
            so_far.then_with(|| compare(&rows[*a].cells[*col], &rows[*b].cells[*col], *rising))
        })
    });
    order
}

fn compare(a: &Cell, b: &Cell, rising: bool) -> Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    let by = match (a.number(), b.number()) {
        (Some(a), Some(b)) => a.total_cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => a.words().to_lowercase().cmp(&b.words().to_lowercase()),
    };
    if rising { by } else { by.reverse() }
}
