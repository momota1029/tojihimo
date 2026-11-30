use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::tex::{ScanDiagnostics, ScanResult};
use crate::{
    ByteRange, ContentHash, NestedBlockKind, PermanentId, ProofRelation, RangeIndexEntry, Snapshot,
    Source, SourceSpan, Unit, UnitKind,
};

/// Scanner output in document order, before reconciliation assigns identities.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedSnapshot {
    pub version: String,
    pub sources: Vec<ScannedSource>,
    pub traversal: Vec<SourceSpan>,
    pub units: Vec<ScannedUnit>,
    /// Physical ranges the scanner could not parse reliably.
    pub damaged_regions: Vec<SourceSpan>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedSource {
    pub path: String,
    pub original_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScannedUnit {
    pub kind: UnitKind,
    /// Indices into the traversal, in document order.
    pub spans: Vec<usize>,
    pub proof_of: Option<ScannedProofRelation>,
    pub damaged: bool,
}

/// Evidence from the current scan. Theorem references are indices into the scan's units.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScannedProofRelation {
    AdjacentImmediatelyAfter {
        theorem: usize,
    },
    Reference {
        label: String,
        theorem: usize,
    },
    NestedReference {
        label: String,
        unit: usize,
        block_path: Vec<usize>,
    },
    Unresolved {
        ref_keys: Vec<String>,
        candidate_theorems: Vec<usize>,
    },
}

impl ScannedProofRelation {
    fn evidence(&self) -> (Vec<String>, Vec<usize>) {
        match self {
            Self::AdjacentImmediatelyAfter { theorem } => (Vec::new(), vec![*theorem]),
            Self::Reference { label, theorem } => (vec![label.clone()], vec![*theorem]),
            Self::NestedReference { label, unit, .. } => (vec![label.clone()], vec![*unit]),
            Self::Unresolved {
                ref_keys,
                candidate_theorems,
            } => (ref_keys.clone(), candidate_theorems.clone()),
        }
    }

    pub(super) fn proof_evidence(&self, proof: &Unit) -> (Vec<String>, Vec<usize>) {
        let (ref_keys, mut candidates) = self.evidence();
        let Some(hints) = proof.proof_hints() else {
            return (ref_keys, candidates);
        };
        if let Some(adjacent) = hints
            .adjacent_theorem
            .filter(|_| matches!(self, Self::Reference { .. } | Self::NestedReference { .. }))
        {
            if let Err(position) = candidates.binary_search(&adjacent) {
                candidates.insert(position, adjacent);
            }
        }
        (hints.ref_keys, candidates)
    }

    pub(crate) fn unresolved(&self, proof: &Unit) -> ProofRelation {
        let (ref_keys, candidate_theorems) = self.proof_evidence(proof);
        ProofRelation::Unresolved {
            ref_keys,
            candidate_theorems,
        }
    }

    pub(super) fn materialize(&self, snapshot: &Snapshot, proof: usize) -> ProofRelation {
        match self {
            Self::AdjacentImmediatelyAfter { theorem } => {
                if let Some(theorem_id) = &snapshot.units[*theorem].id {
                    return ProofRelation::AdjacentImmediatelyAfter {
                        theorem_id: theorem_id.clone(),
                    };
                }
            }
            Self::Reference { label, theorem } => {
                if let Some(theorem_id) = &snapshot.units[*theorem].id {
                    return ProofRelation::Reference {
                        label: label.clone(),
                        theorem_id: theorem_id.clone(),
                    };
                }
            }
            Self::NestedReference {
                label,
                unit,
                block_path,
            } => {
                if let Some(unit_id) = &snapshot.units[*unit].id {
                    return ProofRelation::NestedReference {
                        label: label.clone(),
                        unit_id: unit_id.clone(),
                        block_path: block_path.clone(),
                    };
                }
            }
            Self::Unresolved { .. } => {}
        }
        self.unresolved(&snapshot.units[proof])
    }
}

pub(crate) struct PreparedScan {
    pub snapshot: Snapshot,
    pub evidence: Vec<Option<ScannedProofRelation>>,
    pub damaged: Vec<bool>,
    pub regions: Vec<SourceSpan>,
    pub tex_scan: Option<crate::tex::ScanDiagnostics>,
}

pub(crate) fn prepare_tex(scan: ScanResult) -> Result<PreparedScan, String> {
    if let Some(diagnostic) = scan
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.kind == crate::tex::DiagnosticKind::InvalidBase)
    {
        return Err(diagnostic.to_string());
    }
    let evidence = scan.proof_relations();
    let ScanResult {
        mut snapshot,
        diagnostics,
        damaged_regions,
        ..
    } = scan;
    if !snapshot.merge_successors.is_empty()
        || snapshot
            .units
            .iter()
            .any(|unit| unit.id.is_some() || unit.split_parent.is_some())
    {
        return Err("a TeX scan must have unassigned identities".into());
    }
    snapshot
        .validate()
        .map_err(|error| format!("invalid TeX scan: {error}"))?;
    validate_evidence(&snapshot, &evidence)?;
    let tex_scan = ScanDiagnostics {
        diagnostics,
        damaged_regions,
    };
    let damaged = tex_scan.damage_flags(&snapshot)?;
    let regions: Vec<_> = tex_scan.fragments().cloned().collect();
    let sources = snapshot
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.original_text.as_str()))
        .collect();
    validate_region_ranges(&sources, &regions)?;
    for unit in &mut snapshot.units {
        unit.proof_of = None;
    }
    Ok(PreparedScan {
        snapshot,
        evidence,
        damaged,
        regions,
        tex_scan: Some(tex_scan),
    })
}

pub(super) fn prepare(scan: ScannedSnapshot) -> Result<PreparedScan, String> {
    let sources: HashMap<_, _> = scan
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.original_text.as_str()))
        .collect();
    validate_region_ranges(&sources, &scan.damaged_regions)?;
    let mut units = Vec::with_capacity(scan.units.len());
    let mut evidence = Vec::with_capacity(scan.units.len());
    let mut damaged = Vec::with_capacity(scan.units.len());
    for (index, unit) in scan.units.into_iter().enumerate() {
        let fragments = unit
            .spans
            .iter()
            .map(|&position| {
                let span = scan.traversal.get(position).ok_or_else(|| {
                    format!("scan units[{index}] references missing traversal[{position}]")
                })?;
                sources
                    .get(span.source_path.as_str())
                    .and_then(|source| source.get(span.range.start..span.range.end))
                    .ok_or_else(|| {
                        format!(
                            "scan traversal[{position}] has an invalid source path or byte range"
                        )
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        damaged.push(
            unit.damaged
                || unit.spans.iter().any(|&index| {
                    let span = &scan.traversal[index];
                    scan.damaged_regions
                        .iter()
                        .any(|region| region.intersects(span))
                }),
        );
        units.push(Unit {
            kind: unit.kind,
            id: None,
            spans: unit.spans,
            content_hash: ContentHash::of_fragments(fragments),
            split_parent: None,
            proof_of: None,
            annotations: BTreeMap::new(),
            nested_blocks: Vec::new(),
            heading: None,
            section_path: Vec::new(),
        });
        evidence.push(unit.proof_of);
    }

    let mut snapshot = Snapshot {
        version: scan.version,
        path_prefix: String::new(),
        sources: scan
            .sources
            .into_iter()
            .map(|source| Source {
                path: source.path,
                original_text: source.original_text,
                range_index: Vec::new(),
            })
            .collect(),
        traversal: scan.traversal,
        units,
        merge_successors: Vec::new(),
        appendix_markers: Vec::new(),
    };
    rebuild_range_index(&mut snapshot);
    snapshot
        .validate()
        .map_err(|error| format!("invalid scan: {error}"))?;
    validate_evidence(&snapshot, &evidence)?;
    Ok(PreparedScan {
        snapshot,
        evidence,
        damaged,
        regions: scan.damaged_regions,
        tex_scan: None,
    })
}

fn validate_region_ranges(
    sources: &HashMap<&str, &str>,
    regions: &[SourceSpan],
) -> Result<(), String> {
    for region in regions {
        if sources
            .get(region.source_path.as_str())
            .and_then(|source| source.get(region.range.start..region.range.end))
            .is_none()
        {
            return Err(format!(
                "invalid damaged region in {:?}",
                region.source_path
            ));
        }
    }
    Ok(())
}

fn validate_evidence(
    snapshot: &Snapshot,
    evidence: &[Option<ScannedProofRelation>],
) -> Result<(), String> {
    for (index, relation) in evidence.iter().enumerate() {
        let Some(relation) = relation else { continue };
        let (keys, theorems) = relation.evidence();
        if snapshot.units[index].kind != UnitKind::Proof
            || keys.iter().any(|key| key.trim().is_empty())
            || theorems.windows(2).any(|pair| pair[0] >= pair[1])
            || theorems.iter().any(|&theorem| {
                snapshot
                    .units
                    .get(theorem)
                    .is_none_or(|unit| unit.kind != UnitKind::Theorem && !unit.has_nested_theorem())
            })
            || matches!(relation, ScannedProofRelation::AdjacentImmediatelyAfter { theorem }
                if snapshot.units[*theorem].kind != UnitKind::Theorem
                    || !snapshot.adjacent_units(*theorem, index))
            || matches!(relation, ScannedProofRelation::Reference { theorem, .. }
                if snapshot.units[*theorem].kind != UnitKind::Theorem)
            || matches!(relation, ScannedProofRelation::NestedReference { label, unit, block_path }
            if snapshot.units[*unit].nested_block(block_path).is_none_or(|block| {
                block.kind != NestedBlockKind::Theorem || !block.labels.contains(label)
            }))
        {
            return Err(format!("invalid scan proof evidence for units[{index}]"));
        }
    }
    Ok(())
}

pub(super) fn rebuild_range_index(snapshot: &mut Snapshot) {
    let mut ranges = HashMap::<&str, BTreeMap<&ByteRange, BTreeSet<&PermanentId>>>::new();
    for unit in &snapshot.units {
        for &index in &unit.spans {
            let span = &snapshot.traversal[index];
            ranges
                .entry(&span.source_path)
                .or_default()
                .entry(&span.range)
                .or_default()
                .extend(unit.id.as_ref());
        }
    }
    for source in &mut snapshot.sources {
        source.range_index = ranges
            .remove(source.path.as_str())
            .unwrap_or_default()
            .into_iter()
            .map(|(range, ids)| RangeIndexEntry {
                range: range.clone(),
                ids: ids.into_iter().cloned().collect(),
            })
            .collect();
    }
}
