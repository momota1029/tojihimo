use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use tojihimo::reconciliation::{
    initialize_tex, initialize_tex_with_options, reconcile_tex, reconcile_tex_with_options,
    ScannedProofRelation,
};
use tojihimo::tex::{
    scan_tex, scan_tex_with_options, DiagnosticKind, ProofHints, ScanOptions, ScanResult, Severity,
};
use tojihimo::{
    ByteRange, ContentHash, ProofRelation, RecoveryKind, Resolution, Snapshot, SourceMap,
    SourceSpan, UnitKind, FORMAT_VERSION,
};

struct Manuscript(PathBuf);

impl Manuscript {
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "tojihimo-tex-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let manuscript = Self(directory);
        for &(path, text) in files {
            let path = manuscript.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        manuscript
    }

    fn root(&self) -> PathBuf {
        self.0.join("main.tex")
    }

    fn result(&self) -> ScanResult {
        let result = scan_tex(self.root(), "scan");
        result.snapshot.validate().unwrap();
        result
    }

    fn scan(&self) -> Snapshot {
        let result = self.result();
        assert!(result.clean, "{:?}", result.diagnostics);
        assert!(result.damaged_regions.is_empty());
        result.snapshot
    }
}

impl Drop for Manuscript {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fragments(snapshot: &Snapshot, unit: usize) -> Vec<(&str, &str)> {
    snapshot.units[unit]
        .spans
        .iter()
        .map(|&index| {
            let span = &snapshot.traversal[index];
            let source = snapshot
                .sources
                .iter()
                .find(|source| source.path == span.source_path)
                .unwrap();
            let ByteRange { start, end } = span.range;
            (source.path.as_str(), &source.original_text[start..end])
        })
        .collect()
}

#[test]
fn traverses_nested_and_repeated_inputs_with_exact_utf8_ranges() {
    let root = concat!(
        "\\documentclass{article}\r\n\\begin{document}\r\n",
        "前\\input{parts/outer}後\r\n続き\r\n\r\n",
        "\\input{leaf}\r\n\r\n\\input leaf\r\n",
        "\\end{document}\r\nignored"
    );
    let files = [
        ("main.tex", root),
        ("parts/outer.tex", "中\\input{leaf.tex}間"),
        ("leaf.tex", "世界"),
    ];
    let manuscript = Manuscript::new(&files);
    let snapshot = manuscript.scan();

    assert_eq!(snapshot.sources.len(), 3);
    assert_eq!(snapshot.units.len(), 3);
    assert!(snapshot
        .units
        .iter()
        .all(|unit| unit.kind == UnitKind::Paragraph));
    let opening = [
        ("main.tex", "前"),
        ("parts/outer.tex", "中"),
        ("leaf.tex", "世界"),
        ("parts/outer.tex", "間"),
        ("main.tex", "後\r\n続き"),
    ];
    assert_eq!(fragments(&snapshot, 0), opening);
    assert_eq!(fragments(&snapshot, 1), [("leaf.tex", "世界")]);
    assert_eq!(fragments(&snapshot, 2), [("leaf.tex", "世界")]);
    assert_eq!(
        snapshot.units[0].content_hash,
        ContentHash::of_fragments(opening.map(|(_, fragment)| fragment))
    );

    let positions = [
        snapshot.units[0].spans[2],
        snapshot.units[1].spans[0],
        snapshot.units[2].spans[0],
    ];
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    for index in positions {
        assert_eq!(
            snapshot.traversal[index].range,
            ByteRange { start: 0, end: 6 }
        );
    }
    let start = root.find('前').unwrap();
    assert_eq!(
        snapshot.traversal[snapshot.units[0].spans[0]].range,
        ByteRange {
            start,
            end: start + '前'.len_utf8()
        }
    );
    assert_eq!(snapshot.sources[2].range_index.len(), 1);
    assert_eq!(
        snapshot.sources[2].ids_at(&ByteRange { start: 0, end: 6 }),
        Some([].as_slice())
    );
    for (path, text) in files {
        assert_eq!(fs::read(manuscript.0.join(path)).unwrap(), text.as_bytes());
    }
}

#[test]
fn repeated_input_ranges_can_belong_to_the_same_unit() {
    let manuscript = Manuscript::new(&[
        ("main.tex", r"\input{piece}\input{piece}"),
        ("piece.tex", "同じ"),
    ]);
    let snapshot = manuscript.scan();
    assert_eq!(snapshot.units.len(), 1);
    assert_eq!(
        fragments(&snapshot, 0),
        [("piece.tex", "同じ"), ("piece.tex", "同じ")],
    );
    assert_eq!(snapshot.units[0].spans, [0, 1]);
    assert_eq!(snapshot.traversal[0], snapshot.traversal[1]);
    assert_eq!(snapshot.sources[1].range_index.len(), 1);
}

#[test]
fn include_has_paragraph_boundaries_and_can_traverse_input() {
    let manuscript = Manuscript::new(&[
        ("main.tex", "Before\\include{parts/chapter}After"),
        ("parts/chapter.tex", "a\\input{leaf}c"),
        ("leaf.tex", "b"),
    ]);
    let snapshot = manuscript.scan();
    assert_eq!(snapshot.units.len(), 3);
    assert_eq!(fragments(&snapshot, 0), [("main.tex", "Before")]);
    assert_eq!(
        fragments(&snapshot, 1),
        [
            ("parts/chapter.tex", "a"),
            ("leaf.tex", "b"),
            ("parts/chapter.tex", "c")
        ]
    );
    assert_eq!(fragments(&snapshot, 2), [("main.tex", "After")]);
}

#[test]
fn adjacent_proof_has_its_own_unit_and_comment_trivia_is_allowed() {
    let theorem = r"\begin{lemma}\label{lem:one}Claim.\end{lemma}";
    let proof = r"\begin{proof}Argument.\end{proof}";
    let root = format!("{theorem} % TeX \\\\begin{{proof}} in a comment\r\n \t\r\n{proof}");
    let source = Manuscript::new(&[("main.tex", &root)]);
    let scan = source.result();
    assert!(scan.clean, "{:?}", scan.diagnostics);
    let snapshot = &scan.snapshot;
    assert_eq!(
        snapshot
            .units
            .iter()
            .map(|unit| unit.kind)
            .collect::<Vec<_>>(),
        [UnitKind::Theorem, UnitKind::Proof]
    );
    assert_eq!(fragments(snapshot, 0), [("main.tex", theorem)]);
    assert_eq!(fragments(snapshot, 1), [("main.tex", proof)]);
    assert_eq!(
        snapshot.units[0].theorem_labels().collect::<Vec<_>>(),
        ["lem:one"]
    );
    assert_eq!(
        snapshot.units[1].proof_hints(),
        Some(ProofHints {
            ref_keys: vec![],
            adjacent_theorem: Some(0)
        })
    );
    let notes = snapshot.proof_notes();
    assert_eq!(notes[1].adjacent, Some(0));
    assert_eq!(notes[1].nearby_candidates, [0]);
    assert_eq!(
        snapshot.units[1].proof_of,
        Some(ProofRelation::Unresolved {
            ref_keys: vec![],
            candidate_theorems: vec![0],
        })
    );
    let map = initialize_tex(scan).unwrap();
    let theorem_id = map.snapshot.units[0].id.clone().unwrap();
    assert_eq!(
        map.snapshot.units[1].proof_of,
        Some(ProofRelation::AdjacentImmediatelyAfter { theorem_id })
    );
    assert!(map.latest_procedure().unwrap().proof_notes.is_empty());

    let json = serde_json::to_string(&map).unwrap();
    assert!(json.contains(r#""basis":"adjacent""#));
    for json in [
        json.clone(),
        json.replace(
            r#""basis":"adjacent""#,
            r#""basis":"adjacent_immediately_after""#,
        ),
    ] {
        let restored: SourceMap = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, map);
        restored.validate().unwrap();
    }
}

#[test]
fn adjacency_crosses_input_boundaries_and_stops_at_the_first_proof() {
    let source = Manuscript::new(&[
        (
            "main.tex",
            r"\input{claim}\input{proof}\begin{proof}Second argument.\end{proof}",
        ),
        ("claim.tex", r"\begin{theorem}Claim.\end{theorem}"),
        ("proof.tex", r"\begin{proof}Argument.\end{proof}"),
    ]);
    let first = initialize_tex(source.result()).unwrap();
    let map = reconcile_tex(&first, scan_tex(source.root(), "again")).unwrap();
    assert_eq!(
        map.snapshot.units[1].proof_of,
        Some(ProofRelation::AdjacentImmediatelyAfter {
            theorem_id: map.snapshot.units[0].id.clone().unwrap(),
        })
    );
    let notes = &map.latest_procedure().unwrap().proof_notes;
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].unit, 2);
    assert_eq!(
        notes[0].kind,
        tojihimo::ProofNoteKind::ProofWithoutResolvedTheorem
    );
    assert_eq!(notes[0].adjacent, None);
    assert_eq!(notes[0].nearby_candidates, [0]);
}

#[test]
fn adjacency_requires_a_gap_of_whitespace_and_comments_only() {
    for gap in [r"\label{loose}", r"\iffalse opaque\fi", r"\include{empty}"] {
        let root = format!(
            r"\begin{{theorem}}Claim.\end{{theorem}}{gap}\begin{{proof}}Argument.\end{{proof}}"
        );
        let scan = Manuscript::new(&[("main.tex", &root), ("empty.tex", "")]).result();
        assert!(scan.clean, "{:?}", scan.diagnostics);
        let map = initialize_tex(scan).unwrap();
        assert_eq!(map.snapshot.units.len(), 2);
        assert!(
            matches!(
                map.snapshot.units[1].proof_of,
                Some(ProofRelation::Unresolved { .. })
            ),
            "{gap}"
        );
        assert_eq!(
            map.latest_procedure().unwrap().proof_notes[1].adjacent,
            None,
            "{gap}"
        );
    }
}

#[test]
fn damaged_theorem_or_proof_cannot_link_by_adjacency() {
    for (statement, argument, damaged) in
        [("Claim. }", "Argument.", 0), ("Claim.", "Argument. }", 1)]
    {
        let root = format!(
            r"\begin{{theorem}}{statement}\end{{theorem}}\begin{{proof}}{argument}\end{{proof}}"
        );
        let scan = Manuscript::new(&[("main.tex", &root)]).result();
        assert!(!scan.clean);
        let map = initialize_tex(scan).unwrap();
        assert!(map.snapshot.units[damaged].is_damaged());
        assert_eq!(
            map.snapshot.units[1].proof_of,
            Some(ProofRelation::Unresolved {
                ref_keys: vec![],
                candidate_theorems: vec![0],
            })
        );
    }
}

#[test]
fn missing_or_nonliteral_title_reference_prevents_adjacency_link() {
    for (title, ref_keys) in [
        (r"\ref{missing}", vec!["missing".into()]),
        (r"\ref{\key}", vec![]),
        (r"\ref{known} and \ref{\key}", vec!["known".into()]),
        (r"\ref{\key} and \ref{known}", vec!["known".into()]),
    ] {
        let root = format!(
            r"\begin{{theorem}}\label{{known}}Claim.\end{{theorem}}\begin{{proof}}[{title}]Argument.\end{{proof}}"
        );
        let map = initialize_tex(Manuscript::new(&[("main.tex", &root)]).result()).unwrap();
        assert_eq!(
            map.snapshot.units[1].proof_of,
            Some(ProofRelation::Unresolved {
                ref_keys,
                candidate_theorems: vec![0],
            }),
            "{title}"
        );
    }
}

#[test]
fn distant_proof_keeps_ordered_title_references_only() {
    let root = concat!(
        "\\newtheorem{claim}{Claim}[section]\n\\begin{document}\n",
        "\\begin{claim}\\label{thm:x}A claim.\\label{thm:alias}\\end{claim}\n",
        "\\appendix\\section*{Proofs [and details]}\n",
        "\\begin{proof}[Proof of Theorem~\\ref{thm:x}; see {\\cref{thm:y, thm:alias, thm:z}}]\n",
        "See \\ref{ignored:body}.\\end{proof}\n",
        "\\end{document}\n"
    );
    let result = Manuscript::new(&[("main.tex", root)]).result();
    assert!(result.clean, "{:?}", result.diagnostics);
    let snapshot = &result.snapshot;
    assert_eq!(snapshot.units.len(), 3);
    assert_eq!(
        snapshot.units[0].theorem_labels().collect::<Vec<_>>(),
        ["thm:x", "thm:alias"]
    );
    let proof = &snapshot.units[2];
    assert_eq!(proof.kind, UnitKind::Proof);
    assert_eq!(
        proof.proof_hints(),
        Some(ProofHints {
            ref_keys: ["thm:x", "thm:y", "thm:alias", "thm:z"]
                .map(String::from)
                .to_vec(),
            adjacent_theorem: None,
        })
    );
    assert_eq!(
        result.proof_relations()[2],
        Some(ScannedProofRelation::Reference {
            label: "thm:x".into(),
            theorem: 0,
        })
    );
    let notes = snapshot.proof_notes();
    assert_eq!(notes[1].ref_keys, ["thm:alias", "thm:x", "thm:y", "thm:z"]);
    assert_eq!(notes[1].adjacent, None);
    assert_eq!(notes[1].recorded_candidates, [0]);

    let restored: Snapshot =
        serde_json::from_str(&serde_json::to_string(snapshot).unwrap()).unwrap();
    assert_eq!(&restored, snapshot);

    let map = initialize_tex(result).unwrap();
    assert_eq!(
        map.snapshot.units[2].proof_of,
        Some(ProofRelation::Reference {
            label: "thm:x".into(),
            theorem_id: map.snapshot.units[0].id.clone().unwrap(),
        })
    );
    assert!(map.snapshot.proof_notes().is_empty());
}

#[test]
fn proof_in_another_input_file_and_theorem_spanning_files() {
    let root = r"\begin{theorem}主張。\input{statement}% gap
\section{Proofs}\input{proofs}";
    let result = Manuscript::new(&[
        ("main.tex", root),
        ("statement.tex", r"\label{thm:cross}More.\end{theorem}"),
        (
            "proofs.tex",
            r"\begin{proof}[For \ref{thm:cross}]証明。\input{proof-end}",
        ),
        ("proof-end.tex", r"Done.\end{proof}"),
    ])
    .result();
    assert!(result.clean, "{:?}", result.diagnostics);
    let snapshot = &result.snapshot;

    assert_eq!(snapshot.units.len(), 3);
    assert_eq!(
        fragments(snapshot, 0),
        [
            ("main.tex", r"\begin{theorem}主張。"),
            ("statement.tex", r"\label{thm:cross}More.\end{theorem}"),
        ]
    );
    assert_eq!(
        fragments(snapshot, 2),
        [
            ("proofs.tex", r"\begin{proof}[For \ref{thm:cross}]証明。"),
            ("proof-end.tex", r"Done.\end{proof}"),
        ]
    );
    assert_eq!(
        snapshot.units[0].theorem_labels().collect::<Vec<_>>(),
        ["thm:cross"]
    );
    assert_eq!(
        snapshot.units[2].proof_hints(),
        Some(ProofHints {
            ref_keys: vec!["thm:cross".into()],
            adjacent_theorem: None
        })
    );
    let map = initialize_tex(result).unwrap();
    assert_eq!(
        map.snapshot.units[2].proof_of,
        Some(ProofRelation::Reference {
            label: "thm:cross".into(),
            theorem_id: map.snapshot.units[0].id.clone().unwrap(),
        })
    );
}

#[test]
fn proof_without_a_hint_stays_unlinked() {
    let root = r"\begin{theorem}Claim.\end{theorem}
An intervening paragraph.
\begin{proof}There is no title.\end{proof}";
    let map = initialize_tex(Manuscript::new(&[("main.tex", root)]).result()).unwrap();
    let snapshot = &map.snapshot;
    assert_eq!(snapshot.units.len(), 3);
    assert_eq!(snapshot.units[2].kind, UnitKind::Proof);
    assert_eq!(
        snapshot.units[2].proof_hints(),
        Some(ProofHints {
            ref_keys: vec![],
            adjacent_theorem: None
        })
    );
    let notes = snapshot.proof_notes();
    assert_eq!(notes[1].adjacent, None);
    assert_eq!(notes[1].nearby_candidates, [0]);
    assert!(notes[1].recorded_candidates.is_empty());
}

#[test]
fn unique_reference_takes_precedence_over_adjacency() {
    let result = Manuscript::new(&[(
        "main.tex",
        concat!(
            "\\begin{theorem}\\label{thm:first}One.\\end{theorem}\n",
            "\\begin{theorem}\\label{thm:second}Two.\\end{theorem}\n",
            "\\begin{proof}[Proof of \\ref{thm:first}]Argument.\\end{proof}\n",
        ),
    )])
    .result();
    let map = initialize_tex(result).unwrap();
    assert_eq!(
        map.snapshot.units[2].proof_hints(),
        Some(ProofHints {
            ref_keys: vec!["thm:first".into()],
            adjacent_theorem: Some(1)
        })
    );
    assert_eq!(
        map.snapshot.units[2].proof_of,
        Some(ProofRelation::Reference {
            label: "thm:first".into(),
            theorem_id: map.snapshot.units[0].id.clone().unwrap(),
        })
    );
    let notes = &map.latest_procedure().unwrap().proof_notes;
    assert_eq!(notes.len(), 2);
    assert_eq!(
        notes[0].kind,
        tojihimo::ProofNoteKind::TheoremWithoutLinkedProof
    );
    assert_eq!(notes[0].unit, 1);
    let conflict = &notes[1];
    assert_eq!(conflict.kind, tojihimo::ProofNoteKind::Conflict);
    assert_eq!(conflict.unit, 2);
    assert_eq!(conflict.ref_keys, ["thm:first"]);
    assert_eq!(conflict.adjacent, Some(1));
    assert_eq!(conflict.recorded_candidates, [0]);
    let json = serde_json::to_value(&map).unwrap();
    assert_eq!(
        json["history"][0]["procedure"]["proof_notes"][1]["kind"],
        "conflict"
    );
    assert_eq!(serde_json::from_value::<SourceMap>(json).unwrap(), map);
}

#[test]
fn reference_to_nested_theorem_conflicts_with_its_adjacent_container() {
    let root = concat!(
        "\\begin{theorem}Outer claim.\\begin{lemma}\\label{inner}Inner claim.\\end{lemma}\\end{theorem}\n",
        "\\begin{proof}[For \\ref{inner}]Argument.\\end{proof}\n",
    );
    let map = initialize_tex(Manuscript::new(&[("main.tex", root)]).result()).unwrap();
    assert_eq!(
        map.snapshot.units[1].proof_of,
        Some(ProofRelation::NestedReference {
            label: "inner".into(),
            unit_id: map.snapshot.units[0].id.clone().unwrap(),
            block_path: vec![0],
        })
    );
    let notes = &map.latest_procedure().unwrap().proof_notes;
    assert_eq!(notes.len(), 2);
    assert_eq!(notes[1].kind, tojihimo::ProofNoteKind::Conflict);
    assert_eq!(notes[1].adjacent, Some(0));
    assert_eq!(notes[1].recorded_candidates, [0]);
}

#[test]
fn conflicting_explicit_references_preserve_forward_and_backward_candidates() {
    let result = Manuscript::new(&[(
        "main.tex",
        concat!(
            "\\begin{theorem}\\label{thm:first}One.\\end{theorem}\n",
            "\\begin{lemma}Adjacent.\\end{lemma}\n",
            "\\begin{proof}[For \\cref{thm:last,thm:first}]Argument.\\end{proof}\n",
            "\\begin{theorem}\\label{thm:last}Last.\\end{theorem}\n",
        ),
    )])
    .result();
    assert!(result.clean, "{:?}", result.diagnostics);
    let map = initialize_tex(result).unwrap();
    assert_eq!(
        map.snapshot.units[2].proof_of,
        Some(ProofRelation::Unresolved {
            ref_keys: vec!["thm:last".into(), "thm:first".into()],
            candidate_theorems: vec![0, 1, 3],
        })
    );
    let notes = &map.history.last().unwrap().procedure.proof_notes;
    assert_eq!(notes[2].unit, 2);
    assert_eq!(notes[2].adjacent, Some(1));
    assert_eq!(notes[2].nearby_candidates, [1, 3]);
    assert_eq!(notes[2].recorded_candidates, [0, 1, 3]);
}

#[test]
fn repeated_input_cannot_resolve_a_reference_to_a_duplicated_label() {
    let theorem = r"\begin{theorem}\label{thm:repeat}Repeated.\end{theorem}";
    let proof = r"\begin{proof}[For \ref{thm:repeat}]Argument.\end{proof}";
    let original = format!("\\input{{claim}}\n{proof}");
    let original = Manuscript::new(&[("main.tex", &original), ("claim.tex", theorem)]);
    let previous = initialize_tex(original.result()).unwrap();
    assert!(matches!(
        previous.snapshot.units[1].proof_of,
        Some(ProofRelation::Reference { .. })
    ));

    let expanded = format!("\\input{{claim}}\n\\input{{claim}}\n\\section{{Proofs}}\n{proof}");
    let expanded = Manuscript::new(&[("main.tex", &expanded), ("claim.tex", theorem)]);
    let result = scan_tex(expanded.root(), "repeated");
    assert!(result.clean, "{:?}", result.diagnostics);
    assert_eq!(
        fragments(&result.snapshot, 0),
        fragments(&result.snapshot, 1)
    );
    let map = reconcile_tex(&previous, result).unwrap();
    for theorem in &map.snapshot.units[..2] {
        assert_eq!(theorem.theorem_labels().collect::<Vec<_>>(), ["thm:repeat"]);
    }
    assert_eq!(
        map.snapshot.units[3].proof_of,
        Some(ProofRelation::Unresolved {
            ref_keys: vec!["thm:repeat".into()],
            candidate_theorems: vec![0, 1],
        })
    );
    let notes = &map.history.last().unwrap().procedure.proof_notes;
    assert_eq!(notes[2].adjacent, None);
    assert_eq!(notes[2].nearby_candidates, [1]);
    assert_eq!(notes[2].recorded_candidates, [0, 1]);
}

#[test]
fn repeating_a_label_fragment_inside_one_theorem_is_also_ambiguous() {
    let result = Manuscript::new(&[
        (
            "main.tex",
            concat!(
                "\\begin{theorem}\\input{key}\\input{key}Statement.\\end{theorem}\n",
                "\\begin{proof}[For \\ref{thm:duplicate}]Argument.\\end{proof}\n",
            ),
        ),
        ("key.tex", r"\label{thm:duplicate}"),
    ])
    .result();
    assert!(result.clean, "{:?}", result.diagnostics);
    assert_eq!(
        result.snapshot.units[0]
            .theorem_labels()
            .collect::<Vec<_>>(),
        ["thm:duplicate", "thm:duplicate"]
    );
    assert_eq!(
        result.proof_relations()[1],
        Some(ScannedProofRelation::Unresolved {
            ref_keys: vec!["thm:duplicate".into()],
            candidate_theorems: vec![0],
        })
    );
}

#[test]
fn escaped_symbols_comments_and_nested_math_keep_paragraph_structure() {
    let root = concat!(
        "Before \\% \\{ \\$ % \\input{absent}\r",
        "% a comment-only line\r",
        "\\[\\begin{aligned} x &= y \\\\ z &= w \\end{aligned}\\]\r",
        "After $x$$y$ and $$x+y$$.\r \t\rNext."
    );
    let snapshot = Manuscript::new(&[("main.tex", root)]).scan();
    assert_eq!(snapshot.units.len(), 2);
    assert_eq!(
        fragments(&snapshot, 0),
        [("main.tex", root.split("\r \t\r").next().unwrap())]
    );
    assert_eq!(fragments(&snapshot, 1), [("main.tex", "Next.")]);
}

#[test]
fn structural_errors_and_input_warnings_have_byte_locations() {
    let cases = [
        (
            r"前 \begin{proof}[Unfinished",
            DiagnosticKind::Incomplete,
            Severity::Error,
            "[",
        ),
        (
            r"前 \begin{theorem}Text\end{lemma}",
            DiagnosticKind::Incomplete,
            Severity::Error,
            r"\end",
        ),
        (
            r"前 {unclosed",
            DiagnosticKind::Incomplete,
            Severity::Error,
            "{",
        ),
        (
            r"前 $unclosed",
            DiagnosticKind::Incomplete,
            Severity::Error,
            "$",
        ),
        (
            r"前 \input",
            DiagnosticKind::Incomplete,
            Severity::Error,
            r"\input",
        ),
        (
            r"\documentclass{article}No document yet.",
            DiagnosticKind::Incomplete,
            Severity::Error,
            r"\documentclass",
        ),
        (
            r"\begin{document}Not closed.",
            DiagnosticKind::Incomplete,
            Severity::Error,
            r"\begin",
        ),
        (
            r"前 \input{missing}",
            DiagnosticKind::Io,
            Severity::Error,
            r"\input",
        ),
        (
            r"前 \input{\jobname}",
            DiagnosticKind::Unsupported,
            Severity::Warning,
            r"\jobname",
        ),
        (
            r"前 \input{../main}",
            DiagnosticKind::InvalidInput,
            Severity::Error,
            r"\input",
        ),
    ];
    for (root, kind, severity, location) in cases {
        let manuscript = Manuscript::new(&[("main.tex", root)]);
        let result = manuscript.result();
        assert!(!result.clean);
        let error = &result.diagnostics[0];
        assert_eq!(error.kind, kind, "{root}: {error}");
        assert_eq!(error.severity, severity);
        assert_eq!(error.path, manuscript.root().canonicalize().unwrap());
        assert_eq!(&root[error.range.start..error.range.end], location);
        assert_eq!(fs::read_to_string(manuscript.root()).unwrap(), root);
    }
}

#[test]
fn detects_cycles_at_the_input_call_site_including_at_eof() {
    let manuscript = Manuscript::new(&[("main.tex", r"\input loop"), ("loop.tex", r"\input main")]);
    let result = manuscript.result();
    assert!(!result.clean);
    let error = &result.diagnostics[0];
    assert_eq!(error.kind, DiagnosticKind::InputCycle);
    assert_eq!(error.path.file_name(), Path::new("loop.tex").file_name());
    assert_eq!(error.range, ByteRange { start: 0, end: 6 });
}

#[test]
fn rejects_invalid_utf8_in_an_input() {
    let manuscript = Manuscript::new(&[("main.tex", r"\input{invalid}")]);
    fs::write(manuscript.0.join("invalid.tex"), [0xff]).unwrap();
    let result = manuscript.result();
    assert!(!result.clean);
    let error = &result.diagnostics[0];
    assert_eq!(error.kind, DiagnosticKind::InvalidUtf8);
    assert!(error.message.contains("invalid.tex"));
}

#[cfg(unix)]
#[test]
fn refuses_an_input_symlink_that_leaves_the_root_directory() {
    let manuscript = Manuscript::new(&[("main.tex", r"\input{outside}")]);
    let outside = Manuscript::new(&[("main.tex", "Outside.")]);
    std::os::unix::fs::symlink(outside.root(), manuscript.0.join("outside.tex")).unwrap();
    let result = manuscript.result();
    assert!(!result.clean);
    let error = &result.diagnostics[0];
    assert_eq!(error.kind, DiagnosticKind::InvalidInput);
}

fn damage_text(result: &ScanResult, unit: usize) -> Vec<&str> {
    result.snapshot.units[unit]
        .damage()
        .expect("damaged unit")
        .region_indices
        .iter()
        .flat_map(|&index| &result.damaged_regions[index].fragments)
        .map(|span| {
            let source = result
                .snapshot
                .sources
                .iter()
                .find(|source| source.path == span.source_path)
                .unwrap();
            &source.original_text[span.range.start..span.range.end]
        })
        .collect()
}

#[test]
fn recovers_an_unclosed_theorem_at_the_next_section() {
    let opening = r"\begin{theorem}\label{thm:broken}Incomplete.";
    let root = format!("Before.\n\n{opening}\n\n\\section{{Next}}\nAfter.");
    let result = Manuscript::new(&[("main.tex", &root)]).result();
    let snapshot = &result.snapshot;

    assert!(!result.clean);
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(snapshot.units.len(), 4);
    assert_eq!(fragments(snapshot, 0), [("main.tex", "Before.")]);
    assert_eq!(snapshot.units[1].kind, UnitKind::Theorem);
    assert_eq!(
        snapshot.units[1].theorem_labels().collect::<Vec<_>>(),
        ["thm:broken"]
    );
    assert_eq!(damage_text(&result, 1), [format!("{opening}\n\n")]);
    assert_eq!(fragments(snapshot, 2), [("main.tex", r"\section{Next}")]);
    assert_eq!(fragments(snapshot, 3), [("main.tex", "After.")]);
    assert!(!snapshot.units[0].is_damaged());
    assert!(!snapshot.units[2].is_damaged());
    assert!(!snapshot.units[3].is_damaged());
}

#[test]
fn recovers_an_unclosed_theorem_at_a_new_theorem_and_the_document_end() {
    let root = concat!(
        "\\begin{document}\nBefore.\n\n",
        "\\begin{theorem}First.\n",
        "\\begin{lemma}Valid.\\end{lemma}\n",
        "\\begin{theorem}Last.\n",
        "\\end{document}\n"
    );
    let result = Manuscript::new(&[("main.tex", root)]).result();
    let units = &result.snapshot.units;
    assert_eq!(result.diagnostics.len(), 2);
    assert_eq!(units.len(), 4);
    assert!(!units[0].is_damaged());
    assert_eq!(damage_text(&result, 1), ["\\begin{theorem}First.\n"]);
    assert_eq!(
        fragments(&result.snapshot, 2),
        [("main.tex", r"\begin{lemma}Valid.\end{lemma}")]
    );
    assert!(!units[2].is_damaged());
    assert_eq!(damage_text(&result, 3), ["\\begin{theorem}Last.\n"]);
}

#[test]
fn stray_end_of_unknown_environment_is_opaque_and_local() {
    let proof = r"\begin{proof}Argument.\end{proof}";
    let root = format!("Before.\n\n\\end{{unknown}}\n\n{proof}");
    let result = Manuscript::new(&[("main.tex", &root)]).result();
    let snapshot = &result.snapshot;
    assert!(result.clean);
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(result.diagnostics[0].severity, Severity::Info);
    assert!(result.damaged_regions.is_empty());
    let range = &result.diagnostics[0].range;
    assert_eq!(&root[range.start..range.end], r"\end");
    assert_eq!(snapshot.units.len(), 2);
    assert_eq!(fragments(snapshot, 1), [("main.tex", proof)]);
    assert!(snapshot.units.iter().all(|unit| !unit.is_damaged()));
}

#[test]
fn unbalanced_braces_damage_only_the_current_paragraph() {
    let root = "前。\r\n\r\nDamaged {未完成。\r\n\r\n後。";
    let result = Manuscript::new(&[("main.tex", root)]).result();
    let snapshot = &result.snapshot;
    assert!(!result.clean);
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(snapshot.units.len(), 3);
    assert_eq!(fragments(snapshot, 0), [("main.tex", "前。")]);
    assert_eq!(fragments(snapshot, 1), [("main.tex", "Damaged {未完成。")]);
    assert_eq!(damage_text(&result, 1), ["{未完成。\r\n"]);
    assert_eq!(fragments(snapshot, 2), [("main.tex", "後。")]);
    assert!(!snapshot.units[0].is_damaged());
    assert!(!snapshot.units[2].is_damaged());

    let balanced = Manuscript::new(&[("main.tex", "One {group\n\ncontinues} here.")]).scan();
    assert_eq!(balanced.units.len(), 1);
}

#[test]
fn missing_input_is_skipped_and_other_inputs_are_still_visited() {
    let root = "Before.\n\nStart \\input{missing} end.\n\n\\input{present}";
    let result = Manuscript::new(&[("main.tex", root), ("present.tex", "After.")]).result();
    let snapshot = &result.snapshot;
    assert!(!result.clean);
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(result.diagnostics[0].kind, DiagnosticKind::Io);
    assert_eq!(snapshot.units.len(), 3);
    assert_eq!(fragments(snapshot, 0), [("main.tex", "Before.")]);
    assert_eq!(damage_text(&result, 1), [r"\input{missing}"]);
    assert_eq!(fragments(snapshot, 2), [("present.tex", "After.")]);
    assert!(!snapshot.units[0].is_damaged());
    assert!(!snapshot.units[2].is_damaged());
    assert_eq!(result.damaged_regions[0].diagnostic, 0);

    let restored: ScanResult =
        serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
    assert_eq!(restored, result);
}

#[test]
fn opaque_conditional_does_not_visit_either_branch() {
    let root = concat!(
        "Before.\n\n",
        "\\iffalse\\input{missing}\\else\\input{also-missing}\\fi\n\n",
        "After."
    );
    let result = Manuscript::new(&[("main.tex", root)]).result();
    assert!(result.clean);
    assert!(result.damaged_regions.is_empty());
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(result.diagnostics[0].kind, DiagnosticKind::Unsupported);
    assert_eq!(result.diagnostics[0].severity, Severity::Info);
    assert_eq!(result.snapshot.sources.len(), 1);
    assert_eq!(result.snapshot.units.len(), 2);
    assert!(result.snapshot.units.iter().all(|unit| !unit.is_damaged()));
}

#[test]
fn unterminated_conditional_damages_expanded_input_through_eof() {
    let root = "Before.\n\n\\input{part}\n\nAfter.";
    let part = "\\iffalse\\iftrue\\fi\r\n% \\fi\r\n\\verb|\\fi|";
    let manuscript = Manuscript::new(&[("main.tex", root), ("part.tex", part)]);
    let result = manuscript.result();
    assert!(!result.clean);
    let [diagnostic] = result.diagnostics.as_slice() else {
        panic!("{:?}", result.diagnostics);
    };
    assert_eq!(diagnostic.severity, Severity::Warning);
    assert_eq!(diagnostic.kind, DiagnosticKind::Incomplete);
    assert_eq!(diagnostic.path, manuscript.0.join("part.tex"));
    assert_eq!(diagnostic.range, ByteRange { start: 0, end: 8 });

    let [region] = result.damaged_regions.as_slice() else {
        panic!("{:?}", result.damaged_regions);
    };
    assert_eq!(region.diagnostic, 0);
    assert_eq!(
        region.fragments,
        [
            SourceSpan {
                source_path: "part.tex".into(),
                range: ByteRange {
                    start: 0,
                    end: part.len(),
                },
            },
            SourceSpan {
                source_path: "main.tex".into(),
                range: ByteRange {
                    start: root.len() - "\n\nAfter.".len(),
                    end: root.len(),
                },
            },
        ]
    );
    assert_eq!(result.snapshot.units.len(), 1);
    assert!(!result.snapshot.units[0].is_damaged());
    assert_eq!(fragments(&result.snapshot, 0), [("main.tex", "Before.")]);
}

#[test]
fn unreadable_root_returns_an_empty_result_with_a_diagnostic() {
    let result = Manuscript::new(&[]).result();
    assert!(!result.clean);
    assert!(result.snapshot.units.is_empty());
    assert_eq!(result.diagnostics[0].kind, DiagnosticKind::Io);
    assert_eq!(result.diagnostics[0].range, ByteRange { start: 0, end: 0 });
}

#[test]
fn damage_is_attached_to_the_affected_input_occurrence() {
    let root = concat!(
        "\\begin{theorem}\\input{piece}\n\n",
        "\\appendix\\section{Next}\n\\input{piece}"
    );
    let result = Manuscript::new(&[("main.tex", root), ("piece.tex", "Same.")]).result();
    let units = &result.snapshot.units;
    assert_eq!(units.len(), 3);
    assert_eq!(units[0].kind, UnitKind::Theorem);
    assert!(units[0].is_damaged());
    assert_eq!(
        damage_text(&result, 0),
        [r"\begin{theorem}", "Same.", "\n\n"]
    );
    assert_eq!(fragments(&result.snapshot, 2), [("piece.tex", "Same.")]);
    assert!(!units[1].is_damaged());
    assert!(!units[2].is_damaged());
}

#[test]
fn unclosed_proof_title_does_not_consume_the_next_environment() {
    let root = concat!(
        "\\begin{proof}[Unfinished",
        "\\end{proof}\n",
        "\\begin{theorem}Valid.\\end{theorem}"
    );
    let result = Manuscript::new(&[("main.tex", root)]).result();
    let units = &result.snapshot.units;
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(units.len(), 2);
    assert_eq!(units[0].kind, UnitKind::Proof);
    assert_eq!(damage_text(&result, 0), [r"\begin{proof}[Unfinished"]);
    assert_eq!(units[1].kind, UnitKind::Theorem);
    assert!(!units[1].is_damaged());
}

#[test]
fn pending_tex_damage_distinguishes_repeated_input_and_restores_the_theorem() {
    let root = concat!(
        "\\begin{theorem}\\label{thm:result}\\input{piece}\\end{theorem}\n\n",
        "\\section{Next}\n\\input{piece}\n\n",
        "\\begin{proof}[Proof of \\ref{thm:result}]The claim follows.\\end{proof}\n",
    );
    let manuscript = Manuscript::new(&[("main.tex", root), ("piece.tex", "主張。")]);
    let scan = scan_tex(manuscript.root(), "before");
    let traversal = scan.snapshot.traversal.clone();
    let initial = initialize_tex(scan).unwrap();
    let original = &initial.snapshot.units;
    let theorem = original[0].id.clone().unwrap();
    let paragraph = original[2].id.clone().unwrap();
    let proof = original[3].id.clone().unwrap();
    assert_eq!(initial.format_version, FORMAT_VERSION);
    assert_eq!(initial.snapshot.traversal, traversal);
    assert_eq!(
        fragments(&initial.snapshot, 0),
        [
            ("main.tex", r"\begin{theorem}\label{thm:result}"),
            ("piece.tex", "主張。"),
            ("main.tex", r"\end{theorem}"),
        ]
    );
    assert_ne!(original[0].spans[1], original[2].spans[0]);
    assert_eq!(
        traversal[original[0].spans[1]],
        traversal[original[2].spans[0]]
    );
    assert_eq!(
        initial.snapshot.sources[1].ids_at(&traversal[original[0].spans[1]].range),
        Some([theorem.clone(), paragraph.clone()].as_slice())
    );

    fs::write(manuscript.root(), root.replace(r"\end{theorem}", "")).unwrap();
    let scan = scan_tex(manuscript.root(), "broken");
    assert!(!scan.clean);
    assert!(scan.snapshot.units[0].is_damaged());
    assert!(!scan.snapshot.units[2].is_damaged());
    let damaged = reconcile_tex(&initial, scan.clone()).unwrap();
    let procedure = &damaged.history.last().unwrap().procedure;
    let metadata = procedure.tex_scan.as_ref().unwrap();
    assert_eq!(metadata.diagnostics, scan.diagnostics);
    assert_eq!(metadata.damaged_regions, scan.damaged_regions);
    assert_eq!(
        damaged.snapshot.units[0].damage(),
        scan.snapshot.units[0].damage()
    );
    assert_eq!(damaged.snapshot.units[2].id.as_ref(), Some(&paragraph));
    assert_eq!(damaged.snapshot.units[3].id.as_ref(), Some(&proof));
    assert!(damaged.snapshot.units[0].id.is_none());
    assert!(damaged.snapshot.unit_by_id(&theorem).is_none());
    assert!(procedure.changes.iter().any(|change| matches!(
        &change.resolution,
        Resolution::PendingDamage { stale, .. }
            if stale.len() == 1 && stale[0].id == theorem && stale[0].version == "before"
    )));
    assert_eq!(
        damaged.snapshot.units[3].proof_of,
        Some(ProofRelation::Unresolved {
            ref_keys: vec!["thm:result".into()],
            candidate_theorems: vec![0],
        })
    );

    let saved: SourceMap = serde_json::from_str(&serde_json::to_string(&damaged).unwrap()).unwrap();
    assert_eq!(damaged, saved);
    fs::write(manuscript.root(), root).unwrap();
    let repaired = reconcile_tex(&saved, scan_tex(manuscript.root(), "repaired")).unwrap();
    let procedure = &repaired.history.last().unwrap().procedure;
    assert!(procedure.tex_scan.as_ref().unwrap().is_clean());
    assert!(repaired
        .snapshot
        .units
        .iter()
        .all(|unit| !unit.is_damaged()));
    assert_eq!(repaired.snapshot.units[0].id.as_ref(), Some(&theorem));
    assert_eq!(repaired.snapshot.units[2].id.as_ref(), Some(&paragraph));
    assert_eq!(repaired.snapshot.units[3].id.as_ref(), Some(&proof));
    assert!(procedure.changes.iter().any(|change| matches!(
        &change.resolution,
        Resolution::Recovered { kind: RecoveryKind::Restore, stale }
            if stale.len() == 1 && stale[0].id == theorem && change.after == [0]
    )));
    assert_eq!(
        repaired.snapshot.units[3].proof_of,
        Some(ProofRelation::Reference {
            label: "thm:result".into(),
            theorem_id: theorem,
        })
    );
}

#[test]
fn unreadable_tex_files_keep_unobserved_ids_pending_until_they_return() {
    let root = "The root paragraph.\n\n\\include{chapter}\n";
    let chapter = "A statement supplied by another file.";
    let manuscript = Manuscript::new(&[("main.tex", root), ("chapter.tex", chapter)]);
    let initial = initialize_tex(manuscript.result()).unwrap();
    let root_id = initial.snapshot.units[0].id.clone().unwrap();
    let chapter_id = initial.snapshot.units[1].id.clone().unwrap();

    fs::remove_file(manuscript.0.join("chapter.tex")).unwrap();
    let missing = reconcile_tex(&initial, scan_tex(manuscript.root(), "missing-input")).unwrap();
    assert_eq!(missing.snapshot.units.len(), 1);
    assert_eq!(missing.snapshot.units[0].id.as_ref(), Some(&root_id));
    let procedure = &missing.history.last().unwrap().procedure;
    assert!(procedure.changes.iter().any(|change| matches!(
        &change.resolution,
        Resolution::PendingDamage { stale, .. } if stale.len() == 1 && stale[0].id == chapter_id
    )));

    fs::remove_file(manuscript.root()).unwrap();
    let unreadable =
        reconcile_tex(&missing, scan_tex(manuscript.root(), "unreadable-root")).unwrap();
    let procedure = &unreadable.history.last().unwrap().procedure;
    assert!(unreadable.snapshot.units.is_empty());
    assert!(procedure.damaged_regions.is_empty());
    assert_eq!(
        procedure.tex_scan.as_ref().unwrap().diagnostics[0].kind,
        DiagnosticKind::Io
    );
    for id in [&root_id, &chapter_id] {
        assert!(procedure.changes.iter().any(|change| matches!(
            &change.resolution,
            Resolution::PendingDamage { stale, .. } if stale.iter().any(|record| &record.id == id)
        )));
    }

    fs::write(manuscript.root(), root).unwrap();
    fs::write(manuscript.0.join("chapter.tex"), chapter).unwrap();
    let repaired = reconcile_tex(&unreadable, scan_tex(manuscript.root(), "readable")).unwrap();
    assert_eq!(repaired.snapshot.units[0].id.as_ref(), Some(&root_id));
    assert_eq!(repaired.snapshot.units[1].id.as_ref(), Some(&chapter_id));
}

#[test]
fn unknown_environment_and_commands_preserve_paragraph_bytes() {
    let first = concat!(
        "Before \\begin{packagewidget}[key=value]\n\n",
        "A typesetting detail with { and $.\\end{packagewidget} after \\packagemacro{more}."
    );
    let root = format!("{first}\n\nNext.");
    let result = Manuscript::new(&[("main.tex", &root)]).result();
    assert!(result.clean);
    assert!(result.damaged_regions.is_empty());
    assert_eq!(result.diagnostics.len(), 2);
    assert!(result
        .diagnostics
        .iter()
        .all(|d| d.severity == Severity::Info));
    assert_eq!(result.snapshot.units.len(), 2);
    assert!(!result.snapshot.units[0].is_damaged());
    assert_eq!(fragments(&result.snapshot, 0), [("main.tex", first)]);
    assert_eq!(fragments(&result.snapshot, 1), [("main.tex", "Next.")]);
}

#[test]
fn iff_and_undeclared_if_commands_do_not_hide_text() {
    let first = r"$P\iff Q$ and \(\iff\). A macro \ifcustom{here} still allows \input{tail}";
    let root = format!("{first}\n\nNext.");
    let result = Manuscript::new(&[("main.tex", &root), ("tail.tex", "the rest.")]).result();
    assert!(result.clean);
    assert_eq!(result.diagnostics.len(), 1);
    assert_eq!(result.diagnostics[0].severity, Severity::Info);
    assert_eq!(
        &root[result.diagnostics[0].range.start..result.diagnostics[0].range.end],
        r"\ifcustom"
    );
    assert_eq!(result.snapshot.units.len(), 2);
    assert_eq!(
        fragments(&result.snapshot, 0),
        [
            ("main.tex", first.strip_suffix(r"\input{tail}").unwrap()),
            ("tail.tex", "the rest.")
        ]
    );
    assert_eq!(fragments(&result.snapshot, 1), [("main.tex", "Next.")]);
}

#[test]
fn declared_and_primitive_conditionals_skip_nested_branches() {
    let first = concat!(
        "Before \\newif\\ifdraft \\ifdraft \\ifmmode $P\\iff Q$\\fi ",
        "\\input{missing}\\else \\input{also-missing}\\fi after."
    );
    let root = format!("{first}\n\nNext.");
    let result = Manuscript::new(&[("main.tex", &root)]).result();
    assert!(result.clean);
    assert!(result.damaged_regions.is_empty());
    assert_eq!(result.diagnostics.len(), 2);
    assert!(result
        .diagnostics
        .iter()
        .all(|d| d.severity == Severity::Info));
    assert_eq!(result.snapshot.units.len(), 2);
    assert_eq!(fragments(&result.snapshot, 0), [("main.tex", first)]);
}

#[test]
fn definitions_are_opaque_and_nonliteral_input_only_warns() {
    let first = concat!(
        "Before \\def\\demo#1{\\input{missing}\n\n\\end{document}} ",
        "\\let\\demo=\\input \\newcommand{\\another}{\\input{missing}\n\n#a} after."
    );
    let second = r"Start \input{\jobname} end.";
    let root = format!("\\documentclass{{article}}\n\\makeatletter\\makeatother\n\\begin{{document}}\n{first}\n\n{second}\n\\end{{document}}");
    let result = Manuscript::new(&[("main.tex", &root)]).result();
    assert!(!result.clean);
    assert!(result.damaged_regions.is_empty());
    assert_eq!(
        result
            .diagnostics
            .iter()
            .map(|d| d.severity)
            .collect::<Vec<_>>(),
        [
            Severity::Info,
            Severity::Info,
            Severity::Info,
            Severity::Info,
            Severity::Info,
            Severity::Warning
        ]
    );
    assert_eq!(result.snapshot.units.len(), 2);
    assert!(result.snapshot.units.iter().all(|unit| !unit.is_damaged()));
    assert_eq!(fragments(&result.snapshot, 0), [("main.tex", first)]);
    assert_eq!(fragments(&result.snapshot, 1), [("main.tex", second)]);
}

#[test]
fn preamble_catcode_switches_keep_extended_command_names_whole() {
    let root = concat!(
        "\\documentclass{article}\n",
        "\\makeatletter\\if@package{yes}\\makeatother\n",
        "\\ExplSyntaxOn\\if_demo:N{yes}\\ExplSyntaxOff\n",
        "\\begin{document}Body.\\end{document}"
    );
    let result = Manuscript::new(&[("main.tex", root)]).result();
    assert!(result.clean, "{:?}", result.diagnostics);
    assert_eq!(result.snapshot.units.len(), 1);
    assert_eq!(fragments(&result.snapshot, 0), [("main.tex", "Body.")]);
    let commands = result
        .diagnostics
        .iter()
        .map(|diagnostic| &root[diagnostic.range.start..diagnostic.range.end])
        .collect::<Vec<_>>();
    assert_eq!(
        commands,
        [
            r"\makeatletter",
            r"\if@package",
            r"\makeatother",
            r"\ExplSyntaxOn",
            r"\if_demo:N",
            r"\ExplSyntaxOff"
        ]
    );
}

#[test]
fn verbatim_and_verb_cannot_close_a_theorem_or_split_its_bytes() {
    let theorem = concat!(
        "\\begin{theorem}Claim \\verb|}% \\end{theorem}| and more.\r\n",
        "\\begin{verbatim}\r\n",
        "\\end{theorem} % not a comment\r\n\r\n\\input{missing} } $\r\n",
        "\\end{verbatim}\r\n",
        "Real end.\\end{theorem}",
    );
    let root = format!("{theorem}\r\n\r\nNext.");
    let result = Manuscript::new(&[("main.tex", &root)]).result();
    assert!(result.clean);
    assert!(result.damaged_regions.is_empty());
    assert_eq!(result.diagnostics.len(), 2);
    assert!(result
        .diagnostics
        .iter()
        .all(|d| d.severity == Severity::Info));
    assert_eq!(result.snapshot.units.len(), 2);
    assert_eq!(result.snapshot.units[0].kind, UnitKind::Theorem);
    assert_eq!(fragments(&result.snapshot, 0), [("main.tex", theorem)]);
    assert_eq!(fragments(&result.snapshot, 1), [("main.tex", "Next.")]);
}

#[test]
fn unterminated_verbatim_damages_only_the_rest_of_its_file() {
    let root = "Before.\n\n\\input{part}\n\nAfter.";
    let part = "\\begin{verbatim}\r\nliteral \\end{verbatim}\r\n\\input{missing} 日本語";
    let manuscript = Manuscript::new(&[("main.tex", root), ("part.tex", part)]);
    let result = manuscript.result();
    assert!(!result.clean);
    let [diagnostic] = result.diagnostics.as_slice() else {
        panic!("{:?}", result.diagnostics);
    };
    assert_eq!(diagnostic.severity, Severity::Warning);
    assert_eq!(diagnostic.kind, DiagnosticKind::Incomplete);
    assert_eq!(diagnostic.path, manuscript.0.join("part.tex"));
    assert_eq!(diagnostic.range, ByteRange { start: 0, end: 6 });
    assert_eq!(result.damaged_regions.len(), 1);
    assert_eq!(result.damaged_regions[0].diagnostic, 0);

    assert_eq!(result.snapshot.units.len(), 3);
    assert!(!result.snapshot.units[0].is_damaged());
    assert_eq!(damage_text(&result, 1), [part]);
    assert!(!result.snapshot.units[2].is_damaged());
    assert_eq!(fragments(&result.snapshot, 2), [("main.tex", "After.")]);
}

#[test]
fn floats_keep_tikz_and_literal_labels_in_one_unit() {
    let picture = concat!(
        "\\begin{tikzpicture}[scale=.5]\r\n",
        "\\draw (0,0) -- (1,1);\r\n\r\n",
        "\\node[anchor=east] at (0,0) {$x$};\\label{diagram}\r\n",
        "\\end{tikzpicture}"
    );
    let cd = r"\begin{tikzcd} A \arrow[r] & B \end{tikzcd}";
    for (name, diagram) in [
        ("figure", picture),
        ("figure*", cd),
        ("table", cd),
        ("table*", picture),
    ] {
        let float =
            format!("\\begin{{{name}}}[ht]{diagram}\\caption{{図}}\\label{{float}}\\end{{{name}}}");
        let root = format!("Lead.\n{float}\nTail.");
        let result = Manuscript::new(&[("main.tex", &root)]).result();
        assert!(result.clean);
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let units = &result.snapshot.units;
        assert_eq!(units.len(), 3);
        assert_eq!(units[1].kind, UnitKind::Figure);
        let expected = if diagram == picture {
            vec!["diagram", "float"]
        } else {
            vec!["float"]
        };
        assert_eq!(units[1].figure_labels().collect::<Vec<_>>(), expected);
        assert_eq!(
            fragments(&result.snapshot, 1),
            [("main.tex", float.as_str())]
        );
    }
}

#[test]
fn opaque_syntax_in_a_diagram_cannot_close_it_or_expand_an_input() {
    for name in ["tikzpicture", "tikzcd"] {
        let figure = format!(
            "\\begin{{figure}}\\begin{{{name}}}\n\
             \\newif\\ifdraft\n\
             \\ifdraft\\end{{{name}}}\\input{{missing}}\\label{{hidden}}\\fi\n\
             \\def\\demo{{\\end{{figure}}\\input{{also-missing}}}}\n\
             \\verb|\\end{{{name}}}|\\label{{visible}}\n\
             \\end{{{name}}}\\end{{figure}}"
        );
        let root = format!("Before.\n{figure}\nNext.");
        let result = Manuscript::new(&[("main.tex", &root)]).result();
        assert!(result.clean, "{:?}", result.diagnostics);
        assert!(result.damaged_regions.is_empty());
        assert_eq!(result.diagnostics.len(), 4);
        assert!(result
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity == Severity::Info));
        assert_eq!(result.snapshot.units.len(), 3);
        assert_eq!(fragments(&result.snapshot, 0), [("main.tex", "Before.")]);
        assert_eq!(result.snapshot.units[1].kind, UnitKind::Figure);
        assert_eq!(
            result.snapshot.units[1].figure_labels().collect::<Vec<_>>(),
            ["visible"]
        );
        assert_eq!(
            fragments(&result.snapshot, 1),
            [("main.tex", figure.as_str())]
        );
        assert_eq!(fragments(&result.snapshot, 2), [("main.tex", "Next.")]);
    }
}

#[test]
fn diagrams_inside_paragraphs_and_math_keep_blank_lines_and_input_fragments() {
    let prefix =
        r"Before $\begin{tikzcd}A\arrow[r]&B\end{tikzcd}$ then \[\begin{tikzpicture}[x=1pt]";
    let included = "\n\\foreach \\point in {0,1} {\\draw (\\point,0) -- (\\point,1);}\n\n\\pgfextra{\\node {$x$};}";
    let suffix =
        r"\end{tikzpicture}\] and \begin{tikzpicture} \draw (0,0); \end{tikzpicture} after.";
    let root = format!("{prefix}\\input{{diagram}}{suffix}\n\nNext.");
    let result = Manuscript::new(&[("main.tex", &root), ("diagram.tex", included)]).result();
    assert!(result.clean);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let units = &result.snapshot.units;
    assert_eq!(units.len(), 2);
    assert_eq!(units[0].kind, UnitKind::Paragraph);
    assert_eq!(
        fragments(&result.snapshot, 0),
        [
            ("main.tex", prefix),
            ("diagram.tex", included),
            ("main.tex", suffix)
        ]
    );
    assert_eq!(fragments(&result.snapshot, 1), [("main.tex", "Next.")]);
}

#[test]
fn only_blank_line_separated_standalone_diagrams_are_figures() {
    let picture = "\\begin{tikzpicture}\n\\tikzset{example/.style={red}}\n\n\\draw (0,0);\\label{fig:picture}\n\\end{tikzpicture}";
    let cd = r"\begin{tikzcd} X \arrow[r] & Y \end{tikzcd}";
    let center = format!("\\begin{{center}}\n% centered\n{picture}\n\\end{{center}}");
    let center_with_text = format!("\\begin{{center}}Text. {cd}\\end{{center}}");
    let center_with_two_diagrams = format!("\\begin{{center}}{picture}{cd}\\end{{center}}");
    let joined = format!("Lead.\n{cd}");
    let followed = format!("{picture}\nTrailing prose.");
    let root = format!("Before.\n\n{picture}\n\n{cd}\n\n{center}\n\n{center_with_text}\n\n{center_with_two_diagrams}\n\n{joined}\n\n{followed}\n\nAfter.");
    let result = Manuscript::new(&[("main.tex", &root)]).result();
    assert!(result.clean);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let units = &result.snapshot.units;
    let expected = [
        (UnitKind::Paragraph, "Before."),
        (UnitKind::Figure, picture),
        (UnitKind::Figure, cd),
        (UnitKind::Figure, center.as_str()),
        (UnitKind::Paragraph, center_with_text.as_str()),
        (UnitKind::Paragraph, center_with_two_diagrams.as_str()),
        (UnitKind::Paragraph, joined.as_str()),
        (UnitKind::Paragraph, followed.as_str()),
        (UnitKind::Paragraph, "After."),
    ];
    assert_eq!(units.len(), expected.len());
    for (index, (kind, bytes)) in expected.into_iter().enumerate() {
        assert_eq!(units[index].kind, kind);
        assert_eq!(fragments(&result.snapshot, index), [("main.tex", bytes)]);
    }
    assert_eq!(
        units[1].figure_labels().collect::<Vec<_>>(),
        ["fig:picture"]
    );
    assert_eq!(
        units[3].figure_labels().collect::<Vec<_>>(),
        ["fig:picture"]
    );
}

#[test]
fn display_math_respects_adjacent_paragraph_boundaries() {
    use UnitKind::Paragraph;

    let before = "前の段落。";
    let after = "後の段落。";
    for (open, close) in [
        (r"\begin{align}", r"\end{align}"),
        (r"\begin{align*}", r"\end{align*}"),
        (r"\[", r"\]"),
    ] {
        let display = format!(
            "{open}\r\n  x=y\r\n\r\n  \\iffalse{close}\\input{{missing}}\\fi\r\n  y=z\r\n{close}"
        );
        for left in ["\r\n", "\r\n\r\n"] {
            for right in ["\r\n", "\r\n\r\n"] {
                let root = format!("{before}{left}  {display}  {right}{after}");
                let display_start = before.len() + left.len() + 2;
                let display_end = display_start + display.len();
                let after_start = display_end + 2 + right.len();
                let snapshot = Manuscript::new(&[("main.tex", &root)]).scan();
                let mut ranges = Vec::new();
                let start = if left == "\r\n" {
                    0
                } else {
                    ranges.push(ByteRange {
                        start: 0,
                        end: before.len(),
                    });
                    display_start
                };
                let end = if right == "\r\n" {
                    root.len()
                } else {
                    display_end
                };
                ranges.push(ByteRange { start, end });
                if right != "\r\n" {
                    ranges.push(ByteRange {
                        start: after_start,
                        end: root.len(),
                    });
                }
                assert_eq!(snapshot.units.len(), ranges.len(), "{root:?}");
                for (unit, range) in snapshot.units.iter().zip(ranges) {
                    assert_eq!(unit.kind, Paragraph);
                    let [span] = unit.spans.as_slice() else {
                        panic!("expected one span in {root:?}");
                    };
                    assert_eq!(snapshot.traversal[*span].range, range, "{root:?}");
                }
            }
        }
    }
}

#[test]
fn standalone_diagrams_use_document_and_block_boundaries() {
    use UnitKind::{Figure, Theorem};

    let theorem = r"\begin{theorem}Claim.\end{theorem}";
    let float = r"\begin{figure}\caption{Figure.}\end{figure}";
    for name in ["tikzpicture", "tikzcd"] {
        let diagram = format!(r"\begin{{{name}}}\label{{fig:diagram}}\end{{{name}}}");
        let center = format!("\\begin{{center}}\n% centered\n{diagram}\n\\end{{center}}");
        for content in [&diagram, &center] {
            let wrapped = format!(r"\begin{{document}}{content}\end{{document}}");
            let adjacent = format!("{theorem}{content}{float}");
            for (root, expected) in [
                (content.as_str(), vec![(Figure, content.as_str())]),
                (wrapped.as_str(), vec![(Figure, content.as_str())]),
                (
                    adjacent.as_str(),
                    vec![
                        (Theorem, theorem),
                        (Figure, content.as_str()),
                        (Figure, float),
                    ],
                ),
            ] {
                let snapshot = Manuscript::new(&[("main.tex", root)]).scan();
                assert_eq!(snapshot.units.len(), expected.len());
                for (index, (kind, text)) in expected.into_iter().enumerate() {
                    assert_eq!(snapshot.units[index].kind, kind, "{root}");
                    assert_eq!(fragments(&snapshot, index), [("main.tex", text)]);
                    if text == content {
                        assert_eq!(
                            snapshot.units[index].figure_labels().collect::<Vec<_>>(),
                            ["fig:diagram"]
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn repeated_diagram_inputs_keep_each_traversal_occurrence() {
    let cd = r"\begin{tikzcd}A\arrow[r]&B\end{tikzcd}";
    let root = concat!(
        "前。\n\n",
        "\\begin{center}\\input{diagram}\\end{center}\n\n",
        "\\input{diagram}\n\n",
        "\\[\\begin{tikzpicture}\\input{diagram}\\end{tikzpicture}\\]\n\n",
        "後。"
    );
    let snapshot = Manuscript::new(&[("main.tex", root), ("diagram.tex", cd)]).scan();
    assert_eq!(snapshot.sources.len(), 2);
    let expected: [(UnitKind, &[(&str, &str)]); 5] = [
        (UnitKind::Paragraph, &[("main.tex", "前。")]),
        (
            UnitKind::Figure,
            &[
                ("main.tex", r"\begin{center}"),
                ("diagram.tex", cd),
                ("main.tex", r"\end{center}"),
            ],
        ),
        (UnitKind::Figure, &[("diagram.tex", cd)]),
        (
            UnitKind::Paragraph,
            &[
                ("main.tex", r"\[\begin{tikzpicture}"),
                ("diagram.tex", cd),
                ("main.tex", r"\end{tikzpicture}\]"),
            ],
        ),
        (UnitKind::Paragraph, &[("main.tex", "後。")]),
    ];
    assert_eq!(snapshot.units.len(), expected.len());
    for (index, (kind, spans)) in expected.into_iter().enumerate() {
        assert_eq!(snapshot.units[index].kind, kind);
        assert_eq!(fragments(&snapshot, index), spans);
    }
    let occurrences = [1, 2, 3].map(|unit| {
        *snapshot.units[unit]
            .spans
            .iter()
            .find(|&&index| snapshot.traversal[index].source_path == "diagram.tex")
            .unwrap()
    });
    assert!(occurrences[0] < occurrences[1] && occurrences[1] < occurrences[2]);
    for index in occurrences {
        assert_eq!(
            snapshot.traversal[index].range,
            ByteRange {
                start: 0,
                end: cd.len()
            }
        );
    }
}

#[test]
fn malformed_display_math_recovers_at_the_next_heading() {
    for open in [r"\begin{align}", r"\begin{align*}", r"\["] {
        let diagram = r"\begin{tikzcd}A\arrow[r]&B\end{tikzcd}";
        let broken = format!("{open}x=y");
        let root = format!("前。\n\n{broken}\n\n\\section{{Next}}\n{diagram}\n\n後。");
        let result = Manuscript::new(&[("main.tex", &root)]).result();
        let snapshot = &result.snapshot;
        assert_eq!(result.diagnostics.len(), 1, "{:?}", result.diagnostics);
        let diagnostic = &result.diagnostics[0];
        assert_eq!(diagnostic.kind, DiagnosticKind::Incomplete);
        let start = "前。\n\n".len();
        let command = if open == r"\[" { open } else { r"\begin" };
        assert_eq!(
            diagnostic.range,
            ByteRange {
                start,
                end: start + command.len()
            }
        );
        assert_eq!(snapshot.units.len(), 5);
        assert_eq!(fragments(snapshot, 0), [("main.tex", "前。")]);
        assert_eq!(fragments(snapshot, 1), [("main.tex", broken.as_str())]);
        assert_eq!(damage_text(&result, 1), [format!("{broken}\n\n")]);
        assert_eq!(snapshot.units[3].kind, UnitKind::Figure);
        assert_eq!(fragments(snapshot, 3), [("main.tex", diagram)]);
        assert_eq!(fragments(snapshot, 4), [("main.tex", "後。")]);
        for index in [0, 2, 3, 4] {
            assert!(!snapshot.units[index].is_damaged());
        }
    }
}

#[test]
fn unclosed_diagrams_recover_at_the_enclosing_environment_end() {
    let proof = r"\begin{proof}Argument.\end{proof}";
    for name in ["tikzpicture", "tikzcd"] {
        let broken = format!("\\begin{{{name}}}図\n\n");
        for (open, close, kind) in [
            (r"\begin{figure}", r"\end{figure}", UnitKind::Figure),
            (r"\begin{align*}", r"\end{align*}", UnitKind::Paragraph),
            (
                r"\[\begin{aligned}",
                r"\end{aligned}\]",
                UnitKind::Paragraph,
            ),
        ] {
            let enclosing = format!("{open}{broken}{close}");
            let root = format!("{enclosing}{proof}\n後。");
            let result = Manuscript::new(&[("main.tex", &root)]).result();
            let snapshot = &result.snapshot;
            assert_eq!(result.diagnostics.len(), 1, "{:?}", result.diagnostics);
            assert_eq!(result.diagnostics[0].kind, DiagnosticKind::Incomplete);
            assert_eq!(snapshot.units.len(), 3);
            assert_eq!(snapshot.units[0].kind, kind);
            assert_eq!(fragments(snapshot, 0), [("main.tex", enclosing.as_str())]);
            assert_eq!(damage_text(&result, 0), [broken.as_str()]);
            assert_eq!(snapshot.units[1].kind, UnitKind::Proof);
            assert_eq!(fragments(snapshot, 1), [("main.tex", proof)]);
            assert_eq!(fragments(snapshot, 2), [("main.tex", "後。")]);
            assert!(!snapshot.units[1].is_damaged());
            assert!(!snapshot.units[2].is_damaged());
        }
    }
}

#[test]
fn ams_paper_fixture_preserves_unit_kinds_and_exact_physical_bytes() {
    let files = [
        ("main.tex", include_str!("../fixtures/tex-paper/main.tex")),
        (
            "identities.tex",
            include_str!("../fixtures/tex-paper/identities.tex"),
        ),
        (
            "results.tex",
            include_str!("../fixtures/tex-paper/results.tex"),
        ),
    ];
    let result = Manuscript::new(&files).result();
    assert!(result.clean, "{:?}", result.diagnostics);
    assert!(result.damaged_regions.is_empty());
    let snapshot = &result.snapshot;
    assert_eq!(snapshot.sources.len(), files.len());
    for (source, (path, text)) in snapshot.sources.iter().zip(files) {
        assert_eq!(source.path, path);
        assert_eq!(source.original_text, text);
    }
    use UnitKind::{Figure, Heading, Paragraph, Proof, Theorem};
    let expected = [
        (0, Paragraph, r"\begin{abstract}", r"\end{abstract}"),
        (0, Heading, r"\section*{Introduction}", r"\label{sec:intro}"),
        (0, Paragraph, "Write ", "This tail is still prose."),
        (
            1,
            Heading,
            r"\subsection{Identities}",
            r"\label{sec:identities}",
        ),
        (1, Paragraph, "\\[\n  f(x)=x", "g(y)=y\n$$"),
        (1, Paragraph, "\\[\n  (g", "\\]"),
        (
            1,
            Paragraph,
            "Several displays",
            "All the displays above belong here.",
        ),
        (
            1,
            Paragraph,
            "The construction",
            "This sentence stays with the list.",
        ),
        (
            2,
            Heading,
            r"\subsection{Composition}",
            r"\label{sec:composition}",
        ),
        (2, Theorem, r"\begin{claim}", r"\end{claim}"),
        (2, Proof, r"\begin{proof}", r"\end{proof}"),
        (
            2,
            Paragraph,
            "This paragraph contains",
            "The diagram commutes.",
        ),
        (2, Figure, r"\begin{table}", r"\end{table}"),
        (2, Figure, r"\begin{figure}", r"\end{figure}"),
        (
            0,
            Paragraph,
            r"\bibliography{references}",
            r"\bibliography{references}",
        ),
        (
            0,
            Paragraph,
            r"\begin{thebibliography}",
            r"\end{thebibliography}",
        ),
    ];
    assert_eq!(snapshot.units.len(), expected.len());
    for (index, (file, kind, first, last)) in expected.into_iter().enumerate() {
        let (path, text) = files[file];
        let start = text.find(first).unwrap();
        let end = start + text[start..].find(last).unwrap() + last.len();
        assert_eq!(snapshot.units[index].kind, kind);
        assert!(!snapshot.units[index].is_damaged());
        assert_eq!(fragments(snapshot, index), [(path, &text[start..end])]);
    }
    assert_eq!(
        snapshot.units[9].theorem_labels().collect::<Vec<_>>(),
        ["cl:composition"]
    );
    assert_eq!(
        snapshot.units[10].proof_hints().unwrap().adjacent_theorem,
        Some(9)
    );
    assert_eq!(
        snapshot.units[12].figure_labels().collect::<Vec<_>>(),
        ["tab:objects"]
    );
    assert_eq!(
        snapshot.units[13].figure_labels().collect::<Vec<_>>(),
        ["fig:square"]
    );
}

#[test]
fn nested_claim_and_proof_keep_the_outer_range_and_adjacency() {
    let claim = r"\begin{claim}[A café \label{claim:x}]Statement.\end{claim}";
    let proof = r"\begin{proof}[Proof of Claim 1]Argument.\label{proof:x}\end{proof}";
    let body = format!(
        "\\begin{{proof}}Intro.\n{claim}\n% Between them\n\n{proof}\nConclusion.\\end{{proof}}"
    );
    let root = format!("\\newtheorem{{claim}}{{Claim}}\n{body}");
    let manuscript = Manuscript::new(&[("main.tex", &root)]);
    let result = manuscript.result();
    assert!(result.clean, "{:?}", result.diagnostics);
    assert_eq!(result.snapshot.units.len(), 1);
    assert_eq!(
        fragments(&result.snapshot, 0),
        [("main.tex", body.as_str())]
    );
    let unit = &result.snapshot.units[0];
    assert_eq!(unit.kind, UnitKind::Proof);
    let [claim_block, proof_block] = unit.nested_blocks.as_slice() else {
        panic!("expected a claim and its sibling proof");
    };
    assert_eq!(claim_block.environment, "claim");
    assert_eq!(claim_block.kind, tojihimo::NestedBlockKind::Theorem);
    assert_eq!(
        claim_block.title.as_deref(),
        Some(r"A café \label{claim:x}")
    );
    assert_eq!(claim_block.labels, ["claim:x"]);
    assert_eq!(claim_block.adjacent_proof, Some(1));
    assert_eq!(proof_block.environment, "proof");
    assert_eq!(proof_block.kind, tojihimo::NestedBlockKind::Proof);
    assert_eq!(proof_block.title.as_deref(), Some("Proof of Claim 1"));
    assert_eq!(proof_block.labels, ["proof:x"]);
    assert_eq!(proof_block.adjacent_proof, None);
    for (block, text) in [(claim_block, claim), (proof_block, proof)] {
        let start = root.find(text).unwrap();
        assert_eq!(
            block.fragments,
            [tojihimo::NestedFragment {
                span_index: 0,
                source_path: "main.tex".into(),
                range: ByteRange {
                    start,
                    end: start + text.len()
                },
            }]
        );
        assert!(block.children.is_empty());
    }

    let preview = tojihimo::tex::preview_tex(manuscript.root(), "preview");
    assert_eq!(preview.cards.len(), 1);
    assert_eq!(preview.cards[0].text, body);
    assert_eq!(preview.cards[0].nested_blocks, unit.nested_blocks);

    let map = initialize_tex(result).unwrap();
    let snapshot = &map.snapshot;
    let owner_id = snapshot.units[0].id.as_ref();
    assert!(owner_id.is_some());
    for (label, path) in [("claim:x", vec![0]), ("proof:x", vec![1])] {
        let target = snapshot.resolve_label(label).unwrap();
        assert_eq!(target.id, owner_id);
        assert_eq!(target.unit_index, 0);
        assert_eq!(target.block_path, path);
    }
    let matches = snapshot
        .lookup(
            "main.tex",
            &ByteRange {
                start: root.find(claim).unwrap(),
                end: root.find(claim).unwrap(),
            },
            tojihimo::LookupOrder::ExpandedDocument,
        )
        .unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].id, owner_id);
    assert_eq!(matches[0].nested_blocks, snapshot.units[0].nested_blocks);
    assert_eq!(matches[0].unit_span_index, 0);
    let lookup = serde_json::to_value(&matches[0]).unwrap();
    let preview = serde_json::to_value(&preview.cards[0]).unwrap();
    assert_eq!(lookup["kind"], "proof");
    assert_eq!(lookup["nested_blocks"], preview["nested_blocks"]);
    assert_eq!(lookup["nested_blocks"][0]["adjacent_proof"], 1);
    let notes = snapshot.proof_notes();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].unit, 0);
    assert_eq!(
        notes[0].kind,
        tojihimo::ProofNoteKind::ProofWithoutResolvedTheorem
    );

    let round_trip: SourceMap =
        serde_json::from_str(&serde_json::to_string(&map).unwrap()).unwrap();
    assert_eq!(round_trip, map);
    round_trip.validate().unwrap();

    let mut invalid = map.snapshot.clone();
    invalid.units[0].nested_blocks[0].fragments[0].range.start = 0;
    assert!(invalid.validate().unwrap_err().contains("nested_blocks"));
    let mut invalid = map.snapshot.clone();
    invalid.units[0].nested_blocks[0].fragments[0].range.start = root.find('é').unwrap() + 1;
    assert!(invalid.validate().unwrap_err().contains("nested_blocks"));
    let mut invalid = map.snapshot.clone();
    invalid.units[0].nested_blocks[0].adjacent_proof = Some(0);
    assert!(invalid.validate().unwrap_err().contains("nested_blocks"));
}

#[test]
fn nested_remark_and_two_levels_of_nesting_preserve_label_ownership() {
    let remark = r"\begin{remark}[Context]\label{rem:r}\begin{lemma}\label{lem:l}Detail.\end{lemma}\end{remark}";
    let root = format!(
        "\\begin{{theorem}}\\label{{thm:t}}{remark} Text.\\begin{{proof}}More.\\end{{proof}}\\end{{theorem}}"
    );
    let snapshot = Manuscript::new(&[("main.tex", &root)]).scan();
    let unit = &snapshot.units[0];
    assert_eq!(snapshot.units.len(), 1);
    assert_eq!(fragments(&snapshot, 0), [("main.tex", root.as_str())]);
    assert_eq!(unit.theorem_labels().collect::<Vec<_>>(), ["thm:t"]);
    let remark_block = unit.nested_block(&[0]).unwrap();
    assert_eq!(remark_block.environment, "remark");
    assert_eq!(remark_block.title.as_deref(), Some("Context"));
    assert_eq!(remark_block.labels, ["rem:r"]);
    assert_eq!(remark_block.adjacent_proof, None);
    let detail = unit.nested_block(&[0, 0]).unwrap();
    assert_eq!(detail.environment, "lemma");
    assert_eq!(detail.title, None);
    assert_eq!(detail.labels, ["lem:l"]);
    let range = &detail.fragments[0].range;
    assert_eq!(
        &root[range.start..range.end],
        r"\begin{lemma}\label{lem:l}Detail.\end{lemma}"
    );
    assert_eq!(unit.nested_block(&[1]).unwrap().environment, "proof");
    assert_eq!(snapshot.resolve_label("lem:l").unwrap().block_path, [0, 0]);
}

#[test]
fn top_level_proof_references_a_nested_claim_after_reconciliation() {
    let root = concat!(
        "\\newtheorem{claim}{Claim}\n",
        "\\begin{proof}Outline.\\begin{claim}\\label{claim:x}Statement.\\end{claim}",
        " Long concluding argument.\\end{proof}\n",
        "\\begin{proof}[Proof of \\ref{claim:x}]Argument.\\end{proof}",
    );
    let manuscript = Manuscript::new(&[("main.tex", root)]);
    let result = scan_tex(manuscript.root(), "draft");
    assert_eq!(
        result.proof_relations()[1],
        Some(ScannedProofRelation::NestedReference {
            label: "claim:x".into(),
            unit: 0,
            block_path: vec![0],
        }),
    );
    let base = initialize_tex(result).unwrap();
    let outer_id = base.snapshot.units[0].id.clone().unwrap();
    let proof_id = base.snapshot.units[1].id.clone();
    let expect_reference = |map: &SourceMap| {
        assert_eq!(
            map.snapshot.units[1].proof_of,
            Some(ProofRelation::NestedReference {
                label: "claim:x".into(),
                unit_id: outer_id.clone(),
                block_path: vec![0],
            }),
        );
        assert_eq!(
            map.snapshot
                .proof_notes()
                .iter()
                .map(|note| note.unit)
                .collect::<Vec<_>>(),
            [0]
        );
    };
    expect_reference(&base);

    let edited = root.replace(r"\begin{claim}", r"\begin{claim}[Named]");
    fs::write(manuscript.root(), &edited).unwrap();
    let updated = reconcile_tex(&base, scan_tex(manuscript.root(), "edited")).unwrap();
    assert_eq!(updated.snapshot.units[0].id.as_ref(), Some(&outer_id));
    assert_eq!(updated.snapshot.units[1].id, proof_id);
    assert_ne!(
        updated.snapshot.units[0].content_hash,
        base.snapshot.units[0].content_hash
    );
    assert_eq!(
        updated.snapshot.units[0].nested_blocks[0].title.as_deref(),
        Some("Named")
    );
    assert_eq!(base.snapshot.units[0].nested_blocks[0].title, None);
    expect_reference(&updated);
    let round_trip: SourceMap =
        serde_json::from_str(&serde_json::to_string(&updated).unwrap()).unwrap();
    assert_eq!(round_trip, updated);
    round_trip.validate().unwrap();

    let mut invalid = updated.snapshot.clone();
    let Some(ProofRelation::NestedReference { block_path, .. }) = &mut invalid.units[1].proof_of
    else {
        unreachable!()
    };
    block_path.push(0);
    assert!(invalid.validate().unwrap_err().contains("proof_of"));
}

#[test]
fn nested_block_fragments_preserve_repeated_input_occurrences() {
    let first = r"\begin{lemma}[Avec é]Start.";
    let last = r"End.\end{lemma}";
    let root =
        format!("\\begin{{proof}}{first}\\input{{piece}}\\input{{piece}}{last}\\end{{proof}}");
    let piece = r"\label{lem:repeat}Next.";
    let manuscript = Manuscript::new(&[("main.tex", &root), ("piece.tex", piece)]);
    let snapshot = manuscript.scan();
    let block = &snapshot.units[0].nested_blocks[0];
    let start = root.find(first).unwrap();
    let end = root.find(last).unwrap();
    assert_eq!(snapshot.units.len(), 1);
    assert_eq!(block.labels, ["lem:repeat", "lem:repeat"]);
    assert_eq!(
        block.fragments,
        [
            (0, "main.tex", start, start + first.len()),
            (1, "piece.tex", 0, piece.len()),
            (2, "piece.tex", 0, piece.len()),
            (3, "main.tex", end, end + last.len()),
        ]
        .map(|(span_index, path, start, end)| tojihimo::NestedFragment {
            span_index,
            source_path: path.into(),
            range: ByteRange { start, end },
        })
    );
    assert!(snapshot.resolve_label("lem:repeat").is_none());
    assert_eq!(snapshot.label_targets("lem:repeat").len(), 2);
    let mut invalid = snapshot.clone();
    invalid.units[0].nested_blocks[0].fragments[2].span_index = 1;
    assert!(invalid.validate().unwrap_err().contains("nested_blocks"));
}

#[test]
fn ambiguous_nested_claim_references_keep_the_owner_as_evidence() {
    let root = concat!(
        "\\begin{proof}",
        "\\begin{lemma}\\input{label}\\input{label}\\end{lemma}",
        "\\begin{lemma}\\label{both:a}\\end{lemma}",
        "\\begin{lemma}\\label{both:b}\\end{lemma}",
        "\\end{proof}\n",
        "\\begin{proof}[\\cref{repeated,missing}]A.\\end{proof}\n",
        "\\begin{proof}[\\cref{both:a,both:b}]B.\\end{proof}",
    );
    let manuscript = Manuscript::new(&[("main.tex", root), ("label.tex", r"\label{repeated}")]);
    let scan = manuscript.result();
    assert!(scan.clean);
    let hints = scan.proof_relations();
    let map = initialize_tex(scan).unwrap();
    for (index, keys) in [(1, ["repeated", "missing"]), (2, ["both:a", "both:b"])] {
        let ref_keys: Vec<_> = keys.into_iter().map(str::to_owned).collect();
        assert_eq!(
            hints[index],
            Some(ScannedProofRelation::Unresolved {
                ref_keys: ref_keys.clone(),
                candidate_theorems: vec![0],
            })
        );
        assert_eq!(
            map.snapshot.units[index].proof_of,
            Some(ProofRelation::Unresolved {
                ref_keys,
                candidate_theorems: vec![0]
            }),
        );
    }
}

#[test]
fn unclosed_inner_environment_warns_and_keeps_the_outer_identity_pending() {
    let claim = r"\begin{lemma}\label{lem:l}Statement.\end{lemma}";
    let outer = format!("\\begin{{proof}}Intro. {claim} End.\\end{{proof}}");
    let root = format!("{outer}\n\nFollowing paragraph.");
    let manuscript = Manuscript::new(&[("main.tex", &root)]);
    let base = initialize_tex(scan_tex(manuscript.root(), "before")).unwrap();
    let broken = root.replace(r"\end{lemma}", "");
    fs::write(manuscript.root(), &broken).unwrap();
    let scan = scan_tex(manuscript.root(), "broken");
    let [diagnostic] = scan.diagnostics.as_slice() else {
        panic!("expected one diagnostic, got {:?}", scan.diagnostics);
    };
    assert_eq!(diagnostic.severity, Severity::Warning);
    assert_eq!(diagnostic.kind, DiagnosticKind::Incomplete);
    assert_eq!(
        diagnostic.range.start,
        broken.find(r"\begin{lemma}").unwrap()
    );
    assert_eq!(scan.snapshot.units.len(), 2);
    assert!(scan.snapshot.units[0].nested_blocks.is_empty());
    assert!(scan.snapshot.units[0].is_damaged());
    assert!(!scan.snapshot.units[1].is_damaged());
    assert_eq!(
        fragments(&scan.snapshot, 0),
        [("main.tex", broken.split_once("\n\n").unwrap().0)]
    );
    assert_eq!(
        damage_text(&scan, 0),
        [r"\begin{lemma}\label{lem:l}Statement. End."]
    );

    let pending = reconcile_tex(&base, scan).unwrap();
    assert!(pending.snapshot.units[0].id.is_none());
    assert_eq!(pending.snapshot.units[1].id, base.snapshot.units[1].id);
    assert!(pending
        .latest_procedure()
        .unwrap()
        .changes
        .iter()
        .any(|change| {
            matches!(&change.resolution, Resolution::PendingDamage { stale, .. }
            if stale.iter().any(|old| Some(&old.id) == base.snapshot.units[0].id.as_ref()))
        }));
    fs::write(manuscript.root(), &root).unwrap();
    let repaired = reconcile_tex(&pending, scan_tex(manuscript.root(), "repaired")).unwrap();
    assert_eq!(repaired.snapshot.units[0].id, base.snapshot.units[0].id);
    assert_eq!(
        repaired.snapshot.units[0].nested_blocks,
        base.snapshot.units[0].nested_blocks
    );
}

#[test]
fn deep_nested_blocks_round_trip_through_v2_json() {
    let depth = 100;
    let root = format!(
        "\\begin{{proof}}{}\\label{{deep:last}}{}\\end{{proof}}",
        r"\begin{remark}".repeat(depth),
        r"\end{remark}".repeat(depth),
    );
    let manuscript = Manuscript::new(&[("main.tex", &root)]);
    let map = initialize_tex(manuscript.result()).unwrap();
    let wire = serde_json::to_value(&map).unwrap();
    let records = wire["snapshot"]["units"][0]["nested_blocks"]
        .as_array()
        .unwrap();
    assert_eq!(records.len(), depth);
    for (depth, record) in records.iter().enumerate() {
        assert_eq!(record["depth"], depth);
    }
    assert_eq!(
        map.snapshot.resolve_label("deep:last").unwrap().block_path,
        vec![0; depth]
    );

    let round_trip: SourceMap = serde_json::from_str(&wire.to_string()).unwrap();
    assert_eq!(round_trip, map);
    round_trip.validate().unwrap();

    let mut invalid = wire;
    invalid["snapshot"]["units"][0]["nested_blocks"][1]["depth"] = 3.into();
    assert!(serde_json::from_value::<SourceMap>(invalid)
        .unwrap_err()
        .to_string()
        .contains("invalid nested block depth"));
}

#[test]
fn section_tree_tracks_heading_arguments_labels_expansion_and_appendix() {
    use tojihimo::{HeadingLevel, LookupOrder, SectionEntry};

    let manuscript = Manuscript::new(&[
        (
            "main.tex",
            concat!(
                "Opening.\n\n",
                "\\part{Work}\n",
                "\\input{section}\n",
                "\\label{duplicate}\\label{second}\n",
                "Body.\n\n",
                "\\include{supplement}\n",
                "After the include."
            ),
        ),
        (
            "section.tex",
            "\\subsection*[短 {題}]{Long {\\emph{title}}}% exact comment\n\\label{duplicate}",
        ),
        (
            "supplement.tex",
            concat!(
                "\\appendix\n\\chapter{Data}\n",
                "\\subsubsection{Detail}\n",
                "\\paragraph{Run in}\\subparagraph{More}\n",
                "\\begin{theorem}Claim.\\end{theorem}\n",
                "\\begin{proof}Proof.\\end{proof}\n",
                "\\begin{figure}Figure.\\end{figure}"
            ),
        ),
    ]);
    let map = initialize_tex(scan_tex(manuscript.root(), "v1")).unwrap();
    let snapshot = &map.snapshot;
    assert_eq!(snapshot.units.len(), 12);
    assert!(snapshot.units[0].section_path.is_empty());

    let heading = snapshot.units[2].heading.as_ref().unwrap();
    assert_eq!(heading.level, HeadingLevel::Subsection);
    assert!(heading.starred);
    assert_eq!(heading.short_title.as_deref(), Some("短 {題}"));
    assert_eq!(heading.title.as_deref(), Some("Long {\\emph{title}}"));
    assert_eq!(heading.labels, ["duplicate", "duplicate", "second"]);
    assert_eq!(
        fragments(snapshot, 2),
        [
            (
                "section.tex",
                "\\subsection*[短 {題}]{Long {\\emph{title}}}% exact comment\n\\label{duplicate}"
            ),
            ("main.tex", "\n\\label{duplicate}\\label{second}")
        ]
    );
    assert_eq!(snapshot.label_targets("duplicate").len(), 2);
    assert_eq!(snapshot.resolve_label("second").unwrap().unit_index, 2);
    let id = |index: usize| snapshot.units[index].id.clone().unwrap();
    assert_eq!(snapshot.units[2].section_path, [id(1)]);
    assert_eq!(snapshot.units[3].section_path, [id(1), id(2)]);
    assert_eq!(snapshot.units[4].section_path, [id(1)]);
    for index in 8..12 {
        assert_eq!(
            snapshot.units[index].section_path,
            [id(1), id(4), id(5), id(6), id(7)]
        );
    }

    let tree = snapshot.section_tree();
    assert_eq!(tree[0], SectionEntry::Unit { unit_index: 0 });
    let SectionEntry::Heading {
        children,
        in_appendix: false,
        ..
    } = &tree[1]
    else {
        panic!("expected the part");
    };
    let SectionEntry::Heading {
        children: contents,
        in_appendix: false,
        ..
    } = &children[0]
    else {
        panic!("expected the subsection");
    };
    assert_eq!(contents[0], SectionEntry::Unit { unit_index: 3 });
    assert_eq!(
        contents[1],
        SectionEntry::Appendix {
            traversal_index: snapshot.appendix_markers[0]
        }
    );
    assert!(matches!(
        children[1],
        SectionEntry::Heading {
            unit_index: 4,
            in_appendix: true,
            ..
        }
    ));

    let point = snapshot.traversal[snapshot.units[3].spans[0]].range.start;
    let path = snapshot.section_path(3).unwrap();
    let hits = snapshot
        .lookup(
            "main.tex",
            &ByteRange {
                start: point,
                end: point,
            },
            LookupOrder::ExpandedDocument,
        )
        .unwrap();
    assert_eq!(hits[0].section_path, path);
    assert_eq!(path[1].title, Some("Long {\\emph{title}}"));
    assert_eq!(path[1].id, Some(&id(2)));

    let preview = tojihimo::tex::preview_tex(manuscript.root(), "preview");
    assert_eq!(preview.cards[3].section_path.len(), 2);
    let path = &preview.cards[3].section_path[1];
    assert_eq!(path.id, None);
    assert_eq!(path.level, HeadingLevel::Subsection);
    assert_eq!(path.title.as_deref(), heading.title.as_deref());

    let json = serde_json::to_value(&map).unwrap();
    assert_eq!(json["format_version"], 2);
    assert_eq!(json["snapshot"]["units"][2]["kind"], "heading");
    let restored: SourceMap = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(map, restored);
    restored.validate().unwrap();
    for (index, bad_path) in [
        (3, vec![id(2), id(1)]),
        (3, vec![id(1), id(3)]),
        (3, vec![id(1)]),
        (2, vec![id(1), id(2)]),
    ] {
        let mut bad = json.clone();
        bad["snapshot"]["units"][index]["section_path"] = serde_json::to_value(bad_path).unwrap();
        let bad: SourceMap = serde_json::from_value(bad).unwrap();
        assert!(bad.validate().unwrap_err().contains("section_path"));
    }
    let mut bad = map.clone();
    bad.snapshot.units[2].heading.as_mut().unwrap().level = HeadingLevel::Chapter;
    assert!(bad.validate().unwrap_err().contains("heading metadata"));
    let mut bad = map;
    bad.snapshot.appendix_markers[0] = bad.snapshot.units[3].spans[0];
    assert!(bad.validate().unwrap_err().contains("appendix_markers"));
}

#[test]
fn heading_rename_and_move_retain_its_id_and_update_enclosure() {
    let source = Manuscript::new(&[(
        "main.tex",
        "\\chapter{First book}\n\\section{Extensive proof details}\\label{sec:details}\nA proof detail.\n\\chapter{Second book}\nOther information.",
    )]);
    let v1 = initialize_tex(scan_tex(source.root(), "v1")).unwrap();
    let heading = v1.snapshot.units[1].id.as_ref().unwrap();
    let body = v1.snapshot.units[2].id.as_ref().unwrap();

    fs::write(source.root(), "\\chapter{First book}\n\\section{Extensive proof detail}\\label{sec:details}\nA proof detail.\n\\chapter{Second book}\nOther information.").unwrap();
    let v2 = reconcile_tex(&v1, scan_tex(source.root(), "v2")).unwrap();
    assert_eq!(v2.snapshot.units[1].id.as_ref(), Some(heading));
    assert_eq!(
        v2.snapshot.unit_by_id(body).unwrap().section_path[1],
        *heading
    );

    fs::write(
        source.root(),
        "\\chapter{First book}\n\\chapter{Second book}\nOther information.\n\\input{details}",
    )
    .unwrap();
    fs::write(
        source.0.join("details.tex"),
        "\\section{Extensive proof detail}\\label{sec:details}\nA proof detail.",
    )
    .unwrap();
    let v3 = reconcile_tex(&v2, scan_tex(source.root(), "v3")).unwrap();
    assert_eq!(v3.snapshot.units[3].id.as_ref(), Some(heading));
    let second_chapter = v3.snapshot.units[1].id.clone().unwrap();
    assert_eq!(
        v3.snapshot.units[3].section_path,
        std::slice::from_ref(&second_chapter)
    );
    assert_eq!(
        v3.snapshot.unit_by_id(body).unwrap().section_path,
        [second_chapter, heading.clone()]
    );
    assert!(v3.latest_procedure().unwrap().changes.iter().any(|change| {
        change.after == [3]
            && change.resolution
                == (Resolution::Resolved {
                    kind: tojihimo::ChangeKind::Move,
                })
    }));
}

#[test]
fn section_path_breaks_duplicate_paragraph_ties_and_records_unchanged_matches() {
    let source = Manuscript::new(&[(
        "main.tex",
        "\\section{North}\nIdentical paragraph.\n\\section{South}\nIdentical paragraph.",
    )]);
    let v1 = initialize_tex(scan_tex(source.root(), "v1")).unwrap();
    let v2 = reconcile_tex(&v1, scan_tex(source.root(), "v2")).unwrap();
    for index in [1, 3] {
        assert_eq!(v2.snapshot.units[index].id, v1.snapshot.units[index].id);
        assert!(v2.latest_procedure().unwrap().changes.iter().any(|change| {
            change.after == [index]
                && change.resolution
                    == (Resolution::Resolved {
                        kind: tojihimo::ChangeKind::Retain,
                    })
                && change.rationale.contains("section paths broke a near tie")
        }));
    }

    fs::write(
        source.root(),
        "\\section{South}\nIdentical paragraph.\n\\section{North}\nIdentical paragraph.",
    )
    .unwrap();
    let v3 = reconcile_tex(&v2, scan_tex(source.root(), "v3")).unwrap();
    assert_eq!(v3.snapshot.units[1].id, v1.snapshot.units[3].id);
    assert_eq!(v3.snapshot.units[3].id, v1.snapshot.units[1].id);
}

#[test]
fn section_hint_can_use_a_nested_heading_matched_by_the_same_hint() {
    let source = Manuscript::new(&[(
        "main.tex",
        "\\section{North}\n\\subsection{Details}\nIdentical paragraph.\n\\section{South}\n\\subsection{Details}\nIdentical paragraph.",
    )]);
    let v1 = initialize_tex(scan_tex(source.root(), "v1")).unwrap();
    let v2 = reconcile_tex(&v1, scan_tex(source.root(), "v2")).unwrap();
    for index in [1, 2, 4, 5] {
        assert_eq!(v2.snapshot.units[index].id, v1.snapshot.units[index].id);
        assert!(v2.latest_procedure().unwrap().changes.iter().any(|change| {
            change.after == [index] && change.rationale.contains("section paths broke a near tie")
        }));
    }
}

#[test]
fn section_match_does_not_displace_a_clearly_closer_paragraph() {
    let source = Manuscript::new(&[(
        "main.tex",
        "\\section{North}\nabcdefghijklmnopqrst\n\\section{South}",
    )]);
    let v1 = initialize_tex(scan_tex(source.root(), "v1")).unwrap();
    fs::write(
        source.root(),
        "\\section{North}\nWXYZefghijklmnopqrst\n\\section{South}\nZbcdefghijklmnopqrst",
    )
    .unwrap();
    let v2 = reconcile_tex(&v1, scan_tex(source.root(), "v2")).unwrap();
    assert_ne!(v2.snapshot.units[1].id, v1.snapshot.units[1].id);
    assert_eq!(v2.snapshot.units[3].id, v1.snapshot.units[1].id);
    assert!(v2
        .latest_procedure()
        .unwrap()
        .changes
        .iter()
        .all(|change| { !change.rationale.contains("section paths broke a near tie") }));
}

#[test]
fn broken_heading_remains_in_the_tree_and_its_id_is_pending_until_repair() {
    let original = "\\section[Short]{A useful heading}\n\nBody text.\n\\section{Next}\nLater text.";
    let source = Manuscript::new(&[("main.tex", original)]);
    let v1 = initialize_tex(scan_tex(source.root(), "v1")).unwrap();
    fs::write(source.root(), original.replacen("heading}", "heading", 1)).unwrap();
    let damaged = scan_tex(source.root(), "v2");
    assert!(!damaged.clean);
    assert_eq!(
        damaged.snapshot.units[0].heading.as_ref().unwrap().title,
        None
    );
    assert!(damaged.snapshot.units[0].is_damaged());
    assert!(damaged.snapshot.units[1..]
        .iter()
        .all(|unit| !unit.is_damaged()));

    let v2 = reconcile_tex(&v1, damaged).unwrap();
    assert_eq!(v2.snapshot.units[0].id, None);
    assert!(v2.snapshot.units[1].section_path.is_empty());
    let path = v2.snapshot.section_path(1).unwrap();
    assert_eq!(path[0].level, tojihimo::HeadingLevel::Section);
    assert_eq!(path[0].id, None);
    assert_eq!(v2.snapshot.units[2].id, v1.snapshot.units[2].id);
    assert!(v2.latest_procedure().unwrap().changes.iter().any(|change| {
        change.after == [0] && matches!(change.resolution, Resolution::PendingDamage { .. })
    }));

    fs::write(source.root(), original).unwrap();
    let v3 = reconcile_tex(&v2, scan_tex(source.root(), "v3")).unwrap();
    assert_eq!(v3.snapshot.units[0].id, v1.snapshot.units[0].id);
    assert_eq!(
        v3.snapshot.units[1].section_path,
        v1.snapshot.units[1].section_path
    );
}

#[test]
fn section_path_can_break_a_near_tie_when_a_new_section_is_inserted() {
    let source = Manuscript::new(&[("main.tex", "\\section{Known place}\nabcdefghijklmnopqrst")]);
    let v1 = initialize_tex(scan_tex(source.root(), "v1")).unwrap();
    fs::write(
        source.root(),
        "\\section{Known place}\nXYcdefghijklmnopqrst\n\\section{New place}\nXbcdefghijklmnopqrst",
    )
    .unwrap();
    let v2 = reconcile_tex(&v1, scan_tex(source.root(), "v2")).unwrap();
    assert_eq!(v2.snapshot.units[1].id, v1.snapshot.units[1].id);
    assert_ne!(v2.snapshot.units[3].id, v1.snapshot.units[1].id);
    assert!(v2.latest_procedure().unwrap().changes.iter().any(|change| {
        change.after == [1] && change.rationale.contains("section paths broke a near tie")
    }));
}

#[test]
fn identical_root_headings_remain_ambiguous() {
    let source = Manuscript::new(&[("main.tex", "\\subsection{Repeated}\nBody text.")]);
    let v1 = initialize_tex(scan_tex(source.root(), "v1")).unwrap();
    assert!(v1.snapshot.units[0].section_path.is_empty());
    assert!(matches!(
        v1.snapshot.section_tree().as_slice(),
        [tojihimo::SectionEntry::Heading { unit_index: 0, .. }]
    ));
    fs::write(
        source.root(),
        "\\subsection{Repeated}\nBody text.\n\\subsection{Repeated}",
    )
    .unwrap();
    let v2 = reconcile_tex(&v1, scan_tex(source.root(), "v2")).unwrap();
    assert!(v2.snapshot.units[0].id.is_none());
    assert!(v2.snapshot.units[2].id.is_none());
    assert!(v2.latest_procedure().unwrap().changes.iter().any(|change| {
        change.after == [0, 2] && matches!(change.resolution, Resolution::Unresolved { .. })
    }));
}

#[test]
fn proof_note_carries_the_candidate_theorems_section_path() {
    let source = Manuscript::new(&[(
        "main.tex",
        "\\section{Claims}\n\\begin{theorem}Claim.\\end{theorem}\n\\section{Proofs}\n\\begin{proof}Argument.\\end{proof}",
    )]);
    let v1 = initialize_tex(scan_tex(source.root(), "v1")).unwrap();
    let notes = &v1.latest_procedure().unwrap().proof_notes;
    assert_eq!(
        notes[1].theorem_sections,
        [tojihimo::TheoremSectionEvidence {
            unit: 1,
            section_path: vec![v1.snapshot.units[0].id.clone().unwrap()],
        }]
    );
}

#[test]
fn math_in_text_arguments_has_its_own_delimiters() {
    let root = r"\documentclass{article}
\usepackage{mathtools}
\begin{document}
Inline $a+\text{value $x+\text{with \(y\)}$}+b$.

\[
  a+\textrm{value $x$}+\mbox{value \(y\)}+\hbox{value $z$}
  \tag{case $n$}
\]

\begin{align}
 a &= b+\text{with $x$}\\
 \intertext{For $y$,}
 c &= d\\
 \shortintertext{For \(z\),}
 e &= f\tag*{case $m$}
\end{align}

\[
  \begin{multlined}
     a+\text{value $x$}\\
     b
  \end{multlined}
\]
\end{document}";
    let result = Manuscript::new(&[("main.tex", root)]).result();
    assert!(result.clean, "{:?}", result.diagnostics);
    assert!(result.damaged_regions.is_empty());
    assert_eq!(result.snapshot.units.len(), 4);
    assert!(!result
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("multlined")));
}

#[test]
fn text_group_recovers_local_math_and_unknown_commands_inherit_math() {
    let root = r"\begin{document}
\[
  \text{unclosed $x}+y
\]

\[
  \unknown{not a text command $x$}
\]

\section{Following}
\end{document}";
    let result = Manuscript::new(&[("main.tex", root)]).result();
    let errors: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(
        errors,
        [
            "unclosed math, expected $",
            "expected math delimiter \\]",
            "expected math delimiter \\]",
        ]
    );
    assert!(!result.snapshot.units.last().unwrap().is_damaged());
}

#[test]
fn proof_titles_accept_reference_commands_and_keep_ambiguous_lists() {
    let root = r"\documentclass{article}
\usepackage{amsthm,hyperref,cleveref}
\newtheorem{theorem}{Theorem}
\begin{document}
\section{A section}\label{sec:a}
\begin{theorem}\label{thm:a}\label{alias:a}A.\end{theorem}
\begin{theorem}\label{thm:b}B.\end{theorem}
\begin{proof}[Proof of \Cref{thm:a}]A.\end{proof}
\begin{proof}[Proof of \Cref*{thm:a}]A.\end{proof}
\begin{proof}[Proof of \autoref{thm:a}]A.\end{proof}
\begin{proof}[Proof of \nameref{thm:a}]A.\end{proof}
\begin{proof}[Proof of \labelcref{thm:a}]A.\end{proof}
\begin{proof}[Proof on \cpageref{thm:a}]A.\end{proof}
\begin{proof}[Proof of \cref{sec:a, thm:a}]A.\end{proof}
\begin{proof}[Proof of \cref{thm:a,thm:b}]Both.\end{proof}
\begin{proof}[Proof of \cref{thm:a,alias:a}]A.\end{proof}
\begin{proof}[Proof for \cref{sec:a,missing}]None.\end{proof}
\end{document}";
    let scan = Manuscript::new(&[("main.tex", root)]).result();
    assert!(scan.clean, "{:?}", scan.diagnostics);
    let relations = scan.proof_relations();
    for relation in &relations[3..10] {
        assert_eq!(
            relation,
            &Some(ScannedProofRelation::Reference {
                label: "thm:a".into(),
                theorem: 1,
            })
        );
    }
    for (index, keys, candidates) in [
        (10, ["thm:a", "thm:b"], vec![1, 2]),
        (11, ["thm:a", "alias:a"], vec![1]),
        (12, ["sec:a", "missing"], vec![]),
    ] {
        assert_eq!(
            relations[index],
            Some(ScannedProofRelation::Unresolved {
                ref_keys: keys.map(String::from).to_vec(),
                candidate_theorems: candidates,
            })
        );
    }
}

#[test]
fn inline_paragraph_headings_preserve_theorem_and_proof_spans() {
    let theorem = r"\begin{theorem}\label{thm:a}
A statement.

\paragraph[Short]{A detail} More detail.

\subparagraph*{A subdetail} Still part of the statement.
\end{theorem}";
    let proof = r"\begin{proof}[Proof of \ref{thm:a}]
An argument.

\paragraph*{A case} End of the argument.

\subparagraph{A subcase} Still part of the proof.
\end{proof}";
    let root = format!(
        "\\documentclass{{article}}\n\\usepackage{{amsthm}}\n\\newtheorem{{theorem}}{{Theorem}}\n\\begin{{document}}\n\\section{{Start}}\n{theorem}\n{proof}\n\n\\paragraph{{Outside}} Outside text.\n\\end{{document}}"
    );
    let result = Manuscript::new(&[("main.tex", &root)]).result();
    assert!(result.clean, "{:?}", result.diagnostics);
    let snapshot = &result.snapshot;
    assert_eq!(
        snapshot
            .units
            .iter()
            .map(|unit| unit.kind)
            .collect::<Vec<_>>(),
        [
            UnitKind::Heading,
            UnitKind::Theorem,
            UnitKind::Proof,
            UnitKind::Heading,
            UnitKind::Paragraph
        ]
    );
    assert_eq!(fragments(snapshot, 1), [("main.tex", theorem)]);
    assert_eq!(fragments(snapshot, 2), [("main.tex", proof)]);
    assert!(snapshot.units[1..3]
        .iter()
        .all(|unit| unit.nested_blocks.is_empty()));
    assert!(matches!(
        result.proof_relations()[2],
        Some(ScannedProofRelation::Reference { theorem: 1, .. })
    ));
}

#[test]
fn beamer_frames_keep_nested_content_labels_and_section_paths() {
    let frame = r"\begin{frame}<1->[label={frm:main}]{A {title}}{A subtitle}
\label{frm:body}
First paragraph.

Second paragraph.
\begin{theorem}\label{thm:frame}
A statement.
\end{theorem}
\begin{proof}
An argument.
\end{proof}
\begin{figure}
\centering
A figure.
\caption{An example}\label{fig:frame}
\end{figure}

Final paragraph.
\end{frame}";
    let fragile = r"\begin{frame}[fragile,label=frm:code]{Code}
\begin{verbatim}
unclosed $ { \end{proof}
\label{fake}
\end{verbatim}
\end{frame}";
    let root = format!(
        "\\documentclass{{beamer}}\n\\begin{{document}}\n\\section{{First}}\n{frame}\n\\subsection{{Code}}\n{fragile}\n\\againframe<1>{{frm:main}}\n\\begin{{frame}}\\frametitle[Short]{{Last title}}\\framesubtitle{{Last subtitle}}End.\\end{{frame}}\n\\end{{document}}"
    );
    let manuscript = Manuscript::new(&[("main.tex", &root)]);
    let snapshot = manuscript.scan();
    assert_eq!(
        snapshot
            .units
            .iter()
            .map(|unit| unit.kind)
            .collect::<Vec<_>>(),
        [
            UnitKind::Heading,
            UnitKind::Frame,
            UnitKind::Heading,
            UnitKind::Frame,
            UnitKind::Frame
        ]
    );
    assert_eq!(fragments(&snapshot, 1), [("main.tex", frame)]);
    assert_eq!(fragments(&snapshot, 3), [("main.tex", fragile)]);
    let heading = snapshot.units[1].frame().unwrap();
    assert_eq!(heading.overlay.as_deref(), Some("1-"));
    assert_eq!(heading.options.as_deref(), Some("label={frm:main}"));
    assert_eq!(heading.title.as_deref(), Some("A {title}"));
    assert_eq!(heading.subtitle.as_deref(), Some("A subtitle"));
    assert_eq!(heading.labels, ["frm:main", "frm:body"]);
    let blocks = &snapshot.units[1].nested_blocks;
    use tojihimo::NestedBlockKind::{Figure, Paragraph, Proof, Theorem};
    assert_eq!(
        blocks.iter().map(|block| block.kind).collect::<Vec<_>>(),
        [Paragraph, Paragraph, Theorem, Proof, Figure, Paragraph]
    );
    assert_eq!(blocks[2].adjacent_proof, Some(3));
    for label in ["frm:main", "frm:body"] {
        let target = snapshot.resolve_label(label).unwrap();
        assert_eq!(target.unit_index, 1);
        assert!(target.block_path.is_empty());
    }
    assert_eq!(snapshot.resolve_label("thm:frame").unwrap().block_path, [2]);
    assert_eq!(snapshot.resolve_label("fig:frame").unwrap().block_path, [4]);
    assert_eq!(snapshot.resolve_label("frm:code").unwrap().unit_index, 3);
    assert!(snapshot.resolve_label("fake").is_none());
    assert!(snapshot.units[3].nested_blocks.is_empty());
    assert_eq!(
        snapshot.units[4].frame().unwrap().title.as_deref(),
        Some("Last title")
    );

    let preview = tojihimo::tex::preview_tex(manuscript.root(), "preview");
    assert_eq!(preview.cards[1].frame.as_ref(), Some(&heading));
    assert_eq!(preview.cards[1].section_path.len(), 1);
    assert_eq!(preview.cards[3].section_path.len(), 2);
    assert!(
        initialize_tex(manuscript.result()).unwrap().snapshot.units[1]
            .id
            .is_some()
    );
}

#[test]
fn latexdiff_roots_are_clean_and_included_diffs_are_skipped() {
    let diff = r"\documentclass{article}
%DIF PREAMBLE EXTENSION ADDED BY LATEXDIFF
\begin{document}
\begin{proof}Generated output with an unclosed proof.
\end{document}";
    let scan = Manuscript::new(&[("main.tex", diff)]).result();
    assert!(scan.clean);
    assert!(scan.is_skipped());
    assert!(scan.snapshot.units.is_empty());
    assert!(scan.snapshot.sources.is_empty());
    assert!(scan.damaged_regions.is_empty());
    assert_eq!(scan.diagnostics.len(), 1);
    assert_eq!(scan.diagnostics[0].kind, DiagnosticKind::SkippedLatexdiff);
    assert_eq!(scan.diagnostics[0].message, "latexdiff output, not scanned");
    assert_eq!(scan.diagnostics[0].severity, Severity::Info);

    let root = r"\documentclass{article}
\begin{document}
Local text.\input{diff} Continues here.

\include{fragment}

%DIF PREAMBLE in body text
More local text.
\end{document}";
    let fragment = r"\providecommand {\DIFadd} [1] {#1}
\begin{proof}Omitted.";
    let scan = Manuscript::new(&[
        ("main.tex", root),
        ("diff.tex", diff),
        ("fragment.tex", fragment),
    ])
    .result();
    assert!(scan.clean, "{:?}", scan.diagnostics);
    assert!(!scan.is_skipped());
    assert_eq!(scan.snapshot.sources.len(), 1);
    assert_eq!(scan.snapshot.units.len(), 2);
    let skipped: Vec<_> = scan
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.kind == DiagnosticKind::SkippedLatexdiff)
        .collect();
    assert_eq!(skipped.len(), 2);
    assert!(skipped[0].path.ends_with("diff.tex"));
    assert!(skipped[1].path.ends_with("fragment.tex"));
    assert!(scan.damaged_regions.is_empty());
}

#[test]
fn literal_table_environments_stay_structural_inside_a_float_and_at_top_level() {
    let root = r"\documentclass{article}
\usepackage{longtable,tabularx}
\begin{document}
\begin{table}
\begin{tabularx}{\linewidth}{X}
  A cell with $x$. \\
\end{tabularx}
\caption{A table}\label{tab:a}
\end{table}

\begin{longtable}{l}
  A cell with $y$. \\
\end{longtable}
\end{document}";
    let scan = Manuscript::new(&[("main.tex", root)]).result();
    assert!(scan.clean, "{:?}", scan.diagnostics);
    assert_eq!(scan.snapshot.units[0].kind, UnitKind::Figure);
    assert_eq!(
        scan.snapshot.units[0].figure_labels().collect::<Vec<_>>(),
        ["tab:a"]
    );
    assert_eq!(scan.snapshot.units[1].kind, UnitKind::Paragraph);
    assert!(!scan.diagnostics.iter().any(|diagnostic| {
        diagnostic.message.contains("tabularx") || diagnostic.message.contains("longtable")
    }));
}

#[test]
fn explicit_base_expands_parent_inputs_and_includes_with_exact_ranges() {
    let outer = r"前\input{../cards/leaf}後";
    let leaf = "éλ";
    let chapter = "章だけ";
    let manuscript = Manuscript::new(&[
        (
            "book/main.tex",
            "\\input{../cards/nested/outer}\n\n\\input{../cards/leaf.tex}\n\n\\include{../cards/chapter}",
        ),
        ("cards/nested/outer.tex", outer),
        ("cards/leaf.tex", leaf),
        ("cards/chapter.tex", chapter),
    ]);
    let root = manuscript.0.join("book/main.tex");
    let default = scan_tex(&root, "scan");
    assert!(!default.clean);
    assert!(default.diagnostics.iter().any(|diagnostic| {
        diagnostic.kind == DiagnosticKind::InvalidInput
            && diagnostic
                .message
                .contains("expected a literal relative TeX path")
    }));

    let options = ScanOptions {
        base: Some(manuscript.0.clone()),
    };
    let scan = scan_tex_with_options(&root, "scan", &options);
    assert!(scan.clean, "{:?}", scan.diagnostics);
    let snapshot = scan.snapshot;
    snapshot.validate().unwrap();
    assert_eq!(snapshot.path_prefix, "book");
    assert_eq!(
        snapshot
            .sources
            .iter()
            .map(|source| source.path.as_str())
            .collect::<Vec<_>>(),
        [
            "book/main.tex",
            "cards/nested/outer.tex",
            "cards/leaf.tex",
            "cards/chapter.tex"
        ]
    );
    assert_eq!(
        fragments(&snapshot, 0),
        [
            ("cards/nested/outer.tex", "前"),
            ("cards/leaf.tex", leaf),
            ("cards/nested/outer.tex", "後"),
        ]
    );
    assert_eq!(fragments(&snapshot, 1), [("cards/leaf.tex", leaf)]);
    assert_eq!(fragments(&snapshot, 2), [("cards/chapter.tex", chapter)]);
    let leaf_ranges: Vec<_> = snapshot
        .traversal
        .iter()
        .filter(|span| span.source_path == "cards/leaf.tex")
        .map(|span| span.range.clone())
        .collect();
    assert_eq!(
        leaf_ranges,
        vec![
            ByteRange {
                start: 0,
                end: leaf.len()
            };
            2
        ]
    );
    let last = &snapshot.traversal[snapshot.units[2].spans[0]];
    assert_eq!(
        last.range,
        ByteRange {
            start: 0,
            end: chapter.len()
        }
    );
}

#[test]
fn explicit_base_refuses_outside_inputs_and_root() {
    let manuscript = Manuscript::new(&[
        ("project/book/main.tex", r"\input{../../outside}"),
        ("outside.tex", "Outside."),
    ]);
    let options = ScanOptions {
        base: Some(manuscript.0.join("project")),
    };
    let scan = scan_tex_with_options(manuscript.0.join("project/book/main.tex"), "scan", &options);
    assert!(!scan.clean);
    assert_eq!(scan.snapshot.sources.len(), 1);
    assert!(scan.diagnostics.iter().any(|diagnostic| {
        diagnostic.kind == DiagnosticKind::InvalidInput
            && diagnostic.message.contains("inside the base directory")
    }));
    let error =
        initialize_tex_with_options(manuscript.0.join("outside.tex"), "v1", &options).unwrap_err();
    assert!(error.contains("inside the base directory"), "{error}");
}

#[cfg(unix)]
#[test]
fn explicit_base_refuses_symlinks_to_outside_sources() {
    let manuscript = Manuscript::new(&[
        ("project/book/main.tex", r"\input{../cards/alias}"),
        ("project/cards/inside.tex", "Inside."),
        ("outside.tex", "Outside."),
    ]);
    std::os::unix::fs::symlink(
        manuscript.0.join("outside.tex"),
        manuscript.0.join("project/cards/alias.tex"),
    )
    .unwrap();
    let options = ScanOptions {
        base: Some(manuscript.0.join("project")),
    };
    let scan = scan_tex_with_options(manuscript.0.join("project/book/main.tex"), "scan", &options);
    assert!(!scan.clean);
    assert_eq!(scan.snapshot.sources.len(), 1);
    assert!(scan.diagnostics.iter().any(|diagnostic| {
        diagnostic.kind == DiagnosticKind::InvalidInput
            && diagnostic.message.contains("inside the base directory")
    }));
}

#[test]
fn v2_reconciles_legacy_paths_and_preserves_ids_across_a_base_change() {
    let manuscript = Manuscript::new(&[
        ("book/main.tex", "\\input{part}\n\nMain text."),
        (
            "book/part.tex",
            r"\begin{theorem}A result.\begin{lemma}A claim.\end{lemma}\end{theorem}",
        ),
    ]);
    let root = manuscript.0.join("book/main.tex");
    let old = initialize_tex(scan_tex(&root, "v1")).unwrap();
    let old_json = serde_json::to_vec(&old).unwrap();
    assert!(!String::from_utf8_lossy(&old_json).contains("path_prefix"));
    let old: SourceMap = serde_json::from_slice(&old_json).unwrap();

    let local = ScanOptions {
        base: Some(manuscript.0.join("book")),
    };
    let same = initialize_tex_with_options(&root, "v1", &local).unwrap();
    assert_eq!(serde_json::to_vec(&same).unwrap(), old_json);
    let same = reconcile_tex_with_options(&old, &root, "v2", &local).unwrap();
    let default = reconcile_tex(&old, scan_tex(&root, "v2")).unwrap();
    assert_eq!(
        serde_json::to_vec(&same).unwrap(),
        serde_json::to_vec(&default).unwrap()
    );

    let workspace = ScanOptions {
        base: Some(manuscript.0.clone()),
    };
    let rebased = reconcile_tex_with_options(&old, &root, "v2", &workspace).unwrap();
    rebased.validate().unwrap();
    assert!(rebased.latest_procedure().unwrap().changes.is_empty());
    assert_eq!(
        rebased
            .snapshot
            .units
            .iter()
            .map(|unit| &unit.id)
            .collect::<Vec<_>>(),
        old.snapshot
            .units
            .iter()
            .map(|unit| &unit.id)
            .collect::<Vec<_>>()
    );
    let previous = &rebased.history.last().unwrap().snapshot;
    for snapshot in [previous, &rebased.snapshot] {
        assert_eq!(snapshot.path_prefix, "book");
        assert_eq!(snapshot.sources[0].path, "book/main.tex");
        assert_eq!(snapshot.sources[1].path, "book/part.tex");
        assert_eq!(
            snapshot.units[0].nested_blocks[0].fragments[0].source_path,
            "book/part.tex"
        );
    }

    let shrunk = reconcile_tex_with_options(&rebased, &root, "v3", &local).unwrap();
    assert_eq!(shrunk.snapshot.sources, old.snapshot.sources);
    assert_eq!(shrunk.snapshot.units, old.snapshot.units);
}

#[test]
fn yumark_uses_exact_bytes_and_keeps_body_structure_without_running_or_importing_code() {
    let text = concat!(
        "use mod missing\r\nbuiltin::abort \"stop\"\r\n\r\n...\r\n\r\n",
        "#:one 第一節\r\n",
        "段落。  \r\n続き。\r\n\r\n",
        "## Nested\r\n",
        "\\lemma:odd {\r\n",
        "\\tex_literal(\"} { {\")\r\n\r\n",
        "\\em{nested}\r\n}\r\n",
        "\\proof{\r\nFirst.\r\n\r\nSecond.\r\n}\r\n",
        "$$:eq\r\nx = x\r\n$$\r\n",
        "\\figure:plot[Title]{Body}\r\n\r\n",
        "\\embed mod missing"
    );
    let source = Manuscript::new(&[("main.yu", text)]);
    let result = scan_tex(source.0.join("main.yu"), "draft");
    assert!(result.clean, "{:?}", result.diagnostics);
    let map = initialize_tex(result).unwrap();
    map.validate().unwrap();
    let snapshot = &map.snapshot;
    assert_eq!(snapshot.sources.len(), 1);
    let reconstructed: String = snapshot
        .traversal
        .iter()
        .map(|s| &text[s.range.start..s.range.end])
        .collect();
    assert_eq!(reconstructed, text);
    use UnitKind::*;
    let units = &snapshot.units;
    assert_eq!(
        units.iter().map(|u| u.kind).collect::<Vec<_>>(),
        [Heading, Paragraph, Heading, Theorem, Proof, Paragraph, Figure, Paragraph]
    );
    assert_eq!(units[0].heading.as_ref().unwrap().labels, ["one"]);
    assert_eq!(units[3].section_path.len(), 2);
    assert_eq!(units[3].theorem_labels().collect::<Vec<_>>(), ["odd"]);
    assert_eq!(
        units[4].proof_of,
        Some(ProofRelation::AdjacentImmediatelyAfter {
            theorem_id: units[3].id.clone().unwrap()
        })
    );
    assert_eq!(units[5].annotations["tojihimo.yumark.display"], true);
    assert_eq!(units[6].figure_labels().collect::<Vec<_>>(), ["plot"]);
    assert_eq!(fragments(snapshot, 1), [("main.yu", "段落。  \r\n続き。")]);
    assert_eq!(
        fragments(snapshot, 5),
        [("main.yu", "$$:eq\r\nx = x\r\n$$")]
    );
    assert_eq!(fragments(snapshot, 7), [("main.yu", "\\embed mod missing")]);
    let mut corrupted = snapshot.clone();
    corrupted.units[0].heading.as_mut().unwrap().title = Some("other".into());
    assert!(corrupted.validate().is_err());
}

#[test]
fn yumark_reports_incomplete_blocks_and_ambiguous_or_missing_body() {
    for text in [
        "",
        "my x = 1",
        "...\ntext\n...\n",
        "...\n\\proof{\nunfinished",
        "...\n$$:tag\nx",
    ] {
        let source = Manuscript::new(&[("test.yu", text)]);
        let scan = scan_tex(source.0.join("test.yu"), "draft");
        assert!(!scan.clean, "{:?}", scan.diagnostics);
        assert_eq!(scan.diagnostics[0].kind, DiagnosticKind::Incomplete);
        scan.snapshot.validate().unwrap();
        assert_eq!(scan.snapshot.sources[0].original_text, text);
        assert!(scan.snapshot.units.iter().all(|unit| unit.is_damaged()));
    }
}
