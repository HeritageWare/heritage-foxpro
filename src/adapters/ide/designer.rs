//! Designer and debugger actions for the local workspace.

use std::collections::BTreeSet;
use std::error::Error;
use std::path::{Path, PathBuf};

use heritage_foxpro::prg::debugger::{Action, Debugger, Snapshot};
use heritage_foxpro::{dbf, forms, menus};

use super::{Designer, Reply, Workspace, describe_methods, json};
use crate::application::designer_assets;
use crate::application::paths::{has_extension, read_input, resolve};
use crate::application::program::{MAX_PRG_BYTES, debugger_host};
use crate::application::reports;
use crate::application::source_editor::decode_source;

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
