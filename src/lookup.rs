use serde::Serialize;

use crate::tex::Frame;
use crate::{
    ByteRange, Heading, NestedBlock, PermanentId, SectionPathEntry, Snapshot, SourceSpan, UnitKind,
};

/// Order in which to report unit spans that overlap a file range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookupOrder {
    /// Sort by physical start and end offsets, breaking ties in document order.
    FileSource,
    /// Sort by position in the expanded document traversal.
    ExpandedDocument,
}

/// A single matching span occurrence, even if the same bytes are included again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LookupMatch<'a> {
    pub unit_index: usize,
    pub kind: UnitKind,
    pub traversal_index: usize,
    pub id: Option<&'a PermanentId>,
    pub span: &'a SourceSpan,
    /// Position of this occurrence in its unit's spans.
    pub unit_span_index: usize,
    #[serde(
        skip_serializing_if = "<[NestedBlock]>::is_empty",
        serialize_with = "crate::nested::block_records::serialize"
    )]
    pub nested_blocks: &'a [NestedBlock],
    pub section_path: Vec<SectionPathEntry<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading: Option<&'a Heading>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<Frame>,
}

impl Snapshot {
    /// Find all tracked span occurrences overlapping a range in one source file.
    ///
    /// The path is a snapshot source identifier. An empty range queries a point,
    /// including spans that start there and excluding nonempty spans that end there.
    /// Both endpoints must be UTF-8 boundaries. Units with pending identities
    /// still produce matches, with an absent ID.
    pub fn lookup(
        &self,
        source_path: &str,
        range: &ByteRange,
        order: LookupOrder,
    ) -> Result<Vec<LookupMatch<'_>>, String> {
        let source = self
            .sources
            .iter()
            .find(|source| source.path == source_path)
            .ok_or_else(|| format!("unknown source {source_path:?}"))?;
        if source.original_text.get(range.start..range.end).is_none() {
            return Err(format!("invalid UTF-8 byte range in {source_path:?}"));
        }

        let mut matches = Vec::new();
        let section_paths = self.section_paths();
        for (unit_index, unit) in self.units.iter().enumerate() {
            for (unit_span_index, &traversal_index) in unit.spans.iter().enumerate() {
                let span = self
                    .traversal
                    .get(traversal_index)
                    .ok_or_else(|| format!("missing traversal[{traversal_index}]"))?;
                if span.source_path == source_path && span.range.intersects(range) {
                    matches.push(LookupMatch {
                        unit_index,
                        kind: unit.kind,
                        traversal_index,
                        id: unit.id.as_ref(),
                        span,
                        unit_span_index,
                        nested_blocks: &unit.nested_blocks,
                        section_path: self.describe_section_path(&section_paths[unit_index]),
                        heading: unit.heading.as_ref(),
                        frame: unit.frame(),
                    });
                }
            }
        }
        match order {
            LookupOrder::FileSource => matches.sort_unstable_by_key(|hit| {
                (
                    hit.span.range.start,
                    hit.span.range.end,
                    hit.traversal_index,
                )
            }),
            LookupOrder::ExpandedDocument => {
                matches.sort_unstable_by_key(|hit| hit.traversal_index)
            }
        }
        Ok(matches)
    }
}
