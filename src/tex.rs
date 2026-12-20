//! Read-only structural scanning for literal LaTeX and standalone Yumark manuscripts.

mod input;
mod parser;
mod preview;
mod yumark;
pub(crate) use yumark::heading as yumark_heading;

pub use preview::{
    preview_tex, preview_tex_with_options, CardPreview, PreviewCard, PreviewSection,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::reconciliation::ScannedProofRelation;
use crate::{
    ByteRange, ContentHash, Heading, NestedBlock, NestedBlockKind, NestedFragment, RangeIndexEntry,
    Snapshot, SourceSpan, Unit, UnitKind,
};
use serde::{Deserialize, Serialize};

use self::input::{Input, Token};

pub(crate) const PROOF_HINTS: &str = "tojihimo.tex.proof_hints";
const THEOREM_LABELS: &str = "tojihimo.tex.theorem_labels";
const FIGURE_LABELS: &str = "tojihimo.tex.figure_labels";
pub(crate) const FRAME: &str = "tojihimo.tex.frame";
pub(crate) const DAMAGE: &str = "tojihimo.tex.damage";

/// Literal metadata for a Beamer frame.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    /// Exact contents of the overlay, excluding the angle brackets.
    pub overlay: Option<String>,
    /// Exact contents of the options, excluding the square brackets.
    pub options: Option<String>,
    /// Exact contents of the title and subtitle groups.
    pub title: Option<String>,
    pub subtitle: Option<String>,
    /// Literal labels owned by the frame itself.
    pub labels: Vec<String>,
}

/// Syntactic evidence from a proof occurrence in a scanned snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProofHints {
    /// Literal keys, in the order in which they occur in the optional argument.
    pub ref_keys: Vec<String>,
    /// Index of the theorem immediately before the proof, across trivia only.
    pub adjacent_theorem: Option<usize>,
}

#[derive(Serialize, Deserialize)]
struct ProofHintRecord {
    #[serde(flatten)]
    hints: ProofHints,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lists: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    unparsed_reference: bool,
}

impl Unit {
    /// Return the recorded metadata of a scanned Beamer frame.
    pub fn frame(&self) -> Option<Frame> {
        serde_json::from_value(self.annotations.get(FRAME)?.clone()).ok()
    }

    pub(crate) fn frame_labels(&self) -> impl Iterator<Item = &str> {
        literal_labels(
            self.annotations
                .get(FRAME)
                .and_then(|frame| frame.get("labels")),
        )
    }

    /// Return the recorded TeX hints for this proof occurrence, if available.
    pub fn proof_hints(&self) -> Option<ProofHints> {
        serde_json::from_value(self.annotations.get(PROOF_HINTS)?.clone()).ok()
    }

    /// Report whether the scanner recovered from damaged TeX overlapping this unit.
    pub fn is_damaged(&self) -> bool {
        self.annotations.contains_key(DAMAGE)
    }

    /// Return indices into the damaged regions of the scan or incoming procedure.
    pub fn damage(&self) -> Option<UnitDamage> {
        serde_json::from_value(self.annotations.get(DAMAGE)?.clone()).ok()
    }

    /// Return the literal TeX labels declared within this scanned theorem.
    pub fn theorem_labels(&self) -> impl Iterator<Item = &str> {
        self.tex_labels(THEOREM_LABELS)
    }

    /// Return the literal TeX labels declared within this scanned figure.
    pub fn figure_labels(&self) -> impl Iterator<Item = &str> {
        self.tex_labels(FIGURE_LABELS)
    }

    fn tex_labels(&self, annotation: &str) -> impl Iterator<Item = &str> {
        literal_labels(self.annotations.get(annotation))
    }
}

fn literal_labels(value: Option<&serde_json::Value>) -> impl Iterator<Item = &str> {
    value
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
}

/// TeX and its recoverable scan diagnostics for a particular source version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanResult {
    pub snapshot: Snapshot,
    pub diagnostics: Vec<TexDiagnostic>,
    pub damaged_regions: Vec<DamagedRegion>,
    pub clean: bool,
}

impl ScanResult {
    /// Whether the root was skipped as generated latexdiff output.
    pub fn is_skipped(&self) -> bool {
        self.snapshot.sources.is_empty()
            && self
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.kind == DiagnosticKind::SkippedLatexdiff)
    }

    /// Resolve proof-title references or immediate adjacency by unit index.
    /// The returned vector has one entry per unit in the snapshot.
    pub fn proof_relations(&self) -> Vec<Option<ScannedProofRelation>> {
        let mut labels = BTreeMap::<&str, Vec<(usize, Vec<usize>)>>::new();
        for (index, unit) in self.snapshot.units.iter().enumerate() {
            unit.visit_labels(|key, kind, path| {
                if kind == UnitKind::Theorem {
                    labels.entry(key).or_default().push((index, path.to_vec()));
                }
            });
        }

        self.snapshot
            .units
            .iter()
            .enumerate()
            .map(|(index, unit)| {
                if unit.kind != UnitKind::Proof {
                    return None;
                }
                let ProofHintRecord {
                    hints,
                    lists,
                    unparsed_reference,
                } = serde_json::from_value(unit.annotations.get(PROOF_HINTS)?.clone()).ok()?;
                let adjacent = hints.adjacent_theorem.filter(|&theorem| {
                    index.checked_sub(1) == Some(theorem)
                        && self.snapshot.units[theorem].kind == UnitKind::Theorem
                });
                if hints.ref_keys.is_empty() && !unparsed_reference && !unit.is_damaged() {
                    if let Some(theorem) =
                        adjacent.filter(|&theorem| !self.snapshot.units[theorem].is_damaged())
                    {
                        return Some(ScannedProofRelation::AdjacentImmediatelyAfter { theorem });
                    }
                }
                let ambiguous_list = lists.iter().any(|keys| {
                    let mut matches = keys.iter().filter(|key| labels.contains_key(key.as_str()));
                    matches
                        .next()
                        .is_some_and(|first| matches.any(|key| key != first))
                });
                let mut first_match = None;
                let mut duplicate_label = false;
                let mut candidates = BTreeSet::new();
                for key in &hints.ref_keys {
                    if let Some(occurrences) = labels.get(key.as_str()) {
                        first_match.get_or_insert(key);
                        duplicate_label |= occurrences.len() > 1;
                        candidates.extend(occurrences);
                    }
                }

                if let (Some(label), Some((theorem, path)), false) = (
                    first_match,
                    candidates.first().filter(|_| candidates.len() == 1),
                    duplicate_label || ambiguous_list || unparsed_reference,
                ) {
                    if !unit.is_damaged() && !self.snapshot.units[*theorem].is_damaged() {
                        return Some(if path.is_empty() {
                            ScannedProofRelation::Reference {
                                label: label.clone(),
                                theorem: *theorem,
                            }
                        } else {
                            ScannedProofRelation::NestedReference {
                                label: label.clone(),
                                unit: *theorem,
                                block_path: path.clone(),
                            }
                        });
                    }
                }
                Some(ScannedProofRelation::Unresolved {
                    ref_keys: hints.ref_keys,
                    candidate_theorems: candidates
                        .into_iter()
                        .map(|(unit, _)| *unit)
                        .chain(adjacent)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                })
            })
            .collect()
    }
}

/// The ordered source fragments over which a recovery took effect.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamagedRegion {
    pub fragments: Vec<SourceSpan>,
    /// Index into the scan result's diagnostics.
    pub diagnostic: usize,
}

/// TeX scan evidence retained by the change procedure for the target snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScanDiagnostics {
    pub diagnostics: Vec<TexDiagnostic>,
    pub damaged_regions: Vec<DamagedRegion>,
}

impl ScanDiagnostics {
    pub fn is_clean(&self) -> bool {
        diagnostics_are_clean(&self.diagnostics)
    }

    pub(crate) fn fragments(&self) -> impl Iterator<Item = &SourceSpan> {
        self.damaged_regions
            .iter()
            .flat_map(|region| &region.fragments)
    }

    pub(crate) fn damage_flags(&self, snapshot: &Snapshot) -> Result<Vec<bool>, String> {
        for region in &self.damaged_regions {
            if region.diagnostic >= self.diagnostics.len() {
                return Err("TeX damaged region references a missing diagnostic".into());
            }
        }
        snapshot
            .units
            .iter()
            .enumerate()
            .map(|(index, unit)| {
                if !unit.is_damaged() {
                    return Ok(false);
                }
                let valid = unit.damage().is_some_and(|damage| {
                    !damage.region_indices.is_empty()
                        && damage.region_indices.iter().all(|&region| {
                            self.damaged_regions.get(region).is_some_and(|region| {
                                region.fragments.is_empty()
                                    || unit.spans.iter().any(|&span| {
                                        region.fragments.iter().any(|fragment| {
                                            fragment.intersects(&snapshot.traversal[span])
                                        })
                                    })
                            })
                        })
                });
                if valid {
                    Ok(true)
                } else {
                    Err(format!("invalid TeX damage annotation for units[{index}]"))
                }
            })
            .collect()
    }
}

pub(crate) fn is_scan_annotation(key: &str) -> bool {
    matches!(
        key,
        PROOF_HINTS | THEOREM_LABELS | FIGURE_LABELS | FRAME | DAMAGE | yumark::DISPLAY
    )
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitDamage {
    pub region_indices: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

fn diagnostics_are_clean(diagnostics: &[TexDiagnostic]) -> bool {
    diagnostics
        .iter()
        .all(|diagnostic| diagnostic.severity == Severity::Info)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticKind {
    Io,
    InvalidUtf8,
    InvalidInput,
    InvalidBase,
    InputCycle,
    Incomplete,
    Unsupported,
    SkippedLatexdiff,
    Limit,
}

/// A scan diagnostic. An empty range at byte zero represents an unreadable root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TexDiagnostic {
    pub severity: Severity,
    pub kind: DiagnosticKind,
    pub path: PathBuf,
    pub range: ByteRange,
    pub message: String,
}

impl TexDiagnostic {
    fn at(path: &Path, kind: DiagnosticKind, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            kind,
            path: path.into(),
            range: ByteRange { start: 0, end: 0 },
            message: message.into(),
        }
    }
}

impl fmt::Display for TexDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}-{}: {}",
            self.path.display(),
            self.range.start,
            self.range.end,
            self.message
        )
    }
}

impl std::error::Error for TexDiagnostic {}

/// Options shared by TeX scanning and operations that scan a manuscript.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanOptions {
    /// Directory containing all permitted sources, including the root manuscript.
    /// With no base, sources are restricted to the root directory and `..` is rejected.
    pub base: Option<PathBuf>,
}

/// Read a root manuscript and recover units from literal TeX or a standalone `.yu` file.
///
/// The root's directory is the working directory for literal input paths.
/// See the README for the supported subset and recovery boundaries.
pub fn scan_tex(root: impl AsRef<Path>, version: impl Into<String>) -> ScanResult {
    scan_tex_with_options(root, version, &ScanOptions::default())
}

/// Scan with a caller-specified source boundary. Literal paths are still resolved
/// from the root manuscript's directory, and stored paths are relative to the base.
pub fn scan_tex_with_options(
    root: impl AsRef<Path>,
    version: impl Into<String>,
    options: &ScanOptions,
) -> ScanResult {
    let root = root.as_ref();
    let mut version = version.into();
    let mut initial = Vec::new();
    if version.is_empty() {
        initial.push(TexDiagnostic::at(
            root,
            DiagnosticKind::InvalidInput,
            "snapshot version must not be empty",
        ));
        version = "scan".into();
    }
    let mut path_prefix = String::new();
    match Input::new(root, options).and_then(|mut input| {
        path_prefix.clone_from(&input.path_prefix);
        input.open_root(root)?;
        Ok(input)
    }) {
        Ok(input) => {
            let (input, units, markers, issues) = if root.extension().is_some_and(|ext| ext == "yu")
            {
                yumark::parse(input)
            } else {
                parser::parse(input)
            };
            assemble(input, version, units, markers, issues, initial)
        }
        Err(diagnostic) => {
            initial.push(diagnostic);
            let clean = diagnostics_are_clean(&initial);
            ScanResult {
                snapshot: Snapshot {
                    version,
                    path_prefix,
                    sources: Vec::new(),
                    traversal: Vec::new(),
                    units: Vec::new(),
                    merge_successors: Vec::new(),
                    appendix_markers: Vec::new(),
                },
                diagnostics: initial,
                damaged_regions: Vec::new(),
                clean,
            }
        }
    }
}

struct Issue {
    diagnostic: TexDiagnostic,
    tokens: Range<usize>,
}

struct ScannedUnit {
    kind: UnitKind,
    tokens: Range<usize>,
    annotations: BTreeMap<String, serde_json::Value>,
    nested_blocks: Vec<ScannedNestedBlock>,
    heading: Option<Heading>,
}

struct ScannedNestedBlock {
    environment: String,
    kind: NestedBlockKind,
    title: Option<String>,
    labels: Vec<String>,
    tokens: Range<usize>,
    children: Vec<ScannedNestedBlock>,
    adjacent_proof: Option<usize>,
}

fn assemble(
    input: Input,
    version: String,
    units: Vec<ScannedUnit>,
    markers: Vec<usize>,
    issues: Vec<Issue>,
    mut diagnostics: Vec<TexDiagnostic>,
) -> ScanResult {
    let mut sources = input.sources;
    let mut traversal = Vec::new();
    let mut markers = markers.into_iter().peekable();
    let mut appendix_markers = Vec::new();
    let mut append_untracked = |mut range: Range<usize>, traversal: &mut Vec<SourceSpan>| {
        let extend = |range, traversal: &mut Vec<SourceSpan>| {
            traversal.extend(fragments(&input.tokens[range], &sources).map(|(_, span, _)| span));
        };
        while let Some(marker) = markers.next_if(|&marker| marker < range.end) {
            extend(range.start..marker, traversal);
            appendix_markers.push(traversal.len());
            extend(marker..marker + 1, traversal);
            range.start = marker + 1;
        }
        extend(range, traversal);
    };
    let mut damaged_regions = Vec::new();
    let mut pending = Vec::new();
    for Issue { diagnostic, tokens } in issues {
        if diagnostic.severity == Severity::Error || diagnostic.kind == DiagnosticKind::Incomplete {
            damaged_regions.push(DamagedRegion {
                fragments: fragments(&input.tokens[tokens.clone()], &sources)
                    .map(|(_, span, _)| span)
                    .collect(),
                diagnostic: diagnostics.len(),
            });
            pending.push(tokens);
        }
        diagnostics.push(diagnostic);
    }
    let mut ordered_regions: Vec<_> = (0..pending.len()).collect();
    ordered_regions.sort_unstable_by_key(|&index| (pending[index].start, index));
    let mut remaining_regions = ordered_regions.into_iter().peekable();
    let mut active_regions = Vec::new();
    let mut tracked_ranges = vec![BTreeSet::new(); sources.len()];
    let mut previous_end = 0;
    let units = units
        .into_iter()
        .map(|mut unit| {
            while let Some(&index) = remaining_regions.peek() {
                if pending[index].start >= unit.tokens.end {
                    break;
                }
                active_regions.push(index);
                remaining_regions.next();
            }
            active_regions.retain(|&index| pending[index].end > unit.tokens.start);
            if !active_regions.is_empty() {
                unit.annotations.insert(
                    DAMAGE.into(),
                    serde_json::json!(UnitDamage {
                        region_indices: active_regions.clone(),
                    }),
                );
            }
            append_untracked(previous_end..unit.tokens.start, &mut traversal);
            previous_end = unit.tokens.end;
            let start = traversal.len();
            let mut fragment_text = Vec::new();
            let mut fragment_starts = Vec::new();
            if !unit.nested_blocks.is_empty() {
                fragment_starts.push(unit.tokens.start);
            }
            for (source, span, count) in fragments(&input.tokens[unit.tokens], &sources) {
                fragment_text
                    .push(&sources[source].original_text[span.range.start..span.range.end]);
                tracked_ranges[source].insert(span.range.clone());
                traversal.push(span);
                if let Some(&previous) = fragment_starts.last() {
                    fragment_starts.push(previous + count);
                }
            }
            let nested_blocks = materialize_nested(
                unit.nested_blocks,
                &input.tokens,
                &fragment_starts,
                &traversal[start..],
            );
            Unit {
                kind: unit.kind,
                id: None,
                spans: (start..traversal.len()).collect(),
                content_hash: ContentHash::of_fragments(fragment_text),
                split_parent: None,
                proof_of: None,
                annotations: unit.annotations,
                nested_blocks,
                heading: unit.heading,
                section_path: Vec::new(),
            }
        })
        .collect();
    append_untracked(previous_end..input.tokens.len(), &mut traversal);
    for (source, ranges) in sources.iter_mut().zip(tracked_ranges) {
        source.range_index = ranges
            .into_iter()
            .map(|range| RangeIndexEntry {
                range,
                ids: Vec::new(),
            })
            .collect();
    }
    let mut result = ScanResult {
        snapshot: Snapshot {
            version,
            path_prefix: input.path_prefix,
            sources,
            traversal,
            units,
            merge_successors: Vec::new(),
            appendix_markers,
        },
        clean: diagnostics_are_clean(&diagnostics),
        diagnostics,
        damaged_regions,
    };
    let relations = result.proof_relations();
    for (unit, relation) in result.snapshot.units.iter_mut().zip(relations) {
        unit.proof_of = relation.map(|relation| relation.unresolved(unit));
    }
    result
}

fn materialize_nested(
    blocks: Vec<ScannedNestedBlock>,
    tokens: &[Token],
    fragment_starts: &[usize],
    spans: &[SourceSpan],
) -> Vec<NestedBlock> {
    blocks
        .into_iter()
        .map(|block| {
            let first = fragment_starts.partition_point(|&start| start <= block.tokens.start) - 1;
            let after_last = fragment_starts.partition_point(|&start| start < block.tokens.end);
            let fragments = (first..after_last)
                .map(|span_index| {
                    let start = fragment_starts[span_index].max(block.tokens.start);
                    let end = fragment_starts[span_index + 1].min(block.tokens.end);
                    NestedFragment {
                        span_index,
                        source_path: spans[span_index].source_path.clone(),
                        range: ByteRange {
                            start: tokens[start].start,
                            end: tokens[end - 1].end,
                        },
                    }
                })
                .collect();
            NestedBlock {
                environment: block.environment,
                kind: block.kind,
                title: block.title,
                labels: block.labels,
                fragments,
                children: materialize_nested(block.children, tokens, fragment_starts, spans),
                adjacent_proof: block.adjacent_proof,
            }
        })
        .collect()
}

fn fragments<'a>(
    mut tokens: &'a [Token],
    sources: &'a [crate::Source],
) -> impl Iterator<Item = (usize, SourceSpan, usize)> + 'a {
    std::iter::from_fn(move || {
        let (first, rest) = tokens.split_first()?;
        let mut end = first.end;
        let mut count = 0;
        for next in rest {
            if next.occurrence != first.occurrence || next.start != end {
                break;
            }
            end = next.end;
            count += 1;
        }
        tokens = &rest[count..];
        Some((
            first.source,
            SourceSpan {
                source_path: sources[first.source].path.clone(),
                range: ByteRange {
                    start: first.start,
                    end,
                },
            },
            count + 1,
        ))
    })
}
