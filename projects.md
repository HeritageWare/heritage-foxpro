# Visual FoxPro project workspace

Target release: **Visual FoxPro 9.0 SP2**. The PJX/PJT layout and path resolution have synthetic coverage. Checks against historical files verify specific project opening and member flows. Full SP2 conformance and application-level parity remain open.

| File | Workspace action |
| --- | --- |
| PJX/PJT | Read active members in physical order and retain the stored path, type, Main flag, and Exclude flag. |
| PRG | Display Windows-1252 source and execute the interpreter subset. |
| QPR | Display query source and execute the read-only SELECT subset. Use the sole project DBC or the sole DBC beside the query to identify the table directory and database qualifier. Queries without a selected DBC use the query directory. |
| DBF | Inspect the table layout or browse supported records in read-only pages. |
| SCX/SCT | Preview and edit supported controls. Resolve referenced VCX/VCT files and run supported events. Each form can bind one read-only DBF cursor in the workspace data session. |
| Other members | Display file metadata when the member is available. |

Project membership and build exclusion are independent. The app can inspect an excluded member when its file is present. Project lists preserve unavailable entries so missing dependencies are visible. File changes occur through explicit project creation, membership edits, or editor saves.

The workspace resolves Windows path separators and ASCII case differences inside the selected folder. A relative member can traverse to a sibling directory within that boundary. Stored absolute member paths under the PJX home directory are rebased to the current project directory. For class libraries, the loader first checks the referring file's directory and then tries an unambiguous matching project member. Open a broader folder when the project has dependencies in sibling directories. Files outside the selected folder, ambiguous paths, and links encountered during file discovery or member resolution are unavailable.

Project size, folder traversal, query output, and form initialization are bounded. Unsupported formats and commands produce diagnostics in the workspace. The compatibility work still includes project hooks, broader command and event coverage, private data sessions, broader class and control rendering, complete project editing and building, and compiled application execution. An SCX layout preview identifies a rendered form, while a run verifies only the exercised event paths.

## Visual FoxPro menus and workflow

The shared workspace uses the original Visual FoxPro 9.0 SP2 menu names. The Project and Form menus follow the active workspace context. Use **File → Open…** for opening a project, **Window → Command Window** (Ctrl+F2) for command entry, and **Project → Run File** for the selected PRG, QPR, or SCX. The Project Manager groups members by their stored VFP 9 `FoxPro.h` type. The in-window menu bar is shared with the browser workspace. AppKit provides native file pickers, text editing accelerators, and window actions.

The Project Manager presents category tabs, collapsible file groups, and member actions beside the list. Main members appear in bold. **Add** and **Remove** edit membership, and **Build** opens a Build Plan. The member **New** action is pending. **File → New → Project** creates an empty project in an explicitly opened directory. The macOS Create dialog can choose a directory. Creation uses a no-replacement PJX/PJT publication on filesystems that support hard links. Opening the generated pair in the original VFP remains a separate acceptance check. Project Manager docking and tear-off tabs are pending. [Project Manager Window](https://www.vfphelp.com/vfp9/_5wn12q0q4.htm)

| Category | PJX TYPE and group |
| --- | --- |
| Data | `d` Databases, `D` Free Tables, `Q` Queries |
| Documents | `K` Forms, `R` Reports, `B` Labels |
| Classes | `V` Class Libraries |
| Code | `P` Programs, `L` API Libraries, `Z` Applications |
| Other | `M` Menus, `T` Text Files, other TYPE values under Other Files |

Use **View → Toolbars** to show, hide, or reset the Standard, Form Designer, and Form Controls toolbars. The designer toolbars appear while a form is open. Drag a toolbar grip to float it and drop it at any edge to dock it. With the grip focused, **Shift+Arrow** docks it at the corresponding edge. **Float** and **Dock** are also available as buttons. **Dock** restores the default top placement. The Form Designer toolbar exposes **Run Form** and **Properties** where supported. Custom toolbars and customization of toolbar commands are pending. [Configure Visual FoxPro Toolbars](https://www.vfphelp.com/vfp9/_5wn12p2z1.htm) · [Dock Toolbars](https://www.vfphelp.com/vfp9/_5wn12p4pv.htm)

The workspace remembers toolbar placement and visibility, Properties visibility, and the positions of floating toolbars, Properties, the Form Designer, and the Command Window. The macOS app uses local application preferences. A browser uses storage scoped to the workspace address. To reuse its layout across server restarts, start the IDE with the same loopback port, for example `heritage-foxpro ide --root /path/to/projects --port 8120`.

Command Window entries use the Rust interpreter. Memory variables and `SET EXACT` persist across Command Window entries. `USE` and `SELECT` open and select bounded read-only work areas. The Command Window, project PRGs, and running forms share the workspace data session, including physical record pointers and `SET DELETED`. Queries use that setting. New sessions start with `SET DELETED OFF`. [SET DELETED](https://www.vfphelp.com/vfp9/_5wn12pf1r.htm)

The Data Session endpoint `GET /api/data-session` returns the shared visibility setting, selected alias, and open areas in area-number order. Each area includes its path relative to the workspace, physical record position and count, BOF and EOF flags, the record’s deletion flag, and the field count. Send `POST /api/data-session/action` with `select`, `close`, `deleted`, or `open` on the first line and the alias, `on`/`off`, or workspace-relative DBF path on the second. Opening uses the first free work area. Actions use same-origin `text/plain` requests with `X-HeritageWare-Event: 1` and return the resulting snapshot.

Up and Down recall recent input, and the command history stays in memory. Drag the title to move the window or focus the title and use the arrow keys. Double-click the title or press Home while it is focused to restore its default position. Command Window docking, database-container commands, and menu-to-command echoing remain open. Unsupported actions are shown disabled in applicable menus. Use **Help → Coverage** to filter the catalog by implementation status. See [Menu coverage](menus.md) for its scope and evidence.

References: [System Menu Names](https://www.vfphelp.com/vfp9/_5wn12pc5k.htm), [Command Window](https://www.vfphelp.com/vfp9/_5wn12q0g9.htm), [Keyboard Shortcuts](https://www.vfphelp.com/vfp9/_5wn12pc24.htm), [Project Manager Window](https://www.vfphelp.com/vfp9/_5wn12q0q4.htm).

## Executable PRG classes

`DEFINE CLASS` supports property expressions, method declarations, inheritance with an optional `OF` library, and `ADD OBJECT` children with `WITH` property overrides and `NOINIT`. Assigning an object variable shares the same instance. Property access and method calls work through named children and `THIS`. `DODEFAULT()` calls the next inherited implementation of the current method. [DEFINE CLASS](https://www.vfphelp.com/vfp9/_5wn12pd8k.htm) · [DODEFAULT](https://www.vfphelp.com/vfp9/_5wn12pqcu.htm)

Use `CREATEOBJECT()` for a class defined in the running PRG and `NEWOBJECT()` for a class in a workspace-scoped PRG or VCX/VCT library. For direct CLI execution, supply `--data-dir` to scope library resolution. Both functions pass optional arguments to `Init` and return `.NULL.` when it returns `.F.`. The object runtime supports the PRG interpreter’s expression and statement subset. Rendering classes instantiated through these functions and loading compiled methods remain open. [CREATEOBJECT](https://www.vfphelp.com/vfp9/_5wn12pq04.htm) · [NEWOBJECT](https://www.vfphelp.com/vfp9/_5wn12prok.htm)

The compatibility target is Visual FoxPro 9.0 SP2. These class and Data Session cases are classified as implemented-unverified and exercised with independently authored PRG, DBF, and VCX/VCT fixtures.

## Form Designer

Choose an SCX member and use **Project → Modify File** or **Modify**. Select a visible control, drag it to move, or drag its lower-right handle to resize. The **Properties** pane also accepts whole-number coordinates and dimensions. Forms, labels, command buttons, and check boxes expose literal captions. **File → Save** or **Save** publishes the SCX/SCT changes. **Discard Changes** restores the last saved layout.

The design canvas displays a dotted guide. The **Properties** window shows the supported fields under **All** and filters to geometry under **Layout**. The other documented tabs and the visible insertion tools are disabled. Drag the Form Designer title to move it inside the workspace. Properties starts docked and can be floated or docked by its title or the **Float** and **Dock** buttons. Use **Window → Properties** to reopen it after closing it. An open editor keeps its selection and draft while Properties moves or is hidden. Multiple sizing handles, grid snapping, and the full property catalog are pending. [Form Designer](https://www.vfphelp.com/vfp9/_5wn12py3r.htm) · [Properties Window](https://www.vfphelp.com/vfp9/_5wn12q0qg.htm)

The first profile edits one top-level form and its supported direct controls. A property on an inherited object is stored as an instance override. Editing nested controls, adding and deleting controls, and the Class, Menu, and Report designers remain open. Form rendering depends on the existing form and class-library profile.

The designer lists the methods stored on each editable object. The method Open and Save endpoints are `POST /api/designer/method/open` and `POST /api/designer/method/save`. Send the designer ID, physical row, and method name on separate lines with the same action headers as the Data Session. Save takes the method body on the remaining lines. A blank body removes the stored method. Open returns the unwrapped body and both routes return the current method list.

A save appends each changed property or method memo to the SCT, then changes the SCX pointers for the corresponding rows. It preserves original memo blocks and unrelated properties, methods, and records. The writer stages both files and publishes SCT before SCX so old SCX pointers keep working if publication stops between replacements. The editor checks both files against the opened snapshot before publishing. A persistent `.heritage-foxpro-designer.lock` file coordinates concurrent HeritageWare saves in the form folder. Close other editors before making changes. Only Windows-1252 or unmarked forms without a structural index are in the editing profile. Repeated saves grow the SCT. Compaction remains open.

The public tests use independently authored synthetic records to exercise the save routes, method and property round-trips, pointer readability, and competing or stale editors. Stored-method editing is classified as implemented-unverified. The compatibility target remains Visual FoxPro 9.0 SP2. See [Select, Move, and Resize Form Controls](https://www.vfphelp.com/vfp9/_5wn12p3y3.htm) and [Properties Window](https://www.vfphelp.com/vfp9/_5wn12q0qg.htm).

## Desktop shell decision

Use a thin AppKit shell with WKWebView for the first macOS build. The same Project Manager runs in a browser through the Rust CLI. This gives the Mac build a Finder document type and a native file picker while preserving one workspace and runtime implementation across platforms. A Rust process owns project resolution and execution. The shell packages the executable and manages its lifetime. The process serves the workspace on IPv4 loopback, and the interactive form uses a separate loopback session. Replacing the form session or closing the workspace releases it.


The main desktop window draws its title bar in the shared workspace markup. The macOS host hides AppKit title decorations and provides native drag, zoom, minimize, and close behavior for the custom bar. The shared markup also provides the menu bar and status footer. AppKit retains the application and text editing menus used by the host, and its native file picker. Windows and Linux desktop shells can reuse the same markup and require their own decoration and window-action bindings. The browser workspace uses browser-managed window decorations.

## Project membership and Build Plan

Use **Project → Add File** with a relative path to a supported file already inside the workspace. The membership writer accepts FLL as an API Library and APP or EXE as an Application. These files are available for metadata inspection. **Set Main**, **Include**, **Exclude** and **Remove File** update the PJX/PJT pair. Remove leaves the underlying source file in place. Edits use the project lock and validate the selected entry before publication.

**Project → Build…** displays a Build Plan for explicit project members. It lists included, excluded and missing members and diagnoses the Main selection. Dependency discovery, recompilation and artifact generation remain pending. [Project Manager](https://www.vfphelp.com/vfp9/_5wn12q0q4.htm) · [Build Options](https://www.vfphelp.com/vfp9/_5wn12pycu.htm)
