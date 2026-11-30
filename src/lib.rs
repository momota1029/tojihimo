//! Versioned interchange formats for source maps and proposed changes.
//!
//! See the README for coordinate, identity, and review semantics.

mod lookup;
mod nested;
#[cfg(test)]
mod performance;
mod proof_report;
pub mod publication;
pub mod reconciliation;
mod sections;
mod source_paths;
pub mod tex;
pub mod v3;
mod validation;

pub use lookup::{LookupMatch, LookupOrder};
pub use nested::{LabelTarget, NestedBlock, NestedBlockKind, NestedFragment};
pub use sections::{Heading, HeadingLevel, SectionEntry, SectionPathEntry};

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const FORMAT_VERSION: u32 = 2;
const INITIAL_VERSION: &str = "initial";

fn deserialize_format_version<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    let version = u32::deserialize(deserializer)?;
    if version == FORMAT_VERSION {
        Ok(version)
    } else {
        Err(serde::de::Error::custom(format_args!(
            "unsupported format_version {version}; expected {FORMAT_VERSION}"
        )))
    }
}

/// An external permanent identifier: `p-` followed by 12 lowercase hexadecimal digits.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct PermanentId(String);

impl PermanentId {
    pub fn new(value: impl Into<String>) -> Result<Self, &'static str> {
        let value = value.into();
        if value.len() == 14 && value.starts_with("p-") && is_lower_hex(&value.as_bytes()[2..]) {
            Ok(Self(value))
        } else {
            Err("expected p- followed by 12 lowercase hexadecimal digits")
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for PermanentId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(serde::de::Error::custom)
    }
}

fn is_lower_hex(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
}

/// SHA-256 of the concatenated, exact UTF-8 bytes of a unit's spans.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct ContentHash(String);

impl ContentHash {
    pub fn of_fragments<'a>(fragments: impl IntoIterator<Item = &'a str>) -> Self {
        let mut hash = Sha256::new();
        for fragment in fragments {
            hash.update(fragment);
        }
        Self::from_hasher(hash)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn from_hasher(hash: Sha256) -> Self {
        Self(format!("sha256:{:x}", hash.finalize()))
    }
}

impl<'de> Deserialize<'de> for ContentHash {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value
            .strip_prefix("sha256:")
            .is_some_and(|hex| hex.len() == 64 && is_lower_hex(hex.as_bytes()))
        {
            Ok(Self(value))
        } else {
            Err(serde::de::Error::custom(
                "expected sha256: followed by 64 lowercase hexadecimal digits",
            ))
        }
    }
}

/// A zero-based, half-open UTF-8 byte range into the exact original text.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ByteRange {
    pub start: usize,
    pub end: usize,
}

impl ByteRange {
    pub(crate) fn intersects(&self, other: &Self) -> bool {
        match (self.start == self.end, other.start == other.end) {
            (true, true) => self.start == other.start,
            (true, false) => (other.start..other.end).contains(&self.start),
            (false, true) => (self.start..self.end).contains(&other.start),
            (false, false) => self.start < other.end && other.start < self.end,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub path: String,
    pub original_text: String,
    pub range_index: Vec<RangeIndexEntry>,
}

impl Source {
    /// Look up an exact physical range in a validated snapshot's index.
    pub fn ids_at(&self, range: &ByteRange) -> Option<&[PermanentId]> {
        let index = self
            .range_index
            .binary_search_by(|entry| entry.range.cmp(range))
            .ok()?;
        Some(&self.range_index[index].ids)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RangeIndexEntry {
    pub range: ByteRange,
    pub ids: Vec<PermanentId>,
}

/// One occurrence of a physical range in a snapshot's document traversal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSpan {
    pub source_path: String,
    pub range: ByteRange,
}

impl SourceSpan {
    pub(crate) fn intersects(&self, other: &Self) -> bool {
        self.source_path == other.source_path && self.range.intersects(&other.range)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitKind {
    Paragraph,
    Theorem,
    Proof,
    Figure,
    Heading,
    Frame,
}

/// The recorded basis for relating a proof to a theorem.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "basis", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProofRelation {
    #[serde(rename = "adjacent", alias = "adjacent_immediately_after")]
    AdjacentImmediatelyAfter { theorem_id: PermanentId },
    Reference {
        label: String,
        theorem_id: PermanentId,
    },
    NestedReference {
        label: String,
        unit_id: PermanentId,
        block_path: Vec<usize>,
    },
    Decided {
        theorem_id: PermanentId,
        decided_by: ProofDecisionAuthor,
        rationale: String,
    },
    Unresolved {
        ref_keys: Vec<String>,
        /// Indices of possible theorem units or units containing a nested theorem.
        candidate_theorems: Vec<usize>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofDecisionAuthor {
    Human,
    Llm,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub kind: UnitKind,
    /// Absent while the permanent identity is unresolved.
    pub id: Option<PermanentId>,
    /// Indices into the snapshot's traversal, in document order.
    pub spans: Vec<usize>,
    pub content_hash: ContentHash,
    pub split_parent: Option<PermanentId>,
    /// Optional theorem relation, separate from the proof's own spans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_of: Option<ProofRelation>,
    /// Closed theorem-like environments and proofs inside this unit.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        with = "nested::block_records"
    )]
    pub nested_blocks: Vec<NestedBlock>,
    /// Section command metadata for a heading unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<Heading>,
    /// Assigned IDs of enclosing headings, from outermost to innermost.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section_path: Vec<PermanentId>,
    /// Optional extension data keyed by annotation name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, Value>,
}

/// A permanent ID retired in favor of a surviving ID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeSuccessor {
    pub retired: PermanentId,
    pub successor: PermanentId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub version: String,
    /// Root manuscript directory relative to the base used for source paths.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path_prefix: String,
    pub sources: Vec<Source>,
    pub traversal: Vec<SourceSpan>,
    /// Units in order of their first traversal occurrence.
    pub units: Vec<Unit>,
    /// IDs retired by merges leading to this snapshot.
    pub merge_successors: Vec<MergeSuccessor>,
    /// Traversal positions of literal appendix commands, in document order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub appendix_markers: Vec<usize>,
}

impl Snapshot {
    /// Find the unit carrying a permanent ID in this snapshot.
    pub fn unit_by_id(&self, id: &PermanentId) -> Option<&Unit> {
        self.units.iter().find(|unit| unit.id.as_ref() == Some(id))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceMap {
    #[serde(deserialize_with = "deserialize_format_version")]
    pub format_version: u32,
    pub snapshot: Snapshot,
    /// Earlier snapshots in chronological order, with their outgoing procedures.
    pub history: Vec<HistoryEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryEntry {
    pub snapshot: Snapshot,
    pub procedure: ChangeProcedure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    Pending,
    Approved,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    /// An unchanged unit whose identity required correspondence evidence.
    Retain,
    Move,
    Edit,
    MoveAndEdit,
    Split,
    Merge,
    Insert,
    Delete,
}

/// One possible correspondence for an unresolved change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    pub before: Vec<usize>,
    pub after: Vec<usize>,
    pub rationale: String,
}

/// The last snapshot and unit that carried a pending permanent ID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaleUnit {
    pub id: PermanentId,
    pub version: String,
    pub unit: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaleCandidate {
    /// Indices in the immediate base snapshot.
    pub before: Vec<usize>,
    /// IDs carried from snapshots earlier than the immediate base.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stale_ids: Vec<PermanentId>,
    /// Indices in the target snapshot.
    pub after: Vec<usize>,
    pub rationale: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryKind {
    Restore,
    Split,
    Merge,
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum Resolution {
    Resolved {
        kind: ChangeKind,
    },
    Unresolved {
        /// Present when assigned prior IDs are reserved across updates.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stale: Option<Vec<StaleUnit>>,
        candidates: Vec<StaleCandidate>,
    },
    PendingDamage {
        stale: Vec<StaleUnit>,
        candidates: Vec<StaleCandidate>,
    },
    Recovered {
        stale: Vec<StaleUnit>,
        kind: RecoveryKind,
    },
    /// The next scan replaces prior observations whose identities were unassigned.
    SupersededObservation,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    /// Unit indices in the base snapshot.
    pub before: Vec<usize>,
    /// Unit indices in the target snapshot.
    pub after: Vec<usize>,
    pub resolution: Resolution,
    pub review_status: ReviewStatus,
    pub rationale: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofNoteKind {
    TheoremWithoutLinkedProof,
    ProofWithoutResolvedTheorem,
    Conflict,
}

/// An informational item about a unit in the procedure's target snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofNote {
    pub kind: ProofNoteKind,
    pub unit: usize,
    pub ref_keys: Vec<String>,
    pub adjacent: Option<usize>,
    pub nearby_candidates: Vec<usize>,
    pub recorded_candidates: Vec<usize>,
    /// Enclosing headings for theorem candidates that have an assigned section path.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub theorem_sections: Vec<TheoremSectionEvidence>,
}

/// Section context for a theorem unit or a unit containing a nested theorem.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TheoremSectionEvidence {
    pub unit: usize,
    pub section_path: Vec<PermanentId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeProcedure {
    #[serde(deserialize_with = "deserialize_format_version")]
    pub format_version: u32,
    pub base_version: String,
    pub target_version: String,
    pub changes: Vec<Change>,
    /// Non-blocking observations about proof links in the target snapshot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proof_notes: Vec<ProofNote>,
    /// Physical byte ranges where scanning the target encountered damaged TeX.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub damaged_regions: Vec<SourceSpan>,
    /// Diagnostics and occurrence-specific damage from a TeX scan of the target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tex_scan: Option<tex::ScanDiagnostics>,
}
