# Visual FoxPro project workspace

Target release: **Visual FoxPro 9.0 SP2**. The PJX/PJT layout and path resolution have synthetic coverage. Checks against historical files verify specific project opening and member flows. Full SP2 conformance and application-level parity remain open.

| File | Workspace action |
| --- | --- |
| PJX/PJT | Read active members in physical order and retain the stored path, type, Main flag, and Exclude flag. |
| PRG | Display Windows-1252 source and execute the interpreter subset. |
| QPR | Display query source and execute the read-only SELECT subset. Use the sole project DBC or the sole DBC beside the query to identify the table directory and database qualifier. Queries without a selected DBC use the query directory. |
| DBF | Browse records and migrate fields through the Table Designer. |
| DBC/DCT | Open database metadata, resolve logical table names, and load stored source routines. |
| SCX/SCT | Preview and edit supported controls. Resolve referenced VCX/VCT files and run supported events. A form can bind one DBF cursor in the default or a private data session. |
| VCX/VCT | Inspect top-level class metadata and edit stored methods. |
| MNX/MNT | Edit menu pads and generate an MPR. |
| FRX/FRT | Preview paginated text and HTML for labels and field expressions. |
| Other members | Display file metadata when the member is available. |

Project membership and build exclusion are independent. The app can inspect an excluded member when its file is present. Project lists preserve unavailable entries so missing dependencies are visible. File changes occur through explicit project creation, membership edits, or editor saves.

The workspace resolves Windows path separators and ASCII case differences inside the selected folder. A relative member can traverse to a sibling directory within that boundary. Stored absolute member paths under the PJX home directory are rebased to the current project directory. For class libraries, the loader first checks the referring file's directory and then tries an unambiguous matching project member. Open a broader folder when the project has dependencies in sibling directories. Files outside the selected folder, ambiguous paths, and links encountered during file discovery or member resolution are unavailable.

Project size, folder traversal, query output, and form initialization are bounded. Unsupported formats and commands produce diagnostics in the workspace. The compatibility work still includes project hooks, broader command and event coverage, broader class and control rendering, native VFP project building and original compiled application execution. An SCX layout preview identifies a rendered form, while a run verifies only the exercised event paths.

## Visual FoxPro menus and workflow

The shared workspace uses the original Visual FoxPro 9.0 SP2 menu names. The Project and Form menus follow the active workspace context. Use **File → Open…** for opening a project, **Window → Command Window** (Ctrl+F2) for command entry, and **Project → Run File** for the selected PRG, QPR, or SCX. The Project Manager groups members by their stored VFP 9 `FoxPro.h` type. The in-window menu bar is shared with the browser workspace. AppKit provides native file pickers, text editing accelerators, and window actions.

The Project Manager presents category tabs, collapsible file groups, and member actions beside the list. Main members appear in bold. **Add** and **Remove** edit membership, and **Build** opens a Build Plan. **New…** creates a starter member in the project. **File → New → Project** creates an empty project in an explicitly opened directory. The macOS Create dialog can choose a directory. Creation uses a no-replacement PJX/PJT publication on filesystems that support hard links. Opening the generated pair in the original VFP remains a separate acceptance check. Project Manager docking and tear-off tabs are pending. [Project Manager Window](https://www.vfphelp.com/vfp9/_5wn12q0q4.htm)

| Category | PJX TYPE and group |
| --- | --- |
| Data | `d` Databases, `D` Free Tables, `Q` Queries |
| Documents | `K` Forms, `R` Reports, `B` Labels |
| Classes | `V` Class Libraries |
| Code | `P` Programs, `L` API Libraries, `Z` Applications |
| Other | `M` Menus, `T` Text Files, other TYPE values under Other Files |

Use **View → Toolbars** to show, hide, or reset the Standard, Form Designer, and Form Controls toolbars. The designer toolbars appear while a form is open. Drag a toolbar grip to float it and drop it at any edge to dock it. With the grip focused, **Shift+Arrow** docks it at the corresponding edge. **Float** and **Dock** are also available as buttons. **Dock** restores the default top placement. The Form Designer toolbar exposes **Run Form** and **Properties** where supported. Custom toolbars and customization of toolbar commands are pending. [Configure Visual FoxPro Toolbars](https://www.vfphelp.com/vfp9/_5wn12p2z1.htm) · [Dock Toolbars](https://www.vfphelp.com/vfp9/_5wn12p4pv.htm)

The workspace remembers toolbar placement and visibility, Properties visibility, and the positions of floating toolbars, Properties, the Form Designer, and the Command Window. The macOS app uses local application preferences. A browser uses storage scoped to the workspace address. To reuse its layout across server restarts, start the IDE with the same loopback port, for example `heritage-foxpro ide --root /path/to/projects --port 8120`.

Command Window entries use the Rust interpreter. Memory variables and `SET EXACT` persist across Command Window entries. `USE` and `SELECT` open and select bounded work areas. Scoped PRG commands can write supported free tables. The Command Window, project PRGs, and forms using the default session share physical record pointers and `SET DELETED`. Queries use that setting. New sessions start with `SET DELETED OFF`. [SET DELETED](https://www.vfphelp.com/vfp9/_5wn12pf1r.htm)

The Data Session endpoint `GET /api/data-session` returns the shared visibility setting, selected alias, and open areas in area-number order. Each area includes its path relative to the workspace, physical record position and count, BOF and EOF flags, the record’s deletion flag, and the field count. Send `POST /api/data-session/action` with `select`, `close`, `deleted`, or `open` on the first line and the alias, `on`/`off`, or workspace-relative DBF path on the second. Opening uses the first free work area. Actions use same-origin `text/plain` requests with `X-HeritageWare-Event: 1` and return the resulting snapshot.

Up and Down recall recent input, and the command history stays in memory. Drag the title to move the window or focus the title and use the arrow keys. Double-click the title or press Home while it is focused to restore its default position. Command Window docking and menu-to-command echoing remain open. Unsupported actions are shown disabled in applicable menus. Use **Help → Coverage** to filter the catalog by implementation status. See [Menu coverage](menus.md) for its scope and evidence.

References: [System Menu Names](https://www.vfphelp.com/vfp9/_5wn12pc5k.htm), [Command Window](https://www.vfphelp.com/vfp9/_5wn12q0g9.htm), [Keyboard Shortcuts](https://www.vfphelp.com/vfp9/_5wn12pc24.htm), [Project Manager Window](https://www.vfphelp.com/vfp9/_5wn12q0q4.htm).

## Executable PRG classes

`DEFINE CLASS` supports property expressions, method declarations, inheritance with an optional `OF` library, and `ADD OBJECT` children with `WITH` property overrides and `NOINIT`. Assigning an object variable shares the same instance. Property access and method calls work through named children and `THIS`. `DODEFAULT()` calls the next inherited implementation of the current method. [DEFINE CLASS](https://www.vfphelp.com/vfp9/_5wn12pd8k.htm) · [DODEFAULT](https://www.vfphelp.com/vfp9/_5wn12pqcu.htm)

Use `CREATEOBJECT()` for a class defined in the running PRG and `NEWOBJECT()` for a class in a workspace-scoped PRG or VCX/VCT library. For direct CLI execution, supply `--data-dir` to scope library resolution. Both functions pass optional arguments to `Init` and return `.NULL.` when it returns `.F.`. The object runtime supports the PRG interpreter’s expression and statement subset. Rendering classes instantiated through these functions and loading compiled methods remain open. [CREATEOBJECT](https://www.vfphelp.com/vfp9/_5wn12pq04.htm) · [NEWOBJECT](https://www.vfphelp.com/vfp9/_5wn12prok.htm)

The compatibility target is Visual FoxPro 9.0 SP2. These class and Data Session cases are classified as implemented-unverified and exercised with independently authored PRG, DBF, and VCX/VCT fixtures.

## Form Designer

Choose an SCX member and use **Project → Modify File** or **Modify**. Select a visible control, drag it to move, or drag its lower-right handle to resize. The **Properties** pane also accepts whole-number coordinates and dimensions. Forms, labels, command buttons, and check boxes expose literal captions. **File → Save** or **Save** publishes the SCX/SCT changes. **Discard Changes** restores the last saved layout.

The design canvas displays a dotted guide. The **Properties** window shows the supported fields under **All** and filters to geometry under **Layout**. Geometry, caption editing and the stored method editor use the saved designer snapshot. Drag the Form Designer title to move it inside the workspace. Properties starts docked and can be floated or docked by its title or the **Float** and **Dock** buttons. Use **Window → Properties** to reopen it after closing it. An open editor keeps its selection and draft while Properties moves or is hidden. Multiple sizing handles, grid snapping, and the full property catalog are pending. [Form Designer](https://www.vfphelp.com/vfp9/_5wn12py3r.htm) · [Properties Window](https://www.vfphelp.com/vfp9/_5wn12q0qg.htm)

The first profile edits one top-level form and its supported direct controls. A property on an inherited object is stored as an instance override. The layout routes append or delete direct controls and update their tab order. Nested control and report layout editing remain open. Form rendering depends on the existing form and class-library profile.

The designer lists the methods stored on each editable object. The method Open and Save endpoints are `POST /api/designer/method/open` and `POST /api/designer/method/save`. Send the designer ID, physical row, and method name on separate lines with the same action headers as the Data Session. Save takes the method body on the remaining lines. A blank body removes the stored method. Open returns the unwrapped body and both routes return the current method list.

A save appends each changed property or method memo to the SCT, then changes the SCX pointers for the corresponding rows. It preserves original memo blocks and unrelated properties, methods, and records. The writer stages both files and publishes SCT before SCX so old SCX pointers keep working if publication stops between replacements. The editor checks both files against the opened snapshot before publishing. A persistent `.heritage-foxpro-designer.lock` file coordinates concurrent HeritageWare saves in the form folder. Close other editors before making changes. Only Windows-1252 or unmarked forms without a structural index are in the editing profile. Repeated saves grow the SCT. Compaction remains open.

The public tests use independently authored synthetic records to exercise the save routes, method and property round-trips, pointer readability, and competing or stale editors. Stored-method editing is classified as implemented-unverified. The compatibility target remains Visual FoxPro 9.0 SP2. See [Select, Move, and Resize Form Controls](https://www.vfphelp.com/vfp9/_5wn12p3y3.htm) and [Properties Window](https://www.vfphelp.com/vfp9/_5wn12q0qg.htm).

## Desktop shell decision

Use a thin AppKit shell with WKWebView for the first macOS build. The same Project Manager runs in a browser through the Rust CLI. This gives the Mac build a Finder document type and a native file picker while preserving one workspace and runtime implementation across platforms. A Rust process owns project resolution and execution. The shell packages the executable and manages its lifetime. The process serves the workspace on IPv4 loopback, and the interactive form uses a separate loopback session. Replacing the form session or closing the workspace releases it.


The main desktop window draws its title bar in the shared workspace markup. The macOS host hides AppKit title decorations and provides native drag, zoom, minimize, and close behavior for the custom bar. The shared markup also provides the menu bar and status footer. AppKit retains the application and text editing menus used by the host, and its native file picker. Windows and Linux desktop shells can reuse the same markup and require their own decoration and window-action bindings. The browser workspace uses browser-managed window decorations.

## Project membership and Build Plan

Use **Project → Add File** with a relative path to a supported file already inside the workspace. The membership writer accepts FLL as an API Library and APP or EXE as an Application. These files are available for metadata inspection. **Set Main**, **Include**, **Exclude** and **Remove File** update the PJX/PJT pair. Remove leaves the underlying source file in place. Edits use the project lock and validate the selected entry before publication.

**Project → Build…** displays a Build Plan for explicit project members. It lists included, excluded and missing members and diagnoses the Main selection. The opt-in Heritage Native Build CLI uses the same plan. Implicit dependency discovery and incremental rebuilds remain pending. [Project Manager](https://www.vfphelp.com/vfp9/_5wn12q0q4.htm) · [Build Options](https://www.vfphelp.com/vfp9/_5wn12pycu.htm)


### Workspace layout and starter file actions

Send these requests as `POST` with the IDE action headers and a plain text body. Separate fields with newlines.

| Route | Body fields | Result |
| --- | --- | --- |
| `/api/designer/control/add` | Designer ID, base class, Left, Top | Designer snapshot with `selectedRow` |
| `/api/designer/control/delete` | Designer ID, zero-based physical row | Designer snapshot after marking the control deleted |
| `/api/designer/tab-order` | Designer ID, comma-separated physical rows | Designer snapshot after setting `TabIndex` to 1, 2, and so on |
| `/api/project/new-file` | Project ID, type code, project-relative path | Updated project snapshot, also used by `/api/project/edit` |

Designer snapshots contain `id`, `name`, and `objects`. Each object includes its physical row and an integer or null `tabIndex`. Direct control creation accepts `label`, `textbox`, `editbox`, `commandbutton`, `checkbox`, `combobox`, `listbox`, `shape`, and `container`. The server rejects deletion of the top-level form and repeated rows in a tab order.

Starter types are `P` for PRG, `K` for SCX with a companion SCT, `D` for DBF, `Q` for QPR, `T` for text, `M` for MNX/MNT, `R` for FRX/FRT, and `V` for VCX/VCT. The target directory must already exist inside the workspace. The server rejects existing filenames, case collisions, parent traversal and symbolic-link paths. It stages the starter and project changes before publication. [TabIndex Property](https://www.vfphelp.com/vfp9/_5wn12pm1l.htm)

## Data commands

Run a PRG with `heritage-foxpro run program.prg --data-dir <directory>` to scope table, memo and index access. `CREATE TABLE` accepts Character, Numeric, Logical, Date, Memo, Integer and Currency descriptors and opens the new VFP 0x30 free table in the active area. `USE ... NOUPDATE` opens a table read-only. `APPEND BLANK`, `REPLACE ... WITH ... [FOR ...]`, `DELETE [FOR ...]`, `RECALL [FOR ...]`, and `PACK` operate on the active writable table. Date literals use `{^YYYY-MM-DD}`. Memo edits append FPT blocks and preserve published pointers. `PACK` removes marked DBF records and preserves memo blocks.

`INDEX ON <expression> TO <file.idx>` writes a standalone index. `INDEX ON <expression> TAG <tag>` writes a structural CDX with a tag table. `SET ORDER TO <tag>` or `SET ORDER TO <file.idx>` changes traversal. `SET ORDER TO 0` restores physical order. `SEEK` updates the cursor and `FOUND()`. `GO TOP`, `GO BOTTOM`, and `SKIP` follow the active ascending order. `RECNO()` keeps reporting the physical record. This profile covers machine-collated scalar keys and unfiltered ascending indexes. Writes rebuild open indexes. Original VFP round trips are pending. [INDEX Command](https://www.vfphelp.com/vfp9/_5wn12pdrt.htm) · [SEEK Command](https://www.vfphelp.com/vfp9/_5wn12penl.htm)

PRGs support case-insensitive `#DEFINE` and `#UNDEF`, scoped `#INCLUDE "file"`, and nested `#IFDEF` and `#IFNDEF` with `#ELSE` and `#ENDIF`. Use `&name` or `&name.` to substitute character-valued memory variables, and `EVALUATE(cExpr)` to evaluate a supported expression against the live scope and data session. Directive and macro expansion are bounded. [Macro Substitution](https://www.vfphelp.com/vfp9/_5wn12pbvo.htm) · [EVALUATE](https://www.vfphelp.com/vfp9/_5wn12pqgk.htm)

## Databases, buffering and transactions

`OPEN DATABASE <file.dbc>` loads a scoped database and its DCT metadata. `DBC()` returns the path of the active database, or an empty string when none is selected. `SET DATABASE TO [name]` changes the selection and `CLOSE DATABASES` closes the open containers and their bound tables. `USE database!table` resolves a logical table name through the container. The reader exposes field and record rules as metadata. Stored routines use the supported PRG source profile. [OPEN DATABASE](https://www.vfphelp.com/vfp9/_5wn12pe7g.htm) · [DBC()](https://www.vfphelp.com/vfp9/_5wn12pq4s.htm)

`CURSORSETPROP("Buffering", mode [, alias])` selects immediate writes (1), pessimistic row (2), optimistic row (3), pessimistic table (4), or optimistic table buffering (5). Enable `SET MULTILOCKS ON` for modes 4 and 5. Row buffering publishes before record navigation. Pessimistic modes reserve the table through the Heritage writer. Optimistic modes compare affected records before publishing. `GETFLDSTATE()` reports touched fields and deletion flags. `OLDVAL()` reads the before-image. `TABLEUPDATE()` and `TABLEREVERT()` accept the current row or all edited rows. Force can override record conflicts on a matching schema. Memo conflicts require reopening the cursor. [CURSORSETPROP()](https://www.vfphelp.com/vfp9/_5wn12pq2k.htm) · [GETFLDSTATE()](https://www.vfphelp.com/vfp9/_5wn12pqv6.htm) · [TABLEUPDATE()](https://www.vfphelp.com/vfp9/_5wn12ptgn.htm)

`BEGIN TRANSACTION` checkpoints the work areas and defers disk writes. `END TRANSACTION` publishes at the outermost level. `ROLLBACK` restores the latest checkpoint, including buffered edits that predate it. `TXNLEVEL()` reports the nesting level. The profile covers scoped writable DBF tables and uses staged files and compensating publication for recoverable write failures. Cross-process read isolation and crash recovery across multiple files remain open. [BEGIN TRANSACTION](https://www.vfphelp.com/vfp9/_5wn12pcsu.htm) · [ROLLBACK](https://www.vfphelp.com/vfp9/_5wn12peky.htm)

## Designer and debugger actions

All actions below use loopback `POST` with same-origin `Origin`, `Content-Type: text/plain`, and `X-HeritageWare-Event: 1`. Send each header field on its own line.

| Route | Request body | Result |
| --- | --- | --- |
| `/api/table-designer/open` | Project ID, member ID, or `path` followed by the workspace-relative DBF path | Path and field descriptors |
| `/api/table-designer/save` | DBF path followed by `name\|kind\|width\|decimals\|nullable` rows | Updated descriptors after migrating matching field names |
| `/api/menu-designer/open` | Project ID, member ID | MNX path, MPR path, items |
| `/api/menu-designer/save` | Project ID, member ID, then `prompt\|resultKind\|command\|shortcut` rows | Updated items and generated MPR text |
| `/api/class-designer/open` | Project ID, member ID | Session ID and class rows with properties and methods |
| `/api/class-designer/method/open` and `/api/class-designer/method/save` | Session ID, physical row, method name, plus remaining source on save | Method metadata and the stored body on open |
| `/api/debugger/start` | Project ID, member ID, comma-separated line numbers or an empty third line | Paused or completed execution snapshot |
| `/api/debugger/step` | Session ID and `into`, `over`, `resume`, `cancel`, `toggle-bp:<line>`, `watch-add:<expr>`, or `watch-remove:<expr>` | Execution line, source, breakpoints, live locals, stack, watches, output, and error |
| `/api/report/preview` | Project ID, member ID | Title, rendered pages, and HTML |

Table structure edits support `C`, `N`, `L`, `D`, `M`, `I`, and `Y`. Indexed tables and tables with pending buffers need to be prepared outside the designer. The menu profile generates flat menu pads and stores their result and shortcut in the MNX/MNT pair. Report preview uses the active data session. The debugger evaluates read-only watches in the paused PRG frame. Evidence for these actions is **implemented-unverified** against Visual FoxPro 9.0 SP2. [Coverage cases](coverage/cases.json)

## Reports

`REPORT FORM <file.frx>` writes paginated plain text. Add `TO FILE <out.txt>` to write it to a scoped text file, or `PREVIEW` to produce escaped HTML. The FRX/FRT reader evaluates label and field objects in title, page header, detail, page footer and summary bands. Layout uses a fixed page size and a character grid. `heritage-foxpro report <file.frx> --data-dir <directory>` selects a same-named DBF or the sole DBF in the data directory. Pass `--format html` for the preview markup. [REPORT FORM](https://www.vfphelp.com/vfp9/_5wn12peim.htm) · [Report Structure](https://www.vfphelp.com/vfp9/_5wn12p5pt.htm)

## Heritage Native Build

`build` is an opt-in **Heritage Extension** under ADR 0003 Gate 5. The default `--target host` uses the current operating system and CPU architecture. [ADR 0003 Gate 5](https://github.com/HeritageWare/foundation/blob/main/adr/0003-engineering-and-fidelity-gates.md#gate-5--cross-platform-native-build--opt-in-extensions-gate)

```sh
heritage-foxpro build example.pjx --output ./bundle
heritage-foxpro run-bundle ./bundle
./bundle/run
heritage-foxpro build example.pjx --output ./Example.app --target macos
```

On Windows, use `bundle\run.cmd` to start the packaged executable. The output directory must be new or empty. Build checks the explicit PJX plan and its one included PRG or SCX Main. Include every PRG and resource the application uses, including DBFs that were added with the default exclusion flag. Files retain their project-relative locations. A compiled PRG is stored as `.prg.hwir` and forms and visual class libraries retain their SCT and VCT sidecars. DBFs retain any FPT and CDX companions. Active PRG includes are resolved at build time.

Version 1 modules begin with `HWIR`, a version byte and three reserved bytes. They contain length-framed UTF-8 diagnostic text and a tree of opcodes and operands. Counts and numeric bits are little-endian, named definitions are sorted, and the decoder reads the instructions directly. The manifest records the version, Main, members, target OS, architecture, layout and runtime placement. The macOS target writes an `.app` with `Contents/Info.plist`, a launcher under `Contents/MacOS` and project assets under `Contents/Resources`. Linux uses `bin/heritage-foxpro` and a shell launcher. Windows uses `run.cmd`. Matching OS builds include the current runtime. Cross-OS builds use a target runtime available on the destination system.

The headless launcher runs the selected Main and initializes requested forms with the shared work area and procedural state. At `READ EVENTS`, it runs form startup events and resumes the PRG. Interactive form events use the existing IDE and form server. Synthetic builds and isolated startup tests are classified as implemented-unverified.
