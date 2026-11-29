use std::collections::{BTreeMap, HashMap, HashSet};

use crate::{ContentHash, PermanentId, Snapshot};

use super::conversion::SnapshotRecords;
use super::operations::{allocate_id, entry_for, random_bytes, reserved_ids};
use super::{
    Before, BlockReason, ConfirmedMap, Decision, DecisionAuthor, DecisionRecord, EntryKind,
    ObservedUnit, Patch, PatchEntry, UnitRecord,
};

/// Resolve one old confirmed unit's correspondence with a current observation.
pub fn decide(
    map: &ConfirmedMap,
    patch: &Patch,
    id: &PermanentId,
    choice: Decision,
    author: DecisionAuthor,
    rationale: Option<String>,
) -> Result<Patch, String> {
    patch.validate(map)?;
    let (key, entry) = entry_for(patch, id)
        .filter(|(_, entry)| entry.kind == EntryKind::Blocked)
        .ok_or_else(|| format!("no blocked patch entry for {}", id.as_str()))?;
    let old = map
        .units
        .iter()
        .find(|unit| &unit.id == id)
        .ok_or("a decision needs an old ID in the confirmed map")?;
    if !entry.after.is_empty()
        || !entry.merged_into.is_empty()
        || entry
            .blocks
            .iter()
            .flat_map(|block| &block.retained)
            .any(|unit| {
                unit.split_parent.as_ref() == Some(id)
                    && !map.units.iter().any(|old| old.id == unit.id)
            })
    {
        return Err("the selected ID belongs to a grouped split or merge".into());
    }
    let mut remaining = entry.clone();
    let block_index = remaining
        .blocks
        .iter()
        .position(|block| block.retained.iter().any(|unit| &unit.id == id))
        .ok_or("the selected ID has no blocked observation")?;
    let block = &mut remaining.blocks[block_index];
    if block.reason != BlockReason::Unresolved {
        return Err("repair scan damage before deciding a correspondence".into());
    }
    if block.observed_details.len() != block.observed.len() {
        return Err("refresh the patch to record observation positions before deciding".into());
    }

    let selected = match choice {
        Decision::As(index) => {
            let candidate = block.candidates.get(index).ok_or("unknown candidate ID")?;
            match (candidate.before.as_slice(), candidate.after.as_slice()) {
                ([before], [after]) if before == id => *after,
                _ => return Err("the candidate must pair this old ID with one observation".into()),
            }
        }
        Decision::New => {
            if block.observed.len() == 1 {
                0
            } else {
                let observations: HashSet<_> = block
                    .candidates
                    .iter()
                    .filter(|candidate| candidate.before.contains(id))
                    .flat_map(|candidate| candidate.after.iter().copied())
                    .collect();
                if observations.len() != 1 {
                    return Err("--new needs a unique observation for the selected old ID".into());
                }
                *observations.iter().next().expect("unique observation")
            }
        }
    };
    let observed = block.observed.remove(selected);
    let details = block.observed_details.remove(selected);
    let (kind, output_id) = match choice {
        Decision::As(_) => (EntryKind::Change, id.clone()),
        Decision::New => (
            EntryKind::Replace,
            allocate_id(&mut reserved_ids(map, Some(patch)), &mut random_bytes)?,
        ),
    };
    let mut after = UnitRecord {
        id: output_id.clone(),
        kind: observed.kind,
        content_hash: ContentHash::of_fragments(
            observed.fragments.iter().map(|part| part.text.as_str()),
        ),
        fragments: observed.fragments.clone(),
        heading: details.heading,
        frame: details.frame,
        nested_blocks: details.nested_blocks,
        proof_of: details.proof_of,
        annotations: BTreeMap::new(),
        split_parent: None,
    };
    if choice != Decision::New {
        after.annotations.clone_from(&old.annotations);
        after.split_parent.clone_from(&old.split_parent);
        if matches!(old.proof_of, Some(super::ProofLink::Decided { .. })) {
            after.proof_of.clone_from(&old.proof_of);
        }
    }

    block.retained.retain(|unit| &unit.id != id);
    block.candidates.retain_mut(|candidate| {
        if candidate.before.contains(id) || candidate.after.contains(&selected) {
            return false;
        }
        for index in &mut candidate.after {
            if *index > selected {
                *index -= 1;
            }
        }
        true
    });
    remaining.before.retain(|old| &old.id != id);
    let mut next = patch.clone();
    next.in_flight = None;
    next.entries.remove(key);
    if block.retained.is_empty() {
        let mut unkeyed = remaining.blocks.remove(block_index);
        if !unkeyed.observed.is_empty() {
            unkeyed.observed_details.clear();
            next.unkeyed.push(unkeyed);
        }
    }
    if let Some(key) = remaining.ids().first() {
        next.entries.insert((*key).clone(), remaining);
    }

    if next
        .target_positions
        .insert(output_id.clone(), details.position)
        .is_some()
        || next
            .target_positions
            .values()
            .filter(|&&position| position == details.position)
            .count()
            != 1
    {
        return Err("observation position overlaps an assigned unit".into());
    }
    let index = next.target_order.partition_point(|other| {
        next.target_positions
            .get(other)
            .is_some_and(|&position| position < details.position)
    });
    next.target_order.insert(index, output_id.clone());
    next.entries.insert(
        id.min(&output_id).clone(),
        PatchEntry {
            kind,
            before: vec![Before {
                id: id.clone(),
                content_hash: old.content_hash.clone(),
            }],
            after: vec![after],
            after_anchor: None,
            merged_into: BTreeMap::new(),
            blocks: Vec::new(),
        },
    );
    let predecessors: HashMap<_, _> = next
        .predecessors()
        .into_iter()
        .map(|(unit, anchor)| (unit.clone(), anchor.cloned()))
        .collect();
    for entry in next.entries.values_mut() {
        entry.after_anchor = entry
            .after
            .first()
            .and_then(|unit| predecessors[&unit.id].clone());
    }
    let retained: HashSet<_> = next
        .entries
        .values()
        .flat_map(|entry| &entry.blocks)
        .flat_map(|block| &block.retained)
        .map(|unit| &unit.id)
        .collect();
    if retained.is_empty() {
        next.retained_order.clear();
    } else {
        next.retained_order
            .retain(|unit| predecessors.contains_key(unit) || retained.contains(unit));
    }
    if !next
        .entries
        .values()
        .flat_map(|entry| &entry.blocks)
        .any(|block| !block.observed_details.is_empty())
    {
        next.target_positions.clear();
    }
    next.decisions.insert(
        id.clone(),
        DecisionRecord {
            output_id,
            observed,
            occurrence: details.occurrence,
            occurrences: details.occurrences,
            decided_by: author,
            applied: false,
            rationale,
        },
    );
    next.validate(map)?;
    Ok(next)
}

pub(super) fn observation_positions(snapshot: &Snapshot) -> HashMap<ObservedUnit, Vec<usize>> {
    let records = SnapshotRecords::new(snapshot);
    let mut positions = HashMap::<_, Vec<_>>::new();
    for (index, unit) in snapshot.units.iter().enumerate() {
        positions
            .entry(records.observed(unit))
            .or_default()
            .push(index);
    }
    positions
}
