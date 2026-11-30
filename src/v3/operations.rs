use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use crate::reconciliation::{prepare_tex, reconcile_unit_records, PreparedScan};
use crate::tex::{scan_tex_with_options, ScanOptions};
use crate::{ChangeProcedure, PermanentId, Resolution, Snapshot, SourceMap};

use super::conversion::SnapshotRecords;
use super::decision::observation_positions;
use super::{
    ApplyReport, Before, Block, BlockReason, ConfirmedMap, DecisionRecord, EntryDiff, EntryKind,
    InFlight, ObservationDetails, Patch, PatchCandidate, PatchEntry, UnitRecord, FORMAT_VERSION,
};

/// A fresh positional v2 snapshot with the evidence needed to derive a v3 patch.
/// This result is transient and can contain unassigned units.
#[derive(Clone, Debug)]
pub struct Reconciled {
    pub(super) snapshot: Snapshot,
    pub(super) procedure: Option<ChangeProcedure>,
    prior: ConfirmedMap,
    pub(super) blocked: Vec<BlockedChange>,
    decisions: BTreeMap<PermanentId, DecisionRecord>,
    diagnostics: Vec<String>,
}

#[derive(Clone, Debug)]
pub(super) struct BlockedChange {
    pub(super) block: Block,
    pub(super) indices: Vec<usize>,
}

impl Reconciled {
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn procedure(&self) -> Option<&ChangeProcedure> {
        self.procedure.as_ref()
    }

    /// Decisions that could no longer be matched during refresh.
    pub fn diagnostics(&self) -> &[String] {
        &self.diagnostics
    }

    /// Read C from an existing v2 reconciliation, including its pending evidence.
    pub fn from_v2(map: &SourceMap) -> Result<Self, String> {
        map.validate()?;
        let map = map.with_path_prefix(&map.snapshot.path_prefix)?;
        let prior = match map.history.split_last() {
            Some((last, earlier)) => ConfirmedMap::from_v2_snapshots(
                &last.snapshot,
                earlier.iter().map(|entry| &entry.snapshot),
            ),
            None => ConfirmedMap::default(),
        };
        let snapshots = map
            .history
            .iter()
            .map(|entry| SnapshotRecords::new(&entry.snapshot))
            .collect::<Vec<_>>();
        let blocked = map
            .latest_procedure()
            .and_then(|procedure| {
                snapshots
                    .last()
                    .map(|base| read_blocks(&map.snapshot, procedure, base, &snapshots))
            })
            .unwrap_or_default();
        Ok(Self {
            snapshot: map.snapshot.clone(),
            procedure: map.latest_procedure().cloned(),
            prior,
            blocked,
            decisions: BTreeMap::new(),
            diagnostics: Vec::new(),
        })
    }
}

/// Reconcile a unit-centered baseline with the current TeX manuscript.
pub fn reconcile(baseline: &ConfirmedMap, root: impl AsRef<Path>) -> Result<Reconciled, String> {
    reconcile_with_options(baseline, root, &ScanOptions::default())
}

/// Reconcile a baseline using the supplied source boundary.
pub fn reconcile_with_options(
    baseline: &ConfirmedMap,
    root: impl AsRef<Path>,
    options: &ScanOptions,
) -> Result<Reconciled, String> {
    baseline.validate()?;
    let scan = prepare_scan(root.as_ref(), options)?;
    let matching = baseline
        .with_path_prefix(&scan.snapshot.path_prefix)?
        .into_owned();
    reconcile_with_rng(
        matching,
        scan,
        reserved_ids(baseline, None),
        &HashMap::new(),
        random_bytes,
    )
}

/// Compose the outstanding work into a baseline, scan the manuscript, and regenerate the patch.
pub fn refresh(
    map: &ConfirmedMap,
    patch: &Patch,
    root: impl AsRef<Path>,
) -> Result<(Reconciled, Patch), String> {
    refresh_with_options(map, patch, root, &ScanOptions::default())
}

/// Refresh a patch using the supplied source boundary.
pub fn refresh_with_options(
    map: &ConfirmedMap,
    patch: &Patch,
    root: impl AsRef<Path>,
    options: &ScanOptions,
) -> Result<(Reconciled, Patch), String> {
    refresh_with_rng(map, patch, root.as_ref(), options, random_bytes)
}

fn refresh_with_rng(
    map: &ConfirmedMap,
    patch: &Patch,
    root: &Path,
    options: &ScanOptions,
    random: impl FnMut() -> Result<[u8; 6], String>,
) -> Result<(Reconciled, Patch), String> {
    #[cfg(test)]
    let timer = crate::performance::time("v3 compose and baseline");
    let mut composed = compose(map, patch)?;
    #[cfg(test)]
    drop(timer);
    let scan = prepare_scan(root, options)?;
    let prefix = &scan.snapshot.path_prefix;
    if &composed.path_prefix != prefix {
        composed = composed.with_path_prefix(prefix)?.into_owned();
    }
    let saved = patch.with_path_prefix(prefix)?;
    let mut baseline = matching_baseline(composed, &saved);
    let mut decisions = BTreeMap::new();
    let mut diagnostics = Vec::new();
    let mut forced = HashMap::new();
    if !saved.decisions.is_empty() {
        let positions = observation_positions(&scan.snapshot);
        let normalized_map = map.with_path_prefix(prefix)?;
        let old: HashMap<_, _> = normalized_map
            .units
            .iter()
            .map(|unit| (&unit.id, unit))
            .collect();
        let baseline_positions: HashMap<_, _> = baseline
            .units
            .iter()
            .enumerate()
            .map(|(index, unit)| (unit.id.clone(), index))
            .collect();
        let mut claimed = HashSet::new();
        for (id, decision) in &saved.decisions {
            let Some(&index) = baseline_positions.get(&decision.output_id) else {
                diagnostics.push(format!(
                    "dropped correspondence decision for {}: its unit no longer exists",
                    id.as_str()
                ));
                continue;
            };
            let target = positions
                .get(&decision.observed)
                .filter(|matches| matches.len() == decision.occurrences)
                .and_then(|matches| matches.get(decision.occurrence))
                .copied()
                .filter(|&index| !scan.damaged[index] && claimed.insert(index));
            if let Some(target) = target {
                forced.insert(decision.output_id.clone(), target);
                decisions.insert(id.clone(), decision.clone());
            } else {
                if !decision.applied {
                    baseline.units[index] = old[id].clone();
                }
                diagnostics.push(format!(
                    "dropped correspondence decision for {}: the saved observation is missing, ambiguous, or damaged",
                    id.as_str()
                ));
            }
        }
    }
    let mut current = reconcile_with_rng(
        baseline,
        scan,
        reserved_ids(map, Some(patch)),
        &forced,
        random,
    )?;
    current.decisions = decisions;
    current.diagnostics = diagnostics;
    let patch = diff_with_hint(map, &current, Some(patch))?;
    Ok((current, patch))
}

pub(super) fn random_bytes() -> Result<[u8; 6], String> {
    let mut bytes = [0; 6];
    getrandom::fill(&mut bytes).map_err(|error| format!("OS randomness: {error}"))?;
    Ok(bytes)
}

pub(super) fn reserved_ids(map: &ConfirmedMap, patch: Option<&Patch>) -> HashSet<PermanentId> {
    let mut used = HashSet::new();
    let mut reserve = |unit: &UnitRecord| {
        used.insert(unit.id.clone());
        used.extend(unit.split_parent.iter().cloned());
        match &unit.proof_of {
            Some(
                super::ProofLink::Adjacent { theorem_id }
                | super::ProofLink::Reference { theorem_id, .. }
                | super::ProofLink::Decided { theorem_id, .. },
            ) => {
                used.insert(theorem_id.clone());
            }
            Some(super::ProofLink::NestedReference { unit_id, .. }) => {
                used.insert(unit_id.clone());
            }
            Some(super::ProofLink::Unresolved {
                candidate_theorems, ..
            }) => {
                used.extend(candidate_theorems.iter().cloned());
            }
            None => {}
        }
    };
    for unit in &map.units {
        reserve(unit);
    }
    if let Some(patch) = patch {
        for entry in patch.entries.values() {
            for unit in entry
                .after
                .iter()
                .chain(entry.blocks.iter().flat_map(|block| &block.retained))
            {
                reserve(unit);
            }
        }
        used.extend(patch.entries.values().flat_map(PatchEntry::ids).cloned());
    }
    used.extend(map.retired.iter().cloned());
    used
}

pub(super) fn allocate_id(
    used: &mut HashSet<PermanentId>,
    random: &mut impl FnMut() -> Result<[u8; 6], String>,
) -> Result<PermanentId, String> {
    for _ in 0..1024 {
        let [a, b, c, d, e, f] = random()?;
        let id = PermanentId::new(format!("p-{a:02x}{b:02x}{c:02x}{d:02x}{e:02x}{f:02x}"))
            .expect("six bytes always produce twelve hex digits");
        if used.insert(id.clone()) {
            return Ok(id);
        }
    }
    Err("could not allocate an unused random permanent ID".into())
}

fn prepare_scan(root: &Path, options: &ScanOptions) -> Result<PreparedScan, String> {
    #[cfg(test)]
    let _timer = crate::performance::time("scan and preparation");
    let scan = scan_tex_with_options(root, "current", options);
    if scan.is_skipped() {
        return Err(format!("{}: latexdiff output, not scanned", root.display()));
    }
    prepare_tex(scan)
}

fn reconcile_with_rng(
    prior: ConfirmedMap,
    scan: PreparedScan,
    mut used: HashSet<PermanentId>,
    forced: &HashMap<PermanentId, usize>,
    mut random: impl FnMut() -> Result<[u8; 6], String>,
) -> Result<Reconciled, String> {
    let base = prior.matching_snapshot();
    let texts: Vec<_> = prior.units.iter().map(UnitRecord::text).collect();
    let (snapshot, procedure) = reconcile_unit_records(&base, &texts, scan, forced, || {
        allocate_id(&mut used, &mut random)
    })?;
    snapshot.validate()?;
    // The synthetic matching baseline has no source text to convert back.
    let blocked = read_blocks_with(
        &snapshot,
        &procedure,
        |index| prior.units.get(index).cloned(),
        |_| None,
    );
    Ok(Reconciled {
        snapshot,
        procedure: Some(procedure),
        prior,
        blocked,
        decisions: BTreeMap::new(),
        diagnostics: Vec::new(),
    })
}

fn read_blocks(
    snapshot: &Snapshot,
    procedure: &ChangeProcedure,
    base: &SnapshotRecords<'_>,
    history: &[SnapshotRecords<'_>],
) -> Vec<BlockedChange> {
    let versions: HashMap<_, _> = history
        .iter()
        .map(|records| (records.snapshot.version.as_str(), records))
        .collect();
    read_blocks_with(
        snapshot,
        procedure,
        |index| base.record(&base.snapshot.units[index]),
        |stale| {
            let records = versions[stale.version.as_str()];
            records.record(&records.snapshot.units[stale.unit])
        },
    )
}

fn read_blocks_with(
    snapshot: &Snapshot,
    procedure: &ChangeProcedure,
    old_record: impl Fn(usize) -> Option<UnitRecord>,
    stale_record: impl Fn(&crate::StaleUnit) -> Option<UnitRecord>,
) -> Vec<BlockedChange> {
    let current = SnapshotRecords::new(snapshot);
    let mut positions = None;
    procedure
        .changes
        .iter()
        .filter_map(|change| {
            let (reason, stale, candidates) = match &change.resolution {
                Resolution::Unresolved { stale, candidates } => (
                    BlockReason::Unresolved,
                    stale.as_deref().unwrap_or_default(),
                    candidates,
                ),
                Resolution::PendingDamage { stale, candidates } => {
                    (BlockReason::PendingDamage, stale.as_slice(), candidates)
                }
                _ => return None,
            };
            let mut retained: Vec<_> = change
                .before
                .iter()
                .filter_map(|&index| old_record(index))
                .chain(stale.iter().filter_map(&stale_record))
                .collect();
            let mut seen = HashSet::new();
            retained.retain(|unit| seen.insert(unit.id.clone()));
            let observed: Vec<_> = change
                .after
                .iter()
                .map(|&index| current.observed(&snapshot.units[index]))
                .collect();
            let observed_details = if reason == BlockReason::Unresolved && !retained.is_empty() {
                let positions = positions.get_or_insert_with(|| observation_positions(snapshot));
                change
                    .after
                    .iter()
                    .zip(&observed)
                    .map(|(&position, observed)| {
                        let matches = &positions[observed];
                        let unit = &snapshot.units[position];
                        let (nested_blocks, proof_of) =
                            current.observation_metadata(unit, &observed.fragments);
                        ObservationDetails {
                            position,
                            occurrence: matches
                                .binary_search(&position)
                                .expect("observed occurrence"),
                            occurrences: matches.len(),
                            heading: unit.heading.clone(),
                            frame: unit.frame(),
                            nested_blocks,
                            proof_of,
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let after_indices: HashMap<_, _> = change
                .after
                .iter()
                .enumerate()
                .map(|(local, &index)| (index, local))
                .collect();
            let old_ids = change
                .before
                .iter()
                .filter_map(|&index| old_record(index).map(|unit| (index, unit.id)))
                .collect::<HashMap<_, _>>();
            let candidates = candidates
                .iter()
                .map(|candidate| {
                    let mut before: Vec<_> = candidate
                        .before
                        .iter()
                        .filter_map(|index| old_ids.get(index).cloned())
                        .chain(candidate.stale_ids.iter().cloned())
                        .collect();
                    before.sort_unstable();
                    before.dedup();
                    PatchCandidate {
                        before,
                        after: candidate
                            .after
                            .iter()
                            .map(|index| after_indices[index])
                            .collect(),
                        rationale: candidate.rationale.clone(),
                    }
                })
                .collect();
            Some(BlockedChange {
                block: Block {
                    reason,
                    rationale: change.rationale.clone(),
                    retained,
                    observed,
                    candidates,
                    observed_details,
                },
                indices: change.after.clone(),
            })
        })
        .collect()
}

/// Compute changes against A from an in-memory reconciliation C.
pub fn diff(map: &ConfirmedMap, current: &Reconciled) -> Result<Patch, String> {
    diff_with_hint(map, current, None)
}

fn diff_with_hint(
    map: &ConfirmedMap,
    current: &Reconciled,
    previous: Option<&Patch>,
) -> Result<Patch, String> {
    #[cfg(test)]
    let _timer = crate::performance::time("v3 diff");
    map.validate()?;
    let prefix = &current.snapshot.path_prefix;
    let normalized_map = map.with_path_prefix(prefix)?;
    let target = SnapshotRecords::new(&current.snapshot);
    let after: Vec<_> = current
        .snapshot
        .units
        .iter()
        .filter_map(|unit| target.record(unit))
        .collect();
    let target_order: Vec<_> = after.iter().map(|unit| unit.id.clone()).collect();
    let positions: HashMap<_, _> = target_order
        .iter()
        .enumerate()
        .map(|(index, id)| (id, index))
        .collect();
    let old: HashMap<_, _> = normalized_map
        .units
        .iter()
        .enumerate()
        .map(|(index, unit)| (&unit.id, index))
        .collect();
    let pending: HashSet<_> = previous
        .into_iter()
        .flat_map(|patch| patch.entries.values())
        .flat_map(|entry| &entry.after)
        .map(|unit| &unit.id)
        .collect();
    let moves = moved_ids(map, &target_order, &pending);

    let mut successors = current.prior.merged_into.clone();
    for link in &current.snapshot.merge_successors {
        successors.insert(link.retired.clone(), link.successor.clone());
    }
    successors.retain(|id, _| !map.retired.contains(id) && !positions.contains_key(id));

    let mut builder = Groups::default();
    for unit in map.units.iter().chain(&after) {
        builder.add(&unit.id);
    }
    let mut unkeyed = Vec::new();
    for blocked in &current.blocked {
        let block = &blocked.block;
        if let Some(first) = block.retained.first() {
            for unit in &block.retained {
                builder.connect(&first.id, &unit.id);
            }
        } else {
            unkeyed.push(block.clone());
        }
    }

    // Keep intermediate successor links only when their chain reaches a unit
    // represented by A, C, or the retained observations.
    let live: HashSet<_> = builder.index.keys().cloned().collect();
    retain_live_successors(&mut successors, &live);
    for (id, successor) in &successors {
        builder.connect(id, successor);
    }
    for unit in &after {
        if let Some(parent) = &unit.split_parent {
            if !old.contains_key(&unit.id) && builder.index.contains_key(parent) {
                builder.connect(&unit.id, parent);
            }
        }
    }
    for blocked in &current.blocked {
        for unit in &blocked.block.retained {
            if let Some(parent) = &unit.split_parent {
                if !old.contains_key(&unit.id) && builder.index.contains_key(parent) {
                    builder.connect(&unit.id, parent);
                }
            }
        }
    }

    let pending_decisions = current
        .decisions
        .iter()
        .filter(|(_, decision)| !decision.applied);
    for (old, decision) in pending_decisions.clone() {
        builder.connect(old, &decision.output_id);
    }
    let mut groups = vec![Group::default(); builder.index.len()];
    for (old, decision) in pending_decisions {
        groups[builder.group(old)].decision = Some(if old == &decision.output_id {
            EntryKind::Change
        } else {
            EntryKind::Replace
        });
    }
    for unit in &normalized_map.units {
        groups[builder.group(&unit.id)].before.push(unit);
    }
    for unit in after {
        groups[builder.group(&unit.id)].after.push(unit);
    }
    for (id, successor) in successors {
        groups[builder.group(&id)].merged_into.insert(id, successor);
    }
    let mut retained: HashSet<_> = HashSet::new();
    for blocked in &current.blocked {
        if let Some(first) = blocked.block.retained.first() {
            retained.extend(blocked.block.retained.iter().map(|unit| &unit.id));
            groups[builder.group(&first.id)]
                .blocks
                .push(blocked.block.clone());
        }
    }
    let mut entries = BTreeMap::new();
    for group in groups {
        if let Some(entry) = group.into_entry(&positions, &target_order, &moves) {
            let key = (*entry.ids().first().expect("nonempty entry")).clone();
            entries.insert(key, entry);
        }
    }
    let retained_order = if retained.is_empty() {
        Vec::new()
    } else {
        let mut seen = HashSet::new();
        current
            .prior
            .units
            .iter()
            .map(|unit| &unit.id)
            .chain(
                retained
                    .iter()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>(),
            )
            .filter(|id| (positions.contains_key(id) || retained.contains(id)) && seen.insert(*id))
            .cloned()
            .collect()
    };
    let target_positions = if current
        .blocked
        .iter()
        .any(|change| !change.block.observed_details.is_empty())
    {
        current
            .snapshot
            .units
            .iter()
            .enumerate()
            .filter_map(|(position, unit)| Some((unit.id.clone()?, position)))
            .collect()
    } else {
        BTreeMap::new()
    };
    let patch = Patch {
        format_version: FORMAT_VERSION,
        base: map.canonical_hash()?,
        path_prefix: prefix.clone(),
        target_order,
        entries,
        retained_order,
        unkeyed,
        in_flight: None,
        decisions: current.decisions.clone(),
        target_positions,
    };
    patch.validate(map)?;
    Ok(patch)
}

fn retain_live_successors(
    successors: &mut BTreeMap<PermanentId, PermanentId>,
    live: &HashSet<PermanentId>,
) {
    let mut terminal = HashMap::new();
    let mut path = Vec::new();
    for id in successors.keys() {
        let mut current = id;
        while let Some(next) = successors.get(current) {
            if terminal.contains_key(current) {
                break;
            }
            path.push(current);
            current = next;
        }
        let reaches_live = terminal
            .get(current)
            .copied()
            .unwrap_or_else(|| live.contains(current));
        terminal.extend(path.drain(..).map(|id| (id, reaches_live)));
    }
    let drop: Vec<_> = terminal
        .into_iter()
        .filter_map(|(id, keep)| (!keep).then_some(id.clone()))
        .collect();
    for id in drop {
        successors.remove(&id);
    }
}

pub(super) fn moved_ids<'a>(
    map: &ConfirmedMap,
    order: &'a [PermanentId],
    pending: &HashSet<&PermanentId>,
) -> HashSet<&'a PermanentId> {
    let original: HashMap<_, _> = map
        .units
        .iter()
        .enumerate()
        .map(|(index, unit)| (&unit.id, index))
        .collect();
    let shared: Vec<_> = order
        .iter()
        .filter_map(|id| original.get(id).map(|&position| (id, position)))
        .collect();
    let mut moved = HashSet::new();
    // Prefer the positions of already accepted units to the temporary positions
    // of pending outputs when refreshing a partially applied patch.
    let mut max = 0;
    let mut settled_max = 0;
    for &(id, position) in &shared {
        if pending.contains(id) {
            if position < max {
                moved.insert(id);
            }
        } else {
            if position < settled_max {
                moved.insert(id);
            }
            settled_max = settled_max.max(position);
        }
        max = max.max(position);
    }
    let mut min = usize::MAX;
    let mut settled_min = usize::MAX;
    for &(id, position) in shared.iter().rev() {
        if pending.contains(id) {
            if position > min {
                moved.insert(id);
            }
        } else {
            if position > settled_min {
                moved.insert(id);
            }
            settled_min = settled_min.min(position);
        }
        min = min.min(position);
    }
    moved
}

#[derive(Default)]
struct Groups {
    index: HashMap<PermanentId, usize>,
    parents: Vec<usize>,
}

impl Groups {
    fn add(&mut self, id: &PermanentId) -> usize {
        *self.index.entry(id.clone()).or_insert_with(|| {
            let index = self.parents.len();
            self.parents.push(index);
            index
        })
    }

    fn root(&mut self, mut index: usize) -> usize {
        while self.parents[index] != index {
            self.parents[index] = self.parents[self.parents[index]];
            index = self.parents[index];
        }
        index
    }

    fn group(&mut self, id: &PermanentId) -> usize {
        self.root(self.index[id])
    }

    fn connect(&mut self, left: &PermanentId, right: &PermanentId) {
        let left = self.add(left);
        let right = self.add(right);
        let left = self.root(left);
        let right = self.root(right);
        self.parents[right] = left;
    }
}

#[derive(Clone, Default)]
struct Group<'a> {
    before: Vec<&'a UnitRecord>,
    after: Vec<UnitRecord>,
    blocks: Vec<Block>,
    merged_into: BTreeMap<PermanentId, PermanentId>,
    decision: Option<EntryKind>,
}

impl Group<'_> {
    fn into_entry(
        self,
        positions: &HashMap<&PermanentId, usize>,
        order: &[PermanentId],
        moves: &HashSet<&PermanentId>,
    ) -> Option<PatchEntry> {
        let kind = match (self.before.as_slice(), self.after.as_slice()) {
            _ if !self.blocks.is_empty() => EntryKind::Blocked,
            _ if self.decision.is_some() => self.decision.expect("decided entry kind"),
            ([], []) => return None,
            ([], _) => EntryKind::Add,
            (_, []) => EntryKind::Delete,
            ([old], [new]) if self.merged_into.is_empty() && old.id == new.id => {
                if *old == new && !moves.contains(&new.id) {
                    return None;
                }
                EntryKind::Change
            }
            (_, after) if after.len() > 1 || self.merged_into.is_empty() => EntryKind::Split,
            _ => EntryKind::Merge,
        };
        let after_anchor = self
            .after
            .first()
            .and_then(|unit| positions[&unit.id].checked_sub(1))
            .map(|index| order[index].clone());
        let before = self
            .before
            .iter()
            .map(|unit| Before {
                id: unit.id.clone(),
                content_hash: unit.content_hash.clone(),
            })
            .collect();
        Some(PatchEntry {
            kind,
            before,
            after: self.after,
            after_anchor,
            merged_into: self.merged_into,
            blocks: self.blocks,
        })
    }
}

pub(super) fn entry_for<'a>(
    patch: &'a Patch,
    id: &PermanentId,
) -> Option<(&'a PermanentId, &'a PatchEntry)> {
    patch.entries.get_key_value(id).or_else(|| {
        patch
            .entries
            .iter()
            .find(|(_, entry)| entry.ids().contains(id))
    })
}

/// Return exact before and after records for any member ID of an entry.
pub fn show(map: &ConfirmedMap, patch: &Patch, id: &PermanentId) -> Result<EntryDiff, String> {
    patch.validate(map)?;
    let (_, entry) =
        entry_for(patch, id).ok_or_else(|| format!("no patch entry for {}", id.as_str()))?;
    let normalized_map = map.with_path_prefix(&patch.path_prefix)?;
    let old: HashMap<_, _> = normalized_map
        .units
        .iter()
        .map(|unit| (&unit.id, unit))
        .collect();
    let predecessors = patch.predecessors();
    Ok(EntryDiff {
        kind: entry.kind,
        before: entry
            .before
            .iter()
            .map(|before| old[&before.id].clone())
            .collect(),
        after: entry.after.clone(),
        after_anchor: entry.after_anchor.clone(),
        after_anchors: entry
            .after
            .iter()
            .map(|unit| predecessors[&unit.id].cloned())
            .collect(),
        merged_into: entry.merged_into.clone(),
        blocks: entry.blocks.clone(),
        decision: entry
            .before
            .first()
            .and_then(|old| patch.decisions.get(&old.id))
            .cloned(),
    })
}

/// Accept one entry and rebase the remaining patch onto the resulting confirmed map.
pub fn apply(
    map: &ConfirmedMap,
    patch: &Patch,
    id: &PermanentId,
) -> Result<(ConfirmedMap, Patch), String> {
    patch.validate(map)?;
    let Some((key, entry)) = entry_for(patch, id) else {
        if patch.in_flight.as_ref().is_some_and(|transaction| {
            transaction
                .entry
                .iter()
                .chain(&transaction.entries)
                .any(|entry| entry.ids().contains(id))
        }) {
            return Ok((map.clone(), patch.clone()));
        }
        return Err(format!("no patch entry for {}", id.as_str()));
    };
    if entry.kind == EntryKind::Blocked {
        return Err(format!("patch entry for {} is blocked", id.as_str()));
    }
    accept(map, patch, &HashSet::from([key]), true)
}

/// Accept all applicable entries of the selected kinds in one transaction.
/// An empty kind list selects every applicable kind.
pub fn apply_all(
    map: &ConfirmedMap,
    patch: &Patch,
    kinds: &[EntryKind],
) -> Result<(ConfirmedMap, Patch, ApplyReport), String> {
    patch.validate(map)?;
    let mut report = ApplyReport {
        applied: BTreeMap::new(),
        blocked: Vec::new(),
        unkeyed_blocked: patch.unkeyed.len(),
    };
    for (key, entry) in &patch.entries {
        if entry.kind == EntryKind::Blocked {
            report.blocked.push(key.clone());
        } else if kinds.is_empty() || kinds.contains(&entry.kind) {
            report.applied.insert(key.clone(), entry.kind);
        }
    }
    let selected = report.applied.keys().collect();
    let (next, remaining) = accept(map, patch, &selected, false)?;
    Ok((next, remaining, report))
}

fn accept(
    map: &ConfirmedMap,
    patch: &Patch,
    selected: &HashSet<&PermanentId>,
    single: bool,
) -> Result<(ConfirmedMap, Patch), String> {
    if selected.is_empty() && map.path_prefix == patch.path_prefix {
        return Ok((map.clone(), patch.clone()));
    }
    let next = apply_entries(map, patch, |key| selected.contains(key))?;
    let mut remaining = patch.clone();
    let mut entries: Vec<_> = patch
        .entries
        .keys()
        .filter(|key| selected.contains(key))
        .map(|key| remaining.entries.remove(key).expect("selected patch entry"))
        .collect();
    for (id, decision) in &mut remaining.decisions {
        if selected.contains(id.min(&decision.output_id)) {
            decision.applied = true;
        }
    }
    remaining.base = next.canonical_hash()?;
    remaining.in_flight = Some(InFlight {
        base_before: patch.base.clone(),
        entry: if single { entries.pop() } else { None },
        entries,
    });
    remaining.validate(&next)?;
    Ok((next, remaining))
}

/// Replay a patch-first apply interrupted before the confirmed map was published.
/// A map that already matches the patch needs no write.
pub fn recover(map: &ConfirmedMap, patch: &Patch) -> Result<Option<ConfirmedMap>, String> {
    let hash = map.canonical_hash()?;
    if hash == patch.base {
        return Ok(None);
    }
    let transaction = patch
        .in_flight
        .as_ref()
        .filter(|transaction| transaction.base_before == hash)
        .ok_or("patch base hash does not match the confirmed map (possible interrupted apply)")?;
    if (transaction.entry.is_some() && !transaction.entries.is_empty())
        || (transaction.entry.is_none()
            && transaction.entries.is_empty()
            && map.path_prefix == patch.path_prefix)
    {
        return Err("invalid in-flight apply entries".into());
    }
    let mut prior = patch.clone();
    prior.base = hash;
    prior.in_flight = None;
    let mut selected = HashSet::new();
    for entry in transaction.entry.iter().chain(&transaction.entries) {
        let key = entry
            .ids()
            .first()
            .copied()
            .ok_or("empty in-flight apply entry")?
            .clone();
        if entry.kind == EntryKind::Blocked
            || prior.entries.insert(key.clone(), entry.clone()).is_some()
        {
            return Err("invalid in-flight apply entry".into());
        }
        selected.insert(key);
    }
    // These decisions were marked applied when the patch was published.
    // Replay needs only their full entries and therefore omits the markers.
    prior
        .decisions
        .retain(|id, decision| !selected.contains(id.min(&decision.output_id)));
    prior.validate(map)?;
    let next = apply_entries(map, &prior, |key| selected.contains(key))?;
    patch.validate(&next)?;
    Ok(Some(next))
}

/// Accept all applicable work in memory, keeping A's records for blocked IDs.
pub fn compose(map: &ConfirmedMap, patch: &Patch) -> Result<ConfirmedMap, String> {
    patch.validate(map)?;
    apply_entries(map, patch, |_| true)
}

fn apply_entries(
    map: &ConfirmedMap,
    patch: &Patch,
    selected: impl Fn(&PermanentId) -> bool,
) -> Result<ConfirmedMap, String> {
    let normalized_map = map.with_path_prefix(&patch.path_prefix)?;
    let map = normalized_map.as_ref();
    let mut next = ConfirmedMap {
        path_prefix: patch.path_prefix.clone(),
        retired: map.retired.clone(),
        merged_into: map.merged_into.clone(),
        ..ConfirmedMap::default()
    };
    let mut removed = HashSet::new();
    let mut pending = HashSet::new();
    let mut replacement = HashMap::new();
    for (key, entry) in &patch.entries {
        if entry.kind == EntryKind::Blocked || !selected(key) {
            pending.extend(entry.after.iter().map(|unit| &unit.id));
        } else {
            removed.extend(entry.before.iter().map(|before| &before.id));
            replacement.extend(entry.after.iter().map(|unit| (&unit.id, unit)));
            next.retired.extend(entry.merged_into.keys().cloned());
            next.merged_into.extend(entry.merged_into.clone());
        }
    }
    next.retired.extend(
        removed
            .iter()
            .filter(|id| !replacement.contains_key(*id))
            .map(|id| (*id).clone()),
    );
    let settled: HashSet<_> = map
        .units
        .iter()
        .map(|unit| &unit.id)
        .filter(|id| !removed.contains(id) && !pending.contains(id))
        .collect();

    // A single pass over C finds the same predecessor as a backwards walk for
    // every output, skipping IDs with a placement still pending.
    let mut anchor = None;
    let mut insertion = HashMap::<_, Vec<_>>::new();
    for id in &patch.target_order {
        if let Some(unit) = replacement.get(id) {
            insertion.entry(anchor).or_default().push((*unit).clone());
        } else if settled.contains(id) {
            anchor = Some(id);
        }
    }
    next.units
        .extend(insertion.remove(&None).into_iter().flatten());
    for unit in &map.units {
        if !removed.contains(&unit.id) {
            next.units.push(unit.clone());
            next.units
                .extend(insertion.remove(&Some(&unit.id)).into_iter().flatten());
        }
    }
    next.validate()?;
    Ok(next)
}

fn matching_baseline(mut map: ConfirmedMap, patch: &Patch) -> ConfirmedMap {
    if patch.retained_order.is_empty() {
        return map;
    }
    let mut records: HashMap<_, _> = map
        .units
        .drain(..)
        .map(|unit| (unit.id.clone(), unit))
        .collect();
    for entry in patch
        .entries
        .values()
        .filter(|entry| entry.kind == EntryKind::Blocked)
    {
        records.extend(
            entry
                .after
                .iter()
                .map(|unit| (unit.id.clone(), unit.clone())),
        );
        map.merged_into.extend(entry.merged_into.clone());
    }
    let current: HashSet<_> = patch.target_order.iter().collect();
    let mut insertion = HashMap::<_, Vec<_>>::new();
    let mut anchor = None;
    let retained: HashMap<_, _> = patch
        .entries
        .values()
        .flat_map(|entry| &entry.blocks)
        .flat_map(|block| &block.retained)
        .map(|unit| (&unit.id, unit))
        .collect();
    for id in &patch.retained_order {
        if current.contains(id) {
            anchor = Some(id);
        } else if let Some(unit) = retained.get(id) {
            insertion.entry(anchor).or_default().push((*unit).clone());
        }
    }
    map.units
        .extend(insertion.remove(&None).into_iter().flatten());
    for id in &patch.target_order {
        map.units.push(
            records
                .remove(id)
                .expect("validated output or unchanged unit"),
        );
        map.units
            .extend(insertion.remove(&Some(id)).into_iter().flatten());
    }
    map
}

#[cfg(test)]
mod tests;
