use std::collections::{BTreeMap, HashMap};

use crate::tex::{DAMAGE, FRAME, PROOF_HINTS};
use crate::{
    ByteRange, NestedBlock, ProofRelation, SectionEntry, Snapshot, SourceMap, SourceSpan, Unit,
};

use super::{ConfirmedMap, Fragment, NestedBlockRecord, ObservedUnit, ProofLink, UnitRecord};

impl ConfirmedMap {
    /// Import the current v2 units and the ID reservations from v2 history.
    pub fn import_v2(map: &SourceMap) -> Result<Self, String> {
        map.validate()?;
        if map.snapshot.units.iter().any(|unit| unit.id.is_none())
            || !map.validated_stale()?.is_empty()
        {
            return Err("v2 import requires assigned units and no pending IDs".into());
        }
        let confirmed = Self::from_v2_snapshots(
            &map.snapshot,
            map.history.iter().map(|entry| &entry.snapshot),
        );
        confirmed.validate()?;
        Ok(confirmed)
    }

    pub(super) fn from_v2_snapshots<'a>(
        current: &'a Snapshot,
        history: impl IntoIterator<Item = &'a Snapshot>,
    ) -> Self {
        let records = SnapshotRecords::new(current);
        let units: Vec<_> = current
            .units
            .iter()
            .filter_map(|unit| records.record(unit))
            .collect();
        let active: std::collections::HashSet<_> = units.iter().map(|unit| &unit.id).collect();
        let mut retired = std::collections::BTreeSet::new();
        let mut merged_into = BTreeMap::new();
        for snapshot in history.into_iter().chain(std::iter::once(current)) {
            retired.extend(
                snapshot
                    .units
                    .iter()
                    .filter_map(|unit| unit.id.as_ref())
                    .filter(|id| !active.contains(id))
                    .cloned(),
            );
            for link in &snapshot.merge_successors {
                retired.insert(link.retired.clone());
                merged_into.insert(link.retired.clone(), link.successor.clone());
            }
        }
        retired.extend(
            units
                .iter()
                .filter_map(|unit| unit.split_parent.as_ref())
                .filter(|id| !active.contains(id))
                .cloned(),
        );
        Self {
            path_prefix: current.path_prefix.clone(),
            units,
            retired,
            merged_into,
            ..Self::default()
        }
    }

    /// Derive the section tree from the confirmed order and heading metadata.
    /// Standalone TeX traversal markers are available in the current snapshot.
    pub fn section_tree(&self) -> Vec<SectionEntry> {
        self.matching_snapshot().section_tree()
    }

    // A private matching baseline. Traversal indices carry order and source names
    // only. The reconciler gets the exact unit text separately.
    pub(super) fn matching_snapshot(&self) -> Snapshot {
        let mut traversal = Vec::new();
        let units = self
            .units
            .iter()
            .map(|record| {
                let spans = record
                    .fragments
                    .iter()
                    .map(|fragment| {
                        let index = traversal.len();
                        traversal.push(SourceSpan {
                            source_path: fragment.source_path.clone(),
                            range: ByteRange { start: 0, end: 0 },
                        });
                        index
                    })
                    .collect();
                let proof_of = match &record.proof_of {
                    Some(ProofLink::Decided {
                        theorem_id,
                        decided_by,
                        rationale,
                    }) => Some(ProofRelation::Decided {
                        theorem_id: theorem_id.clone(),
                        decided_by: *decided_by,
                        rationale: rationale.clone(),
                    }),
                    _ => None,
                };
                Unit {
                    id: Some(record.id.clone()),
                    kind: record.kind,
                    spans,
                    content_hash: record.content_hash.clone(),
                    split_parent: record.split_parent.clone(),
                    proof_of,
                    nested_blocks: Vec::new(),
                    heading: record.heading.clone(),
                    section_path: Vec::new(),
                    annotations: record.annotations.clone(),
                }
            })
            .collect();
        Snapshot {
            version: "v3-baseline".into(),
            path_prefix: self.path_prefix.clone(),
            sources: Vec::new(),
            traversal,
            units,
            merge_successors: Vec::new(),
            appendix_markers: Vec::new(),
        }
    }
}

pub(super) struct SnapshotRecords<'a> {
    pub snapshot: &'a Snapshot,
    sources: HashMap<&'a str, &'a str>,
}

impl<'a> SnapshotRecords<'a> {
    pub fn new(snapshot: &'a Snapshot) -> Self {
        Self {
            snapshot,
            sources: snapshot
                .sources
                .iter()
                .map(|source| (source.path.as_str(), source.original_text.as_str()))
                .collect(),
        }
    }

    pub fn observed(&self, unit: &Unit) -> ObservedUnit {
        let fragments = unit
            .spans
            .iter()
            .map(|&position| {
                let span = &self.snapshot.traversal[position];
                Fragment {
                    source_path: span.source_path.clone(),
                    text: self.sources[span.source_path.as_str()][span.range.start..span.range.end]
                        .into(),
                }
            })
            .collect();
        ObservedUnit {
            kind: unit.kind,
            fragments,
        }
    }

    pub fn record(&self, unit: &Unit) -> Option<UnitRecord> {
        let id = unit.id.clone()?;
        let ObservedUnit { kind, fragments } = self.observed(unit);
        let (nested_blocks, proof_of) = self.observation_metadata(unit, &fragments);

        let mut annotations = unit.annotations.clone();
        for key in [PROOF_HINTS, DAMAGE, FRAME] {
            annotations.remove(key);
        }
        Some(UnitRecord {
            id,
            kind,
            fragments,
            content_hash: unit.content_hash.clone(),
            heading: unit.heading.clone(),
            frame: unit.frame(),
            nested_blocks,
            proof_of,
            annotations,
            split_parent: unit.split_parent.clone(),
        })
    }

    pub fn observation_metadata(
        &self,
        unit: &Unit,
        fragments: &[Fragment],
    ) -> (Vec<NestedBlockRecord>, Option<ProofLink>) {
        let mut offset = 0;
        let offsets: Vec<_> = fragments
            .iter()
            .map(|fragment| {
                let start = offset;
                offset += fragment.text.len();
                start
            })
            .collect();
        let mut nested_blocks = Vec::new();
        flatten_blocks(
            self.snapshot,
            unit,
            &offsets,
            &unit.nested_blocks,
            0,
            &mut nested_blocks,
        );
        (
            nested_blocks,
            unit.proof_of.as_ref().map(|link| self.proof(link)),
        )
    }

    fn proof(&self, relation: &ProofRelation) -> ProofLink {
        match relation.clone() {
            ProofRelation::AdjacentImmediatelyAfter { theorem_id } => {
                ProofLink::Adjacent { theorem_id }
            }
            ProofRelation::Reference { label, theorem_id } => {
                ProofLink::Reference { label, theorem_id }
            }
            ProofRelation::NestedReference {
                label,
                unit_id,
                block_path,
            } => ProofLink::NestedReference {
                label,
                unit_id,
                block_path,
            },
            ProofRelation::Decided {
                theorem_id,
                decided_by,
                rationale,
            } => ProofLink::Decided {
                theorem_id,
                decided_by,
                rationale,
            },
            ProofRelation::Unresolved {
                ref_keys,
                candidate_theorems,
            } => {
                let candidate_theorems = candidate_theorems
                    .into_iter()
                    .filter_map(|index| self.snapshot.units[index].id.clone())
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                ProofLink::Unresolved {
                    ref_keys,
                    candidate_theorems,
                }
            }
        }
    }
}

fn flatten_blocks(
    snapshot: &Snapshot,
    unit: &Unit,
    offsets: &[usize],
    blocks: &[NestedBlock],
    depth: usize,
    result: &mut Vec<NestedBlockRecord>,
) {
    for block in blocks {
        let ranges = block
            .fragments
            .iter()
            .map(|fragment| {
                let span = &snapshot.traversal[unit.spans[fragment.span_index]];
                let offset = offsets[fragment.span_index];
                ByteRange {
                    start: offset + (fragment.range.start - span.range.start),
                    end: offset + (fragment.range.end - span.range.start),
                }
            })
            .collect();
        result.push(NestedBlockRecord {
            depth,
            ranges,
            environment: block.environment.clone(),
            kind: block.kind,
            title: block.title.clone(),
            labels: block.labels.clone(),
            adjacent_proof: block.adjacent_proof,
        });
        flatten_blocks(snapshot, unit, offsets, &block.children, depth + 1, result);
    }
}
