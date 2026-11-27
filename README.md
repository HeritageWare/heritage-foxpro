# HeritageWare Visual FoxPro

Independent Visual FoxPro 9.0 SP2 runtime, data engine, and tooling.

Visual FoxPro 9.0 SP2 is the Foundation's flagship. Scope includes original PRG source, SQL, DBF and related data formats, object model, GUI and events, and original project and form assets. Execution of original compiled binaries is tracked separately.

**Status:** Experimental native interpreter, read-only data tooling, and form layout previews.

## Quick start

The workspace pins Rust 1.99.1 and uses edition 2024. Run these examples from the repository root.

```sh
cargo run --locked -- run examples/scalars.prg
cargo run --locked -- dbf inspect /path/to/table.dbf
cargo run --locked -- dbf rows /path/to/table.dbf --deleted on
cargo run --locked -- run examples/table-count.prg --table /path/to/table.dbf
cargo run --locked -- sql query /path/to/query.qpr --data-dir /path/to/tables
cargo run --locked -- sql query /path/to/query.qpr --data-dir /path/to/tables --format html > result.html
cargo run --locked -- form render /path/to/form.scx > form.html
cargo run --locked -- form serve /path/to/form.scx --init Choice
```

- **PRG** supports ASCII character expressions, finite numeric expressions, logical and null values, memory variables, output, conditionals, bounded loops, and a small set of scalar functions. Numeric display uses a simplified decimal representation.
- **DBF** reports fixed-width Visual FoxPro table layout, code-page marks, field flags for the supported types, physical row order, nullable fields, and exact four-place currency values. The reader opens files read-only. Memo pointers are available as raw bytes. See the [DBF profile](research/vfp-dbf-profile.md).
- **Work area** supports read-only counts, metadata, and forward record navigation over one preopened table. The CLI supplies that table through `--table`.
- **SQL** executes a bounded read-only `SELECT` subset over fixed-width DBFs. Export the full result as TSV or open a standalone HTML table. See the [SQL profile](sql.md).
- **Forms** read a single SCX/SCT layout and render supported controls in a standalone HTML preview. Supply external class libraries with `--library`. A loopback session connects supported browser actions to the Rust runtime. See the [form profile](forms.md).

Write operations, data memo and index interpretation, broader form events and binding, the IDE, and compiled application execution remain pending. The public checks use independently authored inputs. See [Testing](TESTING.md) for the initial profile and evidence scope.

This project is independent of the original vendors. Product names identify historical compatibility targets.

## License

Original source code, build configuration, and executable examples are licensed under [Apache-2.0](LICENSE). Original prose documentation is licensed under [CC BY 4.0](LICENSE-DOCS). Third-party material retains its own terms.
