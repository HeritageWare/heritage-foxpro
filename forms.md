# Visual FoxPro form layout preview

The CLI reads the SCX record table and its SCT memo sidecar. It outputs a standalone HTML preview from Rust. The two files must share a basename and directory. Use repeatable `--library` options to supply external VCX/VCT pairs. The renderer matches their filenames to class references and does not resolve asset paths stored in the form.

```sh
cargo run --locked -- form render /path/to/dialog.scx > dialog.html
cargo run --locked -- form render /path/to/dialog.scx --library /path/to/controls.vcx --format tsv
```

The initial profile covers a single top-level Form with supported direct children. It renders labels, shapes, text boxes, edit boxes, list boxes, check boxes, combo boxes, command buttons and the outer bounds of containers. It maps saved pixel positions and dimensions to the browser canvas and applies supported literal captions, access keys, values, colors and fonts. For explicitly supplied classes, declared properties inherit from the base class and form instances override them. TSV records the applied metadata for inspection.

This preview uses browser inputs for basic editing and toggling. The layout-only command uses saved properties. The form session described below adds a limited method and binding profile. Images, nested container children and form sets remain pending. Host fonts and window controls can change visual appearance. Open the HTML file locally. It has no script or external resources.

The tests use independently authored records and memo blocks. They check bounds, class-property resolution, geometry, control state and HTML escaping. Visual FoxPro 9.0 SP2 remains the project compatibility target.

## Read-only form sessions

`form run` opens a stored form, supplies a DBF work area explicitly, and dispatches selected events. Set `--table alias=/path/to/table.dbf` to resolve direct `alias.field` ControlSource references. The initial binding profile supports Character fields in TextBox or EditBox controls and Logical fields in CheckBox controls. Input uses Windows-1252 or unmarked tables. The session starts on the first physical row and includes deleted rows, corresponding to SET DELETED OFF.

```sh
cargo run --locked -- form run /path/to/dialog.scx --table inventory=/path/to/items.dbf \
  --init Choice --select Choice:2 --move next --format trace
```

For a supported ComboBox, `--init name` dispatches its stored Init handler. It supports literal `AddItem` calls and a one-based `ListIndex`. After initialization, `--select name:index` changes the list selection and dispatches its stored InteractiveChange handler. The supported transfer to an unbound CheckBox accepts logical values, NULL and the integers 0, 1 and 2. The runtime recognizes this operation from the stored method source and converts a restricted literal. General EVAL expressions and arbitrary methods remain outside this profile.

Execute `--move first|previous|next|last` to refresh bound controls. These are host actions over the DBF. They clamp at the ends of the table. The actions run in command-line order after initialization. `--format trace` records the resulting control values and physical record number at every step. The default HTML output shows the final state. Bound values are read-only in the preview. For a browser session, use the serve command below.

## Interactive browser session

```sh
cargo run --locked -- form serve /path/to/dialog.scx --library /path/to/controls.vcx \
  --table inventory=/path/to/items.dbf --init Choice
```

Open the URL printed by the command. The server listens on IPv4 loopback and chooses a free port by default. Use `--port` to select a local port. End the process with Ctrl+C. Each invocation hosts one form session shared by tabs that open its URL.

Changing an initialized ComboBox sends the selection to Rust. The record navigator sends the corresponding read-only movement to the same runtime. The browser applies the HTML state returned by Rust. The browser uses supported saved command buttons inside class instances. When an inherited record navigator is available, its buttons dispatch their stored methods and replace the host navigator.

## Stored command methods and inheritance

A control's method is resolved from its own SCX record first, then from the nearest class definition in the supplied VCX files. An override replaces the inherited handler of the same name. The runtime materializes one level of inherited command buttons inside a container. A container with supported record button methods runs its supported Init when a table is bound.

Use a browser button or `--click Control` in `form run`. Use a dotted path such as `--click Navigator.NextButton` for an inherited child. The profile covers calls on the current control or its parent, conditionals used by record navigators, physical record moves, bound control refresh, button enabled states, and releasing a top-level form. A button with unsupported code remains inactive in the browser. Other event handlers and nested container hierarchies require additional support.
