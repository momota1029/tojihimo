use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use tojihimo::publication::{publish_confirmed, publish_map, PublishedPair};
use tojihimo::reconciliation::{initialize_tex, reconcile_tex};
use tojihimo::tex::{
    preview_tex_with_options, scan_tex_with_options, DiagnosticKind, ScanOptions, ScanResult,
    TexDiagnostic,
};
use tojihimo::{ByteRange, HeadingLevel, LookupOrder, SectionEntry, Snapshot, SourceMap};

mod v3_cli;

const USAGE: &str = "Usage:
  tojihimo [--base DIR] init ROOT VERSION OUTPUT
  tojihimo [--base DIR] update [--strict] ROOT VERSION PRIOR_MAP OUTPUT
  tojihimo [--base DIR] preview ROOT VERSION
  tojihimo lookup MAP SOURCE START END [file|document]
  tojihimo outline MAP [--units]
  tojihimo map import V2 OUT
  tojihimo map new MAP
  tojihimo [--base DIR] patch refresh ROOT MAP PATCH
  tojihimo patch show MAP PATCH ID
  tojihimo patch decide MAP PATCH ID (--as CANDIDATE_ID | --new) [--by human|llm] [--note TEXT]
  tojihimo patch apply MAP PATCH ID
  tojihimo patch apply MAP PATCH --all [--kind KIND]... [--except-blocked]
  tojihimo [--base DIR] patch current ROOT MAP PATCH [--out FILE]

OUTPUT is one JSON file containing the source map and change procedure.
Update publishes pending identities and unresolved candidates. With --strict,
it prints a review proposal instead if damage or unresolved identities remain.
PRIOR_MAP and MAP accept a published pair or a standalone source map.
Lookup offsets are zero-based UTF-8 bytes. The default order is document.
--base DIR sets the boundary and path base for TeX sources.";

type CliResult<T> = Result<T, Box<dyn std::error::Error>>;

fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match run(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("tojihimo: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run(args: &[OsString]) -> CliResult<()> {
    let mut options = ScanOptions::default();
    let args = if args.first().is_some_and(|flag| flag == "--base") {
        let [_, base, rest @ ..] = args else {
            return Err("--base requires a directory".into());
        };
        options.base = Some(base.into());
        rest
    } else {
        args
    };
    let scans = match args {
        [command, ..] if matches!(command.to_str(), Some("init" | "update" | "preview")) => true,
        [command, flag, _, subcommand, ..] if command == "patch" && flag == "--base" => {
            matches!(subcommand.to_str(), Some("refresh" | "current"))
        }
        [command, subcommand, ..] if command == "patch" => {
            matches!(subcommand.to_str(), Some("refresh" | "current"))
        }
        _ => false,
    };
    if scans {
        if let Some(index) = args.iter().position(|arg| arg == "--base") {
            let base = args.get(index + 1).ok_or("--base requires a directory")?;
            let rest = &args[index + 2..];
            if options.base.is_some() || rest.iter().any(|arg| arg == "--base") {
                return Err("--base may be specified once".into());
            }
            options.base = Some(base.into());
            let args = [&args[..index], rest].concat();
            return run_command(&args, &options);
        }
    }
    run_command(args, &options)
}

fn run_command(args: &[OsString], options: &ScanOptions) -> CliResult<()> {
    let Some((command, args)) = args.split_first() else {
        return Err(USAGE.into());
    };
    match (command.to_str(), args) {
        (Some("-h" | "--help"), []) => {
            println!("{USAGE}");
            Ok(())
        }
        (Some("init"), [root, version, output]) => {
            let root = Path::new(root);
            let map = initialize_tex(scan_manuscript(root, utf8(version)?, options)?)?;
            publish(&map, root, None, Path::new(output), true)
        }
        (Some("update"), args) => {
            let (strict, args) = match args {
                [flag, rest @ ..] if flag == "--strict" => (true, rest),
                _ => (false, args),
            };
            let [root, version, prior, output] = args else {
                return Err(USAGE.into());
            };
            let version = utf8(version)?;
            if version.is_empty() {
                return Err("snapshot version must not be empty".into());
            }
            let root = Path::new(root);
            let prior_path = Path::new(prior);
            let scan = scan_manuscript(root, version, options)?;
            let prior = read_map(prior_path)?;
            let map = reconcile_tex(&prior, scan)?;
            publish(&map, root, Some(prior_path), Path::new(output), strict)
        }
        (Some("preview"), [root, version]) => {
            print_json(&preview_tex_with_options(root, utf8(version)?, options))
        }
        (Some("lookup"), [map, source, start, end, order @ ..]) if order.len() <= 1 => {
            let order = match order.first().map(|value| utf8(value)).transpose()? {
                Some("file") => LookupOrder::FileSource,
                None | Some("document") => LookupOrder::ExpandedDocument,
                Some(_) => return Err("lookup order must be file or document".into()),
            };
            let map = read_map(Path::new(map))?;
            let range = ByteRange {
                start: utf8(start)?.parse()?,
                end: utf8(end)?.parse()?,
            };
            print_json(&map.snapshot.lookup(utf8(source)?, &range, order)?)
        }
        (Some("outline"), [map]) => outline(Path::new(map), false),
        (Some("outline"), [map, flag]) if flag == "--units" => outline(Path::new(map), true),
        (Some("outline"), [flag, map]) if flag == "--units" => outline(Path::new(map), true),
        (Some("map"), [subcommand, input, output]) if subcommand == "import" => {
            v3_cli::import(Path::new(input), Path::new(output))
        }
        (Some("map"), [subcommand, output]) if subcommand == "new" => {
            v3_cli::new_map(Path::new(output))
        }
        (Some("patch"), args) => v3_cli::patch(args, options),
        _ => Err(USAGE.into()),
    }
}

fn scan_manuscript(root: &Path, version: &str, options: &ScanOptions) -> CliResult<ScanResult> {
    let scan = scan_tex_with_options(root, version, options);
    if scan.is_skipped() {
        return Err(format!("{}: latexdiff output, not scanned", root.display()).into());
    }
    Ok(scan)
}

fn outline(path: &Path, show_units: bool) -> CliResult<()> {
    let map = read_map(path)?;
    let snapshot = &map.snapshot;
    let mut output = io::stdout().lock();
    write_outline(
        &mut output,
        snapshot,
        &snapshot.section_tree(),
        0,
        show_units,
    )?;
    Ok(())
}

fn write_outline(
    output: &mut impl Write,
    snapshot: &Snapshot,
    entries: &[SectionEntry],
    depth: usize,
    show_units: bool,
) -> io::Result<()> {
    let indent = "  ".repeat(depth);
    for entry in entries {
        let unit_id = |index: usize| {
            snapshot.units[index].id.as_ref().map_or_else(
                || format!("pending unit {index}"),
                |id| id.as_str().to_owned(),
            )
        };
        match entry {
            SectionEntry::Heading {
                unit_index,
                in_appendix,
                children,
            } => {
                let heading = snapshot.units[*unit_index].heading.as_ref().unwrap();
                let title = heading.title.as_deref().map_or_else(
                    || "<incomplete title>".into(),
                    |title| title.split_whitespace().collect::<Vec<_>>().join(" "),
                );
                let id = unit_id(*unit_index);
                let span = &snapshot.traversal[snapshot.units[*unit_index].spans[0]];
                let command = if span.source_path.ends_with(".yu") {
                    match heading.level {
                        HeadingLevel::Section => "#",
                        HeadingLevel::Subsection => "##",
                        HeadingLevel::Subsubsection => "###",
                        HeadingLevel::Paragraph => "####",
                        HeadingLevel::Subparagraph => "#####",
                        _ => heading.level.command(),
                    }
                } else {
                    heading.level.command()
                };
                let star = if heading.starred { "*" } else { "" };
                let appendix = if *in_appendix { " [appendix]" } else { "" };
                let count = outline_unit_count(children);
                let unit_word = if count == 1 { "unit" } else { "units" };
                writeln!(
                    output,
                    "{indent}{command}{star} {title} [{id}]{appendix} ({count} {unit_word})"
                )?;
                write_outline(output, snapshot, children, depth + 1, show_units)?;
            }
            SectionEntry::Unit { unit_index } if show_units => {
                writeln!(output, "{indent}{}", unit_id(*unit_index))?;
            }
            SectionEntry::Unit { .. } => {}
            SectionEntry::Appendix { .. } => writeln!(output, "{indent}\\appendix")?,
        }
    }
    Ok(())
}

fn outline_unit_count(entries: &[SectionEntry]) -> usize {
    entries
        .iter()
        .map(|entry| match entry {
            SectionEntry::Heading { children, .. } => 1 + outline_unit_count(children),
            SectionEntry::Unit { .. } => 1,
            SectionEntry::Appendix { .. } => 0,
        })
        .sum()
}

fn utf8(value: &OsStr) -> CliResult<&str> {
    value
        .to_str()
        .ok_or_else(|| "expected a UTF-8 argument".into())
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MapInput {
    Pair(PublishedPair),
    Map(SourceMap),
}

fn read_map(path: &Path) -> CliResult<SourceMap> {
    let file = File::open(path).map_err(|err| format!("{}: {err}", path.display()))?;
    match serde_json::from_reader(BufReader::new(file))
        .map_err(|err| format!("{}: {err}", path.display()))?
    {
        MapInput::Pair(pair) => {
            pair.validate()?;
            Ok(pair.source_map)
        }
        MapInput::Map(map) => {
            map.validate()?;
            Ok(map)
        }
    }
}

fn publish(
    map: &SourceMap,
    root: &Path,
    prior: Option<&Path>,
    output: &Path,
    strict: bool,
) -> CliResult<()> {
    let entry = absolute_entry(output)?;
    let destination = resolve_symlinks(&entry)?;
    // The publication rename replaces the entry, even when it is a symlink.
    let matches_output = |path: &Path| {
        path == entry
            || absolute_entry(path).is_ok_and(|path| path == entry)
            || resolve_symlinks(path).is_ok_and(|path| path == destination)
    };
    let overwrites_source = parent_directory(root)
        .canonicalize()
        .is_ok_and(|directory| {
            let mut sources = map.snapshot.sources.iter().chain(
                map.history
                    .last()
                    .into_iter()
                    .flat_map(|entry| &entry.snapshot.sources),
            );
            let mut failed_inputs = map
                .latest_procedure()
                .and_then(|procedure| procedure.tex_scan.as_ref())
                .into_iter()
                .flat_map(|scan| &scan.diagnostics)
                .filter_map(failed_input_path);
            source_directory(&directory, &map.snapshot.path_prefix)
                .is_some_and(|base| sources.any(|source| matches_output(&base.join(&source.path))))
                || failed_inputs.any(|path| matches_output(&directory.join(path)))
        });
    if matches_output(root) || overwrites_source {
        return Err(format!("{} names a manuscript source", output.display()).into());
    }

    if strict {
        if let Err(reason) = map.confirmed_procedure() {
            print_json(map)?;
            return Err(reason.into());
        }
    }

    // The prior map has already been read. Preserve aliases when updating it in place.
    let publication_path = if prior.is_some_and(matches_output) {
        &destination
    } else {
        &entry
    };
    let result = if strict {
        publish_confirmed(map, publication_path)
    } else {
        publish_map(map, publication_path)
    };
    result.map_err(|err| format!("{}: {err}", output.display()).into())
}

fn failed_input_path(diagnostic: &TexDiagnostic) -> Option<&Path> {
    if diagnostic.range.start == diagnostic.range.end
        || !matches!(
            diagnostic.kind,
            DiagnosticKind::Io
                | DiagnosticKind::InvalidUtf8
                | DiagnosticKind::InvalidInput
                | DiagnosticKind::Limit
        )
    {
        return None;
    }
    // Input load errors prefix the message with the requested relative path.
    // These inputs may be absent from the snapshot because the read failed.
    let (name, _) = diagnostic.message.split_once(": ")?;
    let path = Path::new(name);
    (path.file_name().is_some()
        && path.components().all(|part| {
            matches!(
                part,
                Component::Normal(_) | Component::CurDir | Component::ParentDir
            )
        })
        && !name.chars().any(char::is_whitespace))
    .then_some(path)
}

fn resolve_symlinks(path: &Path) -> io::Result<PathBuf> {
    const MAX_SYMLINKS: usize = 40;

    if let Ok(resolved) = path.canonicalize() {
        return Ok(resolved);
    }
    let absolute = std::path::absolute(path)?;
    let mut remaining_links = MAX_SYMLINKS;
    let resolved = resolve_components(PathBuf::new(), &absolute, &mut remaining_links)?;
    Ok(absolute_entry(&resolved).unwrap_or(resolved))
}

fn resolve_components(
    mut resolved: PathBuf,
    path: &Path,
    remaining_links: &mut usize,
) -> io::Result<PathBuf> {
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                // A missing component still contributes to the normalized path.
                // Inspect links before handling any following `..` components.
                match fs::symlink_metadata(&resolved) {
                    Ok(metadata) if metadata.is_symlink() => {
                        if *remaining_links == 0 {
                            return Err(io::Error::other("too many symbolic links"));
                        }
                        *remaining_links -= 1;
                        let target = fs::read_link(&resolved)?;
                        resolved.pop();
                        resolved = resolve_components(resolved, &target, remaining_links)?;
                    }
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                }
            }
            Component::Prefix(_) | Component::RootDir => resolved.push(component.as_os_str()),
        }
    }
    Ok(resolved)
}

fn absolute_entry(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "expected an output file path")
    })?;
    Ok(parent_directory(path).canonicalize()?.join(name))
}

fn source_directory<'a>(root_directory: &'a Path, prefix: &str) -> Option<&'a Path> {
    let depth = if prefix.is_empty() {
        0
    } else {
        prefix.split('/').count()
    };
    root_directory.ancestors().nth(depth)
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn print_json(value: &impl Serialize) -> CliResult<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, value)?;
    output.write_all(b"\n")?;
    Ok(())
}
