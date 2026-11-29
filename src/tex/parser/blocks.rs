use std::collections::BTreeMap;
use std::ops::Range;

use serde_json::json;

use crate::{NestedBlockKind, UnitKind};

use super::{Environment, Parser};
use crate::tex::{
    Frame, ProofHintRecord, ProofHints, ScannedNestedBlock, ScannedUnit, Severity, FIGURE_LABELS,
    FRAME, PROOF_HINTS, THEOREM_LABELS,
};

pub(super) struct Block {
    pub(super) kind: UnitKind,
    start: usize,
    pub(super) labels: Vec<String>,
    title: Option<String>,
    pub(super) frame: Option<Frame>,
    ref_groups: Vec<Vec<String>>,
    unparsed_reference: bool,
    adjacent_theorem: Option<usize>,
    children: Vec<Child>,
}

enum Child {
    Environment(Box<FinishedBlock>),
    Paragraph(Range<usize>),
}

impl Child {
    fn start(&self) -> usize {
        match self {
            Self::Environment(child) => child.block.start,
            Self::Paragraph(tokens) => tokens.start,
        }
    }
}

struct FinishedBlock {
    block: Block,
    env: Environment,
    end: usize,
    closed: bool,
}

impl Parser {
    pub(super) fn tracks_environment(&self, kind: UnitKind, opaque: bool) -> bool {
        !opaque
            && (self.is_outer()
                || match kind {
                    UnitKind::Theorem | UnitKind::Proof => !self.blocks.is_empty(),
                    UnitKind::Figure => self.in_frame(),
                    _ => false,
                })
    }

    pub(super) fn begin_block(&mut self, kind: UnitKind, start: usize) {
        let nested = !self.blocks.is_empty();
        if !nested || self.at_frame_block() {
            self.finish_paragraph();
        }
        let mut block = Block {
            kind,
            start,
            labels: Vec::new(),
            title: None,
            frame: (kind == UnitKind::Frame).then(Frame::default),
            ref_groups: Vec::new(),
            unparsed_reference: false,
            adjacent_theorem: self.adjacent_theorem.take(),
            children: Vec::new(),
        };
        if matches!(kind, UnitKind::Theorem | UnitKind::Proof) {
            if let Err(error) = self.read_block_title(&mut block, nested) {
                block.unparsed_reference = kind == UnitKind::Proof;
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
                let mut labels = Vec::new();
                self.title_key_groups(title.clone(), true, &mut labels)?;
                block.labels = labels.into_iter().flatten().collect();
            }
            if block.kind == UnitKind::Proof {
                self.title_key_groups(title, false, &mut block.ref_groups)?;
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
        if self.at_frame_block() {
            self.finish_paragraph();
        }
        let block = self.blocks.pop().expect("closing a tracked environment");
        let finished = FinishedBlock {
            block,
            env,
            end,
            closed,
        };
        if let Some(parent) = self.blocks.last_mut() {
            parent.children.push(Child::Environment(Box::new(finished)));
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
                self.append_child(child, &mut nested_blocks);
            }
            self.emit_unit(block, end, true, promoted, nested_blocks);
        } else {
            // An opener without a matching close cannot establish the nesting.
            // Recover a later tracked environment as the start of its own unit.
            let end = children.first().map_or(end, Child::start);
            self.report_unclosed_block(&env, end, promoted);
            self.emit_unit(block, end, false, promoted, Vec::new());
            for child in children {
                match child {
                    Child::Environment(child) => self.emit_block(*child, true),
                    Child::Paragraph(tokens) => self.emit_paragraph(tokens),
                }
            }
        }
    }

    pub(super) fn finish_frame_paragraph(&mut self, tokens: Range<usize>) {
        self.blocks
            .last_mut()
            .unwrap()
            .children
            .push(Child::Paragraph(tokens));
    }

    fn append_child(&mut self, child: Child, siblings: &mut Vec<ScannedNestedBlock>) {
        match child {
            Child::Environment(child) => self.append_nested(*child, siblings),
            Child::Paragraph(tokens) => siblings.push(ScannedNestedBlock {
                kind: NestedBlockKind::Paragraph,
                environment: "paragraph".into(),
                title: None,
                labels: Vec::new(),
                tokens,
                children: Vec::new(),
                adjacent_proof: None,
            }),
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
            let affected = block.children.first().map_or(end, Child::start);
            self.report_unclosed_block(&env, affected, true);
            for child in block.children {
                self.append_child(child, siblings);
            }
            return;
        }

        let kind = match block.kind {
            UnitKind::Theorem => NestedBlockKind::Theorem,
            UnitKind::Proof => NestedBlockKind::Proof,
            UnitKind::Figure => NestedBlockKind::Figure,
            _ => unreachable!("only tracked inner environments can be nested"),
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
            self.append_child(child, &mut children);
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
            self.adjacent_theorem.take()
        } else {
            block.adjacent_theorem
        }
        .filter(|&index| self.only_trivia(self.units[index].tokens.end, block.start));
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
                    json!(ProofHintRecord {
                        unparsed_reference: block.unparsed_reference,
                        lists: block
                            .ref_groups
                            .iter()
                            .filter(|keys| keys.len() > 1)
                            .cloned()
                            .collect(),
                        hints: ProofHints {
                            ref_keys: block.ref_groups.into_iter().flatten().collect(),
                            adjacent_theorem,
                        },
                    }),
                );
            }
            UnitKind::Figure => {
                annotations.insert(FIGURE_LABELS.into(), json!(block.labels));
            }
            UnitKind::Frame => {
                let mut frame = block.frame.expect("frame metadata");
                frame.labels.extend(block.labels);
                annotations.insert(FRAME.into(), json!(frame));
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
