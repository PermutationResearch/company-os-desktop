//! Pure geometry and number formatting for charts. Nothing here touches gpui
//! elements, so every rule is unit-testable.

use super::spec::{TreeNode, ValueFormat};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    fn inset(&self, left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect::new(
            self.x + left,
            self.y + top,
            (self.w - left - right).max(0.0),
            (self.h - top - bottom).max(0.0),
        )
    }
}

/// Squarified treemap (Bruls, Huizing, van Wijk): lay `values` (sorted
/// largest first) into `area`, keeping tiles close to square.
pub fn squarify(values: &[f64], area: Rect) -> Vec<Rect> {
    let total: f64 = values.iter().map(|v| v.max(0.0)).sum();
    let mut out = vec![Rect::default(); values.len()];
    if total <= 0.0 || area.w <= 0.0 || area.h <= 0.0 {
        return out;
    }
    let scale = (area.w as f64 * area.h as f64) / total;
    let areas: Vec<f64> = values.iter().map(|v| v.max(0.0) * scale).collect();
    let mut rest = area;
    let mut start = 0;
    while start < areas.len() {
        let side = rest.w.min(rest.h) as f64;
        let mut end = start + 1;
        let mut best = worst(&areas[start..end], side);
        while end < areas.len() {
            let next = worst(&areas[start..end + 1], side);
            if next > best {
                break;
            }
            best = next;
            end += 1;
        }
        let row: f64 = areas[start..end].iter().sum();
        if rest.w >= rest.h {
            let width = if rest.h > 0.0 {
                (row / rest.h as f64) as f32
            } else {
                0.0
            };
            let mut y = rest.y;
            for ix in start..end {
                let h = if row > 0.0 {
                    (areas[ix] / row) as f32 * rest.h
                } else {
                    0.0
                };
                out[ix] = Rect::new(rest.x, y, width, h);
                y += h;
            }
            rest = Rect::new(rest.x + width, rest.y, (rest.w - width).max(0.0), rest.h);
        } else {
            let height = if rest.w > 0.0 {
                (row / rest.w as f64) as f32
            } else {
                0.0
            };
            let mut x = rest.x;
            for ix in start..end {
                let w = if row > 0.0 {
                    (areas[ix] / row) as f32 * rest.w
                } else {
                    0.0
                };
                out[ix] = Rect::new(x, rest.y, w, height);
                x += w;
            }
            rest = Rect::new(rest.x, rest.y + height, rest.w, (rest.h - height).max(0.0));
        }
        start = end;
    }
    out
}

/// The worst aspect ratio of a row of `areas` laid along a side of `side`.
fn worst(areas: &[f64], side: f64) -> f64 {
    let sum: f64 = areas.iter().sum();
    if sum <= 0.0 || side <= 0.0 {
        return f64::INFINITY;
    }
    let max = areas.iter().copied().fold(f64::MIN, f64::max);
    let min = areas
        .iter()
        .copied()
        .fold(f64::MAX, f64::min)
        .max(f64::EPSILON);
    let side2 = side * side;
    let sum2 = sum * sum;
    (side2 * max / sum2).max(sum2 / (side2 * min))
}

/// One drawn rectangle of a nested treemap.
#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub rect: Rect,
    /// Child names from the laid-out root.
    pub path: Vec<String>,
    pub name: String,
    pub value: f64,
    pub heat: f64,
    pub test: bool,
    pub dir: bool,
    /// Whether a directory had room for its name strip.
    pub labeled: bool,
}

pub const DIR_HEADER: f32 = 16.0;
const DIR_PAD: f32 = 2.0;
const MIN_TILE: f32 = 2.5;

/// Nested treemap of `root`'s children inside `area`. Directories get a name
/// strip when there is room; recursion stops when tiles get too small to see.
pub fn nest(root: &TreeNode, area: Rect) -> Vec<Tile> {
    let mut tiles = Vec::new();
    nest_into(root, area, &mut Vec::new(), &mut tiles);
    tiles
}

fn nest_into(node: &TreeNode, area: Rect, path: &mut Vec<String>, out: &mut Vec<Tile>) {
    let mut children: Vec<(&TreeNode, f64)> = node
        .children
        .iter()
        .map(|child| (child, child.total()))
        .filter(|(_, total)| *total > 0.0)
        .collect();
    children.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
    let values: Vec<f64> = children.iter().map(|(_, total)| *total).collect();
    for ((child, total), rect) in children.into_iter().zip(squarify(&values, area)) {
        if rect.w < MIN_TILE || rect.h < MIN_TILE {
            continue;
        }
        path.push(child.name.clone());
        let dir = !child.is_leaf();
        let labeled = dir && rect.w >= 48.0 && rect.h >= DIR_HEADER + 18.0;
        out.push(Tile {
            rect,
            path: path.clone(),
            name: child.name.clone(),
            value: total,
            heat: if dir { 0.0 } else { child.heat.unwrap_or(0.0) },
            test: child.test,
            dir,
            labeled,
        });
        if dir {
            let inner = if labeled {
                rect.inset(DIR_PAD, DIR_HEADER, DIR_PAD, DIR_PAD)
            } else {
                rect.inset(1.0, 1.0, 1.0, 1.0)
            };
            nest_into(child, inner, path, out);
        }
        path.pop();
    }
}

/// The deepest tile under a point, preferring files over their directories.
pub fn hit(tiles: &[Tile], x: f32, y: f32) -> Option<usize> {
    tiles
        .iter()
        .enumerate()
        .filter(|(_, tile)| tile.rect.contains(x, y))
        .max_by_key(|(_, tile)| (tile.path.len(), !tile.dir))
        .map(|(ix, _)| ix)
}

/// Bottom and top of each series at each x. Stacked series pile up in order;
/// `percent` scales each x so the stack reaches 100.
pub fn stack(series: &[Vec<Option<f64>>], stacked: bool, percent: bool) -> Vec<Vec<(f64, f64)>> {
    let len = series.first().map_or(0, Vec::len);
    let totals: Vec<f64> = (0..len)
        .map(|x| {
            series
                .iter()
                .map(|s| s.get(x).copied().flatten().unwrap_or(0.0).max(0.0))
                .sum()
        })
        .collect();
    let mut base = vec![0.0; len];
    series
        .iter()
        .map(|values| {
            (0..len)
                .map(|x| {
                    let mut value = values.get(x).copied().flatten().unwrap_or(0.0);
                    if percent {
                        value = if totals[x] > 0.0 {
                            value.max(0.0) / totals[x] * 100.0
                        } else {
                            0.0
                        };
                    }
                    if stacked {
                        let bottom = base[x];
                        base[x] += value;
                        (bottom, bottom + value)
                    } else {
                        (0.0, value)
                    }
                })
                .collect()
        })
        .collect()
}

/// A rounded axis maximum and its tick step for values up to `max`.
pub fn nice_axis(max: f64, ticks: usize) -> (f64, f64) {
    if !(max.is_finite()) || max <= 0.0 {
        return (1.0, 0.25);
    }
    let raw = max / ticks.max(1) as f64;
    let magnitude = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .map(|m| m * magnitude)
        .find(|step| *step >= raw)
        .unwrap_or(10.0 * magnitude);
    ((max / step).ceil() * step, step)
}

pub fn format_value(value: f64, format: ValueFormat) -> String {
    match format {
        ValueFormat::Percent => {
            if value.abs() < 10.0 && value.fract().abs() > 0.05 {
                format!("{value:.1}%")
            } else {
                format!("{value:.0}%")
            }
        }
        ValueFormat::Compact => compact(value),
        ValueFormat::Duration => duration(value),
        ValueFormat::Bytes => bytes(value),
        ValueFormat::Number => {
            if value.fract().abs() < 1e-9 {
                group_thousands(value as i64)
            } else if value.abs() >= 100.0 {
                format!("{value:.0}")
            } else {
                format!("{value:.2}")
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_owned()
            }
        }
    }
}

pub fn compact(value: f64) -> String {
    let abs = value.abs();
    let (scaled, suffix) = if abs >= 1e9 {
        (value / 1e9, "B")
    } else if abs >= 1e6 {
        (value / 1e6, "M")
    } else if abs >= 1e3 {
        (value / 1e3, "k")
    } else {
        return format_value(value, ValueFormat::Number);
    };
    if scaled.abs() >= 100.0 {
        format!("{scaled:.0}{suffix}")
    } else if scaled.abs() >= 10.0 {
        format!("{scaled:.1}{suffix}")
    } else {
        format!("{scaled:.2}{suffix}")
    }
}

fn bytes(value: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut scaled = value;
    let mut unit = 0;
    while scaled.abs() >= 1000.0 && unit + 1 < UNITS.len() {
        scaled /= 1000.0;
        unit += 1;
    }
    if unit == 0 || scaled.abs() >= 100.0 {
        format!("{scaled:.0} {}", UNITS[unit])
    } else {
        format!("{scaled:.1} {}", UNITS[unit])
    }
}

/// A rounded axis range covering `lo..=hi` (either may be negative), with
/// its tick step: `(min, max, step)`.
pub fn nice_range(lo: f64, hi: f64, ticks: usize) -> (f64, f64, f64) {
    if !lo.is_finite() || !hi.is_finite() {
        return (0.0, 1.0, 0.25);
    }
    let (lo, hi) = (lo.min(0.0), hi.max(0.0));
    let span = (hi - lo).max(f64::EPSILON);
    let (_, step) = nice_axis(span, ticks);
    ((lo / step).floor() * step, (hi / step).ceil() * step, step)
}

/// How `value` compares with `base`, as the reader would say it: "-33%",
/// "+50%", "23× less", "4.2× more", "same". `None` when either is not
/// positive (a factor needs both).
pub fn change_label(base: f64, value: f64) -> Option<String> {
    if !(base > 0.0 && value > 0.0) || !base.is_finite() || !value.is_finite() {
        return None;
    }
    let factor = value / base;
    let times = |x: f64| {
        if x >= 10.0 {
            format!("{x:.0}")
        } else {
            format!("{x:.1}")
        }
    };
    Some(if (factor - 1.0).abs() < 0.005 {
        "same".into()
    } else if factor < 1.0 {
        if factor >= 0.5 {
            format!("-{:.0}%", (1.0 - factor) * 100.0)
        } else {
            format!("{}× less", times(1.0 / factor))
        }
    } else if factor < 2.0 {
        format!("+{:.0}%", (factor - 1.0) * 100.0)
    } else {
        format!("{}× more", times(factor))
    })
}

fn duration(seconds: f64) -> String {
    if seconds < 60.0 {
        format!("{seconds:.0} s")
    } else if seconds < 3600.0 {
        format!("{:.1} min", seconds / 60.0)
    } else {
        format!("{:.1} h", seconds / 3600.0)
    }
}

pub fn group_thousands(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if value < 0 {
        out.push('-');
    }
    for (ix, ch) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Up to `max` evenly spaced indices into `len` labels, always including the
/// first; used to thin x-axis labels.
pub fn label_indices(len: usize, max: usize) -> Vec<usize> {
    if len == 0 || max == 0 {
        return Vec::new();
    }
    if len <= max {
        return (0..len).collect();
    }
    let step = len.div_ceil(max);
    (0..len).step_by(step).collect()
}

/// A position along the heat scale: 0 for none, then log-scaled up to the
/// map's hottest value so a few hot files don't wash out the rest.
pub fn heat_t(heat: f64, max: f64) -> f32 {
    if heat <= 0.0 || max <= 0.0 {
        return 0.0;
    }
    ((heat.ln_1p() / max.ln_1p()) as f32).clamp(0.0, 1.0)
}
