use std::collections::{HashMap, VecDeque};

use crate::{Candidate, Snapshot, Unit};

use super::transport;

const SCALE: i64 = 10_000;
const CONFIRM_DISTANCE: i64 = 3_000;
const UNMATCHED_COST: i64 = 4_500;
const CANDIDATE_DISTANCE: i64 = 5_000;
const MARGIN: i64 = 500;
const MIN_COVERAGE: i64 = 7_000;
const FRAGMENT_PENALTY: i64 = 2_500;

pub(super) enum Correspondence {
    OneToOne {
        old: usize,
        new: usize,
        rationale: String,
    },
    Split {
        old: usize,
        children: Vec<usize>,
        inheritor: usize,
        rationale: String,
    },
    Merge {
        parents: Vec<usize>,
        new: usize,
        survivor: usize,
        rationale: String,
    },
    Insert(usize),
    Delete(usize),
    Unresolved {
        before: Vec<usize>,
        after: Vec<usize>,
        candidates: Vec<Candidate>,
        rationale: String,
        damaged: bool,
    },
}

pub(super) struct Pair {
    pub old: usize,
    pub new: usize,
    whole: i64,
    pub cost: i64,
    pub flow: usize,
}

impl Pair {
    pub(super) fn new(old: usize, new: usize, whole: i64, cost: i64) -> Self {
        Self {
            old,
            new,
            whole,
            cost,
            flow: 0,
        }
    }

    fn rationale(&self) -> String {
        format!(
            "Whole-text distance {}%, transport cost {}%, and {} transported characters.",
            percent(self.whole),
            percent(self.cost),
            self.flow
        )
    }

    fn candidate(&self, old: &Text, new: &Text) -> Candidate {
        let mut rationale = self.rationale();
        if old.exact == new.exact {
            rationale.insert_str(0, "Exact text matches. ");
        }
        Candidate {
            before: vec![self.old],
            after: vec![self.new],
            rationale,
        }
    }
}

pub(super) struct Text {
    exact: String,
    normalized: Vec<char>,
}

impl Text {
    fn mass(&self) -> usize {
        self.normalized.len().max(1)
    }
}

pub(super) fn texts(snapshot: &Snapshot) -> Vec<Text> {
    let sources: HashMap<_, _> = snapshot
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.original_text.as_str()))
        .collect();
    snapshot
        .units
        .iter()
        .map(|unit| {
            let exact: String = unit
                .spans
                .iter()
                .map(|&index| {
                    let span = &snapshot.traversal[index];
                    &sources[span.source_path.as_str()][span.range.start..span.range.end]
                })
                .collect();
            let normalized = exact
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .collect();
            Text { exact, normalized }
        })
        .collect()
}

pub(super) fn correspondences(
    base: &[&Unit],
    old: &[&Text],
    target: &Snapshot,
    blocked: &[bool],
) -> Vec<Correspondence> {
    let target_texts = texts(target);
    let new: Vec<_> = target_texts.iter().collect();
    let mut assigned = vec![false; old.len() + new.len()];
    let mut matches = exact_matches(base, &target.units, old, &new, blocked, &mut assigned);
    let old_mass: Vec<_> = old.iter().map(|text| text.mass()).collect();
    let new_mass: Vec<_> = new.iter().map(|text| text.mass()).collect();

    let mut pairs = Vec::new();
    let mut adjacent = vec![Vec::new(); assigned.len()];
    for (left, old_text) in old.iter().enumerate().filter(|(i, _)| !assigned[*i]) {
        for (right, new_text) in new.iter().enumerate() {
            if assigned[old.len() + right] || base[left].kind != target.units[right].kind {
                continue;
            }
            let whole = whole_distance(&old_text.normalized, &new_text.normalized);
            let cost = whole.min(fragment_cost(old_text, new_text));
            if cost <= CANDIDATE_DISTANCE {
                adjacent[left].push(pairs.len());
                adjacent[old.len() + right].push(pairs.len());
                pairs.push(Pair::new(left, right, whole, cost));
            }
        }
    }

    transport::solve(&old_mass, &new_mass, &mut pairs, UNMATCHED_COST, |pair| {
        !blocked[pair.old] && !blocked[old.len() + pair.new]
    });
    for (index, pair) in pairs.iter().enumerate() {
        let after = old.len() + pair.new;
        if base[pair.old].id.is_some()
            && pair.whole <= CONFIRM_DISTANCE
            && covered(pair.flow, old_mass[pair.old].max(new_mass[pair.new]))
            && adjacent[pair.old]
                .iter()
                .chain(&adjacent[after])
                .all(|&other| {
                    other == index
                        || (pairs[other].flow == 0
                            && pairs[other].cost > pair.cost + MARGIN
                            && pairs[other].whole > pair.whole + MARGIN)
                })
        {
            assigned[pair.old] = true;
            assigned[after] = true;
            matches.push(Correspondence::OneToOne {
                old: pair.old,
                new: pair.new,
                rationale: pair.rationale(),
            });
        }
    }

    for node in 0..assigned.len() {
        if !assigned[node] {
            let component = Component::collect(node, &mut assigned, &adjacent, &pairs, old.len());
            matches.push(component.classify(base, old, &new, blocked));
        }
    }
    matches
}

fn exact_matches(
    base: &[&Unit],
    target: &[Unit],
    old: &[&Text],
    new: &[&Text],
    blocked: &[bool],
    assigned: &mut [bool],
) -> Vec<Correspondence> {
    fn groups<'a>(
        units: impl IntoIterator<Item = &'a Unit>,
        texts: &[&'a Text],
    ) -> HashMap<(crate::UnitKind, &'a str), Vec<usize>> {
        let mut groups = HashMap::<_, Vec<_>>::new();
        for (index, (unit, text)) in units.into_iter().zip(texts).enumerate() {
            groups
                .entry((unit.kind, text.exact.as_str()))
                .or_default()
                .push(index);
        }
        groups
    }
    let left = groups(base.iter().copied(), old);
    let right = groups(target, new);
    let mut matches = Vec::new();
    for (index, unit) in base.iter().enumerate() {
        let key = (unit.kind, old[index].exact.as_str());
        if unit.id.is_some() && !blocked[index] && left[&key].len() == 1 {
            if let Some(&[new_index]) = right.get(&key).map(Vec::as_slice) {
                if blocked[old.len() + new_index] {
                    continue;
                }
                assigned[index] = true;
                assigned[old.len() + new_index] = true;
                matches.push(Correspondence::OneToOne {
                    old: index,
                    new: new_index,
                    rationale: "Exact source text occurs once for this unit kind on each side."
                        .into(),
                });
            }
        }
    }
    matches
}

struct Component<'a> {
    before: Vec<usize>,
    after: Vec<usize>,
    pairs: Vec<&'a Pair>,
}

impl<'a> Component<'a> {
    fn collect(
        root: usize,
        assigned: &mut [bool],
        adjacent: &[Vec<usize>],
        pairs: &'a [Pair],
        old_count: usize,
    ) -> Self {
        let mut component = Self {
            before: Vec::new(),
            after: Vec::new(),
            pairs: Vec::new(),
        };
        let mut queue = VecDeque::from([root]);
        assigned[root] = true;
        while let Some(node) = queue.pop_front() {
            let is_old = node < old_count;
            if is_old {
                component.before.push(node);
            } else {
                component.after.push(node - old_count);
            }
            for &index in &adjacent[node] {
                let pair = &pairs[index];
                let neighbor = if is_old {
                    old_count + pair.new
                } else {
                    pair.old
                };
                if !assigned[neighbor] {
                    assigned[neighbor] = true;
                    queue.push_back(neighbor);
                }
            }
        }
        component.before.sort_unstable();
        component.after.sort_unstable();
        for &left in &component.before {
            component.pairs.extend(
                adjacent[left]
                    .iter()
                    .map(|&index| &pairs[index])
                    .filter(|pair| component.after.binary_search(&pair.new).is_ok()),
            );
        }
        component
    }

    fn classify(
        self,
        base: &[&Unit],
        old: &[&Text],
        new: &[&Text],
        blocked: &[bool],
    ) -> Correspondence {
        let has_ids = self.before.iter().all(|&index| base[index].id.is_some());
        let damaged = self.before.iter().any(|&index| blocked[index])
            || self.after.iter().any(|&index| blocked[old.len() + index]);
        let mut group_candidate = None;
        let rationale = match (self.before.as_slice(), self.after.as_slice()) {
            _ if damaged => "Damaged scan evidence prevents confirming these identities.",
            ([], [index]) => return Correspondence::Insert(*index),
            ([index], []) if has_ids => return Correspondence::Delete(*index),
            (_, []) => "The prior unit has an unresolved identity and no current candidate.",
            _ if !has_ids => "The prior correspondence still contains an unresolved identity.",
            ([single], many) | (many, [single]) if many.len() > 1 => {
                let single = *single;
                let split = self.before.len() == 1;
                let (one, other) = if split { (old, new) } else { (new, old) };
                let distance = group_distance(one[single], many.iter().map(|&index| other[index]));
                let total: usize = self.pairs.iter().map(|pair| pair.flow).sum();
                let nominal: usize = many.iter().map(|&index| other[index].mass()).sum();
                let whole = one[single].mass();
                if distance <= CANDIDATE_DISTANCE && covered(nominal.min(whole), nominal.max(whole))
                {
                    let rationale = format!(
                        "Combined text distance {}% and {} transported characters.",
                        percent(distance),
                        total
                    );
                    let complete = covered(total, one[single].mass())
                        && self.pairs.iter().all(|pair| {
                            let index = if split { pair.new } else { pair.old };
                            covered(pair.flow, other[index].mass())
                        });
                    if distance <= CONFIRM_DISTANCE && complete {
                        if let Some(winner) = dominant(many, other, total, one[single].mass()) {
                            return if split {
                                Correspondence::Split {
                                    old: single,
                                    children: self.after,
                                    inheritor: winner,
                                    rationale,
                                }
                            } else {
                                Correspondence::Merge {
                                    parents: self.before,
                                    new: single,
                                    survivor: winner,
                                    rationale,
                                }
                            };
                        }
                    }
                    group_candidate = Some(Candidate {
                        before: self.before.clone(),
                        after: self.after.clone(),
                        rationale,
                    });
                }
                "The combined text, transport coverage, or inheritance margin requires review."
            }
            ([_], [_]) => "The distance or transport coverage is insufficient to confirm identity.",
            _ => "Multiple units have competing correspondences.",
        };
        let candidates = self
            .pairs
            .iter()
            .map(|pair| pair.candidate(old[pair.old], new[pair.new]))
            .chain(group_candidate)
            .collect();
        Correspondence::Unresolved {
            before: self.before,
            after: self.after,
            candidates,
            rationale: rationale.into(),
            damaged,
        }
    }
}

// Even if the minimum-cost plan can allocate mass in several ways, the winner must
// carry more mass than any other participant by an amount exceeding the review margin.
fn dominant(indices: &[usize], texts: &[&Text], total: usize, whole: usize) -> Option<usize> {
    let count: usize = indices.iter().map(|&index| texts[index].mass()).sum();
    let mut largest = 0;
    let mut second = 0;
    let mut winner = None;
    for &index in indices {
        let mass = texts[index].mass();
        if mass > largest {
            second = largest;
            largest = mass;
            winner = Some(index);
        } else {
            second = second.max(mass);
        }
    }
    let lower_bound = total.saturating_sub(count - largest);
    let upper_bound = total.min(second);
    winner.filter(|_| ratio(lower_bound.saturating_sub(upper_bound), whole) > MARGIN)
}

fn covered(flow: usize, mass: usize) -> bool {
    (flow as u128) * SCALE as u128 >= (mass as u128) * MIN_COVERAGE as u128
}

fn ratio(amount: usize, total: usize) -> i64 {
    let total = total.max(1) as u128;
    ((amount as u128 * SCALE as u128 + total / 2) / total) as i64
}

fn percent(score: i64) -> String {
    format!("{}.{:02}", score / 100, score % 100)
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

fn group_distance<'a>(whole: &Text, fragments: impl Iterator<Item = &'a Text> + Clone) -> i64 {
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

fn edit_distance(a: &[char], b: &[char], substring: bool) -> usize {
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
