use std::ops::Range;

use crate::tex::Frame;
use crate::UnitKind;

use super::{Kind, Parser, TexDiagnostic, Token};

impl Parser {
    pub(super) fn in_frame(&self) -> bool {
        self.blocks
            .first()
            .is_some_and(|block| block.kind == UnitKind::Frame)
    }

    pub(super) fn at_frame_block(&self) -> bool {
        self.blocks
            .last()
            .is_some_and(|block| block.kind == UnitKind::Frame)
    }

    pub(super) fn at_frame_scope(&self) -> bool {
        self.at_frame_block()
            && self.groups.is_empty()
            && self.math.is_empty()
            && self
                .environments
                .last()
                .is_some_and(|env| env.name == "frame")
    }

    pub(super) fn frame_header(&mut self, site: Token) -> Result<(), TexDiagnostic> {
        self.skip_trivia()?;
        let overlay = self.input.frame_overlay(site)?;
        let options = self.optional_argument()?;
        let mut frame = Frame {
            overlay,
            options: options.clone().map(|range| self.argument_text(range)),
            ..Frame::default()
        };
        let mut fragile = false;
        if let Some(options) = options {
            for option in self.frame_options(options) {
                let (name, value) = option.split_once('=').unwrap_or((&option, ""));
                let value = value.trim();
                match name.trim() {
                    "fragile" | "containsverbatim" if value != "false" => fragile = true,
                    "label" => {
                        let literal = value
                            .strip_prefix('{')
                            .and_then(|value| value.strip_suffix('}'))
                            .unwrap_or(value)
                            .trim();
                        if !literal.is_empty()
                            && !literal.chars().any(|ch| {
                                ch.is_whitespace() || ch.is_control() || "\\{}[]$%#^&~".contains(ch)
                            })
                        {
                            frame.labels.push(literal.into());
                        }
                    }
                    _ => {}
                }
            }
        }
        let title = self.optional_frame_title();
        let subtitle = if matches!(&title, Ok(Some(_))) {
            self.optional_frame_title()
        } else {
            Ok(None)
        };
        frame.title = title.as_ref().ok().and_then(Clone::clone);
        frame.subtitle = subtitle.as_ref().ok().and_then(Clone::clone);
        *self.frame_metadata() = frame;
        if fragile {
            let closed = self.input.skip_environment(site, "frame")?;
            let env = self.environments.pop().expect("fragile frame environment");
            self.finish_block(env, self.input.tokens.len(), closed);
        }
        title.and(subtitle).map(|_| ())
    }

    fn optional_frame_title(&mut self) -> Result<Option<String>, TexDiagnostic> {
        self.skip_trivia()?;
        self.input
            .peek()
            .filter(|token| token.kind == Kind::OpenBrace)
            .map(|open| {
                self.argument(open, Kind::CloseBrace)
                    .map(|range| self.argument_text(range))
            })
            .transpose()
    }

    fn frame_options(&self, range: Range<usize>) -> Vec<String> {
        let mut options = Vec::new();
        let mut value = String::new();
        let mut depth = 0;
        for &token in &self.input.tokens[range] {
            match token.kind {
                Kind::Comment => continue,
                Kind::OpenBrace => depth += 1,
                Kind::CloseBrace => depth -= 1,
                Kind::Text if depth == 0 => {
                    let mut parts = self.input.text(token).split(',');
                    value.push_str(parts.next().unwrap_or_default());
                    for part in parts {
                        options.push(std::mem::take(&mut value));
                        value.push_str(part);
                    }
                    continue;
                }
                _ => {}
            }
            value.push_str(self.input.text(token));
        }
        options.push(value);
        options
    }

    pub(super) fn frame_title_command(
        &mut self,
        site: Token,
        subtitle: bool,
    ) -> Result<(), TexDiagnostic> {
        self.finish_paragraph();
        self.skip_trivia()?;
        self.input.frame_overlay(site)?;
        self.optional_argument()?;
        let range = self.required_argument(site)?;
        let title = Some(self.argument_text(range));
        let frame = self.frame_metadata();
        if subtitle {
            frame.subtitle = title;
        } else {
            frame.title = title;
        }
        Ok(())
    }

    pub(super) fn again_frame(&mut self, site: Token, start: usize) -> Result<(), TexDiagnostic> {
        self.skip_trivia()?;
        self.input.frame_overlay(site)?;
        self.optional_argument()?;
        self.required_argument(site)?;
        if self.is_outer() {
            self.boundary();
        } else {
            self.body(start);
        }
        Ok(())
    }

    fn frame_metadata(&mut self) -> &mut Frame {
        self.blocks
            .last_mut()
            .and_then(|block| block.frame.as_mut())
            .expect("tracked frame")
    }
}

pub(super) fn is_frame_content_environment(name: &str) -> bool {
    matches!(
        name,
        "block"
            | "alertblock"
            | "exampleblock"
            | "columns"
            | "column"
            | "onlyenv"
            | "uncoverenv"
            | "visibleenv"
            | "invisibleenv"
            | "altenv"
            | "overlayarea"
            | "overprint"
            | "beamercolorbox"
    )
}
