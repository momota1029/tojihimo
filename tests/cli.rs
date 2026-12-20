use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;
use tojihimo::publication::{publish_confirmed, publish_map, PublishedPair};
use tojihimo::reconciliation::{initialize_tex, reconcile_tex};
use tojihimo::tex::{preview_tex, scan_tex, DiagnosticKind, Severity};
use tojihimo::{ByteRange, ChangeKind, LookupOrder, RecoveryKind, Resolution, SourceMap, UnitKind};

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "tojihimo-cli-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_tojihimo"))
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read_pair(path: &Path) -> PublishedPair {
    let pair: PublishedPair = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    pair.validate().unwrap();
    pair
}

fn assert_success(output: Output) -> Vec<u8> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn cli_publishes_ambiguity_and_recovers_when_the_duplicate_is_removed() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    let output = workspace.path("map.json");
    let original = "A stable paragraph.\n\nA duplicate paragraph.";
    fs::write(&root, original).unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "map.json"]));
    let prior = read_pair(&output);
    let prior_bytes = fs::read(&output).unwrap();

    let ambiguous = "A stable paragraph.\n\nA duplicate paragraph.\n\nA duplicate paragraph.";
    fs::write(&root, ambiguous).unwrap();
    let next = workspace.path("v2.json");
    fs::copy(&output, &next).unwrap();
    let refused = workspace.run(&[
        "update", "--strict", "main.tex", "v2", "map.json", "v2.json",
    ]);
    assert_eq!(refused.status.code(), Some(1));
    let proposal: SourceMap = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(fs::read(&output).unwrap(), prior_bytes);
    assert_eq!(fs::read(&next).unwrap(), prior_bytes);

    assert_success(workspace.run(&["update", "main.tex", "v2", "map.json", "v2.json"]));
    let partial = read_pair(&next);
    assert_eq!(partial.source_map, proposal);
    assert_eq!(partial.change_procedure.base_version, "v1");
    assert_eq!(partial.change_procedure.target_version, "v2");
    assert_eq!(
        partial.source_map.history.last().unwrap().snapshot,
        prior.source_map.snapshot
    );
    let [change] = partial.change_procedure.changes.as_slice() else {
        panic!("expected one unresolved change");
    };
    let Resolution::Unresolved {
        stale: Some(stale),
        candidates,
    } = &change.resolution
    else {
        panic!("expected an unresolved correspondence with a pending ID");
    };
    let original_id = prior.source_map.snapshot.units[1].id.as_ref().unwrap();
    assert_eq!(stale.len(), 1);
    assert_eq!(
        (&stale[0].id, stale[0].version.as_str(), stale[0].unit),
        (original_id, "v1", 1)
    );
    assert_eq!(change.before, [1]);
    assert_eq!(change.after, [1, 2]);
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].before, [1]);
    assert_eq!(candidates[0].after, [1]);
    assert_eq!(candidates[1].before, [1]);
    assert_eq!(candidates[1].after, [2]);
    assert_eq!(
        partial.source_map.snapshot.units[0].id,
        prior.source_map.snapshot.units[0].id
    );
    assert!(partial.source_map.snapshot.units[1..]
        .iter()
        .all(|unit| unit.id.is_none()));
    assert_eq!(fs::read_to_string(&root).unwrap(), ambiguous);

    assert_success(workspace.run(&["update", "main.tex", "v3", "v2.json", "v3.json"]));
    let still_partial = read_pair(&workspace.path("v3.json"));
    assert!(still_partial.change_procedure.changes.iter().any(|change| {
        matches!(&change.resolution, Resolution::Unresolved { stale: Some(ids), candidates }
            if ids == stale && candidates.len() == 2
                && candidates.iter().all(|candidate| candidate.stale_ids == [original_id.clone()]))
    }));
    assert!(still_partial.source_map.snapshot.units[1..]
        .iter()
        .all(|unit| unit.id.is_none()));

    fs::write(&root, original).unwrap();
    assert_success(workspace.run(&["update", "--strict", "main.tex", "v4", "v3.json", "v4.json"]));
    let recovered = read_pair(&workspace.path("v4.json"));
    assert_eq!(
        recovered.source_map.snapshot.units,
        prior.source_map.snapshot.units
    );
    assert!(recovered.change_procedure.changes.iter().any(|change| {
        matches!(&change.resolution, Resolution::Recovered { stale: ids, kind: RecoveryKind::Restore } if ids == stale)
    }));
}

#[test]
fn cli_publishes_damage_and_restores_the_original_id_after_repair() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    let output = workspace.path("map.json");
    let clean = "Before.\r\n\r\nDamaged {未完成。}\r\n\r\nAfter.";
    fs::write(&root, clean).unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "map.json"]));
    let prior = read_pair(&output);
    let prior_bytes = fs::read(&output).unwrap();

    let damaged = "Before.\r\n\r\nDamaged {未完成。\r\n\r\nAfter.";
    fs::write(&root, damaged).unwrap();
    let next = workspace.path("v2.json");
    let refused = workspace.run(&[
        "update", "--strict", "main.tex", "v2", "map.json", "v2.json",
    ]);
    assert_eq!(refused.status.code(), Some(1));
    let proposal: SourceMap = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(fs::read(&output).unwrap(), prior_bytes);
    assert!(!next.exists());

    assert_success(workspace.run(&["update", "main.tex", "v2", "map.json", "v2.json"]));
    let partial = read_pair(&next);
    assert_eq!(partial.source_map, proposal);
    let old = &prior.source_map.snapshot.units;
    let current = &partial.source_map.snapshot.units;
    assert_eq!(current[0].id, old[0].id);
    assert!(current[1].id.is_none());
    assert_eq!(current[2].id, old[2].id);
    let [change] = partial.change_procedure.changes.as_slice() else {
        panic!("expected one pending damage change");
    };
    let Resolution::PendingDamage { stale, candidates } = &change.resolution else {
        panic!("expected a pending damage change with evidence");
    };
    assert_eq!(change.after, [1]);
    assert_eq!(stale.len(), 1);
    assert_eq!(Some(&stale[0].id), old[1].id.as_ref());
    assert_eq!(stale[0].version, "v1");
    assert_eq!(stale[0].unit, 1);
    assert!(candidates
        .iter()
        .any(|candidate| candidate.before == [1] && candidate.after == [1]));
    assert_eq!(fs::read_to_string(&root).unwrap(), damaged);

    fs::write(&root, clean).unwrap();
    assert_success(workspace.run(&["update", "--strict", "main.tex", "v3", "v2.json", "v3.json"]));
    let repaired = read_pair(&workspace.path("v3.json"));
    assert_eq!(repaired.source_map.snapshot.units, *old);
    assert!(repaired.change_procedure.changes.iter().any(|change| {
        matches!(&change.resolution, Resolution::Recovered { stale: ids, kind: RecoveryKind::Restore } if ids == stale)
    }));
}

#[test]
fn cli_keeps_ids_pending_for_unterminated_verbatim() {
    check_unterminated_opaque_update(r"\begin{verbatim}", r"\end{verbatim}");
}

#[test]
fn cli_keeps_ids_pending_for_unterminated_conditional() {
    check_unterminated_opaque_update(r"\iffalse", r"\fi");
}

fn check_unterminated_opaque_update(opener: &str, closer: &str) {
    let workspace = Workspace::new();
    let part = workspace.path("part.tex");
    let output = workspace.path("map.json");
    fs::write(
        workspace.path("main.tex"),
        "Before.\n\n\\include{part}\n\nAfter.",
    )
    .unwrap();
    let example = format!("Example:\r\n{opener}\r\n\\input{{missing}}\r\n");
    let visible = "An affected paragraph.\r\n\r\nAnother affected paragraph.";
    let clean = format!("{example}{closer}\r\n\r\n{visible}");
    fs::write(&part, &clean).unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "map.json"]));
    let prior = read_pair(&output);
    let prior_bytes = fs::read(&output).unwrap();
    let old_units = &prior.source_map.snapshot.units;
    assert_eq!(old_units.len(), 5);

    fs::write(&part, format!("{example}\r\n\r\n{visible}")).unwrap();
    let next = workspace.path("v2.json");
    let refused = workspace.run(&[
        "update", "--strict", "main.tex", "v2", "map.json", "v2.json",
    ]);
    assert_eq!(refused.status.code(), Some(1));
    let proposal: SourceMap = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(fs::read(&output).unwrap(), prior_bytes);
    assert!(!next.exists());

    assert_success(workspace.run(&["update", "main.tex", "v2", "map.json", "v2.json"]));
    let partial = read_pair(&next);
    assert_eq!(partial.source_map, proposal);
    let current = &partial.source_map.snapshot.units;
    assert_eq!(current.len(), 3);
    assert_eq!(current[0].id, old_units[0].id);
    assert!(current[1].is_damaged());
    assert!(current[1].id.is_none());
    assert_eq!(current[2].id, old_units[4].id);

    let mut pending_ids = Vec::new();
    for change in &partial.change_procedure.changes {
        let Resolution::PendingDamage { stale, .. } = &change.resolution else {
            panic!("expected pending damage, got {change:?}");
        };
        pending_ids.extend(stale.iter().map(|unit| &unit.id));
    }
    let mut affected_ids: Vec<_> = old_units[1..4]
        .iter()
        .map(|unit| unit.id.as_ref().unwrap())
        .collect();
    pending_ids.sort();
    affected_ids.sort();
    assert_eq!(pending_ids, affected_ids);

    fs::write(&part, clean).unwrap();
    assert_success(workspace.run(&["update", "--strict", "main.tex", "v3", "v2.json", "v3.json"]));
    assert_eq!(
        read_pair(&workspace.path("v3.json"))
            .source_map
            .snapshot
            .units,
        *old_units
    );
}

#[test]
fn cli_previews_damage_and_refuses_damaged_initial_publication() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    let damaged = "Before.\r\n\r\nDamaged {未完成。\r\n\r\nAfter.";
    fs::write(&root, damaged).unwrap();
    let preview = preview_tex(&root, "draft");
    assert!(!preview.clean);
    let damage = preview.cards[1].damage.as_ref().unwrap();
    let region = &preview.damaged_regions[damage.region_indices[0]];
    assert_eq!(
        preview.diagnostics[region.diagnostic].path,
        root.canonicalize().unwrap()
    );
    assert_eq!(region.fragments[0].source_path, "main.tex");
    assert_eq!(preview.cards[1].text, "Damaged {未完成。");
    assert_eq!(preview.cards[2].text, "After.");
    let preview_bytes = assert_success(workspace.run(&["preview", "main.tex", "draft"]));
    assert_eq!(
        serde_json::from_slice::<Value>(&preview_bytes).unwrap(),
        serde_json::to_value(preview).unwrap()
    );

    let refused = workspace.run(&["init", "main.tex", "draft", "map.json"]);
    assert!(!refused.status.success());
    let proposal: SourceMap = serde_json::from_slice(&refused.stdout).unwrap();
    let evidence = proposal
        .latest_procedure()
        .unwrap()
        .tex_scan
        .as_ref()
        .unwrap();
    assert!(!evidence.is_clean());
    assert_eq!(fs::read_to_string(&root).unwrap(), damaged);
    assert!(!workspace.path("map.json").exists());
}

#[test]
fn cli_lookup_keeps_each_repeated_occurrence_in_the_requested_order() {
    let workspace = Workspace::new();
    let part = "First café.\n\nSecond paragraph.";
    fs::write(
        workspace.path("main.tex"),
        "\\include{part}\n\\include{part}",
    )
    .unwrap();
    fs::write(workspace.path("part.tex"), part).unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "map.json"]));
    let standalone = read_pair(&workspace.path("map.json")).source_map;
    fs::write(
        workspace.path("standalone.json"),
        serde_json::to_vec(&standalone).unwrap(),
    )
    .unwrap();

    let end = part.len().to_string();
    for (order, expected) in [("file", [0, 2, 1, 3]), ("document", [0, 1, 2, 3])] {
        let bytes = assert_success(workspace.run(&[
            "lookup",
            "standalone.json",
            "part.tex",
            "0",
            &end,
            order,
        ]));
        let hits: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
        let unit_indices: Vec<_> = hits
            .iter()
            .map(|hit| hit["unit_index"].as_u64().unwrap())
            .collect();
        assert_eq!(unit_indices, expected);
        for hit in hits {
            let index = hit["unit_index"].as_u64().unwrap() as usize;
            assert_eq!(
                hit["id"],
                standalone.snapshot.units[index]
                    .id
                    .as_ref()
                    .unwrap()
                    .as_str()
            );
        }
    }

    let preview = preview_tex(workspace.path("main.tex"), "draft");
    assert_eq!(preview.cards.len(), 4);
    assert_eq!(preview.cards[0], preview.cards[2]);
    assert_eq!(preview.cards[1], preview.cards[3]);

    let point = standalone
        .snapshot
        .lookup(
            "part.tex",
            &ByteRange { start: 0, end: 0 },
            LookupOrder::ExpandedDocument,
        )
        .unwrap();
    assert_eq!(
        point.iter().map(|hit| hit.unit_index).collect::<Vec<_>>(),
        [0, 2]
    );
    let midpoint = part.find('é').unwrap() + 1;
    assert!(standalone
        .snapshot
        .lookup(
            "part.tex",
            &ByteRange {
                start: midpoint,
                end: midpoint
            },
            LookupOrder::FileSource,
        )
        .is_err());
}

#[test]
fn cli_refuses_to_replace_a_manuscript_source() {
    let workspace = Workspace::new();
    let root = r"\input{part}";
    let part = "Manuscript data.";
    fs::write(workspace.path("main.tex"), root).unwrap();
    fs::write(workspace.path("part.tex"), part).unwrap();
    for output in ["main.tex", "part.tex"] {
        let result = workspace.run(&["init", "main.tex", "v1", output]);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("names a manuscript source"));
    }
    assert_eq!(
        fs::read_to_string(workspace.path("main.tex")).unwrap(),
        root
    );
    assert_eq!(
        fs::read_to_string(workspace.path("part.tex")).unwrap(),
        part
    );

    assert_success(workspace.run(&["init", "main.tex", "v1", "map.json"]));
    let invalid_utf8 = [0xff];
    for unreadable in ["main.tex", "part.tex"] {
        fs::write(workspace.path("main.tex"), root).unwrap();
        fs::write(workspace.path(unreadable), invalid_utf8).unwrap();
        let result = workspace.run(&["update", "main.tex", "v2", "map.json", unreadable]);
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&result.stderr).contains("names a manuscript source"));
        assert_eq!(fs::read(workspace.path(unreadable)).unwrap(), invalid_utf8);
    }
}

#[test]
fn cli_refuses_to_replace_a_new_unreadable_input() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    let input = workspace.path("new.tex");
    let prior = workspace.path("map.json");
    fs::write(&root, "Original.").unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "map.json"]));
    let prior_bytes = fs::read(prior).unwrap();

    let manuscript = r"\input{new}";
    fs::write(&root, manuscript).unwrap();
    let unreadable = [0xff];
    fs::write(&input, unreadable).unwrap();
    for input_exists in [true, false] {
        let result = workspace.run(&["update", "main.tex", "v2", "map.json", "new.tex"]);
        assert_eq!(result.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&result.stderr).contains("names a manuscript source"));
        assert_eq!(fs::read(&root).unwrap(), manuscript.as_bytes());
        assert_eq!(fs::read(workspace.path("map.json")).unwrap(), prior_bytes);
        if input_exists {
            assert_eq!(fs::read(&input).unwrap(), unreadable);
            fs::remove_file(&input).unwrap();
        } else {
            assert!(!input.exists());
        }
    }
}

fn assert_publication_refused(output: Output, reason: &str) {
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(reason), "{stderr}");
}

fn assert_no_staged_publication(directory: &Path) {
    assert!(fs::read_dir(directory).unwrap().all(|entry| {
        let name = entry.unwrap().file_name();
        !name.to_string_lossy().starts_with(".tojihimo-")
    }));
}

#[cfg(unix)]
#[test]
fn cli_refuses_dangling_input_symlink_target() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    fs::write(&root, "Original.").unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "prior.json"]));

    fs::write(&root, r"\input{alias}").unwrap();
    std::os::unix::fs::symlink("missing.tex", workspace.path("alias.tex")).unwrap();
    std::os::unix::fs::symlink("missing.tex", workspace.path("output.json")).unwrap();
    for output in ["missing.tex", "alias.tex", "output.json"] {
        let result = workspace.run(&["update", "main.tex", "v2", "prior.json", output]);
        assert_publication_refused(result, "names a manuscript source");
    }
    for link in ["alias.tex", "output.json"] {
        assert_eq!(
            fs::read_link(workspace.path(link)).unwrap(),
            Path::new("missing.tex")
        );
    }
    assert_eq!(
        fs::symlink_metadata(workspace.path("missing.tex"))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    assert_no_staged_publication(&workspace.0);
}

#[cfg(unix)]
#[test]
fn cli_refuses_dangling_input_symlink_chain_target() {
    use std::os::unix::fs::symlink;

    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    fs::write(&root, "Original.").unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "prior.json"]));

    fs::write(&root, r"\input{alias}").unwrap();
    fs::create_dir_all(workspace.path("real/nested")).unwrap();
    symlink("middle.tex", workspace.path("alias.tex")).unwrap();
    symlink("dir/../missing.tex", workspace.path("middle.tex")).unwrap();
    symlink("real/nested", workspace.path("dir")).unwrap();

    let result = workspace.run(&["update", "main.tex", "v2", "prior.json", "real/missing.tex"]);
    assert_publication_refused(result, "names a manuscript source");
    assert_eq!(
        fs::symlink_metadata(workspace.path("real/missing.tex"))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::NotFound
    );
    assert_no_staged_publication(&workspace.path("real"));
}

#[cfg(unix)]
#[test]
fn cli_refuses_output_symlink_to_manuscript() {
    let workspace = Workspace::new();
    let manuscript = "Original.";
    fs::write(workspace.path("main.tex"), manuscript).unwrap();
    let output = workspace.path("output.json");
    std::os::unix::fs::symlink("main.tex", &output).unwrap();

    let result = workspace.run(&["init", "main.tex", "v1", "output.json"]);
    assert_publication_refused(result, "names a manuscript source");
    assert_eq!(fs::read_link(output).unwrap(), Path::new("main.tex"));
    assert_eq!(
        fs::read_to_string(workspace.path("main.tex")).unwrap(),
        manuscript
    );
    assert_no_staged_publication(&workspace.0);
}

#[test]
fn cli_updates_prior_map_in_place() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    let prior = workspace.path("prior.json");
    fs::write(&root, "Original.").unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "prior.json"]));
    let prior_bytes = fs::read(&prior).unwrap();

    fs::write(&root, "Original {").unwrap();
    let refused = workspace.run(&[
        "update",
        "--strict",
        "main.tex",
        "v2",
        "prior.json",
        "prior.json",
    ]);
    assert_eq!(refused.status.code(), Some(1));
    let proposal: SourceMap = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(proposal.snapshot.version, "v2");
    assert_eq!(fs::read(&prior).unwrap(), prior_bytes);

    assert_success(workspace.run(&["update", "main.tex", "v2", "prior.json", "prior.json"]));
    assert_eq!(read_pair(&prior).source_map, proposal);
    fs::write(&root, "Original.").unwrap();
    assert_success(workspace.run(&[
        "update",
        "--strict",
        "main.tex",
        "v3",
        "prior.json",
        "./prior.json",
    ]));
    let recovered = read_pair(&prior);
    let original: PublishedPair = serde_json::from_slice(&prior_bytes).unwrap();
    assert_eq!(
        recovered.source_map.snapshot.units,
        original.source_map.snapshot.units
    );
    assert_eq!(recovered.change_procedure.target_version, "v3");
    assert_no_staged_publication(&workspace.0);
}

#[cfg(unix)]
#[test]
fn cli_updates_prior_map_through_symlinks_but_refuses_an_input_alias() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    let prior = workspace.path("prior.json");
    let alias = workspace.path("alias.json");
    fs::write(&root, "Original.").unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "prior.json"]));
    std::os::unix::fs::symlink("prior.json", &alias).unwrap();

    for (version, input, output) in [
        ("v2", "prior.json", "alias.json"),
        ("v3", "alias.json", "prior.json"),
        ("v4", "alias.json", "alias.json"),
    ] {
        assert_success(workspace.run(&["update", "main.tex", version, input, output]));
        assert_eq!(read_pair(&prior).source_map.snapshot.version, version);
        assert_eq!(fs::read_link(&alias).unwrap(), Path::new("prior.json"));
    }

    let manuscript = br"\input{input}";
    let prior_bytes = fs::read(&prior).unwrap();
    fs::write(&root, manuscript).unwrap();
    let input = workspace.path("input.tex");
    std::os::unix::fs::symlink("alias.json", &input).unwrap();
    let result = workspace.run(&["update", "main.tex", "v5", "prior.json", "alias.json"]);
    assert_publication_refused(result, "names a manuscript source");
    assert_eq!(fs::read(&root).unwrap(), manuscript);
    assert_eq!(fs::read(&prior).unwrap(), prior_bytes);
    assert_eq!(fs::read_link(&alias).unwrap(), Path::new("prior.json"));
    assert_eq!(fs::read_link(input).unwrap(), Path::new("alias.json"));
    assert_no_staged_publication(&workspace.0);
}

#[cfg(unix)]
#[test]
fn cli_refuses_publication_through_an_input_symlink_cycle() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    let prior = workspace.path("prior.json");
    fs::write(&root, "Original.").unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "prior.json"]));
    let prior_bytes = fs::read(&prior).unwrap();
    let manuscript = br"\input{alias}";
    fs::write(&root, manuscript).unwrap();
    let alias = workspace.path("alias.tex");
    let cycle = workspace.path("cycle.tex");
    std::os::unix::fs::symlink("cycle.tex", &alias).unwrap();
    std::os::unix::fs::symlink("alias.tex", &cycle).unwrap();

    let bytes = assert_success(workspace.run(&["preview", "main.tex", "v2"]));
    let preview: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(preview["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| {
            item["kind"] == "io" && item["message"].as_str().unwrap().starts_with("alias.tex: ")
        }));
    for output in ["alias.tex", "cycle.tex"] {
        let result = workspace.run(&["update", "main.tex", "v2", "prior.json", output]);
        assert_publication_refused(result, "too many symbolic links");
    }
    assert_eq!(fs::read(&root).unwrap(), manuscript);
    assert_eq!(fs::read(prior).unwrap(), prior_bytes);
    assert_eq!(fs::read_link(alias).unwrap(), Path::new("cycle.tex"));
    assert_eq!(fs::read_link(cycle).unwrap(), Path::new("alias.tex"));
    assert_no_staged_publication(&workspace.0);
}

#[test]
fn rust_api_and_cli_publish_display_math_and_diagrams_through_repair() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    let api_output = workspace.path("api.json");
    let cli_output = workspace.path("cli.json");
    let clean = concat!(
        "前の段落。\n\n",
        "\\[\nx=y\n\\]\n\n",
        "\\section{Diagrams}\n",
        "\\begin{figure}\\begin{tikzpicture}\\draw (0,0);",
        "\\label{fig:enclosed}\\end{tikzpicture}\\end{figure}\n\n",
        "\\begin{tikzcd}A\\arrow[r]&B\\end{tikzcd}\n\n",
        "後の段落。\n\n",
        "\\iffalse\\input{missing}\\fi\n"
    );
    fs::write(&root, clean).unwrap();

    let preview = preview_tex(&root, "v1");
    assert!(preview.clean);
    assert_eq!(preview.diagnostics.len(), 1);
    assert_eq!(preview.diagnostics[0].kind, DiagnosticKind::Unsupported);
    assert_eq!(preview.diagnostics[0].severity, Severity::Info);
    let kinds: Vec<_> = preview.cards.iter().map(|card| card.kind).collect();
    use UnitKind::{Figure, Heading, Paragraph};
    assert_eq!(
        kinds,
        [Paragraph, Paragraph, Heading, Figure, Figure, Paragraph]
    );
    assert_eq!(preview.cards[1].text, "\\[\nx=y\n\\]");
    assert_eq!(
        preview.cards[1].spans[0].range.start,
        "前の段落。\n\n".len()
    );
    let preview_json = assert_success(workspace.run(&["preview", "main.tex", "v1"]));
    assert_eq!(
        serde_json::from_slice::<Value>(&preview_json).unwrap(),
        serde_json::to_value(&preview).unwrap()
    );

    let prior = initialize_tex(scan_tex(&root, "v1")).unwrap();
    let math_id = prior.snapshot.units[1].id.as_ref().unwrap();
    assert_eq!(
        prior.snapshot.units[3].figure_labels().collect::<Vec<_>>(),
        ["fig:enclosed"]
    );
    publish_confirmed(&prior, &api_output).unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "cli.json"]));
    let prior_bytes = fs::read(&cli_output).unwrap();
    assert_eq!(fs::read(&api_output).unwrap(), prior_bytes);

    let broken = clean.replace("\\]\n", "");
    fs::write(&root, &broken).unwrap();
    let damaged = reconcile_tex(&prior, scan_tex(&root, "v2")).unwrap();
    assert!(damaged.snapshot.units[1].is_damaged());
    assert!(damaged.snapshot.units[1].id.is_none());
    assert_eq!(damaged.snapshot.units[2..], prior.snapshot.units[2..]);
    let damage_changes = &damaged.latest_procedure().unwrap().changes;
    assert!(damage_changes.iter().any(|change| {
        matches!(&change.resolution, Resolution::PendingDamage { stale, .. }
            if stale.iter().any(|unit| &unit.id == math_id))
    }));
    assert!(publish_confirmed(&damaged, &api_output).is_err());
    assert_eq!(fs::read(&api_output).unwrap(), prior_bytes);

    let next = workspace.path("v2.json");
    let rejected = workspace.run(&[
        "update", "--strict", "main.tex", "v2", "cli.json", "v2.json",
    ]);
    assert_eq!(rejected.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<SourceMap>(&rejected.stdout).unwrap(),
        damaged
    );
    assert_eq!(fs::read(&cli_output).unwrap(), prior_bytes);
    assert!(!next.exists());
    assert_eq!(fs::read(&root).unwrap(), broken.as_bytes());
    publish_map(&damaged, &api_output).unwrap();
    assert_success(workspace.run(&["update", "main.tex", "v2", "cli.json", "v2.json"]));
    assert_eq!(read_pair(&next).source_map, damaged);
    assert_eq!(fs::read(&next).unwrap(), fs::read(&api_output).unwrap());

    fs::write(&root, clean).unwrap();
    let repaired = reconcile_tex(&damaged, scan_tex(&root, "v3")).unwrap();
    assert_eq!(repaired.snapshot.units, prior.snapshot.units);
    publish_confirmed(&repaired, &api_output).unwrap();
    assert_success(workspace.run(&["update", "--strict", "main.tex", "v3", "v2.json", "v3.json"]));
    let final_output = workspace.path("v3.json");
    assert_eq!(read_pair(&final_output).source_map, repaired);
    assert_eq!(
        fs::read(&final_output).unwrap(),
        fs::read(&api_output).unwrap()
    );
    assert_eq!(fs::read(&root).unwrap(), clean.as_bytes());
}

#[test]
fn cli_updates_all_change_kinds_from_tex() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    fs::write(
        &root,
        "αααααα\n\nbbbbbbbbbb\n\ncccccccccδ\n\nddddddddddeeee\n\nfffffffff\n\ngggg\n\nhhhhhhhh",
    )
    .unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "prior.json"]));

    fs::write(
        &root,
        concat!(
            "\\include{moved}\n\nαααααα\n\ncccccccccε\n\ndddddddddd\n\n",
            "\\include{split}\n\nfffffffffgggg\n\niiiiiiiiii"
        ),
    )
    .unwrap();
    fs::write(workspace.path("moved.tex"), "bbbbbbbbbβ").unwrap();
    fs::write(workspace.path("split.tex"), "eeee").unwrap();
    assert_success(workspace.run(&[
        "update",
        "--strict",
        "main.tex",
        "v2",
        "prior.json",
        "map.json",
    ]));
    let pair = read_pair(&workspace.path("map.json"));
    let changes = &pair.change_procedure.changes;
    let expected: [(ChangeKind, &[usize], &[usize]); 7] = [
        (ChangeKind::Move, &[0], &[1]),
        (ChangeKind::MoveAndEdit, &[1], &[0]),
        (ChangeKind::Edit, &[2], &[2]),
        (ChangeKind::Split, &[3], &[3, 4]),
        (ChangeKind::Merge, &[4, 5], &[5]),
        (ChangeKind::Delete, &[6], &[]),
        (ChangeKind::Insert, &[], &[6]),
    ];
    assert_eq!(changes.len(), expected.len());
    for (kind, before, after) in expected {
        assert!(
            changes.iter().any(|change| {
                change.resolution == Resolution::Resolved { kind }
                    && change.before == before
                    && change.after == after
            }),
            "missing {kind:?} from {changes:?}"
        );
    }
}

#[test]
fn cli_outline_prints_the_section_tree_counts_and_optional_unit_ids() {
    let workspace = Workspace::new();
    fs::write(
        workspace.path("main.tex"),
        "Front text.\n\\section{Main}\nMain text.\n\\subsubsection*{Details}\nDetails text.\n\\appendix\n\\section{Supplement}\nAppendix text.",
    )
    .unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "map.json"]));
    let outline = assert_success(workspace.run(&["outline", "map.json"]));
    assert_eq!(
        String::from_utf8(outline).unwrap(),
        concat!(
            "\\section Main [p-000000000002] (3 units)\n",
            "  \\subsubsection* Details [p-000000000004] (1 unit)\n",
            "    \\appendix\n",
            "\\section Supplement [p-000000000006] [appendix] (1 unit)\n"
        )
    );
    let outline = assert_success(workspace.run(&["outline", "map.json", "--units"]));
    assert_eq!(
        String::from_utf8(outline).unwrap(),
        concat!(
            "p-000000000001\n",
            "\\section Main [p-000000000002] (3 units)\n",
            "  p-000000000003\n",
            "  \\subsubsection* Details [p-000000000004] (1 unit)\n",
            "    p-000000000005\n",
            "    \\appendix\n",
            "\\section Supplement [p-000000000006] [appendix] (1 unit)\n",
            "  p-000000000007\n"
        )
    );

    let preview = assert_success(workspace.run(&["preview", "main.tex", "draft"]));
    let preview: Value = serde_json::from_slice(&preview).unwrap();
    assert_eq!(
        preview["cards"][4]["section_path"],
        serde_json::json!([
            {"id": null, "level": "section", "title": "Main"},
            {"id": null, "level": "subsubsection", "title": "Details"}
        ])
    );
    let start = "Front text.\n\\section{Main}\n".len().to_string();
    let lookup = assert_success(workspace.run(&["lookup", "map.json", "main.tex", &start, &start]));
    let lookup: Value = serde_json::from_slice(&lookup).unwrap();
    assert_eq!(
        lookup[0]["section_path"],
        serde_json::json!([{"id": "p-000000000002", "level": "section", "title": "Main"}])
    );
}

#[test]
fn cli_refuses_to_publish_a_latexdiff_root() {
    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    fs::write(&root, "Original paragraph.").unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "map.json"]));
    let map = workspace.path("map.json");
    let original = fs::read(&map).unwrap();
    fs::write(
        root,
        "\\documentclass{article}\n%DIF PREAMBLE\n\\begin{document}A diff.\\end{document}",
    )
    .unwrap();
    let report = assert_success(workspace.run(&["preview", "main.tex", "v2"]));
    let report: Value = serde_json::from_slice(&report).unwrap();
    assert_eq!(report["clean"], true);
    assert_eq!(report["cards"], serde_json::json!([]));
    assert_eq!(report["diagnostics"][0]["kind"], "skipped_latexdiff");

    for args in [
        &["init", "main.tex", "v2", "map.json"][..],
        &["update", "main.tex", "v2", "map.json", "map.json"][..],
        &[
            "update", "--strict", "main.tex", "v2", "map.json", "map.json",
        ][..],
    ] {
        let output = workspace.run(args);
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains("latexdiff output, not scanned"));
        assert_eq!(fs::read(&map).unwrap(), original);
    }
}

#[test]
fn v3_commands_import_refresh_show_apply_and_read_current_without_writing() {
    use tojihimo::v3::{ConfirmedMap, Patch};

    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    fs::write(&root, "Original manuscript.").unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "published.json"]));
    let v2 = read_pair(&workspace.path("published.json")).source_map;
    fs::write(
        workspace.path("standalone.json"),
        serde_json::to_vec(&v2).unwrap(),
    )
    .unwrap();
    assert_success(workspace.run(&["map", "import", "published.json", "main.map"]));
    assert_success(workspace.run(&["map", "import", "standalone.json", "second.map"]));
    let map_before = fs::read(workspace.path("main.map")).unwrap();
    assert_eq!(map_before, fs::read(workspace.path("second.map")).unwrap());

    fs::write(&root, "Original manuscript.\n\nA distinctly new paragraph.").unwrap();
    assert_success(workspace.run(&["patch", "refresh", "main.tex", "main.map", "main.patch"]));
    let patch_before = fs::read(workspace.path("main.patch")).unwrap();
    let root_before = fs::read(&root).unwrap();
    let patch: Patch = serde_json::from_slice(&patch_before).unwrap();
    let id = patch.entries.keys().next().unwrap().as_str();

    let view_bytes =
        assert_success(workspace.run(&["patch", "current", "main.tex", "main.map", "main.patch"]));
    let view: Value = serde_json::from_slice(&view_bytes).unwrap();
    assert_eq!(
        view["units"][0]["statuses"],
        serde_json::json!(["confirmed"])
    );
    assert_eq!(view["units"][1]["statuses"], serde_json::json!(["added"]));
    assert_eq!(view["units"][1]["entry_key"], id);
    assert_eq!(view["units"][1]["matches_saved_patch"], true);
    assert_eq!(view["units"][1]["positions"][0]["source_path"], "main.tex");
    let diff: Value = serde_json::from_slice(&assert_success(workspace.run(&[
        "patch",
        "show",
        "main.map",
        "main.patch",
        id,
    ])))
    .unwrap();
    assert_eq!(
        diff["after"][0]["fragments"][0]["text"],
        "A distinctly new paragraph."
    );
    assert_eq!(diff["after"][0]["id"], view["units"][1]["id"]);
    assert_success(workspace.run(&[
        "patch",
        "current",
        "main.tex",
        "main.map",
        "main.patch",
        "--out",
        "view.json",
    ]));
    assert_eq!(view_bytes, fs::read(workspace.path("view.json")).unwrap());

    let mut draft = root_before.clone();
    draft.extend_from_slice(b"\n\nZZZZZZZZZZZZZZZZZZZZZZZZZZ.");
    fs::write(&root, &draft).unwrap();
    let preview: Value = serde_json::from_slice(&assert_success(workspace.run(&[
        "patch",
        "current",
        "main.tex",
        "main.map",
        "main.patch",
    ])))
    .unwrap();
    assert_eq!(preview["units"][1]["entry_key"], id);
    assert_eq!(preview["units"][1]["matches_saved_patch"], true);
    assert_eq!(
        preview["units"][2]["statuses"],
        serde_json::json!(["added"])
    );
    assert_eq!(preview["units"][2]["matches_saved_patch"], false);
    assert_eq!(preview["matches_saved_patch"], false);
    assert_eq!(draft, fs::read(&root).unwrap());
    fs::write(&root, &root_before).unwrap();

    let refused = workspace.run(&[
        "patch",
        "current",
        "main.tex",
        "main.map",
        "main.patch",
        "--out",
        "main.tex",
    ]);
    assert!(!refused.status.success());
    assert_eq!(map_before, fs::read(workspace.path("main.map")).unwrap());
    assert_eq!(
        patch_before,
        fs::read(workspace.path("main.patch")).unwrap()
    );
    assert_eq!(root_before, fs::read(&root).unwrap());
    assert!(workspace.path("main.map.lock").is_file());

    assert_success(workspace.run(&["patch", "apply", "main.map", "main.patch", id]));
    let map: ConfirmedMap =
        serde_json::from_slice(&fs::read(workspace.path("main.map")).unwrap()).unwrap();
    let remainder: Patch =
        serde_json::from_slice(&fs::read(workspace.path("main.patch")).unwrap()).unwrap();
    remainder.validate(&map).unwrap();
    assert!(remainder.entries.is_empty());
    assert_eq!(map.units[1].id.as_str(), id);
    let expected_map = fs::read(workspace.path("main.map")).unwrap();
    let expected_patch = fs::read(workspace.path("main.patch")).unwrap();

    // Retry the same apply after interruption and after successful recovery.
    fs::write(workspace.path("main.map"), &map_before).unwrap();
    for _ in 0..2 {
        assert_success(workspace.run(&["patch", "apply", "main.map", "main.patch", id]));
        assert_eq!(expected_map, fs::read(workspace.path("main.map")).unwrap());
        assert_eq!(
            expected_patch,
            fs::read(workspace.path("main.patch")).unwrap()
        );
    }
}

#[test]
fn v3_refresh_and_apply_refuse_a_held_lock_while_current_can_read() {
    let workspace = Workspace::new();
    fs::write(workspace.path("main.tex"), "A single paragraph.").unwrap();
    assert_success(workspace.run(&["init", "main.tex", "v1", "v2.json"]));
    assert_success(workspace.run(&["map", "import", "v2.json", "main.map"]));
    assert_success(workspace.run(&["patch", "refresh", "main.tex", "main.map", "main.patch"]));
    let before = fs::read(workspace.path("main.patch")).unwrap();
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(workspace.path("main.map.lock"))
        .unwrap();
    held.lock().unwrap();
    for args in [
        ["patch", "refresh", "main.tex", "main.map", "main.patch"],
        ["patch", "apply", "main.map", "main.patch", "p-000000000001"],
    ] {
        let output = workspace.run(&args);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("map is locked"));
    }
    assert_success(workspace.run(&["patch", "current", "main.tex", "main.map", "main.patch"]));
    assert_eq!(before, fs::read(workspace.path("main.patch")).unwrap());
    drop(held);
    assert_success(workspace.run(&["patch", "refresh", "main.tex", "main.map", "main.patch"]));
}

#[test]
fn v3_map_new_and_filtered_bulk_apply_leave_blocked_and_unselected_entries() {
    use tojihimo::v3::{ConfirmedMap, Patch};

    let workspace = Workspace::new();
    let map = ".tojihimo/main.map";
    let patch = ".tojihimo/main.patch";
    let refresh = ["patch", "refresh", "main.tex", map, patch];
    let before = "A stable original paragraph.\n\nA duplicate paragraph.";
    fs::write(workspace.path("main.tex"), before).unwrap();
    assert_success(workspace.run(&["map", "new", map]));
    assert_eq!(
        fs::read_to_string(workspace.path(".tojihimo/.gitignore")).unwrap(),
        "*.lock\n"
    );
    let empty = fs::read(workspace.path(map)).unwrap();
    assert_eq!(
        serde_json::from_slice::<ConfirmedMap>(&empty).unwrap(),
        ConfirmedMap::default()
    );
    assert!(!workspace.run(&["map", "new", map]).status.success());
    assert_eq!(fs::read(workspace.path(map)).unwrap(), empty);

    assert_success(workspace.run(&refresh));
    let first: Value = serde_json::from_slice(&assert_success(
        workspace.run(&["patch", "apply", map, patch, "--all"]),
    ))
    .unwrap();
    assert_eq!(first["applied"].as_object().unwrap().len(), 2);

    fs::write(workspace.path("main.tex"),
        "A stable original paragraph.\n\nA duplicate paragraph.\n\nA duplicate paragraph.\n\nZZZZZZZZZZZZZZZZZZZZZZZZZZ.",
    ).unwrap();
    assert_success(workspace.run(&refresh));
    let report: Value = serde_json::from_slice(&assert_success(
        workspace.run(&["patch", "apply", map, patch, "--all", "--kind", "delete"]),
    ))
    .unwrap();
    assert!(report["applied"].as_object().unwrap().is_empty());
    assert_eq!(report["blocked"].as_array().unwrap().len(), 1);

    let report: Value = serde_json::from_slice(&assert_success(workspace.run(&[
        "patch",
        "apply",
        map,
        patch,
        "--all",
        "--kind",
        "add",
        "--kind",
        "change",
        "--except-blocked",
    ])))
    .unwrap();
    assert_eq!(
        report["applied"]
            .as_object()
            .unwrap()
            .values()
            .collect::<Vec<_>>(),
        vec!["add"]
    );
    assert_eq!(report["blocked"].as_array().unwrap().len(), 1);
    let confirmed: ConfirmedMap =
        serde_json::from_slice(&fs::read(workspace.path(map)).unwrap()).unwrap();
    let remaining: Patch =
        serde_json::from_slice(&fs::read(workspace.path(patch)).unwrap()).unwrap();
    remaining.validate(&confirmed).unwrap();
    assert_eq!(remaining.entries.len(), 1);
    assert_eq!(confirmed.units.len(), 3);
}

#[test]
fn v3_decide_persists_candidate_choice_and_reports_expiry() {
    use tojihimo::v3::{ConfirmedMap, EntryDiff, EntryKind, Patch};

    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    let refresh = ["patch", "refresh", "main.tex", "main.map", "main.patch"];
    fs::write(&root, "A stable paragraph.\n\nA duplicate paragraph.").unwrap();
    assert_success(workspace.run(&["map", "new", "main.map"]));
    assert_success(workspace.run(&refresh));
    assert_success(workspace.run(&["patch", "apply", "main.map", "main.patch", "--all"]));
    let old: ConfirmedMap =
        serde_json::from_slice(&fs::read(workspace.path("main.map")).unwrap()).unwrap();
    let id = old.units[1].id.as_str();

    fs::write(
        &root,
        "A stable paragraph.\n\nA duplicate paragraph.\n\nA duplicate paragraph.",
    )
    .unwrap();
    assert_success(workspace.run(&refresh));
    let get_diff = || -> EntryDiff {
        serde_json::from_slice(&assert_success(workspace.run(&[
            "patch",
            "show",
            "main.map",
            "main.patch",
            id,
        ])))
        .unwrap()
    };
    let original = get_diff();
    assert_eq!(original.kind, EntryKind::Blocked);
    let block = &original.blocks[0];
    let choice = block
        .candidates
        .iter()
        .position(|candidate| {
            candidate.before == [old.units[1].id.clone()] && candidate.after == [1]
        })
        .unwrap()
        .to_string();
    assert_success(workspace.run(&[
        "patch",
        "decide",
        "main.map",
        "main.patch",
        id,
        "--as",
        &choice,
        "--by",
        "llm",
        "--note",
        "The second occurrence continues the old unit.",
    ]));
    let resolved = get_diff();
    assert_eq!(resolved.kind, EntryKind::Change);
    assert_eq!(resolved.after[0].id.as_str(), id);
    assert_eq!(
        resolved.decision.as_ref().unwrap().decided_by,
        tojihimo::v3::DecisionAuthor::Llm
    );
    let saved = fs::read(workspace.path("main.patch")).unwrap();

    assert_success(workspace.run(&refresh));
    let refreshed = get_diff();
    assert_eq!(refreshed.decision, resolved.decision);
    assert_eq!(refreshed.kind, EntryKind::Change);
    // Apply directly after deciding, with the other occurrence still unkeyed.
    fs::write(workspace.path("main.patch"), &saved).unwrap();
    assert_success(workspace.run(&["patch", "apply", "main.map", "main.patch", id]));
    assert_success(workspace.run(&refresh));
    let applied: Patch =
        serde_json::from_slice(&fs::read(workspace.path("main.patch")).unwrap()).unwrap();
    assert!(applied.decisions[&old.units[1].id].applied);
    assert!(!applied.entries.contains_key(&old.units[1].id));
    let current: Value = serde_json::from_slice(&assert_success(workspace.run(&[
        "patch",
        "current",
        "main.tex",
        "main.map",
        "main.patch",
    ])))
    .unwrap();
    assert_eq!(current["units"][2]["id"], id);

    // Restore the pre-apply pair, then replace the observation before refreshing.
    fs::write(
        workspace.path("main.map"),
        serde_json::to_vec(&old).unwrap(),
    )
    .unwrap();
    fs::write(workspace.path("main.patch"), saved).unwrap();
    fs::write(&root, "A stable paragraph.\n\nZZZZZZZZZZZZZZZZZZZZZZZZZZ.").unwrap();
    let result = workspace.run(&refresh);
    assert!(result.status.success(), "{result:?}");
    assert!(String::from_utf8_lossy(&result.stderr).contains("dropped correspondence decision"));
    let patch: Patch =
        serde_json::from_slice(&fs::read(workspace.path("main.patch")).unwrap()).unwrap();
    assert!(patch.decisions.is_empty());
}

#[test]
fn v3_decide_new_retires_old_id_without_a_successor() {
    use tojihimo::v3::{ConfirmedMap, EntryDiff, EntryKind};

    let workspace = Workspace::new();
    let root = workspace.path("main.tex");
    let refresh = ["patch", "refresh", "main.tex", "main.map", "main.patch"];
    fs::write(&root, "A duplicate paragraph.\n\nA duplicate paragraph.").unwrap();
    assert_success(workspace.run(&["map", "new", "main.map"]));
    assert_success(workspace.run(&refresh));
    assert_success(workspace.run(&["patch", "apply", "main.map", "main.patch", "--all"]));
    let old: ConfirmedMap =
        serde_json::from_slice(&fs::read(workspace.path("main.map")).unwrap()).unwrap();
    let id = &old.units[0].id;

    fs::write(&root, "A duplicate paragraph.").unwrap();
    assert_success(workspace.run(&refresh));
    assert_success(workspace.run(&[
        "patch",
        "decide",
        "main.map",
        "main.patch",
        id.as_str(),
        "--new",
    ]));
    assert_success(workspace.run(&refresh));
    let diff: EntryDiff = serde_json::from_slice(&assert_success(workspace.run(&[
        "patch",
        "show",
        "main.map",
        "main.patch",
        id.as_str(),
    ])))
    .unwrap();
    assert_eq!(diff.kind, EntryKind::Replace);
    assert_eq!(diff.before[0].id, *id);
    let new_id = &diff.after[0].id;
    assert!(!old.units.iter().any(|unit| &unit.id == new_id));
    assert_success(workspace.run(&["patch", "apply", "main.map", "main.patch", id.as_str()]));
    let map: ConfirmedMap =
        serde_json::from_slice(&fs::read(workspace.path("main.map")).unwrap()).unwrap();
    assert!(map.retired.contains(id));
    assert!(!map.merged_into.contains_key(id));
    assert!(map.units.iter().any(|unit| &unit.id == new_id));
    assert_success(workspace.run(&refresh));
    let patch: tojihimo::v3::Patch =
        serde_json::from_slice(&fs::read(workspace.path("main.patch")).unwrap()).unwrap();
    assert!(patch.decisions[id].applied);
    assert_eq!(patch.target_order, std::slice::from_ref(new_id));
}

#[test]
fn cli_uses_base_relative_paths_for_v2_and_v3_workflows() {
    use tojihimo::v3::{ConfirmedMap, Patch};

    let workspace = Workspace::new();
    let root = "book/main.tex";
    let sibling = "cards/result.tex";
    let main = "A stable manuscript paragraph.";
    let card = "A result from a sibling directory.";
    fs::create_dir(workspace.path("book")).unwrap();
    fs::create_dir(workspace.path("cards")).unwrap();
    fs::write(workspace.path(root), main).unwrap();
    fs::write(workspace.path(sibling), card).unwrap();

    assert_success(workspace.run(&["init", root, "v1", "legacy.json"]));
    let legacy = read_pair(&workspace.path("legacy.json"));
    let root_id = legacy.source_map.snapshot.units[0].id.as_ref().unwrap();
    assert_success(workspace.run(&["map", "import", "legacy.json", "main.map"]));
    let map_before = fs::read(workspace.path("main.map")).unwrap();

    assert_success(workspace.run(&[
        "--base",
        ".",
        "patch",
        "refresh",
        root,
        "main.map",
        "main.patch",
    ]));
    let patch: Patch =
        serde_json::from_slice(&fs::read(workspace.path("main.patch")).unwrap()).unwrap();
    let map: ConfirmedMap = serde_json::from_slice(&map_before).unwrap();
    patch.validate(&map).unwrap();
    assert!(patch.entries.is_empty());
    assert_eq!(patch.path_prefix, "book");
    assert_eq!(patch.target_order, std::slice::from_ref(root_id));

    assert_success(workspace.run(&["patch", "apply", "main.map", "main.patch", "--all"]));
    let migrated = fs::read(workspace.path("main.map")).unwrap();
    let map: ConfirmedMap = serde_json::from_slice(&migrated).unwrap();
    assert_eq!(map.path_prefix, "book");
    assert_eq!(&map.units[0].id, root_id);
    assert_eq!(map.units[0].fragments[0].source_path, root);
    // Simulate interruption between publishing the migrated patch and map.
    fs::write(workspace.path("main.map"), &map_before).unwrap();
    assert_success(workspace.run(&["patch", "apply", "main.map", "main.patch", "--all"]));
    assert_eq!(fs::read(workspace.path("main.map")).unwrap(), migrated);

    fs::write(
        workspace.path(root),
        format!("{main}\n\n\\input{{../cards/result}}"),
    )
    .unwrap();
    let preview: Value = serde_json::from_slice(&assert_success(
        workspace.run(&["preview", root, "draft", "--base", "."]),
    ))
    .unwrap();
    assert_eq!(preview["path_prefix"], "book");
    assert_eq!(preview["cards"][1]["spans"][0]["source_path"], sibling);

    assert_success(workspace.run(&[
        "update",
        "--base",
        ".",
        "--strict",
        root,
        "v2",
        "legacy.json",
        "updated.json",
    ]));
    let update = read_pair(&workspace.path("updated.json"));
    assert_eq!(
        update.source_map.snapshot.units[0].id.as_ref(),
        Some(root_id)
    );
    let lookup: Value = serde_json::from_slice(&assert_success(workspace.run(&[
        "lookup",
        "updated.json",
        sibling,
        "0",
        "1",
    ])))
    .unwrap();
    assert_eq!(lookup.as_array().unwrap().len(), 1);
    fs::write(workspace.path(root), main).unwrap();
    let shrunk = workspace.run(&["update", root, "v3", "updated.json", "narrow.json"]);
    assert!(!shrunk.status.success());
    assert!(String::from_utf8_lossy(&shrunk.stderr)
        .contains("would escape the requested base directory"));
    assert!(!workspace.path("narrow.json").exists());
    fs::write(
        workspace.path(root),
        format!("{main}\n\n\\input{{../cards/result}}"),
    )
    .unwrap();

    let init_overlap = workspace.run(&["init", "--base", ".", root, "v1", sibling]);
    assert!(!init_overlap.status.success());
    assert!(String::from_utf8_lossy(&init_overlap.stderr).contains("names a manuscript source"));
    let current_overlap = workspace.run(&[
        "patch",
        "current",
        "--base",
        ".",
        root,
        "main.map",
        "main.patch",
        "--out",
        sibling,
    ]);
    assert!(!current_overlap.status.success());
    assert!(String::from_utf8_lossy(&current_overlap.stderr).contains("names a manuscript source"));
    assert_eq!(fs::read_to_string(workspace.path(sibling)).unwrap(), card);

    assert_success(workspace.run(&[
        "patch",
        "refresh",
        "--base",
        ".",
        root,
        "main.map",
        "main.patch",
    ]));
    let view: Value = serde_json::from_slice(&assert_success(workspace.run(&[
        "patch",
        "current",
        "--base",
        ".",
        root,
        "main.map",
        "main.patch",
    ])))
    .unwrap();
    assert_eq!(view["snapshot"]["path_prefix"], "book");
    assert_eq!(view["units"][0]["id"], root_id.as_str());
    assert_eq!(view["units"][1]["positions"][0]["source_path"], sibling);
    assert_eq!(view["matches_saved_patch"], true);

    assert_success(workspace.run(&["patch", "apply", "main.map", "main.patch", "--all"]));
    let map: ConfirmedMap =
        serde_json::from_slice(&fs::read(workspace.path("main.map")).unwrap()).unwrap();
    assert_eq!(&map.units[0].id, root_id);
    assert_eq!(map.units[1].fragments[0].source_path, sibling);
}

#[test]
fn yumark_edits_and_duplicate_paragraphs_use_the_same_review_flow_as_tex() {
    let workspace = Workspace::new();
    let root = workspace.path("main.yu");
    let original = "write_article manuscript::get()\n\n...\n\n# Title\n\nFirst.\n\n\\theorem:odd{A.}\n\\proof{B.}";
    fs::write(&root, original).unwrap();
    let preview: Value = serde_json::from_slice(&assert_success(
        workspace.run(&["preview", "main.yu", "draft"]),
    ))
    .unwrap();
    assert_eq!(preview["cards"][2]["kind"], "theorem");
    assert_success(workspace.run(&["init", "main.yu", "v1", "first.json"]));
    let prior = read_pair(&workspace.path("first.json"));
    let outline = assert_success(workspace.run(&["outline", "first.json"]));
    assert!(outline.starts_with(b"# Title ["));
    assert_success(workspace.run(&["map", "import", "first.json", "main.map"]));
    let edited = original.replace("First.", "First.\n\nFirst.");
    fs::write(&root, &edited).unwrap();
    assert_success(workspace.run(&["update", "main.yu", "v2", "first.json", "second.json"]));
    let updated = read_pair(&workspace.path("second.json"));
    let units = &updated.source_map.snapshot.units;
    assert_eq!(units[3].id, prior.source_map.snapshot.units[2].id);
    assert!(units[1].id.is_none() && units[2].id.is_none());
    assert_success(workspace.run(&["patch", "refresh", "main.yu", "main.map", "main.patch"]));
    let current: Value = serde_json::from_slice(&assert_success(workspace.run(&[
        "patch",
        "current",
        "main.yu",
        "main.map",
        "main.patch",
    ])))
    .unwrap();
    assert_eq!(
        current["units"][3]["statuses"],
        serde_json::json!(["confirmed"])
    );
    assert_eq!(
        current["units"][3]["positions"][0]["source_path"],
        "main.yu"
    );
    assert_eq!(fs::read_to_string(&root).unwrap(), edited);
}
