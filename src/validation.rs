use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::iter::once;

use sha2::{Digest, Sha256};

use crate::{
    ByteRange, Change, ChangeKind, ChangeProcedure, ContentHash, MergeSuccessor, NestedBlockKind,
    PermanentId, ProofRelation, RecoveryKind, Resolution, ReviewStatus, Snapshot, SourceMap,
    SourceSpan, StaleCandidate, StaleUnit, Unit, UnitKind, FORMAT_VERSION, INITIAL_VERSION,
};

impl Snapshot {
    /// Check ranges, traversal, identities, lineage, and the reverse index.
    pub fn validate(&self) -> Result<(), String> {
        if self.version.is_empty() {
            return Err("snapshot version must not be empty".into());
        }
        crate::source_paths::validate_prefix(&self.path_prefix)?;
        let mut sources = BTreeMap::new();
        for source in &self.sources {
            crate::source_paths::validate_path(&source.path)?;
            if source.path.is_empty() || sources.insert(source.path.as_str(), source).is_some() {
                return Err(format!("empty or duplicate source path: {:?}", source.path));
            }
        }

        for (index, span) in self.traversal.iter().enumerate() {
            let source = sources.get(span.source_path.as_str()).ok_or_else(|| {
                format!(
                    "unknown source {:?} at traversal[{index}]",
                    span.source_path
                )
            })?;
            if source
                .original_text
                .get(span.range.start..span.range.end)
                .is_none()
            {
                return Err(format!(
                    "invalid UTF-8 byte range in {:?} at traversal[{index}]",
                    span.source_path
                ));
            }
        }

        let mut occupied = HashSet::new();
        let mut previous_start = None;
        let mut index = BTreeMap::<&str, BTreeMap<&ByteRange, BTreeSet<&PermanentId>>>::new();
        for (unit_index, unit) in self.units.iter().enumerate() {
            let Some(&start) = unit.spans.first() else {
                return Err(format!("units[{unit_index}] has no traversal spans"));
            };
            if previous_start.is_some_and(|previous| previous >= start)
                || !is_increasing(&unit.spans)
            {
                return Err(format!("units[{unit_index}] is out of document order"));
            }
            previous_start = Some(start);
            let mut hash = Sha256::new();
            for &position in &unit.spans {
                let span = self.traversal.get(position).ok_or_else(|| {
                    format!("units[{unit_index}] references missing traversal[{position}]")
                })?;
                if !occupied.insert(position) {
                    return Err(format!("traversal[{position}] belongs to multiple units"));
                }
                let ids = index
                    .entry(span.source_path.as_str())
                    .or_default()
                    .entry(&span.range)
                    .or_default();
                ids.extend(unit.id.as_ref());
                let text = &sources[span.source_path.as_str()].original_text;
                hash.update(&text[span.range.start..span.range.end]);
            }
            if !crate::nested::validate_nested_blocks(unit, &self.traversal, &sources) {
                return Err(format!("invalid nested_blocks in units[{unit_index}]"));
            }
            if ContentHash::from_hasher(hash) != unit.content_hash {
                return Err(format!(
                    "content_hash does not match text of units[{unit_index}]"
                ));
            }
        }

        for source in &self.sources {
            let expected = index.remove(source.path.as_str()).unwrap_or_default();
            if source.range_index.len() != expected.len()
                || expected
                    .into_iter()
                    .zip(&source.range_index)
                    .any(|((range, ids), entry)| {
                        range != &entry.range || ids.into_iter().ne(&entry.ids)
                    })
            {
                return Err(format!(
                    "range_index does not match unit spans in {:?}",
                    source.path
                ));
            }
        }

        self.validate_lineage()?;
        self.validate_sections(&sources)?;
        self.validate_proof_relations()
    }

    fn validate_proof_relations(&self) -> Result<(), String> {
        let ids = self
            .units
            .iter()
            .enumerate()
            .filter_map(|(index, unit)| unit.id.as_ref().map(|id| (id, index)))
            .collect::<BTreeMap<_, _>>();
        let theorem_index = |id: &PermanentId| {
            ids.get(id)
                .copied()
                .filter(|&index| self.units[index].kind == UnitKind::Theorem)
        };
        for (index, unit) in self.units.iter().enumerate() {
            let Some(relation) = &unit.proof_of else {
                continue;
            };
            if unit.kind != UnitKind::Proof {
                return Err(format!("units[{index}] uses proof_of on a non-proof unit"));
            }
            let valid = match relation {
                ProofRelation::AdjacentImmediatelyAfter { theorem_id } => theorem_index(theorem_id)
                    .is_some_and(|theorem| self.adjacent_units(theorem, index)),
                ProofRelation::Reference { label, theorem_id } => {
                    !label.trim().is_empty() && theorem_index(theorem_id).is_some()
                }
                ProofRelation::NestedReference {
                    label,
                    unit_id,
                    block_path,
                } => ids
                    .get(unit_id)
                    .and_then(|&target| self.units[target].nested_block(block_path))
                    .is_some_and(|block| {
                        block.kind == NestedBlockKind::Theorem && block.labels.contains(label)
                    }),
                ProofRelation::Decided {
                    theorem_id,
                    rationale,
                    ..
                } => !rationale.trim().is_empty() && theorem_index(theorem_id).is_some(),
                ProofRelation::Unresolved {
                    ref_keys,
                    candidate_theorems,
                } => {
                    ref_keys.iter().all(|key| !key.trim().is_empty())
                        && is_increasing(candidate_theorems)
                        && candidate_theorems.iter().all(|&index| {
                            self.units.get(index).is_some_and(|unit| {
                                unit.kind == UnitKind::Theorem || unit.has_nested_theorem()
                            })
                        })
                }
            };
            if !valid {
                return Err(format!("invalid proof_of relation for units[{index}]"));
            }
        }
        Ok(())
    }

    fn validate_lineage(&self) -> Result<(), String> {
        let mut active = BTreeMap::new();
        for unit in &self.units {
            if let Some(id) = &unit.id {
                if active.insert(id, unit.split_parent.as_ref()).is_some() {
                    return Err(format!("duplicate unit ID: {}", id.as_str()));
                }
            } else if unit.split_parent.is_some() {
                return Err("an unresolved unit cannot have a split_parent".into());
            }
        }

        let mut checked = HashSet::new();
        for &id in active.keys() {
            let mut chain = HashSet::new();
            let mut next = Some(id);
            while let Some(id) = next {
                if checked.contains(id) {
                    break;
                }
                if !chain.insert(id) {
                    return Err(format!("cycle in split parents at {}", id.as_str()));
                }
                next = active.get(id).copied().flatten();
            }
            checked.extend(chain);
        }

        let mut retired = HashSet::new();
        for link in &self.merge_successors {
            if active.contains_key(&link.retired) || !retired.insert(&link.retired) {
                return Err(format!(
                    "merge retirement must name a distinct inactive ID: {}",
                    link.retired.as_str()
                ));
            }
            if !active.contains_key(&link.successor) {
                return Err(format!(
                    "merge successor must name an active ID: {}",
                    link.successor.as_str()
                ));
            }
        }
        Ok(())
    }
}

impl SourceMap {
    /// Validate the current snapshot, the recorded snapshots, and their transitions.
    pub fn validate(&self) -> Result<(), String> {
        self.validated_stale().map(|_| ())
    }

    pub(crate) fn validated_stale(&self) -> Result<BTreeMap<PermanentId, StaleOrigin<'_>>, String> {
        validate_format_version(self.format_version)?;
        let snapshots = self
            .history
            .iter()
            .map(|entry| &entry.snapshot)
            .chain(once(&self.snapshot));
        let mut versions = HashSet::new();
        let mut retired = HashSet::new();
        for snapshot in snapshots.clone() {
            snapshot
                .validate()
                .map_err(|err| format!("snapshot {:?}: {err}", snapshot.version))?;
            if !versions.insert(&snapshot.version) {
                return Err(format!("duplicate snapshot version {:?}", snapshot.version));
            }
            validate_retired_ids(snapshot, &retired)?;
            retired.extend(snapshot.merge_successors.iter().map(|link| &link.retired));
        }
        let mut stale = BTreeMap::new();
        for (entry, target) in self.history.iter().zip(snapshots.skip(1)) {
            entry
                .procedure
                .validate_transition(&entry.snapshot, target, &mut stale)?;
        }
        Ok(stale)
    }
}

impl ChangeProcedure {
    /// Check the procedure against the exact snapshots named by its versions.
    pub fn validate(&self, base: &Snapshot, target: &Snapshot) -> Result<(), String> {
        base.validate()?;
        target.validate()?;
        let retired = base
            .merge_successors
            .iter()
            .map(|link| &link.retired)
            .collect();
        validate_retired_ids(target, &retired)?;
        self.validate_transition(base, target, &mut BTreeMap::new())
    }

    fn validate_transition<'a>(
        &self,
        base: &'a Snapshot,
        target: &'a Snapshot,
        stale: &mut BTreeMap<PermanentId, StaleOrigin<'a>>,
    ) -> Result<(), String> {
        validate_format_version(self.format_version)?;
        if self.base_version != base.version
            || self.target_version != target.version
            || base.version == target.version
        {
            return Err(format!(
                "procedure versions {:?} -> {:?} do not match distinct snapshots {:?} -> {:?}",
                self.base_version, self.target_version, base.version, target.version
            ));
        }

        validate_damage_regions(base, target, &self.damaged_regions, self.tex_scan.as_ref())?;

        let mut base_ids = identified_units(base);
        base_ids.extend(stale.values().map(|origin| {
            let unit = origin.unit();
            (unit.id.as_ref().expect("stale units have an ID"), unit)
        }));
        let target_ids = identified_units(target);
        for (&id, before) in &base_ids {
            if let Some(after) = target_ids.get(id) {
                if before.split_parent != after.split_parent {
                    return Err(format!("split_parent changed for {}", id.as_str()));
                }
            }
        }

        let mut listed_before = HashSet::new();
        let mut listed_after = HashSet::new();
        let mut merge_successors = BTreeMap::new();
        let mut listed_stale = HashSet::new();
        for (index, change) in self.changes.iter().enumerate() {
            let result = (|| {
                let mut before = change_units(&change.before, base, &mut listed_before)?;
                let after = change_units(&change.after, target, &mut listed_after)?;
                let has_stale = match &change.resolution {
                    Resolution::PendingDamage { stale, .. }
                    | Resolution::Recovered { stale, .. }
                    | Resolution::Unresolved {
                        stale: Some(stale), ..
                    } => !stale.is_empty(),
                    _ => false,
                };
                if before.is_empty() && after.is_empty() && !has_stale {
                    return Err("change has no units".into());
                }
                if change.rationale.trim().is_empty() {
                    return Err("change rationale must not be blank".into());
                }
                match &change.resolution {
                    Resolution::Resolved { kind } => validate_resolved(
                        *kind,
                        &before,
                        &after,
                        &base_ids,
                        &target_ids,
                        &mut merge_successors,
                    ),
                    Resolution::Unresolved {
                        stale: records,
                        candidates,
                    } => {
                        validate_unresolved(change, &before, &after, &target_ids)?;
                        validate_pending(
                            change,
                            base,
                            records.as_deref(),
                            candidates,
                            &target_ids,
                            stale,
                            &mut listed_stale,
                        )
                    }
                    Resolution::PendingDamage {
                        stale: records,
                        candidates,
                    } => {
                        validate_unresolved(change, &before, &after, &target_ids)?;
                        validate_pending(
                            change,
                            base,
                            Some(records),
                            candidates,
                            &target_ids,
                            stale,
                            &mut listed_stale,
                        )
                    }
                    Resolution::SupersededObservation => {
                        if !after.is_empty() || before.iter().any(|unit| unit.id.is_some()) {
                            return Err(
                                "only unassigned base observations can be superseded".into()
                            );
                        }
                        Ok(())
                    }
                    Resolution::Recovered {
                        stale: records,
                        kind,
                    } => {
                        if records.is_empty() {
                            return Err("a recovery must name a previously pending ID".into());
                        }
                        if *kind == RecoveryKind::Delete
                            && (!self.damaged_regions.is_empty()
                                || self.tex_scan.as_ref().is_some_and(|scan| !scan.is_clean()))
                        {
                            return Err("retiring a pending identity requires a clean scan".into());
                        }
                        for record in records {
                            let origin = reference_stale(record, stale, &mut listed_stale)?;
                            if origin.snapshot.version == base.version {
                                return Err(
                                    "a stale recovery must follow its pending transition".into()
                                );
                            }
                            before.push(origin.unit());
                            stale.remove(&record.id);
                        }
                        let kind_of_origin = before[0].kind;
                        if before
                            .iter()
                            .chain(&after)
                            .any(|unit| unit.kind != kind_of_origin)
                        {
                            return Err("a stale recovery must keep the unit kind".into());
                        }
                        let kind = match kind {
                            RecoveryKind::Restore => ChangeKind::Edit,
                            RecoveryKind::Split => ChangeKind::Split,
                            RecoveryKind::Merge => ChangeKind::Merge,
                            RecoveryKind::Delete => ChangeKind::Delete,
                        };
                        validate_resolved(
                            kind,
                            &before,
                            &after,
                            &base_ids,
                            &target_ids,
                            &mut merge_successors,
                        )
                    }
                }
            })();
            result.map_err(|err| {
                format!(
                    "procedure {:?} -> {:?}, changes[{index}]: {err}",
                    base.version, target.version
                )
            })?;
        }

        if stale.keys().any(|id| !listed_stale.contains(id)) {
            return Err("procedure omits pending identities".into());
        }
        let recorded = target
            .merge_successors
            .iter()
            .map(|MergeSuccessor { retired, successor }| (retired, successor))
            .collect::<BTreeMap<_, _>>();
        if merge_successors != recorded {
            return Err("target merge_successors do not match this procedure's merges".into());
        }

        let before = unlisted_units(base, &listed_before);
        let after = unlisted_units(target, &listed_after);
        if before.is_none() || before != after {
            return Err("procedure omits changed or unresolved units".into());
        }
        Ok(())
    }
}

fn is_increasing(indices: &[usize]) -> bool {
    indices.windows(2).all(|pair| pair[0] < pair[1])
}

fn validate_format_version(version: u32) -> Result<(), String> {
    if version != FORMAT_VERSION {
        return Err(format!(
            "unsupported format_version {version}; expected {FORMAT_VERSION}"
        ));
    }
    Ok(())
}

fn validate_retired_ids(
    snapshot: &Snapshot,
    retired: &HashSet<&PermanentId>,
) -> Result<(), String> {
    for id in snapshot.units.iter().filter_map(|unit| unit.id.as_ref()) {
        if retired.contains(id) {
            return Err(format!("previously retired ID is active: {}", id.as_str()));
        }
    }
    Ok(())
}

fn identified_units(snapshot: &Snapshot) -> BTreeMap<&PermanentId, &Unit> {
    snapshot
        .units
        .iter()
        .filter_map(|unit| unit.id.as_ref().map(|id| (id, unit)))
        .collect()
}

fn unlisted_units<'a>(
    snapshot: &'a Snapshot,
    listed: &HashSet<usize>,
) -> Option<BTreeMap<&'a PermanentId, (&'a ContentHash, UnitKind)>> {
    snapshot
        .units
        .iter()
        .enumerate()
        .filter(|(index, _)| !listed.contains(index))
        .map(|(_, unit)| {
            unit.id
                .as_ref()
                .map(|id| (id, (&unit.content_hash, unit.kind)))
        })
        .collect()
}

fn change_units<'a>(
    indices: &[usize],
    snapshot: &'a Snapshot,
    listed: &mut HashSet<usize>,
) -> Result<Vec<&'a Unit>, String> {
    if !is_increasing(indices) {
        return Err("unit indices must be distinct and in document order".into());
    }
    indices
        .iter()
        .map(|&index| {
            let unit = snapshot
                .units
                .get(index)
                .ok_or_else(|| format!("snapshot {:?} has no units[{index}]", snapshot.version))?;
            if !listed.insert(index) {
                return Err(format!(
                    "units[{index}] in snapshot {:?} appears in multiple changes",
                    snapshot.version
                ));
            }
            Ok(unit)
        })
        .collect()
}

fn validate_resolved<'a>(
    kind: ChangeKind,
    before: &[&'a Unit],
    after: &[&'a Unit],
    base_ids: &BTreeMap<&PermanentId, &Unit>,
    target_ids: &BTreeMap<&PermanentId, &Unit>,
    merge_successors: &mut BTreeMap<&'a PermanentId, &'a PermanentId>,
) -> Result<(), String> {
    let (old, new) = (
        before
            .iter()
            .map(|unit| unit.id.as_ref())
            .collect::<Option<Vec<_>>>(),
        after
            .iter()
            .map(|unit| unit.id.as_ref())
            .collect::<Option<Vec<_>>>(),
    );
    let (Some(old), Some(new)) = (old, new) else {
        return Err("resolved changes require assigned IDs on both sides".into());
    };
    let valid = match (kind, old.as_slice(), new.as_slice()) {
        (ChangeKind::Move | ChangeKind::Edit | ChangeKind::MoveAndEdit, [old], [new]) => old == new,
        (ChangeKind::Retain, [old], [new]) => {
            old == new
                && before[0].kind == after[0].kind
                && before[0].content_hash == after[0].content_hash
        }
        (ChangeKind::Insert, [], [new]) => {
            !base_ids.contains_key(new) && after[0].split_parent.is_none()
        }
        (ChangeKind::Delete, [old], []) => !target_ids.contains_key(old),
        (ChangeKind::Split, [parent], children) if children.len() >= 2 => {
            children.contains(parent)
                && after.iter().zip(children).all(|(unit, child)| {
                    child == parent
                        || (!base_ids.contains_key(child)
                            && unit.split_parent.as_ref() == Some(*parent))
                })
        }
        (ChangeKind::Merge, parents, [successor])
            if parents.len() >= 2 && parents.contains(successor) =>
        {
            merge_successors.extend(
                parents
                    .iter()
                    .filter(|id| *id != successor)
                    .map(|id| (*id, *successor)),
            );
            true
        }
        _ => false,
    };
    if !valid {
        return Err(format!("invalid units or lineage for {kind:?}"));
    }
    Ok(())
}

fn validate_unresolved(
    change: &Change,
    before: &[&Unit],
    after: &[&Unit],
    target_ids: &BTreeMap<&PermanentId, &Unit>,
) -> Result<(), String> {
    if change.review_status != ReviewStatus::Pending
        || after.iter().any(|unit| unit.id.is_some())
        || before.iter().any(|unit| {
            unit.id
                .as_ref()
                .is_some_and(|id| target_ids.contains_key(id))
        })
    {
        return Err(
            "unresolved changes require pending review and unassigned target identities".into(),
        );
    }

    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct StaleOrigin<'a> {
    pub snapshot: &'a Snapshot,
    pub index: usize,
}

impl<'a> StaleOrigin<'a> {
    pub(crate) fn unit(self) -> &'a Unit {
        &self.snapshot.units[self.index]
    }

    pub(crate) fn record(self) -> StaleUnit {
        StaleUnit {
            id: self
                .unit()
                .id
                .clone()
                .expect("a stale record names an assigned ID"),
            version: self.snapshot.version.clone(),
            unit: self.index,
        }
    }
}

fn reference_stale<'a>(
    record: &StaleUnit,
    stale: &BTreeMap<PermanentId, StaleOrigin<'a>>,
    listed: &mut HashSet<PermanentId>,
) -> Result<StaleOrigin<'a>, String> {
    let origin = stale
        .get(&record.id)
        .copied()
        .filter(|origin| origin.snapshot.version == record.version && origin.index == record.unit)
        .ok_or_else(|| {
            format!(
                "stale identity {} does not match the recorded history",
                record.id.as_str()
            )
        })?;
    if !listed.insert(record.id.clone()) {
        return Err(format!(
            "stale identity {} is listed more than once",
            record.id.as_str()
        ));
    }
    Ok(origin)
}

fn validate_pending<'a>(
    change: &Change,
    base: &'a Snapshot,
    records: Option<&[StaleUnit]>,
    candidates: &[StaleCandidate],
    target_ids: &BTreeMap<&PermanentId, &Unit>,
    stale: &mut BTreeMap<PermanentId, StaleOrigin<'a>>,
    listed: &mut HashSet<PermanentId>,
) -> Result<(), String> {
    let mut current = BTreeSet::new();
    let mut historical = BTreeSet::new();
    for record in records.unwrap_or_default() {
        if target_ids.contains_key(&record.id) {
            return Err(format!(
                "pending identity {} is assigned in the target",
                record.id.as_str()
            ));
        }
        if record.version == base.version {
            if change.before.binary_search(&record.unit).is_err()
                || base.units[record.unit].id.as_ref() != Some(&record.id)
                || stale.contains_key(&record.id)
                || !listed.insert(record.id.clone())
            {
                return Err(
                    "new stale identity must match a distinct assigned unit in before".into(),
                );
            }
            current.insert(record.unit);
            stale.insert(
                record.id.clone(),
                StaleOrigin {
                    snapshot: base,
                    index: record.unit,
                },
            );
        } else {
            reference_stale(record, stale, listed)?;
            historical.insert(&record.id);
        }
    }
    if records.is_some()
        && change
            .before
            .iter()
            .any(|index| base.units[*index].id.is_some() && !current.contains(index))
    {
        return Err("pending correspondence omits an assigned base identity".into());
    }
    let mut distinct = HashSet::new();
    for candidate in candidates {
        if (candidate.before.is_empty() && candidate.stale_ids.is_empty())
            || candidate.after.is_empty()
            || !is_increasing(&candidate.before)
            || !is_increasing(&candidate.after)
            || !candidate.stale_ids.windows(2).all(|pair| pair[0] < pair[1])
            || candidate
                .before
                .iter()
                .any(|index| change.before.binary_search(index).is_err())
            || candidate
                .after
                .iter()
                .any(|index| change.after.binary_search(index).is_err())
            || candidate
                .stale_ids
                .iter()
                .any(|id| !historical.contains(id))
            || candidate.rationale.trim().is_empty()
            || !distinct.insert((&candidate.before, &candidate.stale_ids, &candidate.after))
        {
            return Err("candidate must name a distinct, explained correspondence within the unresolved change".into());
        }
    }
    Ok(())
}

fn validate_damage_regions(
    base: &Snapshot,
    target: &Snapshot,
    regions: &[SourceSpan],
    tex_scan: Option<&crate::tex::ScanDiagnostics>,
) -> Result<(), String> {
    if let Some(scan) = tex_scan {
        if !scan.fragments().eq(regions.iter()) {
            return Err("TeX damage fragments must match the procedure's damaged regions".into());
        }
    }
    if regions.is_empty() && tex_scan.is_none() {
        return Ok(());
    }
    let sources: HashMap<_, _> = target
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.original_text.as_str()))
        .collect();
    let mut by_path = HashMap::<&str, Vec<&ByteRange>>::new();
    for region in regions {
        let path = region.source_path.as_str();
        if sources
            .get(path)
            .and_then(|text| text.get(region.range.start..region.range.end))
            .is_none()
        {
            return Err(format!("invalid damaged region in {path:?}"));
        }
        by_path.entry(path).or_default().push(&region.range);
    }

    let initial = base.version == INITIAL_VERSION
        && base.sources.is_empty()
        && base.traversal.is_empty()
        && base.units.is_empty()
        && base.merge_successors.is_empty();
    let assigned_damage = if let Some(scan) = tex_scan {
        target
            .units
            .iter()
            .zip(scan.damage_flags(target)?)
            .any(|(unit, damaged)| damaged && unit.id.is_some())
    } else {
        target.units.iter().any(|unit| {
            unit.id.is_some()
                && unit.spans.iter().any(|&span| {
                    let span = &target.traversal[span];
                    by_path
                        .get(span.source_path.as_str())
                        .is_some_and(|ranges| {
                            ranges.iter().any(|range| range.intersects(&span.range))
                        })
                })
        })
    };
    if !initial && assigned_damage {
        return Err("damaged target units must have unassigned identities".into());
    }
    Ok(())
}
