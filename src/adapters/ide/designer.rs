//! Designer and debugger actions for the local workspace.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::{Path, PathBuf};

use heritage_foxpro::prg::CommandSession;
use heritage_foxpro::prg::debugger::{Action, Debugger, Snapshot};
use heritage_foxpro::{dbf, forms, menus, reports as report_format};

use super::{Designer, Reply, Workspace, describe_methods, json};
use crate::application::designer_assets::{self, IndexKind, IndexTag, TableStructure};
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
        let path = if let Some(alias) = body
            .strip_prefix("alias\n")
            .or_else(|| body.strip_prefix("alias\r\n"))
        {
            let alias = alias.trim_end_matches(['\r', '\n']);
            let data = self.command.data_session();
            let area = data
                .snapshot()
                .areas
                .into_iter()
                .find(|area| area.alias.eq_ignore_ascii_case(alias))
                .ok_or("Unknown table alias.")?;
            // DBF() reports the physical path even when USE named a DBC member.
            let mut path = Vec::new();
            CommandSession::with_data_session(data)
                .execute(&format!("?? DBF({})", area.area), &mut path)?;
            let path = String::from_utf8(path)?;
            let relative = if Path::new(&path).is_absolute() {
                self.relative(Path::new(&path))?
            } else {
                &path
            };
            self.table_path(relative)?
        } else if let Some(relative) = body
            .strip_prefix("path\n")
            .or_else(|| body.strip_prefix("path\r\n"))
        {
            self.table_path(relative.trim_end_matches(['\r', '\n']))?
        } else {
            self.designer_member(body, "dbf")?
        };
        Ok(table_reply(
            self.relative(&path)?,
            &designer_assets::open_structure(&self.root, &path)?,
        ))
    }

    fn table_designer_save(&self, body: &str) -> Result<Reply, Box<dyn Error>> {
        let mut lines = body.lines();
        let path = self.table_path(lines.next().ok_or("Missing table path.")?)?;
        let mut fields = Vec::new();
        let mut indexes = Vec::new();
        let mut sync_indexes = false;
        for line in lines {
            if line == "INDEX_SYNC" {
                sync_indexes = true;
            } else if line.starts_with("INDEX|") && line.split('|').count() != 5 {
                let [_, name, kind, expression, filter, descending] = columns::<6>(line)?;
                let kind = match kind.to_ascii_lowercase().as_str() {
                    "regular" => IndexKind::Regular,
                    "unique" => IndexKind::Unique,
                    "candidate" => IndexKind::Candidate,
                    "binary" => IndexKind::Binary,
                    _ => return Err("Expected a Regular, Unique, Candidate or Binary tag.".into()),
                };
                indexes.push(IndexTag {
                    name: name.to_owned(),
                    kind,
                    expression: expression.to_owned(),
                    filter: filter.to_owned(),
                    descending: table_flag(descending, "descending")?,
                });
                sync_indexes = true;
            } else {
                let [name, kind, width, decimals, nullable] = columns::<5>(line)?;
                let &[kind] = kind.as_bytes() else {
                    return Err("Expected a field type.".into());
                };
                fields.push(dbf::ColumnSpec {
                    name: name.into(),
                    kind,
                    width: width.parse()?,
                    decimals: decimals.parse()?,
                    nullable: table_flag(nullable, "nullable")?,
                });
            }
        }
        let relative = self.relative(&path)?;
        let table = designer_assets::save_structure(
            &self.root,
            &path,
            relative,
            &fields,
            sync_indexes.then_some(indexes.as_slice()),
            &self.command.data_session(),
        )?;
        Ok(table_reply(relative, &table))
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

fn table_flag(value: &str, name: &str) -> Result<bool, Box<dyn Error>> {
    match value {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(format!("Expected a boolean {name} flag.").into()),
    }
}

fn table_reply(path: &str, table: &TableStructure) -> Reply {
    let fields = array(table.fields.iter().map(|field| {
        format!(
            r#"{{"name":{},"kind":{},"width":{},"decimals":{},"nullable":{}}}"#,
            json(&field.name),
            json(&char::from(field.kind).to_string()),
            field.width,
            field.decimals,
            field.nullable,
        )
    }));
    let indexes = array(table.indexes.iter().map(|tag| {
        format!(
            r#"{{"name":{},"type":{},"expression":{},"filter":{},"descending":{}}}"#,
            json(&tag.name),
            json(tag.kind.name()),
            json(&tag.expression),
            json(&tag.filter),
            tag.descending,
        )
    }));
    Reply::new(
        "application/json",
        format!(
            r#"{{"path":{},"fields":{fields},"recordCount":{},"codePage":{},"hasMemo":{},"hasCdx":{},"indexes":{indexes}}}"#,
            json(path),
            table.record_count,
            table.code_page,
            table.has_memo,
            table.has_cdx,
        ),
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

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::application::program::CommandTables;

    struct TestTable(PathBuf);

    impl TestTable {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
                "heritage-foxpro-table-designer-{name}-{}",
                std::process::id()
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn workspace(&self) -> Workspace {
            Workspace::open(super::super::Args {
                root: Some(self.0.clone()),
                open: None,
                port: 0,
            })
            .unwrap()
        }

        fn write(&self, companies: &[&[u8]]) {
            let (bytes, _) = dbf::create(&[("COMPANY", b'C', 24, 0)]).unwrap();
            let mut editor = dbf::Editor::new(bytes).unwrap();
            for company in companies {
                let row = editor.append_blank().unwrap();
                editor.set(row, "COMPANY", company, false).unwrap();
            }
            fs::write(self.0.join("people.dbf"), editor.finish()).unwrap();
        }
    }

    impl Drop for TestTable {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn table_designer_opens_disk_table_by_alias_and_reports_metadata() {
        let table = TestTable::new("alias");
        table.write(&[b"Alpha", b"Bravo"]);
        let mut workspace = table.workspace();
        let mut host = CommandTables::new(&table.0, &table.0);
        workspace
            .command
            .execute_with_host(
                "USE people ALIAS customers",
                &mut host,
                &mut std::io::sink(),
            )
            .unwrap();
        let reply = workspace
            .table_designer_open("alias\r\nCuStOmErS\r\n")
            .unwrap();
        assert_eq!(
            reply.body,
            r#"{"path":"people.dbf","fields":[{"name":"COMPANY","kind":"C","width":24,"decimals":0,"nullable":false}],"recordCount":2,"codePage":1252,"hasMemo":false,"hasCdx":false,"indexes":[]}"#
        );
        assert!(workspace.table_designer_open("alias\nmissing").is_err());

        let (container, _) = dbf::create(&[
            ("OBJECTID", b'I', 4, 0),
            ("PARENTID", b'I', 4, 0),
            ("OBJECTTYPE", b'C', 10, 0),
            ("OBJECTNAME", b'C', 20, 0),
            ("PATH", b'C', 20, 0),
        ])
        .unwrap();
        let mut editor = dbf::Editor::new(container).unwrap();
        let row = editor.append_blank().unwrap();
        editor
            .set(row, "OBJECTID", &1_i32.to_le_bytes(), false)
            .unwrap();
        editor.set(row, "OBJECTTYPE", b"Table", false).unwrap();
        editor.set(row, "OBJECTNAME", b"directory", false).unwrap();
        editor.set(row, "PATH", b"people.dbf", false).unwrap();
        fs::write(table.0.join("catalog.dbc"), editor.finish()).unwrap();
        workspace
            .command
            .execute_with_host(
                "USE\nOPEN DATABASE catalog\nUSE catalog!directory ALIAS members",
                &mut host,
                &mut std::io::sink(),
            )
            .unwrap();
        assert_eq!(
            workspace
                .table_designer_open("alias\nmembers")
                .unwrap()
                .body,
            reply.body
        );
    }

    #[test]
    fn table_designer_saves_extended_fields_and_syncs_structural_cdx() {
        let table = TestTable::new("extended");
        table.write(&[b"Bravo", b"Alpha"]);
        let mut workspace = table.workspace();
        let fields = "people.dbf\nCOMPANY|C|24|0|false\nSTAMP|T|8|0|true\nRATIO|B|8|18|false\nSCORE|F|20|18|false\nNOTES|V|30|0|true";
        let reply = workspace
            .table_designer_save(&format!(
                "{fields}\nINDEX_SYNC\nINDEX|COMPANY|Regular|UPPER(COMPANY)||false"
            ))
            .unwrap();
        let expected_tag = r#""indexes":[{"name":"COMPANY","type":"Regular","expression":"UPPER(COMPANY)","filter":"","descending":false}]"#;
        assert!(reply.body.contains(expected_tag));
        let bytes = fs::read(table.0.join("people.dbf")).unwrap();
        let parsed = dbf::Table::parse(&bytes).unwrap();
        assert_eq!(parsed.marker, 0x32);
        assert_eq!(parsed.table_flags & 1, 1);
        assert_eq!(
            parsed
                .fields
                .iter()
                .map(|field| (field.kind, field.width, field.decimals))
                .collect::<Vec<_>>(),
            [
                (b'C', 24, 0),
                (b'T', 8, 0),
                (b'B', 8, 18),
                (b'F', 20, 18),
                (b'V', 30, 0)
            ]
        );
        assert_eq!(
            reply.body,
            workspace
                .table_designer_open("path\npeople.dbf")
                .unwrap()
                .body
        );
        let mut file_host = CommandTables::new(&table.0, &table.0);
        let mut session = heritage_foxpro::prg::CommandSession::default();
        let mut output = Vec::new();
        session
            .execute_with_host(
                "USE people\nSET ORDER TO COMPANY\nSEEK 'ALPHA'\n? RECNO(), FOUND()",
                &mut file_host,
                &mut output,
            )
            .unwrap();
        assert_eq!(output, b"\r\n2 .T.");
        assert_eq!(
            reply.body,
            workspace.table_designer_save(fields).unwrap().body
        );
        let reply = workspace
            .table_designer_save(&format!("{fields}\nINDEX_SYNC"))
            .unwrap();
        assert!(reply.body.contains(r#""hasCdx":false,"indexes":[]"#));
        assert!(!table.0.join("people.cdx").exists());
        let bytes = fs::read(table.0.join("people.dbf")).unwrap();
        assert_eq!(bytes[28] & 1, 0);
    }

    #[test]
    fn table_designer_rejects_duplicate_candidate_keys_without_publishing() {
        let table = TestTable::new("duplicate");
        table.write(&[b"Alpha", b"ALPHA"]);
        let workspace = table.workspace();
        let path = table.0.join("people.dbf");
        let before = fs::read(&path).unwrap();
        let fields = "people.dbf\nCOMPANY|C|24|0|false\nRATIO|B|8|5|false";
        let result = workspace.table_designer_save(&format!(
            "{fields}\nINDEX|COMPANY|Candidate|UPPER(COMPANY)||false"
        ));
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("Uniqueness of index COMPANY")
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!path.with_extension("cdx").exists());
        let reply = workspace
            .table_designer_save(&format!(
                "{fields}\nINDEX|COMPANY|Unique|UPPER(COMPANY)|COMPANY <> 'Bravo'|true"
            ))
            .unwrap();
        assert!(reply.body.contains(
            r#"{"name":"COMPANY","type":"Unique","expression":"UPPER(COMPANY)","filter":"COMPANY <> 'Bravo'","descending":true}"#
        ));
    }
}
