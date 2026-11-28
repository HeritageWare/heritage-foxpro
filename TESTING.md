# Testing

The workspace uses Rust 1.99.1 with edition 2024. The lockfile pins the browser transport and its dependencies. Run the same checks as CI from the repository root.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

The CI matrix configures Linux x86-64 and ARM64, macOS ARM64, and Windows x86-64. Native runner availability and results depend on executed jobs.

## Case provenance

The inline fixtures, CLI test inputs, and example PRGs are independently authored for HeritageWare under Apache-2.0. The tests cover specification-derived operations and implementation boundaries. They provide no full-product or SP2 validation claim. Follow the [Foundation conformance and CI plan](https://github.com/heritageware/foundation/blob/main/CONFORMANCE.md) for adding independently sourced expected results and expanding evidence.

The read-only checks cover deleted-row visibility, physical positions, null flags, exact currency values, autoincrement metadata, opaque sidecar pointers, and malformed files. The checked-in PRG cases exercise ASCII scalar behavior, display newlines, and bounded control flow. Numeric display padding and scale remain pending.

## CLI output

`dbf inspect` emits tab-separated metadata and field descriptors. The optional `code-page` row reports a recognized mark. `dbf rows` emits a header followed by physical record number, deletion state, and field values. `N` denotes null and `V` prefixes non-null fields. Text, fixed-width decimal/date text, and opaque storage bytes preserve padding. Backslashes are escaped and bytes outside printable ASCII are written as `\xNN`. Currency has exactly four decimal places. Integers are signed decimal values. Logical values are `T`, `F`, or `?`.

`dbf rows --deleted on` hides deleted rows while preserving physical record numbers. The default includes all records.

A PRG run with `--table` gets one preopened read-only work area. It supports `RECCOUNT()`, `FCOUNT()`, `CPDBF()`, `SET DELETED ON/OFF`, `COUNT TO`, `GO TOP`, `GO BOTTOM`, `SKIP`, `RECNO()`, `BOF()`, `EOF()`, and `DELETED()`. `SKIP` accepts numeric expressions that truncate toward zero to a signed 32-bit offset. Zero preserves the cursor and its boundary flags. The runtime bounds cumulative record scanning for `SKIP` with deleted records hidden. Table acquisition from inside a PRG is pending. The navigation regressions cover both traversal boundaries, visibility, and tables with zero visible rows.

The CLI reads regular files up to 1 MiB for PRG scripts and 128 MiB for DBFs. Usage errors exit with status 2. Execution and input errors exit with status 1.

## SQL checks

The SQL integration tests build independently authored DBF bytes in memory and execute the SELECT through the Rust library. The CLI supports the same planner and executor with read-only file inputs. Test ordered results in row order and unordered results as multisets, retaining duplicate rows. Compare nullability and fixed-width character bytes separately from display formatting. See the [SQL profile](sql.md).
