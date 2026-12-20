use std::collections::HashMap;
use std::path::Path;

use serde::Serialize;

use crate::{Heading, HeadingLevel, NestedBlock, PermanentId, ProofRelation, SourceSpan, UnitKind};

use super::{
    scan_tex_with_options, DamagedRegion, Frame, ScanOptions, ScanResult, TexDiagnostic, UnitDamage,
};

/// A read-only card for one tracked occurrence.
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading: Option<Heading>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<Frame>,
    pub section_path: Vec<PreviewSection>,
    /// Indices into the containing preview's damaged regions.
    pub damage: Option<UnitDamage>,
    /// Proof evidence with candidate indices into the containing preview's cards.
    pub proof_of: Option<ProofRelation>,
}

/// An enclosing heading in an unreconciled preview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PreviewSection {
    pub id: Option<PermanentId>,
    pub level: HeadingLevel,
    pub title: Option<String>,
}

/// Cards in expanded document order, with the evidence from the same scan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CardPreview {
    pub version: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path_prefix: String,
    pub cards: Vec<PreviewCard>,
    pub diagnostics: Vec<TexDiagnostic>,
    pub damaged_regions: Vec<DamagedRegion>,
    pub clean: bool,
}

/// Scan a manuscript for display, recovering cards from incomplete TeX or Yumark.
pub fn preview_tex(root: impl AsRef<Path>, version: impl Into<String>) -> CardPreview {
    preview_tex_with_options(root, version, &ScanOptions::default())
}

/// Scan a manuscript for display using the supplied source boundary.
pub fn preview_tex_with_options(
    root: impl AsRef<Path>,
    version: impl Into<String>,
    options: &ScanOptions,
) -> CardPreview {
    let ScanResult {
        snapshot,
        diagnostics,
        damaged_regions,
        clean,
    } = scan_tex_with_options(root, version, options);
    let sources: HashMap<_, _> = snapshot
        .sources
        .iter()
        .map(|source| (source.path.as_str(), source.original_text.as_str()))
        .collect();
    let paths: Vec<_> = snapshot
        .section_paths()
        .into_iter()
        .map(|path| {
            snapshot
                .describe_section_path(&path)
                .into_iter()
                .map(|heading| PreviewSection {
                    id: heading.id.cloned(),
                    level: heading.level,
                    title: heading.title.map(str::to_owned),
                })
                .collect()
        })
        .collect();
    let cards = snapshot
        .units
        .into_iter()
        .zip(paths)
        .map(|(unit, path)| {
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
                frame: unit.frame(),
                proof_of: unit.proof_of,
                nested_blocks: unit.nested_blocks,
                heading: unit.heading,
                section_path: path,
            }
        })
        .collect();
    CardPreview {
        version: snapshot.version,
        path_prefix: snapshot.path_prefix,
        cards,
        diagnostics,
        damaged_regions,
        clean,
    }
}
