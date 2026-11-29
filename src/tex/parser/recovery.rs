use std::ops::Range;

use super::{Parser, TexDiagnostic};
use crate::tex::Issue;

impl Parser {
    pub(super) fn issue(&mut self, diagnostic: TexDiagnostic, tokens: Range<usize>) {
        self.issues.push(Issue { diagnostic, tokens });
        self.adjacent_theorem = None;
    }

    pub(super) fn document_depth(&self) -> usize {
        usize::from(
            self.environments
                .first()
                .is_some_and(|env| env.name == "document"),
        )
    }

    pub(super) fn blank_line(&mut self, end: usize) {
        self.separated = true;
        if !self.groups.is_empty() && !self.input.can_close_groups(self.groups.len()) {
            self.recover_groups(0, end);
            while !self.math.is_empty() {
                self.recover_math(end);
            }
        }
        if self.is_outer() || self.at_frame_scope() {
            self.finish_paragraph();
        }
    }

    pub(super) fn recover_groups(&mut self, depth: usize, end: usize) {
        if let Some(group) = self.groups.get(depth) {
            let issue = self.incomplete(group.open, "unclosed brace group");
            let affected = group.start..end;
            while self
                .math
                .last()
                .is_some_and(|math| math.group_depth > depth)
            {
                self.recover_math(end);
            }
            self.groups.truncate(depth);
            self.issue(issue, affected);
        }
    }

    pub(super) fn recover_math(&mut self, end: usize) {
        if let Some(math) = self.math.pop() {
            let issue = self.incomplete(
                math.open,
                format!("unclosed math, expected {}", math.closing),
            );
            self.issue(issue, math.start..end);
        }
    }

    pub(super) fn recover_structure(&mut self, end: usize, keep: usize) {
        self.recover_groups(0, end);
        while !self.math.is_empty() {
            self.recover_math(end);
        }
        self.recover_environments(end, keep);
    }

    pub(super) fn recover_environments(&mut self, end: usize, keep: usize) {
        while self.environments.len() > keep {
            let env = self.environments.pop().expect("environment to recover");
            if env.opaque {
                continue;
            }
            if self.closes_block(&env) {
                self.finish_block(env, end, false);
                continue;
            }
            let issue = self.incomplete(env.open, format!("unclosed {} environment", env.name));
            // The document wrapper has no tracked unit. Its missing end does not
            // make every otherwise well-formed body unit uncertain.
            let affected = if env.name == "document" {
                env.start + 1
            } else {
                end
            };
            self.issue(issue, env.start..affected);
        }
    }
}
