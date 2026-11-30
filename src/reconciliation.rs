//! Reconcile scanner records with a version 2 source map.

mod damage;
mod matching;
mod proofs;
mod scan;
mod transport;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::iter::once;
use std::path::Path;

use crate::{
    Candidate, Change, ChangeKind, ChangeProcedure, HistoryEntry, MergeSuccessor, PermanentId,
    RecoveryKind, Resolution, ReviewStatus, Snapshot, SourceMap, StaleCandidate, StaleUnit, Unit,
    FORMAT_VERSION, INITIAL_VERSION,
};

use crate::tex::{is_scan_annotation, scan_tex_with_options, ScanOptions, ScanResult};
use crate::validation::StaleOrigin;

use self::matching::Correspondence;
use self::proofs::reconcile_proofs;
pub(crate) use scan::{prepare_tex, PreparedScan};
pub use scan::{ScannedProofRelation, ScannedSnapshot, ScannedSource, ScannedUnit};

/// Build a new source map and append the procedure to its history. The latest history
/// entry contains the exact base snapshot and its procedure to the returned snapshot.
/// Ambiguous target units have unassigned IDs and pending correspondence changes.
pub fn reconcile(previous: &SourceMap, scan: ScannedSnapshot) -> Result<SourceMap, String> {
    update(previous, scan::prepare(scan)?, false)
}

/// Reconcile a TeX scan, retaining its original labels and proof hints.
pub fn reconcile_tex(previous: &SourceMap, scan: ScanResult) -> Result<SourceMap, String> {
    update(previous, scan::prepare_tex(scan)?, false)
}

/// Scan and reconcile a TeX manuscript with a caller-specified source boundary.
pub fn reconcile_tex_with_options(
    previous: &SourceMap,
    root: impl AsRef<Path>,
    version: impl Into<String>,
    options: &ScanOptions,
) -> Result<SourceMap, String> {
    reconcile_tex(previous, scan_tex_with_options(root, version, options))
}

/// Build the first source map. The empty `initial` baseline records the origin of
/// all freshly assigned IDs, including units the first scan marked as damaged.
pub fn initialize(scan: ScannedSnapshot) -> Result<SourceMap, String> {
    initialize_prepared(scan::prepare(scan)?)
}

/// Build the first source map from a TeX scan and its proof evidence.
pub fn initialize_tex(scan: ScanResult) -> Result<SourceMap, String> {
    initialize_prepared(scan::prepare_tex(scan)?)
}

/// Scan and build the first TeX map with a caller-specified source boundary.
pub fn initialize_tex_with_options(
    root: impl AsRef<Path>,
    version: impl Into<String>,
    options: &ScanOptions,
) -> Result<SourceMap, String> {
    initialize_tex(scan_tex_with_options(root, version, options))
}

fn initialize_prepared(scan: scan::PreparedScan) -> Result<SourceMap, String> {
    let baseline = SourceMap {
        format_version: FORMAT_VERSION,
        history: Vec::new(),
        snapshot: Snapshot {
            version: INITIAL_VERSION.into(),
            path_prefix: scan.snapshot.path_prefix.clone(),
            sources: Vec::new(),
            traversal: Vec::new(),
            units: Vec::new(),
            merge_successors: Vec::new(),
            appendix_markers: Vec::new(),
        },
    };
    update(&baseline, scan, true)
}

fn update(
    previous: &SourceMap,
    scan: scan::PreparedScan,
    initial: bool,
) -> Result<SourceMap, String> {
    let prior_stale = previous.validated_stale()?;
    let previous = previous.with_path_prefix(&scan.snapshot.path_prefix)?;
    let stale = match &previous {
        Cow::Borrowed(_) => prior_stale,
        Cow::Owned(rebased) => rebased.validated_stale()?,
    };
    let previous = previous.as_ref();
    if snapshots(previous).any(|snapshot| snapshot.version == scan.snapshot.version) {
        return Err(format!(
            "duplicate snapshot version {:?}",
            scan.snapshot.version
        ));
    }

    let base = &previous.snapshot;
    let provisional: HashSet<_> = previous
        .history
        .last()
        .into_iter()
        .flat_map(|entry| &entry.procedure.changes)
        .filter(|change| {
            matches!(
                change.resolution,
                Resolution::PendingDamage { .. } | Resolution::Unresolved { stale: Some(_), .. }
            )
        })
        .flat_map(|change| change.after.iter().copied())
        .collect();
    let active = (0..base.units.len()).filter(|index| !provisional.contains(index));
    let origins = damage::order_origins(base, active, stale.into_values());

    let mut ids = IdAllocator::new(previous);
    let (target, procedure) = reconcile_prepared(
        Prior {
            base,
            origins,
            provisional,
            exact_texts: None,
            forced: &[],
        },
        scan,
        initial,
        || ids.allocate(),
    )?;
    let mut history = previous.history.clone();
    history.push(HistoryEntry {
        snapshot: base.clone(),
        procedure,
    });
    let result = SourceMap {
        format_version: FORMAT_VERSION,
        snapshot: target,
        history,
    };
    result.validate()?;
    Ok(result)
}

/// Use document order, source names, and exact unit text without prior coordinates.
pub(crate) fn reconcile_unit_records(
    base: &Snapshot,
    exact_texts: &[String],
    scan: PreparedScan,
    forced: &HashMap<PermanentId, usize>,
    allocate: impl FnMut() -> Result<PermanentId, String>,
) -> Result<(Snapshot, ChangeProcedure), String> {
    let origins = damage::order_origins(base, 0..base.units.len(), std::iter::empty());
    let forced: Vec<_> = origins
        .iter()
        .enumerate()
        .filter_map(|(index, origin)| Some((index, *forced.get(origin.unit().id.as_ref()?)?)))
        .collect();
    reconcile_prepared(
        Prior {
            base,
            origins,
            provisional: HashSet::new(),
            exact_texts: Some(exact_texts),
            forced: &forced,
        },
        scan,
        false,
        allocate,
    )
}

struct Prior<'a> {
    base: &'a Snapshot,
    origins: Vec<StaleOrigin<'a>>,
    provisional: HashSet<usize>,
    exact_texts: Option<&'a [String]>,
    forced: &'a [(usize, usize)],
}

fn reconcile_prepared(
    prior: Prior<'_>,
    scan: scan::PreparedScan,
    initial: bool,
    mut allocate: impl FnMut() -> Result<PermanentId, String>,
) -> Result<(Snapshot, ChangeProcedure), String> {
    let Prior {
        base,
        origins,
        provisional,
        exact_texts,
        forced,
    } = prior;
    let scan::PreparedScan {
        snapshot: mut target,
        evidence,
        damaged,
        regions,
        tex_scan,
    } = scan;
    let tex_damage = tex_scan
        .as_ref()
        .filter(|scan| !scan.is_clean())
        .map(|_| damaged.as_slice());
    let has_damage = tex_damage.is_some() || !regions.is_empty() || damaged.contains(&true);
    let mut prior_texts = HashMap::new();
    let mut prior_damage = HashMap::new();
    for origin in &origins {
        prior_texts
            .entry(origin.snapshot.version.as_str())
            .or_insert_with(|| match exact_texts {
                Some(texts) => matching::unit_texts(origin.snapshot, texts.iter().cloned()),
                None => matching::texts(origin.snapshot),
            });
        prior_damage
            .entry(origin.snapshot.version.as_str())
            .or_insert_with(|| {
                if exact_texts.is_some() {
                    vec![false; origin.snapshot.units.len()]
                } else {
                    damage::protected_units(origin.snapshot, &target, &regions, tex_damage)
                }
            });
    }
    let units: Vec<_> = origins.iter().map(|origin| origin.unit()).collect();
    let text: Vec<_> = origins
        .iter()
        .map(|origin| &prior_texts[origin.snapshot.version.as_str()][origin.index])
        .collect();
    let blocked: Vec<_> = origins
        .iter()
        .map(|origin| prior_damage[origin.snapshot.version.as_str()][origin.index])
        .chain(damaged.iter().map(|&damaged| damaged && !initial))
        .collect();
    let matches = matching::correspondences(
        &units,
        &text,
        &target,
        &blocked,
        matching::MatchingOptions {
            forced,
            exact_only: exact_texts.is_some() && has_damage,
            replay_in_order: exact_texts.is_some()
                && !has_damage
                && base.units.len() == target.units.len()
                && (0..base.units.len())
                    .all(|index| source_paths(base, index) == source_paths(&target, index)),
        },
    );

    let reordered = relative_moves(&matches, &origins, base);
    let mut continuations = vec![None; origins.len()];
    let mut changes: Vec<_> = provisional
        .into_iter()
        .map(|old| Change {
            before: vec![old],
            after: Vec::new(),
            resolution: Resolution::SupersededObservation,
            review_status: ReviewStatus::Pending,
            rationale: "The new scan replaces this unassigned observation.".into(),
        })
        .collect();
    for correspondence in matches {
        let change = match correspondence {
            Correspondence::OneToOne {
                old,
                new,
                rationale,
                section_hint,
            } => {
                let origin = origins[old];
                let prior = origin.unit();
                let moved = reordered[old]
                    || source_paths(origin.snapshot, origin.index) != source_paths(&target, new);
                let edited = prior.content_hash != target.units[new].content_hash;
                inherit(prior, &mut target.units[new]);
                continuations[old] = Some(new);
                let (kind, reason) = match (moved, edited) {
                    (false, false) if origin.snapshot.version == base.version => {
                        if !section_hint {
                            continue;
                        }
                        (ChangeKind::Retain, "The matched unit's source bytes are unchanged.")
                    }
                    (false, false) => (
                        ChangeKind::Edit,
                        "The ID is restored from its last clean snapshot.",
                    ),
                    (false, true) => (ChangeKind::Edit, "Source bytes changed."),
                    (true, false) => (ChangeKind::Move, "Source paths or relative order changed."),
                    (true, true) => (
                        ChangeKind::MoveAndEdit,
                        "Source bytes and source paths or relative order changed.",
                    ),
                };
                resolved(
                    kind,
                    &[origin],
                    base,
                    vec![new],
                    format!("{rationale} {reason}"),
                )
            }
            Correspondence::Split {
                old,
                children,
                inheritor,
                rationale,
            } => {
                let prior = origins[old].unit();
                inherit(prior, &mut target.units[inheritor]);
                for &child in &children {
                    if child != inheritor {
                        target.units[child].id = Some(allocate()?);
                        target.units[child].split_parent = prior.id.clone();
                    }
                }
                resolved(
                    ChangeKind::Split, &[origins[old]], base, children,
                    format!("{rationale} Target unit {inheritor} has the largest supported share and retains the ID."),
                )
            }
            Correspondence::Merge {
                parents,
                new,
                survivor,
                rationale,
            } => {
                let prior = origins[survivor].unit();
                inherit(prior, &mut target.units[new]);
                let successor = target.units[new]
                    .id
                    .as_ref()
                    .expect("merge survivor has an ID");
                for &parent in &parents {
                    if parent != survivor {
                        target.merge_successors.push(MergeSuccessor {
                            retired: origins[parent]
                                .unit()
                                .id
                                .clone()
                                .expect("merge parent has an ID"),
                            successor: successor.clone(),
                        });
                    }
                }
                resolved(
                    ChangeKind::Merge,
                    &parents
                        .iter()
                        .map(|&index| origins[index])
                        .collect::<Vec<_>>(),
                    base,
                    vec![new],
                    format!(
                        "{rationale} ID {} survives with the largest supported share.",
                        successor.as_str()
                    ),
                )
            }
            Correspondence::Insert(new) => {
                target.units[new].id = Some(allocate()?);
                resolved(
                    ChangeKind::Insert,
                    &[],
                    base,
                    vec![new],
                    "No plausible prior correspondence.".into(),
                )
            }
            Correspondence::Delete(old)
                if origins[old].snapshot.version != base.version
                    && has_damage =>
            {
                unresolved(
                    base,
                    &origins,
                    vec![old],
                    Vec::new(),
                    Vec::new(),
                    "The pending identity has no current candidate. Wait for a clean scan before retiring it.".into(),
                    true,
                )
            }
            Correspondence::Delete(old) => resolved(
                ChangeKind::Delete,
                &[origins[old]],
                base,
                Vec::new(),
                "No plausible current correspondence.".into(),
            ),
            Correspondence::Unresolved {
                before,
                after,
                candidates,
                rationale,
                damaged,
            } => unresolved(
                base, &origins, before, after, candidates, rationale, damaged,
            ),
        };
        changes.push(change);
    }
    changes.sort_by_key(|change| {
        (
            change.after.first().copied(),
            change.before.first().copied(),
        )
    });
    target
        .merge_successors
        .sort_by(|a, b| a.retired.cmp(&b.retired));
    reconcile_proofs(
        base,
        &mut target,
        &origins,
        &evidence,
        &damaged,
        &continuations,
        &changes,
    );
    target.rebuild_section_paths();
    scan::rebuild_range_index(&mut target);

    let procedure = ChangeProcedure {
        format_version: FORMAT_VERSION,
        base_version: base.version.clone(),
        target_version: target.version.clone(),
        changes,
        proof_notes: target.proof_notes(),
        damaged_regions: regions,
        tex_scan,
    };
    Ok((target, procedure))
}

fn snapshots(map: &SourceMap) -> impl Iterator<Item = &Snapshot> {
    map.history
        .iter()
        .map(|entry| &entry.snapshot)
        .chain(once(&map.snapshot))
}

fn resolved(
    kind: ChangeKind,
    origins: &[StaleOrigin<'_>],
    base: &Snapshot,
    after: Vec<usize>,
    rationale: String,
) -> Change {
    let mut before = Vec::new();
    let mut stale = Vec::new();
    for origin in origins {
        if origin.snapshot.version == base.version {
            before.push(origin.index);
        } else {
            stale.push(origin.record());
        }
    }
    let resolution = if stale.is_empty() {
        Resolution::Resolved { kind }
    } else {
        let kind = match kind {
            ChangeKind::Retain | ChangeKind::Move | ChangeKind::Edit | ChangeKind::MoveAndEdit => {
                RecoveryKind::Restore
            }
            ChangeKind::Split => RecoveryKind::Split,
            ChangeKind::Merge => RecoveryKind::Merge,
            ChangeKind::Delete => RecoveryKind::Delete,
            ChangeKind::Insert => unreachable!("an insertion has no prior identity"),
        };
        Resolution::Recovered { stale, kind }
    };
    Change {
        before,
        after,
        resolution,
        review_status: ReviewStatus::Pending,
        rationale,
    }
}

fn unresolved(
    base: &Snapshot,
    origins: &[StaleOrigin<'_>],
    before: Vec<usize>,
    after: Vec<usize>,
    candidates: Vec<Candidate>,
    rationale: String,
    damaged: bool,
) -> Change {
    let local =
        |old: usize| (origins[old].snapshot.version == base.version).then_some(origins[old].index);
    let stale: Vec<StaleUnit> = before
        .iter()
        .map(|&old| origins[old])
        .filter(|origin| origin.unit().id.is_some())
        .map(StaleOrigin::record)
        .collect();
    let candidates = candidates
        .into_iter()
        .map(|candidate| {
            let mut stale_ids: Vec<_> = candidate
                .before
                .iter()
                .filter_map(|&index| {
                    let origin = origins[index];
                    (origin.snapshot.version != base.version).then(|| origin.record().id)
                })
                .collect();
            stale_ids.sort_unstable();
            StaleCandidate {
                before: candidate.before.into_iter().filter_map(local).collect(),
                stale_ids,
                after: candidate.after,
                rationale: candidate.rationale,
            }
        })
        .collect();
    let resolution = if damaged {
        Resolution::PendingDamage { stale, candidates }
    } else {
        Resolution::Unresolved {
            stale: (!stale.is_empty()).then_some(stale),
            candidates,
        }
    };
    Change {
        before: before.into_iter().filter_map(local).collect(),
        after,
        resolution,
        review_status: ReviewStatus::Pending,
        rationale,
    }
}

fn inherit(prior: &Unit, current: &mut Unit) {
    current.id.clone_from(&prior.id);
    current.split_parent.clone_from(&prior.split_parent);
    for (key, value) in &prior.annotations {
        if !is_scan_annotation(key) {
            current
                .annotations
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
    }
}

fn source_paths(snapshot: &Snapshot, unit: usize) -> Vec<&str> {
    let mut paths: Vec<_> = snapshot.units[unit]
        .spans
        .iter()
        .map(|&position| snapshot.traversal[position].source_path.as_str())
        .collect();
    paths.dedup();
    paths
}

// Mark each unit involved in a relative order inversion among confirmed one-to-one pairs.
// An insertion, deletion, or paragraph length change alone cannot create an inversion.
fn relative_moves(
    matches: &[Correspondence],
    origins: &[StaleOrigin<'_>],
    base: &Snapshot,
) -> Vec<bool> {
    let mut pairs: Vec<_> = matches
        .iter()
        .filter_map(|item| match item {
            Correspondence::OneToOne { old, new, .. }
                if origins[*old].snapshot.version == base.version =>
            {
                Some((*old, *new))
            }
            _ => None,
        })
        .collect();
    pairs.sort_unstable();
    let mut moved = vec![false; origins.len()];
    let mut max = 0;
    for &(old, new) in &pairs {
        moved[old] = new < max;
        max = max.max(new);
    }
    let mut min = usize::MAX;
    for &(old, new) in pairs.iter().rev() {
        moved[old] |= new > min;
        min = min.min(new);
    }
    moved
}

struct IdAllocator<'a> {
    used: HashSet<&'a PermanentId>,
    next: u64,
}

impl<'a> IdAllocator<'a> {
    fn new(previous: &'a SourceMap) -> Self {
        let mut used = HashSet::new();
        for snapshot in snapshots(previous) {
            for unit in &snapshot.units {
                used.extend(unit.id.as_ref());
                used.extend(unit.split_parent.as_ref());
            }
            for link in &snapshot.merge_successors {
                used.extend([&link.retired, &link.successor]);
            }
        }
        Self { used, next: 1 }
    }

    fn allocate(&mut self) -> Result<PermanentId, String> {
        while self.next < 1 << 48 {
            let id = PermanentId::new(format!("p-{:012x}", self.next))
                .expect("a counter under 2^48 has at most 12 hex digits");
            self.next += 1;
            if !self.used.contains(&id) {
                return Ok(id);
            }
        }
        Err("permanent ID space exhausted".into())
    }
}
