use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use tojihimo::publication::{sync_directory, StagedJson};
use tojihimo::tex::ScanOptions;
use tojihimo::v3::{self, ConfirmedMap, Decision, DecisionAuthor, EntryKind, Patch};
use tojihimo::{ChangeProcedure, PermanentId, Snapshot};

use super::{
    failed_input_path, parent_directory, print_json, read_map, resolve_symlinks, source_directory,
    utf8, CliResult, USAGE,
};

pub(super) fn import(input: &Path, output: &Path) -> CliResult<()> {
    let output = resolve_symlinks(output)?;
    if resolve_symlinks(input)? == output {
        return Err("v2 input and v3 output must be different files".into());
    }
    let map = ConfirmedMap::import_v2(&read_map(input)?)?;
    StagedJson::new(&output, &map)?.publish()?;
    Ok(())
}

pub(super) fn new_map(path: &Path) -> CliResult<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => return Err(format!("map already exists ({})", path.display()).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let path = resolve_symlinks(path)?;
    let directory = parent_directory(&path);
    if directory
        .file_name()
        .is_some_and(|name| name == ".tojihimo")
    {
        if path.file_name().is_some_and(|name| name == ".gitignore") {
            return Err(".tojihimo/.gitignore is reserved for lock-file rules".into());
        }
        match fs::create_dir(directory) {
            Ok(()) => sync_directory(parent_directory(directory))?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join(".gitignore"))
        {
            Ok(mut file) => {
                file.write_all(b"*.lock\n")?;
                file.sync_all()?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.into()),
        }
    }
    StagedJson::new(&path, &ConfirmedMap::default())?.publish_new()?;
    Ok(())
}

pub(super) fn patch(args: &[OsString], scan_options: &ScanOptions) -> CliResult<()> {
    match args {
        [command, root, map, patch] if command == "refresh" => {
            refresh(Path::new(root), PairPaths::new(map, patch)?, scan_options)
        }
        [command, map, patch, id] if command == "show" => {
            let (map, patch) = PairPaths::new(map, patch)?.read_consistent(false)?;
            print_json(&v3::show(&map, &patch, &PermanentId::new(utf8(id)?)?)?)
        }
        [command, map, patch, mode, options @ ..] if command == "apply" => {
            let paths = PairPaths::new(map, patch)?;
            if mode == "--all" {
                apply_all(paths, &apply_kinds(options)?)
            } else if options.is_empty() && !utf8(mode)?.starts_with("--") {
                apply(paths, &PermanentId::new(utf8(mode)?)?)
            } else {
                Err(USAGE.into())
            }
        }
        [command, map, patch, id, options @ ..] if command == "decide" => decide(
            PairPaths::new(map, patch)?,
            &PermanentId::new(utf8(id)?)?,
            options,
        ),
        [command, root, map, patch, output @ ..] if command == "current" => {
            let output = match output {
                [] => None,
                [flag, path] if flag == "--out" => Some(Path::new(path)),
                _ => return Err(USAGE.into()),
            };
            current(
                Path::new(root),
                PairPaths::new(map, patch)?,
                output,
                scan_options,
            )
        }
        _ => Err(USAGE.into()),
    }
}

fn refresh(root: &Path, paths: PairPaths, options: &ScanOptions) -> CliResult<()> {
    let _lock = MapLock::acquire(&paths.lock)?;
    let (map, patch) = paths.read_and_recover(true)?;
    let (current, patch) = v3::refresh_with_options(&map, &patch, root, options)?;
    protect_manuscript(
        root,
        &map,
        current.snapshot(),
        current.procedure(),
        &[&paths.map, &paths.patch, &paths.lock],
    )?;
    StagedJson::new(&paths.patch, &patch)?.publish_synced()?;
    for diagnostic in current.diagnostics() {
        eprintln!("{diagnostic}");
    }
    Ok(())
}

fn apply_kinds(mut options: &[OsString]) -> CliResult<Vec<EntryKind>> {
    let mut kinds = Vec::new();
    while !options.is_empty() {
        match options {
            [flag, kind, rest @ ..] if flag == "--kind" => {
                kinds.push(match utf8(kind)? {
                    "add" => EntryKind::Add,
                    "delete" => EntryKind::Delete,
                    "change" => EntryKind::Change,
                    "replace" => EntryKind::Replace,
                    "split" => EntryKind::Split,
                    "merge" => EntryKind::Merge,
                    _ => {
                        return Err(
                            "kind must be add, delete, change, replace, split, or merge".into()
                        )
                    }
                });
                options = rest;
            }
            [flag, rest @ ..] if flag == "--except-blocked" => options = rest,
            _ => return Err(USAGE.into()),
        }
    }
    Ok(kinds)
}

fn apply(paths: PairPaths, id: &PermanentId) -> CliResult<()> {
    let _lock = MapLock::acquire(&paths.lock)?;
    let (map, patch) = paths.read_and_recover(false)?;
    let (next_map, next_patch) = v3::apply(&map, &patch, id)?;
    if patch != next_patch {
        publish_apply(&paths, &next_map, &next_patch, |_| Ok(()))?;
    }
    Ok(())
}

fn apply_all(paths: PairPaths, kinds: &[EntryKind]) -> CliResult<()> {
    let _lock = MapLock::acquire(&paths.lock)?;
    let (map, patch) = paths.read_and_recover(false)?;
    let (next_map, next_patch, report) = v3::apply_all(&map, &patch, kinds)?;
    if !report.applied.is_empty() || map.path_prefix != next_map.path_prefix {
        publish_apply(&paths, &next_map, &next_patch, |_| Ok(()))?;
    }
    print_json(&report)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyStep {
    BeforePatch,
    BeforeMap,
}

fn publish_apply(
    paths: &PairPaths,
    map: &ConfirmedMap,
    patch: &Patch,
    before_rename: impl Fn(ApplyStep) -> io::Result<()>,
) -> io::Result<()> {
    let staged_patch = StagedJson::new(&paths.patch, patch)?;
    before_rename(ApplyStep::BeforePatch)?;
    staged_patch.publish_synced()?;
    let staged_map = StagedJson::new(&paths.map, map)?;
    before_rename(ApplyStep::BeforeMap)?;
    staged_map.publish_synced()
}

fn decide(paths: PairPaths, id: &PermanentId, mut options: &[OsString]) -> CliResult<()> {
    let mut decision = None;
    let mut author = None;
    let mut note = None;
    while !options.is_empty() {
        match options {
            [flag, candidate, rest @ ..] if flag == "--as" && decision.is_none() => {
                decision = Some(Decision::As(utf8(candidate)?.parse()?));
                options = rest;
            }
            [flag, rest @ ..] if flag == "--new" && decision.is_none() => {
                decision = Some(Decision::New);
                options = rest;
            }
            [flag, value, rest @ ..] if flag == "--by" && author.is_none() => {
                author = Some(match utf8(value)? {
                    "human" => DecisionAuthor::Human,
                    "llm" => DecisionAuthor::Llm,
                    _ => return Err("decision author must be human or llm".into()),
                });
                options = rest;
            }
            [flag, value, rest @ ..] if flag == "--note" && note.is_none() => {
                note = Some(utf8(value)?.to_owned());
                options = rest;
            }
            _ => return Err(USAGE.into()),
        }
    }
    let decision = decision.ok_or(USAGE)?;
    let _lock = MapLock::acquire(&paths.lock)?;
    let (map, patch) = paths.read_and_recover(false)?;
    let patch = v3::decide(
        &map,
        &patch,
        id,
        decision,
        author.unwrap_or(DecisionAuthor::Human),
        note,
    )?;
    StagedJson::new(&paths.patch, &patch)?.publish_synced()?;
    Ok(())
}

fn current(
    root: &Path,
    paths: PairPaths,
    output: Option<&Path>,
    options: &ScanOptions,
) -> CliResult<()> {
    let (map, patch) = paths.read_consistent(true)?;
    let view = v3::current_with_options(&map, &patch, root, options)?;
    if let Some(output) = output {
        let output = resolve_symlinks(output)?;
        if [&paths.map, &paths.patch, &paths.lock].contains(&&output) {
            return Err("current output overlaps the map, patch, or lock file".into());
        }
        protect_manuscript(
            root,
            &map,
            &view.snapshot,
            view.procedure.as_ref(),
            &[&output],
        )?;
        StagedJson::new(&output, &view)?.publish()?;
        Ok(())
    } else {
        print_json(&view)
    }
}

struct PairPaths {
    map: PathBuf,
    patch: PathBuf,
    lock: PathBuf,
}

impl PairPaths {
    fn new(map: &OsString, patch: &OsString) -> CliResult<Self> {
        let map = resolve_symlinks(Path::new(map))?;
        let patch = resolve_symlinks(Path::new(patch))?;
        let mut lock = map.as_os_str().to_owned();
        lock.push(".lock");
        let lock = PathBuf::from(lock);
        if patch == map || patch == lock {
            return Err("the map, patch, and lock must be different files".into());
        }
        Ok(Self { map, patch, lock })
    }

    fn read(&self, allow_missing_patch: bool) -> CliResult<(ConfirmedMap, Patch)> {
        let map: ConfirmedMap = read_json(File::open(&self.map)?, &self.map)?;
        let patch = match File::open(&self.patch) {
            Ok(file) => read_json(file, &self.patch)?,
            Err(error) if allow_missing_patch && error.kind() == io::ErrorKind::NotFound => {
                Patch::empty(&map)?
            }
            Err(error) => return Err(format!("{}: {error}", self.patch.display()).into()),
        };
        Ok((map, patch))
    }

    fn read_consistent(&self, allow_missing_patch: bool) -> CliResult<(ConfirmedMap, Patch)> {
        let (map, patch) = self.read(allow_missing_patch)?;
        if patch.base == map.canonical_hash()? {
            return Ok((map, patch));
        }
        let _lock = MapLock::acquire(&self.lock)?;
        self.read_and_recover(allow_missing_patch)
    }

    /// Called while holding the map lock, so recovery and a writer cannot race.
    fn read_and_recover(&self, allow_missing_patch: bool) -> CliResult<(ConfirmedMap, Patch)> {
        let (map, patch) = self.read(allow_missing_patch)?;
        if let Some(recovered) = v3::recover(&map, &patch)? {
            StagedJson::new(&self.map, &recovered)?.publish_synced()?;
            return Ok((recovered, patch));
        }
        Ok((map, patch))
    }
}

fn read_json<T: DeserializeOwned>(file: File, path: &Path) -> CliResult<T> {
    serde_json::from_reader(BufReader::new(file))
        .map_err(|error| format!("{}: {error}", path.display()).into())
}

struct MapLock {
    _file: File,
}

impl MapLock {
    fn acquire(path: &Path) -> CliResult<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                Err(format!("map is locked ({})", path.display()).into())
            }
            Err(std::fs::TryLockError::Error(error)) => {
                Err(format!("{}: {error}", path.display()).into())
            }
        }
    }
}

fn protect_manuscript(
    root: &Path,
    map: &ConfirmedMap,
    snapshot: &Snapshot,
    procedure: Option<&ChangeProcedure>,
    outputs: &[&Path],
) -> CliResult<()> {
    let matches_output = |path: &Path| {
        resolve_symlinks(path).is_ok_and(|resolved| outputs.contains(&resolved.as_path()))
    };
    let directory = parent_directory(root).canonicalize().ok();
    let prior_base = directory
        .as_deref()
        .and_then(|root| source_directory(root, &map.path_prefix));
    let scan_base = directory
        .as_deref()
        .and_then(|root| source_directory(root, &snapshot.path_prefix));
    let prior = map
        .units
        .iter()
        .flat_map(|unit| &unit.fragments)
        .filter_map(|fragment| prior_base.map(|base| base.join(&fragment.source_path)));
    let scanned = snapshot
        .sources
        .iter()
        .filter_map(|source| scan_base.map(|base| base.join(&source.path)));
    let failed = procedure
        .and_then(|procedure| procedure.tex_scan.as_ref())
        .into_iter()
        .flat_map(|scan| &scan.diagnostics)
        .filter_map(failed_input_path)
        .map(|path| parent_directory(root).join(path));
    if matches_output(root)
        || prior
            .chain(scanned)
            .chain(failed)
            .any(|path| matches_output(&path))
    {
        return Err("a map, patch, lock, or current output names a manuscript source".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{self, Command};

    #[test]
    fn apply_recovers_process_exit_at_either_rename() {
        const CHILD: &str = "TOJIHIMO_TEST_EXIT_AT_APPLY";
        const EXIT: i32 = 72;
        let relative_paths = || PairPaths::new(&"main.map".into(), &"main.patch".into()).unwrap();
        if let Ok(step) = std::env::var(CHILD) {
            let paths = relative_paths();
            let _lock = MapLock::acquire(&paths.lock).unwrap();
            let (map, patch) = paths.read_and_recover(false).unwrap();
            let (next_map, next_patch, _) = v3::apply_all(&map, &patch, &[]).unwrap();
            publish_apply(&paths, &next_map, &next_patch, |point| {
                if (step == "patch" && point == ApplyStep::BeforePatch)
                    || (step == "map" && point == ApplyStep::BeforeMap)
                {
                    process::exit(EXIT);
                }
                Ok(())
            })
            .unwrap();
            panic!("apply did not hit the crash point");
        }

        struct Workspace(PathBuf);
        impl Drop for Workspace {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let workspace =
            Workspace(std::env::temp_dir().join(format!("tojihimo-replay-{}", process::id())));
        fs::create_dir(&workspace.0).unwrap();
        let root = workspace.0.join("main.tex");
        fs::write(&root, "A first paragraph.\n\nOne more.").unwrap();
        let paths = PairPaths::new(
            &workspace.0.join("main.map").into_os_string(),
            &workspace.0.join("main.patch").into_os_string(),
        )
        .unwrap();
        let map = ConfirmedMap::default();
        let (_, patch) = v3::refresh(&map, &Patch::empty(&map).unwrap(), &root).unwrap();
        StagedJson::new(&paths.map, &map)
            .unwrap()
            .publish()
            .unwrap();
        StagedJson::new(&paths.patch, &patch)
            .unwrap()
            .publish()
            .unwrap();
        let (expected_map, expected_patch, report) = v3::apply_all(&map, &patch, &[]).unwrap();
        assert_eq!(report.applied.len(), 2);
        let map_bytes = fs::read(&paths.map).unwrap();
        let patch_bytes = fs::read(&paths.patch).unwrap();
        let crash = |step| {
            let output = Command::new(std::env::current_exe().unwrap())
                .current_dir(&workspace.0)
                .args([
                    "--exact",
                    "v3_cli::tests::apply_recovers_process_exit_at_either_rename",
                ])
                .env(CHILD, step)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(EXIT), "{output:?}");
        };
        crash("patch");
        assert_eq!(fs::read(&paths.map).unwrap(), map_bytes);
        assert_eq!(fs::read(&paths.patch).unwrap(), patch_bytes);

        crash("map");
        assert_eq!(fs::read(&paths.map).unwrap(), map_bytes);
        assert_ne!(fs::read(&paths.patch).unwrap(), patch_bytes);
        assert!(paths.lock.exists());
        for _ in 0..2 {
            let recovered = paths.read_consistent(false).unwrap();
            assert_eq!(recovered, (expected_map.clone(), expected_patch.clone()));
        }
        let recovered_bytes = fs::read(&paths.map).unwrap();
        fs::write(&paths.map, &map_bytes).unwrap();
        assert_eq!(paths.read_consistent(false).unwrap().0, expected_map);
        assert_eq!(fs::read(&paths.map).unwrap(), recovered_bytes);

        let mut foreign = expected_map;
        foreign.units.reverse();
        let foreign_bytes = serde_json::to_vec(&foreign).unwrap();
        fs::write(&paths.map, &foreign_bytes).unwrap();
        assert!(paths
            .read_consistent(false)
            .unwrap_err()
            .to_string()
            .contains("base hash"));
        assert_eq!(fs::read(&paths.map).unwrap(), foreign_bytes);

        // A matching old base is insufficient if replay cannot produce the new base.
        let mut corrupt_patch = expected_patch;
        corrupt_patch.base = foreign.canonical_hash().unwrap();
        fs::write(&paths.map, &map_bytes).unwrap();
        StagedJson::new(&paths.patch, &corrupt_patch)
            .unwrap()
            .publish()
            .unwrap();
        assert!(paths.read_consistent(false).is_err());
        assert_eq!(fs::read(&paths.map).unwrap(), map_bytes);
    }
}
