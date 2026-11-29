use std::collections::{HashMap, HashSet};

use crate::validation::StaleOrigin;
use crate::{Change, ProofRelation, Resolution, Snapshot, UnitKind};

use super::ScannedProofRelation;

pub(super) fn reconcile_proofs(
    base: &Snapshot,
    target: &mut Snapshot,
    origins: &[StaleOrigin<'_>],
    evidence: &[Option<ScannedProofRelation>],
    damaged: &[bool],
    continuations: &[Option<usize>],
    changes: &[Change],
) {
    let mut adjacent_claims = HashSet::new();
    for (index, evidence) in evidence.iter().enumerate() {
        let Some(evidence) = evidence else { continue };
        let damaged_link = damaged[index]
            || match evidence {
                ScannedProofRelation::AdjacentImmediatelyAfter { theorem }
                | ScannedProofRelation::Reference { theorem, .. } => damaged[*theorem],
                ScannedProofRelation::NestedReference { unit, .. } => damaged[*unit],
                ScannedProofRelation::Unresolved { .. } => false,
            };
        let mut relation = if damaged_link {
            evidence.unresolved(&target.units[index])
        } else {
            evidence.materialize(target, index)
        };
        if let ProofRelation::AdjacentImmediatelyAfter { theorem_id } = &relation {
            if !adjacent_claims.insert(theorem_id.clone()) {
                relation = evidence.unresolved(&target.units[index]);
            }
        }
        target.units[index].proof_of = Some(relation);
    }

    let old_indices: HashMap<_, _> = origins
        .iter()
        .enumerate()
        .filter_map(|(index, origin)| origin.unit().id.as_ref().map(|id| (id, index)))
        .collect();
    let mut local_changes = vec![None; base.units.len()];
    let mut stale_changes = HashMap::new();
    for change in changes {
        for &index in &change.before {
            local_changes[index] = Some(change);
        }
        if let Resolution::PendingDamage { stale, .. }
        | Resolution::Unresolved {
            stale: Some(stale), ..
        }
        | Resolution::Recovered { stale, .. } = &change.resolution
        {
            stale_changes.extend(stale.iter().map(|record| (&record.id, change)));
        }
    }

    for (&origin, &current_proof) in origins.iter().zip(continuations) {
        let Some(proof) = current_proof else { continue };
        if origin.unit().kind != UnitKind::Proof {
            continue;
        }
        let decision = match &origin.unit().proof_of {
            Some(decision @ ProofRelation::Decided { .. }) => Some(decision),
            None | Some(ProofRelation::Unresolved { .. }) => {
                historic_decision(base, origin, origins)
            }
            _ => None,
        };
        let Some(decision @ ProofRelation::Decided { theorem_id, .. }) = decision else {
            continue;
        };

        let prior_theorem = old_indices.get(theorem_id).copied();
        if prior_theorem.and_then(|old| continuations[old]).is_some() {
            target.units[proof].proof_of = Some(decision.clone());
            continue;
        }

        let scanned = evidence[proof].as_ref();
        if matches!(scanned, Some(ScannedProofRelation::NestedReference { .. }))
            || matches!(
                target.units[proof].proof_of,
                Some(ProofRelation::Reference { .. })
            )
        {
            continue;
        }
        let (ref_keys, mut candidates) = scanned
            .map(|relation| relation.proof_evidence(&target.units[proof]))
            .unwrap_or_default();
        if let Some(old) = prior_theorem {
            let old = origins[old];
            let local = old.snapshot.version == base.version;
            let change = if local {
                local_changes[old.index]
            } else {
                stale_changes.get(theorem_id).copied()
            };
            candidates.extend(theorem_candidates(change, old.index, local, theorem_id));
        }
        candidates.sort_unstable();
        candidates.dedup();
        target.units[proof].proof_of = Some(ProofRelation::Unresolved {
            ref_keys,
            candidate_theorems: candidates,
        });
    }
}

fn historic_decision<'a>(
    base: &Snapshot,
    proof: StaleOrigin<'a>,
    origins: &[StaleOrigin<'a>],
) -> Option<&'a ProofRelation> {
    let id = proof.unit().id.as_ref()?;
    let mut decision = None;
    for theorem in origins.iter().filter(|origin| {
        origin.snapshot.version != base.version && origin.unit().kind == UnitKind::Theorem
    }) {
        if let Some(prior @ ProofRelation::Decided { theorem_id, .. }) = theorem
            .snapshot
            .unit_by_id(id)
            .and_then(|unit| unit.proof_of.as_ref())
        {
            if Some(theorem_id) == theorem.unit().id.as_ref() {
                if decision.is_some_and(|other| other != prior) {
                    return None;
                }
                decision = Some(prior);
            }
        }
    }
    decision
}

fn theorem_candidates(
    change: Option<&Change>,
    index: usize,
    local: bool,
    id: &crate::PermanentId,
) -> Vec<usize> {
    let Some(change) = change else {
        return Vec::new();
    };
    match &change.resolution {
        Resolution::Resolved { .. } | Resolution::Recovered { .. } => change.after.clone(),
        Resolution::Unresolved { candidates, .. }
        | Resolution::PendingDamage { candidates, .. } => candidates
            .iter()
            .filter(|candidate| {
                if local {
                    candidate.before.binary_search(&index).is_ok()
                } else {
                    candidate.stale_ids.binary_search(id).is_ok()
                }
            })
            .flat_map(|candidate| candidate.after.iter().copied())
            .collect(),
        Resolution::SupersededObservation => Vec::new(),
    }
}
