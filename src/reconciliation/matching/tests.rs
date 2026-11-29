use crate::performance::{with_legacy, Rng};
use crate::reconciliation::{initialize, initialize_tex, reconcile, reconcile_tex};
use crate::reconciliation::{ScannedSnapshot, ScannedSource, ScannedUnit};
use crate::{ByteRange, SourceMap, SourceSpan, UnitKind};

use super::distance::{Alphabet, Scratch, TextProfile};
use super::{legacy, Text};

fn text(exact: &str) -> Text {
    Text {
        exact: exact.into(),
        normalized: exact
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .collect(),
        section_path: None,
    }
}

#[test]
fn pair_scores_match_at_rounded_whole_and_fragment_thresholds() {
    let mut scratch = Scratch::default();
    let mut compare = |a: &str, b: &str| {
        let a = text(a);
        let b = text(b);
        let mut alphabet = Alphabet::default();
        let a_encoded = alphabet.encode(&a.normalized);
        let b_encoded = alphabet.encode(&b.normalized);
        let a_profile = TextProfile::new(a_encoded, alphabet.size());
        let b_profile = TextProfile::new(b_encoded, alphabet.size());
        let expected = legacy::pair_scores(&a, &b);
        assert_eq!(
            a_profile.scores(&b_profile, &mut scratch),
            expected,
            "{a:?} / {b:?}",
            a = a.exact,
            b = b.exact
        );
        assert_eq!(b_profile.scores(&a_profile, &mut scratch), expected);
    };
    for len in [0, 1, 2, 3, 60, 64, 127, 128, 129, 255, 256, 257] {
        let old = "α".repeat(len);
        for distance in [len / 2, (len / 2 + 1).min(len), len.saturating_sub(1)] {
            compare(&old, &("α".repeat(len - distance) + &"β".repeat(distance)));
        }
        compare(&old, &("β".repeat(len / 2) + &old + &"γ".repeat(len)));
        compare(&old, &"α".repeat(len * 2));
    }
    // The 85% fragment cap and 25% substring threshold, including exact whole scores
    // above 50% on retained fragment edges.
    let old = "a".repeat(100);
    for len in [84, 85, 86] {
        for replaced in [len / 4, len / 4 + 1] {
            compare(&old, &("a".repeat(len - replaced) + &"b".repeat(replaced)));
        }
    }
    for replaced in [4, 5, 6] {
        compare(
            &"a".repeat(20),
            &("β".repeat(70) + &"a".repeat(20 - replaced) + &"b".repeat(replaced)),
        );
    }
}

fn scan(version: &str, rows: &[(UnitKind, String, bool)]) -> ScannedSnapshot {
    let path = "main.tex";
    let mut original_text = String::new();
    let mut units = Vec::new();
    let mut traversal = Vec::new();
    for (i, (kind, text, damaged)) in rows.iter().enumerate() {
        let start = original_text.len();
        original_text.push_str(text);
        traversal.push(SourceSpan {
            source_path: path.into(),
            range: ByteRange {
                start,
                end: original_text.len(),
            },
        });
        units.push(ScannedUnit {
            kind: *kind,
            spans: vec![i],
            proof_of: None,
            damaged: *damaged,
        });
        original_text.push_str("\n\n");
    }
    ScannedSnapshot {
        version: version.into(),
        sources: vec![ScannedSource {
            path: path.into(),
            original_text,
        }],
        traversal,
        units,
        damaged_regions: Vec::new(),
    }
}

fn compare_outputs(modern: &SourceMap, legacy: &SourceMap, case: usize) {
    assert!(
        serde_json::to_vec(modern).unwrap() == serde_json::to_vec(legacy).unwrap(),
        "case {case}\nmodern: {:#?}\nlegacy: {:#?}",
        modern.latest_procedure(),
        legacy.latest_procedure()
    );
}

#[test]
fn randomized_reconciliation_serializes_identically() {
    let mut rng = Rng(0xe8e2_349b_bc21_2acb);
    for case in 0..256 {
        let mut before: Vec<(UnitKind, String, bool)> = Vec::new();
        let mut after = Vec::new();
        let alphabet: Vec<_> = if case % 7 == 0 {
            (0..146)
                .map(|i| char::from_u32(0x4e00 + i).unwrap())
                .collect()
        } else {
            "aβ文😀".chars().collect()
        };
        for index in 0..5 + rng.next(12) {
            let kind = if rng.next(4) == 0 {
                UnitKind::Theorem
            } else {
                UnitKind::Paragraph
            };
            let len = if case % 7 == 0 {
                125 + rng.next(18)
            } else {
                1 + rng.next(26)
            };
            let chars: Vec<_> = (0..len)
                .map(|_| alphabet[rng.next(alphabet.len())])
                .collect();
            let original: String = chars.iter().collect();
            before.push((kind, original.clone(), false));
            let damaged = case % 8 == 0 && index == 0;
            match rng.next(9) {
                0 => after.push((kind, original, damaged)),
                1 => {
                    before.push((kind, original.clone(), false));
                    after.push((kind, original.clone(), damaged));
                    after.push((kind, format!(" {original} "), false));
                }
                2 if len >= 4 => {
                    let split = len * 3 / 4;
                    after.push((kind, chars[..split].iter().collect(), damaged));
                    after.push((kind, chars[split..].iter().collect(), false));
                }
                2 => after.push((kind, original, damaged)),
                3 => {
                    let fragment: String = chars[..(len / 3).max(1)].iter().rev().collect();
                    before.push((kind, fragment.clone(), false));
                    after.push((kind, format!("{original} {fragment}"), damaged));
                }
                4 => {}
                action => {
                    let edits = [len / 4, len * 3 / 10, len / 2, len / 2 + 1][action - 5];
                    let mut revised = chars;
                    for c in revised.iter_mut().take(edits) {
                        *c = if *c == 'z' { 'a' } else { 'z' };
                    }
                    after.push((kind, revised.iter().collect(), damaged));
                }
            }
        }
        after.push((UnitKind::Paragraph, format!("inserted {case}"), false));
        for i in (1..after.len()).rev() {
            after.swap(i, rng.next(i + 1));
        }
        let previous = initialize(scan("before", &before)).unwrap();
        let scanned = scan("after", &after);
        let legacy = with_legacy(|| reconcile(&previous, scanned.clone())).unwrap();
        let modern = reconcile(&previous, scanned).unwrap();
        compare_outputs(&modern, &legacy, case);
    }
}

#[test]
fn checked_in_tex_fixture_serializes_identically() {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/tex-paper");
    let previous =
        initialize_tex(crate::tex::scan_tex(fixture.join("main.tex"), "before")).unwrap();
    let target = fixture.join("results.tex");
    let legacy =
        with_legacy(|| reconcile_tex(&previous, crate::tex::scan_tex(&target, "after"))).unwrap();
    let modern = reconcile_tex(&previous, crate::tex::scan_tex(&target, "after")).unwrap();
    compare_outputs(&modern, &legacy, 0);
}

// Run the existing v2 reconciliation cases through both matchers as well as
// running them as integration tests against the production build.
mod existing_reconciliation_cases {
    mod tojihimo {
        pub use crate::*;

        pub mod reconciliation {
            pub use crate::reconciliation::{
                initialize, ScannedProofRelation, ScannedSnapshot, ScannedSource, ScannedUnit,
            };

            use crate::SourceMap;

            pub fn reconcile(
                previous: &SourceMap,
                scan: ScannedSnapshot,
            ) -> Result<SourceMap, String> {
                let legacy = crate::performance::with_legacy(|| {
                    crate::reconciliation::reconcile(previous, scan.clone())
                });
                let modern = crate::reconciliation::reconcile(previous, scan);
                match (&modern, &legacy) {
                    (Ok(modern), Ok(legacy)) => {
                        super::super::super::compare_outputs(modern, legacy, 0)
                    }
                    _ => assert_eq!(modern, legacy),
                }
                modern
            }
        }
    }

    include!("../../../tests/reconciliation.rs");
}
