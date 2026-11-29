//! Reconciliation timing harness, compiled only for tests.
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::{reconciliation, tex, v3};

thread_local! {
    static LEGACY: Cell<bool> = const { Cell::new(false) };
    static TIMES: RefCell<Option<BTreeMap<&'static str, Duration>>> = const { RefCell::new(None) };
}

pub(crate) fn legacy_matcher() -> bool {
    LEGACY.get()
}

pub(crate) fn with_legacy<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            LEGACY.set(self.0);
        }
    }
    let _restore = Restore(LEGACY.replace(true));
    f()
}

pub(crate) struct Timer(&'static str, Option<Instant>);

pub(crate) fn time(phase: &'static str) -> Timer {
    Timer(
        phase,
        TIMES.with_borrow(|times| times.as_ref().map(|_| Instant::now())),
    )
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(start) = self.1 {
            TIMES.with_borrow_mut(|times| {
                *times.as_mut().unwrap().entry(self.0).or_default() += start.elapsed()
            });
        }
    }
}

pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn paragraph(&mut self, words: usize) -> String {
        const SYLLABLES: &[&str] = &[
            "an", "ber", "ci", "do", "ex", "flu", "ga", "he", "in", "jo", "ka", "lu", "min", "no",
            "op", "pri", "qua", "re", "sol", "tra", "un", "val", "wi", "xe", "ya", "zo",
        ];
        let mut text = String::new();
        for i in 0..words {
            if i > 0 {
                text.push(' ');
            }
            let syllables = 1 + self.next(4);
            for _ in 0..syllables {
                text.push_str(SYLLABLES[self.next(SYLLABLES.len())]);
            }
        }
        text.push('.');
        text
    }
}

fn write_manuscripts(dir: &Path, units: usize) {
    let before = dir.join("before");
    let after = dir.join("after");
    fs::create_dir_all(&before).unwrap();
    fs::create_dir_all(&after).unwrap();
    let files = 8;
    let sections = (units / 100).min(32);
    let mut root = String::from("\\documentclass{article}\n\\begin{document}\n");
    let mut rng = Rng(0x817d_436c_57a2_dfb1);
    for file in 0..files {
        let name = format!("chapter-{file}.tex");
        writeln!(root, "\\input{{{name}}}").unwrap();
        let (mut old, mut new) = (String::new(), String::new());
        for section in (file..sections).step_by(files) {
            let heading = format!("\\section{{Part {section}}}\n\n");
            old.push_str(&heading);
            new.push_str(&heading);
            let mut moved = Vec::new();
            for _ in (section..units / 100).step_by(sections) {
                let mut rows: Vec<_> = (0..100)
                    .map(|_| {
                        let words = 9 + rng.next(13);
                        rng.paragraph(words)
                    })
                    .collect();
                let i = rng.next(91);
                rows[i + 9] = rows[i + 8].clone();
                // The smaller merge parent is a short standalone paragraph.
                rows[i + 6] = rows[i + 6]
                    .split_whitespace()
                    .take(4)
                    .collect::<Vec<_>>()
                    .join(" ");
                for text in &rows {
                    writeln!(old, "{text}\n").unwrap();
                }
                for text in &rows[..i] {
                    writeln!(new, "{text}\n").unwrap();
                }
                for text in &rows[i..i + 3] {
                    let (first, rest) = text.split_once(' ').unwrap();
                    writeln!(new, "{first} clarifies {rest}\n").unwrap();
                }
                moved.push(rows[i + 3].clone());
                let split = &rows[i + 4];
                let cut = split.len() * 3 / 4;
                let (long, short) = split[..cut]
                    .rfind(' ')
                    .map(|pos| (&split[..pos], &split[pos + 1..]))
                    .unwrap();
                writeln!(new, "{long}\n\n{short}\n").unwrap();
                writeln!(new, "{} {}\n", rows[i + 5], rows[i + 6]).unwrap();
                let replacement = rng.paragraph(12);
                let duplicate = &rows[i + 8];
                writeln!(new, "{replacement}\n\n{duplicate}\n\n{duplicate}\n").unwrap();
                for text in &rows[i + 10..] {
                    writeln!(new, "{text}\n").unwrap();
                }
            }
            for text in moved {
                writeln!(new, "{text}\n").unwrap();
            }
        }
        fs::write(before.join(&name), old).unwrap();
        fs::write(after.join(&name), new).unwrap();
    }
    root.push_str("\\end{document}\n");
    fs::write(before.join("main.tex"), &root).unwrap();
    fs::write(after.join("main.tex"), root).unwrap();
}

#[test]
#[ignore = "release-mode benchmark"]
fn benchmark_reconciliation() {
    let dir = std::env::temp_dir().join(format!("tojihimo-benchmark-{}", std::process::id()));
    struct RemoveDir(std::path::PathBuf);
    impl Drop for RemoveDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = RemoveDir(dir.clone());
    let sizes = std::env::var("TOJIHIMO_BENCH_SIZES").unwrap_or_else(|_| "1000,10000,30000".into());
    let repeats = std::env::var("TOJIHIMO_BENCH_REPEATS").map_or(1, |n| n.parse().unwrap());
    for units in sizes.split(',').map(|size| size.parse().unwrap()) {
        assert!(units >= 100 && units % 100 == 0);
        write_manuscripts(&dir, units);
        let baseline =
            reconciliation::initialize_tex(tex::scan_tex(dir.join("before/main.tex"), "baseline"))
                .unwrap();
        let map = v3::ConfirmedMap::import_v2(&baseline).unwrap();
        let saved = v3::Patch::empty(&map).unwrap();
        for _ in 0..repeats {
            TIMES.with_borrow_mut(|times| *times = Some(BTreeMap::new()));
            let start = Instant::now();
            let run = || v3::current(&map, &saved, dir.join("after/main.tex")).unwrap();
            let view = if std::env::var_os("TOJIHIMO_BENCH_LEGACY").is_some() {
                with_legacy(run)
            } else {
                run()
            };
            let elapsed = start.elapsed();
            let phases = TIMES.with_borrow_mut(|times| times.take().unwrap());
            println!(
                "{units} paragraphs + {} headings ({} bytes), {:.3} ms total",
                map.units.len() - units,
                baseline
                    .snapshot
                    .sources
                    .iter()
                    .map(|source| source.original_text.len())
                    .sum::<usize>(),
                elapsed.as_secs_f64() * 1000.0
            );
            for (phase, duration) in &phases {
                println!("  {phase:28} {:10.3} ms", duration.as_secs_f64() * 1000.0);
            }
            let measured: Duration = phases.values().sum();
            println!(
                "  {:28} {:10.3} ms",
                "other reconciliation",
                elapsed.saturating_sub(measured).as_secs_f64() * 1000.0
            );
            std::hint::black_box(view);
        }
    }
}
