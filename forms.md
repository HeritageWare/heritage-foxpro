# Visual FoxPro form layout preview

The CLI reads the SCX record table and its SCT memo sidecar. It outputs a standalone HTML preview from Rust. The two files must share a basename and directory. Use repeatable `--library` options to supply external VCX/VCT pairs. The renderer matches their filenames to class references and does not resolve asset paths stored in the form.

```sh
cargo run --locked -- form render /path/to/dialog.scx > dialog.html
cargo run --locked -- form render /path/to/dialog.scx --library /path/to/controls.vcx --format tsv
```

The layout profile covers a single top-level Form with supported control trees. It renders labels, shapes, text boxes, edit boxes, list boxes, check boxes, combo boxes, command buttons and the outer bounds of containers. It maps saved pixel positions and dimensions to the browser canvas and applies supported literal captions, access keys, values, colors and fonts. For explicitly supplied classes, declared properties inherit from the base class and form instances override them. TSV records the applied metadata for inspection.

This preview uses browser inputs for basic editing and toggling. The layout-only command uses saved properties. The form session described below adds a limited method and binding profile. Images and form sets remain pending. Host fonts and window controls can change visual appearance. Open the HTML file locally. It has no script or external resources.

The tests use independently authored records and memo blocks. They check bounds, class-property resolution, geometry, control state and HTML escaping. Visual FoxPro 9.0 SP2 remains the project compatibility target.

## Read-only form sessions

`form run` opens a stored form, supplies a DBF work area explicitly, and dispatches selected events. Set `--table alias=/path/to/table.dbf` to resolve direct `alias.field` ControlSource references. The initial binding profile supports Character fields in TextBox or EditBox controls and Logical fields in CheckBox controls. Input uses Windows-1252 or unmarked tables. A standalone form starts at the first physical row with `SET DELETED OFF`. IDE forms share the workspace data session with project PRGs and the Command Window. An existing bound alias reuses its physical cursor, and a new binding opens at the first visible row. `SET DELETED ON` hides marked records from relative scans, `GO TOP`, `GO BOTTOM`, and SQL without moving the current cursor. `GO n` positions by physical record number. [SET DELETED](https://www.vfphelp.com/vfp9/_5wn12pf1r.htm)

```sh
cargo run --locked -- form run /path/to/dialog.scx --table inventory=/path/to/items.dbf \
  --init Choice --select Choice:2 --move next --format trace
```

For a supported ComboBox, `--init name` requires a stored Init handler during normal form initialization. It supports `AddItem` calls and a one-based `ListIndex`. After initialization, `--select name:index` changes the list selection and dispatches its stored InteractiveChange handler. The supported transfer to an unbound CheckBox accepts logical values, NULL and the integers 0, 1 and 2. For this transfer, `EVAL` accepts a logical, null, or checkbox integer literal.

Execute `--move first|previous|next|last` to refresh bound controls. These actions move the shared DBF cursor and clamp single-step moves at the visible ends of the table. The actions run in command-line order after initialization. `--format trace` records the resulting control values and physical record number at every step. The default HTML output shows the final state. Bound values are read-only in the preview. For a browser session, use the serve command below.

A form with `DataSession = 2` creates its own work areas and starts with `SET DELETED OFF`. Its event methods and bound controls use that session for the life of the form. The default session retains its cursor positions and visibility settings. This Visual FoxPro 9.0 SP2 case has **implemented-unverified** evidence from synthetic fixtures. [DataSession Property](https://www.vfphelp.com/vfp9/_5wn12pjhw.htm)

## Interactive browser session

```sh
cargo run --locked -- form serve /path/to/dialog.scx --library /path/to/controls.vcx \
  --table inventory=/path/to/items.dbf --init Choice
```

Open the URL printed by the command. The server listens on IPv4 loopback and chooses a free port by default. Use `--port` to select a local port. End the process with Ctrl+C. Each invocation hosts one form session shared by tabs that open its URL.

Changing an initialized ComboBox sends the selection to Rust. The record navigator sends the corresponding read-only movement to the same runtime. The browser applies the HTML state returned by Rust. The browser uses supported saved command buttons inside class instances. When an inherited record navigator is available, its buttons dispatch their stored methods and replace the host navigator.

## Form lifecycle

The runtime dispatches stored methods in LISA-G order. It runs the form’s `Load`, then each child subtree’s `Init` from the innermost controls up, then the form’s `Init`, `Show`, `Activate`, and `GotFocus`. If `Load` or the form’s `Init` returns `.F.`, the form closes during creation and releases any work area it opened for its binding. [Load](https://www.vfphelp.com/vfp9/_5wn12por7.htm) · [Init](https://www.vfphelp.com/vfp9/_5wn12poqa.htm)

An interactive close runs `QueryUnload`, which can reject the close by returning `.F.`. Teardown runs the form’s `Destroy`, the controls’ `Destroy` from parent to child, and the form’s `Unload`. Calling `THISFORM.Release()` starts teardown directly. [QueryUnload](https://www.vfphelp.com/vfp9/_5wn12poyq.htm) · [Destroy](https://www.vfphelp.com/vfp9/_5wn12ponn.htm) · [Unload](https://www.vfphelp.com/vfp9/_5wn12pp2d.htm)

`WindowType = 0` is modeless and `WindowType = 1` is modal. A modal form blocks actions on the other forms in its browser group. During IDE project execution, `DO FORM` waits for a modal form to close before executing the next statement. Form actions can queue additional forms for the group to open after the current event. [WindowType](https://www.vfphelp.com/vfp9/_5wn12pmlw.htm)

These behaviors have synthetic Rust and loopback HTTP coverage and are classified as implemented-unverified for Visual FoxPro 9.0 SP2. Private data sessions, window parenting modes, DataEnvironment lifecycle, and FormSet lifecycle remain open.

## Stored command methods and inheritance

A control's method is resolved from its own SCX record first, then from the nearest class definition in the supplied VCX files. An override replaces the inherited handler of the same name. The runtime materializes nested controls stored in the SCX and one level of inherited command buttons inside a container.

Use a browser button or `--click Control` in `form run`. Use a dotted path such as `--click Navigator.NextButton` for an inherited child. `Init`, `Click`, `InteractiveChange`, and `Error` use the PRG parser and executor. A method can read and write supported properties such as `Caption`, `Value`, `Enabled`, and `ListIndex` through `THIS`, `THIS.Parent`, and named children of `THISFORM`. It can call stored methods and the supported native `AddItem`, `Refresh`, and `Release` methods. Procedural variables, `IF`, `DO CASE`, `TRY`/`CATCH`, and `ON ERROR` run in the same executor as `SKIP`, `GO`, and record functions. Bound values follow shared cursor changes when a form loads or responds to an action. A method can call `Refresh` to update bound properties before it continues.

A failed form action restores its rendered control and list state. Shared PRG data changes made before the error remain visible to the session. A button with a syntax error remains inactive in the browser. Write buffering and materialization of broader inherited control hierarchies remain pending.
