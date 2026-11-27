# Visual FoxPro form layout preview

The CLI reads the SCX record table and its SCT memo sidecar. It outputs a standalone HTML preview from Rust. The two files must share a basename and directory. Use repeatable `--library` options to supply external VCX/VCT pairs. The renderer matches their filenames to class references and does not resolve asset paths stored in the form.

```sh
cargo run --locked -- form render /path/to/dialog.scx > dialog.html
cargo run --locked -- form render /path/to/dialog.scx --library /path/to/controls.vcx --format tsv
```

The initial profile covers a single top-level Form with supported direct children. It renders labels, shapes, text boxes, edit boxes, list boxes, check boxes, combo boxes, command buttons and the outer bounds of containers. It maps saved pixel positions and dimensions to the browser canvas and applies supported literal captions, access keys, values, colors and fonts. For explicitly supplied classes, declared properties inherit from the base class and form instances override them. TSV records the applied metadata for inspection.

This preview uses browser inputs for basic editing and toggling. The underlying Visual FoxPro methods, events, data bindings, dynamic list contents, images, nested container children and form sets remain outside the profile. Host fonts and window controls can change visual appearance. Open the HTML file locally. It has no script or external resources.

The tests use independently authored records and memo blocks. They check bounds, class-property resolution, geometry, control state and HTML escaping. Visual FoxPro 9.0 SP2 remains the project compatibility target.
