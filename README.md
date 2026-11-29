# HeritageWare Visual FoxPro

Independent Visual FoxPro 9.0 SP2 runtime, data engine, and tooling.

Visual FoxPro 9.0 SP2 is the Foundation's flagship. Scope includes original PRG source, SQL, DBF and related data formats, object model, GUI and events, and original project and form assets. Execution of original compiled binaries is tracked separately.

**Status:** Experimental desktop Project Manager, native interpreter, form designer, and scoped table and SQL tooling.

## Project Manager

On macOS, build the local app and open it in Finder. The build uses Swift and the pinned Rust toolchain. It packages the original Heritage FoxPro fox artwork as a multi-resolution macOS application icon.

```sh
mkdir -p "$HOME/Applications"
tools/macos/build-app.sh "$HOME/Applications/Heritage FoxPro.app"
open "$HOME/Applications/Heritage FoxPro.app"
```

Use **Window → Command Window** to enter supported FoxPro statements and **File → Open…** (Cmd+O) to choose a `.pjx` file or a folder containing projects. Keep the matching `.pjt` beside each project. Choose the common parent folder when projects share tables, forms, or class libraries across sibling folders. Select a project and use **All**, **Data**, **Documents**, **Classes**, **Code**, or **Other** to find a member. Select the member to inspect its source, table layout, or form. **Project → Run File** or **Run** invokes the supported PRG, QPR, or SCX runtime for the selected member. The form opens in a separate window after you select **Open interactive form**. To edit a form, select it and choose **Project → Modify File**. Select a control on the canvas or in **Properties**, then choose **File → Save** to update the SCX/SCT pair.

```sh
cargo run --locked -- ide --root /path/to/projects --open /path/to/projects/example.pjx
```

To edit a source member, select it and use **Project → Modify File**. The [Code Editor](editor.md) provides syntax highlighting, IntelliSense, contextual Help and source navigation.

The CLI prints an IPv4 loopback URL. Open it in a browser and stop the process when finished. Pass a fixed port such as `--port 8120` to keep the same browser layout across server restarts. See [Project workspace](projects.md) for the supported formats, path rules, and runtime limits. Open **Help → Coverage** for the Visual FoxPro Help inventory, implementation roadmap, conformance cases, menu coverage and [numeric error coverage](coverage/errors.md). [Coverage and roadmap](coverage/README.md)

## Quick start

The workspace pins Rust 1.99.1 and uses edition 2024. Cargo fetches the locked dependencies from crates.io and the public `xbase-core` repository on the first build. A separate `xbase-core` checkout is unnecessary. Run these examples from the repository root.

```sh
cargo run --locked -- run examples/scalars.prg
cargo run --locked -- dbf inspect /path/to/table.dbf
cargo run --locked -- dbf rows /path/to/table.dbf --deleted on
cargo run --locked -- run examples/table-count.prg --table /path/to/table.dbf
cargo run --locked -- run /path/to/program.prg --data-dir /path/to/tables
cargo run --locked -- run /path/to/program.prg --file-dir /path/to/files
cargo run --locked -- sql query /path/to/query.qpr --data-dir /path/to/tables
cargo run --locked -- build /path/to/project.pjx --output ./bundle
cargo run --locked -- run-bundle ./bundle
cargo run --locked -- sql query /path/to/query.qpr --data-dir /path/to/tables --format html > result.html
cargo run --locked -- form render /path/to/form.scx > form.html
cargo run --locked -- form serve /path/to/form.scx --init Choice
```

- **PRG** supports ASCII character expressions, finite numeric expressions, logical and null values, memory variables, output, conditionals, bounded loops, and a small set of scalar functions. Numeric display uses a simplified decimal representation.
- **DBF** reports fixed-width Visual FoxPro table layout, code-page marks, field flags for the supported types, physical row order, nullable fields, and exact four-place currency values. The reader opens files read-only. Memo pointers are available as raw bytes. See the [DBF profile](research/vfp-dbf-profile.md).
- **Work areas** support physical and indexed navigation, counts and metadata. Supply a read-only table with `--table` or open and edit free tables through scoped PRG commands with `--data-dir`. See [Data commands](projects.md#data-commands).
- **SQL** executes a bounded `SELECT` subset over fixed-width DBFs. Export TSV or HTML, or materialize a live, navigable work area from PRG with `INTO CURSOR`. See the [SQL profile](sql.md).
- **Forms** read a single SCX/SCT layout and render supported controls in a standalone HTML preview. Supply external class libraries with `--library`. A loopback session connects supported browser actions to the Rust runtime. See the [form profile](forms.md).

- **Heritage Native Build** is an opt-in Heritage Extension. It compiles included PRGs to Heritage IR, packages project assets and places a native launcher in the output directory. See [Heritage Native Build](projects.md#heritage-native-build).

The public checks use independently authored inputs. See [Testing](TESTING.md) for the tested profiles and evidence scope.

## Source layout

| Directory | Responsibility |
| --- | --- |
| `src/formats/vfp/` | Visual FoxPro DBF, project, form and class library file profiles and their memo blocks |
| `src/runtime/prg/` | PRG syntax, evaluation, and work area commands |
| `src/sql/` | FoxPro SELECT syntax and execution |
| `src/form_engine/` | Form state, event dispatch, and PRG receiver bindings |
| `src/application/` | File access, project program hosting, query loading, form loading and designer saves |
| `src/adapters/` | CLI, loopback HTTP, and output formats |
| `ui/web/` | Project Manager, Form Designer, menu catalog, and browser form interactions |
| `tools/macos/` | Desktop application bundle and native shell |

The VFP table reader uses `xbase-core` to validate and iterate physical record slices. The FoxPro profile owns table markers, field descriptors, deletion and null semantics, backlink and EOF rules, and sidecar conventions.

This project is independent of the original vendors. Product names identify historical compatibility targets.

## License

Original source code, build configuration, and executable examples are licensed under [Apache-2.0](LICENSE). Original prose documentation is licensed under [CC BY 4.0](LICENSE-DOCS). Third-party material retains its own terms.
