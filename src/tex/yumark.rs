//! Literal, single-source Yumark. No evaluation, import resolution or expansion.
//! Feed the common assembler contiguous source slices, including all untracked gaps.
use super::input::{Input, Kind, Token, MAX_TOKENS};
use super::{DiagnosticKind, Issue, ScannedUnit, FIGURE_LABELS, PROOF_HINTS, THEOREM_LABELS};
use crate::{Heading, HeadingLevel, UnitKind};
use serde_json::json;

pub(super) const DISPLAY: &str = "tojihimo.yumark.display";

fn token(start: usize, end: usize) -> Token {
    Token {
        kind: Kind::Text,
        source: 0,
        occurrence: 0,
        start,
        end,
    }
}

pub(crate) fn heading(line: &str) -> Option<Heading> {
    let rest = line.trim_start_matches('#');
    let level = match line.len() - rest.len() {
        1 => HeadingLevel::Section,
        2 => HeadingLevel::Subsection,
        3 => HeadingLevel::Subsubsection,
        4 => HeadingLevel::Paragraph,
        5 => HeadingLevel::Subparagraph,
        _ => return None,
    };
    let (labels, rest) = if let Some(label) = rest.strip_prefix(':') {
        let (label, title) = label.split_at(label.find([' ', '\t'])?);
        if label.is_empty() {
            return None;
        }
        (vec![label.to_owned()], title)
    } else {
        (Vec::new(), rest)
    };
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    Some(Heading {
        level,
        labels,
        starred: false,
        short_title: None,
        title: Some(rest.trim().to_owned()),
    })
}

fn command(line: &str) -> Option<(UnitKind, Option<&str>)> {
    let name = line.strip_prefix('\\')?;
    let end = name
        .find([':', '(', '[', '{', ' ', '\t'])
        .unwrap_or(name.len());
    let kind = match &name[..end] {
        "theorem" | "lemma" | "proposition" | "corollary" | "definition" | "claim" => {
            UnitKind::Theorem
        }
        "proof" => UnitKind::Proof,
        "figure" | "table" | "wide_figure" | "wide_table" => UnitKind::Figure,
        _ => return None,
    };
    let label = name[end..]
        .strip_prefix(':')
        .map(|s| s.split(['(', '[', '{', ' ', '\t']).next().unwrap())
        .filter(|s| !s.is_empty() && !s.starts_with(':'));
    Some((kind, label))
}

// Ignore escaped delimiters, and quoted source strings in command arguments
// (including TeX fragments stored as strings by the migration tool).
#[derive(Default)]
struct Balance {
    braces: usize,
    args: usize,
    quoted: bool,
    body: bool,
    extra_close: bool,
}

impl Balance {
    fn line(&mut self, line: &str) {
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' if self.args > 0 => self.quoted = !self.quoted,
                _ if self.quoted => (),
                '(' => self.args += 1,
                ')' => self.args = self.args.saturating_sub(1),
                '{' => {
                    self.braces += 1;
                    self.body = true;
                }
                '}' if self.braces > 0 => self.braces -= 1,
                '}' => self.extra_close = true,
                _ => (),
            }
        }
    }
}

fn ends_display(s: &str) -> bool {
    let Some(prefix) = s.trim_end().strip_suffix("$$") else {
        return false;
    };
    prefix.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 0
}

fn boundary(line: &str) -> bool {
    line.trim().is_empty()
        || line.starts_with("$$")
        || heading(line).is_some()
        || command(line).is_some()
}

pub(super) fn parse(mut input: Input) -> (Input, Vec<ScannedUnit>, Vec<usize>, Vec<Issue>) {
    let text = &input.sources[0].original_text;
    let mut units: Vec<ScannedUnit> = Vec::new();
    let mut issues = Vec::new();
    let mut lines = text
        .split_inclusive('\n')
        .scan(0, |offset, raw| {
            let start = *offset;
            *offset += raw.len();
            Some((start, raw.trim_end_matches(['\r', '\n'])))
        })
        .peekable();
    // A second separator is ambiguous (e.g. a multiline literal in the preamble).
    // Don't assign permanent identities to guessed code.
    let separator = |(_, s): &(usize, &str)| s.trim_end() == "...";
    if lines.clone().filter(separator).count() != 1 {
        let t = token(0, text.len());
        let diagnostic = input.diagnostic(
            t,
            DiagnosticKind::Incomplete,
            "expected a single standalone ... before the Yumark manuscript",
        );
        if !text.is_empty() {
            input.tokens.push(t);
        }
        issues.push(Issue {
            diagnostic,
            tokens: 0..input.tokens.len(),
        });
        return (input, units, vec![], issues);
    }
    lines.find(separator);
    let mut cursor = 0;
    while let Some((start, first)) = lines.next() {
        if first.trim().is_empty() {
            continue;
        }
        if input.tokens.len() + 2 >= MAX_TOKENS {
            let t = token(cursor, text.len());
            let i = input.tokens.len();
            input.tokens.push(t);
            issues.push(Issue {
                diagnostic: input.diagnostic(
                    t,
                    DiagnosticKind::Limit,
                    "Yumark source slice limit exceeded",
                ),
                tokens: i..i + 1,
            });
            cursor = text.len();
            break;
        }
        let mut end = start + first.len();
        let mut error = None;
        let heading = heading(first);
        let mut annotations = std::collections::BTreeMap::new();
        let kind = if heading.is_some() {
            UnitKind::Heading
        } else if let Some(rest) = first.strip_prefix("$$") {
            annotations.insert(DISPLAY.into(), json!(true));
            if !ends_display(rest) {
                loop {
                    let Some((offset, line)) = lines.next() else {
                        error = Some("unterminated Yumark display math");
                        break;
                    };
                    end = offset + line.len();
                    if ends_display(line) {
                        break;
                    }
                }
            }
            UnitKind::Paragraph
        } else {
            let (kind, label) = command(first).unwrap_or((UnitKind::Paragraph, None));
            let mut balance = Balance::default();
            balance.line(first);
            while let Some(&(offset, next)) = lines.peek() {
                let need_body = kind != UnitKind::Paragraph && !balance.body;
                if balance.braces == 0 && !balance.quoted {
                    if need_body {
                        if !next.trim_start().starts_with('{') {
                            break;
                        }
                    } else if kind != UnitKind::Paragraph || boundary(next) {
                        break;
                    }
                }
                lines.next();
                end = offset + next.len();
                balance.line(next);
            }
            if balance.braces != 0
                || balance.extra_close
                || balance.quoted
                || (kind != UnitKind::Paragraph && !balance.body)
            {
                error = Some("incomplete or unsupported Yumark block");
            }
            if kind == UnitKind::Proof {
                let prev = units
                    .len()
                    .checked_sub(1)
                    .filter(|&i| units[i].kind == UnitKind::Theorem);
                annotations.insert(
                    PROOF_HINTS.into(),
                    json!({"adjacent_theorem":prev, "ref_keys":[]}),
                );
            } else if let Some(label) = label {
                let key = if kind == UnitKind::Figure {
                    FIGURE_LABELS
                } else {
                    THEOREM_LABELS
                };
                annotations.insert(key.into(), json!([label]));
            }
            kind
        };
        if start > cursor {
            input.tokens.push(token(cursor, start));
        }
        cursor = end;
        let i = input.tokens.len();
        let t = token(start, cursor);
        input.tokens.push(t);
        if let Some(message) = error {
            issues.push(Issue {
                diagnostic: input.diagnostic(t, DiagnosticKind::Incomplete, message),
                tokens: i..i + 1,
            });
        }
        units.push(ScannedUnit {
            kind,
            annotations,
            tokens: i..i + 1,
            nested_blocks: Vec::new(),
            heading,
        });
    }
    if cursor < text.len() {
        input.tokens.push(token(cursor, text.len()));
    }
    (input, units, Vec::new(), issues)
}
