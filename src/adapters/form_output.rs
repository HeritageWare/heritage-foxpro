use std::collections::HashMap;
use std::io::{self, Write};

use crate::form_engine::controls_catalog::{BaseControlClass, is_ole_control};
use crate::form_engine::runtime::{Grids, List, Lists, TreeNode, Trees, value_list};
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
const LIVE_STYLE: &str = r#"
<style>
.titlebar.form-title { display: flex; align-items: center; gap: 6px; padding: 2px 3px 2px 6px; }
.form-title-caption { flex: 1; min-width: 0; margin: 0; font: inherit; overflow: hidden; text-overflow: ellipsis; }
.form-win-buttons { display: flex; gap: 2px; }
.form-win-buttons > * { box-sizing: border-box; display: grid; place-items: center; width: 18px; height: 16px; padding: 0; border: 1px solid; border-color: #fff #454545 #454545 #fff; border-radius: 0; background: #d4d0c8; color: #161616; font: bold 12px/1 Arial, sans-serif; }
.form-win-close:active { border-color: #454545 #fff #fff #454545; }
.textbox:enabled, .editbox:enabled { background-color: #fff; color: #161616; }
.commandbutton:enabled { color: #161616; }
body.is-embedded { margin: 0; padding: 0; background: #f0f0f0; overflow: hidden; }
body.is-embedded .window { border: 0; border-radius: 0; box-shadow: none; margin: 0; }
body.is-embedded .form-title { display: none; }
</style>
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
.container, .optiongroup, .commandgroup { border: 1px solid #9b978e; }
.optionbutton { display: flex; align-items: center; gap: 4px; white-space: nowrap; }
.optionbutton input { margin: 0; }
.optionbutton[data-disabled] { color: GrayText; }
.grid { overflow: auto; background: white; border: 1px solid #8c8c8c; }
.grid table { width: 100%; border-collapse: collapse; text-align: left; }
.grid th, .grid td { border: 1px solid #b8b8b8; padding: 2px 4px; font-weight: normal; white-space: nowrap; }
.grid th { position: sticky; top: 0; background: #e5e5e5; }
.grid th button { width: 100%; border: 0; background: transparent; color: inherit; font: inherit; text-align: inherit; }
.pageframe { --tab-height: 22px; display: flex; flex-wrap: wrap; align-content: flex-start; overflow: hidden; }
.pageframe[data-no-tabs] { --tab-height: 0px; }
.page-tab-toggle { position: absolute; opacity: 0; }
.page-tab { display: grid; place-items: center; box-sizing: border-box; height: var(--tab-height); padding: 0 7px; border: 1px solid #9b978e; border-radius: 3px 3px 0 0; background: #dedede; font: inherit; cursor: pointer; }
.page-tab-toggle:focus-visible + .page-tab { outline: 1px dotted currentColor; outline-offset: -3px; }
.page-tab[aria-selected="true"], .page-tab-toggle:checked + .page-tab { background: #efefef; }
.page-tab-toggle:disabled + .page-tab { color: GrayText; cursor: default; }
.pageframe[data-no-tabs] > .page-tab, .pageframe[data-no-tabs] > .page-tab-toggle { display: none; }
.page-panel { position: absolute; inset: var(--tab-height) 0 0; overflow: hidden; border: 1px solid #9b978e; background: #efefef; }
.page-tab-toggle:not(:checked) + .page-tab + .page-panel { display: none; }
.image { object-fit: contain; overflow: hidden; }
.image[data-stretch] { object-fit: fill; }
.line { pointer-events: none; }
.timer { display: none; }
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
    pub grids: &'a Grids,
    pub trees: &'a Trees,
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
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'"
    )?;
    if live.is_some() {
        write!(output, "; script-src 'self'; connect-src 'self'")?;
    }
    writeln!(output, "\">")?;
    if live.is_some() {
        writeln!(output, "<script src=\"/events.js\" defer></script>")?;
        output.write_all(LIVE_STYLE.as_bytes())?;
    }
    output.write_all(STYLE.as_bytes())?;
    write_escaped(title, output)?;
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
    if live.is_some() {
        write!(
            output,
            "><div class=\"titlebar form-title\"><h1 class=\"form-title-caption\" id=\"form-title\">"
        )?;
    } else {
        write!(output, "><h1 class=\"titlebar\" id=\"form-title\">")?;
    }
    write_escaped(title, output)?;
    write!(output, "</h1>")?;
    if live.is_some() {
        write!(
            output,
            "<div class=\"form-win-buttons\"><span aria-hidden=\"true\">—</span><span aria-hidden=\"true\">□</span>"
        )?;
        if !is_false(form, "closable") {
            write!(
                output,
                "<button type=\"button\" class=\"form-win-close\" data-form-close aria-label=\"Close\">×</button>"
            )?;
        }
        write!(output, "</div></div>")?;
    }
    write!(
        output,
        "<div class=\"client\" style=\"width:{width}px;height:{height}px;"
    )?;
    appearance(form, "form", output)?;
    writeln!(output, "\">")?;

    let form_enabled = !is_false(form, "enabled");
    let by_name: HashMap<_, _> = controls
        .iter()
        .enumerate()
        .map(|(index, object)| (object.name.to_ascii_lowercase(), index))
        .collect();
    let parents: Vec<_> = controls
        .iter()
        .map(|object| {
            if object.parent.eq_ignore_ascii_case(&form.name) {
                None
            } else {
                by_name.get(&object.parent.to_ascii_lowercase()).copied()
            }
        })
        .collect();
    let mut items: Vec<_> = controls
        .iter()
        .enumerate()
        .map(|(index, object)| {
            let nodes = live
                .as_ref()
                .and_then(|live| live.trees.get(&object.name))
                .map(Vec::as_slice)
                .filter(|nodes| !nodes.is_empty());
            Control::new(index, object, nodes)
        })
        .collect();
    let mut panel_items = vec![Vec::new(); controls.len() + 1];
    for (index, control) in items.iter_mut().enumerate() {
        let Some(control) = control else { continue };
        if matches!(control.class, "page" | "column" | "header") {
            continue;
        }
        if control.class == "optionbutton"
            && let Some(group) = parents[index].filter(|&parent| {
                controls[parent]
                    .base_class
                    .eq_ignore_ascii_case("optiongroup")
            })
        {
            let choice = controls[..index]
                .iter()
                .zip(&parents)
                .filter(|(peer, parent)| {
                    **parent == Some(group) && peer.base_class.eq_ignore_ascii_case("optionbutton")
                })
                .count() as i32
                + 1;
            control.radio = Some((
                group,
                property(controls[group], "value").and_then(number) == Some(choice),
            ));
        }
        let mut parent = parents[index];
        let mut panel = 0;
        let mut visible = true;
        for _ in 0..controls.len() {
            let Some(index) = parent else { break };
            let ancestor = controls[index];
            if is_false(ancestor, "visible") {
                visible = false;
                break;
            }
            if is_false(ancestor, "enabled") {
                control.ancestor_disabled = true;
            }
            if panel == 0
                && ["page", "optiongroup", "commandgroup"]
                    .iter()
                    .any(|class| ancestor.base_class.eq_ignore_ascii_case(class))
            {
                panel = index + 1;
            }
            if ancestor.base_class.eq_ignore_ascii_case("grid") {
                visible = false;
                break;
            }
            parent = parents[index];
        }
        if visible {
            panel_items[panel].push(index);
        }
    }
    let scene = Scene {
        controls,
        items,
        parents,
        panel_items,
        lists,
        live: live.as_ref(),
        form_enabled,
    };
    scene.panel(0, (0, 0), output)?;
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
            write_escaped(live.program_output, output)?;
            write!(output, "</pre>")?;
        }
        write!(output, "<p id=\"event-error\" role=\"alert\" hidden></p>")?;
    }
    writeln!(output, "</main></body></html>")
}

struct Scene<'a, 'live> {
    controls: &'a [&'a Object],
    items: Vec<Option<Control<'a>>>,
    parents: Vec<Option<usize>>,
    panel_items: Vec<Vec<usize>>,
    lists: &'a Lists,
    live: Option<&'live Live<'a>>,
    form_enabled: bool,
}

impl Scene<'_, '_> {
    fn panel(&self, panel: usize, origin: (i32, i32), output: &mut impl Write) -> io::Result<()> {
        let items: Vec<_> = self.panel_items[panel]
            .iter()
            .filter_map(|&index| self.items[index].as_ref())
            .collect();
        let enabled_input = |item: &Control<'_>| {
            self.form_enabled
                && item.focusable()
                && !is_false(item.object, "enabled")
                && !item.ancestor_disabled
        };
        if self.live.is_some() {
            let labels: Vec<_> = items
                .iter()
                .filter(|label| label.class == "label" && label.caption.key.is_some())
                .filter_map(|label| {
                    items
                        .iter()
                        .filter(|control| {
                            enabled_input(control)
                                && control.class == "combobox"
                                && self.lists.contains_key(&control.object.name)
                                && control.left >= label.left + label.width
                                && control.top < label.top + label.height
                                && label.top < control.top + control.height
                        })
                        .min_by_key(|control| control.left)
                        .map(|control| (label.index, control.index))
                })
                .collect();
            for control in items {
                self.write(
                    control,
                    origin,
                    (
                        labels.iter().find_map(|&(label, target)| {
                            (label == control.index).then_some(target)
                        }),
                        labels.iter().any(|&(_, target)| target == control.index),
                    ),
                    output,
                )?;
            }
        } else {
            for group in items.split_inclusive(|item| enabled_input(item)) {
                let target = group
                    .last()
                    .filter(|item| enabled_input(item))
                    .map(|item| item.index);
                let mut associated = false;
                for control in group {
                    let label = target.filter(|_| {
                        control.class == "label"
                            && control.caption.key.is_some()
                            && !is_false(control.object, "enabled")
                    });
                    associated |= label.is_some();
                    self.write(
                        control,
                        origin,
                        (label, associated && target == Some(control.index)),
                        output,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn write(
        &self,
        control: &Control<'_>,
        origin: (i32, i32),
        labels: (Option<usize>, bool),
        output: &mut impl Write,
    ) -> io::Result<()> {
        let mut placed = (*control).clone();
        placed.left = placed.left.saturating_sub(origin.0);
        placed.top = placed.top.saturating_sub(origin.1);
        if let Some(nodes) = placed.tree_nodes {
            return treeview(&placed, nodes, output);
        }
        match placed.class {
            "grid" => self.grid(&placed, output),
            "pageframe" => self.pageframe(&placed, (control.left, control.top), output),
            "optiongroup" | "commandgroup" => {
                placed.open("div", output)?;
                attribute("aria-label", &placed.object.name, output)?;
                write!(output, " role=\"group\">")?;
                self.panel(control.index + 1, (control.left, control.top), output)?;
                writeln!(output, "</div>")
            }
            _ => {
                let stored = value_list(control.object).map(|items| {
                    let selected = property(control.object, "listindex")
                        .and_then(number)
                        .and_then(|index| index.checked_sub(1))
                        .and_then(|index| usize::try_from(index).ok());
                    List::from_items(items, selected)
                });
                placed.write(
                    self.form_enabled,
                    labels.0,
                    labels.1,
                    self.lists.get(&control.object.name).or(stored.as_ref()),
                    self.live,
                    output,
                )
            }
        }
    }

    fn children<'a>(
        &'a self,
        parent: usize,
        class: &'a str,
    ) -> impl Iterator<Item = (usize, &'a Object)> {
        self.controls
            .iter()
            .enumerate()
            .filter_map(move |(index, &object)| {
                (self.parents[index] == Some(parent)
                    && object.base_class.eq_ignore_ascii_case(class))
                .then_some((index, object))
            })
    }

    fn grid(&self, control: &Control<'_>, output: &mut impl Write) -> io::Result<()> {
        control.open("div", output)?;
        attribute("aria-label", &control.object.name, output)?;
        write!(output, "><table><thead><tr>")?;
        let data = self
            .live
            .and_then(|live| live.grids.get(&control.object.name));
        let columns: Vec<_> = self
            .children(control.index, "column")
            .filter(|(_, column)| !is_false(column, "visible"))
            .take(32)
            .collect();
        let count = data.map_or(columns.len(), |grid| grid.headers.len());
        for offset in 0..count {
            let column = columns.get(offset);
            let header = column.and_then(|(index, _)| self.children(*index, "header").next());
            write!(output, "<th scope=\"col\"")?;
            if let Some(width) = column.and_then(|(_, column)| dimension(column, "width")) {
                write!(output, " style=\"width:{width}px\"")?;
            }
            write!(output, ">")?;
            let clickable = header.filter(|(_, header)| {
                self.live
                    .is_some_and(|live| live.click_targets.contains(&header.name.as_str()))
            });
            if let Some((_, header)) = clickable {
                write!(output, "<button type=\"button\" data-form-click")?;
                attribute("data-vfp-name", &header.name, output)?;
                if !self.form_enabled
                    || control.ancestor_disabled
                    || is_false(control.object, "enabled")
                    || is_false(header, "enabled")
                    || column.is_some_and(|(_, column)| is_false(column, "enabled"))
                {
                    write!(output, " disabled")?;
                }
                write!(output, ">")?;
            }
            let caption = header
                .and_then(|(_, header)| property(header, "caption"))
                .map(literal)
                .or_else(|| data.and_then(|grid| grid.headers.get(offset).map(String::as_str)))
                .or_else(|| column.map(|(_, column)| display_name(column)))
                .unwrap_or("");
            Caption::new(caption).write(output)?;
            if clickable.is_some() {
                write!(output, "</button>")?;
            }
            write!(output, "</th>")?;
        }
        write!(output, "</tr></thead><tbody>")?;
        if let Some(data) = data {
            for row in &data.rows {
                write!(output, "<tr>")?;
                for value in row {
                    write!(output, "<td>")?;
                    write_escaped(value, output)?;
                    write!(output, "</td>")?;
                }
                write!(output, "</tr>")?;
            }
        }
        writeln!(output, "</tbody></table></div>")
    }

    fn pageframe(
        &self,
        control: &Control<'_>,
        origin: (i32, i32),
        output: &mut impl Write,
    ) -> io::Result<()> {
        control.open("div", output)?;
        if is_false(control.object, "tabs") {
            write!(output, " data-no-tabs")?;
        }
        write!(output, ">")?;
        let pages: Vec<_> = self
            .children(control.index, "page")
            .enumerate()
            .filter(|(_, (_, page))| !is_false(page, "visible"))
            .collect();
        let active = property(control.object, "activepage")
            .and_then(number)
            .unwrap_or(1);
        let active = pages
            .iter()
            .position(|(index, _)| *index as i32 + 1 == active)
            .unwrap_or(0);
        for (position, (_, (index, page))) in pages.into_iter().enumerate() {
            let caption =
                Caption::new(property(page, "caption").map_or_else(|| display_name(page), literal));
            let selected = position == active;
            let disabled = !self.form_enabled
                || control.ancestor_disabled
                || is_false(control.object, "enabled")
                || is_false(page, "enabled");
            if self.live.is_some() {
                write!(
                    output,
                    "<button type=\"button\" class=\"page-tab\" role=\"tab\" aria-selected=\"{selected}\" aria-controls=\"page-panel-{index}\" id=\"page-tab-{index}\" data-form-click"
                )?;
                attribute("data-vfp-name", &page.name, output)?;
                if disabled {
                    write!(output, " disabled")?;
                }
                write!(output, ">")?;
                caption.write(output)?;
                write!(output, "</button>")?;
            } else {
                write!(
                    output,
                    "<input type=\"radio\" class=\"page-tab-toggle\" name=\"pages-{}\" id=\"page-tab-{index}\"",
                    control.index
                )?;
                if selected {
                    write!(output, " checked")?;
                }
                if disabled {
                    write!(output, " disabled")?;
                }
                write!(
                    output,
                    "><label class=\"page-tab\" for=\"page-tab-{index}\">"
                )?;
                caption.write(output)?;
                write!(output, "</label>")?;
            }
            write!(
                output,
                "<div class=\"page-panel\" id=\"page-panel-{index}\""
            )?;
            attribute("data-vfp-name", &page.name, output)?;
            if self.live.is_some() {
                write!(
                    output,
                    " role=\"tabpanel\" aria-labelledby=\"page-tab-{index}\""
                )?;
                if !selected {
                    write!(output, " hidden")?;
                }
            }
            write!(output, " style=\"")?;
            appearance(page, "page", output)?;
            write!(output, "\">")?;
            let page_origin = (
                origin
                    .0
                    .saturating_add(property(page, "left").and_then(number).unwrap_or(0)),
                origin
                    .1
                    .saturating_add(property(page, "top").and_then(number).unwrap_or(0)),
            );
            // Stored child coordinates were flattened against the form by the loader.
            let page_origin = self.items[index]
                .as_ref()
                .map_or(page_origin, |page| (page.left, page.top));
            self.panel(index + 1, page_origin, output)?;
            write!(output, "</div>")?;
        }
        writeln!(output, "</div>")
    }
}

const TREE_LIST: &str = "<ul style=\"margin:0;padding-inline-start:1.25em;list-style:none;\">";

fn treeview(control: &Control<'_>, nodes: &[TreeNode], output: &mut impl Write) -> io::Result<()> {
    let mut by_key = HashMap::new();
    for (index, node) in nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| !node.key.is_empty())
    {
        by_key.entry(node.key.to_ascii_lowercase()).or_insert(index);
    }
    let mut siblings = vec![Vec::new(); nodes.len() + 1];
    for (index, node) in nodes.iter().enumerate() {
        let parent = by_key
            .get(&node.parent_key.to_ascii_lowercase())
            .copied()
            .unwrap_or(nodes.len());
        siblings[parent].push(index);
    }
    if is_true(control.object, "sorted") {
        for group in &mut siblings {
            group.sort_by_cached_key(|&index| nodes[index].text.to_lowercase());
        }
    }

    control.open("div", output)?;
    write!(output, ">{TREE_LIST}")?;
    enum Element {
        Node(usize),
        EndBranch,
    }
    let mut visited = vec![false; nodes.len()];
    let mut pending = Vec::new();
    let roots = siblings.pop().expect("root group exists");
    // Any nodes left after the roots belong to a cycle. Render each of them once.
    for root in roots.into_iter().chain(0..nodes.len()) {
        pending.push(Element::Node(root));
        while let Some(element) = pending.pop() {
            let index = match element {
                Element::Node(index) if !std::mem::replace(&mut visited[index], true) => index,
                Element::Node(_) => continue,
                Element::EndBranch => {
                    write!(output, "</ul></details></li>")?;
                    continue;
                }
            };
            let node = &nodes[index];
            let mut children = siblings[index]
                .iter()
                .rev()
                .copied()
                .filter(|&child| !visited[child])
                .peekable();
            write!(output, "<li")?;
            if !node.image.is_empty() {
                attribute("data-image", &node.image, output)?;
            }
            write!(output, ">")?;
            if children.peek().is_some() {
                write!(output, "<details open><summary>")?;
                write_escaped(&node.text, output)?;
                write!(output, "</summary>{TREE_LIST}")?;
                pending.push(Element::EndBranch);
                pending.extend(children.map(Element::Node));
            } else {
                write_escaped(&node.text, output)?;
                write!(output, "</li>")?;
            }
        }
    }
    writeln!(output, "</ul></div>")
}

#[derive(Clone)]
struct Control<'a> {
    index: usize,
    object: &'a Object,
    class: &'static str,
    caption: Caption<'a>,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
    ancestor_disabled: bool,
    radio: Option<(usize, bool)>,
    tree_nodes: Option<&'a [TreeNode]>,
}

impl<'a> Control<'a> {
    fn new(index: usize, object: &'a Object, tree_nodes: Option<&'a [TreeNode]>) -> Option<Self> {
        if is_false(object, "visible") {
            return None;
        }
        let metadata =
            BaseControlClass::from_name(&object.base_class).map(BaseControlClass::metadata);
        let tree_nodes = tree_nodes.filter(|_| is_ole_control(&object.base_class));
        let class = if tree_nodes.is_some() {
            "treeview"
        } else {
            match metadata?.class {
                BaseControlClass::Label => "label",
                BaseControlClass::TextBox => "textbox",
                BaseControlClass::EditBox => "editbox",
                BaseControlClass::ListBox => "listbox",
                BaseControlClass::ComboBox => "combobox",
                BaseControlClass::CheckBox => "checkbox",
                BaseControlClass::CommandButton => "commandbutton",
                BaseControlClass::Container | BaseControlClass::Control => "container",
                BaseControlClass::Grid => "grid",
                BaseControlClass::Column => "column",
                BaseControlClass::Header => "header",
                BaseControlClass::PageFrame => "pageframe",
                BaseControlClass::Page => "page",
                BaseControlClass::OptionGroup => "optiongroup",
                BaseControlClass::CommandGroup => "commandgroup",
                BaseControlClass::OptionButton => "optionbutton",
                BaseControlClass::Spinner => "spinner",
                BaseControlClass::Image => "image",
                BaseControlClass::Shape => "shape",
                BaseControlClass::Line => "line",
                BaseControlClass::Timer => "timer",
                BaseControlClass::Form
                | BaseControlClass::FormSet
                | BaseControlClass::Toolbar
                | BaseControlClass::Separator => return None,
            }
        };
        let default_caption = if class == "optionbutton" {
            display_name(object)
        } else {
            ""
        };
        Some(Self {
            index,
            object,
            class,
            caption: Caption::new(property(object, "caption").map_or(default_caption, literal)),
            left: number(property(object, "left").unwrap_or("0"))?,
            top: number(property(object, "top").unwrap_or("0"))?,
            width: control_dimension(
                object,
                "width",
                metadata.and_then(|m| m.defaults.width).unwrap_or(0),
            )?,
            height: control_dimension(
                object,
                "height",
                metadata.and_then(|m| m.defaults.height).unwrap_or(0),
            )?,
            ancestor_disabled: false,
            radio: None,
            tree_nodes,
        })
    }

    fn open(&self, tag: &str, output: &mut impl Write) -> io::Result<()> {
        let Self {
            left,
            top,
            width,
            height,
            class,
            object,
            ..
        } = self;
        write!(
            output,
            "<{tag} class=\"control {class}\" style=\"left:{left}px;top:{top}px;width:{width}px;height:{height}px;"
        )?;
        if class == &"treeview" {
            write!(
                output,
                "overflow:auto;background:white;border:1px solid #8c8c8c;"
            )?;
        }
        appearance(object, class, output)?;
        write!(output, "\"")?;
        attribute("data-vfp-name", &object.name, output)?;
        if let Some(anchor) = property(object, "anchor")
            .and_then(number)
            .and_then(|value| u8::try_from(value).ok())
        {
            write!(output, " data-vfp-anchor=\"{anchor}\"")?;
        }
        Ok(())
    }

    fn focusable(&self) -> bool {
        matches!(
            self.class,
            "textbox"
                | "editbox"
                | "listbox"
                | "checkbox"
                | "combobox"
                | "commandbutton"
                | "optionbutton"
                | "spinner"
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
        let select = matches!(class, "combobox" | "listbox")
            && list.is_some_and(|list| !list.items.is_empty())
            && !is_true(object, "readonly");
        let disabled = !form_enabled || self.ancestor_disabled || is_false(object, "enabled");
        let click = live.is_some_and(|session| {
            if class == "commandbutton" {
                !disabled
            } else {
                session.click_targets.contains(&object.name.as_str())
            }
        });
        let tag = match class {
            "label" if label_target.is_some() => "label",
            "label" => "span",
            "textbox" | "spinner" => "input",
            "editbox" => "textarea",
            "listbox" | "combobox" => "select",
            "checkbox" | "optionbutton" => "label",
            "commandbutton" => "button",
            "image" if property(object, "_picturedata").is_some() => "img",
            "timer" => "span",
            _ => "div",
        };

        self.open(tag, output)?;
        if live.is_some() && select {
            write!(output, " data-form-select")?;
        }
        if click {
            write!(output, " data-form-click")?;
        }
        if live.is_some() && matches!(class, "textbox" | "editbox" | "spinner") {
            write!(output, " data-form-input")?;
        }
        if live.is_some() && class == "checkbox" {
            attribute("data-vfp-value", value, output)?;
        }
        if let Some(tooltip) = property(object, "tooltiptext").map(literal) {
            attribute("title", tooltip, output)?;
        }
        if disabled && matches!(class, "label" | "checkbox" | "optionbutton") {
            write!(output, " data-disabled")?;
        }
        if class == "checkbox" && property(object, "style") == Some("1") {
            write!(output, " data-push")?;
        }
        if let Some(target) = label_target {
            write!(output, " for=\"control-{target}\"")?;
            caption.access_key(output)?;
        }
        if self.focusable() && !matches!(class, "checkbox" | "optionbutton") {
            self.input_attributes(disabled, associated_label, output)?;
        }

        match class {
            "spinner" => {
                write!(output, " type=\"number\"")?;
                for (name, property_name, default) in [
                    ("min", "keyboardlowvalue", -2_147_483_647.0),
                    ("max", "keyboardhighvalue", 2_147_483_647.0),
                    ("step", "increment", 1.0),
                    ("value", "value", 0.0),
                ] {
                    let number = property(object, property_name)
                        .map(literal)
                        .and_then(|value| value.parse::<f64>().ok())
                        .filter(|value| value.is_finite())
                        .unwrap_or(default);
                    write!(output, " {name}=\"{number}\"")?;
                }
                writeln!(output, ">")
            }
            "checkbox" | "optionbutton" => {
                let kind = if class == "checkbox" {
                    "checkbox"
                } else {
                    "radio"
                };
                write!(output, "><input type=\"{kind}\"")?;
                self.input_attributes(disabled, associated_label, output)?;
                if live.is_some() {
                    write!(output, " data-form-input")?;
                    attribute("data-vfp-name", &object.name, output)?;
                }
                let mut checked = is_true(object, "value");
                if class == "optionbutton" {
                    let (group, active) = self.radio.unwrap_or((self.index, checked));
                    checked = active;
                    write!(output, " name=\"options-{group}\"")?;
                }
                if checked {
                    write!(output, " checked")?;
                } else if class == "checkbox" && matches!(value, ".NULL." | "2") {
                    write!(output, " aria-checked=\"mixed\"")?;
                }
                write!(output, "><span>")?;
                caption.write(output)?;
                writeln!(output, "</span></label>")
            }
            "image" if tag == "img" => {
                if property(object, "stretch").and_then(number) == Some(2) {
                    write!(output, " data-stretch")?;
                }
                attribute(
                    "src",
                    property(object, "_picturedata").unwrap_or_default(),
                    output,
                )?;
                attribute(
                    "alt",
                    property(object, "tooltiptext").map_or(&object.name, literal),
                    output,
                )?;
                writeln!(output, ">")
            }
            "line" => {
                let angle = f64::from(self.height)
                    .atan2(f64::from(self.width))
                    .to_degrees();
                let angle = if property(object, "lineslant").map(literal) == Some("/") {
                    -angle
                } else {
                    angle
                };
                let offset = if angle < 0.0 { self.height } else { 0 };
                let length = f64::from(self.width).hypot(f64::from(self.height));
                writeln!(
                    output,
                    " aria-hidden=\"true\"><span style=\"position:absolute;top:{offset}px;width:{length}px;border-top:1px solid currentColor;transform-origin:left;transform:rotate({angle}deg)\"></span></div>"
                )
            }
            "timer" => {
                let interval = property(object, "interval").and_then(number).unwrap_or(0);
                writeln!(output, " hidden data-interval=\"{interval}\"></span>")
            }
            "textbox" => {
                write!(output, " type=\"text\"")?;
                attribute("value", value, output)?;
                writeln!(output, ">")
            }
            "editbox" => {
                // HTML strips the first line break after a textarea start tag.
                writeln!(output, ">")?;
                write_escaped(value, output)?;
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
                        write_escaped(item, output)?;
                        write!(output, "</option>")?;
                    }
                } else if !value.is_empty() {
                    write!(output, "<option selected>")?;
                    write_escaped(value, output)?;
                    write!(output, "</option>")?;
                }
                writeln!(output, "</select>")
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
        let has_native_caption =
            matches!(self.class, "checkbox" | "commandbutton" | "optionbutton") && !captionless;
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
        if matches!(self.class, "textbox" | "editbox" | "spinner")
            && is_true(self.object, "readonly")
        {
            write!(output, " readonly")?;
        }
        Ok(())
    }
}

fn display_name(object: &Object) -> &str {
    object.name.rsplit('.').next().unwrap_or(&object.name)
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

fn control_dimension(object: &Object, key: &str, default: i32) -> Option<i32> {
    if property(object, key).is_none() {
        Some(default)
    } else if let Some(0) = property(object, key).and_then(number) {
        Some(0)
    } else {
        dimension(object, key)
    }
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

#[derive(Clone)]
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
        write_escaped(self.before, output)?;
        if let Some(key) = self.key {
            write!(output, "<u>")?;
            write_escaped(key.encode_utf8(&mut [0; 4]), output)?;
            write!(output, "</u>")?;
        }
        write_escaped(self.after, output)
    }
}

fn attribute(name: &str, value: &str, output: &mut impl Write) -> io::Result<()> {
    write!(output, " {name}=\"")?;
    write_escaped(value, output)?;
    write!(output, "\"")
}

fn write_escaped(value: &str, output: &mut impl Write) -> io::Result<()> {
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
            include_file: String::new(),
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

    fn render_live(form: &Object, controls: &[&Object], trees: &Trees) -> String {
        let mut bytes = Vec::new();
        html_live(
            form,
            controls,
            &Lists::new(),
            Live {
                window_type: 0,
                record: None,
                revision: 0,
                grids: &Grids::new(),
                trees,
                click_targets: Vec::new(),
                has_record_buttons: false,
                program_output: "",
            },
            &mut bytes,
        )
        .unwrap();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn ole_controls_without_nodes_leave_the_html_byte_identical() {
        let form = object("form", "Demo", &[]);
        let label = object("label", "Caption", &[("caption", "'Main'")]);
        let tree = object("olecontrol", "Tree", &[("width", "140"), ("height", "100")]);
        assert_eq!(render(&form, &[&label, &tree]), render(&form, &[&label]));
        let no_tree = render_live(&form, &[&label], &Trees::new());
        assert_eq!(render_live(&form, &[&label, &tree], &Trees::new()), no_tree);
        let empty_tree = Trees::from([("Tree".into(), Vec::new())]);
        assert_eq!(render_live(&form, &[&label, &tree], &empty_tree), no_tree);
    }

    #[test]
    fn live_controls_stay_enabled_and_use_their_native_input_elements() {
        let form = object("form", "Demo", &[]);
        let textbox = object("textbox", "Text1", &[]);
        let editbox = object("editbox", "Edit1", &[("readonly", ".T.")]);
        let checkbox = object("checkbox", "Check1", &[]);
        let option = object("optionbutton", "Option1", &[]);
        let spinner = object("spinner", "Spin1", &[("readonly", "1")]);
        let combo = object("combobox", "Combo1", &[]);
        let list = object("listbox", "List1", &[]);
        let button = object("commandbutton", "Command1", &[]);
        let disabled = object("commandbutton", "Disabled", &[("enabled", ".F.")]);
        let controls = [
            &textbox, &editbox, &checkbox, &option, &spinner, &combo, &list, &button, &disabled,
        ];
        let live = render_live(&form, &controls, &Trees::new());
        for (id, tag, name) in [
            (0, "input", "Text1"),
            (1, "textarea", "Edit1"),
            (2, "input", "Check1"),
            (3, "input", "Option1"),
            (4, "input", "Spin1"),
            (5, "select", "Combo1"),
            (6, "select", "List1"),
            (7, "button", "Command1"),
            (8, "button", "Disabled"),
        ] {
            let id_attr = format!(" id=\"control-{id}\"");
            let element = live
                .split('>')
                .find(|part| part.contains(&id_attr))
                .unwrap();
            assert!(element.contains(&format!("<{tag} ")));
            assert!(element.contains(&format!(" data-vfp-name=\"{name}\"")));
            assert_eq!(element.contains(" disabled"), id == 8);
            assert_eq!(element.contains(" data-form-click"), id == 7);
            assert_eq!(element.contains(" data-form-input"), id < 5);
            assert_eq!(element.contains(" readonly"), matches!(id, 1 | 4));
        }
        let static_html = render(&form, &controls);
        assert!(!static_html.contains(" data-form-input"));
        assert!(!static_html.contains(" data-form-close"));
    }

    #[test]
    fn live_title_bar_exposes_close_for_closable_forms() {
        let form = object("form", "Demo", &[]);
        let live = render_live(&form, &[], &Trees::new());
        let title = live.split_once("class=\"titlebar form-title\"").unwrap().1;
        let title = title.split_once("class=\"client\"").unwrap().0;
        assert!(title.contains("—</span><span aria-hidden=\"true\">□</span>"));
        assert!(title.contains(
            "<button type=\"button\" class=\"form-win-close\" data-form-close aria-label=\"Close\">×</button>"
        ));
        let form = object("form", "Demo", &[("closable", ".F.")]);
        assert!(!render_live(&form, &[], &Trees::new()).contains(" data-form-close"));
    }

    #[test]
    fn live_treeviews_render_sorted_siblings_in_nested_lists_with_escaped_labels() {
        let form = object("form", "Demo", &[]);
        let frame = object("pageframe", "Tabs", &[("left", "10"), ("top", "20")]);
        let mut page = object("page", "Tabs.Browse", &[("left", "12"), ("top", "24")]);
        page.parent = frame.name.clone();
        let mut tree = object(
            "olecontrol",
            "Tabs.Browse.Tree",
            &[
                ("left", "17"),
                ("top", "30"),
                ("width", "140"),
                ("height", "100"),
                ("sorted", ".T."),
            ],
        );
        tree.parent = page.name.clone();
        let nodes = [
            ("ROOT", "z", "Zebra", ""),
            ("", "root", "Root & Groups", ""),
            ("root", "a", "<Résumé>", "image\" onerror=\"unsafe"),
            ("z", "g", "Grandchild", ""),
            ("missing", "orphan", "Detached", ""),
        ]
        .map(|(parent, key, text, image)| TreeNode {
            parent_key: parent.into(),
            key: key.into(),
            text: text.into(),
            image: image.into(),
        });
        let trees = Trees::from([(tree.name.clone(), nodes.into())]);
        let markup = render_live(&form, &[&frame, &page, &tree], &trees);
        assert!(markup.contains(
            "<div class=\"control treeview\" style=\"left:5px;top:6px;width:140px;height:100px;"
        ));
        assert!(markup.contains(&format!(
            "{TREE_LIST}<li>Detached</li><li><details open><summary>Root &amp; Groups</summary>{TREE_LIST}\
             <li data-image=\"image&quot; onerror=&quot;unsafe\">&lt;Résumé&gt;</li>\
             <li><details open><summary>Zebra</summary>{TREE_LIST}<li>Grandchild</li>\
             </ul></details></li></ul></details></li></ul></div>"
        )));

        tree.properties.insert("sorted".into(), ".F.".into());
        let markup = render_live(&form, &[&frame, &page, &tree], &trees);
        assert!(markup.find("<summary>Zebra").unwrap() < markup.find("&lt;Résumé&gt;").unwrap());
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
