use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Serialize;

use crate::tex::ScanOptions;
use crate::{ChangeProcedure, HeadingLevel, PermanentId, Snapshot, SourceSpan};

use super::operations::moved_ids;
use super::{refresh_with_options, Block, ConfirmedMap, EntryKind, Patch, PatchEntry, UnitRecord};

/// The current positional snapshot, its reconciliation evidence, and card statuses.
#[derive(Clone, Debug, Serialize)]
pub struct CurrentView {
    pub snapshot: Snapshot,
    pub procedure: Option<ChangeProcedure>,
    pub units: Vec<CurrentUnit>,
    /// Prior units with work to review and no assigned occurrence in the current snapshot.
    pub missing: Vec<MissingUnit>,
    /// The patch corresponding to this scan. It is usable with the library's `show`.
    pub patch: Patch,
    pub matches_saved_patch: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CurrentUnit {
    /// Index into `snapshot.units`, which holds the proof and nested block data.
    pub unit_index: usize,
    pub id: Option<PermanentId>,
    pub positions: Vec<SourceSpan>,
    pub section_path: Vec<CurrentSection>,
    pub statuses: Vec<UnitStatus>,
    pub entry_key: Option<PermanentId>,
    pub matches_saved_patch: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<Block>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CurrentSection {
    pub id: Option<PermanentId>,
    pub level: HeadingLevel,
    pub title: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MissingUnit {
    pub unit: UnitRecord,
    pub status: UnitStatus,
    pub entry_key: PermanentId,
    pub matches_saved_patch: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successor: Option<PermanentId>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<Block>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitStatus {
    Confirmed,
    Added,
    Changed,
    Moved,
    SplitChild,
    SplitParent,
    MergeSurvivor,
    MergeRetired,
    Deleted,
    Blocked,
}

/// Scan and reconcile without modifying the manuscript, confirmed map, or saved patch.
pub fn current(
    map: &ConfirmedMap,
    saved: &Patch,
    root: impl AsRef<Path>,
) -> Result<CurrentView, String> {
    current_with_options(map, saved, root, &ScanOptions::default())
}

/// Scan a current view using the supplied source boundary.
pub fn current_with_options(
    map: &ConfirmedMap,
    saved: &Patch,
    root: impl AsRef<Path>,
    options: &ScanOptions,
) -> Result<CurrentView, String> {
    let (reconciled, patch) = refresh_with_options(map, saved, root, options)?;
    let normalized_map = map.with_path_prefix(&patch.path_prefix)?;
    let map = normalized_map.as_ref();
    #[cfg(test)]
    let _timer = crate::performance::time("v3 current view");
    let diagnostics = reconciled.diagnostics().to_vec();
    let snapshot = reconciled.snapshot;
    let old: HashMap<_, _> = map.units.iter().map(|unit| (&unit.id, unit)).collect();
    let pending: HashSet<_> = saved
        .entries
        .values()
        .flat_map(|entry| &entry.after)
        .map(|unit| &unit.id)
        .collect();
    let moved = moved_ids(map, &patch.target_order, &pending);
    let previous = saved.predecessors();
    let next = patch.predecessors();
    let matching_entries: HashSet<_> = patch
        .entries
        .iter()
        .filter_map(|(key, entry)| {
            // Later split outputs use their own predecessor in target_order.
            (saved.entries.get(key) == Some(entry)
                && entry
                    .after
                    .iter()
                    .all(|unit| previous.get(&unit.id) == next.get(&unit.id)))
            .then_some(key)
        })
        .collect();
    let keys: HashMap<_, _> = patch
        .entries
        .iter()
        .flat_map(|(key, entry)| entry.ids().into_iter().map(move |id| (id, (key, entry))))
        .collect();
    let observed: HashMap<_, _> = reconciled
        .blocked
        .iter()
        .flat_map(|change| {
            change
                .indices
                .iter()
                .map(move |&index| (index, &change.block))
        })
        .collect();

    let units = snapshot
        .units
        .iter()
        .zip(snapshot.section_paths())
        .enumerate()
        .map(|(unit_index, (unit, path))| {
            let block = observed.get(&unit_index).copied();
            let member = unit
                .id
                .as_ref()
                .or_else(|| block.and_then(|block| block.retained.first().map(|unit| &unit.id)));
            let entry = member.and_then(|id| keys.get(id).copied());
            let statuses = match entry {
                Some((_, entry)) if unit.id.is_some() => {
                    let id = unit.id.as_ref().expect("assigned unit");
                    let after = entry
                        .after
                        .iter()
                        .find(|unit| &unit.id == id)
                        .expect("assigned entry output");
                    statuses(entry, old.get(id).copied(), after, moved.contains(id))
                }
                Some(_) => vec![UnitStatus::Blocked],
                None if unit.id.is_some() => vec![UnitStatus::Confirmed],
                None => vec![UnitStatus::Blocked],
            };
            let blocks = entry
                .map(|(_, entry)| entry.blocks.clone())
                .or_else(|| block.map(|block| vec![block.clone()]))
                .unwrap_or_default();
            let section_path = snapshot
                .describe_section_path(&path)
                .into_iter()
                .map(|heading| CurrentSection {
                    id: heading.id.cloned(),
                    level: heading.level,
                    title: heading.title.map(str::to_owned),
                })
                .collect();
            CurrentUnit {
                unit_index,
                id: unit.id.clone(),
                positions: unit
                    .spans
                    .iter()
                    .map(|&index| snapshot.traversal[index].clone())
                    .collect(),
                section_path,
                statuses,
                entry_key: entry.map(|(key, _)| key.clone()),
                matches_saved_patch: entry.is_some_and(|(key, _)| matching_entries.contains(key)),
                blocks,
            }
        })
        .collect();

    let assigned: HashSet<_> = patch.target_order.iter().collect();
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    for unit in map.units.iter().chain(
        patch
            .entries
            .values()
            .flat_map(|entry| &entry.blocks)
            .flat_map(|block| &block.retained),
    ) {
        if assigned.contains(&unit.id) || !seen.insert(&unit.id) {
            continue;
        }
        let Some((key, entry)) = keys.get(&unit.id).copied() else {
            continue;
        };
        let successor = entry.merged_into.get(&unit.id).cloned();
        let status = if entry.kind == EntryKind::Blocked {
            UnitStatus::Blocked
        } else if successor.is_some() {
            UnitStatus::MergeRetired
        } else {
            UnitStatus::Deleted
        };
        missing.push(MissingUnit {
            unit: unit.clone(),
            status,
            entry_key: key.clone(),
            matches_saved_patch: matching_entries.contains(key),
            successor,
            blocks: entry.blocks.clone(),
        });
    }
    let mut saved_work = saved.clone();
    saved_work.in_flight = None;
    Ok(CurrentView {
        snapshot,
        procedure: reconciled.procedure,
        units,
        missing,
        matches_saved_patch: patch == saved_work,
        patch,
        diagnostics,
    })
}

fn statuses(
    entry: &PatchEntry,
    old: Option<&UnitRecord>,
    new: &UnitRecord,
    reversed: bool,
) -> Vec<UnitStatus> {
    use UnitStatus::*;
    if entry.kind == EntryKind::Blocked {
        return vec![Blocked];
    }
    let mut result = Vec::new();
    let split_child = old.is_none()
        && new
            .split_parent
            .as_ref()
            .is_some_and(|parent| entry.ids().contains(parent));
    if split_child {
        result.push(SplitChild);
    } else if old.is_none() {
        result.push(Added);
    }
    if entry.after.iter().any(|child| {
        child.split_parent.as_ref() == Some(&new.id)
            && !entry.before.iter().any(|before| before.id == child.id)
    }) {
        result.push(SplitParent);
    }
    if entry.merged_into.values().any(|id| id == &new.id) {
        result.push(MergeSurvivor);
    }
    if let Some(old) = old {
        let moved = reversed
            || old
                .fragments
                .iter()
                .map(|fragment| &fragment.source_path)
                .ne(new.fragments.iter().map(|fragment| &fragment.source_path));
        if moved {
            result.push(Moved);
        }
        if old.content_hash != new.content_hash
            || old.kind != new.kind
            || old.heading != new.heading
            || old.frame != new.frame
            || old.nested_blocks != new.nested_blocks
            || old.proof_of != new.proof_of
            || old.annotations != new.annotations
            || old.split_parent != new.split_parent
            || (!moved && old.fragments != new.fragments)
        {
            result.push(Changed);
        }
    }
    result
}
