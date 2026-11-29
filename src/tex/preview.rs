use std::collections::HashMap;
use std::path::Path;

use serde::Serialize;

use crate::{NestedBlock, ProofRelation, SourceSpan, UnitKind};

use super::{scan_tex, DamagedRegion, ScanResult, TexDiagnostic, UnitDamage};

/// A read-only card for one paragraph, theorem, or proof occurrence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PreviewCard {
    pub kind: UnitKind,
    /// Exact source fragments joined in document order.
    pub text: String,
    /// Physical source fragments in the same order as their text.
    pub spans: Vec<SourceSpan>,
    #[serde(
        skip_serializing_if = "Vec::is_empty",
        serialize_with = "crate::nested::block_records::serialize"
    )]
    pub nested_blocks: Vec<NestedBlock>,
    /// Indices into the containing preview's damaged regions.
    pub damage: Option<UnitDamage>,
    /// Proof evidence with candidate indices into the containing preview's cards.
    pub proof_of: Option<ProofRelation>,
}

/// Cards in expanded document order, with the evidence from the same scan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CardPreview {
    pub version: String,
    pub cards: Vec<PreviewCard>,
    pub diagnostics: Vec<TexDiagnostic>,
    pub damaged_regions: Vec<DamagedRegion>,
    pub clean: bool,
}

/// Scan a manuscript for display, recovering cards from incomplete TeX.
pub fn preview_tex(root: impl AsRef<Path>, version: impl Into<String>) -> CardPreview {
    let ScanResult {
        snapshot,
        diagnostics,
        damaged_regions,
        clean,
    } = scan_tex(root, version);
    let sources: HashMap<_, _> = snapshot
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.original_text.as_str()))
        .collect();
    let cards = snapshot
        .units
        .into_iter()
        .map(|unit| {
            let mut text = String::new();
            let mut spans = Vec::with_capacity(unit.spans.len());
            for &index in &unit.spans {
                let span = &snapshot.traversal[index];
                text.push_str(
                    &sources[span.source_path.as_str()][span.range.start..span.range.end],
                );
                spans.push(span.clone());
            }
            PreviewCard {
                kind: unit.kind,
                text,
                spans,
                damage: unit.damage(),
                proof_of: unit.proof_of,
                nested_blocks: unit.nested_blocks,
            }
        })
        .collect();
    CardPreview {
        version: snapshot.version,
        cards,
        diagnostics,
        damaged_regions,
        clean,
    }
}
