use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{PermanentId, Snapshot, Source, UnitKind};

/// LaTeX sectioning levels, ordered from outermost to innermost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadingLevel {
    Part,
    Chapter,
    Section,
    Subsection,
    Subsubsection,
    Paragraph,
    Subparagraph,
}

impl HeadingLevel {
    pub(crate) fn from_command(command: &str) -> Option<Self> {
        Some(match command {
            "\\part" => Self::Part,
            "\\chapter" => Self::Chapter,
            "\\section" => Self::Section,
            "\\subsection" => Self::Subsection,
            "\\subsubsection" => Self::Subsubsection,
            "\\paragraph" => Self::Paragraph,
            "\\subparagraph" => Self::Subparagraph,
            _ => return None,
        })
    }

    /// The LaTeX control word for this level, without a star.
    pub fn command(self) -> &'static str {
        match self {
            Self::Part => "\\part",
            Self::Chapter => "\\chapter",
            Self::Section => "\\section",
            Self::Subsection => "\\subsection",
            Self::Subsubsection => "\\subsubsection",
            Self::Paragraph => "\\paragraph",
            Self::Subparagraph => "\\subparagraph",
        }
    }
}

/// Metadata for a heading. Its enclosing unit owns the exact source spans.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Heading {
    pub level: HeadingLevel,
    pub starred: bool,
    /// Exact UTF-8 contents of the optional argument, without brackets.
    pub short_title: Option<String>,
    /// Exact UTF-8 contents of the required argument, without braces.
    /// An incomplete heading can have no title.
    pub title: Option<String>,
    pub labels: Vec<String>,
}

/// An entry in the expanded document's section tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SectionEntry {
    Heading {
        unit_index: usize,
        in_appendix: bool,
        children: Vec<SectionEntry>,
    },
    Unit {
        unit_index: usize,
    },
    Appendix {
        traversal_index: usize,
    },
}

/// Display metadata for an enclosing heading, including unassigned occurrences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SectionPathEntry<'a> {
    pub id: Option<&'a PermanentId>,
    pub level: HeadingLevel,
    pub title: Option<&'a str>,
}

#[derive(Clone, Copy)]
enum Entry {
    Unit(usize),
    Appendix(usize),
}

impl Snapshot {
    /// Return the section tree in expanded document order, including pending
    /// headings, units outside headings, and appendix markers.
    pub fn section_tree(&self) -> Vec<SectionEntry> {
        fn append(entries: &mut Vec<SectionEntry>, depth: usize, entry: SectionEntry) {
            if depth == 0 {
                entries.push(entry);
            } else if let Some(SectionEntry::Heading { children, .. }) = entries.last_mut() {
                append(children, depth - 1, entry);
            }
        }

        let mut tree = Vec::new();
        self.walk_sections(|entry, path, in_appendix| {
            let entry = match entry {
                Entry::Unit(unit_index) if self.units[unit_index].heading.is_some() => {
                    SectionEntry::Heading {
                        unit_index,
                        in_appendix,
                        children: Vec::new(),
                    }
                }
                Entry::Unit(unit_index) => SectionEntry::Unit { unit_index },
                Entry::Appendix(traversal_index) => SectionEntry::Appendix { traversal_index },
            };
            append(&mut tree, path.len(), entry);
        });
        tree
    }

    /// Resolve a unit's enclosing headings in order, excluding the unit itself.
    /// An unassigned ancestor still contributes its level and title.
    pub fn section_path(&self, unit_index: usize) -> Option<Vec<SectionPathEntry<'_>>> {
        self.section_paths()
            .get(unit_index)
            .map(|path| self.describe_section_path(path))
    }

    pub(crate) fn section_paths(&self) -> Vec<Vec<usize>> {
        let mut paths = Vec::with_capacity(self.units.len());
        self.walk_sections(|entry, path, _| {
            if matches!(entry, Entry::Unit(_)) {
                paths.push(path.to_vec());
            }
        });
        paths
    }

    pub(crate) fn describe_section_path(&self, path: &[usize]) -> Vec<SectionPathEntry<'_>> {
        path.iter()
            .map(|&index| {
                let unit = &self.units[index];
                let heading = unit
                    .heading
                    .as_ref()
                    .expect("section ancestors are headings");
                SectionPathEntry {
                    id: unit.id.as_ref(),
                    level: heading.level,
                    title: heading.title.as_deref(),
                }
            })
            .collect()
    }

    pub(crate) fn rebuild_section_paths(&mut self) {
        for (index, path) in self.section_paths().into_iter().enumerate() {
            self.units[index].section_path = path
                .into_iter()
                .filter_map(|heading| self.units[heading].id.clone())
                .collect();
        }
    }

    fn walk_sections(&self, mut visit: impl FnMut(Entry, &[usize], bool)) {
        let mut ancestors = Vec::new();
        let mut markers = self.appendix_markers.iter().copied().peekable();
        let mut in_appendix = false;
        for (index, unit) in self.units.iter().enumerate() {
            while let Some(marker) = markers.next_if(|&marker| marker < unit.spans[0]) {
                in_appendix = true;
                visit(Entry::Appendix(marker), &ancestors, in_appendix);
            }
            if let Some(heading) = &unit.heading {
                while ancestors.last().is_some_and(|&parent: &usize| {
                    self.units[parent].heading.as_ref().unwrap().level >= heading.level
                }) {
                    ancestors.pop();
                }
            }
            visit(Entry::Unit(index), &ancestors, in_appendix);
            if unit.heading.is_some() {
                ancestors.push(index);
            }
        }
        for marker in markers {
            visit(Entry::Appendix(marker), &ancestors, true);
        }
    }

    pub(crate) fn validate_sections(
        &self,
        sources: &BTreeMap<&str, &Source>,
    ) -> Result<(), String> {
        let mut markers = self.appendix_markers.iter().copied().peekable();
        if !self
            .appendix_markers
            .windows(2)
            .all(|pair| pair[0] < pair[1])
            || self.appendix_markers.iter().any(|&index| {
                self.traversal.get(index).is_none_or(|span| {
                    &sources[span.source_path.as_str()].original_text
                        [span.range.start..span.range.end]
                        != "\\appendix"
                })
            })
        {
            return Err("invalid appendix_markers".into());
        }

        for (index, unit) in self.units.iter().enumerate() {
            while markers.next_if(|&marker| marker < unit.spans[0]).is_some() {}
            if markers
                .peek()
                .is_some_and(|marker| marker <= unit.spans.last().unwrap())
            {
                return Err(format!("appendix marker inside units[{index}]"));
            }
            if (unit.kind == UnitKind::Heading) != unit.heading.is_some() {
                return Err(format!("invalid heading metadata in units[{index}]"));
            }
            if let Some(heading) = &unit.heading {
                let span = &self.traversal[unit.spans[0]];
                let text = &sources[span.source_path.as_str()].original_text
                    [span.range.start..span.range.end];
                if span.source_path.ends_with(".yu") && text.starts_with('#') {
                    if unit.spans.len() != 1
                        || crate::tex::yumark_heading(text).as_ref() != Some(heading)
                    {
                        return Err(format!("invalid Yumark heading metadata in units[{index}]"));
                    }
                    continue;
                }
                let command_end = text
                    .bytes()
                    .enumerate()
                    .skip(1)
                    .find(|(_, byte)| !byte.is_ascii_alphabetic())
                    .map_or(text.len(), |(end, _)| end);
                if text.get(..command_end) != Some(heading.level.command())
                    || (heading.title.is_none() && !unit.is_damaged())
                    || heading.labels.iter().any(|label| {
                        label.is_empty()
                            || label.chars().any(|ch| {
                                ch.is_whitespace() || ch.is_control() || "\\{}[]$%#^&~".contains(ch)
                            })
                    })
                {
                    return Err(format!("invalid heading metadata in units[{index}]"));
                }
            }
        }

        for (index, path) in self.section_paths().into_iter().enumerate() {
            if path
                .into_iter()
                .filter_map(|heading| self.units[heading].id.as_ref())
                .ne(&self.units[index].section_path)
            {
                return Err(format!("inconsistent section_path in units[{index}]"));
            }
        }
        Ok(())
    }
}
