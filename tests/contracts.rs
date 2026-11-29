use serde_json::{json, Value};
use tojihimo::{
    ByteRange, ChangeProcedure, ContentHash, HistoryEntry, PermanentId, ProofDecisionAuthor,
    ProofNoteKind, ProofRelation, Resolution, ReviewStatus, Snapshot, SourceMap, UnitKind,
    FORMAT_VERSION,
};

const PREVIOUS: &str = include_str!("../fixtures/previous-source-map.json");
const PROCEDURE: &str = include_str!("../fixtures/change-procedure.json");

#[test]
fn v2_source_map_round_trips_a_figure_and_its_labels() {
    let fixture = include_str!("../fixtures/figure-source-map.json");
    let map: SourceMap = serde_json::from_str(fixture).unwrap();
    map.validate().unwrap();
    assert_eq!(map.format_version, FORMAT_VERSION);
    let unit = &map.snapshot.units[0];
    assert_eq!(unit.kind, UnitKind::Figure);
    assert_eq!(unit.figure_labels().collect::<Vec<_>>(), ["fig:demo"]);
    assert_eq!(
        serde_json::to_value(&map).unwrap(),
        serde_json::from_str::<Value>(fixture).unwrap()
    );

    let mut invalid = map;
    invalid.snapshot.units[0].proof_of = Some(ProofRelation::Unresolved {
        ref_keys: Vec::new(),
        candidate_theorems: Vec::new(),
    });
    assert!(invalid.validate().is_err());
}

fn previous_map() -> SourceMap {
    serde_json::from_str(PREVIOUS).unwrap()
}

fn procedure() -> ChangeProcedure {
    serde_json::from_str(PROCEDURE).unwrap()
}

fn current_snapshot() -> Snapshot {
    let mut current = previous_map().snapshot;
    current.version = "current".into();
    current.sources[0].original_text = concat!(
        "新\\input{shared}後\r\n\r\n\\input{shared}\r\n\r\n候補\r\n\r\n追加\r\n",
        "\\input{statement}\r\n\\input{appendix}\r\n"
    )
    .into();
    current.traversal.remove(7);
    current.traversal[5].range = ByteRange { start: 42, end: 48 };
    current.traversal[6].range = ByteRange { start: 52, end: 58 };
    current.units.remove(4);
    for span in current.units[4..]
        .iter_mut()
        .flat_map(|unit| &mut unit.spans)
    {
        *span -= 1;
    }
    current.units[0].content_hash = ContentHash::of_fragments(["新", "世界", "後"]);
    current.units[2].id = None;
    current.units[2].content_hash = ContentHash::of_fragments(["候補"]);
    current.units[3].id = Some(PermanentId::new("p-777777777777").unwrap());
    current.units[3].split_parent = None;
    current.units[3].content_hash = ContentHash::of_fragments(["追加"]);
    current.sources[0].range_index.truncate(4);
    for (unit, entry) in current.units[2..]
        .iter()
        .zip(&mut current.sources[0].range_index[2..])
    {
        entry.range = current.traversal[unit.spans[0]].range.clone();
        entry.ids = unit.id.iter().cloned().collect();
    }
    current.merge_successors.clear();
    current.units[6].proof_of = Some(ProofRelation::Unresolved {
        ref_keys: vec!["thm:x".into()],
        candidate_theorems: vec![4],
    });
    current
}

#[test]
fn source_map_round_trips_original_text_lineage_and_traversal() {
    let map = previous_map();
    map.validate().unwrap();
    assert_eq!(
        serde_json::to_value(&map).unwrap(),
        serde_json::from_str::<Value>(PREVIOUS).unwrap()
    );

    let snapshot = &map.snapshot;
    assert_eq!(
        snapshot.sources[0].original_text,
        concat!(
            "前\\input{shared}後\r\n\r\n\\input{shared}\r\n\r\n候補甲\r\n\r\n候補乙\r\n\r\n丙丁\r\n",
            "\\input{statement}\r\n\\input{appendix}\r\n"
        )
    );
    assert_eq!(snapshot.traversal[1], snapshot.traversal[4]);
    assert_eq!(snapshot.units[0].spans, [0, 1, 2]);
    assert_eq!(snapshot.units[1].spans, [4]);
    let unit_text: String = snapshot.units[0]
        .spans
        .iter()
        .map(|&position| {
            let span = &snapshot.traversal[position];
            let source = snapshot
                .sources
                .iter()
                .find(|s| s.path == span.source_path)
                .unwrap();
            &source.original_text[span.range.start..span.range.end]
        })
        .collect();
    assert_eq!(unit_text, "前世界後");
    let opening = snapshot
        .unit_by_id(snapshot.units[0].id.as_ref().unwrap())
        .unwrap();
    assert_eq!(
        opening.content_hash.as_str(),
        "sha256:6e81b78b273e9c82c978c8ffe43f5fd353dc7b65cde0e8b1053b7d80c31b4acf"
    );
    assert_eq!(
        opening.content_hash,
        ContentHash::of_fragments([unit_text.as_str()])
    );
    assert_eq!(
        opening.annotations["example.editor_note"],
        json!({"version": 1, "note": "Opening paragraph", "tags": ["intro", "reviewed"]})
    );
    let shared_ids = snapshot.sources[1]
        .ids_at(&snapshot.traversal[1].range)
        .unwrap();
    assert_eq!(
        shared_ids
            .iter()
            .map(PermanentId::as_str)
            .collect::<Vec<_>>(),
        ["p-aaaaaaaaaaaa", "p-bbbbbbbbbbbb"]
    );
    assert_eq!(
        snapshot.sources[0].ids_at(&snapshot.traversal[3].range),
        None
    );
    assert_eq!(snapshot.units[3].split_parent, snapshot.units[2].id);
    assert_eq!(
        snapshot.merge_successors[0].retired.as_str(),
        "p-ffffffffffff"
    );
    assert_eq!(
        snapshot.merge_successors[0].successor.as_str(),
        "p-eeeeeeeeeeee"
    );

    let json = serde_json::to_string(&map).unwrap();
    assert_eq!(serde_json::from_str::<SourceMap>(&json).unwrap(), map);
}

#[test]
fn procedure_round_trips_candidates_and_unresolved_history() {
    let mut map = previous_map();
    let current = current_snapshot();
    let procedure = procedure();
    procedure.validate(&map.snapshot, &current).unwrap();
    let json = serde_json::to_string(&procedure).unwrap();
    assert_eq!(
        serde_json::from_str::<ChangeProcedure>(&json).unwrap(),
        procedure
    );
    assert_eq!(
        serde_json::to_value(&procedure).unwrap(),
        serde_json::from_str::<Value>(PROCEDURE).unwrap()
    );

    let unresolved = &procedure.changes[1];
    let Resolution::Unresolved { stale, candidates } = &unresolved.resolution else {
        panic!("expected unresolved correspondence");
    };
    assert!(stale.is_none());
    assert_eq!(unresolved.review_status, ReviewStatus::Pending);
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].before, [2]);
    assert_eq!(candidates[1].before, [3]);
    assert!(current.units[unresolved.after[0]].id.is_none());
    assert_eq!(
        current.sources[0].ids_at(&current.traversal[5].range),
        Some(&[][..])
    );

    let previous = std::mem::replace(&mut map.snapshot, current);
    map.history.push(HistoryEntry {
        snapshot: previous,
        procedure,
    });
    let json = serde_json::to_string(&map).unwrap();
    let restored: SourceMap = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, map);
    restored.validate().unwrap();
    assert_eq!(restored.history[0].snapshot.version, "initial");
    assert_eq!(restored.history[1].snapshot.version, "previous");
}

#[test]
fn rejects_v1_and_other_unsupported_versions() {
    let v1_map = r#"{"format_version":1,"version":"old","sources":[]}"#;
    let v1_procedure = r#"{"format_version":1,"base_version":"old","changes":[]}"#;
    for err in [
        serde_json::from_str::<SourceMap>(v1_map).unwrap_err(),
        serde_json::from_str::<ChangeProcedure>(v1_procedure).unwrap_err(),
    ] {
        assert!(err.to_string().contains("unsupported format_version 1"));
    }

    let mut map = previous_map();
    let mut procedure = procedure();
    map.format_version = 3;
    procedure.format_version = 3;
    assert!(map
        .validate()
        .unwrap_err()
        .contains("unsupported format_version 3"));
    assert!(procedure
        .validate(&map.snapshot, &current_snapshot())
        .unwrap_err()
        .contains("unsupported format_version 3"));
}

#[test]
fn rejects_invalid_ids_during_construction_and_deserialization() {
    for id in [
        "p-123",
        "p-0123456789aG",
        "p-0123456789AB",
        "q-0123456789ab",
    ] {
        assert!(PermanentId::new(id).is_err());
        assert!(serde_json::from_value::<PermanentId>(json!(id)).is_err());
    }
}

#[test]
fn rejects_invalid_snapshot_ranges_and_traversal() {
    for (pointer, value, expected) in [
        ("/traversal/0/range/end", json!(1), "invalid UTF-8"),
        ("/traversal/0/range/end", json!(1000), "invalid UTF-8"),
        ("/traversal/2/range/end", json!(3), "invalid UTF-8"),
        (
            "/traversal/0/source_path",
            json!("missing.tex"),
            "unknown source",
        ),
        ("/sources/1/path", json!("main.tex"), "duplicate source"),
        ("/units/0/spans", json!([]), "no traversal spans"),
        ("/units/0/spans", json!([0, 2, 1]), "out of document order"),
        ("/units/0/spans", json!([0, 100]), "missing traversal"),
        ("/units/1/spans", json!([2, 4]), "belongs to multiple units"),
    ] {
        let mut snapshot = serde_json::to_value(previous_map().snapshot).unwrap();
        *snapshot.pointer_mut(pointer).unwrap() = value;
        assert_invalid_snapshot(snapshot, expected);
    }
}

#[test]
fn rejects_indexes_that_disagree_with_unit_spans() {
    let original = serde_json::to_value(previous_map().snapshot).unwrap();
    for (pointer, value) in [
        ("/sources/0/range_index", json!([])),
        ("/sources/0/range_index/0/range/end", json!(1)),
        ("/sources/1/range_index/0/ids", json!(["p-aaaaaaaaaaaa"])),
        (
            "/sources/1/range_index/0/ids",
            json!(["p-aaaaaaaaaaaa", "p-aaaaaaaaaaaa", "p-bbbbbbbbbbbb"]),
        ),
        (
            "/sources/1/range_index/0/ids",
            json!(["p-bbbbbbbbbbbb", "p-aaaaaaaaaaaa"]),
        ),
    ] {
        let mut snapshot = original.clone();
        *snapshot.pointer_mut(pointer).unwrap() = value;
        assert_invalid_snapshot(snapshot, "range_index");
    }

    let mut reordered = original.clone();
    reordered["sources"][0]["range_index"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    assert_invalid_snapshot(reordered, "range_index");

    let mut duplicate_id = original;
    duplicate_id["units"][1]["id"] = json!("p-aaaaaaaaaaaa");
    duplicate_id["sources"][1]["range_index"][0]["ids"] = json!(["p-aaaaaaaaaaaa"]);
    assert_invalid_snapshot(duplicate_id, "duplicate unit ID");
}

fn assert_invalid_snapshot(value: Value, expected: &str) {
    let snapshot: Snapshot = serde_json::from_value(value).unwrap();
    let err = snapshot.validate().unwrap_err();
    assert!(err.contains(expected), "{err}");
}

#[test]
fn rejects_broken_lineage_and_history() {
    let mut map = previous_map();
    map.snapshot.units[2].split_parent = map.snapshot.units[3].id.clone();
    assert!(map
        .validate()
        .unwrap_err()
        .contains("cycle in split parents"));

    let mut map = previous_map();
    map.snapshot.units[3].split_parent = None;
    assert!(map
        .validate()
        .unwrap_err()
        .contains("invalid units or lineage for Split"));

    let mut map = previous_map();
    map.snapshot.merge_successors[0].successor = PermanentId::new("p-000000000000").unwrap();
    assert!(map
        .validate()
        .unwrap_err()
        .contains("successor must name an active ID"));

    let mut map = previous_map();
    map.snapshot.merge_successors[0].successor = map.snapshot.units[0].id.clone().unwrap();
    assert!(map
        .validate()
        .unwrap_err()
        .contains("merge_successors do not match"));

    let mut map = previous_map();
    map.history[0].procedure.target_version = "missing".into();
    assert!(map
        .validate()
        .unwrap_err()
        .contains("do not match distinct snapshots"));

    let mut map = previous_map();
    map.history[0].snapshot.version = map.snapshot.version.clone();
    assert!(map
        .validate()
        .unwrap_err()
        .contains("duplicate snapshot version"));
}

#[test]
fn rejects_invalid_change_references_and_resolution() {
    let map = previous_map();
    let current = current_snapshot();
    for (pointer, value, expected) in [
        (
            "/base_version",
            json!("initial"),
            "do not match distinct snapshots",
        ),
        ("/changes/0/after", json!([10]), "has no units[10]"),
        ("/changes/0/before", json!([2]), "lineage for Edit"),
        (
            "/changes/1/before",
            json!([0, 2, 3]),
            "appears in multiple changes",
        ),
        (
            "/changes/1/resolution/candidates/0/before",
            json!([1]),
            "within the unresolved change",
        ),
        (
            "/changes/1/resolution/candidates/0/rationale",
            json!(" "),
            "explained correspondence",
        ),
        (
            "/changes/1/review_status",
            json!("approved"),
            "require pending review",
        ),
        (
            "/changes/1/resolution",
            json!({"state": "resolved", "kind": "merge"}),
            "require assigned IDs",
        ),
    ] {
        let mut record = serde_json::from_str::<Value>(PROCEDURE).unwrap();
        *record.pointer_mut(pointer).unwrap() = value;
        let procedure: ChangeProcedure = serde_json::from_value(record).unwrap();
        let err = procedure.validate(&map.snapshot, &current).unwrap_err();
        assert!(err.contains(expected), "{err}");
    }

    for index in [0, 1] {
        let mut incomplete = procedure();
        incomplete.changes.remove(index);
        assert!(incomplete
            .validate(&map.snapshot, &current)
            .unwrap_err()
            .contains("omits changed or unresolved"));
    }

    let mut procedure = procedure();
    let mut assigned = current;
    assigned.units[2].id = map.snapshot.units[2].id.clone();
    assigned.sources[0].range_index[2].ids = assigned.units[2].id.iter().cloned().collect();
    assert!(procedure
        .validate(&map.snapshot, &assigned)
        .unwrap_err()
        .contains("unassigned target identities"));
    let Resolution::Unresolved { candidates, .. } = &mut procedure.changes[1].resolution else {
        unreachable!();
    };
    candidates.clear();
    procedure
        .validate(&map.snapshot, &current_snapshot())
        .unwrap();
}

#[test]
fn validates_hashes_against_exact_bytes_including_repeated_spans() {
    let mut snapshot = previous_map().snapshot;
    snapshot.units[0].spans.push(4);
    snapshot.units.remove(1);
    snapshot.sources[1].range_index[0].ids.pop();
    snapshot.units[0].content_hash = ContentHash::of_fragments(["前", "世界", "後", "世界"]);
    snapshot.validate().unwrap();

    snapshot.units[0].content_hash = ContentHash::of_fragments(["前世界後"]);
    assert!(snapshot
        .validate()
        .unwrap_err()
        .contains("content_hash does not match"));

    let mut snapshot = previous_map().snapshot;
    snapshot.sources[0].original_text.replace_range(..3, "新");
    assert!(snapshot
        .validate()
        .unwrap_err()
        .contains("content_hash does not match"));
    assert_ne!(
        ContentHash::of_fragments(["a\r\n"]),
        ContentHash::of_fragments(["a\n"])
    );

    let mut json = serde_json::to_value(snapshot).unwrap();
    json["units"][0]["content_hash"] = json!("sha256:abcd");
    assert!(serde_json::from_value::<Snapshot>(json).is_err());
}

#[test]
fn distant_proof_has_its_own_spans_and_a_label_based_theorem_link() {
    let snapshot = previous_map().snapshot;
    let theorem = &snapshot.units[5];
    let proof = &snapshot.units[7];
    assert_eq!(theorem.kind, UnitKind::Theorem);
    assert_eq!(snapshot.units[6].kind, UnitKind::Paragraph);
    assert_eq!(proof.kind, UnitKind::Proof);
    assert_eq!(
        snapshot.traversal[theorem.spans[0]].source_path,
        "statement.tex"
    );
    assert_eq!(
        snapshot.traversal[proof.spans[0]].source_path,
        "appendix.tex"
    );
    assert!(theorem.spans.last() < proof.spans.first());
    assert!(snapshot.sources[2].original_text.contains(r"\label{thm:x}"));
    assert!(snapshot.sources[3].original_text.contains(r"\ref{thm:x}"));
    assert_eq!(
        proof.proof_of,
        Some(ProofRelation::Reference {
            label: "thm:x".into(),
            theorem_id: theorem.id.clone().unwrap(),
        })
    );
    snapshot.validate().unwrap();
}

#[test]
fn validates_proof_basis_and_preserves_unresolved_candidates() {
    let mut snapshot = previous_map().snapshot;
    let theorem_id = snapshot.units[5].id.clone().unwrap();
    snapshot.units[7].proof_of = Some(ProofRelation::AdjacentImmediatelyAfter { theorem_id });
    assert!(snapshot
        .validate()
        .unwrap_err()
        .contains("invalid proof_of relation"));

    snapshot.units[7].proof_of = Some(ProofRelation::Reference {
        label: "thm:x".into(),
        theorem_id: snapshot.units[6].id.clone().unwrap(),
    });
    assert!(snapshot
        .validate()
        .unwrap_err()
        .contains("invalid proof_of relation"));

    snapshot.units[7].proof_of = Some(ProofRelation::Unresolved {
        ref_keys: vec!["thm:x".into()],
        candidate_theorems: vec![5],
    });
    snapshot.validate().unwrap();
    let round_tripped: Snapshot =
        serde_json::from_value(serde_json::to_value(&snapshot).unwrap()).unwrap();
    assert_eq!(snapshot, round_tripped);

    snapshot.units[6].proof_of = snapshot.units[7].proof_of.take();
    assert!(snapshot
        .validate()
        .unwrap_err()
        .contains("proof_of on a non-proof unit"));

    snapshot.units[6].proof_of = None;
    snapshot.units[7].proof_of = Some(ProofRelation::Unresolved {
        ref_keys: vec![],
        candidate_theorems: vec![6],
    });
    assert!(snapshot
        .validate()
        .unwrap_err()
        .contains("invalid proof_of relation"));
}

#[test]
fn procedure_reports_unlinked_units_without_blocking_validation() {
    let base = previous_map().snapshot;
    let target = current_snapshot();
    let mut procedure = procedure();
    assert_eq!(procedure.proof_notes, target.proof_notes());
    let [theorem, proof] = procedure.proof_notes.as_slice() else {
        panic!("expected one theorem note and one proof note");
    };
    assert_eq!(theorem.kind, ProofNoteKind::TheoremWithoutLinkedProof);
    assert_eq!(theorem.nearby_candidates, [proof.unit]);
    assert_eq!(proof.kind, ProofNoteKind::ProofWithoutResolvedTheorem);
    assert_eq!(proof.ref_keys, ["thm:x"]);
    assert_eq!(proof.recorded_candidates, [theorem.unit]);
    assert_eq!(proof.adjacent, None);
    procedure.validate(&base, &target).unwrap();

    procedure.proof_notes.clear();
    procedure.validate(&base, &target).unwrap();
}

#[test]
fn proof_notes_keep_adjacency_and_nearby_candidates_in_source_order() {
    let mut snapshot = previous_map().snapshot;
    snapshot.units[4].kind = UnitKind::Proof;
    snapshot.units[6].kind = UnitKind::Proof;
    snapshot.units[7].proof_of = None;
    snapshot.validate().unwrap();
    let notes = snapshot.proof_notes();
    let theorem = notes.iter().find(|note| note.unit == 5).unwrap();
    assert_eq!(theorem.adjacent, Some(6));
    assert_eq!(theorem.nearby_candidates, [4, 6]);
    assert!(theorem.ref_keys.is_empty());
    let proof = notes.iter().find(|note| note.unit == 6).unwrap();
    assert_eq!(proof.adjacent, Some(5));
}

#[test]
fn human_and_llm_proof_decisions_round_trip_in_history() {
    let mut unlinked = previous_map().snapshot;
    unlinked.units[7].proof_of = None;
    unlinked.merge_successors.clear();
    let mut assessed = unlinked.clone();
    assessed.version = "assessed".into();
    assessed.units[7].proof_of = Some(ProofRelation::Unresolved {
        ref_keys: vec!["thm:x".into()],
        candidate_theorems: vec![5],
    });

    fn procedure_between(base: &Snapshot, target: &Snapshot) -> ChangeProcedure {
        ChangeProcedure {
            format_version: FORMAT_VERSION,
            base_version: base.version.clone(),
            target_version: target.version.clone(),
            changes: vec![],
            proof_notes: target.proof_notes(),
            damaged_regions: Vec::new(),
            tex_scan: None,
        }
    }

    for decided_by in [ProofDecisionAuthor::Human, ProofDecisionAuthor::Llm] {
        let mut decided = assessed.clone();
        decided.version = "decided".into();
        let decision = ProofRelation::Decided {
            theorem_id: assessed.units[5].id.clone().unwrap(),
            decided_by,
            rationale: "The appendix proof establishes the statement of the theorem.".into(),
        };
        decided.units[7].proof_of = Some(decision.clone());
        assert!(decided.proof_notes().is_empty());

        let mut later = decided.clone();
        later.version = "later".into();
        let map = SourceMap {
            format_version: FORMAT_VERSION,
            history: vec![
                HistoryEntry {
                    procedure: procedure_between(&unlinked, &assessed),
                    snapshot: unlinked.clone(),
                },
                HistoryEntry {
                    procedure: procedure_between(&assessed, &decided),
                    snapshot: assessed.clone(),
                },
                HistoryEntry {
                    procedure: procedure_between(&decided, &later),
                    snapshot: decided,
                },
            ],
            snapshot: later,
        };
        let restored: SourceMap =
            serde_json::from_value(serde_json::to_value(&map).unwrap()).unwrap();
        restored.validate().unwrap();
        assert_eq!(restored.history[0].procedure.proof_notes.len(), 2);
        assert_eq!(
            restored.history[2].snapshot.units[7].proof_of,
            Some(decision)
        );
    }

    assessed.units[7].proof_of = Some(ProofRelation::Decided {
        theorem_id: assessed.units[5].id.clone().unwrap(),
        decided_by: ProofDecisionAuthor::Human,
        rationale: " ".into(),
    });
    assert!(assessed
        .validate()
        .unwrap_err()
        .contains("invalid proof_of relation"));
}
