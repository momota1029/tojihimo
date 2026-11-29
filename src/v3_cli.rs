use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use tojihimo::publication::StagedJson;
use tojihimo::v3::{self, ConfirmedMap, Patch};
use tojihimo::{ChangeProcedure, PermanentId, Snapshot};

use super::{
    failed_input_path, parent_directory, print_json, read_map, resolve_symlinks, utf8, CliResult,
    USAGE,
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

pub(super) fn patch(args: &[OsString]) -> CliResult<()> {
    match args {
        [command, root, map, patch] if command == "refresh" => {
            refresh(Path::new(root), PairPaths::new(map, patch)?)
        }
        [command, map, patch, id] if command == "show" => {
            let (map, patch) = PairPaths::new(map, patch)?.read_consistent(false)?;
            print_json(&v3::show(&map, &patch, &PermanentId::new(utf8(id)?)?)?)
        }
        [command, map, patch, id] if command == "apply" => {
            apply(PairPaths::new(map, patch)?, &PermanentId::new(utf8(id)?)?)
        }
        [command, root, map, patch, output @ ..] if command == "current" => {
            let output = match output {
                [] => None,
                [flag, path] if flag == "--out" => Some(Path::new(path)),
                _ => return Err(USAGE.into()),
            };
            current(Path::new(root), PairPaths::new(map, patch)?, output)
        }
        _ => Err(USAGE.into()),
    }
}

fn refresh(root: &Path, paths: PairPaths) -> CliResult<()> {
    let _lock = MapLock::acquire(&paths.lock)?;
    let (map, patch) = paths.read(true)?;
    let (current, patch) = v3::refresh(&map, &patch, root)?;
    protect_manuscript(
        root,
        &map,
        current.snapshot(),
        current.procedure(),
        &[&paths.map, &paths.patch, &paths.lock],
    )?;
    StagedJson::new(&paths.patch, &patch)?.publish()?;
    Ok(())
}

fn apply(paths: PairPaths, id: &PermanentId) -> CliResult<()> {
    let _lock = MapLock::acquire(&paths.lock)?;
    let (map, patch) = paths.read(false)?;
    let (map, patch) = v3::apply(&map, &patch, id)?;
    let staged_patch = StagedJson::new(&paths.patch, &patch)?;
    let staged_map = StagedJson::new(&paths.map, &map)?;
    staged_patch.publish()?;
    staged_map.publish()?;
    Ok(())
}

fn current(root: &Path, paths: PairPaths, output: Option<&Path>) -> CliResult<()> {
    let (map, patch) = paths.read_consistent(true)?;
    let view = v3::current(&map, &patch, root)?;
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
        for _ in 0..3 {
            let (map, patch) = self.read(allow_missing_patch)?;
            if patch.base == map.canonical_hash()? {
                return Ok((map, patch));
            }
            std::thread::yield_now();
        }
        Err("patch base hash does not match the confirmed map (possible concurrent or interrupted apply)".into())
    }
}

fn read_json<T: DeserializeOwned>(file: File, path: &Path) -> CliResult<T> {
    serde_json::from_reader(BufReader::new(file))
        .map_err(|error| format!("{}: {error}", path.display()).into())
}

struct MapLock(PathBuf);

impl MapLock {
    fn acquire(path: &Path) -> CliResult<Self> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| {
                if error.kind() == io::ErrorKind::AlreadyExists {
                    format!("map is locked ({})", path.display())
                } else {
                    format!("{}: {error}", path.display())
                }
            })?;
        Ok(Self(path.to_owned()))
    }
}

impl Drop for MapLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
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
    let directory = parent_directory(root);
    let prior = map
        .units
        .iter()
        .flat_map(|unit| &unit.fragments)
        .map(|fragment| Path::new(&fragment.source_path));
    let scanned = snapshot
        .sources
        .iter()
        .map(|source| Path::new(&source.path));
    let failed = procedure
        .and_then(|procedure| procedure.tex_scan.as_ref())
        .into_iter()
        .flat_map(|scan| &scan.diagnostics)
        .filter_map(failed_input_path);
    if matches_output(root)
        || prior
            .chain(scanned)
            .chain(failed)
            .any(|path| matches_output(&directory.join(path)))
    {
        return Err("a map, patch, lock, or current output names a manuscript source".into());
    }
    Ok(())
}
