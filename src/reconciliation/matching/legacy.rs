use crate::Unit;

use super::{ratio, Pair, Text, CANDIDATE_DISTANCE, FRAGMENT_PENALTY, SCALE};

pub(super) fn candidate_pairs(
    base: &[&Unit],
    old: &[&Text],
    target: &[Unit],
    new: &[&Text],
    assigned: &[bool],
) -> Vec<Pair> {
    let mut pairs = Vec::new();
    for (left, old_text) in old.iter().enumerate().filter(|(i, _)| !assigned[*i]) {
        for (right, new_text) in new.iter().enumerate() {
            if assigned[old.len() + right] || base[left].kind != target[right].kind {
                continue;
            }
            if let Some((whole, cost)) = pair_scores(old_text, new_text) {
                pairs.push(Pair::new(left, right, whole, cost));
            }
        }
    }
    pairs
}

pub(super) fn pair_scores(a: &Text, b: &Text) -> Option<(i64, i64)> {
    let whole = whole_distance(&a.normalized, &b.normalized);
    let cost = whole.min(fragment_cost(a, b));
    (cost <= CANDIDATE_DISTANCE).then_some((whole, cost))
}

fn whole_distance(a: &[char], b: &[char]) -> i64 {
    ratio(edit_distance(a, b, false), a.len().max(b.len()))
}

fn fragment_cost(a: &Text, b: &Text) -> i64 {
    let mut short = a.normalized.as_slice();
    let mut long = b.normalized.as_slice();
    if short.len() > long.len() {
        std::mem::swap(&mut short, &mut long);
    }
    if short.is_empty() || ratio(short.len(), long.len()) > 8_500 {
        return SCALE;
    }
    ratio(edit_distance(short, long, true), short.len()) + FRAGMENT_PENALTY
}

pub(super) fn group_distance<'a>(
    whole: &Text,
    fragments: impl Iterator<Item = &'a Text> + Clone,
) -> i64 {
    let joined: Vec<_> = fragments
        .clone()
        .flat_map(|text| text.normalized.iter().copied())
        .collect();
    let spaced = fragments
        .map(|text| text.normalized.as_slice())
        .collect::<Vec<_>>()
        .join(&' ');
    whole_distance(&whole.normalized, &joined).min(whole_distance(&whole.normalized, &spaced))
}

pub(super) fn edit_distance(a: &[char], b: &[char], substring: bool) -> usize {
    if a == b {
        return 0;
    }
    let (a, b) = if !substring && a.len() < b.len() {
        (b, a)
    } else {
        (a, b)
    };
    let mut row: Vec<_> = if substring {
        vec![0; b.len() + 1]
    } else {
        (0..=b.len()).collect()
    };
    for (index, left) in a.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = index + 1;
        for (column, right) in b.iter().enumerate() {
            let above = row[column + 1];
            row[column + 1] = (diagonal + usize::from(left != right))
                .min(above + 1)
                .min(row[column] + 1);
            diagonal = above;
        }
    }
    if substring {
        row.into_iter().min().unwrap_or(0)
    } else {
        row[b.len()]
    }
}
