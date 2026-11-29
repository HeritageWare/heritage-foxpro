//! Designer and debugger actions for the local workspace.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::{Path, PathBuf};

use heritage_foxpro::prg::debugger::{Action, Debugger, Snapshot};
use heritage_foxpro::{dbf, forms, menus, reports as report_format};

use super::{Designer, Reply, Workspace, describe_methods, json};
use crate::application::designer_assets;
use crate::application::paths::{has_extension, read_input, resolve};
use crate::application::program::{MAX_PRG_BYTES, debugger_host};
use crate::application::source_editor::decode_source;
use crate::application::{forms as form_app, reports};

pub(super) struct DebugSession {
    id: u64,
    debugger: Debugger,
}

impl Workspace {
    pub(super) fn designer_action(
        &mut self,
        route: &str,
        body: &str,
    ) -> Result<Reply, Box<dyn Error>> {
        match route {
            "/api/table-designer/open" => self.table_designer_open(body),
            "/api/table-designer/save" => self.table_designer_save(body),
            "/api/menu-designer/open" => self.menu_designer_open(body),
            "/api/menu-designer/save" => self.menu_designer_save(body),
            "/api/class-designer/open" => self.class_designer_open(body),
            "/api/class-designer/method/open" => self.class_designer_method(body, false),
            "/api/class-designer/method/save" => self.class_designer_method(body, true),
            "/api/debugger/start" => self.debugger_start(body),
            "/api/debugger/step" => self.debugger_step(body),
            "/api/report/preview" => self.report_preview(body),
            "/api/query-designer/open" => self.query_designer(body, false),
            "/api/query-designer/save" => self.query_designer(body, true),
            "/api/report-designer/open" => self.report_designer(body, false),
            "/api/report-designer/save" => self.report_designer(body, true),
            "/api/code-references/search" => self.code_references(body),
            "/api/class-browser/inspect" => self.class_browser(body),
            _ => unreachable!("designer action route"),
        }
    }

    fn designer_member(&mut self, body: &str, extension: &str) -> Result<PathBuf, Box<dyn Error>> {
        let mut parts = body.lines();
        let project = parts.next().ok_or("Missing project ID.")?.parse()?;
        let member = parts.next().ok_or("Missing member ID.")?.parse()?;
        if parts.next().is_some() {
            return Err("Expected a project ID and member ID.".into());
        }
        self.load(project)?;
        let path = self
            .loaded
            .as_ref()
            .ok_or("No open project.")?
            .1
            .member(member)?
            .path(&self.root)?;
        if !has_extension(&path, extension) {
            return Err(format!("Expected a .{extension} member.").into());
        }
        Ok(path)
    }

    fn table_path(&self, relative: &str) -> Result<PathBuf, Box<dyn Error>> {
        resolve(&self.root, &self.root, relative)
            .filter(|path| path.is_file() && has_extension(path, "dbf"))
            .ok_or_else(|| "Expected a .dbf file within the workspace.".into())
    }

    fn table_designer_open(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let path = if let Some(relative) = body
            .strip_prefix("path\n")
            .or_else(|| body.strip_prefix("path\r\n"))
        {
            self.table_path(relative.trim_end_matches(['\r', '\n']))?
        } else {
            self.designer_member(body, "dbf")?
        };
        Ok(table_reply(
            self.relative(&path)?,
            &designer_assets::structure(&path)?,
        ))
    }

    fn table_designer_save(&self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let mut lines = body.lines();
        let path = self.table_path(lines.next().ok_or("Missing table path.")?)?;
        let columns = lines
            .map(|line| {
                let [name, kind, width, decimals, nullable] = columns::<5>(line)?;
                let &[kind] = kind.as_bytes() else {
                    return Err("Expected a field type.".into());
                };
                let nullable = match nullable {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return Err("Expected a boolean nullable flag.".into()),
                };
                Ok(dbf::ColumnSpec {
                    name: name.into(),
                    kind,
                    width: width.parse()?,
                    decimals: decimals.parse()?,
                    nullable,
                })
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        let relative = self.relative(&path)?;
        let fields = designer_assets::save_structure(
            &path,
            relative,
            &columns,
            &self.command.data_session(),
        )?;
        Ok(table_reply(relative, &fields))
    }

    fn menu_designer_open(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let path = self.designer_member(body, "mnx")?;
        let mpr = path.with_extension("mpr");
        let items = designer_assets::open_menu(&self.root, &path)?;
        Ok(menu_reply(
            self.relative(&path)?,
            self.relative(&mpr)?,
            &items,
            None,
        ))
    }

    fn menu_designer_save(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let (ids, item_lines) = split_header(body, 2).unwrap_or((body, ""));
        let path = self.designer_member(ids, "mnx")?;
        let items = item_lines
            .lines()
            .map(|line| {
                let [prompt, result_kind, command, shortcut] = columns::<4>(line)?;
                Ok(menus::Item {
                    prompt: prompt.into(),
                    result_kind: result_kind.into(),
                    command: command.into(),
                    shortcut: shortcut.into(),
                })
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        let (mpr, source) = designer_assets::save_menu(&self.root, &path, &items)?;
        Ok(menu_reply(
            self.relative(&path)?,
            self.relative(&mpr)?,
            &items,
            Some(&source),
        ))
    }

    fn class_designer_open(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let path = self.designer_member(body, "vcx")?;
        self.next_designer = self
            .next_designer
            .checked_add(1)
            .ok_or("Designer ID limit exceeded.")?;
        let designer = Designer::open_class(&self.root, path.clone(), self.next_designer)?;
        let mut classes = Vec::new();
        for (row, class) in designer.objects()? {
            let properties = array(
                designer
                    .class_properties(row)?
                    .into_iter()
                    .map(|(name, value)| format!("[{},{}]", json(&name), json(&value))),
            );
            classes.push(format!(
                r#"{{"row":{row},"name":{},"base":{},"parentClass":{},"library":{},"properties":{properties},"methods":{}}}"#,
                json(&class.name), json(&class.base_class), json(&class.class), json(&class.class_location), describe_methods(&class)?,
            ));
        }
        let reply = Reply::new(
            "application/json",
            format!(
                r#"{{"id":{},"path":{},"classes":{}}}"#,
                designer.id(),
                json(self.relative(&path)?),
                array(classes.into_iter()),
            ),
        );
        self.class_designer = Some(designer);
        Ok(reply)
    }

    fn class_designer_method(&mut self, body: &str, save: bool) -> Result<Reply, Box<dyn Error>> {
        let designer = self
            .class_designer
            .as_mut()
            .ok_or("No class library is open.")?;
        let mut parts = body.splitn(4, '\n');
        let id = parts
            .next()
            .and_then(|id| id.trim_end_matches('\r').parse().ok());
        if id != Some(designer.id()) {
            return Err("The designer is out of date. Reopen the class library.".into());
        }
        let row = parts
            .next()
            .ok_or("Missing class row.")?
            .trim_end_matches('\r')
            .parse()?;
        let method = parts
            .next()
            .ok_or("Missing method name.")?
            .trim_end_matches('\r');
        if !forms::method_identifier(method) {
            return Err("Invalid method name.".into());
        }
        let extra = match (save, parts.next()) {
            (true, Some(body)) => {
                designer.save_method(&self.root, row, method, body)?;
                String::new()
            }
            (false, None | Some("")) => {
                format!(r#","body":{}"#, json(&designer.method_body(row, method)?))
            }
            _ => return Err("Invalid class method action body.".into()),
        };
        let class = designer.object(row)?;
        Ok(Reply::new(
            "application/json",
            format!(
                r#"{{"id":{},"row":{row},"className":{},"method":{},"methods":{}{extra}}}"#,
                designer.id(),
                json(&class.name),
                json(method),
                describe_methods(&class)?,
            ),
        ))
    }

    fn debugger_start(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let (ids, breakpoint_text) = split_header(body, 2).unwrap_or((body, ""));
        let path = self.designer_member(ids, "prg")?;
        let file = self.relative(&path)?.to_owned();
        let breakpoints = if breakpoint_text.trim().is_empty() {
            BTreeSet::new()
        } else {
            breakpoint_text
                .trim()
                .split(',')
                .map(|line| line.trim().parse())
                .collect::<Result<_, _>>()?
        };
        let source = decode_source(&read_input(&path, MAX_PRG_BYTES)?)?;
        let root = self.root.clone();
        let directory = self
            .loaded
            .as_ref()
            .ok_or("No open project.")?
            .1
            .directory
            .clone();
        self.debugger = None;
        let (debugger, snapshot) = Debugger::start(
            source,
            file,
            breakpoints,
            self.command.data_session(),
            move || debugger_host(&root, &directory),
        )?;
        self.next_debugger = self
            .next_debugger
            .checked_add(1)
            .ok_or("Debugger ID limit exceeded.")?;
        let id = self.next_debugger;
        self.debugger = Some(DebugSession { id, debugger });
        Ok(debugger_reply(id, &snapshot))
    }

    fn debugger_step(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let session = self
            .debugger
            .as_mut()
            .ok_or("No active debugger session.")?;
        let (id, action) = split_header(body, 1)?;
        if id.trim_end_matches('\r').parse().ok() != Some(session.id) {
            return Err("The debugger session is out of date.".into());
        }
        let action = action.trim_end_matches(['\r', '\n']);
        let action = match action {
            "into" => Action::Into,
            "over" => Action::Over,
            "resume" => Action::Resume,
            "cancel" => Action::Cancel,
            action if action.starts_with("toggle-bp:") => Action::Toggle(action[10..].parse()?),
            action if action.starts_with("watch-add:") => Action::AddWatch(action[10..].to_owned()),
            action if action.starts_with("watch-remove:") => {
                Action::RemoveWatch(action[13..].to_owned())
            }
            _ => return Err("Unknown debugger action.".into()),
        };
        let snapshot = session.debugger.action(action)?;
        Ok(debugger_reply(session.id, &snapshot))
    }

    fn query_designer(&mut self, body: &str, save: bool) -> Result<Reply, Box<dyn Error>> {
        let (ids, draft) = if save {
            split_header(body, 2)?
        } else {
            (body, "")
        };
        let path = self.designer_member(ids, "qpr")?;
        let source = if save {
            designer_assets::save_query(&self.root, &path, draft)?;
            draft.to_owned()
        } else {
            designer_assets::open_query(&path)?
        };
        let statement = designer_assets::query_statement(&source);
        let layout = designer_assets::query_layout(&statement);
        let saved = if save { r#","saved":true"# } else { "" };
        Ok(Reply::new(
            "application/json",
            format!(
                r#"{{"path":{},"source":{},"tables":{},"fields":{},"filter":{},"orderBy":{},"distinct":{},"into":{}{saved}}}"#,
                json(self.relative(&path)?),
                json(&source),
                array(layout.tables.into_iter().map(json)),
                array(layout.fields.into_iter().map(json)),
                json(layout.filter),
                json(layout.order_by),
                layout.distinct,
                json(layout.into),
            ),
        ))
    }

    fn report_designer(&mut self, body: &str, save: bool) -> Result<Reply, Box<dyn Error>> {
        use report_format::{BandKind, ReportObject};

        let (ids, draft) = if save {
            split_header(body, 2)?
        } else {
            (body, "")
        };
        let path = self.designer_member(ids, "frx")?;
        let report = if save {
            let items = draft
                .lines()
                .map(|line| {
                    let [band, kind, expression, x, y, width, height] = line
                        .split('\t')
                        .collect::<Vec<_>>()
                        .try_into()
                        .map_err(|_| "Invalid tab-delimited report item.")?;
                    let band = BandKind::named(band).ok_or("Unknown report band.")?;
                    if !matches!(kind, "label" | "field" | "line") {
                        return Err("Unknown report item kind.".into());
                    }
                    Ok((
                        band,
                        ReportObject {
                            row: 0,
                            expression: expression.to_owned(),
                            label: kind == "label",
                            line: kind == "line",
                            horizontal: x.parse()?,
                            vertical: y.parse()?,
                            width: width.parse()?,
                            height: height.parse()?,
                        },
                    ))
                })
                .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
            designer_assets::save_report(&self.root, &path, &items)?
        } else {
            designer_assets::open_report(&self.root, &path)?
        };
        let bands = array(report.bands.iter().map(|band| {
            format!(
                r#"{{"kind":{},"height":{}}}"#,
                json(band.kind.name()),
                band.height
            )
        }));
        let items = array(report.bands.iter().flat_map(|band| band.objects.iter().map(|item| {
            let kind = if item.line { "line" } else if item.label { "label" } else { "field" };
            format!(r#"{{"row":{},"band":{},"kind":{},"expr":{},"x":{},"y":{},"width":{},"height":{}}}"#,
                item.row, json(band.kind.name()), json(kind), json(&item.expression),
                item.horizontal, item.vertical, item.width, item.height)
        })));
        let saved = if save { r#","saved":true"# } else { "" };
        Ok(Reply::new(
            "application/json",
            format!(
                r#"{{"path":{},"bands":{bands},"items":{items}{saved}}}"#,
                json(self.relative(&path)?)
            ),
        ))
    }

    fn code_references(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let mut lines = body.lines();
        let project = lines.next().ok_or("Missing project ID.")?.parse()?;
        let query = lines
            .next()
            .filter(|query| !query.is_empty() && query.len() <= 512)
            .ok_or("Expected a search query of up to 512 bytes.")?;
        let case_sensitive = match (lines.next(), lines.next()) {
            (Some("0"), None) => false,
            (Some("1"), None) => true,
            _ => return Err("Expected a case sensitivity flag of 0 or 1.".into()),
        };
        self.load(project)?;
        let members = &self.loaded.as_ref().ok_or("No open project.")?.1.members;
        let mut search = ReferenceSearch {
            pattern: if case_sensitive {
                query.to_owned()
            } else {
                query.to_lowercase()
            },
            case_sensitive,
            matches: Vec::new(),
            bytes_left: 32 * 1024 * 1024,
        };
        let mut bytes_to_read = 128 * 1024 * 1024;
        for (id, member) in members.iter().enumerate() {
            if search.done() {
                break;
            }
            let Ok(path) = member.path(&self.root) else {
                continue;
            };
            let Ok(relative) = self.relative(&path) else {
                continue;
            };
            let Some(kind) = path.extension().and_then(|ext| ext.to_str()) else {
                continue;
            };
            let kind = kind.to_ascii_lowercase();
            if !designer_assets::charge_asset(&self.root, &path, &kind, &mut bytes_to_read) {
                continue;
            }
            let mut scan =
                |location: &str, source: &str| search.scan(id, relative, &kind, location, source);
            match kind.as_str() {
                "prg" | "qpr" => {
                    if let Ok(source) = designer_assets::open_query(&path) {
                        scan("source", &source);
                    }
                }
                "scx" | "vcx" => {
                    if let Ok(objects) =
                        designer_assets::read_object_methods(&self.root, &path, &kind)
                    {
                        for (_, object) in objects {
                            if let Ok(methods) = forms::stored_methods(&object.methods) {
                                for method in methods {
                                    scan(&format!("{}.{}", object.name, method.name), method.body);
                                }
                            }
                        }
                    }
                }
                "mnx" => {
                    if let Ok(items) = designer_assets::menu_references(&self.root, &path) {
                        for (row, field, value) in items {
                            scan(&format!("Menu row {row} {field}"), &value);
                        }
                    }
                }
                "frx" => {
                    if let Ok(items) = designer_assets::report_references(&self.root, &path) {
                        for (row, expression) in items {
                            scan(&format!("Report row {row}"), &expression);
                        }
                    }
                }
                _ => {}
            }
        }
        let count = search.matches.len();
        Ok(Reply::new(
            "application/json",
            format!(
                r#"{{"query":{},"count":{count},"matches":{}}}"#,
                json(query),
                array(search.matches.into_iter())
            ),
        ))
    }

    fn class_browser(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        self.load(body.trim().parse()?)?;
        let members = &self.loaded.as_ref().ok_or("No open project.")?.1.members;
        let mut libraries = Vec::new();
        let mut bytes_left: usize = 8 * 1024 * 1024;
        let mut bytes_to_read = 128 * 1024 * 1024;
        for (id, member) in members.iter().enumerate() {
            let Ok(path) = member.path(&self.root) else {
                continue;
            };
            if !has_extension(&path, "vcx")
                || !designer_assets::charge_asset(&self.root, &path, "vcx", &mut bytes_to_read)
            {
                continue;
            }
            let Ok(designer) = Designer::open_class(&self.root, path.clone(), 0) else {
                continue;
            };
            let mut classes = Vec::new();
            for (row, object) in designer.objects()? {
                let properties = array(
                    designer
                        .class_properties(row)?
                        .into_iter()
                        .map(|(name, value)| format!("[{},{}]", json(&name), json(&value))),
                );
                let class = format!(
                    r#"{{"row":{row},"name":{},"base":{},"parentClass":{},"parentLibrary":{},"methods":{},"properties":{properties}}}"#,
                    json(&object.name),
                    json(&object.base_class),
                    json(&object.class),
                    json(&object.class_location),
                    describe_methods(&object)?,
                );
                bytes_left = bytes_left
                    .checked_sub(class.len())
                    .ok_or("Class browser size limit exceeded.")?;
                classes.push(class);
            }
            libraries.push(format!(
                r#"{{"memberId":{id},"path":{},"classes":{}}}"#,
                json(self.relative(&path)?),
                array(classes.into_iter())
            ));
        }
        Ok(Reply::new(
            "application/json",
            format!(r#"{{"libraries":{}}}"#, array(libraries.into_iter())),
        ))
    }

    fn report_preview(&mut self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let path = self.designer_member(body, "frx")?;
        let preview = reports::preview(&self.root, &path, self.command.data_session())?;
        let pages = array(preview.pages.iter().map(|page| json(page)));
        Ok(Reply::new(
            "application/json",
            format!(
                r#"{{"title":{},"pages":{pages},"html":{}}}"#,
                json(self.relative(&path)?),
                json(&preview.html),
            ),
        ))
    }

    fn relative<'a>(&self, path: &'a Path) -> Result<&'a str, Box<dyn Error>> {
        path.strip_prefix(&self.root)?
            .to_str()
            .ok_or_else(|| "Expected a UTF-8 workspace path.".into())
    }
}

fn split_header(body: &str, rows: usize) -> Result<(&str, &str), Box<dyn Error>> {
    let (index, _) = body
        .match_indices('\n')
        .nth(rows - 1)
        .ok_or("Incomplete designer action.")?;
    Ok((&body[..index], &body[index + 1..]))
}

fn columns<const N: usize>(line: &str) -> Result<[&str; N], Box<dyn Error>> {
    line.split('|')
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "Invalid pipe-delimited designer row.".into())
}

fn array(items: impl Iterator<Item = String>) -> String {
    format!("[{}]", items.collect::<Vec<_>>().join(","))
}

pub(super) fn describe_cursors(
    root: &Path,
    project: &Path,
    form: &Path,
) -> Result<String, Box<dyn Error>> {
    let objects = form_app::load_pair(form, "scx", "sct", false, Some(root))?;
    let directory = form.parent().unwrap_or(root);
    let data_directories = directory
        .ancestors()
        .take_while(|path| path.starts_with(root))
        .filter_map(|path| resolve(root, path, "data"))
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    let directories = [directory]
        .into_iter()
        .chain(data_directories.iter().map(PathBuf::as_path))
        .chain([root, project]);
    Ok(array(
        objects
            .iter()
            .filter(|object| object.base_class.eq_ignore_ascii_case("cursor"))
            .map(|cursor| {
                let source = cursor_property(cursor, "cursorsource");
                let basename = source.rsplit(['\\', '/']).next().unwrap_or_default();
                let alias = cursor_property(cursor, "alias");
                let alias = if !alias.is_empty() {
                    alias
                } else if basename.is_empty() {
                    &cursor.name
                } else if has_extension(Path::new(basename), "dbf") {
                    &basename[..basename.len() - ".dbf".len()]
                } else {
                    basename
                };
                let fields = cursor_table(root, directories.clone(), source)
                    .and_then(|path| designer_assets::structure(&path).ok())
                    .unwrap_or_default();
                let fields = array(fields.iter().map(|field| json(&field.name)));
                format!(
                    r#"{{"alias":{},"source":{},"fields":{fields}}}"#,
                    json(alias),
                    json(source),
                )
            }),
    ))
}

fn cursor_property<'a>(cursor: &'a forms::Object, name: &str) -> &'a str {
    let value = cursor.properties.get(name).map_or("", |value| value.trim());
    for (open, close) in [('"', '"'), ('\'', '\''), ('[', ']')] {
        if let Some(text) = value
            .strip_prefix(open)
            .and_then(|text| text.strip_suffix(close))
        {
            return text;
        }
    }
    value
}

fn cursor_table<'a>(
    root: &Path,
    mut directories: impl Iterator<Item = &'a Path>,
    source: &str,
) -> Option<PathBuf> {
    if source.is_empty() {
        return None;
    }
    let filename = if has_extension(Path::new(source), "dbf") {
        source.to_owned()
    } else {
        format!("{source}.dbf")
    };
    directories
        .find_map(|directory| resolve(root, directory, &filename).filter(|path| path.is_file()))
}

fn table_reply(path: &str, fields: &[dbf::ColumnSpec]) -> Reply {
    let fields = array(fields.iter().map(|field| {
        format!(
            r#"{{"name":{},"kind":"{}","width":{},"decimals":{},"nullable":{}}}"#,
            json(&field.name),
            char::from(field.kind),
            field.width,
            field.decimals,
            field.nullable,
        )
    }));
    Reply::new(
        "application/json",
        format!(r#"{{"path":{},"fields":{fields}}}"#, json(path)),
    )
}

fn menu_reply(path: &str, mpr: &str, items: &[menus::Item], source: Option<&str>) -> Reply {
    let items = array(items.iter().map(|item| {
        format!(
            r#"{{"prompt":{},"resultKind":{},"command":{},"shortcut":{}}}"#,
            json(&item.prompt),
            json(&item.result_kind),
            json(&item.command),
            json(&item.shortcut),
        )
    }));
    let source = source.map_or_else(String::new, |source| {
        format!(r#","mprText":{}"#, json(source))
    });
    Reply::new(
        "application/json",
        format!(
            r#"{{"path":{},"mprPath":{},"items":{items}{source}}}"#,
            json(path),
            json(mpr)
        ),
    )
}

fn debugger_reply(id: u64, snapshot: &Snapshot) -> Reply {
    let frame = &snapshot.stack[0];
    let source = array(
        snapshot
            .source
            .split('\n')
            .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'))
            .map(json),
    );
    let breakpoints = array(snapshot.breakpoints.iter().map(usize::to_string));
    let locals = array(snapshot.locals.iter().map(|(name, value, kind)| {
        format!(
            r#"{{"name":{},"value":{},"kind":{}}}"#,
            json(name),
            json(value),
            json(kind),
        )
    }));
    let stack = array(snapshot.stack.iter().map(|frame| {
        format!(
            r#"{{"routine":{},"file":{},"line":{}}}"#,
            json(&frame.routine),
            json(&frame.file),
            frame.line,
        )
    }));
    let watches = array(snapshot.watches.iter().map(|(expression, value)| {
        format!(r#"{{"expr":{},"value":{}}}"#, json(expression), json(value),)
    }));
    let error = snapshot
        .error
        .as_deref()
        .map_or_else(|| "null".into(), json);
    Reply::new(
        "application/json",
        format!(
            r#"{{"sessionId":{id},"file":{},"line":{},"status":{},"sourceLines":{source},"breakpoints":{breakpoints},"locals":{locals},"stack":{stack},"watches":{watches},"output":{},"error":{error}}}"#,
            json(&frame.file),
            frame.line,
            json(snapshot.status),
            json(&snapshot.output),
        ),
    )
}

struct ReferenceSearch {
    pattern: String,
    case_sensitive: bool,
    matches: Vec<String>,
    bytes_left: usize,
}

impl ReferenceSearch {
    fn done(&self) -> bool {
        self.matches.len() == 1000 || self.bytes_left == 0
    }

    fn scan(&mut self, id: usize, path: &str, kind: &str, location: &str, source: &str) {
        for (index, text) in source
            .split('\n')
            .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'))
            .enumerate()
        {
            if self.done() {
                break;
            }
            self.bytes_left = self.bytes_left.saturating_sub(text.len() + 1);
            let folded;
            let searchable = if self.case_sensitive {
                text
            } else {
                folded = text.to_lowercase();
                &folded
            };
            if let Some(offset) = searchable.find(&self.pattern) {
                let mut start = offset.saturating_sub(80).min(text.len());
                while !text.is_char_boundary(start) {
                    start -= 1;
                }
                let snippet = text[start..].chars().take(400).collect::<String>();
                let line = index + 1;
                self.matches.push(format!(
                    r#"{{"memberId":{id},"path":{},"kind":{},"location":{},"line":{line},"snippet":{}}}"#,
                    json(path), json(kind), json(location), json(snippet.trim())
                ));
            }
        }
    }
}
