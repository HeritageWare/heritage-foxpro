# Testing

The workspace uses Rust 1.99.1 with edition 2024. The lockfile pins the browser transport and its dependencies. Run the same checks as CI from the repository root.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

The CI matrix configures Linux x86-64 and ARM64, macOS ARM64, and Windows x86-64. Native runner availability and results depend on executed jobs.

## Form Designer browser workflow

Run this test from the repository root with Node.js 22 and npm. Install the pinned JavaScript dependencies and headless Chromium once before running the scenario.

```sh
npm --prefix tests/browser ci
npm --prefix tests/browser exec -- playwright install chromium --only-shell
cargo test --locked --test cli ide_designer_browser_round_trip -- --ignored
```

On Linux, add `--with-deps` to the browser install command if the system libraries are missing. The browser test is opt-in. The default Cargo test run requires only Rust.

The test starts the real Rust IDE server on loopback with a temporary, independently authored Apache-2.0 project and form. It selects the form under **Documents**, opens **Project → Modify File**, drags a label, edits its caption in **Properties**, and uses **File → Save**. It then closes the designer, reloads the workspace, and verifies the reopened form in both the Properties pane and canvas. The Rust test also reads the saved SCX/SCT pair to check the persisted values.

The same scenario opens a third form from a form event, clears two successive event loops, and verifies that the active forms retain their URLs and captions between cycles. The loopback test also verifies private state sharing, independent form release and resumption through an external call frame.

The browser test also exercises the Coverage views and **File → New → Project**, including cancellation, case-insensitive collisions, disk inspection and reopening the generated pair. Original-runtime acceptance of the created pair is pending.

The same scenario floats the Standard toolbar, docks it on all four edges, checks toolbar visibility and reset, moves the Command Window and designer with the keyboard, and edits through floating Properties. It closes and reopens Properties before saving to verify that the draft survives those window actions. After reloading, it checks the restored toolbar edge, toolbar visibility, and floating Properties position.

The target is Visual FoxPro 9.0 SP2. This is a documentation-derived workflow test against synthetic inputs in the shared browser workspace. Original-runtime interoperability and the native macOS host require separate evidence. [Select, Move, and Resize Form Controls](https://www.vfphelp.com/vfp9/_5wn12p3y3.htm) · [Save Forms](https://www.vfphelp.com/vfp9/_5wn12p47a.htm)

## Source editor

The browser scenario opens a PRG from the Project Manager, verifies highlighting, IntelliSense completion and contextual Help, finds text, saves through the File menu, and executes the edited source. The HTTP integration test verifies Windows-1252, mixed line-ending and UTF-8 BOM preservation and detects a concurrent disk edit. [Editor profile](editor.md)

The browser also verifies documented members of typed objects and inferred constructors, inherited members of a document class, and field completion from a synthetic DBF opened in the Command Window. The HTTP work-area test checks alias changes, selection, record pointer persistence, failure and closure, and verifies the DBF is unchanged. [Editor profile](editor.md)

The completion workflow exercises project VCX class names, explicit library resolution, inherited properties and methods, and nested SCX controls. The HTTP test verifies that property values and method bodies stay out of the completion response and a missing sidecar does not prevent source editing. The synthetic class and form fixtures are independently authored for HeritageWare. [Editor profile](editor.md)

## PRG diagnostics

Synthetic tests cover mapped error numbers, explicit numeric and custom `ERROR` statements, `ERROR()` outside an active handler, nested program propagation, procedural handler context and retry across external PRGs, structured exception precedence, cleanup, output retention, and local or inherited form Error dispatch through the CLI and loopback form server. The project-to-form integration test also covers startup handler transfer, precedence, retry, replacement, clearing and reopening. The browser scenario searches **Coverage → Errors** and verifies the numeric diagnostics and Help links in the Command Window. [Error contract and milestones](coverage/errors.md)

## Case provenance

The inline fixtures, CLI test inputs, and example PRGs are independently authored for HeritageWare under Apache-2.0. The tests cover specification-derived operations and implementation boundaries. They provide no full-product or SP2 validation claim. Follow the [Foundation conformance and CI plan](https://github.com/heritageware/foundation/blob/main/CONFORMANCE.md) for adding independently sourced expected results and expanding evidence.

The read-only checks cover deleted-row visibility, physical positions, null flags, exact currency values, autoincrement metadata, opaque sidecar pointers, and malformed files. The checked-in PRG cases exercise ASCII scalar behavior, display newlines, and bounded control flow. Numeric display padding and scale remain pending.

## CLI output

`dbf inspect` emits tab-separated metadata and field descriptors. The optional `code-page` row reports a recognized mark. `dbf rows` emits a header followed by physical record number, deletion state, and field values. `N` denotes null and `V` prefixes non-null fields. Text, fixed-width decimal/date text, and opaque storage bytes preserve padding. Backslashes are escaped and bytes outside printable ASCII are written as `\xNN`. Currency has exactly four decimal places. Integers are signed decimal values. Logical values are `T`, `F`, or `?`.

`dbf rows --deleted on` hides deleted rows while preserving physical record numbers. The default includes all records.

A PRG run with `--table` gets one preopened read-only work area. It supports `RECCOUNT()`, `FCOUNT()`, `CPDBF()`, `SET DELETED ON/OFF`, `COUNT TO`, `GO TOP`, `GO BOTTOM`, `GO n`, `SKIP`, `RECNO()`, `BOF()`, `EOF()`, and `DELETED()`. `SKIP` accepts numeric expressions that truncate toward zero to a signed 32-bit offset. Zero preserves the cursor and its boundary flags. The runtime bounds cumulative record scanning for `SKIP` with deleted records hidden. The navigation regressions cover both traversal boundaries, visibility, and tables with zero visible rows.

A project PRG or `run --data-dir <directory>` can open scoped tables with `USE`, allocate a separate work area with `IN 0`, select by number or alias, and close the selected table with bare `USE`. Each area maintains its physical record pointer. The IDE integration test opens a cursor in a startup PRG, moves it from a Click method that also updates controls, and reads the same cursor from the Command Window. It checks SQL with `SET DELETED OFF` before the Click and `ON` afterward. Private data sessions and table locking remain pending.

Same-source `FUNCTION` and `PROCEDURE` calls support bounded nesting, scalar arguments and local frames. `DO ... WITH` can pass bare memory variables by reference. Explicit `PRIVATE` and `PUBLIC` declarations and external procedure lookup remain pending.

`run --file-dir <directory>` explicitly enables `FOPEN`, `FCREATE`, `FREAD`, `FWRITE`, `FSEEK`, `FCLOSE`, and `FERROR` for that directory. The tests exercise exact byte transfers, scope enforcement, and handle lifecycle. The profile uses bounded regular files, CP1252 byte mapping and portable error results. Legacy file attributes, sharing and the full error-number mapping remain pending.

The strict `text::CodePage` API and scoped `CPCONVERT()` validate CP437, CP850 and Windows-1252 conversions. VFP collation remains pending.

The CLI reads regular files up to 1 MiB for PRG scripts and 128 MiB for DBFs. Usage errors exit with status 2. Execution and input errors exit with status 1.

## SQL checks

The SQL integration tests build independently authored DBF bytes in memory and execute the SELECT through the Rust library. The CLI supports the same planner and executor with read-only file inputs. Most cases run with the default `SET DELETED OFF`. The outer join covers both settings, and the HTML export case explicitly uses `--deleted on`. Test ordered results in row order and unordered results as multisets, retaining duplicate rows. Compare nullability and fixed-width character bytes separately from display formatting. See the [SQL profile](sql.md).


## Native bundle, data engine, and workspace backend

```sh
cargo test --locked --test cli bundle_runs_ -- --test-threads=1
cargo test --locked --test cli prg_writes_vfp_dbf_and_memos_and_packs_only_deleted_rows -- --exact
cargo test --locked --test cli prg_indexes_keep_physical_recno_and_follow_data_updates -- --exact
cargo test --locked --test cli prg_sql_selects_a_live_cursor_and_applies_engine_behavior -- --exact
cargo test --locked --test cli prg_preprocessor_and_dynamic_evaluation_use_live_scope -- --exact
cargo test --locked --test cli ide_creates_starter_files_and_edits_control_records_over_http -- --exact
```

The bundle tests remove the source directories after building, invoke `run-bundle` from a clean directory, and compare source and compiled output. The data tests reopen generated DBF/FPT and index files. The workspace test sends loopback HTTP requests and verifies the saved SCX/SCT and PJX/PJT records. All use independently authored synthetic inputs and supply implemented-unverified evidence for the Visual FoxPro 9.0 SP2 profiles.


## Database, report and designer checks

The Rust suite builds independently authored DBF/FPT, DBC/DCT, FRX/FRT, MNX/MNT and VCX/VCT inputs. Cases exercise the buffering lifecycle, transaction checkpoints, stored routines, SQL mutation, private form sessions, report pagination, target bundle layouts, and the new IDE action routes. The candidate FXP checks use synthetic headers and code spans. This evidence for Visual FoxPro 9.0 SP2 is **implemented-unverified**. [Coverage cases](coverage/cases.json)
