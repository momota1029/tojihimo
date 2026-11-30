use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::marker::PhantomData;

use serde::de::{Error, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};

use crate::source_paths::{validate_path, validate_prefix};
use crate::tex::{DAMAGE, FRAME, PROOF_HINTS};
use crate::{ContentHash, PermanentId, UnitKind};

use super::{
    Block, ConfirmedMap, EntryKind, Fragment, Patch, PatchEntry, ProofLink, UnitRecord,
    FORMAT_VERSION,
};

pub(super) fn check_version(version: u32) -> Result<(), String> {
    if version != FORMAT_VERSION {
        return Err(format!(
            "unsupported format_version {version}; expected {FORMAT_VERSION}"
        ));
    }
    Ok(())
}

pub(super) fn unique_set<'de, D, T>(deserializer: D) -> Result<BTreeSet<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Ord,
{
    let mut set = BTreeSet::new();
    for item in Vec::<T>::deserialize(deserializer)? {
        if !set.insert(item) {
            return Err(D::Error::custom("duplicate ID in set"));
        }
    }
    Ok(set)
}

pub(super) fn unique_map<'de, D, K, V>(deserializer: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: Deserializer<'de>,
    K: Deserialize<'de> + Ord,
    V: Deserialize<'de>,
{
    struct UniqueMap<K, V>(PhantomData<(K, V)>);
    impl<'de, K: Deserialize<'de> + Ord, V: Deserialize<'de>> Visitor<'de> for UniqueMap<K, V> {
        type Value = BTreeMap<K, V>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an object with unique ID keys")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Self::Value, A::Error> {
            let mut map = BTreeMap::new();
            while let Some((key, value)) = input.next_entry()? {
                if map.insert(key, value).is_some() {
                    return Err(A::Error::custom("duplicate ID key"));
                }
            }
            Ok(map)
        }
    }
    deserializer.deserialize_map(UniqueMap(PhantomData))
}

impl ConfirmedMap {
    pub fn validate(&self) -> Result<(), String> {
        check_version(self.format_version)?;
        validate_prefix(&self.path_prefix)?;
        let mut active = HashMap::new();
        for unit in &self.units {
            unit.validate()?;
            if self.retired.contains(&unit.id) || active.insert(&unit.id, unit).is_some() {
                return Err(format!("duplicate or retired unit ID {}", unit.id.as_str()));
            }
        }
        for (old, successor) in &self.merged_into {
            if !self.retired.contains(old)
                || !(active.contains_key(successor) || self.retired.contains(successor))
            {
                return Err(format!("invalid merge successor for {}", old.as_str()));
            }
        }
        check_cycles(
            &self.retired,
            |id| self.merged_into.get(id),
            "merge successor",
        )?;
        check_cycles(
            active.keys().copied(),
            |id| active.get(id).and_then(|unit| unit.split_parent.as_ref()),
            "split parent",
        )
    }

    /// SHA-256 of compact JSON with all object keys in lexicographic order.
    pub fn canonical_hash(&self) -> Result<ContentHash, String> {
        let mut value = serde_json::to_value(self).map_err(|error| error.to_string())?;
        value.sort_all_objects();
        let json = serde_json::to_string(&value).map_err(|error| error.to_string())?;
        Ok(ContentHash::of_fragments([json.as_str()]))
    }
}

fn check_cycles<'a>(
    ids: impl IntoIterator<Item = &'a PermanentId>,
    next: impl Fn(&PermanentId) -> Option<&'a PermanentId>,
    name: &str,
) -> Result<(), String> {
    let mut checked = HashSet::new();
    let mut chain = HashSet::new();
    for id in ids {
        let mut current = Some(id);
        while let Some(id) = current {
            if checked.contains(id) {
                break;
            }
            if !chain.insert(id) {
                return Err(format!("cycle in {name} at {}", id.as_str()));
            }
            current = next(id);
        }
        checked.extend(chain.drain());
    }
    Ok(())
}

impl UnitRecord {
    fn validate(&self) -> Result<(), String> {
        let invalid = |field| format!("invalid {field} for unit {}", self.id.as_str());
        validate_fragments(&self.fragments)?;
        if ContentHash::of_fragments(self.fragments.iter().map(|fragment| fragment.text.as_str()))
            != self.content_hash
        {
            return Err(invalid("content_hash"));
        }
        if (self.kind == UnitKind::Heading) != self.heading.is_some()
            || (self.kind != UnitKind::Frame && self.frame.is_some())
        {
            return Err(invalid("heading or frame metadata"));
        }
        if [FRAME, PROOF_HINTS, DAMAGE]
            .iter()
            .any(|key| self.annotations.contains_key(*key))
        {
            return Err(invalid("position-dependent or duplicate annotation"));
        }
        if let Some(link) = &self.proof_of {
            if self.kind != UnitKind::Proof || !valid_proof(link, &self.id) {
                return Err(invalid("proof_of"));
            }
        }
        if self.split_parent.as_ref() == Some(&self.id) {
            return Err(invalid("split_parent"));
        }

        if !self.nested_blocks.is_empty() {
            if !matches!(
                self.kind,
                UnitKind::Theorem | UnitKind::Proof | UnitKind::Figure | UnitKind::Frame
            ) {
                return Err(invalid("nested_blocks"));
            }
            let text = self.text();
            let mut next_at_depth = Vec::new();
            let mut parents = Vec::new();
            for block in &self.nested_blocks {
                let (Some(first), Some(last)) = (block.ranges.first(), block.ranges.last()) else {
                    return Err(invalid("empty nested block ranges"));
                };
                if block.depth > parents.len()
                    || block.depth >= crate::nested::MAX_ENVIRONMENTS
                    || block.environment.trim().is_empty()
                    || block.ranges.iter().any(|range| {
                        range.start >= range.end || text.get(range.start..range.end).is_none()
                    })
                    || block
                        .ranges
                        .windows(2)
                        .any(|pair| pair[0].end > pair[1].start)
                {
                    return Err(invalid("nested block ranges or depth"));
                }
                parents.truncate(block.depth);
                next_at_depth.truncate(block.depth + 1);
                if parents
                    .last()
                    .is_some_and(|(start, end)| first.start < *start || last.end > *end)
                    || next_at_depth
                        .get(block.depth)
                        .is_some_and(|end| first.start < *end)
                {
                    return Err(invalid("nested block containment or order"));
                }
                parents.push((first.start, last.end));
                if let Some(end) = next_at_depth.get_mut(block.depth) {
                    *end = last.end;
                } else {
                    next_at_depth.push(last.end);
                }
            }
        }
        Ok(())
    }
}

fn valid_proof(link: &ProofLink, id: &PermanentId) -> bool {
    match link {
        ProofLink::Adjacent { theorem_id } => theorem_id != id,
        ProofLink::Reference { label, theorem_id } => theorem_id != id && !label.trim().is_empty(),
        ProofLink::NestedReference {
            label, block_path, ..
        } => !label.trim().is_empty() && !block_path.is_empty(),
        ProofLink::Decided {
            theorem_id,
            rationale,
            ..
        } => theorem_id != id && !rationale.trim().is_empty(),
        ProofLink::Unresolved {
            ref_keys,
            candidate_theorems,
        } => {
            ref_keys.iter().all(|key| !key.trim().is_empty())
                && candidate_theorems.windows(2).all(|pair| pair[0] < pair[1])
        }
    }
}

fn validate_fragments(fragments: &[Fragment]) -> Result<(), String> {
    if fragments.is_empty() {
        return Err("a unit needs fragments with nonempty source paths".into());
    }
    fragments
        .iter()
        .try_for_each(|fragment| validate_path(&fragment.source_path))
}

impl Patch {
    pub fn validate(&self, map: &ConfirmedMap) -> Result<(), String> {
        map.validate()?;
        check_version(self.format_version)?;
        if self.base != map.canonical_hash()? {
            return Err(
                "patch base hash does not match the confirmed map (possible interrupted apply)"
                    .into(),
            );
        }

        validate_prefix(&self.path_prefix)?;
        let normalized_map = map.with_path_prefix(&self.path_prefix)?;
        let old: HashMap<_, _> = normalized_map
            .units
            .iter()
            .map(|unit| (&unit.id, unit))
            .collect();
        let order: HashMap<_, _> = self
            .target_order
            .iter()
            .enumerate()
            .map(|(index, id)| (id, index))
            .collect();
        if order.len() != self.target_order.len() {
            return Err("duplicate ID in target_order".into());
        }
        if !self.target_positions.is_empty()
            && (self.target_positions.len() != order.len()
                || self
                    .target_order
                    .iter()
                    .any(|id| !self.target_positions.contains_key(id))
                || self
                    .target_order
                    .windows(2)
                    .any(|pair| self.target_positions[&pair[0]] >= self.target_positions[&pair[1]]))
        {
            return Err("target_positions must follow target_order".into());
        }
        let mut observation_positions: HashSet<_> =
            self.target_positions.values().copied().collect();
        let mut owned = HashSet::new();
        let mut touched = HashSet::new();
        let mut replacements = HashSet::new();
        let mut retained = HashSet::new();
        for (key, entry) in &self.entries {
            let ids = entry.ids();
            if ids.first().copied() != Some(key) || ids.iter().any(|id| !owned.insert(*id)) {
                return Err(
                    "patch entries need a canonical unit key and disjoint member IDs".into(),
                );
            }
            let before: HashSet<_> = entry.before.iter().map(|record| &record.id).collect();
            let after: HashSet<_> = entry.after.iter().map(|unit| &unit.id).collect();
            if before.len() != entry.before.len() || after.len() != entry.after.len() {
                return Err("duplicate ID in an entry's before or after list".into());
            }
            if ids.iter().any(|id| {
                map.retired.contains(*id) || (old.contains_key(*id) && !before.contains(*id))
            }) {
                return Err(
                    "an entry names a retired ID or omits an active member from before".into(),
                );
            }
            for version in &entry.before {
                if old
                    .get(&version.id)
                    .is_none_or(|unit| unit.content_hash != version.content_hash)
                {
                    return Err(format!(
                        "before hash does not match unit {}",
                        version.id.as_str()
                    ));
                }
            }
            for unit in &entry.after {
                unit.validate()?;
            }
            for block in &entry.blocks {
                block.validate()?;
                if (!block.observed_details.is_empty()
                    && self.target_positions.len() != order.len())
                    || block
                        .observed_details
                        .iter()
                        .any(|details| !observation_positions.insert(details.position))
                {
                    return Err("invalid or duplicate observed position".into());
                }
                for unit in &block.retained {
                    if !retained.insert(&unit.id) || after.contains(&unit.id) {
                        return Err(
                            "duplicate retained ID or retained unit also appears in after".into(),
                        );
                    }
                }
            }
            if entry.merged_into.iter().any(|(id, successor)| {
                id == successor
                    || after.contains(id)
                    || !ids.contains(successor)
                    || retained.contains(id)
            }) {
                return Err("invalid merge successor in patch entry".into());
            }
            check_cycles(
                entry.merged_into.keys(),
                |id| entry.merged_into.get(id),
                "patch merge successor",
            )?;
            entry.validate_shape(&before, &after)?;

            let positions = entry
                .after
                .iter()
                .map(|unit| order.get(&unit.id).copied())
                .collect::<Option<Vec<_>>>()
                .ok_or("entry output missing from target_order")?;
            if positions.windows(2).any(|pair| pair[0] >= pair[1]) {
                return Err("entry output must follow target_order".into());
            }
            let predecessor = positions
                .first()
                .and_then(|index| index.checked_sub(1))
                .map(|index| &self.target_order[index]);
            if entry.after_anchor.as_ref() != predecessor {
                return Err(
                    "after_anchor must name the immediate predecessor in target_order".into(),
                );
            }
            touched.extend(before);
            replacements.extend(after);
        }

        let unchanged: Vec<_> = map
            .units
            .iter()
            .map(|unit| &unit.id)
            .filter(|id| !touched.contains(id))
            .collect();
        if unchanged.iter().any(|id| !order.contains_key(id))
            || unchanged
                .windows(2)
                .any(|pair| order[pair[0]] >= order[pair[1]])
            || order.len() != unchanged.len() + replacements.len()
        {
            return Err(
                "target_order does not correspond to the patch and the unchanged units".into(),
            );
        }

        let parked: HashSet<_> = self.retained_order.iter().collect();
        if parked.len() != self.retained_order.len()
            || parked
                .iter()
                .any(|id| !retained.contains(id) && !order.contains_key(id))
            || !retained.is_subset(&parked)
            || (retained.is_empty() && !parked.is_empty())
        {
            return Err("invalid retained_order".into());
        }
        for (id, decision) in &self.decisions {
            let replacement = id != &decision.output_id;
            let matches_observation = |unit: &UnitRecord| {
                unit.kind == decision.observed.kind && unit.fragments == decision.observed.fragments
            };
            let valid = if decision.applied {
                (!replacement || map.retired.contains(id))
                    && old
                        .get(&decision.output_id)
                        .is_some_and(|unit| matches_observation(unit))
            } else {
                let kind = if replacement {
                    EntryKind::Replace
                } else {
                    EntryKind::Change
                };
                self.entries
                    .get(id.min(&decision.output_id))
                    .is_some_and(|entry| {
                        entry.kind == kind
                            && &entry.before[0].id == id
                            && entry.after[0].id == decision.output_id
                            && matches_observation(&entry.after[0])
                    })
            };
            if !valid || decision.occurrence >= decision.occurrences {
                return Err(format!("invalid saved decision for {}", id.as_str()));
            }
        }
        if let Some(transaction) = &self.in_flight {
            for entry in transaction.entry.iter().chain(&transaction.entries) {
                for unit in &entry.after {
                    unit.validate()?;
                }
                for block in &entry.blocks {
                    block.validate()?;
                }
            }
        }
        for block in &self.unkeyed {
            if !block.retained.is_empty() {
                return Err("an unkeyed observation cannot retain an ID".into());
            }
            block.validate()?;
        }
        Ok(())
    }
}

impl PatchEntry {
    fn validate_shape(
        &self,
        before: &HashSet<&PermanentId>,
        after: &HashSet<&PermanentId>,
    ) -> Result<(), String> {
        use EntryKind::*;
        let valid = match self.kind {
            Add => before.is_empty() && !after.is_empty(),
            Delete => !before.is_empty() && after.is_empty(),
            Change => before.len() == 1 && before == after && self.merged_into.is_empty(),
            Replace => {
                before.len() == 1
                    && after.len() == 1
                    && before.is_disjoint(after)
                    && self.merged_into.is_empty()
                    && self.after[0].split_parent.is_none()
            }
            Split => {
                !before.is_empty()
                    && !after.is_empty()
                    && self
                        .after
                        .iter()
                        .any(|unit| !before.contains(&unit.id) && unit.split_parent.is_some())
            }
            Merge => !before.is_empty() && !after.is_empty() && !self.merged_into.is_empty(),
            Blocked => {
                !self.blocks.is_empty()
                    && self.blocks.iter().any(|block| !block.retained.is_empty())
            }
        };
        if !valid || (self.kind != Blocked && !self.blocks.is_empty()) {
            return Err("patch entry contents do not match its kind".into());
        }
        Ok(())
    }
}

impl Block {
    fn validate(&self) -> Result<(), String> {
        let ids: HashSet<_> = self.retained.iter().map(|unit| &unit.id).collect();
        for unit in &self.retained {
            unit.validate()?;
        }
        for unit in &self.observed {
            validate_fragments(&unit.fragments)?;
        }
        if (!self.observed_details.is_empty() && self.observed_details.len() != self.observed.len())
            || self
                .observed_details
                .iter()
                .any(|details| details.occurrence >= details.occurrences)
        {
            return Err("invalid blocked observation details".into());
        }
        if ids.len() != self.retained.len()
            || self.candidates.iter().any(|candidate| {
                candidate.before.iter().any(|id| !ids.contains(id))
                    || candidate
                        .after
                        .iter()
                        .any(|&index| index >= self.observed.len())
            })
        {
            return Err("invalid blocked candidate or retained ID".into());
        }
        Ok(())
    }
}
