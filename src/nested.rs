use std::collections::BTreeMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::{ByteRange, PermanentId, Snapshot, Source, SourceSpan, Unit, UnitKind};

pub(crate) const MAX_ENVIRONMENTS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NestedBlockKind {
    Theorem,
    Proof,
    Paragraph,
    Figure,
}

/// A source block within a tracked unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NestedBlock {
    pub environment: String,
    pub kind: NestedBlockKind,
    /// Exact contents of an optional theorem or proof title, excluding the brackets.
    pub title: Option<String>,
    /// Literal label declarations owned directly by this block, including repeats.
    pub labels: Vec<String>,
    pub fragments: Vec<NestedFragment>,
    pub children: Vec<NestedBlock>,
    /// Index of the immediately following proof in this same sibling list.
    pub adjacent_proof: Option<usize>,
}

/// A byte range within one occurrence of a containing unit's source spans.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NestedFragment {
    pub span_index: usize,
    pub source_path: String,
    pub range: ByteRange,
}

/// One literal label declaration. An empty block path addresses the unit itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LabelTarget<'a> {
    pub unit_index: usize,
    pub id: Option<&'a PermanentId>,
    pub block_path: Vec<usize>,
}

impl Unit {
    /// Follow zero-based child indices from this unit's list of nested blocks.
    pub fn nested_block(&self, path: &[usize]) -> Option<&NestedBlock> {
        let (&first, rest) = path.split_first()?;
        rest.iter()
            .try_fold(self.nested_blocks.get(first)?, |block, &index| {
                block.children.get(index)
            })
    }

    pub(crate) fn has_nested_theorem(&self) -> bool {
        fn contains_theorem(block: &NestedBlock) -> bool {
            block.kind == NestedBlockKind::Theorem || block.children.iter().any(contains_theorem)
        }
        self.nested_blocks.iter().any(contains_theorem)
    }

    pub(crate) fn visit_labels<'a>(&'a self, mut visit: impl FnMut(&'a str, UnitKind, &[usize])) {
        fn visit_blocks<'a>(
            blocks: &'a [NestedBlock],
            path: &mut Vec<usize>,
            visit: &mut impl FnMut(&'a str, UnitKind, &[usize]),
        ) {
            for (index, block) in blocks.iter().enumerate() {
                path.push(index);
                let kind = match block.kind {
                    NestedBlockKind::Theorem => UnitKind::Theorem,
                    NestedBlockKind::Proof => UnitKind::Proof,
                    NestedBlockKind::Paragraph => UnitKind::Paragraph,
                    NestedBlockKind::Figure => UnitKind::Figure,
                };
                for label in &block.labels {
                    visit(label, kind, path);
                }
                visit_blocks(&block.children, path, visit);
                path.pop();
            }
        }

        match self.kind {
            UnitKind::Theorem => self
                .theorem_labels()
                .for_each(|key| visit(key, self.kind, &[])),
            UnitKind::Figure => self
                .figure_labels()
                .for_each(|key| visit(key, self.kind, &[])),
            UnitKind::Frame => self
                .frame_labels()
                .for_each(|key| visit(key, self.kind, &[])),
            UnitKind::Heading => self
                .heading
                .iter()
                .flat_map(|heading| &heading.labels)
                .for_each(|key| visit(key, self.kind, &[])),
            _ => {}
        }
        visit_blocks(&self.nested_blocks, &mut Vec::new(), &mut visit);
    }
}

impl Snapshot {
    /// Find all recorded declarations for a literal TeX label, including duplicates.
    pub fn label_targets(&self, label: &str) -> Vec<LabelTarget<'_>> {
        let mut targets = Vec::new();
        for (unit_index, unit) in self.units.iter().enumerate() {
            unit.visit_labels(|key, _, path| {
                if label == key {
                    targets.push(LabelTarget {
                        unit_index,
                        id: unit.id.as_ref(),
                        block_path: path.to_vec(),
                    });
                }
            });
        }
        targets
    }

    /// Resolve a TeX label with exactly one recorded declaration in this snapshot.
    pub fn resolve_label(&self, label: &str) -> Option<LabelTarget<'_>> {
        let mut targets = self.label_targets(label);
        if targets.len() == 1 && !self.units[targets[0].unit_index].is_damaged() {
            targets.pop()
        } else {
            None
        }
    }
}

pub(crate) fn validate_nested_blocks(
    unit: &Unit,
    traversal: &[SourceSpan],
    sources: &BTreeMap<&str, &Source>,
) -> bool {
    if unit.nested_blocks.is_empty() {
        return true;
    }
    let first = &traversal[unit.spans[0]];
    let last_index = unit.spans.len() - 1;
    let last = &traversal[unit.spans[last_index]];
    let bounds = (0, first.range.start)..(last_index, last.range.end);
    !matches!(unit.kind, UnitKind::Paragraph | UnitKind::Heading)
        && validate_siblings(&unit.nested_blocks, &bounds, 0, unit, traversal, sources)
}

type Position = (usize, usize);

fn validate_siblings(
    blocks: &[NestedBlock],
    parent: &Range<Position>,
    depth: usize,
    unit: &Unit,
    traversal: &[SourceSpan],
    sources: &BTreeMap<&str, &Source>,
) -> bool {
    let mut previous = None;
    for (index, block) in blocks.iter().enumerate() {
        let Some(bounds) = block_bounds(block, unit, traversal, sources) else {
            return false;
        };
        if depth >= MAX_ENVIRONMENTS
            || (matches!(
                block.kind,
                NestedBlockKind::Paragraph | NestedBlockKind::Figure
            ) && unit.kind != UnitKind::Frame)
            || bounds.start <= parent.start
            || bounds.end >= parent.end
            || previous.is_some_and(|(end, links_to_proof)| {
                end > bounds.start
                    || (links_to_proof
                        && (block.kind != NestedBlockKind::Proof
                            || !trivia_between(end..bounds.start, unit, traversal, sources)))
            })
            || !validate_siblings(
                &block.children,
                &bounds,
                depth + 1,
                unit,
                traversal,
                sources,
            )
        {
            return false;
        }
        if let Some(proof_index) = block.adjacent_proof {
            if proof_index != index + 1
                || proof_index >= blocks.len()
                || block.kind != NestedBlockKind::Theorem
            {
                return false;
            }
        }
        previous = Some((bounds.end, block.adjacent_proof.is_some()));
    }
    true
}

fn block_bounds(
    block: &NestedBlock,
    unit: &Unit,
    traversal: &[SourceSpan],
    sources: &BTreeMap<&str, &Source>,
) -> Option<Range<Position>> {
    let first = block.fragments.first()?;
    let last = block.fragments.last()?;
    if block.environment.is_empty()
        || !block
            .environment
            .chars()
            .all(|ch| ch.is_alphanumeric() || "-*@:_".contains(ch))
        || (block.kind == NestedBlockKind::Proof) != (block.environment == "proof")
        || (block.kind == NestedBlockKind::Paragraph
            && (block.environment != "paragraph"
                || block.title.is_some()
                || !block.labels.is_empty()
                || !block.children.is_empty()))
        || (block.kind == NestedBlockKind::Figure
            && !matches!(
                block.environment.as_str(),
                "figure" | "figure*" | "table" | "table*"
            ))
        || block.labels.iter().any(|key| {
            key.is_empty()
                || key
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control() || "\\{}[]$%#^&~".contains(ch))
        })
    {
        return None;
    }
    for (offset, fragment) in block.fragments.iter().enumerate() {
        let span = &traversal[*unit.spans.get(fragment.span_index)?];
        if first.span_index.checked_add(offset) != Some(fragment.span_index)
            || fragment.source_path != span.source_path
            || fragment.range.start >= fragment.range.end
            || fragment.range.start < span.range.start
            || fragment.range.end > span.range.end
            || (offset > 0 && fragment.range.start != span.range.start)
            || (fragment.span_index != last.span_index && fragment.range.end != span.range.end)
            || sources[span.source_path.as_str()]
                .original_text
                .get(fragment.range.start..fragment.range.end)
                .is_none()
        {
            return None;
        }
    }
    Some((first.span_index, first.range.start)..(last.span_index, last.range.end))
}

fn trivia_between(
    gap: Range<Position>,
    unit: &Unit,
    traversal: &[SourceSpan],
    sources: &BTreeMap<&str, &Source>,
) -> bool {
    let ((first, first_end), (last, last_start)) = (gap.start, gap.end);
    (first..=last).all(|index| {
        let span = &traversal[unit.spans[index]];
        let start = if index == first {
            first_end
        } else {
            span.range.start
        };
        let end = if index == last {
            last_start
        } else {
            span.range.end
        };
        sources[span.source_path.as_str()].original_text[start..end]
            .split(['\r', '\n'])
            .all(|line| {
                line.split('%')
                    .next()
                    .unwrap_or_default()
                    .trim_matches([' ', '\t'])
                    .is_empty()
            })
    })
}

pub(crate) mod block_records {
    use std::borrow::Cow;

    use serde::de::Error;
    use serde::ser::SerializeSeq;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{NestedBlock, NestedBlockKind, NestedFragment, MAX_ENVIRONMENTS};

    // A depth-first sequence keeps the JSON nesting level independent of the TeX nesting level.
    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Record<'a> {
        depth: usize,
        environment: Cow<'a, str>,
        kind: NestedBlockKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<Cow<'a, str>>,
        labels: Cow<'a, [String]>,
        fragments: Cow<'a, [NestedFragment]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        adjacent_proof: Option<usize>,
    }

    pub(crate) fn serialize<S: Serializer>(
        blocks: &[NestedBlock],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        fn write<S: SerializeSeq>(
            blocks: &[NestedBlock],
            depth: usize,
            sequence: &mut S,
        ) -> Result<(), S::Error> {
            for block in blocks {
                sequence.serialize_element(&Record {
                    depth,
                    environment: Cow::Borrowed(&block.environment),
                    kind: block.kind,
                    title: block.title.as_deref().map(Cow::Borrowed),
                    labels: Cow::Borrowed(&block.labels),
                    fragments: Cow::Borrowed(&block.fragments),
                    adjacent_proof: block.adjacent_proof,
                })?;
                write(&block.children, depth + 1, sequence)?;
            }
            Ok(())
        }
        let mut sequence = serializer.serialize_seq(None)?;
        write(blocks, 0, &mut sequence)?;
        sequence.end()
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<NestedBlock>, D::Error> {
        let records = Vec::<Record<'_>>::deserialize(deserializer)?;
        let mut previous_depth = 0;
        for (index, record) in records.iter().enumerate() {
            if record.depth >= MAX_ENVIRONMENTS
                || (index == 0 && record.depth != 0)
                || record.depth > previous_depth + 1
            {
                return Err(D::Error::custom("invalid nested block depth"));
            }
            previous_depth = record.depth;
        }

        let mut pending: Vec<(usize, NestedBlock)> = Vec::new();
        for record in records.into_iter().rev() {
            let mut children = Vec::new();
            while pending
                .last()
                .is_some_and(|(depth, _)| *depth > record.depth)
            {
                children.push(pending.pop().unwrap().1);
            }
            pending.push((
                record.depth,
                NestedBlock {
                    environment: record.environment.into_owned(),
                    kind: record.kind,
                    title: record.title.map(Cow::into_owned),
                    labels: record.labels.into_owned(),
                    fragments: record.fragments.into_owned(),
                    children,
                    adjacent_proof: record.adjacent_proof,
                },
            ));
        }
        Ok(pending.into_iter().rev().map(|(_, block)| block).collect())
    }
}
