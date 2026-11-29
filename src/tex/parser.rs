mod blocks;
mod diagrams;
mod frames;
mod opaque;
mod recovery;

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;

use crate::nested::MAX_ENVIRONMENTS;
use crate::{Heading, HeadingLevel, UnitKind};

use self::blocks::Block;
use self::diagrams::{is_tikz, StandaloneDiagram};
use super::input::{Input, Kind, Token};
use super::{DiagnosticKind, Issue, ScannedUnit, Severity, TexDiagnostic};

const THEOREM_NAMES: &[&str] = &[
    "theorem",
    "lemma",
    "proposition",
    "corollary",
    "definition",
    "remark",
    "example",
    "conjecture",
    "axiom",
];

struct Environment {
    name: String,
    open: Token,
    start: usize,
    group_depth: usize,
    content_start: usize,
    opaque: bool,
}

struct Math {
    closing: &'static str,
    open: Token,
    start: usize,
    group_depth: usize,
    environment_depth: usize,
}

struct Group {
    open: Token,
    start: usize,
    text_depth: usize,
}

struct Parser {
    input: Input,
    units: Vec<ScannedUnit>,
    appendix_markers: Vec<usize>,
    heading_accepts_label: bool,
    paragraph: Option<Range<usize>>,
    adjacent_theorem: Option<usize>,
    blocks: Vec<Block>,
    diagram: Option<StandaloneDiagram>,
    environments: Vec<Environment>,
    groups: Vec<Group>,
    math: Vec<Math>,
    theorem_names: HashSet<String>,
    conditionals: HashSet<String>,
    document_class: Option<(Token, usize)>,
    separated: bool,
    issues: Vec<Issue>,
    document_started: bool,
    document_ended: bool,
}

pub(super) fn parse(input: Input) -> (Input, Vec<ScannedUnit>, Vec<usize>, Vec<Issue>) {
    let mut parser = Parser {
        input,
        units: Vec::new(),
        appendix_markers: Vec::new(),
        heading_accepts_label: false,
        paragraph: None,
        adjacent_theorem: None,
        blocks: Vec::new(),
        diagram: None,
        environments: Vec::new(),
        groups: Vec::new(),
        math: Vec::new(),
        theorem_names: THEOREM_NAMES.iter().map(|name| (*name).into()).collect(),
        conditionals: HashSet::new(),
        document_class: None,
        separated: false,
        issues: Vec::new(),
        document_started: false,
        document_ended: false,
    };
    parser.run();
    (
        parser.input,
        parser.units,
        parser.appendix_markers,
        parser.issues,
    )
}

impl Parser {
    fn run(&mut self) {
        while !self.document_ended {
            let start = self.input.tokens.len();
            let token = match self.input.bump() {
                Ok(Some(token)) => token,
                Ok(None) => break,
                Err(error) => {
                    let affected = self.paragraph.as_ref().map_or(start, |range| range.start);
                    self.issue(error, affected..start);
                    break;
                }
            };
            if !token.kind.is_trivia()
                && token.kind != Kind::IncludeEnd
                && !(token.kind == Kind::Command
                    && matches!(self.input.text(token), "\\label" | "\\input" | "\\include"))
            {
                self.heading_accepts_label = false;
            }
            if let Err(error) = self.step(token, start) {
                self.heading_accepts_label = false;
                if self.paragraph.is_some() || matches!(token.kind, Kind::CloseBrace | Kind::Dollar)
                {
                    self.body(start);
                }
                self.issue(error, start..self.input.tokens.len());
            }
            if !token.kind.is_trivia()
                && token.kind != Kind::IncludeEnd
                && self.input.tokens.len() > start
            {
                self.separated = false;
            }
        }
        let end = self.input.tokens.len();
        self.recover_structure(end, 0);
        if let Some((site, start)) = self.document_class.filter(|_| !self.document_started) {
            let diagnostic = self.incomplete(site, "missing \\begin{document}");
            self.issue(diagnostic, start..start + 1);
        }
        self.finish_paragraph();
    }

    fn step(&mut self, token: Token, start: usize) -> Result<(), TexDiagnostic> {
        if self.in_tikz() && token.kind != Kind::IncludeEnd {
            return self.tikz_step(token, start);
        }
        if self.environments.last().is_some_and(|env| env.opaque) && token.kind != Kind::IncludeEnd
        {
            return self.opaque_environment_step(token, start);
        }
        match token.kind {
            Kind::Command => self.command(token, start)?,
            Kind::IncludeEnd => {
                self.recover_structure(start, self.document_depth());
                self.boundary();
                self.separated = false;
            }
            Kind::LineEnd { blank: true } => self.blank_line(start),
            kind if kind.is_trivia() => {}
            Kind::OpenBrace => {
                self.groups.push(Group {
                    open: token,
                    start,
                    text_depth: self.text_depth(),
                });
                self.body(start);
            }
            Kind::CloseBrace => {
                let depth = self.groups.len();
                let text_group = self.text_depth() == depth;
                if depth == 0
                    || (!text_group
                        && self
                            .active_math()
                            .is_some_and(|math| math.group_depth == depth))
                    || self
                        .environments
                        .last()
                        .is_some_and(|env| env.group_depth == self.groups.len())
                {
                    return Err(self.incomplete(token, "unmatched closing brace"));
                }
                if text_group && self.active_math().is_some() {
                    self.recover_math(start);
                }
                self.groups.pop();
                self.body(start);
            }
            Kind::Dollar => self.dollar(token, start)?,
            Kind::CaretNotation => {
                self.input.skip_line(token)?;
                self.body(start);
                return Err(self.unsupported(token, "TeX ^^ notation"));
            }
            Kind::TrailingBackslash => {
                return Err(self.incomplete(token, "incomplete control sequence"));
            }
            _ => self.body(start),
        }
        Ok(())
    }

    fn command(&mut self, token: Token, start: usize) -> Result<(), TexDiagnostic> {
        let name = self.input.text(token);
        if self.is_conditional(name) {
            let inline = self.paragraph.is_some() || !self.blocks.is_empty();
            let closed = self.skip_conditional()?;
            if inline {
                self.body(start);
            } else {
                self.adjacent_theorem = None;
            }
            return Err(if closed {
                self.unsupported(token, "TeX conditional kept opaque")
            } else {
                self.incomplete_opaque(
                    token,
                    format!(
                        "unterminated {} conditional, expected \\fi",
                        self.input.text(token)
                    ),
                )
            });
        }
        if let Some(level) = HeadingLevel::from_command(name) {
            return self.heading(token, start, level);
        }
        match name {
            "\\input" => self.input_command(token, start, false),
            "\\include" => self.input_command(token, start, true),
            "\\begin" | "\\end" => self.environment(token, start, name == "\\begin"),
            "\\newtheorem" => self.newtheorem(token),
            "\\documentclass" => {
                self.require_outer(token, "document class inside a group or environment")?;
                if self.document_started || self.document_class.is_some() {
                    return Err(self.unsupported(token, "unexpected \\documentclass"));
                }
                self.boundary();
                self.optional_argument()?;
                self.required_argument(token)?;
                self.document_class = Some((token, start));
                Ok(())
            }
            "\\label" => self.label(token, start),
            "\\frametitle" | "\\framesubtitle" if self.at_frame_scope() => {
                self.frame_title_command(token, name == "\\framesubtitle")
            }
            "\\againframe" => self.again_frame(token, start),
            "\\url" | "\\href" | "\\nolinkurl" => {
                self.input.skip_url(token)?;
                self.body(start);
                Ok(())
            }
            name if is_boundary(name) => {
                let paragraph_break = name == "\\par";
                let appendix = name == "\\appendix";
                if self.separated
                    && matches!(
                        name,
                        "\\appendix" | "\\frontmatter" | "\\mainmatter" | "\\backmatter"
                    )
                {
                    self.recover_structure(start, self.document_depth());
                }
                if paragraph_break && !self.groups.is_empty() {
                    self.blank_line(start);
                }
                if paragraph_break && self.at_frame_scope() {
                    self.finish_paragraph();
                    return Ok(());
                }
                if self.is_outer() {
                    self.boundary();
                    if appendix {
                        self.appendix_markers.push(start);
                    }
                } else {
                    self.body(start);
                }
                Ok(())
            }
            "\\(" => self.math_delimiter(token, start, "\\(", Some("\\)")),
            "\\[" => self.math_delimiter(token, start, "\\[", Some("\\]")),
            "\\)" => self.math_delimiter(token, start, "\\)", None),
            "\\]" => self.math_delimiter(token, start, "\\]", None),
            "\\tag" => {
                self.take_star()?;
                self.text_argument(start)
            }
            name if is_text_command(name) => self.text_argument(start),
            _ => self.opaque_command(token, start),
        }
    }

    fn heading(
        &mut self,
        token: Token,
        start: usize,
        level: HeadingLevel,
    ) -> Result<(), TexDiagnostic> {
        let mut heading = Heading {
            level,
            starred: false,
            short_title: None,
            title: None,
            labels: Vec::new(),
        };
        if self.in_frame()
            || (!self.blocks.is_empty()
                && matches!(level, HeadingLevel::Paragraph | HeadingLevel::Subparagraph))
        {
            let result = self.heading_arguments(token, &mut heading);
            self.body(start);
            return result;
        }
        if self.separated {
            self.recover_structure(start, self.document_depth());
        }
        if !self.is_outer() {
            self.body(start);
            return Err(self.unsupported(token, "section heading inside a group or environment"));
        }
        self.boundary();
        let result = self.heading_arguments(token, &mut heading);
        self.units.push(ScannedUnit {
            kind: UnitKind::Heading,
            tokens: start..self.input.tokens.len(),
            annotations: BTreeMap::new(),
            nested_blocks: Vec::new(),
            heading: Some(heading),
        });
        self.heading_accepts_label = result.is_ok();
        result
    }

    fn heading_arguments(
        &mut self,
        site: Token,
        heading: &mut Heading,
    ) -> Result<(), TexDiagnostic> {
        heading.starred = self.take_star()?;
        self.skip_trivia()?;
        if let Some(open) = self
            .input
            .peek()
            .filter(|token| token.kind == Kind::OpenBracket)
        {
            let range = self.delimited_argument(open, Kind::CloseBracket, true, true)?;
            heading.short_title = Some(self.argument_text(range));
        }
        self.skip_trivia()?;
        let Some(open) = self
            .input
            .peek()
            .filter(|token| token.kind == Kind::OpenBrace)
        else {
            return Err(self.incomplete(site, "expected a braced argument"));
        };
        let range = self.delimited_argument(open, Kind::CloseBrace, true, true)?;
        heading.title = Some(self.argument_text(range));
        Ok(())
    }

    fn argument_text(&self, range: Range<usize>) -> String {
        self.input.tokens[range]
            .iter()
            .map(|&token| self.input.text(token))
            .collect()
    }

    fn label(&mut self, token: Token, start: usize) -> Result<(), TexDiagnostic> {
        let keys = self
            .required_argument(token)
            .and_then(|argument| self.keys(token, argument, false));
        if self.heading_accepts_label {
            let unit = self.units.last_mut().expect("heading to attach label to");
            unit.tokens.end = self.input.tokens.len();
            unit.heading.as_mut().unwrap().labels.extend(keys?);
            return Ok(());
        }
        let mut keys = keys?;
        if let Some(block) = self.blocks.last_mut() {
            block.labels.append(&mut keys);
            if self.at_frame_block() && self.paragraph.is_some() {
                self.body(start);
            }
        } else if self.paragraph.is_some() {
            if let Some(diagram) = self
                .diagram
                .as_mut()
                .filter(|diagram| diagram.end.is_none())
            {
                diagram.keys.append(&mut keys);
            }
            self.body(start);
        } else {
            self.adjacent_theorem = None;
        }
        Ok(())
    }

    fn input_command(
        &mut self,
        site: Token,
        start: usize,
        include: bool,
    ) -> Result<(), TexDiagnostic> {
        let name = self.input_name(site, include)?;
        if !self.in_tikz() && (!self.groups.is_empty() || !self.math.is_empty()) {
            self.body(start);
            return Err(self.unsupported(site, "input inside a brace group or math delimiter"));
        }
        if include {
            self.require_outer(site, "\\include inside an environment or group")?;
            self.boundary();
        }
        if let Some(skipped) = self.input.expand(site, &name, include)? {
            self.issue(skipped, start..start);
        }
        self.input.tokens.truncate(start);
        Ok(())
    }

    fn input_name(&mut self, site: Token, include: bool) -> Result<String, TexDiagnostic> {
        while self
            .input
            .peek_local()
            .is_some_and(|token| is_argument_trivia(token.kind))
        {
            self.input.bump()?;
        }
        let Some(first) = self.input.peek_local() else {
            return Err(self.incomplete(site, "missing input filename"));
        };
        if first.kind == Kind::OpenBrace {
            self.input.bump()?;
            let start = self.input.tokens.len();
            let mut depth = 1;
            let mut invalid = None;
            while let Some(token) = self.input.peek_local() {
                if matches!(token.kind, Kind::LineEnd { blank: true }) {
                    break;
                }
                self.input.bump()?;
                match token.kind {
                    Kind::OpenBrace => {
                        depth += 1;
                        invalid.get_or_insert(token);
                    }
                    Kind::CloseBrace => {
                        depth -= 1;
                        if depth == 0 {
                            if let Some(bad) = invalid {
                                return Err(self.nonliteral_input(bad));
                            }
                            return self
                                .literal(site, start..self.input.tokens.len() - 1)
                                .map_err(|error| self.nonliteral_input_at(error));
                        }
                    }
                    Kind::Text | Kind::Space | Kind::LineEnd { .. } | Kind::Comment => {}
                    _ => {
                        invalid.get_or_insert(token);
                    }
                }
            }
            Err(self.incomplete(first, "unclosed input filename"))
        } else if first.kind == Kind::Text && !include {
            self.input.bump()?;
            if let Some(next) = self
                .input
                .peek_local()
                .filter(|token| !token.kind.is_trivia())
            {
                self.input.skip_line(site)?;
                return Err(self.nonliteral_input(next));
            }
            Ok(self.input.text(first).into())
        } else if matches!(first.kind, Kind::LineEnd { blank: true }) {
            Err(self.incomplete(site, "missing input filename"))
        } else {
            self.input.skip_line(site)?;
            Err(self.nonliteral_input(first))
        }
    }

    fn environment(
        &mut self,
        site: Token,
        start: usize,
        opening: bool,
    ) -> Result<(), TexDiagnostic> {
        let argument = self.required_argument(site)?;
        let name = self.literal(site, argument)?;
        if name.is_empty()
            || !name
                .chars()
                .all(|ch| ch.is_alphanumeric() || "-*@:_".contains(ch))
        {
            return Err(self.unsupported(site, format!("invalid environment name {name:?}")));
        }
        if is_verbatim_environment(&name) {
            if opening {
                let closed = self.input.skip_environment(site, &name)?;
                self.body(start);
                if !closed {
                    return Err(self.incomplete_opaque(
                        site,
                        format!("unterminated {name} environment, expected \\end{{{name}}}"),
                    ));
                }
            }
            return Err(self.unsupported(site, format!("{name} environment kept opaque")));
        }
        if opening {
            self.begin_environment(site, start, name)
        } else {
            self.end_environment(site, start, &name)
        }
    }

    fn begin_environment(
        &mut self,
        site: Token,
        start: usize,
        name: String,
    ) -> Result<(), TexDiagnostic> {
        if self.environments.len() == MAX_ENVIRONMENTS {
            return Err(self.input.diagnostic(
                site,
                DiagnosticKind::Limit,
                "environment nesting limit exceeded",
            ));
        }

        let kind = self.block_kind(&name);
        let enclosed_in_opaque = self.environments.last().is_some_and(|env| env.opaque);
        let unknown = name != "document"
            && kind.is_none()
            && !is_structural_environment(&name)
            && !(self.in_frame() && frames::is_frame_content_environment(&name));
        let opaque = unknown || enclosed_in_opaque;
        let tracked = kind.filter(|&kind| self.tracks_environment(kind, opaque));
        if name == "document" && !enclosed_in_opaque {
            self.require_outer(site, "document environment inside another structure")?;
            if self.document_started {
                return Err(self.unsupported(site, "second document environment"));
            }
            self.document_started = true;
            self.paragraph = None;
            self.diagram = None;
            self.units.clear();
            self.appendix_markers.clear();
            self.adjacent_theorem = None;
        } else if let Some(kind) = tracked {
            self.begin_block(kind, start);
        } else {
            self.start_diagram(start, &name);
            self.body(start);
        }
        if unknown && !enclosed_in_opaque {
            self.issue(
                self.unsupported(site, format!("{name} environment kept opaque")),
                start..self.input.tokens.len(),
            );
        }
        self.environments.push(Environment {
            name,
            open: site,
            start,
            group_depth: self.groups.len(),
            content_start: self.input.tokens.len(),
            opaque,
        });
        if tracked == Some(UnitKind::Frame) {
            self.frame_header(site)?;
        }
        Ok(())
    }

    fn block_kind(&self, name: &str) -> Option<UnitKind> {
        match name {
            "proof" => Some(UnitKind::Proof),
            "frame" => Some(UnitKind::Frame),
            "figure" | "figure*" | "table" | "table*" => Some(UnitKind::Figure),
            _ if self.theorem_names.contains(name) => Some(UnitKind::Theorem),
            _ => None,
        }
    }

    fn end_environment(
        &mut self,
        site: Token,
        start: usize,
        name: &str,
    ) -> Result<(), TexDiagnostic> {
        let Some(index) = self.environments.iter().rposition(|env| env.name == name) else {
            return Err(
                if name == "document"
                    || self.block_kind(name).is_some()
                    || is_structural_environment(name)
                {
                    self.incomplete(site, format!("unmatched \\end{{{name}}}"))
                } else {
                    self.unsupported(site, format!("unmatched \\end{{{name}}} kept opaque"))
                },
            );
        };
        while self
            .math
            .last()
            .is_some_and(|math| math.environment_depth > index)
        {
            self.recover_math(start);
        }
        self.recover_groups(self.environments[index].group_depth, start);
        self.recover_environments(start, index + 1);
        let env = self.environments.pop().expect("matched environment");
        if name == "document" && !env.opaque {
            self.boundary();
            self.document_ended = true;
        } else if self.closes_block(&env) {
            self.finish_block(env, self.input.tokens.len(), true);
        } else {
            self.body(start);
            self.close_diagram(&env, start);
        }
        Ok(())
    }

    fn newtheorem(&mut self, site: Token) -> Result<(), TexDiagnostic> {
        self.require_outer(site, "\\newtheorem inside a group or environment")?;
        if self.document_started {
            return Err(self.unsupported(site, "\\newtheorem inside document"));
        }
        self.boundary();
        self.take_star()?;
        let argument = self.required_argument(site)?;
        let name = self.literal(site, argument)?;
        if name.is_empty()
            || matches!(name.as_str(), "document" | "proof")
            || !name
                .chars()
                .all(|ch| ch.is_alphanumeric() || "-*@:_".contains(ch))
        {
            return Err(
                self.unsupported(site, format!("invalid theorem environment name {name:?}"))
            );
        }
        let shared_counter = self.optional_argument()?.is_some();
        self.required_argument(site)?;
        if !shared_counter {
            self.optional_argument()?;
        }
        self.theorem_names.insert(name);
        Ok(())
    }

    fn dollar(&mut self, token: Token, start: usize) -> Result<(), TexDiagnostic> {
        let inline = self.active_math().is_some_and(|math| math.closing == "$");
        let pair = !inline
            && self
                .input
                .peek_local()
                .is_some_and(|next| next.kind == Kind::Dollar);
        if pair {
            self.input.bump()?;
            self.math_delimiter(token, start, "$$", Some("$$"))
        } else {
            self.math_delimiter(token, start, "$", Some("$"))
        }
    }

    fn math_delimiter(
        &mut self,
        token: Token,
        start: usize,
        delimiter: &str,
        closing: Option<&'static str>,
    ) -> Result<(), TexDiagnostic> {
        if let Some(math) = self.active_math() {
            if delimiter != math.closing
                || math.group_depth != self.groups.len()
                || math.environment_depth != self.environments.len()
            {
                return Err(
                    self.incomplete(token, format!("expected math delimiter {}", math.closing))
                );
            }
            self.math.pop();
        } else if let Some(closing) = closing {
            self.math.push(Math {
                closing,
                open: token,
                start,
                group_depth: self.groups.len(),
                environment_depth: self.environments.len(),
            });
        } else {
            return Err(self.incomplete(token, format!("unmatched math delimiter {delimiter}")));
        }
        self.body(start);
        Ok(())
    }

    fn text_depth(&self) -> usize {
        self.groups.last().map_or(0, |group| group.text_depth)
    }

    fn active_math(&self) -> Option<&Math> {
        self.math
            .last()
            .filter(|math| math.group_depth >= self.text_depth())
    }

    fn text_argument(&mut self, start: usize) -> Result<(), TexDiagnostic> {
        self.skip_trivia()?;
        if let Some(open) = self
            .input
            .peek()
            .filter(|token| token.kind == Kind::OpenBrace)
        {
            let group_start = self.input.tokens.len();
            self.input.bump()?;
            self.groups.push(Group {
                open,
                start: group_start,
                text_depth: self.groups.len() + 1,
            });
        }
        self.body(start);
        Ok(())
    }

    fn skip_trivia(&mut self) -> Result<(), TexDiagnostic> {
        while self
            .input
            .peek()
            .is_some_and(|token| is_argument_trivia(token.kind))
        {
            self.input.bump()?;
        }
        Ok(())
    }

    fn take_star(&mut self) -> Result<bool, TexDiagnostic> {
        self.skip_trivia()?;
        let starred = self
            .input
            .peek()
            .is_some_and(|token| self.input.text(token) == "*");
        if starred {
            self.input.bump()?;
        }
        Ok(starred)
    }

    fn optional_argument(&mut self) -> Result<Option<Range<usize>>, TexDiagnostic> {
        self.skip_trivia()?;
        match self.input.peek() {
            Some(open) if open.kind == Kind::OpenBracket => {
                self.argument(open, Kind::CloseBracket).map(Some)
            }
            _ => Ok(None),
        }
    }

    fn required_argument(&mut self, site: Token) -> Result<Range<usize>, TexDiagnostic> {
        self.skip_trivia()?;
        match self.input.peek() {
            Some(open) if open.kind == Kind::OpenBrace => self.argument(open, Kind::CloseBrace),
            _ => Err(self.incomplete(site, "expected a braced argument")),
        }
    }

    fn argument(&mut self, open: Token, close: Kind) -> Result<Range<usize>, TexDiagnostic> {
        self.delimited_argument(open, close, true, false)
    }

    fn delimited_argument(
        &mut self,
        open: Token,
        close: Kind,
        stop_at_blank_line: bool,
        heading: bool,
    ) -> Result<Range<usize>, TexDiagnostic> {
        self.input.bump()?;
        let start = self.input.tokens.len();
        let mut nested = 0usize;
        while let Some(token) = self.input.peek() {
            if token.kind == Kind::IncludeEnd
                || (heading
                    && token.kind == Kind::Command
                    && (HeadingLevel::from_command(self.input.text(token)).is_some()
                        || matches!(self.input.text(token), "\\appendix" | "\\end" | "\\par"))
                    && self.input.at_line_start(token))
                || (stop_at_blank_line && token.kind == (Kind::LineEnd { blank: true }))
                || (close == Kind::CloseBracket
                    && nested == 0
                    && token.kind == Kind::Command
                    && matches!(self.input.text(token), "\\begin" | "\\end"))
            {
                break;
            }
            self.input.bump()?;
            match token.kind {
                kind if kind == close && nested == 0 => {
                    return Ok(start..self.input.tokens.len() - 1);
                }
                Kind::OpenBrace => nested += 1,
                Kind::CloseBrace if nested > 0 => nested -= 1,
                Kind::CloseBrace => break,
                Kind::Command => match self.input.text(token) {
                    "\\verb" | "\\Verb" | "\\lstinline" => self.input.skip_verb(token)?,
                    "\\url" | "\\href" | "\\nolinkurl" => self.input.skip_url(token)?,
                    _ => {}
                },
                _ => {}
            }
        }
        Err(self.incomplete(open, "unclosed argument"))
    }

    fn title_key_groups(
        &self,
        title: Range<usize>,
        labels: bool,
        groups: &mut Vec<Vec<String>>,
    ) -> Result<(), TexDiagnostic> {
        let mut title = self.input.tokens[title].iter().copied().peekable();
        let mut unresolved = None;
        while let Some(token) = title.next() {
            if token.kind != Kind::Command {
                continue;
            }
            let command = self.input.text(token);
            let multiple = match (labels, command) {
                (true, "\\label") | (false, "\\ref" | "\\autoref" | "\\nameref") => false,
                (false, "\\cref" | "\\Cref" | "\\labelcref" | "\\cpageref" | "\\Cpageref") => true,
                _ => continue,
            };
            let mut argument = title.clone();
            let keys = (|| {
                while argument.peek().is_some_and(|token| token.kind.is_trivia()) {
                    argument.next();
                }
                if !labels
                    && argument
                        .peek()
                        .is_some_and(|&part| self.input.text(part) == "*")
                {
                    argument.next();
                    while argument.peek().is_some_and(|token| token.kind.is_trivia()) {
                        argument.next();
                    }
                }
                if argument
                    .next()
                    .is_some_and(|part| part.kind == Kind::OpenBrace)
                {
                    let mut value = String::new();
                    for part in argument.by_ref() {
                        if part.kind == Kind::CloseBrace {
                            return self.split_keys(token, &value, multiple);
                        }
                        self.push_literal(token, part, &mut value)?;
                    }
                }
                Err(self.incomplete(token, format!("expected a braced argument for {command}")))
            })();
            match keys {
                Ok(keys) => {
                    groups.push(keys);
                    title = argument;
                }
                Err(error) if labels => return Err(error),
                Err(error) => {
                    unresolved.get_or_insert(error);
                }
            }
        }
        unresolved.map_or(Ok(()), Err)
    }

    fn literal(&self, site: Token, range: Range<usize>) -> Result<String, TexDiagnostic> {
        let mut value = String::new();
        for &part in &self.input.tokens[range] {
            self.push_literal(site, part, &mut value)?;
        }
        Ok(value.trim().into())
    }

    fn push_literal(
        &self,
        site: Token,
        part: Token,
        value: &mut String,
    ) -> Result<(), TexDiagnostic> {
        match part.kind {
            Kind::Text | Kind::Space | Kind::LineEnd { .. } => {
                value.push_str(self.input.text(part))
            }
            Kind::Comment => {}
            _ => return Err(self.unsupported(site, "expected a literal argument")),
        }
        Ok(())
    }

    fn keys(
        &self,
        site: Token,
        range: Range<usize>,
        multiple: bool,
    ) -> Result<Vec<String>, TexDiagnostic> {
        self.split_keys(site, &self.literal(site, range)?, multiple)
    }

    fn split_keys(
        &self,
        site: Token,
        value: &str,
        multiple: bool,
    ) -> Result<Vec<String>, TexDiagnostic> {
        let mut split = value.splitn(if multiple { usize::MAX } else { 1 }, ',');
        split.try_fold(Vec::new(), |mut keys, key| {
            let key = key.trim();
            if key.is_empty()
                || key
                    .chars()
                    .any(|ch| ch.is_whitespace() || ch.is_control() || "#^&~".contains(ch))
            {
                return Err(self.unsupported(site, "expected a nonempty literal label key"));
            }
            keys.push(key.into());
            Ok(keys)
        })
    }

    fn body(&mut self, start: usize) {
        if self.blocks.is_empty() || self.at_frame_block() {
            self.adjacent_theorem = None;
            let end = self.input.tokens.len();
            self.paragraph.get_or_insert(start..end).end = end;
        }
    }

    fn finish_paragraph(&mut self) {
        self.finish_standalone_diagram();
        if let Some(tokens) = self.paragraph.take() {
            if self.at_frame_block() {
                self.finish_frame_paragraph(tokens);
            } else {
                self.emit_paragraph(tokens);
            }
        }
    }

    fn emit_paragraph(&mut self, tokens: Range<usize>) {
        self.units.push(ScannedUnit {
            kind: UnitKind::Paragraph,
            tokens,
            annotations: BTreeMap::new(),
            nested_blocks: Vec::new(),
            heading: None,
        });
    }

    fn boundary(&mut self) {
        self.finish_paragraph();
        self.adjacent_theorem = None;
    }

    fn is_outer(&self) -> bool {
        self.groups.is_empty()
            && self.math.is_empty()
            && (self.environments.is_empty()
                || (self.environments.len() == 1 && self.environments[0].name == "document"))
    }

    fn require_outer(&self, site: Token, message: &str) -> Result<(), TexDiagnostic> {
        if self.is_outer() {
            Ok(())
        } else {
            Err(self.unsupported(site, message))
        }
    }

    fn incomplete(&self, site: Token, message: impl Into<String>) -> TexDiagnostic {
        self.input
            .diagnostic(site, DiagnosticKind::Incomplete, message)
    }

    fn incomplete_opaque(&self, site: Token, message: impl Into<String>) -> TexDiagnostic {
        let mut diagnostic = self.incomplete(site, message);
        diagnostic.severity = Severity::Warning;
        diagnostic
    }

    fn nonliteral_input(&self, site: Token) -> TexDiagnostic {
        self.nonliteral_input_at(self.unsupported(site, "nonliteral input filename"))
    }

    fn nonliteral_input_at(&self, mut diagnostic: TexDiagnostic) -> TexDiagnostic {
        diagnostic.severity = Severity::Warning;
        diagnostic.message = "nonliteral input filename".into();
        diagnostic
    }

    fn unsupported(&self, site: Token, message: impl Into<String>) -> TexDiagnostic {
        self.input
            .diagnostic(site, DiagnosticKind::Unsupported, message)
    }
}

fn is_argument_trivia(kind: Kind) -> bool {
    kind.is_trivia() && !matches!(kind, Kind::LineEnd { blank: true })
}

fn is_text_command(name: &str) -> bool {
    matches!(
        name,
        "\\text"
            | "\\textnormal"
            | "\\textrm"
            | "\\textsf"
            | "\\texttt"
            | "\\textup"
            | "\\textit"
            | "\\textsl"
            | "\\textsc"
            | "\\textbf"
            | "\\textmd"
            | "\\emph"
            | "\\mbox"
            | "\\hbox"
            | "\\vbox"
            | "\\vtop"
            | "\\intertext"
            | "\\shortintertext"
    )
}

fn is_boundary(name: &str) -> bool {
    matches!(
        name,
        "\\appendix"
            | "\\frontmatter"
            | "\\mainmatter"
            | "\\backmatter"
            | "\\maketitle"
            | "\\tableofcontents"
            | "\\par"
            | "\\newpage"
            | "\\clearpage"
            | "\\cleardoublepage"
    )
}

fn is_structural_environment(name: &str) -> bool {
    is_tikz(name)
        || matches!(
            name,
            "abstract"
                | "center"
                | "flushleft"
                | "flushright"
                | "itemize"
                | "enumerate"
                | "description"
                | "quote"
                | "quotation"
                | "verse"
                | "minipage"
                | "equation"
                | "equation*"
                | "align"
                | "align*"
                | "aligned"
                | "alignedat"
                | "alignat"
                | "alignat*"
                | "gather"
                | "gather*"
                | "gathered"
                | "multline"
                | "multline*"
                | "multlined"
                | "split"
                | "cases"
                | "eqnarray"
                | "eqnarray*"
                | "displaymath"
                | "math"
                | "array"
                | "matrix"
                | "pmatrix"
                | "bmatrix"
                | "Bmatrix"
                | "vmatrix"
                | "Vmatrix"
                | "smallmatrix"
                | "tabular"
                | "tabular*"
                | "tabularx"
                | "longtable"
                | "thebibliography"
        )
}

fn is_verbatim_environment(name: &str) -> bool {
    matches!(
        name,
        "verbatim"
            | "verbatim*"
            | "Verbatim"
            | "BVerbatim"
            | "LVerbatim"
            | "SaveVerbatim"
            | "lstlisting"
            | "minted"
            | "comment"
            | "filecontents"
            | "filecontents*"
            | "alltt"
            | "luacode"
            | "luacode*"
    )
}
