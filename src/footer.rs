use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::kitty::Screen;

#[derive(Default)]
pub(crate) struct Shortcuts {
    entries: Vec<(&'static str, Vec<KeyCode>)>,
}

impl Shortcuts {
    pub(crate) fn add(&mut self, label: &'static str, keys: &[KeyCode]) {
        self.entries.push((label, keys.to_vec()));
    }

    fn labels(&self, screen: Screen) -> (&'static str, bool) {
        let width = usize::from(screen.columns());
        let labels = self
            .entries
            .iter()
            .map(|&(label, _)| label.width())
            .sum::<usize>();
        let gaps = self.entries.len().saturating_sub(1);
        if labels.saturating_add(gaps.saturating_mul(3)) <= width {
            ("   ", false)
        } else if labels.saturating_add(gaps) <= width {
            (" ", false)
        } else {
            (" ", true)
        }
    }

    fn segments(&self, screen: Screen) -> impl Iterator<Item = (&str, &[KeyCode])> {
        let (_, compact) = self.labels(screen);
        self.entries.iter().map(move |&(label, ref keys)| {
            let visible = if compact {
                label.split_once(' ').map_or(label, |(chord, _)| chord)
            } else {
                label
            };
            (visible, keys.as_slice())
        })
    }

    pub(crate) fn text(&self, screen: Screen) -> String {
        let (gap, _) = self.labels(screen);
        self.segments(screen)
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
            .join(gap)
    }

    pub(crate) fn hit(&self, screen: Screen, mouse: MouseEvent) -> Option<KeyCode> {
        if mouse.kind != MouseEventKind::Up(MouseButton::Left)
            || mouse.row != screen.page_rows().saturating_add(1)
            || mouse.row >= screen.rows()
            || mouse.column >= screen.columns()
        {
            return None;
        }
        let mut column = usize::from(mouse.column);
        let (gap, _) = self.labels(screen);
        for (label, keys) in self.segments(screen) {
            let width = label.width();
            if column < width {
                return shortcut_key(label, keys, column);
            }
            let occupied = width.saturating_add(gap.len());
            column = column.checked_sub(occupied)?;
        }
        None
    }
}

fn shortcut_key(label: &str, keys: &[KeyCode], column: usize) -> Option<KeyCode> {
    if keys.len() <= 1 {
        return keys.first().copied();
    }
    let (chord, action) = label.split_once(' ').unwrap_or((label, ""));
    let chord_width = chord.width();
    let index = if column < chord_width {
        chord
            .chars()
            .take(column.saturating_add(1))
            .filter(|symbol| !matches!(symbol, '[' | ']' | '/'))
            .count()
            .saturating_sub(1)
    } else {
        column
            .saturating_sub(chord_width.saturating_add(1))
            .saturating_mul(keys.len())
            .checked_div(action.width())
            .unwrap_or_default()
    };
    keys.get(index.min(keys.len().saturating_sub(1))).copied()
}

pub(crate) fn shortcuts(labels: &[(&'static str, KeyCode)]) -> Shortcuts {
    let mut bar = Shortcuts::default();
    for &(label, key) in labels {
        bar.add(label, &[key]);
    }
    bar
}

fn fit(text: &str, width: usize, tail: bool) -> String {
    let mut remaining = width;
    let clusters = text
        .graphemes(true)
        .filter(|part| !part.chars().any(char::is_control));
    let mut append = |part: &&str| {
        let size = part.width();
        if size > remaining {
            return false;
        }
        remaining = remaining.saturating_sub(size);
        true
    };
    if tail {
        let mut parts: Vec<_> = clusters.rev().take_while(&mut append).collect();
        parts.reverse();
        parts.concat()
    } else {
        clusters.take_while(append).collect()
    }
}

pub(crate) fn status(screen: Screen, leading: &str, trailing: &str, editing: bool) -> String {
    let width = usize::from(screen.columns());
    let right_limit = if editing {
        width.saturating_mul(2).checked_div(3).unwrap_or_default()
    } else {
        width
    };
    let right = fit(trailing, right_limit, false);
    if right.is_empty() {
        return fit(leading, width, editing);
    }
    let left_limit = width.saturating_sub(right.width()).saturating_sub(2);
    let left = if editing && leading.width() > left_limit && left_limit > 2 {
        let tail = fit(leading, left_limit.saturating_sub(2), true);
        format!("/ {tail}")
    } else {
        fit(leading, left_limit, editing)
    };
    let padding = width
        .saturating_sub(left.width())
        .saturating_sub(right.width());
    format!("{left}{:padding$}{right}", "")
}
