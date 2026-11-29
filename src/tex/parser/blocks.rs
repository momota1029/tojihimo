use std::collections::BTreeMap;

use serde_json::json;

use crate::{NestedBlockKind, UnitKind};

use super::{Environment, Parser};
use crate::tex::{
    ProofHints, ScannedNestedBlock, ScannedUnit, Severity, FIGURE_LABELS, PROOF_HINTS,
    THEOREM_LABELS,
};

pub(super) struct Block {
    kind: UnitKind,
    start: usize,
    pub(super) labels: Vec<String>,
    title: Option<String>,
    ref_keys: Vec<String>,
    adjacent_theorem: Option<usize>,
    children: Vec<FinishedBlock>,
}

struct FinishedBlock {
    block: Block,
    env: Environment,
    end: usize,
    closed: bool,
}

impl Parser {
    pub(super) fn tracks_environment(&self, kind: UnitKind, opaque: bool) -> bool {
        !opaque && (self.is_outer() || (!self.blocks.is_empty() && kind != UnitKind::Figure))
    }

    pub(super) fn begin_block(&mut self, kind: UnitKind, start: usize) {
        let nested = !self.blocks.is_empty();
        if !nested {
            self.finish_paragraph();
        }
        let mut block = Block {
            kind,
            start,
            labels: Vec::new(),
            title: None,
            ref_keys: Vec::new(),
            adjacent_theorem: self.adjacent_theorem.take(),
            children: Vec::new(),
        };
        if kind != UnitKind::Figure {
            if let Err(error) = self.read_block_title(&mut block, nested) {
                self.issue(error, start..self.input.tokens.len());
            }
        }
        self.blocks.push(block);
    }

    fn read_block_title(
        &mut self,
        block: &mut Block,
        nested: bool,
    ) -> Result<(), super::TexDiagnostic> {
        if let Some(title) = self.optional_argument()? {
            if nested {
                block.title = Some(
                    self.input.tokens[title.clone()]
                        .iter()
                        .map(|&token| self.input.text(token))
                        .collect(),
                );
            }
            if block.kind == UnitKind::Theorem || nested {
                block.labels = self.title_keys(title.clone(), true)?;
            }
            if block.kind == UnitKind::Proof {
                block.ref_keys = self.title_keys(title, false)?;
            }
        }
        Ok(())
    }

    pub(super) fn closes_block(&self, env: &Environment) -> bool {
        self.blocks
            .last()
            .is_some_and(|block| block.start == env.start)
    }

    pub(super) fn finish_block(&mut self, env: Environment, end: usize, closed: bool) {
        let block = self.blocks.pop().expect("closing a tracked environment");
        let finished = FinishedBlock {
            block,
            env,
            end,
            closed,
        };
        if let Some(parent) = self.blocks.last_mut() {
            parent.children.push(finished);
        } else {
            self.emit_block(finished, false);
        }
    }

    fn emit_block(&mut self, finished: FinishedBlock, promoted: bool) {
        let FinishedBlock {
            mut block,
            env,
            end,
            closed,
        } = finished;
        let children = std::mem::take(&mut block.children);
        if closed {
            let mut nested_blocks = Vec::new();
            for child in children {
                self.append_nested(child, &mut nested_blocks);
            }
            self.emit_unit(block, end, true, promoted, nested_blocks);
        } else {
            // An opener without a matching close cannot establish the nesting.
            // Recover a later tracked environment as the start of its own unit.
            let end = children.first().map_or(end, |child| child.block.start);
            self.report_unclosed_block(&env, end, promoted);
            self.emit_unit(block, end, false, promoted, Vec::new());
            for child in children {
                self.emit_block(child, true);
            }
        }
    }

    fn append_nested(&mut self, finished: FinishedBlock, siblings: &mut Vec<ScannedNestedBlock>) {
        let FinishedBlock {
            block,
            env,
            end,
            closed,
        } = finished;
        if !closed {
            let affected = block
                .children
                .first()
                .map_or(end, |child| child.block.start);
            self.report_unclosed_block(&env, affected, true);
            for child in block.children {
                self.append_nested(child, siblings);
            }
            return;
        }

        let kind = match block.kind {
            UnitKind::Theorem => NestedBlockKind::Theorem,
            UnitKind::Proof => NestedBlockKind::Proof,
            _ => unreachable!("only theorem-like environments and proofs can be nested"),
        };
        let index = siblings.len();
        if kind == NestedBlockKind::Proof {
            if let Some(previous) = siblings.last_mut().filter(|previous| {
                previous.kind == NestedBlockKind::Theorem
                    && self.only_trivia(previous.tokens.end, block.start)
            }) {
                previous.adjacent_proof = Some(index);
            }
        }
        let mut children = Vec::new();
        for child in block.children {
            self.append_nested(child, &mut children);
        }
        siblings.push(ScannedNestedBlock {
            environment: env.name,
            kind,
            title: block.title,
            labels: block.labels,
            tokens: block.start..end,
            children,
            adjacent_proof: None,
        });
    }

    fn report_unclosed_block(&mut self, env: &Environment, end: usize, nested: bool) {
        let mut issue = self.incomplete(env.open, format!("unclosed {} environment", env.name));
        if nested {
            issue.severity = Severity::Warning;
        }
        self.issue(issue, env.start..end);
    }

    fn only_trivia(&self, start: usize, end: usize) -> bool {
        self.input.tokens[start..end]
            .iter()
            .all(|token| token.kind.is_trivia())
    }

    fn emit_unit(
        &mut self,
        block: Block,
        end: usize,
        closed: bool,
        promoted: bool,
        nested_blocks: Vec<ScannedNestedBlock>,
    ) {
        let adjacent_theorem = if promoted {
            self.adjacent_theorem
                .take()
                .filter(|&index| self.only_trivia(self.units[index].tokens.end, block.start))
        } else {
            block.adjacent_theorem
        };
        let mut annotations = BTreeMap::new();
        match block.kind {
            UnitKind::Theorem => {
                annotations.insert(THEOREM_LABELS.into(), json!(block.labels));
                if closed {
                    self.adjacent_theorem = Some(self.units.len());
                }
            }
            UnitKind::Proof => {
                annotations.insert(
                    PROOF_HINTS.into(),
                    json!(ProofHints {
                        ref_keys: block.ref_keys,
                        adjacent_theorem,
                    }),
                );
            }
            UnitKind::Figure => {
                annotations.insert(FIGURE_LABELS.into(), json!(block.labels));
            }
            UnitKind::Paragraph | UnitKind::Heading => {
                unreachable!("paragraphs and headings do not have a block")
            }
        }
        self.units.push(ScannedUnit {
            kind: block.kind,
            tokens: block.start..end,
            annotations,
            nested_blocks,
            heading: None,
        });
    }
}
