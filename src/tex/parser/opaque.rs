use super::{
    is_argument_trivia, is_verbatim_environment, Kind, Parser, Severity, TexDiagnostic, Token,
};

impl Parser {
    pub(super) fn opaque_environment_step(
        &mut self,
        token: Token,
        start: usize,
    ) -> Result<(), TexDiagnostic> {
        if token.kind != Kind::Command {
            if !token.kind.is_trivia() {
                self.body(start);
            }
            return Ok(());
        }
        match self.input.text(token) {
            "\\input" => return self.input_command(token, start, false),
            "\\label" => return self.label(token, start),
            "\\begin" | "\\end" => {
                let opening = self.input.text(token) == "\\begin";
                if self.input.peek_environment_name().is_some_and(|name| {
                    opening || self.environments.iter().any(|env| env.name == name)
                }) {
                    return self.environment(token, start, opening);
                }
            }
            name if self.is_conditional(name) => return self.command(token, start),
            "\\verb"
            | "\\Verb"
            | "\\lstinline"
            | "\\mintinline"
            | "\\newif"
            | "\\endinput"
            | "\\def"
            | "\\gdef"
            | "\\edef"
            | "\\xdef"
            | "\\let"
            | "\\futurelet"
            | "\\newcommand"
            | "\\renewcommand"
            | "\\providecommand"
            | "\\DeclareRobustCommand"
            | "\\newenvironment"
            | "\\renewenvironment"
            | "\\NewDocumentCommand"
            | "\\RenewDocumentCommand"
            | "\\DeclareDocumentCommand"
            | "\\ProvideDocumentCommand" => {
                return self.opaque_command(token, start);
            }
            "\\url" | "\\href" | "\\nolinkurl" => self.input.skip_url(token)?,
            _ => {}
        }
        self.body(start);
        Ok(())
    }

    pub(super) fn is_conditional(&self, name: &str) -> bool {
        matches!(
            name,
            "\\if"
                | "\\ifcat"
                | "\\ifnum"
                | "\\ifdim"
                | "\\ifodd"
                | "\\ifvmode"
                | "\\ifhmode"
                | "\\ifmmode"
                | "\\ifinner"
                | "\\ifvoid"
                | "\\ifhbox"
                | "\\ifvbox"
                | "\\ifx"
                | "\\ifeof"
                | "\\iftrue"
                | "\\iffalse"
                | "\\ifcase"
                | "\\ifdefined"
                | "\\ifcsname"
                | "\\iffontchar"
                | "\\ifincsname"
                | "\\ifprimitive"
                | "\\ifcondition"
                | "\\ifabsnum"
                | "\\ifabsdim"
                | "\\ifpdfprimitive"
                | "\\ifpdfabsnum"
                | "\\ifpdfabsdim"
        ) || self.conditionals.contains(name)
    }

    pub(super) fn skip_conditional(&mut self) -> Result<bool, TexDiagnostic> {
        let mut depth = 1;
        while let Some(token) = self
            .input
            .peek()
            .filter(|token| token.kind != Kind::IncludeEnd)
        {
            self.input.bump()?;
            if token.kind == Kind::Command {
                let name = self.input.text(token);
                if self.is_conditional(name) {
                    depth += 1;
                } else if name == "\\fi" {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(true);
                    }
                } else if matches!(name, "\\verb" | "\\Verb" | "\\lstinline") {
                    self.input.skip_verb(token)?;
                } else if name == "\\begin" {
                    if let Some(name) = self
                        .input
                        .peek_environment_name()
                        .filter(|name| is_verbatim_environment(name))
                    {
                        let name = name.to_owned();
                        self.required_argument(token)?;
                        self.input.skip_environment(token, &name)?;
                    }
                }
            }
        }
        Ok(false)
    }

    pub(super) fn opaque_command(
        &mut self,
        token: Token,
        start: usize,
    ) -> Result<(), TexDiagnostic> {
        let name = self.input.text(token);
        match name {
            "\\newif" => {
                self.skip_trivia()?;
                if let Some(next) = self.input.peek().filter(|next| next.kind == Kind::Command) {
                    let conditional = self.input.text(next);
                    if conditional.starts_with("\\if")
                        && conditional.len() > 3
                        && conditional != "\\iff"
                    {
                        self.conditionals.insert(conditional.into());
                        self.input.bump()?;
                    }
                }
            }
            "\\verb" | "\\Verb" | "\\lstinline" => self.input.skip_verb(token)?,
            "\\mintinline" => self.input.skip_line(token)?,
            "\\def" | "\\gdef" | "\\edef" | "\\xdef" => self.skip_definition()?,
            "\\let" | "\\futurelet" => self.skip_assignment()?,
            "\\string" | "\\noexpand" => {
                self.skip_trivia()?;
                if self
                    .input
                    .peek_local()
                    .is_some_and(|next| !next.kind.is_trivia())
                {
                    self.input.bump()?;
                }
            }
            "\\newcommand" | "\\renewcommand" | "\\providecommand" | "\\DeclareRobustCommand" => {
                self.take_star()?;
                if self
                    .input
                    .peek()
                    .is_some_and(|next| next.kind == Kind::Command)
                {
                    self.input.bump()?;
                } else {
                    self.required_argument(token)?;
                }
                self.optional_argument()?;
                self.optional_argument()?;
                self.replacement_text(token)?;
            }
            "\\newenvironment" | "\\renewenvironment" => {
                self.take_star()?;
                self.required_argument(token)?;
                self.optional_argument()?;
                self.optional_argument()?;
                self.replacement_text(token)?;
                self.replacement_text(token)?;
            }
            "\\NewDocumentCommand"
            | "\\RenewDocumentCommand"
            | "\\DeclareDocumentCommand"
            | "\\ProvideDocumentCommand" => {
                self.skip_trivia()?;
                if self
                    .input
                    .peek()
                    .is_some_and(|next| next.kind == Kind::Command)
                {
                    self.input.bump()?;
                } else {
                    self.required_argument(token)?;
                }
                self.required_argument(token)?;
                self.replacement_text(token)?;
            }
            "\\endinput" => self.input.skip_file(token)?,
            "\\catcode" | "\\makeatletter" | "\\makeatother" | "\\ExplSyntaxOn"
            | "\\ExplSyntaxOff" => {
                let warn = name == "\\catcode"
                    || (matches!(name, "\\makeatletter" | "\\ExplSyntaxOn")
                        && (self.document_started || self.document_class.is_none()));
                match name {
                    "\\catcode" => self.input.skip_line(token)?,
                    "\\makeatletter" | "\\makeatother" => {
                        self.input.set_at_letter(name == "\\makeatletter")
                    }
                    _ => self.input.set_expl_syntax(name == "\\ExplSyntaxOn"),
                }
                self.body(start);
                let mut diagnostic =
                    self.unsupported(token, "TeX category-code change kept opaque");
                if warn {
                    diagnostic.severity = Severity::Warning;
                }
                return Err(diagnostic);
            }
            name if is_quiet_command(name) => {
                self.body(start);
                return Ok(());
            }
            _ => {}
        }
        self.body(start);
        Err(self.unsupported(token, format!("{} kept opaque", self.input.text(token))))
    }

    fn replacement_text(&mut self, site: Token) -> Result<(), TexDiagnostic> {
        self.skip_trivia()?;
        match self.input.peek() {
            Some(open) if open.kind == Kind::OpenBrace => {
                self.delimited_argument(open, Kind::CloseBrace, false, false)?;
                Ok(())
            }
            _ => Err(self.incomplete(site, "expected a braced replacement text")),
        }
    }

    fn skip_definition(&mut self) -> Result<(), TexDiagnostic> {
        while let Some(token) = self.input.peek_local() {
            match token.kind {
                Kind::OpenBrace => {
                    self.delimited_argument(token, Kind::CloseBrace, false, false)?;
                    break;
                }
                Kind::LineEnd { blank: true } => break,
                Kind::Command if matches!(self.input.text(token), "\\begin" | "\\end") => break,
                _ => {
                    self.input.bump()?;
                }
            }
        }
        Ok(())
    }

    fn skip_assignment(&mut self) -> Result<(), TexDiagnostic> {
        for part in 0..2 {
            while self
                .input
                .peek_local()
                .is_some_and(|next| is_argument_trivia(next.kind))
            {
                self.input.bump()?;
            }
            if part == 1
                && self
                    .input
                    .peek_local()
                    .is_some_and(|next| self.input.text(next) == "=")
            {
                self.input.bump()?;
                self.skip_trivia()?;
            }
            if self
                .input
                .peek_local()
                .is_some_and(|next| !next.kind.is_trivia())
            {
                self.input.bump()?;
            }
        }
        Ok(())
    }
}

fn is_quiet_command(name: &str) -> bool {
    !name.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic)
        || name.starts_with("\\pgf")
        || matches!(
            name,
            "\\iff"
                | "\\draw"
                | "\\node"
                | "\\foreach"
                | "\\tikz"
                | "\\tikzset"
                | "\\usetikzlibrary"
                | "\\item"
                | "\\qedhere"
                | "\\footnote"
                | "\\cite"
                | "\\ref"
                | "\\eqref"
                | "\\cref"
                | "\\Cref"
                | "\\emph"
                | "\\textbf"
                | "\\includegraphics"
                | "\\caption"
                | "\\centering"
                | "\\bibliography"
                | "\\bibliographystyle"
                | "\\bibitem"
        )
}
