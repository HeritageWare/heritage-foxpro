use std::io::{self, Write};

use crate::form_engine::runtime::{List, Lists};
use heritage_foxpro::forms::Object;

pub(crate) fn preview(
    source: crate::application::forms::FormSource,
    output: &mut impl Write,
) -> Result<(), Box<dyn std::error::Error>> {
    let prepared = crate::application::forms::load(source, false)?;
    let controls: Vec<_> = prepared.controls.iter().collect();
    html(&prepared.form, &controls, output)?;
    Ok(())
}

const HEAD: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
"#;
const STYLE: &str = r#"
<style>
:root { color-scheme: light; font: 8pt "MS Sans Serif", Tahoma, Arial, sans-serif; }
body { margin: 8px; color: #161616; }
.window { border: 1px solid #63788b; border-radius: 4px 4px 0 0; background: #efefef; overflow: hidden; }
.titlebar { box-sizing: border-box; height: 24px; margin: 0; padding: 4px 6px; background: linear-gradient(#d7e4f0, #aac4dc); color: #161616; font: 12px Tahoma, Arial, sans-serif; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.client { position: relative; overflow: hidden; }
.control { position: absolute; box-sizing: border-box; margin: 0; font: inherit; }
.label, .checkbox, .commandbutton { white-space: pre-wrap; overflow: hidden; }
.checkbox { display: flex; align-items: center; gap: 4px; }
.checkbox input { margin: 0; flex: none; }
.checkbox input[aria-checked="mixed"]:not(:checked) { appearance: none; width: 13px; height: 13px; border: 1px solid #767676; border-radius: 2px; background: linear-gradient(#315c85,#315c85) center / 7px 2px no-repeat, white; }
.checkbox[data-push] { display: grid; place-items: center; border: 1px solid #b8b8b8; border-radius: 4px; background: #fff; }
.checkbox[data-push]:has(input:checked) { background: #e5f1fb; border-color: #507caa; }
.checkbox[data-push] input { position: absolute; inset: 0; width: 100%; height: 100%; opacity: 0; }
.checkbox[data-push]:focus-within { outline: 1px solid #507caa; }
.shape { border: 1px solid; background: white; }
.container { border: 1px solid #9b978e; }
.textbox, .editbox, .listbox, .combobox { min-width: 0; padding: 1px 2px; }
.editbox { resize: none; }
.commandbutton { padding: 0 2px; }
.label[data-disabled], .checkbox[data-disabled] { color: GrayText; }
.record-navigation { display: flex; align-items: center; flex-wrap: wrap; gap: 4px; padding: 6px; border-top: 1px solid #b8b8b8; }
.record-navigation output { margin-left: auto; }
#event-error { margin: 6px 0; }
.event-output { padding: 5px 6px; margin: 0; white-space: pre-wrap; overflow-wrap: anywhere; max-height: 9rem; overflow: auto; }
</style>
<title>"#;

pub fn html(form: &Object, controls: &[&Object], output: &mut impl Write) -> io::Result<()> {
    html_with_lists(form, controls, &Lists::new(), output)
}

pub fn html_with_lists(
    form: &Object,
    controls: &[&Object],
    lists: &Lists,
    output: &mut impl Write,
) -> io::Result<()> {
    render(form, controls, lists, None, output)
}

pub struct Live<'a> {
    pub window_type: u8,
    pub record: Option<(usize, usize)>,
    pub revision: u64,
    pub click_targets: Vec<&'a str>,
    pub has_record_buttons: bool,
    pub program_output: &'a str,
}

pub fn html_closed(revision: u64, output: &mut impl Write) -> io::Result<()> {
    writeln!(
        output,
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Form closed</title><main data-revision=\"{revision}\" data-form-closed><p>Form closed</p></main></html>"
    )
}

pub fn html_live(
    form: &Object,
    controls: &[&Object],
    lists: &Lists,
    live: Live<'_>,
    output: &mut impl Write,
) -> io::Result<()> {
    render(form, controls, lists, Some(live), output)
}

fn render(
    form: &Object,
    controls: &[&Object],
    lists: &Lists,
    live: Option<Live<'_>>,
    output: &mut impl Write,
) -> io::Result<()> {
    let caption = Caption::new(property(form, "caption").map_or(&form.name, literal));
    let title = caption.plain();
    let title = if title.is_empty() { "Form" } else { &title };
    let width = dimension(form, "width").unwrap_or(375);
    let height = dimension(form, "height").unwrap_or(250);

    output.write_all(HEAD.as_bytes())?;
    write!(
        output,
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'"
    )?;
    if live.is_some() {
        write!(output, "; script-src 'self'; connect-src 'self'")?;
    }
    writeln!(output, "\">")?;
    if live.is_some() {
        writeln!(output, "<script src=\"/events.js\" defer></script>")?;
    }
    output.write_all(STYLE.as_bytes())?;
    escape(title, output)?;
    write!(
        output,
        "</title></head><body>\n<main class=\"window\" aria-labelledby=\"form-title\" style=\"width:{width}px\""
    )?;
    if let Some(live) = &live {
        write!(
            output,
            " data-revision=\"{}\" data-window-type=\"{}\"",
            live.revision, live.window_type
        )?;
        if live.window_type == 1 {
            write!(output, " role=\"dialog\" aria-modal=\"true\"")?;
        }
    }
    write!(output, "><h1 class=\"titlebar\" id=\"form-title\">")?;
    escape(title, output)?;
    write!(
        output,
        "</h1><div class=\"client\" style=\"width:{width}px;height:{height}px;"
    )?;
    appearance(form, "form", output)?;
    writeln!(output, "\">")?;

    let form_enabled = !is_false(form, "enabled");
    let items: Vec<_> = controls
        .iter()
        .enumerate()
        .filter_map(|(index, object)| Control::new(index, object))
        .collect();
    let enabled_input =
        |item: &Control<'_>| form_enabled && item.focusable() && !is_false(item.object, "enabled");
    if live.is_some() {
        let labels: Vec<_> = items
            .iter()
            .filter(|label| label.class == "label" && label.caption.key.is_some())
            .filter_map(|label| {
                items
                    .iter()
                    .filter(|control| {
                        enabled_input(control)
                            && control.class == "combobox"
                            && lists.contains_key(&control.object.name)
                            && control.left >= label.left + label.width
                            && control.top < label.top + label.height
                            && label.top < control.top + control.height
                    })
                    .min_by_key(|control| control.left)
                    .map(|control| (label.index, control.index))
            })
            .collect();
        for control in &items {
            control.write(
                form_enabled,
                labels
                    .iter()
                    .find_map(|&(label, target)| (label == control.index).then_some(target)),
                labels.iter().any(|&(_, target)| target == control.index),
                lists.get(&control.object.name),
                live.as_ref(),
                output,
            )?;
        }
    } else {
        for group in items.split_inclusive(enabled_input) {
            let target = group
                .last()
                .filter(|item| enabled_input(item))
                .map(|item| item.index);
            let mut associated_label = false;
            for control in group {
                let label_target = target.filter(|_| {
                    control.class == "label"
                        && control.caption.key.is_some()
                        && !is_false(control.object, "enabled")
                });
                associated_label |= label_target.is_some();
                control.write(
                    form_enabled,
                    label_target,
                    associated_label && target == Some(control.index),
                    lists.get(&control.object.name),
                    None,
                    output,
                )?;
            }
        }
    }
    write!(output, "</div>")?;
    if let Some(live) = live {
        if let Some((position, total)) = live.record {
            write!(
                output,
                "<nav class=\"record-navigation\" aria-label=\"Record navigation\">"
            )?;
            for (key, label, enabled) in [
                ("first", "First", position > 1),
                ("previous", "Previous", position > 1),
                ("next", "Next", position > 0 && position < total),
                ("last", "Last", position > 0 && position < total),
            ]
            .into_iter()
            .filter(|_| !live.has_record_buttons)
            {
                let disabled = if enabled { "" } else { " disabled" };
                write!(
                    output,
                    "<button type=\"button\" data-move=\"{key}\"{disabled}>{label}</button>"
                )?;
            }
            write!(
                output,
                "<output data-recno=\"{position}\" aria-live=\"polite\">{position} / {total}</output></nav>"
            )?;
        }
        if !live.program_output.is_empty() {
            write!(
                output,
                "<pre class=\"event-output\" role=\"status\" aria-label=\"Program output\">"
            )?;
            escape(live.program_output, output)?;
            write!(output, "</pre>")?;
        }
        write!(output, "<p id=\"event-error\" role=\"alert\" hidden></p>")?;
    }
    writeln!(output, "</main></body></html>")
}

struct Control<'a> {
    index: usize,
    object: &'a Object,
    class: &'static str,
    caption: Caption<'a>,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

impl<'a> Control<'a> {
    fn new(index: usize, object: &'a Object) -> Option<Self> {
        if is_false(object, "visible") {
            return None;
        }
        let class = [
            "label",
            "shape",
            "textbox",
            "editbox",
            "listbox",
            "checkbox",
            "combobox",
            "commandbutton",
            "container",
        ]
        .into_iter()
        .find(|class| object.base_class.eq_ignore_ascii_case(class))?;
        Some(Self {
            index,
            object,
            class,
            caption: Caption::new(property(object, "caption").map_or("", literal)),
            left: number(property(object, "left").unwrap_or("0"))?,
            top: number(property(object, "top").unwrap_or("0"))?,
            width: dimension(object, "width")?,
            height: dimension(object, "height")?,
        })
    }

    fn focusable(&self) -> bool {
        matches!(
            self.class,
            "textbox" | "editbox" | "listbox" | "checkbox" | "combobox" | "commandbutton"
        )
    }

    fn write(
        &self,
        form_enabled: bool,
        label_target: Option<usize>,
        associated_label: bool,
        list: Option<&List>,
        live: Option<&Live<'_>>,
        output: &mut impl Write,
    ) -> io::Result<()> {
        let object = self.object;
        let class = self.class;
        let caption = &self.caption;
        let value = property(object, "value").map_or("", literal);
        let select = class == "combobox" && list.is_some();
        let click =
            live.is_some_and(|session| session.click_targets.contains(&object.name.as_str()));
        let dispatchable = select || click;
        let disabled = !form_enabled
            || is_false(object, "enabled")
            || (live.is_some() && self.focusable() && !dispatchable);
        let tag = match class {
            "label" if label_target.is_some() => "label",
            "label" => "span",
            "textbox" => "input",
            "editbox" => "textarea",
            "listbox" | "combobox" => "select",
            "checkbox" => "label",
            "commandbutton" => "button",
            _ => "div",
        };

        let Self {
            left,
            top,
            width,
            height,
            ..
        } = self;
        write!(
            output,
            "<{tag} class=\"control {class}\" style=\"left:{left}px;top:{top}px;width:{width}px;height:{height}px;"
        )?;
        appearance(object, class, output)?;
        write!(output, "\"")?;
        attribute("data-vfp-name", &object.name, output)?;
        if live.is_some() && select {
            write!(output, " data-form-select")?;
        }
        if click {
            write!(output, " data-form-click")?;
        }
        if live.is_some() && class == "checkbox" {
            attribute("data-vfp-value", value, output)?;
        }
        if let Some(tooltip) = property(object, "tooltiptext").map(literal) {
            attribute("title", tooltip, output)?;
        }
        if disabled && matches!(class, "label" | "checkbox") {
            write!(output, " data-disabled")?;
        }
        if class == "checkbox" && property(object, "style") == Some("1") {
            write!(output, " data-push")?;
        }
        if let Some(target) = label_target {
            write!(output, " for=\"control-{target}\"")?;
            caption.access_key(output)?;
        }
        if self.focusable() && class != "checkbox" {
            self.input_attributes(disabled, associated_label, output)?;
        }

        match class {
            "textbox" => {
                write!(output, " type=\"text\"")?;
                attribute("value", value, output)?;
                writeln!(output, ">")
            }
            "editbox" => {
                // HTML strips the first line break after a textarea start tag.
                writeln!(output, ">")?;
                escape(value, output)?;
                writeln!(output, "</textarea>")
            }
            "listbox" | "combobox" => {
                if class == "listbox" {
                    let size = (self.height / 14).max(2);
                    write!(output, " size=\"{size}\"")?;
                }
                write!(output, ">")?;
                if let Some(list) = list {
                    for (index, item) in list.items.iter().enumerate() {
                        if Some(index) == list.selected {
                            write!(output, "<option selected>")?;
                        } else {
                            write!(output, "<option>")?;
                        }
                        escape(item, output)?;
                        write!(output, "</option>")?;
                    }
                } else if !value.is_empty() {
                    write!(output, "<option selected>")?;
                    escape(value, output)?;
                    write!(output, "</option>")?;
                }
                writeln!(output, "</select>")
            }
            "checkbox" => {
                write!(output, "><input type=\"checkbox\"")?;
                self.input_attributes(disabled, associated_label, output)?;
                if is_true(object, "value") {
                    write!(output, " checked")?;
                } else if matches!(value, ".NULL." | "2") {
                    write!(output, " aria-checked=\"mixed\"")?;
                }
                write!(output, "><span>")?;
                caption.write(output)?;
                writeln!(output, "</span></label>")
            }
            "label" | "commandbutton" => {
                if class == "commandbutton" {
                    write!(output, " type=\"button\"")?;
                }
                write!(output, ">")?;
                caption.write(output)?;
                writeln!(output, "</{tag}>")
            }
            _ => writeln!(output, " aria-hidden=\"true\"></div>"),
        }
    }

    fn input_attributes(
        &self,
        disabled: bool,
        associated_label: bool,
        output: &mut impl Write,
    ) -> io::Result<()> {
        write!(output, " id=\"control-{}\"", self.index)?;
        let label = self.caption.plain();
        let captionless = label.trim().is_empty();
        let has_native_caption = matches!(self.class, "checkbox" | "commandbutton") && !captionless;
        if !associated_label && !has_native_caption {
            let fallback = property(self.object, "tooltiptext")
                .map(literal)
                .filter(|tooltip| !tooltip.trim().is_empty())
                .unwrap_or(&self.object.name);
            attribute(
                "aria-label",
                if captionless { fallback } else { &label },
                output,
            )?;
        }
        if disabled {
            write!(output, " disabled")?;
        } else {
            self.caption.access_key(output)?;
        }
        if matches!(self.class, "textbox" | "editbox") && is_true(self.object, "readonly") {
            write!(output, " readonly")?;
        }
        Ok(())
    }
}

fn property<'a>(object: &'a Object, key: &str) -> Option<&'a str> {
    object.properties.get(key).map(|value| value.trim())
}

fn literal(raw: &str) -> &str {
    for (start, end) in [('"', '"'), ('\'', '\''), ('[', ']')] {
        if let Some(text) = raw
            .strip_prefix(start)
            .and_then(|text| text.strip_suffix(end))
        {
            return text;
        }
    }
    raw
}

fn number(raw: &str) -> Option<i32> {
    // Integral coordinates can be serialized with a decimal point and trailing zeros.
    let integral = match raw.split_once('.') {
        Some((whole, fraction)) if fraction.bytes().all(|byte| byte == b'0') => whole,
        _ => raw,
    };
    integral.parse().ok()
}

fn dimension(object: &Object, key: &str) -> Option<i32> {
    number(property(object, key)?).filter(|&size| size > 0)
}

fn is_false(object: &Object, key: &str) -> bool {
    property(object, key)
        .is_some_and(|raw| raw.eq_ignore_ascii_case(".F.") || number(raw) == Some(0))
}

fn is_true(object: &Object, key: &str) -> bool {
    property(object, key)
        .is_some_and(|raw| raw.eq_ignore_ascii_case(".T.") || number(raw) == Some(1))
}

fn appearance(object: &Object, class: &str, output: &mut impl Write) -> io::Result<()> {
    let transparent = is_false(object, "backstyle");
    if transparent {
        write!(output, "background:transparent;")?;
    }
    for (key, css) in [
        ("forecolor", "color"),
        ("backcolor", "background-color"),
        ("bordercolor", "border-color"),
    ] {
        if key == "backcolor" && transparent {
            continue;
        }
        if let Some([red, green, blue]) = property(object, key).and_then(rgb) {
            write!(output, "{css}:#{red:02x}{green:02x}{blue:02x};")?;
        }
    }
    if let Some(font) = property(object, "fontname").map(literal)
        && !font.is_empty()
        && font.len() <= 64
        && font
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b' ' | b'-'))
    {
        write!(
            output,
            "font-family:'{font}','MS Sans Serif',Tahoma,Arial,sans-serif;"
        )?;
    }
    if let Some(size) = property(object, "fontsize").and_then(|raw| raw.parse::<f64>().ok())
        && size > 0.0
        && size <= 512.0
    {
        write!(output, "font-size:{size}pt;")?;
    }
    for (key, css, on, off) in [
        ("fontbold", "font-weight", "bold", "normal"),
        ("fontitalic", "font-style", "italic", "normal"),
        ("fontunderline", "text-decoration", "underline", "none"),
    ] {
        if is_true(object, key) {
            write!(output, "{css}:{on};")?;
        } else if is_false(object, key) {
            write!(output, "{css}:{off};")?;
        }
    }
    if matches!(class, "shape" | "container") {
        if is_false(object, "borderstyle") {
            write!(output, "border:0;")?;
        } else if let Some(width) = property(object, "borderwidth")
            .and_then(number)
            .filter(|width| *width >= 0)
        {
            write!(output, "border-width:{width}px;")?;
        }
    }
    Ok(())
}

fn rgb(raw: &str) -> Option<[u8; 3]> {
    let raw = if raw
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("rgb("))
    {
        raw[4..].strip_suffix(')')?
    } else {
        raw
    };
    let (red, rest) = raw.split_once(',')?;
    let (green, blue) = rest.split_once(',')?;
    Some([
        red.trim().parse().ok()?,
        green.trim().parse().ok()?,
        blue.trim().parse().ok()?,
    ])
}

struct Caption<'a> {
    before: &'a str,
    key: Option<char>,
    after: &'a str,
}

impl<'a> Caption<'a> {
    fn new(text: &'a str) -> Self {
        if let Some((before, marked)) = text.split_once("\\<")
            && let Some(key) = marked
                .chars()
                .next()
                .filter(|key| !key.is_whitespace() && !key.is_control())
        {
            return Self {
                before,
                key: Some(key),
                after: &marked[key.len_utf8()..],
            };
        }
        Self {
            before: text,
            key: None,
            after: "",
        }
    }

    fn plain(&self) -> String {
        let mut plain = self.before.to_owned();
        plain.extend(self.key);
        plain.push_str(self.after);
        plain
    }

    fn access_key(&self, output: &mut impl Write) -> io::Result<()> {
        if let Some(key) = self.key {
            attribute("accesskey", key.encode_utf8(&mut [0; 4]), output)?;
        }
        Ok(())
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        escape(self.before, output)?;
        if let Some(key) = self.key {
            write!(output, "<u>")?;
            escape(key.encode_utf8(&mut [0; 4]), output)?;
            write!(output, "</u>")?;
        }
        escape(self.after, output)
    }
}

fn attribute(name: &str, value: &str, output: &mut impl Write) -> io::Result<()> {
    write!(output, " {name}=\"")?;
    escape(value, output)?;
    write!(output, "\"")
}

fn escape(value: &str, output: &mut impl Write) -> io::Result<()> {
    for character in value.chars() {
        match character {
            '&' => output.write_all(b"&amp;")?,
            '<' => output.write_all(b"&lt;")?,
            '>' => output.write_all(b"&gt;")?,
            '"' => output.write_all(b"&quot;")?,
            '\'' => output.write_all(b"&#39;")?,
            other => write!(output, "{other}")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(class: &str, name: &str, properties: &[(&str, &str)]) -> Object {
        Object {
            base_class: class.into(),
            name: name.into(),
            class: class.into(),
            class_location: String::new(),
            parent: String::new(),
            methods: String::new(),
            inherited_methods: Vec::new(),
            properties: [("width", "100"), ("height", "20")]
                .into_iter()
                .chain(properties.iter().copied())
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        }
    }

    fn render(form: &Object, controls: &[&Object]) -> String {
        let mut bytes = Vec::new();
        html(form, controls, &mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn client_and_controls_use_exact_pixel_geometry() {
        let form = object(
            "form",
            "Form1",
            &[("width", "352"), ("height", "179"), ("left", "205")],
        );
        let shape = object(
            "Shape",
            "Outline",
            &[
                ("left", "-2"),
                ("top", "10.000"),
                ("width", "341"),
                ("height", "145"),
                ("backstyle", "0"),
                ("backcolor", "255,0,0"),
                ("bordercolor", "RGB(12, 34, 56)"),
            ],
        );
        let invalid = object("container", "Invalid", &[("width", "-1")]);
        let container = object("container", "Panel", &[]);
        let cursor = object("cursor", "Cursor1", &[]);
        let hidden = object(
            "commandbutton",
            "Hidden",
            &[("visible", ".f."), ("caption", "Hidden")],
        );

        let markup = render(&form, &[&shape, &invalid, &container, &cursor, &hidden]);
        assert!(markup.contains("class=\"client\" style=\"width:352px;height:179px;\""));
        assert!(markup.contains("class=\"control shape\" style=\"left:-2px;top:10px;width:341px;height:145px;background:transparent;border-color:#0c2238;\""));
        assert!(markup.contains("class=\"control container\""));
        assert!(!markup.contains("left:205px"));
        assert!(!markup.contains("width:-1px"));
        assert!(!markup.contains("class=\"control cursor\""));
        assert!(!markup.contains("Hidden"));
    }

    #[test]
    fn native_controls_preserve_captions_access_keys_and_states() {
        let form = object("form", "Form1", &[]);
        let label = object("label", "NameLabel", &[("caption", "[\\<Name & address]")]);
        let input = object(
            "textbox",
            "NameInput",
            &[("value", "'T & R'"), ("readonly", ".T.")],
        );
        let checkbox = object(
            "checkbox",
            "Ready",
            &[("caption", "\"\\<Ready\""), ("value", ".t.")],
        );
        let numeric = object("checkbox", "Enabled", &[("value", "1"), ("enabled", "0")]);
        let unchecked = object("checkbox", "Unchecked", &[("value", "0")]);
        let button = object("commandbutton", "Close", &[("caption", "'Cl\\<ose'")]);

        let markup = render(
            &form,
            &[&label, &input, &checkbox, &numeric, &unchecked, &button],
        );
        assert!(
            markup.contains("for=\"control-1\" accesskey=\"N\"><u>N</u>ame &amp; address</label>")
        );
        assert!(markup.contains("id=\"control-1\" readonly type=\"text\" value=\"T &amp; R\""));
        assert!(
            markup.contains("id=\"control-2\" accesskey=\"R\" checked><span><u>R</u>eady</span>")
        );
        assert!(markup.contains("id=\"control-3\" aria-label=\"Enabled\" disabled checked>"));
        assert!(markup.contains("id=\"control-4\" aria-label=\"Unchecked\">"));
        assert!(
            markup
                .contains("id=\"control-5\" accesskey=\"o\" type=\"button\">Cl<u>o</u>se</button>")
        );
    }

    #[test]
    fn raw_properties_and_names_are_escaped_or_rejected() {
        let form = object("form", "Form1", &[("caption", "[<script>&\"']")]);
        let editor = object(
            "editbox",
            "txt\" onfocus=\"evil",
            &[
                ("value", "[</textarea>\n&]"),
                ("fontname", "[x';color:red]"),
                ("backcolor", "1,2,3;position:fixed"),
                ("fontsize", "NaN"),
            ],
        );
        let list = object("listbox", "Items", &[("value", "[<option>]")]);
        let combo = object(
            "combobox",
            "Choices",
            &[
                ("fontname", "'Arial'"),
                ("fontsize", "8.25"),
                ("fontbold", ".T."),
            ],
        );
        let button = object(
            "commandbutton",
            "Icon",
            &[("picture", "external.png"), ("tooltiptext", "[<Details>]")],
        );

        let markup = render(&form, &[&editor, &list, &combo, &button]);
        assert!(markup.contains("<title>&lt;script&gt;&amp;&quot;&#39;</title>"));
        assert!(markup.contains(
            "aria-label=\"txt&quot; onfocus=&quot;evil\">\n&lt;/textarea&gt;\n&amp;</textarea>"
        ));
        assert!(markup.contains("size=\"2\"><option selected>&lt;option&gt;</option></select>"));
        assert!(markup.contains("font-family:'Arial','MS Sans Serif',Tahoma,Arial,sans-serif;font-size:8.25pt;font-weight:bold;"));
        assert!(
            markup.contains(
                "title=\"&lt;Details&gt;\" id=\"control-3\" aria-label=\"&lt;Details&gt;\""
            )
        );
        assert!(!markup.contains("<script>"));
        assert!(!markup.contains("position:fixed"));
        assert!(!markup.contains("color:red"));
        assert!(!markup.contains("external.png"));
    }
}
