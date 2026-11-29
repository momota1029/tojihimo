//! Publish both versioned artifacts at a single filesystem commit point.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::{ChangeProcedure, Resolution, ReviewStatus, SourceMap};

/// Both artifacts as stored at a single publication path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedPair {
    pub source_map: SourceMap,
    pub change_procedure: ChangeProcedure,
}

impl PublishedPair {
    /// Check the map, its eligibility for publication, and the paired procedure.
    pub fn validate(&self) -> Result<(), String> {
        self.source_map.validate()?;
        if self.source_map.publishable_procedure()? != &self.change_procedure {
            return Err("published procedure differs from the map's incoming procedure".into());
        }
        Ok(())
    }
}

impl SourceMap {
    /// The procedure leading to this map's current snapshot, if present.
    pub fn latest_procedure(&self) -> Option<&ChangeProcedure> {
        self.history.last().map(|entry| &entry.procedure)
    }

    fn publishable_procedure(&self) -> Result<&ChangeProcedure, String> {
        let procedure = self
            .latest_procedure()
            .ok_or("the map has no incoming change procedure")?;
        if procedure
            .changes
            .iter()
            .any(|change| change.review_status == ReviewStatus::Rejected)
        {
            return Err("rejected changes prevent publication".into());
        }
        Ok(procedure)
    }

    /// Check whether a validated map's current snapshot meets strict publication requirements.
    ///
    /// Scan damage and unresolved identities block strict publication.
    /// Review status can remain pending for resolved changes.
    pub fn confirmed_procedure(&self) -> Result<&ChangeProcedure, String> {
        let procedure = self.publishable_procedure()?;
        if !procedure.damaged_regions.is_empty()
            || procedure
                .tex_scan
                .as_ref()
                .is_some_and(|scan| !scan.is_clean() || !scan.damaged_regions.is_empty())
            || self.snapshot.units.iter().any(|unit| unit.is_damaged())
        {
            return Err("scan damage prevents publication".into());
        }
        if self.snapshot.units.iter().any(|unit| unit.id.is_none())
            || procedure.changes.iter().any(|change| {
                matches!(
                    change.resolution,
                    Resolution::Unresolved { .. } | Resolution::PendingDamage { .. }
                )
            })
        {
            return Err("unresolved changes prevent publication".into());
        }
        Ok(procedure)
    }
}

/// Atomically replace the destination with a validated map and its incoming procedure.
///
/// The pair is staged and synced in the destination directory, then published
/// with a single rename. Readers deserializing `PublishedPair` from one open
/// file see one complete version. An error before or during rename leaves the
/// previous publication in place.
pub fn publish_map(map: &SourceMap, destination: impl AsRef<Path>) -> io::Result<()> {
    publish_with(map, destination.as_ref(), false, || Ok(()))
}

/// Atomically publish a map only if its latest scan and identities meet strict requirements.
pub fn publish_confirmed(map: &SourceMap, destination: impl AsRef<Path>) -> io::Result<()> {
    publish_with(map, destination.as_ref(), true, || Ok(()))
}

fn publish_with(
    map: &SourceMap,
    destination: &Path,
    strict: bool,
    before_rename: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    #[derive(Serialize)]
    struct Pair<'a> {
        source_map: &'a SourceMap,
        change_procedure: &'a ChangeProcedure,
    }

    map.validate().map_err(invalid_data)?;
    let procedure = if strict {
        map.confirmed_procedure()
    } else {
        map.publishable_procedure()
    }
    .map_err(invalid_data)?;
    let stage = StagedJson::new(
        destination,
        &Pair {
            source_map: map,
            change_procedure: procedure,
        },
    )?;
    before_rename()?;
    stage.publish()
}

/// A complete JSON file staged in its destination directory.
pub struct StagedJson {
    stage: Stage,
    destination: PathBuf,
}

impl StagedJson {
    pub fn new(destination: &Path, value: &impl Serialize) -> io::Result<Self> {
        let file_name = destination.file_name().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "expected an output file path")
        })?;
        let directory = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .canonicalize()?;
        let destination = directory.join(file_name);
        let (stage, file) = Stage::create(&directory, &destination)?;
        let mut writer = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut writer, value)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        Ok(Self { stage, destination })
    }

    pub fn publish(mut self) -> io::Result<()> {
        fs::rename(&self.stage.path, &self.destination)?;
        self.stage.path.clear();
        Ok(())
    }

    /// Replace the destination and sync the directory entry.
    pub fn publish_synced(self) -> io::Result<()> {
        let directory = self
            .destination
            .parent()
            .expect("absolute destination")
            .to_owned();
        self.publish()?;
        sync_directory(&directory)
    }

    /// Publish to a new path atomically, failing if the destination already exists.
    pub fn publish_new(self) -> io::Result<()> {
        fs::hard_link(&self.stage.path, &self.destination)?;
        sync_directory(self.destination.parent().expect("absolute destination"))
    }
}

/// Sync directory metadata on platforms where directories can be synced.
pub fn sync_directory(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    match File::open(directory)?.sync_all() {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
            ) =>
        {
            Ok(())
        }
        result => result,
    }
    #[cfg(not(unix))]
    {
        let _ = directory;
        Ok(())
    }
}

fn invalid_data(reason: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

struct Stage {
    path: PathBuf,
}

impl Stage {
    fn create(directory: &Path, destination: &Path) -> io::Result<(Self, File)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let index = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = directory.join(format!(".tojihimo-{}-{index}.tmp", std::process::id()));
            if path == destination {
                continue;
            }
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((Self { path }, file)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reconciliation::{initialize_tex, reconcile_tex};
    use crate::tex::scan_tex;

    struct Workspace(PathBuf);

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn injected_pre_rename_failure_preserves_manuscript_prior_map_and_output_pair() {
        let workspace = Workspace(
            std::env::temp_dir().join(format!("tojihimo-publication-{}", std::process::id())),
        );
        fs::create_dir(&workspace.0).unwrap();
        let root = workspace.0.join("main.tex");
        let prior_path = workspace.0.join("prior.json");
        let output = workspace.0.join("published.json");

        fs::write(&root, "Original manuscript.\n\nText to repair.").unwrap();
        let prior = initialize_tex(scan_tex(&root, "v1")).unwrap();
        let prior_bytes = serde_json::to_vec(&prior).unwrap();
        fs::write(&prior_path, &prior_bytes).unwrap();
        publish_confirmed(&prior, &output).unwrap();
        let output_bytes = fs::read(&output).unwrap();
        let original: PublishedPair = serde_json::from_slice(&output_bytes).unwrap();
        original.validate().unwrap();

        let manuscript_bytes = "Original manuscript.\n\nText to {repair.\n".as_bytes();
        fs::write(&root, manuscript_bytes).unwrap();
        let prior_map = serde_json::from_slice(&fs::read(&prior_path).unwrap()).unwrap();
        let updated = reconcile_tex(&prior_map, scan_tex(&root, "v2")).unwrap();

        assert!(updated.confirmed_procedure().is_err());
        let error = publish_with(&updated, &output, false, || {
            let stage = fs::read_dir(&workspace.0)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .find(|path| path.extension().is_some_and(|ext| ext == "tmp"))
                .expect("the complete new pair is staged in the destination directory");
            let staged: PublishedPair = serde_json::from_slice(&fs::read(stage).unwrap()).unwrap();
            staged.validate().unwrap();
            assert_eq!(staged.source_map, updated);
            assert_eq!(fs::read(&output).unwrap(), output_bytes);
            Err(io::Error::other("injected failure before rename"))
        })
        .unwrap_err();

        assert_eq!(error.to_string(), "injected failure before rename");
        assert_eq!(fs::read(&root).unwrap(), manuscript_bytes);
        assert_eq!(fs::read(&prior_path).unwrap(), prior_bytes);
        assert_eq!(fs::read(&output).unwrap(), output_bytes);
        assert_eq!(fs::read_dir(&workspace.0).unwrap().count(), 3);

        publish_map(&updated, &output).unwrap();
        let published: PublishedPair = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
        published.validate().unwrap();
        assert_eq!(published.source_map, updated);
        assert_eq!(published.change_procedure.base_version, "v1");
        assert_eq!(published.change_procedure.target_version, "v2");
        assert_eq!(fs::read(&root).unwrap(), manuscript_bytes);
        assert_eq!(fs::read(&prior_path).unwrap(), prior_bytes);
        assert_eq!(fs::read_dir(&workspace.0).unwrap().count(), 3);
    }
}
