use std::collections::BTreeMap;
use std::ops::Range;

use serde_json::json;

use super::{is_verbatim_environment, Environment, Kind, Parser, TexDiagnostic, Token};
use crate::tex::{ScannedUnit, FIGURE_LABELS};
use crate::UnitKind;

pub(super) struct StandaloneDiagram {
    start: usize,
    child_diagram: Option<Range<usize>>,
    pub(super) end: Option<usize>,
    pub(super) keys: Vec<String>,
}

pub(super) fn is_tikz(name: &str) -> bool {
    matches!(name, "tikzpicture" | "tikzcd")
}

impl Parser {
    pub(super) fn in_tikz(&self) -> bool {
        self.environments
            .last()
            .is_some_and(|env| is_tikz(&env.name))
    }

    pub(super) fn tikz_step(&mut self, token: Token, start: usize) -> Result<(), TexDiagnostic> {
        if token.kind != Kind::Command || !matches!(self.input.text(token), "\\begin" | "\\end") {
            return self.opaque_environment_step(token, start);
        }
        let opening = self.input.text(token) == "\\begin";
        if self.input.peek_environment_name().is_some_and(|name| {
            (opening && (is_tikz(name) || is_verbatim_environment(name)))
                || (!opening && self.environments.iter().any(|env| env.name == name))
        }) {
            return self.environment(token, start, opening);
        }
        self.body(start);
        Ok(())
    }

    pub(super) fn start_diagram(&mut self, start: usize, name: &str) {
        if (is_tikz(name) || name == "center") && self.is_outer() && self.paragraph.is_none() {
            self.diagram = Some(StandaloneDiagram {
                start,
                child_diagram: None,
                end: None,
                keys: Vec::new(),
            });
        }
    }

    pub(super) fn close_diagram(&mut self, env: &Environment, end_command: usize) {
        let Some(diagram) = self.diagram.as_mut() else {
            return;
        };
        let end = self.input.tokens.len();
        if diagram.start == env.start {
            let sole_child = diagram.child_diagram.as_ref().is_some_and(|child| {
                self.input.tokens[env.content_start..child.start]
                    .iter()
                    .chain(&self.input.tokens[child.end..end_command])
                    .all(|token| token.kind.is_trivia())
            });
            if is_tikz(&env.name) || sole_child {
                diagram.end = Some(end);
            } else {
                self.diagram = None;
            }
        } else if is_tikz(&env.name)
            && self
                .environments
                .last()
                .is_some_and(|parent| parent.start == diagram.start)
        {
            diagram.child_diagram = Some(env.start..end);
        }
    }

    pub(super) fn finish_standalone_diagram(&mut self) {
        let Some(diagram) = self.diagram.take() else {
            return;
        };
        if let Some(end) = diagram.end {
            let tokens = diagram.start..end;
            if self.paragraph.as_ref() == Some(&tokens) {
                self.paragraph = None;
                self.units.push(ScannedUnit {
                    kind: UnitKind::Figure,
                    tokens,
                    annotations: BTreeMap::from([(FIGURE_LABELS.into(), json!(diagram.keys))]),
                    nested_blocks: Vec::new(),
                    heading: None,
                });
            }
        }
    }
}
