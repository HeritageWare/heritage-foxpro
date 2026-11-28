# Visual FoxPro project workspace

Target release: **Visual FoxPro 9.0 SP2**. The PJX/PJT layout and path resolution have synthetic coverage. Checks against historical files verify specific project opening and member flows. Full SP2 conformance and application-level parity remain open.

| File | Workspace action |
| --- | --- |
| PJX/PJT | Read active members in physical order and retain the stored path, type, Main flag, and Exclude flag. |
| PRG | Display Windows-1252 source and execute the interpreter subset. |
| QPR | Display query source and execute the read-only SELECT subset. Use the sole project DBC or the sole DBC beside the query to identify the table directory and database qualifier. Queries without a selected DBC use the query directory. |
| DBF | Inspect the table layout or browse supported records in read-only pages. |
| SCX/SCT | Preview and edit supported controls. Resolve referenced VCX/VCT files and open supported events with at most one read-only DBF cursor. |
| Other members | Display file metadata when the member is available. |

Project membership and build exclusion are independent. The app can inspect an excluded member when its file is present. Project lists preserve unavailable entries so missing dependencies are visible. The app reads files without writing them until a Form Designer save is requested.

The workspace resolves Windows path separators and ASCII case differences inside the selected folder. A relative member can traverse to a sibling directory within that boundary. Stored absolute member paths under the PJX home directory are rebased to the current project directory. For class libraries, the loader first checks the referring file's directory and then tries an unambiguous matching project member. Open a broader folder when the project has dependencies in sibling directories. Files outside the selected folder, ambiguous paths, and links encountered during file discovery or member resolution are unavailable.

Project size, folder traversal, query output, and form initialization are bounded. Unsupported formats and commands produce diagnostics in the workspace. The compatibility work still includes project startup and hooks, command and event coverage, multiple work areas, broader class and control rendering, project editing and building, and compiled application execution. An SCX layout preview identifies a rendered form, while a run verifies only the exercised event paths.

## Visual FoxPro menus and workflow

The shared workspace uses the original Visual FoxPro 9.0 SP2 menu names. The Project and Form menus follow the active workspace context. Use **File → Open…** for opening a project, **Window → Command Window** (Ctrl+F2) for command entry, and **Project → Run File** for the selected PRG, QPR, or SCX. The Project Manager uses the original category names. The in-window menu bar is shared with the browser workspace. AppKit provides native file pickers, text editing accelerators, and window actions.

Command Window entries use the Rust interpreter. Memory variables and `SET EXACT` persist across entries in that workspace. Up and Down recall recent input, and the command history stays in memory. The current profile uses a fixed panel. Window docking, commands that open files or databases, menu-to-command echoing, and project-wide data sessions remain open. Unsupported actions are shown disabled in applicable menus. Use **Help → Menu Coverage** to filter the catalog by implementation status. See [Menu coverage](menus.md) for its scope and evidence.

References: [System Menu Names](https://www.vfphelp.com/vfp9/_5wn12pc5k.htm), [Command Window](https://www.vfphelp.com/vfp9/_5wn12q0g9.htm), [Keyboard Shortcuts](https://www.vfphelp.com/vfp9/_5wn12pc24.htm), [Project Manager Window](https://www.vfphelp.com/vfp9/_5wn12q0q4.htm).

## Form Designer

Choose an SCX member and use **Project → Modify File** or **Modify**. Select a visible control, drag it to move, or drag its lower-right handle to resize. The **Properties** pane also accepts whole-number coordinates and dimensions. Forms, labels, command buttons, and check boxes expose literal captions. **File → Save** or **Save** publishes the SCX/SCT changes. **Discard Changes** restores the last saved layout.

The first profile edits one top-level form and its supported direct controls. A property on an inherited object is stored as an instance override. Nested controls, adding and deleting controls, the methods editor, and the Class, Menu, and Report designers remain open. Form rendering depends on the existing form and class-library profile.

A save appends each changed property memo to the SCT, then changes the SCX pointers for the corresponding rows. It preserves all original memo blocks and leaves methods and unrelated records unchanged. The writer stages both files and publishes SCT before SCX so old SCX pointers keep working if publication stops between replacements. The editor checks both files against the opened snapshot before publishing. A persistent `.heritage-foxpro-designer.lock` file coordinates concurrent HeritageWare saves in the form folder. Close other editors before making changes. Only Windows-1252 or unmarked forms without a structural index are in the editing profile. Repeated saves grow the SCT. Compaction remains open.

The public tests use independently authored synthetic records to exercise the save route, pointer readability, and competing and stale editors. Private round-trip checks use original SCX/SCT files. The compatibility target remains Visual FoxPro 9.0 SP2. See [Select, Move, and Resize Form Controls](https://www.vfphelp.com/vfp9/_5wn12p3y3.htm) and [Properties Window](https://www.vfphelp.com/vfp9/_5wn12q0qg.htm).

## Desktop shell decision

Use a thin AppKit shell with WKWebView for the first macOS build. The same Project Manager runs in a browser through the Rust CLI. This gives the Mac build a Finder document type and a native file picker while preserving one workspace and runtime implementation across platforms. A Rust process owns project resolution and execution. The shell packages the executable and manages its lifetime. The process serves the workspace on IPv4 loopback, and the interactive form uses a separate loopback session. Replacing the form session or closing the workspace releases it.


The main desktop window draws its title bar in the shared workspace markup. The macOS host hides AppKit title decorations and provides native drag, zoom, minimize, and close behavior for the custom bar. The shared markup also provides the menu bar and status footer. AppKit retains the application and text editing menus used by the host, and its native file picker. Windows and Linux desktop shells can reuse the same markup and require their own decoration and window-action bindings. The browser workspace uses browser-managed window decorations.
