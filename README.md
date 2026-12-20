# Tojihimo

Tojihimo is a Rust library for versioned JSON source maps and change
procedures for TeX and standalone Yumark manuscripts, with a command-line tool. The source-map and
change-procedure contracts use `format_version: 2`. The confirmed-map and
consumable-patch contracts use `format_version: 3`. Version 1 is rejected.
Its per-file fragments and replacement records do
not carry enough information to reconstruct traversal and correspondence
history. Regenerate the artifacts from the original manuscripts to use
version 2.

## Tracking a Yumark manuscript

Use a root file with the lowercase `.yu` extension. The Rust entry points
`tex::scan_tex` and `tex::preview_tex`, including their options variants, and
the following commands dispatch by that extension. The scanner only reads
the root source. It never runs Yulang, loads modules or follows `\embed`.

```sh
tojihimo preview main.yu draft
tojihimo init main.yu v1 first.json
tojihimo map import first.json main.map

# After editing main.yu, inspect the new v2 map or the v3 review queue.
tojihimo update main.yu v2 first.json second.json
tojihimo outline second.json --units
tojihimo patch refresh main.yu main.map main.patch
tojihimo patch current main.yu main.map main.patch
```

Use exactly one `...` line at column zero, with optional trailing whitespace.
The preamble, separator, blank lines and line endings are preserved in the
snapshot. Card ranges are half-open UTF-8 byte offsets and exclude the last
line terminator. A multiline block retains its interior line endings. For
each unit, follow its `spans` indices into `source_map.snapshot.traversal`
in the v2 published pair. Keep that pair separate from any TeX-to-Yumark
migration table. It contains the entire original source.

Write each structural block at the start of a line. The supported subset
includes the following forms.

- `#:id Title` and `## Title` through five heading levels, mapped to section
  through subparagraph.
- Paragraphs separated by blank lines or by another recognized block.
- `\theorem:key{…}`, `\lemma`, `\proposition`, `\corollary`, `\definition`,
  `\claim`, and `\proof{…}`. Nested braced contents stay with their owner.
  A following proof records adjacency to the theorem.
- `\figure`, `\table`, `\wide_figure` and `\wide_table` with a braced body.
- Display math from `$$` (optionally followed by a label) to a closing
  `$$` at the end of a line. The whole display occupies one paragraph card
  with the map annotation `tojihimo.yumark.display = true`.

This is a source outline. Other commands remain literal paragraph text.
Use one command block per line and keep its argument header together.
Generated content, arbitrary Yulang expressions and custom command semantics
require separate review. A missing or ambiguous separator, an unfinished
display or an unbalanced braced body produces an incomplete scan. Inspect
`preview` before initializing a map. Existing correspondence rules still
apply, including pending IDs for ambiguous duplicate paragraphs.

## CLI

The commands below run as written in an empty directory with `tojihimo` on
`PATH` (`cargo install --path .` from a checkout installs it). The `printf`
commands create and then edit a sample manuscript.

```sh
printf '%s\n' '\section{Results}' 'The first paragraph introduces the main result.' '' \
  'The second paragraph stays the same.' > main.tex

# Look at the units without creating a map.
tojihimo preview main.tex draft

# Create the first map.
tojihimo init main.tex v1 v1.json

# Edit the manuscript, then update. The prior file is only read.
printf '%s\n' '\section{Results}' 'The first paragraph introduces the central result.' '' \
  'The second paragraph stays the same.' > main.tex
tojihimo update main.tex v2 v1.json v2.json

# Require a clean scan and resolved identities.
tojihimo update --strict main.tex v3 v2.json v3.json

# Find the units overlapping bytes 0..60 of main.tex.
tojihimo lookup v3.json main.tex 0 60 file
tojihimo lookup v3.json main.tex 0 60 document

# Print the section tree and unit IDs from this snapshot.
tojihimo outline v3.json --units
```

The synopsis is:

```text
tojihimo [--base DIR] init ROOT VERSION OUTPUT
tojihimo [--base DIR] update [--strict] ROOT VERSION PRIOR_MAP OUTPUT
tojihimo [--base DIR] preview ROOT VERSION
tojihimo lookup MAP SOURCE START END [file|document]
tojihimo outline MAP [--units]
tojihimo map import V2 OUT
tojihimo [--base DIR] patch refresh ROOT MAP PATCH
tojihimo patch show MAP PATCH ID
tojihimo patch apply MAP PATCH ID
tojihimo [--base DIR] patch current ROOT MAP PATCH [--out FILE]
```

`VERSION` names the new snapshot. For `update`, it must be nonempty and unused
in the prior map, including its history. `--strict` precedes `ROOT`.
`update`, `lookup`, and `outline` read a published pair or a standalone
source map. `lookup` accepts half-open UTF-8 byte ranges. See [Source map](#source-map)
for the matching rules and both orders. `outline` prints headings and `\appendix`
markers in expanded document order, with indentation for nesting. Each heading
shows the number of descendant units, including subheadings. `--units` also
prints IDs for the other units, including any outside sections. Unassigned
identities are displayed as pending.

`--base DIR` sets the source boundary for `init`, `update`, `preview`,
`patch refresh`, and `patch current`. For example, from the worktree top,
`tojihimo --base . preview manuscript/main.tex draft` permits
`\input{../cards/result}` to read `cards/result.tex`. `lookup` and `outline`
read saved paths from the map. Use a base-relative source path for `lookup`
when the map was produced with a base.

The exit status is `0` on success and `1` for every failure, including usage
errors and a strict refusal. `preview` prints cards as JSON with scan
diagnostics and damaged regions, and exits with `0` even when the scan is not
clean. Check its `clean` field.

### Publication

`init` and `update` write one JSON file with two members, `source_map` and
`change_procedure`. The procedure is a copy of the one in the map's last
history entry. Each member carries its own `format_version`.

By default, `update` publishes and exits with `0` even when the scan is damaged
or a correspondence is ambiguous:

- Confirmed units have IDs.
- Damaged and ambiguous target units have unassigned (`null`) IDs.
- Affected prior IDs are pending. The procedure's `stale` lists reserve them,
  so they are not reused or silently dropped.
- Each `unresolved` or `pending_damage` change lists the available candidate
  correspondences and their rationales. The candidate list can be empty.

Exit status `0` therefore does not mean that every identity is resolved.
Inspect the procedure.

To recover pending IDs, repair the damaged TeX or edit the manuscript so that
the correspondence is no longer ambiguous (for example, remove a duplicate),
then run `update` again with the latest publication as `PRIOR_MAP`. When the
new evidence is sufficient, a `recovered` change records how the pending IDs
were resolved. Otherwise they stay pending across further updates. The CLI
has no command for entering a correspondence decision by hand.

`update --strict` requires a clean scan, no damage, an ID on every unit, and
no `unresolved` or `pending_damage` change. Resolved changes whose review
status is still `pending` are allowed. If a requirement fails, the command
prints the proposed standalone source map to standard output, with the
incoming procedure in its last history entry, prints the reason to standard
error, exits with `1`, and leaves the destination unchanged. `init` always
applies this strict policy.

The new file is written and synced under a temporary name in the destination
directory and then renamed over the destination. The destination directory
must exist. A reader that opens the file sees one complete publication. A
failure up to and including the rename leaves the manuscript, the prior map,
and an existing publication as they were. The CLI refuses an `OUTPUT` that
names the root manuscript, an attempted input, or a manuscript source of the
immediately preceding snapshot. This check follows symbolic links, including
dangling links. You can update a publication in place by using the same path
for `PRIOR_MAP` and `OUTPUT`. If the output is a symlink to the prior map,
publication replaces the target atomically and keeps the symlink. An existing
destination is overwritten when publication succeeds. There is no lock between
concurrent updates, so the last rename wins. A process killed
while writing can leave a `.tojihimo-*.tmp` file behind. The directory itself
is not synced, so durability across a power failure is not guaranteed.

## Confirmed maps and patches (v3)

In the manuscript repository, put the confirmed map (**A**) and outstanding
patch at `.tojihimo/<root-stem>.map` and `.tojihimo/<root-stem>.patch`.
Track both in Git along with `.tojihimo/.gitignore` containing `*.lock`.
Pass all paths explicitly.

```sh
tojihimo map new .tojihimo/main.map
tojihimo patch refresh main.tex .tojihimo/main.map .tojihimo/main.patch
tojihimo patch apply .tojihimo/main.map .tojihimo/main.patch --all
```

`map new` creates an empty confirmed map and refuses an existing destination.
It creates the `.tojihimo` directory and its ignore file as needed. To start
from v2, create the directory with the ignore rule and run
`tojihimo map import v2.json .tojihimo/main.map` before the first refresh.

Use an `entry_key` from the card view as `ID` in `patch show MAP PATCH ID`
or `patch apply MAP PATCH ID`. Show returns exact old and new records as JSON.
A split, merge, or replacement is one entry and any participating unit ID
finds it. Bulk apply accepts all applicable entries in one transaction.
Repeat `--kind` to select any of `add`, `delete`, `change`, `replace`,
`split`, and `merge`. Bulk apply always skips blocked entries
(`--except-blocked` is implied) and reports the applied keys and kinds,
remaining blocked keys, and count of unkeyed blocked observations.

For an ambiguous old ID, `patch show` lists blocks with observations and
correspondence candidates. Use
`patch decide MAP PATCH ID --as CANDIDATE_ID` to keep the old ID on the selected
observation. The candidate ID is the zero-based index in `candidates` of
the block retaining `ID`. Use `--new` when that old ID has one identifiable
observation to retire it without a successor and assign the observation
a fresh ID. This produces a single `replace` entry. Both decisions accept
`--by human|llm` (default `human`) and `--note TEXT`. Show and apply can then
use the old ID. Decisions cover one-to-one correspondences for confirmed
IDs from clean observations. Resolve scan damage first. The candidate
format has no survivor or inheritor selection for manual splits and merges.

Refresh creates a missing patch and replaces the outstanding work on
subsequent scans. It honors decisions before and after apply while the
exact observation with the same kind, source fragments, and occurrence is
available. It reports expired decisions on stderr. An observation without an old ID
appears in `unkeyed`.

- The map stores ordered units, exact text fragments with their source
  names, content hashes, headings and frames, proof links, annotations,
  and lineage. Nested block offsets are half-open UTF-8 byte ranges into
  the concatenated unit text. Split parents stay on children.
  `retired` reserves removed IDs, and `merged_into` links retired merge
  members to their immediate successors. Import carries forward retired
  IDs and merge links from v2 history along with the current units and
  proof decisions. Import requires assigned units with no
  pending IDs. Version 2 commands continue to use their own format and
  counter-based IDs.
- The patch binds to SHA-256 of A's compact JSON with lexicographically
  sorted object keys. Each entry records the prior IDs and hashes, the exact
  replacement records, and the first output's predecessor in C's order.
  `target_order` supplies the predecessor of every output, including later
  split children. Show lists these predecessors in `after_anchors`. Apply
  places outputs after the nearest settled predecessor, walking past outputs
  whose placement is pending. The final order is
  independent of application order. Proof links or split parents can name an
  ID whose entry is still pending in a partially applied map.
- Refresh composes A with applicable entries and uses that result as the
  reconciliation baseline. Pending observations carry last-known text
  and order into later scans, including when an unaccepted addition becomes
  blocked. The scanner produces **C**, a positional v2 snapshot in memory,
  and refresh generates a new patch against A. Version 3 allocates IDs
  with OS randomness in the existing `p-` plus 12 hex digit format and
  skips live, pending, and retired IDs. Safely matched units keep their IDs.
- The old side of v3 reconciliation supplies text, order, and source names.
  When a scan is damaged, unique clean exact matches can still retain IDs.
  Other prior identities remain pending until there is sufficient clean
  evidence. The v2 updater's projection from old physical ranges is
  available only with a v2 baseline. The confirmed map derives its section
  tree from its ordered headings. Standalone Appendix markers, full file
  texts, byte positions, and occurrence-specific scan evidence are in C.
- `patch current` prints C and its reconciliation procedure, with card
  statuses in document order and a separate `missing` list for prior
  units without a current assigned occurrence. Each card includes its
  source positions and section path. Its `unit_index` addresses the
  snapshot unit's nested blocks, proof link, and scan annotations.
  Scan diagnostics and damaged regions are in the procedure. The view
  includes the patch derived from that scan. When a card's
  `matches_saved_patch` is true, its entry key addresses the same diff in
  the saved patch. Refresh before using CLI show or apply on a changed
  draft entry. The view is transient unless `--out FILE` is requested.
  That atomic export is a derived artifact. Reading can also finish an
  interrupted apply.
- Refresh, decide, and apply use the OS lock on `MAP.lock`, which the OS
  releases when the process exits. Apply publishes the patch first with
  the new base hash and a replay record, then publishes the map. Each
  staged file is synced before publication and its parent directory is
  synced where supported. If apply stops between publications, the next
  command rolls the map forward after verifying both hashes. Repeating
  apply on an ID from the recorded transaction is a no-op. An unrelated
  base-hash mismatch remains an error.

The library exposes these operations as `v3::{reconcile, diff, apply,
apply_all, compose, decide, recover, refresh, show, current}`. `v3::Reconciled::from_v2` adapts a
v2 reconciliation with its evidence. Use `reconcile_with_options`,
`refresh_with_options`, or `current_with_options` to supply `tex::ScanOptions`.
`decide`, `apply`, and `apply_all` use the saved patch directly. Use the view's
in-memory patch with `v3::show` when inspecting unsaved scan results.

Confirmed maps and patches store the root directory's `path_prefix` relative
to their own source base. An omitted prefix means the root directory was the
base. Refresh translates the confirmed and pending source paths into the scan's
coordinates before matching. A patch still binds to the original confirmed
map's hash. Applying it stores the patch's prefix and normalizes the confirmed
map's paths, including when `apply --all` accepts only a base change.

## Library examples

The examples use `tojihimo` and `serde_json` as dependencies. Each one is a
complete program that reads `main.tex` in the current directory. Run the
initial-map example first, edit the manuscript as desired, and then run the
update example. Scanning and reconciliation never write to the manuscript or
modify the previous map. The publication functions replace whatever file the
caller names, without the CLI's check against manuscript paths.

### Create the first map

`initialize_tex` also accepts a damaged scan and assigns IDs to its units.
`publish_confirmed` refuses to publish such a map.

```rust
use std::error::Error;
use tojihimo::{publication::publish_confirmed, reconciliation::initialize_tex, tex::scan_tex};

fn main() -> Result<(), Box<dyn Error>> {
    let scan = scan_tex("main.tex", "v1");
    if !scan.clean {
        for diagnostic in &scan.diagnostics {
            eprintln!("{diagnostic}");
        }
    }
    let map = initialize_tex(scan)?;
    publish_confirmed(&map, "publication.json")?;
    Ok(())
}
```

Here `v1` is a snapshot version chosen by the caller. It is unrelated to
`format_version`.

### Preview a manuscript

A preview is a scan alone. It needs no map and returns cards without
permanent IDs. Each card exposes the same `nested_blocks` tree as a source
map. The fragment indices refer to the card's own `spans` array.

```rust
use tojihimo::tex::preview_tex;

fn main() {
    let preview = preview_tex("main.tex", "draft");
    for diagnostic in &preview.diagnostics {
        eprintln!("{diagnostic}");
    }
    for card in &preview.cards {
        println!(
            "{:?}, damaged: {}: {:?}",
            card.kind,
            card.damage.is_some(),
            card.text
        );
    }
}
```

### Update a map

This reads `publication.json`, scans the current files, and atomically
replaces the publication with the new map and its change procedure. Every
snapshot version must be new within the map. A damaged scan can still be
reconciled and published by `publish_map`. Affected identities stay pending,
so review the procedure before relying on it. Use `publish_confirmed` for the
strict policy.

```rust
use std::{error::Error, fs};
use tojihimo::publication::{publish_map, PublishedPair};
use tojihimo::{reconciliation::reconcile_tex, tex::scan_tex};

fn main() -> Result<(), Box<dyn Error>> {
    let previous: PublishedPair = serde_json::from_slice(&fs::read("publication.json")?)?;
    previous.validate()?;
    // This validates the previous map and the result.
    let map = reconcile_tex(&previous.source_map, scan_tex("main.tex", "v2"))?;
    let procedure = map.latest_procedure().ok_or("missing history")?;
    for change in &procedure.changes {
        println!("{:?}: {}", change.resolution, change.rationale);
    }
    publish_map(&map, "publication.json")?;
    Ok(())
}
```

Both publication functions reject a map without an incoming procedure and a
procedure containing a `rejected` change.

## Scanning a manuscript

Use `tojihimo::tex::scan_tex(root, version)` to read a UTF-8 manuscript.
It returns a `ScanResult` with a version 2 `Snapshot`, diagnostics, damaged
regions, and a `clean` flag. The snapshot's units have unassigned
permanent IDs. A scan reads files without invoking TeX or writing to the
manuscript. To set a base, pass `&tex::ScanOptions { base: Some(dir.into()) }`
to `tex::scan_tex_with_options` or `tex::preview_tex_with_options`. Pass the
resulting scan to `reconciliation::initialize_tex` or `reconciliation::reconcile_tex`,
or scan and reconcile in one call with their `_with_options` variants.

- The root file's directory is the working directory for literal relative
  input paths. The scanner follows braced `\input{path}` and `\include{path}`
  and bare `\input path`. It adds `.tex` when the path has no extension.
  This rule also applies to commands in included files. By default, the
  root directory is the source boundary and `..` is rejected. With a base,
  `..` is allowed and the root and every input must resolve inside the base
  after resolving symlinks and parent components. Each occurrence is
  traversed in place. `\input` can continue the current
  unit in another file, including inside TikZ. `\include` is an outer-level
  boundary and may contain `\input`. Nested `\include` is kept opaque.
  Successful input commands are omitted from the expanded traversal.
  Scanned files keep their original text in `sources`. A generated latexdiff
  file with a preamble marker such as `%DIF PREAMBLE` or
  `\providecommand{\DIFadd}` is skipped with the informational diagnostic
  “latexdiff output, not scanned”. A skipped root gives a clean, empty
  preview and `ScanResult::is_skipped()` returns true. CLI `init` and
  `update` refuse to publish for that root. An input or included diff is
  skipped in place while the containing manuscript continues to scan.
- Units in the document body (or a body-only fragment) are paragraphs,
  theorem-like environments, proofs, figures, headings, and Beamer frames.
  Fragments preserve exact source bytes, including line endings. Paragraphs
  end at blank lines, outer-level `\par`, headings, and unit boundaries.
  Comments, brace groups,
  inline math (`$...$` and `\(...\)`), display math (`$$...$$`, `\[...\]`,
  and environments such as `equation`, `align`, `gather`, `multline`, and
  `eqnarray`), list environments, and tables such as `tabularx` and
  `longtable` shield internal blank lines.
  Known text-mode commands such as `\text`, `\textrm`, `\emph`, `\mbox`,
  `\hbox`, `\vbox`, `\vtop`, `\intertext`, `\shortintertext`, and `\tag`
  track math delimiters separately inside their braced text arguments.
  The closing brace restores the enclosing delimiter state. An unmatched
  delimiter in that argument is reported locally. Unknown commands inherit
  the surrounding delimiter state.
- Display math has no unit kind of its own. It belongs to a `paragraph` unit.
  Without a blank line before it, a display joins the preceding prose. Without
  a blank line after it, following prose joins the same paragraph. A display
  with blank lines both before and after it forms a `paragraph` unit by itself.
- A list, `abstract`, or `thebibliography` is paragraph content, and its
  internal blank lines do not split it. A whole `thebibliography` environment,
  with all its entries, therefore lies in one `paragraph` unit: its own unit
  when blank lines surround it, or shared with adjacent prose otherwise.
  `\bibitem` creates no unit, even after a blank line. A blank-line-separated
  `\bibliography{...}` is an ordinary paragraph.
- Built-in theorem-like environments are `theorem`, `lemma`, `proposition`,
  `corollary`, `definition`, `remark`, `example`, `conjecture`, and
  `axiom`. Literal `\newtheorem` declarations before the document add names.
  A theorem-like environment or `proof` forms its own unit at the outer
  document level. Within a tracked environment, closed theorem-like
  environments and proofs form a tree inside the same unit. The containing
  unit keeps its full byte ranges and one permanent ID. Inner blocks can
  span `\input` files. A theorem-like inner block records an adjacency
  link to the next sibling if that sibling is a proof and only whitespace or
  comments intervene in the expanded text.
  Within a tracked environment, `\paragraph` and `\subparagraph` and
  their titles stay in the enclosing source range as inline text.
- Outer-level `figure`, `figure*`, `table`, and `table*` each form a
  `figure` unit. The serialized `figure` kind is an additive value in format
  version 2. A `tikzpicture` or `tikzcd` inside a float, paragraph, or math
  stays in that unit. At the outer level, either diagram forms a `figure`
  when it is the sole content between paragraph or block boundaries. A
  `center` containing just one such diagram follows the same rule and
  includes the wrapper in its range. TikZ code is opaque and internal blank
  lines stay within the diagram. The scanner reads literal `\input` and `\label` in
  diagrams outside skipped conditional branches and macro definitions.
- An outer `\begin{frame}...\end{frame}` forms one `frame` unit, an
  additive kind in version 2. The scanner reads optional `<overlay>` and
  `[options]` and the literal `{title}{subtitle}` groups or direct
  `\frametitle` and `\framesubtitle` commands. Frame labels come from
  `[label=...]` and direct `\label` declarations. Paragraphs, theorem-like
  environments, proofs, and figures appear as nested blocks within the
  frame. A fragile frame keeps its body opaque and exposes only metadata
  parsed in its opening arguments. `\againframe` is opaque. Document-level
  section commands still organize the section tree. The `\frame{...}`
  command remains ordinary typesetting content.
- Outer-level `\part` through `\subparagraph` each form a `heading` unit, including
  starred forms. The heading owns the exact optional short title, required
  title, and any immediately following literal `\label` declarations.
  Whitespace and comments may intervene. Labels follow expanded input order.
  An outer-level `\appendix` marks the start of appendix numbering in the
  section tree without creating a unit.
- Other syntax is kept as opaque typesetting detail. Unknown environments and
  commands, macro definitions, and conditional branches get informational
  diagnostics where encountered. Familiar typesetting commands and TikZ code
  can pass through silently. Only known TeX conditionals and names declared
  with literal `\newif` are skipped through `\fi`. The math symbol `\iff`
  is ordinary content. Verbatim-like environments and inline `\verb` are
  skipped lexically, preserving their bytes. `\url` and the URL argument of
  `\href` can contain literal `%` and `#`.

Nonliteral input filenames and category-code changes that can affect lexing
are warnings. Errors cover unreadable files, invalid UTF-8, input paths that
leave the source boundary, input cycles, scan limits, and incomplete
recognized structure such as unclosed braces, math, or outer environments. An unreadable
root yields an empty snapshot and a diagnostic at byte zero.

For a live preview, the scanner continues after a local error. A missing input
is skipped. Unclosed braces can recover at the next paragraph boundary.
A heading with an unclosed argument remains visible as a damaged unit, with
an absent title if the required argument could not be read. A later line-start
heading, `\appendix`, `\par`, or `\end` can also bound the damage.
An unclosed tracked environment can end at a blank-line-separated heading
from `\part` through `\subsubsection` outside a frame, the end of the
document, or EOF.
A later theorem or proof can also become
its own unit when an earlier outer environment never closes. If the outer
environment closes but an inner environment remains open, the scanner warns
at the inner opener and marks the containing unit as damaged.

An unterminated verbatim-like environment or skipped conditional produces a
warning at its opener and a damaged region covering the skipped text from that
opener. A verbatim-like environment skips to the end of its file. A conditional
skips to the end of the enclosing `\include`d file or the end of the expanded
document, including text after an `\input` that contains the opener. Default
updates keep affected IDs pending, and `update --strict` leaves the existing
publication intact.

Each diagnostic gives its severity, path, and zero-based, half-open UTF-8
byte range. A scan is clean when its diagnostics, if any, are all informational.
Incomplete structures create damaged regions even when reported as warnings.
Each damaged region contains the ordered physical source fragments affected by
recovery and an index into `diagnostics`. On units, `Unit::is_damaged` flags an
overlap in traversal order, and `Unit::damage` returns references into the scan
result's `damaged_regions`. Use the whole `ScanResult` when serving these
references to a reader.

`Unit::theorem_labels` and `Unit::figure_labels` return the literal `\label`
keys owned directly by a scanned theorem or figure. The scanner records
them in the `tojihimo.tex.theorem_labels` and `tojihimo.tex.figure_labels`
annotations. Nested blocks record their own labels. For a literal
`\ref{key}`, `Snapshot::resolve_label("key")` returns the containing unit
index, its ID when assigned, and the child-index path to the block. An
empty path addresses a label on the unit itself. `Snapshot::label_targets`
returns all recorded declarations, including duplicates.
`Unit::proof_hints` returns the ordered keys from `\ref`, `\cref`, `\Cref`,
`\autoref`, `\nameref`, `\labelcref`, `\cpageref`, and `\Cpageref` in a
proof's optional title. These commands accept a trailing star in the
scanner, and the cleveref commands accept comma-separated keys.
The hints also record the index of the immediately preceding theorem when
only whitespace and comments intervene in expanded document order. The gap
can cross a literal `\input` boundary. A paragraph, another proof, an
`\include` boundary, a standalone `\label`, or an opaque command interrupts
adjacency. The scanner preserves these records in the
`tojihimo.tex.proof_hints` annotation.

`ScanResult::proof_relations` matches proof-title keys against theorem
labels throughout the expanded document, including nested theorem-like
blocks, later units, and other files. A reference resolves when all matching
keys name the same theorem or inner block, each matching label was declared
once, and neither containing unit is damaged. In a comma-separated reference,
at most one distinct key may match a theorem label, including when two keys
are aliases for the same theorem. The first matching key is
recorded as the basis. Keys absent from the theorem index remain in the
proof hints. A repeated input contributes each label declaration again,
even when declarations share a physical source range or belong to one block.
Duplicated labels and references to different blocks leave the link unresolved
with the distinct containing unit indices. When a title has no explicit
references and both units are undamaged, the scanner selects the immediately
preceding theorem. A title whose references cannot be resolved leaves both the
reference candidates and any adjacent theorem as evidence.

The raw scan has no permanent IDs. Its `proof_of` and proof notes expose
candidates by unit index. Proof notes also list the nearest candidates in
document order.

## Source map

A source map contains the current `snapshot` and a `history` array. Each
snapshot has a nonempty, opaque `version` and stores the complete
`original_text` for every source, including its original line endings.
Source paths are unique, nonempty, case-sensitive paths relative to the base,
with `/` separators and no `.` or `..` components. The optional `path_prefix`
is the root directory's path relative to that base. An empty or omitted prefix
means source paths are relative to the root directory. Reconciliation translates
current and historical paths when the base changes, preserving byte ranges and
IDs. Reconciliation fails if a stored path would fall outside the requested base.

- `traversal` lists source-range occurrences in document order. Each entry
  names its `source_path` and a zero-based, half-open UTF-8 byte `range`
  into that file's text. Both endpoints must be character boundaries.
  Empty ranges are allowed. A repeated input can contribute the same
  physical range at multiple traversal positions. Traversal entries can
  also record material outside tracked units.
- `units` lists paragraphs, theorems, proofs, figures, headings, and frames in order of their
  first traversal occurrence. Each unit's `spans` are strictly increasing,
  zero-based indices into `traversal`. A span occurrence belongs to at
  most one unit. A unit can span files and can contain repeated occurrences
  of the same physical range. An assigned `id` is unique within the
  snapshot and has the form `p-` followed by 12 lowercase hexadecimal
  digits. A null or absent `id` records unresolved identity.
- Each source's `range_index` maps exactly the physical ranges used by
  units in that file to their assigned IDs. Entries are sorted by
  `(start, end)`, and each entry's `ids` are sorted and deduplicated.
  An empty ID list means the range belongs only to unresolved units.
  `Source::ids_at` performs exact-range lookup, and
  `Snapshot::unit_by_id` finds the unit and its ordered spans.
- Lookup works in both orders. From an ID, call `Snapshot::unit_by_id`,
  then read `snapshot.traversal[position]` for each `position` in the unit's
  `spans`; this yields paths and byte ranges in document order. From a
  physical location, select the `Source` by path and call `ids_at` with the
  exact range; this yields sorted IDs. `ids_at` does not search for
  containing or overlapping ranges. It returns `None` for an unindexed range
  and an empty list for a range used only by unresolved units. Both lookups
  apply to the one snapshot being queried.
- `Snapshot::lookup`, and the `lookup` command, find every tracked span
  occurrence overlapping a half-open UTF-8 byte range in one source file.
  Equal offsets query a point, which includes a span starting there and
  excludes a nonempty span ending there. Both endpoints must be character
  boundaries. Each match gives `unit_index`, `kind`, `traversal_index`, `id` (null
  while pending), `span`, and the position of that span within its unit
  (`unit_span_index`). It also includes the unit's `section_path` and any
  `heading` or `nested_blocks` metadata. A repeated input yields one match per occurrence. `LookupOrder::FileSource` (`file`) sorts by physical start and
  end offsets, breaking ties in document order.
  `LookupOrder::ExpandedDocument` (`document`, the CLI default) sorts by
  position in the expanded traversal. The command queries the current
  snapshot.
- Each unit's `content_hash` is `sha256:` followed by 64 lowercase
  hexadecimal digits. Hash the exact source bytes from its spans in
  traversal order, with no separators, path names, or text normalization.
  Repeated occurrences contribute their bytes each time.
  `ContentHash::of_fragments` computes this digest.
- `split_parent` records the prior ID for a newly identified split child.
  This field stays with the child across snapshots and may refer to a
  historical ID. In a split, one child retains the original ID. A merge
  retains one participating ID, and the resulting snapshot lists each
  retired ID and its surviving ID in `merge_successors`. Earlier merge
  records remain in the historical snapshots where the merges occurred.

### Sections

A `heading` unit has a `heading` record with `level` (`part`, `chapter`,
`section`, `subsection`, `subsubsection`, `paragraph`, or `subparagraph`),
`starred`, `short_title`, `title`, and `labels`. Titles preserve the exact
UTF-8 contents between their delimiters, including TeX commands and comments.
The unit's spans cover the heading command, arguments, and attached labels in
expanded source order. Heading labels participate in `Snapshot::label_targets`
and `Snapshot::resolve_label`.

Each unit's `section_path` lists assigned enclosing heading IDs, outermost
first. An omitted path is empty. A heading's path excludes itself. Each heading nests under the nearest
open heading of a higher level, or sits at the root when none is open. Level
gaps need no synthetic headings. Units before the first heading have empty
paths. Pending headings stay in the tree, and their IDs are omitted from the
stored paths until assigned. The snapshot's `appendix_markers` are traversal
indices of literal `\appendix` occurrences. All subsequent headings are in
the appendix. The marker leaves the current hierarchy intact.

`Snapshot::section_tree()` returns heading nodes, other units, and appendix
markers in expanded order. `Snapshot::section_path(unit_index)`, lookup hits,
and preview cards describe the path with each ancestor's ID, level, and title.
An unassigned ancestor has a null ID. Preview scans without a prior map, so
all heading IDs in a preview are null. Snapshot validation checks that
stored paths agree with the heading levels, markers, and traversal order.

### Nested blocks

A theorem, proof, figure, or frame unit can carry the optional version 2
`nested_blocks` field. Each node has an `environment` name, a `kind`
(`theorem` or `proof`, with `figure` and `paragraph` also supported in
frames), an optional `title` containing the exact text
inside the title brackets, and its directly owned `labels` in declaration
order. Repeated labels are retained. A node's `fragments` cover the full
environment from its opening command through its closing command, or the
content range for a paragraph, in expanded order. Each fragment gives a `source_path`, a half-open UTF-8 byte
`range`, and a zero-based `span_index` into the containing unit's
`spans`. This index distinguishes repeated occurrences of the same bytes.

The Rust API exposes the tree through each node's `children` list. In JSON,
`nested_blocks` lists nodes in depth-first document order and each record
gives its zero-based `depth`. A node at depth 1 belongs to the preceding
node at depth 0. This encoding keeps the JSON nesting level independent
of the TeX nesting level. A block path uses zero-based sibling indices.
For example, `[1, 0]` addresses the first child of the second root block.
`adjacent_proof`, when present on a theorem-like block, points to the
following proof by its index in the same sibling list. Validation checks
depth, fragment boundaries and order, child containment, sibling overlap,
and adjacency. The outer unit's existing content hash covers the nested
text. Reconciliation carries the newly scanned tree into each new snapshot.

`Unit::frame()` returns the exact frame arguments and its directly owned
labels from the `tojihimo.tex.frame` annotation. Preview and lookup
include this metadata as `frame`. Label lookup returns the frame as owner
and a block path when a label is inside a nested environment.

### Proofs

A top-level proof has its own ID, spans, and hash. The optional `proof_of`
object records the basis for a theorem relation.

- `adjacent` names an undamaged theorem by `theorem_id` when it immediately
  precedes an undamaged proof in expanded order. Each theorem can receive one
  adjacency link. The first qualifying proof in document order takes it.
- `reference` records the `label` key and `theorem_id` when a reference in
  the proof's optional argument resolves unambiguously to the theorem's
  TeX label. The theorem can be elsewhere in the document or in another
  input file.
- `nested_reference` records the `label` key, the containing `unit_id`, and
  the `block_path` to a nested theorem-like environment.
- `decided` records a `theorem_id`, `decided_by` (`human` or `llm`), and
  a free-text `rationale` for a reviewed link. Give the decision its own
  snapshot version to keep the earlier evidence and the decision in history.
- `unresolved` preserves available `ref_keys` and `candidate_theorems`,
  a sorted list of distinct unit indices in this snapshot. Either list
  may be empty. Candidates can include units with nested theorems and units
  whose permanent identities are unresolved.

Producers should record `unresolved` when they assess a relation and
cannot establish its target. Omit `proof_of` for unassessed proofs.
Validation checks the stored basis, order, and theorem references.
Resolving TeX labels and capturing other unit-local label declarations
belong to the scanner.

### Per-unit extensions

The optional `annotations` object holds namespaced keys and JSON values.
Consumers preserve unfamiliar entries as opaque data and can ignore them
when interpreting core fields. New optional annotations can be added
within version 2. An annotation can version its own payload. Changes to
required fields, core semantics, or the digest algorithm require a new
format version. This provides space for a later per-ID Lean annotation
with a verified text hash, dependent definitions, a Lean declaration and
version, a verdict, and a needs-review state.

## Change procedure and history

A procedure names the `base_version` and `target_version` of the two
snapshots that supply its source ranges and exact before and after text.
Each change has ordered, zero-based unit indices in `before` and `after`,
a `rationale`, `review_status`, and `resolution`.

- `resolved` has a `kind` of `retain`, `move`, `edit`, `move_and_edit`,
  `split`, `merge`, `insert`, or `delete`. The kind defines the allowed
  reference counts and ID relationships. `retain` records the evidence for
  an unchanged unit whose identity needed the section tie-break. Insertions
  have an empty `before` and deletions have an empty `after`.
- `unresolved` keeps target identities unassigned and review `pending`.
  Each candidate gives alternative `before` and `after` references
  within the change and explains its rationale. An empty candidate list
  records an unresolved change with no plausible correspondence. When a prior
  ID is pending, `stale` lists its ID, version, and unit index using the same
  records as `pending_damage`. Candidates refer to the immediate base via
  `before` and to earlier snapshots via `stale_ids`. An omitted
  `stale_ids` means the candidate uses only immediate-base units.
- `superseded_observation` records a prior unassigned observation that the
  new scan replaces. The change lists the old unit in `before` and has an
  empty `after`. Its pending permanent ID, if any, is accounted for in its
  own unresolved, pending-damage, or recovery record.
- Review status records `pending`, `approved`, or `rejected`. A procedure
  records proposals and judgments for readers. It does not authorize
  edits to source files.

### Informational proof notes

Use `Snapshot::proof_notes` on the target snapshot to populate a
procedure's optional `proof_notes` array. It reports each theorem-like
unit without a linked proof, each proof unit without a resolved target, and each
`conflict` where the winning explicit reference points away from an undamaged
adjacent theorem. In a conflict, `unit` names the proof, `adjacent` names its
neighbor, and `recorded_candidates` contains the reference target's unit index.
For a nested target, the proof's `nested_reference` relation identifies the
block within that unit. Inner adjacency remains in `nested_blocks` metadata.
The notes are informational.

Notes are listed in document order. All unit references in a note are
indices in the target snapshot. Each note includes available reference
keys, an immediate neighboring candidate when present, and the nearest
candidate on either side in source order. It also lists candidates
recorded in unresolved proof relations. Theorem notes collect reference
keys from nearby or explicitly suggested unlinked proofs. A proof note's
optional `theorem_sections` lists the target unit index and assigned heading
IDs for candidates with a section path. Readers can use the hints to make a
decision.

### History and validation

Each history entry stores an earlier snapshot and the outgoing procedure
from it to the next snapshot, with the current snapshot at the end.
Versions are distinct. This retains the text, candidates, decisions, and
rationales needed to revisit a correspondence.

Deserialize through Serde, then call `SourceMap::validate` for a map or
`ChangeProcedure::validate(base, target)` for a standalone procedure.
Validation checks ranges, hashes, the reverse index, lineage, and
references. Any unit omitted from the procedure must have the same
assigned ID, kind, and content hash on both sides. Unknown core fields
are rejected during deserialization. The fixtures and contract tests
show repeated inputs, multi-file units, split and merge history,
ambiguity, and a proof in a separate input file.

## Reconciliation

Use `reconciliation::reconcile(&previous, scanned)` to produce an updated
source map. `ScannedSnapshot` takes the current full source texts, traversal,
unit kinds and spans, proof evidence by unit index, and damaged regions.
The last history entry contains the exact predecessor and its outgoing
change procedure. Use `reconciliation::initialize(scanned)` for a first map.
It assigns an ID to every occurrence, including damaged ones, records
insertions from an empty predecessor named `initial`, and reserves that
version name for the predecessor. Newly allocated IDs skip all IDs in the
map's history. IDs come from a counter starting at `p-000000000001`, not
from content or randomness, so a first map numbers units in document order.
Each repeated input occurrence gets its own ID. Two updates made
independently from the same map can assign the same new ID to different
units. On an update, a confirmed one-to-one match keeps its ID, a split or
merge follows the lineage rules above, a confirmed insertion gets a new ID,
and unresolved or damaged target units get none.

Pass the result of `scan_tex` to `reconciliation::initialize_tex` or
`reconciliation::reconcile_tex`. These functions preserve traversal order,
repeated input occurrences, and scanner annotations. A unique title reference
takes precedence over adjacency. Without a title reference, they resolve
adjacency when both units are undamaged and the theorem has an assigned ID.
When explicit reference evidence is ambiguous or unresolved, the relation
stays unresolved and includes any adjacent theorem among its candidates.

Units are compared only with units of the same kind. An assigned unit whose
exact text occurs only once per kind on each side keeps its ID when the scan
is clean at the match. For the remaining units,
matching uses Unicode-scalar Levenshtein distance after trimming and
collapsing whitespace. Whole-text distance is divided by the longer text
length. For potential fragments up to 85% of the larger text's length, the
transport cost can also use distance to the best substring, divided by
the smaller length, plus 25 percentage points. Transport uses normalized
length as mass, with one unit of mass for empty text. It minimizes the
cost of transporting mass or leaving it unmatched, with insertion and
deletion together costing 45% per unit of mass.

Candidates are kept through 50% cost; only pairs below 45% can carry mass.
A one-to-one match requires at most 30% whole-text distance and transported
mass covering at least 70% of each side. Every competing pair that shares
either unit must carry no mass and trail by more than five percentage points
in both cost and whole-text distance. As a tie-break, a pair with the same
nonempty section path can win a near tie when a competing match belongs to a
different section. The competing costs and whole-text distances must both be
within five points, and the pair must win at both endpoints and still meet the
one-to-one distance and coverage thresholds. Confidently reconciled headings
can supply section evidence for descendants in the same update. The procedure
records when the hint is used.

A split or merge requires at most 30%
distance between the single unit and the combined fragments, at least 70%
transport coverage of the single unit and of each fragment, and a
participant whose supported share leads by more than five percentage points
of the single unit's mass. A group within 50% combined distance whose total
sizes agree to at least 70% is offered as a candidate when it cannot be
confirmed. Distances are rounded to the nearest hundredth of a
percentage point. These defaults are heuristics tested with synthetic
records. Moves are recorded for source-path changes and relative order
inversions among confirmed one-to-one units. Byte offsets can also shift as
a consequence of nearby edits.

The matcher indexes the remaining units by kind and visits pairs in the
same order as a full scan. A length difference and the surplus character
counts give lower bounds on whole-text distance. For fragment matching,
the smaller unit's surplus is measured against all characters in the larger
unit, which bounds the distance to any substring. Characters can share
count buckets, which can only weaken these bounds. Rejection accounts for
the same integer rounding and checks both routes to the candidate threshold.
Exact distances use bit-parallel Levenshtein dynamic programming with an
early exit when the remaining characters cannot reach the threshold. A
retained fragment candidate still gets its exact whole-text score for
comparison with competing pairs.

Transport solves each connected component of eligible edges independently,
keeping the original source and edge order within the component to
preserve tied flows. Split and merge checks compare the same joined texts
with and without spaces after checking the required size coverage. Pairs
can qualify across arbitrarily distant sections, and section evidence can
still break eligible near ties. See the
[handoff benchmark](docs/handoff.md#照合の性能) for timings and reproduction.

A reviewed `decided` link takes precedence over automatic links when both
the theorem and proof have confirmed one-to-one continuations. It retains its
author and rationale. If the decided theorem has no direct continuation, a
resolved title reference can supply the link. Otherwise the relation stays
unresolved with the available candidates. The original decision remains
visible in history.

### Damaged scans

The optional `damaged_regions` array records byte ranges in the target
snapshot. For a generic `ScannedSnapshot`, a unit is damaged if its scanner
flag is set or any span overlaps a damaged range. For a TeX scan, damage
follows the scanner's occurrence-specific unit annotations, so repeated
input of the same bytes can still have a clean occurrence.

The TeX adapter records the scan's diagnostics and grouped, ordered damage
fragments in the incoming procedure's optional `tex_scan` field.
`Unit::damage` indexes into `tex_scan.damaged_regions`, whose entries index
into `tex_scan.diagnostics`. `ScanDiagnostics::is_clean` reports whether
every diagnostic is informational.

The reconciler projects damaged ranges back to earlier source text using
unchanged prefixes, suffixes, and unique lines as anchors. A gap between
anchors can protect a wider range when the scanner cannot localize a match.
Exact text inside an unparsed region can also protect a unit that moved
between files. A TeX scan with warnings or errors also keeps prior units from
unvisited files pending, including when the root itself could not be read.
Damaged target units can appear as candidates and have unassigned IDs on
updates.

- `pending_damage` records unassigned observations and reserves affected
  prior IDs. Each `stale` entry names the ID, version, and unit index of
  its last assigned snapshot. A candidate can refer to the immediate base
  through `before` and to an earlier stale ID through `stale_ids`.
  An ID can stay pending even when the scanner emits no corresponding unit.
- `recovered` resolves one or more IDs pending from damage or ambiguous
  correspondence using clean evidence.
  Its `stale` entries name the earlier snapshots and its `kind` is
  `restore`, `split`, `merge`, or `delete`. Retiring an unmatched pending ID
  requires a clean scan. Recovery can also name immediate base units
  through `before`. Validate these historical references with
  `SourceMap::validate` on the complete map.

### Compatibility

Any `format_version` other than 2, including version 1, is rejected. Damage
ranges, pending identity records, `tex_scan`, the `figure`, `heading`, and `frame` unit
kinds, and section paths and appendix markers are part of version 2. Earlier
version 2 artifacts still deserialize, with empty section paths and no heading
units. Updating them from TeX adds heading identities. An older
`unresolved` record with no `stale` field is historical evidence and carries no explicit reservation.
The resolved proof basis `adjacent` and proof note kind `conflict` are
additions within version 2. This reader also accepts the earlier
`adjacent_immediately_after` spelling. Readers that predate these additions
can reject artifacts that use them. Readers that predate the extended fields
or resolution states can also reject new artifacts that use them. Earlier
damage readers may require an explicit empty `stale_ids` array. The
[damaged procedure fixture](fixtures/damaged-change-procedure.json) shows
a pending exact-text candidate.
