use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::{
    PermanentId, ProofNote, ProofNoteKind, ProofRelation, Snapshot, TheoremSectionEvidence, Unit,
    UnitKind,
};

impl Snapshot {
    /// Produce informational proof-link notes for a change procedure's target snapshot.
    pub fn proof_notes(&self) -> Vec<ProofNote> {
        let mut theorems = Vec::new();
        let mut linked_theorems = HashSet::new();
        let mut unresolved_proofs = Vec::new();
        let mut recorded_proofs = BTreeMap::<usize, Vec<usize>>::new();
        let mut conflicts = Vec::new();
        let units_by_id: HashMap<_, _> = self
            .units
            .iter()
            .enumerate()
            .filter_map(|(index, unit)| unit.id.as_ref().map(|id| (id, index)))
            .collect();
        for (index, unit) in self.units.iter().enumerate() {
            match unit.kind {
                UnitKind::Theorem => theorems.push(index),
                UnitKind::Proof => {
                    if let Some(note) = self.proof_conflict(index, &units_by_id) {
                        conflicts.push(note);
                    }
                    if let Some(theorem_id) = unit.proof_of.as_ref().and_then(resolved_theorem) {
                        linked_theorems.insert(theorem_id);
                    } else if !matches!(unit.proof_of, Some(ProofRelation::NestedReference { .. }))
                    {
                        unresolved_proofs.push(index);
                        for &theorem in recorded_theorems(unit) {
                            recorded_proofs.entry(theorem).or_default().push(index);
                        }
                    }
                }
                UnitKind::Paragraph | UnitKind::Figure | UnitKind::Heading | UnitKind::Frame => {}
            }
        }

        let theorem_notes = theorems.iter().filter_map(|&index| {
            let unit = &self.units[index];
            if unit
                .id
                .as_ref()
                .is_some_and(|id| linked_theorems.contains(id))
            {
                return None;
            }
            let nearby = neighbors(&unresolved_proofs, index);
            let recorded = recorded_proofs.remove(&index).unwrap_or_default();
            let ref_keys = self.proof_ref_keys(nearby.iter().chain(&recorded).copied());
            let adjacent = nearby
                .iter()
                .copied()
                .find(|&proof| self.adjacent_units(index, proof));
            Some(ProofNote {
                kind: ProofNoteKind::TheoremWithoutLinkedProof,
                unit: index,
                ref_keys,
                adjacent,
                nearby_candidates: nearby,
                recorded_candidates: recorded,
                theorem_sections: Vec::new(),
            })
        });
        let proof_notes = unresolved_proofs.iter().map(|&index| {
            let nearby = neighbors(&theorems, index);
            let adjacent = nearby
                .iter()
                .copied()
                .find(|&theorem| self.adjacent_units(theorem, index));
            let recorded = recorded_theorems(&self.units[index]);
            let theorem_sections = self.theorem_sections(nearby.iter().chain(recorded).copied());
            ProofNote {
                kind: ProofNoteKind::ProofWithoutResolvedTheorem,
                unit: index,
                ref_keys: self.proof_ref_keys([index]),
                adjacent,
                nearby_candidates: nearby,
                recorded_candidates: recorded.to_vec(),
                theorem_sections,
            }
        });

        let mut notes: Vec<_> = theorem_notes.chain(proof_notes).chain(conflicts).collect();
        notes.sort_unstable_by_key(|note| note.unit);
        notes
    }

    fn proof_conflict(
        &self,
        index: usize,
        units_by_id: &HashMap<&PermanentId, usize>,
    ) -> Option<ProofNote> {
        let proof = &self.units[index];
        let (label, target_id, nested) = match proof.proof_of.as_ref()? {
            ProofRelation::Reference { label, theorem_id } => (label, theorem_id, false),
            ProofRelation::NestedReference { label, unit_id, .. } => (label, unit_id, true),
            _ => return None,
        };
        let target = *units_by_id.get(target_id)?;
        let hints = proof.proof_hints()?;
        let adjacent = hints.adjacent_theorem?;
        if (target == adjacent && !nested)
            || !self.adjacent_units(adjacent, index)
            || self.units[adjacent].kind != UnitKind::Theorem
            || proof.is_damaged()
            || self.units[adjacent].is_damaged()
        {
            return None;
        }
        let mut ref_keys = self.proof_ref_keys([index]);
        if ref_keys.is_empty() {
            ref_keys.push(label.clone());
        }
        Some(ProofNote {
            kind: ProofNoteKind::Conflict,
            unit: index,
            ref_keys,
            adjacent: Some(adjacent),
            nearby_candidates: vec![adjacent],
            recorded_candidates: vec![target],
            theorem_sections: self.theorem_sections([adjacent, target]),
        })
    }

    fn proof_ref_keys(&self, proofs: impl IntoIterator<Item = usize>) -> Vec<String> {
        proofs
            .into_iter()
            .flat_map(|index| {
                let proof = &self.units[index];
                if let Some(hints) = proof.proof_hints() {
                    return hints.ref_keys;
                }
                match &proof.proof_of {
                    Some(ProofRelation::Unresolved { ref_keys, .. }) => ref_keys.clone(),
                    _ => Vec::new(),
                }
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn theorem_sections(
        &self,
        candidates: impl IntoIterator<Item = usize>,
    ) -> Vec<TheoremSectionEvidence> {
        candidates
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter_map(|unit| {
                let path = &self.units.get(unit)?.section_path;
                (!path.is_empty()).then(|| TheoremSectionEvidence {
                    unit,
                    section_path: path.clone(),
                })
            })
            .collect()
    }

    pub(crate) fn adjacent_units(&self, earlier: usize, later: usize) -> bool {
        later.checked_sub(1) == Some(earlier)
            && self.units[later]
                .proof_hints()
                .is_none_or(|hints| hints.adjacent_theorem == Some(earlier))
            && self.units[earlier]
                .spans
                .last()
                .zip(self.units[later].spans.first())
                .is_some_and(|(end, start)| end < start)
    }
}

fn resolved_theorem(relation: &ProofRelation) -> Option<&PermanentId> {
    match relation {
        ProofRelation::AdjacentImmediatelyAfter { theorem_id }
        | ProofRelation::Reference { theorem_id, .. }
        | ProofRelation::Decided { theorem_id, .. } => Some(theorem_id),
        ProofRelation::Unresolved { .. } | ProofRelation::NestedReference { .. } => None,
    }
}

fn recorded_theorems(unit: &Unit) -> &[usize] {
    match &unit.proof_of {
        Some(ProofRelation::Unresolved {
            candidate_theorems, ..
        }) => candidate_theorems,
        _ => &[],
    }
}

fn neighbors(candidates: &[usize], index: usize) -> Vec<usize> {
    let split = candidates.partition_point(|&candidate| candidate < index);
    candidates[split.saturating_sub(1)..(split + 1).min(candidates.len())].to_vec()
}
