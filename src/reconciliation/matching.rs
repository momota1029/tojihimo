use std::collections::{HashMap, VecDeque};

use crate::{Candidate, PermanentId, Snapshot, Unit};

use super::transport;

mod distance;
#[cfg(test)]
mod legacy;
#[cfg(test)]
mod tests;

use distance::{Alphabet, Scratch, TextProfile};

const SCALE: i64 = 10_000;
const CONFIRM_DISTANCE: i64 = 3_000;
const UNMATCHED_COST: i64 = 4_500;
const CANDIDATE_DISTANCE: i64 = 5_000;
const MARGIN: i64 = 500;
const MIN_COVERAGE: i64 = 7_000;
const FRAGMENT_PENALTY: i64 = 2_500;
const SECTION_RATIONALE: &str = "Matching section paths broke a near tie.";

pub(super) enum Correspondence {
    OneToOne {
        old: usize,
        new: usize,
        rationale: String,
        section_hint: bool,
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

    fn clearly_beats(&self, other: &Self) -> bool {
        other.cost > self.cost + MARGIN && other.whole > self.whole + MARGIN
    }

    fn nearly_tied(&self, other: &Self) -> bool {
        (self.cost - other.cost).abs() <= MARGIN && (self.whole - other.whole).abs() <= MARGIN
    }

    fn rationale(&self) -> String {
        self.rationale_with_flow(self.flow)
    }

    fn rationale_with_flow(&self, flow: usize) -> String {
        format!(
            "Whole-text distance {}%, transport cost {}%, and {} transported characters.",
            percent(self.whole),
            percent(self.cost),
            flow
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
    section_path: Option<Vec<PermanentId>>,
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
    let exact = snapshot.units.iter().map(|unit| {
        unit.spans
            .iter()
            .map(|&index| {
                let span = &snapshot.traversal[index];
                &sources[span.source_path.as_str()][span.range.start..span.range.end]
            })
            .collect()
    });
    unit_texts(snapshot, exact)
}

pub(super) fn unit_texts(
    snapshot: &Snapshot,
    exact: impl IntoIterator<Item = String>,
) -> Vec<Text> {
    exact
        .into_iter()
        .zip(snapshot.section_paths())
        .map(|(exact, path)| {
            let normalized = exact
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .collect();
            let section_path = path
                .into_iter()
                .map(|index| snapshot.units[index].id.clone())
                .collect();
            Text {
                exact,
                normalized,
                section_path,
            }
        })
        .collect()
}

pub(super) struct MatchingOptions<'a> {
    pub exact_only: bool,
    pub replay_in_order: bool,
    pub forced: &'a [(usize, usize)],
}

pub(super) fn correspondences(
    base: &[&Unit],
    old: &[&Text],
    target: &Snapshot,
    blocked: &[bool],
    options: MatchingOptions<'_>,
) -> Vec<Correspondence> {
    let MatchingOptions {
        exact_only,
        replay_in_order,
        forced,
    } = options;
    #[cfg(test)]
    let timer = crate::performance::time("exact matching and target text");
    let target_texts = texts(target);
    let new: Vec<_> = target_texts.iter().collect();
    if replay_in_order
        && forced.is_empty()
        && old
            .iter()
            .zip(&new)
            .all(|(old, new)| old.exact == new.exact)
        && base
            .iter()
            .zip(&target.units)
            .all(|(old, new)| old.kind == new.kind)
    {
        return (0..base.len())
            .map(|index| Correspondence::OneToOne {
                old: index,
                new: index,
                rationale: "The ordered sequence of unit texts and sources is unchanged.".into(),
                section_hint: false,
            })
            .collect();
    }
    let mut assigned = vec![false; old.len() + new.len()];
    let mut matches: Vec<_> = forced
        .iter()
        .map(|&(old_unit, new_unit)| {
            assigned[old_unit] = true;
            assigned[old.len() + new_unit] = true;
            Correspondence::OneToOne {
                old: old_unit,
                new: new_unit,
                rationale: "A saved correspondence decision identifies this observation.".into(),
                section_hint: false,
            }
        })
        .collect();
    matches.extend(exact_matches(
        base,
        &target.units,
        old,
        &new,
        blocked,
        &mut assigned,
    ));
    #[cfg(test)]
    drop(timer);
    // A unit-side baseline has no prior physical coordinates to project damage onto.
    let conservative;
    let blocked = if exact_only {
        conservative = vec![true; old.len()]
            .into_iter()
            .chain(blocked[old.len()..].iter().copied())
            .collect::<Vec<_>>();
        &conservative
    } else {
        blocked
    };
    let old_mass: Vec<_> = old.iter().map(|text| text.mass()).collect();
    let new_mass: Vec<_> = new.iter().map(|text| text.mass()).collect();

    #[cfg(test)]
    let timer = crate::performance::time("distance matrix");
    let mut pairs = candidate_pairs(base, old, &target.units, &new, &assigned);
    let mut adjacent = vec![Vec::new(); assigned.len()];
    for (index, pair) in pairs.iter().enumerate() {
        adjacent[pair.old].push(index);
        adjacent[old.len() + pair.new].push(index);
    }

    #[cfg(test)]
    drop(timer);
    let eligible = |pair: &Pair| !blocked[pair.old] && !blocked[old.len() + pair.new];
    transport::solve(&old_mass, &new_mass, &mut pairs, UNMATCHED_COST, eligible);
    for (index, pair) in pairs.iter().enumerate() {
        let after = old.len() + pair.new;
        if base[pair.old].id.is_some()
            && pair.whole <= CONFIRM_DISTANCE
            && covered(pair.flow, old_mass[pair.old].max(new_mass[pair.new]))
            && adjacent[pair.old]
                .iter()
                .chain(&adjacent[after])
                .all(|&other| {
                    other == index || (pairs[other].flow == 0 && pair.clearly_beats(&pairs[other]))
                })
        {
            assigned[pair.old] = true;
            assigned[after] = true;
            matches.push(Correspondence::OneToOne {
                old: pair.old,
                new: pair.new,
                rationale: pair.rationale(),
                section_hint: false,
            });
        }
    }

    let mut anchors = heading_anchors(base, target, &matches);
    let target_paths = target.section_paths();
    let before_section_matches = matches.len();
    loop {
        let section_paths: Vec<Option<Vec<_>>> = target_paths
            .iter()
            .map(|path| path.iter().map(|&heading| anchors[heading]).collect())
            .collect();
        let same_section = |pair: &Pair| -> Option<bool> {
            let old_path = old[pair.old].section_path.as_ref()?;
            let new_path = section_paths[pair.new].as_ref()?;
            Some(old_path.iter().eq(new_path.iter().copied()))
        };
        let preferred: Vec<_> = pairs
            .iter()
            .enumerate()
            .filter(|&(index, pair)| {
                let after = old.len() + pair.new;
                if assigned[pair.old]
                    || assigned[after]
                    || base[pair.old].id.is_none()
                    || !eligible(pair)
                    || pair.whole > CONFIRM_DISTANCE
                    || !covered(
                        old_mass[pair.old].min(new_mass[pair.new]),
                        old_mass[pair.old].max(new_mass[pair.new]),
                    )
                    || old[pair.old]
                        .section_path
                        .as_ref()
                        .is_none_or(Vec::is_empty)
                    || same_section(pair) != Some(true)
                {
                    return false;
                }

                let mut used_hint = false;
                let best = adjacent[pair.old]
                    .iter()
                    .chain(&adjacent[after])
                    .all(|&other| {
                        let alternative = &pairs[other];
                        if other == index || pair.clearly_beats(alternative) {
                            return true;
                        }
                        // A differing target heading occurrence cannot take the ID
                        // of a heading already anchored to this path.
                        let different_path = same_section(alternative) == Some(false)
                            || (alternative.old == pair.old
                                && target_paths[alternative.new] != target_paths[pair.new]);
                        let breaks_tie = pair.nearly_tied(alternative) && different_path;
                        used_hint |= breaks_tie;
                        breaks_tie
                    });
                best && used_hint
            })
            .map(|(index, _)| index)
            .collect();
        if preferred.is_empty() {
            break;
        }
        // Each preferred pair wins at both endpoints. Reserve it before
        // offering newly matched heading IDs as evidence for descendants.
        for index in preferred {
            let pair = &pairs[index];
            let reserved = old_mass[pair.old].min(new_mass[pair.new]);
            assigned[pair.old] = true;
            assigned[old.len() + pair.new] = true;
            if target.units[pair.new].heading.is_some() {
                anchors[pair.new] = base[pair.old].id.as_ref();
            }
            matches.push(Correspondence::OneToOne {
                old: pair.old,
                new: pair.new,
                rationale: format!("{} {SECTION_RATIONALE}", pair.rationale_with_flow(reserved)),
                section_hint: true,
            });
        }
    }
    if matches.len() > before_section_matches {
        // Recompute transport so no split or merge uses the reserved text mass.
        for pair in &mut pairs {
            pair.flow = 0;
        }
        transport::solve(&old_mass, &new_mass, &mut pairs, UNMATCHED_COST, |pair| {
            eligible(pair) && !assigned[pair.old] && !assigned[old.len() + pair.new]
        });
    }

    #[cfg(test)]
    let _timer = crate::performance::time("components and split/merge");
    for node in 0..assigned.len() {
        if !assigned[node] {
            let component = Component::collect(node, &mut assigned, &adjacent, &pairs, old.len());
            matches.push(component.classify(base, old, &new, blocked));
        }
    }
    matches
}

fn candidate_pairs(
    base: &[&Unit],
    old: &[&Text],
    target: &[Unit],
    new: &[&Text],
    assigned: &[bool],
) -> Vec<Pair> {
    #[cfg(test)]
    if crate::performance::legacy_matcher() {
        return legacy::candidate_pairs(base, old, target, new, assigned);
    }

    let old_remaining = old.iter().enumerate().filter(|(i, _)| !assigned[*i]);
    let new_remaining = new
        .iter()
        .enumerate()
        .filter(|(i, _)| !assigned[old.len() + *i]);
    if old_remaining.clone().next().is_none() || new_remaining.clone().next().is_none() {
        return Vec::new();
    }

    let mut alphabet = Alphabet::default();
    let old_encoded: Vec<_> = old_remaining
        .map(|(index, text)| (index, alphabet.encode(&text.normalized)))
        .collect();
    let new_encoded: Vec<_> = new_remaining
        .map(|(index, text)| (index, alphabet.encode(&text.normalized)))
        .collect();
    let mut by_kind = HashMap::<_, Vec<_>>::new();
    for (index, encoded) in new_encoded {
        by_kind
            .entry(target[index].kind)
            .or_default()
            .push((index, TextProfile::new(encoded, alphabet.size())));
    }

    let mut pairs = Vec::new();
    let mut scratch = Scratch::default();
    for (left, encoded) in old_encoded {
        if let Some(remaining) = by_kind.get(&base[left].kind) {
            let profile = TextProfile::new(encoded, alphabet.size());
            for (right, other) in remaining {
                if let Some((whole, cost)) = profile.scores(other, &mut scratch) {
                    pairs.push(Pair::new(left, *right, whole, cost));
                }
            }
        }
    }
    pairs
}

fn heading_anchors<'a>(
    base: &[&'a Unit],
    target: &Snapshot,
    matches: &[Correspondence],
) -> Vec<Option<&'a PermanentId>> {
    let mut anchors = vec![None; target.units.len()];
    for matched in matches {
        if let Correspondence::OneToOne { old, new, .. } = *matched {
            if target.units[new].heading.is_some() {
                anchors[new] = base[old].id.as_ref();
            }
        }
    }
    anchors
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
        assigned: &[bool],
    ) -> HashMap<(crate::UnitKind, &'a str), Vec<usize>> {
        let mut groups = HashMap::<_, Vec<_>>::new();
        for (index, (unit, text)) in units
            .into_iter()
            .zip(texts)
            .enumerate()
            .filter(|(index, _)| !assigned[*index])
        {
            groups
                .entry((unit.kind, text.exact.as_str()))
                .or_default()
                .push(index);
        }
        groups
    }
    let left = groups(base.iter().copied(), old, &assigned[..old.len()]);
    let right = groups(target, new, &assigned[old.len()..]);
    let mut matches = Vec::new();
    for (index, unit) in base.iter().enumerate() {
        let key = (unit.kind, old[index].exact.as_str());
        if !assigned[index] && unit.id.is_some() && !blocked[index] && left[&key].len() == 1 {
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
                    section_hint: false,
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
                let nominal: usize = many.iter().map(|&index| other[index].mass()).sum();
                let whole = one[single].mass();
                if let Some(distance) = group_score(
                    one[single],
                    other,
                    many,
                    covered(nominal.min(whole), nominal.max(whole)),
                ) {
                    let total: usize = self.pairs.iter().map(|pair| pair.flow).sum();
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

fn group_score(whole: &Text, texts: &[&Text], indices: &[usize], coverage: bool) -> Option<i64> {
    #[cfg(test)]
    if crate::performance::legacy_matcher() {
        let score = legacy::group_distance(whole, indices.iter().map(|&index| texts[index]));
        return (coverage && score <= CANDIDATE_DISTANCE).then_some(score);
    }

    if !coverage {
        return None;
    }
    let fragments: Vec<_> = indices
        .iter()
        .map(|&index| texts[index].normalized.as_slice())
        .collect();
    distance::group_score(&whole.normalized, &fragments)
}
