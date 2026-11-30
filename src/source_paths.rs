use std::borrow::Cow;
use std::path::{Component, Path};

use crate::{NestedBlock, Snapshot, SourceMap};

pub(crate) fn validate_path(path: &str) -> Result<(), String> {
    if path.contains(['\\', '\0'])
        || path.as_bytes().get(1) == Some(&b':') && path.as_bytes()[0].is_ascii_alphabetic()
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(format!(
            "expected a normalized relative source path inside the base directory, got {path:?}"
        ));
    }
    Ok(())
}

pub(crate) fn validate_prefix(prefix: &str) -> Result<(), String> {
    if !prefix.is_empty() {
        validate_path(prefix).map_err(|error| format!("invalid path_prefix: {error}"))?;
    }
    Ok(())
}

pub(crate) fn relative_slash_path(path: &Path) -> Option<String> {
    let mut relative = String::new();
    for part in path.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        if !relative.is_empty() {
            relative.push('/');
        }
        relative.push_str(name.to_str()?);
    }
    validate_prefix(&relative).ok()?;
    Some(relative)
}

/// Both prefixes lead to the same root directory. Their common suffix is the
/// route from the nearer base to the root. Remove or add the remaining route.
pub(crate) struct PathRebase<'a> {
    remove: &'a str,
    add: &'a str,
}

impl<'a> PathRebase<'a> {
    pub(crate) fn new(mut old: &'a str, mut new: &'a str) -> Self {
        fn split_last(path: &str) -> (&str, &str) {
            path.rsplit_once('/').unwrap_or(("", path))
        }

        while !old.is_empty() && !new.is_empty() {
            let (old_parent, old_name) = split_last(old);
            let (new_parent, new_name) = split_last(new);
            if old_name != new_name {
                break;
            }
            old = old_parent;
            new = new_parent;
        }
        Self {
            remove: old,
            add: new,
        }
    }

    pub(crate) fn replace(&self, path: &mut String) -> Result<(), String> {
        validate_path(path)?;
        let relative = if self.remove.is_empty() {
            path.as_str()
        } else {
            path.strip_prefix(self.remove)
                .and_then(|suffix| suffix.strip_prefix('/'))
                .ok_or_else(|| {
                    format!("source path {path:?} would escape the requested base directory")
                })?
        };
        if !self.add.is_empty() {
            *path = format!("{}/{relative}", self.add);
        } else if !self.remove.is_empty() {
            *path = relative.to_owned();
        }
        Ok(())
    }

    fn snapshot(&self, snapshot: &mut Snapshot, prefix: &str) -> Result<(), String> {
        for source in &mut snapshot.sources {
            self.replace(&mut source.path)?;
        }
        for span in &mut snapshot.traversal {
            self.replace(&mut span.source_path)?;
        }
        for unit in &mut snapshot.units {
            self.nested_blocks(&mut unit.nested_blocks)?;
        }
        prefix.clone_into(&mut snapshot.path_prefix);
        Ok(())
    }

    fn nested_blocks(&self, blocks: &mut [NestedBlock]) -> Result<(), String> {
        for block in blocks {
            for fragment in &mut block.fragments {
                self.replace(&mut fragment.source_path)?;
            }
            self.nested_blocks(&mut block.children)?;
        }
        Ok(())
    }
}

impl SourceMap {
    pub(crate) fn with_path_prefix(&self, prefix: &str) -> Result<Cow<'_, Self>, String> {
        let prefixes: Vec<_> = self
            .history
            .iter()
            .map(|entry| entry.snapshot.path_prefix.as_str())
            .chain(std::iter::once(self.snapshot.path_prefix.as_str()))
            .collect();
        if prefixes.iter().all(|&old| old == prefix) {
            return Ok(Cow::Borrowed(self));
        }

        let mut map = self.clone();
        PathRebase::new(&self.snapshot.path_prefix, prefix).snapshot(&mut map.snapshot, prefix)?;
        for (entry, pair) in map.history.iter_mut().zip(prefixes.windows(2)) {
            PathRebase::new(pair[0], prefix).snapshot(&mut entry.snapshot, prefix)?;
            // Procedure damage uses the paths of its target snapshot.
            let paths = PathRebase::new(pair[1], prefix);
            for span in &mut entry.procedure.damaged_regions {
                paths.replace(&mut span.source_path)?;
            }
            if let Some(scan) = &mut entry.procedure.tex_scan {
                for span in scan
                    .damaged_regions
                    .iter_mut()
                    .flat_map(|region| &mut region.fragments)
                {
                    paths.replace(&mut span.source_path)?;
                }
            }
        }
        Ok(Cow::Owned(map))
    }
}
