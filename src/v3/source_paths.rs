use std::borrow::Cow;

use crate::source_paths::PathRebase;

use super::{Block, ConfirmedMap, Fragment, Patch, PatchEntry};

impl ConfirmedMap {
    pub(super) fn with_path_prefix(&self, prefix: &str) -> Result<Cow<'_, Self>, String> {
        if self.path_prefix == prefix {
            return Ok(Cow::Borrowed(self));
        }

        let paths = PathRebase::new(&self.path_prefix, prefix);
        let mut map = self.clone();
        for unit in &mut map.units {
            rebase_fragments(&mut unit.fragments, &paths)?;
        }
        prefix.clone_into(&mut map.path_prefix);
        Ok(Cow::Owned(map))
    }
}

impl Patch {
    pub(super) fn with_path_prefix(&self, prefix: &str) -> Result<Cow<'_, Self>, String> {
        if self.path_prefix == prefix {
            return Ok(Cow::Borrowed(self));
        }

        let paths = PathRebase::new(&self.path_prefix, prefix);
        let mut patch = self.clone();
        for entry in patch.entries.values_mut() {
            rebase_entry(entry, &paths)?;
        }
        for block in &mut patch.unkeyed {
            rebase_block(block, &paths)?;
        }
        for decision in patch.decisions.values_mut() {
            rebase_fragments(&mut decision.observed.fragments, &paths)?;
        }
        if let Some(transaction) = &mut patch.in_flight {
            for entry in transaction.entry.iter_mut().chain(&mut transaction.entries) {
                rebase_entry(entry, &paths)?;
            }
        }
        prefix.clone_into(&mut patch.path_prefix);
        Ok(Cow::Owned(patch))
    }
}

fn rebase_entry(entry: &mut PatchEntry, paths: &PathRebase<'_>) -> Result<(), String> {
    for unit in &mut entry.after {
        rebase_fragments(&mut unit.fragments, paths)?;
    }
    for block in &mut entry.blocks {
        rebase_block(block, paths)?;
    }
    Ok(())
}

fn rebase_block(block: &mut Block, paths: &PathRebase<'_>) -> Result<(), String> {
    for unit in &mut block.retained {
        rebase_fragments(&mut unit.fragments, paths)?;
    }
    for unit in &mut block.observed {
        rebase_fragments(&mut unit.fragments, paths)?;
    }
    Ok(())
}

fn rebase_fragments(fragments: &mut [Fragment], paths: &PathRebase<'_>) -> Result<(), String> {
    for fragment in fragments {
        paths.replace(&mut fragment.source_path)?;
    }
    Ok(())
}
