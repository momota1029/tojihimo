//! Unit-centered confirmed maps and consumable patches.
mod conversion;
mod current;
mod decision;
mod operations;
mod source_paths;
mod validation;

pub use current::{
    current, current_with_options, CurrentSection, CurrentUnit, CurrentView, MissingUnit,
    UnitStatus,
};
pub use decision::decide;
pub use operations::{
    apply, apply_all, compose, diff, reconcile, reconcile_with_options, recover, refresh,
    refresh_with_options, show, Reconciled,
};

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::tex::Frame;
use crate::{
    ByteRange, ContentHash, Heading, NestedBlockKind, PermanentId, ProofDecisionAuthor, UnitKind,
};

pub const FORMAT_VERSION: u32 = 3;

fn deserialize_version<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    let version = u32::deserialize(deserializer)?;
    validation::check_version(version).map_err(serde::de::Error::custom)?;
    Ok(version)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmedMap {
    #[serde(deserialize_with = "deserialize_version")]
    pub format_version: u32,
    /// Root manuscript directory relative to the base used for fragment paths.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path_prefix: String,
    pub units: Vec<UnitRecord>,
    #[serde(deserialize_with = "validation::unique_set")]
    pub retired: BTreeSet<PermanentId>,
    #[serde(deserialize_with = "validation::unique_map")]
    pub merged_into: BTreeMap<PermanentId, PermanentId>,
}

impl Default for ConfirmedMap {
    fn default() -> Self {
        Self {
            format_version: FORMAT_VERSION,
            path_prefix: String::new(),
            units: Vec::new(),
            retired: BTreeSet::new(),
            merged_into: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnitRecord {
    pub id: PermanentId,
    pub kind: UnitKind,
    pub fragments: Vec<Fragment>,
    pub content_hash: ContentHash,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<Heading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Frame>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nested_blocks: Vec<NestedBlockRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof_of: Option<ProofLink>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_parent: Option<PermanentId>,
}

impl UnitRecord {
    pub fn text(&self) -> String {
        self.fragments
            .iter()
            .map(|fragment| fragment.text.as_str())
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fragment {
    pub source_path: String,
    pub text: String,
}

/// One node in a depth-first list. Ranges index the concatenated unit text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NestedBlockRecord {
    pub depth: usize,
    pub environment: String,
    pub kind: NestedBlockKind,
    pub title: Option<String>,
    pub labels: Vec<String>,
    pub ranges: Vec<ByteRange>,
    pub adjacent_proof: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "basis", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProofLink {
    Adjacent {
        theorem_id: PermanentId,
    },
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
        candidate_theorems: Vec<PermanentId>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    #[serde(deserialize_with = "deserialize_version")]
    pub format_version: u32,
    pub base: ContentHash,
    /// Root manuscript directory relative to the base used for patch fragments.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path_prefix: String,
    /// The assigned IDs in C's order. This also specifies each output unit's predecessor.
    pub target_order: Vec<PermanentId>,
    /// Each key is the least ID owned by that entry. All its member IDs are aliases.
    #[serde(deserialize_with = "validation::unique_map")]
    pub entries: BTreeMap<PermanentId, PatchEntry>,
    /// Prior order for retained units that currently have no assigned occurrence in C.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retained_order: Vec<PermanentId>,
    /// Damaged observations without an old ID.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unkeyed: Vec<Block>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_flight: Option<InFlight>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "validation::unique_map"
    )]
    pub decisions: BTreeMap<PermanentId, DecisionRecord>,
    /// Full scan indices when the patch contains observations that can be placed by decide.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "validation::unique_map"
    )]
    pub target_positions: BTreeMap<PermanentId, usize>,
}

/// The last apply transaction, published with the rebased patch before the map.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InFlight {
    pub base_before: ContentHash,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<PatchEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<PatchEntry>,
}

impl Patch {
    fn predecessors(&self) -> HashMap<&PermanentId, Option<&PermanentId>> {
        let mut previous = None;
        self.target_order
            .iter()
            .map(|id| (id, previous.replace(id)))
            .collect()
    }

    pub fn empty(map: &ConfirmedMap) -> Result<Self, String> {
        map.validate()?;
        Ok(Self {
            format_version: FORMAT_VERSION,
            base: map.canonical_hash()?,
            path_prefix: map.path_prefix.clone(),
            target_order: map.units.iter().map(|unit| unit.id.clone()).collect(),
            entries: BTreeMap::new(),
            retained_order: Vec::new(),
            unkeyed: Vec::new(),
            in_flight: None,
            decisions: BTreeMap::new(),
            target_positions: BTreeMap::new(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Add,
    Delete,
    Change,
    Replace,
    Split,
    Merge,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchEntry {
    pub kind: EntryKind,
    pub before: Vec<Before>,
    pub after: Vec<UnitRecord>,
    /// Immediate predecessor in C of the first unit in `after`.
    pub after_anchor: Option<PermanentId>,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "validation::unique_map"
    )]
    pub merged_into: BTreeMap<PermanentId, PermanentId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<Block>,
}

impl PatchEntry {
    pub fn ids(&self) -> BTreeSet<&PermanentId> {
        self.before
            .iter()
            .map(|before| &before.id)
            .chain(self.after.iter().map(|unit| &unit.id))
            .chain(self.merged_into.keys())
            .chain(
                self.blocks
                    .iter()
                    .flat_map(|block| block.retained.iter().map(|unit| &unit.id)),
            )
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Before {
    pub id: PermanentId,
    pub content_hash: ContentHash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockReason {
    Unresolved,
    PendingDamage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Block {
    pub reason: BlockReason,
    pub rationale: String,
    pub retained: Vec<UnitRecord>,
    pub observed: Vec<ObservedUnit>,
    pub candidates: Vec<PatchCandidate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observed_details: Vec<ObservationDetails>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedUnit {
    pub kind: UnitKind,
    pub fragments: Vec<Fragment>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservationDetails {
    pub position: usize,
    pub occurrence: usize,
    pub occurrences: usize,
    pub heading: Option<Heading>,
    pub frame: Option<Frame>,
    pub nested_blocks: Vec<NestedBlockRecord>,
    pub proof_of: Option<ProofLink>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionAuthor {
    Human,
    Llm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Zero-based candidate index in the block retaining the old ID.
    As(usize),
    New,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionRecord {
    pub output_id: PermanentId,
    pub observed: ObservedUnit,
    pub occurrence: usize,
    pub occurrences: usize,
    pub decided_by: DecisionAuthor,
    #[serde(default)]
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ApplyReport {
    pub applied: BTreeMap<PermanentId, EntryKind>,
    pub blocked: Vec<PermanentId>,
    pub unkeyed_blocked: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatchCandidate {
    pub before: Vec<PermanentId>,
    /// Local indices into the enclosing block's `observed` list.
    pub after: Vec<usize>,
    pub rationale: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryDiff {
    pub kind: EntryKind,
    pub before: Vec<UnitRecord>,
    pub after: Vec<UnitRecord>,
    pub after_anchor: Option<PermanentId>,
    /// Immediate predecessor in C of every output, in the order of `after`.
    pub after_anchors: Vec<Option<PermanentId>>,
    pub merged_into: BTreeMap<PermanentId, PermanentId>,
    pub blocks: Vec<Block>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<DecisionRecord>,
}
