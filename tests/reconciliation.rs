use tojihimo::reconciliation::{
    initialize, reconcile, ScannedProofRelation, ScannedSnapshot, ScannedSource, ScannedUnit,
};
use tojihimo::{
    ByteRange, Change, ChangeKind, ContentHash, ProofDecisionAuthor, ProofNoteKind, ProofRelation,
    RecoveryKind, Resolution, ReviewStatus, Snapshot, SourceMap, SourceSpan, UnitKind,
    FORMAT_VERSION,
};

use UnitKind::{Paragraph, Proof, Theorem};

fn empty() -> SourceMap {
    SourceMap {
        format_version: FORMAT_VERSION,
        history: Vec::new(),
        snapshot: Snapshot {
            version: "empty".into(),
            sources: Vec::new(),
            traversal: Vec::new(),
            units: Vec::new(),
            merge_successors: Vec::new(),
            appendix_markers: Vec::new(),
        },
    }
}

fn scan(version: &str, rows: &[(&str, UnitKind, &str)]) -> ScannedSnapshot {
    let mut sources: Vec<ScannedSource> = Vec::new();
    let mut traversal = Vec::new();
    let mut units = Vec::new();
    for &(path, kind, text) in rows {
        let index = sources
            .iter()
            .position(|source| source.path == path)
            .unwrap_or_else(|| {
                sources.push(ScannedSource {
                    path: path.into(),
                    original_text: String::new(),
                });
                sources.len() - 1
            });
        let original = &mut sources[index].original_text;
        let start = original.len();
        original.push_str(text);
        let range = ByteRange {
            start,
            end: original.len(),
        };
        original.push_str("\r\n");
        units.push(ScannedUnit {
            kind,
            spans: vec![traversal.len()],
            proof_of: None,
            damaged: false,
        });
        traversal.push(SourceSpan {
            source_path: path.into(),
            range,
        });
    }
    ScannedSnapshot {
        version: version.into(),
        sources,
        traversal,
        units,
        damaged_regions: Vec::new(),
    }
}

fn paragraphs(version: &str, texts: &[&str]) -> ScannedSnapshot {
    let units: Vec<_> = texts
        .iter()
        .map(|&text| ("main.tex", Paragraph, text))
        .collect();
    scan(version, &units)
}

fn changes(map: &SourceMap) -> &[Change] {
    &map.history.last().unwrap().procedure.changes
}

fn resolved(map: &SourceMap, kind: ChangeKind, before: &[usize], after: &[usize]) -> bool {
    changes(map).iter().any(|change| {
        change.resolution == (Resolution::Resolved { kind })
            && change.before == before
            && change.after == after
    })
}

#[test]
fn reconciles_each_change_kind_and_preserves_history_ids_and_lineage() {
    let old = reconcile(
        &empty(),
        scan(
            "old",
            &[
                ("main.tex", Paragraph, "αααααα"),
                ("main.tex", Paragraph, "bbbbbbbbbb"),
                ("main.tex", Paragraph, "cccccccccδ"),
                ("main.tex", Paragraph, "ddddddddddeeee"),
                ("main.tex", Paragraph, "fffffffff"),
                ("main.tex", Paragraph, "gggg"),
                ("main.tex", Paragraph, "hhhhhhhh"),
            ],
        ),
    )
    .unwrap();
    let rows = [
        ("other.tex", Paragraph, "bbbbbbbbbβ"),
        ("main.tex", Paragraph, "αααααα"),
        ("main.tex", Paragraph, "cccccccccε"),
        ("main.tex", Paragraph, "dddddddddd"),
        ("other.tex", Paragraph, "eeee"),
        ("main.tex", Paragraph, "fffffffffgggg"),
        ("main.tex", Paragraph, "iiiiiiiiii"),
    ];
    let current = reconcile(&old, scan("current", &rows)).unwrap();
    let before = &old.snapshot.units;
    let after = &current.snapshot.units;
    for (kind, left, right) in [
        (ChangeKind::Move, &[0][..], &[1][..]),
        (ChangeKind::MoveAndEdit, &[1][..], &[0][..]),
        (ChangeKind::Edit, &[2][..], &[2][..]),
        (ChangeKind::Split, &[3][..], &[3, 4][..]),
        (ChangeKind::Merge, &[4, 5][..], &[5][..]),
        (ChangeKind::Delete, &[6][..], &[][..]),
        (ChangeKind::Insert, &[][..], &[6][..]),
    ] {
        assert!(
            resolved(&current, kind, left, right),
            "{kind:?}: {:?}",
            changes(&current)
        );
    }
    assert_eq!(changes(&current).len(), 7);
    assert!(changes(&current)
        .iter()
        .all(|change| change.review_status == ReviewStatus::Pending));
    assert_eq!(after[0].id, before[1].id);
    assert_eq!(after[1].id, before[0].id);
    assert_eq!(after[2].id, before[2].id);
    assert_eq!(after[3].id, before[3].id);
    assert_eq!(after[4].split_parent, before[3].id);
    assert_eq!(after[5].id, before[4].id);
    let retirement = &current.snapshot.merge_successors;
    assert_eq!(retirement.len(), 1);
    assert_eq!(Some(&retirement[0].retired), before[5].id.as_ref());
    assert_eq!(Some(&retirement[0].successor), after[5].id.as_ref());
    assert_eq!(current.history[0], old.history[0]);
    assert_eq!(current.history[1].snapshot, old.snapshot);

    let mut next_rows = rows.to_vec();
    next_rows.push(("main.tex", Paragraph, "zzzzzzzz"));
    let later = reconcile(&current, scan("later", &next_rows)).unwrap();
    assert_eq!(changes(&later).len(), 1);
    assert!(resolved(&later, ChangeKind::Insert, &[], &[7]));
    assert_eq!(
        &later.snapshot.units[..7],
        current.snapshot.units.as_slice()
    );
    assert!(before
        .iter()
        .all(|unit| unit.id != later.snapshot.units[7].id));
    assert!(later.snapshot.merge_successors.is_empty());
    assert_eq!(later.history[2].snapshot.merge_successors, *retirement);
    let roundtrip: SourceMap =
        serde_json::from_str(&serde_json::to_string(&later).unwrap()).unwrap();
    assert_eq!(roundtrip, later);
    roundtrip.validate().unwrap();
}

#[test]
fn duplicate_occurrences_stay_unresolved_even_when_position_and_paths_look_stable() {
    let repeated = [
        ("a.tex", Paragraph, "same text"),
        ("b.tex", Paragraph, "same text"),
        ("a.tex", Theorem, "same text"),
    ];
    let old = reconcile(&empty(), scan("old", &repeated)).unwrap();
    let current = reconcile(&old, scan("current", &repeated)).unwrap();
    let [ambiguity] = changes(&current) else {
        panic!("{:?}", changes(&current))
    };
    assert_eq!(ambiguity.before, [0, 1]);
    assert_eq!(ambiguity.after, [0, 1]);
    let Resolution::Unresolved {
        stale: Some(stale),
        candidates,
    } = &ambiguity.resolution
    else {
        panic!("{ambiguity:?}")
    };
    assert_eq!(stale.len(), 2);
    assert_eq!(stale[0].id, *old.snapshot.units[0].id.as_ref().unwrap());
    assert_eq!(stale[1].id, *old.snapshot.units[1].id.as_ref().unwrap());
    assert_eq!(candidates.len(), 4);
    for candidate in candidates {
        assert!(candidate.rationale.contains("Exact text matches"));
    }
    assert!(current.snapshot.units[..2]
        .iter()
        .all(|unit| unit.id.is_none()));
    assert_eq!(current.snapshot.units[2].id, old.snapshot.units[2].id);
    let range = &current.snapshot.traversal[0].range;
    assert_eq!(current.snapshot.sources[0].ids_at(range), Some(&[][..]));

    let later = reconcile(&current, scan("later", &repeated[1..])).unwrap();
    assert!(changes(&later).iter().any(|change| {
        matches!(&change.resolution, Resolution::Unresolved { stale: Some(ids), candidates }
            if ids == stale && candidates.len() == 2
                && candidates.iter().all(|candidate| candidate.stale_ids.len() == 1))
    }));
    assert!(later.snapshot.units[0].id.is_none());
    assert_eq!(later.history[1].procedure.changes[0], *ambiguity);
    later.validate().unwrap();
}

#[test]
fn edit_and_candidate_distance_boundaries() {
    let old_text = "a".repeat(100);
    let old = reconcile(&empty(), paragraphs("old", &[&old_text])).unwrap();
    for substitutions in [30, 31, 45, 50, 51] {
        let text = "a".repeat(100 - substitutions) + &"b".repeat(substitutions);
        let current = reconcile(&old, paragraphs("current", &[&text])).unwrap();
        match substitutions {
            30 => {
                assert!(resolved(&current, ChangeKind::Edit, &[0], &[0]));
                assert_eq!(current.snapshot.units[0].id, old.snapshot.units[0].id);
            }
            51 => {
                assert!(resolved(&current, ChangeKind::Insert, &[], &[0]));
                assert!(resolved(&current, ChangeKind::Delete, &[0], &[]));
                assert_ne!(current.snapshot.units[0].id, old.snapshot.units[0].id);
            }
            _ => {
                let Resolution::Unresolved { candidates, .. } = &changes(&current)[0].resolution
                else {
                    panic!("{:?}", changes(&current))
                };
                assert_eq!(candidates.len(), 1);
                assert!(candidates[0]
                    .rationale
                    .contains(&format!("{substitutions}.00%")));
                assert!(current.snapshot.units[0].id.is_none());
                if substitutions >= 45 {
                    assert!(candidates[0].rationale.contains("0 transported"));
                }
            }
        }
    }
}

#[test]
fn edit_alternatives_at_the_margin_require_review() {
    let old_text = "a".repeat(100);
    let best = "a".repeat(90) + &"b".repeat(10);
    let old = reconcile(&empty(), paragraphs("old", &[&old_text])).unwrap();
    for competitor_distance in [14, 15, 16] {
        let competitor = "a".repeat(100 - competitor_distance) + &"c".repeat(competitor_distance);
        let current = reconcile(&old, paragraphs("current", &[&best, &competitor])).unwrap();
        if competitor_distance == 16 {
            assert!(resolved(&current, ChangeKind::Edit, &[0], &[0]));
            assert!(resolved(&current, ChangeKind::Insert, &[], &[1]));
        } else {
            let [change] = changes(&current) else {
                panic!("{:?}", changes(&current))
            };
            let Resolution::Unresolved { candidates, .. } = &change.resolution else {
                panic!("{change:?}")
            };
            assert_eq!(change.after, [0, 1]);
            assert_eq!(candidates.len(), 2);
            assert!(current.snapshot.units.iter().all(|unit| unit.id.is_none()));
        }
    }
}

#[test]
fn split_and_merge_require_a_clear_inheritor() {
    for (long, short, confirmed) in [(20, 20, false), (21, 19, false), (22, 18, true)] {
        let left = "a".repeat(long);
        let right = "b".repeat(short);
        let joined = left.clone() + &right;
        for split in [true, false] {
            let single = [&joined[..]];
            let multiple = [&left[..], &right[..]];
            let (before, after) = if split {
                (&single[..], &multiple[..])
            } else {
                (&multiple[..], &single[..])
            };
            let old = reconcile(&empty(), paragraphs("old", before)).unwrap();
            let current = reconcile(&old, paragraphs("current", after)).unwrap();
            let [change] = changes(&current) else {
                panic!("{:?}", changes(&current))
            };
            if confirmed {
                let kind = if split {
                    ChangeKind::Split
                } else {
                    ChangeKind::Merge
                };
                assert_eq!(change.resolution, Resolution::Resolved { kind });
                assert_eq!(current.snapshot.units[0].id, old.snapshot.units[0].id);
            } else {
                let Resolution::Unresolved { candidates, .. } = &change.resolution else {
                    panic!("{change:?}")
                };
                assert_eq!(candidates.len(), 3);
                assert!(candidates.iter().any(|candidate| {
                    candidate.before == change.before
                        && candidate.after == change.after
                        && candidate.rationale.contains("Combined text distance 0.00%")
                }));
                assert!(current.snapshot.units.iter().all(|unit| unit.id.is_none()));
                assert!(current.snapshot.merge_successors.is_empty());
            }
        }
    }
}

#[test]
fn keeps_occurrence_ranges_exact_across_files_and_repeated_inputs() {
    let scan = ScannedSnapshot {
        version: "scan".into(),
        sources: vec![
            ScannedSource {
                path: "a.tex".into(),
                original_text: "λ\r\n".into(),
            },
            ScannedSource {
                path: "b.tex".into(),
                original_text: "界\n".into(),
            },
        ],
        traversal: vec![
            SourceSpan {
                source_path: "a.tex".into(),
                range: ByteRange { start: 0, end: 4 },
            },
            SourceSpan {
                source_path: "b.tex".into(),
                range: ByteRange { start: 0, end: 3 },
            },
            SourceSpan {
                source_path: "a.tex".into(),
                range: ByteRange { start: 0, end: 4 },
            },
        ],
        units: vec![
            ScannedUnit {
                kind: Paragraph,
                spans: vec![0, 1],
                proof_of: None,
                damaged: false,
            },
            ScannedUnit {
                kind: Paragraph,
                spans: vec![2],
                proof_of: None,
                damaged: false,
            },
        ],
        damaged_regions: Vec::new(),
    };
    let map = reconcile(&empty(), scan.clone()).unwrap();
    let a = &map.snapshot.sources[0];
    assert_eq!(a.original_text, "λ\r\n");
    assert_eq!(
        map.snapshot.units[0].content_hash,
        ContentHash::of_fragments(["λ\r\n", "界"])
    );
    assert_eq!(a.ids_at(&scan.traversal[0].range).unwrap().len(), 2);
    assert!(reconcile(&map, scan.clone())
        .unwrap_err()
        .contains("duplicate snapshot version"));
    let mut invalid = scan;
    invalid.traversal[0].range.start = 1;
    assert!(reconcile(&empty(), invalid)
        .unwrap_err()
        .contains("invalid source path or byte range"));
}

#[test]
fn carries_applicable_decisions_and_reports_proofs_and_theorems_separately() {
    let old_scan = scan(
        "old",
        &[
            ("main.tex", Theorem, "AAAAAAAAAA"),
            ("main.tex", Proof, "PPPPPPPPPP"),
            ("main.tex", Theorem, "BBBBBBBBBB"),
            ("main.tex", Proof, "QQQQQQQQQQ"),
        ],
    );
    for decided_by in [ProofDecisionAuthor::Human, ProofDecisionAuthor::Llm] {
        let mut old = reconcile(&empty(), old_scan.clone()).unwrap();
        let decided = ProofRelation::Decided {
            theorem_id: old.snapshot.units[0].id.clone().unwrap(),
            decided_by,
            rationale: "Reviewed proof of the first theorem.".into(),
        };
        old.snapshot.units[1].proof_of = Some(decided.clone());
        let mut scan = scan(
            "current",
            &[
                ("main.tex", Theorem, "AAAAAAAAAα"),
                ("proof.tex", Theorem, "BBBBBBBBBB"),
                ("proof.tex", Proof, "PPPPPPPPPπ"),
                ("proof.tex", Proof, "QQQQQQQQQQ"),
            ],
        );
        scan.units[2].proof_of =
            Some(ScannedProofRelation::AdjacentImmediatelyAfter { theorem: 1 });
        scan.units[3].proof_of = Some(ScannedProofRelation::Unresolved {
            ref_keys: vec!["missing".into()],
            candidate_theorems: vec![1],
        });
        let current = reconcile(&old, scan.clone()).unwrap();
        assert_eq!(current.snapshot.units[2].id, old.snapshot.units[1].id);
        assert_eq!(current.snapshot.units[2].proof_of, Some(decided.clone()));
        assert_eq!(
            current.history.last().unwrap().snapshot.units[1].proof_of,
            Some(decided)
        );
        let notes = &current.history.last().unwrap().procedure.proof_notes;
        assert_eq!(notes.len(), 2);
        assert_eq!(
            (notes[0].kind, notes[0].unit),
            (ProofNoteKind::TheoremWithoutLinkedProof, 1)
        );
        assert_eq!(
            (notes[1].kind, notes[1].unit),
            (ProofNoteKind::ProofWithoutResolvedTheorem, 3)
        );
        assert_eq!(notes[1].ref_keys, ["missing"]);
        assert_eq!(notes[1].recorded_candidates, [1]);

        scan.units[2].proof_of = Some(ScannedProofRelation::Reference {
            label: "thm:other".into(),
            theorem: 1,
        });
        let conflict = reconcile(&old, scan).unwrap();
        assert_eq!(
            conflict.snapshot.units[2].proof_of,
            Some(ProofRelation::Unresolved {
                ref_keys: vec!["thm:other".into()],
                candidate_theorems: vec![0, 1],
            })
        );
    }
}

#[test]
fn a_decision_becomes_review_evidence_when_its_theorem_splits() {
    let mut old = reconcile(
        &empty(),
        scan(
            "old",
            &[
                ("main.tex", Theorem, "AAAAAAAAAABBBB"),
                ("main.tex", Proof, "PPPPPPPPPP"),
            ],
        ),
    )
    .unwrap();
    let decision = ProofRelation::Decided {
        theorem_id: old.snapshot.units[0].id.clone().unwrap(),
        decided_by: ProofDecisionAuthor::Human,
        rationale: "Reviewed the combined statement.".into(),
    };
    old.snapshot.units[1].proof_of = Some(decision.clone());
    let mut scan = scan(
        "current",
        &[
            ("main.tex", Theorem, "AAAAAAAAAA"),
            ("main.tex", Theorem, "BBBB"),
            ("main.tex", Proof, "PPPPPPPPPP"),
            ("main.tex", Proof, "QQQQQQQQQQ"),
        ],
    );
    scan.units[2].proof_of = Some(ScannedProofRelation::AdjacentImmediatelyAfter { theorem: 1 });
    scan.units[3].proof_of = Some(ScannedProofRelation::Reference {
        label: "thm:child".into(),
        theorem: 1,
    });
    let current = reconcile(&old, scan).unwrap();
    assert!(resolved(&current, ChangeKind::Split, &[0], &[0, 1]));
    assert_eq!(
        current.history.last().unwrap().snapshot.units[1].proof_of,
        Some(decision)
    );
    assert_eq!(
        current.snapshot.units[2].proof_of,
        Some(ProofRelation::Unresolved {
            ref_keys: Vec::new(),
            candidate_theorems: vec![0, 1],
        })
    );
    assert_eq!(
        current.snapshot.units[3].proof_of,
        Some(ProofRelation::Reference {
            label: "thm:child".into(),
            theorem_id: current.snapshot.units[1].id.clone().unwrap(),
        })
    );
}

#[test]
fn reference_to_unassigned_theorem_keeps_its_key_and_candidate() {
    let mut scan = scan(
        "old",
        &[
            ("main.tex", Theorem, "duplicate"),
            ("main.tex", Theorem, "duplicate"),
            ("main.tex", Proof, "proof text"),
        ],
    );
    let old = reconcile(&empty(), scan.clone()).unwrap();
    scan.version = "current".into();
    scan.units[2].proof_of = Some(ScannedProofRelation::Reference {
        label: "thm:dup".into(),
        theorem: 0,
    });
    let current = reconcile(&old, scan.clone()).unwrap();
    assert_eq!(
        current.snapshot.units[2].proof_of,
        Some(ProofRelation::Unresolved {
            ref_keys: vec!["thm:dup".into()],
            candidate_theorems: vec![0],
        })
    );
    scan.units[2].proof_of = Some(ScannedProofRelation::AdjacentImmediatelyAfter { theorem: 0 });
    assert!(reconcile(&old, scan)
        .unwrap_err()
        .contains("invalid scan proof evidence"));
}

#[test]
fn initial_creation_assigns_ids_to_every_occurrence_and_starts_history() {
    let mut scan = paragraphs("first-scan", &["duplicate", "duplicate", "broken"]);
    scan.units[2].damaged = true;
    scan.damaged_regions.push(scan.traversal[2].clone());
    let result = initialize(scan.clone()).unwrap();
    assert_eq!(result.history.len(), 1);
    let root = &result.history[0];
    assert_eq!(root.snapshot.version, "initial");
    assert!(root.snapshot.sources.is_empty());
    assert!(root.snapshot.units.is_empty());
    assert_eq!(root.procedure.target_version, "first-scan");
    assert_eq!(root.procedure.damaged_regions, scan.damaged_regions);
    for (index, unit) in result.snapshot.units.iter().enumerate() {
        assert_eq!(
            unit.id.as_ref().unwrap().as_str(),
            format!("p-{:012x}", index + 1)
        );
        assert!(resolved(&result, ChangeKind::Insert, &[], &[index]));
    }
    assert_eq!(
        result.snapshot.sources[0].original_text,
        scan.sources[0].original_text
    );
    result.validate().unwrap();
}

#[test]
fn damage_can_hide_a_unit_and_repeated_scans_keep_its_id_reserved() {
    let old_texts = [
        "xxxxxxxxxx",
        "border left",
        "tttttttttt",
        "border right",
        "yyyyyyyyyy",
    ];
    let old = initialize(paragraphs("old", &old_texts)).unwrap();
    let id = old.snapshot.units[2].id.clone().unwrap();
    let mut broken = paragraphs(
        "broken",
        &[
            "xxxxxxxxxξ",
            "border left",
            "unparsed\\begin{",
            "border right",
            "yyyyyyyyyψ",
        ],
    );
    broken.damaged_regions.push(broken.traversal[2].clone());
    broken.units.remove(2); // The scanner retained source bytes, but emitted no unit.
    let damaged = reconcile(&old, broken.clone()).unwrap();
    assert!(resolved(&damaged, ChangeKind::Edit, &[0], &[0]));
    assert!(resolved(&damaged, ChangeKind::Edit, &[4], &[3]));
    let pending = changes(&damaged)
        .iter()
        .find(|change| change.before == [2])
        .unwrap();
    assert!(pending.after.is_empty());
    let Resolution::PendingDamage { stale, candidates } = &pending.resolution else {
        panic!("{pending:?}")
    };
    assert_eq!(pending.review_status, ReviewStatus::Pending);
    assert_eq!(stale[0].id, id);
    assert_eq!(stale[0].version, "old");
    assert_eq!(stale[0].unit, 2);
    assert!(candidates.is_empty());
    assert!(damaged.snapshot.unit_by_id(&id).is_none());

    broken.version = "still-broken".into();
    let still_broken = reconcile(&damaged, broken).unwrap();
    let [pending_again] = changes(&still_broken) else {
        panic!("{:?}", changes(&still_broken))
    };
    assert!(pending_again.before.is_empty() && pending_again.after.is_empty());
    assert_eq!(pending_again.resolution, pending.resolution);

    let fixed = reconcile(
        &still_broken,
        paragraphs(
            "fixed",
            &[
                "xxxxxxxxxξ",
                "border left",
                "tttttttttτ",
                "border right",
                "yyyyyyyyyψ",
                "zzzzzzzzzz",
            ],
        ),
    )
    .unwrap();
    assert_eq!(fixed.snapshot.units[2].id, Some(id.clone()));
    assert_ne!(fixed.snapshot.units[5].id, Some(id));
    assert!(changes(&fixed).iter().any(|change| matches!(
        change.resolution,
        Resolution::Recovered {
            kind: RecoveryKind::Restore,
            ..
        }
    )));
    let roundtrip: SourceMap =
        serde_json::from_str(&serde_json::to_string(&fixed).unwrap()).unwrap();
    assert_eq!(roundtrip, fixed);
    roundtrip.validate().unwrap();

    let mut wrong_origin = roundtrip.clone();
    let recovery = wrong_origin
        .history
        .last_mut()
        .unwrap()
        .procedure
        .changes
        .iter_mut()
        .find(|change| matches!(change.resolution, Resolution::Recovered { .. }))
        .unwrap();
    let Resolution::Recovered { stale, .. } = &mut recovery.resolution else {
        unreachable!()
    };
    stale[0].unit = 1;
    assert!(wrong_origin
        .validate()
        .unwrap_err()
        .contains("does not match the recorded history"));

    let mut omitted_pending = roundtrip;
    omitted_pending.history[2].procedure.changes.clear();
    assert!(omitted_pending
        .validate()
        .unwrap_err()
        .contains("omits pending identities"));
}

#[test]
fn a_damaged_exact_match_stays_a_candidate_and_cannot_claim_an_id() {
    let old = initialize(paragraphs("old", &["target"])).unwrap();
    let mut broken = paragraphs("damaged", &["target"]);
    broken.units[0].damaged = true;
    broken.damaged_regions.push(broken.traversal[0].clone());
    let damaged = reconcile(&old, broken.clone()).unwrap();
    assert!(damaged.snapshot.units[0].id.is_none());
    let expected: tojihimo::ChangeProcedure =
        serde_json::from_str(include_str!("../fixtures/damaged-change-procedure.json")).unwrap();
    assert_eq!(damaged.history.last().unwrap().procedure, expected);
    expected.validate(&old.snapshot, &damaged.snapshot).unwrap();

    broken.version = "damaged-again".into();
    let again = reconcile(&damaged, broken).unwrap();
    assert!(changes(&again).iter().any(|change| matches!(
        &change.resolution, Resolution::PendingDamage { candidates, .. }
            if candidates.iter().any(|candidate| candidate.before.is_empty()
                && candidate.stale_ids == [old.snapshot.units[0].id.clone().unwrap()])
    )));

    let clean = reconcile(&again, paragraphs("clean", &["target"])).unwrap();
    assert_eq!(clean.snapshot.units[0].id, old.snapshot.units[0].id);
    assert!(changes(&clean).iter().any(|change| matches!(
        change.resolution,
        Resolution::Recovered {
            kind: RecoveryKind::Restore,
            ..
        }
    )));

    let mut elsewhere = scan("elsewhere", &[("elsewhere.tex", Paragraph, "%%%%%%")]);
    elsewhere.units[0].damaged = true;
    let still_pending = reconcile(&damaged, elsewhere).unwrap();
    assert!(changes(&still_pending).iter().any(|change| matches!(
        &change.resolution, Resolution::PendingDamage { stale, .. }
            if stale.iter().any(|record| Some(&record.id) == old.snapshot.units[0].id.as_ref())
    )));

    let deleted = reconcile(&still_pending, paragraphs("gone", &[])).unwrap();
    assert!(changes(&deleted).iter().any(|change| matches!(
        change.resolution,
        Resolution::Recovered {
            kind: RecoveryKind::Delete,
            ..
        }
    )));
}

#[test]
fn a_damaged_duplicate_blocks_a_conflicting_clean_confirmation() {
    let old = initialize(paragraphs("old", &["target text"])).unwrap();
    let mut broken = scan(
        "damaged",
        &[
            ("original.tex", Paragraph, "target text"),
            ("different.tex", Paragraph, "target text"),
        ],
    );
    broken.units[1].damaged = true;
    let current = reconcile(&old, broken).unwrap();
    let [change] = changes(&current) else {
        panic!("{:?}", changes(&current))
    };
    let Resolution::PendingDamage { stale, candidates } = &change.resolution else {
        panic!("{change:?}")
    };
    assert_eq!(stale[0].id, *old.snapshot.units[0].id.as_ref().unwrap());
    assert_eq!(candidates.len(), 2);
    assert!(current.snapshot.units.iter().all(|unit| unit.id.is_none()));
}

#[test]
fn a_clean_scan_can_merge_a_pending_id_into_an_active_unit() {
    let old = initialize(paragraphs("old", &["aaaaaaaaaa", "bbbb"])).unwrap();
    let mut broken = paragraphs("damaged", &["aaaaaaaaaa", "??"]);
    broken.damaged_regions.push(broken.traversal[1].clone());
    let pending = reconcile(&old, broken).unwrap();
    assert_eq!(pending.snapshot.units[0].id, old.snapshot.units[0].id);
    assert!(pending.snapshot.units[1].id.is_none());
    let clean = reconcile(&pending, paragraphs("clean", &["aaaaaaaaaabbbb"])).unwrap();
    assert_eq!(clean.snapshot.units[0].id, old.snapshot.units[0].id);
    assert!(changes(&clean).iter().any(|change| matches!(
        change.resolution,
        Resolution::Recovered {
            kind: RecoveryKind::Merge,
            ..
        }
    )));
    assert_eq!(
        clean.snapshot.merge_successors[0].retired,
        *old.snapshot.units[1].id.as_ref().unwrap()
    );
    clean.validate().unwrap();
}

#[test]
fn an_unparsed_move_keeps_its_id_pending_until_the_new_file_is_clean() {
    let old = initialize(scan("old", &[("old.tex", Paragraph, "a moved paragraph")])).unwrap();
    let mut damaged = scan(
        "damaged",
        &[("new.tex", Paragraph, "broken {a moved paragraph")],
    );
    damaged.damaged_regions.push(damaged.traversal[0].clone());
    damaged.units.clear();

    let pending = reconcile(&old, damaged).unwrap();
    let [change] = changes(&pending) else {
        panic!("{:?}", changes(&pending))
    };
    assert!(
        matches!(&change.resolution, Resolution::PendingDamage { stale, .. }
        if stale[0].id == *old.snapshot.units[0].id.as_ref().unwrap())
    );

    let clean = reconcile(
        &pending,
        scan("clean", &[("new.tex", Paragraph, "a moved paragraph")]),
    )
    .unwrap();
    assert_eq!(clean.snapshot.units[0].id, old.snapshot.units[0].id);
}

#[test]
fn a_pending_unit_before_its_surviving_neighbor_can_merge_on_recovery() {
    let old = initialize(paragraphs("old", &["bbbb", "aaaaaaaaaa"])).unwrap();
    let mut damaged = paragraphs("damaged", &["??", "aaaaaaaaaa"]);
    damaged.damaged_regions.push(damaged.traversal[0].clone());
    let pending = reconcile(&old, damaged).unwrap();
    let clean = reconcile(&pending, paragraphs("clean", &["bbbbaaaaaaaaaa"])).unwrap();
    assert_eq!(clean.snapshot.units[0].id, old.snapshot.units[1].id);
    assert!(changes(&clean).iter().any(|change| matches!(
        change.resolution,
        Resolution::Recovered {
            kind: RecoveryKind::Merge,
            ..
        }
    )));
    assert_eq!(
        clean.snapshot.merge_successors[0].retired,
        *old.snapshot.units[0].id.as_ref().unwrap()
    );
}

#[test]
fn a_decision_survives_a_damaged_scan_between_clean_continuations() {
    let rows = [
        ("main.tex", Theorem, "The original theorem."),
        ("main.tex", Proof, "Its proof."),
    ];
    let mut old = initialize(scan("old", &rows)).unwrap();
    let decided = ProofRelation::Decided {
        theorem_id: old.snapshot.units[0].id.clone().unwrap(),
        decided_by: ProofDecisionAuthor::Human,
        rationale: "Reviewed before the syntax error.".into(),
    };
    old.snapshot.units[1].proof_of = Some(decided.clone());

    let mut broken = scan("broken", &rows);
    broken.units[0].damaged = true;
    broken.damaged_regions.push(broken.traversal[0].clone());
    let pending = reconcile(&old, broken).unwrap();
    assert_eq!(pending.snapshot.units[1].id, old.snapshot.units[1].id);
    assert!(matches!(
        pending.snapshot.units[1].proof_of,
        Some(ProofRelation::Unresolved { .. })
    ));

    let clean = reconcile(&pending, scan("clean", &rows)).unwrap();
    assert_eq!(clean.snapshot.units[0].id, old.snapshot.units[0].id);
    assert_eq!(clean.snapshot.units[1].proof_of, Some(decided));
    assert!(clean
        .history
        .last()
        .unwrap()
        .procedure
        .proof_notes
        .is_empty());
}

#[test]
fn procedure_validation_rejects_a_confirmed_id_in_reported_damage() {
    let old = initialize(paragraphs("old", &["clean unit"])).unwrap();
    let mut current = reconcile(&old, paragraphs("current", &["clean unit"])).unwrap();
    current
        .history
        .last_mut()
        .unwrap()
        .procedure
        .damaged_regions
        .push(current.snapshot.traversal[0].clone());
    assert!(current
        .validate()
        .unwrap_err()
        .contains("damaged target units must have unassigned identities"));
}
