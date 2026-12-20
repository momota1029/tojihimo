use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use crate::source_paths::relative_slash_path;
use crate::{ByteRange, Source};

use super::{DiagnosticKind, ScanOptions, Severity, TexDiagnostic};

const MAX_DEPTH: usize = 64;
const MAX_OCCURRENCES: usize = 10_000;
const MAX_EXPANDED_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_TOKENS: usize = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Text,
    Space,
    LineEnd { blank: bool },
    Comment,
    Command,
    OpenBrace,
    CloseBrace,
    OpenBracket,
    CloseBracket,
    Dollar,
    CaretNotation,
    TrailingBackslash,
    IncludeEnd,
}

impl Kind {
    pub(super) fn is_trivia(self) -> bool {
        matches!(self, Self::Space | Self::LineEnd { .. } | Self::Comment)
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Token {
    pub(super) kind: Kind,
    pub(super) source: usize,
    pub(super) occurrence: usize,
    pub(super) start: usize,
    pub(super) end: usize,
}

impl Token {
    pub(super) fn range(self) -> ByteRange {
        ByteRange {
            start: self.start,
            end: self.end,
        }
    }
}

#[derive(Clone)]
struct Frame {
    source: usize,
    occurrence: usize,
    position: usize,
    line_has_content: bool,
    include: Option<Token>,
}

#[derive(Clone, Copy, Default)]
struct ControlLetters {
    at: bool,
    expl: bool,
}

impl ControlLetters {
    fn contains(self, byte: u8) -> bool {
        byte.is_ascii_alphabetic()
            || (self.at && byte == b'@')
            || (self.expl && matches!(byte, b'_' | b':'))
    }
}

pub(super) struct Input {
    control_letters: ControlLetters,
    base: PathBuf,
    root_directory: PathBuf,
    allow_parent: bool,
    pub(super) path_prefix: String,
    paths: HashMap<PathBuf, usize>,
    frames: Vec<Frame>,
    expanded_bytes: usize,
    occurrences: usize,
    pub(super) sources: Vec<Source>,
    pub(super) tokens: Vec<Token>,
}

impl Input {
    pub(super) fn new(root: &Path, options: &ScanOptions) -> Result<Self, TexDiagnostic> {
        let parent = root.parent().filter(|p| !p.as_os_str().is_empty());
        let root_directory = parent
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()
            .map_err(|err| TexDiagnostic::at(root, DiagnosticKind::Io, err.to_string()))?;
        let (base, path_prefix) = if let Some(base) = &options.base {
            let invalid_base = |message: String| {
                TexDiagnostic::at(
                    root,
                    DiagnosticKind::InvalidBase,
                    format!("base directory {}: {message}", base.display()),
                )
            };
            let canonical = base
                .canonicalize()
                .map_err(|err| invalid_base(err.to_string()))?;
            if !canonical.is_dir() {
                return Err(invalid_base("expected a directory".into()));
            }
            let prefix = root_directory
                .strip_prefix(&canonical)
                .ok()
                .and_then(relative_slash_path)
                .ok_or_else(|| {
                    invalid_base("root manuscript directory must have a UTF-8 path inside the base directory".into())
                })?;
            (canonical, prefix)
        } else {
            (root_directory.clone(), String::new())
        };
        Ok(Self {
            control_letters: ControlLetters::default(),
            base,
            root_directory,
            allow_parent: options.base.is_some(),
            path_prefix,
            paths: HashMap::new(),
            frames: Vec::new(),
            expanded_bytes: 0,
            occurrences: 0,
            sources: Vec::new(),
            tokens: Vec::new(),
        })
    }

    pub(super) fn open_root(&mut self, root: &Path) -> Result<(), TexDiagnostic> {
        let Some(name) = root.file_name() else {
            return Err(TexDiagnostic::at(
                root,
                DiagnosticKind::InvalidInput,
                "expected a root file",
            ));
        };
        match self.push(Path::new(name), None, false)? {
            Some(skipped) => Err(skipped),
            None => Ok(()),
        }
    }

    pub(super) fn expand(
        &mut self,
        command: Token,
        name: &str,
        include: bool,
    ) -> Result<Option<TexDiagnostic>, TexDiagnostic> {
        let mut path = PathBuf::from(name);
        if name.is_empty()
            || name.chars().any(|ch| {
                ch.is_whitespace() || ch.is_control() || "\\{}[]#$%&^~\"'|:*<>?".contains(ch)
            })
        {
            let mut diagnostic = self.diagnostic(
                command,
                DiagnosticKind::Unsupported,
                format!("nonliteral input filename {name:?}"),
            );
            diagnostic.severity = Severity::Warning;
            return Err(diagnostic);
        }
        if !path.components().all(|part| {
            matches!(part, Component::Normal(_) | Component::CurDir)
                || (self.allow_parent && part == Component::ParentDir)
        }) || path.file_name().is_none()
        {
            return Err(self.diagnostic(
                command,
                DiagnosticKind::InvalidInput,
                format!("expected a literal relative TeX path, got {name:?}"),
            ));
        }
        if path.extension().is_none() {
            path.set_extension("tex");
        }
        self.push(&path, Some(command), include)
    }

    fn push(
        &mut self,
        path: &Path,
        command: Option<Token>,
        include: bool,
    ) -> Result<Option<TexDiagnostic>, TexDiagnostic> {
        let requested = self.root_directory.join(path);
        let error_path = command.map_or_else(
            || requested.clone(),
            |site| self.base.join(&self.sources[site.source].path),
        );
        let error = |kind, message: String| TexDiagnostic {
            severity: if kind == DiagnosticKind::Unsupported {
                Severity::Info
            } else {
                Severity::Error
            },
            kind,
            path: error_path.clone(),
            range: command.map_or(ByteRange { start: 0, end: 0 }, Token::range),
            message: match command {
                Some(_) => format!("{}: {message}", path.display()),
                None => message,
            },
        };
        if self.frames.len() == MAX_DEPTH || self.occurrences == MAX_OCCURRENCES {
            return Err(error(
                DiagnosticKind::Limit,
                "input nesting or occurrence limit exceeded".into(),
            ));
        }
        if include && self.frames.iter().any(|frame| frame.include.is_some()) {
            return Err(error(
                DiagnosticKind::Unsupported,
                "nested \\include".into(),
            ));
        }
        let canonical = requested
            .canonicalize()
            .map_err(|err| error(DiagnosticKind::Io, err.to_string()))?;
        let relative = canonical
            .strip_prefix(&self.base)
            .ok()
            .and_then(relative_slash_path)
            .ok_or_else(|| {
                let (kind, boundary) = if self.allow_parent {
                    let kind = if command.is_none() {
                        DiagnosticKind::InvalidBase
                    } else {
                        DiagnosticKind::InvalidInput
                    };
                    (kind, format!("base directory {}", self.base.display()))
                } else {
                    (DiagnosticKind::InvalidInput, "root directory".into())
                };
                error(
                    kind,
                    format!("source must have a UTF-8 path inside the {boundary}"),
                )
            })?;
        let remaining = MAX_EXPANDED_BYTES - self.expanded_bytes;
        let source = if let Some(&id) = self.paths.get(&canonical) {
            if self.frames.iter().any(|frame| frame.source == id) {
                return Err(error(DiagnosticKind::InputCycle, "recursive input".into()));
            }
            id
        } else {
            if !fs::metadata(&canonical)
                .map_err(|err| error(DiagnosticKind::Io, err.to_string()))?
                .is_file()
            {
                return Err(error(
                    DiagnosticKind::InvalidInput,
                    "expected a regular file".into(),
                ));
            }
            let mut bytes = Vec::new();
            File::open(&canonical)
                .and_then(|file| file.take(remaining as u64 + 1).read_to_end(&mut bytes))
                .map_err(|err| error(DiagnosticKind::Io, err.to_string()))?;
            if bytes.len() > remaining {
                return Err(error(
                    DiagnosticKind::Limit,
                    "expanded source byte limit exceeded".into(),
                ));
            }
            let original_text = String::from_utf8(bytes)
                .map_err(|err| error(DiagnosticKind::InvalidUtf8, err.to_string()))?;
            if let Some(marker) = latexdiff_marker(&original_text) {
                return Ok(Some(TexDiagnostic {
                    severity: Severity::Info,
                    kind: DiagnosticKind::SkippedLatexdiff,
                    path: canonical,
                    range: marker.range(),
                    message: "latexdiff output, not scanned".into(),
                }));
            }
            let id = self.sources.len();
            self.sources.push(Source {
                path: relative,
                original_text,
                range_index: Vec::new(),
            });
            self.paths.insert(canonical, id);
            id
        };
        let len = self.sources[source].original_text.len();
        if len > remaining {
            return Err(error(
                DiagnosticKind::Limit,
                "expanded source byte limit exceeded".into(),
            ));
        }
        self.expanded_bytes += len;
        self.frames.push(Frame {
            source,
            occurrence: self.occurrences,
            position: 0,
            line_has_content: false,
            include: command.filter(|_| include),
        });
        self.occurrences += 1;
        Ok(None)
    }

    pub(super) fn diagnostic(
        &self,
        token: Token,
        kind: DiagnosticKind,
        message: impl Into<String>,
    ) -> TexDiagnostic {
        TexDiagnostic {
            severity: if kind == DiagnosticKind::Unsupported {
                Severity::Info
            } else {
                Severity::Error
            },
            kind,
            path: self.base.join(&self.sources[token.source].path),
            range: token.range(),
            message: message.into(),
        }
    }

    pub(super) fn set_at_letter(&mut self, enabled: bool) {
        self.control_letters.at = enabled;
    }

    pub(super) fn set_expl_syntax(&mut self, enabled: bool) {
        self.control_letters.expl = enabled;
    }

    pub(super) fn text(&self, token: Token) -> &str {
        &self.sources[token.source].original_text[token.start..token.end]
    }

    pub(super) fn at_line_start(&self, token: Token) -> bool {
        self.sources[token.source].original_text[..token.start]
            .rsplit(['\r', '\n'])
            .next()
            .is_some_and(|line| line.trim().is_empty())
    }

    pub(super) fn can_close_groups(&self, mut depth: usize) -> bool {
        let mut budget = 4096;
        for active in self.frames.iter().rev() {
            let mut frame = active.clone();
            let text = &self.sources[frame.source].original_text;
            while let Some(token) = frame.lex(text, self.control_letters) {
                if budget == 0 {
                    return false;
                }
                budget -= 1;
                frame.advance(token, text);
                match token.kind {
                    Kind::OpenBrace => depth += 1,
                    Kind::CloseBrace => {
                        depth -= 1;
                        if depth == 0 {
                            return true;
                        }
                    }
                    Kind::Command
                        if matches!(
                            &text[token.start..token.end],
                            "\\begin" | "\\end" | "\\input" | "\\include"
                        ) =>
                    {
                        return false;
                    }
                    _ => {}
                }
            }
            if frame.include.is_some() {
                break;
            }
        }
        false
    }

    pub(super) fn peek_local(&self) -> Option<Token> {
        let frame = self.frames.last()?;
        let text = &self.sources[frame.source].original_text;
        frame.lex(text, self.control_letters)
    }

    pub(super) fn peek(&mut self) -> Option<Token> {
        loop {
            if let Some(token) = self.peek_local() {
                return Some(token);
            }
            if let Some(site) = self.frames.last()?.include {
                return Some(Token {
                    kind: Kind::IncludeEnd,
                    ..site
                });
            }
            self.frames.pop();
        }
    }

    pub(super) fn bump(&mut self) -> Result<Option<Token>, TexDiagnostic> {
        let Some(token) = self.peek() else {
            return Ok(None);
        };
        if token.kind == Kind::IncludeEnd {
            self.frames.pop();
            return Ok(Some(token));
        }
        let frame = self.frames.last_mut().expect("token has an active source");
        frame.advance(token, &self.sources[token.source].original_text);
        self.record(token)?;
        Ok(Some(token))
    }

    fn record(&mut self, token: Token) -> Result<(), TexDiagnostic> {
        if self.tokens.len() == MAX_TOKENS {
            self.frames.clear();
            return Err(self.diagnostic(
                token,
                DiagnosticKind::Limit,
                "expanded token limit exceeded",
            ));
        }
        self.tokens.push(token);
        Ok(())
    }

    pub(super) fn skip_line(&mut self, site: Token) -> Result<(), TexDiagnostic> {
        self.skip_raw(site, |rest| {
            let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
            end + line_end_len(&rest.as_bytes()[end..])
        })
    }

    pub(super) fn skip_verb(&mut self, site: Token) -> Result<(), TexDiagnostic> {
        self.skip_raw(site, |rest| {
            let arg = rest.strip_prefix('*').unwrap_or(rest);
            let prefix = rest.len() - arg.len();
            let line = arg.split(['\r', '\n']).next().unwrap_or_default();
            let Some(delimiter) = line.chars().next() else {
                return prefix;
            };
            let width = delimiter.len_utf8();
            prefix
                + line[width..]
                    .find(delimiter)
                    .map_or(line.len(), |at| at + 2 * width)
        })
    }

    pub(super) fn skip_url(&mut self, site: Token) -> Result<(), TexDiagnostic> {
        self.skip_raw(site, |rest| {
            let arg = rest.trim_start_matches([' ', '\t']);
            if !arg.starts_with('{') {
                return 0;
            }
            let mut depth = 0;
            let mut escaped = false;
            for (index, ch) in arg.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                match ch {
                    '\\' => escaped = true,
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            return rest.len() - arg.len() + index + 1;
                        }
                    }
                    _ => {}
                }
            }
            0
        })
    }

    pub(super) fn peek_environment_name(&self) -> Option<&str> {
        let frame = self.frames.last()?;
        let text = &self.sources[frame.source].original_text;
        frame.peek_braced_word(text, self.control_letters, Kind::Text)
    }

    pub(super) fn skip_file(&mut self, site: Token) -> Result<(), TexDiagnostic> {
        self.skip_raw(site, str::len)
    }

    pub(super) fn frame_overlay(&mut self, site: Token) -> Result<Option<String>, TexDiagnostic> {
        let mut overlay = None;
        let mut opened = false;
        self.skip_raw(site, |rest| {
            if let Some(body) = rest.strip_prefix('<') {
                opened = true;
                if let Some(end) = body
                    .split(['\r', '\n'])
                    .next()
                    .and_then(|line| line.find('>'))
                {
                    overlay = Some(body[..end].to_owned());
                    return end + 2;
                }
            }
            0
        })?;
        if opened && overlay.is_none() {
            return Err(self.diagnostic(
                site,
                DiagnosticKind::Incomplete,
                "unclosed frame overlay",
            ));
        }
        Ok(overlay)
    }

    pub(super) fn skip_environment(
        &mut self,
        site: Token,
        name: &str,
    ) -> Result<bool, TexDiagnostic> {
        let closing = format!("\\end{{{name}}}");
        let mut closed = false;
        self.skip_raw(site, |rest| {
            let mut end = 0;
            for line in rest.split_inclusive(['\r', '\n']) {
                let trimmed = line.trim_start_matches([' ', '\t']);
                if let Some(tail) = trimmed.strip_prefix(&closing) {
                    let tail = tail.trim();
                    if tail.is_empty() || tail.starts_with('%') {
                        closed = true;
                        return end + (line.len() - trimmed.len()) + closing.len();
                    }
                }
                end += line.len();
            }
            end
        })?;
        Ok(closed)
    }

    fn skip_raw(
        &mut self,
        site: Token,
        count: impl FnOnce(&str) -> usize,
    ) -> Result<(), TexDiagnostic> {
        let Some(frame) = self
            .frames
            .last_mut()
            .filter(|frame| frame.occurrence == site.occurrence)
        else {
            return Ok(());
        };
        let text = &self.sources[frame.source].original_text;
        let start = frame.position;
        let end = start + count(&text[start..]);
        if end > start {
            frame.position = end;
            frame.line_has_content = !text[..end].ends_with(['\r', '\n']);
            self.record(Token {
                kind: Kind::Text,
                start,
                end,
                ..site
            })?;
        }
        Ok(())
    }
}

impl Frame {
    fn peek_braced_word<'a>(
        &self,
        text: &'a str,
        letters: ControlLetters,
        word_kind: Kind,
    ) -> Option<&'a str> {
        let mut cursor = self.clone();
        let mut next = || loop {
            let token = cursor.lex(text, letters)?;
            cursor.advance(token, text);
            if !matches!(
                token.kind,
                Kind::Space | Kind::LineEnd { blank: false } | Kind::Comment
            ) {
                return Some(token);
            }
        };
        let open = next()?;
        let word = next()?;
        let close = next()?;
        (open.kind == Kind::OpenBrace && word.kind == word_kind && close.kind == Kind::CloseBrace)
            .then(|| &text[word.start..word.end])
    }

    fn advance(&mut self, token: Token, text: &str) {
        self.position = token.end;
        match token.kind {
            Kind::LineEnd { .. } | Kind::Comment => self.line_has_content = false,
            Kind::Space => {}
            _ => self.line_has_content = !text[..token.end].ends_with(['\r', '\n']),
        }
    }

    fn lex(&self, text: &str, control_letters: ControlLetters) -> Option<Token> {
        let start = self.position;
        let rest = &text[start..];
        let bytes = rest.as_bytes();
        let (kind, len) = match *bytes.first()? {
            b' ' | b'\t' => (
                Kind::Space,
                bytes
                    .iter()
                    .take_while(|&&b| matches!(b, b' ' | b'\t'))
                    .count(),
            ),
            b'\r' | b'\n' => (
                Kind::LineEnd {
                    blank: !self.line_has_content,
                },
                line_end_len(bytes),
            ),
            b'%' => {
                let end = rest.find(['\r', '\n']).unwrap_or(rest.len());
                (Kind::Comment, end + line_end_len(&bytes[end..]))
            }
            b'\\' => match rest[1..].chars().next() {
                None => (Kind::TrailingBackslash, 1),
                Some(_) if control_letters.contains(bytes[1]) => (
                    Kind::Command,
                    1 + bytes[1..]
                        .iter()
                        .take_while(|&&byte| control_letters.contains(byte))
                        .count(),
                ),
                Some('\r' | '\n') => (Kind::Command, 1 + line_end_len(&bytes[1..])),
                Some(ch) => (Kind::Command, 1 + ch.len_utf8()),
            },
            b'{' => (Kind::OpenBrace, 1),
            b'}' => (Kind::CloseBrace, 1),
            b'[' => (Kind::OpenBracket, 1),
            b']' => (Kind::CloseBracket, 1),
            b'$' => (Kind::Dollar, 1),
            b'^' if bytes.get(1) == Some(&b'^') => (Kind::CaretNotation, 2),
            _ => (
                Kind::Text,
                rest.char_indices()
                    .skip(1)
                    .find(|&(i, ch)| {
                        matches!(
                            ch,
                            ' ' | '\t' | '\r' | '\n' | '%' | '\\' | '{' | '}' | '[' | ']' | '$'
                        ) || rest[i..].starts_with("^^")
                    })
                    .map_or(rest.len(), |(i, _)| i),
            ),
        };
        Some(Token {
            kind,
            source: self.source,
            occurrence: self.occurrence,
            start,
            end: start + len,
        })
    }
}

fn latexdiff_marker(text: &str) -> Option<Token> {
    if !text.contains("DIF PREAMBLE") && !text.contains("\\DIFadd") && !text.contains("\\DIFdel") {
        return None;
    }
    let letters = ControlLetters::default();
    let mut cursor = Frame {
        source: 0,
        occurrence: 0,
        position: 0,
        line_has_content: false,
        include: None,
    };
    let mut depth = 0usize;
    while let Some(token) = cursor.lex(text, letters) {
        cursor.advance(token, text);
        let value = &text[token.start..token.end];
        match token.kind {
            Kind::OpenBrace => depth += 1,
            Kind::CloseBrace => depth = depth.saturating_sub(1),
            Kind::Comment
                if depth == 0
                    && value
                        .trim_start_matches('%')
                        .trim_start()
                        .strip_prefix("DIF PREAMBLE")
                        .is_some_and(|tail| {
                            tail.is_empty() || tail.starts_with(char::is_whitespace)
                        }) =>
            {
                return Some(token);
            }
            Kind::Command if depth == 0 => match value {
                "\\begin"
                    if cursor.peek_braced_word(text, letters, Kind::Text) == Some("document") =>
                {
                    break;
                }
                "\\providecommand"
                    if matches!(
                        cursor.peek_braced_word(text, letters, Kind::Command),
                        Some("\\DIFadd" | "\\DIFdel")
                    ) =>
                {
                    return Some(token)
                }
                _ => {}
            },
            _ => {}
        }
    }
    None
}

fn line_end_len(bytes: &[u8]) -> usize {
    match bytes {
        [b'\r', b'\n', ..] => 2,
        [b'\r' | b'\n', ..] => 1,
        _ => 0,
    }
}
