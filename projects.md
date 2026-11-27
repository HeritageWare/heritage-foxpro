# Visual FoxPro project workspace

Target release: **Visual FoxPro 9.0 SP2**. The PJX/PJT layout and path resolution have synthetic coverage. Checks against historical files verify specific project opening and member flows. Full SP2 conformance and application-level parity remain open.

| File | Workspace action |
| --- | --- |
| PJX/PJT | Read active members in physical order and retain the stored path, type, Main flag, and Exclude flag. |
| PRG | Display Windows-1252 source and execute the interpreter subset. |
| QPR | Display query source and execute the read-only SELECT subset. Use the sole project DBC or the sole DBC beside the query to identify the table directory and database qualifier. Queries without a selected DBC use the query directory. |
| DBF | Display the record count, code-page mark, and field definitions for supported layouts. |
| SCX/SCT | Preview supported controls. Resolve referenced VCX/VCT files and open supported events with at most one read-only DBF cursor. |
| Other members | Display file metadata when the member is available. |

Project membership and build exclusion are independent. The app can inspect an excluded member when its file is present. Project lists preserve unavailable entries so missing dependencies are visible. The app opens original files read-only.

The workspace resolves Windows path separators and ASCII case differences inside the selected folder. A relative member can traverse to a sibling directory within that boundary. Stored absolute member paths under the PJX home directory are rebased to the current project directory. For class libraries, the loader first checks the referring file's directory and then tries an unambiguous matching project member. Open a broader folder when the project has dependencies in sibling directories. Files outside the selected folder, ambiguous paths, and links encountered during file discovery or member resolution are unavailable.

Project size, folder traversal, query output, and form initialization are bounded. Unsupported formats and commands produce diagnostics in the workspace. The compatibility work still includes project startup and hooks, command and event coverage, multiple work areas, broader class and control rendering, project editing and building, and compiled application execution. An SCX layout preview identifies a rendered form, while a run verifies only the exercised event paths.

## Desktop shell decision

Use a thin AppKit shell with WKWebView for the first macOS build. The same Project Manager runs in a browser through the Rust CLI. This gives the Mac build a Finder document type and a native file picker while preserving one workspace and runtime implementation across platforms. A Rust process owns project resolution and execution. The shell packages the executable and manages its lifetime. The process serves the workspace on IPv4 loopback, and the interactive form uses a separate loopback session. Replacing the form session or closing the workspace releases it.
