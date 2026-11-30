use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::reconciliation::{initialize_tex, reconcile_tex};
use crate::tex::scan_tex;
use crate::v3::{current, UnitStatus};
use crate::{ContentHash, ProofDecisionAuthor, ProofRelation};

use super::*;

struct Manuscript {
    directory: PathBuf,
    root: PathBuf,
}

impl Manuscript {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = loop {
            let directory = std::env::temp_dir().join(format!(
                "tojihimo-v3-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            match fs::create_dir(&directory) {
                Ok(()) => break directory,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{error}"),
            }
        };
        let root = directory.join("main.tex");
        Self { directory, root }
    }

    fn write(&self, text: &str) {
        fs::write(&self.root, text).unwrap();
    }

    fn initial(&self) -> SourceMap {
        initialize_tex(scan_tex(&self.root, "original")).unwrap()
    }

    fn confirmed(&self) -> ConfirmedMap {
        ConfirmedMap::import_v2(&self.initial()).unwrap()
    }
}

impl Drop for Manuscript {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn fixture() -> (Manuscript, ConfirmedMap, Reconciled, Patch) {
    let manuscript = Manuscript::new();
    let heading = r"\section{Results}";
    let split_parent = "a".repeat(22) + &"b".repeat(18);
    let merge_parent = "m".repeat(22);
    let merge_other = "n".repeat(18);
    let deleted = "ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ";
    let changed = "The initial value of the invariant is zero.";
    let moved = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW";
    let end = "Stable concluding paragraph.";
    manuscript.write(
        &[
            heading,
            &split_parent,
            &merge_parent,
            &merge_other,
            deleted,
            changed,
            moved,
            end,
        ]
        .join("\n\n"),
    );
    let map = manuscript.confirmed();
    let add = "VXVXVXVXVXVXVXVXVXVXVXVXVXVXVXVXVXVX";
    let merged = merge_parent + &merge_other;
    manuscript.write(
        &[
            heading,
            &"a".repeat(22),
            add,
            &"b".repeat(18),
            &merged,
            moved,
            "The initial value of the invariant is one.",
            end,
        ]
        .join("\n\n"),
    );
    let (current, patch) = refresh(&map, &Patch::empty(&map).unwrap(), &manuscript.root).unwrap();
    (manuscript, map, current, patch)
}

#[test]
fn every_order_of_applying_the_mixed_patch_reaches_the_same_current_units() {
    let (_, map, current, patch) = fixture();
    let expected = SnapshotRecords::new(current.snapshot());
    let units: Vec<_> = current
        .snapshot
        .units
        .iter()
        .map(|unit| expected.record(unit).unwrap())
        .collect();
    let kinds: Vec<_> = patch.entries.values().map(|entry| entry.kind).collect();
    assert_eq!(kinds.len(), 6, "{kinds:?}");
    for kind in [
        EntryKind::Add,
        EntryKind::Change,
        EntryKind::Delete,
        EntryKind::Split,
        EntryKind::Merge,
    ] {
        assert!(kinds.contains(&kind), "{kinds:?}");
    }
    let expected = compose(&map, &patch).unwrap();
    assert_eq!(expected.units, units);

    fn permute(map: &ConfirmedMap, patch: &Patch, expected: &ConfirmedMap) -> usize {
        if patch.entries.is_empty() {
            assert_eq!(map, expected);
            return 1;
        }
        patch
            .entries
            .keys()
            .map(|id| {
                let (next, rest) = apply(map, patch, id).unwrap();
                permute(&next, &rest, expected)
            })
            .sum()
    }

    assert_eq!(permute(&map, &patch, &expected), 720);
}

#[test]
fn show_and_apply_find_the_same_split_and_merge_for_all_member_ids() {
    let (_, map, _, patch) = fixture();
    for kind in [EntryKind::Split, EntryKind::Merge] {
        let (key, entry) = patch
            .entries
            .iter()
            .find(|(_, entry)| entry.kind == kind)
            .unwrap();
        assert!(entry.ids().len() > 1);
        let expected = show(&map, &patch, key).unwrap();
        let bytes = serde_json::to_vec(&expected).unwrap();
        let applied = apply(&map, &patch, key).unwrap();
        for id in entry.ids() {
            assert_eq!(
                serde_json::to_vec(&show(&map, &patch, id).unwrap()).unwrap(),
                bytes
            );
            assert_eq!(apply(&map, &patch, id).unwrap(), applied);
        }
    }
}

#[test]
fn rejects_wrong_before_hash_unknown_anchor_and_wrong_base() {
    let (_, map, _, patch) = fixture();
    let key = patch
        .entries
        .iter()
        .find(|(_, entry)| entry.kind == EntryKind::Change)
        .unwrap()
        .0;
    let mut wrong_hash = patch.clone();
    wrong_hash.entries.get_mut(key).unwrap().before[0].content_hash =
        ContentHash::of_fragments(["wrong"]);
    assert!(apply(&map, &wrong_hash, key)
        .unwrap_err()
        .contains("before hash"));
    let mut wrong_anchor = patch.clone();
    wrong_anchor.entries.get_mut(key).unwrap().after_anchor =
        Some(PermanentId::new("p-ffffffffffff").unwrap());
    assert!(apply(&map, &wrong_anchor, key)
        .unwrap_err()
        .contains("after_anchor"));
    let (_, rebased) = apply(&map, &patch, key).unwrap();
    assert!(compose(&map, &rebased).unwrap_err().contains("base hash"));
}

#[test]
fn refresh_preserves_new_ids_and_skips_random_collisions() {
    fn bytes(n: u8) -> [u8; 6] {
        [0, 0, 0, 0, 0, n]
    }
    fn id(n: u8) -> PermanentId {
        PermanentId::new(format!("p-{n:012x}")).unwrap()
    }

    let manuscript = Manuscript::new();
    manuscript.write("A stable introductory paragraph.");
    let mut map = manuscript.confirmed();
    map.retired.insert(id(2));
    assert_eq!(map.units[0].id, id(1));

    manuscript.write("A stable introductory paragraph.\n\nBBBBBBBBBBBBBBBBBBBB");
    let mut rng = [1, 2, 3].into_iter();
    let (_, patch) = refresh_with_rng(
        &map,
        &Patch::empty(&map).unwrap(),
        &manuscript.root,
        &ScanOptions::default(),
        || Ok(bytes(rng.next().unwrap())),
    )
    .unwrap();
    assert!(patch.entries.contains_key(&id(3)));

    manuscript.write("A stable introductory paragraph.\n\nBBBBBBBBBBBBBBBBBBBx\n\nCCCCCCCCCCCCCCCCCCCC\n\nDDDDDDDDDDDDDDDDDDDD");
    let mut rng = [1, 2, 3, 4, 4, 5].into_iter();
    let (current, refreshed) = refresh_with_rng(
        &map,
        &patch,
        &manuscript.root,
        &ScanOptions::default(),
        || Ok(bytes(rng.next().unwrap())),
    )
    .unwrap();
    assert_eq!(current.snapshot.units[1].id, Some(id(3)));
    assert_eq!(
        refreshed.entries.keys().cloned().collect::<Vec<_>>(),
        [id(3), id(4), id(5)]
    );
    assert!(show(&map, &refreshed, &id(3)).unwrap().after[0]
        .text()
        .contains("BBBBBBBBBBBBBBBBBBBx"));
}

#[test]
fn blocked_old_ids_keep_exact_text_and_recover_after_multiple_failed_scans() {
    let manuscript = Manuscript::new();
    let original = "Paragraph whose correspondence needs review.";
    manuscript.write(original);
    let map = manuscript.confirmed();
    let id = &map.units[0].id;
    manuscript.write(&format!("{original}\n\n{original}"));
    let (_, blocked) = refresh(&map, &Patch::empty(&map).unwrap(), &manuscript.root).unwrap();

    let shown = show(&map, &blocked, id).unwrap();
    assert_eq!(shown.kind, EntryKind::Blocked);
    assert_eq!(shown.before[0].text(), original);
    assert_eq!(shown.blocks[0].retained[0].text(), original);
    assert_eq!(shown.blocks[0].observed.len(), 2);
    assert!(!shown.blocks[0].candidates.is_empty());
    assert_eq!(compose(&map, &blocked).unwrap(), map);
    assert!(apply(&map, &blocked, id).unwrap_err().contains("blocked"));
    let view = current(&map, &blocked, &manuscript.root).unwrap();
    assert!(view.matches_saved_patch);
    assert!(view
        .units
        .iter()
        .all(|unit| unit.statuses == [UnitStatus::Blocked]
            && unit.entry_key.as_ref() == Some(id)
            && !unit.blocks.is_empty()));
    assert_eq!(view.missing[0].status, UnitStatus::Blocked);

    manuscript.write("Paragraph whose correspondence needs {review.\n");
    let (_, damaged) = refresh(&map, &blocked, &manuscript.root).unwrap();
    assert_eq!(
        show(&map, &damaged, id).unwrap().blocks[0].reason,
        BlockReason::PendingDamage
    );
    manuscript.write("Paragraph whose correspondence needs revision.");
    let (current, repaired) = refresh(&map, &damaged, &manuscript.root).unwrap();
    assert_eq!(current.snapshot.units[0].id.as_ref(), Some(id));
    assert_eq!(show(&map, &repaired, id).unwrap().kind, EntryKind::Change);
}

#[test]
fn damaged_new_unit_keeps_its_unaccepted_id_until_repair() {
    let manuscript = Manuscript::new();
    manuscript.write("An introductory paragraph.");
    let map = manuscript.confirmed();
    manuscript.write("An introductory paragraph.\n\nA new paragraph awaits confirmation.");
    let (_, proposed) = refresh(&map, &Patch::empty(&map).unwrap(), &manuscript.root).unwrap();
    let id = proposed.entries.keys().next().unwrap();
    manuscript.write("An introductory paragraph.\n\nA new paragraph awaits {confirmation.\n");
    let (_, damaged) = refresh(&map, &proposed, &manuscript.root).unwrap();
    let blocked = show(&map, &damaged, id).unwrap();
    assert!(blocked.before.is_empty());
    assert_eq!(blocked.kind, EntryKind::Blocked);
    assert_eq!(compose(&map, &damaged).unwrap(), map);
    manuscript.write("An introductory paragraph.\n\nA new paragraph awaits further confirmation.");
    let (c, repaired) = refresh(&map, &damaged, &manuscript.root).unwrap();
    assert_eq!(c.snapshot.units[1].id.as_ref(), Some(id));
    assert_eq!(show(&map, &repaired, id).unwrap().kind, EntryKind::Add);
}

#[test]
fn view_matches_show_for_each_kind_and_exposes_positions_and_section_paths() {
    let (manuscript, map, _, patch) = fixture();
    let view = current(&map, &patch, &manuscript.root).unwrap();
    assert!(view.matches_saved_patch);
    for status in [
        UnitStatus::Confirmed,
        UnitStatus::Added,
        UnitStatus::Changed,
        UnitStatus::Moved,
        UnitStatus::SplitChild,
        UnitStatus::SplitParent,
        UnitStatus::MergeSurvivor,
    ] {
        assert!(
            view.units
                .iter()
                .any(|unit| unit.statuses.contains(&status)),
            "{status:?}"
        );
    }
    assert!(view
        .missing
        .iter()
        .any(|unit| unit.status == UnitStatus::Deleted));
    assert!(view
        .missing
        .iter()
        .any(|unit| unit.status == UnitStatus::MergeRetired));
    assert!(view.units[1..]
        .iter()
        .all(|unit| unit.section_path[0].title.as_deref() == Some("Results")));
    for unit in &view.units {
        if let Some(key) = &unit.entry_key {
            assert!(unit.matches_saved_patch);
            let entry = show(&map, &patch, key).unwrap();
            let record = entry
                .after
                .iter()
                .find(|record| Some(&record.id) == unit.id.as_ref())
                .unwrap();
            let exact: String = unit
                .positions
                .iter()
                .map(|span| {
                    let source = view
                        .snapshot
                        .sources
                        .iter()
                        .find(|source| source.path == span.source_path)
                        .unwrap();
                    &source.original_text[span.range.start..span.range.end]
                })
                .collect();
            assert_eq!(record.text(), exact);
        }
    }
    for unit in &view.missing {
        assert!(unit.matches_saved_patch);
        assert!(show(&map, &patch, &unit.entry_key)
            .unwrap()
            .before
            .contains(&unit.unit));
    }
}

#[test]
fn import_carries_decisions_nested_offsets_and_v2_merge_lineage() {
    let manuscript = Manuscript::new();
    let theorem = "\\begin{theorem}Café.\\begin{lemma}λ\\end{lemma}\\end{theorem}";
    let proof = "\\begin{proof}Proof text.\\end{proof}";
    let first = "a".repeat(22);
    let second = "b".repeat(18);
    manuscript.write(&[theorem, proof, &first, &second].join("\n\n"));
    let old = manuscript.initial();

    manuscript.write(&[theorem, proof, &(first + &second)].join("\n\n"));
    let mut v2 = reconcile_tex(&old, scan_tex(&manuscript.root, "merged")).unwrap();
    let theorem_id = v2.snapshot.units[0].id.clone().unwrap();
    v2.snapshot.units[1].proof_of = Some(ProofRelation::Decided {
        theorem_id: theorem_id.clone(),
        decided_by: ProofDecisionAuthor::Human,
        rationale: "Reviewed.".into(),
    });
    let imported = ConfirmedMap::import_v2(&v2).unwrap();
    let round_trip: ConfirmedMap =
        serde_json::from_slice(&serde_json::to_vec_pretty(&imported).unwrap()).unwrap();
    round_trip.validate().unwrap();
    assert_eq!(imported, round_trip);
    assert_eq!(
        imported.canonical_hash().unwrap(),
        round_trip.canonical_hash().unwrap()
    );
    let retired = old.snapshot.units[3].id.as_ref().unwrap();
    assert_eq!(imported.merged_into[retired], imported.units[2].id);
    assert!(imported.retired.contains(retired));
    let block = &imported.units[0].nested_blocks[0];
    let text = imported.units[0].text();
    assert_eq!(
        &text[block.ranges[0].start..block.ranges[0].end],
        "\\begin{lemma}λ\\end{lemma}"
    );
    assert!(matches!(imported.units[1].proof_of,
        Some(super::super::ProofLink::Decided { theorem_id: ref id, .. }) if id == &theorem_id));

    let a = ConfirmedMap::import_v2(&old).unwrap();
    let c = Reconciled::from_v2(&v2).unwrap();
    assert_eq!(compose(&a, &diff(&a, &c).unwrap()).unwrap(), imported);
}

#[test]
fn refreshed_patch_serializes_identically_to_legacy_matching() {
    let manuscript = Manuscript::new();
    manuscript.write(
        "\\section{One}\n\nRepeated note.\n\n\
        αααααααααααααααααααα文文文文文文\n\n\
        \\section{Two}\n\nRepeated note.\n\nAn independent paragraph.\n",
    );
    let map = manuscript.confirmed();
    let saved = Patch::empty(&map).unwrap();
    manuscript.write(
        "\\section{Two}\n\nRepeated note.\n\n\
        A new observation.\n\n\\section{One}\n\nRepeated note.\n\n\
        αααααααααααααααααααα\n\n文文文文文文\n",
    );
    let run = || {
        let mut id = 0u64;
        let (current, patch) = refresh_with_rng(
            &map,
            &saved,
            &manuscript.root,
            &ScanOptions::default(),
            || {
                id += 1;
                Ok(id.to_be_bytes()[2..].try_into().unwrap())
            },
        )
        .unwrap();
        serde_json::to_vec(&(current.snapshot(), current.procedure(), patch)).unwrap()
    };
    let legacy = crate::performance::with_legacy(run);
    assert_eq!(run(), legacy);
}

#[test]
fn base_change_preserves_saved_v3_correspondence() {
    use crate::v3::{decide, Decision, DecisionAuthor};

    let mut manuscript = Manuscript::new();
    let book = manuscript.directory.join("book");
    fs::create_dir(&book).unwrap();
    manuscript.root = book.join("main.tex");
    let original = "Paragraph whose correspondence needs review.";
    manuscript.write(original);
    let map = manuscript.confirmed();
    let id = &map.units[0].id;

    let empty = Patch::empty(&map).unwrap();
    let local = ScanOptions { base: Some(book) };
    let (_, default_patch) = refresh(&map, &empty, &manuscript.root).unwrap();
    let (_, local_patch) = refresh_with_options(&map, &empty, &manuscript.root, &local).unwrap();
    assert_eq!(
        serde_json::to_vec(&default_patch).unwrap(),
        serde_json::to_vec(&local_patch).unwrap()
    );

    manuscript.write(&format!("{original}\n\n{original}"));
    let (_, blocked) = refresh(&map, &empty, &manuscript.root).unwrap();
    let saved = decide(
        &map,
        &blocked,
        id,
        Decision::As(0),
        DecisionAuthor::Human,
        None,
    )
    .unwrap();
    let (applied, remaining) = apply(&map, &saved, id).unwrap();

    let workspace = ScanOptions {
        base: Some(manuscript.directory.clone()),
    };
    for (map, patch) in [(&map, &saved), (&applied, &remaining)] {
        let (reconciled, patch) =
            refresh_with_options(map, patch, &manuscript.root, &workspace).unwrap();
        assert!(reconciled.diagnostics().is_empty());
        assert!(reconciled.snapshot.unit_by_id(id).is_some());
        assert_eq!(patch.path_prefix, "book");
        assert_eq!(
            patch.decisions[id].observed.fragments[0].source_path,
            "book/main.tex"
        );
        assert_eq!(patch.decisions[id].output_id, *id);
        patch.validate(map).unwrap();
    }
}
