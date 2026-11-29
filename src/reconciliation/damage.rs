use std::collections::{HashMap, HashSet};

use crate::validation::StaleOrigin;
use crate::{ByteRange, Snapshot, SourceSpan, Unit};

/// Project damage onto prior source ranges. Unchanged text anchors delimit where a
/// missing or malformed new unit could have come from, including across byte shifts.
pub(super) fn protected_units(
    old: &Snapshot,
    new: &Snapshot,
    regions: &[SourceSpan],
    tex_damage: Option<&[bool]>,
) -> Vec<bool> {
    if regions.is_empty() && tex_damage.is_none() {
        return vec![false; old.units.len()];
    }
    let old_sources: HashMap<_, _> = old
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.original_text.as_str()))
        .collect();
    let new_sources: HashMap<_, _> = new
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.original_text.as_str()))
        .collect();
    let damaged_text: Vec<_> = regions
        .iter()
        .map(|region| {
            &new_sources[region.source_path.as_str()][region.range.start..region.range.end]
        })
        .collect();
    let mut anchors = HashMap::new();
    let mut projected = HashMap::<&str, Vec<ByteRange>>::new();
    for region in regions {
        let path = region.source_path.as_str();
        let Some(&prior) = old_sources.get(path) else {
            continue;
        };
        let anchor = anchors
            .entry(path)
            .or_insert_with(|| Anchors::new(prior, new_sources[path]));
        projected
            .entry(path)
            .or_default()
            .push(anchor.project(&region.range));
    }
    // A clean occurrence can share physical bytes with a damaged input elsewhere.
    // Stable fragments and bytes identify when that occurrence already survived the scan.
    let mut clean_aliases = HashSet::new();
    if let Some(damaged) = tex_damage {
        for (unit, &damaged) in new.units.iter().zip(damaged) {
            if !damaged
                && unit.spans.iter().any(|&index| {
                    let span = &new.traversal[index];
                    regions.iter().any(|region| region.intersects(span))
                })
            {
                clean_aliases.insert(physical_unit(new, unit));
            }
        }
    }
    old.units
        .iter()
        .map(|unit| {
            let spans = || unit.spans.iter().map(|&index| &old.traversal[index]);
            // When a scan could not read or visit an input, its bytes may be absent entirely.
            if tex_damage.is_some()
                && spans().any(|span| !new_sources.contains_key(span.source_path.as_str()))
            {
                return true;
            }
            if !clean_aliases.is_empty() && clean_aliases.contains(&physical_unit(old, unit)) {
                return false;
            }
            if spans().any(|span| {
                projected
                    .get(span.source_path.as_str())
                    .is_some_and(|regions| {
                        regions.iter().any(|range| range.intersects(&span.range))
                    })
            }) {
                return true;
            }
            // An unparsed region may contain a moved unit even if its path changed.
            let text: String = spans()
                .map(|span| {
                    &old_sources[span.source_path.as_str()][span.range.start..span.range.end]
                })
                .collect();
            let text = text.trim();
            !text.is_empty() && damaged_text.iter().any(|region| region.contains(text))
        })
        .collect()
}

fn physical_unit<'a>(
    snapshot: &'a Snapshot,
    unit: &'a Unit,
) -> (crate::UnitKind, &'a str, Vec<(&'a str, usize, usize)>) {
    let fragments = unit
        .spans
        .iter()
        .map(|&index| {
            let span = &snapshot.traversal[index];
            (span.source_path.as_str(), span.range.start, span.range.end)
        })
        .collect();
    (unit.kind, unit.content_hash.as_str(), fragments)
}

struct Anchor {
    new_start: usize,
    new_end: usize,
    old_start: usize,
}

impl Anchor {
    fn project(&self, byte: usize) -> usize {
        self.old_start + (byte.clamp(self.new_start, self.new_end) - self.new_start)
    }
}

struct Anchors {
    unchanged: Vec<Anchor>,
    old_len: usize,
}

impl Anchors {
    fn new(old: &str, new: &str) -> Self {
        let prefix = old
            .bytes()
            .zip(new.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let mut prefix = prefix;
        while !old.is_char_boundary(prefix) {
            prefix -= 1;
        }
        let suffix = old[prefix..]
            .bytes()
            .rev()
            .zip(new[prefix..].bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let mut suffix = suffix;
        while !old.is_char_boundary(old.len() - suffix) {
            suffix -= 1;
        }

        let mut unchanged = vec![Anchor {
            new_start: 0,
            new_end: prefix,
            old_start: 0,
        }];
        let prior = unique_lines(old);
        let current = unique_lines(new);
        let mut lines: Vec<_> = current
            .iter()
            .filter_map(|(&line, &start)| {
                let (Some(new_start), Some(&Some(old_start))) = (start, prior.get(line)) else {
                    return None;
                };
                let new_end = new_start + line.len();
                let in_middle = new_start >= prefix
                    && new_end <= new.len() - suffix
                    && old_start >= prefix
                    && old_start + line.len() <= old.len() - suffix;
                in_middle.then_some(Anchor {
                    new_start,
                    new_end,
                    old_start,
                })
            })
            .collect();
        lines.sort_unstable_by_key(|line| line.new_start);

        // A line involved in an order inversion cannot locate the moved text reliably.
        let mut below = vec![true; lines.len()];
        let mut prior_max = 0;
        for (i, line) in lines.iter().enumerate() {
            below[i] = line.old_start >= prior_max;
            prior_max = prior_max.max(line.old_start);
        }
        let mut next_min = old.len();
        for (i, line) in lines.iter().enumerate().rev() {
            below[i] &= line.old_start <= next_min;
            next_min = next_min.min(line.old_start);
        }
        unchanged.extend(
            lines
                .into_iter()
                .zip(below)
                .filter_map(|(line, ordered)| ordered.then_some(line)),
        );
        unchanged.push(Anchor {
            new_start: new.len() - suffix,
            new_end: new.len(),
            old_start: old.len() - suffix,
        });
        Self {
            unchanged,
            old_len: old.len(),
        }
    }

    fn project(&self, range: &ByteRange) -> ByteRange {
        let first = self
            .unchanged
            .partition_point(|anchor| anchor.new_end < range.start);
        let start = if self.unchanged[first].new_start <= range.start {
            self.unchanged[first].project(range.start)
        } else {
            let previous = &self.unchanged[first - 1];
            previous.project(previous.new_end)
        };
        let last = self
            .unchanged
            .partition_point(|anchor| anchor.new_start <= range.end)
            - 1;
        let end = if self.unchanged[last].new_end >= range.end {
            self.unchanged[last].project(range.end)
        } else {
            self.unchanged
                .get(last + 1)
                .map_or(self.old_len, |anchor| anchor.old_start)
        };
        ByteRange { start, end }
    }
}

fn unique_lines(text: &str) -> HashMap<&str, Option<usize>> {
    let mut starts = HashMap::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if !line.trim().is_empty() {
            starts
                .entry(line)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(offset));
        }
        offset += line.len();
    }
    starts
}

/// Place pending units alongside the active units that surrounded them in their
/// last snapshot, so a later clean scan can also merge across the damaged gap.
pub(super) fn order_origins<'a>(
    base: &'a Snapshot,
    active: impl Iterator<Item = usize>,
    stale: impl Iterator<Item = StaleOrigin<'a>>,
) -> Vec<StaleOrigin<'a>> {
    let mut located: Vec<_> = active
        .map(|index| {
            (
                (index, true),
                StaleOrigin {
                    snapshot: base,
                    index,
                },
            )
        })
        .collect();
    let active_by_id: HashMap<_, _> = located
        .iter()
        .filter_map(|(_, origin)| origin.unit().id.as_ref().map(|id| (id, origin.index)))
        .collect();
    let mut slots = HashMap::new();
    for origin in stale {
        let version_slots = slots
            .entry(origin.snapshot.version.as_str())
            .or_insert_with(|| {
                let positions: Vec<_> = origin
                    .snapshot
                    .units
                    .iter()
                    .map(|unit| {
                        unit.id
                            .as_ref()
                            .and_then(|id| active_by_id.get(id).copied())
                    })
                    .collect();
                let mut slots = vec![base.units.len(); positions.len()];
                let mut next = None;
                for (index, &position) in positions.iter().enumerate().rev() {
                    slots[index] = next.unwrap_or(base.units.len());
                    next = position.or(next);
                }
                let mut prior = None;
                for (index, position) in positions.into_iter().enumerate() {
                    if let Some(prior) = prior {
                        if slots[index] == base.units.len() {
                            slots[index] = prior + 1;
                        } else if slots[index] <= prior {
                            // The neighbors moved past one another, which leaves no safe slot.
                            slots[index] = base.units.len();
                        }
                    }
                    prior = position.or(prior);
                }
                slots
            });
        located.push(((version_slots[origin.index], false), origin));
    }
    located.sort_by(|(left_slot, left), (right_slot, right)| {
        (left_slot, &left.snapshot.version, left.index).cmp(&(
            right_slot,
            &right.snapshot.version,
            right.index,
        ))
    });
    located.into_iter().map(|(_, origin)| origin).collect()
}
